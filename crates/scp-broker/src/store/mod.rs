//! Persistence boundary. The core speaks SQL through [`Storage`], so a SQLite-dialect backend
//! other than sqlx (for example an embedded Turso build) can plug in without touching the core.

pub mod schema;
pub mod sqlite;
#[cfg(feature = "turso")]
pub mod turso;

use std::cell::Cell;
use std::collections::BTreeMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::task::{Context, Poll};

use async_trait::async_trait;
use tokio::sync::Mutex;

#[derive(Debug, Clone, PartialEq)]
pub enum SqlValue {
    Null,
    Int(i64),
    Real(f64),
    Text(String),
}

pub type Row = BTreeMap<String, SqlValue>;

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("database: {0}")]
    Database(String),
}

pub type StoreResult<T> = Result<T, StoreError>;

/// the storage engine the broker opens `relay.db` with
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Engine {
    #[default]
    Sqlite,
    Turso,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum StorageOrigin {
    Unknown,
    Builtin(Engine),
}

impl std::str::FromStr for Engine {
    type Err = String;

    fn from_str(name: &str) -> Result<Self, Self::Err> {
        match name.trim() {
            "sqlite" => Ok(Self::Sqlite),
            "turso" => Ok(Self::Turso),
            other => Err(format!(
                "unknown store engine {other:?}: expected sqlite or turso"
            )),
        }
    }
}

impl Engine {
    /// `$SCP_STORE`, else `store.engine` in config.json, else sqlite
    pub fn configured(
        env: &BTreeMap<String, String>,
        config_dir: &std::path::Path,
    ) -> Result<Self, String> {
        if let Some(name) = env.get("SCP_STORE").filter(|name| !name.is_empty()) {
            return name.parse();
        }
        let file =
            scp_mcp::identity::read_owned_file(&config_dir.join("config.json").to_string_lossy())
                .ok()
                .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok());
        match file
            .as_ref()
            .and_then(|file| file.get("store"))
            .and_then(|store| store.get("engine"))
        {
            None | Some(serde_json::Value::Null) => Ok(Self::Sqlite),
            Some(serde_json::Value::String(name)) => name.parse(),
            Some(other) => Err(format!("store.engine must be a string, not {other}")),
        }
    }

    pub fn open(self, path: &std::path::Path) -> StoreResult<Arc<dyn Storage>> {
        match self {
            Self::Sqlite => Ok(Arc::new(sqlite::SqliteStore::open(path)?)),
            #[cfg(feature = "turso")]
            Self::Turso => Ok(Arc::new(turso::TursoStore::open(path)?)),
            #[cfg(not(feature = "turso"))]
            Self::Turso => Err(StoreError::Database(
                "this build has no turso store: rebuild with the turso feature".into(),
            )),
        }
    }
}

#[async_trait]
pub trait Storage: Send + Sync {
    fn origin(&self) -> StorageOrigin {
        StorageOrigin::Unknown
    }

    /// runs one statement on the single writer connection and returns its rows
    async fn all(&self, query: &str, params: &[SqlValue]) -> StoreResult<Vec<Row>>;
    /// runs a read-only statement on the WAL read pool
    async fn read(&self, query: &str, params: &[SqlValue]) -> StoreResult<Vec<Row>>;
    /// owns the writer until commit or rollback on drop
    async fn begin(&self) -> StoreResult<Box<dyn Transaction>>;
    /// A membership writer can keep the terminal's touch until presence is needed.
    async fn begin_membership(&self, _terminal: &str) -> StoreResult<Box<dyn Transaction>> {
        self.begin().await
    }
    /// a read-only store over what is committed now, kept as of this call until dropped; `None` when no reader is free, or the
    /// store has no such reads. It never waits for a reader.
    async fn pinned(&self) -> StoreResult<Option<Arc<dyn Storage>>> {
        Ok(None)
    }
    /// a count that moves after every statement on the writer that may change data and after every commit or rollback;
    /// a store that does not keep one answers `None`
    fn writes(&self) -> Option<u64> {
        None
    }
    /// a count that moves after every rollback on the writer, of a transaction or to a savepoint, and after every statement inside a
    /// transaction that failed, which the engine may have rolled back with it; a store that does not keep one answers `None`
    fn rollbacks(&self) -> Option<u64> {
        None
    }
    /// sets endpoint `id`'s `last_seen` to `at`. True when the store keeps it to write later: until then every row it returns
    /// carries it, and it is written before any statement that names `last_seen`, ordinary begin and any pinned read.
    async fn touch(&self, id: &str, at: i64) -> StoreResult<bool> {
        self.all(
            "UPDATE endpoints SET last_seen = ? WHERE id = ?",
            &[SqlValue::Int(at), SqlValue::Text(id.to_owned())],
        )
        .await?;
        Ok(false)
    }
    /// writes the touches the store keeps
    async fn flush(&self) -> StoreResult<()> {
        Ok(())
    }
}

