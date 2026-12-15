//! Per-account hub boundary. The transport owns socket I/O; account logic receives
//! grants and bounded socket handles. AccountHub serializes dispatch and releases snapshot reads to their request tasks.
use futures_util::{SinkExt, StreamExt};
use scp_relay_store::{CredentialLookup, RelayStore, Role};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, HashMap},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::Duration,
};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    sync::{Mutex, Notify, mpsc, watch},
};
use tokio_tungstenite::{
    WebSocketStream,
    tungstenite::{Error as WebSocketError, Message, protocol::CloseFrame},
};

/// Trusted authentication context passed to account logic.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Grant {
    pub token_id: String,
    pub user_id: String,
    pub actor_id: String,
    pub role: Role,
    pub scoped: bool,
    pub labels: BTreeMap<String, String>,
    pub expires_at: i64,
    pub account: String,
}
/// How long after a shutdown began the hub keeps sending a socket the frames queued for it, before the rollout notice.
const SHUTDOWN_FLUSH: Duration = Duration::from_secs(2);
/// How long past its flush window a stopping hub may take to send a socket the rollout notice and the close frame. With the
/// window it stays inside the time the process waits for its sockets.
const SHUTDOWN_CLOSE: Duration = Duration::from_secs(2);
/// How long one frame may take to reach a socket.
const FRAME_SEND: Duration = Duration::from_secs(2);
/// How long a send may take at `now`: `FRAME_SEND`, and on a hub that stops flushing at `flush_until` no longer than until `past`
/// after that.
fn send_limit(
    flush_until: Option<tokio::time::Instant>,
    past: Duration,
    now: tokio::time::Instant,
) -> Duration {
    flush_until.map_or(FRAME_SEND, |until| {
        FRAME_SEND.min((until + past).saturating_duration_since(now))
    })
}
/// Bounded socket output handle. A full queue requests closure with 1013.
#[derive(Clone)]
pub struct SocketHandle {
    texts: mpsc::Sender<String>,
    close: watch::Sender<Option<Closure>>,
}
#[derive(Clone)]
struct Closure {
    code: u16,
    reason: String,
    notification: Option<String>,
}
enum Output {
    Text(String),
    Close(Closure),
}
impl SocketHandle {
    /// Queue a text frame. Returns false after closure or on overload.
    pub fn send(&self, text: String) -> bool {
        if self.close.borrow().is_some() {
            return false;
        }
        match self.texts.try_send(text) {
            Ok(()) => true,
            Err(mpsc::error::TrySendError::Full(_)) => {
                self.close(1013, "slow client");
                false
            }
            Err(_) => false,
        }
    }
    /// Queue frames that go out back to back in one slot of the queue, so a list in parts cannot fill it. Compact JSON holds no raw
    /// newline, so the writer splits them on it.
    pub fn send_many(&self, texts: Vec<String>) -> bool {
        match texts.len() {
            0 => true,
            1 => self.send(texts.into_iter().next().unwrap_or_default()),
            _ => self.send(texts.join("\n")),
        }
    }
    /// Queue a text frame, waiting up to 10 s for room; a client that drains no faster is closed 1013.
    async fn send_wait(&self, text: String) -> bool {
        let mut closing = self.close.subscribe();
        tokio::select! { biased;
            _ = closing.wait_for(|v| v.is_some()) => false,
            result = self.texts.send(text) => result.is_ok(),
            _ = tokio::time::sleep(Duration::from_secs(10)) => {
                self.close(1013, "slow client");
                false
            }
        }
    }
    /// Ask the dedicated writer to close with a protocol code.
    pub fn close(&self, code: u16, reason: &str) {
        self.finish(Closure {
            code,
            reason: reason.into(),
            notification: None,
        });
    }
    fn frame_too_large(&self, cap: usize) {
        self.finish(Closure { code: 1009, reason: "frame too large".into(), notification: Some(json!({"jsonrpc":"2.0","id":null,"error":Error::new("too_large", &format!("a frame is at most {cap} bytes")).wire()}).to_string()) });
    }
    fn finish(&self, closure: Closure) {
        self.close.send_if_modified(|current| {
            if current.is_some() {
                false
            } else {
                *current = Some(closure);
                true
            }
        });
    }
}
mod activity;
mod bridge;
mod client;
mod dashboard;
mod grants;
mod guards;
mod hello;
mod judge;
pub use judge::{JudgeSetup, Review, hold as stored_hold, holds as stored_holds};
mod limits;
mod machines;
mod mirror;
mod notify;
mod obj;
mod obj_host;
pub(crate) use obj::OBJ_AUDIENCE;
pub use obj::{ObjBackend, ObjMember, SignedIn};
mod own;
mod receipts;
mod scope;
mod send;
mod sweep;
mod topics;
mod validation;
mod wake;
pub use wake::WakeOptions;
pub mod xacct;
mod xcounters;
use crate::iso;
use scp_relay_store::{Endpoint, HubWrite};
use validation::{Error, Result, fields, invalid, string, text};

