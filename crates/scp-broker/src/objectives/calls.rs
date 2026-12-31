//! The `obj_*` methods on the broker socket: this machine's spaces in the local engine or at the external provider, the org's
//! through the hub; an ask's or chat turn's message sent through the ordinary send path; waits held by the broker.
use std::collections::HashSet;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use scp_core::protocol::{BROKER_STOPPING, CLI_NAME, ErrorCode, LIMITS};
use scp_objectives::engine::query::query_has_review_filter;
use scp_objectives::engine::{AskSent, OBJ_MUTATING};
use scp_objectives::types::ObjCaller;
use serde_json::{Map, Value, json};
use tokio::sync::OwnedMutexGuard;

use super::chat_sync::{self, HubChat};
use super::engine::ForHostExt;
use super::external::{Attempt, External, Registration, boot};
use super::provider_sends::{Plan, ProviderSend};
use super::{ReviewPolicy, Watch, code_of, locked, rpc};
use crate::authority::Actor;
use crate::bridge::link::ChatState;
use crate::core::{Core, SharedCore, text};
use crate::messages::Origin;
use crate::proto::RpcError;
use crate::state::ConnectionId;
use crate::state::Mode;
use crate::store::Row;

const JUDGE_ROUNDS: usize = 3;
/// how many pages of comments one poll of an ask's answer reads; the next poll goes on from where it stopped
const ANSWER_PAGES: usize = 5;

/// Refuse concurrent retries while a send for the same caller and key is in progress.
pub(super) struct Sending {
    set: super::Shared<HashSet<(String, String)>>,
    key: (String, String),
}

impl Sending {
    pub(super) fn begin(
        set: &super::Shared<HashSet<(String, String)>>,
        caller: &str,
        key: &str,
    ) -> Result<Self, RpcError> {
        let entry = (caller.to_owned(), key.to_owned());
        if !super::locked(set).insert(entry.clone()) {
            let mut error = RpcError::new(
                ErrorCode::Unavailable,
                format!("the first call with client_id {key} is still running"),
            );
            if let Some(data) = error.data.as_mut() {
                data.extra.insert("retry_after".into(), json!(1));
            }
            return Err(error);
        }
        Ok(Self {
            set: set.clone(),
            key: entry,
        })
    }
}

impl Drop for Sending {
    fn drop(&mut self) {
        super::locked(&self.set).remove(&self.key);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Home {
    Org,
    Local,
}

fn unauthorized(message: &str) -> RpcError {
    RpcError::new(ErrorCode::Unauthorized, message)
}

fn code_name(error: &RpcError) -> String {
    serde_json::to_value(code_of(error))
        .ok()
        .and_then(|v| v.as_str().map(str::to_owned))
        .unwrap_or_else(|| "unavailable".into())
}

/// `Math.min(Number(v ?? 0) || 0, waitMaxS)`
pub(super) fn wait_of(value: Option<&Value>, max: f64) -> f64 {
    let n = value.map_or(0.0, scp_objectives::engine::js_to_number);
    if n.is_nan() || n == 0.0 {
        0.0
    } else {
        n.min(max)
    }
}

fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0 && !f.is_nan()),
        Value::String(s) => !s.is_empty(),
        _ => true,
    }
}

/// the id prefixes of items, spaces, chats, records and workflow states
const ID_PREFIXES: [&str; 13] = [
    "obj_", "spc_", "chat_", "cmt_", "rel_", "lnk_", "lbl_", "cyc_", "ms_", "viw_", "tpl_", "upd_",
    "st_",
];

/// an id of [`ID_PREFIXES`] or a short id `^[A-Z][A-Z0-9]{0,9}-\d{1,9}$`
pub(super) fn org_shaped(text: &str) -> bool {
    ID_PREFIXES.iter().any(|p| text.starts_with(p)) || short_id(text)
}

fn short_id(text: &str) -> bool {
    let Some((key, number)) = text.split_once('-') else {
        return false;
    };
    let k = key.as_bytes();
    !k.is_empty()
        && k.len() <= 10
        && k[0].is_ascii_uppercase()
        && k.iter()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit())
        && !number.is_empty()
        && number.len() <= 9
        && number.bytes().all(|c| c.is_ascii_digit())
}

/// Runs an `obj_*` method for a connection; then the agents it messaged are woken and the watchers told.
pub(crate) async fn execute(
    shared: SharedCore,
    guard: OwnedMutexGuard<Core>,
    conn: ConnectionId,
    method: String,
    params: Map<String, Value>,
) -> Result<Value, RpcError> {
    if guard.state.closing {
        return Err(unauthorized(BROKER_STOPPING));
    }
    let connection = guard.connection(conn)?;
    if !connection.bound() {
        return Err(unauthorized("call hello first"));
    }
    if let Some(ticket) = &connection.ticket
        && guard.wake_ticket_holder(&json!(ticket)).await? != connection.endpoint
    {
        return Err(unauthorized("the wake ticket is spent: its run ended"));
    }
    if connection.mode == Mode::Transient {
        return Err(unauthorized(
            "a hook connection only posts activity and status",
        ));
    }
    objectives(shared, guard, conn, &method, params).await
}

async fn objectives(
    shared: SharedCore,
    mut guard: OwnedMutexGuard<Core>,
    conn: ConnectionId,
    method: &str,
    params: Map<String, Value>,
) -> Result<Value, RpcError> {
    let external = guard.obj.external.clone();
    if method == "obj_watch" {
        return watch(shared, guard, conn, &params, external).await;
    }
    if method == "obj_forward" {
        return Err(unauthorized("obj_forward is a bridge method"));
    }
    let actor = guard.obj_actor(conn)?;
    if call_home(&guard, method, &params).await? == Some(Home::Org) {
        if actor.is_none() && OBJ_MUTATING.contains(&method) {
            return Err(unauthorized("this session only reads objectives"));
        }
        return forward(&shared, guard, conn, method, &params).await;
    }
    let mut local = params.clone();
    local.remove("home");
    local.remove("wait_s");
    let wait_max = guard.limits.get("waitMaxS").unwrap_or(LIMITS.wait_max_s) as f64;
    let wait = wait_of(params.get("wait_s"), wait_max);
    if let Some(external) = external {
        drop(guard);
        return provider_call(&shared, conn, external, actor, method, &params, local, wait).await;
    }
    let caller = guard.obj_caller(actor.as_ref()).await?;
    guard.check_obj_write(&caller, method).await?;
    let sending = match params.get("client_id").and_then(Value::as_str) {
        Some(key) if method == "obj_ask" || method == "obj_chat_send" => {
            Some(Sending::begin(&guard.obj.sending, &caller.principal, key)?)
        }
        _ => None,
    };
    let mut result = guard.obj_call(&caller, method, local.clone()).await?;
    let turns = match (method, params.get("chat").and_then(Value::as_str)) {
        ("obj_chat_send", Some(chat)) => super::hold_turns(&guard.obj.outbox, chat, &result["seq"]),
        _ => Vec::new(),
    };
    let ask = if method == "obj_ask"
        && !truthy(&result["duplicate"])
        && let Some(comment) = result["send"]["comment"].as_str()
        && let Some(to) = result["send"]["to"].as_str()
    {
        Some(
            guard
                .obj
                .ask_attempts
                .begin("obj_ask", json!({"comment": comment, "to": to})),
        )
    } else {
        None
    };
    drop(guard);
    if method == "obj_ask" || method == "obj_chat_send" {
        let sent = send(
            &shared,
            conn,
            method,
            result,
            &params,
            &caller.principal,
            &Sink::Local,
            ask,
        )
        .await;
        drop(sending);
        result = sent?;
        super::locked(&shared.lock().await.obj.outbox)
            .chats
            .extend(turns);
    }
    shared.lock().await.obj_flush().await;
    if wait > 0.0 && method == "obj_ask" && truthy(&result["pending"]) {
        let ask = result["ask"]["id"].as_str().unwrap_or_default().to_owned();
        let until = deadline(wait);
        while pause(&shared, conn, until, Duration::from_millis(250)).await {
            let core = shared.lock().await;
            let caller = core.obj_live_caller(conn).await?;
            let answer = core
                .lend(core.obj.engine.for_host().ask_answer(&caller, &ask))
                .await
                .map_err(rpc)?;
            if let Some(answer) = answer {
                let mut out = result.clone();
                out["answer"] = answer;
                out["pending"] = json!(false);
                return Ok(out);
            }
        }
        return Ok(result);
    }
    if wait > 0.0
        && method == "obj_chat_messages"
        && result["messages"].as_array().is_some_and(Vec::is_empty)
    {
        let until = deadline(wait);
        while pause(&shared, conn, until, Duration::from_millis(250)).await {
            let core = shared.lock().await;
            let caller = core.obj_live_caller(conn).await?;
            let again = core.obj_call(&caller, method, local.clone()).await?;
            if chat_moved(&again) {
                return Ok(again);
            }
        }
    }
    Ok(result)
}

