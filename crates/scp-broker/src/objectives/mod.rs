//! Objectives (SPEC 21) in the broker: its local spaces in its own store, or an external provider (Appendix I) in their place, the
//! org's spaces through the hub, and what the broker does around every call: the messages it delivers, the agents it wakes, the
//! watchers it tells and the side chats it starts and stops.
mod calls;
pub(crate) mod chat_source;
pub(crate) mod chat_sync;
mod engine;
mod external;
pub(crate) mod grants;
mod host;
mod provider_grants;
mod provider_sends;
mod sql;
#[cfg(test)]
mod tests;

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock, Weak};
use std::time::Duration;

use scp_core::protocol::{ErrorCode, RelayError};
use scp_objectives::engine::{
    ObjChatLaunch, ObjChatMessageOut, ObjChatStop, ObjEmitted, ObjOutbox, Objectives, Res,
    ReviewPin,
};
use scp_objectives::types::{ObjCaller, ObjCallerKind};
use serde_json::{Map, Value, json};
use tokio::sync::{Mutex, Notify, OwnedRwLockReadGuard, OwnedRwLockWriteGuard, RwLock};
use tokio::time::Instant;

pub use calls::ProviderAsk;
pub(crate) use calls::{
    ReleaseRegistration, execute, obj_topic, org_obj_topic, org_subscription, provider_subscription,
};
pub(crate) use external::Report;
pub use external::provider_from_env;

use crate::authority::Actor;
use crate::bridge::link::{SOURCE_CHANGED, SourcePin};
use crate::core::{Core, text};
use crate::proto::RpcError;
use crate::state::{ConnectionId, Mode};
use crate::store::{self, Engine, Row, SqlValue, Storage, StorageOrigin};
use chat_sync::{HubChat, Reservation};
use engine::ForHostExt;

// Allow the launcher its 5 s harness group grace plus 5 s to finish cleanup.
const LAUNCHER_KILL_GRACE: Duration = Duration::from_secs(10);

/// a test-only hook's value: read only while `SCP_TEST_HOOKS=1` is set as well, so no single production variable turns one on
pub(crate) fn test_hook(name: &str) -> Option<String> {
    let hooks = std::env::var("SCP_TEST_HOOKS").ok();
    test_hook_value(hooks.as_deref(), || std::env::var(name).ok())
}

fn test_hook_value(hooks: Option<&str>, read: impl FnOnce() -> Option<String>) -> Option<String> {
    if hooks != Some("1") {
        return None;
    }
    read().filter(|v| !v.is_empty())
}

/// the name objectives gives the human of this broker
pub(crate) const HUMAN_NAME: &str = "local";

const FLUSH_ATTEMPTS: u8 = 20;
const FLUSH_INTERVAL: Duration = Duration::from_secs(1);

pub(crate) type Shared<T> = Arc<std::sync::Mutex<T>>;

pub(crate) fn locked<T>(shared: &std::sync::Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    shared.lock().unwrap_or_else(|e| e.into_inner())
}

/// an inbox message objectives wrote, for the broker to wake its recipients and tell the fleet's watchers
pub(crate) struct Delivery {
    pub id: String,
    pub endpoints: Vec<String>,
    pub event: Value,
}

impl Delivery {
    fn status(
        id: String,
        from: String,
        endpoints: Vec<String>,
        addresses: Vec<String>,
        via: Option<String>,
    ) -> Self {
        let thread = format!("obj:{}", via.as_deref().unwrap_or("null"));
        let event = json!({
            "type": "message", "id": id, "thread": thread, "kind": "status",
            "from": from, "to": addresses, "hop": 0, "via": via
        });
        Self {
            id,
            endpoints,
            event,
        }
    }
}

pub(crate) enum ChatOut {
    Start(ObjChatLaunch),
    End(ObjChatStop),
    Message(ObjChatMessageOut),
    Provider(external::Notice),
}

impl ChatOut {
    fn is_provider(&self) -> bool {
        matches!(self, Self::Provider(_))
    }
}

