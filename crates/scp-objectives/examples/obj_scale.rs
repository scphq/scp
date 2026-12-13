//! Objectives at scale on the engine directly: loads a space with N issues under a project tree (obj_batch, 100 per call),
//! then times pages of obj_items over indexed filters and sorts, search, the decisions view, a deep obj_update and obj_get
//! with its rollup.
//!
//!   cargo run --release -p scp-objectives --example obj_scale -- --store sqlite --issues 50000 --rounds 40
//!   SCP_TEST_PG_URL=postgres://... cargo run --release -p scp-objectives --example obj_scale -- --store pg
//!
//! `--pragmas broker` sets the SQLite pragmas the TypeScript broker sets on its database (synchronous NORMAL, a 64 MiB
//! cache, a 256 MiB mmap) on the SqliteObjStore before the run.
//!
//! `--count` reports engine SQL statements per issue for the load loop alone.
//! `--reads gated|concurrent` selects serialized or concurrent snapshot reads (default `concurrent`).
//!
//! `--analyze now` refreshes planner statistics after the load. The default `--analyze none` skips that step.
//! On PostgreSQL the store still refreshes statistics in the background during the load.
//! `--settle <seconds>` waits before the timed queries (default 0).
//!
//! OBJ_SCALE_PG_JIT=off sets the session's `jit` on the PostgreSQL connections.
//!
//! `--clients 8,16` then drives the same engine from that many tokio tasks at once, each running `--ops` calls of a mixed
//! workload (70% reads: list, state filter, search, get; 30% writes: update, create, comment), and reports p50/p95/max per
//! operation and the total calls per second for each client count.
#[path = "../tests/support/count.rs"]
mod count;

use async_trait::async_trait;
use scp_core::protocol::{ErrorCode, RelayError};
use scp_objectives::{
    engine::*,
    store::{PostgresObjStore, SqliteObjStore},
    types::{ObjCaller, ObjCallerKind, ObjPrincipalKind, ObjPrincipalView},
};
use serde_json::{Map, Value, json};
use sqlx::{
    Executor,
    postgres::{PgConnectOptions, PgPoolOptions},
};
use std::{collections::BTreeMap, str::FromStr, sync::Arc, time::Instant};

struct Host;

#[async_trait]
impl ObjHost for Host {
    fn home(&self) -> String {
        "local".into()
    }
    fn is_home(&self, segment: &str) -> bool {
        segment == "local" || segment == "me"
    }
    fn now(&self) -> i64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0)
    }
    fn hash(&self, value: &str) -> String {
        value.to_owned()
    }
    async fn principal(&self, id: &str) -> Option<ObjPrincipalView> {
        (id == "ep_human").then(|| ObjPrincipalView {
            id: id.into(),
            kind: ObjPrincipalKind::Human,
            address: Some("local/".into()),
            name: "human".into(),
            presence: None,
            harness: None,
            status: None,
        })
    }
    async fn resolve(&self, input: &str) -> Option<String> {
        matches!(input, "human" | "local/human").then(|| "ep_human".into())
    }
    async fn ancestors(&self, _endpoint: &str) -> Vec<String> {
        Vec::new()
    }
    async fn authority(&self, _a: &str, _b: &str) -> bool {
        false
    }
    async fn steward(&self, principal: &str) -> bool {
        principal == "ep_human"
    }
    async fn my_agents(&self, _caller: &ObjCaller) -> MyAgents {
        MyAgents::All
    }
    fn secret(&self, _text: &str) -> Option<String> {
        None
    }
    async fn deliver(&self, _delivery: ObjDelivery) -> Result<(), RelayError> {
        Ok(())
    }
    async fn endpoint(&self, _id: &str) -> Option<ObjEndpointState> {
        None
    }
    async fn request(&self, request: ObjRequest) -> Result<String, RelayError> {
        Err(RelayError::new(
            ErrorCode::NotFound,
            format!("no endpoint {}", request.to),
        ))
    }
    fn redact(&self, text: &str) -> String {
        text.to_owned()
    }
    async fn start_chat(&self, _chat: ObjChatLaunch) -> Result<(), RelayError> {
        Ok(())
    }
    async fn chat_message(&self, _message: ObjChatMessageOut) -> Result<(), RelayError> {
        Ok(())
    }
    async fn purge_thread(&self, _thread: &str) -> Result<(), RelayError> {
        Ok(())
    }
    async fn end_chat(&self, _chat: ObjChatStop) -> Result<(), RelayError> {
        Ok(())
    }
    async fn emit(&self, _event: ObjEmitted) -> Result<(), RelayError> {
        Ok(())
    }
}

