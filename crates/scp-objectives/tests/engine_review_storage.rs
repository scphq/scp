#![cfg(feature = "engine")]
#[path = "support/count.rs"]
mod count;
mod support;

use count::Counting;
use scp_objectives::{
    engine::{Dialect, ObjSql, Row, new_id, schema, sql},
    store::{PostgresObjStore, SqliteObjStore},
};
use serde_json::{Value, json};
use std::{
    fs,
    path::PathBuf,
    sync::{Arc, atomic::Ordering},
};
use support::{START, World, human, store};

const OLD: &[u8] = include_bytes!("fixtures/review/pre-review.sqlite");
const MARKED: &[u8] = include_bytes!("fixtures/review/marked.sqlite");
const SETTINGS: &str = r#"{"future":[null, 9007199254740993,1.20e+2],"fleet":true}"#;
const MATERIAL: &str = "1e1c6c97ceef369ae39001dcd2902740b2733df9e36498f62479a236360ad722";
const GUARDS: &str = "SELECT name, sql FROM sqlite_master WHERE type = 'trigger'
                      AND name GLOB 'obj_review_guard_v1_*' ORDER BY name";
const MARKER: &str = "SELECT generation FROM obj_review_policy WHERE space = ''";
const PROBE: &str = "SELECT 1 FROM obj_review_policy WHERE space = ''";

fn dialect() -> Dialect {
    if std::env::var("SCP_TEST_PG_URL")
        .or_else(|_| std::env::var("SCP_RELAY_TEST_PG"))
        .is_ok()
    {
        Dialect::Postgres
    } else {
        Dialect::Sqlite
    }
}

async fn selected() -> Arc<dyn ObjSql> {
    let sql = store().await;
    assert_eq!(sql.dialect(), dialect());
    sql
}

struct Fixture(PathBuf);

impl Fixture {
    fn new(bytes: &[u8]) -> Self {
        let dir = std::env::temp_dir().join(new_id("review", START));
        fs::create_dir(&dir).unwrap();
        fs::write(dir.join("store.sqlite"), bytes).unwrap();
        Self(dir)
    }

