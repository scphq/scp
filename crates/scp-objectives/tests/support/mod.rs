use async_trait::async_trait;
use scp_core::protocol::{ErrorCode, RelayError};
use scp_objectives::{
    engine::*,
    store::{PostgresObjStore, SqliteObjStore},
    types::{ObjCaller, ObjCallerKind, ObjPrincipalKind, ObjPrincipalView},
};
use serde_json::Value;
use sqlx::{
    Executor,
    postgres::{PgConnectOptions, PgPoolOptions},
};
use std::{
    collections::{BTreeMap, BTreeSet},
    str::FromStr,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
};

pub const START: i64 = 1_796_817_600_000;

#[derive(Clone, Default)]
#[allow(dead_code)]
pub struct State {
    pub facts: bool,
    pub serve: bool,
    pub guards: bool,
    pub test_only_unguarded_postgres_reviews: bool,
    pub barrier: Arc<tokio::sync::RwLock<()>>,
    pub journal: Option<Arc<dyn ObjSql>>,
    pub controllers: BTreeMap<String, Option<String>>,
    pub retained: BTreeMap<String, String>,
    pub remote_parents: BTreeMap<String, String>,
    pub placements: BTreeMap<String, ReviewPlacement>,
    pub retired: BTreeSet<String>,
    pub revision: u64,
    pub unknown_descendants: bool,
    pub lookup_fails: bool,
    pub revision_fails: bool,
    pub change_during_pin: bool,
    pub fail_after_enlist: bool,
    pub refuse_dispatch: bool,
    pub now: i64,
    pub principals: BTreeMap<String, ObjPrincipalView>,
    pub parents: BTreeMap<String, String>,
    pub admins: BTreeSet<String>,
    pub endpoints: BTreeMap<String, ObjEndpointState>,
    pub requests: Vec<ObjRequest>,
    pub chats_started: Vec<ObjChatLaunch>,
    pub chats_ended: Vec<String>,
    pub chat_messages: Vec<ObjChatMessageOut>,
    pub purged: Vec<String>,
    pub delivered: Vec<ObjDelivery>,
    pub emitted: Vec<ObjEmitted>,
    /// an engine each emitted event calls back into, as a host checking a reader does
    pub reenter: Option<std::sync::Weak<Objectives>>,
    /// the host cannot enlist a delivery
    pub deliver_fails: bool,
    /// the next emit never returns, as a host whose caller went away mid-callback
    pub stall_emit: bool,
    /// emits are refused, as a host whose live channel is down
    pub emit_fails: bool,
    /// emits of events whose summary holds this text are refused for good
    pub emit_poison: Option<String>,
    /// the next principal resolution takes this long, in milliseconds
    pub resolve_stall_ms: u64,
    /// advance the clock during the next principal lookup
    pub resolve_advance_ms: i64,
}

pub struct Host(pub Arc<Mutex<State>>);

impl Host {
    fn s(&self) -> std::sync::MutexGuard<'_, State> {
        self.0.lock().unwrap()
    }

    async fn enlist(&self, kind: &str, data: &(impl serde::Serialize + Sync)) -> Res<String> {
        let sql = self.s().journal.clone().ok_or_else(fault)?;
        if sql.in_write_transaction() != Some(true) {
            return Err(fault());
        }
        let id = new_id("msg", self.now());
        let payload = serde_json::to_string(data).unwrap();
        sql.all(
            "INSERT INTO test_review_journal (id, kind, payload) VALUES (?, ?, ?)",
            &[(&id).into(), kind.into(), payload.into()],
        )
        .await?;
        if self.s().fail_after_enlist {
            return Err(fault());
        }
        Ok(id)
    }
}

