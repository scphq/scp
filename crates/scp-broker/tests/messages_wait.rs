mod messages_support;

use std::sync::Arc;
use std::time::Duration;

use messages_support::{TestCore, params};
use scp_broker::core::Core;
use scp_broker::state::Mode;
use serde_json::json;
use tokio::sync::Mutex;

// Expiry also re-reads the inbox, so a missing wake must time out first.
const WAIT_S: u64 = 120;
const WAKE_TIMEOUT: Duration = Duration::from_secs(WAIT_S / 4);
const SEND_WAKE_BOUND: Duration = Duration::from_secs(5);

#[tokio::test]
async fn inbox_wait_releases_core_and_wakes_on_send() {
    let test = TestCore::new().await;
    let shared = Arc::new(Mutex::new(test.core));
    let mut guard = shared.clone().lock_owned().await;
    guard.limits.0.insert("waitMaxS".into(), Some(WAIT_S));
    let conn = guard.state.connect();
    guard
        .state
        .bind(conn, Some("recipient".into()), Mode::Agent);
    let receiver = shared.clone();
    let started = tokio::time::Instant::now();
    let waiting = tokio::spawn(Core::execute(
        receiver,
        guard,
        conn,
        "inbox".into(),
        params(json!({"wait_s":WAIT_S})),
    ));
    let mut sender = tokio::time::timeout(WAKE_TIMEOUT, shared.clone().lock_owned())
        .await
        .expect("mutex released");
    assert!(sender.state.waiters.contains_key("recipient"));
    assert!(!waiting.is_finished());
    let sent = sender
        .send_message(
            "sender",
            &params(json!({"to":"recipient","body":"ping"})),
            scp_broker::messages::Origin::default(),
        )
        .await
        .expect("send");
    let sent_at = tokio::time::Instant::now();
    drop(sender);
    let result = tokio::time::timeout(WAKE_TIMEOUT, waiting)
        .await
        .expect("wakes promptly")
        .expect("task")
        .expect("inbox");
    let latency = sent_at.elapsed();
    assert!(
        latency <= SEND_WAKE_BOUND,
        "send wake took {latency:?}, exceeding SEND_WAKE_BOUND of {SEND_WAKE_BOUND:?}"
    );
    assert!(started.elapsed() < Duration::from_secs(WAIT_S / 2));
    assert_eq!(result["messages"][0]["id"], sent["id"]);
    assert_eq!(result["messages"][0]["body"]["text"], "ping");
    let core = Arc::try_unwrap(shared)
        .ok()
        .expect("sole core")
        .into_inner();
    TestCore {
        core,
        store: test.store,
        dir: test.dir,
    }
    .close()
    .await;
}

#[tokio::test]
async fn subagent_done_wakes_a_root_offer_for_mail_queued_while_working() {
    use scp_broker::messages::Origin;
    use scp_broker::store::Storage;

    let test = TestCore::new().await;
    test.store
        .all(
            "UPDATE endpoints SET parent_ep = 'sender', tree = 'sender', depth = 1,
             session = 'sub:worker:sender', status_state = 'working' WHERE id = 'recipient'",
            &[],
        )
        .await
        .expect("working subagent");
    let shared = Arc::new(Mutex::new(test.core));
    let mut guard = shared.clone().lock_owned().await;
    let root = guard.state.connect();
    guard.state.bind(root, Some("sender".into()), Mode::Agent);
    guard
        .dispatch(root, "wake", &params(json!({"via":"channels"})))
        .await
        .expect("waker");
    let hook = guard.state.connect();
    guard
        .state
        .bind(hook, Some("recipient".into()), Mode::Transient);
    guard
        .send_message(
            "sender",
            &params(json!({"to":"recipient","body":"queued"})),
            Origin::default(),
        )
        .await
        .expect("send");
    let waiting = tokio::spawn(Core::execute(
        shared.clone(),
        guard,
        root,
        "inbox".into(),
        params(json!({"offer":true,"wait_s":5})),
    ));
    let mut guard = tokio::time::timeout(Duration::from_secs(2), shared.lock())
        .await
        .expect("poll released the core");
    assert!(guard.state.waiters.contains_key("sender"));
    guard
        .dispatch(hook, "status", &params(json!({"state":"done"})))
        .await
        .expect("stop");
    drop(guard);
    let page = tokio::time::timeout(Duration::from_secs(2), waiting)
        .await
        .expect("stop wakes the poll before the deadline")
        .expect("task")
        .expect("offer");
    assert_eq!(page["messages"][0]["body"]["text"], "queued");
    assert_eq!(page["messages"][0]["for"]["subagent"], "worker");
    let core = Arc::try_unwrap(shared)
        .ok()
        .expect("sole core")
        .into_inner();
    TestCore {
        core,
        store: test.store,
        dir: test.dir,
    }
    .close()
    .await;
}

