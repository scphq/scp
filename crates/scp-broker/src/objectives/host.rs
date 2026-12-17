//! What the engine asks of the broker (the `ObjHost`), answered from the core lent to the engine's task for the call.
use std::collections::{HashMap, HashSet, VecDeque};
use std::str::FromStr;
use std::sync::Arc;

use async_trait::async_trait;
use scp_core::protocol::{ErrorCode, LIMITS, RelayError};
use scp_objectives::engine::{
    MyAgents, ObjChatLaunch, ObjChatMessageOut, ObjChatStop, ObjDelivery, ObjEmitted,
    ObjEndpointState, ObjEndpointStatus, ObjHost, ObjRequest, Res, ReviewHost, ReviewPin,
    ReviewPlacement, ReviewPrincipal, sql::storage,
};
use scp_objectives::types::{
    ObjAgentStatus, ObjCaller, ObjPresence, ObjPrincipalKind, ObjPrincipalView,
};
use serde_json::{Map, Value, json};

use super::{
    ChatOut, Delivery, Directory, HUMAN_NAME, Outbox, ReviewDriver, Shared, lent, locked,
    unavailable,
};
use crate::core::{Core, integer, now_ms, text, timestamp};
use crate::proto::RpcError;
use crate::store::{Row, SqlValue};
use crate::views::address;
use crate::world::{DEPTH_MAX, HUMAN_HANDLE};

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
        return storage(error.message);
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
        self.obj_view(&row, id, kind).await.map(Some)
    }

    async fn obj_view(
        &self,
        row: &Row,
        id: &str,
        kind: ObjPrincipalKind,
    ) -> Result<ObjPrincipalView, RpcError> {
        if gone(row) {
            return Ok(ObjPrincipalView {
                id: id.to_owned(),
                kind,
                address: None,
                name: "gone".into(),
                presence: None,
                harness: None,
                status: None,
            });
        }
        let name = match kind {
            ObjPrincipalKind::Human => HUMAN_NAME.to_owned(),
            ObjPrincipalKind::System => "relay".to_owned(),
            _ => text(row, "handle").unwrap_or_default().to_owned(),
        };
        let agent = kind == ObjPrincipalKind::Agent;
        let presence = if agent {
            Some(
                ObjPresence::from_str(&self.obj_presence(row, now_ms()).await?)
                    .map_err(|_| RpcError::internal())?,
            )
        } else {
            None
        };
        Ok(ObjPrincipalView {
            id: id.to_owned(),
            kind,
            address: Some(address(row)),
            name,
            presence,
            harness: agent.then(|| text(row, "harness").map(str::to_owned)),
            status: agent.then(|| {
                text(row, "status_state").map(|state| ObjAgentStatus {
                    state: state.to_owned(),
                    note: text(row, "status_note").unwrap_or_default().to_owned(),
                })
            }),
        })
    }

    /// An endpoint id wins over a handle that spells it.
    async fn obj_resolved_row(&self, input: &str) -> Result<Option<Row>, RpcError> {
        if let Some(row) = self.by_id(input).await? {
            return Ok(Some(row));
        }
        match self.lookup(input).await {
            Ok(row) => Ok(Some(row)),
            Err(error) if super::code_of(&error) == ErrorCode::NotFound => Ok(None),
            Err(error) => Err(error),
        }
    }

    pub(crate) async fn obj_resolve(&self, input: &str) -> Result<Option<String>, RpcError> {
        self.obj_resolved_row(input)
            .await?
            .map(|row| required(&row, "id").map(str::to_owned).map_err(super::rpc))
            .transpose()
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
            .map(|r| integer(r, "until").ok_or_else(RpcError::internal))
            .transpose()?;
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
            .ok_or_else(RpcError::internal)?;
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
        let row = self
            .by_handle(HUMAN_HANDLE)
            .await?
            .ok_or_else(RpcError::internal)?;
        if local_kind(&row).map_err(super::rpc)? != Some(ObjPrincipalKind::Human) {
            return Err(RpcError::internal());
        }
        Ok(row)
    }

    async fn obj_recipient(&self, id: &str) -> Result<Option<Row>, RpcError> {
        let Some(row) = self.by_id(id).await? else {
            return Ok(None);
        };
        let kind = endpoint_kind(&row).map_err(super::rpc)?;
        Ok((kind == ObjPrincipalKind::Agent && !gone(&row)).then_some(row))
    }

    /// a loud event as one status message to each agent, via the item topic; a refused recipient is skipped
    pub(crate) async fn obj_deliver(
        &self,
        d: &ObjDelivery,
        outbox: &Shared<Outbox>,
    ) -> Result<(), RpcError> {
        self.obj_status(d, outbox).await.map(|_| ())
    }

    async fn obj_status(&self, d: &ObjDelivery, outbox: &Shared<Outbox>) -> Result<bool, RpcError> {
        let sender = match self.by_id(&d.actor).await? {
            Some(row) => row,
            None => self.obj_human_row().await?,
        };
        let sender_id = text(&sender, "id").unwrap_or_default().to_owned();
        let now = now_ms();
        let mut accepted = Vec::new();
        for id in &d.to {
            let Some(row) = self.obj_recipient(id).await? else {
                continue;
            };
            if id == &sender_id || self.obj_refusal(&sender, &row, now).await?.is_some() {
                continue;
            }
            accepted.push(row);
        }
        if accepted.is_empty() {
            return Ok(false);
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
        locked(outbox).deliveries.push(Delivery::status(
            id,
            address(&sender),
            endpoints,
            accepted.iter().map(address).collect(),
            Some(d.via.clone()),
        ));
        Ok(true)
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
            .obj_recipient(&d.to)
            .await?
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
            .map(serde_json::to_string)
            .transpose()
            .map_err(|_| RpcError::internal())?;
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
        locked(outbox).deliveries.push(Delivery::status(
            id.clone(),
            address(&sender),
            vec![to],
            vec![address(&row)],
            d.via.clone(),
        ));
        Ok(id)
    }

    /// writes that stand or fall together: under a savepoint inside the broker's open transaction, else in a transaction of their own
    pub(super) async fn obj_atomic(
        &self,
        work: impl std::future::Future<Output = Result<(), RpcError>>,
    ) -> Result<(), RpcError> {
        if crate::store::active_key(self.store.as_ref()).is_some() {
            return self.obj_savepoint(work).await;
        }
        self.obj_directory().run(work).await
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
pub(super) struct BrokerHost {
    outbox: Shared<Outbox>,
    directory: Arc<Directory>,
    driver: ReviewDriver,
}

impl BrokerHost {
    pub(super) fn new(
        outbox: Shared<Outbox>,
        directory: Arc<Directory>,
        driver: ReviewDriver,
    ) -> Self {
        Self {
            outbox,
            directory,
            driver,
        }
    }

    fn core(&self) -> Res<&Core> {
        let core = lent().ok_or_else(unavailable)?;
        if !Arc::ptr_eq(&core.obj.directory, &self.directory)
            || !Arc::ptr_eq(&core.obj.outbox, &self.outbox)
            || (crate::store::has_active() && core.obj.engine.sql().in_transaction() != Some(true))
        {
            return Err(unavailable());
        }
        self.directory.check()?;
        Ok(core)
    }

    fn delivery_queue(&self, core: &Core) -> Res<Shared<Outbox>> {
        if crate::store::has_active() {
            core.enlisted_outbox()
        } else {
            Ok(self.outbox.clone())
        }
    }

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

fn optional<'a>(row: &'a Row, key: &str) -> Res<Option<&'a str>> {
    match row.get(key) {
        Some(SqlValue::Null) => Ok(None),
        Some(SqlValue::Text(value)) if !value.contains('\0') => Ok(Some(value)),
        _ => Err(unavailable()),
    }
}

fn required<'a>(row: &'a Row, key: &str) -> Res<&'a str> {
    optional(row, key)?
        .filter(|value| !value.trim().is_empty())
        .ok_or_else(unavailable)
}