fn chat_moved(again: &Value) -> bool {
    again["messages"].as_array().is_some_and(|m| !m.is_empty())
        || matches!(again["state"].as_str(), Some("ended" | "failed"))
}

fn deadline(wait_s: f64) -> tokio::time::Instant {
    tokio::time::Instant::now() + Duration::from_secs_f64(wait_s)
}

/// waits `every` before the next check of a held call; false once `until` passed, the connection closed or the broker is stopping
async fn pause(
    shared: &SharedCore,
    conn: ConnectionId,
    until: tokio::time::Instant,
    every: Duration,
) -> bool {
    let open = || async {
        let core = shared.lock().await;
        !core.state.closing && core.state.connections.contains_key(&conn)
    };
    if !open().await || tokio::time::Instant::now() >= until {
        return false;
    }
    tokio::time::sleep_until((tokio::time::Instant::now() + every).min(until)).await;
    tokio::time::Instant::now() < until && open().await
}

/// `obj_watch`: the spaces whose events this connection gets as `obj` notifications
async fn watch(
    shared: SharedCore,
    mut guard: OwnedMutexGuard<Core>,
    conn: ConnectionId,
    params: &Map<String, Value>,
    external: Option<Arc<External>>,
) -> Result<Value, RpcError> {
    if params.get("off") == Some(&Value::Bool(true)) {
        guard.obj.watch.remove(&conn);
        return Ok(json!({"watching": []}));
    }
    let actor = guard.obj_actor(conn)?;
    if let Some(external) = external {
        drop(guard);
        let (watch, watching) =
            provider_watch(&shared, &external, actor.as_ref(), params.get("spaces")).await?;
        shared.lock().await.obj.watch.insert(conn, watch);
        return Ok(json!({"watching": watching}));
    }
    let caller = guard.obj_caller(actor.as_ref()).await?;
    let watch = match params.get("spaces") {
        None => Watch::All,
        Some(Value::Array(spaces)) => {
            let mut ids = HashSet::new();
            for space in spaces {
                let mut one = Map::new();
                one.insert("space".into(), space.clone());
                let listed = guard.obj_call(&caller, "obj_spaces", one).await?;
                if let Some(id) = listed["spaces"][0]["id"].as_str() {
                    ids.insert(id.to_owned());
                }
            }
            Watch::Spaces(ids)
        }
        Some(_) => return Err(RpcError::invalid_params("spaces is a list of spaces")),
    };
    let visible = guard
        .lend(guard.obj.engine.for_host().visible_spaces(&caller))
        .await
        .map_err(rpc)?;
    let watching: Vec<String> = visible
        .into_iter()
        .filter(|(id, _)| watch.has(id))
        .map(|(_, address)| address)
        .collect();
    guard.obj.watch.insert(conn, watch);
    Ok(json!({"watching": watching}))
}

/// the spaces an `obj_watch` at the provider asks for, as the local engine resolves them: each named space looked up on its own,
/// after the principals are synced and the caller derived again
pub(super) async fn provider_watch(
    shared: &SharedCore,
    external: &External,
    actor: Option<&Actor>,
    spaces: Option<&Value>,
) -> Result<(Watch, Vec<String>), RpcError> {
    let caller = poll_caller(shared, external, None, actor).await?;
    let addresses = |listed: &Value| -> Vec<String> {
        listed["spaces"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|sp| sp["address"].as_str().map(str::to_owned))
            .collect()
    };
    let watch = match spaces {
        None => Watch::All,
        Some(Value::Array(spaces)) => {
            let mut named = HashSet::new();
            for space in spaces {
                let mut one = Map::new();
                one.insert("space".into(), space.clone());
                let listed = external
                    .provider
                    .call(&caller, "obj_spaces", one)
                    .await
                    .map_err(rpc)?;
                named.extend(addresses(&listed).into_iter().take(1));
            }
            Watch::Spaces(named)
        }
        Some(_) => return Err(RpcError::invalid_params("spaces is a list of spaces")),
    };
    let listed = external
        .provider
        .call(&caller, "obj_spaces", Map::new())
        .await
        .map_err(rpc)?;
    let watching = addresses(&listed)
        .into_iter()
        .filter(|address| watch.has(address))
        .collect();
    Ok((watch, watching))
}

/// where a reference points: the org's hub, this machine, or neither (a `$<i>` batch reference or no reference)
pub(super) async fn ref_home(core: &Core, value: Option<&Value>) -> Result<Option<Home>, RpcError> {
    let Some(text) = value
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|t| !t.is_empty() && !t.starts_with('$'))
    else {
        return Ok(None);
    };
    if let Some(slash) = text.find('/').filter(|s| *s > 0) {
        let user = &text[..slash];
        return Ok(Some(
            if ["local", "me", super::HUMAN_NAME].contains(&user) {
                Home::Local
            } else {
                Home::Org
            },
        ));
    }
    if text.starts_with("chat_") && core.registered_chat(text).is_some() {
        return Ok(Some(Home::Org));
    }
    if core.obj.external.is_some()
        && core
            .obj_state(&format!("hubchat:{text}"), None)
            .await?
            .as_deref()
            == Some("1")
    {
        return Ok(Some(Home::Org));
    }
    if core.obj.external.is_some()
        || core
            .lend(core.obj.engine.for_host().has_ref(text))
            .await
            .map_err(rpc)?
    {
        return Ok(Some(Home::Local));
    }
    Ok(Some(if org_shaped(text) {
        Home::Org
    } else {
        Home::Local
    }))
}

/// the references that decide an `obj_*` call's home, a relation's ends among them
fn call_refs(method: &str, params: &Map<String, Value>) -> Vec<Option<Value>> {
    let mut keys = vec!["space", "item", "parent", "project", "chat"];
    if method == "obj_release" {
        keys.push("agent");
    }
    if method == "obj_put" || method == "obj_rm" {
        keys.push("id");
    }
    if method == "obj_put" && params.get("type") == Some(&json!("relation")) {
        keys.extend(["from", "to"]);
    }
    let mut refs: Vec<Option<Value>> = keys
        .into_iter()
        .map(|key| params.get(key).cloned())
        .collect();
    if let Some(Value::Array(spaces)) = params.get("spaces") {
        refs.extend(spaces.iter().cloned().map(Some));
    }
    refs
}

/// a reference that names this machine by its home segment
fn local_ref(value: Option<&Value>) -> bool {
    value
        .and_then(Value::as_str)
        .map(str::trim)
        .and_then(|text| {
            text.find('/')
                .filter(|s| *s > 0)
                .map(|slash| &text[..slash])
        })
        .is_some_and(|user| ["local", "me", super::HUMAN_NAME].contains(&user))
}

fn review_method(method: &str) -> bool {
    matches!(
        method,
        "obj_reviews" | "obj_review_request" | "obj_review_decide"
    )
}

fn explicit_home(params: &Map<String, Value>) -> Result<Option<Home>, RpcError> {
    match params.get("home") {
        None => Ok(None),
        Some(h) if h == "local" => Ok(Some(Home::Local)),
        Some(h) if h == "org" => Ok(Some(Home::Org)),
        _ => Err(RpcError::invalid_params("home is local or org")),
    }
}

async fn review_home(
    core: &Core,
    params: &Map<String, Value>,
    inherited: Option<Home>,
) -> Result<Option<Home>, RpcError> {
    let home = explicit_home(params)?;
    let item = params.get("item");
    let text = item.and_then(Value::as_str).unwrap_or_default().trim();
    let bridge = core.federation.bridge.as_ref();
    let account = bridge
        .and(core.federation.account.as_deref())
        .filter(|name| !name.is_empty());
    if let Some((prefix, _)) = text.split_once('/').filter(|(p, _)| !p.is_empty()) {
        if prefix == super::HUMAN_NAME && account == Some(prefix) {
            if home.is_some() {
                return Ok(home);
            }
            return Err(RpcError::invalid_params(
                "the account is also a local alias, qualify the item with local/ or pass home",
            ));
        }
        if local_ref(item) {
            if home == Some(Home::Org) {
                return Err(RpcError::invalid_params(
                    "a local item cannot have an org home",
                ));
            }
            return Ok(Some(Home::Local));
        }
        if account.is_some_and(|name| name != prefix)
            && bridge.and_then(|b| b.objective_route()).is_some()
        {
            return Err(RpcError::new(
                ErrorCode::NotFound,
                "unknown objectives home",
            ));
        }
        return Ok(Some(Home::Org));
    }
    if let Some(selected) = home.or(inherited) {
        return Ok(Some(selected));
    }
    let resolved = ref_home(core, item).await?;
    if resolved == Some(Home::Local)
        && core.obj.external.is_none()
        && short_id(text)
        && let Some(bridge) = bridge
        && bridge.objective_route().is_none_or(|route| route.reviews)
    {
        let suffix = account.map(|name| format!(" ({name})")).unwrap_or_default();
        return Err(RpcError::invalid_params(format!(
            "ambiguous item in local and org{suffix}, qualify the item or pass home"
        )));
    }
    Ok(resolved)
}

