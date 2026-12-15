#![cfg(feature = "engine")]
mod support;

use async_trait::async_trait;
use futures_util::future::join_all;
use scp_core::protocol::{ErrorCode, RelayError};
use scp_objectives::{
    engine::{Dialect, ObjSql, Objectives, Res, Row, SnapshotReader, SqlValue, sql::TxWork},
    store::{PostgresObjStore, SqliteObjStore},
    types::ObjCaller,
};
use serde_json::{Value, json};
use std::{
    cell::Cell,
    future::Future,
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst},
    },
    time::Duration,
};
use support::{Host, World, human, pg_pool};
use tokio::{sync::Barrier, time::timeout};

const PEER: &str = "ep_peer";
const REQUEST: &str = "obj_review_request";
const DECIDE: &str = "obj_review_decide";
const UPDATE: &str = "obj_update";

async fn bounded<F: Future>(work: F) -> F::Output {
    timeout(Duration::from_secs(120), Box::pin(work))
        .await
        .expect("review operation timed out")
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Point {
    FirstRead,
    ReadEnded,
    ReplayStored,
    BeforeCommit,
    Committed,
}

struct Pause {
    point: Point,
    arrived: Barrier,
    resume: Barrier,
}

tokio::task_local! {
    static STOP: (Arc<Pause>, Cell<bool>);
    static STRICT: ();
    static GATED_WRITE: ();
    static GATE_CASE: String;
}

fn gate_case() -> String {
    GATE_CASE.try_with(Clone::clone).unwrap_or_default()
}

impl Pause {
    fn new(point: Point, readers: usize) -> Arc<Self> {
        Arc::new(Self {
            point,
            arrived: Barrier::new(readers + 1),
            resume: Barrier::new(readers + 1),
        })
    }

    async fn run<F: Future>(self: &Arc<Self>, work: F) -> F::Output {
        STOP.scope((self.clone(), Cell::new(false)), work).await
    }

    async fn wait(&self, barrier: &Barrier) {
        timeout(Duration::from_secs(20), barrier.wait())
            .await
            .unwrap_or_else(|_| panic!("timed out at {:?} {}", self.point, gate_case()));
    }

    async fn hit(point: Point) -> bool {
        let stop = STOP.try_with(|(pause, seen)| {
            (pause.point == point && !seen.replace(true)).then(|| pause.clone())
        });
        if let Ok(Some(pause)) = stop {
            pause.wait(&pause.arrived).await;
            pause.wait(&pause.resume).await;
            return true;
        }
        false
    }
}

async fn during<F: Future, G: Future>(point: Point, work: F, other: G) -> (F::Output, G::Output) {
    let pause = Pause::new(point, 1);
    tokio::join!(pause.run(work), async {
        pause.wait(&pause.arrived).await;
        let result = other.await;
        pause.wait(&pause.resume).await;
        result
    })
}

#[derive(Default)]
struct Counts {
    passes: AtomicUsize,
    reads: AtomicUsize,
    upkeep: AtomicUsize,
    attempts: AtomicUsize,
    acquired: AtomicUsize,
    links: AtomicUsize,
    items: AtomicUsize,
    members: AtomicUsize,
    pages: Mutex<Vec<usize>>,
}

struct Probe {
    inner: Arc<dyn ObjSql>,
    counts: Counts,
    rollback: AtomicBool,
    check_isolation: AtomicBool,
}

#[async_trait]
impl ObjSql for Probe {
    fn dialect(&self) -> Dialect {
        self.inner.dialect()
    }

    async fn all(&self, query: &str, params: &[SqlValue]) -> Res<Vec<Row>> {
        if STRICT.try_with(|_| ()).is_ok() {
            assert_eq!(self.in_transaction(), Some(true), "{} {query}", gate_case());
            assert_eq!(
                self.in_write_transaction(),
                Some(false),
                "{} {query}",
                gate_case()
            );
            assert!(
                query.trim_start().starts_with("SELECT"),
                "{} {query}",
                gate_case()
            );
        }
        if GATED_WRITE.try_with(|_| ()).is_ok() {
            assert_eq!(
                self.in_write_transaction(),
                Some(true),
                "{} {query}",
                gate_case()
            );
        }
        let rows = self.inner.all(query, params).await?;
        if query.starts_with("UPDATE obj_spaces SET checked_on") {
            assert_eq!(
                self.in_write_transaction(),
                Some(true),
                "{} {query}",
                gate_case()
            );
            self.counts.upkeep.fetch_add(1, SeqCst);
        }
        if query.starts_with("SELECT r.*, p.latest_id FROM obj_reviews") {
            assert_eq!(params.last(), Some(&SqlValue::Int(200)));
            self.counts.pages.lock().unwrap().push(rows.len());
        }
        if query.starts_with("SELECT item, url, kind, meta FROM obj_links") {
            self.counts.links.fetch_add(1, SeqCst);
        }
        if query == "SELECT * FROM obj_items WHERE id = ?" {
            self.counts.items.fetch_add(1, SeqCst);
        }
        if query.starts_with("SELECT principal, role, tree FROM obj_members") {
            self.counts.members.fetch_add(1, SeqCst);
        }
        if query.contains("INTO obj_idem ") {
            Pause::hit(Point::ReplayStored).await;
        }
        if self.in_write_transaction() == Some(false) && Pause::hit(Point::FirstRead).await {
            // Include private evidence such as contributors, absent from the returned pins.
            assert_eq!(
                self.inner.all(query, params).await?,
                rows,
                "{} {query}",
                gate_case()
            );
        }
        Ok(rows)
    }

    async fn transaction<'a>(&'a self, work: TxWork<'a>) -> Res<Value> {
        self.counts.attempts.fetch_add(1, SeqCst);
        let result = self.inner.transaction(Box::pin(async move {
            self.counts.acquired.fetch_add(1, SeqCst);
            assert_eq!(self.in_write_transaction(), Some(true), "{}", gate_case());
            if self.check_isolation.load(SeqCst) {
                let rows = self.inner.all(
                    "SELECT current_setting('default_transaction_isolation') AS configured,
                            current_setting('transaction_isolation') AS actual",
                    &[],
                ).await?;
                assert_eq!(rows[0].str("configured")?, "repeatable read");
                assert_eq!(rows[0].str("actual")?, "read committed");
            }
            let value = work.await?;
            if self.rollback.swap(false, SeqCst) {
                let staged = self.inner.all(
                    "SELECT id FROM obj_reviews WHERE state = 'dismissed' AND dismissal = 'ineligible'",
                    &[],
                ).await?;
                assert_eq!(staged.len(), 1);
                return Err(RelayError::new(ErrorCode::Unavailable, "rolled back"));
            }
            Pause::hit(Point::BeforeCommit).await;
            Ok(value)
        })).await?;
        Pause::hit(Point::Committed).await;
        Ok(result)
    }

    async fn read<'a>(&'a self, work: TxWork<'a>) -> Res<Value> {
        self.counts.reads.fetch_add(1, SeqCst);
        self.inner.read(work).await
    }

    fn snapshots(&self) -> bool {
        self.inner.snapshots()
    }

    fn concurrent_reader(&self) -> Option<&dyn SnapshotReader> {
        self.inner
            .concurrent_reader()
            .map(|_| self as &dyn SnapshotReader)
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

#[async_trait]
impl SnapshotReader for Probe {
    async fn read_only<'a>(&'a self, work: TxWork<'a>) -> Res<Value> {
        self.counts.passes.fetch_add(1, SeqCst);
        let reader = self.inner.concurrent_reader().unwrap();
        let out = STRICT.scope((), reader.read_only(work)).await;
        Pause::hit(Point::ReadEnded).await;
        out
    }
}

