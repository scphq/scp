use std::path::PathBuf;
use std::sync::Arc;

use scp_objectives::engine::sql::{ObjSql, SqlValue as ObjValue};
use serde_json::{Value, json};

use super::calls::{org_shaped, same_operation, wait_of};
use super::sql::BrokerSql;
use super::{Delivery, Outbox, Shared};
use crate::core::{Core, integer, text};
use crate::paths::Paths;
use crate::proto::{Limits, RpcError};
use crate::store::sqlite::SqliteStore;
use crate::store::{SqlValue, Storage};

fn temp_dir() -> PathBuf {
    let dir = std::env::temp_dir().join(format!("scp-obj-{:032x}", rand::random::<u128>()));
    std::fs::create_dir(&dir).expect("directory");
    dir
}

async fn core() -> (PathBuf, Core) {
    let dir = temp_dir();
    let paths = Paths::new(dir.clone());
    let store = Arc::new(SqliteStore::open(&paths.database).expect("store"));
    let core = Core::new(store, Limits::default(), paths, dir.join("policy.json"))
        .await
        .expect("core");
    (dir, core)
}

fn engine_sql(store: Arc<dyn Storage>) -> (BrokerSql, Shared<Outbox>) {
    let outbox: Shared<Outbox> = Arc::default();
    (
        BrokerSql {
            store,
            outbox: outbox.clone(),
            snapshot: false,
            abandoned: Arc::default(),
        },
        outbox,
    )
}

async fn nested_rollback(store: Arc<dyn Storage>) {
    store
        .all("CREATE TABLE t (v TEXT)", &[])
        .await
        .expect("table");
    let (sql, outbox) = engine_sql(store.clone());
    let sql = &sql;
    let outbox = &outbox;
    crate::store::transaction(store.clone(), async {
        store.all("INSERT INTO t (v) VALUES ('outer')", &[]).await?;
        let failed = sql
            .transaction(Box::pin(async {
                sql.all("INSERT INTO t (v) VALUES ('failed')", &[]).await?;
                super::locked(outbox).deliveries.push(Delivery {
                    id: "msg_x".into(),
                    from: "local/".into(),
                    endpoints: vec![],
                    addresses: vec![],
                    via: None,
                });
                Err::<Value, _>(scp_core::protocol::RelayError::new(
                    scp_core::protocol::ErrorCode::InvalidParams,
                    "no",
                ))
            }))
            .await;
        assert!(failed.is_err());
        assert!(super::locked(outbox).deliveries.is_empty());
        sql.transaction(Box::pin(async {
            sql.all(
                "INSERT INTO t (v) VALUES (?)",
                &[ObjValue::Text("kept".into())],
            )
            .await?;
            Ok(Value::Null)
        }))
        .await
        .map_err(|_| RpcError::internal())?;
        Ok::<_, RpcError>(())
    })
    .await
    .expect("outer transaction");
    let rows = store
        .all("SELECT v FROM t ORDER BY rowid", &[])
        .await
        .expect("rows");
    let values: Vec<&str> = rows.iter().filter_map(|r| text(r, "v")).collect();
    assert_eq!(values, ["outer", "kept"]);
}

#[tokio::test]
async fn an_engine_call_inside_a_broker_transaction_rolls_back_to_its_savepoint() {
    let dir = temp_dir();
    let store: Arc<dyn Storage> =
        Arc::new(SqliteStore::open(&dir.join("relay.db")).expect("store"));
    nested_rollback(store).await;
}

#[cfg(feature = "turso")]
#[tokio::test(flavor = "multi_thread")]
async fn an_engine_call_inside_a_turso_transaction_rolls_back_to_its_savepoint() {
    let dir = temp_dir();
    let store: Arc<dyn Storage> =
        Arc::new(crate::store::turso::TursoStore::open(&dir.join("relay.db")).expect("store"));
    nested_rollback(store).await;
}

#[tokio::test]
async fn an_engine_transaction_of_its_own_commits_or_takes_back_its_outbox() {
    let dir = temp_dir();
    let store: Arc<dyn Storage> =
        Arc::new(SqliteStore::open(&dir.join("relay.db")).expect("store"));
    store
        .all("CREATE TABLE t (v TEXT)", &[])
        .await
        .expect("table");
    let (sql, outbox) = engine_sql(store.clone());
    let failed = sql
        .transaction(Box::pin(async {
            sql.all("INSERT INTO t (v) VALUES ('gone')", &[]).await?;
            super::locked(&outbox).chats.push(super::ChatOut::End(
                scp_objectives::engine::ObjChatStop {
                    chat: "chat_x".into(),
                    endpoint: "chat-x".into(),
                    machine: None,
                },
            ));
            Err::<Value, _>(scp_core::protocol::RelayError::new(
                scp_core::protocol::ErrorCode::Conflict,
                "no",
            ))
        }))
        .await;
    assert!(failed.is_err());
    assert!(super::locked(&outbox).chats.is_empty());
    let kept = sql
        .transaction(Box::pin(async {
            sql.all("INSERT INTO t (v) VALUES ('kept')", &[]).await?;
            Ok(json!(1))
        }))
        .await
        .expect("commit");
    assert_eq!(kept, json!(1));
    let rows = store.all("SELECT v FROM t", &[]).await.expect("rows");
    assert_eq!(rows.len(), 1);
    assert_eq!(text(&rows[0], "v"), Some("kept"));
}

#[test]
fn grant_objectives_are_checked_and_stored_as_json() {
    let param = |v: Value| Core::objective_param(Some(&v));
    let refused = |v: Value| param(v).expect_err("refused").message;
    assert_eq!(Core::objective_param(None).expect("none"), None);
    assert_eq!(param(Value::Null).expect("null"), None);
    assert_eq!(
        param(json!(false)).expect("false").as_deref(),
        Some("false")
    );
    assert_eq!(
        refused(json!(true)),
        "objective is {item?, kind?, brief?} or false"
    );
    assert_eq!(
        refused(json!(["SCP-1"])),
        "objective is {item?, kind?, brief?} or false"
    );
    assert_eq!(refused(json!({"epic": 1})), "objective takes no epic");
    assert_eq!(refused(json!({"item": "  "})), "objective.item is an item");
    assert_eq!(
        refused(json!({"kind": "epic"})),
        "objective.kind is issue or project"
    );
    assert_eq!(
        refused(json!({"brief": "x"})),
        "objective names an item, a kind or both"
    );
    assert_eq!(
        refused(json!({"kind": "issue", "brief": "x".repeat(65_537)})),
        "objective.brief is text of at most 65536 bytes"
    );
    let stored = param(json!({"item": " SCP-1 ", "kind": "issue", "brief": "do it"}))
        .expect("stored")
        .expect("json");
    assert_eq!(
        serde_json::from_str::<Value>(&stored).expect("json"),
        json!({"item": "SCP-1", "kind": "issue", "brief": "do it"})
    );
    let stored = param(json!({"kind": "project", "brief": ""}))
        .expect("stored")
        .expect("json");
    assert_eq!(
        serde_json::from_str::<Value>(&stored).expect("json"),
        json!({"kind": "project"})
    );
}

