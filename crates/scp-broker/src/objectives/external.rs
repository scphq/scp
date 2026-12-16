//! An external objectives provider in place of the broker's own storage (SPEC Appendix I): its binding from the environment, the
//! principals it is sent, the host calls kept and retried until they reach it, the host's copy of idempotent results, grant mapping,
//! and the frames it reports.
use std::collections::{BTreeMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use scp_core::protocol::{ErrorCode, LIMITS};
use scp_objectives::engine::{ObjChatLaunch, ObjDelivery, ObjRef, ObjRequest};
use scp_objectives::provider::{
    ObjProviderChat, ObjProviderChatMessage, ObjProviderEvent, ObjProviderMessage,
};
use scp_objectives::types::{ObjCaller, ObjCallerKind};
use scp_objectives::{
    CursorStore, HttpObjectivesProvider, HttpProviderOptions, ObjProviderCaller, ObjProviderFrame,
    ObjectivesProvider, ProviderSecret, Subscription,
};
use serde_json::{Map, Value, json};
use tokio::sync::{Mutex, mpsc};

use super::provider_grants::ProviderGrant;
use super::{ChatOut, Shared, Watch, locked, rpc};
use crate::authority::Actor;
use crate::core::{Core, SharedCore, integer, now_ms, text};
use crate::proto::RpcError;
use crate::state::ConnectionId;
use crate::store::SqlValue;

/// what becomes of a side chat launcher's failure or exit: `(reason, clean)`
pub(crate) type Report = Arc<dyn Fn(String, bool) + Send + Sync>;

/// the caller the broker is when it calls its provider itself (Appendix I, host calls)
pub(crate) fn system() -> ObjProviderCaller {
    ObjProviderCaller {
        principal: "system".into(),
        kind: ObjCallerKind::Human,
        name: "relay".into(),
        steward: true,
        read_only: false,
    }
}

/// this broker process, so a host copy of a send left pending by an earlier process is not taken for one still running
pub(crate) fn boot() -> &'static str {
    static BOOT: OnceLock<String> = OnceLock::new();
    BOOT.get_or_init(|| crate::claims::token("boot"))
}

fn registration_fault() -> Option<&'static str> {
    static FAULT: OnceLock<Option<String>> = OnceLock::new();
    FAULT
        .get_or_init(|| super::test_hook("SCP_TEST_ASK_REGISTER_FAULT"))
        .as_deref()
}

const RETRY_MS: u64 = 30_000;
const PRINCIPALS_EVERY: Duration = Duration::from_secs(60);
const ASK_REGISTRATION_WAIT: Duration = Duration::from_millis(250);

#[cfg(test)]
tokio::task_local! {
    pub(super) static PROVIDER_NOW: i64;
}

pub(super) fn provider_now() -> i64 {
    #[cfg(test)]
    if let Ok(now) = PROVIDER_NOW.try_with(|now| *now) {
        return now;
    }
    now_ms()
}

/// An external objectives provider from the environment: `SCP_OBJECTIVES_URL`, with its secret read from the file
/// `SCP_OBJECTIVES_SECRET_FILE` or the variable `SCP_OBJECTIVES_SECRET_ENV` names; the secret is never printed.
pub fn provider_from_env(
    env: &BTreeMap<String, String>,
) -> Result<Option<Arc<dyn ObjectivesProvider>>, String> {
    let Some(url) = env.get("SCP_OBJECTIVES_URL").filter(|u| !u.is_empty()) else {
        return Ok(None);
    };
    let file = env
        .get("SCP_OBJECTIVES_SECRET_FILE")
        .filter(|v| !v.is_empty());
    let variable = env
        .get("SCP_OBJECTIVES_SECRET_ENV")
        .filter(|v| !v.is_empty());
    let secret = match (file, variable) {
        (Some(file), _) => ProviderSecret::File(PathBuf::from(file)),
        (None, Some(variable)) => ProviderSecret::Env(variable.clone()),
        (None, None) => {
            return Err(
                "SCP_OBJECTIVES_URL needs SCP_OBJECTIVES_SECRET_FILE or SCP_OBJECTIVES_SECRET_ENV for the provider's secret".into(),
            );
        }
    };
    let provider = HttpObjectivesProvider::new(HttpProviderOptions {
        url: url.clone(),
        secret,
        timeout: None,
    })
    .map_err(|e| e.message)?;
    Ok(Some(Arc::new(provider)))
}

/// The provider and the host's state around it.
pub(crate) struct External {
    pub provider: Arc<dyn ObjectivesProvider>,
    pub(super) target: String,
    /// the principal stamp the provider holds the records of
    stamp: std::sync::Mutex<String>,
    /// principal syncs run one after another, so an older snapshot never lands after a newer one
    sync: Mutex<()>,
    /// Ask registrations currently being attempted by the sender.
    registering: std::sync::Mutex<HashSet<i64>>,
    running: AtomicBool,
    /// a pass was asked for while one ran: the running pass reads the due calls again before it ends
    pub(super) again: AtomicBool,
    pub retry_ms: u64,
    /// Calls in flight can outlive their durable records.
    pub(super) attempts: Attempts,
    cursor: Shared<Option<String>>,
    subscription: std::sync::Mutex<Option<Subscription>>,
    pub closing: AtomicBool,
    /// the subscription whose frames are handled; a frame that failed ends it, and the next reads again from the kept cursor
    generation: std::sync::atomic::AtomicU64,
}

struct HostJob {
    method: &'static str,
    payload: Value,
}

impl HostJob {
    fn binds(&self, tool: &str, hook: &str) -> bool {
        let either = |id: &Value| id == tool || id == hook;
        let job = &self.payload;
        match self.method {
            "obj_grant_map" => either(&job["endpoint"]) || either(&job["granter"]),
            "grant_recheck" => either(&job["endpoint"]),
            "provider_grant_map" => {
                either(&job["endpoint"])
                    || (job["mapping"].is_null() && either(&job["spend"]["granter"]))
            }
            "obj_idem_store" | "provider_idem_store" => either(&job["caller"]),
            "obj_ask" => either(&job["to"]),
            "obj_ask_sent" => job["to"] == tool,
            "obj_answered" => job["from"] == tool,
            _ => false,
        }
    }
}

#[derive(Clone, Default)]
pub(super) struct Attempts(Shared<Vec<Arc<HostJob>>>);

impl Attempts {
    pub(super) fn begin(&self, method: &'static str, payload: Value) -> Attempt {
        let job = Arc::new(HostJob { method, payload });
        locked(&self.0).push(job.clone());
        Attempt {
            active: self.0.clone(),
            job,
        }
    }

    pub(super) fn binds(&self, tool: &str, hook: &str) -> bool {
        locked(&self.0).iter().any(|job| job.binds(tool, hook))
    }
}

pub(super) struct Attempt {
    active: Shared<Vec<Arc<HostJob>>>,
    job: Arc<HostJob>,
}

impl Drop for Attempt {
    fn drop(&mut self) {
        locked(&self.active).retain(|job| !Arc::ptr_eq(job, &self.job));
    }
}

#[derive(Clone, Copy)]
enum GrantCheck<'a> {
    Map(&'a Value, Option<(i64, &'a ProviderGrant)>),
    Recheck(i64),
}

pub(crate) struct Registration {
    external: Arc<External>,
    id: i64,
    released: bool,
}

impl Registration {
    pub(crate) async fn dispatch(self, shared: SharedCore, payload: Value) {
        // A committed delivery keeps its message ID even if settlement fails.
        let _ = self.dispatch_result(shared, payload).await;
    }

    async fn dispatch_result(self, shared: SharedCore, payload: Value) -> Result<(), RpcError> {
        let attempt = tokio::spawn(async move {
            self.try_registration(&shared, payload)
                .await
                .inspect_err(|error| {
                    tracing::warn!(%error, "objectives: could not settle the ask registration");
                })
        });
        // Dropping the handle leaves the task holding the reservation until settlement.
        match tokio::time::timeout(ASK_REGISTRATION_WAIT, attempt).await {
            Ok(result) => result.map_err(|_| RpcError::internal())?,
            Err(_) => Ok(()),
        }
    }

    async fn try_registration(self, shared: &SharedCore, payload: Value) -> Result<(), RpcError> {
        let Value::Object(params) = payload else {
            return Err(RpcError::internal());
        };
        let external = self.external.clone();
        let stopping = shared.lock().await.state.stopping.clone();
        let stopped = stopping.notified();
        if external.closing() {
            return Ok(());
        }
        let retry = tokio::select! {
            biased;
            () = stopped => return Ok(()),
            retry = async {
                // A hold can outlive the principal sync that preceded the ask.
                (self.released && external.principals_fresh(shared).await.is_err())
                    || external
                        .provider
                        .call(&system(), "obj_ask_sent", params)
                        .await
                        .is_err_and(|e| e.code == ErrorCode::Unavailable)
            } => retry,
        };
        let core = shared.lock().await;
        if core.state.closing || external.closing() {
            return Ok(());
        }
        core.obj_job_done(self.id, retry, 0, external.retry_ms)
            .await?;
        drop(self);
        drop(core);
        external.wake_jobs(Some(shared.clone()));
        Ok(())
    }
}

impl Drop for Registration {
    fn drop(&mut self) {
        locked(&self.external.registering).remove(&self.id);
    }
}

