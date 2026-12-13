mod messages_support;

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use messages_support::{TestCore, params};
use scp_broker::core::{Core, SharedCore, now_ms};
use scp_broker::messages::Origin;
use scp_broker::notify::{TRIES, pass, run};
use scp_broker::paths::Paths;
use scp_broker::proto::Limits;
use scp_broker::store::{SqlValue, Storage, sqlite::SqliteStore};
use serde_json::{Value, json};
use tokio::sync::Mutex;

const MINUTE: i64 = 60_000;

/// a send as the broker's entry makes it: `decided` first, then storage with what it checked
async fn send(core: &SharedCore, from: &str, value: Value) -> Value {
    let mut core = core.lock().await;
    let mut send = params(value);
    let decided = core.decided(from, &mut send).await.expect("decided");
    let human = core.human_id().await.expect("human").as_deref() == Some(from);
    let origin = Origin {
        tty: human.then_some(true),
        ..Origin::default()
    };
    core.send_message(from, &send, decided.onto(origin))
        .await
        .expect("send")
}

/// a decision from `sender` to the human, with `extra` merged into the send and `kind` as its type
async fn decide(core: &SharedCore, kind: &str, extra: Value) -> String {
    let mut asked = json!({"to": "local/", "kind": "request", "ttl_s": 86_400, "decision": {"type": kind, "title": "Ship it?", "context": "the release notes are ready", "options": [{"id": "yes", "label": "Ship", "recommended": true}, {"id": "no", "label": "Hold"}]}});
    for (key, value) in extra.as_object().expect("extra") {
        asked[key] = value.clone();
    }
    send(core, "sender", asked).await["id"]
        .as_str()
        .expect("id")
        .to_owned()
}

async fn answer(core: &SharedCore, id: &str) {
    let human = core
        .lock()
        .await
        .human_id()
        .await
        .expect("human")
        .expect("a human row");
    send(
        core,
        &human,
        json!({"to": "local/sender", "kind": "reply", "reply_to": id, "choice": "no"}),
    )
    .await;
}

struct Rig {
    core: SharedCore,
    store: Arc<SqliteStore>,
    dir: PathBuf,
    log: PathBuf,
}

/// a core whose one notifier `fake` appends its stdin to a log and exits `code`, with `stderr` on its stderr
async fn rig(code: i32, stderr: &str) -> Rig {
    let test = TestCore::new().await;
    let dir = test.dir.clone();
    let log = dir.join("runs.log");
    let script = dir.join("notify.sh");
    std::fs::write(
        &script,
        format!("#!/bin/sh\ncat >> \"$1\"\necho '{stderr}' >&2\nexit {code}\n"),
    )
    .expect("script");
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).expect("mode");
    configure(
        &dir,
        json!({"fake": {"command": [script, log], "timeout_s": 5}}),
    );
    Rig {
        core: Arc::new(Mutex::new(test.core)),
        store: test.store,
        dir,
        log,
    }
}

impl Rig {
    async fn finish(self) {
        let core = Arc::try_unwrap(self.core)
            .ok()
            .expect("sole core")
            .into_inner();
        TestCore {
            core,
            store: self.store,
            dir: self.dir,
        }
        .close()
        .await;
    }
}

fn configure(dir: &Path, notifiers: Value) {
    std::fs::write(dir.join("notifiers.json"), notifiers.to_string()).expect("notifiers.json");
}

/// the events the fake notifier received
fn runs(log: &Path) -> Vec<Value> {
    std::fs::read_to_string(log)
        .unwrap_or_default()
        .lines()
        .map(|line| serde_json::from_str(line).expect("one JSON line per run"))
        .collect()
}

/// one pass at `now`, waited for: how many runs it started
async fn tick(core: &SharedCore, now: i64) -> usize {
    let handles = pass(core, now).await;
    let started = handles.len();
    for handle in handles {
        handle.await.expect("run");
    }
    started
}

async fn rows(store: &SqliteStore, query: &str, args: &[SqlValue]) -> Vec<Value> {
    store
        .all(query, args)
        .await
        .expect("query")
        .into_iter()
        .map(|row| {
            Value::Object(
                row.into_iter()
                    .map(|(k, v)| {
                        let v = match v {
                            SqlValue::Null => Value::Null,
                            SqlValue::Int(n) => json!(n),
                            SqlValue::Real(n) => json!(n),
                            SqlValue::Text(t) => json!(t),
                        };
                        (k, v)
                    })
                    .collect(),
            )
        })
        .collect()
}