fn endpoint_kind(row: &Row) -> Res<ObjPrincipalKind> {
    required(row, "id")?;
    required(row, "handle")?;
    optional(row, "remote")?;
    match required(row, "kind")? {
        "contact" => Ok(ObjPrincipalKind::System),
        kind => kind.parse().map_err(|_| unavailable()),
    }
}

fn local_kind(row: &Row) -> Res<Option<ObjPrincipalKind>> {
    let kind = endpoint_kind(row)?;
    let id = required(row, "id")?;
    Ok((Core::is_local_row(row)
        && id != "system"
        && !id.starts_with("contact:")
        && matches!(kind, ObjPrincipalKind::Agent | ObjPrincipalKind::Human))
    .then_some(kind))
}

fn depth(row: &Row) -> Res<Option<u32>> {
    match row.get("depth") {
        Some(SqlValue::Null) => Ok(None),
        Some(SqlValue::Int(n)) => u32::try_from(*n).map(Some).map_err(|_| unavailable()),
        _ => Err(unavailable()),
    }
}

fn parents(row: &Row) -> Res<(Option<&str>, Option<&str>)> {
    let parent = optional(row, "parent_ep")?;
    let linked = optional(row, "parent_addr")?;
    if parent.is_some_and(|id| id.trim().is_empty())
        || linked.is_some_and(|key| !crate::bridge::valid_remote(key))
    {
        return Err(unavailable());
    }
    Ok((parent, linked))
}

/// A linked root retains the depth of its own machine's tree.
async fn review_path(core: &Core, endpoint: &str) -> Res<ReviewPlacement> {
    let Some(start) = core.endpoint(endpoint).await.map_err(relay)? else {
        return Ok(ReviewPlacement::default());
    };
    let (parent, linked) = parents(&start)?;
    let mut path = ReviewPlacement {
        depth: depth(&start)?,
        parent_ep: parent.map(str::to_owned),
        parent_addr: linked.map(str::to_owned),
        complete: true,
        ancestors: Vec::new(),
    };
    let mut ids = HashSet::from([endpoint.to_owned()]);
    let mut keys = HashSet::new();
    let mut queue = VecDeque::from([(start, 0usize)]);
    while let Some((row, distance)) = queue.pop_front() {
        let (parent, linked) = parents(&row)?;
        let tree = optional(&row, "tree")?;
        let here = depth(&row)?;
        path.complete &= endpoint_kind(&row)? == ObjPrincipalKind::Agent
            && !gone(&row)
            && distance <= DEPTH_MAX
            && here.is_some_and(|d| (d == 0) == parent.is_none())
            && (parent.is_some() || tree.is_none() || tree == text(&row, "id"))
            && !(parent.is_some() && linked.is_some());
        if let Some(key) = core.key_of(&row)
            && !keys.insert(key)
        {
            path.complete = false;
            continue;
        }
        for (reference, across) in [(parent, false), (linked, true)] {
            let Some(reference) = reference else { continue };
            let next = if across {
                core.by_key(reference).await.map_err(relay)?.map(Arc::new)
            } else {
                core.endpoint(reference).await.map_err(relay)?
            };
            let Some(next) = next else {
                path.complete = false;
                continue;
            };
            let id = required(&next, "id")?;
            if across {
                path.complete &= core.key_of(&next).as_deref() == Some(reference);
            } else {
                path.complete &= depth(&next)?.and_then(|d| d.checked_add(1)) == here;
            }
            if !ids.insert(id.to_owned()) {
                path.complete = false;
                continue;
            }
            path.ancestors.push(id.to_owned());
            queue.push_back((next, distance + 1));
        }
    }
    Ok(path)
}

/// World skips undecodable scope rows. They cannot establish independence.
fn check_scope(scope: &crate::endpoints::ScopeRows) -> Res<()> {
    for row in &scope.admins {
        required(row, "subject")?;
        required(row, "scope")?;
        optional(row, "scope_id")?;
        if !matches!(required(row, "scope_kind")?, "tree" | "group") {
            return Err(unavailable());
        }
    }
    for row in &scope.groups {
        required(row, "name")?;
        required(row, "owner")?;
        required(row, "id")?;
        optional(row, "tree")?;
    }
    for row in &scope.members {
        required(row, "name")?;
        required(row, "endpoint")?;
    }
    Ok(())
}

type Children<'a> = HashMap<&'a str, Vec<&'a str>>;