#[test]
fn bare_references_that_look_like_the_orgs() {
    for org in [
        "obj_1",
        "spc_x",
        "chat_y",
        "SCP-12",
        "A1-1",
        "ABCDEFGHIJ-123456789",
    ] {
        assert!(org_shaped(org), "{org}");
    }
    for local in [
        "scp",
        "SCP",
        "scp-1",
        "SCP-",
        "-1",
        "ABCDEFGHIJK-1",
        "SCP-1234567890",
        "1A-1",
    ] {
        assert!(!org_shaped(local), "{local}");
    }
}

#[test]
fn waits_read_as_numbers_and_stop_at_the_cap() {
    assert_eq!(wait_of(None, 50.0), 0.0);
    assert_eq!(wait_of(Some(&json!(5)), 50.0), 5.0);
    assert_eq!(wait_of(Some(&json!("7")), 50.0), 7.0);
    assert_eq!(wait_of(Some(&json!("x")), 50.0), 0.0);
    assert_eq!(wait_of(Some(&json!(true)), 50.0), 1.0);
    assert_eq!(wait_of(Some(&json!(500)), 50.0), 50.0);
    assert_eq!(wait_of(Some(&json!(-3)), 50.0), -3.0);
    assert_eq!(wait_of(Some(&json!([1])), 50.0), 1.0);
    assert_eq!(wait_of(Some(&json!(["2"])), 50.0), 2.0);
    assert_eq!(wait_of(Some(&json!([])), 50.0), 0.0);
    assert_eq!(wait_of(Some(&json!([1, 2])), 50.0), 0.0);
    assert_eq!(wait_of(Some(&json!("0x1")), 50.0), 1.0);
    assert_eq!(wait_of(Some(&json!("0b11")), 50.0), 3.0);
    assert_eq!(wait_of(Some(&json!(" 12 ")), 50.0), 12.0);
    assert_eq!(wait_of(Some(&json!("Infinity")), 50.0), 50.0);
    assert_eq!(wait_of(Some(&json!("inf")), 50.0), 0.0);
    assert_eq!(wait_of(Some(&json!({})), 50.0), 0.0);
    assert_eq!(wait_of(Some(&json!("\u{85}5")), 50.0), 0.0);
    assert_eq!(wait_of(Some(&json!("\u{2028}5\u{feff}")), 50.0), 5.0);
}

#[test]
fn a_duplicate_is_the_kept_operation_only_for_the_same_ask_or_turn() {
    assert!(same_operation(
        &json!({"ask": {"id": "cmt_1"}, "message": "msg_1"}),
        &json!({"ask": {"id": "cmt_1"}, "message": null})
    ));
    assert!(!same_operation(
        &json!({"ask": {"id": "cmt_1"}}),
        &json!({"ask": {"id": "cmt_2"}})
    ));
    assert!(same_operation(
        &json!({"seq": 3, "id": "msg_1"}),
        &json!({"seq": 3})
    ));
    assert!(!same_operation(&json!({}), &json!({})));
}

#[tokio::test]
async fn hello_lists_objectives_and_its_limits() {
    let (_dir, core) = core().await;
    let hello = core.hello_result(Value::Null, None);
    let capabilities: Vec<&str> = hello["capabilities"]
        .as_array()
        .expect("capabilities")
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert!(capabilities.contains(&"objectives"));
    assert!(capabilities.contains(&"objectives.ask"));
    assert_eq!(hello["limits"]["objSpacesMax"], 256);
    assert_eq!(hello["limits"]["objPageMax"], 200);
    let mut advertised = hello.clone();
    crate::hooks::advertise(&mut advertised);
    let caps = advertised["capabilities"].as_array().expect("caps");
    let hook = caps.iter().position(|c| c == "hook").expect("hook");
    let objectives = caps
        .iter()
        .position(|c| c == "objectives")
        .expect("objectives");
    assert_eq!(hook + 1, objectives);
    core.obj
        .served
        .store(false, std::sync::atomic::Ordering::SeqCst);
    let hello = core.hello_result(Value::Null, None);
    assert!(
        !hello["capabilities"]
            .as_array()
            .expect("capabilities")
            .iter()
            .any(|c| c.as_str().is_some_and(|c| c.starts_with("objectives")))
    );
}

#[tokio::test]
async fn the_broker_store_has_the_objectives_tables_and_columns() {
    let (_dir, core) = core().await;
    for table in [
        "obj_spaces",
        "obj_items",
        "obj_events",
        "obj_chats",
        "obj_asks",
    ] {
        let rows = core
            .store
            .all(
                "SELECT name FROM sqlite_master WHERE type = 'table' AND name = ?",
                &[SqlValue::Text(table.into())],
            )
            .await
            .expect("tables");
        assert_eq!(rows.len(), 1, "{table}");
    }
    for (table, column) in [
        ("messages", "obj"),
        ("endpoints", "objective"),
        ("grants", "objective"),
    ] {
        let columns = core
            .store
            .all(&format!("PRAGMA table_info({table})"), &[])
            .await
            .expect("columns");
        assert!(
            columns.iter().any(|c| text(c, "name") == Some(column)),
            "{table}.{column}"
        );
    }
}

#[tokio::test]
async fn principals_are_the_brokers_endpoints() {
    let (_dir, core) = core().await;
    let human = core.human_id().await.expect("human").expect("human id");
    let view = core
        .obj_principal(&human)
        .await
        .expect("view")
        .expect("human");
    assert_eq!(view.name, "local");
    assert_eq!(view.address.as_deref(), Some("local/"));
    assert!(view.presence.is_none());
    assert!(core.obj_principal("ep_none").await.expect("view").is_none());
    assert_eq!(
        core.obj_resolve("local/").await.expect("resolve"),
        Some(human.clone())
    );
    assert_eq!(core.obj_resolve(&human).await.expect("resolve"), None);
    assert_eq!(
        core.obj_resolve("local/nobody").await.expect("resolve"),
        None
    );
    let actor = crate::authority::Actor::Human { tty: true };
    let caller = core.obj_caller(Some(&actor)).await.expect("caller");
    assert!(caller.steward && !caller.read_only);
    let observer = core.obj_caller(None).await.expect("observer");
    assert!(observer.steward && observer.read_only);
    let records = core.obj_principal_records(5000).await.expect("records");
    let mine = records
        .iter()
        .find(|r| r["id"] == json!(human))
        .expect("the human's record");
    assert_eq!(mine["steward"], true);
    assert_eq!(mine["tree"], json!(human));
    assert_eq!(mine["groups"], json!([]));
    assert!(mine.contains_key("presence"));
}

