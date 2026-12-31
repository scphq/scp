//! The stdio MCP server: newline-delimited JSON-RPC 2.0 to the client, one broker connection behind it.

use crate::agent_code::{own_title, title_note};
pub use crate::client::Connect;
use crate::client::{CallError, Client, RETIRED_CLOSE, SearchSurface, is_broker_read};
use crate::identity::{hello_with_process_key, resolve_code_claim};
use crate::inbox::{SessionInbox, send_to_session_inbox};
use crate::render::{
    INSTRUCTIONS, PREAMBLE, delivery_text, list_of, pending_receipt, reach_lines,
    receipt_lines_with_notes, short_id, strings, widen_text, wrap_message, wrap_peek,
};
use crate::tools::{
    MCP_PROTOCOLS, ToolInputError, ToolResult, agent_search_text, ask_text, bool_arg, delivered,
    get, group_text, held_text, js, js_trim, list_line, one_of, peek_turns, publish_text, quote,
    recipients, redacted_text, required, scope_text, seconds, seen_text, selectors, sent_content,
    shown_rows, status_line, str_arg, text, tool_names, tools_json, topic_text, truthy, whole,
};
use crate::{Claim, LocalFuture, Membership};
use scp_core::protocol::{CLI_NAME, LIMITS, STATUS_STATES};
use serde_json::{Map, Value, json};
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::rc::{Rc, Weak};
use std::time::Duration;
use tokio::io::AsyncReadExt;
use tokio::sync::{OnceCell, watch};

/// what relay_spawn asks for: `swarm spawn --bg` of `command`, acting as `as_`
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SpawnRequest {
    pub command: Vec<String>,
    pub as_: String,
    pub harness: Option<String>,
    pub name: Option<String>,
    pub title: Option<String>,
    pub no_push: bool,
    pub handback_bytes: Option<u64>,
    /// absolute and existing
    pub cwd: Option<PathBuf>,
}

impl SpawnRequest {
    /// the request as the reference server hands it to its spawn
    pub fn to_json(&self) -> Value {
        let mut out = Map::new();
        out.insert("command".into(), json!(self.command));
        out.insert("as".into(), json!(self.as_));
        let mut put = |key: &str, value: Option<Value>| {
            if let Some(value) = value {
                out.insert(key.into(), value);
            }
        };
        put("harness", self.harness.clone().map(Value::String));
        put("name", self.name.clone().map(Value::String));
        put("title", self.title.clone().map(Value::String));
        put("no_push", self.no_push.then_some(Value::Bool(true)));
        put("handback_bytes", self.handback_bytes.map(|b| json!(b)));
        put(
            "cwd",
            self.cwd
                .as_ref()
                .map(|c| Value::String(c.display().to_string())),
        );
        Value::Object(out)
    }
}

/// a started worker
#[derive(Debug, Clone, PartialEq)]
pub struct Spawned {
    pub name: String,
    pub pid: u32,
}

pub type SpawnFn = Rc<dyn Fn(SpawnRequest) -> LocalFuture<'static, Result<Spawned, String>>>;
pub type MembershipFn = Rc<dyn Fn(&str) -> Membership>;
pub type ThreadClaimFn = Rc<dyn Fn(&Map<String, Value>) -> Option<Claim>>;
pub type BoundFn = Rc<dyn Fn(&Claim)>;

pub struct Options {
    /// a fresh connection to the broker (starting it if needed)
    pub connect: Connect,
    /// separate observation connection for a code-mode claim
    pub observer: Option<Connect>,
    /// the agent endpoint this shim claims
    pub claim: Claim,
    pub membership: Option<MembershipFn>,
    /// the claim for the thread a tools/call's `_meta` names; the first such call binds the shim for good
    pub thread_claim: Option<ThreadClaimFn>,
    pub defer_claim: bool,
    pub bound: Option<BoundFn>,
    pub env: HashMap<String, String>,
    pub channels: bool,
    pub launched_with_channels: bool,
    pub session_inbox: Option<SessionInbox>,
    pub wake: Option<String>,
    pub version: Option<String>,
    pub spawn: Option<SpawnFn>,
    /// diagnostics, never stdout
    pub log: Rc<dyn Fn(&str)>,
    pub heartbeat_ms: u64,
}

const MAX_INPUT_LINE: usize = 4 * 1024 * 1024;
const DELIVERED_KEEP: usize = 500;
const ASK_WAIT_DEFAULT_S: u64 = 30;
const RETRY_MAX_MS: u64 = 300_000;
const SESSION_INBOX_TIMEOUT: Duration = Duration::from_secs(5);

/// the channel poll's pause after its `failures`-th failure in a row: a refusal (a refused claim or grant) doubles up to five minutes; a
/// stopping broker's refusal is a lost connection
pub fn channel_retry_ms(error: &CallError, failures: u32) -> u64 {
    match error {
        CallError::Io(_) => 1000,
        _ if error.is_broker_stopping() => 1000,
        CallError::Relay { code, .. } if code != "unauthorized" => 5000,
        CallError::Relay { .. } => (5000u64 << failures.min(16)).min(RETRY_MAX_MS),
    }
}

/// keys in insertion order, the oldest dropped past `keep`
struct Recent<V> {
    map: HashMap<String, (V, u64)>,
    order: VecDeque<(String, u64)>,
    next: u64,
    keep: usize,
}

impl<V> Recent<V> {
    fn new(keep: usize) -> Self {
        Recent {
            map: HashMap::new(),
            order: VecDeque::new(),
            next: 0,
            keep,
        }
    }

    fn get(&self, key: &str) -> Option<&V> {
        self.map.get(key).map(|(value, _)| value)
    }

    /// sets `key` as the newest entry
    fn set(&mut self, key: String, value: V) {
        self.next += 1;
        self.order.push_back((key.clone(), self.next));
        self.map.insert(key, (value, self.next));
        while self.map.len() > self.keep {
            let Some((oldest, at)) = self.order.pop_front() else {
                break;
            };
            if self.map.get(&oldest).is_some_and(|(_, set)| *set == at) {
                self.map.remove(&oldest);
            }
        }
        if self.order.len() > 4 * self.keep + 64 {
            let map = &self.map;
            self.order
                .retain(|(key, at)| map.get(key).is_some_and(|(_, set)| set == at));
        }
    }

    fn remove(&mut self, key: &str) {
        self.map.remove(key);
    }
}

#[derive(Clone)]
struct Origin {
    from: Option<Value>,
    thread: Option<Value>,
}

enum ToolError {
    Input(String),
    Call(CallError),
}

impl From<ToolInputError> for ToolError {
    fn from(error: ToolInputError) -> Self {
        ToolError::Input(error.0)
    }
}

impl From<CallError> for ToolError {
    fn from(error: CallError) -> Self {
        ToolError::Call(error)
    }
}

type Tool = Result<ToolResult, ToolError>;
type Opening = watch::Receiver<Option<Result<Rc<Client>, CallError>>>;

enum Source {
    Tool,
    Background,
}

fn input<T>(message: impl Into<String>) -> Result<T, ToolError> {
    Err(ToolError::Input(message.into()))
}

fn put(map: &mut Map<String, Value>, key: &str, value: Option<Value>) {
    if let Some(value) = value {
        map.insert(key.into(), value);
    }
}

fn client_id() -> String {
    let mut bytes: [u8; 16] = rand::random();
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let hex = hex::encode(bytes);
    format!(
        "mcp_{}-{}-{}-{}-{}",
        &hex[..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..]
    )
}

fn is_directory(path: &str) -> bool {
    std::fs::metadata(path).is_ok_and(|meta| meta.is_dir())
}

/// relay_spawn's arguments as a spawn request, all but who spawns and its harness
fn spawn_request(args: &Map<String, Value>) -> Result<SpawnRequest, ToolError> {
    if args.contains_key("command") == args.contains_key("harness") {
        return input("give command (the harness command as argv) or harness and task");
    }
    let command = if let Some(words) = args.get("command") {
        let words: Option<Vec<String>> = match words {
            Value::Array(list) if !list.is_empty() => list
                .iter()
                .map(|w| w.as_str().map(str::to_string))
                .collect(),
            _ => None,
        };
        let Some(words) =
            words.filter(|w| w.first().is_some_and(|first| !js_trim(first).is_empty()))
        else {
            return input(
                "command must be the harness command as a list of words, e.g. [\"codex\", \"exec\", \"<task>\"]",
            );
        };
        if args.contains_key("task") || args.contains_key("model") {
            return input("task and model go with harness; with command, put them in it");
        }
        words
    } else {
        let harness = one_of(args, "harness", &["claude", "codex"])?;
        let model = str_arg(args, "model", false)?;
        let mut command: Vec<String> = if harness == "claude" {
            vec!["claude".into(), "-p".into()]
        } else {
            vec!["codex".into(), "exec".into()]
        };
        command.push(required(args, "task")?);
        if let Some(model) = model.filter(|m| !m.is_empty()) {
            command.extend(["--model".to_string(), model]);
        }
        command
    };
    let bytes = match args.get("handback_bytes") {
        None => None,
        Some(value) => match value.as_f64() {
            Some(b) if b.fract() == 0.0 && (1.0..=LIMITS.handback_bytes as f64).contains(&b) => {
                Some(b as u64)
            }
            _ => {
                return input(format!(
                    "handback_bytes must be whole bytes, 1 to {}",
                    LIMITS.handback_bytes
                ));
            }
        },
    };
    let name = if args.contains_key("name") {
        Some(required(args, "name")?)
    } else {
        None
    };
    let title = str_arg(args, "title", false)?;
    let no_push = bool_arg(args, "no_push")?;
    let cwd = str_arg(args, "cwd", false)?;
    if let Some(cwd) = &cwd {
        if !Path::new(cwd).is_absolute() {
            return input("cwd must be an absolute path");
        }
        if !is_directory(cwd) {
            return input(format!("cwd {cwd} is not an existing directory"));
        }
    }
    Ok(SpawnRequest {
        command,
        name: name.filter(|n| !n.is_empty()),
        title,
        no_push: no_push == Some(true),
        handback_bytes: bytes,
        cwd: cwd.map(PathBuf::from),
        ..SpawnRequest::default()
    })
}

fn capped(wait: Option<&Value>) -> bool {
    wait.and_then(Value::as_f64)
        .is_some_and(|w| w > LIMITS.wait_max_s as f64)
}

fn nullish_or_empty(value: Option<&Value>) -> String {
    match value {
        None | Some(Value::Null) => String::new(),
        other => js(other),
    }
}

/// a JSON-RPC response line, its keys in the reference server's order
fn response(id: &Value, result: &str) -> String {
    format!("{{\"jsonrpc\":\"2.0\",\"id\":{id},\"result\":{result}}}\n")
}

fn error_line(id: &Value, code: i64, message: &str) -> String {
    format!(
        "{{\"jsonrpc\":\"2.0\",\"id\":{id},\"error\":{{\"code\":{code},\"message\":{}}}}}\n",
        Value::String(message.into())
    )
}

struct Wake {
    /// A new allocation on each change distinguishes a late reply even if the value changes back.
    via: Rc<str>,
    pending: Weak<Client>,
    advertised: Weak<Client>,
}

struct Shim {
    options: Options,
    output: Rc<dyn Fn(&str)>,
    spawns: bool,
    home: Option<String>,
    sent: RefCell<Recent<Origin>>,
    client: RefCell<Option<Rc<Client>>>,
    connecting: RefCell<Option<Opening>>,
    token: RefCell<Option<String>>,
    me: RefCell<Option<Value>>,
    /// what the broker said it serves in its last hello
    served: RefCell<Vec<String>>,
    report: RefCell<Option<Rc<OnceCell<()>>>>,
    announced: Cell<bool>,
    initialized: Cell<bool>,
    channel_client: Cell<bool>,
    inbox: RefCell<Option<SessionInbox>>,
    stopped: Cell<bool>,
    channel_pushed: RefCell<Recent<()>>,
    channel_loop: Cell<bool>,
    wake: RefCell<Option<Wake>>,
    bound: RefCell<Option<Claim>>,
    settling: tokio::sync::Mutex<()>,
    rebound: Cell<bool>,
    in_flight: watch::Sender<usize>,
    /// this server's own id, which its hellos carry so a newer server of the session supersedes it; none for an exact claim, which names
    /// its endpoint itself, nor for a deferred or thread-bound shim, several of which may serve one thread at once
    instance: Option<String>,
    /// why this server stopped for good: a newer server of its session took its endpoint over
    retired: RefCell<Option<String>>,
}

impl Shim {
    fn log(&self, line: &str) {
        (self.options.log)(line);
    }

    fn write(&self, line: &str) {
        if !self.stopped.get() {
            (self.output)(line);
        }
    }

    fn remember(&self, message: &Value) {
        let id = js(get(message, "id"));
        let origin = Origin {
            from: get(message, "from")
                .and_then(|f| get(f, "address"))
                .cloned(),
            thread: get(message, "thread").cloned(),
        };
        let mut sent = self.sent.borrow_mut();
        sent.remove(&id);
        sent.set(id, origin);
    }

    /// the bound claim as the session's membership names it; a session off the relay, or a deferred shim not yet bound, is refused
    fn session_claim(&self) -> Result<Claim, CallError> {
        let Some(bound) = self.bound.borrow().clone() else {
            return Err(CallError::relay(
                "unavailable",
                "no thread is bound to this shim yet",
            ));
        };
        let Some(membership) = &self.options.membership else {
            return Ok(bound);
        };
        match membership(&nullish_or_empty(bound.get("session"))) {
            Membership::Dark(why) => Err(CallError::relay("unavailable", why)),
            Membership::Joined(Some(handle)) if !handle.is_empty() => {
                let mut claim = bound;
                self.set_joined_handle(&mut claim, handle);
                Ok(claim)
            }
            Membership::Joined(_) => Ok(bound),
        }
    }

    fn set_joined_handle(&self, claim: &mut Claim, handle: String) {
        claim.insert("handle".into(), Value::String(handle));
        if self.options.observer.is_some() {
            claim.remove("derived");
        }
    }

    /// a deferred shim's first tools/call binds it for good; a later call naming another session keeps the binding
    fn bind(&self, claim: Claim) {
        if let Some(bound) = self.bound.borrow().as_ref() {
            if bound.get("session") != claim.get("session") && !self.rebound.get() {
                self.rebound.set(true);
                self.log(&format!(
                    "{CLI_NAME} mcp: a tool call named session {}; this shim stays bound to {}",
                    nullish_or_empty(claim.get("session")),
                    nullish_or_empty(bound.get("session"))
                ));
            }
            return;
        }
        *self.bound.borrow_mut() = Some(claim.clone());
        if let Some(bound) = &self.options.bound {
            bound(&claim);
        }
    }

