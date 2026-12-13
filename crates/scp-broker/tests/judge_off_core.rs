mod messages_support;

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use async_trait::async_trait;
use messages_support::{TestCore, params};
use scp_broker::core::{Core, SharedCore};
use scp_broker::judge::provider::{JudgeClient, ProviderError};
use scp_broker::state::{ConnectionId, Mode};
use scp_broker::store::Storage;
use scp_core::protocol::ErrorCode;
use serde_json::{Value, json};
use tokio::sync::{Mutex, Notify, Semaphore};

const PASS: &str = r#"{"verdict":"pass","categories":[],"reason":"ordinary work","redactions":[]}"#;

/// a model that answers only when the test lets it, so a test can act while a judgement is out
struct Gated {
    entered: Notify,
    release: Semaphore,
    calls: AtomicUsize,
}

#[async_trait]
impl JudgeClient for Gated {
    async fn judge(&self, _: &str) -> Result<String, ProviderError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.entered.notify_one();
        self.release.acquire().await.expect("gate").forget();
        Ok(PASS.to_owned())
    }
}

async fn setup(policy: Value) -> (TestCore, Arc<Gated>) {
    let mut test = TestCore::new().await;
    tokio::fs::write(&test.core.policy_file, policy.to_string())
        .await
        .expect("policy");
    test.core.load_policy().await.expect("load policy");
    let gated = Arc::new(Gated {
        entered: Notify::new(),
        release: Semaphore::new(0),
        calls: AtomicUsize::new(0),
    });
    test.core.judge.set_client(gated.clone());
    (test, gated)
}

fn bind(core: &mut Core, endpoint: &str) -> ConnectionId {
    let conn = core.state.connect();
    let connection = core.state.connections.get_mut(&conn).expect("connection");
    connection.endpoint = Some(endpoint.to_owned());
    connection.mode = Mode::Agent;
    conn
}

fn send(
    shared: &SharedCore,
    conn: ConnectionId,
    body: &str,
) -> tokio::task::JoinHandle<Result<Value, scp_broker::proto::RpcError>> {
    call(shared, conn, "send", json!({"to":"recipient","body":body}))
}

fn call(
    shared: &SharedCore,
    conn: ConnectionId,
    method: &str,
    given: Value,
) -> tokio::task::JoinHandle<Result<Value, scp_broker::proto::RpcError>> {
    let shared = shared.clone();
    let method = method.to_owned();
    tokio::spawn(async move {
        let guard = shared.clone().lock_owned().await;
        Core::execute(shared, guard, conn, method, params(given)).await
    })
}

async fn unread(store: &dyn Storage) -> i64 {
    match store
        .all(
            "SELECT COUNT(*) AS n FROM deliveries WHERE endpoint = 'recipient'",
            &[],
        )
        .await
        .expect("count")[0]
        .get("n")
    {
        Some(scp_broker::store::SqlValue::Int(n)) => *n,
        _ => 0,
    }
}

async fn done(
    shared: SharedCore,
    store: Arc<scp_broker::store::sqlite::SqliteStore>,
    dir: std::path::PathBuf,
) {
    let core = Arc::try_unwrap(shared)
        .ok()
        .expect("sole core")
        .into_inner();
    TestCore { core, store, dir }.close().await;
}

fn enforce() -> Value {
    json!({"rules":[],"judge":{"mode":"enforce","boundaries":[{}]}})
}

#[tokio::test]
async fn the_model_is_asked_with_the_core_free_and_the_send_commits_after() {
    let (mut test, gated) = setup(enforce()).await;
    let conn = bind(&mut test.core, "sender");
    let TestCore { core, store, dir } = test;
    let shared: SharedCore = Arc::new(Mutex::new(core));
    let sending = send(&shared, conn, "please review the build log");
    gated.entered.notified().await;
    let core = shared
        .try_lock()
        .expect("the core is free while the model judges");
    assert_eq!(unread(store.as_ref()).await, 0);
    drop(core);
    gated.release.add_permits(1);
    let sent = sending.await.expect("task").expect("sent");
    assert_eq!(
        sent["deliveries"][0]["address"], "local/recipient",
        "{sent}"
    );
    assert_eq!(unread(store.as_ref()).await, 1);
    assert_eq!(gated.calls.load(Ordering::SeqCst), 1);
    done(shared, store, dir).await;
}

