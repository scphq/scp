use super::*;
use crate::core::integer;
use crate::identity::repair_tests::Split;
use crate::state::Mode;
use crate::store::SqlValue;

const AT: u64 = 1_800_000_000_000;
const BINDING: &str = "b_0123456789abcdef0123456789abcdef";
const OTHER: &str = "b_0123456789abcdef0123456789abcdee";

fn hello(binding: &str) -> Value {
    json!({
        "account": "acme", "capabilities": ["objectives"],
        "grant_maps": {"version": 1, "binding": binding},
    })
}

fn answer() -> Value {
    json!({
        "endpoint": "hub_worker",
        "mapping": {"item": "obj_1", "short_id": "W-1", "address": "acme/work/W-1"},
    })
}

fn item() -> Value {
    json!({"id": "obj_1", "agent": "hub_worker", "state_category": "started", "archived_at": null})
}

struct Rig {
    bridge: Arc<Bridge>,
    core: SharedCore,
    sent: mpsc::UnboundedReceiver<Message>,
}

impl Rig {
    async fn new(redact: bool, mirror: &[&str]) -> Self {
        let mut core = core().await;
        insert_agent(&core, "root", now_ms(), false, None).await;
        insert_agent(&core, "lead", now_ms(), false, Some("root")).await;
        insert_agent(&core, "w1", now_ms(), false, Some("lead")).await;
        let mut config = BridgeConfig::new("https://hub.example", "desk", None);
        config.redact = redact;
        config.mirror = mirror.iter().map(|s| (*s).into()).collect();
        let bridge = Bridge::attach(config, &mut core);
        bridge.grant_clock.store(AT, Ordering::Relaxed);
        let sent = linked(&bridge, &[]);
        let rig = Self {
            bridge,
            core: Arc::new(tokio::sync::Mutex::new(core)),
            sent,
        };
        rig.advertise(hello(BINDING), true).await;
        rig
    }

    async fn advertise(&self, hello: Value, objectives: bool) {
        let core = self.core.lock().await;
        {
            let mut link = self.bridge.link();
            link.generation += 1;
            link.grants = self.bridge.grant_hello(&hello, objectives);
        }
        self.bridge.grant_reconnect(&core).await.unwrap();
    }

    async fn queue(&self) {
        let core = self.core.lock().await;
        let lead = core.must_endpoint("lead").await.unwrap();
        let target = self.bridge.grant_target(&core).await.unwrap();
        let grant = Row::from([
            ("issuer".into(), SqlValue::Text("lead".into())),
            ("title".into(), SqlValue::Text("private".into())),
            (
                "obj_bridge".into(),
                SqlValue::Text(json!([target, Core::mirror_holder(&lead)]).to_string()),
            ),
            (
                "objective".into(),
                SqlValue::Text(json!({"item": "acme/work/W-1", "kind": "issue"}).to_string()),
            ),
        ]);
        core.obj_map_grant(&grant, "w1").await.unwrap();
    }

    fn clock(&self, delta: u64) {
        self.bridge.grant_clock.store(AT + delta, Ordering::Relaxed);
    }

    fn drain(&self) -> tokio::task::JoinHandle<()> {
        let bridge = self.bridge.clone();
        let core = self.core.clone();
        tokio::spawn(async move {
            bridge.drain_grants(&core).await.unwrap();
        })
    }

    async fn frame(&mut self, method: &str) -> Value {
        let msg = tokio::time::timeout(Duration::from_secs(5), self.sent.recv())
            .await
            .expect("next frame")
            .unwrap();
        let frame: Value = serde_json::from_str(msg.to_text().unwrap()).unwrap();
        assert_eq!(frame["method"], method);
        assert!(self.sent.is_empty(), "sent before acknowledgement");
        assert!(self.core.try_lock().is_ok(), "kept the core over I/O");
        frame
    }

    fn reply(&self, frame: &Value, mut reply: Value) {
        reply["id"] = frame["id"].clone();
        self.bridge.on_frame(
            &reply.to_string(),
            &mpsc::unbounded_channel().0,
            &mpsc::unbounded_channel().0,
        );
    }

    async fn mirror(&mut self) -> Value {
        let frame = self.frame("mirror").await;
        assert_eq!(frame["params"]["full"], false);
        let rows = frame["params"]["endpoints"].as_array().unwrap();
        let names: Vec<_> = rows
            .iter()
            .map(|row| row["address"].as_str().unwrap())
            .collect();
        assert_eq!(names, ["local/root", "local/lead", "local/w1"]);
        assert_eq!(rows[2]["parent_ep"], "lead");
        self.reply(&frame, json!({"result": {"changed": 1}}));
        frame
    }

