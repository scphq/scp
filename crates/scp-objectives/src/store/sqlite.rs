//! An [`ObjSql`] over one SQLite connection with sqlx: a file, or `:memory:` for tests.
use crate::engine::sql::{Dialect, ObjSql, Row, SqlValue, TxWork, storage};
use async_trait::async_trait;
use scp_core::protocol::RelayError;
use serde_json::Value;
use sqlx::{
    Column, ConnectOptions, Connection, Row as _, SqliteConnection, TypeInfo, ValueRef,
    sqlite::{
        SqliteArguments, SqliteConnectOptions, SqliteJournalMode, SqliteRow, SqliteSynchronous,
    },
};
use std::{
    str::FromStr,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
};

static SAVEPOINTS: AtomicU64 = AtomicU64::new(0);
use tokio::sync::Mutex;

/// One connection for one engine: statements run in order, and a transaction holds it from `BEGIN` to its end, so a
/// statement from outside the transaction waits for it to end.
pub struct SqliteObjStore {
    shared: Arc<Shared>,
}

struct Shared {
    /// held by a transaction from before `BEGIN` until it has ended, and by each statement from outside a transaction
    gate: Mutex<()>,
    conn: Mutex<Conn>,
    /// savepoints whose work was dropped before it ended: rolled back before the transaction's next statement or end
    abandoned: std::sync::Mutex<Vec<String>>,
}

/// A savepoint whose work has not ended. Dropped before then, it leaves its name to be rolled back.
struct Pending<'a> {
    shared: &'a Shared,
    name: Option<String>,
}

impl Drop for Pending<'_> {
    fn drop(&mut self) {
        if let Some(name) = self.name.take() {
            self.shared
                .abandoned
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(name);
        }
    }
}

/// Rolls back the savepoints whose work was dropped, so the transaction never commits what they had written. A name
/// leaves the list only once its rollback returned: while one is left, every later statement and `COMMIT` fails.
async fn settle(shared: &Shared, conn: &mut Conn) -> Result<(), RelayError> {
    loop {
        let next = shared
            .abandoned
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .last()
            .cloned();
        let Some(name) = next else { return Ok(()) };
        for statement in [format!("ROLLBACK TO {name}"), format!("RELEASE {name}")] {
            match sqlx::query(&statement)
                .persistent(false)
                .execute(&mut conn.raw)
                .await
            {
                Err(sqlx::Error::Database(e)) if e.message().contains("no such savepoint") => {}
                done => {
                    done.map_err(storage)?;
                }
            }
        }
        shared
            .abandoned
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|n| *n != name);
    }
}

struct Conn {
    raw: SqliteConnection,
    /// set before `BEGIN` is sent and cleared once `COMMIT` or `ROLLBACK` has returned: while set, a transaction may be
    /// open, so whoever next holds the gate rolls it back first
    dirty: bool,
}

/// A transaction that has not ended yet. Dropped before then, it rolls the transaction back in a task of its own, so the
/// database is not left locked until the store is next used.
struct Unsettled(Option<Arc<Shared>>);

impl Drop for Unsettled {
    fn drop(&mut self) {
        let Some(shared) = self.0.take() else { return };
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return;
        };
        runtime.spawn(async move {
            let _gate = shared.gate.lock().await;
            let _ = recover(&mut *shared.conn.lock().await).await;
        });
    }
}

/// Rolls back a transaction that may still be open. Its `BEGIN` may never have run, or its `COMMIT` may have run, so a
/// rollback with no transaction to end is no failure.
async fn recover(conn: &mut Conn) -> Result<(), RelayError> {
    if !conn.dirty {
        return Ok(());
    }
    match sqlx::query("ROLLBACK").execute(&mut conn.raw).await {
        Err(sqlx::Error::Database(e)) if e.message().contains("no transaction is active") => {}
        done => {
            done.map_err(storage)?;
        }
    }
    conn.dirty = false;
    Ok(())
}

tokio::task_local! {
    static IN_TX: usize;
    /// set inside [`ObjSql::read`]: its transaction only reads
    static IN_READ: usize;
}

