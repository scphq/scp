//! The default objectives engine (SPEC 21): one home's spaces, items and records over an async SQL store.
mod creates;
mod decisions;
mod events;
mod external;
pub mod host;
mod items;
pub mod query;
mod records;
mod review;
pub mod rows;
pub mod schema;
mod spaces;
pub mod sql;
mod views;

pub use events::{HIDDEN_ITEM_TEXT, ObjTarget, replace_short_id};
pub use host::*;
pub use rows::*;
pub use sql::{Dialect, ObjSql, Row, SnapshotReader, SqlValue};

use crate::sql_args;
pub(crate) use crate::types::{
    OBJ_LIMITS, ObjCaller, ObjCallerKind, ObjLimits, ObjPrincipalKind, ObjRole,
};
use futures_util::future::BoxFuture;
use indexmap::IndexSet;
use rand::RngCore;
use scp_core::protocol::{ErrorCode, RelayError};
pub(crate) use serde_json::{Map, Value, json};
use std::sync::{
    Arc, Mutex, OnceLock,
    atomic::{AtomicBool, Ordering},
};

use review::facts::{Scope, lookup_error};

pub type Params = Map<String, Value>;
pub type Res<T> = Result<T, RelayError>;

pub const OBJ_METHODS: &[&str] = &[
    "obj_reviews",
    "obj_review_request",
    "obj_review_decide",
    "obj_spaces",
    "obj_space_create",
    "obj_space_update",
    "obj_space_member",
    "obj_create",
    "obj_update",
    "obj_get",
    "obj_items",
    "obj_claim",
    "obj_release",
    "obj_put",
    "obj_rm",
    "obj_records",
    "obj_subscribe",
    "obj_events",
    "obj_inbox",
    "obj_inbox_mark",
    "obj_batch",
    "obj_context",
    "obj_ask",
    "obj_wake",
    "obj_chat_start",
    "obj_chat_send",
    "obj_chat_messages",
    "obj_chat_end",
    "obj_chats",
    "obj_chat_state",
    "obj_chat_reply",
    "obj_grant_map",
    "obj_ask_sent",
    "obj_answered",
    "obj_chat_unsend",
    "obj_chat_sent",
    "obj_idem_store",
    "obj_chat_failed",
];

pub const OBJ_MUTATING: &[&str] = &[
    "obj_review_request",
    "obj_review_decide",
    "obj_ask",
    "obj_wake",
    "obj_chat_start",
    "obj_chat_send",
    "obj_chat_end",
    "obj_chat_state",
    "obj_chat_reply",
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
    "obj_grant_map",
    "obj_ask_sent",
    "obj_answered",
    "obj_chat_unsend",
    "obj_chat_sent",
    "obj_idem_store",
    "obj_chat_failed",
];

/// Snapshot passes may only query, compute and record due upkeep.
pub const OBJ_CONCURRENT_READS: &[&str] = &[
    "obj_reviews",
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

pub const IDEMPOTENCY_MS: i64 = 86_400_000;
pub const TITLE_CHARS: usize = 256;
pub const BODY_BYTES: usize = 65_536;

/// A validated spend with both endpoints resolved in this home. A human mirror's `from`
/// is its endpoint ID, while the caller acts as the member who bound the machine.
#[derive(Clone, Copy, Debug)]
pub struct GrantInputs<'a> {
    pub from: &'a str,
    pub from_holder: Option<&'a str>,
    pub child: &'a str,
    pub child_holder: Option<&'a str>,
    pub objective: &'a Params,
    pub title: &'a str,
    pub granter_item: Option<&'a str>,
}

impl GrantInputs<'_> {
    fn stored(self) -> Res<String> {
        let fields = [
            Some(self.from),
            self.from_holder,
            Some(self.child),
            self.child_holder,
            self.objective.get("item").and_then(Value::as_str),
            self.objective.get("kind").and_then(Value::as_str),
            self.objective.get("brief").and_then(Value::as_str),
            Some(self.title),
            self.granter_item,
        ];
        if fields.iter().flatten().any(|s| s.contains('\0'))
            || self
                .objective
                .iter()
                .any(|(k, v)| !matches!(k.as_str(), "item" | "kind" | "brief") || !v.is_string())
        {
            return Err(invalid("invalid grant spend"));
        }
        Ok(json!(fields).to_string())
    }
}

fn grant_spent(op_id: &str) -> Option<i64> {
    let (at, nonce) = op_id.strip_prefix("g_")?.split_once('_')?;
    let spent = at.parse::<i64>().ok()?;
    ((0..=9_007_199_254_740_991).contains(&spent)
        && spent.to_string() == at
        && nonce.len() == 32
        && nonce
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')))
    .then_some(spent)
}

/// One call's state: the caller, what it touched, and what it emits once it commits.
#[derive(Clone, Debug)]
pub struct Ctx {
    pub caller: ObjCaller,
    /// the item whose link signal the call raised
    pub signal: Option<String>,
    pub chats: Vec<ObjChatLaunch>,
    pub chats_ended: Vec<ObjChatStop>,
    /// side chat turns written in this call, streamed after it commits
    pub chat_messages: Vec<ObjChatMessageOut>,
    /// inside a write's transaction: cycle upkeep runs in it instead of its own
    pub in_tx: bool,
    /// the spaces this call resolved a reference in, which a repeat of its client_id must still see
    pub touched: Option<IndexSet<String>>,
    /// events written in this call, emitted after it commits
    pub events: Vec<ObjEmitted>,
    pub deliveries: Vec<ObjDelivery>,
    /// a read in one snapshot: daily upkeep it finds due waits for the read to end (`upkeep`)
    pub snapshot: bool,
    /// the spaces whose daily upkeep a snapshot read found due; it runs after the read, which then runs again
    pub upkeep: IndexSet<String>,
    /// where the current mutation's messages start in `deliveries`: a wake it triggers withholds only those
    pub delivery_mark: usize,
    batch_op: Option<usize>,
    replayed: bool,
    review_wakes: Vec<decisions::ReviewWake>,
    delivery_ends: Vec<usize>,
}

/// What a committed change publishes: its events for live watchers, and the side chats it starts, ends or streams to.
#[derive(Clone, Debug, Default)]
pub struct ObjOutbox {
    pub events: Vec<ObjEmitted>,
    pub chats: Vec<ObjChatLaunch>,
    pub chats_ended: Vec<ObjChatStop>,
    pub chat_messages: Vec<ObjChatMessageOut>,
    /// threads (`chat:<id>`) whose ordinary messages the host purges
    pub purges: Vec<String>,
}

impl ObjOutbox {
    pub fn is_empty(&self) -> bool {
        self.events.is_empty()
            && self.chats.is_empty()
            && self.chats_ended.is_empty()
            && self.chat_messages.is_empty()
            && self.purges.is_empty()
    }

    /// Its host callbacks in publishing order.
    fn frames(self) -> impl Iterator<Item = Frame> {
        self.events
            .into_iter()
            .map(Frame::Event)
            .chain(self.chats.into_iter().map(Frame::Start))
            .chain(self.chats_ended.into_iter().map(Frame::End))
            .chain(self.chat_messages.into_iter().map(Frame::Message))
            .chain(self.purges.into_iter().map(Frame::Purge))
    }
}

/// A unit whose transaction was dropped while it committed: its frames, if its writes are found.
struct Committing<'a> {
    engine: &'a Objectives,
    armed: bool,
}

impl Drop for Committing<'_> {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        if let Some(out) = self.engine.lock_committing().take() {
            self.engine
                .queue
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push_back(Frame::Uncertain(out));
        }
    }
}

/// One host callback of a committed unit, waiting in the publication queue.
#[derive(Clone, Debug)]
enum Frame {
    Uncertain(ObjOutbox),
    Event(ObjEmitted),
    Start(ObjChatLaunch),
    End(ObjChatStop),
    Message(ObjChatMessageOut),
    Purge(String),
}

impl Ctx {
    /// A copy of what the call publishes once it commits.
    pub(crate) fn outbox_copy(&self) -> ObjOutbox {
        ObjOutbox {
            events: self.events.clone(),
            chats: self.chats.clone(),
            chats_ended: self.chats_ended.clone(),
            chat_messages: self.chat_messages.clone(),
            purges: Vec::new(),
        }
    }

    /// Takes what the call publishes once it commits.
    pub fn outbox(&mut self) -> ObjOutbox {
        ObjOutbox {
            events: std::mem::take(&mut self.events),
            chats: std::mem::take(&mut self.chats),
            chats_ended: std::mem::take(&mut self.chats_ended),
            chat_messages: std::mem::take(&mut self.chat_messages),
            purges: Vec::new(),
        }
    }

    pub fn new(caller: ObjCaller) -> Self {
        Self {
            caller,
            signal: None,
            chats: Vec::new(),
            chats_ended: Vec::new(),
            chat_messages: Vec::new(),
            in_tx: false,
            touched: None,
            events: Vec::new(),
            deliveries: Vec::new(),
            snapshot: false,
            upkeep: IndexSet::new(),
            delivery_mark: 0,
            batch_op: None,
            replayed: false,
            review_wakes: Vec::new(),
            delivery_ends: Vec::new(),
        }
    }

    /// The host's own caller: `{principal: "system", kind: "human", steward: true}`.
    pub fn system() -> Self {
        Self::new(ObjCaller {
            principal: "system".into(),
            kind: ObjCallerKind::Human,
            steward: true,
            read_only: false,
        })
    }

    pub fn touch(&mut self, space: &str) {
        if let Some(t) = &mut self.touched {
            t.insert(space.to_owned());
        }
    }
}

enum ReviewReadiness {
    Off,
    Ready,
}

/// The objectives engine of one home. Units run one at a time by default.
pub struct Objectives {
    pub(crate) sql: Arc<dyn ObjSql>,
    pub(crate) host: Arc<dyn ObjHost>,
    pub limits: ObjLimits,
    /// Snapshot passes share this lock. Host work and gated reads take it exclusively before `gate`.
    exclusion: Option<tokio::sync::RwLock<()>>,
    gate: tokio::sync::Mutex<()>,
    /// committed callbacks waiting to be published, queued under `gate` and so in commit order; one leaves the queue only
    /// once its callback returned
    queue: Mutex<std::collections::VecDeque<Frame>>,
    /// held by whoever is draining `queue`
    draining: tokio::sync::Mutex<()>,
    /// what the unit holding `gate` publishes once it commits, staged before its commit: a unit cancelled while committing
    /// leaves it queued as uncertain, published only if its writes are found
    committing: Mutex<Option<ObjOutbox>>,
    /// how many drains in a row the host refused the queue's head
    refusals: Mutex<u32>,
    optional_sqlite_guards: bool,
    review_readiness: OnceLock<ReviewReadiness>,
    review_required: AtomicBool,
    reconciled_revision: Mutex<Option<u64>>,
}

