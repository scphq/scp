//! Objectives (SPEC 21) on the relay: each account's org spaces in an engine of its own, with the account's members and endpoints as
//! principals. Owners and admins are stewards; a scoped session only reads. Asks and chat turns go out through the hub's own send
//! path, objectives messages reach only bridges that serve objectives, and dashboards of members who may see them hear the events.
use super::obj_host::{
    Directory, LiveKey, MailHolder, Outbox, Queued, READ_VIEW, ReadView, RelayHost,
};
use super::*;
use scp_core::protocol::{ErrorCode, LIMITS, RelayError};
use scp_objectives::engine::{
    AskSent, OBJ_CONCURRENT_READS, ObjChatLaunch, ObjSql, Objectives, SnapshotReader, SqlValue, sql,
};
use scp_objectives::sql_args;
use scp_objectives::store::{PostgresObjStore, SqliteObjStore};
use scp_objectives::types::{ObjCaller, ObjCallerKind};
use scp_relay_store::{
    Account, Delivery, Machine, Message as StoredMessage, NewDelivery, ObjectiveRecipient,
    PairEvent,
};
use std::collections::HashSet;
use std::path::PathBuf;
use validation::pattern;

/// Where each account's objectives live: beside the relay's own database, one store per account, since an engine keeps one home.
#[derive(Clone, Debug)]
pub enum ObjBackend {
    /// no objectives: the relay answers as one from before them
    Off,
    /// an in-memory SQLite database per account, for tests and in-memory relays
    Memory,
    /// a SQLite file per account in this directory
    Sqlite(PathBuf),
    /// a schema per account in this PostgreSQL database
    Postgres(String),
}

impl ObjBackend {
    /// The backend beside a relay store URL: a `<file>.obj` directory next to a SQLite file, memory for an in-memory store, and
    /// the same database for PostgreSQL.
    pub fn beside(store: &str) -> Self {
        if matches!(store, "sqlite::memory:" | "sqlite://:memory:") {
            return Self::Memory;
        }
        if let Some(path) = store
            .strip_prefix("sqlite://")
            .or_else(|| store.strip_prefix("sqlite:"))
        {
            let path = path.split('?').next().unwrap_or(path);
            if path.is_empty() || path == ":memory:" {
                return Self::Memory;
            }
            return Self::Sqlite(PathBuf::from(format!("{path}.obj")));
        }
        if store.starts_with("postgres://") || store.starts_with("postgresql://") {
            return Self::Postgres(store.to_owned());
        }
        Self::Off
    }
}

/// The backend and, for PostgreSQL, the pool that creates each account's schema.
pub(super) struct ObjStores {
    backend: ObjBackend,
    admin: tokio::sync::OnceCell<sqlx::PgPool>,
}

/// The name an account's store goes by: its id when that is a plain name, else a digest of it.
fn store_name(account_id: &str) -> String {
    if !account_id.is_empty()
        && account_id.len() <= 48
        && account_id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_')
    {
        account_id.to_ascii_lowercase()
    } else {
        crate::hash(account_id)[..32].to_owned()
    }
}

fn storage(detail: impl std::fmt::Display) -> RelayError {
    tracing::warn!("objectives store: {detail}");
    RelayError::new(ErrorCode::Unavailable, "the objectives store failed").with_retry(1)
}

impl ObjStores {
    pub fn new(backend: ObjBackend) -> Self {
        Self {
            backend,
            admin: tokio::sync::OnceCell::new(),
        }
    }

    pub fn served(&self) -> bool {
        !matches!(self.backend, ObjBackend::Off)
    }

    /// Let the socket receive the next frame while this request runs. The home checks the store at dispatch.
    pub fn socket_read(&self, body: &Value) -> bool {
        if matches!(self.backend, ObjBackend::Off | ObjBackend::Memory) {
            return false;
        }
        let method = match string(body, "method") {
            "obj_forward" => string(&body["params"], "method"),
            method => method,
        };
        OBJ_CONCURRENT_READS.contains(&method)
    }

    async fn admin(&self, url: &str) -> std::result::Result<&sqlx::PgPool, RelayError> {
        self.admin
            .get_or_try_init(|| async {
                sqlx::postgres::PgPoolOptions::new()
                    .max_connections(2)
                    .acquire_timeout(Duration::from_secs(5))
                    .connect(url)
                    .await
                    .map_err(storage)
            })
            .await
    }

    pub(super) fn schema(account_id: &str) -> String {
        format!("obj_{}", store_name(account_id))
    }

    /// Store names can be digests. Resolve only those missing from the hub's sweep.
    pub(super) async fn extend_accounts(
        &self,
        store: &dyn RelayStore,
        accounts: &mut Vec<Account>,
    ) -> std::result::Result<(), RelayError> {
        let mut names = HashSet::new();
        match &self.backend {
            ObjBackend::Off | ObjBackend::Memory => return Ok(()),
            ObjBackend::Sqlite(dir) => {
                let mut entries = match tokio::fs::read_dir(dir).await {
                    Ok(entries) => entries,
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
                    Err(e) => return Err(storage(e)),
                };
                while let Some(entry) = entries.next_entry().await.map_err(storage)? {
                    let file = entry.file_name();
                    if let Some(name) = file.to_str().and_then(|s| s.strip_suffix(".db")) {
                        names.insert(name.to_owned());
                    }
                }
            }
            ObjBackend::Postgres(url) => {
                names.extend(
                    sqlx::query_scalar::<_, String>(
                        "SELECT substr(schema_name, 5) FROM information_schema.schemata
                         WHERE left(schema_name, 4) = 'obj_'",
                    )
                    .fetch_all(self.admin(url).await?)
                    .await
                    .map_err(storage)?,
                );
            }
        }
        for account in accounts.iter() {
            if names.is_empty() {
                return Ok(());
            }
            names.remove(&store_name(&account.id));
        }
        if !names.is_empty() {
            accounts.extend(
                store
                    .accounts()
                    .await
                    .map_err(storage)?
                    .into_iter()
                    .filter(|a| names.contains(&store_name(&a.id))),
            );
        }
        Ok(())
    }

    /// Whether an account ever kept objectives, without creating its store.
    pub async fn exists(&self, account_id: &str) -> std::result::Result<bool, RelayError> {
        match &self.backend {
            ObjBackend::Off | ObjBackend::Memory => Ok(false),
            ObjBackend::Sqlite(dir) => dir
                .join(format!("{}.db", store_name(account_id)))
                .try_exists()
                .map_err(storage),
            ObjBackend::Postgres(url) => {
                let found: Option<(i32,)> = sqlx::query_as(
                    "SELECT 1 FROM information_schema.schemata WHERE schema_name = $1",
                )
                .bind(Self::schema(account_id))
                .fetch_optional(self.admin(url).await?)
                .await
                .map_err(storage)?;
                Ok(found.is_some())
            }
        }
    }

    /// An account's store, created on first use.
    pub async fn open(
        &self,
        account_id: &str,
    ) -> std::result::Result<Option<Arc<dyn ObjSql>>, RelayError> {
        Ok(Some(match &self.backend {
            ObjBackend::Off => return Ok(None),
            ObjBackend::Memory => Arc::new(SqliteObjStore::open(":memory:").await?),
            ObjBackend::Sqlite(dir) => {
                std::fs::create_dir_all(dir).map_err(storage)?;
                let path = dir.join(format!("{}.db", store_name(account_id)));
                Arc::new(SqliteObjStore::open(&path.to_string_lossy()).await?)
            }
            ObjBackend::Postgres(url) => {
                let schema = Self::schema(account_id);
                sqlx::query(&format!("CREATE SCHEMA IF NOT EXISTS \"{schema}\""))
                    .execute(self.admin(url).await?)
                    .await
                    .map_err(storage)?;
                let options =
                    <sqlx::postgres::PgConnectOptions as std::str::FromStr>::from_str(url)
                        .map_err(storage)?
                        .options([("search_path", schema.as_str())]);
                let pool = sqlx::postgres::PgPoolOptions::new()
                    .max_connections(4)
                    .min_connections(0)
                    .idle_timeout(Duration::from_secs(60))
                    .acquire_timeout(Duration::from_secs(5))
                    .connect_lazy_with(options);
                let digest = crate::hash(&schema);
                let key = i64::from_str_radix(&digest[..15], 16).unwrap_or(0);
                Arc::new(PostgresObjStore::from_pool(pool).with_lock_key(key))
            }
        }))
    }
}

/// The objectives store as the engine sees it: a change fails, and rolls back, when the hub could not stage its work in it. With
/// the test hook `SCP_TEST_HOST_WRITE_FAILS=<marker>`, read only while `SCP_TEST_HOOKS=1`, the hub's own write also fails after
/// the engine's work for any change whose result holds the marker.
struct HostSql {
    marker: Option<String>,
    host: Arc<RelayHost>,
    #[cfg(test)]
    pause: Arc<super::obj_tests::StatementPause>,
}

#[async_trait::async_trait]
impl ObjSql for HostSql {
    fn dialect(&self) -> scp_objectives::engine::Dialect {
        self.host.sql.dialect()
    }

    async fn all(
        &self,
        query: &str,
        params: &[scp_objectives::engine::SqlValue],
    ) -> std::result::Result<Vec<scp_objectives::engine::Row>, RelayError> {
        #[cfg(test)]
        if self.in_transaction() == Some(true) {
            self.pause.hit(query, params, true).await;
        }
        let rows = self.host.sql.all(query, params).await;
        #[cfg(test)]
        if rows.is_ok() && self.in_transaction() == Some(true) {
            self.pause.hit(query, params, false).await;
        }
        rows
    }

    async fn transaction<'a>(
        &'a self,
        work: scp_objectives::engine::sql::TxWork<'a>,
    ) -> std::result::Result<Value, RelayError> {
        let marker = self.marker.as_deref();
        let failed = &self.host.failed;
        let _pending = self.host.pending_on_drop();
        self.host
            .sql
            .transaction(Box::pin(async move {
                let out = work.await;
                let unstaged = failed.swap(false, std::sync::atomic::Ordering::SeqCst);
                let out = out?;
                if unstaged || marker.is_some_and(|m| out.to_string().contains(m)) {
                    return Err(RelayError::new(
                        ErrorCode::Unavailable,
                        "the host's write failed",
                    ));
                }
                Ok(out)
            }))
            .await
    }

    async fn read<'a>(
        &'a self,
        work: scp_objectives::engine::sql::TxWork<'a>,
    ) -> std::result::Result<Value, RelayError> {
        self.host.sql.read(work).await
    }

    fn snapshots(&self) -> bool {
        self.host.sql.snapshots()
    }

    fn concurrent_reader(&self) -> Option<&dyn SnapshotReader> {
        self.host.sql.concurrent_reader()
    }

    fn in_transaction(&self) -> Option<bool> {
        self.host.sql.in_transaction()
    }
}

/// An account's engine and the host it runs against.
pub(super) struct ObjHome {
    pub engine: Arc<Objectives>,
    pub host: Arc<RelayHost>,
    #[cfg(test)]
    pub pause: Arc<super::obj_tests::StatementPause>,
}

pub(super) fn carry_drop(endpoint: &str) -> (scp_relay_store::EventLog, scp_relay_store::Event) {
    audit(
        "objectives_mail_dropped",
        Some(endpoint),
        None,
        json!({"deliveries":1,"reason":"carry"}),
    )
}

pub(super) fn recipient_changed() -> Error {
    Error::new(
        "not_found",
        "message not delivered because the objectives recipient changed",
    )
}

/// The ordered outbox can retry its head after any recipient's notice commits.
#[derive(Default)]
struct StagedDrops {
    previous: Option<String>,
    recipients: HashSet<String>,
}

/// One delivery batch or replay page. Ordinary mail needs no objectives store or directory.
#[derive(Default)]
pub(super) struct MailAccess {
    context: tokio::sync::OnceCell<Option<(Arc<ObjHome>, ReadView)>>,
    spaces: HashMap<String, Option<String>>,
    visible: HashMap<(String, String), bool>,
}

impl MailAccess {
    pub(super) fn machines(&self) -> Option<&[Machine]> {
        let (_, view) = self.context.get()?.as_ref()?;
        Some(&view.directory.machines)
    }

    async fn caller(
        hub: &AccountHub,
        home: &ObjHome,
        view: &ReadView,
        recipient: &str,
    ) -> Option<ObjCaller> {
        let endpoint = view
            .rows
            .iter()
            .find(|e| e.id == recipient && !retired(e))?;
        let machine = view
            .directory
            .machines
            .iter()
            .find(|m| m.name == endpoint.machine)?;
        let member = hub.obj_member(&machine.actor_id, Some(view)).await.ok()?;
        if endpoint.kind != "human" {
            return Some(ObjCaller {
                principal: endpoint.id.clone(),
                kind: ObjCallerKind::Agent,
                steward: false,
                read_only: true,
            });
        }
        if let Some(member) = member {
            return Some(dash_caller(
                &format!("mb_{}", member.id),
                Some(role_name(member.role)),
            ));
        }
        let member = home.host.member("mb_0").await?;
        Some(dash_caller(&member.id, member.role.as_deref()))
    }

