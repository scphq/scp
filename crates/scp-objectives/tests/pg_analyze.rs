mod support;

use scp_core::protocol::{ErrorCode, RelayError};
use scp_objectives::{engine::ObjSql, store::PostgresObjStore};
use serde_json::{Value, json};
use sqlx::{Executor, PgPool};
use std::{sync::Arc, time::Duration};
use support::{World, human, pg_pool};
use tokio::{
    sync::Notify,
    time::{sleep, timeout},
};

const WAIT: Duration = Duration::from_secs(15);
const INSERT_PAGE: &str = "INSERT INTO obj_probe (n) SELECT generate_series(1, 1000)";

// The worker visits obj_witness after obj_items and obj_probe in the same pass.
const WITNESS: &str = "INSERT INTO obj_witness (n) SELECT generate_series(1, 1000)";

async fn probes() -> Option<PgPool> {
    let pool = pg_pool().await?;
    pool.execute(
        "CREATE TABLE obj_probe (n integer) WITH (autovacuum_enabled = false);
         CREATE TABLE obj_witness (n integer) WITH (autovacuum_enabled = false)",
    )
    .await
    .unwrap();
    Some(pool)
}

async fn setup() -> Option<(World, Arc<PostgresObjStore>, PgPool)> {
    let pool = probes().await?;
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

async fn stats(pool: &PgPool, name: &str) -> (i64, i64) {
    sqlx::query_as(
        "SELECT s.analyze_count, c.reltuples::bigint
         FROM pg_catalog.pg_stat_user_tables s JOIN pg_catalog.pg_class c ON c.oid = s.relid
         WHERE s.relid = to_regclass($1)",
    )
    .bind(name)
    .fetch_one(pool)
    .await
    .unwrap()
}

async fn analyzed(pool: &PgPool, name: &str, minimum: i64) {
    timeout(WAIT, async {
        loop {
            let (passes, rows) = stats(pool, name).await;
            if passes > 0 && rows >= minimum {
                break;
            }
            sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("{name} never acquired statistics for {minimum} rows"));
}

#[tokio::test]
async fn bulk_creates_refresh_missing_and_outdated_statistics() {
    let Some((world, store, pool)) = setup().await else {
        return;
    };
    create(&world, 1_000).await;
    analyzed(&pool, "obj_items", 1_000).await;
    create(&world, 2_000).await;
    analyzed(&pool, "obj_items", 2_000).await;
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
            store.all(WITNESS, &[]).await?;
            Ok(Value::Null)
        }))
        .await
        .unwrap();
    analyzed(&pool, "obj_witness", 1_000).await;
    store.close().await;
    let analyzed: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM pg_catalog.pg_stat_user_tables
         WHERE schemaname = current_schema() AND left(relname, 4) = 'obj_'
           AND relname <> 'obj_witness' AND last_analyze IS NOT NULL",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(analyzed, 0);
}

/// Compatible with the writer's RowExclusiveLock, exclusive with ANALYZE.
async fn block_analyze(pool: &PgPool) -> sqlx::Transaction<'static, sqlx::Postgres> {
    let mut lock = pool.begin().await.unwrap();
    lock.execute("LOCK TABLE obj_probe IN SHARE UPDATE EXCLUSIVE MODE")
        .await
        .unwrap();
    lock
}

#[tokio::test]
async fn locked_tables_retry_on_one_more_write_and_coalesce_pages() {
    let Some((world, store, pool)) = setup().await else {
        return;
    };
    create(&world, 900).await;
    let mut lock = block_analyze(&pool).await;
    lock.execute("LOCK TABLE obj_items IN SHARE UPDATE EXCLUSIVE MODE")
        .await
        .unwrap();
    timeout(WAIT, create(&world, 100))
        .await
        .expect("batch waited for ANALYZE");
    store.all(INSERT_PAGE, &[]).await.unwrap();
    store
        .transaction(Box::pin(async {
            store.all(INSERT_PAGE, &[]).await?;
            store.all(WITNESS, &[]).await?;
            Ok(Value::Null)
        }))
        .await
        .unwrap();
    analyzed(&pool, "obj_witness", 1_000).await;
    assert_eq!(stats(&pool, "obj_items").await.0, 0);
    assert_eq!(stats(&pool, "obj_probe").await.0, 0);

    lock.rollback().await.unwrap();
    store
        .all("INSERT INTO obj_probe VALUES (0)", &[])
        .await
        .unwrap();
    analyzed(&pool, "obj_items", 1_000).await;
    analyzed(&pool, "obj_probe", 2_001).await;
    store.close().await;
    assert_eq!(stats(&pool, "obj_probe").await, (1, 2_001));
}

// The writer opens the only connection. Its first reuse is the worker's first attempt.
fn single_connection(
    pool: &PgPool,
    started: Arc<Notify>,
    resume: Option<Arc<Notify>>,
) -> PostgresObjStore {
    let resume = std::sync::Mutex::new(resume);
    let options = pool
        .options()
        .clone()
        .max_connections(1)
        .before_acquire(move |_, _| {
            started.notify_one();
            let resume = resume.lock().unwrap().take();
            Box::pin(async move {
                if let Some(resume) = resume {
                    resume.notified().await;
                }
                Ok(true)
            })
        });
    PostgresObjStore::from_pool(options.connect_lazy_with((*pool.connect_options()).clone()))
}

