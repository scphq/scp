mod messages_support;

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use messages_support::{TestCore, params};
use scp_broker::core::{Core, SharedCore, now_ms};
use scp_broker::messages::Origin;
use scp_broker::notify::{RUNNING_MAX, RUNNING_PER_NOTIFIER, pass, run};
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

/// a decision from `from` to the human, with `extra` merged into the send and `kind` as its type
async fn decide_as(core: &SharedCore, from: &str, kind: &str, extra: Value) -> String {
    let mut asked = json!({"to": "local/", "kind": "request", "ttl_s": 86_400, "decision": {"type": kind, "title": "Ship it?", "context": "the release notes are ready", "options": [{"id": "yes", "label": "Ship", "recommended": true}, {"id": "no", "label": "Hold"}]}});
    for (key, value) in extra.as_object().expect("extra") {
        asked[key] = value.clone();
    }
    send(core, from, asked).await["id"]
        .as_str()
        .expect("id")
        .to_owned()
}

async fn decide(core: &SharedCore, kind: &str, extra: Value) -> String {
    decide_as(core, "sender", kind, extra).await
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

    /// a notifier that appends its stdin to `log`, waiting first, when `gate` is given, until that file exists
    fn appending(&self, log: &Path, gate: Option<&Path>) -> Value {
        match gate {
            None => json!(["/bin/sh", "-c", "cat >> \"$0\"", log]),
            Some(gate) => json!([
                "/bin/sh",
                "-c",
                "while [ ! -e \"$1\" ]; do sleep 0.05; done; cat >> \"$0\"",
                log,
                gate
            ]),
        }
    }

    fn configure(&self, notifiers: Value) {
        std::fs::write(self.dir.join("notifiers.json"), notifiers.to_string())
            .expect("notifiers.json");
    }

    async fn restarted(&self) -> SharedCore {
        let core = Core::new(
            self.store.clone(),
            Limits::default(),
            Paths::new(self.dir.clone()),
            self.dir.join("policy.json"),
        )
        .await
        .expect("restarted core");
        Arc::new(Mutex::new(core))
    }
}

/// a core whose one notifier `fake` appends its stdin to a log, then prints `stderr` and exits `code`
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
    let rig = Rig {
        core: Arc::new(Mutex::new(test.core)),
        store: test.store,
        dir,
        log,
    };
    rig.configure(json!({"fake": {"command": [script, rig.log], "timeout_s": 5}}));
    rig
}

/// the events a notifier received
fn runs(log: &Path) -> Vec<Value> {
    std::fs::read_to_string(log)
        .unwrap_or_default()
        .lines()
        .map(|line| serde_json::from_str(line).expect("one JSON line per run"))
        .collect()
}

