//! One NDJSON JSON-RPC connection to the local broker.

use crate::tools::{get, js};
use scp_core::protocol::{CLI_NAME, PROTOCOL, broker_stopping};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::fs;
use std::io;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::UnixStream;
use tokio::net::unix::{OwnedReadHalf, OwnedWriteHalf};
use tokio::sync::{mpsc, oneshot};

pub(crate) const RETIRED_CLOSE: Duration = Duration::from_secs(5);
const SANDBOX_BLOCKED: &str = "the sandbox blocks the relay socket";
const AGENT_SEARCH: &str = "agent_search";

#[derive(Clone, Copy)]
pub enum SearchSurface {
    Cli,
    Mcp,
}

impl SearchSurface {
    fn unavailable(self) -> CallError {
        let message = match self {
            Self::Cli => format!(
                "{CLI_NAME} find needs a newer local broker. Update the broker or run {CLI_NAME} list."
            ),
            Self::Mcp => {
                "Agent search needs a newer local broker. Update the broker or use relay_list without query."
                    .into()
            }
        };
        CallError::relay("unavailable", message)
    }
}

/// a broker refusal (`code: message`) or a transport failure
#[derive(Debug, Clone, PartialEq)]
pub enum CallError {
    Relay {
        code: String,
        message: String,
        retry_after_s: Option<f64>,
    },
    Io(String),
}

impl CallError {
    pub fn relay(code: &str, message: impl Into<String>) -> Self {
        CallError::Relay {
            code: code.into(),
            message: message.into(),
            retry_after_s: None,
        }
    }

    /// what an Error's `message` says
    pub fn message(&self) -> &str {
        match self {
            CallError::Relay { message, .. } | CallError::Io(message) => message,
        }
    }

    pub fn is_relay(&self) -> bool {
        matches!(self, CallError::Relay { .. })
    }

    /// whether this is a stopping broker's refusal, which a client takes as a lost connection
    pub fn is_broker_stopping(&self) -> bool {
        matches!(self, CallError::Relay { code, message, .. } if broker_stopping(code, message))
    }

    pub fn is_sandbox_blocked(&self) -> bool {
        matches!(self, Self::Io(message) if message.starts_with(SANDBOX_BLOCKED))
    }

    pub(crate) fn check_replay(
        &self,
        method: &str,
        params: &Value,
        last: bool,
    ) -> Result<(), Self> {
        let keyed = KEYED.contains(&method)
            && params["client_id"]
                .as_str()
                .is_some_and(|id| !crate::render::strip_control(id).trim().is_empty());
        if self.is_broker_stopping() {
            if (method == "ask" && (!keyed || last)) || (method == "ask_wait" && last) {
                let sent = match (method, params["id"].as_str()) {
                    ("ask_wait", Some(id)) => format!("message {id} was sent"),
                    _ => "the message may have been sent".to_owned(),
                };
                return Err(Self::Io(format!(
                    "{sent}, but the wait was interrupted because the relay broker is stopping"
                )));
            }
            return Ok(());
        }
        if self.is_relay() {
            return Err(self.clone());
        }
        if keyed
            || IDEMPOTENT_WRITES.contains(&method)
            || is_broker_read(method, params)
            || (method == "injected"
                && params["stop"] != true
                && params["push"] != true
                && params.get("pending_stop").is_none())
        {
            Ok(())
        } else {
            Err(Self::Io(format!(
                "the outcome is unknown for {method} because the broker reply was lost"
            )))
        }
    }
}

/// Only reads can follow a reconnect to a different endpoint.
pub(crate) fn is_broker_read(method: &str, params: &Value) -> bool {
    match method {
        "inbox" => params["offer"] != true,
        "spawn_steers" => params["take"] != true,
        "group" => matches!(params["action"].as_str(), Some("ls" | "show")),
        "admin" => params["action"] == "ls",
        _ => READS.contains(&method),
    }
}

// The standalone shim builds without the objectives engine's method tables.
const READS: &[&str] = &[
    "agents",
    "cloud_status",
    "decisions",
    "hold_show",
    "holds",
    "list",
    "log",
    "message",
    "peek_who",
    "peers",
    "policy",
    "policy_check",
    "receipts",
    "rules",
    "snapshot",
    "topics",
    "whoami",
    "why",
    "obj_spaces",
    "obj_get",
    "obj_items",
    "obj_records",
    "obj_events",
    "obj_inbox",
    "obj_context",
    "obj_chat_messages",
    "obj_chats",
];
// ask_wait acknowledges the reply when it arrives.
const IDEMPOTENT_WRITES: &[&str] = &["ack", "ask_wait", "peek_set"];
const KEYED: &[&str] = &[
    "send",
    "ask",
    "publish",
    "obj_space_create",
    "obj_space_update",
    "obj_space_member",
    "obj_create",
    "obj_update",
    "obj_claim",
    "obj_release",
    "obj_put",
    "obj_rm",
    "obj_subscribe",
    "obj_inbox_mark",
    "obj_batch",
    "obj_ask",
    "obj_wake",
    "obj_chat_start",
    "obj_chat_send",
    "obj_chat_end",
    "obj_chat_reply",
];

