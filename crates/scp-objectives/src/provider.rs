//! Where a broker or hub sends every `obj_*` call (SPEC Appendix I): the provider interface and the reference HTTP provider.
use crate::types::{ObjCallerKind, ObjEvent, ObjEventType};
use async_trait::async_trait;
use scp_core::protocol::{ErrorCode, RelayError};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::sync::Arc;
use tokio::task::JoinHandle;

/// The default optional parts of objectives (SPEC 21.11).
pub const OBJ_PARTS: &[&str] = &[
    "objectives.context",
    "objectives.chat",
    "objectives.ask",
    "objectives.wake",
    "objectives.cycles",
    "objectives.views",
];

pub fn obj_parts(reviews: bool) -> Vec<String> {
    let mut parts: Vec<_> = OBJ_PARTS.iter().map(|p| (*p).to_owned()).collect();
    if reviews {
        parts.push("objectives.reviews".into());
    }
    parts
}

/// The error codes a provider may answer; anything else reads as `unavailable`.
pub const PROVIDER_ERROR_CODES: &[ErrorCode] = &[
    ErrorCode::NotFound,
    ErrorCode::InboxFull,
    ErrorCode::RateLimited,
    ErrorCode::LoopGuard,
    ErrorCode::DataClassRefused,
    ErrorCode::SecretRefused,
    ErrorCode::PolicyRefused,
    ErrorCode::TooLarge,
    ErrorCode::InvalidParams,
    ErrorCode::Unauthorized,
    ErrorCode::MethodNotFound,
    ErrorCode::ScopeRefused,
    ErrorCode::Unavailable,
    ErrorCode::JudgeRefused,
    ErrorCode::NotLive,
    ErrorCode::Conflict,
];

/// The caller a host authenticated, as a provider sees it: never a credential of the caller.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ObjProviderCaller {
    pub principal: String,
    pub kind: ObjCallerKind,
    pub name: String,
    pub steward: bool,
    pub read_only: bool,
}

/// An event a provider reports: the host sends it to the watchers among `readers` (principal ids) and to stewards.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ObjProviderEvent {
    #[serde(default)]
    pub space: String,
    #[serde(default)]
    pub seq: u64,
    #[serde(default)]
    pub event: Option<ObjEvent>,
    /// the item after the event, with at least its `id` and `state_category`
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub item: Option<Map<String, Value>>,
    #[serde(default)]
    pub readers: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ObjMessageRef {
    pub space: String,
    pub item: String,
    pub seq: u64,
    #[serde(rename = "type")]
    pub kind: ObjEventType,
}

/// A message a provider asks the host to deliver (an event's message to an agent, a wake, an ask): the host's send checks apply.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ObjProviderMessage {
    /// the frame's id: the host delivers each id once
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    #[serde(default)]
    pub from: Option<String>,
    #[serde(default)]
    pub to: String,
    /// `request`, `message` or `status`
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub text: String,
    #[serde(default)]
    pub thread: String,
    #[serde(default)]
    pub via: Option<String>,
    #[serde(default)]
    pub obj: Option<ObjMessageRef>,
}

/// A side chat the provider asks the host to start or stop on the source endpoint's machine (SPEC 21.10, Appendix I).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ObjProviderChat {
    #[serde(default)]
    pub chat: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seed: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub item: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at_seq: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token: Option<String>,
}

/// A side chat message, for the host's watchers that may read the chat (`readers`).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ObjProviderChatMessage {
    #[serde(default)]
    pub chat: String,
    #[serde(default)]
    pub message: Value,
    #[serde(default)]
    pub readers: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ObjProviderFrame {
    Event(ObjProviderEvent),
    Message(ObjProviderMessage),
    ChatStart(ObjProviderChat),
    ChatEnd(ObjProviderChat),
    ChatMessage(ObjProviderChatMessage),
    /// the ordinary messages of a purged side chat's thread, which the host deletes
    Purge {
        #[serde(default)]
        thread: String,
    },
}

/// The private host methods negotiated for one provider home (Appendix I).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProviderOps {
    pub version: u8,
    pub home: String,
}

/// Where the host keeps the provider's event cursor durably.
pub trait CursorStore: Send + Sync {
    fn get(&self) -> Option<String>;
    fn set(&self, cursor: &str);
}

pub type FrameListener = Arc<dyn Fn(ObjProviderFrame) + Send + Sync>;