/// one pass `skew` ms ahead of the clock, waited for: how many runs it started
async fn tick(core: &SharedCore, skew: i64) -> usize {
    let handles = pass(core, skew).await;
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

/// the notify audit details, oldest first
async fn audited(store: &SqliteStore) -> Vec<Value> {
    rows(
        store,
        "SELECT detail FROM audit WHERE event = 'notify' ORDER BY id",
        &[],
    )
    .await
    .iter()
    .map(|row| serde_json::from_str(row["detail"].as_str().expect("detail")).expect("json"))
    .collect()
}

#[tokio::test]
async fn an_open_public_choice_is_notified_once_after_its_wait_and_not_again_after_a_restart() {
    let rig = rig(0, "").await;
    let open = decide(&rig.core, "choice", json!({})).await;
    decide(&rig.core, "choice", json!({"data_class": "private"})).await;
    decide(&rig.core, "review", json!({})).await;
    let answered = decide(&rig.core, "choice", json!({})).await;
    answer(&rig.core, &answered).await;

    assert_eq!(tick(&rig.core, 0).await, 0);
    assert_eq!(tick(&rig.core, 4 * MINUTE).await, 0);
    let before = now_ms();
    assert_eq!(tick(&rig.core, 6 * MINUTE).await, 1);
    let after = now_ms();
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
    let created = rows(
        &rig.store,
        "SELECT created_at FROM messages WHERE id = ?",
        &[SqlValue::Text(open.clone())],
    )
    .await[0]["created_at"]
        .as_i64()
        .expect("created_at");
    let age = event["age_s"].as_i64().expect("age");
    assert!(
        (before + 6 * MINUTE - created) / 1000 <= age
            && age <= (after + 6 * MINUTE - created) / 1000
    );
    assert!(
        event["created_at"]
            .as_str()
            .is_some_and(|t| t.ends_with('Z'))
    );
    assert!(event["machine"].is_string());

    assert_eq!(tick(&rig.core, 30 * MINUTE).await, 0);
    let audit = rows(
        &rig.store,
        "SELECT ref, detail FROM audit WHERE event = 'notify'",
        &[],
    )
    .await;
    assert_eq!(audit.len(), 1);
    assert_eq!(audit[0]["ref"], open.as_str());
    let detail = &audited(&rig.store).await[0];
    assert_eq!(
        (
            detail["notifier"].as_str(),
            detail["decision"].as_str(),
            detail["ok"].as_bool(),
            detail["code"].as_i64()
        ),
        (Some("fake"), Some(open.as_str()), Some(true), Some(0))
    );
    assert!(detail.get("error").is_none());

    let restarted = rig.restarted().await;
    assert_eq!(tick(&restarted, 60 * MINUTE).await, 0);
    assert_eq!(runs(&rig.log).len(), 1);
    drop(restarted);
    rig.finish().await;
}

#[tokio::test]
async fn a_second_notifier_sends_on_its_own_wait() {
    let rig = rig(0, "").await;
    let open = decide(&rig.core, "choice", json!({})).await;
    let other = rig.dir.join("other.log");
    rig.configure(json!({"fake": {"command": rig.appending(&rig.log, None)}, "late": {"command": rig.appending(&other, None), "after_s": 900}}));
    assert_eq!(tick(&rig.core, 6 * MINUTE).await, 1);
    assert_eq!(tick(&rig.core, 16 * MINUTE).await, 1);
    assert_eq!(tick(&rig.core, 30 * MINUTE).await, 0);
    assert_eq!(runs(&rig.log)[0]["id"], open.as_str());
    assert_eq!(runs(&other)[0]["id"], open.as_str());
    rig.finish().await;
}

#[tokio::test]
async fn a_decision_answered_closed_or_expired_after_it_was_picked_is_not_sent() {
    let rig = rig(0, "").await;
    let answered = decide(&rig.core, "choice", json!({})).await;
    let closed = decide(&rig.core, "choice", json!({})).await;
    let expired = decide(&rig.core, "choice", json!({})).await;
    let due = now_ms() + 6 * MINUTE;
    let jobs = rig.core.lock().await.notices_due(due).await.expect("due");
    assert_eq!(jobs.len(), 3.min(RUNNING_PER_NOTIFIER));
    let picked: Vec<String> = jobs.iter().map(|j| j.decision.clone()).collect();
    answer(&rig.core, &answered).await;
    rows(
        &rig.store,
        "UPDATE messages SET answered_at = ? WHERE id = ?",
        &[SqlValue::Int(now_ms()), SqlValue::Text(closed.clone())],
    )
    .await;
    assert_eq!(picked, [answered, closed]);
    for job in jobs {
        run(rig.core.clone(), job, 6 * MINUTE).await;
    }
    assert_eq!(rig.core.lock().await.notifiers.in_flight(), 0);
    let jobs = rig.core.lock().await.notices_due(due).await.expect("due");
    assert_eq!(
        jobs.iter().map(|j| j.decision.as_str()).collect::<Vec<_>>(),
        [expired.as_str()]
    );
    let soon = now_ms() + 6 * MINUTE + 1000;
    rows(
        &rig.store,
        "UPDATE messages SET expires_at = ? WHERE id = ?",
        &[SqlValue::Int(soon), SqlValue::Text(expired)],
    )
    .await;
    tokio::time::sleep(Duration::from_millis(1100)).await;
    for job in jobs {
        run(rig.core.clone(), job, 6 * MINUTE).await;
    }
    assert!(runs(&rig.log).is_empty());
    assert!(audited(&rig.store).await.is_empty());
    assert_eq!(rig.core.lock().await.notifiers.in_flight(), 0);
    rig.finish().await;
}

#[tokio::test]
async fn a_notifier_removed_renamed_or_changed_after_it_was_picked_runs_nothing_and_the_next_pass_picks_afresh()
 {
    let rig = rig(0, "").await;
    decide(&rig.core, "choice", json!({})).await;
    let command = rig.appending(&rig.log, None);
    rig.configure(json!({"fake": {"command": command}}));
    let picked = |rig: &Rig| {
        let core = rig.core.clone();
        async move {
            core.lock()
                .await
                .notices_due(now_ms() + 6 * MINUTE)
                .await
                .expect("due")
        }
    };
    let other = rig.dir.join("other.log");
    for change in [
        json!({"renamed": {"command": command}}),
        json!({"renamed": {"command": rig.appending(&other, None)}}),
        json!({"renamed": {"command": rig.appending(&other, None), "after_s": 600}}),
    ] {
        let jobs = picked(&rig).await;
        assert_eq!(jobs.len(), 1);
        rig.configure(change);
        for job in jobs {
            run(rig.core.clone(), job, 6 * MINUTE).await;
        }
        assert!(runs(&rig.log).is_empty() && runs(&other).is_empty());
        assert_eq!(rig.core.lock().await.notifiers.in_flight(), 0);
    }
    assert_eq!(tick(&rig.core, 6 * MINUTE).await, 0);
    assert_eq!(tick(&rig.core, 11 * MINUTE).await, 1);
    assert_eq!(runs(&other).len(), 1);
    assert!(runs(&rig.log).is_empty());
    rig.finish().await;
}

#[tokio::test]
async fn a_failing_notifier_backs_off_then_keeps_retrying_while_the_decision_is_open_and_its_output_never_reaches_the_audit()
 {
    let rig = rig(3, "boom").await;
    let script = rig.dir.join("echo.sh");
    std::fs::write(&script, "#!/bin/sh\ninput=$(cat)\nprintf '%s\\n' \"$input\" >> \"$1\"\necho \"$input\"\necho \"$input\" >&2\nexit 3\n").expect("script");
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).expect("mode");
    rig.configure(json!({"fake": {"command": [script, rig.log]}}));
    let open = decide(&rig.core, "choice", json!({})).await;
    let notice = || {
        let store = rig.store.clone();
        async move {
            rows(
                &store,
                "SELECT notified_at, tried_at, fails FROM decision_notices",
                &[],
            )
            .await
        }
    };
    let mut skew = 6 * MINUTE;
    let before = now_ms();
    assert_eq!(tick(&rig.core, skew).await, 1);
    let row = &notice().await[0];
    assert_eq!(
        (&row["notified_at"], &row["fails"]),
        (&Value::Null, &json!(1))
    );
    let tried = row["tried_at"].as_i64().expect("tried_at");
    assert!(before + skew <= tried && tried <= now_ms() + skew);
    assert_eq!(tick(&rig.core, skew + 50_000).await, 0);
    skew += 61_000;
    assert_eq!(tick(&rig.core, skew).await, 1);
    assert_eq!(tick(&rig.core, skew + 110_000).await, 0);
    skew += 121_000;
    assert_eq!(tick(&rig.core, skew).await, 1);
    for _ in 3..12 {
        skew += 15 * MINUTE + 1000;
        assert_eq!(tick(&rig.core, skew).await, 1);
        assert_eq!(tick(&rig.core, skew + 7 * MINUTE).await, 0);
    }
    assert_eq!(runs(&rig.log).len(), 12);
    assert_eq!(notice().await[0]["fails"], 12);
    assert_eq!(notice().await[0]["notified_at"], Value::Null);
    let audit = audited(&rig.store).await;
    assert_eq!(audit.len(), 12);
    for detail in &audit {
        assert_eq!(
            (
                detail["ok"].as_bool(),
                detail["code"].as_i64(),
                detail["error"].as_str()
            ),
            (Some(false), Some(3), Some("exit 3"))
        );
    }
    let all = rows(&rig.store, "SELECT detail FROM audit", &[]).await;
    assert!(
        all.iter()
            .all(|row| !row["detail"].as_str().unwrap_or("").contains("Ship"))
    );
    assert_eq!(audit[0]["decision"], open.as_str());
    answer(&rig.core, &open).await;
    assert_eq!(tick(&rig.core, skew + 60 * MINUTE).await, 0);
    rig.finish().await;
}

