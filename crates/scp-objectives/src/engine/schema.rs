//! The objectives tables: SQLite DDL, and its PostgreSQL form with byte-order text so ranges and ranks sort the same.
use super::{
    Res,
    sql::{Dialect, ObjSql, SqlValue, storage},
};
use serde_json::Value;

pub const OBJ_SCHEMA: &[&str] = &[
    "CREATE TABLE IF NOT EXISTS obj_spaces (id TEXT PRIMARY KEY, slug TEXT NOT NULL UNIQUE, key TEXT NOT NULL UNIQUE, name TEXT NOT NULL, description TEXT NOT NULL, access TEXT NOT NULL, timezone TEXT NOT NULL, cycles TEXT, settings TEXT NOT NULL, states TEXT NOT NULL, next_number INTEGER NOT NULL, seq INTEGER NOT NULL, checked_on TEXT, created_at INTEGER NOT NULL, created_by TEXT NOT NULL, archived_at INTEGER)",
    "CREATE TABLE IF NOT EXISTS obj_members (space TEXT NOT NULL, principal TEXT NOT NULL, role TEXT NOT NULL, tree INTEGER NOT NULL, added_by TEXT NOT NULL, added_at INTEGER NOT NULL, PRIMARY KEY (space, principal))",
    "CREATE INDEX IF NOT EXISTS obj_members_principal ON obj_members (principal)",
    "CREATE TABLE IF NOT EXISTS obj_items (id TEXT PRIMARY KEY, space TEXT NOT NULL, number INTEGER NOT NULL, kind TEXT NOT NULL, slug TEXT, title TEXT NOT NULL, body TEXT NOT NULL, state TEXT, status TEXT, state_cat TEXT NOT NULL, priority INTEGER NOT NULL, prio_rank INTEGER NOT NULL, estimate REAL, due TEXT, start_on TEXT, target_on TEXT, owner TEXT, agent TEXT, creator TEXT NOT NULL, parent TEXT, project TEXT, path TEXT NOT NULL, depth INTEGER NOT NULL, cycle TEXT, milestone TEXT, members TEXT, rank TEXT NOT NULL, ext_key TEXT, last_agent TEXT, health TEXT, health_at INTEGER, r_issues INTEGER NOT NULL DEFAULT 0, r_completed INTEGER NOT NULL DEFAULT 0, r_started INTEGER NOT NULL DEFAULT 0, r_canceled INTEGER NOT NULL DEFAULT 0, p_total REAL NOT NULL DEFAULT 0, p_completed REAL NOT NULL DEFAULT 0, p_started REAL NOT NULL DEFAULT 0, p_canceled REAL NOT NULL DEFAULT 0, created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL, started_at INTEGER, completed_at INTEGER, canceled_at INTEGER, archived_at INTEGER, version INTEGER NOT NULL, review_contributors TEXT NOT NULL DEFAULT '[]', child_epoch INTEGER NOT NULL DEFAULT 0 CHECK(child_epoch >= 0))",
    "CREATE TABLE IF NOT EXISTS obj_review_policy (space TEXT PRIMARY KEY, generation INTEGER NOT NULL DEFAULT 0)",
    "CREATE TABLE IF NOT EXISTS obj_review_items (item TEXT PRIMARY KEY, latest_id TEXT NOT NULL)",
    "CREATE TABLE IF NOT EXISTS obj_reviews (id TEXT PRIMARY KEY, space TEXT NOT NULL, item TEXT NOT NULL, requested_by TEXT NOT NULL, reviewer TEXT NOT NULL, reviewer_controller TEXT NOT NULL, version INTEGER NOT NULL, material TEXT NOT NULL, generation INTEGER NOT NULL, request_seq INTEGER NOT NULL, requested_at INTEGER NOT NULL, request_note TEXT, state TEXT NOT NULL, decided_at INTEGER, decision TEXT, comment TEXT, dismissed_at INTEGER, dismissal TEXT, used_version INTEGER, UNIQUE(space, request_seq))",
    "CREATE INDEX IF NOT EXISTS obj_reviews_item ON obj_reviews (item, request_seq)",
    "CREATE INDEX IF NOT EXISTS obj_reviews_reviewer ON obj_reviews (reviewer, state, item)",
    "CREATE INDEX IF NOT EXISTS obj_reviews_space ON obj_reviews (space, state, item)",
    "CREATE INDEX IF NOT EXISTS obj_reviews_open ON obj_reviews (item) WHERE used_version IS NULL AND state IN ('requested', 'approved')",
    "CREATE INDEX IF NOT EXISTS obj_items_last_agent ON obj_items (last_agent) WHERE last_agent IS NOT NULL",
    "CREATE UNIQUE INDEX IF NOT EXISTS obj_items_number ON obj_items (space, number)",
    "CREATE UNIQUE INDEX IF NOT EXISTS obj_items_ext ON obj_items (space, ext_key) WHERE ext_key IS NOT NULL",
    "CREATE INDEX IF NOT EXISTS obj_items_updated ON obj_items (space, archived_at, state_cat, updated_at, id)",
    "CREATE INDEX IF NOT EXISTS obj_items_space_updated ON obj_items (space, updated_at, id)",
    "CREATE INDEX IF NOT EXISTS obj_items_owner ON obj_items (space, owner, state_cat)",
    "CREATE INDEX IF NOT EXISTS obj_items_agent ON obj_items (space, agent, state_cat)",
    "CREATE INDEX IF NOT EXISTS obj_items_agent_only ON obj_items (agent)",
    "CREATE INDEX IF NOT EXISTS obj_items_owner_only ON obj_items (owner)",
    "CREATE INDEX IF NOT EXISTS obj_items_parent ON obj_items (space, parent, rank)",
    "CREATE INDEX IF NOT EXISTS obj_items_path ON obj_items (space, path)",
    "CREATE INDEX IF NOT EXISTS obj_items_cycle ON obj_items (space, cycle)",
    "CREATE INDEX IF NOT EXISTS obj_items_milestone ON obj_items (space, milestone)",
    "CREATE INDEX IF NOT EXISTS obj_items_due ON obj_items (space, due)",
    "CREATE INDEX IF NOT EXISTS obj_items_due_order ON obj_items (space, (due IS NULL), IFNULL(due, ''), id)",
    "CREATE INDEX IF NOT EXISTS obj_items_priority ON obj_items (space, prio_rank, id)",
    "CREATE INDEX IF NOT EXISTS obj_items_rank ON obj_items (space, rank, id)",
    "CREATE TABLE IF NOT EXISTS obj_item_labels (item TEXT NOT NULL, label TEXT NOT NULL, space TEXT NOT NULL, PRIMARY KEY (item, label))",
    "CREATE INDEX IF NOT EXISTS obj_item_labels_label ON obj_item_labels (space, label, item)",
    "CREATE TABLE IF NOT EXISTS obj_initiative_projects (initiative TEXT NOT NULL, project TEXT NOT NULL, PRIMARY KEY (initiative, project))",
    "CREATE INDEX IF NOT EXISTS obj_initiative_projects_project ON obj_initiative_projects (project)",
    "CREATE TABLE IF NOT EXISTS obj_records (id TEXT PRIMARY KEY, space TEXT, item TEXT, type TEXT NOT NULL, position REAL NOT NULL, data TEXT NOT NULL, created_by TEXT NOT NULL, created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL, archived_at INTEGER)",
    "CREATE INDEX IF NOT EXISTS obj_records_space ON obj_records (space, type, position)",
    "CREATE INDEX IF NOT EXISTS obj_records_item ON obj_records (item, type, created_at)",
    "CREATE TABLE IF NOT EXISTS obj_comments (id TEXT PRIMARY KEY, space TEXT NOT NULL, item TEXT NOT NULL, author TEXT NOT NULL, body TEXT NOT NULL, reply_to TEXT, created_at INTEGER NOT NULL, edited_at INTEGER, deleted_at INTEGER, kind TEXT NOT NULL DEFAULT 'comment', error TEXT)",
    "CREATE INDEX IF NOT EXISTS obj_comments_item ON obj_comments (item, created_at, id)",
    "CREATE TABLE IF NOT EXISTS obj_relations (id TEXT PRIMARY KEY, space TEXT NOT NULL, type TEXT NOT NULL, src TEXT NOT NULL, dst TEXT NOT NULL, created_by TEXT NOT NULL, created_at INTEGER NOT NULL, removed_at INTEGER)",
    "CREATE UNIQUE INDEX IF NOT EXISTS obj_relations_pair ON obj_relations (type, src, dst)",
    "CREATE INDEX IF NOT EXISTS obj_relations_dst ON obj_relations (dst, type)",
    "CREATE TABLE IF NOT EXISTS obj_links (id TEXT PRIMARY KEY, space TEXT NOT NULL, item TEXT NOT NULL, url TEXT NOT NULL, kind TEXT NOT NULL, title TEXT NOT NULL, meta TEXT NOT NULL, created_by TEXT NOT NULL, created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL, removed_at INTEGER)",
    "CREATE UNIQUE INDEX IF NOT EXISTS obj_links_url ON obj_links (item, url)",
    "CREATE TABLE IF NOT EXISTS obj_subs (target TEXT NOT NULL, principal TEXT NOT NULL, space TEXT NOT NULL, at INTEGER NOT NULL, PRIMARY KEY (target, principal))",
    "CREATE INDEX IF NOT EXISTS obj_subs_principal ON obj_subs (principal)",
    "CREATE TABLE IF NOT EXISTS obj_events (space TEXT NOT NULL, seq INTEGER NOT NULL, id TEXT NOT NULL, at INTEGER NOT NULL, actor TEXT NOT NULL, item TEXT, type TEXT NOT NULL, changes TEXT, record TEXT, summary TEXT NOT NULL, PRIMARY KEY (space, seq))",
    "CREATE INDEX IF NOT EXISTS obj_events_item ON obj_events (item, seq)",
    "CREATE TABLE IF NOT EXISTS obj_notifs (id TEXT PRIMARY KEY, principal TEXT NOT NULL, space TEXT NOT NULL, item TEXT NOT NULL, event TEXT NOT NULL, seq INTEGER NOT NULL, reason TEXT NOT NULL, actor TEXT NOT NULL, summary TEXT NOT NULL, created_at INTEGER NOT NULL, read_at INTEGER, snoozed_until INTEGER, archived_at INTEGER)",
    "CREATE INDEX IF NOT EXISTS obj_notifs_principal ON obj_notifs (principal, archived_at, created_at, id)",
    "CREATE INDEX IF NOT EXISTS obj_notifs_read ON obj_notifs (principal, read_at)",
    "CREATE TABLE IF NOT EXISTS obj_terms (space TEXT NOT NULL, term TEXT NOT NULL, item TEXT NOT NULL, title INTEGER NOT NULL, PRIMARY KEY (space, term, item))",
    "CREATE INDEX IF NOT EXISTS obj_terms_item ON obj_terms (item)",
    "CREATE TABLE IF NOT EXISTS obj_idem (caller TEXT NOT NULL, client_id TEXT NOT NULL, payload_hash TEXT NOT NULL, result TEXT NOT NULL, created_at INTEGER NOT NULL, PRIMARY KEY (caller, client_id))",
    "CREATE TABLE IF NOT EXISTS obj_grant_receipts (scope TEXT NOT NULL, op_id TEXT NOT NULL, inputs TEXT NOT NULL, answer TEXT NOT NULL, expires_at INTEGER NOT NULL, PRIMARY KEY (scope, op_id))",
    "CREATE INDEX IF NOT EXISTS obj_grant_expiry ON obj_grant_receipts (expires_at)",
    "CREATE TABLE IF NOT EXISTS obj_wakes (item TEXT NOT NULL, at INTEGER NOT NULL, by TEXT NOT NULL, reason TEXT NOT NULL, outcome TEXT NOT NULL)",
    "CREATE INDEX IF NOT EXISTS obj_wakes_item ON obj_wakes (item, at)",
    "CREATE INDEX IF NOT EXISTS obj_wakes_by ON obj_wakes (by, at)",
    "CREATE TABLE IF NOT EXISTS obj_asks (message TEXT PRIMARY KEY, item TEXT NOT NULL, comment TEXT NOT NULL, asker TEXT NOT NULL, target TEXT NOT NULL, created_at INTEGER NOT NULL, expires_at INTEGER NOT NULL)",
    "CREATE TABLE IF NOT EXISTS obj_chats (id TEXT PRIMARY KEY, space TEXT NOT NULL, item TEXT NOT NULL, started_by TEXT NOT NULL, harness TEXT, mode TEXT NOT NULL, machine TEXT, source TEXT NOT NULL, endpoint TEXT NOT NULL, endpoint_id TEXT, launch_hash TEXT NOT NULL, state TEXT NOT NULL, reason TEXT, at_seq INTEGER NOT NULL, created_at INTEGER NOT NULL, last_at INTEGER NOT NULL, ended_at INTEGER, purged_at INTEGER)",
    "CREATE INDEX IF NOT EXISTS obj_chats_item ON obj_chats (item, created_at)",
    "CREATE INDEX IF NOT EXISTS obj_chats_owner ON obj_chats (started_by, state)",
    "CREATE TABLE IF NOT EXISTS obj_chat_messages (chat TEXT NOT NULL, seq INTEGER NOT NULL, from_kind TEXT NOT NULL, by TEXT NOT NULL, text TEXT NOT NULL, at INTEGER NOT NULL, PRIMARY KEY (chat, seq))",
    "CREATE TABLE IF NOT EXISTS obj_cycle_days (cycle TEXT NOT NULL, date TEXT NOT NULL, points REAL NOT NULL, completed REAL NOT NULL, started REAL NOT NULL, PRIMARY KEY (cycle, date))",
    "CREATE TABLE IF NOT EXISTS obj_external (space TEXT NOT NULL, target TEXT NOT NULL, kind TEXT NOT NULL, system TEXT NOT NULL, ext_id TEXT NOT NULL, url TEXT, synced_version TEXT, synced_at INTEGER, PRIMARY KEY (space, target, system))",
    "CREATE UNIQUE INDEX IF NOT EXISTS obj_external_id ON obj_external (system, ext_id, space, kind)",
    "CREATE INDEX IF NOT EXISTS obj_external_target ON obj_external (target, kind)",
];

