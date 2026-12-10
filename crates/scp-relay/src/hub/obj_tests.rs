use super::tests::{fixture, fixture_limits, request};
use super::*;
use scp_objectives::types::{ObjCaller, ObjCallerKind};

fn member(id: &str, role: Role, scoped: bool) -> ObjMember {
    ObjMember {
        name: id.into(),
        role,
        scoped,
    }
}

async fn account(hub: &Hub, g: &Grant) -> scp_relay_store::Account {
    hub.store.account(&g.account).await.unwrap().unwrap()
}

async fn call(
    hub: &Hub,
    a: &scp_relay_store::Account,
    m: &ObjMember,
    method: &str,
    params: Value,
) -> std::result::Result<Value, String> {
    let r = hub
        .obj_rpc(
            a,
            m,
            json!({"jsonrpc":"2.0","id":1,"method":method,"params":params}),
        )
        .await;
    match r.get("error") {
        Some(e) => Err(e["data"]["code"].as_str().unwrap_or_default().to_owned()),
        None => Ok(r["result"].clone()),
    }
}

async fn objectives_bridge(
    hub: &Hub,
    g: &Grant,
    machine: &str,
    objectives: bool,
) -> (Arc<Mutex<AccountHub>>, String, mpsc::Receiver<String>) {
    let account = hub.account(g).await;
    let id = crate::random("socket_");
    let (texts, rx) = mpsc::channel(1024);
    let (close, _) = watch::channel(None);
    account.lock().await.connections.insert(
        id.clone(),
        Connection {
            grant: Some(g.clone()),
            socket: Some(SocketHandle { texts, close }),
            ..Connection::default()
        },
    );
    let hello = hub
        .call(
            &account,
            &id,
            request(
                1,
                "hello",
                json!({"protocol":"scp/1","bridge":true,"machine":machine,"objectives":objectives}),
            ),
            false,
        )
        .await;
    assert!(
        hello["result"]["capabilities"]
            .as_array()
            .unwrap()
            .contains(&json!("objectives")),
        "{hello}"
    );
    for (n, (method, params)) in [
        (
            "mirror",
            json!({"full":true,"endpoints":[{"address":"local/","kind":"human","presence":"online"},{"address":"local/impl","kind":"agent","harness":"codex","presence":"online","parent_ep":null,"depth":0}]}),
        ),
        ("subscribe", json!({"after":0})),
    ]
    .into_iter()
    .enumerate()
    {
        let r = hub
            .call(&account, &id, request(n as i64 + 2, method, params), false)
            .await;
        assert!(r.get("error").is_none(), "{r}");
    }
    (account, id, rx)
}

fn obj_delivers(rx: &mut mpsc::Receiver<String>) -> Vec<Value> {
    let mut out = Vec::new();
    while let Ok(text) = rx.try_recv() {
        for line in text.lines() {
            let v: Value = serde_json::from_str(line).unwrap_or(Value::Null);
            if v["method"] == "deliver" && !v["params"]["message"]["obj"].is_null() {
                out.push(v["params"].clone());
            }
        }
    }
    out
}

#[tokio::test]
async fn members_are_principals_and_a_scoped_session_only_reads() {
    let (hub, g) = fixture().await;
    let a = account(&hub, &g).await;
    let owner = member("ana", Role::Owner, false);
    let space = call(
        &hub,
        &a,
        &owner,
        "obj_space_create",
        json!({"slug":"scp","key":"SCP"}),
    )
    .await
    .unwrap();
    assert_eq!(space["address"], "acme/scp");
    assert_eq!(space["role"], "admin");
    let item = call(
        &hub,
        &a,
        &owner,
        "obj_create",
        json!({"space":"acme/scp","kind":"issue","title":"hello"}),
    )
    .await
    .unwrap();
    assert_eq!(item["short_id"], "SCP-1");
    assert_eq!(item["owner"], "mb_ana");
    let scoped = member("ana", Role::Owner, true);
    assert_eq!(
        call(
            &hub,
            &a,
            &scoped,
            "obj_create",
            json!({"space":"acme/scp","kind":"issue","title":"x"})
        )
        .await
        .unwrap_err(),
        "unauthorized"
    );
    let bo = member("bo", Role::Member, false);
    assert_eq!(
        call(&hub, &a, &bo, "obj_get", json!({"item":"SCP-1"}))
            .await
            .unwrap_err(),
        "not_found"
    );
    call(
        &hub,
        &a,
        &owner,
        "obj_space_member",
        json!({"space":"scp","principal":"member:bo","role":"member"}),
    )
    .await
    .unwrap();
    assert_eq!(
        call(&hub, &a, &bo, "obj_get", json!({"item":"SCP-1"}))
            .await
            .unwrap()["title"],
        "hello"
    );
    let boot = hub.obj_bootstrap(&a, &bo).await.unwrap();
    assert_eq!(boot["me"]["id"], "mb_bo");
    assert_eq!(boot["me"]["kind"], "member");
    assert_eq!(boot["unread"], 0);
    assert!(
        boot["capabilities"]
            .as_array()
            .unwrap()
            .contains(&json!("objectives.chat"))
    );
    assert_eq!(boot["spaces"][0]["slug"], "scp");
    let forbidden = hub
        .obj_rpc(
            &a,
            &owner,
            json!({"jsonrpc":"2.0","id":1,"method":"obj_forward","params":{}}),
        )
        .await;
    assert_eq!(forbidden["error"]["data"]["code"], "method_not_found");
    let batch = hub
        .obj_rpc(
            &a,
            &owner,
            Value::Array(vec![
                json!({"jsonrpc":"2.0","id":1,"method":"obj_spaces"});
                21
            ]),
        )
        .await;
    assert_eq!(batch["error"]["data"]["code"], "too_large");
}

