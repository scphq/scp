use futures_util::{SinkExt, StreamExt};
use scp_relay::{
    admin,
    http::{AppState, Limits, router},
    now_ms,
};
use scp_relay_store::*;
use serde_json::{Value, json};
use std::{sync::Arc, time::Duration};
use tokio_tungstenite::{
    connect_async,
    tungstenite::{Message, client::IntoClientRequest},
};

struct Server {
    url: String,
    store: Arc<dyn RelayStore>,
    task: tokio::task::JoinHandle<()>,
}
impl Drop for Server {
    fn drop(&mut self) {
        self.task.abort();
    }
}
impl Server {
    async fn new() -> Self {
        Self::with_auth(|_| None).await
    }
    async fn with_auth(
        auth: impl FnOnce(Arc<dyn RelayStore>) -> Option<scp_relay::AuthChain>,
    ) -> Self {
        let store = connect("sqlite::memory:").await.unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let mut limits = Limits::default();
        limits.apply("revalidateMs=20").unwrap();
        let mut state = AppState::new(store.clone(), url.clone(), limits)
            .with_cors_origins(vec!["https://console.example.test".into()]);
        if let Some(chain) = auth(store.clone()) {
            state = state.with_auth(chain);
        }
        let task = tokio::spawn(async move {
            axum::serve(
                listener,
                router(state).into_make_service_with_connect_info::<std::net::SocketAddr>(),
            )
            .await
            .unwrap();
        });
        Self { url, store, task }
    }
    async fn mint(&self, handle: &str, device: bool) -> (String, Credential) {
        admin::account(self.store.as_ref(), handle).await.unwrap();
        let (a, m) = admin::member(self.store.as_ref(), handle, "owner", None, None)
            .await
            .unwrap();
        let (secret, c) = admin::credential(&a, &m, device, "cli".into(), None);
        self.store.create_credential(c.clone()).await.unwrap();
        (secret, c)
    }
}
#[tokio::test]
async fn public_routes_bearer_session_isolation_cors_and_removed_ui() {
    let s = Server::new().await;
    let client = reqwest::Client::new();
    let (a, _) = s.mint("team", false).await;
    let (b, _) = s.mint("other", true).await;
    for route in ["session", "overview", "graph", "events"] {
        let url = format!("{}/v1/dashboard/{route}", s.url);
        for token in [None, Some("scp_t_invalid")] {
            let mut req = client.get(&url);
            if let Some(token) = token {
                req = req.bearer_auth(token);
            }
            let response = req.send().await.unwrap();
            assert_eq!(response.status(), 401);
            assert_eq!(response.headers()["cache-control"], "no-store");
            assert_eq!(
                response.json::<Value>().await.unwrap(),
                json!({"error":"unauthorized"})
            );
        }
        for origin in ["https://console.example.test", "https://other.example.test"] {
            let response = client
                .request(reqwest::Method::OPTIONS, &url)
                .header("origin", origin)
                .send()
                .await
                .unwrap();
            assert_eq!(response.status(), 204);
            assert_eq!(
                response
                    .headers()
                    .get("access-control-allow-origin")
                    .is_some(),
                origin == "https://console.example.test"
            );
            assert!(
                !response
                    .headers()
                    .contains_key("access-control-allow-credentials")
            );
        }
    }
    for (token, account, scoped) in [(&a, "team", true), (&b, "other", false)] {
        let response = client
            .get(format!("{}/v1/dashboard/session?account=team", s.url))
            .bearer_auth(token)
            .send()
            .await
            .unwrap();
        assert!(!response.headers().contains_key("set-cookie"));
        let session: Value = response.json().await.unwrap();
        assert_eq!(session["org"]["handle"], account);
        assert_eq!(session["scoped"], scoped);
        assert_eq!(session["member"]["role"], "owner");
        assert!(session.get("csrf").is_none());
    }
    for path in [
        "/",
        "/sign-in",
        "/orgs/team",
        "/selfhost.js",
        "/v1/dashboard/sign-in",
        "/v1/dashboard/sign-out",
        "/v1/dashboard/device",
        "/v1/dashboard/device/poll",
        "/orgs/team/events",
    ] {
        assert_eq!(
            client
                .get(format!("{}{path}", s.url))
                .send()
                .await
                .unwrap()
                .status(),
            404
        );
    }
    assert!(
        client
            .get(format!("{}/device", s.url))
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap()
            .contains("device approve")
    );
    assert!(
        !client
            .get(format!("{}/health", s.url))
            .header("origin", "https://console.example.test")
            .send()
            .await
            .unwrap()
            .headers()
            .contains_key("access-control-allow-origin")
    );
}
#[tokio::test]
async fn websocket_and_sse_hello_ping_and_revocation() {
    let s = Server::new().await;
    let (token, c) = s.mint("team", false).await;
    let mut request = format!("{}/v1/dashboard/events", s.url.replace("http", "ws"))
        .into_client_request()
        .unwrap();
    request
        .headers_mut()
        .insert("authorization", format!("Bearer {token}").parse().unwrap());
    let (mut ws, _) = connect_async(request).await.unwrap();
    let hello: Value =
        serde_json::from_str(ws.next().await.unwrap().unwrap().to_text().unwrap()).unwrap();
    assert_eq!(hello["type"], "hello");
    ws.send(Message::Text("ping".into())).await.unwrap();
    assert_eq!(ws.next().await.unwrap().unwrap().to_text().unwrap(), "pong");
    let response = reqwest::Client::new()
        .get(format!("{}/v1/dashboard/events", s.url))
        .bearer_auth(&token)
        .send()
        .await
        .unwrap();
    assert_eq!(response.headers()["content-type"], "text/event-stream");
    let mut stream = response;
    let hello = stream.chunk().await.unwrap().unwrap();
    assert!(String::from_utf8_lossy(&hello).contains("\"type\":\"hello\""));
    s.store.revoke_credential(&c.id, now_ms()).await.unwrap();
    let closed = tokio::time::timeout(Duration::from_secs(2), ws.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let Message::Close(Some(frame)) = closed else {
        panic!("close")
    };
    assert_eq!(u16::from(frame.code), 4003);
    assert!(
        tokio::time::timeout(Duration::from_secs(2), stream.chunk())
            .await
            .unwrap()
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn custom_chain_covers_http_and_both_socket_transports() {
    use scp_relay::{AuthChain, AuthOutcome, AuthRequest, Identity, RelayAuth};
    use std::sync::atomic::{AtomicBool, Ordering};
    struct Custom {
        active: Arc<AtomicBool>,
        unavailable: Arc<AtomicBool>,
        identity: Identity,
    }
    #[async_trait::async_trait]
    impl RelayAuth for Custom {
        async fn authenticate(&self, request: &AuthRequest) -> AuthOutcome {
            assert!(request.peer.ip().is_loopback());
            if self.unavailable.load(Ordering::SeqCst) {
                return AuthOutcome::Unavailable("database offline".into());
            }
            if self.active.load(Ordering::SeqCst) {
                AuthOutcome::Identity(Box::new(self.identity.clone()))
            } else {
                AuthOutcome::Reject("unauthorized".into())
            }
        }
    }
    struct Fallback;
    #[async_trait::async_trait]
    impl RelayAuth for Fallback {
        async fn authenticate(&self, _: &AuthRequest) -> AuthOutcome {
            panic!("terminal authentication must not fall through")
        }
    }
    let store = connect("sqlite::memory:").await.unwrap();
    let a = admin::account(store.as_ref(), "custom").await.unwrap();
    let (_, m) = admin::member(store.as_ref(), "custom", "operator", None, None)
        .await
        .unwrap();
    let (_, c) = admin::credential(&a, &m, true, "custom".into(), None);
    let identity = scp_relay_store::Identity {
        account: a,
        member: m,
        credential: c,
    }
    .into();
    let active = Arc::new(AtomicBool::new(true));
    let unavailable = Arc::new(AtomicBool::new(false));
    let mut limits = Limits::default();
    limits.apply("revalidateMs=20").unwrap();
    let state = AppState::new(store, "http://localhost".into(), limits).with_auth(AuthChain(vec![
        Arc::new(Custom {
            active: active.clone(),
            unavailable: unavailable.clone(),
            identity,
        }),
        Arc::new(Fallback),
    ]));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let task = tokio::spawn(async move {
        axum::serve(
            listener,
            router(state).into_make_service_with_connect_info::<std::net::SocketAddr>(),
        )
        .await
        .unwrap();
    });
    let client = reqwest::Client::new();
    for path in [
        "/v1/whoami",
        "/v1/dashboard/session",
        "/v1/dashboard/overview",
        "/v1/dashboard/topics",
        "/v1/dashboard/graph",
    ] {
        assert_eq!(
            client
                .get(format!("{url}{path}"))
                .send()
                .await
                .unwrap()
                .status(),
            200
        );
    }
    let rpc: Value = client.post(format!("{url}/v1/relay/rpc")).json(&json!({"jsonrpc":"2.0","id":1,"method":"hello","params":{"protocol":"scp/1","machine":"desk","claim":{"handle":"agent"}}})).send().await.unwrap().json().await.unwrap();
    assert!(rpc.get("result").is_some(), "{rpc}");
    let (mut relay, _) = connect_async(format!("{}/v1/relay/ws", url.replace("http", "ws")))
        .await
        .unwrap();
    let (mut dashboard, _) =
        connect_async(format!("{}/v1/dashboard/events", url.replace("http", "ws")))
            .await
            .unwrap();
    assert!(
        dashboard
            .next()
            .await
            .unwrap()
            .unwrap()
            .to_text()
            .unwrap()
            .contains("hello")
    );
    let mut sse = client
        .get(format!("{url}/v1/dashboard/events"))
        .send()
        .await
        .unwrap();
    assert!(sse.chunk().await.unwrap().is_some());
    unavailable.store(true, Ordering::SeqCst);
    for path in [
        "/v1/whoami",
        "/v1/dashboard/session",
        "/v1/dashboard/overview",
        "/v1/dashboard/topics",
        "/v1/dashboard/graph",
        "/v1/dashboard/events",
    ] {
        let response = client.get(format!("{url}{path}")).send().await.unwrap();
        assert_eq!(response.status(), 503);
        assert_eq!(
            response.json::<Value>().await.unwrap(),
            json!({"error":"server_error"})
        );
    }
    assert!(
        tokio::time::timeout(Duration::from_millis(80), dashboard.next())
            .await
            .is_err()
    );
    assert!(
        tokio::time::timeout(Duration::from_millis(80), sse.chunk())
            .await
            .is_err()
    );
    let close = tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            if let Some(Ok(Message::Close(frame))) = relay.next().await {
                break frame;
            }
        }
    })
    .await
    .unwrap();
    assert!(matches!(close, Some(frame) if u16::from(frame.code) == 1013));
    unavailable.store(false, Ordering::SeqCst);
    dashboard.send(Message::Text("ping".into())).await.unwrap();
    assert_eq!(
        dashboard.next().await.unwrap().unwrap().to_text().unwrap(),
        "pong"
    );
    active.store(false, Ordering::SeqCst);
    assert_eq!(
        client
            .get(format!("{url}/v1/whoami"))
            .send()
            .await
            .unwrap()
            .status(),
        401
    );
    let close = tokio::time::timeout(Duration::from_secs(2), dashboard.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(matches!(close,Message::Close(Some(frame)) if u16::from(frame.code)==4003));
    assert!(
        tokio::time::timeout(Duration::from_secs(2), sse.chunk())
            .await
            .unwrap()
            .unwrap()
            .is_none()
    );
    task.abort();
}

#[tokio::test]
async fn dashboard_never_uses_a_query_account() {
    let s = Server::new().await;
    let client = reqwest::Client::new();
    let (a, _) = s.mint("team", true).await;
    let (b, _) = s.mint("other", true).await;
    let hello: Value = client.post(format!("{}/v1/relay/rpc",s.url)).bearer_auth(&a).json(&json!({"jsonrpc":"2.0","id":1,"method":"hello","params":{"protocol":"scp/1","machine":"desk","claim":{"handle":"agent"}}})).send().await.unwrap().json().await.unwrap();
    assert!(hello.get("result").is_some(), "{hello}");
    for route in ["overview", "graph"] {
        let url = format!("{}/v1/dashboard/{route}?account=team", s.url);
        let own = client
            .get(&url)
            .bearer_auth(&a)
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap();
        assert!(own.contains("team/desk/agent"), "{own}");
        let other = client
            .get(&url)
            .bearer_auth(&b)
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap();
        assert!(!other.contains("team/desk/agent"), "{other}");
    }
}

#[tokio::test]
async fn trusted_headers_use_tcp_peer_and_native_rejection_is_terminal() {
    use scp_relay::auth::{AuthChain, HeaderMapConfig, NativeAuth, TrustedHeaderAuth};
    for trusted in [true, false] {
        let store = connect("sqlite::memory:").await.unwrap();
        admin::account(store.as_ref(), "team").await.unwrap();
        let mapping: HeaderMapConfig = serde_json::from_value(json!({"default":null,"users":{"person@example.test":{"account":"team","member":"operator","role":"member"}}})).unwrap();
        let chain = AuthChain(vec![
            Arc::new(NativeAuth::new(store.clone())),
            Arc::new(
                TrustedHeaderAuth::new(
                    store.clone(),
                    vec![
                        if trusted {
                            "127.0.0.0/8"
                        } else {
                            "192.0.2.0/24"
                        }
                        .parse()
                        .unwrap(),
                    ],
                    "x-forwarded-user",
                    "x-forwarded-email",
                    mapping,
                )
                .unwrap(),
            ),
        ]);
        let state = AppState::new(store.clone(), "http://localhost".into(), Limits::default())
            .with_auth(chain);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let task = tokio::spawn(async move {
            axum::serve(
                listener,
                router(state).into_make_service_with_connect_info::<std::net::SocketAddr>(),
            )
            .await
            .unwrap();
        });
        let client = reqwest::Client::new();
        let response = client
            .get(format!("{url}/v1/dashboard/session"))
            .header("x-forwarded-user", "person")
            .header("x-forwarded-email", "person@example.test")
            .header("x-forwarded-for", "192.0.2.1")
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), if trusted { 200 } else { 401 });
        if trusted {
            let session: Value = response.json().await.unwrap();
            assert_eq!(session["org"]["handle"], "team");
            assert_eq!(session["member"]["name"], "operator");
            assert_eq!(session["member"]["role"], "member");
            assert_eq!(session["scoped"], false);
            let response = client
                .get(format!("{url}/v1/dashboard/session"))
                .header("x-forwarded-user", "person@example.test")
                .bearer_auth("scp_t_unknown")
                .send()
                .await
                .unwrap();
            assert_eq!(response.status(), 401);
        }
        task.abort();
    }
}

