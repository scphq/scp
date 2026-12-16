//! An [`ObjSql`] over a PostgreSQL pool with sqlx. The engine speaks SQLite; [`rewrite`] turns each statement into its
//! PostgreSQL form, and results decode to the same [`SqlValue`]s SQLite would give.
use crate::engine::{
    schema::{OBJ_COLUMNS, OBJ_SCHEMA},
    sql::{Dialect, ObjSql, Row, SnapshotReader, SqlValue, TxWork, storage},
};
use async_trait::async_trait;
use scp_core::protocol::RelayError;
use serde_json::Value;
use sqlx::{
    Column, Decode, Encode, Executor, PgPool, Postgres, Row as _, Type, TypeInfo, ValueRef,
    encode::IsNull,
    error::BoxDynError,
    pool::PoolConnection,
    postgres::{
        PgArgumentBuffer, PgArguments, PgConnectOptions, PgPoolOptions, PgRow, PgTypeInfo,
        PgValueRef, types::Oid,
    },
};
use std::{
    collections::{HashMap, HashSet},
    fmt::Write as _,
    str::FromStr,
    sync::{
        Arc, OnceLock,
        atomic::{AtomicUsize, Ordering},
    },
};
use tokio::sync::{Mutex, Semaphore};

mod analyze;
use analyze::{Analyzer, Changes};

/// The advisory lock every objectives writer holds, so writers serialize as they do on SQLite.
const LOCK_KEY: i64 = 0x6f62_6a5f_7478;

/// One connection reserved for write transactions when the pool has room for concurrent reads.
pub struct PostgresObjStore {
    pool: PgPool,
    analyzer: Analyzer,
    writer: PgPool,
    readers: Option<Semaphore>,
    gate: Mutex<()>,
    id: usize,
    lock: i64,
}

/// Savepoints of one transaction whose work was dropped before it ended: rolled back before that transaction's next statement
/// or end. Each transaction keeps its own, so a closed connection's names never reach another.
type Abandoned = Arc<std::sync::Mutex<Vec<(String, Changes)>>>;

/// A savepoint whose work has not ended. Dropped before then, it leaves its name to be rolled back.
struct Pending {
    abandoned: Abandoned,
    savepoint: Option<(String, Changes)>,
}

impl Drop for Pending {
    fn drop(&mut self) {
        if let Some(savepoint) = self.savepoint.take() {
            self.abandoned
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(savepoint);
        }
    }
}

static STORES: AtomicUsize = AtomicUsize::new(0);

tokio::task_local! {
    static IN_TX: (usize, Arc<Mutex<TxConn>>);
    /// the store whose read snapshot the current task runs in, `usize::MAX` for none
    static IN_READ: usize;
    static STRICT_READ: usize;
}

static SAVEPOINTS: AtomicUsize = AtomicUsize::new(0);

/// The connection of a running transaction. Unless the transaction ended cleanly, dropping it closes the connection instead
/// of returning it to the pool, so a cancelled transaction never leaves an open transaction or the advisory lock behind.
struct TxConn {
    conn: Option<PoolConnection<Postgres>>,
    changes: Changes,
    clean: bool,
    abandoned: Abandoned,
}

impl TxConn {
    fn conn(&mut self) -> Result<&mut PoolConnection<Postgres>, RelayError> {
        self.conn
            .as_mut()
            .ok_or_else(|| storage("the transaction has no connection"))
    }

    /// Runs a control statement unprepared, so savepoint names never take places in the statement cache.
    async fn run(&mut self, statement: &str) -> Result<(), RelayError> {
        Executor::execute(&mut **self.conn()?, statement)
            .await
            .map(|_| ())
            .map_err(storage)
    }
}

impl Drop for TxConn {
    fn drop(&mut self) {
        if self.clean {
            return;
        }
        if let Some(conn) = self.conn.take() {
            drop(conn.detach());
        }
    }
}

/// A NULL parameter without a declared type: PostgreSQL infers it from where it is used.
struct Untyped;

impl Type<Postgres> for Untyped {
    fn type_info() -> PgTypeInfo {
        PgTypeInfo::with_oid(Oid(0))
    }
}

impl Encode<'_, Postgres> for Untyped {
    fn encode_by_ref(&self, _: &mut PgArgumentBuffer) -> Result<IsNull, BoxDynError> {
        Ok(IsNull::Yes)
    }
}

/// The elements of a JSON array as `json_array_elements_text` gives them: strings unquoted, null as NULL, anything else
/// as its JSON text.
fn elements(json: &str) -> Result<Vec<Option<String>>, RelayError> {
    let list: Vec<Value> = serde_json::from_str(json)
        .map_err(|e| storage(format!("an array parameter is not a JSON array: {e}")))?;
    Ok(list
        .into_iter()
        .map(|v| match v {
            Value::Null => None,
            Value::String(s) => Some(s),
            other => Some(other.to_string()),
        })
        .collect())
}

fn query<'a>(
    statement: &'a str,
    params: &'a [SqlValue],
    arrays: &[usize],
) -> Result<sqlx::query::Query<'a, Postgres, PgArguments>, RelayError> {
    let mut query = sqlx::query(statement);
    for (i, param) in params.iter().enumerate() {
        query = match param {
            SqlValue::Text(v) if arrays.contains(&i) => query.bind(elements(v)?),
            SqlValue::Null => query.bind(Untyped),
            SqlValue::Int(v) => query.bind(*v),
            SqlValue::Real(v) => query.bind(*v),
            SqlValue::Text(v) => query.bind(v.as_str()),
        };
    }
    Ok(query)
}

/// The statement as sent: prefixed with its parameter kinds, since a prepared statement keeps the types it was first
/// prepared with and the cache is keyed by text.
fn signed(statement: &str, params: &[SqlValue]) -> String {
    if params.is_empty() {
        return statement.to_owned();
    }
    let kinds: String = params
        .iter()
        .map(|p| match p {
            SqlValue::Null => 'n',
            SqlValue::Int(_) => 'i',
            SqlValue::Real(_) => 'r',
            SqlValue::Text(_) => 't',
        })
        .collect();
    format!("/*{kinds}*/ {statement}")
}