type Exclusive<'a> = (
    tokio::sync::MutexGuard<'a, ()>,
    Option<tokio::sync::RwLockWriteGuard<'a, ()>>,
);

/// Drains in a row a host may refuse one callback before it is dropped, so it never holds back the rest for good.
const REFUSALS_MAX: u32 = 5;

pub fn err(code: ErrorCode, message: impl Into<String>) -> RelayError {
    RelayError::new(code, message)
}

fn enlist_error(e: RelayError) -> RelayError {
    err(
        ErrorCode::Unavailable,
        format!("the host could not enlist a message: {}", e.message),
    )
    .with_retry(1)
}

pub fn invalid(message: impl Into<String>) -> RelayError {
    RelayError::new(ErrorCode::InvalidParams, message)
}

/// Check only positions that can opt a forwarded call into review.
pub fn check_unserved_reviews(method: &str, params: &Map<String, Value>) -> Res<()> {
    fn reference(value: &Value) -> bool {
        static BATCH_REF: std::sync::LazyLock<regex::Regex> =
            std::sync::LazyLock::new(|| regex::Regex::new(r"^\$[0-9]+(?:\.[a-z_]+)?$").unwrap());
        value.as_str().is_some_and(|s| BATCH_REF.is_match(s))
    }

    fn check(method: &str, p: &Params, batch: bool) -> Res<()> {
        if matches!(
            method,
            "obj_reviews" | "obj_review_request" | "obj_review_decide"
        ) {
            return Err(err(
                ErrorCode::MethodNotFound,
                format!("unknown method {method}"),
            ));
        }
        if p.contains_key("reviews") {
            return Err(invalid("reviews is an optional boolean on supported reads"));
        }
        let set = p.get("set");
        let policy = |v: &Value| v.get("review").is_some() || (batch && reference(v));
        if p.get("settings").is_some_and(policy)
            || set.and_then(|v| v.get("settings")).is_some_and(policy)
            || (batch && method == "obj_space_update" && set.is_some_and(reference))
        {
            return Err(invalid("unknown setting review"));
        }
        if matches!(method, "obj_items" | "obj_put")
            && let Some(filter) = p.get("filter").filter(|v| !v.is_null())
        {
            if batch && reference(filter) {
                return Err(invalid("review filters are not supported here"));
            }
            if let Some(text) = filter.as_str() {
                if let Some(tree) = query::parse_obj_query(text)?.filter {
                    review::check_review_filter(&tree, false)?;
                }
            } else {
                let tree = query::check_filter(filter, OBJ_LIMITS.obj_filter_nodes as usize)?;
                review::check_review_filter(&tree, false)?;
            }
        }
        if method == "obj_batch"
            && let Some(ops) = p.get("ops").and_then(Value::as_array)
        {
            let empty = Params::new();
            for op in ops {
                let Some(name) = op.get("method").and_then(Value::as_str) else {
                    continue;
                };
                let params = op.get("params");
                let fields = params.and_then(Value::as_object).unwrap_or(&empty);
                check(name, fields, true)?;
                if params.is_some_and(reference) {
                    return Err(invalid("batch options must be explicit"));
                }
            }
        }
        Ok(())
    }

    check(method, params, false)
}

/// The next per-millisecond counter of the most recent milliseconds ids were made in, newest last.
static ID_SEQ: Mutex<Vec<(i64, u32)>> = Mutex::new(Vec::new());
const ID_SEQ_MS: usize = 64;

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn base36(mut n: u64) -> String {
    if n == 0 {
        return "0".into();
    }
    let mut out = Vec::new();
    while n > 0 {
        out.push(b"0123456789abcdefghijklmnopqrstuvwxyz"[(n % 36) as usize]);
        n /= 36;
    }
    out.reverse();
    String::from_utf8(out).unwrap_or_default()
}

/// An id sortable by creation, also within one millisecond: the time, a per-millisecond counter, then random hex. The
/// counter of a millisecond survives ids made in other milliseconds meanwhile, as when engines with their own clocks share a
/// process.
pub fn new_id(prefix: &str, now: i64) -> String {
    let seq = {
        let mut recent = ID_SEQ.lock().unwrap_or_else(|e| e.into_inner());
        let seq = match recent.iter().position(|(ms, _)| *ms == now) {
            Some(i) => recent.remove(i).1.wrapping_add(1),
            None => 0,
        };
        if recent.len() >= ID_SEQ_MS {
            recent.remove(0);
        }
        recent.push((now, seq));
        seq
    };
    let mut bytes = [0u8; 6];
    rand::thread_rng().fill_bytes(&mut bytes);
    format!(
        "{prefix}_{:0>9}{:04x}{}",
        base36(now.max(0) as u64),
        seq & 0xffff,
        hex(&bytes)
    )
}

pub fn random_token() -> String {
    let mut bytes = [0u8; 32];
    rand::thread_rng().fill_bytes(&mut bytes);
    hex(&bytes)
}

/// `new Date(ms).toISOString()` of a nullable time.
pub fn iso(ms: Option<i64>) -> Option<String> {
    ms.map(iso_ms)
}

/// `new Date(ms).toISOString()`.
pub fn iso_ms(ms: i64) -> String {
    query::iso(ms)
}

/// `JSON.parse(text)`, or `fallback` for a null or empty text.
pub fn json_or(text: Option<&str>, fallback: Value) -> Value {
    match text {
        Some(t) if !t.is_empty() => serde_json::from_str(t).unwrap_or(fallback),
        _ => fallback,
    }
}

/// `JSON.parse(text)` of a stored value, or `fallback` for a null or empty text; a text that does not parse is a storage
/// failure, never the fallback.
pub fn json_stored(text: Option<&str>, fallback: Value) -> Res<Value> {
    match text {
        Some(t) if !t.is_empty() => {
            serde_json::from_str(t).map_err(|e| sql::storage(format!("stored JSON: {e}")))
        }
        _ => Ok(fallback),
    }
}

/// `Number.isInteger(v)`: the integer, also of an integral float.
pub fn js_int(v: &Value) -> Option<i64> {
    match v {
        Value::Number(n) => n.as_i64().or_else(|| {
            n.as_f64()
                .filter(|f| f.fract() == 0.0 && f.abs() < 9.007_199_254_740_992e15)
                .map(|f| f as i64)
        }),
        _ => None,
    }
}

/// `typeof v === "number"`, finite.
pub fn js_num(v: &Value) -> Option<f64> {
    v.as_f64().filter(|f| f.is_finite())
}

/// JS truthiness.
pub fn truthy(v: &Value) -> bool {
    crate::client::truthy(v)
}

