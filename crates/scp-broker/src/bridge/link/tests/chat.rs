use super::*;
use crate::objectives::chat_sync::HubChat;
use crate::objectives::{code_of, locked};
use crate::state::Mode;

mod sources;

const CHAT: &str = "chat_fullabcdef";

fn start() -> Map<String, Value> {
    json!({
        "chat": CHAT, "chat_endpoint": "chat-abcdef", "endpoint": "ada/laptop/lead",
        "token": "private-token", "seed": "private-seed", "mode": "seeded",
    })
    .as_object()
    .unwrap()
    .clone()
}

async fn chat_bridge() -> (Arc<Bridge>, SharedCore) {
    let mut core = core().await;
    insert_agent(&core, "lead", 1, false, None).await;
    let bridge = Bridge::attach(
        BridgeConfig::new("http://localhost:7", "laptop", None),
        &mut core,
    );
    core.federation.account = Some("ada".into());
    let shared = Arc::new(tokio::sync::Mutex::new(core));
    let _ = shared.lock().await.obj.shared.set(Arc::downgrade(&shared));
    (bridge, shared)
}

async fn fixture() -> (Arc<Bridge>, SharedCore, mpsc::UnboundedReceiver<Message>) {
    let (bridge, shared) = chat_bridge().await;
    let sent = linked(&bridge, &["lead"]);
    bridge.link().objectives = true;
    bridge.link().chat_sync = true;
    (bridge, shared, sent)
}

async fn next(sent: &mut mpsc::UnboundedReceiver<Message>, method: &str) -> Value {
    let message = tokio::time::timeout(Duration::from_secs(5), sent.recv())
        .await
        .expect("frame in time")
        .expect("frame");
    let frame: Value = serde_json::from_str(message.to_text().unwrap()).unwrap();
    assert_eq!(frame["method"], method);
    frame
}

fn answer(bridge: &Bridge, frame: &Value, result: Value) {
    bridge.on_frame(
        &json!({"id": frame["id"], "result": result}).to_string(),
        &mpsc::unbounded_channel().0,
        &mpsc::unbounded_channel().0,
    );
}

async fn reserve(core: &SharedCore) -> HubChat {
    let mut guard = core.lock().await;
    let key = HubChat::current(&guard, CHAT).unwrap();
    guard
        .reserve_chat(&key, "chat-abcdef", "lead")
        .await
        .unwrap();
    key
}

async fn before_snapshot(
    bridge: &Arc<Bridge>,
    core: &SharedCore,
    chat_sync: bool,
    frame: Value,
) -> mpsc::UnboundedReceiver<Message> {
    let (writer, mut sent) = mpsc::unbounded_channel();
    bridge.link().writer = Some(writer);
    let handshake = bridge.handshake_steps(core, 0);
    tokio::pin!(handshake);
    assert!(futures_util::poll!(handshake.as_mut()).is_pending());
    let hello = next(&mut sent, "hello").await;

    // Queue hello, then inbound, on the FIFO core lock before snapshot can take it.
    let guard = core.lock().await;
    answer(
        bridge,
        &hello,
        json!({"account": "ada", "capabilities": ["objectives"], "chat_sync": chat_sync}),
    );
    assert!(futures_util::poll!(handshake.as_mut()).is_pending());
    let (tx, rx) = mpsc::unbounded_channel();
    bridge.on_frame(&frame.to_string(), &tx, &mpsc::unbounded_channel().0);
    drop(tx);
    let inbound = bridge.clone().inbound(core.clone(), rx);
    tokio::pin!(inbound);
    assert!(futures_util::poll!(inbound.as_mut()).is_pending());
    drop(guard);
    tokio::select! {
        () = inbound => {}
        _ = handshake => panic!("handshake finished without a mirror reply"),
    }
    assert_eq!(bridge.ready_generation(), None);
    sent
}

#[tokio::test]
async fn a_hub_chat_starts_after_hello_before_the_snapshot() {
    for negotiated in [false, true] {
        let (bridge, shared) = chat_bridge().await;
        shared.lock().await.obj.chat_command = Some(vec!["cat".into()]);
        let frame = json!({"method": "obj_chat", "params": start()});
        let mut sent = before_snapshot(&bridge, &shared, negotiated, frame).await;
        if negotiated {
            let check = next(&mut sent, "obj_chat_sync").await;
            answer(&bridge, &check, json!({"states": ["starting"]}));
        }
        let exit = next(&mut sent, "obj_forward").await;
        assert_eq!(exit["params"]["method"], "obj_chat_state");
        assert_eq!(exit["params"]["params"]["chat"], CHAT);
        assert_eq!(exit["params"]["params"]["clean"], true);
        answer(&bridge, &exit, json!({"state": "ended"}));
    }
}

