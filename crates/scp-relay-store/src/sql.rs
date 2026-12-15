use crate::*;
use scp_core::protocol::LIMITS;
use serde::de::DeserializeOwned;
use sqlx::{
    Row,
    postgres::PgPoolOptions,
    sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions},
};
use std::{collections::BTreeSet, str::FromStr, time::Duration};

/// SQLite backend with WAL, foreign keys, and a five second busy timeout.
/// In-memory stores use one connection. File stores permit concurrent readers.
pub struct SqliteStore {
    db: Database,
    /// an in-memory store's database lives while a connection to it is open: this one keeps it when the pool closes its own
    _keep: Option<std::sync::Mutex<sqlx::SqliteConnection>>,
}
/// PostgreSQL backend using a connection pool and transactional migrations.
pub struct PostgresStore {
    db: Database,
}
enum Database {
    Sqlite(sqlx::SqlitePool),
    Postgres(sqlx::PgPool),
}
enum Transaction {
    Sqlite(Tx<sqlx::Sqlite>),
    Postgres(Tx<sqlx::Postgres>),
}
#[derive(Default)]
struct HolderChanges {
    removed: bool,
    mirror_resets: BTreeMap<String, (i64, String)>,
}
/// A transaction on a pooled connection. Dropped before its `COMMIT` returned, as when the call running it is cancelled, it
/// closes the connection instead of returning it to the pool, so the database rolls the transaction back and releases its
/// locks, and no later caller is handed a connection with the transaction still open.
struct Tx<DB: sqlx::Database> {
    conn: sqlx::pool::PoolConnection<DB>,
    open: bool,
}
macro_rules! tx_impl {
    ($db:ty) => {
        impl Tx<$db> {
            async fn begin(pool: &sqlx::Pool<$db>, statement: &'static str) -> Result<Self> {
                #[cfg(test)]
                testsuite::record_sql(statement);
                let mut tx = Self {
                    conn: pool.acquire().await.map_err(err)?,
                    open: true,
                };
                sqlx::query(statement)
                    .execute(&mut *tx.conn)
                    .await
                    .map_err(err)?;
                Ok(tx)
            }
            async fn commit(mut self) -> std::result::Result<(), sqlx::Error> {
                #[cfg(test)]
                testsuite::record_sql("COMMIT");
                sqlx::query("COMMIT").execute(&mut *self.conn).await?;
                self.open = false;
                Ok(())
            }
        }
    };
}
tx_impl!(sqlx::Sqlite);
tx_impl!(sqlx::Postgres);
impl<DB: sqlx::Database> std::ops::Deref for Tx<DB> {
    type Target = DB::Connection;
    fn deref(&self) -> &DB::Connection {
        &self.conn
    }
}
impl<DB: sqlx::Database> std::ops::DerefMut for Tx<DB> {
    fn deref_mut(&mut self) -> &mut DB::Connection {
        &mut self.conn
    }
}
impl<DB: sqlx::Database> Drop for Tx<DB> {
    fn drop(&mut self) {
        if self.open {
            self.conn.close_on_drop();
        }
    }
}
enum DataRow {
    Sqlite(sqlx::sqlite::SqliteRow),
    Postgres(sqlx::postgres::PgRow),
}
#[derive(Clone)]
enum Bind {
    Text(Option<String>),
    Int(Option<i64>),
}
impl From<&str> for Bind {
    fn from(v: &str) -> Self {
        Self::Text(Some(v.to_owned()))
    }
}
impl From<&String> for Bind {
    fn from(v: &String) -> Self {
        Self::from(v.as_str())
    }
}
impl From<i64> for Bind {
    fn from(v: i64) -> Self {
        Self::Int(Some(v))
    }
}
impl From<Option<i64>> for Bind {
    fn from(v: Option<i64>) -> Self {
        Self::Int(v)
    }
}
impl From<&Option<String>> for Bind {
    fn from(v: &Option<String>) -> Self {
        Self::Text(v.clone())
    }
}
macro_rules! args { ($($v:expr),* $(,)?) => { vec![$(Bind::from($v)),*] }; }
mod contacts;
fn err(e: sqlx::Error) -> StoreError {
    if let sqlx::Error::Database(d) = &e
        && (d.is_unique_violation() || d.is_foreign_key_violation() || d.is_check_violation())
    {
        return StoreError::Conflict;
    }
    StoreError::Backend(e.to_string())
}
fn json<T: Serialize>(v: &T) -> Result<String> {
    serde_json::to_string(v).map_err(|e| StoreError::Backend(e.to_string()))
}
fn claim_binding(m: &Machine) -> Result<String> {
    let owner = (&m.token_id, &m.actor_id, &m.user_id);
    json(&(owner, &m.binding, m.created_at))
}
fn valid(v: &str) -> Result<()> {
    serde_json::from_str::<serde_json::Value>(v)
        .map(|_| ())
        .map_err(|_| StoreError::Conflict)
}
fn placeholders(first: usize, count: usize) -> String {
    (first..first + count)
        .map(|i| format!("${i}"))
        .collect::<Vec<_>>()
        .join(",")
}
// At most 991 parameters, including the account.
const ENDPOINT_BATCH: usize = 90;

/// Existing rows can take new metadata in one statement. Misses need the
/// locked replacement path, including when previously removed ids are reused.
fn refresh_endpoints(sqlite: bool, a: &str, rows: &[Endpoint]) -> Result<(String, Vec<Bind>)> {
    let mut args = args![a];
    let mut values = Vec::with_capacity(rows.len());
    for e in rows {
        let fields: serde_json::Value =
            serde_json::from_str(&e.fields).map_err(|_| StoreError::Conflict)?;
        values.push(format!("({})", placeholders(args.len() + 1, 11)));
        args.extend(args![
            &e.id,
            &e.machine,
            &e.handle,
            &e.kind,
            &e.token_hash,
            e.created_at,
            e.last_seen,
            &json(e)?,
            &e.fields,
            &json(&fields["auth"])?,
            &json(&fields["incarnation"])?,
        ]);
    }
    // SQLite takes the first duplicate key, serde takes the last. Leave ambiguous
    // keys and escapes to serde. PostgreSQL's JSON operators cannot decode NUL.
    let same = if sqlite {
        r"instr(fields,'\u')=0
         AND COALESCE(fields -> '$.auth','null')=new_auth
         AND COALESCE(fields -> '$.incarnation','null')=new_incarnation
         AND json_type(json_remove(fields,'$.auth'),'$.auth') IS NULL
         AND json_type(json_remove(fields,'$.incarnation'),'$.incarnation') IS NULL"
    } else {
        r"CASE WHEN strpos(fields,E'\\u0000')=0 THEN
           COALESCE((fields::json->'auth')::text,'null')=new_auth
           AND COALESCE((fields::json->'incarnation')::text,'null')=new_incarnation
         ELSE false END"
    };
    let sql = format!(
        "WITH incoming(new_id,new_machine,new_handle,new_kind,new_token,new_created,
                       new_seen,new_payload,new_fields,new_auth,new_incarnation) AS (VALUES {})
         UPDATE endpoints SET last_seen=CAST(new_seen AS BIGINT),payload=new_payload,fields=new_fields
         FROM incoming WHERE account_id=$1 AND id=new_id AND machine=new_machine
         AND handle=new_handle AND kind=new_kind AND created_at=CAST(new_created AS BIGINT)
         AND (token_hash=new_token OR (token_hash IS NULL AND new_token IS NULL))
         AND (fields=new_fields OR ({same}))",
        values.join(",")
    );
    Ok((sql, args))
}
fn parse<T: DeserializeOwned>(s: &str) -> Result<T> {
    serde_json::from_str(s).map_err(|e| StoreError::Backend(e.to_string()))
}
fn delivery(r: &DataRow) -> Result<Delivery> {
    Ok(Delivery {
        seq: r.int("seq")?,
        message_id: r.text("message_id")?,
        endpoint: r.text("endpoint")?,
        expires_at: r.int("expires_at")?,
        acked_at: r.optional_int("acked_at")?,
        rejected_at: r.optional_int("rejected_at")?,
        rejection: r.optional_text("rejection")?,
        state: r.text("state")?,
    })
}
fn sender_tree(sqlite: bool) -> &'static str {
    if sqlite {
        "s.machine || '/' || COALESCE(json_extract(s.fields,'$.tree'),s.handle)"
    } else {
        "s.machine || '/' || COALESCE(s.fields::json->>'tree',s.handle)"
    }
}
/// Snapshot both ends in the same statement for single sends and fan-out.
fn insert_pairs(sqlite: bool, local: bool, batch: bool) -> String {
    let input = match (sqlite, batch) {
        (_, false) => "VALUES($1,$2,$3,$4)",
        (true, true) => {
            "SELECT $1,json_extract(value,'$[0]'),json_extract(value,'$[1]'),json_extract(value,'$[2]') FROM json_each($2)"
        }
        (false, true) => {
            "SELECT $1,x->>0,x->>1,(x->>2)::bigint FROM jsonb_array_elements(CAST($2 AS jsonb)) AS t(x)"
        }
    };
    if local {
        return format!("INSERT INTO local_events(account_id,from_ep,to_ep,at) {input}");
    }
    let tree = sender_tree(sqlite);
    format!(
        "WITH p(account_id,from_ep,to_ep,at) AS ({input})
         INSERT INTO pair_events(account_id,from_ep,to_ep,at,from_tree,to_kind)
         SELECT p.account_id,p.from_ep,p.to_ep,p.at,{tree},t.kind FROM p
         LEFT JOIN endpoints s ON s.account_id=p.account_id AND s.id=p.from_ep
         LEFT JOIN endpoints t ON t.account_id=p.account_id AND t.id=p.to_ep"
    )
}
fn topic_row(r: &DataRow) -> Result<TopicRecord> {
    Ok(TopicRecord {
        id: r.text("id")?,
        name: r.text("name")?,
        owner: r.text("owner")?,
        access: r.text("access")?,
        publish: r.text("publish")?,
        retain: r.int("retain")?,
        seq: r.int("seq")?,
        created_at: r.int("created_at")?,
        last_at: r.optional_int("last_at")?,
        recent: r.text("recent")?,
    })
}
impl DataRow {
    fn text(&self, k: &str) -> Result<String> {
        match self {
            Self::Sqlite(r) => r.try_get(k),
            Self::Postgres(r) => r.try_get(k),
        }
        .map_err(err)
    }
    fn optional_text(&self, k: &str) -> Result<Option<String>> {
        match self {
            Self::Sqlite(r) => r.try_get(k),
            Self::Postgres(r) => r.try_get(k),
        }
        .map_err(err)
    }
    fn int(&self, k: &str) -> Result<i64> {
        match self {
            Self::Sqlite(r) => r.try_get(k),
            Self::Postgres(r) => r.try_get(k),
        }
        .map_err(err)
    }
    fn optional_int(&self, k: &str) -> Result<Option<i64>> {
        match self {
            Self::Sqlite(r) => r.try_get(k),
            Self::Postgres(r) => r.try_get(k),
        }
        .map_err(err)
    }
    fn payload<T: DeserializeOwned>(&self) -> Result<T> {
        parse(&self.text("payload")?)
    }
}
macro_rules! bound_query {
    ($sql:expr, $args:expr) => {{
        #[cfg(test)]
        testsuite::record_sql($sql);
        let mut q = sqlx::query($sql);
        for a in $args {
            q = match a {
                Bind::Text(v) => q.bind(v),
                Bind::Int(v) => q.bind(v),
            };
        }
        q
    }};
}
impl Database {
    async fn rows(&self, sql: &str, args: Vec<Bind>) -> Result<Vec<DataRow>> {
        match self {
            Self::Sqlite(p) => Ok(bound_query!(sql, args)
                .fetch_all(p)
                .await
                .map_err(err)?
                .into_iter()
                .map(DataRow::Sqlite)
                .collect()),
            Self::Postgres(p) => Ok(bound_query!(sql, args)
                .fetch_all(p)
                .await
                .map_err(err)?
                .into_iter()
                .map(DataRow::Postgres)
                .collect()),
        }
    }
    async fn execute(&self, sql: &str, args: Vec<Bind>) -> Result<u64> {
        match self {
            Self::Sqlite(p) => Ok(bound_query!(sql, args)
                .execute(p)
                .await
                .map_err(err)?
                .rows_affected()),
            Self::Postgres(p) => Ok(bound_query!(sql, args)
                .execute(p)
                .await
                .map_err(err)?
                .rows_affected()),
        }
    }
    async fn one<T: DeserializeOwned>(&self, sql: &str, args: Vec<Bind>) -> Result<Option<T>> {
        self.rows(sql, args)
            .await?
            .first()
            .map(DataRow::payload)
            .transpose()
    }
    async fn all<T: DeserializeOwned>(&self, sql: &str, args: Vec<Bind>) -> Result<Vec<T>> {
        self.rows(sql, args)
            .await?
            .iter()
            .map(DataRow::payload)
            .collect()
    }
    async fn begin(&self, key: &str) -> Result<Transaction> {
        match self {
            Self::Sqlite(p) => Ok(Transaction::Sqlite(
                Tx::<sqlx::Sqlite>::begin(p, "BEGIN IMMEDIATE").await?,
            )),
            Self::Postgres(p) => Transaction::begin_postgres(p, key, "BEGIN").await,
        }
    }
    async fn migrate(&self) -> Result<()> {
        let mut tx = self.begin("scp-relay-migrations").await?;
        tx.execute("CREATE TABLE IF NOT EXISTS relay_migrations (name TEXT PRIMARY KEY, at BIGINT NOT NULL)",vec![]).await?;
        let migrations = match self {
            Self::Sqlite(_) => [
                (
                    "0001_init",
                    include_str!("../migrations/sqlite/0001_init.sql"),
                ),
                (
                    "0002_query_fields",
                    include_str!("../migrations/sqlite/0002_query_fields.sql"),
                ),
                (
                    "0003_open_deliveries",
                    include_str!("../migrations/sqlite/0003_open_deliveries.sql"),
                ),
                (
                    "0004_contacts",
                    include_str!("../migrations/sqlite/0004_contacts.sql"),
                ),
                (
                    "0005_revocations",
                    include_str!("../migrations/sqlite/0005_revocations.sql"),
                ),
                (
                    "0006_judge",
                    include_str!("../migrations/sqlite/0006_judge.sql"),
                ),
                (
                    "0007_xinbox_endpoint_ids",
                    include_str!("../migrations/sqlite/0007_xinbox_endpoint_ids.sql"),
                ),
                (
                    "0008_topics",
                    include_str!("../migrations/sqlite/0008_topics.sql"),
                ),
                (
                    "0009_pair_tree",
                    include_str!("../migrations/sqlite/0009_pair_tree.sql"),
                ),
                (
                    "0010_claim_member",
                    include_str!("../migrations/sqlite/0010_claim_member.sql"),
                ),
            ],
            Self::Postgres(_) => [
                (
                    "0001_init",
                    include_str!("../migrations/postgres/0001_init.sql"),
                ),
                (
                    "0002_query_fields",
                    include_str!("../migrations/postgres/0002_query_fields.sql"),
                ),
                (
                    "0003_open_deliveries",
                    include_str!("../migrations/postgres/0003_open_deliveries.sql"),
                ),
                (
                    "0004_contacts",
                    include_str!("../migrations/postgres/0004_contacts.sql"),
                ),
                (
                    "0005_revocations",
                    include_str!("../migrations/postgres/0005_revocations.sql"),
                ),
                (
                    "0006_judge",
                    include_str!("../migrations/postgres/0006_judge.sql"),
                ),
                (
                    "0007_xinbox_endpoint_ids",
                    include_str!("../migrations/postgres/0007_xinbox_endpoint_ids.sql"),
                ),
                (
                    "0008_topics",
                    include_str!("../migrations/postgres/0008_topics.sql"),
                ),
                (
                    "0009_pair_tree",
                    include_str!("../migrations/postgres/0009_pair_tree.sql"),
                ),
                (
                    "0010_claim_member",
                    include_str!("../migrations/postgres/0010_claim_member.sql"),
                ),
            ],
        };
        for (name, sql) in migrations {
            if tx
                .rows(
                    "SELECT name FROM relay_migrations WHERE name=$1",
                    args![name],
                )
                .await?
                .is_empty()
            {
                for statement in sql.split(';').filter(|s| !s.trim().is_empty()) {
                    tx.execute(statement, vec![]).await?;
                }
                tx.execute(
                    "INSERT INTO relay_migrations(name,at) VALUES($1,$2)",
                    args![name, 0_i64],
                )
                .await?;
            }
        }
        let stale = tx.stale_claims(None).await?;
        let Self::Postgres(pool) = self else {
            tx.reconcile_claims(stale).await?;
            return tx.commit().await;
        };
        tx.commit().await?;

        let accounts: BTreeSet<_> = stale.into_iter().map(|(a, _)| a).collect();
        // The recheck needs a fresh snapshot after waiting for the hub writer's lock.
        let begin = "BEGIN ISOLATION LEVEL READ COMMITTED";
        for a in accounts {
            let mut tx = Transaction::begin_postgres(pool, &a, begin).await?;
            let stale = tx.stale_claims(Some(&a)).await?;
            tx.reconcile_claims(stale).await?;
            tx.commit().await?;
        }
        Ok(())
    }
    async fn lookup(&self, column: &str, value: &str, now: i64) -> Result<CredentialLookup> {
        let row: Option<Credential> = self
            .one(
                &format!("SELECT payload FROM credentials WHERE {column}=$1"),
                args![value],
            )
            .await?;
        let Some(c) = row else {
            return Ok(CredentialLookup::Invalid);
        };
        if c.revoked_at.is_some() {
            return Ok(CredentialLookup::Revoked);
        }
        if c.expires_at.is_some_and(|at| at <= now) {
            return Ok(CredentialLookup::Expired);
        }
        let a: Option<Account> = self
            .one(
                "SELECT payload FROM accounts WHERE id=$1",
                args![&c.account_id],
            )
            .await?;
        let m: Option<Member> = self
            .one(
                "SELECT payload FROM members WHERE account_id=$1 AND id=$2",
                args![&c.account_id, &c.member_id],
            )
            .await?;
        match (a, m) {
            (Some(account), Some(member)) => Ok(CredentialLookup::Active(Box::new(Identity {
                credential: c,
                account,
                member,
            }))),
            _ => Ok(CredentialLookup::Revoked),
        }
    }
}
const KEEP_JUDGED: &str = "INSERT INTO judge_sent(account_id,from_ep,client_id,fingerprint,result,created_at) VALUES($1,$2,$3,$4,$5,$6) ON CONFLICT(account_id,from_ep,client_id) DO UPDATE SET fingerprint=excluded.fingerprint,result=excluded.result,created_at=excluded.created_at";

