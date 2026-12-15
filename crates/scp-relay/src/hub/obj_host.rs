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
    ObjAgentStatus, ObjCaller, ObjCallerKind, ObjPresence, ObjPrincipalKind, ObjPrincipalView,
};
use scp_relay_store::Machine;
use std::collections::HashSet;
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

/// The recipient at acceptance, kept off the wire.
#[derive(Clone, Serialize, Deserialize)]
pub(super) struct MailHolder {
    pub endpoint: String,
    member: Option<String>,
    binding: Option<String>,
    binding_key: Option<String>,
    unbound: bool,
}

impl MailHolder {
    pub async fn read(
        store: Option<&dyn RelayStore>,
        account: &str,
        row: &Endpoint,
        machines: &[Machine],
    ) -> Result<Self> {
        let machine = machines.iter().find(|m| m.name == row.machine);
        let member = match machine {
            None => None,
            Some(m) if fields(row)["auth"] == "account" => match store {
                Some(store) => store
                    .claim_member(account, &row.id)
                    .await?
                    .filter(|id| id == &m.actor_id),
                None => None,
            },
            Some(m) => Some(m.actor_id.clone()),
        };
        Ok(Self::from_binding(&row.id, machine, member))
    }

    pub fn from_binding(endpoint: &str, machine: Option<&Machine>, member: Option<String>) -> Self {
        Self {
            endpoint: endpoint.into(),
            member,
            binding: machine.and_then(|m| m.binding.clone()),
            binding_key: machine.map(|m| {
                let key = json!([m.name, m.token_id, m.actor_id, m.user_id, m.created_at]);
                crate::hash(&key.to_string())
            }),
            unbound: machine.is_none(),
        }
    }

    pub fn matches(&self, current: &Self) -> bool {
        self.endpoint == current.endpoint
            && scp_relay_store::same_controller(
                self.member.as_deref(),
                current.member.as_deref(),
                self.binding_key.is_some()
                    && self.binding_key == current.binding_key
                    && (self.binding.is_none() || self.binding == current.binding),
            )
    }

    pub fn can_queue(&self, current: &Self) -> bool {
        // Mail queued while unbound cannot be handed out. The next bind clears it.
        self.matches(current)
            || (self.endpoint == current.endpoint && self.unbound && current.unbound)
    }