    async fn map(&mut self) -> Value {
        let mirror = self.mirror().await;
        let frame = self.frame("bridge_grant_map").await;
        let p = &frame["params"];
        assert_eq!(p["binding"], BINDING);
        assert_eq!(p["from"], "lead");
        assert_eq!(p["child"], "w1");
        assert_eq!(p.as_object().unwrap().len(), 8);
        for (i, key) in [(1usize, "from_holder"), (2, "child_holder")] {
            let incarnation = mirror["params"]["endpoints"][i]["incarnation"]
                .as_str()
                .unwrap();
            assert_eq!(p[key], &incarnation[..24]);
        }
        frame
    }

    async fn read(&mut self) -> Value {
        self.mirror().await;
        let frame = self.frame("obj_forward").await;
        assert_eq!(
            frame["params"],
            json!({"from": "w1", "method": "obj_get", "params": {"item": "acme/work/W-1"}})
        );
        frame
    }

    async fn jobs(&self) -> Vec<Row> {
        self.core
            .lock()
            .await
            .store
            .all("SELECT * FROM obj_bridge_grants ORDER BY id", &[])
            .await
            .unwrap()
    }

    async fn view(&self) -> Option<Value> {
        let core = self.core.lock().await;
        let row = core.must_endpoint("w1").await.unwrap();
        core.obj_objective_view(&row).await.unwrap()
    }

    async fn confirm(&mut self) {
        self.queue().await;
        self.confirm_queued().await;
    }

    async fn confirm_queued(&mut self) {
        let drain = self.drain();
        let map = self.map().await;
        assert_eq!(map["params"]["title"], "private");
        self.reply(&map, json!({"result": answer()}));
        let read = self.read().await;
        let jobs = self.jobs().await;
        assert_eq!(jobs[0]["spend"], SqlValue::Null);
        assert_eq!(
            crate::grants::json_column(&jobs[0], "answer", Value::Null),
            answer()
        );
        assert_eq!(self.view().await, None);
        self.reply(&read, json!({"result": item()}));
        drain.await.unwrap();
        assert_eq!(self.view().await, Some(answer()["mapping"].clone()));
    }
}

async fn bridge_grant_token(core: &Core, lead: u64) -> Value {
    let params = json!({
        "title": "private", "objective": {"item": "acme/work/W-1", "kind": "issue"}
    });
    let grant = core.grant(lead, params.as_object().unwrap()).await.unwrap();
    grant["token"].clone()
}

async fn issue_bridge_grant(core: &Core, lead: u64) -> Row {
    let token = bridge_grant_token(core, lead).await;
    let hash = crate::claims::hash(token.as_str().unwrap());
    let row = core
        .store
        .all(
            "SELECT * FROM grants WHERE token_hash = ?",
            &[SqlValue::Text(hash)],
        )
        .await
        .unwrap()
        .into_iter()
        .next()
        .unwrap();
    assert!(text(&row, "obj_bridge").is_some());
    assert_eq!(text(&row, "obj_provider"), None);
    row
}

async fn spend_bridge_grant(core: &Core, grant: &Row) {
    core.spend(grant, "w1", None).await.unwrap();
    core.obj_map_grant(grant, "w1").await.unwrap();
}

#[tokio::test]
async fn bridge_grant_blocks_issuer_repair_from_issue_until_the_hub_answers() {
    let mut rig = Rig::new(false, &["*"]).await;
    let split = {
        let mut core = rig.core.lock().await;
        let split = Split::new(&mut core, "lead", "hook").await;
        let grant = issue_bridge_grant(&core, split.conn).await;
        split.refused(&mut core).await;
        spend_bridge_grant(&core, &grant).await;
        split.refused(&mut core).await;
        split
    };
    let drain = rig.drain();
    let map = rig.map().await;
    rig.reply(&map, json!({"result": answer()}));
    let read = rig.read().await;
    assert_eq!(rig.jobs().await[0]["spend"], SqlValue::Null);
    split.repaired(&mut *rig.core.lock().await).await;
    rig.reply(&read, json!({"result": item()}));
    drain.await.unwrap();
}

#[tokio::test]
async fn confirmed_org_spend_blocks_hook_repair_even_without_its_refresh_job() {
    let rig = Rig::new(false, &["*"]).await;
    let split = {
        let mut core = rig.core.lock().await;
        let lead = core.state.connect();
        core.state.bind(lead, Some("lead".into()), Mode::Agent);
        let grant = issue_bridge_grant(&core, lead).await;
        spend_bridge_grant(&core, &grant).await;
        Split::new(&mut core, "tool", "w1").await
    };
    check_org_spend_repair(rig, split).await;
}

