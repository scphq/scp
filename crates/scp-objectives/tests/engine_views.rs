#![cfg(feature = "engine")]
mod support;

use scp_objectives::engine::ObjEndpointState;
use scp_objectives::types::{ObjCaller, ObjCallerKind};
use serde_json::{Value, json};
use std::collections::BTreeSet;
use support::*;

fn bob() -> ObjCaller {
    ObjCaller {
        principal: "ep_bob".into(),
        kind: ObjCallerKind::Human,
        steward: false,
        read_only: false,
    }
}

fn ids(page: &Value, key: &str) -> Vec<String> {
    page["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i[key].as_str().unwrap().to_owned())
        .collect()
}

fn ep(presence: &str, revivable: bool) -> ObjEndpointState {
    ObjEndpointState {
        presence: presence.into(),
        revivable,
        harness: Some("claude-code".into()),
        session: Some("sess-1".into()),
        transcript: Some("/t/sess-1.jsonl".into()),
        cwd: Some("/work".into()),
        ..Default::default()
    }
}

async fn lane() -> (World, Value) {
    let (w, _) = World::seeded().await;
    w.agent("ep_lead");
    w.agent("ep_w");
    w.set_parent("ep_w", "ep_lead");
    w.ok(
        &human(),
        "obj_space_member",
        json!({"space": "scp", "principal": "ep_lead", "role": "member", "tree": true}),
    )
    .await;
    {
        let mut s = w.state.lock().unwrap();
        s.endpoints.insert("ep_lead".into(), ep("online", false));
        s.endpoints.insert("ep_w".into(), ep("hibernated", true));
    }
    let item = w
        .ok(
            &human(),
            "obj_create",
            json!({"space": "scp", "kind": "issue", "title": "decide", "agent": "ep_w"}),
        )
        .await;
    (w, item)
}

#[tokio::test]
async fn items_resolve_by_address_and_short_id() {
    let (w, _) = World::seeded().await;
    let p = w
        .ok(
            &human(),
            "obj_create",
            json!({"space": "local/scp", "kind": "project", "title": "Objectives core"}),
        )
        .await;
    let i = w
        .ok(
            &human(),
            "obj_create",
            json!({"parent": p["short_id"], "kind": "issue", "title": "Write the contract"}),
        )
        .await;
    let got = w
        .ok(
            &human(),
            "obj_get",
            json!({"item": "local/scp/objectives-core"}),
        )
        .await;
    assert_eq!(got["id"], p["id"]);
    assert_eq!(got["body"], "");
    assert!(got.get("excerpt").is_none());
    assert_eq!(got["principals"]["ep_human"]["name"], "human");
    assert_eq!(
        w.ok(&human(), "obj_get", json!({"item": "SCP-2"})).await["id"],
        i["id"]
    );
}

#[tokio::test]
async fn a_private_space_is_not_found_to_an_agent_outside_it_and_tree_membership_reaches_workers() {
    let (w, _) = World::seeded().await;
    let lead = w.agent("ep_lead");
    let worker = w.agent("ep_worker");
    w.set_parent("ep_worker", "ep_lead");
    w.ok(
        &human(),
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
        &human(),
        "obj_space_member",
        json!({"space": "scp", "principal": "ep_lead", "role": "member", "tree": true}),
    )
    .await;
    assert_eq!(
        w.ok(&worker, "obj_get", json!({"item": "SCP-1"})).await["title"],
        "secret"
    );
}

#[tokio::test]
async fn rollups_follow_state_estimate_moves_and_archives() {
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
    let rollup = |v: Value| v["rollup"].clone();
    let r = rollup(w.ok(&h, "obj_get", json!({"item": top["id"]})).await);
    assert_eq!(r["issues"], 3);
    assert_eq!(r["completed"], 1);
    assert_eq!(r["canceled"], 1);
    assert_eq!(r["points"], 5);
    assert_eq!(r["points_completed"], 3);
    assert_eq!(r["progress"], 0.75);
    w.ok(
        &h,
        "obj_update",
        json!({"item": b["id"], "set": {"parent": null}}),
    )
    .await;
    let r = rollup(w.ok(&h, "obj_get", json!({"item": top["id"]})).await);
    assert_eq!(
        (
            r["issues"].clone(),
            r["points"].clone(),
            r["progress"].clone()
        ),
        (json!(1), json!(3), json!(1))
    );
    let rb = rollup(w.ok(&h, "obj_get", json!({"item": b["id"]})).await);
    assert_eq!(
        (rb["issues"].clone(), rb["canceled"].clone()),
        (json!(1), json!(1))
    );
    w.ok(
        &h,
        "obj_update",
        json!({"item": b["id"], "set": {"parent": top["id"]}}),
    )
    .await;
    let r = rollup(w.ok(&h, "obj_get", json!({"item": top["id"]})).await);
    assert_eq!(
        (r["issues"].clone(), r["points"].clone()),
        (json!(3), json!(5))
    );
    w.ok(
        &h,
        "obj_update",
        json!({"item": a["id"], "set": {"archived": true}}),
    )
    .await;
    let r = rollup(w.ok(&h, "obj_get", json!({"item": top["id"]})).await);
    assert_eq!(
        (r["issues"].clone(), r["completed"].clone()),
        (json!(2), json!(0))
    );
}

#[tokio::test]
async fn filters_in_both_grammars_search_ranking_and_stable_cursors() {
    let (w, _) = World::seeded().await;
    let h = human();
    w.ok(
        &h,
        "obj_put",
        json!({"type": "label", "space": "scp", "name": "bug", "color": "#ff0000"}),
    )
    .await;
    for n in 0..30 {
        w.advance(1000);
        w.ok(
            &h,
            "obj_create",
            json!({
                "space": "scp",
                "kind": "issue",
                "title": if n == 7 { "rate limit on publish".to_owned() } else { format!("task {n}") },
                "body": if n == 9 { "the rate limit again" } else { "" },
                "priority": n % 5,
                "labels": if n % 3 == 0 { json!(["bug"]) } else { json!([]) },
                "ext_key": format!("ledger:{n}"),
            }),
        )
        .await;
    }
    let page = |extra: Value| {
        let mut params = json!({"space": "scp"});
        for (k, v) in extra.as_object().unwrap() {
            params[k] = v.clone();
        }
        params
    };
    let r = w
        .ok(&h, "obj_items", page(json!({"filter": "label:bug"})))
        .await;
    assert_eq!(r["items"].as_array().unwrap().len(), 10);
    let r = w
        .ok(
            &h,
            "obj_items",
            page(json!({"filter": {"field": "priority", "op": "lte", "value": "high"}, "count": true})),
        )
        .await;
    assert_eq!(r["total"], 12);
    let r = w
        .ok(
            &h,
            "obj_items",
            page(json!({"filter": "priority:<=high -label:bug"})),
        )
        .await;
    assert!(r["items"].as_array().unwrap().iter().all(|i| {
        let p = i["priority"].as_i64().unwrap();
        (1..=2).contains(&p)
    }));
    let r = w
        .ok(&h, "obj_items", page(json!({"filter": "ext:ledger:4"})))
        .await;
    assert_eq!(ids(&r, "short_id"), ["SCP-5"]);
    let r = w.ok(&h, "obj_items", page(json!({"q": "rate lim"}))).await;
    assert_eq!(ids(&r, "short_id"), ["SCP-8", "SCP-10"]);
    let r = w.ok(&h, "obj_items", page(json!({"q": "SCP-3"}))).await;
    assert_eq!(r["items"][0]["short_id"], "SCP-3");
    let mut seen = BTreeSet::new();
    let mut cursor = Value::Null;
    loop {
        let mut params = page(json!({"limit": 7, "sort": [{"field": "priority", "dir": "asc"}]}));
        if !cursor.is_null() {
            params["cursor"] = cursor.clone();
        }
        let r = w.ok(&h, "obj_items", params).await;
        seen.extend(ids(&r, "id"));
        cursor = r["cursor"].clone();
        if cursor.is_null() {
            break;
        }
    }
    assert_eq!(seen.len(), 30);
}

#[tokio::test]
async fn events_notify_the_owner_the_agent_and_subscribers_and_loud_events_reach_agents() {
    let (w, _) = World::seeded().await;
    let h = human();
    let lead = w.agent("ep_lead");
    for p in ["ep_lead", "ep_bob"] {
        w.ok(
            &h,
            "obj_space_member",
            json!({"space": "scp", "principal": p, "role": "member"}),
        )
        .await;
    }
    let i = w
        .ok(
            &h,
            "obj_create",
            json!({"space": "scp", "kind": "issue", "title": "work", "agent": "ep_lead"}),
        )
        .await;
    {
        let mut s = w.state.lock().unwrap();
        let last = s.delivered.last().unwrap();
        assert_eq!(last.to, ["ep_lead"]);
        assert_eq!(last.via, "local/#obj.scp.1");
        s.delivered.clear();
    }
    w.ok(
        &lead,
        "obj_update",
        json!({"item": i["id"], "set": {"priority": 1}}),
    )
    .await;
    assert!(w.state.lock().unwrap().delivered.is_empty());
    w.ok(
        &lead,
        "obj_update",
        json!({"item": i["id"], "set": {"state": "in_review"}}),
    )
    .await;
    let inbox = w.ok(&h, "obj_inbox", json!({})).await;
    assert_eq!(inbox["notifications"][0]["reason"], "review");
    assert_eq!(inbox["notifications"][0]["actor"], "ep_lead");
    w.ok(
        &h,
        "obj_put",
        json!({"type": "comment", "item": i["id"], "body": "looks good @bob"}),
    )
    .await;
    assert_eq!(
        w.ok(&bob(), "obj_inbox", json!({})).await["notifications"][0]["reason"],
        "mention"
    );
    assert_eq!(
        w.state.lock().unwrap().delivered.last().unwrap().to,
        ["ep_lead"]
    );
    let ev = w.ok(&h, "obj_events", json!({"space": "scp"})).await;
    let types: Vec<&str> = ev["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["type"].as_str().unwrap())
        .collect();
    assert_eq!(
        types,
        [
            "space",
            "space",
            "space",
            "created",
            "assigned",
            "updated",
            "state",
            "commented"
        ]
    );
    let d = w.ok(&h, "obj_items", json!({"view": "decisions"})).await;
    let items = d["items"].as_array().unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["id"], i["id"]);
    assert_eq!(items[0]["decision_reason"], "review");
}

#[tokio::test]
async fn blocked_shows_while_the_blocker_is_open() {
    let (w, _) = World::seeded().await;
    let h = human();
    let mk = |t: &str| json!({"space": "scp", "kind": "issue", "title": t});
    let a = w.ok(&h, "obj_create", mk("a")).await;
    let b = w.ok(&h, "obj_create", mk("b")).await;
    w.ok(
        &h,
        "obj_put",
        json!({"type": "relation", "item": a["id"], "relation": "blocked_by", "to": b["id"]}),
    )
    .await;
    let got = w.ok(&h, "obj_get", json!({"item": a["id"]})).await;
    assert_eq!(got["blocked"], true);
    assert_eq!(got["relations_count"], 1);
    w.ok(
        &h,
        "obj_update",
        json!({"item": b["id"], "set": {"state": "done"}}),
    )
    .await;
    assert_eq!(
        w.ok(&h, "obj_get", json!({"item": a["id"]})).await["blocked"],
        false
    );
}

#[tokio::test]
async fn a_removed_member_hears_nothing_more_of_the_space() {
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
    let inbox = w.ok(&w.agent("ep_a"), "obj_inbox", json!({})).await;
    assert_eq!(inbox["notifications"], json!([]));
}

#[tokio::test]
async fn a_saved_text_view_keeps_its_words_ranking_puts_title_matches_first_and_state_sorts_by_position()
 {
    let (w, _) = World::seeded().await;
    let h = human();
    let old = w
        .ok(
            &h,
            "obj_create",
            json!({"space": "scp", "kind": "issue", "title": "rate limit", "state": "todo"}),
        )
        .await;
    w.advance(1000);
    w.ok(
        &h,
        "obj_create",
        json!({"space": "scp", "kind": "issue", "title": "rate", "body": "limit", "state": "todo"}),
    )
    .await;
    w.advance(1000);
    w.ok(
        &h,
        "obj_create",
        json!({"space": "scp", "kind": "issue", "title": "other", "body": "rate limit", "state": "todo"}),
    )
    .await;
    let view = w
        .ok(
            &h,
            "obj_put",
            json!({"type": "view", "space": "scp", "name": "v", "filter": "state:todo \"rate limit\""}),
        )
        .await;
    let r = w.ok(&h, "obj_items", json!({"view": view["id"]})).await;
    assert_eq!(ids(&r, "title"), ["rate limit", "other", "rate"]);
    let r = w
        .ok(&h, "obj_items", json!({"space": "scp", "q": "rate limit"}))
        .await;
    assert_eq!(r["items"][0]["id"], old["id"]);
    w.ok(
        &h,
        "obj_put",
        json!({"type": "state", "space": "scp", "name": "Aardvark", "category": "unstarted", "position": 99}),
    )
    .await;
    let states = w
        .ok(&h, "obj_records", json!({"type": "state", "space": "scp"}))
        .await;
    let st = states["records"]
        .as_array()
        .unwrap()
        .iter()
        .find(|x| x["name"] == "Aardvark")
        .unwrap()
        .clone();
    w.ok(
        &h,
        "obj_create",
        json!({"space": "scp", "kind": "issue", "title": "late", "state": st["id"]}),
    )
    .await;
    let sorted = w
        .ok(
            &h,
            "obj_items",
            json!({"space": "scp", "filter": "state_category:unstarted", "sort": [{"field": "state", "dir": "asc"}]}),
        )
        .await;
    assert_eq!(ids(&sorted, "title").last().unwrap(), "late");
}

#[tokio::test]
async fn an_initiative_counts_every_linked_project() {
    let (w, _) = World::seeded().await;
    let h = human();
    let ini = w
        .ok(
            &h,
            "obj_create",
            json!({"space": "scp", "kind": "initiative", "title": "goal"}),
        )
        .await;
    for n in 0..3 {
        let p = w
            .ok(
                &h,
                "obj_create",
                json!({"space": "scp", "kind": "project", "title": format!("p{n}"), "initiatives": [ini["id"]]}),
            )
            .await;
        w.ok(
            &h,
            "obj_create",
            json!({"parent": p["id"], "kind": "issue", "title": "i", "state": if n > 0 { "todo" } else { "done" }}),
        )
        .await;
    }
    let got = w.ok(&h, "obj_get", json!({"item": ini["id"]})).await;
    assert_eq!(got["rollup"]["issues"], 3);
    assert_eq!(got["rollup"]["completed"], 1);
    assert_eq!(got["hidden_projects"], 0);
    assert_eq!(got["projects"].as_array().unwrap().len(), 3);
    assert!(got.get("projects_truncated").is_none());
}

#[tokio::test]
async fn an_item_subscription_by_topic_replays_its_recent_events() {
    let (w, item) = lane().await;
    let n = item["short_id"]
        .as_str()
        .unwrap()
        .split('-')
        .nth(1)
        .unwrap()
        .to_owned();
    let sub = w
        .ok(
            &human(),
            "obj_subscribe",
            json!({"topic": format!("local/#obj.scp.{n}"), "replay": 3}),
        )
        .await;
    assert_eq!(sub["subscribed"], true);
    assert!(!sub["events"].as_array().unwrap().is_empty());
    assert_eq!(
        w.code(
            &human(),
            "obj_subscribe",
            json!({"topic": "local/#obj.scp.999"})
        )
        .await,
        "not_found"
    );
    assert_eq!(
        w.code(&human(), "obj_subscribe", json!({"topic": "local/#nope"}))
            .await,
        "invalid_params"
    );
}

#[tokio::test]
async fn a_topic_subscription_under_a_client_id_answers_nothing_once_the_caller_lost_the_space() {
    let (w, item) = lane().await;
    w.ok(
        &human(),
        "obj_space_member",
        json!({"space": "scp", "principal": "ep_bob", "role": "member"}),
    )
    .await;
    let batch = json!({"ops": [{"method": "obj_update", "params": {"item": item["id"], "set": {}}}], "client_id": "b-noop"});
    w.ok(&bob(), "obj_batch", batch.clone()).await;
    let sub = json!({"topic": "local/#obj.scp", "on": true, "replay": true, "client_id": "sub"});
    w.ok(&bob(), "obj_subscribe", sub.clone()).await;
    w.ok(
        &human(),
        "obj_space_member",
        json!({"space": "scp", "principal": "ep_bob", "remove": true}),
    )
    .await;
    assert_eq!(w.code(&bob(), "obj_batch", batch).await, "not_found");
    assert_eq!(w.code(&bob(), "obj_subscribe", sub).await, "not_found");
}

#[tokio::test]
async fn subscribing_another_principal_needs_admin_or_authority_and_membership() {
    let (w, item) = lane().await;
    let lead = w.agent("ep_lead");
    let other = w.agent("ep_other");
    assert_eq!(
        w.code(
            &lead,
            "obj_subscribe",
            json!({"item": item["id"], "principal": "ep_bob"})
        )
        .await,
        "scope_refused"
    );
    assert_eq!(
        w.code(
            &lead,
            "obj_subscribe",
            json!({"item": item["id"], "principal": "ep_w"})
        )
        .await,
        "ok"
    );
    assert_eq!(
        w.code(
            &human(),
            "obj_subscribe",
            json!({"item": item["id"], "principal": other.principal})
        )
        .await,
        "invalid_params"
    );
    assert_eq!(
        w.code(
            &human(),
            "obj_subscribe",
            json!({"item": item["id"], "on": 1})
        )
        .await,
        "invalid_params"
    );
    let got = w.ok(&human(), "obj_get", json!({"item": item["id"]})).await;
    assert_eq!(got["subscribers"], 2);
    w.ok(
        &human(),
        "obj_subscribe",
        json!({"item": item["id"], "on": false}),
    )
    .await;
    let got = w.ok(&human(), "obj_get", json!({"item": item["id"]})).await;
    assert_eq!(got["subscribed"], false);
}

#[tokio::test]
async fn get_includes_children_records_and_events_and_refuses_unknown_includes() {
    let (w, _) = World::seeded().await;
    let h = human();
    let p = w
        .ok(
            &h,
            "obj_create",
            json!({"space": "scp", "kind": "project", "title": "p"}),
        )
        .await;
    w.ok(
        &h,
        "obj_create",
        json!({"parent": p["id"], "kind": "issue", "title": "child"}),
    )
    .await;
    w.ok(
        &h,
        "obj_put",
        json!({"type": "comment", "item": p["id"], "body": "hello"}),
    )
    .await;
    let got = w
        .ok(
            &h,
            "obj_get",
            json!({"item": p["id"], "include": ["children", "comments", "events"]}),
        )
        .await;
    assert_eq!(got["children"]["items"][0]["title"], "child");
    assert!(got["children"].get("total").is_some());
    assert_eq!(got["comments"]["records"].as_array().unwrap().len(), 1);
    assert!(got["comments"]["cursor"].is_null());
    assert!(!got["events"]["events"].as_array().unwrap().is_empty());
    assert_eq!(got["members"], json!([]));
    assert_eq!(got["initiatives"], json!([]));
    for bad in [
        json!({"item": p["id"], "include": ["nope"]}),
        json!({"item": p["id"], "include": "children"}),
        json!({"item": p["id"], "view": "other"}),
        json!({"item": p["id"], "view": null}),
    ] {
        assert_eq!(w.code(&h, "obj_get", bad).await, "invalid_params");
    }
}

#[tokio::test]
async fn items_validate_their_parameters() {
    let (w, _) = World::seeded().await;
    let h = human();
    for bad in [
        json!({"limit": 0}),
        json!({"limit": 201}),
        json!({"limit": 1.5}),
        json!({"limit": "x"}),
        json!({"q": 5}),
        json!({"view": "mine"}),
        json!({"spaces": "scp"}),
        json!({"spaces": vec!["scp"; 65]}),
        json!({"space": "scp", "filter": {"field": "state", "op": "under", "value": "x"}}),
        json!({"space": "scp", "filter": {"field": "cycle", "op": "lt", "value": "x"}}),
        json!({"space": "scp", "filter": {"field": "estimate", "op": "eq", "value": "x"}}),
        json!({"space": "scp", "filter": {"field": "owner", "op": "eq", "value": 5}}),
    ] {
        assert_eq!(
            w.code(&h, "obj_items", bad.clone()).await,
            "invalid_params",
            "{bad}"
        );
    }
    let r = w.ok(&h, "obj_items", json!({"limit": "5"})).await;
    assert_eq!(r["items"], json!([]));
    assert_eq!(r["total"], Value::Null);
    let r = w
        .ok(&h, "obj_items", json!({"space": "scp", "count": true}))
        .await;
    assert_eq!(r["total"], 0);
    let r = w
        .ok(
            &h,
            "obj_items",
            json!({"space": "scp", "filter": {"field": "owner", "op": "eq", "value": "nobody"}}),
        )
        .await;
    assert_eq!(r["items"], json!([]));
}

#[tokio::test]
async fn my_and_my_agents_views_and_fields_body() {
    let (w, _) = World::seeded().await;
    let h = human();
    w.agent("ep_lead");
    w.ok(
        &h,
        "obj_space_member",
        json!({"space": "scp", "principal": "ep_lead", "role": "member"}),
    )
    .await;
    w.ok(
        &h,
        "obj_create",
        json!({"space": "scp", "kind": "issue", "title": "mine", "body": "text"}),
    )
    .await;
    w.ok(
        &h,
        "obj_create",
        json!({"space": "scp", "kind": "issue", "title": "agent", "agent": "ep_lead", "owner": null}),
    )
    .await;
    let mine = w
        .ok(&h, "obj_items", json!({"view": "my", "fields": ["body"]}))
        .await;
    assert!(ids(&mine, "title").contains(&"mine".to_owned()));
    assert!(mine["items"][0]["body"].is_string());
    let agents = w.ok(&h, "obj_items", json!({"view": "my_agents"})).await;
    assert_eq!(ids(&agents, "title"), ["agent"]);
    assert_eq!(agents["items"][0]["excerpt"], "");
    assert!(agents["principals"].get("ep_lead").is_some());
}

#[tokio::test]
async fn events_page_by_seq_and_validate_after_and_limit() {
    let (w, _) = World::seeded().await;
    let h = human();
    for t in ["a", "b", "c"] {
        w.ok(
            &h,
            "obj_create",
            json!({"space": "scp", "kind": "issue", "title": t}),
        )
        .await;
    }
    let first = w
        .ok(&h, "obj_events", json!({"space": "scp", "limit": 2}))
        .await;
    assert_eq!(first["events"].as_array().unwrap().len(), 2);
    let cursor = first["cursor"].as_str().unwrap().to_owned();
    let next = w
        .ok(&h, "obj_events", json!({"space": "scp", "after": cursor}))
        .await;
    assert_eq!(next["events"][0]["seq"], 3);
    assert!(next["cursor"].is_null());
    assert_eq!(next["principals"]["ep_human"]["id"], "ep_human");
    for bad in [
        json!({"space": "scp", "after": -1}),
        json!({"space": "scp", "after": 1.5}),
        json!({"space": "scp", "limit": 501}),
        json!({"space": "scp", "limit": 0}),
    ] {
        assert_eq!(w.code(&h, "obj_events", bad).await, "invalid_params");
    }
    let one = w
        .ok(&h, "obj_events", json!({"space": "scp", "item": "SCP-2"}))
        .await;
    assert!(
        one["events"]
            .as_array()
            .unwrap()
            .iter()
            .all(|e| e["item"] == one["events"][0]["item"])
    );
}

#[tokio::test]
async fn inbox_marks_read_archived_and_snoozed_and_pages_by_cursor() {
    let (w, _) = World::seeded().await;
    let h = human();
    w.ok(
        &h,
        "obj_space_member",
        json!({"space": "scp", "principal": "ep_bob", "role": "member"}),
    )
    .await;
    for n in 0..3 {
        w.advance(1000);
        w.ok(
            &h,
            "obj_create",
            json!({"space": "scp", "kind": "issue", "title": format!("t{n}"), "owner": "ep_bob"}),
        )
        .await;
    }
    let all = w.ok(&bob(), "obj_inbox", json!({})).await;
    assert_eq!(all["unread"], 3);
    assert_eq!(all["notifications"][0]["item"]["short_id"], "SCP-3");
    assert_eq!(all["notifications"][0]["reason"], "assigned");
    let first = w.ok(&bob(), "obj_inbox", json!({"limit": 2})).await;
    let rest = w
        .ok(
            &bob(),
            "obj_inbox",
            json!({"limit": 2, "cursor": first["cursor"]}),
        )
        .await;
    assert_eq!(rest["notifications"].as_array().unwrap().len(), 1);
    assert!(rest["cursor"].is_null());
    let id = all["notifications"][0]["id"].clone();
    for bad in [
        json!({"ids": [id]}),
        json!({"read": true, "archived": true, "ids": [id]}),
        json!({"read": "yes", "ids": [id]}),
        json!({"archived": 1, "ids": [id]}),
        json!({"read": true}),
        json!({"read": true, "ids": "x"}),
    ] {
        assert_eq!(
            w.code(&bob(), "obj_inbox_mark", bad).await,
            "invalid_params"
        );
    }
    let r = w
        .ok(&bob(), "obj_inbox_mark", json!({"read": true, "ids": [id]}))
        .await;
    assert_eq!(r["updated"], 1);
    assert_eq!(w.ok(&bob(), "obj_inbox", json!({})).await["unread"], 2);
    assert_eq!(
        w.ok(&bob(), "obj_inbox", json!({"unread": true})).await["notifications"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    w.ok(
        &bob(),
        "obj_inbox_mark",
        json!({"snooze_until": "2099-01-01T00:00:00Z", "all": true}),
    )
    .await;
    assert_eq!(
        w.ok(&bob(), "obj_inbox", json!({})).await["notifications"],
        json!([])
    );
    w.ok(
        &bob(),
        "obj_inbox_mark",
        json!({"snooze_until": null, "all": true}),
    )
    .await;
    let r = w
        .ok(
            &bob(),
            "obj_inbox_mark",
            json!({"archived": true, "all": true, "before": 0}),
        )
        .await;
    assert_eq!(r["updated"], 0);
    let r = w
        .ok(
            &bob(),
            "obj_inbox_mark",
            json!({"archived": true, "all": true}),
        )
        .await;
    assert_eq!(r["updated"], 3);
    let archived = w.ok(&bob(), "obj_inbox", json!({"archived": true})).await;
    assert_eq!(archived["notifications"].as_array().unwrap().len(), 3);
    assert_eq!(archived["unread"], 0);
    let r = w
        .ok(
            &bob(),
            "obj_inbox_mark",
            json!({"read": false, "all": true}),
        )
        .await;
    assert_eq!(r["updated"], 3);
}

#[tokio::test]
async fn every_relative_condition_of_a_filter_measures_from_one_instant() {
    let w = World::new().await;
    let h = human();
    let wall = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64;
    w.state.lock().unwrap().now = wall - 3_600_000 + 1_000;
    w.ok(
        &h,
        "obj_space_create",
        json!({"slug": "scp", "key": "SCP", "name": "SCP"}),
    )
    .await;
    w.ok(
        &h,
        "obj_create",
        json!({"space": "scp", "kind": "issue", "title": "an hour ago"}),
    )
    .await;
    w.state.lock().unwrap().resolve_stall_ms = 3_000;
    let page = w
        .ok(
            &h,
            "obj_items",
            json!({"space": "scp", "filter": {"and": [
                {"field": "created_at", "op": "gte", "value": "-1h"},
                {"field": "owner", "op": "neq", "value": "bob"},
                {"field": "created_at", "op": "lt", "value": "-1h"},
            ]}}),
        )
        .await;
    assert_eq!(page["items"], json!([]), "{page}");
}

#[tokio::test]
async fn an_excerpt_cut_inside_a_supplementary_character_ends_before_it() {
    let (w, _) = World::seeded().await;
    let h = human();
    let body = format!("{}\u{1F600}z", "a".repeat(199));
    w.ok(
        &h,
        "obj_create",
        json!({"space": "scp", "kind": "issue", "title": "cut", "body": body}),
    )
    .await;
    let mine = w.ok(&h, "obj_items", json!({"view": "my"})).await;
    assert_eq!(mine["items"][0]["excerpt"], "a".repeat(199));
}
