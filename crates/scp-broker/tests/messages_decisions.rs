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

#[tokio::test]
async fn a_decision_is_answered_before_its_expiry_and_refused_at_it_and_once_purged() {
    let mut test = TestCore::new().await;
    let before = decide(&mut test).await;
    let soon = now_ms() + 60_000;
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
        &[SqlValue::Int(now_ms()), text(&due)],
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
async fn a_reply_to_a_decision_goes_to_its_sender_alone_and_only_the_human_settles_it() {
    let mut test = TestCore::new().await;
    let id = decide(&mut test).await;
    let me = human(&test).await;
    let wrong =
        json!({"to": "local/recipient", "kind": "reply", "reply_to": id, "body": "to another"});
    assert_eq!(
        code(send(&mut test, &me, wrong).await),
        Some(ErrorCode::InvalidParams)
    );
    let own =
        json!({"to": "local/sender", "kind": "reply", "reply_to": id, "body": "a note to itself"});
    assert!(send(&mut test, "sender", own).await.is_ok());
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
        &[SqlValue::Int(now_ms()), text(&id)],
    )
    .await;
    let late = json!({"to": "local/sender", "kind": "reply", "reply_to": id, "body": "late"});
    assert_eq!(
        code(send(&mut test, "sender", late).await),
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
async fn a_takeover_of_the_asker_moves_its_open_decision() {
    let mut test = TestCore::new().await;
    let id = decide(&mut test).await;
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
    assert_eq!(
        sql(
            &test,
            "SELECT from_ep FROM messages WHERE id = ?",
            &[text(&id)]
        )
        .await,
        vec![json!({"from_ep": "outsider"})]
    );
    test.close().await;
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
async fn a_decision_holding_nul_is_refused_and_an_id_naming_a_credential_kind_is_not() {
    let mut test = TestCore::new().await;
    let nul = json!({"to": "local/", "kind": "request", "decision": {"title": "a\u{0}b", "options": [{"id": "x", "label": "X"}]}});
    assert_eq!(
        code(send(&mut test, "sender", nul).await),
        Some(ErrorCode::InvalidParams)
    );
    let named = json!({"to": "local/", "kind": "request", "decision": {"type": "bearer", "title": "Internationalization", "options": [{"id": "secret", "label": "release-2026.12.13-build.4411"}]}});
    let sent = send(&mut test, "sender", named).await.expect("send");
    let id = sent["id"].as_str().expect("id").to_owned();
    let me = human(&test).await;
    let reply = json!({"to": "local/sender", "kind": "reply", "reply_to": id, "choice": "secret"});
    let answered = send(&mut test, &me, reply).await.expect("answer");
    assert_eq!(
        sql(
            &test,
            "SELECT body FROM messages WHERE id = ?",
            &[text(answered["id"].as_str().expect("id"))]
        )
        .await,
        vec![json!({"body": "[secret] release-2026.12.13-build.4411"})]
    );
    test.close().await;
}
