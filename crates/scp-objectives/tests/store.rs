#![cfg(feature = "engine")]
mod support;

use scp_core::protocol::{ErrorCode, RelayError};
use scp_objectives::{
    engine::{
        Dialect, ObjSql, Row, SqlValue,
        schema::{self, OBJ_SCHEMA, postgres},
    },
    store::{PostgresObjStore, SqliteObjStore, postgres::rewrite},
};
use serde_json::Value;
use sqlx::{
    Executor,
    postgres::{PgConnectOptions, PgPoolOptions},
};
use std::{future::Future, pin::pin, str::FromStr, task::Poll, time::Duration};

const REWRITES: &[(&str, &str)] = &[
    (
        "SELECT * FROM obj_records WHERE space = ? AND ((data::jsonb ->> 'shared') = 'true' OR (data::jsonb ->> 'owner') = ?)",
        "SELECT * FROM obj_records WHERE space = $1 AND ((data::jsonb ->> 'shared') = 'true' OR (data::jsonb ->> 'owner') = $2)",
    ),
    (
        "SELECT payload_hash, result, created_at, spaces FROM obj_idem WHERE caller = ? AND client_id = ?",
        "SELECT payload_hash, result, created_at, spaces FROM obj_idem WHERE caller = $1 AND client_id = $2",
    ),
    (
        "SELECT role FROM obj_members WHERE space = ? AND tree = 1 AND principal IN (SELECT value FROM json_each(?))",
        "SELECT role FROM obj_members WHERE space = $1 AND tree = 1 AND principal = ANY($2::text[])",
    ),
    (
        "SELECT COUNT(*) AS n, SUM(state_cat NOT IN ('completed', 'canceled')) AS open FROM obj_items WHERE space = ? AND archived_at IS NULL",
        "SELECT COUNT(*) AS n, SUM((state_cat NOT IN ('completed', 'canceled'))::int) AS open FROM obj_items WHERE space = $1 AND archived_at IS NULL",
    ),
    (
        "INSERT OR IGNORE INTO obj_initiative_projects (initiative, project) VALUES (?, ?)",
        "INSERT INTO obj_initiative_projects (initiative, project) VALUES ($1, $2) ON CONFLICT DO NOTHING",
    ),
    (
        "INSERT OR IGNORE INTO obj_subs (target, principal, space, at) VALUES (?, ?, ?, ?) RETURNING target",
        "INSERT INTO obj_subs (target, principal, space, at) VALUES ($1, $2, $3, $4) ON CONFLICT DO NOTHING RETURNING target",
    ),
    (
        "SELECT 1 FROM obj_items WHERE space = ? AND kind = 'project' AND slug = ? AND parent IS NULL",
        "SELECT 1 FROM obj_items WHERE space = $1 AND kind = 'project' AND slug = $2 AND parent IS NULL",
    ),
    (
        "UPDATE obj_items SET path = ? || substr(path, ?), depth = depth + ? WHERE id IN (SELECT id FROM obj_items WHERE space = ? AND path >= ? AND path < ? LIMIT ?) RETURNING id",
        "UPDATE obj_items SET path = $1 || substr(path, $2::integer), depth = depth + $3 WHERE id IN (SELECT id FROM obj_items WHERE space = $4 AND path >= $5 AND path < $6 LIMIT $7) RETURNING id",
    ),
    (
        "UPDATE obj_items SET project = ?, milestone = NULL WHERE id IN (SELECT id FROM obj_items WHERE space = ? AND path >= ? AND path < ? AND (project IS NOT ? OR milestone IS NOT NULL) LIMIT ?) RETURNING id",
        "UPDATE obj_items SET project = $1, milestone = NULL WHERE id IN (SELECT id FROM obj_items WHERE space = $2 AND path >= $3 AND path < $4 AND (project IS DISTINCT FROM $5 OR milestone IS NOT NULL) LIMIT $6) RETURNING id",
    ),
    (
        "SELECT id FROM obj_items WHERE space = ? AND cycle IS ?",
        "SELECT id FROM obj_items WHERE space = $1 AND cycle IS NOT DISTINCT FROM $2",
    ),
    (
        "SELECT COUNT(*) AS n FROM (SELECT 1 FROM obj_items i WHERE i.space = ? AND i.archived_at IS NULL LIMIT 10001)",
        "SELECT COUNT(*) AS n FROM (SELECT 1 FROM obj_items i WHERE i.space = $1 AND i.archived_at IS NULL LIMIT 10001) AS _q0",
    ),
    (
        "SELECT i.id FROM obj_items i WHERE i.space = ? AND i.archived_at IS NULL AND (0) AND NOT 0 ORDER BY i.updated_at DESC, i.id DESC LIMIT ?",
        "SELECT i.id FROM obj_items i WHERE i.space = $1 AND i.archived_at IS NULL AND (FALSE) AND NOT FALSE ORDER BY i.updated_at DESC, i.id DESC LIMIT $2",
    ),
    (
        "SELECT i.id, (CASE WHEN i.owner = ? AND 0 THEN 1 WHEN i.owner = ? AND i.agent IS NULL AND i.state_cat = 'started' THEN 4 END) AS k0 FROM obj_items i WHERE (CASE WHEN i.owner = ? AND 0 THEN 1 END) IS NOT NULL ORDER BY (CASE WHEN i.owner = ? AND 0 THEN 1 END) ASC, i.prio_rank ASC, (i.due IS NULL) ASC, IFNULL(i.due, '') ASC, i.updated_at ASC, i.id ASC LIMIT ?",
        "SELECT i.id, (CASE WHEN i.owner = $1 AND FALSE THEN 1 WHEN i.owner = $2 AND i.agent IS NULL AND i.state_cat = 'started' THEN 4 END) AS k0 FROM obj_items i WHERE (CASE WHEN i.owner = $3 AND FALSE THEN 1 END) IS NOT NULL ORDER BY (CASE WHEN i.owner = $4 AND FALSE THEN 1 END) ASC NULLS FIRST, i.prio_rank ASC, (i.due IS NULL)::int ASC NULLS FIRST, COALESCE(i.due, '') ASC NULLS FIRST, i.updated_at ASC, i.id ASC LIMIT $5",
    ),
    (
        "SELECT i.id, ((i.id = ?) * 2 + (EXISTS (SELECT 1 FROM obj_terms t WHERE t.space = i.space AND t.item = i.id AND t.title = 1 AND t.term >= ? AND t.term < ?))) AS k0 FROM obj_items i WHERE i.space = ? ORDER BY ((i.id = ?) * 2 + (EXISTS (SELECT 1 FROM obj_terms t WHERE t.term >= ?))) DESC, i.id DESC LIMIT ?",
        "SELECT i.id, ((i.id = $1)::int * 2 + (EXISTS (SELECT 1 FROM obj_terms t WHERE t.space = i.space AND t.item = i.id AND t.title = 1 AND t.term >= $2 AND t.term < $3))::int) AS k0 FROM obj_items i WHERE i.space = $4 ORDER BY ((i.id = $5)::int * 2 + (EXISTS (SELECT 1 FROM obj_terms t WHERE t.term >= $6))::int) DESC NULLS LAST, i.id DESC LIMIT $7",
    ),
    (
        "SELECT i.id FROM obj_items i WHERE i.space = ? AND (+i.path >= ? AND +i.path < ?)",
        "SELECT i.id FROM obj_items i WHERE i.space = $1 AND (i.path >= $2 AND i.path < $3)",
    ),
    (
        "SELECT i.id FROM obj_items i WHERE (EXISTS (SELECT 1 FROM json_each(i.members) m WHERE m.value = ?) OR EXISTS (SELECT 1 FROM json_each(i.members) m WHERE m.value = ?))",
        "SELECT i.id FROM obj_items i WHERE (EXISTS (SELECT 1 FROM json_array_elements_text((i.members)::json) m(value) WHERE m.value = $1) OR EXISTS (SELECT 1 FROM json_array_elements_text((i.members)::json) m(value) WHERE m.value = $2))",
    ),
    (
        "SELECT CAST(? AS REAL) AS r",
        "SELECT CAST($1 AS DOUBLE PRECISION) AS r",
    ),
    (
        "SELECT SUM(at > ?) AS minute, COUNT(*) AS hour, MAX(at) AS last FROM obj_wakes WHERE item = ? AND at > ? AND outcome != 'throttled'",
        "SELECT SUM((at > $1)::int) AS minute, COUNT(*) AS hour, MAX(at) AS last FROM obj_wakes WHERE item = $2 AND at > $3 AND outcome != 'throttled'",
    ),
    (
        "SELECT COUNT(*) AS n FROM obj_wakes WHERE by = ? AND at > ? AND outcome != 'throttled'",
        "SELECT COUNT(*) AS n FROM obj_wakes WHERE \"by\" = $1 AND at > $2 AND outcome != 'throttled'",
    ),
    (
        "INSERT INTO obj_wakes (item, at, by, reason, outcome) VALUES (?, ?, ?, ?, 'throttled')",
        "INSERT INTO obj_wakes (item, at, \"by\", reason, outcome) VALUES ($1, $2, $3, $4, 'throttled')",
    ),
    (
        "SELECT SUM(item = ?) AS i, SUM(started_by = ?) AS o FROM obj_chats WHERE state IN ('starting', 'ready') AND (item = ? OR started_by = ?)",
        "SELECT SUM((item = $1)::int) AS i, SUM((started_by = $2)::int) AS o FROM obj_chats WHERE state IN ('starting', 'ready') AND (item = $3 OR started_by = $4)",
    ),
    (
        "SELECT COUNT(*) AS n, SUM(state_cat = 'completed') AS c, SUM(IFNULL(estimate, 1)) AS p, SUM(CASE WHEN state_cat = 'completed' THEN IFNULL(estimate, 1) ELSE 0 END) AS pc FROM obj_items WHERE space = ? AND cycle = ? AND kind = 'issue' AND archived_at IS NULL",
        "SELECT COUNT(*) AS n, SUM((state_cat = 'completed')::int) AS c, SUM(COALESCE(estimate, 1)) AS p, SUM(CASE WHEN state_cat = 'completed' THEN COALESCE(estimate, 1) ELSE 0 END) AS pc FROM obj_items WHERE space = $1 AND cycle = $2 AND kind = 'issue' AND archived_at IS NULL",
    ),
    (
        "DELETE FROM obj_notifs WHERE id IN (SELECT id FROM obj_notifs WHERE principal = ? ORDER BY read_at IS NULL, created_at, id LIMIT ?)",
        "DELETE FROM obj_notifs WHERE id IN (SELECT id FROM obj_notifs WHERE principal = $1 ORDER BY read_at IS NULL NULLS FIRST, created_at, id LIMIT $2)",
    ),
    (
        "UPDATE obj_notifs SET read_at = IFNULL(read_at, ?) WHERE principal = ? AND id IN (SELECT value FROM json_each(?)) RETURNING id",
        "UPDATE obj_notifs SET read_at = COALESCE(read_at, $1) WHERE principal = $2 AND id = ANY($3::text[]) RETURNING id",
    ),
    (
        "INSERT INTO obj_members (space, principal, role, tree, added_by, added_at) VALUES (?, ?, ?, ?, ?, ?) ON CONFLICT (space, principal) DO UPDATE SET role = excluded.role, tree = excluded.tree",
        "INSERT INTO obj_members (space, principal, role, tree, added_by, added_at) VALUES ($1, $2, $3, $4, $5, $6) ON CONFLICT (space, principal) DO UPDATE SET role = excluded.role, tree = excluded.tree",
    ),
    (
        "SELECT i.id FROM obj_items i WHERE EXISTS (SELECT 1 FROM obj_initiative_projects ip JOIN obj_items p ON p.id = ip.project WHERE ip.initiative IN (SELECT value FROM json_each(?)) AND i.path >= p.path AND i.path < p.path || '\u{10ffff}')",
        "SELECT i.id FROM obj_items i WHERE EXISTS (SELECT 1 FROM obj_initiative_projects ip JOIN obj_items p ON p.id = ip.project WHERE ip.initiative = ANY($1::text[]) AND i.path >= p.path AND i.path < p.path || '\u{10ffff}')",
    ),
    (
        "SELECT rank FROM obj_items WHERE space = ? AND parent IS NULL ORDER BY rank DESC LIMIT 1",
        "SELECT rank FROM obj_items WHERE space = $1 AND parent IS NULL ORDER BY rank DESC LIMIT 1",
    ),
    (
        "SELECT c.* FROM obj_chats c JOIN obj_spaces s ON s.id = c.space WHERE c.ended_at IS NOT NULL AND c.purged_at IS NULL ORDER BY c.ended_at LIMIT 200",
        "SELECT c.* FROM obj_chats c JOIN obj_spaces s ON s.id = c.space WHERE c.ended_at IS NOT NULL AND c.purged_at IS NULL ORDER BY c.ended_at NULLS FIRST LIMIT 200",
    ),
    (
        "SELECT * FROM obj_notifs WHERE principal = ? AND archived_at IS NULL AND (snoozed_until IS NULL OR snoozed_until <= ?) ORDER BY created_at DESC, seq DESC, id DESC LIMIT ?",
        "SELECT * FROM obj_notifs WHERE principal = $1 AND archived_at IS NULL AND (snoozed_until IS NULL OR snoozed_until <= $2) ORDER BY created_at DESC, seq DESC, id DESC LIMIT $3",
    ),
    (
        "SELECT i.*, (i.due IS NULL) AS k0, IFNULL(i.due, '') AS k1, i.id AS k2 FROM obj_items i WHERE i.space = ? AND (((i.due IS NULL) > ?) OR ((i.due IS NULL) = ? AND IFNULL(i.due, '') > ?) OR ((i.due IS NULL) = ? AND IFNULL(i.due, '') = ? AND i.id > ?)) ORDER BY (i.due IS NULL) ASC, IFNULL(i.due, '') ASC, i.id ASC LIMIT ?",
        "SELECT i.*, (i.due IS NULL)::int AS k0, COALESCE(i.due, '') AS k1, i.id AS k2 FROM obj_items i WHERE i.space = $1 AND (((i.due IS NULL)::int > $2) OR ((i.due IS NULL)::int = $3 AND COALESCE(i.due, '') > $4) OR ((i.due IS NULL)::int = $5 AND COALESCE(i.due, '') = $6 AND i.id > $7)) ORDER BY (i.due IS NULL)::int ASC NULLS FIRST, COALESCE(i.due, '') ASC NULLS FIRST, i.id ASC LIMIT $8",
    ),
    (
        "UPDATE obj_spaces SET seq = seq + 1 WHERE id = ? RETURNING seq",
        "UPDATE obj_spaces SET seq = seq + 1 WHERE id = $1 RETURNING seq",
    ),
    (
        "SELECT '?' AS q, \"x?\" FROM t WHERE a = ? AND b = 'it''s ?'",
        "SELECT '?' AS q, \"x?\" FROM t WHERE a = $1 AND b = 'it''s ?'",
    ),
    (
        "SELECT * FROM obj_items WHERE (agent IS NULL OR agent NOT IN (SELECT value FROM json_each(?))) AND author NOT IN (SELECT value FROM json_each(?)) AND author > ?",
        "SELECT * FROM obj_items WHERE (agent IS NULL OR agent <> ALL($1::text[])) AND author <> ALL($2::text[]) AND author > $3",
    ),
    (
        "SELECT id FROM obj_items i WHERE i.priority IN (SELECT value::bigint FROM json_each(?)) AND (i.estimate IS NULL OR i.estimate NOT IN (SELECT value::double precision FROM json_each(?)))",
        "SELECT id FROM obj_items i WHERE i.priority = ANY($1::text[]::bigint[]) AND (i.estimate IS NULL OR i.estimate <> ALL($2::text[]::double precision[]))",
    ),
    (
        "SELECT i.id FROM obj_items i WHERE i.space = ? AND (i.id IN (SELECT item FROM obj_terms WHERE space IN (SELECT value FROM json_each(?)) AND term >= ? AND term < ?))",
        "SELECT i.id FROM obj_items i WHERE i.space = $1 AND (i.id IN (SELECT item FROM obj_terms WHERE space = ANY($2::text[]) AND term >= $3 AND term < $4))",
    ),
    (
        "INSERT OR IGNORE INTO obj_initiative_projects (initiative, project) SELECT value, ? FROM json_each(?)",
        "INSERT INTO obj_initiative_projects (initiative, project) SELECT value, $1 FROM json_array_elements_text(($2)::json) AS json_each(value) ON CONFLICT DO NOTHING",
    ),
    (
        "SELECT x FROM t WHERE x IN (SELECT value FROM json_each(?) WHERE value > ?) AND y IN (SELECT y FROM json_each(?))",
        "SELECT x FROM t WHERE x IN (SELECT value FROM json_array_elements_text(($1)::json) AS json_each(value) WHERE value > $2) AND y IN (SELECT y FROM json_array_elements_text(($3)::json) AS json_each(value))",
    ),
];