/// the broker's longest request line, in bytes
pub const MAX_LINE: usize = 256 * 1024;
/// the longest line the broker may send back
const READ_CAP: usize = 64 * 1024 * 1024;
const CLOSED: &str = "the relay broker closed the connection";

type Reply = oneshot::Sender<Result<Value, CallError>>;
type LineReply = oneshot::Sender<Result<Vec<u8>, CallError>>;

enum Pending {
    Value(Reply),
    Line(LineReply),
}

impl Pending {
    fn fail(self, error: CallError) {
        match self {
            Pending::Value(reply) => {
                let _ = reply.send(Err(error));
            }
            Pending::Line(reply) => {
                let _ = reply.send(Err(error));
            }
        }
    }
}

enum Request {
    Hello,
    Search(SearchSurface),
    Other,
}

struct Inner {
    max_line: usize,
    next_id: Cell<u64>,
    agent_search: Cell<bool>,
    pending: RefCell<HashMap<u64, (Request, Pending)>>,
    closed: RefCell<Option<String>>,
    writer: RefCell<Option<mpsc::UnboundedSender<Vec<u8>>>>,
    retired_writer: RefCell<Option<mpsc::UnboundedSender<Vec<u8>>>>,
    notifications: RefCell<Option<mpsc::UnboundedSender<Vec<u8>>>>,
}

impl Inner {
    /// Stop accepting requests, but keep the socket open for replies already due.
    fn retire(self: &Rc<Self>) {
        let Some(writer) = self.writer.borrow_mut().take() else {
            return;
        };
        if self.pending.borrow().is_empty() {
            return;
        }
        *self.retired_writer.borrow_mut() = Some(writer);
        let weak = Rc::downgrade(self);
        tokio::task::spawn_local(async move {
            tokio::time::sleep(RETIRED_CLOSE).await;
            if let Some(inner) = weak.upgrade() {
                inner.fail(CLOSED);
            }
        });
    }

    fn fail(&self, error: &str) {
        self.writer.borrow_mut().take();
        self.retired_writer.borrow_mut().take();
        self.notifications.borrow_mut().take();
        if self.closed.borrow().is_some() {
            return;
        }
        *self.closed.borrow_mut() = Some(error.to_string());
        let pending: Vec<Pending> = self
            .pending
            .borrow_mut()
            .drain()
            .map(|(_, (_, reply))| reply)
            .collect();
        for reply in pending {
            reply.fail(CallError::Io(error.to_string()));
        }
    }

    fn dispatch(&self, line: &[u8]) -> Result<(), &'static str> {
        let message: Value = serde_json::from_slice(line)
            .map_err(|_| "the relay broker sent a line that is not JSON")?;
        if crate::tools::truthy(get(&message, "method")) {
            if let Some(sink) = self.notifications.borrow().as_ref() {
                let _ = sink.send(line.to_vec());
            }
            return Ok(());
        }
        let Some(id) = get(&message, "id").and_then(Value::as_u64) else {
            return Ok(());
        };
        let Some((request, reply)) = self.pending.borrow_mut().remove(&id) else {
            return Ok(());
        };
        if self.pending.borrow().is_empty() {
            self.retired_writer.borrow_mut().take();
        }
        let failed = match get(&message, "error").filter(|e| crate::tools::truthy(Some(e))) {
            Some(error) => {
                let data = get(error, "data");
                let code = match data.and_then(|d| get(d, "code")) {
                    None | Some(Value::Null) => "invalid_params".to_string(),
                    code => js(code),
                };
                Some(CallError::Relay {
                    code,
                    message: js(get(error, "message")),
                    retry_after_s: data
                        .and_then(|d| get(d, "retry_after"))
                        .and_then(Value::as_f64),
                })
            }
            None => match request {
                Request::Hello => {
                    self.agent_search.set(
                        message["result"]["capabilities"]
                            .as_array()
                            .is_some_and(|caps| caps.iter().any(|c| c == AGENT_SEARCH)),
                    );
                    None
                }
                Request::Search(surface) => {
                    let valid = message["result"]["omitted"]
                        .as_f64()
                        .is_some_and(|n| n >= 0.0 && n.fract() == 0.0);
                    (!valid).then(|| surface.unavailable())
                }
                Request::Other => None,
            },
        };
        match (reply, failed) {
            (reply, Some(error)) => reply.fail(error),
            (Pending::Value(reply), None) => {
                let _ = reply.send(Ok(get(&message, "result").cloned().unwrap_or(Value::Null)));
            }
            (Pending::Line(reply), None) => {
                let _ = reply.send(Ok(line.to_vec()));
            }
        }
        Ok(())
    }
}

/// what a framed connection's transport hands in: each message the other side sent, and the end of the connection
pub struct Feed {
    inner: Rc<Inner>,
}

impl Feed {
    /// one message as the other side sent it; one that is not JSON is dropped
    pub fn message(&self, text: &[u8]) {
        let _ = self.inner.dispatch(text);
    }

    /// ends the connection: each pending request and each later one fails with `error`
    pub fn fail(&self, error: &str) {
        self.inner.fail(error);
    }
}