    /// Startup and relay_join can race for the first observation.
    async fn settle(&self, claim: &mut Claim) -> Result<(), CallError> {
        let Some(observer) = &self.options.observer else {
            return Ok(());
        };
        if claim.contains_key("handle") {
            return Ok(());
        }
        let _guard = self.settling.lock().await;
        if let Some(bound) = self.bound.borrow().as_ref()
            && bound.contains_key("handle")
        {
            *claim = bound.clone();
            return Ok(());
        }
        resolve_code_claim(claim, observer, &self.options.env).await?;
        *self.bound.borrow_mut() = Some(claim.clone());
        Ok(())
    }

    fn cwd_of(claim: &Claim) -> Map<String, Value> {
        let mut fields = Map::new();
        put(&mut fields, "cwd", claim.get("cwd").cloned());
        fields
    }

    /// a newer server of this session took the endpoint over: this one makes no more broker calls, and its tools say so
    fn retire(&self, endpoint: Option<&str>) {
        if self.retired.borrow().is_some() {
            return;
        }
        let why = format!(
            "a newer relay MCP server of this session took {} over: this one is retired and makes no relay calls, so use the relay tools of the session's current server",
            endpoint.filter(|e| !e.is_empty()).unwrap_or("its endpoint")
        );
        self.log(&format!("{CLI_NAME} mcp: {why}"));
        *self.retired.borrow_mut() = Some(why);
        if let Some(client) = self.client.borrow_mut().take() {
            client.close();
        }
    }

    fn superseded(&self) -> Option<CallError> {
        self.retired
            .borrow()
            .clone()
            .map(|why| CallError::relay("superseded", why))
    }

    /// marks the server retired when `error` is the broker's refusal of a superseded server
    fn refused(&self, error: CallError) -> CallError {
        if matches!(&error, CallError::Relay { code, .. } if code == "superseded") {
            self.retire(None);
            return self.superseded().unwrap_or(error);
        }
        error
    }

    /// a claim's hello; a wake ticket is good once, so the shim drops it once a claim took it or the broker refused it. A stopping
    /// broker's refusal is a lost connection: the ticket stays for the next one
    async fn claim_hello(&self, next: &Client, claim: &Claim) -> Result<Value, CallError> {
        let hello = |claim: Claim| {
            let mut fields = Map::new();
            fields.insert("claim".into(), Value::Object(claim.clone()));
            put(
                &mut fields,
                "instance",
                self.instance.clone().map(Value::String),
            );
            fields.extend(Self::cwd_of(&claim));
            hello_with_process_key(fields, move |fields| next.hello(fields))
        };
        if !claim.contains_key("ticket") {
            return hello(claim.clone()).await;
        }
        let mut plain = claim.clone();
        plain.remove("ticket");
        let spend = || {
            if let Some(bound) = self.bound.borrow_mut().as_mut() {
                bound.remove("ticket");
            }
        };
        match hello(claim.clone()).await {
            Ok(result) => {
                spend();
                return Ok(result);
            }
            Err(error) if error.is_broker_stopping() => return Err(error),
            Err(CallError::Relay { code, message, .. }) if code == "unauthorized" => {
                self.log(&format!(
                    "{CLI_NAME} mcp: the wake ticket was refused ({message}); claiming without it"
                ));
            }
            Err(error) => return Err(error),
        }
        spend();
        if self.options.observer.is_some() && plain.get("derived") == Some(&Value::Bool(true)) {
            plain.remove("handle");
            *self.bound.borrow_mut() = Some(plain.clone());
            self.settle(&mut plain).await?;
        }
        hello(plain).await
    }

    async fn open(self: &Rc<Self>) -> Result<Rc<Client>, CallError> {
        if let Some(error) = self.superseded() {
            return Err(error);
        }
        let mut claim = self.session_claim()?;
        let next = Rc::new((self.options.connect)().await?);
        let mut notes = next.notifications();
        let weak = Rc::downgrade(self);
        tokio::task::spawn_local(async move {
            while let Some(line) = notes.recv().await {
                let Ok(note) = serde_json::from_slice::<Value>(&line) else {
                    continue;
                };
                if get(&note, "method").and_then(Value::as_str) == Some("superseded")
                    && let Some(shim) = weak.upgrade()
                {
                    let endpoint = get(&note, "params")
                        .and_then(|p| get(p, "endpoint"))
                        .and_then(Value::as_str);
                    shim.retire(endpoint);
                }
            }
        });
        let opened: Result<(), CallError> = async {
            let mut hello = None;
            let token = self.token.borrow().clone();
            if let Some(token) = token {
                let mut fields = Map::new();
                fields.insert("resume".into(), Value::String(token));
                for key in ["session", "process", "process_key"] {
                    put(
                        &mut fields,
                        key,
                        claim.get(key).filter(|v| v.is_string()).cloned(),
                    );
                }
                if let Some(instance) = &self.instance {
                    fields.insert("instance".into(), Value::String(instance.clone()));
                    put(
                        &mut fields,
                        "harness_session",
                        claim.get("harness_session").cloned(),
                    );
                }
                fields.extend(Self::cwd_of(&claim));
                match hello_with_process_key(fields, |fields| next.hello(fields)).await {
                    Ok(result) => hello = Some(result),
                    Err(CallError::Relay { code, .. }) if code == "superseded" => {
                        return Err(CallError::relay("superseded", ""));
                    }
                    Err(error) if error.is_relay() && !error.is_broker_stopping() => {}
                    Err(error) => return Err(error),
                }
            }
            let hello = match hello {
                Some(hello) => hello,
                None => {
                    self.settle(&mut claim).await?;
                    self.claim_hello(&next, &claim).await?
                }
            };
            if let Some(token) = get(&hello, "token").filter(|t| truthy(Some(t))) {
                *self.token.borrow_mut() = Some(js(Some(token)));
            }
            *self.me.borrow_mut() = get(&hello, "endpoint").filter(|e| !e.is_null()).cloned();
            *self.served.borrow_mut() = get(&hello, "capabilities")
                .and_then(Value::as_array)
                .map(|list| {
                    list.iter()
                        .filter_map(Value::as_str)
                        .map(str::to_owned)
                        .collect()
                })
                .unwrap_or_default();
            if !self.announced.get() {
                if self.options.observer.is_some()
                    && !self.stopped.get()
                    && self.superseded().is_none()
                    && let Some(bound) = &self.options.bound
                    && let Some(address) = hello["endpoint"]["address"].as_str()
                    && let Some((_, handle)) = address.rsplit_once('/')
                {
                    claim.insert("handle".into(), Value::from(handle));
                    bound(&claim);
                }
                next.request("status", json!({ "state": "working" }))
                    .await?;
                self.announced.set(true);
            }
            Ok(())
        }
        .await;
        if let Err(error) = opened {
            next.close();
            return Err(self.refused(error));
        }
        if let Some(error) = self.superseded() {
            next.close();
            return Err(error);
        }
        if self.stopped.get() {
            next.close();
            return Err(CallError::Io("the relay MCP shim is stopping".into()));
        }
        *self.report.borrow_mut() = self
            .served
            .borrow()
            .iter()
            .any(|c| c == "first_tool_call")
            .then(|| Rc::new(OnceCell::new()));
        *self.client.borrow_mut() = Some(next.clone());
        self.advertise();
        Ok(next)
    }

    fn current(&self, client: &Rc<Client>) -> bool {
        self.client
            .borrow()
            .as_ref()
            .is_some_and(|c| Rc::ptr_eq(c, client))
    }

    /// A failed wake is retried by the next call, never by its own completion.
    fn advertise(self: &Rc<Self>) {
        let Some(client) = self.client.borrow().clone() else {
            return;
        };
        let mut state = self.wake.borrow_mut();
        let Some(wake) = state.as_mut() else {
            return;
        };
        let connection = Rc::downgrade(&client);
        if wake.pending.ptr_eq(&connection) || wake.advertised.ptr_eq(&connection) {
            return;
        }
        wake.pending = connection.clone();
        let via = wake.via.clone();
        let reply = client.request_line("wake", json!({ "via": via.as_ref() }));
        let weak = Rc::downgrade(self);
        tokio::task::spawn_local(async move {
            let success = reply.await.is_ok();
            let Some(shim) = weak.upgrade() else {
                return;
            };
            let mut state = shim.wake.borrow_mut();
            if let Some(wake) = state.as_mut()
                && Rc::ptr_eq(&wake.via, &via)
                && wake.pending.ptr_eq(&connection)
            {
                wake.pending = Weak::new();
                if success && connection.upgrade().is_some_and(|c| shim.current(&c)) {
                    wake.advertised = connection;
                }
            }
        });
    }

    async fn ensure(self: &Rc<Self>) -> Result<Rc<Client>, CallError> {
        if let Some(error) = self.superseded() {
            return Err(error);
        }
        if let Some(client) = self.client.borrow().clone()
            && !client.closed()
        {
            self.advertise();
            return Ok(client);
        }
        let existing = self.connecting.borrow().clone();
        let mut opening = match existing {
            Some(opening) => opening,
            None => {
                let (tx, rx) = watch::channel(None);
                *self.connecting.borrow_mut() = Some(rx.clone());
                let shim = self.clone();
                tokio::task::spawn_local(async move {
                    let opened = shim.open().await;
                    shim.connecting.borrow_mut().take();
                    let _ = tx.send(Some(opened));
                });
                rx
            }
        };
        let opened = opening
            .wait_for(Option::is_some)
            .await
            .ok()
            .and_then(|value| value.clone());
        opened.unwrap_or_else(|| Err(CallError::Io("the relay MCP shim is stopping".into())))
    }

    async fn request(
        &self,
        client: &Rc<Client>,
        method: &str,
        params: Value,
    ) -> Result<Value, CallError> {
        let result = client.request(method, params).await?;
        if method == "whoami" && self.current(client) {
            *self.me.borrow_mut() = Some(result.clone());
        }
        Ok(result)
    }

    fn disconnect(&self, first: Rc<Client>, error: &CallError) {
        let refused = error.is_broker_stopping();
        if !self.current(&first) || (error.is_relay() && !refused) {
            return;
        }
        self.client.borrow_mut().take();
        if refused {
            tokio::task::spawn_local(async move {
                tokio::time::sleep(RETIRED_CLOSE).await;
                first.close();
            });
        } else {
            first.close();
        }
    }

    async fn report_tool_call(&self, client: &Rc<Client>) {
        if !self.current(client) {
            return;
        }
        let Some(report) = self.report.borrow().clone() else {
            return;
        };
        report
            .get_or_init(|| async {
                let reply = client.request("first_tool_call", json!({}));
                let _ = tokio::time::timeout(Duration::from_secs(1), reply).await;
            })
            .await;
    }

    async fn call(self: &Rc<Self>, method: &str, params: Value) -> Result<Value, CallError> {
        self.dispatch(method, params, Source::Tool).await
    }

    async fn dispatch(
        self: &Rc<Self>,
        method: &str,
        params: Value,
        source: Source,
    ) -> Result<Value, CallError> {
        let mut current = self.ensure().await?;
        let endpoint = || {
            self.me
                .borrow()
                .as_ref()
                .and_then(|me| me.get("id").cloned())
        };
        let id = endpoint();
        let mut retried = false;
        loop {
            if matches!(source, Source::Tool) {
                self.report_tool_call(&current).await;
            }
            // A close during the report leaves even a non-replayable write unsent.
            if !current.closed() || retried || self.stopped.get() {
                let error = match self.request(&current, method, params.clone()).await {
                    Ok(result) => return Ok(result),
                    Err(error) => error,
                };
                self.disconnect(current, &error);
                let last = retried || self.stopped.get();
                error.check_replay(method, &params, last)?;
                if last {
                    return Err(error);
                }
            }
            current = self.ensure().await?;
            if endpoint() != id && !is_broker_read(method, &params) {
                return Err(CallError::Io(format!(
                    "the relay endpoint changed while reconnecting for {method}"
                )));
            }
            retried = true;
        }
    }

    async fn heartbeat(self: Rc<Self>) {
        let _ = self.dispatch("whoami", json!({}), Source::Background).await;
    }

    fn me_view(&self) -> Option<Value> {
        self.me.borrow().clone()
    }