fn end_frame() -> Value {
    json!({"method": "obj_chat_end", "params": {"chat": CHAT, "endpoint": "chat-abcdef"}})
}

#[tokio::test]
async fn a_hub_chat_ends_after_hello_before_the_snapshot_and_reconciliation() {
    let (bridge, shared) = chat_bridge().await;
    let key = reserve(&shared).await;
    let _sent = before_snapshot(&bridge, &shared, true, end_frame()).await;
    let core = shared.lock().await;
    assert!(core.obj.reservations[&key].stopped_at.is_some());
}

#[tokio::test]
async fn queued_chat_frames_from_a_replaced_link_are_ignored() {
    let (bridge, shared, _sent) = fixture().await;
    let key = reserve(&shared).await;
    let mut params = start();
    params.insert("chat".into(), json!("chat_fullghijkl"));
    params.insert("chat_endpoint".into(), json!("chat-ghijkl"));
    let start_frame = json!({"method": "obj_chat", "params": params});
    let (tx, rx) = mpsc::unbounded_channel();
    for frame in [start_frame, end_frame()] {
        bridge.on_frame(&frame.to_string(), &tx, &mpsc::unbounded_channel().0);
    }
    drop(tx);
    bridge.link().generation += 1;
    bridge.inbound(shared.clone(), rx).await;
    let core = shared.lock().await;
    assert_eq!(core.obj.reservations.len(), 1);
    assert!(core.live_chat(&key).is_ok());
}

async fn batches(bridge: &Bridge, sent: &mut mpsc::UnboundedReceiver<Message>) {
    let mut ids = HashSet::new();
    for size in [64, 1] {
        let request = next(sent, "obj_chat_sync").await;
        let batch = request["params"]["chats"].as_array().unwrap();
        assert_eq!(batch.len(), size);
        for entry in batch {
            assert!(ids.insert(entry["chat"].as_str().unwrap().to_owned()));
            assert_eq!(entry["endpoint"], "chat-abcdef");
        }
        answer(bridge, &request, json!({"states": vec!["ready"; size]}));
    }
}

#[tokio::test]
async fn a_full_mirror_precedes_restored_chat_batches_and_a_downgrade_resets_the_agreement() {
    let (bridge, shared, mut sent) = fixture().await;
    {
        let mut core = shared.lock().await;
        for i in 0..65 {
            core.store
                .all(
                    "INSERT INTO broker_chat_launches VALUES
                     ('http://localhost:7', 'ada', 'laptop', ?, 'chat-abcdef', 'lead',
                      'active', NULL, NULL)",
                    &[crate::store::SqlValue::Text(format!("chat_{i}"))],
                )
                .await
                .unwrap();
        }
        core.restore_chats().await.unwrap();
    }
    for generation in 1..=2 {
        bridge.link().generation = generation;
        let link = bridge.clone();
        let core = shared.clone();
        let handshake = tokio::spawn(async move {
            assert!(link.handshake_steps(&core, generation).await.is_ok());
        });
        let hello = next(&mut sent, "hello").await;
        assert_eq!(hello["params"]["chat_sync"], true);
        let mut result = json!({"account": "ada", "capabilities": ["objectives"]});
        if generation == 1 {
            result["chat_sync"] = json!(true);
        }
        answer(&bridge, &hello, result);
        let mirror = next(&mut sent, "mirror").await;
        if generation == 1 {
            tokio::time::pause();
        }
        answer(&bridge, &mirror, json!({}));
        if generation == 1 {
            batches(&bridge, &mut sent).await;
        }
        for method in ["watch", "subscribe"] {
            let frame = next(&mut sent, method).await;
            answer(&bridge, &frame, json!({}));
        }
        handshake.await.unwrap();
        assert_eq!(bridge.sync_link(generation), generation == 1);
        if generation == 1 {
            tokio::time::advance(Duration::from_secs(29)).await;
            assert!(sent.try_recv().is_err());
            tokio::time::advance(Duration::from_secs(1)).await;
            batches(&bridge, &mut sent).await;
            tokio::time::resume();
        }
    }
}