/// `String(v)` for the values JSON carries.
pub fn js_string(v: &Value) -> String {
    match v {
        Value::Null => "null".into(),
        Value::String(s) => s.clone(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => n.as_f64().map_or_else(|| n.to_string(), js_number_string),
        Value::Array(a) => a
            .iter()
            .map(|x| {
                if x.is_null() {
                    String::new()
                } else {
                    js_string(x)
                }
            })
            .collect::<Vec<_>>()
            .join(","),
        Value::Object(_) => "[object Object]".into(),
    }
}

/// `Number#toString()`: the shortest round-trip digits, in exponent form from 1e21 and below 1e-6.
pub fn js_number_string(f: f64) -> String {
    if f.is_nan() {
        return "NaN".into();
    }
    if f.is_infinite() {
        return if f > 0.0 { "Infinity" } else { "-Infinity" }.into();
    }
    if f == 0.0 {
        return "0".into();
    }
    let a = f.abs();
    if (1e-6..1e21).contains(&a) {
        return format!("{f}");
    }
    let e = format!("{f:e}");
    match e.split_once('e') {
        Some((m, x)) if !x.starts_with('-') => format!("{m}e+{x}"),
        _ => e,
    }
}

/// `Number(s)` of a string.
fn str_number(s: &str) -> f64 {
    let t = js_trim(s);
    if t.is_empty() {
        return 0.0;
    }
    for (prefix, radix) in [
        ("0x", 16),
        ("0X", 16),
        ("0o", 8),
        ("0O", 8),
        ("0b", 2),
        ("0B", 2),
    ] {
        if let Some(digits) = t.strip_prefix(prefix) {
            if digits.is_empty() || !digits.chars().all(|c| c.is_digit(radix)) {
                return f64::NAN;
            }
            return digits.chars().fold(0.0, |n, c| {
                n * f64::from(radix) + f64::from(c.to_digit(radix).unwrap_or(0))
            });
        }
    }
    match t {
        "Infinity" | "+Infinity" => return f64::INFINITY,
        "-Infinity" => return f64::NEG_INFINITY,
        _ => {}
    }
    if !t
        .chars()
        .all(|c| c.is_ascii_digit() || matches!(c, '+' | '-' | '.' | 'e' | 'E'))
    {
        return f64::NAN;
    }
    t.parse().unwrap_or(f64::NAN)
}

/// `Number(v)`.
pub fn js_to_number(v: &Value) -> f64 {
    match v {
        Value::Null => 0.0,
        Value::Bool(b) => f64::from(u8::from(*b)),
        Value::Number(n) => n.as_f64().unwrap_or(f64::NAN),
        Value::String(s) => str_number(s),
        Value::Array(_) => str_number(&js_string(v)),
        Value::Object(_) => f64::NAN,
    }
}

/// ECMAScript `WhiteSpace` or `LineTerminator`, what `String#trim` and `\s` match.
pub fn js_space(c: char) -> bool {
    matches!(
        c,
        '\t' | '\n' | '\u{b}' | '\u{c}' | '\r' | ' ' | '\u{a0}' | '\u{1680}' | '\u{2000}'
            ..='\u{200a}'
                | '\u{2028}'
                | '\u{2029}'
                | '\u{202f}'
                | '\u{205f}'
                | '\u{3000}'
                | '\u{feff}'
    )
}

/// `String#trim()`.
pub fn js_trim(s: &str) -> &str {
    s.trim_matches(js_space)
}

/// A JS string's `.length`, in UTF-16 code units.
pub fn js_len(s: &str) -> usize {
    s.encode_utf16().count()
}

/// The first `n` UTF-16 code units of `s`, one fewer where the cut would split a surrogate pair, so a cut never leaves half a
/// character.
pub fn js_slice(s: &str, n: usize) -> String {
    let mut units = 0;
    let mut out = String::new();
    for c in s.chars() {
        units += c.len_utf16();
        if units > n {
            break;
        }
        out.push(c);
    }
    out
}

/// `str(v, field, max)`: a trimmed string of at most `max` characters, non-empty unless `empty`.
pub fn str_param(v: Option<&Value>, field: &str, max: usize, empty: bool) -> Res<String> {
    let Some(Value::String(s)) = v else {
        return Err(invalid(format!("{field} is a string")));
    };
    let t = js_trim(s);
    if t.is_empty() && !empty {
        return Err(invalid(format!("{field} is empty")));
    }
    if js_len(t) > max {
        return Err(err(
            ErrorCode::TooLarge,
            format!("{field} is at most {max} characters"),
        ));
    }
    Ok(t.to_owned())
}

/// `text(v, field)`: a string of at most [`BODY_BYTES`] bytes, untrimmed.
pub fn text_param(v: Option<&Value>, field: &str) -> Res<String> {
    let Some(Value::String(s)) = v else {
        return Err(invalid(format!("{field} is a string")));
    };
    if s.len() > BODY_BYTES {
        return Err(err(
            ErrorCode::TooLarge,
            format!("{field} is at most {BODY_BYTES} bytes"),
        ));
    }
    Ok(s.clone())
}

/// The spaces a cached result depends on, as `obj_idem.spaces` holds them: `{"v": 2, "spaces": [...]}`. A bare list or
/// nothing is from before every space a result names was recorded, and so unknown.
pub(crate) fn idem_spaces(text: Option<&str>) -> Option<Vec<String>> {
    let v: Value = serde_json::from_str(text?).ok()?;
    if v.get("v") != Some(&json!(2)) {
        return None;
    }
    serde_json::from_value(v.get("spaces")?.clone()).ok()
}

pub(crate) fn idem_spaces_text<S: AsRef<str>>(spaces: impl IntoIterator<Item = S>) -> String {
    let list: Vec<String> = spaces.into_iter().map(|s| s.as_ref().to_owned()).collect();
    json!({ "v": 2, "spaces": list }).to_string()
}

fn named_ids_of(v: &Value, prefix: &str) -> IndexSet<String> {
    let mut out = IndexSet::new();
    named_ids(v, prefix, &mut out);
    out
}

/// Whether `s` is an id this engine made with `prefix` ([`new_id`]).
fn is_id(s: &str, prefix: &str) -> bool {
    s.strip_prefix(prefix)
        .and_then(|rest| rest.strip_prefix('_'))
        .is_some_and(|rest| {
            rest.len() == 25
                && rest
                    .bytes()
                    .all(|b| b.is_ascii_digit() || b.is_ascii_lowercase())
        })
}

/// Fields that hold what a person wrote, never a reference the engine resolves.
const FREE_TEXT: [&str; 20] = [
    "answer",
    "body",
    "children",
    "columns",
    "description",
    "external",
    "fields",
    "filter",
    "message",
    "meta",
    "name",
    "note",
    "q",
    "question",
    "reason",
    "request_note",
    "summary",
    "text",
    "title",
    "url",
];

/// The ids with `prefix` a value names as references, keys too: never inside a field of free text, nor inside what
/// redaction already hid (`{hidden: true}`).
fn named_ids(v: &Value, prefix: &str, out: &mut IndexSet<String>) {
    match v {
        Value::String(s) if is_id(s, prefix) => {
            out.insert(s.clone());
        }
        Value::Array(a) => a.iter().for_each(|x| named_ids(x, prefix, out)),
        Value::Object(o) if o.get("hidden") == Some(&Value::Bool(true)) => {}
        Value::Object(o) => {
            for (k, x) in o {
                if is_id(k, prefix) {
                    out.insert(k.clone());
                }
                let verdict = k == "comment"
                    && x.is_string()
                    && (o.contains_key("request_seq")
                        || (o.contains_key("decision") && o.contains_key("review")));
                if !verdict && !FREE_TEXT.contains(&k.as_str()) {
                    named_ids(x, prefix, out);
                }
            }
        }
        _ => {}
    }
}

/// Whether every string of a call's params, keys too, is free of U+0000. A Rust string holds no unpaired surrogate: JSON
/// that escapes one does not parse, and its host answers that `invalid_params`.
fn well_formed(params: &Params) -> bool {
    fn ok(v: &Value) -> bool {
        match v {
            Value::String(s) => !s.contains('\0'),
            Value::Array(a) => a.iter().all(ok),
            Value::Object(o) => o.iter().all(|(k, x)| !k.contains('\0') && ok(x)),
            _ => true,
        }
    }
    params.iter().all(|(k, v)| !k.contains('\0') && ok(v))
}

/// What the host reports of an ask it was to send (`obj_ask_sent`).
#[derive(Clone, Debug, PartialEq)]
pub enum AskSent {
    Sent { message: String, to: Option<String> },
    Failed { error: String },
}

/// An item a reference resolved to, with its space and the caller's role there.
#[derive(Clone, Debug)]
pub struct Found {
    pub item: ItemRow,
    pub space: Space,
    pub role: ObjRole,
}

impl Objectives {
    pub fn new(sql: Arc<dyn ObjSql>, host: Arc<dyn ObjHost>, limits: Option<ObjLimits>) -> Self {
        Self {
            sql: Arc::new(sql::Classified(sql)),
            host,
            limits: limits.unwrap_or(OBJ_LIMITS),
            exclusion: None,
            gate: tokio::sync::Mutex::new(()),
            queue: Mutex::new(std::collections::VecDeque::new()),
            draining: tokio::sync::Mutex::new(()),
            committing: Mutex::new(None),
            refusals: Mutex::new(0),
            optional_sqlite_guards: false,
            review_readiness: OnceLock::new(),
            review_required: AtomicBool::new(false),
            reconciled_revision: Mutex::new(None),
        }
    }

    /// Allows [`OBJ_CONCURRENT_READS`], ask polls and chat permission checks on capable stores to overlap one another
    /// and the writer. Host lookups must be safe to run concurrently and keep caller state isolated. Reads may see a
    /// commit before its callbacks queue.
    pub fn with_concurrent_reads(mut self) -> Self {
        self.exclusion = Some(tokio::sync::RwLock::new(()));
        self
    }

    pub fn sql(&self) -> &dyn ObjSql {
        self.sql.as_ref()
    }

    pub fn host(&self) -> &dyn ObjHost {
        self.host.as_ref()
    }

    /// Keep ordinary service when SQLite guard work fails and rolls back cleanly.
    pub fn with_optional_sqlite_guards(mut self) -> Self {
        self.optional_sqlite_guards = true;
        self
    }

    fn guard_mode(&self) -> schema::GuardMode {
        if self.sql.dialect() == Dialect::Sqlite
            && self.host.sqlite_review_guards()
            && self.sql.supports_sqlite_review_guards()
        {
            schema::GuardMode::Sqlite
        } else {
            schema::GuardMode::Off
        }
    }

    fn structural_readiness(&self, check: &schema::GuardCheck) -> ReviewReadiness {
        let guards = match self.sql.dialect() {
            Dialect::Sqlite => matches!(check, schema::GuardCheck::Verified),
            Dialect::Postgres => self.host.test_only_unguarded_postgres_reviews(),
        };
        if guards
            && self.host.serve_reviews()
            && self.host.review_host().is_some()
            && self.sql.snapshots()
            && self.sql.in_transaction() == Some(false)
            && self.sql.in_write_transaction() == Some(false)
            && crate::OBJ_PARTS.contains(&"objectives.wake")
        {
            ReviewReadiness::Ready
        } else {
            ReviewReadiness::Off
        }
    }

    /// Migrate before exposing the engine. A settled probe failure leaves admission retryable.
    pub async fn migrate(&self) -> Res<()> {
        let check = match schema::open_writer(self.sql(), self.guard_mode()).await? {
            schema::GuardCheck::Off if self.host.sqlite_review_guards() => {
                schema::GuardCheck::Failed(sql::storage("SQLite review guards unavailable"))
            }
            check => check,
        };
        if let schema::GuardCheck::Failed(e) = check {
            if self.optional_sqlite_guards && !self.reviews_enabled() {
                return Ok(());
            }
            return Err(e);
        }
        let readiness = self.structural_readiness(&check);
        if matches!(readiness, ReviewReadiness::Ready) {
            let host = self.review_facts()?;
            let _pin = host.pin().await.map_err(lookup_error)?;
            host.identity_revision().map_err(lookup_error)?;
        }
        let _ = self.review_readiness.set(readiness);
        Ok(())
    }

    pub fn reviews_enabled(&self) -> bool {
        matches!(self.review_readiness.get(), Some(ReviewReadiness::Ready))
    }

    async fn check_writer(&self, ctx: &Ctx, own: bool) -> Res<()> {
        if self.reviews_enabled() {
            self.review_write(ctx)?;
            let mode = self.guard_mode();
            if self.sql.dialect() == Dialect::Sqlite && mode != schema::GuardMode::Sqlite {
                return Err(sql::storage("SQLite review guards unavailable"));
            }
            return schema::verify_marked(self.sql(), mode).await;
        }
        if !self.review_required.load(Ordering::Acquire) {
            if sql::one(
                self.sql(),
                "SELECT 1 FROM obj_review_policy WHERE space = ''",
                &[],
            )
            .await?
            .is_none()
            {
                return Ok(());
            }
            // A marker seen inside an enclosing transaction could still roll back.
            if own {
                self.review_required.store(true, Ordering::Release);
            }
        }
        Err(err(
            ErrorCode::Unavailable,
            "this home requires review support",
        ))
    }

    pub(in crate::engine) async fn pin_reviews(
        &self,
    ) -> Res<(Option<Box<dyn ReviewPin>>, Option<u64>)> {
        match self.host.review_host() {
            Some(host) => {
                let pin = host.pin().await.map_err(lookup_error)?;
                let revision = host.identity_revision().map_err(lookup_error)?;
                Ok((Some(pin), Some(revision)))
            }
            None if self.reviews_enabled() => {
                Err(err(ErrorCode::Unavailable, "review identities unavailable"))
            }
            None => Ok((None, None)),
        }
    }

    fn check_revision(&self, expected: Option<u64>) -> Res<()> {
        if let Some(expected) = expected
            && self
                .review_facts()?
                .identity_revision()
                .map_err(lookup_error)?
                != expected
        {
            return Err(err(
                ErrorCode::Unavailable,
                "review identities changed during the transaction",
            ));
        }
        Ok(())
    }

    async fn reconcile_host(&self, revision: u64) -> Res<()> {
        let cached = || {
            self.reconciled_revision
                .lock()
                .unwrap_or_else(|e| e.into_inner())
        };
        if *cached() == Some(revision) {
            return Ok(());
        }
        let _gate = self.gate.lock().await;
        if *cached() == Some(revision) {
            return Ok(());
        }
        if self.sql.in_transaction() != Some(false) {
            return Err(sql::storage("identity reconciliation needs its own writer"));
        }
        let mut ctx = Ctx::system();
        ctx.in_tx = true;
        let local = &mut ctx;
        self.transact(Box::pin(async move {
            self.check_revision(Some(revision))?;
            let write = self.review_write(local)?;
            self.reconcile_rounds(&write, local, Scope::All).await?;
            self.deliver(local).await?;
            self.check_revision(Some(revision))?;
            self.stage(local);
            Ok(Value::Null)
        }))
        .await?;
        self.enqueue(ctx.outbox());
        *cached() = Some(revision);
        Ok(())
    }

    /// The host holds the exclusive directory barrier and publishes the outbox only on commit.
    pub async fn identity_changed_in_tx(&self, ids: &[String]) -> Res<ObjOutbox> {
        self.identity_delta(Some(ids), None).await
    }

    /// Reconcile all outstanding rounds when the directory change has no bounded set of ids.
    pub async fn all_identities_changed_in_tx(&self) -> Res<ObjOutbox> {
        self.identity_delta(None, None).await
    }

    /// Invoke on both sides of a binding change, in the same writer.
    pub async fn controller_changed_in_tx(&self, principal: &str) -> Res<ObjOutbox> {
        self.identity_delta(Some(&[principal.to_owned()]), Some(principal))
            .await
    }

    async fn identity_delta(
        &self,
        ids: Option<&[String]>,
        binding: Option<&str>,
    ) -> Res<ObjOutbox> {
        if ids.is_some_and(|ids| ids.is_empty())
            || (!self.reviews_enabled() && self.host.review_host().is_none())
        {
            return Ok(ObjOutbox::default());
        }
        let mut ctx = Ctx::system();
        ctx.in_tx = true;
        let write = self.review_write(&ctx)?;
        let host = self.review_facts()?;
        let revision = host.identity_revision().map_err(lookup_error)?;
        if let Some(id) = binding {
            self.rebind_holders(&write, id).await?;
        }
        if self.reviews_enabled() {
            let changed = match ids {
                Some(ids) => Self::affected_identities(host, ids).await?,
                None => None,
            };
            let scope = changed.as_deref().map_or(Scope::All, Scope::Identities);
            self.reconcile_rounds(&write, &mut ctx, scope).await?;
            self.deliver(&mut ctx).await?;
        }
        self.check_revision(Some(revision))?;
        Ok(ctx.outbox())
    }

    async fn affected_identities(
        host: &dyn ReviewHost,
        ids: &[String],
    ) -> Res<Option<Vec<String>>> {
        let mut seen: IndexSet<String> = ids.iter().cloned().collect();
        let mut changed: Vec<_> = seen.iter().cloned().collect();
        let mut start = 0;
        while start < changed.len() {
            let Some(below) = host
                .descendants(&changed[start..])
                .await
                .map_err(lookup_error)?
            else {
                return Ok(None);
            };
            start = changed.len();
            changed.extend(below.into_iter().filter(|id| seen.insert(id.clone())));
        }
        Ok(Some(changed))
    }

    /// Runs `work` alone, excluding even concurrent reads, in a transaction when `write`, else in one read.
    pub async fn exclusive<'a>(
        &'a self,
        write: bool,
        work: BoxFuture<'a, Res<Value>>,
    ) -> Res<Value> {
        self.exclusive_held(write, work).await.0
    }

    async fn snapshot_reader(
        &self,
    ) -> Option<(&dyn SnapshotReader, tokio::sync::RwLockReadGuard<'_, ()>)> {
        let lock = self.exclusion.as_ref()?;
        if !self.sql.snapshots() || self.sql.in_transaction() != Some(false) {
            return None;
        }
        let reader = self.sql.concurrent_reader()?;
        Some((reader, lock.read().await))
    }

    async fn lookup<'a>(&'a self, work: sql::TxWork<'a>) -> Res<Value> {
        if let Some((reader, _shared)) = self.snapshot_reader().await {
            reader.read_only(work).await
        } else {
            self.exclusive(false, work).await
        }
    }

    /// [`Objectives::exclusive`], answering also the engine gate it still holds, so the caller queues what the work committed
    /// before another unit can commit.
    pub(crate) async fn exclusive_held<'s: 'a, 'a>(
        &'s self,
        write: bool,
        work: BoxFuture<'a, Res<Value>>,
    ) -> (Res<Value>, Exclusive<'s>) {
        let exclusion = match &self.exclusion {
            Some(lock) => Some(lock.write().await),
            None => None,
        };
        let (out, gate) = self.gated(write, work).await;
        (out, (gate, exclusion))
    }

    async fn gated<'s: 'a, 'a>(
        &'s self,
        write: bool,
        work: BoxFuture<'a, Res<Value>>,
    ) -> (Res<Value>, tokio::sync::MutexGuard<'s, ()>) {
        let gate = self.gate.lock().await;
        let out = if write {
            self.transact(work).await
        } else {
            self.sql.read(work).await
        };
        (out, gate)
    }

    async fn transact<'a>(&'a self, work: sql::TxWork<'a>) -> Res<Value> {
        let mut guard = Committing {
            engine: self,
            armed: true,
        };
        let out = self.sql.transaction(work).await;
        guard.armed = false;
        self.lock_committing().take();
        out
    }

    fn lock_committing(&self) -> std::sync::MutexGuard<'_, Option<ObjOutbox>> {
        self.committing.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Stages what the unit's work publishes, as its last step before the commit.
    pub(crate) fn stage(&self, ctx: &Ctx) {
        *self.lock_committing() = Some(ctx.outbox_copy());
    }

    /// Whether an uncertain unit committed: its first event is stored, its first chat message stored as shown, or else its first
    /// stopped chat ended or its first purged chat marked purged.
    async fn committed(&self, out: &ObjOutbox) -> Res<bool> {
        if let Some(e) = out.events.first() {
            return Ok(sql::one(
                self.sql(),
                "SELECT 1 AS one FROM obj_events WHERE space = ? AND seq = ? AND id = ?",
                &sql_args![&e.space, e.seq, &e.event.id],
            )
            .await?
            .is_some());
        }
        if let Some(m) = out.chat_messages.first() {
            let seq = m.message.get("seq").and_then(Value::as_i64).unwrap_or(-1);
            return Ok(sql::one(
                self.sql(),
                "SELECT 1 AS one FROM obj_chat_messages WHERE chat = ? AND seq = ? AND from_kind IN ('human', 'chat')",
                &sql_args![&m.chat, seq],
            )
            .await?
            .is_some());
        }
        if let Some(stop) = out.chats_ended.first() {
            return Ok(sql::one(
                self.sql(),
                "SELECT 1 AS one FROM obj_chats WHERE id = ? AND ended_at IS NOT NULL",
                &sql_args![&stop.chat],
            )
            .await?
            .is_some());
        }
        if let Some(thread) = out.purges.first() {
            let chat = thread.strip_prefix("chat:").unwrap_or(thread);
            return Ok(sql::one(
                self.sql(),
                "SELECT 1 AS one FROM obj_chats WHERE id = ? AND purged_at IS NOT NULL",
                &sql_args![chat],
            )
            .await?
            .is_some());
        }
        Ok(true)
    }

    /// Queues what a committed unit publishes. Called while the unit still holds the engine gate, so the queue is in commit
    /// order.
    pub(crate) fn enqueue(&self, out: ObjOutbox) {
        self.queue
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .extend(out.frames());
    }

    /// The host holds the exclusive directory barrier until all committed effects are queued.
    pub fn enqueue_committed(&self, out: ObjOutbox) {
        self.enqueue(out);
    }

    /// Publishes the queue in order, each callback leaving it only once it returned: a drainer cancelled during a callback
    /// leaves that callback at the head, and the next drainer makes it again, so a callback may come twice (an event's
    /// `seq` and a chat message's `seq` let a host drop the repeat) but never goes missing or out of order. Whoever finds
    /// the queue being drained leaves its work to the drainer, so no engine lock is held while host callbacks run and a
    /// callback may call the engine again. A host whose drainer was cancelled calls [`Objectives::flush`] to go on.
    pub(crate) async fn drain(&self) {
        loop {
            let Ok(draining) = self.draining.try_lock() else {
                return;
            };
            loop {
                let next = self
                    .queue
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .front()
                    .cloned();
                let Some(frame) = next else { break };
                if let Frame::Uncertain(out) = frame {
                    let Ok(done) = self.committed(&out).await else {
                        return;
                    };
                    let mut queue = self.queue.lock().unwrap_or_else(|e| e.into_inner());
                    queue.pop_front();
                    if done {
                        let frames: Vec<Frame> = out.frames().collect();
                        for f in frames.into_iter().rev() {
                            queue.push_front(f);
                        }
                    }
                    continue;
                }
                if let Err(e) = self.publish_frame(frame).await {
                    let mut refusals = self.refusals.lock().unwrap_or_else(|e| e.into_inner());
                    *refusals += 1;
                    if *refusals < REFUSALS_MAX {
                        return;
                    }
                    *refusals = 0;
                    tracing::warn!(error = %e.message, "objectives: a host refused a publication callback {REFUSALS_MAX} times; it is dropped");
                }
                *self.refusals.lock().unwrap_or_else(|e| e.into_inner()) = 0;
                self.queue
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .pop_front();
            }
            drop(draining);
            if self
                .queue
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .is_empty()
            {
                return;
            }
        }
    }

    /// Runs one `obj_*` method for `caller`.
    pub async fn call(&self, caller: &ObjCaller, method: &str, params: Value) -> Res<Value> {
        if !OBJ_METHODS.contains(&method)
            || (method.starts_with("obj_review") && !self.reviews_enabled())
        {
            return Err(err(
                ErrorCode::MethodNotFound,
                format!("unknown method {method}"),
            ));
        }
        let Value::Object(params) = params else {
            return Err(invalid("params is an object"));
        };
        let params = query::js_ordered_map(params);
        if !well_formed(&params) {
            return Err(invalid("a string holds U+0000 or an unpaired surrogate"));
        }
        let mutating = OBJ_MUTATING.contains(&method);
        if mutating && caller.read_only {
            return Err(err(
                ErrorCode::Unauthorized,
                "this session only reads objectives",
            ));
        }
        let (pin, revision) = self.pin_reviews().await?;
        let out = Box::pin(self.call_pinned(caller, method, params, mutating, revision)).await;
        drop(pin);
        self.drain().await;
        out
    }

    async fn call_pinned(
        &self,
        caller: &ObjCaller,
        method: &str,
        params: Params,
        mutating: bool,
        revision: Option<u64>,
    ) -> Res<Value> {
        if self.reviews_enabled() {
            let expected = revision.ok_or_else(|| sql::storage("missing review revision"))?;
            Box::pin(self.reconcile_host(expected)).await?;
        }
        let mut ctx = Ctx::new(caller.clone());
        ctx.in_tx = mutating;
        ctx.snapshot = !mutating && self.sql.snapshots();
        let mut out = self
            .unit(&mut ctx, method, params.clone(), mutating, revision)
            .await;
        let failed = out.as_ref().err().cloned();
        let mut passes = 0;
        while !ctx.upkeep.is_empty() {
            for space in std::mem::take(&mut ctx.upkeep) {
                if let Err(e) = self.upkeep(&ctx.caller, &space, revision).await {
                    return Err(failed.unwrap_or(e));
                }
            }
            passes += 1;
            if failed.is_some() || passes > 3 {
                if out.is_ok()
                    && self.reviews_enabled()
                    && matches!(
                        method,
                        "obj_reviews" | "obj_get" | "obj_items" | "obj_spaces" | "obj_context"
                    )
                {
                    return Err(err(
                        ErrorCode::Unavailable,
                        "review read needs fresh upkeep",
                    ));
                }
                break;
            }
            out = self
                .unit(&mut ctx, method, params.clone(), false, revision)
                .await;
        }
        match failed {
            Some(e) => Err(e),
            None => out,
        }
    }

    /// One pass of a call. A gated read queues even on failure, since its upkeep can commit independently.
    async fn unit(
        &self,
        ctx: &mut Ctx,
        method: &str,
        params: Params,
        mutating: bool,
        revision: Option<u64>,
    ) -> Res<Value> {
        if !mutating {
            if ctx.snapshot
                && OBJ_CONCURRENT_READS.contains(&method)
                && let Some((reader, _shared)) = self.snapshot_reader().await
            {
                let out = reader
                    .read_only(self.read_pass(ctx, method, params, revision))
                    .await;
                if !ctx.outbox().is_empty()
                    || !ctx.deliveries.is_empty()
                    || !ctx.review_wakes.is_empty()
                {
                    ctx.review_wakes.clear();
                    ctx.deliveries.clear();
                    return Err(sql::storage("snapshot read produced side effects"));
                }
                return out;
            }
            let (out, gate) = self
                .exclusive_held(false, self.read_pass(ctx, method, params, revision))
                .await;
            self.enqueue(ctx.outbox());
            drop(gate);
            return out;
        }
        let own = self.sql.in_transaction() == Some(false);
        let ctx_ref = &mut *ctx;
        let (out, gate) = self
            .gated(
                true,
                Box::pin(async move {
                    self.check_writer(ctx_ref, own).await?;
                    self.check_revision(revision)?;
                    let mut out = self.idempotent(ctx_ref, method, params).await?;
                    self.deliver_result(ctx_ref, &mut out).await?;
                    self.check_revision(revision)?;
                    self.stage(ctx_ref);
                    Ok(out)
                }),
            )
            .await;
        if out.is_ok() {
            self.enqueue(ctx.outbox());
        } else {
            ctx.outbox();
        }
        drop(gate);
        out
    }

    fn read_pass<'a>(
        &'a self,
        ctx: &'a mut Ctx,
        method: &'a str,
        params: Params,
        revision: Option<u64>,
    ) -> sql::TxWork<'a> {
        Box::pin(async move {
            self.check_revision(revision)?;
            let out = self.dispatch(ctx, method, params).await;
            self.check_revision(revision)?;
            out
        })
    }

    /// A space's daily upkeep that a read found due, in a transaction of its own before the read runs again.
    async fn upkeep(&self, caller: &ObjCaller, space: &str, revision: Option<u64>) -> Res<()> {
        let mut local = Ctx::new(caller.clone());
        local.in_tx = true;
        let local_ref = &mut local;
        let (out, gate) = self
            .gated(
                true,
                Box::pin(async move {
                    self.check_revision(revision)?;
                    let fresh = self.space_fresh(space).await?;
                    self.maintain(local_ref, &fresh).await?;
                    self.deliver(local_ref).await?;
                    self.check_revision(revision)?;
                    self.stage(local_ref);
                    Ok(Value::Null)
                }),
            )
            .await;
        if out.is_ok() {
            self.enqueue(local.outbox());
        }
        drop(gate);
        out.map(|_| ())
    }

    /// A mutating method under its caller's `client_id`: a repeat within a day answers the first result.
    fn idempotent<'b>(
        &'b self,
        ctx: &'b mut Ctx,
        method: &'b str,
        params: Params,
    ) -> BoxFuture<'b, Res<Value>> {
        Box::pin(self.idempotent_now(ctx, method, params))
    }

    async fn idempotent_now(&self, ctx: &mut Ctx, method: &str, mut params: Params) -> Res<Value> {
        if method.starts_with("obj_review") && !self.reviews_enabled() {
            return Err(err(
                ErrorCode::MethodNotFound,
                format!("unknown method {method}"),
            ));
        }
        let Some(client_id) = params.get("client_id").cloned() else {
            return self.dispatch(ctx, method, params).await;
        };
        let client_id = match client_id {
            Value::String(s) if !s.is_empty() && js_len(&s) <= 128 => s,
            _ => return Err(invalid("client_id is 1 to 128 characters")),
        };
        params.shift_remove("client_id");
        let hash = self.host.hash(&query::js_stringify(&json!([
            method,
            Value::Object(params.clone())
        ])));
        let now = self.host.now();
        let seen = sql::one(
            self.sql(),
            "SELECT payload_hash, result, created_at, spaces FROM obj_idem WHERE caller = ? AND client_id = ?",
            &sql_args![&ctx.caller.principal, &client_id],
        )
        .await?;
        if let Some(seen) = seen.filter(|s| {
            s.int("created_at")
                .is_ok_and(|at| at > now - IDEMPOTENCY_MS)
        }) {
            let launcher = method == "obj_chat_reply" || method == "obj_chat_state";
            let checked = ctx.caller.principal != "system" && !launcher;
            let spaces = match idem_spaces(seen.opt_str("spaces")?.as_deref()) {
                Some(spaces) => spaces,
                None if checked => {
                    return Err(err(ErrorCode::NotFound, "no such item or space"));
                }
                None => Vec::new(),
            };
            if seen.str("payload_hash")? != hash {
                return Err(invalid(format!(
                    "client_id {client_id} was already used for a different call"
                )));
            }
            for space in &spaces {
                ctx.touch(space);
            }
            if checked {
                for space in &spaces {
                    if !self.sees(&ctx.caller, space).await? {
                        return Err(err(ErrorCode::NotFound, "no such item or space"));
                    }
                }
            }
            let mut cached: Value = serde_json::from_str(&seen.str("result")?)
                .map_err(|e| sql::storage(format!("obj_idem result: {e}")))?;
            if ctx.caller.principal != "system" {
                self.reader_replay(&ctx.caller, &mut cached).await?;
            }
            if checked {
                let mut chats = IndexSet::new();
                named_ids(&Value::Object(params.clone()), "chat", &mut chats);
                named_ids(&cached, "chat", &mut chats);
                for chat in chats {
                    self.chat_row(ctx, &Value::from(chat), true).await?;
                }
            }
            ctx.replayed = true;
            return Ok(match (method, cached) {
                ("obj_ask" | "obj_chat_send", Value::Object(mut m)) => {
                    m.insert("duplicate".into(), true.into());
                    Value::Object(m)
                }
                (_, cached) => cached,
            });
        }
        let events_mark = ctx.events.len();
        let wake_mark = ctx.review_wakes.len();
        let outer = ctx.touched.replace(IndexSet::new());
        let result = self.dispatch(ctx, method, params.clone()).await;
        let inner = std::mem::replace(&mut ctx.touched, outer).unwrap_or_default();
        if let Some(outer) = &mut ctx.touched {
            outer.extend(inner.iter().cloned());
        }
        let result = result?;
        let mut spaces = inner;
        spaces.extend(ctx.events[events_mark..].iter().map(|e| e.space.clone()));
        self.spaces_named(Some(&ctx.caller), &result, &mut spaces)
            .await?;
        let saved = ctx.touched.take();
        let named = self.named_spaces(ctx, &params).await;
        ctx.touched = saved;
        spaces.extend(named?);
        if let Some(outer) = &mut ctx.touched {
            outer.extend(spaces.iter().cloned());
        }
        let spaces: Vec<String> = spaces.into_iter().collect();
        let insert = match self.sql.dialect() {
            Dialect::Sqlite => {
                "INSERT OR REPLACE INTO obj_idem (caller, client_id, payload_hash, result, created_at, spaces) VALUES (?, ?, ?, ?, ?, ?)"
            }
            Dialect::Postgres => {
                "INSERT INTO obj_idem (caller, client_id, payload_hash, result, created_at, spaces) VALUES (?, ?, ?, ?, ?, ?) ON CONFLICT (caller, client_id) DO UPDATE SET payload_hash = excluded.payload_hash, result = excluded.result, created_at = excluded.created_at, spaces = excluded.spaces"
            }
        };
        self.sql
            .all(
                insert,
                &sql_args![
                    &ctx.caller.principal,
                    &client_id,
                    hash,
                    result.to_string(),
                    now,
                    idem_spaces_text(&spaces)
                ],
            )
            .await?;
        for wake in &mut ctx.review_wakes[wake_mark..] {
            wake.keys.insert(client_id.clone(), method == "obj_batch");
        }
        Ok(result)
    }

    /// The spaces of every item, space, chat, comment, relation, link, notification and record a value names by id: what a
    /// cached result depends on.
    pub(crate) fn spaces_named<'b>(
        &'b self,
        reader: Option<&'b ObjCaller>,
        v: &'b Value,
        out: &'b mut IndexSet<String>,
    ) -> BoxFuture<'b, Res<()>> {
        Box::pin(self.spaces_named_now(reader, v, out))
    }

    async fn spaces_named_now(
        &self,
        reader: Option<&ObjCaller>,
        v: &Value,
        out: &mut IndexSet<String>,
    ) -> Res<()> {
        let mut items = IndexSet::new();
        named_ids(v, "obj", &mut items);
        if let Some(reader) = reader {
            for id in items.clone() {
                for r in self
                    .sql
                    .all(
                        "SELECT DISTINCT p.space AS space FROM obj_initiative_projects ip JOIN obj_items p ON p.id = ip.project WHERE ip.initiative = ? ORDER BY p.space",
                        &sql_args![&id],
                    )
                    .await?
                {
                    let space = r.str("space")?;
                    if self.sees(reader, &space).await? {
                        out.insert(space);
                    }
                }
            }
        }
        for id in named_ids_of(v, "spc") {
            if self.space_by_id(&id).await?.is_some() {
                out.insert(id);
            }
        }
        for (prefix, table) in [
            ("chat", "obj_chats"),
            ("cmt", "obj_comments"),
            ("lnk", "obj_links"),
            ("ntf", "obj_notifs"),
        ] {
            for id in named_ids_of(v, prefix) {
                let q = format!("SELECT space FROM {table} WHERE id = ?");
                if let Some(row) = sql::one(self.sql(), &q, &sql_args![&id]).await? {
                    out.extend(row.opt_str("space")?);
                }
            }
        }
        for id in named_ids_of(v, "rel") {
            if let Some(row) = sql::one(
                self.sql(),
                "SELECT src, dst FROM obj_relations WHERE id = ?",
                &sql_args![&id],
            )
            .await?
                && let Some(reader) = reader
            {
                for end in [row.str("src")?, row.str("dst")?] {
                    if self.readable(reader, &end).await? {
                        items.insert(end);
                    }
                }
            }
        }
        for prefix in ["lbl", "cyc", "ms", "viw", "tpl", "upd", "rec"] {
            for id in named_ids_of(v, prefix) {
                if let Some(row) = sql::one(
                    self.sql(),
                    "SELECT space, item FROM obj_records WHERE id = ?",
                    &sql_args![&id],
                )
                .await?
                {
                    out.extend(row.opt_str("space")?);
                    items.extend(row.opt_str("item")?);
                }
            }
        }
        for id in items {
            if let Some(row) = self.item_row(&id).await? {
                out.insert(row.space);
            }
        }
        Ok(())
    }

    /// A cached result as its caller may read it now: every space view in it keeps its roster only for a current admin,
    /// and every saved view it names must still be the caller's or shared, or the replay is `not_found`.
    async fn reader_replay(&self, caller: &ObjCaller, cached: &mut Value) -> Res<()> {
        for id in named_ids_of(cached, "viw") {
            let Some(row) = sql::one(
                self.sql(),
                "SELECT space, data FROM obj_records WHERE id = ?",
                &sql_args![&id],
            )
            .await?
            else {
                continue;
            };
            let d = json_or(row.opt_str("data")?.as_deref(), json!({}));
            let mine = d.get("owner").and_then(Value::as_str) == Some(caller.principal.as_str());
            let shared =
                d.get("shared") == Some(&Value::Bool(true)) && row.opt_str("space")?.is_some();
            if !mine && !shared {
                return Err(err(ErrorCode::NotFound, "no such item or space"));
            }
        }
        let mut stack = vec![cached];
        while let Some(v) = stack.pop() {
            match v {
                Value::Array(a) => stack.extend(a.iter_mut()),
                Value::Object(o) => {
                    if o.contains_key("members")
                        && let Some(id) = o
                            .get("id")
                            .and_then(Value::as_str)
                            .filter(|id| is_id(id, "spc"))
                    {
                        let role = match self.space_by_id(id).await? {
                            Some(space) => self.role_of(caller, &space).await?,
                            None => None,
                        };
                        if role != Some(ObjRole::Admin) {
                            o.shift_remove("members");
                        }
                    }
                    stack.extend(
                        o.iter_mut()
                            .filter(|(k, _)| !FREE_TEXT.contains(&k.as_str()))
                            .map(|(_, v)| v),
                    );
                }
                _ => {}
            }
        }
        Ok(())
    }

    /// The spaces a call's own references name: its space, item, parent and chat. A reference that does not resolve names none.
    fn named_spaces<'b>(
        &'b self,
        ctx: &'b mut Ctx,
        p: &'b Params,
    ) -> BoxFuture<'b, Res<Vec<String>>> {
        Box::pin(self.named_spaces_now(ctx, p))
    }

    async fn named_spaces_now(&self, ctx: &mut Ctx, p: &Params) -> Res<Vec<String>> {
        let mut out = Vec::new();
        fn keep(r: Res<Option<String>>, out: &mut Vec<String>) -> Res<()> {
            match r {
                Ok(Some(id)) => out.push(id),
                Err(e) if sql::is_storage(&e) => return Err(e),
                _ => {}
            }
            Ok(())
        }
        if matches!(p.get("topic"), Some(Value::String(_))) {
            return Ok(out);
        }
        if let Some(space) = p.get("space").filter(|v| !v.is_null()) {
            keep(
                self.space(ctx, space).await.map(|(s, _)| Some(s.row.id)),
                &mut out,
            )?;
        }
        for key in ["item", "parent"] {
            if let Some(v @ Value::String(_)) = p.get(key) {
                keep(
                    self.item(ctx, v, "item")
                        .await
                        .map(|f| Some(f.space.row.id)),
                    &mut out,
                )?;
            }
        }
        if let Some(Value::String(chat)) = p.get("chat") {
            let row = sql::one(
                self.sql(),
                "SELECT space FROM obj_chats WHERE id = ?",
                &sql_args![chat],
            )
            .await?;
            keep(row.map(|r| r.str("space")).transpose(), &mut out)?;
        }
        Ok(out)
    }

    /// The messages of a change, written in its transaction.
    async fn deliver(&self, ctx: &mut Ctx) -> Res<()> {
        let mut out = Value::Null;
        Box::pin(self.deliver_result(ctx, &mut out)).await
    }

    async fn deliver_result(&self, ctx: &mut Ctx, out: &mut Value) -> Res<()> {
        let mut deliveries = std::mem::take(&mut ctx.deliveries)
            .into_iter()
            .enumerate()
            .peekable();
        for wake in std::mem::take(&mut ctx.review_wakes) {
            while let Some((index, d)) = deliveries.next_if(|(i, _)| *i < wake.delivery) {
                self.deliver_event(ctx, index, d).await?;
            }
            if let Err(e) = Box::pin(self.finish_review_wake(ctx, &wake, out)).await {
                return Err(match wake.op {
                    Some(op) => decisions::op_error(e, op),
                    None => e,
                });
            }
        }
        for (index, d) in deliveries {
            self.deliver_event(ctx, index, d).await?;
        }
        Ok(())
    }

    async fn deliver_event(&self, ctx: &Ctx, index: usize, d: ObjDelivery) -> Res<()> {
        let result = if self.reviews_enabled() {
            Box::pin(self.deliver_checked(ctx, d)).await
        } else {
            self.host.deliver(d).await.map_err(enlist_error)
        };
        result.map_err(
            |e| match ctx.delivery_ends.iter().position(|end| index < *end) {
                Some(op) => decisions::op_error(e, op),
                None => e,
            },
        )
    }

    /// A committed change's events, for live watchers, and the side chats it starts or ends.
    /// Publishes what a committed change wrote; a host that ran an engine method inside its own transaction calls it after
    /// that transaction commits. It is queued behind what the engine committed before.
    pub async fn publish(&self, out: ObjOutbox) {
        self.enqueue(out);
        self.drain().await;
    }

    /// Publishes whatever committed work is still queued, as after a drainer was cancelled.
    pub async fn flush(&self) {
        self.drain().await;
    }

    async fn publish_frame(&self, frame: Frame) -> Result<(), RelayError> {
        match frame {
            Frame::Event(e) => self.host.emit(e).await,
            Frame::Start(c) => self.host.start_chat(c).await,
            Frame::End(c) => self.host.end_chat(c).await,
            Frame::Message(m) => self.host.chat_message(m).await,
            Frame::Purge(thread) => self.host.purge_thread(&thread).await,
            Frame::Uncertain(_) => Ok(()),
        }
    }

    pub(crate) fn dispatch<'a>(
        &'a self,
        ctx: &'a mut Ctx,
        method: &'a str,
        p: Params,
    ) -> BoxFuture<'a, Res<Value>> {
        Box::pin(async move {
            let enabled = self.reviews_enabled();
            if method.starts_with("obj_review") && !enabled {
                return Err(err(
                    ErrorCode::MethodNotFound,
                    format!("unknown method {method}"),
                ));
            }
            if let Some(value) = p.get("reviews")
                && (!enabled
                    || !matches!(
                        method,
                        "obj_get" | "obj_items" | "obj_spaces" | "obj_context"
                    )
                    || !value.is_boolean())
            {
                return Err(invalid("reviews is an optional boolean on supported reads"));
            }
            match method {
                "obj_reviews" => Box::pin(self.review_list(ctx, &p)).await,
                "obj_review_request" | "obj_review_decide" => {
                    let write = self.review_write(ctx)?;
                    Box::pin(self.review_mutation(&write, ctx, method, &p)).await
                }
                "obj_spaces" => self.spaces(ctx, &p).await,
                "obj_space_create" => self.space_create(ctx, &p).await,
                "obj_space_update" => self.space_update(ctx, &p).await,
                "obj_space_member" => self.space_member(ctx, &p).await,
                "obj_create" => self.create(ctx, &p).await,
                "obj_update" => self.update(ctx, &p).await,
                "obj_get" => self.get(ctx, &p).await,
                "obj_items" => self.items(ctx, &p).await,
                "obj_claim" => self.claim(ctx, &p).await,
                "obj_release" => self.release_call(ctx, &p).await,
                "obj_put" => self.put(ctx, &p).await,
                "obj_rm" => self.rm(ctx, &p).await,
                "obj_records" => self.records(ctx, &p).await,
                "obj_subscribe" => self.subscribe(ctx, &p).await,
                "obj_events" => self.events_list(ctx, &p).await,
                "obj_inbox" => self.inbox(ctx, &p).await,
                "obj_inbox_mark" => self.inbox_mark(ctx, &p).await,
                "obj_batch" => self.batch(ctx, &p).await,
                "obj_context" => self.context(ctx, &p).await,
                "obj_ask" => self.ask(ctx, &p).await,
                "obj_wake" => self.wake_call(ctx, &p).await,
                "obj_chat_start" => self.chat_start(ctx, &p).await,
                "obj_chat_send" => self.chat_send(ctx, &p).await,
                "obj_chat_messages" => self.chat_messages(ctx, &p).await,
                "obj_chat_end" => self.chat_end(ctx, &p).await,
                "obj_chats" => self.chats(ctx, &p).await,
                "obj_chat_state" | "obj_chat_reply" => self.chat_launcher(ctx, method, &p).await,
                "obj_ask_sent" | "obj_answered" | "obj_chat_unsend" | "obj_chat_sent"
                | "obj_idem_store" | "obj_chat_failed" => self.host_call(ctx, method, &p).await,
                "obj_grant_map" => self.grant_map(ctx, &p).await,
                _ => Err(err(
                    ErrorCode::MethodNotFound,
                    format!("unknown method {method}"),
                )),
            }
        })
    }

    async fn host_call(&self, ctx: &mut Ctx, method: &str, p: &Params) -> Res<Value> {
        if ctx.caller.principal != "system" {
            return Err(err(
                ErrorCode::Unauthorized,
                format!("{method} is the host's"),
            ));
        }
        let s = |k: &str| p.get(k).map_or_else(|| "undefined".to_owned(), js_string);
        match method {
            "obj_idem_store" => {
                let (Some(Value::String(caller)), Some(Value::String(key))) =
                    (p.get("caller"), p.get("key"))
                else {
                    return Err(invalid("caller and key"));
                };
                self.idem_store(caller, key, p.get("result").cloned().unwrap_or(Value::Null))
                    .await?;
            }
            "obj_ask_sent" => {
                let outcome = match p.get("message") {
                    Some(Value::String(message)) => AskSent::Sent {
                        message: message.clone(),
                        to: p.get("to").and_then(Value::as_str).map(str::to_owned),
                    },
                    _ => AskSent::Failed {
                        error: p
                            .get("error")
                            .filter(|e| !e.is_null())
                            .map_or_else(|| "unavailable".to_owned(), js_string),
                    },
                };
                self.ask_sent(&s("comment"), outcome).await?;
            }
            "obj_answered" => {
                let body = p
                    .get("body")
                    .filter(|b| !b.is_null())
                    .map_or_else(String::new, js_string);
                let stored = self.answered(ctx, &s("message"), &s("from"), &body).await?;
                return Ok(json!({ "stored": stored }));
            }
            "obj_chat_unsend" => {
                let seq = p.get("seq").map_or(f64::NAN, js_to_number);
                self.chat_unsend(&s("chat"), seq).await?;
            }
            "obj_chat_sent" => {
                let seq = p.get("seq").map_or(f64::NAN, js_to_number);
                self.chat_sent(ctx, &s("chat"), seq).await?;
            }
            _ => {
                let reason = p
                    .get("reason")
                    .filter(|r| !r.is_null())
                    .map_or_else(|| "the launcher failed".to_owned(), js_string);
                self.chat_failed(
                    &s("chat"),
                    &reason,
                    p.get("clean") == Some(&Value::Bool(true)),
                )
                .await?;
            }
        }
        Ok(json!({ "ok": true }))
    }

    fn grant_map<'b>(&'b self, ctx: &'b mut Ctx, p: &'b Params) -> BoxFuture<'b, Res<Value>> {
        Box::pin(self.grant_map_now(ctx, p))
    }

    async fn grant_map_now(&self, ctx: &mut Ctx, p: &Params) -> Res<Value> {
        if ctx.caller.principal != "system" {
            return Err(err(ErrorCode::Unauthorized, "obj_grant_map is the host's"));
        }
        let granter = match p.get("granter") {
            Some(Value::String(g)) => self.host.principal(g).await,
            _ => None,
        };
        let (Some(granter), Some(Value::String(endpoint)), Some(Value::Object(objective))) =
            (granter, p.get("endpoint"), p.get("objective"))
        else {
            return Err(invalid("granter, endpoint and objective"));
        };
        let agent = granter.kind == ObjPrincipalKind::Agent;
        let caller = ObjCaller {
            principal: granter.id.clone(),
            kind: if agent {
                ObjCallerKind::Agent
            } else {
                ObjCallerKind::Human
            },
            steward: !agent && self.host.steward(&granter.id).await,
            read_only: false,
        };
        let title = p
            .get("title")
            .filter(|t| !t.is_null())
            .map_or_else(|| "worker".to_owned(), js_string);
        let mut map = Ctx::new(caller);
        map.in_tx = true;
        map.touched = ctx.touched.as_ref().map(|_| IndexSet::new());
        let out = self
            .map_objective_run(
                &mut map,
                endpoint,
                objective,
                &title,
                p.get("granter_item").and_then(Value::as_str),
            )
            .await?;
        if out.is_null() {
            return Ok(out);
        }
        if let (Some(outer), Some(inner)) = (&mut ctx.touched, map.touched.take()) {
            outer.extend(inner);
        }
        ctx.events.append(&mut map.events);
        ctx.deliveries.append(&mut map.deliveries);
        ctx.chats.append(&mut map.chats);
        ctx.chats_ended.append(&mut map.chats_ended);
        ctx.chat_messages.append(&mut map.chat_messages);
        Ok(out)
    }
}

