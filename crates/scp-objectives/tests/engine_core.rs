#![cfg(feature = "engine")]
mod support;

use scp_objectives::engine::Ctx;
use scp_objectives::types::{ObjCaller, ObjCallerKind};
use serde_json::{Value, json};
use support::*;

/// Asserts that `v` holds every field of `pattern`, recursively for objects, like `toMatchObject`.
#[track_caller]
fn assert_match(v: &Value, pattern: Value) {
    fn walk(v: &Value, p: &Value, path: &str) {
        match p {
            Value::Object(m) => {
                for (k, pv) in m {
                    walk(v.get(k).unwrap_or(&Value::Null), pv, &format!("{path}.{k}"));
                }
            }
            _ => assert_eq!(v, p, "at {path} in {v}"),
        }
    }
    walk(v, &pattern, "");
}

fn bob() -> ObjCaller {
    ObjCaller {
        principal: "ep_bob".into(),
        kind: ObjCallerKind::Human,
        steward: false,
        read_only: false,
    }
}

async fn message(w: &World, caller: &ObjCaller, method: &str, params: Value) -> String {
    match w.call(caller, method, params).await {
        Ok(v) => panic!("{method} succeeded: {v}"),
        Err(e) => format!("{} {}", e.code.as_str(), e.message),
    }
}

#[tokio::test]
async fn spaces_get_keys_and_items_get_short_ids_and_addresses() {
    let (w, space) = World::seeded().await;
    let h = human();
    assert_match(
        &space,
        json!({"address": "local/scp", "key": "SCP", "role": "admin", "access": "private"}),
    );
    let p = w
        .ok(
            &h,
            "obj_create",
            json!({"space": "local/scp", "kind": "project", "title": "Objectives core"}),
        )
        .await;
    let i = w
        .ok(
            &h,
            "obj_create",
            json!({"parent": p["short_id"], "kind": "issue", "title": "Write the contract"}),
        )
        .await;
    assert_match(
        &p,
        json!({"short_id": "SCP-1", "address": "local/scp/SCP-1", "slug": "objectives-core", "owner": "ep_human"}),
    );
    assert_match(
        &i,
        json!({"short_id": "SCP-2", "project": p["id"], "parent": p["id"], "state": "backlog", "state_category": "backlog"}),
    );
    assert_eq!(
        w.ok(&h, "obj_get", json!({"item": "local/scp/objectives-core"}))
            .await["id"],
        p["id"]
    );
    assert_eq!(
        w.ok(&h, "obj_get", json!({"item": "SCP-2"})).await["id"],
        i["id"]
    );
    assert_eq!(
        w.ok(&h, "obj_get", json!({"item": "local/scp/SCP-2"}))
            .await["id"],
        i["id"]
    );
    assert_eq!(
        w.code(
            &h,
            "obj_space_create",
            json!({"slug": "scp", "key": "OTHER"})
        )
        .await,
        "invalid_params"
    );
    assert_eq!(
        w.code(
            &h,
            "obj_space_create",
            json!({"slug": "inbox", "key": "INB"})
        )
        .await,
        "invalid_params"
    );
}

#[tokio::test]
async fn a_private_space_is_not_found_to_an_agent_that_is_not_a_member_and_tree_membership_reaches_its_workers()
 {
    let (w, _) = World::seeded().await;
    let h = human();
    let lead = w.agent("ep_lead");
    let worker = w.agent("ep_worker");
    w.set_parent("ep_worker", "ep_lead");
    w.ok(
        &h,
        "obj_create",
        json!({"space": "scp", "kind": "issue", "title": "secret"}),
    )
    .await;
    assert_eq!(
        w.code(&lead, "obj_get", json!({"item": "SCP-1"})).await,
        "not_found"
    );
    assert_eq!(
        w.code(&lead, "obj_get", json!({"item": "SCP-99"})).await,
        "not_found"
    );
    w.ok(
        &h,
        "obj_space_member",
        json!({"space": "scp", "principal": "ep_lead", "role": "member", "tree": true}),
    )
    .await;
    assert_eq!(
        w.ok(&worker, "obj_get", json!({"item": "SCP-1"})).await["title"],
        "secret"
    );
    let spaces = w.ok(&worker, "obj_spaces", json!({})).await;
    let slugs: Vec<&str> = spaces["spaces"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["slug"].as_str().unwrap())
        .collect();
    assert_eq!(slugs, ["scp"]);
}

#[tokio::test]
async fn an_agent_creates_a_project_only_under_one_even_when_agents_edit_all() {
    let (w, _) = World::seeded().await;
    let h = human();
    let other = w.agent("ep_other");
    w.ok(
        &h,
        "obj_space_member",
        json!({"space": "scp", "principal": "ep_other", "role": "member"}),
    )
    .await;
    w.ok(
        &h,
        "obj_space_update",
        json!({"space": "scp", "set": {"settings": {"agents_edit": "all"}}}),
    )
    .await;
    assert_eq!(
        w.code(
            &other,
            "obj_create",
            json!({"space": "scp", "kind": "project", "title": "Top level"}),
        )
        .await,
        "scope_refused"
    );
    let p = w
        .ok(
            &h,
            "obj_create",
            json!({"space": "scp", "kind": "project", "title": "lane"}),
        )
        .await;
    let sub = w
        .ok(
            &other,
            "obj_create",
            json!({"parent": p["id"], "kind": "project", "title": "sub"}),
        )
        .await;
    assert_eq!(sub["parent"], p["id"]);
    w.ok(
        &other,
        "obj_create",
        json!({"space": "scp", "kind": "initiative", "title": "goal"}),
    )
    .await;
}