#[test]
fn engine_statements_rewrite_to_postgres() {
    for (sqlite, pg) in REWRITES {
        assert_eq!(rewrite(sqlite), *pg, "rewriting {sqlite}");
    }
}

#[test]
fn ddl_passes_through_and_the_schema_maps_types_and_quotes_by() {
    for statement in OBJ_SCHEMA {
        assert_eq!(rewrite(statement), *statement);
    }
    let wakes = OBJ_SCHEMA
        .iter()
        .find(|s| s.contains("obj_wakes ("))
        .unwrap();
    assert_eq!(
        postgres(wakes),
        "CREATE TABLE IF NOT EXISTS obj_wakes (item TEXT COLLATE \"C\" NOT NULL, at BIGINT NOT NULL, \"by\" TEXT COLLATE \"C\" NOT NULL, reason TEXT COLLATE \"C\" NOT NULL, outcome TEXT COLLATE \"C\" NOT NULL)"
    );
    assert_eq!(
        postgres("CREATE INDEX IF NOT EXISTS obj_wakes_by ON obj_wakes (by, at)"),
        "CREATE INDEX IF NOT EXISTS obj_wakes_by ON obj_wakes (\"by\", at)"
    );
    assert_eq!(
        postgres(
            "ALTER TABLE obj_comments ADD COLUMN IF NOT EXISTS kind TEXT NOT NULL DEFAULT 'TEXT by'"
        ),
        "ALTER TABLE obj_comments ADD COLUMN IF NOT EXISTS kind TEXT COLLATE \"C\" NOT NULL DEFAULT 'TEXT by'"
    );
}