const OBJECTIVE_RECIPIENT: &str = "SELECT e.machine,e.handle,e.fields,e.claim_member,e.created_at,
       m.payload AS binding,t.at AS revoked,h.payload AS holder_at,b.payload AS binding_at
FROM endpoints e
LEFT JOIN machines m ON m.account_id=e.account_id AND m.name=e.machine
LEFT JOIN machine_tombstones t ON t.account_id=e.account_id AND t.name=e.machine
LEFT JOIN hub_state h ON h.account_id=e.account_id AND h.key='obj_holder:' || e.id
LEFT JOIN hub_state b ON b.account_id=e.account_id AND b.key='obj_binding:' || e.machine
WHERE e.account_id=$1 AND e.id=$2";

fn objective_recipient(endpoint: &str, rows: &[DataRow]) -> Result<ObjectiveRecipient> {
    let mut recipient = ObjectiveRecipient {
        endpoint: endpoint.into(),
        address: None,
        binding: None,
        member: None,
        changed_at: None,
    };
    let Some(row) = rows.first() else {
        return Ok(recipient);
    };
    recipient.address = Some((row.text("machine")?, row.text("handle")?));
    let mut at = row.int("created_at")?;
    if let Some(payload) = row.optional_text("binding")? {
        let mut machine: Machine = parse(&payload)?;
        let fields: serde_json::Value = parse(&row.text("fields")?)?;
        if fields["auth"] != "account"
            || row.optional_text("claim_member")?.as_ref() == Some(&machine.actor_id)
        {
            recipient.member = Some(machine.actor_id.clone());
        }
        at = at.max(machine.created_at);
        machine.last_seen = None;
        recipient.binding = Some(machine);
    } else if let Some(revoked) = row.optional_int("revoked")? {
        at = at.max(revoked);
    }
    for key in ["holder_at", "binding_at"] {
        if let Some(value) = row.optional_text(key)? {
            at = at.max(value.parse().unwrap_or(i64::MAX));
        }
    }
    recipient.changed_at = Some(at);
    Ok(recipient)
}

fn delivery_sequences(result: &mut serde_json::Value, deliveries: &[Delivery]) {
    if let Some(values) = result
        .get_mut("deliveries")
        .and_then(serde_json::Value::as_array_mut)
    {
        for (value, delivery) in values.iter_mut().zip(deliveries) {
            value["seq"] = serde_json::json!(delivery.seq);
        }
    }
}

