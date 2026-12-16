use std::time::Duration;

use scp_core::protocol::ErrorCode;
use serde_json::{Map, Value, json};

use super::{Bridge, in_mirror};
use crate::core::{Core, NamedLock, SharedCore, now_ms, text};
use crate::objectives::chat_source::ChatSource;
use crate::objectives::chat_sync::HubChat;
use crate::store::Row;

pub(crate) const SOURCE_CHANGED: &str = "chat source changed";

pub(super) fn grant_binding(hello: &Value) -> Option<String> {
    let maps = &hello["grant_maps"];
    let binding = maps["binding"].as_str()?;
    let id = binding.strip_prefix("b_")?;
    (maps["version"].as_f64() == Some(1.0)
        && id.len() == 32
        && id
            .bytes()
            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()))
    .then(|| binding.to_owned())
}

pub(super) struct Reported {
    rev: String,
    source: ChatSource,
}

pub(crate) struct SourcePin {
    generation: u64,
    rev: String,
    pub id: String,
    pub source: ChatSource,
}

impl SourcePin {
    pub(crate) async fn current(&self, core: &Core, address: &str) -> bool {
        let Some(bridge) = core.bridge() else {
            return false;
        };
        let fresh = bridge.resolve_source(core, &self.id, address).await;
        {
            let mut link = bridge.link();
            if link.hello_generation() != Some(self.generation) {
                return false;
            }
            let Some(sources) = &mut link.chat_sources else {
                return false;
            };
            if sources.get(&self.id).is_none_or(|r| r.rev != self.rev) {
                return false;
            }
            if fresh.as_ref() == Some(&self.source) {
                return true;
            }
            sources.remove(&self.id);
        }
        bridge.refresh_source(core, &self.id).await;
        false
    }
}

impl Core {
    pub(crate) fn bridge_source_changed(&self, id: &str) {
        if let Some(bridge) = &self.federation.bridge
            && bridge.link().chat_sources.is_some()
        {
            bridge.changed(id);
        }
    }
}

impl Bridge {
    pub(super) async fn report_source_failure(
        &self,
        core: &SharedCore,
        owner: &HubChat,
        binding: Option<&str>,
        handle: &str,
        mut request: Value,
    ) {
        let mut up = self.up.subscribe();
        let retry = async {
            let mut delay = Duration::from_secs(1);
            loop {
                let generation = {
                    let guard = core.named("bridge:source_failure").await;
                    if guard.state.closing
                        || !owner.owns(&guard)
                        || !guard
                            .bridge()
                            .is_some_and(|b| std::ptr::eq(b.as_ref(), self))
                    {
                        return;
                    }
                    let human = guard.by_handle(crate::world::HUMAN_HANDLE).await;
                    request["from"] = match human {
                        Ok(Some(row)) if guard.mirrored(&self.config.mirror, &row) => json!(""),
                        _ => json!(handle),
                    };
                    let link = self.link();
                    if link.ready && binding.is_some() && binding != link.grant_binding.as_deref() {
                        return;
                    }
                    (link.ready && link.objectives && link.writer.is_some())
                        .then_some(link.generation)
                };
                if let Some(generation) = generation {
                    match self.chat_forward(generation, request.clone()).await {
                        Err(error)
                            if matches!(
                                crate::objectives::code_of(&error),
                                ErrorCode::Unavailable | ErrorCode::RateLimited
                            ) => {}
                        _ => return,
                    }
                }
                tokio::select! {
                    _ = tokio::time::sleep(delay) => {}
                    _ = up.changed() => {}
                }
                delay = (delay * 2).min(Duration::from_secs(8));
            }
        };
        let _ = tokio::time::timeout(Duration::from_secs(60), retry).await;
    }

    pub(super) fn forget_source(&self, id: &str) {
        if self
            .link()
            .chat_sources
            .as_mut()
            .is_some_and(|s| s.remove(id).is_some())
        {
            self.resync();
        }
    }

    pub(crate) fn attach_chat_source(&self, core: &Core, row: &Row, out: &mut Value, active: bool) {
        if self.link().chat_sources.is_none() {
            return;
        }
        let id = text(row, "id").unwrap_or_default();
        let source = out["incarnation"]
            .as_str()
            .filter(|_| active)
            .and_then(|incarnation| core.obj_chat_source(row, incarnation));
        let mut link = self.link();
        let Some(sources) = &mut link.chat_sources else {
            return;
        };
        let Some(source) = source else {
            sources.remove(id);
            out["chat_source"] = Value::Null;
            return;
        };
        if sources.get(id).is_none_or(|old| old.source != source) {
            sources.insert(
                id.to_owned(),
                Reported {
                    rev: format!("{:032x}", rand::random::<u128>()),
                    source,
                },
            );
        }
        let report = &sources[id];
        out["chat_source"] = json!({
            "rev": report.rev, "harness": report.source.harness, "modes": report.source.modes(),
        });
    }

    pub(super) async fn pin_source(
        &self,
        core: &Core,
        params: &Map<String, Value>,
        generation: u64,
    ) -> Option<SourcePin> {
        let address = params.get("endpoint")?.as_str()?;
        let account = core.federation.account.as_deref()?;
        let target = json!(format!(
            "{}/{}",
            self.config.machine,
            super::handle_in(address)
        ));
        let Ok(id) = core.local_target(&target).await else {
            self.resync();
            return None;
        };
        let pin = {
            let link = self.link();
            let report = link.chat_sources.as_ref()?.get(&id);
            report
                .filter(|r| {
                    address == format!("{account}/{}/{}", self.config.machine, r.source.handle)
                        && params.get("source_rev").and_then(Value::as_str) == Some(r.rev.as_str())
                        && params
                            .get("mode")
                            .and_then(Value::as_str)
                            .is_some_and(|mode| r.source.modes().contains(&mode))
                })
                .map(|r| SourcePin {
                    generation,
                    rev: r.rev.clone(),
                    id: id.clone(),
                    source: r.source.clone(),
                })
        };
        let Some(pin) = pin else {
            self.refresh_source(core, &id).await;
            return None;
        };
        pin.current(core, address).await.then_some(pin)
    }

    async fn refresh_source(&self, core: &Core, id: &str) {
        if let Ok(Some(row)) = core.by_id(id).await
            && core.mirrored(&self.config.mirror, &row)
        {
            self.link().sent.remove(id);
            self.changed(id);
        } else {
            self.resync();
        }
    }

    async fn resolve_source(&self, core: &Core, id: &str, address: &str) -> Option<ChatSource> {
        let account = core
            .federation
            .account
            .as_deref()
            .filter(|s| !s.is_empty())?;
        let row = core.by_id(id).await.ok()??;
        let handle = text(&row, "handle")?;
        let day_only = self.link().day_only;
        if address != format!("{account}/{}/{handle}", self.config.machine)
            || !core.mirrored(&self.config.mirror, &row)
            || !in_mirror(&core.view(&row).await.ok()?, now_ms(), day_only)
        {
            return None;
        }
        let world = core.world().await.ok()?;
        let scope = core.mirror_scope(&world, &row).await.ok()?;
        core.obj_chat_source(&row, scope.get("incarnation")?.as_str()?)
    }
}
