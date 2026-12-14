//! The storage boundary of the engine. The engine speaks SQLite-dialect SQL with `?` placeholders through [`ObjSql`], the way the
//! TS engine does through `sql.all`. A PostgreSQL store rewrites the dialect; the few statements no rewrite can carry branch on
//! [`Dialect`] in the engine.
use async_trait::async_trait;
use futures_util::future::BoxFuture;
use scp_core::protocol::{ErrorCode, RelayError};
use serde_json::Value;
use std::collections::BTreeMap;

#[derive(Clone, Debug, PartialEq)]
pub enum SqlValue {
    Null,
    Int(i64),
    Real(f64),
    Text(String),
}

impl From<&str> for SqlValue {
    fn from(v: &str) -> Self {
        Self::Text(v.to_owned())
    }
}
impl From<String> for SqlValue {
    fn from(v: String) -> Self {
        Self::Text(v)
    }
}
impl From<&String> for SqlValue {
    fn from(v: &String) -> Self {
        Self::Text(v.clone())
    }
}
impl From<i64> for SqlValue {
    fn from(v: i64) -> Self {
        Self::Int(v)
    }
}
impl From<f64> for SqlValue {
    fn from(v: f64) -> Self {
        Self::Real(v)
    }
}
impl From<bool> for SqlValue {
    fn from(v: bool) -> Self {
        Self::Int(v as i64)
    }
}
impl<T: Into<SqlValue>> From<Option<T>> for SqlValue {
    fn from(v: Option<T>) -> Self {
        v.map_or(Self::Null, Into::into)
    }
}
impl From<&Option<String>> for SqlValue {
    fn from(v: &Option<String>) -> Self {
        v.as_deref().map_or(Self::Null, Self::from)
    }
}

impl SqlValue {
    /// A JSON array of strings, as `json_each(?)` reads it.
    pub fn json_list<S: AsRef<str>>(items: &[S]) -> Self {
        Self::Text(
            Value::Array(items.iter().map(|s| Value::from(s.as_ref())).collect()).to_string(),
        )
    }

    pub fn is_null(&self) -> bool {
        matches!(self, Self::Null)
    }

    /// The value as JSON: a number, a string or null.
    pub fn to_json(&self) -> Value {
        match self {
            Self::Null => Value::Null,
            Self::Int(i) => Value::from(*i),
            Self::Real(f) => serde_json::Number::from_f64(*f).map_or(Value::Null, Value::Number),
            Self::Text(s) => Value::from(s.as_str()),
        }
    }
}

/// An array of [`SqlValue`]s from anything that converts; pass it as `&sql_args![...]`.
#[macro_export]
macro_rules! sql_args {
    ($($v:expr),* $(,)?) => { [$($crate::engine::sql::SqlValue::from($v)),*] };
}

/// One result row by column name.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Row(pub BTreeMap<String, SqlValue>);

fn missing(column: &str) -> RelayError {
    storage(format!("column {column} is missing or has the wrong type"))
}

impl Row {
    pub fn get(&self, column: &str) -> &SqlValue {
        self.0.get(column).unwrap_or(&SqlValue::Null)
    }

    pub fn str(&self, column: &str) -> Result<String, RelayError> {
        self.opt_str(column)?.ok_or_else(|| missing(column))
    }

    pub fn opt_str(&self, column: &str) -> Result<Option<String>, RelayError> {
        match self.get(column) {
            SqlValue::Null => Ok(None),
            SqlValue::Text(s) => Ok(Some(s.clone())),
            SqlValue::Int(i) => Ok(Some(i.to_string())),
            SqlValue::Real(_) => Err(missing(column)),
        }
    }

    pub fn int(&self, column: &str) -> Result<i64, RelayError> {
        self.opt_int(column)?.ok_or_else(|| missing(column))
    }

    pub fn opt_int(&self, column: &str) -> Result<Option<i64>, RelayError> {
        match self.get(column) {
            SqlValue::Null => Ok(None),
            SqlValue::Int(i) => Ok(Some(*i)),
            SqlValue::Real(f) if f.fract() == 0.0 => Ok(Some(*f as i64)),
            _ => Err(missing(column)),
        }
    }