/// the ops a batch op's `$<i>` references name
fn batch_refs(value: &Value, refs: &mut Vec<usize>) {
    match value {
        Value::String(text) => {
            if let Some(index) = text
                .strip_prefix('$')
                .map(|rest| {
                    rest.split_once('.')
                        .map_or((rest, None), |(i, f)| (i, Some(f)))
                })
                .filter(|(i, f)| {
                    !i.is_empty()
                        && i.bytes().all(|b| b.is_ascii_digit())
                        && f.is_none_or(|f| {
                            !f.is_empty() && f.bytes().all(|b| b.is_ascii_lowercase() || b == b'_')
                        })
                })
                .and_then(|(i, _)| i.parse().ok())
            {
                refs.push(index);
            }
        }
        Value::Array(values) => values.iter().for_each(|v| batch_refs(v, refs)),
        Value::Object(map) => map.values().for_each(|v| batch_refs(v, refs)),
        _ => {}
    }
}

/// where an `obj_*` call goes: `home: "org"`, an org space, item, parent or chat, or `org: true` on a space create send it to the hub
pub(super) fn call_home<'a>(
    core: &'a Core,
    method: &'a str,
    params: &'a Map<String, Value>,
) -> futures_util::future::BoxFuture<'a, Result<Option<Home>, RpcError>> {
    Box::pin(async move {
        if method == "obj_chat_sync" {
            return Err(RpcError::new(
                ErrorCode::MethodNotFound,
                "obj_chat_sync is a bridge method",
            ));
        }
        if let Some(key) = launcher(core, method, params) {
            core.live_chat(key)?;
            if !key.owns(core) || core.bridge().and_then(|b| b.sync_generation()).is_none() {
                return Err(chat_sync::unavailable());
            }
        }
        if review_method(method) {
            return review_home(core, params, None).await;
        }
        let home = explicit_home(params)?;
        if method == "obj_space_create" {
            return Ok(Some(
                if params.get("org") == Some(&Value::Bool(true)) || home == Some(Home::Org) {
                    Home::Org
                } else {
                    Home::Local
                },
            ));
        }
        if method == "obj_batch"
            && let Some(Value::Array(ops)) = params.get("ops")
        {
            let mut homes = Vec::new();
            for (i, op) in ops.iter().enumerate() {
                let name = op
                    .get("method")
                    .map_or_else(|| "undefined".to_owned(), scp_objectives::engine::js_string);
                if name == "obj_batch" {
                    homes.push(None);
                    continue;
                }
                let mut inner = op
                    .get("params")
                    .and_then(Value::as_object)
                    .cloned()
                    .unwrap_or_default();
                if launcher(core, &name, &inner).is_some() {
                    return Err(RpcError::invalid_params(
                        "a chat launcher must call the broker outside a batch",
                    ));
                }
                let mut refs = Vec::new();
                if review_method(&name) {
                    if let Some(item) = inner.get("item") {
                        batch_refs(item, &mut refs);
                    }
                    let inherited = refs
                        .into_iter()
                        .find_map(|index| homes.get(index).copied().flatten())
                        .or(home);
                    let selected = review_home(core, &inner, inherited)
                        .await
                        .map_err(|error| batch_error(i, error))?;
                    homes.push(selected);
                    continue;
                }
                batch_refs(&Value::Object(inner.clone()), &mut refs);
                let named: Vec<Option<Home>> = refs
                    .into_iter()
                    .map(|i| homes.get(i).copied().flatten())
                    .collect();
                if let Some(home) = params.get("home")
                    && !inner.contains_key("home")
                    && named.is_empty()
                    && !call_refs(&name, &inner)
                        .iter()
                        .any(|value| local_ref(value.as_ref()))
                {
                    inner.insert("home".to_owned(), home.clone());
                }
                let own = call_home(core, &name, &inner).await?;
                let local = own == Some(Home::Local)
                    && (inner.get("home") == Some(&json!("local"))
                        || call_refs(&name, &inner)
                            .iter()
                            .any(|value| local_ref(value.as_ref())));
                homes.push(
                    if own == Some(Home::Org) || (named.contains(&Some(Home::Org)) && !local) {
                        Some(Home::Org)
                    } else {
                        own.or_else(|| named.into_iter().flatten().next())
                    },
                );
            }
            if homes.contains(&Some(Home::Org)) && homes.contains(&Some(Home::Local)) {
                return Err(RpcError::invalid_params(
                    "a batch is on this machine's spaces or on the org's, not both",
                ));
            }
            return Ok(homes.into_iter().flatten().next().or(home));
        }
        let mut homes = Vec::new();
        for value in call_refs(method, params) {
            homes.push(ref_home(core, value.as_ref()).await?);
        }
        if homes.contains(&Some(Home::Org)) {
            return Ok(Some(Home::Org));
        }
        Ok(home.or_else(|| homes.contains(&Some(Home::Local)).then_some(Home::Local)))
    })
}

fn launcher<'a>(core: &'a Core, method: &str, params: &Map<String, Value>) -> Option<&'a HubChat> {
    if !matches!(method, "obj_chat_state" | "obj_chat_reply") {
        return None;
    }
    core.registered_chat(params.get("chat")?.as_str()?)
}

async fn verify_launcher(
    core: &Core,
    key: &HubChat,
    conn: ConnectionId,
    id: &str,
) -> Result<(), RpcError> {
    let bound = core.live_chat(key)?.endpoint_id.as_deref();
    let connection = core.connection(conn).map_err(|_| chat_sync::missing())?;
    if connection.lineage.is_some()
        || connection.endpoint.as_deref() != Some(id)
        || bound.is_some_and(|bound| bound != id)
        || !core.chat_endpoint_matches(key, id).await
    {
        return Err(chat_sync::missing());
    }
    Ok(())
}

fn has_review_filter(filter: Option<&Value>) -> Result<bool, RpcError> {
    let Some(filter) = filter else {
        return Ok(false);
    };
    if let Some(text) = filter.as_str() {
        return query_has_review_filter(text).map_err(rpc);
    }
    let mut pending = vec![filter];
    while let Some(node) = pending.pop() {
        if node.get("and").is_some() || node.get("or").is_some() {
            let children = node
                .get("and")
                .filter(|v| !v.is_null())
                .or_else(|| node.get("or"));
            if let Some(Value::Array(children)) = children {
                pending.extend(children);
            }
        } else if let Some(child) = node.get("not") {
            pending.push(child);
        } else if matches!(node["field"].as_str(), Some("review" | "reviewer")) {
            return Ok(true);
        }
    }
    Ok(false)
}

fn check_legacy_input(method: &str, params: &Map<String, Value>) -> Result<(), RpcError> {
    if review_method(method) {
        return Err(RpcError::new(
            ErrorCode::MethodNotFound,
            format!("the hub does not serve {method}"),
        ));
    }
    let settings = match method {
        "obj_space_create" => params.get("settings"),
        "obj_space_update" => params.get("set").and_then(|set| set.get("settings")),
        _ => None,
    };
    let filter = method == "obj_items"
        || (method == "obj_put" && params.get("type").and_then(Value::as_str) == Some("view"));
    if params.contains_key("reviews")
        || settings.is_some_and(|s| s.get("review").is_some())
        || (filter && has_review_filter(params.get("filter"))?)
    {
        return Err(RpcError::invalid_params(
            "the hub does not support review options",
        ));
    }
    Ok(())
}

fn batch_error(i: usize, mut error: RpcError) -> RpcError {
    error.message = format!("op {i}: {}", error.message);
    if let Some(data) = error.data.as_mut() {
        data.extra.insert("op".into(), json!(i));
    }
    error
}

fn check_legacy_hub(method: &str, params: &Map<String, Value>) -> Result<(), RpcError> {
    check_legacy_input(method, params)?;
    if method == "obj_batch"
        && let Some(Value::Array(ops)) = params.get("ops")
    {
        let empty = Map::new();
        for (i, op) in ops.iter().enumerate() {
            let Some(name) = op["method"].as_str() else {
                continue;
            };
            let result = if name == "obj_batch" {
                Err(RpcError::invalid_params(
                    "a batch cannot contain another batch",
                ))
            } else {
                check_legacy_input(name, op["params"].as_object().unwrap_or(&empty))
            };
            result.map_err(|error| batch_error(i, error))?;
        }
    }
    Ok(())
}