/// A running event stream; dropping it or [`Subscription::stop`] ends it.
pub struct Subscription {
    task: Option<JoinHandle<()>>,
}

impl Subscription {
    pub fn new(task: JoinHandle<()>) -> Self {
        Self { task: Some(task) }
    }

    pub fn stop(mut self) {
        if let Some(task) = self.task.take() {
            task.abort();
        }
    }
}

impl Drop for Subscription {
    fn drop(&mut self) {
        if let Some(task) = self.task.take() {
            task.abort();
        }
    }
}

/// Where a broker or hub sends every `obj_*` call. The provider enforces permissions from the authenticated caller it is given; the
/// host never forwards the caller's own credentials. A provider that cannot answer fails calls `unavailable`, and the host never falls
/// back to another store.
#[async_trait]
pub trait ObjectivesProvider: Send + Sync {
    fn name(&self) -> String;
    fn destination(&self) -> String {
        self.name()
    }
    fn provider_ops(&self) -> Option<ProviderOps> {
        None
    }
    /// the optional parts it serves
    fn capabilities(&self) -> Vec<String>;
    /// its limits, reported in `hello` beside the host's
    fn limits(&self) -> Map<String, Value>;
    async fn call(
        &self,
        caller: &ObjProviderCaller,
        method: &str,
        params: Map<String, Value>,
    ) -> Result<Value, RelayError>;
    /// live events and messages, from the cursor `store` keeps; `None` when the provider reports no frames
    fn subscribe(
        &self,
        _listener: FrameListener,
        _store: Option<Arc<dyn CursorStore>>,
    ) -> Option<Subscription> {
        None
    }
    /// reads the provider's parts and limits before the host's first `hello`
    async fn start(&self) -> Result<(), RelayError> {
        Ok(())
    }
    /// this host's principals, so the provider can enforce section 21.6 for them
    async fn sync_principals(&self, _records: Vec<Map<String, Value>>) -> Result<(), RelayError> {
        Ok(())
    }
    async fn close(&self) {}
}
#[cfg(feature = "http")]
pub use http::{HttpObjectivesProvider, HttpProviderOptions, ProviderSecret};

#[cfg(feature = "http")]
mod http {
    use super::*;
    use crate::client::rpc_error;
    use serde_json::json;
    use std::{
        path::PathBuf,
        sync::atomic::{AtomicU64, Ordering},
        time::Duration,
    };
    use tokio::sync::OnceCell;

    /// Where the HTTP provider's secret is read from, on every request.
    #[derive(Clone, Debug)]
    pub enum ProviderSecret {
        File(PathBuf),
        Env(String),
        Value(String),
    }

    impl ProviderSecret {
        async fn read(&self) -> Result<String, RelayError> {
            let missing = || {
                RelayError::new(
                    ErrorCode::Unavailable,
                    "the objectives provider's secret cannot be read",
                )
                .with_retry(5)
            };
            match self {
                Self::File(path) => tokio::fs::read_to_string(path)
                    .await
                    .map(|s| s.trim().to_owned())
                    .map_err(|_| missing()),
                Self::Env(name) => std::env::var(name).map_err(|_| missing()),
                Self::Value(value) => Ok(value.clone()),
            }
        }
    }

    #[derive(Clone, Debug)]
    pub struct HttpProviderOptions {
        /// the provider's base URL: `<url>/rpc`, `<url>/capabilities`, `<url>/principals` and `<url>/events`
        pub url: String,
        pub secret: ProviderSecret,
        /// how long a call may take (default 15 s)
        pub timeout: Option<Duration>,
    }

    const CALLER_HEADER: &str = "x-scp-obj-caller";

    struct Started {
        parts: Vec<String>,
        limits: Map<String, Value>,
        ops: Option<ProviderOps>,
    }

    fn safe_integer(value: &Value) -> Option<i64> {
        let n = value.as_f64()?;
        (n.fract() == 0.0 && n.abs() <= 9_007_199_254_740_991.0).then_some(n as i64)
    }

