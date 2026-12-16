use super::*;
use crate::core::now_ms;
use crate::endpoints::tests::fixture;
use crate::state::ConnectionId;
use crate::store::Engine;

fn process() -> String {
    format!("pid:{}:fixture", std::process::id())
}

fn claim() -> Value {
    json!({"handle":"subject","harness":"codex","process":process(),"session":"env:subject"})
}

fn marked() -> Value {
    json!({"hook_note":"no_hook_reported"})
}

async fn call(core: &mut Core, conn: ConnectionId, method: &str, params: Value) -> Value {
    Box::pin(core.dispatch(conn, method, params.as_object().unwrap()))
        .await
        .unwrap_or_else(|e| panic!("{method}: {e}"))
}

async fn hello(core: &mut Core, mut params: Value) -> (ConnectionId, Value) {
    let conn = core.state.connect();
    params["protocol"] = json!("scp/1");
    (conn, call(core, conn, "hello", params).await)
}

async fn hook(core: &mut Core, claim: &Value, id: &str) -> ConnectionId {
    let (conn, result) = hello(core, json!({"transient":true,"claim":claim})).await;
    assert_eq!(result["endpoint"]["id"], id);
    conn
}

async fn report(core: &mut Core, conn: ConnectionId) -> Value {
    call(core, conn, "first_tool_call", json!({})).await
}

async fn refused(core: &mut Core, conn: ConnectionId, expected: ErrorCode) {
    let params = json!({"endpoint":"other"});
    let err = Box::pin(core.dispatch(conn, "first_tool_call", params.as_object().unwrap()))
        .await
        .unwrap_err();
    assert_eq!(err.data.unwrap().code, expected);
}

fn receipts(row: &Row) -> (i64, i64) {
    (
        integer(row, "tool_reported").unwrap(),
        integer(row, "hook_reported").unwrap(),
    )
}

fn epoch(row: &Row) -> i64 {
    integer(row, "report_epoch").unwrap()
}

