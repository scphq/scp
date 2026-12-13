//! Refresh planner statistics after bulk writes to this store's schema.
use sqlx::{
    Execute, Executor, PgPool, Postgres,
    postgres::{PgArguments, PgRow},
    query::Query,
};
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
};
use tokio::task::JoinHandle;

const MIN_CHANGES: u64 = 1_000;

#[derive(Clone, Copy)]
enum Operation {
    Insert,
    Update,
    Delete,
    Upsert,
}

#[derive(Clone, Copy)]
pub(super) struct Target<'a> {
    name: &'a str,
    operation: Operation,
}

/// The engine's unqualified DML after rewriting INSERT OR IGNORE.
pub(super) fn target(statement: &str) -> Option<Target<'_>> {
    let mut words = statement.split_ascii_whitespace();
    let operation = match words.next()? {
        "INSERT" if words.next()? == "INTO" => {
            if statement.contains("DO UPDATE") {
                Operation::Upsert
            } else {
                Operation::Insert
            }
        }
        "UPDATE" => Operation::Update,
        "DELETE" if words.next()? == "FROM" => Operation::Delete,
        _ => return None,
    };
    let name = words.next()?.split('(').next()?;
    (name.starts_with("obj_") && !name.contains('.')).then_some(Target { name, operation })
}

/// Keep RETURNING rows. Other writes report the size of the page in the command tag.
pub(super) async fn fetch<'c>(
    query: Query<'_, Postgres, PgArguments>,
    executor: impl Executor<'c, Database = Postgres>,
    target: Option<Target<'_>>,
) -> Result<(Vec<PgRow>, u64), sqlx::Error> {
    if target.is_none() {
        return query.fetch_all(executor).await.map(|rows| (rows, 0));
    }
    if query
        .sql()
        .split(|c: char| !c.is_ascii_alphabetic())
        .any(|s| s.eq_ignore_ascii_case("RETURNING"))
    {
        let rows = query.fetch_all(executor).await?;
        let count = rows.len() as u64;
        return Ok((rows, count));
    }
    let result = query.execute(executor).await?;
    Ok((Vec::new(), result.rows_affected()))
}

#[derive(Clone, Copy, Default)]
struct Counts {
    changes: u64,
    growth: i64,
    upserts: i64,
}

impl Counts {
    fn add(&mut self, other: Self) {
        self.changes += other.changes;
        self.growth += other.growth;
        self.upserts += other.upserts;
    }

    // Sample after 1,000 changes, then roughly once per doubling.
    fn due(self, rows: Option<i64>) -> bool {
        match rows {
            None => self.changes >= MIN_CHANGES,
            Some(rows) => self.growth + self.upserts >= rows.max(MIN_CHANGES as i64),
        }
    }
}

#[derive(Clone, Default)]
pub(super) struct Changes(BTreeMap<String, Counts>);

impl Changes {
    pub(super) fn record(&mut self, target: Option<Target<'_>>, count: u64) {
        if let Some(target) = target
            && count > 0
        {
            let counts = self.0.entry(target.name.to_owned()).or_default();
            counts.changes += count;
            match target.operation {
                Operation::Insert => counts.growth += count as i64,
                Operation::Delete => counts.growth -= count as i64,
                Operation::Upsert => counts.upserts += count as i64,
                Operation::Update => {}
            }
        }
    }
}

#[derive(Default)]
struct Table {
    pending: Counts,
    rows: Option<i64>,
    failed_at: Option<u64>,
    disabled: bool,
}

impl Table {
    fn due(&self, commit: u64) -> bool {
        !self.disabled && self.failed_at != Some(commit) && self.pending.due(self.rows)
    }

    // Preserve commits that arrived while this table was being checked.
    fn finish(&mut self, snapshot: Counts, rows: i64, remaining: Counts) {
        self.failed_at = None;
        self.rows = Some(rows);
        self.pending.changes -= snapshot.changes;
        self.pending.growth -= snapshot.growth;
        self.pending.upserts -= snapshot.upserts;
        self.pending.add(remaining);
    }
}

#[derive(Default)]
struct State {
    tables: BTreeMap<String, Table>,
    commit: u64,
    retry: bool,
    worker: Option<JoinHandle<()>>,
    closed: bool,
}

#[derive(Clone, Default)]
pub(super) struct Analyzer(Arc<Mutex<State>>);

/// A runtime shutdown can drop the worker before the store gets to join it.
struct Running<'a>(Option<&'a Analyzer>);

impl Drop for Running<'_> {
    fn drop(&mut self) {
        if let Some(analyzer) = self.0 {
            analyzer.state().worker = None;
            tracing::warn!("objectives ANALYZE worker interrupted");
        }
    }
}

