//! The notifier's queries on the engine under test (`SCP_TEST_STORE=turso` with the turso feature, else sqlite).

#[path = "fixtures/store_support.rs"]
mod support;

use std::os::unix::fs::PermissionsExt;
use std::sync::Arc;

use scp_broker::core::{Core, SharedCore, now_ms};
use scp_broker::messages::Origin;
use scp_broker::notify::pass;
use scp_broker::paths::Paths;
use scp_broker::proto::Limits;
use scp_broker::store::SqlValue;
use serde_json::json;
use support::{TempStore, json_rows};
use tokio::sync::Mutex;

const MINUTE: i64 = 60_000;

async fn tick(core: &SharedCore, skew: i64) -> usize {
    let handles = pass(core, skew).await;
    let started = handles.len();
    for handle in handles {
        handle.await.expect("run");
    }
    started
}

#[tokio::test]
async fn a_notifier_fails_once_then_marks_its_decision_on_the_engine_under_test() {
    let temp = TempStore::new().await;
    let core = Core::new(
        temp.store.clone(),
        Limits::default(),
        Paths::new(temp.dir.clone()),
        temp.dir.join("policy.json"),
    )
    .await
    .expect("core");
    temp.store.all("INSERT INTO endpoints (id,handle,kind,created_at,last_seen,connections,depth,tree) VALUES ('sender','sender','agent',?,?,1,0,'sender')", &[SqlValue::Int(now_ms()), SqlValue::Int(now_ms())]).await.expect("sender");
    let core: SharedCore = Arc::new(Mutex::new(core));
    {
        let mut core = core.lock().await;
        let mut send = json!({"to": "local/", "kind": "request", "decision": {"title": "Ship it?", "options": [{"id": "yes", "label": "Ship"}]}})
            .as_object()
            .expect("send")
            .clone();
        let decided = core.decided("sender", &mut send).await.expect("decided");
        core.send_message("sender", &send, decided.onto(Origin::default()))
            .await
            .expect("decision");
    }
    let log = temp.dir.join("runs.log");
    let script = temp.dir.join("notify.sh");
    std::fs::write(&script, "#!/bin/sh\nif [ -e \"$1.once\" ]; then cat >> \"$1\"; exit 0; fi\ntouch \"$1.once\"\nexit 1\n").expect("script");
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).expect("mode");
    std::fs::write(
        temp.dir.join("notifiers.json"),
        json!({"fake": {"command": [script, log]}}).to_string(),
    )
    .expect("notifiers.json");

    assert_eq!(tick(&core, 6 * MINUTE).await, 1);
    let notice = || async {
        json_rows(
            temp.store
                .all(
                    "SELECT notified_at IS NOT NULL AS done, fails FROM decision_notices",
                    &[],
                )
                .await
                .expect("notices"),
        )
    };
    assert_eq!(notice().await, json!([{"done": 0, "fails": 1}]));
    assert_eq!(tick(&core, 6 * MINUTE + 30_000).await, 0);
    assert_eq!(tick(&core, 6 * MINUTE + 61_000).await, 1);
    assert_eq!(notice().await, json!([{"done": 1, "fails": 1}]));
    assert_eq!(tick(&core, 60 * MINUTE).await, 0);
    assert_eq!(
        std::fs::read_to_string(&log).expect("log").lines().count(),
        1
    );
    let audited = json_rows(
        temp.store
            .all(
                "SELECT COUNT(*) AS n FROM audit WHERE event = 'notify'",
                &[],
            )
            .await
            .expect("audit"),
    );
    assert_eq!(audited, json!([{"n": 2}]));
    drop(core);
    temp.close().await;
}
