#![cfg(feature = "engine")]
#[path = "support/count.rs"]
mod count;
mod support;

use scp_objectives::engine::{Dialect, ObjSql, Row};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::sync::Arc;
use support::{World, human, store};

const TITLE: &str = "Retry";
const BODY: &str = "Handle empty responses.";
const URL: &str = "https://example.invalid/pr/8";
const FIRST: &str = "07bd3982ea04530f0616e4d301115877abb79836b5658f2641842fb04f21fdc3";
const SECOND: &str = "91f34c94a07f6996d4d216c803679ef6220e6c9ca8dd6935f8028a4941b7475e";
const UNICODE: &str = "4118c5ec330ff51a4217a5faaa16ae0db777c67cfc7b6da651623e7e6c85cd04";
const DECOMPOSED: &str = "e\u{301}\"\\";
const CONTROLS: &str = "\x08\t\n\x0c\r\x01\x1f";
const URLS: [(&str, Option<&str>); 2] = [("https://x/😀", None), ("https://x/\u{e000}", None)];

fn digest(title: &str, body: &str, links: &[(&str, Option<&str>)], epoch: u64) -> String {
    let mut ordered = links.to_vec();
    ordered.sort_unstable_by_key(|link| link.0);
    let input = json!(["review-v1", title, body, ordered, epoch.to_string()]);
    format!("{:x}", Sha256::digest(input.to_string().as_bytes()))
}

#[test]
fn digest_vectors() {
    for (digit, expected) in [("1", FIRST), ("2", SECOND)] {
        let head = digit.repeat(40);
        assert_eq!(digest(TITLE, BODY, &[(URL, Some(&head))], 0), expected);
    }
    let mut links = URLS;
    assert_eq!(digest(DECOMPOSED, CONTROLS, &links, 12), UNICODE);
    links.reverse();
    assert_eq!(digest(DECOMPOSED, CONTROLS, &links, 12), UNICODE);
    assert_ne!(digest("é\"\\", CONTROLS, &links, 12), UNICODE);
}

async fn enabled(sql: Arc<dyn ObjSql>, concurrent: bool) -> World {
    let pg = std::env::var("SCP_TEST_PG_URL").or_else(|_| std::env::var("SCP_RELAY_TEST_PG"));
    let expected = if pg.is_ok() {
        Dialect::Postgres
    } else {
        Dialect::Sqlite
    };
    assert_eq!(sql.dialect(), expected);
    let w = World::with_reviews(sql, concurrent).await;
    assert!(w.obj.reviews_enabled());
    w
}

fn required() -> Value {
    json!({"mode":"required","reviewer":"human"})
}

fn policy(space: &str, review: Value) -> Value {
    json!({"space":space,"set":{"settings":{"review":review}},"reason":"Change review policy"})
}

async fn ok(w: &World, method: &str, params: Value) -> Value {
    w.ok(&human(), method, params).await
}

async fn setup(settings: Value) -> World {
    let w = enabled(store().await, true).await;
    ok(
        &w,
        "obj_space_create",
        json!({
            "slug":"scp","key":"SCP","access":"org_write","settings":settings
        }),
    )
    .await;
    w
}

async fn gated_space() -> World {
    setup(json!({"review":required()})).await
}

async fn issue(w: &World, title: &str) -> Value {
    ok(
        w,
        "obj_create",
        json!({"space":"scp","kind":"issue","title":title}),
    )
    .await
}

async fn get(w: &World, id: &Value) -> Value {
    ok(w, "obj_get", json!({"item":id,"reviews":true})).await
}

async fn update(w: &World, id: &Value, set: Value) -> Value {
    ok(w, "obj_update", json!({"item":id,"set":set})).await
}

async fn history(w: &World, id: &Value) -> Value {
    ok(w, "obj_reviews", json!({"item":id})).await
}

async fn request(w: &World, id: &Value, reviewer: &str) -> Value {
    let pins = history(w, id).await;
    json!({
        "item":id,"reviewer":reviewer,"if_version":pins["version"],
        "if_material":pins["material"],"if_review":pins["latest_id"]
    })
}

async fn approve(w: &World, id: &Value) -> Value {
    let peer = w.member("mb_peer");
    let params = request(w, id, &peer.principal).await;
    let round = ok(w, "obj_review_request", params).await;
    let verdict = w
        .ok(
            &peer,
            "obj_review_decide",
            json!({
                "item":id,"review":round["review"]["id"],"decision":"approved"
            }),
        )
        .await;
    assert_eq!(verdict["review"]["state"], "approved");
    verdict["review"].clone()
}

#[derive(Debug, PartialEq)]
struct Effects {
    rows: Vec<Vec<Row>>,
    journal: Vec<(String, Value)>,
    emitted: usize,
}

