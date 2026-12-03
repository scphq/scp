mod messages_support;

use std::sync::Arc;

use messages_support::{TestCore, params};
use scp_broker::core::timestamp;
use scp_broker::state::Mode;
use scp_broker::store::sqlite::SqliteStore;
use scp_broker::store::{SqlValue, Storage, StoreError, schema::migrate, transaction};
use serde_json::{Value, json};

async fn seen(store: &dyn Storage, statement: &str) -> Option<SqlValue> {
    store
        .all(statement, &[])
        .await
        .expect(statement)
        .first()
        .and_then(|row| row.get("last_seen").cloned())
}

/// what another connection to the file reads: only what was written
async fn written(path: &std::path::Path) -> SqlValue {
    let other = SqliteStore::open(path).expect("second store");
    let value = other
        .read("SELECT last_seen FROM endpoints WHERE id = 'ep'", &[])
        .await
        .expect("written row")[0]["last_seen"]
        .clone();
    other.close().await.expect("close second store");
    value
}

#[tokio::test]
async fn every_last_seen_reader_sees_a_kept_touch() {
    let dir = std::env::temp_dir().join(format!("scp-touch-{:032x}", rand::random::<u128>()));
    tokio::fs::create_dir(&dir).await.expect("directory");
    let path = dir.join("relay.db");
    let store = Arc::new(SqliteStore::open(&path).expect("store"));
    migrate(store.as_ref(), 1).await.expect("migrate");
    store
        .all(
            "INSERT INTO endpoints (id, handle, kind, created_at, last_seen) VALUES ('ep', 'ep', 'agent', 1, 1)",
            &[],
        )
        .await
        .expect("endpoint");
    let int = SqlValue::Int;

    assert!(
        store.touch("ep", 1_000).await.expect("touch"),
        "the touch is kept"
    );
    assert_eq!(
        written(&path).await,
        int(1),
        "a kept touch is not written yet"
    );
    assert_eq!(
        seen(store.as_ref(), "SELECT * FROM endpoints WHERE id = 'ep'").await,
        Some(int(1_000)),
        "a row read"
    );
    assert_eq!(
        seen(
            store.as_ref(),
            "UPDATE endpoints SET title = 't' WHERE id = 'ep' RETURNING *"
        )
        .await,
        Some(int(1_000)),
        "a row a write returns"
    );
    assert_eq!(
        store
            .all("SELECT id FROM endpoints WHERE last_seen = 1000", &[])
            .await
            .expect("predicate")
            .len(),
        1,
        "a statement that names last_seen"
    );
    assert_eq!(
        written(&path).await,
        int(1_000),
        "that statement wrote it first"
    );

    store.touch("ep", 1_500).await.expect("touch");
    assert_eq!(
        store
            .read("SELECT * FROM endpoints WHERE id = 'ep'", &[])
            .await
            .expect("pool read")[0]["last_seen"],
        int(1_500),
        "a row read on the read pool"
    );

    store.touch("ep", 2_000).await.expect("touch");
    let pinned = store.pinned().await.expect("pin").expect("a free reader");
    assert_eq!(
        seen(
            pinned.as_ref(),
            "SELECT last_seen FROM endpoints WHERE id = 'ep'"
        )
        .await,
        Some(int(2_000)),
        "a pinned read"
    );
    drop(pinned);

    store.touch("ep", 3_000).await.expect("touch");
    let inside = transaction(store.clone() as Arc<dyn Storage>, async {
        Ok::<_, StoreError>(seen(store.as_ref(), "SELECT * FROM endpoints WHERE id = 'ep'").await)
    })
    .await
    .expect("transaction");
    assert_eq!(inside, Some(int(3_000)), "a read inside a transaction");

    store.touch("ep", 4_000).await.expect("touch");
    let refused = transaction(store.clone() as Arc<dyn Storage>, async {
        store
            .all("UPDATE endpoints SET title = 'gone' WHERE id = 'ep'", &[])
            .await?;
        Err::<(), _>(StoreError::Database("refused".into()))
    })
    .await;
    assert!(refused.is_err());
    assert_eq!(
        written(&path).await,
        int(4_000),
        "a rollback keeps the touch"
    );

    store.touch("ep", 5_000).await.expect("touch");
    store.flush().await.expect("flush");
    assert_eq!(written(&path).await, int(5_000), "a flush writes it");

    drop(store);
    tokio::fs::remove_dir_all(dir).await.expect("cleanup");
}

#[tokio::test]
async fn a_call_sees_the_last_seen_its_own_admission_kept() {
    let mut test = TestCore::new().await;
    let conn = test.core.state.connect();
    test.core
        .state
        .connections
        .get_mut(&conn)
        .map(|c| {
            c.endpoint = Some("sender".into());
            c.mode = Mode::Agent;
        })
        .expect("connection");
    test.store
        .all(
            "UPDATE endpoints SET last_seen = 1 WHERE id = 'sender'",
            &[],
        )
        .await
        .expect("an old last_seen");
    test.core
        .endpoints
        .snapshot(test.store.as_ref())
        .await
        .expect("the cache reads it");
    let view: Value = test
        .core
        .dispatch(conn, "whoami", &params(json!({})))
        .await
        .expect("whoami");
    assert_ne!(view["last_seen"], Value::from(timestamp(1)));
    assert!(
        test.store
            .read("SELECT last_seen FROM endpoints WHERE id = 'sender'", &[])
            .await
            .expect("row")[0]["last_seen"]
            != SqlValue::Int(1)
    );
    test.close().await;
}
