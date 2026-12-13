#![cfg(feature = "engine")]
mod support;

use async_trait::async_trait;
use futures_util::future::join_all;
use scp_core::protocol::{ErrorCode, RelayError};
use scp_objectives::{
    engine::{
        AskSent, Dialect, OBJ_CONCURRENT_READS, OBJ_METHODS, OBJ_MUTATING, ObjEndpointState,
        ObjSql, Res, Row, SnapshotReader, SqlValue, sql::TxWork,
    },
    store::{PostgresObjStore, SqliteObjStore},
};
use serde_json::{Value, json};
use std::{
    cell::Cell,
    future::Future,
    path::PathBuf,
    pin::pin,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst},
    },
    task::Poll,
    time::Duration,
};
use support::*;
use tokio::{
    sync::{Notify, Semaphore},
    time::timeout,
};

const DAY: i64 = 86_400_000;

async fn within<F: Future>(work: F) -> F::Output {
    timeout(Duration::from_secs(20), work)
        .await
        .expect("no progress")
}

async fn blocked(work: impl Future) {
    assert!(timeout(Duration::from_millis(100), work).await.is_err());
}

#[derive(Clone, Copy, PartialEq)]
enum Point {
    FirstStatement,
    Role,
    SnapshotEnded,
    BeforeCommit,
    Committed,
}

struct Pause {
    at: Point,
    arrivals: AtomicUsize,
    reached: Notify,
    resume: Semaphore,
}

tokio::task_local! {
    static STOP: (Arc<Pause>, Cell<bool>);
    static STRICT: ();
}

impl Pause {
    fn new(at: Point) -> Arc<Self> {
        Arc::new(Self {
            at,
            arrivals: AtomicUsize::new(0),
            reached: Notify::new(),
            resume: Semaphore::new(0),
        })
    }

    async fn during<F: Future>(self: &Arc<Self>, work: F) -> F::Output {
        STOP.scope((self.clone(), Cell::new(false)), work).await
    }

    async fn arrive(&self) {
        self.arrivals.fetch_add(1, SeqCst);
        self.reached.notify_one();
        self.resume.acquire().await.unwrap().forget();
    }

    async fn wait(&self, n: usize) {
        while self.arrivals.load(SeqCst) < n {
            self.reached.notified().await;
        }
    }

    fn release(&self, n: usize) {
        self.resume.add_permits(n);
    }
}

async fn hit(point: Point) {
    let stop = STOP.try_with(|(pause, stopped)| {
        (pause.at == point && !stopped.replace(true)).then(|| pause.clone())
    });
    if let Ok(Some(pause)) = stop {
        pause.arrive().await;
    }
}

struct Probe {
    inner: Arc<dyn ObjSql>,
    enabled: bool,
    known_scope: bool,
    passes: AtomicUsize,
    checks: AtomicUsize,
    history: AtomicUsize,
}

impl Probe {
    fn new(inner: Arc<dyn ObjSql>, enabled: bool) -> Self {
        Self {
            inner,
            enabled,
            known_scope: true,
            passes: AtomicUsize::new(0),
            checks: AtomicUsize::new(0),
            history: AtomicUsize::new(0),
        }
    }
}

#[async_trait]
impl ObjSql for Probe {
    fn dialect(&self) -> Dialect {
        self.inner.dialect()
    }

    async fn all(&self, query: &str, params: &[SqlValue]) -> Res<Vec<Row>> {
        if STRICT.try_with(|_| ()).is_ok() {
            assert_eq!(self.in_transaction(), Some(true));
            assert!(query.trim_start().starts_with("SELECT"), "{query}");
        }
        if query.starts_with("UPDATE obj_spaces SET checked_on") {
            self.checks.fetch_add(1, SeqCst);
        }
        if query.starts_with("INSERT OR IGNORE INTO obj_cycle_days") {
            self.history.fetch_add(1, SeqCst);
        }
        let rows = self.inner.all(query, params).await?;
        hit(Point::FirstStatement).await;
        if query.starts_with("SELECT role FROM obj_members WHERE space = ? AND principal = ?") {
            hit(Point::Role).await;
        }
        Ok(rows)
    }

    async fn transaction<'a>(&'a self, work: TxWork<'a>) -> Res<Value> {
        assert!(STRICT.try_with(|_| ()).is_err());
        let out = self
            .inner
            .transaction(Box::pin(async move {
                let v = work.await?;
                hit(Point::BeforeCommit).await;
                Ok(v)
            }))
            .await?;
        hit(Point::Committed).await;
        Ok(out)
    }

    async fn read<'a>(&'a self, work: TxWork<'a>) -> Res<Value> {
        self.inner.read(work).await
    }

    fn snapshots(&self) -> bool {
        self.inner.snapshots()
    }

    fn concurrent_reader(&self) -> Option<&dyn SnapshotReader> {
        (self.enabled && self.inner.concurrent_reader().is_some()).then_some(self)
    }

    fn in_transaction(&self) -> Option<bool> {
        if self.known_scope {
            self.inner.in_transaction()
        } else {
            None
        }
    }
}