fn numeric(bytes: &[u8]) -> Result<SqlValue, String> {
    let word = |i: usize| -> Result<u16, String> {
        bytes
            .get(i..i + 2)
            .map(|b| u16::from_be_bytes([b[0], b[1]]))
            .ok_or_else(|| "short numeric".to_owned())
    };
    let count = word(0)? as usize;
    let weight = word(2)? as i16 as i32;
    let sign = word(4)?;
    match sign {
        0x0000 | 0x4000 => {}
        0xC000 => return Ok(SqlValue::Real(f64::NAN)),
        0xD000 => return Ok(SqlValue::Real(f64::INFINITY)),
        0xF000 => return Ok(SqlValue::Real(f64::NEG_INFINITY)),
        _ => return Err(format!("numeric sign {sign:#x}")),
    }
    let digits = (0..count)
        .map(|i| word(8 + 2 * i))
        .collect::<Result<Vec<_>, _>>()?;
    let digit = |power: i32| -> u16 {
        usize::try_from(weight - power)
            .ok()
            .and_then(|i| digits.get(i).copied())
            .unwrap_or(0)
    };
    let mut whole = String::new();
    if sign == 0x4000 {
        whole.push('-');
    }
    if weight < 0 {
        whole.push('0');
    } else {
        for power in (0..=weight).rev() {
            if power == weight {
                let _ = write!(whole, "{}", digit(power));
            } else {
                let _ = write!(whole, "{:04}", digit(power));
            }
        }
    }
    let lowest = weight - count as i32 + 1;
    let mut fraction = String::new();
    for power in (lowest.min(0)..0).rev() {
        let _ = write!(fraction, "{:04}", digit(power));
    }
    if fraction.bytes().all(|b| b == b'0') {
        if let Ok(i) = whole.parse::<i64>() {
            return Ok(SqlValue::Int(i));
        }
        return whole
            .parse::<f64>()
            .map(SqlValue::Real)
            .map_err(|e| e.to_string());
    }
    format!("{whole}.{fraction}")
        .parse::<f64>()
        .map(SqlValue::Real)
        .map_err(|e| e.to_string())
}

fn value(raw: PgValueRef<'_>) -> Result<SqlValue, BoxDynError> {
    let kind = raw.type_info().name().to_owned();
    Ok(match kind.as_str() {
        "INT2" => SqlValue::Int(<i16 as Decode<Postgres>>::decode(raw)?.into()),
        "INT4" => SqlValue::Int(<i32 as Decode<Postgres>>::decode(raw)?.into()),
        "INT8" => SqlValue::Int(<i64 as Decode<Postgres>>::decode(raw)?),
        "FLOAT4" => SqlValue::Real(<f32 as Decode<Postgres>>::decode(raw)?.into()),
        "FLOAT8" => SqlValue::Real(<f64 as Decode<Postgres>>::decode(raw)?),
        "BOOL" => SqlValue::Int(<bool as Decode<Postgres>>::decode(raw)?.into()),
        "NUMERIC" => numeric(raw.as_bytes()?)?,
        "TEXT" | "VARCHAR" | "BPCHAR" | "NAME" | "UNKNOWN" | "JSON" => {
            SqlValue::Text(<&str as Decode<Postgres>>::decode(raw)?.to_owned())
        }
        "JSONB" => {
            let bytes = raw.as_bytes()?;
            SqlValue::Text(std::str::from_utf8(bytes.get(1..).unwrap_or_default())?.to_owned())
        }
        other => return Err(format!("unsupported PostgreSQL type {other}").into()),
    })
}

fn rows(rows: Vec<PgRow>) -> Result<Vec<Row>, RelayError> {
    rows.into_iter()
        .map(|row| {
            let mut out = Row::default();
            for column in row.columns() {
                let raw = row.try_get_raw(column.ordinal()).map_err(storage)?;
                let value = if raw.is_null() {
                    SqlValue::Null
                } else {
                    value(raw).map_err(|e| storage(format!("{}: {e}", column.name())))?
                };
                out.0.insert(column.name().to_owned(), value);
            }
            Ok(out)
        })
        .collect()
}

/// Prepared statements each connection keeps: more than the engine has, so none is prepared twice.
const STATEMENT_CACHE: usize = 1024;

/// The options a store's connections use: a statement cache that holds every engine statement, and `jit` off unless the
/// options set it, since compiling the engine's large statements costs far more than running them.
pub fn session_options(options: PgConnectOptions) -> PgConnectOptions {
    let options = options.statement_cache_capacity(STATEMENT_CACHE);
    if options
        .get_options()
        .is_some_and(|o| o.split_whitespace().any(|w| w.starts_with("jit=")))
    {
        return options;
    }
    options.options([("jit", "off")])
}

impl PostgresObjStore {
    /// Connects a pool to a `postgres://` URL.
    pub async fn connect(url: &str) -> Result<Self, RelayError> {
        let pool = PgPoolOptions::new()
            .max_connections(8)
            .connect_with(session_options(
                PgConnectOptions::from_str(url).map_err(storage)?,
            ))
            .await
            .map_err(storage)?;
        Ok(Self::from_pool(pool))
    }