    pub(super) async fn can_receive(
        &mut self,
        hub: &AccountHub,
        recipient: &str,
        message: &Value,
    ) -> Result<bool> {
        let tag = &message["obj"];
        if !tag.is_null() && !hub.store.supports_objective_mail() {
            return Ok(false);
        }
        if !hub.obj_served() || !string(tag, "chat").is_empty() {
            return Ok(true);
        }
        // Replies on an item's thread need not carry the tag.
        let Some(item) = tag["item"]
            .as_str()
            .or_else(|| string(message, "thread").strip_prefix("obj:"))
            .filter(|id| !id.is_empty())
        else {
            return Ok(tag.is_null());
        };
        let Some((home, view)) = self.context.get_or_try_init(|| hub.mail_context()).await? else {
            return Ok(tag.is_null());
        };
        let engine = &home.engine;
        if !self.spaces.contains_key(item) {
            let space = sql::one(
                engine.sql(),
                "SELECT space FROM obj_items WHERE id = ?",
                &sql_args![item],
            )
            .await
            .map_err(relay_error)?
            .map(|row| row.str("space"))
            .transpose()
            .map_err(relay_error)?;
            self.spaces.insert(item.to_owned(), space);
        }
        let Some(space) = &self.spaces[item] else {
            return Ok(tag.is_null());
        };
        let key = (recipient.to_owned(), space.clone());
        if let Some(visible) = self.visible.get(&key) {
            return Ok(*visible);
        }
        let Some(caller) = Self::caller(hub, home, view, recipient).await else {
            return Ok(false);
        };
        let visible = engine
            .exclusive(
                false,
                Box::pin(async { engine.sees(&caller, space).await.map(Value::from) }),
            )
            .await
            .map_err(relay_error)?
            == true;
        self.visible.insert(key, visible);
        Ok(visible)
    }
}

/// Judge rounds share a request key. Reads and waits follow the originating connection, if any.
pub(super) struct Request<'a> {
    pub key: &'a str,
    pub connection: Option<&'a str>,
}

/// An authenticated read owned by its request task after the account lock is released.
pub(super) struct ObjRead {
    home: Arc<ObjHome>,
    view: ReadView,
    caller: ObjCaller,
    connection: Option<String>,
    socket: Option<SocketHandle>,
    from: String,
    method: String,
    params: Value,
    wait: u64,
}

impl ObjRead {
    /// None means the snapshot still has the same authority.
    async fn recheck(&self, hub: &AccountHub) -> Result<Option<ObjCaller>> {
        let mut caller = self.caller.clone();
        let released = || Error::new("unauthorized", "endpoint released");
        let member = caller.kind == ObjCallerKind::Member;
        let actor = caller.principal.strip_prefix("mb_").unwrap_or_default();
        let conn = self
            .connection
            .as_ref()
            .map(|id| {
                hub.connections
                    .get(id)
                    .ok_or_else(|| Error::new("unauthorized", "connection closed"))
            })
            .transpose()?;
        let bridge = conn.is_some_and(|c| c.role == "bridge");
        let sender = if bridge || conn.is_some_and(|c| c.role == "client") {
            Some(
                self.view
                    .rows
                    .iter()
                    .find(|e| e.id == self.from && !retired(e))
                    .ok_or_else(released)?,
            )
        } else {
            None
        };
        let access = self.view.take_access();
        let (live, mut unchanged) = self.view.check_rows(&access, sender).await?;
        let directory = &self.view.directory;
        let bound_agents = access.agents == Some(ObjCallerKind::Member);
        let machines = if bridge || !member || access.machine_member || bound_agents {
            let machines = hub.store.machines(&hub.account_id).await?;
            if access.machine_member || bound_agents {
                let owner = if actor == "0" { "" } else { actor };
                let relevant = |m: &&Machine| access.machine_member || m.actor_id == owner;
                fn binding(m: &Machine) -> (&str, &str) {
                    (&m.name, &m.actor_id)
                }
                unchanged &= directory
                    .machines
                    .iter()
                    .filter(relevant)
                    .map(binding)
                    .eq(machines.iter().filter(relevant).map(binding));
            }
            machines
        } else {
            Vec::new()
        };
        if let Some(conn) = conn {
            let grant = conn
                .grant
                .as_ref()
                .ok_or_else(|| Error::new("unauthorized", "missing grant"))?;
            let actor_id = if bridge || !member {
                let old = sender.ok_or_else(released)?;
                if bridge && (!live || old.machine != conn.machine || old.token_hash.is_some()) {
                    return Err(Error::new(
                        "not_found",
                        &format!("no endpoint {}/{}", conn.machine, old.handle),
                    ));
                }
                if !bridge && (conn.endpoint != self.from || old.machine != conn.machine || !live) {
                    return Err(released());
                }
                let binding = machines
                    .iter()
                    .find(|m| m.name == conn.machine)
                    .filter(|m| m.token_id == grant.token_id)
                    .ok_or_else(released)?;
                if !directory.machines.iter().any(|m| {
                    m.name == binding.name
                        && m.kind == binding.kind
                        && m.token_id == binding.token_id
                        && m.actor_id == binding.actor_id
                }) {
                    return Err(released());
                }
                if member && binding.actor_id.is_empty() {
                    let known = self.home.host.member(&caller.principal).await;
                    caller.steward &= known.is_some_and(|m| steward_role(m.role.as_deref()));
                }
                &binding.actor_id
            } else {
                if conn.role == "client" && (conn.endpoint != self.from || !live) {
                    return Err(released());
                }
                if grant.actor_id.is_empty() {
                    caller.steward &= matches!(grant.role, Role::Owner | Role::Admin);
                }
                &grant.actor_id
            };
            if sender.is_some_and(|e| (e.kind == "human") != member) {
                return Err(released());
            }
            if member {
                let expected = if actor_id.is_empty() {
                    "0"
                } else {
                    actor_id.as_str()
                };
                if actor != expected {
                    return Err(released());
                }
                caller.read_only |= grant.scoped || conn.role == "observer";
            }
        }
        if member || access.stewards || access.member_names || access.machine_member {
            let members = hub.store.members(&hub.account_id).await?;
            if access.stewards || access.member_names || access.machine_member {
                unchanged &= directory.members.len() == members.len()
                    && directory.members.iter().zip(&members).all(|(old, now)| {
                        old.id == now.id
                            && (!access.stewards || old.role == now.role)
                            && (!access.member_names || old.name == now.name)
                    });
            }
            if member {
                if let Some(member) = members.iter().find(|m| m.id == actor) {
                    caller.steward &= matches!(member.role, Role::Owner | Role::Admin);
                } else if actor != "0" || directory.members.iter().any(|m| m.id == actor) {
                    return Err(Error::new(
                        "unauthorized",
                        "the member is no longer in the account",
                    ));
                }
            }
        }
        Ok((!unchanged || caller != self.caller).then_some(caller))
    }

    async fn snapshot(&self) -> Result<Value> {
        #[cfg(test)]
        self.home.pause.reads.fetch_add(1, Ordering::SeqCst);
        let call = self
            .home
            .engine
            .call(&self.caller, &self.method, self.params.clone());
        READ_VIEW
            .scope(self.view.clone(), Box::pin(call))
            .await
            .map_err(relay_error)
    }

    async fn poll(&mut self, account: &Mutex<AccountHub>) -> Result<Value> {
        let mut result = self.snapshot().await?;
        if self.method == "obj_chat_messages" && self.wait > 0 {
            let until = tokio::time::Instant::now() + Duration::from_millis(self.wait);
            while !chat_ready(&result) {
                // A snapshot can drain another call's frames. Publish before sleeping if free.
                if self.home.host.tick_due()
                    && let Ok(mut hub) = account.try_lock()
                {
                    hub.obj_flush().await;
                }
                let last = wait_tick(until, self.socket.as_ref()).await?;
                self.authorize_tick().await?;
                result = self.snapshot().await?;
                if last {
                    break;
                }
            }
        }
        Ok(result)
    }

    pub(super) async fn run(mut self, account: &Mutex<AccountHub>) -> Result<Value> {
        let result = self.poll(account).await;
        // The last snapshot and its lease have ended. Only the result we return needs the lock.
        let mut hub = account.lock().await;
        let checked = async {
            if let Some(caller) = self.recheck(&hub).await? {
                self.view = hub.obj_view(&self.home, hub.all_endpoints().await?).await?;
                self.caller = caller;
                return self.snapshot().await;
            }
            result
        }
        .await;
        // A refused read can commit upkeep, and any reader can drain another call's callbacks.
        if self.home.host.needs_flush() {
            hub.obj_flush().await;
        }
        checked
    }

    async fn authorize_tick(&mut self) -> Result<()> {
        let host = &self.home.host;
        if self.caller.kind == ObjCallerKind::Member {
            let role = member_role(
                host.store.as_ref(),
                &host.account_id,
                &self.caller.principal,
            )
            .await?;
            if let Some(role) = role {
                self.caller.steward &= matches!(role, Role::Owner | Role::Admin);
            }
        } else {
            let sender = self
                .view
                .rows
                .iter()
                .find(|e| e.id == self.from)
                .ok_or_else(|| Error::new("unauthorized", "endpoint released"))?;
            if self.view.sender(sender).await?.is_none() {
                return Err(Error::new("unauthorized", "endpoint released"));
            }
        }
        Ok(())
    }
}

async fn wait_tick(until: tokio::time::Instant, socket: Option<&SocketHandle>) -> Result<bool> {
    let left = until.saturating_duration_since(tokio::time::Instant::now());
    let interval = Duration::from_millis(250);
    let sleep = tokio::time::sleep(left.min(interval));
    if let Some(socket) = socket {
        let mut close = socket.close.subscribe();
        tokio::select! {
            _ = close.wait_for(Option::is_some) => return Err(Error::new("unauthorized", "connection closed")),
            _ = sleep => {}
        }
    } else {
        sleep.await;
    }
    Ok(left <= interval)
}

async fn member_role(
    store: &dyn RelayStore,
    account_id: &str,
    principal: &str,
) -> Result<Option<Role>> {
    let id = principal.strip_prefix("mb_").unwrap_or_default();
    let role = store
        .members(account_id)
        .await?
        .into_iter()
        .find(|m| m.id == id)
        .map(|m| m.role);
    if role.is_none() && id != "0" {
        return Err(Error::new(
            "unauthorized",
            "the member is no longer in the account",
        ));
    }
    Ok(role)
}

fn chat_ready(result: &Value) -> bool {
    result["messages"].as_array().is_some_and(|m| !m.is_empty())
        || matches!(result["state"].as_str(), Some("ended" | "failed"))
}

const CHAT_STOP_MS: i64 = 86_400_000;

impl Connection {
    pub(super) fn bridge_binding(&self, machines: &[Machine]) -> Option<&str> {
        let binding = self.binding.as_deref()?;
        let grant = self.grant.as_ref()?;
        if grant.expires_at <= crate::now_ms() {
            return None;
        }
        machines
            .iter()
            .any(|m| {
                m.name == self.machine
                    && m.kind == "bridge"
                    && m.token_id == grant.token_id
                    && m.actor_id == grant.actor_id
                    && m.user_id == grant.user_id
                    && m.binding.as_deref() == Some(binding)
            })
            .then_some(binding)
    }
}

impl ObjHome {
    /// One committed read, independent of the launcher's endpoint and the chat's message retention.
    pub(super) async fn chat_states(
        &self,
        machine: &str,
        binding: &str,
        requested: &HashMap<&str, (usize, &str)>,
        now: i64,
    ) -> std::result::Result<Value, RelayError> {
        let ids: Vec<_> = requested.keys().copied().collect();
        let rows = self
            .engine
            .sql()
            .all(
                "SELECT c.id, c.endpoint, c.state, c.ended_at FROM obj_chats c
                 JOIN hub_chat_binding b ON b.chat = c.id
                 WHERE c.machine = ? AND b.binding = ?
                 AND c.id IN (SELECT value FROM json_each(?))",
                &[machine.into(), binding.into(), SqlValue::json_list(&ids)],
            )
            .await?;
        let mut states = vec!["unknown"; requested.len()];
        for row in rows {
            let id = row.str("id")?;
            let Some(&(index, endpoint)) = requested.get(id.as_str()) else {
                continue;
            };
            if row.str("endpoint")? != endpoint {
                continue;
            }
            states[index] = match (row.str("state")?.as_str(), row.opt_int("ended_at")?) {
                ("starting", None) => "starting",
                ("ready", None) => "ready",
                ("ended" | "failed", Some(at)) if at > now - CHAT_STOP_MS => "stop",
                _ => "unknown",
            };
        }
        Ok(json!({"states":states}))
    }

    /// A replay can reuse the original pin but cannot move it to a new binding.
    async fn chat_launch(
        &self,
        chat: &ObjChatLaunch,
        machine: &str,
        binding: &str,
        sync: bool,
    ) -> std::result::Result<bool, RelayError> {
        let db = self.engine.sql();
        if sync {
            db.all(
                "INSERT INTO hub_chat_binding (chat, binding)
                 SELECT id, ? FROM obj_chats WHERE id = ? AND machine = ? AND source = ?
                 AND endpoint = ? AND state = 'starting'
                 AND NOT EXISTS (SELECT 1 FROM hub_chat_binding WHERE chat = obj_chats.id)
                 ON CONFLICT(chat) DO NOTHING",
                &sql_args![binding, &chat.chat, machine, &chat.source, &chat.endpoint],
            )
            .await?;
        }
        let row = sql::one(
            db,
            "SELECT c.state, b.binding FROM obj_chats c
             LEFT JOIN hub_chat_binding b ON b.chat = c.id
             WHERE c.id = ? AND c.machine = ? AND c.source = ? AND c.endpoint = ?",
            &sql_args![&chat.chat, machine, &chat.source, &chat.endpoint],
        )
        .await?;
        let Some(row) = row else {
            return Err(RelayError::new(
                ErrorCode::Unavailable,
                "chat source changed",
            ));
        };
        if row.str("state")? != "starting" {
            return Ok(false);
        }
        let pin = row.opt_str("binding")?;
        if pin.as_deref().map_or(sync, |p| p != binding) {
            return Err(RelayError::new(
                ErrorCode::Unavailable,
                "chat binding changed",
            ));
        }
        Ok(true)
    }

