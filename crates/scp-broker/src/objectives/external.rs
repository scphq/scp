//! An external objectives provider in place of the broker's own storage (SPEC Appendix I): its binding from the environment, the
//! principals it is sent, the host calls kept and retried until they reach it, the host's copy of idempotent results, grant mapping,
//! and the frames it reports.
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use scp_core::protocol::{ErrorCode, LIMITS};
use scp_objectives::engine::{ObjChatLaunch, ObjDelivery, ObjRef, ObjRequest};
use scp_objectives::provider::{ObjProviderChat, ObjProviderEvent, ObjProviderMessage};
use scp_objectives::types::ObjCallerKind;
use scp_objectives::{
    CursorStore, HttpObjectivesProvider, HttpProviderOptions, ObjProviderCaller, ObjProviderFrame,
    ObjectivesProvider, ProviderSecret, Subscription,
};
use serde_json::{Map, Value, json};
use tokio::sync::{Mutex, mpsc};

use super::{Shared, Watch, locked, rpc};
use crate::authority::Actor;
use crate::core::{Core, SharedCore, integer, now_ms, text};
use crate::proto::RpcError;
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

const RETRY_MS: u64 = 30_000;
const PRINCIPALS_EVERY: Duration = Duration::from_secs(60);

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
    /// the principal stamp the provider holds the records of
    stamp: std::sync::Mutex<String>,
    /// principal syncs run one after another, so an older snapshot never lands after a newer one
    sync: Mutex<()>,
    running: AtomicBool,
    /// a pass was asked for while one ran: the running pass reads the due calls again before it ends
    again: AtomicBool,
    pub retry_ms: u64,
    /// First attempts have no host job until they need a retry.
    mapping: std::sync::Mutex<Vec<Arc<Value>>>,
    cursor: Shared<Option<String>>,
    subscription: std::sync::Mutex<Option<Subscription>>,
    pub closing: AtomicBool,
    /// the subscription whose frames are handled; a frame that failed ends it, and the next reads again from the kept cursor
    generation: std::sync::atomic::AtomicU64,
}

struct Cursor(Shared<Option<String>>, mpsc::UnboundedSender<Event>, u64);

