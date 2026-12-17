//! The engine's store: the broker's own, so an engine call inside a broker transaction runs in it, under a savepoint.
use std::future::Future;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use async_trait::async_trait;
use scp_core::protocol::{ErrorCode, RelayError};
use scp_objectives::engine::sql::{
    Dialect, ObjSql, Row as ObjRow, SqlValue as ObjValue, TxWork, storage,
};
use serde_json::Value;

use super::{Outbox, ReviewDriver, Shared, Writer, locked, unavailable, writer};
use crate::store::{self, SqlValue, Storage, StoreError, StoreResult};

pub(super) type Abandoned = Shared<Vec<(u64, usize)>>;

tokio::task_local! {
    static READS: Vec<usize>;
    static ENGINE_WRITER: (usize, Shared<Outbox>);
}

fn store_id(store: &dyn Storage) -> usize {
    store as *const dyn Storage as *const () as usize
}

pub(super) fn reading(store: &dyn Storage) -> bool {
    READS
        .try_with(|reads| reads.contains(&store_id(store)))
        .unwrap_or(false)
}

pub(super) fn engine_writer(key: usize, outbox: &Shared<Outbox>) -> bool {
    ENGINE_WRITER
        .try_with(|(active, queue)| key == *active && Arc::ptr_eq(outbox, queue))
        .unwrap_or(false)
}

pub struct BrokerSql {
    pub(super) store: Arc<dyn Storage>,
    pub(super) outbox: Shared<Outbox>,
    /// the store is a pinned read: every read already sees one snapshot
    pub(super) snapshot: bool,
    /// savepoints whose work was dropped before they settled, with the transaction they are in: rolled back before it goes on,
    /// and it cannot commit until they are
    pub(super) abandoned: Abandoned,
}

/// keeps a savepoint's rollback owed until it settled, also when the work holding it is dropped
struct Owed<'a> {
    abandoned: &'a Abandoned,
    name: Option<(u64, usize)>,
}

impl Drop for Owed<'_> {
    fn drop(&mut self) {
        if let Some((name, key)) = self.name.take() {
            store::poison(key);
            locked(self.abandoned).push((name, key));
        }
    }
}

static SAVEPOINT: AtomicU64 = AtomicU64::new(0);

/// `SCP_TEST_HOST_WRITE_FAILS`: a test's marker; the broker's own write fails after the engine's work for any change whose result
/// holds it, so the change rolls back as a failed host write would
fn failing() -> Option<&'static str> {
    static MARKER: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
    MARKER
        .get_or_init(|| super::test_hook("SCP_TEST_HOST_WRITE_FAILS"))
        .as_deref()
}

fn to_store(value: &ObjValue) -> SqlValue {
    match value {
        ObjValue::Null => SqlValue::Null,
        ObjValue::Int(v) => SqlValue::Int(*v),
        ObjValue::Real(v) => SqlValue::Real(*v),
        ObjValue::Text(v) => SqlValue::Text(v.clone()),
    }
}

fn from_store(value: SqlValue) -> ObjValue {
    match value {
        SqlValue::Null => ObjValue::Null,
        SqlValue::Int(v) => ObjValue::Int(v),
        SqlValue::Real(v) => ObjValue::Real(v),
        SqlValue::Text(v) => ObjValue::Text(v),
    }
}

enum Failed {
    Work(RelayError),
    Store(StoreError),
}

impl From<StoreError> for Failed {
    fn from(error: StoreError) -> Self {
        Self::Store(error)
    }
}

impl From<Failed> for RelayError {
    fn from(error: Failed) -> Self {
        match error {
            Failed::Work(error) => error,
            Failed::Store(error) => storage(error),
        }
    }
}

pub(super) struct Scope {
    outbox: Shared<Outbox>,
    abandoned: Abandoned,
    writer: Option<Arc<Writer>>,
}

impl Scope {
    pub(super) fn directory(writer: Arc<Writer>) -> Self {
        Self {
            outbox: writer.batch.outbox.clone(),
            abandoned: writer.batch.abandoned.clone(),
            writer: Some(writer),
        }
    }

    /// The highest savepoint number is innermost, regardless of future drop order.
    async fn settle(&self, store: &dyn Storage, key: usize) -> StoreResult<()> {
        loop {
            let next = {
                let mut owed = locked(&self.abandoned);
                owed.retain(|(_, tx)| *tx == key);
                owed.iter().max().copied()
            };
            let Some((id, _)) = next else {
                return Ok(());
            };
            store::settle_statement(store, &format!("ROLLBACK TO obj_{id}")).await?;
            store::settle_statement(store, &format!("RELEASE obj_{id}")).await?;
            locked(&self.abandoned).retain(|(n, _)| *n != id);
            store::settled(key);
        }
    }