#[cfg(test)]
mod support {
    use crate as scp_objectives;
    include!("../../tests/support/mod.rs");
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::SqliteObjStore;
    use support::{Host, State, World, human};

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Missing {
        Nothing,
        GuardSupport,
        Snapshots,
        Transaction,
        Writer,
    }

    struct Writer {
        db: SqliteObjStore,
        after: Mutex<Option<&'static str>>,
        missing: Missing,
    }

    impl Writer {
        async fn new(missing: Missing) -> Arc<Self> {
            Self::open(":memory:", missing).await
        }

        async fn open(path: &str, missing: Missing) -> Arc<Self> {
            Arc::new(Self {
                db: SqliteObjStore::open_with_readers(path, 0).await.unwrap(),
                after: Mutex::default(),
                missing,
            })
        }

        fn fail_after(&self, prefix: &'static str) {
            assert!(self.after.lock().unwrap().replace(prefix).is_none());
        }

        fn step(&self, statement: &str) -> Res<()> {
            let mut after = self.after.lock().unwrap();
            if after.is_some_and(|s| statement.starts_with(s)) {
                after.take();
                return Err(sql::storage(statement));
            }
            Ok(())
        }

        fn engine(self: &Arc<Self>, serve: bool) -> Objectives {
            let state = State {
                serve,
                facts: true,
                guards: true,
                ..Default::default()
            };
            let host = Host(Arc::new(Mutex::new(state)));
            Objectives::new(self.clone(), Arc::new(host), None)
        }
    }