async fn effects(w: &World) -> Effects {
    let mut rows = Vec::new();
    for table in [
        "obj_spaces",
        "obj_members",
        "obj_items",
        "obj_review_policy",
        "obj_review_items",
        "obj_reviews",
        "obj_events",
        "obj_notifs",
        "obj_subs",
        "obj_comments",
        "obj_links",
        "obj_relations",
        "obj_external",
        "obj_idem",
        "obj_wakes",
        "obj_terms",
        "obj_records",
        "obj_item_labels",
        "obj_initiative_projects",
        "obj_cycle_days",
    ] {
        let order = match table {
            "obj_terms" => "space, term, item",
            "obj_external" => "space, target, system",
            _ => "1, 2",
        };
        let query = format!("SELECT * FROM {table} ORDER BY {order}");
        rows.push(w.obj.sql().all(&query, &[]).await.unwrap());
    }
    Effects {
        rows,
        journal: w.journal().await,
        emitted: w.state.lock().unwrap().emitted.len(),
    }
}

async fn refused(w: &World, method: &str, params: Value, code: &str, detail: Value) {
    let before = effects(w).await;
    let err = w.call(&human(), method, params.clone()).await.unwrap_err();
    assert_eq!(
        err.code.as_str(),
        code,
        "{method} {params}: {}",
        err.message
    );
    if !detail.is_null() {
        assert_eq!(json!(err.detail), detail, "{method} {params}");
    }
    assert_eq!(effects(w).await, before, "{method} {params}");
}

async fn invalid(w: &World, method: &str, params: Value) {
    refused(w, method, params, "invalid_params", Value::Null).await;
}

async fn gated(w: &World, method: &str, params: Value, reason: &str) {
    refused(w, method, params, "scope_refused", json!({"reason":reason})).await;
}

async fn blocked(w: &World, id: &Value, set: Value, reason: &str) {
    gated(w, "obj_update", json!({"item":id,"set":set}), reason).await;
}

#[tokio::test]
async fn s01_none() {
    for explicit in [false, true] {
        let sql = Arc::new(count::Counting::new(store().await));
        let w = enabled(sql.clone(), explicit).await;
        let none = json!({"mode":"none"});
        let mut create = json!({"slug":"scp","key":"SCP"});
        if explicit {
            create["settings"] = json!({"review":none});
        }
        ok(&w, "obj_space_create", create).await;
        let item = issue(&w, "Ordinary").await;
        let id = &item["id"];
        assert!(item.get("review").is_none());
        let spaces = ok(&w, "obj_spaces", json!({"space":"scp"})).await;
        assert!(spaces["spaces"][0]["settings"].get("review").is_none());
        let spaces = ok(&w, "obj_spaces", json!({"space":"scp","reviews":true})).await;
        assert_eq!(spaces["spaces"][0]["settings"]["review"], none);
        let legacy = ok(&w, "obj_get", json!({"item":id})).await;
        assert!(legacy.get("review").is_none());
        let page = ok(&w, "obj_items", json!({"space":"scp"})).await;
        assert_eq!(page["items"][0]["id"], *id);
        assert!(page["items"][0].get("review").is_none());
        let summary = json!({"mode":"none","latest":null,"material":digest("Ordinary","",&[],0)});
        assert_eq!(get(&w, id).await["review"], summary);
        let context = ok(&w, "obj_context", json!({"item":id})).await;
        assert!(context["item"].get("review").is_none());
        let context = ok(&w, "obj_context", json!({"item":id,"reviews":true})).await;
        assert_eq!(context["item"]["review"], summary);
        let alias = ok(
            &w,
            "obj_get",
            json!({"item":id,"view":"decision","reviews":true}),
        )
        .await;
        assert_eq!(alias["item"]["review"], summary);
        let done = update(&w, id, json!({"state":"done"})).await;
        assert_eq!(done["state_category"], "completed");
        assert!(done.get("review").is_none());
        assert_eq!(get(&w, id).await["state_category"], "completed");
        assert!(sql.take() > 0);
    }
}

async fn read_policy(w: &World, space: &str) -> Value {
    let page = ok(w, "obj_spaces", json!({"space":space,"reviews":true})).await;
    page["spaces"][0]["settings"]["review"].clone()
}