/// The counts behind [`Storage::writes`] and [`Storage::rollbacks`].
#[derive(Clone, Default)]
pub(crate) struct Writes {
    writes: Arc<AtomicU64>,
    rollbacks: Arc<AtomicU64>,
}

impl Writes {
    pub(crate) fn now(&self) -> u64 {
        self.writes.load(Ordering::SeqCst)
    }

    pub(crate) fn rollbacks(&self) -> u64 {
        self.rollbacks.load(Ordering::SeqCst)
    }

    pub(crate) fn bump(&self) {
        self.writes.fetch_add(1, Ordering::SeqCst);
    }

    /// a transaction was rolled back
    pub(crate) fn rolled_back(&self) {
        self.rollbacks.fetch_add(1, Ordering::SeqCst);
        self.bump();
    }

    /// moves the count when dropped, so also when the work it guards fails or is cancelled
    pub(crate) fn guard(&self) -> Bump<'_> {
        Bump {
            writes: self,
            rollback: false,
        }
    }

    /// moves the rollback count when dropped before [`Unsettled::settled`]: a statement inside a transaction that failed or was
    /// cancelled, which the engine may have rolled back with it
    pub(crate) fn unsettled(&self) -> Unsettled<'_> {
        Unsettled(Some(self))
    }

    /// a guard for `statement`, unless it is one plain SELECT; one that may roll back also moves the rollback count
    pub(crate) fn after(&self, statement: &str) -> Option<Bump<'_>> {
        let select = statement
            .trim_start()
            .get(..6)
            .is_some_and(|head| head.eq_ignore_ascii_case("select"));
        (!select || statement.contains(';')).then(|| Bump {
            writes: self,
            rollback: statement
                .as_bytes()
                .windows(8)
                .any(|word| word.eq_ignore_ascii_case(b"rollback")),
        })
    }
}

pub(crate) struct Unsettled<'a>(Option<&'a Writes>);

impl Unsettled<'_> {
    pub(crate) fn settled(mut self) {
        self.0 = None;
    }
}

impl Drop for Unsettled<'_> {
    fn drop(&mut self) {
        if let Some(writes) = self.0 {
            writes.rolled_back();
        }
    }
}

pub(crate) struct Bump<'a> {
    writes: &'a Writes,
    rollback: bool,
}

impl Drop for Bump<'_> {
    fn drop(&mut self) {
        if self.rollback {
            self.writes.rolled_back();
        } else {
            self.writes.bump();
        }
    }
}

#[async_trait]
pub trait Transaction: Send + Sync {
    async fn all(&self, query: &str, params: &[SqlValue]) -> StoreResult<Vec<Row>>;
    async fn flush_touches(&mut self) -> StoreResult<()> {
        Ok(())
    }
    async fn commit(&mut self) -> StoreResult<()>;
}

type ActiveTransaction = Arc<Mutex<OpenTransaction>>;

pub(crate) struct OpenTransaction(Box<dyn Transaction>);

impl OpenTransaction {
    pub(crate) async fn all(&self, query: &str, params: &[SqlValue]) -> StoreResult<Vec<Row>> {
        if poisoned() && SETTLING.try_with(|_| ()).is_err() {
            return Err(StoreError::Database("a savepoint needs rollback".into()));
        }
        self.0.all(query, params).await
    }
}

struct Active {
    owner: usize,
    key: usize,
    transaction: ActiveTransaction,
    owed: Cell<usize>,
}

tokio::task_local! {
    static ACTIVE: Active;
    static SETTLING: ();
}

pub(crate) fn has_active() -> bool {
    ACTIVE.try_with(|_| ()).is_ok()
}

pub(crate) fn active(store: &dyn Storage) -> Option<ActiveTransaction> {
    let key = store as *const dyn Storage as *const () as usize;
    ACTIVE
        .try_with(|tx| (tx.owner == key).then(|| tx.transaction.clone()))
        .ok()
        .flatten()
}

/// A dropped transaction can leave savepoint names behind, even after its allocation is reused.
pub(crate) fn active_key(store: &dyn Storage) -> Option<usize> {
    let owner = store as *const dyn Storage as *const () as usize;
    ACTIVE
        .try_with(|tx| (tx.owner == owner).then_some(tx.key))
        .ok()
        .flatten()
}

