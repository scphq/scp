use std::sync::Arc;
use std::time::Duration;

use serde_json::{Map, Value, json};
use tokio::time::Instant;

use super::{Bridge, CHAT_BATCH, CHAT_PERIOD, ChatState, SOURCE_CHANGED, SourcePin};
use crate::core::{Core, NamedLock, SharedCore, now_ms};
use crate::objectives::chat_sync::{self, HubChat};
use crate::objectives::{ChatId, ChatOrigin, PendingChat, Report, locked};
use crate::proto::RpcError;

impl Bridge {
    pub(crate) fn sync_generation(&self) -> Option<u64> {
        let link = self.link();
        (link.chat_sync && link.writer.is_some()).then_some(link.generation)
    }

    pub(crate) fn sync_link(&self, generation: u64) -> bool {
        self.sync_generation() == Some(generation)
    }

    pub(crate) async fn chat_forward(
        &self,
        generation: u64,
        request: Value,
    ) -> Result<Value, RpcError> {
        self.request_until(
            "obj_forward",
            request,
            None,
            Duration::ZERO,
            Some(generation),
        )
        .await
        .map_err(|failure| failure.error)
    }

    async fn sync_batch(
        &self,
        core: &SharedCore,
        generation: u64,
        batch: &[(HubChat, String)],
    ) -> Result<Vec<ChatState>, RpcError> {
        if !self.sync_link(generation) {
            return Err(chat_sync::unavailable());
        }
        let chats: Vec<_> = batch
            .iter()
            .map(|(key, endpoint)| json!({"chat": key.chat, "endpoint": endpoint}))
            .collect();
        let reply = self
            .request_until(
                "obj_chat_sync",
                json!({"chats": chats}),
                None,
                Duration::ZERO,
                Some(generation),
            )
            .await
            .map_err(|_| chat_sync::unavailable())?;
        let states = reply["states"]
            .as_array()
            .filter(|states| states.len() == batch.len())
            .ok_or_else(chat_sync::unavailable)?
            .iter()
            .map(|state| match state.as_str() {
                Some("starting") => Ok(ChatState::Starting),
                Some("ready") => Ok(ChatState::Ready),
                Some("stop") => Ok(ChatState::Stop),
                Some("unknown") => Ok(ChatState::Unknown),
                _ => Err(chat_sync::unavailable()),
            })
            .collect::<Result<Vec<_>, _>>()?;
        let mut guard = core.named("bridge:sync_chats").await;
        for ((key, endpoint), state) in batch.iter().zip(&states) {
            if !self.sync_link(generation)
                || !key.owns(&guard)
                || !guard
                    .bridge()
                    .is_some_and(|b| std::ptr::eq(b.as_ref(), self))
            {
                return Err(chat_sync::unavailable());
            }
            let Ok(launch) = guard.live_chat(key) else {
                continue;
            };
            if &launch.endpoint != endpoint {
                continue;
            }
            if matches!(state, ChatState::Stop | ChatState::Unknown) {
                guard.stop_hub_chat(key, now_ms()).await;
            } else if let Some(pending) = guard.obj.pending_chats.remove(key) {
                if *state != ChatState::Starting
                    || !self
                        .launch_chat(
                            &mut guard,
                            &pending.params,
                            Some((key, generation)),
                            pending.pin.as_ref(),
                            pending.report,
                        )
                        .await
                {
                    guard.stop_hub_chat(key, now_ms()).await;
                }
            } else if *state == ChatState::Ready {
                guard.confirm_chat(key, Instant::now());
            }
        }
        Ok(states)
    }

    pub(crate) async fn check_chat(
        &self,
        core: &SharedCore,
        generation: u64,
        key: &HubChat,
    ) -> Result<ChatState, RpcError> {
        let endpoint = {
            let guard = core.named("bridge:check_chat").await;
            if !key.owns(&guard) {
                return Err(chat_sync::unavailable());
            }
            guard.live_chat(key)?.endpoint.clone()
        };
        let states = self
            .sync_batch(core, generation, &[(key.clone(), endpoint)])
            .await
            .inspect_err(|_| {
                let link = self.link();
                if link.generation == generation {
                    link.chat_retry.notify_one();
                }
            })?;
        Ok(states[0])
    }