#[tokio::test]
async fn s02_policy() {
    let w = enabled(store().await, false).await;
    for (i, class) in ["orchestrator", "human", "either"].into_iter().enumerate() {
        let review = json!({"mode":"required","reviewer":class});
        let space = ok(
            &w,
            "obj_space_create",
            json!({
                "slug":class,"key":format!("R{i}"),"settings":{"review":review}
            }),
        )
        .await;
        assert_eq!(space["settings"]["review"], review);
        assert_eq!(read_policy(&w, class).await, review);
    }
    let space = ok(
        &w,
        "obj_space_create",
        json!({
            "slug":"scp","key":"SCP","settings":{"review":{
                "mode":"required","reviewer":"human","default_reviewer":"me"
            }}
        }),
    )
    .await;
    let resolved = json!({
        "mode":"required","reviewer":"human","default_reviewer":space["created_by"]
    });
    assert_eq!(space["settings"]["review"], resolved);
    ok(
        &w,
        "obj_space_update",
        json!({"space":"scp","set":{"settings":{"fleet":false}}}),
    )
    .await;
    assert_eq!(read_policy(&w, "scp").await, resolved);
    let cleared = ok(&w, "obj_space_update", policy("scp", required())).await;
    assert_eq!(cleared["settings"]["review"], required());
    for bad in [
        Value::Null,
        json!([]),
        json!({"mode":"required"}),
        json!({"mode":"required","reviewer":"agent"}),
        json!({"mode":"required","reviewer":"human","waiver":true}),
        json!({"mode":"none","reviewer":"human"}),
        json!({"mode":"none","default_reviewer":"me"}),
    ] {
        invalid(&w, "obj_space_update", policy("scp", bad)).await;
    }
    for default in [
        Value::Null,
        json!(["me"]),
        json!("  "),
        json!("contact:remote"),
    ] {
        let mut bad = required();
        bad["default_reviewer"] = default;
        invalid(&w, "obj_space_update", policy("scp", bad)).await;
    }
    let wrong = json!({"mode":"required","reviewer":"orchestrator","default_reviewer":"me"});
    gated(
        &w,
        "obj_space_update",
        policy("scp", wrong),
        "review_ineligible",
    )
    .await;
    let mut missing = required();
    missing["default_reviewer"] = json!("ep_missing");
    refused(
        &w,
        "obj_space_update",
        policy("scp", missing),
        "not_found",
        Value::Null,
    )
    .await;
    assert_eq!(read_policy(&w, "scp").await, required());
}

#[tokio::test]
async fn s03_audit() {
    let w = gated_space().await;
    let item = issue(&w, "Waiting").await;
    let id = &item["id"];
    blocked(&w, id, json!({"state":"done"}), "review_required").await;
    let none = json!({"mode":"none"});
    let set = json!({"settings":{"review":none}});
    let reason = "Finish without a second member";
    for bad in [
        json!({"space":"scp","set":set}),
        json!({"space":"scp","set":set,"reason":"  "}),
        json!({"space":"scp","set":{"name":"Mixed","settings":set["settings"]},"reason":reason}),
    ] {
        invalid(&w, "obj_space_update", bad).await;
    }
    let mut disable = json!({"space":"scp","set":set,"reason":reason});
    let batch = json!({"ops":[{"method":"obj_space_update","params":disable}]});
    refused(&w, "obj_batch", batch, "invalid_params", json!({"op":0})).await;
    disable["client_id"] = json!("disable");
    let changed = ok(&w, "obj_space_update", disable.clone()).await;
    assert_eq!(changed["settings"]["review"], none);
    let once = effects(&w).await;
    assert_eq!(ok(&w, "obj_space_update", disable).await, changed);
    assert_eq!(effects(&w).await, once);
    let page = ok(&w, "obj_events", json!({"space":"scp"})).await;
    let events: Vec<_> = page["events"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["type"] == "space" && e["changes"].get("review").is_some())
        .collect();
    assert_eq!(events.len(), 2);
    for event in &events {
        assert_eq!(event["actor"], human().principal);
    }
    assert_eq!(
        events[0]["changes"],
        json!({"review":{"from":none,"to":required()}})
    );
    assert_eq!(
        events[1]["changes"],
        json!({
            "review":{"from":required(),"to":none},"reason":{"from":null,"to":reason}
        })
    );
    let frames: Vec<_> = w
        .state
        .lock()
        .unwrap()
        .emitted
        .iter()
        .map(|frame| json!(frame.event))
        .collect();
    assert_eq!(json!(frames), page["events"]);
    assert_eq!(
        update(&w, id, json!({"state":"done"})).await["state_category"],
        "completed"
    );
}

#[tokio::test]
async fn s04_self() {
    let w = gated_space().await;
    let item = issue(&w, "No peer").await;
    let id = &item["id"];
    let before = get(&w, id).await;
    let inbox = ok(&w, "obj_inbox", json!({})).await;
    assert!(before.get("review_contributors").is_none());
    assert!(before.get("child_epoch").is_none());
    assert_eq!(
        before["review"],
        json!({
            "mode":"required","material":digest("No peer","",&[],0),"latest":null
        })
    );
    for reviewer in ["me", item["creator"].as_str().unwrap()] {
        let params = request(&w, id, reviewer).await;
        gated(&w, "obj_review_request", params, "review_ineligible").await;
    }
    blocked(&w, id, json!({"state":"done"}), "review_required").await;
    let page = history(&w, id).await;
    assert_eq!(page["reviews"], json!([]));
    assert_eq!(page.get("latest_id"), Some(&Value::Null));
    assert_eq!(get(&w, id).await, before);
    assert_eq!(ok(&w, "obj_inbox", json!({})).await, inbox);
}