#[async_trait]
impl SnapshotReader for Probe {
    async fn read_only<'a>(&'a self, work: TxWork<'a>) -> Res<Value> {
        self.passes.fetch_add(1, SeqCst);
        let reader = self.inner.concurrent_reader().unwrap();
        let out = STRICT.scope((), reader.read_only(work)).await;
        hit(Point::SnapshotEnded).await;
        out
    }
}

struct Database {
    sql: Arc<Probe>,
    capacity: usize,
    tag: String,
    dir: Option<PathBuf>,
    observer: Option<PostgresObjStore>,
}

impl Drop for Database {
    fn drop(&mut self) {
        if let Some(dir) = &self.dir {
            let _ = std::fs::remove_dir_all(dir);
        }
    }
}

fn tag() -> String {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    format!(
        "objread_{}_{}_{:016x}",
        std::process::id(),
        NEXT.fetch_add(1, SeqCst),
        rand::random::<u64>()
    )
}

async fn postgres(size: u32) -> Option<Database> {
    let pool = pg_pool_sized(size).await?;
    let tag = tag();
    let options = (*pool.connect_options()).clone().application_name(&tag);
    let tagged = pool.options().clone().connect_lazy_with(options);
    let store = PostgresObjStore::from_pool(tagged);
    Some(Database {
        sql: Arc::new(Probe::new(Arc::new(store), true)),
        capacity: match size {
            0 | 1 => 0,
            2 => 1,
            _ => (size - 2) as usize,
        },
        tag,
        dir: None,
        observer: Some(PostgresObjStore::from_pool(pool)),
    })
}

async fn sqlite(readers: u32) -> Database {
    let tag = tag();
    let dir = std::env::temp_dir().join(&tag);
    std::fs::create_dir(&dir).unwrap();
    let path = dir.join("obj.db");
    let path = path.to_str().unwrap();
    let store = if readers == 4 {
        SqliteObjStore::open(path).await
    } else {
        SqliteObjStore::open_with_readers(path, readers).await
    }
    .unwrap();
    Database {
        sql: Arc::new(Probe::new(Arc::new(store), true)),
        capacity: readers as usize,
        tag,
        dir: Some(dir),
        observer: None,
    }
}

async fn stores() -> Vec<Database> {
    stores_with_pg_size(4).await
}

async fn stores_with_pg_size(size: u32) -> Vec<Database> {
    let mut stores = vec![sqlite(4).await];
    stores.extend(postgres(size).await);
    stores
}

async fn world(store: Arc<dyn ObjSql>, concurrent: bool) -> World {
    let mut w = World::with_store(store).await;
    if concurrent {
        w.obj = w.obj.with_concurrent_reads();
    }
    w.ok(
        &human(),
        "obj_space_create",
        json!({"slug":"scp", "key":"SCP"}),
    )
    .await;
    w
}

async fn issue(w: &World, title: &str) -> Value {
    w.ok(
        &human(),
        "obj_create",
        json!({"space":"scp", "kind":"issue", "title":title, "body":title}),
    )
    .await
}

async fn assigned_issue(w: &World) -> Value {
    let agent = w.agent("ep_worker");
    w.state.lock().unwrap().endpoints.insert(
        agent.principal.clone(),
        ObjEndpointState {
            presence: "online".into(),
            session: Some("session".into()),
            ..Default::default()
        },
    );
    w.ok(
        &human(),
        "obj_space_member",
        json!({"space":"scp", "principal":agent.principal}),
    )
    .await;
    w.ok(
        &human(),
        "obj_create",
        json!({"space":"scp", "kind":"issue", "title":"chat", "agent":agent.principal}),
    )
    .await
}

async fn get(w: &World, id: &Value) -> Value {
    w.ok(
        &human(),
        "obj_get",
        json!({"item":id, "include":["events"]}),
    )
    .await
}

async fn update(w: &World, id: &Value, title: &str) -> Value {
    w.ok(
        &human(),
        "obj_update",
        json!({"item":id, "set":{"title":title, "body":title}}),
    )
    .await
}

async fn during_chat_check<F: Future>(w: &World, work: F) -> F::Output {
    let pause = Pause::new(Point::FirstStatement);
    let h = human();
    let (access, result) = tokio::join!(pause.during(w.obj.chat_reader(&h, "chat_none")), async {
        pause.wait(1).await;
        let result = work.await;
        pause.release(1);
        result
    });
    assert!(!access.unwrap());
    result
}

#[test]
fn read_admission_partitions_read_methods() {
    const GATED: &[&str] = &[];
    let mut reads: Vec<_> = OBJ_METHODS
        .iter()
        .copied()
        .filter(|m| !OBJ_MUTATING.contains(m))
        .collect();
    let mut classified = [OBJ_CONCURRENT_READS, GATED].concat();
    reads.sort_unstable();
    classified.sort_unstable();
    assert_eq!(classified, reads);
}

async fn generation(w: &World, ids: &[Value], n: usize) {
    let title = format!("generation {n}");
    let mut ops: Vec<_> = ids
        .iter()
        .map(|id| {
            json!({"method":"obj_update", "params":{
                "item":id, "set":{"title":title, "body":title}
            }})
        })
        .collect();
    ops.push(json!({"method":"obj_create", "params":{
        "space":"scp", "kind":"issue", "title":format!("tail {n}")
    }}));
    w.ok(&human(), "obj_batch", json!({"ops":ops})).await;
}