    async fn tool(self: &Rc<Self>, name: &str, args: &Map<String, Value>) -> Tool {
        match name {
            "relay_whoami" => {
                let view = self.call("whoami", json!({})).await?;
                let labels: Vec<String> = get(&view, "labels")
                    .and_then(Value::as_object)
                    .map(|labels| {
                        labels
                            .iter()
                            .map(|(k, v)| format!("{k}={}", js(Some(v))))
                            .collect()
                    })
                    .unwrap_or_default();
                let mut lines = vec![
                    format!("address: {}", js(get(&view, "address"))),
                    format!("harness: {}", nullish_or(get(&view, "harness"), "unknown")),
                    format!("title: {}", own_title(&view)),
                    format!(
                        "labels: {}",
                        if labels.is_empty() {
                            "none".into()
                        } else {
                            labels.join(",")
                        }
                    ),
                ];
                if let Some(peek) = get(&view, "peek") {
                    let by = list_of(get(&view, "peeked_by"));
                    lines.push(format!("peek: {}", nullish_or(Some(peek), "off")));
                    lines.push(format!(
                        "peeked by: {}",
                        if by.is_empty() {
                            "nobody".into()
                        } else {
                            by.iter().map(seen_text).collect::<Vec<_>>().join(", ")
                        }
                    ));
                }
                if let Some(pending) = get(&view, "link_pending").filter(|p| truthy(Some(p))) {
                    lines.push(format!(
                        "parent: none yet, not linked under {} ({}: {}); tried again as other machines' endpoints arrive",
                        js(get(pending, "under")),
                        js(get(pending, "code")),
                        js(get(pending, "message"))
                    ));
                }
                Ok(text(&lines.join("\n"), false))
            }
            "relay_list" => {
                if bool_arg(args, "contacts")? == Some(true) {
                    if args.contains_key("query") {
                        return input("query cannot be combined with contacts");
                    }
                    let listed = self.call("list", json!({ "contacts": true })).await?;
                    let contacts = list_of(get(&listed, "contacts"));
                    if contacts.is_empty() {
                        return Ok(text("no endpoints of contacts", false));
                    }
                    let mut lines = vec![format!(
                        "{} endpoint{} of other accounts:",
                        contacts.len(),
                        if contacts.len() == 1 { "" } else { "s" }
                    )];
                    for e in contacts {
                        lines.push(format!(
                            "{}  {}  {}",
                            js(get(e, "address")),
                            nullish_or(get(e, "harness"), "unknown"),
                            js(get(e, "presence"))
                        ));
                    }
                    return Ok(text(&lines.join("\n"), false));
                }
                let all = bool_arg(args, "all")? == Some(true);
                let historic = bool_arg(args, "historic")? == Some(true);
                self.call("whoami", json!({})).await?;
                if let Some(query) = args.get("query") {
                    let params = json!({
                        "kind": "agent", "query": query, "all": all, "historic": historic
                    });
                    let listed = self.call("list", params).await?;
                    let matches = agent_search_text(
                        &listed,
                        self.me_view().as_ref(),
                        self.home.as_deref(),
                        SearchSurface::Mcp,
                    );
                    return Ok(text(&matches, false));
                }
                let listed = self
                    .call("list", json!({ "all": all, "historic": true }))
                    .await?;
                let agents: Vec<Value> = list_of(get(&listed, "endpoints"))
                    .iter()
                    .filter(|e| get(e, "kind").and_then(Value::as_str) == Some("agent"))
                    .cloned()
                    .collect();
                let (agents, hidden) = shown_rows(&agents, all, historic, false);
                if agents.is_empty() {
                    let mut lines = vec!["no agents on the relay".to_string()];
                    lines.extend(hidden);
                    return Ok(text(&lines.join("\n"), false));
                }
                let me = self.me_view();
                let mut lines = vec![format!(
                    "{} agent{} (quoted titles, notes and directories are written by the agents themselves):",
                    agents.len(),
                    if agents.len() == 1 { "" } else { "s" }
                )];
                lines.extend(
                    agents
                        .iter()
                        .map(|e| list_line(e, me.as_ref(), self.home.as_deref())),
                );
                lines.extend(hidden);
                Ok(text(&lines.join("\n"), false))
            }
            "relay_send" => {
                let mut params = Map::new();
                params.insert("to".into(), recipients(args)?);
                params.insert("body".into(), Value::String(required(args, "body")?));
                if args.contains_key("thread") {
                    put(
                        &mut params,
                        "thread",
                        str_arg(args, "thread", false)?.map(Value::String),
                    );
                }
                if bool_arg(args, "private")? == Some(true) {
                    params.insert("data_class".into(), "private".into());
                }
                if bool_arg(args, "live")? == Some(true) {
                    params.insert("live".into(), Value::Bool(true));
                }
                params.insert("client_id".into(), Value::String(client_id()));
                let result = self.call("send", Value::Object(params)).await?;
                if let Some(held) = get(&result, "held").filter(|h| truthy(Some(h))) {
                    return Ok(text(&held_text(held), false));
                }
                let deliveries = list_of(get(&result, "deliveries"));
                let mut lines = reach_lines(deliveries, false);
                lines.extend(strings(get(&result, "warnings")));
                let to = deliveries
                    .iter()
                    .map(|d| {
                        if lines.is_empty() {
                            delivery_text(d)
                        } else {
                            nullish_or_empty(get(d, "address"))
                        }
                    })
                    .collect::<Vec<_>>()
                    .join(", ");
                let read = deliveries.iter().any(|d| {
                    matches!(
                        get(d, "state").and_then(Value::as_str),
                        Some("running" | "starting")
                    )
                });
                let id = js(get(&result, "id"));
                let mut all = vec![format!(
                    "sent {id} (thread {}) to {to}{}",
                    js(get(&result, "thread")),
                    redacted_text(get(&result, "redacted"))
                )];
                all.extend(lines);
                if read {
                    all.push(format!(
                        "relay_status with id {} shows when it is read",
                        short_id(&id)
                    ));
                }
                Ok(text(&all.join("\n"), false).with(sent_content(&result)))
            }
            "relay_spawn" => {
                let mut request = spawn_request(args)?;
                let Some(spawn) = self.options.spawn.clone() else {
                    return Err(CallError::relay("method_not_found", "no tool relay_spawn").into());
                };
                let view = self.call("whoami", json!({})).await?;
                let cwd = request.cwd.clone().or_else(|| {
                    get(&view, "cwd")
                        .and_then(Value::as_str)
                        .filter(|cwd| {
                            !cwd.is_empty() && Path::new(cwd).is_absolute() && is_directory(cwd)
                        })
                        .map(PathBuf::from)
                });
                request.as_ = js(get(&view, "address"));
                request.harness = get(&view, "harness")
                    .filter(|h| truthy(Some(h)))
                    .map(|h| js(Some(h)));
                request.cwd = cwd;
                match spawn(request).await {
                    Ok(started) => Ok(text(
                        &format!(
                            "{name} started (pid {pid}) and runs in the background: its messages and its handback reach you by themselves, after your tool calls or when you stop; steer it with relay_send to {name} (it gets the message after its next tool call or before it finishes)",
                            name = started.name,
                            pid = started.pid
                        ),
                        false,
                    )
                    .with(json!({ "name": started.name, "pid": started.pid }))),
                    Err(message) => Ok(text(&message, true)),
                }
            }
            "relay_status" => {
                let receipts = self
                    .call("receipts", json!({ "id": required(args, "id")? }))
                    .await?;
                let listed = if list_of(get(&receipts, "recipients"))
                    .iter()
                    .any(pending_receipt)
                {
                    self.call("list", json!({})).await.unwrap_or_default()
                } else {
                    Value::Null
                };
                let lines = receipt_lines_with_notes(&receipts, list_of(get(&listed, "endpoints")));
                let mut all = vec![format!("{}:", js(get(&receipts, "id")))];
                if lines.is_empty() {
                    all.push("no deliveries of it are kept any more".into());
                } else {
                    all.extend(lines);
                }
                let structured = Value::Object(receipts.as_object().cloned().unwrap_or_default());
                Ok(text(&all.join("\n"), false).with(structured))
            }
            "relay_reply" => {
                let mut id = required(args, "id")?;
                let body = required(args, "body")?;
                let mut original = self.sent.borrow().get(&id).cloned();
                if original.is_none() {
                    let found = self
                        .call("message", json!({ "id": id, "member": true }))
                        .await?;
                    if let Some(message) = get(&found, "message").filter(|m| truthy(Some(m))) {
                        self.remember(message);
                        id = js(get(message, "id"));
                    }
                    original = self.sent.borrow().get(&id).cloned();
                }
                let Some(original) = original else {
                    return input(format!(
                        "no message {id} was delivered to this session or is in its threads; use relay_send to write to an agent"
                    ));
                };
                let mut params = Map::new();
                put(&mut params, "to", original.from.clone());
                params.insert("body".into(), Value::String(body));
                params.insert("kind".into(), "reply".into());
                params.insert("reply_to".into(), Value::String(id.clone()));
                put(&mut params, "thread", original.thread.clone());
                params.insert("client_id".into(), Value::String(client_id()));
                let result = self.call("send", Value::Object(params)).await?;
                if let Some(held) = get(&result, "held").filter(|h| truthy(Some(h))) {
                    return Ok(text(&held_text(held), false));
                }
                let deliveries = list_of(get(&result, "deliveries"));
                let to = deliveries
                    .iter()
                    .map(|d| nullish_or_empty(get(d, "address")))
                    .collect::<Vec<_>>()
                    .join(", ");
                let mut lines = vec![format!(
                    "replied {} to {to}, answering {} from {} ({id}){}",
                    js(get(&result, "id")),
                    short_id(&id),
                    js(original.from.as_ref()),
                    redacted_text(get(&result, "redacted"))
                )];
                lines.extend(reach_lines(deliveries, true));
                Ok(text(&lines.join("\n"), false).with(sent_content(&result)))
            }
            "relay_inbox" => {
                let ack = bool_arg(args, "ack")?.unwrap_or(true);
                let result = self
                    .call("inbox", json!({ "wait_s": seconds(args, 0)? }))
                    .await?;
                let messages = list_of(get(&result, "messages"));
                if messages.is_empty() {
                    let cap = if capped(args.get("wait_s")) {
                        format!("; waited {} s (cap)", LIMITS.wait_max_s)
                    } else {
                        String::new()
                    };
                    return Ok(text(&format!("no unread messages{cap}"), false));
                }
                for message in messages {
                    self.remember(message);
                }
                if ack {
                    let seqs: Vec<Value> = messages
                        .iter()
                        .map(|m| get(m, "seq").cloned().unwrap_or(Value::Null))
                        .collect();
                    self.call("ack", json!({ "seqs": seqs })).await?;
                }
                Ok(text(&delivered(messages), false))
            }
            "relay_ask" => {
                let mut params = Map::new();
                params.insert("to".into(), Value::String(required(args, "to")?));
                params.insert("body".into(), Value::String(required(args, "body")?));
                params.insert("wait_s".into(), seconds(args, ASK_WAIT_DEFAULT_S)?);
                if bool_arg(args, "require_reply")? == Some(true) {
                    params.insert("require_reply".into(), Value::Bool(true));
                }
                params.insert("client_id".into(), Value::String(client_id()));
                let result = self.call("ask", Value::Object(params)).await?;
                if let Some(held) = get(&result, "held").filter(|h| truthy(Some(h))) {
                    return Ok(text(&held_text(held), false));
                }
                if let Some(reply) = get(&result, "reply").filter(|r| truthy(Some(r))) {
                    self.remember(reply);
                }
                let redacted = get(&result, "redacted").filter(|r| truthy(Some(r)));
                let head = match redacted {
                    Some(redacted) => format!(
                        "request {} delivered{}\n",
                        js(get(&result, "id")),
                        redacted_text(Some(redacted))
                    ),
                    None => String::new(),
                };
                Ok(text(&format!("{head}{}", ask_text(&result)), false))
            }
            "relay_ask_wait" => {
                let result = self
                    .call("ask_wait", json!({ "id": required(args, "id")?, "wait_s": seconds(args, ASK_WAIT_DEFAULT_S)? }))
                    .await?;
                if let Some(reply) = get(&result, "reply").filter(|r| truthy(Some(r))) {
                    self.remember(reply);
                }
                Ok(text(&ask_text(&result), false))
            }
            "relay_set_status" => {
                let state = required(args, "state")?;
                if !STATUS_STATES.iter().any(|s| s.as_str() == state) {
                    let all: Vec<&str> = STATUS_STATES.iter().map(|s| s.as_str()).collect();
                    return input(format!("state must be one of {}", all.join(", ")));
                }
                let note = str_arg(args, "note", false)?.unwrap_or_default();
                let view = self
                    .call("status", json!({ "state": state, "note": note }))
                    .await?;
                Ok(text(&status_text(&view), false))
            }
            "relay_set_now" => {
                let Some(Value::String(now)) = args.get("now") else {
                    return input("now must be a string");
                };
                let view = self.call("status", json!({ "note": now })).await?;
                Ok(text(&status_text(&view), false))
            }
            "relay_join" => {
                if self
                    .options
                    .env
                    .get("SCP_OBJ_CHAT")
                    .is_some_and(|chat| !chat.is_empty())
                {
                    return Err(
                        ToolInputError("a side chat's harness stays off the relay".into()).into(),
                    );
                }
                let name = str_arg(args, "name", false)?.filter(|n| !n.is_empty());
                let under = str_arg(args, "under", false)?.filter(|u| !u.is_empty());
                let current = self
                    .bound
                    .borrow()
                    .clone()
                    .unwrap_or_else(|| self.options.claim.clone());
                let mut claim = current.clone();
                if let Some(membership) = &self.options.membership
                    && let Membership::Joined(Some(handle)) =
                        membership(&nullish_or_empty(current.get("session")))
                    && !handle.is_empty()
                {
                    self.set_joined_handle(&mut claim, handle);
                }
                let next = (self.options.connect)().await?;
                if let Err(error) = self.settle(&mut claim).await {
                    next.close();
                    return Err(error.into());
                }
                let mut join = Map::new();
                put(&mut join, "handle", name.map(Value::String));
                put(&mut join, "under", under.map(Value::String));
                let mut fields = Map::new();
                fields.insert("transient".into(), Value::Bool(true));
                fields.insert("claim".into(), Value::Object(claim));
                fields.insert("join".into(), Value::Object(join));
                let joined = hello_with_process_key(fields, |fields| next.hello(fields)).await;
                next.close();
                let hello = joined?;
                *self.me.borrow_mut() = get(&hello, "endpoint").filter(|e| !e.is_null()).cloned();
                self.report_tool_call(&self.ensure().await?).await;
                let me = self.me_view();
                let me = me.as_ref();
                let parent = me
                    .and_then(|m| get(m, "parent"))
                    .filter(|p| truthy(Some(p)));
                Ok(text(
                    &format!(
                        "joined the relay as {}{}: peers can message you, and new messages reach you after your tool calls",
                        js(me.and_then(|m| get(m, "address"))),
                        parent.map_or(String::new(), |p| format!(" under {}", js(Some(p))))
                    ),
                    false,
                ))
            }
            "relay_link_accept" => {
                let result = self
                    .call("link_accept", json!({ "id": required(args, "id")? }))
                    .await?;
                let endpoint = get(&result, "endpoint");
                *self.me.borrow_mut() = endpoint.filter(|e| !e.is_null()).cloned();
                Ok(text(
                    &format!(
                        "{} now sits under {} as its worker",
                        js(endpoint.and_then(|e| get(e, "address"))),
                        js(get(&result, "parent"))
                    ),
                    false,
                ))
            }
            "relay_leave" => {
                let view = self.call("leave", json!({})).await?;
                if let Some(client) = self.client.borrow_mut().take() {
                    client.close();
                }
                self.token.borrow_mut().take();
                Ok(text(
                    &format!(
                        "{} left the relay: it shows offline and gets no new messages pushed; its mail is kept until relay_join",
                        js(get(&view, "address"))
                    ),
                    false,
                ))
            }
            "relay_set_title" => {
                let Some(Value::String(title)) = args.get("title") else {
                    return input("title must be a string");
                };
                let view = self.call("title", json!({ "text": title })).await?;
                let shown = match get(&view, "title").filter(|t| truthy(Some(t))) {
                    Some(title) => format!("title {}", quote(&js(Some(title)))),
                    None => "title cleared".into(),
                };
                Ok(text(
                    &format!("{}: {shown}", js(get(&view, "address"))),
                    false,
                ))
            }
            "relay_rules" => self.rules(args).await,
            "relay_group" => {
                let action = one_of(
                    args,
                    "action",
                    &["create", "add", "remove", "rules", "ls", "show", "drop"],
                )?;
                let mut params = Map::new();
                params.insert("action".into(), Value::String(action));
                put(
                    &mut params,
                    "name",
                    str_arg(args, "name", false)?.map(Value::String),
                );
                put(
                    &mut params,
                    "endpoint",
                    str_arg(args, "endpoint", false)?.map(Value::String),
                );
                for key in ["rules", "in", "out"] {
                    put(&mut params, key, selectors(args, key)?.map(|s| json!(s)));
                }
                let result = self.call("group", Value::Object(params)).await?;
                Ok(text(&group_text(&result), false))
            }
            "relay_objectives" => {
                let (method, params) = crate::objectives::obj_tool_call(args, &mut client_id)?;
                self.report_tool_call(&self.ensure().await?).await;
                if !self.served.borrow().iter().any(|c| c == "objectives") {
                    return Err(CallError::relay(
                        "unavailable",
                        "the relay broker serves no objectives: update it",
                    )
                    .into());
                }
                if method == "obj_wake"
                    && !self.served.borrow().iter().any(|c| c == "objectives.wake")
                {
                    return Err(CallError::relay(
                        "unavailable",
                        "the relay broker serves no wakes (objectives.wake)",
                    )
                    .into());
                }
                let result = crate::obj_client::with_objectives(
                    |method, params| async move { self.call(&method, params).await },
                    |client| async move { client.call_raw(method, params).await },
                )
                .await
                .map_err(crate::obj_client::call_error)?;
                let lines = crate::objectives::obj_lines(method, &result);
                let structured = Value::Object(result.as_object().cloned().unwrap_or_default());
                Ok(text(&lines.join("\n"), false).with(structured))
            }
            "relay_publish" => {
                let mut params = Map::new();
                params.insert("topic".into(), Value::String(required(args, "topic")?));
                params.insert("body".into(), Value::String(required(args, "body")?));
                put(
                    &mut params,
                    "thread",
                    str_arg(args, "thread", false)?.map(Value::String),
                );
                if bool_arg(args, "private")? == Some(true) {
                    params.insert("data_class".into(), "private".into());
                }
                params.insert("client_id".into(), Value::String(client_id()));
                let result = self.call("publish", Value::Object(params)).await?;
                Ok(text(&publish_text(&result).join("\n"), false))
            }
            "relay_subscribe" => {
                let action = if args.contains_key("action") {
                    one_of(
                        args,
                        "action",
                        &["subscribe", "unsubscribe", "mute", "unmute"],
                    )?
                } else {
                    "subscribe".into()
                };
                let mut params = Map::new();
                params.insert("topic".into(), Value::String(required(args, "topic")?));
                let replay = whole(args, "replay")?;
                if replay.is_some() && action != "subscribe" {
                    return Err(ToolInputError("replay goes only with subscribe".into()).into());
                }
                put(
                    &mut params,
                    "replay",
                    replay.map(|n| if n == 0 { json!(true) } else { json!(n) }),
                );
                let method = match action.as_str() {
                    "mute" | "unmute" => {
                        params.insert("muted".into(), Value::Bool(action == "mute"));
                        "mute"
                    }
                    other => other,
                };
                let result = self.call(method, Value::Object(params)).await?;
                Ok(text(&topic_text(method, &result).join("\n"), false))
            }
            "relay_topics" => {
                let action = if args.contains_key("action") {
                    one_of(args, "action", &["list", "create", "add", "open"])?
                } else {
                    "list".into()
                };
                let topic = str_arg(args, "topic", action != "list")?.map(Value::String);
                let restricted = bool_arg(args, "restricted")?
                    .map(|on| Value::from(if on { "restricted" } else { "subscribers" }));
                let publish = bool_arg(args, "publish")?.map(Value::Bool);
                let retain = whole(args, "retain")?.map(Value::from);
                let to = str_arg(args, "to", false)?.map(Value::String);
                let mut params = Map::new();
                put(&mut params, "topic", topic);
                let method = match action.as_str() {
                    "list" => "topics",
                    "add" => {
                        params.insert(
                            "endpoint".into(),
                            Value::String(required(args, "endpoint")?),
                        );
                        put(&mut params, "publish", publish);
                        "topic_add"
                    }
                    action => {
                        let create = action == "create";
                        put(&mut params, if create { "open" } else { "to" }, to);
                        put(&mut params, "publish", restricted);
                        put(&mut params, "retain", retain);
                        if create { "topic_create" } else { "topic_open" }
                    }
                };
                let result = self.call(method, Value::Object(params)).await?;
                Ok(text(&topic_text(method, &result).join("\n"), false))
            }
            "relay_peers" => {
                let all = bool_arg(args, "all")? == Some(true);
                let historic = bool_arg(args, "historic")? == Some(true);
                let listed = self
                    .call("peers", json!({ "all": all, "historic": true }))
                    .await?;
                let rows = list_of(get(&listed, "peers"));
                let (peers, hidden) = shown_rows(rows, all, historic, true);
                let mut lines: Vec<String> = if peers.is_empty() {
                    vec!["nobody you may message".into()]
                } else {
                    peers.iter().map(|p| peer_line(p)).collect()
                };
                lines.extend(hidden);
                Ok(text(&lines.join("\n"), false))
            }
            "relay_peek" => {
                if bool_arg(args, "who")? == Some(true) {
                    let params = if args.contains_key("endpoint") {
                        json!({ "endpoint": required(args, "endpoint")? })
                    } else {
                        json!({})
                    };
                    let result = self.call("peek_who", params).await?;
                    let seen = list_of(get(&result, "peeked_by"));
                    let shown = if seen.is_empty() {
                        "nobody peeked".to_string()
                    } else {
                        seen.iter().map(seen_text).collect::<Vec<_>>().join("\n")
                    };
                    return Ok(text(&shown, false));
                }
                let turns = peek_turns(args)?;
                let mut params = Map::new();
                params.insert(
                    "endpoint".into(),
                    Value::String(required(args, "endpoint")?),
                );
                put(&mut params, "turns", turns.map(|t| json!(t)));
                if bool_arg(args, "full")? == Some(true) {
                    params.insert("full".into(), Value::Bool(true));
                }
                let result = self.call("peek", Value::Object(params)).await?;
                Ok(text(
                    &format!("{PREAMBLE}\n\n{}", wrap_peek(&result)),
                    false,
                ))
            }
            "relay_set_peek" => {
                let Some(on) = bool_arg(args, "on")? else {
                    return input("on must be true or false");
                };
                let result = self
                    .call(
                        "peek_set",
                        json!({ "level": if on { "on" } else { "off" } }),
                    )
                    .await?;
                Ok(text(
                    &format!(
                        "{}: peek {}",
                        js(get(&result, "endpoint")),
                        nullish_or(get(&result, "peek"), "off")
                    ),
                    false,
                ))
            }
            _ => Err(CallError::relay("method_not_found", format!("no tool {name}")).into()),
        }
    }