/// Columns added after a table's first release: added to an older table on migration.
pub const OBJ_COLUMNS: &[(&str, &str, &str)] = &[
    ("obj_items", "ext_key", "TEXT"),
    ("obj_items", "last_agent", "TEXT"),
    (
        "obj_items",
        "review_contributors",
        "TEXT NOT NULL DEFAULT '[]'",
    ),
    (
        "obj_items",
        "child_epoch",
        "INTEGER NOT NULL DEFAULT 0 CHECK(child_epoch >= 0)",
    ),
    ("obj_comments", "kind", "TEXT NOT NULL DEFAULT 'comment'"),
    ("obj_comments", "error", "TEXT"),
    ("obj_chats", "endpoint_id", "TEXT"),
    ("obj_chats", "launch_hash", "TEXT NOT NULL DEFAULT ''"),
    ("obj_relations", "removed_at", "INTEGER"),
    ("obj_links", "removed_at", "INTEGER"),
    ("obj_idem", "spaces", "TEXT"),
];

/// Indexes on expressions, in PostgreSQL's form of the sort keys they serve (its `ORDER BY` puts nulls first). PostgreSQL
/// builds them concurrently, after the migration's transaction, so a large table stays writable meanwhile.
const POSTGRES_INDEXES: &[(&str, &str)] = &[(
    "obj_items_due_order",
    "CREATE INDEX CONCURRENTLY IF NOT EXISTS obj_items_due_order ON obj_items (space, (CASE WHEN due IS NULL THEN 1 ELSE 0 END) NULLS FIRST, COALESCE(due, '') NULLS FIRST, id)",
)];