async fn page(w: &World, id: &Value, index: usize) -> Value {
    match index {
        0 => get(w, id).await,
        1 => {
            w.ok(
                &human(),
                "obj_items",
                json!({"space":"scp", "count":true, "limit":2, "fields":["body"],
                    "sort":[{"field":"title", "dir":"asc"}]}),
            )
            .await
        }
        _ => w.ok(&human(), "obj_events", json!({"space":"scp"})).await,
    }
}

async fn committed(w: &World, id: &Value, n: usize) -> [Value; 3] {
    let item = page(w, id, 0).await;
    let list = page(w, id, 1).await;
    let events = page(w, id, 2).await;
    for row in std::iter::once(&item).chain(list["items"].as_array().unwrap()) {
        assert_eq!(row["title"], format!("generation {n}"));
        assert_eq!(row["title"], row["body"]);
        assert_eq!(row["version"], n + 1);
    }
    assert_eq!(list["total"], 3 + n);
    assert!(list["cursor"].is_string());
    assert_eq!(item["events"]["events"].as_array().unwrap().len(), n + 1);
    assert_eq!(events["events"].as_array().unwrap().len(), 4 + 4 * n);
    [item, list, events]
}

#[tokio::test]
async fn readers_see_one_committed_generation() {
    for db in stores_with_pg_size(5).await {
        let w = world(db.sql.clone(), true).await;
        let mut ids = Vec::new();
        for _ in 0..3 {
            ids.push(issue(&w, "generation 0").await["id"].clone());
        }
        let first = &ids[0];
        let before = committed(&w, first, 0).await;
        let pause = Pause::new(Point::FirstStatement);
        let (one, two, ()) = within(during_chat_check(&w, async {
            tokio::join!(
                pause.during(page(&w, first, 0)),
                pause.during(page(&w, first, 1)),
                async {
                    pause.wait(2).await;
                    generation(&w, &ids, 1).await;
                    pause.release(2);
                }
            )
        }))
        .await;
        assert_eq!(one, before[0]);
        assert_eq!(two, before[1]);

        let writer = async {
            let mut log = vec![committed(&w, first, 1).await];
            for n in 2..=10 {
                generation(&w, &ids, n).await;
                log.push(committed(&w, first, n).await);
            }
            log
        };
        let readers = join_all((0..5).map(|offset| {
            let w = &w;
            async move {
                let mut seen = Vec::new();
                for i in 0..36 {
                    let index = (i + offset) % 3;
                    seen.push((index, page(w, first, index).await));
                }
                seen
            }
        }));
        let (log, seen) = timeout(Duration::from_secs(120), async {
            tokio::join!(writer, readers)
        })
        .await
        .unwrap();
        for pages in seen {
            let mut last = 0;
            for (index, result) in pages {
                let generation = log
                    .iter()
                    .position(|entry| entry[index] == result)
                    .unwrap_or_else(|| panic!("mixed commits on page {index}: {result}"))
                    + 1;
                assert!(
                    generation >= last,
                    "page {index} went backwards from {last} to {generation}"
                );
                last = generation;
            }
        }
    }
}

#[tokio::test]
async fn revocation_cannot_mix_role_and_data() {
    for db in stores().await {
        let w = world(db.sql.clone(), true).await;
        let h = human();
        let mut member = w.agent("ep_member");
        member.read_only = true;
        let item = issue(&w, "old").await;
        w.ok(&h, "obj_space_create", json!({"slug":"other", "key":"OTH"}))
            .await;
        w.ok(
            &h,
            "obj_space_member",
            json!({"space":"other", "principal":member.principal}),
        )
        .await;
        let visible = w
            .ok(
                &h,
                "obj_create",
                json!({"space":"other", "kind":"issue", "title":"visible"}),
            )
            .await;
        w.ok(
            &h,
            "obj_put",
            json!({"type":"relation", "item":visible["id"], "relation":"blocks", "to":item["id"]}),
        )
        .await;
        let params = json!({"item":item["id"], "include":["events","relations"]});
        for due in [false, true] {
            w.ok(
                &h,
                "obj_space_member",
                json!({"space":"scp", "principal":member.principal}),
            )
            .await;
            let old = w.ok(&member, "obj_get", params.clone()).await;
            if due {
                w.advance(DAY);
            }
            let pause = Pause::new(Point::Role);
            let (read, ()) = within(async {
                tokio::join!(
                    pause.during(w.call(&member, "obj_get", params.clone())),
                    async {
                        pause.wait(1).await;
                        w.ok(
                            &h,
                            "obj_space_member",
                            json!({"space":"scp", "principal":member.principal, "remove":true}),
                        )
                        .await;
                        update(&w, &item["id"], if due { "latest" } else { "new" }).await;
                        pause.release(1);
                    }
                )
            })
            .await;
            if due {
                assert_eq!(read.unwrap_err().code, ErrorCode::NotFound);
            } else {
                assert_eq!(read.unwrap(), old);
            }
            assert_eq!(
                w.code(&member, "obj_get", params.clone()).await,
                "not_found"
            );
            let list = w.ok(&member, "obj_items", json!({})).await;
            assert_eq!(list["items"].as_array().unwrap().len(), 1);
            assert_eq!(list["items"][0]["id"], visible["id"]);
            let events = w.ok(&member, "obj_events", json!({"space":"other"})).await;
            let related = events["events"]
                .as_array()
                .unwrap()
                .iter()
                .find(|e| e["type"] == "related")
                .unwrap();
            assert_eq!(
                related["changes"]["relation"]["to"]["to"],
                json!({"hidden":true})
            );
        }
    }
}

