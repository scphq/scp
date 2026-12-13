//! A typed client of the objectives methods (SPEC 21), over any transport: a broker connection, a hub, or `POST /v1/obj/rpc`.
use crate::types::*;
use async_trait::async_trait;
use scp_core::protocol::{ErrorCode, RelayError};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;
use std::sync::Arc;
#[cfg(feature = "http")]
use std::{
    str::FromStr,
    sync::atomic::{AtomicU64, Ordering},
    time::Duration,
};

/// Sends one `obj_*` call and answers its result, or a [`RelayError`] with the SCP error code.
#[async_trait]
pub trait ObjTransport: Send + Sync {
    async fn call(&self, method: &str, params: Map<String, Value>) -> Result<Value, RelayError>;
}

#[async_trait]
impl<T: ObjTransport + ?Sized> ObjTransport for Arc<T> {
    async fn call(&self, method: &str, params: Map<String, Value>) -> Result<Value, RelayError> {
        (**self).call(method, params).await
    }
}

#[async_trait]
impl<T: ObjTransport + ?Sized> ObjTransport for Box<T> {
    async fn call(&self, method: &str, params: Map<String, Value>) -> Result<Value, RelayError> {
        (**self).call(method, params).await
    }
}

#[cfg(feature = "http")]
/// The options of [`ObjectivesClient::http`].
#[derive(Clone, Debug, Default)]
pub struct HttpClientOptions {
    pub base: String,
    pub token: Option<String>,
    pub headers: Vec<(String, String)>,
    pub timeout: Option<Duration>,
}

#[cfg(feature = "http")]
/// `POST <base>/v1/obj/rpc` with a bearer credential.
pub struct HttpTransport {
    url: String,
    token: Option<String>,
    headers: Vec<(String, String)>,
    timeout: Option<Duration>,
    http: reqwest::Client,
    next_id: AtomicU64,
}

#[cfg(feature = "http")]
impl HttpTransport {
    pub fn new(options: HttpClientOptions) -> Self {
        Self::with_client(options, reqwest::Client::new())
    }

    pub fn with_client(options: HttpClientOptions, http: reqwest::Client) -> Self {
        Self {
            url: format!("{}/v1/obj/rpc", options.base.trim_end_matches('/')),
            token: options.token,
            headers: options.headers,
            timeout: options.timeout,
            http,
            next_id: AtomicU64::new(0),
        }
    }
}

/// The SCP error a JSON-RPC `error` object carries in `data` (SPEC 5.5); an unknown code reads as `unknown`.
#[cfg(feature = "http")]
pub(crate) fn rpc_error(
    error: &Map<String, Value>,
    fallback: &str,
    known: impl Fn(ErrorCode) -> bool,
    unknown: ErrorCode,
    max_message: Option<usize>,
) -> RelayError {
    let mut detail = match error.get("data") {
        Some(Value::Object(data)) => data.clone(),
        _ => Map::new(),
    };
    let code = detail.remove("code");
    let retry = detail.remove("retry_after");
    let code = code
        .as_ref()
        .and_then(Value::as_str)
        .and_then(|c| ErrorCode::from_str(c).ok())
        .filter(|c| known(*c))
        .unwrap_or(unknown);
    let message = match error.get("message").and_then(Value::as_str) {
        Some(m) => match max_message {
            Some(max) => m.chars().take(max).collect(),
            None => m.to_owned(),
        },
        None => fallback.to_owned(),
    };
    let mut out = RelayError::new(code, message).with_detail(detail);
    if let Some(retry) = retry
        .as_ref()
        .and_then(Value::as_f64)
        .filter(|r| r.is_finite() && *r >= 0.0)
    {
        out = out.with_retry(retry.ceil() as u64);
    }
    out
}

#[cfg(any(feature = "http", feature = "engine"))]
pub(crate) fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0),
        Value::String(s) => !s.is_empty(),
        _ => true,
    }
}