fn concurrent(statement: &str) -> bool {
    POSTGRES_INDEXES
        .iter()
        .any(|(name, _)| statement.starts_with(&format!("CREATE INDEX IF NOT EXISTS {name} ")))
}

/// A statement in PostgreSQL's types: text compares by byte, integers are 64-bit, reals double, and the column `by` quoted.
pub fn postgres(statement: &str) -> String {
    if let Some((_, index)) = POSTGRES_INDEXES
        .iter()
        .find(|(name, _)| statement.starts_with(&format!("CREATE INDEX IF NOT EXISTS {name} ")))
    {
        return (*index).to_owned();
    }
    let mut out = String::with_capacity(statement.len() + 64);
    let mut word = String::new();
    let flush = |word: &mut String, out: &mut String| {
        match word.as_str() {
            "TEXT" => out.push_str("TEXT COLLATE \"C\""),
            "INTEGER" => out.push_str("BIGINT"),
            "REAL" => out.push_str("DOUBLE PRECISION"),
            "by" => out.push_str("\"by\""),
            w => out.push_str(w),
        }
        word.clear();
    };
    let mut quoted = false;
    for c in statement.chars() {
        if c == '\'' {
            quoted = !quoted;
        }
        if !quoted && (c.is_ascii_alphanumeric() || c == '_') {
            word.push(c);
        } else {
            flush(&mut word, &mut out);
            out.push(c);
        }
    }
    flush(&mut word, &mut out);
    out
}