#[derive(Clone, Copy)]
pub(crate) enum ChatOrigin<'a> {
    Local,
    Provider(&'a str),
    Hub {
        address: &'a str,
        sync: Option<(&'a HubChat, u64)>,
        pin: Option<&'a SourcePin>,
    },
}

#[derive(Clone, Eq, Hash, PartialEq)]
pub(crate) enum ChatId {
    Legacy(String),
    Synced(HubChat),
}

pub(crate) struct PendingChat {
    pub params: Map<String, Value>,
    pub pin: Option<SourcePin>,
    pub report: Report,
}

pub(crate) struct Launcher {
    report: Report,
    stop: Arc<Notify>,
}

/// consecutive failures of a queue's oldest entry
#[derive(Default)]
struct FlushFailures {
    attempts: u8,
    counted_at: Option<Instant>,
}

impl FlushFailures {
    fn keep<T>(
        &mut self,
        entries: &mut Vec<T>,
        queue: &str,
        error: &RpcError,
        now: Instant,
    ) -> bool {
        if self
            .counted_at
            .is_none_or(|last| now.duration_since(last) >= FLUSH_INTERVAL)
        {
            self.attempts += 1;
            self.counted_at = Some(now);
        }
        let dropped = self.attempts >= FLUSH_ATTEMPTS;
        tracing::warn!(
            %error,
            queue,
            attempts = self.attempts,
            dropped,
            "objectives: live flush failed"
        );
        if dropped {
            entries.pop();
            *self = Self::default();
        }
        !dropped
    }
}

/// what objectives made since the last flush: delivered once its change committed
#[derive(Default)]
pub(crate) struct Outbox {
    pub deliveries: Vec<Delivery>,
    pub events: Vec<ObjEmitted>,
    pub chats: Vec<ChatOut>,
    delivery_failures: FlushFailures,
    chat_failures: FlushFailures,
    event_failures: FlushFailures,
    provider_failures: FlushFailures,
    /// a host write in the open change failed: the change fails with it
    pub failed: Option<String>,
    pending: Option<Arc<Batch>>,
    jobs: bool,
}

/// takes a chat turn's frames out of the outbox until its message is sent: a turn whose send fails reaches no watcher
pub(crate) fn hold_turns(outbox: &Shared<Outbox>, chat: &str, seq: &Value) -> Vec<ChatOut> {
    let mut out = locked(outbox);
    let (held, kept): (Vec<_>, Vec<_>) = std::mem::take(&mut out.chats).into_iter().partition(
        |c| matches!(c, ChatOut::Message(m) if m.chat == chat && m.message.get("seq") == Some(seq)),
    );
    out.chats = kept;
    held
}

/// Return unfinished entries to the front on failure or cancellation.
struct Dispatch {
    outbox: Shared<Outbox>,
    rest: Outbox,
}

impl Drop for Dispatch {
    fn drop(&mut self) {
        if self.rest.marks() == [0; 3] {
            return;
        }
        let mut rest = std::mem::take(&mut self.rest);
        rest.reverse();
        let mut out = locked(&self.outbox);
        rest.deliveries.append(&mut out.deliveries);
        rest.chats.append(&mut out.chats);
        rest.events.append(&mut out.events);
        rest.failed = out.failed.take();
        rest.pending = out.pending.take();
        rest.jobs = out.jobs;
        *out = rest;
    }
}

impl Outbox {
    fn retrying(&self) -> bool {
        self.delivery_failures.attempts != 0
            || self.chat_failures.attempts != 0
            || self.event_failures.attempts != 0
            || self.provider_failures.attempts != 0
    }

    /// the first nonempty queue holds the entry whose publication failed
    fn keep_failed(&mut self, error: &RpcError, now: Instant) -> bool {
        if !self.deliveries.is_empty() {
            self.delivery_failures
                .keep(&mut self.deliveries, "delivery", error, now)
        } else if self.chats.last().is_some_and(|entry| !entry.is_provider()) {
            self.chat_failures.keep(&mut self.chats, "chat", error, now)
        } else if !self.events.is_empty() {
            self.event_failures
                .keep(&mut self.events, "event", error, now)
        } else {
            self.provider_failures
                .keep(&mut self.chats, "provider", error, now)
        }
    }

    fn reverse(&mut self) {
        self.deliveries.reverse();
        self.chats.reverse();
        self.events.reverse();
    }

    pub(crate) fn marks(&self) -> [usize; 3] {
        [self.deliveries.len(), self.events.len(), self.chats.len()]
    }

    /// a rolled back transaction takes back what it queued
    pub(crate) fn rollback(&mut self, [deliveries, events, chats]: [usize; 3]) {
        self.deliveries.truncate(deliveries);
        self.events.truncate(events);
        self.chats.truncate(chats);
    }
}

/// the spaces a connection watches (`obj_watch`): every one it can see, or these (ids locally, addresses at a provider)
#[derive(Clone, Debug)]
pub(crate) enum Watch {
    All,
    Spaces(HashSet<String>),
}

impl Watch {
    fn has(&self, space: &str) -> bool {
        match self {
            Watch::All => true,
            Watch::Spaces(set) => set.contains(space),
        }
    }
}

/// Another broker can add the table or its home marker between calls.
#[derive(PartialEq, Eq)]
enum ReviewPolicy {
    Unknown,
    TablePresent,
    Required,
}

#[derive(Clone, Copy)]
pub(super) struct ReviewDriver {
    origin: StorageOrigin,
    snapshot: bool,
}

impl ReviewDriver {
    pub(super) fn can_guard(self) -> bool {
        !self.snapshot && self.origin == StorageOrigin::Builtin(Engine::Sqlite)
    }

    pub(super) fn local(self) -> bool {
        self.can_guard() && !cfg!(feature = "turso")
    }
}

#[derive(Default)]
pub(super) struct Directory {
    barrier: Arc<RwLock<()>>,
    revision: AtomicU64,
    uncertain: AtomicBool,
    #[cfg(test)]
    walks: AtomicU64,
    #[cfg(test)]
    probes: AtomicU64,
}

struct DirectoryPin {
    _guard: OwnedRwLockReadGuard<()>,
}

impl ReviewPin for DirectoryPin {}

fn unavailable() -> RelayError {
    RelayError::new(ErrorCode::Unavailable, "review directory unavailable")
}

impl Directory {
    fn check(&self) -> Res<()> {
        if self.uncertain.load(Ordering::Acquire) {
            return Err(unavailable());
        }
        Ok(())
    }

    pub(super) async fn pin(&self) -> Res<Box<dyn ReviewPin>> {
        let core = lent().ok_or_else(unavailable)?;
        if !std::ptr::eq(self, &*core.obj.directory) || store::has_active() {
            return Err(unavailable());
        }
        let guard = self.barrier.clone().read_owned().await;
        self.check()?;
        Ok(Box::new(DirectoryPin { _guard: guard }))
    }

    pub(super) fn revision(&self) -> Res<u64> {
        self.check()?;
        if let Some(writer) = writer() {
            writer.check(self)?;
            return Ok(locked(&writer.batch.changes).revision);
        }
        Ok(self.revision.load(Ordering::Acquire))
    }
}

pub(crate) enum Impact<'a> {
    Ids(&'a [String]),
    All,
}

#[derive(Clone)]
pub(crate) struct DirectoryWrite {
    directory: Arc<Directory>,
    store: Arc<dyn Storage>,
    engine: Arc<Objectives>,
    outbox: Shared<Outbox>,
    cache_epoch: Arc<AtomicU64>,
    enlist: bool,
}

#[derive(Default)]
struct Changes {
    revision: u64,
    effects: Vec<ObjOutbox>,
    unmarked_membership: bool,
}

#[derive(Default)]
struct Batch {
    changes: Shared<Changes>,
    outbox: Shared<Outbox>,
    abandoned: sql::Abandoned,
    committing: AtomicBool,
}

struct Writer {
    tx: DirectoryWrite,
    key: usize,
    batch: Arc<Batch>,
}

tokio::task_local! {
    static WRITER: Arc<Writer>;
}

fn writer() -> Option<Arc<Writer>> {
    WRITER.try_with(Arc::clone).ok()
}

impl Writer {
    fn check(&self, directory: &Directory) -> Res<()> {
        if !std::ptr::eq(directory, &*self.tx.directory)
            || store::active_key(self.tx.store.as_ref()) != Some(self.key)
            || self.tx.engine.sql().in_write_transaction() != Some(true)
        {
            return Err(unavailable());
        }
        directory.check()
    }

    fn stage(&self, out: ObjOutbox) {
        if !out.is_empty() {
            locked(&self.batch.changes).effects.push(out);
        }
    }

    async fn review_marked(&self) -> Result<bool, RpcError> {
        if !self.tx.enlist || !self.tx.engine.reviews_enabled() {
            return Ok(false);
        }
        let rows = self
            .tx
            .engine
            .sql()
            .all("SELECT 1 FROM obj_review_policy WHERE space = ''", &[])
            .await
            .map_err(rpc)?;
        Ok(!rows.is_empty())
    }

    async fn binding(&self, core: &Core, principal: &str) -> Result<(), RpcError> {
        if self.tx.enlist {
            let out = core
                .lend(self.tx.engine.controller_changed_in_tx(principal))
                .await
                .map_err(rpc)?;
            self.stage(out);
        }
        Ok(())
    }
}

struct Completion {
    tx: DirectoryWrite,
    batch: Arc<Batch>,
    _guard: OwnedRwLockWriteGuard<()>,
    complete: bool,
}

impl Completion {
    fn finish(mut self, result: &store::StoreResult<()>) {
        if result.is_ok() {
            self.tx.publish(&self.batch);
            self.complete = true;
        } else {
            self.batch.committing.store(false, Ordering::Release);
        }
    }
}

impl Drop for Completion {
    fn drop(&mut self) {
        if self.complete {
            return;
        }
        self.tx.cache_epoch.fetch_add(1, Ordering::SeqCst);
        if self.batch.committing.load(Ordering::Acquire) {
            locked(&self.tx.outbox).pending = Some(self.batch.clone());
            self.tx.directory.uncertain.store(true, Ordering::Release);
        } else {
            *locked(&self.batch.outbox) = Outbox::default();
            *locked(&self.batch.changes) = Changes::default();
        }
    }
}

impl DirectoryWrite {
    fn publish(&self, batch: &Batch) {
        let changes = std::mem::take(&mut *locked(&batch.changes));
        let queued = std::mem::take(&mut *locked(&batch.outbox));
        self.directory
            .revision
            .store(changes.revision, Ordering::Release);
        if queued.jobs || queued.marks() != [0; 3] {
            let mut out = locked(&self.outbox);
            out.deliveries.extend(queued.deliveries);
            out.events.extend(queued.events);
            out.chats.extend(queued.chats);
            out.jobs |= queued.jobs;
        }
        for out in changes.effects {
            self.engine.enqueue_committed(out);
        }
    }

    pub(crate) async fn run<T>(
        &self,
        work: impl Future<Output = Result<T, RpcError>>,
    ) -> Result<T, RpcError> {
        self.run_with_terminal(None, work).await
    }

    pub(crate) async fn run_with_terminal<T>(
        &self,
        terminal: Option<&str>,
        work: impl Future<Output = Result<T, RpcError>>,
    ) -> Result<T, RpcError> {
        // Nested units would otherwise embed the full work future in each transaction layer.
        let work = Box::pin(work);
        if let Some(writer) = writer() {
            writer.check(&self.directory).map_err(rpc)?;
            if store::active_key(self.store.as_ref()) != Some(writer.key) {
                return Err(rpc(unavailable()));
            }
            return sql::Scope::directory(writer)
                .savepoint(self.store.as_ref(), work)
                .await;
        }
        if store::has_active()
            || !self.engine.sql().snapshots()
            || sql::reading(self.store.as_ref())
        {
            return Err(rpc(unavailable()));
        }
        let guard = match self.directory.barrier.clone().try_write_owned() {
            Ok(guard) => guard,
            Err(_) => self.directory.barrier.clone().write_owned().await,
        };
        let batch = Arc::new(Batch::default());
        let initial = self.directory.revision().map_err(rpc)?;
        locked(&batch.changes).revision = initial;
        let completion = Completion {
            tx: self.clone(),
            batch: batch.clone(),
            _guard: guard,
            complete: false,
        };
        let unit = async {
            let key = store::active_key(self.store.as_ref()).ok_or_else(|| rpc(unavailable()))?;
            let writer = Arc::new(Writer {
                tx: self.clone(),
                key,
                batch: batch.clone(),
            });
            writer.check(&self.directory).map_err(rpc)?;
            let value = WRITER.scope(writer, work).await?;
            if let Some(error) = locked(&batch.outbox).failed.take() {
                return Err(rpc(scp_objectives::engine::sql::storage(error)));
            }
            if store::poisoned() {
                return Err(rpc(unavailable()));
            }
            batch.committing.store(true, Ordering::Release);
            Ok(value)
        };
        let finish = move |result: &store::StoreResult<()>| completion.finish(result);
        if let Some(terminal) = terminal {
            let membership = async {
                let value = unit.await?;
                let changes = locked(&batch.changes);
                let queue = locked(&batch.outbox);
                let inline = (changes.unmarked_membership || changes.revision == initial)
                    && changes.effects.is_empty()
                    && queue.marks() == [0; 3]
                    && !queue.jobs;
                Ok((value, inline))
            };
            store::membership_with_finish(self.store.clone(), terminal, membership, finish).await
        } else {
            store::transaction_with_finish(self.store.clone(), unit, finish).await
        }
    }

    /// The commit task itself was lost. A revision alone cannot prove that the writer committed.
    async fn recover(&self) -> bool {
        let _guard = self.directory.barrier.clone().write_owned().await;
        let pending = locked(&self.outbox).pending.clone();
        let Some(batch) = pending else {
            return !self.directory.uncertain.load(Ordering::Acquire);
        };
        let event = {
            let changes = locked(&batch.changes);
            changes
                .effects
                .iter()
                .find_map(|out| out.events.first().cloned())
        };
        let event = event.or_else(|| locked(&batch.outbox).events.first().cloned());
        let evidence = if let Some(e) = event {
            self.store
                .all(
                    "SELECT 1 FROM obj_events WHERE space = ? AND seq = ? AND id = ?",
                    &[s(e.space), SqlValue::Int(e.seq), s(e.event.id)],
                )
                .await
        } else {
            let message = locked(&batch.outbox)
                .deliveries
                .first()
                .map(|d| d.id.clone());
            let Some(id) = message else {
                return false;
            };
            self.store
                .all("SELECT 1 FROM messages WHERE id = ?", &[s(id)])
                .await
        };
        let Ok(rows) = evidence else {
            return false;
        };
        if !rows.is_empty() {
            self.publish(&batch);
        }
        locked(&self.outbox).pending = None;
        self.directory.uncertain.store(false, Ordering::Release);
        true
    }
}

pub(super) async fn publish_internal(engine: &Objectives, out: ObjOutbox) -> Res<()> {
    match (writer(), engine.sql().in_transaction()) {
        (Some(writer), Some(true)) if std::ptr::eq(engine, &*writer.tx.engine) => {
            writer.check(&writer.tx.directory)?;
            writer.stage(out);
        }
        (None, Some(false)) if !store::has_active() => engine.publish(out).await,
        _ => return Err(unavailable()),
    }
    Ok(())
}

/// The broker's objectives: its engine over its own store, the external provider when one is bound, and per-connection watches.
pub struct Obj {
    pub(crate) engine: Arc<Objectives>,
    sql: Arc<sql::BrokerSql>,
    driver: ReviewDriver,
    directory: Arc<Directory>,
    source_ready: bool,
    review: ReviewPolicy,
    pub(crate) outbox: Shared<Outbox>,
    pub(crate) external: Option<Arc<external::External>>,
    /// whether objectives is served now: the engine always, an external provider once it answered its capabilities
    pub(crate) served: Arc<AtomicBool>,
    pub(crate) watch: HashMap<ConnectionId, Watch>,
    pub(crate) chats: Shared<HashMap<ChatId, Launcher>>,
    pub(crate) pending_chats: HashMap<HubChat, PendingChat>,
    pub(crate) reservations: HashMap<HubChat, Reservation>,
    pub(crate) chat_grace: Duration,
    chat_changed: Arc<Notify>,
    /// the side chat launcher (`swarm obj-chat`); without it a chat start fails `unsupported`
    pub(crate) chat_command: Option<Vec<String>>,
    pub(crate) remote_peek: bool,
    pub(crate) dir: PathBuf,
    pub(crate) shared: OnceLock<Weak<Mutex<Core>>>,
    retry_armed: bool,
    /// In-flight `(caller, client_id)` pairs for local and v1 provider asks and chat turns.
    pub(crate) sending: Shared<HashSet<(String, String)>>,
    ask_attempts: external::Attempts,
}

impl Obj {
    pub fn new(store: Arc<dyn Storage>, dir: PathBuf) -> Self {
        let grace = chat_sync::grace(test_hook("SCP_TEST_CHAT_GRACE_MS").as_deref());
        Self::over(store, dir, false, grace)
    }

    /// over `store`; `snapshot` for a pinned read of it, whose reads already see one snapshot
    fn over(store: Arc<dyn Storage>, dir: PathBuf, snapshot: bool, chat_grace: Duration) -> Self {
        let outbox: Shared<Outbox> = Arc::default();
        let sql = Arc::new(sql::BrokerSql {
            store,
            outbox: outbox.clone(),
            snapshot,
            abandoned: Arc::default(),
        });
        let driver = sql.driver();
        let directory: Arc<Directory> = Arc::default();
        let host = Arc::new(host::BrokerHost::new(
            outbox.clone(),
            directory.clone(),
            driver,
        ));
        let engine = Objectives::new(sql.clone(), host, None);
        let engine = if snapshot {
            engine
        } else {
            engine.with_optional_sqlite_guards()
        };
        Self {
            engine: Arc::new(engine),
            sql,
            driver,
            directory,
            source_ready: false,
            review: ReviewPolicy::Unknown,
            outbox,
            external: None,
            served: Arc::new(AtomicBool::new(true)),
            watch: HashMap::new(),
            chats: Arc::default(),
            pending_chats: HashMap::new(),
            reservations: HashMap::new(),
            chat_grace,
            chat_changed: Arc::default(),
            chat_command: None,
            remote_peek: false,
            dir,
            shared: OnceLock::new(),
            retry_armed: false,
            sending: Arc::default(),
            ask_attempts: external::Attempts::default(),
        }
    }

    /// the objectives of a read-only replica of the core, over its pinned store
    pub fn replica(&self, store: Arc<dyn Storage>) -> Self {
        let mut obj = Self::over(store, self.dir.clone(), true, self.chat_grace);
        obj.external = self.external.clone();
        obj.ask_attempts = self.ask_attempts.clone();
        obj.served = self.served.clone();
        obj.source_ready = self.source_ready || self.local_review_writer();
        obj.chat_command = self.chat_command.clone();
        obj.remote_peek = self.remote_peek;
        if let Some(shared) = self.shared.get() {
            let _ = obj.shared.set(shared.clone());
        }
        obj
    }

    pub(crate) fn local_review_writer(&self) -> bool {
        self.served.load(Ordering::SeqCst) && self.reconciles_reviews()
    }

    pub(crate) fn reconciles_reviews(&self) -> bool {
        self.external.is_none() && self.driver.local() && self.engine.reviews_enabled()
    }

    /// `objectives` and the optional parts served, as `hello` lists them; nothing while an external provider is not ready
    pub fn capabilities(&self) -> Vec<String> {
        if !self.served.load(Ordering::SeqCst) {
            return Vec::new();
        }
        let parts = match &self.external {
            Some(external) => external
                .provider
                .capabilities()
                .into_iter()
                .filter(|p| p != "objectives.reviews.org")
                .collect(),
            None => scp_objectives::obj_parts(self.source_ready || self.local_review_writer()),
        };
        std::iter::once("objectives".to_owned())
            .chain(parts)
            .collect()
    }

    /// the objectives limits `hello` reports beside the broker's
    pub fn limits(&self) -> Map<String, Value> {
        match &self.external {
            Some(external) => external.provider.limits(),
            None => self.engine.limits.to_map(),
        }
    }

    pub(crate) fn core(&self) -> Option<Arc<Mutex<Core>>> {
        self.shared.get()?.upgrade()
    }

    fn chat_launcher(&self) -> Option<tokio::process::Command> {
        let (program, args) = self.chat_command.as_ref()?.split_first()?;
        let mut process = tokio::process::Command::new(program);
        process
            .args(args)
            .env("SCP_DIR", &self.dir)
            .env_remove("SCP_OBJ_CHAT_REMOTE_PEEK")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .process_group(0);
        Some(process)
    }
}

/// Binds the broker's objectives: the external provider `SCP_OBJECTIVES_URL` names, started before the broker serves, and the side
/// chat launcher of the CLI.
pub async fn configure(
    core: &mut Core,
    env: &std::collections::BTreeMap<String, String>,
    cli: Option<&[String]>,
) -> Result<(), String> {
    core.restore_chats()
        .await
        .map_err(|_| "could not load the hub chat registry".to_owned())?;
    core.obj.remote_peek = env
        .get("SCP_OBJ_CHAT_REMOTE_PEEK")
        .is_some_and(|v| v == "1");
    core.obj.chat_command = cli.map(|cli| {
        cli.iter()
            .cloned()
            .chain(std::iter::once("obj-chat".to_owned()))
            .collect()
    });
    if let Some(command) = test_hook("SCP_TEST_OBJ_CHAT_COMMAND")
        .and_then(|c| serde_json::from_str::<Vec<String>>(&c).ok())
    {
        core.obj.chat_command = Some(command);
    }
    if let Some(provider) = external::provider_from_env(env)? {
        let external = Arc::new(external::External::new(provider, None));
        core.obj
            .served
            .store(external.start().await, Ordering::SeqCst);
        core.obj.external = Some(external);
    }
    Ok(())
}

/// starts retries for any unfinished startup flush and the external provider's background work
pub fn spawn(shared: &crate::core::SharedCore, core: &mut Core) {
    let _ = core.obj.shared.set(Arc::downgrade(shared));
    tokio::spawn(chat_sync::watchdog(
        Arc::downgrade(shared),
        core.obj.chat_changed.clone(),
    ));
    core.arm_obj_retry();
    if let Some(external) = core.obj.external.clone() {
        tokio::spawn(external.run(shared.clone()));
    }
}

/// An engine error as the broker answers it: its code, message, retry hint and detail.
pub(crate) fn rpc(error: RelayError) -> RpcError {
    let mut out = RpcError::new(error.code, error.message);
    if let Some(data) = out.data.as_mut() {
        if let Some(detail) = error.detail {
            data.extra.extend(detail);
        }
        if let Some(after) = error.retry_after_s.filter(|v| *v > 0) {
            data.extra.insert("retry_after".into(), json!(after));
        }
    }
    out
}

pub(crate) fn code_of(error: &RpcError) -> ErrorCode {
    error
        .data
        .as_ref()
        .map_or(ErrorCode::Unavailable, |d| d.code)
}

#[derive(Clone, Copy)]
struct Lent(*const Core);

// SAFETY: a `Lent` is only dereferenced on the task that lent it, inside the scope of the `&Core` borrow it was made from
// (`Core::lend`), and only for shared access; `Core` is `Sync`.
unsafe impl Send for Lent {}
unsafe impl Sync for Lent {}

tokio::task_local! {
    static LENT: Lent;
}

/// the core lent to this task's engine call, for the host
pub(crate) fn lent() -> Option<&'static Core> {
    let ptr = LENT.try_with(|lent| lent.0).ok()?;
    // SAFETY: the pointer comes from a `&Core` that outlives the `LENT` scope this runs in (see `Core::lend`); the reference never
    // leaves the host call that took it.
    Some(unsafe { &*ptr })
}