/// A store on a fresh schema in `SCP_TEST_PG_URL` or `SCP_RELAY_TEST_PG`, if configured.
async fn pg(name: &str) -> Option<PostgresObjStore> {
    let options = pg_options(name).await?;
    let pool = PgPoolOptions::new()
        .max_connections(4)
        .connect_with(options)
        .await
        .unwrap();
    Some(PostgresObjStore::from_pool(pool))
}

fn t(s: &str) -> SqlValue {
    SqlValue::from(s)
}

fn i(v: i64) -> SqlValue {
    SqlValue::Int(v)
}

fn norm(rows: &[Row]) -> Vec<String> {
    fn numbers(v: Value) -> Value {
        match v {
            Value::Number(n) => Value::from(n.as_f64()),
            Value::Object(o) => {
                Value::Object(o.into_iter().map(|(k, v)| (k, numbers(v))).collect())
            }
            other => other,
        }
    }
    rows.iter()
        .map(|r| numbers(r.to_json()).to_string())
        .collect()
}

struct Pair {
    lite: SqliteObjStore,
    pg: PostgresObjStore,
}

impl Pair {
    async fn run(&self, q: &str, params: &[SqlValue]) -> (Vec<Row>, Vec<Row>) {
        let a = self
            .lite
            .all(q, params)
            .await
            .unwrap_or_else(|e| panic!("sqlite failed {q}: {e:?}"));
        let b = match self.pg.all(q, params).await {
            Ok(b) => b,
            Err(e) => {
                let prepared = self.pg.pool().prepare(rewrite(q).as_str()).await.err();
                panic!(
                    "postgres failed {q}\n  as {}\n  {e:?}\n  prepare: {prepared:?}",
                    rewrite(q)
                )
            }
        };
        (a, b)
    }

    /// Both stores answer the same rows in the same order.
    async fn same(&self, q: &str, params: &[SqlValue]) -> Vec<Row> {
        let (a, b) = self.run(q, params).await;
        assert_eq!(norm(&a), norm(&b), "{q}");
        a
    }

    /// Both stores answer the same rows in any order.
    async fn same_set(&self, q: &str, params: &[SqlValue]) -> Vec<Row> {
        let (a, b) = self.run(q, params).await;
        let (mut x, mut y) = (norm(&a), norm(&b));
        x.sort();
        y.sort();
        assert_eq!(x, y, "{q}");
        a
    }
}

const ITEM: &str = "INSERT INTO obj_items (id, space, number, kind, slug, title, body, state, status, state_cat, priority, prio_rank, estimate, due, start_on, target_on, owner, agent, creator, parent, project, path, depth, cycle, milestone, members, rank, ext_key, last_agent, health, health_at, created_at, updated_at, started_at, completed_at, canceled_at, archived_at, version) VALUES (?, ?, ?, 'issue', NULL, ?, '', ?, NULL, ?, 0, 5, ?, ?, NULL, NULL, ?, NULL, 'h_a', NULL, ?, ?, ?, ?, NULL, ?, ?, NULL, NULL, NULL, NULL, ?, ?, NULL, NULL, NULL, NULL, 1)";

struct Item {
    id: &'static str,
    number: i64,
    state_cat: &'static str,
    estimate: Option<f64>,
    due: Option<&'static str>,
    owner: Option<&'static str>,
    project: Option<&'static str>,
    path: &'static str,
    cycle: Option<&'static str>,
    members: Option<&'static str>,
    rank: &'static str,
}

const ITEMS: &[Item] = &[
    Item {
        id: "itm_1",
        number: 1,
        state_cat: "started",
        estimate: Some(2.0),
        due: Some("2026-01-02"),
        owner: Some("h_a"),
        project: None,
        path: "/1",
        cycle: Some("cyc_1"),
        members: Some("[\"h_a\",\"h_b\"]"),
        rank: "a",
    },
    Item {
        id: "itm_2",
        number: 2,
        state_cat: "completed",
        estimate: None,
        due: None,
        owner: Some("h_b"),
        project: Some("itm_1"),
        path: "/1/2",
        cycle: Some("cyc_1"),
        members: Some("[]"),
        rank: "B",
    },
    Item {
        id: "itm_3",
        number: 3,
        state_cat: "canceled",
        estimate: Some(2.5),
        due: Some("2026-01-01"),
        owner: None,
        project: Some("itm_1"),
        path: "/1/2/3",
        cycle: None,
        members: None,
        rank: "\u{e9}",
    },
    Item {
        id: "itm_4",
        number: 4,
        state_cat: "backlog",
        estimate: Some(1.0),
        due: None,
        owner: Some("h_a"),
        project: None,
        path: "/4",
        cycle: Some("cyc_1"),
        members: Some("[\"h_b\"]"),
        rank: "~",
    },
    Item {
        id: "itm_5",
        number: 5,
        state_cat: "started",
        estimate: None,
        due: Some("2026-01-02"),
        owner: None,
        project: Some("itm_4"),
        path: "/4/5",
        cycle: None,
        members: None,
        rank: "a0",
    },
];

async fn seed(p: &Pair) {
    p.same(
        "INSERT INTO obj_spaces (id, slug, key, name, description, access, timezone, cycles, settings, states, next_number, seq, checked_on, created_at, created_by, archived_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, 1, 0, NULL, ?, ?, NULL)",
        &[t("spc_1"), t("local"), t("LOC"), t("Local"), t(""), t("private"), t("UTC"), SqlValue::Null, t("{}"), t("[]"), i(10), t("h_a")],
    )
    .await;
    for it in ITEMS {
        p.same(
            ITEM,
            &[
                t(it.id),
                t("spc_1"),
                i(it.number),
                t(it.id),
                t(it.state_cat),
                t(it.state_cat),
                SqlValue::from(it.estimate),
                SqlValue::from(it.due),
                SqlValue::from(it.owner),
                SqlValue::from(it.project),
                t(it.path),
                i(it.path.matches('/').count() as i64),
                SqlValue::from(it.cycle),
                SqlValue::from(it.members),
                t(it.rank),
                i(100 + it.number),
                i(200 + it.number),
            ],
        )
        .await;
    }
    for (item, label) in [("itm_1", "lbl_b"), ("itm_1", "lbl_a"), ("itm_3", "lbl_a")] {
        p.same(
            "INSERT INTO obj_item_labels (item, label, space) VALUES (?, ?, ?)",
            &[t(item), t(label), t("spc_1")],
        )
        .await;
    }
    for (term, item, title) in [
        ("abc", "itm_1", 1),
        ("abd", "itm_2", 0),
        ("ab", "itm_3", 1),
        ("b", "itm_4", 1),
        ("ab\u{e9}", "itm_5", 0),
    ] {
        p.same(
            "INSERT INTO obj_terms (space, term, item, title) VALUES (?, ?, ?, ?)",
            &[t("spc_1"), t(term), t(item), i(title)],
        )
        .await;
    }
}

#[tokio::test]
async fn postgres_migrates_twice_with_every_table() {
    let Some(pg) = pg("migrate").await else {
        return;
    };
    schema::migrate(&pg).await.unwrap();
    schema::migrate(&pg).await.unwrap();
    let tables = pg
        .all(
            "SELECT COUNT(*) AS n FROM information_schema.tables WHERE table_schema = current_schema() AND table_name LIKE 'obj_%'",
            &[],
        )
        .await
        .unwrap();
    let expected = OBJ_SCHEMA
        .iter()
        .filter(|s| s.starts_with("CREATE TABLE"))
        .count() as i64;
    assert_eq!(tables[0].int("n").unwrap(), expected);
    let columns = pg
        .all(
            "SELECT column_name AS c, data_type AS d, collation_name AS k FROM information_schema.columns WHERE table_schema = current_schema() AND table_name = 'obj_wakes' ORDER BY ordinal_position",
            &[],
        )
        .await
        .unwrap();
    let got: Vec<(String, String, Option<String>)> = columns
        .iter()
        .map(|r| {
            (
                r.str("c").unwrap(),
                r.str("d").unwrap(),
                r.opt_str("k").unwrap(),
            )
        })
        .collect();
    let c = Some("C".to_owned());
    assert_eq!(
        got,
        vec![
            ("item".into(), "text".into(), c.clone()),
            ("at".into(), "bigint".into(), None),
            ("by".into(), "text".into(), c.clone()),
            ("reason".into(), "text".into(), c.clone()),
            ("outcome".into(), "text".into(), c),
        ]
    );
    let spaces = pg
        .all(
            "SELECT column_name AS c FROM information_schema.columns WHERE table_schema = current_schema() AND table_name = 'obj_idem' AND column_name = 'spaces'",
            &[],
        )
        .await
        .unwrap();
    assert_eq!(spaces.len(), 1);
    pg.close().await;
}