    /// A store on the pool's database with its own connections and [`session_options`].
    /// One slot is reserved for writes and takes the first connection of any requested minimum.
    /// A single-slot pool shares it with all work and disables snapshots.
    /// With two slots, snapshots share the second with outside statements. Larger pools leave one
    /// general slot for non-snapshot work.
    pub fn from_pool(pool: PgPool) -> Self {
        let options = session_options((*pool.connect_options()).clone());
        let settings = pool.options();
        let max = settings.get_max_connections();
        let min = settings.get_min_connections().min(max);
        let writer = settings
            .clone()
            .max_connections(max.min(1))
            .min_connections(min.min(1))
            .connect_lazy_with(options.clone());
        let pool = if max > 1 {
            settings
                .clone()
                .max_connections(max - 1)
                .min_connections(min.saturating_sub(1))
                .connect_lazy_with(options)
        } else {
            writer.clone()
        };
        Self {
            pool,
            analyzer: Analyzer::default(),
            writer,
            readers: match max {
                0 | 1 => None,
                2 => Some(Semaphore::new(1)),
                _ => Some(Semaphore::new((max - 2) as usize)),
            },
            gate: Mutex::new(()),
            id: STORES.fetch_add(1, Ordering::Relaxed),
            lock: LOCK_KEY,
        }
    }

    /// The advisory lock its transactions take in place of the default, so homes sharing one database (each in its own schema)
    /// never serialize on one another.
    pub fn with_lock_key(mut self, key: i64) -> Self {
        self.lock = key;
        self
    }

    /// Connections for reads and outside statements, excluding the reserved writer.
    pub fn pool(&self) -> &PgPool {
        &self.pool
    }

    /// The connection of this store's transaction the current task runs in.
    fn current(&self) -> Option<Arc<Mutex<TxConn>>> {
        IN_TX
            .try_with(|(id, tx)| (*id == self.id).then(|| tx.clone()))
            .ok()
            .flatten()
    }

    fn reading(&self) -> bool {
        IN_READ.try_with(|id| *id == self.id).unwrap_or(false)
    }

    fn strict(&self) -> bool {
        STRICT_READ.try_with(|id| *id == self.id).unwrap_or(false)
    }

    /// A transaction inside the open one: an `Err` from its work rolls back that work alone.
    async fn savepoint<'a>(
        &'a self,
        tx: Arc<Mutex<TxConn>>,
        work: TxWork<'a>,
    ) -> Result<Value, RelayError> {
        let name = format!("obj_sp{}", SAVEPOINTS.fetch_add(1, Ordering::Relaxed));
        let mut pending = {
            let mut begin = tx.lock().await;
            self.settle(&mut begin).await?;
            begin.run(&format!("SAVEPOINT {name}")).await?;
            Pending {
                abandoned: begin.abandoned.clone(),
                savepoint: Some((name.clone(), begin.changes.clone())),
            }
        };
        let out = work.await;
        let mut end = tx.lock().await;
        if out.is_err() {
            end.run(&format!("ROLLBACK TO SAVEPOINT {name}")).await?;
        }
        end.run(&format!("RELEASE SAVEPOINT {name}")).await?;
        if let Some((_, before)) = pending.savepoint.take()
            && out.is_err()
        {
            end.changes = before;
        }
        out
    }

    /// A transaction of its own on a connection of its own, holding the advisory lock.
    async fn own<'a>(&'a self, work: TxWork<'a>) -> Result<Value, RelayError> {
        let _gate = self.gate.lock().await;
        let tx = Arc::new(Mutex::new(TxConn {
            conn: Some(self.writer.acquire().await.map_err(storage)?),
            changes: Changes::default(),
            clean: false,
            abandoned: Abandoned::default(),
        }));
        {
            let mut begin = tx.lock().await;
            begin.run("BEGIN ISOLATION LEVEL READ COMMITTED").await?;
            sqlx::query("SELECT pg_advisory_xact_lock($1)")
                .bind(self.lock)
                .execute(&mut **begin.conn()?)
                .await
                .map_err(storage)?;
        }
        let out = IN_TX.scope((self.id, tx.clone()), work).await;
        let mut end = tx.lock().await;
        let out = match out {
            Ok(v) => self.settle(&mut end).await.map(|()| v),
            e => e,
        };
        if out.is_err() {
            end.clean = end.run("ROLLBACK").await.is_ok();
            return out;
        }
        if let Err(e) = end.run("COMMIT").await {
            end.clean = end.run("ROLLBACK").await.is_ok();
            return Err(e);
        }
        self.analyzer
            .committed(&self.pool, std::mem::take(&mut end.changes));
        end.clean = true;
        out
    }

    /// Rolls back the savepoints whose work was dropped, so the transaction never commits what they had written.
    /// A name leaves the list only once its rollback returned: while one is left, every later statement and `COMMIT` fails.
    async fn settle(&self, tx: &mut TxConn) -> Result<(), RelayError> {
        loop {
            let next = tx
                .abandoned
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .last()
                .cloned();
            let Some((name, before)) = next else {
                return Ok(());
            };
            tx.run(&format!("ROLLBACK TO SAVEPOINT {name}")).await?;
            tx.run(&format!("RELEASE SAVEPOINT {name}")).await?;
            tx.changes = before;
            tx.abandoned
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .retain(|(n, _)| *n != name);
        }
    }

    pub async fn close(&self) {
        self.analyzer.close().await;
        tokio::join!(self.pool.close(), self.writer.close());
    }
}

#[async_trait]
impl SnapshotReader for PostgresObjStore {
    async fn read_only<'a>(&'a self, work: TxWork<'a>) -> Result<Value, RelayError> {
        if self.strict() {
            return work.await;
        }
        if self.current().is_some() {
            return Err(storage("a snapshot needs its own transaction"));
        }
        let readers = self
            .readers
            .as_ref()
            .ok_or_else(|| storage("no reader capacity"))?;
        // Queue excess snapshot passes before the pool's acquisition timeout starts.
        let _permit = readers.acquire().await.map_err(storage)?;
        STRICT_READ.scope(self.id, self.read(work)).await
    }
}

#[async_trait]
impl ObjSql for PostgresObjStore {
    fn dialect(&self) -> Dialect {
        Dialect::Postgres
    }