pub type Connect = Rc<dyn Fn() -> crate::LocalFuture<'static, Result<Client, CallError>>>;

/// Only a local command opts in. Concurrent failures on the same connection share its replacement.
struct Reconnect {
    open: Connect,
    opening: tokio::sync::Mutex<()>,
    replacement: RefCell<Option<Rc<Client>>>,
    lost_ack: Cell<bool>,
}

impl Reconnect {
    async fn replace(&self, first: &Rc<Inner>) -> Result<Rc<Client>, CallError> {
        let _opening = self.opening.lock().await;
        if let Some(current) = self.replacement.borrow().as_ref()
            && !Rc::ptr_eq(first, &current.inner)
        {
            return Ok(current.clone());
        }
        first.retire();
        let next = Rc::new((self.open)().await?);
        *self.replacement.borrow_mut() = Some(next.clone());
        Ok(next)
    }
}

/// one connection to the broker; needs a tokio LocalSet, which runs its reader and writer
pub struct Client {
    inner: Rc<Inner>,
    reconnect: Option<Rc<Reconnect>>,
    /// what `hello` answers without asking the broker, for a connection already bound
    bound: RefCell<Option<Value>>,
}

impl Client {
    /// a connection to the socket at `path`, as is
    pub async fn connect(path: &Path) -> Result<Client, CallError> {
        Self::open(path)
            .await
            .map_err(|error| CallError::Io(connect_error(&error, path)))
    }

    async fn open(path: &Path) -> io::Result<Client> {
        let stream = UnixStream::connect(path).await?;
        let (read, write) = stream.into_split();
        let (tx, rx) = mpsc::unbounded_channel();
        let inner = Rc::new(Inner {
            max_line: MAX_LINE,
            next_id: Cell::new(1),
            agent_search: Cell::new(false),
            pending: RefCell::new(HashMap::new()),
            closed: RefCell::new(None),
            writer: RefCell::new(Some(tx)),
            retired_writer: RefCell::new(None),
            notifications: RefCell::new(None),
        });
        tokio::task::spawn_local(read_loop(inner.clone(), read));
        tokio::task::spawn_local(write_loop(inner.clone(), write, rx));
        Ok(Client {
            inner,
            reconnect: None,
            bound: RefCell::new(None),
        })
    }

    /// a connection whose transport frames each message itself, as the hub's WebSocket does: the lines to send, each ending in a
    /// newline, come out of the receiver, and what arrives goes in through the feed; no line cap applies
    pub fn framed() -> (Client, mpsc::UnboundedReceiver<Vec<u8>>, Feed) {
        let (tx, rx) = mpsc::unbounded_channel();
        let inner = Rc::new(Inner {
            max_line: usize::MAX,
            next_id: Cell::new(1),
            agent_search: Cell::new(false),
            pending: RefCell::new(HashMap::new()),
            closed: RefCell::new(None),
            writer: RefCell::new(Some(tx)),
            retired_writer: RefCell::new(None),
            notifications: RefCell::new(None),
        });
        (
            Client {
                inner: inner.clone(),
                reconnect: None,
                bound: RefCell::new(None),
            },
            rx,
            Feed { inner },
        )
    }

    pub fn reconnect_with(&mut self, open: Connect) {
        self.reconnect = Some(Rc::new(Reconnect {
            open,
            opening: tokio::sync::Mutex::new(()),
            replacement: RefCell::new(None),
            lost_ack: Cell::new(false),
        }));
    }

    fn replacement(&self) -> Option<Rc<Client>> {
        self.reconnect.as_ref()?.replacement.borrow().clone()
    }

    /// A replay cannot recover how many deliveries the first ack marked read.
    pub fn lost_ack(&self) -> bool {
        self.reconnect.as_ref().is_some_and(|r| r.lost_ack.get())
    }

    /// whether the connection is closed, by either side
    pub fn closed(&self) -> bool {
        let next = self.replacement();
        let current = next.as_deref().unwrap_or(self);
        current.inner.writer.borrow().is_none()
    }

    pub async fn request(&self, method: &str, params: Value) -> Result<Value, CallError> {
        self.request_with(method, params, Pending::Value).await
    }

