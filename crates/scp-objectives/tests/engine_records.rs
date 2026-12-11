#![cfg(feature = "engine")]
mod support;

use scp_objectives::{engine::*, types::ObjLimits};
use serde_json::{Value, json};
use std::sync::Arc;
use support::*;

async fn with_limits(set: impl FnOnce(&mut ObjLimits)) -> World {
    let base = World::new().await;
    let mut limits = ObjLimits::default();
    set(&mut limits);
    let obj = Objectives::new(
        store().await,
        Arc::new(Host(base.state.clone())),
        Some(limits),
    );
    obj.migrate().await.unwrap();
    World {
        obj,
        state: base.state,
    }
}

async fn issue(w: &World, title: &str) -> Value {
    w.ok(
        &human(),
        "obj_create",
        json!({"space": "scp", "kind": "issue", "title": title}),
    )
    .await
}

async fn message(w: &World, caller: &scp_objectives::ObjCaller, method: &str, p: Value) -> String {
    match w.call(caller, method, p).await {
        Ok(_) => "ok".into(),
        Err(e) => e.message,
    }
}

const DAY: i64 = 86_400_000;

#[tokio::test]
async fn relations_blocked_by_swaps_ends_duplicate_cancels_and_blocked_shows() {
    let (w, _) = World::seeded().await;
    let h = human();
    let a = issue(&w, "a").await;
    let b = issue(&w, "b").await;
    let c = issue(&w, "c").await;
    let rel = w
        .ok(
            &h,
            "obj_put",
            json!({"type": "relation", "item": a["id"], "relation": "blocked_by", "to": b["id"]}),
        )
        .await;
    assert_eq!(rel["relation"], "blocks");
    assert_eq!(rel["from"], b["id"]);
    assert_eq!(rel["to"], a["id"]);
    assert_eq!(rel["from_short_id"], "SCP-2");
    assert_eq!(
        w.ok(&h, "obj_get", json!({"item": a["id"]})).await["blocked"],
        true
    );
    let listed = w
        .ok(
            &h,
            "obj_records",
            json!({"type": "relation", "item": a["id"]}),
        )
        .await;
    assert_eq!(listed["records"][0]["relation"], "blocked_by");
    w.ok(
        &h,
        "obj_put",
        json!({"type": "relation", "item": c["id"], "relation": "duplicate", "to": a["id"]}),
    )
    .await;
    assert_eq!(
        w.ok(&h, "obj_get", json!({"item": c["id"]})).await["state"],
        "canceled"
    );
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
async fn a_repeated_relation_answers_the_live_one_and_a_removed_one_revives() {
    let (w, _) = World::seeded().await;
    let h = human();
    let a = issue(&w, "a").await;
    let b = issue(&w, "b").await;
    let put = json!({"type": "relation", "item": b["id"], "relation": "related", "to": a["id"]});
    let first = w.ok(&h, "obj_put", put.clone()).await;
    let (lo, hi) = if a["id"].as_str() < b["id"].as_str() {
        (&a, &b)
    } else {
        (&b, &a)
    };
    assert_eq!(first["from"], lo["id"]);
    assert_eq!(first["to"], hi["id"]);
    assert_eq!(w.ok(&h, "obj_put", put.clone()).await["id"], first["id"]);
    assert_eq!(
        w.ok(&h, "obj_rm", json!({"type": "relation", "id": first["id"]}))
            .await,
        json!({"removed": true})
    );
    assert_eq!(
        w.ok(&h, "obj_rm", json!({"type": "relation", "id": first["id"]}))
            .await,
        json!({"removed": true})
    );
    assert_eq!(w.ok(&h, "obj_put", put).await["id"], first["id"]);
    assert_eq!(
        message(
            &w,
            &h,
            "obj_put",
            json!({"type": "relation", "item": a["id"], "relation": "parent", "to": b["id"]})
        )
        .await,
        "relation is blocks, blocked_by, related or duplicate"
    );
    assert_eq!(
        message(
            &w,
            &h,
            "obj_put",
            json!({"type": "relation", "item": a["id"], "relation": "blocks", "to": a["id"]})
        )
        .await,
        "an item relates to another item"
    );
    assert_eq!(
        message(
            &w,
            &h,
            "obj_rm",
            json!({"type": "relation", "id": "rel_nope"})
        )
        .await,
        "no relation rel_nope"
    );
}

#[tokio::test]
async fn cycles_are_created_ahead_roll_unfinished_issues_over_and_keep_history() {
    let (w, _) = World::seeded().await;
    let h = human();
    w.ok(
        &h,
        "obj_space_update",
        json!({"space": "scp", "set": {"cycles": {"weeks": 1, "starts_on": "2026-12-07"}}}),
    )
    .await;
    let cycles = w
        .ok(&h, "obj_records", json!({"type": "cycle", "space": "scp"}))
        .await["records"]
        .clone();
    let statuses: Vec<&str> = cycles
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["status"].as_str().unwrap())
        .collect();
    assert_eq!(statuses, ["current", "upcoming", "upcoming"]);
    let i = w
        .ok(
            &h,
            "obj_create",
            json!({"space": "scp", "kind": "issue", "title": "x", "cycle": cycles[0]["id"], "estimate": 2}),
        )
        .await;
    w.ok(
        &h,
        "obj_create",
        json!({"space": "scp", "kind": "issue", "title": "y", "cycle": cycles[0]["id"], "state": "done"}),
    )
    .await;
    assert_eq!(
        w.ok(
            &h,
            "obj_items",
            json!({"space": "scp", "filter": "cycle:current"})
        )
        .await["items"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    w.advance(7 * DAY);
    assert_eq!(
        w.ok(&h, "obj_get", json!({"item": i["id"]})).await["cycle"],
        cycles[1]["id"]
    );
    let past = w
        .ok(&h, "obj_records", json!({"type": "cycle", "space": "scp"}))
        .await["records"][0]
        .clone();
    assert_eq!(past["status"], "past");
    assert!(!past["rollup"]["history"].as_array().unwrap().is_empty());
}

#[tokio::test]
async fn a_past_cycle_keeps_its_numbers_history_repeats_quiet_days_and_scope_added_counts_additions()
 {
    let (w, _) = World::seeded().await;
    let h = human();
    w.ok(
        &h,
        "obj_space_update",
        json!({"space": "scp", "set": {"cycles": {"weeks": 1, "starts_on": "2026-12-07"}}}),
    )
    .await;
    let cur = w
        .ok(&h, "obj_records", json!({"type": "cycle", "space": "scp"}))
        .await["records"][0]
        .clone();
    w.ok(
        &h,
        "obj_create",
        json!({"space": "scp", "kind": "issue", "title": "done", "cycle": cur["id"], "state": "done"}),
    )
    .await;
    let open = w
        .ok(
            &h,
            "obj_create",
            json!({"space": "scp", "kind": "issue", "title": "open", "cycle": cur["id"], "estimate": 4}),
        )
        .await;
    w.ok(
        &h,
        "obj_update",
        json!({"item": open["id"], "set": {"estimate": 1}}),
    )
    .await;
    w.advance(2 * DAY);
    w.ok(&h, "obj_get", json!({"item": open["id"]})).await;
    w.advance(5 * DAY);
    w.ok(&h, "obj_get", json!({"item": open["id"]})).await;
    let past = w
        .ok(&h, "obj_records", json!({"type": "cycle", "space": "scp"}))
        .await["records"][0]
        .clone();
    assert_eq!(past["rollup"]["issues"], 2);
    assert_eq!(past["rollup"]["completed"], 1);
    assert_eq!(past["rollup"]["scope_added"], 5);
    let dates: Vec<&str> = past["rollup"]["history"]
        .as_array()
        .unwrap()
        .iter()
        .map(|h| h["date"].as_str().unwrap())
        .collect();
    assert_eq!(
        dates,
        [
            "2026-12-07",
            "2026-12-08",
            "2026-12-09",
            "2026-12-10",
            "2026-12-11",
            "2026-12-12",
            "2026-12-13"
        ]
    );
}

#[tokio::test]
async fn cycles_need_dates_in_order_never_overlap_and_are_for_human_admins() {
    let (w, _) = World::seeded().await;
    let h = human();
    let put = |starts: &str, ends: &str| json!({"type": "cycle", "space": "scp", "starts_on": starts, "ends_on": ends});
    assert_eq!(
        message(&w, &h, "obj_put", put("2026-12-7", "2026-12-20")).await,
        "starts_on is YYYY-MM-DD"
    );
    assert_eq!(
        message(&w, &h, "obj_put", put("2026-12-07", "2026-13-01")).await,
        "ends_on is YYYY-MM-DD"
    );
    assert_eq!(
        message(&w, &h, "obj_put", put("2026-12-07", "2026-12-06")).await,
        "a cycle ends on or after it starts"
    );
    let first = w.ok(&h, "obj_put", put("2026-12-07", "2026-12-13")).await;
    assert_eq!(first["number"], 1);
    assert_eq!(first["name"], Value::Null);
    assert_eq!(first["status"], "current");
    assert_eq!(first["rollup"]["scope_added"], 0);
    assert_eq!(
        message(&w, &h, "obj_put", put("2026-12-13", "2026-12-20")).await,
        "cycles of a space never overlap"
    );
    let second = w.ok(&h, "obj_put", put("2026-12-14", "2026-12-20")).await;
    assert_eq!(second["number"], 2);
    assert_eq!(second["status"], "upcoming");
    let renamed = w
        .ok(
            &h,
            "obj_put",
            json!({"type": "cycle", "id": second["id"], "name": "two"}),
        )
        .await;
    assert_eq!(renamed["name"], "two");
    assert_eq!(renamed["number"], 2);
    let a = w.agent("ep_a");
    w.ok(
        &h,
        "obj_space_member",
        json!({"space": "scp", "principal": "ep_a", "role": "admin"}),
    )
    .await;
    assert_eq!(
        message(&w, &a, "obj_put", put("2027-01-04", "2027-01-10")).await,
        "an agent never may change cycles: that is for the space's human admins"
    );
}

#[tokio::test]
async fn relations_page_past_hidden_ones_records_answer_hidden_like_missing_and_links_and_relations_archive()
 {
    let (w, _) = World::seeded().await;
    let h = human();
    w.ok(
        &h,
        "obj_space_create",
        json!({"slug": "priv", "key": "PRV"}),
    )
    .await;
    let a = w.agent("ep_a");
    w.ok(
        &h,
        "obj_space_member",
        json!({"space": "scp", "principal": "ep_a", "role": "member"}),
    )
    .await;
    let x = issue(&w, "x").await;
    let hidden = w
        .ok(
            &h,
            "obj_create",
            json!({"space": "priv", "kind": "issue", "title": "h"}),
        )
        .await;
    let y = issue(&w, "y").await;
    w.ok(
        &h,
        "obj_put",
        json!({"type": "relation", "item": x["id"], "relation": "related", "to": hidden["id"]}),
    )
    .await;
    w.advance(1);
    w.ok(
        &h,
        "obj_put",
        json!({"type": "relation", "item": x["id"], "relation": "blocks", "to": y["id"]}),
    )
    .await;
    let page = w
        .ok(
            &a,
            "obj_records",
            json!({"type": "relation", "item": x["id"], "limit": 1}),
        )
        .await;
    let to: Vec<&Value> = page["records"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| &r["to"])
        .collect();
    assert_eq!(to, [&y["id"]]);
    let c = w
        .ok(
            &h,
            "obj_put",
            json!({"type": "comment", "item": hidden["id"], "body": "c"}),
        )
        .await;
    let cid = c["id"].as_str().unwrap();
    assert_eq!(
        message(&w, &a, "obj_rm", json!({"type": "comment", "id": cid})).await,
        format!("no comment {cid}")
    );
    assert_eq!(
        message(
            &w,
            &a,
            "obj_rm",
            json!({"type": "comment", "id": "cmt_nope"})
        )
        .await,
        "no comment cmt_nope"
    );
    let link = w
        .ok(
            &h,
            "obj_put",
            json!({"type": "link", "item": x["id"], "url": "https://example.com/pr/1", "kind": "pr"}),
        )
        .await;
    w.ok(&h, "obj_rm", json!({"type": "link", "id": link["id"]}))
        .await;
    assert_eq!(
        w.ok(&h, "obj_get", json!({"item": x["id"]})).await["links_count"],
        0
    );
    let again = w
        .ok(
            &h,
            "obj_put",
            json!({"type": "link", "item": x["id"], "url": "https://example.com/pr/1"}),
        )
        .await;
    assert_eq!(again["id"], link["id"]);
    assert_eq!(again["kind"], "other");
}

#[tokio::test]
async fn the_relation_cap_holds_on_both_ends() {
    let w = with_limits(|l| l.obj_relations_max = 2).await;
    let h = human();
    w.ok(&h, "obj_space_create", json!({"slug": "scp", "key": "SCP"}))
        .await;
    let target = issue(&w, "t").await;
    for n in 0..2 {
        let src = issue(&w, &format!("s{n}")).await;
        w.ok(
            &h,
            "obj_put",
            json!({"type": "relation", "item": src["id"], "relation": "blocks", "to": target["id"]}),
        )
        .await;
    }
    let third = issue(&w, "s2").await;
    let e = w
        .call(
            &h,
            "obj_put",
            json!({"type": "relation", "item": third["id"], "relation": "blocks", "to": target["id"]}),
        )
        .await
        .unwrap_err();
    assert_eq!(e.code.as_str(), "too_large");
    assert_eq!(
        e.message,
        "objRelationsMax: 2 relations, and this would be 3"
    );
}

#[tokio::test]
async fn a_removed_link_restored_past_the_cap_is_refused() {
    let w = with_limits(|l| l.obj_links_max = 1).await;
    let h = human();
    w.ok(&h, "obj_space_create", json!({"slug": "scp", "key": "SCP"}))
        .await;
    let x = issue(&w, "x").await;
    let one = w
        .ok(
            &h,
            "obj_put",
            json!({"type": "link", "item": x["id"], "url": "https://example.com/1"}),
        )
        .await;
    assert_eq!(
        message(
            &w,
            &h,
            "obj_put",
            json!({"type": "link", "item": x["id"], "url": "https://example.com/2"})
        )
        .await,
        "objLinksMax: 1 links, and this would be 2"
    );
    w.ok(&h, "obj_rm", json!({"type": "link", "id": one["id"]}))
        .await;
    w.ok(
        &h,
        "obj_put",
        json!({"type": "link", "item": x["id"], "url": "https://example.com/2"}),
    )
    .await;
    assert_eq!(
        message(
            &w,
            &h,
            "obj_put",
            json!({"type": "link", "item": x["id"], "url": "https://example.com/1"})
        )
        .await,
        "objLinksMax: 1 links, and this would be 2"
    );
}

#[tokio::test]
async fn links_check_url_kind_meta_and_signal_and_update_in_place() {
    let (w, _) = World::seeded().await;
    let h = human();
    let x = issue(&w, "x").await;
    let put = |extra: Value| {
        let mut p = json!({"type": "link", "item": x["id"], "url": "https://example.com/a"});
        p.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        p
    };
    assert_eq!(
        message(&w, &h, "obj_put", put(json!({"url": "ftp://x"}))).await,
        "url is http(s) or scp:"
    );
    assert_eq!(
        message(&w, &h, "obj_put", put(json!({"kind": "video"}))).await,
        "kind is pr, commit, release, artifact, doc, attachment, other"
    );
    assert_eq!(
        message(&w, &h, "obj_put", put(json!({"meta": [1]}))).await,
        "meta is an object of at most 2048 bytes"
    );
    assert_eq!(
        message(
            &w,
            &h,
            "obj_put",
            put(json!({"meta": {"x": "y".repeat(2048)}}))
        )
        .await,
        "meta is an object of at most 2048 bytes"
    );
    assert_eq!(
        message(&w, &h, "obj_put", put(json!({"signal": "merged"}))).await,
        "signal is review, comment or check_failed"
    );
    assert_eq!(
        w.code(&h, "obj_put", put(json!({"title": "scp_t_secret"})))
            .await,
        "secret_refused"
    );
    let first = w
        .ok(
            &h,
            "obj_put",
            put(json!({"url": "SCP:thing", "kind": "doc"})),
        )
        .await;
    assert_eq!(first["title"], "SCP:thing");
    assert_eq!(first["meta"], json!({}));
    let made = w.ok(&h, "obj_put", put(json!({"kind": "pr"}))).await;
    assert_eq!(made["title"], "https://example.com/a");
    w.advance(5);
    let updated = w
        .ok(
            &h,
            "obj_put",
            put(json!({"kind": "pr", "title": "PR", "meta": {"checks": "pass"}})),
        )
        .await;
    assert_eq!(updated["id"], made["id"]);
    assert_eq!(updated["title"], "PR");
    assert_eq!(updated["meta"], json!({"checks": "pass"}));
    assert_ne!(updated["updated_at"], updated["created_at"]);
    let listed = w
        .ok(&h, "obj_records", json!({"type": "link", "item": x["id"]}))
        .await;
    assert_eq!(listed["records"].as_array().unwrap().len(), 2);
    assert_eq!(listed["records"][1]["meta"], json!({"checks": "pass"}));
    assert_eq!(listed["cursor"], Value::Null);
    assert_eq!(
        message(&w, &h, "obj_rm", json!({"type": "link", "id": "lnk_nope"})).await,
        "no link lnk_nope"
    );
}

#[tokio::test]
async fn editing_a_status_update_changes_health_with_an_event_and_a_new_version() {
    let (w, _) = World::seeded().await;
    let h = human();
    let p = w
        .ok(
            &h,
            "obj_create",
            json!({"space": "scp", "kind": "project", "title": "p"}),
        )
        .await;
    let u = w
        .ok(
            &h,
            "obj_put",
            json!({"type": "update", "item": p["id"], "health": "on_track", "body": "fine"}),
        )
        .await;
    assert_eq!(u["type"], "update");
    assert_eq!(u["item"], p["id"]);
    assert_eq!(u["author"], "ep_human");
    assert_eq!(u["edited_at"], Value::Null);
    assert!(u.get("created_by").is_none());
    let v = w.ok(&h, "obj_get", json!({"item": p["id"]})).await["version"]
        .as_i64()
        .unwrap();
    let edited = w
        .ok(
            &h,
            "obj_put",
            json!({"type": "update", "id": u["id"], "health": "off_track"}),
        )
        .await;
    assert!(edited["edited_at"].is_string());
    assert_eq!(edited["body"], "fine");
    let after = w.ok(&h, "obj_get", json!({"item": p["id"]})).await;
    assert_eq!(after["health"], "off_track");
    assert_eq!(after["version"].as_i64().unwrap(), v + 1);
    let events = w.ok(&h, "obj_events", json!({"space": "scp"})).await["events"].clone();
    let last = events.as_array().unwrap().last().unwrap().clone();
    assert_eq!(last["type"], "updated");
    assert_eq!(last["record"]["type"], "update");
    let issue = issue(&w, "i").await;
    assert_eq!(
        message(
            &w,
            &h,
            "obj_put",
            json!({"type": "update", "item": issue["id"], "health": "on_track"})
        )
        .await,
        "a status update is posted on a project or an initiative"
    );
    assert_eq!(
        message(
            &w,
            &h,
            "obj_put",
            json!({"type": "update", "item": p["id"], "health": "fine"})
        )
        .await,
        "health is on_track, at_risk or off_track"
    );
}

#[tokio::test]
async fn milestones_belong_to_projects_roll_up_their_issues_and_archive() {
    let (w, _) = World::seeded().await;
    let h = human();
    let p = w
        .ok(
            &h,
            "obj_create",
            json!({"space": "scp", "kind": "project", "title": "p"}),
        )
        .await;
    let i = issue(&w, "i").await;
    assert_eq!(
        message(
            &w,
            &h,
            "obj_put",
            json!({"type": "milestone", "item": i["id"], "name": "m"})
        )
        .await,
        "a milestone belongs to a project"
    );
    let m = w
        .ok(
            &h,
            "obj_put",
            json!({"type": "milestone", "project": p["id"], "name": "m", "target_on": "2027-01-31"}),
        )
        .await;
    assert_eq!(m["type"], "milestone");
    assert_eq!(m["project"], p["id"]);
    assert_eq!(m["description"], "");
    assert_eq!(m["target_on"], "2027-01-31");
    assert_eq!(m["rollup"]["issues"], 0);
    assert_eq!(m["created_by"], "ep_human");
    w.ok(
        &h,
        "obj_create",
        json!({"space": "scp", "kind": "issue", "title": "a", "parent": p["id"], "milestone": m["id"], "state": "done", "estimate": 3}),
    )
    .await;
    let listed = w
        .ok(
            &h,
            "obj_records",
            json!({"type": "milestone", "item": p["id"]}),
        )
        .await;
    assert_eq!(listed["records"][0]["rollup"]["issues"], 1);
    assert_eq!(listed["records"][0]["rollup"]["points_completed"], 3);
    assert_eq!(listed["records"][0]["rollup"]["progress"], 1);
    assert!(listed["principals"]["ep_human"].is_object());
    assert_eq!(
        w.ok(&h, "obj_rm", json!({"type": "milestone", "id": m["id"]}))
            .await,
        json!({"removed": true})
    );
    let listed = w
        .ok(
            &h,
            "obj_records",
            json!({"type": "milestone", "project": p["id"]}),
        )
        .await;
    assert!(listed["records"][0]["archived_at"].is_string());
}

#[tokio::test]
async fn a_saved_text_view_keeps_its_search_words_ranking_puts_all_title_matches_first_and_state_sorts_by_position()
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
    assert_eq!(view["q"], "rate limit");
    let titles: Vec<String> = w.ok(&h, "obj_items", json!({"view": view["id"]})).await["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["title"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(titles, ["rate limit", "other", "rate"]);
    assert_eq!(
        w.ok(&h, "obj_items", json!({"space": "scp", "q": "rate limit"}))
            .await["items"][0]["id"],
        old["id"]
    );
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
        .find(|s| s["name"] == "Aardvark")
        .unwrap()
        .clone();
    assert_eq!(
        states["records"].as_array().unwrap().last().unwrap()["name"],
        "Aardvark"
    );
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
        .await["items"]
        .clone();
    assert_eq!(sorted.as_array().unwrap().last().unwrap()["title"], "late");
}

#[tokio::test]
async fn views_are_their_owners_unless_shared_and_personal_views_have_no_space() {
    let (w, _) = World::seeded().await;
    let h = human();
    let bob = scp_objectives::ObjCaller {
        principal: "ep_bob".into(),
        kind: scp_objectives::ObjCallerKind::Human,
        steward: false,
        read_only: false,
    };
    w.ok(
        &h,
        "obj_space_member",
        json!({"space": "scp", "principal": "ep_bob", "role": "member"}),
    )
    .await;
    let mine = w
        .ok(
            &h,
            "obj_put",
            json!({"type": "view", "space": "scp", "name": "mine"}),
        )
        .await;
    assert_eq!(mine["layout"], "list");
    assert_eq!(mine["group"], "state");
    assert_eq!(mine["sub_group"], Value::Null);
    assert_eq!(mine["show_sub_issues"], true);
    assert_eq!(mine["show_completed"], "week");
    assert_eq!(mine["shared"], false);
    assert_eq!(mine["filter"], Value::Null);
    assert_eq!(mine["sort"], json!([]));
    assert_eq!(mine["owner"], "ep_human");
    let id = mine["id"].as_str().unwrap();
    assert_eq!(
        message(
            &w,
            &bob,
            "obj_put",
            json!({"type": "view", "id": id, "name": "x"})
        )
        .await,
        format!("no view {id}")
    );
    let listed = w
        .ok(&bob, "obj_records", json!({"type": "view", "space": "scp"}))
        .await;
    assert_eq!(listed["records"], json!([]));
    w.ok(
        &h,
        "obj_put",
        json!({"type": "view", "id": id, "shared": true}),
    )
    .await;
    assert_eq!(
        w.ok(&bob, "obj_records", json!({"type": "view", "space": "scp"}))
            .await["records"][0]["id"],
        id
    );
    assert_eq!(
        message(
            &w,
            &bob,
            "obj_put",
            json!({"type": "view", "id": id, "name": "x"})
        )
        .await,
        "only its owner or a space admin changes a view"
    );
    let personal = w
        .ok(&bob, "obj_put", json!({"type": "view", "name": "own"}))
        .await;
    assert_eq!(personal["space"], Value::Null);
    assert_eq!(
        w.ok(&bob, "obj_records", json!({"type": "view"})).await["records"][0]["id"],
        personal["id"]
    );
    assert_eq!(
        w.ok(&h, "obj_records", json!({"type": "view"})).await["records"],
        json!([])
    );
    assert_eq!(
        message(
            &w,
            &bob,
            "obj_put",
            json!({"type": "view", "name": "s", "shared": true})
        )
        .await,
        "a shared view needs a human space member"
    );
    let a = w.agent("ep_a");
    w.ok(
        &h,
        "obj_space_member",
        json!({"space": "scp", "principal": "ep_a", "role": "member"}),
    )
    .await;
    assert_eq!(
        message(
            &w,
            &a,
            "obj_put",
            json!({"type": "view", "space": "scp", "name": "s", "shared": true})
        )
        .await,
        "a shared view needs a human space member"
    );
    for (field, value, text) in [
        ("layout", json!("grid"), "layout is list, board or timeline"),
        (
            "show_completed",
            json!("month"),
            "show_completed is all, week or none",
        ),
        ("columns", json!([1]), "columns is a list of field names"),
        ("shared", json!("yes"), "shared is a boolean"),
        (
            "group",
            json!("team"),
            "group is state, priority, owner, agent, project, cycle, label, milestone, none",
        ),
    ] {
        let mut p = json!({"type": "view", "space": "scp", "name": "bad"});
        p[field] = value;
        assert_eq!(message(&w, &h, "obj_put", p).await, text);
    }
}

#[tokio::test]
async fn templates_hold_item_creates_without_space_kind_or_parent() {
    let (w, _) = World::seeded().await;
    let h = human();
    let base = json!({"type": "template", "space": "scp", "name": "t", "kind": "issue"});
    let with = |k: &str, v: Value| {
        let mut p = base.clone();
        p[k] = v;
        p
    };
    assert_eq!(
        message(&w, &h, "obj_put", with("kind", json!("initiative"))).await,
        "a template is of kind issue or project"
    );
    assert_eq!(
        message(&w, &h, "obj_put", with("fields", json!({"space": "scp"}))).await,
        "fields is an item create without space, kind and parent"
    );
    assert_eq!(
        message(
            &w,
            &h,
            "obj_put",
            with("children", json!([{"parent": "x"}]))
        )
        .await,
        "children is a list of at most 50 item creates"
    );
    assert_eq!(
        message(
            &w,
            &h,
            "obj_put",
            with("fields", json!({"body": "x".repeat(262_144)}))
        )
        .await,
        "a template is at most 256 KiB"
    );
    let t = w
        .ok(&h, "obj_put", with("children", json!([{"title": "child"}])))
        .await;
    assert_eq!(t["fields"], json!({}));
    assert_eq!(t["children"], json!([{"title": "child"}]));
    let a = w.agent("ep_a");
    w.ok(
        &h,
        "obj_space_member",
        json!({"space": "scp", "principal": "ep_a", "role": "admin"}),
    )
    .await;
    assert_eq!(
        message(&w, &a, "obj_put", base).await,
        "only space members who are human, or admins, change templates"
    );
}

#[tokio::test]
async fn an_agent_admin_never_changes_labels() {
    let (w, _) = World::seeded().await;
    let a = w.agent("ep_a");
    w.ok(
        &human(),
        "obj_space_member",
        json!({"space": "scp", "principal": "ep_a", "role": "admin"}),
    )
    .await;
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
async fn labels_are_unique_per_group_and_groups_are_top_level() {
    let (w, _) = World::seeded().await;
    let h = human();
    let label = |extra: Value| {
        let mut p = json!({"type": "label", "space": "scp"});
        p.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        p
    };
    let bug = w.ok(&h, "obj_put", label(json!({"name": "Bug"}))).await;
    assert_eq!(bug["color"], "#bec2c8");
    assert_eq!(bug["parent"], Value::Null);
    assert_eq!(bug["space"], "local/scp");
    assert_eq!(bug["archived_at"], Value::Null);
    assert_eq!(
        message(&w, &h, "obj_put", label(json!({"name": "bug"}))).await,
        "a label bug exists"
    );
    assert_eq!(
        message(
            &w,
            &h,
            "obj_put",
            label(json!({"name": "x", "color": "red"}))
        )
        .await,
        "color is #rrggbb"
    );
    let child = w
        .ok(
            &h,
            "obj_put",
            label(json!({"name": "bug", "parent": bug["id"]})),
        )
        .await;
    assert_eq!(child["parent"], bug["id"]);
    assert_eq!(
        message(
            &w,
            &h,
            "obj_put",
            label(json!({"name": "deep", "parent": child["id"]}))
        )
        .await,
        "a label group is a top-level label of the space"
    );
    assert_eq!(
        message(&w, &h, "obj_put", label(json!({"name": "x", "parent": 5}))).await,
        "a label is an id"
    );
    assert_eq!(
        message(
            &w,
            &h,
            "obj_put",
            label(json!({"name": "x", "parent": "lbl_nope"}))
        )
        .await,
        "no label lbl_nope"
    );
    let listed = w
        .ok(&h, "obj_records", json!({"type": "label", "space": "scp"}))
        .await;
    assert_eq!(listed["records"].as_array().unwrap().len(), 2);
    let page = w
        .ok(
            &h,
            "obj_records",
            json!({"type": "label", "space": "scp", "limit": 1}),
        )
        .await;
    assert_eq!(page["records"][0]["id"], bug["id"]);
    let next = w
        .ok(
            &h,
            "obj_records",
            json!({"type": "label", "space": "scp", "limit": 1, "cursor": page["cursor"]}),
        )
        .await;
    assert_eq!(next["records"][0]["id"], child["id"]);
    assert_eq!(next["cursor"], Value::Null);
}

#[tokio::test]
async fn states_are_validated_and_one_in_use_moves_its_items_before_it_goes() {
    let (w, _) = World::seeded().await;
    let h = human();
    let put = |extra: Value| {
        let mut p = json!({"type": "state", "space": "scp"});
        p.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        p
    };
    assert_eq!(
        message(&w, &h, "obj_put", put(json!({"name": "todo"}))).await,
        "a state todo exists"
    );
    assert_eq!(
        message(
            &w,
            &h,
            "obj_put",
            put(json!({"name": "x", "category": "open"}))
        )
        .await,
        "category is triage, backlog, unstarted, started, completed, canceled"
    );
    assert_eq!(
        message(
            &w,
            &h,
            "obj_put",
            put(json!({"name": "x", "color": "#12345"}))
        )
        .await,
        "color is #rrggbb"
    );
    assert_eq!(
        message(
            &w,
            &h,
            "obj_put",
            put(json!({"name": "x", "position": "1"}))
        )
        .await,
        "position is a number"
    );
    assert_eq!(
        message(
            &w,
            &h,
            "obj_put",
            put(json!({"name": "x", "needs_human": 1}))
        )
        .await,
        "needs_human is a boolean"
    );
    assert_eq!(
        message(
            &w,
            &h,
            "obj_put",
            put(json!({"id": "st_nope", "name": "x"}))
        )
        .await,
        "no state st_nope"
    );
    let qa = w
        .ok(
            &h,
            "obj_put",
            put(json!({"name": "QA", "category": "started", "description": "checks"})),
        )
        .await;
    assert_eq!(qa["color"], "#e2e2e2");
    assert_eq!(qa["position"], 8);
    assert_eq!(qa["needs_human"], false);
    assert_eq!(qa["description"], "checks");
    let i = w
        .ok(
            &h,
            "obj_create",
            json!({"space": "scp", "kind": "issue", "title": "x", "state": qa["id"]}),
        )
        .await;
    assert_eq!(
        message(
            &w,
            &h,
            "obj_put",
            put(json!({"id": qa["id"], "category": "completed"}))
        )
        .await,
        "a state in use keeps its category: add a new state and move its items"
    );
    let renamed = w
        .ok(
            &h,
            "obj_put",
            put(json!({"id": qa["id"], "name": "Checks"})),
        )
        .await;
    assert_eq!(renamed["name"], "Checks");
    assert_eq!(renamed["category"], "started");
    assert_eq!(
        message(
            &w,
            &h,
            "obj_rm",
            json!({"type": "state", "space": "scp", "id": qa["id"]})
        )
        .await,
        "state Checks is in use: pass move_to"
    );
    assert_eq!(
        message(
            &w,
            &h,
            "obj_rm",
            json!({"type": "state", "space": "scp", "id": qa["id"], "move_to": qa["id"]})
        )
        .await,
        "move_to is another state"
    );
    w.ok(
        &h,
        "obj_rm",
        json!({"type": "state", "space": "scp", "id": qa["id"], "move_to": "todo"}),
    )
    .await;
    assert_eq!(
        w.ok(&h, "obj_get", json!({"item": i["id"]})).await["state"],
        "todo"
    );
    assert_eq!(
        message(
            &w,
            &h,
            "obj_rm",
            json!({"type": "state", "space": "scp", "id": "done"})
        )
        .await,
        "Done is the last completed state"
    );
    assert_eq!(
        message(
            &w,
            &h,
            "obj_rm",
            json!({"type": "state", "space": "scp", "id": "backlog"})
        )
        .await,
        "Backlog is the last backlog state"
    );
    assert_eq!(
        message(
            &w,
            &h,
            "obj_rm",
            json!({"type": "state", "space": "scp", "id": "triage"})
        )
        .await,
        "Triage is a default in the space settings"
    );
    assert_eq!(
        message(&w, &h, "obj_rm", json!({"type": "state", "space": "scp"})).await,
        "no state undefined"
    );
    w.ok(
        &h,
        "obj_rm",
        json!({"type": "state", "space": "scp", "id": "blocked"}),
    )
    .await;
    let names: Vec<String> = w
        .ok(&h, "obj_records", json!({"type": "state", "space": "scp"}))
        .await["records"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["id"].as_str().unwrap().to_owned())
        .collect();
    assert!(!names.contains(&"blocked".to_owned()));
    let a = w.agent("ep_a");
    w.ok(
        &h,
        "obj_space_member",
        json!({"space": "scp", "principal": "ep_a", "role": "admin"}),
    )
    .await;
    assert_eq!(
        w.code(&a, "obj_put", put(json!({"name": "agent"}))).await,
        "scope_refused"
    );
}

#[tokio::test]
async fn comments_edit_and_delete_by_their_author_and_replies_thread_to_the_root() {
    let (w, _) = World::seeded().await;
    let h = human();
    let bob = scp_objectives::ObjCaller {
        principal: "ep_bob".into(),
        kind: scp_objectives::ObjCallerKind::Human,
        steward: false,
        read_only: false,
    };
    w.ok(
        &h,
        "obj_space_member",
        json!({"space": "scp", "principal": "ep_bob", "role": "member"}),
    )
    .await;
    let x = issue(&w, "x").await;
    let put = |extra: Value| {
        let mut p = json!({"type": "comment", "item": x["id"]});
        p.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        p
    };
    assert_eq!(
        message(&w, &h, "obj_put", put(json!({"body": " \n "}))).await,
        "body is empty"
    );
    assert_eq!(
        message(&w, &h, "obj_put", put(json!({"body": "x", "kind": "note"}))).await,
        "kind is comment, question, handback or decision"
    );
    assert_eq!(
        w.code(&h, "obj_put", put(json!({"body": "scp_t_secret"})))
            .await,
        "secret_refused"
    );
    let root = w.ok(&h, "obj_put", put(json!({"body": "root"}))).await;
    assert_eq!(root["type"], "comment");
    assert_eq!(root["kind"], "comment");
    assert_eq!(root["reply_to"], Value::Null);
    assert_eq!(root["edited_at"], Value::Null);
    let reply = w
        .ok(
            &bob,
            "obj_put",
            put(json!({"body": "first", "reply_to": root["id"], "kind": "question"})),
        )
        .await;
    assert_eq!(reply["reply_to"], root["id"]);
    assert_eq!(reply["kind"], "question");
    let nested = w
        .ok(
            &h,
            "obj_put",
            put(json!({"body": "second", "reply_to": reply["id"]})),
        )
        .await;
    assert_eq!(nested["reply_to"], root["id"]);
    assert_eq!(
        message(
            &w,
            &h,
            "obj_put",
            put(json!({"body": "x", "reply_to": "cmt_nope"}))
        )
        .await,
        "no comment cmt_nope on this item"
    );
    assert_eq!(
        message(
            &w,
            &bob,
            "obj_put",
            json!({"type": "comment", "id": root["id"], "body": "mine"})
        )
        .await,
        "only its author or a space admin edits a comment"
    );
    let edited = w
        .ok(
            &bob,
            "obj_put",
            json!({"type": "comment", "id": reply["id"], "body": "changed"}),
        )
        .await;
    assert_eq!(edited["body"], "changed");
    assert!(edited["edited_at"].is_string());
    assert_eq!(edited["kind"], "question");
    assert_eq!(
        message(
            &w,
            &bob,
            "obj_rm",
            json!({"type": "comment", "id": root["id"]})
        )
        .await,
        "only its author or a space admin deletes a comment"
    );
    w.ok(&h, "obj_rm", json!({"type": "comment", "id": reply["id"]}))
        .await;
    w.ok(&h, "obj_rm", json!({"type": "comment", "id": reply["id"]}))
        .await;
    assert_eq!(
        message(
            &w,
            &bob,
            "obj_put",
            json!({"type": "comment", "id": reply["id"], "body": "back"})
        )
        .await,
        "the comment is deleted"
    );
    let first = w
        .ok(
            &h,
            "obj_records",
            json!({"type": "comment", "item": x["id"], "limit": 2}),
        )
        .await;
    assert_eq!(first["records"][1]["body"], "");
    assert!(first["records"][1]["deleted_at"].is_string());
    assert!(first["principals"]["ep_bob"].is_object());
    assert!(first["cursor"].is_string());
    let rest = w
        .ok(
            &h,
            "obj_records",
            json!({"type": "comment", "item": x["id"], "limit": 2, "cursor": first["cursor"]}),
        )
        .await;
    assert_eq!(rest["records"][0]["id"], nested["id"]);
    assert_eq!(rest["cursor"], Value::Null);
    let kinds: Vec<String> = w.ok(&h, "obj_events", json!({"space": "scp"})).await["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["type"].as_str().unwrap().to_owned())
        .filter(|t| t.starts_with("comment"))
        .collect();
    assert_eq!(
        kinds,
        [
            "commented",
            "commented",
            "commented",
            "comment_edited",
            "comment_deleted"
        ]
    );
}

#[tokio::test]
async fn a_comment_mention_notifies_a_member_and_a_removed_member_hears_nothing_more() {
    let (w, _) = World::seeded().await;
    let h = human();
    w.agent("ep_a");
    w.ok(
        &h,
        "obj_space_member",
        json!({"space": "scp", "principal": "ep_a", "role": "member"}),
    )
    .await;
    w.ok(
        &h,
        "obj_space_member",
        json!({"space": "scp", "principal": "ep_bob", "role": "member"}),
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
        "obj_put",
        json!({"type": "comment", "item": i["id"], "body": "looks good @bob"}),
    )
    .await;
    let bob = scp_objectives::ObjCaller {
        principal: "ep_bob".into(),
        kind: scp_objectives::ObjCallerKind::Human,
        steward: false,
        read_only: false,
    };
    assert_eq!(
        w.ok(&bob, "obj_inbox", json!({})).await["notifications"][0]["reason"],
        "mention"
    );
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
}

#[tokio::test]
async fn records_check_type_limit_and_cursor() {
    let (w, _) = World::seeded().await;
    let h = human();
    let all =
        "type is state, label, cycle, milestone, view, template, comment, relation, link, update";
    assert_eq!(
        message(
            &w,
            &h,
            "obj_records",
            json!({"type": "nope", "space": "scp"})
        )
        .await,
        all
    );
    assert_eq!(
        message(&w, &h, "obj_put", json!({"space": "scp"})).await,
        all
    );
    assert_eq!(message(&w, &h, "obj_rm", json!({"type": 3})).await, all);
    for limit in [json!(0), json!(201), json!(1.5), json!("x"), json!(null)] {
        assert_eq!(
            message(
                &w,
                &h,
                "obj_records",
                json!({"type": "label", "space": "scp", "limit": limit})
            )
            .await,
            "limit is 1 to 200"
        );
    }
    assert_eq!(
        w.code(
            &h,
            "obj_records",
            json!({"type": "label", "space": "scp", "limit": "5"})
        )
        .await,
        "ok"
    );
    assert_eq!(
        message(
            &w,
            &h,
            "obj_records",
            json!({"type": "state", "space": "scp", "cursor": "junk"})
        )
        .await,
        "unknown or expired cursor: list again from the start"
    );
    let states = w
        .ok(&h, "obj_records", json!({"type": "state", "space": "scp"}))
        .await;
    assert_eq!(states["records"].as_array().unwrap().len(), 8);
    assert_eq!(states["cursor"], Value::Null);
    assert_eq!(states["principals"], json!({}));
    assert_eq!(
        message(&w, &h, "obj_rm", json!({"type": "view", "id": 7})).await,
        "a view is an id"
    );
}

#[tokio::test]
async fn an_active_labels_group_is_an_active_top_level_label_named_or_not() {
    let (w, _) = World::seeded().await;
    let h = human();
    let group = w
        .ok(
            &h,
            "obj_put",
            json!({"type": "label", "space": "scp", "name": "g"}),
        )
        .await;
    let child = w
        .ok(
            &h,
            "obj_put",
            json!({"type": "label", "space": "scp", "name": "c", "parent": group["id"]}),
        )
        .await;
    w.ok(&h, "obj_rm", json!({"type": "label", "id": child["id"]}))
        .await;
    w.ok(&h, "obj_rm", json!({"type": "label", "id": group["id"]}))
        .await;
    assert_eq!(
        w.code(
            &h,
            "obj_put",
            json!({"type": "label", "id": child["id"], "archived": false, "parent": group["id"]}),
        )
        .await,
        "invalid_params"
    );
    assert_eq!(
        w.code(
            &h,
            "obj_put",
            json!({"type": "label", "space": "scp", "name": "d", "parent": group["id"]}),
        )
        .await,
        "invalid_params"
    );
}

#[tokio::test]
async fn a_saved_text_filter_is_held_to_the_filter_limits_when_it_is_saved() {
    let (w, _) = World::seeded().await;
    let h = human();
    let text = vec!["state:todo"; 70].join(" ");
    assert_eq!(
        w.code(&h, "obj_items", json!({"space": "scp", "filter": text}))
            .await,
        "too_large"
    );
    assert_eq!(
        w.code(
            &h,
            "obj_put",
            json!({"type": "view", "space": "scp", "name": "big", "filter": text}),
        )
        .await,
        "too_large"
    );
}

#[tokio::test]
async fn an_unreadable_stored_record_fails_the_read_rather_than_answering_it_empty() {
    let (w, _) = World::seeded().await;
    let h = human();
    let p = w
        .ok(
            &h,
            "obj_create",
            json!({"space": "scp", "kind": "project", "title": "p"}),
        )
        .await;
    let m = w
        .ok(
            &h,
            "obj_put",
            json!({"type": "milestone", "item": p["id"], "name": "m1"}),
        )
        .await;
    w.obj
        .sql()
        .all(
            "UPDATE obj_records SET data = '{broken' WHERE id = ?",
            &[SqlValue::from(m["id"].as_str().unwrap())],
        )
        .await
        .unwrap();
    assert_eq!(
        w.code(
            &h,
            "obj_records",
            json!({"type": "milestone", "item": p["id"]}),
        )
        .await,
        "unavailable"
    );
    w.ok(
        &h,
        "obj_put",
        json!({"type": "label", "space": "scp", "name": "l"}),
    )
    .await;
    w.obj
        .sql()
        .all(
            "UPDATE obj_records SET data = '{broken' WHERE type = 'label'",
            &[],
        )
        .await
        .unwrap();
    assert_eq!(
        w.code(
            &h,
            "obj_items",
            json!({"space": "scp", "filter": "label:l"})
        )
        .await,
        "unavailable"
    );
}

#[tokio::test]
async fn any_record_read_or_edit_by_id_can_be_the_days_first_access_and_runs_the_upkeep() {
    let (w, _) = World::seeded().await;
    let h = human();
    let i = w
        .ok(
            &h,
            "obj_create",
            json!({"space": "scp", "kind": "issue", "title": "a"}),
        )
        .await;
    let label = w
        .ok(
            &h,
            "obj_put",
            json!({"type": "label", "space": "scp", "name": "l"}),
        )
        .await;
    async fn checked(w: &World) -> String {
        w.obj
            .sql()
            .all("SELECT checked_on FROM obj_spaces WHERE slug = 'scp'", &[])
            .await
            .unwrap()[0]
            .str("checked_on")
            .unwrap()
    }
    w.advance(86_400_000);
    w.ok(
        &h,
        "obj_records",
        json!({"type": "comment", "item": i["id"]}),
    )
    .await;
    assert_eq!(checked(&w).await, "2026-12-10");
    w.advance(86_400_000);
    w.ok(
        &h,
        "obj_put",
        json!({"type": "label", "id": label["id"], "color": "#000000"}),
    )
    .await;
    assert_eq!(checked(&w).await, "2026-12-11");
}

#[tokio::test]
async fn removing_a_record_names_it() {
    let (w, _) = World::seeded().await;
    let h = human();
    let e = w
        .call(&h, "obj_rm", json!({"type": "view"}))
        .await
        .unwrap_err();
    assert_eq!(e.message, "id names the record to remove");
}

#[tokio::test]
async fn a_large_membership_filter_binds_one_parameter_per_list() {
    let (w, _) = World::seeded().await;
    let h = human();
    let tree = json!({"and": (0..60).map(|i| json!({
        "field": "members",
        "op": "in",
        "value": (0..500).map(|j| format!("ep_{i}_{j}")).collect::<Vec<_>>(),
    })).collect::<Vec<_>>()});
    let view = w
        .ok(
            &h,
            "obj_put",
            json!({"type": "view", "space": "scp", "name": "big", "filter": tree}),
        )
        .await;
    let items = w
        .ok(
            &h,
            "obj_items",
            json!({"space": "scp", "view": view["id"], "filter": tree}),
        )
        .await;
    assert_eq!(items["items"], json!([]));
}

#[tokio::test]
async fn fresh_lane_review_notifications_keep_the_inbox_within_its_cap() {
    let w = with_limits(|l| l.obj_inbox_max = 1).await;
    let h = human();
    w.ok(&h, "obj_space_create", json!({"slug": "scp", "key": "SCP"}))
        .await;
    for title in ["a", "b"] {
        let item = issue(&w, title).await;
        let out = w.ok(&h, "obj_wake", json!({"item": item["id"]})).await;
        assert_eq!(out["outcome"], "fresh");
    }
    let inbox = w.ok(&h, "obj_inbox", json!({})).await;
    let notifications = inbox["notifications"].as_array().unwrap();
    assert_eq!(notifications.len(), 1);
    assert_eq!(notifications[0]["summary"], "needs a fresh lane");
}

#[tokio::test]
async fn a_fresh_lane_review_skips_an_owner_who_lost_the_space_and_leaves_their_inbox_alone() {
    let w = with_limits(|l| l.obj_inbox_max = 1).await;
    let h = human();
    let bob = scp_objectives::ObjCaller {
        principal: "ep_bob".into(),
        kind: scp_objectives::ObjCallerKind::Human,
        steward: false,
        read_only: false,
    };
    for (slug, key) in [("scp", "SCP"), ("other", "OTH")] {
        w.ok(&h, "obj_space_create", json!({"slug": slug, "key": key}))
            .await;
        w.ok(
            &h,
            "obj_space_member",
            json!({"space": slug, "principal": "ep_bob", "role": "member"}),
        )
        .await;
    }
    let hidden = w
        .ok(
            &h,
            "obj_create",
            json!({"space": "scp", "kind": "issue", "title": "hidden", "owner": "ep_bob"}),
        )
        .await;
    w.ok(
        &h,
        "obj_create",
        json!({"space": "other", "kind": "issue", "title": "seen", "owner": "ep_bob"}),
    )
    .await;
    w.ok(
        &h,
        "obj_space_member",
        json!({"space": "scp", "principal": "ep_bob", "remove": true}),
    )
    .await;
    let out = w.ok(&h, "obj_wake", json!({"item": hidden["id"]})).await;
    assert_eq!(out["outcome"], "fresh");
    let inbox = w.ok(&bob, "obj_inbox", json!({})).await;
    assert_eq!(inbox["notifications"].as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn removing_a_relation_records_unrelated_on_both_ends_each_redacted_for_its_readers() {
    let (w, _) = World::seeded().await;
    let h = human();
    let bob = scp_objectives::ObjCaller {
        principal: "ep_bob".into(),
        kind: scp_objectives::ObjCallerKind::Human,
        steward: false,
        read_only: false,
    };
    w.ok(
        &h,
        "obj_space_create",
        json!({"slug": "other", "key": "OTH", "name": "O", "access": "private"}),
    )
    .await;
    w.ok(
        &h,
        "obj_space_member",
        json!({"space": "other", "principal": "ep_bob", "role": "member"}),
    )
    .await;
    let a = issue(&w, "a").await;
    let b = w
        .ok(
            &h,
            "obj_create",
            json!({"space": "other", "kind": "issue", "title": "b"}),
        )
        .await;
    let rel = w
        .ok(
            &h,
            "obj_put",
            json!({"type": "relation", "item": a["id"], "relation": "blocks", "to": b["id"]}),
        )
        .await;
    assert_eq!(
        w.ok(&bob, "obj_get", json!({"item": b["id"]})).await["blocked"],
        true
    );
    w.ok(&h, "obj_rm", json!({"type": "relation", "id": rel["id"]}))
        .await;
    assert_eq!(
        w.ok(&bob, "obj_get", json!({"item": b["id"]})).await["blocked"],
        false
    );
    let events = w
        .ok(
            &bob,
            "obj_events",
            json!({"space": "other", "item": b["id"]}),
        )
        .await;
    let gone = events["events"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["type"] == "unrelated")
        .cloned()
        .expect("an unrelated event on the destination");
    assert_eq!(
        gone["changes"]["relation"],
        json!({"from": {"type": "blocks", "from": {"hidden": true}}, "to": null})
    );
    assert_eq!(
        gone["summary"],
        "no longer blocked by an item you can't see"
    );
    let mine = w
        .ok(&h, "obj_events", json!({"space": "scp", "item": a["id"]}))
        .await;
    assert_eq!(
        mine["events"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|e| e["type"] == "unrelated")
            .count(),
        1
    );
}

fn with(view: &Value, key: &str, value: Value) -> Value {
    let mut out = view.clone();
    out[key] = value;
    out
}

async fn listing(w: &World, caller: &scp_objectives::ObjCaller, kind: &str, item: &Value) -> Value {
    let p = json!({"type": kind, "item": item["id"], "removed": true});
    w.ok(caller, "obj_records", p).await
}

#[tokio::test]
async fn records_removed_adds_an_items_removed_links_with_removed_at_and_their_entries() {
    let (w, _) = World::seeded().await;
    let h = human();
    let i = issue(&w, "i").await;
    let mut links = Vec::new();
    for n in 1..=3 {
        w.advance(1);
        let mut p = json!({"type": "link", "item": i["id"], "url": format!("https://x.test/{n}")});
        if n == 2 {
            p["external"] = json!({"tracker": {"id": "att-2"}});
        }
        links.push(w.ok(&h, "obj_put", p).await);
    }
    let (first, gone, last) = (&links[0], &links[1], &links[2]);
    w.advance(1000);
    let removed_at = json!(iso_ms(START + 1003));
    w.ok(&h, "obj_rm", json!({"type": "link", "id": gone["id"]}))
        .await;

    let live = json!({"type": "link", "item": i["id"]});
    let plain = w.ok(&h, "obj_records", live.clone()).await;
    assert_eq!(plain["records"], json!([first, last]));
    assert_eq!(
        plain.as_object().unwrap().keys().collect::<Vec<_>>(),
        ["records", "cursor", "principals"]
    );

    let all = listing(&w, &h, "link", &i).await;
    assert_eq!(
        all["records"],
        json!([first, with(gone, "removed_at", removed_at.clone()), last])
    );
    assert_eq!(all["removed"], true);
    assert!(all["records"][0].get("removed_at").is_none());

    let mut ids = Vec::new();
    let mut cursor = Value::Null;
    loop {
        let mut p = json!({"type": "link", "item": i["id"], "removed": true, "limit": 1});
        if !cursor.is_null() {
            p["cursor"] = cursor.clone();
        }
        let page = w.ok(&h, "obj_records", p).await;
        assert_eq!(page["records"].as_array().unwrap().len(), 1);
        ids.push(page["records"][0]["id"].clone());
        cursor = page["cursor"].clone();
        if cursor.is_null() {
            break;
        }
    }
    assert_eq!(
        ids,
        [first["id"].clone(), gone["id"].clone(), last["id"].clone()]
    );

    let entry = json!({"tracker": {"id": "att-9", "synced_version": "7"}});
    let p = json!({"type": "link", "id": gone["id"], "external": entry});
    w.ok(&h, "obj_put", p).await;
    let after = listing(&w, &h, "link", &i).await["records"][1].clone();
    assert_eq!(after["id"], gone["id"]);
    assert_eq!(after["removed_at"], removed_at);
    assert_eq!(after["external"], entry);
    let plain = w.ok(&h, "obj_records", live).await;
    assert_eq!(plain["records"], json!([first, last]));

    let again = json!({"type": "link", "item": i["id"], "url": "https://x.test/2"});
    w.ok(&h, "obj_put", again).await;
    let restored = listing(&w, &h, "link", &i).await["records"][1].clone();
    assert_eq!(restored["id"], gone["id"]);
    assert!(restored.get("removed_at").is_none());
}

#[tokio::test]
async fn records_removed_lists_a_removed_relation_from_either_end_and_hides_a_hidden_end() {
    let (w, _) = World::seeded().await;
    let h = human();
    w.ok(
        &h,
        "obj_space_create",
        json!({"slug": "priv", "key": "PRV"}),
    )
    .await;
    let member = w.agent("ep_a");
    w.ok(
        &h,
        "obj_space_member",
        json!({"space": "scp", "principal": "ep_a", "role": "member"}),
    )
    .await;
    let a = issue(&w, "a").await;
    let b = issue(&w, "b").await;
    let c = issue(&w, "c").await;
    let hidden = w
        .ok(
            &h,
            "obj_create",
            json!({"space": "priv", "kind": "issue", "title": "h"}),
        )
        .await;
    let entry = json!({"tracker": {"id": "rel-1"}});
    let p = json!({"type": "relation", "item": a["id"], "relation": "blocks", "to": b["id"], "external": entry});
    let blocks = w.ok(&h, "obj_put", p).await;
    w.advance(1);
    let p = json!({"type": "relation", "item": a["id"], "relation": "related", "to": c["id"]});
    let related = w.ok(&h, "obj_put", p).await;
    w.advance(1);
    let p = json!({"type": "relation", "item": a["id"], "relation": "related", "to": hidden["id"]});
    let secret = w.ok(&h, "obj_put", p).await;
    w.advance(1000);
    let removed_at = json!(iso_ms(START + 1002));
    for rel in [&blocks, &secret] {
        w.ok(&h, "obj_rm", json!({"type": "relation", "id": rel["id"]}))
            .await;
    }

    let live = json!({"type": "relation", "item": a["id"]});
    let plain = w.ok(&h, "obj_records", live).await;
    assert_eq!(plain["records"], json!([related]));
    let live = json!({"type": "relation", "item": b["id"]});
    let plain = w.ok(&h, "obj_records", live).await;
    assert_eq!(plain["records"], json!([]));

    let gone = with(&blocks, "removed_at", removed_at.clone());
    let from_a = listing(&w, &h, "relation", &a).await;
    assert_eq!(from_a["removed"], true);
    assert_eq!(
        from_a["records"],
        json!([
            gone,
            related,
            with(&secret, "removed_at", removed_at.clone())
        ])
    );
    let from_b = listing(&w, &h, "relation", &b).await;
    assert_eq!(
        from_b["records"],
        json!([with(&gone, "relation", json!("blocked_by"))])
    );
    assert_eq!(from_b["records"][0]["external"], entry);

    let seen = listing(&w, &member, "relation", &a).await;
    let ids: Vec<&Value> = seen["records"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| &r["id"])
        .collect();
    assert_eq!(ids, [&blocks["id"], &related["id"]]);

    let entry = json!({"tracker": {"id": "rel-2"}});
    let p = json!({"type": "relation", "id": blocks["id"], "external": entry});
    w.ok(&h, "obj_put", p).await;
    let after = listing(&w, &h, "relation", &b).await["records"][0].clone();
    assert_eq!(after["id"], blocks["id"]);
    assert_eq!(after["removed_at"], removed_at);
    assert_eq!(after["external"], entry);
}

#[tokio::test]
async fn records_refuse_removed_for_any_value_but_true_and_any_type_but_link_and_relation() {
    let (w, _) = World::seeded().await;
    let h = human();
    let i = w
        .ok(
            &h,
            "obj_create",
            json!({"space": "scp", "kind": "project", "title": "p"}),
        )
        .await;
    let refused = "removed is true, with type link or relation";
    for removed in [
        json!(false),
        json!(null),
        json!(1),
        json!("true"),
        json!({}),
    ] {
        for kind in ["link", "relation"] {
            let p = json!({"type": kind, "item": i["id"], "removed": removed});
            assert_eq!(message(&w, &h, "obj_records", p).await, refused);
        }
    }
    for kind in ["comment", "milestone", "update"] {
        let p = json!({"type": kind, "item": i["id"], "removed": true});
        assert_eq!(message(&w, &h, "obj_records", p).await, refused);
    }
    for kind in ["state", "label", "cycle", "view", "template"] {
        let p = json!({"type": kind, "space": "scp", "removed": true});
        assert_eq!(message(&w, &h, "obj_records", p).await, refused);
    }
    let p = json!({"type": "link", "item": "SCP-404", "removed": false});
    assert_eq!(w.code(&h, "obj_records", p).await, "invalid_params");
}