impl Transaction {
    async fn begin_postgres(pool: &sqlx::PgPool, key: &str, begin: &'static str) -> Result<Self> {
        let mut tx = Self::Postgres(Tx::<sqlx::Postgres>::begin(pool, begin).await?);
        tx.rows(
            "SELECT pg_advisory_xact_lock(hashtextextended($1, 0))",
            args![key],
        )
        .await?;
        Ok(tx)
    }
    async fn purge_device_codes(&mut self, now: i64) -> Result<u64> {
        self.execute(
            "DELETE FROM device_codes WHERE expires_at<=$1 OR state='redeemed'",
            args![now],
        )
        .await
    }
    async fn texts(&mut self, sql: &str, args: Vec<Bind>, column: &str) -> Result<Vec<String>> {
        self.rows(sql, args)
            .await?
            .iter()
            .map(|r| r.text(column))
            .collect()
    }
    /// Delete these messages where no delivery and no topic's retained mail holds them any longer.
    async fn drop_orphans(&mut self, a: &str, ids: &[String]) -> Result<()> {
        if ids.is_empty() {
            return Ok(());
        }
        let list = serde_json::to_string(ids).map_err(|e| StoreError::Backend(e.to_string()))?;
        let within = match self {
            Self::Sqlite(_) => "IN (SELECT value FROM json_each($2))",
            Self::Postgres(_) => {
                "= ANY(ARRAY(SELECT jsonb_array_elements_text(CAST($2 AS jsonb))))"
            }
        };
        self.execute(&format!("DELETE FROM messages WHERE account_id=$1 AND id {within} AND NOT EXISTS (SELECT 1 FROM deliveries d WHERE d.account_id=$1 AND d.message_id=messages.id) AND NOT EXISTS (SELECT 1 FROM topic_retained t WHERE t.account_id=$1 AND t.message_id=messages.id)"), args![a, &list]).await?;
        Ok(())
    }
    /// Insert one message's deliveries in one statement, returning each one's seq in order.
    async fn insert_deliveries(
        &mut self,
        a: &str,
        message: &str,
        ds: &[NewDelivery],
    ) -> Result<Vec<i64>> {
        for d in ds {
            valid(&d.state)?;
        }
        let unique = ds
            .iter()
            .map(|d| &d.endpoint)
            .collect::<std::collections::HashSet<_>>()
            .len()
            == ds.len();
        if ds.len() < 2 || !unique {
            let mut seqs = Vec::with_capacity(ds.len());
            for d in ds {
                let rows = self.rows("INSERT INTO deliveries(account_id,message_id,endpoint,expires_at,state) VALUES($1,$2,$3,$4,$5) RETURNING seq",args![a,message,&d.endpoint,d.expires_at,&d.state]).await?;
                seqs.push(rows.first().ok_or(StoreError::NotFound)?.int("seq")?);
            }
            return Ok(seqs);
        }
        let list = serde_json::to_string(
            &ds.iter()
                .map(|d| serde_json::json!({"e":d.endpoint,"x":d.expires_at,"s":d.state}))
                .collect::<Vec<_>>(),
        )
        .map_err(|e| StoreError::Backend(e.to_string()))?;
        let sql = match self {
            Self::Sqlite(_) => {
                "INSERT INTO deliveries(account_id,message_id,endpoint,expires_at,state) SELECT $1,$2,json_extract(value,'$.e'),json_extract(value,'$.x'),json_extract(value,'$.s') FROM json_each($3) ORDER BY key RETURNING seq,endpoint"
            }
            Self::Postgres(_) => {
                "INSERT INTO deliveries(account_id,message_id,endpoint,expires_at,state) SELECT $1,$2,x->>'e',(x->>'x')::bigint,x->>'s' FROM jsonb_array_elements(CAST($3 AS jsonb)) WITH ORDINALITY AS t(x,n) ORDER BY n RETURNING seq,endpoint"
            }
        };
        let mut seqs = std::collections::HashMap::new();
        for row in self.rows(sql, args![a, message, &list]).await? {
            seqs.insert(row.text("endpoint")?, row.int("seq")?);
        }
        ds.iter()
            .map(|d| seqs.get(&d.endpoint).copied().ok_or(StoreError::NotFound))
            .collect()
    }
    async fn endpoint_replacements<'e>(
        &mut self,
        a: &str,
        rows: &'e [Endpoint],
        unique: bool,
    ) -> Result<Vec<&'e Endpoint>> {
        if !unique {
            for e in rows {
                valid(&e.fields)?;
            }
            return Ok(rows.iter().collect());
        }
        let mut replacements = Vec::new();
        for chunk in rows.chunks(ENDPOINT_BATCH) {
            let (mut sql, args) = refresh_endpoints(matches!(self, Self::Sqlite(_)), a, chunk)?;
            if let [e] = chunk {
                if self.execute(&sql, args).await? == 0 {
                    replacements.push(e);
                }
                continue;
            }
            sql.push_str(" RETURNING id");
            let updated: std::collections::HashSet<_> =
                self.texts(&sql, args, "id").await?.into_iter().collect();
            replacements.extend(chunk.iter().filter(|e| !updated.contains(&e.id)));
        }
        Ok(replacements)
    }
    async fn upsert_endpoints(&mut self, a: &str, rows: &[&Endpoint], unique: bool) -> Result<()> {
        // PostgreSQL cannot update the same id twice in a single INSERT.
        for chunk in rows.chunks(if unique { ENDPOINT_BATCH } else { 1 }) {
            let mut args = Vec::with_capacity(chunk.len() * 10);
            let mut values = Vec::with_capacity(chunk.len());
            for e in chunk {
                values.push(format!("({})", placeholders(args.len() + 1, 10)));
                args.extend(args![
                    a,
                    &e.id,
                    &e.machine,
                    &e.handle,
                    &e.kind,
                    &e.token_hash,
                    e.created_at,
                    e.last_seen,
                    &json(e)?,
                    &e.fields,
                ]);
            }
            let sql = format!(
                "INSERT INTO endpoints(account_id,id,machine,handle,kind,token_hash,created_at,last_seen,payload,fields)
                 VALUES {} ON CONFLICT(account_id,id) DO UPDATE SET machine=excluded.machine,
                 handle=excluded.handle,kind=excluded.kind,token_hash=excluded.token_hash,
                 created_at=excluded.created_at,last_seen=excluded.last_seen,payload=excluded.payload,
                 fields=excluded.fields",
                values.join(",")
            );
            self.execute(&sql, args).await?;
        }
        Ok(())
    }
    async fn record_binding_change(&mut self, a: &str, name: &str, at: i64) -> Result<()> {
        self.execute(
            "INSERT INTO hub_state(account_id,key,payload) VALUES($1,$2,$3)
             ON CONFLICT(account_id,key) DO UPDATE SET payload=excluded.payload
             WHERE CAST(hub_state.payload AS BIGINT)<CAST(excluded.payload AS BIGINT)",
            args![a, &format!("obj_binding:{name}"), &at.to_string()],
        )
        .await?;
        Ok(())
    }
    // Older writers replace the binding and claim token but leave claim_member intact.
    async fn stale_claims(&mut self, account: Option<&str>) -> Result<Vec<(String, Machine)>> {
        let rows = self
            .rows(
                "SELECT m.account_id,m.payload,s.payload AS recorded FROM machines m
                 LEFT JOIN hub_state s ON s.account_id=m.account_id AND s.key='obj_bound:' || m.name
                 WHERE ($1 IS NULL OR m.account_id=$1)
                 AND EXISTS (SELECT 1 FROM endpoints e WHERE e.account_id=m.account_id
                   AND e.machine=m.name AND e.claim_member IS NOT NULL)",
                args![&account.map(str::to_owned)],
            )
            .await?;
        let mut stale = Vec::new();
        for row in rows {
            let m: Machine = row.payload()?;
            if row.optional_text("recorded")? != Some(claim_binding(&m)?) {
                stale.push((row.text("account_id")?, m));
            }
        }
        Ok(stale)
    }
    async fn reconcile_claims(&mut self, stale: Vec<(String, Machine)>) -> Result<()> {
        for (a, m) in stale {
            // A replacement can preserve created_at. Use the latest possible change time.
            let at = m.last_seen.unwrap_or(m.created_at).max(m.created_at);
            self.record_binding_change(&a, &m.name, at).await?;
            let ids = self
                .texts(
                    "UPDATE endpoints SET claim_member=NULL WHERE account_id=$1 AND machine=$2
                     AND claim_member IS NOT NULL RETURNING id",
                    args![&a, &m.name],
                    "id",
                )
                .await?;
            for id in ids {
                self.drop_objective_mail(&a, &id, at, "reclaim").await?;
            }
        }
        Ok(())
    }
    /// All holder writes run under the account lock, before any general inbox cleanup.
    async fn change_holders(&mut self, a: &str, changes: &HubWrite) -> Result<HolderChanges> {
        if changes.purge {
            self.execute("DELETE FROM endpoints WHERE account_id=$1", args![a])
                .await?;
            self.execute("DELETE FROM machines WHERE account_id=$1", args![a])
                .await?;
        }
        let mut result = HolderChanges::default();
        let mut bindings = BTreeMap::new();
        for name in &changes.remove_machines {
            let rows = self
                .rows(
                    "DELETE FROM machines WHERE account_id=$1 AND name=$2
                     RETURNING COALESCE(last_seen,created_at) AS seen",
                    args![a, name],
                )
                .await?;
            if let Some(row) = rows.first() {
                result.removed = true;
                let at = if let Some(tomb) = changes.tombstones.iter().find(|t| t.name == *name) {
                    bindings.entry(name).or_insert(tomb.at);
                    tomb.at
                } else {
                    changes.holder_at.unwrap_or(row.int("seen")?)
                };
                self.record_binding_change(a, name, at).await?;
                self.execute(
                    "DELETE FROM hub_state WHERE account_id=$1 AND key=$2",
                    args![a, &format!("obj_bound:{name}")],
                )
                .await?;
            }
        }
        for m in &changes.machines {
            let payload = json(m)?;
            let refreshed = self
                .execute(
                    "UPDATE machines SET kind=$1,created_at=$2,last_seen=$3,payload=$4
                     WHERE account_id=$5 AND name=$6 AND token_id=$7 AND actor_id=$8 AND user_id=$9",
                    args![
                        &m.kind,
                        m.created_at,
                        m.last_seen,
                        &payload,
                        a,
                        &m.name,
                        &m.token_id,
                        &m.actor_id,
                        &m.user_id,
                    ],
                )
                .await?;
            if refreshed == 0 || !changes.claim_members.is_empty() {
                self.execute(
                    "INSERT INTO hub_state(account_id,key,payload) VALUES($1,$2,$3)
                     ON CONFLICT(account_id,key) DO UPDATE SET payload=excluded.payload",
                    args![a, &format!("obj_bound:{}", m.name), &claim_binding(m)?],
                )
                .await?;
            }
            if refreshed == 0 {
                let at = changes.holder_at.or(m.last_seen).unwrap_or(m.created_at);
                self.record_binding_change(a, &m.name, at).await?;
                bindings.entry(&m.name).or_insert(at);
                self.execute("INSERT INTO machines(account_id,name,token_id,actor_id,user_id,kind,created_at,last_seen,payload) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9) ON CONFLICT(account_id,name) DO UPDATE SET token_id=excluded.token_id,actor_id=excluded.actor_id,user_id=excluded.user_id,kind=excluded.kind,created_at=excluded.created_at,last_seen=excluded.last_seen,payload=excluded.payload",args![a,&m.name,&m.token_id,&m.actor_id,&m.user_id,&m.kind,m.created_at,m.last_seen,&payload]).await?;
            }
            self.execute(
                "DELETE FROM machine_tombstones WHERE account_id=$1 AND name=$2",
                args![a, &m.name],
            )
            .await?;
        }
        for v in &changes.tombstones {
            self.execute("INSERT INTO machine_tombstones(account_id,name,at,payload,actor_id,user_id) VALUES($1,$2,$3,$4,$5,$6) ON CONFLICT(account_id,name) DO UPDATE SET at=excluded.at,payload=excluded.payload,actor_id=excluded.actor_id,user_id=excluded.user_id",args![a,&v.name,v.at,&json(v)?,&v.actor_id,&v.user_id]).await?;
        }
        let mut binding_drops = Vec::new();
        for (name, at) in bindings {
            let ids = self
                .texts(
                    "SELECT e.id FROM endpoints e WHERE e.account_id=$1 AND e.machine=$2
                     AND EXISTS (SELECT 1 FROM deliveries d WHERE d.account_id=e.account_id AND d.endpoint=e.id)",
                    args![a, name],
                    "id",
                )
                .await?;
            binding_drops.extend(ids.into_iter().map(|id| (id, at, "reclaim")));
        }
        for id in &changes.remove_endpoints {
            result.removed |= self
                .execute(
                    "DELETE FROM endpoints WHERE account_id=$1 AND id=$2",
                    args![a, id],
                )
                .await?
                > 0;
        }
        let mut ids = std::collections::HashSet::new();
        let unique =
            changes.endpoints.len() < 2 || changes.endpoints.iter().all(|e| ids.insert(&e.id));
        let replacements = self
            .endpoint_replacements(a, &changes.endpoints, unique)
            .await?;
        if replacements.is_empty()
            && changes.claim_members.is_empty()
            && changes.adopt_claims.is_empty()
            && binding_drops.is_empty()
        {
            return Ok(result);
        }
        let claims: std::collections::HashSet<_> =
            changes.claim_members.iter().map(|(id, _)| id).collect();
        let mut implicit = Vec::new();
        let adopting: std::collections::HashSet<_> =
            changes.adopt_claims.iter().map(|(id, _, _)| id).collect();
        // Free names before upserts so a transaction can swap them.
        let mut previous = BTreeMap::new();
        for chunk in replacements.chunks(500) {
            let marks = placeholders(3, chunk.len());
            let mut args = args![a, "\u{1}"];
            args.extend(chunk.iter().map(|e| Bind::from(&e.id)));
            let sql = format!(
                "UPDATE endpoints SET handle=$2 || id WHERE account_id=$1 AND id IN ({marks})
                 RETURNING id,machine,kind,token_hash,fields"
            );
            for row in self.rows(&sql, args).await? {
                previous.insert(row.text("id")?, row);
            }
        }
        // Deliveries have no foreign key to endpoints. Only reused ids with
        // mail need cleanup when a mirror inserts a whole part at once.
        let missing: Vec<_> = replacements
            .iter()
            .filter(|e| !previous.contains_key(&e.id))
            .map(|e| &e.id)
            .collect();
        let mut queued = std::collections::HashSet::new();
        if missing.len() > 1 {
            for chunk in missing.chunks(500) {
                let marks = placeholders(2, chunk.len());
                let mut args = args![a];
                args.extend(chunk.iter().copied().map(Bind::from));
                let sql = format!(
                    "SELECT DISTINCT endpoint FROM deliveries WHERE account_id=$1 AND endpoint IN ({marks})"
                );
                queued.extend(self.texts(&sql, args, "endpoint").await?);
            }
        }
        let mut drops = Vec::new();
        for e in &replacements {
            let at = changes.holder_at.or(e.last_seen).unwrap_or(e.created_at);
            let Some(row) = previous.get(&e.id) else {
                if missing.len() == 1 || queued.contains(&e.id) {
                    drops.push((e.id.clone(), at, "reclaim"));
                }
                continue;
            };
            if e.machine.is_empty()
                && e.token_hash.is_none()
                && e.handle == format!("_gone_{}", e.id)
            {
                continue;
            }
            let next: serde_json::Value = parse(&e.fields)?;
            let old: serde_json::Value = parse(&row.text("fields")?)?;
            let token = row.optional_text("token_hash")?;
            let replaced = mirror_holder(&old)
                .zip(mirror_holder(&next))
                .is_some_and(|(before, after)| before != after);
            if row.text("machine")? != e.machine || row.text("kind")? != e.kind {
                drops.push((e.id.clone(), at, "reclaim"));
                continue;
            }
            if replaced {
                let target = format!("{}/{}", e.machine, e.handle);
                result.mirror_resets.insert(e.id.clone(), (at, target));
            }
            if (token == e.token_hash && (old["auth"] == next["auth"] || e.kind == "human"))
                || (e.token_hash.is_some() && claims.contains(&e.id))
                || (e.token_hash.is_none() && adopting.contains(&e.id))
                || (e.token_hash.is_none() && old["auth"] == "account" && next["auth"] == "account")
            {
                continue;
            }
            if e.token_hash.is_none()
                && old["auth"] == "account"
                && next["auth"] == "account+bridge"
            {
                implicit.push((e.id.clone(), token, at));
            } else {
                drops.push((e.id.clone(), at, "reclaim"));
            }
        }
        // New or changed bindings already scheduled a machine-wide drop above.
        for (endpoint, token, now) in changes.adopt_claims.iter().chain(&implicit) {
            let rows = self
                .rows(
                    "SELECT e.token_hash,e.claim_member,m.actor_id FROM endpoints e
                     LEFT JOIN machines m ON m.account_id=e.account_id AND m.name=e.machine AND m.kind='bridge'
                     WHERE e.account_id=$1 AND e.id=$2",
                    args![a, endpoint],
                )
                .await?;
            let row = rows.first().ok_or(StoreError::Conflict)?;
            if row.optional_text("token_hash")? != *token {
                return Err(StoreError::Conflict);
            }
            if bridge_must_drop_objective_mail(
                row.optional_text("claim_member")?.as_deref(),
                row.optional_text("actor_id")?.as_deref(),
            ) {
                drops.push((endpoint.clone(), *now, "adoption"));
            }
        }
        self.upsert_endpoints(a, &replacements, unique).await?;
        for (endpoint, member) in &changes.claim_members {
            let rows = self
                .rows(
                    "SELECT e.claim_member,m.name,COALESCE(e.last_seen,e.created_at) AS claim_at
                     FROM endpoints e
                     LEFT JOIN machines m ON m.account_id=e.account_id AND m.name=e.machine
                     WHERE e.account_id=$1 AND e.id=$2",
                    args![a, endpoint],
                )
                .await?;
            let row = rows.first().ok_or(StoreError::NotFound)?;
            if !same_controller(
                row.optional_text("claim_member")?.as_deref(),
                Some(member),
                row.optional_text("name")?.is_some(),
            ) {
                let at = changes.holder_at.unwrap_or(row.int("claim_at")?);
                drops.push((endpoint.clone(), at, "reclaim"));
            }
            self.execute(
                "UPDATE endpoints SET claim_member=$1 WHERE account_id=$2 AND id=$3",
                args![member, a, endpoint],
            )
            .await?;
        }
        // Claims, adoptions and endpoint replacements can change a holder on a stable binding.
        for (endpoint, at, _) in &drops {
            let key = format!("obj_holder:{endpoint}");
            self.execute(
                "INSERT INTO hub_state(account_id,key,payload)
                 SELECT $1,$2,$3 FROM endpoints WHERE account_id=$1 AND id=$4 AND created_at<$5
                 ON CONFLICT(account_id,key) DO UPDATE SET payload=excluded.payload
                 WHERE CAST(hub_state.payload AS BIGINT)<$5",
                args![a, &key, &at.to_string(), endpoint, *at],
            )
            .await?;
        }
        let mut seen = std::collections::HashSet::new();
        for (id, at, reason) in binding_drops.iter().chain(&drops) {
            if seen.insert(id) {
                self.drop_objective_mail(a, id, *at, reason).await?;
            }
        }
        Ok(result)
    }
    async fn drop_objective_mail(
        &mut self,
        a: &str,
        endpoint: &str,
        now: i64,
        reason: &str,
    ) -> Result<()> {
        let tag = match self {
            Self::Sqlite(_) => "json_extract(m.envelope,'$.obj')",
            Self::Postgres(_) => r"replace(m.envelope, E'\\u0000', E'\\u0001')::json->>'obj'",
        };
        let deliveries = self
            .execute(
                &format!(
                    "DELETE FROM deliveries WHERE account_id=$1 AND endpoint=$2 AND EXISTS (
                       SELECT 1 FROM messages m WHERE m.account_id=deliveries.account_id
                       AND m.id=deliveries.message_id AND {tag} IS NOT NULL)"
                ),
                args![a, endpoint],
            )
            .await?;
        if deliveries > 0 {
            let detail = serde_json::json!({"deliveries":deliveries,"reason":reason});
            self.execute(
                "INSERT INTO audit(account_id,at,kind,endpoint,reference,detail)
                 VALUES($1,$2,'objectives_mail_dropped',$3,NULL,$4)",
                args![a, now, endpoint, &json(&detail)?],
            )
            .await?;
        }
        Ok(())
    }
    async fn hub_write(&mut self, a: &str, mut changes: HubWrite) -> Result<()> {
        for (name, token) in &changes.require_machines {
            let bound = match token {
                Some(token) => {
                    self.rows(
                        "SELECT name FROM machines WHERE account_id=$1 AND name=$2 AND token_id=$3",
                        args![a, name, token],
                    )
                    .await?
                }
                None => {
                    self.rows(
                        "SELECT name FROM machines WHERE account_id=$1 AND name=$2",
                        args![a, name],
                    )
                    .await?
                }
            };
            if bound.is_empty() {
                return Err(StoreError::Conflict);
            }
        }
        for (name, token) in &changes.own_machines {
            let other = self
                .rows(
                    "SELECT name FROM machines WHERE account_id=$1 AND name=$2 AND token_id<>$3",
                    args![a, name, token],
                )
                .await?;
            if !other.is_empty() {
                return Err(StoreError::Conflict);
            }
        }
        let mut was_client = false;
        for (name, binding) in &changes.require_bindings {
            let machine: Option<Machine> = self
                .one(
                    "SELECT payload FROM machines WHERE account_id=$1 AND name=$2",
                    args![a, name],
                )
                .await?;
            if let Some(drop) = &changes.drop_topic_unread
                && drop.machine == *name
            {
                was_client = machine.as_ref().is_some_and(|m| m.kind == "client");
            }
            if machine.and_then(|m| m.binding) != *binding {
                return Err(StoreError::Conflict);
            }
        }
        for (id, machine, handle) in &changes.require_endpoints {
            let held = self.rows("SELECT id FROM endpoints WHERE account_id=$1 AND id=$2 AND machine=$3 AND handle=$4", args![a, id, machine, handle]).await?;
            if held.is_empty() {
                return Err(StoreError::Conflict);
            }
        }
        for (key, value) in &changes.require_states {
            let held = self
                .rows(
                    "SELECT payload FROM hub_state WHERE account_id=$1 AND key=$2",
                    args![a, key],
                )
                .await?;
            let current = held.first().map(|row| row.text("payload")).transpose()?;
            if current.as_ref() != value.as_ref() {
                return Err(StoreError::Conflict);
            }
        }
        if let Some(now) = changes.sweep_at {
            let ids = self.texts("SELECT DISTINCT x.id FROM xinbox x LEFT JOIN xcursor c ON c.account_id=x.account_id AND c.endpoint=x.endpoint WHERE x.account_id=$1 AND x.at<=$2 AND (x.expires_at<=$3 OR (c.at<=$2 AND x.seq<=c.acked_seq) OR (c.old_at<=$2 AND x.seq<=c.old_seq))", args![a, now.saturating_sub(86400000), now], "id").await?;
            self.execute("DELETE FROM deliveries WHERE account_id=$1 AND seq IN (SELECT x.seq FROM xinbox x LEFT JOIN xcursor c ON c.account_id=x.account_id AND c.endpoint=x.endpoint WHERE x.account_id=$1 AND x.at<=$2 AND (x.expires_at<=$3 OR (c.at<=$2 AND x.seq<=c.acked_seq) OR (c.old_at<=$2 AND x.seq<=c.old_seq)))",args![a,now.saturating_sub(86400000),now]).await?;
            self.drop_orphans(a, &ids).await?;
            self.execute(
                "DELETE FROM messages WHERE account_id=$1 AND expires_at<=$2",
                args![a, now.saturating_sub(LIMITS.purge_after_s as i64 * 1000)],
            )
            .await?;
            self.execute(
                "DELETE FROM idempotency WHERE account_id=$1 AND created_at<$2",
                args![a, now.saturating_sub(LIMITS.idempotency_s as i64 * 1000)],
            )
            .await?;
            for table in ["pair_events", "local_events"] {
                self.execute(
                    &format!("DELETE FROM {table} WHERE account_id=$1 AND at<=$2"),
                    args![a, now.saturating_sub(3600000)],
                )
                .await?;
            }
            self.execute(
                "DELETE FROM audit WHERE account_id=$1 AND at<$2",
                args![a, now.saturating_sub(2592000000)],
            )
            .await?;
            self.execute("DELETE FROM activity WHERE account_id=$1 AND id NOT IN (SELECT id FROM activity WHERE account_id=$1 ORDER BY id DESC LIMIT 5000)",args![a]).await?;
            self.execute("DELETE FROM hub_state WHERE account_id=$1 AND CASE WHEN key LIKE 'pause:%' THEN CAST(payload AS BIGINT) END <= $2",args![a,now]).await?;
            self.execute("DELETE FROM topic_retained WHERE account_id=$1 AND NOT EXISTS (SELECT 1 FROM messages m WHERE m.account_id=topic_retained.account_id AND m.id=topic_retained.message_id AND m.expires_at>$2)",args![a,now]).await?;
        }
        if let Some(before) = changes.denied_before {
            self.execute("DELETE FROM hub_state WHERE account_id=$1 AND key LIKE 'denied:%' AND CAST(payload AS BIGINT)<=$2", args![a, before]).await?;
        }
        if changes.purge {
            for table in [
                "topic_members",
                "topic_subs",
                "topic_xsubs",
                "topic_retained",
                "topics",
                "xinbox",
                "xcursor",
                "deliveries",
                "messages",
                "idempotency",
                "machine_tombstones",
                "hub_state",
                "judge_holds",
                "judge_sent",
                "pair_events",
                "local_events",
                "activity",
                "audit",
            ] {
                self.execute(
                    &format!("DELETE FROM {table} WHERE account_id=$1"),
                    args![a],
                )
                .await?;
            }
        }
        let mut holders = if changes.purge
            || !changes.remove_machines.is_empty()
            || !changes.machines.is_empty()
            || !changes.tombstones.is_empty()
            || !changes.remove_endpoints.is_empty()
            || !changes.endpoints.is_empty()
            || !changes.adopt_claims.is_empty()
            || !changes.claim_members.is_empty()
        {
            self.change_holders(a, &changes).await?
        } else {
            HolderChanges::default()
        };
        for (key, value) in changes.states {
            if let Some(value) = value {
                valid(&value)?;
                self.execute("INSERT INTO hub_state(account_id,key,payload) VALUES($1,$2,$3) ON CONFLICT(account_id,key) DO UPDATE SET payload=excluded.payload",args![a,&key,&value]).await?;
            } else {
                self.execute(
                    "DELETE FROM hub_state WHERE account_id=$1 AND key=$2",
                    args![a, &key],
                )
                .await?;
            }
        }
        for endpoint in changes.drop_xinbox {
            self.execute(
                "DELETE FROM xinbox WHERE account_id=$1 AND endpoint=$2",
                args![a, &endpoint],
            )
            .await?;
        }
        for endpoint in changes.drop_unread {
            let held = self.rows("SELECT DISTINCT message_id FROM deliveries WHERE account_id=$1 AND endpoint=$2 AND acked_at IS NULL", args![a, &endpoint]).await?;
            self.execute(
                "DELETE FROM deliveries WHERE account_id=$1 AND endpoint=$2 AND acked_at IS NULL",
                args![a, &endpoint],
            )
            .await?;
            for row in held {
                let id = row.text("message_id")?;
                self.execute("DELETE FROM messages WHERE account_id=$1 AND id=$2 AND kind<>'request' AND NOT EXISTS (SELECT 1 FROM deliveries d WHERE d.account_id=$1 AND d.message_id=$2) AND NOT EXISTS (SELECT 1 FROM messages r WHERE r.account_id=$1 AND r.reply_to=$2) AND NOT EXISTS (SELECT 1 FROM topic_retained t WHERE t.account_id=$1 AND t.message_id=$2)",args![a, &id]).await?;
            }
        }
        for id in changes.remove_endpoints {
            let ids = self.texts("SELECT DISTINCT x.id FROM xinbox x JOIN deliveries d ON d.seq=x.seq WHERE x.account_id=$1 AND d.endpoint=$2", args![a, &id], "id").await?;
            self.execute(
                "DELETE FROM deliveries WHERE account_id=$1 AND endpoint=$2",
                args![a, &id],
            )
            .await?;
            self.drop_orphans(a, &ids).await?;
        }
        for name in changes.remove_machines {
            if !changes.tombstones.iter().any(|t| t.name == name) {
                self.execute(
                    "DELETE FROM machine_tombstones WHERE account_id=$1 AND name=$2",
                    args![a, &name],
                )
                .await?;
            }
            self.execute(
                "DELETE FROM hub_state WHERE account_id=$1 AND key=$2",
                args![a, &format!("wake:{name}")],
            )
            .await?;
            self.execute(
                "DELETE FROM hub_state WHERE account_id=$1 AND key=$2",
                args![a, &format!("wake_state:{name}")],
            )
            .await?;
        }
        for (endpoint, token, now) in changes.adopt_claims {
            if token.is_some() {
                changes.renew_deliveries.push((endpoint, now));
            }
        }
        let mut clear = changes.clear_inboxes;
        if !holders.mirror_resets.is_empty() {
            clear.extend(holders.mirror_resets.keys().cloned());
            clear.sort_unstable();
            clear.dedup();
        }
        for endpoint in clear {
            let ids = self.texts("SELECT x.id FROM xinbox x JOIN deliveries d ON d.seq=x.seq WHERE x.account_id=$1 AND d.endpoint=$2", args![a, &endpoint], "id").await?;
            let deliveries = self
                .execute(
                    "DELETE FROM deliveries WHERE account_id=$1 AND endpoint=$2",
                    args![a, &endpoint],
                )
                .await?;
            self.drop_orphans(a, &ids).await?;
            if let Some((at, target)) = holders.mirror_resets.remove(&endpoint) {
                let detail = serde_json::json!({
                    "target": target, "xinbox": ids.len(), "deliveries": deliveries
                });
                self.execute(
                    "INSERT INTO audit(account_id,at,kind,endpoint,reference,detail)
                     VALUES($1,$2,'mirror_reset',$3,NULL,$4)",
                    args![a, at, &endpoint, &json(&detail)?],
                )
                .await?;
            }
        }
        for d in changes.deliveries {
            valid(&d.state)?;
            if self.execute("UPDATE deliveries SET acked_at=$1,rejected_at=$2,rejection=$3,state=$4 WHERE account_id=$5 AND seq=$6 AND message_id=$7 AND endpoint=$8 AND expires_at=$9",args![d.acked_at,d.rejected_at,&d.rejection,&d.state,a,d.seq,&d.message_id,&d.endpoint,d.expires_at]).await? == 0 { return Err(StoreError::NotFound); }
        }
        for (endpoint, now) in changes.renew_deliveries {
            let rows = self.rows("SELECT seq,message_id,expires_at,state FROM deliveries WHERE account_id=$1 AND endpoint=$2 AND acked_at IS NULL AND rejected_at IS NULL AND expires_at>$3 AND NOT EXISTS (SELECT 1 FROM xinbox x WHERE x.account_id=deliveries.account_id AND x.seq=deliveries.seq) ORDER BY seq",args![a,&endpoint,now]).await?;
            for row in rows {
                self.execute(
                    "DELETE FROM deliveries WHERE account_id=$1 AND seq=$2",
                    args![a, row.int("seq")?],
                )
                .await?;
                self.execute("INSERT INTO deliveries(account_id,message_id,endpoint,expires_at,state) VALUES($1,$2,$3,$4,$5)",args![a,&row.text("message_id")?,&endpoint,row.int("expires_at")?,&row.text("state")?]).await?;
            }
        }
        for local in [false, true] {
            let events: Vec<_> = changes
                .pairs
                .iter()
                .filter(|(_, l)| *l == local)
                .map(|(e, _)| e)
                .collect();
            if events.is_empty() {
                continue;
            }
            let sql = insert_pairs(matches!(self, Self::Sqlite(_)), local, events.len() > 1);
            let args = if let [e] = events.as_slice() {
                args![a, &e.from_ep, &e.to_ep, e.at]
            } else {
                let list = json(
                    &events
                        .iter()
                        .map(|e| (&e.from_ep, &e.to_ep, e.at))
                        .collect::<Vec<_>>(),
                )?;
                args![a, &list]
            };
            self.execute(&sql, args).await?;
        }
        self.topic_write(a, changes.topics, changes.remove_topics)
            .await?;
        for (topic, endpoint, publish) in changes.topic_members {
            match publish {
                Some(publish) => self.execute("INSERT INTO topic_members(account_id,topic,endpoint,publish) VALUES($1,$2,$3,$4) ON CONFLICT(account_id,topic,endpoint) DO UPDATE SET publish=excluded.publish",args![a,&topic,&endpoint,i64::from(publish)]).await?,
                None => self.execute("DELETE FROM topic_members WHERE account_id=$1 AND topic=$2 AND endpoint=$3",args![a,&topic,&endpoint]).await?,
            };
        }
        for (topic, endpoint, sub) in changes.topic_subs {
            match sub {
                Some(sub) => self.execute("INSERT INTO topic_subs(account_id,topic,endpoint,cursor,muted,at) VALUES($1,$2,$3,$4,$5,$6) ON CONFLICT(account_id,topic,endpoint) DO UPDATE SET cursor=excluded.cursor,muted=excluded.muted,at=excluded.at",args![a,&topic,&endpoint,sub.cursor,i64::from(sub.muted),sub.at]).await?,
                None => self.execute("DELETE FROM topic_subs WHERE account_id=$1 AND topic=$2 AND endpoint=$3",args![a,&topic,&endpoint]).await?,
            };
        }
        for (topic, peer_account, peer, sub) in changes.topic_xsubs {
            match sub {
                Some(sub) => self.execute("INSERT INTO topic_xsubs(account_id,topic,peer_account,peer,address,cursor,muted,at) VALUES($1,$2,$3,$4,$5,$6,$7,$8) ON CONFLICT(account_id,topic,peer_account,peer) DO UPDATE SET address=excluded.address,cursor=excluded.cursor,muted=excluded.muted,at=excluded.at",args![a,&topic,&peer_account,&peer,&sub.address,sub.cursor,i64::from(sub.muted),sub.at]).await?,
                None => self.execute("DELETE FROM topic_xsubs WHERE account_id=$1 AND topic=$2 AND peer_account=$3 AND peer=$4",args![a,&topic,&peer_account,&peer]).await?,
            };
        }
        for (topic, cursor, endpoints) in changes.topic_cursors {
            let list = json(&endpoints)?;
            let sql = match self {
                Self::Sqlite(_) => {
                    "UPDATE topic_subs SET cursor=$3 WHERE account_id=$1 AND topic=$2 AND endpoint IN (SELECT value FROM json_each($4))"
                }
                Self::Postgres(_) => {
                    "UPDATE topic_subs SET cursor=$3 WHERE account_id=$1 AND topic=$2 AND endpoint = ANY(ARRAY(SELECT jsonb_array_elements_text(CAST($4 AS jsonb))))"
                }
            };
            self.execute(sql, args![a, &topic, cursor, &list]).await?;
        }
        for (topic, seq, message) in changes.topic_retained {
            self.execute("INSERT INTO topic_retained(account_id,topic,seq,message_id) VALUES($1,$2,$3,$4) ON CONFLICT(account_id,topic,seq) DO UPDATE SET message_id=excluded.message_id",args![a,&topic,seq,&message]).await?;
        }
        for (topic, floor) in changes.topic_retain_floor {
            self.execute(
                "DELETE FROM topic_retained WHERE account_id=$1 AND topic=$2 AND seq<=$3",
                args![a, &topic, floor],
            )
            .await?;
        }
        for (from, client, result) in changes.idempotency_results {
            let settled: serde_json::Value =
                serde_json::from_str(&result).map_err(|_| StoreError::Conflict)?;
            let id = settled["id"].as_str().ok_or(StoreError::Conflict)?;
            let message_id = match self {
                Self::Sqlite(_) => "json_extract(result,'$.id')",
                Self::Postgres(_) => "result::json->>'id'",
            };
            let held = self
                .rows(
                    &format!(
                        "SELECT payload FROM idempotency WHERE account_id=$1
                         AND from_ep=$2 AND client_id=$3 AND {message_id}=$4"
                    ),
                    args![a, &from, &client, id],
                )
                .await?;
            if let Some(row) = held.first() {
                let mut stored: Idempotency = row.payload()?;
                stored.result = result.clone();
                self.execute("UPDATE idempotency SET result=$4,payload=$5 WHERE account_id=$1 AND from_ep=$2 AND client_id=$3", args![a, &from, &client, &result, &json(&stored)?]).await?;
                self.execute(
                    &format!(
                        "UPDATE judge_sent SET result=$4 WHERE account_id=$1
                         AND from_ep=$2 AND client_id=$3 AND {message_id}=$5"
                    ),
                    args![a, &from, &client, &result, id],
                )
                .await?;
            }
        }
        for (topic, cursor) in changes.topic_xcursors {
            self.execute(
                "UPDATE topic_xsubs SET cursor=$3 WHERE account_id=$1 AND topic=$2 AND muted=0",
                args![a, &topic, cursor],
            )
            .await?;
        }
        let mut events = changes.events;
        if let Some(drop) = changes.drop_topic_unread {
            let (deliveries, subscriptions) = self.drop_topic_unread(a, &drop, was_client).await?;
            if deliveries > 0 || subscriptions > 0 {
                let (log, mut event) = drop.event;
                event.detail = serde_json::json!({
                    "machine": drop.machine,
                    "deliveries": deliveries,
                    "subscriptions": subscriptions,
                })
                .to_string();
                events.push((log, event));
            }
        }
        for (log, e) in events {
            valid(&e.detail)?;
            self.execute(&format!("INSERT INTO {}(account_id,at,kind,endpoint,reference,detail) VALUES($1,$2,$3,$4,$5,$6)",event_table(log)),args![a,e.at,&e.kind,&e.endpoint,&e.reference,&e.detail]).await?;
        }
        if let Some(expected) = changes.require_objective_recipient.as_deref() {
            let rows = self
                .rows(OBJECTIVE_RECIPIENT, args![a, &expected.endpoint])
                .await?;
            if objective_recipient(&expected.endpoint, &rows)? != *expected {
                return Err(StoreError::Conflict);
            }
        }
        if let Some(release) = changes.release {
            let h = &release.hold;
            let at = h.resolved_at.ok_or(StoreError::Conflict)?;
            valid(&h.params)?;
            valid(&h.verdict)?;
            let state = if changes.require_objective_recipient.is_some() && h.state == "refused" {
                "refused"
            } else {
                "released"
            };
            let updated = self
                .execute(
                    "UPDATE judge_holds SET state=$8,params=$4,verdict=$5,reviewed_by=$6,resolved_at=$7,review=NULL
                     WHERE account_id=$1 AND id=$2 AND from_ep=$3 AND state='held' AND expires_at>$7",
                    args![a, &h.id, &h.from_ep, &h.params, &h.verdict, &h.by, at, state],
                )
                .await?;
            if updated != 1 {
                return Err(StoreError::NotFound);
            }
            if let Some(key) = &h.client_id {
                self.execute(
                    KEEP_JUDGED,
                    args![
                        a,
                        &h.from_ep,
                        key,
                        &release.fingerprint,
                        &release.result.to_string(),
                        at
                    ],
                )
                .await?;
            }
        }
        Ok(())
    }

    async fn drop_topic_unread(
        &mut self,
        a: &str,
        drop: &TopicMailDrop,
        was_client: bool,
    ) -> Result<(u64, u64)> {
        let previous: Option<bool> = self
            .one(
                "DELETE FROM hub_state WHERE account_id=$1 AND key=$2 RETURNING payload",
                args![a, &drop.state_key],
            )
            .await?;
        if !was_client && previous != Some(true) {
            return Ok((0, 0));
        }
        let endpoints = "SELECT id FROM endpoints WHERE account_id=$1 AND machine=$2";
        let subscriptions = self
            .execute(
                &format!(
                    "DELETE FROM topic_subs WHERE account_id=$1 AND endpoint IN ({endpoints})"
                ),
                args![a, &drop.machine],
            )
            .await?;
        // Objectives can carry the item topic in via even without an obj tag.
        let topics = match self {
            Self::Sqlite(_) => {
                "SELECT 1 FROM messages WHERE account_id=$1 AND id=deliveries.message_id
                 AND json_type(envelope,'$.obj') IS NULL AND json_type(envelope,'$.via')='text'
                 AND instr(json_extract(envelope,'$.via'),'/#')>1
                 AND instr(json_extract(envelope,'$.via'),'/#obj.')=0"
            }
            Self::Postgres(_) => {
                r"SELECT 1 FROM (
                     SELECT id,replace(envelope,E'\\u0000',E'\\u0001')::jsonb AS doc
                     FROM messages WHERE account_id=$1
                 ) m WHERE m.id=deliveries.message_id
                 AND doc->'obj' IS NULL AND jsonb_typeof(doc->'via')='string'
                 AND strpos(doc->>'via','/#')>1 AND strpos(doc->>'via','/#obj.')=0"
            }
        };
        let deliveries = self
            .execute(
                &format!(
                    "DELETE FROM deliveries WHERE account_id=$1 AND acked_at IS NULL
                     AND endpoint IN ({endpoints}) AND EXISTS ({topics})"
                ),
                args![a, &drop.machine],
            )
            .await?;
        Ok((deliveries, subscriptions))
    }

    /// Topic rows: an insert for a new one, an update only while its sequence is the one it was read at; then the removals.
    async fn topic_write(
        &mut self,
        a: &str,
        topics: Vec<(TopicRecord, Option<i64>)>,
        remove: Vec<String>,
    ) -> Result<()> {
        for (t, expect) in topics {
            valid(&t.recent)?;
            match expect {
                None => {
                    self.execute("INSERT INTO topics(account_id,id,name,owner,access,publish,retain,seq,created_at,last_at,recent) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11)",args![a,&t.id,&t.name,&t.owner,&t.access,&t.publish,t.retain,t.seq,t.created_at,t.last_at,&t.recent]).await?;
                }
                Some(seq) => {
                    if self.execute("UPDATE topics SET owner=$3,access=$4,publish=$5,retain=$6,seq=$7,last_at=$8,recent=$9 WHERE account_id=$1 AND id=$2 AND seq=$10",args![a,&t.id,&t.owner,&t.access,&t.publish,t.retain,t.seq,t.last_at,&t.recent,seq]).await? == 0 {
                        return Err(StoreError::Conflict);
                    }
                }
            }
        }
        for id in remove {
            for table in [
                "topic_members",
                "topic_subs",
                "topic_xsubs",
                "topic_retained",
            ] {
                self.execute(
                    &format!("DELETE FROM {table} WHERE account_id=$1 AND topic=$2"),
                    args![a, &id],
                )
                .await?;
            }
            self.execute(
                "DELETE FROM topics WHERE account_id=$1 AND id=$2",
                args![a, &id],
            )
            .await?;
        }
        Ok(())
    }

    async fn rows(&mut self, sql: &str, args: Vec<Bind>) -> Result<Vec<DataRow>> {
        match self {
            Self::Sqlite(t) => Ok(bound_query!(sql, args)
                .fetch_all(&mut **t)
                .await
                .map_err(err)?
                .into_iter()
                .map(DataRow::Sqlite)
                .collect()),
            Self::Postgres(t) => Ok(bound_query!(sql, args)
                .fetch_all(&mut **t)
                .await
                .map_err(err)?
                .into_iter()
                .map(DataRow::Postgres)
                .collect()),
        }
    }
    async fn execute(&mut self, sql: &str, args: Vec<Bind>) -> Result<u64> {
        match self {
            Self::Sqlite(t) => Ok(bound_query!(sql, args)
                .execute(&mut **t)
                .await
                .map_err(err)?
                .rows_affected()),
            Self::Postgres(t) => Ok(bound_query!(sql, args)
                .execute(&mut **t)
                .await
                .map_err(err)?
                .rows_affected()),
        }
    }
    async fn one<T: DeserializeOwned>(&mut self, sql: &str, args: Vec<Bind>) -> Result<Option<T>> {
        self.rows(sql, args)
            .await?
            .first()
            .map(DataRow::payload)
            .transpose()
    }
    async fn all<T: DeserializeOwned>(&mut self, sql: &str, args: Vec<Bind>) -> Result<Vec<T>> {
        self.rows(sql, args)
            .await?
            .iter()
            .map(DataRow::payload)
            .collect()
    }
    async fn commit(self) -> Result<()> {
        match self {
            Self::Sqlite(t) => t.commit().await,
            Self::Postgres(t) => t.commit().await,
        }
        .map_err(err)
    }
    async fn credential(&mut self, c: &Credential) -> Result<()> {
        self.execute("INSERT INTO credentials(id,account_id,member_id,kind,name,secret_hash,created_at,expires_at,revoked_at,last_used_at,payload,labels) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12)",args![&c.id,&c.account_id,&c.member_id,kind(c.kind),&c.name,&c.secret_hash,c.created_at,c.expires_at,c.revoked_at,c.last_used_at,&json(c)?,&json(&c.labels)?]).await?;
        Ok(())
    }
    async fn save_code(&mut self, c: &DeviceCode) -> Result<()> {
        self.execute(
            "UPDATE device_codes SET payload=$1,last_poll_at=$3,state=$4,account_id=$5,member_id=$6,credential_id=$7 WHERE device_code_hash=$2",
            args![&json(c)?, &c.device_code_hash, c.last_poll_at, device_state(c.state), &c.account_id, &c.member_id, &c.credential_id],
        )
        .await?;
        Ok(())
    }
}
fn kind(k: CredentialKind) -> &'static str {
    match k {
        CredentialKind::Device => "device",
        CredentialKind::Token => "token",
    }
}
fn role(r: Role) -> &'static str {
    match r {
        Role::Owner => "owner",
        Role::Admin => "admin",
        Role::Member => "member",
    }
}
fn device_state(s: DeviceState) -> &'static str {
    match s {
        DeviceState::Pending => "pending",
        DeviceState::Approved => "approved",
        DeviceState::Denied => "denied",
        DeviceState::Redeemed => "redeemed",
    }
}
impl SqliteStore {
    /// Connect and apply embedded migrations. Both SQLite memory URL forms work.
    pub async fn connect(url: &str) -> Result<Self> {
        let memory = matches!(url, "sqlite::memory:" | "sqlite://:memory:");
        let options = SqliteConnectOptions::from_str(if memory { "sqlite::memory:" } else { url })
            .map_err(err)?
            .create_if_missing(true)
            .foreign_keys(true)
            .journal_mode(SqliteJournalMode::Wal)
            .busy_timeout(Duration::from_secs(5));
        let keep = if memory {
            Some(std::sync::Mutex::new(
                sqlx::ConnectOptions::connect(&options).await.map_err(err)?,
            ))
        } else {
            None
        };
        let pool = SqlitePoolOptions::new()
            .max_connections(if memory { 1 } else { 8 })
            .connect_with(options)
            .await
            .map_err(err)?;
        let db = Database::Sqlite(pool);
        db.migrate().await?;
        Ok(Self { db, _keep: keep })
    }
}
impl PostgresStore {
    /// Connect to an existing database and apply embedded migrations.
    pub async fn connect(url: &str) -> Result<Self> {
        let pool = PgPoolOptions::new()
            .max_connections(8)
            .acquire_timeout(Duration::from_secs(5))
            .connect(url)
            .await
            .map_err(err)?;
        let db = Database::Postgres(pool);
        db.migrate().await?;
        Ok(Self { db })
    }
}
/// Select SQLite or PostgreSQL by URL scheme and apply migrations at connect.
pub async fn connect(url: &str) -> Result<Arc<dyn RelayStore>> {
    if url.starts_with("sqlite:") {
        Ok(Arc::new(SqliteStore::connect(url).await?))
    } else if url.starts_with("postgres://") || url.starts_with("postgresql://") {
        Ok(Arc::new(PostgresStore::connect(url).await?))
    } else {
        Err(StoreError::Backend("unsupported store scheme".into()))
    }
}
trait Backend: Send + Sync + 'static {
    fn db(&self) -> &Database;
}
impl Backend for SqliteStore {
    fn db(&self) -> &Database {
        &self.db
    }
}
impl Backend for PostgresStore {
    fn db(&self) -> &Database {
        &self.db
    }
}

