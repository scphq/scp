use std::future::Future;
use std::io;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use serde_json::{Map, Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::{Mutex, Notify, mpsc, watch};
use tokio::task::JoinSet;
use tokio::time::Instant;

use crate::core::{Core, Holder, NamedLock, SharedCore, log};
use crate::hooks::{HookCalls, HookHandler};
use crate::paths::{BrokerLock, Paths};
use crate::proto::{Limits, RpcError};

pub const MAX_LINE: usize = 256 * 1024;
const MAX_PENDING: usize = 32;
const OUTBOUND_CAP: usize = 4 * 1024 * 1024;
const PARTIAL_LINE_TIMEOUT: Duration = Duration::from_secs(30);
const SWEEP_INTERVAL: Duration = Duration::from_secs(600);
/// how often the broker runs the wake hooks of hibernated endpoints and broker wakes that are due
const PRESENCE_PASS: Duration = Duration::from_secs(60);
/// how often held judge verdicts are swept
const JUDGE_PASS: Duration = Duration::from_secs(2);
/// how long a `last_seen` the store keeps may stay unwritten
const TOUCH_PASS: Duration = Duration::from_secs(1);
/// how long shutdown waits for the core, the chores and the connections before it stops without them
const SHUTDOWN_WAIT: Duration = Duration::from_secs(3);
/// how long the core may stay held before the broker logs who took it last
const CORE_HELD_WARN: Duration = Duration::from_secs(2);

pub struct BrokerOptions {
    pub paths: Paths,
    pub limits: Limits,
    pub policy_file: PathBuf,
    pub idle: Duration,
    pub env: std::collections::BTreeMap<String, String>,
    pub engine: crate::store::Engine,
}

pub struct Broker {
    listener: UnixListener,
    pub core: SharedCore,
    paths: Paths,
    lock: BrokerLock,
    socket_inode: u64,
    idle: Duration,
    hook: Option<Arc<dyn HookHandler>>,
    task: Option<crate::tasks::Task>,
    approvals: Arc<AtomicBool>,
}

impl Broker {
    /// Serves the `hook` RPC through `handler`, and operators and permission prompts, advertising "hook" and "approvals".
    pub fn with_hook(mut self, handler: Arc<dyn HookHandler>) -> Self {
        self.approvals.store(true, Ordering::SeqCst);
        self.hook = Some(handler);
        self
    }

    pub async fn start(options: BrokerOptions) -> io::Result<Self> {
        options.paths.prepare().await?;
        let lock = BrokerLock::acquire(&options.paths.lock).await?;
        let result = Self::initialize(options).await;
        match result {
            Ok((listener, core, paths, idle, socket_inode, task, approvals)) => Ok(Self {
                listener,
                core,
                paths,
                idle,
                lock,
                socket_inode,
                hook: None,
                task,
                approvals,
            }),
            Err(error) => {
                lock.release().await;
                Err(error)
            }
        }
    }

    async fn initialize(
        options: BrokerOptions,
    ) -> io::Result<(
        UnixListener,
        SharedCore,
        Paths,
        Duration,
        u64,
        Option<crate::tasks::Task>,
        Arc<AtomicBool>,
    )> {
        let store = options
            .engine
            .open(&options.paths.database)
            .map_err(io::Error::other)?;
        let mut core = Core::new(
            store,
            options.limits,
            options.paths.clone(),
            options.policy_file,
        )
        .await
        .map_err(io::Error::other)?;
        let bridge = crate::bridge::startup_bridge(&options.env, &options.paths.dir, log)
            .map(|config| crate::bridge::Bridge::attach(config, &mut core));
        let cli = crate::launch::cli_launch(&options.env, &options.paths.dir);
        crate::objectives::configure(&mut core, &options.env, cli.as_deref())
            .await
            .map_err(io::Error::other)?;
        if let Some(cli) = &cli {
            core.wakers
                .set_builtin(crate::wake::Wakers::builtin_for(cli));
        }
        let task = cli
            .or_else(|| crate::launch::path_cli(&options.env))
            .or_else(|| crate::launch::runs_natively(crate::tasks::CLAUDE_BG_VERB).then(Vec::new))
            .map(|cli| crate::tasks::Task {
                cli,
                dir: options.paths.dir.clone(),
                every: crate::tasks::claude_bg_every(&options.env),
                env: options.env.clone(),
            });
        core.federation.env = options.env;
        core.sweep().await.map_err(io::Error::other)?;
        tokio::fs::set_permissions(
            &options.paths.database,
            std::fs::Permissions::from_mode(0o600),
        )
        .await?;
        match tokio::fs::remove_file(&options.paths.socket).await {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
        let listener = UnixListener::bind(&options.paths.socket)?;
        if let Err(error) = tokio::fs::set_permissions(
            &options.paths.socket,
            std::fs::Permissions::from_mode(0o600),
        )
        .await
        {
            let _ = tokio::fs::remove_file(&options.paths.socket).await;
            return Err(error);
        }
        let inode = tokio::fs::symlink_metadata(&options.paths.socket)
            .await?
            .ino();
        let approvals = core.approvals.clone();
        let core = Arc::new(Mutex::new(core));
        {
            let shared = core.clone();
            crate::objectives::spawn(&shared, &mut *core.named("startup:objectives").await);
        }
        if let Some(bridge) = bridge {
            bridge.spawn(core.clone());
        }
        Ok((
            listener,
            core,
            options.paths,
            options.idle,
            inode,
            task,
            approvals,
        ))
    }

    async fn owns_socket(&self) -> bool {
        self.lock.owned().await
            && tokio::fs::symlink_metadata(&self.paths.socket)
                .await
                .is_ok_and(|meta| meta.ino() == self.socket_inode)
    }

    pub async fn run(mut self, shutdown: impl Future<Output = ()>) -> io::Result<()> {
        tokio::pin!(shutdown);
        let (stop, stopping) = watch::channel(false);
        let mut connections = JoinSet::new();
        let mut idle_since = Instant::now();
        let mut ownership = tokio::time::interval(Duration::from_secs(2));
        let (restart, stop_waiters, bridge, holder) = {
            let core = self.core.named("startup").await;
            (
                core.federation.restart.clone(),
                core.state.stopping.clone(),
                core.bridge(),
                core.state.holder.clone(),
            )
        };
        let wakers = crate::wake::attach(&self.core).await;
        let mut chores = tokio::spawn(chores(self.core.clone(), stopping.clone()));
        let watchdog = tokio::spawn(watchdog(
            self.core.clone(),
            holder.clone(),
            stopping.clone(),
            log,
        ));
        let running = crate::tasks::TaskPid::default();
        let tasks = self
            .task
            .take()
            .map(|task| crate::tasks::attach(task, running.clone()));
        let mut task_connections = std::collections::HashSet::new();
        let result = loop {
            let users = connections.len() - task_connections.len();
            let deadline = if users == 0 && !self.idle.is_zero() {
                idle_since + self.idle
            } else {
                Instant::now() + Duration::from_secs(86400)
            };
            tokio::select! {
                _ = &mut shutdown => break Ok(()),
                _ = restart.notified() => break Ok(()),
                _ = tokio::time::sleep_until(deadline), if users == 0 && !self.idle.is_zero() => break Ok(()),
                _ = ownership.tick() => {
                    if !self.owns_socket().await { break Ok(()); }
                },
                joined = connections.join_next_with_id(), if !connections.is_empty() => {
                    let id = match joined {
                        Some(Ok((id, ()))) => id,
                        Some(Err(error)) => {
                            tracing::error!(%error, "connection task failed");
                            error.id()
                        }
                        None => continue,
                    };
                    if !task_connections.remove(&id) && connections.len() == task_connections.len() { idle_since = Instant::now(); }
                }
                accepted = self.listener.accept() => match accepted {
                    Ok((stream, _)) => {
                        let task = running.is(stream.peer_cred().ok().and_then(|cred| cred.pid()));
                        let core = self.core.clone();
                        let stopping = stopping.clone();
                        let hook = self.hook.clone();
                        let handle = connections.spawn(async move { serve_connection(stream, core, stopping, hook, task).await; });
                        if task { task_connections.insert(handle.id()); }
                    }
                    Err(error) => break Err(error),
                }
            }
        };
        let deadline = Instant::now() + SHUTDOWN_WAIT;
        if let Some(bridge) = &bridge {
            bridge.stop();
        }
        match tokio::time::timeout(SHUTDOWN_WAIT / 3, self.core.named("shutdown")).await {
            Ok(mut core) => {
                core.state.closing = true;
                if let Some(external) = &core.obj.external {
                    external
                        .closing
                        .store(true, std::sync::atomic::Ordering::SeqCst);
                }
            }
            Err(_) => log(&format!(
                "relay broker: the core stayed busy at shutdown ({}); stopping without it",
                shutdown_holder(&holder)
            )),
        }
        stop_waiters.notify_waiters();
        let _ = stop.send(true);
        if tokio::time::timeout_at(deadline, &mut chores)
            .await
            .is_err()
        {
            chores.abort();
            let _ = chores.await;
        }
        watchdog.abort();
        let _ = watchdog.await;
        wakers.abort();
        let _ = wakers.await;
        if let Some(tasks) = tasks {
            tasks.abort();
            let _ = tasks.await;
        }
        let drain = async { while connections.join_next().await.is_some() {} };
        if tokio::time::timeout_at(deadline, drain).await.is_err() {
            connections.abort_all();
            while connections.join_next().await.is_some() {}
        }
        if let Ok(core) =
            tokio::time::timeout(SHUTDOWN_WAIT / 3, self.core.named("shutdown:flush")).await
            && let Err(error) = core.store.flush().await
        {
            tracing::error!(%error, "touch write failed");
        }
        if self.owns_socket().await {
            let _ = tokio::fs::remove_file(&self.paths.socket).await;
        }
        self.lock.release().await;
        if self.paths.socket != self.paths.dir.join("relay.sock")
            && let Some(parent) = self.paths.socket.parent()
        {
            let _ = tokio::fs::remove_dir(parent).await;
        }
        result
    }
}

/// The broker's timed passes: due wakes, the judge sweep and retention. They take the core lock off the accept loop, so a busy core
/// never keeps a connection waiting in the listen backlog.
async fn chores(core: SharedCore, mut stopping: watch::Receiver<bool>) {
    let mut sweeper = tokio::time::interval(SWEEP_INTERVAL);
    sweeper.tick().await;
    let mut presence = tokio::time::interval(PRESENCE_PASS);
    let mut judge = tokio::time::interval(JUDGE_PASS);
    let mut touches = tokio::time::interval(TOUCH_PASS);
    touches.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            _ = stopping.changed() => return,
            _ = touches.tick() => {
                if let Err(error) = core.named("flush").await.store.flush().await {
                    tracing::error!(%error, "touch write failed");
                }
            },
            _ = presence.tick() => {
                let core = core.named("presence").await;
                if let Err(error) = core.store.flush().await {
                    tracing::error!(%error, "touch write failed");
                }
                match core.wakeable().await {
                    Ok(ids) => for id in ids { core.wakers.kick(&id); },
                    Err(error) => tracing::error!(%error, "wake pass failed"),
                }
            },
            _ = judge.tick() => {
                if let Err(error) = core.named("judge_sweep").await.judge_sweep().await {
                    tracing::error!(%error, "judge sweep failed");
                }
            },
            _ = sweeper.tick() => {
                if let Err(error) = core.named("sweep").await.sweep().await {
                    tracing::error!(%error, "sweep failed");
                }
            },
        }
        if *stopping.borrow() {
            return;
        }
    }
}