/// an `obj_*` call on the org's spaces, sent to the hub as the connection's endpoint once the core is released
async fn forward(
    shared: &SharedCore,
    guard: OwnedMutexGuard<Core>,
    conn: ConnectionId,
    method: &str,
    params: &Map<String, Value>,
) -> Result<Value, RpcError> {
    let Some(bridge) = guard.bridge() else {
        return Err(RpcError::new(
            ErrorCode::NotFound,
            format!(
                "the org's objectives are on its hub, and this broker is not linked to one ({CLI_NAME} cloud enable)"
            ),
        ));
    };
    let route = bridge
        .objective_route()
        .filter(|route| route.objectives)
        .ok_or_else(|| bridge.objectives_unavailable())?;
    if !route.reviews {
        check_legacy_hub(method, params)?;
    }
    let connection = guard.connection(conn)?;
    let from = match connection.lineage.clone().or(connection.endpoint.clone()) {
        Some(id) if !id.is_empty() => id,
        _ => guard.human_id().await?.ok_or_else(RpcError::internal)?,
    };
    let sender = guard.must_endpoint(&from).await?;
    if !guard.mirrored(&bridge.config.mirror, &sender) {
        return Err(RpcError::new(
            ErrorCode::PolicyRefused,
            format!(
                "{} is not mirrored to the hub (the bridge's mirror selectors), so it can't reach the org's objectives",
                crate::views::address(&sender)
            ),
        ));
    }
    let handle = if text(&sender, "kind") == Some("human") {
        ""
    } else {
        text(&sender, "handle").unwrap_or_default()
    };
    let mut sent = params.clone();
    sent.remove("org");
    sent.remove("home");
    let mut request = json!({"from": handle, "method": method, "params": sent});
    if let Mode::Human { tty } = connection.mode {
        request["tty"] = json!(tty);
    }
    if connection.lineage.is_some() && !connection.own {
        request["narrow"] = json!(true);
    }
    let launch = launcher(&guard, method, params).cloned();
    let ready = method == "obj_chat_state" && request["params"]["state"] == "ready";
    let check = ready || method == "obj_chat_reply";
    if let Some(key) = &launch {
        verify_launcher(&guard, key, conn, &from).await?;
        if method == "obj_chat_reply" && guard.live_chat(key)?.endpoint_id.is_none() {
            return Err(chat_sync::missing());
        }
    }
    drop(guard);
    if !bridge.connected() {
        return Err(bridge.unavailable());
    }
    let Some(key) = launch else {
        bridge.outbox_flushed().await?;
        if bridge.objective_route() != Some(route) {
            return Err(RpcError::new(
                ErrorCode::Unavailable,
                "the objectives link changed",
            ));
        }
        return bridge.obj_forward_on(request, Some(route.generation)).await;
    };
    let generation = route.generation;
    if !bridge.sync_link(generation) {
        return Err(chat_sync::unavailable());
    }
    let state = if check {
        Some(bridge.check_chat(shared, generation, &key).await?)
    } else {
        None
    };
    if matches!(state, Some(ChatState::Stop | ChatState::Unknown)) {
        return Err(chat_sync::missing());
    }
    bridge.outbox_flushed().await?;
    {
        let core = shared.lock().await;
        verify_launcher(&core, &key, conn, &from).await?;
        if !key.owns(&core)
            || !bridge.sync_link(generation)
            || bridge.objective_route() != Some(route)
        {
            return Err(chat_sync::unavailable());
        }
        if state == Some(ChatState::Starting)
            && (!ready || core.live_chat(&key)?.endpoint_id.is_some())
        {
            return Err(chat_sync::unavailable());
        }
    }
    let answer = bridge.chat_forward(generation, request).await;
    let mut core = shared.lock().await;
    core.live_chat(&key)?;
    if !key.owns(&core) || !bridge.sync_link(generation) {
        return Err(chat_sync::unavailable());
    }
    let answer = answer?;
    if method == "obj_chat_state" {
        match answer["state"].as_str() {
            Some("ready") if ready => {
                verify_launcher(&core, &key, conn, &from)
                    .await
                    .map_err(|_| chat_sync::unavailable())?;
                core.bind_chat(&key, &from).await?;
            }
            Some("failed" | "ended") => core.stop_hub_chat(&key, crate::core::now_ms()).await,
            _ => return Err(chat_sync::unavailable()),
        }
    }
    Ok(answer)
}

/// `SCP_TEST_ASK_REGISTER_DELAY_MS` (with `SCP_TEST_HOOKS=1`): a pause between an ask's send and its registration or held
/// report, so a test can show a reply or a hold release never lands between them
async fn register_delay() {
    if let Some(ms) =
        super::test_hook("SCP_TEST_ASK_REGISTER_DELAY_MS").and_then(|v| v.parse::<u64>().ok())
    {
        tokio::time::sleep(Duration::from_millis(ms)).await;
    }
}

/// the `obj_ask_sent` host call for an outcome
fn ask_sent_payload(comment: &str, outcome: AskSent) -> Value {
    let mut payload = json!({"comment": comment});
    match outcome {
        AskSent::Sent { message, to } => {
            payload["message"] = json!(message);
            if let Some(to) = to {
                payload["to"] = json!(to);
            }
        }
        AskSent::Failed { error } => payload["error"] = json!(error),
    }
    payload
}

/// A local request may commit before the judge finishes, including a shadow round off the core.
pub struct ProviderAsk<'a> {
    external: &'a Arc<External>,
    tag: &'a Value,
    release: Option<(&'a Row, &'a str)>,
    state: Mutex<AskState>,
}

enum AskState {
    Sending(Option<Attempt>),
    Committed(String, Registration),
    RolledBack,
}

pub(crate) enum ReleaseRegistration {
    New(Registration, Value),
    AlreadyQueued,
}

impl<'a> ProviderAsk<'a> {
    pub(crate) fn target(tag: &Value) -> Option<&str> {
        tag["to"].as_str().filter(|to| !to.is_empty())
    }

    fn missing_target() -> RpcError {
        RpcError::new(
            ErrorCode::Unavailable,
            "the provider omitted the ask target",
        )
    }

    fn new(external: &'a Arc<External>, tag: &'a Value, attempt: Option<Attempt>) -> Self {
        Self {
            external,
            tag,
            release: None,
            state: Mutex::new(AskState::Sending(attempt)),
        }
    }

    pub(crate) fn release(
        external: &'a Arc<External>,
        tag: &'a Value,
        row: &'a Row,
        by: &'a str,
    ) -> Self {
        let attempt = external.attempts.begin("obj_ask_sent", tag.clone());
        Self {
            release: Some((row, by)),
            ..Self::new(external, tag, Some(attempt))
        }
    }

    fn payload(tag: &Value, message: &str) -> Value {
        ask_sent_payload(
            tag["comment"].as_str().unwrap_or_default(),
            AskSent::Sent {
                message: message.to_owned(),
                to: Self::target(tag).map(str::to_owned),
            },
        )
    }

    pub(crate) async fn queue(&self, core: &Core, message: &str) -> Result<i64, RpcError> {
        if self.release.is_none() {
            Self::target(self.tag).ok_or_else(Self::missing_target)?;
        }
        let payload = Self::payload(self.tag, message);
        let job = core.obj_job_add("obj_ask_sent", &payload, 0).await?;
        self.resolve_release(core).await?;
        Ok(job)
    }

    async fn resolve_release(&self, core: &Core) -> Result<(), RpcError> {
        if let Some((row, by)) = self.release {
            let hold = text(row, "id").ok_or_else(RpcError::internal)?;
            let comment = self.tag["comment"]
                .as_str()
                .ok_or_else(RpcError::internal)?;
            core.obj_atomic(async {
                core.obj_drop_ask_errors(comment).await?;
                core.resolve_hold(row, "released", Some(by)).await?;
                core.obj_state(&format!("hold:{hold}"), Some("")).await?;
                Ok(())
            })
            .await?;
        }
        Ok(())
    }

    pub(crate) fn committed(&self, message: String, job: i64) {
        let registration = self.external.reserve_ask(job, self.release.is_some());
        *locked(&self.state) = AskState::Committed(message, registration);
    }

    pub(crate) fn rolled_back(&self) -> RpcError {
        *locked(&self.state) = AskState::RolledBack;
        RpcError::new(
            ErrorCode::Unavailable,
            "could not commit the ask registration",
        )
    }

    fn into_state(self) -> AskState {
        self.state.into_inner().unwrap_or_else(|e| e.into_inner())
    }

    pub(crate) async fn finish_release(
        self,
        core: &Core,
        sent: &Value,
    ) -> Result<Option<ReleaseRegistration>, RpcError> {
        // A forwarded or duplicate request skipped the local message transaction.
        let sending = matches!(*locked(&self.state), AskState::Sending(_));
        if sending && let Some(message) = sent["id"].as_str() {
            let job = crate::store::transaction(core.store.clone(), async {
                if core.obj_ask_registering(message).await? {
                    self.resolve_release(core).await?;
                    return Ok(None);
                }
                self.queue(core, message).await.map(Some)
            })
            .await
            .map_err(|_| self.rolled_back())?;
            let Some(job) = job else {
                return Ok(Some(ReleaseRegistration::AlreadyQueued));
            };
            self.committed(message.to_owned(), job);
        }
        let tag = self.tag;
        let AskState::Committed(message, registration) = self.into_state() else {
            return Ok(None);
        };
        let payload = Self::payload(tag, &message);
        Ok(Some(ReleaseRegistration::New(registration, payload)))
    }