fn review_children<'a>(core: &Core, rows: &'a crate::endpoints::Rows) -> Res<Option<Children<'a>>> {
    #[cfg(test)]
    core.obj
        .directory
        .walks
        .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let mut keys = HashMap::new();
    for (id, row) in rows.iter() {
        endpoint_kind(row)?;
        if let Some(key) = core.key_of(row)
            && keys.insert(key, id.as_str()).is_some()
        {
            return Ok(None);
        }
    }
    let mut children: HashMap<&str, Vec<&str>> = HashMap::new();
    for (id, row) in rows.iter() {
        let (parent, linked) = parents(row)?;
        if let Some(parent) = parent {
            if !rows.contains_key(parent) {
                return Ok(None);
            }
            children.entry(parent).or_default().push(id);
        }
        if let Some(link) = linked {
            let Some(&parent) = keys.get(link) else {
                return Ok(None);
            };
            children.entry(parent).or_default().push(id);
        }
    }
    Ok(Some(children))
}

fn below(children: &mut Children<'_>, changed: &[String]) -> Vec<String> {
    let mut queue: VecDeque<_> = changed.iter().map(String::as_str).collect();
    let mut seen: HashSet<_> = queue.iter().copied().collect();
    let mut out = Vec::new();
    while let Some(id) = queue.pop_front() {
        for child in children.remove(id).unwrap_or_default() {
            if seen.insert(child) {
                out.push(child.to_owned());
                queue.push_back(child);
            }
        }
    }
    out
}

#[async_trait]
impl ReviewHost for BrokerHost {
    async fn pin(&self) -> Res<Box<dyn ReviewPin>> {
        self.directory.pin().await
    }

    fn identity_revision(&self) -> Res<u64> {
        self.core()?;
        self.directory.revision()
    }

    async fn controller(&self, principal: &str) -> Res<Option<String>> {
        let core = self.core()?;
        let Some(row) = core.endpoint(principal).await.map_err(relay)? else {
            return Ok(None);
        };
        match local_kind(&row)? {
            Some(ObjPrincipalKind::Human) => Ok(Some(required(&row, "id")?.to_owned())),
            Some(ObjPrincipalKind::Agent) => {
                let Some(human) = core.by_handle(HUMAN_HANDLE).await.map_err(relay)? else {
                    return Ok(None);
                };
                if local_kind(&human)? != Some(ObjPrincipalKind::Human) {
                    return Err(unavailable());
                }
                Ok(Some(required(&human, "id")?.to_owned()))
            }
            _ => Ok(None),
        }
    }

    async fn resolve_home(&self, _caller: &ObjCaller, input: &str) -> Res<Option<String>> {
        let core = self.core()?;
        if matches!(input, "" | "me" | "system")
            || input.starts_with("contact:")
            || input
                .split_once('/')
                .is_some_and(|(home, _)| !core.is_local_user(home))
        {
            return Ok(None);
        }
        let Some(row) = core.obj_resolved_row(input).await.map_err(relay)? else {
            return Ok(None);
        };
        if local_kind(&row)?.is_none() {
            return Ok(None);
        }
        Ok(Some(required(&row, "id")?.to_owned()))
    }

    async fn principal_facts(&self, id: &str) -> Res<Option<ReviewPrincipal>> {
        let core = self.core()?;
        let Some(row) = core.endpoint(id).await.map_err(relay)? else {
            return Ok(None);
        };
        let Some(kind) = local_kind(&row)? else {
            return Ok(None);
        };
        if kind == ObjPrincipalKind::Agent {
            for key in [
                "harness",
                "status_state",
                "status_note",
                "session",
                "parent_ep",
                "wake",
                "hibernate",
            ] {
                optional(&row, key)?;
            }
            for key in [
                "connections",
                "last_seen",
                "hook_seen",
                "wakers",
                "waker_left",
            ] {
                if !matches!(row.get(key), Some(SqlValue::Int(_) | SqlValue::Null)) {
                    return Err(unavailable());
                }
            }
        }
        Ok(Some(ReviewPrincipal {
            view: core.obj_view(&row, id, kind).await.map_err(relay)?,
            steward: kind == ObjPrincipalKind::Human && !gone(&row),
            retired: gone(&row),
        }))
    }

    async fn placement(&self, endpoint: &str) -> Res<ReviewPlacement> {
        review_path(self.core()?, endpoint).await
    }

    async fn authority(&self, a: &str, b: &str) -> Res<bool> {
        let core = self.core()?;
        let snapshot = core
            .endpoints
            .snapshot(core.store.as_ref())
            .await
            .map_err(storage)?;
        check_scope(&snapshot.scope)?;
        let (Some(actor), Some(target)) = (snapshot.rows.get(a), snapshot.rows.get(b)) else {
            return Ok(false);
        };
        endpoint_kind(target)?;
        optional(target, "tree")?;
        if endpoint_kind(actor)? != ObjPrincipalKind::Agent || a == b {
            return Ok(false);
        }
        if core.authority(actor, target).await.map_err(relay)? {
            return Ok(true);
        }
        Ok(review_path(core, b)
            .await?
            .ancestors
            .iter()
            .any(|id| id == a))
    }

    async fn descendants(&self, changed: &[String]) -> Res<Option<Vec<String>>> {
        let core = self.core()?;
        let snapshot = core
            .endpoints
            .snapshot(core.store.as_ref())
            .await
            .map_err(storage)?;
        if changed.iter().any(|id| !snapshot.rows.contains_key(id)) {
            return Ok(None);
        }
        Ok(
            review_children(core, &snapshot.rows)?
                .map(|mut children| below(&mut children, changed)),
        )
    }

    async fn controller_scopes(&self, ids: &[String]) -> Res<Vec<Option<Vec<String>>>> {
        let core = self.core()?;
        let snapshot = core
            .endpoints
            .snapshot(core.store.as_ref())
            .await
            .map_err(storage)?;
        let Some(mut children) = review_children(core, &snapshot.rows)? else {
            return Ok(vec![None; ids.len()]);
        };
        // Expand each subtree on first contact. Only a holder's own rebind or release can
        // change eligibility before deletion, so each root still gets its own turn.
        Ok(ids
            .iter()
            .map(|id| {
                snapshot.rows.contains_key(id).then(|| {
                    let mut scope = vec![id.clone()];
                    scope.extend(below(&mut children, std::slice::from_ref(id)));
                    scope
                })
            })
            .collect())
    }

