use std::sync::Arc;

use scp_broker::{
    core::Core,
    paths::Paths,
    proto::Limits,
    store::{SqlValue, sqlite::SqliteStore},
};
use serde_json::{Value, json};

async fn fixture() -> (Core, std::path::PathBuf) {
    let dir = std::env::temp_dir().join(format!("scp-sync-{:032x}", rand::random::<u128>()));
    tokio::fs::create_dir(&dir)
        .await
        .expect("temporary directory");
    let paths = Paths::new(dir.clone());
    let mut core = Core::new(
        Arc::new(SqliteStore::open(&paths.database).expect("store")),
        Limits::default(),
        paths,
        dir.join("policy.json"),
    )
    .await
    .expect("core");
    core.federation.machine = Some("laptop".into());
    (core, dir)
}

/// a machine's views: its human, `agents` roots, and a child under each
fn views(agents: usize) -> Value {
    let mut views = vec![
        json!({"address": "local/", "kind": "human", "presence": "online", "last_seen": "2026-01-01T00:00:00.000Z"}),
    ];
    for i in 0..agents {
        let root = format!("agent-{i}");
        let child = format!("child-{i}");
        for (handle, parent, depth) in [(&root, None, 0), (&child, Some(&root), 1)] {
            views.push(json!({
                "address": format!("local/{handle}"), "kind": "agent", "harness": "cli",
                "presence": if i % 3 == 0 { "offline" } else { "online" },
                "last_seen": "2026-01-01T00:00:00.000Z", "labels": {}, "status": null,
                "title": null, "wake": null, "tree": root, "parent_ep": parent, "depth": depth,
                "parent_addr": null, "rules": null, "caps": null, "incarnation": format!("holder.{i}"),
            }));
        }
    }
    Value::Array(views)
}

async fn changes(core: &Core) -> i64 {
    match core
        .store
        .all("SELECT total_changes() AS n", &[])
        .await
        .expect("changes")
        .first()
        .and_then(|row| row.get("n"))
    {
        Some(SqlValue::Int(n)) => *n,
        other => panic!("total_changes gave {other:?}"),
    }
}

/// the endpoint rows the cache read and the rows written while `views` of `machine` were applied
async fn apply(core: &mut Core, machine: &str, views: &Value) -> (u64, i64) {
    let (reads, written) = (core.endpoints.reads(), changes(core).await);
    core.mirror(machine, views, true).await.expect("mirror");
    (
        core.endpoints.reads() - reads,
        changes(core).await - written,
    )
}

#[tokio::test]
async fn a_first_sync_reads_each_mirrored_row_a_bounded_number_of_times() {
    let mut reads = Vec::new();
    for agents in [150, 300] {
        let (mut core, dir) = fixture().await;
        let views = views(agents);
        let rows = views.as_array().map_or(0, Vec::len) as u64;
        let (read, _) = apply(&mut core, "desk", &views).await;
        assert!(read <= 4 * rows, "{read} reads for {rows} mirrored rows");
        let stored = core
            .store
            .all(
                "SELECT COUNT(*) AS n FROM endpoints WHERE substr(remote, 1, 5) = 'desk/'",
                &[],
            )
            .await
            .expect("count");
        assert_eq!(stored[0].get("n"), Some(&SqlValue::Int(rows as i64)));
        reads.push(read);
        let _ = std::fs::remove_dir_all(dir);
    }
    assert!(
        reads[1] * 2 <= reads[0] * 5,
        "twice the rows took {} reads after {}",
        reads[1],
        reads[0]
    );
}

#[tokio::test]
async fn applying_the_same_snapshot_again_reads_and_writes_no_row() {
    let (mut core, dir) = fixture().await;
    let desk = views(100);
    let tower = views(40);
    apply(&mut core, "desk", &desk).await;
    apply(&mut core, "tower", &tower).await;
    core.world().await.expect("world");
    for _ in 0..3 {
        assert_eq!(apply(&mut core, "desk", &desk).await, (0, 0));
        assert_eq!(apply(&mut core, "tower", &tower).await, (0, 0));
    }
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn bridge_delivers_to_local_alias() {
    use scp_broker::bridge::route::Injected;
    use scp_broker::core::{now_ms, timestamp};
    let (mut core, dir) = fixture().await;
    let conn = core.state.connect();
    let hello =
        json!({"protocol":"scp/1","claim":{"handle":"coordinator","harness":"claude-code"}});
    let result = core
        .dispatch(conn, "hello", hello.as_object().expect("params"))
        .await
        .expect("claim");
    let id = result["endpoint"]["id"].as_str().expect("id");
    core.store
        .all(
            "INSERT INTO aliases (handle,endpoint,created_at) VALUES ('tool',?,1)",
            &[SqlValue::Text(id.into())],
        )
        .await
        .expect("alias");
    assert_eq!(
        core.local_target(&json!("laptop/tool"))
            .await
            .expect("local"),
        id
    );
    assert!(core.local_target(&json!("desk/tool")).await.is_err());
    assert!(core.remote_endpoint("desk", "tool").await.is_err());
    assert!(
        core.local_row_at("local/tool")
            .await
            .expect("lookup")
            .is_none()
    );
    let now = now_ms();
    let mut envelope = json!({
        "id":"msg_alias0001","thread":"msg_alias0001","reply_to":null,"kind":"message","to":"laptop/tool",
        "body":{"text":"mail","mime":"text/plain"},"data_class":"public","attachments":[],"hop":0,
        "created_at":timestamp(now),"expires_at":timestamp(now+60_000),
        "from":{"address":"local/desk/worker","user":"local","auth":"account","claims":{}}
    });
    let outcome = core
        .inject_remote(&json!("laptop/tool"), &envelope)
        .await
        .expect("inject");
    assert!(matches!(outcome,Injected::Admitted(endpoint) if endpoint == id));
    assert_eq!(
        core.inbox(id, &Default::default()).await.expect("inbox")["messages"][0]["id"],
        "msg_alias0001"
    );
    let local = core.local_rows(true).await.expect("mirror");
    assert!(local.iter().all(|(_, v)| v["address"] != "local/tool"
        && v.get("wake_note").is_none()
        && v.get("wake_on").is_none()));
    let rules = json!({"in":["tree:children"]});
    core.rules_set(conn, rules.as_object().expect("params"))
        .await
        .expect("rules");
    envelope["id"] = json!("msg_alias0002");
    let outcome = core
        .inject_remote(&json!("laptop/tool"), &envelope)
        .await
        .expect("hidden");
    assert!(matches!(outcome, Injected::Refused(_)));
    drop(core);
    tokio::fs::remove_dir_all(dir).await.expect("cleanup");
}