#[derive(Clone, Default)]
struct Connection {
    grant: Option<Grant>,
    socket: Option<SocketHandle>,
    role: String,
    machine: String,
    binding: Option<String>,
    grant_maps: bool,
    chat_sync: bool,
    endpoint: String,
    watching: bool,
    subscribed: bool,
    tty: bool,
    /// a bridge that said in hello it takes endpoint lists in parts
    parts: bool,
    /// the `via` and `obj` an ask or chat turn the hub sends on an objectives thread carries
    obj_tag: Option<(Value, Value)>,
    obj_holder: Option<obj_host::MailHolder>,
    judged: Option<Box<judge::JudgedSend>>,
    release: Option<Box<judge::Release>>,
}
#[derive(Clone)]
struct SyncState {
    id: String,
    parts: u64,
    next: u64,
    seen: std::collections::HashSet<String>,
}
/// Account-local state serialized behind one asynchronous lock.
pub struct AccountHub {
    account_id: String,
    handle: String,
    store: Arc<dyn RelayStore>,
    connections: HashMap<String, Connection>,
    syncs: HashMap<String, SyncState>,
    observed_activity: HashMap<String, i64>,
    /// the rows `observe` moved since `surface` last ran that it had seen no activity of within historicAfterS, each with the activity seen before
    touched: HashMap<String, Option<i64>>,
    broken_syncs: std::collections::VecDeque<(String, String)>,
    /// frames a bridge gets right after its hello's response, by connection id: the machines that hello named in `follow`, then any
    /// announcement made meanwhile
    follow_ups: std::sync::Mutex<HashMap<String, Vec<String>>>,
    /// Bridge links still on their first full mirror, by connection id: machine and start.
    handshakes: HashMap<String, (String, i64)>,
    /// the last mirror committed a full one, its sync's last part intact
    mirrored_full: bool,
    limits: crate::http::Limits,
    initialized: bool,
    gate: Arc<dyn xacct::Gate>,
    xcounters: xcounters::Counters,
    xkey: Option<String>,
    buckets: HashMap<String, limits::Bucket>,
    refusals: HashMap<String, limits::Refusals>,
    sockets: Arc<AtomicUsize>,
    revalidation_errors: HashMap<String, i64>,
    topics: bool,
    /// a publish's contact deliveries, run once the call that made it returns and the account is released
    topic_fanout: Option<xacct::Fanout>,
    /// the contact deliveries of held publishes a maintenance pass released, run once the account is released
    released_fanouts: Vec<xacct::Fanout>,
    /// the subscribers the publish being judged would reach when its first round read them; kept across its rounds
    audience: Option<std::collections::HashSet<String>>,
    wake_options: WakeOptions,
    dashboard: tokio::sync::broadcast::Sender<Value>,
    owner: std::sync::Weak<Mutex<AccountHub>>,
    judge: scp_core::judge::JudgeGate,
    judge_setup: Option<Arc<JudgeSetup>>,
    /// credentials this process saw say hello on the hub, and so recorded as agent-side
    hub_credentials: std::collections::HashSet<String>,
    obj_stores: Arc<obj::ObjStores>,
    /// the account's objectives engine, once opened
    obj: tokio::sync::OnceCell<Arc<obj::ObjHome>>,
    /// recent events and chat turns published to a dashboard
    obj_published: obj_host::Published,
    /// Committed asks and turns waiting for their own judge round.
    obj_kept: HashMap<String, obj::Kept>,
    /// the asks and chat turns being sent, by caller and client_id: a retry meanwhile is told to wait
    obj_sending: std::collections::HashSet<String>,
    /// the final result of a send that could not be recorded, by caller and client_id, kept reserved until it is: null when a
    /// refused send's result was not forgotten
    obj_unsettled: HashMap<String, Value>,
}
impl AccountHub {
    async fn initialize(&mut self) -> Result<()> {
        if self.initialized {
            return Ok(());
        }
        let mut changes = HubWrite::default();
        let rows = self.store.endpoints(&self.account_id, None).await?;
        let gone = retired_agents(&rows);
        if !rows
            .iter()
            .any(|e| e.kind == "human" && e.machine.is_empty())
        {
            changes.endpoints.push(human_row(crate::now_ms()));
        }
        for mut e in rows {
            let mut f = fields(&e);
            if f["presence"] != "hibernated" {
                f["presence"] = json!("offline");
            }
            e.fields = f.to_string();
            changes.endpoints.push(e);
        }
        self.store.hub_write(&self.account_id, changes).await?;
        self.obj_retry_releases(gone).await;
        self.initialized = true;
        Ok(())
    }
    /// `charge`: false when the request is dispatched again with its judge's answers, its calls already spent
    async fn dispatch(
        &mut self,
        id: &str,
        request: &str,
        method: &str,
        p: &Value,
        charge: bool,
    ) -> Result<xacct::Dispatch> {
        self.initialize().await?;
        let conn = self
            .connections
            .get(id)
            .cloned()
            .ok_or_else(|| Error::new("unauthorized", "connection closed"))?;
        self.refuse_denied(id, &conn).await?;
        if charge {
            self.spend(id, &conn, method, p, crate::now_ms()).await?;
        }
        if !p.is_object() {
            return Err(invalid("params must be an object"));
        }
        let result = self.dispatch_request(id, request, &conn, method, p).await?;
        self.surface().await?;
        Ok(result)
    }
    async fn dispatch_inner(
        &mut self,
        id: &str,
        conn: &Connection,
        method: &str,
        p: &Value,
    ) -> Result<xacct::Dispatch> {
        self.dispatch_request(id, &crate::random("req_"), conn, method, p)
            .await
    }
    async fn dispatch_request(
        &mut self,
        id: &str,
        request: &str,
        conn: &Connection,
        method: &str,
        p: &Value,
    ) -> Result<xacct::Dispatch> {
        if method == "hello" {
            let hello = self.hello(id, conn, p).await?;
            self.mark_hub_credential(conn).await?;
            return Ok(xacct::Dispatch::Done(hello));
        }
        if conn.role.is_empty() {
            return Err(Error::new("unauthorized", "call hello first"));
        }
        if method == "bridge_grant_map" && conn.role != "bridge" {
            return Err(Error::new("method_not_found", "no method bridge_grant_map"));
        }
        let request = obj::Request {
            key: request,
            connection: Some(id),
        };
        let obj = self.obj_served() && method.starts_with("obj_");
        let client = obj && conn.role != "bridge" && method != "obj_forward";
        if !conn.endpoint.is_empty() || client {
            let mut rows = self.all_endpoints().await?;
            if !conn.endpoint.is_empty()
                && let Some(endpoint) = rows
                    .iter_mut()
                    .find(|e| e.id == conn.endpoint && !retired(e))
                && endpoint
                    .last_seen
                    .is_none_or(|at| at <= crate::now_ms() - 10_000)
            {
                endpoint.last_seen = Some(crate::now_ms());
                self.write_rows(HubWrite {
                    endpoints: vec![endpoint.clone()],
                    ..HubWrite::default()
                })
                .await?;
            }
            if client {
                return self.obj_client(request, conn, method, p, rows).await;
            }
        }
        if method == "list" && p["contacts"] == true {
            return Ok(xacct::Dispatch::List(
                self.store
                    .contacts(&self.account_id)
                    .await
                    .unwrap_or_default()
                    .into_iter()
                    .filter(|c| c.config.dir != "in")
                    .collect(),
            ));
        }
        if conn.role == "bridge" && method == "forward" && self.has_foreign(&p["params"]["to"]) {
            return self.xforward(conn, p).await;
        }
        if obj && conn.role == "bridge" && method == "obj_forward" {
            return self.obj_forward(request, conn, p).await;
        }
        if self.topics
            && let Some(step) = self.topic_step(request, conn, method, p).await?
        {
            return Ok(step);
        }
        self.topic_fanout = None;
        let result = if conn.role == "bridge" {
            self.bridge_method(id, conn, method, p).await
        } else {
            self.client_method(id, conn, method, p).await
        };
        let result = result?;
        Ok(match self.topic_fanout.take() {
            Some(mut f) => {
                f.result = result;
                xacct::Dispatch::Fanout(Box::new(f))
            }
            None => xacct::Dispatch::Done(result),
        })
    }
    /// Applies a write that requires machine bindings: one another relay process released since is
    /// `unauthorized`, and nothing is written.
    async fn write_bound(&self, changes: HubWrite) -> Result<()> {
        match self.store.hub_write(&self.account_id, changes).await {
            Err(scp_relay_store::StoreError::Conflict) => Err(Error::new(
                "unauthorized",
                "the machine or endpoint was released",
            )),
            done => Ok(done?),
        }
    }
    /// Applies a write of rows read earlier only while each still sits on the machine and handle
    /// it was read with: a row another relay process retired since stays retired, `unauthorized`.
    async fn write_rows(&self, mut changes: HubWrite) -> Result<()> {
        let held: Vec<_> = changes
            .endpoints
            .iter()
            .map(|e| (e.id.clone(), e.machine.clone(), e.handle.clone()))
            .collect();
        changes.require_endpoints.extend(held);
        self.write_bound(changes).await
    }
    /// The account's endpoints, without the rows a released or expired machine retired.
    async fn endpoints(&self) -> Result<Vec<Endpoint>> {
        let mut rows = self.all_endpoints().await?;
        rows.retain(|e| !retired(e));
        Ok(rows)
    }
    /// Every endpoint row, retired ones included: what the messages and deliveries they keep name.
    async fn all_endpoints(&self) -> Result<Vec<Endpoint>> {
        Ok(self.store.endpoints(&self.account_id, None).await?)
    }
    /// Retires the rows of a machine that is released or expires: each leaves the machine under the
    /// handle `_gone_<id>`, offline and without its resume token, keeping its id, the messages it sent
    /// and the deliveries it read. With `queue`, its unread deliveries go, and each of their messages
    /// that no other delivery, reply or request keeps. Answers the retired agents, whose lanes are released once the write commits.
    fn retire(rows: Vec<Endpoint>, queue: bool, changes: &mut HubWrite) -> Vec<String> {
        let agents = rows
            .iter()
            .filter(|e| e.kind == "agent")
            .map(|e| e.id.clone())
            .collect();
        for mut e in rows {
            let mut f = fields(&e);
            f["presence"] = json!("offline");
            e.fields = f.to_string();
            if queue {
                changes.drop_xinbox.push(e.id.clone());
            }
            e.handle = format!("{GONE}{}", e.id);
            e.machine = String::new();
            e.token_hash = None;
            if queue {
                changes.drop_unread.push(e.id.clone());
            }
            changes.endpoints.push(e);
        }
        agents
    }
    fn account_name(&self) -> &str {
        &self.handle
    }
}
/// An audit row of the hub's log, appended with the write that carries it.
fn audit(
    kind: &str,
    endpoint: Option<&str>,
    reference: Option<&str>,
    detail: Value,
) -> (scp_relay_store::EventLog, scp_relay_store::Event) {
    (
        scp_relay_store::EventLog::Audit,
        scp_relay_store::Event {
            id: 0,
            at: crate::now_ms(),
            kind: kind.into(),
            endpoint: endpoint.map(str::to_owned),
            reference: reference.map(str::to_owned),
            detail: detail.to_string(),
        },
    )
}
/// How often maintenance sweeps every account's retention, expiries and idle state.
const SWEEP_MS: i64 = 10 * 60_000;
/// The handle prefix of a retired row.
const GONE: &str = "_gone_";
/// A request that may wait: it runs beside the socket's reader, so the reader takes the frames that answer it meanwhile.
fn long_poll(body: &Value) -> bool {
    let waits =
        |p: &Value| obj::wait_ms(p.get("wait_s"), scp_core::protocol::LIMITS.wait_max_s) > 0;
    match string(body, "method") {
        "inbox" | "ask" | "ask_wait" => body["params"]["wait_s"].as_f64().is_some_and(|s| s > 0.0),
        "obj_forward" => {
            matches!(
                string(&body["params"], "method"),
                "obj_ask" | "obj_chat_messages"
            ) && waits(&body["params"]["params"])
        }
        "obj_ask" | "obj_chat_messages" => waits(&body["params"]),
        _ => false,
    }
}