#[async_trait]
impl GrantGuard for Transaction {
    async fn release(self: Box<Self>) -> Result<()> {
        (*self).commit().await
    }
}

#[async_trait]
impl GrantStore for Database {
    async fn lock_grant(
        &self,
        a: &str,
        token: &str,
    ) -> Result<(GrantSnapshot, Box<dyn GrantGuard>)> {
        let mut tx = self.begin(a).await?;
        let lock = match self {
            Self::Sqlite(_) => "",
            Self::Postgres(_) => {
                // New endpoints referencing this account must wait for the grant to finish.
                tx.rows("SELECT id FROM accounts WHERE id=$1 FOR UPDATE", args![a])
                    .await?;
                " FOR SHARE"
            }
        };
        let machines = tx
            .all(
                &format!("SELECT payload FROM machines WHERE account_id=$1 ORDER BY name{lock}"),
                args![a],
            )
            .await?;
        let members = tx
            .all(
                &format!(
                    "SELECT payload FROM members WHERE account_id=$1 ORDER BY created_at,id{lock}"
                ),
                args![a],
            )
            .await?;
        let endpoints = tx
            .all(
                &format!(
                    "SELECT payload FROM endpoints WHERE account_id=$1 ORDER BY machine,handle,id{lock}"
                ),
                args![a],
            )
            .await?;
        let credential = tx
            .one(
                &format!("SELECT payload FROM credentials WHERE account_id=$1 AND id=$2{lock}"),
                args![a, token],
            )
            .await?;
        let mut objective_machines = std::collections::HashSet::new();
        let mut denied_at = None;
        let denied = format!("denied:{token}");
        for row in tx
            .rows(
                &format!(
                    "SELECT key,payload FROM hub_state WHERE account_id=$1
                     AND (key LIKE 'obj_machine:%' OR key=$2){lock}"
                ),
                args![a, &denied],
            )
            .await?
        {
            let key = row.text("key")?;
            if let Some(machine) = key.strip_prefix("obj_machine:") {
                objective_machines.insert(machine.to_owned());
            } else if key == denied {
                denied_at = parse(&row.text("payload")?).ok();
            }
        }
        let snapshot = GrantSnapshot {
            machines,
            members,
            endpoints,
            objective_machines,
            credential,
            denied_at,
        };
        Ok((snapshot, Box::new(tx)))
    }
}