#[tokio::test]
async fn postgres_answers_engine_statements_like_sqlite() {
    let Some(pg) = pg("parity").await else { return };
    let lite = SqliteObjStore::open(":memory:").await.unwrap();
    schema::migrate(&lite).await.unwrap();
    schema::migrate(&pg).await.unwrap();
    let p = Pair { lite, pg };
    seed(&p).await;

    let ranks = p
        .same(
            "SELECT id, rank FROM obj_items WHERE space = ? ORDER BY rank",
            &[t("spc_1")],
        )
        .await;
    let order: Vec<String> = ranks.iter().map(|r| r.str("rank").unwrap()).collect();
    assert_eq!(order, ["B", "a", "a0", "~", "\u{e9}"]);
    p.same(
        "SELECT id FROM obj_items WHERE space = ? ORDER BY due, id",
        &[t("spc_1")],
    )
    .await;
    p.same(
        "SELECT id FROM obj_items WHERE space = ? ORDER BY due DESC, id DESC",
        &[t("spc_1")],
    )
    .await;
    p.same(
        "SELECT id FROM obj_items WHERE space = ? ORDER BY project, id",
        &[t("spc_1")],
    )
    .await;

    p.same(
        "SELECT COUNT(*) AS n, SUM(state_cat NOT IN ('completed', 'canceled')) AS open FROM obj_items WHERE space = ? AND archived_at IS NULL",
        &[t("spc_1")],
    )
    .await;
    p.same(
        "SELECT COUNT(*) AS n, SUM(state_cat = 'completed') AS c, SUM(state_cat = 'started') AS s, SUM(state_cat = 'canceled') AS x,
        SUM(IFNULL(estimate, 1)) AS p, SUM(CASE WHEN state_cat = 'completed' THEN IFNULL(estimate, 1) ELSE 0 END) AS pc,
        SUM(CASE WHEN state_cat = 'started' THEN IFNULL(estimate, 1) ELSE 0 END) AS ps, SUM(CASE WHEN state_cat = 'canceled' THEN IFNULL(estimate, 1) ELSE 0 END) AS px
       FROM obj_items WHERE space = ? AND cycle = ? AND kind = 'issue' AND archived_at IS NULL",
        &[t("spc_1"), t("cyc_1")],
    )
    .await;
    p.same(
        "SELECT COUNT(*) AS n, SUM(state_cat = 'completed') AS c FROM obj_items WHERE space = ? AND cycle = ?",
        &[t("spc_1"), t("cyc_none")],
    )
    .await;
    p.same(
        "SELECT COUNT(*) AS n FROM (SELECT 1 FROM obj_items i WHERE i.space = ? AND i.archived_at IS NULL LIMIT 10001)",
        &[t("spc_1")],
    )
    .await;
    p.same("SELECT SUM(number) AS s, AVG(number) AS a, AVG(estimate) AS e, MAX(depth) AS d FROM obj_items", &[]).await;
    p.same(
        "SELECT MAX(depth) AS d FROM obj_items WHERE space = ? AND path >= ? AND path < ?",
        &[t("spc_1"), t("/1"), t("/1\u{10ffff}")],
    )
    .await;

    p.same(
        "SELECT i.id FROM obj_items i WHERE (EXISTS (SELECT 1 FROM json_each(i.members) m WHERE m.value = ?) OR EXISTS (SELECT 1 FROM json_each(i.members) m WHERE m.value = ?)) ORDER BY i.id",
        &[t("h_b"), t("h_x")],
    )
    .await;
    p.same(
        "SELECT i.id FROM obj_items i WHERE (i.members IS NULL OR i.members = '[]') ORDER BY i.id",
        &[],
    )
    .await;
    p.same(
        "SELECT item, label FROM obj_item_labels WHERE item IN (SELECT value FROM json_each(?)) ORDER BY label, item",
        &[SqlValue::json_list(&["itm_1", "itm_3"])],
    )
    .await;
    p.same(
        "SELECT item FROM obj_terms WHERE space IN (SELECT value FROM json_each(?)) AND term >= ? AND term < ? ORDER BY item",
        &[SqlValue::json_list(&["spc_1"]), t("ab"), t("ab\u{10ffff}")],
    )
    .await;
    p.same(
        "SELECT i.id, ((i.id = ?) * 2 + (EXISTS (SELECT 1 FROM obj_terms t WHERE t.space = i.space AND t.item = i.id AND t.title = 1 AND t.term >= ? AND t.term < ?))) AS k0 FROM obj_items i WHERE i.space = ? ORDER BY ((i.id = ?) * 2 + (EXISTS (SELECT 1 FROM obj_terms t WHERE t.space = i.space AND t.item = i.id AND t.title = 1 AND t.term >= ? AND t.term < ?))) DESC, i.id DESC LIMIT ?",
        &[t("itm_2"), t("ab"), t("ab\u{10ffff}"), t("spc_1"), t("itm_2"), t("ab"), t("ab\u{10ffff}"), i(10)],
    )
    .await;
    p.same(
        "SELECT i.id FROM obj_items i WHERE i.space = ? AND (+i.path >= ? AND +i.path < ?) ORDER BY i.id",
        &[t("spc_1"), t("/1"), t("/1\u{10ffff}")],
    )
    .await;
    p.same(
        "SELECT i.id FROM obj_items i WHERE i.space = ? AND i.archived_at IS NULL AND (0) ORDER BY i.updated_at DESC, i.id DESC LIMIT ?",
        &[t("spc_1"), i(10)],
    )
    .await;
    p.same(
        "SELECT i.id FROM obj_items i WHERE i.space = ? AND NOT 0 AND 1 ORDER BY i.updated_at DESC, i.id DESC LIMIT ?",
        &[t("spc_1"), i(10)],
    )
    .await;
    p.same(
        "SELECT i.id, (CASE WHEN i.owner = ? AND 0 THEN 1 WHEN i.owner = ? AND i.agent IS NULL AND i.state_cat = 'started' THEN 4 END) AS k0 FROM obj_items i WHERE (CASE WHEN i.owner = ? AND 0 THEN 1 WHEN i.owner = ? AND i.agent IS NULL AND i.state_cat = 'started' THEN 4 END) IS NOT NULL ORDER BY (CASE WHEN i.owner = ? AND 0 THEN 1 WHEN i.owner = ? AND i.agent IS NULL AND i.state_cat = 'started' THEN 4 END) ASC, i.prio_rank ASC, (i.due IS NULL) ASC, IFNULL(i.due, '') ASC, i.updated_at ASC, i.id ASC LIMIT ?",
        &[t("h_a"), t("h_a"), t("h_a"), t("h_a"), t("h_a"), t("h_a"), i(10)],
    )
    .await;

    let cursor = "SELECT i.*, (i.due IS NULL) AS k0, IFNULL(i.due, '') AS k1, i.id AS k2 FROM obj_items i WHERE i.space = ? AND (((i.due IS NULL) > ?) OR ((i.due IS NULL) = ? AND IFNULL(i.due, '') > ?) OR ((i.due IS NULL) = ? AND IFNULL(i.due, '') = ? AND i.id > ?)) ORDER BY (i.due IS NULL) ASC, IFNULL(i.due, '') ASC, i.id ASC LIMIT ?";
    let first = p
        .same(
            cursor,
            &[t("spc_1"), i(-1), i(-1), t(""), i(-1), t(""), t(""), i(2)],
        )
        .await;
    assert_eq!(first.len(), 2);
    let last = &first[1];
    let k0 = last.int("k0").unwrap();
    let k1 = last.str("k1").unwrap();
    let k2 = last.str("k2").unwrap();
    let next = p
        .same(
            cursor,
            &[
                t("spc_1"),
                i(k0),
                i(k0),
                t(&k1),
                i(k0),
                t(&k1),
                t(&k2),
                i(10),
            ],
        )
        .await;
    assert_eq!(next.len(), 3);

    for value in [
        i(2),
        SqlValue::Real(2.5),
        SqlValue::Null,
        SqlValue::Real(2.0),
    ] {
        p.same(
            "SELECT id FROM obj_items WHERE space = ? AND estimate = ? ORDER BY id",
            &[t("spc_1"), value.clone()],
        )
        .await;
        p.same(
            "SELECT id FROM obj_items WHERE space = ? AND estimate IS ? ORDER BY id",
            &[t("spc_1"), value],
        )
        .await;
    }
    p.same(
        "SELECT id FROM obj_items WHERE space = ? AND cycle IS NOT ? ORDER BY id",
        &[t("spc_1"), SqlValue::Null],
    )
    .await;
    p.same(
        "SELECT id FROM obj_items WHERE space = ? AND cycle IS ? ORDER BY id",
        &[t("spc_1"), t("cyc_1")],
    )
    .await;

    p.same_set(
        "UPDATE obj_items SET project = ?, milestone = NULL WHERE id IN (SELECT id FROM obj_items WHERE space = ? AND path >= ? AND path < ?
             AND (project IS NOT ? OR milestone IS NOT NULL) LIMIT ?) RETURNING id",
        &[SqlValue::Null, t("spc_1"), t("/1/"), t("/1/\u{10ffff}"), SqlValue::Null, i(100)],
    )
    .await;
    p.same_set(
        "UPDATE obj_items SET path = ? || substr(path, ?), depth = depth + ?
         WHERE id IN (SELECT id FROM obj_items WHERE space = ? AND path >= ? AND path < ? LIMIT ?) RETURNING id",
        &[t("/4/5/1"), i(3), i(2), t("spc_1"), t("/1"), t("/1\u{10ffff}"), i(100)],
    )
    .await;
    p.same(
        "SELECT id, path, depth, project FROM obj_items ORDER BY id",
        &[],
    )
    .await;
    p.same(
        "UPDATE obj_items SET cycle = ?, health_at = ?, estimate = ? WHERE id = ?",
        &[SqlValue::Null, SqlValue::Null, i(3), t("itm_1")],
    )
    .await;
    p.same(
        "SELECT id, cycle, health_at, estimate FROM obj_items WHERE id = ?",
        &[t("itm_1")],
    )
    .await;

    for _ in 0..2 {
        p.same(
            "INSERT OR IGNORE INTO obj_initiative_projects (initiative, project) VALUES (?, ?)",
            &[t("itm_9"), t("itm_1")],
        )
        .await;
        p.same(
            "INSERT OR IGNORE INTO obj_subs (target, principal, space, at) VALUES (?, ?, ?, ?) RETURNING target",
            &[t("itm_1"), t("h_a"), t("spc_1"), i(5)],
        )
        .await;
    }
    p.same("SELECT * FROM obj_initiative_projects", &[]).await;
    p.same(
        "SELECT i.id FROM obj_items i WHERE EXISTS (SELECT 1 FROM obj_initiative_projects ip JOIN obj_items p ON p.id = ip.project
          WHERE ip.initiative IN (SELECT value FROM json_each(?)) AND i.path >= p.path AND i.path < p.path || '\u{10ffff}') ORDER BY i.id",
        &[SqlValue::json_list(&["itm_9"])],
    )
    .await;
    for role in ["admin", "member"] {
        p.same(
            "INSERT INTO obj_members (space, principal, role, tree, added_by, added_at) VALUES (?, ?, ?, ?, ?, ?)
       ON CONFLICT (space, principal) DO UPDATE SET role = excluded.role, tree = excluded.tree",
            &[t("spc_1"), t("h_b"), t(role), i(1), t("h_a"), i(7)],
        )
        .await;
    }
    p.same("SELECT * FROM obj_members", &[]).await;
    p.same(
        "SELECT role FROM obj_members WHERE space = ? AND tree = 1 AND principal IN (SELECT value FROM json_each(?))",
        &[t("spc_1"), SqlValue::json_list(&["h_b", "h_c"])],
    )
    .await;
    p.same(
        "UPDATE obj_spaces SET seq = seq + 1 WHERE id = ? RETURNING seq",
        &[t("spc_1")],
    )
    .await;

    for (n, at, by) in [(1, 100, "h_a"), (2, 150, "h_b"), (3, 190, "h_a")] {
        p.same(
            "INSERT INTO obj_wakes (item, at, by, reason, outcome) VALUES (?, ?, ?, ?, ?)",
            &[
                t("itm_1"),
                i(at),
                t(by),
                t("explicit"),
                t(if n == 2 { "throttled" } else { "woken" }),
            ],
        )
        .await;
    }
    p.same(
        "SELECT SUM(at > ?) AS minute, COUNT(*) AS hour, MAX(at) AS last FROM obj_wakes WHERE item = ? AND at > ? AND outcome != 'throttled'",
        &[i(120), t("itm_1"), i(50)],
    )
    .await;
    p.same(
        "SELECT SUM(at > ?) AS minute, COUNT(*) AS hour, MAX(at) AS last FROM obj_wakes WHERE item = ? AND at > ? AND outcome != 'throttled'",
        &[i(120), t("itm_none"), i(50)],
    )
    .await;
    p.same(
        "SELECT COUNT(*) AS n FROM obj_wakes WHERE by = ? AND at > ? AND outcome != 'throttled'",
        &[t("h_a"), i(0)],
    )
    .await;
    p.same(
        "SELECT SUM(item = ?) AS i, SUM(by = ?) AS o FROM obj_wakes",
        &[t("itm_1"), t("h_b")],
    )
    .await;
    p.same("SELECT item, at, by FROM obj_wakes ORDER BY by, at", &[])
        .await;

    for (id, read, created) in [
        ("ntf_1", Some(5i64), 10),
        ("ntf_2", None, 11),
        ("ntf_3", Some(6), 12),
        ("ntf_4", None, 9),
    ] {
        p.same(
            "INSERT INTO obj_notifs (id, principal, space, item, event, seq, reason, actor, summary, created_at, read_at, snoozed_until, archived_at)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, NULL, NULL)",
            &[t(id), t("h_a"), t("spc_1"), t("itm_1"), t("evt"), i(1), t("mention"), t("h_b"), t("s"), i(created), SqlValue::from(read)],
        )
        .await;
    }
    p.same_set(
        "UPDATE obj_notifs SET read_at = IFNULL(read_at, ?) WHERE principal = ? AND id IN (SELECT value FROM json_each(?)) RETURNING id",
        &[i(99), t("h_a"), SqlValue::json_list(&["ntf_1", "ntf_2"])],
    )
    .await;
    p.same(
        "DELETE FROM obj_notifs WHERE id IN (SELECT id FROM obj_notifs WHERE principal = ? ORDER BY read_at IS NULL, created_at, id LIMIT ?)",
        &[t("h_a"), i(2)],
    )
    .await;
    p.same(
        "SELECT id, read_at FROM obj_notifs WHERE principal = ? AND archived_at IS NULL AND (snoozed_until IS NULL OR snoozed_until <= ?) ORDER BY created_at DESC, seq DESC, id DESC LIMIT ?",
        &[t("h_a"), i(0), i(10)],
    )
    .await;
    p.same(
        "SELECT CAST(? AS REAL) AS r, IFNULL(?, 7) AS n",
        &[t("2.5"), SqlValue::Null],
    )
    .await;
    p.pg.close().await;
}

