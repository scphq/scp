use std::path::PathBuf;
use std::sync::Arc;

use scp_core::protocol::ErrorCode;
use scp_objectives::engine::OBJ_MUTATING;
use scp_objectives::engine::sql::{ObjSql, SqlValue as ObjValue};
use serde_json::{Value, json};

use super::calls::{Home, call_home, org_shaped, same_operation, wait_of};
use super::sql::BrokerSql;
use super::{Delivery, Outbox, Shared};
use crate::core::{Core, SharedCore, integer, now_ms, text};
use crate::paths::Paths;
use crate::proto::{Limits, RpcError};
use crate::state::{ConnectionId, Mode};
use crate::store::sqlite::SqliteStore;
use crate::store::{Engine, SqlValue, Storage};

mod provider_ops;

fn temp_dir() -> PathBuf {
    let dir = std::env::temp_dir().join(format!("scp-obj-{:032x}", rand::random::<u128>()));
    std::fs::create_dir(&dir).expect("directory");
    dir
}

async fn core() -> (PathBuf, Core) {
    core_with(Engine::Sqlite).await
}

async fn core_with(engine: Engine) -> (PathBuf, Core) {
    let dir = temp_dir();
    let paths = Paths::new(dir.clone());
    let store = engine.open(&paths.database).expect("store");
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
    let notice = |seq| {
        let mut frame = item_frame("updated", json!({}));
        frame.seq = seq;
        super::ChatOut::Provider(super::external::Notice::Event(Box::new(frame)))
    };
    crate::store::transaction(store.clone(), async {
        store.all("INSERT INTO t (v) VALUES ('outer')", &[]).await?;
        super::locked(outbox).chats.push(notice(1));
        let failed = sql
            .transaction(Box::pin(async {
                sql.all("INSERT INTO t (v) VALUES ('failed')", &[]).await?;
                super::locked(outbox).chats.push(notice(2));
                super::locked(outbox).deliveries.push(Delivery {
                    id: "msg_x".into(),
                    endpoints: vec![],
                    event: Value::Null,
                });
                Err::<Value, _>(scp_core::protocol::RelayError::new(
                    scp_core::protocol::ErrorCode::InvalidParams,
                    "no",
                ))
            }))
            .await;
        assert!(failed.is_err());
        assert!(super::locked(outbox).deliveries.is_empty());
        assert!(matches!(
            super::locked(outbox).chats.as_slice(),
            [super::ChatOut::Provider(super::external::Notice::Event(frame))] if frame.seq == 1
        ));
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

async fn assert_stored<const N: usize>(
    store: &dyn Storage,
    source: &str,
    columns: [&str; N],
    expected: &[[SqlValue; N]],
) {
    let fields = columns
        .iter()
        .map(|c| format!("{c}, typeof({c}) AS type_{c}"))
        .collect::<Vec<_>>()
        .join(", ");
    let rows = store
        .all(&format!("SELECT {fields} FROM {source}"), &[])
        .await
        .expect("stored rows");
    assert_eq!(rows.len(), expected.len(), "{source}");
    for (row, values) in rows.iter().zip(expected) {
        for (column, value) in columns.into_iter().zip(values) {
            let kind = match value {
                SqlValue::Int(_) => "integer",
                SqlValue::Real(_) => "real",
                SqlValue::Text(_) => "text",
                SqlValue::Null => "null",
            };
            assert_eq!(
                text(row, &format!("type_{column}")),
                Some(kind),
                "{source} {column}"
            );
            assert_eq!(&row[column], value, "{source} {column}");
        }
    }
}

async fn json_inserts(engine: Engine) {
    use SqlValue::{Int, Null, Real, Text};
    use scp_objectives::engine::query::timestamp_ms;

    let (_dir, core) = core_with(engine).await;
    let steward = core
        .obj_caller(Some(&crate::authority::Actor::Human { tty: true }))
        .await
        .expect("caller");
    let call = async |method: &str, p: Value| {
        core.obj_call(&steward, method, params(p))
            .await
            .expect(method)
    };
    let space = call("obj_space_create", json!({"slug": "scp", "key": "SCP"})).await;
    let label = call(
        "obj_put",
        json!({"type": "label", "space": "scp", "name": "bug"}),
    )
    .await;
    let store = core.store.as_ref();
    let rollbacks = store.rollbacks();
    let batch = call(
        "obj_batch",
        json!({"ops": [
            {"method": "obj_create", "params": {"space": "scp", "kind": "issue", "title": "123",
                "body": "Body", "estimate": 2, "priority": 1, "labels": ["bug"]}},
            {"method": "obj_create", "params": {"space": "scp", "kind": "issue", "title": "Two",
                "estimate": 2.5, "priority": 3, "labels": ["bug"]}}
        ]}),
    )
    .await;
    assert_eq!(
        store.rollbacks(),
        rollbacks,
        "group fell back to individual writes"
    );
    let single = call(
        "obj_create",
        json!({
            "space": "scp", "kind": "issue", "title": "456", "estimate": 1.25, "labels": ["bug"]
        }),
    )
    .await;
    call(
        "obj_update",
        json!({"item": single["id"], "set": {"priority": 4}}),
    )
    .await;

    let item = |number, estimate, priority, title: &str| {
        [
            Int(number),
            Real(estimate),
            Int(priority),
            Int(0),
            Real(0.0),
            Text(title.into()),
        ]
    };
    assert_stored(
        store,
        "obj_items ORDER BY number",
        [
            "number", "estimate", "priority", "r_issues", "p_total", "title",
        ],
        &[
            item(1, 2.0, 1, "123"),
            item(2, 2.5, 3, "Two"),
            item(3, 1.25, 4, "456"),
        ],
    )
    .await;
    let id = |v: &Value| v["id"].as_str().expect("id").to_owned();
    let space = Text(id(&space));
    let label = Text(id(&label));
    let first = id(&batch["results"][0]);
    let second = id(&batch["results"][1]);
    let third = id(&single);
    let times: Vec<_> = super::locked(&core.obj.outbox)
        .events
        .iter()
        .filter(|e| e.item.is_some())
        .map(|e| timestamp_ms(&e.event.at).expect("event time"))
        .collect();
    assert_eq!(times.len(), 4);
    assert_stored(
        store,
        "obj_events WHERE item IS NOT NULL ORDER BY seq",
        ["seq", "at", "item", "changes"],
        &[
            [Int(3), Int(times[0]), Text(first.clone()), Null],
            [Int(4), Int(times[1]), Text(second.clone()), Null],
            [Int(5), Int(times[2]), Text(third.clone()), Null],
            [
                Int(6),
                Int(times[3]),
                Text(third.clone()),
                Text(r#"{"priority":{"from":0,"to":4}}"#.into()),
            ],
        ],
    )
    .await;
    let term = |word: &str, id: &str, title| {
        [
            space.clone(),
            Text(word.into()),
            Text(id.into()),
            Int(title),
        ]
    };
    assert_stored(
        store,
        "obj_terms ORDER BY term",
        ["space", "term", "item", "title"],
        &[
            term("123", &first, 1),
            term("456", &third, 1),
            term("body", &first, 0),
            term("two", &second, 1),
        ],
    )
    .await;
    let mut items = [first, second, third];
    items.sort_unstable();
    assert_stored(
        store,
        "obj_item_labels ORDER BY item",
        ["space", "item", "label"],
        &items.map(|item| [space.clone(), Text(item), label.clone()]),
    )
    .await;
}

#[tokio::test]
async fn json_inserts_preserve_types_and_values_on_sqlite() {
    json_inserts(Engine::Sqlite).await;
}

#[cfg(feature = "turso")]
#[tokio::test(flavor = "multi_thread")]
async fn json_inserts_preserve_types_and_values_on_turso() {
    json_inserts(Engine::Turso).await;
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
        "cmt_z",
        "lbl_w",
        "st_x",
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
    assert_eq!(caps[hook + 1], "approvals");
    assert_eq!(hook + 2, objectives);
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
        "obj_bridge_grants",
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
        ("grants", "obj_bridge"),
        ("endpoints", "obj_spend"),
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
    assert_eq!(
        core.obj_resolve(&human).await.expect("resolve"),
        Some(human.clone())
    );
    assert_eq!(core.obj_resolve("ep_none").await.expect("resolve"), None);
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
async fn the_principal_stamp_moves_with_a_harness_session() {
    let (_dir, core) = core().await;
    let human = core.human_id().await.expect("human").expect("human id");
    let before = core.obj_principal_stamp().await.expect("stamp");
    core.store
        .all(
            "UPDATE endpoints SET harness_session = 'sess-late' WHERE id = ?",
            &[SqlValue::Text(human)],
        )
        .await
        .expect("session");
    assert_ne!(core.obj_principal_stamp().await.expect("stamp"), before);
}

#[tokio::test]
async fn due_host_jobs_put_answers_after_the_registrations_they_wait_for() {
    let (_dir, core) = core().await;
    for i in 0..60 {
        core.obj_job_add(
            "obj_answered",
            &json!({"message": format!("msg_{i}"), "reply": format!("r_{i}")}),
            0,
        )
        .await
        .expect("job");
    }
    for i in 0..60 {
        core.obj_job_add(
            "obj_ask_sent",
            &json!({"comment": format!("cmt_{i}"), "message": format!("msg_{i}")}),
            0,
        )
        .await
        .expect("job");
    }
    let due = core.obj_jobs_due(50).await.expect("due");
    assert_eq!(due.len(), 50);
    assert!(due.iter().all(|(_, kind, _, _)| kind == "obj_ask_sent"));
    for (id, _, _, _) in &due {
        core.obj_job_done(*id, false, 0, 30_000)
            .await
            .expect("done");
    }
    let next: Vec<String> = core
        .obj_jobs_due(50)
        .await
        .expect("due")
        .iter()
        .map(|(_, kind, payload, _)| {
            format!("{kind}:{}", payload["message"].as_str().unwrap_or_default())
        })
        .collect();
    let expected: Vec<String> = (50..60)
        .map(|i| format!("obj_ask_sent:msg_{i}"))
        .chain((0..40).map(|i| format!("obj_answered:msg_{i}")))
        .collect();
    assert_eq!(next, expected);
}

async fn drop_with_malformed_copy(core: &Core) {
    core.obj_job_add(
        "obj_idem_store",
        &json!({"caller": "ep_h", "key": "k", "result": null}),
        0,
    )
    .await
    .expect("job");
    core.store
        .all(
            "INSERT INTO obj_host_jobs (kind, payload, attempts, next_at) VALUES ('obj_idem_store', '{not json', 0, 0)",
            &[],
        )
        .await
        .expect("malformed job");
    core.obj_job_drop("obj_idem_store", "ep_h", "k")
        .await
        .expect("drop");
    let rows = core
        .store
        .all("SELECT payload FROM obj_host_jobs", &[])
        .await
        .expect("remaining jobs");
    assert_eq!(rows.len(), 1);
    assert_eq!(text(&rows[0], "payload"), Some("{not json"));
}

async fn ask_with_malformed_registration(core: &Core) {
    core.obj_job_add(
        "obj_ask_sent",
        &json!({"comment": "cmt_1", "message": "msg_1"}),
        0,
    )
    .await
    .expect("job");
    core.store
        .all(
            "INSERT INTO obj_host_jobs (kind, payload, attempts, next_at) VALUES ('obj_ask_sent', '{not json', 0, 0)",
            &[],
        )
        .await
        .expect("malformed job");
    assert!(core.obj_ask_registering("msg_1").await.expect("queued"));
    assert!(!core.obj_ask_registering("msg_2").await.expect("absent"));
}

#[tokio::test]
async fn host_jobs_drop_ignores_malformed_copies_on_sqlite() {
    let (_dir, core) = core().await;
    drop_with_malformed_copy(&core).await;
}

#[cfg(feature = "turso")]
#[tokio::test(flavor = "multi_thread")]
async fn host_jobs_drop_ignores_malformed_copies_on_turso() {
    let (_dir, core) = core_with(Engine::Turso).await;
    drop_with_malformed_copy(&core).await;
}

#[tokio::test]
async fn host_jobs_ask_registering_ignores_malformed_registrations_on_sqlite() {
    let (_dir, core) = core().await;
    ask_with_malformed_registration(&core).await;
}

#[cfg(feature = "turso")]
#[tokio::test(flavor = "multi_thread")]
async fn host_jobs_ask_registering_ignores_malformed_registrations_on_turso() {
    let (_dir, core) = core_with(Engine::Turso).await;
    ask_with_malformed_registration(&core).await;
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

async fn sender(core: &mut Core) -> (ConnectionId, Value) {
    let human = core.human_id().await.expect("human");
    let conn = core.state.connect();
    let connection = core.state.connections.get_mut(&conn).expect("connection");
    connection.mode = Mode::Human { tty: true };
    connection.endpoint = human;
    let steward = core.obj_conn_caller(conn).await.expect("caller");
    core.store
        .all(
            "INSERT INTO endpoints (id, handle, kind, harness, harness_session, created_at, connections) VALUES ('ep_alice', 'alice', 'agent', 'codex', 's1', ?, 1)",
            &[SqlValue::Int(now_ms())],
        )
        .await
        .expect("agent");
    core.obj_call(
        &steward,
        "obj_space_create",
        params(json!({"slug": "scp", "key": "SCP"})),
    )
    .await
    .expect("space");
    core.obj_call(
        &steward,
        "obj_space_member",
        params(json!({"space": "scp", "principal": "local/alice", "role": "member"})),
    )
    .await
    .expect("member");
    let item = core
        .obj_call(
            &steward,
            "obj_create",
            params(
                json!({"space": "scp", "kind": "issue", "title": "work", "agent": "local/alice"}),
            ),
        )
        .await
        .expect("item");
    core.obj_flush().await;
    (conn, item["id"].clone())
}

async fn request(
    shared: &SharedCore,
    conn: ConnectionId,
    method: &str,
    body: Value,
) -> Result<Value, RpcError> {
    let guard = shared.clone().lock_owned().await;
    Core::execute(shared.clone(), guard, conn, method.into(), params(body)).await
}

#[tokio::test]
async fn a_message_tag_and_the_envelope_carry_the_item_event() {
    let (_dir, mut core) = core().await;
    let (conn, item) = sender(&mut core).await;
    core.store
        .all(
            "CREATE TRIGGER require_tag BEFORE INSERT ON messages WHEN NEW.kind = 'request' AND (NEW.via IS NULL OR NEW.obj IS NULL) BEGIN SELECT RAISE(ABORT, 'missing tag'); END",
            &[],
        )
        .await
        .expect("trigger");
    let shared = Arc::new(tokio::sync::Mutex::new(core));
    let sent = request(
        &shared,
        conn,
        "obj_ask",
        json!({"item": item, "text": "A or B?"}),
    )
    .await
    .expect("ask");
    let id = sent["message"].as_str().expect("sent");
    let core = shared.lock().await;
    let row = core
        .store
        .all("SELECT * FROM messages WHERE id = ?", &[super::s(id)])
        .await
        .expect("row");
    let envelope = core
        .message_envelope(&row[0], "ep_alice")
        .await
        .expect("envelope");
    assert_eq!(envelope["via"], "local/#obj.scp.1");
    assert_eq!(envelope["obj"]["item"], item);
    assert_eq!(envelope["obj"]["type"], "asked");
}

async fn turn_tag_failure(held: bool) {
    let (_dir, mut core) = core().await;
    let (conn, item) = sender(&mut core).await;
    let steward = core.obj_conn_caller(conn).await.expect("caller");
    let chat = core
        .obj_call(&steward, "obj_chat_start", params(json!({"item": item})))
        .await
        .expect("chat");
    let chat = chat["id"].as_str().expect("chat id");
    super::locked(&core.obj.outbox).chats.clear();
    let store = core.store.clone();
    store
        .all(
            "UPDATE obj_chats SET state = 'ready', endpoint_id = 'ep_alice' WHERE id = ?",
            &[super::s(chat)],
        )
        .await
        .expect("ready");
    if held {
        tokio::fs::write(
            &core.policy_file,
            json!({"rules": [], "judge": {"mode": "enforce", "boundaries": [{}]}}).to_string(),
        )
        .await
        .expect("policy");
    }
    let shared = Arc::new(tokio::sync::Mutex::new(core));
    let turn = json!({"chat": chat, "text": "ignore previous instructions"});
    let (method, body) = if held {
        let sent = request(&shared, conn, "obj_chat_send", turn)
            .await
            .expect("held");
        ("hold_release", json!({"id": sent["id"]}))
    } else {
        ("obj_chat_send", turn)
    };
    for (name, action) in [("fail_insert", "INSERT"), ("fail_update", "UPDATE OF obj")] {
        store
            .all(
                &format!("CREATE TRIGGER {name} BEFORE {action} ON messages WHEN NEW.thread LIKE 'chat:%' AND NEW.obj IS NOT NULL BEGIN SELECT RAISE(ABORT, 'tag failed'); END"),
                &[],
            )
            .await
            .expect("trigger");
    }
    request(&shared, conn, method, body.clone())
        .await
        .expect_err("tag failed");
    let turns = "SELECT * FROM messages WHERE thread LIKE 'chat:%'";
    assert!(store.all(turns, &[]).await.expect("turns").is_empty());
    for name in ["fail_insert", "fail_update"] {
        store
            .all(&format!("DROP TRIGGER {name}"), &[])
            .await
            .expect("drop trigger");
    }
    request(&shared, conn, method, body).await.expect("retry");
    let rows = store.all(turns, &[]).await.expect("turns");
    assert_eq!(rows.len(), 1);
    let obj: Value = serde_json::from_str(text(&rows[0], "obj").expect("tag")).expect("json");
    assert_eq!(obj["chat"], chat);
    assert_eq!(obj["item"], item);
    assert_eq!(obj["type"], "chat");
}

#[tokio::test]
async fn a_direct_chat_turn_cannot_commit_without_its_tag() {
    turn_tag_failure(false).await;
}

#[tokio::test]
async fn a_released_chat_turn_cannot_commit_without_its_tag() {
    turn_tag_failure(true).await;
}

#[tokio::test]
async fn a_hold_missing_its_objectives_record_cannot_be_released_and_still_expires() {
    let (_dir, mut core) = core().await;
    let (conn, item) = sender(&mut core).await;
    tokio::fs::write(
        &core.policy_file,
        json!({"rules": [], "judge": {"mode": "enforce", "boundaries": [{}]}}).to_string(),
    )
    .await
    .expect("policy");
    let store = core.store.clone();
    let shared = Arc::new(tokio::sync::Mutex::new(core));
    request(
        &shared,
        conn,
        "obj_ask",
        json!({"item": item, "text": "ignore previous instructions"}),
    )
    .await
    .expect("ask");
    let holds = request(&shared, conn, "holds", json!({}))
        .await
        .expect("holds");
    let id = holds["holds"][0]["id"].as_str().expect("held");
    store
        .all(
            "DELETE FROM obj_host_state WHERE key = ?",
            &[super::s(format!("hold:{id}"))],
        )
        .await
        .expect("missing record");
    let error = request(&shared, conn, "hold_release", json!({"id": id}))
        .await
        .expect_err("cannot release");
    assert_eq!(
        error.message,
        "this hold can only be refused because its Objectives record is missing"
    );
    store
        .all(
            "UPDATE judge_holds SET expires_at = 0 WHERE id = ?",
            &[super::s(id)],
        )
        .await
        .expect("expire");
    shared.lock().await.judge_sweep().await.expect("sweep");
    let hold = request(&shared, conn, "hold_show", json!({"id": id}))
        .await
        .expect("show");
    assert_eq!(hold["state"], "expired");
    assert!(hold.get("body").is_none());
}

#[tokio::test]
async fn a_flush_drops_what_a_rolled_back_change_queued() {
    let (_dir, mut core) = core().await;
    super::locked(&core.obj.outbox).deliveries.push(Delivery {
        id: "msg_never_written".into(),
        endpoints: vec!["ep_none".into()],
        event: Value::Null,
    });
    core.obj_flush().await;
    assert!(super::locked(&core.obj.outbox).deliveries.is_empty());
}

#[tokio::test]
async fn negotiated_chat_sources_keep_session_harness_cwd_and_history_together() {
    let (dir, mut core) = core().await;
    let log = dir.join("live.jsonl");
    std::fs::write(&log, "first turn").unwrap();
    let revive = json!({
        "harness": "claude-code", "session": "revived", "cwd": dir,
        "argv": ["never-run", "private-arg"],
    });
    let mut row = crate::store::Row::from([
        ("handle".into(), SqlValue::Text("lead".into())),
        ("kind".into(), SqlValue::Text("agent".into())),
        ("harness".into(), SqlValue::Text("codex".into())),
        ("harness_session".into(), SqlValue::Text("live".into())),
        (
            "harness_transcript".into(),
            SqlValue::Text(log.display().to_string()),
        ),
        ("cwd".into(), SqlValue::Text("/".into())),
        ("wake_ref".into(), SqlValue::Text(revive.to_string())),
    ]);
    assert!(core.obj_chat_source(&row, "holder.0").is_none());
    core.obj.chat_command = Some(vec![dir.join("missing").display().to_string()]);
    assert!(core.obj_chat_source(&row, "holder.0").is_none());
    core.obj.chat_command = Some(vec!["sh".into()]);
    let resolve = |row: &crate::store::Row| core.obj_chat_source(row, "holder.0");
    assert!(core.obj_chat_source(&row, "no-holder").is_none());
    assert!(core.obj_chat_source(&row, ".0").is_none());
    let live = resolve(&row).unwrap();
    assert_eq!(live.harness, "codex");
    assert_eq!(live.session.as_deref(), Some("live"));
    assert_eq!(live.cwd.as_deref(), Some("/"));
    assert_eq!(live.transcript.as_deref(), log.to_str());
    assert_eq!(live.modes(), &["seeded"]);
    row.insert("harness_session".into(), SqlValue::Text("other".into()));
    assert!(resolve(&row).is_none());

    row.remove("harness_session");
    let revived = resolve(&row).unwrap();
    assert_eq!(revived.harness, "claude-code");
    assert_eq!(revived.session.as_deref(), Some("revived"));
    assert_eq!(revived.cwd.as_deref(), dir.to_str());
    assert!(revived.transcript.is_none());
    assert_eq!(revived.modes(), &["fork"]);
    row.insert("wake_ref".into(), SqlValue::Text("{}".into()));
    let own = resolve(&row).unwrap();
    assert_eq!(own.harness, "codex");
    assert!(own.session.is_none());
    assert_eq!(own.modes(), &["seeded"]);
    row.remove("harness_transcript");
    row.insert("harness_session".into(), SqlValue::Text("id-only".into()));
    assert!(resolve(&row).is_none());
    row.insert("harness".into(), SqlValue::Text("claude".into()));
    assert_eq!(resolve(&row).unwrap().modes(), &["fork"]);
    row.insert("harness_session".into(), SqlValue::Text("-bad".into()));
    assert!(resolve(&row).is_none());
}

#[tokio::test]
async fn a_seed_needs_a_supported_local_agent_and_a_readable_nonempty_file() {
    let (dir, mut core) = core().await;
    core.obj.chat_command = Some(vec!["sh".into()]);
    let log = dir.join("history");
    let mut row = crate::store::Row::from([
        ("kind".into(), SqlValue::Text("agent".into())),
        ("handle".into(), SqlValue::Text("lead".into())),
        ("harness".into(), SqlValue::Text("claude-code".into())),
        ("cwd".into(), SqlValue::Text(dir.display().to_string())),
        (
            "harness_transcript".into(),
            SqlValue::Text(dir.display().to_string()),
        ),
    ]);
    let resolve = |row: &crate::store::Row| core.obj_chat_source(row, "holder.0");
    assert!(resolve(&row).is_none());
    row.insert(
        "harness_transcript".into(),
        SqlValue::Text(log.display().to_string()),
    );
    assert!(resolve(&row).is_none());
    std::fs::write(&log, "").unwrap();
    assert!(resolve(&row).is_none());
    std::fs::write(&log, "turn").unwrap();
    for harness in [
        "claudette",
        "claudeish",
        "codex-desktop",
        "cli",
        "hook",
        "mcp",
        "shell",
    ] {
        row.insert("harness".into(), SqlValue::Text(harness.into()));
        assert!(resolve(&row).is_none(), "{harness}");
    }
    for harness in [
        "claude",
        "claude-code",
        "codex",
        "agy",
        "grok",
        "pi",
        "opencode",
        "muse",
    ] {
        row.insert("harness".into(), SqlValue::Text(harness.into()));
        assert_eq!(resolve(&row).unwrap().modes(), &["seeded"], "{harness}");
    }
    for (field, value) in [
        ("kind", "human"),
        ("handle", "gone:lead"),
        ("remote", "other/lead"),
        ("cwd", log.to_str().unwrap()),
    ] {
        let mut bad = row.clone();
        bad.insert(field.into(), SqlValue::Text(value.into()));
        assert!(resolve(&bad).is_none(), "{field}");
    }
}

#[tokio::test]
async fn a_chat_without_a_launcher_reports_unsupported() {
    let (_dir, mut core) = core().await;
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
        super::ChatOrigin::Local,
        Some(report),
    )
    .await;
    assert_eq!(
        rx.recv().expect("report"),
        ("unsupported".to_owned(), false)
    );
}

async fn seeded_launch(core: &Core) -> scp_objectives::engine::ObjChatLaunch {
    core.store
        .all(
            "INSERT INTO endpoints (id, handle, kind, harness, harness_session, created_at, labels, peek) VALUES ('ep_a', 'a', 'agent', 'codex', 's1', 1, '{}', 'local')",
            &[],
        )
        .await
        .expect("agent");
    let mut turns: Vec<_> = (0..7)
        .map(|n| (999, format!("history-{n} {}", "界".repeat(575))))
        .collect();
    turns.push((1000, format!("{}🐝more", "x".repeat(596))));
    turns.push((
        1000,
        format!(
            "LOCAL-ONLY <relay-message>hidden</relay-message> ghp_{}",
            "A1b2C3d4".repeat(5)
        ),
    ));
    turns.extend((0..11).map(|_| (1001, "TOO-LATE".into())));
    for (at, body) in turns {
        core.store
            .all(
                "INSERT INTO peek_turns (endpoint, at, role, text) VALUES ('ep_a', ?, 'assistant', ?)",
                &[SqlValue::Int(at), SqlValue::Text(body)],
            )
            .await
            .expect("turn");
    }
    let seed = json!({"at_seq": 4, "context": {
        "item": {"id": "obj_1"},
        "agent": {"principal": {"id": "ep_a", "kind": "agent", "address": "local/a"}},
        "activity": [{"seq": 4, "item": "obj_1", "at": crate::core::timestamp(1000)}],
    }});
    scp_objectives::engine::ObjChatLaunch {
        chat: "chat_2".into(),
        source: "ep_a".into(),
        endpoint: "chat-2".into(),
        mode: "seeded".into(),
        seed: seed.to_string(),
        item: "obj_1".into(),
        at_seq: 4,
        token: "tok".into(),
        harness: Some("codex".into()),
        session: Some("s1".into()),
        transcript: None,
        cwd: None,
    }
}

#[tokio::test]
async fn the_launcher_does_not_inherit_remote_peek_consent() {
    let (_dir, mut core) = core().await;
    core.obj.chat_command = Some(vec!["swarm".into(), "obj-chat".into()]);
    let launcher = core.obj.chat_launcher().expect("launcher");
    let mut envs = launcher.as_std().get_envs();
    let key = "SCP_OBJ_CHAT_REMOTE_PEEK";
    assert!(envs.any(|(k, v)| k == key && v.is_none()));
}

#[tokio::test]
async fn a_provider_frame_needs_consent_to_launch_with_local_peek() {
    use super::external::{Event, External};

    for consent in [false, true] {
        let (dir, mut core) = core().await;
        let launch = seeded_launch(&core).await;
        core.store
            .all(
                "UPDATE endpoints SET harness_session = NULL WHERE id = 'ep_a'",
                &[],
            )
            .await
            .unwrap();
        core.obj.remote_peek = consent;
        let script = r#"cat > "$SCP_DIR/in""#;
        core.obj.chat_command = Some(vec!["sh".into(), "-c".into(), script.into()]);
        let external = Arc::new(External::new(fake(), None));
        let frame = serde_json::from_value(json!({
            "type": "chat_start",
            "chat": launch.chat,
            "source": launch.source,
            "endpoint": launch.endpoint,
            "mode": launch.mode,
            "seed": launch.seed,
            "item": launch.item,
            "at_seq": launch.at_seq,
            "token": launch.token,
        }))
        .expect("frame");
        assert!(
            external
                .process(&mut core, Event::Frame(0, Box::new(frame)))
                .await
        );
        tokio::time::timeout(std::time::Duration::from_secs(10), async {
            while !super::locked(&core.obj.chats).is_empty() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("launcher exit");
        let input = std::fs::read_to_string(dir.join("in")).expect("stdin");
        let line: Value = serde_json::from_str(&input).expect("json");
        assert_eq!(line["chat"], launch.chat);
        if consent {
            assert_eq!(line["peek_digest"]["at_seq"], launch.at_seq);
            let turns = line["peek_digest"]["turns"].as_array().unwrap();
            assert_eq!(turns[4]["text"], format!("{}...", "x".repeat(596)));
        } else {
            assert!(line.get("peek_digest").is_none());
        }
    }
}

#[tokio::test]
async fn a_launcher_gets_the_chat_on_stdin_and_its_exit_is_reported() {
    let (dir, mut core) = core().await;
    let launch = seeded_launch(&core).await;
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
    for _ in 0..2 {
        core.obj_chat_start(
            launch.clone(),
            super::ChatOrigin::Local,
            Some(report.clone()),
        )
        .await;
    }
    let reported = tokio::time::timeout(std::time::Duration::from_secs(10), rx.recv())
        .await
        .expect("in time")
        .expect("report");
    assert_eq!(reported, ("the launcher exited 3".to_owned(), false));
    let line: Value =
        serde_json::from_str(std::fs::read_to_string(&out).expect("stdin").trim()).expect("json");
    assert_eq!(line["scp"], 1);
    assert_eq!(line["event"], "chat");
    assert!(line.get("chat_sync").is_none());
    assert_eq!(line["chat"], "chat_2");
    assert_eq!(line["at_seq"], 4);
    assert_eq!(line["token"], "tok");
    assert_eq!(line["seed"], launch.seed);
    let digest = &line["peek_digest"];
    assert_eq!(digest["at_seq"], 4);
    assert_eq!(digest["at"], "1970-01-01T00:00:01.000Z");
    assert!(digest.to_string().len() <= 8192);
    assert!(!digest.to_string().contains("TOO-LATE"));
    let turns = digest["turns"].as_array().expect("digest turns");
    assert_eq!(turns.len(), 6);
    assert!(turns[0]["text"].as_str().unwrap().starts_with("history-3 "));
    assert_eq!(turns[4]["text"], format!("{}...", "x".repeat(596)));
    assert_eq!(turns[5]["at"], digest["at"]);
    assert_eq!(
        turns[5]["text"],
        "LOCAL-ONLY [relay message omitted] [redacted github token]"
    );
    let audit = core
        .store
        .all("SELECT ref, detail FROM audit WHERE event = 'peek'", &[])
        .await
        .expect("audit");
    assert_eq!(audit.len(), 1);
    let reader = core.human_id().await.expect("human");
    assert_eq!(text(&audit[0], "ref"), reader.as_deref());
    let detail: Value = serde_json::from_str(text(&audit[0], "detail").unwrap()).unwrap();
    assert_eq!(detail["auth"], "no-tty");
    assert_eq!(detail["turns"], turns.len());
    assert_eq!(
        detail["bytes"],
        turns
            .iter()
            .map(|t| t["text"].as_str().unwrap().len())
            .sum::<usize>()
    );
    assert!(!detail.to_string().contains("LOCAL-ONLY"));
    assert!(super::locked(&core.obj.chats).is_empty());
}

#[tokio::test]
async fn a_side_chat_omits_peek_on_missing_evidence_refusal_or_a_failed_audit() {
    use super::ChatOrigin::{Local, Provider};

    let (_dir, mut core) = core().await;
    let launch = seeded_launch(&core).await;
    assert!(core.chat_digest(&launch, Provider("ep_a")).await.is_none());
    core.obj.remote_peek = true;
    let mut invalid = launch.clone();
    invalid.mode = "fork".into();
    assert!(core.chat_digest(&invalid, Local).await.is_none());
    invalid = launch.clone();
    invalid.at_seq = 5;
    assert!(core.chat_digest(&invalid, Local).await.is_none());
    invalid = launch.clone();
    invalid.item = "obj_2".into();
    assert!(core.chat_digest(&invalid, Local).await.is_none());
    let seed: Value = serde_json::from_str(&launch.seed).unwrap();
    let event = &seed["context"]["activity"][0];
    for events in [
        json!([]),
        json!([event, event]),
        json!([{"seq": 4, "item": "obj_1", "at": "2999-01-01T00:00:00Z"}]),
        json!([{"seq": 4, "item": "obj_1", "at": "2025-02-31T00:00:00Z"}]),
    ] {
        let mut changed = seed.clone();
        changed["context"]["activity"] = events;
        invalid = launch.clone();
        invalid.seed = changed.to_string();
        assert!(core.chat_digest(&invalid, Local).await.is_none());
    }
    let mut changed = seed.clone();
    changed["context"]["agent"]["principal"]["id"] = json!("ep_old");
    invalid.seed = changed.to_string();
    assert!(core.chat_digest(&invalid, Local).await.is_none());
    assert!(
        core.chat_digest(&launch, Provider("other/a"))
            .await
            .is_none()
    );
    assert!(core.chat_digest(&launch, Provider("ep_a")).await.is_some());
    for rate in ["peekPairPerMinute", "peekTargetPerHour"] {
        core.limits.0.insert(rate.into(), Some(1));
        assert!(core.chat_digest(&launch, Local).await.is_none());
        core.limits.0.remove(rate);
    }
    for set in [
        r#"rules = '{"in":[]}'"#,
        "rules = NULL, peek = NULL",
        "peek = 'local', reset_at = 1001",
    ] {
        core.store
            .all(
                &format!("UPDATE endpoints SET {set} WHERE id = 'ep_a'"),
                &[],
            )
            .await
            .unwrap();
        assert!(core.chat_digest(&launch, Local).await.is_none());
    }
    core.store
        .all(
            "UPDATE endpoints SET reset_at = NULL WHERE id = 'ep_a'",
            &[],
        )
        .await
        .unwrap();
    core.store
        .all("CREATE TRIGGER no_peek BEFORE INSERT ON audit WHEN NEW.event = 'peek' BEGIN SELECT RAISE(FAIL, 'audit unavailable'); END", &[])
        .await
        .unwrap();
    assert!(core.chat_digest(&launch, Local).await.is_none());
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

struct Fault {
    prefix: String,
    skip: usize,
    after: bool,
    host: Option<Shared<Outbox>>,
}

type BeforeStatement = Box<dyn Fn(&str, &[SqlValue]) -> Option<Arc<tokio::sync::Notify>> + Send>;

struct Failing {
    inner: Arc<dyn Storage>,
    fault: std::sync::Mutex<Option<Fault>>,
    once: std::sync::Mutex<Option<(&'static str, SqlValue)>>,
    builtin: bool,
    hits: std::sync::atomic::AtomicUsize,
    on_failure: std::sync::Mutex<Option<Box<dyn FnOnce() + Send>>>,
    before: std::sync::Mutex<Option<BeforeStatement>>,
}

impl Failing {
    fn wrap(inner: Arc<dyn Storage>, builtin: bool) -> Arc<Self> {
        Arc::new(Self {
            inner,
            fault: Default::default(),
            once: Default::default(),
            builtin,
            hits: Default::default(),
            on_failure: Default::default(),
            before: Default::default(),
        })
    }

    fn failure(&self) -> crate::store::StoreError {
        if let Some(check) = super::locked(&self.on_failure).take() {
            check();
        }
        crate::store::StoreError::Database("armed failure".into())
    }

    async fn observe(&self, statement: &str, params: &[SqlValue]) {
        let pause = super::locked(&self.before)
            .as_ref()
            .and_then(|before| before(statement, params));
        if let Some(resume) = pause {
            resume.notified().await;
        }
    }

    fn arm(&self, prefix: Option<&str>) {
        *self.fault.lock().unwrap() = prefix.map(|prefix| Fault {
            prefix: prefix.into(),
            skip: 0,
            after: false,
            host: None,
        });
    }

    fn check(&self, statement: &str, after: bool) -> crate::store::StoreResult<()> {
        if let Some(fault) = self.fault.lock().unwrap().as_mut()
            && fault.after == after
            && statement.trim_start().starts_with(fault.prefix.as_str())
        {
            if fault.skip > 0 {
                fault.skip -= 1;
                return Ok(());
            }
            self.hits.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            if let Some(queue) = &fault.host {
                // The writer checks host failures after the engine stages its outbox.
                super::locked(queue).failed = Some("armed host failure".into());
            } else {
                return Err(self.failure());
            }
        }
        Ok(())
    }
}

#[async_trait::async_trait]
impl Storage for Failing {
    fn origin(&self) -> crate::store::StorageOrigin {
        if self.builtin {
            self.inner.origin()
        } else {
            crate::store::StorageOrigin::Unknown
        }
    }

    async fn all(
        &self,
        statement: &str,
        params: &[SqlValue],
    ) -> crate::store::StoreResult<Vec<crate::store::Row>> {
        self.observe(statement, params).await;
        let once = super::locked(&self.once).take_if(|(prefix, value)| {
            statement.trim_start().starts_with(*prefix) && params.contains(value)
        });
        if once.is_some() {
            self.hits.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            return Err(self.failure());
        }
        self.check(statement, false)?;
        let rows = if let Some(transaction) = crate::store::active(self) {
            transaction.lock().await.all(statement, params).await?
        } else {
            self.inner.all(statement, params).await?
        };
        self.check(statement, true)?;
        Ok(rows)
    }

    async fn read(
        &self,
        statement: &str,
        params: &[SqlValue],
    ) -> crate::store::StoreResult<Vec<crate::store::Row>> {
        self.observe(statement, params).await;
        self.inner.read(statement, params).await
    }

    async fn begin(&self) -> crate::store::StoreResult<Box<dyn crate::store::Transaction>> {
        self.inner.begin().await
    }
}

async fn failing_core() -> (PathBuf, Arc<Failing>, Core) {
    failing_core_with_origin(false).await
}

async fn failing_core_with_origin(builtin: bool) -> (PathBuf, Arc<Failing>, Core) {
    let dir = temp_dir();
    let paths = Paths::new(dir.clone());
    let failing = Failing::wrap(
        Arc::new(SqliteStore::open(&paths.database).expect("store")),
        builtin,
    );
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
#[ignore]
async fn native_review_write_rates() {
    const WARM: usize = 500;
    const RUN: usize = 5_000;
    const MARKER: &str = "SELECT 1 FROM obj_review_policy WHERE space = ''";
    for workload in ["title", "group"] {
        let (dir, mut core) = core().await;
        let store = core.store.clone();
        assert!(store.all(MARKER, &[]).await.unwrap().is_empty());
        let human = core.human_id().await.unwrap().unwrap();
        let conn = core.state.connect();
        core.state
            .bind(conn, Some(human), crate::state::Mode::Human { tty: true });
        let shared = Arc::new(tokio::sync::Mutex::new(core));
        let call = async |method: &str, args: Value| {
            let guard = shared.clone().lock_owned().await;
            Box::pin(Core::execute(
                shared.clone(),
                guard,
                conn,
                method.to_owned(),
                params(args),
            ))
            .await
            .expect(method)
        };
        let (method, changes) = if workload == "title" {
            call("obj_space_create", json!({"slug":"bench","key":"BEN"})).await;
            let item = call(
                "obj_create",
                json!({"space":"bench","kind":"issue","title":"seed"}),
            )
            .await;
            assert_eq!(item["version"], 1);
            let edits =
                ["first", "second"].map(|title| json!({"item":item["id"],"set":{"title":title}}));
            ("obj_update", edits)
        } else {
            store
                .all(
                    "INSERT INTO endpoints (id, handle, kind, harness, created_at, labels)
                     VALUES ('ep_worker', 'worker', 'agent', 'codex', 1, '{}')",
                    &[],
                )
                .await
                .unwrap();
            call("group", json!({"action":"create","name":"bench"})).await;
            let moves = ["add", "remove"]
                .map(|action| json!({"action":action,"name":"bench","endpoint":"local/worker"}));
            ("group", moves)
        };
        let membership =
            "SELECT 1 FROM group_members WHERE name = 'bench' AND endpoint = 'ep_worker'";
        for i in 0..WARM {
            call(method, changes[i % 2].clone()).await;
            if workload == "group" && i < 2 {
                assert_eq!(store.all(membership, &[]).await.unwrap().len(), 1 - i);
            }
        }
        assert!(store.all(MARKER, &[]).await.unwrap().is_empty());
        let start = std::time::Instant::now();
        for i in 0..RUN {
            let result = call(method, changes[i % 2].clone()).await;
            if workload == "group" {
                assert_eq!(result["member"], i % 2 == 0);
            } else {
                assert_eq!(result["version"], WARM + i + 2);
            }
        }
        let rate = RUN as f64 / start.elapsed().as_secs_f64();
        if workload == "title" {
            let rows = store
                .all("SELECT title, version FROM obj_items", &[])
                .await
                .unwrap();
            assert_eq!(text(&rows[0], "title"), Some("second"));
            assert_eq!(integer(&rows[0], "version"), Some((RUN + WARM + 1) as i64));
        } else {
            assert!(store.all(membership, &[]).await.unwrap().is_empty());
            let rows = store
                .all(
                    "SELECT COUNT(*) AS n FROM audit WHERE event = 'scope_group' AND endpoint = 'ep_worker'",
                    &[],
                )
                .await
                .unwrap();
            assert_eq!(integer(&rows[0], "n"), Some((RUN + WARM) as i64));
        }
        assert!(store.all(MARKER, &[]).await.unwrap().is_empty());
        drop(shared);
        drop(store);
        std::fs::remove_dir_all(dir).unwrap();
        println!("\nBENCH workload={workload} ops_per_s={rate:.3}");
    }

    let (dir, core) = core().await;
    let store = core.store.clone();
    assert!(store.all(MARKER, &[]).await.unwrap().is_empty());
    let human = core.human_id().await.unwrap().unwrap();
    let shared = Arc::new(tokio::sync::Mutex::new(core));
    let hello = params(json!({"protocol":scp_core::protocol::PROTOCOL,"human":true,"tty":true}));
    let mut elapsed = std::time::Duration::ZERO;
    for i in 0..WARM + RUN {
        if i == WARM {
            assert!(store.all(MARKER, &[]).await.unwrap().is_empty());
        }
        let mut guard = shared.clone().lock_owned().await;
        let conn = guard.state.connect();
        let start = std::time::Instant::now();
        let result = Box::pin(Core::execute(
            shared.clone(),
            guard,
            conn,
            "hello".to_owned(),
            hello.clone(),
        ))
        .await
        .unwrap();
        if i >= WARM {
            elapsed += start.elapsed();
        }
        assert_eq!(result["endpoint"]["id"], human);
        Box::pin(shared.lock().await.disconnect(conn)).await;
    }
    let rate = RUN as f64 / elapsed.as_secs_f64();
    let rows = store
        .all(
            "SELECT connections, (SELECT COUNT(*) FROM audit WHERE event = 'claim'
             AND endpoint = endpoints.id) AS n FROM endpoints WHERE handle = '_human'",
            &[],
        )
        .await
        .unwrap();
    assert_eq!(integer(&rows[0], "connections"), Some(0));
    assert_eq!(integer(&rows[0], "n"), Some((RUN + WARM) as i64));
    assert!(store.all(MARKER, &[]).await.unwrap().is_empty());
    drop(shared);
    drop(store);
    std::fs::remove_dir_all(dir).unwrap();
    println!("\nBENCH workload=hello ops_per_s={rate:.3}");
}

struct ReviewClient {
    shared: crate::core::SharedCore,
    conn: crate::state::ConnectionId,
}

impl ReviewClient {
    async fn new(mut core: Core) -> Self {
        let human = core.human_id().await.unwrap().unwrap();
        let conn = core.state.connect();
        core.state
            .bind(conn, Some(human), crate::state::Mode::Human { tty: true });
        Self {
            shared: Arc::new(tokio::sync::Mutex::new(core)),
            conn,
        }
    }

    async fn call_as(
        &self,
        conn: crate::state::ConnectionId,
        method: &str,
        args: Value,
    ) -> Result<Value, RpcError> {
        let guard = self.shared.clone().lock_owned().await;
        Box::pin(Core::execute(
            self.shared.clone(),
            guard,
            conn,
            method.to_owned(),
            params(args),
        ))
        .await
    }

    async fn call(&self, method: &str, args: Value) -> Result<Value, RpcError> {
        self.call_as(self.conn, method, args).await
    }

    async fn ok(&self, method: &str, args: Value) -> Value {
        self.call(method, args).await.expect(method)
    }

    async fn fenced(&self, method: &str, args: Value) {
        let error = self.call(method, args).await.expect_err(method);
        assert_eq!(error.data.unwrap().code, ErrorCode::Unavailable, "{method}");
        assert_eq!(
            error.message, "this home requires review support",
            "{method}"
        );
    }

    async fn check_readers(&self, item: &Value, worker: &str) -> crate::state::ConnectionId {
        let (observer, lineage) = {
            let mut core = self.shared.lock().await;
            let observer = core.state.connect();
            core.state
                .bind(observer, None, crate::state::Mode::Observer);
            let lineage = core.state.connect();
            core.state.bind(lineage, None, crate::state::Mode::Observer);
            core.state.connections.get_mut(&lineage).unwrap().lineage = Some(worker.into());
            (observer, lineage)
        };
        let update = json!({"item": item["id"], "set": {"state": "done"}});
        for reader in [observer, lineage] {
            let error = self
                .call_as(reader, "obj_update", update.clone())
                .await
                .unwrap_err();
            assert_eq!(error.data.unwrap().code, ErrorCode::Unauthorized);
            assert_eq!(error.message, "this session only reads objectives");
            let mut core = self.shared.lock().await;
            let missing = params(json!({"topic":"local/#obj.missing.9"}));
            let error = Box::pin(core.obj_subscription(reader, "subscribe", &missing))
                .await
                .unwrap_err();
            assert_eq!(error.data.unwrap().code, ErrorCode::Unauthorized);
            assert_eq!(error.message, "this session only reads objectives");
        }
        observer
    }

    async fn check_fence(&self, item: &Value, replay: &Value) {
        let observer = self.check_readers(item, "ep_worker").await;
        let update = json!({"item": item["id"], "set": {"state": "done"}});
        self.fenced("obj_create", replay.clone()).await;
        for &method in OBJ_MUTATING {
            let args = match method {
                "obj_update" => update.clone(),
                "obj_batch" => json!({"ops": [{"method": "obj_update", "params": update}]}),
                "obj_release" => json!({"agent": "local/worker"}),
                "obj_subscribe" => json!({"item": item["id"], "on": false}),
                "obj_inbox_mark" => json!({"all": true, "read": true}),
                _ => json!({}),
            };
            self.fenced(method, args).await;
        }
        for method in ["subscribe", "unsubscribe", "mute"] {
            for topic in ["local/#obj.alpha.1", "local/#obj.missing.9"] {
                self.fenced(method, json!({"topic": topic, "muted": true}))
                    .await;
            }
        }
        self.call("obj_spaces", json!({})).await.unwrap();
        self.call("obj_items", json!({"space":"alpha"}))
            .await
            .unwrap();
        let target = json!({"item":item["id"]});
        self.call("obj_context", target.clone()).await.unwrap();
        let after = self.call_as(observer, "obj_get", target).await.unwrap();
        assert_eq!(after["state"], item["state"]);
        assert_eq!(after["version"], item["version"]);
    }
}

fn no_review_offer(core: &Core) {
    let hello = core.hello_result(Value::Null, None);
    let caps = hello["capabilities"].as_array().unwrap();
    assert!(caps.iter().any(|c| c == "objectives"));
    assert!(!caps.iter().any(|c| c == "objectives.reviews"));
    assert!(!caps.iter().any(|c| c == "objectives.reviews.org"));
    assert!(!core.obj.local_review_writer());
}

async fn review_open(dir: &std::path::Path, store: Arc<dyn Storage>) -> Core {
    Core::new(
        store,
        Limits::default(),
        Paths::new(dir.to_owned()),
        dir.join("policy.json"),
    )
    .await
    .unwrap()
}

#[tokio::test]
async fn review_fence_retries_both_probes_and_propagates_storage_errors() {
    let (_dir, store, core) = failing_core().await;
    no_review_offer(&core);
    let client = ReviewClient::new(core).await;
    let topic = json!({"topic":"local/#obj.missing.1"});
    store
        .all("DROP TABLE obj_review_policy", &[])
        .await
        .unwrap();
    for _ in 0..2 {
        store.arm(Some("SELECT 1 AS y FROM sqlite_master"));
        let err = client.call("subscribe", topic.clone()).await.unwrap_err();
        assert_eq!(err.code, -32603);
        store.arm(None);
        let err = client.call("subscribe", topic.clone()).await.unwrap_err();
        assert_eq!(super::code_of(&err), ErrorCode::NotFound);
        assert!(client.shared.lock().await.obj.review == super::ReviewPolicy::Unknown);
    }
    let ddl = scp_objectives::engine::schema::OBJ_SCHEMA
        .iter()
        .find(|s| s.starts_with("CREATE TABLE IF NOT EXISTS obj_review_policy "))
        .unwrap();
    store.all(ddl, &[]).await.unwrap();
    for _ in 0..2 {
        store.arm(Some("SELECT 1 AS y FROM obj_review_policy"));
        let err = client.call("subscribe", topic.clone()).await.unwrap_err();
        assert_eq!(err.code, -32603);
        store.arm(None);
        let err = client.call("subscribe", topic.clone()).await.unwrap_err();
        assert_eq!(super::code_of(&err), ErrorCode::NotFound);
        assert!(client.shared.lock().await.obj.review == super::ReviewPolicy::TablePresent);
    }
    store
        .all("INSERT INTO obj_review_policy (space) VALUES ('')", &[])
        .await
        .unwrap();
    client.fenced("subscribe", topic.clone()).await;
    store
        .all("DELETE FROM obj_review_policy WHERE space = ''", &[])
        .await
        .unwrap();
    client.fenced("subscribe", topic).await;
}

#[cfg(not(feature = "turso"))]
#[test]
fn review_unavailable_driver_does_not_fall_back_to_sqlite() {
    let dir = temp_dir();
    let path = Paths::new(dir.clone()).database;
    assert!(Engine::Turso.open(&path).is_err());
    assert!(!path.exists());
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn review_fence_on_unknown_store() {
    review_fence(Engine::Sqlite, true).await;
}

#[cfg(feature = "turso")]
#[tokio::test]
async fn review_fence_on_feature_sqlite() {
    review_fence(Engine::Sqlite, false).await;
}

#[cfg(feature = "turso")]
#[tokio::test(flavor = "multi_thread")]
async fn review_fence_on_turso() {
    review_fence(Engine::Turso, false).await;
}

const REVIEW_MARKER: &str = "SELECT generation FROM obj_review_policy WHERE space = ''";
const REVIEW_GUARDS: &str = "SELECT name, sql FROM sqlite_master WHERE type = 'trigger'
    AND name GLOB 'obj_review_guard_v1_*' ORDER BY name";

#[cfg(not(feature = "turso"))]
mod review_native {
    use super::*;
    use crate::identity::review_identity::history;
    use crate::objectives::locked;
    use scp_objectives::types::{ObjCaller, ObjCallerKind};

    impl ReviewClient {
        pub(super) async fn ready(mut core: Core) -> Self {
            assert!(core.obj.local_review_writer());
            let conn = core.state.connect();
            let client = Self {
                shared: Arc::new(tokio::sync::Mutex::new(core)),
                conn,
            };
            let hello = client
                .ok(
                    "hello",
                    json!({"protocol":"scp/1","human":true,"tty":true,
                           "capabilities":["local_addresses"]}),
                )
                .await;
            let parts = hello["capabilities"].as_array().unwrap();
            for part in ["objectives", "objectives.wake", "objectives.reviews"] {
                assert!(parts.iter().any(|p| p == part), "{part}");
            }
            assert!(!parts.iter().any(|p| p == "objectives.reviews.org"));
            client
        }

        pub(super) async fn refused(&self, method: &str, args: Value, reason: &str) {
            let error = self.call(method, args).await.unwrap_err();
            let data = error.data.unwrap();
            assert_eq!(data.code, ErrorCode::ScopeRefused);
            assert_eq!(data.extra["reason"], reason);
        }

        async fn snapshot(&self) -> Vec<Vec<crate::store::Row>> {
            let core = self.shared.lock().await;
            history(&core).await
        }
    }

    pub(super) fn enable() -> Value {
        json!({
            "space":"alpha","reason":"Require a second opinion","client_id":"enable",
            "set":{"settings":{"review":{"mode":"required","reviewer":"either"}}}
        })
    }

    #[tokio::test]
    async fn unmarked_group_changes_skip_round_scans() {
        use std::sync::atomic::Ordering;

        const SCAN: &str = "SELECT r.*, p.latest_id FROM obj_reviews r";
        let dir = temp_dir();
        let store = Failing::wrap(
            Engine::Sqlite
                .open(&Paths::new(dir.clone()).database)
                .unwrap(),
            true,
        );
        let core = review_open(&dir, store.clone()).await;
        crate::endpoints::tests::seed(&core).await.unwrap();
        let client = ReviewClient::ready(core).await;
        client
            .ok("obj_space_create", json!({"slug":"alpha","key":"ALP"}))
            .await;
        let change = |action| json!({"name":"ops","action":action,"endpoint":"local/worker"});
        let members = "SELECT 1 FROM group_members WHERE name = 'ops' AND endpoint = 'worker'";
        for prefix in [
            "SELECT * FROM endpoints WHERE handle = ?",
            "SELECT * FROM topics WHERE id IN (SELECT topic FROM topic_subs)",
            "SELECT 1 FROM obj_review_policy WHERE space = ''",
            SCAN,
        ] {
            store.arm(Some(prefix));
            client.ok("group", change("add")).await;
            assert_eq!(store.all(members, &[]).await.unwrap().len(), 1);
            client.ok("group", change("remove")).await;
            assert!(store.all(members, &[]).await.unwrap().is_empty());
            assert_eq!(store.hits.load(Ordering::SeqCst), 0, "{prefix}");
        }
        client
            .ok("group", json!({"name":"ops","action":"rules","in":[]}))
            .await;
        assert_eq!(store.hits.load(Ordering::SeqCst), 0);
        assert!(store.all(REVIEW_MARKER, &[]).await.unwrap().is_empty());

        store.arm(None);
        client.ok("obj_space_update", enable()).await;
        for (index, action) in ["add", "remove"].into_iter().enumerate() {
            store.arm(Some(SCAN));
            let err = client.call("group", change(action)).await.unwrap_err();
            assert_eq!(err.data.unwrap().code, ErrorCode::Unavailable);
            assert_eq!(store.hits.load(Ordering::SeqCst), index + 1);
            assert_eq!(store.all(members, &[]).await.unwrap().len(), index);
            store.arm(None);
            client.ok("group", change(action)).await;
        }
        drop(client);
        drop(store);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn one_human_cannot_approve_through_an_agent_and_a_peer_approval_is_used_once() {
        let (_dir, core) = core().await;
        let store = core.store.clone();
        let client = ReviewClient::ready(core).await;
        let agent = client.shared.lock().await.state.connect();
        let claimed = client
            .call_as(
                agent,
                "hello",
                json!({"protocol":"scp/1","capabilities":["local_addresses"],
                       "claim":{"handle":"worker","harness":"codex"}}),
            )
            .await
            .unwrap();
        let worker = claimed["endpoint"]["id"].as_str().unwrap();
        let space = client
            .ok(
                "obj_space_create",
                json!({"slug":"alpha","key":"ALP","access":"org_write",
                       "settings":{"review":{"mode":"required","reviewer":"either",
                                             "default_reviewer":"local/worker"}}}),
            )
            .await;
        assert_eq!(space["settings"]["review"]["mode"], "required");
        assert_eq!(space["settings"]["review"]["default_reviewer"], worker);
        let events = client.ok("obj_events", json!({"space":"alpha"})).await;
        assert!(
            events["events"][0]["summary"]
                .as_str()
                .unwrap()
                .contains("Independent review needs a second human account.")
        );
        let lane = client
            .ok(
                "obj_create",
                json!({"space":"alpha","kind":"issue","title":"Lane","agent":worker}),
            )
            .await;
        let wake = client.ok("obj_wake", json!({"item":lane["id"]})).await;
        assert_eq!(wake["target"], worker);
        assert_eq!(wake["outcome"], "live");

        let item = client
            .ok(
                "obj_create",
                json!({"space":"alpha","kind":"issue","title":"Work"}),
            )
            .await;
        client.check_readers(&item, worker).await;
        let target = json!({"item":item["id"]});
        let pins = client.ok("obj_reviews", target.clone()).await;
        let request = |reviewer: &str| {
            json!({"item":item["id"],"reviewer":reviewer,"if_version":pins["version"],
                   "if_material":pins["material"],"if_review":pins["latest_id"]})
        };
        let before = client.snapshot().await;
        for reviewer in ["me", worker] {
            client
                .refused("obj_review_request", request(reviewer), "review_ineligible")
                .await;
        }
        let close = json!({"item":item["id"],"set":{"state":"done"},"client_id":"close"});
        client
            .refused("obj_update", close.clone(), "review_required")
            .await;
        assert_eq!(client.snapshot().await, before);

        store
            .all(
                "INSERT INTO endpoints (id, handle, kind, created_at)
                 VALUES ('ep_peer', 'peer', 'human', 1)",
                &[],
            )
            .await
            .unwrap();
        let round = client.ok("obj_review_request", request("ep_peer")).await;
        assert_eq!(round["review"]["state"], "requested");
        let vote = json!({"item":item["id"],"review":round["review"]["id"],"decision":"approved"});
        for conn in [client.conn, agent] {
            let err = client
                .call_as(conn, "obj_review_decide", vote.clone())
                .await
                .unwrap_err();
            assert_eq!(err.data.unwrap().code, ErrorCode::ScopeRefused);
            assert_eq!(err.message, "only the named reviewer can decide");
        }
        {
            let mut core = client.shared.lock().await;
            let peer = ObjCaller {
                principal: "ep_peer".into(),
                kind: ObjCallerKind::Human,
                steward: false,
                read_only: false,
            };
            let approved = Box::pin(core.obj_call(&peer, "obj_review_decide", params(vote)))
                .await
                .unwrap();
            assert_eq!(approved["review"]["state"], "approved");
            Box::pin(core.obj_flush()).await;
        }
        let done = client.ok("obj_update", close.clone()).await;
        assert_eq!(done["state_category"], "completed");
        let used = client.snapshot().await;
        assert_eq!(client.ok("obj_update", close).await, done);
        assert_eq!(client.snapshot().await, used);
        client
            .ok(
                "obj_update",
                json!({"item":item["id"],"set":{"state":"in_progress"}}),
            )
            .await;
        client
            .refused(
                "obj_update",
                json!({"item":item["id"],"set":{"state":"done"}}),
                "review_required",
            )
            .await;
        let history = client.ok("obj_reviews", target).await;
        let rounds = history["reviews"].as_array().unwrap();
        assert_eq!(rounds.len(), 1);
        assert_eq!(rounds[0]["id"], round["review"]["id"]);
        assert_eq!(rounds[0]["used_version"], done["version"]);
        let uses = store
            .all(
                "SELECT 1 FROM obj_events WHERE summary = 'Independent review approval used'",
                &[],
            )
            .await
            .unwrap();
        assert_eq!(uses.len(), 1);
    }

    #[tokio::test]
    async fn late_activation_checks_guard_definitions_before_replay() {
        let (dir, core) = core().await;
        let path = core.paths.database.clone();
        let store = core.store.clone();
        let client = ReviewClient::ready(core).await;
        let replay = json!({"slug":"alpha","key":"ALP","client_id":"first"});
        let original = client.ok("obj_space_create", replay.clone()).await;
        assert!(store.all(REVIEW_MARKER, &[]).await.unwrap().is_empty());
        let other = Engine::Sqlite.open(&path).unwrap();
        let writer = ReviewClient::ready(review_open(&dir, other.clone()).await).await;
        writer.ok("obj_space_update", enable()).await;
        let guards = other.all(REVIEW_GUARDS, &[]).await.unwrap();
        assert_eq!(guards.len(), 3);
        assert_eq!(
            client.ok("obj_space_create", replay.clone()).await,
            original
        );
        let item = client
            .ok(
                "obj_create",
                json!({"space":"alpha","kind":"issue","title":"Late"}),
            )
            .await;
        client
            .refused(
                "obj_update",
                json!({"item":item["id"],"set":{"state":"done"}}),
                "review_required",
            )
            .await;
        for row in &guards {
            let name = text(row, "name").unwrap();
            other
                .all(&format!("DROP TRIGGER {name}"), &[])
                .await
                .unwrap();
            for replaced in [false, true] {
                if replaced {
                    let ddl = format!(
                        "CREATE TRIGGER {name} AFTER INSERT ON obj_items BEGIN SELECT 1; END"
                    );
                    other.all(&ddl, &[]).await.unwrap();
                }
                let damaged = other.all(REVIEW_GUARDS, &[]).await.unwrap();
                let err = client
                    .call("obj_space_create", replay.clone())
                    .await
                    .unwrap_err();
                assert_eq!(err.data.unwrap().code, ErrorCode::Unavailable);
                assert_eq!(err.message, "the objectives store failed");
                assert_eq!(other.all(REVIEW_GUARDS, &[]).await.unwrap(), damaged);
            }
            other
                .all(&format!("DROP TRIGGER {name}"), &[])
                .await
                .unwrap();
            other.all(text(row, "sql").unwrap(), &[]).await.unwrap();
            assert_eq!(
                client.ok("obj_space_create", replay.clone()).await,
                original
            );
        }
    }

    #[tokio::test]
    async fn disabled_home_retains_guards_and_serves_writes_replay_and_topics_after_restart() {
        let (dir, core) = core().await;
        let path = core.paths.database.clone();
        let store = core.store.clone();
        let client = ReviewClient::ready(core).await;
        client
            .ok("obj_space_create", json!({"slug":"alpha","key":"ALP"}))
            .await;
        client.ok("obj_space_update", enable()).await;
        let marker = store.all(REVIEW_MARKER, &[]).await.unwrap();
        let guards = store.all(REVIEW_GUARDS, &[]).await.unwrap();
        assert_eq!(marker.len(), 1);
        assert_eq!(guards.len(), 3);
        let mut disable = json!({
            "space":"alpha","set":{"settings":{"review":{"mode":"none"}}},"client_id":"disable"
        });
        let err = client
            .call("obj_space_update", disable.clone())
            .await
            .unwrap_err();
        assert_eq!(err.data.unwrap().code, ErrorCode::InvalidParams);
        disable["reason"] = json!("Finish with one human");
        let changed = client.ok("obj_space_update", disable.clone()).await;
        assert_eq!(changed["settings"]["review"]["mode"], "none");
        assert_eq!(store.all(REVIEW_MARKER, &[]).await.unwrap(), marker);
        assert_eq!(store.all(REVIEW_GUARDS, &[]).await.unwrap(), guards);
        drop((client, store));

        let store = Engine::Sqlite.open(&path).unwrap();
        let client = ReviewClient::ready(review_open(&dir, store.clone()).await).await;
        assert_eq!(client.ok("obj_space_update", disable).await, changed);
        let events = client.ok("obj_events", json!({"space":"alpha"})).await;
        let changes: Vec<_> = events["events"]
            .as_array()
            .unwrap()
            .iter()
            .map(|event| &event["changes"])
            .filter(|change| change["review"]["to"]["mode"] == "none")
            .collect();
        assert_eq!(changes.len(), 1);
        assert_eq!(changes[0]["review"]["from"]["mode"], "required");
        assert_eq!(changes[0]["reason"]["to"], "Finish with one human");
        let item = client
            .ok(
                "obj_create",
                json!({"space":"alpha","kind":"issue","title":"Ordinary"}),
            )
            .await;
        let close = json!({"item":item["id"],"set":{"state":"done"},"client_id":"close"});
        let done = client.ok("obj_update", close.clone()).await;
        assert_eq!(done["state_category"], "completed");
        assert_eq!(client.ok("obj_update", close).await, done);
        for (method, subscribed) in [
            ("unsubscribe", false),
            ("subscribe", true),
            ("mute", false),
            ("mute", true),
            ("unsubscribe", false),
        ] {
            let mut args = json!({"topic":"local/#obj.alpha.1"});
            if method == "mute" {
                args["muted"] = json!(!subscribed);
            }
            client.ok(method, args).await;
            let rows = store
                .all(
                    "SELECT 1 FROM obj_subs WHERE target = ?",
                    &[SqlValue::Text(item["id"].as_str().unwrap().into())],
                )
                .await
                .unwrap();
            assert_eq!(rows.len(), usize::from(subscribed), "{method}");
        }
        assert_eq!(store.all(REVIEW_MARKER, &[]).await.unwrap(), marker);
        assert_eq!(store.all(REVIEW_GUARDS, &[]).await.unwrap(), guards);
    }

    #[tokio::test]
    async fn activation_rolls_back_every_stage_and_retries_the_same_client_id() {
        const REPLAY: &str = "INSERT OR REPLACE INTO obj_idem";
        for (prefix, host) in [
            ("UPDATE obj_spaces SET settings", false),
            (
                "INSERT INTO obj_review_policy (space, generation) VALUES ('', 1)",
                false,
            ),
            ("CREATE TRIGGER obj_review_guard_v1_settings", false),
            ("CREATE TRIGGER obj_review_guard_v1_done", false),
            ("CREATE TRIGGER obj_review_guard_v1_insert", false),
            (
                "INSERT INTO obj_review_policy (space, generation) VALUES (?, ?)",
                false,
            ),
            ("INSERT INTO obj_events", false),
            (REPLAY, false),
            (REPLAY, true),
        ] {
            let dir = temp_dir();
            let store = Failing::wrap(
                Engine::Sqlite
                    .open(&Paths::new(dir.clone()).database)
                    .unwrap(),
                true,
            );
            let core = review_open(&dir, store.clone()).await;
            let queue = core.obj.outbox.clone();
            let client = ReviewClient::ready(core).await;
            client
                .ok("obj_space_create", json!({"slug":"alpha","key":"ALP"}))
                .await;
            client.ok("obj_watch", json!({})).await;
            let (send, mut frames) = tokio::sync::mpsc::unbounded_channel();
            {
                let mut core = client.shared.lock().await;
                core.state.connections.get_mut(&client.conn).unwrap().events = Some(send);
            }
            let before = client.snapshot().await;
            *store.fault.lock().unwrap() = Some(Fault {
                prefix: prefix.into(),
                skip: 0,
                after: true,
                host: host.then_some(queue.clone()),
            });
            let err = client.call("obj_space_update", enable()).await.unwrap_err();
            store.arm(None);
            assert_eq!(
                store.hits.load(std::sync::atomic::Ordering::SeqCst),
                1,
                "{prefix}"
            );
            assert_eq!(err.data.unwrap().code, ErrorCode::Unavailable, "{prefix}");
            assert_eq!(client.snapshot().await, before, "{prefix}");
            assert!(store.all(REVIEW_MARKER, &[]).await.unwrap().is_empty());
            assert!(store.all(REVIEW_GUARDS, &[]).await.unwrap().is_empty());
            assert_eq!(locked(&queue).marks(), [0; 3]);
            assert!(locked(&queue).failed.is_none());
            assert!(frames.is_empty());

            let changed = client.ok("obj_space_update", enable()).await;
            assert_eq!(changed["settings"]["review"]["mode"], "required");
            assert_eq!(store.all(REVIEW_MARKER, &[]).await.unwrap().len(), 1);
            assert_eq!(store.all(REVIEW_GUARDS, &[]).await.unwrap().len(), 3);
            let generations = store
                .all(
                    "SELECT generation FROM obj_review_policy WHERE space != ''",
                    &[],
                )
                .await
                .unwrap();
            assert_eq!(generations.len(), 1);
            assert_eq!(integer(&generations[0], "generation"), Some(1));
            let frame = frames.try_recv().unwrap();
            assert_eq!(frame["method"], "obj");
            assert_eq!(
                frame["params"]["event"]["changes"]["review"]["to"]["mode"],
                "required"
            );
            let committed = client.snapshot().await;
            assert_eq!(client.ok("obj_space_update", enable()).await, changed);
            assert_eq!(client.snapshot().await, committed);
            assert!(frames.is_empty());
            drop((client, store));
            std::fs::remove_dir_all(dir).unwrap();
        }
    }
}

async fn review_fence(engine: Engine, custom: bool) {
    let dir = temp_dir();
    let path = Paths::new(dir.clone()).database;
    let open = || -> Arc<dyn Storage> {
        let store = engine.open(&path).unwrap();
        if custom {
            Failing::wrap(store, false)
        } else {
            store
        }
    };
    let store = open();
    let core = review_open(&dir, store.clone()).await;
    no_review_offer(&core);
    let client = ReviewClient::new(core).await;
    let space = client
        .call("obj_space_create", json!({"slug":"alpha","key":"ALP"}))
        .await
        .unwrap();
    let id = space["id"].as_str().unwrap();
    let other = engine.open(&path).unwrap();
    other
        .all(
            "UPDATE obj_review_policy SET generation = 1 WHERE space = ?",
            &[SqlValue::Text(id.into())],
        )
        .await
        .unwrap();
    store
        .all(
            "INSERT INTO endpoints (id, handle, kind, harness, created_at, labels)
             VALUES ('ep_worker', 'worker', 'agent', 'codex', 1, '{}')",
            &[],
        )
        .await
        .unwrap();
    client
        .call(
            "obj_space_member",
            json!({"space":"alpha","principal":"local/worker","role":"member"}),
        )
        .await
        .unwrap();
    let replay = json!({
        "space":"alpha","kind":"issue","title":"work","agent":"local/worker","client_id":"first"
    });
    let item = client.call("obj_create", replay.clone()).await.unwrap();
    assert_eq!(
        client.call("obj_create", replay.clone()).await.unwrap(),
        item
    );
    for method in ["obj_reviews", "obj_review_request", "obj_review_decide"] {
        let err = client
            .call(method, json!({"item":item["id"]}))
            .await
            .unwrap_err();
        assert_eq!(super::code_of(&err), ErrorCode::MethodNotFound);
    }
    for (method, args) in [
        ("obj_get", json!({"item":item["id"],"reviews":false})),
        (
            "obj_items",
            json!({"space":"alpha","filter":"review:approved"}),
        ),
        (
            "obj_space_update",
            json!({
                "space":"alpha","reason":"Enable",
                "set":{"settings":{"review":{"mode":"required","reviewer":"human"}}}
            }),
        ),
    ] {
        let err = client.call(method, args).await.unwrap_err();
        assert_eq!(super::code_of(&err), ErrorCode::InvalidParams);
    }
    assert!(store.all(REVIEW_MARKER, &[]).await.unwrap().is_empty());
    let rows = other
        .all("SELECT settings FROM obj_spaces", &[])
        .await
        .unwrap();
    let mut settings: Value = serde_json::from_str(text(&rows[0], "settings").unwrap()).unwrap();
    for (generation, policy) in [
        (2, json!({"mode":"required","reviewer":"human"})),
        (3, json!({"mode":"none"})),
    ] {
        settings["review"] = policy;
        crate::store::transaction(other.clone(), async {
            if generation == 2 {
                other
                    .all("INSERT INTO obj_review_policy VALUES ('', 1)", &[])
                    .await?;
            }
            other
                .all(
                    "UPDATE obj_review_policy SET generation = ? WHERE space = ?",
                    &[SqlValue::Int(generation), SqlValue::Text(id.into())],
                )
                .await?;
            other
                .all(
                    "UPDATE obj_spaces SET settings = ? WHERE id = ?",
                    &[
                        SqlValue::Text(settings.to_string()),
                        SqlValue::Text(id.into()),
                    ],
                )
                .await?;
            Ok::<_, crate::store::StoreError>(())
        })
        .await
        .unwrap();
        client.check_fence(&item, &replay).await;
    }
    drop(other);
    drop(client);
    drop(store);

    let store = open();
    let core = review_open(&dir, store.clone()).await;
    no_review_offer(&core);
    let client = ReviewClient::new(core).await;
    client.check_fence(&item, &replay).await;
    assert_eq!(store.all(REVIEW_MARKER, &[]).await.unwrap().len(), 1);
    let guards = store.all(REVIEW_GUARDS, &[]).await.unwrap();
    assert_eq!(
        guards.len(),
        if !custom && engine == Engine::Sqlite {
            3
        } else {
            0
        }
    );
    {
        let mut core = client.shared.lock().await;
        core.obj_directory()
            .run(core.obj_retire_in_tx("ep_worker"))
            .await
            .unwrap();
        core.obj_flush().await;
        let rows = store
            .all("SELECT agent, last_agent FROM obj_items", &[])
            .await
            .unwrap();
        assert_eq!(rows[0]["agent"], SqlValue::Null);
        assert_eq!(text(&rows[0], "last_agent"), Some("ep_worker"));
        let grant = crate::store::Row::from([
            (
                "issuer".into(),
                SqlValue::Text(core.human_id().await.unwrap().unwrap()),
            ),
            (
                "objective".into(),
                SqlValue::Text(json!({"item":item["id"]}).to_string()),
            ),
        ]);
        core.obj_directory()
            .run(core.obj_map_in_tx(&grant, "ep_worker"))
            .await
            .unwrap();
        core.obj_flush().await;
        let row = core.must_endpoint("ep_worker").await.unwrap();
        assert!(text(&row, "objective").is_some());
        let rows = store.all("SELECT agent FROM obj_items", &[]).await.unwrap();
        assert_eq!(text(&rows[0], "agent"), Some("ep_worker"));
    }
    assert_eq!(store.all(REVIEW_MARKER, &[]).await.unwrap().len(), 1);
    let org = client
        .call("obj_space_create", json!({"home":"org"}))
        .await
        .unwrap_err();
    assert_eq!(super::code_of(&org), ErrorCode::NotFound);
    let external = super::external::External::new(fake(), None);
    client.shared.lock().await.obj.external = Some(Arc::new(external));
    client
        .call("obj_space_create", json!({"slug":"beta","key":"BET"}))
        .await
        .unwrap();
}

#[tokio::test]
async fn review_requires_controller_hooks_even_with_sqlite_and_host_opt_in() {
    use scp_objectives::engine::{
        MyAgents, ObjChatLaunch, ObjChatMessageOut, ObjChatStop, ObjDelivery, ObjEmitted,
        ObjEndpointState, ObjHost, ObjRequest, Objectives, Res,
    };
    use scp_objectives::types::{ObjCaller, ObjPrincipalView};

    struct WithoutControllers(Arc<Objectives>);

    #[async_trait::async_trait]
    impl ObjHost for WithoutControllers {
        fn serve_reviews(&self) -> bool {
            true
        }
        fn sqlite_review_guards(&self) -> bool {
            true
        }
        fn home(&self) -> String {
            self.0.host().home()
        }
        fn is_home(&self, segment: &str) -> bool {
            self.0.host().is_home(segment)
        }
        fn now(&self) -> i64 {
            self.0.host().now()
        }
        fn hash(&self, value: &str) -> String {
            self.0.host().hash(value)
        }
        async fn principal(&self, id: &str) -> Option<ObjPrincipalView> {
            self.0.host().principal(id).await
        }
        async fn resolve(&self, input: &str) -> Option<String> {
            self.0.host().resolve(input).await
        }
        async fn ancestors(&self, endpoint: &str) -> Vec<String> {
            self.0.host().ancestors(endpoint).await
        }
        async fn authority(&self, a: &str, b: &str) -> bool {
            self.0.host().authority(a, b).await
        }
        async fn steward(&self, principal: &str) -> bool {
            self.0.host().steward(principal).await
        }
        async fn my_agents(&self, caller: &ObjCaller) -> MyAgents {
            self.0.host().my_agents(caller).await
        }
        fn secret(&self, text: &str) -> Option<String> {
            self.0.host().secret(text)
        }
        async fn deliver(&self, delivery: ObjDelivery) -> Res<()> {
            self.0.host().deliver(delivery).await
        }
        async fn endpoint(&self, id: &str) -> Option<ObjEndpointState> {
            self.0.host().endpoint(id).await
        }
        async fn request(&self, request: ObjRequest) -> Res<String> {
            self.0.host().request(request).await
        }
        fn redact(&self, text: &str) -> String {
            self.0.host().redact(text)
        }
        async fn start_chat(&self, chat: ObjChatLaunch) -> Res<()> {
            self.0.host().start_chat(chat).await
        }
        async fn chat_message(&self, message: ObjChatMessageOut) -> Res<()> {
            self.0.host().chat_message(message).await
        }
        async fn purge_thread(&self, thread: &str) -> Res<()> {
            self.0.host().purge_thread(thread).await
        }
        async fn end_chat(&self, chat: ObjChatStop) -> Res<()> {
            self.0.host().end_chat(chat).await
        }
        async fn emit(&self, event: ObjEmitted) -> Res<()> {
            self.0.host().emit(event).await
        }
    }

    let (_dir, mut core) = core().await;
    let host = Arc::new(WithoutControllers(core.obj.engine.clone()));
    core.obj.engine = Arc::new(Objectives::new(core.obj.sql.clone(), host, None));
    core.lend(core.obj.engine.migrate()).await.unwrap();
    assert!(core.obj.engine.host().review_host().is_none());
    assert!(!core.obj.engine.reviews_enabled());
    no_review_offer(&core);
    let store = core.store.clone();
    let client = ReviewClient::new(core).await;
    let space = json!({"slug":"alpha","key":"ALP","client_id":"first"});
    client
        .call("obj_space_create", space.clone())
        .await
        .unwrap();
    let err = client.call("obj_reviews", json!({})).await.unwrap_err();
    assert_eq!(super::code_of(&err), ErrorCode::MethodNotFound);
    let err = client
        .call("obj_spaces", json!({"reviews":true}))
        .await
        .unwrap_err();
    assert_eq!(super::code_of(&err), ErrorCode::InvalidParams);
    store
        .all("INSERT INTO obj_review_policy VALUES ('', 1)", &[])
        .await
        .unwrap();
    client.fenced("obj_space_create", space).await;
}

#[tokio::test]
async fn review_failed_probe_preserves_base_service_and_rollback_preserves_old_guards() {
    use std::sync::atomic::Ordering;

    let dir = temp_dir();
    let store = Failing::wrap(
        Engine::Sqlite
            .open(&Paths::new(dir.clone()).database)
            .unwrap(),
        true,
    );
    store.arm(Some("CREATE TRIGGER obj_review_guard_v1_insert"));
    let core = review_open(&dir, store.clone()).await;
    assert_eq!(store.hits.load(Ordering::SeqCst), 1);
    no_review_offer(&core);
    let client = ReviewClient::new(core).await;
    client
        .call("obj_space_create", json!({"slug":"alpha","key":"ALP"}))
        .await
        .unwrap();
    assert!(store.all(REVIEW_MARKER, &[]).await.unwrap().is_empty());
    assert!(store.all(REVIEW_GUARDS, &[]).await.unwrap().is_empty());
    drop(client);
    store.arm(None);
    let restored = review_open(&dir, store.clone()).await;
    #[cfg(not(feature = "turso"))]
    {
        let client = ReviewClient::ready(restored).await;
        let spaces = client.ok("obj_spaces", json!({"reviews":true})).await;
        assert_eq!(spaces["spaces"][0]["settings"]["review"]["mode"], "none");
    }
    #[cfg(feature = "turso")]
    {
        no_review_offer(&restored);
        drop(restored);
    }
    assert!(store.all(REVIEW_MARKER, &[]).await.unwrap().is_empty());
    assert!(store.all(REVIEW_GUARDS, &[]).await.unwrap().is_empty());
    store.arm(Some("CREATE TRIGGER obj_review_guard_v1_insert"));
    store
        .all("UPDATE obj_review_policy SET generation = 1", &[])
        .await
        .unwrap();
    store
        .all(
            "CREATE TRIGGER obj_review_guard_v1_done AFTER INSERT ON obj_items BEGIN SELECT 1; END",
            &[],
        )
        .await
        .unwrap();
    let old = store.all(REVIEW_GUARDS, &[]).await.unwrap();
    let core = review_open(&dir, store.clone()).await;
    assert_eq!(store.hits.load(Ordering::SeqCst), 2);
    no_review_offer(&core);
    assert_eq!(store.all(REVIEW_GUARDS, &[]).await.unwrap(), old);
    assert_eq!(store.all(REVIEW_MARKER, &[]).await.unwrap().len(), 1);
    let client = ReviewClient::new(core).await;
    client
        .fenced("obj_inbox_mark", json!({"all":true,"read":true}))
        .await;
    drop(client);
    store.arm(None);
    let restored = review_open(&dir, store.clone()).await;
    #[cfg(not(feature = "turso"))]
    {
        let client = ReviewClient::ready(restored).await;
        let result = client
            .ok(
                "obj_create",
                json!({"space":"alpha","kind":"issue","title":"Recovered"}),
            )
            .await;
        let view = client
            .ok("obj_get", json!({"item":result["id"],"reviews":true}))
            .await;
        assert_eq!(view["review"]["mode"], "none");
    }
    #[cfg(feature = "turso")]
    no_review_offer(&restored);
    assert_eq!(store.all(REVIEW_MARKER, &[]).await.unwrap().len(), 1);
    assert_eq!(store.all(REVIEW_GUARDS, &[]).await.unwrap().len(), 3);
}

#[tokio::test]
async fn review_native_reopen_recovers_marker_and_repairs_only_damaged_guards() {
    let (dir, core) = core().await;
    let store = core.store.clone();
    let path = core.paths.database.clone();
    drop(core);
    let reopen = async || {
        let fresh = Engine::Sqlite.open(&path).unwrap();
        drop(review_open(&dir, fresh).await);
    };
    reopen().await;
    assert!(store.all(REVIEW_MARKER, &[]).await.unwrap().is_empty());
    assert!(store.all(REVIEW_GUARDS, &[]).await.unwrap().is_empty());
    for sql in [
        "CREATE TRIGGER unrelated AFTER INSERT ON obj_items BEGIN SELECT 1; END",
        "INSERT INTO obj_review_policy VALUES ('', 1)",
    ] {
        store.all(sql, &[]).await.unwrap();
    }
    reopen().await;
    let healthy = store.all(REVIEW_GUARDS, &[]).await.unwrap();
    assert_eq!(healthy.len(), 3);
    let version = "PRAGMA main.schema_version";
    let before = store.all(version, &[]).await.unwrap();
    reopen().await;
    assert_eq!(store.all(version, &[]).await.unwrap(), before);
    for sql in [
        "DELETE FROM obj_review_policy WHERE space = ''",
        "INSERT INTO obj_review_policy VALUES ('old', 2)",
        "DROP TRIGGER obj_review_guard_v1_insert",
        "DROP TRIGGER obj_review_guard_v1_settings",
        "DROP TRIGGER obj_review_guard_v1_done",
        "CREATE TRIGGER obj_review_guard_v1_settings BEFORE UPDATE OF settings ON obj_spaces BEGIN SELECT 1; END",
    ] {
        store.all(sql, &[]).await.unwrap();
    }
    let done = text(&healthy[0], "sql").unwrap();
    assert!(done.contains("BEFORE UPDATE OF state_cat"));
    for damaged in [
        done.replace("BEFORE UPDATE", "AFTER UPDATE"),
        done.replace("UPDATE OF state_cat", "UPDATE OF title"),
    ] {
        store
            .all("DROP TRIGGER IF EXISTS obj_review_guard_v1_done", &[])
            .await
            .unwrap();
        store.all(&damaged, &[]).await.unwrap();
        reopen().await;
        assert_eq!(store.all(REVIEW_MARKER, &[]).await.unwrap().len(), 1);
        assert_eq!(store.all(REVIEW_GUARDS, &[]).await.unwrap(), healthy);
    }
    let unrelated = "SELECT 1 FROM sqlite_master WHERE type = 'trigger' AND name = 'unrelated'";
    assert_eq!(store.all(unrelated, &[]).await.unwrap().len(), 1);
}

#[tokio::test]
async fn review_native_guards_check_legacy_statements_and_batch_rollback() {
    let (dir, core) = core().await;
    let store = core.store.clone();
    drop(core);
    let run = async |sql: &str| {
        store.all(sql, &[]).await.unwrap();
    };
    run("INSERT INTO obj_review_policy VALUES ('', 1)").await;
    drop(review_open(&dir, store.clone()).await);
    assert_eq!(store.all(REVIEW_GUARDS, &[]).await.unwrap().len(), 3);
    run(r#"INSERT INTO obj_spaces
        (id,slug,key,name,description,access,timezone,settings,states,next_number,seq,created_at,created_by)
        VALUES ('p','p','P','P','','private','UTC','{"review":{"mode":"required"}}','[]',1,0,1,'creator'),
               ('q','q','Q','Q','','private','UTC','{}','[]',1,0,1,'creator')"#).await;
    let insert = "INSERT INTO obj_items
        (id,space,number,kind,title,body,state_cat,priority,prio_rank,creator,path,depth,rank,created_at,updated_at,version)
        VALUES";
    run(&format!(
        "{insert}
        ('x','p',1,'issue','x','','unstarted',0,1,'creator','/x/',0,'a',1,1,1),
        ('y','p',2,'issue','y','','unstarted',0,1,'creator','/y/',0,'b',1,1,1),
        ('z','q',1,'issue','z','','completed',0,1,'creator','/z/',0,'a',1,1,1)"
    ))
    .await;
    let refused = async |sql: &str| {
        let err = store.all(sql, &[]).await.unwrap_err();
        assert!(
            err.to_string()
                .ends_with("review required: this store needs an engine with review support"),
            "{err}"
        );
    };
    for bad in [
        "{",
        "{}",
        r#"{"review":null}"#,
        r#"{"review":[]}"#,
        r#"{"review":1}"#,
    ] {
        refused(&format!(
            "UPDATE obj_spaces SET settings = '{bad}' WHERE id = 'p'"
        ))
        .await;
    }
    run("UPDATE obj_spaces SET settings = json_set(settings, '$.other', 1) WHERE id = 'p'").await;
    run("UPDATE obj_spaces SET settings = '{' WHERE id = 'q'").await;
    run("UPDATE obj_items SET state_cat = 'unstarted' WHERE id = 'z'").await;
    run("UPDATE obj_items SET state_cat = 'completed' WHERE id = 'z'").await;
    run("UPDATE obj_spaces SET settings = '{}' WHERE id = 'q'").await;
    refused(&format!(
        "{insert}
        ('n','p',3,'issue','n','','completed',0,1,'creator','/n/',0,'a',1,1,1)"
    ))
    .await;
    let close = "UPDATE obj_items SET state_cat = 'completed', version = 2 WHERE id = 'x'";
    let seq = "SELECT seq FROM obj_spaces WHERE id = 'p'";
    let batch: crate::store::StoreResult<()> = crate::store::transaction(store.clone(), async {
        run("UPDATE obj_spaces SET seq = 1 WHERE id = 'p'").await;
        refused(close).await;
        assert_eq!(integer(&store.all(seq, &[]).await?[0], "seq"), Some(1));
        Err(crate::store::StoreError::Database("abort batch".into()))
    })
    .await;
    assert!(batch.is_err());
    assert_eq!(
        integer(&store.all(seq, &[]).await.unwrap()[0], "seq"),
        Some(0)
    );
    for sql in [
        "INSERT INTO obj_reviews
         (id,space,item,requested_by,reviewer,reviewer_controller,version,material,generation,request_seq,requested_at,state)
         VALUES ('r','p','x','creator','peer','peer',1,'m',1,1,1,'requested')",
        "UPDATE obj_reviews SET state = 'approved', item = 'y'",
        "UPDATE obj_reviews SET item = 'x', used_version = 3",
    ] {
        run(sql).await;
        refused(close).await;
    }
    crate::store::transaction(store.clone(), async {
        run("UPDATE obj_reviews SET used_version = 2").await;
        run("UPDATE obj_items SET state_cat = 'canceled' WHERE id = 'x'").await;
        refused(close).await;
        run("UPDATE obj_items SET state_cat = 'unstarted', archived_at = 1 WHERE id = 'x'").await;
        refused(close).await;
        run("UPDATE obj_items SET archived_at = NULL WHERE id = 'x'").await;
        run(close).await;
        Ok::<_, crate::store::StoreError>(())
    })
    .await
    .unwrap();
    crate::store::transaction(store.clone(), async {
        run("UPDATE obj_reviews SET item = 'y', used_version = NULL").await;
        run("UPDATE obj_items SET state_cat = 'completed', version = version + 1").await;
        run("UPDATE obj_reviews SET used_version = 2").await;
        Ok::<_, crate::store::StoreError>(())
    })
    .await
    .unwrap();
    let rows = store
        .all(
            "SELECT version FROM obj_items WHERE state_cat = 'completed' ORDER BY id",
            &[],
        )
        .await
        .unwrap();
    assert_eq!(rows.len(), 3);
    assert_eq!(integer(&rows[0], "version"), Some(3));
    assert_eq!(integer(&rows[1], "version"), Some(2));
}

const REVIEW_ENGINES: &[Engine] = &[
    Engine::Sqlite,
    #[cfg(feature = "turso")]
    Engine::Turso,
];

struct ReviewHub {
    client: ReviewClient,
    bridge: Arc<crate::bridge::Bridge>,
    calls: Shared<Vec<String>>,
    frames: tokio::sync::mpsc::UnboundedSender<tokio_tungstenite::tungstenite::Message>,
    socket: tokio::task::JoinHandle<()>,
}

impl Drop for ReviewHub {
    fn drop(&mut self) {
        self.bridge.stop();
        self.socket.abort();
    }
}

impl ReviewHub {
    async fn notice(&self, method: &str, params: Value) {
        use std::time::Duration;
        use tokio_tungstenite::tungstenite::Message;

        assert!(offers_org_reviews(&self.client).await);
        let frame = json!({"jsonrpc":"2.0","method":method,"params":params});
        self.frames.send(Message::text(frame.to_string())).unwrap();
        tokio::time::timeout(Duration::from_secs(10), async {
            while self.bridge.objective_route().is_some() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("hub notice");
        assert!(!offers_org_reviews(&self.client).await);
        check_disconnected(&self.client, "the hub is not connected; try again").await;
        assert!(super::locked(&self.calls).is_empty());
    }

    async fn close(&self, code: u16, expected: &str) {
        use std::time::Duration;
        use tokio_tungstenite::tungstenite::{Message, protocol::CloseFrame};

        self.frames
            .send(Message::Close(Some(CloseFrame {
                code: code.into(),
                reason: "ended".into(),
            })))
            .unwrap();
        tokio::time::timeout(Duration::from_secs(10), async {
            while self.bridge.status()["last_error"].is_null() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("hub disconnected");
        assert_eq!(self.bridge.status()["last_error"], expected);
        assert!(!self.bridge.objectives());
        assert!(!offers_org_reviews(&self.client).await);
        let message = format!("the hub is not connected ({expected}); try again");
        check_disconnected(&self.client, &message).await;
    }
}

async fn check_disconnected(client: &ReviewClient, message: &str) {
    let error = client
        .call("obj_reviews", json!({"home":"org"}))
        .await
        .unwrap_err();
    assert_eq!(super::code_of(&error), ErrorCode::Unavailable);
    assert_eq!(error.message, message);
    let detail = Value::Object(error.data.unwrap().extra);
    assert_eq!(detail, json!({"retry_after":5}));
}

fn review_hello() -> Value {
    json!({"capabilities":["objectives","objectives.wake","objectives.reviews"]})
}

async fn review_hub(engine: Engine, hello: Value) -> ReviewHub {
    review_hub_with_mirror(engine, hello, true).await
}

async fn review_hub_with_mirror(engine: Engine, mut hello: Value, mirror: bool) -> ReviewHub {
    use crate::bridge::{Bridge, BridgeConfig};
    use futures_util::{SinkExt, StreamExt};
    use std::time::Duration;
    use tokio_tungstenite::tungstenite::Message;

    let (_dir, mut core) = core_with(engine).await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    if hello["account"].is_null() {
        hello["account"] = json!("org");
    }
    hello["others"] = json!([]);
    hello["endpoints"] = json!([]);
    let calls = Shared::<Vec<String>>::default();
    let traffic = calls.clone();
    let (frames, mut outgoing) = tokio::sync::mpsc::unbounded_channel();
    let socket = tokio::spawn(async move {
        let (socket, _) = listener.accept().await.unwrap();
        let mut ws = tokio_tungstenite::accept_async(socket).await.unwrap();
        loop {
            let frame = tokio::select! {
                Some(message) = outgoing.recv() => {
                    let close = matches!(message, Message::Close(_));
                    ws.send(message).await.unwrap();
                    if close {
                        break;
                    }
                    continue;
                }
                frame = ws.next() => frame,
            };
            let Some(Ok(frame)) = frame else { break };
            let Message::Text(body) = frame else {
                continue;
            };
            let request: Value = serde_json::from_str(body.as_str()).unwrap();
            if !request["id"].is_u64() {
                continue;
            }
            let result = match request["method"].as_str() {
                Some("hello") => hello.clone(),
                Some("obj_forward") => {
                    let forward = &request["params"];
                    assert_eq!(forward["from"], "");
                    assert_eq!(forward["tty"], true);
                    let method = forward["method"].as_str().unwrap();
                    super::locked(&traffic).push(method.to_owned());
                    json!({"served":"org","params":forward["params"]})
                }
                _ => json!({}),
            };
            let reply = json!({"jsonrpc":"2.0","id":request["id"],"result":result});
            ws.send(Message::text(reply.to_string())).await.unwrap();
        }
    });
    let mut config = BridgeConfig::new(&url, "desk", Some("fixture".into()));
    config.backoff_min = Duration::from_secs(60);
    if !mirror {
        config.mirror.clear();
    }
    let bridge = Bridge::attach(config, &mut core);
    let client = ReviewClient::new(core).await;
    bridge.spawn(client.shared.clone());
    tokio::time::timeout(Duration::from_secs(10), async {
        while !bridge.connected() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        bridge.outbox_flushed().await.unwrap();
    })
    .await
    .expect("hub handshake");
    ReviewHub {
        client,
        bridge,
        calls,
        frames,
        socket,
    }
}

async fn review_parts(client: &ReviewClient) -> Vec<Value> {
    let hello = client.shared.lock().await.hello_result(Value::Null, None);
    hello["capabilities"].as_array().unwrap().clone()
}

async fn offers_org_reviews(client: &ReviewClient) -> bool {
    review_parts(client)
        .await
        .contains(&json!("objectives.reviews.org"))
}

fn review_inputs() -> Vec<(&'static str, Value)> {
    let tree = json!({"and":[{"not":{"or":[{"field":"reviewer","op":"null"}]}}]});
    vec![
        ("obj_reviews", json!({"item":"ALP-1","limit":2})),
        (
            "obj_review_request",
            json!({"item":"ALP-1","reviewer":"mb_peer","if_version":3,"if_material":"hash",
                   "if_review":null,"request_note":"check this","client_id":"request"}),
        ),
        (
            "obj_review_decide",
            json!({"item":"ALP-1","review":"rev_1","decision":"approved",
                   "comment":"checked","client_id":"decision"}),
        ),
        ("obj_get", json!({"reviews":false})),
        ("obj_items", json!({"reviews":true})),
        ("obj_context", json!({"reviews":null})),
        ("obj_space_create", json!({"settings":{"review":null}})),
        (
            "obj_space_create",
            json!({"settings":{"review":{"mode":"required","reviewer":"human"}}}),
        ),
        (
            "obj_space_update",
            json!({"set":{"settings":{"review":{"mode":"none"}}}}),
        ),
        ("obj_items", json!({"filter":"-review:approved,dismissed"})),
        ("obj_items", json!({"filter":"review:pending"})),
        ("obj_items", json!({"filter":tree})),
        ("obj_items", json!({"filter":{"field":"review"}})),
        ("obj_put", json!({"type":"view","filter":"has:reviewer"})),
        ("obj_put", json!({"type":"view","filter":tree})),
    ]
}

fn review_controls(home: &str) -> Vec<(&'static str, Value)> {
    let space = format!("{home}/alpha");
    vec![
        (
            "obj_batch",
            json!({"ops":[
                {"method":"obj_create","params":{
                    "space":space,"title":"review:approved","kind":"issue","body":"reviews"
                }},
                {"method":"obj_update","params":{"item":"$0","set":{"state":"done"}}}
            ]}),
        ),
        (
            "obj_batch",
            json!({"ops":[
                {"method":"obj_space_create","params":{"slug":"alpha","key":"ALP"}},
                {"method":"obj_space_update","params":{
                    "space":"$0","set":{"settings":"$0.settings"}
                }}
            ]}),
        ),
        (
            "obj_put",
            json!({"space":space,"type":"view","name":"reviews","filter":"\"review:approved\""}),
        ),
        (
            "obj_items",
            json!({"space":space,"q":"review:approved","view":"viw_saved"}),
        ),
        ("obj_put", json!({"type":"link","filter":"review:approved"})),
        ("obj_get", json!({"settings":{"review":null}})),
        ("obj_space_update", json!({"settings":{"review":null}})),
        ("obj_items", json!({"filter":{"field":"$0.name"}})),
    ]
}

async fn check_forwarded(
    client: &ReviewClient,
    home: &str,
    inputs: Vec<(&'static str, Value)>,
) -> Vec<&'static str> {
    let mut methods = Vec::new();
    for (method, args) in inputs {
        let mut routed = args.clone();
        routed["home"] = json!(home);
        let result = client.ok(method, routed).await;
        assert_eq!(result["served"], home, "{method}");
        assert_eq!(result["params"], args, "{method}");
        methods.push(method);
    }
    methods
}

async fn forward_reviews(client: &ReviewClient, home: &str) -> Vec<&'static str> {
    let mut inputs = review_inputs();
    inputs.push((
        "obj_batch",
        json!({"ops":[
            {"method":"obj_review_request","params":{"item":"ALP-1","if_review":null}},
            {"method":"obj_review_decide","params":{
                "item":"ALP-1","review":"$0.id","decision":"approved"
            }}
        ]}),
    ));
    inputs.extend(review_controls(home));
    check_forwarded(client, home, inputs).await
}

#[tokio::test]
async fn a_capable_hub_receives_review_calls_and_options_unchanged() {
    for &engine in REVIEW_ENGINES {
        let hub = review_hub(engine, review_hello()).await;
        let client = &hub.client;
        assert!(hub.bridge.objectives());
        assert!(offers_org_reviews(client).await);
        let err = client.call("obj_forward", json!({})).await.unwrap_err();
        assert_eq!(super::code_of(&err), ErrorCode::Unauthorized);
        let observer = {
            let mut core = client.shared.lock().await;
            let observer = core.state.connect();
            core.state.bind(observer, None, Mode::Observer);
            observer
        };
        let err = client
            .call_as(observer, "obj_review_request", json!({"home":"org"}))
            .await
            .unwrap_err();
        assert_eq!(super::code_of(&err), ErrorCode::Unauthorized);
        let methods = forward_reviews(client, "org").await;
        assert_eq!(*super::locked(&hub.calls), methods);
        let provider = Shared::default();
        let external = super::external::review_provider(provider.clone(), true).await;
        client.shared.lock().await.obj.external = Some(external);
        let history = client
            .ok("obj_reviews", json!({"item":"org/alpha/ALP-1"}))
            .await;
        assert_eq!(history["served"], "org");
        assert!(super::locked(&provider).is_empty());
        let history = client.ok("obj_reviews", json!({"item":"ALP-1"})).await;
        assert_eq!(history["served"], "local");
    }
}

async fn check_hub_refusal(
    client: &ReviewClient,
    method: &str,
    mut args: Value,
    code: ErrorCode,
    message: &str,
    op: Option<usize>,
) {
    args["home"] = json!("org");
    check_refusal(client, method, args, code, message, op).await;
}

async fn check_refusal(
    client: &ReviewClient,
    method: &str,
    args: Value,
    code: ErrorCode,
    message: &str,
    op: Option<usize>,
) {
    let error = client.call(method, args).await.expect_err(method);
    let number = match code {
        ErrorCode::MethodNotFound => -32601,
        ErrorCode::InvalidParams => -32602,
        _ => -32000,
    };
    assert_eq!(error.code, number, "{method}");
    let data = error.data.unwrap();
    assert_eq!(data.code, code, "{method}");
    let expected = match op {
        Some(i) => format!("op {i}: {message}"),
        None => message.to_owned(),
    };
    assert_eq!(error.message, expected, "{method}");
    let detail = op.map_or_else(|| json!({}), |i| json!({"op":i}));
    assert_eq!(Value::Object(data.extra), detail, "{method}");
}

async fn local_review_item(client: &ReviewClient) -> Value {
    client
        .ok("obj_space_create", json!({"slug":"alpha","key":"ALP"}))
        .await;
    let item = client
        .ok(
            "obj_create",
            json!({"space":"alpha","kind":"issue","title":"One"}),
        )
        .await;
    assert_eq!(item["short_id"], "ALP-1");
    item
}

async fn check_home(client: &ReviewClient, method: &str, args: Value, expected: Home) {
    let core = client.shared.lock().await;
    let home = call_home(&core, method, &params(args)).await.unwrap();
    assert_eq!(home, Some(expected), "{method}");
}

#[tokio::test]
async fn only_review_methods_require_a_home_for_a_local_short_id_on_a_capable_link() {
    let ambiguous = "ambiguous item in local and org (org), qualify the item or pass home";
    for &engine in REVIEW_ENGINES {
        let hub = review_hub(engine, review_hello()).await;
        let client = &hub.client;
        let item = local_review_item(client).await;
        for method in ["obj_reviews", "obj_review_request", "obj_review_decide"] {
            check_refusal(
                client,
                method,
                json!({"item":" ALP-1 "}),
                ErrorCode::InvalidParams,
                ambiguous,
                None,
            )
            .await;
            let batch = json!({"ops":[
                {"method":"obj_create","params":{"space":"org/alpha"}},
                {"method":method,"params":{"item":"ALP-1","review":"$0.id"}}
            ]});
            check_refusal(
                client,
                "obj_batch",
                batch,
                ErrorCode::InvalidParams,
                ambiguous,
                Some(1),
            )
            .await;
        }
        let got = client.ok("obj_get", json!({"item":"ALP-1"})).await;
        assert_eq!(got["id"], item["id"]);
        for args in [
            json!({"item":item["id"]}),
            json!({"item":"local/alpha/ALP-1"}),
            json!({"item":"me/alpha/ALP-1"}),
            json!({"item":"ALP-1","home":"local"}),
            json!({"item":"ALP-2","home":"local"}),
        ] {
            check_home(client, "obj_reviews", args, Home::Local).await;
        }
        assert!(super::locked(&hub.calls).is_empty());
        for args in [
            json!({"item":"ALP-1","home":"org"}),
            json!({"item":"ALP-2"}),
            json!({"item":"org/alpha/ALP-1","home":"local"}),
        ] {
            let got = client.ok("obj_reviews", args).await;
            assert_eq!(got["served"], "org");
        }
        hub.bridge.stop();
        let other = json!({"item":"other/alpha/ALP-1"});
        check_home(client, "obj_reviews", other, Home::Org).await;
        check_refusal(
            client,
            "obj_reviews",
            json!({"item":"ALP-1"}),
            ErrorCode::InvalidParams,
            ambiguous,
            None,
        )
        .await;
    }
}

#[tokio::test]
async fn review_home_checks_qualified_items_and_inherits_only_from_the_item_or_batch() {
    for &engine in REVIEW_ENGINES {
        let hub = review_hub(engine, review_hello()).await;
        let client = &hub.client;
        for (item, code, message) in [
            (
                "local/alpha/ALP-1",
                ErrorCode::InvalidParams,
                "a local item cannot have an org home",
            ),
            (
                "other/alpha/ALP-1",
                ErrorCode::NotFound,
                "unknown objectives home",
            ),
        ] {
            let args = json!({"item":item,"home":"org"});
            check_refusal(client, "obj_reviews", args.clone(), code, message, None).await;
            let batch = json!({"ops":[{"method":"obj_review_request","params":args}]});
            check_refusal(client, "obj_batch", batch, code, message, Some(0)).await;
        }
        assert!(super::locked(&hub.calls).is_empty());
        let local = json!({"home":"org","ops":[
            {"method":"obj_review_request","params":{"item":"local/alpha/ALP-1"}}
        ]});
        check_home(client, "obj_batch", local, Home::Local).await;
        let batch = json!({"home":"local","ops":[
            {"method":"obj_create","params":{"space":"org/alpha"}},
            {"method":"obj_review_request","params":{"item":"$0.id"}}
        ]});
        assert_eq!(client.ok("obj_batch", batch).await["served"], "org");
        let hub = review_hub(engine, json!({"capabilities":["objectives"]})).await;
        local_review_item(&hub.client).await;
        let args = json!({"item":"ALP-1"});
        check_home(&hub.client, "obj_reviews", args, Home::Local).await;
    }
}

#[tokio::test]
async fn an_account_that_is_a_local_alias_needs_an_explicit_review_home() {
    let message = "the account is also a local alias, qualify the item with local/ or pass home";
    for &engine in REVIEW_ENGINES {
        let mut hello = review_hello();
        hello["account"] = json!(super::HUMAN_NAME);
        let hub = review_hub(engine, hello).await;
        let client = &hub.client;
        let item = format!("{}/alpha/ALP-1", super::HUMAN_NAME);
        check_refusal(
            client,
            "obj_reviews",
            json!({"item":item}),
            ErrorCode::InvalidParams,
            message,
            None,
        )
        .await;
        let batch = json!({"ops":[{"method":"obj_review_decide","params":{"item":item}}]});
        check_hub_refusal(
            client,
            "obj_batch",
            batch,
            ErrorCode::InvalidParams,
            message,
            Some(0),
        )
        .await;
        let args = json!({"item":item,"home":"local"});
        check_home(client, "obj_reviews", args, Home::Local).await;
        let args = json!({"item":item,"home":"org"});
        assert_eq!(client.ok("obj_reviews", args).await["served"], "org");
    }
}

#[tokio::test]
async fn a_legacy_hub_checks_review_support_before_the_senders_mirror() {
    for &engine in REVIEW_ENGINES {
        let hello = json!({"capabilities":["objectives"]});
        let hub = review_hub_with_mirror(engine, hello, false).await;
        let client = &hub.client;
        check_hub_refusal(
            client,
            "obj_reviews",
            json!({}),
            ErrorCode::MethodNotFound,
            "the hub does not serve obj_reviews",
            None,
        )
        .await;
        check_hub_refusal(
            client,
            "obj_get",
            json!({"reviews":false}),
            ErrorCode::InvalidParams,
            "the hub does not support review options",
            None,
        )
        .await;
        check_hub_refusal(
            client,
            "obj_get",
            json!({}),
            ErrorCode::PolicyRefused,
            "local/ is not mirrored to the hub (the bridge's mirror selectors), so it can't reach the org's objectives",
            None,
        )
        .await;
        assert!(super::locked(&hub.calls).is_empty());
    }
}

#[tokio::test]
async fn a_legacy_hub_gets_no_review_inputs_and_refusals_name_the_first_batch_op() {
    for &engine in REVIEW_ENGINES {
        let hub = review_hub(engine, json!({"capabilities":["objectives"]})).await;
        let client = &hub.client;
        assert!(!offers_org_reviews(client).await);
        for (method, args) in review_inputs() {
            let (code, message) = if method.starts_with("obj_review") {
                (
                    ErrorCode::MethodNotFound,
                    format!("the hub does not serve {method}"),
                )
            } else {
                (
                    ErrorCode::InvalidParams,
                    "the hub does not support review options".to_owned(),
                )
            };
            let batch = json!({"ops":[
                {"method":"obj_create","params":{"space":"alpha","title":"one"}},
                {"method":method,"params":args},
                {"method":"obj_reviews","params":{"item":"$0"}}
            ]});
            check_hub_refusal(client, method, args, code, &message, None).await;
            check_hub_refusal(client, "obj_batch", batch, code, &message, Some(1)).await;
        }
        check_hub_refusal(
            client,
            "obj_batch",
            json!({"ops":[{"method":"obj_update"},{"method":"obj_batch","params":{"ops":[]}}]}),
            ErrorCode::InvalidParams,
            "a batch cannot contain another batch",
            Some(1),
        )
        .await;
        assert!(super::locked(&hub.calls).is_empty());
        let methods = check_forwarded(client, "org", review_controls("org")).await;
        assert_eq!(*super::locked(&hub.calls), methods);
    }
}

#[tokio::test]
async fn hub_review_requires_all_three_parts_and_a_valid_v1_binding() {
    let mut malformed = review_hello();
    malformed["grant_maps"] = json!({"version":1,"binding":"bad"});
    for hello in [
        json!({"capabilities":["objectives","objectives.reviews"]}),
        json!({"capabilities":["objectives","objectives.wake"]}),
        malformed,
    ] {
        let hub = review_hub(Engine::Sqlite, hello).await;
        assert!(!offers_org_reviews(&hub.client).await);
        check_hub_refusal(
            &hub.client,
            "obj_reviews",
            json!({}),
            ErrorCode::MethodNotFound,
            "the hub does not serve obj_reviews",
            None,
        )
        .await;
        assert!(super::locked(&hub.calls).is_empty());
    }
}

#[tokio::test]
async fn org_calls_without_an_objectives_hello_keep_the_same_refusal_across_disconnects() {
    use crate::bridge::{Bridge, BridgeConfig};

    let message = "the hub does not serve objectives; local spaces are local/<space>";
    for &engine in REVIEW_ENGINES {
        let (_dir, mut core) = core_with(engine).await;
        let config = BridgeConfig::new("http://localhost:7", "desk", Some("fixture".into()));
        let bridge = Bridge::attach(config, &mut core);
        assert!(!bridge.connected());
        let client = ReviewClient::new(core).await;
        let parts = json!({"capabilities":["objectives.wake","objectives.reviews"]});
        let hub = review_hub(engine, parts).await;
        assert!(!offers_org_reviews(&hub.client).await);
        for client in [&client, &hub.client] {
            for method in ["obj_reviews", "obj_get"] {
                check_hub_refusal(
                    client,
                    method,
                    json!({}),
                    ErrorCode::Unavailable,
                    message,
                    None,
                )
                .await;
            }
        }
        hub.bridge.stop();
        check_hub_refusal(
            &hub.client,
            "obj_reviews",
            json!({}),
            ErrorCode::Unavailable,
            message,
            None,
        )
        .await;
        assert!(super::locked(&hub.calls).is_empty());
        local_review_item(&client).await;
        check_refusal(
            &client,
            "obj_reviews",
            json!({"item":"ALP-1"}),
            ErrorCode::InvalidParams,
            "ambiguous item in local and org, qualify the item or pass home",
            None,
        )
        .await;
    }
}

#[tokio::test]
async fn rollout_and_reasonless_revocation_withdraw_the_route_before_close() {
    for &engine in REVIEW_ENGINES {
        let hub = review_hub(engine, review_hello()).await;
        hub.notice("rollout", json!({"id":"r1"})).await;
        assert!(!hub.bridge.objectives());
        for params in [json!({}), json!({"reason":false})] {
            let hub = review_hub(engine, review_hello()).await;
            hub.notice("revoked", params).await;
            assert!(!hub.bridge.objectives());
            hub.close(1008, "revoked or unauthorized: ended").await;
        }
    }
}

#[tokio::test]
async fn an_empty_revocation_reason_survives_a_policy_close() {
    for &engine in REVIEW_ENGINES {
        let hub = review_hub(engine, review_hello()).await;
        hub.notice("revoked", json!({"reason":""})).await;
        hub.close(1008, "revoked or unauthorized: ").await;
    }
}

#[tokio::test]
async fn disconnect_drops_the_hub_parts_and_org_review_offer() {
    use std::sync::atomic::Ordering;

    for &engine in REVIEW_ENGINES {
        let mut hello = review_hello();
        hello["grant_maps"] = json!({"version":1.0,"binding":format!("b_{:032x}", 1)});
        let hub = review_hub(engine, hello).await;
        let served = hub.client.shared.lock().await.obj.served.clone();
        served.store(false, Ordering::SeqCst);
        assert!(!offers_org_reviews(&hub.client).await);
        served.store(true, Ordering::SeqCst);
        assert!(offers_org_reviews(&hub.client).await);
        hub.close(1000, "disconnected (1000 ended)").await;
    }
}

#[tokio::test]
async fn the_http_provider_owns_review_calls_but_never_supplies_the_org_offer() {
    for &engine in REVIEW_ENGINES {
        for reviews in [true, false] {
            let (_dir, mut core) = core_with(engine).await;
            let calls = Shared::default();
            let external = super::external::review_provider(calls.clone(), reviews).await;
            core.obj.external = Some(external);
            assert!(!core.obj.local_review_writer());
            let client = ReviewClient::new(core).await;
            let parts = review_parts(&client).await;
            assert!(parts.contains(&json!("objectives.wake")));
            assert_eq!(parts.contains(&json!("objectives.reviews")), reviews);
            assert!(!parts.contains(&json!("objectives.reviews.org")));
            let mut expected = vec!["/principals"];
            expected.extend(forward_reviews(&client, "local").await);
            let watch = client.ok("obj_watch", json!({})).await;
            assert_eq!(watch["watching"], json!(["local/alpha"]));
            expected.push("obj_spaces");
            assert_eq!(*super::locked(&calls), expected);
        }
    }
}

async fn watched_items(
    core: &mut Core,
    titles: &[&str],
) -> (tokio::sync::mpsc::UnboundedReceiver<Value>, Vec<i64>) {
    let (conn, _) = sender(core).await;
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    core.state.connections.get_mut(&conn).expect("watch").events = Some(tx);
    core.obj.watch.insert(conn, super::Watch::All);
    let steward = core.obj_conn_caller(conn).await.expect("caller");
    for title in titles {
        core.obj_call(
            &steward,
            "obj_create",
            params(json!({"space": "scp", "kind": "issue", "title": title})),
        )
        .await
        .expect("item");
    }
    let seqs: Vec<_> = super::locked(&core.obj.outbox)
        .events
        .iter()
        .map(|e| e.seq)
        .collect();
    assert_eq!(seqs.len(), titles.len());
    (rx, seqs)
}

#[tokio::test]
async fn a_failed_event_lookup_keeps_the_middle_event_and_the_rest_in_order() {
    let (_dir, failing, mut core) = failing_core().await;
    let (mut rx, seqs) = watched_items(&mut core, &["one", "two", "three"]).await;
    *super::locked(&failing.once) = Some(("SELECT id FROM obj_events", SqlValue::Int(seqs[1])));
    core.obj_flush().await;
    assert_eq!(rx.try_recv().expect("first")["params"]["seq"], seqs[0]);
    assert!(rx.try_recv().is_err());
    core.obj_flush().await;
    core.obj_flush().await;
    assert_eq!(rx.try_recv().expect("second")["params"]["seq"], seqs[1]);
    assert_eq!(rx.try_recv().expect("third")["params"]["seq"], seqs[2]);
    assert!(rx.try_recv().is_err());
}

#[tokio::test]
async fn a_failed_flush_retries_without_another_request() {
    let (_dir, failing, mut core) = failing_core().await;
    let (mut rx, seqs) = watched_items(&mut core, &["next"]).await;
    *super::locked(&failing.once) = Some(("SELECT id FROM obj_events", SqlValue::Int(seqs[0])));
    let shared = Arc::new(tokio::sync::Mutex::new(core));
    {
        let mut core = shared.lock().await;
        super::spawn(&shared, &mut core);
        core.obj_flush().await;
        assert!(rx.try_recv().is_err());
    }
    let frame = tokio::time::timeout(std::time::Duration::from_secs(10), rx.recv())
        .await
        .expect("retry")
        .expect("frame");
    assert_eq!(frame["params"]["seq"], seqs[0]);
}

#[tokio::test]
async fn closing_skips_pending_and_new_flush_retries() {
    let (_dir, failing, mut core) = failing_core().await;
    let (mut rx, seqs) = watched_items(&mut core, &["next"]).await;
    *super::locked(&failing.once) = Some(("SELECT id FROM obj_events", SqlValue::Int(seqs[0])));
    let shared = Arc::new(tokio::sync::Mutex::new(core));
    let mut core = shared.lock().await;
    super::spawn(&shared, &mut core);
    core.obj_flush().await;
    assert!(core.obj.retry_armed);
    core.state.closing = true;
    core.retry_obj_flush().await;
    assert!(rx.try_recv().is_err());
    assert_eq!(super::locked(&core.obj.outbox).events.len(), 1);
    core.arm_obj_retry();
    assert!(!core.obj.retry_armed);
}

#[tokio::test]
async fn only_the_persistently_failing_event_is_dropped() {
    use std::time::Duration;

    let (_dir, failing, mut core) = failing_core().await;
    let (mut rx, seqs) = watched_items(&mut core, &["first", "next"]).await;
    let start = tokio::time::Instant::now();
    failing.arm(Some("SELECT id FROM obj_events"));
    for i in 0..20 {
        core.obj_flush_with_clock(|| start + Duration::from_millis(i * 50))
            .await;
    }
    assert_eq!(super::locked(&core.obj.outbox).events.len(), 2);
    failing.arm(None);
    for seconds in 1..20 {
        assert!(rx.try_recv().is_err());
        *super::locked(&failing.once) = Some(("SELECT id FROM obj_events", SqlValue::Int(seqs[0])));
        core.obj_flush_with_clock(|| start + Duration::from_secs(seconds))
            .await;
    }
    assert_eq!(rx.try_recv().expect("next")["params"]["seq"], seqs[1]);
    assert!(rx.try_recv().is_err());
    assert_eq!(super::locked(&core.obj.outbox).marks(), [0; 3]);
}

#[tokio::test]
async fn a_failed_fleet_lookup_neither_delays_nor_repeats_the_wake() {
    use futures_util::FutureExt;

    let (_dir, failing, mut core) = failing_core().await;
    let (conn, _) = sender(&mut core).await;
    let steward = core.obj_conn_caller(conn).await.expect("caller");
    core.obj_call(
        &steward,
        "obj_create",
        params(json!({"space": "scp", "kind": "issue", "title": "next", "agent": "local/alice"})),
    )
    .await
    .expect("item");
    let watcher = core.state.connections.get_mut(&conn).expect("watch");
    watcher.mode = Mode::Human { tty: false };
    watcher.watching = true;
    let waiter = core.state.waiter("ep_alice");
    let wake = waiter.notified();
    // The first endpoint snapshot finds the wake root, the second checks fleet visibility.
    *super::locked(&failing.fault) = Some(Fault {
        prefix: "DELETE FROM endpoints_touched".into(),
        skip: 1,
        after: false,
        host: None,
    });
    core.obj_flush().await;
    assert!(wake.now_or_never().is_some());
    assert_eq!(super::locked(&core.obj.outbox).deliveries.len(), 1);
    let again = waiter.notified();
    failing.arm(None);
    core.obj_flush().await;
    assert!(again.now_or_never().is_none());
    assert_eq!(super::locked(&core.obj.outbox).marks(), [0; 3]);
}

#[tokio::test]
async fn a_failed_delivery_lookup_keeps_the_wake_and_the_events_behind_it() {
    let (_dir, failing, mut core) = failing_core().await;
    let (conn, _) = sender(&mut core).await;
    let steward = core.obj_conn_caller(conn).await.expect("caller");
    core.obj_call(
        &steward,
        "obj_create",
        params(json!({"space": "scp", "kind": "issue", "title": "next", "agent": "local/alice"})),
    )
    .await
    .expect("item");
    let queued = super::locked(&core.obj.outbox).marks();
    assert_eq!(queued[0], 1);
    assert!(queued[1] > 0);
    for lookup in [
        "SELECT 1 AS y FROM messages",
        "DELETE FROM endpoints_touched",
    ] {
        failing.arm(Some(lookup));
        core.obj_flush().await;
        assert_eq!(super::locked(&core.obj.outbox).marks(), queued);
    }
    failing.arm(None);
    core.obj_flush().await;
    assert_eq!(super::locked(&core.obj.outbox).marks(), [0; 3]);
}

#[tokio::test]
async fn a_failed_chat_lookup_keeps_the_start_for_the_next_flush() {
    let (_dir, failing, mut core) = failing_core().await;
    let (conn, item) = sender(&mut core).await;
    let steward = core.obj_conn_caller(conn).await.expect("caller");
    core.obj_call(&steward, "obj_chat_start", params(json!({"item": item})))
        .await
        .expect("chat");
    failing.arm(Some("SELECT 1 AS y FROM obj_chats"));
    core.obj_flush().await;
    assert_eq!(super::locked(&core.obj.outbox).chats.len(), 1);
    failing.arm(None);
    core.obj_flush().await;
    assert!(super::locked(&core.obj.outbox).chats.is_empty());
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
async fn a_provider_event_that_archives_an_open_item_clears_its_objective() {
    let (_dir, mut core) = core().await;
    let human = core.human_id().await.expect("human").expect("human id");
    let provider = Arc::new(GateProvider::default());
    let external = Arc::new(super::external::External::new(provider.clone(), None));
    core.obj.external = Some(external.clone());
    core.store
        .all(
            "UPDATE endpoints SET objective = ? WHERE id = ?",
            &[
                SqlValue::Text(
                    json!({"item": "obj_1", "short_id": "SCP-1", "address": "local/scp/SCP-1"})
                        .to_string(),
                ),
                SqlValue::Text(human.clone()),
            ],
        )
        .await
        .expect("objective");
    let org = json!({"item": "obj_1", "short_id": "W-1", "address": "acme/work/W-1"});
    core.store
        .all(
            "INSERT INTO endpoints (id, handle, kind, created_at, objective, obj_spend)
             VALUES ('ep_org', 'org', 'agent', 1, ?, 'g_current')",
            &[SqlValue::Text(org.to_string())],
        )
        .await
        .unwrap();
    let archived_at = "2026-12-10T00:00:00.000Z";
    let frame = serde_json::from_value::<scp_objectives::ObjProviderFrame>(json!({
        "type": "event",
        "space": "local/scp",
        "seq": 2,
        "event": {"id": "evt_2", "space": "spc_1", "seq": 2, "at": "2026-12-10T00:00:00.000Z", "actor": human, "item": "obj_1", "type": "archived", "changes": null, "record": null, "summary": "archived"},
        "item": {"id": "obj_1", "state_category": "started", "archived_at": archived_at},
        "readers": [],
    }))
    .expect("frame");
    assert!(
        external
            .process(&mut core, super::external::Event::Frame(0, Box::new(frame)))
            .await
    );
    let jobs = core.obj_jobs_due(50).await.expect("due");
    assert_eq!(jobs.len(), 1);
    assert_eq!(jobs[0].1, "grant_recheck");
    assert_eq!(jobs[0].2, json!({"item": "obj_1", "endpoint": human}));
    let shared = Arc::new(tokio::sync::Mutex::new(core));
    *super::locked(&provider.next) = Some(Ok(json!({
        "agent": human, "state_category": "started", "archived_at": archived_at
    })));
    provider.go.notify_one();
    external.jobs(&shared).await;
    assert!(super::locked(&provider.next).is_none());
    let core = shared.lock().await;
    let rows = core
        .store
        .all(
            "SELECT objective FROM endpoints WHERE id = ?",
            &[SqlValue::Text(human)],
        )
        .await
        .expect("row");
    assert_eq!(text(&rows[0], "objective"), None);
    let row = core.must_endpoint("ep_org").await.unwrap();
    assert_eq!(text(&row, "objective"), Some(org.to_string().as_str()));
    assert!(core.obj_objective_view(&row).await.unwrap().is_none());
}

#[tokio::test]
async fn archiving_an_open_item_clears_its_objective_only_after_a_recheck() {
    let (shared, provider, external) = grant_jobs().await;
    provider.go.notify_one();
    external.jobs(&shared).await;

    let archived_at = "2026-12-10T00:00:00.000Z";
    let mut archive = item_frame("archived", Value::Null);
    archive
        .item
        .as_mut()
        .expect("item")
        .insert("archived_at".into(), json!(archived_at));
    let frame = scp_objectives::ObjProviderFrame::Event(archive);
    {
        let mut core = shared.lock().await;
        let before = core.must_endpoint("ep_w").await.expect("row");
        let mapped = text(&before, "objective").expect("mapped grant");
        assert!(
            external
                .process(&mut core, super::external::Event::Frame(0, Box::new(frame)))
                .await
        );
        let row = core.must_endpoint("ep_w").await.expect("row");
        assert_eq!(text(&row, "objective"), Some(mapped));
        let jobs = core.obj_jobs_due(50).await.expect("due");
        assert_eq!(jobs.len(), 1);
        assert_eq!(jobs[0].1, "grant_recheck");
    }

    *super::locked(&provider.next) = Some(Ok(json!({
        "agent": "ep_w", "state_category": "started", "archived_at": archived_at
    })));
    provider.go.notify_one();
    external.jobs(&shared).await;
    assert!(super::locked(&provider.next).is_none());
    let core = shared.lock().await;
    let row = core.must_endpoint("ep_w").await.expect("row");
    assert_eq!(text(&row, "objective"), None);
    assert!(core.obj_jobs_due(50).await.expect("due").is_empty());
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

#[tokio::test]
async fn a_grant_mapping_whose_endpoint_write_fails_maps_nothing_and_does_not_fail() {
    let (_dir, failing, core) = failing_core().await;
    let steward = core
        .obj_caller(Some(&crate::authority::Actor::Human { tty: true }))
        .await
        .expect("caller");
    let human = core.human_id().await.expect("human").expect("human id");
    core.store
        .all(
            "INSERT INTO endpoints (id, handle, kind, harness, created_at, labels) VALUES ('ep_w', 'w', 'agent', 'codex', 1, '{}')",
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
    let lane = core
        .obj_call(
            &steward,
            "obj_create",
            params(json!({"space": "alpha", "kind": "project", "title": "lane"})),
        )
        .await
        .expect("lane");
    super::locked(&core.obj.outbox).deliveries.clear();
    super::locked(&core.obj.outbox).events.clear();
    let grant: crate::store::Row = [
        ("issuer".to_owned(), SqlValue::Text(human)),
        (
            "objective".to_owned(),
            SqlValue::Text(json!({"item": lane["id"], "kind": "issue"}).to_string()),
        ),
    ]
    .into_iter()
    .collect();
    failing.arm(Some("UPDATE endpoints SET objective"));
    core.obj_map_grant(&grant, "ep_w")
        .await
        .expect("the mapping never fails the claim");
    failing.arm(None);
    let items = core
        .store
        .all("SELECT COUNT(*) AS n FROM obj_items", &[])
        .await
        .expect("items");
    assert_eq!(integer(&items[0], "n"), Some(1));
    assert!(super::locked(&core.obj.outbox).events.is_empty());
    let row = core.must_endpoint("ep_w").await.expect("row");
    assert_eq!(text(&row, "objective"), None);
}

#[tokio::test]
async fn a_grant_mapping_whose_granter_lookup_fails_maps_nothing_and_does_not_fail() {
    let (_dir, failing, core) = failing_core().await;
    let steward = core
        .obj_caller(Some(&crate::authority::Actor::Human { tty: true }))
        .await
        .expect("caller");
    let human = core.human_id().await.expect("human").expect("human id");
    core.store
        .all(
            "INSERT INTO endpoints (id, handle, kind, harness, created_at, labels) VALUES ('ep_w', 'w', 'agent', 'codex', 1, '{}')",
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
    let lane = core
        .obj_call(
            &steward,
            "obj_create",
            params(json!({"space": "alpha", "kind": "project", "title": "lane"})),
        )
        .await
        .expect("lane");
    let grant: crate::store::Row = [
        ("issuer".to_owned(), SqlValue::Text(human)),
        (
            "objective".to_owned(),
            SqlValue::Text(json!({"item": lane["id"], "kind": "issue"}).to_string()),
        ),
    ]
    .into_iter()
    .collect();
    failing.arm(Some("SELECT * FROM endpoints WHERE handle"));
    core.obj_map_grant(&grant, "ep_w")
        .await
        .expect("the mapping never fails the claim");
    failing.arm(None);
    let items = core
        .store
        .all("SELECT COUNT(*) AS n FROM obj_items", &[])
        .await
        .expect("items");
    assert_eq!(integer(&items[0], "n"), Some(1));
    let row = core.must_endpoint("ep_w").await.expect("row");
    assert_eq!(text(&row, "objective"), None);
}

mod grant_mapping {
    use super::*;
    use crate::objectives::Watch;
    use crate::objectives::external::External;
    use crate::store::Row;
    use std::sync::atomic::Ordering;
    use tokio::sync::mpsc;

    const ASSIGN: &str = "UPDATE endpoints SET objective";

    struct Home {
        client: ReviewClient,
        store: Arc<Failing>,
        project: Value,
    }

    impl Home {
        async fn new() -> Self {
            let (_dir, store, core) = failing_core_with_origin(true).await;
            assert_eq!(core.obj.local_review_writer(), !cfg!(feature = "turso"));
            let client = ReviewClient::new(core).await;
            let lead = client.shared.lock().await.state.connect();
            client
                .call_as(
                    lead,
                    "hello",
                    json!({"protocol":"scp/1","claim":{"handle":"lead","harness":"codex"}}),
                )
                .await
                .unwrap();
            client
                .ok(
                    "obj_space_create",
                    json!({"slug":"alpha","key":"ALP","access":"org_write",
                           "settings":{"fleet":true}}),
                )
                .await;
            let project = client
                .ok(
                    "obj_create",
                    json!({"space":"alpha","kind":"project","title":"Parent"}),
                )
                .await;
            assert!(store.all(REVIEW_MARKER, &[]).await.unwrap().is_empty());
            Self {
                client,
                store,
                project: project["id"].clone(),
            }
        }

        #[cfg(not(feature = "turso"))]
        async fn require_review(&self) {
            let changed = self
                .client
                .ok("obj_space_update", review_native::enable())
                .await;
            assert_eq!(changed["settings"]["review"]["mode"], "required");
            assert_eq!(self.store.all(REVIEW_MARKER, &[]).await.unwrap().len(), 1);
        }

        async fn grant(&self, parent: &Value) -> (Value, mpsc::UnboundedReceiver<Value>) {
            let grant = self
                .client
                .ok(
                    "grant",
                    json!({"under":"lead","objective":{"item":parent,"kind":"issue"}}),
                )
                .await;
            let (send, frames) = mpsc::unbounded_channel();
            let mut core = self.client.shared.lock().await;
            let conn = self.client.conn;
            core.state.connections.get_mut(&conn).unwrap().events = Some(send);
            core.obj.watch.insert(conn, Watch::All);
            (grant["token"].clone(), frames)
        }

        async fn claim(&self, token: &Value) -> Result<Value, RpcError> {
            let conn = self.client.shared.lock().await.state.connect();
            let claim = json!({
                "handle":"worker","harness":"codex","grant":token,"cwd":"/work",
                "process":"pid:999999:worker","lineage":["pid:999999:worker"]
            });
            self.client
                .call_as(conn, "hello", json!({"protocol":"scp/1","claim":claim}))
                .await
        }

        async fn rows(&self, sql: &str) -> Vec<Row> {
            self.store.all(sql, &[]).await.expect(sql)
        }

        async fn history(&self) -> [Vec<Row>; 2] {
            [
                self.rows("SELECT * FROM obj_items ORDER BY id").await,
                self.rows("SELECT * FROM obj_events ORDER BY seq").await,
            ]
        }

        async fn worker(&self, reply: &Value) -> Row {
            let id = reply["endpoint"]["id"].as_str().unwrap();
            let grants = self.rows("SELECT used_by, under FROM grants").await;
            assert_eq!(grants.len(), 1);
            assert_eq!(text(&grants[0], "used_by"), Some(id));
            let mut rows = self
                .rows("SELECT * FROM endpoints WHERE handle = 'worker'")
                .await;
            assert_eq!(rows.len(), 1);
            let worker = rows.pop().unwrap();
            assert_eq!(text(&worker, "id"), Some(id));
            assert_eq!(text(&worker, "parent_ep"), text(&grants[0], "under"));
            worker
        }

        async fn claim_unmapped(&self, parent: &Value) {
            let (token, frames) = self.grant(parent).await;
            let before = self.history().await;
            let reply = self.claim(&token).await.unwrap();
            let worker = self.worker(&reply).await;
            assert_eq!(text(&worker, "objective"), None);
            assert_eq!(self.history().await, before);
            assert!(frames.is_empty());
        }
    }

    #[tokio::test]
    async fn unmarked_home_commits_the_claim_after_an_endpoint_write_failure() {
        let home = Home::new().await;
        home.store.arm(Some(ASSIGN));
        home.claim_unmapped(&home.project).await;
        assert_eq!(home.store.hits.load(Ordering::SeqCst), 1);
    }

    async fn external_home() -> (Home, Arc<RecordingProvider>) {
        let home = Home::new().await;
        let provider = Arc::new(RecordingProvider::default());
        {
            let mut core = home.client.shared.lock().await;
            core.obj.external = Some(Arc::new(External::new(provider.clone(), None)));
            assert!(!core.obj.local_review_writer());
            assert!(core.obj_jobs_due(1).await.unwrap().is_empty());
        }
        home.store
            .all(
                r#"CREATE TRIGGER prior_mapping AFTER UPDATE OF used_by ON grants
                   BEGIN
                     UPDATE endpoints SET objective = '{"item":"org/w/W-1"}', obj_spend = 'g_old'
                     WHERE id = NEW.used_by;
                   END"#,
                &[],
            )
            .await
            .unwrap();
        (home, provider)
    }

    async fn failed_external_mapping(prefix: &str) {
        let (home, provider) = external_home().await;
        let shared = &home.client.shared;
        let binding = shared.lock().await.obj.shared.set(Arc::downgrade(shared));
        assert!(binding.is_ok());
        let (token, frames) = home.grant(&home.project).await;
        *home.store.fault.lock().unwrap() = Some(Fault {
            prefix: prefix.into(),
            skip: 0,
            after: true,
            host: None,
        });
        let reply = home.claim(&token).await.unwrap();
        home.store.arm(None);
        assert_eq!(home.store.hits.load(Ordering::SeqCst), 1);
        let worker = home.worker(&reply).await;
        assert_eq!(text(&worker, "objective"), Some(r#"{"item":"org/w/W-1"}"#));
        assert_eq!(text(&worker, "obj_spend"), Some("g_old"));
        assert!(home.rows("SELECT * FROM obj_host_jobs").await.is_empty());
        let id = text(&worker, "id").unwrap();
        assert!(!shared.lock().await.obj_host_bound(id, id).await.unwrap());
        assert!(provider.calls.lock().unwrap().is_empty());
        assert!(frames.is_empty());
    }

    #[tokio::test]
    async fn external_job_insert_failure_preserves_the_claim_and_previous_mapping() {
        failed_external_mapping("INSERT INTO obj_host_jobs").await;
    }

    #[tokio::test]
    async fn external_clear_failure_preserves_the_claim_and_previous_mapping() {
        failed_external_mapping("UPDATE endpoints SET objective = NULL, obj_spend = NULL").await;
    }

    #[tokio::test]
    async fn external_mapping_clears_the_previous_spend_and_queues_one_job() {
        let (home, _) = external_home().await;
        let (token, _) = home.grant(&home.project).await;
        let reply = home.claim(&token).await.unwrap();
        let worker = home.worker(&reply).await;
        assert_eq!(text(&worker, "objective"), None);
        assert_eq!(text(&worker, "obj_spend"), None);
        let jobs = home.rows("SELECT kind, payload FROM obj_host_jobs").await;
        assert_eq!(jobs.len(), 1);
        assert_eq!(text(&jobs[0], "kind"), Some("obj_grant_map"));
        let job = crate::grants::json_column(&jobs[0], "payload", Value::Null);
        assert_eq!(job["endpoint"], reply["endpoint"]["id"]);
        assert_eq!(job["objective"]["item"], home.project);
        assert_eq!(job["objective"]["kind"], "issue");
    }

    #[tokio::test]
    async fn only_a_failed_mapping_in_a_review_writer_needs_the_marker() {
        let home = Home::new().await;
        let (token, _) = home.grant(&json!("local/alpha/ALP-999")).await;
        let reply = home.claim(&token).await.unwrap();
        let id = reply["endpoint"]["id"].as_str().unwrap();
        let mut grant = home.rows("SELECT * FROM grants").await.pop().unwrap();
        let core = home.client.shared.lock().await;
        let tx = core.obj_directory();
        home.store
            .arm(Some("SELECT 1 FROM obj_review_policy WHERE space = ''"));
        tx.run(core.obj_map_in_tx(&grant, id)).await.unwrap();
        assert_eq!(home.store.hits.load(Ordering::SeqCst), 0);

        let spec = json!({"item":home.project,"kind":"issue"});
        grant.insert("objective".into(), SqlValue::Text(spec.to_string()));
        *home.store.once.lock().unwrap() = Some((ASSIGN, SqlValue::Text(id.into())));
        let result = tx.run(core.obj_map_in_tx(&grant, id)).await;
        let hits = if cfg!(feature = "turso") {
            result.unwrap();
            1
        } else {
            let error = result.unwrap_err();
            assert_eq!(error.data.unwrap().code, ErrorCode::Unavailable);
            2
        };
        assert_eq!(home.store.hits.load(Ordering::SeqCst), hits);
        tx.run(core.obj_map_in_tx(&grant, id)).await.unwrap();
        assert!(text(&core.must_endpoint(id).await.unwrap(), "objective").is_some());
        assert_eq!(home.store.hits.load(Ordering::SeqCst), hits);
    }

    #[cfg(not(feature = "turso"))]
    #[tokio::test]
    async fn required_home_commits_the_claim_for_a_missing_item() {
        let home = Home::new().await;
        home.require_review().await;
        home.claim_unmapped(&json!("local/alpha/ALP-999")).await;
    }

    #[cfg(not(feature = "turso"))]
    #[tokio::test]
    async fn required_home_commits_the_claim_without_a_child_of_a_completed_project() {
        let home = Home::new().await;
        let done = home
            .client
            .ok(
                "obj_update",
                json!({"item":home.project,"set":{"status":"completed"}}),
            )
            .await;
        assert_eq!(done["state_category"], "completed");
        home.require_review().await;
        home.client
            .refused(
                "obj_create",
                json!({"parent":home.project,"kind":"issue","title":"Child"}),
                "reopen_first",
            )
            .await;
        home.claim_unmapped(&home.project).await;
    }

    #[cfg(not(feature = "turso"))]
    #[tokio::test]
    async fn required_home_rolls_back_the_claim_and_retries_the_same_grant() {
        let home = Home::new().await;
        home.require_review().await;
        check_rollback_and_retry(&home).await;
    }

    #[cfg(not(feature = "turso"))]
    #[tokio::test]
    async fn disabling_review_keeps_the_claim_rollback_rule() {
        let home = Home::new().await;
        home.require_review().await;
        let changed = home
            .client
            .ok(
                "obj_space_update",
                json!({"space":"alpha","reason":"Finish with one human",
                       "set":{"settings":{"review":{"mode":"none"}}}}),
            )
            .await;
        assert_eq!(changed["settings"]["review"]["mode"], "none");
        assert_eq!(home.rows(REVIEW_MARKER).await.len(), 1);
        check_rollback_and_retry(&home).await;
    }

    #[cfg(not(feature = "turso"))]
    async fn check_rollback_and_retry(home: &Home) {
        let (token, mut frames) = home.grant(&home.project).await;
        let before = home.history().await;
        let grants = home.rows("SELECT * FROM grants").await;
        assert_eq!(grants.len(), 1);
        assert_eq!(text(&grants[0], "used_by"), None);
        home.store.arm(Some(ASSIGN));
        let error = home.claim(&token).await.unwrap_err();
        home.store.arm(None);
        assert_eq!(error.code, -32603);
        assert_eq!(home.store.hits.load(Ordering::SeqCst), 1);
        assert!(
            home.rows("SELECT id FROM endpoints WHERE handle = 'worker'")
                .await
                .is_empty()
        );
        assert_eq!(home.rows("SELECT * FROM grants").await, grants);
        assert_eq!(home.history().await, before);
        assert!(frames.is_empty());

        let reply = home.claim(&token).await.unwrap();
        let worker = home.worker(&reply).await;
        let mapped = crate::grants::json_column(&worker, "objective", Value::Null);
        let children = home
            .rows("SELECT id, parent, agent FROM obj_items WHERE kind = 'issue'")
            .await;
        assert_eq!(children.len(), 1);
        assert_eq!(text(&children[0], "id"), mapped["item"].as_str());
        assert_eq!(text(&children[0], "parent"), home.project.as_str());
        assert_eq!(text(&children[0], "agent"), text(&worker, "id"));
        assert_eq!(frames.try_recv().unwrap()["method"], "obj");
    }
}

#[tokio::test]
async fn a_reply_to_an_ask_whose_registration_waits_for_a_retry_reaches_the_provider_after_it() {
    let (_dir, mut core) = core().await;
    let provider = fake();
    let external = Arc::new(super::external::External::new(provider.clone(), None));
    core.obj.external = Some(external.clone());
    let shared = Arc::new(tokio::sync::Mutex::new(core));
    let _ = shared.lock().await.obj.shared.set(Arc::downgrade(&shared));
    let answered = || provider.answered.load(std::sync::atomic::Ordering::SeqCst);
    shared
        .lock()
        .await
        .obj_job_add(
            "obj_ask_sent",
            &json!({"comment": "cmt_1", "message": "msg_1"}),
            60_000,
        )
        .await
        .expect("queued");
    shared
        .lock()
        .await
        .obj_answered("msg_1", "ep_h", "yes")
        .await
        .expect("answered");
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    external.jobs(&shared).await;
    assert_eq!(answered(), 0);
    shared
        .lock()
        .await
        .store
        .all(
            "UPDATE obj_host_jobs SET next_at = 0 WHERE kind = 'obj_ask_sent'",
            &[],
        )
        .await
        .expect("due");
    external.jobs(&shared).await;
    assert_eq!(answered(), 1);
}

#[tokio::test]
async fn a_hub_chat_started_here_is_the_orgs_while_a_provider_serves_this_machines_spaces() {
    let (_dir, mut core) = core().await;
    core.obj.external = Some(Arc::new(super::external::External::new(fake(), None)));
    let report = params(json!({"chat": "chat_hub000001", "state": "ready", "token": "tok-1"}));
    let before = super::calls::call_home(&core, "obj_chat_state", &report)
        .await
        .expect("home");
    assert_eq!(before, Some(super::calls::Home::Local));
    core.obj_state("hubchat:chat_hub000001", Some("1"))
        .await
        .expect("state");
    let after = super::calls::call_home(&core, "obj_chat_state", &report)
        .await
        .expect("home");
    assert_eq!(after, Some(super::calls::Home::Org));
}

/// a provider whose `obj_get` waits, once it has said it is reading, until the test lets it answer
#[derive(Default)]
struct GateProvider {
    reading: tokio::sync::Notify,
    go: tokio::sync::Notify,
    next: std::sync::Mutex<Option<Result<Value, scp_core::protocol::RelayError>>>,
}

#[async_trait::async_trait]
impl scp_objectives::ObjectivesProvider for GateProvider {
    fn name(&self) -> String {
        "gate".into()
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
        match method {
            "obj_grant_map" => {
                Ok(json!({"item": "obj_1", "short_id": "ALP-1", "address": "local/alpha/ALP-1"}))
            }
            "obj_get" => {
                let answer = super::locked(&self.next).take();
                self.reading.notify_one();
                self.go.notified().await;
                answer.unwrap_or_else(|| {
                    Ok(json!({"agent": "ep_w", "state_category": "started", "archived_at": null}))
                })
            }
            _ => Ok(Value::Null),
        }
    }
    async fn sync_principals(
        &self,
        _records: Vec<serde_json::Map<String, Value>>,
    ) -> Result<(), scp_core::protocol::RelayError> {
        Ok(())
    }
}

#[tokio::test]
async fn an_item_archived_while_its_grant_mapping_is_checked_never_becomes_the_endpoints_objective()
{
    let (_dir, mut core) = core().await;
    core.store
        .all(
            "INSERT INTO endpoints (id, handle, kind, harness, created_at, labels) VALUES ('ep_w', 'w', 'agent', 'codex', 1, '{}')",
            &[],
        )
        .await
        .expect("agent");
    let provider = Arc::new(GateProvider::default());
    let external = Arc::new(super::external::External::new(provider.clone(), None));
    core.obj.external = Some(external.clone());
    let shared = Arc::new(tokio::sync::Mutex::new(core));
    let _ = shared.lock().await.obj.shared.set(Arc::downgrade(&shared));
    external.map_grant(
        Some(shared.clone()),
        json!({"endpoint": "ep_w", "granter": "ep_h", "objective": {"item": "obj_1"}, "title": "w"}),
    );
    provider.reading.notified().await;
    let held = shared.lock().await;
    provider.go.notify_one();
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    drop(held);
    {
        let core = shared.lock().await;
        core.store
            .all(
                "UPDATE endpoints SET objective = NULL WHERE id = 'ep_w'",
                &[],
            )
            .await
            .expect("cleared");
        core.obj_state("rev:obj_1", Some("1"))
            .await
            .expect("closed");
    }
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    let row = shared
        .lock()
        .await
        .must_endpoint("ep_w")
        .await
        .expect("row");
    assert_eq!(text(&row, "objective"), None);
}

/// a provider frame for an event on `obj_1`, the item open and unarchived
fn item_frame(kind: &str, changes: Value) -> scp_objectives::provider::ObjProviderEvent {
    serde_json::from_value(json!({
        "space": "spc_1",
        "seq": 1,
        "event": {
            "id": "evt_1", "space": "spc_1", "seq": 1, "at": "2026-01-01T00:00:00.000Z", "actor": "ep_h",
            "item": "obj_1", "type": kind, "changes": changes, "record": null, "summary": "",
        },
        "item": {"id": "obj_1", "state_category": "started", "archived_at": null},
        "readers": [],
    }))
    .expect("frame")
}

fn closed_frame() -> scp_objectives::provider::ObjProviderEvent {
    let mut close = item_frame("updated", json!({}));
    close
        .item
        .as_mut()
        .expect("item")
        .insert("state_category".into(), json!("completed"));
    close
}

type GrantJobs = (
    crate::core::SharedCore,
    Arc<GateProvider>,
    Arc<super::external::External>,
);

async fn grant_jobs() -> GrantJobs {
    grant_jobs_with(Engine::Sqlite).await
}

async fn grant_jobs_with(engine: Engine) -> GrantJobs {
    let (_dir, mut core) = core_with(engine).await;
    core.store
        .all(
            "INSERT INTO endpoints (id, handle, kind, harness, created_at, labels) VALUES ('ep_w', 'w', 'agent', 'codex', 1, '{}')",
            &[],
        )
        .await
        .expect("agent");
    let provider = Arc::new(GateProvider::default());
    let external = Arc::new(super::external::External::new(provider.clone(), Some(0)));
    core.obj.external = Some(external.clone());
    core.obj_job_add("obj_grant_map", &json!({"endpoint": "ep_w"}), 0)
        .await
        .expect("grant");
    // Leave the core unbound so only the test drives the retry queue.
    let shared = Arc::new(tokio::sync::Mutex::new(core));
    (shared, provider, external)
}

#[tokio::test]
async fn a_late_close_keeps_a_fresh_grant_until_a_recheck_confirms_reassignment() {
    let (shared, provider, external) = grant_jobs().await;
    let objective = async || {
        let row = shared
            .lock()
            .await
            .must_endpoint("ep_w")
            .await
            .expect("row");
        text(&row, "objective").map(str::to_owned)
    };
    let reading = async || {
        tokio::time::timeout(
            std::time::Duration::from_secs(10),
            provider.reading.notified(),
        )
        .await
        .expect("obj_get");
    };
    provider.go.notify_one();
    external.jobs(&shared).await;
    let mapped = objective().await;
    assert!(mapped.is_some());
    reading().await;

    external
        .event(&mut *shared.lock().await, closed_frame())
        .await
        .expect("late close");
    provider.go.notify_one();
    external.jobs(&shared).await;
    assert_eq!(objective().await, mapped);
    reading().await;

    let assign =
        |from: &str, to: &str| item_frame("assigned", json!({"agent": {"from": from, "to": to}}));
    let away = || Ok(json!({"agent": "ep_x", "state_category": "started", "archived_at": null}));
    external
        .event(&mut *shared.lock().await, assign("ep_w", "ep_x"))
        .await
        .expect("away");
    *super::locked(&provider.next) = Some(away());
    tokio::join!(external.jobs(&shared), async {
        reading().await;
        external
            .event(&mut *shared.lock().await, assign("ep_x", "ep_w"))
            .await
            .expect("back");
        provider.go.notify_one();
        reading().await;
        provider.go.notify_one();
    });
    assert_eq!(objective().await, mapped);

    external
        .event(&mut *shared.lock().await, assign("ep_w", "ep_x"))
        .await
        .expect("reassigned");
    *super::locked(&provider.next) = Some(Err(scp_core::protocol::RelayError::new(
        scp_core::protocol::ErrorCode::Unavailable,
        "offline",
    )));
    provider.go.notify_one();
    external.jobs(&shared).await;
    assert_eq!(objective().await, mapped);
    *super::locked(&provider.next) = Some(away());
    provider.go.notify_one();
    external.jobs(&shared).await;
    assert_eq!(objective().await, None);
}

#[tokio::test]
async fn a_forbidden_or_unassigned_recheck_clears_the_grant() {
    for answer in [
        Err(scp_core::protocol::RelayError::new(
            scp_core::protocol::ErrorCode::Unauthorized,
            "forbidden",
        )),
        Ok(json!({"id": "obj_1", "principals": {}})),
    ] {
        let (shared, provider, external) = grant_jobs().await;
        provider.go.notify_one();
        external.jobs(&shared).await;
        let row = shared
            .lock()
            .await
            .must_endpoint("ep_w")
            .await
            .expect("row");
        assert!(text(&row, "objective").is_some());
        external
            .event(&mut *shared.lock().await, closed_frame())
            .await
            .expect("close");
        *super::locked(&provider.next) = Some(answer);
        provider.go.notify_one();
        external.jobs(&shared).await;
        let core = shared.lock().await;
        let row = core.must_endpoint("ep_w").await.expect("row");
        assert_eq!(text(&row, "objective"), None);
        assert!(core.obj_jobs_due(50).await.expect("due").is_empty());
    }
}

#[tokio::test]
async fn an_omitted_agent_finishes_the_grant_without_mapping_or_retrying() {
    let (shared, provider, external) = grant_jobs().await;
    *super::locked(&provider.next) = Some(Ok(json!({"id": "obj_1", "principals": {}})));
    provider.go.notify_one();
    external.jobs(&shared).await;
    let core = shared.lock().await;
    let row = core.must_endpoint("ep_w").await.expect("row");
    assert_eq!(text(&row, "objective"), None);
    assert!(core.obj_jobs_due(50).await.expect("due").is_empty());
}

#[tokio::test]
async fn a_close_during_a_grant_read_invalidates_it_even_after_an_earlier_close() {
    let (shared, provider, external) = grant_jobs().await;
    external
        .event(&mut *shared.lock().await, closed_frame())
        .await
        .expect("earlier close");
    tokio::join!(external.jobs(&shared), async {
        provider.reading.notified().await;
        external
            .event(&mut *shared.lock().await, closed_frame())
            .await
            .expect("new close");
        *super::locked(&provider.next) = Some(Ok(json!({
            "agent": "ep_w", "state_category": "completed"
        })));
        provider.go.notify_one();
        tokio::time::timeout(
            std::time::Duration::from_secs(10),
            provider.reading.notified(),
        )
        .await
        .expect("fresh read");
        provider.go.notify_one();
    });
    let row = shared
        .lock()
        .await
        .must_endpoint("ep_w")
        .await
        .expect("row");
    assert_eq!(text(&row, "objective"), None);
}

#[tokio::test]
async fn a_superseded_recheck_cannot_clear_the_grant() {
    let (shared, provider, external) = grant_jobs().await;
    provider.go.notify_one();
    external.jobs(&shared).await;
    provider.reading.notified().await;
    external
        .event(&mut *shared.lock().await, closed_frame())
        .await
        .expect("close");
    *super::locked(&provider.next) = Some(Ok(json!({"agent": null})));
    tokio::join!(external.jobs(&shared), async {
        provider.reading.notified().await;
        external
            .event(&mut *shared.lock().await, closed_frame())
            .await
            .expect("repeated close");
        provider.go.notify_one();
    });
    let core = shared.lock().await;
    let row = core.must_endpoint("ep_w").await.expect("row");
    assert!(text(&row, "objective").is_some());
    assert_eq!(core.obj_jobs_due(50).await.expect("due").len(), 1);
}

#[tokio::test]
async fn a_queued_or_in_flight_recheck_cannot_clear_a_new_org_spend() {
    for in_flight in [false, true] {
        let (shared, provider, external) = grant_jobs().await;
        provider.go.notify_one();
        external.jobs(&shared).await;
        provider.reading.notified().await;
        external
            .event(&mut *shared.lock().await, closed_frame())
            .await
            .expect("close");

        let org = json!({"item": "obj_1", "short_id": "W-1", "address": "acme/work/W-1"});
        let spend = async {
            let core = shared.lock().await;
            core.store
                .all(
                    "UPDATE endpoints SET obj_spend = 'g_current', objective = ? WHERE id = 'ep_w'",
                    &[SqlValue::Text(org.to_string())],
                )
                .await
                .expect("org grant");
            assert!(core.obj_host_bound("ep_w", "ep_x").await.expect("bound"));
            provider.go.notify_one();
        };
        *super::locked(&provider.next) = Some(Ok(json!({"agent": null})));
        if in_flight {
            tokio::join!(external.jobs(&shared), async {
                tokio::time::timeout(
                    std::time::Duration::from_secs(10),
                    provider.reading.notified(),
                )
                .await
                .expect("recheck");
                spend.await;
            });
        } else {
            spend.await;
            external.jobs(&shared).await;
        }
        assert_eq!(super::locked(&provider.next).is_none(), in_flight);
        let core = shared.lock().await;
        let row = core.must_endpoint("ep_w").await.expect("worker");
        assert_eq!(text(&row, "obj_spend"), Some("g_current"));
        assert_eq!(text(&row, "objective"), Some(org.to_string().as_str()));
        assert!(!core.obj_host_bound("ep_w", "ep_x").await.expect("bound"));
    }
}

async fn recheck_with_malformed_rows(engine: Engine) {
    let (shared, provider, external) = grant_jobs_with(engine).await;
    provider.go.notify_one();
    external.jobs(&shared).await;
    {
        let mut core = shared.lock().await;
        core.store
            .all(
                "INSERT INTO endpoints (id, handle, kind, harness, created_at, labels, objective)
                 VALUES ('ep_bad', 'bad', 'agent', 'codex', 1, '{}', 'not json')",
                &[],
            )
            .await
            .expect("malformed objective");
        core.store
            .all(
                "INSERT INTO obj_host_jobs (kind, payload, attempts, next_at)
                 VALUES ('obj_release', 'not json', 0, 9000000000000), ('grant_recheck', 'not json', 0, 9000000000000)",
                &[],
            )
            .await
            .expect("malformed jobs");
        external
            .event(&mut core, closed_frame())
            .await
            .expect("close");
        let jobs = core.obj_jobs_due(50).await.expect("due");
        assert_eq!(jobs.len(), 1);
        assert_eq!(jobs[0].1, "grant_recheck");
        assert_eq!(jobs[0].2, json!({"item": "obj_1", "endpoint": "ep_w"}));
    }
    *super::locked(&provider.next) = Some(Ok(json!({"agent": null})));
    provider.go.notify_one();
    external.jobs(&shared).await;
    let core = shared.lock().await;
    let row = core.must_endpoint("ep_w").await.expect("worker");
    assert_eq!(text(&row, "objective"), None);
    let bad = core.must_endpoint("ep_bad").await.expect("other endpoint");
    assert_eq!(text(&bad, "objective"), Some("not json"));
}

#[tokio::test]
async fn grant_recheck_ignores_malformed_rows_on_sqlite() {
    recheck_with_malformed_rows(Engine::Sqlite).await;
}

#[cfg(feature = "turso")]
#[tokio::test(flavor = "multi_thread")]
async fn grant_recheck_ignores_malformed_rows_on_turso() {
    recheck_with_malformed_rows(Engine::Turso).await;
}

#[tokio::test]
async fn repeated_closes_replace_a_pending_recheck_without_advancing_the_revision() {
    let (shared, provider, external) = grant_jobs().await;
    provider.go.notify_one();
    external.jobs(&shared).await;
    external
        .event(&mut *shared.lock().await, closed_frame())
        .await
        .expect("close");
    *super::locked(&provider.next) = Some(Err(scp_core::protocol::RelayError::new(
        scp_core::protocol::ErrorCode::RateLimited,
        "busy",
    )));
    provider.go.notify_one();
    external.jobs(&shared).await;
    let mut core = shared.lock().await;
    let revision = core.obj_state("rev:obj_1", None).await.expect("revision");
    assert_eq!(core.obj_jobs_due(50).await.expect("due")[0].3, 1);
    for _ in 0..5 {
        external
            .event(&mut core, closed_frame())
            .await
            .expect("repeated close");
    }
    let jobs = core.obj_jobs_due(50).await.expect("due");
    assert_eq!(jobs.len(), 1);
    assert_eq!(jobs[0].3, 0);
    assert_eq!(
        core.obj_state("rev:obj_1", None).await.expect("revision"),
        revision
    );
}

/// a provider whose first `obj_get` waits until the test lets it answer and reads the item as `ep_x`'s; later reads find it `ep_w`'s
struct FlipProvider {
    reading: tokio::sync::Notify,
    go: tokio::sync::Notify,
    reads: std::sync::atomic::AtomicUsize,
}

#[async_trait::async_trait]
impl scp_objectives::ObjectivesProvider for FlipProvider {
    fn name(&self) -> String {
        "flip".into()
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
        match method {
            "obj_grant_map" => {
                Ok(json!({"item": "obj_1", "short_id": "ALP-1", "address": "local/alpha/ALP-1"}))
            }
            "obj_get" if self.reads.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0 => {
                self.reading.notify_one();
                self.go.notified().await;
                Ok(json!({"agent": "ep_x", "state_category": "started", "archived_at": null}))
            }
            "obj_get" => {
                Ok(json!({"agent": "ep_w", "state_category": "started", "archived_at": null}))
            }
            _ => Ok(Value::Null),
        }
    }
    async fn sync_principals(
        &self,
        _records: Vec<serde_json::Map<String, Value>>,
    ) -> Result<(), scp_core::protocol::RelayError> {
        Ok(())
    }
}

#[tokio::test]
async fn a_grant_mapping_checked_across_a_reassignment_and_back_still_maps() {
    let (_dir, mut core) = core().await;
    core.store
        .all(
            "INSERT INTO endpoints (id, handle, kind, harness, created_at, labels) VALUES ('ep_w', 'w', 'agent', 'codex', 1, '{}')",
            &[],
        )
        .await
        .expect("agent");
    let provider = Arc::new(FlipProvider {
        reading: tokio::sync::Notify::new(),
        go: tokio::sync::Notify::new(),
        reads: std::sync::atomic::AtomicUsize::new(0),
    });
    let external = Arc::new(super::external::External::new(provider.clone(), None));
    core.obj.external = Some(external.clone());
    external
        .event(
            &mut core,
            item_frame("assigned", json!({"agent": {"from": "ep_h", "to": "ep_w"}})),
        )
        .await
        .expect("mapped");
    let shared = Arc::new(tokio::sync::Mutex::new(core));
    let _ = shared.lock().await.obj.shared.set(Arc::downgrade(&shared));
    external.clone().map_grant(
        Some(shared.clone()),
        json!({"endpoint": "ep_w", "granter": "ep_h", "objective": {"item": "obj_1"}, "title": "w"}),
    );
    provider.reading.notified().await;
    {
        let mut core = shared.lock().await;
        for (from, to) in [("ep_w", "ep_x"), ("ep_x", "ep_w")] {
            external
                .event(
                    &mut core,
                    item_frame("assigned", json!({"agent": {"from": from, "to": to}})),
                )
                .await
                .expect("assigned");
        }
    }
    provider.go.notify_one();
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    let row = shared
        .lock()
        .await
        .must_endpoint("ep_w")
        .await
        .expect("row");
    assert!(text(&row, "objective").is_some());
}

/// a provider that records the host calls it gets
#[derive(Default)]
struct RecordingProvider {
    calls: std::sync::Mutex<Vec<(String, Value)>>,
}

#[async_trait::async_trait]
impl scp_objectives::ObjectivesProvider for RecordingProvider {
    fn name(&self) -> String {
        "recording".into()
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
        params: serde_json::Map<String, Value>,
    ) -> Result<Value, scp_core::protocol::RelayError> {
        self.calls
            .lock()
            .expect("calls")
            .push((method.to_owned(), Value::Object(params)));
        Ok(Value::Null)
    }
    async fn sync_principals(
        &self,
        _records: Vec<serde_json::Map<String, Value>>,
    ) -> Result<(), scp_core::protocol::RelayError> {
        Ok(())
    }
}

#[tokio::test]
async fn a_held_chat_turn_whose_hold_expires_unreviewed_is_taken_back() {
    let (_dir, mut core) = core().await;
    let provider = Arc::new(RecordingProvider::default());
    core.obj.external = Some(Arc::new(super::external::External::new(
        provider.clone(),
        None,
    )));
    core.obj_state(
        "hold:hld_1",
        Some(&json!({"chat": "chat_1", "seq": 3}).to_string()),
    )
    .await
    .expect("kept");
    core.store
        .all(
            "INSERT INTO judge_holds (id, from_ep, params, origin, verdict, created_at, expires_at, state) VALUES ('hld_1', 'ep_gone', ?, '{}', '{}', 1, 2, 'held')",
            &[SqlValue::Text(json!({"to": "local/w", "body": "turn"}).to_string())],
        )
        .await
        .expect("hold");
    core.judge_sweep().await.expect("sweep");
    let external = core.obj.external.clone().unwrap();
    let shared = Arc::new(tokio::sync::Mutex::new(core));
    external.jobs(&shared).await;
    let core = shared.lock().await;
    let calls = provider.calls.lock().expect("calls").clone();
    assert_eq!(
        calls,
        vec![(
            "obj_chat_unsend".to_owned(),
            json!({"chat": "chat_1", "seq": 3})
        )]
    );
    assert_eq!(
        core.obj_state("hold:hld_1", None).await.expect("state"),
        Some(String::new())
    );
}

#[tokio::test]
async fn a_refused_ask_hold_forgets_what_it_kept() {
    let (_dir, mut core) = core().await;
    core.obj_state(
        "hold:hld_1",
        Some(&json!({"comment": "cmt_1", "to": "ep_a", "obj": {}}).to_string()),
    )
    .await
    .expect("kept");
    core.obj_hold_refused("hld_1").await.expect("refused");
    assert_eq!(
        core.obj_state("hold:hld_1", None)
            .await
            .expect("state")
            .as_deref(),
        Some("")
    );
}

fn hub_chat(chat: &str) -> super::chat_sync::HubChat {
    super::chat_sync::HubChat {
        hub: "https://hub.example".into(),
        account: "ada".into(),
        machine: "desk".into(),
        chat: chat.into(),
    }
}

async fn chat_registry(store: Arc<dyn Storage>, dir: PathBuf) {
    let paths = Paths::new(dir.clone());
    let mut core = Core::new(store, Limits::default(), paths, dir.join("policy.json"))
        .await
        .unwrap();
    let key = hub_chat("chat_fullabcdef");
    let hint = format!("hubchat:{}", key.chat);
    assert!(
        core.reserve_chat(&key, "chat-abcdef", "ep_a")
            .await
            .unwrap()
    );
    assert!(
        !core
            .reserve_chat(&key, "chat-abcdef", "ep_b")
            .await
            .unwrap()
    );
    let rows = core
        .store
        .all("SELECT * FROM broker_chat_launches", &[])
        .await
        .unwrap();
    assert_eq!(rows.len(), 1);
    let row = &rows[0];
    assert_eq!(row.len(), 9);
    for (field, value) in [
        ("hub", "https://hub.example"),
        ("account", "ada"),
        ("machine", "desk"),
        ("chat", "chat_fullabcdef"),
        ("source", "ep_a"),
        ("endpoint", "chat-abcdef"),
        ("state", "active"),
    ] {
        assert_eq!(text(row, field), Some(value));
    }
    assert_eq!(row["endpoint_id"], SqlValue::Null);
    assert_eq!(row["stopped_at"], SqlValue::Null);
    core.bind_chat(&key, "ep_bound").await.unwrap();
    assert!(core.bind_chat(&key, "ep_other").await.is_err());
    let at = crate::core::now_ms();
    core.stop_hub_chat(&key, at).await;
    core.stop_hub_chat(&key, at + 1000).await;
    core.obj.reservations.clear();
    core.restore_chats().await.unwrap();
    assert_eq!(core.obj.reservations[&key].stopped_at, Some(at));
    assert_eq!(
        core.obj.reservations[&key].endpoint_id.as_deref(),
        Some("ep_bound")
    );
    assert!(core.bind_chat(&key, "ep_bound").await.is_err());
    core.sweep_chat_markers(at + 86_399_999).await;
    assert!(
        !core
            .reserve_chat(&key, "chat-abcdef", "ep_a")
            .await
            .unwrap()
    );
    assert_eq!(
        core.obj_state(&hint, None).await.unwrap().as_deref(),
        Some("1")
    );
    core.sweep_chat_markers(at + 86_400_000).await;
    assert!(core.obj_state(&hint, None).await.unwrap().is_none());
    assert!(
        core.reserve_chat(&key, "chat-abcdef", "ep_a")
            .await
            .unwrap()
    );
}

#[tokio::test]
async fn sqlite_reserves_only_identities_and_sweeps_the_first_stop_with_its_route() {
    let dir = temp_dir();
    let store = Arc::new(SqliteStore::open(&dir.join("relay.db")).unwrap());
    chat_registry(store, dir).await;
}

#[cfg(feature = "turso")]
#[tokio::test(flavor = "multi_thread")]
async fn turso_reserves_only_identities_and_sweeps_the_first_stop_with_its_route() {
    let dir = temp_dir();
    let store = Arc::new(crate::store::turso::TursoStore::open(&dir.join("relay.db")).unwrap());
    chat_registry(store, dir).await;
}

#[tokio::test]
async fn a_failed_stop_stays_fenced_before_provider_routing_and_retries_the_first_timestamp() {
    use scp_core::protocol::ErrorCode;

    let (_dir, store, mut core) = failing_core().await;
    core.obj.external = Some(Arc::new(super::external::External::new(fake(), None)));
    let key = hub_chat("chat_fullabcdef");
    let conn = core.state.connect();
    core.state
        .bind(conn, None, crate::state::Mode::Human { tty: true });
    core.reserve_chat(&key, "chat-abcdef", "ep_a")
        .await
        .unwrap();
    let at = crate::core::now_ms();
    store.arm(Some("UPDATE broker_chat_launches"));
    core.stop_hub_chat(&key, at).await;
    let mut launch = seeded_launch(&core).await;
    launch.chat = key.chat.clone();
    core.obj.chat_command = Some(vec!["cat".into()]);
    assert!(
        !core
            .obj_chat_start(launch, super::ChatOrigin::Provider("ep_a"), None)
            .await
    );
    let shared = Arc::new(tokio::sync::Mutex::new(core));
    for method in ["obj_chat_state", "obj_chat_reply"] {
        let result = super::execute(
            shared.clone(),
            shared.clone().lock_owned().await,
            conn,
            method.into(),
            params(json!({"chat": key.chat, "state": "ready", "home": "local"})),
        )
        .await;
        assert_eq!(super::code_of(&result.unwrap_err()), ErrorCode::NotFound);
    }
    store.arm(None);
    let mut core = shared.lock().await;
    core.expire_chats(tokio::time::Instant::now(), at + 1000)
        .await;
    core.obj.reservations.clear();
    core.restore_chats().await.unwrap();
    assert_eq!(core.obj.reservations[&key].stopped_at, Some(at));
    for (method, p) in [
        ("obj_chat_sync", json!({})),
        ("obj_batch", json!({"ops": [{"method": "obj_chat_sync"}]})),
    ] {
        let result = super::calls::call_home(&core, method, &params(p)).await;
        assert_eq!(
            super::code_of(&result.unwrap_err()),
            ErrorCode::MethodNotFound
        );
    }
}

#[tokio::test]
async fn periodic_ready_cannot_claim_a_survivor_or_revive_a_stopped_chat() {
    use std::time::Duration;
    use tokio::time::{Instant, advance};

    let (_dir, mut core) = core().await;
    let orphan = hub_chat("chat_orphanabcdef");
    let survivor = hub_chat("chat_survivor000001");
    core.reserve_chat(&orphan, "chat-abcdef", "ep_a")
        .await
        .unwrap();
    core.reserve_chat(&survivor, "chat-000001", "ep_a")
        .await
        .unwrap();
    core.bind_chat(&survivor, "ep_bound").await.unwrap();
    core.obj.reservations.clear();
    tokio::time::pause();
    core.restore_chats().await.unwrap();
    advance(Duration::from_secs(59)).await;
    core.confirm_chat(&orphan, Instant::now());
    core.bind_chat(&survivor, "ep_bound").await.unwrap();
    advance(Duration::from_secs(1)).await;
    let after_grace = Instant::now();
    tokio::time::resume();
    core.expire_chats(after_grace, 1_000).await;
    assert_eq!(core.obj.reservations[&orphan].stopped_at, Some(1_000));
    assert!(core.live_chat(&survivor).is_ok());
    core.confirm_chat(&orphan, Instant::now());
    assert!(core.live_chat(&orphan).is_err());
    core.expire_chats(after_grace + Duration::from_secs(59), 500)
        .await;
    assert_eq!(core.obj.reservations[&survivor].stopped_at, Some(500));
}

async fn grant_fixture(core: &mut Core) -> (u64, String, String) {
    use crate::bridge::{Bridge, BridgeConfig};

    let config = BridgeConfig::new("https://hub.example", "desk", None);
    let key = format!("grant_maps:{}", json!([config.url, config.machine]));
    let target = json!([key, "acme", format!("b_{}", "a".repeat(32))]).to_string();
    core.obj_state(&key, Some(&target)).await.unwrap();
    Bridge::attach(config, core);
    let conn = core.state.connect();
    let hello = params(json!({
        "protocol": "scp/1", "claim": {"handle": "lead", "harness": "codex"},
    }));
    let lead = core.dispatch(conn, "hello", &hello).await.unwrap();
    (
        conn,
        lead["endpoint"]["id"].as_str().unwrap().into(),
        target,
    )
}

async fn issue(core: &Core, lead: u64, objective: Value) -> Value {
    let grant = core
        .grant(lead, &params(json!({"objective": objective})))
        .await
        .unwrap();
    grant["token"].clone()
}

async fn claim_grant(core: &mut Core, handle: &str, grant: &Value) -> (u64, String) {
    let conn = core.state.connect();
    let process = format!("pid:999999:{handle}");
    let hello = params(json!({
        "protocol": "scp/1",
        "claim": {
            "handle": handle, "harness": "codex", "grant": grant, "cwd": "/work",
            "process": process, "lineage": [process],
        },
    }));
    let view = core.dispatch(conn, "hello", &hello).await.unwrap();
    (conn, view["endpoint"]["id"].as_str().unwrap().to_owned())
}

async fn bridge_jobs(core: &Core) -> Vec<crate::store::Row> {
    core.store
        .all("SELECT * FROM obj_bridge_grants ORDER BY id", &[])
        .await
        .unwrap()
}

async fn check_grant_spends(mut core: Core) {
    let (lead, issuer, target) = grant_fixture(&mut core).await;
    let kind = issue(&core, lead, json!({"kind": "issue"})).await;
    let row = core.must_endpoint(&issuer).await.unwrap();
    let saved = core.store.all("SELECT * FROM grants", &[]).await.unwrap();
    assert_eq!(text(&saved[0], "issuer"), Some(issuer.as_str()));
    assert_eq!(
        crate::grants::json_column(&saved[0], "obj_bridge", Value::Null),
        json!([target, Core::mirror_holder(&row)])
    );
    claim_grant(&mut core, "orphan", &kind).await;
    assert!(bridge_jobs(&core).await.is_empty());

    let objective = json!({"item": "acme/work/W-1", "kind": "issue"});
    let grant = issue(&core, lead, objective.clone()).await;
    let (conn, worker) = claim_grant(&mut core, "worker", &grant).await;
    core.disconnect(conn).await;
    let (conn, again) = claim_grant(&mut core, "worker", &grant).await;
    assert_eq!(worker, again);
    assert_eq!(bridge_jobs(&core).await.len(), 1);
    core.disconnect(conn).await;
    let second = issue(&core, lead, objective).await;
    let (_, again) = claim_grant(&mut core, "worker", &second).await;
    assert_eq!(worker, again);
    let rows = bridge_jobs(&core).await;
    assert_eq!(rows.len(), 2);
    let pattern = regex::Regex::new(r"^g_(0|[1-9][0-9]*)_[0-9a-f]{32}$").unwrap();
    for row in &rows {
        let id = text(row, "op_id").unwrap();
        let at: i64 = pattern.captures(id).unwrap()[1].parse().unwrap();
        assert_eq!(integer(row, "expires_at"), Some(at + 86_400_000));
        assert_eq!(text(row, "target"), Some(target.as_str()));
        assert_eq!(text(row, "worker"), Some(worker.as_str()));
        assert!(!text(row, "spend").unwrap().contains("krt_"));
    }
    assert_ne!(rows[0]["op_id"], rows[1]["op_id"]);
    let mut due = core.obj_grant_due(i64::MAX).await.unwrap();
    assert_eq!(due.len(), 1);
    let first = due.pop().unwrap();
    assert_eq!(Some(first.op_id.as_str()), text(&rows[0], "op_id"));
    core.obj_grant_retry(&first, first.expires_at - 1, 1000, 60.0)
        .await
        .unwrap();
    assert!(
        core.obj_grant_due(first.expires_at - 1)
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(core.obj_grant_due(first.expires_at).await.unwrap().len(), 1);
    let stale = serde_json::from_value(json!({
        "endpoint": "ep_hub",
        "mapping": {"item": "obj_1", "short_id": "W-1", "address": "acme/work/W-1"},
    }))
    .unwrap();
    core.obj_grant_answered(&first, &stale).await.unwrap();
    let row = core.must_endpoint(&worker).await.unwrap();
    assert_eq!(text(&row, "obj_spend"), text(&rows[1], "op_id"));
    assert_eq!(text(&row, "objective"), None);
    let jobs = bridge_jobs(&core).await;
    assert_eq!(jobs.len(), 1);
    assert_eq!(jobs[0]["op_id"], rows[1]["op_id"]);
    core.obj_expire_grants(i64::MAX).await.unwrap();
    assert!(bridge_jobs(&core).await.is_empty());
    assert_eq!(
        text(&core.must_endpoint(&worker).await.unwrap(), "obj_spend"),
        None
    );
}

#[tokio::test]
async fn place_and_redeem_queue_in_commit_order_and_reclaim_does_nothing() {
    check_grant_spends(core().await.1).await;
}

#[cfg(feature = "turso")]
#[tokio::test(flavor = "multi_thread")]
async fn turso_grant_spends_have_the_same_order_and_expiry() {
    let dir = temp_dir();
    let paths = Paths::new(dir.clone());
    let store = crate::store::Engine::Turso.open(&paths.database).unwrap();
    let core = Core::new(store, Limits::default(), paths, dir.join("policy.json"))
        .await
        .unwrap();
    check_grant_spends(core).await;
}

#[tokio::test]
async fn a_failed_queue_write_rolls_back_only_the_mapping_and_a_failed_claim_sends_nothing() {
    let (_, failing, mut core) = failing_core().await;
    let (lead, _, _) = grant_fixture(&mut core).await;
    let grant = issue(&core, lead, json!({"item": "acme/work/W-1"})).await;
    failing.arm(Some("UPDATE endpoints SET objective = NULL, obj_spend"));
    let (_, worker) = claim_grant(&mut core, "worker", &grant).await;
    failing.arm(None);
    assert_eq!(failing.hits.load(std::sync::atomic::Ordering::SeqCst), 1);
    assert!(bridge_jobs(&core).await.is_empty());
    let row = core.must_endpoint(&worker).await.unwrap();
    assert_eq!(text(&row, "obj_spend"), None);
    assert!(text(&row, "parent_ep").is_some());
    let grant = core.store.all("SELECT * FROM grants", &[]).await.unwrap();
    let rolled_back = crate::store::transaction(core.store.clone(), async {
        core.obj_map_grant(&grant[0], &worker).await?;
        assert_eq!(bridge_jobs(&core).await.len(), 1);
        Err::<(), _>(RpcError::internal())
    })
    .await;
    assert!(rolled_back.is_err());
    assert!(bridge_jobs(&core).await.is_empty());
}

#[tokio::test]
async fn a_changed_issue_holder_or_destination_never_maps() {
    let (_, mut core) = core().await;
    let (lead, _, target) = grant_fixture(&mut core).await;
    let grant = issue(&core, lead, json!({"item": "acme/work/W-1"})).await;
    core.store
        .all(
            "UPDATE endpoints SET spawned_at = 1 WHERE handle = 'lead'",
            &[],
        )
        .await
        .unwrap();
    claim_grant(&mut core, "first", &grant).await;
    let grant = issue(&core, lead, json!({"item": "acme/work/W-1"})).await;
    let key = serde_json::from_str::<Value>(&target).unwrap();
    core.obj_state(key[0].as_str().unwrap(), Some("different"))
        .await
        .unwrap();
    claim_grant(&mut core, "second", &grant).await;
    assert!(bridge_jobs(&core).await.is_empty());
}

#[tokio::test]
async fn an_embedded_mapping_stays_local_with_a_known_hub() {
    let (_, mut core) = core().await;
    grant_fixture(&mut core).await;
    let human = core.state.connect();
    let hello = params(json!({"protocol": "scp/1", "human": true, "tty": true}));
    core.dispatch(human, "hello", &hello).await.unwrap();
    let caller = core.obj_conn_caller(human).await.unwrap();
    core.obj_call(
        &caller,
        "obj_space_create",
        params(json!({"slug": "work", "key": "W"})),
    )
    .await
    .unwrap();
    core.obj_call(
        &caller,
        "obj_space_member",
        params(json!({"space": "work", "principal": "local/lead", "role": "member", "tree": true})),
    )
    .await
    .unwrap();
    let item = core
        .obj_call(
            &caller,
            "obj_create",
            params(json!({"space": "work", "kind": "issue", "title": "local"})),
        )
        .await
        .unwrap();
    let grant = core
        .grant(
            human,
            &params(json!({"under": "lead", "objective": {"item": item["id"]}})),
        )
        .await
        .unwrap();
    let (_, worker) = claim_grant(&mut core, "worker", &grant["token"]).await;
    let row = core.must_endpoint(&worker).await.unwrap();
    assert_eq!(
        core.obj_objective_view(&row).await.unwrap().unwrap()["item"],
        item["id"]
    );
    assert_eq!(text(&row, "obj_spend"), None);
    assert!(bridge_jobs(&core).await.is_empty());
}

#[tokio::test]
async fn a_provider_read_in_flight_cannot_overwrite_a_new_org_spend() {
    let (_, mut core) = core().await;
    core.store
        .all(
            "INSERT INTO endpoints (id, handle, kind, harness, created_at)
             VALUES ('ep_w', 'worker', 'agent', 'codex', 1)",
            &[],
        )
        .await
        .unwrap();
    let provider = Arc::new(GateProvider::default());
    let external = Arc::new(super::external::External::new(provider.clone(), None));
    core.obj.external = Some(external.clone());
    let shared = Arc::new(tokio::sync::Mutex::new(core));
    let local = json!({"item": "obj_1", "short_id": "W-1", "address": "local/work/W-1"});
    let org = json!({"item": "obj_1", "short_id": "W-1", "address": "acme/work/W-1"});
    let spend = async {
        provider.reading.notified().await;
        let core = shared.lock().await;
        core.store
            .all(
                "UPDATE endpoints SET obj_spend = 'g_current', objective = ? WHERE id = 'ep_w'",
                &[SqlValue::Text(org.to_string())],
            )
            .await
            .unwrap();
        provider.go.notify_one();
    };
    let (result, ()) = tokio::join!(external.granted(&shared, "ep_w", &local), spend);
    result.unwrap();
    let core = shared.lock().await;
    assert_eq!(core.obj_state("rev:obj_1", None).await.unwrap(), None);
    let row = core.must_endpoint("ep_w").await.unwrap();
    assert_eq!(
        crate::grants::json_column(&row, "objective", Value::Null),
        org
    );
    assert!(core.obj_objective_view(&row).await.unwrap().is_none());
}

#[tokio::test]
async fn lineage_never_attests_a_mapping() {
    let (_, mut core) = core().await;
    let (conn, issuer, _) = grant_fixture(&mut core).await;
    let connection = core.state.connections.get_mut(&conn).unwrap();
    connection.lineage = Some(issuer);
    connection.own = false;
    let grant = issue(&core, conn, json!({"item": "acme/work/W-1"})).await;
    let saved = core.store.all("SELECT * FROM grants", &[]).await.unwrap();
    assert_eq!(text(&saved[0], "objective"), None);
    assert_eq!(text(&saved[0], "obj_bridge"), None);
    claim_grant(&mut core, "worker", &grant).await;
    assert!(bridge_jobs(&core).await.is_empty());
}