pub(crate) fn query<'a>(
    statement: &'a str,
    params: &'a [SqlValue],
) -> sqlx::query::Query<'a, sqlx::Sqlite, SqliteArguments<'a>> {
    let mut query = sqlx::query(statement);
    for param in params {
        query = match param {
            SqlValue::Null => query.bind(Option::<i64>::None),
            SqlValue::Int(v) => query.bind(*v),
            SqlValue::Real(v) => query.bind(*v),
            SqlValue::Text(v) => query.bind(v.as_str()),
        };
    }
    query
}

pub(crate) fn rows(rows: Vec<SqliteRow>) -> Result<Vec<Row>, RelayError> {
    rows.into_iter()
        .map(|row| {
            let mut out = Row::default();
            for column in row.columns() {
                let i = column.ordinal();
                let raw = row.try_get_raw(i).map_err(storage)?;
                let value = if raw.is_null() {
                    SqlValue::Null
                } else {
                    match raw.type_info().name() {
                        "INTEGER" => SqlValue::Int(row.try_get(i).map_err(storage)?),
                        "REAL" => SqlValue::Real(row.try_get(i).map_err(storage)?),
                        "TEXT" => SqlValue::Text(row.try_get(i).map_err(storage)?),
                        kind => {
                            return Err(storage(format!(
                                "unsupported SQLite type {kind} in {}",
                                column.name()
                            )));
                        }
                    }
                };
                out.0.insert(column.name().to_owned(), value);
            }
            Ok(out)
        })
        .collect()
}

impl SqliteObjStore {
    /// Opens (creating) a database file, or `:memory:`, with the pragmas the broker sets on its database.
    pub async fn open(path: &str) -> Result<Self, RelayError> {
        let options = if path == ":memory:" {
            SqliteConnectOptions::from_str("sqlite::memory:").map_err(storage)?
        } else {
            SqliteConnectOptions::new()
                .filename(path)
                .create_if_missing(true)
                .journal_mode(SqliteJournalMode::Wal)
                .synchronous(SqliteSynchronous::Normal)
                .pragma("mmap_size", "268435456")
        }
        .busy_timeout(std::time::Duration::from_secs(5))
        .pragma("cache_size", "-65536")
        .statement_cache_capacity(1024);
        let raw = options.connect().await.map_err(storage)?;
        Ok(Self {
            shared: Arc::new(Shared {
                gate: Mutex::new(()),
                conn: Mutex::new(Conn { raw, dirty: false }),
                abandoned: std::sync::Mutex::new(Vec::new()),
            }),
        })
    }

    fn key(&self) -> usize {
        Arc::as_ptr(&self.shared) as *const () as usize
    }

    fn inside(&self) -> bool {
        IN_TX.try_with(|k| *k == self.key()).unwrap_or(false)
    }

    fn reading(&self) -> bool {
        IN_READ.try_with(|k| *k == self.key()).unwrap_or(false)
    }

    /// Runs a savepoint statement unprepared: each savepoint has a name of its own, which would otherwise push the
    /// engine's statements out of the statement cache.
    async fn exec(&self, statement: &str) -> Result<(), RelayError> {
        let mut conn = self.shared.conn.lock().await;
        sqlx::query(statement)
            .persistent(false)
            .execute(&mut conn.raw)
            .await
            .map(|_| ())
            .map_err(storage)
    }

    /// A transaction inside the open one: an `Err` from its work rolls back that work alone.
    async fn savepoint(&self, work: TxWork<'_>) -> Result<Value, RelayError> {
        settle(&self.shared, &mut *self.shared.conn.lock().await).await?;
        let name = format!("obj_sp{}", SAVEPOINTS.fetch_add(1, Ordering::Relaxed));
        self.exec(&format!("SAVEPOINT {name}")).await?;
        let mut pending = Pending {
            shared: &self.shared,
            name: Some(name.clone()),
        };
        let out = work.await;
        if out.is_err() {
            self.exec(&format!("ROLLBACK TO {name}")).await?;
        }
        self.exec(&format!("RELEASE {name}")).await?;
        pending.name = None;
        out
    }