#[tokio::test]
async fn confirmed_org_spend_blocks_tool_repair_even_without_its_refresh_job() {
    let rig = Rig::new(false, &["*"]).await;
    let split = {
        let mut core = rig.core.lock().await;
        let lead = core.state.connect();
        core.state.bind(lead, Some("lead".into()), Mode::Agent);
        let grant = bridge_grant_token(&core, lead).await;
        let prior = core.state.connect();
        core.state.bind(prior, Some("w1".into()), Mode::Agent);
        core.disconnect(prior).await;
        let conn = core.state.connect();
        let hello = json!({
            "protocol": "scp/1",
            "claim": {"handle": "w1", "harness": "claude-code", "grant": grant}
        });
        let claimed = core
            .dispatch(conn, "hello", hello.as_object().unwrap())
            .await
            .unwrap();
        assert_eq!(claimed["endpoint"]["id"], "w1");
        let token = crate::claims::hash(claimed["token"].as_str().unwrap());
        core.disconnect(conn).await;
        insert_agent(&core, "hook", now_ms(), false, Some("lead")).await;
        let split = Split::new(&mut core, "w1", "hook").await;
        let row = core.must_endpoint("w1").await.unwrap();
        assert_eq!(text(&row, "token_hash"), Some(token.as_str()));
        split
    };
    check_org_spend_repair(rig, split).await;
}

async fn check_org_spend_repair(mut rig: Rig, split: Split) {
    split.refused(&mut *rig.core.lock().await).await;
    rig.confirm_queued().await;
    let mut core = rig.core.lock().await;
    let row = core.must_endpoint("w1").await.unwrap();
    let op = text(&row, "obj_spend").unwrap();
    let removed = core
        .store
        .all(
            "DELETE FROM obj_bridge_grants WHERE op_id = ? RETURNING worker",
            &[SqlValue::Text(op.into())],
        )
        .await
        .unwrap();
    assert_eq!(text(&removed[0], "worker"), Some("w1"));
    split.refused(&mut core).await;
    core.obj_drop_grant("w1", op).await.unwrap();
    split.repaired(&mut core).await;
}

#[tokio::test]
async fn earlier_bridge_job_blocks_worker_repair_after_the_latest_spend_drops() {
    let mut rig = Rig::new(false, &["*"]).await;
    let split = {
        let mut core = rig.core.lock().await;
        let lead = core.state.connect();
        core.state.bind(lead, Some("lead".into()), Mode::Agent);
        for _ in 0..2 {
            let grant = issue_bridge_grant(&core, lead).await;
            spend_bridge_grant(&core, &grant).await;
        }
        let row = core.must_endpoint("w1").await.unwrap();
        core.obj_drop_grant("w1", text(&row, "obj_spend").unwrap())
            .await
            .unwrap();
        let split = Split::new(&mut core, "tool", "w1").await;
        let row = core.must_endpoint("w1").await.unwrap();
        assert_eq!(text(&row, "obj_spend"), None);
        split.refused(&mut core).await;
        split
    };
    assert_eq!(rig.jobs().await.len(), 1);
    let drain = rig.drain();
    let map = rig.map().await;
    rig.reply(&map, json!({"result": answer()}));
    drain.await.unwrap();
    assert!(rig.jobs().await.is_empty());
    split.repaired(&mut *rig.core.lock().await).await;
}

#[tokio::test]
async fn corrupt_queue_heads_do_not_block_the_same_or_another_worker() {
    let both = SqlValue::Text(answer().to_string());
    for (worker, spend, reply) in [
        ("w1", SqlValue::Null, SqlValue::Null),
        ("lead", SqlValue::Text("{".into()), SqlValue::Null),
        ("w1", SqlValue::Null, SqlValue::Text("{".into())),
        ("lead", SqlValue::Text("{}".into()), both),
    ] {
        let mut rig = Rig::new(false, &["*"]).await;
        rig.core
            .lock()
            .await
            .store
            .all(
                "INSERT INTO obj_bridge_grants
                 (op_id, worker, holder, target, spend, answer, next_at, expires_at)
                 VALUES ('bad', ?, 'holder', 'target', ?, ?, 0, ?)",
                &[
                    SqlValue::Text(worker.into()),
                    spend,
                    reply,
                    SqlValue::Int(AT as i64 + 60_000),
                ],
            )
            .await
            .unwrap();
        rig.confirm().await;
        let jobs = rig.jobs().await;
        assert_eq!(jobs.len(), 1);
        assert_ne!(text(&jobs[0], "op_id"), Some("bad"));
    }
}

