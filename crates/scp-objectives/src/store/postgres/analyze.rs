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

/// The engine's unqualified DML after rewriting INSERT OR IGNORE.
pub(super) fn target(statement: &str) -> Option<&str> {
    let mut words = statement.split_ascii_whitespace();
    match words.next()? {
        "INSERT" if words.next()? == "INTO" => {}
        "UPDATE" => {}
        "DELETE" if words.next()? == "FROM" => {}
        _ => return None,
    }
    let table = words.next()?.split('(').next()?;
    table.starts_with("obj_").then_some(table)
}

/// Keep RETURNING rows. Other writes report the size of the page in the command tag.
pub(super) async fn fetch<'c>(
    query: Query<'_, Postgres, PgArguments>,
    executor: impl Executor<'c, Database = Postgres>,
    target: Option<&str>,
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

#[derive(Clone, Default)]
pub(super) struct Changes(BTreeMap<String, u64>);

impl Changes {
    pub(super) fn record(&mut self, table: Option<&str>, count: u64) {
        if let Some(table) = table
            && count > 0
        {
            *self.0.entry(table.to_owned()).or_default() += count;
        }
    }
}

#[derive(Default)]
struct Table {
    pending: u64,
    rows: u64,
}

impl Table {
    fn due(&self) -> bool {
        // One early sample, then roughly one pass per doubling during a load.
        self.pending >= MIN_CHANGES.max(self.rows)
    }
}

#[derive(Default)]
struct State {
    tables: BTreeMap<String, Table>,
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
        let mut due = false;
        for (name, count) in changes.0 {
            let table = state.tables.entry(name).or_default();
            table.pending += count;
            due |= table.due();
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

    /// Take only the current counts. Commits during the pass accumulate for the next one.
    async fn run(self, pool: PgPool) {
        let mut running = Running(Some(&self));
        loop {
            let mut due = BTreeMap::new();
            {
                let mut state = self.state();
                for (name, table) in &mut state.tables {
                    if table.due() {
                        due.insert(name.clone(), std::mem::take(&mut table.pending));
                    }
                }
                if due.is_empty() {
                    state.worker = None;
                    running.0 = None;
                    return;
                }
            }
            if let Err(e) = self.refresh(&pool, &due).await {
                tracing::warn!("objectives ANALYZE failed: {e}");
            }
        }
    }

    async fn refresh(&self, pool: &PgPool, due: &BTreeMap<String, u64>) -> Result<(), sqlx::Error> {
        let tables = sqlx::query_as::<_, (String, String, i64, bool, i64)>(
            "SELECT s.relname::text, format('%I.%I', s.schemaname, s.relname),
                    c.reltuples::bigint, s.last_analyze IS NULL AND s.last_autoanalyze IS NULL,
                    s.n_mod_since_analyze
             FROM pg_catalog.pg_stat_user_tables s JOIN pg_catalog.pg_class c ON c.oid = s.relid
             WHERE s.schemaname = current_schema() AND s.relname::text = ANY($1::text[])
               AND left(s.relname, 4) = 'obj_'
             ORDER BY s.relname = 'obj_items' DESC, s.relname",
        )
        .bind(due.keys().cloned().collect::<Vec<_>>())
        .fetch_all(pool)
        .await?;

        let mut refreshed = Vec::new();
        for (name, qualified, rows, missing, modified) in tables {
            let count = due[&name];
            // PostgreSQL's modification counter can lag the commit that woke us.
            let changed = count.max(modified.max(0) as u64);
            if !missing && rows > 0 && changed < rows as u64 {
                let mut state = self.state();
                let table = state.tables.entry(name).or_default();
                table.rows = rows as u64;
                table.pending += changed;
                continue;
            }
            if let Err(e) = pool.execute(format!("ANALYZE {qualified}").as_str()).await {
                tracing::warn!("objectives ANALYZE {qualified} failed: {e}");
                continue;
            }
            refreshed.push(name);
        }
        if !refreshed.is_empty() {
            let sizes = sqlx::query_as::<_, (String, i64)>(
                "SELECT c.relname::text, c.reltuples::bigint
                 FROM pg_catalog.pg_class c JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace
                 WHERE n.nspname = current_schema() AND c.relname::text = ANY($1::text[])",
            )
            .bind(refreshed)
            .fetch_all(pool)
            .await?;
            let mut state = self.state();
            for (name, size) in sizes {
                state.tables.entry(name).or_default().rows = size.max(0) as u64;
            }
        }
        Ok(())
    }
}