#[tokio::test]
async fn historic_dashboard_query_includes_flagged_agents() {
    let s = Server::new().await;
    let (token, _) = s.mint("team", false).await;
    let account = s.store.account("team").await.unwrap().unwrap();
    let old = now_ms() - 3_700_000;
    for (id, kind) in [("stale", "agent"), ("human", "human")] {
        s.store
            .put_endpoint(
                &account.id,
                Endpoint {
                    id: id.into(),
                    machine: if kind == "human" { "" } else { "host" }.into(),
                    handle: if kind == "human" { "" } else { id }.into(),
                    kind: kind.into(),
                    token_hash: None,
                    last_seen: Some(old),
                    created_at: old,
                    fields: json!({"presence":"online"}).to_string(),
                },
            )
            .await
            .unwrap();
    }
    let client = reqwest::Client::new();
    for (route, key) in [("overview", "endpoints"), ("graph", "nodes")] {
        for query in [
            "",
            "?historic=0",
            "?historic=false",
            "?historic=1",
            "?historic=true",
        ] {
            let response = client
                .get(format!("{}/v1/dashboard/{route}{query}", s.url))
                .bearer_auth(&token)
                .send()
                .await
                .unwrap();
            assert_eq!(response.status(), 200);
            let body: Value = response.json().await.unwrap();
            let rows = body[key].as_array().unwrap();
            let include = matches!(query, "?historic=1" | "?historic=true");
            assert_eq!(
                rows.len(),
                if include { 2 } else { 1 },
                "{route}{query}: {body}"
            );
            assert!(
                rows.iter()
                    .find(|e| e["kind"] == "human")
                    .unwrap()
                    .get("historic")
                    .is_none()
            );
            if include {
                assert_eq!(
                    rows.iter().find(|e| e["kind"] == "agent").unwrap()["historic"],
                    true
                );
            }
        }
    }
}
#[tokio::test]
async fn objectives_over_http_and_an_unpaired_surrogate_on_every_path() {
    let s = Server::new().await;
    let client = reqwest::Client::new();
    let (token, _) = s.mint("team", true).await;
    let boot: Value = client
        .get(format!("{}/v1/obj/bootstrap", s.url))
        .bearer_auth(&token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(boot["member"]["role"], "owner");
    assert!(
        boot["capabilities"]
            .as_array()
            .unwrap()
            .contains(&json!("objectives"))
    );
    let lone =
        r#"{"jsonrpc":"2.0","id":5,"method":"obj_space_create","params":{"slug":"a\ud800"}}"#;
    for path in ["/v1/obj/rpc", "/obj/rpc", "/v1/relay/rpc"] {
        let answer: Value = client
            .post(format!("{}{path}", s.url))
            .bearer_auth(&token)
            .header("content-type", "application/json")
            .body(lone)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(answer["id"], 5, "{path}: {answer}");
        assert_eq!(answer["error"]["data"]["code"], "invalid_params", "{path}");
    }
    let created: Value = client
        .post(format!("{}/v1/obj/rpc", s.url))
        .bearer_auth(&token)
        .json(&json!({"jsonrpc":"2.0","id":1,"method":"obj_space_create","params":{"slug":"scp","key":"SCP"}}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(created["result"]["address"], "team/scp", "{created}");
    let mut request = format!("{}/v1/relay/ws", s.url.replace("http", "ws"))
        .into_client_request()
        .unwrap();
    request
        .headers_mut()
        .insert("authorization", format!("Bearer {token}").parse().unwrap());
    let (mut ws, _) = connect_async(request).await.unwrap();
    ws.send(Message::Text(lone.into())).await.unwrap();
    let answer = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if let Some(Ok(Message::Text(text))) = ws.next().await {
                let v: Value = serde_json::from_str(&text).unwrap();
                if v.get("id").is_some() {
                    return v;
                }
            }
        }
    })
    .await
    .unwrap();
    assert_eq!(answer["id"], 5);
    assert_eq!(answer["error"]["data"]["code"], "invalid_params");
}

