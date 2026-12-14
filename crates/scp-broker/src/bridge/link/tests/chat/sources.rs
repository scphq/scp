use std::io::Write;
use std::path::PathBuf;

use super::*;
use crate::store::SqlValue;

fn agent(frame: &Value) -> &Value {
    frame["endpoints"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["address"] == "local/lead")
        .unwrap()
}

fn revision(row: &Value, harness: &str, modes: &[&str]) -> String {
    let report = &row["chat_source"];
    let rev = report["rev"].as_str().unwrap();
    assert_eq!(rev.len(), 32);
    assert!(
        rev.bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
    );
    assert_eq!(
        report,
        &json!({"rev": rev, "harness": harness, "modes": modes})
    );
    rev.to_owned()
}

async fn setup(core: &mut Core) -> PathBuf {
    core.obj.chat_command = Some(vec![
        "sh".into(),
        "-c".into(),
        r#"cat > "$SCP_DIR/input""#.into(),
    ]);
    let path = core.obj.dir.join("private-session.jsonl");
    std::fs::write(&path, "private history").unwrap();
    core.store
        .all(
            "UPDATE endpoints SET harness = 'codex', cwd = ?, last_seen = ? WHERE id = 'lead'",
            &[
                SqlValue::Text(core.obj.dir.display().to_string()),
                SqlValue::Int(now_ms()),
            ],
        )
        .await
        .unwrap();
    path
}

async fn snapshot(bridge: &Bridge, core: &mut Core) -> Vec<Value> {
    let generation = bridge.ready_generation().unwrap();
    bridge
        .full_mirror(core, generation, SYNC_ENDPOINTS, &HashMap::new())
        .await
        .unwrap()
}

async fn reporting(
    sync: bool,
) -> (
    Arc<Bridge>,
    SharedCore,
    mpsc::UnboundedReceiver<Message>,
    Map<String, Value>,
) {
    let (bridge, shared, sent) = fixture().await;
    bridge.link().chat_sources = Some(HashMap::new());
    bridge.link().chat_sync = sync;
    let mut launch = start();
    {
        let mut core = shared.lock().await;
        let path = setup(&mut core).await;
        core.store
            .all(
                "UPDATE endpoints SET harness_session = 'private-session',
             harness_transcript = ? WHERE id = 'lead'",
                &[SqlValue::Text(path.display().to_string())],
            )
            .await
            .unwrap();
        let frames = snapshot(&bridge, &mut core).await;
        let rev = revision(agent(&frames[0]), "codex", &["seeded"]);
        launch.insert("source_rev".into(), json!(rev));
    }
    (bridge, shared, sent, launch)
}

#[tokio::test]
async fn each_hello_negotiates_sources_independently_and_relinks_rotate_the_revision() {
    let (bridge, shared, mut sent) = fixture().await;
    {
        let mut core = shared.lock().await;
        setup(&mut core).await;
        core.store
            .all(
                "UPDATE endpoints SET hibernate = 'spawn', revive = 'spawn',
             wake_ref = ? WHERE id = 'lead'",
                &[SqlValue::Text(revive())],
            )
            .await
            .unwrap();
    }
    let mut revisions = HashSet::new();
    for generation in 1..=5 {
        {
            let mut link = bridge.link();
            link.generation = generation;
            link.hello_complete = false;
            link.ready = false;
        }
        let link = bridge.clone();
        let core = shared.clone();
        let task = tokio::spawn(async move {
            assert!(link.handshake_steps(&core, generation).await.is_ok());
        });
        let hello = next(&mut sent, "hello").await;
        assert_eq!(bridge.link().hello_generation(), None);
        assert_eq!(bridge.ready_generation(), None);
        assert_eq!(hello["params"]["chat_sources"], true);
        assert_eq!(hello["params"]["chat_sync"], true);
        let mut response = json!({
            "account": "ada", "capabilities": ["objectives", "objectives.chat"],
        });
        if generation != 3 {
            response["chat_sources"] = json!(true);
        }
        if generation == 4 {
            response["capabilities"] = json!(["objectives"]);
        }
        if generation == 5 {
            response["capabilities"] = json!(["objectives.chat"]);
        }
        answer(&bridge, &hello, response);
        let mirror = next(&mut sent, "mirror").await;
        assert_eq!(bridge.link().hello_generation(), Some(generation));
        assert_eq!(bridge.ready_generation(), Some(generation));
        let params = &mirror["params"];
        assert_eq!(params["full"], true);
        let human = params["endpoints"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["kind"] == "human")
            .unwrap();
        assert!(human.get("chat_source").is_none());
        let row = agent(params);
        if generation <= 2 {
            assert!(revisions.insert(revision(row, "claude-code", &["fork"])));
        } else {
            assert!(row.get("chat_source").is_none());
        }
        for secret in ["private-", "wake_ref", "transcript", "session", "peek"] {
            assert!(!mirror.to_string().contains(secret));
        }
        answer(&bridge, &mirror, json!({}));
        for method in ["watch", "subscribe"] {
            let frame = next(&mut sent, method).await;
            answer(&bridge, &frame, json!({}));
        }
        task.await.unwrap();
        assert!(bridge.sync_generation().is_none());
    }
}