#[tokio::test]
async fn s05_empty() {
    let w = gated_space().await;
    let item = ok(
        &w,
        "obj_create",
        json!({
            "space":"scp","kind":"issue","title":"Check","state":"in_review"
        }),
    )
    .await;
    let id = &item["id"];
    let view = get(&w, id).await;
    assert_eq!(view["review"]["material"], digest("Check", "", &[], 0));
    assert_eq!(
        history(&w, id).await,
        json!({
            "reviews":[],"cursor":null,"principals":{},"version":view["version"],
            "material":view["review"]["material"],"latest_id":null
        })
    );
    for filter in [
        json!("review:none reviewer:null"),
        json!({"field":"review","op":"eq","value":"none"}),
        json!({"field":"reviewer","op":"null"}),
    ] {
        let page = ok(
            &w,
            "obj_items",
            json!({"space":"scp","filter":filter,"reviews":true}),
        )
        .await;
        assert_eq!(page["items"].as_array().unwrap().len(), 1);
        assert_eq!(page["items"][0]["id"], *id);
        assert_eq!(page["items"][0]["review"], view["review"]);
    }
    for filter in [
        json!("review:requested"),
        json!("reviewer:me"),
        json!({"field":"reviewer","op":"not_null"}),
    ] {
        let page = ok(
            &w,
            "obj_items",
            json!({"space":"scp","filter":filter,"reviews":true}),
        )
        .await;
        assert_eq!(page["items"], json!([]));
    }
    let page = ok(
        &w,
        "obj_items",
        json!({"space":"scp","view":"decisions","reviews":true}),
    )
    .await;
    assert_eq!(page["items"].as_array().unwrap().len(), 1);
    assert_eq!(page["items"][0]["id"], *id);
    assert_eq!(page["items"][0]["decision_reason"], "review");
}

#[tokio::test]
async fn s06_guards() {
    let w = gated_space().await;
    let item = issue(&w, "Pin").await;
    let id = &item["id"];
    let old = request(&w, id, "me").await;
    let live = update(&w, id, json!({"priority":2})).await;
    refused(
        &w,
        "obj_review_request",
        old,
        "conflict",
        json!({"version":live["version"]}),
    )
    .await;
    let current = request(&w, id, "me").await;
    for (key, value) in [
        ("if_material", json!("0".repeat(64))),
        ("if_review", json!("rvw_missing")),
    ] {
        let mut stale = current.clone();
        stale[key] = value;
        gated(&w, "obj_review_request", stale, "review_stale").await;
    }
    let mut verdict = json!({"item":id,"review":"rvw_missing","decision":"approved"});
    refused(
        &w,
        "obj_review_decide",
        verdict.clone(),
        "not_found",
        Value::Null,
    )
    .await;
    for (key, value) in [
        ("requested_by", json!("me")),
        ("generation", json!(1)),
        ("used_version", json!(2)),
        ("if_material", json!("A".repeat(64))),
    ] {
        let mut forged = current.clone();
        forged[key] = value;
        invalid(&w, "obj_review_request", forged).await;
    }
    let mut omitted = current;
    omitted.as_object_mut().unwrap().remove("if_review");
    invalid(&w, "obj_review_request", omitted).await;
    verdict["reviewer"] = json!("me");
    invalid(&w, "obj_review_decide", verdict).await;
    invalid(
        &w,
        "obj_update",
        json!({"item":id,"set":{"review":{"state":"approved"}}}),
    )
    .await;
}

#[tokio::test]
async fn s07_done() {
    let w = gated_space().await;
    let custom = ok(
        &w,
        "obj_put",
        json!({
            "type":"state","space":"scp","name":"Shipped","category":"completed","needs_human":true
        }),
    )
    .await;
    let parent = issue(&w, "Parent").await;
    let child = ok(
        &w,
        "obj_create",
        json!({
            "parent":parent["id"],"kind":"issue","title":"Child"
        }),
    )
    .await;
    let project = ok(
        &w,
        "obj_create",
        json!({
            "space":"scp","kind":"project","title":"Project"
        }),
    )
    .await;
    let initiative = ok(
        &w,
        "obj_create",
        json!({
            "space":"scp","kind":"initiative","title":"Initiative"
        }),
    )
    .await;
    for item in [parent, child, project, initiative] {
        let id = &item["id"];
        let mut close = if item["kind"] == "issue" {
            blocked(&w, id, json!({"state":custom["id"]}), "review_required").await;
            json!({"state":"done"})
        } else {
            json!({"status":"completed"})
        };
        blocked(&w, id, close.clone(), "review_required").await;
        gated(
            &w,
            "obj_update",
            json!({
                "item":id,"set":close,"if_version":item["version"]
            }),
            "review_required",
        )
        .await;
        close["priority"] = item["priority"].clone();
        invalid(&w, "obj_update", json!({"item":id,"set":close})).await;
        let after = get(&w, id).await;
        assert_eq!(after["version"], item["version"]);
        assert_eq!(after["state_category"], item["state_category"]);
    }
}