    /// `request`, sent at once and answered with the whole reply line as the broker wrote it, for a caller that keeps its key order
    pub fn request_line(
        &self,
        method: &str,
        params: Value,
    ) -> impl std::future::Future<Output = Result<Vec<u8>, CallError>> + 'static {
        self.request_with(method, params, Pending::Line)
    }

    fn request_with<T: 'static>(
        &self,
        method: &str,
        params: Value,
        wrap: fn(oneshot::Sender<Result<T, CallError>>) -> Pending,
    ) -> impl std::future::Future<Output = Result<T, CallError>> + 'static {
        let current = self.replacement();
        let first = current.as_deref().unwrap_or(self);
        let (tx, rx) = oneshot::channel();
        let sent = first.send(method, &params, wrap(tx));
        let retry = self.reconnect.as_ref().map(|state| {
            (
                state.clone(),
                first.inner.clone(),
                method.to_owned(),
                params,
            )
        });
        async move {
            let lost = |_| Err(CallError::Io(CLOSED.into()));
            let queued = sent.is_ok();
            let result = match sent {
                Ok(()) => rx.await.unwrap_or_else(lost),
                Err(error) => Err(error),
            };
            let (Err(error), Some((state, first, method, params))) = (&result, retry) else {
                return result;
            };
            if queued || error.is_relay() {
                error.check_replay(&method, &params, false)?;
            }
            if queued && method == "ack" && !error.is_broker_stopping() {
                state.lost_ack.set(true);
            }
            let next = state.replace(&first).await?;
            let (tx, rx) = oneshot::channel();
            next.send(&method, &params, wrap(tx))?;
            let result = rx.await.unwrap_or_else(lost);
            if let Err(error) = &result {
                error.check_replay(&method, &params, true)?;
            }
            result
        }
    }

    /// the notification lines the broker sends from now on, as it wrote them; the stream ends when the connection does
    pub fn notifications(&self) -> mpsc::UnboundedReceiver<Vec<u8>> {
        if let Some(next) = self.replacement() {
            return next.notifications();
        }
        let (tx, rx) = mpsc::unbounded_channel();
        if self.inner.closed.borrow().is_none() {
            *self.inner.notifications.borrow_mut() = Some(tx);
        }
        rx
    }

    fn send(&self, method: &str, params: &Value, reply: Pending) -> Result<(), CallError> {
        if let Some(error) = self.inner.closed.borrow().clone() {
            return Err(CallError::Io(error));
        }
        let request = match method {
            "hello" => Request::Hello,
            "list" if params.get("query").is_some() => {
                // The CLI keeps the broker's key order. MCP requests decoded values.
                let surface = match &reply {
                    Pending::Line(_) => SearchSurface::Cli,
                    Pending::Value(_) => SearchSurface::Mcp,
                };
                if !self.inner.agent_search.get() {
                    return Err(surface.unavailable());
                }
                Request::Search(surface)
            }
            _ => Request::Other,
        };
        let id = self.inner.next_id.get();
        self.inner.next_id.set(id + 1);
        let mut line =
            json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }).to_string();
        if line.len() > self.inner.max_line {
            return Err(CallError::relay(
                "too_large",
                format!(
                    "the request is {} bytes as JSON, over the broker's {MAX_LINE} byte line limit (control characters count 6 bytes each once escaped)",
                    line.len()
                ),
            ));
        }
        line.push('\n');
        self.inner.pending.borrow_mut().insert(id, (request, reply));
        let sent = self
            .inner
            .writer
            .borrow()
            .as_ref()
            .is_some_and(|writer| writer.send(line.into_bytes()).is_ok());
        if !sent {
            self.inner.pending.borrow_mut().remove(&id);
            return Err(CallError::Io(
                "the connection to the relay broker is closed".into(),
            ));
        }
        Ok(())
    }

    /// `hello` with the protocol and local capabilities, then `fields`
    pub async fn hello(&self, fields: Map<String, Value>) -> Result<Value, CallError> {
        if let Some(bound) = self.bound.borrow().clone() {
            return Ok(bound);
        }
        self.request("hello", hello_params(fields)).await
    }

    /// every later `hello` answers `reply`: this connection is already bound, by the hello that gave it
    pub fn keep_hello(&self, reply: Value) {
        *self.bound.borrow_mut() = Some(reply);
    }

    /// `hello`, answered with the whole reply line as the broker wrote it
    pub fn hello_line(
        &self,
        fields: Map<String, Value>,
    ) -> impl std::future::Future<Output = Result<Vec<u8>, CallError>> + 'static {
        self.request_line("hello", hello_params(fields))
    }

    /// ends the connection once what was written is flushed
    pub fn close(&self) {
        if let Some(next) = self.replacement() {
            next.close();
        }
        self.inner.writer.borrow_mut().take();
    }
}

fn hello_params(fields: Map<String, Value>) -> Value {
    let mut params = Map::new();
    params.insert("protocol".into(), PROTOCOL.into());
    params.insert(
        "capabilities".into(),
        json!([scp_core::address::LOCAL_ADDRESSES, AGENT_SEARCH]),
    );
    params.extend(fields);
    Value::Object(params)
}

impl Drop for Client {
    fn drop(&mut self) {
        self.close();
    }
}

async fn read_loop(inner: Rc<Inner>, mut read: OwnedReadHalf) {
    let mut buffer: Vec<u8> = Vec::new();
    let mut chunk = vec![0u8; 64 * 1024];
    loop {
        let n = match read.read(&mut chunk).await {
            Ok(0) => return inner.fail(CLOSED),
            Ok(n) => n,
            Err(error) => return inner.fail(&error.to_string()),
        };
        let start = buffer.len();
        buffer.extend_from_slice(&chunk[..n]);
        let mut from = 0;
        let mut scan = start;
        while let Some(at) = buffer[scan..].iter().position(|b| *b == b'\n') {
            let end = scan + at;
            if end - from > READ_CAP {
                return inner.fail("the relay broker sent a line over the size cap");
            }
            let line = &buffer[from..end];
            if !line.iter().all(u8::is_ascii_whitespace)
                && let Err(error) = inner.dispatch(line)
            {
                return inner.fail(error);
            }
            from = end + 1;
            scan = from;
        }
        buffer.drain(..from);
        if buffer.len() > READ_CAP {
            return inner.fail("the relay broker sent a line over the size cap");
        }
    }
}