#[tokio::test]
async fn inbox_wait_honors_configured_cap_and_disconnect() {
    let mut test = TestCore::new().await;
    test.core.limits.0.insert("waitMaxS".into(), Some(0));
    let shared = Arc::new(Mutex::new(test.core));
    let mut guard = shared.clone().lock_owned().await;
    let conn = guard.state.connect();
    guard
        .state
        .bind(conn, Some("recipient".into()), Mode::Agent);
    tokio::time::timeout(
        Duration::from_millis(300),
        Core::execute(
            shared.clone(),
            guard,
            conn,
            "inbox".into(),
            params(json!({"wait_s":5})),
        ),
    )
    .await
    .expect("cap")
    .expect("inbox");
    let mut guard = shared.clone().lock_owned().await;
    guard.limits.0.insert("waitMaxS".into(), Some(WAIT_S));
    let started = tokio::time::Instant::now();
    let waiting = tokio::spawn(Core::execute(
        shared.clone(),
        guard,
        conn,
        "inbox".into(),
        params(json!({"wait_s":WAIT_S})),
    ));
    let mut guard = tokio::time::timeout(WAKE_TIMEOUT, shared.clone().lock_owned())
        .await
        .expect("mutex released");
    assert!(guard.state.waiters.contains_key("recipient"));
    assert!(!waiting.is_finished());
    guard.disconnect(conn).await;
    let disconnected_at = tokio::time::Instant::now();
    drop(guard);
    tokio::time::timeout(WAKE_TIMEOUT, waiting)
        .await
        .expect("disconnect wakes")
        .expect("task")
        .expect("inbox");
    let latency = disconnected_at.elapsed();
    assert!(
        latency <= SEND_WAKE_BOUND,
        "disconnect wake took {latency:?}, exceeding SEND_WAKE_BOUND of {SEND_WAKE_BOUND:?}"
    );
    assert!(started.elapsed() < Duration::from_secs(WAIT_S / 2));
    let core = Arc::try_unwrap(shared)
        .ok()
        .expect("sole core")
        .into_inner();
    TestCore {
        core,
        store: test.store,
        dir: test.dir,
    }
    .close()
    .await;
}