    // The hub confirmed delivery but the local release transaction failed.
    pub(crate) async fn recover_forward(
        core: &Core,
        external: &Arc<External>,
        tag: &Value,
        hold: &str,
        message: &str,
    ) -> Result<ReleaseRegistration, RpcError> {
        let registration = if core.obj_ask_registering(message).await? {
            ReleaseRegistration::AlreadyQueued
        } else {
            let payload = Self::payload(tag, message);
            let job = core.obj_job_add("obj_ask_sent", &payload, 0).await?;
            ReleaseRegistration::New(external.reserve_ask(job, true), payload)
        };
        if let Some(comment) = tag["comment"].as_str()
            && let Err(error) = core.obj_drop_ask_errors(comment).await
        {
            tracing::warn!(%error, %hold, "could not drop stale ask errors");
        }
        if let Err(error) = core.obj_state(&format!("hold:{hold}"), Some("")).await {
            tracing::warn!(%error, %hold, "could not clear the released ask");
        }
        Ok(registration)
    }
}

/// where an objectives send reports back: the local engine, or the external provider through its host calls
enum Sink<'a> {
    Local,
    Provider(Arc<External>, Option<&'a ProviderSend>),
}

impl Sink<'_> {
    async fn ask_sent(
        &self,
        shared: &SharedCore,
        comment: &str,
        outcome: AskSent,
    ) -> Result<(), RpcError> {
        match self {
            Sink::Local => {
                let core = shared.lock().await;
                core.lend(core.obj.engine.for_host().ask_sent(comment, outcome))
                    .await
                    .map_err(rpc)
            }
            Sink::Provider(external, _) => {
                external
                    .job(shared, "obj_ask_sent", ask_sent_payload(comment, outcome))
                    .await;
                Ok(())
            }
        }
    }

    async fn chat_unsend(
        &self,
        shared: &SharedCore,
        chat: &str,
        seq: &Value,
    ) -> Result<(), RpcError> {
        match self {
            Sink::Local => {
                let seq = seq.as_f64().unwrap_or(f64::NAN);
                let core = shared.lock().await;
                core.lend(core.obj.engine.for_host().chat_unsend(chat, seq))
                    .await
                    .map_err(rpc)
            }
            Sink::Provider(external, _) => {
                external
                    .job(shared, "obj_chat_unsend", json!({"chat": chat, "seq": seq}))
                    .await;
                Ok(())
            }
        }
    }

    async fn chat_sent(
        &self,
        shared: &SharedCore,
        chat: &str,
        seq: &Value,
    ) -> Result<(), RpcError> {
        match self {
            Sink::Local => {
                let seq = seq.as_f64().unwrap_or(f64::NAN);
                let core = shared.lock().await;
                core.lend(core.obj.engine.for_host().chat_sent(chat, seq))
                    .await
                    .map_err(rpc)
            }
            Sink::Provider(external, _) => {
                external
                    .job(shared, "obj_chat_sent", json!({"chat": chat, "seq": seq}))
                    .await;
                Ok(())
            }
        }
    }

    async fn idem_store(
        &self,
        shared: &SharedCore,
        caller: &str,
        client_id: Option<&Value>,
        result: Value,
    ) -> Result<(), RpcError> {
        let Some(Value::String(key)) = client_id else {
            return Ok(());
        };
        match self {
            Sink::Local => {
                let core = shared.lock().await;
                core.lend(core.obj.engine.for_host().idem_store(caller, key, result))
                    .await
                    .map_err(rpc)
            }
            Sink::Provider(external, Some(send)) => {
                let core = shared.lock().await;
                core.obj_queue_finish(caller, key, send, result).await?;
                external.wake_jobs(core.obj.core());
                Ok(())
            }
            Sink::Provider(external, None) => {
                let core = shared.lock().await;
                let kept = if result.is_null() {
                    json!("forgotten")
                } else {
                    json!({"result": result})
                };
                core.obj_idem_local(caller, key, Some(&kept)).await?;
                core.obj_job_drop("obj_idem_store", caller, key).await?;
                let generation = core.obj_idem_gen(caller, key, true).await?;
                let payload =
                    json!({"caller": caller, "key": key, "result": result, "gen": generation});
                tokio::spawn(external.job(shared, "obj_idem_store", payload));
                Ok(())
            }
        }
    }
}

/// a send as the connection's endpoint or the human through the policy, every send check and the judge, judged off the core,
/// answering the core it holds once the send is written, so what the send registers lands before another request (a reply to it,
/// an inbox read) takes the core
async fn judged_send_held(
    shared: &SharedCore,
    conn: ConnectionId,
    params: Map<String, Value>,
    via: Option<&str>,
    obj: &Value,
    provider_ask: Option<&ProviderAsk<'_>>,
) -> Result<(Value, OwnedMutexGuard<Core>), RpcError> {
    let mut guard = shared.clone().lock_owned().await;
    guard.policy_gate().await?;
    let connection = guard.connection(conn)?;
    let from = match connection.lineage.clone().or(connection.endpoint.clone()) {
        Some(id) if !id.is_empty() => id,
        _ => guard.human_id().await?.ok_or_else(RpcError::internal)?,
    };
    let tty = match connection.mode {
        Mode::Human { tty } => Some(tty),
        _ => None,
    };
    let origin = Origin {
        tty,
        unverified: tty == Some(false),
        link: None,
        objectives: true,
        obj_tag: Some((via, obj)),
        provider_ask,
        ..Origin::default()
    };
    let mut round = 0;
    let mut charged = Vec::new();
    loop {
        guard.judge.begin_round(true, std::mem::take(&mut charged));
        let result = guard.judged_send(&from, &params, origin).await;
        charged = guard.judge.take_charged();
        let calls = guard.judge.take_pending();
        let shadow = guard.judge.shadow.take();
        guard.judge.end_round();
        if calls.is_empty() {
            return result.map(|sent| (sent, guard));
        }
        if round + 1 >= JUDGE_ROUNDS && shadow.is_none() {
            guard.judge.abandon(calls);
            guard.judge.refund(charged);
            return Err(RpcError::new(
                ErrorCode::Unavailable,
                "the recipients or the policy kept changing while the relay judge ran: send again",
            ));
        }
        drop(guard);
        let answers = futures_util::future::join_all(calls.iter().map(|c| c.ask())).await;
        guard = shared.clone().lock_owned().await;
        guard.judge.deposit(calls, answers);
        if let Some(shadow) = shadow {
            let audited = guard.finish_shadow(shadow).await;
            guard.judge.end_round();
            return audited.and(result).map(|sent| (sent, guard));
        }
        round += 1;
    }
}

fn without(result: &Value, keys: &[&str]) -> Value {
    let mut out = result.clone();
    if let Some(o) = out.as_object_mut() {
        for key in keys {
            o.remove(*key);
        }
    }
    out
}

/// whether a provider's duplicate answer is the operation the host kept: the same ask comment or chat turn
pub(super) fn same_operation(kept: &Value, cached: &Value) -> bool {
    let id = |r: &Value| {
        let ask = &r["ask"]["id"];
        if ask.is_null() {
            r["seq"].clone()
        } else {
            ask.clone()
        }
    };
    !id(kept).is_null() && id(kept) == id(cached)
}

impl External {
    // Saving a plan or generation and running the judge can all wait off the core.
    pub(super) fn ask_attempt(&self, method: &str, result: &Value) -> Option<Attempt> {
        if method != "obj_ask" || result.get("duplicate").is_some_and(truthy) {
            return None;
        }
        let to = ProviderAsk::target(&result["send"])?;
        Some(self.attempts.begin("obj_ask_sent", json!({"to": to})))
    }
}