    async fn all(&self, statement: &str, params: &[SqlValue]) -> Result<Vec<Row>, RelayError> {
        let (statement, arrays) = rewritten(statement);
        let target = analyze::target(&statement);
        let statement = signed(&statement, params);
        let query = query(&statement, params, &arrays)?;
        let fetched = match self.current() {
            Some(tx) => {
                let mut tx = tx.lock().await;
                self.settle(&mut tx).await?;
                let (rows, count) = analyze::fetch(query, &mut **tx.conn()?, target)
                    .await
                    .map_err(storage)?;
                tx.changes.record(target, count);
                rows
            }
            None => {
                let (rows, count) = analyze::fetch(query, &self.pool, target)
                    .await
                    .map_err(storage)?;
                if count > 0 {
                    let mut changes = Changes::default();
                    changes.record(target, count);
                    self.analyzer.committed(&self.pool, changes);
                }
                rows
            }
        };
        rows(fetched)
    }

    async fn transaction<'a>(&'a self, work: TxWork<'a>) -> Result<Value, RelayError> {
        if self.strict() {
            return Err(storage("transaction inside a read-only snapshot"));
        }
        if self.reading() {
            return IN_READ.scope(usize::MAX, self.own(work)).await;
        }
        if let Some(tx) = self.current() {
            return self.savepoint(tx, work).await;
        }
        self.own(work).await
    }

    async fn read<'a>(&'a self, work: TxWork<'a>) -> Result<Value, RelayError> {
        if self.current().is_some() {
            return work.await;
        }
        let tx = Arc::new(Mutex::new(TxConn {
            conn: Some(self.pool.acquire().await.map_err(storage)?),
            changes: Changes::default(),
            clean: false,
            abandoned: Abandoned::default(),
        }));
        tx.lock()
            .await
            .run("BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY")
            .await?;
        let out = IN_READ
            .scope(self.id, IN_TX.scope((self.id, tx.clone()), work))
            .await;
        let mut end = tx.lock().await;
        if out.is_err() {
            end.clean = end.run("ROLLBACK").await.is_ok();
            return out;
        }
        end.run("COMMIT").await?;
        end.clean = true;
        out
    }

    fn snapshots(&self) -> bool {
        true
    }

    fn concurrent_reader(&self) -> Option<&dyn SnapshotReader> {
        self.readers.as_ref().map(|_| self as &dyn SnapshotReader)
    }

    fn in_transaction(&self) -> Option<bool> {
        Some(self.current().is_some())
    }

    fn in_write_transaction(&self) -> Option<bool> {
        Some(self.current().is_some() && !self.reading() && !self.strict())
    }
}

#[derive(Clone, Debug, PartialEq)]
enum Tok {
    Space(String),
    Word(String),
    Num(String),
    Str(String),
    Quoted(String),
    Param,
    /// A parameter holding a JSON array, sent as a `text[]` and cast to the named element type if any.
    Array(String),
    Sym(&'static str),
}

const SYMS: &[&str] = &[
    "->>", "->", "#>>", "#>", "!=", "<>", "<=", ">=", "||", "::", "(", ")", ",", ".", "=", "<",
    ">", "+", "-", "*", "/", "%", ";", "&", "|", "~", "[", "]", ":", "$", "@", "#", "^", "!", "{",
    "}", "\\", "`",
];

fn tokens(statement: &str) -> Vec<Tok> {
    let mut out = Vec::new();
    let chars: Vec<char> = statement.chars().collect();
    let mut i = 0;
    let take = |i: &mut usize, keep: &dyn Fn(char) -> bool| -> String {
        let start = *i;
        while *i < chars.len() && keep(chars[*i]) {
            *i += 1;
        }
        chars[start..*i].iter().collect()
    };
    while i < chars.len() {
        let c = chars[i];
        if c.is_whitespace() {
            out.push(Tok::Space(take(&mut i, &|c| c.is_whitespace())));
        } else if c == '\'' || c == '"' {
            let start = i;
            i += 1;
            while i < chars.len() {
                if chars[i] == c {
                    if chars.get(i + 1) == Some(&c) {
                        i += 2;
                        continue;
                    }
                    break;
                }
                i += 1;
            }
            i = (i + 1).min(chars.len());
            let text: String = chars[start..i].iter().collect();
            out.push(if c == '\'' {
                Tok::Str(text)
            } else {
                Tok::Quoted(text)
            });
        } else if c.is_alphabetic() || c == '_' {
            out.push(Tok::Word(take(&mut i, &|c| {
                c.is_alphanumeric() || c == '_'
            })));
        } else if c.is_ascii_digit() {
            out.push(Tok::Num(take(&mut i, &|c| {
                c.is_ascii_alphanumeric() || c == '.'
            })));
        } else if c == '?' {
            out.push(Tok::Param);
            i += 1;
        } else {
            let three: String = chars[i..(i + 3).min(chars.len())].iter().collect();
            let two: String = chars[i..(i + 2).min(chars.len())].iter().collect();
            if let Some(sym) = SYMS.iter().find(|s| s.len() == 3 && **s == three) {
                out.push(Tok::Sym(sym));
                i += 3;
            } else if let Some(sym) = SYMS.iter().find(|s| s.len() == 2 && **s == two) {
                out.push(Tok::Sym(sym));
                i += 2;
            } else {
                let one = c.to_string();
                out.push(match SYMS.iter().find(|s| **s == one) {
                    Some(sym) => Tok::Sym(sym),
                    None => Tok::Word(one),
                });
                i += 1;
            }
        }
    }
    out
}

fn word(t: Option<&Tok>, w: &str) -> bool {
    matches!(t, Some(Tok::Word(x)) if x == w)
}

fn sym(t: Option<&Tok>, s: &str) -> bool {
    matches!(t, Some(Tok::Sym(x)) if *x == s)
}

fn upper(w: &str) -> bool {
    w.chars()
        .all(|c| c.is_ascii_uppercase() || c == '_' || c == ' ')
}

/// Words after which an operand starts: a group or literal there is a condition or a value, not a function's arguments.
const OPERAND_BEFORE: &[&str] = &[
    "AND",
    "OR",
    "NOT",
    "WHERE",
    "ON",
    "WHEN",
    "THEN",
    "ELSE",
    "SELECT",
    "BY",
    "SET",
    "CASE",
    "RETURNING",
    "HAVING",
    "LIMIT",
    "OFFSET",
    "DISTINCT",
    "IN",
    "IS",
    "LIKE",
    "BETWEEN",
];

const COMPARISONS: &[&str] = &["=", "!=", "<>", "<", ">", "<=", ">="];
const ARITHMETIC: &[&str] = &["+", "-", "*", "/", "%", "||"];
const CONDITION_WORDS: &[&str] = &["AND", "OR", "NOT", "IS", "IN", "LIKE", "EXISTS", "BETWEEN"];

/// Column names quoted in every statement.
const QUOTED: &[&str] = &["by"];

struct Sql {
    t: Vec<Tok>,
}

impl Sql {
    fn next(&self, from: usize) -> Option<usize> {
        (from + 1..self.t.len()).find(|&i| !matches!(self.t[i], Tok::Space(_)))
    }