async fn count(sql: &dyn ObjSql, query: &str) -> i64 {
    sql.all(query, &[]).await.unwrap()[0].int("n").unwrap()
}

#[tokio::test]
async fn concurrent_upkeep_runs_once() {
    for db in stores().await {
        let w = world(db.sql.clone(), true).await;
        let h = human();
        w.ok(
            &h,
            "obj_space_update",
            json!({"space":"scp", "set":{"cycles":{"weeks":1, "starts_on":"2026-12-07"}}}),
        )
        .await;
        let cycles = w
            .ok(&h, "obj_records", json!({"space":"scp", "type":"cycle"}))
            .await;
        let item = w
            .ok(
                &h,
                "obj_create",
                json!({"space":"scp", "kind":"issue", "title":"open",
                    "cycle":cycles["records"][0]["id"]}),
            )
            .await;
        let sql = w.obj.sql();
        let days = "SELECT COUNT(*) AS n FROM obj_cycle_days";
        let before = count(sql, days).await;
        w.state.lock().unwrap().emitted.clear();
        db.sql.checks.store(0, SeqCst);
        db.sql.history.store(0, SeqCst);
        let passes = db.sql.passes.load(SeqCst);
        w.advance(7 * DAY);
        let pause = Pause::new(Point::SnapshotEnded);
        let n = db.capacity + 2;
        let readers = join_all((0..n).map(|_| pause.during(get(&w, &item["id"]))));
        let (seen, ()) = within(async {
            tokio::join!(readers, async {
                pause.wait(n).await;
                assert_eq!(db.sql.checks.load(SeqCst), 0);
                pause.release(n);
            })
        })
        .await;
        for row in seen {
            assert_eq!(row["cycle"], cycles["records"][1]["id"]);
            assert_eq!(row["version"], 2);
            assert_eq!(row["events"]["events"][1]["type"], "cycle");
        }
        assert_eq!(db.sql.passes.load(SeqCst) - passes, 2 * n);
        assert_eq!(db.sql.checks.load(SeqCst), 1);
        assert_eq!(db.sql.history.load(SeqCst), 2);
        assert_eq!(count(sql, days).await, before + 2);
        assert_eq!(
            count(
                sql,
                "SELECT COUNT(*) AS n FROM obj_events WHERE type = 'cycle'"
            )
            .await,
            1
        );
        assert_eq!(w.state.lock().unwrap().emitted.len(), 1);
    }
}

#[tokio::test]
async fn reads_overlap() {
    for db in stores().await {
        let mut w = world(db.sql.clone(), false).await;
        let item = issue(&w, "old").await;
        for concurrent in [false, true] {
            if concurrent {
                w.obj = w.obj.with_concurrent_reads();
            }
            let pause = Pause::new(Point::FirstStatement);
            within(async {
                tokio::join!(
                    pause.during(get(&w, &item["id"])),
                    pause.during(get(&w, &item["id"])),
                    async {
                        pause.wait(1).await;
                        if concurrent {
                            pause.wait(2).await;
                        } else {
                            blocked(pause.wait(2)).await;
                        }
                        pause.release(2);
                    }
                );
            })
            .await;
            assert_eq!(db.sql.passes.load(SeqCst), if concurrent { 2 } else { 0 });
        }
    }
}

#[tokio::test]
async fn pending_ask_and_chat_checks_allow_new_reads() {
    for db in stores_with_pg_size(5).await {
        let w = world(db.sql.clone(), true).await;
        let h = human();
        let item = assigned_issue(&w).await;
        let id = &item["id"];
        let chat = w.ok(&h, "obj_chat_start", json!({"item":id})).await;
        let chat = chat["id"].as_str().unwrap();
        let ask = w
            .ok(&h, "obj_ask", json!({"item":id, "text":"status?"}))
            .await;
        assert_eq!(ask["pending"], true);
        let ask = ask["ask"]["id"].as_str().unwrap();
        w.obj
            .host_ask_sent(
                ask,
                AskSent::Sent {
                    message: "msg_1".into(),
                    to: None,
                },
            )
            .await
            .unwrap();

        let before = db.sql.passes.load(SeqCst);
        let long = Pause::new(Point::FirstStatement);
        let poll = Pause::new(Point::FirstStatement);
        within(async {
            tokio::join!(long.during(get(&w, id)), async {
                long.wait(1).await;
                let (answer, ()) = tokio::join!(poll.during(w.obj.ask_answer(&h, ask)), async {
                    poll.wait(1).await;
                    assert_eq!(plain_get(&w, id).await["id"], *id);
                    assert!(w.obj.chat_reader(&h, chat).await.unwrap());
                    poll.release(1);
                });
                assert!(answer.unwrap().is_none());
                long.release(1);
            });
        })
        .await;
        assert_eq!(db.sql.passes.load(SeqCst) - before, 4);
        assert!(
            w.obj
                .host_answered("msg_1", "ep_worker", "working")
                .await
                .unwrap()
        );
        let answer = w.obj.ask_answer(&h, ask).await.unwrap().unwrap();
        assert_eq!(answer["body"], "working");
        let other = w.agent("ep_other");
        assert!(w.obj.ask_answer(&other, ask).await.unwrap().is_none());
        assert!(!w.obj.chat_reader(&other, chat).await.unwrap());
    }
}