    async fn chat_end_matches(&self, chat: &str, binding: &str) -> bool {
        match sql::one(
            self.engine.sql(),
            "SELECT binding FROM hub_chat_binding WHERE chat = ?",
            &sql_args![chat],
        )
        .await
        {
            Ok(Some(row)) => row.str("binding").is_ok_and(|pin| pin == binding),
            Ok(None) => true,
            Err(e) => {
                tracing::warn!(error = %e, "objectives chat end binding unavailable");
                false
            }
        }
    }
}

/// A committed ask or chat turn and the caller allowed to finish sending it after review.
pub(super) struct Kept {
    result: Value,
    holder: Option<MailHolder>,
    caller: ObjCaller,
    from: String,
    client: Option<String>,
    pub cancelled: Option<watch::Receiver<()>>,
}

impl Kept {
    async fn retract(&self, home: &ObjHome) -> std::result::Result<(), RelayError> {
        let spec = &self.result["send"];
        let outcome = if let Some(comment) = spec["comment"].as_str() {
            home.engine
                .host_ask_sent(
                    comment,
                    AskSent::Failed {
                        error: "unavailable".into(),
                    },
                )
                .await?;
            let mut out = self.result.clone();
            if let Some(map) = out.as_object_mut() {
                map.remove("send");
            }
            out["message"] = Value::Null;
            out["pending"] = json!(false);
            out["error"] = json!("unavailable");
            out
        } else {
            let (Some(chat), Some(seq)) =
                (spec["obj"]["chat"].as_str(), self.result["seq"].as_f64())
            else {
                return Err(storage("missing chat turn"));
            };
            home.host.drop_turn(chat, seq);
            home.engine.host_chat_unsend(chat, seq).await?;
            Value::Null
        };
        if let Some(client) = &self.client {
            home.engine
                .host_idem_store(&self.caller.principal, client, outcome)
                .await?;
        }
        Ok(())
    }
}

/// A wait an `obj_ask` or `obj_chat_messages` asked for, run with the account released.
pub(super) struct ObjWait {
    socket: Option<SocketHandle>,
    engine: Arc<Objectives>,
    store: Arc<dyn RelayStore>,
    account_id: String,
    caller: ObjCaller,
    method: String,
    params: Value,
    result: Value,
    until: tokio::time::Instant,
}

impl ObjWait {
    fn after(
        home: &ObjHome,
        caller: ObjCaller,
        method: &str,
        params: Value,
        result: &Value,
        wait: u64,
    ) -> Option<Self> {
        let waits = wait > 0
            && ((method == "obj_ask" && result["pending"] == true)
                || (method == "obj_chat_messages"
                    && result["messages"].as_array().is_some_and(Vec::is_empty)));
        waits.then(|| Self {
            socket: None,
            engine: home.engine.clone(),
            store: home.host.store.clone(),
            account_id: home.host.account_id.clone(),
            caller,
            method: method.to_owned(),
            params,
            result: result.clone(),
            until: tokio::time::Instant::now() + Duration::from_millis(wait),
        })
    }

    pub(super) async fn run(mut self) -> Result<Value> {
        let mut result = self.result.take();
        let mut caller = self.caller.clone();
        loop {
            let last = wait_tick(self.until, self.socket.as_ref()).await?;
            caller = self.reauthorized(caller).await?;
            if self.method == "obj_ask" {
                let ask = result["ask"]["id"].as_str().unwrap_or_default().to_owned();
                if let Some(answer) = self
                    .engine
                    .ask_answer(&caller, &ask)
                    .await
                    .map_err(relay_error)?
                {
                    result["answer"] = answer;
                    result["pending"] = json!(false);
                    return Ok(result);
                }
            } else {
                let again = self
                    .engine
                    .call(&caller, &self.method, self.params.clone())
                    .await
                    .map_err(relay_error)?;
                if chat_ready(&again) {
                    return Ok(again);
                }
            }
            if last {
                break;
            }
        }
        Ok(result)
    }
}

impl ObjWait {
    #[cfg(test)]
    pub(super) fn until(&self) -> tokio::time::Instant {
        self.until
    }

    #[cfg(test)]
    pub(super) fn for_test(
        engine: Arc<Objectives>,
        store: Arc<dyn RelayStore>,
        account_id: &str,
        principal: &str,
    ) -> Self {
        Self {
            socket: None,
            engine,
            store,
            account_id: account_id.into(),
            caller: ObjCaller {
                principal: principal.into(),
                kind: ObjCallerKind::Member,
                steward: false,
                read_only: false,
            },
            method: "obj_ask".into(),
            params: Value::Null,
            result: Value::Null,
            until: tokio::time::Instant::now(),
        }
    }

    #[cfg(test)]
    pub(super) fn set_deadline(&mut self, until: tokio::time::Instant) {
        self.until = until;
        self.result = json!({"pending":true,"ask":{"id":"cmt_none"}});
    }

    #[cfg(test)]
    pub(super) fn set_ask(&mut self, ask: &str) {
        self.result = json!({"pending":true,"ask":{"id":ask}});
    }

    /// The caller as it stands now: a member's role read again, and a caller that is gone ends the wait.
    pub(super) async fn reauthorized(&self, mut caller: ObjCaller) -> Result<ObjCaller> {
        match caller.kind {
            ObjCallerKind::Member => {
                if let Some(role) =
                    member_role(self.store.as_ref(), &self.account_id, &caller.principal).await?
                {
                    caller.steward = matches!(role, Role::Owner | Role::Admin);
                }
            }
            _ => {
                let live = self
                    .store
                    .endpoints(&self.account_id, None)
                    .await?
                    .into_iter()
                    .any(|e| e.id == caller.principal && !retired(&e));
                if !live {
                    return Err(Error::new("unauthorized", "endpoint released"));
                }
            }
        }
        Ok(caller)
    }
}

/// An engine refusal as the hub answers it: a conflict, or a refusal naming its batch op, keeps its version and op.
pub(super) fn relay_error(e: RelayError) -> Error {
    let mut out = Error::new(e.code.as_str(), &e.message);
    out.retry = e
        .retry_after_s
        .filter(|s| *s > 0)
        .map(|s| i64::try_from(s).unwrap_or(i64::MAX));
    let detail = e.detail.unwrap_or_default();
    out.details = if e.code == ErrorCode::JudgeRefused {
        Some(Box::new(Value::Object(detail)))
    } else if e.code == ErrorCode::Conflict || detail.contains_key("op") {
        let mut kept = serde_json::Map::new();
        for key in ["version", "op"] {
            if let Some(v) = detail.get(key) {
                kept.insert(key.into(), v.clone());
            }
        }
        Some(Box::new(Value::Object(kept)))
    } else {
        None
    };
    out
}

pub(super) fn role_name(role: Role) -> &'static str {
    match role {
        Role::Owner => "owner",
        Role::Admin => "admin",
        Role::Member => "member",
    }
}

fn steward_role(role: Option<&str>) -> bool {
    matches!(role, Some("owner" | "admin"))
}

/// A dashboard member as the caller objectives checks what it sees with.
fn dash_caller(member: &str, role: Option<&str>) -> ObjCaller {
    ObjCaller {
        principal: member.to_owned(),
        kind: ObjCallerKind::Member,
        steward: steward_role(role),
        read_only: false,
    }
}

/// Seconds an objectives call asks to wait, as a number or a numeric string, capped at the transport's `max_s`.
pub(super) fn wait_ms(wait: Option<&Value>, max_s: u64) -> u64 {
    let n = wait.map_or(0.0, scp_objectives::engine::js_to_number);
    if n > 0.0 {
        (n.min(max_s as f64) * 1000.0) as u64
    } else {
        0
    }
}

/// The methods `POST /v1/obj/rpc` refuses: a bridge's, a watch, and the launcher's and grant mapping's.
const NOT_OVER_HTTP: &[&str] = &[
    "obj_forward",
    "obj_watch",
    "obj_chat_sync",
    "obj_chat_state",
    "obj_chat_reply",
    "obj_grant_map",
];

/// The member a signed-in HTTP request acts as.
#[derive(Clone, Debug)]
pub struct ObjMember {
    /// its member id, which its principal `mb_<id>` carries
    pub id: String,
    pub name: String,
    pub role: Role,
    pub scoped: bool,
}

/// What a fresh check of a signed-in request's credential found before a later batch entry.
pub enum SignedIn {
    Holds,
    Ended,
    Undecided,
}

impl AccountHub {
    pub(super) fn obj_served(&self) -> bool {
        self.obj_stores.served()
    }

    /// The account's engine, opened and migrated on first use.
    pub(super) async fn obj_home(&self) -> Result<Arc<ObjHome>> {
        self.obj
            .get_or_try_init(|| self.open_obj_home())
            .await
            .cloned()
    }

