#[path = "fixtures/store_support.rs"]
mod support;

use scp_broker::{
    core::Core,
    paths::Paths,
    proto::Limits,
    store::{
        Engine, Row, SqlValue, Storage,
        schema::{migrate, prune_audit},
        sqlite::SqliteStore,
    },
};
use serde_json::{Value, json};
use support::{TempStore, json_rows};

const NOW: i64 = 1_700_000_000_000;
const MASTER: &str = "SELECT type, name, tbl_name, sql FROM sqlite_master ORDER BY type, name";
const FEDERATED: [(&str, &str); 8] = [
    ("remote", "TEXT"),
    ("auth", "TEXT"),
    ("incarnation", "TEXT"),
    ("scope_epoch", "INTEGER"),
    ("mirrored_caps", "TEXT"),
    ("mirrored_presence", "TEXT"),
    ("waking_until", "INTEGER"),
    ("mirrored_active", "INTEGER"),
];

const TS_ONLY_OBJECTS: &[(&str, &str)] = &[
    // The TypeScript core reads its active agents through these.
    ("index", "endpoints_active"),
    ("index", "endpoints_human"),
];

const TS_ONLY_COLUMNS: &[(&str, &str)] = &[
    // The embedded engine still uses the legacy idempotency schema.
    ("obj_idem", "op_id TEXT"),
    ("obj_idem", "send_state TEXT"),
];

fn reference_schema() -> Vec<Value> {
    serde_json::from_str(include_str!("fixtures/ts-schema.json")).expect("schema fixture")
}

fn expected_schema(mut rows: Vec<Value>) -> Value {
    for (name, sql) in [
        (
            "broker_chat_launches",
            "CREATE TABLE broker_chat_launches (
    hub TEXT NOT NULL, account TEXT NOT NULL, machine TEXT NOT NULL, chat TEXT NOT NULL,
    endpoint TEXT NOT NULL, source TEXT NOT NULL, state TEXT NOT NULL,
    stopped_at INTEGER, endpoint_id TEXT,
    PRIMARY KEY (hub, account, machine, chat)
  )",
        ),
        (
            "judge_holds",
            "CREATE TABLE judge_holds (id TEXT PRIMARY KEY, from_ep TEXT NOT NULL, params TEXT NOT NULL, origin TEXT NOT NULL, verdict TEXT NOT NULL, created_at INTEGER NOT NULL, expires_at INTEGER NOT NULL, state TEXT NOT NULL, by TEXT, resolved_at INTEGER, claim TEXT)",
        ),
        (
            "judge_sent",
            "CREATE TABLE judge_sent (from_ep TEXT NOT NULL, client_id TEXT NOT NULL, fingerprint TEXT NOT NULL, result TEXT NOT NULL, created_at INTEGER NOT NULL, PRIMARY KEY (from_ep, client_id))",
        ),
    ] {
        rows.push(json!({"type":"table","name":name,"tbl_name":name,"sql":sql}));
        rows.push(json!({"type":"index","name":format!("sqlite_autoindex_{name}_1"),"tbl_name":name,"sql":null}));
    }
    for row in &mut rows {
        if row["type"] == "table" && row["name"] == "endpoints" {
            let sql = row["sql"].as_str().expect("endpoints sql");
            let added: String = FEDERATED
                .iter()
                .map(|(column, kind)| format!(", {column} {kind}"))
                .collect();
            row["sql"] = json!(format!("{}{added})", &sql[..sql.len() - 1]));
        }
    }
    for (name, sql) in [
        (
            "endpoints_remote",
            "CREATE UNIQUE INDEX endpoints_remote ON endpoints (remote) WHERE remote IS NOT NULL",
        ),
        (
            "endpoints_mirror",
            "CREATE INDEX endpoints_mirror ON endpoints (
          CASE WHEN kind != 'agent' OR COALESCE(connections,0) > 0 OR COALESCE(wakers,0) > 0
               THEN 9223372036854775807
               ELSE MAX(created_at, COALESCE(last_seen,0), COALESCE(hook_seen,0), COALESCE(last_received_at,0), COALESCE(mail_at,0)) END,
          created_at, id
        ) WHERE remote IS NULL AND kind != 'system' AND substr(handle,1,5) != 'gone:' AND substr(handle,1,6) != '_gone_'",
        ),
    ] {
        rows.push(json!({"type":"index","name":name,"tbl_name":"endpoints","sql":sql}));
    }
    for (name, columns) in [
        ("judge_holds_sender", "from_ep, state"),
        ("judge_holds_state", "state, created_at"),
    ] {
        rows.push(json!({
            "type": "index", "name": name, "tbl_name": "judge_holds",
            "sql": format!("CREATE INDEX {name} ON judge_holds({columns})")
        }));
    }
    rows.sort_by(|a, b| {
        a["type"]
            .as_str()
            .cmp(&b["type"].as_str())
            .then_with(|| a["name"].as_str().cmp(&b["name"].as_str()))
    });
    json!(rows)
}

