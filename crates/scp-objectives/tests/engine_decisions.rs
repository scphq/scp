#![cfg(feature = "engine")]
mod support;

use scp_objectives::engine::{
    AskSent, ObjEndpointState, ObjEndpointStatus, ObjSql, SqlValue, js_slice, js_string, js_trim,
};
use scp_objectives::store::SqliteObjStore;
use scp_objectives::types::{ObjCaller, ObjCallerKind, ObjPrincipalKind, ObjPrincipalView};
use serde_json::{Value, json};
use support::*;

const DAY: i64 = 86_400_000;

/// `toMatchObject`: every key of `expected` is in `actual` with a matching value; arrays match element by element.
fn matches(actual: &Value, expected: &Value) -> bool {
    match (actual, expected) {
        (Value::Object(a), Value::Object(e)) => e
            .iter()
            .all(|(k, v)| a.get(k).is_some_and(|x| matches(x, v))),
        (Value::Array(a), Value::Array(e)) => {
            a.len() == e.len() && a.iter().zip(e).all(|(x, y)| matches(x, y))
        }
        (Value::Number(a), Value::Number(e)) => a.as_f64() == e.as_f64(),
        _ => actual == expected,
    }
}

#[track_caller]
fn assert_match(actual: &Value, expected: Value) {
    assert!(
        matches(actual, &expected),
        "{actual:#} does not match {expected:#}"
    );
}

fn ep(over: impl FnOnce(&mut ObjEndpointState)) -> ObjEndpointState {
    let mut s = ObjEndpointState {
        presence: "online".into(),
        status: None,
        status_at: None,
        revivable: false,
        wake: None,
        waking: false,
        declined: None,
        retired: false,
        stale: false,
        title: None,
        machine: None,
        harness: Some("claude-code".into()),
        session: Some("sess-1".into()),
        transcript: Some("/t/sess-1.jsonl".into()),
        cwd: None,
    };
    over(&mut s);
    s
}

fn set_ep(w: &World, id: &str, state: ObjEndpointState) {
    w.state.lock().unwrap().endpoints.insert(id.into(), state);
}

fn bob() -> ObjCaller {
    ObjCaller {
        principal: "ep_bob".into(),
        kind: ObjCallerKind::Human,
        steward: false,
        read_only: false,
    }
}

fn requests(w: &World) -> usize {
    w.state.lock().unwrap().requests.len()
}

fn clear_requests(w: &World) {
    w.state.lock().unwrap().requests.clear();
}

fn last_launch_token(w: &World) -> String {
    w.state
        .lock()
        .unwrap()
        .chats_started
        .last()
        .unwrap()
        .token
        .clone()
}

fn last_seed(w: &World) -> Value {
    let seed = w
        .state
        .lock()
        .unwrap()
        .chats_started
        .last()
        .unwrap()
        .seed
        .clone();
    serde_json::from_str::<Value>(&seed).unwrap()
}

async fn last_event(w: &World) -> Value {
    let seq = w.ok(&human(), "obj_spaces", json!({"space": "scp"})).await["spaces"][0]["seq"]
        .as_i64()
        .unwrap();
    w.ok(
        &human(),
        "obj_events",
        json!({"space": "scp", "after": seq - 1}),
    )
    .await["events"][0]
        .clone()
}

async fn item_events(w: &World, item: &Value) -> Vec<Value> {
    w.ok(
        &human(),
        "obj_events",
        json!({"space": "scp", "item": item["id"]}),
    )
    .await["events"]
        .as_array()
        .unwrap()
        .clone()
}

async fn add_member(w: &World, principal: &str) {
    w.ok(
        &human(),
        "obj_space_member",
        json!({"space": "scp", "principal": principal, "role": "member"}),
    )
    .await;
}

async fn remove_member(w: &World, principal: &str) {
    w.ok(
        &human(),
        "obj_space_member",
        json!({"space": "scp", "principal": principal, "remove": true}),
    )
    .await;
}

/// A space with a lead agent, its worker under it, and an issue the worker works on.
async fn lane() -> (World, ObjCaller, Value) {
    let (w, _) = World::seeded().await;
    w.agent("ep_lead");
    let worker = w.agent("ep_w");
    w.set_parent("ep_w", "ep_lead");
    w.ok(
        &human(),
        "obj_space_member",
        json!({"space": "scp", "principal": "ep_lead", "role": "member", "tree": true}),
    )
    .await;
    set_ep(&w, "ep_lead", ep(|_| {}));
    set_ep(
        &w,
        "ep_w",
        ep(|s| {
            s.presence = "hibernated".into();
            s.revivable = true;
        }),
    );
    let item = w
        .ok(
            &human(),
            "obj_create",
            json!({"space": "scp", "kind": "issue", "title": "decide", "agent": "ep_w"}),
        )
        .await;
    (w, worker, item)
}

/// A side chat bob started on the item, made ready by its launcher.
async fn ready_chat(w: &World, item: &Value) -> (Value, ObjCaller) {
    let chat = w
        .ok(&bob(), "obj_chat_start", json!({"item": item["id"]}))
        .await;
    let handle = format!("ep_{}", chat["endpoint"].as_str().unwrap());
    let launcher = w.agent(&handle);
    set_ep(w, &handle, ep(|_| {}));
    w.ok(
        &launcher,
        "obj_chat_state",
        json!({"chat": chat["id"], "state": "ready", "token": last_launch_token(w)}),
    )
    .await;
    (chat, launcher)
}

#[tokio::test]
async fn cycles_are_created_ahead_roll_unfinished_issues_over_and_keep_history() {
    let (w, _) = World::seeded().await;
    w.ok(
        &human(),
        "obj_space_update",
        json!({"space": "scp", "set": {"cycles": {"weeks": 1, "starts_on": "2026-12-07"}}}),
    )
    .await;
    let cycles = w
        .ok(
            &human(),
            "obj_records",
            json!({"type": "cycle", "space": "scp"}),
        )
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
            &human(),
            "obj_create",
            json!({"space": "scp", "kind": "issue", "title": "x", "cycle": cycles[0]["id"], "estimate": 2}),
        )
        .await;
    w.ok(
        &human(),
        "obj_create",
        json!({"space": "scp", "kind": "issue", "title": "y", "cycle": cycles[0]["id"], "state": "done"}),
    )
    .await;
    let current = w
        .ok(
            &human(),
            "obj_items",
            json!({"space": "scp", "filter": "cycle:current"}),
        )
        .await;
    assert_eq!(current["items"].as_array().unwrap().len(), 2);
    w.advance(7 * DAY);
    assert_eq!(
        w.ok(&human(), "obj_get", json!({"item": i["id"]})).await["cycle"],
        cycles[1]["id"]
    );
    let past = w
        .ok(
            &human(),
            "obj_records",
            json!({"type": "cycle", "space": "scp"}),
        )
        .await["records"][0]
        .clone();
    assert_match(&past, json!({"status": "past"}));
    assert!(!past["rollup"]["history"].as_array().unwrap().is_empty());
}