#[tokio::test]
async fn deep_json_and_an_overflowing_number_are_invalid_params_on_every_path() {
    let s = Server::new().await;
    let client = reqwest::Client::new();
    let (token, _) = s.mint("team", true).await;
    let deep = format!(
        r#"{{"jsonrpc":"2.0","id":6,"method":"obj_space_create","params":{{"slug":{}"scp"{}}}}}"#,
        "[".repeat(126),
        "]".repeat(126)
    );
    let huge = r#"{"jsonrpc":"2.0","id":7,"method":"obj_space_create","params":{"slug":"scp","key":1e309}}"#;
    let cases = [
        (deep.as_str(), 6, "a request nests at most 127 deep"),
        (huge, 7, "a number is out of range"),
    ];
    for (body, id, message) in cases {
        for path in ["/v1/obj/rpc", "/obj/rpc", "/v1/relay/rpc"] {
            let response = client
                .post(format!("{}{path}", s.url))
                .bearer_auth(&token)
                .header("content-type", "application/json")
                .body(body.to_owned())
                .send()
                .await
                .unwrap();
            assert_eq!(response.status(), 200, "{path}");
            let answer: Value = response.json().await.unwrap();
            assert_eq!(answer["id"], id, "{path}: {answer}");
            assert_eq!(answer["error"]["code"], -32602, "{path}: {answer}");
            assert_eq!(answer["error"]["data"]["code"], "invalid_params", "{path}");
            assert_eq!(answer["error"]["message"], message, "{path}");
        }
    }
    let mut request = format!("{}/v1/relay/ws", s.url.replace("http", "ws"))
        .into_client_request()
        .unwrap();
    request
        .headers_mut()
        .insert("authorization", format!("Bearer {token}").parse().unwrap());
    let (mut ws, _) = connect_async(request).await.unwrap();
    for (body, id, message) in cases {
        ws.send(Message::Text(body.into())).await.unwrap();
        let answer = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if let Some(Ok(Message::Text(text))) = ws.next().await {
                    let v: Value = serde_json::from_str(&text).unwrap();
                    if v.get("id").is_some() {
                        return v;
                    }
                }
            }
        })
        .await
        .unwrap();
        assert_eq!(answer["id"], id, "{answer}");
        assert_eq!(answer["error"]["data"]["code"], "invalid_params");
        assert_eq!(answer["error"]["message"], message);
    }
}