#[tokio::test]
async fn the_hibernate_barrier_carries_both_modes_only_on_the_original_link() {
    let (bridge, shared, mut sent, launch) = reporting(false).await;
    let core = shared.lock().await;
    core.store
        .all(
            "UPDATE endpoints SET harness = 'claude-code' WHERE id = 'lead'",
            &[],
        )
        .await
        .unwrap();
    let batch = bridge.mirror_views(&core, &["lead".into()]).await.unwrap();
    let rev = revision(&batch.views[0], "claude-code", &["fork", "seeded"]);
    assert_ne!(launch["source_rev"], json!(rev));
    core.store
        .all(
            "UPDATE endpoints SET harness_session = NULL WHERE id = 'lead'",
            &[],
        )
        .await
        .unwrap();
    let transcript = bridge.delta(&core, "lead").await.unwrap();
    assert_ne!(rev, revision(&transcript[0], "claude-code", &["seeded"]));
    drop(core);
    bridge.link().generation += 1;
    assert!(!bridge.push_mirror(batch).await);
    assert!(sent.try_recv().is_err());
}

fn revive() -> String {
    json!({
        "harness": "claude-code", "session": "private-revive", "cwd": "/",
        "argv": ["private-argv"],
    })
    .to_string()
}

async fn changed_mirror(
    bridge: &Arc<Bridge>,
    shared: &SharedCore,
    sent: &mut mpsc::UnboundedReceiver<Message>,
) -> Value {
    // Check the trigger before the command loop's periodic reconciliation can run.
    let commands = bridge.receiver.lock().unwrap().take().unwrap();
    assert_eq!(commands.len(), 1);
    let task = tokio::spawn(bridge.clone().commands(shared.clone(), commands));
    let frame = next(sent, "mirror").await;
    answer(bridge, &frame, json!({}));
    task.abort();
    frame["params"].clone()
}

#[tokio::test]
async fn broker_hibernation_reports_a_new_ref_without_a_presence_change() {
    let (bridge, shared, mut sent) = fixture().await;
    bridge.link().chat_sources = Some(HashMap::new());
    {
        let mut core = shared.lock().await;
        setup(&mut core).await;
        core.store
            .all(
                "UPDATE endpoints SET hibernate = 'claude-bg' WHERE id = 'lead'",
                &[],
            )
            .await
            .unwrap();
        core.state
            .known
            .insert("lead".into(), ("hibernated".into(), "local/lead".into()));
        let frames = snapshot(&bridge, &mut core).await;
        assert_eq!(agent(&frames[0]).get("chat_source"), Some(&Value::Null));
        core.broker_hibernate("lead", "claude-bg", Some(&revive()))
            .await
            .unwrap();
    }
    let delta = changed_mirror(&bridge, &shared, &mut sent).await;
    assert_eq!(delta["full"], false);
    revision(agent(&delta), "claude-code", &["fork"]);
}

