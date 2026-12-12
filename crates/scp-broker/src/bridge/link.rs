//! The hub socket: hello, the full mirror, watch and subscribe; deltas out, endpoints and deliveries in.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use scp_core::protocol::{ErrorCode, LIMITS, PROTOCOL};
use scp_core::rollout::{
    ROLLOUT_CLOSE, ROLLOUT_PATH, RolloutNotice, RolloutState, RolloutStatus, jitter,
    rollout_notice, rollout_status,
};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use tokio::sync::{Notify, mpsc, oneshot, watch};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::protocol::CloseFrame;
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;

use super::route::{Injected, refusal_code};
use super::{BridgeConfig, LocalDelivery};
use crate::core::{Core, SharedCore, now_ms, text, timestamp};
use crate::proto::RpcError;
use crate::store::Row;

/// the largest message and frame the bridge reads from the hub: above any one frame a hub sends, a hosted hub's 32 MiB platform cap included
const HUB_MESSAGE_BYTES: usize = 64 * 1024 * 1024;

/// how often a topic call waiting for the outbox looks again
const FLUSH_POLL: Duration = Duration::from_millis(20);

fn hub_socket_config() -> tokio_tungstenite::tungstenite::protocol::WebSocketConfig {
    tokio_tungstenite::tungstenite::protocol::WebSocketConfig::default()
        .max_message_size(Some(HUB_MESSAGE_BYTES))
        .max_frame_size(Some(HUB_MESSAGE_BYTES))
}

/// the endpoints one mirrorNow frame carries
const MIRROR_NOW_BATCH: usize = 32;
/// local deliveries waiting for the next batch; past this, new ones are dropped until it is sent
const LOCAL_BUFFER: usize = 1000;
const LOCAL_PER_FRAME: usize = 200;
const LOCAL_RECIPIENTS: usize = 64;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
/// how long a request waits for the hub's answer; a hub silent this long has its socket dropped and linked again
const REPLY_TIMEOUT: Duration = Duration::from_secs(15);
/// how long a hibernate waits for the hub to take its mirror, as the TypeScript broker's barrier
const MIRROR_BARRIER: Duration = Duration::from_secs(10);
/// room left in the hub's frame for the JSON-RPC envelope around a mirror's endpoints
pub const MIRROR_FRAME_BYTES: usize = 262_144 - 1024;
/// an inject that fails this many times in a row is rejected to the hub as a dead letter
const DEAD_LETTER_ATTEMPTS: u32 = 3;
const RECONCILE_EVERY: Duration = Duration::from_secs(2);
/// how long a read of the rollout status may take
const STATUS_TIMEOUT: Duration = Duration::from_secs(5);
/// closes after which a link that was up asks the hub whether it is updating
const ABNORMAL_CLOSES: [u16; 3] = [1001, 1006, 1012];

/// what a read of the hub's rollout status said
pub enum StatusRead {
    Status(RolloutStatus),
    /// the hub serves no rollout status
    Gone,
    /// it could not be read
    Failed,
}

/// where a forward goes now
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ForwardMode {
    Keep,
    Send,
    Down,
}

/// the hub is updating: no link attempts until its rollout is done, `until` passed, or a relink
#[derive(Clone)]
struct Updating {
    notice: RolloutNotice,
    since: String,
    until: tokio::time::Instant,
}

fn log(line: &str) {
    eprintln!("{line}");
}

fn id_hash(id: &str) -> String {
    hex::encode(Sha256::digest(id.as_bytes()))[..32].to_owned()
}

/// the handle an address ends in ("" for a human's `<...>/`)
pub fn handle_in(address: &str) -> &str {
    address.rsplit('/').next().unwrap_or("")
}

/// `<origin>/v1/relay/ws` with ws or wss
pub fn relay_socket_url(origin: &str) -> Result<String, String> {
    let mut url = reqwest::Url::parse(origin).map_err(|e| e.to_string())?;
    let scheme = if url.scheme() == "https" { "wss" } else { "ws" };
    url.set_scheme(scheme)
        .map_err(|_| "not a hub URL".to_owned())?;
    url.set_path("/v1/relay/ws");
    url.set_query(None);
    url.set_fragment(None);
    Ok(url.to_string())
}

/// the reconnect wait after `attempt` failures: half the backoff plus up to half again at random
pub fn backoff(min: Duration, max: Duration, attempt: u32, random: f64) -> Duration {
    let base = (min.as_secs_f64() * 2f64.powi(attempt.min(16) as i32)).min(max.as_secs_f64());
    Duration::from_secs_f64(base / 2.0 + random * (base / 2.0))
}

/// how long after its last activity a historic agent that a message can still wake is mirrored
pub const WAKEABLE_MIRROR_MS: i64 = 86_400_000;

/// what a peer can still reach: a human, a live agent, one active within historicAfterS, or one a message wakes that was active within a day
pub fn reachable(view: &Value, now: i64) -> bool {
    if view["kind"] != "agent"
        || matches!(view["presence"].as_str(), Some("online" | "idle"))
        || view["historic"] != true
    {
        return true;
    }
    let wakeable = view["presence"] == "hibernated"
        || view["revivable"] == true
        || !matches!(view.get("wake"), None | Some(Value::Null)) && view["wake"] != "none";
    wakeable
        && super::rows::parse_time(view.get("active_at"))
            .is_some_and(|at| at >= now - WAKEABLE_MIRROR_MS)
}

/// a row sent once more as it leaves the mirror: one asleep shows offline, so the hub stops showing it hibernated
fn retire(view: &mut Value) {
    if view["presence"] == "hibernated" {
        view["presence"] = json!("offline");
    }
}

/// the handles of its machine a view names: its parent, and the endpoints its caps were granted by or reach through
fn refs_of(view: &Value) -> Vec<String> {
    let mut refs: Vec<String> = view["parent_ep"]
        .as_str()
        .map(str::to_owned)
        .into_iter()
        .collect();
    let mut add = |value: &Value| {
        if let Some(handle) = value.as_str().and_then(|v| v.strip_prefix("ep:")) {
            refs.push(handle.to_owned());
        }
    };
    for cap in view["caps"]["caps"].as_array().into_iter().flatten() {
        add(&cap["by"]);
        for entry in cap["sels"].as_array().into_iter().flatten() {
            add(&entry["via"]);
        }
    }
    for list in view["caps"]["allow"]
        .as_object()
        .into_iter()
        .flat_map(|m| m.values())
    {
        for entry in list.as_array().into_iter().flatten() {
            add(&entry["via"]);
        }
    }
    refs
}

/// `views` with every view after the views of the same list it names, where no cycle prevents it, so a part never names a row a later part brings
fn referenced_first(views: Vec<Value>) -> Vec<Value> {
    let handle = |view: &Value| {
        let address = view["address"].as_str().unwrap_or_default();
        address.rsplit('/').next().unwrap_or_default().to_owned()
    };
    let by_handle: HashMap<String, usize> = views
        .iter()
        .enumerate()
        .map(|(i, view)| (handle(view), i))
        .collect();
    let mut placed = vec![false; views.len()];
    let mut open = vec![false; views.len()];
    let mut order = Vec::with_capacity(views.len());
    for root in 0..views.len() {
        if placed[root] {
            continue;
        }
        let mut stack = vec![(root, refs_of(&views[root]))];
        open[root] = true;
        while let Some((at, refs)) = stack.last_mut() {
            let at = *at;
            if let Some(next) = refs.pop() {
                if let Some(&i) = by_handle.get(&next)
                    && !placed[i]
                    && !open[i]
                {
                    open[i] = true;
                    stack.push((i, refs_of(&views[i])));
                }
                continue;
            }
            stack.pop();
            open[at] = false;
            placed[at] = true;
            order.push(at);
        }
    }
    let mut slots: Vec<Option<Value>> = views.into_iter().map(Some).collect();
    order.into_iter().filter_map(|i| slots[i].take()).collect()
}

/// the frames a full mirror goes out in, each within the hub's frame; several share a sync and only the first keeps `full`, and each view
/// comes after the views it names
pub fn mirror_frames(views: Vec<Value>, sync_id: &str) -> Result<Vec<Value>, RpcError> {
    let frames = mirror_parts(views.clone(), sync_id)?;
    if frames.len() == 1 {
        return Ok(frames);
    }
    mirror_parts(referenced_first(views), sync_id)
}

fn mirror_parts(views: Vec<Value>, sync_id: &str) -> Result<Vec<Value>, RpcError> {
    let mut frames: Vec<Vec<Value>> = vec![Vec::new()];
    let mut bytes = 0;
    for view in views {
        let size = view.to_string().len() + 1;
        if size > MIRROR_FRAME_BYTES {
            return Err(RpcError::new(
                ErrorCode::TooLarge,
                format!(
                    "{} mirrors {size} bytes, over the hub's {MIRROR_FRAME_BYTES} byte frame",
                    view["address"].as_str().unwrap_or("")
                ),
            ));
        }
        if frames.last().is_some_and(|last| {
            !last.is_empty()
                && (last.len() >= super::rows::PART_VIEWS || bytes + size > MIRROR_FRAME_BYTES)
        }) {
            frames.push(Vec::new());
            bytes = 0;
        }
        if let Some(last) = frames.last_mut() {
            last.push(view);
        }
        bytes += size;
    }
    if frames.len() == 1 {
        return Ok(vec![
            json!({"endpoints": frames.pop().unwrap_or_default(), "full": true}),
        ]);
    }
    let parts = frames.len();
    Ok(frames
        .into_iter()
        .enumerate()
        .map(|(i, endpoints)| json!({"endpoints": endpoints, "full": i == 0, "sync": {"id": sync_id, "part": i + 1, "parts": parts}}))
        .collect())
}

fn fingerprint(view: &Value) -> String {
    let mut view = view.clone();
    if let Some(map) = view.as_object_mut() {
        map.remove("last_seen");
        map.remove("active_at");
    }
    view.to_string()
}

struct Failure {
    error: RpcError,
    hub: bool,
}

impl Failure {
    fn link(message: impl Into<String>) -> Self {
        Self {
            error: RpcError::new(ErrorCode::Unavailable, message),
            hub: false,
        }
    }
    fn code(&self) -> Option<ErrorCode> {
        refusal_code(&self.error)
    }
}

fn hub_error(error: &Value) -> RpcError {
    let message = error["message"]
        .as_str()
        .unwrap_or("the hub refused")
        .to_owned();
    let code = error["data"]["code"]
        .as_str()
        .and_then(|c| c.parse::<ErrorCode>().ok())
        .unwrap_or(ErrorCode::Unavailable);
    let mut out = RpcError::new(code, message);
    if let Some(data) = out.data.as_mut() {
        if let Some(retry) = error["data"].get("retry_after") {
            data.extra.insert("retry_after".into(), retry.clone());
        }
        for key in ["op", "version"] {
            if let Some(value) = error["data"].get(key).filter(|v| v.is_u64()) {
                data.extra.insert(key.into(), value.clone());
            }
        }
    }
    out
}

fn retry_after(error: &RpcError) -> Option<f64> {
    error.data.as_ref()?.extra.get("retry_after")?.as_f64()
}

enum Command {
    Changed(String),
    Resync,
    Renamed(String, String),
    Activity(String, Value),
    Local(LocalDelivery),
    FlushLocal,
}

enum Inbound {
    Endpoints(Map<String, Value>),
    Fleet(Map<String, Value>),
    /// the hub asks this machine to start a side chat of one of its endpoints (SPEC 21.10)
    ObjChat(Map<String, Value>),
    /// a hub chat that ended: its launcher stops
    ObjChatEnd(Map<String, Value>),
}