#[tokio::test]
async fn a_past_cycle_keeps_its_numbers_history_repeats_quiet_days_and_scope_added_counts_additions()
 {
    let (w, _) = World::seeded().await;
    w.ok(
        &human(),
        "obj_space_update",
        json!({"space": "scp", "set": {"cycles": {"weeks": 1, "starts_on": "2026-12-07"}}}),
    )
    .await;
    let cur = w
        .ok(
            &human(),
            "obj_records",
            json!({"type": "cycle", "space": "scp"}),
        )
        .await["records"][0]
        .clone();
    w.ok(
        &human(),
        "obj_create",
        json!({"space": "scp", "kind": "issue", "title": "done", "cycle": cur["id"], "state": "done"}),
    )
    .await;
    let open = w
        .ok(
            &human(),
            "obj_create",
            json!({"space": "scp", "kind": "issue", "title": "open", "cycle": cur["id"], "estimate": 4}),
        )
        .await;
    w.ok(
        &human(),
        "obj_update",
        json!({"item": open["id"], "set": {"estimate": 1}}),
    )
    .await;
    w.advance(2 * DAY);
    w.ok(&human(), "obj_get", json!({"item": open["id"]})).await;
    w.advance(5 * DAY);
    w.ok(&human(), "obj_get", json!({"item": open["id"]})).await;
    let past = w
        .ok(
            &human(),
            "obj_records",
            json!({"type": "cycle", "space": "scp"}),
        )
        .await["records"][0]
        .clone();
    assert_match(
        &past["rollup"],
        json!({"issues": 2, "completed": 1, "scope_added": 5}),
    );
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
async fn idempotent_calls_version_conflicts_batches_and_credential_refusal() {
    let (w, _) = World::seeded().await;
    let a = w
        .ok(
            &human(),
            "obj_create",
            json!({"space": "scp", "kind": "issue", "title": "a", "client_id": "c1"}),
        )
        .await;
    let again = w
        .ok(
            &human(),
            "obj_create",
            json!({"space": "scp", "kind": "issue", "title": "a", "client_id": "c1"}),
        )
        .await;
    assert_eq!(again["id"], a["id"]);
    assert_eq!(
        w.code(
            &human(),
            "obj_update",
            json!({"item": a["id"], "if_version": 7, "set": {"title": "b"}})
        )
        .await,
        "conflict"
    );
    let r = w
        .ok(
            &human(),
            "obj_batch",
            json!({"ops": [
                {"method": "obj_create", "params": {"space": "scp", "kind": "project", "title": "p"}},
                {"method": "obj_create", "params": {"parent": "$0", "kind": "issue", "title": "child"}},
            ]}),
        )
        .await;
    assert_eq!(r["results"][1]["parent"], r["results"][0]["id"]);
    let count = || async {
        w.ok(
            &human(),
            "obj_items",
            json!({"space": "scp", "count": true}),
        )
        .await["total"]
            .clone()
    };
    let before = count().await;
    let failed = w
        .call(
            &human(),
            "obj_batch",
            json!({"ops": [
                {"method": "obj_create", "params": {"space": "scp", "kind": "issue", "title": "rolled back"}},
                {"method": "obj_create", "params": {"space": "scp", "kind": "nope", "title": "x"}},
            ]}),
        )
        .await
        .unwrap_err();
    assert_eq!(failed.code.as_str(), "invalid_params");
    assert!(failed.message.starts_with("op 1: "));
    assert_eq!(failed.detail.unwrap()["op"], json!(1));
    assert_eq!(count().await, before);
    assert_eq!(
        w.code(
            &human(),
            "obj_create",
            json!({"space": "scp", "kind": "issue", "title": "key scp_t_secret"})
        )
        .await,
        "secret_refused"
    );
}

#[tokio::test]
async fn batch_refs_and_limits_are_checked_per_op() {
    let (w, _) = World::seeded().await;
    let e = w
        .call(
            &human(),
            "obj_batch",
            json!({"ops": [{"method": "obj_create", "params": {"parent": "$3", "kind": "issue", "title": "x"}}]}),
        )
        .await
        .unwrap_err();
    assert_eq!(e.message, "op 0: $3 refers to an op that has not run");
    let e = w
        .call(
            &human(),
            "obj_batch",
            json!({"ops": [
                {"method": "obj_create", "params": {"space": "scp", "kind": "project", "title": "p"}},
                {"method": "obj_create", "params": {"parent": "$0.nope", "kind": "issue", "title": "x"}},
            ]}),
        )
        .await
        .unwrap_err();
    assert_eq!(e.message, "op 1: $0.nope names no field of that result");
    assert_eq!(
        w.code(&human(), "obj_batch", json!({"ops": []})).await,
        "invalid_params"
    );
    let ops: Vec<Value> = (0..101)
        .map(|_| json!({"method": "obj_create", "params": {}}))
        .collect();
    assert_eq!(
        w.code(&human(), "obj_batch", json!({ "ops": ops })).await,
        "too_large"
    );
    assert_eq!(
        w.code(
            &human(),
            "obj_batch",
            json!({"ops": [{"method": "obj_get", "params": {}}]})
        )
        .await,
        "invalid_params"
    );
}

#[tokio::test]
async fn batched_creates_keep_their_client_id_idempotency() {
    let (w, _) = World::seeded().await;
    let op = json!({"method": "obj_create", "params": {"space": "scp", "kind": "issue", "title": "once", "client_id": "b1"}});
    let first = w
        .ok(&human(), "obj_batch", json!({"ops": [op.clone()]}))
        .await["results"][0]
        .clone();
    let second = w.ok(&human(), "obj_batch", json!({ "ops": [op] })).await;
    assert_eq!(second["results"][0]["id"], first["id"]);
}

#[tokio::test]
async fn a_released_item_keeps_its_lane_as_last_agent_and_wakes_it_not_the_parent() {
    let (w, _, item) = lane().await;
    w.ok(&human(), "obj_release", json!({"agent": "ep_w"}))
        .await;
    assert_match(
        &w.ok(&human(), "obj_get", json!({"item": item["id"]})).await,
        json!({"agent": "ep_lead", "last_agent": "ep_w"}),
    );
    assert_eq!(
        w.obj
            .wake_target(None, Some("ep_lead"), Some("ep_w"))
            .await
            .unwrap()
            .as_deref(),
        Some("ep_w")
    );
    clear_requests(&w);
    let woke = w
        .ok(
            &human(),
            "obj_wake",
            json!({"item": item["id"], "note": "look again"}),
        )
        .await;
    assert_match(&woke, json!({"outcome": "waking", "target": "ep_w"}));
    let req = w.state.lock().unwrap().requests[0].clone();
    assert_eq!(req.to, "ep_w");
    assert_eq!(req.kind, "request");
    assert_eq!(req.via.as_deref(), Some("local/#obj.scp.1"));
    assert_eq!(req.obj.unwrap().kind.as_str(), "woke");
    assert!(req.text.contains("look again"));
    let limited = w
        .call(&human(), "obj_wake", json!({"item": item["id"]}))
        .await
        .unwrap_err();
    assert_eq!(limited.code.as_str(), "rate_limited");
    assert_eq!(limited.retry_after_s, Some(60));
}

#[tokio::test]
async fn a_retired_current_agent_hands_the_wake_target_back_to_the_previous_agent() {
    let (w, _) = World::seeded().await;
    let h = human();
    for a in ["ep_a", "ep_b"] {
        w.agent(a);
        set_ep(&w, a, ep(|_| {}));
        add_member(&w, a).await;
    }
    let item = w
        .ok(
            &h,
            "obj_create",
            json!({"space": "scp", "kind": "issue", "title": "t", "agent": "ep_a"}),
        )
        .await;
    for set in [json!({"agent": "ep_b"}), json!({"state": "done"})] {
        w.ok(&h, "obj_update", json!({"item": item["id"], "set": set}))
            .await;
    }
    let target = |v: Value| v["agent"]["principal"]["id"].clone();
    assert_eq!(
        target(w.ok(&h, "obj_context", json!({"item": item["id"]})).await),
        "ep_b"
    );
    set_ep(&w, "ep_b", ep(|s| s.retired = true));
    assert_eq!(
        target(w.ok(&h, "obj_context", json!({"item": item["id"]})).await),
        "ep_a"
    );
    w.state.lock().unwrap().requests.clear();
    let out = w.ok(&h, "obj_wake", json!({"item": item["id"]})).await;
    assert_eq!(out["outcome"], "live");
    assert_eq!(out["target"], "ep_a");
    let to: Vec<String> = w
        .state
        .lock()
        .unwrap()
        .requests
        .iter()
        .map(|r| r.to.clone())
        .collect();
    assert_eq!(to, ["ep_a"]);
}

#[tokio::test]
async fn an_unwakeable_lane_gets_a_fresh_lane_from_the_nearest_live_ancestor_agent() {
    let (w, _, _) = lane().await;
    let p = w
        .ok(
            &human(),
            "obj_create",
            json!({"space": "scp", "kind": "project", "title": "lane", "agent": "ep_lead"}),
        )
        .await;
    let i = w
        .ok(
            &human(),
            "obj_create",
            json!({"parent": p["id"], "kind": "issue", "title": "x", "agent": "ep_w"}),
        )
        .await;
    set_ep(
        &w,
        "ep_w",
        ep(|s| {
            s.presence = "offline".into();
            s.retired = true;
        }),
    );
    clear_requests(&w);
    assert_match(
        &w.ok(&human(), "obj_wake", json!({"item": i["id"]})).await,
        json!({"outcome": "fresh", "to": "ep_lead"}),
    );
    assert!(
        w.state.lock().unwrap().requests[0]
            .text
            .contains("needs a fresh lane")
    );
}

#[tokio::test]
async fn an_unwakeable_lane_with_no_live_ancestor_tells_the_owner() {
    let (w, _, item) = lane().await;
    set_ep(
        &w,
        "ep_w",
        ep(|s| {
            s.retired = true;
        }),
    );
    let out = w
        .ok(&human(), "obj_wake", json!({"item": item["id"]}))
        .await;
    assert_eq!(out, json!({"outcome": "fresh", "target": "ep_w"}));
    let inbox = w.ok(&human(), "obj_inbox", json!({})).await;
    assert!(
        inbox["notifications"]
            .as_array()
            .unwrap()
            .iter()
            .any(|n| n["reason"] == "review" && n["summary"] == "needs a fresh lane")
    );
    assert_eq!(
        w.code(
            &human(),
            "obj_wake",
            json!({"item": item["id"], "fresh": false})
        )
        .await,
        "invalid_params"
    );
}

#[tokio::test]
async fn implicit_wakes_a_send_back_a_mention_and_a_pr_signal_and_guests_may_not_wake() {
    let (w, _, item) = lane().await;
    w.ok(
        &human(),
        "obj_update",
        json!({"item": item["id"], "set": {"state": "in_review"}}),
    )
    .await;
    clear_requests(&w);
    w.ok(
        &human(),
        "obj_update",
        json!({"item": item["id"], "set": {"state": "todo"}}),
    )
    .await;
    {
        let s = w.state.lock().unwrap();
        assert_eq!(s.requests.len(), 1);
        assert!(s.requests[0].text.contains("sent back"));
    }
    w.advance(61_000);
    w.ok(
        &human(),
        "obj_put",
        json!({"type": "comment", "item": item["id"], "body": "@w please redo"}),
    )
    .await;
    assert_eq!(requests(&w), 2);
    w.advance(61_000);
    w.ok(
        &human(),
        "obj_put",
        json!({"type": "link", "item": item["id"], "url": "https://example.com/pr/9", "kind": "pr", "meta": {"checks": "fail"}, "signal": "check_failed"}),
    )
    .await;
    assert_eq!(requests(&w), 3);
    w.ok(
        &human(),
        "obj_space_member",
        json!({"space": "scp", "principal": "ep_bob", "role": "guest"}),
    )
    .await;
    assert_eq!(
        w.code(&bob(), "obj_wake", json!({"item": item["id"]}))
            .await,
        "scope_refused"
    );
}

#[tokio::test]
async fn the_decision_context_gathers_the_open_question_the_last_handback_prs_activity_and_related_items()
 {
    let (w, worker, item) = lane().await;
    let blocker = w
        .ok(
            &human(),
            "obj_create",
            json!({"space": "scp", "kind": "issue", "title": "blocker"}),
        )
        .await;
    w.ok(
        &human(),
        "obj_put",
        json!({"type": "relation", "item": blocker["id"], "relation": "blocks", "to": item["id"]}),
    )
    .await;
    w.ok(
        &worker,
        "obj_put",
        json!({"type": "comment", "item": item["id"], "kind": "handback", "body": "did half"}),
    )
    .await;
    w.ok(
        &worker,
        "obj_put",
        json!({"type": "comment", "item": item["id"], "kind": "question", "body": "A or B?"}),
    )
    .await;
    w.ok(
        &worker,
        "obj_put",
        json!({"type": "link", "item": item["id"], "url": "https://example.com/pr/1", "kind": "pr", "meta": {"checks": "fail", "review": "pending"}}),
    )
    .await;
    let ctx = w
        .ok(
            &human(),
            "obj_get",
            json!({"item": item["id"], "view": "decision"}),
        )
        .await;
    assert_match(
        &ctx,
        json!({
            "question": {"text": "A or B?", "kind": "question", "by": "ep_w"},
            "last_update": {"kind": "handback", "text": "did half"},
            "checks_failing": 1,
            "review_pending": 1,
            "agent": {"wakeable": "sleeping", "hibernated": true},
        }),
    );
    let relations: Vec<&str> = ctx["related"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["relation"].as_str().unwrap())
        .collect();
    assert_eq!(relations, ["blocked_by"]);
    w.ok(
        &human(),
        "obj_put",
        json!({"type": "comment", "item": item["id"], "body": "B"}),
    )
    .await;
    assert_eq!(
        w.ok(&human(), "obj_context", json!({"item": item["id"]}))
            .await["question"],
        Value::Null
    );
}

#[tokio::test]
async fn the_decision_context_reads_a_blocked_status_and_checks_its_limits() {
    let (w, _, item) = lane().await;
    set_ep(
        &w,
        "ep_w",
        ep(|s| {
            s.status = Some(ObjEndpointStatus {
                state: "blocked".into(),
                note: "need a key".into(),
            });
            s.status_at = Some("2026-12-09T12:00:00.000Z".into());
        }),
    );
    let ctx = w
        .ok(&human(), "obj_context", json!({"item": item["id"]}))
        .await;
    assert_match(
        &ctx["question"],
        json!({"text": "need a key", "kind": "status", "by": "ep_w", "at": "2026-12-09T12:00:00.000Z"}),
    );
    assert_match(
        &ctx["agent"],
        json!({"presence": "online", "status": {"state": "blocked", "note": "need a key"}, "wakeable": "awake"}),
    );
    assert_eq!(
        w.code(
            &human(),
            "obj_context",
            json!({"item": item["id"], "events": 0})
        )
        .await,
        "invalid_params"
    );
    assert_eq!(
        w.code(
            &human(),
            "obj_context",
            json!({"item": item["id"], "related": 51})
        )
        .await,
        "invalid_params"
    );
}

#[tokio::test]
async fn an_ask_is_a_comment_the_host_sends_and_the_reply_is_stored_as_its_answer() {
    let (w, _, item) = lane().await;
    let r = w
        .ok(
            &human(),
            "obj_ask",
            json!({"item": item["id"], "text": "status?"}),
        )
        .await;
    assert_match(
        &r,
        json!({
            "ask": {"kind": "ask", "body": "status?"},
            "pending": true,
            "send": {"to": "ep_w", "thread": format!("obj:{}", item["id"].as_str().unwrap())},
        }),
    );
    let ask_id = r["ask"]["id"].as_str().unwrap().to_owned();
    w.obj
        .host_ask_sent(
            &ask_id,
            AskSent::Sent {
                message: "msg_1".into(),
                to: None,
            },
        )
        .await
        .unwrap();
    assert!(
        !w.obj
            .host_answered("msg_1", "ep_lead", "not me")
            .await
            .unwrap()
    );
    assert!(
        w.obj
            .host_answered("msg_1", "ep_w", "halfway")
            .await
            .unwrap()
    );
    let answer = w.obj.ask_answer(&human(), &ask_id).await.unwrap().unwrap();
    assert_match(
        &answer,
        json!({"kind": "answer", "body": "halfway", "author": "ep_w", "reply_to": ask_id}),
    );
    let stranger = ObjCaller {
        principal: "ep_x".into(),
        kind: ObjCallerKind::Human,
        steward: false,
        read_only: false,
    };
    assert!(
        w.obj
            .ask_answer(&stranger, &ask_id)
            .await
            .unwrap()
            .is_none()
    );
    let events = w.ok(&human(), "obj_events", json!({"space": "scp"})).await;
    assert!(
        events["events"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["type"] == "answered")
    );
    let refused = w
        .ok(
            &human(),
            "obj_ask",
            json!({"item": item["id"], "text": "again?"}),
        )
        .await;
    let refused_id = refused["ask"]["id"].as_str().unwrap().to_owned();
    w.obj
        .host_ask_sent(
            &refused_id,
            AskSent::Failed {
                error: "inbox_full".into(),
            },
        )
        .await
        .unwrap();
    let comments = w
        .ok(
            &human(),
            "obj_records",
            json!({"type": "comment", "item": item["id"]}),
        )
        .await;
    let found = comments["records"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["id"] == refused_id.as_str())
        .unwrap()
        .clone();
    assert_match(&found, json!({"error": "inbox_full"}));
}

#[tokio::test]
async fn an_ask_needs_an_agent_with_an_address_and_a_reach() {
    let (w, _, _) = lane().await;
    let bare = w
        .ok(
            &human(),
            "obj_create",
            json!({"space": "scp", "kind": "issue", "title": "nobody"}),
        )
        .await;
    assert_eq!(
        w.code(
            &human(),
            "obj_ask",
            json!({"item": bare["id"], "text": "hi"})
        )
        .await,
        "invalid_params"
    );
    let other = w.agent("ep_other");
    add_member(&w, "ep_other").await;
    let item = w
        .ok(
            &human(),
            "obj_create",
            json!({"space": "scp", "kind": "issue", "title": "x", "agent": "ep_w"}),
        )
        .await;
    assert_eq!(
        w.code(&other, "obj_ask", json!({"item": item["id"], "text": "hi"}))
            .await,
        "scope_refused"
    );
    w.state.lock().unwrap().principals.insert(
        "ep_w".into(),
        ObjPrincipalView {
            id: "ep_w".into(),
            kind: ObjPrincipalKind::Agent,
            address: None,
            name: "w".into(),
            presence: None,
            harness: None,
            status: None,
        },
    );
    assert_eq!(
        w.code(
            &human(),
            "obj_ask",
            json!({"item": item["id"], "text": "hi"})
        )
        .await,
        "invalid_params"
    );
}

#[tokio::test]
async fn a_side_chat_forks_the_lanes_session_for_its_human_owner_only_and_expires_with_retention() {
    let (w, _, item) = lane().await;
    add_member(&w, "ep_bob").await;
    let lead = w.agent("ep_lead");
    assert_eq!(
        w.code(&lead, "obj_chat_start", json!({"item": item["id"]}))
            .await,
        "scope_refused"
    );
    let chat = w
        .ok(&bob(), "obj_chat_start", json!({"item": item["id"]}))
        .await;
    let handle = chat["endpoint"].as_str().unwrap().to_owned();
    assert!(handle.starts_with("chat-"));
    assert_match(
        &chat,
        json!({"state": "starting", "mode": "fork", "harness": "claude-code"}),
    );
    {
        let s = w.state.lock().unwrap();
        let started = &s.chats_started[0];
        assert_eq!(started.chat, chat["id"].as_str().unwrap());
        assert_eq!(started.session.as_deref(), Some("sess-1"));
        assert_eq!(started.mode, "fork");
    }
    set_ep(
        &w,
        "ep_w",
        ep(|s| {
            s.harness = Some("codex".into());
        }),
    );
    assert_eq!(
        w.code(
            &bob(),
            "obj_chat_start",
            json!({"item": item["id"], "mode": "fork"})
        )
        .await,
        "invalid_params"
    );
    let launcher_id = format!("ep_{handle}");
    set_ep(&w, &launcher_id, ep(|_| {}));
    let launcher = w.agent(&launcher_id);
    assert_eq!(
        w.code(
            &launcher,
            "obj_chat_state",
            json!({"chat": chat["id"], "state": "ready", "token": "forged"})
        )
        .await,
        "not_found"
    );
    let token = w.state.lock().unwrap().chats_started[0].token.clone();
    w.ok(
        &launcher,
        "obj_chat_state",
        json!({"chat": chat["id"], "state": "ready", "token": token}),
    )
    .await;
    let turn = w
        .ok(
            &bob(),
            "obj_chat_send",
            json!({"chat": chat["id"], "text": "why B?"}),
        )
        .await;
    w.obj
        .host_chat_sent(chat["id"].as_str().unwrap(), turn["seq"].as_f64().unwrap())
        .await
        .unwrap();
    w.ok(
        &launcher,
        "obj_chat_reply",
        json!({"chat": chat["id"], "text": "because"}),
    )
    .await;
    let froms: Vec<Value> = w
        .ok(&bob(), "obj_chat_messages", json!({"chat": chat["id"]}))
        .await["messages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["from"].clone())
        .collect();
    assert_eq!(froms, [json!("human"), json!("chat")]);
    assert_eq!(
        w.code(&lead, "obj_chat_messages", json!({"chat": chat["id"]}))
            .await,
        "not_found"
    );
    let listed = w.ok(&lead, "obj_chats", json!({"item": item["id"]})).await;
    assert!(listed["chats"][0].get("endpoint").is_none());
    let ended = w
        .ok(
            &bob(),
            "obj_chat_end",
            json!({"chat": chat["id"], "post": {"kind": "decision", "text": "go with B"}}),
        )
        .await;
    assert_match(
        &ended,
        json!({"state": "ended", "posted": {"kind": "decision"}}),
    );
    w.advance(31 * DAY);
    w.obj.sweep_chats().await.unwrap();
    assert_eq!(
        w.ok(&bob(), "obj_chat_messages", json!({"chat": chat["id"]}))
            .await["messages"],
        json!([])
    );
}

#[tokio::test]
async fn a_throttled_implicit_wake_holds_back_the_events_message_and_counts_against_the_callers_hourly_wakes()
 {
    let (w, _, item) = lane().await;
    w.ok(
        &human(),
        "obj_put",
        json!({"type": "comment", "item": item["id"], "body": "@w first"}),
    )
    .await;
    let before = requests(&w);
    w.state.lock().unwrap().delivered.clear();
    w.ok(
        &human(),
        "obj_put",
        json!({"type": "comment", "item": item["id"], "body": "@w second"}),
    )
    .await;
    assert_eq!(requests(&w), before);
    assert!(
        !w.state
            .lock()
            .unwrap()
            .delivered
            .iter()
            .any(|d| d.to.iter().any(|t| t == "ep_w"))
    );
    assert_match(
        &last_event(&w).await,
        json!({"type": "woke", "changes": {"wake": {"to": {"outcome": "throttled"}}}}),
    );
    for n in 0..61 {
        let it = w
            .ok(
                &human(),
                "obj_create",
                json!({"space": "scp", "kind": "issue", "title": format!("x{n}"), "agent": "ep_w"}),
            )
            .await;
        w.ok(
            &human(),
            "obj_update",
            json!({"item": it["id"], "set": {"state": "in_review"}}),
        )
        .await;
        w.ok(
            &human(),
            "obj_update",
            json!({"item": it["id"], "set": {"state": "todo"}}),
        )
        .await;
    }
    assert_match(
        &last_event(&w).await,
        json!({"type": "woke", "changes": {"wake": {"to": {"outcome": "throttled"}}}}),
    );
}

#[tokio::test]
async fn a_pr_signal_reaches_an_online_agent_and_a_gone_lane_gets_a_fresh_lane() {
    let (w, _, item) = lane().await;
    set_ep(&w, "ep_w", ep(|_| {}));
    let n = requests(&w);
    w.ok(
        &human(),
        "obj_put",
        json!({"type": "link", "item": item["id"], "url": "https://example.com/pr/2", "kind": "pr", "signal": "review"}),
    )
    .await;
    assert_eq!(requests(&w), n + 1);
    assert_eq!(
        w.obj
            .wake_target(None, Some("ep_lead"), Some("ep_deleted"))
            .await
            .unwrap()
            .as_deref(),
        Some("ep_lead")
    );
    w.agent("ep_deleted");
    add_member(&w, "ep_deleted").await;
    let gone = w
        .ok(
            &human(),
            "obj_create",
            json!({"space": "scp", "kind": "issue", "title": "gone lane", "agent": "ep_deleted"}),
        )
        .await;
    w.ok(
        &human(),
        "obj_release",
        json!({"agent": "ep_deleted", "to": "ep_lead"}),
    )
    .await;
    w.state.lock().unwrap().principals.insert(
        "ep_deleted".into(),
        ObjPrincipalView {
            id: "ep_deleted".into(),
            kind: ObjPrincipalKind::Agent,
            address: None,
            name: "deleted".into(),
            presence: None,
            harness: None,
            status: None,
        },
    );
    assert_match(
        &w.ok(&human(), "obj_get", json!({"item": gone["id"]})).await,
        json!({"agent": "ep_lead", "last_agent": "ep_deleted"}),
    );
    let gone_id = gone["id"].as_str().unwrap();
    let target = || async {
        w.obj
            .wake_target(Some(gone_id), Some("ep_lead"), Some("ep_deleted"))
            .await
            .unwrap()
    };
    assert_eq!(target().await.as_deref(), Some("ep_deleted"));
    add_member(&w, "ep_bob").await;
    w.ok(
        &human(),
        "obj_update",
        json!({"item": gone["id"], "set": {"owner": "ep_bob"}}),
    )
    .await;
    assert_eq!(target().await.as_deref(), Some("ep_deleted"));
}

#[tokio::test]
async fn the_decision_context_finds_an_old_question_reflects_upkeep_and_a_chat_seed_stops_at_its_event()
 {
    let (w, worker, item) = lane().await;
    w.advance(1000);
    w.ok(
        &worker,
        "obj_put",
        json!({"type": "comment", "item": item["id"], "kind": "question", "body": "old question"}),
    )
    .await;
    for n in 0..205 {
        w.ok(
            &worker,
            "obj_put",
            json!({"type": "comment", "item": item["id"], "body": format!("note {n}")}),
        )
        .await;
    }
    assert_match(
        &w.ok(&human(), "obj_context", json!({"item": item["id"]}))
            .await["question"],
        json!({"text": "old question"}),
    );
    add_member(&w, "ep_bob").await;
    assert_eq!(
        w.code(
            &bob(),
            "obj_chat_start",
            json!({"item": item["id"], "at": 99999})
        )
        .await,
        "invalid_params"
    );
    let first = item_events(&w, &item).await[0]["seq"].as_i64().unwrap();
    w.ok(
        &human(),
        "obj_update",
        json!({"item": item["id"], "set": {"title": "renamed", "priority": "urgent"}}),
    )
    .await;
    w.ok(
        &bob(),
        "obj_chat_start",
        json!({"item": item["id"], "at": first}),
    )
    .await;
    let seed = last_seed(&w);
    let ctx = &seed["context"];
    assert!(
        ctx["activity"]
            .as_array()
            .unwrap()
            .iter()
            .all(|e| e["seq"].as_i64().unwrap() <= first)
    );
    assert_eq!(ctx["question"], Value::Null);
    assert_match(&ctx["item"], json!({"title": "decide", "priority": 0}));
    assert_eq!(ctx["related"], json!([]));
    assert!(ctx["item"].get("comments_count").is_none());
    assert!(ctx["item"].get("version").is_none());
    assert_match(ctx, json!({"reason": null, "chats": []}));
    assert!(ctx["agent"].is_null() || ctx["agent"].get("presence").is_none());
    assert_eq!(seed["at_seq"], json!(first));
}

#[tokio::test]
async fn chat_readers_lose_access_idle_chats_stop_launcher_exits_end_or_fail_and_retention_purges()
{
    let (w, _, item) = lane().await;
    add_member(&w, "ep_bob").await;
    let chat = w
        .ok(&bob(), "obj_chat_start", json!({"item": item["id"]}))
        .await;
    let id = chat["id"].as_str().unwrap();
    assert!(w.obj.chat_reader(&bob(), id).await.unwrap());
    remove_member(&w, "ep_bob").await;
    assert!(!w.obj.chat_reader(&bob(), id).await.unwrap());
    add_member(&w, "ep_bob").await;
    w.obj
        .host_chat_failed(id, "the launcher exited 1", false)
        .await
        .unwrap();
    assert_match(
        &w.ok(&bob(), "obj_chats", json!({"item": item["id"]})).await["chats"][0],
        json!({"state": "failed", "reason": "the launcher exited 1"}),
    );
    let idle = w
        .ok(&bob(), "obj_chat_start", json!({"item": item["id"]}))
        .await;
    let idle_id = idle["id"].as_str().unwrap().to_owned();
    w.advance(7 * 3_600_000);
    w.obj.sweep_chats().await.unwrap();
    assert!(w.state.lock().unwrap().chats_ended.contains(&idle_id));
    w.ok(
        &human(),
        "obj_space_update",
        json!({"space": "scp", "set": {"settings": {"chat_retention_days": 1}}}),
    )
    .await;
    w.advance(2 * DAY);
    w.obj.sweep_chats().await.unwrap();
    assert!(
        w.state
            .lock()
            .unwrap()
            .purged
            .contains(&format!("chat:{idle_id}"))
    );
}

#[tokio::test]
async fn the_hosts_report_methods_are_the_hosts_alone_and_never_batched() {
    let (w, _, _) = lane().await;
    assert_eq!(
        w.code(
            &human(),
            "obj_ask_sent",
            json!({"comment": "c", "message": "m"})
        )
        .await,
        "unauthorized"
    );
    assert_eq!(
        w.code(
            &human(),
            "obj_batch",
            json!({"ops": [{"method": "obj_answered", "params": {"message": "m", "from": "x"}}]})
        )
        .await,
        "invalid_params"
    );
}

#[tokio::test]
async fn a_retried_ask_returns_its_first_result_marked_duplicate_and_an_ask_cannot_run_in_a_batch()
{
    let (w, _, item) = lane().await;
    set_ep(&w, "ep_w", ep(|_| {}));
    let first = w
        .ok(
            &human(),
            "obj_ask",
            json!({"item": item["id"], "text": "A or B?", "client_id": "ask-1"}),
        )
        .await;
    assert!(first.get("send").is_some());
    let ask_id = first["ask"]["id"].as_str().unwrap();
    w.obj
        .host_ask_sent(
            ask_id,
            AskSent::Sent {
                message: "msg_1".into(),
                to: None,
            },
        )
        .await
        .unwrap();
    w.obj
        .host_idem_store(
            "ep_human",
            "ask-1",
            json!({"ask": first["ask"], "message": "msg_1", "pending": true}),
        )
        .await
        .unwrap();
    assert_match(
        &w.ok(
            &human(),
            "obj_ask",
            json!({"item": item["id"], "text": "A or B?", "client_id": "ask-1"}),
        )
        .await,
        json!({"duplicate": true, "message": "msg_1"}),
    );
    assert_eq!(
        w.code(
            &human(),
            "obj_batch",
            json!({"ops": [{"method": "obj_ask", "params": {"item": item["id"], "text": "x"}}]})
        )
        .await,
        "invalid_params"
    );
}

#[tokio::test]
async fn a_launcher_reports_its_exit_with_the_launch_token_and_a_forgotten_turn_can_be_sent_again()
{
    let (w, _, item) = lane().await;
    add_member(&w, "ep_bob").await;
    let (chat, _) = ready_chat(&w, &item).await;
    let token = last_launch_token(&w);
    let turn = w
        .ok(
            &bob(),
            "obj_chat_send",
            json!({"chat": chat["id"], "text": "why?", "client_id": "t1"}),
        )
        .await;
    let id = chat["id"].as_str().unwrap();
    w.obj
        .host_chat_unsend(id, turn["seq"].as_f64().unwrap())
        .await
        .unwrap();
    w.obj
        .host_idem_store("ep_bob", "t1", Value::Null)
        .await
        .unwrap();
    let again = w
        .ok(
            &bob(),
            "obj_chat_send",
            json!({"chat": chat["id"], "text": "why?", "client_id": "t1"}),
        )
        .await;
    assert!(again.get("duplicate").is_none());
    assert_eq!(again["seq"], json!(turn["seq"].as_i64().unwrap() + 1));
    assert_eq!(
        w.code(
            &human(),
            "obj_chat_state",
            json!({"chat": chat["id"], "state": "failed", "token": "forged", "clean": true})
        )
        .await,
        "not_found"
    );
    w.ok(
        &human(),
        "obj_chat_state",
        json!({"chat": chat["id"], "state": "failed", "reason": "the launcher exited", "token": token, "clean": true}),
    )
    .await;
    assert_match(
        &w.ok(&bob(), "obj_chats", json!({"item": item["id"]})).await["chats"][0],
        json!({"id": chat["id"], "state": "ended"}),
    );
}

#[tokio::test]
async fn a_noop_update_and_a_chat_turn_under_a_client_id_answer_nothing_once_the_caller_lost_the_space()
 {
    let (w, _, item) = lane().await;
    add_member(&w, "ep_bob").await;
    let short = w.ok(&human(), "obj_get", json!({"item": item["id"]})).await["short_id"].clone();
    w.ok(
        &bob(),
        "obj_update",
        json!({"item": short, "set": {}, "client_id": "noop"}),
    )
    .await;
    let (chat, _) = ready_chat(&w, &item).await;
    w.ok(
        &bob(),
        "obj_chat_send",
        json!({"chat": chat["id"], "text": "hi", "client_id": "turn"}),
    )
    .await;
    remove_member(&w, "ep_bob").await;
    assert_eq!(
        w.code(
            &bob(),
            "obj_update",
            json!({"item": short, "set": {}, "client_id": "noop"})
        )
        .await,
        "not_found"
    );
    assert_eq!(
        w.code(
            &bob(),
            "obj_chat_send",
            json!({"chat": chat["id"], "text": "hi", "client_id": "turn"})
        )
        .await,
        "not_found"
    );
}

#[tokio::test]
async fn a_chat_seed_as_of_an_earlier_event_has_that_events_category_and_no_later_question_or_lifecycle_times()
 {
    let (w, _, item) = lane().await;
    let first = item_events(&w, &item).await[0]["seq"].clone();
    for state in ["in_review", "done", "in_review"] {
        w.ok(
            &human(),
            "obj_update",
            json!({"item": item["id"], "set": {"state": state}}),
        )
        .await;
    }
    add_member(&w, "ep_bob").await;
    w.ok(
        &bob(),
        "obj_chat_start",
        json!({"item": item["id"], "at": first}),
    )
    .await;
    let seed = last_seed(&w)["context"].clone();
    assert_ne!(seed["item"]["state_category"], json!("started"));
    assert!(seed["item"].get("completed_at").is_none());
    assert_eq!(seed["question"], Value::Null);
}

#[tokio::test]
async fn a_batch_of_noop_updates_and_a_topic_subscription_under_a_client_id_answer_nothing_once_the_caller_lost_the_space()
 {
    let (w, _, item) = lane().await;
    add_member(&w, "ep_bob").await;
    let batch = json!({"ops": [{"method": "obj_update", "params": {"item": item["id"], "set": {}}}], "client_id": "b-noop"});
    w.ok(&bob(), "obj_batch", batch.clone()).await;
    let sub = json!({"topic": "local/#obj.scp", "on": true, "replay": true, "client_id": "sub"});
    w.ok(&bob(), "obj_subscribe", sub.clone()).await;
    remove_member(&w, "ep_bob").await;
    assert_eq!(w.code(&bob(), "obj_batch", batch).await, "not_found");
    assert_eq!(w.code(&bob(), "obj_subscribe", sub).await, "not_found");
}

#[tokio::test]
async fn a_chat_seed_as_of_an_earlier_event_names_the_agent_of_that_time_and_no_category_for_a_removed_state()
 {
    let (w, _, item) = lane().await;
    w.ok(
        &human(),
        "obj_put",
        json!({"type": "state", "space": "scp", "name": "Parked", "category": "started", "position": 99}),
    )
    .await;
    let parked = w
        .ok(
            &human(),
            "obj_records",
            json!({"type": "state", "space": "scp"}),
        )
        .await["records"]
        .as_array()
        .unwrap()
        .iter()
        .find(|x| x["name"] == "Parked")
        .unwrap()
        .clone();
    w.ok(
        &human(),
        "obj_update",
        json!({"item": item["id"], "set": {"state": parked["id"]}}),
    )
    .await;
    let at = item_events(&w, &item).await.last().unwrap()["seq"].clone();
    w.ok(
        &human(),
        "obj_update",
        json!({"item": item["id"], "set": {"state": "todo", "agent": "ep_lead"}}),
    )
    .await;
    w.ok(
        &human(),
        "obj_rm",
        json!({"type": "state", "space": "scp", "id": parked["id"], "move_to": "todo"}),
    )
    .await;
    add_member(&w, "ep_bob").await;
    w.ok(
        &human(),
        "obj_update",
        json!({"item": item["id"], "set": {"agent": "ep_w"}}),
    )
    .await;
    w.ok(
        &bob(),
        "obj_chat_start",
        json!({"item": item["id"], "at": at}),
    )
    .await;
    let seed = last_seed(&w)["context"].clone();
    assert_eq!(seed["item"]["state"], parked["id"]);
    assert!(seed["item"].get("state_category").is_none());
    assert!(seed["principals"].get("ep_lead").is_none());
}

#[tokio::test]
async fn a_grok_lanes_side_chat_runs_seeded_and_a_bound_launcher_reads_the_chats_state() {
    let (w, _, item) = lane().await;
    set_ep(
        &w,
        "ep_w",
        ep(|s| {
            s.harness = Some("grok".into());
        }),
    );
    add_member(&w, "ep_bob").await;
    assert_eq!(
        w.code(
            &bob(),
            "obj_chat_start",
            json!({"item": item["id"], "mode": "fork"})
        )
        .await,
        "invalid_params"
    );
    let chat = w
        .ok(&bob(), "obj_chat_start", json!({"item": item["id"]}))
        .await;
    assert_match(&chat, json!({"mode": "seeded"}));
    let handle = format!("ep_{}", chat["endpoint"].as_str().unwrap());
    let launcher = w.agent(&handle);
    set_ep(&w, &handle, ep(|_| {}));
    let token = last_launch_token(&w);
    assert_eq!(
        w.ok(
            &launcher,
            "obj_chat_state",
            json!({"chat": chat["id"], "state": "ready", "token": token})
        )
        .await,
        json!({"state": "ready"})
    );
    w.ok(&bob(), "obj_chat_end", json!({"chat": chat["id"]}))
        .await;
    assert_eq!(
        w.ok(
            &launcher,
            "obj_chat_state",
            json!({"chat": chat["id"], "state": "ready", "token": token})
        )
        .await,
        json!({"state": "ended"})
    );
    assert!(
        w.state
            .lock()
            .unwrap()
            .chats_ended
            .contains(&chat["id"].as_str().unwrap().to_owned())
    );
}

#[tokio::test]
async fn a_chat_seed_at_a_handback_keeps_the_lane_that_handed_back_and_its_open_question() {
    let (w, worker, item) = lane().await;
    w.ok(
        &worker,
        "obj_put",
        json!({"type": "comment", "item": item["id"], "kind": "question", "body": "A or B?"}),
    )
    .await;
    w.ok(&human(), "obj_release", json!({"agent": "ep_w"}))
        .await;
    let at = item_events(&w, &item).await.last().unwrap()["seq"].clone();
    add_member(&w, "ep_bob").await;
    w.ok(
        &bob(),
        "obj_chat_start",
        json!({"item": item["id"], "at": at}),
    )
    .await;
    assert_match(
        &last_seed(&w)["context"]["question"],
        json!({"text": "A or B?", "by": "ep_w"}),
    );
}

#[tokio::test]
async fn a_batch_that_repeats_an_ops_own_client_id_answers_nothing_once_the_caller_lost_its_spaces()
{
    let (w, _, item) = lane().await;
    add_member(&w, "ep_bob").await;
    let op = json!({"method": "obj_update", "params": {"item": item["id"], "set": {}, "client_id": "inner"}});
    w.ok(&bob(), "obj_batch", json!({"ops": [op.clone()]}))
        .await;
    w.ok(
        &bob(),
        "obj_batch",
        json!({"ops": [op.clone()], "client_id": "outer"}),
    )
    .await;
    remove_member(&w, "ep_bob").await;
    assert_eq!(
        w.code(
            &bob(),
            "obj_batch",
            json!({"ops": [op], "client_id": "outer"})
        )
        .await,
        "not_found"
    );
}

#[tokio::test]
async fn a_launchers_retried_reply_under_its_client_id_answers_the_first_seq_and_is_stored_once() {
    let (w, _, item) = lane().await;
    add_member(&w, "ep_bob").await;
    let (chat, launcher) = ready_chat(&w, &item).await;
    let key = format!("{}:msg_1", chat["id"].as_str().unwrap());
    let reply = json!({"chat": chat["id"], "text": "because", "client_id": key});
    let first = w.ok(&launcher, "obj_chat_reply", reply.clone()).await;
    assert_eq!(w.ok(&launcher, "obj_chat_reply", reply).await, first);
    assert_eq!(
        w.ok(&bob(), "obj_chat_messages", json!({"chat": chat["id"]}))
            .await["messages"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
}

#[tokio::test]
async fn chat_turns_page_by_seq_and_check_their_text() {
    let (w, _, item) = lane().await;
    add_member(&w, "ep_bob").await;
    let (chat, _) = ready_chat(&w, &item).await;
    assert_eq!(
        w.code(
            &bob(),
            "obj_chat_send",
            json!({"chat": chat["id"], "text": "  "})
        )
        .await,
        "invalid_params"
    );
    for text in ["one", "two"] {
        let turn = w
            .ok(
                &bob(),
                "obj_chat_send",
                json!({"chat": chat["id"], "text": text}),
            )
            .await;
        w.obj
            .host_chat_sent(chat["id"].as_str().unwrap(), turn["seq"].as_f64().unwrap())
            .await
            .unwrap();
    }
    let page = w
        .ok(
            &bob(),
            "obj_chat_messages",
            json!({"chat": chat["id"], "after": 1}),
        )
        .await;
    assert_match(
        &page,
        json!({"messages": [{"seq": 2, "from": "human", "by": "ep_bob", "text": "two"}], "next": 2, "state": "ready"}),
    );
    assert_eq!(
        w.code(
            &bob(),
            "obj_chat_messages",
            json!({"chat": chat["id"], "after": -1})
        )
        .await,
        "invalid_params"
    );
    assert_eq!(
        w.code(&bob(), "obj_chat_messages", json!({"chat": 7}))
            .await,
        "invalid_params"
    );
    let sent = w.state.lock().unwrap().chat_messages.len();
    assert_eq!(sent, 2);
}

#[test]
fn js_helpers_match_ecmascript() {
    assert_eq!(js_string(&json!(1e20)), "100000000000000000000");
    assert_eq!(
        js_string(&json!(1.2345678901234568e20)),
        "123456789012345680000"
    );
    assert_eq!(js_string(&json!(1e21)), "1e+21");
    assert_eq!(js_string(&json!(1.5e-7)), "1.5e-7");
    assert_eq!(js_string(&json!(0.000001)), "0.000001");
    assert_eq!(js_string(&json!(-0.0)), "0");
    assert_eq!(js_string(&json!(21.0)), "21");
    assert_eq!(
        js_string(&json!([1e20, null, "a"])),
        "100000000000000000000,,a"
    );
    assert_eq!(js_slice("ab\u{1F600}c", 3), "ab");
    assert_eq!(js_slice("ab\u{1F600}c", 4), "ab\u{1F600}");
    assert_eq!(js_slice("ab\u{1F600}c", 2), "ab");
    assert_eq!(js_trim("\u{feff} x \u{3000}"), "x");
    assert_eq!(js_trim("\u{85}"), "\u{85}");
}

#[tokio::test]
async fn a_dropped_transaction_never_leaves_its_writes_on_the_connection() {
    let store = SqliteObjStore::open(":memory:").await.unwrap();
    store.all("CREATE TABLE t (n INTEGER)", &[]).await.unwrap();
    let work = store.transaction(Box::pin(async {
        store.all("INSERT INTO t (n) VALUES (1)", &[]).await?;
        std::future::pending::<()>().await;
        Ok(Value::Null)
    }));
    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(50), work)
            .await
            .is_err()
    );
    let rows = store.all("SELECT COUNT(*) AS n FROM t", &[]).await.unwrap();
    assert_eq!(rows[0].int("n").unwrap(), 0);
    store
        .transaction(Box::pin(async {
            store.all("INSERT INTO t (n) VALUES (2)", &[]).await?;
            Ok(Value::Null)
        }))
        .await
        .unwrap();
    let work = store.transaction(Box::pin(async {
        store.all("INSERT INTO t (n) VALUES (3)", &[]).await?;
        std::future::pending::<()>().await;
        Ok(Value::Null)
    }));
    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(50), work)
            .await
            .is_err()
    );
    store
        .transaction(Box::pin(async {
            store.all("INSERT INTO t (n) VALUES (4)", &[]).await?;
            Ok(Value::Null)
        }))
        .await
        .unwrap();
    let rows = store.all("SELECT n FROM t ORDER BY n", &[]).await.unwrap();
    let ns: Vec<i64> = rows.iter().map(|r| r.int("n").unwrap()).collect();
    assert_eq!(ns, [2, 4]);
}