#[tokio::test]
async fn hibernating_a_held_spawn_reports_its_revive_source() {
    let (bridge, shared, mut sent) = fixture().await;
    bridge.link().chat_sources = Some(HashMap::new());
    {
        let mut core = shared.lock().await;
        setup(&mut core).await;
        core.store
            .all(
                "UPDATE endpoints SET hold_ref = ? WHERE id = 'lead'",
                &[SqlValue::Text(revive())],
            )
            .await
            .unwrap();
        let frames = snapshot(&bridge, &mut core).await;
        assert_eq!(agent(&frames[0]).get("chat_source"), Some(&Value::Null));
        core.hibernate_held(Some("lead")).await.unwrap();
    }
    let delta = changed_mirror(&bridge, &shared, &mut sent).await;
    assert_eq!(delta["full"], false);
    revision(agent(&delta), "claude-code", &["fork"]);
}

#[tokio::test]
async fn wake_done_withdraws_the_revive_source() {
    let (bridge, shared, mut sent) = fixture().await;
    bridge.link().chat_sources = Some(HashMap::new());
    {
        let mut core = shared.lock().await;
        setup(&mut core).await;
        core.store
            .all(
                "UPDATE endpoints SET hibernate = 'spawn', revive = 'spawn',
                  wake_ref = ? WHERE id = 'lead'",
                &[SqlValue::Text(revive())],
            )
            .await
            .unwrap();
        let frames = snapshot(&bridge, &mut core).await;
        revision(agent(&frames[0]), "claude-code", &["fork"]);
        core.wake_done("lead", "session_start").await.unwrap();
    }
    let delta = changed_mirror(&bridge, &shared, &mut sent).await;
    assert_eq!(delta["full"], false);
    assert_eq!(agent(&delta).get("chat_source"), Some(&Value::Null));
}

#[tokio::test]
async fn retiring_a_source_resyncs_without_the_old_holder() {
    let (bridge, shared, mut sent, _) = reporting(false).await;
    {
        let mut core = shared.lock().await;
        insert_agent(&core, "other", now_ms(), false, None).await;
        core.store
            .all(
                "UPDATE endpoints SET harness_session = 'other' WHERE id = 'other'",
                &[],
            )
            .await
            .unwrap();
        snapshot(&bridge, &mut core).await;
        let row = core.must_endpoint("other").await.unwrap();
        let held = core.must_endpoint("lead").await.unwrap();
        core.take_over(&row, &held, "session").await.unwrap();
    }
    let full = changed_mirror(&bridge, &shared, &mut sent).await;
    assert_eq!(full["full"], true);
    let rows = full["endpoints"].as_array().unwrap();
    assert!(rows.iter().any(|row| row["address"] == "local/other"));
    assert!(rows.iter().all(|row| row["address"] != "local/lead"));
    assert!(
        !bridge
            .link()
            .chat_sources
            .as_ref()
            .unwrap()
            .contains_key("lead")
    );
}

#[tokio::test]
async fn required_grant_rows_report_sources_only_while_reachable() {
    let (bridge, shared, _sent, launch) = reporting(false).await;
    let mut core = shared.lock().await;
    let ids = ["lead".to_owned()];
    let active = bridge.mirror_rows(&core, &ids, true).await.unwrap();
    let rev = revision(&active.views[0], "codex", &["seeded"]);
    assert_eq!(launch["source_rev"], rev.as_str());
    assert!(bridge.delta(&core, "lead").await.unwrap().is_empty());

    age_lead(&mut core).await;
    bridge.link().day_only = true;
    let retired = bridge.mirror_rows(&core, &ids, true).await.unwrap();
    assert_eq!(retired.views[0].get("chat_source"), Some(&Value::Null));
    assert_eq!(retired.views[0].get("wake"), Some(&Value::Null));
    assert!(bridge.link().known.contains("lead"));
    assert!(bridge.link().chat_sources.as_ref().unwrap().is_empty());

    bridge.link().day_only = false;
    let restored = bridge.mirror_rows(&core, &ids, true).await.unwrap();
    assert_ne!(revision(&restored.views[0], "codex", &["seeded"]), rev);
}