    async fn open_obj_home(&self) -> Result<Arc<ObjHome>> {
        let sql = self
            .obj_stores
            .open(&self.account_id)
            .await
            .map_err(relay_error)?
            .ok_or_else(|| Error::new("method_not_found", "this relay serves no objectives"))?;
        let host = Arc::new(RelayHost {
            account_id: self.account_id.clone(),
            handle: self.handle.clone(),
            store: self.store.clone(),
            limits: self.limits.clone(),
            sql: sql.clone(),
            rows: std::sync::Mutex::default(),
            out: std::sync::Mutex::default(),
            staged_pending: AtomicUsize::new(1),
            tick_retry: std::sync::Mutex::default(),
            failed: AtomicBool::new(false),
            skew: std::sync::atomic::AtomicI64::new(0),
            directory: std::sync::Mutex::default(),
        });
        #[cfg(test)]
        let pause = Arc::new(super::obj_tests::StatementPause::default());
        let engine_sql: Arc<dyn ObjSql> = Arc::new(HostSql {
            marker: std::env::var("SCP_TEST_HOOKS")
                .is_ok_and(|v| v == "1")
                .then(|| std::env::var("SCP_TEST_HOST_WRITE_FAILS").ok())
                .flatten()
                .filter(|m| !m.is_empty()),
            host: host.clone(),
            #[cfg(test)]
            pause: pause.clone(),
        });
        let engine = Arc::new(
            Objectives::new(engine_sql, host.clone(), Some(self.limits.objectives()))
                .with_concurrent_reads(),
        );
        engine.migrate().await.map_err(relay_error)?;
        let (big, serial) = match sql.dialect() {
            scp_objectives::engine::Dialect::Sqlite => {
                ("INTEGER", "INTEGER PRIMARY KEY AUTOINCREMENT")
            }
            scp_objectives::engine::Dialect::Postgres => ("BIGINT", "BIGSERIAL PRIMARY KEY"),
        };
        for statement in [
            format!(
                "CREATE TABLE IF NOT EXISTS obj_member_names (id TEXT PRIMARY KEY, name TEXT NOT NULL, role TEXT, at {big} NOT NULL)"
            ),
            "CREATE TABLE IF NOT EXISTS obj_host_state (key TEXT PRIMARY KEY, value TEXT NOT NULL)"
                .to_owned(),
            "CREATE TABLE IF NOT EXISTS hub_chat_binding (
                chat TEXT PRIMARY KEY,
                binding TEXT NOT NULL
            )"
            .to_owned(),
            format!(
                "CREATE TABLE IF NOT EXISTS obj_host_outbox (id {serial}, kind TEXT NOT NULL, payload TEXT NOT NULL)"
            ),
        ] {
            sql.all(&statement, &[]).await.map_err(relay_error)?;
        }
        Ok(Arc::new(ObjHome {
            engine,
            host,
            #[cfg(test)]
            pause,
        }))
    }

    /// Whether the account keeps objectives spaces, which are its records and never idle.
    pub(super) async fn obj_holds(&mut self) -> Result<bool> {
        if !self.obj_served() {
            return Ok(false);
        }
        if !self.obj.initialized()
            && !self
                .obj_stores
                .exists(&self.account_id)
                .await
                .map_err(relay_error)?
        {
            return Ok(false);
        }
        let home = self.obj_home().await?;
        let held = home
            .engine
            .sql()
            .all("SELECT id FROM obj_spaces LIMIT 1", &[])
            .await
            .map_err(relay_error)?;
        Ok(!held.is_empty())
    }

    /// Whether a machine serves objectives: a client machine, or one whose bridge said `objectives`.
    pub(super) async fn obj_machine(&self, machine: &str, machines: &[Machine]) -> Result<bool> {
        if machine.is_empty() {
            return Ok(false);
        }
        if machines
            .iter()
            .any(|m| m.name == machine && m.kind == "client")
        {
            return Ok(true);
        }
        Ok(self
            .store
            .state(&self.account_id, &obj_machine_key(machine))
            .await?
            .is_some())
    }

    pub(super) fn obj_machine_change(machine: &str, objectives: bool) -> (String, Option<String>) {
        (
            obj_machine_key(machine),
            objectives.then(|| "true".to_owned()),
        )
    }

    pub(super) async fn obj_chat_sync(&mut self, c: &Connection, p: &Value) -> Result<Value> {
        let chats = p["chats"]
            .as_array()
            .filter(|chats| !chats.is_empty() && p.as_object().is_some_and(|o| o.len() == 1))
            .ok_or_else(|| invalid("chats is a non-empty list of {chat, endpoint}"))?;
        if chats.len() > 64 {
            return Err(Error::new("too_large", "at most 64 chats per call"));
        }
        let mut requested = HashMap::with_capacity(chats.len());
        for (index, entry) in chats.iter().enumerate() {
            let chat = string(entry, "chat");
            let endpoint = string(entry, "endpoint");
            if entry.as_object().is_none_or(|o| o.len() != 2)
                || !pattern!(r"^chat_[A-Za-z0-9_-]+$", chat)
                || !pattern!(r"^chat-[a-z0-9]{6}$", endpoint)
                || requested.insert(chat, (index, endpoint)).is_some()
            {
                return Err(invalid("expected distinct chat ids with endpoint handles"));
            }
        }
        let machines = self.store.machines(&self.account_id).await?;
        let stale = || Error::new("unauthorized", "the machine binding is no longer current");
        let binding = c.bridge_binding(&machines).ok_or_else(stale)?;
        if !self.obj_machine(&c.machine, &machines).await? {
            return Err(stale());
        }
        let home = self.obj_home().await?;
        home.chat_states(&c.machine, binding, &requested, home.engine.host().now())
            .await
            .map_err(relay_error)
    }

    /// An account member as an objectives caller (SPEC 21.1): owners and admins are stewards; a scoped session only reads. The hub
    /// notes the member's name and role as the call carries them.
    pub(super) async fn obj_member_caller(
        &mut self,
        actor: Option<&str>,
        role: Option<Role>,
        read_only: bool,
        name: Option<&str>,
    ) -> Result<ObjCaller> {
        let home = self.obj_home().await?;
        let principal = format!("mb_{}", actor.unwrap_or("0"));
        let known = home.host.member(&principal).await;
        let role = role.map(role_name);
        let effective: Option<String> = match (role, &known) {
            (Some(role), _) => Some(role.to_owned()),
            (None, None) => actor.is_none().then(|| "owner".to_owned()),
            (None, Some(known)) => known.role.clone(),
        };
        if name.is_some_and(|n| known.as_ref().is_none_or(|k| k.name != n))
            || known.is_none()
            || role.is_some_and(|r| known.as_ref().and_then(|k| k.role.as_deref()) != Some(r))
        {
            let name = name
                .map(str::to_owned)
                .or_else(|| known.as_ref().map(|k| k.name.clone()))
                .unwrap_or_else(|| principal.clone());
            home.host
                .note_member(&principal, &name, effective.as_deref())
                .await
                .map_err(relay_error)?;
        }
        Ok(ObjCaller {
            principal,
            kind: ObjCallerKind::Member,
            steward: steward_role(effective.as_deref()),
            read_only,
        })
    }

    async fn obj_view(&self, home: &ObjHome, rows: Vec<Endpoint>) -> Result<ReadView> {
        let directory = Directory {
            members: self.store.members(&self.account_id).await?,
            machines: self.store.machines(&self.account_id).await?,
        };
        Ok(home.host.refresh_view(rows, directory))
    }

    /// Replay and wake scans can precede the first objectives call after a restart.
    pub(super) async fn mail_context(&self) -> Result<Option<(Arc<ObjHome>, ReadView)>> {
        if !self.obj.initialized()
            && !self
                .obj_stores
                .exists(&self.account_id)
                .await
                .map_err(relay_error)?
        {
            return Ok(None);
        }
        let home = Box::pin(self.obj_home()).await?;
        let view = self.obj_view(&home, self.all_endpoints().await?).await?;
        Ok(Some((home, view)))
    }

    /// Admission and the snapshot use the same endpoint, member and binding rows.
    async fn obj_read_view(
        &mut self,
        method: &str,
        rows: Vec<Endpoint>,
    ) -> Result<Option<ReadView>> {
        if OBJ_CONCURRENT_READS.contains(&method) {
            let home = self.obj_home().await?;
            let sql = home.engine.sql();
            if sql.concurrent_reader().is_some() && sql.in_transaction() == Some(false) {
                return self.obj_view(&home, rows).await.map(Some);
            }
        }
        Ok(None)
    }

    /// One engine call under the account lock.
    pub(super) async fn obj_engine(
        &mut self,
        caller: &ObjCaller,
        method: &str,
        params: Value,
    ) -> Result<Value> {
        if method == "obj_batch"
            && params["ops"]
                .as_array()
                .is_some_and(|ops| ops.iter().any(|op| op["method"] == "obj_chat_sync"))
        {
            return Err(Error::new("method_not_found", "a bridge method only"));
        }
        let home = self.obj_home().await?;
        self.obj_view(&home, self.all_endpoints().await?).await?;
        match Box::pin(home.engine.call(caller, method, params)).await {
            Ok(value) => Ok(value),
            Err(e) => {
                self.obj_flush().await;
                Err(relay_error(e))
            }
        }
    }

    /// An `obj_*` call from a hub client: its human acts as the member of its grant, its agent as itself.
    pub(super) async fn obj_client(
        &mut self,
        request: Request<'_>,
        conn: &Connection,
        method: &str,
        p: &Value,
        rows: Vec<Endpoint>,
    ) -> Result<xacct::Dispatch> {
        if method == "obj_chat_sync" {
            return Err(Error::new("method_not_found", "a bridge method only"));
        }
        if method == "obj_watch" {
            return Err(Error::new(
                "method_not_found",
                "a hub client follows objectives on the dashboard event stream",
            ));
        }
        let g = conn
            .grant
            .clone()
            .ok_or_else(|| Error::new("unauthorized", "missing grant"))?;
        if conn.role == "client" && conn.endpoint.is_empty() {
            return Err(Error::new("unauthorized", "endpoint released"));
        }
        let me = if conn.endpoint.is_empty() {
            None
        } else {
            Some(
                rows.iter()
                    .find(|e| e.id == conn.endpoint && !retired(e))
                    .cloned()
                    .ok_or_else(|| Error::new("unauthorized", "endpoint released"))?,
            )
        };
        let from = match &me {
            Some(e) => e.id.clone(),
            None => Self::obj_human(&rows)?,
        };
        let view = self.obj_read_view(method, rows).await?;
        let caller = match &me {
            Some(e) if e.kind != "human" => ObjCaller {
                principal: e.id.clone(),
                kind: ObjCallerKind::Agent,
                steward: false,
                read_only: false,
            },
            _ => {
                let actor = self.obj_member(&g.actor_id, view.as_ref()).await?;
                self.obj_member_caller(
                    actor.as_ref().map(|m| m.id.as_str()),
                    Some(actor.as_ref().map_or(g.role, |m| m.role)),
                    me.is_none() || g.scoped,
                    actor.as_ref().map(|m| m.name.as_str()),
                )
                .await?
            }
        };
        let max_s = if conn.socket.is_some() {
            LIMITS.wait_max_s
        } else {
            self.limits.duration("httpWaitS", 25)
        };
        self.obj_call(request, conn.clone(), caller, method, p, &from, max_s, view)
            .await
    }

    /// `obj_forward` from a bridge: its machine's human acts as the member who bound the machine, an agent as itself; `narrow`
    /// only reads.
    pub(super) async fn obj_forward(
        &mut self,
        request: Request<'_>,
        c: &Connection,
        p: &Value,
    ) -> Result<xacct::Dispatch> {
        if p["method"] == "obj_chat_sync" {
            return Err(Error::new("method_not_found", "a bridge method only"));
        }
        let from = p["from"]
            .as_str()
            .filter(|s| !s.contains('/'))
            .ok_or_else(|| invalid("from is a handle on the bridge's own machine"))?;
        let rows = self.all_endpoints().await?;
        let sender = rows
            .iter()
            .find(|e| {
                !retired(e) && e.machine == c.machine && e.handle == from && e.token_hash.is_none()
            })
            .cloned()
            .ok_or_else(|| Error::new("not_found", &format!("no endpoint {}/{from}", c.machine)))?;
        let method = p["method"]
            .as_str()
            .filter(|m| m.starts_with("obj_") && !matches!(*m, "obj_forward" | "obj_watch"))
            .ok_or_else(|| invalid("method is an objectives method"))?
            .to_owned();
        let narrow = p["narrow"] == true;
        let view = self.obj_read_view(&method, rows).await?;
        let caller = self
            .bridge_obj_caller(c, &sender, narrow, view.as_ref())
            .await?;
        let params = match p.get("params") {
            None => json!({}),
            Some(v) if v.is_object() => v.clone(),
            Some(_) => return Err(invalid("params must be an object")),
        };
        let origin = Connection {
            machine: c.machine.clone(),
            ..Connection::default()
        };
        self.obj_call(
            request,
            origin,
            caller,
            &method,
            &params,
            &sender.id,
            LIMITS.wait_max_s,
            view,
        )
        .await
    }

    pub(super) async fn bridge_obj_caller(
        &mut self,
        c: &Connection,
        sender: &Endpoint,
        narrow: bool,
        view: Option<&ReadView>,
    ) -> Result<ObjCaller> {
        if sender.kind != "human" {
            return Ok(ObjCaller {
                principal: sender.id.clone(),
                kind: ObjCallerKind::Agent,
                steward: false,
                read_only: narrow,
            });
        }
        let fetched;
        let machines = if let Some(view) = view {
            &view.directory.machines
        } else {
            fetched = self.store.machines(&self.account_id).await?;
            &fetched
        };
        let bound = machines
            .iter()
            .find(|m| m.name == c.machine)
            .map(|m| m.actor_id.as_str())
            .unwrap_or_default();
        let actor = self.obj_member(bound, view).await?;
        let full = c.grant.as_ref().is_some_and(|g| !g.scoped);
        self.obj_member_caller(
            actor.as_ref().map(|m| m.id.as_str()),
            actor.as_ref().map(|m| m.role),
            !full || narrow,
            actor.as_ref().map(|m| m.name.as_str()),
        )
        .await
    }

    /// The account member with this id as the account holds it now, with its current role; a member who left is `unauthorized`.
    async fn obj_member(
        &self,
        member: &str,
        view: Option<&ReadView>,
    ) -> Result<Option<scp_relay_store::Member>> {
        if member.is_empty() {
            return Ok(None);
        }
        let fetched;
        let members = if let Some(view) = view {
            &view.directory.members
        } else {
            fetched = self.store.members(&self.account_id).await?;
            &fetched
        };
        members
            .iter()
            .find(|m| m.id == member)
            .cloned()
            .map(Some)
            .ok_or_else(|| Error::new("unauthorized", "the member is no longer in the account"))
    }

    /// The state change that hands a reply on an ask's thread to objectives, written with the reply itself so the handoff is
    /// never lost: the answer is taken from it until it is recorded. Each ask has a key of its own, so replies to different asks
    /// that commit together never overwrite each other's.
    pub(super) async fn obj_answer_handoff(
        &self,
        message: &str,
        from: &str,
        body: &str,
    ) -> Result<(String, Option<String>)> {
        let key = format!("{OBJ_ANSWERS}{message}");
        let mut pending: Vec<Value> = self
            .store
            .state(&self.account_id, &key)
            .await?
            .and_then(|v| serde_json::from_str(&v).ok())
            .unwrap_or_default();
        pending.push(json!({"message":message,"from":from,"body":body}));
        Ok((key, Some(Value::Array(pending).to_string())))
    }

    /// Records the answers replies handed over under these keys, or under those of every ask still open, keeping what could not
    /// be recorded yet.
    pub(super) async fn obj_answers(&mut self, keys: Option<Vec<String>>) {
        if keys.as_ref().is_some_and(Vec::is_empty) {
            return;
        }
        let Ok(home) = self.obj_home().await else {
            tracing::warn!(
                "objectives: replies wait to answer their asks: the store is unavailable"
            );
            return;
        };
        let keys = match keys {
            Some(keys) => keys,
            None => match home
                .engine
                .sql()
                .all("SELECT message FROM obj_asks", &[])
                .await
            {
                Ok(rows) => rows
                    .into_iter()
                    .filter_map(|row| row.str("message").ok())
                    .map(|message| format!("{OBJ_ANSWERS}{message}"))
                    .collect(),
                Err(e) => {
                    tracing::warn!(error = %e, "objectives: open asks unreadable for their answers");
                    return;
                }
            },
        };
        if keys.is_empty() {
            return;
        }
        let Ok(held) = self.store.states(&self.account_id, &keys).await else {
            tracing::warn!("objectives: handed over answers unreadable until the next flush");
            return;
        };
        if held.is_empty() {
            return;
        }
        for (key, raw) in held {
            let pending: Vec<Value> = serde_json::from_str(&raw).unwrap_or_default();
            let mut recorded = true;
            for answer in pending {
                let done = home
                    .engine
                    .host_answered(
                        answer["message"].as_str().unwrap_or_default(),
                        answer["from"].as_str().unwrap_or_default(),
                        answer["body"].as_str().unwrap_or_default(),
                    )
                    .await;
                if let Err(e) = done {
                    tracing::warn!(error = %e, "objectives: a reply waits to answer its ask");
                    recorded = false;
                    break;
                }
            }
            if recorded
                && self
                    .store
                    .put_state(&self.account_id, &key, None)
                    .await
                    .is_err()
            {
                tracing::warn!(
                    "objectives: recorded answers stay handed over until the next flush"
                );
            }
        }
        self.obj_flush().await;
    }

    /// Hands the open items of retired agents to their spawn parents (SPEC 21.6), once their retirement committed.
    pub(super) async fn obj_release(&mut self, agents: &[String]) {
        if agents.is_empty()
            || !self.obj_served()
            || (!self.obj.initialized()
                && !self
                    .obj_stores
                    .exists(&self.account_id)
                    .await
                    .unwrap_or(false))
        {
            return;
        }
        let Ok(home) = self.obj_home().await else {
            tracing::warn!("objectives: retired agents keep their items: the store is unavailable");
            return;
        };
        let Ok(rows) = self.all_endpoints().await else {
            tracing::warn!("objectives: lane release waits for the endpoint directory");
            return;
        };
        home.host.refresh(rows);
        for agent in agents {
            if let Err(e) = home.engine.release(agent, Some("parent")).await {
                tracing::warn!(error = %e, "objectives: a retired agent keeps its items");
            }
        }
        self.obj_flush().await;
    }

    /// Retired rows keep their ids even if a new machine takes the old name.
    pub(super) async fn obj_retry_releases(&mut self, gone: std::collections::HashSet<String>) {
        if gone.is_empty() || (!self.obj.initialized() && !self.obj_holds().await.unwrap_or(false))
        {
            return;
        }
        let Some(home) = self.obj.get().cloned() else {
            return;
        };
        let Ok(open) = home
            .engine
            .sql()
            .all(
                "SELECT DISTINCT agent FROM obj_items WHERE agent IS NOT NULL AND archived_at IS NULL AND state_cat NOT IN ('completed', 'canceled')",
                &[],
            )
            .await
        else {
            tracing::warn!("objectives: could not read open lanes");
            return;
        };
        let agents: Vec<_> = open
            .iter()
            .filter_map(|row| row.str("agent").ok())
            .filter(|id| gone.contains(id))
            .collect();
        self.obj_release(&agents).await;
    }

    /// Retracts an interrupted chat turn or marks an ask unavailable, reserving its client_id until cleanup succeeds.
    pub(super) async fn obj_abandon(&mut self, request: &str) {
        let Some(kept) = self.obj_kept.get_mut(request) else {
            return;
        };
        kept.cancelled = None;
        let Some(home) = self.obj.get() else {
            return;
        };
        if let Err(e) = kept.retract(home).await {
            tracing::warn!(error = %e, "objectives: interrupted send awaits cleanup");
            return;
        }
        if let Some(client) = &kept.client {
            self.obj_sending
                .remove(&format!("{}\u{0}{client}", kept.caller.principal));
        }
        self.obj_kept.remove(request);
        self.obj_flush().await;
    }

    /// A retry can acquire the account before the interrupted judge task does.
    async fn obj_reap(&mut self) {
        let abandoned: Vec<_> = self
            .obj_kept
            .iter()
            .filter(|(_, kept)| {
                kept.cancelled
                    .as_ref()
                    .is_none_or(|c| c.has_changed().is_err())
            })
            .map(|(id, _)| id.clone())
            .collect();
        for request in abandoned {
            self.obj_abandon(&request).await;
        }
    }

    /// The account's own human endpoint, which a member's asks come from.
    fn obj_human(rows: &[Endpoint]) -> Result<String> {
        rows.iter()
            .find(|e| e.kind == "human" && e.machine.is_empty() && !retired(e))
            .map(|e| e.id.clone())
            .ok_or_else(|| Error::new("unavailable", "the account has no human endpoint"))
    }

    /// One `obj_*` call as a caller the hub authenticated. An ask or a chat turn then goes out through the hub's send path from
    /// `from`, and its deliveries, events and chats go out once it committed.
    #[allow(clippy::too_many_arguments)]
    pub(super) async fn obj_call(
        &mut self,
        request: Request<'_>,
        mut origin: Connection,
        caller: ObjCaller,
        method: &str,
        params: &Value,
        from: &str,
        wait_max_s: u64,
        view: Option<ReadView>,
    ) -> Result<xacct::Dispatch> {
        let mut local = params.as_object().cloned().unwrap_or_default();
        local.remove("home");
        let wait = local.remove("wait_s");
        let local = Value::Object(local);
        let socket = request
            .connection
            .and_then(|id| self.connections.get(id))
            .and_then(|c| c.socket.clone());
        if let Some(view) = view {
            return Ok(xacct::Dispatch::ObjRead(Box::new(ObjRead {
                home: self.obj_home().await?,
                view,
                caller,
                connection: request.connection.map(str::to_owned),
                socket,
                from: from.to_owned(),
                method: method.to_owned(),
                params: local,
                wait: wait_ms(wait.as_ref(), wait_max_s),
            })));
        }
        let request = request.key;
        let sends = matches!(method, "obj_ask" | "obj_chat_send");
        let client_id = params["client_id"].as_str().map(str::to_owned);
        let sending = client_id
            .as_ref()
            .filter(|_| sends)
            .map(|key| format!("{}\u{0}{key}", caller.principal));
        let kept = if sends {
            if !self.obj_kept.contains_key(request)
                && sending
                    .as_ref()
                    .is_some_and(|key| self.obj_sending.contains(key))
            {
                self.obj_reap().await;
            }
            if let Some(kept) = self.obj_kept.get(request)
                && (kept.caller != caller || kept.from != from || kept.client != client_id)
            {
                return Err(Error::new("unauthorized", "the sending principal changed"));
            }
            self.obj_kept.remove(request).map(|kept| {
                origin.obj_holder = kept.holder;
                kept.result
            })
        } else {
            None
        };
        let busy = || {
            let mut busy = Error::new(
                "unavailable",
                "a call with this client_id is still being sent: retry",
            );
            busy.retry = Some(1);
            busy
        };
        if kept.is_none()
            && let (Some(key), Some(client)) = (&sending, &client_id)
            && let Some(unsettled) = self.obj_unsettled.get(key).cloned()
        {
            let home = self.obj_home().await?;
            if home
                .engine
                .host_idem_store(&caller.principal, client, unsettled.clone())
                .await
                .is_err()
            {
                return Err(busy());
            }
            self.obj_unsettled.remove(key);
            self.obj_sending.remove(key);
            if !unsettled.is_null() {
                return Ok(xacct::Dispatch::Done(unsettled));
            }
        }
        if kept.is_none()
            && let Some(key) = &sending
            && self.obj_sending.contains(key)
        {
            return Err(busy());
        }
        let mut result = match kept {
            Some(kept) => kept,
            None => self.obj_engine(&caller, method, local.clone()).await?,
        };
        let home = self.obj_home().await?;
        if sends {
            if result["duplicate"] == true {
                if let Some(map) = result.as_object_mut() {
                    map.remove("duplicate");
                    map.remove("send");
                }
            } else {
                if let Some(key) = &sending {
                    self.obj_sending.insert(key.clone());
                }
                let sent = self
                    .obj_send(&mut origin, method, result.clone(), from, &params["chat"])
                    .await;
                let pending = sent.is_err() && self.judge.has_pending();
                let settled = match (&sent, &client_id) {
                    (_, None) => true,
                    _ if pending => true,
                    (Ok(sent), Some(client)) => home
                        .engine
                        .host_idem_store(&caller.principal, client, sent.clone())
                        .await
                        .is_ok(),
                    (Err(_), Some(client)) => home
                        .engine
                        .host_idem_store(&caller.principal, client, Value::Null)
                        .await
                        .is_ok(),
                };
                if let Some(key) = &sending
                    && !pending
                {
                    if settled {
                        self.obj_sending.remove(key);
                    } else {
                        tracing::warn!("objectives: a send's final result waits to be recorded");
                        let last = sent.as_ref().map_or(Value::Null, Clone::clone);
                        self.obj_unsettled.insert(key.clone(), last);
                    }
                }
                match sent {
                    Ok(sent) => {
                        result = sent;
                    }
                    Err(error) if self.judge.has_pending() => {
                        self.obj_kept.insert(
                            request.to_owned(),
                            Kept {
                                result,
                                holder: origin.obj_holder,
                                caller,
                                from: from.to_owned(),
                                client: client_id,
                                cancelled: None,
                            },
                        );
                        return Err(error);
                    }
                    Err(error) => {
                        self.obj_flush().await;
                        return Err(error);
                    }
                }
            }
        }
        self.obj_flush().await;
        if matches!(caller.kind, ObjCallerKind::Member)
            && matches!(method, "obj_inbox_mark" | "obj_batch")
        {
            let unread = home
                .engine
                .exclusive(
                    false,
                    Box::pin(async {
                        home.engine.unread(&caller.principal).await.map(Value::from)
                    }),
                )
                .await
                .ok();
            let mut frame = json!({"type": crate::dashboard::INBOX_CHANGED, "unread": unread});
            frame[OBJ_AUDIENCE] = json!([caller.principal]);
            let _ = self.dashboard.send(frame);
        }
        let wait = wait_ms(wait.as_ref(), wait_max_s);
        if let Some(mut wait) = ObjWait::after(&home, caller, method, local, &result, wait) {
            wait.socket = socket;
            return Ok(xacct::Dispatch::ObjWait(Box::new(wait)));
        }
        Ok(xacct::Dispatch::Done(result))
    }

    /// Only holder changes count for old sends. Connection activity updates last_seen.
    async fn legacy_holder(
        &self,
        row: &Endpoint,
        machines: &[Machine],
        stored_at: i64,
    ) -> Result<bool> {
        if row.created_at > stored_at {
            return Ok(false);
        }
        if let Some(machine) = machines.iter().find(|m| m.name == row.machine) {
            if machine.created_at > stored_at {
                return Ok(false);
            }
        } else if self
            .store
            .tombstones(&self.account_id)
            .await?
            .iter()
            .any(|t| t.name == row.machine && t.at > stored_at)
        {
            return Ok(false);
        }
        let keys = [
            format!("obj_holder:{}", row.id),
            format!("obj_binding:{}", row.machine),
        ];
        let times = self.store.states(&self.account_id, &keys).await?;
        Ok(times
            .values()
            .all(|time| time.parse::<i64>().is_ok_and(|at| at <= stored_at)))
    }

    pub(super) async fn obj_release_recipient(
        &self,
        address: &Value,
        origin: &Value,
        kept: Option<&Value>,
        stored_at: i64,
        sender_machine: Option<&str>,
    ) -> Result<(ObjectiveRecipient, Option<MailHolder>)> {
        let prior: Option<MailHolder> = origin
            .get("obj_holder")
            .map(|v| serde_json::from_value(v.clone()))
            .transpose()
            .map_err(|_| Error::new("unavailable", "invalid stored holder"))?;
        let mut target = kept.and_then(|v| v["to"].as_str()).map(str::to_owned);
        if prior.is_none()
            && let Some(chat) = kept.and_then(|v| v["chat"].as_str())
        {
            let home = self.obj_home().await?;
            target = sql::one(
                home.engine.sql(),
                "SELECT endpoint_id FROM obj_chats WHERE id = ?",
                &sql_args![chat],
            )
            .await
            .map_err(relay_error)?
            .map(|row| row.opt_str("endpoint_id"))
            .transpose()
            .map_err(relay_error)?
            .flatten();
        }
        // A thread alone leaves the address in the sender's namespace.
        let (rows, machine) = match sender_machine {
            Some(machine) => (self.endpoints().await?, machine),
            None => (self.all_endpoints().await?, ""),
        };
        let row = self.resolve(address, machine, &rows).ok();
        let endpoint = prior
            .as_ref()
            .map(|h| h.endpoint.as_str())
            .or(target.as_deref())
            .or_else(|| row.map(|e| e.id.as_str()))
            .ok_or_else(|| Error::new("not_found", "no objectives recipient"))?;
        let expected = self
            .store
            .objective_recipient(&self.account_id, endpoint)
            .await?;
        let location = rows
            .iter()
            .find(|e| e.id == endpoint)
            .map(|e| (e.machine.clone(), e.handle.clone()));
        if expected.address != location {
            return Err(Error::new("unavailable", "objectives recipient moved"));
        }
        let current =
            MailHolder::from_binding(endpoint, expected.binding.as_ref(), expected.member.clone());
        let unchanged = row.is_some_and(|e| e.id == endpoint && !retired(e))
            && match &prior {
                Some(before) => before.matches(&current),
                None => expected.changed_at.is_some_and(|at| at <= stored_at),
            };
        Ok((expected, unchanged.then_some(current)))
    }

    /// Resolve again after the account lock was released.
    async fn obj_recipient(
        &self,
        address: &Value,
        target: Option<&str>,
        prior: Option<&MailHolder>,
    ) -> Result<Option<MailHolder>> {
        let rows = self.endpoints().await?;
        let row = self.resolve(address, "", &rows).ok();
        let endpoint = prior
            .map(|h| h.endpoint.as_str())
            .or(target)
            .or_else(|| row.map(|e| e.id.as_str()))
            .ok_or_else(|| Error::new("not_found", "no objectives recipient"))?;
        if let Some(row) = row.filter(|e| e.id == endpoint) {
            let machines = self.store.machines(&self.account_id).await?;
            let current =
                MailHolder::read(Some(self.store.as_ref()), &self.account_id, row, &machines)
                    .await?;
            if prior.is_none_or(|before| before.matches(&current)) {
                return Ok(Some(current));
            }
        }
        let (log, event) = carry_drop(endpoint);
        self.store
            .append_event(&self.account_id, log, event)
            .await?;
        Ok(None)
    }

    /// Sends what an ask or a chat turn asked for. A chat turn that is refused takes its turn back and fails; an ask that is refused
    /// answers with the refusal's code, and one the judge holds is sent once it is released.
    async fn obj_send(
        &mut self,
        origin: &mut Connection,
        method: &str,
        result: Value,
        from: &str,
        chat: &Value,
    ) -> Result<Value> {
        let home = self.obj_home().await?;
        let mut out = result.as_object().cloned().unwrap_or_default();
        let spec = out.remove("send").unwrap_or(Value::Null);
        let address = spec["address"].as_str().map(str::to_owned);
        let mut send = json!({"to":address.clone().unwrap_or_default(),"body":spec["text"],"thread":spec["thread"]});
        if method == "obj_ask" {
            send["kind"] = json!("request");
        }
        let machine = self
            .all_endpoints()
            .await?
            .into_iter()
            .find(|e| e.id == from)
            .map(|e| e.machine)
            .unwrap_or_default();
        let chat_turn = method == "obj_chat_send";
        let holder = if address.is_some() {
            self.obj_recipient(&send["to"], spec["to"].as_str(), origin.obj_holder.as_ref())
                .await?
        } else {
            None
        };
        if origin.obj_holder.is_none() {
            origin.obj_holder = holder.clone();
        }
        let conn = Connection {
            machine,
            tty: origin.tty,
            obj_holder: holder,
            obj_tag: Some((
                if chat_turn {
                    Value::Null
                } else {
                    spec["via"].clone()
                },
                spec["obj"].clone(),
            )),
            ..Connection::default()
        };
        let sent = match &address {
            None if chat_turn => Err(Error::new("not_found", "the chat's endpoint is gone")),
            None => Err(Error::new("not_found", "the item's agent is gone")),
            Some(_) if conn.obj_holder.is_none() => {
                self.judge_notice(
                    from,
                    "relay: your message was not delivered because the objectives recipient changed",
                )
                .await;
                Err(recipient_changed())
            }
            Some(_) => self.judged_send(&conn, from, &send, 0).await,
        };
        if chat_turn {
            let chat_id = match chat {
                Value::String(s) => s.clone(),
                other => scp_objectives::engine::js_string(other),
            };
            let seq = out.get("seq").and_then(Value::as_f64).unwrap_or(f64::NAN);
            return match sent {
                Ok(sent) => {
                    let turn = json!({"chat":chat_id,"seq":seq});
                    if let Some(hold) = sent["held"]["hold_id"].as_str() {
                        let kept = json!({"chat":chat_id,"seq":seq,"obj":spec["obj"]});
                        home.host
                            .set_state(&format!("hold:{hold}"), Some(&kept.to_string()))
                            .await
                            .map_err(relay_error)?;
                    } else {
                        self.obj_turn_sent(&home, &turn).await;
                    }
                    out.insert("id".into(), sent["id"].clone());
                    Ok(Value::Object(out))
                }
                Err(error) => {
                    if !self.judge.has_pending() {
                        home.host.drop_turn(&chat_id, seq);
                        if let Err(e) = home.engine.host_chat_unsend(&chat_id, seq).await {
                            tracing::warn!(error = %e, "objectives: a refused chat turn was not taken back");
                        }
                    }
                    Err(error)
                }
            };
        }
        let comment = spec["comment"].as_str().unwrap_or_default().to_owned();
        let to = spec["to"].as_str().map(str::to_owned);
        match sent {
            Ok(sent) if sent["held"].is_object() => {
                home.engine
                    .host_ask_sent(
                        &comment,
                        AskSent::Failed {
                            error: "held".into(),
                        },
                    )
                    .await
                    .map_err(relay_error)?;
                let hold = sent["held"]["hold_id"].as_str().unwrap_or_default();
                let kept = json!({"comment":comment,"to":to,"via":spec["via"],"obj":spec["obj"]});
                home.host
                    .set_state(&format!("hold:{hold}"), Some(&kept.to_string()))
                    .await
                    .map_err(relay_error)?;
                out.insert("message".into(), Value::Null);
                out.insert("pending".into(), json!(false));
                out.insert("held".into(), json!(true));
            }
            Ok(sent) => {
                let message = sent["id"].as_str().unwrap_or_default().to_owned();
                #[cfg(test)]
                self.pause_ask(obj_tests::AskPoint::Registering).await;
                home.engine
                    .host_ask_sent(
                        &comment,
                        AskSent::Sent {
                            message: message.clone(),
                            to,
                        },
                    )
                    .await
                    .map_err(relay_error)?;
                out.insert("message".into(), json!(message));
            }
            Err(error) if self.judge.has_pending() => return Err(error),
            Err(error) => {
                home.engine
                    .host_ask_sent(
                        &comment,
                        AskSent::Failed {
                            error: error.code.clone(),
                        },
                    )
                    .await
                    .map_err(relay_error)?;
                out.insert("message".into(), Value::Null);
                out.insert("pending".into(), json!(false));
                out.insert("error".into(), json!(error.code));
            }
        }
        Ok(Value::Object(out))
    }

    /// A human chat turn went out: the engine shows it once the confirmation, staged first, is carried out.
    async fn obj_turn_sent(&mut self, home: &ObjHome, turn: &Value) {
        if let Err(e) = home.host.stage("chat_sent", turn).await {
            tracing::warn!(error = %e, "objectives: a sent chat turn is confirmed without staging");
            if let Err(e) = home
                .engine
                .host_chat_sent(
                    turn["chat"].as_str().unwrap_or_default(),
                    turn["seq"].as_f64().unwrap_or(f64::NAN),
                )
                .await
            {
                tracing::warn!(error = %e, "objectives: a sent chat turn stays pending");
            }
        }
    }

    /// A held message was refused or expired unreviewed: a chat turn it carried is taken back, and the hold is forgotten. An
    /// ask it carried was recorded as held when it was sent, so it keeps that record.
    pub(super) async fn obj_hold_refused(&mut self, hold: &str) {
        let Ok(Some(kept)) = self.obj_held(hold).await else {
            return;
        };
        let Ok(home) = self.obj_home().await else {
            return;
        };
        let done = async {
            if let Some(chat) = kept["chat"].as_str() {
                home.engine
                    .host_chat_unsend(chat, kept["seq"].as_f64().unwrap_or(f64::NAN))
                    .await?;
            }
            home.host.set_state(&format!("hold:{hold}"), None).await
        }
        .await;
        if let Err(e) = done {
            tracing::warn!(error = %e, "objectives: a refused or expired hold's chat turn was not taken back");
        }
        self.obj_flush().await;
    }

    /// A missing ask or chat record still leaves the hold's own recipient check in force.
    pub(super) async fn obj_held(&self, hold: &str) -> Result<Option<Value>> {
        if !self.obj.initialized()
            && !self
                .obj_stores
                .exists(&self.account_id)
                .await
                .map_err(relay_error)?
        {
            return Ok(None);
        }
        let home = self.obj_home().await?;
        let kept = home
            .host
            .state(&format!("hold:{hold}"))
            .await
            .map_err(relay_error)?;
        kept.map(|raw| serde_json::from_str(&raw))
            .transpose()
            .map_err(|e| relay_error(storage(e)))
    }

    /// A held ask or chat turn was released and sent as `message`.
    pub(super) async fn obj_held_sent(&mut self, hold: &str, kept: &Value, message: &str) {
        let Ok(home) = self.obj_home().await else {
            return;
        };
        if kept["chat"].is_string() {
            self.obj_turn_sent(&home, kept).await;
            if let Err(e) = home.host.set_state(&format!("hold:{hold}"), None).await {
                tracing::warn!(error = %e, "objectives: a released chat turn's hold stays recorded");
            }
            self.obj_flush().await;
            return;
        }
        #[cfg(test)]
        self.pause_ask(obj_tests::AskPoint::Registering).await;
        let done = async {
            home.engine
                .host_ask_sent(
                    kept["comment"].as_str().unwrap_or_default(),
                    AskSent::Sent {
                        message: message.to_owned(),
                        to: kept["to"].as_str().map(str::to_owned),
                    },
                )
                .await?;
            home.host.set_state(&format!("hold:{hold}"), None).await
        }
        .await;
        if let Err(e) = done {
            tracing::warn!(error = %e, "objectives: a released ask was not recorded");
        }
        self.obj_flush().await;
    }

    /// Side chats that ended or went idle, and asks that expired.
    pub(super) async fn obj_sweep(&mut self) {
        if !self.obj.initialized()
            && !self
                .obj_stores
                .exists(&self.account_id)
                .await
                .unwrap_or(false)
        {
            return;
        }
        let Ok(home) = self.obj_home().await else {
            tracing::warn!("objectives store unavailable for its sweep");
            return;
        };
        self.obj_reap().await;
        self.obj_answers(None).await;
        let rows = self.all_endpoints().await.unwrap_or_default();
        self.obj_retry_releases(retired_agents(&rows)).await;
        home.host.refresh(rows);
        if let Err(e) = home.engine.sweep_chats().await {
            tracing::warn!(error = %e, "objectives chat sweep failed");
        }
        self.obj_flush().await;
        if let Err(e) = home
            .engine
            .sql()
            .all(
                "DELETE FROM hub_chat_binding WHERE NOT EXISTS (
                    SELECT 1 FROM obj_chats c WHERE c.id = hub_chat_binding.chat
                    AND (c.ended_at IS NULL OR c.ended_at > ?)
                 )",
                &sql_args![home.engine.host().now() - CHAT_STOP_MS],
            )
            .await
        {
            tracing::warn!(error = %e, "objectives chat binding sweep failed");
        }
    }

    /// Publishes what committed changes made: the live frames and notices first, then the staged messages, wakes and chat
    /// lifecycle work in the order they were staged, each unstaged once it was carried out. Work that fails stays staged for the
    /// next flush.
    pub(super) async fn obj_flush(&mut self) {
        let Some(home) = self.obj.get().cloned() else {
            return;
        };
        #[cfg(test)]
        home.pause.flushes.fetch_add(1, Ordering::SeqCst);
        let pending = &home.host.staged_pending;
        // An interrupted drain must stay visible even if it discovered work in a clean home.
        let before = pending.fetch_max(1, Ordering::AcqRel).max(1);
        let mut failed = false;
        for _ in 0..4 {
            let out = home.host.take();
            let live = !out.is_empty();
            if live && let Err(e) = self.obj_live(&home, out).await {
                failed = true;
                tracing::warn!(code = %e.code, "objectives: live frames were not all published");
            }
            match self.obj_drain(&home).await {
                Ok(false) if !live => {
                    // Never clear a stage or commit that raced the last empty SELECT.
                    let _ =
                        pending.compare_exchange(before, 0, Ordering::AcqRel, Ordering::Acquire);
                    break;
                }
                Ok(_) => {}
                Err(e) => {
                    tracing::warn!(code = %e.code, "objectives: staged work waits for the next flush");
                    failed = true;
                }
            }
            if failed {
                break;
            }
        }
        *obj_host::locked(&home.host.tick_retry) = failed.then(|| {
            let next = tokio::time::Instant::now() + Duration::from_secs(5);
            (pending.load(Ordering::Acquire), next)
        });
    }

    /// Carries out staged work, oldest first, stopping at the first failure; whether there was any.
    async fn obj_drain(&mut self, home: &ObjHome) -> Result<bool> {
        let mut any = false;
        loop {
            let page = home.host.staged(100).await.map_err(relay_error)?;
            if page.is_empty() {
                return Ok(any);
            }
            any = true;
            for staged in page {
                self.obj_carry(home, &staged.kind, &staged.payload).await?;
                home.host.unstage(staged.id).await.map_err(relay_error)?;
            }
        }
    }

    async fn staged_holder(
        &self,
        row: &Endpoint,
        machines: &[Machine],
        payload: &Value,
    ) -> Result<Option<MailHolder>> {
        let current =
            MailHolder::read(Some(self.store.as_ref()), &self.account_id, row, machines).await?;
        let unchanged = if let Some(holders) = payload.get("holders") {
            serde_json::from_value::<MailHolder>(holders[&row.id].clone())
                .is_ok_and(|h| h.can_queue(&current))
        } else {
            // The old outbox has no timestamp column. new_id encodes milliseconds in base 36.
            let Some(at) = string(payload, "id")
                .strip_prefix("msg_")
                .and_then(|id| id.get(..9))
                .and_then(|stamp| i64::from_str_radix(stamp, 36).ok())
            else {
                return Ok(None);
            };
            self.legacy_holder(row, machines, at).await?
        };
        Ok(unchanged.then_some(current))
    }

    async fn obj_drop_staged(
        &self,
        id: &str,
        sender: &Endpoint,
        to: &Endpoint,
        drops: &mut StagedDrops,
    ) -> Result<()> {
        let key = "obj_dropped";
        drops.recipients.insert(to.id.clone());
        let value = json!([id, drops.recipients]).to_string();
        let changes = HubWrite {
            require_states: vec![(key.into(), drops.previous.replace(value.clone()))],
            states: vec![(key.into(), Some(value))],
            events: vec![carry_drop(&to.id)],
            ..HubWrite::default()
        };
        if retired(sender) {
            self.store.hub_write(&self.account_id, changes).await?;
        } else {
            let address = self.address(to);
            let text = format!(
                "relay: your message {id} to {address} was not delivered because the objectives recipient changed"
            );
            self.post_notice(Some(sender), false, &text, changes)
                .await?;
        }
        Ok(())
    }

    /// Carries out one piece of staged work. A message is written under the id it was staged with, so writing it again is a no-op.
    async fn obj_carry(&mut self, home: &ObjHome, kind: &str, payload: &Value) -> Result<()> {
        let rows = self.all_endpoints().await?;
        let machines = self.store.machines(&self.account_id).await?;
        let find = |id: &Value| {
            id.as_str()
                .and_then(|id| rows.iter().find(|e| e.id == id))
                .cloned()
        };
        let now = crate::now_ms();
        let routed = match kind {
            "request" => {
                let request: scp_objectives::engine::ObjRequest =
                    match serde_json::from_value(payload["request"].clone()) {
                        Ok(v) => v,
                        Err(_) => {
                            tracing::warn!("objectives: an unreadable staged request is dropped");
                            return Ok(());
                        }
                    };
                let sender = find(&payload["sender"])
                    .or_else(|| {
                        rows.iter()
                            .find(|e| e.kind == "human" && e.machine.is_empty())
                            .cloned()
                    })
                    .ok_or_else(|| {
                        Error::new("unavailable", "the account has no human endpoint")
                    })?;
                let to = find(&payload["to"]).unwrap_or_else(|| Endpoint {
                    id: payload["to"].as_str().unwrap_or_default().to_owned(),
                    machine: String::new(),
                    handle: String::new(),
                    kind: "gone".into(),
                    token_hash: None,
                    last_seen: None,
                    created_at: now,
                    fields: "{}".into(),
                });
                let id = payload["id"].as_str().unwrap_or_default().to_owned();
                self.obj_write_request(
                    Queued {
                        id,
                        sender,
                        to,
                        request,
                    },
                    &machines,
                    payload,
                    now,
                )
                .await?
            }
            "deliver" => {
                let d: scp_objectives::engine::ObjDelivery =
                    match serde_json::from_value(payload["delivery"].clone()) {
                        Ok(v) => v,
                        Err(_) => {
                            tracing::warn!("objectives: an unreadable staged delivery is dropped");
                            return Ok(());
                        }
                    };
                self.obj_write_delivery(home, &rows, &machines, payload, &d, now)
                    .await?
            }
            "start" => {
                let chat: ObjChatLaunch = match serde_json::from_value(payload.clone()) {
                    Ok(v) => v,
                    Err(_) => {
                        tracing::warn!("objectives: an unreadable staged chat start is dropped");
                        return Ok(());
                    }
                };
                let source = rows.iter().find(|e| e.id == chat.source);
                let machine = source.map_or("", |e| e.machine.as_str());
                let bridge = if self.obj_machine(machine, &machines).await? {
                    self.obj_bridge(machine, &machines)
                } else {
                    None
                };
                let reason = if let (Some((socket, binding, sync)), Some(e)) = (bridge, source) {
                    match home.chat_launch(&chat, machine, binding, sync).await {
                        Ok(true) => {
                            let params = json!({
                                "chat": chat.chat, "chat_endpoint": chat.endpoint,
                                "endpoint": self.address(e), "mode": chat.mode,
                                "seed": chat.seed, "item": chat.item, "at_seq": chat.at_seq,
                                "token": chat.token
                            });
                            let frame = json!({
                                "jsonrpc": "2.0", "method": "obj_chat", "params": params
                            });
                            socket.send(frame.to_string());
                            return Ok(());
                        }
                        Ok(false) => return Ok(()),
                        Err(e) => {
                            tracing::warn!(error = %e, "objectives chat binding failed");
                            "could not dispatch the chat to the agent's machine"
                        }
                    }
                } else if machine.is_empty() {
                    "the agent runs on no bridged machine"
                } else {
                    "the agent's machine is not linked or serves no objectives"
                };
                home.engine
                    .host_chat_failed(&chat.chat, reason, false)
                    .await
                    .map_err(relay_error)?;
                Vec::new()
            }
            "end" => {
                let stop: scp_objectives::engine::ObjChatStop =
                    match serde_json::from_value(payload.clone()) {
                        Ok(v) => v,
                        Err(_) => {
                            tracing::warn!("objectives: an unreadable staged chat stop is dropped");
                            return Ok(());
                        }
                    };
                let machine = stop.machine.as_deref().unwrap_or_default();
                if self.obj_machine(machine, &machines).await?
                    && let Some((socket, binding, _)) = self.obj_bridge(machine, &machines)
                    && home.chat_end_matches(&stop.chat, binding).await
                {
                    let frame = json!({
                        "jsonrpc":"2.0", "method":"obj_chat_end",
                        "params":{"chat":stop.chat, "endpoint":stop.endpoint}
                    });
                    socket.send(frame.to_string());
                }
                Vec::new()
            }
            "answered" => {
                home.engine
                    .host_answered(
                        payload["message"].as_str().unwrap_or_default(),
                        payload["from"].as_str().unwrap_or_default(),
                        payload["body"].as_str().unwrap_or_default(),
                    )
                    .await
                    .map_err(relay_error)?;
                Vec::new()
            }
            "chat_sent" => {
                home.engine
                    .host_chat_sent(
                        payload["chat"].as_str().unwrap_or_default(),
                        payload["seq"].as_f64().unwrap_or(f64::NAN),
                    )
                    .await
                    .map_err(relay_error)?;
                Vec::new()
            }
            #[cfg(test)]
            "fail" => return Err(Error::new("unavailable", "a test's failing work")),
            "purge" => {
                if let Some(thread) = payload["thread"]
                    .as_str()
                    .filter(|t| t.starts_with("chat:"))
                {
                    self.store.delete_thread(&self.account_id, thread).await?;
                }
                Vec::new()
            }
            _ => Vec::new(),
        };
        let mut pushed = Vec::new();
        for d in routed {
            let machine = rows
                .iter()
                .find(|e| e.id == d.endpoint)
                .map(|e| e.machine.clone())
                .unwrap_or_default();
            if self.obj_machine(&machine, &machines).await? {
                pushed.push(d);
            }
        }
        if !pushed.is_empty() {
            self.push(&pushed).await?;
        }
        Ok(())
    }

    /// Writes a loud event's message to each agent that passes the per-recipient checks, under its staged id.
    async fn obj_write_delivery(
        &mut self,
        home: &ObjHome,
        rows: &[Endpoint],
        machines: &[Machine],
        payload: &Value,
        d: &scp_objectives::engine::ObjDelivery,
        now: i64,
    ) -> Result<Vec<Delivery>> {
        let id = string(payload, "id").to_owned();
        let Some(sender) = rows
            .iter()
            .find(|e| e.id == d.actor)
            .or_else(|| {
                rows.iter()
                    .find(|e| e.kind == "human" && e.machine.is_empty())
            })
            .cloned()
        else {
            return Ok(Vec::new());
        };
        let mut drops = StagedDrops::default();
        if let Some(sent) = self.obj_written(&id, &mut drops).await? {
            return Ok(sent);
        }
        let short = d.text.split(' ').next().unwrap_or_default().to_owned();
        let mut texts: Vec<(String, Vec<Endpoint>)> = Vec::new();
        let mut holders = HashMap::new();
        for to in &d.to {
            let Some(row) = rows.iter().find(|e| &e.id == to) else {
                continue;
            };
            if row.kind != "agent"
                || retired(row)
                || row.id == sender.id
                || drops.recipients.contains(to)
            {
                continue;
            }
            let Some(holder) = self.staged_holder(row, machines, payload).await? else {
                self.obj_drop_staged(&id, &sender, row, &mut drops).await?;
                continue;
            };
            if guards::obj_refusal(
                self.store.as_ref(),
                &self.account_id,
                &self.handle,
                &self.limits,
                &sender,
                row,
                rows,
                now,
                false,
                &[],
            )
            .await?
            .is_some()
            {
                continue;
            }
            let Some(summary) = self.obj_loud_summary(home, row, d).await? else {
                continue;
            };
            holders.insert(row.id.clone(), holder);
            let text = format!("{short} {summary}");
            match texts.iter_mut().find(|(t, _)| *t == text) {
                Some((_, to)) => to.push(row.clone()),
                None => texts.push((text, vec![row.clone()])),
            }
        }
        let expires = now + LIMITS.ttl_default_s as i64 * 1000;
        let obj = serde_json::to_value(&d.obj).unwrap_or(Value::Null);
        let thread = format!("obj:{}", d.obj.item);
        let mut routed = Vec::new();
        for (n, (text, accepted)) in texts.into_iter().enumerate() {
            let id = if n == 0 {
                id.clone()
            } else {
                format!("{id}_{n}")
            };
            if n > 0
                && let Some(sent) = self.obj_written(&id, &mut drops).await?
            {
                routed.extend(sent);
                continue;
            }
            let envelope = self.obj_envelope(
                &id,
                &thread,
                "status",
                &sender,
                &d.via,
                &text,
                Some(&d.via),
                Some(&obj),
                now,
                expires,
            );
            let mut changes = HubWrite::default();
            for row in &accepted {
                holders[&row.id].guard(row, &mut changes);
            }
            routed.extend(
                self.store
                    .route_message(
                        &self.account_id,
                        StoredMessage {
                            id,
                            thread: thread.clone(),
                            reply_to: None,
                            kind: "status".into(),
                            from_ep: sender.id.clone(),
                            to_addr: d.via.clone(),
                            created_at: now,
                            expires_at: expires,
                            envelope: envelope.to_string(),
                        },
                        accepted
                            .iter()
                            .map(|e| NewDelivery {
                                endpoint: e.id.clone(),
                                expires_at: expires,
                                state: "{}".into(),
                            })
                            .collect(),
                        None,
                        changes,
                    )
                    .await?,
            );
        }
        Ok(routed)
    }

    /// The event of a loud message as `agent` may read it now: `None` when it may no longer read the event, so a revoked reader
    /// never hears of it. A store failure is an error, which keeps the work staged.
    async fn obj_loud_summary(
        &self,
        home: &ObjHome,
        agent: &Endpoint,
        d: &scp_objectives::engine::ObjDelivery,
    ) -> Result<Option<String>> {
        let caller = ObjCaller {
            principal: agent.id.clone(),
            kind: ObjCallerKind::Agent,
            steward: false,
            read_only: true,
        };
        let params = json!({"space":d.obj.space,"item":d.obj.item,"after":(d.obj.seq - 1).to_string(),"limit":1});
        match Box::pin(home.engine.call(&caller, "obj_events", params)).await {
            Ok(page) => Ok(page["events"]
                .as_array()
                .and_then(|events| events.first())
                .filter(|e| {
                    e["seq"].as_i64() == Some(d.obj.seq)
                        || e["seq"].as_u64() == Some(d.obj.seq as u64)
                })
                .and_then(|e| e["summary"].as_str().map(str::to_owned))),
            Err(e) if scp_objectives::engine::sql::is_storage(&e) => Err(relay_error(e)),
            Err(_) => Ok(None),
        }
    }

    /// The deliveries still open of a message written before under this id, to route again; `None` when it was never written.
    async fn obj_written(
        &self,
        id: &str,
        drops: &mut StagedDrops,
    ) -> Result<Option<Vec<Delivery>>> {
        if self.store.message(&self.account_id, id).await?.is_none() {
            drops.previous = self.store.state(&self.account_id, "obj_dropped").await?;
            if let Some(last) = &drops.previous {
                if last == &json!(id).to_string() {
                    return Ok(Some(Vec::new()));
                }
                if let Ok((message, recipients)) =
                    serde_json::from_str::<(String, HashSet<String>)>(last)
                    && message == id
                {
                    drops.recipients = recipients;
                }
            }
            return Ok(None);
        }
        Ok(Some(
            self.store
                .message_deliveries(&self.account_id, id)
                .await?
                .into_iter()
                .filter(|d| d.acked_at.is_none())
                .collect(),
        ))
    }

    /// Live frames of committed changes: events rendered for each member who may see them, chat turns to their readers, the
    /// notices of paused trees, and lifecycle work a store failure kept in memory.
    async fn obj_live(&mut self, home: &ObjHome, out: Outbox) -> Result<()> {
        // Keep the unpublished remainder on failure or cancellation.
        struct Live<'a>(&'a RelayHost, Outbox);
        impl Drop for Live<'_> {
            fn drop(&mut self) {
                if !self.1.is_empty() {
                    self.0.requeue(std::mem::take(&mut self.1));
                }
            }
        }
        let mut rest = Live(&home.host, out);
        self.obj_live_each(home, &mut rest.1).await
    }

    /// Publishes live work from the front of `rest`, removing each piece only once it went out; on a failure the rest stays.
    async fn obj_live_each(&mut self, home: &ObjHome, rest: &mut Outbox) -> Result<()> {
        while let Some((root, text)) = rest.notices.first().cloned() {
            self.post_notice(root.as_ref(), true, &text, HubWrite::default())
                .await?;
            rest.notices.remove(0);
        }
        while let Some((kind, payload)) = rest.unstaged.first().cloned() {
            self.obj_carry(home, &kind, &payload).await?;
            rest.unstaged.remove(0);
        }
        if self.dashboard.receiver_count() == 0 {
            rest.events.clear();
            rest.messages.clear();
            return Ok(());
        }
        let now = crate::now_ms();
        let mut members: Option<Vec<(String, Option<String>)>> = None;
        while let Some(e) = rest.events.first().cloned() {
            let key = LiveKey::Event(e.space.clone(), e.seq);
            if self.obj_published.contains(&key) {
                rest.events.remove(0);
                continue;
            }
            let members = self.obj_dash_members(&mut members).await?;
            let mut rendered: Vec<(Value, Vec<String>)> = Vec::new();
            for (member, role) in members {
                let caller = dash_caller(member, role.as_deref());
                let Some(event) = event_for(&home.engine, &caller, &e.space, &e.event)
                    .await
                    .map_err(relay_error)?
                else {
                    continue;
                };
                match rendered.iter_mut().find(|(v, _)| *v == event) {
                    Some((_, seen)) => seen.push(member.clone()),
                    None => rendered.push((event, vec![member.clone()])),
                }
            }
            let mut published = false;
            for (event, seen) in rendered {
                let mut frame = json!({"type":"obj","at":iso(now),"space":e.event.space,"seq":e.seq,"event":event});
                frame[OBJ_AUDIENCE] = json!(seen);
                published |= self.dashboard.send(frame).is_ok();
            }
            if published {
                self.obj_published.record(key);
            }
            rest.events.remove(0);
        }
        while let Some(m) = rest.messages.first().cloned() {
            let key = m
                .message
                .get("seq")
                .and_then(Value::as_i64)
                .map(|seq| LiveKey::Chat(m.chat.clone(), seq));
            if key.as_ref().is_some_and(|k| self.obj_published.contains(k)) {
                rest.messages.remove(0);
                continue;
            }
            let members = self.obj_dash_members(&mut members).await?;
            let mut seen = Vec::new();
            for (member, role) in members {
                if home
                    .engine
                    .chat_reader(&dash_caller(member, role.as_deref()), &m.chat)
                    .await
                    .map_err(relay_error)?
                {
                    seen.push(member.clone());
                }
            }
            let mut frame = json!({"type":"obj_chat","chat":m.chat,"message":m.message});
            frame[OBJ_AUDIENCE] = json!(seen);
            if self.dashboard.send(frame).is_ok()
                && let Some(key) = key
            {
                self.obj_published.record(key);
            }
            rest.messages.remove(0);
        }
        Ok(())
    }

    async fn obj_dash_members<'a>(
        &self,
        cache: &'a mut Option<Vec<(String, Option<String>)>>,
    ) -> Result<&'a Vec<(String, Option<String>)>> {
        if cache.is_none() {
            *cache = Some(
                self.store
                    .members(&self.account_id)
                    .await?
                    .into_iter()
                    .map(|m| (format!("mb_{}", m.id), Some(role_name(m.role).to_owned())))
                    .collect(),
            );
        }
        Ok(cache.as_ref().expect("filled above"))
    }

    /// The current socket, binding and chat agreement of a machine's bridge.
    fn obj_bridge(
        &self,
        machine: &str,
        machines: &[Machine],
    ) -> Option<(&SocketHandle, &str, bool)> {
        let c = self
            .connections
            .values()
            .find(|c| c.role == "bridge" && c.machine == machine)?;
        Some((c.socket.as_ref()?, c.bridge_binding(machines)?, c.chat_sync))
    }

    /// Writes an ask, a wake or a chat turn objectives checked when it asked for it.
    async fn obj_write_request(
        &mut self,
        q: Queued,
        machines: &[Machine],
        payload: &Value,
        now: i64,
    ) -> Result<Vec<Delivery>> {
        let Queued {
            id,
            sender,
            to,
            request,
        } = q;
        let mut drops = StagedDrops::default();
        if let Some(sent) = self.obj_written(&id, &mut drops).await? {
            return Ok(sent);
        }
        if drops.recipients.contains(&to.id) {
            return Ok(Vec::new());
        }
        let gone = to.kind == "gone" || (request.obj.is_some() && retired(&to));
        let mut changes = HubWrite::default();
        if !gone && request.obj.is_some() {
            let Some(holder) = self.staged_holder(&to, machines, payload).await? else {
                self.obj_drop_staged(&id, &sender, &to, &mut drops).await?;
                return Ok(Vec::new());
            };
            holder.guard(&to, &mut changes);
        }
        let expires = now + LIMITS.ttl_default_s as i64 * 1000;
        let to_addr = request.via.clone().unwrap_or_else(|| self.address(&to));
        let obj = request
            .obj
            .as_ref()
            .and_then(|o| serde_json::to_value(o).ok());
        let envelope = self.obj_envelope(
            &id,
            &request.thread,
            &request.kind,
            &sender,
            &to_addr,
            &request.text,
            request.via.as_deref(),
            obj.as_ref(),
            now,
            expires,
        );
        Ok(self
            .store
            .route_message(
                &self.account_id,
                StoredMessage {
                    id,
                    thread: request.thread.clone(),
                    reply_to: None,
                    kind: request.kind.clone(),
                    from_ep: sender.id.clone(),
                    to_addr,
                    created_at: now,
                    expires_at: expires,
                    envelope: envelope.to_string(),
                },
                if gone {
                    Vec::new()
                } else {
                    vec![NewDelivery {
                        endpoint: to.id.clone(),
                        expires_at: expires,
                        state: "{}".into(),
                    }]
                },
                None,
                HubWrite {
                    pairs: if gone {
                        Vec::new()
                    } else {
                        vec![(
                            PairEvent {
                                from_ep: sender.id.clone(),
                                to_ep: to.id.clone(),
                                at: now,
                            },
                            false,
                        )]
                    },
                    ..changes
                },
            )
            .await?)
    }

    #[allow(clippy::too_many_arguments)]
    fn obj_envelope(
        &self,
        id: &str,
        thread: &str,
        kind: &str,
        sender: &Endpoint,
        to: &str,
        text: &str,
        via: Option<&str>,
        obj: Option<&Value>,
        now: i64,
        expires: i64,
    ) -> Value {
        let f = fields(sender);
        let mut claims = json!({"harness":f["harness"],"model":f["model"]});
        if sender.kind == "human" {
            claims["tty"] = json!(false);
        }
        let mut envelope = json!({"id":id,"thread":thread,"reply_to":null,"kind":kind,"from":{"address":self.address(sender),"endpoint":sender.id,"user":self.account_name(),"auth":"account","claims":claims,"machine":sender.machine},"to":to,"body":{"text":text,"mime":"text/plain"},"data_class":"public","attachments":[],"hop":0,"created_at":iso(now),"expires_at":iso(expires)});
        if sender.machine.is_empty()
            && let Some(from) = envelope["from"].as_object_mut()
        {
            from.remove("machine");
        }
        if let Some(via) = via {
            envelope["via"] = json!(via);
        }
        if let Some(obj) = obj.filter(|o| !o.is_null()) {
            envelope["obj"] = obj.clone();
        }
        envelope
    }

    /// `POST /v1/obj/rpc` for one request of a signed-in member.
    pub(super) async fn obj_member_request(
        &mut self,
        request: &str,
        member: &ObjMember,
        method: &str,
        params: &Value,
    ) -> Result<xacct::Dispatch> {
        if !method.starts_with("obj_") || NOT_OVER_HTTP.contains(&method) {
            return Err(Error::new("method_not_found", "an objectives method"));
        }
        let params = match params {
            Value::Null => json!({}),
            v if v.is_object() => v.clone(),
            _ => return Err(invalid("params must be an object")),
        };
        let caller = self
            .obj_member_caller(
                Some(member.id.as_str()).filter(|a| !a.is_empty()),
                Some(member.role),
                member.scoped,
                Some(&member.name),
            )
            .await?;
        let rows = self.all_endpoints().await?;
        let from = Self::obj_human(&rows)?;
        let view = self.obj_read_view(method, rows).await?;
        let origin = Connection {
            tty: true,
            ..Connection::default()
        };
        let max_s = self.limits.duration("httpWaitS", 25);
        let request = Request {
            key: request,
            connection: None,
        };
        self.obj_call(request, origin, caller, method, &params, &from, max_s, view)
            .await
    }

    /// `GET /v1/obj/bootstrap`: what the app paints first, for a member.
    pub(super) async fn obj_bootstrap(&mut self, member: &ObjMember) -> Result<Value> {
        let caller = self
            .obj_member_caller(
                Some(member.id.as_str()).filter(|a| !a.is_empty()),
                Some(member.role),
                member.scoped,
                Some(&member.name),
            )
            .await?;
        let spaces = self.obj_engine(&caller, "obj_spaces", json!({})).await?;
        let home = self.obj_home().await?;
        let mut views = Vec::new();
        let mut cursor = Value::Null;
        loop {
            let mut params =
                json!({"type":"view","space":null,"limit":home.engine.limits.obj_page_max});
            if !cursor.is_null() {
                params["cursor"] = cursor;
            }
            let page = self.obj_engine(&caller, "obj_records", params).await?;
            views.extend(page["records"].as_array().into_iter().flatten().cloned());
            cursor = page["cursor"].clone();
            if cursor.is_null() {
                break;
            }
        }
        let inbox = self
            .obj_engine(&caller, "obj_inbox", json!({"limit":1}))
            .await?;
        let me =
            scp_objectives::engine::ObjHost::principal(home.host.as_ref(), &caller.principal).await;
        let mut capabilities = vec![json!("objectives")];
        capabilities.extend(scp_objectives::OBJ_PARTS.iter().map(|p| json!(p)));
        Ok(json!({
            "me": me,
            "member": {"id": caller.principal, "name": member.name, "role": role_name(member.role)},
            "spaces": spaces["spaces"],
            "views": views,
            "unread": inbox["unread"],
            "limits": home.engine.limits,
            "capabilities": capabilities,
            "principals": spaces["principals"],
        }))
    }
}