#[tokio::test]
async fn postgres_answers_array_lists_like_sqlite() {
    let Some(pg) = pg("arrays").await else { return };
    let lite = SqliteObjStore::open(":memory:").await.unwrap();
    schema::migrate(&lite).await.unwrap();
    schema::migrate(&pg).await.unwrap();
    let p = Pair { lite, pg };
    seed(&p).await;
    for list in [
        SqlValue::json_list(&["h_a"]),
        SqlValue::json_list::<&str>(&[]),
        t("[\"h_b\",null]"),
        t("[null]"),
    ] {
        p.same(
            "SELECT id FROM obj_items WHERE owner IN (SELECT value FROM json_each(?)) ORDER BY id",
            std::slice::from_ref(&list),
        )
        .await;
        p.same(
            "SELECT id FROM obj_items WHERE (owner IS NULL OR owner NOT IN (SELECT value FROM json_each(?))) ORDER BY id",
            std::slice::from_ref(&list),
        )
        .await;
        p.same(
            "SELECT id, owner NOT IN (SELECT value FROM json_each(?)) AS n FROM obj_items ORDER BY id",
            std::slice::from_ref(&list),
        )
        .await;
    }
    p.same(
        "SELECT id FROM obj_items WHERE id IN (SELECT value FROM json_each(?)) AND id NOT IN (SELECT value FROM json_each(?)) ORDER BY id",
        &[SqlValue::json_list(&["itm_1", "itm_2", "itm_3"]), SqlValue::json_list(&["itm_2"])],
    )
    .await;
    for (list, op) in [("[2,2.5]", "IN"), ("[2.5]", "NOT IN"), ("[]", "NOT IN")] {
        let lite = format!(
            "SELECT id FROM obj_items WHERE estimate {op} (SELECT value FROM json_each(?)) ORDER BY id"
        );
        let pg = format!(
            "SELECT id FROM obj_items WHERE estimate {op} (SELECT value::double precision FROM json_each(?)) ORDER BY id"
        );
        let a = p.lite.all(&lite, &[t(list)]).await.unwrap();
        let b = p.pg.all(&pg, &[t(list)]).await.unwrap();
        assert_eq!(norm(&a), norm(&b), "estimate {op} {list}");
    }
    for (list, op) in [("[101,103]", "IN"), ("[102]", "NOT IN")] {
        let lite = format!(
            "SELECT id FROM obj_items WHERE created_at {op} (SELECT value FROM json_each(?)) ORDER BY id"
        );
        let pg = format!(
            "SELECT id FROM obj_items WHERE created_at {op} (SELECT value::bigint FROM json_each(?)) ORDER BY id"
        );
        let a = p.lite.all(&lite, &[t(list)]).await.unwrap();
        let b = p.pg.all(&pg, &[t(list)]).await.unwrap();
        assert!(!a.is_empty(), "created_at {op} {list}");
        assert_eq!(norm(&a), norm(&b), "created_at {op} {list}");
    }
    let bad =
        p.pg.all(
            "SELECT id FROM obj_items WHERE id IN (SELECT value FROM json_each(?))",
            &[t("not json")],
        )
        .await
        .unwrap_err();
    assert_eq!(bad.code, ErrorCode::Unavailable, "{bad:?}");
    p.pg.close().await;
}