    fn prev(&self, from: usize) -> Option<usize> {
        (0..from)
            .rev()
            .find(|&i| !matches!(self.t[i], Tok::Space(_)))
    }

    fn at(&self, i: Option<usize>) -> Option<&Tok> {
        i.and_then(|i| self.t.get(i))
    }

    fn close(&self, open: usize) -> Option<usize> {
        let mut depth = 0usize;
        for i in open..self.t.len() {
            if sym(self.t.get(i), "(") {
                depth += 1;
            } else if sym(self.t.get(i), ")") {
                depth -= 1;
                if depth == 0 {
                    return Some(i);
                }
            }
        }
        None
    }

    /// Indexes of `(` in order, each with its `)`.
    fn groups(&self) -> Vec<(usize, usize)> {
        (0..self.t.len())
            .filter(|&i| sym(self.t.get(i), "("))
            .filter_map(|i| self.close(i).map(|c| (i, c)))
            .collect()
    }

    /// Whether the tokens between `open` and `close` are a condition at their own level.
    fn condition(&self, open: usize, close: usize) -> bool {
        if word(self.at(self.next(open)), "SELECT") {
            return false;
        }
        let (mut depth, mut case) = (0i32, 0i32);
        for t in &self.t[open + 1..close] {
            match t {
                Tok::Sym("(") => depth += 1,
                Tok::Sym(")") => depth -= 1,
                Tok::Word(w) if depth == 0 && w == "CASE" => case += 1,
                Tok::Word(w) if depth == 0 && w == "END" => case -= 1,
                Tok::Word(w)
                    if depth == 0 && case == 0 && CONDITION_WORDS.contains(&w.as_str()) =>
                {
                    return true;
                }
                Tok::Sym(s) if depth == 0 && case == 0 && COMPARISONS.contains(s) => return true,
                _ => {}
            }
        }
        false
    }

    fn call(&self, open: usize) -> bool {
        matches!(self.at(self.prev(open)), Some(Tok::Word(w)) if !OPERAND_BEFORE.contains(&w.as_str()))
    }

    fn insert(&mut self, at: usize, toks: Vec<Tok>) {
        self.t.splice(at..at, toks);
    }

    fn local(&mut self) {
        for i in 0..self.t.len() {
            let prev = self.prev(i);
            let next = self.next(i);
            let tok = self.t[i].clone();
            let replace = match &tok {
                Tok::Word(w) if w.eq_ignore_ascii_case("IFNULL") && sym(self.at(next), "(") => {
                    Some(Tok::Word("COALESCE".into()))
                }
                Tok::Word(w) if w == "REAL" && word(self.at(prev), "AS") => {
                    Some(Tok::Word("DOUBLE PRECISION".into()))
                }
                Tok::Word(w) if w == "IS" && matches!(self.at(next), Some(Tok::Param)) => {
                    Some(Tok::Word("IS NOT DISTINCT FROM".into()))
                }
                Tok::Word(w)
                    if w == "IS"
                        && word(self.at(next), "NOT")
                        && matches!(self.at(next.and_then(|n| self.next(n))), Some(Tok::Param)) =>
                {
                    if let Some(n) = next {
                        self.t[n] = Tok::Space(String::new());
                        if matches!(self.t.get(n + 1), Some(Tok::Space(_))) {
                            self.t[n + 1] = Tok::Space(String::new());
                        }
                    }
                    Some(Tok::Word("IS DISTINCT FROM".into()))
                }
                Tok::Word(w) if QUOTED.contains(&w.as_str()) && !sym(self.at(next), "(") => {
                    Some(Tok::Quoted(format!("\"{w}\"")))
                }
                Tok::Sym("+")
                    if matches!(self.at(next), Some(Tok::Word(_)))
                        && next == Some(i + 1)
                        && match self.at(prev) {
                            Some(Tok::Sym(s)) => !matches!(*s, ")"),
                            Some(Tok::Word(w)) => OPERAND_BEFORE.contains(&w.as_str()),
                            None => true,
                            _ => false,
                        } =>
                {
                    Some(Tok::Space(String::new()))
                }
                Tok::Num(n) if (n == "0" || n == "1") && self.truth(prev, next) => {
                    Some(Tok::Word(if n == "1" { "TRUE" } else { "FALSE" }.into()))
                }
                _ => None,
            };
            if let Some(tok) = replace {
                self.t[i] = tok;
            }
        }
    }

