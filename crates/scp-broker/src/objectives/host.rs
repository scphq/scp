//! What the engine asks of the broker (the `ObjHost`), answered from the core lent to the engine's task for the call.
use std::str::FromStr;

use async_trait::async_trait;
use scp_core::protocol::{ErrorCode, LIMITS, RelayError};
use scp_objectives::engine::{
    MyAgents, ObjChatLaunch, ObjChatMessageOut, ObjChatStop, ObjDelivery, ObjEmitted,
    ObjEndpointState, ObjEndpointStatus, ObjHost, ObjRequest,
};
use scp_objectives::types::{
    ObjAgentStatus, ObjCaller, ObjPresence, ObjPrincipalKind, ObjPrincipalView,
};
use serde_json::{Map, Value, json};

use super::{ChatOut, Delivery, HUMAN_NAME, Outbox, Shared, lent, locked};
use crate::core::{Core, integer, now_ms, text, timestamp};
use crate::proto::RpcError;
use crate::store::{Row, SqlValue};
use crate::views::address;

fn s(value: impl Into<String>) -> SqlValue {
    SqlValue::Text(value.into())
}

fn opt(value: Option<&str>) -> SqlValue {
    value.map_or(SqlValue::Null, s)
}

fn gone(row: &Row) -> bool {
    text(row, "handle").is_some_and(crate::world::retired)
}

/// a broker error as the engine sees it: a failure of the broker's store stays a storage failure, so the engine aborts the change
/// rather than taking it for a refusal, and a refusal keeps its code and `retry_after`
pub(super) fn relay(error: RpcError) -> RelayError {
    let Some(data) = error.data else {
        return scp_objectives::engine::sql::storage(error.message);
    };
    let out = RelayError::new(data.code, error.message);
    match data.extra.get("retry_after").and_then(Value::as_u64) {
        Some(after) => out.with_retry(after),
        None => out,
    }
}

/// the short host name, the machine an endpoint of this broker runs on without a hub name
fn short_hostname() -> String {
    let mut buf = [0u8; 256];
    let ok = unsafe { libc::gethostname(buf.as_mut_ptr().cast(), buf.len()) } == 0;
    let name = if ok {
        let end = buf.iter().position(|b| *b == 0).unwrap_or(buf.len());
        String::from_utf8_lossy(&buf[..end]).into_owned()
    } else {
        String::new()
    };
    name.split('.').next().unwrap_or("").to_owned()
}

/// a per-recipient check a message from objectives fails: a pause, a rate, the policy or a full inbox
pub(crate) struct Refused {
    pub code: ErrorCode,
    pub message: String,
    pub retry: Option<i64>,
}

impl Core {
    /// the machine an endpoint of this broker runs on
    pub(crate) fn obj_machine(&self) -> Option<String> {
        self.federation
            .machine
            .clone()
            .or_else(|| Some(short_hostname()).filter(|m| !m.is_empty()))
    }

    /// presence as views show it: an offline in-process subagent whose root wakes is idle
    pub(crate) async fn obj_presence(&self, row: &Row, now: i64) -> Result<String, RpcError> {
        let presence = crate::views::presence(row, now);
        if presence == "offline" && self.root_wake(row, now).await?.is_some() {
            return Ok("idle".into());
        }
        Ok(presence.into())
    }