#[tokio::test]
async fn forwarded_calls_and_messages_only_through_bridges_that_serve_objectives() {
    let (hub, g) = fixture().await;
    let a = account(&hub, &g).await;
    let (laptop, lid, mut lrx) = objectives_bridge(&hub, &g, "laptop", true).await;
    let (_, _, mut drx) = objectives_bridge(&hub, &g, "desk", false).await;
    let owner = member("member", Role::Owner, false);
    call(
        &hub,
        &a,
        &owner,
        "obj_space_create",
        json!({"slug":"scp","key":"SCP"}),
    )
    .await
    .unwrap();
    for principal in ["acme/laptop/impl", "acme/desk/impl"] {
        call(
            &hub,
            &a,
            &owner,
            "obj_space_member",
            json!({"space":"scp","principal":principal,"role":"member"}),
        )
        .await
        .unwrap();
    }
    let forward = |n, from: &str, method: &str, params: Value| {
        request(
            n,
            "obj_forward",
            json!({"from":from,"method":method,"params":params}),
        )
    };
    let by_agent = hub
        .call(
            &laptop,
            &lid,
            forward(
                10,
                "impl",
                "obj_create",
                json!({"space":"acme/scp","kind":"issue","title":"from the laptop"}),
            ),
            false,
        )
        .await;
    assert_eq!(by_agent["result"]["short_id"], "SCP-1", "{by_agent}");
    assert!(by_agent["result"]["owner"].is_null());
    let by_human = hub
        .call(
            &laptop,
            &lid,
            forward(
                11,
                "",
                "obj_create",
                json!({"space":"acme/scp","kind":"issue","title":"by the member"}),
            ),
            false,
        )
        .await;
    assert_eq!(by_human["result"]["owner"], "mb_member", "{by_human}");
    call(
        &hub,
        &a,
        &owner,
        "obj_update",
        json!({"item":"SCP-2","set":{"agent":"acme/laptop/impl"}}),
    )
    .await
    .unwrap();
    call(
        &hub,
        &a,
        &owner,
        "obj_create",
        json!({"space":"acme/scp","kind":"issue","title":"old one","agent":"acme/desk/impl"}),
    )
    .await
    .unwrap();
    let delivered = obj_delivers(&mut lrx);
    assert!(
        delivered
            .iter()
            .any(|d| d["endpoint"] == "laptop/impl" && d["message"]["via"] == "acme/#obj.scp.2"),
        "{delivered:?}"
    );
    assert!(obj_delivers(&mut drx).is_empty());
    let refused = hub
        .call(
            &laptop,
            &lid,
            forward(
                12,
                "impl",
                "obj_space_update",
                json!({"space":"acme/scp","set":{"access":"org_write"}}),
            ),
            false,
        )
        .await;
    assert_eq!(
        refused["error"]["data"]["code"], "scope_refused",
        "{refused}"
    );
    let narrow = hub
        .call(
            &laptop,
            &lid,
            request(13, "obj_forward", json!({"from":"impl","method":"obj_create","narrow":true,"params":{"space":"acme/scp","kind":"issue","title":"x"}})),
            false,
        )
        .await;
    assert_eq!(narrow["error"]["data"]["code"], "unauthorized", "{narrow}");
}

#[tokio::test]
async fn a_retried_ask_returns_its_first_result_and_sends_once() {
    let (hub, g) = fixture().await;
    let a = account(&hub, &g).await;
    let (_, _, mut rx) = objectives_bridge(&hub, &g, "laptop", true).await;
    let owner = member("ana", Role::Owner, false);
    call(
        &hub,
        &a,
        &owner,
        "obj_space_create",
        json!({"slug":"scp","key":"SCP"}),
    )
    .await
    .unwrap();
    call(
        &hub,
        &a,
        &owner,
        "obj_space_member",
        json!({"space":"scp","principal":"acme/laptop/impl","role":"member"}),
    )
    .await
    .unwrap();
    let item = call(
        &hub,
        &a,
        &owner,
        "obj_create",
        json!({"space":"acme/scp","kind":"issue","title":"decide","agent":"acme/laptop/impl"}),
    )
    .await
    .unwrap();
    let ask = json!({"item":item["id"],"text":"A or B?","client_id":"ask-1"});
    let first = call(&hub, &a, &owner, "obj_ask", ask.clone())
        .await
        .unwrap();
    let again = call(&hub, &a, &owner, "obj_ask", ask).await.unwrap();
    assert!(first["message"].is_string(), "{first}");
    assert_eq!(first, again);
    let asks = obj_delivers(&mut rx)
        .into_iter()
        .filter(|d| {
            d["message"]["body"]["text"]
                .as_str()
                .is_some_and(|t| t.contains("A or B?"))
        })
        .count();
    assert_eq!(asks, 1);
}

#[tokio::test]
async fn an_account_that_keeps_objectives_is_never_idle() {
    let (hub, g) = fixture().await;
    let a = account(&hub, &g).await;
    let local = hub.account(&g).await;
    assert!(!local.lock().await.obj_holds().await.unwrap());
    call(
        &hub,
        &a,
        &member("ana", Role::Owner, false),
        "obj_space_create",
        json!({"slug":"scp","key":"SCP"}),
    )
    .await
    .unwrap();
    assert!(local.lock().await.obj_holds().await.unwrap());
    local
        .lock()
        .await
        .store
        .put_state(&a.id, "idle_since", Some("0"))
        .await
        .unwrap();
    local.lock().await.sweep().await.unwrap();
    assert!(
        local
            .lock()
            .await
            .store
            .state(&a.id, "idle_since")
            .await
            .unwrap()
            .is_none()
    );
}

#[test]
fn backends_sit_beside_the_store() {
    assert!(matches!(
        ObjBackend::beside("sqlite::memory:"),
        ObjBackend::Memory
    ));
    assert!(
        matches!(ObjBackend::beside("sqlite:///data/relay.db"), ObjBackend::Sqlite(p) if p == std::path::Path::new("/data/relay.db.obj"))
    );
    assert!(matches!(
        ObjBackend::beside("postgres://h/db"),
        ObjBackend::Postgres(_)
    ));
}