fn s(value: impl Into<String>) -> SqlValue {
    SqlValue::Text(value.into())
}

impl Core {
    /// runs engine work with this core lent to the host, as the TS engine reaches its core
    pub(crate) async fn lend<F: Future>(&self, work: F) -> F::Output {
        LENT.scope(Lent(self as *const Core), work).await
    }

    pub(crate) fn obj_directory(&self) -> DirectoryWrite {
        DirectoryWrite {
            directory: self.obj.directory.clone(),
            store: self.store.clone(),
            engine: self.obj.engine.clone(),
            outbox: self.obj.outbox.clone(),
            cache_epoch: self.obj_cache_epoch(),
            enlist: self.obj.driver.local()
                && self.obj.external.is_none()
                && self.obj.engine.host().review_host().is_some(),
        }
    }

    fn directory_writer(&self) -> Res<Arc<Writer>> {
        let writer = writer().ok_or_else(unavailable)?;
        writer.check(&self.obj.directory)?;
        Ok(writer)
    }

    pub(super) fn enlisted_outbox(&self) -> Res<Shared<Outbox>> {
        if self.obj.engine.sql().in_write_transaction() != Some(true) {
            return Err(unavailable());
        }
        if writer().is_some() {
            return Ok(self.directory_writer()?.batch.outbox.clone());
        }
        let key = store::active_key(self.store.as_ref()).ok_or_else(unavailable)?;
        if !sql::engine_writer(key, &self.obj.outbox) {
            return Err(unavailable());
        }
        Ok(self.obj.outbox.clone())
    }

    pub(super) async fn obj_savepoint<T>(
        &self,
        work: impl Future<Output = Result<T, RpcError>>,
    ) -> Result<T, RpcError> {
        if self.obj.engine.sql().in_write_transaction() != Some(true) {
            return Err(rpc(unavailable()));
        }
        self.obj
            .sql
            .scope()
            .map_err(rpc)?
            .savepoint(self.store.as_ref(), work)
            .await
    }

    pub(crate) async fn obj_before_binding(&self, principal: &str) -> Result<(), RpcError> {
        self.directory_writer()
            .map_err(rpc)?
            .binding(self, principal)
            .await
    }

    #[cfg(test)]
    pub(crate) fn review_work(&self) -> (u64, u64) {
        let directory = &self.obj.directory;
        (
            directory.probes.load(Ordering::Relaxed),
            directory.walks.load(Ordering::Relaxed),
        )
    }

