//! A retirement queued inside a transaction counts only once that transaction commits: an operator's member stays, and its
//! prompts stay answerable, through a takeover or an incarnation that rolls back after queuing it.
mod messages_support;

use std::sync::atomic::Ordering;

use messages_support::{TestCore, params};
use scp_broker::core::now_ms;
use scp_broker::prompts::Ask;
use scp_broker::state::ConnectionId;
use scp_broker::store::Storage;
use serde_json::{Map, Value, json};
use tokio::sync::{mpsc, oneshot};

const CAPS: [&str; 1] = ["local_addresses"];
/// aborts the audit row a takeover writes after its retirement is queued
const REJECT_TAKEOVER: &str = "CREATE TRIGGER reject_take BEFORE INSERT ON audit WHEN NEW.event = 'take_over' BEGIN SELECT RAISE(ABORT, 'rolled back'); END";

struct Rig {
    test: TestCore,
    notes: mpsc::UnboundedReceiver<Value>,
    lead: ConnectionId,
    lead_id: String,
    human: ConnectionId,
}

fn drain(notes: &mut mpsc::UnboundedReceiver<Value>) -> Vec<Value> {
    std::iter::from_fn(|| notes.try_recv().ok()).collect()
}

fn ended(notes: &mut mpsc::UnboundedReceiver<Value>) -> Vec<Value> {
    drain(notes)
        .into_iter()
        .filter(|n| n["method"] == "member_end")
        .map(|n| n["params"]["reason"].clone())
        .collect()
}

/// an operator whose start grant placed `local/lead`, held by harness session `perm-session` of process `pid:999991:settle`
async fn rig() -> Rig {
    let mut test = TestCore::new().await;
    test.core.approvals.store(true, Ordering::SeqCst);
    let core = &mut test.core;
    let operator = core.state.connect();
    let (tx, mut notes) = mpsc::unbounded_channel();
    core.state.connections.get_mut(&operator).unwrap().events = Some(tx);
    let hello = json!({"protocol": "scp/1", "operator": true, "capabilities": CAPS});
    core.dispatch(operator, "hello", &params(hello))
        .await
        .expect("operator");
    let grant = core
        .dispatch(operator, "grant", &params(json!({"name": "lead"})))
        .await
        .expect("start grant");
    let lead = core.state.connect();
    let claim = json!({"protocol": "scp/1", "capabilities": CAPS, "instance": "mcp-lead",
        "claim": {"handle": "lead", "harness": "claude-code", "grant": grant["token"], "process": "pid:999991:settle", "session": "env:perm", "harness_session": "perm-session"}});
    let bound = core
        .dispatch(lead, "hello", &params(claim))
        .await
        .expect("lead");
    let started: Vec<Value> = drain(&mut notes)
        .into_iter()
        .filter(|n| n["method"] == "started")
        .collect();
    assert_eq!(started.len(), 1, "{started:?}");
    assert_eq!(started[0]["params"]["approvals"], true);
    let human = core.state.connect();
    let hello = json!({"protocol": "scp/1", "capabilities": CAPS, "human": true, "tty": true});
    core.dispatch(human, "hello", &params(hello))
        .await
        .expect("human");
    Rig {
        test,
        notes,
        lead,
        lead_id: bound["endpoint"]["id"].as_str().unwrap().to_owned(),
        human,
    }
}

/// an open prompt of the lead's session, and the receiver its answer or withdrawal reaches
fn prompt(r: &Rig) -> oneshot::Receiver<bool> {
    let mut fields = Map::new();
    fields.insert("tool_name".into(), json!("Bash"));
    let ask = Ask {
        process: "pid:999991:settle".into(),
        session: "perm-session".into(),
        fields,
        ends: now_ms() + 60_000,
        live: Box::new(|| true),
    };
    r.test.core.state.open_prompt(ask).expect("prompt").1
}

/// an offline endpoint `old` the lead can take over
async fn old(r: &mut Rig) -> scp_broker::store::Row {
    let core = &mut r.test.core;
    let old = core.state.connect();
    let hello = json!({"protocol": "scp/1", "capabilities": CAPS, "claim": {"handle": "old", "harness": "claude-code"}});
    core.dispatch(old, "hello", &params(hello))
        .await
        .expect("old");
    core.disconnect(old).await;
    r.test
        .store
        .all(
            "UPDATE endpoints SET last_seen = 1, hook_seen = NULL WHERE handle = 'old'",
            &[],
        )
        .await
        .unwrap();
    r.test.core.by_handle("old").await.unwrap().expect("old")
}