#[tokio::test]
async fn an_agent_edits_only_items_its_tree_works_on_or_that_it_created_and_never_sets_an_owner() {
    let (w, _) = World::seeded().await;
    let h = human();
    let lead = w.agent("ep_lead");
    let worker = w.agent("ep_worker");
    let other = w.agent("ep_other");
    w.set_parent("ep_worker", "ep_lead");
    for a in ["ep_lead", "ep_other"] {
        w.ok(
            &h,
            "obj_space_member",
            json!({"space": "scp", "principal": a, "role": "member", "tree": true}),
        )
        .await;
    }
    let p = w
        .ok(
            &h,
            "obj_create",
            json!({"space": "scp", "kind": "project", "title": "lane", "agent": "ep_lead"}),
        )
        .await;
    let i = w
        .ok(
            &h,
            "obj_create",
            json!({"parent": p["id"], "kind": "issue", "title": "task"}),
        )
        .await;
    assert_eq!(
        w.ok(
            &worker,
            "obj_update",
            json!({"item": i["id"], "set": {"state": "in_progress"}})
        )
        .await["state"],
        "in_progress"
    );
    assert_eq!(
        w.code(
            &other,
            "obj_update",
            json!({"item": i["id"], "set": {"state": "done"}})
        )
        .await,
        "scope_refused"
    );
    assert_eq!(
        message(
            &w,
            &other,
            "obj_update",
            json!({"item": i["id"], "set": {"state": "done"}})
        )
        .await,
        "scope_refused SCP-2 is not yours to change: an agent edits items it or its tree works on, or that it created"
    );
    assert_eq!(
        w.code(
            &worker,
            "obj_update",
            json!({"item": i["id"], "set": {"owner": "ep_bob"}})
        )
        .await,
        "scope_refused"
    );
    let mine = w
        .ok(
            &other,
            "obj_create",
            json!({"space": "scp", "kind": "issue", "title": "own"}),
        )
        .await;
    assert_eq!(mine["owner"], Value::Null);
    assert_eq!(
        w.ok(
            &other,
            "obj_update",
            json!({"item": mine["id"], "set": {"priority": "high"}})
        )
        .await["priority"],
        2
    );
    assert_eq!(
        message(
            &w,
            &other,
            "obj_create",
            json!({"space": "scp", "kind": "project", "title": "nope"})
        )
        .await,
        "scope_refused an agent creates a project only under a project it works on"
    );
    assert_eq!(
        w.ok(&other, "obj_claim", json!({"item": mine["id"]})).await["agent"],
        "ep_other"
    );
    assert_eq!(
        message(&w, &lead, "obj_claim", json!({"item": mine["id"]})).await,
        "scope_refused SCP-3 is claimed by local/other"
    );
}

#[tokio::test]
async fn rollups_follow_state_estimate_moves_and_archives_along_the_ancestor_chain() {
    let (w, _) = World::seeded().await;
    let h = human();
    let top = w
        .ok(
            &h,
            "obj_create",
            json!({"space": "scp", "kind": "project", "title": "top"}),
        )
        .await;
    let sub = w
        .ok(
            &h,
            "obj_create",
            json!({"parent": top["id"], "kind": "project", "title": "sub"}),
        )
        .await;
    let a = w
        .ok(
            &h,
            "obj_create",
            json!({"parent": sub["id"], "kind": "issue", "title": "a", "estimate": 3}),
        )
        .await;
    let b = w
        .ok(
            &h,
            "obj_create",
            json!({"parent": sub["id"], "kind": "issue", "title": "b"}),
        )
        .await;
    w.ok(
        &h,
        "obj_create",
        json!({"parent": b["id"], "kind": "issue", "title": "b.1", "state": "canceled"}),
    )
    .await;
    w.ok(
        &h,
        "obj_update",
        json!({"item": a["id"], "set": {"state": "done"}}),
    )
    .await;
    let rollup = async || w.ok(&h, "obj_get", json!({"item": top["id"]})).await["rollup"].clone();
    assert_match(
        &rollup().await,
        json!({"issues": 3, "completed": 1, "canceled": 1, "points": 5, "points_completed": 3, "progress": 0.75}),
    );
    w.ok(
        &h,
        "obj_update",
        json!({"item": b["id"], "set": {"parent": null}}),
    )
    .await;
    assert_match(
        &rollup().await,
        json!({"issues": 1, "points": 3, "progress": 1}),
    );
    assert_match(
        &w.ok(&h, "obj_get", json!({"item": b["id"]})).await["rollup"],
        json!({"issues": 1, "canceled": 1}),
    );
    w.ok(
        &h,
        "obj_update",
        json!({"item": b["id"], "set": {"parent": top["id"]}}),
    )
    .await;
    assert_match(&rollup().await, json!({"issues": 3, "points": 5}));
    w.ok(
        &h,
        "obj_update",
        json!({"item": a["id"], "set": {"archived": true}}),
    )
    .await;
    assert_match(&rollup().await, json!({"issues": 2, "completed": 0}));
    assert_eq!(
        message(
            &w,
            &h,
            "obj_update",
            json!({"item": top["id"], "set": {"parent": sub["id"]}})
        )
        .await,
        "invalid_params an item cannot move under itself or its descendants"
    );
}

#[tokio::test]
async fn release_hands_open_items_to_the_spawn_parent_and_keeps_the_owner() {
    let (w, _) = World::seeded().await;
    let h = human();
    w.agent("ep_lead");
    w.agent("ep_worker");
    w.set_parent("ep_worker", "ep_lead");
    w.ok(
        &h,
        "obj_space_member",
        json!({"space": "scp", "principal": "ep_lead", "role": "member", "tree": true}),
    )
    .await;
    let i = w
        .ok(
            &h,
            "obj_create",
            json!({"space": "scp", "kind": "issue", "title": "w", "agent": "ep_worker"}),
        )
        .await;
    assert_eq!(w.obj.release("ep_worker", Some("parent")).await.unwrap(), 1);
    assert_match(
        &w.ok(&h, "obj_get", json!({"item": i["id"]})).await,
        json!({"agent": "ep_lead", "owner": "ep_human", "last_agent": "ep_worker"}),
    );
}

#[tokio::test]
async fn a_release_call_hands_to_a_named_agent_or_to_none_and_counts_what_moved() {
    let (w, _) = World::seeded().await;
    let h = human();
    let worker = w.agent("ep_w");
    w.agent("ep_lead");
    for a in ["ep_w", "ep_lead"] {
        w.ok(
            &h,
            "obj_space_member",
            json!({"space": "scp", "principal": a, "role": "member"}),
        )
        .await;
    }
    let i = w
        .ok(
            &h,
            "obj_create",
            json!({"space": "scp", "kind": "issue", "title": "x", "agent": "ep_w"}),
        )
        .await;
    w.ok(
        &h,
        "obj_create",
        json!({"space": "scp", "kind": "issue", "title": "done", "agent": "ep_w", "state": "done"}),
    )
    .await;
    assert_eq!(
        message(
            &w,
            &w.agent("ep_lead"),
            "obj_release",
            json!({"agent": "ep_w"})
        )
        .await,
        "scope_refused only the agent itself, an agent above it or the human releases its items"
    );
    assert_eq!(
        w.ok(
            &worker,
            "obj_release",
            json!({"agent": "me", "to": "ep_lead"})
        )
        .await,
        json!({"moved": 1})
    );
    assert_eq!(
        w.ok(&h, "obj_get", json!({"item": i["id"]})).await["agent"],
        "ep_lead"
    );
    assert_eq!(
        w.ok(&h, "obj_release", json!({"agent": "ep_lead", "to": "none"}))
            .await,
        json!({"moved": 1})
    );
    assert_match(
        &w.ok(&h, "obj_get", json!({"item": i["id"]})).await,
        json!({"agent": null, "last_agent": "ep_lead"}),
    );
    assert_eq!(w.obj.release("ep_lead", None).await.unwrap(), 0);
}