/// An event as a reader may see it, read in one engine read: `None` when it may not see the space at all, an error when the
/// store failed.
async fn event_for(
    engine: &Objectives,
    caller: &ObjCaller,
    space: &str,
    event: &scp_objectives::types::ObjEvent,
) -> std::result::Result<Option<Value>, RelayError> {
    let out = engine
        .exclusive(
            false,
            Box::pin(async {
                if !engine.sees(caller, space).await? {
                    return Ok(Value::Null);
                }
                let event = engine.event_for(caller, event).await?;
                serde_json::to_value(event).map_err(scp_objectives::engine::sql::storage)
            }),
        )
        .await?;
    Ok(Some(out).filter(|v| !v.is_null()))
}

/// The hub state holding the replies handed to objectives as answers and not yet recorded.
const OBJ_ANSWERS: &str = "obj_answer:";

/// The internal key of a dashboard frame that names the members who may see it; the stream strips it.
pub(crate) const OBJ_AUDIENCE: &str = "_obj_audience";

fn obj_machine_key(machine: &str) -> String {
    format!("obj_machine:{machine}")
}

impl Hub {
    /// Whether this relay serves objectives.
    pub fn objectives_served(&self) -> bool {
        self.objectives.served()
    }

    /// `POST /v1/obj/rpc`: one JSON-RPC request naming an `obj_*` method, or a batch of at most 20, answered in kind.
    pub async fn obj_rpc(
        &self,
        account: &scp_relay_store::Account,
        member: &ObjMember,
        body: Value,
    ) -> Value {
        self.obj_rpc_while(account, member, body, || async { SignedIn::Holds })
            .await
    }