fn pct(values: &[f64], p: usize) -> f64 {
    let mut sorted = values.to_vec();
    sorted.sort_by(f64::total_cmp);
    let at = (sorted.len() * p / 100).min(sorted.len().saturating_sub(1));
    (sorted.get(at).copied().unwrap_or(0.0) * 10.0).round() / 10.0
}

fn spread(values: &[f64]) -> Value {
    json!({"p50": pct(values, 50), "p95": pct(values, 95), "max": pct(values, 100)})
}

fn ms(t: Instant) -> f64 {
    t.elapsed().as_secs_f64() * 1000.0
}

async fn pg_store(url: &str) -> Arc<dyn ObjSql> {
    let schema = format!("obj_scale_{}", std::process::id());
    let admin = PgPoolOptions::new()
        .max_connections(1)
        .connect(url)
        .await
        .expect("PostgreSQL is unreachable");
    admin
        .execute(format!("DROP SCHEMA IF EXISTS {schema} CASCADE; CREATE SCHEMA {schema}").as_str())
        .await
        .unwrap();
    admin.close().await;
    let mut options = PgConnectOptions::from_str(url)
        .unwrap()
        .options([("search_path", schema.as_str())]);
    if let Some(jit) = std::env::var("OBJ_SCALE_PG_JIT")
        .ok()
        .filter(|j| !j.is_empty())
    {
        options = options.options([("jit", jit.as_str())]);
    }
    let pool = PgPoolOptions::new()
        .max_connections(8)
        .connect_with(options)
        .await
        .unwrap();
    eprintln!("schema {schema}");
    Arc::new(PostgresObjStore::from_pool(pool))
}

async fn analyze(sql: &dyn ObjSql) -> Res<()> {
    match sql.dialect() {
        Dialect::Sqlite => {
            sql.all("ANALYZE", &[]).await?;
        }
        Dialect::Postgres => {
            // Bare ANALYZE reaches beyond the benchmark schema.
            let statements = sql
                .all(
                    "SELECT format('ANALYZE %I.%I', schemaname, tablename) AS stmt FROM pg_catalog.pg_tables \
                     WHERE schemaname = current_schema() AND left(tablename, 4) = 'obj_'",
                    &[],
                )
                .await?;
            assert!(!statements.is_empty(), "no objectives tables to analyze");
            for row in statements {
                sql.all(&row.str("stmt")?, &[]).await?;
            }
        }
    }
    Ok(())
}

struct Bench {
    obj: Objectives,
    caller: ObjCaller,
}

impl Bench {
    async fn call(&self, method: &str, params: Value) -> Value {
        match self.obj.call(&self.caller, method, params.clone()).await {
            Ok(v) => v,
            Err(e) => panic!("{method} {params} failed: {} {}", e.code, e.message),
        }
    }

    async fn time(&self, rounds: usize, params: Value) -> Value {
        let mut out = Vec::with_capacity(rounds);
        let mut cursor: Option<String> = None;
        for r in 0..rounds {
            let mut p: Map<String, Value> = json!({"space": "big", "limit": 50})
                .as_object()
                .cloned()
                .unwrap();
            p.extend(params.as_object().cloned().unwrap_or_default());
            if let Some(c) = cursor.as_ref().filter(|_| r % 4 != 0) {
                p.insert("cursor".into(), json!(c));
            }
            let t = Instant::now();
            let page = self.call("obj_items", Value::Object(p)).await;
            out.push(ms(t));
            cursor = page["cursor"].as_str().map(str::to_owned);
        }
        spread(&out)
    }
}

const MIX: &[(&str, u64)] = &[
    ("list_default", 20),
    ("state_in", 15),
    ("search", 15),
    ("get", 20),
    ("update", 15),
    ("create", 8),
    ("comment", 7),
];