#[tokio::test]
async fn a_removed_member_hears_nothing_more_of_the_space_and_loses_its_subscriptions() {
    let (w, _) = World::seeded().await;
    let h = human();
    w.agent("ep_a");
    w.ok(
        &h,
        "obj_space_member",
        json!({"space": "scp", "principal": "ep_a", "role": "member"}),
    )
    .await;
    let i = w
        .ok(
            &h,
            "obj_create",
            json!({"space": "scp", "kind": "issue", "title": "x", "agent": "ep_a"}),
        )
        .await;
    w.ok(
        &h,
        "obj_space_member",
        json!({"space": "scp", "principal": "ep_a", "remove": true}),
    )
    .await;
    w.state.lock().unwrap().delivered.clear();
    w.ok(
        &h,
        "obj_put",
        json!({"type": "comment", "item": i["id"], "body": "secret plans"}),
    )
    .await;
    assert!(w.state.lock().unwrap().delivered.is_empty());
    assert_eq!(
        w.ok(&w.agent("ep_a"), "obj_inbox", json!({})).await["notifications"],
        json!([])
    );
    assert_eq!(
        message(
            &w,
            &h,
            "obj_space_member",
            json!({"space": "scp", "principal": "ep_a", "remove": true})
        )
        .await,
        "not_found local/a is not a member of local/scp"
    );
}

#[tokio::test]
async fn an_agent_admin_still_never_configures_the_space_or_sets_an_owner() {
    let (w, _) = World::seeded().await;
    let h = human();
    let a = w.agent("ep_a");
    w.ok(
        &h,
        "obj_space_member",
        json!({"space": "scp", "principal": "ep_a", "role": "admin"}),
    )
    .await;
    assert_eq!(
        message(
            &w,
            &a,
            "obj_space_update",
            json!({"space": "scp", "set": {"access": "org_write"}})
        )
        .await,
        "scope_refused an agent never may change a space: that is for the space's human admins"
    );
    assert_eq!(
        w.code(
            &a,
            "obj_space_member",
            json!({"space": "scp", "principal": "ep_bob", "role": "admin"})
        )
        .await,
        "scope_refused"
    );
    let i = w
        .ok(
            &a,
            "obj_create",
            json!({"space": "scp", "kind": "issue", "title": "x"}),
        )
        .await;
    assert_eq!(
        message(
            &w,
            &a,
            "obj_update",
            json!({"item": i["id"], "set": {"owner": "ep_human"}})
        )
        .await,
        "scope_refused an agent never sets an owner: owners are humans"
    );
    assert_eq!(
        w.code(
            &a,
            "obj_put",
            json!({"type": "label", "space": "scp", "name": "l"})
        )
        .await,
        "scope_refused"
    );
}

#[tokio::test]
async fn a_guest_files_to_triage_and_sets_no_state_owner_or_agent() {
    let (w, _) = World::seeded().await;
    let h = human();
    w.agent("ep_g");
    w.ok(
        &h,
        "obj_space_member",
        json!({"space": "scp", "principal": "ep_bob", "role": "guest"}),
    )
    .await;
    assert_eq!(
        w.ok(
            &bob(),
            "obj_create",
            json!({"space": "scp", "kind": "issue", "title": "report"})
        )
        .await["state"],
        "triage"
    );
    assert_eq!(
        message(
            &w,
            &bob(),
            "obj_create",
            json!({"space": "scp", "kind": "issue", "title": "x", "state": "done"})
        )
        .await,
        "scope_refused a guest files an issue to triage, without state"
    );
    assert_eq!(
        w.code(
            &bob(),
            "obj_create",
            json!({"space": "scp", "kind": "issue", "title": "x", "owner": "ep_human"})
        )
        .await,
        "scope_refused"
    );
    assert_eq!(
        message(
            &w,
            &bob(),
            "obj_create",
            json!({"space": "scp", "kind": "project", "title": "x"})
        )
        .await,
        "scope_refused a guest only files issues"
    );
}

#[tokio::test]
async fn a_move_that_also_changes_state_and_estimate_keeps_both_rollups_right() {
    let (w, _) = World::seeded().await;
    let h = human();
    let p1 = w
        .ok(
            &h,
            "obj_create",
            json!({"space": "scp", "kind": "project", "title": "p1"}),
        )
        .await;
    let p2 = w
        .ok(
            &h,
            "obj_create",
            json!({"space": "scp", "kind": "project", "title": "p2"}),
        )
        .await;
    let i = w
        .ok(
            &h,
            "obj_create",
            json!({"parent": p1["id"], "kind": "issue", "title": "i"}),
        )
        .await;
    let moved = w
        .ok(
            &h,
            "obj_update",
            json!({"item": i["id"], "set": {"parent": p2["id"], "estimate": 5, "state": "done"}}),
        )
        .await;
    assert_match(&moved, json!({"parent": p2["id"], "project": p2["id"]}));
    assert_match(
        &w.ok(&h, "obj_get", json!({"item": p1["id"]})).await["rollup"],
        json!({"issues": 0, "points": 0}),
    );
    assert_match(
        &w.ok(&h, "obj_get", json!({"item": p2["id"]})).await["rollup"],
        json!({"issues": 1, "points": 5, "points_completed": 5}),
    );
}

#[tokio::test]
async fn a_moved_project_beside_a_namesake_gets_a_free_slug() {
    let (w, _) = World::seeded().await;
    let h = human();
    let a = w
        .ok(
            &h,
            "obj_create",
            json!({"space": "scp", "kind": "project", "title": "a"}),
        )
        .await;
    w.ok(
        &h,
        "obj_create",
        json!({"space": "scp", "kind": "project", "title": "core"}),
    )
    .await;
    let inner = w
        .ok(
            &h,
            "obj_create",
            json!({"parent": a["id"], "kind": "project", "title": "core"}),
        )
        .await;
    assert_eq!(
        w.ok(
            &h,
            "obj_update",
            json!({"item": inner["id"], "set": {"parent": null}})
        )
        .await["slug"],
        "core-2"
    );
    assert_eq!(
        w.ok(&h, "obj_get", json!({"item": "local/scp/core-2"}))
            .await["id"],
        inner["id"]
    );
    assert_eq!(
        w.ok(&h, "obj_get", json!({"item": "local/scp/a"})).await["id"],
        a["id"]
    );
}