fn shutdown_holder(holder: &Holder) -> String {
    match holder.last() {
        Some((name, at)) => format!("{name}, {} s ago", at.elapsed().as_secs()),
        None => "unknown".into(),
    }
}

/// Sample without joining the mutex queue. A handoff to an unnamed holder between samples
/// can extend the measured duration past the last recorded holder's release.
async fn watchdog(
    core: SharedCore,
    holder: Arc<Holder>,
    mut stopping: watch::Receiver<bool>,
    report: impl Fn(&str),
) {
    let mut check = tokio::time::interval(Duration::from_millis(100));
    check.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut warned: Option<(String, Instant)> = None;
    let mut free = holder.last().map_or_else(Instant::now, |(_, at)| at);
    loop {
        tokio::select! {
            _ = stopping.changed() => return,
            _ = check.tick() => {}
        }
        let now = Instant::now();
        let current = if core.try_lock().is_ok() {
            free = now;
            None
        } else {
            Some(
                holder
                    .last()
                    .filter(|(_, at)| *at >= free)
                    .unwrap_or_else(|| ("an unknown holder".into(), free)),
            )
        };
        if warned == current {
            continue;
        }
        if let Some((name, at)) = warned.take() {
            let end = current.as_ref().map_or(now, |(_, next)| *next);
            let event = if current.is_some() {
                "changed hands"
            } else {
                "is free again"
            };
            report(&format!(
                "relay broker: the core {event} after {} ms (last taken by {name})",
                end.saturating_duration_since(at).as_millis()
            ));
        }
        if let Some((name, at)) = current
            && now.saturating_duration_since(at) >= CORE_HELD_WARN
        {
            report(&format!(
                "relay broker: the core has been held for {} s, last taken by {name}; every request waits behind it",
                CORE_HELD_WARN.as_secs()
            ));
            warned = Some((name, at));
        }
    }
}

#[derive(Default)]
pub struct LineReader {
    pending: Vec<u8>,
}

impl LineReader {
    pub fn buffered(&self) -> usize {
        self.pending.len()
    }

    pub fn push(&mut self, chunk: &[u8]) -> (Vec<String>, bool) {
        let mut lines = Vec::new();
        for part in chunk.split_inclusive(|byte| *byte == b'\n') {
            let complete = part.last() == Some(&b'\n');
            let bytes = if complete {
                &part[..part.len() - 1]
            } else {
                part
            };
            if self.pending.len() + bytes.len() > MAX_LINE {
                return (lines, true);
            }
            self.pending.extend_from_slice(bytes);
            if complete {
                let line = String::from_utf8_lossy(&self.pending).into_owned();
                self.pending.clear();
                if !line.trim().is_empty() {
                    lines.push(line);
                }
            }
        }
        (lines, false)
    }
}