    /// a principal view: an endpoint of this broker
    pub(crate) async fn obj_principal(
        &self,
        id: &str,
    ) -> Result<Option<ObjPrincipalView>, RpcError> {
        let Some(row) = self.by_id(id).await? else {
            return Ok(None);
        };
        let kind = text(&row, "kind")
            .and_then(|k| ObjPrincipalKind::from_str(k).ok())
            .unwrap_or(ObjPrincipalKind::System);
        if gone(&row) {
            return Ok(Some(ObjPrincipalView {
                id: id.to_owned(),
                kind,
                address: None,
                name: "gone".into(),
                presence: None,
                harness: None,
                status: None,
            }));
        }
        let name = match kind {
            ObjPrincipalKind::Human => HUMAN_NAME.to_owned(),
            ObjPrincipalKind::System => "relay".to_owned(),
            _ => text(&row, "handle").unwrap_or_default().to_owned(),
        };
        let agent = kind == ObjPrincipalKind::Agent;
        let presence = if agent {
            ObjPresence::from_str(&self.obj_presence(&row, now_ms()).await?).ok()
        } else {
            None
        };
        Ok(Some(ObjPrincipalView {
            id: id.to_owned(),
            kind,
            address: Some(address(&row)),
            name,
            presence,
            harness: agent.then(|| text(&row, "harness").map(str::to_owned)),
            status: agent.then(|| {
                text(&row, "status_state").map(|state| ObjAgentStatus {
                    state: state.to_owned(),
                    note: text(&row, "status_note").unwrap_or_default().to_owned(),
                })
            }),
        }))
    }

    /// a principal from an endpoint id, an address or a handle; an id wins over a handle that spells it
    pub(crate) async fn obj_resolve(&self, input: &str) -> Result<Option<String>, RpcError> {
        if let Some(row) = self.by_id(input).await? {
            return Ok(text(&row, "id").map(str::to_owned));
        }
        Ok(self
            .lookup(input)
            .await
            .ok()
            .and_then(|row| text(&row, "id").map(str::to_owned)))
    }

    /// what objectives knows of an agent endpoint for wakes and side chats
    pub(crate) async fn obj_endpoint(
        &self,
        id: &str,
    ) -> Result<Option<ObjEndpointState>, RpcError> {
        let Some(row) = self.by_id(id).await? else {
            return Ok(None);
        };
        if text(&row, "kind") != Some("agent") {
            return Ok(None);
        }
        let now = now_ms();
        let presence = self.obj_presence(&row, now).await?;
        let wake = match text(&row, "hibernate") {
            Some(provider) => Some(format!("hook:{provider}")),
            None => crate::wake::wake_of(&row).map(str::to_owned),
        };
        let grace = self.cap("restartGraceS", LIMITS.restart_grace_s) * 1000;
        let waking = crate::wake::wake_of(&row).is_some()
            && (integer(&row, "wakers").unwrap_or(0) > 0
                || integer(&row, "waker_left").unwrap_or(0) >= now - grace);
        let offline_since = integer(&row, "last_seen")
            .or_else(|| integer(&row, "created_at"))
            .unwrap_or(0)
            .max(integer(&row, "hook_seen").unwrap_or(0));
        let revive = crate::hibernate::revive_record(text(&row, "wake_ref"));
        let revived = |key: &str| {
            revive
                .as_ref()
                .and_then(|r| r.get(key))
                .and_then(Value::as_str)
                .map(str::to_owned)
        };
        let revivable = crate::hibernate::revivable(&row);
        let live = text(&row, "harness_session").is_some();
        let own = |key: &str| text(&row, key).map(str::to_owned);
        Ok(Some(ObjEndpointState {
            stale: presence == "offline"
                && wake.is_none()
                && !revivable
                && offline_since < now - LIMITS.handle_bound_s as i64 * 1000,
            presence,
            status: text(&row, "status_state").map(|state| ObjEndpointStatus {
                state: state.to_owned(),
                note: text(&row, "status_note").unwrap_or_default().to_owned(),
            }),
            status_at: integer(&row, "last_seen").and_then(timestamp),
            revivable,
            wake,
            waking,
            declined: own("wake_declined"),
            retired: gone(&row),
            title: own("title"),
            machine: self.obj_machine(),
            harness: if live {
                own("harness")
            } else {
                revived("harness").or_else(|| own("harness"))
            },
            session: own("harness_session").or_else(|| revived("session")),
            transcript: own("harness_transcript"),
            cwd: if live {
                own("cwd")
            } else {
                revived("cwd").or_else(|| own("cwd"))
            },
        }))
    }