fn remove_reference_column(rows: &mut [Value], table: &str, definition: &str) {
    let row = rows
        .iter_mut()
        .find(|row| row["type"] == "table" && row["name"] == table)
        .unwrap_or_else(|| panic!("missing TypeScript table {table}"));
    let sql = row["sql"].as_str().expect("table DDL");
    let mut parts = sql
        .strip_suffix(')')
        .expect("closing parenthesis")
        .split(", ")
        .collect::<Vec<_>>();
    let count = parts.len();
    parts.retain(|part| *part != definition);
    assert_eq!(
        count - parts.len(),
        1,
        "expected exactly one {definition} in TypeScript table {table}"
    );
    row["sql"] = json!(format!("{})", parts.join(", ")));
}

async fn expected_fresh_schema(temp: &TempStore, native: &Value) -> Value {
    let mut rows = reference_schema();
    let native = native.as_array().expect("native schema");
    for &(kind, name) in TS_ONLY_OBJECTS {
        let matches = |row: &Value| row["type"] == kind && row["name"] == name;
        let index = rows
            .iter()
            .position(matches)
            .unwrap_or_else(|| panic!("missing TypeScript {kind} {name}"));
        rows.remove(index);
        assert!(
            !native.iter().any(matches),
            "native {kind} {name} exists, remove it from TS_ONLY_OBJECTS"
        );
    }
    for &(table, definition) in TS_ONLY_COLUMNS {
        remove_reference_column(&mut rows, table, definition);

        // Turso omits table DDL from the comparison, so check column names directly.
        let column = definition.split_once(' ').expect("column definition").0;
        let name = SqlValue::Text(column.into());
        let columns = temp
            .store
            .all(&format!("PRAGMA table_info({table})"), &[])
            .await
            .expect("native columns");
        assert!(!columns.is_empty(), "missing native table {table}");
        assert!(
            !columns.iter().any(|row| row["name"] == name),
            "native {table}.{column} exists, remove it from TS_ONLY_COLUMNS"
        );
    }
    expected_schema(rows)
}

/// the schema as the engine under test keeps it: Turso stores its own normalised DDL and sequence tables, so it is compared by object
fn engine_schema(rows: Value) -> Value {
    if support::engine() == Engine::Sqlite {
        return objectives_flat(rows);
    }
    Value::Array(
        rows.as_array()
            .expect("schema rows")
            .iter()
            .filter(|row| {
                let name = row["name"].as_str().unwrap_or_default();
                !name.starts_with("__turso_internal_") && name != "sqlite_sequence"
            })
            .map(|row| {
                let sql = if row["type"] == "table" {
                    Value::Null
                } else {
                    flat_sql(&row["sql"])
                };
                json!({"type": row["type"], "name": row["name"], "tbl_name": row["tbl_name"], "sql": sql})
            })
            .collect(),
    )
}

/// the objectives tables' DDL on one line: the engine writes it as the reference does, but without its line breaks
fn objectives_flat(mut rows: Value) -> Value {
    for row in rows.as_array_mut().expect("schema rows") {
        let objectives = row["tbl_name"]
            .as_str()
            .is_some_and(|t| t.starts_with("obj_"));
        if let (true, Some(sql)) = (objectives, row["sql"].as_str()) {
            row["sql"] = json!(sql.split_whitespace().collect::<Vec<_>>().join(" "));
        }
    }
    rows
}

