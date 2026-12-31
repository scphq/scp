mod messages_support;

use messages_support::{TestCore, params};
use scp_broker::core::now_ms;
use scp_broker::messages::Origin;
use scp_broker::proto::RpcError;
use scp_broker::store::{SqlValue, Storage};
use scp_core::protocol::ErrorCode;
use serde_json::{Value, json};

/// a send as the broker's entry makes it: `decided` first, then storage with what it checked
async fn send(test: &mut TestCore, from: &str, value: Value) -> Result<Value, RpcError> {
    let mut send = params(value);
    let decided = test.core.decided(from, &mut send).await?;
    let human = test.core.human_id().await?.as_deref() == Some(from);
    let origin = Origin {
        tty: human.then_some(true),
        ..Origin::default()
    };
    test.core
        .send_message(from, &send, decided.onto(origin))
        .await
}

async fn decide(test: &mut TestCore) -> String {
    let asked = json!({"to": "local/", "kind": "request", "ttl_s": 2_592_000, "decision": {"title": "Pick", "options": [{"id": "x", "label": "X"}]}});
    let sent = send(test, "sender", asked).await.expect("send");
    sent["id"].as_str().expect("id").to_owned()
}

async fn human(test: &TestCore) -> String {
    test.core
        .human_id()
        .await
        .expect("human")
        .expect("a human row")
}

async fn answer(test: &mut TestCore, id: &str) -> Result<Value, RpcError> {
    let from = human(test).await;
    let reply = json!({"to": "local/sender", "kind": "reply", "reply_to": id, "choice": "x"});
    send(test, &from, reply).await
}

async fn sql(test: &TestCore, query: &str, args: &[SqlValue]) -> Vec<Value> {
    test.store
        .all(query, args)
        .await
        .expect("query")
        .into_iter()
        .map(|row| {
            Value::Object(
                row.into_iter()
                    .map(|(k, v)| {
                        let v = match v {
                            SqlValue::Null => Value::Null,
                            SqlValue::Int(n) => json!(n),
                            SqlValue::Real(n) => json!(n),
                            SqlValue::Text(t) => json!(t),
                        };
                        (k, v)
                    })
                    .collect(),
            )
        })
        .collect()
}

fn text(id: &str) -> SqlValue {
    SqlValue::Text(id.into())
}

fn code(result: Result<Value, RpcError>) -> Option<ErrorCode> {
    result.err().and_then(|e| e.data.map(|d| d.code))
}

async fn hello(test: &mut TestCore, value: Value) -> (u64, Value) {
    let conn = test.core.state.connect();
    let mut hello = params(value);
    hello.insert("protocol".into(), json!("scp/1"));
    let result = test
        .core
        .dispatch(conn, "hello", &hello)
        .await
        .expect("hello");
    (conn, result)
}

async fn call(
    test: &mut TestCore,
    conn: u64,
    method: &str,
    value: Value,
) -> Result<Value, RpcError> {
    test.core.dispatch(conn, method, &params(value)).await
}

/// a mirrored agent of machine `lap`, as the bridge keeps one
async fn mirror(test: &TestCore) {
    sql(test, "INSERT INTO endpoints (id,handle,kind,remote,created_at,last_seen,connections,depth,tree) VALUES ('mirror','lap-bob','agent','lap/bob',0,0,0,0,'mirror')", &[]).await;
}

async fn open(test: &TestCore) -> Vec<Value> {
    let me = human(test).await;
    test.core
        .decisions(&me, &params(json!({})))
        .await
        .expect("decisions")["decisions"]
        .as_array()
        .expect("list")
        .iter()
        .map(|d| d["id"].clone())
        .collect()
}