#[tokio::test]
async fn a_run_leaves_the_core_free_and_the_caps_hold_per_notifier_and_in_all() {
    let rig = rig(0, "").await;
    for _ in 0..3 {
        decide(&rig.core, "choice", json!({})).await;
    }
    let gate = rig.dir.join("go");
    let logs: Vec<PathBuf> = ["a", "b", "c"]
        .iter()
        .map(|n| rig.dir.join(format!("{n}.log")))
        .collect();
    rig.configure(json!({"a": {"command": rig.appending(&logs[0], Some(&gate))}}));
    let mut handles = pass(&rig.core, 6 * MINUTE).await;
    assert_eq!(handles.len(), RUNNING_PER_NOTIFIER);
    assert_eq!(tick(&rig.core, 6 * MINUTE).await, 0);
    rig.configure(json!({
        "a": {"command": rig.appending(&logs[0], Some(&gate))},
        "b": {"command": rig.appending(&logs[1], Some(&gate))},
        "c": {"command": rig.appending(&logs[2], Some(&gate))},
    }));
    handles.extend(pass(&rig.core, 6 * MINUTE).await);
    assert_eq!(handles.len(), RUNNING_MAX);
    assert_eq!(rig.core.lock().await.notifiers.in_flight(), RUNNING_MAX);
    assert_eq!(tick(&rig.core, 6 * MINUTE).await, 0);
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(rig.core.try_lock().is_ok());
    assert!(logs.iter().all(|log| runs(log).is_empty()));
    std::fs::write(&gate, "").expect("gate");
    for handle in handles {
        handle.await.expect("run");
    }
    let counts: Vec<usize> = logs.iter().map(|log| runs(log).len()).collect();
    assert_eq!(counts, [2, 1, 1]);
    assert_eq!(tick(&rig.core, 6 * MINUTE).await, RUNNING_MAX);
    let counts: Vec<usize> = logs.iter().map(|log| runs(log).len()).collect();
    assert_eq!(counts, [3, 3, 2]);
    assert_eq!(tick(&rig.core, 6 * MINUTE).await, 1);
    assert_eq!(runs(&logs[2]).len(), 3);
    rig.finish().await;
}