struct TempDir(PathBuf);

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

struct Home {
    a: World,
    b: World,
    probe: Arc<Probe>,
    peer: ObjCaller,
    _dir: Option<TempDir>,
}

impl Home {
    async fn new(concurrent: bool) -> Self {
        let dialect = if std::env::var("SCP_TEST_PG_URL").is_ok()
            || std::env::var("SCP_RELAY_TEST_PG").is_ok()
        {
            Dialect::Postgres
        } else {
            Dialect::Sqlite
        };
        let pool = pg_pool().await;
        let ([a, b], dir): ([Arc<dyn ObjSql>; 2], Option<TempDir>) = if let Some(pool) = pool {
            let key = rand::random::<i64>();
            let a = PostgresObjStore::from_pool(pool.clone()).with_lock_key(key);
            let b = PostgresObjStore::from_pool(pool).with_lock_key(key);
            ([Arc::new(a), Arc::new(b)], None)
        } else {
            let path =
                std::env::temp_dir().join(format!("obj_review_{:016x}", rand::random::<u64>()));
            std::fs::create_dir(&path).unwrap();
            let file = path.join("home.db");
            let file = file.to_str().unwrap();
            let a = SqliteObjStore::open(file).await.unwrap();
            let b = SqliteObjStore::open(file).await.unwrap();
            ([Arc::new(a), Arc::new(b)], Some(TempDir(path)))
        };
        for store in [&a, &b] {
            assert_eq!(store.dialect(), dialect);
            assert!(store.concurrent_reader().is_some());
            if dialect == Dialect::Sqlite {
                let mode = store.all("PRAGMA journal_mode", &[]).await.unwrap();
                assert_eq!(mode[0].str("journal_mode").unwrap(), "wal");
            }
        }
        let probe = Arc::new(Probe {
            inner: b,
            counts: Counts::default(),
            rollback: AtomicBool::new(false),
            check_isolation: AtomicBool::new(false),
        });
        let a = World::with_reviews(a, concurrent).await;
        let b = World::with_reviews(probe.clone(), concurrent).await;
        let barrier = a.state.lock().unwrap().barrier.clone();
        for w in [&a, &b] {
            assert!(w.obj.reviews_enabled());
            w.agent(PEER);
            let mut s = w.state.lock().unwrap();
            s.barrier = barrier.clone();
            s.controllers.insert(PEER.into(), Some("ep_bob".into()));
        }
        let peer = b.agent(PEER);
        a.ok(
            &human(),
            "obj_space_create",
            json!({
                "slug":"scp", "key":"SCP", "access":"org_write",
                "settings":{"review":{"mode":"required","reviewer":"either"}}
            }),
        )
        .await;
        // A cold engine takes a separate identity writer before its first client operation.
        b.ok(&human(), "obj_spaces", json!({"reviews":true})).await;
        Self {
            a,
            b,
            probe,
            peer,
            _dir: dir,
        }
    }

    async fn restart(&self) -> World {
        let state = self.b.state.clone();
        let obj = Objectives::new(self.probe.clone(), Arc::new(Host(state.clone())), None)
            .with_concurrent_reads();
        obj.migrate().await.unwrap();
        assert!(obj.reviews_enabled());
        World { obj, state }
    }

    async fn approve(&self, id: &str) -> Value {
        let round = request(&self.a, id, PEER).await;
        self.a
            .ok(&self.peer, DECIDE, verdict(id, &round["id"]))
            .await["review"]
            .clone()
    }

    async fn assert_frames(&self) {
        let rows = self
            .a
            .obj
            .sql()
            .all(
                "SELECT seq, id, actor, changes FROM obj_events ORDER BY seq",
                &[],
            )
            .await
            .unwrap();
        let mut frames = self.a.state.lock().unwrap().emitted.clone();
        frames.extend(self.b.state.lock().unwrap().emitted.clone());
        frames.sort_by_key(|e| e.seq);
        assert_eq!(rows.len(), frames.len());
        for (row, frame) in rows.iter().zip(frames) {
            assert_eq!(row.int("seq").unwrap(), frame.seq);
            assert_eq!(row.str("id").unwrap(), frame.event.id);
            assert_eq!(row.str("actor").unwrap(), frame.event.actor);
            let changes = row
                .opt_str("changes")
                .unwrap()
                .unwrap_or_else(|| "null".into());
            assert_eq!(
                serde_json::from_str::<Value>(&changes).unwrap(),
                json!(frame.event.changes)
            );
        }
    }
}

async fn issue(w: &World) -> String {
    w.ok(
        &human(),
        "obj_create",
        json!({"space":"scp","kind":"issue","title":"Draft"}),
    )
    .await["id"]
        .as_str()
        .unwrap()
        .to_owned()
}