#[tokio::test]
async fn s08_defaults() {
    let w = gated_space().await;
    let mut create = json!({"space":"scp","kind":"issue","title":"Imported","state":"done"});
    gated(&w, "obj_create", create.clone(), "review_required").await;
    create["ext_key"] = json!("source:7");
    create["created_at"] = json!("2020-01-01T00:00:00Z");
    gated(&w, "obj_create", create, "review_required").await;
    let template = ok(
        &w,
        "obj_put",
        json!({
            "type":"template","space":"scp","name":"Release","kind":"project","children":[
                {"kind":"issue","title":"Check"},
                {"kind":"issue","title":"Shipped","state":"done"}
            ]
        }),
    )
    .await;
    gated(
        &w,
        "obj_create",
        json!({
            "space":"scp","template":template["id"],"kind":"project","title":"Roll back"
        }),
        "review_required",
    )
    .await;
    let page = ok(
        &w,
        "obj_items",
        json!({"space":"scp","include_archived":true}),
    )
    .await;
    assert_eq!(page["items"], json!([]));
    let none = json!({"mode":"none"});
    for (field, slug) in [("default_state", "default"), ("triage_state", "triage")] {
        let mut settings = json!({});
        settings[field] = json!("done");
        invalid(
            &w,
            "obj_space_update",
            json!({"space":"scp","set":{"settings":settings}}),
        )
        .await;
        settings["review"] = required();
        let mut space = json!({"slug":slug,"key":slug.to_uppercase(),"settings":settings});
        invalid(&w, "obj_space_create", space.clone()).await;
        space["settings"]["review"] = none.clone();
        ok(&w, "obj_space_create", space).await;
        invalid(&w, "obj_space_update", policy(slug, required())).await;
        assert_eq!(read_policy(&w, slug).await, none);
        let state = ok(
            &w,
            "obj_put",
            json!({
                "type":"state","space":"scp","name":field,"category":"unstarted"
            }),
        )
        .await;
        ok(
            &w,
            "obj_space_update",
            json!({
                "space":"scp","set":{"settings":{(field):state["id"]}}
            }),
        )
        .await;
        invalid(
            &w,
            "obj_put",
            json!({
                "type":"state","space":"scp","id":state["id"],"category":"completed"
            }),
        )
        .await;
    }
}

#[tokio::test]
async fn s09_migration() {
    let w = gated_space().await;
    let state = ok(
        &w,
        "obj_put",
        json!({
            "type":"state","space":"scp","name":"Testing","category":"started"
        }),
    )
    .await;
    for title in ["First", "Second"] {
        ok(
            &w,
            "obj_create",
            json!({
                "space":"scp","kind":"issue","state":state["id"],"title":title
            }),
        )
        .await;
    }
    // Approve the row visited first so the next refusal has a use to roll back.
    let rows = w
        .obj
        .sql()
        .all("SELECT id FROM obj_items ORDER BY id", &[])
        .await
        .unwrap();
    assert_eq!(rows.len(), 2);
    let first = json!(rows[0].str("id").unwrap());
    let approval = approve(&w, &first).await;
    let states = json!({"type":"state","space":"scp"});
    let items = json!({"space":"scp","reviews":true});
    let workflow = ok(&w, "obj_records", states.clone()).await;
    let page = ok(&w, "obj_items", items.clone()).await;
    gated(
        &w,
        "obj_rm",
        json!({
            "type":"state","id":state["id"],"space":"scp","move_to":"done"
        }),
        "review_required",
    )
    .await;
    assert_eq!(ok(&w, "obj_records", states).await, workflow);
    assert_eq!(ok(&w, "obj_items", items).await, page);
    assert_eq!(history(&w, &first).await["reviews"], json!([approval]));
    assert_eq!(approval.get("used_version"), Some(&Value::Null));
}