    async fn rules(self: &Rc<Self>, args: &Map<String, Value>) -> Tool {
        let action = one_of(args, "action", &["show", "set", "widen", "lift", "why"])?;
        let endpoint = str_arg(args, "endpoint", false)?;
        let named = endpoint.clone().filter(|e| !e.is_empty());
        match action.as_str() {
            "show" => {
                let params = match &named {
                    Some(endpoint) => json!({ "endpoint": endpoint }),
                    None => json!({}),
                };
                Ok(text(&scope_text(&self.call("rules", params).await?), false))
            }
            "set" => {
                let rules_in = selectors(args, "in")?;
                let rules_out = selectors(args, "out")?;
                let scope = if args.contains_key("scope") {
                    Some(one_of(args, "scope", &["open", "tree", "parent", "none"])?)
                } else {
                    None
                };
                let allow = selectors(args, "allow")?;
                if rules_in.is_none() && rules_out.is_none() && scope.is_none() && allow.is_none() {
                    return input("set takes in, out, scope or allow");
                }
                let mut params = Map::new();
                put(&mut params, "endpoint", endpoint.map(Value::String));
                put(&mut params, "in", rules_in.map(|s| json!(s)));
                put(&mut params, "out", rules_out.map(|s| json!(s)));
                put(&mut params, "scope", scope.map(Value::String));
                put(&mut params, "allow", allow.map(|s| json!(s)));
                Ok(text(
                    &scope_text(&self.call("rules_set", Value::Object(params)).await?),
                    false,
                ))
            }
            "widen" => {
                let Some(endpoint) = named else {
                    return input("widen takes the endpoint to loosen");
                };
                let mut params = Map::new();
                params.insert("endpoint".into(), Value::String(endpoint.clone()));
                put(&mut params, "in", selectors(args, "in")?.map(|s| json!(s)));
                put(
                    &mut params,
                    "out",
                    selectors(args, "out")?.map(|s| json!(s)),
                );
                let change = self.call("rules_widen", Value::Object(params)).await?;
                Ok(text(&widen_text(&change, &endpoint).join("\n"), false))
            }
            "lift" => {
                let Some(endpoint) = named else {
                    return input("lift takes the endpoint and the cap id");
                };
                let params = json!({ "endpoint": endpoint, "cap": required(args, "cap")? });
                Ok(text(
                    &scope_text(&self.call("rules_lift", params).await?),
                    false,
                ))
            }
            _ => {
                let to = required(args, "to")?;
                let from = match str_arg(args, "from", false)? {
                    Some(from) => Some(Value::String(from)),
                    None => get(&self.call("whoami", json!({})).await?, "address").cloned(),
                };
                let mut params = Map::new();
                put(&mut params, "from", from.clone());
                params.insert("to".into(), Value::String(to.clone()));
                let result = self.call("why", Value::Object(params)).await?;
                let mut lines = vec![format!(
                    "{} {} message {to}",
                    js(from.as_ref()),
                    if truthy(get(&result, "allowed")) {
                        "may"
                    } else {
                        "may not"
                    },
                )];
                lines.extend(
                    strings(get(&result, "reasons"))
                        .into_iter()
                        .map(|r| format!("  {r}")),
                );
                Ok(text(&lines.join("\n"), false))
            }
        }
    }

    async fn call_tool(self: &Rc<Self>, params: &Map<String, Value>) -> ToolResult {
        let name = js(params.get("name"));
        let args = match params.get("arguments") {
            None | Some(Value::Null) => Map::new(),
            Some(Value::Object(args)) => args.clone(),
            Some(_) => return text("invalid_params: arguments must be an object", true),
        };
        if let Some(why) = self.retired.borrow().clone() {
            return text(&format!("superseded: {why}"), true);
        }
        match self.tool(&name, &args).await {
            Ok(result) => result,
            Err(ToolError::Input(message)) => text(&format!("invalid_params: {message}"), true),
            Err(ToolError::Call(error)) if error.is_broker_stopping() => {
                let message = error.message();
                text(
                    &format!("unavailable: the relay broker cannot be reached ({message})"),
                    true,
                )
            }
            Err(ToolError::Call(CallError::Relay {
                code,
                message,
                retry_after_s,
            })) => {
                let retry = match retry_after_s.filter(|s| *s != 0.0 && !s.is_nan()) {
                    Some(s) => format!(" (retry in {} s)", crate::tools::js_num(s)),
                    None => String::new(),
                };
                text(&format!("{code}: {message}{retry}"), true)
            }
            Err(ToolError::Call(CallError::Io(message))) => text(
                &format!("unavailable: the relay broker cannot be reached ({message})"),
                true,
            ),
        }
    }

    async fn push_channel(self: Rc<Self>) {
        let mut failures = 0u32;
        while !self.stopped.get()
            && self.retired.borrow().is_none()
            && (self.channel_client.get() || self.inbox.borrow().is_some())
        {
            if let Err(error) = self.push_round(&mut failures).await {
                if self.stopped.get() || self.retired.borrow().is_some() {
                    break;
                }
                self.log(&format!(
                    "{CLI_NAME} mcp: channel poll failed: {}",
                    error.message()
                ));
                let pause = channel_retry_ms(&error, failures);
                failures += 1;
                tokio::time::sleep(Duration::from_millis(pause)).await;
            }
        }
        self.channel_loop.set(false);
    }

    async fn push_round(self: &Rc<Self>, failures: &mut u32) -> Result<(), CallError> {
        let result = self
            .dispatch(
                "inbox",
                json!({ "wait_s": LIMITS.inject_hold_s, "offer": true }),
                Source::Background,
            )
            .await?;
        *failures = 0;
        let messages = list_of(get(&result, "messages"));
        for message in messages {
            let Some(seq) = get(message, "seq") else {
                continue;
            };
            let key = seq.to_string();
            if self.stopped.get() || self.channel_pushed.borrow().get(&key).is_some() {
                continue;
            }
            self.channel_pushed.borrow_mut().set(key.clone(), ());
            self.remember(message);
            let content = format!("{PREAMBLE}\n\n{}", wrap_message(message));
            let inbox = self.inbox.borrow().clone();
            if let Some(inbox) = inbox {
                if let Err(error) =
                    send_to_session_inbox(&inbox, &content, SESSION_INBOX_TIMEOUT).await
                {
                    self.channel_pushed.borrow_mut().remove(&key);
                    return Err(CallError::Io(error));
                }
            } else {
                self.write(&channel_line(message, seq, &content));
            }
        }
        let pushed: Vec<Value> = messages
            .iter()
            .filter_map(|m| get(m, "seq"))
            .filter(|seq| self.channel_pushed.borrow().get(&seq.to_string()).is_some())
            .cloned()
            .collect();
        if !pushed.is_empty() {
            let mut params = Map::new();
            params.insert("seqs".into(), Value::Array(pushed));
            put(&mut params, "hold", get(&result, "hold").cloned());
            self.dispatch("injected", Value::Object(params), Source::Background)
                .await?;
        }
        Ok(())
    }

    fn initialize(self: &Rc<Self>, params: &Map<String, Value>) -> String {
        let asked = params.get("protocolVersion").and_then(Value::as_str);
        let protocol = asked
            .filter(|v| MCP_PROTOCOLS.contains(v))
            .unwrap_or(MCP_PROTOCOLS[0]);
        self.initialized.set(true);
        let channel = params
            .get("capabilities")
            .and_then(|c| get(c, "experimental"))
            .and_then(|e| get(e, "claude/channel"));
        let channel_client = matches!(channel, Some(Value::Object(_) | Value::Array(_)))
            || self.options.launched_with_channels;
        self.channel_client.set(channel_client);
        let client_name = params.get("clientInfo").and_then(|c| get(c, "name"));
        let named = client_name.and_then(Value::as_str);
        let env = |key: &str| self.options.env.get(key).map(String::as_str);
        let cowork = env("CLAUDE_CODE_IS_COWORK") == Some("1")
            || env("CLAUDE_CODE_ENTRYPOINT") == Some("remote_cowork");
        let claude = named == Some("claude-code")
            || (cowork && named.is_some_and(|n| n.starts_with("claude")));
        let inbox = if self.options.channels && !channel_client && claude {
            self.options.session_inbox.clone()
        } else {
            None
        };
        let via = if self.options.channels && channel_client {
            let default = if named == Some("pi") {
                "pi"
            } else {
                "channels"
            };
            self.options.wake.as_deref().unwrap_or(default)
        } else if inbox.is_some() {
            "claude-inbox"
        } else {
            "none"
        };
        *self.inbox.borrow_mut() = inbox;
        if self
            .wake
            .borrow()
            .as_ref()
            .map_or("none", |w| w.via.as_ref())
            != via
        {
            *self.wake.borrow_mut() = Some(Wake {
                via: Rc::from(via),
                pending: Weak::new(),
                advertised: Weak::new(),
            });
        }
        self.advertise();
        let experimental = if self.options.channels {
            ",\"experimental\":{\"claude/channel\":{}}"
        } else {
            ""
        };
        format!(
            "{{\"protocolVersion\":{},\"capabilities\":{{\"tools\":{{}}{experimental}}},\"serverInfo\":{{\"name\":\"scp\",\"version\":{}}},\"instructions\":{}}}",
            Value::String(protocol.into()),
            Value::String(
                self.options
                    .version
                    .clone()
                    .unwrap_or_else(|| "0.1.0".into())
            ),
            Value::String(INSTRUCTIONS.clone())
        )
    }