#[tokio::test]
async fn a_takeover_called_on_its_own_settles_its_retirement_by_its_outcome() {
    let mut r = rig().await;
    let held = old(&mut r).await;
    let mut waiting = prompt(&r);
    let _ = drain(&mut r.notes);
    let row = r.test.core.must_endpoint(&r.lead_id).await.unwrap();
    r.test.store.all(REJECT_TAKEOVER, &[]).await.unwrap();
    assert!(r.test.core.take_over(&row, &held, "human").await.is_err());
    // the fail-safe a later call runs settles nothing that rolled back
    r.test.core.state.settle(true);
    assert!(ended(&mut r.notes).is_empty());
    assert!(
        matches!(waiting.try_recv(), Err(oneshot::error::TryRecvError::Empty)),
        "the prompt stays answerable"
    );
    r.test
        .store
        .all("DROP TRIGGER reject_take", &[])
        .await
        .unwrap();
    r.test
        .core
        .take_over(&row, &held, "human")
        .await
        .expect("committed");
    assert_eq!(ended(&mut r.notes), [json!("takeover")]);
    assert!(
        matches!(
            waiting.try_recv(),
            Err(oneshot::error::TryRecvError::Closed)
        ),
        "the prompt is withdrawn"
    );
    r.test.close().await;
}

#[tokio::test]
async fn a_rename_takeover_that_rolls_back_after_its_retirement_keeps_the_member() {
    let mut r = rig().await;
    old(&mut r).await;
    let _ = drain(&mut r.notes);
    r.test.store.all(REJECT_TAKEOVER, &[]).await.unwrap();
    let rename = params(json!({"endpoint": "local/lead", "handle": "old", "take_over": true}));
    let refused = r.test.core.dispatch(r.human, "rename", &rename).await;
    assert!(refused.is_err(), "{refused:?}");
    let _ = r
        .test
        .core
        .dispatch(r.human, "list", &params(json!({})))
        .await;
    assert!(ended(&mut r.notes).is_empty(), "a later call settles none");
    r.test
        .store
        .all("DROP TRIGGER reject_take", &[])
        .await
        .unwrap();
    r.test
        .core
        .dispatch(r.human, "rename", &rename)
        .await
        .expect("committed");
    assert_eq!(ended(&mut r.notes), [json!("takeover")]);
    r.test.close().await;
}

#[tokio::test]
async fn an_incarnation_that_rolls_back_keeps_the_member_and_a_committed_one_ends_it() {
    let mut r = rig().await;
    r.test.core.disconnect(r.lead).await;
    let _ = drain(&mut r.notes);
    // the reset's last update fails after the retirement was queued
    r.test.store.all("CREATE TRIGGER reject_reset BEFORE UPDATE OF reset_at ON endpoints BEGIN SELECT RAISE(ABORT, 'rolled back'); END", &[]).await.unwrap();
    let hello = params(
        json!({"protocol": "scp/1", "capabilities": CAPS, "instance": "mcp-next",
        "claim": {"handle": "lead", "harness": "claude-code", "process": "pid:999992:other", "session": "env:next", "harness_session": "next-session"}}),
    );
    let next = r.test.core.state.connect();
    let refused = r.test.core.dispatch(next, "hello", &hello).await;
    assert!(refused.is_err(), "{refused:?}");
    assert!(ended(&mut r.notes).is_empty());
    r.test
        .store
        .all("DROP TRIGGER reject_reset", &[])
        .await
        .unwrap();
    let next = r.test.core.state.connect();
    r.test
        .core
        .dispatch(next, "hello", &hello)
        .await
        .expect("the next process claims lead");
    assert_eq!(ended(&mut r.notes), [json!("incarnation")]);
    r.test.close().await;
}

/// a transient hook connection's claim, closed again; the endpoint it bound, or its refusal
async fn hook(r: &mut Rig, claim: &Value) -> Result<String, scp_broker::proto::RpcError> {
    let conn = r.test.core.state.connect();
    let hello =
        json!({"protocol": "scp/1", "capabilities": CAPS, "transient": true, "claim": claim});
    r.test.core.dispatch(conn, "hello", &params(hello)).await?;
    let bound = r.test.core.state.connections[&conn]
        .endpoint
        .clone()
        .unwrap_or_default();
    if claim["harness_session"] == "perm-session" {
        let event = json!({"kind": "tool", "session_id": "perm-session"});
        r.test
            .core
            .dispatch(conn, "event", &params(event))
            .await
            .expect("event");
    }
    r.test.core.disconnect(conn).await;
    Ok(bound)
}

/// the lead's own session, seen by a hook of its harness instance
fn origin() -> Value {
    json!({"handle": "lead", "harness": "claude-code", "process": "pid:999991:settle", "session": "env:perm", "harness_session": "perm-session"})
}