#[async_trait]
impl<T: Backend> RelayStore for T {
    fn grant_store(&self) -> Option<&dyn GrantStore> {
        Some(self.db())
    }

    fn supports_objective_mail(&self) -> bool {
        true
    }

    async fn create_account(&self, a: Account) -> Result<Account> {
        let mut t = self.db().begin("host-accounts").await?;
        t.execute("INSERT INTO accounts(id,handle,created_at,payload) VALUES($1,$2,$3,$4) ON CONFLICT(handle) DO NOTHING",args![&a.id,&a.handle,a.created_at,&json(&a)?]).await?;
        let row = t
            .one(
                "SELECT payload FROM accounts WHERE handle=$1",
                args![&a.handle],
            )
            .await?
            .ok_or(StoreError::NotFound)?;
        t.commit().await?;
        Ok(row)
    }
    async fn account(&self, handle: &str) -> Result<Option<Account>> {
        self.db()
            .one(
                "SELECT payload FROM accounts WHERE handle=$1",
                args![handle],
            )
            .await
    }
    async fn accounts(&self) -> Result<Vec<Account>> {
        self.db()
            .rows("SELECT payload FROM accounts", args![])
            .await?
            .iter()
            .map(DataRow::payload)
            .collect()
    }
    async fn hub_accounts(&self) -> Result<Vec<Account>> {
        self.db().rows("SELECT a.payload FROM accounts a WHERE EXISTS (SELECT 1 FROM endpoints e WHERE e.account_id=a.id) OR EXISTS (SELECT 1 FROM machines m WHERE m.account_id=a.id) OR EXISTS (SELECT 1 FROM machine_tombstones t WHERE t.account_id=a.id) OR EXISTS (SELECT 1 FROM messages g WHERE g.account_id=a.id) OR EXISTS (SELECT 1 FROM hub_state s WHERE s.account_id=a.id) OR EXISTS (SELECT 1 FROM judge_holds h WHERE h.account_id=a.id)", args![])
            .await?.iter().map(DataRow::payload).collect()
    }
    async fn wake_accounts(&self) -> Result<Vec<Account>> {
        self.db().rows("SELECT a.payload FROM accounts a WHERE EXISTS (SELECT 1 FROM hub_state s WHERE s.account_id=a.id AND s.key LIKE 'wake_state:%')", args![])
            .await?.iter().map(DataRow::payload).collect()
    }
    async fn contact(&self, a: &str, p: &str) -> Result<Option<Contact>> {
        self.db().contact(a, p).await
    }
    async fn contacts(&self, a: &str) -> Result<Vec<Contact>> {
        self.db().contacts(a).await
    }
    async fn contact_invite(&self, a: &str, p: &str, now: i64) -> Result<()> {
        self.db().change_contact(a, p, "invite", None, now).await
    }
    async fn contact_accept(&self, a: &str, p: &str, now: i64) -> Result<()> {
        self.db().change_contact(a, p, "accept", None, now).await
    }
    async fn contact_decline(&self, a: &str, p: &str, now: i64) -> Result<()> {
        self.db().change_contact(a, p, "decline", None, now).await
    }
    async fn contact_revoke(&self, a: &str, p: &str, now: i64) -> Result<()> {
        self.db().change_contact(a, p, "revoke", None, now).await
    }
    async fn contact_block(&self, a: &str, p: &str, now: i64) -> Result<()> {
        self.db().change_contact(a, p, "block", None, now).await
    }
    async fn contact_update(&self, a: &str, p: &str, c: ContactConfig, now: i64) -> Result<()> {
        self.db().change_contact(a, p, "update", Some(c), now).await
    }
    async fn xinbox(&self, a: &str) -> Result<Vec<XInbox>> {
        self.db().xinbox(a).await
    }
    async fn xinbox_meta(&self, a: &str) -> Result<Vec<XInbox>> {
        self.db().xinbox_meta(a).await
    }
    async fn local_unread_counts(
        &self,
        a: &str,
        endpoints: &[String],
        now: i64,
    ) -> Result<std::collections::HashMap<String, i64>> {
        self.db().local_unread_counts(a, endpoints, now).await
    }
    async fn xinsert_many(
        &self,
        a: &str,
        m: Message,
        xs: Vec<XInbox>,
    ) -> Result<Vec<(XInbox, bool)>> {
        self.db().xinsert_many(a, m, xs).await
    }
    async fn xinsert(&self, a: &str, m: Message, x: XInbox) -> Result<(XInbox, bool)> {
        self.db().xinsert(a, m, x).await
    }
    async fn xack(&self, a: &str, e: &[String], s: &[i64], now: i64) -> Result<usize> {
        self.db().xack(a, e, s, now).await
    }
    async fn acknowledge(
        &self,
        a: &str,
        changes: HubWrite,
        endpoints: &[String],
        seqs: &[i64],
        now: i64,
    ) -> Result<usize> {
        let mut t = self.db().begin(a).await?;
        let local = changes.deliveries.len();
        t.hub_write(a, changes).await?;
        let cross = t.xack(a, endpoints, seqs, now).await?;
        t.commit().await?;
        Ok(local + cross)
    }
    async fn xprune(&self, a: &str) -> Result<u64> {
        self.db().xprune(a).await
    }
    async fn create_member(&self, m: Member) -> Result<()> {
        let mut t = self
            .db()
            .begin(&format!("host-members:{}", m.account_id))
            .await?;
        t.execute(
            "INSERT INTO members(id,account_id,name,created_at,payload,email,role) VALUES($1,$2,$3,$4,$5,$6,$7)",
            args![&m.id, &m.account_id, &m.name, m.created_at, &json(&m)?, &m.email, role(m.role)],
        )
        .await?;
        t.commit().await
    }
    async fn ensure_member(&self, mut m: Member, automatic_role: bool) -> Result<Member> {
        let mut t = self
            .db()
            .begin(&format!("host-members:{}", m.account_id))
            .await?;
        if let Some(existing) = t
            .one(
                "SELECT payload FROM members WHERE account_id=$1 AND name=$2",
                args![&m.account_id, &m.name],
            )
            .await?
        {
            t.commit().await?;
            return Ok(existing);
        }
        if automatic_role {
            m.role = if t
                .rows(
                    "SELECT id FROM members WHERE account_id=$1 LIMIT 1",
                    args![&m.account_id],
                )
                .await?
                .is_empty()
            {
                Role::Owner
            } else {
                Role::Member
            };
        }
        t.execute(
            "INSERT INTO members(id,account_id,name,created_at,payload,email,role) VALUES($1,$2,$3,$4,$5,$6,$7)",
            args![&m.id, &m.account_id, &m.name, m.created_at, &json(&m)?, &m.email, role(m.role)],
        )
        .await?;
        t.commit().await?;
        Ok(m)
    }
    async fn member(&self, a: &str, name: &str) -> Result<Option<Member>> {
        self.db()
            .one(
                "SELECT payload FROM members WHERE account_id=$1 AND name=$2",
                args![a, name],
            )
            .await
    }
    async fn members(&self, a: &str) -> Result<Vec<Member>> {
        self.db()
            .all(
                "SELECT payload FROM members WHERE account_id=$1 ORDER BY created_at,id",
                args![a],
            )
            .await
    }
    async fn credential_counts(&self, a: &str, now: i64) -> Result<(u64, u64)> {
        let rows = self.db().rows("SELECT c.kind,COUNT(*) AS n FROM credentials c JOIN members m ON m.id=c.member_id AND m.account_id=c.account_id WHERE c.account_id=$1 AND c.revoked_at IS NULL AND (c.expires_at IS NULL OR c.expires_at>$2) GROUP BY c.kind", args![a,now]).await?;
        let mut counts = (0, 0);
        for row in rows {
            let n = row.int("n")? as u64;
            match row.text("kind")?.as_str() {
                "device" => counts.0 = n,
                "token" => counts.1 = n,
                _ => {}
            }
        }
        Ok(counts)
    }
    async fn create_credential(&self, c: Credential) -> Result<()> {
        let mut t = self.db().begin("host-credentials").await?;
        t.credential(&c).await?;
        t.commit().await
    }
    async fn credential_by_hash(&self, h: &str, now: i64) -> Result<CredentialLookup> {
        self.db().lookup("secret_hash", h, now).await
    }
    async fn credential_by_id(&self, id: &str, now: i64) -> Result<CredentialLookup> {
        self.db().lookup("id", id, now).await
    }
    async fn touch_credential(&self, id: &str, now: i64) -> Result<()> {
        let mut t = self.db().begin("host-credentials").await?;
        let mut c: Credential = t
            .one("SELECT payload FROM credentials WHERE id=$1", args![id])
            .await?
            .ok_or(StoreError::NotFound)?;
        if c.last_used_at.is_none_or(|at| at < now) {
            c.last_used_at = Some(now);
            t.execute(
                "UPDATE credentials SET last_used_at=$1,payload=$2 WHERE id=$3",
                args![now, &json(&c)?, id],
            )
            .await?;
        }
        t.commit().await
    }
    async fn revoked_bindings(&self) -> Result<Vec<(String, Machine)>> {
        self.db()
            .rows(
                "SELECT m.account_id,m.payload FROM machines m JOIN credentials c ON c.id=m.token_id WHERE c.revoked_at IS NOT NULL ORDER BY m.account_id,m.name LIMIT 500",
                vec![],
            )
            .await?
            .iter()
            .map(|r| Ok((r.text("account_id")?, r.payload()?)))
            .collect()
    }
    async fn release_machine(
        &self,
        a: &str,
        name: &str,
        token: &str,
        tomb: Tombstone,
    ) -> Result<bool> {
        if tomb.name != name {
            return Err(StoreError::Conflict);
        }
        let changes = HubWrite {
            require_machines: vec![(name.into(), Some(token.into()))],
            remove_machines: vec![name.into()],
            tombstones: vec![tomb],
            ..HubWrite::default()
        };
        match self.hub_write(a, changes).await {
            Ok(()) => Ok(true),
            Err(StoreError::Conflict) => Ok(false),
            Err(error) => Err(error),
        }
    }
    async fn revoke_credential(&self, id: &str, now: i64) -> Result<bool> {
        let mut t = self.db().begin("host-credentials").await?;
        let c: Option<Credential> = t
            .one("SELECT payload FROM credentials WHERE id=$1", args![id])
            .await?;
        let changed = if let Some(mut c) = c {
            if c.revoked_at.is_none() {
                c.revoked_at = Some(now);
                t.execute(
                    "UPDATE credentials SET revoked_at=$1,payload=$2 WHERE id=$3",
                    args![now, &json(&c)?, id],
                )
                .await?;
                true
            } else {
                false
            }
        } else {
            false
        };
        t.commit().await?;
        Ok(changed)
    }
    async fn purge_device_codes(&self, now: i64) -> Result<u64> {
        let mut t = self.db().begin("host-device").await?;
        let count = t.purge_device_codes(now).await?;
        t.commit().await?;
        Ok(count)
    }
    async fn create_device_code(&self, c: DeviceCode) -> Result<()> {
        if c.state != DeviceState::Pending
            || c.account_id.is_some()
            || c.member_id.is_some()
            || c.credential_id.is_some()
        {
            return Err(StoreError::Conflict);
        }
        let mut t = self.db().begin("host-device").await?;
        t.purge_device_codes(c.created_at).await?;
        let count = t
            .rows(
                "SELECT COUNT(*) AS n FROM device_codes WHERE state='pending' AND expires_at>$1",
                args![c.created_at],
            )
            .await?[0]
            .int("n")?;
        if count >= 1000 {
            t.commit().await?;
            return Err(StoreError::Capacity);
        }
        t.execute("INSERT INTO device_codes(device_code_hash,user_code,expires_at,payload,label,created_at,last_poll_at,state,account_id,member_id,credential_id) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11)",args![&c.device_code_hash,&c.user_code,c.expires_at,&json(&c)?,&c.label,c.created_at,c.last_poll_at,device_state(c.state),&c.account_id,&c.member_id,&c.credential_id]).await?;
        t.commit().await
    }
    async fn device_code(&self, code: &str) -> Result<Option<DeviceCode>> {
        self.db()
            .one(
                "SELECT payload FROM device_codes WHERE user_code=$1",
                args![code],
            )
            .await
    }
    async fn approve_device(&self, code: &str, a: &str, m: &str, now: i64) -> Result<()> {
        let mut t = self.db().begin("host-device").await?;
        let mut c: DeviceCode = t
            .one(
                "SELECT payload FROM device_codes WHERE user_code=$1",
                args![code],
            )
            .await?
            .ok_or(StoreError::NotFound)?;
        if c.state != DeviceState::Pending || c.expires_at <= now {
            return Err(StoreError::Conflict);
        }
        if t.rows(
            "SELECT id FROM members WHERE account_id=$1 AND id=$2",
            args![a, m],
        )
        .await?
        .is_empty()
        {
            return Err(StoreError::Conflict);
        }
        c.state = DeviceState::Approved;
        c.account_id = Some(a.into());
        c.member_id = Some(m.into());
        t.save_code(&c).await?;
        t.commit().await
    }
    async fn deny_device(&self, code: &str, now: i64) -> Result<()> {
        let mut t = self.db().begin("host-device").await?;
        let mut c: DeviceCode = t
            .one(
                "SELECT payload FROM device_codes WHERE user_code=$1",
                args![code],
            )
            .await?
            .ok_or(StoreError::NotFound)?;
        if c.state != DeviceState::Pending || c.expires_at <= now {
            return Err(StoreError::Conflict);
        }
        c.state = DeviceState::Denied;
        t.save_code(&c).await?;
        t.commit().await
    }
    async fn poll_device(&self, h: &str, now: i64, interval: i64) -> Result<DevicePoll> {
        let mut t = self.db().begin("host-device").await?;
        let c: Option<DeviceCode> = t
            .one(
                "SELECT payload FROM device_codes WHERE device_code_hash=$1",
                args![h],
            )
            .await?;
        let result = if let Some(mut c) = c {
            if c.state == DeviceState::Redeemed {
                DevicePoll::Invalid
            } else if c.state == DeviceState::Denied {
                DevicePoll::Denied
            } else if c.expires_at <= now {
                DevicePoll::Expired
            } else {
                let slow = c
                    .last_poll_at
                    .is_some_and(|at| now.saturating_sub(at) < interval);
                c.last_poll_at = Some(now);
                t.save_code(&c).await?;
                if slow {
                    DevicePoll::SlowDown
                } else if c.state == DeviceState::Approved {
                    DevicePoll::Approved(c)
                } else {
                    DevicePoll::Pending
                }
            }
        } else {
            DevicePoll::Invalid
        };
        t.commit().await?;
        Ok(result)
    }
    async fn redeem_device(&self, h: &str, credential: Credential, now: i64) -> Result<()> {
        let mut t = self.db().begin("host-device").await?;
        let mut c: DeviceCode = t
            .one(
                "SELECT payload FROM device_codes WHERE device_code_hash=$1",
                args![h],
            )
            .await?
            .ok_or(StoreError::NotFound)?;
        if c.state != DeviceState::Approved
            || c.expires_at <= now
            || c.account_id.as_ref() != Some(&credential.account_id)
            || c.member_id.as_ref() != Some(&credential.member_id)
            || credential.kind != CredentialKind::Device
            || credential.name != c.label
            || credential.revoked_at.is_some()
        {
            return Err(StoreError::Conflict);
        }
        c.state = DeviceState::Redeemed;
        c.credential_id = Some(credential.id.clone());
        t.credential(&credential).await?;
        t.save_code(&c).await?;
        t.commit().await
    }
    async fn put_machine(&self, a: &str, m: Machine) -> Result<()> {
        self.hub_write(
            a,
            HubWrite {
                machines: vec![m],
                states: vec![("idle_since".into(), None)],
                ..HubWrite::default()
            },
        )
        .await
    }
    async fn machines(&self, a: &str) -> Result<Vec<Machine>> {
        self.db()
            .all(
                "SELECT payload FROM machines WHERE account_id=$1 ORDER BY name",
                args![a],
            )
            .await
    }
    async fn remove_machine(&self, a: &str, name: &str, tomb: Option<Tombstone>) -> Result<()> {
        if tomb.as_ref().is_some_and(|t| t.name != name) {
            return Err(StoreError::Conflict);
        }
        let mut t = self.db().begin(a).await?;
        let changes = HubWrite {
            remove_machines: vec![name.into()],
            tombstones: tomb.into_iter().collect(),
            ..HubWrite::default()
        };
        if !t.change_holders(a, &changes).await?.removed {
            return Err(StoreError::NotFound);
        }
        t.commit().await
    }
    async fn tombstones(&self, a: &str) -> Result<Vec<Tombstone>> {
        self.db()
            .all(
                "SELECT payload FROM machine_tombstones WHERE account_id=$1 ORDER BY name",
                args![a],
            )
            .await
    }
    async fn remove_tombstone(&self, a: &str, n: &str) -> Result<bool> {
        Ok(self
            .db()
            .execute(
                "DELETE FROM machine_tombstones WHERE account_id=$1 AND name=$2",
                args![a, n],
            )
            .await?
            > 0)
    }
    async fn put_endpoint(&self, a: &str, e: Endpoint) -> Result<()> {
        let (sql, args) = refresh_endpoints(
            matches!(self.db(), Database::Sqlite(_)),
            a,
            std::slice::from_ref(&e),
        )?;
        if self.db().execute(&sql, args).await? > 0 {
            return Ok(());
        }
        self.hub_write(
            a,
            HubWrite {
                endpoints: vec![e],
                ..HubWrite::default()
            },
        )
        .await
    }
    async fn claim_member(&self, a: &str, endpoint: &str) -> Result<Option<String>> {
        self.db()
            .rows(
                "SELECT claim_member FROM endpoints WHERE account_id=$1 AND id=$2",
                args![a, endpoint],
            )
            .await?
            .first()
            .ok_or(StoreError::NotFound)?
            .optional_text("claim_member")
    }
    async fn endpoints(&self, a: &str, m: Option<&str>) -> Result<Vec<Endpoint>> {
        match m {Some(m)=>self.db().all("SELECT payload FROM endpoints WHERE account_id=$1 AND machine=$2 ORDER BY machine,handle,id",args![a,m]).await,None=>self.db().all("SELECT payload FROM endpoints WHERE account_id=$1 ORDER BY machine,handle,id",args![a]).await}
    }
    async fn endpoints_waking(&self, a: &str, m: Option<&str>) -> Result<Vec<Endpoint>> {
        let waking = format!(
            "({})",
            "-0123456789"
                .chars()
                .map(|c| format!("fields LIKE '%\"waking_until\":{c}%'"))
                .collect::<Vec<_>>()
                .join(" OR ")
        );
        match m {
            Some(m) => self.db().all(&format!("SELECT payload FROM endpoints WHERE account_id=$1 AND machine=$2 AND {waking} ORDER BY machine,handle,id"), args![a, m]).await,
            None => self.db().all(&format!("SELECT payload FROM endpoints WHERE account_id=$1 AND {waking} ORDER BY machine,handle,id"), args![a]).await,
        }
    }
    async fn endpoints_named(&self, a: &str, m: &str, handles: &[String]) -> Result<Vec<Endpoint>> {
        let mut rows = Vec::new();
        for chunk in handles.chunks(500) {
            let marks = placeholders(3, chunk.len());
            let mut binds = args![a, m];
            binds.extend(chunk.iter().map(Bind::from));
            rows.extend(
                self.db()
                    .all::<Endpoint>(&format!("SELECT payload FROM endpoints WHERE account_id=$1 AND machine=$2 AND handle IN ({marks}) ORDER BY handle"), binds)
                    .await?,
            );
        }
        Ok(rows)
    }
    async fn remove_endpoint(&self, a: &str, id: &str) -> Result<bool> {
        let mut t = self.db().begin(a).await?;
        let changes = HubWrite {
            remove_endpoints: vec![id.into()],
            ..HubWrite::default()
        };
        let removed = t.change_holders(a, &changes).await?.removed;
        t.commit().await?;
        Ok(removed)
    }
    async fn hub_write(&self, a: &str, changes: HubWrite) -> Result<()> {
        let mut t = self.db().begin(a).await?;
        t.hub_write(a, changes).await?;
        t.commit().await
    }
    async fn store_message(
        &self,
        a: &str,
        m: Message,
        ds: Vec<NewDelivery>,
        i: Option<Idempotency>,
    ) -> Result<Vec<Delivery>> {
        self.route_message(a, m, ds, i, HubWrite::default()).await
    }
    async fn add_deliveries(
        &self,
        a: &str,
        message: &str,
        ds: Vec<NewDelivery>,
        changes: HubWrite,
    ) -> Result<Vec<Delivery>> {
        let mut t = self.db().begin(a).await?;
        let seqs = t.insert_deliveries(a, message, &ds).await?;
        let mut out = Vec::with_capacity(ds.len());
        for (d, seq) in ds.into_iter().zip(seqs) {
            out.push(Delivery {
                seq,
                message_id: message.to_owned(),
                endpoint: d.endpoint,
                expires_at: d.expires_at,
                acked_at: None,
                rejected_at: None,
                rejection: None,
                state: d.state,
            });
        }
        t.hub_write(a, changes).await?;
        t.commit().await?;
        Ok(out)
    }
    async fn add_deliveries_many(
        &self,
        a: &str,
        many: Vec<(String, Vec<NewDelivery>)>,
        changes: HubWrite,
    ) -> Result<Vec<Delivery>> {
        let mut t = self.db().begin(a).await?;
        let mut out = Vec::new();
        for (message, ds) in many {
            let seqs = t.insert_deliveries(a, &message, &ds).await?;
            for (d, seq) in ds.into_iter().zip(seqs) {
                out.push(Delivery {
                    seq,
                    message_id: message.clone(),
                    endpoint: d.endpoint,
                    expires_at: d.expires_at,
                    acked_at: None,
                    rejected_at: None,
                    rejection: None,
                    state: d.state,
                });
            }
        }
        t.hub_write(a, changes).await?;
        t.commit().await?;
        Ok(out)
    }
    async fn route_message(
        &self,
        a: &str,
        m: Message,
        ds: Vec<NewDelivery>,
        i: Option<Idempotency>,
        mut changes: HubWrite,
    ) -> Result<Vec<Delivery>> {
        valid(&m.envelope)?;
        let mut t = self.db().begin(a).await?;
        t.execute("INSERT INTO messages(account_id,id,thread,reply_to,kind,from_ep,to_addr,created_at,expires_at,payload,envelope) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11)",args![a,&m.id,&m.thread,&m.reply_to,&m.kind,&m.from_ep,&m.to_addr,m.created_at,m.expires_at,&json(&m)?,&m.envelope]).await?;
        let seqs = t.insert_deliveries(a, &m.id, &ds).await?;
        let mut out = Vec::with_capacity(ds.len());
        for (d, seq) in ds.into_iter().zip(seqs) {
            out.push(Delivery {
                seq,
                message_id: m.id.clone(),
                endpoint: d.endpoint,
                expires_at: d.expires_at,
                acked_at: None,
                rejected_at: None,
                rejection: None,
                state: d.state,
            });
        }
        if let Some(release) = &mut changes.release {
            delivery_sequences(&mut release.result, &out);
        }
        let fingerprint = changes.judge_fingerprint.take();
        t.hub_write(a, changes).await?;
        if let Some(mut i) = i {
            valid(&i.result)?;
            let mut result: serde_json::Value = parse(&i.result)?;
            if result["deliveries"].is_array() {
                delivery_sequences(&mut result, &out);
                i.result = result.to_string();
            }
            if let Some(digest) = fingerprint {
                t.execute(
                    KEEP_JUDGED,
                    args![
                        a,
                        &i.from_ep,
                        &i.client_id,
                        &digest,
                        &i.result,
                        i.created_at
                    ],
                )
                .await?;
            }
            t.execute("INSERT INTO idempotency(account_id,from_ep,client_id,created_at,payload,payload_hash,result) VALUES($1,$2,$3,$4,$5,$6,$7)",args![a,&i.from_ep,&i.client_id,i.created_at,&json(&i)?,&i.payload_hash,&i.result]).await?;
        }
        t.commit().await?;
        Ok(out)
    }
    async fn message(&self, a: &str, id: &str) -> Result<Option<Message>> {
        self.db()
            .one(
                "SELECT payload FROM messages WHERE account_id=$1 AND id=$2",
                args![a, id],
            )
            .await
    }
    async fn stored_bytes(&self, a: &str) -> Result<u64> {
        let sql = match self.db() {
            Database::Sqlite(_) => {
                "SELECT (SELECT COALESCE(SUM(length(CAST(json_extract(envelope,'$.body.text') AS BLOB))),0) FROM messages m WHERE account_id=$1 AND NOT EXISTS (SELECT 1 FROM xinbox x WHERE x.account_id=m.account_id AND x.id=m.id))+(SELECT COALESCE(SUM(length(CAST(message AS BLOB))),0) FROM xinbox WHERE account_id=$1) AS n"
            }
            Database::Postgres(_) => {
                "SELECT ((SELECT COALESCE(SUM(octet_length(replace(envelope, E'\\\\u0000', E'\\\\u0001')::jsonb #>> '{body,text}')),0) FROM messages m WHERE account_id=$1 AND NOT EXISTS (SELECT 1 FROM xinbox x WHERE x.account_id=m.account_id AND x.id=m.id))+(SELECT COALESCE(SUM(octet_length(message)),0) FROM xinbox WHERE account_id=$1))::bigint AS n"
            }
        };
        Ok(self
            .db()
            .rows(sql, args![a])
            .await?
            .first()
            .ok_or(StoreError::NotFound)?
            .int("n")? as u64)
    }
    async fn sent_count(&self, a: &str, since: i64) -> Result<i64> {
        self.db().rows("SELECT COUNT(*) AS n FROM messages WHERE account_id=$1 AND created_at>=$2 AND from_ep!='system' AND NOT EXISTS (SELECT 1 FROM xinbox x WHERE x.account_id=messages.account_id AND x.id=messages.id)",args![a,since]).await?.first().ok_or(StoreError::NotFound)?.int("n")
    }
    async fn messages(
        &self,
        a: &str,
        thread: Option<&str>,
        since: i64,
        limit: usize,
    ) -> Result<Vec<Message>> {
        let limit = limit.clamp(1, 2001) as i64;
        self.db().all("SELECT payload FROM messages WHERE account_id=$1 AND created_at>=$2 AND ($3 IS NULL OR thread=$3) AND NOT EXISTS (SELECT 1 FROM xinbox x WHERE x.account_id=messages.account_id AND x.id=messages.id) ORDER BY created_at,id LIMIT $4",args![a,since,&thread.map(str::to_owned),limit]).await
    }
    async fn machine_busy(&self, a: &str, machine: &str, now: i64) -> Result<bool> {
        let queued = self.db().rows("SELECT 1 FROM deliveries d JOIN endpoints e ON e.account_id=d.account_id AND e.id=d.endpoint WHERE d.account_id=$1 AND e.machine=$2 AND d.acked_at IS NULL AND d.expires_at>$3 LIMIT 1",args![a,machine,now]).await?;
        if !queued.is_empty() {
            return Ok(true);
        }
        Ok(!self.db().rows("SELECT 1 FROM messages m JOIN endpoints e ON e.account_id=m.account_id AND e.id=m.from_ep WHERE m.account_id=$1 AND e.machine=$2 AND m.kind='request' AND m.expires_at>$3 AND NOT EXISTS (SELECT 1 FROM messages r WHERE r.account_id=m.account_id AND r.reply_to=m.id AND r.kind='reply') LIMIT 1",args![a,machine,now]).await?.is_empty())
    }
    async fn pending_machine(
        &self,
        a: &str,
        m: &str,
        after: i64,
        now: i64,
        limit: usize,
    ) -> Result<Vec<Delivery>> {
        self.pending_machine_x(a, m, after, after, now, limit).await
    }
    async fn pending_machine_x(
        &self,
        a: &str,
        machine: &str,
        after: i64,
        xafter: i64,
        now: i64,
        limit: usize,
    ) -> Result<Vec<Delivery>> {
        self.db().rows("SELECT d.seq,d.message_id,d.endpoint,d.expires_at,d.acked_at,d.rejected_at,d.rejection,d.state FROM deliveries d JOIN endpoints e ON e.account_id=d.account_id AND e.id=d.endpoint LEFT JOIN xinbox x ON x.account_id=d.account_id AND x.seq=d.seq WHERE d.account_id=$1 AND e.machine=$2 AND e.token_hash IS NULL AND ((x.seq IS NULL AND d.seq>$3) OR (x.seq>$6 AND x.endpoint=e.id AND EXISTS (SELECT 1 FROM contacts c WHERE c.account_id=x.account_id AND c.peer_id=x.from_account AND c.state='active' AND c.dir!='out'))) AND d.expires_at>$4 AND d.acked_at IS NULL AND d.rejected_at IS NULL ORDER BY d.seq LIMIT $5",args![a,machine,after,now,limit.clamp(1,200) as i64,xafter]).await?.iter().map(delivery).collect()
    }
    async fn thread_member(&self, a: &str, thread: &str, endpoint: &str) -> Result<bool> {
        Ok(!self.db().rows("SELECT 1 FROM messages m WHERE m.account_id=$1 AND m.thread=$2 AND (m.from_ep=$3 OR EXISTS (SELECT 1 FROM deliveries d WHERE d.account_id=m.account_id AND d.message_id=m.id AND d.endpoint=$3)) LIMIT 1",args![a,thread,endpoint]).await?.is_empty())
    }
    async fn member_messages(
        &self,
        a: &str,
        endpoint: &str,
        reference: &str,
    ) -> Result<Vec<Message>> {
        let sql = "SELECT m.payload FROM messages m WHERE m.account_id=$1 AND (m.id=$3 OR (length($3)>=4 AND substr(m.id,length(m.id)-length($3)+1)=$3)) AND EXISTS (SELECT 1 FROM messages member WHERE member.account_id=m.account_id AND member.thread=m.thread AND (member.from_ep=$2 OR EXISTS (SELECT 1 FROM deliveries d WHERE d.account_id=member.account_id AND d.message_id=member.id AND d.endpoint=$2))) ORDER BY m.created_at DESC,m.id DESC LIMIT 2";
        let rows: Vec<Message> = self.db().all(sql, args![a, endpoint, reference]).await?;
        if let Some(exact) = rows.iter().find(|m| m.id == reference) {
            return Ok(vec![exact.clone()]);
        }
        Ok(rows)
    }
    async fn sent_messages(
        &self,
        a: &str,
        endpoint: &str,
        reference: &str,
    ) -> Result<Vec<Message>> {
        if reference == "last" {
            return self.db().all("SELECT payload FROM messages WHERE account_id=$1 AND from_ep=$2 ORDER BY created_at DESC,id DESC LIMIT 1", args![a, endpoint]).await;
        }
        let exact: Vec<Message> = self
            .db()
            .all(
                "SELECT payload FROM messages WHERE account_id=$1 AND from_ep=$2 AND id=$3",
                args![a, endpoint, reference],
            )
            .await?;
        if !exact.is_empty() || reference.chars().count() < 4 {
            return Ok(exact);
        }
        self.db().all("SELECT payload FROM messages WHERE account_id=$1 AND from_ep=$2 AND substr(id,length(id)-length($3)+1)=$3 ORDER BY created_at DESC,id DESC LIMIT 6", args![a, endpoint, reference]).await
    }
    async fn reference_deliveries(
        &self,
        a: &str,
        e: &str,
        reference: &str,
        now: i64,
    ) -> Result<Vec<Delivery>> {
        self.db().rows("SELECT seq,message_id,endpoint,expires_at,acked_at,rejected_at,rejection,state FROM deliveries WHERE account_id=$1 AND endpoint=$2 AND expires_at>$4 AND ($3='last' OR message_id=$3 OR CAST(seq AS TEXT)=$3 OR (length($3)>=4 AND substr(message_id,length(message_id)-length($3)+1)=$3)) ORDER BY seq DESC LIMIT 50", args![a, e, reference, now]).await?.iter().map(delivery).collect()
    }
    async fn message_deliveries(&self, a: &str, message: &str) -> Result<Vec<Delivery>> {
        self.db().rows("SELECT seq,message_id,endpoint,expires_at,acked_at,rejected_at,rejection,state FROM deliveries WHERE account_id=$1 AND message_id=$2 ORDER BY seq",args![a,message]).await?.iter().map(|r|Ok(Delivery{seq:r.int("seq")?,message_id:r.text("message_id")?,endpoint:r.text("endpoint")?,expires_at:r.int("expires_at")?,acked_at:r.optional_int("acked_at")?,rejected_at:r.optional_int("rejected_at")?,rejection:r.optional_text("rejection")?,state:r.text("state")?})).collect()
    }
    async fn deliveries(&self, a: &str, e: &str, after: i64) -> Result<Vec<Delivery>> {
        self.db().rows("SELECT seq,message_id,endpoint,expires_at,acked_at,rejected_at,rejection,state FROM deliveries WHERE account_id=$1 AND endpoint=$2 AND seq>$3 ORDER BY seq",args![a,e,after]).await?.iter().map(|r|Ok(Delivery{seq:r.int("seq")?,message_id:r.text("message_id")?,endpoint:r.text("endpoint")?,expires_at:r.int("expires_at")?,acked_at:r.optional_int("acked_at")?,rejected_at:r.optional_int("rejected_at")?,rejection:r.optional_text("rejection")?,state:r.text("state")?})).collect()
    }
    async fn open_deliveries(
        &self,
        a: &str,
        e: &str,
        after: i64,
        now: i64,
        limit: usize,
    ) -> Result<Vec<Delivery>> {
        self.db().rows("SELECT seq,message_id,endpoint,expires_at,acked_at,rejected_at,rejection,state FROM deliveries WHERE account_id=$1 AND endpoint=$2 AND seq>$3 AND acked_at IS NULL AND rejected_at IS NULL AND expires_at>$4 AND (NOT EXISTS (SELECT 1 FROM xinbox x WHERE x.account_id=deliveries.account_id AND x.seq=deliveries.seq) OR EXISTS (SELECT 1 FROM xinbox x JOIN contacts c ON c.account_id=x.account_id AND c.peer_id=x.from_account JOIN endpoints e ON e.account_id=x.account_id AND e.id=deliveries.endpoint WHERE x.account_id=deliveries.account_id AND x.seq=deliveries.seq AND c.state='active' AND c.dir!='out' AND e.token_hash IS NULL AND x.endpoint=e.id)) ORDER BY seq LIMIT $5", args![a,e,after,now,limit.clamp(1,200) as i64]).await?.iter().map(delivery).collect()
    }
    async fn open_delivery_counts(
        &self,
        a: &str,
        endpoints: &[String],
        now: i64,
    ) -> Result<std::collections::HashMap<String, i64>> {
        if endpoints.is_empty() {
            return Ok(std::collections::HashMap::new());
        }
        let list = match self.db() {
            Database::Sqlite(_) => "IN (SELECT value FROM json_each($2))",
            Database::Postgres(_) => {
                "= ANY(ARRAY(SELECT jsonb_array_elements_text(CAST($2 AS jsonb))))"
            }
        };
        let sql = format!(
            "SELECT endpoint,COUNT(*) AS n FROM deliveries WHERE account_id=$1 AND endpoint {list} AND acked_at IS NULL AND rejected_at IS NULL AND expires_at>$3 AND (NOT EXISTS (SELECT 1 FROM xinbox x WHERE x.account_id=deliveries.account_id AND x.seq=deliveries.seq) OR EXISTS (SELECT 1 FROM xinbox x JOIN contacts c ON c.account_id=x.account_id AND c.peer_id=x.from_account JOIN endpoints e ON e.account_id=x.account_id AND e.id=deliveries.endpoint WHERE x.account_id=deliveries.account_id AND x.seq=deliveries.seq AND c.state='active' AND c.dir!='out' AND e.token_hash IS NULL AND x.endpoint=e.id)) GROUP BY endpoint"
        );
        self.db()
            .rows(&sql, args![a, &json(&endpoints)?, now])
            .await?
            .iter()
            .map(|r| Ok((r.text("endpoint")?, r.int("n")?)))
            .collect()
    }
    async fn open_delivery_count(&self, a: &str, e: &str, now: i64) -> Result<i64> {
        self.db().rows("SELECT COUNT(*) AS n FROM deliveries WHERE account_id=$1 AND endpoint=$2 AND acked_at IS NULL AND rejected_at IS NULL AND expires_at>$3 AND (NOT EXISTS (SELECT 1 FROM xinbox x WHERE x.account_id=deliveries.account_id AND x.seq=deliveries.seq) OR EXISTS (SELECT 1 FROM xinbox x JOIN contacts c ON c.account_id=x.account_id AND c.peer_id=x.from_account JOIN endpoints e ON e.account_id=x.account_id AND e.id=deliveries.endpoint WHERE x.account_id=deliveries.account_id AND x.seq=deliveries.seq AND c.state='active' AND c.dir!='out' AND e.token_hash IS NULL AND x.endpoint=e.id))", args![a,e,now]).await?[0].int("n")
    }
    async fn reply_delivery(
        &self,
        a: &str,
        e: &str,
        request: &str,
        now: i64,
    ) -> Result<Option<Delivery>> {
        self.db().rows("SELECT d.seq,d.message_id,d.endpoint,d.expires_at,d.acked_at,d.rejected_at,d.rejection,d.state FROM deliveries d JOIN messages m ON m.account_id=d.account_id AND m.id=d.message_id JOIN messages asked ON asked.account_id=m.account_id AND asked.id=m.reply_to WHERE d.account_id=$1 AND d.endpoint=$2 AND asked.id=$3 AND asked.from_ep=$2 AND m.kind='reply' AND d.expires_at>$4 AND (EXISTS (SELECT 1 FROM deliveries addressed WHERE addressed.account_id=m.account_id AND addressed.message_id=asked.id AND addressed.endpoint=m.from_ep) OR NOT EXISTS (SELECT 1 FROM deliveries addressed WHERE addressed.account_id=m.account_id AND addressed.message_id=asked.id)) AND (NOT EXISTS (SELECT 1 FROM xinbox x WHERE x.account_id=d.account_id AND x.seq=d.seq) OR EXISTS (SELECT 1 FROM xinbox x JOIN contacts c ON c.account_id=x.account_id AND c.peer_id=x.from_account WHERE x.account_id=d.account_id AND x.seq=d.seq AND c.state='active' AND c.dir!='out')) ORDER BY d.seq LIMIT 1", args![a,e,request,now]).await?.first().map(delivery).transpose()
    }
    async fn update_delivery(&self, a: &str, d: Delivery) -> Result<()> {
        valid(&d.state)?;
        if self.db().execute("UPDATE deliveries SET acked_at=$1,rejected_at=$2,rejection=$3,state=$4 WHERE account_id=$5 AND seq=$6 AND message_id=$7 AND endpoint=$8 AND expires_at=$9",args![d.acked_at,d.rejected_at,&d.rejection,&d.state,a,d.seq,&d.message_id,&d.endpoint,d.expires_at]).await?==0 {return Err(StoreError::NotFound);}
        Ok(())
    }
    async fn idempotency(&self, a: &str, f: &str, c: &str) -> Result<Option<Idempotency>> {
        self.db().one("SELECT payload FROM idempotency WHERE account_id=$1 AND from_ep=$2 AND client_id=$3",args![a,f,c]).await
    }
    async fn delete_thread(&self, a: &str, thread: &str) -> Result<u64> {
        let mut t = self.db().begin(a).await?;
        t.execute("DELETE FROM deliveries WHERE account_id=$1 AND message_id IN (SELECT id FROM messages WHERE account_id=$1 AND thread=$2)",args![a, thread]).await?;
        let n = t
            .execute(
                "DELETE FROM messages WHERE account_id=$1 AND thread=$2",
                args![a, thread],
            )
            .await?;
        t.commit().await?;
        Ok(n)
    }
    async fn purge_messages(&self, a: &str, now: i64, before: i64) -> Result<u64> {
        let mut t = self.db().begin(a).await?;
        let n = t
            .execute(
                "DELETE FROM messages WHERE account_id=$1 AND expires_at<=$2",
                args![a, now],
            )
            .await?;
        t.execute(
            "DELETE FROM idempotency WHERE account_id=$1 AND created_at<$2",
            args![a, before],
        )
        .await?;
        t.commit().await?;
        Ok(n)
    }
    async fn topics(&self, a: &str) -> Result<Vec<TopicRecord>> {
        self.db()
            .rows(
                "SELECT * FROM topics WHERE account_id=$1 ORDER BY name",
                args![a],
            )
            .await?
            .iter()
            .map(topic_row)
            .collect()
    }
    async fn topic(&self, a: &str, name: &str) -> Result<Option<TopicRecord>> {
        self.db()
            .rows(
                "SELECT * FROM topics WHERE account_id=$1 AND name=$2",
                args![a, name],
            )
            .await?
            .first()
            .map(topic_row)
            .transpose()
    }
    async fn topic_members(&self, a: &str, topic: &str) -> Result<Vec<(String, bool)>> {
        self.db()
            .rows("SELECT endpoint,publish FROM topic_members WHERE account_id=$1 AND topic=$2 ORDER BY endpoint", args![a, topic])
            .await?
            .iter()
            .map(|r| Ok((r.text("endpoint")?, r.int("publish")? != 0)))
            .collect()
    }
    async fn topic_subs(&self, a: &str, topic: &str) -> Result<Vec<TopicSub>> {
        self.db()
            .rows("SELECT endpoint,cursor,muted,at FROM topic_subs WHERE account_id=$1 AND topic=$2 ORDER BY at,endpoint", args![a, topic])
            .await?
            .iter()
            .map(|r| Ok(TopicSub { endpoint: r.text("endpoint")?, cursor: r.int("cursor")?, muted: r.int("muted")? != 0, at: r.int("at")? }))
            .collect()
    }
    async fn topic_xsubs(&self, a: &str, topic: &str) -> Result<Vec<TopicXSub>> {
        self.db()
            .rows(
                "SELECT * FROM topic_xsubs WHERE account_id=$1 AND topic=$2 ORDER BY at,peer",
                args![a, topic],
            )
            .await?
            .iter()
            .map(|r| {
                Ok(TopicXSub {
                    peer_account: r.text("peer_account")?,
                    peer: r.text("peer")?,
                    address: r.text("address")?,
                    cursor: r.int("cursor")?,
                    muted: r.int("muted")? != 0,
                    at: r.int("at")?,
                })
            })
            .collect()
    }
    async fn topic_retained(&self, a: &str, topic: &str) -> Result<Vec<(i64, String)>> {
        self.db()
            .rows("SELECT seq,message_id FROM topic_retained WHERE account_id=$1 AND topic=$2 ORDER BY seq", args![a, topic])
            .await?
            .iter()
            .map(|r| Ok((r.int("seq")?, r.text("message_id")?)))
            .collect()
    }
    async fn states(
        &self,
        a: &str,
        keys: &[String],
    ) -> Result<std::collections::HashMap<String, String>> {
        if keys.is_empty() {
            return Ok(std::collections::HashMap::new());
        }
        let sql = match self.db() {
            Database::Sqlite(_) => {
                "SELECT key,payload FROM hub_state WHERE account_id=$1 AND key IN (SELECT value FROM json_each($2))"
            }
            Database::Postgres(_) => {
                "SELECT key,payload FROM hub_state WHERE account_id=$1 AND key = ANY(ARRAY(SELECT jsonb_array_elements_text(CAST($2 AS jsonb))))"
            }
        };
        self.db()
            .rows(sql, args![a, &json(&keys)?])
            .await?
            .iter()
            .map(|r| Ok((r.text("key")?, r.text("payload")?)))
            .collect()
    }
    async fn state(&self, a: &str, k: &str) -> Result<Option<String>> {
        self.db()
            .rows(
                "SELECT payload FROM hub_state WHERE account_id=$1 AND key=$2",
                args![a, k],
            )
            .await?
            .first()
            .map(|r| r.text("payload"))
            .transpose()
    }
    async fn put_state(&self, a: &str, k: &str, v: Option<&str>) -> Result<()> {
        if let Some(v) = v {
            valid(v)?;
            self.db().execute("INSERT INTO hub_state(account_id,key,payload) VALUES($1,$2,$3) ON CONFLICT(account_id,key) DO UPDATE SET payload=excluded.payload",args![a,k,v]).await?;
        } else {
            self.db()
                .execute(
                    "DELETE FROM hub_state WHERE account_id=$1 AND key=$2",
                    args![a, k],
                )
                .await?;
        }
        Ok(())
    }
    async fn append_pair(&self, a: &str, e: PairEvent, local: bool) -> Result<()> {
        let sql = insert_pairs(matches!(self.db(), Database::Sqlite(_)), local, false);
        self.db()
            .execute(&sql, args![a, &e.from_ep, &e.to_ep, e.at])
            .await?;
        Ok(())
    }
    async fn pairs(
        &self,
        a: &str,
        f: Option<&str>,
        to: Option<&str>,
        since: i64,
        local: bool,
    ) -> Result<Vec<PairEvent>> {
        let table = if local { "local_events" } else { "pair_events" };
        self.db().rows(&format!("SELECT from_ep,to_ep,at FROM {table} WHERE account_id=$1 AND at>=$2 AND ($3 IS NULL OR from_ep=$3) AND ($4 IS NULL OR to_ep=$4) ORDER BY at,from_ep,to_ep"),args![a,since,&f.map(str::to_owned),&to.map(str::to_owned)]).await?.iter().map(|r|Ok(PairEvent{from_ep:r.text("from_ep")?,to_ep:r.text("to_ep")?,at:r.int("at")?})).collect()
    }
    async fn tree_counts(
        &self,
        a: &str,
        machine: &str,
        root: &str,
        now: i64,
        retired_prefix: Option<&str>,
    ) -> Result<(usize, usize)> {
        let tree = sender_tree(matches!(self.db(), Database::Sqlite(_)));
        let sql = format!(
            "SELECT COUNT(*) FILTER (WHERE p.at>$1) AS minute_count,COUNT(*) AS hour_count
             FROM pair_events p
             LEFT JOIN endpoints s ON p.from_tree IS NULL AND s.account_id=p.account_id AND s.id=p.from_ep
             LEFT JOIN endpoints t ON p.to_kind IS NULL AND t.account_id=p.account_id AND t.id=p.to_ep
             WHERE p.account_id=$2 AND p.at>$3 AND COALESCE(p.from_tree,{tree})=$4
             AND COALESCE(p.to_kind,t.kind)<>'human'
             AND (p.to_kind IS NOT NULL OR $5 IS NULL OR t.machine<>'' OR substr(t.handle,1,length($5))<>$5)"
        );
        let args = args![
            now - 60_000,
            a,
            now - 3_600_000,
            &format!("{machine}/{root}"),
            &retired_prefix.map(str::to_owned),
        ];
        let rows = self.db().rows(&sql, args).await?;
        let row = rows.first().ok_or(StoreError::NotFound)?;
        Ok((
            row.int("minute_count")? as usize,
            row.int("hour_count")? as usize,
        ))
    }
    async fn append_event(&self, a: &str, log: EventLog, e: Event) -> Result<i64> {
        valid(&e.detail)?;
        let table = event_table(log);
        self.db().rows(&format!("INSERT INTO {table}(account_id,at,kind,endpoint,reference,detail) VALUES($1,$2,$3,$4,$5,$6) RETURNING id"),args![a,e.at,&e.kind,&e.endpoint,&e.reference,&e.detail]).await?.first().ok_or(StoreError::NotFound)?.int("id")
    }
    async fn events(&self, a: &str, log: EventLog, after: i64) -> Result<Vec<Event>> {
        self.db().rows(&format!("SELECT id,at,kind,endpoint,reference,detail FROM {} WHERE account_id=$1 AND id>$2 ORDER BY id",event_table(log)),args![a,after]).await?.iter().map(|r|Ok(Event{id:r.int("id")?,at:r.int("at")?,kind:r.text("kind")?,endpoint:r.optional_text("endpoint")?,reference:r.optional_text("reference")?,detail:r.text("detail")?})).collect()
    }
    async fn purge_events(&self, a: &str, before: i64) -> Result<()> {
        let mut t = self.db().begin(a).await?;
        for table in ["activity", "audit", "pair_events", "local_events"] {
            t.execute(
                &format!("DELETE FROM {table} WHERE account_id=$1 AND at<$2"),
                args![a, before],
            )
            .await?;
        }
        t.commit().await
    }