#[tokio::test]
async fn project_slugs_come_from_the_title_and_an_explicit_slug_must_be_valid_and_free() {
    let (w, _) = World::seeded().await;
    let h = human();
    let accented = w
        .ok(
            &h,
            "obj_create",
            json!({"space": "scp", "kind": "project", "title": "Café  Über -- Plan!"}),
        )
        .await;
    assert_eq!(accented["slug"], "cafe-u-ber-plan");
    let symbols = w
        .ok(
            &h,
            "obj_create",
            json!({"space": "scp", "kind": "project", "title": "!!!"}),
        )
        .await;
    assert_eq!(symbols["slug"], "project");
    assert_eq!(
        message(
            &w,
            &h,
            "obj_create",
            json!({"space": "scp", "kind": "project", "title": "x", "slug": "Bad Slug"})
        )
        .await,
        "invalid_params a project slug is lowercase letters, digits and '-', at most 48"
    );
    assert_eq!(
        message(
            &w,
            &h,
            "obj_create",
            json!({"space": "scp", "kind": "project", "title": "x", "slug": "project"})
        )
        .await,
        "invalid_params slug project is taken among its siblings"
    );
    let long = "a".repeat(60);
    let first = w
        .ok(
            &h,
            "obj_create",
            json!({"space": "scp", "kind": "project", "title": long}),
        )
        .await;
    assert_eq!(first["slug"], "a".repeat(48));
    let second = w
        .ok(
            &h,
            "obj_create",
            json!({"space": "scp", "kind": "project", "title": long}),
        )
        .await;
    assert_eq!(second["slug"], format!("{}-2", "a".repeat(44)));
}

#[tokio::test]
async fn release_hands_only_to_an_agent_and_authority_by_an_admin_grant_counts_like_ancestry() {
    let (w, _) = World::seeded().await;
    let h = human();
    let boss = w.agent("ep_boss");
    w.agent("ep_w");
    for a in ["ep_boss", "ep_w"] {
        w.ok(
            &h,
            "obj_space_member",
            json!({"space": "scp", "principal": a, "role": "member"}),
        )
        .await;
    }
    let i = w
        .ok(
            &h,
            "obj_create",
            json!({"space": "scp", "kind": "issue", "title": "x", "agent": "ep_w"}),
        )
        .await;
    assert_eq!(
        message(
            &w,
            &h,
            "obj_release",
            json!({"agent": "ep_w", "to": "ep_human"})
        )
        .await,
        "invalid_params items are handed to an agent"
    );
    assert_eq!(
        w.code(
            &boss,
            "obj_update",
            json!({"item": i["id"], "set": {"priority": 1}})
        )
        .await,
        "scope_refused"
    );
    w.state.lock().unwrap().admins.insert("ep_boss>ep_w".into());
    assert_eq!(
        w.ok(
            &boss,
            "obj_update",
            json!({"item": i["id"], "set": {"priority": 1}})
        )
        .await["priority"],
        1
    );
}

#[tokio::test]
async fn the_steward_may_be_named_owner_in_a_private_space_it_never_joined() {
    let (w, _) = World::seeded().await;
    let h = human();
    let i = w
        .ok(
            &h,
            "obj_create",
            json!({"space": "scp", "kind": "issue", "title": "x", "owner": null}),
        )
        .await;
    assert_eq!(i["owner"], Value::Null);
    assert_eq!(
        w.ok(
            &h,
            "obj_update",
            json!({"item": i["id"], "set": {"owner": "me"}})
        )
        .await["owner"],
        "ep_human"
    );
    assert_eq!(
        message(
            &w,
            &h,
            "obj_update",
            json!({"item": i["id"], "set": {"owner": "ep_bob"}})
        )
        .await,
        "invalid_params bob is not a member of local/scp"
    );
}

#[tokio::test]
async fn a_space_reads_its_pull_requests_from_gh_only_when_its_pr_source_says_so() {
    let (w, _) = World::seeded().await;
    let h = human();
    let pr = async || {
        w.ok(&h, "obj_spaces", json!({"space": "scp"})).await["spaces"][0]["settings"]["pr_source"]
            .clone()
    };
    assert_eq!(pr().await, Value::Null);
    w.ok(
        &h,
        "obj_space_update",
        json!({"space": "scp", "set": {"settings": {"pr_source": "gh"}}}),
    )
    .await;
    assert_eq!(pr().await, "gh");
    w.ok(
        &h,
        "obj_space_update",
        json!({"space": "scp", "set": {"settings": {"pr_source": null}}}),
    )
    .await;
    assert_eq!(pr().await, Value::Null);
    assert_eq!(
        message(
            &w,
            &h,
            "obj_space_update",
            json!({"space": "scp", "set": {"settings": {"pr_source": "gitlab"}}})
        )
        .await,
        "invalid_params pr_source is gh or none"
    );
}

#[tokio::test]
async fn a_version_conflict_names_the_version_and_a_credential_is_refused() {
    let (w, _) = World::seeded().await;
    let h = human();
    let a = w
        .ok(
            &h,
            "obj_create",
            json!({"space": "scp", "kind": "issue", "title": "a"}),
        )
        .await;
    let e = w
        .call(
            &h,
            "obj_update",
            json!({"item": a["id"], "if_version": 7, "set": {"title": "b"}}),
        )
        .await
        .unwrap_err();
    assert_eq!(e.code.as_str(), "conflict");
    assert_eq!(e.message, "SCP-1 changed: it is at version 1");
    assert_eq!(e.detail.unwrap()["version"], 1);
    let b = w
        .ok(
            &h,
            "obj_update",
            json!({"item": a["id"], "if_version": 1, "set": {"title": "b"}}),
        )
        .await;
    assert_match(&b, json!({"title": "b", "version": 2}));
    assert_eq!(
        message(
            &w,
            &h,
            "obj_create",
            json!({"space": "scp", "kind": "issue", "title": "key scp_t_secret"})
        )
        .await,
        "secret_refused that text holds a credential: remove it, then try again"
    );
    assert_eq!(
        w.code(
            &h,
            "obj_update",
            json!({"item": a["id"], "set": {"body": "scp_t_secret"}})
        )
        .await,
        "secret_refused"
    );
}

#[tokio::test]
async fn a_no_op_update_changes_nothing_and_writes_no_event() {
    let (w, _) = World::seeded().await;
    let h = human();
    let a = w
        .ok(
            &h,
            "obj_create",
            json!({"space": "scp", "kind": "issue", "title": "a", "priority": 2}),
        )
        .await;
    let seq = w.ok(&h, "obj_spaces", json!({"space": "scp"})).await["spaces"][0]["seq"].clone();
    let same = w
        .ok(
            &h,
            "obj_update",
            json!({"item": a["id"], "set": {"title": "a", "priority": "high"}}),
        )
        .await;
    assert_eq!(same["version"], 1);
    assert_eq!(
        w.ok(&h, "obj_spaces", json!({"space": "scp"})).await["spaces"][0]["seq"],
        seq
    );
}