/// sends what an ask or a chat turn returned through the ordinary send path, as the caller's endpoint or the human, and reports it
/// back; a retried `client_id` answers its stored result without sending again
#[allow(clippy::too_many_arguments)]
async fn send(
    shared: &SharedCore,
    conn: ConnectionId,
    method: &str,
    result: Value,
    params: &Map<String, Value>,
    caller: &str,
    sink: &Sink<'_>,
    ask: Option<Attempt>,
) -> Result<Value, RpcError> {
    let client_id = params.get("client_id");
    if result.get("duplicate").is_some_and(truthy) {
        let cached = without(&result, &["duplicate", "send"]);
        let (Sink::Provider(_, None), Some(Value::String(key))) = (sink, client_id) else {
            return Ok(cached);
        };
        let kept = shared
            .lock()
            .await
            .obj_idem_local(caller, key, None)
            .await?;
        let known = kept
            .filter(|k| k.is_object())
            .map(|k| {
                if k["result"].is_null() {
                    k["prior"].clone()
                } else {
                    k["result"].clone()
                }
            })
            .filter(|k| !k.is_null());
        return Ok(match known {
            Some(known) if same_operation(&known, &cached) => {
                sink.idem_store(shared, caller, client_id, known.clone())
                    .await?;
                known
            }
            _ => {
                shared
                    .lock()
                    .await
                    .obj_idem_local(caller, key, Some(&json!({"result": cached})))
                    .await?;
                cached
            }
        });
    }
    let spec = result.get("send").filter(|s| s.is_object()).cloned();
    let out = without(&result, &["send"]);
    let Some(spec) = spec else {
        sink.idem_store(shared, caller, client_id, out.clone())
            .await?;
        return Ok(out);
    };
    let address = spec["address"].as_str().map(str::to_owned);
    let mut body = Map::new();
    body.insert("body".into(), spec["text"].clone());
    body.insert("thread".into(), spec["thread"].clone());
    let mut final_ = out.clone();
    if method == "obj_chat_send" {
        let obj = spec.get("obj").cloned().unwrap_or(Value::Null);
        let chat = params
            .get("chat")
            .map_or_else(|| "undefined".to_owned(), scp_objectives::engine::js_string);
        let sent = match &address {
            None => Err(RpcError::new(
                ErrorCode::NotFound,
                "the chat's endpoint is gone",
            )),
            Some(to) => {
                body.insert("to".into(), json!(to));
                async {
                    let (sent, guard) =
                        judged_send_held(shared, conn, body, None, &obj, None).await?;
                    if let Some(hold) = sent["held"]["hold_id"].as_str() {
                        let turn = json!({"chat": chat, "seq": out["seq"], "obj": obj});
                        guard
                            .obj_state(&format!("hold:{hold}"), Some(&turn.to_string()))
                            .await?;
                    }
                    Ok::<Value, RpcError>(sent)
                }
                .await
            }
        };
        match sent {
            Ok(sent) => {
                if !sent["held"].is_object() {
                    sink.chat_sent(shared, &chat, &out["seq"]).await?;
                }
                final_["id"] = sent["id"].clone();
            }
            Err(error) => {
                sink.chat_unsend(shared, &chat, &out["seq"]).await?;
                sink.idem_store(shared, caller, client_id, Value::Null)
                    .await?;
                return Err(error);
            }
        }
    } else {
        let comment = spec["comment"].as_str().unwrap_or_default().to_owned();
        let to = spec["to"].as_str().map(str::to_owned);
        let via = spec["via"].as_str().map(str::to_owned);
        let obj = spec.get("obj").cloned().unwrap_or(Value::Null);
        let mut ask = ask;
        let provider = match sink {
            Sink::Provider(external, _) => Some(ProviderAsk::new(external, &spec, ask.take())),
            Sink::Local => None,
        };
        let sent = match &address {
            _ if provider.is_some() && ProviderAsk::target(&spec).is_none() => {
                Err(ProviderAsk::missing_target())
            }
            None => Err(RpcError::new(
                ErrorCode::NotFound,
                "the item's agent is gone",
            )),
            Some(address) => {
                body.insert("to".into(), json!(address));
                body.insert("kind".into(), json!("request"));
                judged_send_held(shared, conn, body, via.as_deref(), &obj, provider.as_ref()).await
            }
        };
        if let Some(provider) = provider {
            match provider.into_state() {
                AskState::Sending(attempt) => ask = attempt,
                AskState::RolledBack => {}
                AskState::Committed(message, registration) => {
                    match sent {
                        Ok((_, guard)) => drop(guard),
                        Err(error) => {
                            tracing::warn!(%error, "objectives: ask judge bookkeeping failed");
                        }
                    }
                    let payload = ProviderAsk::payload(&spec, &message);
                    final_["message"] = json!(message);
                    register_delay().await;
                    if let Err(error) = sink
                        .idem_store(shared, caller, client_id, final_.clone())
                        .await
                    {
                        tracing::warn!(%error, "objectives: could not save the committed ask");
                    }
                    registration.dispatch(shared.clone(), payload).await;
                    return Ok(final_);
                }
            }
        }
        let sent = match sent {
            Ok((sent, guard)) if !sent["held"].is_object() => {
                register_delay().await;
                let id = sent["id"].as_str().unwrap_or_default().to_owned();
                let outcome = AskSent::Sent {
                    message: id.clone(),
                    to: to.clone(),
                };
                match sink {
                    Sink::Local => {
                        guard
                            .lend(guard.obj.engine.for_host().ask_sent(&comment, outcome))
                            .await
                            .map_err(rpc)?;
                        drop(ask);
                    }
                    Sink::Provider(external, _) => {
                        let payload = ask_sent_payload(&comment, outcome);
                        external.register_ask(shared, guard, payload, ask).await?;
                    }
                }
                final_["message"] = json!(id);
                None
            }
            Ok((sent, guard)) => {
                let hold = sent["held"]["hold_id"].as_str().unwrap_or_default();
                let kept = json!({"comment": comment, "to": to, "via": via, "obj": obj});
                guard
                    .obj_state(&format!("hold:{hold}"), Some(&kept.to_string()))
                    .await?;
                drop(ask);
                drop(guard);
                register_delay().await;
                Some(Ok(()))
            }
            Err(error) => {
                drop(ask);
                Some(Err(error))
            }
        };
        match sent {
            None => {}
            Some(Ok(())) => {
                sink.ask_sent(
                    shared,
                    &comment,
                    AskSent::Failed {
                        error: "held".into(),
                    },
                )
                .await?;
                final_["message"] = Value::Null;
                final_["pending"] = json!(false);
                final_["held"] = json!(true);
            }
            Some(Err(error)) => {
                let code = code_name(&error);
                sink.ask_sent(
                    shared,
                    &comment,
                    AskSent::Failed {
                        error: code.clone(),
                    },
                )
                .await?;
                final_["message"] = Value::Null;
                final_["pending"] = json!(false);
                final_["error"] = json!(code);
            }
        }
    }
    sink.idem_store(shared, caller, client_id, final_.clone())
        .await?;
    Ok(final_)
}

/// an `obj_*` call at the external provider as the connection's caller, with the host's copy of a send's `client_id` result
#[allow(clippy::too_many_arguments)]
pub(super) async fn provider_call(
    shared: &SharedCore,
    conn: ConnectionId,
    external: Arc<External>,
    actor: Option<Actor>,
    method: &str,
    params: &Map<String, Value>,
    local: Map<String, Value>,
    wait: f64,
) -> Result<Value, RpcError> {
    external.principals_fresh(shared).await?;
    let key = params
        .get("client_id")
        .and_then(Value::as_str)
        .filter(|_| method == "obj_ask" || method == "obj_chat_send");
    if key.is_some() && !external.ready(shared).await {
        return Err(RpcError::new(
            ErrorCode::Unavailable,
            "provider capabilities unavailable",
        ));
    }
    let core = shared.lock().await;
    // Principal sync and capability discovery can both outlive a session repair.
    let pcaller = if key.is_some() && matches!(actor, Some(Actor::Endpoint { .. })) {
        let live = core.obj_live_actor(conn).await?;
        core.obj_provider_caller(live.as_ref()).await?
    } else {
        core.obj_provider_caller(actor.as_ref()).await?
    };
    let mut sending = None;
    let plan = if let (Some(key), Some(home)) = (key, external.home()) {
        sending = Some(Sending::begin(&core.obj.sending, &pcaller.principal, key)?);
        drop(core);
        external
            .provider_plan(shared, &pcaller, key, home, method, &local)
            .await?
    } else {
        legacy_call(shared, core, &external, &pcaller, method, &local, key).await?
    };
    let (mut out, operation, ask, replay) = match plan {
        Plan::First(op, result, ask) => (result, Some(op), ask, false),
        Plan::Replay(result) => (result, None, None, true),
        Plan::Legacy(result, ask) => (result, None, ask, false),
    };
    if !replay && matches!(method, "obj_ask" | "obj_chat_send") && out.is_object() {
        out = send(
            shared,
            conn,
            method,
            out,
            params,
            &pcaller.principal,
            &Sink::Provider(external.clone(), operation.as_ref()),
            ask,
        )
        .await?;
    }
    drop(sending);
    shared.lock().await.obj_flush().await;
    if wait > 0.0 && method == "obj_ask" && truthy(&out["pending"]) && out["message"].is_string() {
        let item = out["ask"]["item"].as_str().unwrap_or_default().to_owned();
        let ask = out["ask"]["id"].as_str().unwrap_or_default().to_owned();
        let mut cursor: Option<String> = None;
        let until = deadline(wait);
        while pause(shared, conn, until, Duration::from_secs(1)).await {
            if let Some(answer) = provider_answer(
                shared,
                &external,
                Some(conn),
                actor.as_ref(),
                (&item, &ask),
                &mut cursor,
                until,
            )
            .await?
            {
                let mut done = out.clone();
                done["answer"] = answer;
                done["pending"] = json!(false);
                return Ok(done);
            }
        }
        return Ok(out);
    }
    if wait > 0.0
        && method == "obj_chat_messages"
        && out["messages"].as_array().is_none_or(Vec::is_empty)
    {
        let until = deadline(wait);
        while pause(shared, conn, until, Duration::from_secs(1)).await {
            let pcaller = poll_caller(shared, &external, Some(conn), actor.as_ref()).await?;
            let call = external.provider.call(&pcaller, method, local.clone());
            let left = until.saturating_duration_since(tokio::time::Instant::now());
            let Ok(again) = tokio::time::timeout(left, call).await else {
                break;
            };
            let again = again.map_err(rpc)?;
            if chat_moved(&again) {
                return Ok(again);
            }
        }
    }
    Ok(out)
}