#[tokio::test]
async fn a_result_the_store_refuses_is_written_by_a_later_pass_without_running_again() {
    let rig = rig(0, "").await;
    decide(&rig.core, "choice", json!({})).await;
    rows(&rig.store, "CREATE TRIGGER refuse_notices BEFORE INSERT ON decision_notices BEGIN SELECT RAISE(ABORT, 'refused'); END", &[]).await;
    assert_eq!(tick(&rig.core, 6 * MINUTE).await, 1);
    assert_eq!(runs(&rig.log).len(), 1);
    assert!(audited(&rig.store).await.is_empty());
    for minutes in [7, 8, 30] {
        assert_eq!(tick(&rig.core, minutes * MINUTE).await, 0);
    }
    assert_eq!(rig.core.lock().await.notifiers.unwritten(), 1);
    rows(&rig.store, "DROP TRIGGER refuse_notices", &[]).await;
    assert_eq!(tick(&rig.core, 31 * MINUTE).await, 0);
    assert_eq!(runs(&rig.log).len(), 1);
    assert_eq!(rig.core.lock().await.notifiers.unwritten(), 0);
    assert_eq!(audited(&rig.store).await.len(), 1);
    assert_eq!(
        rows(
            &rig.store,
            "SELECT notified_at IS NOT NULL AS done FROM decision_notices",
            &[]
        )
        .await,
        [json!({"done": 1})]
    );
    let restarted = rig.restarted().await;
    assert_eq!(tick(&restarted, 60 * MINUTE).await, 0);
    drop(restarted);
    rig.finish().await;
}

#[tokio::test]
async fn a_failed_run_the_store_refuses_is_due_again_by_its_own_time_and_an_unwritten_result_goes_with_its_decision()
 {
    let rig = rig(3, "boom").await;
    let open = decide(&rig.core, "choice", json!({})).await;
    rows(&rig.store, "CREATE TRIGGER refuse_notices BEFORE INSERT ON decision_notices BEGIN SELECT RAISE(ABORT, 'refused'); END", &[]).await;
    assert_eq!(tick(&rig.core, 6 * MINUTE).await, 1);
    assert_eq!(tick(&rig.core, 6 * MINUTE + 30_000).await, 0);
    assert_eq!(tick(&rig.core, 6 * MINUTE + 65_000).await, 1);
    assert_eq!(runs(&rig.log).len(), 2);
    assert_eq!(rig.core.lock().await.notifiers.unwritten(), 1);
    answer(&rig.core, &open).await;
    assert_eq!(tick(&rig.core, 20 * MINUTE).await, 0);
    assert_eq!(rig.core.lock().await.notifiers.unwritten(), 0);
    rig.finish().await;
}