#[async_trait]
impl ObjHost for Host {
    fn review_host(&self) -> Option<&dyn ReviewHost> {
        self.s().facts.then_some(self as &dyn ReviewHost)
    }
    fn serve_reviews(&self) -> bool {
        self.s().serve
    }
    fn sqlite_review_guards(&self) -> bool {
        self.s().guards
    }
    fn test_only_unguarded_postgres_reviews(&self) -> bool {
        self.s().test_only_unguarded_postgres_reviews
    }
    fn home(&self) -> String {
        "local".into()
    }
    fn is_home(&self, segment: &str) -> bool {
        segment == "local" || segment == "me"
    }
    fn now(&self) -> i64 {
        self.s().now
    }
    fn hash(&self, value: &str) -> String {
        value.to_owned()
    }
    async fn principal(&self, id: &str) -> Option<ObjPrincipalView> {
        self.s().principals.get(id).cloned()
    }
    async fn resolve(&self, input: &str) -> Option<String> {
        let stall = {
            let mut s = self.s();
            let elapsed = std::mem::take(&mut s.resolve_advance_ms);
            s.now += elapsed;
            std::mem::take(&mut s.resolve_stall_ms)
        };
        if stall > 0 {
            tokio::time::sleep(std::time::Duration::from_millis(stall)).await;
        }
        let handle = input.strip_prefix("local/").unwrap_or(input);
        self.s()
            .principals
            .values()
            .find(|p| p.name == handle)
            .map(|p| p.id.clone())
    }
    async fn ancestors(&self, endpoint: &str) -> Vec<String> {
        self.s().path(endpoint).ancestors
    }
    async fn authority(&self, a: &str, b: &str) -> bool {
        let s = self.s();
        s.path(b).ancestors.iter().any(|id| id == a) || s.admins.contains(&format!("{a}>{b}"))
    }
    async fn steward(&self, principal: &str) -> bool {
        principal == "ep_human"
    }
    async fn my_agents(&self, _caller: &ObjCaller) -> MyAgents {
        MyAgents::All
    }
    fn secret(&self, text: &str) -> Option<String> {
        text.contains("scp_t_secret").then(|| "scp_t_secret".into())
    }
    async fn deliver(&self, delivery: ObjDelivery) -> Result<(), RelayError> {
        if self.s().deliver_fails {
            return Err(RelayError::new(
                ErrorCode::Unavailable,
                "the host store failed",
            ));
        }
        if self.s().journal.is_some() {
            self.enlist("delivery", &delivery).await?;
        } else {
            self.s().delivered.push(delivery);
        }
        Ok(())
    }
    async fn endpoint(&self, id: &str) -> Option<ObjEndpointState> {
        self.s().endpoints.get(id).cloned()
    }
    async fn request(&self, request: ObjRequest) -> Result<String, RelayError> {
        if request.to == "ep_down" {
            return Err(RelayError::new(
                ErrorCode::Unavailable,
                "the host store failed",
            ));
        }
        if !self.s().endpoints.contains_key(&request.to) {
            return Err(RelayError::new(
                ErrorCode::NotFound,
                format!("no endpoint {}", request.to),
            ));
        }
        if self.s().journal.is_some() {
            return self.enlist("request", &request).await;
        }
        let mut s = self.s();
        s.requests.push(request);
        Ok(format!("msg_{}", s.requests.len()))
    }
    fn redact(&self, text: &str) -> String {
        text.to_owned()
    }
    async fn start_chat(&self, chat: ObjChatLaunch) -> Result<(), RelayError> {
        self.s().chats_started.push(chat);
        Ok(())
    }
    async fn chat_message(&self, message: ObjChatMessageOut) -> Result<(), RelayError> {
        self.s().chat_messages.push(message);
        Ok(())
    }
    async fn purge_thread(&self, thread: &str) -> Result<(), RelayError> {
        self.s().purged.push(thread.to_owned());
        Ok(())
    }
    async fn end_chat(&self, chat: ObjChatStop) -> Result<(), RelayError> {
        self.s().chats_ended.push(chat.chat);
        Ok(())
    }
    async fn emit(&self, event: ObjEmitted) -> Result<(), RelayError> {
        if std::mem::take(&mut self.s().stall_emit) {
            std::future::pending::<()>().await;
        }
        if self
            .s()
            .emit_poison
            .as_ref()
            .is_some_and(|p| event.event.summary.contains(p.as_str()))
        {
            return Err(RelayError::new(ErrorCode::Unavailable, "refused for good"));
        }
        if self.s().emit_fails {
            return Err(RelayError::new(
                ErrorCode::Unavailable,
                "the live channel is down",
            ));
        }
        let reenter = {
            let mut s = self.s();
            s.emitted.push(event);
            s.reenter.as_ref().and_then(std::sync::Weak::upgrade)
        };
        if let Some(obj) = reenter {
            let _ = obj.chat_reader(&human(), "chat_none").await;
        }
        Ok(())
    }
}