    pub(super) async fn reconcile_chats(&self, core: &SharedCore, generation: u64) -> bool {
        let chats: Vec<_> = {
            let guard = core.named("bridge:reconcile_chats").await;
            guard
                .obj
                .reservations
                .iter()
                .filter(|(key, launch)| key.owns(&guard) && launch.active(Instant::now()))
                .map(|(key, launch)| (key.clone(), launch.endpoint.clone()))
                .collect()
        };
        let checks = chats
            .chunks(CHAT_BATCH)
            .map(|batch| self.sync_batch(core, generation, batch));
        futures_util::future::join_all(checks)
            .await
            .iter()
            .all(Result::is_ok)
    }

    pub(super) async fn periodic_chats(
        self: Arc<Self>,
        core: SharedCore,
        generation: u64,
        started: Instant,
        mut ok: bool,
    ) {
        let signal = self.link().chat_retry.clone();
        let grace = core.named("bridge:chat_grace").await.obj.chat_grace;
        let period = (grace / 2).clamp(Duration::from_millis(1), CHAT_PERIOD);
        let mut tick = tokio::time::interval_at(started + period, period);
        let mut backoff = Duration::from_secs(1);
        while self.sync_link(generation) {
            if ok {
                backoff = Duration::from_secs(1);
                tokio::select! {
                    _ = tick.tick() => {}
                    _ = signal.notified() => {
                        ok = false;
                        continue;
                    }
                }
            } else {
                tokio::select! {
                    _ = tick.tick() => {}
                    _ = tokio::time::sleep(backoff) => {}
                }
                backoff = (backoff * 2).min(Duration::from_secs(8));
            }
            if !self.sync_link(generation) {
                return;
            }
            ok = self.reconcile_chats(&core, generation).await;
        }
    }

    pub(super) async fn obj_chat_end(&self, core: &mut Core, params: Map<String, Value>) {
        if core.state.closing {
            return;
        }
        let Some(chat) = params.get("chat").and_then(Value::as_str) else {
            return;
        };
        let endpoint = params.get("endpoint").and_then(Value::as_str);
        if let Some(key) = core.registered_chat(chat).cloned() {
            if key.owns(core)
                && core
                    .obj
                    .reservations
                    .get(&key)
                    .is_some_and(|launch| endpoint == Some(launch.endpoint.as_str()))
            {
                core.stop_hub_chat(&key, now_ms()).await;
            }
            return;
        }
        let hint = format!("hubchat:{chat}");
        let legacy = core.obj_state(&hint, None).await.ok().flatten().as_deref() == Some("1");
        if legacy {
            let _ = core.obj_state(&hint, Some("")).await;
        }
        core.obj_chat_stop(chat, endpoint).await;
    }

    pub(super) async fn obj_chat(self: &Arc<Self>, core: &mut Core, params: Map<String, Value>) {
        let (Some(chat), Some(token)) = (
            params.get("chat").and_then(Value::as_str),
            params.get("token").and_then(Value::as_str),
        ) else {
            return;
        };
        let key = HubChat::current(core, chat);
        let (generation, sources, binding) = {
            let link = self.link();
            let Some(generation) = link.hello_generation() else {
                return;
            };
            (
                link.chat_sync.then_some(generation),
                link.chat_sources.is_some().then_some(generation),
                link.grant_binding.clone(),
            )
        };
        if core.state.closing
            || chat.is_empty()
            || locked(&core.obj.chats).contains_key(&ChatId::Legacy(chat.to_owned()))
            || key
                .as_ref()
                .is_some_and(|k| core.obj.reservations.contains_key(k))
            || (generation.is_none() && core.registered_chat(chat).is_some())
        {
            return;
        }
        let (bridge, id, token) = (self.clone(), chat.to_owned(), token.to_owned());
        let owner = key.clone();
        let shared = core.obj.shared.get().cloned();
        let handle = params
            .get("endpoint")
            .and_then(Value::as_str)
            .map(super::handle_in)
            .unwrap_or_default()
            .to_owned();
        let report: Report = Arc::new(move |reason: String, clean: bool| {
            let changed = reason == SOURCE_CHANGED;
            let mut state = json!({
                "chat": id, "state": "failed", "reason": reason, "token": token,
            });
            if clean {
                state["clean"] = json!(true);
            }
            let bridge = bridge.clone();
            let owner = owner.clone();
            let shared = shared.clone();
            let binding = binding.clone();
            let handle = handle.clone();
            tokio::spawn(async move {
                let request = json!({"from": "", "method": "obj_chat_state", "params": state});
                if changed {
                    if let (Some(owner), Some(shared)) = (owner, shared.and_then(|s| s.upgrade())) {
                        bridge
                            .report_source_failure(
                                &shared,
                                &owner,
                                binding.as_deref(),
                                &handle,
                                request,
                            )
                            .await;
                    }
                } else if generation.is_none() {
                    let _ = bridge.obj_forward(request).await;
                } else if let (Some(owner), Some(shared)) =
                    (owner, shared.and_then(|s| s.upgrade()))
                {
                    let current = {
                        let guard = shared.named("bridge:chat").await;
                        bridge.sync_generation().filter(|_| owner.owns(&guard))
                    };
                    if let Some(current) = current {
                        let _ = bridge.chat_forward(current, request).await;
                    }
                }
            });
        });
        let pin = if let Some(generation) = sources {
            let Some(pin) = self.pin_source(core, &params, generation).await else {
                report(SOURCE_CHANGED.into(), false);
                return;
            };
            Some(pin)
        } else {
            None
        };
        let Some(generation) = generation else {
            if core.obj.external.is_some()
                && core
                    .obj_state(&format!("hubchat:{chat}"), Some("1"))
                    .await
                    .is_err()
            {
                tracing::warn!("objectives: a hub side chat's home was not kept");
            }
            self.launch_chat(core, &params, None, pin.as_ref(), report)
                .await;
            return;
        };
        let (Some(key), Some(shared), Some(handle), Some(address)) = (
            key,
            core.obj.core(),
            params.get("chat_endpoint").and_then(Value::as_str),
            params.get("endpoint").and_then(Value::as_str),
        ) else {
            report("the launcher could not be reserved".into(), false);
            return;
        };
        let source = if let Some(pin) = &pin {
            pin.id.clone()
        } else if let Ok(Some((source, _))) = core.obj_local_source(address).await {
            source
        } else {
            report("the agent is not on this machine".into(), false);
            return;
        };
        match core.reserve_chat(&key, handle, &source).await {
            Ok(true) => {
                core.obj.pending_chats.insert(
                    key.clone(),
                    PendingChat {
                        params,
                        pin,
                        report,
                    },
                );
                let bridge = self.clone();
                tokio::spawn(async move {
                    let _ = bridge.check_chat(&shared, generation, &key).await;
                });
            }
            Ok(false) => {}
            Err(_) => report("the launcher could not be reserved".into(), false),
        }
    }