#[tokio::test]
async fn each_confirmation_needs_placement_and_a_live_holder_and_expires_at_sixty_seconds() {
    let mut rig = Rig::new(false, &["*"]).await;
    rig.confirm().await;
    rig.clock(44_999);
    rig.drain().await.unwrap();
    assert!(rig.sent.is_empty());
    rig.clock(45_000);
    let drain = rig.drain();
    let read = rig.read().await;
    rig.clock(59_999);
    assert!(rig.view().await.is_some());
    rig.clock(60_000);
    assert!(rig.view().await.is_none());
    rig.reply(&read, json!({"result": item()}));
    drain.await.unwrap();
    assert!(rig.view().await.is_some());
    rig.core
        .lock()
        .await
        .store
        .all("UPDATE endpoints SET spawned_at = 2 WHERE id = 'w1'", &[])
        .await
        .unwrap();
    assert!(rig.view().await.is_none());
    rig.clock(105_000);
    rig.drain().await.unwrap();
    assert!(rig.jobs().await.is_empty());
    assert!(rig.sent.is_empty());
}

#[tokio::test]
async fn every_ancestor_batch_is_acknowledged_before_spending_or_reading() {
    let mut rig = Rig::new(false, &["*"]).await;
    {
        let core = rig.core.lock().await;
        let mut parent = None;
        for i in 0..30 {
            let handle = format!("p{i}");
            insert_agent(&core, &handle, now_ms(), false, parent.as_deref()).await;
            parent = Some(handle);
        }
        core.store
            .all(
                "UPDATE endpoints SET parent_ep = 'p29' WHERE id = 'root'",
                &[],
            )
            .await
            .unwrap();
    }
    rig.queue().await;
    let drain = rig.drain();
    for (method, result) in [("bridge_grant_map", answer()), ("obj_forward", item())] {
        let first = rig.frame("mirror").await;
        let parents = first["params"]["endpoints"].as_array().unwrap();
        assert_eq!(parents.len(), MIRROR_NOW_BATCH);
        assert_eq!(parents[0]["address"], "local/p0");
        assert_eq!(parents[31]["address"], "local/lead");
        rig.reply(&first, json!({"result": {}}));
        let last = rig.frame("mirror").await;
        let rows = last["params"]["endpoints"].as_array().unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["address"], "local/w1");
        rig.reply(&last, json!({"result": {}}));
        let frame = rig.frame(method).await;
        rig.reply(&frame, json!({"result": result}));
    }
    drain.await.unwrap();
    assert!(rig.view().await.is_some());
}

#[tokio::test]
async fn an_incomplete_or_outdated_mirror_retries_before_confirming() {
    let mut rig = Rig::new(false, &["*"]).await;
    rig.queue().await;
    let drain = rig.drain();
    let map = rig.map().await;
    rig.core
        .lock()
        .await
        .store
        .all("UPDATE endpoints SET labels = '{' WHERE id = 'root'", &[])
        .await
        .unwrap();
    rig.reply(&map, json!({"result": answer()}));
    drain.await.unwrap();
    assert!(rig.sent.is_empty());
    assert!(rig.view().await.is_none());
    assert_eq!(
        integer(&rig.jobs().await[0], "next_at"),
        Some(AT as i64 + 1000)
    );

    rig.core
        .lock()
        .await
        .store
        .all("UPDATE endpoints SET labels = '{}' WHERE id = 'root'", &[])
        .await
        .unwrap();
    rig.clock(1000);
    let drain = rig.drain();
    let mirror = rig.frame("mirror").await;
    assert_eq!(mirror["params"]["endpoints"].as_array().unwrap().len(), 3);
    rig.core
        .lock()
        .await
        .store
        .all(
            "UPDATE endpoints SET parent_ep = NULL WHERE id = 'lead'",
            &[],
        )
        .await
        .unwrap();
    rig.reply(&mirror, json!({"result": {"changed": 1}}));
    drain.await.unwrap();
    assert!(rig.sent.is_empty());
    assert!(rig.view().await.is_none());
    assert_eq!(
        integer(&rig.jobs().await[0], "next_at"),
        Some(AT as i64 + 3000)
    );

    rig.clock(3000);
    let drain = rig.drain();
    let mirror = rig.frame("mirror").await;
    let rows = mirror["params"]["endpoints"].as_array().unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0]["address"], "local/lead");
    assert_eq!(rows[1]["address"], "local/w1");
    rig.reply(&mirror, json!({"result": {"changed": 1}}));
    let read = rig.frame("obj_forward").await;
    rig.reply(&read, json!({"result": item()}));
    drain.await.unwrap();
    assert!(rig.view().await.is_some());
}