    async fn judge_enabled(&self, a: &str) -> Result<bool> {
        Ok(self
            .db()
            .rows(
                "SELECT enabled FROM judge_settings WHERE account_id=$1",
                args![a],
            )
            .await?
            .first()
            .map(|r| r.int("enabled"))
            .transpose()?
            .is_some_and(|n| n != 0))
    }
    async fn set_judge_enabled(&self, a: &str, enabled: bool, now: i64) -> Result<()> {
        self.db().execute("INSERT INTO judge_settings(account_id,enabled,updated_at) VALUES($1,$2,$3) ON CONFLICT(account_id) DO UPDATE SET enabled=excluded.enabled,updated_at=excluded.updated_at",args![a,i64::from(enabled),now]).await?;
        Ok(())
    }
    async fn mark_hub_credential(&self, a: &str, credential: &str, now: i64) -> Result<()> {
        self.db().execute("INSERT INTO hub_credentials(account_id,credential_id,at) VALUES($1,$2,$3) ON CONFLICT(account_id,credential_id) DO NOTHING",args![a,credential,now]).await?;
        Ok(())
    }
    async fn hub_credential(&self, a: &str, credential: &str) -> Result<bool> {
        Ok(!self
            .db()
            .rows(
                "SELECT 1 AS found FROM hub_credentials WHERE account_id=$1 AND credential_id=$2",
                args![a, credential],
            )
            .await?
            .is_empty())
    }
    fn atomic_judge_fingerprint(&self) -> bool {
        true
    }
    fn atomic_hold_release(&self) -> bool {
        true
    }
    async fn objective_recipient(&self, a: &str, endpoint: &str) -> Result<ObjectiveRecipient> {
        let rows = self
            .db()
            .rows(OBJECTIVE_RECIPIENT, args![a, endpoint])
            .await?;
        objective_recipient(endpoint, &rows)
    }
    async fn put_hold(&self, a: &str, h: Hold) -> Result<()> {
        valid(&h.params)?;
        valid(&h.origin)?;
        valid(&h.verdict)?;
        self.db().execute("INSERT INTO judge_holds(account_id,id,from_ep,client_id,params,origin,verdict,created_at,expires_at,state,reviewed_by,resolved_at,review) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13)",args![a,&h.id,&h.from_ep,&h.client_id,&h.params,&h.origin,&h.verdict,h.created_at,h.expires_at,&h.state,&h.by,h.resolved_at,&h.review]).await?;
        Ok(())
    }
    async fn hold(&self, a: &str, id: &str) -> Result<Option<Hold>> {
        Ok(self
            .db()
            .rows(
                &format!("SELECT {HOLD} FROM judge_holds WHERE account_id=$1 AND id=$2"),
                args![a, id],
            )
            .await?
            .first()
            .map(hold)
            .transpose()?)
    }
    async fn holds(&self, a: &str, state: Option<&str>, limit: i64) -> Result<Vec<Hold>> {
        self.db().rows(&format!("SELECT {HOLD} FROM judge_holds WHERE account_id=$1 AND ($2 IS NULL OR state=$2) ORDER BY created_at DESC,id DESC LIMIT $3"),args![a,&state.map(str::to_owned),limit]).await?.iter().map(hold).collect()
    }
    async fn waiting_hold(&self, a: &str, from: &str, client_id: &str) -> Result<Option<Hold>> {
        self.db()
            .rows(
                &format!(
                    "SELECT {HOLD} FROM judge_holds WHERE account_id=$1 AND from_ep=$2
                     AND client_id=$3 AND state IN ('held','releasing')
                     ORDER BY created_at DESC,id DESC LIMIT 1"
                ),
                args![a, from, client_id],
            )
            .await?
            .first()
            .map(hold)
            .transpose()
    }
    fn lists_waiting_hold_keys(&self) -> bool {
        true
    }
    async fn waiting_hold_keys(&self, a: &str, from: &str) -> Result<Vec<String>> {
        self.db()
            .rows(
                "SELECT client_id FROM judge_holds WHERE account_id=$1 AND from_ep=$2
                 AND client_id IS NOT NULL AND state IN ('held','releasing')
                 ORDER BY created_at DESC,id DESC",
                args![a, from],
            )
            .await?
            .iter()
            .map(|r| r.text("client_id"))
            .collect()
    }
    async fn due_holds(&self, a: &str, now: i64) -> Result<Vec<Hold>> {
        self.db().rows(&format!("SELECT {HOLD} FROM judge_holds WHERE account_id=$1 AND ((state IN ('held','releasing') AND expires_at<=$2) OR (state='held' AND review IS NOT NULL)) ORDER BY created_at,id"),args![a,now]).await?.iter().map(hold).collect()
    }
    async fn update_hold(&self, a: &str, h: Hold, expect: &str) -> Result<bool> {
        valid(&h.params)?;
        valid(&h.verdict)?;
        Ok(self.db().execute("UPDATE judge_holds SET params=$3,verdict=$4,state=$5,reviewed_by=$6,resolved_at=$7,review=$8 WHERE account_id=$1 AND id=$2 AND state=$9",args![a,&h.id,&h.params,&h.verdict,&h.state,&h.by,h.resolved_at,&h.review,expect]).await? == 1)
    }
    async fn hold_accounts(&self, now: i64) -> Result<Vec<Account>> {
        self.db().rows("SELECT a.payload FROM accounts a WHERE EXISTS (SELECT 1 FROM judge_holds h WHERE h.account_id=a.id AND ((h.state IN ('held','releasing') AND h.expires_at<=$1) OR (h.state='held' AND h.review IS NOT NULL)))", args![now])
            .await?.iter().map(DataRow::payload).collect()
    }
    async fn purge_holds(&self, a: &str, resolved_before: i64, sent_before: i64) -> Result<()> {
        let mut t = self.db().begin(a).await?;
        t.execute("DELETE FROM judge_holds WHERE account_id=$1 AND state IN ('released','refused','expired') AND resolved_at<=$2",args![a,resolved_before]).await?;
        t.execute(
            "DELETE FROM judge_sent WHERE account_id=$1 AND created_at<=$2",
            args![a, sent_before],
        )
        .await?;
        t.commit().await
    }
    async fn judge_sent(
        &self,
        a: &str,
        from: &str,
        client_id: &str,
        since: i64,
    ) -> Result<Option<(String, String)>> {
        self.db().rows("SELECT fingerprint,result FROM judge_sent WHERE account_id=$1 AND from_ep=$2 AND client_id=$3 AND created_at>$4",args![a,from,client_id,since]).await?.first().map(|r|Ok((r.text("fingerprint")?,r.text("result")?))).transpose()
    }
    async fn put_judge_sent(
        &self,
        a: &str,
        from: &str,
        client_id: &str,
        fingerprint: &str,
        result: &str,
        now: i64,
    ) -> Result<()> {
        valid(result)?;
        self.db()
            .execute(
                KEEP_JUDGED,
                args![a, from, client_id, fingerprint, result, now],
            )
            .await?;
        Ok(())
    }
}
fn event_table(log: EventLog) -> &'static str {
    match log {
        EventLog::Activity => "activity",
        EventLog::Audit => "audit",
    }
}
const HOLD: &str = "id,from_ep,client_id,params,origin,verdict,created_at,expires_at,state,reviewed_by,resolved_at,review";
fn hold(r: &DataRow) -> Result<Hold> {
    Ok(Hold {
        id: r.text("id")?,
        from_ep: r.text("from_ep")?,
        client_id: r.optional_text("client_id")?,
        params: r.text("params")?,
        origin: r.text("origin")?,
        verdict: r.text("verdict")?,
        created_at: r.int("created_at")?,
        expires_at: r.int("expires_at")?,
        state: r.text("state")?,
        by: r.optional_text("reviewed_by")?,
        resolved_at: r.optional_int("resolved_at")?,
        review: r.optional_text("review")?,
    })
}