    /// Whether a literal between `prev` and `next` stands where a condition goes.
    fn truth(&self, prev: Option<usize>, next: Option<usize>) -> bool {
        let ends = match self.at(next) {
            None => true,
            Some(Tok::Sym(")")) => true,
            Some(Tok::Word(w)) => {
                ["AND", "OR", "THEN", "ORDER", "LIMIT", "GROUP"].contains(&w.as_str())
            }
            _ => false,
        };
        if !ends {
            return false;
        }
        match self.at(prev) {
            Some(Tok::Word(w)) => ["AND", "OR", "NOT", "WHERE", "ON"].contains(&w.as_str()),
            Some(Tok::Sym("(")) => {
                let before = prev.and_then(|p| self.prev(p));
                match self.at(before) {
                    Some(Tok::Word(w)) => ["AND", "OR", "NOT", "WHERE", "ON"].contains(&w.as_str()),
                    Some(Tok::Sym("(")) => true,
                    _ => false,
                }
            }
            _ => false,
        }
    }

    fn insert_or_ignore(&mut self) {
        let first = (0..self.t.len()).find(|&i| !matches!(self.t[i], Tok::Space(_)));
        let Some(insert) = first.filter(|&i| word(self.t.get(i), "INSERT")) else {
            return;
        };
        let or = self.next(insert);
        let ignore = or.and_then(|o| self.next(o));
        if !(word(self.at(or), "OR") && word(self.at(ignore), "IGNORE")) {
            return;
        }
        let (or, ignore) = (or.unwrap_or(0), ignore.unwrap_or(0));
        self.t.drain(
            or..=ignore + usize::from(matches!(self.t.get(ignore + 1), Some(Tok::Space(_)))),
        );
        let mut depth = 0i32;
        let returning = (0..self.t.len()).find(|&i| match &self.t[i] {
            Tok::Sym("(") => {
                depth += 1;
                false
            }
            Tok::Sym(")") => {
                depth -= 1;
                false
            }
            Tok::Word(w) => depth == 0 && w == "RETURNING",
            _ => false,
        });
        match returning {
            Some(r) => self.insert(
                r,
                vec![
                    Tok::Word("ON CONFLICT DO NOTHING".into()),
                    Tok::Space(" ".into()),
                ],
            ),
            None => self.t.extend([
                Tok::Space(" ".into()),
                Tok::Word("ON CONFLICT DO NOTHING".into()),
            ]),
        }
    }

    fn sum_conditions(&mut self) {
        let mut at = 0;
        while at < self.t.len() {
            let open = self.next(at);
            if matches!(&self.t[at], Tok::Word(w) if w.eq_ignore_ascii_case("SUM"))
                && sym(self.at(open), "(")
            {
                let open = open.unwrap_or(0);
                if let Some(close) = self.close(open).filter(|&c| self.condition(open, c)) {
                    self.insert(
                        close,
                        vec![Tok::Sym(")"), Tok::Sym("::"), Tok::Word("int".into())],
                    );
                    self.insert(open + 1, vec![Tok::Sym("(")]);
                }
            }
            at += 1;
        }
    }

    fn conditions_as_values(&mut self) {
        let mut groups = self.groups();
        groups.sort_by_key(|g| std::cmp::Reverse(g.1));
        for (open, close) in groups {
            if self.call(open) || !self.condition(open, close) {
                continue;
            }
            let after = self.at(self.next(close));
            let before = self.at(self.prev(open));
            let value = match after {
                Some(Tok::Sym(s)) => COMPARISONS.contains(s) || ARITHMETIC.contains(s),
                Some(Tok::Word(w)) => ["ASC", "DESC", "AS"].contains(&w.as_str()),
                _ => false,
            } || matches!(before, Some(Tok::Sym(s)) if ARITHMETIC.contains(s));
            if value {
                self.insert(close + 1, vec![Tok::Sym("::"), Tok::Word("int".into())]);
            }
        }
    }

    /// `x [NOT] IN (SELECT value[::type] FROM json_each(?))` as `x = ANY(?)` (`x <> ALL(?)`) over an array parameter:
    /// the planner estimates an array as it cannot a set-returning function, and an index on `x` serves it.
    fn in_arrays(&mut self) {
        let mut i = 0;
        while i < self.t.len() {
            if !word(self.t.get(i), "IN") {
                i += 1;
                continue;
            }
            let Some((cast, end)) = self.json_list(i) else {
                i += 1;
                continue;
            };
            let not = self.prev(i).filter(|&p| word(self.t.get(p), "NOT"));
            let start = not.unwrap_or(i);
            self.t.splice(
                start..=end,
                [
                    Tok::Sym(if not.is_some() { "<>" } else { "=" }),
                    Tok::Space(" ".into()),
                    Tok::Word(if not.is_some() { "ALL" } else { "ANY" }.into()),
                    Tok::Sym("("),
                    Tok::Array(cast),
                    Tok::Sym(")"),
                ],
            );
            i = start + 1;
        }
    }

    /// After the `IN` at `at`, `(SELECT value[::type] FROM json_each(?))`: the element type and the closing `)`.
    fn json_list(&self, at: usize) -> Option<(String, usize)> {
        let open = self.next(at).filter(|&o| sym(self.t.get(o), "("))?;
        let select = self.next(open).filter(|&s| word(self.t.get(s), "SELECT"))?;
        let value = self
            .next(select)
            .filter(|&v| word(self.t.get(v), "value"))?;
        let mut cast = Vec::new();
        let mut from = self.next(value)?;
        if sym(self.t.get(from), "::") {
            from = self.next(from)?;
            while let Some(Tok::Word(w)) = self.t.get(from) {
                if w == "FROM" {
                    break;
                }
                cast.push(w.clone());
                from = self.next(from)?;
            }
        }
        if !word(self.t.get(from), "FROM") {
            return None;
        }
        let each = self
            .next(from)
            .filter(|&e| word(self.t.get(e), "json_each"))?;
        let args = self.next(each).filter(|&a| sym(self.t.get(a), "("))?;
        let param = self.next(args).filter(|&p| self.t[p] == Tok::Param)?;
        let shut = self.next(param).filter(|&c| sym(self.t.get(c), ")"))?;
        let close = self.next(shut).filter(|&c| sym(self.t.get(c), ")"))?;
        (self.close(open) == Some(close)).then(|| (cast.join(" "), close))
    }