#[tokio::test]
async fn close_finishes_the_locked_attempt_and_skips_the_next_table() {
    let Some(pool) = probes().await else {
        return;
    };
    let lock = block_analyze(&pool).await;
    let started = Arc::new(Notify::new());
    let resume = Arc::new(Notify::new());
    let store = single_connection(&pool, started.clone(), Some(resume.clone()));
    let write = store.transaction(Box::pin(async {
        store.all(INSERT_PAGE, &[]).await?;
        store.all(WITNESS, &[]).await?;
        Ok(Value::Null)
    }));
    timeout(WAIT, write)
        .await
        .expect("commit waited for the worker")
        .unwrap();
    timeout(WAIT, started.notified()).await.unwrap();
    resume.notify_one();
    timeout(Duration::from_secs(3), store.close())
        .await
        .expect("close waited for the lock");
    assert_eq!(stats(&pool, "obj_witness").await.0, 0);
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM obj_probe")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(count, 1_000);
    lock.rollback().await.unwrap();
}

#[tokio::test]
async fn dropped_savepoint_restores_the_outer_count() {
    let Some(pool) = probes().await else {
        return;
    };
    let store = PostgresObjStore::from_pool(pool.clone());
    store
        .transaction(Box::pin(async {
            store
                .all("INSERT INTO obj_probe SELECT generate_series(1, 999)", &[])
                .await?;
            let inserted = Notify::new();
            tokio::select! {
                result = store.transaction(Box::pin(async {
                    store.all(INSERT_PAGE, &[]).await.unwrap();
                    inserted.notify_one();
                    std::future::pending().await
                })) => panic!("savepoint returned: {result:?}"),
                _ = inserted.notified() => {}
            }
            store.all(WITNESS, &[]).await?;
            Ok(Value::Null)
        }))
        .await
        .unwrap();
    analyzed(&pool, "obj_witness", 1_000).await;
    assert_eq!(stats(&pool, "obj_probe").await.0, 0);
    store
        .all("INSERT INTO obj_probe VALUES (0)", &[])
        .await
        .unwrap();
    analyzed(&pool, "obj_probe", 1_000).await;
    store.close().await;
    assert_eq!(stats(&pool, "obj_probe").await, (1, 1_000));
}

#[tokio::test]
async fn updates_and_balanced_inserts_and_deletes_do_not_refresh_statistics() {
    let Some(pool) = probes().await else {
        return;
    };
    let store = PostgresObjStore::from_pool(pool.clone());
    pool.execute(INSERT_PAGE).await.unwrap();
    pool.execute(
        "CREATE TABLE obj_queue (n integer) WITH (autovacuum_enabled = false);
         CREATE TABLE obj_keys (n integer PRIMARY KEY) WITH (autovacuum_enabled = false)",
    )
    .await
    .unwrap();
    const UPDATE: &str = "UPDATE obj_probe SET n = n";
    const ENQUEUE: &str = "INSERT INTO obj_queue SELECT generate_series(1, 500)";
    const UPSERT: &str = "INSERT INTO obj_keys SELECT generate_series(1, 1000)
                          ON CONFLICT (n) DO UPDATE SET n = excluded.n";
    for pass in 1..=2 {
        store
            .transaction(Box::pin(async {
                store.all(UPDATE, &[]).await?;
                store.all(ENQUEUE, &[]).await?;
                store.all("DELETE FROM obj_queue", &[]).await?;
                store.all(UPSERT, &[]).await?;
                store.all(WITNESS, &[]).await?;
                Ok(Value::Null)
            }))
            .await
            .unwrap();
        analyzed(&pool, "obj_witness", pass * 1_000).await;
    }
    store.close().await;
    assert_eq!(stats(&pool, "obj_probe").await, (1, 1_000));
    assert_eq!(stats(&pool, "obj_queue").await.0, 1);
    assert_eq!(stats(&pool, "obj_keys").await, (1, 1_000));
}

#[tokio::test]
async fn analyze_follows_the_writers_search_path() {
    let Some(pool) = probes().await else {
        return;
    };
    let options = pool.options().clone().after_connect(|conn, _| {
        Box::pin(async move {
            conn.execute(
                "SELECT set_config('search_path', 'pg_catalog,' || current_schema(), false)",
            )
            .await?;
            Ok(())
        })
    });
    let configured = options.connect_lazy_with((*pool.connect_options()).clone());
    let store = PostgresObjStore::from_pool(configured);
    store.all(INSERT_PAGE, &[]).await.unwrap();
    analyzed(&pool, "obj_probe", 1_000).await;
    store.all(INSERT_PAGE, &[]).await.unwrap();
    analyzed(&pool, "obj_probe", 2_000).await;
    store.close().await;
}

#[tokio::test]
async fn missing_analyze_privilege_disables_only_that_table_for_the_store() {
    let Some(pool) = probes().await else {
        return;
    };
    let can_switch: bool = sqlx::query_scalar(
        "SELECT current_setting('is_superuser')::boolean
            AND to_regrole('pg_write_all_data') IS NOT NULL",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    if !can_switch {
        return;
    }
    let started = Arc::new(Notify::new());
    let store = single_connection(&pool, started.clone(), None);
    store
        .transaction(Box::pin(async {
            store.all("SET ROLE pg_write_all_data", &[]).await?;
            store.all(INSERT_PAGE, &[]).await?;
            Ok(Value::Null)
        }))
        .await
        .unwrap();
    timeout(WAIT, started.notified()).await.unwrap();
    // The next writer gets the connection only after the privilege check.
    store
        .transaction(Box::pin(async {
            store.all("RESET ROLE", &[]).await?;
            store.all(INSERT_PAGE, &[]).await?;
            store.all(WITNESS, &[]).await?;
            Ok(Value::Null)
        }))
        .await
        .unwrap();
    analyzed(&pool, "obj_witness", 1_000).await;
    store.close().await;
    assert_eq!(stats(&pool, "obj_probe").await.0, 0);
}