/// a frame's place in a list sent in several frames (`part` of `parts` under one `id`), None for a list of one frame
fn sync_part(value: Option<&Value>) -> Result<Option<(String, u64, u64)>, RpcError> {
    let Some(value) = value.filter(|v| !v.is_null()) else {
        return Ok(None);
    };
    let id = value["id"].as_str().unwrap_or_default();
    let part = value["part"].as_u64().unwrap_or(0);
    let parts = value["parts"].as_u64().unwrap_or(0);
    if id.is_empty()
        || id.encode_utf16().count() > 64
        || parts == 0
        || parts > super::rows::SYNC_PARTS
        || part == 0
        || part > parts
    {
        return Err(RpcError::invalid_params(
            "sync is { id, part, parts } of a full mirror in several frames",
        ));
    }
    Ok(Some((id.to_owned(), part, parts)))
}

struct OpenSync {
    id: String,
    parts: u64,
    next: u64,
    seen: HashSet<String>,
}

/// where this bridge is in the other machines' lists the hub sends in parts, one open list per machine
#[derive(Default)]
struct Syncs {
    open: HashMap<String, OpenSync>,
    /// the last 256 `(machine, id)` whose parts came out of order: their later parts, a new part 1 too, apply as deltas
    broken: std::collections::VecDeque<(String, String)>,
}

impl Syncs {
    /// one part of `machine`'s list: each applies as a delta, and the last, when every part came in order, marks offline what the list left out
    async fn apply(
        &mut self,
        core: &mut Core,
        machine: &str,
        endpoints: &Value,
        (id, part, parts): (String, u64, u64),
    ) -> Result<(), RpcError> {
        let broken = self.broken.iter().any(|(m, i)| m == machine && *i == id);
        if part == 1 && !broken && self.open.get(machine).is_none_or(|s| s.id != id) {
            self.open.insert(
                machine.to_owned(),
                OpenSync {
                    id: id.clone(),
                    parts,
                    next: 1,
                    seen: HashSet::new(),
                },
            );
        }
        let intact = self
            .open
            .get(machine)
            .is_some_and(|s| s.id == id && s.parts == parts && s.next == part);
        let closing = intact && part == parts;
        let seen = if intact {
            self.open.get(machine).map(|s| s.seen.clone())
        } else {
            Some(HashSet::new())
        };
        let listed = core.mirror_part(machine, endpoints, closing, seen).await?;
        if intact && !closing {
            if let Some(open) = self.open.get_mut(machine) {
                open.next += 1;
                open.seen = listed;
            }
        } else {
            self.open.remove(machine);
        }
        if !intact && !broken {
            if self.broken.len() >= 256 {
                self.broken.pop_front();
            }
            self.broken.push_back((machine.to_owned(), id));
        }
        Ok(())
    }
}

struct Link {
    writer: Option<mpsc::UnboundedSender<Message>>,
    hang_up: Option<Arc<Notify>>,
    generation: u64,
    connected: bool,
    ready: bool,
    /// the hub turned this bridge away: it tries again every `parked`, keeping that state message until it links
    parked: bool,
    /// replaced by a newer bridge: its hellos say `yield`, so they bind only while no other bridge holds the machine
    yielding: bool,
    /// a relink came while an attempt was under way: once it ends, the next one starts at once
    relinked: bool,
    shut_down: bool,
    last_error: Option<String>,
    since: String,
    attempt: u32,
    revoked_reason: Option<String>,
    handshake_error: Option<(String, bool)>,
    token: Option<String>,
    credential_error: Option<String>,
    known: HashSet<String>,
    sent: HashMap<String, String>,
    inflight: BTreeSet<i64>,
    acked_max: i64,
    local_queue: Vec<Value>,
    local_armed: bool,
    updating: Option<Updating>,
    /// the last rollout notification and the socket generation it came on
    told: Option<(u64, RolloutNotice)>,
    /// the reason to give a drop that a status read then finds is not a rollout
    recheck: Option<String>,
    /// the outbox is being sent: forwards join it, so they cannot overtake it
    pub(crate) flushing: bool,
    /// the hub serves global topics
    topics: bool,
    /// the hub serves objectives
    objectives: bool,
}

/// removes a request's waiter however its wait ends, also when the caller drops it
struct Waiting<'a> {
    bridge: &'a Bridge,
    id: u64,
}

impl Drop for Waiting<'_> {
    fn drop(&mut self) {
        self.bridge.forget(self.id);
    }
}

pub struct Bridge {
    pub config: BridgeConfig,
    link: StdMutex<Link>,
    pending: StdMutex<HashMap<u64, oneshot::Sender<Result<Value, Failure>>>>,
    next_id: AtomicU64,
    commands: mpsc::UnboundedSender<Command>,
    receiver: StdMutex<Option<mpsc::UnboundedReceiver<Command>>>,
    up: watch::Sender<bool>,
    kick: Notify,
}

impl Bridge {
    /// a bridge for `core`, linked once [`Bridge::spawn`] runs it
    pub fn attach(config: BridgeConfig, core: &mut Core) -> Arc<Self> {
        let (commands, receiver) = mpsc::unbounded_channel();
        let last_error = match &config.token {
            Some(_) => None,
            None => Some(
                config
                    .token_error
                    .clone()
                    .unwrap_or_else(|| "no hub credential; the broker runs local-only".into()),
            ),
        };
        let bridge = Arc::new(Self {
            link: StdMutex::new(Link {
                writer: None,
                hang_up: None,
                generation: 0,
                connected: false,
                ready: false,
                parked: false,
                yielding: false,
                relinked: false,
                shut_down: false,
                last_error,
                since: timestamp(now_ms()).unwrap_or_default(),
                attempt: 0,
                revoked_reason: None,
                handshake_error: None,
                token: config.token.clone(),
                credential_error: None,
                known: HashSet::new(),
                sent: HashMap::new(),
                inflight: BTreeSet::new(),
                acked_max: 0,
                local_queue: Vec::new(),
                local_armed: false,
                updating: None,
                told: None,
                recheck: None,
                flushing: false,
                topics: false,
                objectives: false,
            }),
            config,
            pending: StdMutex::new(HashMap::new()),
            next_id: AtomicU64::new(1),
            commands,
            receiver: StdMutex::new(Some(receiver)),
            up: watch::channel(false).0,
            kick: Notify::new(),
        });
        core.federation.machine = Some(bridge.config.machine.clone());
        core.federation.bridge = Some(bridge.clone());
        bridge
    }

    fn link(&self) -> std::sync::MutexGuard<'_, Link> {
        self.link
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub fn connected(&self) -> bool {
        self.link().connected
    }

    fn ready(&self) -> bool {
        self.link().ready
    }

    fn set_state(&self, up: bool, error: Option<String>) {
        let mut link = self.link();
        self.apply_state(&mut link, up, error);
    }

    /// sets the link's state under its lock, logging only a change
    fn apply_state(&self, link: &mut Link, up: bool, error: Option<String>) {
        if up != link.connected || error != link.last_error {
            link.since = timestamp(now_ms()).unwrap_or_default();
            if up {
                log(&format!(
                    "relay bridge: linked to {} as machine {}",
                    self.config.url, self.config.machine
                ));
            } else {
                log(&format!(
                    "relay bridge: not linked to the hub: {}",
                    error.as_deref().unwrap_or("stopped")
                ));
            }
        }
        link.connected = up;
        link.last_error = error;
        self.up.send_replace(up);
    }

    /// an attempt failed; a parked link keeps the refusal that parked it as its state
    fn down(&self, message: String, park: bool) {
        let mut link = self.link();
        if link.parked {
            return;
        }
        link.parked = park;
        self.apply_state(&mut link, false, Some(message));
    }

    pub fn unavailable(&self) -> RpcError {
        let last = self.link().last_error.clone();
        let mut error = RpcError::new(
            ErrorCode::Unavailable,
            format!(
                "the hub is not connected{}; try again",
                last.map(|l| format!(" ({l})")).unwrap_or_default()
            ),
        );
        if let Some(data) = error.data.as_mut() {
            data.extra.insert("retry_after".into(), json!(5));
        }
        error
    }

    pub fn status(&self) -> Value {
        let link = self.link();
        let state = if link.connected {
            "linked"
        } else if link.updating.is_some() {
            "updating"
        } else if link.parked {
            "parked"
        } else {
            "connecting"
        };
        let rollout = link.updating.as_ref().map_or(
            Value::Null,
            |u| json!({"id": u.notice.id, "since": u.since}),
        );
        json!({"enabled": true, "machine": self.config.machine, "account": super::account(), "url": self.config.url, "connected": link.connected, "state": state, "rollout": rollout, "last_error": link.last_error, "since": link.since})
    }

    /// whether the hub is updating, so a forward goes to the outbox
    pub fn updating(&self) -> bool {
        let link = self.link();
        !link.connected && link.updating.is_some()
    }

    /// where a forward goes, read at one instant: the outbox while the hub is updating or the outbox is being sent, else the hub or nowhere
    pub fn forward_mode(&self) -> ForwardMode {
        let link = self.link();
        if link.flushing || (!link.connected && link.updating.is_some()) {
            ForwardMode::Keep
        } else if link.connected {
            ForwardMode::Send
        } else {
            ForwardMode::Down
        }
    }

    /// the hub said it is updating: the bridge waits on `notice`, logging the change once
    fn enter_updating(&self, notice: RolloutNotice) {
        let mut link = self.link();
        if link.shut_down {
            return;
        }
        let fresh = link
            .updating
            .as_ref()
            .is_none_or(|u| u.notice.id != notice.id);
        let since = match (&link.updating, fresh) {
            (Some(u), false) => u.since.clone(),
            _ => timestamp(now_ms()).unwrap_or_default(),
        };
        let until = tokio::time::Instant::now() + Duration::from_secs_f64(notice.wait_s);
        if fresh {
            link.since = since.clone();
            log(&format!(
                "relay bridge: hub updating (rollout {}), reconnecting when it's done",
                if notice.id.is_empty() {
                    "unnamed"
                } else {
                    &notice.id
                }
            ));
        }
        link.updating = Some(Updating {
            notice,
            since,
            until,
        });
        link.connected = false;
        link.last_error = None;
        drop(link);
        self.up.send_replace(false);
    }

    /// the rollout status at the hub's origin
    pub async fn read_status(&self) -> StatusRead {
        let Ok(url) = reqwest::Url::parse(&self.config.url).and_then(|u| u.join(ROLLOUT_PATH))
        else {
            return StatusRead::Failed;
        };
        let Ok(client) = reqwest::Client::builder().timeout(STATUS_TIMEOUT).build() else {
            return StatusRead::Failed;
        };
        let Ok(response) = client.get(url).send().await else {
            return StatusRead::Failed;
        };
        if response.status() == reqwest::StatusCode::NOT_FOUND {
            return StatusRead::Gone;
        }
        if !response.status().is_success() {
            return StatusRead::Failed;
        }
        match response.json::<Value>().await {
            Ok(body) => rollout_status(&body).map_or(StatusRead::Failed, StatusRead::Status),
            Err(_) => StatusRead::Failed,
        }
    }

    /// after a drop that may be a rollout: one status read decides between waiting and the backoff
    async fn recheck(&self, fallback: String) {
        if let StatusRead::Status(status) = self.read_status().await
            && status.state == RolloutState::Updating
            && !self.link().parked
        {
            self.enter_updating(status.notice);
            return;
        }
        self.link().updating = None;
        self.down(fallback, false);
    }

    /// waits out an update: reads the status every `poll_s` until it is done, the wait ends or a relink; then the spread
    async fn wait_rollout(&self) {
        loop {
            let Some(waiting) = self.link().updating.clone() else {
                return;
            };
            if tokio::time::Instant::now() >= waiting.until {
                break;
            }
            let poll = Duration::from_secs_f64(waiting.notice.poll_s)
                .min(waiting.until - tokio::time::Instant::now());
            tokio::select! {
                _ = tokio::time::sleep(poll) => {}
                _ = self.kick.notified() => return,
            }
            let done = match self.read_status().await {
                StatusRead::Gone => true,
                StatusRead::Failed => false,
                StatusRead::Status(status) => {
                    if status.state != RolloutState::Updating {
                        true
                    } else if waiting.notice.id.is_empty() {
                        if let Some(u) = self.link().updating.as_mut() {
                            u.notice.id = status.notice.id;
                        }
                        false
                    } else {
                        status.notice.id != waiting.notice.id
                    }
                }
            };
            if done {
                break;
            }
        }
        let spread = self
            .link()
            .updating
            .as_ref()
            .map_or(0.0, |u| u.notice.jitter_s);
        tokio::select! {
            _ = tokio::time::sleep(jitter(spread, rand::random())) => {}
            _ = self.kick.notified() => {}
        }
        self.link().attempt = 0;
    }