#[tokio::test]
async fn malformed_and_wrong_account_answers_retry_the_original_spend() {
    let mut rig = Rig::new(false, &["*"]).await;
    rig.queue().await;
    let mut malformed = answer();
    malformed["mapping"]["item"] = Value::Null;
    let mut foreign = answer();
    foreign["mapping"]["address"] = json!("acme2/work/W-1");
    let mut original = None;
    for (at, result, next) in [(0, malformed, 1000), (1000, foreign, 3000)] {
        rig.clock(at);
        let drain = rig.drain();
        let map = rig.map().await;
        let params = original.get_or_insert_with(|| map["params"].clone());
        assert_eq!(map["params"], *params);
        rig.reply(&map, json!({"result": result}));
        drain.await.unwrap();
        assert!(rig.sent.is_empty());
        assert!(rig.view().await.is_none());
        let jobs = rig.jobs().await;
        assert_eq!(jobs.len(), 1);
        assert_eq!(jobs[0]["answer"], SqlValue::Null);
        assert!(text(&jobs[0], "spend").is_some());
        assert_eq!(integer(&jobs[0], "next_at"), Some(AT as i64 + next));
    }
    rig.clock(3000);
    let drain = rig.drain();
    let map = rig.map().await;
    assert_eq!(map["params"], original.unwrap());
    rig.reply(&map, json!({"result": answer()}));
    let read = rig.read().await;
    rig.reply(&read, json!({"result": item()}));
    drain.await.unwrap();
    assert!(rig.view().await.is_some());
}

#[tokio::test]
async fn a_missing_caller_hides_and_retries_the_read_but_a_missing_item_drops_it() {
    let mut rig = Rig::new(false, &["*"]).await;
    rig.confirm().await;
    rig.clock(45_000);
    let drain = rig.drain();
    let read = rig.read().await;
    rig.reply(
        &read,
        json!({"error": {
            "message": "no endpoint desk/w1 on this machine", "data": {"code": "not_found"},
        }}),
    );
    drain.await.unwrap();
    assert!(rig.view().await.is_none());
    assert_eq!(rig.jobs().await.len(), 1);
    rig.clock(46_000);
    let drain = rig.drain();
    let read = rig.read().await;
    rig.reply(&read, json!({"result": item()}));
    drain.await.unwrap();
    assert!(rig.view().await.is_some());
    rig.clock(91_000);
    let drain = rig.drain();
    let read = rig.read().await;
    rig.reply(
        &read,
        json!({"error": {"message": "no item acme/work/W-1", "data": {"code": "not_found"}}}),
    );
    drain.await.unwrap();
    assert!(rig.view().await.is_none());
    assert!(rig.jobs().await.is_empty());
}

#[tokio::test]
async fn transient_refusals_replay_the_same_redacted_spend_until_its_deadline() {
    let mut rig = Rig::new(true, &["*"]).await;
    rig.queue().await;
    let mut first = None;
    for (delta, code, after, next) in [
        (0, "unavailable", 0, 1000),
        (1000, "method_not_found", 0, 3000),
        (3000, "rate_limited", 90, 93_000),
        (86_399_999, "unavailable", 1, 86_400_000),
    ] {
        rig.clock(delta);
        let drain = rig.drain();
        let map = rig.map().await;
        assert_eq!(map["params"]["title"], "w1");
        let params = first.get_or_insert_with(|| map["params"].clone());
        assert_eq!(map["params"], *params);
        rig.reply(
            &map,
            json!({"error": {"message": "later", "data": {"code": code, "retry_after": after}}}),
        );
        drain.await.unwrap();
        assert_eq!(
            integer(&rig.jobs().await[0], "next_at"),
            Some(AT as i64 + next)
        );
    }
    rig.clock(86_400_000);
    rig.drain().await.unwrap();
    assert!(rig.jobs().await.is_empty());
    assert!(rig.sent.is_empty());
    assert!(rig.view().await.is_none());
}