    /// one request or notification; a tools/call runs on its own task, everything else answers at once
    fn handle(self: &Rc<Self>, message: Map<String, Value>) {
        let has_id = message.contains_key("id");
        let id = message.get("id").cloned().unwrap_or(Value::Null);
        if has_id && !matches!(id, Value::Null | Value::String(_) | Value::Number(_)) {
            return self.write(&error_line(
                &Value::Null,
                -32600,
                "a request id is a string, a number or null",
            ));
        }
        let Some(method) = message.get("method").and_then(Value::as_str) else {
            if has_id {
                self.write(&error_line(&id, -32600, "a request names its method"));
            }
            return;
        };
        let params = match message.get("params") {
            Some(Value::Object(params)) => params.clone(),
            _ => Map::new(),
        };
        if !has_id {
            if method == "notifications/initialized"
                && self.options.channels
                && (self.channel_client.get() || self.inbox.borrow().is_some())
                && !self.channel_loop.get()
            {
                self.channel_loop.set(true);
                tokio::task::spawn_local(self.clone().push_channel());
            }
            return;
        }
        match method {
            "initialize" => {
                let result = self.initialize(&params);
                self.write(&response(&id, &result));
            }
            "ping" => self.write(&response(&id, "{}")),
            "tools/list" => self.write(&response(
                &id,
                &format!("{{\"tools\":{}}}", tools_json(self.spawns)),
            )),
            "tools/call" => {
                if !self.initialized.get() {
                    return self.write(&error_line(&id, -32002, "call initialize first"));
                }
                let name = params.get("name").and_then(Value::as_str);
                if !name.is_some_and(|name| tool_names(self.spawns).iter().any(|t| t == name)) {
                    let shown = params
                        .get("name")
                        .map_or("undefined".into(), Value::to_string);
                    return self.write(&error_line(&id, -32602, &format!("unknown tool {shown}")));
                }
                let meta = match params.get("_meta") {
                    Some(Value::Object(meta)) => meta.clone(),
                    _ => Map::new(),
                };
                match self
                    .options
                    .thread_claim
                    .as_ref()
                    .and_then(|claim| claim(&meta))
                {
                    Some(named) => self.bind(named),
                    None if self.bound.borrow().is_none() => self.bind(self.options.claim.clone()),
                    None => {}
                }
                self.in_flight.send_modify(|n| *n += 1);
                let shim = self.clone();
                tokio::task::spawn_local(async move {
                    let result = shim.call_tool(&params).await;
                    shim.write(&response(&id, &result.to_json()));
                    shim.in_flight.send_modify(|n| *n -= 1);
                });
            }
            _ => self.write(&error_line(
                &id,
                -32601,
                &format!("method not found: {method}"),
            )),
        }
    }

    fn line(self: &Rc<Self>, raw: &[u8]) {
        let raw = String::from_utf8_lossy(raw);
        if js_trim(&raw).is_empty() {
            return;
        }
        match serde_json::from_str::<Value>(&raw) {
            Err(_) => self.write(&error_line(&Value::Null, -32700, "parse error")),
            Ok(Value::Object(message)) => self.handle(message),
            Ok(_) => self.write(&error_line(
                &Value::Null,
                -32600,
                "a request is a JSON object",
            )),
        }
    }
}

fn nullish_or(value: Option<&Value>, fallback: &str) -> String {
    match value {
        None | Some(Value::Null) => fallback.to_string(),
        other => js(other),
    }
}

fn status_text(view: &Value) -> String {
    let status = get(view, "status");
    let note = match status
        .and_then(|s| get(s, "note"))
        .filter(|n| truthy(Some(n)))
    {
        Some(note) => format!(": {}", quote(&js(Some(note)))),
        None => String::new(),
    };
    format!(
        "{}: {}{note}",
        js(get(view, "address")),
        js(status.and_then(|s| get(s, "state")))
    )
}

pub fn peer_presence_text(presence: String, note: Option<&str>, wake_on: Option<&str>) -> String {
    match (note, wake_on) {
        (Some("split"), Some(address)) if !address.is_empty() => {
            format!("{presence} (turn, wake on {address})")
        }
        (Some("split"), _) => format!("{presence} (turn, split)"),
        (Some("no_tool_surface"), _) => format!("{presence} (turn, no MCP)"),
        _ => presence,
    }
}

fn peer_line(p: &Value) -> String {
    let status = get(p, "status")
        .filter(|s| truthy(Some(s)))
        .map(status_line);
    let shown = |key: &str| get(p, key).filter(|v| truthy(Some(v))).map(|v| js(Some(v)));
    [
        shown("address"),
        shown("kind"),
        shown("presence").map(|presence| {
            peer_presence_text(
                presence,
                get(p, "wake_note").and_then(Value::as_str),
                get(p, "wake_on").and_then(Value::as_str),
            )
        }),
        title_note(p),
        status,
        shown("reason"),
        truthy(get(p, "peekable")).then(|| "peekable".to_string()),
    ]
    .into_iter()
    .flatten()
    .filter(|part| !part.is_empty())
    .collect::<Vec<_>>()
    .join("  ")
}

/// a channel push of one delivered message
fn channel_line(message: &Value, seq: &Value, content: &str) -> String {
    let mut meta = Vec::new();
    let mut field = |key: &str, value: Option<&Value>| {
        if let Some(value) = value {
            meta.push(format!("{}:{value}", Value::String(key.into())));
        }
    };
    field("from", get(message, "from").and_then(|f| get(f, "address")));
    field("id", get(message, "id"));
    let seq = Value::String(js(Some(seq)));
    field("seq", Some(&seq));
    field("thread", get(message, "thread"));
    if let Some(target) = get(message, "for").filter(|f| truthy(Some(f))) {
        field("for", get(target, "address"));
        field("subagent", get(target, "subagent"));
    }
    format!(
        "{{\"jsonrpc\":\"2.0\",\"method\":\"notifications/claude/channel\",\"params\":{{\"content\":{},\"meta\":{{{}}}}}}}\n",
        Value::String(content.into()),
        meta.join(",")
    )
}

fn new_shim(options: Options, output: Rc<dyn Fn(&str)>) -> Rc<Shim> {
    let bound = (!options.defer_claim).then(|| options.claim.clone());
    let instance = (!options.defer_claim
        && options.thread_claim.is_none()
        && options.claim.get("exact") != Some(&Value::Bool(true))
        && !options.claim.contains_key("subagent"))
    .then(|| format!("mcp-{}", hex::encode(rand::random::<[u8; 16]>())));
    Rc::new(Shim {
        spawns: options.spawn.is_some(),
        home: options.env.get("HOME").cloned(),
        options,
        output,
        sent: RefCell::new(Recent::new(DELIVERED_KEEP)),
        client: RefCell::new(None),
        connecting: RefCell::new(None),
        token: RefCell::new(None),
        me: RefCell::new(None),
        served: RefCell::new(Vec::new()),
        report: RefCell::new(None),
        announced: Cell::new(false),
        initialized: Cell::new(false),
        channel_client: Cell::new(false),
        inbox: RefCell::new(None),
        stopped: Cell::new(false),
        channel_pushed: RefCell::new(Recent::new(DELIVERED_KEEP)),
        channel_loop: Cell::new(false),
        wake: RefCell::new(None),
        bound: RefCell::new(bound),
        settling: tokio::sync::Mutex::new(()),
        rebound: Cell::new(false),
        in_flight: watch::Sender::new(0),
        instance,
        retired: RefCell::new(None),
    })
}