    /// a local agent a hub's or provider's side chat starts from, by id or handle, with its harness session
    pub(crate) async fn obj_local_source(
        &self,
        reference: &str,
    ) -> Result<Option<(String, ObjEndpointState)>, RpcError> {
        let row = match self.by_id(reference).await? {
            Some(row) => Some(row),
            None => {
                let handle = reference.rsplit('/').next().unwrap_or(reference);
                self.by_handle(handle).await?
            }
        };
        let Some(row) = row.filter(|r| text(r, "kind") == Some("agent") && self.local_row(r))
        else {
            return Ok(None);
        };
        let id = text(&row, "id").unwrap_or_default().to_owned();
        Ok(self.obj_endpoint(&id).await?.map(|state| (id, state)))
    }

    /// the per-recipient checks of a message from `sender` to `recipient`, never the scope decision
    pub(crate) async fn obj_refusal(
        &self,
        sender: &Row,
        recipient: &Row,
        now: i64,
    ) -> Result<Option<Refused>, RpcError> {
        let from = text(sender, "id").unwrap_or_default();
        let to = text(recipient, "id").unwrap_or_default();
        let until = self
            .store
            .all(
                "SELECT until FROM blocks WHERE pair = ? AND until > ?",
                &[s(crate::limits::pair_key(from, to)), SqlValue::Int(now)],
            )
            .await?
            .first()
            .and_then(|r| integer(r, "until"));
        if let Some(r) = self.pair_refusal(sender, recipient, until, now).await? {
            return Ok(Some(Refused {
                code: r.code,
                message: r.message,
                retry: r.retry_after,
            }));
        }
        let second = address(recipient);
        if let Some(refusal) = self.policy_refusal(sender, recipient).await? {
            return Ok(Some(Refused {
                code: ErrorCode::PolicyRefused,
                message: format!("{refusal} ({second})"),
                retry: None,
            }));
        }
        let unacked = self
            .store
            .all(
                "SELECT COUNT(*) AS n FROM deliveries WHERE endpoint = ? AND acked_at IS NULL AND expires_at > ?",
                &[s(to), SqlValue::Int(now)],
            )
            .await?
            .first()
            .and_then(|r| integer(r, "n"))
            .unwrap_or(0);
        if unacked >= LIMITS.inbox_max as i64 {
            return Ok(Some(Refused {
                code: ErrorCode::InboxFull,
                message: format!("{second} has {unacked} unread messages"),
                retry: None,
            }));
        }
        Ok(None)
    }

    async fn obj_human_row(&self) -> Result<Row, RpcError> {
        let id = self.human_id().await?.ok_or_else(RpcError::internal)?;
        self.must_endpoint(&id).await
    }

    /// a loud event as one status message to each agent, via the item topic; a refused recipient is skipped
    pub(crate) async fn obj_deliver(
        &self,
        d: &ObjDelivery,
        outbox: &Shared<Outbox>,
    ) -> Result<(), RpcError> {
        let sender = match self.by_id(&d.actor).await? {
            Some(row) => row,
            None => self.obj_human_row().await?,
        };
        let sender_id = text(&sender, "id").unwrap_or_default().to_owned();
        let now = now_ms();
        let mut accepted = Vec::new();
        for id in &d.to {
            let Some(row) = self.by_id(id).await? else {
                continue;
            };
            if text(&row, "kind") != Some("agent") || gone(&row) || id == &sender_id {
                continue;
            }
            if self.obj_refusal(&sender, &row, now).await?.is_some() {
                continue;
            }
            accepted.push(row);
        }
        if accepted.is_empty() {
            return Ok(());
        }
        let id = crate::messages::new_id("msg", now);
        let expires = now + LIMITS.ttl_default_s as i64 * 1000;
        let obj = serde_json::to_string(&d.obj).map_err(|_| RpcError::internal())?;
        let endpoints: Vec<String> = accepted
            .iter()
            .map(|row| text(row, "id").unwrap_or_default().to_owned())
            .collect();
        self.obj_atomic(async {
            self.store.all(
                "INSERT INTO messages (id, thread, reply_to, kind, from_ep, to_addr, body, mime, data_class, attachments, hop, created_at, expires_at, sender_tty, require_reply, link_parent, via, topic_seq, obj) VALUES (?, ?, NULL, 'status', ?, ?, ?, 'text/plain', 'public', '[]', 0, ?, ?, NULL, NULL, NULL, ?, NULL, ?)",
                &[s(&id), s(format!("obj:{}", d.obj.item)), s(&sender_id), s(&d.via), s(&d.text), SqlValue::Int(now), SqlValue::Int(expires), s(&d.via), s(obj)],
            ).await?;
            for to in &endpoints {
                self.insert_delivery(&id, to, expires).await?;
            }
            Ok(())
        })
        .await?;
        outbox
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .deliveries
            .push(Delivery {
                id,
                from: address(&sender),
                endpoints,
                addresses: accepted.iter().map(address).collect(),
                via: Some(d.via.clone()),
            });
        Ok(())
    }