pub(crate) fn poison(key: usize) {
    let _ = ACTIVE.try_with(|tx| {
        if tx.key == key {
            tx.owed.set(tx.owed.get() + 1);
        }
    });
}

pub(crate) fn settled(key: usize) {
    ACTIVE.with(|tx| {
        if tx.key == key {
            tx.owed.set(tx.owed.get() - 1);
        }
    });
}

pub(crate) fn poisoned() -> bool {
    ACTIVE.with(|tx| tx.owed.get() != 0)
}

/// Until settlement, a direct broker write would be lost in the abandoned savepoint.
pub(crate) async fn settle_statement(store: &dyn Storage, statement: &str) -> StoreResult<()> {
    SETTLING.scope((), store.all(statement, &[])).await?;
    Ok(())
}

pub(crate) async fn flush_writer_touches(store: &dyn Storage) -> StoreResult<()> {
    let tx = active(store).ok_or_else(|| StoreError::Database("missing writer".into()))?;
    tx.lock().await.0.flush_touches().await
}

async fn prepare<T, E>(
    store: Arc<dyn Storage>,
    terminal: Option<&str>,
    work: impl Future<Output = Result<T, E>>,
) -> Result<(T, ActiveTransaction), E>
where
    E: From<StoreError>,
{
    static NEXT: AtomicUsize = AtomicUsize::new(1);
    let tx = match terminal {
        Some(id) => store.begin_membership(id).await?,
        None => store.begin().await?,
    };
    let transaction = Arc::new(Mutex::new(OpenTransaction(tx)));
    let active = Active {
        owner: Arc::as_ptr(&store) as *const () as usize,
        key: NEXT.fetch_add(1, Ordering::Relaxed),
        transaction: transaction.clone(),
        owed: Cell::new(0),
    };
    let value = ACTIVE
        .scope(active, async {
            let value = work.await?;
            if poisoned() {
                return Err(StoreError::Database(
                    "a nested unit of work was left unsettled: the transaction rolls back".into(),
                )
                .into());
            }
            Ok::<_, E>(value)
        })
        .await?;
    Ok((value, transaction))
}

pub async fn transaction<T, E>(
    store: Arc<dyn Storage>,
    work: impl Future<Output = Result<T, E>>,
) -> Result<T, E>
where
    E: From<StoreError>,
{
    let (value, transaction) = prepare(store, None, work).await?;
    transaction.lock().await.0.commit().await?;
    Ok(value)
}

/// Only the owned commit and its observer outlive a cancelled waiter.
pub(crate) async fn transaction_with_finish<T, E, F>(
    store: Arc<dyn Storage>,
    work: impl Future<Output = Result<T, E>>,
    finish: F,
) -> Result<T, E>
where
    E: From<StoreError>,
    F: FnOnce(&StoreResult<()>) + Send + 'static,
{
    let (value, transaction) = prepare(store, None, work).await?;
    tokio::spawn(commit_with_finish(transaction, finish))
        .await
        .map_err(|error| StoreError::Database(error.to_string()))??;
    Ok(value)
}

async fn commit_with_finish(
    transaction: ActiveTransaction,
    finish: impl FnOnce(&StoreResult<()>),
) -> StoreResult<()> {
    let result = transaction.lock().await.0.commit().await;
    drop(transaction);
    #[cfg(test)]
    if let Ok(gate) = review_completion::ACKNOWLEDGED.try_with(Clone::clone) {
        gate.started.notify_one();
        gate.release.notified().await;
    }
    finish(&result);
    result
}

/// A pending commit owns its SQL acknowledgement and observer even if the caller goes away.
struct PendingCommit {
    work: Option<futures_util::future::BoxFuture<'static, StoreResult<()>>>,
    runtime: tokio::runtime::Handle,
}

impl Future for PendingCommit {
    type Output = StoreResult<()>;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let mut work = self.work.take().expect("commit already finished");
        let result = work.as_mut().poll(cx);
        if result.is_pending() {
            self.work = Some(work);
        }
        result
    }
}

impl Drop for PendingCommit {
    fn drop(&mut self) {
        if let Some(work) = self.work.take() {
            self.runtime.spawn(work);
        }
    }
}