/// what a subscription reports, with the subscription it came from
pub(crate) enum Event {
    Frame(u64, Box<ObjProviderFrame>),
    Cursor(u64, String),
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
            provider,
            stamp: std::sync::Mutex::default(),
            sync: Mutex::new(()),
            running: AtomicBool::new(false),
            again: AtomicBool::new(false),
            retry_ms: retry_ms.unwrap_or(RETRY_MS),
            mapping: std::sync::Mutex::default(),
            cursor: Arc::default(),
            subscription: std::sync::Mutex::default(),
            closing: AtomicBool::new(false),
            generation: std::sync::atomic::AtomicU64::new(0),
        }
    }

    fn closing(&self) -> bool {
        self.closing.load(Ordering::SeqCst)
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
                    let _ = self.sync_principals(&shared, true).await;
                }
                _ = retry.tick() => {
                    let served = shared.lock().await.obj.served.clone();
                    if !served.load(Ordering::SeqCst) && self.start().await {
                        served.store(true, Ordering::SeqCst);
                    }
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

    /// a host call that must reach the provider: tried now, and kept for the retry pass when the provider is down
    pub async fn job(&self, shared: &SharedCore, method: &str, payload: Value) {
        let Value::Object(params) = payload.clone() else {
            return;
        };
        let Err(error) = self.provider.call(&system(), method, params).await else {
            return;
        };
        if self.closing() || error.code != ErrorCode::Unavailable {
            return;
        }
        let core = shared.lock().await;
        if !core
            .obj_idem_current(method, &payload)
            .await
            .unwrap_or(false)
        {
            return;
        }
        if let Err(error) = core.obj_job_add(method, &payload, self.retry_ms).await {
            tracing::warn!(%error, "objectives: a host call was not kept for a retry");
        }
    }

    /// [`External::job`] for a caller that holds the core: it registers before another request takes the core
    pub async fn job_held(&self, core: &Core, method: &str, payload: Value) {
        let Value::Object(params) = payload.clone() else {
            return;
        };
        let Err(error) = self.provider.call(&system(), method, params).await else {
            return;
        };
        if self.closing() || error.code != ErrorCode::Unavailable {
            return;
        }
        if !core
            .obj_idem_current(method, &payload)
            .await
            .unwrap_or(false)
        {
            return;
        }
        if let Err(error) = core.obj_job_add(method, &payload, self.retry_ms).await {
            tracing::warn!(%error, "objectives: a host call was not kept for a retry");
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
        let due = match shared.lock().await.obj_jobs_due(50).await {
            Ok(due) => due,
            Err(_) => return,
        };
        for (id, kind, payload, attempts) in due {
            if self.closing() {
                return;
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
                    if !core.obj_idem_current(&kind, &payload).await? {
                        core.obj_job_done(id, false, attempts, self.retry_ms)
                            .await?;
                        return Ok(());
                    }
                }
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
        let job = Arc::new(job);
        locked(&self.mapping).push(job.clone());
        tokio::spawn(async move {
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
                let _ = core.obj_job_add("obj_grant_map", &job, self.retry_ms).await;
            }
            locked(&self.mapping).retain(|pending| !Arc::ptr_eq(pending, &job));
        });
    }

    /// a provider's grant mapping becomes the endpoint's objective, once a read of the item shows it still open and the endpoint's,
    /// with no frame about it in between
    async fn granted(
        &self,
        shared: &SharedCore,
        endpoint: &str,
        mapped: &Value,
    ) -> Result<(), RpcError> {
        let Some(item) = mapped["item"].as_str() else {
            return Ok(());
        };
        let caller = {
            let core = shared.lock().await;
            core.obj_provider_caller(Some(&Actor::Endpoint {
                id: endpoint.to_owned(),
                auth: "session",
            }))
            .await?
        };
        for _ in 0..5 {
            let before = {
                let core = shared.lock().await;
                grant_marks(&core, item).await?
            };
            let mut params = Map::new();
            params.insert("item".into(), json!(item));
            let now = match self.provider.call(&caller, "obj_get", params).await {
                Ok(now) => now,
                Err(error) if error.code != ErrorCode::Unavailable => Value::Null,
                Err(error) => return Err(rpc(error)),
            };
            if self.closing() {
                return Ok(());
            }
            let core = shared.lock().await;
            if grant_marks(&core, item).await? != before {
                continue;
            }
            let category = now["state_category"].as_str();
            if now["agent"].as_str() == Some(endpoint)
                && category != Some("completed")
                && category != Some("canceled")
                && now["archived_at"].is_null()
            {
                core.obj_set_objective(endpoint, Some(mapped)).await?;
            }
            return Ok(());
        }
        Err(RpcError::new(
            ErrorCode::Unavailable,
            format!(
                "{} kept changing while its mapping was checked",
                mapped["short_id"].as_str().unwrap_or(item)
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
            ObjProviderFrame::ChatMessage(m) => {
                for (conn, _) in core.obj_watchers() {
                    let Ok(caller) = core.obj_conn_caller(conn).await else {
                        continue;
                    };
                    if m.readers.contains(&caller.principal) {
                        core.obj_write(
                            conn,
                            "obj_chat",
                            json!({"chat": m.chat, "message": m.message}),
                        );
                    }
                }
            }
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
        &self,
        core: &mut Core,
        frame: ObjProviderEvent,
    ) -> Result<(), RpcError> {
        let event = frame.event.as_ref();
        let item = event.and_then(|e| e.item.clone());
        let agent = event
            .and_then(|e| e.changes.as_ref())
            .and_then(|c| c.get("agent"));
        let mut moved = false;
        if let (Some(item), Some(agent)) = (&item, agent) {
            if let Some(from) = agent.from.as_str() {
                core.obj_clear_objective(item, Some(from)).await?;
            }
            moved = true;
        }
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
        if let (Some(item), Some(category)) = (&item, category.filter(|c| !c.is_empty())) {
            let closed = category == "completed" || category == "canceled" || archived;
            if closed {
                core.obj_clear_objective(item, None).await?;
            }
            let key = format!("closed:{item}");
            if closed != (core.obj_state(&key, None).await?.as_deref() == Some("1")) {
                core.obj_state(&key, Some(if closed { "1" } else { "" }))
                    .await?;
                moved = true;
            }
        }
        if let Some(item) = item.as_ref().filter(|_| moved) {
            let key = format!("rev:{item}");
            let rev = core
                .obj_state(&key, None)
                .await?
                .and_then(|r| r.parse::<u64>().ok())
                .unwrap_or(0);
            core.obj_state(&key, Some(&(rev + 1).to_string())).await?;
        }
        for (conn, watch) in core.obj_watchers() {
            if let Watch::Spaces(set) = &watch
                && !set.contains(&frame.space)
            {
                continue;
            }
            let Ok(caller) = core.obj_conn_caller(conn).await else {
                continue;
            };
            if !frame.readers.contains(&caller.principal)
                && !(caller.steward && !super::engine::event_hides(frame.event.as_ref()))
            {
                continue;
            }
            let mut params = json!({"space": frame.space, "seq": frame.seq, "event": frame.event});
            if let Some(item) = &frame.item {
                params["item"] = json!(item);
            }
            core.obj_write(conn, "obj", params);
        }
        Ok(())
    }
}

impl Core {
    pub(crate) async fn obj_host_bound(&self, tool: &str, hook: &str) -> Result<bool, RpcError> {
        if self.obj.external.as_ref().is_some_and(|external| {
            locked(&external.mapping).iter().any(|job| {
                [tool, hook]
                    .iter()
                    .any(|id| job["endpoint"] == *id || job["granter"] == *id)
            })
        }) {
            return Ok(true);
        }
        let tables = self
            .store
            .all(
                "SELECT name FROM sqlite_master WHERE type = 'table'
                 AND name IN ('obj_host_idem', 'obj_host_sends', 'obj_host_jobs')",
                &[],
            )
            .await?;
        let has = |name: &str| tables.iter().any(|row| text(row, "name") == Some(name));
        let now = now_ms();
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
        // A store opened after the TypeScript broker can still have live provider operations.
        if has("obj_host_sends")
            && !self
                .store
                .all(
                    "SELECT 1 FROM obj_host_sends WHERE caller IN (?, ?) AND json_valid(value)
                     AND json_extract(value, '$.expires') > ? LIMIT 1",
                    &[s(tool), s(hook), SqlValue::Int(now)],
                )
                .await?
                .is_empty()
        {
            return Ok(true);
        }
        if !has("obj_host_jobs") {
            return Ok(false);
        }
        Ok(!self
            .store
            .all(
                "WITH pair(tool, hook) AS (VALUES (?, ?))
                 SELECT 1 FROM pair, obj_host_jobs WHERE json_valid(payload) AND (
                   (kind IN ('obj_idem_store', 'provider_idem_store') AND json_extract(payload, '$.caller') IN (tool, hook))
                   OR (kind = 'obj_grant_map' AND (json_extract(payload, '$.endpoint') IN (tool, hook)
                     OR json_extract(payload, '$.granter') IN (tool, hook)))
                   OR (kind = 'obj_release' AND tool IN (json_extract(payload, '$.agent'), json_extract(payload, '$.to')))
                   OR (kind = 'obj_ask_sent' AND json_extract(payload, '$.to') = tool)
                   OR (kind = 'obj_answered' AND json_extract(payload, '$.from') = tool)
                 ) LIMIT 1",
                &[s(tool), s(hook)],
            )
            .await?
            .is_empty())
    }

    async fn obj_host_table(&self) -> Result<(), RpcError> {
        for statement in [
            "CREATE TABLE IF NOT EXISTS obj_host_jobs (id INTEGER PRIMARY KEY AUTOINCREMENT, kind TEXT NOT NULL, payload TEXT NOT NULL, attempts INTEGER NOT NULL, next_at INTEGER NOT NULL)",
            "CREATE TABLE IF NOT EXISTS obj_host_state (key TEXT PRIMARY KEY, value TEXT NOT NULL)",
            "CREATE TABLE IF NOT EXISTS obj_host_seen (id TEXT PRIMARY KEY, at INTEGER NOT NULL)",
            "CREATE TABLE IF NOT EXISTS obj_host_idem (caller TEXT NOT NULL, key TEXT NOT NULL, value TEXT NOT NULL, at INTEGER NOT NULL, PRIMARY KEY (caller, key))",
        ] {
            self.store.all(statement, &[]).await?;
        }
        Ok(())
    }

    /// a host call for the external provider that failed, retried until it reaches it
    pub(crate) async fn obj_job_add(
        &self,
        kind: &str,
        payload: &Value,
        delay_ms: u64,
    ) -> Result<(), RpcError> {
        self.obj_host_table().await?;
        self.store
            .all(
                "INSERT INTO obj_host_jobs (kind, payload, attempts, next_at) VALUES (?, ?, 0, ?)",
                &[
                    s(kind),
                    s(payload.to_string()),
                    SqlValue::Int(now_ms() + delay_ms as i64),
                ],
            )
            .await?;
        Ok(())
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
                "DELETE FROM obj_host_jobs WHERE kind = ? AND json_extract(payload, '$.caller') = ? AND json_extract(payload, '$.key') = ?",
                &[s(kind), s(caller), s(key)],
            )
            .await?;
        Ok(())
    }

    /// whether an ask's `obj_ask_sent` waits for a retry: its answer goes to the provider only after it
    pub(crate) async fn obj_ask_registering(&self, message: &str) -> Result<bool, RpcError> {
        self.obj_host_table().await?;
        Ok(!self
            .store
            .all(
                "SELECT 1 AS y FROM obj_host_jobs WHERE kind = 'obj_ask_sent' AND json_extract(payload, '$.message') = ?",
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
        Ok(self
            .store
            .all(
                "SELECT id, kind, payload, attempts FROM obj_host_jobs WHERE next_at <= ? ORDER BY CASE WHEN kind = 'obj_answered' THEN 1 ELSE 0 END, id LIMIT ?",
                &[SqlValue::Int(now_ms()), SqlValue::Int(limit)],
            )
            .await?
            .iter()
            .map(|r| {
                (
                    integer(r, "id").unwrap_or(0),
                    text(r, "kind").unwrap_or_default().to_owned(),
                    serde_json::from_str(text(r, "payload").unwrap_or("null")).unwrap_or(Value::Null),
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
                    SqlValue::Int(now_ms() + backoff as i64),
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

    /// drops endpoints' objective once the provider reports the item closed (any endpoint) or handed away from `endpoint`
    async fn obj_clear_objective(
        &self,
        item: &str,
        endpoint: Option<&str>,
    ) -> Result<(), RpcError> {
        for row in self
            .store
            .all(
                "SELECT id, objective FROM endpoints WHERE objective IS NOT NULL",
                &[],
            )
            .await?
        {
            let id = text(&row, "id").unwrap_or_default();
            if endpoint.is_some_and(|e| e != id) {
                continue;
            }
            let mapped = text(&row, "objective")
                .and_then(|o| serde_json::from_str::<Value>(o).ok())
                .and_then(|o| o["item"].as_str().map(str::to_owned));
            if mapped.as_deref() == Some(item) {
                self.store
                    .all(
                        "UPDATE endpoints SET objective = NULL WHERE id = ?",
                        &[s(id)],
                    )
                    .await?;
            }
        }
        Ok(())
    }

    /// an endpoint's objective as the provider mapped it
    async fn obj_set_objective(
        &self,
        endpoint: &str,
        objective: Option<&Value>,
    ) -> Result<(), RpcError> {
        self.store
            .all(
                "UPDATE endpoints SET objective = ? WHERE id = ?",
                &[
                    objective.map_or(SqlValue::Null, |o| s(o.to_string())),
                    s(endpoint),
                ],
            )
            .await?;
        Ok(())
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

/// how many frames have moved an item's agent or opened or closed it: a grant mapping is written only while it is unchanged
async fn grant_marks(core: &Core, item: &str) -> Result<Option<String>, RpcError> {
    core.obj_state(&format!("rev:{item}"), None).await
}
