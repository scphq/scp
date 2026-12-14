use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use async_trait::async_trait;
use sqlx::{
    Column, Connection, Row as _, SqliteConnection, SqlitePool, TransactionManager, TypeInfo,
    ValueRef,
    sqlite::{
        SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions, SqliteRow, SqliteSynchronous,
        SqliteTransactionManager,
    },
};
use tokio::sync::{Mutex, OnceCell, OwnedMutexGuard};

use super::{Engine, Row, SqlValue, Storage, StorageOrigin, StoreError, StoreResult, Writes};

/// the reader pool's size: at most this many pinned reads run at once
const READERS: u32 = 4;

/// how many kept touches one statement writes
const TOUCHES_PER_WRITE: usize = 200;

pub struct SqliteStore {
    path: PathBuf,
    connections: OnceCell<Connections>,
    writes: Writes,
    /// `last_seen` by endpoint id, not yet written
    touches: std::sync::Mutex<HashMap<String, i64>>,
}

struct Connections {
    writer: Arc<Mutex<SqliteConnection>>,
    readers: SqlitePool,
}

fn database(error: impl std::fmt::Display) -> StoreError {
    StoreError::Database(error.to_string())
}

impl SqliteStore {
    pub fn open(path: &Path) -> StoreResult<Self> {
        Ok(Self {
            path: path.to_owned(),
            connections: OnceCell::new(),
            writes: Writes::default(),
            touches: std::sync::Mutex::default(),
        })
    }

    fn touches(&self) -> std::sync::MutexGuard<'_, HashMap<String, i64>> {
        self.touches.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// writes the kept touches on `writer`, which the caller holds outside any transaction; each stays kept until it is written
    async fn write_touches(&self, writer: &mut SqliteConnection) -> StoreResult<()> {
        let touches: Vec<(String, i64)> = self
            .touches()
            .iter()
            .map(|(id, at)| (id.clone(), *at))
            .collect();
        if touches.is_empty() {
            return Ok(());
        }
        let _bump = self.writes.guard();
        for chunk in touches.chunks(TOUCHES_PER_WRITE) {
            let statement = format!(
                "UPDATE endpoints SET last_seen = CASE id {} END WHERE id IN ({})",
                vec!["WHEN ? THEN ?"; chunk.len()].join(" "),
                vec!["?"; chunk.len()].join(",")
            );
            let mut params: Vec<SqlValue> = chunk
                .iter()
                .flat_map(|(id, at)| [SqlValue::Text(id.clone()), SqlValue::Int(*at)])
                .collect();
            params.extend(chunk.iter().map(|(id, _)| SqlValue::Text(id.clone())));
            query(&statement, &params)
                .execute(&mut *writer)
                .await
                .map_err(database)?;
            let mut kept = self.touches();
            for (id, at) in chunk {
                if kept.get(id) == Some(at) {
                    kept.remove(id);
                }
            }
        }
        Ok(())
    }

    /// gives endpoint rows the touches kept for them
    fn overlay(touches: &HashMap<String, i64>, rows: &mut [Row]) {
        if touches.is_empty() {
            return;
        }
        for row in rows {
            let at = match row.get("id") {
                Some(SqlValue::Text(id)) if row.contains_key("last_seen") => {
                    touches.get(id).copied()
                }
                _ => None,
            };
            if let Some(at) = at {
                row.insert("last_seen".to_owned(), SqlValue::Int(at));
            }
        }
    }