    pub(super) async fn savepoint<T, E>(
        &self,
        store: &dyn Storage,
        work: impl Future<Output = Result<T, E>>,
    ) -> Result<T, E>
    where
        E: From<StoreError>,
    {
        let key = store::active_key(store)
            .ok_or_else(|| StoreError::Database("missing transaction".into()))?;
        self.settle(store, key).await?;
        let id = SAVEPOINT.fetch_add(1, Ordering::Relaxed);
        let mut owed = Owed {
            abandoned: &self.abandoned,
            name: Some((id, key)),
        };
        if let Err(error) = store.all(&format!("SAVEPOINT obj_{id}"), &[]).await {
            owed.name = None;
            return Err(error.into());
        }
        let mut checkpoint = Checkpoint::new(self);
        let out = checkpoint.check(work.await);
        self.settle(store, key).await?;
        if out.is_err() {
            store.all(&format!("ROLLBACK TO obj_{id}"), &[]).await?;
        }
        store.all(&format!("RELEASE obj_{id}"), &[]).await?;
        owed.name = None;
        checkpoint.keep = out.is_ok();
        out
    }
}

/// Restores the previous host failure and both kinds of staged effects, including on cancellation.
struct Checkpoint<'a> {
    scope: &'a Scope,
    marks: [usize; 3],
    failed: Option<String>,
    jobs: bool,
    staged: Option<(usize, u64)>,
    keep: bool,
}

impl<'a> Checkpoint<'a> {
    fn new(scope: &'a Scope) -> Self {
        let staged = scope.writer.as_ref().map(|writer| {
            let changes = locked(&writer.batch.changes);
            (changes.effects.len(), changes.revision)
        });
        let mut queue = locked(&scope.outbox);
        Self {
            scope,
            marks: queue.marks(),
            failed: queue.failed.take(),
            jobs: queue.jobs,
            staged,
            keep: false,
        }
    }

    fn check<T, E: From<StoreError>>(&self, out: Result<T, E>) -> Result<T, E> {
        let value = out?;
        if let Some(error) = locked(&self.scope.outbox).failed.take() {
            return Err(StoreError::Database(error).into());
        }
        Ok(value)
    }
}

impl Drop for Checkpoint<'_> {
    fn drop(&mut self) {
        let mut queue = locked(&self.scope.outbox);
        queue.failed = self.failed.take();
        if self.keep {
            return;
        }
        queue.rollback(self.marks);
        queue.jobs = self.jobs;
        drop(queue);
        if let (Some(writer), Some((len, revision))) = (&self.scope.writer, self.staged) {
            let mut changes = locked(&writer.batch.changes);
            changes.effects.truncate(len);
            changes.revision = revision;
            writer.tx.cache_epoch.fetch_add(1, Ordering::SeqCst);
        }
    }
}

impl BrokerSql {
    pub(super) fn driver(&self) -> ReviewDriver {
        ReviewDriver {
            origin: self.store.origin(),
            snapshot: self.snapshot,
        }
    }

    pub(super) fn scope(&self) -> Result<Scope, RelayError> {
        if let Some(writer) = writer() {
            if !Arc::ptr_eq(&writer.tx.outbox, &self.outbox)
                || store::active_key(self.store.as_ref()) != Some(writer.key)
            {
                return Err(unavailable());
            }
            return Ok(Scope::directory(writer));
        }
        Ok(Scope {
            outbox: self.outbox.clone(),
            abandoned: self.abandoned.clone(),
            writer: None,
        })
    }

    async fn write<'a>(&'a self, work: TxWork<'a>) -> Result<Value, Failed> {
        let key =
            store::active_key(self.store.as_ref()).ok_or_else(|| Failed::Work(unavailable()))?;
        let out = ENGINE_WRITER
            .scope((key, self.outbox.clone()), work)
            .await
            .map_err(Failed::Work)?;
        if let Some(marker) = failing()
            && out.to_string().contains(marker)
        {
            return Err(Failed::Work(RelayError::new(
                ErrorCode::Unavailable,
                "the host's write failed",
            )));
        }
        Ok(out)
    }
}

#[async_trait]
impl ObjSql for BrokerSql {
    fn dialect(&self) -> Dialect {
        Dialect::Sqlite
    }

    fn supports_sqlite_review_guards(&self) -> bool {
        self.driver().can_guard()
    }

    fn snapshots(&self) -> bool {
        !self.snapshot
    }

    fn in_transaction(&self) -> Option<bool> {
        Some(store::active_key(self.store.as_ref()).is_some())
    }

    fn in_write_transaction(&self) -> Option<bool> {
        Some(self.in_transaction() == Some(true) && !self.snapshot && !reading(self.store.as_ref()))
    }