    /// reads the credential again and reconnects now, also after the hub revoked or replaced this bridge
    pub fn relink(&self) {
        let mut link = self.link();
        if link.shut_down {
            return;
        }
        link.parked = false;
        link.yielding = false;
        link.attempt = 0;
        link.updating = None;
        let open = link.writer.is_some();
        if open && !link.connected {
            link.relinked = true;
        }
        drop(link);
        if !open {
            self.kick.notify_one();
        }
    }

    pub fn stop(&self) {
        let writer = {
            let mut link = self.link();
            link.shut_down = true;
            link.local_queue.clear();
            link.connected = false;
            link.ready = false;
            link.writer.take()
        };
        self.up.send_replace(false);
        self.reject_pending("the bridge stopped");
        if let Some(writer) = writer {
            let _ = writer.send(Message::Close(Some(CloseFrame {
                code: CloseCode::Normal,
                reason: "the broker stopped".into(),
            })));
        }
        self.kick.notify_one();
    }

    fn reject_pending(&self, why: &str) {
        let waiters: Vec<_> = self
            .pending
            .lock()
            .map(|mut pending| pending.drain().map(|(_, tx)| tx).collect())
            .unwrap_or_default();
        for tx in waiters {
            let _ = tx.send(Err(Failure::link(why)));
        }
    }

    async fn request(&self, method: &str, params: Value) -> Result<Value, Failure> {
        self.request_until(method, params, None, Duration::ZERO)
            .await
    }