#[tokio::test]
async fn a_batch_ending_a_chat_answers_nothing_once_the_caller_lost_the_space() {
    let (w, _, item) = lane().await;
    add_member(&w, "ep_bob").await;
    let chat = w
        .ok(&bob(), "obj_chat_start", json!({"item": item["id"]}))
        .await;
    w.ok(&bob(), "obj_chat_end", json!({"chat": chat["id"]}))
        .await;
    let plain = json!({"ops": [{"method": "obj_chat_end", "params": {"chat": chat["id"]}}], "client_id": "outer-plain"});
    let fresh = json!({"ops": [{"method": "obj_chat_end", "params": {"chat": chat["id"], "client_id": "inner-fresh"}}], "client_id": "outer-fresh"});
    let cached_op = json!({"method": "obj_chat_end", "params": {"chat": chat["id"], "client_id": "inner-cached"}});
    w.ok(&bob(), "obj_batch", json!({"ops": [cached_op.clone()]}))
        .await;
    let cached = json!({"ops": [cached_op], "client_id": "outer-cached"});
    for batch in [&plain, &fresh, &cached] {
        w.ok(&bob(), "obj_batch", batch.clone()).await;
    }
    remove_member(&w, "ep_bob").await;
    for batch in [plain, fresh, cached] {
        assert_eq!(w.code(&bob(), "obj_batch", batch).await, "not_found");
    }
}