#[tokio::test]
async fn an_audit_the_store_refuses_rolls_the_notice_back() {
    let rig = rig(0, "").await;
    decide(&rig.core, "choice", json!({})).await;
    rows(&rig.store, "CREATE TRIGGER refuse_notify BEFORE INSERT ON audit WHEN NEW.event = 'notify' BEGIN SELECT RAISE(ABORT, 'refused'); END", &[]).await;
    assert_eq!(tick(&rig.core, 6 * MINUTE).await, 1);
    assert!(
        rows(&rig.store, "SELECT * FROM decision_notices", &[])
            .await
            .is_empty()
    );
    assert_eq!(rig.core.lock().await.notifiers.unwritten(), 1);
    rows(&rig.store, "DROP TRIGGER refuse_notify", &[]).await;
    assert_eq!(tick(&rig.core, 7 * MINUTE).await, 0);
    assert_eq!(audited(&rig.store).await.len(), 1);
    assert_eq!(
        rows(
            &rig.store,
            "SELECT COUNT(*) AS n FROM decision_notices",
            &[]
        )
        .await,
        [json!({"n": 1})]
    );
    assert_eq!(runs(&rig.log).len(), 1);
    rig.finish().await;
}

#[tokio::test]
async fn a_pass_whose_second_notifier_cannot_be_read_takes_no_slot() {
    let rig = rig(0, "").await;
    let open = decide(&rig.core, "choice", json!({})).await;
    rig.configure(json!({"a": {"command": rig.appending(&rig.log, None)}, "b": {"command": rig.appending(&rig.log, None)}}));
    // a value the store cannot read, in a row only the second notifier's query joins
    rows(&rig.store, "INSERT INTO decision_notices (message_id, notifier, notified_at, tried_at, fails) VALUES (?, 'b', NULL, 0, X'00')", &[SqlValue::Text(open.clone())]).await;
    assert!(
        rig.core
            .lock()
            .await
            .notices_due(now_ms() + 6 * MINUTE)
            .await
            .is_err()
    );
    assert_eq!(rig.core.lock().await.notifiers.in_flight(), 0);
    rows(
        &rig.store,
        "DELETE FROM decision_notices WHERE notifier = 'b'",
        &[],
    )
    .await;
    assert_eq!(tick(&rig.core, 6 * MINUTE).await, 2);
    rig.finish().await;
}

#[tokio::test]
async fn the_first_notifier_of_a_pass_moves_on_so_none_is_left_out() {
    let rig = rig(0, "").await;
    for _ in 0..4 {
        decide(&rig.core, "choice", json!({})).await;
    }
    let names = ["a", "b", "c", "d", "e"];
    let logs: Vec<PathBuf> = names
        .iter()
        .map(|n| rig.dir.join(format!("{n}.log")))
        .collect();
    let config: serde_json::Map<String, Value> = names
        .iter()
        .zip(&logs)
        .map(|(n, log)| {
            (
                (*n).to_owned(),
                json!({"command": rig.appending(log, None)}),
            )
        })
        .collect();
    rig.configure(Value::Object(config));
    for _ in 0..5 {
        assert_eq!(tick(&rig.core, 6 * MINUTE).await, RUNNING_MAX);
    }
    let counts: Vec<usize> = logs.iter().map(|log| runs(log).len()).collect();
    assert_eq!(counts, [4, 4, 4, 4, 4]);
    rig.finish().await;
}

#[tokio::test]
async fn the_built_in_telegram_runs_the_cli_s_notify_telegram() {
    let rig = rig(0, "").await;
    decide(&rig.core, "choice", json!({})).await;
    let cli = rig.dir.join("cli.sh");
    std::fs::write(
        &cli,
        "#!/bin/sh\n[ \"$1\" = notify-telegram ] || exit 9\ncat >> \"$0.log\"\n",
    )
    .expect("cli");
    std::fs::set_permissions(&cli, std::fs::Permissions::from_mode(0o755)).expect("mode");
    rig.core
        .lock()
        .await
        .notifiers
        .set_cli(&[cli.to_string_lossy().into_owned()]);
    rig.configure(json!({"telegram": {"after_s": 600}}));
    assert_eq!(tick(&rig.core, 6 * MINUTE).await, 0);
    assert_eq!(tick(&rig.core, 11 * MINUTE).await, 1);
    let events = runs(&rig.dir.join("cli.sh.log"));
    assert_eq!(events.len(), 1);
    assert_eq!(events[0]["event"], "decision");
    assert_eq!(audited(&rig.store).await[0]["notifier"], json!("telegram"));
    rig.finish().await;
}