#[tokio::test]
async fn postgres_term_search_uses_the_terms_key() {
    let Some(pg) = pg("terms_plan").await else {
        return;
    };
    schema::migrate(&pg).await.unwrap();
    pg.pool()
        .execute(
            "INSERT INTO obj_terms (space, term, item, title) SELECT 'spc_' || (n % 20), 't' || md5(n::text), 'itm_' || n, n % 2 FROM generate_series(1, 60000) AS n; ANALYZE obj_terms",
        )
        .await
        .unwrap();
    let plan = pg
        .all(
            "EXPLAIN SELECT item FROM obj_terms WHERE space IN (SELECT value FROM json_each(?)) AND term >= ? AND term < ?",
            &[SqlValue::json_list(&["spc_3", "spc_4"]), t("tab"), t("tab\u{10ffff}")],
        )
        .await
        .unwrap();
    let plan: Vec<String> = plan.iter().map(|r| r.str("QUERY PLAN").unwrap()).collect();
    let text = plan.join("\n");
    assert!(text.contains("obj_terms_pkey"), "{text}");
    assert!(!text.contains("Seq Scan"), "{text}");
    pg.close().await;
}

const DUE_PAGE: &str = "SELECT i.*, (i.due IS NULL) AS k0, IFNULL(i.due, '') AS k1, i.id AS k2 FROM obj_items i WHERE i.space = ? AND i.archived_at IS NULL ORDER BY (i.due IS NULL) ASC, IFNULL(i.due, '') ASC, i.id ASC LIMIT ?";

const DUE_ITEMS: &str = "INSERT INTO obj_items (id, space, number, kind, title, body, state_cat, priority, prio_rank, due, creator, path, depth, rank, created_at, updated_at, archived_at, version) SELECT 'itm_' || x, 'spc_' || (x % 4), x, 'issue', 't', '', 'backlog', 0, 5, CASE WHEN x % 3 = 0 THEN NULL ELSE '2026-01-' || (x % 28) END, 'h', '/' || x, 1, 'a', x, x, CASE WHEN x % 50 = 0 THEN 1 ELSE NULL END, 1 FROM ";

#[tokio::test]
async fn sqlite_due_pages_read_the_due_index_in_order() {
    let db = SqliteObjStore::open(":memory:").await.unwrap();
    schema::migrate(&db).await.unwrap();
    db.all(
        &format!("WITH RECURSIVE n(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM n WHERE x < 4000) {DUE_ITEMS}n"),
        &[],
    )
    .await
    .unwrap();
    db.all("ANALYZE", &[]).await.unwrap();
    let plan = db
        .all(
            &format!("EXPLAIN QUERY PLAN {DUE_PAGE}"),
            &[t("spc_1"), i(51)],
        )
        .await
        .unwrap();
    let text: Vec<String> = plan.iter().map(|r| r.str("detail").unwrap()).collect();
    let text = text.join("\n");
    assert!(text.contains("obj_items_due_order"), "{text}");
    assert!(!text.contains("TEMP B-TREE"), "{text}");
}

#[tokio::test]
async fn postgres_due_pages_read_the_due_index_in_order() {
    let Some(pg) = pg("due_plan").await else {
        return;
    };
    let lite = SqliteObjStore::open(":memory:").await.unwrap();
    schema::migrate(&lite).await.unwrap();
    schema::migrate(&pg).await.unwrap();
    pg.pool()
        .execute(format!("{DUE_ITEMS}generate_series(1, 20000) AS x; ANALYZE obj_items").as_str())
        .await
        .unwrap();
    let pg_page = DUE_PAGE.replace(
        "(i.due IS NULL)",
        "(CASE WHEN i.due IS NULL THEN 1 ELSE 0 END)",
    );
    let plan = pg
        .all(&format!("EXPLAIN {pg_page}"), &[t("spc_1"), i(51)])
        .await
        .unwrap();
    let text: Vec<String> = plan.iter().map(|r| r.str("QUERY PLAN").unwrap()).collect();
    let text = text.join("\n");
    assert!(text.contains("obj_items_due_order"), "{text}");
    assert!(!text.contains("Sort"), "{text}");
    lite.all(
        &format!("WITH RECURSIVE n(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM n WHERE x < 20000) {DUE_ITEMS}n"),
        &[],
    )
    .await
    .unwrap();
    let p = Pair { lite, pg };
    let (a, b) = p.run(DUE_PAGE, &[t("spc_2"), i(300)]).await;
    let b_pg = p.pg.all(&pg_page, &[t("spc_2"), i(300)]).await.unwrap();
    assert_eq!(norm(&a), norm(&b_pg));
    assert_eq!(a.len(), b.len());
    p.pg.close().await;
}

#[tokio::test]
async fn postgres_sessions_run_without_jit() {
    let Some(options) = pg_options("jit").await else {
        return;
    };
    let store = pg_store(&options, 2, "objt_jit").await;
    let jit = store
        .all("SELECT current_setting('jit') AS j", &[])
        .await
        .unwrap();
    assert_eq!(jit[0].str("j").unwrap(), "off");
    close_pg(store).await;
    let on = pg_store(&options.clone().options([("jit", "on")]), 2, "objt_jit_on").await;
    let jit = on
        .all("SELECT current_setting('jit') AS j", &[])
        .await
        .unwrap();
    assert_eq!(jit[0].str("j").unwrap(), "on");
    close_pg(on).await;
}