struct Cursor(Shared<Option<String>>, mpsc::UnboundedSender<Event>, u64);

/// what a subscription reports, with the subscription it came from
pub(crate) enum Event {
    Frame(u64, Box<ObjProviderFrame>),
    Cursor(u64, String),
}

/// Retry publication without replaying the frame's changes or earlier frames in the same poll.
pub(crate) enum Notice {
    Chat(ObjProviderChatMessage),
    Event(Box<ObjProviderEvent>),
}

impl Notice {
    async fn queue(self, core: &mut Core) {
        locked(&core.obj.outbox).chats.push(ChatOut::Provider(self));
        core.obj_flush().await;
    }

    pub(super) fn publish(&self, core: &Core, watchers: &[(ConnectionId, Watch, ObjCaller)]) {
        match self {
            Self::Chat(m) => {
                for (conn, _, caller) in watchers {
                    if m.readers.contains(&caller.principal) {
                        core.obj_write(
                            *conn,
                            "obj_chat",
                            json!({"chat": m.chat, "message": m.message}),
                        );
                    }
                }
            }
            Self::Event(frame) => {
                let stewards = !super::engine::event_hides(frame.event.as_ref());
                for (conn, watch, caller) in watchers {
                    if watch.has(&frame.space)
                        && (frame.readers.contains(&caller.principal) || caller.steward && stewards)
                    {
                        let mut params = json!({
                            "space": frame.space, "seq": frame.seq, "event": frame.event
                        });
                        if let Some(item) = &frame.item {
                            params["item"] = json!(item);
                        }
                        core.obj_write(*conn, "obj", params);
                    }
                }
            }
        }
    }
}

impl CursorStore for Cursor {
    fn get(&self) -> Option<String> {
        locked(&self.0).clone()
    }

    fn set(&self, cursor: &str) {
        *locked(&self.0) = Some(cursor.to_owned());
        let _ = self.1.send(Event::Cursor(self.2, cursor.to_owned()));
    }
}

fn s(value: impl Into<String>) -> SqlValue {
    SqlValue::Text(value.into())
}

fn obj_ref(value: &Value) -> Option<ObjRef> {
    serde_json::from_value(value.clone()).ok()
}

impl External {
    pub fn new(provider: Arc<dyn ObjectivesProvider>, retry_ms: Option<u64>) -> Self {
        Self {
            target: crate::claims::hash(&provider.destination()),
            provider,
            stamp: std::sync::Mutex::default(),
            sync: Mutex::new(()),
            registering: std::sync::Mutex::default(),
            running: AtomicBool::new(false),
            again: AtomicBool::new(false),
            retry_ms: retry_ms.unwrap_or(RETRY_MS),
            attempts: Attempts::default(),
            cursor: Arc::default(),
            subscription: std::sync::Mutex::default(),
            closing: AtomicBool::new(false),
            generation: std::sync::atomic::AtomicU64::new(0),
        }
    }

    pub(super) fn closing(&self) -> bool {
        self.closing.load(Ordering::SeqCst)
    }

    pub(super) fn home(&self) -> Option<String> {
        self.provider
            .provider_ops()
            .filter(|ops| ops.version == 1)
            .map(|ops| ops.home)
    }

    pub(super) async fn ready(&self, shared: &SharedCore) -> bool {
        let served = shared.lock().await.obj.served.clone();
        if !served.load(Ordering::SeqCst) && self.start().await {
            served.store(true, Ordering::SeqCst);
        }
        served.load(Ordering::SeqCst)
    }