pub struct World {
    pub obj: Objectives,
    pub state: Arc<Mutex<State>>,
}

pub fn human() -> ObjCaller {
    ObjCaller {
        principal: "ep_human".into(),
        kind: ObjCallerKind::Human,
        steward: true,
        read_only: false,
    }
}

fn principal(id: &str, kind: ObjPrincipalKind, address: &str, name: &str) -> ObjPrincipalView {
    ObjPrincipalView {
        id: id.into(),
        kind,
        address: Some(address.into()),
        name: name.into(),
        presence: None,
        harness: None,
        status: None,
    }
}

static WORLDS: AtomicUsize = AtomicUsize::new(0);

/// The store of a new world: a fresh schema of the PostgreSQL database `SCP_TEST_PG_URL` (or CI's `SCP_RELAY_TEST_PG`)
/// names, else an in-memory SQLite.
pub async fn store() -> Arc<dyn ObjSql> {
    match pg_pool().await {
        Some(pool) => Arc::new(PostgresObjStore::from_pool(pool)),
        None => Arc::new(SqliteObjStore::open(":memory:").await.unwrap()),
    }
}

/// A pool on a fresh schema of the PostgreSQL database `SCP_TEST_PG_URL` (or CI's `SCP_RELAY_TEST_PG`) names, if any.
pub async fn pg_pool() -> Option<sqlx::PgPool> {
    pg_pool_sized(4).await
}

pub fn pg_url() -> Option<String> {
    let names = ["SCP_TEST_PG_URL", "SCP_RELAY_TEST_PG"];
    let url = || names.iter().find_map(|name| std::env::var(name).ok());
    match std::env::var("SCP_TEST_DIALECT").as_deref() {
        Ok("postgres") => Some(url().expect(
            "SCP_TEST_DIALECT=postgres but neither SCP_TEST_PG_URL nor SCP_RELAY_TEST_PG is set",
        )),
        Ok("sqlite") => {
            assert!(
                names.iter().all(|name| std::env::var_os(name).is_none()),
                "SCP_TEST_DIALECT=sqlite but SCP_TEST_PG_URL/SCP_RELAY_TEST_PG is set"
            );
            None
        }
        Err(std::env::VarError::NotPresent) => url(),
        _ => panic!("SCP_TEST_DIALECT must be postgres or sqlite"),
    }
}

/// [`pg_pool`] with at most `size` connections.
pub async fn pg_pool_sized(size: u32) -> Option<sqlx::PgPool> {
    let Some(url) = pg_url() else {
        eprintln!("skip PostgreSQL: neither SCP_TEST_PG_URL nor SCP_RELAY_TEST_PG is set");
        return None;
    };
    let schema = format!(
        "objw_{}_{}",
        std::process::id(),
        WORLDS.fetch_add(1, Ordering::Relaxed)
    );
    let admin = PgPoolOptions::new()
        .max_connections(1)
        .connect(&url)
        .await
        .expect("SCP_TEST_PG_URL or SCP_RELAY_TEST_PG is set but PostgreSQL is unreachable");
    admin
        .execute(format!("DROP SCHEMA IF EXISTS {schema} CASCADE; CREATE SCHEMA {schema}").as_str())
        .await
        .unwrap();
    admin.close().await;
    let options = PgConnectOptions::from_str(&url)
        .unwrap()
        .options([("search_path", schema.as_str())]);
    Some(
        PgPoolOptions::new()
            .max_connections(size)
            .connect_with(options)
            .await
            .unwrap(),
    )
}