#[tokio::test]
async fn a_page_on_another_site_cannot_act_through_the_dashboard_routes() {
    let s = Server::new().await;
    let client = reqwest::Client::new();
    let (token, _) = s.mint("team", true).await;
    let call = json!({"jsonrpc":"2.0","id":1,"method":"obj_spaces","params":{}});
    let post = |origin: Option<&str>, content_type: &str| {
        let mut req = client
            .post(format!("{}/v1/obj/rpc", s.url))
            .bearer_auth(&token)
            .header("content-type", content_type)
            .body(call.to_string());
        if let Some(origin) = origin {
            req = req.header("origin", origin);
        }
        req.send()
    };
    let refused = post(Some("https://evil.example.test"), "application/json")
        .await
        .unwrap();
    assert_eq!(refused.status(), 403);
    assert_eq!(
        refused.json::<Value>().await.unwrap()["error"],
        "bad_origin"
    );
    assert_eq!(
        post(Some("https://evil.example.test"), "text/plain")
            .await
            .unwrap()
            .status(),
        403
    );
    assert_eq!(post(None, "text/plain").await.unwrap().status(), 415);
    for origin in [
        None,
        Some("https://console.example.test"),
        Some(s.url.as_str()),
    ] {
        let response = post(origin, "application/json").await.unwrap();
        assert_eq!(response.status(), 200, "{origin:?}");
        assert!(response.json::<Value>().await.unwrap()["result"].is_object());
    }
    let cross_site = client
        .post(format!("{}/v1/dashboard/judge", s.url))
        .bearer_auth(&token)
        .header("sec-fetch-site", "cross-site")
        .header("content-type", "application/json")
        .body(r#"{"enabled":true}"#)
        .send()
        .await
        .unwrap();
    assert_eq!(cross_site.status(), 403);
    let socket = |origin: &str| {
        let mut request = format!("{}/v1/dashboard/events?obj=1", s.url.replace("http", "ws"))
            .into_client_request()
            .unwrap();
        request
            .headers_mut()
            .insert("authorization", format!("Bearer {token}").parse().unwrap());
        request
            .headers_mut()
            .insert("origin", origin.parse().unwrap());
        connect_async(request)
    };
    match socket("https://evil.example.test").await {
        Err(tokio_tungstenite::tungstenite::Error::Http(response)) => {
            assert_eq!(response.status(), 403)
        }
        other => panic!("a foreign page opened the stream: {:?}", other.map(|_| ())),
    }
    let (mut ws, _) = socket("https://console.example.test").await.unwrap();
    let hello: Value =
        serde_json::from_str(ws.next().await.unwrap().unwrap().to_text().unwrap()).unwrap();
    assert_eq!(hello["type"], "hello");
    for path in [
        "/v1/obj/bootstrap",
        "/obj/bootstrap",
        "/v1/dashboard/events?obj=1",
    ] {
        let get = |header: Option<(&str, &str)>| {
            let mut req = client.get(format!("{}{path}", s.url)).bearer_auth(&token);
            if let Some((name, value)) = header {
                req = req.header(name, value);
            }
            req.send()
        };
        for header in [
            ("origin", "https://evil.example.test"),
            ("sec-fetch-site", "cross-site"),
        ] {
            let refused = get(Some(header)).await.unwrap();
            assert_eq!(refused.status(), 403, "{path} {header:?}");
            assert_eq!(
                refused.json::<Value>().await.unwrap()["error"],
                "bad_origin"
            );
        }
    }
    for path in ["/v1/obj/bootstrap", "/obj/bootstrap"] {
        let boot = client
            .get(format!("{}{path}", s.url))
            .bearer_auth(&token)
            .send()
            .await
            .unwrap();
        assert_eq!(boot.status(), 200, "{path}");
    }
}

#[tokio::test]
async fn a_page_on_another_site_cannot_reach_the_hub_while_other_clients_can() {
    let s = Server::new().await;
    let client = reqwest::Client::new();
    let (token, _) = s.mint("team", true).await;
    let hello = json!({"jsonrpc":"2.0","id":1,"method":"hello","params":{"protocol":"scp/1","observe":true}});
    let post = |header: Option<(&str, &str)>| {
        let mut req = client
            .post(format!("{}/v1/relay/rpc", s.url))
            .bearer_auth(&token)
            .header("content-type", "text/plain")
            .body(hello.to_string());
        if let Some((name, value)) = header {
            req = req.header(name, value);
        }
        req.send()
    };
    let other_scheme = s.url.replace("http://", "https://");
    for header in [
        ("origin", "https://evil.example.test"),
        ("origin", "null"),
        ("origin", other_scheme.as_str()),
        ("sec-fetch-site", "cross-site"),
        ("sec-fetch-site", "same-site"),
    ] {
        let refused = post(Some(header)).await.unwrap();
        assert_eq!(refused.status(), 403, "{header:?}");
        assert_eq!(
            refused.json::<Value>().await.unwrap()["error"],
            "bad_origin"
        );
    }
    for header in [
        None,
        Some(("origin", "https://console.example.test")),
        Some(("origin", s.url.as_str())),
        Some(("sec-fetch-site", "same-origin")),
    ] {
        let answer: Value = post(header).await.unwrap().json().await.unwrap();
        assert!(answer.get("result").is_some(), "{header:?}: {answer}");
    }
    let socket = |origin: Option<&str>| {
        let mut request = format!("{}/v1/relay/ws", s.url.replace("http", "ws"))
            .into_client_request()
            .unwrap();
        request
            .headers_mut()
            .insert("authorization", format!("Bearer {token}").parse().unwrap());
        if let Some(origin) = origin {
            request
                .headers_mut()
                .insert("origin", origin.parse().unwrap());
        }
        connect_async(request)
    };
    match socket(Some("https://evil.example.test")).await {
        Err(tokio_tungstenite::tungstenite::Error::Http(response)) => {
            assert_eq!(response.status(), 403)
        }
        other => panic!(
            "a foreign page opened the hub socket: {:?}",
            other.map(|_| ())
        ),
    }
    socket(None).await.unwrap();
    socket(Some(s.url.as_str())).await.unwrap();
}

type Socket =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;
async fn obj_stream(url: &str, token: &str) -> Socket {
    let mut request = format!("{}/v1/dashboard/events?obj=1", url.replace("http", "ws"))
        .into_client_request()
        .unwrap();
    request
        .headers_mut()
        .insert("authorization", format!("Bearer {token}").parse().unwrap());
    let (mut ws, _) = connect_async(request).await.unwrap();
    ws.next().await.unwrap().unwrap();
    ws
}
async fn unread(ws: &mut Socket, want: i64) {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if let Some(Ok(Message::Text(text))) = ws.next().await {
                let v: Value = serde_json::from_str(&text).unwrap();
                if v["type"] == "obj_inbox" && v["unread"] == want {
                    return;
                }
            }
        }
    })
    .await
    .unwrap_or_else(|_| panic!("no obj_inbox frame with unread {want}"))
}
#[tokio::test]
async fn marking_the_inbox_reaches_the_members_other_streams() {
    let s = Server::new().await;
    let client = reqwest::Client::new();
    let (owner, _) = s.mint("team", true).await;
    let (a, m) = admin::member(s.store.as_ref(), "team", "bob", None, Some(Role::Member))
        .await
        .unwrap();
    let (bob, c) = admin::credential(&a, &m, true, "cli".into(), None);
    s.store.create_credential(c).await.unwrap();
    let rpc = |token: &str, method: &str, params: Value| {
        let request = client
            .post(format!("{}/v1/obj/rpc", s.url))
            .bearer_auth(token)
            .json(&json!({"jsonrpc":"2.0","id":1,"method":method,"params":params}));
        let method = method.to_owned();
        async move {
            let answer: Value = request.send().await.unwrap().json().await.unwrap();
            assert!(answer.get("error").is_none(), "{method}: {answer}");
            answer["result"].clone()
        }
    };
    let me: Value = client
        .get(format!("{}/v1/obj/bootstrap", s.url))
        .bearer_auth(&owner)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let me = me["me"]["id"].as_str().unwrap().to_owned();
    rpc(
        &owner,
        "obj_space_create",
        json!({"slug":"scp","key":"SCP","access":"org_write"}),
    )
    .await;
    let mut first = obj_stream(&s.url, &owner).await;
    let mut second = obj_stream(&s.url, &owner).await;
    rpc(
        &bob,
        "obj_create",
        json!({"space":"team/scp","kind":"issue","title":"for the owner","owner":me}),
    )
    .await;
    unread(&mut first, 1).await;
    unread(&mut second, 1).await;
    rpc(&owner, "obj_inbox_mark", json!({"all":true,"read":true})).await;
    unread(&mut second, 0).await;
    unread(&mut first, 0).await;
    rpc(
        &bob,
        "obj_create",
        json!({"space":"team/scp","kind":"issue","title":"another","owner":me}),
    )
    .await;
    unread(&mut first, 1).await;
    let mut request = format!("{}/v1/relay/ws", s.url.replace("http", "ws"))
        .into_client_request()
        .unwrap();
    request
        .headers_mut()
        .insert("authorization", format!("Bearer {owner}").parse().unwrap());
    let (mut bridge, _) = connect_async(request).await.unwrap();
    for (id, method, params) in [
        (
            1,
            "hello",
            json!({"protocol":"scp/1","machine":"desk","bridge":true,"objectives":true}),
        ),
        (
            2,
            "mirror",
            json!({"full":true,"endpoints":[{"address":"local/","kind":"human","presence":"online"}]}),
        ),
        (
            3,
            "obj_forward",
            json!({"from":"","method":"obj_inbox_mark","params":{"all":true,"read":true}}),
        ),
    ] {
        bridge
            .send(Message::Text(
                json!({"jsonrpc":"2.0","id":id,"method":method,"params":params})
                    .to_string()
                    .into(),
            ))
            .await
            .unwrap();
        let answer = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if let Some(Ok(Message::Text(text))) = bridge.next().await {
                    let v: Value = serde_json::from_str(&text).unwrap();
                    if v["id"] == id {
                        return v;
                    }
                }
            }
        })
        .await
        .unwrap();
        assert!(answer.get("error").is_none(), "{method}: {answer}");
    }
    unread(&mut first, 0).await;
    for (id, read) in [(4, false), (5, true)] {
        bridge
            .send(Message::Text(
                json!({"jsonrpc":"2.0","id":id,"method":"obj_forward","params":{"from":"","method":"obj_inbox_mark","params":{"all":true,"read":read}}})
                    .to_string()
                    .into(),
            ))
            .await
            .unwrap();
    }
    unread(&mut first, 2).await;
    unread(&mut first, 0).await;
}
/// A three-entry batch from a fresh browser credential of the account owner: an `obj_ask` that waits, during which `on_ask`
/// runs, then two updates of the item. Gives the batch's answers and the item's title as it stands after.
async fn batch_across_a_wait<F, Fut>(s: &Server, on_ask: F) -> (Value, Value)
where
    F: FnOnce(Credential) -> Fut,
    Fut: std::future::Future<Output = ()>,
{
    let client = reqwest::Client::new();
    let (machine, _) = s.mint("team", true).await;
    let (a, m) = admin::member(s.store.as_ref(), "team", "owner", None, None)
        .await
        .unwrap();
    let (dash, c) = admin::credential(&a, &m, true, "browser".into(), None);
    s.store.create_credential(c.clone()).await.unwrap();
    let mut request = format!("{}/v1/relay/ws", s.url.replace("http", "ws"))
        .into_client_request()
        .unwrap();
    request.headers_mut().insert(
        "authorization",
        format!("Bearer {machine}").parse().unwrap(),
    );
    let (mut bridge, _) = connect_async(request).await.unwrap();
    for (id, method, params) in [
        (
            1,
            "hello",
            json!({"protocol":"scp/1","machine":"desk","bridge":true,"objectives":true}),
        ),
        (
            2,
            "mirror",
            json!({"full":true,"endpoints":[{"address":"local/","kind":"human","presence":"online"},{"address":"local/impl","kind":"agent","harness":"codex","presence":"online","parent_ep":null,"depth":0}]}),
        ),
        (3, "subscribe", json!({"after":0})),
    ] {
        bridge
            .send(Message::Text(
                json!({"jsonrpc":"2.0","id":id,"method":method,"params":params})
                    .to_string()
                    .into(),
            ))
            .await
            .unwrap();
        loop {
            let v: Value =
                serde_json::from_str(bridge.next().await.unwrap().unwrap().to_text().unwrap())
                    .unwrap();
            if v["id"] == id {
                assert!(v.get("error").is_none(), "{method}: {v}");
                break;
            }
        }
    }
    let post = |token: &str, body: Value| {
        client
            .post(format!("{}/v1/obj/rpc", s.url))
            .bearer_auth(token)
            .json(&body)
            .send()
    };
    let call = |token: &str, method: &str, params: Value| {
        post(
            token,
            json!({"jsonrpc":"2.0","id":1,"method":method,"params":params}),
        )
    };
    for (method, params) in [
        ("obj_space_create", json!({"slug":"priv","key":"PRIV"})),
        (
            "obj_space_member",
            json!({"space":"team/priv","principal":"team/desk/impl","role":"member"}),
        ),
    ] {
        let answer: Value = call(&dash, method, params)
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert!(answer.get("error").is_none(), "{method}: {answer}");
    }
    let item: Value = call(
        &dash,
        "obj_create",
        json!({"space":"team/priv","kind":"issue","title":"secret","agent":"team/desk/impl"}),
    )
    .await
    .unwrap()
    .json()
    .await
    .unwrap();
    let item = item["result"]["id"].as_str().unwrap().to_owned();
    let batch = post(
        &dash,
        json!([
            {"jsonrpc":"2.0","id":1,"method":"obj_ask","params":{"item":item,"text":"A or B?","wait_s":3}},
            {"jsonrpc":"2.0","id":2,"method":"obj_update","params":{"item":item,"set":{"title":"taken"}}},
            {"jsonrpc":"2.0","id":3,"method":"obj_update","params":{"item":item,"set":{"title":"taken again"}}}
        ]),
    );
    let asked = async {
        loop {
            let v: Value =
                serde_json::from_str(bridge.next().await.unwrap().unwrap().to_text().unwrap())
                    .unwrap_or(Value::Null);
            if v["method"] == "deliver"
                && v["params"]["message"]["body"]["text"]
                    .as_str()
                    .is_some_and(|t| t.contains("A or B?"))
            {
                on_ask(c).await;
                return;
            }
        }
    };
    let (answers, ()) = tokio::join!(batch, asked);
    let answers: Value = answers.unwrap().json().await.unwrap();
    let got: Value = call(&machine, "obj_get", json!({"item":item}))
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    (answers, got["result"]["title"].clone())
}
#[tokio::test]
async fn a_batch_entry_after_a_wait_runs_no_further_once_its_credential_is_revoked() {
    let s = Server::new().await;
    let store = s.store.clone();
    let (answers, title) = batch_across_a_wait(&s, |c| async move {
        store.revoke_credential(&c.id, now_ms()).await.unwrap();
    })
    .await;
    assert_eq!(
        answers[1]["error"]["data"]["code"], "unauthorized",
        "{answers}"
    );
    assert_eq!(
        answers[2]["error"]["data"]["code"], "unauthorized",
        "{answers}"
    );
    assert_eq!(title, "secret");
}
#[tokio::test]
async fn a_batch_entry_whose_credential_cannot_be_checked_again_is_unavailable_and_runs_nothing() {
    use scp_relay::{AuthChain, AuthOutcome, AuthRequest, RelayAuth, auth::NativeAuth};
    struct Flaky {
        native: NativeAuth,
        down: Arc<std::sync::Mutex<Option<String>>>,
    }
    #[async_trait::async_trait]
    impl RelayAuth for Flaky {
        async fn authenticate(&self, request: &AuthRequest) -> AuthOutcome {
            match self.native.authenticate(request).await {
                AuthOutcome::Identity(i)
                    if self.down.lock().unwrap().as_deref() == Some(i.credential.id.as_str()) =>
                {
                    AuthOutcome::Unavailable("database offline".into())
                }
                outcome => outcome,
            }
        }
    }
    let down = Arc::new(std::sync::Mutex::new(None));
    let flag = down.clone();
    let s = Server::with_auth(|store| {
        Some(AuthChain(vec![Arc::new(Flaky {
            native: NativeAuth::new(store),
            down: flag,
        })]))
    })
    .await;
    let (answers, title) = batch_across_a_wait(&s, |c| async move {
        *down.lock().unwrap() = Some(c.id);
    })
    .await;
    assert_eq!(
        answers[1]["error"]["data"]["code"], "unavailable",
        "{answers}"
    );
    assert_eq!(
        answers[2]["error"]["data"]["code"], "unavailable",
        "{answers}"
    );
    assert_eq!(title, "secret");
}