#[tokio::test]
async fn reservation_failure_reports_failed_without_starting_or_sending_sync() {
    let (bridge, shared, mut sent) = fixture().await;
    {
        let mut core = shared.lock().await;
        core.store
            .all(
                "CREATE TRIGGER blocked BEFORE INSERT ON broker_chat_launches
                 BEGIN SELECT RAISE(FAIL, 'full'); END",
                &[],
            )
            .await
            .unwrap();
        core.obj.chat_command = Some(vec!["cat".into()]);
        bridge.obj_chat(&mut core, start()).await;
        assert!(locked(&core.obj.chats).is_empty());
        assert!(core.obj.reservations.is_empty());
    }
    let failure = next(&mut sent, "obj_forward").await;
    assert_eq!(failure["params"]["method"], "obj_chat_state");
    let report = &failure["params"]["params"];
    assert_eq!(report["token"], "private-token");
    assert_eq!(report["state"], "failed");
    assert!(report["reason"].as_str().unwrap().contains("reserve"));
}

#[tokio::test]
async fn only_starting_admits_a_single_child_and_terminal_answers_stop_it() {
    for state in ["stop", "unknown"] {
        let (bridge, shared, mut sent) = fixture().await;
        let input = {
            let mut core = shared.lock().await;
            core.obj.chat_command = Some(vec![
                "sh".into(),
                "-c".into(),
                r#"cd "$SCP_DIR" && cat > in && mv in input; exec sleep 120"#.into(),
            ]);
            bridge.obj_chat(&mut core, start()).await;
            core.obj.dir.join("input")
        };
        let request = next(&mut sent, "obj_chat_sync").await;
        assert_eq!(
            request["params"],
            json!({"chats": [{"chat": CHAT, "endpoint": "chat-abcdef"}]})
        );
        let key = {
            let mut core = shared.lock().await;
            assert!(locked(&core.obj.chats).is_empty());
            let mut repeat = start();
            repeat.insert("endpoint".into(), json!("ada/laptop/gone"));
            bridge.obj_chat(&mut core, repeat).await;
            let stored = core
                .store
                .all("SELECT * FROM broker_chat_launches", &[])
                .await
                .unwrap();
            assert_eq!(stored.len(), 1);
            assert!(!format!("{stored:?}").contains("private-"));
            HubChat::current(&core, CHAT).unwrap()
        };
        answer(&bridge, &request, json!({"states": ["starting"]}));
        let line = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if let Ok(bytes) = tokio::fs::read(&input).await {
                    break serde_json::from_slice::<Value>(&bytes).unwrap();
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        assert_eq!(line["chat_sync"], true);
        assert_eq!(line["token"], "private-token");
        let probe = bridge.check_chat(&shared, 0, &key);
        let reply = async {
            let frame = next(&mut sent, "obj_chat_sync").await;
            answer(&bridge, &frame, json!({"states": [state]}));
        };
        let (result, ()) = tokio::join!(probe, reply);
        assert!(matches!(result, Ok(ChatState::Stop | ChatState::Unknown)));
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                if locked(&shared.lock().await.obj.chats).is_empty() {
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("stopped child reaped");
        assert!(sent.try_recv().is_err());
        let conn = {
            let mut core = shared.lock().await;
            assert!(locked(&core.obj.chats).is_empty());
            assert!(core.live_chat(&key).is_err());
            let conn = core.state.connect();
            core.state.bind(conn, None, Mode::Human { tty: true });
            conn
        };
        for method in ["obj_chat_state", "obj_chat_reply"] {
            let result = crate::objectives::execute(
                shared.clone(),
                shared.clone().lock_owned().await,
                conn,
                method.into(),
                start(),
            )
            .await;
            assert_eq!(code_of(&result.unwrap_err()), ErrorCode::NotFound);
        }
    }
}

#[tokio::test]
async fn reserved_launcher_calls_are_rejected_before_forwarding_a_batch() {
    let (_bridge, shared, mut sent) = fixture().await;
    reserve(&shared).await;
    let conn = {
        let mut core = shared.lock().await;
        let conn = core.state.connect();
        core.state.bind(conn, Some("lead".into()), Mode::Agent);
        conn
    };
    for method in ["obj_chat_state", "obj_chat_reply"] {
        let params = json!({"ops": [{"method": method, "params": {"chat": CHAT}}]});
        let result = crate::objectives::execute(
            shared.clone(),
            shared.clone().lock_owned().await,
            conn,
            "obj_batch".into(),
            params.as_object().unwrap().clone(),
        )
        .await;
        assert_eq!(code_of(&result.unwrap_err()), ErrorCode::InvalidParams);
        assert!(sent.try_recv().is_err());
    }
}

#[tokio::test]
async fn short_malformed_and_replaced_link_answers_are_unavailable() {
    let (bridge, shared, mut sent) = fixture().await;
    let key = reserve(&shared).await;
    for states in [
        json!([]),
        json!(["ended"]),
        json!([{"ready": null}]),
        json!(["stop", "ready"]),
        json!(["stop"]),
    ] {
        let probe = bridge.check_chat(&shared, 0, &key);
        let reply = async {
            let frame = next(&mut sent, "obj_chat_sync").await;
            if states == json!(["stop"]) {
                bridge.link().generation += 1;
            }
            answer(&bridge, &frame, json!({"states": states}));
        };
        let (result, ()) = tokio::join!(probe, reply);
        assert_eq!(code_of(&result.unwrap_err()), ErrorCode::Unavailable);
        assert!(shared.lock().await.live_chat(&key).is_ok());
    }
}

#[tokio::test]
async fn a_late_ready_cannot_bind_or_close_an_unverified_endpoint() {
    for late in [true, false] {
        let (bridge, shared, mut sent) = fixture().await;
        let key = reserve(&shared).await;
        let (conn, closed) = {
            let mut core = shared.lock().await;
            core.store
                .all(
                    r#"INSERT INTO endpoints (id, handle, kind, harness, created_at, labels)
                       VALUES ('bound', 'chat-abcdef', 'agent', 'obj-chat', 1,
                               '{"obj_chat":"chat_fullabcdef"}')"#,
                    &[],
                )
                .await
                .unwrap();
            let conn = core.state.connect();
            core.state.bind(conn, Some("bound".into()), Mode::Agent);
            (conn, core.connection(conn).unwrap().closed)
        };
        let closed = closed.notified();
        tokio::pin!(closed);
        assert!(futures_util::poll!(closed.as_mut()).is_pending());
        let launch = shared.clone();
        let ready = tokio::spawn(async move {
            crate::objectives::execute(
                launch.clone(),
                launch.lock_owned().await,
                conn,
                "obj_chat_state".into(),
                json!({"chat": CHAT, "token": "private-token", "state": "ready"})
                    .as_object()
                    .unwrap()
                    .clone(),
            )
            .await
        });
        let check = next(&mut sent, "obj_chat_sync").await;
        answer(&bridge, &check, json!({"states": ["starting"]}));
        let forwarded = next(&mut sent, "obj_forward").await;
        let end = || async {
            let mut core = shared.lock().await;
            bridge
                .obj_chat_end(
                    &mut core,
                    json!({"chat": CHAT, "endpoint": "chat-abcdef"})
                        .as_object()
                        .unwrap()
                        .clone(),
                )
                .await;
        };
        if late {
            end().await;
        }
        answer(&bridge, &forwarded, json!({"state": "ready"}));
        let reply = ready.await.unwrap();
        if late {
            assert_eq!(code_of(&reply.unwrap_err()), ErrorCode::NotFound);
            assert!(futures_util::poll!(closed.as_mut()).is_pending());
        } else {
            assert_eq!(reply.unwrap()["state"], "ready");
            end().await;
            assert!(futures_util::poll!(closed.as_mut()).is_ready());
        }
        let core = shared.lock().await;
        assert_eq!(
            core.obj.reservations[&key].endpoint_id.as_deref(),
            (!late).then_some("bound")
        );
    }
}

#[tokio::test]
async fn a_short_preflight_retries_and_a_ready_chat_is_never_spawned() {
    let (bridge, shared, mut sent) = fixture().await;
    let key = {
        let mut core = shared.lock().await;
        core.obj.chat_command = Some(vec!["cat".into()]);
        bridge.obj_chat(&mut core, start()).await;
        HubChat::current(&core, CHAT).unwrap()
    };
    let first = next(&mut sent, "obj_chat_sync").await;
    tokio::time::pause();
    let periodic = tokio::spawn(bridge.clone().periodic_chats(
        shared.clone(),
        0,
        tokio::time::Instant::now(),
        true,
    ));
    answer(&bridge, &first, json!({"states": []}));
    let second = next(&mut sent, "obj_chat_sync").await;
    assert_eq!(first["params"], second["params"]);
    assert_ne!(first["id"], second["id"]);
    tokio::time::resume();
    answer(&bridge, &second, json!({"states": ["ready"]}));
    tokio::time::timeout(Duration::from_secs(5), async {
        while shared.lock().await.live_chat(&key).is_ok() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the preflight closed");
    periodic.abort();
    let core = shared.lock().await;
    assert!(core.obj.pending_chats.is_empty());
    assert!(locked(&core.obj.chats).is_empty());
    assert!(sent.try_recv().is_err());
}

#[tokio::test]
async fn a_stalled_request_does_not_suspend_the_local_confirmation_deadline() {
    let (bridge, shared, mut sent) = fixture().await;
    let key = reserve(&shared).await;
    {
        let mut core = shared.lock().await;
        core.chat_spawned(&key);
        crate::objectives::spawn(&shared, &mut core);
    }
    tokio::time::pause();
    let probe = {
        let shared = shared.clone();
        let bridge = bridge.clone();
        let key = key.clone();
        tokio::spawn(async move { bridge.check_chat(&shared, 0, &key).await })
    };
    let request = next(&mut sent, "obj_chat_sync").await;
    tokio::time::advance(Duration::from_secs(60)).await;
    tokio::time::resume();
    assert_eq!(
        code_of(&probe.await.unwrap().unwrap_err()),
        ErrorCode::Unavailable
    );
    answer(&bridge, &request, json!({"states": ["ready"]}));
    tokio::time::timeout(Duration::from_secs(5), async {
        while shared.lock().await.obj.reservations[&key]
            .stopped_at
            .is_none()
        {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the watchdog persisted the stop");
    assert!(bridge.connected());
}

#[tokio::test]
async fn a_launcher_exit_keeps_a_marker_only_for_a_negotiated_start() {
    for negotiated in [false, true] {
        let (bridge, shared, mut sent) = fixture().await;
        bridge.link().chat_sync = negotiated;
        {
            let mut core = shared.lock().await;
            core.obj.chat_command = Some(vec!["cat".into()]);
            bridge.obj_chat(&mut core, start()).await;
        }
        if negotiated {
            let check = next(&mut sent, "obj_chat_sync").await;
            answer(&bridge, &check, json!({"states": ["starting"]}));
        }
        let exit = next(&mut sent, "obj_forward").await;
        assert_eq!(exit["params"]["params"]["clean"], true);
        answer(&bridge, &exit, json!({"state": "ended"}));
        {
            let core = shared.lock().await;
            let key = HubChat::current(&core, CHAT).unwrap();
            if negotiated {
                assert!(core.obj.reservations[&key].stopped_at.is_some());
            } else {
                assert!(core.obj.reservations.is_empty());
            }
        }
        bridge.link().chat_sync = true;
        assert!(bridge.reconcile_chats(&shared, 0).await);
        assert!(sent.try_recv().is_err());
    }
}

#[tokio::test]
async fn sigkill_is_clean_only_for_a_legacy_launcher() {
    for negotiated in [false, true] {
        let (bridge, shared, mut sent) = fixture().await;
        bridge.link().chat_sync = negotiated;
        {
            let mut core = shared.lock().await;
            core.obj.chat_command = Some(vec![
                "sh".into(),
                "-c".into(),
                "cat >/dev/null; kill -KILL $$".into(),
            ]);
            bridge.obj_chat(&mut core, start()).await;
        }
        if negotiated {
            let check = next(&mut sent, "obj_chat_sync").await;
            answer(&bridge, &check, json!({"states": ["starting"]}));
        }
        let exit = next(&mut sent, "obj_forward").await;
        let report = &exit["params"]["params"];
        assert_eq!(report["state"], "failed");
        assert_eq!(report["token"], "private-token");
        let clean = (!negotiated).then_some(true);
        assert_eq!(report["clean"], json!(clean));
        answer(&bridge, &exit, json!({}));
    }
}

async fn stubborn_launcher(
    bridge: &Arc<Bridge>,
    shared: &SharedCore,
    sent: &mut mpsc::UnboundedReceiver<Message>,
) -> (HubChat, i32) {
    let (key, path) = {
        let mut core = shared.lock().await;
        let script = r#"cd "$SCP_DIR" || exit 1
            trap "" TERM
            cat >/dev/null
            echo $$ > pid.tmp && mv pid.tmp pid
            exec sleep 120"#;
        core.obj.chat_command = Some(vec!["sh".into(), "-c".into(), script.into()]);
        bridge.obj_chat(&mut core, start()).await;
        let key = HubChat::current(&core, CHAT).unwrap();
        (key, core.obj.dir.join("pid"))
    };
    let check = next(sent, "obj_chat_sync").await;
    answer(bridge, &check, json!({"states": ["starting"]}));
    let pid = tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            if let Ok(pid) = tokio::fs::read_to_string(&path).await {
                break pid.trim().parse::<i32>().unwrap();
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("launcher ready");
    (key, pid)
}

async fn timeout_report(bridge: &Bridge, sent: &mut mpsc::UnboundedReceiver<Message>) {
    let frame = next(sent, "obj_forward").await;
    assert_eq!(frame["params"]["method"], "obj_chat_state");
    assert_eq!(
        frame["params"]["params"],
        json!({
            "chat": CHAT, "state": "failed", "reason": "chat confirmation timed out",
            "token": "private-token",
        })
    );
    answer(bridge, &frame, json!({"state": "failed"}));
}

#[tokio::test]
async fn an_exit_past_the_deadline_reports_failure_before_the_watchdog_runs() {
    let (bridge, shared, mut sent) = fixture().await;
    let (key, pid) = stubborn_launcher(&bridge, &shared, &mut sent).await;
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(61)).await;
    tokio::time::resume();
    assert_eq!(unsafe { libc::kill(pid, libc::SIGKILL) }, 0);
    timeout_report(&bridge, &mut sent).await;
    let mut core = shared.lock().await;
    assert!(core.obj.reservations[&key].stopped_at.is_some());
    core.expire_chats(tokio::time::Instant::now(), crate::core::now_ms())
        .await;
    assert!(sent.try_recv().is_err());
}

// Keep Tokio from advancing to the next timer while SQLite or the OS is busy.
async fn frozen(future: impl std::future::Future<Output = ()>) {
    let until = std::time::Instant::now() + Duration::from_secs(20);
    tokio::pin!(future);
    while futures_util::poll!(future.as_mut()).is_pending() {
        assert!(std::time::Instant::now() < until, "chat event timed out");
        tokio::task::yield_now().await;
    }
}

#[tokio::test]
async fn expiry_reports_failure_and_kills_a_stubborn_launcher_after_ten_seconds() {
    let (bridge, shared, mut sent) = fixture().await;
    let (key, pid) = stubborn_launcher(&bridge, &shared, &mut sent).await;
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(60)).await;
    frozen(async {
        let mut core = shared.lock().await;
        core.expire_chats(tokio::time::Instant::now(), crate::core::now_ms())
            .await;
        assert!(core.obj.reservations[&key].stopped_at.is_some());
        drop(core);
        timeout_report(&bridge, &mut sent).await;
    })
    .await;
    tokio::time::advance(Duration::from_millis(9999)).await;
    tokio::task::yield_now().await;
    assert_eq!(unsafe { libc::kill(pid, 0) }, 0);
    tokio::time::advance(Duration::from_millis(2)).await;
    frozen(async {
        loop {
            if locked(&shared.lock().await.obj.chats).is_empty() {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await;
    tokio::time::resume();
    assert_eq!(unsafe { libc::kill(pid, 0) }, -1);
    assert!(sent.try_recv().is_err());
}

#[tokio::test]
async fn a_reused_handle_and_the_full_label_do_not_replace_the_bound_endpoint_id() {
    let (bridge, shared, _sent) = fixture().await;
    let key = reserve(&shared).await;
    let mut core = shared.lock().await;
    core.bind_chat(&key, "original").await.unwrap();
    core.store
        .all(
            r#"INSERT INTO endpoints (id, handle, kind, harness, created_at, labels)
               VALUES ('replacement', 'chat-abcdef', 'agent', 'obj-chat', 1,
                       '{"obj_chat":"chat_fullabcdef"}')"#,
            &[],
        )
        .await
        .unwrap();
    let conn = core.state.connect();
    core.state
        .bind(conn, Some("replacement".into()), Mode::Agent);
    let signal = core.connection(conn).unwrap().closed;
    let closed = signal.notified();
    tokio::pin!(closed);
    assert!(futures_util::poll!(closed.as_mut()).is_pending());
    let mut end = start();
    end.insert("endpoint".into(), json!("chat-abcdef"));
    core.federation.account = Some("other".into());
    bridge.obj_chat_end(&mut core, end.clone()).await;
    assert!(core.live_chat(&key).is_ok());
    core.federation.account = Some("ada".into());
    bridge.obj_chat_end(&mut core, end).await;
    assert!(core.live_chat(&key).is_err());
    assert!(futures_util::poll!(closed.as_mut()).is_pending());
}