    /// [`Hub::obj_rpc`] whose batch entries after the first run only once `signed_in` confirms the request's credential
    /// still holds: one it ended is `unauthorized`, and one it cannot decide `unavailable`, for that entry and every later one.
    pub async fn obj_rpc_while<F, Fut>(
        &self,
        account: &scp_relay_store::Account,
        member: &ObjMember,
        body: Value,
        signed_in: F,
    ) -> Value
    where
        F: Fn() -> Fut,
        Fut: std::future::Future<Output = SignedIn>,
    {
        let hub = self.account_by_id(&account.id, &account.handle).await;
        let ran = std::sync::atomic::AtomicBool::new(false);
        let halted = std::sync::Mutex::new(None::<Value>);
        let (ran, signed_in, halted) = (&ran, &signed_in, &halted);
        let one = |request: Value| {
            let hub = hub.clone();
            async move {
                let id = request
                    .get("id")
                    .filter(|id| id.is_string() || id.is_number())
                    .cloned()
                    .unwrap_or(Value::Null);
                if request["jsonrpc"] != "2.0"
                    || request
                        .get("id")
                        .is_some_and(|raw| !raw.is_null() && id.is_null())
                {
                    let mut error = invalid("invalid request").wire();
                    error["code"] = json!(-32600);
                    return json!({"jsonrpc":"2.0","id":id,"error":error});
                }
                let method = request
                    .get("method")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned();
                let params = request.get("params").cloned().unwrap_or(Value::Null);
                if ran.swap(true, std::sync::atomic::Ordering::SeqCst) {
                    let stopped = halted.lock().unwrap().clone();
                    let error = match stopped {
                        Some(error) => Some(error),
                        None => match signed_in().await {
                            SignedIn::Holds => None,
                            SignedIn::Ended => Some(
                                Error::new("unauthorized", "the credential or session ended")
                                    .wire(),
                            ),
                            SignedIn::Undecided => Some(
                                Error::new("unavailable", "the credential could not be checked")
                                    .wire(),
                            ),
                        },
                    };
                    if let Some(error) = error {
                        *halted.lock().unwrap() = Some(error.clone());
                        return json!({"jsonrpc":"2.0","id":id,"error":error});
                    }
                }
                match self.obj_execute(&hub, member, &method, &params).await {
                    Ok(result) => json!({"jsonrpc":"2.0","id":id,"result":result}),
                    Err(e) => json!({"jsonrpc":"2.0","id":id,"error":e.wire()}),
                }
            }
        };
        match body {
            Value::Array(batch) => {
                if batch.len() > 20 {
                    return json!({"jsonrpc":"2.0","id":null,"error":Error::new("too_large", "a batch has at most 20 requests").wire()});
                }
                let mut out = Vec::new();
                for request in batch {
                    out.push(one(request).await);
                }
                Value::Array(out)
            }
            request => one(request).await,
        }
    }