#[cfg(feature = "http")]
#[async_trait]
impl ObjTransport for HttpTransport {
    async fn call(&self, method: &str, params: Map<String, Value>) -> Result<Value, RelayError> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed) + 1;
        let mut req = self
            .http
            .post(&self.url)
            .header("content-type", "application/json")
            .body(
                json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}).to_string(),
            );
        if let Some(token) = &self.token {
            req = req.header("authorization", format!("Bearer {token}"));
        }
        for (k, v) in &self.headers {
            req = req.header(k.as_str(), v.as_str());
        }
        if let Some(timeout) = self.timeout {
            req = req.timeout(timeout);
        }
        let unreachable = || {
            RelayError::new(
                ErrorCode::Unavailable,
                "the objectives route cannot be reached",
            )
        };
        let res = req.send().await.map_err(|_| unreachable())?;
        let status = res.status().as_u16();
        if !res.status().is_success() {
            let code = if status == 401 {
                ErrorCode::Unauthorized
            } else {
                ErrorCode::Unavailable
            };
            return Err(RelayError::new(
                code,
                format!("the objectives route answered {status}"),
            ));
        }
        let text = res.text().await.map_err(|_| unreachable())?;
        let body: Value = serde_json::from_str(&text).map_err(|_| {
            RelayError::new(
                ErrorCode::Unavailable,
                "the objectives route answered something that is not JSON",
            )
        })?;
        let invalid = || {
            RelayError::new(
                ErrorCode::Unavailable,
                "the objectives route answered something that is not a JSON-RPC response",
            )
        };
        let Value::Object(mut body) = body else {
            return Err(invalid());
        };
        if body.get("jsonrpc").and_then(Value::as_str) != Some("2.0")
            || body.get("id").and_then(Value::as_f64) != Some(id as f64)
            || body.contains_key("result") == body.contains_key("error")
        {
            return Err(invalid());
        }
        if let Some(error) = body.get("error") {
            let Value::Object(error) = error else {
                return Err(invalid());
            };
            return Err(rpc_error(
                error,
                "refused",
                |_| true,
                ErrorCode::Unavailable,
                None,
            ));
        }
        Ok(body.remove("result").unwrap_or(Value::Null))
    }
}

/// The settable fields of an item (SPEC 21.2). `Some(None)` clears a nullable field.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ObjItemFields {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<ObjStatus>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub priority: Option<ObjPriority>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "nullable"
    )]
    pub estimate: Option<Option<f64>>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "nullable"
    )]
    pub due: Option<Option<String>>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "nullable"
    )]
    pub start_on: Option<Option<String>>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "nullable"
    )]
    pub target_on: Option<Option<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub labels: Option<Vec<String>>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "nullable"
    )]
    pub owner: Option<Option<String>>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "nullable"
    )]
    pub agent: Option<Option<String>>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "nullable"
    )]
    pub parent: Option<Option<String>>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "nullable"
    )]
    pub cycle: Option<Option<String>>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "nullable"
    )]
    pub milestone: Option<Option<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub members: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub initiatives: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rank: Option<ObjRank>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slug: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub archived: Option<bool>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "nullable"
    )]
    pub ext_key: Option<Option<String>>,
    /// entries by system: an entry replaces that system's, `None` removes it, other systems stay (SPEC 21.12)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub external: Option<BTreeMap<String, Option<ObjExternal>>>,
}

/// A priority on input: 0 to 4, or a name.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum ObjPriority {
    Level(u8),
    Name(ObjPriorityName),
}

wire_enum!(ObjPriorityName, OBJ_PRIORITY_NAMES {
    None = "none",
    Urgent = "urgent",
    High = "high",
    Medium = "medium",
    Low = "low",
});

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ObjRank {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ObjItemCreate {
    pub kind: ObjKind,
    pub title: String,
    #[serde(flatten)]
    pub fields: ObjItemFields,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub space: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub template: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subscribe: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_id: Option<String>,
}

impl ObjItemCreate {
    pub fn new(kind: ObjKind, title: impl Into<String>) -> Self {
        Self {
            kind,
            title: title.into(),
            fields: ObjItemFields::default(),
            space: None,
            template: None,
            subscribe: None,
            created_at: None,
            client_id: None,
        }
    }
}

wire_enum!(ObjHome, OBJ_HOMES { Local = "local", Org = "org" });

/// A filter as a tree, or in the text grammar.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum ObjFilterInput {
    Tree(ObjFilter),
    Text(String),
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ObjItemsQuery {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub space: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spaces: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub view: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reviews: Option<bool>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "nullable"
    )]
    pub filter: Option<Option<ObjFilterInput>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub q: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sort: Option<Vec<ObjSort>>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "nullable"
    )]
    pub cursor: Option<Option<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub include_archived: Option<bool>,
    /// `["body"]` to carry bodies instead of excerpts
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fields: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub count: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub home: Option<ObjHome>,
}