async fn history(w: &World, id: &str) -> Value {
    w.ok(&human(), "obj_reviews", json!({"item":id})).await
}

fn pins(id: &str, reviewer: &str, page: &Value) -> Value {
    json!({
        "item":id, "reviewer":reviewer, "if_version":page["version"],
        "if_material":page["material"], "if_review":page["latest_id"]
    })
}

async fn request(w: &World, id: &str, reviewer: &str) -> Value {
    let params = pins(id, reviewer, &history(w, id).await);
    w.ok(&human(), REQUEST, params).await["review"].clone()
}

fn verdict(id: &str, round: &Value) -> Value {
    json!({"item":id, "review":round, "decision":"approved"})
}

fn close(id: &str) -> Value {
    json!({"item":id, "set":{"state":"done"}})
}

fn refused(error: RelayError, reason: &str) {
    assert_eq!(
        error.code,
        ErrorCode::ScopeRefused,
        "{} {error:?}",
        gate_case()
    );
    let actual = error
        .detail
        .as_ref()
        .and_then(|d| d.get("reason"))
        .and_then(Value::as_str);
    assert_eq!(actual, Some(reason), "{} {error:?}", gate_case());
}

async fn count(w: &World, query: &str) -> i64 {
    w.obj.sql().all(query, &[]).await.unwrap()[0]
        .int("n")
        .unwrap()
}

#[derive(Debug, PartialEq)]
struct Effects {
    tables: Vec<Vec<Row>>,
    journal: Vec<(String, Value)>,
    frames: [usize; 2],
}

async fn effects(home: &Home) -> Effects {
    let mut tables = Vec::new();
    for query in [
        "SELECT * FROM obj_spaces ORDER BY id",
        "SELECT * FROM obj_items ORDER BY id",
        "SELECT * FROM obj_links ORDER BY id",
        "SELECT * FROM obj_review_items ORDER BY item",
        "SELECT * FROM obj_reviews ORDER BY id",
        "SELECT * FROM obj_events ORDER BY seq",
        "SELECT * FROM obj_notifs ORDER BY id",
        "SELECT * FROM obj_wakes ORDER BY item, at",
        "SELECT * FROM obj_idem ORDER BY caller, client_id",
    ] {
        tables.push(home.a.obj.sql().all(query, &[]).await.unwrap());
    }
    Effects {
        tables,
        journal: home.a.journal().await,
        frames: [&home.a, &home.b].map(|w| w.state.lock().unwrap().emitted.len()),
    }
}

fn winner(left: Res<Value>, right: Res<Value>) -> (Value, RelayError) {
    match (left, right) {
        (Ok(v), Err(e)) | (Err(e), Ok(v)) => (v, e),
        pair => panic!("expected exactly one winner, got {pair:?}"),
    }
}

async fn race_close(home: &Home, reopen: bool) {
    let h = human();
    let id = issue(&home.a).await;
    let child = if reopen {
        home.a
            .ok(
                &h,
                "obj_create",
                json!({
                    "parent":id, "kind":"issue", "state":"canceled", "title":"Part"
                }),
            )
            .await
    } else {
        Value::Null
    };
    let approved = home.approve(&id).await;
    let other = if reopen {
        json!({"item":child["id"], "set":{"state":"todo"}})
    } else {
        json!({"item":id, "set":{"body":"Revised"}})
    };
    let (done, edit) = tokio::join!(
        home.a.call(&h, UPDATE, close(&id)),
        home.b.call(&h, UPDATE, other),
    );
    let closed = done.is_ok();
    let (result, error) = winner(done, edit);
    let item = home.a.ok(&h, "obj_get", json!({"item":id})).await;
    let history = history(&home.b, &id).await;
    assert_eq!(history["reviews"].as_array().unwrap().len(), 1);
    let round = &history["reviews"][0];
    assert_eq!(round["id"], approved["id"]);
    assert_eq!(round["decision"], "approved");
    if closed {
        refused(error, "reopen_first");
        assert_eq!(item["state"], "done");
        assert_eq!(item["version"], result["version"]);
        assert_eq!(round["used_version"], result["version"]);
        assert_eq!(history["material"], approved["material"]);
    } else {
        refused(error, "review_required");
        assert_ne!(item["state"], "done");
        assert_eq!(round["state"], "dismissed");
        assert_eq!(round["dismissal"], "material_changed");
        assert!(round["used_version"].is_null());
        assert_ne!(history["material"], approved["material"]);
    }
    if reopen {
        let part = home.b.ok(&h, "obj_get", json!({"item":child["id"]})).await;
        assert_eq!(part["state"], if closed { "canceled" } else { "todo" });
    } else {
        assert_eq!(item["body"], if closed { "" } else { "Revised" });
    }
    let uses = home.a.obj.sql().all(
        "SELECT seq FROM obj_events WHERE item = ? AND summary = 'Independent review approval used'",
        &[id.into()],
    ).await.unwrap();
    assert_eq!(uses.len(), usize::from(closed));
}

