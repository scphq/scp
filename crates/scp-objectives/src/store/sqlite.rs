//! An [`ObjSql`] over SQLite with one writer and independent readers on WAL files.
use crate::engine::sql::{Dialect, ObjSql, Row, SnapshotReader, SqlValue, TxWork, storage};
use async_trait::async_trait;
use scp_core::protocol::RelayError;
use serde_json::Value;
use sqlx::{
    Column, ConnectOptions, Connection, Row as _, Sqlite, SqliteConnection, SqlitePool, TypeInfo,
    ValueRef,
    pool::PoolConnection,
    sqlite::{
        SqliteArguments, SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions, SqliteRow,
        SqliteSynchronous,
    },
};
use std::{
    path::PathBuf,
    str::FromStr,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
};
use tokio::{
    sync::{Mutex, RwLock},
    task::JoinHandle,
};

static SAVEPOINTS: AtomicU64 = AtomicU64::new(0);
const WAL_LIMIT: u64 = 8 * 1024 * 1024;
const WAL_WARN: u64 = 64 * 1024 * 1024;
const WAL_CHECK_INTERVAL: u32 = 16;
const WAL_MAX_INTERVAL: u32 = 256;

/// Ordinary reads, transactions and outside statements share the writer. Each strict snapshot leases its own connection.
pub struct SqliteObjStore {
    shared: Arc<Shared>,
    wal: Option<Wal>,
}

struct Wal {
    readers: SqlitePool,
    path: PathBuf,
}

/// Until the transaction end is confirmed, dropping the lease discards the connection.
struct Lease(Option<PoolConnection<Sqlite>>);

impl Lease {
    fn conn(&mut self) -> Result<&mut SqliteConnection, RelayError> {
        self.0
            .as_deref_mut()
            .ok_or_else(|| storage("the snapshot has no connection"))
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        if let Some(conn) = self.0.take() {
            drop(conn.detach());
        }
    }
}

struct Shared {
    /// Strict readers use only their leases. Checkpoints take the write guard after acquiring the writer.
    snapshots: RwLock<()>,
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
    since_check: u32,
    check_interval: u32,
    checkpoint: Option<JoinHandle<()>>,
    /// set before `BEGIN` is sent and cleared once `COMMIT` or `ROLLBACK` has returned: while set, a transaction may be
    /// open, so whoever next holds the gate rolls it back first
    dirty: bool,
}

/// Returns false when the next check should back off.
async fn checkpoint(shared: &Shared, path: PathBuf) -> bool {
    let bytes = match tokio::fs::metadata(path).await {
        Ok(stat) if stat.len() >= WAL_LIMIT => stat.len(),
        Ok(_) => return true,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return true,
        Err(e) => {
            tracing::warn!(error = %e, "objectives: cannot check WAL size");
            return false;
        }
    };
    if bytes >= WAL_WARN {
        tracing::warn!(bytes, "objectives: large SQLite WAL");
    }
    let _gate = shared.gate.lock().await;
    let mut conn = shared.conn.lock().await;
    if conn.dirty {
        return true;
    }
    // A different store or process may still have the file open.
    if let Err(e) = sqlx::query("PRAGMA busy_timeout = 5")
        .persistent(false)
        .execute(&mut conn.raw)
        .await
    {
        tracing::warn!(error = %e, "objectives: cannot set checkpoint timeout");
        return false;
    }
    // Block new snapshots only while existing ones drain and SQLite truncates the WAL.
    let idle = shared.snapshots.write().await;
    let result = sqlx::query_scalar::<_, i64>("PRAGMA wal_checkpoint(TRUNCATE)")
        .fetch_one(&mut conn.raw)
        .await;
    drop(idle);
    if let Err(e) = sqlx::query("PRAGMA busy_timeout = 5000")
        .persistent(false)
        .execute(&mut conn.raw)
        .await
    {
        tracing::warn!(error = %e, "objectives: cannot restore writer timeout");
    }
    match result {
        Ok(0) => true,
        Ok(_) => {
            tracing::debug!(bytes, "objectives: WAL checkpoint busy");
            false
        }
        Err(e) => {
            tracing::warn!(bytes, error = %e, "objectives: WAL checkpoint failed");
            false
        }
    }
}

/// A transaction that has not ended yet. Dropped before then, it rolls the transaction back in a task of its own, so the
/// database is not left locked until the store is next used.
struct Unsettled(Option<Arc<Shared>>);