#[tokio::test]
async fn unsupported_hellos_pause_work_and_only_the_same_destination_resumes_it() {
    let mut rig = Rig::new(false, &["*"]).await;
    rig.confirm().await;
    rig.bridge.link().connected = false;
    assert!(rig.view().await.is_none());
    let target = {
        let core = rig.core.lock().await;
        rig.bridge.grant_target(&core).await.unwrap().unwrap()
    };
    rig.bridge.link().connected = true;
    for (hello, objectives) in [
        (json!({}), true),
        (hello(BINDING), false),
        (hello("b_abc"), true),
        (hello(&BINDING.to_uppercase()), true),
        (
            json!({"account": "acme", "grant_maps": {"version": 2, "binding": BINDING}}),
            true,
        ),
    ] {
        rig.advertise(hello, objectives).await;
        assert!(rig.view().await.is_none());
        rig.queue().await;
        rig.drain().await.unwrap();
        let jobs = rig.jobs().await;
        assert_eq!(jobs.len(), 1);
        assert_eq!(text(&jobs[0], "target"), Some(target.as_str()));
        assert!(rig.sent.is_empty());
        let core = rig.core.lock().await;
        assert_eq!(rig.bridge.grant_target(&core).await.unwrap(), None);
        let key = serde_json::from_str::<Value>(&target).unwrap();
        let kept = core
            .obj_state(key[0].as_str().unwrap(), None)
            .await
            .unwrap();
        assert_eq!(kept.as_deref(), Some(target.as_str()));
    }
    rig.advertise(hello(BINDING), true).await;
    assert!(rig.view().await.is_none());
    let drain = rig.drain();
    let read = rig.read().await;
    rig.reply(&read, json!({"result": item()}));
    drain.await.unwrap();
    assert!(rig.view().await.is_some());
    rig.queue().await;
    rig.advertise(hello(OTHER), true).await;
    rig.drain().await.unwrap();
    assert!(rig.jobs().await.is_empty());
    assert!(rig.sent.is_empty());
    assert!(rig.view().await.is_none());
}

#[tokio::test]
async fn an_excluded_ancestor_or_a_replaced_holder_stops_the_spend() {
    let rig = Rig::new(false, &["ep:lead", "ep:w1"]).await;
    rig.queue().await;
    rig.drain().await.unwrap();
    assert!(rig.jobs().await.is_empty());
    assert!(rig.sent.is_empty());

    let mut rig = Rig::new(false, &["*"]).await;
    rig.queue().await;
    let drain = rig.drain();
    let mirror = rig.frame("mirror").await;
    rig.core
        .lock()
        .await
        .store
        .all("UPDATE endpoints SET spawned_at = 2 WHERE id = 'lead'", &[])
        .await
        .unwrap();
    rig.reply(&mirror, json!({"result": {}}));
    drain.await.unwrap();
    assert!(rig.jobs().await.is_empty());
    assert!(rig.sent.is_empty());
}

#[tokio::test]
async fn terminal_spend_refusals_and_invalid_assignments_end_the_job() {
    let mut rig = Rig::new(false, &["*"]).await;
    for reply in [
        json!({"result": {"mapping": null}}),
        json!({"error": {"data": {"code": "unauthorized"}}}),
        json!({"error": {"data": {"code": "invalid_params"}}}),
        json!({"error": {"data": {"code": "not_found"}}}),
    ] {
        rig.queue().await;
        let drain = rig.drain();
        let map = rig.map().await;
        rig.reply(&map, reply);
        drain.await.unwrap();
        assert!(rig.jobs().await.is_empty());
    }
    for (key, value) in [
        ("id", "obj_2"),
        ("agent", "ep_other"),
        ("state_category", "completed"),
        ("archived_at", "2026-01-01"),
    ] {
        rig.queue().await;
        let drain = rig.drain();
        let map = rig.map().await;
        rig.reply(&map, json!({"result": answer()}));
        let read = rig.read().await;
        let mut changed = item();
        changed[key] = json!(value);
        rig.reply(&read, json!({"result": changed}));
        drain.await.unwrap();
        assert!(rig.view().await.is_none());
        assert!(rig.jobs().await.is_empty());
    }
}

async fn rename_offline(rig: &Rig) {
    {
        let mut link = rig.bridge.link();
        link.connected = false;
        link.ready = false;
        link.writer = None;
    }
    {
        let mut core = rig.core.lock().await;
        let conn = core.state.connect();
        let human = json!({"protocol": "scp/1", "human": true, "tty": true});
        core.dispatch(conn, "hello", human.as_object().unwrap())
            .await
            .unwrap();
        for (old, new) in [("w1", "w2"), ("w2", "w3")] {
            let rename = json!({"endpoint": old, "handle": new});
            core.dispatch(conn, "rename", rename.as_object().unwrap())
                .await
                .unwrap();
        }
    }
}