#[tokio::test]
async fn a_new_grant_cannot_inherit_the_previous_holders_transcript() {
    let (bridge, shared, _sent, _) = reporting(false).await;
    let core = shared.lock().await;
    core.store
        .all(
            "UPDATE endpoints SET process_key = 'pid:42:u1704067200' WHERE id = 'lead'",
            &[],
        )
        .await
        .unwrap();
    let row = core.must_endpoint("lead").await.unwrap();
    let scope = crate::claims::Scope {
        handle: "lead".into(),
        lineage: Vec::new(),
        grant: None,
        nearest: None,
        rules: json!({}),
        exact: false,
        subagent: None,
        ticket: None,
    };
    core.reset(&row, &scope, "grant", &[]).await.unwrap();
    let delta = bridge.delta(&core, "lead").await.unwrap();
    assert_eq!(delta[0].get("chat_source"), Some(&Value::Null));
    let agent = core.must_endpoint("lead").await.unwrap();
    assert!(text(&agent, "process_key").is_none());
    assert!(text(&agent, "harness_transcript").is_none());
}

#[tokio::test]
async fn a_live_claude_session_keeps_its_chat_source_across_a_time_zone_change() {
    use crate::procs::with_observer;
    use scp_mcp::ps::start_key::{Observation, linux_key};

    let (bridge, shared, _sent) = fixture().await;
    bridge.link().chat_sources = Some(HashMap::new());
    let mut core = shared.lock().await;
    let path = setup(&mut core).await;
    let pid = std::process::id();
    let key = if cfg!(target_os = "linux") {
        linux_key(pid, 1, 36)
    } else {
        format!("pid:{pid}:u1704067200")
    };
    let east = format!("pid:{pid}:Mon-Jan-1-02:00:00-2024");
    let west = format!("pid:{pid}:Mon-Jan-1-01:00:00-2024");
    let tool = core.state.connect();
    let open = json!({"protocol":"scp/1","instance":"surface","claim":{
        "handle":"tool","harness":"claude-code","session":east,"process":east,
        "harness_session":"private-session","cwd":core.obj.dir,
    }});
    let opening = core.dispatch(tool, "hello", open.as_object().unwrap());
    let first = with_observer(|_| None, opening).await.unwrap();
    let ids = [first["endpoint"]["id"].as_str().unwrap().to_owned()];
    let event = json!({
        "kind":"tool","session_id":"private-session","transcript_path":path,
    });
    core.event(tool, event.as_object().unwrap()).await.unwrap();
    let before = bridge.mirror_views(&core, &ids).await.unwrap();
    let modes = &["fork", "seeded"];
    let rev = revision(&before.views[0], "claude-code", modes);
    let mut launch = start();
    launch.insert("endpoint".into(), json!("ada/laptop/tool"));
    launch.insert("source_rev".into(), json!(rev));
    let pin = bridge.pin_source(&core, &launch, 0).await.unwrap();

    let hook = core.state.connect();
    let mut join = json!({"protocol":"scp/1","transient":true,"claim":{
        "harness":"claude-code","session":west,"process":west,"process_key":key,
        "harness_session":"private-session","join_only":true,
    }});
    let observed = Observation {
        pid,
        key,
        seconds: 1_704_067_200,
    };
    let other = json!({"kind":"tool","session_id":"other"});
    let observe = move |p: u32| (p == pid).then(|| observed.clone());
    with_observer(observe, async {
        let joined = core
            .dispatch(hook, "hello", join.as_object().unwrap())
            .await
            .unwrap();
        assert_eq!(joined["endpoint"]["id"], ids[0]);
        core.event(hook, event.as_object().unwrap()).await.unwrap();
        core.event(hook, other.as_object().unwrap()).await.unwrap();
        let after = bridge.mirror_views(&core, &ids).await.unwrap();
        assert_eq!(revision(&after.views[0], "claude-code", modes), rev);
        assert!(pin.current(&core, "ada/laptop/tool").await);

        let mut commands = bridge.receiver.lock().unwrap().take().unwrap();
        while commands.try_recv().is_ok() {}
        join["claim"]["cwd"] = json!("/");
        let next = core.state.connect();
        core.dispatch(next, "hello", join.as_object().unwrap())
            .await
            .unwrap();
        assert!(matches!(commands.try_recv(), Ok((0, Command::Changed(id))) if id == ids[0]));
    })
    .await;

    assert!(!pin.current(&core, "ada/laptop/tool").await);
    let changed = bridge.mirror_views(&core, &ids).await.unwrap();
    assert_ne!(revision(&changed.views[0], "claude-code", modes), rev);
}