    pub fn guard(&self, row: &Endpoint, changes: &mut HubWrite) {
        changes.require_endpoints.push((
            self.endpoint.clone(),
            row.machine.clone(),
            row.handle.clone(),
        ));
        changes
            .require_bindings
            .push((row.machine.clone(), self.binding.clone()));
        if self.binding.is_none() && !self.unbound {
            changes.require_machines.push((row.machine.clone(), None));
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
    /// the latest endpoints for work under the account lock
    pub rows: std::sync::Mutex<Arc<Vec<Endpoint>>>,
    pub out: std::sync::Mutex<Outbox>,
    /// Advances on new work and transaction completion. Zero after a complete drain.
    pub staged_pending: AtomicUsize,
    /// Only intermediate chat polls back off after a failed flush.
    pub tick_retry: std::sync::Mutex<Option<(usize, tokio::time::Instant)>>,
    /// set when staging work inside a change failed, which fails the change
    pub failed: AtomicBool,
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

/// An unlocked read keeps the endpoints and bindings it was admitted with, including across upkeep.
#[derive(Clone)]
pub(super) struct ReadView {
    host: Arc<RelayHost>,
    pub rows: Arc<Vec<Endpoint>>,
    pub directory: Arc<Directory>,
    /// A grant holds the relay writer, including the only connection of a memory store.
    pub objective_machines: Option<HashSet<String>>,
    access: Arc<std::sync::Mutex<ReadAccess>>,
}

/// Visibility lookups made by the engine, including filters from saved views.
#[derive(Default)]
pub(super) struct ReadAccess {
    lineage: HashSet<String>,
    all_rows: bool,
    pub agents: Option<ObjCallerKind>,
    pub machine_member: bool,
    pub member_names: bool,
    pub stewards: bool,
}

impl ReadAccess {
    fn trace(&mut self, id: &str, ancestors: &[String]) {
        if self.agents != Some(ObjCallerKind::Agent) {
            self.lineage.insert(id.to_owned());
            self.lineage.extend(ancestors.iter().cloned());
        }
    }
}

fn same_endpoint(a: &Endpoint, b: &Endpoint) -> bool {
    a.id == b.id
        && a.machine == b.machine
        && a.handle == b.handle
        && a.kind == b.kind
        && a.token_hash.is_some() == b.token_hash.is_some()
}

fn same_parents(a: &Endpoint, b: &Endpoint) -> bool {
    if a.fields == b.fields {
        return true;
    }
    let (a, b) = (fields(a), fields(b));
    ["parent_ep", "parent_addr"]
        .iter()
        .all(|&key| a[key].as_str() == b[key].as_str())
}

impl ReadView {
    pub fn take_access(&self) -> ReadAccess {
        std::mem::take(&mut *locked(&self.access))
    }

    pub async fn sender(&self, old: &Endpoint) -> Result<Option<Endpoint>> {
        let host = &self.host;
        Ok(host
            .store
            .endpoints_named(
                &host.account_id,
                &old.machine,
                std::slice::from_ref(&old.handle),
            )
            .await?
            .into_iter()
            .find(|e| same_endpoint(old, e) && !retired(e)))
    }

    /// Check the sender and paths to its ancestors by address. A directory-wide filter can
    /// also gain matches, so it needs the complete set of endpoint identities.
    pub async fn check_rows(
        &self,
        access: &ReadAccess,
        sender: Option<&Endpoint>,
    ) -> Result<(bool, bool)> {
        let host = &self.host;
        let mut all = access.agents.is_some() || access.all_rows;
        if !all && access.lineage.is_empty() && sender.is_none() {
            return Ok((true, true));
        }
        if !all
            && let Some(old) = sender
            && (access.lineage.is_empty()
                || (access.lineage.len() == 1 && access.lineage.contains(&old.id)))
        {
            let Some(current) = self.sender(old).await? else {
                return Ok((false, false));
            };
            return Ok((
                true,
                access.lineage.is_empty() || same_parents(old, &current),
            ));
        }
        let mut named = BTreeMap::<&str, Vec<String>>::new();
        let mut expected = Vec::new();
        if !all {
            expected.extend(self.rows.iter().filter(|e| access.lineage.contains(&e.id)));
            all = expected.len() != access.lineage.len();
            if let Some(row) = sender
                && !access.lineage.contains(&row.id)
            {
                expected.push(row);
            }
            for &row in &expected {
                named
                    .entry(&row.machine)
                    .or_default()
                    .push(row.handle.clone());
            }
        }
        let mut current = Vec::new();
        // Bound round trips even for a long path across many machines.
        if all || named.len() > 2 || expected.len() > 500 {
            current = host.store.endpoints(&host.account_id, None).await?;
            expected = self.rows.iter().collect();
        } else {
            for (machine, handles) in named {
                current.extend(
                    host.store
                        .endpoints_named(&host.account_id, machine, &handles)
                        .await?,
                );
            }
        }
        let by_id: HashMap<_, _> = current.iter().map(|e| (&e.id, e)).collect();
        let live = sender.is_none_or(|old| {
            by_id
                .get(&old.id)
                .is_some_and(|e| same_endpoint(old, e) && !retired(e))
        });
        let subtree = access.agents == Some(ObjCallerKind::Agent);
        let unchanged = expected.len() == current.len()
            && expected.into_iter().all(|old| {
                by_id.get(&old.id).is_some_and(|e| {
                    same_endpoint(old, e)
                        && (!(subtree || access.lineage.contains(&old.id)) || same_parents(old, e))
                })
            });
        Ok((live, unchanged))
    }
}

tokio::task_local! {
    pub(super) static READ_VIEW: ReadView;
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
    pub fn needs_flush(&self) -> bool {
        self.staged_pending.load(Ordering::Acquire) != 0 || !locked(&self.out).is_empty()
    }

    pub fn tick_due(&self) -> bool {
        self.needs_flush()
            && locked(&self.tick_retry).is_none_or(|(before, next)| {
                self.staged_pending.load(Ordering::Acquire) != before
                    || tokio::time::Instant::now() >= next
            })
    }

    /// A cancelled INSERT or COMMIT can still land after another task's empty drain.
    pub fn pending_on_drop(&self) -> impl Drop + '_ {
        struct Pending<'a>(&'a AtomicUsize);
        impl Drop for Pending<'_> {
            fn drop(&mut self) {
                self.0.fetch_add(1, Ordering::Release);
            }
        }
        Pending(&self.staged_pending)
    }

    fn read_view<T>(&self, get: impl FnOnce(&ReadView) -> T) -> Option<T> {
        READ_VIEW
            .try_with(|view| std::ptr::eq(self, view.host.as_ref()).then(|| get(view)))
            .ok()
            .flatten()
    }

    pub fn rows(&self) -> Arc<Vec<Endpoint>> {
        self.read_view(|view| view.rows.clone())
            .unwrap_or_else(|| locked(&self.rows).clone())
    }

    pub fn refresh(&self, rows: Vec<Endpoint>) {
        *locked(&self.rows) = Arc::new(rows);
    }

    pub fn refresh_view(self: &Arc<Self>, rows: Vec<Endpoint>, directory: Directory) -> ReadView {
        let view = ReadView {
            host: self.clone(),
            rows: Arc::new(rows),
            directory: Arc::new(directory),
            objective_machines: None,
            access: Arc::default(),
        };
        *locked(&self.rows) = view.rows.clone();
        *locked(&self.directory) = Some(view.directory.clone());
        view
    }