#[tokio::test]
async fn waiters_follow_rebound_connections() {
    use scp_broker::core::{integer, now_ms};
    use scp_broker::messages::Origin;
    use scp_broker::store::{SqlValue, Storage};
    for (method, idle) in [
        ("inbox", false),
        ("inject", false),
        ("ask", false),
        ("ask", true),
    ] {
        let mut test = TestCore::new().await;
        let process = format!("pid:{}:surface", std::process::id());
        let token = scp_broker::claims::token("kre");
        test.store.all("UPDATE endpoints SET harness = 'claude-code',process = ? WHERE id IN ('sender','recipient')",&[SqlValue::Text(process.clone())]).await.expect("process");
        test.store
            .all(
                "UPDATE endpoints SET token_hash = ?,wake = 'claude-inbox' WHERE id = 'sender'",
                &[SqlValue::Text(scp_broker::claims::hash(&token))],
            )
            .await
            .expect("tool");
        test.store.all("UPDATE endpoints SET connections = 0,hook_seen = ?,named = 1,session = 'key' WHERE id = 'recipient'",&[SqlValue::Int(now_ms())]).await.expect("hook");
        let conn = test.core.state.connect();
        test.core
            .state
            .bind(conn, Some("sender".into()), Mode::Agent);
        let lineage = test.core.state.connect();
        let c = test
            .core
            .state
            .connections
            .get_mut(&lineage)
            .expect("lineage");
        c.mode = Mode::Agent;
        c.endpoint = Some("sender".into());
        c.lineage = Some("sender".into());
        c.own = true;
        for socket in [conn, lineage] {
            test.core
                .set_waker(socket, Some("sender".into()))
                .await
                .expect("wake");
        }
        let shared = Arc::new(Mutex::new(test.core));
        let guard = shared.clone().lock_owned().await;
        let request = match method {
            "ask" => json!({"wait_s":if idle {1} else {5},"to":"outsider","body":"hello?"}),
            "inbox" => json!({"wait_s":5,"offer":true}),
            _ => json!({"wait_s":5}),
        };
        let started = tokio::time::Instant::now();
        let waiting = tokio::spawn(Core::execute(
            shared.clone(),
            guard,
            conn,
            method.into(),
            params(request),
        ));
        let mut core = tokio::time::timeout(Duration::from_secs(2), shared.lock())
            .await
            .expect("waiting");
        assert!(core.state.waiters.contains_key("sender"));
        if idle {
            tokio::time::sleep(Duration::from_millis(650)).await;
        }
        let hook = core.state.connect();
        core.dispatch(hook,"hello",&params(json!({"protocol":"scp/1","transient":true,"claim":{"harness":"claude-code","session":"key","process":process}}))).await.expect("repair");
        assert_eq!(
            core.connection(lineage).expect("shell").lineage.as_deref(),
            Some("recipient")
        );
        assert!(!core.state.waiters.contains_key("sender"));
        let survivor = core.must_endpoint("recipient").await.expect("rebound");
        assert_eq!(integer(&survivor, "connections"), Some(1));
        assert_eq!(integer(&survivor, "wakers"), Some(2));
        let mut send = json!({"to":"recipient","body":"hello"});
        if method == "ask" {
            let requests = test
                .store
                .all(
                    "SELECT id FROM messages WHERE from_ep = 'recipient' AND kind = 'request'",
                    &[],
                )
                .await
                .expect("requests");
            assert_eq!(requests.len(), 1);
            send["kind"] = json!("reply");
            send["reply_to"] = json!(scp_broker::core::text(&requests[0], "id"));
        }
        let request_id = send["reply_to"].clone();
        if !idle {
            core.send_message("outsider", &params(send), Origin::default())
                .await
                .expect("delivery");
        }
        drop(core);
        let remaining = if idle {
            Duration::from_millis(850)
        } else {
            Duration::from_secs(2)
        };
        let out = tokio::time::timeout(remaining, waiting)
            .await
            .expect("prompt wake")
            .expect("task")
            .expect("response");
        if idle {
            assert!(started.elapsed() >= Duration::from_millis(950));
            assert_eq!(out["pending"], true);
            assert_eq!(out["id"], request_id);
        } else if method == "ask" {
            assert_eq!(out["reply"]["body"]["text"], "hello");
        } else {
            assert_eq!(out["messages"][0]["body"]["text"], "hello");
            assert!(out["hold"].is_string());
        }
        let mut core = Arc::try_unwrap(shared)
            .ok()
            .expect("sole core")
            .into_inner();
        core.disconnect(lineage).await;
        let row = core.must_endpoint("recipient").await.expect("one waker");
        assert_eq!(integer(&row, "connections"), Some(1));
        assert_eq!(integer(&row, "wakers"), Some(1));
        core.disconnect(conn).await;
        let row = core.must_endpoint("recipient").await.expect("closed");
        assert_eq!(integer(&row, "connections"), Some(0));
        assert_eq!(integer(&row, "wakers"), Some(0));
        drop(core);
        for _ in 0..2 {
            let mut reopened = Core::new(
                test.store.clone(),
                Default::default(),
                scp_broker::paths::Paths::new(test.dir.clone()),
                test.dir.join("policy.json"),
            )
            .await
            .expect("restart");
            let socket = reopened.state.connect();
            let resumed = reopened
                .dispatch(
                    socket,
                    "hello",
                    &params(json!({"protocol":"scp/1","resume":token})),
                )
                .await
                .expect("legacy resume");
            assert_eq!(resumed["endpoint"]["id"], "recipient");
            reopened.disconnect(socket).await;
        }
        drop(test.store);
        tokio::fs::remove_dir_all(test.dir).await.expect("cleanup");
    }
}