/// serves MCP on `input` until it ends, writing each JSON-RPC line (newline included) with `output`; runs on a tokio LocalSet
pub async fn run<R>(options: Options, mut input: R, output: Rc<dyn Fn(&str)>)
where
    R: tokio::io::AsyncRead + Unpin,
{
    let heartbeat_ms = options.heartbeat_ms.max(1);
    let shim = new_shim(options, output);
    if shim.session_claim().is_ok() {
        let first = shim.clone();
        tokio::task::spawn_local(async move {
            if let Err(error) = first.ensure().await {
                first.log(&format!(
                    "{CLI_NAME} mcp: could not reach the relay broker yet: {}",
                    error.message()
                ));
            }
        });
    }
    let beat = shim.clone();
    let heartbeat = tokio::task::spawn_local(async move {
        let period = Duration::from_millis(heartbeat_ms);
        let mut ticks = tokio::time::interval_at(tokio::time::Instant::now() + period, period);
        loop {
            ticks.tick().await;
            if beat.retired.borrow().is_some() {
                break;
            }
            tokio::task::spawn_local(beat.clone().heartbeat());
        }
    });

    let mut buffer: Vec<u8> = Vec::new();
    let mut scanned = 0;
    let mut skipping = false;
    let mut chunk = vec![0u8; 64 * 1024];
    loop {
        let n = match input.read(&mut chunk).await {
            Ok(0) | Err(_) => break,
            Ok(n) => n,
        };
        buffer.extend_from_slice(&chunk[..n]);
        let mut from = 0;
        while let Some(at) = buffer[scanned..].iter().position(|b| *b == b'\n') {
            let end = scanned + at;
            if skipping {
                skipping = false;
            } else {
                shim.line(&buffer[from..end]);
            }
            from = end + 1;
            scanned = from;
        }
        buffer.drain(..from);
        scanned = buffer.len();
        if buffer.len() > MAX_INPUT_LINE {
            if !skipping {
                shim.write(&error_line(&Value::Null, -32600, "request too large"));
            }
            skipping = true;
            buffer.clear();
            scanned = 0;
        }
    }
    if !buffer.is_empty() && !skipping {
        shim.line(&buffer);
    }
    let mut idle = shim.in_flight.subscribe();
    let cap = Duration::from_secs(LIMITS.wait_max_s + 10);
    let _ = tokio::time::timeout(cap, idle.wait_for(|n| *n == 0)).await;
    shim.stopped.set(true);
    heartbeat.abort();
    if let Some(client) = shim.client.borrow_mut().take() {
        client.close();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client::Feed;
    use scp_core::protocol::BROKER_STOPPING;
    use std::cell::RefCell;

    #[test]
    fn a_refused_claim_backs_off_to_five_minutes_and_other_failures_keep_their_pause() {
        let refused = CallError::relay("unauthorized", "grant refused: grant invalid");
        assert_eq!(
            [0, 1, 2, 3].map(|n| channel_retry_ms(&refused, n)),
            [5000, 10_000, 20_000, 40_000]
        );
        assert_eq!(channel_retry_ms(&refused, 10), 300_000);
        assert_eq!(channel_retry_ms(&refused, 10_000), 300_000);
        assert_eq!(
            channel_retry_ms(&CallError::relay("unavailable", "down"), 10),
            5000
        );
        assert_eq!(
            channel_retry_ms(&CallError::Io("socket closed".into()), 10),
            1000
        );
    }

    #[test]
    fn a_stopping_broker_pauses_the_channel_poll_as_a_lost_connection_does() {
        let stopping = CallError::relay("unauthorized", BROKER_STOPPING);
        for failures in [0, 1, 10] {
            assert_eq!(channel_retry_ms(&stopping, failures), 1000);
        }
        let other = CallError::relay("unavailable", BROKER_STOPPING);
        assert_eq!(channel_retry_ms(&other, 0), 5000);
    }

    #[test]
    fn recent_keeps_the_newest() {
        let mut recent = Recent::new(2);
        recent.set("a".into(), 1);
        recent.set("b".into(), 2);
        recent.remove("a");
        recent.set("a".into(), 3);
        recent.set("c".into(), 4);
        assert_eq!(
            (recent.get("a"), recent.get("b"), recent.get("c")),
            (Some(&3), None, Some(&4))
        );
    }

    #[test]
    fn spawn_arguments_become_a_request() {
        let args = |v: Value| v.as_object().cloned().unwrap_or_default();
        let request = spawn_request(&args(
            json!({ "harness": "codex", "task": "fix", "model": "m", "no_push": true }),
        ))
        .ok();
        assert_eq!(
            request.map(|r| (r.command, r.no_push)),
            Some((
                vec![
                    "codex".into(),
                    "exec".into(),
                    "fix".into(),
                    "--model".into(),
                    "m".into()
                ],
                true
            ))
        );
        for bad in [
            json!({}),
            json!({ "command": [] }),
            json!({ "command": ["x"], "task": "t" }),
            json!({ "command": ["x"], "handback_bytes": 0 }),
        ] {
            assert!(matches!(
                spawn_request(&args(bad)),
                Err(ToolError::Input(_))
            ));
        }
    }

    fn serve(lines: &str) -> Vec<Value> {
        let written = Rc::new(RefCell::new(String::new()));
        let sink = written.clone();
        let options = Options {
            connect: Rc::new(|| Box::pin(async { Err(CallError::Io("no broker".into())) })),
            claim: Map::new(),
            membership: None,
            observer: None,
            thread_claim: None,
            defer_claim: true,
            bound: None,
            env: HashMap::new(),
            channels: false,
            launched_with_channels: false,
            session_inbox: None,
            wake: None,
            version: None,
            spawn: None,
            log: Rc::new(|_| {}),
            heartbeat_ms: 60_000,
        };
        let input = lines.as_bytes().to_vec();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .ok();
        let local = tokio::task::LocalSet::new();
        if let Some(runtime) = runtime {
            local.block_on(
                &runtime,
                run(
                    options,
                    &input[..],
                    Rc::new(move |line: &str| sink.borrow_mut().push_str(line)),
                ),
            );
        }
        let out = written.borrow().clone();
        assert!(out.ends_with('\n'));
        out.lines()
            .map(|l| serde_json::from_str(l).unwrap_or(Value::Null))
            .collect()
    }

    #[test]
    fn framing_errors_answer_by_their_codes() {
        let out = serve(concat!(
            "not json\n",
            "[1]\n",
            "{\"jsonrpc\":\"2.0\",\"id\":41}\n",
            "{\"jsonrpc\":\"2.0\",\"id\":{\"x\":1},\"method\":\"ping\"}\n",
            "{\"jsonrpc\":\"2.0\",\"id\":1.5,\"method\":\"ping\"}\n",
            "{\"jsonrpc\":\"2.0\",\"id\":\"s\",\"method\":\"tools/call\",\"params\":{\"name\":\"relay_whoami\"}}\n",
            "{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"nope\"}\n",
            "\n",
            "{\"jsonrpc\":\"2.0\",\"id\":3,\"method\":\"ping\"}"
        ));
        let codes: Vec<Value> = out.iter().map(|m| m["error"]["code"].clone()).collect();
        assert_eq!(
            codes,
            [
                json!(-32700),
                json!(-32600),
                json!(-32600),
                json!(-32600),
                Value::Null,
                json!(-32002),
                json!(-32601),
                Value::Null
            ]
        );
        assert_eq!(out[4]["id"], json!(1.5));
        assert_eq!(out[7]["id"], json!(3));
    }

    #[test]
    fn an_oversized_line_is_refused_once_and_the_next_one_served() {
        let big = format!(
            "{}\n{{\"jsonrpc\":\"2.0\",\"id\":9,\"method\":\"ping\"}}\n",
            "x".repeat(MAX_INPUT_LINE + 70_000)
        );
        let out = serve(&big);
        assert_eq!(out.len(), 2);
        assert_eq!(out[0]["error"]["message"], "request too large");
        assert_eq!(out[1]["id"], 9);
    }

    #[test]
    fn tools_list_hides_spawn_and_a_call_reaches_no_broker_as_unavailable() {
        let out = serve(concat!(
            "{\"jsonrpc\":\"2.0\",\"id\":0,\"method\":\"initialize\",\"params\":{\"protocolVersion\":\"1999\"}}\n",
            "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/list\"}\n",
            "{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"tools/call\",\"params\":{\"name\":\"relay_spawn\"}}\n",
            "{\"jsonrpc\":\"2.0\",\"id\":3,\"method\":\"tools/call\",\"params\":{\"name\":\"relay_inbox\",\"arguments\":{}}}\n",
            "{\"jsonrpc\":\"2.0\",\"id\":4,\"method\":\"tools/call\",\"params\":{\"name\":\"relay_inbox\",\"arguments\":[]}}\n",
        ));
        assert_eq!(out[0]["result"]["protocolVersion"], MCP_PROTOCOLS[0]);
        assert_eq!(out[0]["result"]["instructions"], INSTRUCTIONS.as_str());
        assert!(INSTRUCTIONS.contains("\nTo hand work to another agent, call relay_spawn"));
        assert_eq!(out[1]["result"]["tools"].as_array().map(Vec::len), Some(23));
        assert_eq!(out[2]["error"]["message"], "unknown tool \"relay_spawn\"");
        let by_id = |id: i64| {
            out.iter()
                .find(|m| m["id"] == id)
                .cloned()
                .unwrap_or(Value::Null)
        };
        assert_eq!(
            by_id(3)["result"]["content"][0]["text"],
            "unavailable: the relay broker cannot be reached (no broker)"
        );
        assert_eq!(
            by_id(4)["result"]["content"][0]["text"],
            "invalid_params: arguments must be an object"
        );
    }

    /// A result, a refusal's code and message, or EOF after taking the request.
    type Answer = dyn Fn(usize, &str, &Value) -> Result<Value, (&'static str, &'static str)>;

    /// a broker on framed connections, numbered from 0 as they open
    fn broker(answer: Rc<Answer>) -> Connect {
        let opened = Rc::new(Cell::new(0));
        Rc::new(move || {
            let (answer, at) = (answer.clone(), opened.get());
            opened.set(at + 1);
            let (client, mut requests, feed) = Client::framed();
            tokio::task::spawn_local(async move {
                while let Some(line) = requests.recv().await {
                    let request: Value = serde_json::from_slice(&line).unwrap_or(Value::Null);
                    let method = request["method"].as_str().unwrap_or_default();
                    let reply = match answer(at, method, &request["params"]) {
                        Ok(result) => json!({ "id": request["id"], "result": result }),
                        Err(("EOF", message)) => {
                            feed.fail(message);
                            break;
                        }
                        Err((code, message)) => json!({
                            "id": request["id"],
                            "error": { "message": message, "data": { "code": code } },
                        }),
                    };
                    feed.message(reply.to_string().as_bytes());
                }
            });
            Box::pin(async move { Ok(client) })
        })
    }

    const INITIALIZE: &str = r#"{"id":0,"method":"initialize","params":{}}"#;
    const WHOAMI: &str = r#"{"id":1,"method":"tools/call","params":{"name":"relay_whoami"}}"#;
    const ACCEPT: &str = r#"{"id":2,"method":"tools/call","params":{"name":"relay_link_accept","arguments":{"id":"request"}}}"#;
    const SEND: &str = r#"{"id":3,"method":"tools/call","params":{"name":"relay_send","arguments":{"to":"other","body":"hi"}}}"#;

    fn options(connect: Connect, claim: Claim) -> Options {
        Options {
            connect,
            claim,
            membership: None,
            observer: None,
            thread_claim: None,
            defer_claim: false,
            bound: None,
            env: HashMap::new(),
            channels: false,
            launched_with_channels: false,
            session_inbox: None,
            wake: None,
            version: None,
            spawn: None,
            log: Rc::new(|_| {}),
            heartbeat_ms: 60_000,
        }
    }

    /// serves `lines` over `connect` as a shim claiming `claim`, each sent once the one before was answered; what the server wrote
    fn serve_each(connect: Connect, claim: Claim, lines: &[&str]) -> Vec<Value> {
        use tokio::io::AsyncWriteExt;
        let written = Rc::new(RefCell::new(String::new()));
        let sink = written.clone();
        let options = options(connect, claim);
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .ok();
        let local = tokio::task::LocalSet::new();
        if let Some(runtime) = runtime {
            local.block_on(&runtime, async {
                let (mut client, input) = tokio::io::duplex(1 << 16);
                let serving = tokio::task::spawn_local(run(
                    options,
                    input,
                    Rc::new(move |line: &str| sink.borrow_mut().push_str(line)),
                ));
                for (sent, line) in lines.iter().enumerate() {
                    let _ = client.write_all(format!("{line}\n").as_bytes()).await;
                    for _ in 0..10_000 {
                        if written.borrow().lines().count() > sent {
                            break;
                        }
                        tokio::task::yield_now().await;
                    }
                }
                drop(client);
                let _ = serving.await;
            });
        }
        let out = written.borrow().clone();
        out.lines()
            .map(|l| serde_json::from_str(l).unwrap_or(Value::Null))
            .collect()
    }

    #[test]
    fn relay_inbox_shows_the_messages_after_an_applied_ack_loses_its_answer() {
        let calls = Rc::new(RefCell::new(Vec::new()));
        let seen = calls.clone();
        let connect = broker(Rc::new(move |at, method, params| match method {
            "inbox" => {
                seen.borrow_mut()
                    .push((at, method.to_owned(), params.clone()));
                Ok(json!({ "messages": [{
                    "id": "msg_1", "seq": 7, "thread": "t", "kind": "message",
                    "from": { "address": "local/y" },
                    "body": { "text": "read this once", "mime": "text/markdown" }
                }] }))
            }
            "ack" => {
                seen.borrow_mut()
                    .push((at, method.to_owned(), params.clone()));
                if at == 0 {
                    return Err(("EOF", "lost ack answer"));
                }
                Ok(json!({ "acked": 0 }))
            }
            _ => Ok(json!({})),
        }));
        let inbox = r#"{"id":1,"method":"tools/call","params":{"name":"relay_inbox"}}"#;
        let out = serve_each(connect, Map::new(), &[INITIALIZE, inbox]);
        let text = out[1]["result"]["content"][0]["text"].as_str().unwrap();
        assert!(text.contains("read this once"), "{text}");
        assert_eq!(
            calls.take(),
            [
                (0, "inbox".to_owned(), json!({ "wait_s": 0 })),
                (0, "ack".to_owned(), json!({ "seqs": [7] })),
                (1, "ack".to_owned(), json!({ "seqs": [7] })),
            ]
        );
    }

    #[test]
    fn a_lost_link_answer_is_unknown_but_reads_and_keyed_sends_can_repeat() {
        let links = Rc::new(Cell::new(0));
        let sends = Rc::new(RefCell::new(Vec::new()));
        let (applied, sent) = (links.clone(), sends.clone());
        let connect = broker(Rc::new(move |at, method, params| match method {
            "link_accept" => {
                applied.set(applied.get() + 1);
                Err(("EOF", "lost answer"))
            }
            "whoami" if at == 1 => Err(("EOF", "lost answer")),
            "whoami" => Ok(json!({ "address": "local/x" })),
            "send" => {
                sent.borrow_mut().push((at, params.clone()));
                if at == 2 {
                    return Err(("EOF", "lost answer"));
                }
                Ok(json!({ "id": "msg_1", "thread": "t", "deliveries": [] }))
            }
            _ => Ok(json!({})),
        }));
        let out = serve_each(connect, Map::new(), &[INITIALIZE, ACCEPT, WHOAMI, SEND]);
        let text = |at: usize| {
            out[at]["result"]["content"][0]["text"]
                .as_str()
                .unwrap_or("")
        };
        assert!(text(1).contains("outcome is unknown"));
        assert_eq!(links.get(), 1);
        assert!(text(2).contains("address: local/x"));
        assert!(text(3).contains("sent msg_1"));
        let calls = sends.borrow();
        assert_eq!(calls.len(), 2);
        assert_eq!((calls[0].0, calls[1].0), (2, 3));
        assert!(calls[0].1["client_id"].is_string());
        assert_eq!(calls[0].1, calls[1].1);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn a_changed_endpoint_blocks_a_keyed_send_but_whoami_retries_and_refreshes_self() {
        let local = tokio::task::LocalSet::new();
        local
            .run_until(async {
                let calls = Rc::new(RefCell::new(Vec::new()));
                let seen = calls.clone();
                let connect = broker(Rc::new(move |at, method, _| {
                    if method == "hello" {
                        let endpoint = json!({"id":format!("ep{at}")});
                        return Ok(json!({"endpoint":endpoint, "token":"resume"}));
                    }
                    if method == "status" {
                        return Ok(json!({}));
                    }
                    seen.borrow_mut().push((at, method.to_owned()));
                    match (at, method) {
                        (_, "send") | (1, "whoami") => Err(("EOF", "lost answer")),
                        (2, "whoami") => Ok(json!({"id":"survivor"})),
                        _ => Err(("invalid_params", "unexpected call")),
                    }
                }));
                let shim = new_shim(options(connect, Map::new()), Rc::new(|_| {}));
                let send = json!({"to":"other", "body":"hi", "client_id":"key"});
                let error = shim.call("send", send).await.unwrap_err();
                assert_eq!(
                    error.message(),
                    "the relay endpoint changed while reconnecting for send"
                );
                let me = shim.call("whoami", json!({})).await.unwrap();
                assert_eq!(me, json!({"id":"survivor"}));
                assert_eq!(shim.me_view(), Some(me));
                assert_eq!(
                    calls.take(),
                    [
                        (0, "send".to_owned()),
                        (1, "whoami".to_owned()),
                        (2, "whoami".to_owned()),
                    ]
                );
            })
            .await;
    }

    #[test]
    fn only_a_stopping_refusal_permits_a_second_link_attempt() {
        for refusal in [BROKER_STOPPING, "denied"] {
            let count = Rc::new(Cell::new(0));
            let calls = count.clone();
            let connect = broker(Rc::new(move |at, method, _| {
                if method != "link_accept" {
                    return Ok(json!({}));
                }
                calls.set(calls.get() + 1);
                if at == 0 {
                    return Err(("unauthorized", refusal));
                }
                Err(("EOF", "lost answer"))
            }));
            let out = serve_each(connect, Map::new(), &[INITIALIZE, ACCEPT]);
            let text = &out[1]["result"]["content"][0]["text"];
            if refusal == BROKER_STOPPING {
                assert!(text.as_str().unwrap_or("").contains("outcome is unknown"));
                assert_eq!(count.get(), 2);
            } else {
                assert_eq!(text, "unauthorized: denied");
                assert_eq!(count.get(), 1);
            }
        }
    }

    #[test]
    fn a_stopping_broker_reads_as_unreachable_not_as_a_refusal() {
        let connect = broker(Rc::new(|_, _, _| Err(("unauthorized", BROKER_STOPPING))));
        let out = serve_each(connect, Map::new(), &[INITIALIZE, WHOAMI]);
        assert_eq!(
            out[1]["result"]["content"][0]["text"],
            "unavailable: the relay broker cannot be reached (the relay broker is stopping)"
        );
    }

    #[test]
    fn peer_line_shows_only_the_wake_hint_and_public_fields() {
        let peer = json!({
            "address": "local/agent", "kind": "agent", "presence": "online", "reason": "open",
            "wake_note": "split", "wake_on": "local/tool", "session": "env:team",
            "process": "pid:7:start", "harness_session": "thread", "token_hash": "hidden"
        });
        assert_eq!(
            peer_line(&peer),
            "local/agent  agent  online (turn, wake on local/tool)  open"
        );
    }

    fn pending_claim() -> Claim {
        json!({
            "harness":"claude-code", "derived":true, "process":"pid:7:start",
            "session":"pid:7:start", "harness_session":"session", "cwd":"/fern"
        })
        .as_object()
        .unwrap()
        .clone()
    }

    fn with_hooks(opts: &mut Options, name: &str) -> std::path::PathBuf {
        let root = std::env::temp_dir().join(format!("scp-mcp-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(
            root.join("settings.json"),
            r#"{"hooks":{"SessionStart":[{"hooks":[{"type":"command","command":"swarm hook claude"}]}]}}"#,
        )
        .unwrap();
        opts.env
            .insert("CLAUDE_CONFIG_DIR".into(), root.to_str().unwrap().into());
        root
    }

    #[tokio::test]
    async fn startup_observes_only_unnamed_code_claims_on_a_second_connection() {
        tokio::task::LocalSet::new()
            .run_until(async {
                for mode in [
                    "unset", "folder", "code", "other", "named", "marker", "grant", "ticket",
                    "missing", "unseen",
                ] {
                    let calls = Rc::new(RefCell::new(Vec::new()));
                    let seen = calls.clone();
                    let connect = broker(Rc::new(move |at, method, params| {
                        seen.borrow_mut()
                            .push((at, method.to_owned(), params.clone()));
                        let harness = if matches!(mode, "other" | "missing") {
                            "grok"
                        } else {
                            "claude-code"
                        };
                        Ok(json!({
                            "capabilities":[], "endpoint":{"address":"local/kept","harness":harness}
                        }))
                    }));
                    let mut opts = options(connect.clone(), pending_claim());
                    let root = with_hooks(&mut opts, "startup");
                    if matches!(mode, "missing" | "unseen") {
                        std::fs::remove_file(root.join("settings.json")).unwrap();
                        opts.claim.remove("harness_session");
                    }
                    if matches!(mode, "folder" | "unset") {
                        opts.claim.insert("handle".into(), json!("claude-fern"));
                    } else {
                        opts.observer = Some(connect);
                        match mode {
                            "named" => {
                                opts.claim.insert("handle".into(), json!("picked"));
                            }
                            "marker" => {
                                opts.membership =
                                    Some(Rc::new(|_| Membership::Joined(Some("picked".into()))));
                            }
                            "grant" | "ticket" => {
                                opts.claim.insert(mode.into(), json!("given"));
                            }
                            _ => {}
                        }
                    }
                    let shim = new_shim(opts, Rc::new(|_| {}));
                    shim.ensure().await.unwrap().close();
                    let calls = calls.borrow();
                    std::fs::remove_dir_all(root).unwrap();
                    let observe = !matches!(mode, "folder" | "unset" | "named" | "marker");
                    let order: Vec<_> = calls.iter().map(|(i, m, _)| (*i, m.as_str())).collect();
                    if observe {
                        assert_eq!(order, [(1, "hello"), (0, "hello"), (0, "status")]);
                        assert_eq!(calls[0].2["observe"], true);
                        assert_eq!(calls[0].2["self"], json!(["pid:7:start"]));
                        if matches!(mode, "missing" | "unseen") {
                            assert!(calls[0].2.get("harness_session").is_none());
                        } else {
                            assert_eq!(calls[0].2["harness_session"], "session");
                        }
                    } else {
                        assert_eq!(order, [(0, "hello"), (0, "status")]);
                    }
                    let claim = &calls[observe as usize].2["claim"];
                    let handle = claim["handle"].as_str().unwrap();
                    match mode {
                        "folder" | "unset" | "missing" => assert_eq!(handle, "claude-fern"),
                        "code" | "unseen" | "grant" | "ticket" => assert_eq!(handle, "kept"),
                        "named" | "marker" => assert_eq!(handle, "picked"),
                        _ => assert!(crate::agent_code::code_label(handle).is_some()),
                    }
                }
            })
            .await;
    }

    #[tokio::test]
    async fn a_refused_ticket_observes_before_a_plain_claim_and_retries_on_failure() {
        tokio::task::LocalSet::new()
            .run_until(async {
                for mode in ["picked", "plain", "grant-found", "grant-empty"] {
                    let picked = mode == "picked";
                    let granted = matches!(mode, "grant-found" | "grant-empty");
                    let calls = Rc::new(RefCell::new(Vec::new()));
                    let seen = calls.clone();
                    let connect = broker(Rc::new(move |_, method, params| {
                        if method == "hello" {
                            seen.borrow_mut().push(params.clone());
                            if params["claim"]["ticket"] == "spent" {
                                return Err(("unauthorized", "spent"));
                            }
                            if params["observe"] == true {
                                if seen.borrow().len() == 3 {
                                    return Err(("EOF", "closed"));
                                }
                                if mode == "grant-empty" {
                                    return Ok(json!({"capabilities":[], "endpoint":null}));
                                }
                            }
                        }
                        Ok(json!({
                            "capabilities":[], "endpoint":{"address":"local/kept","harness":"claude-code"}
                        }))
                    }));
                    let mut opts = options(connect.clone(), pending_claim());
                    opts.observer = Some(connect);
                    let root = with_hooks(&mut opts, "ticket");
                    opts.claim.insert("ticket".into(), json!("spent"));
                    if granted {
                        opts.claim.insert("grant".into(), json!("given"));
                    }
                    if picked {
                        opts.claim.remove("derived");
                        opts.claim.insert("handle".into(), json!("picked"));
                    }
                    let shim = new_shim(opts, Rc::new(|_| {}));
                    if !picked {
                        assert!(shim.ensure().await.is_err());
                        let plain = shim.session_claim().unwrap();
                        assert!(!plain.contains_key("ticket"));
                        assert!(!plain.contains_key("handle"));
                    }
                    shim.ensure().await.unwrap().close();
                    let calls = calls.borrow();
                    std::fs::remove_dir_all(root).unwrap();
                    if picked {
                        assert_eq!(calls[0]["claim"]["ticket"], "spent");
                        assert_eq!(calls.len(), 2);
                        assert_eq!(calls[1]["claim"]["handle"], "picked");
                    } else {
                        assert_eq!(calls.len(), 5);
                        assert_eq!(calls[0]["observe"], true);
                        assert_eq!(calls[1]["claim"]["ticket"], "spent");
                        assert_eq!(calls[2]["observe"], true);
                        assert_eq!(calls[3]["observe"], true);
                        assert_eq!(calls[3]["self"], json!(["pid:7:start"]));
                        assert_eq!(calls[3]["harness_session"], "session");
                        if granted {
                            assert_eq!(calls[4]["claim"]["grant"], "given");
                        }
                        let handle = calls[4]["claim"]["handle"].as_str().unwrap();
                        if mode == "grant-empty" {
                            assert!(crate::agent_code::code_label(handle).is_some());
                        } else {
                            assert_eq!(handle, "kept");
                        }
                    }
                    assert!(calls.last().unwrap()["claim"].get("ticket").is_none());
                }
            })
            .await;
    }

    #[tokio::test]
    async fn unanswered_observations_retry_before_replacing_the_initial_binding() {
        tokio::task::LocalSet::new()
            .run_until(async {
                let (claim, mut first) = Wire::pair();
                let (retry, mut second) = Wire::pair();
                let (reconnect, mut third) = Wire::pair();
                let (failed, mut closed) = Wire::pair();
                let (slow, mut late) = Wire::pair();
                let mut opts = options(connections([claim, retry, reconnect]), pending_claim());
                opts.observer = Some(connections([failed, slow]));
                opts.defer_claim = true;
                let bound = Rc::new(RefCell::new(Vec::new()));
                let bindings = bound.clone();
                opts.bound = Some(Rc::new(move |c| {
                    bindings.borrow_mut().push(c.get("handle").cloned())
                }));
                let shim = new_shim(opts, Rc::new(|_| {}));
                shim.bind(pending_claim());
                let (result, ()) = tokio::join!(shim.ensure(), async {
                    closed.next("hello").await;
                    closed.feed.fail("closed");
                });
                assert!(result.is_err());
                assert!(first.requests.try_recv().is_err());
                assert!(!shim.session_claim().unwrap().contains_key("handle"));
                let hello = json!({"endpoint":{"address":"local/actual"}});
                let (result, ()) =
                    tokio::join!(shim.ensure(), async {
                        let observe = late.next("hello").await;
                        tokio::time::sleep(Duration::from_millis(300)).await;
                        assert!(second.requests.try_recv().is_err());
                        late.reply(&observe, json!({
                        "capabilities":[], "endpoint":{"address":"local/kept","harness":"hook"}
                    }));
                        let request = second.next("hello").await;
                        assert_eq!(request["params"]["claim"]["handle"], "kept");
                        assert_eq!(*bound.borrow(), vec![None]);
                        second.reply(&request, hello.clone());
                        second.answer("status", json!({})).await;
                    });
                result.unwrap().close();
                let (result, ()) = tokio::join!(shim.ensure(), async {
                    let request = third.next("hello").await;
                    assert_eq!(request["params"]["claim"]["handle"], "kept");
                    third.reply(&request, hello.clone());
                });
                result.unwrap().close();
                assert_eq!(*bound.borrow(), vec![None, Some(json!("actual"))]);
            })
            .await;
    }

    #[tokio::test]
    async fn observation_timeout_sends_no_claim_and_the_next_attempt_observes_again() {
        tokio::task::LocalSet::new()
            .run_until(async {
                let (client, mut first) = Wire::pair();
                let (retry, mut second) = Wire::pair();
                let (silent, mut slow) = Wire::pair();
                let (observer, mut fresh) = Wire::pair();
                let mut opts = options(connections([client, retry]), pending_claim());
                opts.observer = Some(connections([silent, observer]));
                let shim = new_shim(opts, Rc::new(|_| {}));
                let began = tokio::time::Instant::now();
                let (result, _) = tokio::join!(shim.ensure(), slow.next("hello"));
                assert!(result.is_err());
                assert!(began.elapsed() >= Duration::from_millis(crate::client::CONNECT_BUDGET_MS));
                assert!(first.requests.try_recv().is_err());
                let (result, ()) = tokio::join!(shim.ensure(), async {
                    fresh.answer("hello", json!({
                        "capabilities":[], "endpoint":{"address":"local/kept","harness":"mcp"}
                    })).await;
                    let request = second.next("hello").await;
                    assert_eq!(request["params"]["claim"]["handle"], "kept");
                    second.reply(&request, json!({"endpoint":{"address":"local/kept"}}));
                    second.answer("status", json!({})).await;
                });
                result.unwrap().close();
            })
            .await;
    }

    #[tokio::test(flavor = "current_thread")]
    async fn resume_uses_bound_claim() {
        let local = tokio::task::LocalSet::new();
        local
            .run_until(async {
                let keys = json!({
                    "session": "env:team", "process": "pid:7:start", "process_key": "pid:7:u1", "harness_session": "thread"
                });
                for (deferred, claim) in [(false, keys.clone()), (true, keys), (true, json!({}))] {
                    let hellos = Rc::new(RefCell::new(Vec::new()));
                    let seen = hellos.clone();
                    let connect = broker(Rc::new(move |at, method, params| {
                        if method != "hello" {
                            return Ok(json!({}));
                        }
                        seen.borrow_mut().push(params.clone());
                        match at {
                            0 => Ok(json!({"token":"first"})),
                            1 => Err(("unauthorized", BROKER_STOPPING)),
                            2 if params.get("resume").is_some() => Err(("unauthorized", "expired")),
                            2 => Ok(json!({"token":"next"})),
                            _ => Err(("superseded", "retired")),
                        }
                    }));
                    let bound = claim.as_object().unwrap().clone();
                    let mut opts = options(connect, bound.clone());
                    if deferred {
                        opts.defer_claim = true;
                        opts.claim = json!({"session":"default"}).as_object().unwrap().clone();
                    }
                    let shim = new_shim(opts, Rc::new(|_| {}));
                    if deferred {
                        shim.bind(bound);
                    }
                    shim.ensure().await.unwrap().close();
                    let error = shim.call("whoami", json!({})).await.unwrap_err();
                    assert!(error.is_broker_stopping());
                    shim.ensure().await.unwrap().close();
                    for _ in 0..2 {
                        let reply = shim.call("whoami", json!({})).await;
                        assert!(matches!(reply, Err(CallError::Relay { code, .. }) if code == "superseded"));
                    }
                    let hellos = hellos.borrow();
                    assert_eq!(hellos.len(), 5);
                    assert_eq!(hellos[0]["claim"], claim);
                    assert_eq!(hellos[3]["claim"], claim);
                    for (i, token) in [(1, "first"), (2, "first"), (4, "next")] {
                        let resume = &hellos[i];
                        assert_eq!(resume["resume"], token);
                        assert_eq!(resume.get("session"), claim.get("session"));
                        assert_eq!(resume.get("process"), claim.get("process"));
                        assert_eq!(resume.get("process_key"), claim.get("process_key"));
                        assert_eq!(resume.get("instance"), hellos[0].get("instance"));
                        assert_eq!(resume.get("instance").is_some(), !deferred);
                        assert_eq!(
                            resume.get("harness_session").and_then(Value::as_str),
                            (!deferred).then_some("thread")
                        );
                    }
                }
            })
            .await;
    }

    #[tokio::test(flavor = "current_thread")]
    async fn relay_list_search_forwards_filters_and_keeps_offline_matches() {
        tokio::task::LocalSet::new()
            .run_until(async {
                let calls = Rc::new(RefCell::new(Vec::new()));
                let seen = calls.clone();
                let connect = broker(Rc::new(move |_, method, params| {
                    seen.borrow_mut().push(method.to_owned());
                    match method {
                        "hello" => Ok(json!({"capabilities":["agent_search"]})),
                        "whoami" => Ok(json!({"id":"a"})),
                        "list" if params["query"] == "index docs" => {
                            assert_eq!(
                                params,
                                &json!({"kind":"agent","query":"index docs","all":true,"historic":true})
                            );
                            Ok(json!({"endpoints":[{
                                "id":"a","address":"local/a","kind":"agent","harness":"cli",
                                "presence":"offline","title":"Index docs","cwd":"/work/docs"
                            }],"omitted":1}))
                        }
                        "list" => {
                            assert_eq!(
                                params,
                                &json!({"kind":"agent","query":"old","all":false,"historic":false})
                            );
                            Ok(json!({"endpoints":[],"omitted":0,"more_in_all":true}))
                        }
                        _ => Ok(json!({})),
                    }
                }));
                let mut opts = options(connect, Map::new());
                opts.env.insert("HOME".into(), "/work".into());
                let shim = new_shim(opts, Rc::new(|_| {}));
                let list = |args: Value| {
                    json!({"name":"relay_list","arguments":args})
                        .as_object()
                        .unwrap()
                        .clone()
                };
                let invalid = list(json!({"query":null,"contacts":true}));
                let result = shim.call_tool(&invalid).await;
                assert!(result.is_error);
                assert_eq!(
                    result.text,
                    "invalid_params: query cannot be combined with contacts"
                );
                assert!(calls.borrow().is_empty());
                let args = list(json!({"query":"index docs","all":true,"historic":true}));
                let result = shim.call_tool(&args).await;
                assert!(!result.is_error);
                assert_eq!(
                    result.text,
                    concat!(
                        "1 match (quoted text is agent-written)\n",
                        "local/a (you)  cli  offline  title \"Index docs\"  \"~/docs\"\n",
                        "1 more match. Narrow the query."
                    )
                );
                assert_eq!(calls.take(), ["hello", "status", "whoami", "list"]);
                let result = shim.call_tool(&list(json!({"query":"old"}))).await;
                assert!(!result.is_error);
                assert_eq!(
                    result.text,
                    "No matching agents. Offline or historic matches exist. Try all: true."
                );
                assert_eq!(calls.take(), ["whoami", "list"]);
            })
            .await;
    }

    #[tokio::test(flavor = "current_thread")]
    async fn relay_list_search_rechecks_support_and_rejects_unfiltered_replies() {
        tokio::task::LocalSet::new()
            .run_until(async {
                let calls = Rc::new(RefCell::new(Vec::new()));
                let seen = calls.clone();
                let connect = broker(Rc::new(move |at, method, params| {
                    seen.borrow_mut().push(method.to_owned());
                    match method {
                        "hello" if at == 0 => Ok(json!({"capabilities":["agent_search"]})),
                        "list" if params["query"] == "lost" => Err(("EOF", "lost reply")),
                        "list" => {
                            let mut result = json!({"endpoints":[{"address":"local/unfiltered"}]});
                            if params["query"] != "missing" {
                                result["omitted"] = params["query"].clone();
                            }
                            Ok(result)
                        }
                        _ => Ok(json!({})),
                    }
                }));
                let shim = new_shim(options(connect, Map::new()), Rc::new(|_| {}));
                for query in [
                    json!("missing"),
                    json!(-1),
                    json!(1.5),
                    json!("lost"),
                    json!("old"),
                ] {
                    let params = json!({"name":"relay_list","arguments":{"query":query}});
                    let result = shim.call_tool(params.as_object().unwrap()).await;
                    assert!(result.is_error);
                    assert_eq!(
                        result.text,
                        "unavailable: Agent search needs a newer local broker. Update the broker or use relay_list without query."
                    );
                }
                assert_eq!(
                    calls.take(),
                    [
                        "hello", "status", "whoami", "list", "whoami", "list", "whoami", "list",
                        "whoami", "list", "hello", "whoami"
                    ]
                );
            })
            .await;
    }

    #[tokio::test(flavor = "current_thread")]
    async fn only_valid_tools_report_and_each_hello_negotiates_again() {
        let local = tokio::task::LocalSet::new();
        local
            .run_until(async {
                let calls = Rc::new(RefCell::new(Vec::new()));
                let seen = calls.clone();
                let connect = broker(Rc::new(move |at, method, _| {
                    seen.borrow_mut().push(method.to_owned());
                    match method {
                        "hello" if at != 1 => Ok(json!({"capabilities":["first_tool_call"]})),
                        "inbox" => Ok(json!({"messages":[{
                            "id":"msg_1", "seq":1, "from":{"address":"local/a"},
                            "body":{"text":"hello"}
                        }]})),
                        _ => Ok(json!({})),
                    }
                }));
                let shim = new_shim(options(connect, Map::new()), Rc::new(|_| {}));
                let first = shim.ensure().await.unwrap();
                shim.line(INITIALIZE.as_bytes());
                shim.line(br#"{"id":1,"method":"tools/list"}"#);
                shim.line(br#"{"id":2,"method":"tools/call","params":{"name":"unknown"}}"#);
                for params in [
                    json!({"name":"relay_list","arguments":[]}),
                    json!({"name":"relay_send"}),
                    json!({"name":"relay_list","arguments":{"historic":"yes"}}),
                    json!({"name":"relay_peers","arguments":{"historic":"yes"}}),
                    json!({"name":"relay_rules","arguments":{"action":"why"}}),
                    json!({"name":"relay_objectives","arguments":{"limit":"bad"}}),
                ] {
                    assert!(shim.call_tool(params.as_object().unwrap()).await.is_error);
                }
                shim.clone().heartbeat().await;
                let mut failures = 0;
                shim.push_round(&mut failures).await.unwrap();
                assert_eq!(
                    calls.take(),
                    ["hello", "status", "whoami", "inbox", "injected"]
                );

                let objectives = json!({"name":"relay_objectives"});
                let reply = shim.call_tool(objectives.as_object().unwrap()).await;
                assert!(reply.text.contains("serves no objectives"));
                assert_eq!(calls.take(), ["first_tool_call"]);
                first.close();
                shim.call("whoami", json!({})).await.unwrap();
                assert_eq!(calls.take(), ["hello", "whoami"]);
                shim.ensure().await.unwrap().close();
                shim.call("whoami", json!({})).await.unwrap();
                assert_eq!(calls.take(), ["hello", "first_tool_call", "whoami"]);
            })
            .await;
    }

    #[test]
    fn a_close_during_reporting_reconnects_before_a_non_replayable_write() {
        let calls = Rc::new(RefCell::new(Vec::new()));
        let seen = calls.clone();
        let connect = broker(Rc::new(move |at, method, _| {
            if method == "hello" {
                return Ok(json!({"endpoint":{"id":"a"}, "capabilities":["first_tool_call"]}));
            }
            if method != "status" {
                seen.borrow_mut().push((at, method.to_owned()));
            }
            match (at, method) {
                (0, "first_tool_call") => Err(("EOF", "lost report")),
                (_, "link_accept") => Ok(json!({"endpoint":{"address":"local/a"},"parent":"p"})),
                _ => Ok(json!({})),
            }
        }));
        let out = serve_each(connect, Map::new(), &[INITIALIZE, ACCEPT]);
        assert_eq!(
            out[1]["result"]["content"][0]["text"],
            "local/a now sits under p as its worker"
        );
        assert_eq!(
            calls.take(),
            [
                (0, "first_tool_call".to_owned()),
                (1, "first_tool_call".to_owned()),
                (1, "link_accept".to_owned()),
            ]
        );
    }

    struct Wire {
        requests: tokio::sync::mpsc::UnboundedReceiver<Vec<u8>>,
        feed: Feed,
    }

    impl Wire {
        fn pair() -> (Client, Self) {
            let (client, requests, feed) = Client::framed();
            (client, Self { requests, feed })
        }

        async fn next(&mut self, method: &str) -> Value {
            let line = self.requests.recv().await.unwrap();
            let request: Value = serde_json::from_slice(&line).unwrap();
            assert_eq!(request["method"], method);
            request
        }

        fn reply(&self, request: &Value, result: Value) {
            self.feed.message(
                json!({"id":request["id"], "result":result})
                    .to_string()
                    .as_bytes(),
            );
        }

        fn refuse(&self, request: &Value, message: &str) {
            let reply = json!({
                "id":request["id"], "error":{"message":message, "data":{"code":"unauthorized"}}
            });
            self.feed.message(reply.to_string().as_bytes());
        }

        async fn answer(&mut self, method: &str, result: Value) {
            let request = self.next(method).await;
            self.reply(&request, result);
        }
    }

    fn connections<const N: usize>(clients: [Client; N]) -> Connect {
        let clients = RefCell::new(VecDeque::from(clients));
        Rc::new(move || {
            let client = clients.borrow_mut().pop_front().unwrap();
            Box::pin(async move { Ok(client) })
        })
    }

    #[tokio::test(flavor = "current_thread")]
    async fn concurrent_lists_wait_for_one_report_and_ignore_its_refusal() {
        let local = tokio::task::LocalSet::new();
        let test = local.run_until(async {
            let (client, mut wire) = Wire::pair();
            let opts = options(connections([client]), Map::new());
            let shim = new_shim(opts, Rc::new(|_| {}));
            let list = json!({"name":"relay_list"});
            let params = list.as_object().unwrap();
            let (a, b, ()) = tokio::join!(shim.call_tool(params), shim.call_tool(params), async {
                wire.answer("hello", json!({"capabilities":["first_tool_call"]}))
                    .await;
                wire.answer("status", json!({})).await;
                let report = wire.next("first_tool_call").await;
                assert_eq!(report["params"], json!({}));
                tokio::task::yield_now().await;
                assert!(wire.requests.is_empty());
                wire.refuse(&report, "diagnostic failed");
                let first = wire.next("whoami").await;
                let second = wire.next("whoami").await;
                wire.reply(&first, json!({}));
                wire.reply(&second, json!({}));
                for _ in 0..2 {
                    wire.answer("list", json!({"endpoints":[]})).await;
                }
            });
            for result in [a, b] {
                assert_eq!(result.text, "no agents on the relay");
            }
            assert!(wire.requests.is_empty());
        });
        tokio::time::timeout(Duration::from_secs(5), test)
            .await
            .unwrap();
    }

    #[tokio::test(flavor = "current_thread")]
    async fn join_bounds_a_stalled_report_only_on_the_joined_binding() {
        let local = tokio::task::LocalSet::new();
        let test = local.run_until(async {
            let (first, mut old) = Wire::pair();
            let (transient, mut join) = Wire::pair();
            let (second, mut new) = Wire::pair();
            let opts = options(connections([first, transient, second]), Map::new());
            let shim = new_shim(opts, Rc::new(|_| {}));
            let hello = json!({
                "endpoint":{"address":"local/a"}, "capabilities":["first_tool_call"]
            });
            let (opened, ()) = tokio::join!(shim.ensure(), async {
                old.answer("hello", hello.clone()).await;
                old.answer("status", json!({})).await;
            });
            opened.unwrap();
            let args = json!({"name":"relay_join"});
            let (result, start) = tokio::join!(shim.call_tool(args.as_object().unwrap()), async {
                let request = join.next("hello").await;
                assert_eq!(request["params"]["join"], json!({}));
                assert!(old.requests.is_empty());
                old.feed.fail("binding replaced");
                join.reply(&request, hello.clone());
                let start = tokio::time::Instant::now();
                new.answer("hello", hello).await;
                new.next("first_tool_call").await;
                start
            });
            assert!(start.elapsed() >= Duration::from_millis(900));
            assert!(result.text.starts_with("joined the relay as local/a"));
            assert!(join.requests.is_empty());
            let (reply, ()) = tokio::join!(
                shim.call("whoami", json!({})),
                new.answer("whoami", json!({}))
            );
            reply.unwrap();
        });
        tokio::time::timeout(Duration::from_millis(1800), test)
            .await
            .unwrap();
    }

    #[tokio::test(flavor = "current_thread")]
    async fn wake_retries_and_refreshes_self() {
        let local = tokio::task::LocalSet::new();
        let test = local.run_until(async {
            let (first, mut old) = Wire::pair();
            let (second, mut new) = Wire::pair();
            let mut opts = options(connections([first, second]), Map::new());
            opts.channels = true;
            let shim = new_shim(opts, Rc::new(|_| {}));
            let a = json!({"id":"a","kind":"agent","address":"local/tool","presence":"online"});
            let b =
                json!({"id":"b","kind":"agent","address":"local/coordinator","presence":"online"});
            let (opened, ()) = tokio::join!(shim.ensure(), async {
                old.answer("hello", json!({"endpoint":a, "token":"first"}))
                    .await;
                old.answer("status", json!({})).await;
            });
            opened.unwrap();
            shim.initialize(&Map::new());
            assert!(old.requests.is_empty());
            let init = json!({"capabilities":{"experimental":{"claude/channel":{}}}});
            shim.initialize(init.as_object().unwrap());
            let wake = old.next("wake").await;
            assert_eq!(wake["params"]["via"], "channels");
            shim.initialize(init.as_object().unwrap());
            shim.ensure().await.unwrap();
            assert!(old.requests.is_empty());
            let wake_pending = || {
                let state = shim.wake.borrow();
                state.as_ref().unwrap().pending.upgrade().is_some()
            };
            old.refuse(&wake, "try later");
            while wake_pending() {
                tokio::task::yield_now().await;
            }
            assert!(old.requests.is_empty());

            let ((), retry) = tokio::join!(shim.clone().heartbeat(), async {
                let retry = old.next("wake").await;
                assert_eq!(retry["params"], wake["params"]);
                old.answer("whoami", a.clone()).await;
                retry
            });
            let list = json!({"name":"relay_list"});
            let (listed, ()) = tokio::join!(shim.call_tool(list.as_object().unwrap()), async {
                old.answer("whoami", b.clone()).await;
                old.answer("list", json!({"endpoints":[a, b]})).await;
            });
            assert!(listed.text.contains("local/coordinator (you)"));
            assert!(!listed.text.contains("local/tool (you)"));
            assert_eq!(shim.me_view(), Some(b.clone()));

            let waiting = shim.clone();
            let late =
                tokio::task::spawn_local(async move { waiting.call("whoami", json!({})).await });
            let stale = old.next("whoami").await;
            let who = json!({"name":"relay_whoami"});
            let (result, pending) = tokio::join!(shim.call_tool(who.as_object().unwrap()), async {
                let request = old.next("whoami").await;
                old.refuse(&request, BROKER_STOPPING);
                let resume = new.next("hello").await;
                assert_eq!(resume["params"]["resume"], "first");
                new.reply(&resume, json!({"endpoint":b}));
                let pending = new.next("wake").await;
                assert_eq!(pending["params"], wake["params"]);
                new.answer("whoami", a.clone()).await;
                pending
            });
            assert!(result.text.starts_with("address: local/tool\n"));
            assert_eq!(shim.me_view(), Some(a.clone()));
            old.reply(&retry, json!({"changed":true}));
            old.reply(&stale, b.clone());
            late.await.unwrap().unwrap();
            assert_eq!(shim.me_view(), Some(a));
            shim.ensure().await.unwrap();
            assert!(new.requests.is_empty());
            new.reply(&pending, json!({"changed":false}));
            while wake_pending() {
                tokio::task::yield_now().await;
            }
            tokio::join!(shim.clone().heartbeat(), new.answer("whoami", b.clone()));
            assert_eq!(shim.me_view(), Some(b));
            assert!(new.requests.is_empty());
        });
        tokio::time::timeout(Duration::from_secs(5), test)
            .await
            .unwrap();
    }

    #[test]
    fn a_call_a_stopping_broker_refuses_is_made_again_on_a_new_connection() {
        let connections = Rc::new(Cell::new(0));
        let seen = connections.clone();
        let connect = broker(Rc::new(move |connection, method, _| {
            seen.set(seen.get().max(connection + 1));
            match (connection, method) {
                (0, "whoami") => Err(("unauthorized", BROKER_STOPPING)),
                (_, "whoami") => Ok(json!({ "address": "local/kept" })),
                _ => Ok(json!({})),
            }
        }));
        let out = serve_each(connect, Map::new(), &[INITIALIZE, WHOAMI]);
        let text = out[1]["result"]["content"][0]["text"].as_str();
        assert!(text.is_some_and(|text| text.starts_with("address: local/kept\n")));
        assert_eq!(connections.get(), 2);
    }

    #[test]
    fn a_connection_a_stopping_broker_refused_a_call_over_stays_open_for_its_other_answers() {
        let open_at_retry = Rc::new(Cell::new(None));
        let (seen, closed, opened) = (
            open_at_retry.clone(),
            Rc::new(Cell::new(false)),
            Rc::new(Cell::new(0)),
        );
        let connect: Connect = Rc::new(move || {
            let (seen, closed, at) = (seen.clone(), closed.clone(), opened.get());
            opened.set(at + 1);
            let (client, mut requests, feed) = Client::framed();
            tokio::task::spawn_local(async move {
                while let Some(line) = requests.recv().await {
                    let request: Value = serde_json::from_slice(&line).unwrap_or(Value::Null);
                    let reply = match (at, request["method"].as_str().unwrap_or_default()) {
                        (0, "whoami") => json!({
                            "id": request["id"],
                            "error": { "message": BROKER_STOPPING, "data": { "code": "unauthorized" } },
                        }),
                        (_, "whoami") => {
                            seen.set(Some(!closed.get()));
                            json!({ "id": request["id"], "result": { "address": "local/kept" } })
                        }
                        _ => json!({ "id": request["id"], "result": {} }),
                    };
                    feed.message(reply.to_string().as_bytes());
                }
                if at == 0 {
                    closed.set(true);
                }
            });
            Box::pin(async move { Ok(client) })
        });
        let out = serve_each(connect, Map::new(), &[INITIALIZE, WHOAMI]);
        let text = out[1]["result"]["content"][0]["text"].as_str();
        assert!(text.is_some_and(|text| text.starts_with("address: local/kept\n")));
        assert_eq!(open_at_retry.get(), Some(true));
    }

    #[test]
    fn a_stopping_broker_leaves_the_wake_ticket_for_the_next_connection() {
        let hellos = Rc::new(RefCell::new(Vec::new()));
        let seen = hellos.clone();
        let connect = broker(Rc::new(move |connection, method, params| {
            if method == "hello" {
                seen.borrow_mut().push(params["claim"]["ticket"].clone());
            }
            match (connection, method) {
                (0, _) => Err(("unauthorized", BROKER_STOPPING)),
                (_, "whoami") => Ok(json!({ "address": "local/kept" })),
                _ => Ok(json!({})),
            }
        }));
        let claim = json!({ "handle": "kept", "ticket": "t1" });
        let claim = claim.as_object().cloned().unwrap_or_default();
        let out = serve_each(connect, claim, &[INITIALIZE, WHOAMI, WHOAMI]);
        let text = out[2]["result"]["content"][0]["text"].as_str();
        assert!(text.is_some_and(|text| text.starts_with("address: local/kept\n")));
        assert_eq!(*hellos.borrow(), [json!("t1"), json!("t1")]);
    }
}