#[tokio::test]
async fn exclusive_excludes_fast_reads() {
    for db in stores().await {
        let w = world(db.sql.clone(), true).await;
        let item = issue(&w, "old").await;
        let id = &item["id"];
        for write in [false, true] {
            let pause = Pause::new(Point::FirstStatement);
            within(async {
                tokio::join!(pause.during(get(&w, id)), async {
                    pause.wait(1).await;
                    blocked(w.obj.exclusive(write, Box::pin(async { Ok(Value::Null) }))).await;
                    pause.release(1);
                });
                let held = w.obj.exclusive(
                    write,
                    Box::pin(async {
                        pause.arrive().await;
                        Ok(Value::Null)
                    }),
                );
                let (done, ()) = tokio::join!(held, async {
                    pause.wait(2).await;
                    let before = db.sql.passes.load(SeqCst);
                    blocked(get(&w, id)).await;
                    assert_eq!(db.sql.passes.load(SeqCst), before);
                    pause.release(1);
                });
                done.unwrap();
                assert_eq!(get(&w, id).await["title"], "old");
            })
            .await;
        }
    }
}

#[tokio::test]
async fn overlapping_readers_do_not_pin_the_wal_forever() {
    let db = sqlite(4).await;
    let wal = db.dir.as_ref().unwrap().join("obj.db-wal");
    let sql = db.sql.as_ref();
    sql.all("CREATE TABLE load_test (n INTEGER, data BLOB)", &[])
        .await
        .unwrap();
    sql.all("INSERT INTO load_test VALUES (0, zeroblob(131072))", &[])
        .await
        .unwrap();
    let reader = sql.concurrent_reader().unwrap();
    let busy = Pause::new(Point::FirstStatement);
    let done = AtomicBool::new(false);
    let readers = join_all((0..db.capacity).map(|_| async {
        while !done.load(SeqCst) {
            busy.during(reader.read_only(Box::pin(async {
                sql.all("SELECT n FROM load_test", &[]).await?;
                Ok(Value::Null)
            })))
            .await
            .unwrap();
        }
    }));
    let mut writes = pin!(async {
        for n in 1..=256 {
            sql.transaction(Box::pin(async {
                sql.all(
                    "UPDATE load_test SET n = n + 1, data = randomblob(131072)",
                    &[],
                )
                .await?;
                Ok(Value::Null)
            }))
            .await
            .unwrap();
            let size = std::fs::metadata(&wal).unwrap().len();
            assert!(
                size < 16 * 1024 * 1024,
                "WAL reached {size} bytes after {n} writes"
            );
        }
    });
    let rotate = async {
        let mut arrivals = db.capacity;
        busy.wait(arrivals).await;
        loop {
            // A checkpoint can pause both writes and admission. Keep retiring readers in that case.
            busy.release(1);
            arrivals += 1;
            tokio::select! {
                () = &mut writes => break,
                _ = timeout(Duration::from_millis(80), busy.wait(arrivals)) => {}
            }
        }
        done.store(true, SeqCst);
        busy.release(db.capacity);
    };
    within(async { tokio::join!(readers, rotate) }).await;
    assert_eq!(count(sql, "SELECT n FROM load_test").await, 256);
    let timeout = sql.all("PRAGMA busy_timeout", &[]).await.unwrap();
    assert_eq!(timeout[0].int("timeout").unwrap(), 5000);
}

#[tokio::test]
async fn an_already_rolled_back_snapshot_keeps_the_refusal() {
    let db = sqlite(4).await;
    let sql = db.sql.inner.as_ref();
    let reader = sql.concurrent_reader().unwrap();
    let refused = reader
        .read_only(Box::pin(async {
            sql.all("ROLLBACK", &[]).await?;
            Err(RelayError::new(ErrorCode::InvalidParams, "refused"))
        }))
        .await
        .unwrap_err();
    assert_eq!(refused.code, ErrorCode::InvalidParams);
    assert_eq!(refused.message, "refused");
}