    #[async_trait::async_trait]
    impl ObjSql for Writer {
        fn dialect(&self) -> Dialect {
            Dialect::Sqlite
        }

        async fn all(&self, query: &str, params: &[SqlValue]) -> Res<Vec<Row>> {
            let rows = self.db.all(query, params).await?;
            self.step(query)?;
            if query.starts_with("SELECT sql FROM sqlite_master") && !rows.is_empty() {
                self.step("guard readback")?;
            }
            Ok(rows)
        }

        async fn transaction<'a>(&'a self, work: sql::TxWork<'a>) -> Res<Value> {
            self.db
                .transaction(Box::pin(async move {
                    let result = work.await?;
                    self.step("before commit")?;
                    Ok(result)
                }))
                .await
        }

        async fn read<'a>(&'a self, work: sql::TxWork<'a>) -> Res<Value> {
            self.db.read(work).await
        }

        fn snapshots(&self) -> bool {
            self.missing != Missing::Snapshots
        }

        fn supports_sqlite_review_guards(&self) -> bool {
            self.missing != Missing::GuardSupport
        }

        fn in_transaction(&self) -> Option<bool> {
            Some(self.missing != Missing::Transaction && self.db.in_transaction() == Some(true))
        }

        fn in_write_transaction(&self) -> Option<bool> {
            Some(self.missing != Missing::Writer && self.db.in_write_transaction() == Some(true))
        }
    }

    const GUARDS: &str = "SELECT rowid, name, sql FROM sqlite_master WHERE type = 'trigger'
                          AND name GLOB 'obj_review_guard_v1_*' ORDER BY name";
    const MARKER: &str = "SELECT generation FROM obj_review_policy WHERE space = ''";

    async fn rows(db: &dyn ObjSql, statement: &str) -> Vec<Row> {
        db.all(statement, &[]).await.unwrap()
    }

    #[tokio::test]
    async fn sqlite_probe_needs_live_evidence_and_a_commit() {
        for missing in [
            Missing::GuardSupport,
            Missing::Snapshots,
            Missing::Transaction,
            Missing::Writer,
        ] {
            let db = Writer::new(missing).await;
            let obj = db.engine(true).with_optional_sqlite_guards();
            if missing != Missing::Snapshots {
                db.fail_after("CREATE TRIGGER");
            }
            obj.migrate().await.unwrap();
            assert!(!obj.reviews_enabled());
            assert!(rows(obj.sql(), GUARDS).await.is_empty());
            assert!(rows(obj.sql(), MARKER).await.is_empty());
            if missing != Missing::Snapshots {
                assert!(db.after.lock().unwrap().is_some());
            }
        }

        for prefix in [
            "CREATE TABLE",
            "SAVEPOINT",
            "ROLLBACK TO",
            "RELEASE",
            "before commit",
        ] {
            let db = Writer::new(Missing::Nothing).await;
            let obj = db.engine(true).with_optional_sqlite_guards();
            db.fail_after(prefix);
            assert!(obj.migrate().await.is_err(), "{prefix}");
            assert!(db.after.lock().unwrap().is_none());
            assert!(!obj.reviews_enabled());
            obj.migrate().await.unwrap();
            assert!(obj.reviews_enabled());
        }
    }

    #[tokio::test]
    async fn readiness_requires_a_working_directory() {
        let db = Writer::new(Missing::Nothing).await;
        let state = Arc::new(Mutex::new(State {
            serve: true,
            facts: true,
            guards: true,
            revision_fails: true,
            ..Default::default()
        }));
        let obj = Objectives::new(db, Arc::new(Host(state.clone())), None);
        assert!(obj.migrate().await.is_err());
        assert!(!obj.reviews_enabled());
        state.lock().unwrap().revision_fails = false;
        obj.migrate().await.unwrap();
        assert!(obj.reviews_enabled());
        obj.sql()
            .transaction(Box::pin(async {
                assert!(obj.migrate().await.is_err());
                Ok(Value::Null)
            }))
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn clean_probe_is_optional_only_for_native_open_and_can_retry() {
        for prefix in [
            "SELECT json_valid",
            "CREATE TRIGGER obj_review_guard_v1_settings",
            "CREATE TRIGGER obj_review_guard_v1_done",
            "CREATE TRIGGER obj_review_guard_v1_insert",
            "guard readback",
        ] {
            let db = Writer::new(Missing::Nothing).await;
            let obj = db.engine(true);
            db.fail_after(prefix);
            assert!(obj.migrate().await.is_err());
            assert!(!obj.reviews_enabled());
            let obj = obj.with_optional_sqlite_guards();
            db.fail_after(prefix);
            obj.migrate().await.unwrap();
            assert!(db.after.lock().unwrap().is_none());
            assert!(!obj.reviews_enabled());
            assert!(rows(obj.sql(), GUARDS).await.is_empty());
            assert!(rows(obj.sql(), MARKER).await.is_empty());
            obj.call(&human(), "obj_spaces", json!({})).await.unwrap();
            obj.migrate().await.unwrap();
            assert!(obj.reviews_enabled());
            assert!(rows(obj.sql(), GUARDS).await.is_empty());
            assert!(rows(obj.sql(), MARKER).await.is_empty());
        }
    }

    #[tokio::test]
    async fn failed_repair_keeps_prior_guards_and_recovers_the_marker() {
        let db = Writer::new(Missing::Nothing).await;
        let obj = db.engine(true).with_optional_sqlite_guards();
        let sql = obj.sql();
        schema::migrate(sql).await.unwrap();
        rows(sql, "INSERT INTO obj_review_policy VALUES ('old', 2)").await;
        let noop = "CREATE TRIGGER obj_review_guard_v1_settings AFTER UPDATE ON obj_spaces
                    BEGIN SELECT 1; END";
        rows(sql, noop).await;
        let before = rows(sql, GUARDS).await;
        db.fail_after("CREATE TRIGGER obj_review_guard_v1_done");
        obj.migrate().await.unwrap();
        assert!(db.after.lock().unwrap().is_none());
        assert!(!obj.reviews_enabled());
        assert_eq!(rows(sql, GUARDS).await, before);
        assert_eq!(rows(sql, MARKER).await.len(), 1);
        let refused = obj
            .call(&human(), "obj_create", json!({}))
            .await
            .unwrap_err();
        assert_eq!(refused.message, "this home requires review support");

        let maintenance = db.engine(false);
        maintenance.migrate().await.unwrap();
        assert!(!maintenance.reviews_enabled());
        assert_eq!(rows(sql, GUARDS).await.len(), 3);
        obj.migrate().await.unwrap();
        assert!(obj.reviews_enabled());
    }

    fn activation(create: bool) -> (&'static str, Value) {
        let settings = json!({"review":{"mode":"required","reviewer":"human"}});
        if create {
            (
                "obj_space_create",
                json!({"slug":"scp","key":"SCP","settings":settings,"client_id":"first"}),
            )
        } else {
            (
                "obj_space_update",
                json!({
                    "space":"scp","set":{"settings":settings},
                    "reason":"Require a peer","client_id":"first"
                }),
            )
        }
    }

    async fn snapshot(w: &World) -> Vec<Vec<Row>> {
        let mut data = vec![rows(w.obj.sql(), GUARDS).await];
        for table in [
            "obj_spaces",
            "obj_members",
            "obj_review_policy",
            "obj_events",
            "obj_idem",
            "test_review_journal",
        ] {
            let query = format!("SELECT * FROM {table} ORDER BY rowid");
            data.push(rows(w.obj.sql(), &query).await);
        }
        data
    }

    #[tokio::test]
    async fn activation_rolls_back_through_staging_then_retries() {
        for create in [true, false] {
            for prefix in [
                "INSERT INTO obj_review_policy (space, generation) VALUES ('', 1)",
                "CREATE TRIGGER obj_review_guard_v1_settings",
                "CREATE TRIGGER obj_review_guard_v1_done",
                "CREATE TRIGGER obj_review_guard_v1_insert",
                "guard readback",
                "UPDATE obj_spaces SET settings",
                "INSERT INTO obj_review_policy (space, generation) VALUES (?, ?)",
                "INSERT INTO obj_events",
                "INSERT OR REPLACE INTO obj_idem",
                "before commit",
            ] {
                if create && prefix.starts_with("UPDATE") {
                    continue;
                }
                let db = Writer::new(Missing::Nothing).await;
                let w = World::with_reviews(db.clone(), false).await;
                assert!(w.obj.reviews_enabled());
                let h = human();
                w.ok(&h, "obj_spaces", json!({})).await;
                if !create {
                    w.ok(&h, "obj_space_create", json!({"slug":"scp","key":"SCP"}))
                        .await;
                }
                let (method, p) = activation(create);
                let before = snapshot(&w).await;
                let emitted = w.state.lock().unwrap().emitted.len();
                db.fail_after(prefix);
                assert_eq!(
                    w.code(&h, method, p.clone()).await,
                    "unavailable",
                    "{prefix}"
                );
                assert!(db.after.lock().unwrap().is_none(), "{prefix}");
                assert_eq!(snapshot(&w).await, before, "{prefix}");
                assert_eq!(w.state.lock().unwrap().emitted.len(), emitted);
                let made = w.ok(&h, method, p.clone()).await;
                assert_eq!(rows(w.obj.sql(), GUARDS).await.len(), 3);
                assert_eq!(rows(w.obj.sql(), MARKER).await.len(), 1);
                assert_eq!(w.ok(&h, method, p).await, made);
                assert_eq!(w.state.lock().unwrap().emitted.len(), emitted + 1);
            }
        }
    }

    #[tokio::test]
    async fn late_marker_and_guard_damage_are_checked_before_replay() {
        let dir = std::env::temp_dir().join(new_id("guard", support::START));
        std::fs::create_dir(&dir).unwrap();
        let file = dir.join("home.sqlite");
        let path = file.to_str().unwrap();
        let db = Writer::open(path, Missing::Nothing).await;
        let w = World::with_reviews(db.clone(), false).await;
        let peer = World::with_reviews(Writer::open(path, Missing::Nothing).await, false).await;
        let sql = w.obj.sql();
        let h = human();
        let method = "obj_space_create";
        let p = json!({"slug":"plain","key":"PLN","client_id":"prior"});
        let made = w.ok(&h, method, p.clone()).await;
        w.state.lock().unwrap().guards = false;
        assert_eq!(w.code(&h, method, p.clone()).await, "unavailable");
        w.state.lock().unwrap().guards = true;
        let (activate, params) = activation(true);
        peer.ok(&h, activate, params).await;
        let expected = rows(sql, GUARDS).await;
        assert_eq!(expected.len(), 3);
        db.fail_after("SELECT t.name, t.sql FROM obj_review_policy");
        assert_eq!(w.code(&h, method, p.clone()).await, "unavailable");
        assert!(db.after.lock().unwrap().is_none());
        for replacement in [
            None,
            Some("BEFORE UPDATE OF state_cat ON obj_items"),
            Some("AFTER UPDATE OF state_cat ON obj_items"),
            Some("BEFORE UPDATE OF state ON obj_items"),
        ] {
            rows(sql, "DROP TRIGGER obj_review_guard_v1_done").await;
            if let Some(event) = replacement {
                let ddl =
                    format!("CREATE TRIGGER obj_review_guard_v1_done {event} BEGIN SELECT 1; END");
                rows(sql, &ddl).await;
            }
            let damaged = snapshot(&w).await;
            assert_eq!(w.code(&h, method, p.clone()).await, "unavailable");
            assert_eq!(snapshot(&w).await, damaged);
            assert!(w.obj.reviews_enabled());
            peer.obj.migrate().await.unwrap();
            assert_eq!(w.ok(&h, method, p.clone()).await, made);
            let restored = rows(sql, GUARDS).await;
            assert_eq!(restored.len(), expected.len());
            for (a, b) in restored.iter().zip(&expected) {
                assert_eq!(a.str("sql").unwrap(), b.str("sql").unwrap());
            }
        }
        peer.ok(
            &h,
            "obj_space_update",
            json!({"space":"scp","set":{"settings":{"review":{"mode":"none"}}},"reason":"Paused"}),
        )
        .await;
        rows(sql, "DROP TRIGGER obj_review_guard_v1_insert").await;
        assert_eq!(w.code(&h, method, p.clone()).await, "unavailable");
        drop(peer);
        let reopened = World::with_reviews(Writer::open(path, Missing::Nothing).await, false).await;
        assert_eq!(rows(sql, MARKER).await.len(), 1);
        assert_eq!(reopened.ok(&h, method, p).await, made);
        drop((reopened, w, db));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn unserved_routes_check_typed_options_and_batch_references() {
        let check = |method: &str, p: Value| check_unserved_reviews(method, p.as_object().unwrap());
        for method in ["obj_reviews", "obj_review_request", "obj_review_decide"] {
            let code = ErrorCode::MethodNotFound;
            assert_eq!(check(method, json!({})).unwrap_err().code, code);
            let batch = json!({"ops":[{"method":method}]});
            assert_eq!(check("obj_batch", batch).unwrap_err().code, code);
        }
        let tree = json!({"and":[{"not":{"or":[{"field":"reviewer","op":"null"}]}}]});
        for (method, p) in [
            ("obj_get", json!({"reviews":false})),
            ("obj_space_create", json!({"settings":{"review":null}})),
            (
                "obj_space_update",
                json!({"set":{"settings":{"review":{}}}}),
            ),
            ("obj_items", json!({"filter":tree})),
            ("obj_items", json!({"filter":"-review:approved,dismissed"})),
            ("obj_put", json!({"type":"view","filter":"has:reviewer"})),
            ("obj_put", json!({"type":"view","filter":tree})),
        ] {
            assert_eq!(check(method, p).unwrap_err().code, ErrorCode::InvalidParams);
        }
        for (method, p) in [
            ("obj_put", json!({"type":"view","filter":"$0.filter"})),
            (
                "obj_put",
                json!({"type":"view","filter":{"not":"$0.filter"}}),
            ),
            (
                "obj_put",
                json!({"type":"view","filter":{"field":"$0.name"}}),
            ),
            ("obj_space_update", json!({"set":"$0"})),
            (
                "obj_space_update",
                json!({"set":{"settings":"$0.settings"}}),
            ),
            ("obj_space_create", json!({"settings":"$0.settings"})),
            ("obj_create", json!({"reviews":"$0.archived"})),
        ] {
            let op = json!({"method":method,"params":p});
            let batch = json!({"ops":[{"method":"obj_batch","params":{"ops":[op]}}]});
            assert_eq!(
                check("obj_batch", batch).unwrap_err().code,
                ErrorCode::InvalidParams
            );
        }
        check(
            "obj_items",
            json!({"q":"review:approved","view":"viw_saved"}),
        )
        .unwrap();
        check("obj_items", json!({"filter":"\"review:approved\""})).unwrap();
        check(
            "obj_batch",
            json!({"ops":[
                {"method":"obj_create","params":{"title":"review:approved","body":"reviews"}},
                {"method":"obj_update","params":{"item":"$0","set":{"state":"done"}}},
                {"method":"obj_put","params":{"type":"view","filter":{"field":"owner","value":"$0.owner"}}}
            ]}),
        )
        .unwrap();
    }
}