    pub(crate) async fn obj_retire_batch_in_tx(
        &self,
        ids: &[String],
    ) -> Result<Impact<'static>, RpcError> {
        let writer = self.directory_writer().map_err(rpc)?;
        if !writer.tx.enlist {
            for id in ids {
                Box::pin(self.obj_retire_in_tx(id)).await?;
            }
            return Ok(Impact::All);
        }
        let (open, effects) = self
            .lend(writer.tx.engine.retire_controllers_in_tx(ids))
            .await
            .map_err(rpc)?;
        for out in effects {
            writer.stage(out);
        }
        // Neither release nor deletion opens a round. Still publish the directory revision.
        Ok(if open { Impact::All } else { Impact::Ids(&[]) })
    }

    fn advance_directory(&self) -> Result<Arc<Writer>, RpcError> {
        let writer = self.directory_writer().map_err(rpc)?;
        writer.tx.cache_epoch.fetch_add(1, Ordering::SeqCst);
        {
            let mut changes = locked(&writer.batch.changes);
            changes.revision = changes
                .revision
                .checked_add(1)
                .ok_or_else(|| rpc(unavailable()))?;
        }
        Ok(writer)
    }

    pub(crate) async fn obj_changed(
        &self,
        bindings: &[String],
        impact: Impact<'_>,
    ) -> Result<(), RpcError> {
        let writer = self.advance_directory()?;
        if !writer.tx.enlist {
            return Ok(());
        }
        for principal in bindings {
            writer.binding(self, principal).await?;
        }
        // Holders can predate activation. Only outstanding rounds need the permanent marker.
        if matches!(impact, Impact::Ids([])) || !writer.review_marked().await? {
            return Ok(());
        }
        self.reconcile_identities(&writer, impact).await
    }

    pub(crate) async fn obj_membership_changed(&self, row: &Row) -> Result<(), RpcError> {
        let writer = self.advance_directory()?;
        if writer.tx.enlist && self.obj.engine.reviews_enabled() {
            match row.get("marked") {
                Some(SqlValue::Int(0)) => locked(&writer.batch.changes).unmarked_membership = true,
                Some(SqlValue::Int(1)) => {
                    store::flush_writer_touches(self.store.as_ref()).await?;
                    self.reconcile_identities(&writer, Impact::All).await?;
                }
                _ => return Err(rpc(unavailable())),
            }
        }
        Ok(())
    }

    async fn reconcile_identities(
        &self,
        writer: &Writer,
        impact: Impact<'_>,
    ) -> Result<(), RpcError> {
        let out = match impact {
            Impact::Ids(ids) => self.lend(self.obj.engine.identity_changed_in_tx(ids)).await,
            Impact::All => {
                self.lend(self.obj.engine.all_identities_changed_in_tx())
                    .await
            }
        };
        writer.stage(out.map_err(rpc)?);
        Ok(())
    }

    pub(crate) async fn obj_retire_in_tx(&self, agent: &str) -> Result<(), RpcError> {
        self.directory_writer().map_err(rpc)?;
        self.lend(self.obj_release(agent)).await
    }

    pub(crate) async fn obj_map_in_tx(&self, grant: &Row, endpoint: &str) -> Result<(), RpcError> {
        self.directory_writer().map_err(rpc)?;
        self.lend(self.obj_map_grant(grant, endpoint)).await
    }

    /// one `obj_*` method of the local engine as `caller`
    pub(crate) async fn obj_call(
        &self,
        caller: &ObjCaller,
        method: &str,
        params: Map<String, Value>,
    ) -> Result<Value, RpcError> {
        self.lend(self.obj.engine.call(caller, method, Value::Object(params)))
            .await
            .map_err(rpc)
    }

    /// the actor a connection's objectives calls run as: none for a plain observer, which reads only
    pub(crate) fn obj_actor(&self, conn: ConnectionId) -> Result<Option<Actor>, RpcError> {
        let connection = self.connection(conn)?;
        if connection.mode == Mode::Observer && connection.lineage.is_none() {
            return Ok(None);
        }
        self.actor_of(conn).map(Some)
    }

    /// the actor a held wait polls as: the connection's, derived again, and refused once its endpoint is gone or retired
    pub(crate) async fn obj_live_actor(
        &self,
        conn: ConnectionId,
    ) -> Result<Option<Actor>, RpcError> {
        let actor = self.obj_actor(conn)?;
        if let Some(Actor::Endpoint { id, .. }) = &actor
            && self
                .by_id(id)
                .await?
                .is_none_or(|row| crate::world::is_gone(&row))
        {
            return Err(RpcError::new(
                ErrorCode::Unauthorized,
                "this connection has no endpoint",
            ));
        }
        Ok(actor)
    }

    /// the objectives caller a held wait polls as, derived again from the live connection before each read
    pub(crate) async fn obj_live_caller(&self, conn: ConnectionId) -> Result<ObjCaller, RpcError> {
        let actor = self.obj_live_actor(conn).await?;
        self.obj_caller(actor.as_ref()).await
    }

    /// the objectives caller an actor is: the human at a terminal is a steward; an observer reads only
    pub(crate) async fn obj_caller(&self, actor: Option<&Actor>) -> Result<ObjCaller, RpcError> {
        let human = || async { self.human_id().await?.ok_or_else(RpcError::internal) };
        Ok(match actor {
            None => ObjCaller {
                principal: human().await?,
                kind: ObjCallerKind::Human,
                steward: true,
                read_only: true,
            },
            Some(Actor::Human { tty }) => ObjCaller {
                principal: human().await?,
                kind: ObjCallerKind::Human,
                steward: *tty,
                read_only: false,
            },
            Some(Actor::Endpoint { id, auth }) => {
                let row = self.must_endpoint(id).await?;
                let id = text(&row, "id").unwrap_or_default().to_owned();
                if text(&row, "kind") == Some("human") {
                    ObjCaller {
                        principal: id,
                        kind: ObjCallerKind::Human,
                        steward: false,
                        read_only: false,
                    }
                } else {
                    ObjCaller {
                        principal: id,
                        kind: ObjCallerKind::Agent,
                        steward: false,
                        read_only: *auth == "lineage",
                    }
                }
            }
        })
    }

    /// the caller of a connection, for its watch
    pub(crate) async fn obj_conn_caller(&self, conn: ConnectionId) -> Result<ObjCaller, RpcError> {
        let actor = self.obj_actor(conn)?;
        self.obj_caller(actor.as_ref()).await
    }

    /// sends a notification to one connection
    pub(crate) fn obj_write(&self, conn: ConnectionId, method: &str, params: Value) {
        if let Some(events) = self
            .state
            .connections
            .get(&conn)
            .and_then(|c| c.events.as_ref())
        {
            let _ = events.send(json!({"jsonrpc": "2.0", "method": method, "params": params}));
        }
    }

    /// the connections watching objectives, with their watch
    pub(crate) fn obj_watchers(&mut self) -> Vec<(ConnectionId, Watch)> {
        let live: HashSet<ConnectionId> = self.state.connections.keys().copied().collect();
        self.obj.watch.retain(|conn, _| live.contains(conn));
        self.obj
            .watch
            .iter()
            .map(|(conn, watch)| (*conn, watch.clone()))
            .collect()
    }

    fn arm_obj_retry(&mut self) {
        if self.state.closing || self.obj.retry_armed || !locked(&self.obj.outbox).retrying() {
            return;
        }
        let Some(shared) = self.obj.shared.get().cloned() else {
            return;
        };
        self.obj.retry_armed = true;
        tokio::spawn(async move {
            tokio::time::sleep(FLUSH_INTERVAL).await;
            if let Some(shared) = shared.upgrade() {
                shared.lock().await.retry_obj_flush().await;
            }
        });
    }

    async fn retry_obj_flush(&mut self) {
        self.obj.retry_armed = false;
        if self.state.closing || !locked(&self.obj.outbox).retrying() {
            return;
        }
        self.obj_flush().await;
    }

    pub(crate) async fn obj_provider_delivery(
        &mut self,
        id: String,
        endpoints: Vec<String>,
        event: Value,
    ) {
        locked(&self.obj.outbox).deliveries.push(Delivery {
            id,
            endpoints,
            event,
        });
        self.obj_flush().await;
    }

    /// wakes the agents objectives messaged, starts and stops side chats, and sends each watcher the events of the spaces it sees
    pub(crate) async fn obj_flush(&mut self) {
        self.obj_flush_with_clock(Instant::now).await;
    }

    async fn obj_flush_with_clock(&mut self, now: impl Fn() -> Instant) {
        if store::has_active() || self.obj.driver.snapshot {
            return;
        }
        if self.obj.directory.barrier.try_read().is_err() {
            drop(self.obj.directory.barrier.read().await);
        }
        if self.obj.directory.uncertain.load(Ordering::Acquire)
            && !self.obj_directory().recover().await
        {
            return;
        }
        self.lend(self.obj.engine.flush()).await;
        let mut out = std::mem::take(&mut *locked(&self.obj.outbox));
        if !out.jobs && out.marks() == [0; 3] && self.obj.watch.is_empty() {
            return;
        }
        if out.jobs
            && let (Some(external), Some(shared)) = (self.obj.external.clone(), self.obj.core())
        {
            tokio::spawn(async move { external.jobs(&shared).await });
        }
        // Provider notices share the chat checkpoint but follow local events in dispatch order.
        out.chats.sort_by_key(ChatOut::is_provider);
        out.reverse();
        let mut dispatch = Dispatch {
            outbox: self.obj.outbox.clone(),
            rest: out,
        };
        while let Err(error) = self.obj_flush_each(&mut dispatch.rest).await {
            if dispatch.rest.keep_failed(&error, now()) {
                drop(dispatch);
                self.arm_obj_retry();
                break;
            }
        }
    }

    async fn obj_watch_callers(
        &self,
        watching: Vec<(ConnectionId, Watch)>,
    ) -> Result<Vec<(ConnectionId, Watch, ObjCaller)>, RpcError> {
        let mut watchers = Vec::new();
        for (conn, watch) in watching {
            match self.obj_live_caller(conn).await {
                Ok(caller) => watchers.push((conn, watch, caller)),
                Err(error) if code_of(&error) == ErrorCode::Unauthorized => continue,
                Err(error) => return Err(error),
            }
        }
        Ok(watchers)
    }

    /// the oldest entry is last, popped once its work is complete
    async fn obj_flush_each(&mut self, rest: &mut Outbox) -> Result<(), RpcError> {
        while let Some(d) = rest.deliveries.last_mut() {
            let rows = self
                .store
                .all("SELECT 1 AS y FROM messages WHERE id = ?", &[s(&d.id)])
                .await?;
            if !rows.is_empty() {
                let mut roots = Vec::new();
                for endpoint in &d.endpoints {
                    if let Some(root) = self.wakes_root(endpoint).await? {
                        roots.push(root);
                    }
                }
                for endpoint in d.endpoints.drain(..) {
                    self.state.wake(&endpoint);
                    self.wakers.kick(&endpoint);
                }
                for root in roots {
                    self.state.wake(&root);
                }
                self.notify_fleet(&d.event, true).await?;
            }
            rest.deliveries.pop();
            rest.delivery_failures = FlushFailures::default();
        }
        let mut watching = Some(self.obj_watchers());
        let mut watchers = Vec::new();
        while let Some(entry) = rest.chats.last() {
            match entry {
                ChatOut::Provider(_) => break,
                ChatOut::Start(chat) => {
                    let rows = self
                        .store
                        .all(
                            "SELECT 1 AS y FROM obj_chats WHERE id = ?",
                            &[s(&chat.chat)],
                        )
                        .await?;
                    if !rows.is_empty() {
                        self.obj_chat_start(chat.clone(), ChatOrigin::Local, None)
                            .await;
                    }
                }
                ChatOut::End(chat) => {
                    self.obj_chat_stop(&chat.chat, Some(&chat.endpoint)).await;
                }
                ChatOut::Message(m) => {
                    if let Some(connections) = watching.take() {
                        watchers = self.obj_watch_callers(connections).await?;
                    }
                    let mut readers = Vec::new();
                    for (conn, _, caller) in &watchers {
                        if self
                            .lend(self.obj.engine.for_host().chat_reader(caller, &m.chat))
                            .await
                            .map_err(rpc)?
                        {
                            readers.push(*conn);
                        }
                    }
                    for conn in readers {
                        self.obj_write(
                            conn,
                            "obj_chat",
                            json!({"chat": m.chat, "message": m.message}),
                        );
                    }
                }
            }
            rest.chats.pop();
            rest.chat_failures = FlushFailures::default();
        }
        while let Some(e) = rest.events.last() {
            let kept = self
                .store
                .all(
                    "SELECT id FROM obj_events WHERE space = ? AND seq = ?",
                    &[s(&e.space), SqlValue::Int(e.seq)],
                )
                .await?
                .first()
                .is_some_and(|row| text(row, "id") == Some(e.event.id.as_str()));
            if kept {
                if let Some(connections) = watching.take() {
                    watchers = self.obj_watch_callers(connections).await?;
                }
                let mut frames = Vec::new();
                for (conn, watch, caller) in &watchers {
                    if watch.has(&e.space)
                        && let Some(params) = self
                            .lend(self.obj.engine.for_host().watch_frame(caller, e))
                            .await
                            .map_err(rpc)?
                    {
                        frames.push((*conn, params));
                    }
                }
                for (conn, params) in frames {
                    self.obj_write(conn, "obj", params);
                }
            }
            rest.events.pop();
            rest.event_failures = FlushFailures::default();
        }
        while let Some(ChatOut::Provider(notice)) = rest.chats.last() {
            if let Some(connections) = watching.take() {
                watchers = self.obj_watch_callers(connections).await?;
            }
            notice.publish(self, &watchers);
            rest.chats.pop();
            rest.provider_failures = FlushFailures::default();
        }
        Ok(())
    }

    /// the open item a grant mapped this agent to, while it is still its agent
    pub(crate) async fn obj_objective_view(&self, row: &Row) -> Result<Option<Value>, RpcError> {
        let Some(objective) = text(row, "objective")
            .and_then(|o| serde_json::from_str::<Value>(o).ok())
            .filter(Value::is_object)
        else {
            return Ok(None);
        };
        if let Some(spend) = text(row, "obj_spend") {
            let shown = self
                .bridge()
                .is_some_and(|bridge| bridge.grant_visible(spend, row));
            return Ok(shown.then_some(objective));
        }
        if text(row, "obj_provider").is_some() && !self.obj_provider_visible(row) {
            return Ok(None);
        }
        if self.obj.external.is_some() {
            return Ok(Some(objective));
        }
        let item = objective["item"].as_str().unwrap_or_default();
        let id = text(row, "id").unwrap_or_default();
        let open = self
            .lend(self.obj.engine.for_host().objective_open(item, id))
            .await
            .map_err(rpc)?;
        Ok(open.then_some(objective))
    }

    pub(crate) async fn holds_objective(&self, row: &Row) -> Result<bool, RpcError> {
        if self.obj.external.is_some() {
            return Ok(text(row, "objective").is_some());
        }
        let agent = text(row, "id").ok_or_else(RpcError::internal)?;
        Ok(!self.store.all(
            "SELECT 1 AS y FROM obj_items WHERE agent = ? AND state_cat NOT IN ('completed', 'canceled') AND archived_at IS NULL LIMIT 1",
            &[s(agent)],
        ).await?.is_empty())
    }

    /// hands a retired agent's items to its spawn parent, in the local engine or through the external provider; the provider's
    /// call is a host job written with the caller's change, so a change that rolls back releases nothing
    pub(crate) async fn obj_release(&self, agent: &str) -> Result<(), RpcError> {
        let Some(external) = self.obj.external.clone() else {
            let holds = self
                .store
                .all(
                    "SELECT 1 AS y FROM obj_items WHERE agent = ? LIMIT 1",
                    &[s(agent)],
                )
                .await?;
            if !holds.is_empty() {
                self.lend(self.obj.engine.for_host().release(agent))
                    .await
                    .map_err(rpc)?;
            }
            return Ok(());
        };
        let parent = match self.by_id(agent).await? {
            Some(row) => self.ancestors(&row).await?.into_iter().next(),
            None => None,
        };
        let payload = json!({"agent": agent, "to": parent.unwrap_or_else(|| "none".into())});
        self.obj_job_add("obj_release", &payload, 0).await?;
        if let Some(writer) = writer() {
            locked(&writer.batch.outbox).jobs = true;
            return Ok(());
        }
        let shared = self.obj.core();
        tokio::spawn(async move {
            if let Some(shared) = shared {
                external.jobs(&shared).await;
            }
        });
        Ok(())
    }

    /// a reply to an ask's message, stored as its answer by the local engine or the external provider; inside the broker's open
    /// transaction, or while the ask's own registration waits for a retry, the provider's copy waits as a host job
    pub(crate) async fn obj_answered(
        &self,
        message: &str,
        from: &str,
        body: &str,
    ) -> Result<(), RpcError> {
        let payload = json!({"message": message, "from": from, "body": body});
        let registering = self.obj.external.is_some() && self.obj_ask_registering(message).await?;
        match self.obj.external.clone() {
            Some(external)
                if registering || crate::store::active(self.store.as_ref()).is_some() =>
            {
                self.obj_job_add("obj_answered", &payload, 0).await?;
                let shared = self.obj.core();
                tokio::spawn(async move {
                    if let Some(shared) = shared {
                        external.jobs(&shared).await;
                    }
                });
                Ok(())
            }
            Some(external) => {
                self.obj_spawn_job(external, "obj_answered", payload);
                Ok(())
            }
            None => self
                .lend(self.obj.engine.for_host().answered(message, from, body))
                .await
                .map(|_| ())
                .map_err(rpc),
        }
    }

    /// Standalone, hub and external provider mappings are best effort.
    pub(crate) async fn obj_map_grant(&self, grant: &Row, endpoint: &str) -> Result<(), RpcError> {
        let Some(spec) =
            text(grant, "objective").and_then(|o| serde_json::from_str::<Value>(o).ok())
        else {
            return Ok(());
        };
        let Value::Object(spec) = spec else {
            return Ok(());
        };
        let issuer = text(grant, "issuer").unwrap_or_default();
        let outbox = match writer() {
            Some(_) => self.enlisted_outbox().map_err(rpc)?,
            None => self.obj.outbox.clone(),
        };
        let marks = locked(&outbox).marks();
        let mapping = async {
            let (Some(row), Some(granter)) =
                (self.by_id(endpoint).await?, self.by_id(issuer).await?)
            else {
                return Ok(());
            };
            let granter_item = text(&granter, "objective")
                .and_then(|o| serde_json::from_str::<Value>(o).ok())
                .and_then(|o| o["item"].as_str().map(str::to_owned));
            let org_parent = text(&granter, "obj_spend").is_some();
            let org = match spec.get("item").filter(|v| !v.is_null()) {
                Some(item) => calls::ref_home(self, Some(item)).await? == Some(calls::Home::Org),
                None => org_parent,
            };
            if org {
                if let Err(error) = self
                    .obj_queue_grant(grant, &granter, &row, spec, granter_item.as_deref())
                    .await
                {
                    tracing::warn!(error = %error.message, "objectives: a hub grant's mapping could not be queued");
                }
                return Ok(());
            }
            let title = text(&row, "title")
                .or_else(|| text(&row, "handle"))
                .unwrap_or("worker");
            if let Some(external) = self.obj.external.clone() {
                return self
                    .obj_queue_provider_grant(
                        external,
                        grant,
                        &granter,
                        &row,
                        spec,
                        granter_item.filter(|_| !org_parent),
                    )
                    .await;
            }
            let caller = if text(&granter, "kind") == Some("agent") {
                ObjCaller {
                    principal: text(&granter, "id").unwrap_or_default().to_owned(),
                    kind: ObjCallerKind::Agent,
                    steward: false,
                    read_only: false,
                }
            } else {
                ObjCaller {
                    principal: self.human_id().await?.ok_or_else(RpcError::internal)?,
                    kind: ObjCallerKind::Human,
                    steward: true,
                    read_only: false,
                }
            };
            self.obj_atomic(async {
                let mapped = self
                    .lend(self.obj.engine.for_host().map_objective(
                        &caller,
                        endpoint,
                        &spec,
                        title,
                        granter_item.as_deref(),
                    ))
                    .await
                    .map_err(rpc)?;
                if mapped.is_object() {
                    self.store
                        .all(
                            "UPDATE endpoints SET objective = ?, obj_spend = NULL,
                             obj_provider = NULL WHERE id = ?",
                            &[s(mapped.to_string()), s(endpoint)],
                        )
                        .await?;
                }
                Ok(())
            })
            .await
        };
        if let Err(error) = mapping.await {
            locked(&outbox).rollback(marks);
            if let Some(writer) = writer()
                && writer.review_marked().await?
            {
                return Err(error);
            }
            tracing::warn!(error = %error.message, "objectives: a spawn grant's mapping failed and maps nothing");
        }
        Ok(())
    }

    /// runs a host call to the external provider off the core: tried now, and kept for the retry pass when the provider is down
    pub(crate) fn obj_spawn_job(
        &self,
        external: Arc<external::External>,
        method: &'static str,
        payload: Value,
    ) {
        if let Some(shared) = self.obj.core() {
            tokio::spawn(external.job(&shared, method, payload));
        }
    }

    /// the side chats objectives ends during the sweep, and its retention purge
    pub(crate) async fn obj_sweep(&mut self) {
        self.sweep_chat_markers(crate::core::now_ms()).await;
        let now = self
            .bridge()
            .map_or_else(crate::core::now_ms, |bridge| bridge.grant_now());
        if let Err(error) = self.obj_expire_grants(now).await {
            tracing::warn!(%error, "objectives: grant expiry failed");
        }
        let due = self
            .store
            .all(
                "SELECT 1 AS y WHERE EXISTS (SELECT 1 FROM obj_chats) OR EXISTS (SELECT 1 FROM obj_asks)",
                &[],
            )
            .await
            .is_ok_and(|rows| !rows.is_empty());
        if !due {
            return;
        }
        if let Err(error) = self.lend(self.obj.engine.for_host().sweep_chats()).await {
            tracing::warn!(%error, "objectives: the chat sweep failed");
        }
    }

    /// stops a chat's launcher: the process this broker started, and any connection of the chat endpoint
    pub(crate) async fn obj_chat_stop(&self, chat: &str, endpoint: Option<&str>) {
        if self.registered_chat(chat).is_some() {
            return;
        }
        if let Some(child) = locked(&self.obj.chats).get(&ChatId::Legacy(chat.to_owned())) {
            child.stop.notify_one();
        }
        let tail = chat.char_indices().rev().nth(5).map_or(0, |(at, _)| at);
        let handle = endpoint.map_or_else(|| format!("chat-{}", &chat[tail..]), str::to_owned);
        if handle.starts_with("chat-")
            && let Ok(Some(row)) = self.by_handle(&handle).await
            && self.local_row(&row)
            && text(&row, "harness") == Some("obj-chat")
            && text(&row, "labels")
                .and_then(|v| serde_json::from_str::<Value>(v).ok())
                .is_some_and(|labels| labels["obj_chat"] == chat)
            && let Some(id) = text(&row, "id")
        {
            self.state.close_endpoint(id, 0);
        }
    }

    async fn chat_digest(&mut self, chat: &ObjChatLaunch, origin: ChatOrigin<'_>) -> Option<Value> {
        if chat.mode != "seeded"
            || chat.item.is_empty()
            || !(1..=9_007_199_254_740_991).contains(&chat.at_seq)
            || (!matches!(origin, ChatOrigin::Local) && !self.obj.remote_peek)
        {
            return None;
        }
        let seed: Value = serde_json::from_str(&chat.seed).ok()?;
        let context = &seed["context"];
        if seed["at_seq"] != chat.at_seq || context["item"]["id"] != chat.item {
            return None;
        }
        let mut events = context["activity"]
            .as_array()?
            .iter()
            .filter(|e| e["seq"] == chat.at_seq && e["item"] == chat.item);
        let stamp = events.next()?["at"].as_str()?;
        if events.next().is_some() || !(stamp.ends_with(['Z', 'z']) || stamp.ends_with("+00:00")) {
            return None;
        }
        let at = scp_core::protocol::parse_timestamp(stamp)?;
        let principal = &context["agent"]["principal"];
        let target = self.by_id(&chat.source).await.ok()??;
        let handle = text(&target, "handle")?;
        if principal["kind"] != "agent"
            || text(&target, "kind") != Some("agent")
            || !self.local_row(&target)
            || crate::world::retired(handle)
        {
            return None;
        }
        match origin {
            ChatOrigin::Hub {
                address: endpoint, ..
            } => {
                let account = self
                    .federation
                    .account
                    .as_deref()
                    .filter(|s| !s.is_empty())?;
                let bridge = self.bridge()?;
                let machine = &bridge.config.machine;
                if !bridge.connected()
                    || !self.mirrored(&bridge.config.mirror, &target)
                    || endpoint != format!("{account}/{machine}/{handle}")
                    || principal["address"] != endpoint
                {
                    return None;
                }
            }
            ChatOrigin::Local | ChatOrigin::Provider(_) => {
                if principal["id"] != chat.source {
                    return None;
                }
                if let ChatOrigin::Provider(source) = origin
                    && source != chat.source
                    && source != handle
                    && source != crate::views::address(&target)
                {
                    return None;
                }
            }
        }
        self.load_policy().await.ok()?;
        if self.policy_error.is_some() {
            return None;
        }
        self.peek_for_chat(&target, chat.at_seq, at).await.ok()?
    }

    /// starts a side chat's launcher detached, its request on stdin; a broker without one marks the chat failed. `report` takes its
    /// failure or exit; by default the local engine's `chat_failed`
    pub(crate) async fn obj_chat_start(
        &mut self,
        chat: ObjChatLaunch,
        origin: ChatOrigin<'_>,
        report: Option<external::Report>,
    ) -> bool {
        let id = match origin {
            ChatOrigin::Hub {
                sync: Some((key, _)),
                ..
            } => ChatId::Synced(key.clone()),
            _ if self.registered_chat(&chat.chat).is_some() => return false,
            _ => ChatId::Legacy(chat.chat.clone()),
        };
        if locked(&self.obj.chats).contains_key(&id) {
            return false;
        }
        let shared = self.obj.core();
        let report = report.unwrap_or_else(|| {
            let shared = shared.clone();
            let id = chat.chat.clone();
            Arc::new(move |reason: String, clean: bool| {
                let shared = shared.clone();
                let id = id.clone();
                tokio::spawn(async move {
                    let Some(shared) = shared else {
                        return;
                    };
                    let core = shared.lock().await;
                    if let Err(error) = core
                        .lend(core.obj.engine.for_host().chat_failed(&id, &reason, clean))
                        .await
                    {
                        tracing::warn!(%error, "objectives: a chat's failure was not stored");
                    }
                });
            })
        });
        let Some(mut process) = self.obj.chat_launcher() else {
            if let ChatOrigin::Hub { pin: Some(pin), .. } = origin {
                self.bridge_changed(&pin.id);
                report(SOURCE_CHANGED.into(), false);
            } else {
                report("unsupported".into(), false);
            }
            return false;
        };
        let mut line = match serde_json::to_value(&chat) {
            Ok(Value::Object(fields)) => fields,
            _ => Map::new(),
        };
        line.insert("scp".into(), json!(1));
        line.insert("event".into(), json!("chat"));
        if let Some(digest) = self.chat_digest(&chat, origin).await {
            line.insert("peek_digest".into(), digest);
        }
        if let ChatOrigin::Hub {
            address,
            pin: Some(pin),
            ..
        } = origin
            && (chat.source != pin.id
                || !pin.source.modes().contains(&chat.mode.as_str())
                || !pin.current(self, address).await)
        {
            report(SOURCE_CHANGED.into(), false);
            return false;
        }
        if let ChatOrigin::Hub {
            sync: Some((key, generation)),
            ..
        } = origin
        {
            if self.live_chat(key).is_err()
                || !key.owns(self)
                || !self.bridge().is_some_and(|b| b.sync_link(generation))
            {
                return false;
            }
            line.insert("chat_sync".into(), json!(true));
        }
        let input = format!("{}\n", Value::Object(line));
        let mut child = match process.spawn() {
            Ok(child) => child,
            Err(_) => {
                report("the launcher could not start".into(), false);
                return false;
            }
        };
        if let ChatId::Synced(key) = &id {
            self.chat_spawned(key);
        }
        let chats = self.obj.chats.clone();
        let stop = Arc::new(Notify::new());
        locked(&chats).insert(
            id.clone(),
            Launcher {
                report: report.clone(),
                stop: stop.clone(),
            },
        );
        if let Some(mut stdin) = child.stdin.take() {
            tokio::spawn(async move {
                use tokio::io::AsyncWriteExt;
                let _ = stdin.write_all(input.as_bytes()).await;
                let _ = stdin.shutdown().await;
            });
        }
        tokio::spawn(async move {
            let legacy = matches!(id, ChatId::Legacy(_));
            let status = tokio::select! {
                status = child.wait() => status,
                _ = stop.notified() => {
                    if let Some(pid) = child.id().and_then(|id| i32::try_from(id).ok()) {
                        unsafe { libc::kill(pid, libc::SIGTERM) };
                    }
                    if legacy {
                        child.wait().await
                    } else {
                        match tokio::time::timeout(LAUNCHER_KILL_GRACE, child.wait()).await {
                            Ok(status) => status,
                            Err(_) => {
                                let _ = child.start_kill();
                                child.wait().await
                            }
                        }
                    }
                }
            };
            let remove = || {
                let mut children = locked(&chats);
                if children
                    .get(&id)
                    .is_some_and(|c| Arc::ptr_eq(&c.stop, &stop))
                {
                    children.remove(&id);
                    true
                } else {
                    false
                }
            };
            if let (ChatId::Synced(key), Some(shared)) = (&id, shared) {
                let mut core = shared.lock().await;
                if !remove() || core.state.closing {
                    return;
                }
                let Some(launch) = core.obj.reservations.get(key) else {
                    return;
                };
                if launch.stopped_at.is_some() {
                    return;
                }
                let expired = !launch.active(tokio::time::Instant::now());
                core.stop_hub_chat(key, crate::core::now_ms()).await;
                if expired {
                    report("chat confirmation timed out".into(), false);
                    return;
                }
            } else if !remove() {
                return;
            }
            match status.ok().and_then(|s| s.code()) {
                Some(0) => report("the launcher exited".into(), true),
                Some(code) => report(format!("the launcher exited {code}"), false),
                None => report("the launcher exited".into(), legacy),
            }
        });
        true
    }

    /// the objective a grant carries: `{item?, kind?, brief?}` or `false`, checked and stored as JSON
    pub(crate) fn objective_param(value: Option<&Value>) -> Result<Option<String>, RpcError> {
        let o = match value {
            None | Some(Value::Null) => return Ok(None),
            Some(Value::Bool(false)) => return Ok(Some("false".into())),
            Some(Value::Object(o)) => o,
            Some(_) => {
                return Err(RpcError::invalid_params(
                    "objective is {item?, kind?, brief?} or false",
                ));
            }
        };
        for k in o.keys() {
            if !["item", "kind", "brief"].contains(&k.as_str()) {
                return Err(RpcError::invalid_params(format!("objective takes no {k}")));
            }
        }
        let item = match o.get("item") {
            None => None,
            Some(Value::String(item))
                if !item.trim().is_empty() && item.encode_utf16().count() <= 512 =>
            {
                Some(item.trim().to_owned())
            }
            Some(_) => return Err(RpcError::invalid_params("objective.item is an item")),
        };
        let kind = match o.get("kind") {
            None => None,
            Some(Value::String(kind)) if kind == "issue" || kind == "project" => Some(kind.clone()),
            Some(_) => {
                return Err(RpcError::invalid_params(
                    "objective.kind is issue or project",
                ));
            }
        };
        let brief = match o.get("brief") {
            None => None,
            Some(Value::String(brief)) if brief.len() <= 65_536 => Some(brief.clone()),
            Some(_) => {
                return Err(RpcError::invalid_params(
                    "objective.brief is text of at most 65536 bytes",
                ));
            }
        };
        if item.is_none() && kind.is_none() {
            return Err(RpcError::invalid_params(
                "objective names an item, a kind or both",
            ));
        }
        if brief
            .as_deref()
            .is_some_and(|b| crate::scrub::find_secret(b).is_some())
        {
            return Err(RpcError::new(
                ErrorCode::SecretRefused,
                "the brief looks like it carries a credential",
            ));
        }
        let mut out = Map::new();
        if let Some(item) = item.filter(|i| !i.is_empty()) {
            out.insert("item".into(), json!(item));
        }
        if let Some(kind) = kind {
            out.insert("kind".into(), json!(kind));
        }
        if let Some(brief) = brief.filter(|b| !b.is_empty()) {
            out.insert("brief".into(), json!(brief));
        }
        Ok(Some(Value::Object(out).to_string()))
    }

    /// the host record of an objectives hold, needed before its message can be delivered
    pub(crate) async fn obj_held(&self, hold: &str) -> Result<Value, RpcError> {
        let kept = self.obj_state(&format!("hold:{hold}"), None).await?;
        kept.and_then(|s| serde_json::from_str::<Value>(&s).ok())
            .filter(Value::is_object)
            .ok_or_else(|| {
                RpcError::new(
                    ErrorCode::Unavailable,
                    "this hold can only be refused because its Objectives record is missing",
                )
            })
    }
}