#[tokio::test]
async fn an_unsent_turn_keeps_its_seq_so_a_repeated_unsend_never_takes_a_later_turn() {
    let (w, _, item) = lane().await;
    add_member(&w, "ep_bob").await;
    let (chat, _) = ready_chat(&w, &item).await;
    let id = chat["id"].as_str().unwrap();
    let first = w
        .ok(&bob(), "obj_chat_send", json!({"chat": id, "text": "one"}))
        .await;
    let system = ObjCaller {
        principal: "system".into(),
        kind: ObjCallerKind::Human,
        steward: true,
        read_only: false,
    };
    w.ok(
        &system,
        "obj_chat_unsend",
        json!({"chat": id, "seq": first["seq"].to_string()}),
    )
    .await;
    let second = w
        .ok(&bob(), "obj_chat_send", json!({"chat": id, "text": "two"}))
        .await;
    assert_eq!(second["seq"], json!(2));
    w.obj
        .host_chat_sent(id, second["seq"].as_f64().unwrap())
        .await
        .unwrap();
    w.obj
        .host_chat_unsend(id, first["seq"].as_f64().unwrap())
        .await
        .unwrap();
    let page = w
        .ok(&bob(), "obj_chat_messages", json!({"chat": id, "after": 1}))
        .await;
    assert_match(
        &page,
        json!({"messages": [{"seq": 2, "text": "two"}], "next": 2}),
    );
    let all = w.ok(&bob(), "obj_chat_messages", json!({"chat": id})).await;
    assert_eq!(all["messages"].as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn a_repeated_ask_sent_report_never_reopens_an_answered_ask_and_an_expired_ask_takes_no_answer()
 {
    let (w, _, item) = lane().await;
    let r = w
        .ok(
            &human(),
            "obj_ask",
            json!({"item": item["id"], "text": "status?"}),
        )
        .await;
    let ask = r["ask"]["id"].as_str().unwrap().to_owned();
    let sent = || AskSent::Sent {
        message: "msg_1".into(),
        to: None,
    };
    w.obj.host_ask_sent(&ask, sent()).await.unwrap();
    assert!(w.obj.host_answered("msg_1", "ep_w", "first").await.unwrap());
    w.obj.host_ask_sent(&ask, sent()).await.unwrap();
    assert!(
        !w.obj
            .host_answered("msg_1", "ep_w", "second")
            .await
            .unwrap()
    );
    let late = w
        .ok(
            &human(),
            "obj_ask",
            json!({"item": item["id"], "text": "again?"}),
        )
        .await;
    let late_id = late["ask"]["id"].as_str().unwrap().to_owned();
    w.obj
        .host_ask_sent(
            &late_id,
            AskSent::Sent {
                message: "msg_2".into(),
                to: None,
            },
        )
        .await
        .unwrap();
    w.advance(7 * DAY + 1);
    assert!(
        !w.obj
            .host_answered("msg_2", "ep_w", "too late")
            .await
            .unwrap()
    );
    let answers = w
        .ok(
            &human(),
            "obj_records",
            json!({"type": "comment", "item": item["id"]}),
        )
        .await["records"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|c| c["kind"] == "answer")
        .count();
    assert_eq!(answers, 1);
}

#[tokio::test]
async fn retention_reads_the_setting_even_beside_a_nul_in_another_setting() {
    let (w, _, item) = lane().await;
    let space =
        w.ok(&human(), "obj_spaces", json!({"space": "scp"})).await["spaces"][0]["id"].clone();
    w.obj
        .sql()
        .all(
            "UPDATE obj_spaces SET settings = ? WHERE id = ?",
            &[
                scp_objectives::engine::SqlValue::from(
                    r#"{"chat_retention_days":1,"repo":"a\u0000b"}"#,
                ),
                scp_objectives::engine::SqlValue::from(space.as_str().unwrap()),
            ],
        )
        .await
        .unwrap();
    add_member(&w, "ep_bob").await;
    let chat = w
        .ok(&bob(), "obj_chat_start", json!({"item": item["id"]}))
        .await;
    w.ok(&bob(), "obj_chat_end", json!({"chat": chat["id"]}))
        .await;
    w.advance(DAY / 2);
    w.obj.sweep_chats().await.unwrap();
    assert!(w.state.lock().unwrap().purged.is_empty());
    w.advance(DAY);
    w.obj.sweep_chats().await.unwrap();
    assert_eq!(
        w.state.lock().unwrap().purged,
        [format!("chat:{}", chat["id"].as_str().unwrap())]
    );
}

#[tokio::test]
async fn ask_text_is_at_most_16384_bytes() {
    let (w, _, item) = lane().await;
    let ask = |text: String| {
        let w = &w;
        let id = item["id"].clone();
        async move {
            w.code(&human(), "obj_ask", json!({"item": id, "text": text}))
                .await
        }
    };
    assert_eq!(ask("a".repeat(16_384)).await, "ok");
    w.advance(61_000);
    assert_eq!(ask("\u{20ac}".repeat(5461)).await, "ok");
    assert_eq!(ask("\u{20ac}".repeat(5462)).await, "too_large");
    assert_eq!(ask("\u{1F600}".repeat(4096)).await, "ok");
    assert_eq!(ask("\u{1F600}".repeat(8000)).await, "too_large");
    let e = w
        .call(
            &human(),
            "obj_ask",
            json!({"item": item["id"], "text": "\u{1F600}".repeat(8000)}),
        )
        .await
        .unwrap_err();
    assert_eq!(e.message, "text is at most 16384 bytes");
}

#[tokio::test]
async fn inputs_trim_and_coerce_as_javascript_does() {
    let (w, _, item) = lane().await;
    assert_eq!(
        w.code(
            &human(),
            "obj_ask",
            json!({"item": item["id"], "text": "\u{85}"})
        )
        .await,
        "ok"
    );
    assert_eq!(
        w.code(
            &human(),
            "obj_ask",
            json!({"item": item["id"], "text": "\u{feff}"})
        )
        .await,
        "invalid_params"
    );
    assert_eq!(
        w.code(
            &human(),
            "obj_context",
            json!({"item": item["id"], "events": "\u{feff}5"})
        )
        .await,
        "ok"
    );
    assert_eq!(
        w.code(
            &human(),
            "obj_context",
            json!({"item": item["id"], "events": "0x+1"})
        )
        .await,
        "invalid_params"
    );
    assert_eq!(
        w.code(
            &human(),
            "obj_context",
            json!({"item": item["id"], "events": "0xa"})
        )
        .await,
        "ok"
    );
    add_member(&w, "ep_bob").await;
    let (chat, _) = ready_chat(&w, &item).await;
    assert_eq!(
        w.code(
            &bob(),
            "obj_chat_send",
            json!({"chat": chat["id"], "text": "\u{feff}\u{3000}"})
        )
        .await,
        "invalid_params"
    );
    let page = w
        .ok(
            &bob(),
            "obj_chat_messages",
            json!({"chat": chat["id"], "after": 1e20}),
        )
        .await;
    assert_eq!(page["next"].as_f64(), Some(1e20));
    assert_eq!(page["messages"], json!([]));
}

#[tokio::test]
async fn a_hidden_item_reached_twice_counts_once() {
    let (w, _, item) = lane().await;
    w.ok(
        &human(),
        "obj_space_create",
        json!({"slug": "priv", "key": "PRV", "name": "private"}),
    )
    .await;
    let hidden = w
        .ok(
            &human(),
            "obj_create",
            json!({"space": "priv", "kind": "issue", "title": "hidden"}),
        )
        .await;
    for relation in ["blocks", "related"] {
        w.ok(
            &human(),
            "obj_put",
            json!({"type": "relation", "item": hidden["id"], "relation": relation, "to": item["id"]}),
        )
        .await;
    }
    add_member(&w, "ep_bob").await;
    let ctx = w
        .ok(&bob(), "obj_context", json!({"item": item["id"]}))
        .await;
    assert_eq!(ctx["related_hidden"], json!(1));
}

#[tokio::test]
async fn an_invalid_context_limit_runs_no_upkeep() {
    let (w, _, item) = lane().await;
    w.ok(
        &human(),
        "obj_space_update",
        json!({"space": "scp", "set": {"cycles": {"weeks": 1, "starts_on": "2026-12-07"}}}),
    )
    .await;
    let cycles = w
        .ok(
            &human(),
            "obj_records",
            json!({"type": "cycle", "space": "scp"}),
        )
        .await["records"]
        .clone();
    w.ok(
        &human(),
        "obj_update",
        json!({"item": item["id"], "set": {"cycle": cycles[0]["id"]}}),
    )
    .await;
    w.advance(7 * DAY);
    let before = newest_seq(&w, &item).await;
    assert_eq!(
        w.code(
            &human(),
            "obj_context",
            json!({"item": item["id"], "events": 0})
        )
        .await,
        "invalid_params"
    );
    assert_eq!(newest_seq(&w, &item).await, before);
    let emitted = w.state.lock().unwrap().emitted.len();
    w.ok(&human(), "obj_context", json!({"item": item["id"]}))
        .await;
    assert!(w.state.lock().unwrap().emitted.len() > emitted);
}

async fn newest_seq(w: &World, item: &Value) -> Value {
    item_events(w, item).await.last().unwrap()["seq"].clone()
}

#[tokio::test]
async fn a_chat_seed_leaves_out_a_question_asked_after_its_event_in_the_same_millisecond() {
    let (w, worker, item) = lane().await;
    let at = item_events(&w, &item).await.last().unwrap()["seq"].clone();
    w.ok(
        &worker,
        "obj_put",
        json!({"type": "comment", "item": item["id"], "kind": "question", "body": "later"}),
    )
    .await;
    add_member(&w, "ep_bob").await;
    w.ok(
        &bob(),
        "obj_chat_start",
        json!({"item": item["id"], "at": at}),
    )
    .await;
    assert_eq!(last_seed(&w)["context"]["question"], Value::Null);
}

#[tokio::test]
async fn a_human_comment_in_the_same_millisecond_before_a_question_does_not_answer_it() {
    let (w, worker, item) = lane().await;
    w.ok(
        &human(),
        "obj_put",
        json!({"type": "comment", "item": item["id"], "body": "earlier"}),
    )
    .await;
    w.ok(
        &worker,
        "obj_put",
        json!({"type": "comment", "item": item["id"], "kind": "question", "body": "A or B?"}),
    )
    .await;
    assert_match(
        &w.ok(&human(), "obj_context", json!({"item": item["id"]}))
            .await["question"],
        json!({"text": "A or B?"}),
    );
}

#[tokio::test]
async fn a_chat_seed_shows_principals_without_their_live_presence() {
    let (w, _, item) = lane().await;
    w.state
        .lock()
        .unwrap()
        .principals
        .get_mut("ep_w")
        .unwrap()
        .presence = Some(scp_objectives::types::ObjPresence::Online);
    let at = item_events(&w, &item).await.last().unwrap()["seq"].clone();
    add_member(&w, "ep_bob").await;
    w.ok(
        &bob(),
        "obj_chat_start",
        json!({"item": item["id"], "at": at}),
    )
    .await;
    let seed = last_seed(&w)["context"].clone();
    assert!(seed["principals"]["ep_w"].get("presence").is_none());
    assert!(seed["agent"]["principal"].get("presence").is_none());
}

#[tokio::test]
async fn a_chat_seed_before_a_deleted_lanes_release_and_a_later_assignment_still_names_that_lane() {
    let (w, _, _) = lane().await;
    w.agent("ep_gone");
    add_member(&w, "ep_gone").await;
    let gone = w
        .ok(
            &human(),
            "obj_create",
            json!({"space": "scp", "kind": "issue", "title": "gone", "agent": "ep_gone"}),
        )
        .await;
    w.ok(
        &human(),
        "obj_release",
        json!({"agent": "ep_gone", "to": "ep_lead"}),
    )
    .await;
    w.state.lock().unwrap().principals.insert(
        "ep_gone".into(),
        ObjPrincipalView {
            id: "ep_gone".into(),
            kind: ObjPrincipalKind::Agent,
            address: None,
            name: "gone".into(),
            presence: None,
            harness: None,
            status: None,
        },
    );
    let at = newest_seq(&w, &gone).await;
    add_member(&w, "ep_bob").await;
    for agent in ["ep_w", "ep_lead"] {
        w.ok(
            &human(),
            "obj_update",
            json!({"item": gone["id"], "set": {"agent": agent}}),
        )
        .await;
    }
    set_ep(&w, "ep_gone", ep(|_| {}));
    w.ok(
        &bob(),
        "obj_chat_start",
        json!({"item": gone["id"], "at": at}),
    )
    .await;
    assert_match(
        &last_seed(&w)["context"]["agent"]["principal"],
        json!({"id": "ep_gone"}),
    );
}

#[tokio::test]
async fn a_lane_no_longer_in_the_space_is_never_woken_but_its_owner_hears_and_a_removed_members_unread_leaves_the_space_out()
 {
    let (w, _, item) = lane().await;
    w.ok(
        &human(),
        "obj_update",
        json!({"item": item["id"], "set": {"state": "in_review"}}),
    )
    .await;
    w.ok(
        &human(),
        "obj_space_member",
        json!({"space": "scp", "principal": "ep_lead", "remove": true}),
    )
    .await;
    clear_requests(&w);
    w.ok(
        &human(),
        "obj_update",
        json!({"item": item["id"], "set": {"state": "todo"}}),
    )
    .await;
    assert_eq!(requests(&w), 0);
    let inbox = w.ok(&human(), "obj_inbox", json!({})).await;
    assert!(
        inbox["notifications"]
            .as_array()
            .unwrap()
            .iter()
            .any(|n| n["item"]["id"] == item["id"]
                && n["reason"] == "review"
                && n["summary"] == "needs a fresh lane")
    );
    add_member(&w, "ep_bob").await;
    w.ok(&bob(), "obj_subscribe", json!({"item": item["id"]}))
        .await;
    w.ok(
        &human(),
        "obj_update",
        json!({"item": item["id"], "set": {"title": "changed"}}),
    )
    .await;
    assert_eq!(w.ok(&bob(), "obj_inbox", json!({})).await["unread"], 1);
    w.ok(
        &human(),
        "obj_space_member",
        json!({"space": "scp", "principal": "ep_bob", "remove": true}),
    )
    .await;
    let inbox = w.ok(&bob(), "obj_inbox", json!({})).await;
    assert_eq!(inbox["unread"], 0);
    assert_eq!(inbox["notifications"], json!([]));
    assert_eq!(w.obj.unread("ep_bob").await.unwrap(), 0);
}

#[tokio::test]
async fn a_replayed_chat_end_needs_the_chat_rights_it_needed_the_first_time() {
    let (w, _, item) = lane().await;
    w.ok(
        &human(),
        "obj_space_member",
        json!({"space": "scp", "principal": "ep_bob", "role": "admin"}),
    )
    .await;
    let chat = w
        .ok(&human(), "obj_chat_start", json!({"item": item["id"]}))
        .await;
    let end = json!({"chat": chat["id"], "client_id": "k-end"});
    w.ok(&bob(), "obj_chat_end", end.clone()).await;
    w.ok(
        &human(),
        "obj_space_member",
        json!({"space": "scp", "principal": "ep_bob", "role": "member"}),
    )
    .await;
    assert_eq!(w.code(&bob(), "obj_chat_end", end).await, "not_found");
}

#[tokio::test]
async fn the_first_sent_report_of_an_ask_wins_and_a_late_one_never_reopens_it() {
    let (w, _, item) = lane().await;
    let ask = |text: &'static str| {
        let w = &w;
        let item = item.clone();
        async move {
            w.ok(
                &human(),
                "obj_ask",
                json!({"item": item["id"], "text": text}),
            )
            .await["ask"]["id"]
                .as_str()
                .unwrap()
                .to_owned()
        }
    };
    let sent = |message: &str| AskSent::Sent {
        message: message.into(),
        to: None,
    };
    let first = ask("A or B?").await;
    w.obj.host_ask_sent(&first, sent("msg_1")).await.unwrap();
    w.obj.host_ask_sent(&first, sent("msg_2")).await.unwrap();
    w.obj
        .host_ask_sent(
            &first,
            AskSent::Failed {
                error: "late failure".into(),
            },
        )
        .await
        .unwrap();
    assert!(!w.obj.host_answered("msg_2", "ep_w", "B").await.unwrap());
    let comments = w
        .ok(
            &human(),
            "obj_records",
            json!({"type": "comment", "item": item["id"]}),
        )
        .await;
    assert!(!comments.to_string().contains("late failure"), "{comments}");
    assert!(w.obj.host_answered("msg_1", "ep_w", "A").await.unwrap());

    let second = ask("still there?").await;
    w.advance(8 * DAY);
    w.obj.host_ask_sent(&second, sent("msg_3")).await.unwrap();
    assert!(!w.obj.host_answered("msg_3", "ep_w", "yes").await.unwrap());
}

#[tokio::test]
async fn a_short_retention_chat_is_purged_however_many_long_retention_chats_ended_before_it() {
    let (w, _, item) = lane().await;
    let long = w
        .ok(
            &human(),
            "obj_space_create",
            json!({"slug": "long", "key": "LNG", "name": "Long", "settings": {"chat_retention_days": 365}}),
        )
        .await;
    w.ok(
        &human(),
        "obj_space_update",
        json!({"space": "scp", "set": {"settings": {"chat_retention_days": 1}}}),
    )
    .await;
    let now = w.state.lock().unwrap().now;
    let ended = now - 20 * DAY;
    w.obj
        .sql()
        .all(
            "WITH RECURSIVE n(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM n WHERE x < 2001) INSERT INTO obj_chats (id, space, item, started_by, mode, source, endpoint, launch_hash, state, at_seq, created_at, last_at, ended_at) SELECT 'chat_long' || CAST(x AS TEXT), ?, ?, 'ep_human', 'seeded', 'seed', 'ep_w', 'h', 'ended', 0, 0, 0, ? + x FROM n",
            &[
                SqlValue::from(long["id"].as_str().unwrap()),
                SqlValue::from(item["id"].as_str().unwrap()),
                SqlValue::Int(ended),
            ],
        )
        .await
        .unwrap();
    w.obj
        .sql()
        .all(
            "INSERT INTO obj_chats (id, space, item, started_by, mode, source, endpoint, launch_hash, state, at_seq, created_at, last_at, ended_at) SELECT 'chat_short', space, id, 'ep_human', 'seeded', 'seed', 'ep_w', 'h', 'ended', 0, 0, 0, ? FROM obj_items WHERE id = ?",
            &[
                SqlValue::Int(ended + 5000),
                SqlValue::from(item["id"].as_str().unwrap()),
            ],
        )
        .await
        .unwrap();
    w.obj.sweep_chats().await.unwrap();
    let purged = w.state.lock().unwrap().purged.clone();
    assert_eq!(purged, ["chat:chat_short"]);
}

#[tokio::test]
async fn a_chat_seed_from_an_earlier_event_lists_only_the_initiatives_its_caller_can_read() {
    let (w, _, _) = lane().await;
    add_member(&w, "ep_bob").await;
    w.ok(
        &human(),
        "obj_space_create",
        json!({"slug": "priv", "key": "PRV", "name": "Private"}),
    )
    .await;
    let ini = w
        .ok(
            &human(),
            "obj_create",
            json!({"space": "priv", "kind": "initiative", "title": "goal"}),
        )
        .await;
    let p = w
        .ok(
            &human(),
            "obj_create",
            json!({"space": "scp", "kind": "project", "title": "p", "agent": "ep_w", "initiatives": [ini["id"]]}),
        )
        .await;
    let events = w
        .ok(
            &human(),
            "obj_events",
            json!({"space": "scp", "item": p["id"]}),
        )
        .await;
    let at = events["events"].as_array().unwrap().last().unwrap()["seq"].clone();
    w.ok(
        &human(),
        "obj_update",
        json!({"item": p["id"], "set": {"initiatives": []}}),
    )
    .await;
    w.ok(&bob(), "obj_chat_start", json!({"item": p["id"], "at": at}))
        .await;
    let started = serde_json::to_string(&w.state.lock().unwrap().chats_started).unwrap();
    assert!(!started.contains(ini["id"].as_str().unwrap()), "{started}");
}

#[tokio::test]
async fn an_earlier_chat_seed_keeps_the_initiative_links_a_later_writer_could_not_see() {
    let (w, _, _) = lane().await;
    let h = human();
    add_member(&w, "ep_bob").await;
    w.ok(
        &h,
        "obj_space_create",
        json!({"slug": "priv", "key": "PRV", "name": "Private", "access": "private"}),
    )
    .await;
    let mut ids = Vec::new();
    for (space, title) in [("priv", "hidden"), ("scp", "seen"), ("scp", "other")] {
        let made = w
            .ok(
                &h,
                "obj_create",
                json!({"space": space, "kind": "initiative", "title": title}),
            )
            .await;
        ids.push(made["id"].as_str().unwrap().to_owned());
    }
    let p = w
        .ok(
            &h,
            "obj_create",
            json!({"space": "scp", "kind": "project", "title": "p", "agent": "ep_w", "initiatives": [ids[0], ids[1]]}),
        )
        .await;
    let events = w
        .ok(&h, "obj_events", json!({"space": "scp", "item": p["id"]}))
        .await;
    let at = events["events"].as_array().unwrap().last().unwrap()["seq"].clone();
    w.ok(
        &bob(),
        "obj_update",
        json!({"item": p["id"], "set": {"initiatives": [ids[2]]}}),
    )
    .await;
    w.ok(&h, "obj_chat_start", json!({"item": p["id"], "at": at}))
        .await;
    let mut got: Vec<String> =
        serde_json::from_value(last_seed(&w)["context"]["item"]["initiatives"].clone()).unwrap();
    got.sort();
    let mut want = vec![ids[0].clone(), ids[1].clone()];
    want.sort();
    assert_eq!(got, want);
}

#[tokio::test]
async fn a_human_chat_turn_shows_and_reaches_watchers_only_once_the_host_sent_it() {
    let (w, _, item) = lane().await;
    add_member(&w, "ep_bob").await;
    let (chat, _) = ready_chat(&w, &item).await;
    let id = chat["id"].as_str().unwrap();
    w.state.lock().unwrap().chat_messages.clear();
    let failed = w
        .ok(
            &bob(),
            "obj_chat_send",
            json!({"chat": id, "text": "never sent"}),
        )
        .await;
    assert!(w.state.lock().unwrap().chat_messages.is_empty());
    assert_eq!(
        w.ok(&bob(), "obj_chat_messages", json!({"chat": id})).await["messages"],
        json!([])
    );
    let seq = failed["seq"].as_f64().unwrap();
    w.obj.host_chat_unsend(id, seq).await.unwrap();
    w.obj.host_chat_sent(id, seq).await.unwrap();
    assert!(w.state.lock().unwrap().chat_messages.is_empty());
    let sent = w
        .ok(&bob(), "obj_chat_send", json!({"chat": id, "text": "sent"}))
        .await;
    let system = ObjCaller {
        principal: "system".into(),
        kind: ObjCallerKind::Human,
        steward: true,
        read_only: false,
    };
    for _ in 0..2 {
        w.ok(
            &system,
            "obj_chat_sent",
            json!({"chat": id, "seq": sent["seq"]}),
        )
        .await;
    }
    let frames: Vec<Value> = w
        .state
        .lock()
        .unwrap()
        .chat_messages
        .iter()
        .map(|m| Value::Object(m.message.clone()))
        .collect();
    assert_eq!(frames.len(), 1);
    assert_match(
        &frames[0],
        json!({"seq": 2, "from": "human", "text": "sent"}),
    );
    assert_match(
        &w.ok(&bob(), "obj_chat_messages", json!({"chat": id})).await["messages"],
        json!([{"seq": 2, "from": "human", "text": "sent"}]),
    );
    assert_eq!(
        w.code(
            &bob(),
            "obj_chat_sent",
            json!({"chat": id, "seq": sent["seq"]})
        )
        .await,
        "unauthorized"
    );
}

#[tokio::test]
async fn archived_items_are_never_open_and_sorts_and_cursors_are_bounded() {
    let (w, _, item) = lane().await;
    let id = item["id"].as_str().unwrap();
    w.ok(
        &human(),
        "obj_update",
        json!({"item": id, "set": {"due": "2020-01-01"}}),
    )
    .await;
    w.ok(
        &human(),
        "obj_update",
        json!({"item": id, "set": {"archived": true}}),
    )
    .await;
    assert!(!w.obj.objective_open(id, "ep_w").await.unwrap());
    assert_eq!(
        w.ok(&human(), "obj_get", json!({"item": id})).await["overdue"],
        json!(false)
    );
    assert_eq!(w.obj.release("ep_w", None).await.unwrap(), 0);
    assert_eq!(
        w.code(
            &human(),
            "obj_items",
            json!({"space": "scp", "sort": [{"field": "title"}, {"field": "title", "dir": "desc"}]}),
        )
        .await,
        "invalid_params"
    );
    assert_eq!(
        w.code(
            &human(),
            "obj_items",
            json!({"space": "scp", "cursor": "A".repeat(4097)}),
        )
        .await,
        "invalid_params"
    );
}

#[tokio::test]
async fn started_at_is_set_on_the_first_start_kept_through_completion_and_cleared_on_a_move_back() {
    let (w, _) = World::seeded().await;
    let i = w
        .ok(
            &human(),
            "obj_create",
            json!({"space": "scp", "kind": "issue", "title": "s"}),
        )
        .await;
    let set = |state: &'static str| {
        let id = i["id"].clone();
        let w = &w;
        async move {
            w.ok(
                &human(),
                "obj_update",
                json!({"item": id, "set": {"state": state}}),
            )
            .await["started_at"]
                .clone()
        }
    };
    let started = set("in_progress").await;
    assert!(!started.is_null());
    w.advance(1000);
    assert_eq!(set("done").await, started);
    assert_eq!(set("todo").await, Value::Null);
}