pub(crate) async fn membership_with_finish<T, E>(
    store: Arc<dyn Storage>,
    terminal: &str,
    work: impl Future<Output = Result<(T, bool), E>>,
    finish: impl FnOnce(&StoreResult<()>) + Send + 'static,
) -> Result<T, E>
where
    E: From<StoreError>,
{
    let ((value, inline), transaction) = prepare(store, Some(terminal), work).await?;
    let commit = commit_with_finish(transaction, finish);
    if inline {
        PendingCommit {
            work: Some(Box::pin(commit)),
            runtime: tokio::runtime::Handle::current(),
        }
        .await?;
    } else {
        tokio::spawn(commit)
            .await
            .map_err(|error| StoreError::Database(error.to_string()))??;
    }
    Ok(value)
}

#[cfg(test)]
pub(crate) mod review_completion {
    use super::*;
    use tokio::sync::{Notify, oneshot};

    tokio::task_local! {
        pub(crate) static ACKNOWLEDGED: Gate;
    }

    #[derive(Clone, Default)]
    pub(crate) struct Gate {
        pub(crate) started: Arc<Notify>,
        pub(crate) release: Arc<Notify>,
        pub(crate) fail: bool,
    }

    #[async_trait]
    impl Storage for Gate {
        async fn all(&self, _: &str, _: &[SqlValue]) -> StoreResult<Vec<Row>> {
            unreachable!()
        }

        async fn read(&self, _: &str, _: &[SqlValue]) -> StoreResult<Vec<Row>> {
            unreachable!()
        }

        async fn begin(&self) -> StoreResult<Box<dyn Transaction>> {
            Ok(Box::new(self.clone()))
        }
    }

    #[async_trait]
    impl Transaction for Gate {
        async fn all(&self, _: &str, _: &[SqlValue]) -> StoreResult<Vec<Row>> {
            unreachable!()
        }

        async fn commit(&mut self) -> StoreResult<()> {
            assert!(!has_active());
            self.started.notify_one();
            self.release.notified().await;
            if self.fail {
                return Err(StoreError::Database("commit failed".into()));
            }
            Ok(())
        }
    }

    #[tokio::test]
    async fn dropped_waiter_cannot_suppress_commit_or_publish_failure() {
        for fail in [false, true] {
            let gate = Arc::new(Gate {
                fail,
                ..Gate::default()
            });
            assert!(gate.origin() == StorageOrigin::Unknown);
            let (send, receive) = oneshot::channel();
            let mut value = 0;
            {
                let work = transaction_with_finish(
                    gate.clone(),
                    async {
                        value += 1;
                        Ok::<_, StoreError>(())
                    },
                    move |result| send.send(result.is_ok()).expect("waiter"),
                );
                tokio::pin!(work);
                tokio::select! {
                    _ = gate.started.notified() => {}
                    _ = &mut work => panic!("commit has not been released"),
                }
            }
            assert_eq!(value, 1);
            gate.release.notify_one();
            assert_eq!(receive.await.expect("completion"), !fail);
        }
    }

    #[tokio::test]
    async fn cancelled_inline_commit_resumes_the_pending_acknowledgement() {
        for fail in [false, true] {
            let gate = Arc::new(Gate {
                fail,
                ..Gate::default()
            });
            let (send, receive) = oneshot::channel();
            {
                let work = membership_with_finish(
                    gate.clone(),
                    "terminal",
                    async { Ok::<_, StoreError>(((), true)) },
                    move |result| send.send(result.is_ok()).expect("waiter"),
                );
                tokio::pin!(work);
                tokio::select! {
                    _ = gate.started.notified() => {}
                    _ = &mut work => panic!("commit has not been released"),
                }
            }
            gate.release.notify_one();
            assert_eq!(receive.await.expect("completion"), !fail);
            tokio::select! {
                biased;
                _ = gate.started.notified() => panic!("commit started twice"),
                _ = std::future::ready(()) => {}
            }
        }
    }

    #[tokio::test]
    async fn only_a_settled_writer_hands_off_its_commit() {
        let gate = Arc::new(Gate::default());
        let other = Gate::default();
        let aborted = transaction_with_finish(
            gate.clone(),
            async {
                let key = active_key(&*gate).expect("writer");
                assert!(active_key(&other).is_none());
                poison(key);
                poison(key);
                settled(key);
                Ok::<_, StoreError>(())
            },
            |_| panic!("unsettled work cannot commit"),
        )
        .await;
        assert!(aborted.is_err());
        assert!(!has_active());
        gate.release.notify_one();
        let result = transaction_with_finish(gate, async { Ok::<_, StoreError>(42) }, |result| {
            assert!(result.is_ok())
        })
        .await;
        assert_eq!(result.expect("next writer"), 42);
    }
}