#[cfg(test)]
mod review_directory {
    use super::*;
    use crate::paths::Paths;
    use crate::proto::Limits;
    use tokio::sync::mpsc;

    async fn home() -> Core {
        let dir =
            std::env::temp_dir().join(format!("scp-directory-{:032x}", rand::random::<u128>()));
        std::fs::create_dir(&dir).expect("directory");
        let paths = Paths::new(dir.clone());
        let store = Engine::Sqlite.open(&paths.database).expect("store");
        Core::new(store, Limits::default(), paths, dir.join("policy.json"))
            .await
            .expect("core")
    }

    fn delivery(id: &str) -> Delivery {
        Delivery {
            id: id.into(),
            endpoints: Vec::new(),
            event: Value::Null,
        }
    }

    struct Provider;

    #[async_trait::async_trait]
    impl scp_objectives::ObjectivesProvider for Provider {
        fn name(&self) -> String {
            "test".into()
        }

        fn capabilities(&self) -> Vec<String> {
            vec![
                "objectives.reviews".into(),
                "objectives.reviews.org".into(),
                "objectives.wake".into(),
            ]
        }

        fn limits(&self) -> Map<String, Value> {
            Map::new()
        }

        async fn call(
            &self,
            _: &scp_objectives::ObjProviderCaller,
            _: &str,
            _: Map<String, Value>,
        ) -> Res<Value> {
            unreachable!()
        }