#[tokio::test]
async fn a_cycle_cadence_that_starts_later_makes_only_its_upcoming_cycles() {
    let (w, _) = World::seeded().await;
    let h = human();
    for (slug, key, upcoming, want) in [("later", "LTR", 0, 0), ("two", "TWO", 2, 2)] {
        w.ok(
            &h,
            "obj_space_create",
            json!({"slug": slug, "key": key, "name": slug, "cycles": {"weeks": 1, "starts_on": "2099-01-01", "upcoming": upcoming}}),
        )
        .await;
        let cycles = w
            .ok(&h, "obj_records", json!({"type": "cycle", "space": slug}))
            .await;
        assert_eq!(cycles["records"].as_array().unwrap().len(), want, "{slug}");
    }
}

#[tokio::test]
async fn a_wake_withholds_only_its_own_mutations_messages() {
    let (w, _, item) = lane().await;
    w.state.lock().unwrap().delivered.clear();
    w.ok(
        &human(),
        "obj_batch",
        json!({"ops": [
            {"method": "obj_put", "params": {"type": "comment", "item": item["id"], "body": "a plain note"}},
            {"method": "obj_put", "params": {"type": "comment", "item": item["id"], "body": "@w please look"}},
        ]}),
    )
    .await;
    assert!(
        w.state
            .lock()
            .unwrap()
            .delivered
            .iter()
            .any(|d| d.to.iter().any(|t| t == "ep_w"))
    );
}