#[tokio::test]
async fn session_only_deltas_coalesce_and_file_changes_refresh_during_reconciliation() {
    let (bridge, shared, mut sent) = fixture().await;
    bridge.link().chat_sources = Some(HashMap::new());
    let mut commands = bridge.receiver.lock().unwrap().take().unwrap();
    let (path, initial) = {
        let mut core = shared.lock().await;
        let path = setup(&mut core).await;
        let frames = snapshot(&bridge, &mut core).await;
        assert_eq!(agent(&frames[0]).get("chat_source"), Some(&Value::Null));
        let conn = core.state.connect();
        core.state.bind(conn, Some("lead".into()), Mode::Agent);
        let event = json!({
            "kind": "note", "session_id": "private-session", "transcript_path": path,
        });
        for _ in 0..2 {
            core.event(conn, event.as_object().unwrap()).await.unwrap();
        }
        assert!(matches!(commands.try_recv(), Ok((0, Command::Changed(id))) if id == "lead"));
        assert!(commands.try_recv().is_err());
        let delta = bridge.delta(&core, "lead").await.unwrap();
        assert_eq!(delta.len(), 1);
        let initial = revision(&delta[0], "codex", &["seeded"]);
        let wire = json!(delta).to_string();
        for private in ["private-", "transcript", "session", "peek"] {
            assert!(!wire.contains(private));
        }
        assert!(bridge.delta(&core, "lead").await.unwrap().is_empty());
        (path, initial)
    };
    std::fs::OpenOptions::new()
        .append(true)
        .open(&path)
        .unwrap()
        .write_all(b"more")
        .unwrap();
    bridge.reconcile(&shared).await;
    assert!(sent.try_recv().is_err());
    let replacement = path.with_extension("new");
    std::fs::write(&replacement, "replacement").unwrap();
    std::fs::rename(replacement, &path).unwrap();
    bridge.reconcile(&shared).await;
    let delta = next(&mut sent, "mirror").await;
    assert_eq!(delta["params"]["full"], false);
    let second = revision(agent(&delta["params"]), "codex", &["seeded"]);
    assert_ne!(second, initial);
    answer(&bridge, &delta, json!({}));
    std::fs::write(&path, "").unwrap();
    bridge.reconcile(&shared).await;
    let lost = next(&mut sent, "mirror").await;
    assert_eq!(
        agent(&lost["params"]).get("chat_source"),
        Some(&Value::Null)
    );
    answer(&bridge, &lost, json!({}));
    std::fs::write(&path, "restored").unwrap();
    bridge.reconcile(&shared).await;
    let restored = next(&mut sent, "mirror").await;
    assert_ne!(
        revision(agent(&restored["params"]), "codex", &["seeded"]),
        second
    );
    answer(&bridge, &restored, json!({}));
    bridge.reconcile(&shared).await;
    assert!(sent.try_recv().is_err());
}

async fn failed(bridge: &Bridge, shared: &SharedCore, sent: &mut mpsc::UnboundedReceiver<Message>) {
    let frame = next(sent, "obj_forward").await;
    assert_eq!(
        frame["params"],
        json!({
            "from": "", "method": "obj_chat_state",
            "params": {
                "chat": CHAT, "state": "failed",
                "reason": "chat source changed", "token": "private-token",
            },
        })
    );
    answer(bridge, &frame, json!({}));
    let core = shared.lock().await;
    assert!(locked(&core.obj.chats).is_empty());
    assert!(!core.obj.dir.join("input").exists());
}

