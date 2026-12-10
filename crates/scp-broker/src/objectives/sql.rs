//! The engine's store: the broker's own, so an engine call inside a broker transaction runs in it, under a savepoint.
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use async_trait::async_trait;
use scp_core::protocol::{ErrorCode, RelayError};
use scp_objectives::engine::sql::{
    Dialect, ObjSql, Row as ObjRow, SqlValue as ObjValue, TxWork, storage,
};
use serde_json::Value;

use super::{Outbox, Shared, locked};
use crate::store::{SqlValue, Storage, StoreError};

pub struct BrokerSql {
    pub(super) store: Arc<dyn Storage>,
    pub(super) outbox: Shared<Outbox>,
    /// the store is a pinned read: every read already sees one snapshot
    pub(super) snapshot: bool,
    /// savepoints whose work was dropped before they settled, with the transaction they are in: rolled back before it goes on,
    /// and it cannot commit until they are
    pub(super) abandoned: Shared<Vec<(String, usize)>>,
}

/// keeps a savepoint's rollback owed until it settled, also when the work holding it is dropped
struct Owed<'a> {
    abandoned: &'a Shared<Vec<(String, usize)>>,
    name: Option<(String, usize)>,
}

impl Drop for Owed<'_> {
    fn drop(&mut self) {
        if let Some((name, key)) = self.name.take() {
            crate::store::poison(key);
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

impl BrokerSql {
    async fn run(&self, statement: &str) -> Result<(), RelayError> {
        self.store.all(statement, &[]).await.map_err(storage)?;
        Ok(())
    }

    /// work inside the broker's open transaction under a savepoint, which takes back what a failed call wrote; without one the work
    /// does not run
    async fn nested<'a>(&'a self, work: TxWork<'a>) -> Result<Value, RelayError> {
        let name = format!("obj_{}", SAVEPOINT.fetch_add(1, Ordering::Relaxed));
        self.settle().await?;
        self.store
            .all(&format!("SAVEPOINT {name}"), &[])
            .await
            .map_err(storage)?;
        let key = crate::store::active_key(self.store.as_ref()).unwrap_or_default();
        let mut owed = Owed {
            abandoned: &self.abandoned,
            name: Some((name.clone(), key)),
        };
        let out = work.await;
        if out.is_err() {
            self.run(&format!("ROLLBACK TO {name}")).await?;
        }
        self.run(&format!("RELEASE {name}")).await?;
        owed.name = None;
        out
    }

    /// rolls back and releases the savepoints whose work was dropped, innermost first
    async fn settle(&self) -> Result<(), RelayError> {
        let current = crate::store::active_key(self.store.as_ref());
        loop {
            let Some((name, key)) = locked(&self.abandoned).last().cloned() else {
                if let Some(current) = current {
                    crate::store::settled(current);
                }
                return Ok(());
            };
            if Some(key) == current {
                self.run(&format!("ROLLBACK TO {name}")).await?;
                self.run(&format!("RELEASE {name}")).await?;
            }
            let mut abandoned = locked(&self.abandoned);
            if abandoned.last().is_some_and(|(n, _)| *n == name) {
                abandoned.pop();
            }
        }
    }
}

#[async_trait]
impl ObjSql for BrokerSql {
    fn dialect(&self) -> Dialect {
        Dialect::Sqlite
    }

    /// a read in one snapshot of the broker's store: inside the broker's open transaction it runs there, otherwise in a
    /// transaction of its own on the writer, so no commit lands between a role check and the data it guards
    async fn read<'a>(&'a self, work: TxWork<'a>) -> Result<Value, RelayError> {
        if self.snapshot || crate::store::active(self.store.as_ref()).is_some() {
            return work.await;
        }
        crate::store::transaction(self.store.clone(), async {
            work.await.map_err(Failed::Work)
        })
        .await
        .map_err(|failed| match failed {
            Failed::Work(error) => error,
            Failed::Store(error) => storage(error),
        })
    }

    async fn all(&self, query: &str, params: &[ObjValue]) -> Result<Vec<ObjRow>, RelayError> {
        if !locked(&self.abandoned).is_empty() {
            self.settle().await?;
        }
        let params: Vec<SqlValue> = params.iter().map(to_store).collect();
        let rows = self.store.all(query, &params).await.map_err(storage)?;
        Ok(rows
            .into_iter()
            .map(|row| ObjRow(row.into_iter().map(|(k, v)| (k, from_store(v))).collect()))
            .collect())
    }

    /// a read of its own is a transaction on the writer, so upkeep a read finds due runs after it, in a transaction of its own
    fn snapshots(&self) -> bool {
        !self.snapshot
    }

    fn in_transaction(&self) -> Option<bool> {
        Some(crate::store::active(self.store.as_ref()).is_some())
    }

    async fn transaction<'a>(&'a self, work: TxWork<'a>) -> Result<Value, RelayError> {
        let marks = self
            .outbox
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .marks();
        let outbox = &self.outbox;
        let work: TxWork<'a> = Box::pin(async move {
            let before = locked(outbox).failed.take();
            let out = work.await;
            let failed = std::mem::replace(&mut locked(outbox).failed, before);
            match failed {
                Some(failed) if out.is_ok() => Err(storage(failed)),
                _ => out,
            }
        });
        let work: TxWork<'a> = match failing() {
            Some(marker) => Box::pin(async move {
                let out = work.await?;
                if out.to_string().contains(marker) {
                    return Err(RelayError::new(
                        ErrorCode::Unavailable,
                        "the host's write failed",
                    ));
                }
                Ok(out)
            }),
            None => work,
        };
        let out = if crate::store::active(self.store.as_ref()).is_some() {
            self.nested(work).await
        } else {
            crate::store::transaction(self.store.clone(), async {
                work.await.map_err(Failed::Work)
            })
            .await
            .map_err(|failed| match failed {
                Failed::Work(error) => error,
                Failed::Store(error) => storage(error),
            })
        };
        if out.is_err() {
            self.outbox
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .rollback(marks);
        }
        out
    }
}