#[tokio::test]
async fn the_principal_stamp_moves_with_memberships() {
    let (_dir, core) = core().await;
    let human = core.human_id().await.expect("human").expect("human id");
    let before = core.obj_principal_stamp().await.expect("stamp");
    assert_eq!(core.obj_principal_stamp().await.expect("stamp"), before);
    core.store
        .all(
            "INSERT INTO group_members (name, endpoint, added_by, at) VALUES ('g', ?, ?, 0)",
            &[SqlValue::Text(human.clone()), SqlValue::Text(human.clone())],
        )
        .await
        .expect("member");
    assert_ne!(core.obj_principal_stamp().await.expect("stamp"), before);
}

#[tokio::test]
async fn host_jobs_back_off_and_idempotent_copies_keep_their_generation() {
    let (_dir, core) = core().await;
    core.obj_job_add("obj_release", &json!({"agent": "ep_a"}), 0)
        .await
        .expect("job");
    core.obj_job_add(
        "obj_idem_store",
        &json!({"caller": "ep_h", "key": "k", "result": null, "gen": "g"}),
        0,
    )
    .await
    .expect("job");
    let due = core.obj_jobs_due(50).await.expect("due");
    assert_eq!(due.len(), 2);
    core.obj_job_drop("obj_idem_store", "ep_h", "k")
        .await
        .expect("drop");
    assert!(!core.obj_job_live(due[1].0).await.expect("live"));
    core.obj_job_done(due[0].0, true, 0, 30_000)
        .await
        .expect("retry");
    assert!(core.obj_jobs_due(50).await.expect("due").is_empty());
    let row = core
        .store
        .all(
            "SELECT attempts FROM obj_host_jobs WHERE id = ?",
            &[SqlValue::Int(due[0].0)],
        )
        .await
        .expect("row");
    assert_eq!(integer(&row[0], "attempts"), Some(1));
    core.obj_job_done(due[0].0, false, 1, 30_000)
        .await
        .expect("done");
    assert!(!core.obj_job_live(due[0].0).await.expect("live"));

    assert_eq!(
        core.obj_idem_local("ep_h", "k", None).await.expect("read"),
        None
    );
    let pending = json!({"result": null, "boot": super::external::boot()});
    assert_eq!(
        core.obj_idem_local("ep_h", "k", Some(&pending))
            .await
            .expect("set"),
        Some(pending)
    );
    let forgotten = json!("forgotten");
    assert_eq!(
        core.obj_idem_local("ep_h", "k", Some(&forgotten))
            .await
            .expect("set"),
        Some(forgotten)
    );
    assert_eq!(
        core.obj_idem_local("ep_h", "k", Some(&Value::Null))
            .await
            .expect("clear"),
        None
    );
    assert_eq!(
        core.obj_idem_gen("ep_h", "k", false).await.expect("gen"),
        ""
    );
    let first = core.obj_idem_gen("ep_h", "k", true).await.expect("gen");
    assert_eq!(
        core.obj_idem_gen("ep_h", "k", false).await.expect("gen"),
        first
    );
    let store = json!({"caller": "ep_h", "key": "k", "gen": first});
    assert!(
        core.obj_idem_current("obj_idem_store", &store)
            .await
            .expect("current")
    );
    let second = core.obj_idem_gen("ep_h", "k", true).await.expect("gen");
    assert_ne!(first, second);
    assert!(
        !core
            .obj_idem_current("obj_idem_store", &store)
            .await
            .expect("current")
    );
    assert!(
        core.obj_idem_current("obj_release", &store)
            .await
            .expect("current")
    );
    assert_eq!(
        core.obj_idem_local("ep_h", "k", None).await.expect("read"),
        None
    );

    assert_eq!(
        core.obj_state("provider_cursor", None)
            .await
            .expect("state"),
        None
    );
    assert_eq!(
        core.obj_state("provider_cursor", Some("c1"))
            .await
            .expect("state")
            .as_deref(),
        Some("c1")
    );
    assert!(!core.obj_seen("frame:1").await.expect("seen"));
    assert!(core.obj_seen("frame:1").await.expect("seen"));
}

#[tokio::test]
async fn a_message_tag_and_the_envelope_carry_the_item_event() {
    let (_dir, core) = core().await;
    let human = core.human_id().await.expect("human").expect("human id");
    core.store
        .all(
            "INSERT INTO messages (id, thread, reply_to, kind, from_ep, to_addr, body, mime, data_class, attachments, hop, created_at, expires_at) VALUES ('msg_t', 'obj:obj_1', NULL, 'request', ?, 'local/', 'A or B?', 'text/plain', 'public', '[]', 0, 1, 2)",
            &[SqlValue::Text(human.clone())],
        )
        .await
        .expect("message");
    let obj = json!({"space": "spc_1", "item": "obj_1", "seq": 3, "type": "asked"});
    core.obj_tag("msg_t", Some("local/#obj.scp.1"), &obj)
        .await
        .expect("tag");
    let row = core
        .store
        .all("SELECT * FROM messages WHERE id = 'msg_t'", &[])
        .await
        .expect("row");
    let envelope = core
        .message_envelope(&row[0], &human)
        .await
        .expect("envelope");
    assert_eq!(envelope["via"], "local/#obj.scp.1");
    assert_eq!(envelope["obj"], obj);
}

#[tokio::test]
async fn a_flush_drops_what_a_rolled_back_change_queued() {
    let (_dir, mut core) = core().await;
    super::locked(&core.obj.outbox).deliveries.push(Delivery {
        id: "msg_never_written".into(),
        from: "local/".into(),
        endpoints: vec!["ep_none".into()],
        addresses: vec!["local/none".into()],
        via: Some("local/#obj.scp.1".into()),
    });
    core.obj_flush().await;
    assert!(super::locked(&core.obj.outbox).deliveries.is_empty());
}

#[tokio::test]
async fn a_chat_without_a_launcher_reports_unsupported() {
    let (_dir, core) = core().await;
    let (tx, rx) = std::sync::mpsc::channel();
    let report: super::Report = Arc::new(move |reason: String, clean: bool| {
        let _ = tx.send((reason, clean));
    });
    core.obj_chat_start(
        scp_objectives::engine::ObjChatLaunch {
            chat: "chat_1".into(),
            source: "ep_a".into(),
            endpoint: "chat-1".into(),
            mode: "seeded".into(),
            seed: String::new(),
            item: "obj_1".into(),
            at_seq: 0,
            token: "t".into(),
            harness: None,
            session: None,
            transcript: None,
            cwd: None,
        },
        Some(report),
    );
    assert_eq!(
        rx.recv().expect("report"),
        ("unsupported".to_owned(), false)
    );
}