const MAX_PENDING: usize = 32;

struct SocketRequest {
    poll: bool,
    read: bool,
    id: Option<Value>,
    replied: Arc<AtomicBool>,
    abort: Option<tokio::task::AbortHandle>,
}

impl SocketRequest {
    async fn reply(output: &SocketHandle, read: bool, replied: &AtomicBool, text: String) -> bool {
        let sent = if read {
            output.send_wait(text).await
        } else {
            output.send(text)
        };
        if sent {
            replied.store(true, Ordering::Release);
        }
        sent
    }
}

#[derive(Default)]
struct SocketRequests {
    tasks: tokio::task::JoinSet<()>,
    pending: HashMap<tokio::task::Id, SocketRequest>,
}

impl SocketRequests {
    fn joined(
        &mut self,
        joined: std::result::Result<(tokio::task::Id, ()), tokio::task::JoinError>,
        output: &SocketHandle,
    ) {
        match joined {
            Ok((task, ())) => {
                self.pending.remove(&task);
            }
            Err(error) => {
                let request = self.pending.remove(&error.id());
                if error.is_panic()
                    && let Some(id) = request
                        .filter(|r| r.read && !r.replied.load(Ordering::Acquire))
                        .and_then(|r| r.id)
                {
                    let error = json!({"code":-32603,"message":"internal error","data":{"code":"unavailable"}});
                    output.send(json!({"jsonrpc":"2.0","id":id,"error":error}).to_string());
                }
            }
        }
    }

    fn reap(&mut self, output: &SocketHandle) {
        while let Some(joined) = self.tasks.try_join_next_with_id() {
            self.joined(joined, output);
        }
    }

    fn full(&self) -> bool {
        self.tasks.len() >= MAX_PENDING
    }

    fn polls_full(&self) -> bool {
        self.full() && self.pending.values().all(|r| r.poll)
    }

    async fn finish(&mut self, output: &SocketHandle) {
        // Give objectives waits time to finish publication and stop between passes.
        for request in self.pending.values() {
            if let Some(task) = &request.abort {
                task.abort();
            }
        }
        while let Some(joined) = self.tasks.join_next_with_id().await {
            self.joined(joined, output);
        }
    }
}