impl Analyzer {
    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub(super) fn committed(&self, pool: &PgPool, changes: Changes) {
        if changes.0.is_empty() {
            return;
        }
        let mut state = self.state();
        if state.closed {
            return;
        }
        state.commit += 1;
        let commit = state.commit;
        let mut due = state.retry;
        for (name, counts) in changes.0 {
            let table = state.tables.entry(name).or_default();
            if !table.disabled {
                table.pending.add(counts);
                due |= table.due(commit);
            }
        }
        if due && state.worker.is_none() {
            state.worker = Some(tokio::spawn(self.clone().run(pool.clone())));
        }
    }

    pub(super) async fn close(&self) {
        let worker = {
            let mut state = self.state();
            state.closed = true;
            state.worker.take()
        };
        if let Some(worker) = worker
            && let Err(e) = worker.await
        {
            tracing::warn!("objectives ANALYZE worker stopped: {e}");
        }
    }

    async fn run(self, pool: PgPool) {
        let mut running = Running(Some(&self));
        loop {
            let mut due = Vec::new();
            {
                let mut state = self.state();
                for (name, table) in &state.tables {
                    if table.due(state.commit) {
                        due.push(name.clone());
                    }
                }
                if state.closed || due.is_empty() {
                    state.retry = state
                        .tables
                        .values()
                        .any(|t| t.failed_at.is_some() && t.pending.due(t.rows));
                    state.worker = None;
                    running.0 = None;
                    return;
                }
            }
            due.sort_by_key(|name| name != "obj_items");
            for name in due {
                let (commit, snapshot) = {
                    let state = self.state();
                    if state.closed {
                        running.0 = None;
                        return;
                    }
                    let table = &state.tables[&name];
                    if !table.due(state.commit) {
                        continue;
                    }
                    (state.commit, table.pending)
                };
                let result = refresh(&pool, &name, snapshot).await;
                let mut state = self.state();
                let table = state.tables.get_mut(&name).unwrap();
                match result {
                    Ok(Some((rows, remaining))) => table.finish(snapshot, rows, remaining),
                    Ok(None) => {
                        table.disabled = true;
                        table.failed_at = None;
                    }
                    // Keep the snapshot pending. Only a later commit can retry.
                    Err(e) => {
                        let first_failure = table.failed_at.replace(commit).is_none();
                        drop(state);
                        if first_failure {
                            tracing::warn!("objectives ANALYZE {name} failed: {e}");
                        }
                    }
                }
            }
        }
    }
}

/// Return the analyzed size and any growth still below the threshold.
async fn refresh(
    pool: &PgPool,
    name: &str,
    mut counts: Counts,
) -> Result<Option<(i64, Counts)>, sqlx::Error> {
    let mut tx = pool.begin().await?;
    tx.execute("SET LOCAL lock_timeout = '100ms'").await?;
    let (qualified, rows, missing, allowed) = sqlx::query_as::<_, (String, i64, bool, bool)>(
        "SELECT format('%I.%I', s.schemaname, s.relname), greatest(c.reltuples::bigint, 0),
                s.last_analyze IS NULL AND s.last_autoanalyze IS NULL,
                pg_has_role(d.datdba, 'USAGE') OR
                CASE WHEN current_setting('server_version_num')::int >= 170000
                     THEN has_table_privilege(c.oid, 'MAINTAIN')
                     ELSE pg_has_role(c.relowner, 'USAGE') END
         FROM pg_catalog.pg_stat_user_tables s JOIN pg_catalog.pg_class c ON c.oid = s.relid
         JOIN pg_catalog.pg_database d ON d.datname = current_database()
         WHERE s.relid = to_regclass($1) AND left(s.relname, 4) = 'obj_'",
    )
    .bind(name)
    .fetch_one(&mut *tx)
    .await?;
    if !allowed {
        tracing::warn!("objectives ANALYZE disabled for {qualified}: insufficient privileges");
        return Ok(None);
    }

    // An upsert's command tag includes updates. Check actual growth only for ambiguous pages.
    if !missing && counts.upserts > 0 && counts.due(Some(rows)) {
        let size: i64 = sqlx::query_scalar(&format!(
            "SELECT count(*) FROM (SELECT FROM {qualified} LIMIT $1) AS sample"
        ))
        .bind(rows + rows.max(MIN_CHANGES as i64))
        .fetch_one(&mut *tx)
        .await?;
        counts.growth = size - rows;
        counts.upserts = 0;
    }
    if !missing && !counts.due(Some(rows)) {
        tx.commit().await?;
        return Ok(Some((rows, counts)));
    }
    tx.execute(format!("ANALYZE {qualified}").as_str()).await?;
    let size: i64 = sqlx::query_scalar(
        "SELECT greatest(reltuples::bigint, 0)
         FROM pg_catalog.pg_class WHERE oid = to_regclass($1)",
    )
    .bind(name)
    .fetch_one(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(Some((size, Counts::default())))
}