/// DDL text, without the spacing and `IF NOT EXISTS` Turso adds when it is the engine under test
fn flat_sql(sql: &Value) -> Value {
    if support::engine() == Engine::Sqlite {
        return sql.clone();
    }
    let Some(sql) = sql.as_str() else {
        return sql.clone();
    };
    let flat = sql
        .replacen("IF NOT EXISTS ", "", 1)
        .replace('"', "")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .replace(", ", ",")
        .replace(" (", "(")
        .replace("( ", "(")
        .replace(" )", ")");
    json!(flat)
}

fn sql_value(value: &Value) -> SqlValue {
    match value {
        Value::Null => SqlValue::Null,
        Value::String(value) => SqlValue::Text(value.clone()),
        Value::Number(value) => value.as_i64().map_or_else(
            || SqlValue::Real(value.as_f64().expect("number")),
            SqlValue::Int,
        ),
        _ => panic!("unsupported parameter"),
    }
}

fn normalize(mut rows: Value) -> Value {
    for row in rows.as_array_mut().expect("rows") {
        for column in ["rules", "caps", "detail"] {
            if let Some(Value::String(text)) = row.get(column) {
                row[column] = serde_json::from_str(text).expect("JSON column");
            }
        }
    }
    rows
}

#[tokio::test]
async fn fresh_schema_matches_reference_with_judge_tables() {
    let temp = TempStore::new().await;
    migrate(temp.store.as_ref(), NOW).await.expect("migrate");
    let native = json_rows(temp.store.read(MASTER, &[]).await.expect("schema"));
    let expected = expected_fresh_schema(&temp, &native).await;
    assert_eq!(engine_schema(native), engine_schema(expected));
    let builtins = temp
        .store
        .read(
            "SELECT handle, kind, harness, labels, created_at FROM endpoints ORDER BY rowid",
            &[],
        )
        .await
        .expect("builtins");
    assert_eq!(
        json_rows(builtins),
        json!([
            {"handle": "_relay", "kind": "system", "harness": "relay", "labels": "{}", "created_at": NOW},
            {"handle": "_human", "kind": "human", "harness": "human", "labels": "{}", "created_at": NOW}
        ])
    );
    temp.close().await;
}

#[tokio::test]
async fn upgrading_an_interrupted_release_does_not_invent_a_claim() {
    let temp = TempStore::new().await;
    let store = temp.store.as_ref();
    store
        .all(
            "CREATE TABLE judge_holds (id TEXT PRIMARY KEY, from_ep TEXT NOT NULL,
             params TEXT NOT NULL, origin TEXT NOT NULL, verdict TEXT NOT NULL,
             created_at INTEGER NOT NULL, expires_at INTEGER NOT NULL, state TEXT NOT NULL,
             by TEXT, resolved_at INTEGER)",
            &[],
        )
        .await
        .expect("old schema");
    store
        .all(
            "INSERT INTO judge_holds VALUES ('h', 'ep', '{}', '{}', '{}', 1, 2,
             'releasing', NULL, NULL)",
            &[],
        )
        .await
        .expect("old hold");
    for now in [NOW, NOW + 1] {
        migrate(store, now).await.expect("upgrade");
        let rows = store
            .all("SELECT id, state, claim FROM judge_holds", &[])
            .await
            .expect("hold");
        assert_eq!(
            json_rows(rows),
            json!([{"id":"h", "state":"releasing", "claim":null}])
        );
    }
    temp.close().await;
}