async fn acknowledge_renames(rig: &mut Rig) -> Value {
    {
        let mut core = rig.core.lock().await;
        core.obj.chat_command = Some(vec!["cat".into()]);
        core.store
            .all(
                "UPDATE endpoints SET harness_session = 'private-session' WHERE handle = 'w3'",
                &[],
            )
            .await
            .unwrap();
        let config = rig.bridge.config.clone();
        rig.bridge = Bridge::attach(config, &mut core);
        rig.sent = linked(&rig.bridge, &[]);
        rig.bridge.link().connected = false;
    }
    let bridge = rig.bridge.clone();
    let core = rig.core.clone();
    let handshake = tokio::spawn(async move {
        assert!(bridge.handshake_steps(&core, 0).await.is_ok());
    });
    let request = rig.frame("hello").await;
    let mut response = hello(BINDING);
    response["capabilities"] = json!(["objectives", "objectives.chat"]);
    response["chat_sources"] = json!(true);
    rig.reply(&request, json!({"result": response}));
    let full = rig.frame("mirror").await;
    let rows = full["params"]["endpoints"].as_array().unwrap();
    let renamed = rows
        .iter()
        .find(|row| row["address"] == "local/w3")
        .unwrap();
    assert_eq!(renamed["was"], "w1");
    let source = &renamed["chat_source"];
    assert!(source["rev"].is_string());
    assert_eq!(source["harness"], "claude-code");
    assert_eq!(source["modes"], json!(["fork"]));
    assert!(!full.to_string().contains("private-session"));
    let key = format!(
        "renames:grant_maps:{}",
        json!(["https://hub.example", "desk"])
    );
    let saved = rig.core.lock().await.obj_state(&key, None).await.unwrap();
    assert!(saved.unwrap().contains("w1"));
    rig.reply(&full, json!({"result": {}}));
    for method in ["watch", "subscribe"] {
        let request = rig.frame(method).await;
        rig.reply(&request, json!({"result": {}}));
    }
    handshake.await.unwrap();
    assert!(
        rig.core
            .lock()
            .await
            .obj_state(&key, None)
            .await
            .unwrap()
            .is_none()
    );
    source.clone()
}

#[tokio::test]
async fn only_an_offline_tool_rename_blocks_repair_until_full_mirror_ack() {
    for (tool, hook) in [("w1", "hook"), ("tool", "w1")] {
        let mut rig = Rig::new(false, &["*"]).await;
        rig.bridge.link().known.insert("w1".into());
        let split = Split::new(&mut *rig.core.lock().await, tool, hook).await;
        rename_offline(&rig).await;
        let key = format!(
            "renames:grant_maps:{}",
            json!(["https://hub.example", "desk"])
        );
        let saved = rig.core.lock().await.obj_state(&key, None).await.unwrap();
        let saved: Value = serde_json::from_str(&saved.unwrap()).unwrap();
        assert_eq!(saved["handles"]["w1"], "w1");
        if tool == "w1" {
            split.refused(&mut *rig.core.lock().await).await;
            acknowledge_renames(&mut rig).await;
        }
        split.repaired(&mut *rig.core.lock().await).await;
    }
}

#[tokio::test]
async fn an_offline_rename_keeps_the_first_handle_until_full_mirror_ack_even_across_restart() {
    let mut rig = Rig::new(false, &["*"]).await;
    rig.confirm().await;
    rename_offline(&rig).await;
    let source = acknowledge_renames(&mut rig).await;
    assert!(rig.view().await.is_none());
    let drain = rig.drain();
    let placement = rig.frame("mirror").await;
    assert_eq!(placement["params"]["endpoints"][2]["address"], "local/w3");
    assert_eq!(placement["params"]["endpoints"][2]["chat_source"], source);
    rig.reply(&placement, json!({"result": {}}));
    let read = rig.frame("obj_forward").await;
    assert_eq!(read["params"]["from"], "w3");
    rig.reply(&read, json!({"result": item()}));
    drain.await.unwrap();
    assert!(rig.view().await.is_some());
}

#[tokio::test]
async fn a_stale_hello_cannot_replace_the_target_while_waiting_for_the_core() {
    let mut rig = Rig::new(false, &["*"]).await;
    let bridge = rig.bridge.clone();
    let core = rig.core.clone();
    let handshake = tokio::spawn(async move {
        assert!(bridge.handshake_steps(&core, 1).await.is_ok());
    });
    let request = rig.frame("hello").await;
    let guard = rig.core.lock().await;
    let target = rig.bridge.grant_target(&guard).await.unwrap();
    rig.reply(&request, json!({"result": hello(OTHER)}));
    rig.bridge.link().generation += 1;
    drop(guard);
    handshake.await.unwrap();
    let core = rig.core.lock().await;
    assert_eq!(rig.bridge.grant_target(&core).await.unwrap(), target);
    assert_eq!(core.federation.account, None);
    assert!(rig.sent.is_empty());
}

#[tokio::test]
async fn a_kind_only_spend_freezes_the_granters_org_item() {
    check_implicit_parent(json!({"kind": "issue"})).await;
}