    async fn read<'a>(&'a self, work: TxWork<'a>) -> Result<Value, RelayError> {
        let mut reads = READS.try_with(Clone::clone).unwrap_or_default();
        reads.push(store_id(self.store.as_ref()));
        READS
            .scope(reads, async {
                if self.snapshot || self.in_transaction() == Some(true) {
                    return work.await;
                }
                store::transaction(self.store.clone(), async {
                    work.await.map_err(Failed::Work)
                })
                .await
                .map_err(Into::into)
            })
            .await
    }

    async fn all(&self, query: &str, params: &[ObjValue]) -> Result<Vec<ObjRow>, RelayError> {
        #[cfg(test)]
        if query.starts_with("SELECT 1 FROM obj_reviews ")
            && let Some(writer) = writer()
        {
            writer.tx.directory.probes.fetch_add(1, Ordering::Relaxed);
        }
        if let Some(key) = store::active_key(self.store.as_ref())
            && store::poisoned()
        {
            self.scope()?
                .settle(self.store.as_ref(), key)
                .await
                .map_err(storage)?;
        }
        let params: Vec<SqlValue> = params.iter().map(to_store).collect();
        let rows = self.store.all(query, &params).await.map_err(storage)?;
        Ok(rows
            .into_iter()
            .map(|row| ObjRow(row.into_iter().map(|(k, v)| (k, from_store(v))).collect()))
            .collect())
    }

    async fn transaction<'a>(&'a self, work: TxWork<'a>) -> Result<Value, RelayError> {
        if self.snapshot {
            return Err(unavailable());
        }
        let scope = self.scope()?;
        if self.in_transaction() == Some(true) {
            return scope
                .savepoint(self.store.as_ref(), self.write(work))
                .await
                .map_err(Into::into);
        }
        let mut checkpoint = Checkpoint::new(&scope);
        let out = store::transaction(self.store.clone(), async {
            let value = checkpoint.check(self.write(work).await)?;
            // During commit, dispatch can still verify a delivery by its unique message id.
            checkpoint.keep = !store::poisoned();
            Ok::<_, Failed>(value)
        })
        .await;
        checkpoint.keep = out.is_ok();
        out.map_err(Into::into)
    }
}

#[cfg(test)]
mod review_sql {
    use super::*;
    use crate::store::{Engine, StorageOrigin};

    fn adapter(store: Arc<dyn Storage>, snapshot: bool) -> BrokerSql {
        BrokerSql {
            store,
            snapshot,
            outbox: Arc::default(),
            abandoned: Arc::default(),
        }
    }

    fn sqlite() -> BrokerSql {
        let path =
            std::env::temp_dir().join(format!("scp-writer-{:032x}.db", rand::random::<u128>()));
        adapter(Engine::Sqlite.open(&path).expect("sqlite"), false)
    }

    #[tokio::test]
    async fn only_the_opened_sqlite_writer_can_guard() {
        let sql = sqlite();
        assert!(sql.store.origin() == StorageOrigin::Builtin(Engine::Sqlite));
        assert!(sql.supports_sqlite_review_guards());
        assert_eq!(sql.driver().local(), !cfg!(feature = "turso"));
        assert!(sql.snapshots());
        for origin in [
            StorageOrigin::Unknown,
            StorageOrigin::Builtin(Engine::Turso),
        ] {
            let driver = ReviewDriver {
                origin,
                snapshot: false,
            };
            assert!(!driver.can_guard());
            assert!(!driver.local());
        }
        let pinned = sql.store.pinned().await.expect("pin").expect("reader");
        assert!(pinned.origin() == StorageOrigin::Unknown);
        let reader = adapter(pinned, true);
        assert!(!reader.supports_sqlite_review_guards());
        assert!(!reader.snapshots());
        reader
            .read(Box::pin(async {
                assert!(reading(reader.store.as_ref()));
                assert_eq!(reader.in_write_transaction(), Some(false));
                Ok(Value::Null)
            }))
            .await
            .expect("pinned read");
        assert!(!reading(reader.store.as_ref()));
    }

    #[cfg(feature = "turso")]
    #[test]
    fn turso_does_not_inherit_the_dialects_guard_support() {
        let path =
            std::env::temp_dir().join(format!("scp-turso-{:032x}.db", rand::random::<u128>()));
        let sql = adapter(Engine::Turso.open(&path).expect("turso"), false);
        assert_eq!(sql.dialect(), Dialect::Sqlite);
        assert!(!sql.supports_sqlite_review_guards());
        assert!(!sql.driver().local());
    }

