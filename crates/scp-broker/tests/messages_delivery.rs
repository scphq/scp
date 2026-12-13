mod messages_support;

use messages_support::{TestCore, params};
use scp_core::protocol::ErrorCode;
use serde_json::json;

#[tokio::test]
async fn inbox_keeps_deliveries_unread_until_ack() {
    let mut test = TestCore::new().await;
    let sent = test
        .core
        .send_message(
            "sender",
            &params(json!({"to":"local/recipient","body":"line\n\u{0} text"})),
            scp_broker::messages::Origin::default(),
        )
        .await
        .expect("send");
    let first = test
        .core
        .inbox("recipient", &params(json!({})))
        .await
        .expect("inbox");
    assert_eq!(first["messages"][0]["body"]["text"], "line\n\u{0} text");
    assert_eq!(first["messages"][0]["thread"], sent["thread"]);
    assert_eq!(
        test.core
            .inbox("recipient", &params(json!({})))
            .await
            .expect("again"),
        first
    );
    assert_eq!(
        test.core
            .ack("outsider", &json!([first["next"]]))
            .await
            .expect("foreign ack"),
        json!({"acked":0})
    );
    assert_eq!(
        test.core
            .ack("recipient", &json!([first["next"], first["next"]]))
            .await
            .expect("ack"),
        json!({"acked":1})
    );
    assert_eq!(
        test.core
            .ack("recipient", &json!([first["next"]]))
            .await
            .expect("repeat ack"),
        json!({"acked":0})
    );
    assert!(
        test.core
            .inbox("recipient", &params(json!({})))
            .await
            .expect("empty")["messages"]
            .as_array()
            .expect("messages")
            .is_empty()
    );
    test.close().await;
}

#[tokio::test]
async fn thread_continuation_requires_membership_and_accepts_message_references() {
    let mut test = TestCore::new().await;
    let sent = test
        .core
        .send_message(
            "sender",
            &params(json!({"to":"recipient","body":"first","thread":"topic"})),
            scp_broker::messages::Origin::default(),
        )
        .await
        .expect("send");
    let id = sent["id"].as_str().expect("id");
    for reference in ["topic", id, &id[id.len() - 6..]] {
        assert_eq!(
            test.core
                .send_message(
                    "recipient",
                    &params(json!({"to":"sender","body":"continue","thread":reference})),
                    scp_broker::messages::Origin::default()
                )
                .await
                .expect("continue")["thread"],
            "topic"
        );
    }
    for reference in ["topic", "msg_missing"] {
        assert_eq!(
            test.core
                .send_message(
                    "outsider",
                    &params(json!({"to":"sender","body":"hidden","thread":reference})),
                    scp_broker::messages::Origin::default()
                )
                .await
                .expect_err("no access")
                .data
                .expect("data")
                .code,
            ErrorCode::NotFound
        );
    }
    test.close().await;
}

#[tokio::test]
async fn inbox_pages_deduplicated_recipients() {
    let mut test = TestCore::new().await;
    test.core.limits.0.insert("inboxPage".into(), Some(1));
    for body in ["one", "two"] {
        let sent = test
            .core
            .send_message(
                "sender",
                &params(json!({"to":["recipient","recipient"],"body":body})),
                scp_broker::messages::Origin::default(),
            )
            .await
            .expect("send");
        assert_eq!(sent["deliveries"].as_array().expect("deliveries").len(), 1);
    }
    let first = test
        .core
        .inbox("recipient", &params(json!({"limit":100})))
        .await
        .expect("page");
    assert_eq!(first["messages"].as_array().expect("messages").len(), 1);
    assert_eq!(first["messages"][0]["to"], "local/recipient");
    let second = test
        .core
        .inbox("recipient", &params(json!({"after":first["next"]})))
        .await
        .expect("next");
    assert_eq!(second["messages"][0]["body"]["text"], "two");
    assert!(test.core.ack("recipient", &json!([1.5])).await.is_err());
    test.close().await;
}