    /// an ask, a wake or a chat turn from objectives: one message past the per-recipient checks, and for an agent sender its scope
    pub(crate) async fn obj_request(
        &self,
        d: &ObjRequest,
        outbox: &Shared<Outbox>,
    ) -> Result<String, RpcError> {
        let sender = match self.by_id(&d.actor).await? {
            Some(row) if text(&row, "kind") == Some("agent") => row,
            _ => self.obj_human_row().await?,
        };
        let row = self
            .by_id(&d.to)
            .await?
            .filter(|r| text(r, "kind") == Some("agent") && !gone(r))
            .ok_or_else(|| RpcError::new(ErrorCode::NotFound, format!("no endpoint {}", d.to)))?;
        let now = now_ms();
        let agent = text(&sender, "kind") == Some("agent");
        let (from, to) = (
            text(&sender, "id").unwrap_or_default().to_owned(),
            text(&row, "id").unwrap_or_default().to_owned(),
        );
        if agent && !self.world().await?.may_message(&from, &to, false, false) {
            return Err(RpcError::new(
                ErrorCode::NotFound,
                format!(
                    "{} is not reachable from {}",
                    address(&row),
                    address(&sender)
                ),
            ));
        }
        if let Some(refused) = self.obj_refusal(&sender, &row, now).await? {
            let mut error = RpcError::new(refused.code, refused.message);
            if let (Some(after), Some(data)) =
                (refused.retry.filter(|v| *v > 0), error.data.as_mut())
            {
                data.extra.insert("retry_after".into(), json!(after));
            }
            return Err(error);
        }
        let tree = crate::core::Core::tree_of(&sender);
        if agent {
            self.tree_guard(&sender, 1, now, &[address(&row)], None)
                .await?;
        }
        let id = crate::messages::new_id("msg", now);
        let expires = now + LIMITS.ttl_default_s as i64 * 1000;
        let obj = d
            .obj
            .as_ref()
            .map(|o| serde_json::to_string(o).unwrap_or_default());
        let to_addr = d.via.clone().unwrap_or_else(|| address(&row));
        self.obj_atomic(async {
            self.store.all(
                "INSERT INTO messages (id, thread, reply_to, kind, from_ep, to_addr, body, mime, data_class, attachments, hop, created_at, expires_at, sender_tty, require_reply, link_parent, via, topic_seq, obj) VALUES (?, ?, NULL, ?, ?, ?, ?, 'text/plain', 'public', '[]', 0, ?, ?, NULL, NULL, NULL, ?, NULL, ?)",
                &[s(&id), s(&d.thread), s(&d.kind), s(&from), s(to_addr), s(&d.text), SqlValue::Int(now), SqlValue::Int(expires), opt(d.via.as_deref()), opt(obj.as_deref())],
            ).await?;
            self.insert_delivery(&id, &to, expires).await?;
            self.store
                .all(
                    "INSERT INTO pair_events (from_ep, to_ep, at) VALUES (?, ?, ?)",
                    &[s(&from), s(&to), SqlValue::Int(now)],
                )
                .await?;
            if agent {
                self.store
                    .all(
                        "INSERT INTO tree_events (tree, at) VALUES (?, ?)",
                        &[s(tree), SqlValue::Int(now)],
                    )
                    .await?;
            }
            Ok(())
        })
        .await?;
        outbox
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .deliveries
            .push(Delivery {
                id: id.clone(),
                from: address(&sender),
                endpoints: vec![to],
                addresses: vec![address(&row)],
                via: d.via.clone(),
            });
        Ok(id)
    }