#[tokio::test]
async fn e7_two_writers() {
    bounded(async {
        let home = Home::new(true).await;
        let (a, b, peer) = (&home.a, &home.b, &home.peer);
        let h = human();
        let id = issue(a).await;
        let params = pins(&id, PEER, &history(a, &id).await);
        assert!(params["if_review"].is_null());
        let (left, right) = tokio::join!(
            a.call(&h, REQUEST, params.clone()),
            b.call(&h, REQUEST, params),
        );
        let (asked, error) = winner(left, right);
        refused(error, "review_stale");
        let round = &asked["review"]["id"];
        let mut one = verdict(&id, round);
        one["comment"] = json!("First");
        let mut two = verdict(&id, round);
        two["comment"] = json!("Second");
        let (left, right) = tokio::join!(a.call(peer, DECIDE, one), b.call(peer, DECIDE, two),);
        let (approved, error) = winner(left, right);
        refused(error, "review_stale");
        let mut done = close(&id);
        done["if_version"] = json!(1);
        let (left, right) =
            tokio::join!(a.call(&h, UPDATE, done.clone()), b.call(&h, UPDATE, done),);
        let (closed, error) = winner(left, right);
        assert_eq!(closed["version"], 2);
        assert_eq!(error.code, ErrorCode::Conflict);
        assert_eq!(error.detail.unwrap()["version"], 2);

        let restart = home.restart().await;
        restart.obj.migrate().await.unwrap();
        let page = history(&restart, &id).await;
        let mut used = approved["review"].clone();
        used["used_version"] = closed["version"].clone();
        assert_eq!(page["latest_id"], *round);
        assert_eq!(page["reviews"], json!([used]));
        assert_eq!(
            count(a, "SELECT COUNT(*) AS n FROM obj_review_items").await,
            1
        );
        assert_eq!(
            count(
                a,
                "SELECT COUNT(*) AS n FROM obj_reviews WHERE used_version = 2"
            )
            .await,
            1
        );
        let before = effects(&home).await;
        assert_eq!(restart.ok(&h, UPDATE, close(&id)).await["version"], 2);
        assert_eq!(effects(&home).await, before);
        let rows = a
            .obj
            .sql()
            .all(
                "SELECT changes FROM obj_events WHERE item = ? AND type = 'updated' ORDER BY seq",
                &[(&id).into()],
            )
            .await
            .unwrap();
        let changes: Vec<Value> = rows
            .iter()
            .map(|r| {
                let v: Value = serde_json::from_str(&r.str("changes").unwrap()).unwrap();
                v["review"]["to"].clone()
            })
            .collect();
        assert_eq!(changes.len(), 3);
        assert_eq!(changes[0]["state"], "requested");
        assert_eq!(changes[1]["state"], "approved");
        assert!(changes[1]["used_version"].is_null());
        assert_eq!(changes[2]["used_version"], 2);
        assert!(changes.iter().all(|v| &v["id"] == round));
        assert_eq!(a.journal().await.len(), 1);

        race_close(&home, false).await;
        race_close(&home, true).await;
        assert_eq!(count(a, "SELECT COUNT(*) AS n FROM obj_reviews").await, 3);
        assert_eq!(
            count(a, "SELECT COUNT(*) AS n FROM obj_review_items").await,
            3
        );
        home.assert_frames().await;
    })
    .await;
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Gate {
    Request,
    Decide,
    Done,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Change {
    Head,
    Contributor,
}

struct Attempt {
    id: String,
    caller: ObjCaller,
    method: &'static str,
    params: Value,
    reason: &'static str,
}

impl Attempt {
    async fn prepare(home: &Home, gate: Gate, change: Change) -> Self {
        let w = &home.a;
        let id = issue(w).await;
        w.ok(
            &human(),
            "obj_put",
            json!({
                "item":id, "type":"link", "url":"https://example.test/pr/1", "kind":"pr"
            }),
        )
        .await;
        let (caller, method, mut params, reason) = match gate {
            Gate::Request => {
                let reason = match change {
                    Change::Head => "review_stale",
                    Change::Contributor => "review_ineligible",
                };
                (
                    human(),
                    REQUEST,
                    pins(&id, PEER, &history(w, &id).await),
                    reason,
                )
            }
            Gate::Decide => {
                let round = request(w, &id, PEER).await;
                (
                    home.peer.clone(),
                    DECIDE,
                    verdict(&id, &round["id"]),
                    "review_stale",
                )
            }
            Gate::Done => {
                home.approve(&id).await;
                (human(), UPDATE, close(&id), "review_required")
            }
        };
        params["client_id"] = json!(format!("refuse_{id}"));
        Self {
            id,
            caller,
            method,
            params,
            reason,
        }
    }

    async fn run(&self, w: &World) -> Res<Value> {
        GATED_WRITE
            .scope((), w.call(&self.caller, self.method, self.params.clone()))
            .await
    }

    // Leave version, latest pointer and round state intact so only the live gate can refuse.
    async fn invalidate(&self, sql: &dyn ObjSql, change: Change) {
        assert_eq!(sql.in_write_transaction(), Some(true), "{}", gate_case());
        let (statement, value) = match change {
            Change::Head => (
                "UPDATE obj_links SET meta = ? WHERE item = ? RETURNING item",
                json!({"sha":"1".repeat(40)}),
            ),
            Change::Contributor => (
                "UPDATE obj_items SET review_contributors = ? WHERE id = ? RETURNING id",
                json!(["ep_human", "ep_bob"]),
            ),
        };
        let rows = sql
            .all(statement, &[value.to_string().into(), (&self.id).into()])
            .await
            .unwrap();
        assert_eq!(rows.len(), 1, "{}", gate_case());
    }

    async fn commit_change(&self, home: &Home, change: Change) {
        let sql = home.a.obj.sql();
        sql.transaction(Box::pin(async {
            self.invalidate(sql, change).await;
            Ok(Value::Null)
        }))
        .await
        .unwrap();
    }

    async fn evidence(&self, sql: &dyn ObjSql) -> Row {
        sql.all(
            "SELECT i.review_contributors, l.meta FROM obj_items i
             JOIN obj_links l ON l.item = i.id WHERE i.id = ?",
            &[(&self.id).into()],
        )
        .await
        .unwrap()
        .pop()
        .unwrap()
    }

    async fn check(&self, home: &Home, change: Change) {
        let case = gate_case();
        let counts = &home.probe.counts;
        let items = counts.items.load(SeqCst);
        let members = counts.members.load(SeqCst);
        let links = counts.links.load(SeqCst);
        let before = effects(home).await;
        refused(self.run(&home.b).await.expect_err(&case), self.reason);
        match change {
            Change::Head => assert!(counts.links.load(SeqCst) > links, "{case}"),
            Change::Contributor => {
                assert!(counts.items.load(SeqCst) > items, "{case}");
                assert!(counts.members.load(SeqCst) > members, "{case}");
            }
        }
        assert_eq!(effects(home).await, before, "{case}");
    }
}

async fn gate_with_old_reader(home: &Home, concurrent: bool, gate: Gate, change: Change) {
    let case = gate_case();
    let attempt = Attempt::prepare(home, gate, change).await;
    let w = &home.b;
    let sql = w.obj.sql();
    let before = history(w, &attempt.id).await;
    let evidence = attempt.evidence(sql).await;
    let counts = &home.probe.counts;
    let passes = counts.passes.load(SeqCst);
    let reads = counts.reads.load(SeqCst);
    if concurrent {
        let (old, ()) = during(Point::FirstRead, history(w, &attempt.id), async {
            attempt.commit_change(home, change).await;
            attempt.check(home, change).await;
        })
        .await;
        assert_eq!(old, before, "{case}");
        assert_eq!(counts.passes.load(SeqCst), passes + 1, "{case}");
        assert_eq!(counts.reads.load(SeqCst), reads, "{case}");
    } else {
        // A non-strict read can open a writer beside its own older transaction.
        sql.read(Box::pin(async {
            assert_eq!(history(w, &attempt.id).await, before, "{case}");
            attempt.commit_change(home, change).await;
            assert_eq!(history(w, &attempt.id).await, before, "{case}");
            assert_eq!(attempt.evidence(sql).await, evidence, "{case}");
            attempt.check(home, change).await;
            Ok(Value::Null)
        }))
        .await
        .unwrap();
        assert_eq!(counts.passes.load(SeqCst), passes, "{case}");
        assert_eq!(counts.reads.load(SeqCst), reads + 3, "{case}");
    }
    let changed = attempt.evidence(sql).await;
    assert_ne!(changed, evidence, "{case}");
    let after = history(w, &attempt.id).await;
    assert_eq!(before["version"], after["version"], "{case}");
    assert_eq!(before["reviews"], after["reviews"], "{case}");
    assert_eq!(before["latest_id"], after["latest_id"], "{case}");
    assert_eq!(
        before["material"] != after["material"],
        change == Change::Head,
        "{case}"
    );
}

#[tokio::test]
async fn write_gate_reads_current_state() {
    bounded(async {
        for concurrent in [true, false] {
            let home = Home::new(concurrent).await;
            for gate in [Gate::Request, Gate::Decide, Gate::Done] {
                for change in [Change::Head, Change::Contributor] {
                    let case = format!("concurrent={concurrent} gate={gate:?} change={change:?}");
                    GATE_CASE
                        .scope(case, gate_with_old_reader(&home, concurrent, gate, change))
                        .await;
                }
            }
            home.assert_frames().await;
        }
    })
    .await;
}

async fn queued_write(home: &Home, gate: Gate, change: Change) {
    let a = home.a.obj.sql();
    let attempt = Attempt::prepare(home, gate, change).await;
    let counts = &home.probe.counts;
    let attempts = counts.attempts.load(SeqCst);
    let acquired = counts.acquired.load(SeqCst);
    let start = Barrier::new(2);
    let mut expected = None;
    let holder = a.transaction(Box::pin(async {
        start.wait().await;
        while counts.attempts.load(SeqCst) == attempts {
            tokio::task::yield_now().await;
        }
        if a.dialect() == Dialect::Postgres {
            // The waiting statement must already have taken its transaction snapshot.
            while count(
                &home.a,
                "SELECT COUNT(*) AS n FROM pg_locks
                 WHERE locktype = 'advisory' AND NOT granted
                 AND pg_backend_pid() = ANY(pg_blocking_pids(pid))",
            )
            .await
                == 0
            {
                tokio::task::yield_now().await;
            }
        }
        assert_eq!(counts.acquired.load(SeqCst), acquired);
        attempt.invalidate(a, change).await;
        expected = Some(effects(home).await);
        Ok(Value::Null)
    }));
    let (commit, result) = tokio::join!(holder, async {
        start.wait().await;
        attempt.run(&home.b).await
    });
    commit.unwrap();
    assert_eq!(counts.acquired.load(SeqCst), acquired + 1);
    refused(result.unwrap_err(), attempt.reason);
    assert_eq!(effects(home).await, expected.unwrap());
}

#[tokio::test]
async fn writer_after_wait() {
    bounded(async {
        let home = Home::new(true).await;
        let sql = home.b.obj.sql();
        for gate in [Gate::Request, Gate::Decide, Gate::Done] {
            queued_write(&home, gate, Change::Head).await;
        }
        if sql.dialect() == Dialect::Postgres {
            sql.transaction(Box::pin(async {
                sql.all(
                    "SET SESSION CHARACTERISTICS AS TRANSACTION ISOLATION LEVEL REPEATABLE READ",
                    &[],
                )
                .await?;
                Ok(Value::Null)
            }))
            .await
            .unwrap();
            home.probe.check_isolation.store(true, SeqCst);
        }
        for gate in [Gate::Request, Gate::Decide, Gate::Done] {
            queued_write(&home, gate, Change::Contributor).await;
            if sql.dialect() == Dialect::Postgres {
                queued_write(&home, gate, Change::Head).await;
            }
        }
        let fresh = Attempt::prepare(&home, Gate::Request, Change::Head).await;
        let before = effects(&home).await;
        sql.concurrent_reader()
            .unwrap()
            .read_only(Box::pin(async {
                assert_eq!(sql.in_write_transaction(), Some(false));
                let error = fresh.run(&home.b).await.unwrap_err();
                assert_eq!(error.code, ErrorCode::Unavailable);
                assert!(
                    home.b
                        .obj
                        .identity_changed_in_tx(&[PEER.into()])
                        .await
                        .is_err()
                );
                Ok(Value::Null)
            }))
            .await
            .unwrap();
        assert_eq!(effects(&home).await, before);
        assert_eq!(
            count(&home.a, "SELECT COUNT(*) AS n FROM obj_idem").await,
            0
        );
        assert_eq!(
            count(
                &home.a,
                "SELECT COUNT(*) AS n FROM obj_reviews WHERE used_version IS NOT NULL"
            )
            .await,
            0
        );
        home.assert_frames().await;
    })
    .await;
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Read {
    History,
    Get,
    Items,
    Context,
    Alias,
    Decisions,
    Spaces,
}

const READS: [Read; 7] = [
    Read::History,
    Read::Get,
    Read::Items,
    Read::Context,
    Read::Alias,
    Read::Decisions,
    Read::Spaces,
];

impl Read {
    async fn page(self, home: &Home, id: &str) -> Value {
        let (method, params) = match self {
            Self::History => ("obj_reviews", json!({"item":id, "limit":1})),
            Self::Get => (
                "obj_get",
                json!({"item":id, "reviews":true, "include":["children","links","events"]}),
            ),
            Self::Items => (
                "obj_items",
                json!({
                    "space":"scp", "reviews":true, "filter":"reviewer:me", "count":true
                }),
            ),
            Self::Context => ("obj_context", json!({"item":id, "reviews":true})),
            Self::Alias => (
                "obj_get",
                json!({"item":id, "view":"decision", "reviews":true}),
            ),
            Self::Decisions => (
                "obj_items",
                json!({
                    "space":"scp", "reviews":true, "view":"decisions", "count":true
                }),
            ),
            Self::Spaces => ("obj_spaces", json!({"space":"scp", "reviews":true})),
        };
        home.b.ok(&home.peer, method, params).await
    }

    fn request(self, page: &Value, id: &str) -> Value {
        let item = match self {
            Self::History => {
                assert_eq!(page["reviews"][0]["id"], page["latest_id"]);
                assert_eq!(page["reviews"][0]["material"], page["material"]);
                return pins(id, PEER, page);
            }
            Self::Get => {
                assert!(page["children"]["items"][0]["review"]["material"].is_string());
                page
            }
            Self::Context | Self::Alias => {
                assert_eq!(page["reason"], "peer_review");
                assert!(page["related"][0]["review"]["material"].is_string());
                &page["item"]
            }
            Self::Items | Self::Decisions => {
                assert_eq!(page["total"], 1);
                if self == Self::Decisions {
                    assert_eq!(page["items"][0]["decision_reason"], "peer_review");
                }
                &page["items"][0]
            }
            Self::Spaces => unreachable!(),
        };
        assert_eq!(item["id"], id);
        let review = &item["review"];
        assert_eq!(review["latest"]["state"], "requested");
        assert_eq!(review["latest"]["material"], review["material"]);
        json!({
            "item":id, "reviewer":PEER, "if_version":item["version"],
            "if_review":review["latest"]["id"], "if_material":review["material"]
        })
    }
}

async fn paused_read(home: &Home, read: Read, id: &str, child: &Value, n: usize) {
    let a = &home.a;
    let h = human();
    let asked = request(a, id, PEER).await;
    let expected = read.page(home, id).await;
    let counts = &home.probe.counts;
    let passes = counts.passes.load(SeqCst);
    let attempts = counts.attempts.load(SeqCst);
    let frames = home.b.state.lock().unwrap().emitted.len();
    let (page, committed) = during(Point::FirstRead, read.page(home, id), async {
        assert_eq!(counts.passes.load(SeqCst), passes + 1, "{read:?}");
        if read == Read::Spaces {
            a.ok(&h, "obj_space_update", json!({
                "space":"scp", "reason":"Choose a default",
                "set":{"settings":{"review":{"mode":"required", "reviewer":"either", "default_reviewer":PEER}}}
            })).await;
        } else {
            a.ok(&h, "obj_batch", json!({"ops":[
                {"method":"obj_put", "params":{
                    "type":"link", "item":id, "kind":"pr", "url":format!("https://example.test/pr/{n}")
                }},
                {"method":UPDATE, "params":{"item":child, "set":{"title":format!("Revision {n}")}}}
            ]})).await;
            let newer = request(a, id, "ep_bob").await;
            assert_ne!(newer["material"], asked["material"]);
            assert_ne!(newer["id"], asked["id"]);
        }
        effects(home).await
    }).await;
    assert_eq!(page, expected, "{read:?}");
    assert_eq!(counts.passes.load(SeqCst), passes + 1);
    assert_eq!(counts.attempts.load(SeqCst), attempts);
    assert_eq!(home.b.state.lock().unwrap().emitted.len(), frames);
    let current = read.page(home, id).await;
    assert_ne!(current, page, "{read:?}");
    if read == Read::Spaces {
        assert_eq!(
            current["spaces"][0]["settings"]["review"]["default_reviewer"],
            PEER
        );
    } else {
        if matches!(read, Read::Items | Read::Decisions) {
            assert_eq!(current["total"], 0);
            assert_eq!(current["items"], json!([]));
        }
        let mut stale = read.request(&page, id);
        assert_eq!(stale["if_review"], asked["id"]);
        assert_eq!(stale["if_material"], asked["material"]);
        stale["client_id"] = json!(format!("old_{n}"));
        refused(
            home.b.call(&h, REQUEST, stale).await.unwrap_err(),
            "review_stale",
        );
        refused(
            home.b
                .call(&home.peer, DECIDE, verdict(id, &asked["id"]))
                .await
                .unwrap_err(),
            "review_stale",
        );
    }
    assert_eq!(effects(home).await, committed);
}

async fn due_reads(home: &Home, id: &str, next_cycle: &Value) {
    let pending = request(&home.a, id, PEER).await;
    let before = effects(home).await;
    let counts = &home.probe.counts;
    let passes = counts.passes.load(SeqCst);
    let checks = counts.upkeep.load(SeqCst);
    for w in [&home.a, &home.b] {
        w.advance(7 * 86_400_000);
    }
    // Rendezvous after releasing reader leases, since there are more reads than leases.
    let pause = Pause::new(Point::ReadEnded, READS.len());
    let pages = join_all(READS.map(|read| pause.run(read.page(home, id))));
    let (answers, ()) = tokio::join!(pages, async {
        pause.wait(&pause.arrived).await;
        assert_eq!(effects(home).await, before);
        pause.wait(&pause.resume).await;
    });
    assert_eq!(counts.passes.load(SeqCst), passes + 2 * READS.len());
    assert_eq!(counts.upkeep.load(SeqCst), checks + 1);
    let after = effects(home).await;
    assert_eq!(after.frames[1], before.frames[1] + 1);
    assert_eq!(after.journal, before.journal);
    assert_eq!(
        count(
            &home.a,
            "SELECT COUNT(*) AS n FROM obj_events WHERE type = 'cycle'"
        )
        .await,
        1
    );
    for (read, page) in READS.into_iter().zip(answers) {
        assert_eq!(page, read.page(home, id).await, "{read:?}");
        if read == Read::Spaces {
            assert_eq!(&page["spaces"][0]["current_cycle"]["id"], next_cycle);
        } else {
            let fresh = read.request(&page, id);
            assert_eq!(
                fresh["if_version"],
                pending["version"].as_u64().unwrap() + 1
            );
            assert_eq!(fresh["if_review"], pending["id"]);
            assert_eq!(fresh["if_material"], pending["material"]);
        }
    }
    let stale = json!({
        "item":id, "reviewer":PEER, "if_review":pending["id"],
        "if_version":pending["version"], "if_material":pending["material"]
    });
    let err = home.b.call(&human(), REQUEST, stale).await.unwrap_err();
    assert_eq!(err.code, ErrorCode::Conflict);
    assert_eq!(
        err.detail.unwrap()["version"],
        pending["version"].as_u64().unwrap() + 1
    );
    assert_eq!(effects(home).await, after);
}

#[tokio::test]
async fn snapshot_review_reads() {
    bounded(async {
        let home = Home::new(true).await;
        let a = &home.a;
        let h = human();
        a.ok(
            &h,
            "obj_space_update",
            json!({
                "space":"scp", "set":{"cycles":{"weeks":1, "starts_on":"2026-12-07"}}
            }),
        )
        .await;
        let cycles = a
            .ok(&h, "obj_records", json!({"space":"scp","type":"cycle"}))
            .await;
        let parent = a.ok(&h, "obj_create", json!({
            "space":"scp", "kind":"issue", "title":"Parent", "cycle":cycles["records"][0]["id"]
        })).await;
        let id = parent["id"].as_str().unwrap();
        let child = a
            .ok(
                &h,
                "obj_create",
                json!({"parent":id,"kind":"issue","title":"Child"}),
            )
            .await;
        for (n, read) in READS.into_iter().enumerate() {
            paused_read(&home, read, id, &child["id"], n).await;
        }
        due_reads(&home, id, &cycles["records"][1]["id"]).await;
        home.assert_frames().await;
    })
    .await;
}

async fn identity_order(home: &Home) {
    let w = &home.b;
    let worker = w.agent("ep_worker");
    let parent = w.agent("ep_parent");
    w.set_parent(&worker.principal, &parent.principal);
    let barrier = {
        let mut state = w.state.lock().unwrap();
        state
            .controllers
            .insert(worker.principal.clone(), Some("ep_human".into()));
        state.barrier.clone()
    };
    let item = w
        .ok(
            &human(),
            "obj_create",
            json!({
                "kind":"issue", "space":"scp", "title":"Assigned", "agent":worker.principal
            }),
        )
        .await;
    let id = item["id"].as_str().unwrap();
    let pending = request(w, id, PEER).await;
    let other = issue(w).await;
    request(w, &other, PEER).await;
    let before = effects(home).await;
    let revision = w.state.lock().unwrap().revision;
    home.probe.rollback.store(true, SeqCst);
    let error = w
        .change(&[], Some(&worker.principal), |s| {
            s.controllers
                .insert(worker.principal.clone(), Some("ep_bob".into()));
        })
        .await
        .unwrap_err();
    assert_eq!(error.message, "rolled back");
    {
        let s = w.state.lock().unwrap();
        assert_eq!(s.revision, revision);
        assert_eq!(
            s.controllers[&worker.principal].as_deref(),
            Some("ep_human")
        );
    }
    assert_eq!(effects(home).await, before);

    let mut approve = verdict(id, &pending["id"]);
    approve["client_id"] = json!("approve");
    let (result, ()) = during(
        Point::ReplayStored,
        w.call(&home.peer, DECIDE, approve.clone()),
        async {
            assert!(barrier.try_write().is_err());
            // Simulate a host violating the pin after the verdict and replay insertion.
            w.state.lock().unwrap().revision += 1;
        },
    )
    .await;
    assert_eq!(result.unwrap_err().code, ErrorCode::Unavailable);
    assert_eq!(effects(home).await, before);
    assert_eq!(history(w, id).await["reviews"][0], pending);

    let counts = &home.probe.counts;
    counts.pages.lock().unwrap().clear();
    let links = counts.links.load(SeqCst);
    let pause = Pause::new(Point::BeforeCommit, 1);
    let changed = [parent.principal.clone()];
    let (verdict, ()) = tokio::join!(pause.run(w.ok(&home.peer, DECIDE, approve)), async {
        pause.wait(&pause.arrived).await;
        assert!(barrier.try_write().is_err());
        let change = w.change(&changed, None, |s| {
            s.parents.insert(parent.principal.clone(), PEER.into());
        });
        tokio::pin!(change);
        assert!(futures_util::poll!(change.as_mut()).is_pending());
        assert_eq!(w.state.lock().unwrap().revision, revision + 1);
        pause.wait(&pause.resume).await;
        change.await.unwrap();
    });
    assert_eq!(verdict["review"]["state"], "approved");
    assert_eq!(counts.links.load(SeqCst), links + 1);
    assert_eq!(*counts.pages.lock().unwrap(), [1]);
    let dismissed = &history(w, id).await["reviews"][0];
    assert_eq!(dismissed["decision"], "approved");
    assert_eq!(dismissed["state"], "dismissed");
    assert_eq!(dismissed["dismissal"], "ineligible");
    assert_eq!(history(w, &other).await["reviews"][0]["state"], "requested");
    refused(
        w.call(&human(), UPDATE, close(id)).await.unwrap_err(),
        "review_required",
    );
    assert_eq!(
        count(
            w,
            "SELECT COUNT(*) AS n FROM obj_events WHERE actor = 'system'"
        )
        .await,
        1
    );
}

async fn identity_pages(home: &Home) {
    let w = &home.b;
    let h = human();
    let create = json!({"method":"obj_create","params":{
        "space":"scp","kind":"issue","title":"Draft"
    }});
    for _ in 0..2 {
        w.ok(&h, "obj_batch", json!({"ops":vec![create.clone(); 100]}))
            .await;
    }
    let ids = w
        .obj
        .sql()
        .all(
            "SELECT i.id, i.version, p.latest_id FROM obj_items i
         LEFT JOIN obj_review_items p ON p.item = i.id
         WHERE i.agent IS NULL ORDER BY i.id",
            &[],
        )
        .await
        .unwrap();
    assert_eq!(ids.len(), 201);
    let last = ids.last().unwrap().str("id").unwrap();
    let worker = w.agent("ep_leaf");
    let parent = w.agent("ep_branch");
    w.set_parent(&worker.principal, &parent.principal);
    w.state
        .lock()
        .unwrap()
        .controllers
        .insert(worker.principal.clone(), Some("ep_human".into()));
    w.ok(
        &h,
        UPDATE,
        json!({"item":last, "set":{"agent":worker.principal}}),
    )
    .await;
    request(w, &last, PEER).await;
    let template = history(w, &last).await;
    for chunk in ids[..200].chunks(100) {
        let mut ops = Vec::new();
        for row in chunk {
            let item = row.str("id").unwrap();
            let mut params = pins(&item, "ep_bob", &template);
            params["if_version"] = row.get("version").to_json();
            params["if_review"] = row.get("latest_id").to_json();
            ops.push(json!({"method":REQUEST, "params":params}));
        }
        w.ok(&h, "obj_batch", json!({"ops":ops})).await;
    }
    let counts = &home.probe.counts;
    counts.pages.lock().unwrap().clear();
    let links = counts.links.load(SeqCst);
    w.change(std::slice::from_ref(&parent.principal), None, |s| {
        s.unknown_descendants = true;
        s.parents.insert(parent.principal.clone(), PEER.into());
    })
    .await
    .unwrap();
    assert_eq!(*counts.pages.lock().unwrap(), [200, 1]);
    assert_eq!(counts.links.load(SeqCst), links);
    assert_eq!(
        count(
            w,
            "SELECT COUNT(*) AS n FROM obj_reviews WHERE state = 'requested'"
        )
        .await,
        200
    );
    assert_eq!(
        history(w, &last).await["reviews"][0]["dismissal"],
        "ineligible"
    );
    assert_eq!(
        count(
            w,
            "SELECT COUNT(*) AS n FROM obj_events WHERE actor = 'system'"
        )
        .await,
        2
    );

    let cold = issue(w).await;
    request(w, &cold, PEER).await;
    w.state.lock().unwrap().retired.insert(PEER.into());
    let restarted = home.restart().await;
    counts.pages.lock().unwrap().clear();
    let first = history(&restarted, &cold).await;
    assert_eq!(first["reviews"][0]["dismissal"], "ineligible");
    assert_eq!(*counts.pages.lock().unwrap(), [200, 1]);
    let attempts = counts.attempts.load(SeqCst);
    assert_eq!(history(&restarted, &cold).await, first);
    assert_eq!(counts.attempts.load(SeqCst), attempts);
    assert_eq!(
        count(
            w,
            "SELECT COUNT(*) AS n FROM obj_events WHERE actor = 'system'"
        )
        .await,
        3
    );
}

#[tokio::test]
async fn identity_barrier() {
    bounded(async {
        let home = Home::new(true).await;
        identity_order(&home).await;
        identity_pages(&home).await;
        home.assert_frames().await;
    })
    .await;
}

async fn cancel_after_commit(
    home: &Home,
    caller: &ObjCaller,
    method: &str,
    mut params: Value,
    expected_frames: usize,
) -> Value {
    let w = &home.b;
    let before = w.state.lock().unwrap().emitted.len();
    let pause = Pause::new(Point::Committed, 1);
    params["client_id"] = json!(method);
    tokio::select! {
        () = pause.wait(&pause.arrived) => {}
        result = pause.run(w.call(caller, method, params.clone())) => {
            panic!("missed the commit for {method}: {result:?}");
        }
    }
    assert_eq!(w.state.lock().unwrap().emitted.len(), before);
    let rows = home
        .a
        .obj
        .sql()
        .all(
            "SELECT result FROM obj_idem WHERE caller = ? AND client_id = ?",
            &[(&caller.principal).into(), method.into()],
        )
        .await
        .unwrap();
    assert_eq!(rows.len(), 1);
    let stored: Value = serde_json::from_str(&rows[0].str("result").unwrap()).unwrap();
    let journal = home.a.journal().await;
    w.obj.flush().await;
    assert_eq!(
        w.state.lock().unwrap().emitted.len(),
        before + expected_frames
    );
    home.assert_frames().await;
    let recovered = effects(home).await;
    assert_eq!(recovered.journal, journal);
    w.obj.flush().await;
    assert_eq!(w.ok(caller, method, params).await, stored);
    assert_eq!(effects(home).await, recovered);
    stored
}

async fn cancellation() {
    let home = Home::new(true).await;
    let w = &home.b;
    let h = human();
    let id = issue(w).await;
    let params = pins(&id, PEER, &history(w, &id).await);
    let asked = cancel_after_commit(&home, &h, REQUEST, params, 1).await;
    let journal = w.journal().await;
    assert_eq!(journal.len(), 1);
    assert_eq!(journal[0].0, "delivery");
    assert_eq!(journal[0].1["to"], json!([PEER]));
    let round = &asked["review"]["id"];
    let decision = verdict(&id, round);
    let approved = cancel_after_commit(&home, &home.peer, DECIDE, decision, 1).await;
    assert_eq!(approved["review"]["state"], "approved");
    let done = cancel_after_commit(&home, &h, UPDATE, close(&id), 2).await;
    let page = history(w, &id).await;
    assert_eq!(page["latest_id"], *round);
    assert_eq!(page["reviews"][0]["used_version"], done["version"]);
    assert_eq!(done["version"], 2);
    assert_eq!(w.journal().await, journal);
    let s = w.state.lock().unwrap();
    assert!(
        s.emitted
            .windows(2)
            .all(|pair| pair[0].seq + 1 == pair[1].seq)
    );
    let last = &s.emitted.last().unwrap().event;
    assert_eq!(
        last.changes.as_ref().unwrap()["review"].to["used_version"],
        2
    );
}

#[test]
fn cancel_review_commit() {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .thread_stack_size(2 << 20)
        .enable_all()
        .build()
        .unwrap();
    runtime
        .block_on(bounded(runtime.spawn(Box::pin(cancellation()))))
        .unwrap();
}