#[tokio::test]
async fn a_stored_null_item_also_freezes_the_granters_org_item() {
    check_implicit_parent(json!({"kind": "issue", "item": null})).await;
}

async fn check_implicit_parent(objective: Value) {
    let mut rig = Rig::new(false, &["*"]).await;
    rig.confirm().await;
    {
        let core = rig.core.lock().await;
        insert_agent(&core, "w2", now_ms(), false, Some("w1")).await;
        let row = core.must_endpoint("w1").await.unwrap();
        let target = rig.bridge.grant_target(&core).await.unwrap();
        let grant = Row::from([
            ("issuer".into(), SqlValue::Text("w1".into())),
            (
                "obj_bridge".into(),
                SqlValue::Text(json!([target, Core::mirror_holder(&row)]).to_string()),
            ),
            ("objective".into(), SqlValue::Text(objective.to_string())),
        ]);
        core.obj_map_grant(&grant, "w2").await.unwrap();
        core.store
            .all("UPDATE endpoints SET objective = NULL WHERE id = 'w1'", &[])
            .await
            .unwrap();
    }
    assert_eq!(rig.jobs().await.len(), 2);
    let drain = rig.drain();
    let placement = rig.frame("mirror").await;
    assert_eq!(placement["params"]["endpoints"][3]["address"], "local/w2");
    rig.reply(&placement, json!({"result": {}}));
    let map = rig.frame("bridge_grant_map").await;
    assert_eq!(map["params"]["objective"], json!({"kind": "issue"}));
    assert_eq!(map["params"]["granter_item"], "obj_1");
    assert_eq!(map["params"]["from"], "w1");
    assert_eq!(map["params"]["child"], "w2");
    rig.reply(&map, json!({"result": {"mapping": null}}));
    drain.await.unwrap();
}

#[tokio::test]
async fn a_late_confirmation_cannot_set_a_later_spends_view() {
    let mut rig = Rig::new(false, &["*"]).await;
    rig.queue().await;
    let drain = rig.drain();
    let map = rig.map().await;
    rig.reply(&map, json!({"result": answer()}));
    let read = rig.read().await;
    rig.queue().await;
    rig.reply(&read, json!({"result": item()}));
    let later = rig.map().await;
    assert_ne!(map["params"]["op_id"], later["params"]["op_id"]);
    assert!(rig.view().await.is_none());
    rig.reply(&later, json!({"result": {"mapping": null}}));
    drain.await.unwrap();
    assert!(rig.jobs().await.is_empty());
}

#[tokio::test]
async fn required_grant_ancestors_outside_the_day_window_lose_only_their_wire_wake() {
    let mut rig = Rig::new(false, &["*"]).await;
    rig.bridge.link().day_only = true;
    {
        let mut core = rig.core.lock().await;
        core.limits.0.insert("historicAfterS".into(), None);
        core.store
            .all(
                "UPDATE endpoints SET created_at = 1, last_seen = 1, connections = 0,
                 hibernate = CASE WHEN id = 'lead' THEN 'vm' END, wake = 'codex-queue'
                 WHERE id IN ('root', 'lead')",
                &[],
            )
            .await
            .unwrap();
    }
    rig.queue().await;
    let drain = rig.drain();
    let mirror = rig.mirror().await;
    let root = &mirror["params"]["endpoints"][0];
    assert_eq!(root["presence"], "offline");
    assert_eq!(root.get("wake"), Some(&Value::Null));
    let lead = &mirror["params"]["endpoints"][1];
    assert_eq!(lead["presence"], "offline");
    assert_eq!(lead["wake"], "hook:vm");
    let map = rig.frame("bridge_grant_map").await;
    rig.reply(&map, json!({"result": {"mapping": null}}));
    drain.await.unwrap();
    let core = rig.core.lock().await;
    let (_, local) = core.local_row_at("local/root").await.unwrap().unwrap();
    assert_eq!(local["wake"], "codex-queue");
}

#[tokio::test]
async fn a_confirmation_from_the_previous_link_cannot_restore_the_same_bindings_view() {
    let mut rig = Rig::new(false, &["*"]).await;
    rig.queue().await;
    let drain = rig.drain();
    let map = rig.map().await;
    rig.reply(&map, json!({"result": answer()}));
    let old = rig.read().await;
    rig.advertise(hello(BINDING), true).await;
    rig.reply(&old, json!({"result": item()}));
    let fresh = rig.read().await;
    assert!(rig.view().await.is_none());
    rig.reply(&fresh, json!({"result": item()}));
    drain.await.unwrap();
    assert!(rig.view().await.is_some());
}