#[tokio::test]
async fn a_relink_that_rolls_back_keeps_the_member() {
    let mut r = rig().await;
    hook(&mut r, &origin()).await.unwrap();
    let fresh = r.test.core.state.connect();
    let claim = json!({"protocol": "scp/1", "capabilities": CAPS, "instance": "mcp-fresh",
        "claim": {"handle": "other", "harness": "claude-code", "process": "pid:999982:settle", "session": "env:fresh", "harness_session": "fresh-a", "harness_origin": "perm-session"}});
    r.test
        .core
        .dispatch(fresh, "hello", &params(claim))
        .await
        .expect("fresh");
    let _ = drain(&mut r.notes);
    r.test.store.all(REJECT_TAKEOVER, &[]).await.unwrap();
    let relink = params(json!({"live": true}));
    let refused = r.test.core.dispatch(r.human, "relink", &relink).await;
    assert!(refused.is_err(), "{refused:?}");
    assert!(ended(&mut r.notes).is_empty());
    r.test
        .store
        .all("DROP TRIGGER reject_take", &[])
        .await
        .unwrap();
    let relinked = r
        .test
        .core
        .dispatch(r.human, "relink", &relink)
        .await
        .unwrap();
    assert_eq!(relinked["relinked"][0]["retired"], json!(r.lead_id));
    assert_eq!(ended(&mut r.notes), [json!("takeover")]);
    r.test.close().await;
}

#[tokio::test]
async fn a_hand_off_that_rolls_back_keeps_the_member() {
    let mut r = rig().await;
    hook(&mut r, &origin()).await.unwrap();
    let key = "pid:1:Thu-Oct-15-10:00:00-2026";
    let fork = json!({"handle": "app", "harness": "claude-code", "process": key, "session": key, "lineage": [key],
        "harness_session": "fork-a", "harness_origin": "perm-session", "harness_handoff": true});
    let first = hook(&mut r, &fork).await.unwrap();
    assert_ne!(first, r.lead_id);
    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    let _ = drain(&mut r.notes);
    r.test.store.all(REJECT_TAKEOVER, &[]).await.unwrap();
    let refused = hook(&mut r, &fork).await;
    assert!(refused.is_err(), "{refused:?}");
    assert!(ended(&mut r.notes).is_empty());
    r.test
        .store
        .all("DROP TRIGGER reject_take", &[])
        .await
        .unwrap();
    assert_eq!(
        hook(&mut r, &fork).await.unwrap(),
        first,
        "the fork keeps its endpoint and takes the name"
    );
    assert_eq!(ended(&mut r.notes), [json!("takeover")]);
    r.test.close().await;
}

#[tokio::test]
async fn a_hand_off_refused_after_its_retirement_in_a_hello_that_commits_keeps_the_member() {
    let mut r = rig().await;
    hook(&mut r, &origin()).await.unwrap();
    let key = "pid:1:Thu-Oct-15-10:00:00-2026";
    let fork = json!({"handle": "app", "harness": "claude-code", "process": key, "session": key, "lineage": [key],
        "harness_session": "fork-a", "harness_origin": "perm-session", "harness_handoff": true});
    let first = hook(&mut r, &fork).await.unwrap();
    assert_ne!(first, r.lead_id);
    // adopted under the fork's endpoint, the member is refused to it only after the takeover queued its retirement
    let adopt = params(json!({"endpoint": "local/lead", "parent": "local/app"}));
    r.test
        .core
        .dispatch(r.human, "adopt", &adopt)
        .await
        .expect("adopt");
    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    let _ = drain(&mut r.notes);
    assert!(hook(&mut r, &fork).await.is_ok(), "the hello commits");
    assert!(ended(&mut r.notes).is_empty());
    r.test.close().await;
}

#[tokio::test]
async fn a_process_takeover_that_loses_its_race_keeps_the_member() {
    let mut r = rig().await;
    let next = scp_broker::session::HookOf {
        transient: true,
        process: Some(format!("pid:{}:next", std::process::id())),
        harness_session: Some("perm-session".into()),
        connection: None,
    };
    let before = r.test.core.must_endpoint(&r.lead_id).await.unwrap();
    let raced = format!(
        "UPDATE endpoints SET report_epoch = report_epoch + 1 WHERE id = '{}'",
        r.lead_id
    );
    r.test.store.all(&raced, &[]).await.unwrap();
    let _ = drain(&mut r.notes);
    assert!(
        !r.test.core.holds(&before, &next).await.unwrap(),
        "another hook took it first"
    );
    assert!(ended(&mut r.notes).is_empty());
    let now = r.test.core.must_endpoint(&r.lead_id).await.unwrap();
    assert!(r.test.core.holds(&now, &next).await.unwrap());
    assert_eq!(ended(&mut r.notes), [json!("process")]);
    r.test.close().await;
}