async fn legacy_call(
    shared: &SharedCore,
    core: tokio::sync::MutexGuard<'_, Core>,
    external: &External,
    pcaller: &scp_objectives::ObjProviderCaller,
    method: &str,
    local: &Map<String, Value>,
    key: Option<&str>,
) -> Result<Plan, RpcError> {
    let principal = pcaller.principal.as_str();
    let forgotten = if let Some(key) = key {
        core.prior_provider_send(external, principal, key).await?;
        let kept = core.obj_idem_local(principal, key, None).await?;
        let object = kept.as_ref().filter(|k| k.is_object());
        if object.is_some_and(|k| k["result"].is_null() && k["boot"] == boot()) {
            let mut error = RpcError::new(
                ErrorCode::Unavailable,
                format!("the first call with client_id {key} is still running"),
            );
            if let Some(data) = error.data.as_mut() {
                data.extra.insert("retry_after".into(), json!(1));
            }
            return Err(error);
        }
        let mut pending = json!({"result": null, "boot": boot()});
        if let Some(prior) = object.map(|k| &k["result"]).filter(|r| !r.is_null()) {
            pending["prior"] = prior.clone();
        }
        core.obj_idem_local(principal, key, Some(&pending)).await?;
        kept.as_ref().is_some_and(|k| k == "forgotten")
    } else {
        false
    };
    drop(core);
    if let Some(key) = key
        && forgotten
    {
        if let Err(error) = external.legacy_forget(principal, key).await {
            shared
                .lock()
                .await
                .obj_idem_local(principal, key, Some(&json!("forgotten")))
                .await?;
            return Err(error);
        }
        let core = shared.lock().await;
        core.obj_job_drop("obj_idem_store", principal, key).await?;
        core.obj_idem_gen(principal, key, true).await?;
    }
    match external.provider.call(pcaller, method, local.clone()).await {
        Ok(out) => {
            let ask = external.ask_attempt(method, &out);
            if let Some(key) = key {
                shared
                    .lock()
                    .await
                    .obj_idem_gen(principal, key, true)
                    .await?;
            }
            Ok(Plan::Legacy(out, ask))
        }
        Err(error) => {
            if let Some(key) = key {
                let core = shared.lock().await;
                let pending = core.obj_idem_local(principal, key, None).await?;
                if let Some(pending) = pending.filter(|p| p.is_object() && p["result"].is_null()) {
                    let restored = match pending.get("prior") {
                        Some(prior) => json!({"result": prior}),
                        None => Value::Null,
                    };
                    core.obj_idem_local(principal, key, Some(&restored)).await?;
                }
            }
            Err(rpc(error))
        }
    }
}

/// an ask's answer comment at the provider, read from the item's comments from where the last read stopped
pub(super) async fn provider_answer(
    shared: &SharedCore,
    external: &External,
    conn: Option<ConnectionId>,
    actor: Option<&Actor>,
    (item, ask): (&str, &str),
    cursor: &mut Option<String>,
    until: tokio::time::Instant,
) -> Result<Option<Value>, RpcError> {
    let limit = external
        .provider
        .limits()
        .get("objPageMax")
        .and_then(Value::as_u64)
        .unwrap_or(200)
        .min(200);
    for _ in 0..ANSWER_PAGES {
        if tokio::time::Instant::now() >= until {
            return Ok(None);
        }
        let caller = poll_caller(shared, external, conn, actor).await?;
        let mut params = Map::new();
        params.insert("type".into(), json!("comment"));
        params.insert("item".into(), json!(item));
        params.insert("limit".into(), json!(limit));
        if let Some(c) = cursor.as_deref() {
            params.insert("cursor".into(), json!(c));
        }
        let call = external.provider.call(&caller, "obj_records", params);
        let left = until.saturating_duration_since(tokio::time::Instant::now());
        let Ok(got) = tokio::time::timeout(left, call).await else {
            return Ok(None);
        };
        let got = got.map_err(rpc)?;
        if let Some(answer) = got["records"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|r| r["kind"] == "answer" && r["reply_to"] == ask)
        {
            return Ok(Some(answer.clone()));
        }
        match got["cursor"].as_str() {
            Some(next) if !next.is_empty() => *cursor = Some(next.to_owned()),
            _ => return Ok(None),
        }
    }
    Ok(None)
}

/// the provider caller for a poll that may disclose a result: the principals synced and the caller derived again, so a revoked
/// authority does not keep reading; with the connection that waits, its actor is derived again from the live connection too
pub(super) async fn poll_caller(
    shared: &SharedCore,
    external: &External,
    conn: Option<ConnectionId>,
    actor: Option<&Actor>,
) -> Result<scp_objectives::ObjProviderCaller, RpcError> {
    external.principals_fresh(shared).await?;
    let core = shared.lock().await;
    match conn {
        Some(conn) => {
            let actor = core.obj_live_actor(conn).await?;
            core.obj_provider_caller(actor.as_ref()).await
        }
        None => core.obj_provider_caller(actor).await,
    }
}

/// the objectives topic (`local/#obj.<space>[.<n>]`) a subscribe, unsubscribe or mute names: its address and name
pub(crate) fn obj_topic(params: &Map<String, Value>) -> Option<(String, String)> {
    let address = params.get("topic").and_then(Value::as_str)?;
    let named = scp_core::topic::parse(address, &["me", "local", super::HUMAN_NAME])?;
    (named.name.starts_with("obj.") && named.org.is_none())
        .then(|| (address.trim().to_owned(), named.name))
}

/// an objectives topic of the org's hub (`<org>/#obj.<space>[.<n>]`) a subscribe, unsubscribe or mute names
pub(crate) fn org_obj_topic(params: &Map<String, Value>) -> Option<String> {
    let address = params.get("topic").and_then(Value::as_str)?;
    let named = scp_core::topic::parse(address, &["me", "local", super::HUMAN_NAME])?;
    (named.name.starts_with("obj.") && named.org.is_some()).then(|| address.trim().to_owned())
}

/// a subscribe, unsubscribe or mute on an objectives topic of the org's hub, forwarded as `obj_subscribe`
pub(crate) async fn org_subscription(
    shared: SharedCore,
    mut guard: OwnedMutexGuard<Core>,
    conn: ConnectionId,
    method: &str,
    params: &Map<String, Value>,
) -> Result<Value, RpcError> {
    guard.admit_call(conn, method).await?;
    let Some(topic) = org_obj_topic(params) else {
        return Err(RpcError::internal());
    };
    let muted = muted_param(method, params)?;
    let mut target = Map::new();
    target.insert("topic".into(), json!(topic));
    let on = match (method, muted) {
        ("subscribe", _) => true,
        ("unsubscribe", _) => false,
        (_, muted) => !muted.unwrap_or(false),
    };
    let replay = params.get("replay").filter(|_| method == "subscribe");
    let answer = forward(
        &shared,
        guard,
        conn,
        "obj_subscribe",
        &subscribe_params(&target, on, replay),
    )
    .await?;
    let out = match (method, muted) {
        ("subscribe", _) => {
            let events = if replay_count(replay) == 0 {
                Vec::new()
            } else {
                answer["events"].as_array().cloned().unwrap_or_default()
            };
            subscribed(&topic, events)
        }
        ("unsubscribe", _) => json!({"unsubscribed": !truthy(&answer["subscribed"])}),
        (_, muted) => json!({"topic": topic, "muted": muted.unwrap_or(false)}),
    };
    shared.lock().await.obj_flush().await;
    Ok(out)
}

fn subscribe_params(
    target: &Map<String, Value>,
    on: bool,
    replay: Option<&Value>,
) -> Map<String, Value> {
    let mut p = target.clone();
    p.insert("on".into(), json!(on));
    if let Some(replay) = replay {
        p.insert("replay".into(), replay.clone());
    }
    p
}

