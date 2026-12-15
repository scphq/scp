#![cfg(feature = "http")]
use axum::{Router, body::Bytes, extract::Request, http::StatusCode, response::IntoResponse};
use scp_core::protocol::ErrorCode;
use scp_objectives::{
    CursorStore, HttpClientOptions, HttpObjectivesProvider, HttpProviderOptions, ObjProviderCaller,
    ObjProviderFrame, ObjectivesClient, ObjectivesProvider, ProviderSecret, types::ObjCallerKind,
};
use serde_json::{Map, Value, json};
use std::{
    future::Future,
    pin::Pin,
    sync::{Arc, Mutex},
    time::Duration,
};

type Answer = Pin<Box<dyn Future<Output = (u16, String)> + Send>>;
type Handler = Arc<dyn Fn(Seen) -> Answer + Send + Sync>;

#[derive(Clone, Debug)]
struct Seen {
    path: String,
    query: String,
    auth: Option<String>,
    caller: Option<String>,
    body: Value,
}

fn header(req: &Request, name: &str) -> Option<String> {
    req.headers()
        .get(name)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned)
}

/// A provider on a loopback port: `/capabilities` answers itself, every other request goes to `answer`.
async fn serve(answer: Handler) -> (String, Arc<Mutex<Vec<Seen>>>) {
    let seen = Arc::new(Mutex::new(Vec::<Seen>::new()));
    let log = seen.clone();
    let app = Router::new().fallback(move |req: Request| {
        let answer = answer.clone();
        let log = log.clone();
        async move {
            let (auth, caller) = (header(&req, "authorization"), header(&req, "x-scp-obj-caller"));
            let path = req.uri().path().to_owned();
            let query = req.uri().query().unwrap_or("").to_owned();
            let bytes: Bytes = axum::body::to_bytes(req.into_body(), 1 << 20).await.unwrap_or_default();
            let seen = Seen { path: path.clone(), query, auth, caller, body: serde_json::from_slice(&bytes).unwrap_or(Value::Null) };
            log.lock().unwrap().push(seen.clone());
            let (status, body) = if path == "/capabilities" {
                (200, json!({"capabilities": ["objectives.views"], "limits": {"objPageMax": 50, "bad": "x"}}).to_string())
            } else {
                answer(seen).await
            };
            (StatusCode::from_u16(status).unwrap(), [("content-type", "application/json")], body).into_response()
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (url, seen)
}

fn handler<F, Fut>(f: F) -> Handler
where
    F: Fn(Seen) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = (u16, String)> + Send + 'static,
{
    Arc::new(move |s| Box::pin(f(s)))
}

fn reply(seen: &Seen, extra: Value) -> (u16, String) {
    let mut body = json!({"jsonrpc": "2.0", "id": seen.body["id"].clone()});
    body.as_object_mut()
        .unwrap()
        .extend(extra.as_object().unwrap().clone());
    (200, body.to_string())
}

fn caller() -> ObjProviderCaller {
    ObjProviderCaller {
        principal: "ep_h".into(),
        kind: ObjCallerKind::Human,
        name: "h".into(),
        steward: true,
        read_only: false,
    }
}

fn provider(url: &str, timeout: Option<Duration>) -> HttpObjectivesProvider {
    HttpObjectivesProvider::new(HttpProviderOptions {
        url: url.into(),
        secret: ProviderSecret::Value("s3cret".into()),
        timeout,
    })
    .unwrap()
}

const HOME: &str = "h_0123456789abcdef0123456789abcdef";
const SEND: &str = "s_0123456789abcdef0123456789abcdef";

async fn advertised(ops: Value) -> HttpObjectivesProvider {
    let (url, _) = serve(handler(move |seen| {
        let ops = ops.clone();
        async move {
            if seen.path == "/store/capabilities" {
                let mut caps = json!({"capabilities": ["objectives.ask", "provider_ops"]});
                caps["provider_ops"] = ops;
                return (200, caps.to_string());
            }
            if seen.body["params"]["missing"] == true {
                return reply(
                    &seen,
                    json!({"error": {"data": {"code": "method_not_found"}}}),
                );
            }
            reply(&seen, json!({"result": seen.body["params"]["answer"]}))
        }
    }))
    .await;
    provider(&format!("{url}/store/"), None)
}

#[tokio::test]
async fn provider_operations_are_private_and_bound_to_the_configured_store() {
    let (url, _) = serve(handler(|_| async { (500, String::new()) })).await;
    let absent = provider(&url, None);
    absent.start().await.unwrap();
    assert_eq!(absent.provider_ops(), None);
    let unknown = advertised(json!({"version": 2})).await;
    unknown.start().await.unwrap();
    assert_eq!(unknown.provider_ops(), None);
    for bad in [
        Value::Null,
        json!({"version": "1", "home": HOME}),
        json!({"version": 1}),
        json!({"version": 1, "home": HOME.to_uppercase()}),
        json!({"version": 1, "home": SEND}),
    ] {
        let err = advertised(bad).await.start().await.unwrap_err();
        assert_eq!(err.code, ErrorCode::Unavailable);
    }
    let p = advertised(json!({"version": 1, "home": HOME})).await;
    p.start().await.unwrap();
    assert!(p.destination().ends_with("/store"));
    assert_eq!(p.capabilities(), vec!["objectives.ask"]);
    assert_eq!(p.provider_ops().unwrap().home, HOME);
    for method in ["provider_send", "provider_idem_store", "provider_grant_map"] {
        let missing = json!({"home": HOME, "missing": true});
        assert_eq!(code(&p, method, missing).await, "unavailable");
    }
    let wrong = json!({"home": "other", "answer": {"mapping": null}});
    assert_eq!(code(&p, "provider_grant_map", wrong).await, "unavailable");
}

#[tokio::test]
async fn provider_operation_answers_must_match_the_call() {
    let p = advertised(json!({"version": 1, "home": HOME})).await;
    for (result, status, expected) in [
        (Value::Null, "forgotten", "ok"),
        (json!({}), "stored", "ok"),
        (Value::Null, "stale", "ok"),
        (json!({}), "forgotten", "unavailable"),
        (Value::Null, "stored", "unavailable"),
    ] {
        let params = json!({"home": HOME, "result": result, "answer": {"status": status}});
        assert_eq!(code(&p, "provider_idem_store", params).await, expected);
    }
    let mapping = json!({"item": "a", "short_id": "A-1", "address": "local/a/A-1"});
    for (answer, expected) in [
        (json!({"mapping": mapping}), "ok"),
        (json!({"mapping": null}), "ok"),
        (json!({}), "unavailable"),
        (json!({"mapping": {"item": "a"}}), "unavailable"),
    ] {
        let params = json!({"home": HOME, "answer": answer});
        assert_eq!(code(&p, "provider_grant_map", params).await, expected);
    }
    let plan = json!({
        "state": "planned", "expires_at": "2026-03-12T12:34:56.789Z", "op_id": SEND,
        "result": {"seq": 1, "send": {"to": "w", "address": null, "text": "x", "thread": "t"}}
    });
    let turn = |answer: &Value| json!({"home": HOME, "method": "obj_chat_send", "answer": answer});
    assert_eq!(code(&p, "provider_send", turn(&plan)).await, "ok");
    for (key, value) in [
        ("op_id", json!(HOME)),
        ("expires_at", json!("2026-11-01")),
        ("state", json!("stored")),
        ("result", json!({"seq": 1})),
    ] {
        let mut bad = plan.clone();
        bad[key] = value;
        assert_eq!(code(&p, "provider_send", turn(&bad)).await, "unavailable");
    }
    let mut stored = plan;
    stored["state"] = json!("stored");
    stored["result"] = json!({"seq": 1, "id": "m", "duplicate": true});
    assert_eq!(code(&p, "provider_send", turn(&stored)).await, "ok");
    stored["state"] = json!("legacy");
    stored["op_id"] = Value::Null;
    assert_eq!(code(&p, "provider_send", turn(&stored)).await, "ok");
    stored["result"] = json!({
        "ask": {"id": "a"}, "answer": null, "pending": true, "message": "m", "duplicate": true
    });
    let mut ask = json!({"home": HOME, "method": "obj_ask", "answer": stored});
    assert_eq!(code(&p, "provider_send", ask.clone()).await, "ok");
    ask["answer"]["result"]["held"] = json!(true);
    assert_eq!(code(&p, "provider_send", ask).await, "unavailable");
}

async fn code(p: &HttpObjectivesProvider, method: &str, params: Value) -> String {
    match p
        .call(
            &caller(),
            method,
            params.as_object().cloned().unwrap_or_default(),
        )
        .await
    {
        Ok(_) => "ok".into(),
        Err(e) => e.code.as_str().into(),
    }
}

#[test]
fn review_parts_local_only() {
    use scp_objectives::{LocalObjectivesProvider, OBJ_PARTS, ObjCaller, ObjEngine, obj_parts};

    struct Stub(bool);

    #[async_trait::async_trait]
    impl ObjEngine for Stub {
        fn reviews_enabled(&self) -> bool {
            self.0
        }

        fn limits(&self) -> Map<String, Value> {
            Map::new()
        }

        async fn call(
            &self,
            _: &ObjCaller,
            _: &str,
            _: Map<String, Value>,
        ) -> Result<Value, scp_core::protocol::RelayError> {
            unreachable!()
        }
    }

    let defaults = [
        "objectives.context",
        "objectives.chat",
        "objectives.ask",
        "objectives.wake",
        "objectives.cycles",
        "objectives.views",
    ];
    let mut enabled = defaults.to_vec();
    enabled.push("objectives.reviews");
    let off = LocalObjectivesProvider::new(Stub(false));
    let on = LocalObjectivesProvider::new(Stub(true));
    assert_eq!(obj_parts(true), enabled);
    assert_eq!(on.capabilities(), enabled);
    assert_eq!(off.capabilities(), defaults);
    assert_eq!(obj_parts(false), defaults);
    assert_eq!(OBJ_PARTS, defaults);
}

#[test]
fn a_provider_is_reached_over_https_or_http_on_this_machine_only() {
    let make = |url: &str| {
        HttpObjectivesProvider::new(HttpProviderOptions {
            url: url.into(),
            secret: ProviderSecret::Value("s".into()),
            timeout: None,
        })
    };
    assert!(make("http://tracker.example.com").is_err());
    assert!(make("https://tracker.example.com").is_ok());
    assert!(make("http://localhost:8080").is_ok());
    assert!(make("http://127.0.0.1:9").is_ok());
    assert!(make("http://[::1]:9").is_ok());
    assert!(make("ftp://127.0.0.1").is_err());
    assert_eq!(
        make("https://tracker.example.com/x/").unwrap().name(),
        "http https://tracker.example.com"
    );
}

#[tokio::test]
async fn an_answer_that_is_not_json_rpc_or_names_an_unknown_code_is_unavailable_and_a_known_code_keeps_its_details()
 {
    let cases: Vec<(Handler, &str)> = vec![
        (
            handler(|_| async { (200, json!({"hello": 1}).to_string()) }),
            "unavailable",
        ),
        (
            handler(|_| async { (200, "[1]".to_owned()) }),
            "unavailable",
        ),
        (
            handler(|_| async { (200, "not json".to_owned()) }),
            "unavailable",
        ),
        (
            handler(|s| async move {
                reply(
                    &s,
                    json!({"error": {"message": "x", "data": {"code": "made_up"}}}),
                )
            }),
            "unavailable",
        ),
        (
            handler(|s| async move {
                reply(
                    &s,
                    json!({"error": {"message": "x", "data": {"code": "superseded"}}}),
                )
            }),
            "unavailable",
        ),
        (
            handler(|_| async { (200, json!({"result": {"ok": true}}).to_string()) }),
            "unavailable",
        ),
        (
            handler(|_| async {
                (
                    200,
                    json!({"jsonrpc": "2.0", "id": 999, "result": {"ok": true}}).to_string(),
                )
            }),
            "unavailable",
        ),
        (
            handler(|s| async move {
                (
                    200,
                    json!({"jsonrpc": "2.0", "id": s.body["id"].to_string(), "result": 1})
                        .to_string(),
                )
            }),
            "unavailable",
        ),
        (
            handler(|_| async {
                (
                    200,
                    json!({"jsonrpc": "1.0", "id": 1, "result": 1}).to_string(),
                )
            }),
            "unavailable",
        ),
        (
            handler(|s| async move {
                reply(
                    &s,
                    json!({"result": 1, "error": {"message": "x", "data": {"code": "conflict"}}}),
                )
            }),
            "unavailable",
        ),
        (
            handler(|s| async move { reply(&s, json!({"error": null})) }),
            "unavailable",
        ),
        (
            handler(|s| async move { reply(&s, json!({"error": false})) }),
            "unavailable",
        ),
        (
            handler(|s| async move { reply(&s, json!({"error": 0})) }),
            "unavailable",
        ),
        (
            handler(|s| async move { reply(&s, json!({"error": ""})) }),
            "unavailable",
        ),
        (
            handler(|s| async move { reply(&s, json!({"error": []})) }),
            "unavailable",
        ),
        (handler(|_| async { (500, String::new()) }), "unavailable"),
        (
            handler(|s| async move { (403, reply(&s, json!({"result": 1})).1) }),
            "unavailable",
        ),
        (
            handler(|s| async move { (401, reply(&s, json!({"result": 1})).1) }),
            "unavailable",
        ),
        (
            handler(|s| async move {
                (
                    400,
                    reply(
                        &s,
                        json!({"error": {"message": "bad", "data": {"code": "invalid_params"}}}),
                    )
                    .1,
                )
            }),
            "invalid_params",
        ),
        (
            handler(|s| async move { reply(&s, json!({"result": {"ok": true}})) }),
            "ok",
        ),
        (
            handler(|s| async move { reply(&s, json!({"result": null})) }),
            "ok",
        ),
    ];
    for (i, (answer, want)) in cases.into_iter().enumerate() {
        let (url, _) = serve(answer).await;
        assert_eq!(
            code(&provider(&url, None), "obj_get", json!({})).await,
            want,
            "case {i}"
        );
    }

    let (url, seen) = serve(handler(|s| async move { reply(&s, json!({"error": {"message": "stale", "data": {"code": "conflict", "version": 4, "retry_after": 2}}})) })).await;
    let p = provider(&url, None);
    let error = p
        .call(&caller(), "obj_update", Map::new())
        .await
        .unwrap_err();
    assert_eq!(error.code, ErrorCode::Conflict);
    assert_eq!(error.retry_after_s, Some(2));
    assert_eq!(
        error.detail.unwrap(),
        json!({"version": 4}).as_object().unwrap().clone()
    );
    let seen = seen.lock().unwrap().clone();
    let rpc = seen.iter().find(|s| s.path == "/rpc").unwrap();
    assert_eq!(rpc.auth.as_deref(), Some("Bearer s3cret"));
    let header: Value = serde_json::from_str(rpc.caller.as_deref().unwrap()).unwrap();
    assert_eq!(
        header,
        json!({"principal": "ep_h", "kind": "human", "name": "h", "steward": true, "read_only": false})
    );
    assert_eq!(rpc.body["method"], "obj_update");
    assert_eq!(rpc.body["jsonrpc"], "2.0");
    assert_eq!(p.capabilities(), vec!["objectives.views"]);
    assert_eq!(
        p.limits(),
        json!({"objPageMax": 50}).as_object().unwrap().clone()
    );
}

#[tokio::test]
async fn a_long_message_is_cut_and_a_missing_one_gets_a_default() {
    let long = "x".repeat(900);
    let (url, _) = serve(handler(move |s| {
        let long = long.clone();
        async move {
            reply(
                &s,
                json!({"error": {"message": long, "data": {"code": "not_found"}}}),
            )
        }
    }))
    .await;
    let error = provider(&url, None)
        .call(&caller(), "obj_get", Map::new())
        .await
        .unwrap_err();
    assert_eq!(error.message.len(), 500);
    let (url, _) = serve(handler(|s| async move {
        reply(&s, json!({"error": {"data": {"code": "not_found"}}}))
    }))
    .await;
    let error = provider(&url, None)
        .call(&caller(), "obj_get", Map::new())
        .await
        .unwrap_err();
    assert_eq!(error.message, "the objectives provider refused the call");
}

#[tokio::test]
async fn a_call_that_waits_gets_that_much_longer_than_the_usual_timeout() {
    let slow = || {
        handler(|s| async move {
            tokio::time::sleep(Duration::from_millis(300)).await;
            reply(&s, json!({"result": {"ok": true}}))
        })
    };
    let (url, _) = serve(slow()).await;
    let p = provider(&url, Some(Duration::from_millis(150)));
    p.start().await.unwrap();
    assert_eq!(code(&p, "obj_events", json!({})).await, "unavailable");
    let (url, _) = serve(slow()).await;
    let p = provider(&url, Some(Duration::from_millis(150)));
    p.start().await.unwrap();
    assert_eq!(code(&p, "obj_events", json!({"wait_s": 1})).await, "ok");
}

#[tokio::test]
async fn an_unreachable_provider_is_unavailable_with_a_retry_and_start_is_tried_again() {
    let p = provider("http://127.0.0.1:9", Some(Duration::from_millis(500)));
    let error = p.call(&caller(), "obj_get", Map::new()).await.unwrap_err();
    assert_eq!(
        (error.code, error.retry_after_s),
        (ErrorCode::Unavailable, Some(5))
    );
    assert!(p.capabilities().is_empty());
}

struct Cursor(Mutex<Option<String>>);
impl CursorStore for Cursor {
    fn get(&self) -> Option<String> {
        self.0.lock().unwrap().clone()
    }
    fn set(&self, cursor: &str) {
        *self.0.lock().unwrap() = Some(cursor.to_owned());
    }
}

#[tokio::test]
async fn the_event_stream_resumes_from_the_stored_cursor_and_stores_the_next_one_after_handing_its_frames_over()
 {
    let (url, seen) = serve(handler(|s| async move {
        if s.path != "/events" {
            return (200, json!({"result": null}).to_string());
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
        (200, json!({"frames": [{"type": "message", "id": "m1"}, {"type": "made_up"}, 7], "cursor": "c 2"}).to_string())
    }))
    .await;
    let p = provider(&url, None);
    let store = Arc::new(Cursor(Mutex::new(Some("c1".into()))));
    let frames = Arc::new(Mutex::new(Vec::<ObjProviderFrame>::new()));
    let sink = frames.clone();
    let sub = p
        .subscribe(
            Arc::new(move |f| sink.lock().unwrap().push(f)),
            Some(store.clone()),
        )
        .unwrap();
    tokio::time::sleep(Duration::from_millis(200)).await;
    sub.stop();
    let afters: Vec<String> = seen
        .lock()
        .unwrap()
        .iter()
        .filter(|s| s.path == "/events")
        .map(|s| s.query.clone())
        .collect();
    assert_eq!(afters[0], "after=c1&wait_s=25");
    assert_eq!(afters[1], "after=c%202&wait_s=25");
    assert_eq!(store.get().as_deref(), Some("c 2"));
    let frames = frames.lock().unwrap();
    assert!(!frames.is_empty());
    assert!(
        frames
            .iter()
            .all(|f| matches!(f, ObjProviderFrame::Message(m) if m.id.as_deref() == Some("m1")))
    );
}

#[tokio::test]
async fn principals_are_posted_and_a_refusal_is_unavailable() {
    let (url, seen) = serve(handler(|s| async move {
        if s.path == "/principals" {
            (204, String::new())
        } else {
            (500, String::new())
        }
    }))
    .await;
    let p = provider(&url, None);
    let mut record = Map::new();
    record.insert("id".into(), "ep_a".into());
    p.sync_principals(vec![record]).await.unwrap();
    let posted = seen
        .lock()
        .unwrap()
        .iter()
        .find(|s| s.path == "/principals")
        .cloned()
        .unwrap();
    assert_eq!(posted.body, json!({"principals": [{"id": "ep_a"}]}));
    let (url, _) = serve(handler(|_| async { (503, String::new()) })).await;
    assert_eq!(
        provider(&url, None)
            .sync_principals(vec![])
            .await
            .unwrap_err()
            .code,
        ErrorCode::Unavailable
    );
}

#[tokio::test]
async fn the_typed_client_keeps_an_errors_details_and_sends_its_bearer() {
    use scp_objectives::client::ObjReviewRefusal;

    let (url, seen) = serve(handler(|s| async move {
        let data = if s.body["method"] == "obj_review_decide" {
            json!({"code":"scope_refused","reason":"review_stale","op":1})
        } else {
            json!({"code":"conflict","version":7,"op":1})
        };
        reply(&s, json!({"error":{"message":"stale","data":data}}))
    }))
    .await;
    let client = ObjectivesClient::http(HttpClientOptions {
        base: format!("{url}/"),
        token: Some("t".into()),
        ..Default::default()
    });
    let error = client.get("x", &[]).await.unwrap_err();
    assert_eq!(error.code, ErrorCode::Conflict);
    assert_eq!(
        error.detail.unwrap(),
        json!({"version": 7, "op": 1}).as_object().unwrap().clone()
    );
    let error = client
        .review_decide(
            "itm_1",
            "rvw_1",
            scp_objectives::ObjReviewDecision::Approved,
            &Default::default(),
        )
        .await
        .unwrap_err();
    assert_eq!(
        ObjReviewRefusal::from_error(&error),
        Some(ObjReviewRefusal::Stale)
    );
    assert_eq!(error.detail.unwrap()["op"], 1);
    let seen = seen.lock().unwrap().clone();
    assert_eq!(seen[0].path, "/v1/obj/rpc");
    assert_eq!(seen[0].auth.as_deref(), Some("Bearer t"));
    assert_eq!(seen[0].body["params"], json!({"item": "x"}));
    assert_eq!(
        seen[1].body["params"],
        json!({"item":"itm_1","review":"rvw_1","decision":"approved"})
    );

    let (url, _) = serve(handler(|_| async { (401, String::new()) })).await;
    let client = ObjectivesClient::http(HttpClientOptions {
        base: url,
        ..Default::default()
    });
    assert_eq!(
        client.get("x", &[]).await.unwrap_err().code,
        ErrorCode::Unauthorized
    );
    let (url, _) = serve(handler(|s| async move { reply(&s, json!({"error": {}})) })).await;
    let client = ObjectivesClient::http(HttpClientOptions {
        base: url,
        ..Default::default()
    });
    let error = client.call_raw("obj_get", Map::new()).await.unwrap_err();
    assert_eq!(
        (error.code, error.message.as_str()),
        (ErrorCode::Unavailable, "refused")
    );
}

#[tokio::test]
async fn the_typed_client_takes_only_the_json_rpc_response_to_its_own_request() {
    let cases: Vec<(Handler, &str)> = vec![
        (
            handler(|s| async move {
                let other = s.body["id"].as_u64().unwrap() + 1;
                (
                    200,
                    json!({"jsonrpc": "2.0", "id": other, "result": {"id": "other"}}).to_string(),
                )
            }),
            "unavailable",
        ),
        (
            handler(|_| async { (200, json!({}).to_string()) }),
            "unavailable",
        ),
        (
            handler(|s| async move { (200, json!({"id": s.body["id"], "result": 1}).to_string()) }),
            "unavailable",
        ),
        (
            handler(|s| async move { reply(&s, json!({"result": 1, "error": {"message": "x"}})) }),
            "unavailable",
        ),
        (
            handler(|s| async move { reply(&s, json!({"error": "boom"})) }),
            "unavailable",
        ),
        (
            handler(|s| async move { reply(&s, json!({"result": null})) }),
            "ok",
        ),
    ];
    for (n, (answer, want)) in cases.into_iter().enumerate() {
        let (url, _) = serve(answer).await;
        let client = ObjectivesClient::http(HttpClientOptions {
            base: url,
            ..Default::default()
        });
        let got = match client.call_raw("obj_update", Map::new()).await {
            Ok(_) => "ok".to_owned(),
            Err(e) => e.code.as_str().to_owned(),
        };
        assert_eq!(got, want, "case {n}");
    }
}

#[tokio::test]
async fn a_provider_redirect_is_never_followed() {
    let (elsewhere, hits) = serve(handler(|s| async move {
        reply(&s, json!({"result": {"ok": true}}))
    }))
    .await;
    let to = format!("{elsewhere}/rpc");
    let app = Router::new().fallback(move |req: Request| {
        let to = to.clone();
        async move {
            if req.uri().path() == "/capabilities" {
                return (
                    StatusCode::OK,
                    [("content-type", "application/json".to_owned())],
                    json!({"capabilities": []}).to_string(),
                )
                    .into_response();
            }
            (
                StatusCode::TEMPORARY_REDIRECT,
                [("location", to)],
                String::new(),
            )
                .into_response()
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let p = provider(&url, None);
    assert_eq!(
        code(
            &p,
            "obj_update",
            json!({"item": "x", "set": {"body": "private text"}})
        )
        .await,
        "unavailable"
    );
    assert!(hits.lock().unwrap().is_empty());
}