    async fn connections(&self) -> StoreResult<&Connections> {
        self.connections
            .get_or_try_init(|| async {
                let mut file = tokio::fs::OpenOptions::new();
                file.write(true).create(true).truncate(false);
                #[cfg(unix)]
                file.mode(0o600);
                file.open(&self.path).await.map_err(database)?;
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    tokio::fs::set_permissions(&self.path, std::fs::Permissions::from_mode(0o600))
                        .await
                        .map_err(database)?;
                }
                let options = SqliteConnectOptions::new()
                    .filename(&self.path)
                    .foreign_keys(false)
                    .busy_timeout(Duration::from_secs(5))
                    .synchronous(SqliteSynchronous::Normal)
                    .pragma("cache_size", "-65536")
                    .pragma("mmap_size", "268435456")
                    .statement_cache_capacity(512);
                let writer = SqliteConnection::connect_with(
                    &options.clone().journal_mode(SqliteJournalMode::Wal),
                )
                .await
                .map_err(database)?;
                let readers = SqlitePoolOptions::new()
                    .max_connections(READERS)
                    .connect_lazy_with(options.read_only(true));
                Ok(Connections {
                    writer: Arc::new(Mutex::new(writer)),
                    readers,
                })
            })
            .await
    }

    pub async fn close(self) -> StoreResult<()> {
        if let Some(connections) = self.connections.into_inner() {
            connections.readers.close().await;
            Arc::try_unwrap(connections.writer)
                .map_err(|_| database("writer is still in use"))?
                .into_inner()
                .close()
                .await
                .map_err(database)?;
        }
        Ok(())
    }
}

fn query<'a>(
    statement: &'a str,
    params: &'a [SqlValue],
) -> sqlx::query::Query<'a, sqlx::Sqlite, sqlx::sqlite::SqliteArguments<'a>> {
    let mut query = sqlx::query(statement);
    for param in params {
        query = match param {
            SqlValue::Null => query.bind(Option::<i64>::None),
            SqlValue::Int(value) => query.bind(*value),
            SqlValue::Real(value) => query.bind(*value),
            SqlValue::Text(value) => query.bind(value),
        };
    }
    query
}

fn rows(rows: Vec<SqliteRow>) -> StoreResult<Vec<Row>> {
    rows.into_iter()
        .map(|row| {
            row.columns()
                .iter()
                .map(|column| {
                    let index = column.ordinal();
                    let raw = row.try_get_raw(index).map_err(database)?;
                    let value = if raw.is_null() {
                        SqlValue::Null
                    } else {
                        match raw.type_info().name() {
                            "INTEGER" => SqlValue::Int(row.try_get(index).map_err(database)?),
                            "REAL" => SqlValue::Real(row.try_get(index).map_err(database)?),
                            "TEXT" => SqlValue::Text(row.try_get(index).map_err(database)?),
                            kind => {
                                return Err(database(format!(
                                    "unsupported SQLite value type {kind} in {}",
                                    column.name()
                                )));
                            }
                        }
                    };
                    Ok((column.name().to_owned(), value))
                })
                .collect()
        })
        .collect()
}

#[async_trait]
impl Storage for SqliteStore {
    fn origin(&self) -> StorageOrigin {
        StorageOrigin::Builtin(Engine::Sqlite)
    }

    async fn all(&self, statement: &str, params: &[SqlValue]) -> StoreResult<Vec<Row>> {
        if let Some(transaction) = super::active(self) {
            return transaction.lock().await.all(statement, params).await;
        }
        let mut writer = self.connections().await?.writer.lock().await;
        if statement.contains("last_seen") {
            self.write_touches(&mut writer).await?;
        }
        let _bump = self.writes.after(statement);
        let mut rows = rows(
            query(statement, params)
                .fetch_all(&mut *writer)
                .await
                .map_err(database)?,
        )?;
        Self::overlay(&self.touches(), &mut rows);
        Ok(rows)
    }

    async fn read(&self, statement: &str, params: &[SqlValue]) -> StoreResult<Vec<Row>> {
        self.flush().await?;
        let connections = self.connections().await?;
        rows(
            query(statement, params)
                .fetch_all(&connections.readers)
                .await
                .map_err(database)?,
        )
    }