fn visible(result: &Value, id: &str) -> bool {
    let row = result["endpoints"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"] == id)
        .expect("listed");
    if let Some(note) = row.get("hook_note") {
        assert_eq!(note, "no_hook_reported");
        true
    } else {
        false
    }
}

async fn listed(core: &mut Core, id: &str) -> bool {
    let snapshot = core.snapshot(&Map::new(), None).await.unwrap();
    visible(&snapshot, id)
}

async fn restart(core: Core) -> Core {
    let paths = core.paths.clone();
    drop(core);
    let store = Engine::Sqlite.open(&paths.database).unwrap();
    let policy = paths.dir.join("policy.json");
    Core::new(store, Default::default(), paths, policy)
        .await
        .unwrap()
}

#[tokio::test]
async fn bare_process_or_session_collects_neither_receipt() {
    let bare = format!("pid:{}", std::process::id());
    for (binding, key) in [
        (bare.clone(), "env:subject".into()),
        (process(), bare.clone()),
        (bare.clone(), bare),
    ] {
        let mut core = fixture().await.unwrap();
        let mut identity = claim();
        identity["process"] = json!(binding);
        identity["session"] = json!(key);
        let (tool, result) = hello(&mut core, json!({"claim":identity})).await;
        let id = result["endpoint"]["id"].as_str().unwrap();
        assert_eq!(report(&mut core, tool).await, json!({}));
        identity["process"] = json!(process());
        let client = hook(&mut core, &identity, id).await;
        let reply = call(&mut core, client, "prompted", json!({})).await;
        assert_eq!(reply["prompted"], true);
        assert_eq!(receipts(&core.must_endpoint(id).await.unwrap()), (0, 0));
        assert!(!listed(&mut core, id).await);
        let _ = std::fs::remove_dir_all(&core.paths.dir);
    }
}

#[tokio::test]
async fn bare_hook_can_report_for_a_full_binding_with_the_same_pid() {
    for derived in [false, true] {
        let mut core = fixture().await.unwrap();
        let mut identity = claim();
        if derived {
            identity["session"] = json!(process());
        }
        let (tool, result) = hello(&mut core, json!({"claim":identity})).await;
        let id = result["endpoint"]["id"].as_str().unwrap();
        assert_eq!(report(&mut core, tool).await, marked());
        hook(&mut core, &identity, id).await;
        assert!(listed(&mut core, id).await);
        let mut bare = identity.clone();
        bare["process"] = json!(format!("pid:{}", std::process::id()));
        if derived {
            bare["session"] = bare["process"].clone();
        }
        let client = hook(&mut core, &bare, id).await;
        call(&mut core, client, "prompted", json!({})).await;
        let row = core.must_endpoint(id).await.unwrap();
        assert_eq!(text(&row, "process"), identity["process"].as_str());
        assert_eq!(text(&row, "session"), identity["session"].as_str());
        assert_eq!(receipts(&row), (1, 1));
        assert_eq!(report(&mut core, tool).await, json!({}));
        let _ = std::fs::remove_dir_all(&core.paths.dir);
    }
}

#[tokio::test]
async fn the_first_owning_hook_replaces_the_shim_launch_thread() {
    let mut core = fixture().await.unwrap();
    let mut identity = claim();
    identity["harness_session"] = json!("launch");
    let (tool, result) = hello(&mut core, json!({"claim":identity})).await;
    let id = result["endpoint"]["id"].as_str().unwrap();
    assert_eq!(report(&mut core, tool).await, marked());
    let before = core.must_endpoint(id).await.unwrap();
    assert_eq!(text(&before, "report_session"), Some("launch"));
    let launch = hook(&mut core, &identity, id).await;
    identity["harness_session"] = json!("current");
    let current = hook(&mut core, &identity, id).await;
    call(&mut core, current, "prompted", json!({})).await;
    let row = core.must_endpoint(id).await.unwrap();
    assert_eq!(epoch(&row), epoch(&before));
    assert_eq!(receipts(&row), (1, 1));
    assert_eq!(text(&row, "report_session"), Some("current"));
    let end = json!({"kind":"session_end","session_id":"launch"});
    call(&mut core, launch, "event", end).await;
    assert_eq!(report(&mut core, tool).await, json!({}));
    let end = json!({"kind":"session_end","session_id":"current"});
    call(&mut core, current, "event", end).await;
    refused(&mut core, tool, ErrorCode::Unauthorized).await;
    let _ = std::fs::remove_dir_all(&core.paths.dir);
}

#[tokio::test]
async fn a_threadless_hook_does_not_confirm_the_shim_launch_thread() {
    let mut core = fixture().await.unwrap();
    let mut launch = claim();
    launch["harness_session"] = json!("launch");
    let (tool, result) = hello(&mut core, json!({"claim":launch})).await;
    let id = result["endpoint"]["id"].as_str().unwrap();
    let hint = core.must_endpoint(id).await.unwrap();
    let client = hook(&mut core, &claim(), id).await;
    call(&mut core, client, "prompted", json!({})).await;
    assert_eq!(report(&mut core, tool).await, json!({}));
    let row = core.must_endpoint(id).await.unwrap();
    assert_eq!(text(&row, "report_session"), None);
    assert_eq!(report_thread(Some(&row), Some(&hint), None), None);
    core.disconnect(tool).await;
    let params = json!({"resume":result["token"],"session":"env:subject",
        "process":process(),"harness_session":"launch"});
    let (shim, _) = hello(&mut core, params).await;
    let row = core.must_endpoint(id).await.unwrap();
    assert_eq!(receipts(&row), (1, 1));
    assert_eq!(text(&row, "report_session"), None);
    let event = json!({"kind":"tool","session_id":"current"});
    call(&mut core, client, "event", event).await;
    let row = core.must_endpoint(id).await.unwrap();
    assert_eq!(text(&row, "report_session"), Some("current"));
    let end = json!({"kind":"session_end","session_id":"current"});
    call(&mut core, client, "event", end).await;
    refused(&mut core, shim, ErrorCode::Unauthorized).await;
    let _ = std::fs::remove_dir_all(&core.paths.dir);
}

#[tokio::test]
async fn confirmed_thread_outlives_restart_and_a_stale_claim_or_resume() {
    for resume in [false, true] {
        let mut core = fixture().await.unwrap();
        let mut launch = claim();
        launch["harness_session"] = json!("one");
        let (tool, result) = hello(&mut core, json!({"claim":launch})).await;
        let id = result["endpoint"]["id"].as_str().unwrap();
        assert_eq!(report(&mut core, tool).await, marked());
        let first = hook(&mut core, &launch, id).await;
        let end = json!({"kind":"session_end","session_id":"one"});
        call(&mut core, first, "event", end).await;
        refused(&mut core, tool, ErrorCode::Unauthorized).await;
        let mut next = launch.clone();
        next["harness_session"] = json!("two");
        let second = hook(&mut core, &next, id).await;
        let start = json!({"kind":"session_start","session_id":"two"});
        call(&mut core, second, "event", start).await;
        let generation = epoch(&core.must_endpoint(id).await.unwrap());
        let mut core = restart(core).await;
        let params = if resume {
            json!({"resume":result["token"],"session":"env:subject","process":process(),
                "harness_session":"one","instance":"shim"})
        } else {
            json!({"claim":launch})
        };
        let (shim, reply) = hello(&mut core, params).await;
        assert_eq!(reply["endpoint"]["id"], id);
        let row = core.must_endpoint(id).await.unwrap();
        assert_eq!(epoch(&row), generation);
        assert_eq!(receipts(&row), (0, 1));
        assert_eq!(text(&row, "report_session"), Some("two"));
        assert_eq!(report(&mut core, shim).await, json!({}));
        let row = core.must_endpoint(id).await.unwrap();
        assert_eq!(receipts(&row), (1, 1));
        assert_eq!(text(&row, "report_session"), Some("two"));
        let current = hook(&mut core, &next, id).await;
        let end = json!({"kind":"session_end","session_id":"two"});
        call(&mut core, current, "event", end).await;
        let row = core.must_endpoint(id).await.unwrap();
        assert_eq!(receipts(&row), (0, 0));
        assert_eq!(epoch(&row), generation + 1);
        assert_eq!(text(&row, "report_session"), None);
        refused(&mut core, shim, ErrorCode::Unauthorized).await;
        let _ = std::fs::remove_dir_all(&core.paths.dir);
    }
}

#[tokio::test]
async fn resume_can_replace_an_unconfirmed_thread() {
    let mut core = fixture().await.unwrap();
    let mut identity = claim();
    identity["harness_session"] = json!("one");
    let (tool, result) = hello(&mut core, json!({"claim":identity})).await;
    let id = result["endpoint"]["id"].as_str().unwrap();
    assert_eq!(report(&mut core, tool).await, marked());
    let generation = epoch(&core.must_endpoint(id).await.unwrap());
    core.disconnect(tool).await;
    let params = json!({"resume":result["token"],"harness_session":"two",
        "session":"env:subject","process":process()});
    let (shim, _) = hello(&mut core, params).await;
    let row = core.must_endpoint(id).await.unwrap();
    assert_eq!(epoch(&row), generation + 1);
    assert_eq!(receipts(&row), (0, 0));
    assert_eq!(text(&row, "report_session"), Some("two"));
    assert_eq!(report(&mut core, shim).await, marked());
    let _ = std::fs::remove_dir_all(&core.paths.dir);
}

#[tokio::test]
async fn foreign_session_or_process_change_invalidates_receipts_on_claim_and_resume() {
    let changed = format!("pid:{}:next", std::process::id());
    for resume in [false, true] {
        for (field, value) in [("session", "env:next"), ("process", changed.as_str())] {
            for prompted in [false, true] {
                let mut core = fixture().await.unwrap();
                let mut identity = claim();
                let (tool, result) = hello(&mut core, json!({"claim":identity})).await;
                let id = result["endpoint"]["id"].as_str().unwrap();
                assert_eq!(report(&mut core, tool).await, marked());
                if prompted {
                    let client = hook(&mut core, &identity, id).await;
                    call(&mut core, client, "prompted", json!({})).await;
                }
                let row = core.must_endpoint(id).await.unwrap();
                assert_eq!(receipts(&row), (1, i64::from(prompted)));
                let expected = format!(r#"["{}","env:subject"]"#, process());
                assert_eq!(text(&row, "report_key"), Some(expected.as_str()));
                let mut core = restart(core).await;
                core.store
                    .all(
                        &format!("UPDATE endpoints SET {field} = ? WHERE id = ?"),
                        &[opt(Some(value)), opt(Some(id))],
                    )
                    .await
                    .unwrap();
                assert!(!listed(&mut core, id).await);
                identity[field] = json!(value);
                let params = if resume {
                    json!({"resume":result["token"],"session":identity["session"],
                        "process":identity["process"]})
                } else {
                    json!({"claim":identity})
                };
                let (shim, reply) = hello(&mut core, params).await;
                assert_eq!(reply["endpoint"]["id"], id);
                let next = core.must_endpoint(id).await.unwrap();
                assert_eq!(epoch(&next), epoch(&row) + 1);
                assert_eq!(receipts(&next), (0, 0));
                assert_eq!(text(&next, "report_key"), None);
                assert_eq!(report(&mut core, shim).await, marked());
                let _ = std::fs::remove_dir_all(&core.paths.dir);
            }
        }
    }
}

#[tokio::test]
async fn a_new_session_or_process_drops_both_receipts_before_the_next_hook() {
    let changed = format!("pid:{}:next", std::process::id());
    for (field, value) in [("session", "env:next"), ("process", changed.as_str())] {
        let mut core = fixture().await.unwrap();
        let mut identity = claim();
        let (tool, result) = hello(&mut core, json!({"claim":identity})).await;
        let id = result["endpoint"]["id"].as_str().unwrap();
        let client = hook(&mut core, &identity, id).await;
        call(&mut core, client, "prompted", json!({})).await;
        assert_eq!(report(&mut core, tool).await, json!({}));
        let before = core.must_endpoint(id).await.unwrap();
        assert_eq!(receipts(&before), (1, 1));
        core.disconnect(tool).await;
        core.store
            .all(
                "UPDATE endpoints SET hook_seen = 1 WHERE id = ?",
                &[opt(Some(id))],
            )
            .await
            .unwrap();
        identity[field] = json!(value);
        let (shim, reply) = hello(&mut core, json!({"claim":identity})).await;
        assert_eq!(reply["endpoint"]["id"], id);
        hook(&mut core, &identity, id).await;
        call(&mut core, client, "prompted", json!({})).await;
        let row = core.must_endpoint(id).await.unwrap();
        assert_eq!(epoch(&row), epoch(&before) + 1);
        assert_eq!(receipts(&row), (0, 0));
        assert_eq!(report(&mut core, shim).await, marked());
        let _ = std::fs::remove_dir_all(&core.paths.dir);
    }
}

#[tokio::test]
async fn a_stale_binding_refuses_tools_and_ignores_hooks_before_reconnect() {
    for prompted in [false, true] {
        let mut core = fixture().await.unwrap();
        let mut identity = claim();
        identity["harness_session"] = json!("one");
        let (tool, result) = hello(&mut core, json!({"claim":identity})).await;
        let id = result["endpoint"]["id"].as_str().unwrap();
        let client = hook(&mut core, &identity, id).await;
        if prompted {
            call(&mut core, client, "prompted", json!({})).await;
        }
        let before = core.must_endpoint(id).await.unwrap();
        core.store
            .all(
                "UPDATE endpoints SET session = 'env:next' WHERE id = ?",
                &[opt(Some(id))],
            )
            .await
            .unwrap();
        refused(&mut core, tool, ErrorCode::Unauthorized).await;
        let caller = core.connection(tool).unwrap();
        let err = core
            .first_tool_call(&caller, &Map::new())
            .await
            .unwrap_err();
        assert_eq!(err.data.unwrap().code, ErrorCode::Unauthorized);
        call(&mut core, client, "prompted", json!({})).await;
        let end = json!({"kind":"session_end","session_id":"one"});
        call(&mut core, client, "event", end).await;
        let row = core.must_endpoint(id).await.unwrap();
        assert_eq!(row["report_key"], before["report_key"]);
        assert_eq!(epoch(&row), epoch(&before));
        assert_eq!(receipts(&row), (0, i64::from(prompted)));
        let _ = std::fs::remove_dir_all(&core.paths.dir);
    }
}

#[tokio::test]
async fn a_lost_takeover_does_not_grant_ownership_or_refresh_the_socket() {
    let mut core = fixture().await.unwrap();
    let mut old = claim();
    old["process"] = json!("pid:4294967295:old");
    let (tool, result) = hello(&mut core, json!({"claim":old})).await;
    let id = result["endpoint"]["id"].as_str().unwrap();
    assert_eq!(report(&mut core, tool).await, marked());
    let taking = hook(&mut core, &claim(), id).await;
    let (_, caller) = core.hook_of(taking).unwrap();
    let before = core.must_endpoint(id).await.unwrap();
    core.store
        .all(
            "UPDATE endpoints SET report_epoch = report_epoch + 1 WHERE id = ?",
            &[opt(Some(id))],
        )
        .await
        .unwrap();
    assert!(!core.holds(&before, &caller).await.unwrap());
    let row = core.must_endpoint(id).await.unwrap();
    assert_eq!(row["process"], before["process"]);
    assert_eq!(receipts(&row), (1, 0));
    assert_eq!(
        core.connection(taking).unwrap().report_epoch,
        Some(epoch(&before))
    );
    let _ = std::fs::remove_dir_all(&core.paths.dir);
}

#[tokio::test]
async fn only_the_taking_hook_reports_on_the_new_generation() {
    let mut core = fixture().await.unwrap();
    let mut old = claim();
    old["process"] = json!("pid:4294967295:old");
    let (tool, result) = hello(&mut core, json!({"claim":old})).await;
    let id = result["endpoint"]["id"].as_str().unwrap();
    let generation = epoch(&core.must_endpoint(id).await.unwrap());
    assert_eq!(report(&mut core, tool).await, marked());
    let next = claim();
    let stale = hook(&mut core, &next, id).await;
    let taking = hook(&mut core, &next, id).await;
    let reply = call(&mut core, taking, "prompted", json!({})).await;
    assert_eq!(reply["prompted"], true);
    let row = core.must_endpoint(id).await.unwrap();
    assert_eq!(text(&row, "process"), next["process"].as_str());
    assert_eq!(epoch(&row), generation + 1);
    assert_eq!(receipts(&row), (0, 1));
    assert_eq!(
        core.connection(taking).unwrap().report_epoch,
        Some(epoch(&row))
    );
    assert_eq!(
        core.connection(stale).unwrap().report_epoch,
        Some(generation)
    );
    refused(&mut core, tool, ErrorCode::Unauthorized).await;
    let params = json!({"resume":result["token"],"session":"env:subject","process":process()});
    let (shim, _) = hello(&mut core, params).await;
    assert_eq!(report(&mut core, shim).await, json!({}));
    call(&mut core, stale, "event", json!({"kind":"session_end"})).await;
    assert_eq!(report(&mut core, shim).await, json!({}));
    call(&mut core, taking, "event", json!({"kind":"session_end"})).await;
    refused(&mut core, shim, ErrorCode::Unauthorized).await;
    let _ = std::fs::remove_dir_all(&core.paths.dir);
}

#[tokio::test]
async fn only_codex_is_marked_even_with_wake_and_restart_grace() {
    let mut core = fixture().await.unwrap();
    let mut rows = Vec::new();
    for harness in [
        "claude-code",
        "codex",
        "grok",
        "agy",
        "kimi",
        "opencode",
        "muse",
        "pi",
        "cli",
    ] {
        let identity = json!({"handle":harness,"harness":harness,
            "process":process(),"session":format!("env:{harness}")});
        let (tool, result) = hello(&mut core, json!({"claim":identity})).await;
        let id = result["endpoint"]["id"].as_str().unwrap();
        core.store
            .all(
                "UPDATE endpoints SET wake = 'channels', last_seen = 1 WHERE id = ?",
                &[opt(Some(id))],
            )
            .await
            .unwrap();
        assert!(!listed(&mut core, id).await);
        let eligible = harness == "codex";
        let expected = if eligible { marked() } else { json!({}) };
        assert_eq!(report(&mut core, tool).await, expected);
        assert_eq!(report(&mut core, tool).await, expected);
        assert_eq!(listed(&mut core, id).await, eligible);
        assert_eq!(receipts(&core.must_endpoint(id).await.unwrap()), (1, 0));
        rows.push((id.to_owned(), eligible));
    }
    let mut core = restart(core).await;
    for (id, eligible) in rows {
        assert_eq!(listed(&mut core, &id).await, eligible);
    }
    let _ = std::fs::remove_dir_all(&core.paths.dir);
}

#[tokio::test]
async fn migration_infers_nothing_from_hook_presence_or_harness_session() {
    let mut core = fixture().await.unwrap();
    let (tool, result) = hello(&mut core, json!({"claim":claim()})).await;
    let id = result["endpoint"]["id"].as_str().unwrap();
    let client = hook(&mut core, &claim(), id).await;
    let start = json!({"kind":"session_start","session_id":"one"});
    call(&mut core, client, "event", start).await;
    assert_eq!(report(&mut core, tool).await, json!({}));
    let before = core.must_endpoint(id).await.unwrap();
    assert!(integer(&before, "hook_seen").is_some());
    assert_eq!(text(&before, "harness_session"), Some("one"));
    assert_eq!(receipts(&before), (1, 1));
    for field in [
        "tool_reported",
        "hook_reported",
        "report_key",
        "report_session",
        "report_epoch",
    ] {
        core.store
            .all(&format!("ALTER TABLE endpoints DROP COLUMN {field}"), &[])
            .await
            .unwrap();
    }
    let mut core = restart(core).await;
    let row = core.must_endpoint(id).await.unwrap();
    assert!(integer(&row, "hook_seen").is_some());
    assert_eq!(text(&row, "harness_session"), Some("one"));
    assert_eq!(receipts(&row), (0, 0));
    assert_eq!(epoch(&row), 0);
    assert_eq!(row["report_key"], SqlValue::Null);
    assert_eq!(row["report_session"], SqlValue::Null);
    let (shim, _) = hello(&mut core, json!({"resume":result["token"]})).await;
    assert_eq!(report(&mut core, shim).await, marked());
    let core = restart(core).await;
    assert_eq!(receipts(&core.must_endpoint(id).await.unwrap()), (1, 0));
    let _ = std::fs::remove_dir_all(&core.paths.dir);
}

#[tokio::test]
async fn only_the_owning_primary_hook_clears_a_mark() {
    let mut core = fixture().await.unwrap();
    let mut identity = claim();
    identity["harness_session"] = json!("one");
    let (tool, result) = hello(&mut core, json!({"claim":identity})).await;
    let id = result["endpoint"]["id"].as_str().unwrap();
    let capabilities = result["capabilities"].as_array().unwrap();
    assert!(capabilities.contains(&json!("first_tool_call")));
    refused(&mut core, tool, ErrorCode::InvalidParams).await;
    assert_eq!(report(&mut core, tool).await, marked());
    call(&mut core, tool, "prompted", json!({})).await;
    call(&mut core, tool, "event", json!({"kind":"tool"})).await;
    let client = hook(&mut core, &identity, id).await;
    refused(&mut core, client, ErrorCode::Unauthorized).await;
    call(&mut core, client, "prompted", json!({"session_id":"two"})).await;
    let child = json!({"kind":"tool","agent":"child"});
    call(&mut core, client, "event", child).await;
    let sibling = json!({"kind":"tool","session_id":"two"});
    call(&mut core, client, "event", sibling).await;
    assert!(listed(&mut core, id).await);
    let own = json!({"kind":"tool","session_id":"one"});
    call(&mut core, client, "event", own).await;
    identity["harness_session"] = json!("two");
    let other = hook(&mut core, &identity, id).await;
    call(&mut core, other, "prompted", json!({})).await;
    let end = json!({"kind":"session_end","session_id":"two"});
    call(&mut core, other, "event", end).await;
    assert_eq!(report(&mut core, tool).await, json!({}));
    assert_eq!(receipts(&core.must_endpoint(id).await.unwrap()), (1, 1));
    assert!(!listed(&mut core, id).await);
    let _ = std::fs::remove_dir_all(&core.paths.dir);
}

#[tokio::test]
async fn only_the_current_counted_agent_can_report() {
    let mut core = fixture().await.unwrap();
    let mut identity = claim();
    identity["harness_session"] = json!("one");
    let (tool, result) = hello(&mut core, json!({"claim":identity,"instance":"older"})).await;
    let id = result["endpoint"]["id"].as_str().unwrap();
    for input in [
        json!({"observe":true}),
        json!({"human":true}),
        json!({"resume":result["token"],"brief":true}),
        json!({"resume":result["token"],"session":"env:elsewhere"}),
        json!({"resume":result["token"],"process":"pid:4194304:other"}),
    ] {
        let (caller, _) = hello(&mut core, input).await;
        refused(&mut core, caller, ErrorCode::Unauthorized).await;
        core.disconnect(caller).await;
    }
    let (newer, reply) = hello(&mut core, json!({"claim":identity,"instance":"newer"})).await;
    assert_eq!(reply["endpoint"]["id"], id);
    refused(&mut core, tool, ErrorCode::Unauthorized).await;
    assert_eq!(receipts(&core.must_endpoint(id).await.unwrap()), (0, 0));
    refused(&mut core, newer, ErrorCode::InvalidParams).await;
    assert_eq!(report(&mut core, newer).await, marked());
    let _ = std::fs::remove_dir_all(&core.paths.dir);
}

#[tokio::test]
async fn only_live_local_views_show_the_note_without_conflicts() {
    let mut core = fixture().await.unwrap();
    let mut identity = claim();
    identity["harness_session"] = json!("one");
    let (tool, result) = hello(&mut core, json!({"claim":identity})).await;
    let id = result["endpoint"]["id"].as_str().unwrap();
    assert_eq!(report(&mut core, tool).await, marked());
    let (reader, _) = hello(&mut core, json!({"observe":true})).await;
    for method in ["list", "snapshot", "watch"] {
        assert!(visible(
            &call(&mut core, reader, method, json!({})).await,
            id
        ));
    }
    let who = call(&mut core, tool, "whoami", json!({})).await;
    assert!(who.get("hook_note").is_none());
    core.state.connections.get_mut(&tool).unwrap().ended = true;
    refused(&mut core, tool, ErrorCode::Unauthorized).await;
    assert!(!listed(&mut core, id).await);
    let mut frozen = core.replica(reader).await.unwrap().expect("pinned reader");
    core.state.connections.get_mut(&tool).unwrap().ended = false;
    let view = frozen.list_views(&Map::new(), None, true).await.unwrap();
    assert!(!visible(&view, id));
    drop(frozen);
    let other = core.state.connect();
    core.state.bind(other, Some(id.into()), Mode::Agent);
    let conflicting = core.state.connections.get_mut(&other).unwrap();
    conflicting.harness_session = Some("two".into());
    assert!(!listed(&mut core, id).await);
    let _ = core.state.disconnect(other);
    assert!(listed(&mut core, id).await);
    for change in [
        "hibernate = 'held'",
        "hibernate = NULL, connections = 0, hook_seen = NULL",
        "connections = 1, remote = 'other/subject'",
    ] {
        core.store
            .all(
                &format!("UPDATE endpoints SET {change} WHERE id = ?"),
                &[opt(Some(id))],
            )
            .await
            .unwrap();
        assert!(!listed(&mut core, id).await);
    }
    let _ = std::fs::remove_dir_all(&core.paths.dir);
}

#[tokio::test]
async fn return_to_a_released_handle_carries_only_the_matching_hook_receipt() {
    for thread in ["new", "launch"] {
        let mut core = fixture().await.unwrap();
        let old = json!({"handle":"subject","harness":"claude-code",
            "process":"pid:4194304:old","session":"env:old"});
        let (tool, result) = hello(&mut core, json!({"claim":old})).await;
        let id = result["endpoint"]["id"].as_str().unwrap();
        let activity = json!({"kind":"tool","session_id":"old",
            "transcript_path":"/work/old.jsonl"});
        call(&mut core, tool, "event", activity).await;
        core.disconnect(tool).await;
        let mut identity = claim();
        identity["handle"] = json!("early");
        identity["harness"] = json!("claude-code");
        let (client, early) = hello(&mut core, json!({"transient":true,"claim":identity})).await;
        let prior = early["endpoint"]["id"].as_str().unwrap();
        let start = json!({"kind":"session_start","session_id":"new",
            "transcript_path":"/work/new.jsonl"});
        call(&mut core, client, "event", start).await;
        assert_eq!(receipts(&core.must_endpoint(prior).await.unwrap()), (0, 1));
        identity["handle"] = json!("subject");
        identity["harness_session"] = json!(thread);
        let (_, reply) = hello(&mut core, json!({"claim":identity})).await;
        assert_eq!(reply["endpoint"]["id"], id);
        let row = core.must_endpoint(id).await.unwrap();
        assert_eq!(receipts(&row), (0, 1));
        assert_eq!(text(&row, "report_session"), Some("new"));
        assert_eq!(text(&row, "harness_session"), Some("old"));
        assert_eq!(text(&row, "harness_transcript"), Some("/work/old.jsonl"));
        let old = core.must_endpoint(prior).await.unwrap();
        assert_eq!(receipts(&old), (0, 0));
        assert_eq!(text(&old, "harness_session"), None);
        assert_eq!(text(&old, "harness_transcript"), None);
        let _ = std::fs::remove_dir_all(&core.paths.dir);
    }
}

#[tokio::test]
async fn rendered_prompt_before_the_shim_counts_without_activity() {
    use crate::hooks::HookCalls;
    use crate::render::Renderer;
    use std::sync::Arc;
    use tokio::sync::Mutex;

    let mut core = fixture().await.unwrap();
    let (reader, _) = hello(&mut core, json!({"observe":true})).await;
    let dir = core.paths.dir.clone();
    let renderer = Arc::new(Renderer::new(dir.clone(), dir.clone()));
    let shared = Arc::new(Mutex::new(core));
    let calls = HookCalls::new(shared.clone(), reader, |_| {});
    let pid = std::process::id();
    let now = now_ms();
    let input = json!({
        "args":["codex","--no-inject"],
        "payload":{"hook_event_name":"UserPromptSubmit","session_id":"one","prompt":"go"},
        "env":{"SCP_NAME":"subject","SCP_SESSION":"subject","CODEX_THREAD_ID":"one"},
        "cwd":dir,"origin":now,"ends":now + 5000,"ppid":pid,"harness_pid":pid,
        "procs":[{"pid":pid,"ppid":1,"start":"fixture","args":"codex","comm":"codex"}]
    });
    calls
        .dispatch(renderer, true, "hook", input.as_object().unwrap(), true)
        .await
        .unwrap();
    let mut core = shared.lock().await;
    let early = core.by_handle("subject").await.unwrap().unwrap();
    assert_eq!(receipts(&early), (0, 1));
    let mut identity = claim();
    identity["harness_session"] = json!("one");
    let (tool, result) = hello(&mut core, json!({"claim":identity})).await;
    assert_eq!(result["endpoint"]["id"].as_str(), text(&early, "id"));
    assert_eq!(report(&mut core, tool).await, json!({}));
    let view = call(&mut core, reader, "snapshot", json!({})).await;
    assert_eq!(view["activity"], json!([]));
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn repair_moves_the_tool_receipt_and_refreshes_the_moved_connection() {
    let mut core = fixture().await.unwrap();
    let tool_claim = json!({"handle":"tool","harness":"claude-code",
        "process":process(),"harness_session":"one"});
    let (stale, result) = hello(&mut core, json!({"claim":tool_claim,"instance":"shim"})).await;
    let old = result["endpoint"]["id"].as_str().unwrap();
    core.store
        .all(
            "UPDATE endpoints SET report_epoch = report_epoch + 1 WHERE id = ?",
            &[opt(Some(old))],
        )
        .await
        .unwrap();
    refused(&mut core, stale, ErrorCode::Unauthorized).await;
    let (tool, _) = hello(&mut core, json!({"resume":result["token"]})).await;
    assert_eq!(report(&mut core, tool).await, json!({}));
    let before = core.must_endpoint(old).await.unwrap();
    assert_eq!(receipts(&before), (1, 0));
    let expected = format!(r#"["{}",null]"#, process());
    assert_eq!(text(&before, "report_key"), Some(expected.as_str()));
    core.store
        .all(
            "UPDATE endpoints SET harness = 'claude-code', process = ?, session = 'env:subject',
             session_key = 'env:subject', named = 1, hook_seen = ?, report_epoch = 7 WHERE id = 'worker'",
            &[SqlValue::Text(process()), SqlValue::Int(now_ms())],
        )
        .await
        .unwrap();
    let mut identity = claim();
    identity["harness"] = json!("claude-code");
    identity["harness_session"] = json!("one");
    let client = hook(&mut core, &identity, "worker").await;
    let retired = core.must_endpoint(old).await.unwrap();
    assert_eq!(receipts(&retired), (0, 0));
    assert_eq!(epoch(&retired), epoch(&before) + 1);
    let survivor = core.must_endpoint("worker").await.unwrap();
    assert_eq!(receipts(&survivor), (1, 0));
    let expected = format!(r#"["{}","env:subject"]"#, process());
    assert_eq!(text(&survivor, "report_key"), Some(expected.as_str()));
    assert_eq!(core.connection(tool).unwrap().report_epoch, Some(7));
    assert_eq!(report(&mut core, tool).await, json!({}));
    let moved = core.connection(stale).unwrap();
    assert_eq!(moved.endpoint.as_deref(), Some("worker"));
    assert_eq!(moved.report_epoch, None);
    refused(&mut core, stale, ErrorCode::Unauthorized).await;
    call(&mut core, client, "prompted", json!({})).await;
    assert_eq!(
        receipts(&core.must_endpoint("worker").await.unwrap()),
        (1, 1)
    );
    let _ = std::fs::remove_dir_all(&core.paths.dir);
}

#[tokio::test]
async fn leave_and_spawn_exit_revoke_both_reports_and_old_sockets() {
    for spawn in [false, true] {
        let mut core = fixture().await.unwrap();
        let mut identity = claim();
        let (parent, _) = hello(&mut core, json!({"claim":{"handle":"lead"}})).await;
        if spawn {
            let params = json!({"name":"subject","spawn":true});
            let grant = call(&mut core, parent, "grant", params).await;
            identity["grant"] = grant["token"].clone();
        }
        let (tool, result) = hello(&mut core, json!({"claim":identity})).await;
        let id = result["endpoint"]["id"].as_str().unwrap();
        let client = hook(&mut core, &claim(), id).await;
        call(&mut core, client, "prompted", json!({})).await;
        assert_eq!(report(&mut core, tool).await, json!({}));
        let before = core.must_endpoint(id).await.unwrap();
        assert_eq!(receipts(&before), (1, 1));
        if spawn {
            let params = json!({"grant":identity["grant"],"code":0});
            call(&mut core, parent, "spawn_exit", params).await;
        } else {
            call(&mut core, tool, "leave", json!({})).await;
        }
        call(&mut core, client, "prompted", json!({})).await;
        let row = core.must_endpoint(id).await.unwrap();
        assert_eq!(receipts(&row), (0, 0));
        assert_eq!(epoch(&row), epoch(&before) + 1);
        assert_eq!(text(&row, "report_session"), None);
        assert_eq!(text(&row, "report_key"), None);
        refused(&mut core, tool, ErrorCode::Unauthorized).await;
        if !spawn {
            core.disconnect(tool).await;
            identity["session"] = json!("env:fresh");
            let (fresh, reply) = hello(&mut core, json!({"claim":identity})).await;
            assert_eq!(reply["endpoint"]["id"], id);
            assert_eq!(report(&mut core, fresh).await, marked());
            let reply = call(&mut core, client, "prompted", json!({})).await;
            assert_eq!(reply["prompted"], true);
            assert_eq!(report(&mut core, fresh).await, marked());
        }
        let _ = std::fs::remove_dir_all(&core.paths.dir);
    }
}