    /// a request whose wait for the answer also ends at `deadline`; a full [`REPLY_TIMEOUT`] past `wait` without one hangs up
    /// the socket
    async fn request_until(
        &self,
        method: &str,
        params: Value,
        deadline: Option<tokio::time::Instant>,
        wait: Duration,
    ) -> Result<Value, Failure> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        let generation = {
            let link = self.link();
            let Some(writer) = link.writer.clone() else {
                return Err(Failure::link("the hub is not connected"));
            };
            let generation = link.generation;
            drop(link);
            if let Ok(mut pending) = self.pending.lock() {
                pending.insert(id, tx);
            }
            let frame = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
            if let Err(error) = writer.send(Message::text(frame.to_string())) {
                if let Ok(mut pending) = self.pending.lock() {
                    pending.remove(&id);
                }
                return Err(Failure::link(format!(
                    "the hub connection failed ({error})"
                )));
            }
            generation
        };
        let _waiting = Waiting { bridge: self, id };
        let full = tokio::time::Instant::now() + REPLY_TIMEOUT + wait;
        let until = deadline.map_or(full, |deadline| deadline.min(full));
        match tokio::time::timeout_at(until, rx).await {
            Ok(reply) => reply.unwrap_or_else(|_| Err(Failure::link("the hub connection closed"))),
            Err(_) if until < full => Err(Failure::link(format!(
                "the hub did not answer {method} in time"
            ))),
            Err(_) => {
                self.hang_up(generation);
                Err(Failure::link(format!(
                    "the hub did not answer {method} within {} s",
                    (REPLY_TIMEOUT + wait).as_secs()
                )))
            }
        }
    }

    fn forget(&self, id: u64) {
        if let Ok(mut pending) = self.pending.lock() {
            pending.remove(&id);
        }
    }

    /// drops the hub socket of `generation`, which stopped answering, so the link connects again
    fn hang_up(&self, generation: u64) {
        let link = self.link();
        if link.generation == generation
            && let Some(hang_up) = &link.hang_up
        {
            hang_up.notify_one();
        }
    }

    fn fire_and_forget(self: &Arc<Self>, method: &'static str, params: Value) {
        let bridge = self.clone();
        tokio::spawn(async move {
            if let Err(failure) = bridge.request(method, params).await
                && failure.code() != Some(ErrorCode::Unavailable)
            {
                log(&format!(
                    "relay bridge: {method} failed: {}",
                    failure.error.message
                ));
            }
        });
    }

    fn command(&self, command: Command) {
        let _ = self.commands.send(command);
    }

    pub fn changed(&self, endpoint: &str) {
        self.command(Command::Changed(endpoint.to_owned()));
    }

    pub fn resync(&self) {
        self.command(Command::Resync);
    }

    pub fn renamed(&self, endpoint: &str, was: &str) {
        self.command(Command::Renamed(endpoint.to_owned(), was.to_owned()));
    }

    pub fn activity(&self, endpoint: &str, row: &Value) {
        self.command(Command::Activity(endpoint.to_owned(), row.clone()));
    }

    pub fn local(&self, event: LocalDelivery) {
        if self.config.mirror_local {
            self.command(Command::Local(event));
        }
    }

    /// a forward to the hub; a hub that is briefly unavailable is tried again with backoff within forwardWaitMs
    pub async fn forward_request(&self, request: Value) -> Result<Value, RpcError> {
        let deadline = tokio::time::Instant::now() + self.config.forward_wait;
        let mut tries = 0;
        loop {
            match self
                .request_until("forward", request.clone(), Some(deadline), Duration::ZERO)
                .await
            {
                Ok(result) => return Ok(result),
                Err(failure) if failure.code() != Some(ErrorCode::Unavailable) => {
                    return Err(failure.error);
                }
                Err(failure) if failure.hub => {
                    let base = backoff(
                        self.config.backoff_min,
                        self.config.backoff_max,
                        tries,
                        rand::random(),
                    );
                    tries += 1;
                    let wait = base.max(Duration::from_secs_f64(
                        retry_after(&failure.error).unwrap_or(0.0),
                    ));
                    if tokio::time::Instant::now() + wait >= deadline {
                        return Err(failure.error);
                    }
                    tokio::time::sleep(wait).await;
                }
                Err(_) => return Err(self.unavailable()),
            }
        }
    }

    /// whether the hub serves global topics
    pub fn topics(&self) -> bool {
        self.link().topics
    }

    /// whether the hub serves objectives
    pub fn objectives(&self) -> bool {
        self.link().objectives
    }

    /// an `obj_*` call on the org's spaces; never call it holding the core
    pub async fn obj_forward(&self, request: Value) -> Result<Value, RpcError> {
        let wait = forward_wait(&request["params"]["wait_s"]);
        self.request_until("obj_forward", request, None, wait)
            .await
            .map_err(|f| f.error)
    }

    /// waits until the outbox, which a topic call must not overtake, is sent; never call it holding the core
    pub async fn outbox_flushed(&self) -> Result<(), RpcError> {
        loop {
            let (connected, flushing) = {
                let link = self.link();
                (link.connected, link.flushing)
            };
            if !connected {
                return Err(self.unavailable());
            }
            if !flushing {
                return Ok(());
            }
            tokio::time::sleep(FLUSH_POLL).await;
        }
    }

    /// a method on a global topic; never call it holding the core
    pub async fn topic_forward(&self, request: Value) -> Result<Value, RpcError> {
        self.request("topic_forward", request)
            .await
            .map_err(|f| f.error)
    }

    /// sets or clears the URL the hub calls to wake this machine
    pub async fn machine_wake(&self, params: Value) -> Result<Value, RpcError> {
        if !self.connected() {
            return Err(self.unavailable());
        }
        self.request("machine_wake", params)
            .await
            .map_err(|f| f.error)
    }

    /// the deltas of these endpoints for [`Bridge::push_mirror`], read while the caller holds the core
    pub async fn mirror_views(&self, core: &Core, ids: Vec<String>) -> Vec<Value> {
        if !self.ready() {
            return Vec::new();
        }
        let Ok(world) = core.world().await else {
            return Vec::new();
        };
        let now = now_ms();
        let mut views = Vec::new();
        for id in ids {
            let Ok(Some(row)) = core.by_id(&id).await else {
                continue;
            };
            if !core.mirrored(&self.config.mirror, &row) {
                continue;
            }
            let Ok(view) = core.view(&row).await else {
                continue;
            };
            let Ok(mut out) = core.outward(&world, &row, &view, self.config.redact).await else {
                continue;
            };
            let handle = handle_in(view["address"].as_str().unwrap_or("")).to_owned();
            let mut link = self.link();
            if reachable(&view, now) {
                link.known.insert(handle);
            } else if link.known.remove(&handle) {
                retire(&mut out);
            } else {
                continue;
            }
            link.sent.insert(id, fingerprint(&out));
            drop(link);
            views.push(out);
        }
        views
    }

    /// sends deltas from [`Bridge::mirror_views`]: true once the hub took them within the barrier; never call it holding the core
    pub async fn push_mirror(&self, views: Vec<Value>) -> bool {
        if views.is_empty() {
            return false;
        }
        let pushed = async {
            for batch in views.chunks(MIRROR_NOW_BATCH) {
                if self
                    .request("mirror", json!({"endpoints": batch, "full": false}))
                    .await
                    .is_err()
                {
                    return false;
                }
            }
            true
        };
        tokio::time::timeout(MIRROR_BARRIER, pushed)
            .await
            .unwrap_or(false)
    }

    /// the lowest seq a fresh subscribe must replay from: every delivery at or below it was acked
    fn cursor(&self) -> i64 {
        let link = self.link();
        link.inflight
            .first()
            .map_or(link.acked_max, |first| first - 1)
    }

    fn settle(&self, seq: i64) {
        let mut link = self.link();
        link.inflight.remove(&seq);
        link.acked_max = link.acked_max.max(seq);
    }

    /// runs the link until the broker stops it
    pub fn spawn(self: &Arc<Self>, core: SharedCore) {
        let Some(receiver) = self.receiver.lock().ok().and_then(|mut r| r.take()) else {
            return;
        };
        tokio::spawn(self.clone().commands(core.clone(), receiver));
        tokio::spawn(self.clone().run(core));
    }

    async fn run(self: Arc<Self>, core: SharedCore) {
        let (inbound_tx, inbound_rx) = mpsc::unbounded_channel();
        let (deliveries_tx, deliveries_rx) = mpsc::unbounded_channel();
        tokio::spawn(self.clone().inbound(core.clone(), inbound_rx));
        tokio::spawn(self.clone().deliveries(core.clone(), deliveries_rx));
        loop {
            let (shut_down, token) = {
                let link = self.link();
                (link.shut_down, link.token.clone())
            };
            if shut_down {
                return;
            }
            if token.is_none() {
                self.kick.notified().await;
                self.reread_credential();
                let missing = {
                    let link = self.link();
                    link.token.is_none() && !link.shut_down
                };
                if missing {
                    self.set_state(false, Some("no hub credential; log in again".into()));
                }
                continue;
            }
            self.connect(
                &core,
                token.unwrap_or_default(),
                &inbound_tx,
                &deliveries_tx,
            )
            .await;
            let again = {
                let mut link = self.link();
                let again = std::mem::take(&mut link.relinked);
                if again {
                    link.parked = false;
                    link.yielding = false;
                    link.attempt = 0;
                    link.updating = None;
                    link.recheck = None;
                }
                again
            };
            if again {
                self.reread_credential();
                continue;
            }
            let fallback = self.link().recheck.take();
            if let Some(fallback) = fallback {
                self.recheck(fallback).await;
            }
            if self.link().updating.is_some() {
                self.wait_rollout().await;
                self.reread_credential();
                continue;
            }
            let (parked, attempt) = {
                let mut link = self.link();
                let attempt = link.attempt;
                link.attempt += 1;
                (link.parked, attempt)
            };
            let wait = if parked {
                self.config.parked
            } else {
                backoff(
                    self.config.backoff_min,
                    self.config.backoff_max,
                    attempt,
                    rand::random(),
                )
            };
            tokio::select! {
                _ = tokio::time::sleep(wait) => {}
                _ = self.kick.notified() => {}
            }
            self.reread_credential();
        }
    }

    fn reread_credential(&self) {
        if self.link().shut_down || self.config.env.is_empty() {
            return;
        }
        match self.config.credential() {
            Ok(token) => {
                let mut link = self.link();
                link.credential_error = None;
                if token.is_some() {
                    link.token = token;
                }
            }
            Err(error) => {
                let repeated = self
                    .link()
                    .credential_error
                    .replace(error.clone())
                    .as_deref()
                    == Some(error.as_str());
                if !repeated {
                    log(&format!(
                        "relay bridge: the credential could not be read again: {error}"
                    ));
                }
            }
        }
    }

    async fn connect(
        self: &Arc<Self>,
        core: &SharedCore,
        token: String,
        inbound: &mpsc::UnboundedSender<Inbound>,
        deliveries: &mpsc::UnboundedSender<(i64, Value, Value)>,
    ) {
        let request = relay_socket_url(&self.config.url).and_then(|url| {
            let mut request = url.into_client_request().map_err(|e| e.to_string())?;
            let header = format!("Bearer {token}")
                .parse()
                .map_err(|_| "the credential is not a valid header".to_owned())?;
            request.headers_mut().insert("Authorization", header);
            Ok(request)
        });
        let request = match request {
            Ok(request) => request,
            Err(error) => {
                self.down(format!("cannot open the hub socket ({error})"), false);
                return;
            }
        };
        let socket = match tokio::time::timeout(
            CONNECT_TIMEOUT,
            tokio_tungstenite::connect_async_with_config(request, Some(hub_socket_config()), false),
        )
        .await
        {
            Ok(Ok((socket, _))) => socket,
            _ => {
                let message = format!("cannot connect to {} (1006)", self.config.url);
                let mut link = self.link();
                if link.updating.is_some() {
                    link.recheck = Some(message);
                    return;
                }
                drop(link);
                self.down(message, false);
                return;
            }
        };
        let (mut sink, mut stream) = socket.split();
        let (writer, mut outgoing) = mpsc::unbounded_channel::<Message>();
        let hang_up = Arc::new(Notify::new());
        let generation = {
            let mut link = self.link();
            link.writer = Some(writer);
            link.hang_up = Some(hang_up.clone());
            link.generation += 1;
            link.revoked_reason = None;
            link.handshake_error = None;
            link.generation
        };
        let sending = tokio::spawn(async move {
            while let Some(message) = outgoing.recv().await {
                let closing = matches!(message, Message::Close(_));
                if sink.send(message).await.is_err() || closing {
                    break;
                }
            }
        });
        tokio::spawn(self.clone().handshake(core.clone(), generation));
        let mut close: Option<(u16, String)> = None;
        loop {
            let message = tokio::select! {
                message = stream.next() => message,
                () = hang_up.notified() => {
                    close = Some((1006, "the hub stopped answering".into()));
                    break;
                }
            };
            let Some(message) = message else { break };
            match message {
                Ok(Message::Text(text)) => self.on_frame(text.as_str(), inbound, deliveries),
                Ok(Message::Close(frame)) => {
                    close = Some(frame.map_or((1005, String::new()), |f| {
                        (u16::from(f.code), f.reason.to_string())
                    }));
                }
                Ok(_) => {}
                Err(tokio_tungstenite::tungstenite::Error::Capacity(error)) => {
                    let why = format!(
                        "a frame from the hub is over this bridge's {HUB_MESSAGE_BYTES} byte limit ({error})"
                    );
                    log(&format!("relay bridge: {why}"));
                    close = Some((1009, why));
                    break;
                }
                Err(_) => break,
            }
        }
        sending.abort();
        let (was_up, revoked, handshake_error) = {
            let mut link = self.link();
            if link.generation == generation {
                link.writer = None;
                link.hang_up = None;
            }
            link.ready = false;
            link.flushing = false;
            let was_up = std::mem::replace(&mut link.connected, false);
            (
                was_up,
                link.revoked_reason.clone(),
                link.handshake_error.take(),
            )
        };
        self.up.send_replace(false);
        self.reject_pending("the hub connection closed");
        if self.link().shut_down {
            return;
        }
        let (code, reason) = close.unwrap_or((1006, String::new()));
        let told = {
            let mut link = self.link();
            link.told
                .take()
                .filter(|(at, _)| *at == generation)
                .map(|(_, notice)| notice)
        };
        if (told.is_some() || code == ROLLOUT_CLOSE) && !self.link().parked {
            self.enter_updating(told.unwrap_or_default());
            return;
        }
        let hung_up = reason == "the hub stopped answering";
        let why = if reason.is_empty() {
            code.to_string()
        } else {
            format!("{code} {reason}")
        };
        let (message, park) = match code {
            1008 => {
                let shown = revoked.unwrap_or_else(|| {
                    if reason.is_empty() {
                        "the hub closed the bridge".into()
                    } else {
                        reason.clone()
                    }
                });
                (format!("revoked or unauthorized: {shown}"), true)
            }
            4000 => {
                self.link().yielding = true;
                (
                    format!(
                        "replaced: {}",
                        if reason.is_empty() {
                            "another bridge connected for this machine"
                        } else {
                            &reason
                        }
                    ),
                    true,
                )
            }
            4001 => (
                format!("the credential expired, reconnecting ({why})"),
                false,
            ),
            _ => handshake_error.unwrap_or_else(|| {
                let message = if was_up {
                    format!("disconnected ({why})")
                } else {
                    format!("cannot connect to {} ({why})", self.config.url)
                };
                (message, false)
            }),
        };
        let terminal = park || matches!(code, 1008 | 4000 | 4001);
        let rollout_like = !terminal
            && (hung_up
                || (was_up && ABNORMAL_CLOSES.contains(&code))
                || self.link().updating.is_some());
        if rollout_like {
            self.link().recheck = Some(message);
            return;
        }
        if terminal {
            self.link().updating = None;
        }
        self.down(message, park);
    }

    fn on_frame(
        &self,
        text: &str,
        inbound: &mpsc::UnboundedSender<Inbound>,
        deliveries: &mpsc::UnboundedSender<(i64, Value, Value)>,
    ) {
        let Ok(frame) = serde_json::from_str::<Value>(text) else {
            log("relay bridge: the hub sent a frame that is not JSON");
            return;
        };
        if let Some(method) = frame["method"].as_str() {
            let params = frame["params"].as_object().cloned().unwrap_or_default();
            match method {
                "deliver" => {
                    let Some(seq) = params.get("seq").and_then(Value::as_i64) else {
                        return;
                    };
                    self.link().inflight.insert(seq);
                    let _ = deliveries.send((
                        seq,
                        params.get("endpoint").cloned().unwrap_or(Value::Null),
                        params.get("message").cloned().unwrap_or(Value::Null),
                    ));
                }
                "endpoints" => {
                    let _ = inbound.send(Inbound::Endpoints(params));
                }
                "fleet" => {
                    let _ = inbound.send(Inbound::Fleet(params));
                }
                "obj_chat" => {
                    let _ = inbound.send(Inbound::ObjChat(params));
                }
                "obj_chat_end" => {
                    let _ = inbound.send(Inbound::ObjChatEnd(params));
                }
                "revoked" => {
                    self.link().revoked_reason = params
                        .get("reason")
                        .and_then(Value::as_str)
                        .map(str::to_owned);
                }
                "rollout" => {
                    if let Some(notice) = rollout_notice(&Value::Object(params)) {
                        let mut link = self.link();
                        link.told = Some((link.generation, notice));
                    }
                }
                _ => {}
            }
            return;
        }
        let Some(id) = frame["id"].as_u64() else {
            return;
        };
        let Some(waiter) = self.pending.lock().ok().and_then(|mut p| p.remove(&id)) else {
            return;
        };
        let result = match frame.get("error") {
            Some(error) if !error.is_null() => Err(Failure {
                error: hub_error(error),
                hub: true,
            }),
            _ => Ok(frame.get("result").cloned().unwrap_or(Value::Null)),
        };
        let _ = waiter.send(result);
    }

    fn current(&self, generation: u64) -> bool {
        let link = self.link();
        link.generation == generation && link.writer.is_some()
    }

    async fn handshake(self: Arc<Self>, core: SharedCore, generation: u64) {
        let result = self.handshake_steps(&core, generation).await;
        let Err(failure) = result else {
            if self.current(generation) {
                tokio::spawn(self.clone().flush(core, generation));
            }
            return;
        };
        if !self.current(generation) {
            return;
        }
        let message = failure.error.message.clone();
        let error = match failure.code() {
            Some(ErrorCode::Unauthorized | ErrorCode::InvalidParams) => {
                (format!("the hub refused this bridge: {message}"), true)
            }
            Some(ErrorCode::TooLarge) => (
                format!("the hub refused this bridge for now, retrying: {message}"),
                false,
            ),
            _ => (format!("the handshake failed: {message}"), false),
        };
        let writer = {
            let mut link = self.link();
            link.handshake_error = Some(error);
            link.writer.clone()
        };
        if let Some(writer) = writer {
            let _ = writer.send(Message::Close(Some(CloseFrame {
                code: CloseCode::Normal,
                reason: "handshake failed".into(),
            })));
        }
    }

    async fn handshake_steps(&self, core: &SharedCore, generation: u64) -> Result<(), Failure> {
        let mut params = json!({"protocol": PROTOCOL, "machine": self.config.machine, "bridge": true, "parts": true, "topics": true, "objectives": true});
        if self.link().yielding {
            params["yield"] = json!(true);
        }
        let hello = self.request("hello", params).await?;
        let account = hello["account"].as_str().unwrap_or_default().to_owned();
        let others: Vec<String> = hello["others"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|v| v.as_str().map(str::to_owned))
            .collect();
        let frames = {
            let mut guard = core.lock().await;
            guard.federation.account = Some(account.clone());
            guard.federation.aliases = HashSet::from([account.clone()]);
            super::set_others(&account, others);
            {
                let mut link = self.link();
                link.ready = true;
                link.topics = hello["capabilities"]
                    .as_array()
                    .is_some_and(|caps| caps.iter().any(|c| c == "topics"));
                link.objectives = hello["capabilities"]
                    .as_array()
                    .is_some_and(|caps| caps.iter().any(|c| c == "objectives"));
                link.known.clear();
                link.sent.clear();
            }
            let follow: HashSet<String> = hello["follow"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|v| v.as_str().map(str::to_owned))
                .collect();
            self.apply_remote(&mut guard, &hello["endpoints"], true, &follow)
                .await;
            link_pending(&mut guard, false).await;
            self.full_mirror(&mut guard)
                .await
                .map_err(|error| Failure { error, hub: false })?
        };
        for frame in frames {
            self.request("mirror", frame).await?;
        }
        self.request("watch", json!({})).await?;
        self.request("subscribe", json!({"after": self.cursor()}))
            .await?;
        let mut link = self.link();
        if link.generation != generation || link.writer.is_none() {
            return Ok(());
        }
        link.attempt = 0;
        link.updating = None;
        link.flushing = true;
        link.parked = false;
        link.yielding = false;
        link.relinked = false;
        self.apply_state(&mut link, true, None);
        Ok(())
    }

    /// sends the outbox oldest first; a dropped link, or the hub turning one away for now, leaves the rest for later
    /// one per link: forwards join the outbox from the handshake until it is empty, so none overtakes it
    async fn flush(self: Arc<Self>, core: SharedCore, generation: u64) {
        loop {
            let item = {
                let mut guard = core.lock().await;
                if self.link().generation != generation {
                    return;
                }
                let item = guard.outbox_next(&self).await;
                self.link().flushing = item.is_some();
                item
            };
            let Some(item) = item else {
                return;
            };
            if self.link().generation != generation {
                return;
            }
            match self.request("forward", item.request.clone()).await {
                Ok(result) => {
                    if !core.lock().await.outbox_sent(&item, &result).await {
                        log(
                            "relay bridge: a sent message from the outbox was not recorded, kept to send again",
                        );
                        tokio::time::sleep(self.config.backoff_min * 2).await;
                    }
                }
                Err(failure)
                    if matches!(
                        failure.code(),
                        Some(ErrorCode::Unavailable | ErrorCode::RateLimited) | None
                    ) =>
                {
                    if !failure.hub {
                        let mut guard = core.lock().await;
                        guard.outbox_unsure(item.seq).await;
                        if self.link().generation == generation {
                            self.link().flushing = false;
                        }
                        return;
                    }
                    core.lock().await.outbox_unpin(item.seq).await;
                    let wait = retry_after(&failure.error)
                        .map_or(self.config.backoff_min * 2, Duration::from_secs_f64);
                    tokio::time::sleep(wait).await;
                }
                Err(failure) => {
                    let why = format!(
                        "{}: {}",
                        failure.code().map_or("unavailable", ErrorCode::as_str),
                        failure.error.message
                    );
                    core.lock().await.outbox_refused(&item, &why).await;
                }
            }
        }
    }

    /// the other machines' endpoints, grouped by machine; with `full`, a known machine the hub no longer lists was released
    async fn apply_remote(
        &self,
        core: &mut Core,
        views: &Value,
        full: bool,
        follow: &HashSet<String>,
    ) {
        let mut by_machine: Vec<(String, Vec<Value>)> = Vec::new();
        for view in views.as_array().into_iter().flatten() {
            let Some(machine) = view["machine"].as_str() else {
                continue;
            };
            if machine == self.config.machine {
                continue;
            }
            match by_machine.iter_mut().find(|(m, _)| m == machine) {
                Some((_, list)) => list.push(view.clone()),
                None => by_machine.push((machine.to_owned(), vec![view.clone()])),
            }
        }
        if full {
            let _ = core.drop_machine(&self.config.machine).await;
            let account = core.federation.account.clone();
            for machine in core.remote_machines().await.unwrap_or_default() {
                if Some(&machine) != account.as_ref()
                    && !follow.contains(&machine)
                    && !by_machine.iter().any(|(m, _)| *m == machine)
                {
                    let _ = core.drop_machine(&machine).await;
                }
            }
        }
        for (name, list) in by_machine {
            if let Err(error) = core.mirror(&name, &Value::Array(list), full).await {
                log(&format!(
                    "relay bridge: the endpoints of {name} were not applied: {}",
                    error.message
                ));
            }
        }
    }

    /// the full mirror: the reachable rows and their parents, plus what the hub may still show reachable so it learns otherwise
    async fn full_mirror(&self, core: &mut Core) -> Result<Vec<Value>, RpcError> {
        let world = core.world().await?;
        let rows: Vec<(Row, Value)> = core
            .local_rows(false)
            .await?
            .into_iter()
            .filter(|(row, _)| core.mirrored(&self.config.mirror, row))
            .collect();
        let mut local: HashMap<String, usize> = HashMap::new();
        for (i, (_, v)) in rows.iter().enumerate() {
            if let Some(address) = v["address"].as_str() {
                local.entry(address.to_owned()).or_insert(i);
            }
        }
        let now = now_ms();
        let mut all: Vec<(Row, Value)> = Vec::new();
        let mut walked: HashSet<String> = HashSet::new();
        for (_, view) in rows.iter().filter(|(_, view)| reachable(view, now)) {
            let mut at = view["parent"].as_str().map(str::to_owned);
            while let Some(address) = at.take() {
                if !walked.insert(address.clone()) {
                    break;
                }
                if let Some(&i) = local.get(&address) {
                    at = rows[i].1["parent"].as_str().map(str::to_owned);
                } else if let Some(found) = core
                    .local_row_at(&address)
                    .await?
                    .filter(|(row, _)| core.mirrored(&self.config.mirror, row))
                {
                    at = found.1["parent"].as_str().map(str::to_owned);
                    all.push(found);
                }
            }
        }
        let known = self.link().known.clone();
        let mut parents: HashMap<&str, usize> = HashMap::new();
        for (i, (_, v)) in all.iter().enumerate() {
            if let Some(address) = v["address"].as_str() {
                parents.entry(address).or_insert(i);
            }
        }
        let index = |address: &str| -> Option<(bool, usize)> {
            local
                .get(address)
                .map(|&i| (true, i))
                .or_else(|| parents.get(address).map(|&i| (false, i)))
        };
        let get = |(local, i): (bool, usize)| if local { &rows[i] } else { &all[i] };
        let mut kept: HashSet<(bool, usize)> = HashSet::new();
        let mut sent: Vec<(bool, usize)> = Vec::new();
        let mut queued: HashSet<(bool, usize)> = HashSet::new();
        for (i, (_, view)) in rows.iter().enumerate() {
            if !reachable(view, now) {
                if known.contains(handle_in(view["address"].as_str().unwrap_or("")))
                    && queued.insert((true, i))
                {
                    sent.push((true, i));
                }
                continue;
            }
            let mut at = Some((true, i));
            while let Some(key) = at {
                let key = match key {
                    (false, j) => {
                        index(all[j].1["address"].as_str().unwrap_or("")).unwrap_or((false, j))
                    }
                    other => other,
                };
                if !kept.insert(key) {
                    break;
                }
                if queued.insert(key) {
                    sent.push(key);
                }
                at = get(key).1["parent"].as_str().and_then(index);
            }
        }
        let mut known_now = HashSet::new();
        for key in &kept {
            known_now.insert(handle_in(get(*key).1["address"].as_str().unwrap_or("")).to_owned());
        }
        let listed: HashSet<&str> = rows
            .iter()
            .chain(all.iter())
            .filter_map(|(_, v)| v["address"].as_str().map(handle_in))
            .collect();
        let mut left: Vec<(Row, Value)> = Vec::new();
        for handle in known.iter().filter(|h| !listed.contains(h.as_str())) {
            if let Some(found) = core
                .local_row_at(&format!("local/{handle}"))
                .await?
                .filter(|(row, _)| core.mirrored(&self.config.mirror, row))
            {
                left.push(found);
            }
        }
        let known = known_now;
        let kept: HashSet<(bool, usize)> = kept.into_iter().collect();
        let mut views = Vec::new();
        let mut prints = HashMap::new();
        for (row, view) in &left {
            let mut out = core.outward(&world, row, view, self.config.redact).await?;
            retire(&mut out);
            prints.insert(
                text(row, "id").unwrap_or_default().to_owned(),
                fingerprint(&out),
            );
            views.push(out);
        }
        for key in sent {
            let (row, view) = get(key);
            let mut out = core.outward(&world, row, view, self.config.redact).await?;
            if !kept.contains(&key) || !reachable(view, now) {
                retire(&mut out);
            }
            prints.insert(
                text(row, "id").unwrap_or_default().to_owned(),
                fingerprint(&out),
            );
            views.push(out);
        }
        let frames = mirror_frames(views, &crate::messages::new_id("sync", now_ms()))?;
        let mut link = self.link();
        link.known = known;
        link.sent.extend(prints);
        Ok(frames)
    }

    /// a delta's rows for `id`, after the parents the hub may not have on this link; empty when no delta goes out
    async fn delta(&self, core: &Core, id: &str) -> Result<Vec<Value>, RpcError> {
        let Some(row) = core.by_id(id).await? else {
            return Ok(Vec::new());
        };
        if !core.mirrored(&self.config.mirror, &row) {
            return Ok(Vec::new());
        }
        let view = core.view(&row).await?;
        let handle = handle_in(view["address"].as_str().unwrap_or("")).to_owned();
        let now = now_ms();
        let reach = reachable(&view, now);
        {
            let mut link = self.link();
            if reach {
                link.known.insert(handle);
            } else if !link.known.remove(&handle) {
                return Ok(Vec::new());
            }
        }
        let world = core.world().await?;
        let mut chain = vec![(row, view)];
        let parent = chain[0].1["parent"]
            .as_str()
            .map(str::to_owned)
            .filter(|parent| reach && !self.link().known.contains(handle_in(parent)));
        if let Some(parent) = parent {
            let mut at = Some(parent);
            while let Some(address) = at {
                let Some((row, view)) = core
                    .local_row_at(&address)
                    .await?
                    .filter(|(r, _)| core.mirrored(&self.config.mirror, r))
                else {
                    break;
                };
                let handle = handle_in(&address).to_owned();
                if chain.iter().any(|(_, v)| v["address"] == address.as_str())
                    || self.link().known.contains(&handle)
                {
                    break;
                }
                self.link().known.insert(handle);
                at = view["parent"].as_str().map(str::to_owned);
                chain.insert(0, (row, view));
            }
        }
        let mut out = Vec::new();
        for (row, view) in &chain {
            let mut wire = core.outward(&world, row, view, self.config.redact).await?;
            if !reachable(view, now) {
                retire(&mut wire);
            }
            self.link().sent.insert(
                text(row, "id").unwrap_or_default().to_owned(),
                fingerprint(&wire),
            );
            out.push(wire);
        }
        Ok(out)
    }

    async fn commands(
        self: Arc<Self>,
        core: SharedCore,
        mut receiver: mpsc::UnboundedReceiver<Command>,
    ) {
        let mut tick = tokio::time::interval(RECONCILE_EVERY);
        loop {
            let command = tokio::select! {
                command = receiver.recv() => match command { Some(c) => c, None => return },
                _ = tick.tick() => {
                    self.reconcile(&core).await;
                    continue;
                }
            };
            if self.link().shut_down {
                return;
            }
            if !self.ready() && !matches!(command, Command::FlushLocal) {
                continue;
            }
            match command {
                Command::Changed(id) => {
                    let guard = core.lock().await;
                    match self.delta(&guard, &id).await {
                        Ok(rows) if !rows.is_empty() => self
                            .fire_and_forget("mirror", json!({"endpoints": rows, "full": false})),
                        Ok(_) => {}
                        Err(error) => {
                            log(&format!("relay bridge: mirror failed: {}", error.message))
                        }
                    }
                }
                Command::Resync => {
                    let mut guard = core.lock().await;
                    match self.full_mirror(&mut guard).await {
                        Ok(frames) => {
                            for frame in frames {
                                self.fire_and_forget("mirror", frame);
                            }
                        }
                        Err(error) => {
                            log(&format!("relay bridge: mirror failed: {}", error.message))
                        }
                    }
                }
                Command::Renamed(id, was) => {
                    let guard = core.lock().await;
                    let Ok(Some(row)) = guard.by_id(&id).await else {
                        continue;
                    };
                    if !guard.mirrored(&self.config.mirror, &row) {
                        drop(guard);
                        self.resync();
                        continue;
                    }
                    let (Ok(view), Ok(world)) = (guard.view(&row).await, guard.world().await)
                    else {
                        continue;
                    };
                    let Ok(mut out) = guard.outward(&world, &row, &view, self.config.redact).await
                    else {
                        continue;
                    };
                    {
                        let mut link = self.link();
                        link.known.remove(&was);
                        link.known
                            .insert(handle_in(view["address"].as_str().unwrap_or("")).to_owned());
                        link.sent.insert(id, fingerprint(&out));
                    }
                    out["was"] = json!(was);
                    self.fire_and_forget("mirror", json!({"endpoints": [out], "full": false}));
                }
                Command::Activity(id, row) => {
                    let guard = core.lock().await;
                    let Ok(Some(endpoint)) = guard.by_id(&id).await else {
                        continue;
                    };
                    if !guard.mirrored(&self.config.mirror, &endpoint) {
                        continue;
                    }
                    let handle = if text(&endpoint, "kind") == Some("human") {
                        ""
                    } else {
                        text(&endpoint, "handle").unwrap_or("")
                    };
                    let mut event = json!({"from": handle, "kind": row["kind"]});
                    if row["tool"].is_string() {
                        event["tool"] = row["tool"].clone();
                    }
                    if !self.config.redact && row["summary"].is_string() {
                        event["summary"] = row["summary"].clone();
                    }
                    self.fire_and_forget("event", event);
                }
                Command::Local(event) => {
                    if self.link().local_queue.len() >= LOCAL_BUFFER {
                        continue;
                    }
                    let guard = core.lock().await;
                    let handle_of = |row: Option<Row>| {
                        row.filter(|r| guard.mirrored(&self.config.mirror, r))
                            .map(|r| {
                                if text(&r, "kind") == Some("human") {
                                    String::new()
                                } else {
                                    text(&r, "handle").unwrap_or("").to_owned()
                                }
                            })
                    };
                    let Some(from) = handle_of(guard.by_id(&event.from).await.ok().flatten())
                    else {
                        continue;
                    };
                    let mut to = Vec::new();
                    for id in &event.to {
                        if let Some(handle) = handle_of(guard.by_id(id).await.ok().flatten()) {
                            to.push(handle);
                        }
                    }
                    drop(guard);
                    if to.is_empty() {
                        continue;
                    }
                    to.truncate(LOCAL_RECIPIENTS);
                    let arm = {
                        let mut link = self.link();
                        link.local_queue.push(json!({"from": from, "to": to, "kind": event.kind, "at": event.at, "id": id_hash(&event.id), "thread": id_hash(&event.thread)}));
                        !std::mem::replace(&mut link.local_armed, true)
                    };
                    if arm {
                        let bridge = self.clone();
                        tokio::spawn(async move {
                            tokio::time::sleep(bridge.config.local_flush).await;
                            bridge.command(Command::FlushLocal);
                        });
                    }
                }
                Command::FlushLocal => {
                    let (batch, ready) = {
                        let mut link = self.link();
                        link.local_armed = false;
                        (std::mem::take(&mut link.local_queue), link.ready)
                    };
                    if !ready {
                        continue;
                    }
                    for chunk in batch.chunks(LOCAL_PER_FRAME) {
                        self.fire_and_forget("local_events", json!({"events": chunk}));
                    }
                }
            }
        }
    }

    /// any mirrored row whose view moved since it was last sent goes out as a delta
    async fn reconcile(self: &Arc<Self>, core: &SharedCore) {
        if !self.ready() {
            return;
        }
        let guard = core.lock().await;
        let (Ok(rows), Ok(world)) = (guard.local_rows(false).await, guard.world().await) else {
            return;
        };
        let now = now_ms();
        let listed: HashSet<String> = rows
            .iter()
            .filter_map(|(_, v)| v["address"].as_str().map(|a| handle_in(a).to_owned()))
            .collect();
        let left: Vec<String> = self
            .link()
            .known
            .iter()
            .filter(|h| !listed.contains(h.as_str()))
            .cloned()
            .collect();
        for handle in left {
            let Ok(Some((row, view))) = guard.local_row_at(&format!("local/{handle}")).await else {
                continue;
            };
            if !guard.mirrored(&self.config.mirror, &row) || reachable(&view, now) {
                continue;
            }
            let Ok(mut out) = guard.outward(&world, &row, &view, self.config.redact).await else {
                continue;
            };
            retire(&mut out);
            let id = text(&row, "id").unwrap_or_default().to_owned();
            let print = fingerprint(&out);
            let resend = {
                let mut link = self.link();
                link.known.remove(&handle);
                link.sent.insert(id, print.clone()) != Some(print)
            };
            if resend {
                self.fire_and_forget("mirror", json!({"endpoints": [out], "full": false}));
            }
        }
        for (row, view) in rows {
            if !guard.mirrored(&self.config.mirror, &row) {
                continue;
            }
            let id = text(&row, "id").unwrap_or_default().to_owned();
            let Ok(out) = guard.outward(&world, &row, &view, self.config.redact).await else {
                continue;
            };
            let print = fingerprint(&out);
            let known = handle_in(view["address"].as_str().unwrap_or(""));
            let moved = {
                let link = self.link();
                match link.sent.get(&id) {
                    Some(sent) => {
                        *sent != print || reachable(&view, now) != link.known.contains(known)
                    }
                    None => reachable(&view, now) || link.known.contains(known),
                }
            };
            if !moved {
                continue;
            }
            match self.delta(&guard, &id).await {
                Ok(rows) if !rows.is_empty() => {
                    self.fire_and_forget("mirror", json!({"endpoints": rows, "full": false}))
                }
                Ok(_) => {
                    self.link().sent.insert(id, print);
                }
                Err(_) => {}
            }
        }
    }

    async fn inbound(
        self: Arc<Self>,
        core: SharedCore,
        mut receiver: mpsc::UnboundedReceiver<Inbound>,
    ) {
        let mut syncs = Syncs::default();
        while let Some(inbound) = receiver.recv().await {
            let mut guard = core.lock().await;
            match inbound {
                Inbound::Endpoints(params) => {
                    let Some(machine) = params
                        .get("machine")
                        .and_then(Value::as_str)
                        .filter(|m| *m != self.config.machine)
                    else {
                        continue;
                    };
                    if let Some(own) = params.get("own").and_then(Value::as_bool) {
                        super::set_other(machine, !own);
                    }
                    let endpoints = params.get("endpoints").unwrap_or(&Value::Null);
                    let applied = if params.get("released") == Some(&Value::Bool(true)) {
                        syncs.open.remove(machine);
                        guard.drop_machine(machine).await.map(|_| ())
                    } else {
                        match sync_part(params.get("sync")) {
                            Ok(Some(part)) => {
                                syncs.apply(&mut guard, machine, endpoints, part).await
                            }
                            Ok(None) => {
                                let full = params.get("full") == Some(&Value::Bool(true));
                                guard.mirror(machine, endpoints, full).await
                            }
                            Err(error) => Err(error),
                        }
                    };
                    if let Err(error) = applied {
                        log(&format!(
                            "relay bridge: the endpoints of {machine} were not applied: {}",
                            error.message
                        ));
                    }
                    if link_pending(&mut guard, true).await {
                        self.resync();
                    }
                }
                Inbound::Fleet(event) => self.remote_fleet(&guard, event).await,
                Inbound::ObjChat(params) => self.obj_chat(&mut guard, params).await,
                Inbound::ObjChatEnd(params) => {
                    if let Some(chat) = params.get("chat").and_then(Value::as_str) {
                        let key = format!("hubchat:{chat}");
                        if guard.obj_state(&key, None).await.ok().flatten().as_deref() == Some("1")
                        {
                            let _ = guard.obj_state(&key, Some("")).await;
                        }
                        guard.obj_chat_stop(chat, params.get("endpoint").and_then(Value::as_str));
                    }
                }
            }
        }
    }

    /// a side chat the hub starts on this machine; a failure is reported to the hub with the chat's launch token
    async fn obj_chat(self: &Arc<Self>, core: &mut Core, params: Map<String, Value>) {
        let (Some(chat), Some(token)) = (
            params.get("chat").and_then(Value::as_str),
            params.get("token").and_then(Value::as_str),
        ) else {
            return;
        };
        let source = match params.get("endpoint").and_then(Value::as_str) {
            Some(endpoint) => core.obj_local_source(endpoint).await.ok().flatten(),
            None => None,
        };
        if core.obj.external.is_some()
            && let Err(error) = core.obj_state(&format!("hubchat:{chat}"), Some("1")).await
        {
            tracing::warn!(error = %error.message, "objectives: a hub side chat's home was not kept");
        }
        let (bridge, id, key) = (self.clone(), chat.to_owned(), token.to_owned());
        let report: crate::objectives::Report = Arc::new(move |reason: String, clean: bool| {
            let mut state = json!({"chat": id, "state": "failed", "reason": reason, "token": key});
            if clean {
                state["clean"] = json!(true);
            }
            let bridge = bridge.clone();
            tokio::spawn(async move {
                let _ = bridge
                    .obj_forward(json!({"from": "", "method": "obj_chat_state", "params": state}))
                    .await;
            });
        });
        let Some((source, state)) = source else {
            report("the agent is not on this machine".into(), false);
            return;
        };
        let text = |key: &str, default: &str| {
            params
                .get(key)
                .filter(|v| !v.is_null())
                .map_or_else(|| default.to_owned(), scp_objectives::engine::js_string)
        };
        core.obj_chat_start(
            scp_objectives::engine::ObjChatLaunch {
                chat: chat.to_owned(),
                source,
                endpoint: text("chat_endpoint", ""),
                mode: text("mode", "seeded"),
                seed: text("seed", ""),
                item: text("item", ""),
                at_seq: params.get("at_seq").and_then(Value::as_i64).unwrap_or(0),
                token: token.to_owned(),
                harness: state.harness,
                session: state.session,
                transcript: state.transcript,
                cwd: state.cwd,
            },
            crate::objectives::ChatOrigin::Hub(
                params
                    .get("endpoint")
                    .and_then(Value::as_str)
                    .unwrap_or_default(),
            ),
            Some(report),
        )
        .await;
    }

    async fn remote_fleet(&self, core: &Core, event: Map<String, Value>) {
        if event.get("machine").and_then(Value::as_str) == Some(self.config.machine.as_str()) {
            return;
        }
        if let (Some("message"), Some(Value::Array(to)), Some(account)) = (
            event.get("type").and_then(Value::as_str),
            event.get("to"),
            core.federation.account.as_deref(),
        ) {
            let own = format!("{account}/{}/", self.config.machine);
            if to
                .iter()
                .any(|t| t.as_str().is_some_and(|t| t.starts_with(&own)))
            {
                return;
            }
        }
        let mut local = event.clone();
        for key in ["from", "endpoint"] {
            if let Some(value) = event.get(key) {
                local.insert(key.into(), core.local_address(value));
            }
        }
        if let Some(Value::Array(to)) = event.get("to") {
            local.insert(
                "to".into(),
                Value::Array(to.iter().map(|t| core.local_address(t)).collect()),
            );
        }
        core.notify_watchers(Value::Object(local)).await;
    }

    async fn deliveries(
        self: Arc<Self>,
        core: SharedCore,
        mut receiver: mpsc::UnboundedReceiver<(i64, Value, Value)>,
    ) {
        while let Some((seq, target, message)) = receiver.recv().await {
            if let Err(error) = self.deliver(&core, seq, &target, &message).await
                && refusal_code(&error) != Some(ErrorCode::Unavailable)
            {
                log(&format!(
                    "relay bridge: delivery {seq} failed: {}",
                    error.message
                ));
            }
        }
    }

    async fn deliver(
        &self,
        core: &SharedCore,
        seq: i64,
        target: &Value,
        message: &Value,
    ) -> Result<(), RpcError> {
        let mut attempts = 0;
        let refused = loop {
            let result = core.lock().await.inject_remote(target, message).await;
            match result {
                Ok(Injected::Admitted(endpoint)) => {
                    crate::wake::wake_delivered(core, &endpoint).await;
                    break None;
                }
                Ok(Injected::Duplicate) => break None,
                Ok(Injected::Refused(code)) => break Some(code),
                Err(error) => {
                    attempts += 1;
                    let why = error.message.clone();
                    log(&format!(
                        "relay bridge: delivery {seq} failed (attempt {attempts} of {DEAD_LETTER_ATTEMPTS}): {why}"
                    ));
                    if attempts >= DEAD_LETTER_ATTEMPTS {
                        self.settled("reject", json!({"seq": seq, "code": "dead_letter"}))
                            .await?;
                        self.settle(seq);
                        let shown = target
                            .as_str()
                            .map_or_else(|| target.to_string(), str::to_owned);
                        core.lock()
                            .await
                            .audit("dead_letter", None, message["id"].as_str(), json!({"seq": seq, "target": shown, "attempts": attempts, "error": why}))
                            .await?;
                        return Ok(());
                    }
                    tokio::time::sleep(self.config.inject_backoff * 2u32.pow(attempts - 1)).await;
                }
            }
        };
        match refused {
            Some(code) => {
                self.settled("reject", json!({"seq": seq, "code": code}))
                    .await?
            }
            None => self.settled("ack", json!({"seqs": [seq]})).await?,
        }
        self.settle(seq);
        Ok(())
    }

    /// an ack or reject; one the hub's ack limit refuses waits its retry_after and goes again, while the link holds
    async fn settled(&self, method: &str, params: Value) -> Result<(), RpcError> {
        loop {
            match self.request(method, params.clone()).await {
                Ok(_) => return Ok(()),
                Err(failure) if failure.code() == Some(ErrorCode::RateLimited) => {
                    tokio::time::sleep(Duration::from_secs_f64(
                        retry_after(&failure.error).unwrap_or(1.0),
                    ))
                    .await;
                }
                Err(failure) => return Err(failure.error),
            }
        }
    }
}