    pub(super) fn binding_change(&self, target: &str, home: &str) -> Option<&'static str> {
        if target != self.target {
            return Some("binding_changed");
        }
        match self.home().as_deref() {
            None => Some("downgraded"),
            Some(current) if current != home => Some("binding_changed"),
            Some(_) => None,
        }
    }

    pub(super) fn require_binding(&self, target: &str, home: &str) -> Result<(), RpcError> {
        if self.binding_change(target, home).is_some() {
            return Err(RpcError::new(
                ErrorCode::Unavailable,
                "the original provider binding is not available",
            ));
        }
        Ok(())
    }

    /// starts the provider: whether it answered its capabilities
    pub async fn start(&self) -> bool {
        match self.provider.start().await {
            Ok(()) => true,
            Err(error) => {
                eprintln!(
                    "relay broker: the objectives provider is not ready: {}",
                    error.message
                );
                false
            }
        }
    }

    /// the principal syncs, host call retries and frames, while the broker runs
    pub async fn run(self: Arc<Self>, shared: SharedCore) {
        {
            let core = shared.lock().await;
            *locked(&self.cursor) = core.obj_state("provider_cursor", None).await.ok().flatten();
        }
        let (events, mut inbound) = mpsc::unbounded_channel();
        self.subscribe(&events);
        let this = self.clone();
        let core = shared.clone();
        tokio::spawn(async move {
            while let Some(event) = inbound.recv().await {
                if this.closing() {
                    return;
                }
                let handled = {
                    let mut guard = core.lock().await;
                    this.process(&mut guard, event).await
                };
                if !handled {
                    tokio::time::sleep(Duration::from_secs(1)).await;
                    let kept = core
                        .lock()
                        .await
                        .obj_state("provider_cursor", None)
                        .await
                        .ok()
                        .flatten();
                    *locked(&this.cursor) = kept;
                    this.subscribe(&events);
                }
            }
        });
        let _ = self.sync_principals(&shared, true).await;
        let mut principals = tokio::time::interval(PRINCIPALS_EVERY);
        let mut retry = tokio::time::interval(Duration::from_millis(self.retry_ms.max(10)));
        loop {
            tokio::select! {
                _ = principals.tick() => {
                    if self.sync_principals(&shared, true).await {
                        self.jobs(&shared).await;
                    }
                }
                _ = retry.tick() => {
                    self.jobs(&shared).await;
                }
            }
            if self.closing() || shared.lock().await.state.closing {
                self.closing.store(true, Ordering::SeqCst);
                if let Some(subscription) = locked(&self.subscription).take() {
                    subscription.stop();
                }
                return;
            }
        }
    }

    /// a new subscription from the kept cursor; the frames of an earlier one are no longer handled
    fn subscribe(&self, events: &mpsc::UnboundedSender<Event>) {
        if let Some(old) = locked(&self.subscription).take() {
            old.stop();
        }
        let generation = self.generation.fetch_add(1, Ordering::SeqCst) + 1;
        let frames = events.clone();
        *locked(&self.subscription) = self.provider.subscribe(
            Arc::new(move |frame| {
                let _ = frames.send(Event::Frame(generation, Box::new(frame)));
            }),
            Some(Arc::new(Cursor(
                self.cursor.clone(),
                events.clone(),
                generation,
            ))),
        );
    }

    /// handles one event of the current subscription; false when a frame failed, so the cursor stays before it and the
    /// subscription is to read again from there
    pub(crate) async fn process(self: &Arc<Self>, core: &mut Core, event: Event) -> bool {
        let current = self.generation.load(Ordering::SeqCst);
        match event {
            Event::Cursor(generation, cursor) if generation == current => {
                if let Err(error) = core.obj_state("provider_cursor", Some(&cursor)).await {
                    tracing::warn!(%error, "objectives: the provider cursor was not kept");
                    self.generation.fetch_add(1, Ordering::SeqCst);
                    return false;
                }
                true
            }
            Event::Frame(generation, frame) if generation == current => {
                match self.frame(core, *frame).await {
                    Ok(()) => true,
                    Err(error) => {
                        tracing::warn!(%error, "objectives: a provider frame failed, read again from the kept cursor");
                        self.generation.fetch_add(1, Ordering::SeqCst);
                        false
                    }
                }
            }
            _ => true,
        }
    }

    /// sends the principals when they changed since the last sync, or always with `force`
    pub async fn sync_principals(&self, shared: &SharedCore, force: bool) -> bool {
        let _one = self.sync.lock().await;
        if self.closing() {
            return true;
        }
        let (stamp, records) = {
            let core = shared.lock().await;
            let Ok(stamp) = core.obj_principal_stamp().await else {
                return false;
            };
            if !force && *locked(&self.stamp) == stamp {
                return true;
            }
            match core.obj_principal_records(5000).await {
                Ok(records) => (stamp, records),
                Err(_) => return false,
            }
        };
        if self.provider.sync_principals(records).await.is_ok() {
            *locked(&self.stamp) = stamp;
            return true;
        }
        false
    }

    /// brings the provider's principal records up to date when this broker's changed; a provider that missed a change is unavailable
    pub async fn principals_fresh(&self, shared: &SharedCore) -> Result<(), RpcError> {
        let stamp = shared.lock().await.obj_principal_stamp().await?;
        if stamp == *locked(&self.stamp) {
            return Ok(());
        }
        if !self.sync_principals(shared, false).await {
            return Err(RpcError::new(
                ErrorCode::Unavailable,
                "the objectives provider did not take this machine's principals",
            ));
        }
        Ok(())
    }

    /// Register before spawning, while the originating change still holds the core.
    pub fn job(
        self: &Arc<Self>,
        shared: &SharedCore,
        method: &'static str,
        payload: Value,
    ) -> impl Future<Output = ()> + use<> {
        let attempt = self.attempts.begin(method, payload);
        let (external, shared) = (self.clone(), shared.clone());
        async move {
            if external.try_job(&attempt.job).await {
                let core = shared.lock().await;
                external.retry_job(&core, &attempt.job).await;
            }
        }
    }

    /// True when the first call needs a durable retry.
    async fn try_job(&self, job: &HostJob) -> bool {
        let Value::Object(params) = job.payload.clone() else {
            return false;
        };
        self.provider
            .call(&system(), job.method, params)
            .await
            .is_err_and(|error| !self.closing() && error.code == ErrorCode::Unavailable)
    }

    async fn retry_job(&self, core: &Core, job: &HostJob) {
        if !core
            .obj_idem_current(job.method, &job.payload)
            .await
            .unwrap_or(false)
        {
            return;
        }
        if let Err(error) = core
            .obj_job_add(job.method, &job.payload, self.retry_ms)
            .await
        {
            tracing::warn!(%error, "objectives: a host call was not kept for a retry");
        }
    }

    pub(super) fn reserve_ask(self: &Arc<Self>, id: i64, released: bool) -> Registration {
        locked(&self.registering).insert(id);
        Registration {
            external: self.clone(),
            id,
            released,
        }
    }

    /// A forward or duplicate has no new local message transaction.
    pub(super) async fn register_ask(
        self: &Arc<Self>,
        shared: &SharedCore,
        core: tokio::sync::OwnedMutexGuard<Core>,
        payload: Value,
        ask: Option<Attempt>,
    ) -> Result<(), RpcError> {
        let id = core.obj_job_add("obj_ask_sent", &payload, 0).await?;
        drop(ask);
        let registration = self.reserve_ask(id, false);
        drop(core);
        registration.dispatch_result(shared.clone(), payload).await
    }

    /// Hold reports wait for the caller to release the core and commit.
    pub async fn job_held(
        self: &Arc<Self>,
        core: &Core,
        method: &'static str,
        payload: Value,
    ) -> Result<(), RpcError> {
        let attempt = self.attempts.begin(method, payload);
        core.obj_job_add(method, &attempt.job.payload, 0).await?;
        self.wake_jobs(core.obj.core());
        Ok(())
    }

    pub(crate) fn wake_jobs(self: &Arc<Self>, shared: Option<SharedCore>) {
        if let Some(shared) = shared {
            let external = self.clone();
            tokio::spawn(async move {
                external.jobs(&shared).await;
            });
        }
    }

    /// retries the host calls that are due, one pass at a time
    pub async fn jobs(&self, shared: &SharedCore) {
        self.again.store(true, Ordering::SeqCst);
        while self.again.load(Ordering::SeqCst) && !self.running.swap(true, Ordering::SeqCst) {
            while self.again.swap(false, Ordering::SeqCst) {
                self.jobs_due(shared).await;
            }
            self.running.store(false, Ordering::SeqCst);
        }
    }

    async fn jobs_due(&self, shared: &SharedCore) {
        if self.closing() {
            return;
        }
        let ready = self.ready(shared).await;
        let due = {
            let core = shared.lock().await;
            let reserved = locked(&self.registering).len();
            let Ok(mut due) = core.obj_jobs_due(50 + reserved as i64).await else {
                return;
            };
            // A first attempt can enter backoff while this pass syncs principals.
            let registering = locked(&self.registering);
            due.retain(|(id, ..)| !registering.contains(id));
            due.truncate(50);
            due
        };
        for (id, kind, payload, attempts) in due {
            if self.closing() {
                return;
            }
            if kind == "provider_grant_map" {
                self.grant_job(shared, id, payload, attempts, ready).await;
                continue;
            }
            if kind == "provider_idem_store" {
                self.finish_job(shared, id, payload, attempts, ready).await;
                continue;
            }
            let outcome: Result<(), RpcError> = async {
                self.principals_fresh(shared).await?;
                {
                    let core = shared.lock().await;
                    if !core.obj_job_live(id).await? {
                        return Ok(());
                    }
                    if kind == "obj_answered"
                        && let Some(message) = payload["message"].as_str()
                        && core.obj_ask_registering(message).await?
                    {
                        return Ok(());
                    }
                    if kind == "obj_idem_store" && !core.obj_idem_current(&kind, &payload).await? {
                        core.obj_job_done(id, false, attempts, self.retry_ms)
                            .await?;
                        return Ok(());
                    }
                }
                if kind == "grant_recheck" {
                    if let (Some(endpoint), Some(item)) =
                        (payload["endpoint"].as_str(), payload["item"].as_str())
                    {
                        self.check_grant(shared, endpoint, item, GrantCheck::Recheck(id))
                            .await?;
                    }
                } else {
                    let params = payload.as_object().cloned().unwrap_or_default();
                    let answer = self
                        .provider
                        .call(&system(), &kind, params)
                        .await
                        .map_err(rpc)?;
                    if kind == "obj_grant_map"
                        && let Some(endpoint) = payload["endpoint"].as_str()
                    {
                        self.granted(shared, endpoint, &answer).await?;
                    }
                }
                if !self.closing() {
                    shared
                        .lock()
                        .await
                        .obj_job_done(id, false, attempts, self.retry_ms)
                        .await?;
                }
                Ok(())
            }
            .await;
            if let Err(error) = outcome
                && !self.closing()
            {
                let retry = super::code_of(&error) == ErrorCode::Unavailable;
                let _ = shared
                    .lock()
                    .await
                    .obj_job_done(id, retry, attempts, self.retry_ms)
                    .await;
            }
        }
    }

    /// a spent grant's objective, mapped at the provider once the new endpoint is among its principals
    pub fn map_grant(self: Arc<Self>, shared: Option<SharedCore>, job: Value) {
        let Some(shared) = shared else {
            return;
        };
        let attempt = self.attempts.begin("obj_grant_map", job);
        tokio::spawn(async move {
            let job = &attempt.job.payload;
            let outcome: Result<(), RpcError> = async {
                self.principals_fresh(&shared).await?;
                let params = job.as_object().cloned().unwrap_or_default();
                let mapped = self
                    .provider
                    .call(&system(), "obj_grant_map", params)
                    .await
                    .map_err(rpc)?;
                let endpoint = job["endpoint"].as_str().unwrap_or_default();
                self.granted(&shared, endpoint, &mapped).await
            }
            .await;
            if let Err(error) = outcome
                && !self.closing()
                && super::code_of(&error) == ErrorCode::Unavailable
            {
                let core = shared.lock().await;
                self.retry_job(&core, &attempt.job).await;
            }
        });
    }

    /// a provider's grant mapping becomes the endpoint's objective, once a read of the item shows it still open and the endpoint's,
    /// with no frame about it in between
    pub(super) async fn granted(
        &self,
        shared: &SharedCore,
        endpoint: &str,
        mapped: &Value,
    ) -> Result<(), RpcError> {
        self.confirm_grant(shared, endpoint, mapped, None).await
    }

    pub(super) async fn confirm_grant(
        &self,
        shared: &SharedCore,
        endpoint: &str,
        mapped: &Value,
        grant: Option<(i64, &ProviderGrant)>,
    ) -> Result<(), RpcError> {
        let Some(item) = mapped["item"].as_str() else {
            return Ok(());
        };
        self.check_grant(shared, endpoint, item, GrantCheck::Map(mapped, grant))
            .await
    }

    /// A grant can install a mapping. A frame can only remove the mapping it questioned.
    async fn check_grant(
        &self,
        shared: &SharedCore,
        endpoint: &str,
        item: &str,
        check: GrantCheck<'_>,
    ) -> Result<(), RpcError> {
        let (mapped, grant) = match check {
            GrantCheck::Map(value, grant) => (Some(value), grant),
            GrantCheck::Recheck(_) => (None, None),
        };
        for _ in 0..5 {
            let (caller, before) = {
                let core = shared.lock().await;
                if let Some((id, job)) = grant {
                    if !core.obj_provider_grant_live(job).await? {
                        return core.obj_provider_grant_done(id, job, false).await;
                    }
                } else if core.endpoint(endpoint).await?.is_some_and(|row| {
                    text(&row, "obj_spend").is_some()
                        || (mapped.is_some() && text(&row, "obj_provider").is_some())
                }) {
                    return Ok(());
                }
                let caller = core
                    .obj_provider_caller(Some(&Actor::Endpoint {
                        id: endpoint.to_owned(),
                        auth: "session",
                    }))
                    .await?;
                // A late close may predate this grant. Either an open or a new close must invalidate the read.
                if mapped.is_some() {
                    let key = format!("closed:{item}");
                    if core.obj_state(&key, None).await?.as_deref() == Some("1") {
                        core.obj_state(&key, Some("checking")).await?;
                    }
                }
                (caller, grant_marks(&core, item).await?)
            };
            let mut params = Map::new();
            params.insert("item".into(), json!(item));
            let now = match self.provider.call(&caller, "obj_get", params).await {
                Ok(now) => now,
                Err(error) if error.code == ErrorCode::RateLimited => {
                    return Err(RpcError::new(ErrorCode::Unavailable, error.message));
                }
                Err(error) if error.code == ErrorCode::Unavailable => return Err(rpc(error)),
                Err(error)
                    if mapped.is_none() || grant.is_some() || error.code == ErrorCode::NotFound =>
                {
                    json!({"agent": null})
                }
                Err(error) => return Err(rpc(error)),
            };
            if self.closing() {
                return Ok(());
            }
            let core = shared.lock().await;
            if let GrantCheck::Recheck(id) = check
                && !core.obj_job_live(id).await?
            {
                return Ok(());
            }
            if grant_marks(&core, item).await? != before {
                continue;
            }
            if !now.is_object() {
                return Err(RpcError::new(
                    ErrorCode::Unavailable,
                    "obj_get did not return an object",
                ));
            }
            let category = now["state_category"].as_str();
            let current = now["agent"].as_str() == Some(endpoint)
                && category != Some("completed")
                && category != Some("canceled")
                && now["archived_at"].is_null();
            if let Some((id, job)) = grant {
                return core.obj_provider_grant_done(id, job, current).await;
            }
            match (mapped, current) {
                (Some(mapped), true) => core.obj_set_objective(endpoint, item, mapped).await?,
                (None, false) => {
                    core.store
                        .all(
                            "UPDATE endpoints SET objective = NULL WHERE id = ? AND obj_spend IS NULL
                             AND json_extract(CASE WHEN json_valid(objective) THEN objective END, '$.item') = ?",
                            &[s(endpoint), s(item)],
                        )
                        .await?;
                }
                _ => {}
            }
            return Ok(());
        }
        Err(RpcError::new(
            ErrorCode::Unavailable,
            format!(
                "{} kept changing while its mapping was checked",
                mapped.and_then(|m| m["short_id"].as_str()).unwrap_or(item)
            ),
        ))
    }

    /// the provider's events go to the watchers it names, and its messages through the broker's own checks
    async fn frame(
        self: &Arc<Self>,
        core: &mut Core,
        frame: ObjProviderFrame,
    ) -> Result<(), RpcError> {
        match frame {
            ObjProviderFrame::Message(m) => {
                if core.obj_provider_message(&m).await? {
                    core.obj_flush().await;
                }
            }
            ObjProviderFrame::Purge { thread } => core.obj_purge_thread(&thread).await?,
            ObjProviderFrame::ChatMessage(m) => Notice::Chat(m).queue(core).await,
            ObjProviderFrame::ChatStart(c) => self.chat_start(core, c).await?,
            ObjProviderFrame::ChatEnd(c) => core.obj_chat_stop(&c.chat, None).await,
            ObjProviderFrame::Event(e) => self.event(core, e).await?,
        }
        Ok(())
    }

    async fn chat_start(
        self: &Arc<Self>,
        core: &mut Core,
        c: ObjProviderChat,
    ) -> Result<(), RpcError> {
        let source = match c.source.as_deref() {
            Some(source) => core.obj_local_source(source).await?,
            None => None,
        };
        let shared = core.obj.core();
        let this = self.clone();
        let chat = c.chat.clone();
        let report: Report = Arc::new(move |reason: String, clean: bool| {
            let (this, shared, chat) = (this.clone(), shared.clone(), chat.clone());
            tokio::spawn(async move {
                if let Some(shared) = shared {
                    this.job(
                        &shared,
                        "obj_chat_failed",
                        json!({"chat": chat, "reason": reason, "clean": clean}),
                    )
                    .await;
                }
            });
        });
        let (Some((id, state)), Some(token)) = (source, c.token.clone()) else {
            let shared = core.obj.core();
            let this = self.clone();
            tokio::spawn(async move {
                if let Some(shared) = shared {
                    this.job(
                        &shared,
                        "obj_chat_failed",
                        json!({"chat": c.chat, "reason": "the agent is not on this machine"}),
                    )
                    .await;
                }
            });
            return Ok(());
        };
        core.obj_chat_start(
            ObjChatLaunch {
                chat: c.chat,
                source: id,
                endpoint: c.endpoint.unwrap_or_default(),
                mode: c.mode.unwrap_or_else(|| "seeded".into()),
                seed: c.seed.unwrap_or_default(),
                item: c.item.unwrap_or_default(),
                at_seq: c.at_seq.map_or(0, |n| n as i64),
                token,
                harness: state.harness,
                session: state.session,
                transcript: state.transcript,
                cwd: state.cwd,
            },
            super::ChatOrigin::Provider(c.source.as_deref().unwrap_or_default()),
            Some(report),
        )
        .await;
        Ok(())
    }

    pub(super) async fn event(
        self: &Arc<Self>,
        core: &mut Core,
        frame: ObjProviderEvent,
    ) -> Result<(), RpcError> {
        let event = frame.event.as_ref();
        let item = event.and_then(|e| e.item.clone());
        let agent = event
            .and_then(|e| e.changes.as_ref())
            .and_then(|c| c.get("agent"));
        let from = agent.and_then(|a| a.from.as_str());
        let mut moved = agent.is_some();
        let category = frame
            .item
            .as_ref()
            .and_then(|i| i.get("state_category"))
            .and_then(Value::as_str);
        let archived = frame
            .item
            .as_ref()
            .and_then(|i| i.get("archived_at"))
            .is_some_and(|a| !a.is_null());
        let closed = matches!(category, Some("completed" | "canceled")) || archived;
        if let Some(item) = &item {
            if closed || category.is_some_and(|c| !c.is_empty()) {
                let key = format!("closed:{item}");
                let state = if closed { "1" } else { "" };
                if core.obj_state(&key, None).await?.unwrap_or_default() != state {
                    core.obj_state(&key, Some(state)).await?;
                    moved = true;
                }
            }
            if moved {
                advance_grant_revision(core, item).await?;
            }
            if (closed || from.is_some())
                && core
                    .obj_recheck_grants(item, if closed { None } else { from })
                    .await?
                && let Some(shared) = core.obj.core()
            {
                let this = self.clone();
                tokio::spawn(async move { this.jobs(&shared).await });
            }
        }
        Notice::Event(Box::new(frame)).queue(core).await;
        Ok(())
    }
}