    async fn begin(&self) -> StoreResult<Box<dyn super::Transaction>> {
        let mut writer = self.connections().await?.writer.clone().lock_owned().await;
        self.write_touches(&mut writer).await?;
        let mut transaction = SqliteTransaction {
            writer: Mutex::new(writer),
            open: true,
            writes: self.writes.clone(),
        };
        SqliteTransactionManager::begin(
            transaction.writer.get_mut(),
            Some("BEGIN IMMEDIATE".into()),
        )
        .await
        .map_err(database)?;
        Ok(Box::new(transaction))
    }

    async fn pinned(&self) -> StoreResult<Option<Arc<dyn Storage>>> {
        if super::active(self).is_some() {
            return Ok(None);
        }
        self.flush().await?;
        let readers = &self.connections().await?.readers;
        let mut transaction = match readers.try_begin().await.map_err(database)? {
            Some(transaction) => transaction,
            None if readers.size() < READERS => readers.begin().await.map_err(database)?,
            None => return Ok(None),
        };
        query("SELECT COUNT(*) FROM sqlite_master", &[])
            .fetch_all(&mut *transaction)
            .await
            .map_err(database)?;
        Ok(Some(Arc::new(Pinned(Mutex::new(transaction)))))
    }

    fn writes(&self) -> Option<u64> {
        Some(self.writes.now())
    }

    fn rollbacks(&self) -> Option<u64> {
        Some(self.writes.rollbacks())
    }

    async fn touch(&self, id: &str, at: i64) -> StoreResult<bool> {
        if let Some(transaction) = super::active(self) {
            transaction
                .lock()
                .await
                .all(
                    "UPDATE endpoints SET last_seen = ? WHERE id = ?",
                    &[SqlValue::Int(at), SqlValue::Text(id.to_owned())],
                )
                .await?;
            return Ok(false);
        }
        self.touches().insert(id.to_owned(), at);
        Ok(true)
    }

    async fn flush(&self) -> StoreResult<()> {
        if super::active(self).is_some() || self.touches().is_empty() {
            return Ok(());
        }
        let mut writer = self.connections().await?.writer.lock().await;
        self.write_touches(&mut writer).await
    }
}

/// a read transaction on one reader connection: every statement sees the database as it was committed when it began
struct Pinned(Mutex<sqlx::Transaction<'static, sqlx::Sqlite>>);

#[async_trait]
impl Storage for Pinned {
    async fn all(&self, statement: &str, params: &[SqlValue]) -> StoreResult<Vec<Row>> {
        let mut transaction = self.0.lock().await;
        rows(
            query(statement, params)
                .fetch_all(&mut **transaction)
                .await
                .map_err(database)?,
        )
    }

    async fn read(&self, statement: &str, params: &[SqlValue]) -> StoreResult<Vec<Row>> {
        self.all(statement, params).await
    }

    async fn begin(&self) -> StoreResult<Box<dyn super::Transaction>> {
        Err(database("a pinned read does not write"))
    }

    fn writes(&self) -> Option<u64> {
        Some(0)
    }
}

struct SqliteTransaction {
    writer: Mutex<OwnedMutexGuard<SqliteConnection>>,
    open: bool,
    writes: Writes,
}

#[async_trait]
impl super::Transaction for SqliteTransaction {
    async fn all(&self, statement: &str, params: &[SqlValue]) -> StoreResult<Vec<Row>> {
        let mut writer = self.writer.lock().await;
        let _bump = self.writes.after(statement);
        let unsettled = self.writes.unsettled();
        let fetched = query(statement, params)
            .fetch_all(&mut **writer)
            .await
            .map_err(database)?;
        unsettled.settled();
        rows(fetched)
    }

    async fn commit(&mut self) -> StoreResult<()> {
        let _bump = self.writes.guard();
        SqliteTransactionManager::commit(self.writer.get_mut())
            .await
            .map_err(database)?;
        self.open = false;
        Ok(())
    }
}

impl Drop for SqliteTransaction {
    fn drop(&mut self) {
        if self.open {
            SqliteTransactionManager::start_rollback(self.writer.get_mut());
            self.writes.rolled_back();
        }
    }
}