#[tokio::test]
async fn an_open_public_choice_is_notified_once_after_its_wait_and_not_again_after_a_restart() {
    let rig = rig(0, "").await;
    let start = now_ms();
    let open = decide(&rig.core, "choice", json!({})).await;
    decide(&rig.core, "choice", json!({"data_class": "private"})).await;
    decide(&rig.core, "review", json!({})).await;
    let answered = decide(&rig.core, "choice", json!({})).await;
    answer(&rig.core, &answered).await;

    assert_eq!(tick(&rig.core, start).await, 0);
    assert_eq!(tick(&rig.core, start + 4 * MINUTE).await, 0);
    assert_eq!(tick(&rig.core, start + 6 * MINUTE).await, 1);
    let events = runs(&rig.log);
    assert_eq!(events.len(), 1);
    let event = &events[0];
    assert_eq!(event["scp"], 1);
    assert_eq!(event["event"], "decision");
    assert_eq!(event["id"], open.as_str());
    assert_eq!(event["from"], "local/sender");
    assert_eq!(event["title"], "Ship it?");
    assert_eq!(
        event["options"],
        json!([{"id": "yes", "label": "Ship"}, {"id": "no", "label": "Hold"}])
    );
    assert!(
        event["body"]
            .as_str()
            .expect("body")
            .contains("Options:\n- [yes] Ship (recommended)\n- [no] Hold")
    );
    assert!((350..=360).contains(&event["age_s"].as_i64().expect("age")));
    assert!(
        event["created_at"]
            .as_str()
            .is_some_and(|t| t.ends_with('Z'))
    );
    assert!(event["machine"].is_string());

    assert_eq!(tick(&rig.core, start + 30 * MINUTE).await, 0);
    let audit = rows(
        &rig.store,
        "SELECT ref, detail FROM audit WHERE event = 'notify'",
        &[],
    )
    .await;
    assert_eq!(audit.len(), 1);
    let detail: Value =
        serde_json::from_str(audit[0]["detail"].as_str().expect("detail")).expect("json");
    assert_eq!(audit[0]["ref"], open.as_str());
    assert_eq!(
        (
            detail["notifier"].as_str(),
            detail["decision"].as_str(),
            detail["ok"].as_bool(),
            detail["code"].as_i64()
        ),
        (Some("fake"), Some(open.as_str()), Some(true), Some(0))
    );
    assert!(
        !audit[0]["detail"]
            .as_str()
            .expect("detail")
            .contains("Ship")
    );

    let restarted = Core::new(
        rig.store.clone(),
        Limits::default(),
        Paths::new(rig.dir.clone()),
        rig.dir.join("policy.json"),
    )
    .await
    .expect("restarted core");
    let restarted = Arc::new(Mutex::new(restarted));
    assert_eq!(tick(&restarted, start + 60 * MINUTE).await, 0);
    assert_eq!(runs(&rig.log).len(), 1);
    drop(restarted);
    rig.finish().await;
}

#[tokio::test]
async fn a_second_notifier_sends_on_its_own_wait() {
    let rig = rig(0, "").await;
    let start = now_ms();
    let open = decide(&rig.core, "choice", json!({})).await;
    let script = rig.dir.join("notify.sh");
    let other = rig.dir.join("other.log");
    configure(
        &rig.dir,
        json!({"fake": {"command": [script, rig.log]}, "late": {"command": [script, other], "after_s": 900}}),
    );
    assert_eq!(tick(&rig.core, start + 6 * MINUTE).await, 1);
    assert_eq!(tick(&rig.core, start + 16 * MINUTE).await, 1);
    assert_eq!(tick(&rig.core, start + 30 * MINUTE).await, 0);
    assert_eq!(runs(&rig.log)[0]["id"], open.as_str());
    assert_eq!(runs(&other)[0]["id"], open.as_str());
    rig.finish().await;
}

