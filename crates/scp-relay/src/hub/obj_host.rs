//! What an account's objectives engine needs from the hub: its members and endpoints as principals, and the messages, events and
//! side chats a call makes, queued until it commits.
use super::*;
use async_trait::async_trait;
use scp_core::address::{Segments, segments};
use scp_core::protocol::{ErrorCode, LIMITS, RelayError};
use scp_objectives::engine::{
    MyAgents, ObjChatLaunch, ObjChatMessageOut, ObjChatStop, ObjDelivery, ObjEmitted,
    ObjEndpointState, ObjEndpointStatus, ObjHost, ObjRequest, ObjSql, SqlValue,
};
use scp_objectives::types::{
    ObjAgentStatus, ObjCaller, ObjPresence, ObjPrincipalKind, ObjPrincipalView,
};
use std::str::FromStr;

/// Sequence numbers are local to a space or chat within this account.
#[derive(Clone, Eq, Hash, PartialEq)]
pub(super) enum LiveKey {
    Event(String, i64),
    Chat(String, i64),
}

#[derive(Default)]
pub(super) struct Published {
    seen: std::collections::HashSet<LiveKey>,
    order: std::collections::VecDeque<LiveKey>,
}

impl Published {
    pub fn contains(&self, key: &LiveKey) -> bool {
        self.seen.contains(key)
    }

    pub fn record(&mut self, key: LiveKey) {
        if self.seen.insert(key.clone()) {
            self.order.push_back(key);
        }
        if self.order.len() > 4096
            && let Some(old) = self.order.pop_front()
        {
            self.seen.remove(&old);
        }
    }
}

/// A message objectives asked for, checked when it was asked and staged with the change that asked for it.
pub(super) struct Queued {
    pub id: String,
    pub sender: Endpoint,
    pub to: Endpoint,
    pub request: ObjRequest,
}

/// What a committed change shows live: its events, its chats' turns, and the notices of a tree a request paused (posted even
/// when the call failed, as the pause stays). Messages, wakes and chat lifecycle work are staged in the objectives store instead.
#[derive(Default)]
pub(super) struct Outbox {
    pub events: Vec<ObjEmitted>,
    pub messages: Vec<ObjChatMessageOut>,
    pub notices: Vec<(Option<Endpoint>, String)>,
    /// staged work to carry out ahead of the store's, as a test injects it
    pub unstaged: Vec<(String, Value)>,
}

impl Outbox {
    pub fn is_empty(&self) -> bool {
        self.events.is_empty()
            && self.messages.is_empty()
            && self.notices.is_empty()
            && self.unstaged.is_empty()
    }
}

/// One staged piece of work: an objectives message, a wake or chat turn, or a side chat's start, stop or purge.
pub(super) struct Staged {
    pub id: i64,
    pub kind: String,
    pub payload: Value,
}

pub(super) struct RelayHost {
    pub account_id: String,
    pub handle: String,
    pub store: Arc<dyn RelayStore>,
    pub limits: crate::http::Limits,
    pub sql: Arc<dyn ObjSql>,
    /// the account's endpoints as the running call sees them; the hub refreshes them before each call
    pub rows: std::sync::Mutex<Arc<Vec<Endpoint>>>,
    pub out: std::sync::Mutex<Outbox>,
    /// set when staging work inside a change failed, which fails the change
    pub failed: Arc<std::sync::atomic::AtomicBool>,
    /// milliseconds the engine's clock runs ahead of the relay's, for tests
    pub skew: std::sync::atomic::AtomicI64,
    /// the account's members and machine bindings as the running call sees them, refreshed with the endpoints; none before the first
    pub directory: std::sync::Mutex<Option<Arc<Directory>>>,
}

/// The account's members and the machines they bound.
pub(super) struct Directory {
    pub members: Vec<scp_relay_store::Member>,
    pub machines: Vec<scp_relay_store::Machine>,
}

