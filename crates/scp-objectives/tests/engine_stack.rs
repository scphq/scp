#![cfg(feature = "engine")]
//! The engine runs on a 2 MiB thread, the stack a default tokio worker gives an embedder: the representative calls, on the
//! store the test world uses (PostgreSQL when `SCP_TEST_PG_URL` names one, else SQLite).
mod support;

use scp_objectives::engine::ObjEndpointState;
use serde_json::json;
use support::*;

const STACK: usize = 2 << 20;

async fn representative_calls() {
    let (w, _) = World::seeded().await;
    let h = human();
    let worker = w.agent("ep_w");
    w.ok(
        &h,
        "obj_space_member",
        json!({"space": "scp", "principal": "ep_w", "role": "member"}),
    )
    .await;
    w.state.lock().unwrap().endpoints.insert(
        "ep_w".into(),
        ObjEndpointState {
            presence: "hibernated".into(),
            revivable: true,
            harness: Some("claude-code".into()),
            session: Some("s".into()),
            ..Default::default()
        },
    );
    let project = w
        .ok(
            &h,
            "obj_create",
            json!({"space": "scp", "kind": "project", "title": "p"}),
        )
        .await;
    let item = w
        .ok(
            &h,
            "obj_create",
            json!({"parent": project["id"], "kind": "issue", "title": "i", "agent": "ep_w", "ext_key": "imp:1",
                "external": {"tracker": {"id": "T-1", "url": "https://tracker.example/T-1"}}}),
        )
        .await;
    w.ok(
        &h,
        "obj_update",
        json!({"item": item["id"], "set": {"state": "in_review", "external": {"tracker": {"id": "T-1", "synced_version": "2"}}},
            "if_version": item["version"]}),
    )
    .await;
    w.ok(
        &h,
        "obj_items",
        json!({"space": "scp", "filter": "ext:tracker:T-1 -state:done", "sort": [{"field": "priority", "dir": "asc"}]}),
    )
    .await;
    w.ok(&h, "obj_items", json!({"view": "decisions"})).await;
    w.ok(
        &h,
        "obj_batch",
        json!({"ops": [
            {"method": "obj_put", "params": {"type": "comment", "item": item["id"], "body": "a plain note", "external": {"tracker": {"id": "C-1"}}}},
            {"method": "obj_put", "params": {"type": "comment", "item": item["id"], "body": "@w please look"}},
            {"method": "obj_update", "params": {"item": item["id"], "set": {"state": "todo", "priority": "high"}}},
            {"method": "obj_create", "params": {"parent": project["id"], "kind": "issue", "title": "j"}},
        ]}),
    )
    .await;
    w.ok(&worker, "obj_context", json!({"item": item["id"]}))
        .await;
    w.ok(
        &h,
        "obj_get",
        json!({"item": item["id"], "include": ["children", "comments", "relations", "links", "events"]}),
    )
    .await;
}

#[test]
fn the_representative_calls_run_on_a_2_mib_thread() {
    std::thread::Builder::new()
        .stack_size(STACK)
        .spawn(|| {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap()
                .block_on(Box::pin(representative_calls()));
        })
        .unwrap()
        .join()
        .unwrap();
}