    fn directory(&self) -> Option<Arc<Directory>> {
        self.read_view(|view| view.directory.clone())
            .or_else(|| locked(&self.directory).clone())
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

    async fn mail_holders(
        &self,
        recipients: &[String],
    ) -> std::result::Result<HashMap<String, MailHolder>, RelayError> {
        let rows = self.rows();
        let unavailable = || RelayError::new(ErrorCode::Unavailable, "recipient unavailable");
        let view = self.read_view(|v| (v.directory.clone(), v.objective_machines.is_some()));
        // A grant already holds the relay writer. Only its snapshot is available.
        let store =
            (!view.as_ref().is_some_and(|(_, grant)| *grant)).then_some(self.store.as_ref());
        let machines;
        let bindings = match &view {
            Some((directory, _)) => &directory.machines,
            None => {
                machines = self
                    .store
                    .machines(&self.account_id)
                    .await
                    .map_err(|_| unavailable())?;
                &machines
            }
        };
        let mut holders = HashMap::new();
        for id in recipients {
            if let Some(row) = rows.iter().find(|e| &e.id == id) {
                let holder = MailHolder::read(store, &self.account_id, row, bindings)
                    .await
                    .map_err(|_| unavailable())?;
                holders.insert(id.clone(), holder);
            }
        }
        Ok(holders)
    }

    /// Stages work in the objectives store: inside a change, in its transaction.
    pub async fn stage(&self, kind: &str, payload: &Value) -> std::result::Result<(), RelayError> {
        let _pending = self.pending_on_drop();
        self.sql
            .all(
                "INSERT INTO obj_host_outbox (kind, payload) VALUES (?, ?)",
                &[SqlValue::from(kind), SqlValue::from(payload.to_string())],
            )
            .await?;
        Ok(())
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
        let client = |ms: &[scp_relay_store::Machine]| {
            ms.iter().any(|m| m.name == machine && m.kind == "client")
        };
        if let Some(serves) = self
            .read_view(|view| {
                view.objective_machines
                    .as_ref()
                    .map(|ms| client(&view.directory.machines) || ms.contains(machine))
            })
            .flatten()
        {
            return serves;
        }
        let client = match self.read_view(|view| client(&view.directory.machines)) {
            Some(found) => found,
            None => self
                .store
                .machines(&self.account_id)
                .await
                .is_ok_and(|ms| client(&ms)),
        };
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
                self.staged_pending.fetch_add(1, Ordering::Release);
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
            self.read_view(|view| locked(&view.access).member_names = true);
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
            self.read_view(|view| locked(&view.access).stewards = true);
            return self.listed(input).await.map(|m| m.id);
        }
        let row = self.by_id(input).or_else(|| self.lookup(input));
        self.read_view(|view| {
            let mut access = locked(&view.access);
            if let Some(row) = &row {
                access.trace(&row.id, &[]);
                access.machine_member |= row.kind == "human" && !row.machine.is_empty();
            } else {
                access.all_rows = true;
            }
        });
        let row = row?;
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
            let f = fields(top);
            row = f["parent_addr"].as_str().and_then(|key| {
                rows.iter()
                    .find(|e| format!("{}/{}", e.machine, e.handle) == key)
            });
            // A missing local parent can later supersede a cross-machine parent.
            if f["parent_ep"].is_string() || (f["parent_addr"].is_string() && row.is_none()) {
                self.read_view(|view| locked(&view.access).all_rows = true);
            }
            if let Some(next) = row {
                if next.id == endpoint || out.contains(&next.id) || out.len() > 512 {
                    break;
                }
                out.push(next.id.clone());
            }
        }
        self.read_view(|view| locked(&view.access).trace(endpoint, &out));
        out
    }

    async fn authority(&self, a: &str, b: &str) -> bool {
        let rows = self.rows();
        let (Some(w), Some(d)) = (
            rows.iter().find(|e| e.id == a),
            rows.iter().find(|e| e.id == b),
        ) else {
            self.read_view(|view| locked(&view.access).all_rows = true);
            return false;
        };
        if w.kind != "agent" || w.id == d.id {
            return false;
        }
        let ancestors = scope::ancestors(d, &rows);
        self.read_view(|view| {
            let mut access = locked(&view.access);
            access.trace(b, &ancestors);
            access.trace(a, &[]);
        });
        ancestors.contains(&w.id)
    }

    async fn steward(&self, principal: &str) -> bool {
        self.read_view(|view| locked(&view.access).stewards = true);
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
        self.read_view(|view| locked(&view.access).agents = Some(caller.kind));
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
        let stage = async {
            let holders = self.mail_holders(&delivery.to).await?;
            let payload =
                json!({"id":validation::new_id("msg_"),"delivery":delivery,"holders":holders});
            self.stage("deliver", &payload).await
        };
        stage.await.inspect_err(|_| {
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
        let holders = if queued.request.obj.is_some() {
            self.mail_holders(std::slice::from_ref(&queued.to.id))
                .await?
        } else {
            HashMap::new()
        };
        self.stage(
            "request",
            &json!({"id":queued.id,"sender":queued.sender.id,"to":queued.to.id,"request":queued.request,"holders":holders}),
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
        self.staged_pending.fetch_add(1, Ordering::Release);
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
        self.staged_pending.fetch_add(1, Ordering::Release);
        Ok(())
    }
}