    async fn open(&self) -> Arc<dyn ObjSql> {
        let path = self.0.join("store.sqlite");
        let store = SqliteObjStore::open(path.to_str().unwrap()).await.unwrap();
        assert_eq!(store.dialect(), Dialect::Sqlite);
        Arc::new(store)
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

async fn rows(db: &dyn ObjSql, query: &str) -> Vec<Row> {
    db.all(query, &[]).await.unwrap()
}

async fn one(db: &dyn ObjSql, query: &str) -> Row {
    let mut result = rows(db, query).await;
    assert_eq!(result.len(), 1, "{query}");
    result.pop().unwrap()
}

async fn snapshot(w: &World) -> Value {
    let mut data = json!({});
    for (table, order) in [
        ("obj_spaces", "id"),
        ("obj_items", "id"),
        ("obj_events", "space, seq"),
        ("obj_review_policy", "space"),
        ("obj_reviews", "id"),
        ("obj_review_items", "item"),
        ("obj_subs", "target, principal"),
        ("obj_notifs", "id"),
        ("obj_terms", "space, term, item"),
        ("obj_idem", "caller, client_id"),
    ] {
        let all = rows(
            w.obj.sql(),
            &format!("SELECT * FROM {table} ORDER BY {order}"),
        )
        .await;
        data[table] = Value::Array(all.iter().map(Row::to_json).collect());
    }
    if w.obj.reviews_enabled() {
        data["journal"] = json!(w.journal().await);
    }
    let state = w.state.lock().unwrap();
    data["emitted"] = json!(state.emitted);
    data["delivered"] = json!(state.delivered);
    data
}

async fn ok(w: &World, method: &str, params: Value) -> Value {
    w.ok(&human(), method, params).await
}

fn policy(required: bool) -> Value {
    if required {
        json!({"mode":"required","reviewer":"human"})
    } else {
        json!({"mode":"none"})
    }
}

fn change_policy(required: bool) -> Value {
    json!({"space":"scp","set":{"settings":{"review":policy(required)}},"reason":"Change policy"})
}

async fn space(w: &World, slug: &str, required: bool) {
    let mut p = json!({"slug":slug,"key":slug.to_uppercase(),"access":"org_write"});
    if required {
        p["settings"] = json!({"review":policy(true)});
    }
    ok(w, "obj_space_create", p).await;
}

async fn issue(w: &World, space: &str) -> String {
    let result = ok(
        w,
        "obj_create",
        json!({"kind":"issue","space":space,"title":"Retry"}),
    )
    .await;
    result["id"].as_str().unwrap().to_owned()
}

async fn pins(w: &World, item: &str, reviewer: &str) -> Value {
    let page = ok(w, "obj_reviews", json!({"item":item})).await;
    json!({
        "item":item, "if_version":page["version"], "if_material":page["material"],
        "if_review":page["latest_id"], "reviewer":reviewer, "request_note":"Check retry"
    })
}

async fn request(w: &World, item: &str) -> Value {
    w.member("mb_peer");
    let params = pins(w, item, "mb_peer").await;
    ok(w, "obj_review_request", params).await["review"].clone()
}

async fn approve(w: &World, round: &Value) {
    let result = w
        .ok(
            &w.member("mb_peer"),
            "obj_review_decide",
            json!({
                "item":round["item"],"review":round["id"],"decision":"approved","comment":"Checked"
            }),
        )
        .await;
    assert_eq!(result["review"]["state"], "approved");
}

#[tokio::test]
async fn p16_retained_after_reopen() {
    let fixture = Fixture::new(&[]);
    let pool = support::pg_pool().await;
    let open = || async {
        match &pool {
            Some(pool) => Arc::new(PostgresObjStore::from_pool(pool.clone())) as Arc<dyn ObjSql>,
            None => fixture.open().await,
        }
    };
    let first = World::with_reviews(open().await, true).await;
    first.member("mb_worker");
    first.agent("ep_worker");
    first
        .state
        .lock()
        .unwrap()
        .controllers
        .insert("ep_worker".into(), Some("mb_worker".into()));
    space(&first, "scp", true).await;
    let item = issue(&first, "scp").await;
    let assign = |item: &str| json!({"item":item,"set":{"agent":"ep_worker"}});
    ok(&first, "obj_update", assign(&item)).await;
    approve(&first, &request(&first, &item).await).await;
    rows(
        first.obj.sql(),
        "CREATE TABLE test_claimants (agent TEXT PRIMARY KEY, claimant TEXT NOT NULL)",
    )
    .await;
    rows(
        first.obj.sql(),
        "INSERT INTO test_claimants VALUES ('ep_worker', 'mb_worker')",
    )
    .await;
    drop(first);

    let w = World::with_reviews(open().await, true).await;
    let sql = w.obj.sql();
    let proof = one(sql, "SELECT agent, claimant FROM test_claimants").await;
    let worker = proof.str("agent").unwrap();
    let claimant = proof.str("claimant").unwrap();
    w.agent(&worker);
    w.member(&claimant);
    w.member("mb_peer");
    w.state.lock().unwrap().retained.insert(worker, claimant);
    assert_eq!(
        one(sql, "SELECT review_contributors FROM obj_items")
            .await
            .str("review_contributors")
            .unwrap(),
        r#"["ep_human","mb_worker"]"#
    );
    let done = ok(
        &w,
        "obj_update",
        json!({"item":item,"set":{"state":"done"}}),
    )
    .await;
    assert_eq!(done["state"], "done");

    let fresh = issue(&w, "scp").await;
    ok(&w, "obj_update", assign(&fresh)).await;
    let params = pins(&w, &fresh, "mb_worker").await;
    let err = w
        .call(&human(), "obj_review_request", params)
        .await
        .unwrap_err();
    assert_eq!(err.message, "Reviewer is ineligible");
    approve(&w, &request(&w, &fresh).await).await;
}

async fn fenced(w: &World, method: &str, params: Value) {
    let e = w.call(&human(), method, params).await.unwrap_err();
    assert_eq!(e.code.as_str(), "unavailable");
    assert_eq!(e.message, "this home requires review support");
}

async fn no_pg_triggers(db: &dyn ObjSql) {
    assert_eq!(db.dialect(), Dialect::Postgres);
    assert!(
        rows(
            db,
            "SELECT t.tgname::text FROM pg_trigger t
        JOIN pg_class c ON c.oid = t.tgrelid JOIN pg_namespace n ON n.oid = c.relnamespace
        WHERE n.nspname = current_schema() AND NOT t.tgisinternal"
        )
        .await
        .is_empty()
    );
}

async fn seed_postgres(src: &dyn ObjSql, db: &dyn ObjSql) {
    for table in [
        "obj_spaces",
        "obj_items",
        "obj_events",
        "obj_subs",
        "obj_notifs",
        "obj_terms",
    ] {
        let ddl = one(
            src,
            &format!("SELECT sql FROM sqlite_master WHERE type = 'table' AND name = '{table}'"),
        )
        .await
        .str("sql")
        .unwrap();
        rows(db, &schema::postgres(&ddl)).await;
        let data = rows(src, &format!("SELECT * FROM {table}")).await;
        let json = Value::Array(data.iter().map(Row::to_json).collect());
        db.all(
            &format!(
                "INSERT INTO {table} SELECT * FROM json_populate_recordset(NULL::{table}, ?::json)"
            ),
            &[json.to_string().into()],
        )
        .await
        .unwrap();
    }
    rows(db, "ALTER TABLE obj_items DROP COLUMN last_agent").await;
}

async fn indexes(db: &dyn ObjSql) {
    let query = match db.dialect() {
        Dialect::Sqlite => "SELECT name FROM sqlite_master WHERE type = 'index'",
        Dialect::Postgres => {
            "SELECT indexname::text AS name FROM pg_indexes WHERE schemaname = current_schema()"
        }
    };
    let names = rows(db, query).await;
    for name in [
        "obj_items_number",
        "obj_items_due_order",
        "obj_items_last_agent",
        "obj_reviews_item",
        "obj_reviews_reviewer",
        "obj_reviews_space",
        "obj_reviews_open",
    ] {
        assert!(
            names.iter().any(|r| r.str("name").unwrap() == name),
            "{name}"
        );
    }
}

const INSERT: &str =
    "INSERT INTO obj_items (id, space, number, kind, title, body, state, state_cat,
    priority, prio_rank, creator, path, depth, rank, created_at, updated_at, version)
    SELECT 'obj_old_' || id, id, next_number, 'issue', 'Imported', '', ?, ?, 0, 5, created_by,
    '/obj_old_' || id || '/', 0, 'j0000', 1, 1, 1 FROM obj_spaces WHERE slug = ?";
const CLOSE: &str = "UPDATE obj_items SET state = 'done', state_cat = 'completed',
                     version = version + 1 WHERE id = ?";
const SETTINGS_WRITE: &str = "UPDATE obj_spaces SET settings = ? WHERE slug = ?";

async fn check_approval(w: &World) {
    let page = ok(w, "obj_reviews", json!({"item":"SCP-1"})).await;
    assert_eq!(page["version"], 1);
    assert_eq!(page["material"], MATERIAL);
    assert_eq!(page["reviews"].as_array().unwrap().len(), 1);
    let r = &page["reviews"][0];
    assert_eq!(page["latest_id"], r["id"]);
    assert_eq!(r["material"], MATERIAL);
    assert_eq!(r["generation"], 1);
    assert_eq!(r["reviewer"], "mb_peer");
    assert_eq!(r["request_note"], "Check retry");
    assert_eq!(r["comment"], "Checked");
    assert_eq!(r["state"], "approved");
    assert_eq!(r["used_version"], Value::Null);
    let raw = one(w.obj.sql(), "SELECT * FROM obj_items WHERE number = 1").await;
    assert_eq!(raw.int("child_epoch").unwrap(), 1);
    assert_eq!(
        raw.str("review_contributors").unwrap(),
        r#"["ep_bob","ep_human"]"#
    );
    let event = one(
        w.obj.sql(),
        "SELECT e.seq, e.changes FROM obj_events e
        JOIN obj_reviews r ON e.space = r.space AND e.seq = r.request_seq AND e.item = r.item",
    )
    .await;
    assert_eq!(event.to_json()["seq"], r["request_seq"]);
    let changes: Value = serde_json::from_str(&event.str("changes").unwrap()).unwrap();
    assert_eq!(changes["review"]["to"]["id"], r["id"]);
}

#[tokio::test]
async fn old_up_down_up() {
    let fixture = Fixture::new(OLD);
    let old = fixture.open().await;
    let db = match dialect() {
        Dialect::Sqlite => old.clone(),
        Dialect::Postgres => {
            let pg = selected().await;
            seed_postgres(old.as_ref(), pg.as_ref()).await;
            pg
        }
    };
    assert_eq!(db.dialect(), dialect());
    let original = "SELECT id, title, body, owner, creator, version, updated_at FROM obj_items WHERE number = 1";
    let before = one(db.as_ref(), original).await;
    let events = rows(db.as_ref(), "SELECT * FROM obj_events ORDER BY seq").await;
    let first = World::with_reviews(db.clone(), false).await;
    first.obj.migrate().await.unwrap();
    assert!(first.obj.reviews_enabled());
    let sql = first.obj.sql();
    indexes(sql).await;
    assert_eq!(one(sql, original).await, before);
    assert_eq!(
        rows(sql, "SELECT * FROM obj_events ORDER BY seq").await,
        events
    );
    assert_eq!(
        one(sql, "SELECT settings FROM obj_spaces")
            .await
            .str("settings")
            .unwrap(),
        SETTINGS
    );
    for table in ["obj_reviews", "obj_review_items", "obj_review_policy"] {
        assert!(
            rows(sql, &format!("SELECT * FROM {table}"))
                .await
                .is_empty()
        );
    }
    let view = ok(&first, "obj_get", json!({"item":"SCP-1","reviews":true})).await;
    assert_eq!(view["body"], "café\n雪");
    assert_eq!(view["review"]["mode"], "none");
    assert_eq!(view["review"]["latest"], Value::Null);
    assert!(first.state.lock().unwrap().emitted.is_empty());
    assert!(first.journal().await.is_empty());
    drop(first);

    let legacy = match dialect() {
        Dialect::Sqlite => fixture.open().await,
        Dialect::Postgres => db.clone(),
    };
    legacy
        .all(INSERT, &["backlog".into(), "backlog".into(), "scp".into()])
        .await
        .unwrap();
    rows(
        legacy.as_ref(),
        "UPDATE obj_spaces SET next_number = next_number + 1",
    )
    .await;
    rows(
        legacy.as_ref(),
        "UPDATE obj_items SET title = 'Edited', version = version + 1 WHERE number = 2",
    )
    .await;
    drop(legacy);

    let w = World::with_reviews(db.clone(), true).await;
    let sql = w.obj.sql();
    indexes(sql).await;
    assert_eq!(one(sql, original).await, before);
    let items = rows(sql, "SELECT * FROM obj_items ORDER BY number").await;
    assert_eq!(items.len(), 2);
    for row in &items {
        assert_eq!(row.str("review_contributors").unwrap(), "[]");
        assert_eq!(row.int("child_epoch").unwrap(), 0);
        assert!(row.0.contains_key("last_agent"));
        assert!(row.get("last_agent").is_null());
    }
    let e = sql
        .all(
            "UPDATE obj_items SET child_epoch = -1 WHERE number = 2",
            &[],
        )
        .await
        .unwrap_err();
    assert!(sql::is_storage(&e));
    assert_eq!(
        rows(sql, "SELECT * FROM obj_items ORDER BY number").await,
        items
    );
    assert_eq!(items[1].str("title").unwrap(), "Edited");
    assert_eq!(items[1].int("version").unwrap(), 2);
    ok(&w, "obj_space_update", change_policy(true)).await;
    let text = one(sql, "SELECT settings FROM obj_spaces")
        .await
        .str("settings")
        .unwrap();
    assert!(text.contains(r#""future":[null, 9007199254740993,1.20e+2]"#));
    ok(
        &w,
        "obj_create",
        json!({"kind":"issue","parent":"SCP-1","title":"Child"}),
    )
    .await;
    let rejected = pins(&w, "SCP-1", "ep_bob").await;
    let saved = snapshot(&w).await;
    let e = w
        .call(&human(), "obj_review_request", rejected)
        .await
        .unwrap_err();
    assert_eq!(e.code.as_str(), "scope_refused");
    assert_eq!(e.detail.unwrap()["reason"], "review_ineligible");
    assert_eq!(snapshot(&w).await, saved);
    let round = request(&w, "SCP-1").await;
    approve(&w, &round).await;
    w.obj.migrate().await.unwrap();
    check_approval(&w).await;
    if dialect() == Dialect::Sqlite {
        if let Ok(path) = std::env::var("SCP_TEST_REVIEW_EXPORT") {
            sql.all("VACUUM INTO ?", &[path.into()]).await.unwrap();
        }
        let marked = Fixture::new(MARKED);
        let incoming = World::with_reviews(marked.open().await, true).await;
        incoming.member("mb_peer");
        check_approval(&incoming).await;
        let closed = ok(
            &incoming,
            "obj_update",
            json!({"item":"SCP-1","set":{"state":"done"}}),
        )
        .await;
        assert_eq!(closed["version"], 2);
        let used = one(incoming.obj.sql(), "SELECT used_version FROM obj_reviews").await;
        assert_eq!(used.int("used_version").unwrap(), 2);
    } else {
        no_pg_triggers(sql).await;
    }
    ok(&w, "obj_space_update", change_policy(false)).await;
    rows(sql, "DELETE FROM obj_review_policy WHERE space = ''").await;
    w.obj.migrate().await.unwrap();
    assert_eq!(one(sql, MARKER).await.int("generation").unwrap(), 1);
    rows(sql, "UPDATE obj_review_policy SET generation = 0").await;
    w.obj.migrate().await.unwrap();
    assert_eq!(one(sql, MARKER).await.int("generation").unwrap(), 0);
    let off = World::with_store(db).await;
    fenced(&off, "obj_release", json!({"agent":"ep_worker"})).await;
}

async fn blocked(
    w: &World,
    writer: &mut sqlx::SqliteConnection,
    prepare: Option<&str>,
    statement: &str,
    params: &[&str],
) {
    use sqlx::Connection;

    let before = snapshot(w).await;
    let mut tx = writer.begin().await.unwrap();
    for q in [
        "UPDATE obj_spaces SET seq = seq + 1, next_number = next_number + 1 WHERE slug = 'scp'",
        "UPDATE obj_items SET r_completed = r_completed + 1, p_completed = p_completed + 1
         WHERE space = (SELECT id FROM obj_spaces WHERE slug = 'scp') AND number = 1",
        "INSERT INTO obj_events (space, seq, id, at, actor, type, summary)
         SELECT id, seq, 'old', 1, created_by, 'updated', 'old' FROM obj_spaces WHERE slug = 'scp'",
    ] {
        assert_eq!(
            sqlx::query(q)
                .execute(&mut *tx)
                .await
                .unwrap()
                .rows_affected(),
            1
        );
    }
    if let Some(q) = prepare {
        assert_eq!(
            sqlx::query(q)
                .execute(&mut *tx)
                .await
                .unwrap()
                .rows_affected(),
            1
        );
    }
    let mut write = sqlx::query(statement);
    for value in params {
        write = write.bind(*value);
    }
    let err = write.execute(&mut *tx).await.unwrap_err();
    assert_eq!(
        err.as_database_error().unwrap().message(),
        "review required: this store needs an engine with review support"
    );
    tx.rollback().await.unwrap();
    assert_eq!(snapshot(w).await, before);
}

async fn guarded(w: &World, writer: &mut sqlx::SqliteConnection, slug: &str, item: &str) {
    blocked(w, writer, None, CLOSE, &[item]).await;
    blocked(w, writer, None, INSERT, &["done", "completed", slug]).await;
    blocked(w, writer, None, SETTINGS_WRITE, &["{}", slug]).await;
}

async fn unguarded(db: &dyn ObjSql, slug: &str, item: &str) {
    db.all(CLOSE, &[item.into()]).await.unwrap();
    db.all(INSERT, &["done".into(), "completed".into(), slug.into()])
        .await
        .unwrap();
    db.all(SETTINGS_WRITE, &["{}".into(), slug.into()])
        .await
        .unwrap();
    let closed = db
        .all(
            "SELECT id FROM obj_items WHERE state_cat = 'completed'
        AND space = (SELECT id FROM obj_spaces WHERE slug = ?)",
            &[slug.into()],
        )
        .await
        .unwrap();
    assert_eq!(closed.len(), 2);
}

#[tokio::test]
async fn legacy_guard_matrix() {
    use sqlx::{Connection, sqlite::SqliteConnectOptions};

    if dialect() != Dialect::Sqlite {
        return;
    }
    let fixture = Fixture::new(&[]);
    let db = fixture.open().await;
    let w = World::with_reviews(db.clone(), true).await;
    let sql = w.obj.sql();
    space(&w, "scp", true).await;
    let parent = issue(&w, "scp").await;
    let child = ok(
        &w,
        "obj_create",
        json!({
            "kind":"issue","parent":parent,"title":"Child"
        }),
    )
    .await;
    let item = child["id"].as_str().unwrap();
    let options = SqliteConnectOptions::new().filename(fixture.0.join("store.sqlite"));
    let mut writer = sqlx::SqliteConnection::connect_with(&options)
        .await
        .unwrap();
    guarded(&w, &mut writer, "scp", item).await;
    for bad in [
        "{broken",
        r#"{"review":null}"#,
        r#"{"review":[]}"#,
        r#"{"review":"required"}"#,
    ] {
        blocked(&w, &mut writer, None, SETTINGS_WRITE, &[bad, "scp"]).await;
    }
    let pending = request(&w, item).await;
    blocked(&w, &mut writer, None, CLOSE, &[item]).await;
    approve(&w, &pending).await;
    blocked(&w, &mut writer, None, CLOSE, &[&parent]).await;
    for setup in [
        "UPDATE obj_items SET state = 'canceled', state_cat = 'canceled', version = version + 1 WHERE number = 2",
        "UPDATE obj_items SET archived_at = 1, version = version + 1 WHERE number = 2",
    ] {
        blocked(&w, &mut writer, Some(setup), CLOSE, &[item]).await;
    }
    sql.all(CLOSE, &[item.into()]).await.unwrap();
    let view = ok(&w, "obj_get", json!({"item":item,"reviews":true})).await;
    assert_eq!(view["state_category"], "completed");
    assert_eq!(view["review"]["latest"]["state"], "approved");
    assert_eq!(view["review"]["latest"]["used_version"], Value::Null);

    let second = issue(&w, "scp").await;
    let round = request(&w, &second).await;
    approve(&w, &round).await;
    ok(
        &w,
        "obj_update",
        json!({"item":second,"set":{"state":"done"}}),
    )
    .await;
    let open = ok(
        &w,
        "obj_update",
        json!({"item":second,"set":{"state":"todo"}}),
    )
    .await;
    blocked(&w, &mut writer, None, CLOSE, &[&second]).await;
    let next = open["version"].as_i64().unwrap() + 1;
    sql.all(
        "UPDATE obj_reviews SET used_version = ? WHERE item = ?",
        &[next.into(), (&second).into()],
    )
    .await
    .unwrap();
    sql.all(CLOSE, &[(&second).into()]).await.unwrap();
    let closed = ok(&w, "obj_get", json!({"item":second})).await;
    assert_eq!(closed["version"], next);
    assert_eq!(closed["state_category"], "completed");

    space(&w, "broken", false).await;
    let broken = issue(&w, "broken").await;
    sql.all(SETTINGS_WRITE, &["{broken".into(), "broken".into()])
        .await
        .unwrap();
    assert_eq!(
        w.code(&human(), "obj_get", json!({"item":broken})).await,
        "unavailable"
    );
    unguarded(sql, "broken", &broken).await;

    space(&w, "other", true).await;
    let other = issue(&w, "other").await;
    let initial = rows(sql, GUARDS).await;
    assert_eq!(initial.len(), 3);
    ok(&w, "obj_space_update", change_policy(false)).await;
    guarded(&w, &mut writer, "other", &other).await;
    assert_eq!(rows(sql, GUARDS).await, initial);
    assert_eq!(one(sql, MARKER).await.int("generation").unwrap(), 1);
    for (id, fields) in [
        (item, "state = 'canceled', state_cat = 'canceled'"),
        (
            second.as_str(),
            "state = 'todo', state_cat = 'unstarted', archived_at = 1",
        ),
    ] {
        sql.all(
            &format!("UPDATE obj_items SET {fields} WHERE id = ?"),
            &[id.into()],
        )
        .await
        .unwrap();
        sql.all(CLOSE, &[id.into()]).await.unwrap();
        let closed = sql
            .all("SELECT state_cat FROM obj_items WHERE id = ?", &[id.into()])
            .await
            .unwrap();
        assert_eq!(closed[0].str("state_cat").unwrap(), "completed");
    }
    sql.all(CLOSE, &[(&parent).into()]).await.unwrap();
    sql.all(INSERT, &["done".into(), "completed".into(), "scp".into()])
        .await
        .unwrap();
    sql.all(SETTINGS_WRITE, &["{}".into(), "scp".into()])
        .await
        .unwrap();
    ok(&w, "obj_space_update", change_policy(true)).await;
    sql.all(CLOSE, &[(&parent).into()]).await.unwrap();
    ok(
        &w,
        "obj_update",
        json!({"item":parent,"set":{"state":"todo"}}),
    )
    .await;
    guarded(&w, &mut writer, "scp", &parent).await;

    rows(
        sql,
        "CREATE TRIGGER unrelated AFTER UPDATE ON obj_spaces BEGIN SELECT 1; END",
    )
    .await;
    rows(sql, "DROP TRIGGER obj_review_guard_v1_done").await;
    rows(sql, "DROP TRIGGER obj_review_guard_v1_settings").await;
    rows(sql, "CREATE TRIGGER obj_review_guard_v1_settings AFTER UPDATE ON obj_spaces BEGIN SELECT 1; END").await;
    let damaged = rows(sql, GUARDS).await;
    assert_eq!(damaged.len(), 2);
    schema::migrate(db.as_ref()).await.unwrap();
    assert_eq!(rows(sql, GUARDS).await, damaged);
    w.obj.migrate().await.unwrap();
    assert_eq!(rows(sql, GUARDS).await, initial);
    assert_eq!(
        rows(
            sql,
            "SELECT name FROM sqlite_master WHERE type = 'trigger' AND name = 'unrelated'"
        )
        .await
        .len(),
        1
    );
    let version = one(sql, "PRAGMA schema_version").await;
    w.obj.migrate().await.unwrap();
    assert_eq!(one(sql, "PRAGMA schema_version").await, version);
    guarded(&w, &mut writer, "scp", &parent).await;
}

#[tokio::test]
async fn guard_text_postgres_absent() {
    let db = selected().await;
    let w = World::with_reviews(db.clone(), false).await;
    space(&w, "scp", true).await;
    let item = issue(&w, "scp").await;
    let sql = w.obj.sql();
    w.obj.migrate().await.unwrap();
    assert_eq!(one(sql, MARKER).await.int("generation").unwrap(), 1);
    match dialect() {
        Dialect::Postgres => no_pg_triggers(sql).await,
        Dialect::Sqlite => {
            let fixture = Fixture::new(MARKED);
            let reference = fixture.open().await;
            let expected = rows(reference.as_ref(), GUARDS).await;
            let installed = rows(sql, GUARDS).await;
            assert_eq!(expected.len(), 3);
            assert_eq!(installed.len(), expected.len());
            for (a, b) in installed.iter().zip(&expected) {
                let tokens = |r: &Row| {
                    r.str("sql")
                        .unwrap()
                        .split_whitespace()
                        .collect::<Vec<_>>()
                        .join(" ")
                };
                assert_eq!(tokens(a), tokens(b));
            }
        }
    }
    let off = World::with_store(db).await;
    let before = snapshot(&w).await;
    fenced(
        &off,
        "obj_update",
        json!({"item":item,"set":{"state":"done"}}),
    )
    .await;
    fenced(
        &off,
        "obj_create",
        json!({"kind":"issue","space":"scp","title":"Next"}),
    )
    .await;
    assert_eq!(snapshot(&w).await, before);
    assert!(off.state.lock().unwrap().emitted.is_empty());
}

#[tokio::test]
async fn guard_text_sqlite_exact() {
    use scp_objectives::engine::Objectives;
    use sqlx::{Connection, sqlite::SqliteConnectOptions};
    use std::sync::{Mutex, OnceLock};
    use support::{Host, State};

    const MASTER: &str = "SELECT rowid, * FROM sqlite_master ORDER BY rowid";
    static INSERT_GUARD: OnceLock<String> = OnceLock::new();

    let fixture = Fixture::new(MARKED);
    let db = Arc::new(Counting::new(fixture.open().await));
    let state = Arc::new(Mutex::new(State {
        guards: true,
        ..Default::default()
    }));
    let obj = Objectives::new(db.clone(), Arc::new(Host(state.clone())), None);
    let w = World { obj, state };
    let sql = w.obj.sql();
    let before = rows(sql, MASTER).await;
    let mut expected = rows(sql, GUARDS).await;
    assert_eq!(expected.len(), 3);
    for row in &mut expected {
        let old = row.str("sql").unwrap();
        let (predicate, body) = old.split_once("\n    BEGIN SELECT RAISE").unwrap();
        row.0.insert(
            "sql".into(),
            format!("{predicate} BEGIN SELECT RAISE{body}").into(),
        );
    }

    let item = one(sql, "SELECT id FROM obj_items WHERE number = 2")
        .await
        .str("id")
        .unwrap();
    let options = SqliteConnectOptions::new().filename(fixture.0.join("store.sqlite"));
    let mut writer = sqlx::SqliteConnection::connect_with(&options)
        .await
        .unwrap();
    let create = INSERT_GUARD.get_or_init(|| {
        expected
            .iter()
            .find(|r| r.str("name").unwrap() == "obj_review_guard_v1_insert")
            .unwrap()
            .str("sql")
            .unwrap()
    });
    *db.fail_statement.lock().unwrap() = Some((create.as_str(), 1));
    assert_eq!(
        w.obj.migrate().await.unwrap_err().code.as_str(),
        "unavailable"
    );
    assert!(db.fail_statement.lock().unwrap().is_none());
    assert!(
        db.signed
            .lock()
            .unwrap()
            .contains_key("DROP TRIGGER obj_review_guard_v1_insert")
    );
    assert_eq!(rows(sql, MASTER).await, before);
    guarded(&w, &mut writer, "scp", &item).await;

    let w = World::with_reviews(db, false).await;
    let sql = w.obj.sql();
    assert_eq!(rows(sql, GUARDS).await, expected);
    guarded(&w, &mut writer, "scp", &item).await;
    let installed = rows(sql, MASTER).await;
    let version = one(sql, "PRAGMA schema_version").await;
    w.obj.migrate().await.unwrap();
    assert_eq!(rows(sql, MASTER).await, installed);
    assert_eq!(one(sql, "PRAGMA schema_version").await, version);
}

async fn activation_failure(w: &World, db: &Counting) {
    let (fail, restore) = match db.dialect() {
        Dialect::Sqlite => (
            "CREATE TRIGGER fail_event BEFORE INSERT ON obj_events BEGIN SELECT RAISE(ABORT, 'no event'); END",
            "DROP TRIGGER fail_event",
        ),
        Dialect::Postgres => (
            "ALTER TABLE obj_events ADD CONSTRAINT fail_event CHECK (type <> 'space') NOT VALID",
            "ALTER TABLE obj_events DROP CONSTRAINT fail_event",
        ),
    };
    let before = snapshot(w).await;
    let mut activate = change_policy(true);
    activate["client_id"] = json!("activate");
    rows(db, fail).await;
    assert_eq!(
        w.code(&human(), "obj_space_update", activate.clone()).await,
        "unavailable"
    );
    rows(db, restore).await;
    assert_eq!(snapshot(w).await, before);
    assert!(rows(db, MARKER).await.is_empty());
    if db.dialect() == Dialect::Sqlite {
        assert!(rows(db, GUARDS).await.is_empty());
        // Fail the last DDL statement after the first two guards have been installed.
        static LAST: std::sync::OnceLock<String> = std::sync::OnceLock::new();
        let create = LAST.get_or_init(|| {
            db.signed
                .lock()
                .unwrap()
                .keys()
                .find(|s| {
                    s.starts_with("CREATE TRIGGER ") && s.contains(" obj_review_guard_v1_insert ")
                })
                .unwrap()
                .clone()
        });
        *db.fail_statement.lock().unwrap() = Some((create.as_str(), 1));
        assert_eq!(
            w.code(&human(), "obj_space_update", activate).await,
            "unavailable"
        );
        assert!(db.fail_statement.lock().unwrap().is_none());
        assert!(rows(db, GUARDS).await.is_empty());
        assert_eq!(snapshot(w).await, before);
    }
}

async fn check_fence(w: &World, item: &str, replay: &Value) {
    let before = snapshot(w).await;
    let change = json!({"item":item,"set":{"state":"done"}});
    for (method, params) in [
        ("obj_create", replay.clone()),
        ("obj_update", change.clone()),
        (
            "obj_batch",
            json!({"ops":[{"method":"obj_update","params":change}]}),
        ),
        ("obj_release", json!({"agent":"ep_worker"})),
        ("obj_subscribe", json!({"item":item})),
        ("obj_inbox_mark", json!({"all":true,"archived":true})),
    ] {
        fenced(w, method, params).await;
    }
    let mut reader = human();
    reader.read_only = true;
    assert_eq!(w.code(&reader, "obj_update", change).await, "unauthorized");
    let system = scp_objectives::engine::Ctx::system().caller;
    let e = w
        .call(&system, "obj_release", json!({"agent":"ep_worker"}))
        .await
        .unwrap_err();
    assert_eq!(e.code.as_str(), "unavailable");
    assert_eq!(e.message, "this home requires review support");
    let view = ok(w, "obj_get", json!({"item":item})).await;
    assert!(view.get("review").is_none());
    assert_eq!(view["agent"], "ep_worker");
    assert_eq!(
        w.code(&human(), "obj_reviews", json!({"item":item})).await,
        "method_not_found"
    );
    assert_eq!(snapshot(w).await, before);
}

#[tokio::test]
async fn late_marker() {
    let db = Arc::new(Counting::new(selected().await));
    let off = World::with_store(db.clone()).await;
    let w = World::with_reviews(db.clone(), true).await;
    assert!(!off.obj.reviews_enabled() && w.obj.reviews_enabled());
    space(&w, "scp", false).await;
    off.agent("ep_worker");
    w.agent("ep_worker");
    let replay = json!({
        "kind":"issue","space":"scp","title":"Retry","agent":"ep_worker","client_id":"first"
    });
    let made = ok(&off, "obj_create", replay.clone()).await;
    let item = made["id"].as_str().unwrap();
    let rolled_back = db
        .transaction(Box::pin(async {
            db.all(
                "INSERT INTO obj_review_policy (space, generation) VALUES ('', 1)",
                &[],
            )
            .await?;
            fenced(&off, "obj_create", replay.clone()).await;
            Err(sql::storage("rollback"))
        }))
        .await;
    assert!(rolled_back.is_err());
    activation_failure(&w, &db).await;
    assert_eq!(ok(&off, "obj_create", replay.clone()).await, made);

    let mut activate = change_policy(true);
    activate["client_id"] = json!("activate");
    ok(&w, "obj_space_update", activate).await;
    assert_eq!(one(db.as_ref(), MARKER).await.int("generation").unwrap(), 1);
    db.take();
    fenced(&off, "obj_create", replay.clone()).await;
    assert_eq!(db.take(), 1);
    fenced(&off, "obj_release", json!({"agent":"ep_worker"})).await;
    assert_eq!(db.take(), 0);
    check_fence(&off, item, &replay).await;
    ok(&w, "obj_space_update", change_policy(false)).await;
    check_fence(&off, item, &replay).await;
    let restarted = World::with_store(db.clone()).await;
    restarted.agent("ep_worker");
    restarted.agent("ep_root");
    restarted.set_parent("ep_worker", "ep_root");
    check_fence(&restarted, item, &replay).await;

    let mut pending = None;
    db.transaction(Box::pin(async {
        let (moved, out) = restarted
            .obj
            .release_in_tx("ep_worker", Some("parent"))
            .await?;
        assert_eq!(moved, 1);
        pending = Some(out);
        Ok(Value::Null)
    }))
    .await
    .unwrap();
    assert!(restarted.state.lock().unwrap().emitted.is_empty());
    restarted.obj.publish(pending.unwrap()).await;
    assert_eq!(restarted.state.lock().unwrap().emitted.len(), 1);
    let row = one(
        db.as_ref(),
        "SELECT agent, last_agent, review_contributors FROM obj_items",
    )
    .await;
    assert_eq!(row.str("agent").unwrap(), "ep_root");
    assert_eq!(row.str("last_agent").unwrap(), "ep_worker");
    assert_eq!(row.str("review_contributors").unwrap(), "[]");

    let bound = World::with_store(db.clone()).await;
    bound.agent("ep_worker");
    bound.agent("ep_root");
    bound.member("mb_worker");
    {
        let mut s = bound.state.lock().unwrap();
        s.facts = true;
        s.controllers
            .insert("ep_worker".into(), Some("mb_worker".into()));
        s.controllers
            .insert("ep_root".into(), Some("ep_bob".into()));
    }
    assert!(!bound.obj.reviews_enabled());
    fenced(&bound, "obj_release", json!({"agent":"ep_root"})).await;
    let spec = json!({"item":item});
    let (mapped, _) = bound
        .obj
        .map_objective(
            &human(),
            "ep_worker",
            spec.as_object().unwrap(),
            "Retry",
            None,
        )
        .await
        .unwrap();
    assert_eq!(mapped["item"], item);
    assert_eq!(bound.obj.release("ep_worker", None).await.unwrap(), 1);
    let row = one(
        db.as_ref(),
        "SELECT agent, last_agent, review_contributors FROM obj_items",
    )
    .await;
    assert!(row.get("agent").is_null());
    assert_eq!(row.str("last_agent").unwrap(), "ep_worker");
    assert_eq!(
        row.str("review_contributors").unwrap(),
        r#"["ep_bob","mb_worker"]"#
    );
    assert_eq!(bound.state.lock().unwrap().emitted.len(), 2);
    assert_eq!(
        one(db.as_ref(), "SELECT COUNT(*) AS n FROM obj_idem")
            .await
            .int("n")
            .unwrap(),
        2
    );
}

fn op(params: Value) -> Value {
    json!({"method":"obj_create","params":params})
}

fn page_ops(w: &World, n: usize) -> Vec<Value> {
    w.member("mb_owner");
    let mut ops = Vec::new();
    for i in 0..n {
        let page = i / 20;
        let agent = format!("ep_worker_{page}");
        let controller = format!("mb_page_{page}");
        let mut p = json!({"kind":"issue","title":format!("Part {i}")});
        match i % 20 {
            0 => {
                w.agent(&agent);
                w.member(&controller);
                w.state
                    .lock()
                    .unwrap()
                    .controllers
                    .insert(agent.clone(), Some(controller));
                p["agent"] = json!(agent);
                if i == 0 {
                    p["space"] = json!("scp");
                    p["owner"] = json!("mb_owner");
                } else {
                    p["parent"] = json!("$0");
                }
            }
            1 => p["parent"] = json!("SCP-1"),
            2 => {
                p["parent"] = json!("SCP-2");
                p["archived"] = json!(true);
            }
            3 => {
                p["parent"] = json!("$0");
                p["agent"] = json!(agent);
                p["owner"] = json!(controller);
            }
            4 => {
                p["parent"] = json!("SCP-1");
                p["estimate"] = json!(1.5);
                p["state"] = json!("in_progress");
            }
            19 => {
                p["parent"] = json!("$0");
                p["owner"] = Value::Null;
                p["archived"] = json!(true);
            }
            _ => {
                p["parent"] = json!(if i.is_multiple_of(2) { "SCP-1" } else { "$0" });
                p["owner"] = json!("me");
            }
        }
        ops.push(op(p));
    }
    ops
}

fn insert_count(db: &Counting) -> usize {
    let signed = db.signed.lock().unwrap();
    let mut inserts = signed
        .iter()
        .filter(|(s, _)| s.contains("INSERT INTO obj_items ("));
    let (query, count) = inserts.next().unwrap();
    assert!(inserts.next().is_none());
    assert!(query.contains("review_contributors, child_epoch"));
    assert!(query.starts_with("/*t*/"));
    assert!(query.contains(match db.dialect() {
        Dialect::Sqlite => "json_extract(value, '$.review_contributors')",
        Dialect::Postgres => "json_populate_recordset(NULL::obj_items",
    }));
    *count
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Run {
    Ordinary,
    Paged,
    Disabled,
    Retry,
}

async fn failed_page(w: &World, ops: &[Value]) {
    rows(
        w.obj.sql(),
        "CREATE UNIQUE INDEX unique_title ON obj_items (title)",
    )
    .await;
    let before = snapshot(w).await;
    let mut bad = ops.to_vec();
    let last = bad.len() - 1;
    let first = if bad.len() == 100 { last - 1 } else { last };
    bad[first]["params"]["title"] = json!("Part 0");
    if first < last {
        bad[last]["params"]["title"] = json!("");
    }
    let e = w
        .call(&human(), "obj_batch", json!({"ops":bad,"client_id":"page"}))
        .await
        .unwrap_err();
    assert!(sql::is_storage(&e));
    assert_eq!(e.detail.unwrap()["op"], first);
    assert_eq!(snapshot(w).await, before);
}

async fn ordinary(w: &World, ops: &[Value]) -> Value {
    let mut results: Vec<Value> = Vec::new();
    for op in ops {
        let mut p = op["params"].clone();
        if p["parent"] == "$0" {
            p["parent"] = results[0]["id"].clone();
        }
        results.push(ok(w, "obj_create", p).await);
    }
    json!({"results":results})
}

fn check_items(items: &[Row], results: &[Value], enabled: bool) {
    assert_eq!(items.len(), results.len() + 2);
    for (i, view) in results.iter().enumerate() {
        let row = &items[i + 2];
        assert_eq!(view["number"], i + 3);
        assert_eq!(view["id"], row.str("id").unwrap());
        assert_eq!(view["owner"], row.get("owner").to_json());
        assert_eq!(view["agent"], row.get("agent").to_json());
        for hidden in ["review_contributors", "child_epoch", "review"] {
            assert!(view.get(hidden).is_none());
        }
        let controller = format!("mb_page_{}", i / 20);
        let expected = match i % 20 {
            0 => json!(["mb_owner", controller, "ep_human"]),
            1 | 4 => json!(["ep_bob", "ep_human"]),
            3 => json!([controller, "ep_human"]),
            _ => json!(["ep_human"]),
        };
        let text = if enabled {
            expected.to_string()
        } else {
            "[]".into()
        };
        assert_eq!(row.str("review_contributors").unwrap(), text, "op {i}");
        if i > 0 {
            assert_eq!(row.int("child_epoch").unwrap(), 0);
        }
    }
    let epochs = match results.len() {
        41 => [18, 2, 20],
        100 => [45, 5, 49],
        _ => unreachable!(),
    };
    for (index, parent) in items[..3].iter().enumerate() {
        let children: Vec<_> = items
            .iter()
            .filter(|r| r.get("parent") == parent.get("id"))
            .collect();
        let live = children
            .iter()
            .filter(|r| r.get("archived_at").is_null())
            .count();
        let started = if index == 0 { results.len() / 20 } else { 0 };
        assert_eq!(children.len(), epochs[index]);
        assert_eq!(parent.int("child_epoch").unwrap(), children.len() as i64);
        assert_eq!(parent.int("version").unwrap(), 1);
        assert_eq!(parent.int("r_issues").unwrap(), live as i64);
        assert_eq!(parent.int("r_started").unwrap(), started as i64);
        assert_eq!(
            parent.num("p_total").unwrap(),
            live as f64 + 0.5 * started as f64
        );
        assert_eq!(parent.num("p_started").unwrap(), 1.5 * started as f64);
        if index == 1 {
            assert_eq!(live, 0);
        }
    }
}

// Replace generated ids in paths, frame payloads and references as well as in their own rows.
fn normalized(mut data: Value, result: Value) -> Value {
    data["result"] = result;
    data.as_object_mut().unwrap().shift_remove("obj_idem");
    if let Some(journal) = data.as_object_mut().unwrap().shift_remove("journal") {
        data["delivered"] = Value::Array(
            journal
                .as_array()
                .unwrap()
                .iter()
                .map(|pair| {
                    assert_eq!(pair[0], "delivery");
                    pair[1].clone()
                })
                .collect(),
        );
    }
    for row in data["obj_items"].as_array_mut().unwrap() {
        row.as_object_mut()
            .unwrap()
            .shift_remove("review_contributors");
    }
    let mut text = data.to_string();
    for (table, key) in [
        ("obj_spaces", "slug"),
        ("obj_items", "number"),
        ("obj_events", "seq"),
        ("obj_notifs", "seq"),
    ] {
        for row in data[table].as_array().unwrap() {
            let name = format!(
                "{table}-{}",
                row[key]
                    .as_str()
                    .map_or_else(|| row[key].to_string(), str::to_owned)
            );
            text = text.replace(row["id"].as_str().unwrap(), &name);
        }
    }
    let mut stable: Value = serde_json::from_str(&text).unwrap();
    for table in ["obj_items", "obj_subs", "obj_terms", "obj_notifs"] {
        stable[table]
            .as_array_mut()
            .unwrap()
            .sort_by_cached_key(Value::to_string);
    }
    stable
}

async fn run_page(n: usize, run: Run) -> (Value, usize) {
    let db = Arc::new(Counting::new(selected().await));
    let enabled = run != Run::Disabled;
    let w = if enabled {
        World::with_reviews(db.clone(), true).await
    } else {
        World::with_store(db.clone()).await
    };
    assert_eq!(w.obj.reviews_enabled(), enabled);
    space(&w, "scp", false).await;
    ok(
        &w,
        "obj_create",
        json!({
            "kind":"issue", "space":"scp", "title":"Existing", "owner":"ep_bob"
        }),
    )
    .await;
    issue(&w, "scp").await;
    let ops = page_ops(&w, n);
    if run == Run::Retry {
        failed_page(&w, &ops).await;
        db.fail_group.store(true, Ordering::Relaxed);
    }
    let mut batch = json!({"ops":ops});
    if run == Run::Retry {
        batch["client_id"] = json!("page");
    }
    db.signed.lock().unwrap().clear();
    db.take();
    let answer = if run == Run::Ordinary {
        ordinary(&w, &ops).await
    } else {
        ok(&w, "obj_batch", batch.clone()).await
    };
    let calls = db.take();
    let pages = n.div_ceil(20);
    assert_eq!(
        insert_count(&db),
        match run {
            Run::Ordinary => n,
            Run::Retry => pages + n,
            _ => pages,
        }
    );
    let signed = db.signed.lock().unwrap().clone();
    assert_eq!(
        signed.get(PROBE).copied().unwrap_or_default(),
        if enabled { 0 } else { 1 }
    );
    let results = answer["results"].as_array().unwrap();
    assert_eq!(results.len(), n);
    let items = rows(db.as_ref(), "SELECT * FROM obj_items ORDER BY number").await;
    check_items(&items, results, enabled);
    let saved = snapshot(&w).await;
    let events = saved["obj_events"].as_array().unwrap();
    let assigned = if n == 41 { 5 } else { 10 };
    assert_eq!(
        results.iter().filter(|v| !v["agent"].is_null()).count(),
        assigned
    );
    assert_eq!(events.len(), n + 3 + assigned);
    assert_eq!(saved["obj_spaces"][0]["seq"], events.len());
    assert_eq!(saved["obj_spaces"][0]["next_number"], n + 3);
    assert_eq!(saved["emitted"].as_array().unwrap().len(), events.len());
    for (i, event) in events.iter().enumerate() {
        assert_eq!(event["seq"], i + 1);
        let frame = &saved["emitted"][i]["event"];
        for key in ["id", "seq", "type", "actor", "item", "summary"] {
            assert_eq!(event[key], frame[key]);
        }
    }
    if run == Run::Retry {
        assert_eq!(saved["obj_idem"].as_array().unwrap().len(), 1);
        let cached: Value =
            serde_json::from_str(saved["obj_idem"][0]["result"].as_str().unwrap()).unwrap();
        assert_eq!(cached, answer);
        assert_eq!(ok(&w, "obj_batch", batch).await, answer);
        assert_eq!(snapshot(&w).await, saved);
    }
    let stable = normalized(saved, answer);
    assert_eq!(stable["delivered"].as_array().unwrap().len(), assigned);
    (stable, calls)
}

async fn required_children() {
    let db = Arc::new(Counting::new(selected().await));
    let w = World::with_reviews(db.clone(), true).await;
    space(&w, "scp", true).await;
    let parent = issue(&w, "scp").await;
    let round = request(&w, &parent).await;
    approve(&w, &round).await;
    let before = snapshot(&w).await;
    let start = before["obj_events"].as_array().unwrap().len();
    let mut ops: Vec<_> = (0..41)
        .map(|i| {
            op(json!({
                "kind":"issue","space":"scp","title":format!("Root {i}")
            }))
        })
        .collect();
    ops.push(op(
        json!({"kind":"issue","parent":parent,"title":"First child"}),
    ));
    ops.push(op(
        json!({"kind":"issue","parent":"$0","title":"Second child"}),
    ));
    let mut bad = ops.clone();
    bad.push(op(
        json!({"kind":"issue","parent":parent,"title":"Invalid","state":"done"}),
    ));
    let err = w
        .call(
            &human(),
            "obj_batch",
            json!({
                "ops":bad,"client_id":"required"
            }),
        )
        .await
        .unwrap_err();
    assert_eq!(err.code.as_str(), "scope_refused");
    let detail = err.detail.unwrap();
    assert_eq!(detail["reason"], "review_required");
    assert_eq!(detail["op"], 43);
    assert_eq!(snapshot(&w).await, before);

    db.signed.lock().unwrap().clear();
    let batch = json!({"ops":ops,"client_id":"required"});
    let out = ok(&w, "obj_batch", batch.clone()).await;
    assert_eq!(insert_count(&db), 5);
    assert_eq!(out["results"][41]["parent"], parent);
    assert_eq!(out["results"][42]["parent"], out["results"][0]["id"]);
    let after = snapshot(&w).await;
    let events = &after["obj_events"].as_array().unwrap()[start..];
    assert_eq!(events.len(), 44);
    let mut created = 0usize;
    for (i, event) in events.iter().enumerate() {
        assert_eq!(event["seq"], start + i + 1);
        let frame = &after["emitted"][start + i]["event"];
        assert_eq!(event["id"], frame["id"]);
        if i == 41 {
            assert_eq!(event["item"], parent);
            assert_eq!(event["type"], "updated");
            let change: Value = serde_json::from_str(event["changes"].as_str().unwrap()).unwrap();
            assert_eq!(change, frame["changes"]);
            assert_eq!(change["review"]["to"]["dismissal"], "material_changed");
        } else {
            assert_eq!(event["type"], "created");
            assert_eq!(event["item"], out["results"][created]["id"]);
            created += 1;
        }
    }
    assert_eq!(after["obj_reviews"][0]["state"], "dismissed");
    assert_eq!(after["obj_reviews"][0]["decision"], "approved");
    assert_eq!(after["obj_spaces"][0]["seq"], start + 44);
    let parents = rows(
        db.as_ref(),
        "SELECT * FROM obj_items WHERE number IN (1, 2)",
    )
    .await;
    assert_eq!(parents.len(), 2);
    for row in parents {
        assert_eq!(row.int("child_epoch").unwrap(), 1);
        assert_eq!(row.int("r_issues").unwrap(), 1);
        assert_eq!(row.int("version").unwrap(), 1);
        assert_eq!(row.str("review_contributors").unwrap(), r#"["ep_human"]"#);
    }
    assert_eq!(ok(&w, "obj_batch", batch).await, out);
    assert_eq!(snapshot(&w).await, after);

    let roots: Vec<_> = (0..100)
        .map(|i| {
            op(json!({
                "kind":"issue","space":"scp","title":format!("Independent {i}")
            }))
        })
        .collect();
    db.signed.lock().unwrap().clear();
    db.take();
    let page = ok(&w, "obj_batch", json!({"ops":roots})).await;
    let calls = db.take();
    assert_eq!(page["results"].as_array().unwrap().len(), 100);
    assert_eq!(insert_count(&db), 5);
    assert!(calls <= 29, "{calls} statements for 100 independent issues");
}

#[tokio::test]
async fn pages_match_ordinary() {
    for n in [41, 100] {
        let (expected, single_calls) = run_page(n, Run::Ordinary).await;
        let (off, off_calls) = run_page(n, Run::Disabled).await;
        let (paged, calls) = run_page(n, Run::Paged).await;
        assert_eq!(paged, expected);
        assert_eq!(paged, off);
        assert!(calls < single_calls);
        // Both SQLite paths check the marker. Only the disabled PostgreSQL path does too.
        let deliveries = paged["delivered"].as_array().unwrap().len();
        let extra = usize::from(dialect() == Dialect::Postgres);
        assert_eq!(calls + extra, off_calls + 4 * deliveries);
        let (retry, _) = run_page(n, Run::Retry).await;
        assert_eq!(retry, expected);
    }
    required_children().await;
}