    /// A write inside a read, committed in a transaction of its own as a store with a connection beside the read's would.
    /// The read only read, so its transaction ends first; the write runs in a savepoint of its own `BEGIN IMMEDIATE` that
    /// stays pending until its `COMMIT` returned, so a write dropped at any point is rolled back before the read's next
    /// statement; the read then goes on in a new transaction.
    async fn beside_read(&self, work: TxWork<'_>) -> Result<Value, RelayError> {
        {
            let mut conn = self.shared.conn.lock().await;
            settle(&self.shared, &mut conn).await?;
            sqlx::query("COMMIT")
                .execute(&mut conn.raw)
                .await
                .map_err(storage)?;
            if let Err(e) = sqlx::query("BEGIN IMMEDIATE").execute(&mut conn.raw).await {
                sqlx::query("BEGIN DEFERRED")
                    .execute(&mut conn.raw)
                    .await
                    .map_err(storage)?;
                return Err(storage(e));
            }
        }
        let name = format!("obj_sp{}", SAVEPOINTS.fetch_add(1, Ordering::Relaxed));
        self.exec(&format!("SAVEPOINT {name}")).await?;
        let mut pending = Pending {
            shared: &self.shared,
            name: Some(name.clone()),
        };
        let out = IN_READ.scope(0, work).await;
        let mut conn = self.shared.conn.lock().await;
        let mut ended = settle(&self.shared, &mut conn).await;
        if ended.is_ok() && out.is_err() {
            ended = sqlx::query(&format!("ROLLBACK TO {name}"))
                .persistent(false)
                .execute(&mut conn.raw)
                .await
                .map(|_| ())
                .map_err(storage);
        }
        if ended.is_ok() {
            ended = sqlx::query("COMMIT")
                .execute(&mut conn.raw)
                .await
                .map(|_| ())
                .map_err(storage);
        }
        let out = match ended {
            Ok(()) => out,
            Err(e) => {
                recover(&mut conn).await?;
                Err(e)
            }
        };
        pending.name = None;
        conn.dirty = true;
        sqlx::query("BEGIN DEFERRED")
            .execute(&mut conn.raw)
            .await
            .map_err(storage)?;
        out
    }

    /// Closes the connection once no other handle holds it.
    pub async fn close(self) -> Result<(), RelayError> {
        match Arc::try_unwrap(self.shared) {
            Ok(shared) => shared.conn.into_inner().raw.close().await.map_err(storage),
            Err(_) => Ok(()),
        }
    }
}

#[async_trait]
impl ObjSql for SqliteObjStore {
    fn dialect(&self) -> Dialect {
        Dialect::Sqlite
    }

    async fn all(&self, statement: &str, params: &[SqlValue]) -> Result<Vec<Row>, RelayError> {
        let outside = if self.inside() {
            None
        } else {
            Some(self.shared.gate.lock().await)
        };
        let mut conn = self.shared.conn.lock().await;
        if outside.is_some() {
            recover(&mut conn).await?;
        } else {
            settle(&self.shared, &mut conn).await?;
        }
        rows(
            query(statement, params)
                .fetch_all(&mut conn.raw)
                .await
                .map_err(storage)?,
        )
    }