#[tokio::test]
async fn a_sent_back_item_with_no_lane_tells_its_owner() {
    let (w, _, _) = lane().await;
    let lone = w
        .ok(
            &human(),
            "obj_create",
            json!({"space": "scp", "kind": "issue", "title": "lone", "state": "done"}),
        )
        .await;
    w.ok(
        &human(),
        "obj_update",
        json!({"item": lone["id"], "set": {"state": "todo"}}),
    )
    .await;
    let inbox = w.ok(&human(), "obj_inbox", json!({})).await;
    assert!(
        inbox["notifications"]
            .as_array()
            .unwrap()
            .iter()
            .any(|n| n["item"]["id"] == lone["id"]
                && n["reason"] == "review"
                && n["summary"] == "needs a fresh lane"),
        "{inbox}"
    );
}

#[tokio::test]
async fn a_chats_next_stays_below_its_lowest_pending_turn() {
    let (w, _, item) = lane().await;
    add_member(&w, "ep_bob").await;
    let (chat, launcher) = ready_chat(&w, &item).await;
    let id = chat["id"].as_str().unwrap();
    let turn = w
        .ok(
            &bob(),
            "obj_chat_send",
            json!({"chat": id, "text": "pending"}),
        )
        .await;
    w.ok(
        &launcher,
        "obj_chat_reply",
        json!({"chat": id, "text": "reply"}),
    )
    .await;
    let first = w.ok(&bob(), "obj_chat_messages", json!({"chat": id})).await;
    assert_eq!(first["next"], json!(0));
    w.obj
        .host_chat_sent(id, turn["seq"].as_f64().unwrap())
        .await
        .unwrap();
    let texts: Vec<Value> = w
        .ok(
            &bob(),
            "obj_chat_messages",
            json!({"chat": id, "after": first["next"]}),
        )
        .await["messages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["text"].clone())
        .collect();
    assert_eq!(texts, [json!("pending"), json!("reply")]);
}

#[tokio::test]
async fn a_wake_never_reaches_an_agent_that_lost_its_role_as_target_or_fresh_lane_ancestor() {
    let (w, _, item) = lane().await;
    let p = w
        .ok(
            &human(),
            "obj_create",
            json!({"space": "scp", "kind": "project", "title": "p", "agent": "ep_lead"}),
        )
        .await;
    w.ok(
        &human(),
        "obj_space_member",
        json!({"space": "scp", "principal": "ep_lead", "remove": true}),
    )
    .await;
    let fresh = w
        .ok(
            &human(),
            "obj_create",
            json!({"parent": p["id"], "kind": "issue", "title": "private plan"}),
        )
        .await;
    w.state.lock().unwrap().requests.clear();
    let out = w
        .ok(
            &human(),
            "obj_wake",
            json!({"item": fresh["id"], "fresh": true}),
        )
        .await;
    assert_eq!(out["outcome"], "fresh");
    let out = w
        .ok(&human(), "obj_wake", json!({"item": item["id"]}))
        .await;
    assert_eq!(out["outcome"], "fresh");
    assert!(w.state.lock().unwrap().requests.is_empty());
}

#[tokio::test]
async fn an_implicit_wake_the_host_cannot_store_fails_the_change_that_triggered_it() {
    let (w, _, _) = lane().await;
    w.agent("ep_down");
    set_ep(
        &w,
        "ep_down",
        ep(|s| {
            s.presence = "hibernated".into();
            s.revivable = true;
        }),
    );
    add_member(&w, "ep_down").await;
    let item = w
        .ok(
            &human(),
            "obj_create",
            json!({"space": "scp", "kind": "issue", "title": "sleepy", "agent": "ep_down"}),
        )
        .await;
    w.ok(
        &human(),
        "obj_update",
        json!({"item": item["id"], "set": {"state": "done"}}),
    )
    .await;
    assert_eq!(
        w.code(
            &human(),
            "obj_update",
            json!({"item": item["id"], "set": {"state": "todo"}})
        )
        .await,
        "unavailable"
    );
    assert_eq!(
        w.ok(&human(), "obj_get", json!({"item": item["id"]})).await["state"],
        "done"
    );
}

#[tokio::test]
async fn a_fresh_lane_request_the_host_cannot_store_fails_the_wake_instead_of_asking_the_next_agent()
 {
    let (w, _, _) = lane().await;
    w.agent("ep_down");
    set_ep(&w, "ep_down", ep(|_| {}));
    add_member(&w, "ep_down").await;
    let p = w
        .ok(
            &human(),
            "obj_create",
            json!({"space": "scp", "kind": "project", "title": "p", "agent": "ep_lead"}),
        )
        .await;
    let mid = w
        .ok(
            &human(),
            "obj_create",
            json!({"parent": p["id"], "kind": "issue", "title": "mid", "agent": "ep_down"}),
        )
        .await;
    let leaf = w
        .ok(
            &human(),
            "obj_create",
            json!({"parent": mid["id"], "kind": "issue", "title": "leaf", "agent": "ep_w"}),
        )
        .await;
    w.state.lock().unwrap().requests.clear();
    assert_eq!(
        w.code(
            &human(),
            "obj_wake",
            json!({"item": leaf["id"], "fresh": true})
        )
        .await,
        "unavailable"
    );
    assert!(w.state.lock().unwrap().requests.is_empty());
}

#[tokio::test]
async fn a_chat_seed_keeps_a_question_whose_id_a_later_records_id_only_contains() {
    let (w, worker, item) = lane().await;
    let question = w
        .ok(
            &worker,
            "obj_put",
            json!({"type": "comment", "item": item["id"], "kind": "question", "body": "A or B?"}),
        )
        .await;
    let at = item_events(&w, &item).await.last().unwrap()["seq"].clone();
    let later = w
        .ok(
            &human(),
            "obj_put",
            json!({"type": "comment", "item": item["id"], "body": "later"}),
        )
        .await;
    let question_id = question["id"].as_str().unwrap();
    let later_id = later["id"].as_str().unwrap();
    let longer = format!("{question_id}x");
    w.obj
        .sql()
        .all(
            "UPDATE obj_comments SET id = ? WHERE id = ?",
            &[SqlValue::from(longer.as_str()), SqlValue::from(later_id)],
        )
        .await
        .unwrap();
    w.obj
        .sql()
        .all(
            "UPDATE obj_events SET record = replace(record, ?, ?) WHERE item = ?",
            &[
                SqlValue::from(later_id),
                SqlValue::from(longer.as_str()),
                SqlValue::from(item["id"].as_str().unwrap()),
            ],
        )
        .await
        .unwrap();
    add_member(&w, "ep_bob").await;
    w.ok(
        &bob(),
        "obj_chat_start",
        json!({"item": item["id"], "at": at}),
    )
    .await;
    assert_match(
        &last_seed(&w)["context"]["question"],
        json!({"text": "A or B?", "comment": question_id}),
    );
}

#[tokio::test]
async fn a_chat_seed_as_of_an_event_shows_the_items_external_entries_then_never_a_records() {
    let (w, _, item) = lane().await;
    let h = human();
    w.ok(
        &h,
        "obj_update",
        json!({"item": item["id"], "set": {"ext_key": "imp:1", "external": {"tracker": {"id": "A-1"}}}}),
    )
    .await;
    let at = item_events(&w, &item).await.last().unwrap()["seq"]
        .as_i64()
        .unwrap();
    let c = w
        .ok(
            &h,
            "obj_put",
            json!({"type": "comment", "item": item["id"], "body": "x"}),
        )
        .await;
    w.ok(
        &h,
        "obj_put",
        json!({"type": "comment", "id": c["id"], "external": {"tracker": {"id": "C-1"}}}),
    )
    .await;
    w.ok(
        &h,
        "obj_update",
        json!({"item": item["id"], "set": {"ext_key": null, "external": {"tracker": {"id": "A-2"}, "desk": {"id": "D-1"}}}}),
    )
    .await;
    w.ok(
        &h,
        "obj_space_member",
        json!({"space": "scp", "principal": "ep_bob", "role": "member"}),
    )
    .await;
    w.ok(
        &bob(),
        "obj_chat_start",
        json!({"item": item["id"], "at": at}),
    )
    .await;
    assert_eq!(
        last_seed(&w)["context"]["item"]["external"],
        json!({"key": {"id": "imp:1"}, "tracker": {"id": "A-1"}})
    );
}

#[tokio::test]
async fn a_guest_who_owns_an_item_may_ask_its_agent_but_never_wake_it() {
    let (w, _, _) = lane().await;
    let h = human();
    w.ok(
        &h,
        "obj_space_member",
        json!({"space": "scp", "principal": "ep_bob", "role": "guest"}),
    )
    .await;
    let mine = w
        .ok(
            &bob(),
            "obj_create",
            json!({"space": "scp", "kind": "issue", "title": "report"}),
        )
        .await;
    assert_eq!(mine["owner"], "ep_bob");
    w.ok(
        &h,
        "obj_update",
        json!({"item": mine["id"], "set": {"agent": "ep_w"}}),
    )
    .await;
    let asked = w
        .ok(
            &bob(),
            "obj_ask",
            json!({"item": mine["id"], "text": "any news?"}),
        )
        .await;
    assert_eq!(asked["ask"]["kind"], "ask");
    assert_eq!(asked["send"]["to"], "ep_w");
    assert_eq!(
        w.code(&bob(), "obj_wake", json!({"item": mine["id"]}))
            .await,
        "scope_refused"
    );
    let theirs = w
        .ok(
            &h,
            "obj_create",
            json!({"space": "scp", "kind": "issue", "title": "other", "agent": "ep_w"}),
        )
        .await;
    assert_eq!(
        w.code(
            &bob(),
            "obj_ask",
            json!({"item": theirs["id"], "text": "hi"})
        )
        .await,
        "scope_refused"
    );
}

#[tokio::test]
async fn a_guest_agent_with_authority_over_the_wake_target_may_ask_it_but_never_wake_it() {
    let (w, _) = World::seeded().await;
    let h = human();
    let sup = w.agent("ep_sup");
    w.agent("ep_wk");
    w.set_parent("ep_wk", "ep_sup");
    for (principal, role) in [("ep_sup", "guest"), ("ep_wk", "member")] {
        w.ok(
            &h,
            "obj_space_member",
            json!({"space": "scp", "principal": principal, "role": role}),
        )
        .await;
    }
    let item = w
        .ok(
            &h,
            "obj_create",
            json!({"space": "scp", "kind": "issue", "title": "work", "agent": "ep_wk"}),
        )
        .await;
    let asked = w
        .ok(
            &sup,
            "obj_ask",
            json!({"item": item["id"], "text": "status?"}),
        )
        .await;
    assert_eq!(asked["ask"]["kind"], "ask");
    assert_eq!(asked["send"]["to"], "ep_wk");
    assert_eq!(
        w.code(&sup, "obj_wake", json!({"item": item["id"]})).await,
        "scope_refused"
    );
}

#[tokio::test]
async fn an_agent_may_ask_through_its_own_item_but_never_wake_its_own_lane_fresh_or_not() {
    let (w, worker, item) = lane().await;
    w.ok(
        &human(),
        "obj_space_member",
        json!({"space": "scp", "principal": "ep_w", "role": "member"}),
    )
    .await;
    let asked = w
        .ok(
            &worker,
            "obj_ask",
            json!({"item": item["id"], "text": "note to self"}),
        )
        .await;
    assert_eq!(asked["send"]["to"], "ep_w");
    let before = requests(&w);
    for params in [
        json!({"item": item["id"], "fresh": true}),
        json!({"item": item["id"]}),
    ] {
        assert_eq!(w.code(&worker, "obj_wake", params).await, "scope_refused");
    }
    assert_eq!(requests(&w), before);
}

/// A store whose next transaction, once armed, commits (mode 1) or rolls back (mode 2) and then never returns, as a unit
/// dropped while it commits.
struct Interrupted {
    inner: std::sync::Arc<dyn ObjSql>,
    mode: std::sync::atomic::AtomicU8,
}

#[async_trait::async_trait]
impl ObjSql for Interrupted {
    fn dialect(&self) -> scp_objectives::engine::Dialect {
        self.inner.dialect()
    }
    async fn all(
        &self,
        query: &str,
        params: &[SqlValue],
    ) -> Result<Vec<scp_objectives::engine::Row>, scp_core::protocol::RelayError> {
        self.inner.all(query, params).await
    }
    async fn transaction<'a>(
        &'a self,
        work: scp_objectives::engine::sql::TxWork<'a>,
    ) -> Result<Value, scp_core::protocol::RelayError> {
        match self.mode.swap(0, std::sync::atomic::Ordering::SeqCst) {
            0 => self.inner.transaction(work).await,
            1 => {
                let _ = self.inner.transaction(work).await;
                std::future::pending().await
            }
            _ => {
                let failing: scp_objectives::engine::sql::TxWork<'a> = Box::pin(async move {
                    work.await?;
                    Err(scp_core::protocol::RelayError::new(
                        scp_core::protocol::ErrorCode::Unavailable,
                        "rolled back",
                    ))
                });
                let _ = self.inner.transaction(failing).await;
                std::future::pending().await
            }
        }
    }
    async fn read<'a>(
        &'a self,
        work: scp_objectives::engine::sql::TxWork<'a>,
    ) -> Result<Value, scp_core::protocol::RelayError> {
        self.inner.read(work).await
    }
    fn snapshots(&self) -> bool {
        self.inner.snapshots()
    }
    fn in_transaction(&self) -> Option<bool> {
        self.inner.in_transaction()
    }
}

