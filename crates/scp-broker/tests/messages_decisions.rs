mod messages_support;

use messages_support::{TestCore, params};
use scp_broker::core::now_ms;
use scp_broker::messages::Origin;
use scp_broker::proto::RpcError;
use scp_broker::store::{SqlValue, Storage};
use scp_core::protocol::ErrorCode;
use serde_json::{Value, json};

async fn decide(test: &mut TestCore) -> String {
    let mut send = params(
        json!({"to": "local/", "kind": "request", "ttl_s": 2_592_000, "decision": {"title": "Pick", "options": [{"id": "x", "label": "X"}]}}),
    );
    test.core
        .decided("sender", &mut send)
        .await
        .expect("decided");
    let sent = test
        .core
        .send_message("sender", &send, Origin::default())
        .await
        .expect("send");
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
    let mut send =
        params(json!({"to": "local/sender", "kind": "reply", "reply_to": id, "choice": "x"}));
    test.core.decided(&from, &mut send).await?;
    let origin = Origin {
        tty: Some(true),
        ..Origin::default()
    };
    test.core.send_message(&from, &send, origin).await
}

fn code(result: Result<Value, RpcError>) -> Option<ErrorCode> {
    result.err().and_then(|e| e.data.map(|d| d.code))
}

#[tokio::test]
async fn a_decision_is_refused_not_found_at_expiry_and_once_purged() {
    let mut test = TestCore::new().await;
    let open = decide(&mut test).await;
    assert!(answer(&mut test, &open).await.is_ok());
    let due = decide(&mut test).await;
    test.store
        .all(
            "UPDATE messages SET expires_at = ? WHERE id = ?",
            &[SqlValue::Int(now_ms()), SqlValue::Text(due.clone())],
        )
        .await
        .expect("expire");
    assert_eq!(
        code(answer(&mut test, &due).await),
        Some(ErrorCode::NotFound)
    );
    let gone = decide(&mut test).await;
    test.store
        .all(
            "DELETE FROM messages WHERE id = ?",
            &[SqlValue::Text(gone.clone())],
        )
        .await
        .expect("purge");
    assert_eq!(
        code(answer(&mut test, &gone).await),
        Some(ErrorCode::NotFound)
    );
    test.close().await;
}

#[tokio::test]
async fn the_human_answers_an_open_decision_whose_delivery_the_sweep_dropped() {
    let mut test = TestCore::new().await;
    let id = decide(&mut test).await;
    test.store
        .all("DELETE FROM deliveries", &[])
        .await
        .expect("drop deliveries");
    let me = human(&test).await;
    let listed = test
        .core
        .decisions(&me, &params(json!({})))
        .await
        .expect("decisions");
    assert_eq!(listed["decisions"][0]["id"], id.as_str());
    assert!(listed["decisions"][0].get("seq").is_none());
    assert!(answer(&mut test, &id).await.is_ok());
    assert_eq!(
        test.core
            .decisions(&me, &params(json!({})))
            .await
            .expect("decisions"),
        json!({"decisions": [], "next": null})
    );
    assert_eq!(
        code(answer(&mut test, &id).await),
        Some(ErrorCode::InvalidParams)
    );
    test.close().await;
}