#[tokio::test]
async fn s10_lifecycle() {
    let w = setup(json!({})).await;
    let parent = issue(&w, "Already done").await;
    let done = &parent["id"];
    let child = ok(
        &w,
        "obj_create",
        json!({
            "parent":done,"kind":"issue","title":"Child","state":"done"
        }),
    )
    .await;
    update(&w, done, json!({"state":"done"})).await;
    ok(&w, "obj_space_update", policy("scp", required())).await;
    let item = issue(&w, "Cancel").await;
    let id = &item["id"];
    let duplicate = issue(&w, "Duplicate").await;
    ok(
        &w,
        "obj_put",
        json!({
            "type":"relation","item":duplicate["id"],"relation":"duplicate","to":id
        }),
    )
    .await;
    assert_eq!(
        get(&w, &duplicate["id"]).await["state_category"],
        "canceled"
    );
    update(&w, id, json!({"state":"canceled"})).await;
    let archived = update(&w, id, json!({"archived":true})).await;
    assert!(archived["archived_at"].is_string());
    let restored = update(&w, id, json!({"archived":false})).await;
    assert_eq!(restored.get("archived_at"), Some(&Value::Null));
    assert_eq!(restored["state_category"], "canceled");
    update(&w, id, json!({"state":"todo"})).await;
    blocked(&w, id, json!({"state":"done"}), "review_required").await;
    blocked(&w, id, json!({"archived":true}), "close_first").await;
    gated(
        &w,
        "obj_create",
        json!({
            "space":"scp","kind":"issue","title":"Hidden","archived":true
        }),
        "close_first",
    )
    .await;

    let edited = update(&w, done, json!({"priority":2})).await;
    assert_eq!(edited["state_category"], "completed");
    assert_eq!(edited["priority"], 2);
    blocked(&w, done, json!({"title":"Changed"}), "reopen_first").await;
    blocked(&w, done, json!({"body":"Added"}), "reopen_first").await;
    gated(
        &w,
        "obj_put",
        json!({
            "type":"link","item":done,"url":"https://example.invalid/new"
        }),
        "reopen_first",
    )
    .await;
    gated(
        &w,
        "obj_create",
        json!({
            "parent":done,"kind":"issue","title":"New"
        }),
        "reopen_first",
    )
    .await;
    blocked(&w, &child["id"], json!({"state":"todo"}), "reopen_first").await;

    update(&w, done, json!({"state":"todo"})).await;
    update(&w, done, json!({"body":"Added"})).await;
    let close = json!({"state":"done"});
    blocked(&w, done, close.clone(), "review_required").await;
    let first = approve(&w, done).await;
    let closed = update(&w, done, close.clone()).await;
    assert_eq!(closed["state_category"], "completed");
    update(&w, done, json!({"state":"todo"})).await;
    blocked(&w, done, close.clone(), "review_required").await;
    let fresh = approve(&w, done).await;
    assert_ne!(fresh["id"], first["id"]);
    let again = update(&w, done, close).await;
    assert_eq!(again["state_category"], "completed");
    let page = history(&w, done).await;
    assert_eq!(page["reviews"].as_array().unwrap().len(), 2);
    for (i, round, result) in [(0, fresh, again), (1, first, closed)] {
        assert_eq!(page["reviews"][i]["id"], round["id"]);
        assert_eq!(page["reviews"][i]["used_version"], result["version"]);
    }
}

#[tokio::test]
async fn s11_batch() {
    let w = setup(json!({"review":required(),"mirrors":{"tracker":{
        "enabled":true,"direction":"both","owns":{"state":"external"}
    }}}))
    .await;
    let item = issue(&w, "Original").await;
    let id = &item["id"];
    let batch = json!({"ops":[
        {"method":"obj_update","params":{"item":id,"set":{"title":"Revised"}}},
        {"method":"obj_put","params":{"type":"comment","item":"$0","body":"Ready"}},
        {"method":"obj_update","params":{"item":"$0.id","set":{"state":"done"}}}
    ]});
    refused(
        &w,
        "obj_batch",
        batch,
        "scope_refused",
        json!({"op":2,"reason":"review_required"}),
    )
    .await;
    let before = get(&w, id).await;
    assert_eq!(before["title"], item["title"]);
    assert_eq!(before["version"], item["version"]);
    assert_eq!(before["comments_count"], 0);
    let comments = ok(&w, "obj_records", json!({"type":"comment","item":id})).await;
    assert_eq!(comments["records"], json!([]));

    let external = json!({"tracker":{"id":"7","synced_version":"v1"}});
    let synced = update(&w, id, json!({"external":external})).await;
    gated(
        &w,
        "obj_update",
        json!({
            "item":id,"set":{"state":"done"},"if_version":synced["version"]
        }),
        "review_required",
    )
    .await;
    invalid(
        &w,
        "obj_update",
        json!({"item":id,"set":{
            "state":"done","external":{"tracker":{"id":"7","synced_version":"v2"}}
        }}),
    )
    .await;
    let after = get(&w, id).await;
    assert_eq!(after["external"], external);
    assert_eq!(after["version"], synced["version"]);
    assert_eq!(after["state"], "backlog");
}

async fn material(w: &World, id: &Value) -> String {
    get(w, id).await["review"]["material"]
        .as_str()
        .unwrap()
        .to_owned()
}