#[tokio::test]
async fn claims_take_free_items_steal_only_with_edit_rights_and_release_only_ones_own() {
    let (w, _) = World::seeded().await;
    let h = human();
    let lead = w.agent("ep_lead");
    let worker = w.agent("ep_w");
    w.set_parent("ep_w", "ep_lead");
    w.ok(
        &h,
        "obj_space_member",
        json!({"space": "scp", "principal": "ep_lead", "role": "member", "tree": true}),
    )
    .await;
    let i = w
        .ok(
            &h,
            "obj_create",
            json!({"space": "scp", "kind": "issue", "title": "x"}),
        )
        .await;
    assert_eq!(
        message(&w, &h, "obj_claim", json!({"item": i["id"]})).await,
        "invalid_params only an agent claims: a human sets the agent field"
    );
    assert_eq!(
        w.ok(&worker, "obj_claim", json!({"item": i["id"]})).await["agent"],
        "ep_w"
    );
    assert_eq!(
        w.ok(&worker, "obj_claim", json!({"item": i["id"]})).await["version"],
        2
    );
    assert_eq!(
        w.ok(&lead, "obj_claim", json!({"item": i["id"], "steal": true}))
            .await["agent"],
        "ep_lead"
    );
    assert_eq!(
        message(
            &w,
            &worker,
            "obj_claim",
            json!({"item": i["id"], "release": true})
        )
        .await,
        "invalid_params SCP-1 is not claimed by you"
    );
    let released = w
        .ok(
            &lead,
            "obj_claim",
            json!({"item": i["id"], "release": true}),
        )
        .await;
    assert_match(&released, json!({"agent": null, "last_agent": "ep_lead"}));
}

#[tokio::test]
async fn ranks_place_an_item_before_or_after_another() {
    let (w, _) = World::seeded().await;
    let h = human();
    let mut made = Vec::new();
    for t in ["a", "b", "c"] {
        made.push(
            w.ok(
                &h,
                "obj_create",
                json!({"space": "scp", "kind": "issue", "title": t}),
            )
            .await,
        );
    }
    let rank = |v: &Value| v["rank"].as_str().unwrap().to_owned();
    assert!(rank(&made[0]) < rank(&made[1]) && rank(&made[1]) < rank(&made[2]));
    let c = w
        .ok(
            &h,
            "obj_update",
            json!({"item": made[2]["id"], "set": {"rank": {"before": made[0]["id"]}}}),
        )
        .await;
    assert!(rank(&c) < rank(&made[0]));
    let a = w
        .ok(
            &h,
            "obj_update",
            json!({"item": made[0]["id"], "set": {"rank": {"after": made[1]["id"]}}}),
        )
        .await;
    assert!(rank(&a) > rank(&made[1]));
    assert_eq!(
        message(
            &w,
            &h,
            "obj_update",
            json!({"item": made[0]["id"], "set": {"rank": {}}})
        )
        .await,
        "invalid_params rank names before or after"
    );
}

#[tokio::test]
async fn fields_are_checked_per_kind_and_ext_keys_and_created_at_follow_their_rules() {
    let (w, _) = World::seeded().await;
    let h = human();
    let p = w
        .ok(
            &h,
            "obj_create",
            json!({"space": "scp", "kind": "project", "title": "p", "start_on": "2026-12-01", "target_on": null}),
        )
        .await;
    assert_match(
        &p,
        json!({"status": "planned", "state_category": "unstarted", "start_on": "2026-12-01", "members": []}),
    );
    assert_eq!(
        message(
            &w,
            &h,
            "obj_update",
            json!({"item": p["id"], "set": {"estimate": 3}})
        )
        .await,
        "invalid_params estimate is not a field of a project"
    );
    assert_eq!(
        message(
            &w,
            &h,
            "obj_update",
            json!({"item": p["id"], "set": {"status": "nope"}})
        )
        .await,
        "invalid_params status is backlog, planned, in_progress, paused, completed, canceled"
    );
    assert_eq!(
        message(
            &w,
            &h,
            "obj_update",
            json!({"item": p["id"], "set": {"start_on": "2026-13-01"}})
        )
        .await,
        "invalid_params start_on is YYYY-MM-DD or null"
    );
    assert_eq!(
        message(
            &w,
            &h,
            "obj_update",
            json!({"item": p["id"], "set": {"color": "red"}})
        )
        .await,
        "invalid_params cannot set color"
    );
    let started = w
        .ok(
            &h,
            "obj_update",
            json!({"item": p["id"], "set": {"status": "in_progress"}}),
        )
        .await;
    assert!(started["started_at"].is_string());
    let i = w
        .ok(
            &h,
            "obj_create",
            json!({"space": "scp", "kind": "issue", "title": "i", "ext_key": "gh:1", "created_at": "2026-12-01T10:00:00Z"}),
        )
        .await;
    assert_eq!(i["created_at"], "2026-12-01T10:00:00.000Z");
    assert_eq!(
        message(
            &w,
            &h,
            "obj_create",
            json!({"space": "scp", "kind": "issue", "title": "j", "ext_key": "gh:1"})
        )
        .await,
        "invalid_params ext_key gh:1 is taken by SCP-2"
    );
    assert_eq!(
        message(
            &w,
            &h,
            "obj_create",
            json!({"space": "scp", "kind": "issue", "title": "j", "created_at": "2026-12-01T10:00:00Z"})
        )
        .await,
        "invalid_params only a space admin sets created_at, and only with an ext_key"
    );
    assert_eq!(
        message(
            &w,
            &h,
            "obj_create",
            json!({"space": "scp", "kind": "issue", "title": "j", "ext_key": "gh:2", "created_at": "2099-01-01T00:00:00Z"})
        )
        .await,
        "invalid_params created_at is an RFC 3339 timestamp with an offset, no later than now"
    );
    assert_eq!(
        message(
            &w,
            &h,
            "obj_create",
            json!({"space": "scp", "kind": "issue", "title": "j", "ext_key": "-bad"})
        )
        .await,
        "invalid_params ext_key is up to 128 of letters, digits and ._:/#-, or null"
    );
    assert_eq!(
        message(
            &w,
            &h,
            "obj_create",
            json!({"space": "scp", "kind": "issue", "title": "j", "labels": ["nope"]})
        )
        .await,
        "invalid_params nope is no label of local/scp"
    );
    assert_eq!(
        message(
            &w,
            &h,
            "obj_create",
            json!({"parent": p["id"], "kind": "initiative", "title": "j"})
        )
        .await,
        "invalid_params an initiative has no parent: link projects to it instead"
    );
    assert_eq!(
        message(
            &w,
            &h,
            "obj_create",
            json!({"parent": i["id"], "kind": "project", "title": "j"})
        )
        .await,
        "invalid_params a project's parent is a project"
    );
    assert_eq!(
        message(
            &w,
            &h,
            "obj_create",
            json!({"space": "scp", "kind": "issue", "title": "j", "state": "nope"})
        )
        .await,
        "invalid_params nope is no state of local/scp"
    );
}