#[tokio::test]
async fn a_recipient_gone_while_the_model_judged_is_refused_at_commit() {
    let (mut test, gated) = setup(enforce()).await;
    let conn = bind(&mut test.core, "sender");
    let TestCore { core, store, dir } = test;
    let shared: SharedCore = Arc::new(Mutex::new(core));
    let sending = send(&shared, conn, "please review the build log");
    gated.entered.notified().await;
    {
        let core = shared.lock().await;
        core.store
            .all("DELETE FROM endpoints WHERE id = 'recipient'", &[])
            .await
            .expect("delete");
    }
    gated.release.add_permits(1);
    let refused = sending.await.expect("task").expect_err("no recipient now");
    assert_eq!(refused.data.expect("data").code, ErrorCode::NotFound);
    assert_eq!(unread(store.as_ref()).await, 0);
    done(shared, store, dir).await;
}

#[tokio::test]
async fn a_policy_changed_while_the_model_judged_is_judged_again() {
    let (mut test, gated) = setup(enforce()).await;
    let conn = bind(&mut test.core, "sender");
    let policy_file = test.core.policy_file.clone();
    let TestCore { core, store, dir } = test;
    let shared: SharedCore = Arc::new(Mutex::new(core));
    let sending = send(&shared, conn, "please review the build log");
    gated.entered.notified().await;
    {
        let _core = shared.lock().await;
        tokio::fs::write(
            &policy_file,
            json!({"rules":[],"judge":{"mode":"enforce","timeout_s":11,"boundaries":[{"from":"*","to":"*"}]}})
                .to_string(),
        )
        .await
        .expect("policy");
    }
    gated.release.add_permits(1);
    gated.entered.notified().await;
    gated.release.add_permits(1);
    let sent = sending.await.expect("task").expect("sent");
    assert_eq!(
        sent["deliveries"][0]["address"], "local/recipient",
        "{sent}"
    );
    assert_eq!(gated.calls.load(Ordering::SeqCst), 2);
    assert_eq!(unread(store.as_ref()).await, 1);
    done(shared, store, dir).await;
}

#[tokio::test]
async fn a_policy_that_keeps_moving_refuses_the_send_without_delivering() {
    let (mut test, gated) = setup(enforce()).await;
    let conn = bind(&mut test.core, "sender");
    let policy_file = test.core.policy_file.clone();
    let TestCore { core, store, dir } = test;
    let shared: SharedCore = Arc::new(Mutex::new(core));
    let sending = send(&shared, conn, "please review the build log");
    for timeout in [11, 13] {
        gated.entered.notified().await;
        {
            let _core = shared.lock().await;
            tokio::fs::write(
                &policy_file,
                json!({"rules":[],"judge":{"mode":"enforce","timeout_s":timeout,"boundaries":[{}]}})
                    .to_string(),
            )
            .await
            .expect("policy");
        }
        gated.release.add_permits(1);
    }
    let refused = sending.await.expect("task").expect_err("refused");
    assert_eq!(refused.data.expect("data").code, ErrorCode::Unavailable);
    assert_eq!(gated.calls.load(Ordering::SeqCst), 2);
    assert_eq!(unread(store.as_ref()).await, 0);
    done(shared, store, dir).await;
}

#[tokio::test]
async fn a_shadow_verdict_is_audited_before_the_send_answers() {
    let (mut test, gated) =
        setup(json!({"rules":[],"judge":{"mode":"shadow","boundaries":[{}]}})).await;
    let conn = bind(&mut test.core, "sender");
    let TestCore { core, store, dir } = test;
    let shared: SharedCore = Arc::new(Mutex::new(core));
    let sending = send(&shared, conn, "please review the build log");
    gated.entered.notified().await;
    let core = shared
        .try_lock()
        .expect("the core is free while the model judges");
    assert_eq!(unread(store.as_ref()).await, 1);
    drop(core);
    gated.release.add_permits(1);
    let sent = sending.await.expect("task").expect("sent");
    let audited = store
        .all("SELECT ref FROM audit WHERE event = 'judge_shadow'", &[])
        .await
        .expect("audit");
    assert_eq!(audited.len(), 1);
    assert_eq!(
        audited[0].get("ref"),
        Some(&scp_broker::store::SqlValue::Text(
            sent["id"].as_str().expect("id").to_owned()
        ))
    );
    done(shared, store, dir).await;
}