#[tokio::test]
async fn sources_without_sync_require_the_exact_address_revision_mode_and_holder() {
    let (bridge, shared, mut sent, launch) = reporting(false).await;
    for (field, invalid) in [
        ("source_rev", None),
        ("source_rev", Some(json!("bad"))),
        ("endpoint", Some(json!("ada/other/lead"))),
        ("endpoint", Some(json!("other/laptop/lead"))),
        ("endpoint", Some(json!("lead"))),
        ("mode", Some(json!("fork"))),
        ("mode", None),
    ] {
        let mut params = launch.clone();
        params.remove(field);
        if let Some(value) = invalid {
            params.insert(field.into(), value);
        }
        bridge.obj_chat(&mut *shared.lock().await, params).await;
        failed(&bridge, &shared, &mut sent).await;
    }
    {
        let mut core = shared.lock().await;
        core.store
            .all("UPDATE endpoints SET spawned_at = 2 WHERE id = 'lead'", &[])
            .await
            .unwrap();
        bridge.obj_chat(&mut core, launch).await;
    }
    failed(&bridge, &shared, &mut sent).await;
}

#[tokio::test]
async fn a_replaced_source_while_waiting_for_starting_fails_without_a_child() {
    let (bridge, shared, mut sent, launch) = reporting(true).await;
    bridge.obj_chat(&mut *shared.lock().await, launch).await;
    let request = next(&mut sent, "obj_chat_sync").await;
    {
        let mut core = shared.lock().await;
        bridge.obj_chat(&mut core, start()).await;
        let path = core.obj.dir.join("private-session.jsonl");
        let replacement = path.with_extension("new");
        std::fs::write(&replacement, "another log").unwrap();
        std::fs::rename(replacement, path).unwrap();
    }
    answer(&bridge, &request, json!({"states": ["starting"]}));
    failed(&bridge, &shared, &mut sent).await;
    let core = shared.lock().await;
    assert!(
        core.obj
            .reservations
            .values()
            .all(|r| r.stopped_at.is_some())
    );
    assert!(core.obj.pending_chats.is_empty());
}

#[tokio::test]
async fn a_source_failure_retries_on_relink_only_for_the_same_machine_binding() {
    let (bridge, shared, mut sent, mut launch) = reporting(false).await;
    let binding = format!("b_{:032x}", 1);
    bridge.link().grant_binding = Some(binding.clone());
    launch.remove("source_rev");
    bridge.obj_chat(&mut *shared.lock().await, launch).await;
    let first = next(&mut sent, "obj_forward").await;
    bridge.link().generation += 1;
    bridge.reject_pending("link closed");
    bridge.up.send_replace(true);
    let retry = next(&mut sent, "obj_forward").await;
    assert_eq!(first["params"], retry["params"]);
    assert_ne!(first["id"], retry["id"]);
    answer(&bridge, &retry, json!({}));
    bridge.link().grant_binding = Some(format!("b_{:032x}", 2));
    let owner = HubChat::current(&*shared.lock().await, CHAT).unwrap();
    bridge
        .report_source_failure(
            &shared,
            &owner,
            Some(&binding),
            "lead",
            first["params"].clone(),
        )
        .await;
    assert!(sent.try_recv().is_err());
}

#[tokio::test]
async fn a_source_retry_uses_the_human_when_it_is_mirrored_again() {
    let (bridge, shared, mut sent, mut launch) = reporting(false).await;
    launch.remove("source_rev");
    {
        let mut core = shared.lock().await;
        core.store
            .all(
                "UPDATE endpoints SET remote = 'other/' WHERE kind = 'human'",
                &[],
            )
            .await
            .unwrap();
        bridge.obj_chat(&mut core, launch).await;
    }
    let first = next(&mut sent, "obj_forward").await;
    assert_eq!(first["params"]["from"], "lead");
    {
        let core = shared.lock().await;
        core.store
            .all(
                "UPDATE endpoints SET remote = NULL WHERE kind = 'human'",
                &[],
            )
            .await
            .unwrap();
        bridge.link().generation += 1;
        bridge.reject_pending("link closed");
        bridge.up.send_replace(true);
    }
    failed(&bridge, &shared, &mut sent).await;
}