/// Creates the tables, adds the columns an older store lacks, then the indexes, in one writer transaction, so stores
/// migrating at once take turns; on PostgreSQL the expression indexes are built concurrently after it.
pub async fn migrate(sql: &dyn ObjSql) -> Res<()> {
    migrate_with_guards(sql, false).await
}

pub(in crate::engine) async fn migrate_with_guards(sql: &dyn ObjSql, opted_in: bool) -> Res<()> {
    check_guards(sql, opted_in)?;
    sql.transaction(Box::pin(async move {
        migrate_in(sql, opted_in).await.map(|()| Value::Null)
    }))
    .await?;
    if sql.dialect() == Dialect::Postgres {
        for (name, index) in POSTGRES_INDEXES {
            build_concurrently(sql, name, index).await?;
        }
    }
    Ok(())
}

/// The state of a concurrently built index in the current schema.
enum Build {
    Missing,
    Valid,
    /// left invalid by a build that is still running, or by one that failed
    Invalid {
        running: bool,
    },
}

async fn build_state(sql: &dyn ObjSql, name: &str) -> Res<Build> {
    let rows = sql
        .all(
            "SELECT (CASE WHEN x.indisvalid THEN 1 ELSE 0 END)::bigint AS valid, (CASE WHEN EXISTS (SELECT 1 FROM pg_stat_progress_create_index p WHERE p.index_relid = c.oid) THEN 1 ELSE 0 END)::bigint AS running FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace JOIN pg_index x ON x.indexrelid = c.oid WHERE n.nspname = current_schema() AND c.relname = $1",
            &[SqlValue::Text(name.to_owned())],
        )
        .await?;
    Ok(match rows.first() {
        None => Build::Missing,
        Some(row) if row.int("valid")? == 1 => Build::Valid,
        Some(row) => Build::Invalid {
            running: row.int("running")? == 1,
        },
    })
}