#[tokio::test]
async fn recovered_review_schema_matches_marked_reference() {
    const MARKER: &str = "SELECT space, generation FROM obj_review_policy WHERE space = ''";
    const GUARDS: &str = "SELECT name, tbl_name, sql FROM sqlite_master WHERE type = 'trigger'
                          AND name GLOB 'obj_review_guard_*' ORDER BY name";
    let temp = TempStore::new().await;
    let path = temp.dir.join("marked.sqlite");
    std::fs::write(
        &path,
        include_bytes!("../../scp-objectives/tests/fixtures/review/marked.sqlite"),
    )
    .unwrap();
    let reference = SqliteStore::open(&path).unwrap();
    let marker = reference.all(MARKER, &[]).await.unwrap();
    let guards = reference.all(GUARDS, &[]).await.unwrap();
    assert_eq!(marker.len(), 1);
    assert_eq!(guards.len(), 3);

    migrate(temp.store.as_ref(), NOW).await.unwrap();
    temp.store
        .all("INSERT INTO obj_review_policy VALUES ('work', 1)", &[])
        .await
        .unwrap();
    let core = Core::new(
        temp.store.clone(),
        Limits::default(),
        Paths::new(temp.dir.clone()),
        temp.dir.join("policy.json"),
    )
    .await
    .unwrap();
    assert_eq!(
        core.obj
            .capabilities()
            .contains(&"objectives.reviews".into()),
        support::engine() == Engine::Sqlite && !cfg!(feature = "turso")
    );
    drop(core);

    // Turso normalizes table DDL.
    let names = |rows: Vec<Row>| {
        rows.into_iter()
            .map(|row| row["name"].clone())
            .collect::<Vec<_>>()
    };
    for table in [
        "obj_items",
        "obj_review_items",
        "obj_review_policy",
        "obj_reviews",
    ] {
        let query = format!("PRAGMA table_info({table})");
        assert_eq!(
            names(temp.store.all(&query, &[]).await.unwrap()),
            names(reference.all(&query, &[]).await.unwrap()),
            "{table}"
        );
    }
    assert_eq!(temp.store.all(MARKER, &[]).await.unwrap(), marker);
    let installed = temp.store.all(GUARDS, &[]).await.unwrap();
    if support::engine() == Engine::Sqlite {
        assert_eq!(
            objectives_flat(json_rows(installed)),
            objectives_flat(json_rows(guards))
        );
    } else {
        assert!(installed.is_empty());
    }
    reference.close().await.unwrap();
    temp.close().await;
}

#[tokio::test]
async fn reference_database_adds_judge_tables_without_changing_rows() {
    let temp = TempStore::new().await;
    let schema = reference_schema();
    for kind in ["table", "index", "trigger"] {
        for entry in &schema {
            if entry["type"] == kind
                && entry["name"] != "sqlite_sequence"
                && let Some(sql) = entry["sql"].as_str()
            {
                temp.store.all(sql, &[]).await.expect("recreate schema");
            }
        }
    }
    let data: Value =
        serde_json::from_str(include_str!("fixtures/ts-relay.json")).expect("data fixture");
    for table in ["endpoints", "relay_migrations"] {
        for row in data[table].as_array().expect("fixture rows") {
            let row = row.as_object().expect("row");
            let columns = row
                .keys()
                .map(String::as_str)
                .collect::<Vec<_>>()
                .join(", ");
            let placeholders = vec!["?"; row.len()].join(", ");
            let params = row.values().map(sql_value).collect::<Vec<_>>();
            temp.store
                .all(
                    &format!("INSERT INTO {table} ({columns}) VALUES ({placeholders})"),
                    &params,
                )
                .await
                .expect("fixture data");
        }
    }
    let (store, schema) = (temp.store.as_ref(), &schema);
    let snapshot = |pass: i64| async move {
        let mut result = serde_json::Map::new();
        result.insert(
            "schema".into(),
            engine_schema(json_rows(store.all(MASTER, &[]).await.expect("schema"))),
        );
        for entry in schema {
            if entry["type"] == "table" {
                let table = entry["name"].as_str().expect("table name");
                result.insert(
                    table.into(),
                    json_rows(
                        store
                            .all(
                                &format!("SELECT * FROM {table} ORDER BY rowid -- pass {pass}"),
                                &[],
                            )
                            .await
                            .expect("table"),
                    ),
                );
            }
        }
        Value::Object(result)
    };
    let mut before = snapshot(0).await;
    before["schema"] = engine_schema(expected_schema(schema.clone()));
    for row in before["endpoints"].as_array_mut().expect("endpoint rows") {
        for (column, _) in FEDERATED {
            row[column] = Value::Null;
        }
    }
    for now in [NOW + 1, NOW + 2] {
        migrate(temp.store.as_ref(), now)
            .await
            .expect("idempotent migration");
        assert_eq!(snapshot(now).await, before);
    }
    temp.close().await;
}