impl Core {
    pub(crate) async fn obj_host_bound(&self, tool: &str, hook: &str) -> Result<bool, RpcError> {
        if self.obj.ask_attempts.binds(tool, hook)
            || self.obj.external.as_ref().is_some_and(|external| {
                locked(&self.obj.sending)
                    .iter()
                    .any(|(caller, _)| caller == tool || caller == hook)
                    || external.attempts.binds(tool, hook)
            })
        {
            return Ok(true);
        }
        let now = now_ms();
        if !self
            .store
            .all(
                "SELECT 1 FROM obj_asks WHERE target = ? AND expires_at >= ? LIMIT 1",
                &[s(tool), SqlValue::Int(now)],
            )
            .await?
            .is_empty()
        {
            return Ok(true);
        }
        if self
            .store
            .all(
                "SELECT * FROM grants WHERE issuer IN (?, ?) AND used_by IS NULL
                 AND revoked_at IS NULL AND expires_at > ?",
                &[s(tool), s(hook), SqlValue::Int(now)],
            )
            .await?
            .iter()
            .any(|row| text(row, "obj_provider").is_some() || text(row, "obj_bridge").is_some())
        {
            return Ok(true);
        }
        let tables = self
            .store
            .all(
                "SELECT name FROM sqlite_master WHERE type = 'table'
                 AND name IN ('obj_host_idem', 'obj_host_sends', 'obj_host_jobs',
                              'obj_bridge_grants', 'obj_host_state', 'judge_holds')",
                &[],
            )
            .await?;
        let has = |name: &str| tables.iter().any(|row| text(row, "name") == Some(name));
        if has("obj_bridge_grants")
            && !self
                .store
                .all(
                    "SELECT 1 FROM obj_bridge_grants WHERE worker IN (?, ?)
                     OR json_extract(CASE WHEN json_valid(spend) THEN spend END, '$.granter')
                        IN (?, ?) LIMIT 1",
                    &[s(tool), s(hook), s(tool), s(hook)],
                )
                .await?
                .is_empty()
        {
            return Ok(true);
        }
        if has("obj_host_state")
            && !self
                .store
                .all(
                    "SELECT 1 FROM obj_host_state s,
                     json_each(CASE WHEN json_valid(s.value) THEN s.value END, '$.handles') h
                     WHERE s.key GLOB 'renames:grant_maps:*' AND h.key = ? LIMIT 1",
                    &[s(tool)],
                )
                .await?
                .is_empty()
        {
            return Ok(true);
        }
        if has("obj_host_idem")
            && !self
                .store
                .all(
                    "SELECT 1 FROM obj_host_idem WHERE caller IN (?, ?, ?, ?) AND at >= ? LIMIT 1",
                    &[
                        s(tool),
                        s(hook),
                        s(format!("gen:{tool}")),
                        s(format!("gen:{hook}")),
                        SqlValue::Int(now - LIMITS.idempotency_s as i64 * 1000),
                    ],
                )
                .await?
                .is_empty()
        {
            return Ok(true);
        }
        if has("obj_host_sends")
            && !self
                .store
                .all(
                    "SELECT 1 FROM obj_host_sends WHERE caller IN (?, ?)
                     AND json_extract(CASE WHEN json_valid(value) THEN value END, '$.expires')
                         > ? LIMIT 1",
                    &[s(tool), s(hook), SqlValue::Int(provider_now())],
                )
                .await?
                .is_empty()
        {
            return Ok(true);
        }
        if has("judge_holds") {
            let (side, join) = if has("obj_host_state") {
                (
                    "CASE WHEN json_valid(s.value) THEN s.value END",
                    "LEFT JOIN obj_host_state s ON s.key = 'hold:' || h.id",
                )
            } else {
                ("NULL", "")
            };
            let local = if self.obj.external.is_none() {
                "AND EXISTS (SELECT 1 FROM obj_comments WHERE id = asks.comment AND kind = 'ask')"
            } else {
                ""
            };
            let sql = format!(
                "WITH holds(origin, side) AS (
                   SELECT CASE WHEN json_valid(h.origin) THEN h.origin END, {side}
                   FROM judge_holds h {join} WHERE h.state IN ('held', 'releasing')
                 ), asks(comment, target) AS (
                   SELECT json_extract(origin, '$.obj.comment'), json_extract(origin, '$.obj.to')
                   FROM holds WHERE json_type(origin, '$.obj.comment') = 'text'
                   UNION ALL
                   SELECT json_extract(side, '$.comment'), json_extract(side, '$.to')
                   FROM holds WHERE json_type(side, '$.comment') = 'text'
                 )
                 SELECT 1 FROM asks WHERE comment <> '' AND target IN (?, ?) {local} LIMIT 1"
            );
            if !self.store.all(&sql, &[s(tool), s(hook)]).await?.is_empty() {
                return Ok(true);
            }
        }
        if self.obj.external.is_none() || !has("obj_host_jobs") {
            return Ok(false);
        }
        Ok(!self
            .store
            .all(
                "WITH pair(tool, hook) AS (VALUES (?, ?))
                 SELECT 1 FROM pair, obj_host_jobs WHERE
                   (kind IN ('obj_idem_store', 'provider_idem_store')
                     AND json_extract(CASE WHEN json_valid(payload) THEN payload END, '$.caller')
                         IN (tool, hook))
                   OR (kind IN ('obj_grant_map', 'provider_grant_map', 'grant_recheck')
                     AND json_extract(CASE WHEN json_valid(payload) THEN payload END, '$.endpoint')
                         IN (tool, hook))
                   OR (kind = 'obj_grant_map'
                     AND json_extract(CASE WHEN json_valid(payload) THEN payload END, '$.granter')
                         IN (tool, hook))
                   OR (kind = 'provider_grant_map'
                     AND json_extract(CASE WHEN json_valid(payload) THEN payload END, '$.mapping')
                         IS NULL
                     AND json_extract(CASE WHEN json_valid(payload) THEN payload END,
                                      '$.spend.granter') IN (tool, hook))
                   OR (kind = 'obj_release' AND tool IN (
                     json_extract(CASE WHEN json_valid(payload) THEN payload END, '$.agent'),
                     json_extract(CASE WHEN json_valid(payload) THEN payload END, '$.to')))
                   OR (kind = 'obj_ask_sent'
                     AND json_extract(CASE WHEN json_valid(payload) THEN payload END, '$.to') = tool)
                   OR (kind = 'obj_answered'
                     AND json_extract(CASE WHEN json_valid(payload) THEN payload END, '$.from') = tool)
                 LIMIT 1",
                &[s(tool), s(hook)],
            )
            .await?
            .is_empty())
    }

    pub(super) async fn obj_host_table(&self) -> Result<(), RpcError> {
        for statement in [
            "CREATE TABLE IF NOT EXISTS obj_host_jobs (id INTEGER PRIMARY KEY AUTOINCREMENT, kind TEXT NOT NULL, payload TEXT NOT NULL, attempts INTEGER NOT NULL, next_at INTEGER NOT NULL)",
            "CREATE TABLE IF NOT EXISTS obj_host_state (key TEXT PRIMARY KEY, value TEXT NOT NULL)",
            "CREATE TABLE IF NOT EXISTS obj_host_seen (id TEXT PRIMARY KEY, at INTEGER NOT NULL)",
            "CREATE TABLE IF NOT EXISTS obj_host_idem (caller TEXT NOT NULL, key TEXT NOT NULL, value TEXT NOT NULL, at INTEGER NOT NULL, PRIMARY KEY (caller, key))",
            "CREATE TABLE IF NOT EXISTS obj_host_sends (
                caller TEXT NOT NULL, key TEXT NOT NULL, value TEXT NOT NULL,
                PRIMARY KEY (caller, key))",
        ] {
            self.store.all(statement, &[]).await?;
        }
        Ok(())
    }

    /// A later operation can reuse the same key, so finishes retire by job id.
    pub(crate) async fn obj_job_add(
        &self,
        kind: &str,
        payload: &Value,
        delay_ms: u64,
    ) -> Result<i64, RpcError> {
        self.obj_host_table().await?;
        if kind == "obj_ask_sent"
            && payload["message"].is_string()
            && let Some(fault) = registration_fault()
        {
            static FIRED: AtomicBool = AtomicBool::new(false);
            if !FIRED.swap(true, Ordering::SeqCst) {
                match fault {
                    "fail" => return Err(RpcError::internal()),
                    "crash" => std::process::exit(86),
                    _ => {}
                }
            }
        }
        self.store
            .all(
                "INSERT INTO obj_host_jobs (kind, payload, attempts, next_at)
                 VALUES (?, ?, 0, ?) RETURNING id",
                &[
                    s(kind),
                    s(payload.to_string()),
                    SqlValue::Int(provider_now() + delay_ms as i64),
                ],
            )
            .await?
            .first()
            .and_then(|row| integer(row, "id"))
            .ok_or_else(RpcError::internal)
    }

    /// drops the queued host calls of `kind` for one caller's `client_id` key, which a newer call for that key replaces
    pub(crate) async fn obj_job_drop(
        &self,
        kind: &str,
        caller: &str,
        key: &str,
    ) -> Result<(), RpcError> {
        self.obj_host_table().await?;
        self.store
            .all(
                "DELETE FROM obj_host_jobs WHERE kind = ?
                 AND json_extract(CASE WHEN json_valid(payload) THEN payload END, '$.caller') = ?
                 AND json_extract(CASE WHEN json_valid(payload) THEN payload END, '$.key') = ?",
                &[s(kind), s(caller), s(key)],
            )
            .await?;
        Ok(())
    }

    pub(super) async fn obj_drop_ask_errors(&self, comment: &str) -> Result<(), RpcError> {
        self.store
            .all(
                "DELETE FROM obj_host_jobs WHERE kind = 'obj_ask_sent'
                 AND json_extract(CASE WHEN json_valid(payload) THEN payload END, '$.comment') = ?
                 AND json_extract(CASE WHEN json_valid(payload) THEN payload END, '$.error') IS NOT NULL",
                &[s(comment)],
            )
            .await?;
        Ok(())
    }

    /// Answers must wait for the first registration attempt as well as retries.
    pub(crate) async fn obj_ask_registering(&self, message: &str) -> Result<bool, RpcError> {
        self.obj_host_table().await?;
        Ok(!self
            .store
            .all(
                "SELECT 1 AS y FROM obj_host_jobs WHERE kind = 'obj_ask_sent'
                 AND json_extract(CASE WHEN json_valid(payload) THEN payload END, '$.message') = ?",
                &[s(message)],
            )
            .await?
            .is_empty())
    }

    pub(crate) async fn obj_job_live(&self, id: i64) -> Result<bool, RpcError> {
        Ok(!self
            .store
            .all(
                "SELECT 1 AS y FROM obj_host_jobs WHERE id = ?",
                &[SqlValue::Int(id)],
            )
            .await?
            .is_empty())
    }

    /// the due host calls, oldest first, answers after the rest so the registrations they wait for always run first
    pub(crate) async fn obj_jobs_due(
        &self,
        limit: i64,
    ) -> Result<Vec<(i64, String, Value, i64)>, RpcError> {
        self.obj_host_table().await?;
        let now = SqlValue::Int(provider_now());
        let binding = self
            .obj
            .external
            .as_ref()
            .filter(|_| self.obj.served.load(Ordering::SeqCst));
        let home = binding.and_then(|external| external.home());
        // A known binding change makes the forget deadline take precedence over backoff.
        // Guard each JSON input since Turso can evaluate a subquery outside an enclosing CASE.
        const DUE: &str = "SELECT id, kind, payload, attempts FROM obj_host_jobs j
         WHERE (next_at <= ?
           OR (kind = 'provider_grant_map'
             AND json_extract(CASE WHEN json_valid(payload) THEN payload END, '$.mapping') IS NULL
             AND json_extract(CASE WHEN json_valid(payload) THEN payload END, '$.expires') <= ?)
           OR (kind = 'provider_idem_store'
             AND json_type(CASE WHEN json_valid(payload) THEN payload END, '$.result') = 'null'
             AND (?
               OR json_extract(CASE WHEN json_valid(payload) THEN payload END, '$.target') != ?
               OR json_extract(CASE WHEN json_valid(payload) THEN payload END, '$.home') != ?)
             AND EXISTS (
               SELECT 1 FROM obj_host_sends
               WHERE caller = json_extract(CASE WHEN json_valid(j.payload) THEN j.payload END,
                                           '$.caller')
                 AND key = json_extract(CASE WHEN json_valid(j.payload) THEN j.payload END, '$.key')
                 AND json_extract(CASE WHEN json_valid(value) THEN value END, '$.state') = 'forget'
                 AND json_extract(CASE WHEN json_valid(value) THEN value END, '$.job') = j.id
                 AND json_extract(CASE WHEN json_valid(value) THEN value END, '$.op_id')
                   = json_extract(CASE WHEN json_valid(j.payload) THEN j.payload END,
                                  '$.expected_op')
                 AND json_extract(CASE WHEN json_valid(value) THEN value END, '$.home')
                   = json_extract(CASE WHEN json_valid(j.payload) THEN j.payload END, '$.home')
                 AND json_extract(CASE WHEN json_valid(value) THEN value END, '$.target')
                   = json_extract(CASE WHEN json_valid(j.payload) THEN j.payload END, '$.target')
                 AND json_extract(CASE WHEN json_valid(value) THEN value END, '$.expires') <= ?
             )))
         AND (kind != 'provider_grant_map' OR NOT EXISTS (
           SELECT 1 FROM obj_host_jobs e WHERE e.kind = j.kind AND e.id < j.id
             AND json_extract(CASE WHEN json_valid(e.payload) THEN e.payload END, '$.endpoint')
               = json_extract(CASE WHEN json_valid(j.payload) THEN j.payload END, '$.endpoint')
             AND json_extract(CASE WHEN json_valid(e.payload) THEN e.payload END, '$.target')
               = json_extract(CASE WHEN json_valid(j.payload) THEN j.payload END, '$.target')))
         ORDER BY CASE WHEN kind = 'obj_answered' THEN 1 ELSE 0 END, id LIMIT ?";
        Ok(self
            .store
            .all(
                DUE,
                &[
                    now.clone(),
                    now.clone(),
                    SqlValue::Int(i64::from(binding.is_some() && home.is_none())),
                    binding.map_or(SqlValue::Null, |external| s(&external.target)),
                    home.map_or(SqlValue::Null, s),
                    now,
                    SqlValue::Int(limit),
                ],
            )
            .await?
            .iter()
            .map(|r| {
                (
                    integer(r, "id").unwrap_or(0),
                    text(r, "kind").unwrap_or_default().to_owned(),
                    serde_json::from_str(text(r, "payload").unwrap_or("null"))
                        .unwrap_or(Value::Null),
                    integer(r, "attempts").unwrap_or(0),
                )
            })
            .collect())
    }

    pub(crate) async fn obj_job_done(
        &self,
        id: i64,
        retry: bool,
        attempts: i64,
        base_ms: u64,
    ) -> Result<(), RpcError> {
        if !retry {
            self.store
                .all(
                    "DELETE FROM obj_host_jobs WHERE id = ?",
                    &[SqlValue::Int(id)],
                )
                .await?;
            return Ok(());
        }
        let backoff = (base_ms as f64 * 2f64.powi(attempts.clamp(0, 20) as i32)).min(3_600_000.0);
        self.store
            .all(
                "UPDATE obj_host_jobs SET attempts = ?, next_at = ? WHERE id = ?",
                &[
                    SqlValue::Int(attempts + 1),
                    SqlValue::Int(provider_now() + backoff as i64),
                    SqlValue::Int(id),
                ],
            )
            .await?;
        Ok(())
    }

    /// a durable value for the external provider (its event cursor, hold and item marks); `Some` writes it first
    pub(crate) async fn obj_state(
        &self,
        key: &str,
        value: Option<&str>,
    ) -> Result<Option<String>, RpcError> {
        self.obj_host_table().await?;
        if let Some(value) = value {
            self.store
                .all(
                    "INSERT OR REPLACE INTO obj_host_state (key, value) VALUES (?, ?)",
                    &[s(key), s(value)],
                )
                .await?;
        }
        Ok(self
            .store
            .all("SELECT value FROM obj_host_state WHERE key = ?", &[s(key)])
            .await?
            .first()
            .and_then(|r| text(r, "value").map(str::to_owned)))
    }

    /// the host's own copy of what a caller's `client_id` answers at an external provider: `{result, boot?, prior?}` or
    /// `"forgotten"` for a key whose turn could not be sent; `Some(Value::Null)` clears it. Kept for a day.
    pub(crate) async fn obj_idem_local(
        &self,
        caller: &str,
        key: &str,
        value: Option<&Value>,
    ) -> Result<Option<Value>, RpcError> {
        self.obj_host_table().await?;
        let now = now_ms();
        let day = LIMITS.idempotency_s as i64 * 1000;
        match value {
            Some(Value::Null) => {
                self.store
                    .all(
                        "DELETE FROM obj_host_idem WHERE caller = ? AND key = ?",
                        &[s(caller), s(key)],
                    )
                    .await?;
            }
            Some(value) => {
                self.store
                    .all(
                        "DELETE FROM obj_host_idem WHERE at < ?",
                        &[SqlValue::Int(now - day)],
                    )
                    .await?;
                self.store
                    .all(
                        "INSERT OR REPLACE INTO obj_host_idem (caller, key, value, at) VALUES (?, ?, ?, ?)",
                        &[s(caller), s(key), s(value.to_string()), SqlValue::Int(now)],
                    )
                    .await?;
            }
            None => {}
        }
        let row = self
            .store
            .all(
                "SELECT value, at FROM obj_host_idem WHERE caller = ? AND key = ?",
                &[s(caller), s(key)],
            )
            .await?
            .into_iter()
            .next();
        Ok(row
            .filter(|r| integer(r, "at").unwrap_or(0) >= now - day)
            .and_then(|r| serde_json::from_str(text(&r, "value").unwrap_or("null")).ok()))
    }

    /// the generation of a caller's `client_id` at the host, kept beside its copy for the same day; `next` starts a new one
    pub(crate) async fn obj_idem_gen(
        &self,
        caller: &str,
        key: &str,
        next: bool,
    ) -> Result<String, RpcError> {
        self.obj_host_table().await?;
        let owner = format!("gen:{caller}");
        let now = now_ms();
        if next {
            self.store
                .all(
                    "DELETE FROM obj_host_idem WHERE at < ?",
                    &[SqlValue::Int(now - LIMITS.idempotency_s as i64 * 1000)],
                )
                .await?;
            self.store
                .all(
                    "INSERT OR REPLACE INTO obj_host_idem (caller, key, value, at) VALUES (?, ?, ?, ?)",
                    &[s(&owner), s(key), s(crate::claims::token("gen")), SqlValue::Int(now)],
                )
                .await?;
        }
        Ok(self
            .store
            .all(
                "SELECT value FROM obj_host_idem WHERE caller = ? AND key = ?",
                &[s(owner), s(key)],
            )
            .await?
            .first()
            .and_then(|r| text(r, "value").map(str::to_owned))
            .unwrap_or_default())
    }

    /// whether an `obj_idem_store` call is still the newest for its key; every other host call is
    pub(crate) async fn obj_idem_current(
        &self,
        method: &str,
        payload: &Value,
    ) -> Result<bool, RpcError> {
        let (Some(caller), Some(key)) = (payload["caller"].as_str(), payload["key"].as_str())
        else {
            return Ok(true);
        };
        if method != "obj_idem_store" {
            return Ok(true);
        }
        Ok(payload["gen"].as_str() == Some(self.obj_idem_gen(caller, key, false).await?.as_str()))
    }

    /// whether a provider frame was handled already; marks it handled
    pub(crate) async fn obj_seen(&self, id: &str) -> Result<bool, RpcError> {
        self.obj_host_table().await?;
        if !self
            .store
            .all("SELECT 1 AS y FROM obj_host_seen WHERE id = ?", &[s(id)])
            .await?
            .is_empty()
        {
            return Ok(true);
        }
        let now = now_ms();
        self.store
            .all(
                "INSERT INTO obj_host_seen (id, at) VALUES (?, ?)",
                &[s(id), SqlValue::Int(now)],
            )
            .await?;
        self.store
            .all(
                "DELETE FROM obj_host_seen WHERE at < ?",
                &[SqlValue::Int(now - LIMITS.idempotency_s as i64 * 7000)],
            )
            .await?;
        Ok(false)
    }

    /// Queue the reads before advancing the frame cursor. The provider runs outside the core lock.
    async fn obj_recheck_grants(
        &self,
        item: &str,
        endpoint: Option<&str>,
    ) -> Result<bool, RpcError> {
        let mut queued = false;
        for row in self
            .store
            .all(
                "SELECT id FROM endpoints WHERE objective IS NOT NULL AND obj_spend IS NULL
                 AND json_extract(CASE WHEN json_valid(objective) THEN objective END, '$.item') = ?",
                &[s(item)],
            )
            .await?
        {
            let id = text(&row, "id").unwrap_or_default();
            if endpoint.is_some_and(|e| e != id) {
                continue;
            }
            self.store
                .all(
                    "DELETE FROM obj_host_jobs WHERE kind = 'grant_recheck'
                     AND json_extract(CASE WHEN json_valid(payload) THEN payload END, '$.item') = ?
                     AND json_extract(CASE WHEN json_valid(payload) THEN payload END, '$.endpoint') = ?",
                    &[s(item), s(id)],
                )
                .await?;
            self.obj_job_add("grant_recheck", &json!({"item": item, "endpoint": id}), 0)
                .await?;
            queued = true;
        }
        Ok(queued)
    }

    /// an endpoint's objective as the provider mapped it
    async fn obj_set_objective(
        &self,
        endpoint: &str,
        item: &str,
        objective: &Value,
    ) -> Result<(), RpcError> {
        self.obj_atomic(async {
            let installed = self
                .store
                .all(
                    "UPDATE endpoints SET objective = ? WHERE id = ?
                     AND obj_spend IS NULL AND obj_provider IS NULL RETURNING id",
                    &[s(objective.to_string()), s(endpoint)],
                )
                .await?;
            if !installed.is_empty() {
                advance_grant_revision(self, item).await?;
            }
            Ok(())
        })
        .await
    }

    /// delivers a message the provider asked for, past the per-recipient checks, once per frame id; a refused one is dropped
    pub(super) async fn obj_provider_message(
        &self,
        m: &ObjProviderMessage,
    ) -> Result<bool, RpcError> {
        let row = match self.by_id(&m.to).await? {
            Some(row) => row,
            None => match self.lookup(&m.to).await {
                Ok(row) => row,
                Err(error) if error.data.is_some() => return Ok(false),
                Err(error) => return Err(error),
            },
        };
        let to = text(&row, "id").unwrap_or_default().to_owned();
        let outbox = self.obj.outbox.clone();
        let marks = locked(&outbox).marks();
        let store = self.store.clone();
        let delivered = crate::store::transaction(store, async {
            if let Some(id) = &m.id
                && self.obj_seen(&format!("frame:{id}")).await?
            {
                return Ok::<_, RpcError>(false);
            }
            let actor = match &m.from {
                Some(from) => from.clone(),
                None => self.human_id().await?.unwrap_or_default(),
            };
            let text: String = m.text.chars().take(LIMITS.body_bytes as usize).collect();
            if m.kind == "status"
                && let (Some(obj), Some(via)) = (&m.obj, &m.via)
                && let Some(obj) = serde_json::to_value(obj).ok().as_ref().and_then(obj_ref)
            {
                self.obj_deliver(
                    &ObjDelivery {
                        actor,
                        to: vec![to.clone()],
                        text,
                        via: via.clone(),
                        obj,
                    },
                    &outbox,
                )
                .await?;
                return Ok(true);
            }
            let request = ObjRequest {
                actor,
                to: to.clone(),
                kind: if m.kind == "status" {
                    "message".into()
                } else {
                    m.kind.clone()
                },
                text,
                thread: m.thread.chars().take(64).collect(),
                via: m.via.clone(),
                obj: m
                    .obj
                    .as_ref()
                    .and_then(|o| serde_json::to_value(o).ok())
                    .as_ref()
                    .and_then(obj_ref),
                strict: false,
                chat: false,
            };
            match self.obj_request(&request, &outbox).await {
                Ok(_) => Ok(true),
                Err(error) if error.data.is_some() => Ok(false),
                Err(error) => Err(error),
            }
        })
        .await;
        if !matches!(delivered, Ok(true)) {
            locked(&outbox).rollback(marks);
        }
        delivered
    }

    /// the caller an external provider is given for an actor: its principal, kind and name, never a credential
    pub(crate) async fn obj_provider_caller(
        &self,
        actor: Option<&Actor>,
    ) -> Result<ObjProviderCaller, RpcError> {
        let caller = self.obj_caller(actor).await?;
        let name = self
            .obj_principal(&caller.principal)
            .await?
            .map_or_else(|| caller.principal.clone(), |p| p.name);
        Ok(ObjProviderCaller {
            principal: caller.principal,
            kind: caller.kind,
            name,
            steward: caller.steward,
            read_only: caller.read_only,
        })
    }
}