    async fn launch_chat(
        &self,
        core: &mut Core,
        params: &Map<String, Value>,
        synced: Option<(&HubChat, u64)>,
        pin: Option<&SourcePin>,
        report: Report,
    ) -> bool {
        let text = |key: &str, default: &str| {
            params
                .get(key)
                .filter(|v| !v.is_null())
                .map_or_else(|| default.to_owned(), scp_objectives::engine::js_string)
        };
        let address = text("endpoint", "");
        let (source, harness, session, transcript, cwd) = if let Some(pin) = pin {
            if synced.is_some_and(|(key, _)| !core.live_chat(key).is_ok_and(|r| r.source == pin.id))
            {
                report(SOURCE_CHANGED.into(), false);
                return false;
            }
            let source = &pin.source;
            (
                pin.id.clone(),
                Some(source.harness.clone()),
                source.session.clone(),
                source.transcript.clone(),
                source.cwd.clone(),
            )
        } else {
            if self.link().chat_sources.is_some() {
                report(SOURCE_CHANGED.into(), false);
                return false;
            }
            let Ok(Some((source, state))) = core.obj_local_source(&address).await else {
                report("the agent is not on this machine".into(), false);
                return false;
            };
            if let Some((key, _)) = synced {
                let expected = core.by_id(&source).await.ok().flatten().and_then(|row| {
                    let handle = crate::core::text(&row, "handle")?;
                    Some(format!("{}/{}/{handle}", key.account, key.machine))
                });
                if state.retired
                    || expected.as_deref() != Some(address.as_str())
                    || !core.live_chat(key).is_ok_and(|r| r.source == source)
                {
                    report("the agent is not on this machine".into(), false);
                    return false;
                }
            }
            (
                source,
                state.harness,
                state.session,
                state.transcript,
                state.cwd,
            )
        };
        core.obj_chat_start(
            scp_objectives::engine::ObjChatLaunch {
                chat: text("chat", ""),
                source,
                endpoint: text("chat_endpoint", ""),
                mode: text("mode", "seeded"),
                seed: text("seed", ""),
                item: text("item", ""),
                at_seq: params.get("at_seq").and_then(Value::as_i64).unwrap_or(0),
                token: text("token", ""),
                harness,
                session,
                transcript,
                cwd,
            },
            ChatOrigin::Hub {
                address: &address,
                sync: synced,
                pin,
            },
            Some(report),
        )
        .await
    }
}