#[tokio::test]
async fn tree_preset_rewrite_and_audits_match_reference() {
    let temp = TempStore::new().await;
    migrate(temp.store.as_ref(), NOW).await.expect("migrate");
    let fixture: Value =
        serde_json::from_str(include_str!("fixtures/ts-tree.json")).expect("tree fixture");
    for seed in fixture["seed"].as_array().expect("seed") {
        let params = seed["params"]
            .as_array()
            .expect("params")
            .iter()
            .map(sql_value)
            .collect::<Vec<_>>();
        temp.store
            .all(seed["query"].as_str().expect("query"), &params)
            .await
            .expect("seed statement");
    }
    migrate(temp.store.as_ref(), NOW)
        .await
        .expect("tree migration");
    for (table, query) in [
        (
            "endpoints",
            "SELECT id, rules, caps FROM endpoints WHERE kind = 'agent' ORDER BY rowid",
        ),
        (
            "grants",
            "SELECT token_hash, caps FROM grants ORDER BY rowid",
        ),
        (
            "audit",
            "SELECT at, event, endpoint, ref, detail FROM audit ORDER BY id",
        ),
    ] {
        let expected = normalize(fixture["after"][table].clone());
        assert_eq!(
            normalize(json_rows(
                temp.store.read(query, &[]).await.expect("migrated rows")
            )),
            expected,
            "{table}"
        );
        migrate(temp.store.as_ref(), NOW + 1)
            .await
            .expect("idempotent rewrite");
        assert_eq!(
            normalize(json_rows(
                temp.store.read(query, &[]).await.expect("unchanged rows")
            )),
            expected,
            "{table}"
        );
    }
    temp.close().await;
}

#[tokio::test]
async fn bridge_grants_upgrade_preserves_objectives_and_leaves_existing_grants_unbound() {
    let temp = TempStore::new().await;
    let mut schema = reference_schema();
    let columns = [
        ("endpoints", "obj_spend"),
        ("endpoints", "obj_provider"),
        ("grants", "obj_bridge"),
        ("grants", "obj_provider"),
    ];
    for (table, column) in columns {
        remove_reference_column(&mut schema, table, &format!("{column} TEXT"));
    }
    for table in ["endpoints", "grants"] {
        let entry = schema.iter().find(|row| row["name"] == table).unwrap();
        temp.store
            .all(entry["sql"].as_str().unwrap(), &[])
            .await
            .expect("previous table");
    }
    temp.store
        .all(
            "INSERT INTO endpoints (id, handle, kind, created_at, objective)
             VALUES ('w', 'worker', 'agent', 1, '{}')",
            &[],
        )
        .await
        .unwrap();
    temp.store
        .all(
            "INSERT INTO grants (token_hash, issuer, under, created_at, expires_at, objective)
             VALUES ('old', 'w', 'w', 1, 2, '{}')",
            &[],
        )
        .await
        .unwrap();
    for now in [NOW, NOW + 1] {
        migrate(temp.store.as_ref(), now).await.expect("upgrade");
        for (table, column) in columns {
            let sql =
                format!("SELECT objective, {column} FROM {table} WHERE objective IS NOT NULL");
            let rows = temp.store.all(&sql, &[]).await.unwrap();
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0]["objective"], SqlValue::Text("{}".into()));
            assert_eq!(rows[0][column], SqlValue::Null);
        }
        assert!(
            temp.store
                .all("SELECT * FROM obj_bridge_grants", &[])
                .await
                .unwrap()
                .is_empty()
        );
    }
    temp.close().await;
}