#[tokio::test]
async fn a_decision_answered_closed_or_expired_after_it_was_picked_is_not_sent() {
    let rig = rig(0, "").await;
    let start = now_ms();
    let answered = decide(&rig.core, "choice", json!({})).await;
    let closed = decide(&rig.core, "choice", json!({})).await;
    let expired = decide(&rig.core, "choice", json!({})).await;
    let due = start + 6 * MINUTE;
    let jobs = rig.core.lock().await.notices_due(due).await.expect("due");
    assert_eq!(jobs.len(), 3);
    answer(&rig.core, &answered).await;
    rows(
        &rig.store,
        "UPDATE messages SET answered_at = ? WHERE id = ?",
        &[SqlValue::Int(now_ms()), SqlValue::Text(closed.clone())],
    )
    .await;
    rows(
        &rig.store,
        "UPDATE messages SET expires_at = ? WHERE id = ?",
        &[SqlValue::Int(due - 1), SqlValue::Text(expired)],
    )
    .await;
    for job in jobs {
        run(rig.core.clone(), job, due).await;
    }
    assert!(runs(&rig.log).is_empty());
    assert!(
        rows(
            &rig.store,
            "SELECT * FROM audit WHERE event = 'notify'",
            &[]
        )
        .await
        .is_empty()
    );
    assert!(
        rig.core
            .lock()
            .await
            .notices_due(due)
            .await
            .expect("due")
            .is_empty()
    );
    rig.finish().await;
}

#[tokio::test]
async fn a_failing_notifier_is_retried_with_backoff_a_bounded_number_of_times_and_never_marked() {
    let rig = rig(3, "boom").await;
    let start = now_ms();
    let open = decide(&rig.core, "choice", json!({})).await;
    let mut at = start + 6 * MINUTE;
    assert_eq!(tick(&rig.core, at).await, 1);
    let notice = |store: Arc<SqliteStore>| async move {
        rows(
            &store,
            "SELECT notified_at, tried_at, fails FROM decision_notices",
            &[],
        )
        .await
    };
    assert_eq!(
        notice(rig.store.clone()).await,
        [json!({"notified_at": null, "tried_at": at, "fails": 1})]
    );
    assert_eq!(tick(&rig.core, at + 59_000).await, 0);
    at += 60_000;
    assert_eq!(tick(&rig.core, at).await, 1);
    assert_eq!(tick(&rig.core, at + 119_000).await, 0);
    at += 120_000;
    assert_eq!(tick(&rig.core, at).await, 1);
    for _ in 3..TRIES {
        at += 15 * MINUTE;
        assert_eq!(tick(&rig.core, at).await, 1);
    }
    assert_eq!(tick(&rig.core, at + 20 * MINUTE).await, 0);
    assert_eq!(runs(&rig.log).len(), TRIES as usize);
    assert_eq!(
        notice(rig.store.clone()).await,
        [json!({"notified_at": null, "tried_at": at, "fails": TRIES})]
    );
    let audit = rows(
        &rig.store,
        "SELECT ref, detail FROM audit WHERE event = 'notify'",
        &[],
    )
    .await;
    assert_eq!(audit.len(), TRIES as usize);
    let detail: Value =
        serde_json::from_str(audit[0]["detail"].as_str().expect("detail")).expect("json");
    assert_eq!(audit[0]["ref"], open.as_str());
    assert_eq!(
        (
            detail["ok"].as_bool(),
            detail["code"].as_i64(),
            detail["error"].as_str()
        ),
        (Some(false), Some(3), Some("exit 3: boom"))
    );
    rig.finish().await;
}

#[tokio::test]
async fn a_run_leaves_the_core_free_and_is_not_started_twice() {
    let rig = rig(0, "").await;
    let start = now_ms();
    decide(&rig.core, "choice", json!({})).await;
    configure(
        &rig.dir,
        json!({"fake": {"command": ["/bin/sh", "-c", "sleep 1; cat >> \"$0\"", rig.log]}}),
    );
    let began = std::time::Instant::now();
    let handles = pass(&rig.core, start + 6 * MINUTE).await;
    assert!(began.elapsed() < std::time::Duration::from_millis(900));
    assert_eq!(handles.len(), 1);
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    assert!(rig.core.try_lock().is_ok());
    assert_eq!(tick(&rig.core, start + 7 * MINUTE).await, 0);
    for handle in handles {
        handle.await.expect("run");
    }
    assert_eq!(runs(&rig.log).len(), 1);
    rig.finish().await;
}
