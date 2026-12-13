mod support;

use scp_core::protocol::{ErrorCode, RelayError};
use scp_objectives::{engine::ObjSql, store::PostgresObjStore};
use serde_json::{Value, json};
use sqlx::{Executor, PgPool};
use std::{sync::Arc, time::Duration};
use support::{World, human, pg_pool};
use tokio::time::{sleep, timeout};

const WAIT: Duration = Duration::from_secs(15);
const INSERT_PAGE: &str = "INSERT INTO obj_probe (n) SELECT generate_series(1, 1000)";

async fn setup() -> Option<(World, Arc<PostgresObjStore>, PgPool)> {
    let pool = pg_pool().await?;
    let store = Arc::new(PostgresObjStore::from_pool(pool.clone()));
    let world = World::with_store(store.clone()).await;
    let statements = sqlx::query_scalar::<_, String>(
        "SELECT format('ALTER TABLE %I.%I SET (autovacuum_enabled = false)', schemaname, tablename)
         FROM pg_catalog.pg_tables WHERE schemaname = current_schema() AND left(tablename, 4) = 'obj_'",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    assert!(!statements.is_empty());
    for statement in statements {
        pool.execute(statement.as_str()).await.unwrap();
    }
    pool.execute("CREATE TABLE obj_probe (n integer) WITH (autovacuum_enabled = false)")
        .await
        .unwrap();
    world
        .ok(
            &human(),
            "obj_space_create",
            json!({"slug": "scp", "key": "SCP"}),
        )
        .await;
    Some((world, store, pool))
}

async fn create(world: &World, count: usize) {
    for start in (0..count).step_by(100) {
        let ops: Vec<Value> = (start..count.min(start + 100))
            .map(|n| {
                json!({
                    "method": "obj_create",
                    "params": {"space": "scp", "kind": "issue", "title": format!("issue {n}")}
                })
            })
            .collect();
        world.ok(&human(), "obj_batch", json!({"ops": ops})).await;
    }
}

async fn stats(pool: &PgPool) -> (bool, i64) {
    sqlx::query_as(
        "SELECT s.last_analyze IS NOT NULL, c.reltuples::bigint
         FROM pg_catalog.pg_stat_user_tables s JOIN pg_catalog.pg_class c ON c.oid = s.relid
         WHERE s.schemaname = current_schema() AND s.relname = 'obj_items'",
    )
    .fetch_one(pool)
    .await
    .unwrap()
}

async fn analyzed(pool: &PgPool, minimum: i64) {
    timeout(WAIT, async {
        loop {
            let (manual, rows) = stats(pool).await;
            if manual && rows >= minimum {
                break;
            }
            sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("obj_items never acquired planner statistics");
}

#[tokio::test]
async fn bulk_creates_refresh_missing_and_outdated_statistics() {
    let Some((world, store, pool)) = setup().await else {
        return;
    };
    create(&world, 1_000).await;
    analyzed(&pool, 1_000).await;
    create(&world, 2_000).await;
    analyzed(&pool, 2_000).await;
    store.close().await;
}

#[tokio::test]
async fn small_batches_and_rolled_back_pages_do_not_analyze() {
    let Some((world, store, pool)) = setup().await else {
        return;
    };
    create(&world, 5).await;
    store
        .transaction(Box::pin(async {
            let failed = store
                .transaction(Box::pin(async {
                    store.all(INSERT_PAGE, &[]).await.unwrap();
                    Err(RelayError::new(ErrorCode::Unavailable, "roll back page"))
                }))
                .await;
            assert!(failed.is_err());
            store
                .all("INSERT INTO obj_probe (n) VALUES (1)", &[])
                .await?;
            Ok(Value::Null)
        }))
        .await
        .unwrap();
    store.close().await;
    let analyzed: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM pg_catalog.pg_stat_user_tables
         WHERE schemaname = current_schema() AND left(relname, 4) = 'obj_' AND last_analyze IS NOT NULL",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(analyzed, 0);
    assert!(stats(&pool).await.1 <= 0);
    assert_eq!(probe_rows(&pool).await, -1);
}

async fn probe_rows(pool: &PgPool) -> i64 {
    sqlx::query_scalar(
        "SELECT reltuples::bigint FROM pg_catalog.pg_class WHERE oid = 'obj_probe'::regclass",
    )
    .fetch_one(pool)
    .await
    .unwrap()
}

/// Compatible with the writer's RowExclusiveLock, exclusive with ANALYZE.
async fn block_analyze(pool: &PgPool) -> sqlx::Transaction<'static, sqlx::Postgres> {
    let mut lock = pool.begin().await.unwrap();
    lock.execute("LOCK TABLE obj_items IN SHARE UPDATE EXCLUSIVE MODE")
        .await
        .unwrap();
    lock
}

async fn waiting(pool: &PgPool) -> i32 {
    timeout(WAIT, async {
        loop {
            let pids = sqlx::query_scalar::<_, i32>(
                "SELECT l.pid FROM pg_catalog.pg_locks l
                 JOIN pg_catalog.pg_stat_activity a ON a.pid = l.pid AND a.datid = l.database
                 WHERE a.datname = current_database() AND a.usename = current_user
                   AND l.relation = 'obj_items'::regclass AND NOT l.granted
                   AND l.mode = 'ShareUpdateExclusiveLock' AND a.query LIKE 'ANALYZE %'",
            )
            .fetch_all(pool)
            .await
            .unwrap();
            if !pids.is_empty() {
                assert_eq!(pids.len(), 1);
                return pids[0];
            }
            sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("no background ANALYZE waiting for obj_items")
}

#[tokio::test]
async fn batch_returns_while_analyze_is_blocked() {
    let Some((world, store, pool)) = setup().await else {
        return;
    };
    create(&world, 900).await;
    let lock = block_analyze(&pool).await;
    timeout(WAIT, create(&world, 100))
        .await
        .expect("batch waited for ANALYZE");
    waiting(&pool).await;
    assert!(!stats(&pool).await.0);
    // Both pages arrive during the same blocked pass.
    for _ in 0..2 {
        store.all(INSERT_PAGE, &[]).await.unwrap();
    }
    assert_eq!(probe_rows(&pool).await, -1);
    lock.rollback().await.unwrap();
    timeout(WAIT, store.close()).await.unwrap();
    analyzed(&pool, 1_000).await;
    assert_eq!(probe_rows(&pool).await, 2_000);
}

#[tokio::test]
async fn cancelled_analyze_preserves_the_commit() {
    let Some((world, store, pool)) = setup().await else {
        return;
    };
    create(&world, 900).await;
    let lock = block_analyze(&pool).await;
    timeout(WAIT, create(&world, 100)).await.unwrap();
    let pid = waiting(&pool).await;
    let cancelled: bool = sqlx::query_scalar("SELECT pg_cancel_backend($1)")
        .bind(pid)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert!(cancelled);
    timeout(WAIT, store.close()).await.unwrap();
    lock.rollback().await.unwrap();
    assert!(!stats(&pool).await.0);
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM obj_items")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(count, 1_000);
}