    pub fn num(&self, column: &str) -> Result<f64, RelayError> {
        self.opt_num(column)?.ok_or_else(|| missing(column))
    }

    pub fn opt_num(&self, column: &str) -> Result<Option<f64>, RelayError> {
        match self.get(column) {
            SqlValue::Null => Ok(None),
            SqlValue::Int(i) => Ok(Some(*i as f64)),
            SqlValue::Real(f) => Ok(Some(*f)),
            SqlValue::Text(_) => Err(missing(column)),
        }
    }

    /// The row as a JSON object, numbers kept as the store returned them.
    pub fn to_json(&self) -> Value {
        Value::Object(
            self.0
                .iter()
                .map(|(k, v)| (k.clone(), v.to_json()))
                .collect(),
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Dialect {
    Sqlite,
    Postgres,
}

const STORAGE: &str = "the objectives store failed";

/// A storage failure: callers see `unavailable`, never the backend's text.
pub fn storage(detail: impl std::fmt::Display) -> RelayError {
    tracing::warn!("objectives storage: {detail}");
    RelayError::new(ErrorCode::Unavailable, STORAGE).with_retry(1)
}

/// Whether an error is a storage failure rather than a refusal, which a lookup that tolerates refusals must still pass on.
pub fn is_storage(e: &RelayError) -> bool {
    e.code == ErrorCode::Unavailable
        && (e.message == STORAGE
            || e.message.strip_prefix("op ").is_some_and(|rest| {
                rest.split_once(": ")
                    .is_some_and(|(n, m)| m == STORAGE && n.bytes().all(|b| b.is_ascii_digit()))
            }))
}

pub type TxWork<'a> = BoxFuture<'a, Result<Value, RelayError>>;

/// One committed snapshot for the whole future, isolated from other readers and the writer. Route statements and
/// nested reads by task and store, refuse transactions and writes, and release the lease even if the future is dropped.
#[async_trait]
pub trait SnapshotReader: Send + Sync {
    async fn read_only<'a>(&'a self, work: TxWork<'a>) -> Result<Value, RelayError>;
}

/// What the engine needs from a store: one statement at a time, and a transaction around a unit of work. Inside
/// [`ObjSql::transaction`], every [`ObjSql::all`] made by the work runs in that transaction; an `Err` from the work rolls it back.
/// A `transaction` inside another is a savepoint: an `Err` from its work rolls back that work alone, and the outer
/// transaction goes on. The engine runs one unit at a time on a store unless the store offers a
/// [concurrent reader](ObjSql::concurrent_reader) and the host opts in.
#[async_trait]
pub trait ObjSql: Send + Sync {
    fn dialect(&self) -> Dialect;
    async fn all(&self, query: &str, params: &[SqlValue]) -> Result<Vec<Row>, RelayError>;
    async fn transaction<'a>(&'a self, work: TxWork<'a>) -> Result<Value, RelayError>;

    /// Runs a read: a store shared by several engines reads in one snapshot, so a role check and the data it guards see
    /// the same commits. A `transaction` inside it commits in a transaction of its own, whatever the read then returns.
    /// PostgreSQL runs it on a second connection beside the snapshot; one SQLite connection ends the read's transaction
    /// for it and reads on in a new one, which sees the write.
    async fn read<'a>(&'a self, work: TxWork<'a>) -> Result<Value, RelayError> {
        work.await
    }

    /// Whether [`ObjSql::read`] reads in a snapshot, so a read that wrote in a transaction of its own reads again.
    fn snapshots(&self) -> bool {
        false
    }

    /// Available only on snapshot stores. Wrappers may forward the reader if their own lookups can overlap.
    /// The work still issues statements through the wrapper's [`ObjSql::all`].
    fn concurrent_reader(&self) -> Option<&dyn SnapshotReader> {
        None
    }

    /// Whether the current task runs inside a transaction of this store, or None when the store cannot tell. The engine's
    /// host-transaction methods refuse to run on a store that cannot tell.
    fn in_transaction(&self) -> Option<bool> {
        None
    }

    /// Positive only after acquiring this home's writer, never in a read snapshot.
    fn in_write_transaction(&self) -> Option<bool> {
        None
    }

    fn supports_sqlite_review_guards(&self) -> bool {
        false
    }
}

/// A store whose statement failures are all storage failures, whatever error its implementation returns, so no failure of
/// the store reads as a refusal.
pub(crate) struct Classified(pub(crate) std::sync::Arc<dyn ObjSql>);

#[async_trait]
impl ObjSql for Classified {
    fn dialect(&self) -> Dialect {
        self.0.dialect()
    }

    async fn all(&self, query: &str, params: &[SqlValue]) -> Result<Vec<Row>, RelayError> {
        self.0.all(query, params).await.map_err(|e| {
            if is_storage(&e) {
                e
            } else {
                storage(format!("{}: {}", e.code.as_str(), e.message))
            }
        })
    }

    async fn transaction<'a>(&'a self, work: TxWork<'a>) -> Result<Value, RelayError> {
        self.0.transaction(work).await
    }

    async fn read<'a>(&'a self, work: TxWork<'a>) -> Result<Value, RelayError> {
        self.0.read(work).await
    }