    fn json_each(&mut self) {
        let mut i = 0;
        while i < self.t.len() {
            let open = self.next(i);
            if !(word(self.t.get(i), "json_each") && sym(self.at(open), "(")) {
                i += 1;
                continue;
            }
            let open = open.unwrap_or(0);
            let Some(close) = self.close(open) else {
                return;
            };
            self.t[i] = Tok::Word("json_array_elements_text".into());
            let after = self.next(close);
            let alias = match self.at(after) {
                Some(Tok::Word(w)) if w == "AS" => after.and_then(|a| self.next(a)),
                Some(Tok::Word(w)) if !upper(w) => after,
                _ => None,
            };
            match alias {
                Some(a) => {
                    if let Tok::Word(w) = &mut self.t[a] {
                        w.push_str("(value)");
                    }
                }
                None => self.insert(
                    close + 1,
                    vec![
                        Tok::Space(" ".into()),
                        Tok::Word("AS json_each(value)".into()),
                    ],
                ),
            }
            self.insert(
                close,
                vec![Tok::Sym(")"), Tok::Sym("::"), Tok::Word("json".into())],
            );
            self.insert(open + 1, vec![Tok::Sym("(")]);
            i += 1;
        }
    }

    fn subquery_aliases(&mut self) {
        let mut opens: Vec<usize> = self.groups().into_iter().map(|g| g.0).collect();
        opens.sort_unstable_by(|a, b| b.cmp(a));
        for (n, open) in opens.into_iter().enumerate() {
            let Some(close) = self.close(open) else {
                continue;
            };
            let from = matches!(self.at(self.prev(open)), Some(Tok::Word(w)) if w == "FROM" || w == "JOIN");
            if !from || !word(self.at(self.next(open)), "SELECT") {
                continue;
            }
            let named =
                matches!(self.at(self.next(close)), Some(Tok::Word(w)) if w == "AS" || !upper(w));
            if !named {
                self.insert(
                    close + 1,
                    vec![Tok::Space(" ".into()), Tok::Word(format!("AS _q{n}"))],
                );
            }
        }
    }

    fn order_nulls(&mut self) {
        let not_null = not_null();
        let mut i = 0;
        while i < self.t.len() {
            let by = self.next(i);
            if !(word(self.t.get(i), "ORDER") && word(self.at(by), "BY")) {
                i += 1;
                continue;
            }
            let start = by.unwrap_or(i) + 1;
            let mut items: Vec<(usize, usize)> = Vec::new();
            let (mut depth, mut from, mut j) = (0i32, start, start);
            while j < self.t.len() {
                match &self.t[j] {
                    Tok::Sym("(") => depth += 1,
                    Tok::Sym(")") if depth == 0 => break,
                    Tok::Sym(")") => depth -= 1,
                    Tok::Sym(",") if depth == 0 => {
                        items.push((from, j));
                        from = j + 1;
                    }
                    Tok::Word(w) if depth == 0 && (w == "LIMIT" || w == "OFFSET") => break,
                    _ => {}
                }
                j += 1;
            }
            items.push((from, j));
            for (from, to) in items.into_iter().rev() {
                let sig: Vec<usize> = (from..to)
                    .filter(|&k| !matches!(self.t[k], Tok::Space(_)))
                    .collect();
                let Some(&last) = sig.last() else { continue };
                if sig.iter().any(|&k| word(self.t.get(k), "NULLS")) {
                    continue;
                }
                let desc = word(self.t.get(last), "DESC");
                let expr: Vec<&Tok> = sig
                    .iter()
                    .map(|&k| &self.t[k])
                    .filter(|t| !matches!(t, Tok::Word(w) if w == "ASC" || w == "DESC"))
                    .collect();
                let column = match expr.as_slice() {
                    [c] => name(c),
                    [_, Tok::Sym("."), c] => name(c),
                    _ => None,
                };
                if column.is_some_and(|c| not_null.contains(c.as_str())) {
                    continue;
                }
                self.insert(
                    last + 1,
                    vec![
                        Tok::Space(" ".into()),
                        Tok::Word(if desc { "NULLS LAST" } else { "NULLS FIRST" }.into()),
                    ],
                );
            }
            i += 1;
        }
    }