#[tokio::test]
async fn saturated_readers_leave_writer_capacity() {
    let mut databases = vec![(sqlite(4).await, false), (sqlite(1).await, false)];
    for size in [2, 3, 4] {
        if let Some(db) = postgres(size).await {
            databases.push((db, size > 2));
        }
    }
    for (db, spare) in databases {
        let w = world(db.sql.clone(), true).await;
        let item = issue(&w, "old").await;
        let id = &item["id"];
        let pause = Pause::new(Point::FirstStatement);
        let n = db.capacity;
        let full = join_all((0..n).map(|_| pause.during(get(&w, id))));
        let (seen, queued) = within(async {
            tokio::join!(full, async {
                pause.wait(n).await;
                let mut next = pin!(get(&w, id));
                blocked(next.as_mut()).await;
                let sql = w.obj.sql();
                if spare {
                    let rows = sql.all("SELECT title FROM obj_items", &[]).await.unwrap();
                    assert_eq!(rows[0].str("title").unwrap(), "old");
                }
                let mut outside = pin!(sql.all("SELECT title FROM obj_items", &[]));
                let ordinary = sql.read(Box::pin(async {
                    let rows = sql.all("SELECT title FROM obj_items", &[]).await?;
                    Ok(Value::String(rows[0].str("title")?))
                }));
                let mut ordinary = pin!(pause.during(ordinary));
                if db.observer.is_some() {
                    if spare {
                        // Occupy the last general connection while the writer commits.
                        tokio::select! {
                            () = pause.wait(n + 1) => {}
                            _ = ordinary.as_mut() => panic!("ordinary read missed its pause"),
                        }
                    }
                    blocked(outside.as_mut()).await;
                    blocked(ordinary.as_mut()).await;
                }
                update(&w, id, "new").await;
                pause.release(n + 1);
                if db.observer.is_some() {
                    let (rows, title) = tokio::join!(outside, ordinary);
                    assert_eq!(rows.unwrap()[0].str("title").unwrap(), "new");
                    assert_eq!(title.unwrap(), if spare { "old" } else { "new" });
                }
                next.await
            })
        })
        .await;
        assert!(seen.iter().all(|row| row["title"] == "old"));
        assert_eq!(queued["title"], "new");
    }
}

async fn nested_read(store: Arc<dyn ObjSql>, capable: bool) {
    let w = world(store, true).await;
    let item = issue(&w, "outside").await;
    let sql = w.obj.sql();
    assert_eq!(sql.concurrent_reader().is_some(), capable);
    let result = sql
        .transaction(Box::pin(async {
            sql.all("UPDATE obj_items SET title = 'inside'", &[])
                .await?;
            let nested = sql
                .read(Box::pin(async { Ok(get(&w, &item["id"]).await) }))
                .await?;
            assert_eq!(nested["title"], "inside");
            Err(RelayError::new(ErrorCode::InvalidParams, "roll back"))
        }))
        .await;
    assert_eq!(result.unwrap_err().code, ErrorCode::InvalidParams);
    w.advance(DAY);
    assert_eq!(get(&w, &item["id"]).await["title"], "outside");
}

#[tokio::test]
async fn serialized_stores_keep_nested_reads() {
    let memory = SqliteObjStore::open(":memory:").await.unwrap();
    within(nested_read(Arc::new(memory), false)).await;
    if let Some(db) = postgres(1).await {
        within(nested_read(db.sql.clone(), false)).await;
    }
    for db in stores().await {
        let hidden = Probe::new(db.sql.inner.clone(), false);
        within(nested_read(Arc::new(hidden), false)).await;
    }
    for db in stores().await {
        let mut unknown = Probe::new(db.sql.inner.clone(), true);
        unknown.known_scope = false;
        let unknown = Arc::new(unknown);
        within(nested_read(unknown.clone(), true)).await;
        assert_eq!(unknown.passes.load(SeqCst), 0);
    }
    for db in stores().await {
        within(nested_read(db.sql.clone(), true)).await;
    }
}

async fn cut<F: Future>(n: usize, work: F) -> Option<F::Output> {
    let mut work = pin!(work);
    let mut pending = 0;
    std::future::poll_fn(|cx| match work.as_mut().poll(cx) {
        Poll::Ready(value) => Poll::Ready(Some(value)),
        Poll::Pending => {
            pending += 1;
            if pending >= n {
                Poll::Ready(None)
            } else {
                Poll::Pending
            }
        }
    })
    .await
}