#[tokio::test]
async fn a_grant_maps_its_objective_onto_the_endpoint_or_answers_null() {
    let (w, _) = World::seeded().await;
    let h = human();
    w.agent("ep_new");
    w.ok(
        &h,
        "obj_space_member",
        json!({"space": "scp", "principal": "ep_new", "role": "member"}),
    )
    .await;
    let p = w
        .ok(
            &h,
            "obj_create",
            json!({"space": "scp", "kind": "project", "title": "p"}),
        )
        .await;
    let handed = w
        .ok(
            &Ctx::system().caller,
            "obj_grant_map",
            json!({"granter": "ep_human", "endpoint": "ep_new", "objective": {"item": p["id"]}}),
        )
        .await;
    assert_eq!(
        handed,
        json!({"item": p["id"], "short_id": "SCP-1", "address": "local/scp/SCP-1"})
    );
    let child = w
        .ok(
            &Ctx::system().caller,
            "obj_grant_map",
            json!({"granter": "ep_human", "endpoint": "ep_new", "title": "a worker", "objective": {"item": p["id"], "kind": "issue", "brief": "do it"}}),
        )
        .await;
    assert_eq!(child["short_id"], "SCP-2");
    assert_match(
        &w.ok(&h, "obj_get", json!({"item": "SCP-2"})).await,
        json!({"title": "a worker", "body": "do it", "agent": "ep_new", "parent": p["id"]}),
    );
    assert!(
        w.obj
            .objective_open(child["item"].as_str().unwrap(), "ep_new")
            .await
            .unwrap()
    );
    assert_eq!(
        w.ok(
            &Ctx::system().caller,
            "obj_grant_map",
            json!({"granter": "ep_human", "endpoint": "ep_new", "objective": {"item": "SCP-77"}})
        )
        .await,
        Value::Null
    );
    assert_eq!(
        w.ok(
            &Ctx::system().caller,
            "obj_grant_map",
            json!({"granter": "ep_human", "endpoint": "ep_new", "objective": {"item": p["id"], "kind": "initiative"}})
        )
        .await,
        Value::Null
    );
    assert!(w.obj.has_ref("SCP-2").await.unwrap());
    assert!(w.obj.has_key("SCP").await.unwrap());
}

#[tokio::test]
async fn a_kind_only_grant_maps_under_the_granter_item_only_while_the_granter_holds_it_open() {
    let (w, _) = World::seeded().await;
    let h = human();
    for id in ["ep_lead", "ep_new", "ep_other"] {
        w.agent(id);
        w.ok(
            &h,
            "obj_space_member",
            json!({"space": "scp", "principal": id, "role": "member"}),
        )
        .await;
    }
    w.set_parent("ep_new", "ep_lead");
    let p = w
        .ok(
            &h,
            "obj_create",
            json!({"space": "scp", "kind": "project", "title": "p", "agent": "ep_lead"}),
        )
        .await;
    let map = json!({"granter": "ep_lead", "endpoint": "ep_new", "objective": {"kind": "issue"}, "granter_item": p["id"]});
    let child = w
        .ok(&Ctx::system().caller, "obj_grant_map", map.clone())
        .await;
    assert_match(
        &w.ok(&h, "obj_get", json!({"item": child["item"]})).await,
        json!({"agent": "ep_new", "parent": p["id"]}),
    );
    w.ok(
        &h,
        "obj_update",
        json!({"item": p["id"], "set": {"agent": "ep_other"}}),
    )
    .await;
    assert_eq!(
        w.ok(&Ctx::system().caller, "obj_grant_map", map).await,
        Value::Null
    );
}

async fn set_stored_settings(w: &World, stored: &str) {
    w.obj
        .sql()
        .all(
            "UPDATE obj_spaces SET settings = ? WHERE slug = 'scp'",
            &[stored.into()],
        )
        .await
        .unwrap();
}

async fn stored_settings(w: &World) -> String {
    w.obj
        .sql()
        .all("SELECT settings FROM obj_spaces WHERE slug = 'scp'", &[])
        .await
        .unwrap()[0]
        .str("settings")
        .unwrap()
}

#[tokio::test]
async fn space_settings_preserve_unknown_stored_values_on_update() {
    let (w, space) = World::seeded().await;
    let h = human();
    let stored = r#"{
        "review": {"reviewer":"human", "mode":"required"},
        "fleet": false,
        "future_flag": 3,
        "notify_ancestors": true,
        "future_list": [null,true,9007199254740993,1.20e+2],
        "future_null": null
    }"#;
    set_stored_settings(&w, stored).await;

    let patch = json!({"notify_ancestors": false});
    let updated = w
        .ok(
            &h,
            "obj_space_update",
            json!({"space": "scp", "set": {"settings": patch}}),
        )
        .await;
    let text = stored_settings(&w).await;
    assert_eq!(
        text,
        concat!(
            r#"{"agents_edit":"own","notify_ancestors":false,"update_stale_days":14,"#,
            r#""default_state":"backlog","triage_state":"triage","repo":null,"fleet":false,"#,
            r#""chat_retention_days":30,"pr_source":null,"mirrors":{},"#,
            r#""review":{"reviewer":"human", "mode":"required"},"future_flag":3,"#,
            r#""future_list":[null,true,9007199254740993,1.20e+2],"future_null":null}"#,
        )
    );
    let mut saved: Value = serde_json::from_str(&text).unwrap();
    let original: Value = serde_json::from_str(stored).unwrap();
    for key in ["review", "future_flag", "future_list", "future_null"] {
        assert_eq!(
            saved.as_object_mut().unwrap().remove(key).as_ref(),
            original.get(key),
            "{key}"
        );
    }
    let mut known = space["settings"].clone();
    known["notify_ancestors"] = json!(false);
    known["fleet"] = json!(false);
    assert_eq!(saved, known);
    assert_eq!(updated["settings"], known);
    assert_eq!(
        message(
            &w,
            &h,
            "obj_space_update",
            json!({"space": "scp", "set": {"settings": {"review": null}}}),
        )
        .await,
        "invalid_params unknown setting review"
    );
    let listed = w.ok(&h, "obj_spaces", json!({"space": "scp"})).await;
    assert_eq!(listed["spaces"][0]["settings"], known);
    let events = w.ok(&h, "obj_events", json!({"space": "scp"})).await;
    let last = events["events"].as_array().unwrap().last().unwrap();
    assert_eq!(
        last["changes"]["settings"],
        json!({"from": stored, "to": patch})
    );
}

