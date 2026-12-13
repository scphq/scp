//! Hub chat reservations survive a broker restart. Confirmation and rebind deadlines are local.
use std::sync::{Arc, Weak};
use std::time::Duration;

use scp_core::protocol::ErrorCode;
use serde_json::Value;
use tokio::sync::{Mutex, Notify};
use tokio::time::Instant;

use super::{ChatId, locked, s};
use crate::core::{Core, integer, now_ms, text};
use crate::proto::RpcError;
use crate::store::SqlValue;

const GRACE: Duration = Duration::from_secs(60);
const RETENTION_MS: i64 = 86_400_000;

pub(super) fn grace(raw: Option<&str>) -> Duration {
    raw.filter(|v| v.bytes().all(|b| b.is_ascii_digit()))
        .and_then(|v| v.parse::<u64>().ok())
        .filter(|ms| (1..=2_147_483_647).contains(ms))
        .map_or(GRACE, Duration::from_millis)
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub(crate) struct HubChat {
    pub hub: String,
    pub account: String,
    pub machine: String,
    pub chat: String,
}

impl HubChat {
    pub fn current(core: &Core, chat: &str) -> Option<Self> {
        let config = &core.federation.bridge.as_ref()?.config;
        Some(Self {
            hub: config.url.clone(),
            account: core.federation.account.clone().filter(|s| !s.is_empty())?,
            machine: config.machine.clone(),
            chat: chat.to_owned(),
        })
    }

    pub fn owns(&self, core: &Core) -> bool {
        core.federation.account.as_ref() == Some(&self.account)
            && core.federation.bridge.as_ref().is_some_and(|bridge| {
                bridge.config.machine == self.machine && bridge.config.url == self.hub
            })
    }

    fn params(&self) -> [SqlValue; 4] {
        [
            s(&self.hub),
            s(&self.account),
            s(&self.machine),
            s(&self.chat),
        ]
    }
}

pub(crate) struct Reservation {
    pub endpoint: String,
    pub source: String,
    pub endpoint_id: Option<String>,
    pub stopped_at: Option<i64>,
    confirm_by: Instant,
    rebind_by: Option<Instant>,
    dirty: bool,
}

impl Reservation {
    fn deadline(&self) -> Instant {
        self.rebind_by
            .map_or(self.confirm_by, |due| due.min(self.confirm_by))
    }

    pub fn active(&self, now: Instant) -> bool {
        self.stopped_at.is_none() && now < self.deadline()
    }
}

pub(crate) fn missing() -> RpcError {
    RpcError::new(ErrorCode::NotFound, "no such chat")
}

pub(crate) fn unavailable() -> RpcError {
    let mut error = RpcError::new(ErrorCode::Unavailable, "chat confirmation unavailable");
    if let Some(data) = error.data.as_mut() {
        data.extra.insert("retry_after".into(), Value::from(1));
    }
    error
}

impl Core {
    pub(crate) fn registered_chat(&self, chat: &str) -> Option<&HubChat> {
        let rows = &self.obj.reservations;
        if rows.is_empty() {
            return None;
        }
        if let Some(key) = HubChat::current(self, chat)
            && let Some((owned, _)) = rows.get_key_value(&key)
        {
            return Some(owned);
        }
        rows.keys().find(|key| key.chat == chat)
    }

    pub(crate) async fn restore_chats(&mut self) -> Result<(), RpcError> {
        let rows = self
            .store
            .all("SELECT * FROM broker_chat_launches", &[])
            .await?;
        let deadline = Instant::now() + self.obj.chat_grace;
        for row in rows {
            let field = |name| {
                text(&row, name)
                    .map(str::to_owned)
                    .ok_or_else(RpcError::internal)
            };
            let key = HubChat {
                hub: field("hub")?,
                account: field("account")?,
                machine: field("machine")?,
                chat: field("chat")?,
            };
            let stopped_at = match text(&row, "state") {
                Some("active") => None,
                Some("stopped") => {
                    Some(integer(&row, "stopped_at").ok_or_else(RpcError::internal)?)
                }
                _ => return Err(RpcError::internal()),
            };
            let launch = Reservation {
                endpoint: field("endpoint")?,
                source: field("source")?,
                endpoint_id: text(&row, "endpoint_id").map(str::to_owned),
                stopped_at,
                confirm_by: deadline,
                rebind_by: Some(deadline),
                dirty: false,
            };
            self.obj.reservations.insert(key.clone(), launch);
            if stopped_at.is_some() {
                self.close_bound_chat(&key).await;
            }
        }
        self.sweep_chat_markers(now_ms()).await;
        Ok(())
    }

    pub(crate) async fn reserve_chat(
        &mut self,
        key: &HubChat,
        endpoint: &str,
        source: &str,
    ) -> Result<bool, RpcError> {
        if self.obj.reservations.contains_key(key) {
            return Ok(false);
        }
        let mut args = key.params().to_vec();
        args.extend([s(endpoint), s(source)]);
        let inserted = crate::store::transaction(self.store.clone(), async {
            let rows = self
                .store
                .all(
                    "INSERT INTO broker_chat_launches
                     (hub, account, machine, chat, endpoint, source, state)
                     VALUES (?, ?, ?, ?, ?, ?, 'active')
                     ON CONFLICT (hub, account, machine, chat) DO NOTHING RETURNING chat",
                    &args,
                )
                .await?;
            if !rows.is_empty() {
                self.obj_state(&format!("hubchat:{}", key.chat), Some("1"))
                    .await?;
            }
            Ok::<_, RpcError>(!rows.is_empty())
        })
        .await?;
        if inserted {
            let deadline = Instant::now() + self.obj.chat_grace;
            self.obj.reservations.insert(
                key.clone(),
                Reservation {
                    endpoint: endpoint.to_owned(),
                    source: source.to_owned(),
                    endpoint_id: None,
                    stopped_at: None,
                    confirm_by: deadline,
                    rebind_by: Some(deadline),
                    dirty: false,
                },
            );
            self.obj.chat_changed.notify_one();
        }
        Ok(inserted)
    }

    pub(crate) fn live_chat(&self, key: &HubChat) -> Result<&Reservation, RpcError> {
        self.obj
            .reservations
            .get(key)
            .filter(|r| r.active(Instant::now()))
            .ok_or_else(missing)
    }

    pub(crate) fn chat_spawned(&mut self, key: &HubChat) {
        if let Some(launch) = self.obj.reservations.get_mut(key) {
            launch.confirm_by = Instant::now() + self.obj.chat_grace;
            launch.rebind_by = None;
        }
    }

    pub(crate) fn confirm_chat(&mut self, key: &HubChat, now: Instant) {
        if let Some(launch) = self.obj.reservations.get_mut(key)
            && launch.active(now)
        {
            launch.confirm_by = now + self.obj.chat_grace;
        }
    }

    /// The hub accepted this endpoint's ready report. A periodic ready never claims a survivor.
    pub(crate) async fn bind_chat(&mut self, key: &HubChat, id: &str) -> Result<(), RpcError> {
        match self.live_chat(key)?.endpoint_id.as_deref() {
            Some(bound) if bound != id => return Err(missing()),
            Some(_) => {}
            None => {
                let mut args = vec![s(id)];
                args.extend(key.params());
                let rows = self
                    .store
                    .all(
                        "UPDATE broker_chat_launches SET endpoint_id = ?
                         WHERE hub = ? AND account = ? AND machine = ? AND chat = ?
                         AND state = 'active' AND endpoint_id IS NULL RETURNING chat",
                        &args,
                    )
                    .await?;
                if rows.is_empty() {
                    return Err(missing());
                }
            }
        }
        let now = Instant::now();
        let launch = self.obj.reservations.get_mut(key).ok_or_else(missing)?;
        launch.endpoint_id = Some(id.to_owned());
        if !launch.active(now) {
            return Err(missing());
        }
        launch.rebind_by = None;
        launch.confirm_by = now + self.obj.chat_grace;
        Ok(())
    }

    pub(crate) async fn chat_endpoint_matches(&self, key: &HubChat, id: &str) -> bool {
        let Some(launch) = self.obj.reservations.get(key) else {
            return false;
        };
        let Ok(Some(row)) = self.by_id(id).await else {
            return false;
        };
        self.local_row(&row)
            && text(&row, "handle") == Some(launch.endpoint.as_str())
            && text(&row, "harness") == Some("obj-chat")
            && text(&row, "labels")
                .and_then(|v| serde_json::from_str::<Value>(v).ok())
                .is_some_and(|labels| labels["obj_chat"] == key.chat)
    }

    async fn close_bound_chat(&self, key: &HubChat) {
        if let Some(id) = self
            .obj
            .reservations
            .get(key)
            .and_then(|launch| launch.endpoint_id.as_deref())
            && self.chat_endpoint_matches(key, id).await
        {
            self.state.close_endpoint(id, 0);
        }
    }

    pub(crate) async fn stop_hub_chat(&mut self, key: &HubChat, at: i64) {
        let Some(launch) = self.obj.reservations.get_mut(key) else {
            return;
        };
        let first = launch.stopped_at.is_none();
        if first {
            launch.stopped_at = Some(at);
            launch.dirty = true;
        }
        self.obj.pending_chats.remove(key);
        if let Some(child) = locked(&self.obj.chats).get(&ChatId::Synced(key.clone())) {
            child.stop.notify_one();
        }
        if launch.dirty {
            let mut args = vec![SqlValue::Int(launch.stopped_at.unwrap_or(at))];
            args.extend(key.params());
            launch.dirty = self
                .store
                .all(
                    "UPDATE broker_chat_launches SET state = 'stopped', stopped_at = ?
                     WHERE hub = ? AND account = ? AND machine = ? AND chat = ?
                     AND state = 'active'",
                    &args,
                )
                .await
                .is_err();
            if launch.dirty {
                tracing::warn!("objectives: retrying a hub chat stop");
            }
        }
        if first {
            self.obj.chat_changed.notify_one();
        }
        self.close_bound_chat(key).await;
    }

    pub(crate) async fn expire_chats(&mut self, now: Instant, wall: i64) {
        let expired: Vec<_> = self
            .obj
            .reservations
            .iter()
            .filter(|(_, r)| r.dirty || (r.stopped_at.is_none() && !r.active(now)))
            .map(|(key, _)| key.clone())
            .collect();
        for key in expired {
            if self.obj.reservations[&key].stopped_at.is_none() {
                let report = self
                    .obj
                    .pending_chats
                    .get(&key)
                    .map(|chat| chat.report.clone())
                    .or_else(|| {
                        locked(&self.obj.chats)
                            .get(&ChatId::Synced(key.clone()))
                            .map(|child| child.report.clone())
                    });
                if let Some(report) = report {
                    report("chat confirmation timed out".into(), false);
                }
            }
            self.stop_hub_chat(&key, wall).await;
        }
    }

    pub(crate) async fn sweep_chat_markers(&mut self, now: i64) {
        let expired: Vec<_> = self
            .obj
            .reservations
            .iter()
            .filter(|(_, r)| !r.dirty && r.stopped_at.is_some_and(|at| at <= now - RETENTION_MS))
            .map(|(key, _)| key.clone())
            .collect();
        for key in expired {
            let last = !self
                .obj
                .reservations
                .keys()
                .any(|k| k != &key && k.chat == key.chat);
            let result = self
                .obj_atomic(async {
                    if last {
                        let hint = format!("hubchat:{}", key.chat);
                        if self.obj_state(&hint, None).await?.is_some() {
                            self.store
                                .all("DELETE FROM obj_host_state WHERE key = ?", &[s(hint)])
                                .await?;
                        }
                    }
                    self.store
                        .all(
                            "DELETE FROM broker_chat_launches WHERE hub = ? AND account = ?
                             AND machine = ? AND chat = ? AND state = 'stopped'",
                            &key.params(),
                        )
                        .await?;
                    Ok(())
                })
                .await;
            if result.is_ok() {
                self.obj.reservations.remove(&key);
            }
        }
    }
}

/// Independent of socket and RPC progress, including when no bridge is configured on restart.
pub(super) async fn watchdog(shared: Weak<Mutex<Core>>, changed: Arc<Notify>) {
    loop {
        let deadline = {
            let Some(shared) = shared.upgrade() else {
                return;
            };
            let mut core = shared.lock().await;
            if core.state.closing {
                return;
            }
            core.expire_chats(Instant::now(), now_ms()).await;
            core.sweep_chat_markers(now_ms()).await;
            let now = Instant::now();
            let wall = now_ms();
            core.obj
                .reservations
                .values()
                .map(|r| {
                    if r.dirty {
                        now + Duration::from_secs(1)
                    } else if let Some(at) = r.stopped_at {
                        let left = at.saturating_add(RETENTION_MS) - wall;
                        let wait = if left > 0 { left as u64 } else { 1000 };
                        now + Duration::from_millis(wait)
                    } else {
                        r.deadline()
                    }
                })
                .min()
        };
        match deadline {
            Some(due) => {
                tokio::select! {
                    _ = tokio::time::sleep_until(due) => {}
                    _ = changed.notified() => {}
                }
            }
            None => changed.notified().await,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Duration, GRACE, grace};
    use crate::objectives::test_hook_value;

    #[test]
    fn chat_grace_defaults_to_a_minute_unless_test_hooks_are_enabled() {
        let effective = |hooks: Option<&str>, raw: &str| {
            let value = test_hook_value(hooks, || Some(raw.to_owned()));
            grace(value.as_deref())
        };
        assert_eq!(GRACE, Duration::from_secs(60));
        assert_eq!(effective(None, "1000"), GRACE);
        assert_eq!(effective(Some("0"), "1000"), GRACE);
        for raw in ["", "0", "-1", "+1", "1.5", "1e3", "2147483648"] {
            assert_eq!(effective(Some("1"), raw), GRACE);
        }
        assert_eq!(effective(Some("1"), "1000"), Duration::from_millis(1000));
    }
}