#[tokio::test]
async fn reopening_an_existing_store_adds_the_mirror_index_once() {
    let temp = TempStore::new().await;
    let previous = SqliteStore::open(&temp.dir.join("relay.db")).unwrap();
    migrate(&previous, NOW).await.unwrap();
    previous
        .all("DROP INDEX IF EXISTS endpoints_mirror", &[])
        .await
        .unwrap();
    previous
        .all(
            "INSERT INTO endpoints (id, handle, kind, created_at) VALUES ('old', 'old', 'agent', 1)",
            &[],
        )
        .await
        .unwrap();
    let rows = "SELECT * FROM endpoints ORDER BY id";
    let before = previous.all(rows, &[]).await.unwrap();
    previous.close().await.unwrap();

    let store = temp.store.as_ref();
    let mut version = None;
    for now in [NOW + 1, NOW + 2] {
        migrate(store, now).await.unwrap();
        let native = json_rows(store.all(MASTER, &[]).await.unwrap());
        let expected = expected_fresh_schema(&temp, &native).await;
        assert_eq!(engine_schema(native), engine_schema(expected));
        assert_eq!(store.all(rows, &[]).await.unwrap(), before);
        if support::engine() == Engine::Sqlite {
            let current = store.all("PRAGMA schema_version", &[]).await.unwrap();
            if let Some(first) = &version {
                assert_eq!(first, &current);
            }
            version = Some(current);
        }
    }
    temp.close().await;
}

#[tokio::test]
async fn older_schema_columns_data_and_trigger_upgrade() {
    let temp = TempStore::new().await;
    migrate(temp.store.as_ref(), NOW).await.expect("migrate");
    for index in ["endpoints_process", "endpoints_hooked", "grants_bound"] {
        temp.store
            .all(&format!("DROP INDEX {index}"), &[])
            .await
            .expect("drop index");
    }
    for (table, column) in [
        ("endpoints", "process"),
        ("endpoints", "pending_stop"),
        ("messages", "link_parent"),
        ("grants", "bound_process"),
        ("deliveries", "restated_at"),
        ("activity", "agent"),
        ("idempotency", "payload_hash"),
    ] {
        temp.store
            .all(&format!("ALTER TABLE {table} DROP COLUMN {column}"), &[])
            .await
            .expect("older column set");
    }
    temp.store.all("INSERT INTO endpoints (id, handle, kind, session, created_at) VALUES ('ep_legacy', 'legacy', 'agent', 'pid:42:Thu-Oct-9-10:00:00-2026', 0)", &[]).await.expect("legacy process");
    temp.store
        .all(
            "INSERT INTO groups (name, owner, created_at) VALUES ('group', 'ep_legacy', 0)",
            &[],
        )
        .await
        .expect("legacy group");
    temp.store
        .all("DROP TRIGGER audit_no_delete", &[])
        .await
        .expect("drop trigger");
    temp.store.all("CREATE TRIGGER audit_no_delete BEFORE DELETE ON audit BEGIN SELECT RAISE(ABORT, 'old trigger'); END", &[]).await.expect("old trigger");
    migrate(temp.store.as_ref(), NOW).await.expect("upgrade");
    // Turso's writer can reuse table_info compiled before ALTER TABLE.
    let columns = temp
        .store
        .read("PRAGMA table_info(endpoints)", &[])
        .await
        .expect("endpoint columns");
    let name = SqlValue::Text("pending_stop".into());
    let mut pending_stop = columns.iter().filter(|row| row["name"] == name);
    let added = pending_stop.next().expect("pending_stop column");
    assert!(pending_stop.next().is_none());
    assert_eq!(added["type"], SqlValue::Text("TEXT".into()));
    let legacy = temp
        .store
        .read(
            "SELECT process, pending_stop FROM endpoints WHERE id = 'ep_legacy'",
            &[],
        )
        .await
        .expect("legacy endpoint");
    assert_eq!(legacy[0]["pending_stop"], SqlValue::Null);
    assert_eq!(
        legacy[0]["process"],
        SqlValue::Text("pid:42:Thu-Oct-9-10:00:00-2026".into())
    );
    let groups = temp
        .store
        .read("SELECT id FROM groups", &[])
        .await
        .expect("groups");
    let SqlValue::Text(id) = &groups[0]["id"] else {
        panic!("group id");
    };
    assert!(id.starts_with("grp_0loyw3v28"));
    assert_eq!(id.len(), 29);
    let trigger = temp
        .store
        .read(
            "SELECT sql FROM sqlite_master WHERE name = 'audit_no_delete'",
            &[],
        )
        .await
        .expect("trigger");
    let schema = reference_schema();
    let expected = schema
        .iter()
        .find(|entry| entry["name"] == "audit_no_delete")
        .expect("expected trigger");
    assert_eq!(
        flat_sql(&json_rows(trigger)[0]["sql"]),
        flat_sql(&expected["sql"])
    );
    temp.close().await;
}

