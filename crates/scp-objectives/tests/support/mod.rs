//! The engine test world: an in-memory store and a host that records what the engine asks of it, like `world()` in
//! objectives.test.ts.
#![allow(dead_code)]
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

#[derive(Default)]
pub struct State {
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
}

#[async_trait]
impl ObjHost for Host {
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
        let s = self.s();
        let mut out = Vec::new();
        let mut cur = s.parents.get(endpoint);
        while let Some(p) = cur {
            out.push(p.clone());
            cur = s.parents.get(p);
        }
        out
    }
    async fn authority(&self, a: &str, b: &str) -> bool {
        let s = self.s();
        let mut cur = s.parents.get(b);
        while let Some(p) = cur {
            if p == a {
                return true;
            }
            cur = s.parents.get(p);
        }
        s.admins.contains(&format!("{a}>{b}"))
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
        let mut s = self.s();
        if s.deliver_fails {
            return Err(RelayError::new(
                ErrorCode::Unavailable,
                "the host store failed",
            ));
        }
        s.delivered.push(delivery);
        Ok(())
    }
    async fn endpoint(&self, id: &str) -> Option<ObjEndpointState> {
        self.s().endpoints.get(id).cloned()
    }
    async fn request(&self, request: ObjRequest) -> Result<String, RelayError> {
        let mut s = self.s();
        if request.to == "ep_down" {
            return Err(RelayError::new(
                ErrorCode::Unavailable,
                "the host store failed",
            ));
        }
        if !s.endpoints.contains_key(&request.to) {
            return Err(RelayError::new(
                ErrorCode::NotFound,
                format!("no endpoint {}", request.to),
            ));
        }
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

/// [`pg_pool`] with at most `size` connections.
pub async fn pg_pool_sized(size: u32) -> Option<sqlx::PgPool> {
    let url = std::env::var("SCP_TEST_PG_URL")
        .or_else(|_| std::env::var("SCP_RELAY_TEST_PG"))
        .ok()?;
    let schema = format!(
        "objw_{}_{}",
        std::process::id(),
        WORLDS.fetch_add(1, Ordering::Relaxed)
    );
    let admin = PgPoolOptions::new()
        .max_connections(1)
        .connect(&url)
        .await
        .expect("SCP_TEST_PG_URL is set but PostgreSQL is unreachable");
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

impl World {
    pub async fn new() -> Self {
        Self::with_store(store().await).await
    }

    pub async fn with_store(sql: Arc<dyn ObjSql>) -> Self {
        let state = Arc::new(Mutex::new(State {
            now: START,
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
        let obj = Objectives::new(sql, Arc::new(Host(state.clone())), None);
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