    /// One member request with the judge's rounds, as a send runs them.
    async fn obj_execute(
        &self,
        account: &Arc<Mutex<AccountHub>>,
        member: &ObjMember,
        method: &str,
        params: &Value,
    ) -> Result<Value> {
        self.execute_as(
            account,
            xacct::Requester::Member(member.clone()),
            method,
            params,
        )
        .await
    }

    /// `GET /v1/obj/bootstrap` for a member.
    pub async fn obj_bootstrap(
        &self,
        account: &scp_relay_store::Account,
        member: &ObjMember,
    ) -> std::result::Result<Value, Value> {
        let hub = self.account_by_id(&account.id, &account.handle).await;
        let mut hub = hub.lock().await;
        let result = async {
            hub.initialize().await?;
            hub.obj_bootstrap(member).await
        }
        .await;
        result.map_err(|e| e.wire())
    }

    /// A member's unread objectives notifications, for the dashboard's `obj_inbox` frame.
    pub async fn obj_unread(
        &self,
        account: &scp_relay_store::Account,
        member: &str,
    ) -> Option<i64> {
        let hub = self.account_by_id(&account.id, &account.handle).await;
        let engine = {
            let hub = hub.lock().await;
            hub.obj_home().await.ok()?.engine.clone()
        };
        let out = engine
            .exclusive(
                false,
                Box::pin(async { engine.unread(member).await.map(Value::from) }),
            )
            .await
            .ok()?;
        out.as_i64()
    }
}