/// A grant read must retry if a frame moved the item or a new mapping landed during the read.
async fn grant_marks(core: &Core, item: &str) -> Result<Option<String>, RpcError> {
    core.obj_state(&format!("rev:{item}"), None).await
}

pub(super) async fn advance_grant_revision(core: &Core, item: &str) -> Result<(), RpcError> {
    let rev = grant_marks(core, item)
        .await?
        .and_then(|r| r.parse::<u64>().ok())
        .unwrap_or(0);
    core.obj_state(&format!("rev:{item}"), Some(&(rev + 1).to_string()))
        .await?;
    Ok(())
}

#[cfg(test)]
pub(super) async fn review_provider(calls: Shared<Vec<String>>, reviews: bool) -> Arc<External> {
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
    use tokio::net::TcpListener;

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let options = HttpProviderOptions {
        url: format!("http://{}", listener.local_addr().unwrap()),
        secret: ProviderSecret::Value("fixture".into()),
        timeout: Some(Duration::from_secs(5)),
    };
    tokio::spawn(async move {
        while let Ok((socket, _)) = listener.accept().await {
            let mut reader = BufReader::new(socket);
            let mut line = String::new();
            reader.read_line(&mut line).await.unwrap();
            let path = line.split_whitespace().nth(1).unwrap().to_owned();
            let mut length = 0;
            loop {
                line.clear();
                reader.read_line(&mut line).await.unwrap();
                if line.trim().is_empty() {
                    break;
                }
                if let Some((name, value)) = line.split_once(':')
                    && name.eq_ignore_ascii_case("content-length")
                {
                    length = value.trim().parse().unwrap();
                }
            }
            let mut body = vec![0; length];
            reader.read_exact(&mut body).await.unwrap();
            let result = match path.as_str() {
                "/capabilities" => {
                    let mut parts = vec!["objectives.wake", "objectives.reviews.org"];
                    if reviews {
                        parts.push("objectives.reviews");
                    }
                    json!({"capabilities":parts})
                }
                "/principals" => {
                    locked(&calls).push(path);
                    json!({})
                }
                "/rpc" => {
                    let request: Value = serde_json::from_slice(&body).unwrap();
                    let method = request["method"].as_str().unwrap();
                    locked(&calls).push(method.to_owned());
                    let result = if method == "obj_spaces" {
                        json!({"spaces":[{"address":"local/alpha"}]})
                    } else {
                        json!({"served":"local","params":request["params"]})
                    };
                    json!({"jsonrpc":"2.0","id":request["id"],"result":result})
                }
                _ => panic!("unexpected path {path}"),
            };
            let body = result.to_string();
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            reader
                .get_mut()
                .write_all(response.as_bytes())
                .await
                .unwrap();
        }
    });
    let provider =
        HttpObjectivesProvider::with_client(options, reqwest::Client::builder().no_proxy())
            .unwrap();
    let external = Arc::new(External::new(Arc::new(provider), None));
    assert!(external.start().await);
    external
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::objectives::calls::provider_call;
    use crate::paths::Paths;
    use crate::proto::Limits;
    use crate::state::Mode;
    use crate::store::sqlite::SqliteStore;
    use scp_objectives::provider::ProviderOps;
    use tokio::sync::Notify;

    #[derive(Default)]
    struct Gate {
        ops: bool,
        entered: Notify,
        resume: Notify,
    }

    #[async_trait::async_trait]
    impl ObjectivesProvider for Gate {
        fn name(&self) -> String {
            "gate".into()
        }
        fn provider_ops(&self) -> Option<ProviderOps> {
            self.ops.then(|| ProviderOps {
                version: 1,
                home: "h_0123456789abcdef0123456789abcdef".into(),
            })
        }
        fn capabilities(&self) -> Vec<String> {
            Vec::new()
        }
        fn limits(&self) -> Map<String, Value> {
            Map::new()
        }
        async fn call(
            &self,
            caller: &ObjProviderCaller,
            method: &str,
            params: Map<String, Value>,
        ) -> Result<Value, scp_core::protocol::RelayError> {
            if method == "obj_idem_store" {
                return Ok(Value::Null);
            }
            self.entered.notify_one();
            self.resume.notified().await;
            if matches!(method, "obj_ask" | "provider_send") {
                let ask = json!({"send":{
                    "to":"a", "address":"local/tool", "comment":"cmt_1",
                    "text":"question", "thread":"ask:1"
                }});
                if method == "obj_ask" {
                    return Ok(ask);
                }
                let chat = params.get("method") == Some(&json!("obj_chat_send"));
                return Ok(json!({
                    "op_id": "s_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                    "expires_at": crate::core::timestamp(now_ms() + 86_400_000),
                    "state": if chat { "stored" } else { "planned" },
                    "result": if chat { json!({"duplicate":true,"id":caller.principal}) } else { ask }
                }));
            }
            if params.get("message") == Some(&json!("msg_retry")) {
                return Err(scp_core::protocol::RelayError::new(
                    ErrorCode::Unavailable,
                    "retry",
                ));
            }
            Ok(json!({"seq": 1, "id": caller.principal}))
        }
    }

    async fn fixture(ops: bool) -> (PathBuf, SharedCore, Arc<External>, Arc<Gate>) {
        let dir = std::env::temp_dir().join(format!("scp-host-{:032x}", rand::random::<u128>()));
        tokio::fs::create_dir(&dir).await.expect("directory");
        let paths = Paths::new(dir.clone());
        let mut core = Core::new(
            Arc::new(SqliteStore::open(&paths.database).expect("store")),
            Limits::default(),
            paths,
            dir.join("policy.json"),
        )
        .await
        .expect("core");
        let gate = Arc::new(Gate {
            ops,
            ..Gate::default()
        });
        let external = Arc::new(External::new(gate.clone(), None));
        core.obj.external = Some(external.clone());
        let shared = Arc::new(Mutex::new(core));
        let _ = shared.lock().await.obj.shared.set(Arc::downgrade(&shared));
        (dir, shared, external, gate)
    }

    #[tokio::test]
    async fn keyed_send_uses_the_rebound_endpoint_for_the_pending_record_and_call() {
        rebound_send(false).await;
        rebound_send(true).await;
    }

    async fn rebound_send(ops: bool) {
        let (dir, shared, external, gate) = fixture(ops).await;
        let mut core = shared.lock().await;
        core.store
            .all(
                "INSERT INTO endpoints (id, handle, kind, harness, created_at)
                 VALUES ('a','tool','agent','claude-code',1), ('b','owner','agent','claude-code',1)",
                &[],
            )
            .await
            .expect("endpoints");
        let conn = core.state.connect();
        let connection = core.state.connections.get_mut(&conn).expect("connection");
        connection.mode = Mode::Agent;
        connection.endpoint = Some("a".into());
        let actor = core.obj_actor(conn).expect("request actor");
        let params = Map::from_iter([("client_id".to_owned(), json!("key"))]);
        let mut send = Box::pin(provider_call(
            &shared,
            conn,
            external,
            actor,
            "obj_chat_send",
            &params,
            params.clone(),
            0.0,
        ));
        // Principal sync is waiting on this lock.
        assert!(futures_util::poll!(&mut send).is_pending());
        core.state.connections.get_mut(&conn).unwrap().endpoint = Some("b".into());
        drop(core);
        tokio::select! {
            _ = gate.entered.notified() => {},
            result = &mut send => panic!("send ended before dispatch: {result:?}"),
        }
        let core = shared.lock().await;
        assert_eq!(core.obj_idem_local("a", "key", None).await.unwrap(), None);
        if ops {
            let rows = core
                .store
                .all("SELECT caller FROM obj_host_sends WHERE key = 'key'", &[])
                .await
                .unwrap();
            assert_eq!(rows.len(), 1);
            assert_eq!(text(&rows[0], "caller"), Some("b"));
            PROVIDER_NOW
                .scope(now_ms() + 86_400_001, async {
                    assert!(!core.obj_host_bound("a", "other").await.unwrap());
                    assert!(core.obj_host_bound("other", "b").await.unwrap());
                })
                .await;
        } else {
            let pending = core
                .obj_idem_local("b", "key", None)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(pending, json!({"result": null, "boot": boot()}));
        }
        drop(core);
        gate.resume.notify_one();
        assert_eq!(send.await.expect("sent")["id"], "b");
        assert!(locked(&shared.lock().await.obj.sending).is_empty());
        drop(shared);
        tokio::fs::remove_dir_all(dir).await.expect("cleanup");
    }

    #[tokio::test]
    async fn provider_ask_binds_the_tool_before_the_send_takes_the_core() {
        let keyed = Map::from_iter([("client_id".to_owned(), json!("key"))]);
        for (params, ops) in [(Map::new(), false), (keyed.clone(), false), (keyed, true)] {
            let (dir, shared, external, gate) = fixture(ops).await;
            let conn = shared.lock().await.state.connect();
            let mut send = Box::pin(provider_call(
                &shared,
                conn,
                external,
                Some(Actor::Human { tty: true }),
                "obj_ask",
                &params,
                params.clone(),
                0.0,
            ));
            tokio::select! {
                _ = gate.entered.notified() => {},
                result = &mut send => panic!("ask ended before dispatch: {result:?}"),
            }
            let core = shared.lock().await;
            assert!(!core.obj_host_bound("a", "b").await.unwrap());
            gate.resume.notify_one();
            assert!(futures_util::poll!(&mut send).is_pending());
            assert!(core.obj_host_bound("a", "b").await.unwrap());
            assert!(!core.obj_host_bound("b", "a").await.unwrap());
            drop(send);
            assert!(!core.obj_host_bound("a", "b").await.unwrap());
            drop(core);
            drop(shared);
            tokio::fs::remove_dir_all(dir).await.expect("cleanup");
        }
    }

    #[tokio::test]
    async fn local_ask_binds_only_its_target_until_expiry() {
        let (dir, shared, _, _) = fixture(false).await;
        let mut core = shared.lock().await;
        core.obj.external = None;
        core.store
            .all(
                "INSERT INTO obj_asks (message, item, comment, asker, target, created_at, expires_at)
                 VALUES ('msg_1', 'obj_1', 'cmt_1', 'b', 'a', 1, ?)",
                &[SqlValue::Int(now_ms() + 60_000)],
            )
            .await
            .expect("ask");
        assert!(core.obj_host_bound("a", "b").await.unwrap());
        assert!(!core.obj_host_bound("b", "a").await.unwrap());
        core.store
            .all("UPDATE obj_asks SET expires_at = 2", &[])
            .await
            .expect("expire ask");
        assert!(!core.obj_host_bound("a", "b").await.unwrap());
        drop(core);
        drop(shared);
        tokio::fs::remove_dir_all(dir).await.expect("cleanup");
    }

    #[tokio::test]
    async fn held_provider_ask_binds_either_target_until_release_or_refusal() {
        let (dir, shared, external, gate) = fixture(false).await;
        let mut core = shared.lock().await;
        let expires = now_ms() + 60_000;
        core.store
            .all(
                "INSERT INTO judge_holds (id, from_ep, params, origin, verdict, created_at, expires_at, state)
                 VALUES ('ask', 'sender', '{}', '{}', '{}', 1, ?, 'held'),
                        ('next', 'sender', '{}', '{}', '{}', 1, ?, 'held')",
                &[SqlValue::Int(expires), SqlValue::Int(expires)],
            )
            .await
            .expect("holds");
        let ask = json!({"comment":"cmt_1","to":"a"}).to_string();
        core.obj_state("hold:ask", Some(&ask)).await.unwrap();
        assert!(core.obj_host_bound("a", "b").await.unwrap());
        assert!(core.obj_host_bound("b", "a").await.unwrap());
        assert!(!core.obj_host_bound("b", "c").await.unwrap());
        core.obj.external = None;
        assert!(!core.obj_host_bound("a", "b").await.unwrap());
        core.obj.external = Some(external);
        for state in ["released", "refused", "expired", "releasing"] {
            core.store
                .all(
                    "UPDATE judge_holds SET state = ? WHERE id = 'ask'",
                    &[s(state)],
                )
                .await
                .expect("judge transition");
            let bound = core.obj_host_bound("a", "b").await.unwrap();
            assert_eq!(bound, state == "releasing", "{state}");
        }
        let tag = core.obj_held("ask").await.unwrap();
        core.obj_hold_released("ask", &tag, &json!({"id":"msg_1"}))
            .await
            .unwrap();
        assert!(core.obj_host_bound("a", "b").await.unwrap());
        assert!(!core.obj_host_bound("b", "a").await.unwrap());
        drop(core);
        tokio::time::timeout(Duration::from_secs(5), async {
            gate.entered.notified().await;
            assert!(shared.lock().await.obj_host_bound("a", "b").await.unwrap());
            gate.resume.notify_one();
            while shared.lock().await.obj_host_bound("a", "b").await.unwrap() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("release reported");

        let mut core = shared.lock().await;
        core.obj_state("hold:next", Some(&ask)).await.unwrap();
        assert!(core.obj_host_bound("a", "b").await.unwrap());
        core.obj_hold_refused("next").await.unwrap();
        assert!(!core.obj_host_bound("a", "b").await.unwrap());
        drop(core);
        drop(shared);
        tokio::fs::remove_dir_all(dir).await.expect("cleanup");
    }

    #[tokio::test]
    async fn first_ask_reports_bind_the_tool_until_each_attempt_ends() {
        let (dir, shared, external, gate) = fixture(false).await;
        let core = shared.lock().await;
        let report = || external.job(&shared, "obj_ask_sent", json!({"to":"a"}));
        let mut first = Box::pin(report());
        assert!(futures_util::poll!(&mut first).is_pending());
        assert!(core.obj_host_bound("a", "b").await.unwrap());
        let other = report();
        gate.resume.notify_one();
        first.await;
        assert!(core.obj_host_bound("a", "b").await.unwrap());
        assert!(!core.obj_host_bound("b", "a").await.unwrap());
        drop(other);
        assert!(!core.obj_host_bound("a", "b").await.unwrap());

        let payload = json!({"to":"a","message":"msg_retry"});
        let mut retry = Box::pin(external.job(&shared, "obj_ask_sent", payload));
        assert!(futures_util::poll!(&mut retry).is_pending());
        assert!(core.obj_host_bound("a", "b").await.unwrap());
        gate.resume.notify_one();
        assert!(futures_util::poll!(&mut retry).is_pending());
        assert!(core.obj_host_bound("a", "b").await.unwrap());
        drop(core);
        retry.await;
        let core = shared.lock().await;
        assert!(core.obj_ask_registering("msg_retry").await.unwrap());
        assert!(core.obj_host_bound("a", "b").await.unwrap());
        core.store
            .all("DELETE FROM obj_host_jobs WHERE kind = 'obj_ask_sent'", &[])
            .await
            .expect("settle registration");
        assert!(!core.obj_host_bound("a", "b").await.unwrap());

        core.obj_answered("msg_1", "a", "yes")
            .await
            .expect("answer");
        assert!(core.obj_host_bound("a", "b").await.unwrap());
        gate.resume.notify_one();
        tokio::time::timeout(Duration::from_secs(5), async {
            while core.obj_host_bound("a", "b").await.unwrap() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("answer settled");
        drop(core);
        drop(shared);
        tokio::fs::remove_dir_all(dir).await.expect("cleanup");
    }
}