async fn write_loop(
    inner: Rc<Inner>,
    mut write: OwnedWriteHalf,
    mut lines: mpsc::UnboundedReceiver<Vec<u8>>,
) {
    while let Some(line) = lines.recv().await {
        if let Err(error) = write.write_all(&line).await {
            inner.fail(&error.to_string());
            return;
        }
    }
    let _ = write.shutdown().await;
}

pub fn errno_code(error: &io::Error) -> Option<&'static str> {
    Some(match error.raw_os_error()? {
        libc::EPERM => "EPERM",
        libc::EACCES => "EACCES",
        libc::ENOENT => "ENOENT",
        libc::EAGAIN => "EAGAIN",
        libc::ECONNREFUSED => "ECONNREFUSED",
        libc::ENOTSOCK => "ENOTSOCK",
        libc::ENOTDIR => "ENOTDIR",
        libc::ETIMEDOUT => "ETIMEDOUT",
        libc::ECONNRESET => "ECONNRESET",
        libc::EPIPE => "EPIPE",
        libc::EHOSTUNREACH => "EHOSTUNREACH",
        libc::ENETUNREACH => "ENETUNREACH",
        libc::EADDRNOTAVAIL => "EADDRNOTAVAIL",
        libc::ENAMETOOLONG => "ENAMETOOLONG",
        libc::EINVAL => "EINVAL",
        _ => return None,
    })
}

/// a failed connect as Node words it: `connect ENOENT <path>`
fn connect_error(error: &io::Error, path: &Path) -> String {
    match errno_code(error) {
        Some(code) => format!("connect {code} {}", path.display()),
        None => error.to_string(),
    }
}

/// `path` with `.` and `..` resolved lexically, as `path.resolve` does
pub fn normalize(path: &Path) -> PathBuf {
    let mut result = PathBuf::new();
    for part in path.components() {
        match part {
            Component::CurDir => (),
            Component::ParentDir => {
                if result.file_name().is_some_and(|name| name != "..") {
                    result.pop();
                } else if !path.is_absolute() {
                    result.push("..");
                }
            }
            _ => result.push(part),
        }
    }
    if result.as_os_str().is_empty() {
        result.push(".");
    }
    result
}

/// `$SCP_DIR`, else `$XDG_STATE_HOME/scp`, else ~/.local/state/scp
pub fn relay_dir(env: &HashMap<String, String>) -> PathBuf {
    let nonempty = |key: &str| env.get(key).filter(|v| !v.is_empty()).cloned();
    if let Some(dir) = nonempty("SCP_DIR") {
        return PathBuf::from(dir);
    }
    let state = nonempty("XDG_STATE_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            let home = nonempty("HOME")
                .map(PathBuf::from)
                .or_else(std::env::home_dir)
                .unwrap_or_default();
            home.join(".local/state")
        });
    normalize(&state.join("scp"))
}

/// the broker's socket: inside the relay dir unless that is too long for a unix socket, then a per-user, per-dir directory under /tmp
pub fn socket_path(dir: &Path) -> PathBuf {
    let inside = normalize(&dir.join("relay.sock"));
    if inside.as_os_str().as_encoded_bytes().len() <= 100 {
        return inside;
    }
    let hash = Sha256::digest(dir.as_os_str().as_encoded_bytes());
    // SAFETY: getuid cannot fail
    let uid = unsafe { libc::getuid() };
    PathBuf::from(format!(
        "/tmp/scp-{uid}-{}/relay.sock",
        hex::encode(&hash[..6])
    ))
}

/// whether `path` is a directory of this user's, not a link, that nobody else may write: where a socket can be trusted
pub fn own_private_dir(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|meta| {
        // SAFETY: getuid cannot fail
        meta.is_dir()
            && meta.uid() == unsafe { libc::getuid() }
            && meta.permissions().mode() & 0o022 == 0
    })
}

fn boot_time() -> u64 {
    #[cfg(target_os = "macos")]
    {
        let mut boot = libc::timeval {
            tv_sec: 0,
            tv_usec: 0,
        };
        let mut size = std::mem::size_of_val(&boot);
        let mut mib = [libc::CTL_KERN, libc::KERN_BOOTTIME];
        // SAFETY: sysctl writes at most `size` bytes into `boot`
        let done = unsafe {
            libc::sysctl(
                mib.as_mut_ptr(),
                2,
                (&mut boot as *mut libc::timeval).cast(),
                &mut size,
                std::ptr::null_mut(),
                0,
            )
        };
        if done == 0 { boot.tv_sec as u64 } else { 0 }
    }
    #[cfg(not(target_os = "macos"))]
    {
        fs::read_to_string("/proc/stat")
            .ok()
            .and_then(|s| {
                s.lines().find_map(|l| {
                    l.strip_prefix("btime ")
                        .and_then(|v| v.trim().parse::<u64>().ok())
                })
            })
            .unwrap_or(0)
    }
}