    async fn human_count(&self) -> Res<usize> {
        let core = self.core()?;
        let snapshot = core
            .endpoints
            .snapshot(core.store.as_ref())
            .await
            .map_err(storage)?;
        let mut count = 0;
        for row in snapshot.rows.values() {
            if local_kind(row)? == Some(ObjPrincipalKind::Human) && !gone(row) {
                count += 1;
            }
        }
        Ok(count)
    }

    async fn deliver_status(&self, one_recipient: ObjDelivery) -> Res<bool> {
        let core = self.core()?;
        let queue = core.enlisted_outbox()?;
        match one_recipient.to.len() {
            0 => Ok(false),
            1 => core.obj_status(&one_recipient, &queue).await.map_err(relay),
            _ => Err(unavailable()),
        }
    }

    async fn request_wake(&self, request: ObjRequest) -> Res<bool> {
        let core = self.core()?;
        let queue = core.enlisted_outbox()?;
        match core.obj_request(&request, &queue).await {
            Ok(_) => Ok(true),
            Err(error) => match super::code_of(&error) {
                ErrorCode::NotFound
                | ErrorCode::PolicyRefused
                | ErrorCode::InboxFull
                | ErrorCode::LoopGuard
                | ErrorCode::RateLimited => Ok(false),
                _ => Err(relay(error)),
            },
        }
    }
}

#[async_trait]
impl ObjHost for BrokerHost {
    fn review_host(&self) -> Option<&dyn ReviewHost> {
        self.driver.local().then_some(self)
    }

    fn serve_reviews(&self) -> bool {
        self.driver.local()
    }