fn retired(e: &Endpoint) -> bool {
    e.machine.is_empty() && e.handle.starts_with(GONE)
}
fn retired_agents(rows: &[Endpoint]) -> std::collections::HashSet<String> {
    rows.iter()
        .filter(|e| e.kind == "agent" && retired(e))
        .map(|e| e.id.clone())
        .collect()
}
/// The account's own human endpoint, offline until a human hello claims it.
fn human_row(now: i64) -> Endpoint {
    Endpoint {
        id: validation::new_id("ep_"),
        machine: String::new(),
        handle: String::new(),
        kind: "human".into(),
        token_hash: None,
        last_seen: None,
        created_at: now,
        fields: json!({"presence":"offline","harness":"human","model":null,"cwd":null,"labels":{},"status":null,"title":null}).to_string(),
    }
}
/// The answer to a request that is not JSON. One whose only fault is an unpaired surrogate escape, a number past the double range
/// or nesting past [`JSON_DEPTH_MAX`] is a request no call may carry (SPEC 21), refused `invalid_params` under its own id; anything
/// else is a parse error.
pub(crate) fn unparsable(text: &str) -> Value {
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut lone = false;
    let mut in_string = false;
    let mut i = 0;
    let unit = |at: usize| -> Option<u32> {
        (bytes.get(at) == Some(&b'\\') && bytes.get(at + 1) == Some(&b'u'))
            .then(|| text.get(at + 2..at + 6))
            .flatten()
            .and_then(|hex| u32::from_str_radix(hex, 16).ok())
    };
    while i < bytes.len() {
        let c = bytes[i];
        if !in_string {
            in_string = c == b'"';
        } else if c == b'"' {
            in_string = false;
        } else if c == b'\\' {
            if let Some(u) = unit(i) {
                let high = (0xd800..0xdc00).contains(&u);
                let paired = high && unit(i + 6).is_some_and(|v| (0xdc00..0xe000).contains(&v));
                if paired {
                    out.push_str(&text[i..i + 12]);
                    i += 12;
                    continue;
                }
                if (0xd800..0xe000).contains(&u) {
                    lone = true;
                    out.push_str("\\ufffd");
                    i += 6;
                    continue;
                }
            }
            let end = i + 1 + text[i + 1..].chars().next().map_or(0, char::len_utf8);
            out.push_str(&text[i..end]);
            i = end;
            continue;
        }
        let len = text[i..].chars().next().map_or(1, char::len_utf8);
        out.push_str(&text[i..i + len]);
        i += len;
    }
    let refused = |message: &str| {
        #[derive(Deserialize)]
        struct Head {
            id: Option<Value>,
        }
        let id = serde_json::from_str::<Head>(&out)
            .ok()
            .and_then(|head| head.id)
            .filter(|id| id.is_string() || id.is_number())
            .unwrap_or(Value::Null);
        json!({"jsonrpc":"2.0","id":id,"error":Error::new("invalid_params", message).wire()})
    };
    let well_formed = || serde_json::from_str::<serde::de::IgnoredAny>(&out).is_ok();
    match serde_json::from_str::<Value>(&out) {
        Ok(_) if lone => refused("a string holds U+0000 or an unpaired surrogate"),
        Err(e) if e.to_string().starts_with("recursion limit exceeded") && well_formed() => {
            refused(&format!("a request nests at most {JSON_DEPTH_MAX} deep"))
        }
        Err(e) if e.to_string().starts_with("number out of range") && well_formed() => {
            refused("a number is out of range")
        }
        _ => json!({"jsonrpc":"2.0","id":null,"error":{"code":-32700,"message":"parse error"}}),
    }
}
/// How deep a request's JSON may nest: the parser's own recursion limit.
const JSON_DEPTH_MAX: usize = 127;
/// Account registry shared by both transports.
pub struct Hub {
    accounts: Mutex<HashMap<String, Arc<Mutex<AccountHub>>>>,
    store: Arc<dyn RelayStore>,
    limits: crate::http::Limits,
    shutdown: watch::Sender<bool>,
    flush_until: std::sync::OnceLock<tokio::time::Instant>,
    active: AtomicUsize,
    drained: Notify,
    gate: Arc<dyn xacct::Gate>,
    wake_options: WakeOptions,
    judge: Option<Arc<JudgeSetup>>,
    topics: bool,
    objectives: Arc<obj::ObjStores>,
}
/// Tracks an accepted upgrade until its socket task has finished.
pub struct SocketLease(Arc<Hub>, Arc<AtomicUsize>);
impl Drop for SocketLease {
    fn drop(&mut self) {
        self.1.fetch_sub(1, Ordering::AcqRel);
        if self.0.active.fetch_sub(1, Ordering::AcqRel) == 1 {
            self.0.drained.notify_one();
        }
    }
}
struct RpcConnection {
    account: Arc<Mutex<AccountHub>>,
    id: String,
    active: bool,
}
impl Drop for RpcConnection {
    fn drop(&mut self) {
        if self.active {
            let account = self.account.clone();
            let id = self.id.clone();
            tokio::spawn(async move {
                account.lock().await.closed(&id, false).await;
            });
        }
    }
}
impl Hub {
    /// Construct a registry over a single-process store.
    pub fn new(store: Arc<dyn RelayStore>, limits: crate::http::Limits) -> Self {
        if !store.supports_objective_mail() {
            tracing::error!(
                "RelayStore::supports_objective_mail returned false. Queued objectives mail is retained but withheld from recipients."
            );
        }
        Self::registry(store, limits)
    }