/// whether the broker for `dir` runs: its lock names a live process that took it since this boot
fn broker_live(dir: &Path) -> bool {
    let Ok(content) = fs::read_to_string(dir.join("broker.lock")) else {
        return false;
    };
    let mut fields = content.split(':');
    let Some(pid) = fields
        .next()
        .and_then(|v| v.trim().parse::<i32>().ok())
        .filter(|pid| *pid > 0)
    else {
        return false;
    };
    if let Some(started) = fields.next().and_then(|v| v.trim().parse::<u64>().ok())
        && started < boot_time().saturating_sub(60)
    {
        return false;
    }
    // SAFETY: signal 0 only probes the process
    unsafe {
        libc::kill(pid, 0) == 0 || io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
    }
}

/// how long a connect keeps trying: a busy or restarting broker, or one it started
pub const CONNECT_BUDGET_MS: u64 = 12_000;
const RETRY_MIN_MS: f64 = 50.0;
const RETRY_MAX_MS: f64 = 400.0;
/// what a full listen backlog or a broker restarting between unlink and listen answers
const TRANSIENT: [&str; 3] = ["ECONNREFUSED", "EAGAIN", "ENOENT"];
/// environment markers of a sandbox that may refuse unix sockets
const SANDBOX_MARKERS: [&str; 2] = ["CODEX_SANDBOX", "CODEX_SANDBOX_NETWORK_DISABLED"];

/// the pause before try `attempt + 1`: doubling from the least, up to half again in jitter, never above the most or `left`
pub fn retry_delay(attempt: u32, left: f64, random: f64) -> f64 {
    let base = RETRY_MAX_MS.min(RETRY_MIN_MS * 2f64.powi(attempt.min(16) as i32));
    left.min(RETRY_MAX_MS)
        .min(base * (1.0 + random / 2.0))
        .max(0.0)
}

/// starts the broker, or says why it could not
pub type Start = Rc<dyn Fn() -> Result<(), CallError>>;

/// a connection to the broker for `dir`, starting it once with `start` when it is not running
pub async fn connect_broker(dir: &Path, start: Option<Rc<dyn Fn()>>) -> Result<Client, CallError> {
    let start = start.map(|start| -> Start {
        Rc::new(move || {
            start();
            Ok(())
        })
    });
    connect_or_start(dir, start).await
}

/// [`connect_broker`] with a start that can fail, which ends the connect with its error
pub async fn connect_or_start(dir: &Path, start: Option<Start>) -> Result<Client, CallError> {
    connect_within(dir, start, CONNECT_BUDGET_MS).await
}