async fn link(w: &World, id: &Value, url: &str, kind: &str, sha: &str) -> Value {
    ok(
        w,
        "obj_put",
        json!({
            "type":"link","item":id,"url":url,"kind":kind,"meta":{"sha":sha}
        }),
    )
    .await
}

async fn administrative_edits(w: &World, id: &Value, expected: &str) {
    let project = ok(
        w,
        "obj_create",
        json!({
            "space":"scp","kind":"project","title":"Release"
        }),
    )
    .await;
    let initiative = ok(
        w,
        "obj_create",
        json!({
            "space":"scp","kind":"initiative","title":"Roadmap"
        }),
    )
    .await;
    let sibling = ok(
        w,
        "obj_create",
        json!({
            "parent":project["id"],"kind":"issue","title":"Sibling"
        }),
    )
    .await;
    let label = ok(
        w,
        "obj_put",
        json!({"type":"label","space":"scp","name":"Label"}),
    )
    .await;
    let milestone = ok(
        w,
        "obj_put",
        json!({
            "type":"milestone","item":project["id"],"name":"Milestone"
        }),
    )
    .await;
    let cycle = ok(
        w,
        "obj_put",
        json!({
            "type":"cycle","space":"scp","starts_on":"2099-01-01","ends_on":"2099-01-07"
        }),
    )
    .await;
    let original = get(w, id).await;
    for set in [
        json!({"title":original["title"],"body":original["body"]}),
        json!({"priority":2}),
        json!({"labels":[label["id"]]}),
        json!({"estimate":5}),
        json!({"due":"2099-01-03"}),
        json!({"owner":null}),
        json!({"owner":human().principal}),
        json!({"agent":null}),
        json!({"state":"in_review"}),
        json!({"parent":project["id"]}),
        json!({"rank":{"before":sibling["id"]}}),
        json!({"cycle":cycle["id"]}),
        json!({"milestone":milestone["id"]}),
        json!({"ext_key":"import:7"}),
        json!({"external":{"tracker":{"id":"8"}}}),
    ] {
        update(w, id, set.clone()).await;
        assert_eq!(material(w, id).await, expected, "{set}");
    }
    ok(w, "obj_subscribe", json!({"item":id,"on":false})).await;
    ok(
        w,
        "obj_put",
        json!({"type":"comment","item":id,"body":"Discuss"}),
    )
    .await;
    ok(
        w,
        "obj_put",
        json!({
            "type":"relation","item":id,"relation":"related","to":sibling["id"]
        }),
    )
    .await;
    assert_eq!(material(w, id).await, expected);
    let prior = material(w, &project["id"]).await;
    update(
        w,
        &project["id"],
        json!({
            "start_on":"2099-01-01","target_on":"2099-01-03","members":[human().principal],
            "initiatives":[initiative["id"]],"slug":"release-two"
        }),
    )
    .await;
    ok(
        w,
        "obj_put",
        json!({
            "type":"update","item":project["id"],"health":"at_risk","body":"Delayed"
        }),
    )
    .await;
    assert_eq!(material(w, &project["id"]).await, prior);
}