#[allow(dead_code)]
impl World {
    pub async fn new() -> Self {
        Self::with_store(store().await).await
    }

    pub async fn with_store(sql: Arc<dyn ObjSql>) -> Self {
        Self::configured(sql, false, false).await
    }

    pub async fn with_reviews(sql: Arc<dyn ObjSql>, concurrent: bool) -> Self {
        Self::configured(sql, true, concurrent).await
    }

    async fn configured(sql: Arc<dyn ObjSql>, reviews: bool, concurrent: bool) -> Self {
        if reviews {
            sql.all(
                "CREATE TABLE IF NOT EXISTS test_review_journal (id TEXT PRIMARY KEY, kind TEXT NOT NULL, payload TEXT NOT NULL)",
                &[],
            ).await.unwrap();
        }
        let state = Arc::new(Mutex::new(State {
            now: START,
            facts: reviews,
            serve: reviews,
            guards: reviews && sql.dialect() == Dialect::Sqlite,
            test_only_unguarded_postgres_reviews: reviews && sql.dialect() == Dialect::Postgres,
            journal: reviews.then(|| sql.clone()),
            ..Default::default()
        }));
        {
            let mut s = state.lock().unwrap();
            s.principals.insert(
                "ep_human".into(),
                principal("ep_human", ObjPrincipalKind::Human, "local/", "human"),
            );
            s.principals.insert(
                "ep_bob".into(),
                principal("ep_bob", ObjPrincipalKind::Human, "local/bob", "bob"),
            );
        }
        let mut obj = Objectives::new(sql, Arc::new(Host(state.clone())), None);
        if concurrent {
            obj = obj.with_concurrent_reads();
        }
        obj.migrate().await.unwrap();
        Self { obj, state }
    }

    /// A world with the space `local/scp` (key SCP) made by the human.
    pub async fn seeded() -> (Self, Value) {
        let w = Self::new().await;
        let space = w
            .ok(
                &human(),
                "obj_space_create",
                serde_json::json!({"slug": "scp", "key": "SCP", "name": "SCP"}),
            )
            .await;
        (w, space)
    }

    /// An agent caller, registering its principal on first use.
    pub fn agent(&self, id: &str) -> ObjCaller {
        let name = id.strip_prefix("ep_").unwrap_or(id).to_owned();
        self.state
            .lock()
            .unwrap()
            .principals
            .entry(id.into())
            .or_insert_with(|| {
                principal(id, ObjPrincipalKind::Agent, &format!("local/{name}"), &name)
            });
        ObjCaller {
            principal: id.into(),
            kind: ObjCallerKind::Agent,
            steward: false,
            read_only: false,
        }
    }

    pub fn member(&self, id: &str) -> ObjCaller {
        let mut s = self.state.lock().unwrap();
        s.principals
            .entry(id.into())
            .or_insert_with(|| principal(id, ObjPrincipalKind::Member, &format!("local/{id}"), id));
        ObjCaller {
            principal: id.into(),
            kind: ObjCallerKind::Member,
            steward: false,
            read_only: false,
        }
    }

    pub fn set_parent(&self, child: &str, parent: &str) {
        self.state
            .lock()
            .unwrap()
            .parents
            .insert(child.into(), parent.into());
    }

    pub fn advance(&self, ms: i64) {
        self.state.lock().unwrap().now += ms;
    }

    pub async fn call(
        &self,
        caller: &ObjCaller,
        method: &str,
        params: Value,
    ) -> Result<Value, RelayError> {
        self.obj.call(caller, method, params).await
    }

    /// A call that must succeed.
    pub async fn ok(&self, caller: &ObjCaller, method: &str, params: Value) -> Value {
        match self.call(caller, method, params.clone()).await {
            Ok(v) => v,
            Err(e) => panic!("{method} {params} failed: {} {}", e.code, e.message),
        }
    }