    async fn transaction<'a>(&'a self, work: TxWork<'a>) -> Result<Value, RelayError> {
        if self.reading() {
            return self.beside_read(work).await;
        }
        if self.inside() {
            return self.savepoint(work).await;
        }
        let _gate = self.shared.gate.lock().await;
        let mut unsettled = Unsettled(Some(self.shared.clone()));
        {
            let mut conn = self.shared.conn.lock().await;
            recover(&mut conn).await?;
            self.shared
                .abandoned
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clear();
            conn.dirty = true;
            sqlx::query("BEGIN IMMEDIATE")
                .execute(&mut conn.raw)
                .await
                .map_err(storage)?;
        }
        let out = IN_TX.scope(self.key(), work).await;
        let mut conn = self.shared.conn.lock().await;
        let out = match out {
            Ok(v) => settle(&self.shared, &mut conn).await.map(|()| v),
            e => e,
        };
        if out.is_ok() {
            match sqlx::query("COMMIT").execute(&mut conn.raw).await {
                Ok(_) => conn.dirty = false,
                Err(e) => {
                    recover(&mut conn).await?;
                    unsettled.0 = None;
                    return Err(storage(e));
                }
            }
        } else {
            recover(&mut conn).await?;
        }
        unsettled.0 = None;
        out
    }

    async fn read<'a>(&'a self, work: TxWork<'a>) -> Result<Value, RelayError> {
        if self.inside() {
            return work.await;
        }
        let _gate = self.shared.gate.lock().await;
        let mut unsettled = Unsettled(Some(self.shared.clone()));
        {
            let mut conn = self.shared.conn.lock().await;
            recover(&mut conn).await?;
            self.shared
                .abandoned
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clear();
            conn.dirty = true;
            sqlx::query("BEGIN DEFERRED")
                .execute(&mut conn.raw)
                .await
                .map_err(storage)?;
        }
        let out = IN_TX
            .scope(self.key(), IN_READ.scope(self.key(), work))
            .await;
        let mut conn = self.shared.conn.lock().await;
        if out.is_err() {
            recover(&mut conn).await?;
            unsettled.0 = None;
            return out;
        }
        if let Err(e) = settle(&self.shared, &mut conn).await {
            recover(&mut conn).await?;
            unsettled.0 = None;
            return Err(e);
        }
        match sqlx::query("COMMIT").execute(&mut conn.raw).await {
            Ok(_) => conn.dirty = false,
            Err(sqlx::Error::Database(e)) if e.message().contains("no transaction is active") => {
                conn.dirty = false;
            }
            Err(e) => {
                recover(&mut conn).await?;
                unsettled.0 = None;
                return Err(storage(e));
            }
        }
        unsettled.0 = None;
        out
    }

    fn snapshots(&self) -> bool {
        true
    }

    fn in_transaction(&self) -> Option<bool> {
        Some(self.inside())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use scp_core::protocol::ErrorCode;

    #[tokio::test]
    async fn a_savepoint_cancelled_during_its_rollback_never_commits_its_work() {
        let store = SqliteObjStore::open(":memory:").await.unwrap();
        store
            .all("CREATE TABLE t_sp (n INTEGER NOT NULL)", &[])
            .await
            .unwrap();
        let held = std::sync::Mutex::new(None);
        let (s, held_ref) = (&store, &held);
        store
            .transaction(Box::pin(async move {
                let nested = s.transaction(Box::pin(async move {
                    s.all("INSERT INTO t_sp (n) VALUES (?)", &[SqlValue::Int(1)])
                        .await?;
                    let conn = s.shared.conn.lock().await;
                    *held_ref.lock().unwrap() = Some(conn);
                    Err(RelayError::new(ErrorCode::InvalidParams, "refused"))
                }));
                assert!(
                    tokio::time::timeout(std::time::Duration::from_millis(50), nested)
                        .await
                        .is_err()
                );
                held_ref.lock().unwrap().take();
                s.all("INSERT INTO t_sp (n) VALUES (?)", &[SqlValue::Int(2)])
                    .await?;
                Ok(Value::Null)
            }))
            .await
            .unwrap();
        let rows = store
            .all("SELECT n FROM t_sp ORDER BY n", &[])
            .await
            .unwrap();
        let ns: Vec<i64> = rows.iter().map(|r| r.int("n").unwrap()).collect();
        assert_eq!(ns, [2]);
    }

    #[tokio::test]
    async fn a_write_inside_a_write_still_joins_it_as_a_savepoint() {
        let store = SqliteObjStore::open(":memory:").await.unwrap();
        store
            .all("CREATE TABLE t_rd (n INTEGER NOT NULL)", &[])
            .await
            .unwrap();
        let s = &store;
        store
            .transaction(Box::pin(async move {
                s.read(Box::pin(async move {
                    s.transaction(Box::pin(async move {
                        s.all("INSERT INTO t_rd (n) VALUES (?)", &[SqlValue::Int(2)])
                            .await?;
                        Ok(Value::Null)
                    }))
                    .await
                }))
                .await
            }))
            .await
            .unwrap();
        assert_eq!(store.all("SELECT n FROM t_rd", &[]).await.unwrap().len(), 1);
    }
}