    /// writes that stand or fall together: under a savepoint inside the broker's open transaction, else in a transaction of their own
    pub(super) async fn obj_atomic(
        &self,
        work: impl std::future::Future<Output = Result<(), RpcError>>,
    ) -> Result<(), RpcError> {
        static SAVEPOINT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        if crate::store::active(self.store.as_ref()).is_none() {
            return crate::store::transaction(self.store.clone(), work).await;
        }
        let name = format!(
            "obj_request_{}",
            SAVEPOINT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        );
        self.store.all(&format!("SAVEPOINT {name}"), &[]).await?;
        let out = work.await;
        if out.is_err() {
            self.store.all(&format!("ROLLBACK TO {name}"), &[]).await?;
        }
        self.store.all(&format!("RELEASE {name}"), &[]).await?;
        out
    }

    /// deletes a purged side chat's thread: its ordinary messages and their deliveries
    pub(crate) async fn obj_purge_thread(&self, thread: &str) -> Result<(), RpcError> {
        if !thread.starts_with("chat:") {
            return Ok(());
        }
        self.store
            .all(
                "DELETE FROM deliveries WHERE message_id IN (SELECT id FROM messages WHERE thread = ?)",
                &[s(thread)],
            )
            .await?;
        self.store
            .all("DELETE FROM messages WHERE thread = ?", &[s(thread)])
            .await?;
        Ok(())
    }

    /// changes when the principal records may have: an endpoint came, went, moved or was renamed, its harness session moved, or a
    /// group membership or an admin grant changed
    pub(crate) async fn obj_principal_stamp(&self) -> Result<String, RpcError> {
        let row = self.store.all(
            "SELECT (SELECT COUNT(*) FROM endpoints) AS n, (SELECT MAX(created_at) FROM endpoints) AS at, (SELECT COUNT(*) FROM group_members) AS g, (SELECT COUNT(*) FROM admins WHERE revoked_at IS NULL) AS a, (SELECT group_concat(name || '=' || COALESCE(id, ''), ',') FROM groups) AS ids",
            &[],
        ).await?.into_iter().next().unwrap_or_default();
        let mut shape: Vec<String> = self
            .store
            .all(
                "SELECT id, handle, parent_ep, tree, json_array(harness, harness_session, harness_transcript, cwd, wake_ref) AS session FROM endpoints WHERE kind IN ('agent', 'human') ORDER BY id",
                &[],
            )
            .await?
            .iter()
            .map(|r| {
                format!(
                    "{}/{}/{}/{}/{}",
                    text(r, "id").unwrap_or_default(),
                    text(r, "handle").unwrap_or_default(),
                    text(r, "parent_ep").unwrap_or_default(),
                    text(r, "tree").unwrap_or_default(),
                    text(r, "session").unwrap_or_default()
                )
            })
            .collect();
        shape.extend(
            self.store
                .all(
                    "SELECT subject, scope_kind, scope, scope_id FROM admins WHERE revoked_at IS NULL ORDER BY subject, scope_kind, scope, scope_id",
                    &[],
                )
                .await?
                .iter()
                .map(|a| {
                    format!(
                        "admin:{}/{}/{}/{}",
                        text(a, "subject").unwrap_or_default(),
                        text(a, "scope_kind").unwrap_or_default(),
                        text(a, "scope").unwrap_or_default(),
                        text(a, "scope_id").unwrap_or_default()
                    )
                }),
        );
        shape.extend(
            self.store
                .all(
                    "SELECT name, endpoint FROM group_members ORDER BY name, endpoint",
                    &[],
                )
                .await?
                .iter()
                .map(|g| {
                    format!(
                        "group:{}/{}",
                        text(g, "name").unwrap_or_default(),
                        text(g, "endpoint").unwrap_or_default()
                    )
                }),
        );
        let js = |key: &str| match row.get(key) {
            Some(SqlValue::Int(v)) => v.to_string(),
            Some(SqlValue::Real(v)) => v.to_string(),
            Some(SqlValue::Text(v)) => v.clone(),
            _ => "null".to_owned(),
        };
        Ok(format!(
            "{}:{}:{}:{}:{}:{}",
            js("n"),
            js("at"),
            js("g"),
            js("a"),
            js("ids"),
            crate::claims::hash(&shape.join(","))
        ))
    }