    /// The code of a call's error, or `ok`.
    pub async fn code(&self, caller: &ObjCaller, method: &str, params: Value) -> String {
        match self.call(caller, method, params).await {
            Ok(_) => "ok".into(),
            Err(e) => e.code.as_str().into(),
        }
    }
}

fn fault() -> RelayError {
    RelayError::new(ErrorCode::Unavailable, "review host failed")
}

struct Pin {
    _guard: tokio::sync::OwnedRwLockReadGuard<()>,
}
impl ReviewPin for Pin {}

impl State {
    fn lookup(&self) -> Res<()> {
        if self.lookup_fails {
            Err(fault())
        } else {
            Ok(())
        }
    }

    fn path(&self, endpoint: &str) -> ReviewPlacement {
        let mut path = self
            .placements
            .get(endpoint)
            .cloned()
            .unwrap_or_else(|| ReviewPlacement {
                depth: Some(0),
                complete: self.principals.contains_key(endpoint),
                ..Default::default()
            });
        let mut seen = BTreeSet::from([endpoint.to_owned()]);
        let mut todo = std::collections::VecDeque::from([endpoint.to_owned()]);
        let mut ancestors = Vec::new();
        while let Some(id) = todo.pop_front() {
            let placement = self.placements.get(&id);
            let direct = self
                .parents
                .get(&id)
                .or_else(|| placement?.parent_ep.as_ref());
            let remote = self
                .remote_parents
                .get(&id)
                .or_else(|| placement?.parent_addr.as_ref());
            if id == endpoint {
                path.parent_ep = direct.cloned();
                path.parent_addr = remote.cloned();
            }
            let resolved = remote.map(|address| {
                self.principals
                    .values()
                    .find(|p| p.address.as_ref() == Some(address))
                    .map_or(address, |p| &p.id)
            });
            for parent in direct
                .into_iter()
                .chain(resolved)
                .chain(placement.into_iter().flat_map(|p| &p.ancestors))
            {
                if !seen.insert(parent.clone()) {
                    path.complete = false;
                    continue;
                }
                ancestors.push(parent.clone());
                todo.push_back(parent.clone());
                if !self.principals.contains_key(parent) {
                    path.complete = false;
                }
            }
        }
        if !self.placements.contains_key(endpoint) {
            path.depth = path.complete.then_some(ancestors.len() as u32);
        }
        path.ancestors = ancestors;
        path
    }
}

#[async_trait]
impl ReviewHost for Host {
    async fn pin(&self) -> Res<Box<dyn ReviewPin>> {
        let barrier = self.s().barrier.clone();
        Ok(Box::new(Pin {
            _guard: barrier.read_owned().await,
        }))
    }

    fn identity_revision(&self) -> Res<u64> {
        let mut s = self.s();
        if s.revision_fails {
            return Err(fault());
        }
        let rev = s.revision;
        if std::mem::take(&mut s.change_during_pin) {
            s.revision += 1;
        }
        Ok(rev)
    }

    async fn controller(&self, principal: &str) -> Res<Option<String>> {
        let s = self.s();
        s.lookup()?;
        if s.principals
            .get(principal)
            .is_some_and(|p| matches!(p.kind, ObjPrincipalKind::Human | ObjPrincipalKind::Member))
        {
            return Ok(Some(principal.to_owned()));
        }
        Ok(s.controllers.get(principal).cloned().flatten())
    }

    async fn contribution_controller(&self, principal: &str) -> Res<Option<String>> {
        let live = self.controller(principal).await?;
        Ok(live.or_else(|| self.s().retained.get(principal).cloned()))
    }

    async fn resolve_home(&self, _caller: &ObjCaller, input: &str) -> Res<Option<String>> {
        let s = self.s();
        s.lookup()?;
        Ok(s.principals
            .values()
            .find(|p| {
                p.id == input
                    || p.name == input
                    || p.address.as_deref() == Some(input)
                    || (p.kind == ObjPrincipalKind::Member
                        && input.strip_prefix("member:") == Some(p.name.as_str()))
            })
            .map(|p| p.id.clone()))
    }

