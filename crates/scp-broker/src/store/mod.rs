//! Persistence boundary. The core speaks SQL through [`Storage`], so a SQLite-dialect backend
//! other than sqlx (for example an embedded Turso build) can plug in without touching the core.

pub mod schema;
pub mod sqlite;
#[cfg(feature = "turso")]
pub mod turso;

use std::collections::BTreeMap;
use std::future::Future;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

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
    /// runs one statement on the single writer connection and returns its rows
    async fn all(&self, query: &str, params: &[SqlValue]) -> StoreResult<Vec<Row>>;
    /// runs a read-only statement on the WAL read pool
    async fn read(&self, query: &str, params: &[SqlValue]) -> StoreResult<Vec<Row>>;
    /// owns the writer until commit or rollback on drop
    async fn begin(&self) -> StoreResult<Box<dyn Transaction>>;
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
    /// carries it, and it is written before any statement that names `last_seen`, any transaction and any pinned read.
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
    async fn commit(&mut self) -> StoreResult<()>;
}

type ActiveTransaction = Arc<Mutex<Box<dyn Transaction>>>;

tokio::task_local! {
    static ACTIVE: (usize, ActiveTransaction);
}

pub(crate) fn active(store: &dyn Storage) -> Option<ActiveTransaction> {
    let key = store as *const dyn Storage as *const () as usize;
    ACTIVE
        .try_with(|(owner, transaction)| (*owner == key).then(|| transaction.clone()))
        .ok()
        .flatten()
}

/// transactions a nested unit of work left unsettled (a savepoint whose rollback it still owes): they never commit
static POISONED: std::sync::Mutex<Vec<usize>> = std::sync::Mutex::new(Vec::new());

/// the identity of the store's open transaction on this task
pub(crate) fn active_key(store: &dyn Storage) -> Option<usize> {
    active(store).map(|transaction| Arc::as_ptr(&transaction) as *const () as usize)
}

/// marks the open transaction as owing a rollback: it fails instead of committing until [`settled`] clears it
pub(crate) fn poison(key: usize) {
    let mut poisoned = POISONED.lock().unwrap_or_else(|e| e.into_inner());
    if !poisoned.contains(&key) {
        poisoned.push(key);
    }
}

/// the open transaction owes nothing any more
pub(crate) fn settled(key: usize) {
    POISONED
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .retain(|k| *k != key);
}

pub async fn transaction<T, E>(
    store: Arc<dyn Storage>,
    work: impl Future<Output = Result<T, E>>,
) -> Result<T, E>
where
    E: From<StoreError>,
{
    let key = Arc::as_ptr(&store) as *const () as usize;
    let transaction = Arc::new(Mutex::new(store.begin().await?));
    ACTIVE
        .scope((key, transaction.clone()), async {
            let out = work.await;
            let key = Arc::as_ptr(&transaction) as *const () as usize;
            let owes = POISONED
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .contains(&key);
            settled(key);
            let value = out?;
            if owes {
                return Err(StoreError::Database(
                    "a nested unit of work was left unsettled: the transaction rolls back".into(),
                )
                .into());
            }
            transaction.lock().await.commit().await?;
            Ok(value)
        })
        .await
}