    fn identifier<'a>(value: &'a Value, prefix: &str) -> Option<&'a str> {
        let id = value.as_str()?;
        let hex = id.strip_prefix(prefix)?;
        (hex.len() == 32 && hex.bytes().all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f')))
            .then_some(id)
    }

    fn binding(value: Option<&Value>) -> Result<Option<ProviderOps>, RelayError> {
        let Some(value) = value else {
            return Ok(None);
        };
        let invalid =
            || RelayError::new(ErrorCode::Unavailable, "invalid provider_ops advertisement");
        if safe_integer(&value["version"]).ok_or_else(invalid)? != 1 {
            return Ok(None);
        }
        let home = identifier(&value["home"], "h_").ok_or_else(invalid)?;
        Ok(Some(ProviderOps {
            version: 1,
            home: home.to_owned(),
        }))
    }

    fn nonempty(v: &Value) -> bool {
        v.as_str().is_some_and(|s| !s.is_empty())
    }

    fn valid_send(ask: bool, value: &Value) -> bool {
        let out = &value["result"];
        let Some(result) = out.as_object() else {
            return false;
        };
        let Some(expires) = value["expires_at"].as_str() else {
            return false;
        };
        if expires.as_bytes().get(10) != Some(&b'T')
            || !expires.ends_with('Z')
            || scp_core::protocol::parse_timestamp(expires).is_none()
        {
            return false;
        }
        let duplicate = result.get("duplicate");
        let send = result.get("send");
        let size = result.len() - duplicate.is_some() as usize - send.is_some() as usize;
        if ask {
            if !nonempty(&out["ask"]["id"]) || out.get("answer") != Some(&Value::Null) {
                return false;
            }
        } else if safe_integer(&out["seq"]).is_none_or(|n| n < 1) {
            return false;
        }
        let repeated = duplicate == Some(&Value::Bool(true));
        if duplicate.is_some() && !repeated {
            return false;
        }
        let stored = match value["state"].as_str() {
            Some("legacy") if repeated && value.get("op_id") == Some(&Value::Null) => {
                send.is_none()
            }
            Some("planned" | "stored") if identifier(&value["op_id"], "s_").is_some() => {
                value["state"] == "stored"
            }
            _ => return false,
        };
        if stored {
            if !repeated || send.is_some() {
                return false;
            }
            if !ask {
                return size == 2 && nonempty(&out["id"]);
            }
            if nonempty(&out["message"]) {
                return size == 4 && out["pending"] == true;
            }
            return size == 5
                && out.get("message") == Some(&Value::Null)
                && out["pending"] == false
                && (out["held"] == true || nonempty(&out["error"]));
        }
        let Some(send) = send else {
            return false;
        };
        nonempty(&send["to"])
            && (send.get("address") == Some(&Value::Null) || nonempty(&send["address"]))
            && nonempty(&send["text"])
            && nonempty(&send["thread"])
            && if ask {
                size == 3 && send["comment"] == out["ask"]["id"] && out["pending"] == true
            } else {
                size == 1
            }
    }

    fn valid_answer(method: &str, params: &Map<String, Value>, answer: &Value) -> bool {
        match method {
            "provider_send" => {
                valid_send(params.get("method").is_some_and(|v| v == "obj_ask"), answer)
            }
            "provider_idem_store" => {
                let expected = if params.get("result") == Some(&Value::Null) {
                    "forgotten"
                } else {
                    "stored"
                };
                answer.as_object().is_some_and(|v| v.len() == 1)
                    && (answer["status"] == "stale" || answer["status"] == expected)
            }
            "provider_grant_map" => answer.get("mapping").is_some_and(|m| {
                m.is_null()
                    || (nonempty(&m["item"]) && nonempty(&m["short_id"]) && nonempty(&m["address"]))
            }),
            _ => true,
        }
    }

    struct HttpInner {
        base: String,
        origin: String,
        secret: ProviderSecret,
        timeout: Duration,
        http: reqwest::Client,
        started: OnceCell<Started>,
        next_id: AtomicU64,
    }

    /// The reference external provider: JSON-RPC over HTTP to a service of the user's own (SPEC Appendix I). Events come from a long
    /// poll of `<url>/events`.
    #[derive(Clone)]
    pub struct HttpObjectivesProvider {
        inner: Arc<HttpInner>,
    }

    fn loopback(host: &str) -> bool {
        matches!(host, "127.0.0.1" | "localhost" | "[::1]" | "::1")
    }

    /// `encodeURIComponent`
    fn encode_component(s: &str) -> String {
        let mut out = String::with_capacity(s.len());
        for b in s.bytes() {
            if b.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&b) {
                out.push(b as char);
            } else {
                out.push_str(&format!("%{b:02X}"));
            }
        }
        out
    }

    impl HttpObjectivesProvider {
        pub fn new(options: HttpProviderOptions) -> Result<Self, RelayError> {
            Self::with_client(options, reqwest::Client::builder())
        }

        /// A provider over a client built from `http`, which never follows a redirect: a request stays on the
        /// provider's own connection.
        pub fn with_client(
            options: HttpProviderOptions,
            http: reqwest::ClientBuilder,
        ) -> Result<Self, RelayError> {
            let bad = |m: &str| RelayError::new(ErrorCode::InvalidParams, m);
            let http = http
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .map_err(|_| bad("the objectives provider's HTTP client does not build"))?;
            let url = reqwest::Url::parse(&options.url)
                .map_err(|_| bad("the objectives provider URL does not parse"))?;
            let host = url.host_str().unwrap_or("");
            if !(url.scheme() == "https" || (url.scheme() == "http" && loopback(host))) {
                return Err(bad(
                    "an objectives provider is reached over https, or http on this machine only",
                ));
            }
            Ok(Self {
                inner: Arc::new(HttpInner {
                    base: options.url.trim_end_matches('/').to_owned(),
                    origin: url.origin().ascii_serialization(),
                    secret: options.secret,
                    timeout: options.timeout.unwrap_or(Duration::from_millis(15_000)),
                    http,
                    started: OnceCell::new(),
                    next_id: AtomicU64::new(0),
                }),
            })
        }
    }

    impl HttpInner {
        async fn request(
            &self,
            path: &str,
            body: Option<String>,
            caller: Option<&ObjProviderCaller>,
            timeout: Duration,
        ) -> Result<reqwest::Response, RelayError> {
            let secret = self.secret.read().await?;
            let url = format!("{}{path}", self.base);
            let mut req = match &body {
                Some(_) => self.http.post(&url),
                None => self.http.get(&url),
            };
            req = req
                .header("authorization", format!("Bearer {secret}"))
                .timeout(timeout);
            if let Some(body) = body {
                req = req.header("content-type", "application/json").body(body);
            }
            if let Some(caller) = caller {
                req = req.header(
                    CALLER_HEADER,
                    serde_json::to_string(caller).unwrap_or_default(),
                );
            }
            let res = req.send().await.map_err(|_| {
                RelayError::new(
                    ErrorCode::Unavailable,
                    format!(
                        "the objectives provider at {} cannot be reached",
                        self.origin
                    ),
                )
                .with_retry(5)
            })?;
            if res.status().is_redirection() {
                return Err(RelayError::new(
                    ErrorCode::Unavailable,
                    format!(
                        "the objectives provider answered a redirect ({}), which is not followed",
                        res.status().as_u16()
                    ),
                ));
            }
            Ok(res)
        }

        async fn start(&self) -> Result<&Started, RelayError> {
            self.started
                .get_or_try_init(|| async {
                    let res = self
                        .request("/capabilities", None, None, self.timeout)
                        .await?;
                    let status = res.status().as_u16();
                    if !res.status().is_success() {
                        return Err(RelayError::new(
                            ErrorCode::Unavailable,
                            format!("the objectives provider answered {status}"),
                        )
                        .with_retry(5));
                    }
                    let body = res
                        .bytes()
                        .await
                        .ok()
                        .and_then(|b| serde_json::from_slice::<Value>(&b).ok());
                    let not_json = || {
                        RelayError::new(
                            ErrorCode::Unavailable,
                            "the objectives provider's capabilities are not JSON",
                        )
                        .with_retry(5)
                    };
                    let body = match body {
                        Some(Value::Object(map)) => map,
                        Some(Value::Array(_)) => Map::new(),
                        _ => return Err(not_json()),
                    };
                    let ops = binding(body.get("provider_ops"))?;
                    let parts = match body.get("capabilities") {
                        Some(Value::Array(parts)) => parts
                            .iter()
                            .filter(|p| p.as_str() != Some("provider_ops"))
                            .filter_map(|p| p.as_str().map(str::to_owned))
                            .collect(),
                        _ => Vec::new(),
                    };
                    let limits = match body.get("limits") {
                        Some(Value::Object(limits)) => limits
                            .iter()
                            .filter(|(_, v)| v.is_number())
                            .map(|(k, v)| (k.clone(), v.clone()))
                            .collect(),
                        _ => Map::new(),
                    };
                    Ok(Started { parts, limits, ops })
                })
                .await
        }
    }

    fn wait_of(params: &Map<String, Value>) -> Duration {
        match params.get("wait_s").and_then(Value::as_f64) {
            Some(w) if w > 0.0 => Duration::from_secs_f64(w.min(60.0)),
            _ => Duration::ZERO,
        }
    }

    fn same_id(id: Option<&Value>, want: u64) -> bool {
        id.and_then(Value::as_f64) == Some(want as f64)
    }

    #[async_trait]
    impl ObjectivesProvider for HttpObjectivesProvider {
        fn name(&self) -> String {
            format!("http {}", self.inner.origin)
        }

        fn destination(&self) -> String {
            self.inner.base.clone()
        }

        fn provider_ops(&self) -> Option<ProviderOps> {
            self.inner.started.get()?.ops.clone()
        }

        fn capabilities(&self) -> Vec<String> {
            self.inner
                .started
                .get()
                .map(|s| s.parts.clone())
                .unwrap_or_default()
        }

        fn limits(&self) -> Map<String, Value> {
            self.inner
                .started
                .get()
                .map(|s| s.limits.clone())
                .unwrap_or_default()
        }

        async fn start(&self) -> Result<(), RelayError> {
            self.inner.start().await.map(|_| ())
        }

        async fn call(
            &self,
            caller: &ObjProviderCaller,
            method: &str,
            params: Map<String, Value>,
        ) -> Result<Value, RelayError> {
            let inner = &self.inner;
            let started = inner.start().await?;
            let private = matches!(
                method,
                "provider_send" | "provider_idem_store" | "provider_grant_map"
            );
            if private
                && started.ops.as_ref().is_none_or(|ops| {
                    params.get("home").and_then(Value::as_str) != Some(ops.home.as_str())
                })
            {
                return Err(RelayError::new(
                    ErrorCode::Unavailable,
                    "the provider binding changed",
                ));
            }
            let timeout = inner.timeout + wait_of(&params);
            let id = inner.next_id.fetch_add(1, Ordering::Relaxed) + 1;
            let body =
                json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}).to_string();
            let res = inner
                .request("/rpc", Some(body), Some(caller), timeout)
                .await?;
            let status = res.status().as_u16();
            if status >= 500 || status == 401 || status == 403 {
                let error = RelayError::new(
                    ErrorCode::Unavailable,
                    format!("the objectives provider answered {status}"),
                );
                return Err(if status >= 500 {
                    error.with_retry(5)
                } else {
                    error
                });
            }
            let invalid = || {
                RelayError::new(
                    ErrorCode::Unavailable,
                    "the objectives provider answered something that is not a JSON-RPC response",
                )
            };
            let bytes = res.bytes().await.map_err(|_| invalid())?;
            let body = match serde_json::from_slice::<Value>(&bytes) {
                Ok(Value::Object(body)) => body,
                _ => return Err(invalid()),
            };
            if body.get("jsonrpc").and_then(Value::as_str) != Some("2.0")
                || !same_id(body.get("id"), id)
            {
                return Err(invalid());
            }
            if body.contains_key("result") == body.contains_key("error") {
                return Err(invalid());
            }
            if let Some(error) = body.get("error") {
                let Value::Object(error) = error else {
                    return Err(invalid());
                };
                return Err(rpc_error(
                    error,
                    "the objectives provider refused the call",
                    |c| {
                        PROVIDER_ERROR_CODES.contains(&c)
                            && !(private && c == ErrorCode::MethodNotFound)
                    },
                    ErrorCode::Unavailable,
                    Some(500),
                ));
            }
            let result = body.get("result").cloned().unwrap_or(Value::Null);
            if private && !valid_answer(method, &params, &result) {
                return Err(RelayError::new(
                    ErrorCode::Unavailable,
                    "invalid provider operation answer",
                ));
            }
            Ok(result)
        }

        async fn sync_principals(
            &self,
            records: Vec<Map<String, Value>>,
        ) -> Result<(), RelayError> {
            let inner = &self.inner;
            inner.start().await?;
            let body = json!({ "principals": records }).to_string();
            let res = inner
                .request("/principals", Some(body), None, inner.timeout)
                .await?;
            if !res.status().is_success() {
                return Err(RelayError::new(
                    ErrorCode::Unavailable,
                    format!(
                        "the objectives provider answered {} to the principals",
                        res.status().as_u16()
                    ),
                )
                .with_retry(5));
            }
            Ok(())
        }

        fn subscribe(
            &self,
            listener: FrameListener,
            store: Option<Arc<dyn CursorStore>>,
        ) -> Option<Subscription> {
            let inner = self.inner.clone();
            let task = tokio::spawn(async move {
                let mut cursor = store.as_ref().and_then(|s| s.get()).unwrap_or_default();
                let mut backoff = Duration::from_secs(1);
                loop {
                    let path = format!("/events?after={}&wait_s=25", encode_component(&cursor));
                    let polled = async {
                        let res = inner
                            .request(&path, None, None, Duration::from_secs(35))
                            .await
                            .map_err(|e| e.message)?;
                        if !res.status().is_success() {
                            return Err(format!("events answered {}", res.status().as_u16()));
                        }
                        res.json::<Value>().await.map_err(|e| e.to_string())
                    }
                    .await;
                    match polled {
                        Ok(body) => {
                            if let Some(Value::Array(frames)) = body.get("frames") {
                                for frame in frames.iter().filter(|f| f.is_object()) {
                                    if let Ok(frame) =
                                        serde_json::from_value::<ObjProviderFrame>(frame.clone())
                                    {
                                        listener(frame);
                                    }
                                }
                            }
                            if let Some(next) = body
                                .get("cursor")
                                .and_then(Value::as_str)
                                .filter(|c| *c != cursor)
                            {
                                cursor = next.to_owned();
                                if let Some(store) = &store {
                                    store.set(&cursor);
                                }
                            }
                            backoff = Duration::from_secs(1);
                        }
                        Err(error) => {
                            tracing::warn!("objectives provider events: {error}");
                            tokio::time::sleep(backoff).await;
                            backoff = (backoff * 2).min(Duration::from_secs(60));
                        }
                    }
                }
            });
            Some(Subscription::new(task))
        }
    }
}