/// `lane()` on an [`Interrupted`] store, with bob a member and a chat of his ready on the item.
async fn interrupted_chat() -> (World, std::sync::Arc<Interrupted>, Value) {
    let base = World::new().await;
    let store = std::sync::Arc::new(Interrupted {
        inner: store().await,
        mode: std::sync::atomic::AtomicU8::new(0),
    });
    let obj = scp_objectives::engine::Objectives::new(
        store.clone(),
        std::sync::Arc::new(Host(base.state.clone())),
        None,
    );
    obj.migrate().await.unwrap();
    let w = World {
        obj,
        state: base.state,
    };
    w.ok(
        &human(),
        "obj_space_create",
        json!({"slug": "scp", "key": "SCP", "name": "SCP"}),
    )
    .await;
    w.agent("ep_lead");
    w.agent("ep_w");
    w.set_parent("ep_w", "ep_lead");
    w.ok(
        &human(),
        "obj_space_member",
        json!({"space": "scp", "principal": "ep_lead", "role": "member", "tree": true}),
    )
    .await;
    set_ep(&w, "ep_lead", ep(|_| {}));
    set_ep(
        &w,
        "ep_w",
        ep(|s| {
            s.presence = "hibernated".into();
            s.revivable = true;
        }),
    );
    add_member(&w, "ep_bob").await;
    let item = w
        .ok(
            &human(),
            "obj_create",
            json!({"space": "scp", "kind": "issue", "title": "decide", "agent": "ep_w"}),
        )
        .await;
    let (chat, _) = ready_chat(&w, &item).await;
    (w, store, chat)
}