pub struct Request {
    pub id: Option<Value>,
    pub method: String,
    pub params: Map<String, Value>,
}

#[derive(Clone, Copy, Default)]
pub(crate) struct ClientOffer {
    pub(crate) legacy: bool,
    pub(crate) agent_search: bool,
}

impl ClientOffer {
    pub(crate) fn from_hello(params: &Map<String, Value>) -> Self {
        let offers = |name: &str| {
            params
                .get("capabilities")
                .and_then(Value::as_array)
                .is_some_and(|caps| caps.iter().any(|c| c == name))
        };
        Self {
            legacy: !offers(scp_core::address::LOCAL_ADDRESSES),
            agent_search: offers(crate::search::AGENT_SEARCH),
        }
    }
}

pub(crate) fn advertise_hook(result: &mut Value) {
    crate::hooks::advertise(result);
    // Without objectives, the hook would otherwise follow agent_search.
    if let Some(caps) = result["capabilities"].as_array_mut()
        && let Some(at) = caps.iter().position(|c| c == crate::search::AGENT_SEARCH)
    {
        caps[at..].rotate_left(1);
    }
}

/// Replace only unpaired surrogate escapes, which JSON allows and serde refuses.
fn mend_surrogates(line: &str, replacement: &str) -> Option<String> {
    let hex = |at: usize| {
        line.get(at..at + 6)
            .filter(|e| e.starts_with("\\u"))
            .and_then(|e| u16::from_str_radix(&e[2..], 16).ok())
    };
    let bytes = line.as_bytes();
    let mut out = String::with_capacity(line.len());
    let (mut i, mut mended) = (0, false);
    while i < bytes.len() {
        if bytes[i] != b'\\' {
            let next = line[i..].chars().next()?;
            out.push(next);
            i += next.len_utf8();
            continue;
        }
        match hex(i) {
            Some(0xD800..=0xDBFF)
                if hex(i + 6).is_some_and(|low| (0xDC00..=0xDFFF).contains(&low)) =>
            {
                out.push_str(&line[i..i + 12]);
                i += 12;
            }
            Some(0xD800..=0xDFFF) => {
                out.push_str(replacement);
                mended = true;
                i += 6;
            }
            _ => {
                let end = (i + 2).min(line.len());
                out.push_str(line.get(i..end)?);
                i = end;
            }
        }
    }
    mended.then_some(out)
}

/// How deep a request's JSON may nest: the parser's own recursion limit.
const JSON_DEPTH_MAX: usize = 127;

/// The answer to a line that is not JSON. One whose only fault is a number past the double range or nesting past [`JSON_DEPTH_MAX`]
/// is a request no call may carry (SPEC 5.2), refused `invalid_params` under its own id; anything else is a parse error.
fn unparsable(line: &str, error: &serde_json::Error) -> Value {
    #[derive(serde::Deserialize)]
    struct Head {
        id: Option<Value>,
    }
    let error = error.to_string();
    let message = if error.starts_with("recursion limit exceeded") {
        format!("a request nests at most {JSON_DEPTH_MAX} deep")
    } else if error.starts_with("number out of range") {
        "a number is out of range".to_owned()
    } else {
        return RpcError::parse().frame(Value::Null);
    };
    if serde_json::from_str::<serde::de::IgnoredAny>(line).is_err() {
        return RpcError::parse().frame(Value::Null);
    }
    let id = serde_json::from_str::<Head>(line)
        .ok()
        .and_then(|head| head.id)
        .filter(|id| id.is_string() || id.is_number())
        .unwrap_or(Value::Null);
    RpcError::invalid_params(message).frame(id)
}

fn invalid_unicode_request(line: &str) -> Option<Value> {
    let mut request: Value = serde_json::from_str(&mend_surrogates(line, "\\u0000")?).ok()?;
    if request["method"].as_str()?.starts_with("obj_") {
        return Some(request);
    }
    if request["method"] != "list" || request["params"].get("query").is_none() {
        return None;
    }
    // Two replacements distinguish a malformed query from a literal NUL elsewhere.
    let other: Value = serde_json::from_str(&mend_surrogates(line, "\\u0001")?).ok()?;
    if request["params"]["query"] == other["params"]["query"] {
        return None;
    }
    request["params"]["query"] = Value::Null;
    Some(request)
}

pub fn parse_request(line: &str) -> Result<Request, Value> {
    let parsed = serde_json::from_str::<Value>(line)
        .or_else(|error| invalid_unicode_request(line).ok_or(error));
    let value: Value = parsed.map_err(|error| unparsable(line, &error))?;
    let object = value.as_object().ok_or_else(|| {
        RpcError::invalid_request("a request is a JSON object").frame(Value::Null)
    })?;
    let id = object.get("id").cloned();
    let reply_id = id.clone().unwrap_or(Value::Null);
    if !reply_id.is_null() && !reply_id.is_string() && !reply_id.is_number() {
        return Err(
            RpcError::invalid_request("a request id is a string or a number").frame(Value::Null),
        );
    }
    let method = object
        .get("method")
        .and_then(Value::as_str)
        .ok_or_else(|| {
            RpcError::invalid_request("a request needs a method").frame(reply_id.clone())
        })?;
    let params = match object.get("params") {
        None | Some(Value::Null) => Map::new(),
        Some(Value::Object(params)) => params.clone(),
        _ => return Err(RpcError::invalid_request("params is an object").frame(reply_id)),
    };
    Ok(Request {
        id,
        method: method.to_owned(),
        params,
    })
}

#[derive(Clone)]
struct Output {
    tx: mpsc::UnboundedSender<Vec<u8>>,
    queued: Arc<AtomicUsize>,
    failed: Arc<Notify>,
    /// the last frame went: whatever a request still in flight answers is dropped; held while a frame is queued
    sealed: Arc<std::sync::Mutex<bool>>,
    /// the hello did not announce `local_addresses`: a client before SPEC 1.1, which reads local addresses as `me/`
    legacy: Arc<std::sync::atomic::AtomicBool>,
    /// a hello succeeded: a later one never changes `legacy`
    greeted: Arc<std::sync::atomic::AtomicBool>,
}

impl Output {
    /// a fleet event for a watcher; false, sending nothing, when it would overrun the output cap
    fn send_event(&self, mut frame: Value) -> bool {
        if self.legacy.load(Ordering::SeqCst) {
            scp_core::address::legacy_addresses(&mut frame);
        }
        let Ok(mut bytes) = serde_json::to_vec(&frame) else {
            return true;
        };
        bytes.push(b'\n');
        let queued = self.queued.load(Ordering::Relaxed);
        if queued == 0 || queued.saturating_add(bytes.len()) <= OUTBOUND_CAP {
            self.send(frame);
            return true;
        }
        false
    }

    /// the single `lagged` notice a watcher gets in place of the event at `at` that would have overrun the output cap
    fn lagged(&self, at: Value) {
        let queued = self.queued.load(Ordering::Relaxed);
        let lagged = json!({"jsonrpc": "2.0", "method": "fleet", "params": {"at": at, "type": "lagged", "queued_bytes": queued}});
        if let Ok(mut bytes) = serde_json::to_vec(&lagged) {
            bytes.push(b'\n');
            self.queued.fetch_add(bytes.len(), Ordering::Relaxed);
            if let Err(error) = self.tx.send(bytes) {
                self.queued.fetch_sub(error.0.len(), Ordering::Relaxed);
                self.failed.notify_one();
            }
        }
    }