async fn mixed_op(b: &Bench, op: &str, n: u64, ids: &[String], parents: &[String]) {
    let id = &ids[n as usize % ids.len()];
    match op {
        "list_default" => b.call("obj_items", json!({"space": "big", "limit": 50})).await,
        "state_in" => {
            b.call(
                "obj_items",
                json!({"space": "big", "limit": 50, "filter": "state:todo,in_progress"}),
            )
            .await
        }
        "search" => {
            b.call("obj_items", json!({"space": "big", "limit": 50, "q": "rate lim"}))
                .await
        }
        "get" => b.call("obj_get", json!({"item": id})).await,
        "update" => {
            b.call(
                "obj_update",
                json!({"item": id, "set": {"priority": n % 5, "estimate": (n % 3) + 1}}),
            )
            .await
        }
        "create" => {
            b.call(
                "obj_create",
                json!({"parent": parents[n as usize % parents.len()], "kind": "issue", "title": format!("rate concurrent {n}"), "subscribe": false}),
            )
            .await
        }
        _ => {
            b.call(
                "obj_put",
                json!({"type": "comment", "item": id, "body": format!("note {n}")}),
            )
            .await
        }
    };
}

async fn concurrent(
    b: Arc<Bench>,
    clients: usize,
    ops: usize,
    ids: Arc<Vec<String>>,
    parents: Arc<Vec<String>>,
) -> Value {
    let start = Instant::now();
    let tasks: Vec<_> = (0..clients)
        .map(|c| {
            let (b, ids, parents) = (b.clone(), ids.clone(), parents.clone());
            tokio::spawn(async move {
                let mut seed = 0x9E37_79B9_7F4A_7C15u64 ^ ((c as u64 + 1) * 0x100_0000_01B3);
                let mut out: Vec<(&'static str, f64)> = Vec::with_capacity(ops);
                for _ in 0..ops {
                    seed ^= seed << 13;
                    seed ^= seed >> 7;
                    seed ^= seed << 17;
                    let mut roll = seed % 100;
                    let op = MIX
                        .iter()
                        .find(|(_, w)| {
                            if roll < *w {
                                true
                            } else {
                                roll -= w;
                                false
                            }
                        })
                        .map(|(name, _)| *name)
                        .unwrap_or("comment");
                    let t = Instant::now();
                    mixed_op(&b, op, seed >> 8, &ids, &parents).await;
                    out.push((op, ms(t)));
                }
                out
            })
        })
        .collect();
    let mut by_op: BTreeMap<&str, Vec<f64>> = BTreeMap::new();
    let mut all = Vec::new();
    for t in tasks {
        for (op, v) in t.await.unwrap() {
            by_op.entry(op).or_default().push(v);
            all.push(v);
        }
    }
    let wall = start.elapsed().as_secs_f64();
    let mut r = Map::new();
    r.insert("clients".into(), json!(clients));
    r.insert("calls".into(), json!(all.len()));
    r.insert("wall_s".into(), json!((wall * 10.0).round() / 10.0));
    r.insert(
        "calls_per_s".into(),
        json!((all.len() as f64 / wall * 10.0).round() / 10.0),
    );
    r.insert("all".into(), spread(&all));
    for (op, v) in by_op {
        let mut s = spread(&v);
        s["n"] = json!(v.len());
        r.insert(op.into(), s);
    }
    Value::Object(r)
}

#[tokio::main]
async fn main() {
    let mut store = "sqlite".to_owned();
    let mut reads = "concurrent".to_owned();
    let mut issues = 50_000usize;
    let mut rounds = 40usize;
    let mut clients: Vec<usize> = Vec::new();
    let mut ops = 200usize;
    let mut pragmas = String::new();
    let mut count = false;
    let mut analyze_now = false;
    let mut settle_s = 0u64;
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        if a == "--count" {
            count = true;
            continue;
        }
        let v = args.next().unwrap_or_default();
        match a.as_str() {
            "--store" => store = v,
            "--reads" => match v.as_str() {
                "gated" | "concurrent" => reads = v,
                _ => panic!("--reads expects gated or concurrent"),
            },
            "--issues" => issues = v.parse().expect("--issues"),
            "--rounds" => rounds = v.parse().expect("--rounds"),
            "--clients" => {
                clients = v
                    .split(',')
                    .map(|c| c.parse().expect("--clients"))
                    .collect()
            }
            "--ops" => ops = v.parse().expect("--ops"),
            "--pragmas" => pragmas = v,
            "--analyze" => {
                analyze_now = match v.as_str() {
                    "none" => false,
                    "now" => true,
                    _ => panic!("--analyze expects none or now"),
                }
            }
            "--settle" => settle_s = v.parse().expect("--settle"),
            _ => panic!("unknown argument {a}"),
        }
    }
    let dir = std::env::temp_dir().join(format!("obj-scale-{}", std::process::id()));
    let sql: Arc<dyn ObjSql> = match store.as_str() {
        "sqlite" => {
            std::fs::create_dir_all(&dir).unwrap();
            let path = dir.join("obj.db");
            let db = SqliteObjStore::open(path.to_str().unwrap()).await.unwrap();
            if pragmas == "broker" {
                for p in [
                    "PRAGMA synchronous = NORMAL",
                    "PRAGMA cache_size = -65536",
                    "PRAGMA mmap_size = 268435456",
                ] {
                    db.all(p, &[]).await.unwrap();
                }
            }
            Arc::new(db)
        }
        "pg" => pg_store(&std::env::var("SCP_TEST_PG_URL").expect("SCP_TEST_PG_URL")).await,
        other => panic!("unknown store {other}"),
    };
    let counter = count.then(|| Arc::new(count::Counting::new(sql.clone())));
    let sql: Arc<dyn ObjSql> = match &counter {
        Some(counter) => counter.clone(),
        None => sql,
    };
    let obj = Objectives::new(sql, Arc::new(Host), None);
    let obj = if reads == "concurrent" {
        obj.with_concurrent_reads()
    } else {
        obj
    };
    obj.migrate().await.unwrap();
    let b = Bench {
        obj,
        caller: ObjCaller {
            principal: "ep_human".into(),
            kind: ObjCallerKind::Human,
            steward: true,
            read_only: false,
        },
    };

    b.call("obj_space_create", json!({"slug": "big", "key": "BIG"}))
        .await;
    for name in ["bug", "perf", "docs"] {
        b.call(
            "obj_put",
            json!({"type": "label", "space": "big", "name": name}),
        )
        .await;
    }
    let top = b
        .call(
            "obj_create",
            json!({"space": "big", "kind": "project", "title": "top"}),
        )
        .await;
    let top_id = top["id"].as_str().unwrap().to_owned();
    let mut projects: Vec<String> = Vec::new();
    let mut parent = top_id.clone();
    for d in 0..8 {
        let p = b
            .call(
                "obj_create",
                json!({"parent": parent, "kind": "project", "title": format!("level {d}")}),
            )
            .await;
        parent = p["id"].as_str().unwrap().to_owned();
        projects.push(parent.clone());
    }
    let states = [
        "backlog",
        "todo",
        "in_progress",
        "in_review",
        "done",
        "canceled",
    ];
    let words = [
        "rate", "limit", "publish", "bridge", "hub", "cursor", "index", "search", "rollup",
        "cycle", "agent", "owner",
    ];
    if let Some(counter) = &counter {
        counter.take();
    }
    let load_start = Instant::now();
    let mut n = 0;
    while n < issues {
        let ops: Vec<Value> = (n..issues.min(n + 100))
            .map(|k| {
                let labels: &[&str] = if k % 3 == 0 {
                    &["bug"]
                } else if k % 5 == 0 {
                    &["perf"]
                } else {
                    &[]
                };
                json!({
                    "method": "obj_create",
                    "params": {
                        "parent": projects[k % projects.len()],
                        "kind": "issue",
                        "title": format!("{} {} task {k}", words[k % words.len()], words[(k * 7) % words.len()]),
                        "body": format!("body of {k} {}", words[(k * 3) % words.len()]),
                        "priority": k % 5,
                        "state": states[k % states.len()],
                        "estimate": (k % 4) + 1,
                        "labels": labels,
                        "subscribe": false,
                    }
                })
            })
            .collect();
        b.call("obj_batch", json!({"ops": ops})).await;
        n += 100;
    }
    let load_s = (load_start.elapsed().as_secs_f64() * 10.0).round() / 10.0;
    eprintln!("loaded {issues} in {load_s}s");
    if let Some(counter) = &counter {
        let statements = counter.take();
        let per_issue = statements as f64 / issues.max(1) as f64;
        eprintln!("{statements} statements, {per_issue:.3} statements per loaded issue");
    }

    let mut results = Map::new();
    results.insert("target".into(), json!(format!("rust-{store}")));
    results.insert("reads".into(), json!(reads));
    if !pragmas.is_empty() {
        results.insert("pragmas".into(), json!(pragmas));
    }
    results.insert("issues".into(), json!(issues));
    results.insert("rounds".into(), json!(rounds));
    results.insert("load_s".into(), json!(load_s));
    if analyze_now {
        let start = Instant::now();
        analyze(b.obj.sql()).await.unwrap();
        let analyze_s = start.elapsed().as_secs_f64();
        eprintln!("analyzed in {analyze_s:.3}s");
        results.insert("analyze".into(), json!("now"));
        results.insert("analyze_s".into(), json!(analyze_s));
    }
    if settle_s > 0 {
        tokio::time::sleep(std::time::Duration::from_secs(settle_s)).await;
    }
    results.insert("settle_s".into(), json!(settle_s));
    let cases = [
        ("list_default", json!({})),
        ("state_in", json!({"filter": "state:todo,in_progress"})),
        ("label", json!({"filter": "label:bug"})),
        (
            "priority_sort",
            json!({"filter": "priority:<=high", "sort": [{"field": "priority", "dir": "asc"}]}),
        ),
        (
            "under_project",
            json!({"filter": {"field": "project", "op": "under", "value": projects[4]}}),
        ),
        (
            "due_sort",
            json!({"sort": [{"field": "due", "dir": "asc"}]}),
        ),
        ("search", json!({"q": "rate lim"})),
        ("decisions", json!({"view": "decisions"})),
    ];
    for (name, params) in cases {
        let r = b.time(rounds, params).await;
        eprintln!("{name} {r}");
        results.insert(name.into(), r);
    }
    let leaf = b
        .call(
            "obj_items",
            json!({"space": "big", "filter": {"field": "parent", "op": "eq", "value": projects[7]}, "limit": 1}),
        )
        .await;
    let leaf_id = leaf["items"][0]["id"].as_str().unwrap().to_owned();
    let mut upd = Vec::with_capacity(rounds);
    let mut get = Vec::with_capacity(rounds);
    for r in 0..rounds {
        let t = Instant::now();
        b.call(
            "obj_update",
            json!({"item": leaf_id, "set": {"state": states[r % states.len()], "estimate": (r % 3) + 1}}),
        )
        .await;
        upd.push(ms(t));
        let t = Instant::now();
        b.call("obj_get", json!({"item": top_id})).await;
        get.push(ms(t));
    }
    results.insert("update_depth9".into(), spread(&upd));
    results.insert("get_rollup".into(), spread(&get));
    if !clients.is_empty() {
        let mut ids = Vec::new();
        let mut cursor = Value::Null;
        for _ in 0..4 {
            let mut p = json!({"space": "big", "limit": 50, "filter": "kind:issue"});
            if !cursor.is_null() {
                p["cursor"] = cursor.clone();
            }
            let page = b.call("obj_items", p).await;
            ids.extend(
                page["items"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|i| i["id"].as_str().map(str::to_owned)),
            );
            cursor = page["cursor"].clone();
        }
        let (ids, parents) = (Arc::new(ids), Arc::new(projects.clone()));
        let b = Arc::new(b);
        let mut runs = Vec::new();
        for c in clients {
            let r = concurrent(b.clone(), c, ops, ids.clone(), parents.clone()).await;
            eprintln!("concurrent {r}");
            runs.push(r);
        }
        results.insert("concurrent".into(), json!(runs));
    }
    println!(
        "{}",
        serde_json::to_string_pretty(&Value::Object(results)).unwrap()
    );
    let _ = std::fs::remove_dir_all(&dir);
}