#[tokio::test]
async fn each_org_has_its_own_engine_and_a_waiting_call_stalls_no_one() {
    let (hub, g) = fixture().await;
    let a = account(&hub, &g).await;
    let b = crate::admin::account(hub.store.as_ref(), "beta")
        .await
        .unwrap();
    let (_, _, _rx) = objectives_bridge(&hub, &g, "laptop", true).await;
    let owner = member("member", Role::Owner, false);
    call(
        &hub,
        &a,
        &owner,
        "obj_space_create",
        json!({"slug":"scp","key":"SCP"}),
    )
    .await
    .unwrap();
    call(
        &hub,
        &a,
        &owner,
        "obj_space_member",
        json!({"space":"scp","principal":"acme/laptop/impl","role":"member"}),
    )
    .await
    .unwrap();
    let item = call(
        &hub,
        &a,
        &owner,
        "obj_create",
        json!({"space":"acme/scp","kind":"issue","title":"decide","agent":"acme/laptop/impl"}),
    )
    .await
    .unwrap();
    let waiting = {
        let (hub, a, owner) = (hub.clone(), a.clone(), owner.clone());
        tokio::spawn(async move {
            call(
                &hub,
                &a,
                &owner,
                "obj_ask",
                json!({"item":item["id"],"text":"A or B?","wait_s":20}),
            )
            .await
        })
    };
    tokio::time::sleep(Duration::from_millis(300)).await;
    let started = tokio::time::Instant::now();
    let other = call(
        &hub,
        &b,
        &owner,
        "obj_space_create",
        json!({"slug":"ops","key":"OPS"}),
    )
    .await
    .unwrap();
    assert_eq!(other["address"], "beta/ops");
    assert_eq!(
        call(&hub, &a, &owner, "obj_spaces", json!({}))
            .await
            .unwrap()["spaces"][0]["slug"],
        "scp"
    );
    assert_eq!(
        call(&hub, &b, &owner, "obj_spaces", json!({}))
            .await
            .unwrap()["spaces"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert!(started.elapsed() < Duration::from_secs(10));
    assert!(!waiting.is_finished());
    waiting.abort();
}

#[test]
fn an_unpaired_surrogate_is_refused_as_invalid_params() {
    for (text, id) in [
        (
            r#"{"jsonrpc":"2.0","id":7,"method":"obj_create","params":{"title":"a\ud800b"}}"#,
            json!(7),
        ),
        (
            r#"{"jsonrpc":"2.0","id":"x","method":"obj_create","params":{"title":"\udc00"}}"#,
            json!("x"),
        ),
        (
            r#"{"jsonrpc":"2.0","id":8,"method":"obj_create","params":{"\ud800":1}}"#,
            json!(8),
        ),
    ] {
        let r = unparsable(text);
        assert_eq!(r["id"], id, "{text}");
        assert_eq!(r["error"]["data"]["code"], "invalid_params", "{text}");
        assert_eq!(r["error"]["code"], -32602);
    }
    assert!(serde_json::from_str::<Value>(r#"{"t":"😀"}"#).is_ok());
    for text in [r#"{"t":"\\ud800"#, "{not json", r#"{"t":"\é"}"#] {
        assert_eq!(unparsable(text)["error"]["code"], -32700, "{text}");
    }
}

#[test]
fn deep_nesting_and_an_overflowing_number_are_refused_as_invalid_params() {
    let nested = |levels: usize| {
        format!(
            r#"{{"jsonrpc":"2.0","id":9,"method":"obj_create","params":{{"title":{}"x"{}}}}}"#,
            "[".repeat(levels - 2),
            "]".repeat(levels - 2)
        )
    };
    assert!(serde_json::from_str::<Value>(&nested(127)).is_ok());
    let r = unparsable(&nested(128));
    assert_eq!(r["id"], 9, "{r}");
    assert_eq!(r["error"]["code"], -32602, "{r}");
    assert_eq!(r["error"]["data"]["code"], "invalid_params");
    assert_eq!(r["error"]["message"], "a request nests at most 127 deep");
    for (text, id) in [
        (
            r#"{"jsonrpc":"2.0","id":"n","method":"obj_create","params":{"estimate":1e309}}"#,
            json!("n"),
        ),
        (
            r#"{"jsonrpc":"2.0","method":"obj_create","params":{"estimate":-1e400},"id":4}"#,
            json!(4),
        ),
        (
            r#"[{"jsonrpc":"2.0","id":1,"params":[1e309]}]"#,
            Value::Null,
        ),
    ] {
        let r = unparsable(text);
        assert_eq!(r["id"], id, "{text}");
        assert_eq!(r["error"]["code"], -32602, "{text}");
        assert_eq!(r["error"]["data"]["code"], "invalid_params", "{text}");
        assert_eq!(r["error"]["message"], "a number is out of range", "{text}");
    }
    assert_eq!(
        unparsable(r#"{"id":1,"params":[1e309"#)["error"]["code"],
        -32700
    );
}

async fn two_agents(
    hub: &Hub,
    g: &Grant,
) -> (
    Arc<Mutex<AccountHub>>,
    Arc<obj::ObjHome>,
    Endpoint,
    Endpoint,
) {
    let (account, id, rx) = objectives_bridge(hub, g, "laptop", true).await;
    std::mem::forget(rx);
    let r = hub
        .call(
            &account,
            &id,
            request(
                9,
                "mirror",
                json!({"endpoints":[{"address":"local/other","kind":"agent","harness":"codex","presence":"online","parent_ep":null,"depth":0}]}),
            ),
            false,
        )
        .await;
    assert!(r.get("error").is_none(), "{r}");
    let mut local = account.lock().await;
    let home = local.obj_home().await.unwrap();
    let rows = local.all_endpoints().await.unwrap();
    home.host.refresh(rows.clone());
    let find = |h: &str| rows.iter().find(|e| e.handle == h).cloned().unwrap();
    let (a, b) = (find("impl"), find("other"));
    drop(local);
    (account, home, a, b)
}

fn wake(from: &Endpoint, to: &Endpoint) -> scp_objectives::engine::ObjRequest {
    scp_objectives::engine::ObjRequest {
        actor: from.id.clone(),
        to: to.id.clone(),
        kind: "message".into(),
        text: "wake up".into(),
        thread: "obj:item".into(),
        via: None,
        obj: None,
        strict: true,
        chat: false,
    }
}

#[tokio::test]
async fn a_request_past_the_pair_rate_is_refused_as_the_hub_words_it() {
    let (hub, g) = fixture_limits(&["pairPerMinute=1"]).await;
    let (account, home, a, b) = two_agents(&hub, &g).await;
    let host: &dyn scp_objectives::engine::ObjHost = home.host.as_ref();
    host.request(wake(&a, &b)).await.unwrap();
    account.lock().await.obj_flush().await;
    let refused = host.request(wake(&a, &b)).await.unwrap_err();
    assert_eq!(refused.code.as_str(), "rate_limited");
    assert!(
        refused.message.starts_with(
            "2 messages from acme/laptop/impl to acme/laptop/other in 60 s (limit 1): retry after "
        ),
        "{}",
        refused.message
    );
    assert!(refused.retry_after_s.is_some());
}

#[tokio::test]
async fn a_request_past_the_tree_rate_pauses_the_tree_and_tells_the_human() {
    let (hub, g) = fixture_limits(&["treePerMinute=1"]).await;
    let (account, home, a, b) = two_agents(&hub, &g).await;
    let host: &dyn scp_objectives::engine::ObjHost = home.host.as_ref();
    host.request(wake(&a, &b)).await.unwrap();
    account.lock().await.obj_flush().await;
    let refused = host.request(wake(&a, &b)).await.unwrap_err();
    assert_eq!(refused.code.as_str(), "loop_guard");
    assert_eq!(
        refused.message,
        "the tree of acme/laptop/impl sent too many messages and is paused for 10 minutes"
    );
    assert_eq!(refused.retry_after_s, Some(600));
    account.lock().await.obj_flush().await;
    let again = host.request(wake(&a, &b)).await.unwrap_err();
    assert_eq!(
        again.message,
        "the tree of acme/laptop/impl is paused: it sent too many messages; only the human can be messaged"
    );
    let local = account.lock().await;
    let human = local
        .endpoints()
        .await
        .unwrap()
        .into_iter()
        .find(|e| e.kind == "human" && e.machine.is_empty())
        .unwrap();
    let notices = local
        .store
        .open_deliveries(&local.account_id, &human.id, 0, crate::now_ms(), 100)
        .await
        .unwrap();
    let mut texts = Vec::new();
    for d in notices {
        let m = local
            .store
            .message(&local.account_id, &d.message_id)
            .await
            .unwrap()
            .unwrap();
        texts.push(m.envelope);
    }
    assert!(
        texts.iter().any(|t| t.contains(
            "relay paused the tree of acme/laptop/impl for 10 minutes: 1 messages in the last minute, 0 in the last hour. Messages to the human still pass."
        )),
        "{texts:?}"
    );
}

#[tokio::test]
async fn a_purged_side_chat_takes_its_messages_and_deliveries_with_it() {
    let (hub, g) = fixture().await;
    let (account, home, a, b) = two_agents(&hub, &g).await;
    let host: &dyn scp_objectives::engine::ObjHost = home.host.as_ref();
    let mut turn = wake(&a, &b);
    turn.thread = "chat:c1".into();
    host.request(turn.clone()).await.unwrap();
    let mut kept = turn;
    kept.thread = "chat:c2".into();
    host.request(kept).await.unwrap();
    account.lock().await.obj_flush().await;
    {
        let local = account.lock().await;
        assert_eq!(
            local
                .store
                .messages(&local.account_id, Some("chat:c1"), 0, 10)
                .await
                .unwrap()
                .len(),
            1
        );
    }
    host.purge_thread("chat:c1").await.unwrap();
    account.lock().await.obj_flush().await;
    let local = account.lock().await;
    assert_eq!(
        local
            .store
            .messages(&local.account_id, Some("chat:c1"), 0, 10)
            .await
            .unwrap()
            .len(),
        0
    );
    assert_eq!(
        local
            .store
            .messages(&local.account_id, Some("chat:c2"), 0, 10)
            .await
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        local
            .store
            .open_deliveries(&local.account_id, &b.id, 0, crate::now_ms(), 100)
            .await
            .unwrap()
            .len(),
        1
    );
}

#[tokio::test]
async fn after_a_restart_maintenance_opens_the_objectives_of_every_account_that_keeps_them() {
    let dir = std::env::temp_dir().join(&crate::random("scp-obj-restart-")[..40]);
    std::fs::create_dir_all(&dir).unwrap();
    let url = format!("sqlite://{}", dir.join("relay.db").display());
    let backend = ObjBackend::beside(&url);
    let store = scp_relay_store::connect(&url).await.unwrap();
    let a = crate::admin::account(store.as_ref(), "acme").await.unwrap();
    let hub =
        Hub::new(store.clone(), crate::http::Limits::default()).with_objectives(backend.clone());
    call(
        &hub,
        &a,
        &member("ana", Role::Owner, false),
        "obj_space_create",
        json!({"slug":"scp","key":"SCP"}),
    )
    .await
    .unwrap();
    drop(hub);
    let restarted = Hub::new(store, crate::http::Limits::default()).with_objectives(backend);
    restarted.maintain_once(None).await;
    let loaded = restarted.accounts.lock().await.get(&a.id).cloned().unwrap();
    assert!(loaded.lock().await.obj.is_some());
    let _ = std::fs::remove_dir_all(&dir);
}

/// The Monday of this week, as a cycle's `starts_on`.
fn this_monday() -> String {
    let days = crate::now_ms().div_euclid(86_400_000);
    let monday = days - (days + 3).rem_euclid(7);
    let date = time::OffsetDateTime::from_unix_timestamp(monday * 86_400)
        .unwrap()
        .date();
    format!(
        "{:04}-{:02}-{:02}",
        date.year(),
        u8::from(date.month()),
        date.day()
    )
}

#[tokio::test]
async fn upkeep_a_failing_read_committed_still_reaches_the_dashboards() {
    let (hub, g) = fixture().await;
    let a = account(&hub, &g).await;
    let owner = member("member", Role::Owner, false);
    call(
        &hub,
        &a,
        &owner,
        "obj_space_create",
        json!({"slug":"scp","key":"SCP"}),
    )
    .await
    .unwrap();
    call(
        &hub,
        &a,
        &owner,
        "obj_space_update",
        json!({"space":"scp","set":{"cycles":{"weeks":1,"starts_on":this_monday()}}}),
    )
    .await
    .unwrap();
    let cycles = call(
        &hub,
        &a,
        &owner,
        "obj_records",
        json!({"type":"cycle","space":"scp"}),
    )
    .await
    .unwrap();
    let item = call(
        &hub,
        &a,
        &owner,
        "obj_create",
        json!({"space":"scp","kind":"issue","title":"x","cycle":cycles["records"][0]["id"]}),
    )
    .await
    .unwrap();
    let local = hub.account(&g).await;
    let mut frames = local.lock().await.dashboard.subscribe();
    local
        .lock()
        .await
        .obj
        .as_ref()
        .unwrap()
        .host
        .skew
        .store(7 * 86_400_000, std::sync::atomic::Ordering::Relaxed);
    assert_eq!(
        call(
            &hub,
            &a,
            &owner,
            "obj_get",
            json!({"item":item["id"],"include":["nothing"]})
        )
        .await
        .unwrap_err(),
        "invalid_params"
    );
    let mut seen = Vec::new();
    while let Ok(frame) = frames.try_recv() {
        seen.push(frame);
    }
    assert!(seen.iter().any(|f| f["type"] == "obj"), "{seen:?}");
}

#[tokio::test]
async fn staged_work_survives_a_restart_and_goes_out_with_the_next_flush() {
    let dir = std::env::temp_dir().join(&crate::random("scp-obj-staged-")[..40]);
    std::fs::create_dir_all(&dir).unwrap();
    let url = format!("sqlite://{}", dir.join("relay.db").display());
    let backend = ObjBackend::beside(&url);
    let store = scp_relay_store::connect(&url).await.unwrap();
    crate::admin::account(store.as_ref(), "acme").await.unwrap();
    let (acct, m) = crate::admin::member(store.as_ref(), "acme", "member", None, None)
        .await
        .unwrap();
    let (_, credential) = crate::admin::credential(&acct, &m, true, "test".into(), None);
    store.create_credential(credential.clone()).await.unwrap();
    let CredentialLookup::Active(identity) = store
        .credential_by_id(&credential.id, crate::now_ms())
        .await
        .unwrap()
    else {
        panic!("credential must be active");
    };
    let g = crate::http::grant(&identity);
    let hub =
        Hub::new(store.clone(), crate::http::Limits::default()).with_objectives(backend.clone());
    let (_, home, a, b) = two_agents(&hub, &g).await;
    let host: &dyn scp_objectives::engine::ObjHost = home.host.as_ref();
    let id = host.request(wake(&a, &b)).await.unwrap();
    drop(hub);
    let restarted =
        Hub::new(store.clone(), crate::http::Limits::default()).with_objectives(backend);
    restarted.maintain_once(None).await;
    assert!(store.message(&acct.id, &id).await.unwrap().is_some());
    assert_eq!(
        store
            .open_deliveries(&acct.id, &b.id, 0, crate::now_ms(), 100)
            .await
            .unwrap()
            .len(),
        1
    );
    let local = restarted
        .accounts
        .lock()
        .await
        .get(&acct.id)
        .cloned()
        .unwrap();
    let mut local = local.lock().await;
    local.obj_flush().await;
    assert_eq!(
        store
            .open_deliveries(&acct.id, &b.id, 0, crate::now_ms(), 100)
            .await
            .unwrap()
            .len(),
        1
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn a_refused_chat_turn_never_reaches_a_live_watcher() {
    let (hub, g) = fixture().await;
    let (account, home, _, _) = two_agents(&hub, &g).await;
    let mut frames = account.lock().await.dashboard.subscribe();
    let host: &dyn scp_objectives::engine::ObjHost = home.host.as_ref();
    let turn = |seq: i64| scp_objectives::engine::ObjChatMessageOut {
        chat: "c1".into(),
        owner: "mb_member".into(),
        space: "s".into(),
        message: serde_json::from_value(json!({"seq":seq,"from":"human","text":"hi"})).unwrap(),
    };
    host.chat_message(turn(1)).await.unwrap();
    host.chat_message(turn(2)).await.unwrap();
    home.host.drop_turn("c1", 2.0);
    account.lock().await.obj_flush().await;
    let mut seqs = Vec::new();
    while let Ok(frame) = frames.try_recv() {
        if frame["type"] == "obj_chat" {
            seqs.push(frame["message"]["seq"].clone());
        }
    }
    assert_eq!(seqs, vec![json!(1)]);
}

#[tokio::test]
async fn a_hold_that_expires_unreviewed_takes_its_chat_turn_back() {
    let (hub, g) = fixture().await;
    let (account, home, a, b) = two_agents(&hub, &g).await;
    let sql = home.engine.sql();
    sql.all(
        "INSERT INTO obj_chat_messages (chat, seq, from_kind, by, text, at) VALUES ('c1', 1, 'pending', 'mb_member', 'hi', 0)",
        &[],
    )
    .await
    .unwrap();
    let turn = json!({"chat":"c1","seq":1}).to_string();
    let ask = json!({"comment":"k1","to":null,"via":null,"obj":null}).to_string();
    home.host.set_state("hold:h1", Some(&turn)).await.unwrap();
    home.host.set_state("hold:h2", Some(&ask)).await.unwrap();
    let account_id = account.lock().await.account_id.clone();
    let now = crate::now_ms();
    for id in ["h1", "h2"] {
        hub.store
            .put_hold(
                &account_id,
                scp_relay_store::Hold {
                    id: id.into(),
                    from_ep: a.id.clone(),
                    client_id: None,
                    params: json!({"to":format!("local/{}", b.handle),"body":"hi"}).to_string(),
                    origin: json!({"machine":"laptop"}).to_string(),
                    verdict: json!({"verdict":"hold","categories":["private"],"to":[]}).to_string(),
                    created_at: now - 2_000,
                    expires_at: now - 1_000,
                    state: "held".into(),
                    by: None,
                    resolved_at: None,
                    review: None,
                },
            )
            .await
            .unwrap();
    }
    let kind = || async {
        sql.all(
            "SELECT from_kind FROM obj_chat_messages WHERE chat = 'c1' AND seq = 1",
            &[],
        )
        .await
        .unwrap()[0]
            .str("from_kind")
            .unwrap()
    };
    for _ in 0..2 {
        account.lock().await.sweep().await.unwrap();
        for id in ["h1", "h2"] {
            assert_eq!(
                hub.store
                    .hold(&account_id, id)
                    .await
                    .unwrap()
                    .unwrap()
                    .state,
                "expired"
            );
            assert_eq!(home.host.state(&format!("hold:{id}")).await.unwrap(), None);
        }
        assert_eq!(kind().await, "unsent");
    }
}

#[tokio::test]
async fn a_retry_while_its_first_send_runs_is_told_to_wait() {
    let (hub, g) = fixture().await;
    let a = account(&hub, &g).await;
    let (_, _, _rx) = objectives_bridge(&hub, &g, "laptop", true).await;
    let owner = member("member", Role::Owner, false);
    call(
        &hub,
        &a,
        &owner,
        "obj_space_create",
        json!({"slug":"scp","key":"SCP"}),
    )
    .await
    .unwrap();
    call(
        &hub,
        &a,
        &owner,
        "obj_space_member",
        json!({"space":"scp","principal":"acme/laptop/impl","role":"member"}),
    )
    .await
    .unwrap();
    let item = call(
        &hub,
        &a,
        &owner,
        "obj_create",
        json!({"space":"acme/scp","kind":"issue","title":"decide","agent":"acme/laptop/impl"}),
    )
    .await
    .unwrap();
    hub.account(&g)
        .await
        .lock()
        .await
        .obj_sending
        .insert("mb_member\u{0}ask-1".into());
    let ask = json!({"item":item["id"],"text":"A or B?","client_id":"ask-1"});
    assert_eq!(
        call(&hub, &a, &owner, "obj_ask", ask.clone())
            .await
            .unwrap_err(),
        "unavailable"
    );
    hub.account(&g).await.lock().await.obj_sending.clear();
    assert!(call(&hub, &a, &owner, "obj_ask", ask).await.unwrap()["message"].is_string());
}

#[tokio::test]
async fn a_chat_may_start_from_an_agent_its_objectives_machine_knows() {
    let (hub, g) = fixture().await;
    let (_, home, a, _) = two_agents(&hub, &g).await;
    let host: &dyn scp_objectives::engine::ObjHost = home.host.as_ref();
    assert!(host.endpoint(&a.id).await.unwrap().session.is_some());
}

#[tokio::test]
async fn a_reply_on_an_asks_thread_answers_the_ask() {
    let (hub, g) = fixture().await;
    let a = account(&hub, &g).await;
    let (laptop, lid, _rx) = objectives_bridge(&hub, &g, "laptop", true).await;
    let owner = member("member", Role::Owner, false);
    call(
        &hub,
        &a,
        &owner,
        "obj_space_create",
        json!({"slug":"scp","key":"SCP"}),
    )
    .await
    .unwrap();
    call(
        &hub,
        &a,
        &owner,
        "obj_space_member",
        json!({"space":"scp","principal":"acme/laptop/impl","role":"member"}),
    )
    .await
    .unwrap();
    let item = call(
        &hub,
        &a,
        &owner,
        "obj_create",
        json!({"space":"acme/scp","kind":"issue","title":"decide","agent":"acme/laptop/impl"}),
    )
    .await
    .unwrap();
    let asked = call(
        &hub,
        &a,
        &owner,
        "obj_ask",
        json!({"item":item["id"],"text":"A or B?"}),
    )
    .await
    .unwrap();
    let message = asked["message"].as_str().unwrap().to_owned();
    let reply = hub
        .call(
            &laptop,
            &lid,
            request(
                20,
                "forward",
                json!({"from":"impl","params":{"to":"acme/","kind":"reply","reply_to":message,"body":"B, because it is smaller"}}),
            ),
            false,
        )
        .await;
    assert!(reply.get("error").is_none(), "{reply}");
    let events = call(
        &hub,
        &a,
        &owner,
        "obj_events",
        json!({"space":"acme/scp","item":item["id"]}),
    )
    .await
    .unwrap();
    assert!(
        events["events"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["type"] == "answered"),
        "{events}"
    );
}

#[tokio::test]
async fn staged_requests_count_against_one_another_before_they_are_written() {
    let (hub, g) = fixture_limits(&["pairPerMinute=1"]).await;
    let (_, home, a, b) = two_agents(&hub, &g).await;
    let host: &dyn scp_objectives::engine::ObjHost = home.host.as_ref();
    host.request(wake(&a, &b)).await.unwrap();
    let refused = host.request(wake(&a, &b)).await.unwrap_err();
    assert_eq!(refused.code.as_str(), "rate_limited");
}

#[tokio::test]
async fn a_wait_reads_its_callers_authority_again_and_ends_when_it_is_gone() {
    let (hub, g) = fixture().await;
    let local = hub.account(&g).await;
    let home = local.lock().await.obj_home().await.unwrap();
    let wait = |principal: &str| {
        obj::ObjWait::for_test(
            home.engine.clone(),
            hub.store.clone(),
            &g.user_id,
            principal,
        )
    };
    let caller = |principal: &str, steward: bool| ObjCaller {
        principal: principal.into(),
        kind: ObjCallerKind::Member,
        steward,
        read_only: false,
    };
    let role = hub
        .store
        .members(&g.user_id)
        .await
        .unwrap()
        .into_iter()
        .find(|m| m.name == "member")
        .unwrap()
        .role;
    let kept = wait("mb_member")
        .reauthorized(caller("mb_member", false))
        .await
        .unwrap();
    assert_eq!(kept.steward, matches!(role, Role::Owner | Role::Admin));
    let dropped = wait("mb_member")
        .reauthorized(caller("mb_member", true))
        .await
        .unwrap();
    assert_eq!(dropped.steward, kept.steward);
    assert_eq!(
        wait("mb_ghost")
            .reauthorized(caller("mb_ghost", true))
            .await
            .unwrap_err()
            .code,
        "unauthorized"
    );
}

#[test]
fn a_wait_reads_its_seconds_as_javascript_numbers() {
    assert_eq!(obj::wait_ms(Some(&json!([1]))), 1000);
    assert_eq!(obj::wait_ms(Some(&json!("0x1"))), 1000);
    assert_eq!(obj::wait_ms(Some(&json!("Infinity"))), 25_000);
    assert_eq!(obj::wait_ms(Some(&json!(-3))), 0);
    assert_eq!(obj::wait_ms(Some(&json!("x"))), 0);
}

fn delivers_of(rx: &mut mpsc::Receiver<String>) -> Vec<Value> {
    let mut out = Vec::new();
    while let Ok(text) = rx.try_recv() {
        for line in text.lines() {
            let v: Value = serde_json::from_str(line).unwrap_or(Value::Null);
            if v["method"] == "deliver" {
                out.push(v["params"].clone());
            }
        }
    }
    out
}

#[tokio::test]
async fn a_staged_message_goes_only_to_agents_that_may_still_read_its_event() {
    let (hub, g) = fixture().await;
    let a = account(&hub, &g).await;
    let (laptop, _, mut rx) = objectives_bridge(&hub, &g, "laptop", true).await;
    let owner = member("member", Role::Owner, false);
    call(
        &hub,
        &a,
        &owner,
        "obj_space_create",
        json!({"slug":"scp","key":"SCP","access":"private"}),
    )
    .await
    .unwrap();
    call(
        &hub,
        &a,
        &owner,
        "obj_space_member",
        json!({"space":"scp","principal":"acme/laptop/impl","role":"member"}),
    )
    .await
    .unwrap();
    delivers_of(&mut rx);
    let caller = {
        let mut local = laptop.lock().await;
        local
            .obj_member_caller(Some("member"), Some(Role::Owner), false, Some("member"))
            .await
            .unwrap()
    };
    {
        let mut local = laptop.lock().await;
        let home = local.obj_home().await.unwrap();
        home.host.refresh(local.all_endpoints().await.unwrap());
        home.engine
            .call(
                &caller,
                "obj_create",
                json!({"space":"acme/scp","kind":"issue","title":"secret plan","agent":"acme/laptop/impl"}),
            )
            .await
            .unwrap();
    }
    call(
        &hub,
        &a,
        &owner,
        "obj_space_member",
        json!({"space":"scp","principal":"acme/laptop/impl","remove":true}),
    )
    .await
    .unwrap();
    let sent = delivers_of(&mut rx);
    assert!(
        !sent
            .iter()
            .any(|d| d["message"]["obj"]["type"] == "assigned"),
        "{sent:?}"
    );
}

#[tokio::test]
async fn live_work_a_flush_could_not_publish_stays_for_the_next() {
    let (hub, g) = fixture().await;
    let (account, home, _, _) = two_agents(&hub, &g).await;
    home.host
        .out
        .lock()
        .unwrap()
        .unstaged
        .push(("fail".into(), json!({})));
    let host: &dyn scp_objectives::engine::ObjHost = home.host.as_ref();
    host.chat_message(scp_objectives::engine::ObjChatMessageOut {
        chat: "c1".into(),
        owner: "mb_member".into(),
        space: "s".into(),
        message: serde_json::from_value(json!({"seq":1,"from":"human","text":"hi"})).unwrap(),
    })
    .await
    .unwrap();
    account.lock().await.obj_flush().await;
    let kept = home.host.take();
    assert_eq!(kept.unstaged.len(), 1);
    assert_eq!(kept.messages.len(), 1);
}

#[tokio::test]
async fn a_staged_wake_routes_again_from_its_stored_message_and_is_stored_for_a_gone_recipient() {
    let (hub, g) = fixture().await;
    let (account, id, mut rx) = objectives_bridge(&hub, &g, "laptop", true).await;
    let mirror = hub
        .call(
            &account,
            &id,
            request(
                9,
                "mirror",
                json!({"endpoints":[{"address":"local/other","kind":"agent","harness":"codex","presence":"online","parent_ep":null,"depth":0}]}),
            ),
            false,
        )
        .await;
    assert!(mirror.get("error").is_none(), "{mirror}");
    delivers_of(&mut rx);
    let mut local = account.lock().await;
    let home = local.obj_home().await.unwrap();
    let rows = local.all_endpoints().await.unwrap();
    home.host.refresh(rows.clone());
    let find = |h: &str| rows.iter().find(|e| e.handle == h).cloned().unwrap();
    let (a, b) = (find("impl"), find("other"));
    let host: &dyn scp_objectives::engine::ObjHost = home.host.as_ref();
    let message = host.request(wake(&a, &b)).await.unwrap();
    local.obj_flush().await;
    let staged = json!({"id":message,"sender":a.id,"to":b.id,"request":wake(&a, &b)});
    home.host.stage("request", &staged).await.unwrap();
    local.obj_flush().await;
    let again: Vec<_> = delivers_of(&mut rx)
        .into_iter()
        .filter(|d| d["message"]["id"] == message.as_str())
        .collect();
    assert_eq!(again.len(), 2);
    let ghost =
        json!({"id":"msg_to_a_gone_agent","sender":a.id,"to":"ep_gone","request":wake(&a, &b)});
    home.host.stage("request", &ghost).await.unwrap();
    local.obj_flush().await;
    assert!(
        local
            .store
            .message(&local.account_id, "msg_to_a_gone_agent")
            .await
            .unwrap()
            .is_some()
    );
}

#[tokio::test]
async fn a_reply_handed_to_objectives_is_answered_from_the_hub_state() {
    let (hub, g) = fixture().await;
    let a = account(&hub, &g).await;
    let (laptop, _, _rx) = objectives_bridge(&hub, &g, "laptop", true).await;
    let owner = member("member", Role::Owner, false);
    call(
        &hub,
        &a,
        &owner,
        "obj_space_create",
        json!({"slug":"scp","key":"SCP"}),
    )
    .await
    .unwrap();
    call(
        &hub,
        &a,
        &owner,
        "obj_space_member",
        json!({"space":"scp","principal":"acme/laptop/impl","role":"member"}),
    )
    .await
    .unwrap();
    let item = call(
        &hub,
        &a,
        &owner,
        "obj_create",
        json!({"space":"acme/scp","kind":"issue","title":"decide","agent":"acme/laptop/impl"}),
    )
    .await
    .unwrap();
    let asked = call(
        &hub,
        &a,
        &owner,
        "obj_ask",
        json!({"item":item["id"],"text":"A or B?"}),
    )
    .await
    .unwrap();
    let impl_id = {
        let local = laptop.lock().await;
        local
            .all_endpoints()
            .await
            .unwrap()
            .into_iter()
            .find(|e| e.handle == "impl")
            .unwrap()
            .id
    };
    {
        let mut local = laptop.lock().await;
        let (key, value) = local
            .obj_answer_handoff(asked["message"].as_str().unwrap(), &impl_id, "B")
            .await
            .unwrap();
        local
            .store
            .put_state(&local.account_id, &key, value.as_deref())
            .await
            .unwrap();
        local.obj_sweep().await;
        assert!(
            local
                .store
                .state(&local.account_id, "obj_answers")
                .await
                .unwrap()
                .is_none()
        );
    }
    let events = call(
        &hub,
        &a,
        &owner,
        "obj_events",
        json!({"space":"acme/scp","item":item["id"]}),
    )
    .await
    .unwrap();
    assert!(
        events["events"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["type"] == "answered"),
        "{events}"
    );
}

#[tokio::test]
async fn a_send_whose_final_result_was_not_recorded_answers_with_it_once_it_is() {
    let (hub, g) = fixture().await;
    let a = account(&hub, &g).await;
    let (_, _, _rx) = objectives_bridge(&hub, &g, "laptop", true).await;
    let owner = member("member", Role::Owner, false);
    call(
        &hub,
        &a,
        &owner,
        "obj_space_create",
        json!({"slug":"scp","key":"SCP"}),
    )
    .await
    .unwrap();
    call(
        &hub,
        &a,
        &owner,
        "obj_space_member",
        json!({"space":"scp","principal":"acme/laptop/impl","role":"member"}),
    )
    .await
    .unwrap();
    let item = call(
        &hub,
        &a,
        &owner,
        "obj_create",
        json!({"space":"acme/scp","kind":"issue","title":"decide","agent":"acme/laptop/impl"}),
    )
    .await
    .unwrap();
    let ask = json!({"item":item["id"],"text":"A or B?","client_id":"ask-9"});
    let first = call(&hub, &a, &owner, "obj_ask", ask.clone())
        .await
        .unwrap();
    let mut recorded = first.clone();
    recorded["message"] = json!("msg_recorded_late");
    {
        let local = hub.account(&g).await;
        let mut local = local.lock().await;
        local.obj_sending.insert("mb_member\u{0}ask-9".into());
        local
            .obj_unsettled
            .insert("mb_member\u{0}ask-9".into(), recorded.clone());
    }
    assert_eq!(
        call(&hub, &a, &owner, "obj_ask", ask.clone())
            .await
            .unwrap(),
        recorded
    );
    assert_eq!(
        call(&hub, &a, &owner, "obj_ask", ask).await.unwrap(),
        recorded
    );
}

#[tokio::test]
async fn a_wait_never_reads_past_its_deadline() {
    let (hub, g) = fixture().await;
    let local = hub.account(&g).await;
    let home = local.lock().await.obj_home().await.unwrap();
    let mut wait = obj::ObjWait::for_test(
        home.engine.clone(),
        hub.store.clone(),
        &g.user_id,
        "mb_member",
    );
    wait.set_deadline(tokio::time::Instant::now() + Duration::from_millis(60));
    let started = tokio::time::Instant::now();
    wait.run().await.unwrap();
    assert!(started.elapsed() < Duration::from_millis(200));
}

#[tokio::test]
async fn a_request_whose_change_rolled_back_reserves_nothing() {
    let (hub, g) = fixture_limits(&["pairPerMinute=1"]).await;
    let (_, home, a, b) = two_agents(&hub, &g).await;
    let host = home.host.clone();
    let (ra, rb) = (a.clone(), b.clone());
    let rolled = home
        .engine
        .sql()
        .transaction(Box::pin(async move {
            let host: &dyn scp_objectives::engine::ObjHost = host.as_ref();
            host.request(wake(&ra, &rb)).await?;
            Err(scp_core::protocol::RelayError::new(
                scp_core::protocol::ErrorCode::Unavailable,
                "rolled back",
            ))
        }))
        .await;
    assert!(rolled.is_err());
    let host: &dyn scp_objectives::engine::ObjHost = home.host.as_ref();
    host.request(wake(&a, &b)).await.unwrap();
}

/// Runs a test on a runtime whose thread has the stack the relay gives its own: a side chat runs a deep tree of futures.
fn deep(test: impl std::future::Future<Output = ()> + Send + 'static) {
    std::thread::Builder::new()
        .stack_size(16 << 20)
        .spawn(move || {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap()
                .block_on(test)
        })
        .unwrap()
        .join()
        .unwrap();
}

#[test]
fn a_watcher_sees_a_human_chat_turn_only_once_it_was_sent() {
    deep(a_watcher_sees_a_human_chat_turn());
}

async fn a_watcher_sees_a_human_chat_turn() {
    let (hub, g) = fixture_limits(&["pairPerMinute=1"]).await;
    let a = account(&hub, &g).await;
    let (laptop, lid, mut rx) = objectives_bridge(&hub, &g, "laptop", true).await;
    let owner = member("member", Role::Owner, false);
    call(
        &hub,
        &a,
        &owner,
        "obj_space_create",
        json!({"slug":"scp","key":"SCP"}),
    )
    .await
    .unwrap();
    call(
        &hub,
        &a,
        &owner,
        "obj_space_member",
        json!({"space":"scp","principal":"acme/laptop/impl","role":"member"}),
    )
    .await
    .unwrap();
    let item = call(
        &hub,
        &a,
        &owner,
        "obj_create",
        json!({"space":"acme/scp","kind":"issue","title":"decide","agent":"acme/laptop/impl"}),
    )
    .await
    .unwrap();
    let chat = call(
        &hub,
        &a,
        &owner,
        "obj_chat_start",
        json!({"item":item["id"]}),
    )
    .await
    .unwrap();
    let mut token = None;
    while let Ok(text) = rx.try_recv() {
        for line in text.lines() {
            let v: Value = serde_json::from_str(line).unwrap_or(Value::Null);
            if v["method"] == "obj_chat" {
                token = v["params"]["token"].as_str().map(str::to_owned);
            }
        }
    }
    let token = token.expect("the bridge was told to start the chat");
    let endpoint = chat["endpoint"].as_str().unwrap_or_default().to_owned();
    let mirror = hub
        .call(
            &laptop,
            &lid,
            request(
                31,
                "mirror",
                json!({"endpoints":[{"address":format!("local/{endpoint}"),"kind":"agent","harness":"codex","presence":"online","parent_ep":null,"depth":0}]}),
            ),
            false,
        )
        .await;
    assert!(mirror.get("error").is_none(), "{mirror}");
    let ready = hub
        .call(
            &laptop,
            &lid,
            request(
                30,
                "obj_forward",
                json!({"from":endpoint,"method":"obj_chat_state","params":{"chat":chat["id"],"state":"ready","token":token}}),
            ),
            false,
        )
        .await;
    assert!(ready.get("error").is_none(), "{ready}");
    let mut frames = laptop.lock().await.dashboard.subscribe();
    let turns = |frames: &mut tokio::sync::broadcast::Receiver<Value>| {
        let mut out = Vec::new();
        while let Ok(frame) = frames.try_recv() {
            if frame["type"] == "obj_chat" && frame["message"]["from"] == "human" {
                out.push(frame["message"]["text"].clone());
            }
        }
        out
    };
    let sent = call(
        &hub,
        &a,
        &owner,
        "obj_chat_send",
        json!({"chat":chat["id"],"text":"first"}),
    )
    .await;
    assert!(sent.is_ok(), "{sent:?}");
    assert_eq!(turns(&mut frames), vec![json!("first")]);
    let refused = call(
        &hub,
        &a,
        &owner,
        "obj_chat_send",
        json!({"chat":chat["id"],"text":"second"}),
    )
    .await;
    assert_eq!(refused.unwrap_err(), "rate_limited");
    assert!(turns(&mut frames).is_empty());
    let history = call(
        &hub,
        &a,
        &owner,
        "obj_chat_messages",
        json!({"chat":chat["id"]}),
    )
    .await
    .unwrap();
    let texts: Vec<_> = history["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|m| m["from"] == "human")
        .map(|m| m["text"].clone())
        .collect();
    assert_eq!(texts, vec![json!("first")]);
}