#[tokio::test]
async fn sqlite_files_open_with_the_broker_pragmas() {
    let dir = std::env::temp_dir().join(format!("objt-pragmas-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("obj.db");
    let db = SqliteObjStore::open(path.to_str().unwrap()).await.unwrap();
    for (pragma, want) in [
        ("journal_mode", t("wal")),
        ("synchronous", i(1)),
        ("busy_timeout", i(5000)),
        ("cache_size", i(-65536)),
        ("mmap_size", i(268_435_456)),
    ] {
        let rows = db.all(&format!("PRAGMA {pragma}"), &[]).await.unwrap();
        assert_eq!(rows[0].0.values().next(), Some(&want), "{pragma}");
    }
    db.close().await.unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn postgres_transactions_commit_roll_back_and_nest() {
    let Some(pg) = pg("tx").await else { return };
    schema::migrate(&pg).await.unwrap();
    let insert = "INSERT INTO obj_subs (target, principal, space, at) VALUES (?, ?, ?, ?)";
    let count = || async {
        pg.all("SELECT COUNT(*) AS n FROM obj_subs", &[])
            .await
            .unwrap()[0]
            .int("n")
            .unwrap()
    };
    let out = pg
        .transaction(Box::pin(async {
            pg.all(insert, &[t("a"), t("h"), t("s"), i(1)]).await?;
            pg.transaction(Box::pin(async {
                pg.all(insert, &[t("b"), t("h"), t("s"), i(2)]).await?;
                Ok::<_, RelayError>(Value::from(2))
            }))
            .await
        }))
        .await
        .unwrap();
    assert_eq!(out, Value::from(2));
    assert_eq!(count().await, 2);
    let failed = pg
        .transaction(Box::pin(async {
            pg.all(insert, &[t("c"), t("h"), t("s"), i(3)]).await?;
            pg.all(insert, &[t("a"), t("h"), t("s"), i(4)]).await?;
            Ok::<_, RelayError>(Value::Null)
        }))
        .await;
    assert!(failed.is_err());
    assert_eq!(count().await, 2);
    let refused = pg
        .transaction(Box::pin(async {
            pg.all(insert, &[t("d"), t("h"), t("s"), i(5)]).await?;
            Err::<Value, _>(RelayError::new(ErrorCode::InvalidParams, "no"))
        }))
        .await;
    assert_eq!(refused.unwrap_err().message, "no");
    assert_eq!(count().await, 2);
    let outside = pg
        .all("SELECT target FROM obj_subs ORDER BY target", &[])
        .await
        .unwrap();
    assert_eq!(outside.len(), 2);
    pg.close().await;
}

#[tokio::test]
async fn postgres_decodes_values_like_sqlite() {
    let Some(pg) = pg("decode").await else { return };
    let rows = pg
        .all(
            "SELECT 1::int2 AS a, 2::int4 AS b, 3::int8 AS c, 1.5::float4 AS d, 2.25::float8 AS e, 12345678901234::numeric AS f, 2.50::numeric AS g, (-0.0001)::numeric AS h, 100000000::numeric AS j, TRUE AS k, '{\"x\":1}'::json AS l, '{\"y\":2}'::jsonb AS m, 'z' AS n, NULL::text AS o, AVG(v) AS p FROM (VALUES (1::bigint), (3::bigint)) AS q(v)",
            &[],
        )
        .await
        .unwrap();
    let r = &rows[0];
    assert_eq!(r.get("a"), &i(1));
    assert_eq!(r.get("b"), &i(2));
    assert_eq!(r.get("c"), &i(3));
    assert_eq!(r.get("d"), &SqlValue::Real(1.5));
    assert_eq!(r.get("e"), &SqlValue::Real(2.25));
    assert_eq!(r.get("f"), &i(12_345_678_901_234));
    assert_eq!(r.get("g"), &SqlValue::Real(2.5));
    assert_eq!(r.get("h"), &SqlValue::Real(-0.0001));
    assert_eq!(r.get("j"), &i(100_000_000));
    assert_eq!(r.get("k"), &i(1));
    assert_eq!(r.get("l"), &t("{\"x\":1}"));
    assert_eq!(r.get("m"), &t("{\"y\": 2}"));
    assert_eq!(r.get("n"), &t("z"));
    assert_eq!(r.get("o"), &SqlValue::Null);
    assert_eq!(r.get("p"), &i(2));
    let nulls = pg
        .all(
            "SELECT ? AS a, COALESCE(?, 4) AS b, CAST(? AS TEXT) IS NULL AS c",
            &[SqlValue::Null, SqlValue::Null, SqlValue::Null],
        )
        .await
        .unwrap();
    assert_eq!(nulls[0].get("a"), &SqlValue::Null);
    assert_eq!(nulls[0].get("b"), &i(4));
    assert_eq!(nulls[0].get("c"), &i(1));
    pg.close().await;
}

const CANCEL_TABLE: &str = "CREATE TABLE IF NOT EXISTS cancel_t (tag TEXT NOT NULL)";
const CANCEL_INSERT: &str = "INSERT INTO cancel_t (tag) VALUES (?)";
/// A write inside a read commits in a transaction of its own: it stays when the read then fails, a refused write rolls
/// back alone, and work dropped before it ends leaves nothing.
async fn writes_inside_a_read(sql: &dyn ObjSql) {
    sql.all("CREATE TABLE t_rd (n BIGINT NOT NULL)", &[])
        .await
        .unwrap();
    let insert = "INSERT INTO t_rd (n) VALUES (?)";
    let failed = sql
        .read(Box::pin(async move {
            sql.transaction(Box::pin(async move {
                sql.all(insert, &[i(1)]).await?;
                Ok(Value::Null)
            }))
            .await?;
            sql.all("SELECT n FROM t_rd", &[]).await?;
            Err::<Value, _>(RelayError::new(ErrorCode::InvalidParams, "after"))
        }))
        .await;
    assert_eq!(failed.unwrap_err().message, "after");
    let seen = sql
        .read(Box::pin(async move {
            let refused = sql
                .transaction(Box::pin(async move {
                    sql.all(insert, &[i(2)]).await?;
                    Err::<Value, _>(RelayError::new(ErrorCode::InvalidParams, "no"))
                }))
                .await;
            assert_eq!(refused.unwrap_err().message, "no");
            let dropped = tokio::time::timeout(
                Duration::from_millis(100),
                sql.transaction(Box::pin(async move {
                    sql.all(insert, &[i(3)]).await?;
                    std::future::pending::<()>().await;
                    Ok(Value::Null)
                })),
            )
            .await;
            assert!(dropped.is_err());
            Ok(Value::from(sql.all("SELECT n FROM t_rd", &[]).await?.len()))
        }))
        .await
        .unwrap();
    assert_eq!(seen, Value::from(1));
    let ns: Vec<i64> = sql
        .all("SELECT n FROM t_rd ORDER BY n", &[])
        .await
        .unwrap()
        .iter()
        .map(|r| r.int("n").unwrap())
        .collect();
    assert_eq!(ns, [1]);
    for n in 1..100 {
        let row = 100 + n as i64;
        let finished = sql
            .read(Box::pin(async move {
                let done = cut(
                    n,
                    sql.transaction(Box::pin(async move {
                        sql.all(insert, &[i(row)]).await?;
                        Ok(Value::Null)
                    })),
                )
                .await;
                sql.all("SELECT n FROM t_rd", &[]).await?;
                Ok(Value::from(done.is_some()))
            }))
            .await
            .unwrap();
        let kept = sql
            .all("SELECT n FROM t_rd WHERE n = ?", &[i(row)])
            .await
            .unwrap()
            .len();
        if finished.as_bool() == Some(true) {
            assert_eq!(kept, 1, "a write that finished at poll {n} is kept");
            break;
        }
    }
    let nested = sql
        .read(Box::pin(async move {
            let dropped = tokio::time::timeout(
                Duration::from_millis(100),
                sql.transaction(Box::pin(async move {
                    sql.transaction(Box::pin(async move {
                        sql.all(insert, &[i(4)]).await?;
                        std::future::pending::<()>().await;
                        Ok(Value::Null)
                    }))
                    .await
                })),
            )
            .await;
            assert!(dropped.is_err());
            Ok(Value::from(
                sql.all("SELECT n FROM t_rd WHERE n = 4", &[]).await?.len(),
            ))
        }))
        .await
        .unwrap();
    assert_eq!(nested, Value::from(0));
    for _ in 0..2 {
        sql.read(Box::pin(async move {
            sql.all("SELECT n FROM t_rd", &[]).await?;
            Ok(Value::Null)
        }))
        .await
        .unwrap();
    }
}

#[tokio::test]
async fn sqlite_writes_inside_a_read_commit_on_their_own() {
    let memory = SqliteObjStore::open(":memory:").await.unwrap();
    writes_inside_a_read(&memory).await;
    let dir = std::env::temp_dir().join(format!("objt-read-write-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let file = SqliteObjStore::open(dir.join("obj.db").to_str().unwrap())
        .await
        .unwrap();
    writes_inside_a_read(&file).await;
    file.close().await.unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn postgres_writes_inside_a_read_commit_on_their_own() {
    let Some(pg) = pg("read_write").await else {
        return;
    };
    writes_inside_a_read(&pg).await;
    pg.close().await;
}

const LOCK_KEY: i64 = 0x6f62_6a5f_7478;

/// Polls `fut` until it is ready or has been pending `n` times, then drops it.
async fn cut<F: Future>(n: usize, fut: F) -> Option<F::Output> {
    let mut fut = pin!(fut);
    let mut pending = 0;
    std::future::poll_fn(|cx| match fut.as_mut().poll(cx) {
        Poll::Ready(v) => Poll::Ready(Some(v)),
        Poll::Pending => {
            pending += 1;
            if pending >= n {
                Poll::Ready(None)
            } else {
                Poll::Pending
            }
        }
    })
    .await
}

async fn within<T>(
    what: &str,
    secs: u64,
    fut: impl Future<Output = Result<T, RelayError>>,
) -> Result<T, String> {
    match tokio::time::timeout(Duration::from_secs(secs), fut).await {
        Ok(Ok(v)) => Ok(v),
        Ok(Err(e)) => Err(format!("{what} failed: {}", e.message)),
        Err(_) => Err(format!("{what} timed out")),
    }
}

async fn tagged(sql: &dyn ObjSql, tag: &str) -> Result<i64, RelayError> {
    sql.all(
        "SELECT COUNT(*) AS n FROM cancel_t WHERE tag = ?",
        &[t(tag)],
    )
    .await?[0]
        .int("n")
}

async fn insert_tx(sql: &dyn ObjSql, tag: &'static str) -> Result<Value, RelayError> {
    sql.transaction(Box::pin(async move {
        sql.all(CANCEL_INSERT, &[t(tag)]).await?;
        let n = tagged(sql, tag).await?;
        Ok(Value::from(n))
    }))
    .await
}

/// What runs after the cancelled transaction.
#[derive(Clone, Copy, Debug)]
enum Next {
    Outside,
    Tx,
    Peer,
    CutTx(usize),
}

/// An outside statement on `store` sees only what `peer` sees as committed, and its write commits at once.
async fn check_outside(store: &dyn ObjSql, peer: &dyn ObjSql, bad: &mut Vec<String>) {
    let mine = within("outside read", 3, tagged(store, "w")).await;
    let theirs = within("peer read", 3, tagged(peer, "w")).await;
    match (&mine, &theirs) {
        (Ok(m), Ok(p)) if m == p && *m <= 1 => {}
        _ => bad.push(format!(
            "outside read saw {mine:?} cancelled rows, committed {theirs:?}"
        )),
    }
    if let Err(e) = within("outside write", 3, store.all(CANCEL_INSERT, &[t("o")])).await {
        bad.push(e);
    }
    match within("peer read", 3, tagged(peer, "o")).await {
        Ok(1) => {}
        other => bad.push(format!(
            "an outside write is not committed: the peer sees {other:?}"
        )),
    }
}

/// The next transaction on `store` begins, sees only committed rows and commits.
async fn check_next_tx(store: &dyn ObjSql, peer: &dyn ObjSql, bad: &mut Vec<String>) {
    let seen = within(
        "next transaction",
        3,
        store.transaction(Box::pin(async move {
            let seen = tagged(store, "w").await?;
            store.all(CANCEL_INSERT, &[t("n")]).await?;
            Ok(Value::from(seen))
        })),
    )
    .await;
    let theirs = within("peer read", 3, tagged(peer, "w")).await;
    match (&seen, &theirs) {
        (Ok(s), Ok(p)) if s.as_i64() == Some(*p) => {}
        _ => bad.push(format!(
            "next transaction saw {seen:?} cancelled rows, committed {theirs:?}"
        )),
    }
    match within("peer read", 3, tagged(peer, "n")).await {
        Ok(1) => {}
        other => bad.push(format!(
            "the next transaction did not commit: the peer sees {other:?}"
        )),
    }
}

/// No transaction of `store` is left open: on SQLite another connection can write, on PostgreSQL another connection takes
/// the advisory lock and no connection named `app` idles in a transaction.
async fn check_free(peer: &dyn ObjSql, app: &str, bad: &mut Vec<String>) {
    if peer.dialect() == Dialect::Sqlite {
        if let Err(e) = within("peer write", 8, insert_tx(peer, "p")).await {
            bad.push(e);
        }
        return;
    }
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    let last = loop {
        let lock = within(
            "peer lock",
            3,
            peer.all("SELECT pg_try_advisory_xact_lock(?) AS ok", &[i(LOCK_KEY)]),
        )
        .await
        .map(|r| r[0].int("ok").unwrap_or(0));
        let open = within(
            "peer activity",
            3,
            peer.all(
                "SELECT COUNT(*) AS n FROM pg_stat_activity WHERE application_name = ? AND (state LIKE 'idle in transaction%' OR wait_event_type = 'Lock')",
                &[t(app)],
            ),
        )
        .await
        .map(|r| r[0].int("n").unwrap_or(-1));
        if lock == Ok(1) && open == Ok(0) {
            return;
        }
        let last = format!("lock taken {lock:?}, connections in a transaction {open:?}");
        if tokio::time::Instant::now() > deadline {
            break last;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    bad.push(format!("a transaction is left open: {last}"));
}

/// Cancels a transaction on `store` at its `n`th pending await, then checks what `next` runs. Returns whether the
/// transaction finished before the cut, and every broken expectation.
async fn cancel_once(
    store: &dyn ObjSql,
    peer: &dyn ObjSql,
    app: &str,
    n: usize,
    next: Next,
) -> (bool, Vec<String>) {
    let mut bad = Vec::new();
    let done = cut(n, insert_tx(store, "w")).await;
    if let Some(Err(e)) = &done {
        bad.push(format!("the transaction failed: {}", e.message));
    }
    match next {
        Next::Outside => {
            check_outside(store, peer, &mut bad).await;
            check_next_tx(store, peer, &mut bad).await;
        }
        Next::Tx => {
            check_next_tx(store, peer, &mut bad).await;
            check_outside(store, peer, &mut bad).await;
        }
        Next::Peer => {
            check_free(peer, app, &mut bad).await;
            check_outside(store, peer, &mut bad).await;
            check_next_tx(store, peer, &mut bad).await;
        }
        Next::CutTx(m) => {
            let _ = cut(m, insert_tx(store, "c")).await;
            check_outside(store, peer, &mut bad).await;
            check_next_tx(store, peer, &mut bad).await;
        }
    }
    check_free(peer, app, &mut bad).await;
    (done.is_some(), bad)
}

async fn sqlite_sweep(name: &str, nexts: &[Next]) {
    let mut bad = Vec::new();
    for &next in nexts {
        for n in 1.. {
            assert!(n < 100, "{next:?}: the transaction never finished");
            let path = std::env::temp_dir().join(format!(
                "objt-{name}-{}-{n}-{next:?}.db",
                std::process::id()
            ));
            let path = path.to_str().unwrap().to_owned();
            let store = SqliteObjStore::open(&path).await.unwrap();
            store.all(CANCEL_TABLE, &[]).await.unwrap();
            let peer = SqliteObjStore::open(&path).await.unwrap();
            let (finished, fails) = cancel_once(&store, &peer, "", n, next).await;
            bad.extend(
                fails
                    .into_iter()
                    .map(|f| format!("{next:?} cut at {n}: {f}")),
            );
            drop(store);
            drop(peer);
            for suffix in ["", "-wal", "-shm"] {
                let _ = std::fs::remove_file(format!("{path}{suffix}"));
            }
            if finished {
                break;
            }
        }
    }
    assert!(bad.is_empty(), "{}", bad.join("\n"));
}

#[tokio::test]
async fn sqlite_cancelled_transactions_leave_nothing_open() {
    sqlite_sweep("cancel", &[Next::Outside, Next::Tx, Next::Peer]).await;
}

#[tokio::test]
async fn sqlite_cancelled_recovery_leaves_nothing_open() {
    sqlite_sweep("recover", &[Next::CutTx(1), Next::CutTx(2), Next::CutTx(3)]).await;
}

/// Options for a fresh schema in `SCP_TEST_PG_URL` or `SCP_RELAY_TEST_PG`, if configured.
async fn pg_options(name: &str) -> Option<PgConnectOptions> {
    let Some(url) = support::pg_url() else {
        eprintln!("skip PostgreSQL: neither SCP_TEST_PG_URL nor SCP_RELAY_TEST_PG is set");
        return None;
    };
    let admin = PgPoolOptions::new()
        .max_connections(1)
        .connect(&url)
        .await
        .expect("SCP_TEST_PG_URL or SCP_RELAY_TEST_PG is set but PostgreSQL is unreachable");
    let schema = format!("objt_{name}");
    admin
        .execute(format!("DROP SCHEMA IF EXISTS {schema} CASCADE; CREATE SCHEMA {schema}").as_str())
        .await
        .unwrap();
    admin.close().await;
    Some(
        PgConnectOptions::from_str(&url)
            .unwrap()
            .options([("search_path", schema.as_str())]),
    )
}

async fn pg_store(options: &PgConnectOptions, max: u32, app: &str) -> PostgresObjStore {
    let pool = PgPoolOptions::new()
        .max_connections(max)
        .connect_with(options.clone().application_name(app))
        .await
        .unwrap();
    PostgresObjStore::from_pool(pool)
}

async fn close_pg(store: PostgresObjStore) {
    let _ = tokio::time::timeout(Duration::from_secs(2), store.close()).await;
}

#[tokio::test]
async fn postgres_cancelled_transactions_leave_nothing_open() {
    let Some(options) = pg_options("cancel").await else {
        return;
    };
    let app = "objt_cancel";
    let peer = pg_store(&options, 2, "objt_cancel_peer").await;
    peer.all(CANCEL_TABLE, &[]).await.unwrap();
    let mut bad = Vec::new();
    for next in [
        Next::Outside,
        Next::Tx,
        Next::Peer,
        Next::CutTx(1),
        Next::CutTx(2),
    ] {
        for n in 1.. {
            assert!(n < 200, "{next:?}: the transaction never finished");
            peer.all("DELETE FROM cancel_t", &[]).await.unwrap();
            let store = pg_store(&options, 1, app).await;
            let (finished, fails) = cancel_once(&store, &peer, app, n, next).await;
            bad.extend(
                fails
                    .into_iter()
                    .map(|f| format!("{next:?} cut at {n}: {f}")),
            );
            close_pg(store).await;
            if finished {
                break;
            }
        }
    }
    close_pg(peer).await;
    assert!(bad.is_empty(), "{}", bad.join("\n"));
}

#[tokio::test]
async fn postgres_a_transaction_cancelled_waiting_for_the_lock_leaves_nothing_open() {
    let Some(options) = pg_options("cancel_wait").await else {
        return;
    };
    let app = "objt_cancel_wait";
    let peer = pg_store(&options, 2, "objt_cancel_wait_peer").await;
    peer.all(CANCEL_TABLE, &[]).await.unwrap();
    let store = pg_store(&options, 1, app).await;
    let (held, holding) = tokio::sync::oneshot::channel::<()>();
    let (release, released) = tokio::sync::oneshot::channel::<()>();
    let hold = peer.transaction(Box::pin(async move {
        let _ = held.send(());
        let _ = released.await;
        Ok(Value::Null)
    }));
    let wait = async {
        holding.await.unwrap();
        let waited = tokio::time::timeout(Duration::from_millis(500), insert_tx(&store, "w")).await;
        assert!(waited.is_err(), "the lock was not held: {waited:?}");
        release.send(()).unwrap();
    };
    let (held, ()) = tokio::join!(hold, wait);
    held.unwrap();
    let mut bad = Vec::new();
    check_free(&peer, app, &mut bad).await;
    check_outside(&store, &peer, &mut bad).await;
    check_next_tx(&store, &peer, &mut bad).await;
    check_free(&peer, app, &mut bad).await;
    close_pg(store).await;
    close_pg(peer).await;
    assert!(bad.is_empty(), "{}", bad.join("\n"));
}