    fn sqlite_review_guards(&self) -> bool {
        self.driver.can_guard()
    }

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
        let core = self.core()?;
        core.obj_deliver(&delivery, &self.delivery_queue(core)?)
            .await
            .map_err(relay)
    }

    async fn endpoint(&self, id: &str) -> Option<ObjEndpointState> {
        logged("endpoint", lent()?.obj_endpoint(id).await).flatten()
    }

    async fn request(&self, request: ObjRequest) -> Result<String, RelayError> {
        let core = self.core()?;
        core.obj_request(&request, &self.delivery_queue(core)?)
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

#[cfg(test)]
pub(in crate::objectives) mod review_host {
    use super::*;
    use crate::authority::Actor;
    use crate::objectives::rpc;
    use crate::paths::Paths;
    use crate::proto::Limits;
    use crate::store::Engine;
    use scp_objectives::engine::ObjRef;
    use scp_objectives::types::ObjEventType;

    pub(in crate::objectives) async fn home() -> Core {
        let dir = std::env::temp_dir().join(format!("scp-host-{:032x}", rand::random::<u128>()));
        std::fs::create_dir(&dir).unwrap();
        let paths = Paths::new(dir.clone());
        let store = Engine::Sqlite.open(&paths.database).unwrap();
        let mut core = Core::new(store, Limits::default(), paths, dir.join("policy.json"))
            .await
            .unwrap();
        core.federation.machine = Some("desk".into());
        core.store
            .all(
                "INSERT INTO endpoints (id, handle, kind, created_at, depth, tree) VALUES
                 ('ep_root', 'root', 'agent', ?, 0, 'ep_root'),
                 ('ep_worker', 'worker', 'agent', ?, 0, 'ep_worker'),
                 ('ep_last', 'last', 'agent', ?, 0, 'ep_last')",
                &[
                    SqlValue::Int(now_ms()),
                    SqlValue::Int(now_ms()),
                    SqlValue::Int(now_ms()),
                ],
            )
            .await
            .unwrap();
        core
    }

    fn host(core: &Core) -> BrokerHost {
        BrokerHost::new(
            core.obj.outbox.clone(),
            core.obj.directory.clone(),
            core.obj.driver,
        )
    }

    async fn human(core: &Core) -> ObjCaller {
        core.obj_caller(Some(&Actor::Human { tty: true }))
            .await
            .unwrap()
    }

    async fn execute(core: &Core, statement: &str) {
        core.store.all(statement, &[]).await.expect(statement);
    }

    #[tokio::test]
    async fn driver_and_lent_directory_are_required() {
        let core = home().await;
        let other = home().await;
        let mut h = host(&core);
        assert!(h.sqlite_review_guards());
        assert_eq!(h.serve_reviews(), !cfg!(feature = "turso"));
        assert_eq!(h.review_host().is_some(), !cfg!(feature = "turso"));
        assert!(h.pin().await.is_err());
        assert!(h.identity_revision().is_err());
        assert!(h.controller("ep_root").await.is_err());
        assert!(h.principal_facts("ep_root").await.is_err());
        assert!(h.resolve_home(&human(&core).await, "worker").await.is_err());
        assert!(h.placement("ep_root").await.is_err());
        assert!(
            ReviewHost::authority(&h, "ep_root", "ep_worker")
                .await
                .is_err()
        );
        assert!(h.descendants(&[]).await.is_err());
        assert!(h.human_count().await.is_err());
        assert!(other.lend(h.pin()).await.is_err());
        assert!(other.lend(h.controller("ep_root")).await.is_err());
        core.lend(async {
            let _pin = h.pin().await.unwrap();
            assert!(core.obj.directory.barrier.try_write().is_err());
            assert_eq!(h.identity_revision().unwrap(), 0);
        })
        .await;
        h.driver.snapshot = true;
        assert!(!h.sqlite_review_guards());
        assert!(!h.serve_reviews());
        assert!(h.review_host().is_none());
    }

    #[tokio::test]
    async fn local_ids_win_and_retired_bindings_remain_known() {
        let core = home().await;
        let caller = human(&core).await;
        let h = host(&core);
        execute(
            &core,
            "INSERT INTO endpoints (id, handle, kind, created_at, remote) VALUES
            ('ep_shadow', 'ep_root', 'agent', 1, NULL),
            ('ep_old', '_gone_old', 'agent', 1, NULL),
            ('ep_past', 'gone:past', 'human', 1, NULL),
            ('ep_proxy', 'proxy', 'agent', 1, '@other/desk/proxy'),
            ('ep_far', 'far', 'human', 1, 'laptop/'),
            ('contact:peer', 'peer', 'contact', 1, NULL)",
        )
        .await;
        core.lend(async {
            let _pin = h.pin().await.unwrap();
            for (input, expected) in [
                ("ep_root", "ep_root"),
                ("root", "ep_root"),
                ("local/ep_root", "ep_shadow"),
                ("local/", caller.principal.as_str()),
            ] {
                assert_eq!(
                    h.resolve_home(&caller, input).await.unwrap().as_deref(),
                    Some(expected)
                );
            }
            for input in [
                "me",
                "system",
                "_relay",
                "contact:peer",
                "ep_proxy",
                "ep_far",
                "other/worker",
                "unknown",
            ] {
                assert_eq!(h.resolve_home(&caller, input).await.unwrap(), None);
                assert_eq!(h.controller(input).await.unwrap(), None);
                assert!(h.principal_facts(input).await.unwrap().is_none());
            }
            let human = h.principal_facts(&caller.principal).await.unwrap().unwrap();
            assert!(human.steward && !human.retired);
            assert_eq!(h.human_count().await.unwrap(), 1);
            for id in ["ep_old", "ep_worker", caller.principal.as_str()] {
                assert_eq!(
                    h.controller(id).await.unwrap().as_ref(),
                    Some(&caller.principal)
                );
            }
            assert_eq!(
                h.controller("ep_past").await.unwrap().as_deref(),
                Some("ep_past")
            );
            let old = h.principal_facts("ep_old").await.unwrap().unwrap();
            assert!(old.retired && !old.steward && old.view.address.is_none());
            assert!(!h.placement("ep_old").await.unwrap().complete);
            let worker = h.principal_facts("ep_worker").await.unwrap().unwrap();
            assert_eq!(worker.view.address.as_deref(), Some("local/worker"));
            assert!(!worker.retired && !worker.steward);
        })
        .await;
    }

    #[tokio::test]
    async fn paths_follow_both_keys_and_never_promote_uncertain_roots() {
        let core = home().await;
        let h = host(&core);
        let tx = core.obj_directory();
        tx.run(core.lend(async {
            assert!(h.placement("ep_root").await.unwrap().complete);
            execute(&core, "INSERT INTO endpoints (id, handle, kind, created_at, depth, remote, parent_addr)
                VALUES ('mirror', 'mirror', 'agent', 1, 0, 'laptop/lead', 'desk/root')").await;
            execute(&core, "UPDATE endpoints SET parent_addr = 'laptop/lead' WHERE id = 'ep_last'").await;
            execute(&core, "UPDATE endpoints SET parent_ep = 'ep_last', depth = 1, tree = 'ep_last' WHERE id = 'ep_worker'").await;
            let path = h.placement("ep_worker").await.unwrap();
            assert_eq!(path.ancestors, ["ep_last", "mirror", "ep_root"]);
            assert_eq!(path.parent_ep.as_deref(), Some("ep_last"));
            assert_eq!(path.depth, Some(1));
            assert!(path.complete);
            assert!(ReviewHost::authority(&h, "ep_root", "ep_worker").await.unwrap());
            assert!(!ReviewHost::authority(&h, "ep_worker", "ep_root").await.unwrap());
            let below = h.descendants(&["ep_root".into()]).await.unwrap().unwrap();
            assert_eq!(below, ["mirror", "ep_last", "ep_worker"]);
            execute(&core, "UPDATE endpoints SET parent_addr = 'desk/worker' WHERE id = 'ep_root'").await;
            let cycle = h.placement("ep_root").await.unwrap();
            assert!(!cycle.complete);
            assert_eq!(cycle.ancestors, ["ep_worker", "ep_last", "mirror"]);
            assert_eq!(cycle.parent_addr.as_deref(), Some("desk/worker"));
            execute(&core, "UPDATE endpoints SET parent_ep = 'ep_root', parent_addr = 'laptop/lead' WHERE id = 'ep_worker'").await;
            let split = h.placement("ep_worker").await.unwrap();
            assert!(!split.complete);
            assert_eq!(split.ancestors, ["ep_root", "mirror"]);
            execute(&core, "UPDATE endpoints SET parent_addr = 'laptop/gone' WHERE id = 'ep_root'").await;
            assert!(!h.placement("ep_root").await.unwrap().complete);
            assert!(h.descendants(&["ep_root".into()]).await.unwrap().is_none());
            for set in [
                "parent_ep = 'missing', parent_addr = NULL",
                "parent_ep = NULL, depth = NULL",
                "depth = 1",
                "depth = 0, tree = 'missing'",
            ] {
                execute(&core, &format!("UPDATE endpoints SET {set} WHERE id = 'ep_root'")).await;
                assert!(!h.placement("ep_root").await.unwrap().complete);
            }
            assert!(!h.placement("missing").await.unwrap().complete);
            let limit = DEPTH_MAX + 1;
            core.store.all(
                "WITH RECURSIVE chain(n) AS (VALUES(0) UNION ALL SELECT n+1 FROM chain WHERE n < ?)
                 INSERT INTO endpoints (id, handle, kind, created_at, depth, parent_ep)
                 SELECT 'node'||n, 'node'||n, 'agent', 1, n,
                        CASE WHEN n > 0 THEN 'node'||(n-1) END FROM chain",
                &[SqlValue::Int(limit as i64)],
            ).await?;
            let deep = h.placement(&format!("node{limit}")).await.unwrap();
            assert!(!deep.complete);
            assert_eq!(deep.ancestors.len(), limit);
            assert_eq!(deep.ancestors.last().unwrap(), "node0");
            Ok(())
        }))
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn authority_uses_live_tree_and_group_grants_in_both_directions() {
        let core = home().await;
        let h = host(&core);
        let tx = core.obj_directory();
        tx.run(core.lend(async {
            assert!(!ReviewHost::authority(&h, "ep_root", "ep_worker").await.unwrap());
            execute(&core, "INSERT INTO groups (name, owner, created_at, id) VALUES ('ops', 'ep_root', 1, 'g')").await;
            execute(&core, "INSERT INTO group_members VALUES ('ops', 'ep_root', 'ep_last', 1)").await;
            execute(&core, "INSERT INTO admins (subject, scope_kind, scope, scope_id, granted_at) VALUES
                ('ep_root', 'tree', 'ep_worker', NULL, 1), ('ep_last', 'group', 'ops', 'g', 1)").await;
            assert!(ReviewHost::authority(&h, "ep_root", "ep_worker").await.unwrap());
            assert!(!ReviewHost::authority(&h, "ep_worker", "ep_root").await.unwrap());
            assert!(ReviewHost::authority(&h, "ep_last", "ep_root").await.unwrap());
            assert!(!ReviewHost::authority(&h, "ep_root", "ep_last").await.unwrap());
            execute(&core, "UPDATE groups SET id = 'new' WHERE name = 'ops'").await;
            execute(&core, "UPDATE admins SET revoked_at = 2 WHERE scope_kind = 'tree'").await;
            assert!(!ReviewHost::authority(&h, "ep_last", "ep_root").await.unwrap());
            assert!(!ReviewHost::authority(&h, "ep_root", "ep_worker").await.unwrap());
            Ok(())
        }))
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn failed_and_malformed_lookups_are_errors() {
        let core = home().await;
        let h = host(&core);
        let caller = human(&core).await;
        let tx = core.obj_directory();
        tx.run(core.lend(async {
            execute(
                &core,
                "UPDATE endpoints SET depth = 'bad' WHERE id = 'ep_worker'",
            )
            .await;
            assert!(h.placement("ep_worker").await.is_err());
            execute(
                &core,
                "UPDATE endpoints SET depth = 0 WHERE id = 'ep_worker'",
            )
            .await;
            execute(
                &core,
                "UPDATE endpoints SET parent_addr = 'bad' WHERE id = 'ep_last'",
            )
            .await;
            assert!(h.placement("ep_last").await.is_err());
            assert!(h.descendants(&["ep_last".into()]).await.is_err());
            execute(
                &core,
                "UPDATE endpoints SET parent_addr = NULL WHERE id = 'ep_last'",
            )
            .await;
            execute(
                &core,
                "UPDATE endpoints SET kind = 'bad' WHERE handle = '_human'",
            )
            .await;
            assert!(h.controller("ep_worker").await.is_err());
            assert!(h.human_count().await.is_err());
            execute(
                &core,
                "UPDATE endpoints SET kind = 'human' WHERE handle = '_human'",
            )
            .await;
            execute(
                &core,
                "UPDATE endpoints SET kind = 'bad' WHERE id = 'ep_root'",
            )
            .await;
            assert!(h.resolve_home(&caller, "root").await.is_err());
            assert!(h.principal_facts("ep_root").await.is_err());
            assert!(h.descendants(&["ep_root".into()]).await.is_err());
            execute(
                &core,
                "UPDATE endpoints SET kind = 'agent' WHERE id = 'ep_root'",
            )
            .await;
            execute(
                &core,
                "INSERT INTO admins (subject, scope_kind, scope, granted_at)
                VALUES ('ep_worker', 'unknown', 'ep_last', 1)",
            )
            .await;
            assert!(
                ReviewHost::authority(&h, "ep_worker", "ep_last")
                    .await
                    .is_err()
            );
            execute(&core, "DELETE FROM admins").await;
            assert!(
                !ReviewHost::authority(&h, "ep_last", "ep_worker")
                    .await
                    .unwrap()
            );
            assert!(h.controller("ep_last").await.unwrap().is_some());
            assert!(h.placement("ep_last").await.unwrap().complete);
            execute(&core, "DROP TABLE temp.endpoints_touched").await;
            assert!(h.controller("ep_last").await.is_err());
            assert!(h.resolve_home(&caller, "ep_last").await.is_err());
            assert!(h.placement("ep_last").await.is_err());
            assert!(
                ReviewHost::authority(&h, "ep_last", "ep_worker")
                    .await
                    .is_err()
            );
            Ok(())
        }))
        .await
        .unwrap();
    }

    fn status(actor: &str, to: &str) -> ObjDelivery {
        ObjDelivery {
            actor: actor.into(),
            to: vec![to.into()],
            text: "Review update".into(),
            via: "obj:work/1".into(),
            obj: ObjRef {
                space: "work".into(),
                item: "item".into(),
                seq: 1,
                kind: ObjEventType::Woke,
            },
        }
    }

    fn wake(actor: &str, to: &str) -> ObjRequest {
        let d = status(actor, to);
        ObjRequest {
            actor: d.actor,
            to: to.into(),
            kind: "request".into(),
            text: d.text,
            thread: "obj:item".into(),
            via: Some(d.via),
            obj: Some(d.obj),
            strict: false,
            chat: false,
        }
    }

    async fn pause(core: &Core, actor: &str) {
        core.store
            .all(
                "INSERT INTO blocks (pair, until) VALUES (?, ?)",
                &[
                    s(crate::limits::pair_key(actor, "ep_worker")),
                    SqlValue::Int(now_ms() + 60_000),
                ],
            )
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn messages_require_a_writer_and_report_only_accepted_sends() {
        let core = home().await;
        let h = host(&core);
        let id = human(&core).await.principal;
        let d = status(&id, "ep_worker");
        let request = wake(&id, "ep_worker");
        assert!(h.deliver_status(d.clone()).await.is_err());
        core.lend(async {
            let _pin = h.pin().await.unwrap();
            let sql = core.obj.engine.sql();
            assert!(h.request_wake(request.clone()).await.is_err());
            sql.transaction(Box::pin(async {
                sql.read(Box::pin(async {
                    assert!(h.deliver_status(d.clone()).await.is_err());
                    assert!(h.request_wake(request.clone()).await.is_err());
                    Ok(Value::Null)
                }))
                .await?;
                let mut empty = d.clone();
                empty.to.clear();
                assert!(!h.deliver_status(empty).await?);
                assert!(!h.deliver_status(status("ep_worker", "ep_worker")).await?);
                assert!(!h.deliver_status(status(&id, "missing")).await?);
                assert!(!h.request_wake(wake(&id, "missing")).await?);
                assert!(h.deliver_status(d.clone()).await?);
                assert!(h.request_wake(request.clone()).await?);
                pause(&core, &id).await;
                assert!(!h.deliver_status(d.clone()).await?);
                assert!(!h.request_wake(request.clone()).await?);
                let mut strict = request.clone();
                strict.strict = true;
                let refusal = h.request(strict).await.unwrap_err();
                assert_eq!(refusal.code, ErrorCode::LoopGuard);
                assert!(refusal.retry_after_s.is_some());
                Ok(Value::Null)
            }))
            .await
            .unwrap();
        })
        .await;
        let rows = core
            .store
            .all(
                "SELECT kind FROM messages JOIN deliveries ON messages.id = deliveries.message_id
             WHERE endpoint = 'ep_worker' ORDER BY deliveries.seq",
                &[],
            )
            .await
            .unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(text(&rows[0], "kind"), Some("status"));
        assert_eq!(text(&rows[1], "kind"), Some("request"));
        assert_eq!(locked(&core.obj.outbox).marks(), [2, 0, 0]);
    }

    #[tokio::test]
    async fn directory_sends_and_ordinary_deliveries_roll_back_together() {
        let core = home().await;
        let h = host(&core);
        let id = human(&core).await.principal;
        let tx = core.obj_directory();
        for commit in [false, true] {
            let result = tx
                .run(core.lend(async {
                    h.deliver(status(&id, "ep_worker")).await.map_err(rpc)?;
                    assert!(h.request_wake(wake(&id, "ep_worker")).await.map_err(rpc)?);
                    let queue = core.enlisted_outbox().map_err(rpc)?;
                    assert_eq!(locked(&queue).marks(), [2, 0, 0]);
                    assert_eq!(locked(&core.obj.outbox).marks(), [0; 3]);
                    let nested = core
                        .obj_savepoint(async {
                            assert!(
                                h.deliver_status(status(&id, "ep_last"))
                                    .await
                                    .map_err(rpc)?
                            );
                            Err::<(), _>(RpcError::internal())
                        })
                        .await;
                    assert!(nested.is_err());
                    assert_eq!(locked(&queue).marks(), [2, 0, 0]);
                    if !commit {
                        return Err(RpcError::internal());
                    }
                    Ok(())
                }))
                .await;
            assert_eq!(result.is_ok(), commit);
            let expected = if commit { 2 } else { 0 };
            assert_eq!(locked(&core.obj.outbox).marks(), [expected, 0, 0]);
            for table in ["messages", "deliveries"] {
                let rows = core
                    .store
                    .all(&format!("SELECT * FROM {table}"), &[])
                    .await
                    .unwrap();
                assert_eq!(rows.len(), expected);
            }
        }
    }

    #[cfg(not(feature = "turso"))]
    mod decisions {
        use super::*;
        use scp_objectives::types::ObjCallerKind;

        async fn call(core: &Core, actor: &ObjCaller, method: &str, input: Value) -> Value {
            core.lend(core.obj.engine.call(actor, method, input))
                .await
                .expect(method)
        }

        async fn setup() -> (Core, ObjCaller, ObjCaller) {
            let core = home().await;
            assert!(core.obj.engine.reviews_enabled());
            let owner = human(&core).await;
            execute(
                &core,
                "INSERT INTO endpoints (id, handle, kind, created_at)
                VALUES ('ep_peer', 'peer', 'human', 1)",
            )
            .await;
            core.lend(async {
                let facts = core.obj.engine.host().review_host().unwrap();
                let _pin = facts.pin().await.unwrap();
                assert_eq!(facts.human_count().await.unwrap(), 2);
            })
            .await;
            let peer = ObjCaller {
                principal: "ep_peer".into(),
                ..owner.clone()
            };
            call(
                &core,
                &owner,
                "obj_space_create",
                json!({
                    "slug":"work", "key":"WK", "access":"org_write",
                    "settings":{"review":{"mode":"required","reviewer":"either"}}
                }),
            )
            .await;
            (core, owner, peer)
        }

        async fn request(
            core: &Core,
            owner: &ObjCaller,
            reviewer: &str,
            agent: Option<&str>,
        ) -> Value {
            let mut input =
                json!({"space":"work","title":"Test","kind":"issue","state":"in_progress"});
            if let Some(id) = agent {
                input["agent"] = json!(id);
            }
            let item = call(core, owner, "obj_create", input).await;
            let history = call(core, owner, "obj_reviews", json!({"item":item["id"]})).await;
            call(
                core,
                owner,
                "obj_review_request",
                json!({
                    "item":item["id"], "reviewer":reviewer, "if_version":history["version"],
                    "if_material":history["material"], "if_review":history["latest_id"]
                }),
            )
            .await["review"]
                .clone()
        }

        async fn effects(core: &Core) -> Vec<Vec<Row>> {
            let mut rows = Vec::new();
            for table in [
                "obj_items",
                "obj_reviews",
                "obj_review_items",
                "obj_events",
                "obj_wakes",
                "obj_notifs",
                "obj_idem",
                "messages",
                "deliveries",
                "pair_events",
                "tree_events",
            ] {
                rows.push(
                    core.store
                        .all(&format!("SELECT * FROM {table} ORDER BY rowid"), &[])
                        .await
                        .unwrap(),
                );
            }
            rows
        }

        #[tokio::test]
        async fn send_back_enlists_once_or_keeps_the_verdict_with_a_skipped_wake() {
            for (live, refused, outcome) in [
                (true, false, "live"),
                (false, false, "queued"),
                (true, true, "skipped"),
                (false, true, "skipped"),
            ] {
                let (core, owner, peer) = setup().await;
                let round = request(&core, &owner, &peer.principal, Some("ep_worker")).await;
                if live {
                    execute(
                        &core,
                        "UPDATE endpoints SET connections = 1, last_seen = 9000000000000
                        WHERE id = 'ep_worker'",
                    )
                    .await;
                }
                if refused {
                    pause(
                        &core,
                        if live {
                            &peer.principal
                        } else {
                            &owner.principal
                        },
                    )
                    .await;
                }
                let params = json!({
                    "item":round["item"], "review":round["id"], "decision":"changes_requested",
                    "comment":"Please revise", "client_id":"send-back"
                });
                let before = effects(&core).await;
                let marks = locked(&core.obj.outbox).marks();
                if !refused {
                    execute(
                        &core,
                        "CREATE TRIGGER reject_delivery AFTER INSERT ON deliveries
                        BEGIN SELECT RAISE(ABORT, 'delivery failed'); END",
                    )
                    .await;
                    let failure = core
                        .lend(
                            core.obj
                                .engine
                                .call(&peer, "obj_review_decide", params.clone()),
                        )
                        .await
                        .unwrap_err();
                    assert_eq!(failure.code, ErrorCode::Unavailable);
                    assert!(failure.message.contains("could not enlist"));
                    assert_eq!(effects(&core).await, before);
                    assert_eq!(locked(&core.obj.outbox).marks(), marks);
                    execute(&core, "DROP TRIGGER reject_delivery").await;
                }
                let result = call(&core, &peer, "obj_review_decide", params.clone()).await;
                assert_eq!(result["review"]["state"], "changes_requested");
                assert_eq!(result["wake"]["outcome"], outcome);
                assert_eq!(result["wake"]["target"], "ep_worker");
                let wakes = core
                    .store
                    .all(
                        "SELECT outcome FROM obj_wakes WHERE reason = 'sent_back'",
                        &[],
                    )
                    .await
                    .unwrap();
                assert_eq!(wakes.len(), 1);
                assert_eq!(text(&wakes[0], "outcome"), Some(outcome));
                let messages = core
                    .store
                    .all(
                        "SELECT kind FROM messages WHERE json_extract(obj, '$.type') = 'woke'",
                        &[],
                    )
                    .await
                    .unwrap();
                assert_eq!(messages.len(), usize::from(!refused));
                if !refused {
                    assert_eq!(
                        text(&messages[0], "kind"),
                        Some(if live { "status" } else { "request" })
                    );
                }
                assert_eq!(
                    locked(&core.obj.outbox).deliveries.len(),
                    marks[0] + usize::from(!refused)
                );
                let after = effects(&core).await;
                assert_eq!(
                    call(&core, &peer, "obj_review_decide", params).await,
                    result
                );
                assert_eq!(effects(&core).await, after);
            }
        }

        #[tokio::test]
        async fn failed_facts_neither_approve_nor_dismiss_and_both_workers_limit_authority() {
            use crate::objectives::Impact;

            let (core, _, peer) = setup().await;
            let root = ObjCaller {
                principal: "ep_root".into(),
                kind: ObjCallerKind::Agent,
                steward: false,
                read_only: false,
            };
            let round = request(&core, &peer, "ep_root", None).await;
            // Keep the independent controller set while exercising worker relationships.
            execute(
                &core,
                "UPDATE obj_items SET agent = 'ep_worker', last_agent = 'ep_last'",
            )
            .await;
            let vote = json!({"item":round["item"], "review":round["id"], "decision":"approved"});
            let tx = core.obj_directory();
            let impact = ["ep_worker".to_owned(), "ep_last".to_owned()];
            let before = effects(&core).await;
            let marks = locked(&core.obj.outbox).marks();
            for (damage, repair) in [
                (
                    "UPDATE endpoints SET depth = 'bad' WHERE id = 'ep_last'",
                    "UPDATE endpoints SET depth = 0 WHERE id = 'ep_last'",
                ),
                (
                    "UPDATE endpoints SET parent_addr = 'bad' WHERE id = 'ep_worker'",
                    "UPDATE endpoints SET parent_addr = NULL WHERE id = 'ep_worker'",
                ),
                (
                    "UPDATE endpoints SET kind = 'bad' WHERE handle = '_human'",
                    "UPDATE endpoints SET kind = 'human' WHERE handle = '_human'",
                ),
                (
                    "INSERT INTO admins (subject, scope_kind, scope, granted_at) VALUES ('ep_root', 'bad', 'ep_worker', 1)",
                    "DELETE FROM admins",
                ),
                (
                    "UPDATE endpoints SET kind = 'bad' WHERE id = 'ep_root'",
                    "UPDATE endpoints SET kind = 'agent' WHERE id = 'ep_root'",
                ),
            ] {
                execute(&core, damage).await;
                let failure = core
                    .lend(
                        core.obj
                            .engine
                            .call(&root, "obj_review_decide", vote.clone()),
                    )
                    .await
                    .unwrap_err();
                assert_eq!(failure.code, ErrorCode::Unavailable, "{damage}");
                assert_eq!(failure.message, "review identities unavailable");
                let failure = tx
                    .run(core.obj_changed(&[], Impact::Ids(&impact)))
                    .await
                    .unwrap_err();
                assert_eq!(failure.message, "review identities unavailable");
                assert_eq!(effects(&core).await, before);
                assert_eq!(locked(&core.obj.outbox).marks(), marks);
                execute(&core, repair).await;
            }
            for (actor, target) in [
                ("ep_worker", "ep_root"),
                ("ep_root", "ep_worker"),
                ("ep_last", "ep_root"),
                ("ep_root", "ep_last"),
            ] {
                let abort = tx
                    .run(async {
                        core.store
                            .all(
                                "INSERT INTO admins (subject, scope_kind, scope, granted_at)
                        VALUES (?, 'tree', ?, 1)",
                                &[s(actor), s(target)],
                            )
                            .await?;
                        core.obj_changed(&[], Impact::Ids(&impact)).await?;
                        let row = core
                            .store
                            .all("SELECT state, dismissal FROM obj_reviews", &[])
                            .await?;
                        assert_eq!(text(&row[0], "state"), Some("dismissed"));
                        assert_eq!(text(&row[0], "dismissal"), Some("ineligible"));
                        Err::<(), _>(RpcError::internal())
                    })
                    .await;
                assert_eq!(abort.unwrap_err().message, "internal error");
                assert_eq!(effects(&core).await, before);
                assert_eq!(locked(&core.obj.outbox).marks(), marks);
            }
            let result = call(&core, &root, "obj_review_decide", vote).await;
            assert_eq!(result["review"]["state"], "approved");
        }
    }
}