#[tokio::test]
async fn without_chat_sources_a_sessionless_legacy_launch_still_uses_the_old_fallback() {
    let (bridge, shared, mut sent) = fixture().await;
    bridge.link().chat_sync = false;
    {
        let mut core = shared.lock().await;
        setup(&mut core).await;
        let frames = snapshot(&bridge, &mut core).await;
        assert!(agent(&frames[0]).get("chat_source").is_none());
        bridge.obj_chat(&mut core, start()).await;
    }
    let exit = next(&mut sent, "obj_forward").await;
    assert_eq!(exit["params"]["params"]["clean"], true);
    answer(&bridge, &exit, json!({}));
    let input = shared.lock().await.obj.dir.join("input");
    let line: Value = serde_json::from_slice(&std::fs::read(input).unwrap()).unwrap();
    assert_eq!(line["mode"], "seeded");
    assert!(line["session"].is_null() && line["transcript"].is_null());
}

#[tokio::test]
async fn only_the_pinned_local_inputs_go_to_the_launcher() {
    let (bridge, shared, mut sent, mut launch) = reporting(false).await;
    {
        let mut core = shared.lock().await;
        let row = core.must_endpoint("lead").await.unwrap();
        core.move_handle(&row, "newlead").await.unwrap();
        let delta = bridge.delta(&core, "lead").await.unwrap();
        let rev = revision(&delta[0], "codex", &["seeded"]);
        assert_ne!(launch["source_rev"], json!(rev));
        launch.insert("source_rev".into(), json!(rev));
        launch.insert("endpoint".into(), json!("ada/laptop/newlead"));
    }
    for key in ["session", "transcript", "harness", "cwd", "source"] {
        launch.insert(key.into(), json!("injected"));
    }
    bridge.obj_chat(&mut *shared.lock().await, launch).await;
    let exit = next(&mut sent, "obj_forward").await;
    assert_eq!(exit["params"]["params"]["clean"], true);
    answer(&bridge, &exit, json!({}));
    let core = shared.lock().await;
    let input: Value =
        serde_json::from_slice(&std::fs::read(core.obj.dir.join("input")).unwrap()).unwrap();
    assert_eq!(input["source"], "lead");
    assert_eq!(input["harness"], "codex");
    assert_eq!(input["session"], "private-session");
    assert_eq!(
        input["transcript"],
        json!(core.obj.dir.join("private-session.jsonl"))
    );
    assert_eq!(input["cwd"], json!(core.obj.dir));
    assert!(input.get("source_rev").is_none());
    assert!(input.get("chat_sync").is_none());
    assert!(!input.to_string().contains("injected"));
}

async fn age_lead(core: &mut Core) {
    core.limits.0.insert("historicAfterS".into(), None);
    core.store
        .all(
            "UPDATE endpoints SET connections = 0, last_seen = ?, wake = 'codex-queue' WHERE id = 'lead'",
            &[SqlValue::Int(now_ms() - OLD)],
        )
        .await
        .unwrap();
}

#[tokio::test]
async fn the_one_day_fallback_withdraws_an_older_source_and_its_broker_wake() {
    let (bridge, shared, _sent, launch) = reporting(false).await;
    let mut core = shared.lock().await;
    age_lead(&mut core).await;
    assert!(bridge.pin_source(&core, &launch, 0).await.is_some());
    bridge.link().day_only = true;
    assert!(bridge.pin_source(&core, &launch, 0).await.is_none());
    let batch = bridge.mirror_views(&core, &["lead".into()]).await.unwrap();
    assert_eq!(batch.views[0].get("chat_source"), Some(&Value::Null));
    assert_eq!(batch.views[0].get("wake"), Some(&Value::Null));
}