async fn check_released(db: &Database) {
    let Some(observer) = &db.observer else {
        let checkpoint = db
            .sql
            .all("PRAGMA wal_checkpoint(TRUNCATE)", &[])
            .await
            .unwrap();
        assert_eq!(checkpoint[0].int("busy").unwrap(), 0);
        return;
    };
    loop {
        let active = observer
            .all(
                "SELECT COUNT(*) AS n FROM pg_stat_activity WHERE application_name = ?
                 AND (state LIKE 'idle in transaction%' OR wait_event_type = 'Lock')",
                &[SqlValue::from(&db.tag)],
            )
            .await
            .unwrap();
        if active[0].int("n").unwrap() == 0 {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

async fn plain_get(w: &World, id: &Value) -> Value {
    w.ok(&human(), "obj_get", json!({"item":id})).await
}

async fn check_capacity(db: &Database, w: &World, id: &Value, title: &str) {
    let pause = Pause::new(Point::FirstStatement);
    let n = db.capacity;
    // A cut may leave upkeep due. Hold leases with a read that never retries after upkeep.
    let h = human();
    let readers = join_all((0..n).map(|_| pause.during(w.ok(&h, "obj_chats", json!({"item":id})))));
    let (seen, ()) = tokio::join!(readers, async {
        pause.wait(n).await;
        assert!(cut(1, plain_get(w, id)).await.is_none());
        update(w, id, title).await;
        pause.release(n);
    });
    assert!(seen.iter().all(|row| row["chats"] == json!([])));
    assert_eq!(plain_get(w, id).await["title"], title);
    check_released(db).await;
}

#[tokio::test]
async fn cancelled_snapshot_reads_release_capacity() {
    for db in stores().await {
        let w = world(db.sql.clone(), true).await;
        let item = issue(&w, "initial").await;
        let id = &item["id"];
        let h = human();
        for (case, method, params) in [
            ("success", "obj_get", json!({"item":id})),
            (
                "error",
                "obj_get",
                json!({"item":id, "include":["invalid"]}),
            ),
            (
                "upkeep",
                "obj_records",
                json!({"space":"scp", "type":"state"}),
            ),
        ] {
            for n in 1.. {
                assert!(n <= 256, "{case} never finished");
                if case == "upkeep" {
                    w.advance(DAY);
                }
                let done = within(async {
                    let call = w.call(&h, method, params.clone());
                    if n == 1 {
                        // Cut a live lease even when every database poll is immediately ready.
                        let pause = Pause::new(Point::FirstStatement);
                        tokio::select! {
                            () = pause.wait(1) => None,
                            result = pause.during(call) => Some(result),
                        }
                    } else {
                        cut(n - 1, call).await
                    }
                })
                .await;
                if db.observer.is_some() {
                    within(check_released(&db)).await;
                }
                let title = format!("{case} {n}");
                within(check_capacity(&db, &w, id, &title)).await;
                if let Some(result) = done {
                    assert!(n > 1, "{case} never suspended");
                    if case == "error" {
                        assert_eq!(result.unwrap_err().code, ErrorCode::InvalidParams);
                    } else {
                        result.unwrap();
                    }
                    break;
                }
            }
        }
    }
}

#[tokio::test]
async fn strict_snapshots_refuse_writes_and_reuse_nested_reads() {
    for db in stores().await {
        let w = world(db.sql.clone(), true).await;
        let item = issue(&w, "kept").await;
        let sql = db.sql.inner.as_ref();
        let reader = sql.concurrent_reader().unwrap();
        let pause = Pause::new(Point::FirstStatement);
        let read = reader.read_only(Box::pin(async {
            assert_eq!(sql.in_transaction(), Some(true));
            let rows = sql.all("SELECT title FROM obj_items", &[]).await.unwrap();
            assert_eq!(rows[0].str("title").unwrap(), "kept");
            pause.arrive().await;
            let out = sql
                .read(Box::pin(async {
                    assert_eq!(sql.in_transaction(), Some(true));
                    let refused = sql
                        .transaction(Box::pin(async { panic!("entered a nested write") }))
                        .await;
                    assert_eq!(refused.unwrap_err().code, ErrorCode::Unavailable);
                    let rows = sql.all("SELECT title FROM obj_items", &[]).await?;
                    Ok(json!(rows[0].str("title")?))
                }))
                .await
                .unwrap();
            assert_eq!(out, "kept");
            if sql.dialect() == Dialect::Sqlite {
                let mode = sql.all("PRAGMA query_only", &[]).await.unwrap();
                assert_eq!(mode[0].int("query_only").unwrap(), 1);
            }
            sql.all("UPDATE obj_items SET title = 'lost'", &[]).await?;
            Ok(Value::Null)
        }));
        let (result, ()) = within(async {
            tokio::join!(read, async {
                pause.wait(1).await;
                update(&w, &item["id"], "committed").await;
                pause.release(1);
            })
        })
        .await;
        assert_eq!(result.unwrap_err().code, ErrorCode::Unavailable);
        assert_eq!(sql.in_transaction(), Some(false));
        assert_eq!(plain_get(&w, &item["id"]).await["title"], "committed");
    }
}

#[tokio::test]
async fn snapshot_binding_is_local_to_one_store() {
    for (a, b) in stores().await.into_iter().zip(stores().await) {
        let left = a.sql.inner.as_ref();
        let right = b.sql.inner.as_ref();
        for (sql, n) in [(left, 1_i64), (right, 2)] {
            sql.all("CREATE TABLE homes (n INTEGER)", &[])
                .await
                .unwrap();
            sql.all("INSERT INTO homes (n) VALUES (?)", &[SqlValue::Int(n)])
                .await
                .unwrap();
        }
        let reader = left.concurrent_reader().unwrap();
        within(reader.read_only(Box::pin(async {
            assert_eq!(left.in_transaction(), Some(true));
            assert_eq!(right.in_transaction(), Some(false));
            assert_eq!(count(left, "SELECT n FROM homes").await, 1);
            assert_eq!(count(right, "SELECT n FROM homes").await, 2);
            right
                .transaction(Box::pin(async {
                    right.all("UPDATE homes SET n = 3", &[]).await?;
                    Ok(Value::Null)
                }))
                .await?;
            assert_eq!(count(left, "SELECT n FROM homes").await, 1);
            Ok(Value::Null)
        })))
        .await
        .unwrap();
        assert_eq!(count(right, "SELECT n FROM homes").await, 3);
    }
}

#[tokio::test]
async fn commit_is_visible_before_enqueue() {
    for db in stores().await {
        let w = world(db.sql.clone(), true).await;
        let item = issue(&w, "original").await;
        let id = &item["id"];
        w.state.lock().unwrap().emitted.clear();
        let initial = get(&w, id).await;
        let seq = initial["events"]["events"][0]["seq"].as_i64().unwrap();
        for (i, point, title) in [
            (0, Point::BeforeCommit, "first"),
            (1, Point::Committed, "second"),
        ] {
            let pause = Pause::new(point);
            within(async {
                tokio::join!(pause.during(update(&w, id, title)), async {
                    pause.wait(1).await;
                    let view = get(&w, id).await;
                    if point == Point::BeforeCommit {
                        assert_eq!(view, initial);
                    } else {
                        assert_eq!(view["title"], title);
                        assert_eq!(view["version"], 3);
                        let page = w
                            .ok(
                                &human(),
                                "obj_events",
                                json!({"space":"scp", "after":seq + 1}),
                            )
                            .await;
                        assert_eq!(page["events"].as_array().unwrap().len(), 1);
                        assert_eq!(page["events"][0]["changes"]["title"]["to"], title);
                        assert_eq!(page["events"][0], view["events"]["events"][2]);
                    }
                    assert_eq!(w.state.lock().unwrap().emitted.len(), i);
                    pause.release(1);
                });
            })
            .await;
        }
        let stale = w
            .call(
                &human(),
                "obj_update",
                json!({"item":id, "if_version":1, "set":{"title":"stale"}}),
            )
            .await
            .unwrap_err();
        assert_eq!(stale.code, ErrorCode::Conflict);
        assert_eq!(stale.detail.unwrap()["version"], 3);
        let pause = Pause::new(Point::Committed);
        within(async {
            tokio::select! {
                () = pause.wait(1) => {}
                _ = pause.during(update(&w, id, "last")) => panic!("missed commit"),
            }
            assert_eq!(w.state.lock().unwrap().emitted.len(), 2);
            let recovered = during_chat_check(&w, plain_get(&w, id)).await;
            assert_eq!(recovered["title"], "last");
            assert_eq!(w.state.lock().unwrap().emitted.len(), 3);
        })
        .await;
        let emitted: Vec<_> = w
            .state
            .lock()
            .unwrap()
            .emitted
            .iter()
            .map(|e| e.seq)
            .collect();
        assert_eq!(emitted, [seq + 1, seq + 2, seq + 3]);
    }
}

fn host_effects(w: &World) -> [usize; 7] {
    let state = w.state.lock().unwrap();
    [
        state.emitted.len(),
        state.delivered.len(),
        state.requests.len(),
        state.chats_started.len(),
        state.chat_messages.len(),
        state.chats_ended.len(),
        state.purged.len(),
    ]
}

#[tokio::test]
async fn read_dispatch_has_no_writes() {
    for db in stores().await {
        let w = world(db.sql.clone(), true).await;
        let h = human();
        let item = assigned_issue(&w).await;
        let id = &item["id"];
        let chat = w.ok(&h, "obj_chat_start", json!({"item":id})).await;
        let view = w
            .ok(
                &h,
                "obj_put",
                json!({"type":"view", "space":"scp", "name":"private", "filter":"kind:issue"}),
            )
            .await;
        let replay = json!({"item":id, "set":{"title":"changed"}, "client_id":"repeat"});
        let written = w.ok(&h, "obj_update", replay.clone()).await;
        let effects = host_effects(&w);
        let passes = db.sql.passes.load(SeqCst);
        assert_eq!(w.ok(&h, "obj_update", replay).await, written);
        assert_eq!(db.sql.passes.load(SeqCst), passes);

        for (method, params, upkeep) in [
            ("obj_spaces", json!({}), true),
            (
                "obj_get",
                json!({"item":id, "include":["children","comments","links","relations","events"]}),
                true,
            ),
            ("obj_get", json!({"item":id, "view":"decision"}), true),
            ("obj_items", json!({"view":view["id"], "count":true}), true),
            ("obj_records", json!({"type":"view", "space":"scp"}), true),
            ("obj_events", json!({"space":"scp"}), false),
            ("obj_inbox", json!({}), false),
            ("obj_context", json!({"item":id}), true),
            ("obj_chat_messages", json!({"chat":chat["id"]}), false),
            ("obj_chats", json!({"item":id}), false),
        ] {
            let before = db.sql.passes.load(SeqCst);
            let checks = db.sql.checks.load(SeqCst);
            w.ok(&h, method, params.clone()).await;
            w.advance(DAY);
            w.ok(&h, method, params).await;
            assert_eq!(
                db.sql.passes.load(SeqCst) - before,
                if upkeep { 3 } else { 2 }
            );
            assert_eq!(db.sql.checks.load(SeqCst) - checks, usize::from(upkeep));
            assert_eq!(host_effects(&w), effects);
            w.ok(&h, "obj_spaces", json!({"space":"scp"})).await;
        }
        w.advance(DAY);
        let passes = db.sql.passes.load(SeqCst);
        let checks = db.sql.checks.load(SeqCst);
        assert_eq!(
            w.code(&h, "obj_get", json!({"item":id, "include":["bad"]}))
                .await,
            "invalid_params"
        );
        assert_eq!(db.sql.passes.load(SeqCst), passes + 1);
        assert_eq!(db.sql.checks.load(SeqCst), checks + 1);
        assert_eq!(host_effects(&w), effects);
    }
}