/// An objectives engine served in-process, as [`LocalObjectivesProvider`] wraps it.
#[async_trait]
pub trait ObjEngine: Send + Sync {
    fn reviews_enabled(&self) -> bool {
        false
    }

    fn limits(&self) -> Map<String, Value>;
    async fn call(
        &self,
        caller: &crate::types::ObjCaller,
        method: &str,
        params: Map<String, Value>,
    ) -> Result<Value, RelayError>;
}

#[cfg(feature = "engine")]
#[async_trait]
impl ObjEngine for crate::engine::Objectives {
    fn reviews_enabled(&self) -> bool {
        Self::reviews_enabled(self)
    }

    fn limits(&self) -> Map<String, Value> {
        self.limits.to_map()
    }

    async fn call(
        &self,
        caller: &crate::types::ObjCaller,
        method: &str,
        params: Map<String, Value>,
    ) -> Result<Value, RelayError> {
        Self::call(self, caller, method, Value::Object(params)).await
    }
}

/// The default provider: this host's own storage-backed engine, behind the same interface.
pub struct LocalObjectivesProvider<E: ObjEngine> {
    engine: E,
}

impl<E: ObjEngine> LocalObjectivesProvider<E> {
    pub fn new(engine: E) -> Self {
        Self { engine }
    }