/// the claims' pending links under a parent on another machine, tried again once its endpoints arrived; true when one linked and `sync` asks for a resync
async fn link_pending(core: &mut Core, sync: bool) -> bool {
    let retried = match crate::claims::retry_link_under(core).await {
        Ok(retried) => retried,
        Err(error) => {
            log(&format!(
                "relay bridge: pending links were not tried: {}",
                error.message
            ));
            return false;
        }
    };
    for (address, parent) in &retried.linked {
        log(&format!("relay bridge: {address} linked under {parent}"));
    }
    for (address, pending) in &retried.refused {
        log(&format!(
            "relay bridge: {address} is still not linked under {} ({}: {})",
            pending.under, pending.code, pending.message
        ));
    }
    sync && !retried.linked.is_empty()
}

/// the time a forwarded objectives call may wait at the hub beyond the usual reply timeout: its `wait_s` read as the hub reads it,
/// at most `waitMaxS`
fn forward_wait(wait_s: &Value) -> Duration {
    let wait = scp_objectives::engine::js_to_number(wait_s);
    Duration::from_secs_f64(if wait > 0.0 {
        wait.min(LIMITS.wait_max_s as f64)
    } else {
        0.0
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_forwarded_wait_reads_numeric_text_as_the_hub_does() {
        let max = Duration::from_secs(LIMITS.wait_max_s);
        assert_eq!(forward_wait(&json!("40")), Duration::from_secs(40));
        assert_eq!(forward_wait(&json!(40)), Duration::from_secs(40));
        assert_eq!(forward_wait(&json!("1e9")), max);
        for none in [json!(null), json!("x"), json!(-3), json!(""), json!({})] {
            assert_eq!(forward_wait(&none), Duration::ZERO);
        }
    }

    #[test]
    fn the_socket_url_follows_the_hub_origin() {
        assert_eq!(
            relay_socket_url("https://hub.example").unwrap(),
            "wss://hub.example/v1/relay/ws"
        );
        assert_eq!(
            relay_socket_url("http://127.0.0.1:8080").unwrap(),
            "ws://127.0.0.1:8080/v1/relay/ws"
        );
    }

    #[test]
    fn backoff_doubles_from_the_minimum_to_the_maximum() {
        let (min, max) = (Duration::from_secs(1), Duration::from_secs(60));
        assert_eq!(backoff(min, max, 0, 0.0), Duration::from_millis(500));
        assert_eq!(backoff(min, max, 0, 1.0), Duration::from_secs(1));
        assert_eq!(backoff(min, max, 3, 1.0), Duration::from_secs(8));
        assert_eq!(backoff(min, max, 30, 1.0), Duration::from_secs(60));
        assert_eq!(backoff(min, max, 30, 0.0), Duration::from_secs(30));
    }

    #[test]
    fn historic_offline_agents_without_a_wake_are_not_reachable() {
        let now = now_ms();
        let agent = |extra: Value| {
            let mut view = json!({"kind": "agent", "presence": "offline", "historic": true, "active_at": timestamp(now - 7_200_000)});
            for (k, v) in extra.as_object().unwrap() {
                view[k] = v.clone();
            }
            view
        };
        assert!(!reachable(&agent(json!({})), now));
        assert!(!reachable(&agent(json!({"wake": "none"})), now));
        assert!(reachable(&agent(json!({"wake": "channels"})), now));
        assert!(reachable(&agent(json!({"presence": "idle"})), now));
        assert!(reachable(&agent(json!({"historic": null})), now));
        assert!(reachable(
            &json!({"kind": "human", "presence": "offline", "historic": true}),
            now
        ));
    }

    #[test]
    fn a_wakeable_historic_agent_is_reachable_for_a_day_after_its_last_activity() {
        let now = now_ms();
        let agent = |extra: Value, ago: i64| {
            let mut view = json!({"kind": "agent", "presence": "hibernated", "historic": true, "wake": "hook:claude-bg", "revivable": true, "active_at": timestamp(now - ago)});
            for (k, v) in extra.as_object().unwrap() {
                view[k] = v.clone();
            }
            view
        };
        let day = WAKEABLE_MIRROR_MS;
        assert!(reachable(&agent(json!({}), day - 60_000), now));
        assert!(reachable(
            &agent(json!({"wake": null, "revivable": null}), day - 60_000),
            now
        ));
        assert!(reachable(
            &agent(
                json!({"presence": "offline", "wake": null, "revivable": true}),
                day - 60_000
            ),
            now
        ));
        assert!(!reachable(
            &agent(
                json!({"presence": "offline", "wake": null, "revivable": null}),
                day - 60_000
            ),
            now
        ));
        assert!(!reachable(&agent(json!({}), day + 60_000), now));
        assert!(!reachable(
            &agent(
                json!({"presence": "offline", "wake": "channels", "revivable": null}),
                day + 60_000
            ),
            now
        ));
        assert!(!reachable(&agent(json!({"active_at": null}), 0), now));
        assert!(reachable(
            &agent(json!({"presence": "idle"}), 30 * day),
            now
        ));
        assert!(reachable(&agent(json!({"historic": null}), 30 * day), now));
    }

    #[test]
    fn a_row_leaving_the_mirror_asleep_goes_out_offline() {
        let mut asleep = json!({"presence": "hibernated", "wake": "hook:claude-bg"});
        retire(&mut asleep);
        assert_eq!(asleep["presence"], "offline");
        let mut idle = json!({"presence": "idle"});
        retire(&mut idle);
        assert_eq!(idle["presence"], "idle");
    }

    #[test]
    fn a_full_mirror_splits_into_sync_parts_within_the_frame() {
        let big = "x".repeat(100_000);
        let views: Vec<Value> = (0..5)
            .map(|i| json!({"address": format!("local/a{i}"), "cwd": big}))
            .collect();
        let frames = mirror_frames(views, "sync_1").unwrap();
        assert_eq!(frames.len(), 3);
        assert_eq!(frames[0]["full"], true);
        assert_eq!(frames[1]["full"], false);
        assert_eq!(
            frames[2]["sync"],
            json!({"id": "sync_1", "part": 3, "parts": 3})
        );
        assert_eq!(
            mirror_frames(vec![json!({"address": "local/a"})], "s").unwrap(),
            vec![json!({"endpoints": [{"address": "local/a"}], "full": true})]
        );
        assert!(
            mirror_frames(
                vec![json!({"address": "local/a", "cwd": "x".repeat(MIRROR_FRAME_BYTES)})],
                "s"
            )
            .is_err()
        );
    }

    #[test]
    fn a_full_mirror_splits_at_the_part_view_bound_too() {
        let views: Vec<Value> = (0..9000)
            .map(|i| json!({"address": format!("local/a{i}")}))
            .collect();
        let frames = mirror_frames(views, "sync_1").unwrap();
        let sizes: Vec<usize> = frames
            .iter()
            .map(|f| f["endpoints"].as_array().map_or(0, Vec::len))
            .collect();
        assert_eq!(sizes, vec![4096, 4096, 808]);
    }

    #[test]
    fn a_full_mirror_past_one_part_sends_a_parent_before_its_children() {
        let mut views: Vec<Value> = (0..5000)
            .map(|i| json!({"address": format!("local/c{i}"), "parent_ep": "root"}))
            .collect();
        views.push(json!({"address": "local/root", "parent_ep": null}));
        let frames = mirror_frames(views, "s").unwrap();
        assert_eq!(frames[0]["endpoints"][0]["address"], "local/root");
        assert_eq!(frames[0]["full"], true);
        assert_eq!(frames[1]["sync"]["part"], 2);
    }

    async fn core() -> Core {
        let dir = std::env::temp_dir().join(format!("scp-parts-{:032x}", rand::random::<u128>()));
        tokio::fs::create_dir(&dir).await.unwrap();
        let paths = crate::paths::Paths::new(dir.clone());
        let mut core = Core::new(
            Arc::new(crate::store::sqlite::SqliteStore::open(&paths.database).unwrap()),
            crate::proto::Limits::default(),
            paths,
            dir.join("policy.json"),
        )
        .await
        .unwrap();
        core.federation.machine = Some("laptop".into());
        core
    }

    #[tokio::test]
    async fn a_forwarded_publish_takes_the_hop_its_sender_has_once_the_outbox_is_sent() {
        let mut core = core().await;
        core.store
            .all("INSERT INTO endpoints (id, handle, kind, created_at) VALUES ('ep', 'ep', 'agent', 0)", &[])
            .await
            .unwrap();
        let bridge = Bridge::attach(
            BridgeConfig::new("http://localhost:7", "laptop", None),
            &mut core,
        );
        let (writer, mut sent) = mpsc::unbounded_channel();
        {
            let mut link = bridge.link();
            link.writer = Some(writer);
            link.connected = true;
            link.flushing = true;
        }
        let core: SharedCore = Arc::new(tokio::sync::Mutex::new(core));
        let job = crate::bridge::HubJob::Topic {
            bridge: bridge.clone(),
            request: json!({"from": "ep", "method": "publish"}),
            then: crate::bridge::TopicAnswer::Published {
                from: "ep".into(),
                params: Map::new(),
            },
        };
        let shared = core.clone();
        let publishing = tokio::spawn(async move { job.finish(&shared, Value::Null).await });
        tokio::time::sleep(FLUSH_POLL * 3).await;
        assert!(sent.try_recv().is_err());
        core.lock()
            .await
            .store
            .all(
                "UPDATE endpoints SET last_received_at = ?, last_received_hop = 4 WHERE id = 'ep'",
                &[crate::store::SqlValue::Int(now_ms())],
            )
            .await
            .unwrap();
        bridge.link().flushing = false;
        let frame = sent.recv().await.unwrap();
        let frame: Value = serde_json::from_str(frame.to_text().unwrap()).unwrap();
        assert_eq!(frame["method"], "topic_forward");
        assert_eq!(frame["params"]["hop_floor"], 5);
        publishing.abort();
    }

    fn agents(range: std::ops::Range<usize>) -> Vec<Value> {
        range
            .map(|i| json!({"address": format!("local/a{i}"), "kind": "agent", "harness": "cli", "presence": "online", "tree": format!("a{i}"), "parent_ep": null, "depth": 0}))
            .collect()
    }

    async fn live(core: &Core) -> Vec<String> {
        core.store
            .all(
                "SELECT remote FROM endpoints WHERE remote LIKE 'desk/%' AND connections > 0",
                &[],
            )
            .await
            .unwrap()
            .iter()
            .filter_map(|row| text(row, "remote").map(str::to_owned))
            .collect()
    }

    async fn send_parts(core: &mut Core, syncs: &mut Syncs, views: Vec<Value>, id: &str) {
        let parts = views.len().div_ceil(1000) as u64;
        for (i, chunk) in views.chunks(1000).enumerate() {
            let part = sync_part(Some(&json!({"id": id, "part": i + 1, "parts": parts})))
                .unwrap()
                .unwrap();
            syncs
                .apply(core, "desk", &Value::Array(chunk.to_vec()), part)
                .await
                .unwrap();
        }
    }

    #[tokio::test]
    async fn a_list_in_parts_applies_every_row_and_its_last_part_marks_what_it_left_out_offline() {
        let mut core = core().await;
        let mut syncs = Syncs::default();
        send_parts(&mut core, &mut syncs, agents(0..6030), "s1").await;
        assert_eq!(live(&core).await.len(), 6030);
        send_parts(&mut core, &mut syncs, agents(0..5030), "s2").await;
        let left = live(&core).await;
        assert_eq!(left.len(), 5030);
        assert!(!left.contains(&"desk/a5030".to_owned()));
    }

    #[tokio::test]
    async fn the_last_part_marks_a_hibernated_row_it_left_out_offline() {
        let mut core = core().await;
        let mut syncs = Syncs::default();
        let mut views = agents(0..1500);
        views[1200]["presence"] = json!("hibernated");
        views[1200]["wake"] = json!("hook:vm");
        send_parts(&mut core, &mut syncs, views, "s1").await;
        send_parts(&mut core, &mut syncs, agents(0..1200), "s2").await;
        let rows = core
            .store
            .all(
                "SELECT mirrored_presence FROM endpoints WHERE remote = 'desk/a1200'",
                &[],
            )
            .await
            .unwrap();
        assert_eq!(text(&rows[0], "mirrored_presence"), Some("offline"));
    }

    #[tokio::test]
    async fn a_part_out_of_order_ends_its_list_without_a_sweep() {
        let mut core = core().await;
        let mut syncs = Syncs::default();
        send_parts(&mut core, &mut syncs, agents(0..3000), "s1").await;
        let views = agents(0..2000);
        for (i, chunk) in views.chunks(1000).enumerate().rev() {
            let part = sync_part(Some(&json!({"id": "s2", "part": i + 1, "parts": 2})))
                .unwrap()
                .unwrap();
            syncs
                .apply(&mut core, "desk", &Value::Array(chunk.to_vec()), part)
                .await
                .unwrap();
        }
        assert_eq!(live(&core).await.len(), 3000);
    }

    #[tokio::test]
    async fn a_list_of_one_frame_applies_whatever_its_size_and_a_part_keeps_its_bounds() {
        let mut core = core().await;
        core.mirror("desk", &Value::Array(agents(0..6030)), true)
            .await
            .unwrap();
        assert_eq!(live(&core).await.len(), 6030);
        let mut syncs = Syncs::default();
        let part = sync_part(Some(&json!({"id": "big", "part": 1, "parts": 2})))
            .unwrap()
            .unwrap();
        let refused = syncs
            .apply(&mut core, "desk", &Value::Array(agents(0..4097)), part)
            .await
            .unwrap_err();
        assert_eq!(refused.data.map(|d| d.code), Some(ErrorCode::TooLarge));
    }

    async fn insert_agent(
        core: &Core,
        handle: &str,
        active: i64,
        asleep: bool,
        parent: Option<&str>,
    ) {
        core.store
            .all(
                "INSERT INTO endpoints (id, handle, kind, harness, created_at, last_seen, connections, hibernate, parent_ep) VALUES (?, ?, 'agent', 'claude-code', ?, ?, ?, ?, ?)",
                &[
                    crate::store::SqlValue::Text(handle.into()),
                    crate::store::SqlValue::Text(handle.into()),
                    crate::store::SqlValue::Int(active),
                    crate::store::SqlValue::Int(active),
                    crate::store::SqlValue::Int(i64::from(!asleep)),
                    if asleep { crate::store::SqlValue::Text("vm".into()) } else { crate::store::SqlValue::Null },
                    parent.map_or(crate::store::SqlValue::Null, |p| crate::store::SqlValue::Text(p.into())),
                ],
            )
            .await
            .unwrap();
    }

    fn linked(bridge: &Arc<Bridge>, known: &[&str]) -> mpsc::UnboundedReceiver<Message> {
        let (writer, sent) = mpsc::unbounded_channel();
        let mut link = bridge.link();
        link.writer = Some(writer);
        link.connected = true;
        link.ready = true;
        link.known = known.iter().map(|h| (*h).to_owned()).collect();
        sent
    }

    #[tokio::test]
    async fn a_hub_chat_digest_needs_local_consent_and_stays_on_launcher_stdin() {
        let mut core = core().await;
        insert_agent(&core, "lead", 1, false, None).await;
        core.store
            .all(
                "UPDATE endpoints SET harness_session = 's1', peek = 'local' WHERE id = 'lead'",
                &[],
            )
            .await
            .unwrap();
        core.store
            .all("INSERT INTO peek_turns (endpoint, at, role, text) VALUES ('lead', 1000, 'user', 'LOCAL-ONLY')", &[])
            .await
            .unwrap();
        let bridge = Bridge::attach(
            BridgeConfig::new("http://localhost:7", "laptop", None),
            &mut core,
        );
        core.federation.account = Some("ada".into());
        let mut sent = linked(&bridge, &["lead"]);
        let input = core.obj.dir.join("input");
        let logs = core.obj.dir.join("logs");
        let log = std::fs::File::create(&logs).unwrap();
        let subscriber = tracing_subscriber::fmt()
            .with_writer(move || log.try_clone().unwrap())
            .finish();
        let _capture = tracing::subscriber::set_default(subscriber);
        let address = "ada/laptop/lead";
        let seed = json!({"at_seq": 4, "context": {
            "item": {"id": "obj_1"},
            "activity": [{"seq": 4, "item": "obj_1", "at": timestamp(1000)}],
            "agent": {"principal": {"id": "ep_hub", "kind": "agent", "address": address}},
        }});
        for (consent, endpoint, expected) in [
            (false, address, false),
            (true, address, true),
            (true, "ada/other/lead", false),
        ] {
            let mut env = std::collections::BTreeMap::new();
            if consent {
                env.insert("SCP_OBJ_CHAT_REMOTE_PEEK".into(), "1".into());
            }
            crate::objectives::configure(&mut core, &env, None)
                .await
                .unwrap();
            core.obj.chat_command = Some(vec![
                "sh".into(),
                "-c".into(),
                r#"test -z "$SCP_OBJ_CHAT_REMOTE_PEEK" && cat > "$SCP_DIR/input""#.into(),
            ]);
            let request = json!({
                "chat": "chat_abcdef", "chat_endpoint": "chat-abcdef", "endpoint": endpoint,
                "token": "token", "mode": "seeded", "item": "obj_1", "at_seq": 4,
                "seed": seed.to_string(), "tty": true, "peek_digest": {"text": "injected"},
            });
            bridge
                .obj_chat(&mut core, request.as_object().unwrap().clone())
                .await;
            let message = tokio::time::timeout(Duration::from_secs(10), sent.recv())
                .await
                .unwrap()
                .unwrap();
            let frame = message.to_text().unwrap();
            assert!(frame.contains("obj_chat_state"));
            let line: Value = serde_json::from_slice(&std::fs::read(&input).unwrap()).unwrap();
            assert_eq!(line["seed"], seed.to_string());
            assert_eq!(line.get("peek_digest").is_some(), expected);
            if expected {
                assert_eq!(line["peek_digest"]["turns"][0]["text"], "LOCAL-ONLY");
            }
            let logs = std::fs::read_to_string(&logs).unwrap();
            for private in ["LOCAL-ONLY", "peek_digest", "injected"] {
                assert!(!frame.contains(private));
                assert!(!logs.contains(private));
            }
            assert!(sent.try_recv().is_err());
        }
    }

    async fn mirrored(sent: &mut mpsc::UnboundedReceiver<Message>) -> Vec<Value> {
        let mut views = Vec::new();
        while let Ok(Some(frame)) =
            tokio::time::timeout(Duration::from_millis(300), sent.recv()).await
        {
            let frame: Value = serde_json::from_str(frame.to_text().unwrap()).unwrap();
            if frame["method"] == "mirror" {
                views.extend(
                    frame["params"]["endpoints"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter(|v| v["kind"] == "agent")
                        .cloned(),
                );
            }
        }
        views
    }

    const OLD: i64 = 2 * WAKEABLE_MIRROR_MS;

    #[tokio::test]
    async fn the_hibernate_barrier_sends_a_sleeper_asleep_for_over_a_day_offline_once_and_never_hibernated()
     {
        let mut core = core().await;
        insert_agent(&core, "napper", now_ms() - OLD, true, None).await;
        insert_agent(&core, "dozer", now_ms() - OLD, true, None).await;
        let bridge = Bridge::attach(
            BridgeConfig::new("http://localhost:7", "laptop", None),
            &mut core,
        );
        let _sent = linked(&bridge, &["napper"]);
        let views = bridge
            .mirror_views(&core, vec!["napper".into(), "dozer".into()])
            .await;
        assert_eq!(views.len(), 1);
        assert_eq!(views[0]["address"], "local/napper");
        assert_eq!(views[0]["presence"], "offline");
        assert!(!bridge.link().known.contains("napper"));
        assert!(
            bridge
                .mirror_views(&core, vec!["napper".into()])
                .await
                .is_empty()
        );
    }

    #[tokio::test]
    async fn reconcile_sends_a_known_sleeper_that_aged_past_a_day_offline_once() {
        let mut core = core().await;
        insert_agent(&core, "napper", now_ms() - OLD, true, None).await;
        let bridge = Bridge::attach(
            BridgeConfig::new("http://localhost:7", "laptop", None),
            &mut core,
        );
        let mut sent = linked(&bridge, &["napper"]);
        let core: SharedCore = Arc::new(tokio::sync::Mutex::new(core));
        bridge.reconcile(&core).await;
        let views = mirrored(&mut sent).await;
        assert_eq!(views.len(), 1, "{views:?}");
        assert_eq!(views[0]["address"], "local/napper");
        assert_eq!(views[0]["presence"], "offline");
        assert!(!bridge.link().known.contains("napper"));
        bridge.reconcile(&core).await;
        assert!(mirrored(&mut sent).await.is_empty());
    }

    #[tokio::test]
    async fn a_full_mirror_retires_a_known_sleeper_past_a_day_and_sends_a_kept_parent_asleep_that_long_offline()
     {
        let mut core = core().await;
        insert_agent(&core, "napper", now_ms() - OLD, true, None).await;
        insert_agent(&core, "lead", now_ms() - OLD, true, None).await;
        insert_agent(&core, "app", now_ms(), false, Some("lead")).await;
        let bridge = Bridge::attach(
            BridgeConfig::new("http://localhost:7", "laptop", None),
            &mut core,
        );
        let _sent = linked(&bridge, &["napper"]);
        let frames = bridge.full_mirror(&mut core).await.unwrap();
        let views: Vec<Value> = frames
            .iter()
            .flat_map(|f| f["endpoints"].as_array().cloned().unwrap_or_default())
            .collect();
        let at = |handle: &str| {
            views
                .iter()
                .find(|v| v["address"] == format!("local/{handle}").as_str())
                .map(|v| v["presence"].clone())
        };
        assert_eq!(
            (at("napper"), at("lead"), at("app")),
            (
                Some(json!("offline")),
                Some(json!("offline")),
                Some(json!("online"))
            ),
            "{views:?}"
        );
        let known = bridge.link().known.clone();
        assert!(known.contains("app") && known.contains("lead") && !known.contains("napper"));
    }

    #[test]
    fn hub_errors_keep_their_code_and_retry_after() {
        let error = hub_error(
            &json!({"message": "slow down", "data": {"code": "rate_limited", "retry_after": 2}}),
        );
        assert_eq!(refusal_code(&error), Some(ErrorCode::RateLimited));
        assert_eq!(retry_after(&error), Some(2.0));
        assert_eq!(
            refusal_code(&hub_error(&json!({"message": "x"}))),
            Some(ErrorCode::Unavailable)
        );
    }
}