#[tokio::test]
async fn merge_unions_deliveries_and_threads() {
    use scp_broker::core::{integer, now_ms, text};
    use scp_broker::messages::Origin;
    use scp_broker::store::{SqlValue, Storage};
    let mut test = TestCore::new().await;
    let process = format!("pid:{}:surface", std::process::id());
    test.store.all("UPDATE endpoints SET harness = 'claude-code',process = ?,connections = 0 WHERE id IN ('sender','recipient')",&[SqlValue::Text(process.clone())]).await.expect("pair");
    test.store
        .all(
            "UPDATE endpoints SET token_hash = 'tool' WHERE id = 'sender'",
            &[],
        )
        .await
        .expect("tool");
    test.store
        .all(
            "UPDATE endpoints SET session = 'key',hook_seen = ?,named = 1 WHERE id = 'recipient'",
            &[SqlValue::Int(now_ms())],
        )
        .await
        .expect("hook");
    let retry = params(
        json!({"to":"outsider","body":"ask","thread":"sent","kind":"request","client_id":"repeat"}),
    );
    let sent = test
        .core
        .send_message("sender", &retry, Origin::default())
        .await
        .expect("sent");
    let received = test
        .core
        .send_message(
            "outsider",
            &params(json!({"to":"sender","thread":"read","body":"archived"})),
            Origin::default(),
        )
        .await
        .expect("received");
    let collision = params(json!({"to":"outsider","body":"canonical","client_id":"collision"}));
    let original = test
        .core
        .send_message("recipient", &collision, Origin::default())
        .await
        .expect("canonical");
    test.core
        .send_message(
            "sender",
            &params(json!({"to":"outsider","body":"other","client_id":"collision"})),
            Origin::default(),
        )
        .await
        .expect("other");
    for body in ["offered", "both", "read", "shown", "deferred", "settled"] {
        test.core
            .send_message(
                "outsider",
                &params(json!({"to":["sender","recipient"],"body":body})),
                Origin::default(),
            )
            .await
            .expect("fanout");
    }
    let seqs = test
        .store
        .all(
            "SELECT seq FROM deliveries WHERE endpoint = 'sender' ORDER BY seq",
            &[],
        )
        .await
        .expect("seqs");
    let held = integer(&seqs[1], "seq").expect("held");
    test.store
        .all(
            "UPDATE deliveries SET acked_at = 1 WHERE message_id = ? OR seq = ?",
            &[
                SqlValue::Text(received["id"].as_str().expect("id").into()),
                seqs[3]["seq"].clone(),
            ],
        )
        .await
        .expect("ack");
    test.store
        .all(
            "UPDATE deliveries SET injected_at = 2 WHERE seq = ?",
            &[seqs[4]["seq"].clone()],
        )
        .await
        .expect("shown");
    let offer = test
        .core
        .offer("sender", &params(json!({})))
        .await
        .expect("offer");
    test.store.all("UPDATE deliveries SET offered_hold = 'other',offered_until = ? WHERE endpoint = 'recipient' AND message_id != ?",&[
        SqlValue::Int(now_ms()+60_000),SqlValue::Text(offer["messages"][0]["id"].as_str().expect("id").into())
    ]).await.expect("second hold");
    test.store.all("UPDATE deliveries SET acked_at = 3,injected_at = 3,deferred_at = ?,deferred_ack = 1
        WHERE seq = ? OR (endpoint = 'recipient' AND message_id = (SELECT message_id FROM deliveries WHERE seq = ?))",
        &[SqlValue::Int(now_ms()),seqs[5]["seq"].clone(),seqs[6]["seq"].clone()]).await.expect("deferred");
    test.store
        .all(
            "UPDATE deliveries SET acked_at = 4 WHERE seq = ?",
            &[seqs[6]["seq"].clone()],
        )
        .await
        .expect("settled");
    for sql in [
        "INSERT INTO topics (id,name,owner,access,publish,retain,seq,created_at) VALUES
            ('solo','solo','sender','private','restricted',0,8,1),
            ('both','both','outsider','private','restricted',0,9,1)",
        "INSERT INTO topic_members (topic,endpoint,publish,added_by,at) VALUES
            ('solo','sender',1,'sender',1),('both','sender',1,'sender',2),('both','recipient',0,'outsider',3)",
        "INSERT INTO topic_subs (topic,endpoint,cursor,muted,at) VALUES
            ('solo','sender',7,1,1),('both','sender',9,0,2),('both','recipient',4,1,3)",
    ] {
        test.store.all(sql, &[]).await.expect("topics");
    }
    let hook = test.core.state.connect();
    test.core.dispatch(hook,"hello",&params(json!({"protocol":"scp/1","transient":true,"claim":{"harness":"claude-code","session":"key","process":process}}))).await.expect("merge");
    let topics = test
        .store
        .all(
            "SELECT t.owner,m.publish,m.added_by,m.at AS added,s.cursor,s.muted,s.at AS subscribed
             FROM topics t JOIN topic_members m ON m.topic = t.id
             JOIN topic_subs s ON s.topic = t.id AND s.endpoint = m.endpoint
             WHERE m.endpoint = 'recipient' ORDER BY t.id",
            &[],
        )
        .await
        .expect("merged topics");
    assert_eq!(topics.len(), 2);
    for (row, owner, publish, by, cursor, at) in [
        (&topics[0], "outsider", 0, "outsider", 4, 3),
        (&topics[1], "recipient", 1, "sender", 7, 1),
    ] {
        assert_eq!(text(row, "owner"), Some(owner));
        assert_eq!(integer(row, "publish"), Some(publish));
        assert_eq!(text(row, "added_by"), Some(by));
        assert_eq!(integer(row, "added"), Some(at));
        assert_eq!(integer(row, "cursor"), Some(cursor));
        assert_eq!(integer(row, "muted"), Some(1));
        assert_eq!(integer(row, "subscribed"), Some(at));
    }
    assert!(
        test.store
            .all(
                "SELECT topic FROM topic_members WHERE endpoint = 'sender'
                 UNION ALL SELECT topic FROM topic_subs WHERE endpoint = 'sender'",
                &[],
            )
            .await
            .expect("retired memberships")
            .is_empty()
    );
    let rows = test
        .store
        .all(
            "SELECT * FROM deliveries WHERE endpoint = 'recipient' ORDER BY seq",
            &[],
        )
        .await
        .expect("merged");
    assert_eq!(rows.len(), 7);
    assert_eq!(integer(&rows[1], "seq"), Some(held));
    assert_eq!(text(&rows[2], "offered_hold"), Some("other"));
    assert_eq!(integer(&rows[3], "acked_at"), Some(1));
    assert_eq!(integer(&rows[4], "injected_at"), Some(2));
    assert_eq!(integer(&rows[5], "deferred_ack"), Some(1));
    assert_eq!(integer(&rows[6], "deferred_ack"), None);
    assert_eq!(integer(&rows[6], "acked_at"), Some(4));
    assert!(
        rows[3..]
            .iter()
            .all(|row| text(row, "offered_hold").is_none())
    );
    assert_eq!(
        test.core
            .injected(
                "recipient",
                Some(&json!([held])),
                offer.get("hold"),
                None,
                false
            )
            .await
            .expect("old hold"),
        1
    );
    let page = test
        .core
        .inbox("recipient", &params(json!({})))
        .await
        .expect("inbox");
    assert_eq!(page["messages"].as_array().expect("messages").len(), 4);
    assert_eq!(page["messages"][0]["seq"], held);
    assert_eq!(
        test.core
            .send_message("recipient", &collision, Origin::default())
            .await
            .expect("collision")["id"],
        original["id"]
    );
    assert_eq!(
        test.core
            .send_message("recipient", &retry, Origin::default())
            .await
            .expect("retry")["id"],
        sent["id"]
    );
    assert_eq!(
        test.core
            .receipts("recipient", &params(json!({"id":sent["id"]})))
            .await
            .expect("receipt")["id"],
        sent["id"]
    );
    for thread in ["sent", "read"] {
        test.core
            .send_message(
                "recipient",
                &params(json!({"to":"outsider","thread":thread,"body":"continued"})),
                Origin::default(),
            )
            .await
            .expect("thread member");
    }
    test.core
        .send_message(
            "outsider",
            &params(json!({"to":"sender","reply_to":sent["id"],"kind":"reply","body":"answered"})),
            Origin::default(),
        )
        .await
        .expect("old request");
    let reply = test
        .core
        .ask_wait("recipient", &params(json!({"id":sent["id"]})))
        .await
        .expect("reply");
    assert_eq!(reply["reply"]["body"]["text"], "answered");
    test.close().await;
}