// the exact millisecond of expiry is pinned by the TypeScript engine's test, whose clock is injected
#[tokio::test]
async fn a_decision_is_answered_an_hour_before_its_expiry_and_refused_an_hour_after_and_once_purged()
 {
    let mut test = TestCore::new().await;
    let before = decide(&mut test).await;
    let soon = now_ms() + 3_600_000;
    sql(
        &test,
        "UPDATE messages SET expires_at = ? WHERE id = ?",
        &[SqlValue::Int(soon), text(&before)],
    )
    .await;
    assert!(answer(&mut test, &before).await.is_ok());
    let due = decide(&mut test).await;
    sql(
        &test,
        "UPDATE messages SET expires_at = ? WHERE id = ?",
        &[SqlValue::Int(now_ms() - 3_600_000), text(&due)],
    )
    .await;
    assert_eq!(
        code(answer(&mut test, &due).await),
        Some(ErrorCode::NotFound)
    );
    let gone = decide(&mut test).await;
    let long_ago = now_ms() - 8 * 86_400_000;
    sql(
        &test,
        "UPDATE messages SET expires_at = ? WHERE id = ?",
        &[SqlValue::Int(long_ago), text(&gone)],
    )
    .await;
    sql(
        &test,
        "UPDATE deliveries SET expires_at = ? WHERE message_id = ?",
        &[SqlValue::Int(long_ago), text(&gone)],
    )
    .await;
    test.core.sweep().await.expect("sweep");
    assert!(
        sql(
            &test,
            "SELECT id FROM messages WHERE id = ?",
            &[text(&gone)]
        )
        .await
        .is_empty()
    );
    assert_eq!(
        code(answer(&mut test, &gone).await),
        Some(ErrorCode::NotFound)
    );
    test.close().await;
}

#[tokio::test]
async fn the_human_answers_an_open_decision_whose_delivery_was_swept_past_a_full_inbox() {
    let mut test = TestCore::new().await;
    let id = decide(&mut test).await;
    sql(&test, "DELETE FROM deliveries", &[]).await;
    assert_eq!(open(&test).await, vec![json!(id)]);
    for _ in 0..1000 {
        sql(
            &test,
            "INSERT INTO deliveries (message_id, endpoint, expires_at) VALUES ('filler', 'sender', ?)",
            &[SqlValue::Int(now_ms() + 86_400_000)],
        )
        .await;
    }
    assert!(answer(&mut test, &id).await.is_ok());
    assert!(open(&test).await.is_empty());
    sql(
        &test,
        "DELETE FROM deliveries WHERE message_id = 'filler'",
        &[],
    )
    .await;
    assert_eq!(
        code(answer(&mut test, &id).await),
        Some(ErrorCode::InvalidParams)
    );
    test.close().await;
}

#[tokio::test]
async fn a_reply_to_a_decision_comes_from_its_human_to_its_local_sender_alone_checked_at_the_entry()
{
    let mut test = TestCore::new().await;
    mirror(&test).await;
    let id = decide(&mut test).await;
    let me = human(&test).await;
    let entry = |to: Value| json!({"to": to, "kind": "reply", "reply_to": id, "body": "elsewhere"});
    for (from, to, refused) in [
        (
            me.as_str(),
            json!("local/recipient"),
            ErrorCode::InvalidParams,
        ),
        (
            me.as_str(),
            json!(["local/sender", "local/recipient"]),
            ErrorCode::InvalidParams,
        ),
        (me.as_str(), json!("lap/bob"), ErrorCode::InvalidParams),
        ("sender", json!("local/sender"), ErrorCode::InvalidParams),
        ("sender", json!("local/"), ErrorCode::InvalidParams),
        ("recipient", json!("local/sender"), ErrorCode::NotFound),
    ] {
        let checked = test
            .core
            .decided(from, &mut params(entry(to.clone())))
            .await;
        assert_eq!(
            code(checked.map(|_| json!(null))),
            Some(refused),
            "{from} to {to}"
        );
    }
    assert_eq!(open(&test).await, vec![json!(id)]);
    let waited = test
        .core
        .ask_wait("sender", &params(json!({"id": id})))
        .await
        .expect("ask_wait");
    assert!(waited.get("reply").is_none());
    sql(
        &test,
        "UPDATE messages SET expires_at = ? WHERE id = ?",
        &[SqlValue::Int(now_ms() - 3_600_000), text(&id)],
    )
    .await;
    let late = json!({"to": "local/sender", "kind": "reply", "reply_to": id, "body": "late"});
    assert_eq!(
        test.core
            .decided(&me, &mut params(late))
            .await
            .err()
            .and_then(|e| e.data.map(|d| d.code)),
        Some(ErrorCode::NotFound)
    );
    test.close().await;
}

