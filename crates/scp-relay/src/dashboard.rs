//! Stable v1 dashboard data and event streams, authenticated on every request.
use crate::{
    AuthOutcome, AuthRequest, Identity,
    http::{self, ApiError, ApiResult, AppState, RequestAuth, backend},
    iso, now_ms,
};
use axum::{
    Json, Router,
    extract::{
        Query, State, WebSocketUpgrade,
        ws::{CloseFrame, Message},
    },
    http::{Method, StatusCode, header},
    middleware::{self, Next},
    response::{
        IntoResponse, Response, Sse,
        sse::{Event, KeepAlive},
    },
    routing::{get, post},
};
use futures_util::{SinkExt, StreamExt, stream};
use scp_relay_store::Role;
use serde_json::{Value, json};
use std::{collections::HashMap, convert::Infallible, time::Duration};

async fn identity(s: &AppState, request: &AuthRequest) -> ApiResult<Identity> {
    http::authenticate(s, request).await.map_err(|e| {
        if e.0 == StatusCode::UNAUTHORIZED {
            ApiError(e.0, json!({"error":"unauthorized"}))
        } else {
            e
        }
    })
}
enum Validation {
    Valid,
    Invalid,
    Unavailable,
}
async fn valid(s: &AppState, request: &AuthRequest, original: &Identity) -> Validation {
    match s.auth.authenticate(request).await {
        AuthOutcome::Identity(i) => {
            let a = i.grant();
            let b = original.grant();
            if a.token_id == b.token_id
                && a.user_id == b.user_id
                && a.actor_id == b.actor_id
                && a.role == b.role
                && a.scoped == b.scoped
                && a.labels == b.labels
                && a.expires_at > now_ms()
            {
                Validation::Valid
            } else {
                Validation::Invalid
            }
        }
        AuthOutcome::Unavailable(_) => Validation::Unavailable,
        _ => Validation::Invalid,
    }
}
async fn session(
    State(s): State<AppState>,
    RequestAuth(request): RequestAuth,
) -> ApiResult<Json<Value>> {
    let i = identity(&s, &request).await?;
    let members = s.store.members(&i.account.id).await.map_err(backend)?;
    let (devices, tokens) = s
        .store
        .credential_counts(&i.account.id, now_ms())
        .await
        .map_err(backend)?;
    Ok(Json(
        json!({"org":{"handle":i.account.handle,"name":i.account.handle},"member":{"id":i.member.id,"name":i.member.name,"role":i.member.role},"members":members.into_iter().map(|m|json!({"id":m.id,"name":m.name})).collect::<Vec<_>>(),"devices":devices,"tokens":tokens,"scoped":i.scoped}),
    ))
}
/// Owners and admins review held messages and turn the judge on or off, with a credential that never connected to the
/// hub, so the agents of a machine cannot review their own holds; members do not.
async fn reviewer(s: &AppState, request: &AuthRequest) -> ApiResult<Identity> {
    let i = identity(s, request).await?;
    if !matches!(i.member.role, Role::Owner | Role::Admin) {
        return Err(ApiError(
            StatusCode::FORBIDDEN,
            json!({"error":"forbidden","message":"only owners and admins review held messages"}),
        ));
    }
    let linked = s
        .store
        .machines(&i.account.id)
        .await
        .map_err(backend)?
        .iter()
        .any(|m| m.token_id == i.credential.id)
        || s.store
            .hub_credential(&i.account.id, &i.credential.id)
            .await
            .map_err(backend)?;
    if linked {
        return Err(ApiError(
            StatusCode::FORBIDDEN,
            json!({"error":"forbidden","message":"a credential that connects to the hub reviews no held messages: use one of your own"}),
        ));
    }
    Ok(i)
}
fn reviewed_by(i: &Identity) -> String {
    i.member
        .email
        .clone()
        .filter(|e| !e.is_empty())
        .unwrap_or_else(|| i.member.name.clone())
}
fn hub_error(error: Value) -> ApiError {
    let code = error["data"]["code"]
        .as_str()
        .unwrap_or("unavailable")
        .to_owned();
    let status = match code.as_str() {
        "not_found" => StatusCode::NOT_FOUND,
        "invalid_params" => StatusCode::BAD_REQUEST,
        "unavailable" => StatusCode::SERVICE_UNAVAILABLE,
        _ => StatusCode::CONFLICT,
    };
    ApiError(
        status,
        json!({"error":code,"message":error["message"],"data":error["data"]}),
    )
}
fn bad_request(message: &str) -> ApiError {
    ApiError(
        StatusCode::BAD_REQUEST,
        json!({"error":"invalid_request","message":message}),
    )
}
fn body_object(body: &[u8]) -> ApiResult<serde_json::Map<String, Value>> {
    match serde_json::from_slice::<Value>(body) {
        Ok(Value::Object(map)) => Ok(map),
        _ => Err(bad_request("the body is a JSON object")),
    }
}
async fn judge(
    State(s): State<AppState>,
    RequestAuth(request): RequestAuth,
    method: Method,
    body: axum::body::Bytes,
) -> ApiResult<Json<Value>> {
    let i = reviewer(&s, &request).await?;
    if method == Method::POST {
        let enabled = body_object(&body)?
            .get("enabled")
            .and_then(Value::as_bool)
            .ok_or_else(|| bad_request("enabled is true or false"))?;
        s.store
            .set_judge_enabled(&i.account.id, enabled, now_ms())
            .await
            .map_err(backend)?;
    }
    let enabled = s
        .store
        .judge_enabled(&i.account.id)
        .await
        .map_err(backend)?;
    Ok(Json(
        json!({"enabled":enabled,"configured":s.hub.judge_configured()}),
    ))
}
async fn holds(
    State(s): State<AppState>,
    RequestAuth(request): RequestAuth,
    Query(query): Query<HashMap<String, String>>,
) -> ApiResult<Json<Value>> {
    let i = reviewer(&s, &request).await?;
    if !s.hub.judge_configured() {
        return Ok(Json(json!({"holds":[]})));
    }
    s.hub
        .judge_holds(&i.account, query.get("state").map(String::as_str))
        .await
        .map(Json)
        .map_err(hub_error)
}
async fn hold_review(
    State(s): State<AppState>,
    RequestAuth(request): RequestAuth,
    axum::extract::Path(action): axum::extract::Path<String>,
    body: axum::body::Bytes,
) -> ApiResult<Json<Value>> {
    let i = reviewer(&s, &request).await?;
    let body = body_object(&body)?;
    let id = body
        .get("id")
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty() && id.len() <= 128)
        .ok_or_else(|| bad_request("name the hold's id"))?;
    let review = crate::hub::Review::new(
        &action,
        &reviewed_by(&i),
        body.get("reason").and_then(Value::as_str),
        body.get("redacted") == Some(&Value::Bool(true)),
    )
    .map_err(|message| bad_request(&message))?;
    let result = if review.action == "release" {
        s.hub
            .judge_release(&i.account, id, review.redacted, &review.by)
            .await
    } else {
        s.hub
            .judge_refuse(
                &i.account,
                id,
                review.reason.as_deref().unwrap_or(""),
                &review.by,
            )
            .await
    };
    result.map(Json).map_err(hub_error)
}
fn include_historic(query: &HashMap<String, String>) -> bool {
    query
        .get("historic")
        .is_some_and(|v| matches!(v.as_str(), "1" | "true"))
}
async fn overview(
    State(s): State<AppState>,
    RequestAuth(request): RequestAuth,
    Query(query): Query<HashMap<String, String>>,
) -> ApiResult<Json<Value>> {
    let i = identity(&s, &request).await?;
    Ok(Json(
        s.hub
            .overview_historic(&i.account, 20, include_historic(&query))
            .await
            .map_err(|_| {
                ApiError(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    json!({"error":"server_error"}),
                )
            })?,
    ))
}
async fn topics(
    State(s): State<AppState>,
    RequestAuth(request): RequestAuth,
) -> ApiResult<Json<Value>> {
    let i = identity(&s, &request).await?;
    Ok(Json(s.hub.topic_board(&i.account).await.map_err(|_| {
        ApiError(
            StatusCode::INTERNAL_SERVER_ERROR,
            json!({"error":"server_error"}),
        )
    })?))
}
async fn graph(
    State(s): State<AppState>,
    RequestAuth(request): RequestAuth,
    Query(query): Query<HashMap<String, String>>,
) -> ApiResult<Json<Value>> {
    let i = identity(&s, &request).await?;
    let minutes = query
        .get("minutes")
        .and_then(|v| v.parse::<f64>().ok())
        .filter(|v| v.is_finite())
        .map(|v| v.floor().clamp(1.0, 60.0) as i64)
        .unwrap_or(15);
    Ok(Json(
        s.hub
            .graph_historic(&i.account, minutes, include_historic(&query))
            .await
            .map_err(|_| {
                ApiError(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    json!({"error":"server_error"}),
                )
            })?,
    ))
}
/// What a dashboard stream sends for one hub frame: an objectives frame only to a member who may see it (with `?obj=1`), and after an
/// event the member's unread count when it changed.
struct ObjStream {
    member: Option<String>,
    unread: i64,
}
impl ObjStream {
    async fn frames(&mut self, s: &AppState, i: &Identity, mut value: Value) -> Vec<Value> {
        let Some(audience) = value
            .as_object_mut()
            .and_then(|m| m.remove(crate::hub::OBJ_AUDIENCE))
        else {
            return vec![value];
        };
        let Some(member) = &self.member else {
            return Vec::new();
        };
        if !audience
            .as_array()
            .is_some_and(|a| a.iter().any(|m| m.as_str() == Some(member)))
        {
            return Vec::new();
        }
        let obj = value["type"] == "obj";
        let mut out = vec![value];
        if obj
            && let Some(unread) = s.hub.obj_unread(&i.account, member).await
            && unread != self.unread
        {
            self.unread = unread;
            out.push(json!({"type":"obj_inbox","at":iso(now_ms()),"unread":unread}));
        }
        out
    }
}
async fn events(
    State(s): State<AppState>,
    RequestAuth(request): RequestAuth,
    Query(query): Query<HashMap<String, String>>,
    upgrade: Result<WebSocketUpgrade, axum::extract::ws::rejection::WebSocketUpgradeRejection>,
) -> ApiResult<Response> {
    let i = identity(&s, &request).await?;
    let mut obj = ObjStream {
        member: (query.get("obj").is_some_and(|v| v == "1") && s.hub.objectives_served())
            .then(|| format!("mb_{}", i.member.name)),
        unread: -1,
    };
    let mut receiver = s.hub.dashboard_events(&i.account).await;
    let mut shutdown = s.hub.dashboard_shutdown();
    let period = Duration::from_millis(s.limits.duration("revalidateMs", 300000).max(1));
    let mut revalidate = tokio::time::interval_at(tokio::time::Instant::now() + period, period);
    let hello = json!({"type":"hello","at":iso(now_ms())});
    if request
        .headers
        .get(header::UPGRADE)
        .and_then(|h| h.to_str().ok())
        .is_some_and(|h| h.eq_ignore_ascii_case("websocket"))
    {
        let upgrade = upgrade
            .map_err(|_| ApiError(StatusCode::BAD_REQUEST, json!({"error":"invalid_request"})))?;
        return Ok(upgrade.max_message_size(4096).max_frame_size(4096).on_upgrade(move |socket| async move {
            let (mut sink, mut stream) = socket.split();
            let mut outgoing = std::collections::VecDeque::from([Message::Text(hello.to_string().into())]);
            loop {
                if let Some(message) = outgoing.pop_front() {
                    if !matches!(tokio::time::timeout(Duration::from_secs(2), sink.send(message)).await, Ok(Ok(()))) { break; }
                    continue;
                }
                tokio::select! {
                    _ = shutdown.changed() => break,
                    _ = revalidate.tick() => if matches!(valid(&s, &request, &i).await, Validation::Invalid) {
                        let _ = tokio::time::timeout(Duration::from_secs(2), sink.send(Message::Close(Some(CloseFrame { code:4003, reason:"unauthorized".into() })))).await;
                        break;
                    },
                    value = receiver.recv() => match value {
                        Ok(value) => outgoing.extend(obj.frames(&s, &i, value).await.into_iter().map(|v| Message::Text(v.to_string().into()))),
                        Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {},
                        Err(_) => break,
                    },
                    value = stream.next() => match value {
                        Some(Ok(Message::Text(text))) if text == "ping" => outgoing.push_back(Message::Text("pong".into())),
                        None | Some(Err(_)) | Some(Ok(Message::Close(_))) => break,
                        _ => {},
                    }
                }
            }
        }));
    }
    let events = stream::unfold(
        (
            s,
            request,
            i,
            receiver,
            shutdown,
            revalidate,
            std::collections::VecDeque::from([hello]),
            obj,
        ),
        |(s, request, i, mut receiver, mut shutdown, mut revalidate, mut queue, mut obj)| async move {
            let value = loop {
                if let Some(value) = queue.pop_front() {
                    break value;
                }
                tokio::select! {
                    _ = shutdown.changed() => return None,
                    _ = revalidate.tick() => if matches!(valid(&s, &request, &i).await, Validation::Invalid) { return None; },
                    value = receiver.recv() => match value {
                        Ok(value) => queue.extend(obj.frames(&s, &i, value).await),
                        Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {},
                        Err(_) => return None,
                    }
                }
            };
            Some((
                Ok::<_, Infallible>(Event::default().data(value.to_string())),
                (s, request, i, receiver, shutdown, revalidate, queue, obj),
            ))
        },
    );
    Ok(Sse::new(events)
        .keep_alive(
            KeepAlive::new()
                .interval(Duration::from_secs(25))
                .text("heartbeat"),
        )
        .into_response())
}
/// The member a signed-in request acts as in objectives.
fn obj_member(i: &Identity) -> crate::hub::ObjMember {
    crate::hub::ObjMember {
        name: i.member.name.clone(),
        role: i.member.role,
        scoped: i.scoped,
    }
}
fn no_objectives() -> ApiError {
    ApiError(
        StatusCode::NOT_FOUND,
        json!({"error":"not_found","message":"this relay serves no objectives"}),
    )
}
/// `POST /v1/obj/rpc`: objectives methods for a signed-in member (SPEC 21.11).
async fn obj_rpc(
    State(s): State<AppState>,
    RequestAuth(request): RequestAuth,
    body: axum::body::Bytes,
) -> ApiResult<Json<Value>> {
    let i = identity(&s, &request).await?;
    if !s.hub.objectives_served() {
        return Err(no_objectives());
    }
    let Ok(body) = serde_json::from_slice::<Value>(&body) else {
        return Ok(Json(crate::hub::unparsable(&String::from_utf8_lossy(
            &body,
        ))));
    };
    Ok(Json(s.hub.obj_rpc(&i.account, &obj_member(&i), body).await))
}
/// `GET /v1/obj/bootstrap`: what the objectives app paints first.
async fn obj_bootstrap(
    State(s): State<AppState>,
    RequestAuth(request): RequestAuth,
) -> ApiResult<Json<Value>> {
    let i = identity(&s, &request).await?;
    if !s.hub.objectives_served() {
        return Err(no_objectives());
    }
    s.hub
        .obj_bootstrap(&i.account, &obj_member(&i))
        .await
        .map(Json)
        .map_err(hub_error)
}
async fn headers(
    State(s): State<AppState>,
    request: axum::extract::Request,
    next: Next,
) -> Response {
    let origin = request
        .headers()
        .get(header::ORIGIN)
        .filter(|v| {
            v.to_str().is_ok_and(|v| {
                s.cors_origins
                    .iter()
                    .any(|allowed| allowed != "*" && allowed != "null" && allowed == v)
            })
        })
        .cloned();
    let methods = if [
        "/v1/dashboard/judge",
        "/v1/dashboard/holds/",
        "/v1/obj/rpc",
        "/obj/rpc",
    ]
    .iter()
    .any(|path| request.uri().path().starts_with(path))
    {
        "GET, POST, OPTIONS"
    } else {
        "GET, OPTIONS"
    };
    let mut response = if request.method() == Method::OPTIONS {
        StatusCode::NO_CONTENT.into_response()
    } else {
        next.run(request).await
    };
    let headers = response.headers_mut();
    headers.insert(header::CACHE_CONTROL, "no-store".parse().unwrap());
    // All dashboard responses vary by origin, including denied origins.
    headers.insert(header::VARY, "origin".parse().unwrap());
    if let Some(origin) = origin {
        headers.insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, origin);
        headers.insert(
            header::ACCESS_CONTROL_ALLOW_HEADERS,
            "authorization, content-type".parse().unwrap(),
        );
        headers.insert(
            header::ACCESS_CONTROL_ALLOW_METHODS,
            methods.parse().unwrap(),
        );
        headers.insert(header::ACCESS_CONTROL_MAX_AGE, "600".parse().unwrap());
    }
    response
}
pub(crate) fn routes(router: Router<AppState>, state: &AppState) -> Router<AppState> {
    router.merge(
        Router::new()
            .route(
                "/v1/dashboard/session",
                get(session).options(|| async { StatusCode::NO_CONTENT }),
            )
            .route(
                "/v1/dashboard/overview",
                get(overview).options(|| async { StatusCode::NO_CONTENT }),
            )
            .route(
                "/v1/dashboard/topics",
                get(topics).options(|| async { StatusCode::NO_CONTENT }),
            )
            .route(
                "/v1/dashboard/graph",
                get(graph).options(|| async { StatusCode::NO_CONTENT }),
            )
            .route(
                "/v1/dashboard/events",
                get(events).options(|| async { StatusCode::NO_CONTENT }),
            )
            .route(
                "/v1/dashboard/judge",
                get(judge)
                    .post(judge)
                    .options(|| async { StatusCode::NO_CONTENT }),
            )
            .route(
                "/v1/dashboard/holds",
                get(holds).options(|| async { StatusCode::NO_CONTENT }),
            )
            .route(
                "/v1/dashboard/holds/{action}",
                post(hold_review).options(|| async { StatusCode::NO_CONTENT }),
            )
            .route(
                "/v1/obj/rpc",
                post(obj_rpc).options(|| async { StatusCode::NO_CONTENT }),
            )
            .route(
                "/v1/obj/bootstrap",
                get(obj_bootstrap).options(|| async { StatusCode::NO_CONTENT }),
            )
            .route(
                "/obj/rpc",
                post(obj_rpc).options(|| async { StatusCode::NO_CONTENT }),
            )
            .route(
                "/obj/bootstrap",
                get(obj_bootstrap).options(|| async { StatusCode::NO_CONTENT }),
            )
            .layer(middleware::from_fn_with_state(state.clone(), headers)),
    )
}
#[cfg(test)]
mod tests {
    #[test]
    fn openapi_covers_router() {
        let yaml = include_str!("../../../docs/openapi/relay-dashboard.yaml");
        let paths: Vec<_> = include_str!("dashboard.rs")
            .split(".route(")
            .skip(1)
            .filter_map(|part| part.split('"').nth(1))
            .filter(|path| path.starts_with(concat!("/v1/", "dashboard/")))
            .collect();
        assert_eq!(paths.len(), 8);
        assert_eq!(yaml.matches("name: historic").count(), 2);
        assert_eq!(yaml.matches("        historic:").count(), 2);
        assert!(yaml.contains("        active_at:"));
        for path in paths {
            assert!(yaml.contains(&format!("  {path}:")), "missing {path}");
        }
    }
}