#[tokio::test]
async fn failed_tree_rewrite_rolls_back_data_and_audits() {
    let temp = TempStore::new().await;
    migrate(temp.store.as_ref(), NOW).await.expect("migrate");
    temp.store
        .all("DELETE FROM relay_migrations", &[])
        .await
        .expect("reset marker");
    temp.store.all("INSERT INTO endpoints (id, handle, kind, rules, created_at) VALUES ('ep_valid', 'valid', 'agent', '{\"in\":[\"tree:self\"]}', 0), ('ep_invalid', 'invalid', 'agent', 'invalid json', 0)", &[]).await.expect("seed");
    assert!(migrate(temp.store.as_ref(), NOW).await.is_err());
    assert_eq!(
        temp.store
            .read("SELECT rules FROM endpoints WHERE id = 'ep_valid'", &[])
            .await
            .expect("rules")[0]["rules"],
        SqlValue::Text("{\"in\":[\"tree:self\"]}".into())
    );
    assert!(
        temp.store
            .read("SELECT * FROM audit", &[])
            .await
            .expect("audit")
            .is_empty()
    );
    assert!(
        temp.store
            .read("SELECT * FROM relay_migrations", &[])
            .await
            .expect("markers")
            .is_empty()
    );
    temp.close().await;
}

fn clock_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock")
        .as_millis() as i64
}