/// how many past events a subscribe replays: `true` 20, a number up to 100
fn replay_count(replay: Option<&Value>) -> i64 {
    match replay {
        Some(Value::Bool(true)) => 20,
        Some(Value::Number(n)) => n.as_f64().map_or(0, |f| f.floor().clamp(0.0, 100.0) as i64),
        _ => 0,
    }
}

fn subscribed(topic: &str, events: Vec<Value>) -> Value {
    let mut out = json!({"topic": topic, "cursor": 0, "replayed": events.len()});
    if !events.is_empty() {
        out["events"] = json!(events);
    }
    out
}

fn muted_param(method: &str, params: &Map<String, Value>) -> Result<Option<bool>, RpcError> {
    if method != "mute" {
        return Ok(None);
    }
    params
        .get("muted")
        .and_then(Value::as_bool)
        .map(Some)
        .ok_or_else(|| RpcError::invalid_params("muted is true or false"))
}

/// a subscribe, unsubscribe or mute on an objectives topic at the external provider, as `obj_subscribe`, off the core
pub(crate) async fn provider_subscription(
    shared: SharedCore,
    mut guard: OwnedMutexGuard<Core>,
    conn: ConnectionId,
    method: &str,
    params: &Map<String, Value>,
) -> Result<Value, RpcError> {
    guard.admit_call(conn, method).await?;
    let (Some((topic, _)), Some(external)) = (obj_topic(params), guard.obj.external.clone()) else {
        return Err(RpcError::internal());
    };
    let muted = muted_param(method, params)?;
    let actor = guard.obj_actor(conn)?;
    let caller = guard.obj_provider_caller(actor.as_ref()).await?;
    drop(guard);
    external.principals_fresh(&shared).await?;
    let mut target = Map::new();
    target.insert("topic".into(), json!(topic));
    let (provider, caller) = (&external.provider, &caller);
    let call = |p: Map<String, Value>| async move {
        provider.call(caller, "obj_subscribe", p).await.map_err(rpc)
    };
    let out = match (method, muted) {
        ("subscribe", _) => {
            let replay = params.get("replay");
            let answer = call(subscribe_params(&target, true, replay)).await?;
            let events = if replay_count(replay) == 0 {
                Vec::new()
            } else {
                answer["events"].as_array().cloned().unwrap_or_default()
            };
            subscribed(&topic, events)
        }
        ("unsubscribe", _) => {
            let left = call(subscribe_params(&target, false, None)).await?;
            json!({"unsubscribed": !truthy(&left["subscribed"])})
        }
        (_, muted) => {
            let muted = muted.unwrap_or(false);
            call(subscribe_params(&target, !muted, None)).await?;
            json!({"topic": topic, "muted": muted})
        }
    };
    shared.lock().await.obj_flush().await;
    Ok(out)
}

impl Core {
    async fn check_obj_write(&mut self, caller: &ObjCaller, method: &str) -> Result<(), RpcError> {
        if !OBJ_MUTATING.contains(&method) {
            return Ok(());
        }
        if caller.read_only {
            return Err(unauthorized("this session only reads objectives"));
        }
        if self.obj.local_review_writer() {
            return Ok(());
        }
        if self.obj.review == ReviewPolicy::Unknown {
            let table = self
                .store
                .all(
                    "SELECT 1 AS y FROM sqlite_master WHERE type = 'table' AND name = 'obj_review_policy'",
                    &[],
                )
                .await?;
            if table.is_empty() {
                return Ok(());
            }
            self.obj.review = ReviewPolicy::TablePresent;
        }
        if self.obj.review == ReviewPolicy::TablePresent {
            let marker = self
                .store
                .all("SELECT 1 AS y FROM obj_review_policy WHERE space = ''", &[])
                .await?;
            if marker.is_empty() {
                return Ok(());
            }
            self.obj.review = ReviewPolicy::Required;
        }
        Err(RpcError::new(
            ErrorCode::Unavailable,
            "this home requires review support",
        ))
    }

    /// a SPEC 20 subscribe, unsubscribe or mute on an objectives topic of the local engine, as `obj_subscribe`; None for any other
    /// topic and while an external provider serves objectives
    pub(crate) async fn obj_subscription(
        &mut self,
        conn: ConnectionId,
        method: &str,
        params: &Map<String, Value>,
    ) -> Result<Option<Value>, RpcError> {
        let Some((topic, name)) = obj_topic(params) else {
            return Ok(None);
        };
        if self.obj.external.is_some() {
            return Ok(None);
        }
        let caller = self.obj_conn_caller(conn).await?;
        self.check_obj_write(&caller, "obj_subscribe").await?;
        let target = self
            .lend(self.obj.engine.for_host().topic_target(&caller, &name))
            .await
            .map_err(rpc)?
            .ok_or_else(|| RpcError::new(ErrorCode::NotFound, format!("no topic {topic}")))?;
        let muted = muted_param(method, params)?;
        let out = match (method, muted) {
            ("subscribe", _) => {
                let mut atomic = serde_json::Map::new();
                atomic.insert("topic".into(), json!(topic));
                atomic.insert("on".into(), json!(true));
                if let Some(replay) = params.get("replay") {
                    atomic.insert("replay".into(), replay.clone());
                }
                let subbed = self.obj_call(&caller, "obj_subscribe", atomic).await?;
                let events = if replay_count(params.get("replay")) == 0 {
                    Vec::new()
                } else {
                    subbed["events"].as_array().cloned().unwrap_or_default()
                };
                subscribed(&topic, events)
            }
            ("unsubscribe", _) => {
                let left = self
                    .obj_call(
                        &caller,
                        "obj_subscribe",
                        subscribe_params(&target, false, None),
                    )
                    .await?;
                json!({"unsubscribed": !truthy(&left["subscribed"])})
            }
            (_, muted) => {
                let muted = muted.unwrap_or(false);
                self.obj_call(
                    &caller,
                    "obj_subscribe",
                    subscribe_params(&target, !muted, None),
                )
                .await?;
                json!({"topic": topic, "muted": muted})
            }
        };
        self.obj_flush().await;
        Ok(Some(out))
    }

    /// a held chat turn whose hold was refused stays unsent
    pub(crate) async fn obj_hold_refused(&mut self, hold: &str) -> Result<(), RpcError> {
        let Some(kept) = self.obj_state(&format!("hold:{hold}"), None).await? else {
            return Ok(());
        };
        if kept.is_empty() {
            return Ok(());
        }
        let turn: Value = serde_json::from_str(&kept).unwrap_or(Value::Null);
        if let Some(chat) = turn["chat"].as_str() {
            match self.obj.external.clone() {
                Some(external) => {
                    external
                        .job_held(
                            self,
                            "obj_chat_unsend",
                            json!({"chat": chat, "seq": turn["seq"]}),
                        )
                        .await?;
                }
                None => {
                    let seq = turn["seq"].as_f64().unwrap_or(f64::NAN);
                    self.lend(self.obj.engine.for_host().chat_unsend(chat, seq))
                        .await
                        .map_err(rpc)?;
                }
            }
        }
        self.obj_state(&format!("hold:{hold}"), Some("")).await?;
        self.obj_flush().await;
        Ok(())
    }

    /// a held ask whose hold was released: its message now takes the answer; a held chat turn now shows
    pub(crate) async fn obj_hold_released(
        &mut self,
        hold: &str,
        ask: &Value,
        released: &Value,
    ) -> Result<(), RpcError> {
        let Some(id) = released["id"].as_str() else {
            return Ok(());
        };
        if let Some(chat) = ask["chat"].as_str() {
            let seq = &ask["seq"];
            match self.obj.external.clone() {
                Some(external) => {
                    external
                        .job_held(self, "obj_chat_sent", json!({"chat": chat, "seq": seq}))
                        .await?;
                }
                None => {
                    let seq = seq.as_f64().unwrap_or(f64::NAN);
                    self.lend(self.obj.engine.for_host().chat_sent(chat, seq))
                        .await
                        .map_err(rpc)?;
                }
            }
            self.obj_state(&format!("hold:{hold}"), Some("")).await?;
            return Ok(());
        }
        match self.obj.external.clone() {
            Some(external) => {
                external
                    .job_held(self, "obj_ask_sent", ProviderAsk::payload(ask, id))
                    .await?;
            }
            None => {
                let comment = ask["comment"].as_str().unwrap_or_default();
                let outcome = AskSent::Sent {
                    message: id.to_owned(),
                    to: ask["to"].as_str().map(str::to_owned),
                };
                self.lend(self.obj.engine.for_host().ask_sent(comment, outcome))
                    .await
                    .map_err(rpc)?;
            }
        }
        self.obj_state(&format!("hold:{hold}"), Some("")).await?;
        Ok(())
    }
}
