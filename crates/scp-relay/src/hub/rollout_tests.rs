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

type Client = WebSocketStream<tokio::io::DuplexStream>;

/// A socket the hub serves over a transport that holds 64 bytes.
async fn served_socket() -> (Arc<Hub>, Grant, Client, tokio::task::JoinHandle<()>) {
    use tokio_tungstenite::tungstenite::protocol::Role;
    let (hub, g) = fixture().await;
    let (near, far) = tokio::io::duplex(64);
    let served = WebSocketStream::from_raw_socket(near, Role::Server, None).await;
    let client = WebSocketStream::from_raw_socket(far, Role::Client, None).await;
    let request = crate::AuthRequest {
        method: axum::http::Method::GET,
        path: "/".into(),
        headers: axum::http::HeaderMap::new(),
        peer: "127.0.0.1:1".parse().unwrap(),
        tls_client_cert_der: None,
    };
    let serving = tokio::spawn(hub.clone().websocket(
        g.clone(),
        served,
        262_144,
        300_000,
        crate::AuthChain(Vec::new()),
        request,
    ));
    (hub, g, client, serving)
}

/// A socket whose writer holds the answer to request 1, which the transport does not take whole, with the answers to requests 2
/// to 8 waiting in its queue.
async fn socket_with_queued_answers() -> (Arc<Hub>, Grant, Client, tokio::task::JoinHandle<()>) {
    use futures_util::SinkExt;
    let (hub, g, mut client, serving) = served_socket().await;
    for id in 1..=8 {
        let frame = json!({"jsonrpc":"2.0","id":id,"method":"whoami","params":{}});
        client
            .send(Message::Text(frame.to_string().into()))
            .await
            .unwrap();
    }
    let account = hub.account(&g).await;
    let mut queued = 0;
    for _ in 0..150 {
        queued = account
            .lock()
            .await
            .connections
            .values()
            .filter_map(|c| c.socket.as_ref())
            .map(|socket| socket.texts.max_capacity() - socket.texts.capacity())
            .sum::<usize>();
        if queued == 7 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(queued, 7);
    (hub, g, client, serving)
}

/// What the client reads until the socket ends: the ids answered, the rollout notices, and the close code.
async fn read_out(
    client: &mut Client,
    serving: tokio::task::JoinHandle<()>,
) -> (Vec<u64>, usize, Option<u16>) {
    use futures_util::StreamExt;
    let (mut answered, mut notices, mut code) = (Vec::new(), 0, None);
    while let Some(Ok(message)) = client.next().await {
        match message {
            Message::Text(text) => {
                let frame: Value = serde_json::from_str(&text).unwrap();
                if frame["method"] == "rollout" {
                    notices += 1;
                } else {
                    assert_eq!(notices, 0, "an answer after the notice: {frame}");
                    answered.push(frame["id"].as_u64().unwrap());
                }
            }
            Message::Close(frame) => code = frame.map(|frame| u16::from(frame.code)),
            _ => {}
        }
    }
    tokio::time::timeout(Duration::from_secs(5), serving)
        .await
        .expect("the socket task ended")
        .unwrap();
    (answered, notices, code)
}

#[tokio::test]
async fn a_stopping_hub_sends_a_socket_its_queued_frames_before_the_rollout_notice() {
    let (hub, _g, mut client, serving) = socket_with_queued_answers().await;
    hub.shutdown();
    let (answered, notices, code) = read_out(&mut client, serving).await;
    assert_eq!(answered, (1..=8).collect::<Vec<u64>>());
    assert_eq!(notices, 1);
    assert_eq!(code, Some(scp_core::rollout::ROLLOUT_CLOSE));
}

#[tokio::test]
async fn a_stopping_hub_sends_nothing_more_to_a_socket_it_already_closed() {
    let (hub, g, mut client, serving) = socket_with_queued_answers().await;
    for connection in hub.account(&g).await.lock().await.connections.values() {
        if let Some(socket) = &connection.socket {
            socket.close(4001, "the token grant expired, reconnect");
        }
    }
    hub.shutdown();
    let (answered, notices, code) = read_out(&mut client, serving).await;
    assert_eq!(answered, vec![1]);
    assert_eq!(notices, 0);
    assert_eq!(code, Some(4001));
}

#[tokio::test]
async fn a_stopping_hub_still_closes_a_socket_that_took_no_frame_in_the_flush_window() {
    let (hub, _g, mut client, serving) = socket_with_queued_answers().await;
    hub.shutdown();
    tokio::time::sleep(Duration::from_millis(2500)).await;
    let (_answered, notices, code) = read_out(&mut client, serving).await;
    assert_eq!(notices, 1);
    assert_eq!(code, Some(scp_core::rollout::ROLLOUT_CLOSE));
}

/// The hub's handle on the one socket it serves.
async fn handle_of(hub: &Hub, g: &Grant) -> SocketHandle {
    let account = hub.account(g).await;
    for _ in 0..150 {
        let socket = account
            .lock()
            .await
            .connections
            .values()
            .find_map(|c| c.socket.clone());
        if let Some(socket) = socket {
            return socket;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("the hub serves no socket");
}

/// What a socket reads that stalls on the first frame of a batch of five, with a sixth frame queued behind the batch: the hub
/// shuts down `shutdown_ms` after its writer took the batch, and the socket reads again `read_ms` after that.
async fn stalled_batch(shutdown_ms: u64, read_ms: u64) -> (Vec<u64>, usize, Option<u16>) {
    let (hub, g, mut client, serving) = served_socket().await;
    let socket = handle_of(&hub, &g).await;
    let answer = |id: u64| json!({"jsonrpc":"2.0","id":id,"result":"x".repeat(200)}).to_string();
    assert!(socket.send_many((1..=5).map(answer).collect()));
    assert!(socket.send(answer(6)));
    let mut queued = 2;
    for _ in 0..150 {
        queued = socket.texts.max_capacity() - socket.texts.capacity();
        if queued == 1 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(queued, 1);
    tokio::time::sleep(Duration::from_millis(shutdown_ms)).await;
    hub.shutdown();
    tokio::time::sleep(Duration::from_millis(read_ms)).await;
    read_out(&mut client, serving).await
}

#[tokio::test]
async fn a_stopping_hub_sends_no_frame_past_a_batch_it_cut() {
    let (answered, notices, code) = stalled_batch(300, 2200).await;
    assert_eq!(answered, vec![1]);
    assert_eq!(notices, 1);
    assert_eq!(code, Some(scp_core::rollout::ROLLOUT_CLOSE));
}

#[tokio::test]
async fn a_stopping_hub_keeps_the_notices_deadline_for_a_socket_it_cut_early() {
    let (answered, notices, code) = stalled_batch(1100, 3100).await;
    assert_eq!(answered, vec![1]);
    assert_eq!(notices, 1);
    assert_eq!(code, Some(scp_core::rollout::ROLLOUT_CLOSE));
}

#[tokio::test]
async fn a_stopping_hub_cuts_a_batch_its_socket_takes_too_slowly() {
    use futures_util::StreamExt;
    let (hub, g, mut client, serving) = served_socket().await;
    let socket = handle_of(&hub, &g).await;
    assert!(socket.send_many(vec!["x".repeat(200); 5]));
    tokio::time::sleep(Duration::from_millis(50)).await;
    hub.shutdown();
    let reading = tokio::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_millis(1200)).await;
            if !matches!(client.next().await, Some(Ok(_))) {
                break;
            }
        }
    });
    tokio::time::timeout(Duration::from_secs(5), serving)
        .await
        .expect("the socket task ended inside the time the process waits for it")
        .unwrap();
    reading.abort();
}

#[test]
fn a_send_on_a_stopping_hub_ends_with_its_window() {
    let now = tokio::time::Instant::now();
    assert_eq!(send_limit(None, Duration::ZERO, now), FRAME_SEND);
    let until = now + Duration::from_millis(500);
    let half = Duration::from_millis(500);
    assert_eq!(send_limit(Some(until), Duration::ZERO, now), half);
    assert_eq!(send_limit(Some(until), SHUTDOWN_CLOSE, now), FRAME_SEND);
    let late = until + Duration::from_millis(1500);
    assert_eq!(
        send_limit(Some(until), Duration::ZERO, late),
        Duration::ZERO
    );
    assert_eq!(send_limit(Some(until), SHUTDOWN_CLOSE, late), half);
    assert_eq!(
        send_limit(Some(until), SHUTDOWN_CLOSE, until + SHUTDOWN_CLOSE),
        Duration::ZERO
    );
    assert!(SHUTDOWN_FLUSH + SHUTDOWN_CLOSE < Duration::from_secs(5));
}