#[tokio::test]
async fn a_launcher_gets_the_chat_on_stdin_and_its_exit_is_reported() {
    let (dir, mut core) = core().await;
    let out = dir.join("in");
    core.obj.chat_command = Some(vec![
        "sh".into(),
        "-c".into(),
        format!("cat > '{}'; exit 3", out.display()),
    ]);
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let report: super::Report = Arc::new(move |reason: String, clean: bool| {
        let _ = tx.send((reason, clean));
    });
    core.obj_chat_start(
        scp_objectives::engine::ObjChatLaunch {
            chat: "chat_2".into(),
            source: "ep_a".into(),
            endpoint: "chat-2".into(),
            mode: "seeded".into(),
            seed: "seed".into(),
            item: "obj_1".into(),
            at_seq: 4,
            token: "tok".into(),
            harness: Some("codex".into()),
            session: None,
            transcript: None,
            cwd: None,
        },
        Some(report),
    );
    let reported = tokio::time::timeout(std::time::Duration::from_secs(10), rx.recv())
        .await
        .expect("in time")
        .expect("report");
    assert_eq!(reported, ("the launcher exited 3".to_owned(), false));
    let line: Value =
        serde_json::from_str(std::fs::read_to_string(&out).expect("stdin").trim()).expect("json");
    assert_eq!(line["scp"], 1);
    assert_eq!(line["event"], "chat");
    assert_eq!(line["chat"], "chat_2");
    assert_eq!(line["at_seq"], 4);
    assert_eq!(line["token"], "tok");
    assert!(super::locked(&core.obj.chats).is_empty());
}

#[test]
fn the_provider_binding_needs_a_secret() {
    let env = |pairs: &[(&str, &str)]| {
        pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect::<std::collections::BTreeMap<_, _>>()
    };
    assert!(super::provider_from_env(&env(&[])).expect("none").is_none());
    assert_eq!(
        super::provider_from_env(&env(&[("SCP_OBJECTIVES_URL", "https://p.example")]))
            .err()
            .as_deref(),
        Some(
            "SCP_OBJECTIVES_URL needs SCP_OBJECTIVES_SECRET_FILE or SCP_OBJECTIVES_SECRET_ENV for the provider's secret"
        )
    );
    let bound = super::provider_from_env(&env(&[
        ("SCP_OBJECTIVES_URL", "http://127.0.0.1:9"),
        ("SCP_OBJECTIVES_SECRET_ENV", "X"),
    ]))
    .expect("bound");
    assert!(bound.is_some());
    assert!(
        super::provider_from_env(&env(&[
            ("SCP_OBJECTIVES_URL", "http://example.com"),
            ("SCP_OBJECTIVES_SECRET_FILE", "/tmp/x"),
        ]))
        .is_err()
    );
}