impl Unsettled {
    /// Keep the original error and leave recovery armed if rollback itself fails.
    async fn rollback(&mut self, conn: &mut Conn) {
        if recover(conn).await.is_ok() {
            self.0 = None;
        }
    }
}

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

/// Cancellation or SQLite itself may already have ended the transaction.
async fn rollback(raw: &mut SqliteConnection) -> Result<(), RelayError> {
    match sqlx::query("ROLLBACK").execute(raw).await {
        Err(sqlx::Error::Database(e)) if e.message().contains("no transaction is active") => Ok(()),
        done => done.map(|_| ()).map_err(storage),
    }
}

async fn recover(conn: &mut Conn) -> Result<(), RelayError> {
    if conn.dirty {
        rollback(&mut conn.raw).await?;
        conn.dirty = false;
    }
    Ok(())
}

tokio::task_local! {
    static IN_TX: usize;
    /// set inside [`ObjSql::read`]: its transaction only reads
    static IN_READ: usize;
    /// A read borrowing a writer keeps nested transactions on that writer as savepoints.
    static JOINED_READ: usize;
    static SNAPSHOT: (usize, Arc<Mutex<Lease>>);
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
        Self::open_with_readers(path, 4).await
    }

    /// Opens a store with up to `max_readers` independent snapshots on a WAL file. Zero keeps reads serialized.
    pub async fn open_with_readers(path: &str, max_readers: u32) -> Result<Self, RelayError> {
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
        let mut raw = options.connect().await.map_err(storage)?;
        let wal = if max_readers > 0
            && path != ":memory:"
            && sqlx::query_scalar::<_, String>("PRAGMA journal_mode")
                .fetch_one(&mut raw)
                .await
                .map_err(storage)?
                .eq_ignore_ascii_case("wal")
        {
            let file = sqlx::query("PRAGMA database_list")
                .fetch_one(&mut raw)
                .await
                .map_err(storage)?
                .try_get::<String, _>("file")
                .map_err(storage)?;
            let options = SqliteConnectOptions::new()
                .filename(&file)
                .read_only(true)
                .pragma("query_only", "ON")
                .busy_timeout(std::time::Duration::from_secs(5))
                .pragma("cache_size", "-16384")
                .pragma("mmap_size", "268435456")
                .statement_cache_capacity(512);
            Some(Wal {
                path: PathBuf::from(format!("{file}-wal")),
                readers: SqlitePoolOptions::new()
                    .max_connections(max_readers)
                    .connect_lazy_with(options),
            })
        } else {
            None
        };
        Ok(Self {
            wal,
            shared: Arc::new(Shared {
                snapshots: RwLock::new(()),
                gate: Mutex::new(()),
                conn: Mutex::new(Conn {
                    raw,
                    dirty: false,
                    since_check: 0,
                    check_interval: WAL_CHECK_INTERVAL,
                    checkpoint: None,
                }),
                abandoned: std::sync::Mutex::new(Vec::new()),
            }),
        })
    }

    fn maybe_checkpoint(&self, conn: &mut Conn) {
        let Some(wal) = &self.wal else { return };
        conn.since_check += 1;
        if conn.since_check < conn.check_interval {
            return;
        }
        conn.since_check = 0;
        if conn
            .checkpoint
            .as_ref()
            .is_some_and(|job| !job.is_finished())
        {
            return;
        }
        let shared = self.shared.clone();
        let path = wal.path.clone();
        let interval = std::mem::replace(&mut conn.check_interval, WAL_CHECK_INTERVAL);
        conn.checkpoint = Some(tokio::spawn(async move {
            if !checkpoint(&shared, path).await {
                let mut conn = shared.conn.lock().await;
                conn.since_check = 0;
                conn.check_interval = (interval * 2).min(WAL_MAX_INTERVAL);
            }
        }));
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

    fn snapshot(&self) -> Option<Arc<Mutex<Lease>>> {
        SNAPSHOT
            .try_with(|(key, lease)| (*key == self.key()).then(|| lease.clone()))
            .ok()
            .flatten()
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
            Ok(()) => {
                self.maybe_checkpoint(&mut conn);
                out
            }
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

    /// Closes the reader pool and the writer once no other handle holds it.
    pub async fn close(self) -> Result<(), RelayError> {
        if let Some(wal) = self.wal {
            wal.readers.close().await;
            let job = self.shared.conn.lock().await.checkpoint.take();
            if let Some(job) = job {
                let _ = job.await;
            }
        }
        match Arc::try_unwrap(self.shared) {
            Ok(shared) => shared.conn.into_inner().raw.close().await.map_err(storage),
            Err(_) => Ok(()),
        }
    }
}

#[async_trait]
impl SnapshotReader for SqliteObjStore {
    async fn read_only<'a>(&'a self, work: TxWork<'a>) -> Result<Value, RelayError> {
        if self.snapshot().is_some() {
            return work.await;
        }
        if self.inside() {
            return Err(storage("a snapshot needs its own transaction"));
        }
        let wal = self
            .wal
            .as_ref()
            .ok_or_else(|| storage("no reader capacity"))?;
        let conn = wal.readers.acquire().await.map_err(storage)?;
        let _active = self.shared.snapshots.read().await;
        let mut lease = Lease(Some(conn));
        sqlx::query("BEGIN DEFERRED")
            .execute(lease.conn()?)
            .await
            .map_err(storage)?;
        let lease = Arc::new(Mutex::new(lease));
        let out = SNAPSHOT.scope((self.key(), lease.clone()), work).await;
        let mut end = lease.lock().await;
        if out.is_ok() {
            sqlx::query("COMMIT")
                .execute(end.conn()?)
                .await
                .map_err(storage)?;
        } else if rollback(end.conn()?).await.is_err() {
            return out;
        }
        end.0.take();
        out
    }
}