    fn snapshots(&self) -> bool {
        self.0.snapshots()
    }

    fn concurrent_reader(&self) -> Option<&dyn SnapshotReader> {
        self.0.concurrent_reader()
    }

    fn in_transaction(&self) -> Option<bool> {
        self.0.in_transaction()
    }

    fn in_write_transaction(&self) -> Option<bool> {
        self.0.in_write_transaction()
    }

    fn supports_sqlite_review_guards(&self) -> bool {
        self.0.supports_sqlite_review_guards()
    }
}

/// The first row of a query.
pub async fn one(
    sql: &dyn ObjSql,
    query: &str,
    params: &[SqlValue],
) -> Result<Option<Row>, RelayError> {
    Ok(sql.all(query, params).await?.into_iter().next())
}

/// One text parameter per page keeps both the statement and its parameter types independent of the rows.
pub(super) async fn insert_rows(
    sql: &dyn ObjSql,
    table: &'static str,
    columns: &[&'static str],
    values: &[SqlValue],
    ignore: bool,
) -> Result<(), RelayError> {
    if values.is_empty() {
        return Ok(());
    }
    let width = columns.len();
    if width == 0 || !values.len().is_multiple_of(width) {
        return Err(storage(format!("incomplete row for {table}")));
    }
    if values
        .iter()
        .any(|v| matches!(v, SqlValue::Real(f) if !f.is_finite()))
    {
        return Err(storage("non-finite real"));
    }
    let insert = if ignore { "INSERT OR IGNORE" } else { "INSERT" };
    let names = columns.join(", ");
    let select = match sql.dialect() {
        Dialect::Sqlite => {
            let fields: Vec<_> = columns
                .iter()
                .map(|c| format!("json_extract(value, '$.{c}')"))
                .collect();
            format!("SELECT {} FROM json_each(?)", fields.join(", "))
        }
        Dialect::Postgres => {
            format!("SELECT {names} FROM json_populate_recordset(NULL::{table}, ?::json)")
        }
    };
    let statement = format!("{insert} INTO {table} ({names}) {select}");
    let page = (999 / width).max(1) * width;
    for args in values.chunks(page) {
        let rows = args.chunks_exact(width).map(|row| {
            Value::Object(
                columns
                    .iter()
                    .zip(row)
                    .map(|(&c, v)| (c.to_owned(), v.to_json()))
                    .collect(),
            )
        });
        let data = Value::Array(rows.collect()).to_string();
        sql.all(&statement, &[SqlValue::Text(data)]).await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::SqliteObjStore;

    #[tokio::test]
    async fn non_finite_reals_fail_before_any_page_is_inserted() {
        let sql = SqliteObjStore::open(":memory:").await.unwrap();
        sql.all("CREATE TABLE points (estimate REAL)", &[])
            .await
            .unwrap();
        let mut values = vec![SqlValue::Real(2.5); 999];
        for value in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            values.push(SqlValue::Real(value));
            let err = insert_rows(&sql, "points", &["estimate"], &values, false)
                .await
                .unwrap_err();
            assert!(is_storage(&err));
            values.pop();
        }
        assert!(
            sql.all("SELECT * FROM points", &[])
                .await
                .unwrap()
                .is_empty()
        );
    }
}