/// [`connect_or_start`], trying for `budget` ms
pub async fn connect_within(
    dir: &Path,
    start: Option<Start>,
    budget: u64,
) -> Result<Client, CallError> {
    let path = socket_path(dir);
    let parent = path.parent().map(Path::to_path_buf).unwrap_or_default();
    let refuse = |code: &str| {
        CallError::Io(format!(
            "{SANDBOX_BLOCKED} ({code}); allow {} or run outside the sandbox",
            path.display()
        ))
    };
    let sandboxed = SANDBOX_MARKERS
        .iter()
        .any(|key| std::env::var_os(key).is_some_and(|v| !v.is_empty()));
    let deadline = Instant::now() + Duration::from_millis(budget);
    let mut started = false;
    let mut attempt = 0u32;
    loop {
        let failure = match Client::open(&path).await {
            Ok(client) => {
                if own_private_dir(&parent) {
                    return Ok(client);
                }
                client.close();
                return Err(CallError::Io(format!(
                    "{} is a link, not this user's, or writable by others; refusing the relay socket in it",
                    parent.display()
                )));
            }
            Err(error) => error,
        };
        let code = errno_code(&failure);
        let reason = connect_error(&failure, &path);
        if let Some(code @ ("EPERM" | "EACCES")) = code {
            return Err(refuse(code));
        }
        let live = broker_live(dir);
        if live && sandboxed && code != Some("ENOENT") {
            return Err(refuse(code.unwrap_or("refused")));
        }
        if !live && !started {
            let Some(start) = &start else {
                return Err(CallError::Io(format!(
                    "no relay broker at {} ({reason})",
                    path.display()
                )));
            };
            start()?;
            started = true;
        }
        let left = deadline
            .saturating_duration_since(Instant::now())
            .as_secs_f64()
            * 1000.0;
        if left <= 0.0 || (live && !code.is_some_and(|c| TRANSIENT.contains(&c))) {
            if !live {
                return Err(CallError::Io(format!(
                    "the relay broker did not start within {budget} ms ({reason})"
                )));
            }
            return Err(CallError::Io(format!(
                "the relay broker is running but did not accept a connection within {budget} ms ({}): it is busy; {CLI_NAME} status shows it",
                code.unwrap_or(&reason)
            )));
        }
        let pause = retry_delay(attempt, left, rand::random::<f64>());
        tokio::time::sleep(Duration::from_secs_f64(pause / 1000.0)).await;
        attempt += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use scp_core::protocol::BROKER_STOPPING;

    #[test]
    fn a_local_close_prevents_reuse_before_eof() {
        let (client, _requests, _feed) = Client::framed();
        assert!(!client.closed());
        client.close();
        assert!(client.closed());
    }

    #[test]
    fn a_lost_answer_replays_reads_on_any_endpoint() {
        let lost = CallError::Io("lost answer".into());
        for method in ["list", "peers", "decisions", "obj_get"] {
            assert!(is_broker_read(method, &json!({})), "{method}");
            assert_eq!(lost.check_replay(method, &json!({}), false), Ok(()));
        }
    }

    #[test]
    fn a_lost_answer_replays_idempotent_writes_but_not_counters_or_audits() {
        let lost = CallError::Io("lost answer".into());
        for method in ["ack", "injected", "peek_set"] {
            assert_eq!(lost.check_replay(method, &json!({}), false), Ok(()));
        }
        for method in ["status", "title", "rules_set", "peek"] {
            assert!(lost.check_replay(method, &json!({}), false).is_err());
        }
        for params in [json!({ "push": true }), json!({ "stop": true })] {
            assert!(lost.check_replay("injected", &params, false).is_err());
        }
    }

    #[test]
    fn a_pending_stop_retries_a_stopping_refusal_but_not_a_lost_answer() {
        let lost = CallError::Io("lost answer".into());
        let stopped = CallError::relay("unauthorized", BROKER_STOPPING);
        let receipt = json!({ "seqs": [1], "hold": "h" });
        assert_eq!(lost.check_replay("injected", &receipt, false), Ok(()));
        for push in [false, true] {
            let mut pending = json!({ "session_id": "s", "seqs": [1], "hold": "h" });
            if push {
                pending["push"] = json!(true);
            }
            let params = json!({ "seqs": [], "hold": null, "pending_stop": pending });
            assert_eq!(stopped.check_replay("injected", &params, false), Ok(()));
            let error = lost.check_replay("injected", &params, false).unwrap_err();
            assert!(error.message().contains("outcome is unknown for injected"));
        }
    }

    #[test]
    fn only_reads_can_replay_across_endpoints() {
        let lost = CallError::Io("lost answer".into());
        for method in ["list", "peers", "inbox", "spawn_steers", "obj_get"] {
            assert!(is_broker_read(method, &json!({})));
            assert_eq!(lost.check_replay(method, &json!({}), false), Ok(()));
        }
        let keyed = json!({"client_id":"one"});
        for method in ["send", "ask", "publish", "obj_create"] {
            assert!(!is_broker_read(method, &keyed));
            assert_eq!(lost.check_replay(method, &keyed, false), Ok(()));
        }
        for method in ["ack", "injected", "ask_wait", "peek_set"] {
            assert!(!is_broker_read(method, &json!({})));
            assert_eq!(lost.check_replay(method, &json!({}), false), Ok(()));
        }
        assert!(!is_broker_read("inbox", &json!({"offer":true})));
        assert!(!is_broker_read("spawn_steers", &json!({"take":true})));
        assert!(is_broker_read("group", &json!({"action":"show"})));
        assert!(!is_broker_read("group", &json!({"action":"create"})));
        assert!(is_broker_read("admin", &json!({"action":"ls"})));
        assert!(!is_broker_read("admin", &json!({"action":"grant"})));
    }

    #[test]
    fn an_interrupted_wait_names_the_message_when_known() {
        let stopped = CallError::relay("unauthorized", BROKER_STOPPING);
        let ask = json!({ "client_id": "one", "wait_s": 30 });
        assert_eq!(stopped.check_replay("ask", &ask, false), Ok(()));
        let error = stopped.check_replay("ask", &ask, true).unwrap_err();
        assert!(error.message().contains("message may have been sent"));
        assert!(error.message().contains("wait was interrupted"));
        let error = stopped
            .check_replay("ask_wait", &json!({ "id": "msg_1" }), true)
            .unwrap_err();
        assert!(error.message().contains("msg_1 was sent"));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn replacing_a_connection_leaves_an_outstanding_write_to_its_answer() {
        tokio::task::LocalSet::new()
            .run_until(async {
                let (mut client, mut first, feed) = Client::framed();
                let (next, mut second, next_feed) = Client::framed();
                let next = RefCell::new(Some(next));
                client.reconnect_with(Rc::new(move || {
                    let client = next.take().unwrap();
                    Box::pin(async move { Ok(client) })
                }));
                let write = client.request_line("link_accept", json!({ "id": "r" }));
                let read = client.request_line("list", json!({}));
                first.recv().await.unwrap();
                first.recv().await.unwrap();
                let refusal = json!({
                    "id": 2,
                    "error": { "message": BROKER_STOPPING, "data": { "code": "unauthorized" } }
                });
                feed.message(refusal.to_string().as_bytes());
                let answer = br#"{"id":1,"result":{"ok":true}}"#;
                let broker = async {
                    let line = second.recv().await.unwrap();
                    let request: Value = serde_json::from_slice(&line).unwrap();
                    assert_eq!(request["method"], "list");
                    assert!(!first.is_closed());
                    next_feed.message(answer);
                    feed.message(answer);
                    assert!(first.is_closed());
                };
                let (read, write, ()) = tokio::join!(read, write, broker);
                assert_eq!(read.unwrap(), answer.to_vec());
                assert_eq!(write.unwrap(), answer.to_vec());
            })
            .await;
    }

    #[tokio::test(flavor = "current_thread")]
    async fn resume_forwards_session_and_process() {
        for extra in [
            json!({"session":"env:team", "process":"pid:7:start", "instance":"shim", "harness_session":"thread"}),
            json!({"session":"env:team", "process":"pid:7:start"}),
            json!({}),
        ] {
            let (client, mut requests, feed) = Client::framed();
            let mut fields = extra.as_object().unwrap().clone();
            fields.insert("resume".into(), json!("token"));
            let mut expected = fields.clone();
            expected.insert("protocol".into(), PROTOCOL.into());
            expected.insert(
                "capabilities".into(),
                json!(["local_addresses", "agent_search"]),
            );
            let (hello, ()) = tokio::join!(client.hello(fields), async {
                let line = requests.recv().await.unwrap();
                let request: Value = serde_json::from_slice(&line).unwrap();
                assert_eq!(request["method"], "hello");
                assert_eq!(request["params"], Value::Object(expected));
                feed.message(
                    json!({"id":request["id"], "result":{}})
                        .to_string()
                        .as_bytes(),
                );
            });
            assert_eq!(hello, Ok(json!({})));
        }
    }

    #[test]
    fn retries_double_with_jitter_under_the_cap() {
        assert_eq!(retry_delay(0, 10_000.0, 0.0), 50.0);
        assert_eq!(retry_delay(1, 10_000.0, 1.0), 150.0);
        assert_eq!(retry_delay(5, 10_000.0, 1.0), 400.0);
        assert_eq!(retry_delay(0, 20.0, 0.5), 20.0);
        assert_eq!(retry_delay(40, -5.0, 0.5), 0.0);
    }

    #[test]
    fn the_socket_moves_to_tmp_when_its_path_is_too_long() {
        assert_eq!(
            socket_path(Path::new("/a/./b/../scp")),
            PathBuf::from("/a/scp/relay.sock")
        );
        let long = PathBuf::from(format!("/{}", "x".repeat(120)));
        assert!(socket_path(&long).starts_with("/tmp"));
        let env: HashMap<String, String> =
            [("XDG_STATE_HOME".to_string(), "/s".to_string())].into();
        assert_eq!(relay_dir(&env), PathBuf::from("/s/scp"));
    }

    #[test]
    fn a_refusal_carries_its_code_and_retry() {
        let inner = Inner {
            max_line: MAX_LINE,
            next_id: Cell::new(1),
            agent_search: Cell::new(false),
            pending: RefCell::new(HashMap::new()),
            closed: RefCell::new(None),
            writer: RefCell::new(None),
            retired_writer: RefCell::new(None),
            notifications: RefCell::new(None),
        };
        let (tx, mut rx) = oneshot::channel();
        inner
            .pending
            .borrow_mut()
            .insert(3, (Request::Other, Pending::Value(tx)));
        let line = br#"{"jsonrpc":"2.0","id":3,"error":{"code":-32000,"message":"slow down","data":{"code":"rate_limited","retry_after":2}}}"#;
        assert_eq!(inner.dispatch(line), Ok(()));
        assert_eq!(
            rx.try_recv().ok(),
            Some(Err(CallError::Relay {
                code: "rate_limited".into(),
                message: "slow down".into(),
                retry_after_s: Some(2.0)
            }))
        );
        assert!(inner.dispatch(b"nope").is_err());
    }

    #[test]
    fn a_line_reply_and_a_notification_come_as_the_broker_wrote_them() {
        let (sink, mut events) = mpsc::unbounded_channel();
        let inner = Inner {
            max_line: MAX_LINE,
            next_id: Cell::new(1),
            agent_search: Cell::new(false),
            pending: RefCell::new(HashMap::new()),
            closed: RefCell::new(None),
            writer: RefCell::new(None),
            retired_writer: RefCell::new(None),
            notifications: RefCell::new(Some(sink)),
        };
        let (tx, mut rx) = oneshot::channel();
        inner
            .pending
            .borrow_mut()
            .insert(4, (Request::Other, Pending::Line(tx)));
        let event = br#"{"jsonrpc":"2.0","method":"fleet","params":{"z":1,"a":2}}"#;
        let reply = br#"{"jsonrpc":"2.0","id":4,"result":{"z":1,"a":2}}"#;
        assert_eq!(inner.dispatch(event), Ok(()));
        assert_eq!(inner.dispatch(reply), Ok(()));
        assert_eq!(rx.try_recv().ok(), Some(Ok(reply.to_vec())));
        assert_eq!(events.try_recv().ok(), Some(event.to_vec()));
        inner.fail("gone");
        assert!(events.try_recv().is_err());
    }
}