/// waits until the clock is well inside a second
async fn mid_second() -> i64 {
    loop {
        let now = clock_ms();
        if (100..500).contains(&(now % 1000)) {
            return now;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
}

#[tokio::test]
async fn audit_retention_keeps_rows_the_trigger_still_protects_within_the_second() {
    let temp = TempStore::new().await;
    migrate(temp.store.as_ref(), clock_ms())
        .await
        .expect("migrate");
    let day = 86_400_000;
    let mut settled = 0;
    for attempt in 0..10 {
        let now = mid_second().await;
        let (edge, noise) = (format!("edge-{attempt}"), "scope_refused");
        for (at, event) in [(now - 30 * day, edge.as_str()), (now - day, noise)] {
            temp.store
                .all(
                    "INSERT INTO audit (at, event, ref) VALUES (?, ?, ?)",
                    &[
                        SqlValue::Int(at),
                        SqlValue::Text(event.into()),
                        SqlValue::Text(format!("attempt-{attempt}")),
                    ],
                )
                .await
                .expect("audit row");
        }
        let pruned = prune_audit(temp.store.as_ref(), Some(30 * 86_400)).await;
        if clock_ms() / 1000 != now / 1000 {
            continue;
        }
        pruned.expect("a prune inside the second the rows reach their cutoff");
        assert_eq!(
            temp.store
                .read(
                    "SELECT count(*) AS n FROM audit WHERE ref = ?",
                    &[SqlValue::Text(format!("attempt-{attempt}"))],
                )
                .await
                .expect("remaining")[0]["n"],
            SqlValue::Int(2)
        );
        settled += 1;
        if settled == 3 {
            break;
        }
    }
    assert!(settled > 0, "no attempt finished inside its second");
    temp.close().await;
}

#[tokio::test]
async fn audit_retention_honors_forever_noise_limit_and_append_only_trigger() {
    let temp = TempStore::new().await;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock")
        .as_millis() as i64;
    migrate(temp.store.as_ref(), now).await.expect("migrate");
    let day = 86_400_000;
    for (at, event) in [
        (now - 31 * day, "expired"),
        (now - 2 * day, "kept"),
        (now - day + 60_000, "scope_refused"),
    ] {
        temp.store
            .all(
                "INSERT INTO audit (at, event) VALUES (?, ?)",
                &[SqlValue::Int(at), SqlValue::Text(event.into())],
            )
            .await
            .expect("audit row");
    }
    temp.store.all("WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 5001) INSERT INTO audit (at, event) SELECT ?, 'scope_refused' FROM n", &[SqlValue::Int(now - 2 * day)]).await.expect("noise backlog");
    assert_eq!(
        prune_audit(temp.store.as_ref(), None)
            .await
            .expect("keep forever"),
        0
    );
    assert_eq!(
        prune_audit(temp.store.as_ref(), Some(30 * 86_400))
            .await
            .expect("first prune"),
        5001
    );
    assert_eq!(
        prune_audit(temp.store.as_ref(), Some(30 * 86_400))
            .await
            .expect("second prune"),
        1
    );
    assert_eq!(
        prune_audit(temp.store.as_ref(), Some(30 * 86_400))
            .await
            .expect("empty prune"),
        0
    );
    assert_eq!(
        temp.store
            .read("SELECT count(*) AS n FROM audit", &[])
            .await
            .expect("remaining")[0]["n"],
        SqlValue::Int(2)
    );
    assert!(temp.store.all("DELETE FROM audit", &[]).await.is_err());
    assert!(
        temp.store
            .all("UPDATE audit SET detail = '{}'", &[])
            .await
            .is_err()
    );
    temp.close().await;
}

#[tokio::test]
async fn remember_local_session_keys_once() {
    let temp = TempStore::new().await;
    let store = temp.store.as_ref();
    migrate(store, NOW).await.expect("fresh");
    for statement in [
        "DROP INDEX endpoints_session_key",
        "ALTER TABLE endpoints DROP COLUMN session_key",
        "DROP TABLE aliases",
        "INSERT INTO endpoints (id,handle,kind,created_at,process,session,token_hash,parent_ep,hook_ended,remote) VALUES
        ('a','custom','agent',0,'pid:7:start','env:team',NULL,NULL,NULL,NULL),
        ('b','token','agent',0,'pid:8:Sat-10:10',NULL,'hash',NULL,1,NULL),
        ('c','idle','agent',0,'pid:9:0',NULL,NULL,NULL,NULL,NULL),
        ('d','bare','agent',0,'pid:9','k',NULL,NULL,NULL,NULL),
        ('e','bad','agent',0,'pid:1:bad key','k',NULL,NULL,NULL,NULL),
        ('f','remote','agent',0,'pid:1:x','k',NULL,NULL,NULL,'desk/r'),
        ('g','gone:g','agent',0,'pid:1:x','k',NULL,NULL,NULL,NULL),
        ('h','_gone_h','agent',0,'pid:1:x','k',NULL,NULL,NULL,NULL),
        ('i','sub','agent',0,'pid:1:x','sub:s:root',NULL,NULL,NULL,NULL),
        ('j','child','agent',0,'pid:1:x',NULL,NULL,'a',NULL,NULL),
        ('k','left','agent',0,'pid:1:x',NULL,NULL,NULL,1,NULL)",
    ] {
        store.all(statement,&[]).await.expect("legacy schema");
    }
    migrate(store, NOW).await.expect("upgrade");
    let keys = "SELECT id,session_key FROM endpoints WHERE session_key IS NOT NULL ORDER BY id";
    assert_eq!(
        json_rows(store.read(keys, &[]).await.expect("keys")),
        json!([
            {"id":"a","session_key":"env:team"},{"id":"b","session_key":"pid:8:Sat-10:10"},{"id":"c","session_key":"pid:9:0"}
        ])
    );
    store
        .all(
            "UPDATE endpoints SET session_key = NULL WHERE id = 'a'",
            &[],
        )
        .await
        .expect("clear");
    store.all("INSERT INTO endpoints (id,handle,kind,process,created_at) VALUES ('old','old','agent','pid:9:0',0)",&[]).await.expect("old insert");
    store.all("INSERT INTO aliases (handle,endpoint,created_at) VALUES ('custom','b',0),('lost','missing',0),('far','f',0),('gone','h',0),('good','c',0)",&[]).await.expect("aliases");
    migrate(store, NOW).await.expect("repeat");
    assert_eq!(store.read(keys, &[]).await.expect("no replay").len(), 2);
    assert_eq!(
        json_rows(
            store
                .read("SELECT handle FROM aliases", &[])
                .await
                .expect("valid aliases")
        ),
        json!([{"handle":"good"}])
    );
    temp.close().await;
}