    /// the principals an external provider needs to enforce section 21.6: this broker's endpoints with their spawn parent, tree, groups
    /// and the trees and groups they administer, presence and wake state
    pub(crate) async fn obj_principal_records(
        &self,
        limit: i64,
    ) -> Result<Vec<Map<String, Value>>, RpcError> {
        let rows = self
            .store
            .all(
                "SELECT * FROM endpoints WHERE kind IN ('agent', 'human') AND substr(handle, 1, 6) != '_gone_' ORDER BY id LIMIT ?",
                &[SqlValue::Int(limit)],
            )
            .await?;
        let world = self.world().await?;
        let now = now_ms();
        let mut out = Vec::new();
        for row in rows {
            let id = text(&row, "id").unwrap_or_default().to_owned();
            let admin: Vec<_> = world
                .admin_rows(&id)
                .filter(|a| a.scope_kind == "tree" || (a.scope_kind == "group" && !world.stale(a)))
                .collect();
            let view = self.obj_principal(&id).await?;
            let kind = text(&row, "kind").unwrap_or_default();
            let groups: Vec<String> = self
                .store
                .all(
                    "SELECT name FROM group_members WHERE endpoint = ?",
                    &[s(&id)],
                )
                .await?
                .iter()
                .filter_map(|g| text(g, "name").map(str::to_owned))
                .collect();
            let mut record = json!({
                "id": id,
                "kind": kind,
                "address": view.as_ref().and_then(|v| v.address.clone()),
                "name": view.as_ref().map_or_else(|| text(&row, "handle").unwrap_or_default().to_owned(), |v| v.name.clone()),
                "parent": text(&row, "parent_ep"),
                "tree": text(&row, "tree").unwrap_or(&id),
                "groups": groups,
                "admin_trees": admin.iter().filter(|a| a.scope_kind == "tree").map(|a| a.scope.clone()).collect::<Vec<_>>(),
                "admin_groups": admin.iter().filter(|a| a.scope_kind != "tree").map(|a| a.scope.clone()).collect::<Vec<_>>(),
                "steward": kind == "human",
            });
            let state = if kind == "agent" {
                self.obj_endpoint(&id).await?
            } else {
                None
            };
            match state {
                Some(state) => record["endpoint"] = json!(state),
                None => record["presence"] = json!(self.obj_presence(&row, now).await?),
            }
            if let Value::Object(record) = record {
                out.push(record);
            }
        }
        Ok(out)
    }
}

/// The engine's host: the broker's core, lent to the engine's task for each call ([`super::lent`]).
pub struct BrokerHost {
    pub(super) outbox: Shared<Outbox>,
}

impl BrokerHost {
    /// a host write the open change made failed: the change fails with it ([`super::sql::BrokerSql`])
    fn fail(&self, what: &str, error: Option<RpcError>) {
        if let Some(error) = error {
            tracing::warn!(%error, "objectives host: {what} failed");
            locked(&self.outbox).failed = Some(format!("{what}: {error}"));
        }
    }

    fn push(&self, chat: ChatOut) {
        self.outbox
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .chats
            .push(chat);
    }
}

fn logged<T>(what: &str, result: Result<T, RpcError>) -> Option<T> {
    result
        .map_err(|error| tracing::warn!(%error, "objectives host: {what} failed"))
        .ok()
}