#[tokio::test]
async fn space_settings_default_on_null_or_empty_storage() {
    let (w, space) = World::seeded().await;
    let h = human();
    let mut expected = space["settings"].clone();
    expected["notify_ancestors"] = json!(false);

    for stored in ["null", "", " \tnull\n"] {
        set_stored_settings(&w, stored).await;
        let listed = w.ok(&h, "obj_spaces", json!({"space": "scp"})).await;
        assert_eq!(
            listed["spaces"][0]["settings"],
            space["settings"],
            "{stored:?}"
        );

        w.ok(
            &h,
            "obj_space_update",
            json!({"space": "scp", "set": {"settings": {"notify_ancestors": false}}}),
        )
        .await;
        let saved: Value = serde_json::from_str(&stored_settings(&w).await).unwrap();
        assert_eq!(saved, expected, "{stored:?}");
    }
}

#[tokio::test]
async fn space_settings_reject_stored_non_objects() {
    let (w, _) = World::seeded().await;
    for stored in ["[]", "false", "1", r#""null""#, " "] {
        set_stored_settings(&w, stored).await;
        assert_eq!(
            w.code(&human(), "obj_spaces", json!({"space": "scp"}))
                .await,
            "unavailable",
            "{stored:?}"
        );
    }
}

#[tokio::test]
async fn space_updates_validate_every_field_and_record_what_changed() {
    let (w, _) = World::seeded().await;
    let h = human();
    w.ok(
        &h,
        "obj_space_update",
        json!({"space": "scp", "set": {"name": "Renamed"}}),
    )
    .await;
    let ev = w.ok(&h, "obj_events", json!({"space": "scp"})).await;
    let last = ev["events"].as_array().unwrap().last().unwrap().clone();
    assert_match(
        &last,
        json!({"type": "space", "summary": "changed name", "changes": {"name": {"from": "SCP", "to": "Renamed"}}}),
    );
    let v = w
        .ok(
            &h,
            "obj_space_update",
            json!({"space": "scp", "set": {"description": "about", "settings": {"update_stale_days": 7, "repo": " o/r ", "default_state": "todo"}}}),
        )
        .await;
    assert_match(
        &v,
        json!({"name": "Renamed", "description": "about", "settings": {"update_stale_days": 7, "repo": "o/r", "default_state": "todo", "agents_edit": "own"}}),
    );
    for (set, msg) in [
        (json!({"slug": "x"}), "cannot set slug on a space"),
        (
            json!({"access": "open"}),
            "access is private, org_read or org_write",
        ),
        (json!({"archived": 1}), "archived is a boolean"),
        (json!({"settings": []}), "settings is an object"),
        (json!({"settings": {"x": 1}}), "unknown setting x"),
        (
            json!({"settings": {"update_stale_days": 0}}),
            "update_stale_days is 1 to 365",
        ),
        (
            json!({"settings": {"agents_edit": "some"}}),
            "agents_edit is own or all",
        ),
        (
            json!({"settings": {"triage_state": "nope"}}),
            "triage_state names no state of the space",
        ),
        (
            json!({"settings": {"repo": " "}}),
            "repo is owner/name or a URL prefix, or null",
        ),
        (
            json!({"cycles": {"weeks": 9, "starts_on": "2026-12-07"}}),
            "cycles.weeks is 1 to 8",
        ),
        (
            json!({"cycles": {"weeks": 1, "starts_on": "soon"}}),
            "cycles.starts_on is a date",
        ),
        (
            json!({"cycles": {"weeks": 1, "starts_on": "2026-12-07", "upcoming": 7}}),
            "cycles.upcoming is 0 to 6",
        ),
        (
            json!({"cycles": 3}),
            "cycles is {weeks, starts_on, upcoming?, rollover?} or null",
        ),
    ] {
        assert_eq!(
            message(
                &w,
                &h,
                "obj_space_update",
                json!({"space": "scp", "set": set})
            )
            .await,
            format!("invalid_params {msg}")
        );
    }
    let archived = w
        .ok(
            &h,
            "obj_space_update",
            json!({"space": "scp", "set": {"archived": true}}),
        )
        .await;
    assert!(archived["archived_at"].is_string());
    assert_eq!(
        message(
            &w,
            &h,
            "obj_create",
            json!({"space": "scp", "kind": "issue", "title": "x"})
        )
        .await,
        "invalid_params local/scp is archived"
    );
    let listed = w.ok(&h, "obj_spaces", json!({})).await;
    assert_eq!(listed["spaces"], json!([]));
    let all = w
        .ok(&h, "obj_spaces", json!({"include_archived": true}))
        .await;
    assert_eq!(all["spaces"].as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn members_are_listed_to_admins_with_their_principals_and_capped_roles_are_checked() {
    let (w, _) = World::seeded().await;
    let h = human();
    w.agent("ep_a");
    let v = w
        .ok(
            &h,
            "obj_space_member",
            json!({"space": "local/scp", "principal": "local/a", "role": "guest", "tree": true}),
        )
        .await;
    assert_match(
        &v["members"][0],
        json!({"principal": "ep_a", "role": "guest", "tree": true, "added_by": "ep_human"}),
    );
    assert_eq!(
        message(
            &w,
            &h,
            "obj_space_member",
            json!({"space": "scp", "principal": "ep_bob", "tree": true})
        )
        .await,
        "invalid_params tree holds for an agent and its spawn descendants only"
    );
    assert_eq!(
        message(
            &w,
            &h,
            "obj_space_member",
            json!({"space": "scp", "principal": "ep_bob", "role": "owner"})
        )
        .await,
        "invalid_params role is admin, member or guest"
    );
    assert_eq!(
        message(
            &w,
            &h,
            "obj_space_member",
            json!({"space": "scp", "principal": "nobody"})
        )
        .await,
        "not_found no principal nobody"
    );
    w.ok(
        &h,
        "obj_space_member",
        json!({"space": "scp", "principal": "ep_bob", "role": "member"}),
    )
    .await;
    let seen = w.ok(&bob(), "obj_spaces", json!({})).await;
    assert_match(&seen["spaces"][0], json!({"role": "member"}));
    assert!(seen["spaces"][0].get("members").is_none());
    assert_eq!(seen["principals"]["ep_human"]["name"], "human");
    let a = w.agent("ep_a");
    assert_eq!(
        w.ok(&a, "obj_spaces", json!({})).await["spaces"][0]["role"],
        "guest"
    );
    assert_eq!(
        w.code(
            &a,
            "obj_create",
            json!({"space": "scp", "kind": "issue", "title": "x", "ext_key": "k"})
        )
        .await,
        "scope_refused"
    );
}

#[tokio::test]
async fn space_creation_refuses_bad_slugs_keys_and_settings_before_any_write() {
    let w = World::new().await;
    let h = human();
    for (params, msg) in [
        (
            json!({"slug": "Bad", "key": "B"}),
            "invalid_params a space slug is lowercase letters, digits and '-', at most 32, and not local, me, relay, inbox, views or all",
        ),
        (
            json!({"slug": "me", "key": "ME"}),
            "invalid_params a space slug is lowercase letters, digits and '-', at most 32, and not local, me, relay, inbox, views or all",
        ),
        (
            json!({"slug": "a".repeat(33), "key": "A"}),
            "invalid_params a space slug is lowercase letters, digits and '-', at most 32, and not local, me, relay, inbox, views or all",
        ),
        (
            json!({"slug": "ok", "key": "1A"}),
            "invalid_params a space key is an uppercase letter, then up to 9 uppercase letters or digits",
        ),
        (
            json!({"slug": "ok", "key": "ABCDEFGHIJK"}),
            "invalid_params a space key is an uppercase letter, then up to 9 uppercase letters or digits",
        ),
        (
            json!({"slug": "ok", "key": "OK", "name": "x".repeat(65)}),
            "too_large name is at most 64 characters",
        ),
        (
            json!({"slug": "ok", "key": "OK", "name": " "}),
            "invalid_params name is empty",
        ),
        (
            json!({"slug": "ok", "key": "OK", "description": "scp_t_secret"}),
            "secret_refused that text holds a credential: remove it, then try again",
        ),
        (
            json!({"slug": "ok", "key": "OK", "access": "public"}),
            "invalid_params access is private, org_read or org_write",
        ),
        (
            json!({"slug": "ok", "key": "OK", "cycles": {"weeks": 0}}),
            "invalid_params cycles.weeks is 1 to 8",
        ),
        (
            json!({"slug": "ok", "key": "OK", "settings": {"fleet": "yes"}}),
            "invalid_params fleet is a boolean",
        ),
        (
            json!({"slug": "ok", "key": "OK", "settings": {"chat_retention_days": 366}}),
            "invalid_params chat_retention_days is 1 to 365",
        ),
        (
            json!({"slug": "ok", "key": "OK", "settings": {"notify_ancestors": null}}),
            "invalid_params notify_ancestors is a boolean",
        ),
    ] {
        assert_eq!(message(&w, &h, "obj_space_create", params).await, msg);
    }
}

#[tokio::test]
async fn references_that_name_nothing_visible_are_not_found() {
    let w = World::new().await;
    let h = human();
    assert_eq!(
        message(
            &w,
            &h,
            "obj_space_update",
            json!({"space": "nope", "set": {}})
        )
        .await,
        "not_found no space nope"
    );
    assert_eq!(
        message(&w, &h, "obj_space_member", json!({"space": "other/nope"})).await,
        "not_found no space other/nope"
    );
    assert_eq!(
        message(&w, &h, "obj_space_member", json!({"space": "a/b/c"})).await,
        "not_found no space a/b/c"
    );
    assert_eq!(
        message(&w, &h, "obj_space_member", json!({"space": " "})).await,
        "invalid_params space is an address like local/<space> or <org>/<space>"
    );
    assert_eq!(
        message(&w, &h, "obj_create", json!({"kind": "issue", "title": "x"})).await,
        "invalid_params space is an address like local/<space> or <org>/<space>"
    );
    assert_eq!(
        message(&w, &h, "obj_update", json!({"item": "SCP-1", "set": {}})).await,
        "not_found no item SCP-1"
    );
    assert_eq!(
        message(&w, &h, "obj_update", json!({"item": 5, "set": {}})).await,
        "invalid_params item is an id, a short id like SCP-142 or an address"
    );
    assert_eq!(
        message(
            &w,
            &h,
            "obj_create",
            json!({"parent": "local/x/y", "kind": "issue", "title": "x"})
        )
        .await,
        "not_found no item local/x/y"
    );
    assert_eq!(
        message(&w, &h, "obj_claim", json!({"item": "SCP-1"})).await,
        "invalid_params only an agent claims: a human sets the agent field"
    );
    assert_eq!(
        message(&w, &h, "obj_release", json!({"agent": "ep_nobody"})).await,
        "not_found no principal ep_nobody"
    );
    assert_eq!(
        message(&w, &h, "obj_release", json!({})).await,
        "invalid_params agent is a principal: an id, an address, me or member:<name>"
    );
    w.agent("ep_w");
    assert_eq!(
        message(
            &w,
            &h,
            "obj_release",
            json!({"agent": "ep_w", "to": "ep_bob"})
        )
        .await,
        "invalid_params items are handed to an agent"
    );
    assert_eq!(
        w.ok(
            &Ctx::system().caller,
            "obj_grant_map",
            json!({"granter": "ep_human", "endpoint": "ep_w", "objective": {"item": "SCP-1"}})
        )
        .await,
        Value::Null
    );
    assert!(!w.obj.has_ref("SCP-1").await.unwrap());
    assert!(!w.obj.has_ref("obj_x").await.unwrap());
    assert!(!w.obj.has_ref("spc_x").await.unwrap());
    assert!(!w.obj.has_ref("chat_x").await.unwrap());
    assert!(!w.obj.has_ref("whatever").await.unwrap());
    assert!(!w.obj.has_key("SCP").await.unwrap());
    assert!(!w.obj.objective_open("obj_x", "ep_w").await.unwrap());
    assert!(!w.obj.sees(&h, "spc_x").await.unwrap());
}

#[tokio::test]
async fn an_explicit_project_slug_is_stored_as_given_and_a_title_is_normalized_only_for_a_default_slug()
 {
    let (w, _) = World::seeded().await;
    let h = human();
    let p = w
        .ok(
            &h,
            "obj_create",
            json!({"space": "scp", "kind": "project", "title": "Build Tools", "slug": "build--tools"}),
        )
        .await;
    assert_eq!(p["slug"], "build--tools");
    assert_eq!(
        w.ok(&h, "obj_get", json!({"item": "local/scp/build--tools"}))
            .await["id"],
        p["id"]
    );
    assert_eq!(
        w.ok(
            &h,
            "obj_update",
            json!({"item": p["id"], "set": {"slug": "tools-"}})
        )
        .await["slug"],
        "tools-"
    );
    assert_eq!(
        w.ok(
            &h,
            "obj_create",
            json!({"space": "scp", "kind": "project", "title": "Build  Tools!"})
        )
        .await["slug"],
        "build-tools"
    );
}