/// A record (`obj_put`, `obj_records`): its id and its type's fields.
pub type ObjRecord = Map<String, Value>;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SpacesPage {
    pub spaces: Vec<ObjSpaceView>,
    pub principals: ObjPrincipals,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct SpacesQuery {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub space: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reviews: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub include_archived: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub home: Option<ObjHome>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SpaceCreate {
    pub slug: String,
    pub key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub access: Option<ObjAccess>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timezone: Option<String>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "nullable"
    )]
    pub cycles: Option<Option<ObjCycleSettings>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settings: Option<ObjSpaceSettingsPatch>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub org: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_id: Option<String>,
}

impl SpaceCreate {
    pub fn new(slug: impl Into<String>, key: impl Into<String>) -> Self {
        Self {
            slug: slug.into(),
            key: key.into(),
            name: None,
            description: None,
            access: None,
            timezone: None,
            cycles: None,
            settings: None,
            org: None,
            client_id: None,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct SpaceSet {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub access: Option<ObjAccess>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timezone: Option<String>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "nullable"
    )]
    pub cycles: Option<Option<ObjCycleSettings>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settings: Option<ObjSpaceSettingsPatch>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub archived: Option<bool>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct SpaceUpdateOptions {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_id: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SpaceMember {
    pub space: String,
    pub principal: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<ObjRole>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tree: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remove: Option<bool>,
}

wire_enum!(ObjInclude, OBJ_INCLUDES {
    Children = "children",
    Comments = "comments",
    Relations = "relations",
    Links = "links",
    Updates = "updates",
    Events = "events",
});

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct GetOptions {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reviews: Option<bool>,
}

/// `obj_get`: the item with its body, its principals, and the lists it was asked to include.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ObjItemDetail {
    #[serde(flatten)]
    pub item: ObjItemView,
    pub principals: ObjPrincipals,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ItemsPage {
    pub items: Vec<ObjItemView>,
    pub cursor: Option<String>,
    pub total: Option<u64>,
    pub principals: ObjPrincipals,
}

/// All three pins must come from the same read. `None` asserts there was no prior round.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ReviewRequestOptions {
    pub if_version: u64,
    pub if_material: String,
    pub if_review: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_note: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_id: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ReviewDecideOptions {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub comment: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_id: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ReviewsQuery {
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "nullable"
    )]
    pub cursor: Option<Option<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ReviewsPage {
    pub reviews: Vec<ObjReview>,
    pub cursor: Option<String>,
    pub principals: ObjPrincipals,
    pub version: u64,
    pub material: String,
    pub latest_id: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ReviewRequestResult {
    pub review: ObjReview,
    pub principals: ObjPrincipals,
}

wire_enum!(ObjReviewWakeOutcome, OBJ_REVIEW_WAKE_OUTCOMES {
    Live = "live",
    Waking = "waking",
    Queued = "queued",
    Fresh = "fresh",
    Throttled = "throttled",
    Skipped = "skipped",
});

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ReviewWake {
    pub target: Option<String>,
    pub outcome: ObjReviewWakeOutcome,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ReviewDecideResult {
    pub review: ObjReview,
    pub principals: ObjPrincipals,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wake: Option<ReviewWake>,
}

wire_enum!(ObjReviewRefusal, OBJ_REVIEW_REFUSALS {
    Ineligible = "review_ineligible",
    Stale = "review_stale",
    Required = "review_required",
    CloseFirst = "close_first",
    ReopenFirst = "reopen_first",
});

impl ObjReviewRefusal {
    pub fn from_error(error: &RelayError) -> Option<Self> {
        if error.code != ErrorCode::ScopeRefused {
            return None;
        }
        error.detail.as_ref()?.get("reason")?.as_str()?.parse().ok()
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Moved {
    pub moved: u64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Removed {
    pub removed: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RecordsPage<T = ObjRecord> {
    pub records: Vec<T>,
    pub cursor: Option<String>,
    pub principals: ObjPrincipals,
    /// the server listed removed records too; false from a server that predates [`Page::removed`]
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub removed: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct RecordContainer {
    /// a space, or `Some(None)` for the home's records outside any space
    pub space: Option<Option<String>>,
    pub item: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Page {
    pub cursor: Option<Option<String>>,
    pub limit: Option<u64>,
    /// also list an item's removed links or relations, each with `removed_at`
    pub removed: bool,
}

wire_enum!(ObjCommentKind, OBJ_COMMENT_KINDS {
    Comment = "comment",
    Question = "question",
    Handback = "handback",
    Decision = "decision",
});
wire_enum!(ObjRelateType, OBJ_RELATE_TYPES {
    Blocks = "blocks",
    BlockedBy = "blocked_by",
    Related = "related",
    Duplicate = "duplicate",
});
wire_enum!(ObjLinkSignal, OBJ_LINK_SIGNALS { Review = "review", Comment = "comment", CheckFailed = "check_failed" });

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct LinkFields {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub meta: Option<Map<String, Value>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signal: Option<ObjLinkSignal>,
}

/// What `obj_subscribe` targets.
#[derive(Clone, Debug, PartialEq)]
pub enum SubscribeTarget {
    Item(String),
    Space(String),
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Subscribed {
    pub subscribed: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct EventsPage {
    pub events: Vec<ObjEvent>,
    pub cursor: Option<String>,
    pub principals: ObjPrincipals,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct EventsQuery {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub item: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u64>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct InboxQuery {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unread: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub archived: Option<bool>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "nullable"
    )]
    pub cursor: Option<Option<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub home: Option<ObjHome>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct InboxPage {
    pub notifications: Vec<ObjNotification>,
    pub unread: u64,
    pub cursor: Option<String>,
    pub principals: ObjPrincipals,
}

/// A notification's seq, or an ISO time.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum InboxBefore {
    Seq(u64),
    At(String),
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct InboxMark {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ids: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub all: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before: Option<InboxBefore>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub read: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub archived: Option<bool>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "nullable"
    )]
    pub snooze_until: Option<Option<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub home: Option<ObjHome>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Updated {
    pub updated: u64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Watching {
    pub watching: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct BatchOp {
    pub method: String,
    pub params: Map<String, Value>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct BatchResults {
    pub results: Vec<Value>,
}

wire_enum!(ObjQuestionKind, OBJ_QUESTION_KINDS { Question = "question", Status = "status", State = "state" });
wire_enum!(ObjUpdateKind, OBJ_UPDATE_KINDS { Handback = "handback", Update = "update", Answer = "answer" });
wire_enum!(ObjWakeable, OBJ_WAKEABLES { Awake = "awake", Waking = "waking", Sleeping = "sleeping", Unwakeable = "unwakeable" });

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ObjQuestion {
    pub text: String,
    pub kind: ObjQuestionKind,
    pub by: String,
    pub at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub comment: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ObjLastUpdate {
    pub kind: ObjUpdateKind,
    pub text: String,
    pub by: String,
    pub at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub health: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ObjContextAgent {
    pub principal: ObjPrincipalView,
    pub presence: String,
    pub status: Option<ObjAgentStatus>,
    pub revivable: bool,
    pub hibernated: bool,
    pub wake: Option<String>,
    pub title: Option<String>,
    pub machine: Option<String>,
    pub wakeable: ObjWakeable,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ContextOptions {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub events: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub related: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reviews: Option<bool>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ObjContext {
    pub item: ObjItemView,
    pub reason: Option<ObjDecisionReason>,
    pub question: Option<ObjQuestion>,
    pub last_update: Option<ObjLastUpdate>,
    pub prs: Vec<ObjRecord>,
    pub checks_failing: u64,
    pub review_pending: u64,
    pub activity: Vec<ObjEvent>,
    /// related items, each with its `relation` in `extra`
    pub related: Vec<ObjItemView>,
    pub related_hidden: u64,
    pub agent: Option<ObjContextAgent>,
    pub chats: Vec<ObjRecord>,
    pub principals: ObjPrincipals,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AskResult {
    pub ask: ObjRecord,
    pub message: Option<String>,
    pub answer: Option<ObjRecord>,
    pub pending: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

wire_enum!(ObjWakeOutcome, OBJ_WAKE_OUTCOMES {
    Live = "live",
    Waking = "waking",
    Queued = "queued",
    Fresh = "fresh",
    Throttled = "throttled",
});

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct WakeResult {
    pub outcome: ObjWakeOutcome,
    pub target: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct WakeOptions {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub fresh: bool,
}

wire_enum!(ObjChatMode, OBJ_CHAT_MODES { Fork = "fork", Seeded = "seeded" });

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ChatStart {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<ObjChatMode>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ChatSent {
    pub id: String,
    pub seq: u64,
}

wire_enum!(ObjChatFrom, OBJ_CHAT_FROMS { Human = "human", Chat = "chat" });

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ChatMessage {
    pub seq: u64,
    pub from: ObjChatFrom,
    pub by: String,
    pub text: String,
    pub at: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ChatMessages {
    pub messages: Vec<ChatMessage>,
    pub next: u64,
    pub state: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ChatMessagesQuery {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wait_s: Option<u64>,
}

wire_enum!(ObjChatPostKind, OBJ_CHAT_POST_KINDS { Comment = "comment", Decision = "decision" });

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ChatPost {
    pub kind: ObjChatPostKind,
    pub text: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Chats {
    pub chats: Vec<ObjRecord>,
}

fn object<T: Serialize>(value: &T) -> Result<Map<String, Value>, RelayError> {
    match serde_json::to_value(value) {
        Ok(Value::Object(map)) => Ok(map),
        _ => Err(RelayError::new(
            ErrorCode::InvalidParams,
            "params are not an object",
        )),
    }
}

fn decode<T: DeserializeOwned>(method: &str, value: Value) -> Result<T, RelayError> {
    serde_json::from_value(value).map_err(|e| {
        RelayError::new(
            ErrorCode::Unavailable,
            format!("{method} answered an unexpected shape: {e}"),
        )
    })
}

/// A typed client of the objectives methods (SPEC 21).
pub struct ObjectivesClient<T: ObjTransport = Box<dyn ObjTransport>> {
    transport: T,
}

#[cfg(feature = "http")]
impl ObjectivesClient<HttpTransport> {
    /// A client of `POST <base>/v1/obj/rpc` with a bearer credential.
    pub fn http(options: HttpClientOptions) -> Self {
        Self::new(HttpTransport::new(options))
    }
}

impl<T: ObjTransport> ObjectivesClient<T> {
    pub fn new(transport: T) -> Self {
        Self { transport }
    }

    pub fn transport(&self) -> &T {
        &self.transport
    }

    /// One call, answered as raw JSON.
    pub async fn call_raw(
        &self,
        method: &str,
        params: Map<String, Value>,
    ) -> Result<Value, RelayError> {
        self.transport.call(method, params).await
    }

    /// One call, its result decoded as `R`.
    pub async fn call<R: DeserializeOwned>(
        &self,
        method: &str,
        params: Map<String, Value>,
    ) -> Result<R, RelayError> {
        decode(method, self.transport.call(method, params).await?)
    }

    async fn send<P: Serialize, R: DeserializeOwned>(
        &self,
        method: &str,
        params: &P,
    ) -> Result<R, RelayError> {
        self.call(method, object(params)?).await
    }

    pub async fn spaces(&self, query: &SpacesQuery) -> Result<SpacesPage, RelayError> {
        self.send("obj_spaces", query).await
    }

    pub async fn space_create(&self, params: &SpaceCreate) -> Result<ObjSpaceView, RelayError> {
        self.send("obj_space_create", params).await
    }

    pub async fn space_update(
        &self,
        space: &str,
        set: &SpaceSet,
    ) -> Result<ObjSpaceView, RelayError> {
        self.space_update_with_options(space, set, &SpaceUpdateOptions::default())
            .await
    }

    pub async fn space_update_with_options(
        &self,
        space: &str,
        set: &SpaceSet,
        options: &SpaceUpdateOptions,
    ) -> Result<ObjSpaceView, RelayError> {
        let mut params = object(options)?;
        params.insert("space".into(), space.into());
        params.insert("set".into(), Value::Object(object(set)?));
        self.call("obj_space_update", params).await
    }

    pub async fn space_member(&self, params: &SpaceMember) -> Result<ObjSpaceView, RelayError> {
        self.send("obj_space_member", params).await
    }

    pub async fn create(&self, params: &ObjItemCreate) -> Result<ObjItemView, RelayError> {
        self.send("obj_create", params).await
    }

    pub async fn update(
        &self,
        item: &str,
        set: &ObjItemFields,
        if_version: Option<u64>,
        client_id: Option<&str>,
    ) -> Result<ObjItemView, RelayError> {
        let mut params = Map::new();
        params.insert("item".into(), item.into());
        params.insert(
            "set".into(),
            serde_json::to_value(set).unwrap_or(Value::Null),
        );
        if let Some(v) = if_version {
            params.insert("if_version".into(), v.into());
        }
        if let Some(c) = client_id {
            params.insert("client_id".into(), c.into());
        }
        self.call("obj_update", params).await
    }

    pub async fn get(
        &self,
        item: &str,
        include: &[ObjInclude],
    ) -> Result<ObjItemDetail, RelayError> {
        self.get_with_options(item, include, &GetOptions::default())
            .await
    }

    pub async fn get_with_options(
        &self,
        item: &str,
        include: &[ObjInclude],
        options: &GetOptions,
    ) -> Result<ObjItemDetail, RelayError> {
        let mut params = object(options)?;
        params.insert("item".into(), item.into());
        if !include.is_empty() {
            params.insert(
                "include".into(),
                include.iter().map(|i| Value::from(i.as_str())).collect(),
            );
        }
        self.call("obj_get", params).await
    }

    pub async fn items(&self, query: &ObjItemsQuery) -> Result<ItemsPage, RelayError> {
        self.send("obj_items", query).await
    }

    pub async fn review_request(
        &self,
        item: &str,
        reviewer: &str,
        options: &ReviewRequestOptions,
    ) -> Result<ReviewRequestResult, RelayError> {
        let mut params = object(options)?;
        params.insert("item".into(), item.into());
        params.insert("reviewer".into(), reviewer.into());
        self.call("obj_review_request", params).await
    }

    pub async fn review_decide(
        &self,
        item: &str,
        review: &str,
        decision: ObjReviewDecision,
        options: &ReviewDecideOptions,
    ) -> Result<ReviewDecideResult, RelayError> {
        let mut params = object(options)?;
        params.insert("item".into(), item.into());
        params.insert("review".into(), review.into());
        params.insert("decision".into(), decision.as_str().into());
        self.call("obj_review_decide", params).await
    }

    pub async fn reviews(
        &self,
        item: &str,
        query: &ReviewsQuery,
    ) -> Result<ReviewsPage, RelayError> {
        let mut params = object(query)?;
        params.insert("item".into(), item.into());
        self.call("obj_reviews", params).await
    }

    pub async fn claim(
        &self,
        item: &str,
        release: bool,
        steal: bool,
    ) -> Result<ObjItemView, RelayError> {
        let mut params = Map::new();
        params.insert("item".into(), item.into());
        if release {
            params.insert("release".into(), true.into());
        }
        if steal {
            params.insert("steal".into(), true.into());
        }
        self.call("obj_claim", params).await
    }

    /// Hands an agent's items to `to`: `parent`, `none`, or a principal; the default is the parent's owner.
    pub async fn release(&self, agent: &str, to: Option<&str>) -> Result<Moved, RelayError> {
        let mut params = Map::new();
        params.insert("agent".into(), agent.into());
        if let Some(to) = to.filter(|t| !t.is_empty()) {
            params.insert("to".into(), to.into());
        }
        self.call("obj_release", params).await
    }

    pub async fn put(
        &self,
        kind: ObjRecordType,
        fields: Map<String, Value>,
    ) -> Result<ObjRecord, RelayError> {
        let mut params = Map::new();
        params.insert("type".into(), kind.as_str().into());
        params.extend(fields);
        self.call("obj_put", params).await
    }

    pub async fn rm(
        &self,
        kind: ObjRecordType,
        id: &str,
        space: Option<&str>,
        move_to: Option<&str>,
    ) -> Result<Removed, RelayError> {
        let mut params = Map::new();
        params.insert("type".into(), kind.as_str().into());
        params.insert("id".into(), id.into());
        if let Some(s) = space {
            params.insert("space".into(), s.into());
        }
        if let Some(m) = move_to {
            params.insert("move_to".into(), m.into());
        }
        self.call("obj_rm", params).await
    }

    pub async fn records<R: DeserializeOwned>(
        &self,
        kind: ObjRecordType,
        container: &RecordContainer,
        page: &Page,
    ) -> Result<RecordsPage<R>, RelayError> {
        let mut params = Map::new();
        params.insert("type".into(), kind.as_str().into());
        if let Some(space) = &container.space {
            params.insert(
                "space".into(),
                space.clone().map_or(Value::Null, Value::from),
            );
        }
        if let Some(item) = &container.item {
            params.insert("item".into(), item.as_str().into());
        }
        if let Some(cursor) = &page.cursor {
            params.insert(
                "cursor".into(),
                cursor.clone().map_or(Value::Null, Value::from),
            );
        }
        if let Some(limit) = page.limit {
            params.insert("limit".into(), limit.into());
        }
        if page.removed {
            params.insert("removed".into(), true.into());
        }
        self.call("obj_records", params).await
    }

    fn in_space(space: &str) -> RecordContainer {
        RecordContainer {
            space: Some(Some(space.to_owned())),
            item: None,
        }
    }

    pub async fn states(&self, space: &str) -> Result<RecordsPage<ObjState>, RelayError> {
        self.records(
            ObjRecordType::State,
            &Self::in_space(space),
            &Page::default(),
        )
        .await
    }

    pub async fn labels(&self, space: &str) -> Result<RecordsPage<ObjLabel>, RelayError> {
        self.records(
            ObjRecordType::Label,
            &Self::in_space(space),
            &Page::default(),
        )
        .await
    }

    pub async fn cycles(&self, space: &str) -> Result<RecordsPage<ObjCycleView>, RelayError> {
        self.records(
            ObjRecordType::Cycle,
            &Self::in_space(space),
            &Page::default(),
        )
        .await
    }

    pub async fn comment(
        &self,
        item: &str,
        body: &str,
        kind: Option<ObjCommentKind>,
        reply_to: Option<&str>,
    ) -> Result<ObjRecord, RelayError> {
        let mut fields = Map::new();
        fields.insert("item".into(), item.into());
        fields.insert("body".into(), body.into());
        if let Some(k) = kind {
            fields.insert("kind".into(), k.as_str().into());
        }
        if let Some(r) = reply_to {
            fields.insert("reply_to".into(), r.into());
        }
        self.put(ObjRecordType::Comment, fields).await
    }

    pub async fn relate(
        &self,
        item: &str,
        relation: ObjRelateType,
        to: &str,
    ) -> Result<ObjRecord, RelayError> {
        let mut fields = Map::new();
        fields.insert("item".into(), item.into());
        fields.insert("relation".into(), relation.as_str().into());
        fields.insert("to".into(), to.into());
        self.put(ObjRecordType::Relation, fields).await
    }

    pub async fn link(
        &self,
        item: &str,
        url: &str,
        link: &LinkFields,
    ) -> Result<ObjRecord, RelayError> {
        let mut fields = Map::new();
        fields.insert("item".into(), item.into());
        fields.insert("url".into(), url.into());
        fields.extend(object(link)?);
        self.put(ObjRecordType::Link, fields).await
    }

    pub async fn subscribe(
        &self,
        target: &SubscribeTarget,
        on: bool,
    ) -> Result<Subscribed, RelayError> {
        let mut params = Map::new();
        match target {
            SubscribeTarget::Item(item) => params.insert("item".into(), item.as_str().into()),
            SubscribeTarget::Space(space) => params.insert("space".into(), space.as_str().into()),
        };
        params.insert("on".into(), on.into());
        self.call("obj_subscribe", params).await
    }

    pub async fn events(&self, space: &str, query: &EventsQuery) -> Result<EventsPage, RelayError> {
        let mut params = Map::new();
        params.insert("space".into(), space.into());
        params.extend(object(query)?);
        self.call("obj_events", params).await
    }

    pub async fn inbox(&self, query: &InboxQuery) -> Result<InboxPage, RelayError> {
        self.send("obj_inbox", query).await
    }

    pub async fn inbox_mark(&self, mark: &InboxMark) -> Result<Updated, RelayError> {
        self.send("obj_inbox_mark", mark).await
    }

    pub async fn watch(
        &self,
        spaces: Option<&[String]>,
        off: bool,
    ) -> Result<Watching, RelayError> {
        let mut params = Map::new();
        if let Some(spaces) = spaces {
            params.insert(
                "spaces".into(),
                spaces.iter().map(|s| Value::from(s.as_str())).collect(),
            );
        }
        if off {
            params.insert("off".into(), true.into());
        }
        self.call("obj_watch", params).await
    }

    pub async fn batch(
        &self,
        ops: &[BatchOp],
        client_id: Option<&str>,
    ) -> Result<BatchResults, RelayError> {
        let mut params = Map::new();
        params.insert(
            "ops".into(),
            serde_json::to_value(ops).unwrap_or(Value::Null),
        );
        if let Some(c) = client_id.filter(|c| !c.is_empty()) {
            params.insert("client_id".into(), c.into());
        }
        self.call("obj_batch", params).await
    }

    pub async fn context(
        &self,
        item: &str,
        events: Option<u64>,
        related: Option<u64>,
    ) -> Result<ObjContext, RelayError> {
        self.context_with_options(
            item,
            &ContextOptions {
                events,
                related,
                reviews: None,
            },
        )
        .await
    }

    pub async fn context_with_options(
        &self,
        item: &str,
        options: &ContextOptions,
    ) -> Result<ObjContext, RelayError> {
        let mut params = object(options)?;
        params.insert("item".into(), item.into());
        self.call("obj_context", params).await
    }

    pub async fn ask(
        &self,
        item: &str,
        text: &str,
        wait_s: Option<u64>,
    ) -> Result<AskResult, RelayError> {
        let mut params = Map::new();
        params.insert("item".into(), item.into());
        params.insert("text".into(), text.into());
        if let Some(w) = wait_s.filter(|w| *w > 0) {
            params.insert("wait_s".into(), w.into());
        }
        self.call("obj_ask", params).await
    }

    pub async fn wake(&self, item: &str, options: &WakeOptions) -> Result<WakeResult, RelayError> {
        let mut params = Map::new();
        params.insert("item".into(), item.into());
        params.extend(object(options)?);
        self.call("obj_wake", params).await
    }

    pub async fn chat_start(
        &self,
        item: &str,
        options: &ChatStart,
    ) -> Result<ObjRecord, RelayError> {
        let mut params = Map::new();
        params.insert("item".into(), item.into());
        params.extend(object(options)?);
        self.call("obj_chat_start", params).await
    }

    pub async fn chat_send(&self, chat: &str, text: &str) -> Result<ChatSent, RelayError> {
        self.send("obj_chat_send", &json!({"chat": chat, "text": text}))
            .await
    }

    pub async fn chat_messages(
        &self,
        chat: &str,
        query: &ChatMessagesQuery,
    ) -> Result<ChatMessages, RelayError> {
        let mut params = Map::new();
        params.insert("chat".into(), chat.into());
        params.extend(object(query)?);
        self.call("obj_chat_messages", params).await
    }

    pub async fn chat_end(
        &self,
        chat: &str,
        post: Option<&ChatPost>,
    ) -> Result<ObjRecord, RelayError> {
        let mut params = Map::new();
        params.insert("chat".into(), chat.into());
        if let Some(p) = post {
            params.insert(
                "post".into(),
                serde_json::to_value(p).unwrap_or(Value::Null),
            );
        }
        self.call("obj_chat_end", params).await
    }

    pub async fn chats(&self, item: &str) -> Result<Chats, RelayError> {
        self.send("obj_chats", &json!({"item": item})).await
    }
}