#[tokio::test]
async fn a_send_judged_again_is_charged_against_the_budget_as_it_stands_at_commit() {
    let budget = |n: u64| json!({"rules":[],"judge":{"mode":"enforce","budget":{"per_minute":n},"boundaries":[{}]}});
    let (mut test, gated) = setup(budget(2)).await;
    let conn = bind(&mut test.core, "sender");
    let policy_file = test.core.policy_file.clone();
    let TestCore { core, store, dir } = test;
    let shared: SharedCore = Arc::new(Mutex::new(core));
    let first = send(&shared, conn, "please review the build log");
    gated.entered.notified().await;
    gated.release.add_permits(1);
    first.await.expect("task").expect("sent");
    let second = send(&shared, conn, "please review the test log");
    gated.entered.notified().await;
    {
        let _core = shared.lock().await;
        tokio::fs::write(&policy_file, budget(1).to_string())
            .await
            .expect("policy");
    }
    gated.release.add_permits(1);
    let refused = second
        .await
        .expect("task")
        .expect_err("over the budget now");
    assert_eq!(refused.data.expect("data").code, ErrorCode::RateLimited);
    assert_eq!(unread(store.as_ref()).await, 1);
    done(shared, store, dir).await;
}

#[tokio::test]
async fn a_publish_is_judged_with_the_core_free_and_refuses_a_late_subscriber_across_a_boundary() {
    let (mut test, gated) = setup(
        json!({"rules":[],"judge":{"mode":"enforce","boundaries":[{"to":"ep:recipient"},{"to":"ep:outsider"}]}}),
    )
    .await;
    let [sender, recipient, outsider] =
        ["sender", "recipient", "outsider"].map(|id| bind(&mut test.core, id));
    let TestCore { core, store, dir } = test;
    let shared: SharedCore = Arc::new(Mutex::new(core));
    let topic = json!({"topic":"local/#news"});
    call(
        &shared,
        sender,
        "topic_create",
        json!({"topic":"local/#news","open":"all"}),
    )
    .await
    .expect("task")
    .expect("created");
    call(&shared, recipient, "subscribe", topic.clone())
        .await
        .expect("task")
        .expect("subscribed");
    let publishing = call(
        &shared,
        sender,
        "publish",
        json!({"topic":"local/#news","body":"please review the build log"}),
    );
    gated.entered.notified().await;
    drop(
        shared
            .try_lock()
            .expect("the core is free while the model judges"),
    );
    assert_eq!(unread(store.as_ref()).await, 0);
    call(&shared, outsider, "subscribe", topic)
        .await
        .expect("task")
        .expect("subscribed");
    gated.release.add_permits(1);
    let sent = publishing.await.expect("task").expect("published");
    assert_eq!(sent["reached"], 1, "{sent}");
    assert_eq!(
        sent["refusals"],
        json!([{"address":"local/outsider","code":"judge_refused"}])
    );
    assert_eq!(gated.calls.load(Ordering::SeqCst), 1);
    assert_eq!(unread(store.as_ref()).await, 1);
    done(shared, store, dir).await;
}

#[tokio::test]
async fn judge_checks_alias_target() {
    let (mut test, gated) = setup(enforce()).await;
    let sender = bind(&mut test.core, "sender");
    let recipient = bind(&mut test.core, "recipient");
    test.store
        .all(
            "INSERT INTO aliases (handle,endpoint,created_at) VALUES ('tool','recipient',1)",
            &[],
        )
        .await
        .expect("alias");
    let TestCore { core, store, dir } = test;
    let shared = Arc::new(Mutex::new(core));
    gated.release.add_permits(2);
    for to in ["tool", "recipient"] {
        let reply = call(
            &shared,
            sender,
            "send",
            json!({"to":to,"body":format!("message for {to}")}),
        )
        .await
        .expect("task")
        .expect("allowed");
        assert_eq!(reply["deliveries"][0]["address"], "local/recipient");
    }
    assert_eq!(gated.calls.load(Ordering::SeqCst), 2);
    shared
        .lock()
        .await
        .rules_set(recipient, &params(json!({"in":["tree:children"]})))
        .await
        .expect("hide");
    for to in ["local/tool", "recipient"] {
        let error = call(&shared, sender, "send", json!({"to":to,"body":"hidden"}))
            .await
            .expect("task")
            .expect_err("hidden");
        assert_eq!(error.data.expect("code").code, ErrorCode::NotFound);
    }
    assert_eq!(gated.calls.load(Ordering::SeqCst), 2);
    assert_eq!(unread(store.as_ref()).await, 2);
    done(shared, store, dir).await;
}