#[tokio::test]
async fn a_chat_turn_whose_confirmation_rolled_back_while_dropped_is_never_published() {
    let (w, store, chat) = interrupted_chat().await;
    let id = chat["id"].as_str().unwrap();
    let turn = w
        .ok(&bob(), "obj_chat_send", json!({"chat": id, "text": "held"}))
        .await;
    w.state.lock().unwrap().chat_messages.clear();
    store.mode.store(2, std::sync::atomic::Ordering::SeqCst);
    let confirm = w.obj.host_chat_sent(id, turn["seq"].as_f64().unwrap());
    assert!(
        tokio::time::timeout(std::time::Duration::from_secs(3), confirm)
            .await
            .is_err()
    );
    w.obj.flush().await;
    assert!(w.state.lock().unwrap().chat_messages.is_empty());
    assert_eq!(
        w.ok(&bob(), "obj_chat_messages", json!({"chat": id})).await["messages"],
        json!([])
    );
}

#[tokio::test]
async fn a_chat_sweep_dropped_after_its_commit_still_publishes_its_purges() {
    let (w, store, chat) = interrupted_chat().await;
    let id = chat["id"].as_str().unwrap();
    w.ok(&bob(), "obj_chat_end", json!({"chat": id})).await;
    w.advance(31 * DAY);
    w.state.lock().unwrap().purged.clear();
    store.mode.store(1, std::sync::atomic::Ordering::SeqCst);
    assert!(
        tokio::time::timeout(std::time::Duration::from_secs(3), w.obj.sweep_chats())
            .await
            .is_err()
    );
    w.obj.flush().await;
    assert_eq!(w.state.lock().unwrap().purged, [format!("chat:{id}")]);
}

#[tokio::test]
async fn a_chat_sweep_that_rolled_back_while_dropped_publishes_nothing() {
    let (w, store, chat) = interrupted_chat().await;
    let id = chat["id"].as_str().unwrap();
    w.ok(&bob(), "obj_chat_end", json!({"chat": id})).await;
    w.advance(31 * DAY);
    w.state.lock().unwrap().purged.clear();
    store.mode.store(2, std::sync::atomic::Ordering::SeqCst);
    assert!(
        tokio::time::timeout(std::time::Duration::from_secs(3), w.obj.sweep_chats())
            .await
            .is_err()
    );
    w.obj.flush().await;
    assert!(w.state.lock().unwrap().purged.is_empty());
    w.obj.sweep_chats().await.unwrap();
    assert_eq!(w.state.lock().unwrap().purged, [format!("chat:{id}")]);
}

#[tokio::test]
async fn a_send_back_wake_replaces_every_message_of_its_update_to_the_target_the_assignments_too() {
    let (w, _, item) = lane().await;
    w.agent("ep_w2");
    w.set_parent("ep_w2", "ep_lead");
    set_ep(
        &w,
        "ep_w2",
        ep(|s| {
            s.presence = "hibernated".into();
            s.revivable = true;
        }),
    );
    w.ok(
        &human(),
        "obj_update",
        json!({"item": item["id"], "set": {"state": "in_review"}}),
    )
    .await;
    {
        let mut s = w.state.lock().unwrap();
        s.requests.clear();
        s.delivered.clear();
    }
    w.ok(
        &human(),
        "obj_update",
        json!({"item": item["id"], "set": {"state": "todo", "agent": "ep_w2"}}),
    )
    .await;
    let s = w.state.lock().unwrap();
    let to: Vec<&str> = s.requests.iter().map(|r| r.to.as_str()).collect();
    assert_eq!(to, ["ep_w2"]);
    assert!(
        !s.delivered
            .iter()
            .any(|d| d.to.iter().any(|t| t == "ep_w2"))
    );
}