    async fn principal_facts(&self, id: &str) -> Res<Option<ReviewPrincipal>> {
        let s = self.s();
        s.lookup()?;
        Ok(s.principals.get(id).cloned().map(|view| ReviewPrincipal {
            view,
            steward: id == "ep_human",
            retired: s.retired.contains(id) || s.endpoints.get(id).is_some_and(|e| e.retired),
        }))
    }

    async fn placement(&self, endpoint: &str) -> Res<ReviewPlacement> {
        let s = self.s();
        s.lookup()?;
        Ok(s.path(endpoint))
    }

    async fn authority(&self, a: &str, b: &str) -> Res<bool> {
        self.s().lookup()?;
        Ok(ObjHost::authority(self, a, b).await)
    }

    async fn descendants(&self, changed: &[String]) -> Res<Option<Vec<String>>> {
        let s = self.s();
        s.lookup()?;
        if s.unknown_descendants {
            return Ok(None);
        }
        Ok(Some(
            s.principals
                .keys()
                .filter(|id| s.path(id).ancestors.iter().any(|a| changed.contains(a)))
                .cloned()
                .collect(),
        ))
    }

    async fn human_count(&self) -> Res<usize> {
        let s = self.s();
        s.lookup()?;
        Ok(s.principals
            .values()
            .filter(|p| {
                matches!(p.kind, ObjPrincipalKind::Human | ObjPrincipalKind::Member)
                    && !s.retired.contains(&p.id)
            })
            .count())
    }

    async fn deliver_status(&self, delivery: ObjDelivery) -> Res<bool> {
        if self.s().refuse_dispatch {
            return Ok(false);
        }
        assert_eq!(delivery.to.len(), 1);
        self.deliver(delivery).await?;
        Ok(true)
    }

    async fn request_wake(&self, request: ObjRequest) -> Res<bool> {
        {
            let state = self.s();
            if state.refuse_dispatch || !state.endpoints.contains_key(&request.to) {
                return Ok(false);
            }
        }
        self.request(request).await?;
        Ok(true)
    }
}

#[allow(dead_code)]
impl World {
    pub async fn journal(&self) -> Vec<(String, Value)> {
        self.obj
            .sql()
            .all(
                "SELECT kind, payload FROM test_review_journal ORDER BY id",
                &[],
            )
            .await
            .unwrap()
            .iter()
            .map(|row| {
                (
                    row.str("kind").unwrap(),
                    serde_json::from_str(&row.str("payload").unwrap()).unwrap(),
                )
            })
            .collect()
    }

    pub async fn change(
        &self,
        ids: &[String],
        binding: Option<&str>,
        apply: impl FnOnce(&mut State) + Send,
    ) -> Res<()> {
        let barrier = self.state.lock().unwrap().barrier.clone();
        let guard = barrier.write_owned().await;
        let old = self.state.lock().unwrap().clone();
        let mut out = ObjOutbox::default();
        let pending = &mut out;
        let result = self
            .obj
            .sql()
            .transaction(Box::pin(async move {
                if let Some(id) = binding {
                    pending
                        .events
                        .extend(self.obj.controller_changed_in_tx(id).await?.events);
                }
                {
                    let mut s = self.state.lock().unwrap();
                    apply(&mut s);
                    s.revision += 1;
                }
                if let Some(id) = binding {
                    pending
                        .events
                        .extend(self.obj.controller_changed_in_tx(id).await?.events);
                }
                if !ids.is_empty() {
                    pending
                        .events
                        .extend(self.obj.identity_changed_in_tx(ids).await?.events);
                }
                Ok(Value::Null)
            }))
            .await;
        if let Err(e) = result {
            *self.state.lock().unwrap() = old;
            return Err(e);
        }
        drop(guard);
        self.obj.publish(out).await;
        Ok(())
    }
}