    fn registry(store: Arc<dyn RelayStore>, limits: crate::http::Limits) -> Self {
        let (shutdown, _) = watch::channel(false);
        Self {
            accounts: Mutex::new(HashMap::new()),
            store,
            limits,
            shutdown,
            flush_until: std::sync::OnceLock::new(),
            active: AtomicUsize::new(0),
            drained: Notify::new(),
            gate: Arc::new(xacct::PassGate),
            wake_options: WakeOptions::default(),
            judge: None,
            topics: true,
            objectives: Arc::new(obj::ObjStores::new(ObjBackend::Memory)),
        }
    }
    /// Closes the sockets whose credential was revoked, by this process or another one writing
    /// the same store, and releases every machine still bound to a revoked credential. A pass
    /// that fails leaves its work for the next one, which looks at the store afresh.
    async fn close_revoked(&self) -> Result<()> {
        let now = crate::now_ms();
        let accounts: Vec<_> = self.accounts.lock().await.values().cloned().collect();
        let mut work: BTreeMap<String, std::collections::BTreeSet<String>> = BTreeMap::new();
        for account in accounts {
            let (account_id, tokens) = {
                let hub = account.lock().await;
                let tokens: std::collections::BTreeSet<String> = hub
                    .connections
                    .values()
                    .filter_map(|c| c.grant.as_ref().map(|g| g.token_id.clone()))
                    .collect();
                (hub.account_id.clone(), tokens)
            };
            for token in tokens {
                if matches!(
                    self.store.credential_by_id(&token, now).await?,
                    scp_relay_store::CredentialLookup::Revoked
                ) {
                    work.entry(account_id.clone()).or_default().insert(token);
                }
            }
        }
        for (account_id, machine) in self.store.revoked_bindings().await? {
            work.entry(account_id).or_default().insert(machine.token_id);
        }
        let mut failed = None;
        for (account_id, tokens) in work {
            let loaded = self.accounts.lock().await.get(&account_id).cloned();
            let done = match loaded {
                Some(account) => account.lock().await.revoked(&tokens).await,
                None => notify::revoke_tokens(self.store.as_ref(), &account_id, &tokens).await,
            };
            if let Err(error) = done {
                failed = Some(error);
            }
        }
        failed.map_or(Ok(()), Err)
    }
    /// Construct a registry with host-supplied cross-account gates.
    pub fn with_gate(
        store: Arc<dyn RelayStore>,
        limits: crate::http::Limits,
        gate: Arc<dyn xacct::Gate>,
    ) -> Self {
        Self {
            gate,
            ..Self::new(store, limits)
        }
    }
    /// Judge each account's own sends once its owners turned the judge on.
    pub fn with_judge(mut self, judge: Option<JudgeSetup>) -> Self {
        self.judge = judge.map(Arc::new);
        self
    }
    /// A registry over the same store with this one's wake and judge settings, and `wake` when given.
    pub(crate) fn rebuilt(&self, wake: Option<WakeOptions>) -> Self {
        Self {
            judge: self.judge.clone(),
            topics: self.topics,
            objectives: self.objectives.clone(),
            ..Self::registry(self.store.clone(), self.limits.clone())
                .with_wake(wake.unwrap_or_else(|| self.wake_options.clone()))
        }
    }
    /// Whether this relay serves global topics (SPEC section 20); without them it answers as a relay from before topics.
    pub fn with_topics(mut self, topics: bool) -> Self {
        self.topics = topics;
        self
    }
    /// Where this relay keeps each account's objectives (SPEC section 21); `Off` answers as a relay from before them.
    pub fn with_objectives(mut self, backend: ObjBackend) -> Self {
        self.objectives = Arc::new(obj::ObjStores::new(backend));
        self
    }
    /// Whether this relay has a judge model and key configured.
    pub fn judge_configured(&self) -> bool {
        self.judge.is_some()
    }
    /// Configure machine webhook calls for every account.
    pub fn with_wake(mut self, options: WakeOptions) -> Self {
        self.wake_options = options;
        self
    }
    /// Clear machine wake holds and wake eligible queued mail. This is a host API.
    pub async fn clear_wake_hold(
        &self,
        account: &scp_relay_store::Account,
        machine: Option<&str>,
    ) -> std::result::Result<usize, Value> {
        let hub = self.account_by_id(&account.id, &account.handle).await;
        let local = hub.lock().await;
        let cleared = local
            .forget_wake_hold(machine)
            .await
            .map_err(|e| e.wire())?;
        for name in &cleared {
            if local.wake_queued(name, true).await.is_err() {
                tracing::warn!("queued machine wake unavailable");
            }
        }
        Ok(cleared.len())
    }
    async fn account(&self, grant: &Grant) -> Arc<Mutex<AccountHub>> {
        self.account_by_id(&grant.user_id, &grant.account).await
    }
    async fn account_by_id(&self, id: &str, handle: &str) -> Arc<Mutex<AccountHub>> {
        let mut accounts = self.accounts.lock().await;
        accounts
            .entry(id.to_owned())
            .or_insert_with(|| {
                Arc::new_cyclic(|owner| {
                    Mutex::new(AccountHub {
                        account_id: id.to_owned(),
                        handle: handle.to_owned(),
                        store: self.store.clone(),
                        connections: HashMap::new(),
                        syncs: HashMap::new(),
                        observed_activity: HashMap::new(),
                        touched: HashMap::new(),
                        broken_syncs: std::collections::VecDeque::new(),
                        follow_ups: std::sync::Mutex::default(),
                        handshakes: HashMap::new(),
                        mirrored_full: false,
                        limits: self.limits.clone(),
                        initialized: false,
                        gate: self.gate.clone(),
                        xcounters: xcounters::Counters::default(),
                        xkey: None,
                        buckets: HashMap::new(),
                        refusals: HashMap::new(),
                        sockets: Arc::new(AtomicUsize::new(0)),
                        revalidation_errors: HashMap::new(),
                        wake_options: self.wake_options.clone(),
                        topics: self.topics,
                        topic_fanout: None,
                        released_fanouts: Vec::new(),
                        audience: None,
                        owner: owner.clone(),
                        dashboard: tokio::sync::broadcast::channel(256).0,
                        judge: judge::gate(&self.limits, self.judge.as_deref()),
                        judge_setup: self.judge.clone(),
                        hub_credentials: std::collections::HashSet::new(),
                        obj_stores: self.objectives.clone(),
                        obj: tokio::sync::OnceCell::new(),
                        obj_published: obj_host::Published::default(),
                        obj_kept: HashMap::new(),
                        obj_sending: std::collections::HashSet::new(),
                        obj_unsettled: HashMap::new(),
                    })
                })
            })
            .clone()
    }
    /// Sweep account retention and idle bindings until server shutdown: each second the machine
    /// wakes of the accounts that have wake state and the judge holds of those with hold work, and
    /// every `SWEEP_MS`, starting at once, every account that holds hub data, loaded or not.
    pub async fn maintain(self: Arc<Self>) {
        let mut shutdown = self.shutdown.subscribe();
        let mut interval = tokio::time::interval(Duration::from_secs(1));
        let mut swept = None;
        loop {
            tokio::select! {
                _ = shutdown.changed() => break,
                _ = interval.tick() => swept = self.maintain_once(swept).await,
            }
        }
    }
    /// One maintenance tick; `swept` is when the last full sweep began, and the result when this
    /// one's did.
    async fn maintain_once(&self, swept: Option<i64>) -> Option<i64> {
        let now = crate::now_ms();
        if self.store.purge_device_codes(now).await.is_err() {
            tracing::warn!("device code sweep unavailable");
        }
        if self.close_revoked().await.is_err() {
            tracing::warn!("revocation sweep unavailable");
        }
        let mut waking = std::collections::HashSet::new();
        match self.store.wake_accounts().await {
            Ok(accounts) => {
                for account in accounts {
                    self.account_by_id(&account.id, &account.handle).await;
                    waking.insert(account.id);
                }
            }
            Err(_) => tracing::warn!("wake account recovery unavailable"),
        }
        let mut holding = std::collections::HashSet::new();
        match self.store.hold_accounts(now).await {
            Ok(accounts) => {
                for account in accounts {
                    self.account_by_id(&account.id, &account.handle).await;
                    holding.insert(account.id);
                }
            }
            Err(_) => tracing::warn!("hold review recovery unavailable"),
        }
        let mut full = swept.is_none_or(|at| now.saturating_sub(at) >= SWEEP_MS);
        if full {
            match self.store.hub_accounts().await {
                Ok(mut accounts) => {
                    if self
                        .objectives
                        .extend_accounts(self.store.as_ref(), &mut accounts)
                        .await
                        .is_err()
                    {
                        tracing::warn!("objectives account sweep unavailable");
                    }
                    for account in accounts {
                        self.account_by_id(&account.id, &account.handle).await;
                    }
                }
                Err(_) => {
                    tracing::warn!("hub account sweep unavailable");
                    full = false;
                }
            }
        }
        let accounts: Vec<_> = self.accounts.lock().await.values().cloned().collect();
        for account in accounts {
            let mut hub = account.lock().await;
            let wakes = waking.contains(&hub.account_id);
            let holds = holding.contains(&hub.account_id);
            let fresh = !hub.initialized && !wakes && !holds;
            let done = if !fresh && hub.initialize().await.is_err() {
                Err(Error::new("unavailable", "storage unavailable"))
            } else if full {
                hub.sweep().await
            } else {
                hub.tick(wakes, holds, now).await
            };
            if done.is_err() {
                tracing::warn!("hub sweep unavailable");
            }
            let fanouts = std::mem::take(&mut hub.released_fanouts);
            drop(hub);
            for fanout in fanouts {
                if self.fanout(&account, fanout).await.is_err() {
                    tracing::warn!("a released publish did not settle its contact deliveries");
                }
            }
        }
        if full { Some(now) } else { swept }
    }
    /// The JSON-RPC answer to a request above `frameBytes`.
    pub fn oversized(&self) -> Value {
        let cap = self.limits.cap("frameBytes").unwrap_or(u64::MAX);
        json!({"jsonrpc":"2.0","id":null,"error":Error::new("too_large", &format!("a request is at most {cap} bytes")).wire()})
    }
    /// Process an authenticated HTTP request, including batches in input order.
    pub async fn rpc(&self, grant: Grant, body: Value) -> Value {
        if let Some(cap) = self.limits.cap("frameBytes")
            && body.to_string().encode_utf16().count() as u64 > cap
        {
            return self.oversized();
        }
        if body.as_array().is_some_and(Vec::is_empty) {
            return json!({"jsonrpc":"2.0","id":null,"error":{"code":-32600,"message":"an empty batch"}});
        }
        let account = self.account(&grant).await;
        let id = crate::random("http_");
        {
            let mut hub = account.lock().await;
            hub.connections.insert(
                id.clone(),
                Connection {
                    grant: Some(grant),
                    ..Connection::default()
                },
            );
        }
        let mut cleanup = RpcConnection {
            account: account.clone(),
            id: id.clone(),
            active: true,
        };
        let batch = body.is_array();
        let requests = match body {
            Value::Array(v) => v,
            v => vec![v],
        };
        let mut replies = Vec::new();
        for request in requests {
            let reply = self.call(&account, &id, request, true).await;
            if !reply.is_null() {
                replies.push(reply);
            }
        }
        for reply in &replies {
            self.ack_response(&account, &id, reply).await;
        }
        account.lock().await.closed(&id, false).await;
        cleanup.active = false;
        if batch {
            json!(replies)
        } else {
            replies.into_iter().next().unwrap_or(Value::Null)
        }
    }
    async fn call(
        &self,
        account: &Arc<Mutex<AccountHub>>,
        connection: &str,
        request: Value,
        http: bool,
    ) -> Value {
        let id = request.get("id").cloned().unwrap_or(Value::Null);
        let method = string(&request, "method");
        let p = request.get("params").cloned().unwrap_or_else(|| json!({}));
        if !request.is_object() {
            let mut error = invalid(if http {
                "a request is an object"
            } else {
                "one JSON-RPC request per frame"
            })
            .wire();
            error["code"] = json!(-32600);
            return json!({"jsonrpc":"2.0","id":if id.is_number()||id.is_string(){id}else{Value::Null},"error":error});
        }
        let notification = request.get("id").is_none();
        let result = if *self.shutdown.borrow() {
            Err(Error::new("unauthorized", "relay is stopping"))
        } else {
            self.execute(account, connection, method, &p).await
        };
        let result = match result {
            Ok(mut value)
                if matches!(method, "inbox" | "ask" | "ask_wait")
                    && value.get("held").is_none_or(Value::is_null) =>
            {
                let limit = if http {
                    self.limits.duration("httpWaitS", 25)
                } else {
                    50
                };
                let wait = p
                    .get("wait_s")
                    .map_or(Some(0.0), Value::as_f64)
                    .unwrap_or(f64::NAN);
                if !wait.is_finite() || wait < 0.0 {
                    Err(invalid("wait_s must be a number of seconds"))
                } else {
                    let now = tokio::time::Instant::now();
                    let deadline = now
                        .checked_add(
                            Duration::try_from_secs_f64(wait.min(limit as f64))
                                .unwrap_or(Duration::from_secs(u32::MAX as u64)),
                        )
                        .unwrap_or(now);
                    let sent = if method == "ask" {
                        Some(value.clone())
                    } else {
                        None
                    };
                    let query = if let Some(sent) = &sent {
                        json!({"id":sent["id"]})
                    } else {
                        p.clone()
                    };
                    let query_method = if method == "ask" { "ask_wait" } else { method };
                    if method == "ask" {
                        value = match self.poll(account, connection, query_method, &query).await {
                            Ok(value) => value,
                            Err(e) => return json!({"jsonrpc":"2.0","id":id,"error":e.wire()}),
                        };
                    }
                    loop {
                        if *self.shutdown.borrow() {
                            break Err(Error::new("unauthorized", "relay is stopping"));
                        }
                        let empty = if query_method == "inbox" {
                            value["messages"].as_array().is_none_or(Vec::is_empty)
                        } else {
                            value["reply"].is_null()
                        };
                        if !empty
                            || value["expired"] == true
                            || tokio::time::Instant::now() >= deadline
                        {
                            if let Some(sent) = &sent
                                && let (Some(out), Some(sent)) =
                                    (value.as_object_mut(), sent.as_object())
                            {
                                for (key, v) in sent {
                                    out.entry(key.clone()).or_insert_with(|| v.clone());
                                }
                            }
                            break Ok(value);
                        }
                        tokio::time::sleep(Duration::from_millis(50)).await;
                        match self.poll(account, connection, query_method, &query).await {
                            Ok(v) => value = v,
                            Err(e) => break Err(e),
                        }
                    }
                }
            }
            other => other,
        };
        if notification {
            return Value::Null;
        }
        match result {
            Ok(result) => json!({"jsonrpc":"2.0","id":id,"result":result}),
            Err(e) => json!({"jsonrpc":"2.0","id":id,"error":e.wire()}),
        }
    }
    async fn ack_response(&self, account: &Arc<Mutex<AccountHub>>, id: &str, response: &Value) {
        let Some(seq) = response["result"]["reply"]["seq"].as_i64() else {
            return;
        };
        for attempt in 0..3 {
            let result = {
                let hub = account.lock().await;
                let Some(c) = hub.connections.get(id) else {
                    return;
                };
                hub.ack(c, &json!({"seqs":[seq]})).await
            };
            if result.is_ok() {
                return;
            }
            if attempt < 2 {
                tokio::time::sleep(Duration::from_millis(25 << attempt)).await;
            }
        }
        tracing::warn!("reply acknowledgement unavailable");
    }
    /// Register an upgrade before returning HTTP 101, including pending upgrades.
    pub async fn track(self: &Arc<Self>, grant: &Grant) -> Option<SocketLease> {
        let account = self.account(grant).await;
        let hub = account.lock().await;
        let count = hub.sockets.load(Ordering::Acquire);
        if hub
            .limits
            .cap("sockets")
            .is_some_and(|cap| count as u64 >= cap)
        {
            return None;
        }
        hub.sockets.fetch_add(1, Ordering::AcqRel);
        self.active.fetch_add(1, Ordering::AcqRel);
        Some(SocketLease(self.clone(), hub.sockets.clone()))
    }
    /// Wait for accepted socket tasks to finish after shutdown is signaled.
    pub async fn wait_closed(&self) {
        loop {
            let notified = self.drained.notified();
            if self.active.load(Ordering::Acquire) == 0 {
                return;
            }
            notified.await;
        }
    }
    pub(crate) fn dashboard_shutdown(&self) -> watch::Receiver<bool> {
        self.shutdown.subscribe()
    }
    /// Signal all socket writer tasks to send what is queued, then the rollout notice, and close with 4012.
    pub fn shutdown(&self) {
        let _ = self
            .flush_until
            .set(tokio::time::Instant::now() + SHUTDOWN_FLUSH);
        self.shutdown.send_replace(true);
    }
    /// How long a queued frame may take to reach a socket: no longer than a stopping hub's flush window lasts.
    fn frame_left(&self) -> Duration {
        self.send_left(Duration::ZERO)
    }
    /// How long a closing socket's notice or close frame may take.
    fn close_left(&self) -> Duration {
        self.send_left(SHUTDOWN_CLOSE)
    }
    /// How long a closing socket's notice or close frame may take once the hub cut the socket's queue (`cut`): they follow the
    /// frame that timed out, so they have all of what is left of the stop's close window.
    fn close_left_after(&self, cut: bool) -> Duration {
        match self.flush_until.get() {
            Some(until) if cut => {
                (*until + SHUTDOWN_CLOSE).saturating_duration_since(tokio::time::Instant::now())
            }
            _ => self.close_left(),
        }
    }
    fn send_left(&self, past: Duration) -> Duration {
        send_limit(
            self.flush_until.get().copied(),
            past,
            tokio::time::Instant::now(),
        )
    }
    /// Whether a graceful shutdown has begun.
    pub fn stopping(&self) -> bool {
        *self.shutdown.borrow()
    }
    /// The rollout notice of a graceful shutdown: its link spread grows with the sockets that will link again.
    pub fn drain_notice(&self) -> scp_core::rollout::RolloutNotice {
        let sockets = self.active.load(Ordering::Acquire) as f64;
        scp_core::rollout::RolloutNotice {
            id: crate::instance().to_owned(),
            wait_s: 300.0,
            poll_s: 2.0,
            jitter_s: (sockets / 10.0).ceil().clamp(5.0, 300.0),
        }
    }
    fn drain_closure(&self) -> Closure {
        Closure {
            code: scp_core::rollout::ROLLOUT_CLOSE,
            reason: "the hub is updating".into(),
            notification: Some(
                json!({"jsonrpc":"2.0","method":"rollout","params":self.drain_notice()})
                    .to_string(),
            ),
        }
    }
    /// Attach an authenticated WebSocket. Output has a fixed 32-frame bound.
    pub async fn websocket<S>(
        self: Arc<Self>,
        grant: Grant,
        socket: WebSocketStream<S>,
        frame_bytes: usize,
        revalidate_ms: u64,
        auth: crate::AuthChain,
        request: crate::AuthRequest,
    ) where
        S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    {
        let account = self.account(&grant).await;
        let (mut sink, mut stream) = socket.split();
        let (texts, mut rx) = mpsc::channel::<String>(32);
        let (close, mut closing) = watch::channel::<Option<Closure>>(None);
        let handle = SocketHandle { texts, close };
        let socket_id = crate::random("socket_");
        {
            let mut hub = account.lock().await;
            hub.connections.insert(
                socket_id.clone(),
                Connection {
                    grant: Some(grant.clone()),
                    socket: Some(handle.clone()),
                    ..Connection::default()
                },
            );
        }
        let mut shutdown = self.shutdown.subscribe();
        let draining = self.clone();
        let mut writer = tokio::spawn(async move {
            // set once a send timed out on a stopping hub: a frame sent after it could follow frames that were dropped
            let mut cut = false;
            'next: loop {
                let output = tokio::select! { biased;
                    _ = shutdown.wait_for(|v| *v) => {
                        let requested = closing.borrow().clone();
                        match (requested, rx.try_recv()) {
                            (Some(closure), _) => Some(Output::Close(closure)),
                            (None, Ok(text)) if !cut && !draining.frame_left().is_zero() => {
                                Some(Output::Text(text))
                            }
                            _ => Some(Output::Close(draining.drain_closure())),
                        }
                    },
                    changed = closing.changed() => {
                        if changed.is_err() { break; }
                        let value = closing.borrow().clone();
                        value.map(Output::Close)
                    },
                    text = rx.recv() => text.map(Output::Text),
                };
                let Some(output) = output else {
                    break;
                };
                let (message, terminal) = match output {
                    Output::Text(text) if text.contains('\n') => {
                        let mut lines = text.split('\n').map(str::to_owned).collect::<Vec<_>>();
                        let last = lines.pop().unwrap_or_default();
                        let mut sent = true;
                        for line in lines {
                            let left = draining.frame_left();
                            if left.is_zero() {
                                continue 'next;
                            }
                            match tokio::time::timeout(left, sink.send(Message::Text(line.into())))
                                .await
                            {
                                Ok(Ok(())) => {}
                                Err(_) if draining.stopping() => {
                                    cut = true;
                                    continue 'next;
                                }
                                _ => {
                                    sent = false;
                                    break;
                                }
                            }
                        }
                        if !sent {
                            break;
                        }
                        (Message::Text(last.into()), false)
                    }
                    Output::Text(text) => (Message::Text(text.into()), false),
                    Output::Close(closure) => {
                        if let Some(notification) = closure.notification
                            && !matches!(
                                tokio::time::timeout(
                                    draining.close_left_after(cut),
                                    sink.send(Message::Text(notification.into()))
                                )
                                .await,
                                Ok(Ok(()))
                            )
                        {
                            break;
                        }
                        (
                            Message::Close(Some(CloseFrame {
                                code: closure.code.into(),
                                reason: closure.reason.into(),
                            })),
                            true,
                        )
                    }
                };
                let limit = if terminal {
                    draining.close_left_after(cut)
                } else {
                    draining.frame_left()
                };
                if !terminal && limit.is_zero() {
                    continue;
                }
                match tokio::time::timeout(limit, sink.send(message)).await {
                    Ok(Ok(())) => {}
                    Err(_) if !terminal && draining.stopping() => {
                        cut = true;
                        continue;
                    }
                    _ => break,
                }
                if terminal {
                    break;
                }
            }
            sink
        });
        let expires = Duration::from_millis(
            u64::try_from(grant.expires_at.saturating_sub(crate::now_ms())).unwrap_or(0),
        );
        let expiry = tokio::time::sleep(expires);
        tokio::pin!(expiry);
        let revalidate = tokio::time::sleep(Duration::from_millis(revalidate_ms.max(1)));
        tokio::pin!(revalidate);
        let mut writer_result = None;
        let mut read_failed = false;
        let mut peer_closed = false;
        let mut requests = SocketRequests::default();
        let mut ready = false;
        loop {
            requests.reap(&handle);
            // A socket full of polls must still be able to receive their answers.
            let receive = !requests.full() || requests.polls_full();
            tokio::select! {
                result=&mut writer=>{writer_result=Some(result);break;},
                _=&mut expiry=>{account.lock().await.kick(&socket_id, "the token grant expired, reconnect", 4001).await;break;},
                _=&mut revalidate=>{
                    let now = crate::now_ms();
                    let result = match auth.authenticate(&request).await {
                        crate::AuthOutcome::Identity(i) if i.credential.id == grant.token_id => Ok(CredentialLookup::Active(Box::new(i.stored()))),
                        crate::AuthOutcome::Reject(reason) if reason == "revoked" => Ok(CredentialLookup::Revoked),
                        crate::AuthOutcome::Unavailable(reason) => Err(scp_relay_store::StoreError::Backend(reason)),
                        _ => Ok(CredentialLookup::Invalid),
                    };
                    let retry = account.lock().await.revalidated(&socket_id, result, now).await;
                    if handle.close.borrow().is_some() { break; }
                    let delay = limits::revalidate_delay(revalidate_ms, retry);
                    let now = tokio::time::Instant::now();
                    revalidate.as_mut().reset(now.checked_add(delay).unwrap_or(now + Duration::from_secs(1 << 30)));
                },
                Some(joined) = requests.tasks.join_next_with_id(), if !requests.tasks.is_empty() => {
                    requests.joined(joined, &handle);
                },
                incoming = stream.next(), if receive => match incoming {
                    Some(Ok(Message::Text(text)))=>{
                        if text.len()>frame_bytes {handle.frame_too_large(frame_bytes);break;}
                        let body = match serde_json::from_str::<Value>(&text) {
                            Ok(body) => body,
                            Err(_) => {handle.send(unparsable(&text).to_string());continue;}
                        };
                        let poll = long_poll(&body);
                        let read = self.objectives.socket_read(&body);
                        requests.reap(&handle);
                        if poll && requests.full() {
                            handle.close(1013, "too many pending requests");
                            break;
                        }
                        if (poll || read) && (!read || ready) && !requests.full() {
                            let request_id = body.get("id").cloned();
                            let abortable = poll && !string(&body, "method").starts_with("obj_");
                            let replied = Arc::new(AtomicBool::new(false));
                            let sent_reply = replied.clone();
                            let hub = self.clone();
                            let account = account.clone();
                            let id = socket_id.clone();
                            let output = handle.clone();
                            let task = requests.tasks.spawn(async move {
                                let response = hub.call(&account, &id, body, false).await;
                                if !response.is_null() && SocketRequest::reply(&output, read, &sent_reply, response.to_string()).await {
                                    hub.ack_response(&account, &id, &response).await;
                                }
                            });
                            requests.pending.insert(task.id(), SocketRequest {
                                poll, read, id: request_id, replied, abort: abortable.then_some(task),
                            });
                            continue;
                        }
                        let replay = string(&body, "method") == "subscribe";
                        let hello = string(&body, "method") == "hello";
                        let response=self.call(&account,&socket_id,body,false).await;
                        if hello {
                            let hub = account.lock().await;
                            let mut follow = hub.take_follow_ups(&socket_id);
                            if !response.is_null() {
                                follow.insert(0, response.to_string());
                            }
                            if !handle.send_many(follow) { break; }
                            ready = hub.connections.get(&socket_id).is_some_and(|c| !c.role.is_empty());
                        } else if !response.is_null() {
                            let sent = if replay || read { handle.send_wait(response.to_string()).await } else { handle.send(response.to_string()) };
                            if !sent { break; }
                            self.ack_response(&account, &socket_id, &response).await;
                        }
                    },
                    Some(Ok(Message::Binary(_)))=>{handle.send(json!({"jsonrpc":"2.0","id":null,"error":{"code":-32600,"message":"text frames required","data":{"code":"invalid_params"}}}).to_string());},
                    Some(Ok(Message::Close(_)))|None=>{peer_closed=true;handle.close(1000,"closed");break;},
                    Some(Err(error))=>{
                        read_failed=true;
                        if matches!(error, WebSocketError::Capacity(_)) {
                            handle.frame_too_large(frame_bytes);
                        } else {
                            handle.close(1002,"invalid frame");
                        }
                        break;
                    },
                    _=>{},
                }
            }
        }
        handle.close(1000, "closed");
        if tokio::time::timeout(self.close_left(), requests.finish(&handle))
            .await
            .is_err()
        {
            requests.tasks.abort_all();
        }
        let result = match writer_result {
            Some(result) => result,
            None => writer.await,
        };
        if let Ok(sink) = result
            && let Ok(mut socket) = sink.reunite(stream)
        {
            let _ = tokio::time::timeout(self.close_left(), async {
                if !read_failed && !peer_closed {
                    while let Some(incoming) = socket.next().await {
                        match incoming {
                            Ok(Message::Close(_)) => break,
                            Err(_) => {
                                read_failed = true;
                                break;
                            }
                            _ => {}
                        }
                    }
                }
                let _ = socket.flush().await;
                // A capacity error fuses the WebSocket stream with unread payload bytes.
                let transport = socket.get_mut();
                let _ = transport.shutdown().await;
                if read_failed {
                    let mut buffer = [0; 8192];
                    while let Ok(n) = transport.read(&mut buffer).await {
                        if n == 0 {
                            break;
                        }
                    }
                }
            })
            .await;
        }
        account.lock().await.closed(&socket_id, false).await;
    }
}

#[cfg(test)]
mod transport_tests {
    use super::*;
    #[test]
    fn full_queue_closes_slow_socket() {
        let (texts, _receiver) = mpsc::channel(32);
        let (close, reason) = watch::channel(None);
        let socket = SocketHandle { texts, close };
        for _ in 0..32 {
            assert!(socket.send("frame".into()));
        }
        assert!(!socket.send("overflow".into()));
        assert_eq!(reason.borrow().as_ref().map(|c| c.code), Some(1013));
        assert!(!socket.send("closed".into()));
    }
}

#[cfg(test)]
#[path = "hub/tests.rs"]
mod tests;

#[cfg(test)]
#[path = "hub/parts_tests.rs"]
mod parts_tests;

#[cfg(test)]
#[path = "hub/obj_tests.rs"]
mod obj_tests;