#[tokio::test]
async fn a_choice_checked_before_the_askers_handle_moved_is_refused() {
    let mut test = TestCore::new().await;
    let id = decide(&mut test).await;
    let me = human(&test).await;
    let mut reply =
        params(json!({"to": "local/sender", "kind": "reply", "reply_to": id, "choice": "x"}));
    let decided = test.core.decided(&me, &mut reply).await.expect("decided");
    sql(
        &test,
        "UPDATE endpoints SET handle = 'sender-old' WHERE id = 'sender'",
        &[],
    )
    .await;
    sql(&test, "INSERT INTO endpoints (id,handle,kind,created_at,last_seen,connections,depth,tree) VALUES ('usurper','sender','agent',0,0,1,0,'usurper')", &[]).await;
    let origin = Origin {
        tty: Some(true),
        ..Origin::default()
    };
    let stored = test
        .core
        .send_message(&me, &reply, decided.onto(origin))
        .await;
    assert_eq!(code(stored), Some(ErrorCode::InvalidParams));
    assert_eq!(open(&test).await, vec![json!(id)]);
    test.close().await;
}

#[tokio::test]
async fn a_takeover_re_homes_every_unexpired_decision_of_the_asker_and_nothing_else() {
    let mut test = TestCore::new().await;
    let id = decide(&mut test).await;
    let answered = decide(&mut test).await;
    let reply = answer(&mut test, &answered).await.expect("answer");
    let expired = decide(&mut test).await;
    sql(
        &test,
        "UPDATE messages SET expires_at = ? WHERE id = ?",
        &[SqlValue::Int(now_ms() - 3_600_000), text(&expired)],
    )
    .await;
    let plain = json!({"to": "local/", "kind": "request", "body": "a plain question"});
    let plain = send(&mut test, "sender", plain).await.expect("plain")["id"].clone();
    let others = json!({"to": "local/", "kind": "request", "decision": {"title": "Theirs", "options": [{"id": "x", "label": "X"}]}});
    let others = send(&mut test, "recipient", others).await.expect("others")["id"].clone();
    let row = test
        .core
        .by_id("outsider")
        .await
        .expect("row")
        .expect("outsider");
    let held = test
        .core
        .by_id("sender")
        .await
        .expect("row")
        .expect("sender");
    test.core
        .take_over(&row, &held, "human")
        .await
        .expect("take over");
    let mut from = Vec::new();
    for message in [
        json!(id),
        json!(answered),
        json!(expired),
        plain,
        others.clone(),
    ] {
        let message = message.as_str().expect("id").to_owned();
        from.push(
            sql(
                &test,
                "SELECT from_ep FROM messages WHERE id = ?",
                &[text(&message)],
            )
            .await[0]["from_ep"]
                .clone(),
        );
    }
    assert_eq!(
        from,
        [
            json!("outsider"),
            json!("outsider"),
            json!("sender"),
            json!("sender"),
            json!("recipient")
        ]
    );
    let waited = test
        .core
        .ask_wait("outsider", &params(json!({"id": answered})))
        .await
        .expect("ask_wait");
    assert_eq!(waited["reply"]["id"], reply["id"]);
    let me = human(&test).await;
    let late = json!({"to": "local/outsider", "kind": "reply", "reply_to": id, "choice": "x"});
    let late = send(&mut test, &me, late)
        .await
        .expect("answer after the takeover");
    assert_eq!(open(&test).await, vec![others]);
    let waited = test
        .core
        .ask_wait("outsider", &params(json!({"id": id})))
        .await
        .expect("ask_wait");
    assert_eq!(waited["reply"]["id"], late["id"]);
    test.close().await;
}