#[test]
fn an_unpaired_surrogate_in_an_objectives_request_reaches_the_engine_as_nul() {
    let parsed = crate::server::parse_request(
        r#"{"id":1,"method":"obj_create","params":{"title":"a\ud800b","body":"😀 \\ud800"}}"#,
    )
    .expect("read");
    assert_eq!(parsed.method, "obj_create");
    assert_eq!(parsed.params["title"], "a\u{0}b");
    assert_eq!(parsed.params["body"], "\u{1F600} \\ud800");
    let lone_low =
        crate::server::parse_request(r#"{"id":2,"method":"obj_get","params":{"item":"\udc00"}}"#)
            .expect("read");
    assert_eq!(lone_low.params["item"], "\u{0}");
    let other =
        crate::server::parse_request(r#"{"id":3,"method":"send","params":{"body":"\ud800"}}"#);
    assert_eq!(other.err().expect("refused")["error"]["code"], -32700);
}

#[test]
fn an_event_that_hides_an_item_is_not_shown_to_a_steward_outside_its_readers() {
    let event = |changes: Value| -> scp_objectives::types::ObjEvent {
        serde_json::from_value(json!({
            "id": "evt_1", "space": "local/scp", "seq": 1, "at": "2026-01-01T00:00:00.000Z", "actor": "ep_h",
            "item": "obj_1", "type": "updated", "changes": changes, "record": null, "summary": "s"
        }))
        .expect("event")
    };
    let hides = |changes: Value| super::engine::event_hides(Some(&event(changes)));
    assert!(hides(
        json!({"relation": {"from": null, "to": {"type": "blocks", "to": {"hidden": true}}}})
    ));
    assert!(hides(
        json!({"initiatives": {"from": [], "to": [{"hidden": true}]}})
    ));
    assert!(!hides(
        json!({"relation": {"from": null, "to": {"type": "blocks", "to": "obj_2"}}})
    ));
    assert!(!hides(json!({"state": {"from": "todo", "to": "done"}})));
    assert!(!super::engine::event_hides(None));
}

#[tokio::test]
async fn an_endpoint_shows_its_objective_in_views_and_listings_while_the_item_is_open() {
    let (_dir, mut core) = core().await;
    let human = core.human_id().await.expect("human").expect("human id");
    let steward = core
        .obj_caller(Some(&crate::authority::Actor::Human { tty: true }))
        .await
        .expect("caller");
    let mut space = serde_json::Map::new();
    space.insert("slug".into(), json!("scp"));
    space.insert("key".into(), json!("SCP"));
    core.obj_call(&steward, "obj_space_create", space)
        .await
        .expect("space");
    let mut create = serde_json::Map::new();
    create.insert("space".into(), json!("scp"));
    create.insert("kind".into(), json!("issue"));
    create.insert("title".into(), json!("work"));
    let item = core
        .obj_call(&steward, "obj_create", create)
        .await
        .expect("item");
    let id = item["id"].as_str().expect("item id").to_owned();
    let objective = json!({"item": id, "short_id": "SCP-1", "address": "local/scp/SCP-1"});
    core.store
        .all(
            "UPDATE obj_items SET agent = ? WHERE id = ?",
            &[SqlValue::Text(human.clone()), SqlValue::Text(id.clone())],
        )
        .await
        .expect("agent");
    core.store
        .all(
            "UPDATE endpoints SET objective = ? WHERE id = ?",
            &[
                SqlValue::Text(objective.to_string()),
                SqlValue::Text(human.clone()),
            ],
        )
        .await
        .expect("objective");
    let row = core.must_endpoint(&human).await.expect("row");
    assert_eq!(core.view(&row).await.expect("view")["objective"], objective);
    let listed = core
        .list_endpoints(&serde_json::Map::new(), None)
        .await
        .expect("list");
    let mine = listed["endpoints"]
        .as_array()
        .expect("endpoints")
        .iter()
        .find(|v| v["id"] == json!(human))
        .cloned()
        .expect("the human listed");
    assert_eq!(mine["objective"], objective);
    core.store
        .all(
            "UPDATE obj_items SET state_cat = 'completed' WHERE id = ?",
            &[SqlValue::Text(id)],
        )
        .await
        .expect("closed");
    let row = core.must_endpoint(&human).await.expect("row");
    assert!(
        core.view(&row)
            .await
            .expect("view")
            .get("objective")
            .is_none()
    );
}

/// the broker's store, with statements that start with an armed prefix failing as a storage failure would
struct Failing {
    inner: Arc<dyn Storage>,
    prefix: std::sync::Mutex<Option<String>>,
}

impl Failing {
    fn arm(&self, prefix: Option<&str>) {
        *self.prefix.lock().expect("prefix") = prefix.map(str::to_owned);
    }

    fn fails(&self, statement: &str) -> bool {
        self.prefix
            .lock()
            .expect("prefix")
            .as_deref()
            .is_some_and(|p| statement.trim_start().starts_with(p))
    }
}

#[async_trait::async_trait]
impl Storage for Failing {
    async fn all(
        &self,
        statement: &str,
        params: &[SqlValue],
    ) -> crate::store::StoreResult<Vec<crate::store::Row>> {
        if self.fails(statement) {
            return Err(crate::store::StoreError::Database("armed failure".into()));
        }
        if let Some(transaction) = crate::store::active(self) {
            return transaction.lock().await.all(statement, params).await;
        }
        self.inner.all(statement, params).await
    }

    async fn read(
        &self,
        statement: &str,
        params: &[SqlValue],
    ) -> crate::store::StoreResult<Vec<crate::store::Row>> {
        self.inner.read(statement, params).await
    }

    async fn begin(&self) -> crate::store::StoreResult<Box<dyn crate::store::Transaction>> {
        self.inner.begin().await
    }
}

async fn failing_core() -> (PathBuf, Arc<Failing>, Core) {
    let dir = temp_dir();
    let paths = Paths::new(dir.clone());
    let failing = Arc::new(Failing {
        inner: Arc::new(SqliteStore::open(&paths.database).expect("store")),
        prefix: std::sync::Mutex::new(None),
    });
    let core = Core::new(
        failing.clone(),
        Limits::default(),
        paths,
        dir.join("policy.json"),
    )
    .await
    .expect("core");
    (dir, failing, core)
}

fn params(value: Value) -> serde_json::Map<String, Value> {
    match value {
        Value::Object(map) => map,
        _ => serde_json::Map::new(),
    }
}

#[tokio::test]
async fn a_change_whose_message_cannot_be_written_fails_and_leaves_nothing() {
    let (_dir, failing, core) = failing_core().await;
    let steward = core
        .obj_caller(Some(&crate::authority::Actor::Human { tty: true }))
        .await
        .expect("caller");
    core.store
        .all(
            "INSERT INTO endpoints (id, handle, kind, harness, created_at, labels) VALUES ('ep_alice', 'alice', 'agent', 'codex', 1, '{}')",
            &[],
        )
        .await
        .expect("agent");
    core.obj_call(
        &steward,
        "obj_space_create",
        params(json!({"slug": "alpha", "key": "ALP"})),
    )
    .await
    .expect("space");
    core.obj_call(
        &steward,
        "obj_space_member",
        params(json!({"space": "alpha", "principal": "local/alice", "role": "member"})),
    )
    .await
    .expect("member");
    failing.arm(Some("INSERT INTO messages"));
    let refused = core
        .obj_call(
            &steward,
            "obj_create",
            params(
                json!({"space": "alpha", "kind": "issue", "title": "lost", "agent": "local/alice"}),
            ),
        )
        .await
        .expect_err("the change fails with its message");
    assert_eq!(
        super::code_of(&refused),
        scp_core::protocol::ErrorCode::Unavailable
    );
    failing.arm(None);
    let items = core
        .store
        .all("SELECT COUNT(*) AS n FROM obj_items", &[])
        .await
        .expect("items");
    assert_eq!(integer(&items[0], "n"), Some(0));
    assert!(super::locked(&core.obj.outbox).deliveries.is_empty());
    core.obj_call(
        &steward,
        "obj_create",
        params(json!({"space": "alpha", "kind": "issue", "title": "kept", "agent": "local/alice"})),
    )
    .await
    .expect("kept");
    assert_eq!(super::locked(&core.obj.outbox).deliveries.len(), 1);
}

#[tokio::test]
async fn nested_engine_work_fails_before_it_runs_when_no_savepoint_can_be_set() {
    let (_dir, failing, core) = failing_core().await;
    let store: Arc<dyn Storage> = failing.clone();
    store
        .all("CREATE TABLE t (v TEXT)", &[])
        .await
        .expect("table");
    let (sql, _outbox) = engine_sql(store.clone());
    failing.arm(Some("SAVEPOINT"));
    let ran = std::sync::atomic::AtomicBool::new(false);
    let ran = &ran;
    let sql = &sql;
    crate::store::transaction(store.clone(), async {
        let nested = sql
            .transaction(Box::pin(async {
                ran.store(true, std::sync::atomic::Ordering::SeqCst);
                sql.all("INSERT INTO t (v) VALUES ('x')", &[]).await?;
                Ok(Value::Null)
            }))
            .await;
        assert!(nested.is_err());
        Ok::<_, RpcError>(())
    })
    .await
    .expect("outer");
    failing.arm(None);
    assert!(!ran.load(std::sync::atomic::Ordering::SeqCst));
    let rows = core.store.all("SELECT v FROM t", &[]).await.expect("rows");
    assert!(rows.is_empty());
}

#[tokio::test]
async fn an_engine_read_sees_one_snapshot_of_the_brokers_store() {
    let dir = temp_dir();
    let path = dir.join("relay.db");
    let store: Arc<dyn Storage> = Arc::new(SqliteStore::open(&path).expect("store"));
    store
        .all("CREATE TABLE t (v TEXT)", &[])
        .await
        .expect("table");
    let other: Arc<dyn Storage> = Arc::new(SqliteStore::open(&path).expect("other"));
    let (sql, _outbox) = engine_sql(store.clone());
    let sql = &sql;
    let writer = other.clone();
    let counts = sql
        .read(Box::pin(async move {
            let count = |rows: Vec<scp_objectives::engine::Row>| rows[0].int("n").unwrap_or(-1);
            let before = count(sql.all("SELECT COUNT(*) AS n FROM t", &[]).await?);
            let write =
                tokio::spawn(
                    async move { writer.all("INSERT INTO t (v) VALUES ('late')", &[]).await },
                );
            tokio::time::sleep(std::time::Duration::from_millis(300)).await;
            let after = count(sql.all("SELECT COUNT(*) AS n FROM t", &[]).await?);
            Ok(json!([before, after, write.is_finished()]))
        }))
        .await
        .expect("read");
    assert_eq!(counts, json!([0, 0, false]));
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    let rows = other
        .all("SELECT COUNT(*) AS n FROM t", &[])
        .await
        .expect("rows");
    assert_eq!(integer(&rows[0], "n"), Some(1));
}

#[test]
fn a_retry_of_a_send_in_progress_is_refused_until_it_ends() {
    let set: Shared<std::collections::HashSet<(String, String)>> = Arc::default();
    let first = super::calls::Sending::begin(&set, "ep_h", "k").expect("first");
    let retry = super::calls::Sending::begin(&set, "ep_h", "k")
        .err()
        .expect("retry");
    assert_eq!(
        retry.message,
        "the first call with client_id k is still running"
    );
    assert_eq!(
        super::code_of(&retry),
        scp_core::protocol::ErrorCode::Unavailable
    );
    assert!(super::calls::Sending::begin(&set, "ep_other", "k").is_ok());
    drop(first);
    assert!(super::calls::Sending::begin(&set, "ep_h", "k").is_ok());
}

#[test]
fn a_chat_turn_reaches_no_watcher_until_its_message_is_sent() {
    let outbox: Shared<Outbox> = Arc::default();
    let turn = |chat: &str, seq: i64| {
        super::ChatOut::Message(scp_objectives::engine::ObjChatMessageOut {
            chat: chat.into(),
            owner: "ep_h".into(),
            space: "spc_1".into(),
            message: params(json!({"seq": seq, "text": "hi"})),
        })
    };
    super::locked(&outbox)
        .chats
        .extend([turn("chat_1", 3), turn("chat_1", 4), turn("chat_2", 3)]);
    let held = super::hold_turns(&outbox, "chat_1", &json!(3));
    assert_eq!(held.len(), 1);
    assert_eq!(super::locked(&outbox).chats.len(), 2);
}

struct FakeProvider {
    syncs: std::sync::atomic::AtomicUsize,
    reads: std::sync::atomic::AtomicUsize,
    answered: std::sync::atomic::AtomicUsize,
    /// while a call runs: whether this queued store is still current for its key
    probe: std::sync::Mutex<Option<(std::sync::Weak<tokio::sync::Mutex<Core>>, Value)>>,
    current: std::sync::Mutex<Option<bool>>,
}

#[async_trait::async_trait]
impl scp_objectives::ObjectivesProvider for FakeProvider {
    fn name(&self) -> String {
        "fake".into()
    }
    fn capabilities(&self) -> Vec<String> {
        Vec::new()
    }
    fn limits(&self) -> serde_json::Map<String, Value> {
        serde_json::Map::new()
    }
    async fn call(
        &self,
        _caller: &scp_objectives::ObjProviderCaller,
        method: &str,
        _params: serde_json::Map<String, Value>,
    ) -> Result<Value, scp_core::protocol::RelayError> {
        if method == "obj_records" {
            self.reads.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            return Ok(json!({"records": [{"kind": "comment"}], "cursor": "more"}));
        }
        if method == "obj_answered" {
            self.answered
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }
        if method == "obj_spaces" {
            return Ok(json!({"spaces": [{"address": "local/alpha"}]}));
        }
        let probe = super::locked(&self.probe).clone();
        if method == "obj_ask"
            && let Some((core, queued)) = probe
            && let Some(core) = core.upgrade()
        {
            let current = core
                .lock()
                .await
                .obj_idem_current("obj_idem_store", &queued)
                .await
                .expect("current");
            *super::locked(&self.current) = Some(current);
            return Err(scp_core::protocol::RelayError::new(
                scp_core::protocol::ErrorCode::InvalidParams,
                "refused",
            ));
        }
        Ok(Value::Null)
    }
    async fn sync_principals(
        &self,
        _records: Vec<serde_json::Map<String, Value>>,
    ) -> Result<(), scp_core::protocol::RelayError> {
        self.syncs.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Ok(())
    }
}

fn fake() -> Arc<FakeProvider> {
    Arc::new(FakeProvider {
        syncs: std::sync::atomic::AtomicUsize::new(0),
        reads: std::sync::atomic::AtomicUsize::new(0),
        answered: std::sync::atomic::AtomicUsize::new(0),
        probe: std::sync::Mutex::new(None),
        current: std::sync::Mutex::new(None),
    })
}

#[tokio::test]
async fn each_provider_poll_syncs_changed_principals_and_derives_the_caller_again() {
    let (_dir, core) = core().await;
    let human = core.human_id().await.expect("human").expect("human id");
    let shared = Arc::new(tokio::sync::Mutex::new(core));
    let provider = fake();
    let external = super::external::External::new(provider.clone(), None);
    let actor = crate::authority::Actor::Human { tty: true };
    let caller = super::calls::poll_caller(&shared, &external, None, Some(&actor))
        .await
        .expect("caller");
    assert_eq!(caller.principal, human);
    super::calls::poll_caller(&shared, &external, None, Some(&actor))
        .await
        .expect("caller");
    assert_eq!(provider.syncs.load(std::sync::atomic::Ordering::SeqCst), 1);
    shared
        .lock()
        .await
        .store
        .all(
            "INSERT INTO group_members (name, endpoint, added_by, at) VALUES ('g', ?, ?, 0)",
            &[SqlValue::Text(human.clone()), SqlValue::Text(human)],
        )
        .await
        .expect("member");
    super::calls::poll_caller(&shared, &external, None, Some(&actor))
        .await
        .expect("caller");
    assert_eq!(provider.syncs.load(std::sync::atomic::Ordering::SeqCst), 2);
}

#[tokio::test]
async fn an_answer_poll_reads_a_bounded_number_of_pages_syncing_principals_before_each_and_stops_at_the_deadline()
 {
    let (_dir, core) = core().await;
    let shared = Arc::new(tokio::sync::Mutex::new(core));
    let provider = fake();
    let external = super::external::External::new(provider.clone(), None);
    let actor = crate::authority::Actor::Human { tty: true };
    let mut cursor = None;
    let past = tokio::time::Instant::now();
    let answer = super::calls::provider_answer(
        &shared,
        &external,
        None,
        Some(&actor),
        ("obj_1", "cmt_1"),
        &mut cursor,
        past,
    )
    .await
    .expect("poll");
    assert!(answer.is_none());
    assert_eq!(provider.reads.load(std::sync::atomic::Ordering::SeqCst), 0);
    let later = tokio::time::Instant::now() + std::time::Duration::from_secs(30);
    super::calls::provider_answer(
        &shared,
        &external,
        None,
        Some(&actor),
        ("obj_1", "cmt_1"),
        &mut cursor,
        later,
    )
    .await
    .expect("poll");
    assert_eq!(provider.reads.load(std::sync::atomic::Ordering::SeqCst), 5);
    assert_eq!(cursor.as_deref(), Some("more"));
    assert_eq!(provider.syncs.load(std::sync::atomic::Ordering::SeqCst), 1);
}

#[tokio::test]
async fn a_failed_provider_frame_keeps_the_cursor_before_it() {
    let (_dir, failing, mut core) = failing_core().await;
    let external = Arc::new(super::external::External::new(fake(), None));
    use super::external::Event;
    failing.arm(Some("DELETE FROM deliveries"));
    let purge = scp_objectives::ObjProviderFrame::Purge {
        thread: "chat:chat_1".into(),
    };
    assert!(
        !external
            .process(&mut core, Event::Frame(0, Box::new(purge)))
            .await
    );
    failing.arm(None);
    assert!(
        external
            .process(&mut core, Event::Cursor(0, "c2".into()))
            .await
    );
    assert_eq!(
        core.obj_state("provider_cursor", None)
            .await
            .expect("state"),
        None
    );
    assert!(
        external
            .process(&mut core, Event::Cursor(1, "c3".into()))
            .await
    );
    assert_eq!(
        core.obj_state("provider_cursor", None)
            .await
            .expect("state")
            .as_deref(),
        Some("c3")
    );
}

#[tokio::test]
async fn a_nested_call_dropped_before_its_savepoint_settles_leaves_nothing_in_the_outer_change() {
    let dir = temp_dir();
    let store: Arc<dyn Storage> =
        Arc::new(SqliteStore::open(&dir.join("relay.db")).expect("store"));
    store
        .all("CREATE TABLE t (v TEXT)", &[])
        .await
        .expect("table");
    let (sql, _outbox) = engine_sql(store.clone());
    let sql = &sql;
    crate::store::transaction(store.clone(), async {
        store.all("INSERT INTO t (v) VALUES ('outer')", &[]).await?;
        let abandoned = tokio::time::timeout(
            std::time::Duration::from_millis(100),
            sql.transaction(Box::pin(async {
                sql.all("INSERT INTO t (v) VALUES ('dropped')", &[]).await?;
                std::future::pending::<()>().await;
                Ok(Value::Null)
            })),
        )
        .await;
        assert!(abandoned.is_err());
        sql.all("INSERT INTO t (v) VALUES ('after')", &[])
            .await
            .map_err(|_| RpcError::internal())?;
        Ok::<_, RpcError>(())
    })
    .await
    .expect("outer");
    let rows = store
        .all("SELECT v FROM t ORDER BY rowid", &[])
        .await
        .expect("rows");
    let values: Vec<&str> = rows.iter().filter_map(|r| text(r, "v")).collect();
    assert_eq!(values, ["outer", "after"]);
}

#[tokio::test]
async fn an_unsettled_savepoint_keeps_the_outer_change_from_committing() {
    let dir = temp_dir();
    let store: Arc<dyn Storage> =
        Arc::new(SqliteStore::open(&dir.join("relay.db")).expect("store"));
    store
        .all("CREATE TABLE t (v TEXT)", &[])
        .await
        .expect("table");
    let (sql, _outbox) = engine_sql(store.clone());
    let sql = &sql;
    let outer = crate::store::transaction(store.clone(), async {
        store.all("INSERT INTO t (v) VALUES ('outer')", &[]).await?;
        let abandoned = tokio::time::timeout(
            std::time::Duration::from_millis(100),
            sql.transaction(Box::pin(async {
                sql.all("INSERT INTO t (v) VALUES ('dropped')", &[]).await?;
                std::future::pending::<()>().await;
                Ok(Value::Null)
            })),
        )
        .await;
        assert!(abandoned.is_err());
        Ok::<_, RpcError>(())
    })
    .await;
    assert!(outer.is_err());
    let rows = store.all("SELECT v FROM t", &[]).await.expect("rows");
    assert!(rows.is_empty());
    crate::store::transaction(store.clone(), async {
        store.all("INSERT INTO t (v) VALUES ('next')", &[]).await?;
        Ok::<_, RpcError>(())
    })
    .await
    .expect("a later change commits");
}

#[tokio::test]
async fn a_savepoint_whose_rollback_fails_stays_owed_until_it_is_rolled_back() {
    let (_dir, failing, core) = failing_core().await;
    let store: Arc<dyn Storage> = failing.clone();
    store
        .all("CREATE TABLE t (v TEXT)", &[])
        .await
        .expect("table");
    let (sql, _outbox) = engine_sql(store.clone());
    let sql = &sql;
    let failing = &failing;
    crate::store::transaction(store.clone(), async {
        store.all("INSERT INTO t (v) VALUES ('outer')", &[]).await?;
        let abandoned = tokio::time::timeout(
            std::time::Duration::from_millis(100),
            sql.transaction(Box::pin(async {
                sql.all("INSERT INTO t (v) VALUES ('dropped')", &[]).await?;
                std::future::pending::<()>().await;
                Ok(Value::Null)
            })),
        )
        .await;
        assert!(abandoned.is_err());
        failing.arm(Some("ROLLBACK TO"));
        assert!(sql.all("SELECT 1 AS y", &[]).await.is_err());
        failing.arm(Some("RELEASE"));
        assert!(sql.all("SELECT 1 AS y", &[]).await.is_err());
        failing.arm(None);
        sql.all("INSERT INTO t (v) VALUES ('after')", &[])
            .await
            .map_err(|_| RpcError::internal())?;
        Ok::<_, RpcError>(())
    })
    .await
    .expect("outer");
    let rows = core
        .store
        .all("SELECT v FROM t ORDER BY rowid", &[])
        .await
        .expect("rows");
    let values: Vec<&str> = rows.iter().filter_map(|r| text(r, "v")).collect();
    assert_eq!(values, ["outer", "after"]);
}

#[tokio::test]
async fn a_read_that_fails_after_finding_upkeep_due_keeps_the_upkeep() {
    let (_dir, core) = core().await;
    let steward = core
        .obj_caller(Some(&crate::authority::Actor::Human { tty: true }))
        .await
        .expect("caller");
    core.obj_call(
        &steward,
        "obj_space_create",
        params(json!({"slug": "alpha", "key": "ALP"})),
    )
    .await
    .expect("space");
    core.obj_call(
        &steward,
        "obj_create",
        params(json!({"space": "alpha", "kind": "issue", "title": "one"})),
    )
    .await
    .expect("item");
    let item = core
        .store
        .all("SELECT id FROM obj_items", &[])
        .await
        .expect("item");
    let item = text(&item[0], "id").expect("id").to_owned();
    core.store
        .all("UPDATE obj_spaces SET checked_on = '2000-01-01'", &[])
        .await
        .expect("stale");
    core.obj_call(
        &steward,
        "obj_get",
        params(json!({"item": item, "include": ["bogus"]})),
    )
    .await
    .expect_err("the include is refused");
    let checked = core
        .store
        .all("SELECT checked_on FROM obj_spaces", &[])
        .await
        .expect("space");
    assert_ne!(text(&checked[0], "checked_on"), Some("2000-01-01"));
}

#[tokio::test]
async fn a_wake_whose_delivery_cannot_be_written_leaves_no_message_and_fails_as_storage() {
    let (_dir, failing, core) = failing_core().await;
    core.store
        .all(
            "INSERT INTO endpoints (id, handle, kind, harness, created_at, labels) VALUES ('ep_alice', 'alice', 'agent', 'codex', 1, '{}')",
            &[],
        )
        .await
        .expect("agent");
    let request = scp_objectives::engine::ObjRequest {
        actor: "ep_nobody".into(),
        to: "ep_alice".into(),
        kind: "request".into(),
        text: "woken".into(),
        thread: "obj:item_1".into(),
        via: None,
        obj: None,
        strict: false,
        chat: false,
    };
    failing.arm(Some("INSERT INTO deliveries"));
    let core = &core;
    let request = &request;
    crate::store::transaction(core.store.clone(), async {
        let error = core
            .obj_request(request, &core.obj.outbox)
            .await
            .expect_err("the delivery fails");
        assert!(scp_objectives::engine::sql::is_storage(
            &super::host::relay(error)
        ));
        Ok::<_, RpcError>(())
    })
    .await
    .expect("the outer change goes on");
    failing.arm(None);
    let messages = core
        .store
        .all(
            "SELECT COUNT(*) AS n FROM messages WHERE thread = 'obj:item_1'",
            &[],
        )
        .await
        .expect("messages");
    assert_eq!(integer(&messages[0], "n"), Some(0));
    assert!(super::locked(&core.obj.outbox).deliveries.is_empty());
}

#[test]
fn a_refusal_keeps_its_code_and_retry_after_across_the_host_boundary() {
    let mut refused = RpcError::new(scp_core::protocol::ErrorCode::RateLimited, "slow down");
    if let Some(data) = refused.data.as_mut() {
        data.extra.insert("retry_after".into(), json!(7));
    }
    let relayed = super::host::relay(refused);
    assert_eq!(relayed.code, scp_core::protocol::ErrorCode::RateLimited);
    assert_eq!(relayed.retry_after_s, Some(7));
    assert!(!scp_objectives::engine::sql::is_storage(&relayed));
}

#[tokio::test]
async fn a_provider_message_whose_recipient_lookup_fails_is_not_acknowledged() {
    let (_dir, failing, core) = failing_core().await;
    let message: scp_objectives::provider::ObjProviderMessage = serde_json::from_value(
        json!({"to": "alice", "kind": "message", "text": "hi", "thread": "t"}),
    )
    .expect("message");
    assert_eq!(core.obj_provider_message(&message).await.ok(), Some(false));
    failing.arm(Some("SELECT * FROM endpoints WHERE handle"));
    assert!(core.obj_provider_message(&message).await.is_err());
}

#[tokio::test]
async fn a_provider_watch_syncs_principals_first_and_names_its_spaces_as_the_engine_does() {
    let (_dir, core) = core().await;
    let shared = Arc::new(tokio::sync::Mutex::new(core));
    let provider = fake();
    let external = super::external::External::new(provider.clone(), None);
    let actor = crate::authority::Actor::Human { tty: true };
    let (_, watching) = super::calls::provider_watch(&shared, &external, Some(&actor), None)
        .await
        .expect("watch");
    assert_eq!(watching, ["local/alpha"]);
    assert_eq!(provider.syncs.load(std::sync::atomic::Ordering::SeqCst), 1);
    let refused =
        super::calls::provider_watch(&shared, &external, Some(&actor), Some(&json!("alpha")))
            .await
            .expect_err("spaces is a list");
    assert_eq!(
        super::code_of(&refused),
        scp_core::protocol::ErrorCode::InvalidParams
    );
}

#[tokio::test]
async fn a_held_wait_polls_as_the_live_endpoint_and_stops_once_it_is_retired() {
    let (_dir, mut core) = core().await;
    core.store
        .all(
            "INSERT INTO endpoints (id, handle, kind, harness, created_at, labels) VALUES ('ep_alice', 'alice', 'agent', 'codex', 1, '{}')",
            &[],
        )
        .await
        .expect("agent");
    let conn = core.state.connect();
    if let Some(connection) = core.state.connections.get_mut(&conn) {
        connection.endpoint = Some("ep_alice".into());
    }
    let caller = core.obj_live_caller(conn).await.expect("caller");
    assert_eq!(caller.principal, "ep_alice");
    core.store
        .all(
            "UPDATE endpoints SET handle = ? WHERE id = 'ep_alice'",
            &[SqlValue::Text(format!("{}alice", crate::world::GONE))],
        )
        .await
        .expect("retire");
    assert!(core.obj_live_caller(conn).await.is_err());
    core.state.connections.remove(&conn);
    assert!(core.obj_live_caller(conn).await.is_err());
}

#[tokio::test]
async fn a_rejected_provider_call_leaves_the_queued_store_of_its_key_current_while_it_runs() {
    let (_dir, core) = core().await;
    let human = core.human_id().await.expect("human").expect("human id");
    let generation = core.obj_idem_gen(&human, "k", true).await.expect("gen");
    let shared = Arc::new(tokio::sync::Mutex::new(core));
    let provider = fake();
    let queued = json!({"caller": human, "key": "k", "gen": generation});
    *super::locked(&provider.probe) = Some((Arc::downgrade(&shared), queued.clone()));
    let external = Arc::new(super::external::External::new(provider.clone(), None));
    let asked = params(json!({"item": "ALP-1", "question": "q", "client_id": "k"}));
    let refused = super::calls::provider_call(
        &shared,
        0,
        external,
        Some(crate::authority::Actor::Human { tty: true }),
        "obj_ask",
        &asked,
        asked.clone(),
        0.0,
    )
    .await;
    assert!(refused.is_err());
    assert_eq!(*super::locked(&provider.current), Some(true));
    assert!(
        shared
            .lock()
            .await
            .obj_idem_current("obj_idem_store", &queued)
            .await
            .expect("current")
    );
}

#[tokio::test]
async fn a_reply_inside_a_change_tells_the_provider_its_answer_only_once_the_change_commits() {
    let (_dir, mut core) = core().await;
    let provider = fake();
    core.obj.external = Some(Arc::new(super::external::External::new(
        provider.clone(),
        None,
    )));
    let shared = Arc::new(tokio::sync::Mutex::new(core));
    let _ = shared.lock().await.obj.shared.set(Arc::downgrade(&shared));
    let answered = || provider.answered.load(std::sync::atomic::Ordering::SeqCst);
    {
        let core = shared.lock().await;
        let core = &*core;
        let rolled_back = crate::store::transaction(core.store.clone(), async {
            core.obj_answered("msg_1", "ep_h", "yes").await?;
            Err::<(), _>(RpcError::internal())
        })
        .await;
        assert!(rolled_back.is_err());
    }
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    assert_eq!(answered(), 0);
    {
        let core = shared.lock().await;
        let core = &*core;
        crate::store::transaction(core.store.clone(), async {
            core.obj_answered("msg_1", "ep_h", "yes").await?;
            Ok::<_, RpcError>(())
        })
        .await
        .expect("committed");
        assert_eq!(answered(), 0);
    }
    for _ in 0..50 {
        if answered() == 1 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert_eq!(answered(), 1);
}