    pub fn engine(&self) -> &E {
        &self.engine
    }
}

#[async_trait]
impl<E: ObjEngine> ObjectivesProvider for LocalObjectivesProvider<E> {
    fn name(&self) -> String {
        "local".into()
    }

    fn capabilities(&self) -> Vec<String> {
        obj_parts(self.engine.reviews_enabled())
    }

    fn limits(&self) -> Map<String, Value> {
        self.engine.limits()
    }

    async fn call(
        &self,
        caller: &ObjProviderCaller,
        method: &str,
        params: Map<String, Value>,
    ) -> Result<Value, RelayError> {
        let caller = crate::types::ObjCaller {
            principal: caller.principal.clone(),
            kind: caller.kind,
            steward: caller.steward,
            read_only: caller.read_only,
        };
        self.engine.call(&caller, method, params).await
    }
}

/// A client transport that calls a provider as one fixed caller.
pub struct ProviderTransport<P: ObjectivesProvider> {
    pub provider: P,
    pub caller: ObjProviderCaller,
}

#[async_trait]
impl<P: ObjectivesProvider> crate::client::ObjTransport for ProviderTransport<P> {
    async fn call(&self, method: &str, params: Map<String, Value>) -> Result<Value, RelayError> {
        self.provider.call(&self.caller, method, params).await
    }
}