/// Builds an index concurrently until a valid one stands. A store waits while another store's build of it runs; a build
/// that failed, or lost a deadlock to another store's build, is dropped and run again, a bounded number of times.
async fn build_concurrently(sql: &dyn ObjSql, name: &str, index: &str) -> Res<()> {
    const TRIES: usize = 50;
    let mut tries = 0;
    let mut last = None;
    loop {
        let outcome = match build_state(sql, name).await? {
            Build::Valid => return Ok(()),
            Build::Invalid { running: true } => None,
            Build::Missing => Some(sql.all(index, &[]).await),
            Build::Invalid { running: false } => Some(
                sql.all(&format!("DROP INDEX CONCURRENTLY IF EXISTS {name}"), &[])
                    .await,
            ),
        };
        if let Some(outcome) = outcome {
            tries += 1;
            if let Err(e) = outcome {
                last = Some(e);
            }
            if tries == TRIES {
                return Err(
                    last.unwrap_or_else(|| storage(format!("the index {name} was not built")))
                );
            }
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
}

fn review_guards() -> [(&'static str, String); 3] {
    const REFUSE: &str = "BEGIN SELECT RAISE(ABORT, 'review required: this store needs an engine with review support'); END";
    [
        (
            "obj_review_guard_v1_settings",
            r#"BEFORE UPDATE OF settings ON obj_spaces
    WHEN CASE WHEN json_valid(OLD.settings) THEN json_extract(OLD.settings, '$.review.mode') END = 'required'
      AND CASE WHEN json_valid(NEW.settings) THEN json_type(NEW.settings, '$.review') END IS NOT 'object'"#,
        ),
        (
            "obj_review_guard_v1_done",
            r#"BEFORE UPDATE OF state_cat ON obj_items
    WHEN NEW.state_cat = 'completed' AND OLD.state_cat <> 'completed' AND EXISTS (SELECT 1 FROM obj_spaces WHERE id = NEW.space
    AND CASE WHEN json_valid(settings) THEN json_extract(settings, '$.review.mode') END = 'required')
      AND (OLD.state_cat = 'canceled' OR NEW.archived_at IS NOT NULL
        OR NOT EXISTS (SELECT 1 FROM obj_reviews WHERE item = NEW.id AND state = 'approved'
          AND (used_version IS NULL OR used_version = NEW.version)))"#,
        ),
        (
            "obj_review_guard_v1_insert",
            r#"BEFORE INSERT ON obj_items
    WHEN NEW.state_cat = 'completed' AND EXISTS (SELECT 1 FROM obj_spaces WHERE id = NEW.space
    AND CASE WHEN json_valid(settings) THEN json_extract(settings, '$.review.mode') END = 'required')"#,
        ),
    ]
    .map(|(name, body)| (name, format!("CREATE TRIGGER {name} {body} {REFUSE}")))
}

async fn guard_sql(sql: &dyn ObjSql, name: &str) -> Res<Option<String>> {
    super::sql::one(
        sql,
        "SELECT sql FROM sqlite_master WHERE type = 'trigger' AND name = ?",
        &[name.into()],
    )
    .await?
    .map(|r| r.str("sql"))
    .transpose()
}

fn check_guards(sql: &dyn ObjSql, opted_in: bool) -> Res<()> {
    if opted_in && (sql.dialect() != Dialect::Sqlite || !sql.supports_sqlite_review_guards()) {
        return Err(storage("SQLite review guards unavailable"));
    }
    Ok(())
}

/// The empty space id survives the last policy being disabled. Run under the activating writer.
pub(in crate::engine) async fn fence_writers(sql: &dyn ObjSql, opted_in: bool) -> Res<()> {
    check_guards(sql, opted_in)?;
    sql.all(
        "INSERT INTO obj_review_policy (space, generation) VALUES ('', 1) ON CONFLICT(space) DO NOTHING",
        &[],
    )
    .await?;
    if opted_in {
        for (name, statement) in review_guards() {
            if let Some(old) = guard_sql(sql, name).await? {
                if old == statement {
                    continue;
                }
                sql.all(&format!("DROP TRIGGER {name}"), &[]).await?;
            }
            sql.all(&statement, &[]).await?;
            if guard_sql(sql, name).await?.as_deref() != Some(statement.as_str()) {
                return Err(storage(format!("failed to install {name}")));
            }
        }
    }
    Ok(())
}

async fn migrate_in(sql: &dyn ObjSql, opted_in: bool) -> Res<()> {
    let dialect = sql.dialect();
    let form = |s: &str| match dialect {
        Dialect::Sqlite => s.to_owned(),
        Dialect::Postgres => postgres(s),
    };
    for statement in OBJ_SCHEMA.iter().filter(|s| s.starts_with("CREATE TABLE")) {
        sql.all(&form(statement), &[]).await?;
    }
    let (columns, relations) = match dialect {
        Dialect::Sqlite => (Vec::new(), Vec::new()),
        Dialect::Postgres => postgres_catalog(sql).await?,
    };
    for (table, column, kind) in OBJ_COLUMNS {
        match dialect {
            Dialect::Sqlite => {
                let columns = sql.all(&format!("PRAGMA table_info({table})"), &[]).await?;
                if !columns
                    .iter()
                    .any(|c| c.opt_str("name").ok().flatten().as_deref() == Some(*column))
                {
                    sql.all(
                        &format!("ALTER TABLE {table} ADD COLUMN {column} {kind}"),
                        &[],
                    )
                    .await?;
                }
            }
            Dialect::Postgres => {
                if !columns.contains(&(table.to_string(), column.to_string())) {
                    sql.all(
                        &postgres(&format!(
                            "ALTER TABLE {table} ADD COLUMN IF NOT EXISTS {column} {kind}"
                        )),
                        &[],
                    )
                    .await?;
                }
            }
        }
    }
    for statement in OBJ_SCHEMA.iter().filter(|s| {
        !s.starts_with("CREATE TABLE") && !(dialect == Dialect::Postgres && concurrent(s))
    }) {
        if dialect == Dialect::Postgres
            && index_name(statement).is_some_and(|name| relations.iter().any(|r| r == name))
        {
            continue;
        }
        sql.all(&form(statement), &[]).await?;
    }
    if super::sql::one(
        sql,
        "SELECT 1 FROM obj_review_policy WHERE space = '' OR generation > 0 LIMIT 1",
        &[],
    )
    .await?
    .is_some()
    {
        fence_writers(sql, opted_in).await?;
    }
    Ok(())
}

/// The columns and relations of the current schema. On PostgreSQL adding a column or an index that already exists still
/// locks its table, which would deadlock with another store's concurrent index build, so the migration skips them.
async fn postgres_catalog(sql: &dyn ObjSql) -> Res<(Vec<(String, String)>, Vec<String>)> {
    let columns = sql
        .all(
            "SELECT table_name::text AS t, column_name::text AS c FROM information_schema.columns WHERE table_schema = current_schema()",
            &[],
        )
        .await?
        .iter()
        .map(|r| Ok((r.str("t")?, r.str("c")?)))
        .collect::<Res<Vec<_>>>()?;
    let relations = sql
        .all(
            "SELECT c.relname::text AS name FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace WHERE n.nspname = current_schema()",
            &[],
        )
        .await?
        .iter()
        .map(|r| r.str("name"))
        .collect::<Res<Vec<_>>>()?;
    Ok((columns, relations))
}

fn index_name(statement: &str) -> Option<&str> {
    statement
        .strip_prefix("CREATE INDEX IF NOT EXISTS ")
        .or_else(|| statement.strip_prefix("CREATE UNIQUE INDEX IF NOT EXISTS "))
        .and_then(|rest| rest.split(' ').next())
}

#[cfg(test)]
mod tests {
    #[test]
    fn review_guard_text_matches_typescript() {
        let expected = [
            r#"CREATE TRIGGER obj_review_guard_v1_settings BEFORE UPDATE OF settings ON obj_spaces
    WHEN CASE WHEN json_valid(OLD.settings) THEN json_extract(OLD.settings, '$.review.mode') END = 'required'
      AND CASE WHEN json_valid(NEW.settings) THEN json_type(NEW.settings, '$.review') END IS NOT 'object' BEGIN SELECT RAISE(ABORT, 'review required: this store needs an engine with review support'); END"#,
            r#"CREATE TRIGGER obj_review_guard_v1_done BEFORE UPDATE OF state_cat ON obj_items
    WHEN NEW.state_cat = 'completed' AND OLD.state_cat <> 'completed' AND EXISTS (SELECT 1 FROM obj_spaces WHERE id = NEW.space
    AND CASE WHEN json_valid(settings) THEN json_extract(settings, '$.review.mode') END = 'required')
      AND (OLD.state_cat = 'canceled' OR NEW.archived_at IS NOT NULL
        OR NOT EXISTS (SELECT 1 FROM obj_reviews WHERE item = NEW.id AND state = 'approved'
          AND (used_version IS NULL OR used_version = NEW.version))) BEGIN SELECT RAISE(ABORT, 'review required: this store needs an engine with review support'); END"#,
            r#"CREATE TRIGGER obj_review_guard_v1_insert BEFORE INSERT ON obj_items
    WHEN NEW.state_cat = 'completed' AND EXISTS (SELECT 1 FROM obj_spaces WHERE id = NEW.space
    AND CASE WHEN json_valid(settings) THEN json_extract(settings, '$.review.mode') END = 'required') BEGIN SELECT RAISE(ABORT, 'review required: this store needs an engine with review support'); END"#,
        ];
        for ((_, statement), literal) in super::review_guards().into_iter().zip(expected) {
            assert_eq!(statement, literal);
        }
    }
}