#[tokio::test]
async fn a_rename_refuses_a_mirrored_endpoint_as_the_survivor_of_a_takeover() {
    let mut test = TestCore::new().await;
    mirror(&test).await;
    let id = decide(&mut test).await;
    sql(
        &test,
        "UPDATE endpoints SET connections = 0 WHERE id = 'sender'",
        &[],
    )
    .await;
    let (terminal, _) = hello(&mut test, json!({"human": true, "tty": true})).await;
    let renamed = call(
        &mut test,
        terminal,
        "rename",
        json!({"endpoint": "lap/bob", "handle": "sender", "take_over": true}),
    )
    .await;
    assert_eq!(code(renamed), Some(ErrorCode::InvalidParams));
    assert_eq!(
        sql(
            &test,
            "SELECT from_ep FROM messages WHERE id = ?",
            &[text(&id)]
        )
        .await,
        vec![json!({"from_ep": "sender"})]
    );
    test.close().await;
}

#[tokio::test]
async fn an_open_decision_ends_with_the_incarnation_that_asked_it() {
    for by_grant in [false, true] {
        let mut test = TestCore::new().await;
        let (lead, _) = hello(&mut test, json!({"claim": {"handle": "lead", "harness": "codex", "process": "pid:2:t", "lineage": ["pid:2:t"]}})).await;
        let (terminal, _) = hello(&mut test, json!({"human": true, "tty": true})).await;
        let claim = |pid: u32| json!({"claim": {"handle": "wa", "harness": "codex", "process": format!("pid:{pid}:t"), "lineage": [format!("pid:{pid}:t")], "cwd": "/w"}});
        let mut first = claim(4);
        let mut second = claim(14);
        if by_grant {
            for claim in [&mut first, &mut second] {
                let grant = call(
                    &mut test,
                    lead,
                    "grant",
                    json!({"name": "wa", "scope": "parent"}),
                )
                .await
                .expect("grant");
                claim["claim"]["grant"] = grant["token"].clone();
            }
        }
        let (asker, asked) = hello(&mut test, first).await;
        let decision = json!({"to": "local/", "decision": {"title": "Delete it?", "options": [{"id": "yes", "label": "Delete it"}]}, "wait_s": 0});
        let decision = call(&mut test, asker, "ask", decision).await.expect("ask")["id"].clone();
        test.core.disconnect(asker).await;
        sql(
            &test,
            "UPDATE endpoints SET last_seen = ? WHERE handle = 'wa'",
            &[SqlValue::Int(now_ms() - 3 * 3_600_000)],
        )
        .await;
        let (holder, held) = hello(&mut test, second).await;
        assert_eq!(
            held["endpoint"]["id"], asked["endpoint"]["id"],
            "by grant {by_grant}"
        );
        assert!(open(&test).await.is_empty(), "by grant {by_grant}");
        let reply =
            json!({"to": "local/wa", "kind": "reply", "reply_to": decision, "choice": "yes"});
        assert_eq!(
            code(call(&mut test, terminal, "send", reply).await),
            Some(ErrorCode::InvalidParams)
        );
        let inbox = call(&mut test, holder, "inbox", json!({}))
            .await
            .expect("inbox");
        assert!(
            inbox["messages"]
                .as_array()
                .expect("messages")
                .iter()
                .all(|m| m["kind"] != "reply")
        );
        let waited = call(
            &mut test,
            holder,
            "ask_wait",
            json!({"id": decision, "wait_s": 0}),
        )
        .await;
        assert!(
            waited.map_or(true, |w| w.get("reply").is_none()),
            "by grant {by_grant}"
        );
        test.close().await;
    }
}

#[tokio::test]
async fn storage_takes_a_decision_or_choice_only_from_decided() {
    let mut test = TestCore::new().await;
    let id = decide(&mut test).await;
    let raw = json!({"to": "local/", "kind": "request", "body": "plain", "decision": {"title": "Pick", "options": [{"id": "x", "label": "X"}]}, "choice": "x"});
    let sent = test
        .core
        .send_message("sender", &params(raw), Origin::default())
        .await
        .expect("send");
    assert_eq!(
        sql(
            &test,
            "SELECT decision, choice FROM messages WHERE id = ?",
            &[text(sent["id"].as_str().expect("id"))]
        )
        .await,
        vec![json!({"decision": null, "choice": null})]
    );
    assert_eq!(open(&test).await, vec![json!(id)]);
    test.close().await;
}