pub(super) fn locked<T>(m: &std::sync::Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// A member principal as the hub last saw it.
pub(super) struct MemberRow {
    pub id: String,
    pub name: String,
    pub role: Option<String>,
}

impl RelayHost {
    pub fn rows(&self) -> Arc<Vec<Endpoint>> {
        locked(&self.rows).clone()
    }

    pub fn refresh(&self, rows: Vec<Endpoint>) {
        *locked(&self.rows) = Arc::new(rows);
    }

    pub fn refresh_directory(&self, directory: Directory) {
        *locked(&self.directory) = Some(Arc::new(directory));
    }

    fn directory(&self) -> Option<Arc<Directory>> {
        locked(&self.directory).clone()
    }

    /// A member principal as the account lists it now, with its current name and role; before the directory is read, as the hub
    /// last noted it.
    async fn listed(&self, id: &str) -> Option<MemberRow> {
        let directory = self.directory().filter(|_| id != "mb_0");
        let Some(directory) = directory else {
            return self.member(id).await;
        };
        let member = id.strip_prefix("mb_")?;
        directory
            .members
            .iter()
            .find(|m| m.id == member)
            .map(|m| MemberRow {
                id: id.to_owned(),
                name: m.name.clone(),
                role: Some(super::obj::role_name(m.role).to_owned()),
            })
    }

    /// A machine's human as the member who bound the machine (SPEC 21.1).
    fn machine_member(&self, row: &Endpoint) -> Option<Option<String>> {
        if row.kind != "human" || row.machine.is_empty() {
            return None;
        }
        let directory = self.directory()?;
        let actor = directory
            .machines
            .iter()
            .find(|m| m.name == row.machine)
            .map(|m| m.actor_id.clone());
        Some(actor.and_then(|actor| {
            directory
                .members
                .iter()
                .any(|m| m.id == actor)
                .then(|| format!("mb_{actor}"))
        }))
    }

    /// Stages work in the objectives store: inside a change, in its transaction.
    pub async fn stage(&self, kind: &str, payload: &Value) -> std::result::Result<(), RelayError> {
        self.sql
            .all(
                "INSERT INTO obj_host_outbox (kind, payload) VALUES (?, ?)",
                &[SqlValue::from(kind), SqlValue::from(payload.to_string())],
            )
            .await
            .map(|_| ())
    }

    /// The oldest staged work.
    pub async fn staged(&self, limit: i64) -> std::result::Result<Vec<Staged>, RelayError> {
        self.sql
            .all(
                "SELECT id, kind, payload FROM obj_host_outbox ORDER BY id LIMIT ?",
                &[SqlValue::from(limit)],
            )
            .await?
            .into_iter()
            .map(|row| {
                Ok(Staged {
                    id: row.int("id")?,
                    kind: row.str("kind")?,
                    payload: serde_json::from_str(&row.str("payload")?).unwrap_or(Value::Null),
                })
            })
            .collect()
    }

    /// Work that was carried out.
    pub async fn unstage(&self, id: i64) -> std::result::Result<(), RelayError> {
        self.sql
            .all(
                "DELETE FROM obj_host_outbox WHERE id = ?",
                &[SqlValue::from(id)],
            )
            .await
            .map(|_| ())
    }

    /// Lifecycle work after its change committed, staged; a store failure leaves it with the engine, which offers it again.
    async fn after_commit(
        &self,
        kind: &str,
        payload: Value,
    ) -> std::result::Result<(), RelayError> {
        self.stage(kind, &payload).await
    }

    /// A chat turn whose send was refused: its live frame never goes out.
    pub fn drop_turn(&self, chat: &str, seq: f64) {
        locked(&self.out).messages.retain(|m| {
            !(m.chat == chat && m.message.get("seq").and_then(Value::as_f64) == Some(seq))
        });
    }

    /// Whether a machine serves objectives: a client machine, or one whose bridge said `objectives`.
    pub async fn serves(&self, machine: &str) -> bool {
        if machine.is_empty() {
            return false;
        }
        let client = self
            .store
            .machines(&self.account_id)
            .await
            .is_ok_and(|ms| ms.iter().any(|m| m.name == machine && m.kind == "client"));
        client
            || self
                .store
                .state(&self.account_id, &format!("obj_machine:{machine}"))
                .await
                .is_ok_and(|v| v.is_some())
    }

    /// Puts back what a flush could not publish, ahead of anything queued since.
    pub fn requeue(&self, mut back: Outbox) {
        let mut out = locked(&self.out);
        back.events.append(&mut out.events);
        back.messages.append(&mut out.messages);
        back.notices.append(&mut out.notices);
        back.unstaged.append(&mut out.unstaged);
        *out = back;
    }

    pub fn take(&self) -> Outbox {
        std::mem::take(&mut *locked(&self.out))
    }

    pub fn address(&self, e: &Endpoint) -> String {
        super::judge::endpoint_address(&self.handle, e)
    }

    /// the account's own human, the sender of what a member asks
    pub fn human(&self) -> Option<Endpoint> {
        self.rows()
            .iter()
            .find(|e| e.kind == "human" && e.machine.is_empty())
            .cloned()
    }

    pub async fn member(&self, id: &str) -> Option<MemberRow> {
        let rows = self
            .sql
            .all(
                "SELECT id, name, role FROM obj_member_names WHERE id = ?",
                &[SqlValue::from(id)],
            )
            .await
            .ok()?;
        let row = rows.into_iter().next()?;
        Some(MemberRow {
            id: row.str("id").ok()?,
            name: row.str("name").ok()?,
            role: row.opt_str("role").ok()?,
        })
    }

    /// Notes a member the hub saw, with its name and role as its call carried them.
    pub async fn note_member(
        &self,
        id: &str,
        name: &str,
        role: Option<&str>,
    ) -> std::result::Result<(), RelayError> {
        let name: String = name.chars().take(128).collect();
        self.sql
            .all(
                "INSERT INTO obj_member_names (id, name, role, at) VALUES (?, ?, ?, ?) ON CONFLICT (id) DO UPDATE SET name = excluded.name, role = excluded.role, at = excluded.at",
                &[
                    SqlValue::from(id),
                    SqlValue::from(name),
                    SqlValue::from(role),
                    SqlValue::from(crate::now_ms()),
                ],
            )
            .await
            .map(|_| ())
    }

    pub async fn state(&self, key: &str) -> std::result::Result<Option<String>, RelayError> {
        let rows = self
            .sql
            .all(
                "SELECT value FROM obj_host_state WHERE key = ?",
                &[SqlValue::from(key)],
            )
            .await?;
        Ok(rows
            .into_iter()
            .next()
            .and_then(|r| r.opt_str("value").ok().flatten()))
    }

    pub async fn set_state(
        &self,
        key: &str,
        value: Option<&str>,
    ) -> std::result::Result<(), RelayError> {
        match value {
            Some(value) => self
                .sql
                .all(
                    "INSERT INTO obj_host_state (key, value) VALUES (?, ?) ON CONFLICT (key) DO UPDATE SET value = excluded.value",
                    &[SqlValue::from(key), SqlValue::from(value)],
                )
                .await
                .map(|_| ()),
            None => self
                .sql
                .all(
                    "DELETE FROM obj_host_state WHERE key = ?",
                    &[SqlValue::from(key)],
                )
                .await
                .map(|_| ()),
        }
    }

    fn by_id(&self, id: &str) -> Option<Endpoint> {
        self.rows().iter().find(|e| e.id == id).cloned()
    }

    /// an endpoint by address, as a send names it: `<org>/<machine>/<handle>`, `<machine>/<handle>` or `<org>/` for the human
    fn lookup(&self, input: &str) -> Option<Endpoint> {
        let own = |s: &str| matches!(s, "me" | "local") || s == self.handle;
        let (m, h) = match segments(input)? {
            Segments::One(h) => ("", h),
            Segments::Two(a, h) if own(a) => ("", h),
            Segments::Two(m, h) => (m, h),
            Segments::Three(a, m, h) if own(a) => (m, h),
            Segments::Three(..) => return None,
        };
        let h = if h == "me" { "" } else { h };
        self.rows()
            .iter()
            .find(|e| !retired(e) && e.machine == m && e.handle == h)
            .cloned()
    }

    fn presence(e: &Endpoint) -> String {
        fields(e)["presence"]
            .as_str()
            .unwrap_or("offline")
            .to_owned()
    }

    /// A message to an agent as objectives asks it: past the per-recipient checks, and for an agent sender its scope.
    async fn check_request(&self, d: &ObjRequest) -> std::result::Result<Queued, RelayError> {
        let rows = self.rows();
        let sender = rows
            .iter()
            .find(|e| e.id == d.actor && e.kind == "agent")
            .cloned()
            .or_else(|| self.human())
            .ok_or_else(|| RelayError::new(ErrorCode::NotFound, "no sender"))?;
        let to = rows
            .iter()
            .find(|e| e.id == d.to && e.kind == "agent" && !retired(e))
            .cloned()
            .ok_or_else(|| RelayError::new(ErrorCode::NotFound, format!("no endpoint {}", d.to)))?;
        if sender.kind == "agent" && !scope::allowed(&sender, &to, &rows, false, false) {
            return Err(RelayError::new(
                ErrorCode::NotFound,
                format!(
                    "{} is not reachable from {}",
                    self.address(&to),
                    self.address(&sender)
                ),
            ));
        }
        let now = crate::now_ms();
        let reserved: Vec<scp_relay_store::PairEvent> = self
            .sql
            .all(
                "SELECT payload FROM obj_host_outbox WHERE kind = 'request'",
                &[],
            )
            .await?
            .into_iter()
            .filter_map(|row| row.str("payload").ok())
            .filter_map(|p| serde_json::from_str::<Value>(&p).ok())
            .map(|p| scp_relay_store::PairEvent {
                from_ep: p["sender"].as_str().unwrap_or_default().to_owned(),
                to_ep: p["to"].as_str().unwrap_or_default().to_owned(),
                at: now,
            })
            .collect();
        if let Some(refusal) = guards::obj_refusal(
            self.store.as_ref(),
            &self.account_id,
            &self.handle,
            &self.limits,
            &sender,
            &to,
            &rows,
            crate::now_ms(),
            true,
            &reserved,
        )
        .await
        .map_err(|e| RelayError::new(ErrorCode::Unavailable, e.message))?
        {
            if let Some(notice) = refusal.notice {
                locked(&self.out).notices.push(notice);
            }
            let code = ErrorCode::from_str(refusal.code).unwrap_or(ErrorCode::Unavailable);
            let mut error = RelayError::new(code, refusal.message);
            if let Some(retry) = refusal.retry {
                error = error.with_retry(u64::try_from(retry.max(1)).unwrap_or(1));
            }
            return Err(error);
        }
        Ok(Queued {
            id: validation::new_id("msg_"),
            sender,
            to,
            request: d.clone(),
        })
    }
}

fn logged<T>(what: &str, result: std::result::Result<T, RelayError>) -> Option<T> {
    result
        .map_err(|error| tracing::warn!(%error, "objectives host: {what} failed"))
        .ok()
}

#[async_trait]
impl ObjHost for RelayHost {
    fn home(&self) -> String {
        self.handle.clone()
    }

    fn is_home(&self, segment: &str) -> bool {
        segment == self.handle || segment == "local" || segment == "me"
    }

    fn now(&self) -> i64 {
        crate::now_ms() + self.skew.load(std::sync::atomic::Ordering::Relaxed)
    }

    fn hash(&self, value: &str) -> String {
        crate::hash(value)
    }

    async fn principal(&self, id: &str) -> Option<ObjPrincipalView> {
        if id.starts_with("mb_") {
            let row = self.listed(id).await?;
            return Some(ObjPrincipalView {
                id: id.to_owned(),
                kind: ObjPrincipalKind::Member,
                address: None,
                name: row.name,
                presence: None,
                harness: None,
                status: None,
            });
        }
        let row = self.by_id(id)?;
        let kind = ObjPrincipalKind::from_str(&row.kind).unwrap_or(ObjPrincipalKind::System);
        if retired(&row) {
            return Some(ObjPrincipalView {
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
            ObjPrincipalKind::Human => self.handle.clone(),
            ObjPrincipalKind::System => "relay".into(),
            _ => row.handle.clone(),
        };
        let agent = kind == ObjPrincipalKind::Agent;
        let f = fields(&row);
        Some(ObjPrincipalView {
            id: id.to_owned(),
            kind,
            address: Some(self.address(&row)),
            name,
            presence: agent
                .then(|| ObjPresence::from_str(&Self::presence(&row)).ok())
                .flatten(),
            harness: agent.then(|| f["harness"].as_str().map(str::to_owned)),
            status: agent.then(|| {
                f["status"]["state"].as_str().map(|state| ObjAgentStatus {
                    state: state.to_owned(),
                    note: f["status"]["note"].as_str().unwrap_or_default().to_owned(),
                })
            }),
        })
    }

    async fn resolve(&self, input: &str) -> Option<String> {
        if let Some(name) = input.strip_prefix("member:")
            && let Some(directory) = self.directory()
        {
            return directory
                .members
                .iter()
                .find(|m| m.name == name)
                .map(|m| format!("mb_{}", m.id));
        }
        if let Some(name) = input.strip_prefix("member:") {
            let rows = logged(
                "resolve",
                self.sql
                    .all(
                        "SELECT id FROM obj_member_names WHERE name = ?",
                        &[SqlValue::from(name)],
                    )
                    .await,
            )?;
            return rows.into_iter().next()?.str("id").ok();
        }
        if input.starts_with("mb_") {
            return self.listed(input).await.map(|m| m.id);
        }
        let row = self.by_id(input).or_else(|| self.lookup(input))?;
        match self.machine_member(&row) {
            Some(member) => member,
            None => Some(row.id),
        }
    }

    async fn ancestors(&self, endpoint: &str) -> Vec<String> {
        let rows = self.rows();
        let mut out = Vec::new();
        let mut row = rows.iter().find(|e| e.id == endpoint);
        while let Some(at) = row {
            let mut up = scope::ancestors(at, &rows);
            let top = up
                .last()
                .and_then(|id| rows.iter().find(|e| &e.id == id))
                .unwrap_or(at);
            if up.iter().any(|id| id == endpoint || out.contains(id)) {
                break;
            }
            out.append(&mut up);
            row = fields(top)["parent_addr"].as_str().and_then(|key| {
                rows.iter()
                    .find(|e| format!("{}/{}", e.machine, e.handle) == key)
            });
            if let Some(next) = row {
                if next.id == endpoint || out.contains(&next.id) || out.len() > 512 {
                    break;
                }
                out.push(next.id.clone());
            }
        }
        out
    }

    async fn authority(&self, a: &str, b: &str) -> bool {
        let rows = self.rows();
        let (Some(w), Some(d)) = (
            rows.iter().find(|e| e.id == a),
            rows.iter().find(|e| e.id == b),
        ) else {
            return false;
        };
        w.kind == "agent" && w.id != d.id && scope::ancestors(d, &rows).contains(&w.id)
    }

    async fn steward(&self, principal: &str) -> bool {
        if principal.starts_with("mb_") {
            return self
                .listed(principal)
                .await
                .and_then(|m| m.role)
                .is_some_and(|r| r == "owner" || r == "admin");
        }
        false
    }

    /// A member's agents are those on the machines it bound, an agent's its spawn subtree.
    async fn my_agents(&self, caller: &ObjCaller) -> MyAgents {
        let rows = self.rows();
        let agents = rows.iter().filter(|e| e.kind == "agent");
        match caller.kind {
            scp_objectives::types::ObjCallerKind::Agent => {
                let mut mine = Vec::new();
                for e in agents {
                    if e.id == caller.principal
                        || self.ancestors(&e.id).await.contains(&caller.principal)
                    {
                        mine.push(e.id.clone());
                    }
                }
                MyAgents::Some(mine)
            }
            scp_objectives::types::ObjCallerKind::Member => {
                let Some(directory) = self.directory() else {
                    return MyAgents::All;
                };
                let actor = caller.principal.strip_prefix("mb_").unwrap_or_default();
                let actor = if actor == "0" { "" } else { actor };
                let machines: std::collections::HashSet<&str> = directory
                    .machines
                    .iter()
                    .filter(|m| m.actor_id == actor)
                    .map(|m| m.name.as_str())
                    .collect();
                MyAgents::Some(
                    agents
                        .filter(|e| machines.contains(e.machine.as_str()))
                        .map(|e| e.id.clone())
                        .collect(),
                )
            }
            _ => MyAgents::All,
        }
    }

    fn secret(&self, text: &str) -> Option<String> {
        scp_core::scrub::find_secret(text).map(str::to_owned)
    }

    async fn deliver(&self, delivery: ObjDelivery) -> std::result::Result<(), RelayError> {
        let payload = json!({"id":validation::new_id("msg_"),"delivery":delivery});
        self.stage("deliver", &payload).await.inspect_err(|_| {
            self.failed.store(true, std::sync::atomic::Ordering::SeqCst);
        })
    }

    async fn endpoint(&self, id: &str) -> Option<ObjEndpointState> {
        let row = self.by_id(id).filter(|e| e.kind == "agent")?;
        let f = fields(&row);
        let now = crate::now_ms();
        let presence = Self::presence(&row);
        let wake = f["wake"].as_str().map(str::to_owned);
        let revivable = presence == "hibernated";
        let offline_since = row.last_seen.unwrap_or(row.created_at);
        let own = |key: &str| f[key].as_str().map(str::to_owned);
        Some(ObjEndpointState {
            stale: presence == "offline"
                && wake.is_none()
                && !revivable
                && offline_since < now - LIMITS.handle_bound_s as i64 * 1000,
            status: f["status"]["state"]
                .as_str()
                .map(|state| ObjEndpointStatus {
                    state: state.to_owned(),
                    note: f["status"]["note"].as_str().unwrap_or_default().to_owned(),
                }),
            status_at: row.last_seen.map(iso),
            revivable,
            wake,
            waking: f["waking_until"].as_i64().is_some_and(|at| at > now),
            declined: own("wake_declined"),
            retired: retired(&row),
            title: own("title"),
            machine: Some(row.machine.clone()).filter(|m| !m.is_empty()),
            harness: own("harness"),
            session: match own("harness_session") {
                Some(session) => Some(session),
                None if self.serves(&row.machine).await => Some("on its machine".into()),
                None => None,
            },
            transcript: own("harness_transcript"),
            cwd: own("cwd"),
            presence,
        })
    }

    async fn request(&self, request: ObjRequest) -> std::result::Result<String, RelayError> {
        let queued = self.check_request(&request).await?;
        self.stage(
            "request",
            &json!({"id":queued.id,"sender":queued.sender.id,"to":queued.to.id,"request":queued.request}),
        )
        .await?;
        Ok(queued.id)
    }

    fn redact(&self, text: &str) -> String {
        scp_core::scrub::redact_secrets(text)
    }

    async fn start_chat(&self, chat: ObjChatLaunch) -> std::result::Result<(), RelayError> {
        self.after_commit("start", serde_json::to_value(chat).unwrap_or(Value::Null))
            .await
    }

    async fn chat_message(
        &self,
        message: ObjChatMessageOut,
    ) -> std::result::Result<(), RelayError> {
        locked(&self.out).messages.push(message);
        Ok(())
    }

    async fn purge_thread(&self, thread: &str) -> std::result::Result<(), RelayError> {
        self.after_commit("purge", json!({"thread":thread})).await
    }

    async fn end_chat(&self, chat: ObjChatStop) -> std::result::Result<(), RelayError> {
        self.after_commit("end", serde_json::to_value(chat).unwrap_or(Value::Null))
            .await
    }

    async fn emit(&self, event: ObjEmitted) -> std::result::Result<(), RelayError> {
        locked(&self.out).events.push(event);
        Ok(())
    }
}