    fn send(&self, frame: Value) {
        let sealed = self.sealed.lock().unwrap_or_else(|e| e.into_inner());
        if !*sealed {
            self.enqueue(frame);
        }
    }

    /// queues `frame` as the connection's last: nothing after it is sent
    fn seal(&self, frame: Value) {
        let mut sealed = self.sealed.lock().unwrap_or_else(|e| e.into_inner());
        if !*sealed {
            self.enqueue(frame);
            *sealed = true;
        }
    }

    fn enqueue(&self, mut frame: Value) {
        if self.legacy.load(Ordering::SeqCst) {
            scp_core::address::legacy_addresses(&mut frame);
        }
        let Ok(mut bytes) = serde_json::to_vec(&frame) else {
            return;
        };
        bytes.push(b'\n');
        let old = self.queued.fetch_add(bytes.len(), Ordering::Relaxed);
        if old > 0 && old.saturating_add(bytes.len()) > OUTBOUND_CAP {
            self.queued.fetch_sub(bytes.len(), Ordering::Relaxed);
            self.failed.notify_one();
            return;
        }
        if let Err(error) = self.tx.send(bytes) {
            self.queued.fetch_sub(error.0.len(), Ordering::Relaxed);
            self.failed.notify_one();
        }
    }
}

/// serves one connection; `task` marks the broker's own task process, whose human-scoped changes are the broker's
pub(crate) async fn serve_connection(
    stream: UnixStream,
    core: SharedCore,
    mut stopping: watch::Receiver<bool>,
    hook: Option<Arc<dyn HookHandler>>,
    task: bool,
) {
    let (events, mut fleet) = mpsc::unbounded_channel::<Value>();
    let (conn, closed) = {
        let mut core = core.named("connect").await;
        let conn = core.state.connect();
        let connection = core.state.connections.get_mut(&conn);
        let closed = connection.map(|c| {
            c.events = Some(events);
            c.task = task;
            c.closed.clone()
        });
        (conn, closed.unwrap_or_default())
    };
    let closing = closed.notified();
    tokio::pin!(closing);
    closing.as_mut().enable();
    let (mut reader, mut writer) = stream.into_split();
    let (tx, mut rx) = mpsc::unbounded_channel::<Vec<u8>>();
    let queued = Arc::new(AtomicUsize::new(0));
    let failed = Arc::new(Notify::new());
    let output = Output {
        tx,
        queued: queued.clone(),
        failed: failed.clone(),
        sealed: Arc::new(std::sync::Mutex::new(false)),
        legacy: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        greeted: Arc::new(std::sync::atomic::AtomicBool::new(false)),
    };
    let writer_failed = failed.clone();
    let writer_task = tokio::spawn(async move {
        while let Some(bytes) = rx.recv().await {
            if writer.write_all(&bytes).await.is_err() {
                writer_failed.notify_one();
                return;
            }
            queued.fetch_sub(bytes.len(), Ordering::Relaxed);
        }
        let _ = writer.shutdown().await;
    });
    let mut lines = LineReader::default();
    let mut requests = JoinSet::new();
    let mut chunk = [0u8; 64 * 1024];
    let mut partial_since: Option<Instant> = None;
    let mut too_large = false;
    let hooks = hook.as_ref().map(|_| {
        let output = output.clone();
        HookCalls::new(core.clone(), conn, move |frame| output.send(frame))
    });
    let mut not_plain = false;
    'connection: loop {
        if *stopping.borrow() {
            break;
        }
        if too_large && requests.is_empty() {
            output.send(RpcError::too_large().frame(Value::Null));
            break;
        }
        let deadline = partial_since.unwrap_or_else(Instant::now) + PARTIAL_LINE_TIMEOUT;
        tokio::select! {
            _ = &mut closing => break,
            _ = stopping.changed() => break,
            _ = failed.notified() => break,
            _ = requests.join_next(), if !requests.is_empty() => {},
            Some(event) = fleet.recv() => {
                let at = event["params"]["at"].clone();
                if !output.send_event(event) {
                    let mut core = core.named("watch:lagged").await;
                    let Some(connection) = core.state.connections.get_mut(&conn) else { break };
                    connection.watching = false;
                    // an operator that cannot keep up is closed, which withdraws its prompts; it gets no fleet notice
                    if connection.mode == crate::state::Mode::Operator {
                        break;
                    }
                    output.lagged(at);
                    while fleet.try_recv().is_ok() {}
                }
            }
            _ = tokio::time::sleep_until(deadline), if partial_since.is_some() && !too_large => {
                output.send(RpcError::invalid_request("the request line was not finished in time").frame(Value::Null));
                break;
            }
            read = reader.read(&mut chunk), if !too_large => {
                let size = match read { Ok(0) | Err(_) => break, Ok(size) => size };
                let (batch, over_cap) = lines.push(&chunk[..size]);
                if over_cap && let Some(c) = core.named("oversize").await.state.connections.get_mut(&conn) {
                    c.ended = true;
                }
                if lines.buffered() == 0 || !batch.is_empty() { partial_since = None; }
                if lines.buffered() > 0 && partial_since.is_none() { partial_since = Some(Instant::now()); }
                for line in batch {
                    while requests.len() >= MAX_PENDING {
                        tokio::select! {
                            _ = &mut closing => break 'connection,
                            _ = stopping.changed() => break 'connection,
                            _ = failed.notified() => break 'connection,
                            _ = requests.join_next() => {},
                        }
                    }
                    let request = match parse_request(&line) {
                        Ok(request) => request,
                        Err(frame) => { output.send(frame); continue; }
                    };
                    if request.method == "hello" { not_plain |= crate::hooks::not_plain(&request.params); }
                    if let (Some(handler), Some(calls)) = (&hook, &hooks)
                        && matches!(request.method.as_str(), "hook" | "hook_commit")
                    {
                        let (handler, calls, output, plain) = (handler.clone(), calls.clone(), output.clone(), !not_plain);
                        requests.spawn(async move {
                            let result = calls.dispatch(handler, plain, &request.method, &request.params, request.id.is_some()).await;
                            if let Some(id) = request.id {
                                output.send(match result {
                                    Ok(result) => json!({"jsonrpc":"2.0", "id":id, "result":result}),
                                    Err(error) => error.frame(id),
                                });
                            }
                        });
                        continue;
                    }
                    let guard = tokio::select! {
                        _ = &mut closing => break 'connection,
                        _ = stopping.changed() => break 'connection,
                        _ = failed.notified() => break 'connection,
                        guard = core.clone().lock_owned() => guard,
                    };
                    let core = core.clone();
                    let output = output.clone();
                    let advertise = hook.is_some() && request.method == "hello";
                    let hello = request.method == "hello";
                    if hello && !output.greeted.load(Ordering::SeqCst) {
                        let offer = ClientOffer::from_hello(&request.params);
                        output.legacy.store(offer.legacy, Ordering::SeqCst);
                    }
                    requests.spawn(async move {
                        let mut result = Core::execute(core, guard, conn, request.method, request.params).await;
                        if advertise && let Ok(result) = &mut result { advertise_hook(result); }
                        if hello && result.is_ok() { output.greeted.store(true, Ordering::SeqCst); }
                        if let Some(id) = request.id {
                            output.send(match result {
                                Ok(result) => json!({"jsonrpc":"2.0", "id":id, "result":result}),
                                Err(error) => error.frame(id),
                            });
                        }
                    });
                }
                too_large = over_cap;
            }
        }
    }
    if let Some(calls) = &hooks {
        calls.close();
    }
    {
        let mut core = core.named("disconnect").await;
        if let Some(frame) = core
            .state
            .connections
            .get_mut(&conn)
            .and_then(|c| c.farewell.take())
        {
            output.seal(frame);
        }
        core.state.closing |= *stopping.borrow();
        core.disconnect(conn).await;
    }
    while requests.join_next().await.is_some() {}
    drop(output);
    let mut writer_task = writer_task;
    if tokio::time::timeout(Duration::from_secs(2), &mut writer_task)
        .await
        .is_err()
    {
        writer_task.abort();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::sqlite::SqliteStore;
    use crate::store::{Row, SqlValue, Storage, StorageOrigin, StoreResult, Transaction};
    use async_trait::async_trait;

    struct PausedStore {
        inner: Arc<dyn Storage>,
        handle: &'static str,
        written: Notify,
        finish: Notify,
    }

    impl PausedStore {
        fn new(inner: Arc<dyn Storage>, handle: &'static str) -> Arc<Self> {
            Arc::new(Self {
                inner,
                handle,
                written: Notify::new(),
                finish: Notify::new(),
            })
        }

        async fn wait_for_insert(&self, core: &SharedCore) {
            tokio::time::timeout(Duration::from_secs(2), self.written.notified())
                .await
                .expect("hello wrote inside transaction");
            assert!(core.try_lock().is_err(), "hello released the core");
        }
    }

    #[async_trait]
    impl Storage for PausedStore {
        fn origin(&self) -> StorageOrigin {
            self.inner.origin()
        }

        async fn all(&self, statement: &str, params: &[SqlValue]) -> StoreResult<Vec<Row>> {
            let Some(transaction) = crate::store::active(self) else {
                return self.inner.all(statement, params).await;
            };
            let rows = transaction.lock().await.all(statement, params).await?;
            if statement.starts_with("INSERT INTO endpoints ")
                && rows
                    .iter()
                    .any(|row| crate::core::text(row, "handle") == Some(self.handle))
            {
                self.written.notify_one();
                self.finish.notified().await;
            }
            Ok(rows)
        }

        async fn read(&self, statement: &str, params: &[SqlValue]) -> StoreResult<Vec<Row>> {
            self.inner.read(statement, params).await
        }

        async fn begin(&self) -> StoreResult<Box<dyn Transaction>> {
            self.inner.begin().await
        }
    }

    async fn call(client: &mut UnixStream, id: u64, method: &str, params: Value) -> Value {
        use tokio::io::AsyncBufReadExt;
        let frame = json!({"jsonrpc":"2.0","id":id,"method":method,"params":params});
        client
            .write_all(format!("{frame}\n").as_bytes())
            .await
            .expect("write");
        let mut line = String::new();
        tokio::time::timeout(
            Duration::from_secs(5),
            tokio::io::BufReader::new(&mut *client).read_line(&mut line),
        )
        .await
        .expect("response in time")
        .expect("read");
        serde_json::from_str(&line).expect("response JSON")
    }

    #[tokio::test]
    async fn the_task_connection_hibernates_as_the_broker_and_the_human_as_itself() {
        let dir = std::env::temp_dir().join(format!("scp-task-by-{:032x}", rand::random::<u128>()));
        tokio::fs::create_dir(&dir).await.expect("directory");
        let paths = Paths::new(dir.clone());
        let store = Arc::new(SqliteStore::open(&paths.database).expect("store"));
        let mut core = Core::new(
            store.clone(),
            Limits::default(),
            paths,
            dir.join("policy.json"),
        )
        .await
        .expect("core");
        core.wakers
            .set_builtin(crate::wake::Wakers::builtin_for(&["/usr/bin/true".into()]));
        let core = Arc::new(Mutex::new(core));
        let (_stop, stopping) = watch::channel(false);
        let open = |task: bool| {
            let (server, client) = UnixStream::pair().expect("socket pair");
            tokio::spawn(serve_connection(
                server,
                core.clone(),
                stopping.clone(),
                None,
                task,
            ));
            client
        };
        let mut agent = open(false);
        let hello = call(
            &mut agent,
            1,
            "hello",
            json!({"protocol":"scp/1","capabilities":["local_addresses"],"claim":{"handle":"worker"}}),
        )
        .await;
        assert_eq!(
            hello["result"]["endpoint"]["address"], "local/worker",
            "{hello}"
        );
        let mut by = Vec::new();
        for (task, id) in [(false, 10), (true, 20)] {
            let mut human = open(task);
            let hello = call(
                &mut human,
                id,
                "hello",
                json!({"protocol":"scp/1","capabilities":["local_addresses"],"human":true}),
            )
            .await;
            assert!(hello.get("result").is_some(), "{hello}");
            for (step, wake) in [(1, "claude-bg"), (2, "none")] {
                let done = call(
                    &mut human,
                    id + step,
                    "hibernate",
                    json!({"endpoint":"local/worker","wake":wake}),
                )
                .await;
                assert!(done.get("result").is_some(), "{done}");
            }
            let rows = store
                .read("SELECT event, detail FROM audit WHERE event IN ('hibernate','unhibernate') ORDER BY id", &[])
                .await
                .expect("audit");
            by = rows
                .iter()
                .map(|row| {
                    let detail: Value =
                        serde_json::from_str(crate::core::text(row, "detail").unwrap_or("{}"))
                            .expect("detail");
                    format!(
                        "{} {}",
                        crate::core::text(row, "event").unwrap_or(""),
                        detail["by"].as_str().unwrap_or("")
                    )
                })
                .collect();
        }
        assert_eq!(
            by,
            [
                "hibernate local/",
                "unhibernate local/",
                "hibernate broker",
                "unhibernate broker"
            ]
        );
        tokio::fs::remove_dir_all(dir).await.ok();
    }

    #[tokio::test]
    async fn planned_drain_preserves_connected_rows() {
        use crate::core::{integer, now_ms, text};
        for mode in ["eof", "drain", "signal"] {
            let dir =
                std::env::temp_dir().join(format!("scp-drain-{:016x}", rand::random::<u64>()));
            tokio::fs::create_dir(&dir).await.expect("dir");
            let paths = Paths::new(dir.clone());
            let store = Arc::new(SqliteStore::open(&paths.database).expect("store"));
            let core = Core::new(
                store.clone(),
                Limits::default(),
                paths,
                dir.join("policy.json"),
            )
            .await
            .expect("core");
            let shared = Arc::new(Mutex::new(core));
            let (stop, stopping) = watch::channel(false);
            let (socket, mut client) = UnixStream::pair().expect("sockets");
            let task = tokio::spawn(serve_connection(
                socket,
                shared.clone(),
                stopping,
                None,
                false,
            ));
            let hello = call(&mut client,1,"hello",json!({"protocol":"scp/1","claim":{"handle":"tool","harness":"claude-code","session":"warm","process":format!("pid:{}:surface",std::process::id())}})).await;
            let id = hello["result"]["endpoint"]["id"].as_str().expect("bound");
            let wake = call(&mut client, 2, "wake", json!({"via":"claude-inbox"})).await;
            assert!(wake.get("result").is_some(), "{wake}");
            store.all("UPDATE endpoints SET hook_seen = ?,status_state = 'working' WHERE handle = 'tool'",&[SqlValue::Int(now_ms()-1_801_000)]).await.expect("stale");
            client
                .write_all(b"{\"id\":3,\"method\":\"inbox\",\"params\":{\"wait_s\":30}}\n")
                .await
                .expect("wait");
            tokio::time::timeout(Duration::from_secs(2), async {
                while !shared.lock().await.state.waiters.contains_key(id) {
                    tokio::task::yield_now().await;
                }
            })
            .await
            .expect("waiter");
            if mode == "eof" {
                drop(client);
            } else {
                let mut guard = shared.lock().await;
                guard.state.closing = mode == "drain";
                stop.send(true).expect("signal");
            }
            tokio::time::timeout(Duration::from_secs(2), task)
                .await
                .expect("drain wakes waiter")
                .expect("served");
            let guard = shared.lock().await;
            assert!(guard.state.connections.is_empty());
            assert_eq!(guard.state.presence.get(id), Some(&0));
            let row = guard.must_endpoint(id).await.expect("saved");
            let planned = mode != "eof";
            assert_eq!(integer(&row, "connections"), Some(i64::from(planned)));
            assert_eq!(integer(&row, "wakers"), Some(i64::from(planned)));
            assert_eq!(text(&row, "session"), planned.then_some("warm"));
            assert_eq!(text(&row, "session_key"), Some("warm"));
            assert_eq!(text(&row, "status_state"), planned.then_some("working"));
            drop(guard);
            drop(shared);
            let before = now_ms();
            let reopened = Core::new(
                store.clone(),
                Limits::default(),
                Paths::new(dir.clone()),
                dir.join("policy.json"),
            )
            .await
            .expect("restart");
            let row = reopened.must_endpoint(id).await.expect("startup");
            assert_eq!(integer(&row, "connections"), Some(0));
            assert_eq!(integer(&row, "wakers"), Some(0));
            if planned {
                assert!(integer(&row, "hook_seen").is_some_and(|at| at >= before - 1_740_000));
                assert!(integer(&row, "waker_left").is_some_and(|at| at >= before));
            }
            drop(reopened);
            drop(store);
            tokio::fs::remove_dir_all(dir).await.expect("cleanup");
        }
    }

    #[tokio::test]
    async fn watchdog_reports_the_last_named_holder_across_an_unnamed_handoff() {
        let dir = std::env::temp_dir().join(format!("scp-watch-{:016x}", rand::random::<u64>()));
        tokio::fs::create_dir(&dir).await.expect("directory");
        let paths = Paths::new(dir.clone());
        let store = Arc::new(SqliteStore::open(&paths.database).expect("store"));
        let core = Core::new(store, Limits::default(), paths, dir.join("policy.json"))
            .await
            .expect("core");
        let core = Arc::new(Mutex::new(core));
        tokio::time::pause();
        let (stop, stopping) = watch::channel(false);
        let (log, mut lines) = mpsc::unbounded_channel();
        let guard = core.named("bridge:snapshot").await;
        let start = Instant::now();
        let monitor = tokio::spawn(watchdog(
            core.clone(),
            guard.state.holder.clone(),
            stopping,
            move |line| log.send(line.to_owned()).unwrap(),
        ));
        tokio::time::sleep(Duration::from_millis(2100)).await;
        let warning = lines.try_recv().expect("warning at two seconds");
        assert!(warning.contains("the core has been held for 2 s, last taken by bridge:snapshot"));
        assert_eq!(
            shutdown_holder(&guard.state.holder),
            "bridge:snapshot, 2 s ago"
        );
        drop(guard);
        let unnamed = core.lock().await;
        tokio::time::sleep(Duration::from_secs(2)).await;
        assert!(lines.try_recv().is_err());
        drop(unnamed);
        let next = core.named("sweep").await;
        let elapsed = start.elapsed().as_millis();
        tokio::time::sleep(Duration::from_millis(200)).await;
        let released = lines.try_recv().expect("end of hold");
        assert_eq!(
            released,
            format!(
                "relay broker: the core changed hands after {elapsed} ms (last taken by bridge:snapshot)"
            )
        );
        drop(next);
        tokio::time::sleep(Duration::from_millis(200)).await;
        let unnamed = core.lock().await;
        tokio::time::sleep(Duration::from_millis(2100)).await;
        let warning = lines.try_recv().expect("unnamed hold");
        assert!(warning.contains("last taken by an unknown holder"));
        drop(unnamed);
        tokio::time::sleep(Duration::from_millis(200)).await;
        let free = lines.try_recv().expect("free sample");
        assert!(free.contains("the core is free again after"));
        assert!(free.ends_with("(last taken by an unknown holder)"));
        stop.send(true).unwrap();
        monitor.await.unwrap();
        tokio::time::resume();
        drop(core);
        tokio::fs::remove_dir_all(dir).await.expect("cleanup");
    }

    #[tokio::test]
    async fn shutdown_finishes_while_a_request_holds_the_core() {
        let dir = std::env::temp_dir().join(format!("scp-held-{:016x}", rand::random::<u64>()));
        let broker = Broker::start(BrokerOptions {
            paths: Paths::new(dir.clone()),
            limits: Limits::default(),
            policy_file: dir.join("policy.json"),
            idle: Duration::ZERO,
            env: std::collections::BTreeMap::new(),
            engine: crate::store::Engine::default(),
        })
        .await
        .expect("start");
        let shared = broker.core.clone();
        let paused = {
            let mut core = shared.lock().await;
            let paused = PausedStore::new(core.store.clone(), "held");
            // The directory writer and the engine must see the same store identity.
            core.store = paused.clone();
            core.obj = crate::objectives::Obj::new(paused.clone(), core.paths.dir.clone());
            core.lend(core.obj.engine.migrate()).await.expect("migrate");
            assert_eq!(core.obj.local_review_writer(), !cfg!(feature = "turso"));
            paused
        };
        let socket = broker.paths.socket.clone();
        let (fire, fired) = tokio::sync::oneshot::channel::<()>();
        let running = tokio::spawn(broker.run(async move {
            let _ = fired.await;
        }));
        let mut client = UnixStream::connect(&socket).await.expect("connect");
        client.write_all(b"{\"id\":1,\"method\":\"hello\",\"params\":{\"protocol\":\"scp/1\",\"capabilities\":[\"local_addresses\"],\"claim\":{\"handle\":\"held\"}}}\n").await.expect("hello");
        paused.wait_for_insert(&shared).await;
        drop(shared);
        fire.send(()).expect("shutdown");
        tokio::time::timeout(Duration::from_secs(8), running)
            .await
            .expect("shutdown waited on the held core")
            .expect("run task")
            .expect("run");
        paused.finish.notify_one();
        tokio::fs::remove_dir_all(dir).await.ok();
    }

    #[tokio::test]
    async fn disconnect_mid_hello_finishes_and_next_hello_persists() {
        let dir =
            std::env::temp_dir().join(format!("scp-disconnect-{:032x}", rand::random::<u128>()));
        tokio::fs::create_dir(&dir).await.expect("directory");
        let paths = Paths::new(dir.clone());
        let store = Arc::new(SqliteStore::open(&paths.database).expect("store"));
        let paused = PausedStore::new(store.clone(), "first");
        let core = Core::new(
            paused.clone(),
            Limits::default(),
            paths.clone(),
            dir.join("policy.json"),
        )
        .await
        .expect("core");
        assert_eq!(core.obj.local_review_writer(), !cfg!(feature = "turso"));
        let core = Arc::new(Mutex::new(core));
        let (_stop, stopping) = watch::channel(false);
        let (server, mut client) = UnixStream::pair().expect("socket pair");
        let mut connection = tokio::spawn(serve_connection(
            server,
            core.clone(),
            stopping.clone(),
            None,
            false,
        ));
        client.write_all(b"{\"id\":1,\"method\":\"hello\",\"params\":{\"protocol\":\"scp/1\",\"capabilities\":[\"local_addresses\"],\"claim\":{\"handle\":\"first\"}}}\n").await.expect("hello");
        paused.wait_for_insert(&core).await;
        drop(client);
        assert!(
            tokio::time::timeout(Duration::from_millis(50), &mut connection)
                .await
                .is_err()
        );
        paused.finish.notify_one();
        tokio::time::timeout(Duration::from_secs(2), connection)
            .await
            .expect("connection finishes")
            .expect("connection task");

        let (server, mut client) = UnixStream::pair().expect("socket pair");
        let connection = tokio::spawn(serve_connection(
            server,
            core.clone(),
            stopping,
            None,
            false,
        ));
        client.write_all(b"{\"id\":2,\"method\":\"hello\",\"params\":{\"protocol\":\"scp/1\",\"capabilities\":[\"local_addresses\"],\"claim\":{\"handle\":\"second\"}}}\n").await.expect("next hello");
        let mut response = String::new();
        use tokio::io::AsyncBufReadExt;
        tokio::time::timeout(
            Duration::from_secs(2),
            tokio::io::BufReader::new(&mut client).read_line(&mut response),
        )
        .await
        .expect("next response")
        .expect("read response");
        let response: Value = serde_json::from_str(&response).expect("response JSON");
        assert_eq!(response["result"]["endpoint"]["address"], "local/second");
        drop(client);
        tokio::time::timeout(Duration::from_secs(2), connection)
            .await
            .expect("next connection finishes")
            .expect("next connection task");
        drop(core);
        drop(paused);
        Arc::try_unwrap(store)
            .ok()
            .expect("sole store")
            .close()
            .await
            .expect("close store");
        let reopened = SqliteStore::open(&paths.database).expect("reopen");
        let rows = reopened.read("SELECT handle,connections FROM endpoints WHERE handle IN ('first','second') ORDER BY handle", &[]).await.expect("persisted endpoints");
        assert_eq!(rows.len(), 2);
        assert_eq!(crate::core::text(&rows[0], "handle"), Some("first"));
        assert!(
            rows.iter()
                .all(|row| crate::core::integer(row, "connections") == Some(0))
        );
        reopened.close().await.expect("close reopened store");
        tokio::fs::remove_dir_all(dir).await.expect("cleanup");
    }

    #[tokio::test]
    async fn listings_off_the_core_match_the_core_and_keep_their_snapshot_while_writes_go_on() {
        let dir =
            std::env::temp_dir().join(format!("scp-off-core-{:032x}", rand::random::<u128>()));
        tokio::fs::create_dir(&dir).await.expect("directory");
        let paths = Paths::new(dir.clone());
        let store = Arc::new(SqliteStore::open(&paths.database).expect("store"));
        let core = Core::new(
            store.clone(),
            Limits::default(),
            paths,
            dir.join("policy.json"),
        )
        .await
        .expect("core");
        let core = Arc::new(Mutex::new(core));
        let (_stop, stopping) = watch::channel(false);
        let open = || {
            let (server, client) = UnixStream::pair().expect("socket pair");
            tokio::spawn(serve_connection(
                server,
                core.clone(),
                stopping.clone(),
                None,
                false,
            ));
            client
        };
        let mut agents = Vec::new();
        for i in 0..4 {
            let mut agent = open();
            let hello = call(
                &mut agent,
                1,
                "hello",
                json!({"protocol":"scp/1","capabilities":["local_addresses"],"claim":{"handle":format!("worker-{i}")}}),
            )
            .await;
            assert!(hello.get("result").is_some(), "{hello}");
            let status = call(&mut agent, 2, "status", json!({"state":"working"})).await;
            assert!(status.get("result").is_some(), "{status}");
            agents.push(agent);
        }
        let mut human = open();
        let hello = call(
            &mut human,
            1,
            "hello",
            json!({"protocol":"scp/1","capabilities":["local_addresses"],"human":true}),
        )
        .await;
        assert!(hello.get("result").is_some(), "{hello}");
        let methods = ["list", "peers", "agents"];
        let none = Map::new();
        let (conn, locked, mut replica) = {
            let mut core = core.lock().await;
            let conn = core
                .state
                .connections
                .values()
                .find(|c| matches!(c.mode, crate::state::Mode::Human { .. }))
                .map(|c| c.id)
                .expect("the human's connection");
            let mut locked = Vec::new();
            for method in methods {
                locked.push(core.read_listing(conn, method, &none).await.expect(method));
            }
            let replica = core
                .replica(conn)
                .await
                .expect("replica")
                .expect("a free reader");
            assert!(Arc::ptr_eq(&core.state.hooks, &replica.state.hooks));
            assert!(Arc::ptr_eq(&core.state.holder, &replica.state.holder));
            (conn, locked, replica)
        };
        let mut late = open();
        let hello = call(
            &mut late,
            1,
            "hello",
            json!({"protocol":"scp/1","capabilities":["local_addresses"],"claim":{"handle":"late"}}),
        )
        .await;
        assert!(hello.get("result").is_some(), "{hello}");
        let status = call(
            &mut agents[0],
            3,
            "status",
            json!({"state":"waiting","note":"moved"}),
        )
        .await;
        assert!(status.get("result").is_some(), "{status}");
        for (method, locked) in methods.iter().zip(&locked) {
            let read = replica
                .read_listing(conn, method, &none)
                .await
                .expect(method);
            assert_eq!(&read, locked, "{method}");
            assert!(!read.to_string().contains("local/late"), "{method}");
        }
        drop(replica);
        for (id, method) in methods.iter().enumerate() {
            let answer = call(&mut human, 10 + id as u64, method, json!({})).await;
            let result = answer.get("result").expect("a listing");
            assert!(
                result.to_string().contains("local/late"),
                "{method}: {answer}"
            );
            let fresh = {
                let mut core = core.lock().await;
                core.read_listing(conn, method, &none).await.expect(method)
            };
            assert_eq!(result, &fresh, "{method}");
        }
        tokio::fs::remove_dir_all(dir).await.expect("cleanup");
    }

    struct BusyReads {
        inner: Arc<dyn Storage>,
    }

    struct Busy;

    #[async_trait]
    impl Storage for Busy {
        async fn all(&self, _statement: &str, _params: &[SqlValue]) -> StoreResult<Vec<Row>> {
            std::thread::sleep(Duration::from_millis(20));
            Ok(Vec::new())
        }

        async fn read(&self, statement: &str, params: &[SqlValue]) -> StoreResult<Vec<Row>> {
            self.all(statement, params).await
        }

        async fn begin(&self) -> StoreResult<Box<dyn Transaction>> {
            Err(crate::store::StoreError::Database("read only".into()))
        }

        fn writes(&self) -> Option<u64> {
            Some(0)
        }
    }

    #[async_trait]
    impl Storage for BusyReads {
        async fn all(&self, statement: &str, params: &[SqlValue]) -> StoreResult<Vec<Row>> {
            match crate::store::active(self) {
                Some(transaction) => transaction.lock().await.all(statement, params).await,
                None => self.inner.all(statement, params).await,
            }
        }

        async fn read(&self, statement: &str, params: &[SqlValue]) -> StoreResult<Vec<Row>> {
            self.inner.read(statement, params).await
        }

        async fn begin(&self) -> StoreResult<Box<dyn Transaction>> {
            self.inner.begin().await
        }

        async fn pinned(&self) -> StoreResult<Option<Arc<dyn Storage>>> {
            Ok(Some(Arc::new(Busy)))
        }

        fn writes(&self) -> Option<u64> {
            self.inner.writes()
        }
    }

    #[tokio::test]
    async fn a_request_queued_behind_a_listing_takes_the_core_before_the_listing_is_built() {
        let dir = std::env::temp_dir().join(format!("scp-handoff-{:032x}", rand::random::<u128>()));
        tokio::fs::create_dir(&dir).await.expect("directory");
        let paths = Paths::new(dir.clone());
        let inner: Arc<dyn Storage> = Arc::new(SqliteStore::open(&paths.database).expect("store"));
        let store: Arc<dyn Storage> = Arc::new(BusyReads { inner });
        let core = Core::new(store, Limits::default(), paths, dir.join("policy.json"))
            .await
            .expect("core");
        let core = Arc::new(Mutex::new(core));
        let conn = {
            let mut core = core.lock().await;
            let conn = core.state.connect();
            let hello = core
                .dispatch(
                    conn,
                    "hello",
                    &json!({"protocol":"scp/1","capabilities":["local_addresses"],"human":true})
                        .as_object()
                        .cloned()
                        .unwrap_or_default(),
                )
                .await;
            assert!(hello.is_ok(), "{hello:?}");
            conn
        };
        let order = Arc::new(std::sync::Mutex::new(Vec::new()));
        let guard = core.clone().lock_owned().await;
        let listing = tokio::spawn({
            let (core, order) = (core.clone(), order.clone());
            async move {
                let result = Core::execute(core, guard, conn, "agents".into(), Map::new()).await;
                order.lock().expect("order").push("listing");
                result
            }
        });
        let queued = tokio::spawn({
            let (core, order) = (core.clone(), order.clone());
            async move {
                let _core = core.lock_owned().await;
                order.lock().expect("order").push("queued");
            }
        });
        let listed = listing.await.expect("listing task");
        queued.await.expect("queued task");
        assert!(listed.is_ok(), "{listed:?}");
        assert_eq!(*order.lock().expect("order"), ["queued", "listing"]);
        tokio::fs::remove_dir_all(dir).await.expect("cleanup");
    }

    #[tokio::test]
    async fn an_operator_is_closed_at_the_brokers_own_output_bound_whatever_the_kernel_buffers() {
        use std::os::fd::AsRawFd;
        let dir = std::env::temp_dir().join(format!("scp-slow-op-{:032x}", rand::random::<u128>()));
        tokio::fs::create_dir(&dir).await.expect("directory");
        let paths = Paths::new(dir.clone());
        let store = Arc::new(SqliteStore::open(&paths.database).expect("store"));
        let core = Core::new(store, Limits::default(), paths, dir.join("policy.json"))
            .await
            .expect("core");
        core.approvals.store(true, Ordering::SeqCst);
        let core = Arc::new(Mutex::new(core));
        let (_stop, stopping) = watch::channel(false);
        let (server, mut client) = UnixStream::pair().expect("socket pair");
        // the kernel holds almost nothing, so what backs up is the broker's own queue
        for fd in [server.as_raw_fd(), client.as_raw_fd()] {
            let size: libc::c_int = 8192;
            for option in [libc::SO_SNDBUF, libc::SO_RCVBUF] {
                // SAFETY: a socket this test owns, and a c_int option value of its own size
                unsafe {
                    libc::setsockopt(
                        fd,
                        libc::SOL_SOCKET,
                        option,
                        (&size as *const libc::c_int).cast(),
                        std::mem::size_of::<libc::c_int>() as libc::socklen_t,
                    )
                };
            }
        }
        let served = tokio::spawn(serve_connection(
            server,
            core.clone(),
            stopping,
            None,
            false,
        ));
        let hello =
            json!({"protocol": "scp/1", "operator": true, "capabilities": ["local_addresses"]});
        let hello = call(&mut client, 1, "hello", hello).await;
        assert!(hello.get("result").is_some(), "{hello}");
        let (operator, events) = {
            let core = core.lock().await;
            let (conn, c) = core
                .state
                .connections
                .iter()
                .find(|(_, c)| c.mode == crate::state::Mode::Operator)
                .expect("operator");
            (*conn, c.events.clone().expect("events"))
        };
        let open = |core: &Core| core.state.connections.contains_key(&operator);
        let prompt = json!({"jsonrpc": "2.0", "method": "prompt", "params": {"prompt": {"tool_input": {"command": "x".repeat(65_536)}}}});
        let size = prompt.to_string().len() + 1;
        let mut queued = 0;
        // the client reads nothing: below the bound the broker keeps the connection
        while queued + size < OUTBOUND_CAP - 1024 * 1024 {
            events.send(prompt.clone()).expect("queued");
            queued += size;
        }
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(open(&*core.lock().await), "closed below the bound");
        while queued < OUTBOUND_CAP + 1024 * 1024 {
            events.send(prompt.clone()).expect("queued");
            queued += size;
        }
        let deadline = Instant::now() + Duration::from_secs(10);
        while open(&*core.lock().await) {
            assert!(
                Instant::now() < deadline,
                "an operator past the bound stays"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let mut read = Vec::new();
        tokio::time::timeout(Duration::from_secs(10), client.read_to_end(&mut read))
            .await
            .expect("the connection ends")
            .expect("read");
        // a flush cut short by the writer's own deadline may end in part of a frame
        let lines: Vec<Value> = read
            .split_inclusive(|b| *b == b'\n')
            .filter(|line| line.ends_with(b"\n"))
            .map(|line| serde_json::from_slice(line).expect("whole frames"))
            .collect();
        assert!(
            lines.iter().all(|frame| frame["method"] == "prompt"),
            "an operator gets no fleet notice"
        );
        tokio::time::timeout(Duration::from_secs(5), served)
            .await
            .expect("served")
            .expect("task");
        tokio::fs::remove_dir_all(dir).await.ok();
    }
}