#[tokio::test]
async fn a_send_with_a_decision_or_choice_is_refused_when_any_of_its_strings_holds_nul() {
    let mut test = TestCore::new().await;
    let id = decide(&mut test).await;
    let me = human(&test).await;
    let decision = json!({"title": "T", "options": [{"id": "x", "label": "X"}]});
    for extra in [
        json!({"decision": {"title": "a\u{0}b", "options": [{"id": "x", "label": "X"}]}}),
        json!({"decision": decision, "thread": "t\u{0}"}),
        json!({"decision": decision, "client_id": "c\u{0}"}),
        json!({"decision": decision, "mime": "x\u{0}"}),
    ] {
        let mut asked = params(json!({"to": "local/", "kind": "request"}));
        asked.extend(params(extra.clone()));
        let refused = test.core.decided("sender", &mut asked).await;
        assert_eq!(
            code(refused.map(|_| json!(null))),
            Some(ErrorCode::InvalidParams),
            "{extra}"
        );
    }
    for extra in [json!({"body": "a\u{0}"}), json!({"thread": "t\u{0}"})] {
        let mut reply =
            params(json!({"to": "local/sender", "kind": "reply", "reply_to": id, "choice": "x"}));
        reply.extend(params(extra));
        assert_eq!(
            code(
                test.core
                    .decided(&me, &mut reply)
                    .await
                    .map(|_| json!(null))
            ),
            Some(ErrorCode::InvalidParams)
        );
    }
    test.close().await;
}

#[tokio::test]
async fn a_stored_decision_counts_only_as_an_object_with_a_string_title_and_an_options_array() {
    for stored in [
        "{}",
        "not json",
        r#"{"title":1,"options":[]}"#,
        r#"{"title":"t","options":{}}"#,
    ] {
        let mut test = TestCore::new().await;
        let id = decide(&mut test).await;
        sql(
            &test,
            "UPDATE messages SET decision = ? WHERE id = ?",
            &[text(stored), text(&id)],
        )
        .await;
        let (terminal, _) = hello(&mut test, json!({"human": true, "tty": true})).await;
        assert!(open(&test).await.is_empty(), "{stored}");
        let shown = call(&mut test, terminal, "message", json!({"id": id}))
            .await
            .expect("message");
        assert!(shown["message"].get("decision").is_none(), "{stored}");
        assert_eq!(
            code(answer(&mut test, &id).await),
            Some(ErrorCode::InvalidParams),
            "{stored}"
        );
        let plain = json!({"to": "local/sender", "kind": "reply", "reply_to": id, "body": "plain"});
        assert!(
            call(&mut test, terminal, "send", plain).await.is_ok(),
            "{stored}"
        );
        test.close().await;
    }
}

#[tokio::test]
async fn each_string_of_a_decision_or_choice_is_scanned_on_its_own_and_their_joined_body_is_not() {
    let mut test = TestCore::new().await;
    let named = json!({"to": "local/", "kind": "request", "decision": {"type": "bearer", "title": "Token type: opaque or bearer", "context": "packages/core/src/core.ts sends it", "options": [{"id": "secret", "label": "release-2026.12.13-build.4411"}, {"id": "b", "label": "Use Bearer"}]}});
    let sent = send(&mut test, "sender", named).await.expect("send");
    let id = sent["id"].as_str().expect("id").to_owned();
    let me = human(&test).await;
    let leaked = json!({"to": "local/sender", "kind": "reply", "reply_to": id, "choice": "b", "body": format!("sk-ant-{}", "x".repeat(30))});
    assert_eq!(
        code(send(&mut test, &me, leaked).await),
        Some(ErrorCode::SecretRefused)
    );
    let reply = json!({"to": "local/sender", "kind": "reply", "reply_to": id, "choice": "b", "body": "definitely-go-with-this"});
    let answered = send(&mut test, &me, reply).await.expect("answer");
    assert_eq!(
        sql(
            &test,
            "SELECT body FROM messages WHERE id = ?",
            &[text(answered["id"].as_str().expect("id"))]
        )
        .await,
        vec![json!({"body": "[b] Use Bearer\n\ndefinitely-go-with-this"})]
    );
    test.close().await;
}
