use super::*;

async fn hello_bridge(
    hub: &Hub,
    g: &Grant,
    machine: &str,
) -> (Value, watch::Receiver<Option<Closure>>) {
    let account = hub.account(g).await;
    let id = crate::random("socket_");
    let (texts, _rx) = mpsc::channel(1024);
    let (close, closing) = watch::channel(None);
    account.lock().await.connections.insert(
        id.clone(),
        Connection {
            grant: Some(g.clone()),
            socket: Some(SocketHandle { texts, close }),
            ..Connection::default()
        },
    );
    let answer = hub
        .call(
            &account,
            &id,
            request(
                1,
                "hello",
                json!({"protocol":"scp/1","bridge":true,"machine":machine}),
            ),
            false,
        )
        .await;
    (answer, closing)
}

#[tokio::test]
async fn a_bridge_past_the_handshake_cap_is_told_to_wait_and_closed_with_4012() {
    let (hub, g) = fixture_limits(&["bridgeHandshakes=2"]).await;
    let _a = bridge(&hub, &g, "box-a").await;
    let (account, second, _b) = bridge(&hub, &g, "box-b").await;

    let (refused, closing) = hello_bridge(&hub, &g, "box-c").await;
    assert_eq!(refused["error"]["data"]["code"], "unavailable", "{refused}");
    let closure = closing.borrow().clone().expect("closed");
    assert_eq!(closure.code, scp_core::rollout::ROLLOUT_CLOSE);
    let notice: Value = serde_json::from_str(&closure.notification.unwrap()).unwrap();
    assert_eq!(notice["method"], "rollout");
    assert_eq!(notice["params"]["id"], crate::instance());
    assert_eq!(notice["params"]["poll_s"], 5.0);
    assert!(notice["params"]["jitter_s"].as_f64().unwrap() >= 5.0);

    let (same, closing) = hello_bridge(&hub, &g, "box-a").await;
    assert!(same["error"].is_null(), "{same}");
    assert!(closing.borrow().is_none());

    let mirrored = hub
        .call(
            &account,
            &second,
            request(2, "mirror", json!({"endpoints":[], "full": true})),
            false,
        )
        .await;
    assert!(mirrored["error"].is_null(), "{mirrored}");
    let (admitted, closing) = hello_bridge(&hub, &g, "box-c").await;
    assert!(admitted["error"].is_null(), "{admitted}");
    assert!(closing.borrow().is_none());
}

#[tokio::test]
async fn an_uncapped_hub_admits_every_bridge() {
    let (hub, g) = fixture_limits(&["bridgeHandshakes=Infinity"]).await;
    for n in 0..12 {
        let (answer, closing) = hello_bridge(&hub, &g, &format!("box-{n}")).await;
        assert!(answer["error"].is_null(), "{answer}");
        assert!(closing.borrow().is_none());
    }
}

#[tokio::test]
async fn a_link_that_closed_or_went_stale_frees_its_slot() {
    let (hub, g) = fixture_limits(&["bridgeHandshakes=1"]).await;
    let (account, first, _a) = bridge(&hub, &g, "box-a").await;
    let (refused, _) = hello_bridge(&hub, &g, "box-b").await;
    assert_eq!(refused["error"]["data"]["code"], "unavailable");
    account.lock().await.closed(&first, false).await;
    let (admitted, _) = hello_bridge(&hub, &g, "box-b").await;
    assert!(admitted["error"].is_null(), "{admitted}");
    for (_, at) in account.lock().await.handshakes.values_mut() {
        *at -= 60_000;
    }
    let (fresh, _) = hello_bridge(&hub, &g, "box-c").await;
    assert!(fresh["error"].is_null(), "{fresh}");
}