#[async_trait]
impl ObjSql for SqliteObjStore {
    fn dialect(&self) -> Dialect {
        Dialect::Sqlite
    }

    async fn all(&self, statement: &str, params: &[SqlValue]) -> Result<Vec<Row>, RelayError> {
        if let Some(lease) = self.snapshot() {
            let mut lease = lease.lock().await;
            return rows(
                query(statement, params)
                    .fetch_all(lease.conn()?)
                    .await
                    .map_err(storage)?,
            );
        }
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
        let fetched = query(statement, params)
            .fetch_all(&mut conn.raw)
            .await
            .map_err(storage)?;
        if outside.is_some() {
            // Outside statements may commit implicitly.
            self.maybe_checkpoint(&mut conn);
        }
        rows(fetched)
    }

    async fn transaction<'a>(&'a self, work: TxWork<'a>) -> Result<Value, RelayError> {
        if self.snapshot().is_some() {
            return Err(storage("transaction inside a read-only snapshot"));
        }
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
        if out.is_err() {
            unsettled.rollback(&mut conn).await;
            return out;
        }
        if let Err(e) = sqlx::query("COMMIT").execute(&mut conn.raw).await {
            unsettled.rollback(&mut conn).await;
            return Err(storage(e));
        }
        conn.dirty = false;
        unsettled.0 = None;
        self.maybe_checkpoint(&mut conn);
        out
    }

    async fn read<'a>(&'a self, work: TxWork<'a>) -> Result<Value, RelayError> {
        if self.snapshot().is_some() || self.reading() {
            return work.await;
        }
        if self.inside() {
            return JOINED_READ.scope(self.key(), work).await;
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
            unsettled.rollback(&mut conn).await;
            return out;
        }
        if let Err(e) = settle(&self.shared, &mut conn).await {
            unsettled.rollback(&mut conn).await;
            return Err(e);
        }
        match sqlx::query("COMMIT").execute(&mut conn.raw).await {
            Ok(_) => conn.dirty = false,
            Err(sqlx::Error::Database(e)) if e.message().contains("no transaction is active") => {
                conn.dirty = false;
            }
            Err(e) => {
                unsettled.rollback(&mut conn).await;
                return Err(storage(e));
            }
        }
        unsettled.0 = None;
        out
    }

    fn snapshots(&self) -> bool {
        true
    }

    fn concurrent_reader(&self) -> Option<&dyn SnapshotReader> {
        self.wal.as_ref().map(|_| self as &dyn SnapshotReader)
    }

    fn in_transaction(&self) -> Option<bool> {
        Some(self.snapshot().is_some() || self.inside())
    }

    fn in_write_transaction(&self) -> Option<bool> {
        let joined = JOINED_READ.try_with(|k| *k == self.key()).unwrap_or(false);
        Some(self.inside() && !self.reading() && !joined && self.snapshot().is_none())
    }

    fn supports_sqlite_review_guards(&self) -> bool {
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use scp_core::protocol::ErrorCode;

    #[tokio::test]
    async fn a_failed_rollback_keeps_the_refusal_and_retries_recovery() {
        let store = SqliteObjStore::open(":memory:").await.unwrap();
        store.all("CREATE TABLE t (n INTEGER)", &[]).await.unwrap();
        for write in [true, false] {
            let work: TxWork<'_> = Box::pin(async {
                if write {
                    store.all("INSERT INTO t VALUES (1)", &[]).await?;
                }
                let mut conn = store.shared.conn.lock().await;
                conn.raw
                    .lock_handle()
                    .await
                    .unwrap()
                    .set_progress_handler(1, || false);
                Err(RelayError::new(ErrorCode::InvalidParams, "refused"))
            });
            let result = if write {
                store.transaction(work).await
            } else {
                store.read(work).await
            };
            assert_eq!(
                result.unwrap_err(),
                RelayError::new(ErrorCode::InvalidParams, "refused")
            );
            {
                let mut conn = store.shared.conn.lock().await;
                assert!(conn.dirty);
                conn.raw
                    .lock_handle()
                    .await
                    .unwrap()
                    .remove_progress_handler();
            }
            assert!(store.all("SELECT n FROM t", &[]).await.unwrap().is_empty());
            assert!(!store.shared.conn.lock().await.dirty);
        }
    }

    #[tokio::test]
    async fn busy_checkpoints_back_off_until_the_reader_releases_the_wal() {
        async fn write_until_check(store: &SqliteObjStore, writes: u32) {
            for n in 1..=writes {
                store
                    .all("UPDATE counter SET n = n + 1", &[])
                    .await
                    .unwrap();
                let job = store.shared.conn.lock().await.checkpoint.take();
                assert_eq!(job.is_some(), n == writes, "write {n} of {writes}");
                if let Some(job) = job {
                    job.await.unwrap();
                }
            }
        }

        let path = std::env::temp_dir().join(format!("obj-wal-{}.db", rand::random::<u64>()));
        let store = SqliteObjStore::open(path.to_str().unwrap()).await.unwrap();
        let wal = &store.wal.as_ref().unwrap().path;
        store
            .all("CREATE TABLE counter AS SELECT 0 AS n", &[])
            .await
            .unwrap();
        let mut peer = SqliteConnectOptions::new()
            .filename(&path)
            .read_only(true)
            .connect()
            .await
            .unwrap();
        sqlx::query("BEGIN").execute(&mut peer).await.unwrap();
        let counter = "SELECT n FROM counter";
        assert_eq!(
            sqlx::query_scalar::<_, i64>(counter)
                .fetch_one(&mut peer)
                .await
                .unwrap(),
            0
        );
        store
            .all(
                "CREATE TABLE payload AS SELECT zeroblob(8388608) AS data",
                &[],
            )
            .await
            .unwrap();

        // The two CREATEs count toward the first check. Join each job before counting the next gap.
        let mut total = 0;
        for writes in [14, 32, 64, 128, 256] {
            write_until_check(&store, writes).await;
            total += i64::from(writes);
            assert!(std::fs::metadata(wal).unwrap().len() >= WAL_LIMIT);
        }
        assert_eq!(
            sqlx::query_scalar::<_, i64>(counter)
                .fetch_one(&mut peer)
                .await
                .unwrap(),
            0
        );
        peer.close().await.unwrap();

        write_until_check(&store, 256).await;
        assert_eq!(std::fs::metadata(wal).unwrap().len(), 0);
        write_until_check(&store, 16).await;
        let rows = store.all(counter, &[]).await.unwrap();
        assert_eq!(rows[0].int("n").unwrap(), total + 256 + 16);
        let timeout = store.all("PRAGMA busy_timeout", &[]).await.unwrap();
        assert_eq!(timeout[0].int("timeout").unwrap(), 5000);
        store.close().await.unwrap();
        std::fs::remove_file(path).unwrap();
    }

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
                assert_eq!(s.in_write_transaction(), Some(true));
                s.read(Box::pin(async move {
                    assert_eq!(s.in_transaction(), Some(true));
                    assert_eq!(s.in_write_transaction(), Some(false));
                    s.transaction(Box::pin(async move {
                        assert_eq!(s.in_write_transaction(), Some(false));
                        s.all("INSERT INTO t_rd (n) VALUES (?)", &[SqlValue::Int(2)])
                            .await?;
                        Ok(Value::Null)
                    }))
                    .await
                }))
                .await?;
                assert_eq!(s.in_write_transaction(), Some(true));
                Ok(Value::Null)
            }))
            .await
            .unwrap();
        assert_eq!(store.all("SELECT n FROM t_rd", &[]).await.unwrap().len(), 1);
    }
}
