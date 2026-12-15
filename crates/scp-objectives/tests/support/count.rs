//! Statement counter shared by the batch guard and obj_scale.
use async_trait::async_trait;
use scp_core::protocol::RelayError;
use scp_objectives::engine::sql::{Dialect, ObjSql, Row, SnapshotReader, SqlValue, TxWork};
use serde_json::Value;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
#[cfg(test)]
use std::{
    collections::BTreeMap,
    sync::{Mutex, atomic::AtomicBool},
};

pub struct Counting {
    inner: Arc<dyn ObjSql>,
    calls: AtomicUsize,
    #[cfg(test)]
    pub signed: Mutex<BTreeMap<String, usize>>,
    #[cfg(test)]
    pub fail_group: AtomicBool,
    #[cfg(test)]
    pub fail_statement: Mutex<Option<(&'static str, usize)>>,
}

impl Counting {
    pub fn new(inner: Arc<dyn ObjSql>) -> Self {
        Self {
            inner,
            calls: AtomicUsize::new(0),
            #[cfg(test)]
            signed: Mutex::default(),
            #[cfg(test)]
            fail_group: AtomicBool::new(false),
            #[cfg(test)]
            fail_statement: Mutex::default(),
        }
    }

    /// The number of statements since the last sample, excluding store transaction control.
    pub fn take(&self) -> usize {
        self.calls.swap(0, Ordering::Relaxed)
    }

    #[cfg(test)]
    fn should_fail(&self, query: &str) -> bool {
        let mut failure = self.fail_statement.lock().unwrap();
        if let Some((statement, remaining)) = failure.as_mut()
            && query == *statement
        {
            *remaining -= 1;
            if *remaining == 0 {
                *failure = None;
                return true;
            }
        }
        false
    }
}

#[async_trait]
impl ObjSql for Counting {
    fn dialect(&self) -> Dialect {
        self.inner.dialect()
    }

    async fn all(&self, query: &str, params: &[SqlValue]) -> Result<Vec<Row>, RelayError> {
        self.calls.fetch_add(1, Ordering::Relaxed);
        #[cfg(test)]
        {
            let statement = match self.dialect() {
                Dialect::Postgres => scp_objectives::store::postgres::rewrite(query),
                Dialect::Sqlite => query.to_owned(),
            };
            let kinds: String = params
                .iter()
                .map(|p| match p {
                    SqlValue::Null => 'n',
                    SqlValue::Int(_) => 'i',
                    SqlValue::Real(_) => 'r',
                    SqlValue::Text(_) => 't',
                })
                .collect();
            let key = if kinds.is_empty() {
                statement
            } else {
                format!("/*{kinds}*/ {statement}")
            };
            *self.signed.lock().unwrap().entry(key).or_default() += 1;
            if self.should_fail(query) {
                // A real SQL error leaves PostgreSQL's transaction aborted.
                return self
                    .inner
                    .all("SELECT * FROM obj_missing_for_test", &[])
                    .await;
            }
        }
        self.inner.all(query, params).await
    }

    async fn transaction<'a>(&'a self, work: TxWork<'a>) -> Result<Value, RelayError> {
        #[cfg(test)]
        if self.inner.in_transaction() == Some(true)
            && self.fail_group.swap(false, Ordering::Relaxed)
        {
            return self
                .inner
                .transaction(Box::pin(async move {
                    work.await?;
                    Err(RelayError::new(
                        scp_core::protocol::ErrorCode::Unavailable,
                        "group failed",
                    ))
                }))
                .await;
        }
        self.inner.transaction(work).await
    }

    async fn read<'a>(&'a self, work: TxWork<'a>) -> Result<Value, RelayError> {
        self.inner.read(work).await
    }

    fn snapshots(&self) -> bool {
        self.inner.snapshots()
    }

    fn concurrent_reader(&self) -> Option<&dyn SnapshotReader> {
        self.inner.concurrent_reader()
    }

    fn in_transaction(&self) -> Option<bool> {
        self.inner.in_transaction()
    }

    fn in_write_transaction(&self) -> Option<bool> {
        self.inner.in_write_transaction()
    }

    fn supports_sqlite_review_guards(&self) -> bool {
        self.inner.supports_sqlite_review_guards()
    }
}