        async fn sync_principals(&self, _: Vec<Map<String, Value>>) -> Res<()> {
            unreachable!()
        }
    }

    #[tokio::test]
    async fn replica_inherits_description_only_and_provider_offers_are_filtered() {
        let mut core = home().await;
        let pinned = core.store.pinned().await.expect("pin").expect("reader");
        core.obj.source_ready = true;
        let replica = core.obj.replica(pinned);
        assert!(
            replica
                .capabilities()
                .contains(&"objectives.reviews".into())
        );
        assert!(!replica.local_review_writer());
        assert!(!replica.engine.reviews_enabled());
        assert!(!replica.engine.sql().supports_sqlite_review_guards());
        core.obj.external = Some(Arc::new(external::External::new(Arc::new(Provider), None)));
        assert_eq!(
            core.obj.capabilities(),
            ["objectives", "objectives.reviews", "objectives.wake"]
        );
        assert!(!core.obj.local_review_writer());
        core.obj.served.store(false, Ordering::SeqCst);
        assert!(core.obj.capabilities().is_empty());
        assert!(replica.capabilities().is_empty());
    }

    #[tokio::test]
    async fn provider_housekeeping_is_ordered_and_transactional() {
        let mut core = home().await;
        core.obj.external = Some(Arc::new(external::External::new(Arc::new(Provider), None)));
        core.store
            .all(
                "INSERT INTO endpoints (id, handle, kind, harness, created_at, depth) VALUES
                 ('ep_old', 'old', 'agent', 'test', 1, 0),
                 ('ep_new', 'new', 'agent', 'test', 2, 0)",
                &[],
            )
            .await
            .expect("workers");
        let human = core.human_id().await.unwrap().unwrap();
        let grant = Row::from([
            ("issuer".into(), s(human)),
            ("objective".into(), s(r#"{"kind":"issue"}"#)),
        ]);
        let tx = core.obj_directory();
        assert!(!tx.enlist);
        for rollback in [true, false] {
            let result = tx
                .run(async {
                    core.obj_retire_in_tx("ep_old").await.expect("release");
                    core.obj_map_in_tx(&grant, "ep_new").await.expect("map");
                    assert!(!locked(&core.obj.outbox).jobs);
                    if rollback {
                        assert_eq!(core.obj_jobs_due(10).await.expect("staged jobs").len(), 2);
                        return Err(RpcError::internal());
                    }
                    Ok(())
                })
                .await;
            assert_eq!(result.is_err(), rollback);
            assert_eq!(locked(&core.obj.outbox).jobs, !rollback);
            let jobs = core.obj_jobs_due(10).await.expect("due jobs");
            if rollback {
                assert!(jobs.is_empty());
            } else {
                assert_eq!(jobs.len(), 2);
                assert_eq!(jobs[0].1, "obj_release");
                assert_eq!(jobs[0].2["agent"], "ep_old");
                assert_eq!(jobs[1].1, "obj_grant_map");
                assert_eq!(jobs[1].2["endpoint"], "ep_new");
            }
        }
    }

    #[tokio::test]
    async fn pins_and_writers_require_the_right_directory_and_transaction() {
        let core = home().await;
        let other = home().await;
        let dir = &core.obj.directory;
        let tx = core.obj_directory();
        assert!(dir.pin().await.is_err());
        assert!(other.lend(dir.pin()).await.is_err());
        let pin = core.lend(dir.pin()).await.expect("pin");
        assert!(dir.barrier.try_write().is_err());
        drop(pin);
        assert!(dir.barrier.try_write().is_ok());
        assert!(core.enlisted_outbox().is_err());
        assert!(core.obj_before_binding("missing").await.is_err());
        assert!(core.obj_retire_in_tx("missing").await.is_err());
        assert!(core.obj_map_in_tx(&Row::new(), "missing").await.is_err());
        store::transaction(core.store.clone(), async {
            assert!(core.lend(dir.pin()).await.is_err());
            assert!(core.enlisted_outbox().is_err());
            assert!(tx.run(async { Ok(()) }).await.is_err());
            assert!(
                publish_internal(&core.obj.engine, ObjOutbox::default())
                    .await
                    .is_err()
            );
            Ok::<_, RpcError>(())
        })
        .await
        .expect("unowned writer");
        let sql = core.obj.engine.sql();
        sql.transaction(Box::pin(async {
            let queue = core.enlisted_outbox()?;
            assert!(Arc::ptr_eq(&queue, &core.obj.outbox));
            sql.read(Box::pin(async {
                assert!(core.enlisted_outbox().is_err());
                assert!(tx.run(async { Ok(()) }).await.is_err());
                Ok(Value::Null)
            }))
            .await
        }))
        .await
        .expect("engine writer");
        tx.run(async {
            assert!(other.obj_directory().run(async { Ok(()) }).await.is_err());
            assert!(other.obj.directory.revision().is_err());
            assert!(other.enlisted_outbox().is_err());
            assert!(
                publish_internal(&other.obj.engine, ObjOutbox::default())
                    .await
                    .is_err()
            );
            Ok(())
        })
        .await
        .expect("directory writer");
        let replica = core.replica(0).await.expect("replica").expect("reader");
        assert!(replica.obj_directory().run(async { Ok(()) }).await.is_err());
    }

    #[tokio::test]
    async fn nested_units_restore_revision_failure_and_both_queues() {
        let core = home().await;
        let tx = core.obj_directory();
        let dir = &tx.directory;
        let epoch = tx.cache_epoch.load(Ordering::SeqCst);
        tx.run(async {
            let queue = core.enlisted_outbox().map_err(rpc)?;
            assert!(!Arc::ptr_eq(&queue, &core.obj.outbox));
            locked(&queue).deliveries.push(delivery("kept"));
            core.obj_changed(&[], Impact::Ids(&[])).await?;
            assert_eq!(dir.revision().expect("staged"), 1);
            assert_eq!(dir.revision.load(Ordering::Acquire), 0);
            let failed = tx
                .run(async {
                    core.obj_changed(&[], Impact::All).await?;
                    assert_eq!(dir.revision().expect("second"), 2);
                    locked(&queue).deliveries.push(delivery("discarded"));
                    publish_internal(
                        &core.obj.engine,
                        ObjOutbox {
                            purges: vec!["chat:discarded".into()],
                            ..ObjOutbox::default()
                        },
                    )
                    .await
                    .map_err(rpc)?;
                    assert_eq!(locked(&writer().unwrap().batch.changes).effects.len(), 1);
                    locked(&queue).failed = Some("failed host write".into());
                    Ok(())
                })
                .await;
            assert!(failed.is_err());
            assert!(locked(&queue).failed.is_none());
            assert_eq!(locked(&queue).deliveries.len(), 1);
            assert!(locked(&writer().unwrap().batch.changes).effects.is_empty());
            assert_eq!(dir.revision().expect("restored"), 1);
            assert!(locked(&core.obj.outbox).deliveries.is_empty());
            Ok(())
        })
        .await
        .expect("commit");
        assert_eq!(dir.revision().expect("published"), 1);
        assert!(tx.cache_epoch.load(Ordering::SeqCst) >= epoch + 3);
        assert_eq!(locked(&core.obj.outbox).deliveries[0].id, "kept");

        let failed = tx
            .run(async {
                core.obj_changed(&[], Impact::All).await?;
                let queue = core.enlisted_outbox().map_err(rpc)?;
                locked(&queue).deliveries.push(delivery("lost"));
                locked(&queue).failed = Some("abort".into());
                Ok(())
            })
            .await;
        assert!(failed.is_err());
        assert_eq!(dir.revision().expect("unchanged"), 1);
        assert_eq!(locked(&core.obj.outbox).deliveries.len(), 1);
    }

    #[tokio::test]
    async fn abandoned_host_savepoint_settles_before_engine_work() {
        let core = home().await;
        let tx = core.obj_directory();
        core.store
            .all("CREATE TABLE t (v INTEGER)", &[])
            .await
            .unwrap();
        tx.run(async {
            let queue = core.enlisted_outbox().map_err(rpc)?;
            let started = Notify::new();
            {
                let work = core.obj_savepoint(async {
                    core.store.all("INSERT INTO t VALUES (1)", &[]).await?;
                    core.obj_changed(&[], Impact::Ids(&[])).await?;
                    locked(&queue).deliveries.push(delivery("discarded"));
                    started.notify_one();
                    std::future::pending::<Result<(), RpcError>>().await
                });
                tokio::pin!(work);
                tokio::select! {
                    _ = started.notified() => {}
                    _ = &mut work => panic!("savepoint should be pending"),
                }
            }
            assert!(store::poisoned());
            assert!(locked(&queue).deliveries.is_empty());
            assert_eq!(tx.directory.revision().expect("restored"), 0);
            let rows = core
                .obj
                .engine
                .sql()
                .all("SELECT v FROM t", &[])
                .await
                .map_err(rpc)?;
            assert!(rows.is_empty());
            assert!(!store::poisoned());
            Ok(())
        })
        .await
        .expect("settled writer");
        assert!(locked(&core.obj.outbox).deliveries.is_empty());
    }

    #[tokio::test]
    async fn dropped_outer_work_releases_the_pin_without_publishing() {
        let core = home().await;
        let tx = core.obj_directory();
        let started = Notify::new();
        let epoch = tx.cache_epoch.load(Ordering::SeqCst);
        {
            let work = tx.run(async {
                core.obj_changed(&[], Impact::Ids(&[])).await?;
                let queue = core.enlisted_outbox().map_err(rpc)?;
                locked(&queue).deliveries.push(delivery("cancelled"));
                started.notify_one();
                std::future::pending::<Result<(), RpcError>>().await
            });
            tokio::pin!(work);
            tokio::select! {
                _ = started.notified() => {}
                _ = &mut work => panic!("writer should be pending"),
            }
        }
        assert!(tx.directory.barrier.try_read().is_ok());
        assert_eq!(tx.directory.revision().expect("revision"), 0);
        assert!(tx.cache_epoch.load(Ordering::SeqCst) >= epoch + 2);
        assert!(locked(&core.obj.outbox).deliveries.is_empty());
        assert!(writer().is_none());
        assert!(!store::has_active());
    }

    #[tokio::test]
    async fn directory_completion_outlives_the_commit_waiter() {
        use crate::store::review_completion::Gate;

        let mut core = home().await;
        for fail in [false, true] {
            let gate = Arc::new(Gate {
                fail,
                ..Gate::default()
            });
            core.store = gate.clone();
            core.obj = Obj::new(gate.clone(), core.paths.dir.clone());
            let tx = core.obj_directory();
            {
                let work = tx.run(async {
                    core.obj_changed(&[], Impact::All).await?;
                    let queue = core.enlisted_outbox().map_err(rpc)?;
                    locked(&queue).deliveries.push(delivery("staged"));
                    Ok(())
                });
                tokio::pin!(work);
                tokio::select! {
                    _ = gate.started.notified() => {}
                    _ = &mut work => panic!("commit has not been released"),
                }
            }
            assert!(tx.directory.barrier.try_read().is_err());
            assert_eq!(tx.directory.revision().unwrap(), 0);
            assert!(locked(&tx.outbox).deliveries.is_empty());
            gate.release.notify_one();
            let _pin = core.lend(tx.directory.pin()).await.expect("released");
            assert_eq!(tx.directory.revision().unwrap(), u64::from(!fail));
            assert_eq!(locked(&tx.outbox).deliveries.len(), usize::from(!fail));
        }
    }

    #[tokio::test]
    async fn lost_commit_requires_unique_evidence_before_resuming() {
        let core = home().await;
        let tx = core.obj_directory();
        let dir = &tx.directory;
        let human = core.human_id().await.unwrap().unwrap();
        core.store
            .all(
                "INSERT INTO messages (id, thread, kind, from_ep, to_addr, body, mime, data_class, attachments, hop, created_at, expires_at) VALUES ('msg_kept', 'obj:item', 'request', ?, 'local/', 'ask', 'text/plain', 'public', '[]', 0, 1, 2)",
                &[s(human)],
            )
            .await
            .expect("committed message");
        let messages = [Some("msg_absent"), Some("msg_kept"), None];
        for (index, id) in messages.into_iter().enumerate() {
            let batch = Arc::new(Batch::default());
            batch.committing.store(true, Ordering::Release);
            locked(&batch.changes).revision = 1 + index as u64;
            if let Some(id) = id {
                locked(&batch.outbox).deliveries.push(delivery(id));
            }
            drop(Completion {
                tx: tx.clone(),
                batch,
                _guard: dir.barrier.clone().write_owned().await,
                complete: false,
            });
            assert!(core.lend(dir.pin()).await.is_err());
            assert!(dir.revision().is_err());
            assert!(tx.run(async { Ok(()) }).await.is_err());
            assert_eq!(tx.recover().await, id.is_some());
            match id {
                Some("msg_absent") => {
                    assert_eq!(dir.revision().unwrap(), 0);
                    assert!(locked(&tx.outbox).deliveries.is_empty());
                }
                Some(_) => {
                    assert_eq!(dir.revision().unwrap(), 2);
                    assert!(tx.recover().await);
                    assert_eq!(locked(&tx.outbox).deliveries.len(), 1);
                }
                None => {
                    assert!(dir.revision().is_err());
                    assert!(locked(&tx.outbox).pending.is_some());
                }
            }
        }
    }

    fn watch(core: &mut Core, agent: Option<&str>) -> mpsc::UnboundedReceiver<Value> {
        let id = core.state.connect();
        let mode = if agent.is_some() {
            Mode::Agent
        } else {
            Mode::Human { tty: true }
        };
        core.state.bind(id, agent.map(str::to_owned), mode);
        let (send, receive) = mpsc::unbounded_channel();
        core.state.connections.get_mut(&id).unwrap().events = Some(send);
        core.obj.watch.insert(id, Watch::All);
        receive
    }

    #[tokio::test]
    async fn cancelled_dispatch_resumes_once_in_order_and_rechecks_membership() {
        let mut core = home().await;
        let caller = core
            .obj_caller(Some(&Actor::Human { tty: true }))
            .await
            .expect("caller");
        core.store
            .all(
                "INSERT INTO endpoints (id, handle, kind, harness, created_at, labels) VALUES ('ep_peer', 'peer', 'agent', 'test', 1, '{}')",
                &[],
            )
            .await
            .expect("endpoint");
        for (method, params) in [
            ("obj_space_create", json!({"slug": "alpha", "key": "ALP"})),
            (
                "obj_space_member",
                json!({"space": "alpha", "principal": "local/peer", "role": "member"}),
            ),
        ] {
            core.obj_call(&caller, method, params.as_object().unwrap().clone())
                .await
                .expect("seed event");
        }
        let events = std::mem::take(&mut locked(&core.obj.outbox).events);
        assert_eq!(events.len(), 2);
        let expected: Vec<_> = events.iter().map(|e| e.seq).collect();
        let mut human = watch(&mut core, None);
        let mut peer = watch(&mut core, Some("ep_peer"));
        let tx = core.obj_directory();
        tx.run(async {
            for event in events {
                publish_internal(
                    &core.obj.engine,
                    ObjOutbox {
                        events: vec![event],
                        ..ObjOutbox::default()
                    },
                )
                .await
                .map_err(rpc)?;
            }
            assert!(locked(&core.obj.outbox).events.is_empty());
            Ok(())
        })
        .await
        .expect("commit");
        assert!(locked(&core.obj.outbox).events.is_empty());
        let blocker = core.store.begin().await.expect("block dispatch");
        tokio::task::yield_now().await;
        {
            let flush = core.obj_flush();
            tokio::pin!(flush);
            assert!(futures_util::poll!(&mut flush).is_pending());
        }
        drop(blocker);
        assert_eq!(locked(&core.obj.outbox).events.len(), 2);
        let removed = core
            .store
            .all(
                "DELETE FROM obj_members WHERE principal = 'ep_peer' RETURNING space",
                &[],
            )
            .await
            .expect("lost access");
        assert_eq!(removed.len(), 1);
        core.obj_flush().await;
        core.obj_flush().await;
        for seq in expected {
            assert_eq!(human.try_recv().expect("frame")["params"]["seq"], seq);
        }
        assert!(human.try_recv().is_err());
        assert!(peer.try_recv().is_err());
        assert_eq!(locked(&core.obj.outbox).marks(), [0; 3]);
    }
}