#[tokio::test]
async fn s12_material() {
    let w = gated_space().await;
    let item = ok(
        &w,
        "obj_create",
        json!({
            "space":"scp","kind":"issue","title":TITLE,"body":BODY
        }),
    )
    .await;
    let id = &item["id"];
    let bare = digest(TITLE, BODY, &[], 0);
    assert_eq!(material(&w, id).await, bare);
    let sha = "2".repeat(40);
    let pr = link(&w, id, URL, "pr", &"1".repeat(40)).await;
    assert_eq!(material(&w, id).await, FIRST);
    link(&w, id, URL, "pr", &sha).await;
    assert_eq!(material(&w, id).await, SECOND);
    assert_eq!(
        history(&w, id).await["material"],
        digest(TITLE, BODY, &[(URL, Some(&sha))], 0)
    );
    ok(
        &w,
        "obj_put",
        json!({
            "type":"link","item":id,"url":URL,"kind":"pr","title":"Updated","signal":"review",
            "meta":{"sha":sha,"checks":"pass","state":"open","review":"approved"}
        }),
    )
    .await;
    assert_eq!(material(&w, id).await, SECOND);
    ok(
        &w,
        "obj_put",
        json!({"type":"link","id":pr["id"],"archived":true}),
    )
    .await;
    assert_eq!(material(&w, id).await, bare);
    let restored = link(&w, id, URL, "pr", &sha).await;
    assert_eq!(restored["id"], pr["id"]);
    assert_eq!(material(&w, id).await, SECOND);
    ok(&w, "obj_rm", json!({"type":"link","id":pr["id"]})).await;
    assert_eq!(material(&w, id).await, bare);

    let title = "Re\u{301}try \"🧪\"\\";
    let body = "a\x08\t\n\x0c\r\x1b\\\"\r\né";
    update(&w, id, json!({"title":title})).await;
    assert_eq!(material(&w, id).await, digest(title, BODY, &[], 0));
    update(&w, id, json!({"body":body})).await;
    let stored = get(&w, id).await;
    assert_eq!(stored["title"], title);
    assert_eq!(stored["body"], body);
    assert_eq!(stored["review"]["material"], digest(title, body, &[], 0));
    let a = "https://example.invalid/\u{e000}";
    let b = "https://example.invalid/🧪";
    link(&w, id, b, "doc", &sha).await;
    link(&w, id, a, "pr", "").await;
    let expected = digest(title, body, &[(a, None), (b, None)], 0);
    assert_eq!(material(&w, id).await, expected);
    link(&w, id, a, "pr", &sha).await;
    let with_head = digest(title, body, &[(a, Some(&sha)), (b, None)], 0);
    assert_eq!(material(&w, id).await, with_head);
    link(&w, id, a, "doc", &sha).await;
    assert_eq!(material(&w, id).await, expected);
    administrative_edits(&w, id, &expected).await;

    let unicode = ok(
        &w,
        "obj_create",
        json!({
            "space":"scp","kind":"issue","title":DECOMPOSED,"body":CONTROLS
        }),
    )
    .await;
    let parent = &unicode["id"];
    link(&w, parent, URLS[0].0, "doc", &sha).await;
    link(&w, parent, URLS[1].0, "pr", "").await;
    for i in 1..=12 {
        ok(
            &w,
            "obj_create",
            json!({
                "parent":parent,"kind":"issue","title":format!("Part {i}")
            }),
        )
        .await;
    }
    let actual = material(&w, parent).await;
    assert_eq!(actual, digest(DECOMPOSED, CONTROLS, &URLS, 12));
    assert_eq!(actual, UNICODE);
}

async fn check_epoch(w: &World, parent: &Value, epoch: u64) {
    let id = &parent["id"];
    let rows = w
        .obj
        .sql()
        .all(
            "SELECT child_epoch FROM obj_items WHERE id = ?",
            &[id.as_str().unwrap().into()],
        )
        .await
        .unwrap();
    assert_eq!(rows[0].int("child_epoch").unwrap(), epoch as i64);
    let view = get(w, id).await;
    assert_eq!(view["version"], parent["version"]);
    assert_eq!(view["updated_at"], parent["updated_at"]);
    assert_eq!(view["review"]["mode"], "none");
    assert_eq!(
        view["review"]["material"],
        digest(parent["title"].as_str().unwrap(), "", &[], epoch)
    );
}

#[tokio::test]
async fn s13_epoch() {
    let w = setup(json!({})).await;
    let first = issue(&w, "First").await;
    let second = issue(&w, "Second").await;
    check_epoch(&w, &first, 0).await;
    check_epoch(&w, &second, 0).await;
    w.advance(1000);
    let child = ok(
        &w,
        "obj_create",
        json!({
            "parent":first["id"],"kind":"issue","title":"Child"
        }),
    )
    .await;
    check_epoch(&w, &first, 1).await;
    check_epoch(&w, &second, 0).await;
    let grandchild = ok(
        &w,
        "obj_create",
        json!({
            "parent":child["id"],"kind":"issue","title":"Grandchild"
        }),
    )
    .await;
    update(&w, &grandchild["id"], json!({"state":"done"})).await;
    update(&w, &grandchild["id"], json!({"state":"todo"})).await;
    check_epoch(&w, &child, 2).await;
    check_epoch(&w, &first, 1).await;
    check_epoch(&w, &second, 0).await;
    for (set, a, b) in [
        (json!({"title":"Edited"}), 1, 0),
        (json!({"state":"in_progress"}), 1, 0),
        (json!({"state":"done"}), 1, 0),
        (json!({"state":"todo"}), 2, 0),
        (json!({"state":"canceled"}), 2, 0),
        (json!({"archived":true}), 2, 0),
        (json!({"archived":false}), 3, 0),
        (json!({"state":"todo"}), 4, 0),
        (json!({"parent":second["id"]}), 4, 1),
        (json!({"state":"done"}), 4, 1),
        (json!({"parent":first["id"],"state":"todo"}), 5, 1),
    ] {
        w.advance(1000);
        update(&w, &child["id"], set).await;
        check_epoch(&w, &first, a).await;
        check_epoch(&w, &second, b).await;
    }
    let batch = json!({"ops":[
        {"method":"obj_create","params":{"parent":first["id"],"kind":"issue","title":"Temporary"}},
        {"method":"obj_update","params":{"item":"$0","set":{"parent":"$0"}}}
    ]});
    refused(&w, "obj_batch", batch, "invalid_params", json!({"op":1})).await;
    check_epoch(&w, &first, 5).await;
    check_epoch(&w, &second, 1).await;
}