    /// The statement and the indexes of its array parameters.
    fn emit(&self) -> (String, Vec<usize>) {
        let mut out = String::new();
        let mut arrays = Vec::new();
        let mut calls: Vec<bool> = Vec::new();
        let mut n = 0;
        for (i, t) in self.t.iter().enumerate() {
            match t {
                Tok::Space(s) | Tok::Word(s) | Tok::Num(s) | Tok::Str(s) | Tok::Quoted(s) => {
                    out.push_str(s)
                }
                Tok::Sym(s) => {
                    if *s == "(" {
                        calls.push(matches!(self.at(self.prev(i)), Some(Tok::Word(w)) if w.eq_ignore_ascii_case("substr")));
                    } else if *s == ")" {
                        calls.pop();
                    }
                    out.push_str(s);
                }
                Tok::Param => {
                    n += 1;
                    if calls.last() == Some(&true) {
                        let _ = write!(out, "${n}::integer");
                    } else {
                        let _ = write!(out, "${n}");
                    }
                }
                Tok::Array(cast) => {
                    arrays.push(n);
                    n += 1;
                    let _ = write!(out, "${n}::text[]");
                    if !cast.is_empty() {
                        let _ = write!(out, "::{cast}[]");
                    }
                }
            }
        }
        (out, arrays)
    }
}

fn name(t: &Tok) -> Option<String> {
    match t {
        Tok::Word(w) => Some(w.clone()),
        Tok::Quoted(q) => Some(q.trim_matches('"').to_owned()),
        _ => None,
    }
}

/// Columns that are NOT NULL (or a primary key) in every table that has them.
fn not_null() -> &'static HashSet<String> {
    static SET: OnceLock<HashSet<String>> = OnceLock::new();
    SET.get_or_init(|| {
        let mut columns: HashMap<String, bool> = HashMap::new();
        let mut note = |name: &str, nn: bool| {
            *columns.entry(name.to_owned()).or_insert(true) &= nn;
        };
        for statement in OBJ_SCHEMA.iter().filter(|s| s.starts_with("CREATE TABLE")) {
            let (Some(open), Some(close)) = (statement.find('('), statement.rfind(')')) else {
                continue;
            };
            let body = &statement[open + 1..close];
            let mut defs = Vec::new();
            let (mut depth, mut from) = (0, 0);
            for (i, c) in body.char_indices() {
                match c {
                    '(' => depth += 1,
                    ')' => depth -= 1,
                    ',' if depth == 0 => {
                        defs.push(body[from..i].trim());
                        from = i + 1;
                    }
                    _ => {}
                }
            }
            defs.push(body[from..].trim());
            let mut keys: Vec<&str> = Vec::new();
            let mut own: Vec<(&str, bool)> = Vec::new();
            for def in defs {
                if let Some(rest) = def.strip_prefix("PRIMARY KEY") {
                    keys.extend(
                        rest.trim_matches(|c: char| c == ' ' || c == '(' || c == ')')
                            .split(',')
                            .map(str::trim),
                    );
                } else if let Some(col) = def.split_whitespace().next() {
                    own.push((col, def.contains("NOT NULL") || def.contains("PRIMARY KEY")));
                }
            }
            for (col, nn) in own {
                note(col, nn || keys.contains(&col));
            }
        }
        for (_, column, kind) in OBJ_COLUMNS {
            note(column, kind.contains("NOT NULL"));
        }
        columns
            .into_iter()
            .filter(|(_, nn)| *nn)
            .map(|(c, _)| c)
            .collect()
    })
}

/// The PostgreSQL form of an engine statement: `$n` placeholders, `json_each` as `json_array_elements_text` (its `value`
/// column kept), `IFNULL` as `COALESCE`, `IS [NOT] ?` as `IS [NOT] DISTINCT FROM`, `INSERT OR IGNORE` as `ON CONFLICT DO
/// NOTHING`, `CAST(x AS REAL)` as double precision, SQLite's boolean idioms as integers or booleans where each is used,
/// `ORDER BY` with SQLite's null placement, and an alias for each subquery in `FROM`. `x [NOT] IN (SELECT value FROM
/// json_each(?))` becomes `x = ANY(?)` (`x <> ALL(?)`) over a `text[]` parameter, bound from the JSON array the engine
/// passes. DDL passes unchanged.
pub fn rewrite(statement: &str) -> String {
    rewritten(statement).0
}

/// [`rewrite`], with the indexes of the parameters to bind as arrays.
fn rewritten(statement: &str) -> (String, Vec<usize>) {
    let mut sql = Sql {
        t: tokens(statement),
    };
    let first = (0..sql.t.len()).find(|&i| !matches!(sql.t[i], Tok::Space(_)));
    if matches!(sql.at(first), Some(Tok::Word(w)) if ["CREATE", "ALTER", "DROP"].contains(&w.as_str()))
    {
        return (statement.to_owned(), Vec::new());
    }
    sql.insert_or_ignore();
    sql.local();
    sql.sum_conditions();
    sql.conditions_as_values();
    sql.in_arrays();
    sql.json_each();
    sql.subquery_aliases();
    sql.order_nulls();
    sql.emit()
}

#[cfg(test)]
mod tests {
    use super::*;
    use scp_core::protocol::ErrorCode;

    #[tokio::test]
    async fn pool_budget_preserves_idle_settings_and_room_for_outside_statements() {
        let idle = std::time::Duration::from_secs(60);
        for (max, readers) in [
            (1, None),
            (2, Some(1)),
            (3, Some(1)),
            (4, Some(2)),
            (8, Some(6)),
        ] {
            for min in 0..=max {
                let pool = PgPoolOptions::new()
                    .max_connections(max)
                    .min_connections(min)
                    .idle_timeout(idle)
                    .connect_lazy_with(PgConnectOptions::new_without_pgpass());
                let store = PostgresObjStore::from_pool(pool);
                let writer = store.writer.options();
                let general = store.pool.options();
                assert_eq!(writer.get_max_connections(), 1);
                assert_eq!(writer.get_min_connections(), min.min(1));
                assert_eq!(writer.get_idle_timeout(), Some(idle));
                assert_eq!(general.get_max_connections(), (max - 1).max(1));
                let general_min = general.get_min_connections();
                if max == 1 {
                    assert_eq!(general_min, min);
                } else {
                    assert_eq!(writer.get_min_connections() + general_min, min);
                }
                assert_eq!(general.get_idle_timeout(), Some(idle));
                assert_eq!(
                    store.readers.as_ref().map(Semaphore::available_permits),
                    readers
                );
            }
        }
    }

    #[tokio::test]
    async fn losing_the_writer_before_rollback_keeps_the_refusal() {
        let Some(url) = crate::engine::support::pg_url() else {
            eprintln!("skip PostgreSQL: neither SCP_TEST_PG_URL nor SCP_RELAY_TEST_PG is set");
            return;
        };
        let store = PostgresObjStore::connect(&url).await.unwrap();
        let result = store
            .transaction(Box::pin(async {
                let tx = store.current().unwrap();
                let conn = tx.lock().await.conn.take().unwrap();
                conn.close().await.unwrap();
                Err(RelayError::new(ErrorCode::InvalidParams, "refused"))
            }))
            .await;
        assert_eq!(
            result.unwrap_err(),
            RelayError::new(ErrorCode::InvalidParams, "refused")
        );
        store
            .transaction(Box::pin(async { Ok(Value::Null) }))
            .await
            .unwrap();
        store.close().await;
    }
}