    #[tokio::test]
    async fn reads_never_prove_writes_even_when_nested_in_a_broker_writer() {
        let sql = sqlite();
        let other = sqlite();
        let same = adapter(sql.store.clone(), false);
        let snapshot = adapter(sql.store.clone(), true);
        assert_eq!(sql.in_transaction(), Some(false));
        sql.read(Box::pin(async {
            assert_eq!(sql.in_transaction(), Some(true));
            assert_eq!(same.in_write_transaction(), Some(false));
            assert_eq!(other.in_transaction(), Some(false));
            other
                .transaction(Box::pin(async {
                    assert_eq!(other.in_write_transaction(), Some(true));
                    assert_eq!(sql.in_write_transaction(), Some(false));
                    Ok(Value::Null)
                }))
                .await?;
            assert_eq!(sql.in_write_transaction(), Some(false));
            Ok(Value::Null)
        }))
        .await
        .expect("writer-backed snapshot");
        assert_eq!(sql.in_transaction(), Some(false));

        store::transaction(sql.store.clone(), async {
            assert_eq!(sql.in_write_transaction(), Some(true));
            assert_eq!(snapshot.in_transaction(), Some(true));
            assert_eq!(snapshot.in_write_transaction(), Some(false));
            assert!(!snapshot.supports_sqlite_review_guards());
            assert_eq!(other.in_write_transaction(), Some(false));
            sql.read(Box::pin(async {
                assert_eq!(sql.in_transaction(), Some(true));
                assert_eq!(same.in_write_transaction(), Some(false));
                same.read(Box::pin(async {
                    assert_eq!(sql.in_write_transaction(), Some(false));
                    Ok(Value::Null)
                }))
                .await?;
                sql.transaction(Box::pin(async {
                    assert_eq!(sql.in_write_transaction(), Some(false));
                    Ok(Value::Null)
                }))
                .await?;
                assert_eq!(same.in_write_transaction(), Some(false));
                Ok(Value::Null)
            }))
            .await
            .expect("joined read");
            assert_eq!(sql.in_write_transaction(), Some(true));
            {
                let read = sql.read(Box::pin(async {
                    assert_eq!(sql.in_write_transaction(), Some(false));
                    std::future::pending().await
                }));
                tokio::pin!(read);
                assert!(futures_util::poll!(&mut read).is_pending());
            }
            assert_eq!(same.in_write_transaction(), Some(true));
            Ok::<_, StoreError>(())
        })
        .await
        .expect("writer");
        assert_eq!(sql.in_write_transaction(), Some(false));
    }

    #[tokio::test]
    async fn dropping_nested_work_restores_the_parent_failure_and_rolls_back_inside_out() {
        let sql = sqlite();
        sql.all("CREATE TABLE t (v INTEGER)", &[])
            .await
            .expect("table");
        store::transaction(sql.store.clone(), async {
            locked(&sql.outbox).failed = Some("parent".into());
            let started = tokio::sync::Notify::new();
            {
                let nested = sql.transaction(Box::pin(async {
                    sql.all("INSERT INTO t VALUES (1)", &[]).await?;
                    sql.transaction(Box::pin(async {
                        sql.all("INSERT INTO t VALUES (2)", &[]).await?;
                        locked(&sql.outbox).failed = Some("child".into());
                        started.notify_one();
                        std::future::pending().await
                    }))
                    .await
                }));
                tokio::pin!(nested);
                tokio::select! {
                    _ = started.notified() => {}
                    _ = &mut nested => panic!("nested work should be pending"),
                }
            }
            assert!(store::poisoned());
            assert!(
                sql.store
                    .all("INSERT INTO t VALUES (3)", &[])
                    .await
                    .is_err()
            );
            assert_eq!(locked(&sql.outbox).failed.as_deref(), Some("parent"));
            let rows = sql.all("SELECT v FROM t", &[]).await.expect("settle");
            assert!(rows.is_empty());
            assert!(!store::poisoned());
            Ok::<_, StoreError>(())
        })
        .await
        .expect("settled writer");
    }

    #[tokio::test]
    async fn a_missing_savepoint_never_counts_as_settled() {
        let sql = sqlite();
        sql.all("CREATE TABLE t (v INTEGER)", &[])
            .await
            .expect("table");
        let result = store::transaction(sql.store.clone(), async {
            sql.store.all("INSERT INTO t VALUES (1)", &[]).await?;
            let key = store::active_key(sql.store.as_ref()).expect("writer");
            drop(Owed {
                abandoned: &sql.abandoned,
                name: Some((u64::MAX, key)),
            });
            assert!(sql.all("SELECT v FROM t", &[]).await.is_err());
            assert!(store::poisoned());
            Ok::<_, StoreError>(())
        })
        .await;
        assert!(result.is_err());
        let rows = sql.all("SELECT v FROM t", &[]).await.expect("rows");
        assert!(rows.is_empty());
    }
}