#[async_trait]
impl ObjHost for BrokerHost {
    fn home(&self) -> String {
        "local".into()
    }

    fn is_home(&self, segment: &str) -> bool {
        segment == "local"
            || segment == "me"
            || segment == HUMAN_NAME
            || lent().is_some_and(|core| core.is_local_user(segment))
    }

    fn now(&self) -> i64 {
        now_ms()
    }

    fn hash(&self, value: &str) -> String {
        crate::claims::hash(value)
    }

    async fn principal(&self, id: &str) -> Option<ObjPrincipalView> {
        logged("principal", lent()?.obj_principal(id).await).flatten()
    }

    async fn resolve(&self, input: &str) -> Option<String> {
        logged("resolve", lent()?.obj_resolve(input).await).flatten()
    }

    async fn ancestors(&self, endpoint: &str) -> Vec<String> {
        let Some(core) = lent() else {
            return Vec::new();
        };
        let Some(Some(row)) = logged("ancestors", core.by_id(endpoint).await) else {
            return Vec::new();
        };
        logged("ancestors", core.ancestors(&row).await).unwrap_or_default()
    }

    async fn authority(&self, a: &str, b: &str) -> bool {
        let Some(core) = lent() else {
            return false;
        };
        let (Some(Some(w)), Some(Some(d))) = (
            logged("authority", core.by_id(a).await),
            logged("authority", core.by_id(b).await),
        ) else {
            return false;
        };
        text(&w, "kind") == Some("agent")
            && logged("authority", core.authority(&w, &d).await).unwrap_or(false)
    }

    async fn steward(&self, principal: &str) -> bool {
        let Some(core) = lent() else {
            return false;
        };
        logged("steward", core.by_id(principal).await)
            .flatten()
            .is_some_and(|row| text(&row, "kind") == Some("human"))
    }

    async fn my_agents(&self, _caller: &ObjCaller) -> MyAgents {
        MyAgents::All
    }

    fn secret(&self, text: &str) -> Option<String> {
        crate::scrub::find_secret(text).map(str::to_owned)
    }

    async fn deliver(&self, delivery: ObjDelivery) -> Result<(), RelayError> {
        let core = lent().ok_or_else(|| {
            RelayError::new(
                ErrorCode::Unavailable,
                "the relay broker is not serving this call",
            )
        })?;
        core.obj_deliver(&delivery, &self.outbox)
            .await
            .map(|_| ())
            .map_err(relay)
    }

    async fn endpoint(&self, id: &str) -> Option<ObjEndpointState> {
        logged("endpoint", lent()?.obj_endpoint(id).await).flatten()
    }

    async fn request(&self, request: ObjRequest) -> Result<String, RelayError> {
        let core = lent().ok_or_else(|| {
            RelayError::new(
                ErrorCode::Unavailable,
                "the relay broker is not serving this call",
            )
        })?;
        core.obj_request(&request, &self.outbox)
            .await
            .map_err(relay)
    }

    fn redact(&self, text: &str) -> String {
        crate::scrub::redact_secrets(text)
    }

    async fn start_chat(&self, chat: ObjChatLaunch) -> Result<(), RelayError> {
        self.push(ChatOut::Start(chat));
        Ok(())
    }

    async fn chat_message(&self, message: ObjChatMessageOut) -> Result<(), RelayError> {
        self.push(ChatOut::Message(message));
        Ok(())
    }

    async fn purge_thread(&self, thread: &str) -> Result<(), RelayError> {
        let failed = match lent() {
            Some(core) => core.obj_purge_thread(thread).await.err(),
            None => Some(RpcError::internal()),
        };
        self.fail("purge", failed);
        Ok(())
    }

    async fn end_chat(&self, chat: ObjChatStop) -> Result<(), RelayError> {
        self.push(ChatOut::End(chat));
        Ok(())
    }

    async fn emit(&self, event: ObjEmitted) -> Result<(), RelayError> {
        self.outbox
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .events
            .push(event);
        Ok(())
    }
}