#[tokio::test]
async fn a_timed_out_notifier_loses_its_whole_process_group() {
    let rig = rig(0, "").await;
    decide(&rig.core, "choice", json!({})).await;
    let pidfile = rig.dir.join("pid");
    rig.configure(json!({"slow": {"command": ["/bin/sh", "-c", "sleep 30 & echo $! > \"$0\"; wait", pidfile], "timeout_s": 1}}));
    let before = now_ms();
    assert_eq!(tick(&rig.core, 6 * MINUTE).await, 1);
    let detail = &audited(&rig.store).await[0];
    assert_eq!(
        (detail["ok"].as_bool(), detail["error"].as_str()),
        (Some(false), Some("timed out after 1 s"))
    );
    let tried = rows(&rig.store, "SELECT tried_at FROM decision_notices", &[]).await[0]["tried_at"]
        .as_i64()
        .expect("tried_at");
    assert!(
        tried >= before + 6 * MINUTE + 1000,
        "the wait runs from the end of the failed run"
    );
    let pid: i32 = std::fs::read_to_string(&pidfile)
        .expect("pid")
        .trim()
        .parse()
        .expect("a pid");
    let mut gone = false;
    for _ in 0..60 {
        // SAFETY: signal 0 only checks that the process exists
        if unsafe { libc::kill(pid, 0) } != 0 {
            gone = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(gone, "the grandchild {pid} outlived the timeout");
    rig.finish().await;
}

#[tokio::test]
async fn the_sweep_drops_notices_of_purged_messages() {
    let rig = rig(0, "").await;
    let kept = decide(&rig.core, "choice", json!({})).await;
    for id in [kept.as_str(), "msg_purged"] {
        rows(&rig.store, "INSERT INTO decision_notices (message_id, notifier, notified_at, tried_at, fails) VALUES (?, 'fake', 1, 1, 0)", &[SqlValue::Text(id.into())]).await;
    }
    rig.core.lock().await.sweep().await.expect("sweep");
    assert_eq!(
        rows(&rig.store, "SELECT message_id FROM decision_notices", &[]).await,
        [json!({"message_id": kept})]
    );
    rig.finish().await;
}

#[tokio::test]
async fn a_takeover_moves_a_decision_once_and_a_new_incarnation_closes_it() {
    let rig = rig(0, "").await;
    let first = decide(&rig.core, "choice", json!({})).await;
    assert_eq!(tick(&rig.core, 6 * MINUTE).await, 1);
    let second = decide(&rig.core, "choice", json!({})).await;
    {
        let core = rig.core.lock().await;
        let row = core
            .by_id("outsider")
            .await
            .expect("row")
            .expect("outsider");
        let held = core.by_id("sender").await.expect("row").expect("sender");
        core.take_over(&row, &held, "human")
            .await
            .expect("take over");
    }
    assert_eq!(tick(&rig.core, 6 * MINUTE).await, 1);
    let events = runs(&rig.log);
    assert_eq!(
        events
            .iter()
            .map(|e| (e["id"].clone(), e["from"].clone()))
            .collect::<Vec<_>>(),
        [
            (json!(first), json!("local/sender")),
            (json!(second), json!("local/outsider"))
        ]
    );

    let hello = |claim: Value| {
        let core = rig.core.clone();
        async move {
            let mut core = core.lock().await;
            let conn = core.state.connect();
            let mut hello = params(claim);
            hello.insert("protocol".into(), json!("scp/1"));
            let result = core.dispatch(conn, "hello", &hello).await.expect("hello");
            (conn, result)
        }
    };
    let claim = |pid: u32| json!({"claim": {"handle": "wa", "harness": "codex", "process": format!("pid:{pid}:t"), "lineage": [format!("pid:{pid}:t")], "cwd": "/w"}});
    let (asker, _) = hello(claim(4)).await;
    let asked = json!({"to": "local/", "decision": {"title": "Delete it?", "options": [{"id": "yes", "label": "Delete it"}]}, "wait_s": 0});
    {
        let mut core = rig.core.lock().await;
        core.dispatch(asker, "ask", &params(asked))
            .await
            .expect("ask");
        core.disconnect(asker).await;
    }
    rows(
        &rig.store,
        "UPDATE endpoints SET last_seen = ? WHERE handle = 'wa'",
        &[SqlValue::Int(now_ms() - 3 * 3_600_000)],
    )
    .await;
    hello(claim(14)).await;
    let closed = rows(
        &rig.store,
        "SELECT answered_at FROM messages WHERE decision LIKE '%Delete it?%'",
        &[],
    )
    .await;
    assert!(closed.len() == 1 && closed[0]["answered_at"].is_i64());
    assert_eq!(tick(&rig.core, 6 * MINUTE).await, 0);
    assert_eq!(runs(&rig.log).len(), 2);
    rig.finish().await;
}
