#![cfg(feature = "engine")]
#[path = "support/count.rs"]
mod count;
mod support;

use count::Counting;
use scp_objectives::{
    engine::{Ctx, Dialect, HIDDEN_ITEM_TEXT, ObjEndpointState, ObjTarget, Row, query},
    types::ObjCaller,
};
use serde_json::{Value, json};
use std::sync::{Arc, atomic::Ordering};
use support::{World, human, store};

const PEER: &str = "mb_peer";
const ROOT: &str = "ep_root";
const WORKER: &str = "ep_worker";
const LEAD: &str = "ep_lead";
const OWNER: &str = "mb_owner";

async fn setup(private: bool, concurrent: bool) -> (World, Arc<Counting>) {
    let sql = Arc::new(Counting::new(store().await));
    let w = World::with_reviews(sql.clone(), concurrent).await;
    let pg = std::env::var("SCP_TEST_PG_URL").or_else(|_| std::env::var("SCP_RELAY_TEST_PG"));
    let expected = if pg.is_ok() {
        Dialect::Postgres
    } else {
        Dialect::Sqlite
    };
    assert_eq!(w.obj.sql().dialect(), expected);
    assert!(w.obj.reviews_enabled());
    for (agent, controller) in [(ROOT, PEER), (WORKER, OWNER), (LEAD, OWNER)] {
        w.agent(agent);
        w.member(controller);
        w.state
            .lock()
            .unwrap()
            .controllers
            .insert(agent.into(), Some(controller.into()));
    }
    let access = if private { "private" } else { "org_write" };
    w.ok(
        &human(),
        "obj_space_create",
        json!({
            "slug":"work", "key":"WK", "access":access,
            "settings":{"review":{"mode":"required","reviewer":"either"}}
        }),
    )
    .await;
    if private {
        for id in [PEER, ROOT, WORKER, OWNER] {
            w.ok(
                &human(),
                "obj_space_member",
                json!({
                    "space":"work", "principal":id, "role":"member"
                }),
            )
            .await;
        }
    }
    (w, sql)
}

async fn create(w: &World, fields: Value) -> String {
    let mut p = json!({"space":"work","title":"Work","kind":"issue"});
    p.as_object_mut()
        .unwrap()
        .extend(fields.as_object().unwrap().clone());
    w.ok(&human(), "obj_create", p).await["id"]
        .as_str()
        .unwrap()
        .to_owned()
}

async fn get(w: &World, item: &str) -> Value {
    w.ok(&human(), "obj_get", json!({"item":item,"reviews":true}))
        .await
}

async fn set(w: &World, item: &str, fields: Value) -> Value {
    w.ok(&human(), "obj_update", json!({"item":item,"set":fields}))
        .await
}

async fn history(w: &World, item: &str) -> Value {
    w.ok(&human(), "obj_reviews", json!({"item":item})).await
}

async fn events(w: &World, item: &str) -> Vec<Value> {
    let page = w
        .ok(&human(), "obj_events", json!({"space":"work","item":item}))
        .await;
    let frames: Vec<_> = w
        .state
        .lock()
        .unwrap()
        .emitted
        .iter()
        .filter(|e| e.item.as_deref() == Some(item))
        .map(|e| json!(e.event))
        .collect();
    assert_eq!(page["events"], json!(frames));
    frames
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
        "obj_spaces ORDER BY id",
        "obj_items ORDER BY id",
        "obj_reviews ORDER BY id",
        "obj_review_items ORDER BY item",
        "obj_events ORDER BY space, seq",
        "obj_notifs ORDER BY id",
        "obj_wakes ORDER BY item, at, outcome",
        "obj_idem ORDER BY caller, client_id",
        "obj_subs ORDER BY target, principal",
        "obj_comments ORDER BY id",
        "obj_links ORDER BY id",
    ] {
        rows.push(
            w.obj
                .sql()
                .all(&format!("SELECT * FROM {table}"), &[])
                .await
                .unwrap(),
        );
    }
    Effects {
        rows,
        journal: w.journal().await,
        emitted: w.state.lock().unwrap().emitted.len(),
    }
}

async fn refused(w: &World, caller: &ObjCaller, method: &str, p: Value, reason: &str) {
    let before = effects(w).await;
    let error = w.call(caller, method, p).await.unwrap_err();
    assert_eq!(error.code.as_str(), "scope_refused");
    assert_eq!(error.detail.unwrap()["reason"], reason);
    assert_eq!(effects(w).await, before);
}

async fn blocked(w: &World, item: &str) {
    refused(
        w,
        &human(),
        "obj_update",
        json!({
            "item":item,"set":{"state":"done"}
        }),
        "review_required",
    )
    .await;
}

async fn pins(w: &World, item: &str, reviewer: &str) -> Value {
    let page = history(w, item).await;
    json!({
        "item":item, "reviewer":reviewer, "if_version":page["version"],
        "if_review":page["latest_id"], "if_material":page["material"]
    })
}

async fn request(w: &World, item: &str, reviewer: &str, by: &ObjCaller) -> Value {
    let p = pins(w, item, reviewer).await;
    w.ok(by, "obj_review_request", p).await["review"].clone()
}

fn approve(round: &Value) -> Value {
    json!({"item":round["item"],"review":round["id"],"decision":"approved"})
}

async fn approved(w: &World, item: &str, reviewer: &ObjCaller) -> Value {
    let r = request(w, item, &reviewer.principal, &human()).await;
    w.ok(reviewer, "obj_review_decide", approve(&r)).await["review"].clone()
}

fn send_back(round: &Value) -> Value {
    json!({
        "item":round["item"],"review":round["id"],
        "decision":"changes_requested","comment":"Please revise",
        "client_id":format!("send-{}", round["id"].as_str().unwrap())
    })
}

fn link(item: &str, sha: &str) -> Value {
    json!({"item":item,"type":"link","kind":"pr","url":"https://example.invalid/pr/8",
           "meta":{"sha":sha.repeat(40)}})
}

#[tokio::test]
async fn e2_rounds() {
    let (w, _) = setup(false, false).await;
    let root = w.agent(ROOT);
    let id = create(&w, json!({"state":"in_review"})).await;
    let before = get(&w, &id).await;
    let stale = pins(&w, &id, ROOT).await;
    w.ok(&human(), "obj_put", link(&id, "1")).await;
    refused(&w, &human(), "obj_review_request", stale, "review_stale").await;
    let mut p = pins(&w, &id, ROOT).await;
    p["client_id"] = json!("first");
    let mark = effects(&w).await;
    for (note, code) in [
        (Value::Null, "invalid_params"),
        (json!(" "), "invalid_params"),
        (json!("é".repeat(8193)), "too_large"),
        (json!("scp_t_secret"), "secret_refused"),
    ] {
        p["request_note"] = note;
        assert_eq!(
            w.code(&human(), "obj_review_request", p.clone()).await,
            code
        );
    }
    assert_eq!(effects(&w).await, mark);
    p["request_note"] = json!("é".repeat(8192));
    w.advance(1000);
    let first = w.ok(&human(), "obj_review_request", p.clone()).await;
    let second = request(&w, &id, ROOT, &human()).await;
    refused(
        &w,
        &root,
        "obj_review_decide",
        approve(&first["review"]),
        "review_stale",
    )
    .await;
    let mark = effects(&w).await;
    let mut vote = send_back(&second);
    vote.as_object_mut().unwrap().remove("comment");
    assert_eq!(
        w.code(&root, "obj_review_decide", vote.clone()).await,
        "invalid_params"
    );
    vote["comment"] = json!("🧪".repeat(4097));
    assert_eq!(
        w.code(&root, "obj_review_decide", vote.clone()).await,
        "too_large"
    );
    vote["comment"] = json!("scp_t_secret");
    assert_eq!(
        w.code(&root, "obj_review_decide", vote).await,
        "secret_refused"
    );
    assert_eq!(effects(&w).await, mark);
    let current = get(&w, &id).await;
    assert_eq!(current["version"], before["version"]);
    assert_eq!(current["updated_at"], before["updated_at"]);
    let sent = w.ok(&root, "obj_review_decide", send_back(&second)).await;
    assert_eq!(sent["review"]["comment"], "Please revise");
    assert_eq!(get(&w, &id).await["state"], "in_progress");
    blocked(&w, &id).await;

    let third = request(&w, &id, ROOT, &human()).await;
    set(&w, &id, json!({"priority":2})).await;
    let mut vote = approve(&third);
    vote["comment"] = json!("Approved as submitted");
    vote["client_id"] = json!("approve");
    let answer = w.ok(&root, "obj_review_decide", vote.clone()).await;
    assert!(answer.get("wake").is_none());
    set(&w, &id, json!({"priority":1})).await;
    let done = set(&w, &id, json!({"state":"done"})).await;
    assert_eq!(done["version"], third["version"].as_i64().unwrap() + 3);
    let page = w
        .ok(&root, "obj_reviews", json!({"item":id,"limit":2}))
        .await;
    let mut used = answer["review"].clone();
    used["used_version"] = done["version"].clone();
    assert_eq!(page["reviews"], json!([used, sent["review"]]));
    assert_eq!(page["latest_id"], third["id"]);
    assert_eq!(page["principals"][ROOT]["kind"], "agent");
    assert!(!page.to_string().contains("reviewer_controller"));
    assert_eq!(
        page["cursor"],
        query::encode_cursor(&[json!(id), second["request_seq"].clone()])
    );
    let rest = w
        .ok(
            &root,
            "obj_reviews",
            json!({"item":id,"cursor":page["cursor"]}),
        )
        .await;
    assert_eq!(rest["cursor"], Value::Null);
    assert_eq!(rest["latest_id"], third["id"]);
    assert_eq!(rest["reviews"].as_array().unwrap().len(), 1);
    let old = &rest["reviews"][0];
    assert_eq!(old["id"], first["review"]["id"]);
    assert_eq!(old["dismissal"], "replaced");
    assert_eq!(old["request_note"], p["request_note"]);
    let other = create(&w, json!({})).await;
    for bad in [
        json!({"item":other,"cursor":page["cursor"]}),
        json!({"item":id,"cursor":query::encode_cursor(&[json!(id),json!(0)])}),
        json!({"item":id,"limit":0}),
        json!({"item":id,"client_id":"read"}),
    ] {
        assert_eq!(w.code(&root, "obj_reviews", bad).await, "invalid_params");
    }
    set(&w, &id, json!({"state":"todo"})).await;
    blocked(&w, &id).await;
    let mark = effects(&w).await;
    assert_eq!(w.ok(&human(), "obj_review_request", p.clone()).await, first);
    assert_eq!(w.ok(&root, "obj_review_decide", vote).await, answer);
    p["request_note"] = json!("Other");
    assert_eq!(
        w.code(&human(), "obj_review_request", p).await,
        "invalid_params"
    );
    assert_eq!(effects(&w).await, mark);

    let original = approved(&w, &other, &root).await;
    let replace = pins(&w, &other, PEER).await;
    let bad = pins(&w, &other, "me").await;
    refused(&w, &human(), "obj_review_request", bad, "review_ineligible").await;
    assert_eq!(history(&w, &other).await["reviews"], json!([original]));
    let next = request(&w, &other, PEER, &human()).await;
    refused(&w, &human(), "obj_review_request", replace, "review_stale").await;
    let replaced = history(&w, &other).await;
    let dismissed = &replaced["reviews"][1];
    assert_eq!(dismissed["id"], original["id"]);
    assert_eq!(dismissed["dismissal"], "replaced");
    assert_eq!(dismissed["decision"], "approved");
    assert_eq!(dismissed["decided_at"], original["decided_at"]);
    assert_eq!(dismissed["dismissed_at"], next["requested_at"]);
    blocked(&w, &other).await;
}

#[tokio::test]
async fn e3_revert() {
    let (w, _) = setup(false, true).await;
    let peer = w.member(PEER);
    for decide in [false, true] {
        for cause in [
            "title",
            "body",
            "head",
            "remove",
            "child",
            "ineligible",
            "canceled",
        ] {
            let id = create(&w, json!({"state":"todo"})).await;
            let pr = w.ok(&human(), "obj_put", link(&id, "1")).await;
            let round = if decide {
                approved(&w, &id, &peer).await
            } else {
                request(&w, &id, PEER, &human()).await
            };
            set(&w, &id, json!({"priority":1})).await;
            let mut checks = link(&id, "1");
            checks["title"] = json!("Checks passed");
            w.ok(&human(), "obj_put", checks).await;
            assert_eq!(history(&w, &id).await["reviews"], json!([round]));
            let mut child = None;
            match cause {
                "ineligible" => {
                    set(&w, &id, json!({"title":"Other","owner":PEER})).await;
                }
                "canceled" => {
                    set(
                        &w,
                        &id,
                        json!({"title":"Other","owner":PEER,"state":"canceled"}),
                    )
                    .await;
                }
                "title" => {
                    set(&w, &id, json!({"title":"Other"})).await;
                }
                "body" => {
                    set(&w, &id, json!({"body":"More"})).await;
                }
                "head" => {
                    w.ok(&human(), "obj_put", link(&id, "2")).await;
                }
                "remove" => {
                    w.ok(&human(), "obj_rm", json!({"type":"link","id":pr["id"]}))
                        .await;
                }
                "child" => child = Some(create(&w, json!({"parent":id})).await),
                _ => unreachable!(),
            }
            let expected = match cause {
                "ineligible" | "canceled" => cause,
                _ => "material_changed",
            };
            let after = history(&w, &id).await;
            assert_ne!(after["material"], round["material"]);
            let dismissed = &after["reviews"][0];
            assert_eq!(dismissed["id"], round["id"]);
            assert_eq!(dismissed["state"], "dismissed");
            assert_eq!(dismissed["dismissal"], expected);
            assert_eq!(dismissed["decision"], round["decision"]);
            assert_eq!(dismissed["decided_at"], round["decided_at"]);
            w.advance(1000);
            match cause {
                "head" | "remove" => {
                    w.ok(&human(), "obj_put", link(&id, "1")).await;
                }
                "child" => {
                    set(&w, &child.unwrap(), json!({"parent":null})).await;
                }
                _ => {
                    set(
                        &w,
                        &id,
                        json!({
                            "title":"Work","body":"","state":"todo","owner":"me"
                        }),
                    )
                    .await;
                }
            }
            let reverted = history(&w, &id).await;
            assert_eq!(reverted["reviews"], after["reviews"]);
            assert_eq!(reverted["material"] == round["material"], cause != "child");
            let log = events(&w, &id).await;
            let dismissals: Vec<_> = log
                .iter()
                .filter(|e| e["changes"]["review"]["to"]["state"] == "dismissed")
                .collect();
            assert_eq!(dismissals.len(), 1);
            assert_eq!(
                dismissals[0]["changes"]["review"]["to"]["dismissal"],
                expected
            );
            assert_eq!(
                dismissals[0]["changes"]["review"]["from"]["state"],
                round["state"]
            );
            blocked(&w, &id).await;
        }
    }
    for (reason, change, undo) in [
        (
            "space_archived",
            json!({"archived":true,"access":"private"}),
            json!({"archived":false,"access":"org_write"}),
        ),
        (
            "policy_changed",
            json!({"settings":{"review":{"mode":"none"}}}),
            json!({"settings":{"review":{"mode":"required","reviewer":"either"}}}),
        ),
    ] {
        let id = create(&w, json!({})).await;
        approved(&w, &id, &peer).await;
        for fields in [change, undo] {
            w.ok(
                &human(),
                "obj_space_update",
                json!({
                    "space":"work","set":fields,"reason":"Adjust review"
                }),
            )
            .await;
            w.advance(1000);
        }
        assert_eq!(history(&w, &id).await["reviews"][0]["dismissal"], reason);
        let log = events(&w, &id).await;
        assert_eq!(
            log.iter()
                .filter(|e| e["summary"] == "Independent review dismissed")
                .count(),
            1
        );
        blocked(&w, &id).await;
    }
}

async fn default_reviewer(w: &World, reviewer: &str) {
    w.ok(
        &human(),
        "obj_space_update",
        json!({
            "space":"work","reason":"Route hand-backs",
            "set":{"settings":{"review":{
                "mode":"required","reviewer":"either","default_reviewer":reviewer
            }}}
        }),
    )
    .await;
}

fn handback(id: &str, links: usize) -> Value {
    let mut ops = vec![json!({"method":"obj_put","params":{
        "type":"comment","kind":"handback","item":id,"body":"Ready"
    }})];
    for i in 0..links {
        let mut p = link(&format!("${i}.item"), "1");
        p["url"] = json!(format!("https://example.invalid/pr/{}", 8 + i));
        ops.push(json!({"method":"obj_put","params":p}));
    }
    ops.push(json!({"method":"obj_update","params":{
        "item":format!("${links}.item"),"set":{"state":"in_review"}
    }}));
    ops.push(json!({"method":"obj_release","params":{"agent":WORKER,"to":"parent"}}));
    json!({"ops":ops})
}

async fn handback_notice(cause: &str) {
    let (w, _) = setup(false, false).await;
    default_reviewer(&w, if cause == "self" { WORKER } else { ROOT }).await;
    if cause == "contributor" {
        w.state.lock().unwrap().controllers.remove(WORKER);
    }
    let id = create(&w, json!({"agent":WORKER})).await;
    match cause {
        "gone" => {
            w.change(&[ROOT.into()], None, |s| {
                s.principals.remove(ROOT);
            })
            .await
            .unwrap();
        }
        "unbound" => {
            w.change(&[ROOT.into()], Some(ROOT), |s| {
                s.controllers.insert(ROOT.into(), None);
            })
            .await
            .unwrap();
        }
        "parent" => w.set_parent(WORKER, ROOT),
        _ => {}
    }
    let caller = match cause {
        "system" => Ctx::system().caller,
        "requester" => {
            w.state.lock().unwrap().controllers.remove(WORKER);
            w.agent(WORKER)
        }
        _ => human(),
    };
    let mut batch = handback(&id, 1);
    batch["client_id"] = json!("batch");
    let comment = &mut batch["ops"][0]["params"];
    comment["client_id"] = json!("comment");
    if cause == "gone" {
        comment["body"] = json!("🧪".repeat(16384));
    }
    let out = w.ok(&caller, "obj_batch", batch.clone()).await;
    let prefix = if cause == "gone" {
        "🧪".repeat(16377)
    } else {
        "Ready".to_owned()
    };
    let notice = if cause == "contributor" {
        "A contributor to this item could not be identified, so it cannot be approved. Open a new item for this work."
    } else {
        "A reviewer must be named."
    };
    let expected = format!("{prefix}\n\n{notice}");
    assert_eq!(out["results"][0]["body"], expected);
    assert_eq!(out["results"][3], json!({"moved":1}));
    let stored = w
        .ok(&human(), "obj_records", json!({"item":id,"type":"comment"}))
        .await;
    assert_eq!(stored["records"][0]["body"], expected);
    let item = get(&w, &id).await;
    assert_eq!(item["state"], "in_review");
    assert_eq!(
        item["agent"],
        if cause == "parent" {
            json!(ROOT)
        } else {
            Value::Null
        }
    );
    assert_eq!(history(&w, &id).await["reviews"], json!([]));
    let before = effects(&w).await;
    let p = batch["ops"][0]["params"].clone();
    assert_eq!(w.ok(&caller, "obj_put", p).await, out["results"][0]);
    assert_eq!(w.ok(&caller, "obj_batch", batch).await, out);
    assert_eq!(effects(&w).await, before);
}

async fn handback_mismatch() {
    let (w, _) = setup(false, true).await;
    let id = create(&w, json!({"agent":WORKER})).await;
    let plain = w.ok(&human(), "obj_batch", handback(&id, 0)).await;
    assert_eq!(plain["results"][0]["body"], "Ready");
    default_reviewer(&w, PEER).await;
    for case in [
        "noop", "blocked", "canceled", "gap", "none", "comment", "move", "release",
    ] {
        let state = match case {
            "noop" => "in_review",
            "canceled" => "canceled",
            _ => "todo",
        };
        set(&w, &id, json!({"agent":WORKER,"state":state})).await;
        let mut batch = handback(&id, 1);
        let ops = &mut batch["ops"];
        match case {
            "blocked" => ops[2]["params"]["set"]["state"] = json!("blocked"),
            "gap" => {
                ops[1]["params"]["item"] = json!(create(&w, json!({})).await);
                ops[2]["params"]["item"] = json!(id);
            }
            "none" => ops[3]["params"]["to"] = json!("none"),
            "comment" => {
                ops[0]["params"]["client_id"] = json!("prior-comment");
                w.ok(&human(), "obj_put", ops[0]["params"].clone()).await;
            }
            "move" => {
                ops[2]["params"]["item"] = json!(id);
                ops[2]["params"]["client_id"] = json!("prior-move");
                w.ok(&human(), "obj_update", ops[2]["params"].clone()).await;
            }
            "release" => {
                ops[3]["params"]["client_id"] = json!("prior-release");
                w.ok(&human(), "obj_release", ops[3]["params"].clone())
                    .await;
                set(&w, &id, json!({"agent":WORKER})).await;
            }
            _ => {}
        }
        let out = w.ok(&human(), "obj_batch", batch).await;
        assert_eq!(out["results"][0]["body"], "Ready");
        if case == "release" {
            assert_eq!(get(&w, &id).await["agent"], WORKER);
        }
        assert_eq!(history(&w, &id).await["reviews"], json!([]));
    }
    set(&w, &id, json!({"state":"todo","agent":LEAD})).await;
    w.ok(&human(), "obj_put", link(&id, "1")).await;
    let approval = approved(&w, &id, &w.agent(ROOT)).await;
    for moved in [0, 1] {
        if moved == 1 {
            create(&w, json!({"agent":WORKER})).await;
        }
        set(&w, &id, json!({"state":"todo"})).await;
        let out = w.ok(&human(), "obj_batch", handback(&id, 1)).await;
        assert_eq!(out["results"][3]["moved"], moved);
        assert_eq!(history(&w, &id).await["reviews"], json!([approval]));
    }
    set(&w, &id, json!({"state":"done"})).await;
}

#[tokio::test]
async fn e4_handback() {
    let (w, _) = setup(false, true).await;
    let worker = w.agent(WORKER);
    w.set_parent(WORKER, LEAD);
    default_reviewer(&w, ROOT).await;
    let id = create(&w, json!({"agent":WORKER})).await;
    let other = create(&w, json!({"agent":WORKER,"state":"in_review"})).await;
    w.ok(&human(), "obj_put", link(&id, "1")).await;
    let original = approved(&w, &id, &w.agent(ROOT)).await;
    let stale = pins(&w, &id, ROOT).await;
    let mut batch = handback(&id, 1);
    batch["client_id"] = json!("release");
    let out = w.ok(&worker, "obj_batch", batch.clone()).await;
    assert_eq!(out["results"][0]["body"], "Ready");
    assert_eq!(out["results"][3]["moved"], 2);
    let after = get(&w, &id).await;
    assert_eq!(after["state"], "in_review");
    assert_eq!(after["agent"], LEAD);
    assert_eq!(after["version"], stale["if_version"].as_i64().unwrap() + 2);
    let rounds = history(&w, &id).await;
    assert_eq!(rounds["reviews"].as_array().unwrap().len(), 2);
    let fresh = &rounds["reviews"][0];
    assert_eq!(fresh["state"], "requested");
    assert_eq!(fresh["reviewer"], ROOT);
    assert_eq!(fresh["requested_by"], WORKER);
    assert_eq!(fresh["version"], after["version"]);
    assert_eq!(fresh["material"], after["review"]["material"]);
    assert_eq!(rounds["reviews"][1]["id"], original["id"]);
    assert_eq!(rounds["reviews"][1]["dismissal"], "replaced");
    assert_eq!(history(&w, &other).await["reviews"], json!([]));
    let log = events(&w, &id).await;
    assert_eq!(log.last().unwrap()["seq"], fresh["request_seq"]);
    let mark = effects(&w).await;
    assert_eq!(w.ok(&worker, "obj_batch", batch).await, out);
    let err = w
        .call(&human(), "obj_review_request", stale)
        .await
        .unwrap_err();
    assert_eq!(err.code.as_str(), "conflict");
    assert_eq!(err.detail.unwrap()["version"], after["version"]);
    assert_eq!(effects(&w).await, mark);

    for n in [0, 2] {
        let item = create(&w, json!({"agent":WORKER})).await;
        let mut p = handback(&item, n);
        p["ops"][n + 2]["params"]
            .as_object_mut()
            .unwrap()
            .remove("to");
        w.ok(&human(), "obj_batch", p).await;
        let got = get(&w, &item).await;
        assert_eq!(got["links_count"], n);
        assert_eq!(got["review"]["latest"]["reviewer"], ROOT);
        assert_eq!(
            got["review"]["latest"]["material"],
            got["review"]["material"]
        );
    }
    let item = create(&w, json!({"agent":WORKER})).await;
    let mut batch = handback(&item, 2);
    batch["client_id"] = json!("failed");
    batch["ops"][0]["params"]["client_id"] = json!("failed-comment");
    let fault = match w.obj.sql().dialect() {
        Dialect::Sqlite => {
            "CREATE TRIGGER fail_request BEFORE INSERT ON obj_reviews
                            BEGIN SELECT RAISE(ABORT, 'no storage'); END"
        }
        Dialect::Postgres => {
            "ALTER TABLE obj_reviews ADD CONSTRAINT fail_request CHECK (false) NOT VALID"
        }
    };
    w.obj.sql().all(fault, &[]).await.unwrap();
    let before = effects(&w).await;
    let err = w.call(&human(), "obj_batch", batch).await.unwrap_err();
    assert_eq!(err.code.as_str(), "unavailable");
    assert_eq!(err.detail.unwrap()["op"], 4);
    assert_eq!(effects(&w).await, before);

    handback_mismatch().await;
    for cause in [
        "gone",
        "self",
        "unbound",
        "parent",
        "system",
        "contributor",
        "requester",
    ] {
        handback_notice(cause).await;
    }
}

#[tokio::test]
async fn e5_grants() {
    let (w, sql) = setup(false, false).await;
    let id = create(&w, json!({})).await;
    let spec = json!({"item":id,"kind":"issue"});
    let rpc = json!({"granter":human().principal,"endpoint":WORKER,"objective":spec});
    let system = Ctx::system().caller;
    let root = w.agent(ROOT);
    let initial = approved(&w, &id, &root).await;
    let before = effects(&w).await;
    sql.fail_group.store(true, Ordering::Relaxed);
    assert_eq!(
        w.code(&system, "obj_grant_map", rpc.clone()).await,
        "unavailable"
    );
    assert_eq!(effects(&w).await, before);

    let barrier = w.state.lock().unwrap().barrier.clone();
    let pin = barrier.read().await;
    let mut pending = None;
    w.obj
        .sql()
        .transaction(Box::pin(async {
            sql.fail_group.store(true, Ordering::Relaxed);
            let failed = w
                .obj
                .map_objective(&human(), WORKER, spec.as_object().unwrap(), "Part", None)
                .await;
            assert_eq!(failed.unwrap_err().code.as_str(), "unavailable");
            assert_eq!(effects(&w).await, before);
            let (mapped, out) = w
                .obj
                .map_objective(&human(), WORKER, spec.as_object().unwrap(), "Part", None)
                .await?;
            assert_eq!(mapped["short_id"], "WK-2");
            assert!(!out.is_empty());
            assert_eq!(w.state.lock().unwrap().emitted.len(), before.emitted);
            pending = Some(out);
            Ok(Value::Null)
        }))
        .await
        .unwrap();
    drop(pin);
    w.obj.publish(pending.unwrap()).await;
    let rounds = history(&w, &id).await;
    assert_eq!(rounds["reviews"][0]["id"], initial["id"]);
    assert_eq!(rounds["reviews"][0]["dismissal"], "material_changed");
    assert_ne!(rounds["material"], initial["material"]);
    approved(&w, &id, &root).await;
    set(&w, &id, json!({"state":"done"})).await;
    refused(
        &w,
        &human(),
        "obj_create",
        json!({
            "kind":"issue","parent":id,"title":"Refused","agent":WORKER
        }),
        "reopen_first",
    )
    .await;
    let before = effects(&w).await;
    // Force upkeep inside each savepoint before the completed parent rejects the child.
    w.advance(86_400_000);
    assert_eq!(w.ok(&system, "obj_grant_map", rpc).await, Value::Null);
    assert_eq!(effects(&w).await, before);
    let pin = barrier.read().await;
    w.obj
        .sql()
        .transaction(Box::pin(async {
            let (mapped, out) = w
                .obj
                .map_objective(&human(), WORKER, spec.as_object().unwrap(), "Refused", None)
                .await?;
            assert!(mapped.is_null() && out.is_empty());
            assert_eq!(w.obj.sql().in_write_transaction(), Some(true));
            assert_eq!(effects(&w).await, before);
            Ok(Value::Null)
        }))
        .await
        .unwrap();
    drop(pin);
    assert_eq!(effects(&w).await, before);
    let next = create(&w, json!({})).await;
    assert_eq!(get(&w, &next).await["number"], 3);

    set(&w, &id, json!({"state":"todo"})).await;
    request(&w, &id, ROOT, &human()).await;
    w.ok(&root, "obj_claim", json!({"item":id})).await;
    assert_eq!(
        history(&w, &id).await["reviews"][0]["dismissal"],
        "ineligible"
    );
    w.ok(&root, "obj_claim", json!({"item":id,"release":true}))
        .await;
    let p = pins(&w, &id, ROOT).await;
    refused(&w, &human(), "obj_review_request", p, "review_ineligible").await;
    let prior = approved(&w, &id, &w.member(OWNER)).await;
    w.ok(&root, "obj_claim", json!({"item":id})).await;
    assert_eq!(history(&w, &id).await["reviews"][0], prior);
    let mark = w.state.lock().unwrap().emitted.len();
    let pin = barrier.read().await;
    let mut pending = None;
    w.obj
        .sql()
        .transaction(Box::pin(async {
            let (moved, out) = w.obj.release_in_tx(ROOT, Some(WORKER)).await?;
            assert_eq!(moved, 1);
            assert_eq!(w.state.lock().unwrap().emitted.len(), mark);
            pending = Some(out);
            Ok(Value::Null)
        }))
        .await
        .unwrap();
    drop(pin);
    w.obj.publish(pending.unwrap()).await;
    let log = events(&w, &id).await;
    let tail = &log[log.len() - 2..];
    assert_eq!(
        tail[0]["changes"]["agent"],
        json!({"from":ROOT,"to":WORKER})
    );
    assert_eq!(tail[1]["actor"], "system");
    assert_eq!(
        tail[1]["changes"]["review"]["to"]["dismissal"],
        "ineligible"
    );
    let rows = w
        .obj
        .sql()
        .all(
            "SELECT last_agent, review_contributors FROM obj_items WHERE id = ?",
            &[id.as_str().into()],
        )
        .await
        .unwrap();
    assert_eq!(rows[0].str("last_agent").unwrap(), ROOT);
    let ids: Vec<String> =
        serde_json::from_str(&rows[0].str("review_contributors").unwrap()).unwrap();
    for controller in [PEER, OWNER, "ep_human"] {
        assert!(ids.iter().any(|id| id == controller));
    }
    assert_eq!(w.obj.release(WORKER, None).await.unwrap(), 2);
    assert_eq!(get(&w, &id).await["agent"], Value::Null);
    let p = pins(&w, &id, OWNER).await;
    refused(&w, &human(), "obj_review_request", p, "review_ineligible").await;
    blocked(&w, &id).await;
}

fn endpoint(w: &World, presence: &str) {
    w.state.lock().unwrap().endpoints.insert(
        WORKER.into(),
        ObjEndpointState {
            presence: presence.into(),
            ..Default::default()
        },
    );
}

async fn check_wake(
    w: &World,
    round: &Value,
    out: &Value,
    target: Option<&str>,
    outcome: &str,
) -> Value {
    let item = round["item"].as_str().unwrap();
    assert_eq!(out["wake"], json!({"target":target,"outcome":outcome}));
    assert_eq!(out["review"]["state"], "changes_requested");
    assert_eq!(history(w, item).await["reviews"][0], out["review"]);
    let log = events(w, item).await;
    let wakes: Vec<_> = log.iter().filter(|e| e["type"] == "woke").collect();
    let rows = w
        .obj
        .sql()
        .all(
            "SELECT by, reason, outcome FROM obj_wakes WHERE item = ? ORDER BY at",
            &[item.into()],
        )
        .await
        .unwrap();
    assert_eq!(rows.len(), wakes.len());
    let seq = round["request_seq"].as_i64().unwrap();
    let verdict = log.iter().find(|e| e["seq"] == seq + 1).unwrap();
    assert_eq!(verdict["actor"], round["reviewer"]);
    assert_eq!(verdict["type"], "updated");
    assert_eq!(verdict["summary"], "Independent review requested changes");
    assert_eq!(
        verdict["changes"]["review"]["to"],
        json!({
            "id":round["id"],"state":"changes_requested","dismissal":null,"used_version":null
        })
    );
    let after: Vec<_> = wakes
        .iter()
        .filter(|e| e["seq"].as_i64().unwrap() > seq)
        .collect();
    assert_eq!(after.len(), 1);
    let wake = wakes.last().unwrap();
    assert_eq!(wake["actor"], round["reviewer"]);
    assert_eq!(
        wake["changes"]["wake"],
        json!({
            "from":null, "to":{"reason":"sent_back","target":target,"outcome":outcome}
        })
    );
    let row = rows.last().unwrap();
    assert_eq!(row.str("reason").unwrap(), "sent_back");
    assert_eq!(row.str("outcome").unwrap(), outcome);
    assert_eq!(round["reviewer"], row.str("by").unwrap());
    wake["seq"].clone()
}

async fn dispatch_once(w: &World, presence: &str, outcome: &str, same: bool) {
    endpoint(w, presence);
    let state = if same { "in_progress" } else { "in_review" };
    let reviewer = if same { w.agent(ROOT) } else { w.member(PEER) };
    let id = create(w, json!({"agent":WORKER,"state":state})).await;
    let round = request(w, &id, &reviewer.principal, &w.agent(WORKER)).await;
    let mark = w.journal().await.len();
    let params = send_back(&round);
    let out = w.ok(&reviewer, "obj_review_decide", params.clone()).await;
    let seq = check_wake(w, &round, &out, Some(WORKER), outcome).await;
    let after = get(w, &id).await;
    assert_eq!(after["state"], "in_progress");
    assert_eq!(after["version"], if same { 1 } else { 2 });
    assert_eq!(after["agent"], WORKER);
    assert_eq!(after["owner"], human().principal);
    let log = events(w, &id).await;
    let changes: Vec<_> = log
        .iter()
        .filter(|e| e["seq"].as_i64() > round["request_seq"].as_i64())
        .map(|e| e["type"].as_str().unwrap())
        .collect();
    if same {
        assert_eq!(changes, ["updated", "woke"]);
    } else {
        assert_eq!(changes, ["updated", "state", "woke"]);
    }
    let journal = w.journal().await;
    assert_eq!(journal.len(), mark + 1);
    let (kind, msg) = &journal[mark];
    assert_eq!(msg["actor"], reviewer.principal);
    assert_eq!(msg["obj"]["seq"], seq);
    assert_eq!(msg["obj"]["item"], id);
    assert_eq!(msg["obj"]["type"], "woke");
    if outcome == "live" {
        assert_eq!(kind, "delivery");
        assert_eq!(msg["to"], json!([WORKER]));
    } else {
        assert_eq!(kind, "request");
        assert_eq!(msg["to"], WORKER);
        assert_eq!(msg["strict"], false);
        assert_eq!(msg["kind"], "request");
    }
    let mark = effects(w).await;
    assert_eq!(w.ok(&reviewer, "obj_review_decide", params).await, out);
    assert_eq!(effects(w).await, mark);
}

async fn late_change(presence: &str, reassign: bool) {
    let (w, _) = setup(true, true).await;
    endpoint(&w, presence);
    let peer = w.member(PEER);
    w.ok(
        &human(),
        "obj_space_member",
        json!({
            "space":"work","principal":PEER,"role":"admin"
        }),
    )
    .await;
    let id = create(&w, json!({"state":"in_review","agent":WORKER})).await;
    let round = request(&w, &id, PEER, &w.agent(WORKER)).await;
    let params = send_back(&round);
    let decide = json!({"method":"obj_review_decide","params":params});
    let change = if reassign {
        json!({"method":"obj_update","params":{"item":id,"set":{"agent":ROOT}}})
    } else {
        json!({"method":"obj_space_member","params":{"space":"work","principal":WORKER,"remove":true}})
    };
    let batch = json!({"ops":[decide,decide,change],"client_id":"batch"});
    let mark = w.journal().await.len();
    let out = w.ok(&peer, "obj_batch", batch.clone()).await;
    let result = &out["results"][0];
    assert_eq!(out["results"][1], *result);
    check_wake(&w, &round, result, Some(WORKER), "skipped").await;
    let after = get(&w, &id).await;
    assert_eq!(after["state"], "in_progress");
    assert_eq!(after["agent"], if reassign { ROOT } else { WORKER });
    let journal = w.journal().await;
    for (kind, msg) in &journal[mark..] {
        assert!(reassign);
        assert_eq!(kind, "delivery");
        assert_eq!(msg["obj"]["type"], "assigned");
    }
    let cached = w
        .obj
        .sql()
        .all("SELECT client_id, result FROM obj_idem", &[])
        .await
        .unwrap();
    assert_eq!(cached.len(), 2);
    for row in cached {
        let saved: Value = serde_json::from_str(&row.str("result").unwrap()).unwrap();
        assert_eq!(
            &saved,
            if row.str("client_id").unwrap() == "batch" {
                &out
            } else {
                result
            }
        );
    }
    let mark = effects(&w).await;
    assert_eq!(w.ok(&peer, "obj_batch", batch).await, out);
    assert_eq!(w.ok(&peer, "obj_review_decide", params).await, *result);
    assert_eq!(effects(&w).await, mark);
}

#[tokio::test]
async fn skipped_wake_replays_shared_batch_key() {
    let (w, _) = setup(false, true).await;
    endpoint(&w, "online");
    let peer = w.member(PEER);
    let id = create(&w, json!({"state":"in_review","agent":WORKER})).await;
    let round = request(&w, &id, PEER, &human()).await;
    let params = send_back(&round);
    let op = json!({"method":"obj_review_decide","params":params});
    let batch = json!({"client_id":params["client_id"],"ops":[op,op]});
    w.state.lock().unwrap().refuse_dispatch = true;
    let out = w.ok(&peer, "obj_batch", batch.clone()).await;
    w.state.lock().unwrap().refuse_dispatch = false;
    let result = &out["results"][0];
    assert_eq!(out["results"][1], *result);
    check_wake(&w, &round, result, Some(WORKER), "skipped").await;
    let after = effects(&w).await;
    assert_eq!(w.ok(&peer, "obj_batch", batch).await, out);
    assert_eq!(effects(&w).await, after);
}

#[tokio::test]
async fn postgres_wake_survives_row_update() {
    if std::env::var("SCP_TEST_PG_URL")
        .or_else(|_| std::env::var("SCP_RELAY_TEST_PG"))
        .is_err()
    {
        return;
    }
    let (w, _) = setup(false, false).await;
    let sql = w.obj.sql();
    sql.all(
        "CREATE FUNCTION touch_wake() RETURNS trigger LANGUAGE plpgsql AS $$
         BEGIN
           UPDATE obj_wakes SET outcome = NEW.outcome WHERE item = NEW.item AND at = NEW.at;
           RETURN NEW;
         END; $$",
        &[],
    )
    .await
    .unwrap();
    sql.all(
        "CREATE TRIGGER touch_wake AFTER INSERT ON obj_wakes
         FOR EACH ROW EXECUTE FUNCTION touch_wake()",
        &[],
    )
    .await
    .unwrap();
    dispatch_failure(&w, "online").await;
}

async fn dispatch_failure(w: &World, presence: &str) {
    endpoint(w, presence);
    let root = w.agent(ROOT);
    let id = create(w, json!({"state":"in_review","agent":WORKER})).await;
    let round = request(w, &id, ROOT, &human()).await;
    let p = send_back(&round);
    let before = effects(w).await;
    w.state.lock().unwrap().fail_after_enlist = true;
    assert_eq!(
        w.code(&root, "obj_review_decide", p.clone()).await,
        "unavailable"
    );
    assert_eq!(effects(w).await, before);
    {
        let mut state = w.state.lock().unwrap();
        state.fail_after_enlist = false;
        state.refuse_dispatch = true;
    }
    let out = w.ok(&root, "obj_review_decide", p.clone()).await;
    w.state.lock().unwrap().refuse_dispatch = false;
    check_wake(w, &round, &out, Some(WORKER), "skipped").await;
    assert_eq!(get(w, &id).await["state"], "in_progress");
    assert_eq!(w.ok(&root, "obj_review_decide", p).await, out);
    assert_eq!(w.journal().await, before.journal);
}

async fn fresh_lane() {
    let (w, _) = setup(true, false).await;
    let peer = w.member(PEER);
    for cause in ["absent", "missing", "retired", "roleless"] {
        let target = (cause != "absent").then_some(WORKER);
        let id = create(&w, json!({"agent":target,"state":"in_review"})).await;
        if cause == "retired" || cause == "roleless" {
            endpoint(&w, "online");
            if cause == "retired" {
                w.state
                    .lock()
                    .unwrap()
                    .endpoints
                    .get_mut(WORKER)
                    .unwrap()
                    .retired = true;
            } else {
                w.ok(
                    &human(),
                    "obj_space_member",
                    json!({
                        "space":"work","principal":WORKER,"remove":true
                    }),
                )
                .await;
            }
        }
        let round = request(&w, &id, PEER, &human()).await;
        let before = w.journal().await;
        let out = w.ok(&peer, "obj_review_decide", send_back(&round)).await;
        check_wake(&w, &round, &out, target, "fresh").await;
        assert_eq!(w.journal().await, before);
        let ns = w.obj.sql().all(
            "SELECT principal, reason FROM obj_notifs WHERE item = ? AND event = '' ORDER BY principal",
            &[id.as_str().into()],
        ).await.unwrap();
        assert_eq!(ns.len(), 1);
        assert_eq!(ns[0].str("principal").unwrap(), "ep_human");
        assert_eq!(ns[0].str("reason").unwrap(), "review");
    }
}

async fn released_wake() {
    let (w, _) = setup(false, true).await;
    w.set_parent(WORKER, LEAD);
    endpoint(&w, "hibernated");
    default_reviewer(&w, ROOT).await;
    let id = create(&w, json!({"agent":WORKER})).await;
    w.ok(&human(), "obj_batch", handback(&id, 0)).await;
    assert_eq!(get(&w, &id).await["agent"], LEAD);
    let root = w.agent(ROOT);
    let page = history(&w, &id).await;
    let first = &page["reviews"][0];
    let mark = w.journal().await.len();
    let out = w.ok(&root, "obj_review_decide", send_back(first)).await;
    check_wake(&w, first, &out, Some(WORKER), "waking").await;
    w.advance(1000);
    let second = request(&w, &id, ROOT, &human()).await;
    let out = w.ok(&root, "obj_review_decide", send_back(&second)).await;
    check_wake(&w, &second, &out, Some(WORKER), "throttled").await;
    let journal = w.journal().await;
    let requests: Vec<_> = journal[mark..]
        .iter()
        .filter(|(k, _)| k == "request")
        .collect();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].1["to"], WORKER);
    assert!(
        journal[mark..]
            .iter()
            .all(|(_, d)| d["to"] != json!([WORKER]))
    );
    assert!(
        w.obj
            .sql()
            .all("SELECT id FROM obj_notifs WHERE event = ''", &[],)
            .await
            .unwrap()
            .is_empty()
    );

    w.advance(3_601_000);
    set(&w, &id, json!({"state":"in_review"})).await;
    let round = request(&w, &id, ROOT, &w.agent(LEAD)).await;
    let mark = w.journal().await.len();
    let out = w.ok(&root, "obj_review_decide", send_back(&round)).await;
    check_wake(&w, &round, &out, Some(WORKER), "waking").await;
    let journal = w.journal().await;
    assert_eq!(journal.len(), mark + 2);
    assert_eq!(journal[mark].0, "delivery");
    assert_eq!(journal[mark].1["to"], json!([LEAD]));
    assert_eq!(journal[mark].1["obj"]["type"], "updated");
    assert_eq!(journal[mark + 1].0, "request");
    assert_eq!(journal[mark + 1].1["to"], WORKER);
}

async fn state_fallbacks() {
    let (w, _) = setup(false, false).await;
    let peer = w.member(PEER);
    w.ok(
        &human(),
        "obj_put",
        json!({
            "type":"state","space":"work","id":"in_progress","needs_human":true
        }),
    )
    .await;
    let id = create(&w, json!({"state":"in_review","agent":WORKER})).await;
    let round = request(&w, &id, PEER, &human()).await;
    let out = w.ok(&peer, "obj_review_decide", send_back(&round)).await;
    check_wake(&w, &round, &out, Some(WORKER), "fresh").await;
    let same = get(&w, &id).await;
    assert_eq!(same["version"], 1);
    assert_eq!(same["state"], "in_review");
    let other = w
        .ok(
            &human(),
            "obj_put",
            json!({
                "type":"state","space":"work","category":"started","name":"Working","position":1
            }),
        )
        .await;
    w.advance(1000);
    let round = request(&w, &id, PEER, &human()).await;
    let out = w.ok(&peer, "obj_review_decide", send_back(&round)).await;
    check_wake(&w, &round, &out, Some(WORKER), "throttled").await;
    let after = get(&w, &id).await;
    assert_eq!(after["state"], other["id"]);
    assert_eq!(after["agent"], WORKER);
    assert_eq!(after["version"], 2);
    w.ok(
        &human(),
        "obj_put",
        json!({
            "type":"state","space":"work","id":"in_progress","needs_human":false
        }),
    )
    .await;
    for kind in ["issue", "project", "initiative"] {
        let id = create(&w, json!({"kind":kind})).await;
        let round = request(&w, &id, PEER, &human()).await;
        let out = w.ok(&peer, "obj_review_decide", send_back(&round)).await;
        check_wake(&w, &round, &out, None, "fresh").await;
        let key = if kind == "issue" { "state" } else { "status" };
        assert_eq!(get(&w, &id).await[key], "in_progress");
    }
}

#[tokio::test]
async fn e6_dispatch() {
    let (w, _) = setup(false, true).await;
    for (presence, outcome) in [
        ("online", "live"),
        ("hibernated", "waking"),
        ("offline", "queued"),
    ] {
        for same in [false, true] {
            dispatch_once(&w, presence, outcome, same).await;
        }
    }
    for presence in ["online", "hibernated"] {
        dispatch_failure(&w, presence).await;
        for reassign in [false, true] {
            late_change(presence, reassign).await;
        }
    }
    fresh_lane().await;
    released_wake().await;
    state_fallbacks().await;
}

fn decisions(reviews: bool, cursor: &Value) -> Value {
    json!({"view":"decisions","reviews":reviews,"count":true,"limit":1,"cursor":cursor})
}

async fn peer_pages(concurrent: bool) {
    let (w, sql) = setup(false, concurrent).await;
    let peer = w.member(PEER);
    let id = create(&w, json!({})).await;
    w.ok(&human(), "obj_put", link(&id, "1")).await;
    w.ok(
        &human(),
        "obj_put",
        json!({
            "type":"link","item":id,"kind":"doc","url":"https://example.invalid/docs"
        }),
    )
    .await;
    let mut owned = Vec::new();
    for sha in ["2", "3"] {
        let other = create(&w, json!({"owner":PEER,"state":"in_review","priority":1})).await;
        let pr = w.ok(&human(), "obj_put", link(&other, sha)).await;
        if sha == "3" {
            w.ok(&human(), "obj_rm", json!({"type":"link","id":pr["id"]}))
                .await;
        }
        owned.push(other);
    }
    let round = request(&w, &id, PEER, &human()).await;
    sql.signed.lock().unwrap().clear();
    sql.take();
    let page = w.ok(&peer, "obj_items", json!({"reviews":true})).await;
    {
        let queries = sql.signed.lock().unwrap();
        assert_eq!(sql.take(), queries.values().sum::<usize>());
        for source in ["FROM obj_links", "FROM obj_review_items"] {
            let reads: usize = queries
                .iter()
                .filter(|(q, _)| q.contains(source))
                .map(|(_, n)| *n)
                .sum();
            assert_eq!(reads, 1, "{queries:?}");
        }
    }
    assert_eq!(page["items"].as_array().unwrap().len(), 3);
    for item in page["items"].as_array().unwrap() {
        let single = get(&w, item["id"].as_str().unwrap()).await;
        assert_eq!(item["review"], single["review"]);
        assert_eq!(item["links_count"], single["links_count"]);
        let count = if item["id"] == id {
            2
        } else if item["id"] == owned[0] {
            1
        } else {
            0
        };
        assert_eq!(item["links_count"], count);
    }
    for (filter, count) in [
        (json!("review:requested reviewer:me"), 1),
        (json!("review:none reviewer:null"), 2),
        (json!("-review:approved,dismissed has:reviewer"), 1),
        (json!("-reviewer:me"), 2),
        (json!({"field":"reviewer","op":"null"}), 2),
        (json!({"field":"reviewer","op":"not_null"}), 1),
        (json!({"field":"reviewer","op":"in","value":[null,PEER]}), 3),
        (
            json!({"field":"reviewer","op":"nin","value":[null,PEER]}),
            0,
        ),
        (json!({"field":"review","op":"neq","value":"requested"}), 2),
    ] {
        let page = w
            .ok(&peer, "obj_items", json!({"filter":filter,"count":true}))
            .await;
        assert_eq!(page["total"], count, "{filter}");
        assert!(page["items"][0].get("review").is_none());
    }
    for bad in [
        json!("review:pending"),
        json!({"field":"reviewer","op":"lt","value":"me"}),
    ] {
        assert_eq!(
            w.code(&peer, "obj_items", json!({"filter":bad})).await,
            "invalid_params"
        );
    }
    let inbox = w.ok(&peer, "obj_inbox", json!({"unread":true})).await;
    assert!(
        inbox["notifications"]
            .as_array()
            .unwrap()
            .iter()
            .any(|n| { n["seq"] == round["request_seq"] && n["reason"] == "assigned" })
    );
    w.ok(&peer, "obj_inbox_mark", json!({"all":true,"read":true}))
        .await;
    assert_eq!(w.obj.unread(PEER).await.unwrap(), 0);
    w.ok(&peer, "obj_inbox_mark", json!({"all":true,"archived":true}))
        .await;
    let first = w
        .ok(&peer, "obj_items", decisions(true, &Value::Null))
        .await;
    assert_eq!(first["total"], 3);
    let item = &first["items"][0];
    assert_eq!(item["id"], id);
    assert_eq!(item["decision_reason"], "peer_review");
    assert_eq!(
        item["review"]["latest"],
        json!({
            "id":round["id"],"reviewer":PEER,"requested_by":human().principal,
            "state":"requested","material":round["material"],"version":1,"used_version":null
        })
    );
    assert_eq!(first["principals"][PEER]["kind"], "member");
    let second = w
        .ok(&peer, "obj_items", decisions(true, &first["cursor"]))
        .await;
    let last = w
        .ok(&peer, "obj_items", decisions(true, &second["cursor"]))
        .await;
    owned.sort();
    for (page, expected) in [&second, &last].into_iter().zip(&owned) {
        assert_eq!(page["total"], 3);
        assert_eq!(page["items"][0]["decision_reason"], "review");
        assert_eq!(page["items"][0]["id"], expected.as_str());
    }
    assert!(last["cursor"].is_null());
    let legacy = w
        .ok(&peer, "obj_items", decisions(false, &Value::Null))
        .await;
    assert_eq!(legacy["total"], 2);
    assert_eq!(legacy["items"][0]["id"], owned[0]);
    assert!(legacy["items"][0].get("review").is_none());
    let mut bad = query::decode_cursor(&first["cursor"], 7).unwrap();
    assert_eq!(bad[6], "peer_review");
    bad[6] = json!("review");
    for invalid in [
        decisions(false, &first["cursor"]),
        decisions(true, &legacy["cursor"]),
        decisions(true, &json!(query::encode_cursor(&bad))),
    ] {
        assert_eq!(w.code(&peer, "obj_items", invalid).await, "invalid_params");
    }
    let root = w.agent(ROOT);
    assert_eq!(
        w.ok(&root, "obj_items", decisions(true, &Value::Null))
            .await["total"],
        0
    );
    for method in ["obj_context", "obj_get"] {
        for reviews in [true, false] {
            let mut p = json!({"item":id,"reviews":reviews});
            if method == "obj_get" {
                p["view"] = json!("decision");
            }
            let ctx = w.ok(&peer, method, p).await;
            if reviews {
                assert_eq!(ctx["reason"], "peer_review");
                assert_eq!(ctx["item"]["review"], item["review"]);
                assert_eq!(ctx["principals"][PEER]["id"], PEER);
            } else {
                assert!(ctx["reason"].is_null());
                assert!(ctx["item"].get("review").is_none());
            }
        }
    }
    w.ok(&peer, "obj_review_decide", approve(&round)).await;
    assert_eq!(
        w.ok(&peer, "obj_items", decisions(true, &Value::Null))
            .await["total"],
        2
    );
    let done = set(&w, &id, json!({"state":"done"})).await;
    let approved = json!({"filter":"review:approved reviewer:me"});
    assert_eq!(
        w.ok(&peer, "obj_items", approved.clone()).await["items"][0]["id"],
        id
    );
    set(&w, &id, json!({"state":"todo"})).await;
    assert_eq!(w.ok(&peer, "obj_items", approved).await["items"], json!([]));
    let page = w
        .ok(
            &peer,
            "obj_items",
            json!({
                "reviews":true,"filter":"review:none reviewer:null"
            }),
        )
        .await;
    let reopened = page["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["id"] == id)
        .unwrap();
    assert_eq!(
        reopened["review"]["latest"]["used_version"],
        done["version"]
    );

    w.ok(
        &human(),
        "obj_space_create",
        json!({
            "slug":"other","key":"OT","access":"org_write",
            "settings":{"review":{"mode":"required","reviewer":"either"}}
        }),
    )
    .await;
    let other = create(&w, json!({"space":"other","title":"Alpha"})).await;
    request(&w, &other, PEER, &human()).await;
    request(&w, &id, PEER, &human()).await;
    let mut p = decisions(true, &Value::Null);
    p["sort"] = json!([{"field":"title","dir":"asc"}]);
    for expected in [&other, &id, &owned[0], &owned[1]] {
        let page = w.ok(&peer, "obj_items", p.clone()).await;
        assert_eq!(page["total"], 4);
        assert_eq!(page["items"][0]["id"], expected.as_str());
        p["cursor"] = page["cursor"].clone();
    }
    assert!(p["cursor"].is_null());
}

async fn round_events() {
    let (w, _) = setup(false, true).await;
    let root = w.agent(ROOT);
    let worker = w.agent(WORKER);
    let id = create(&w, json!({"agent":WORKER})).await;
    let mut params = pins(&w, &id, ROOT).await;
    let note = "Only in the review";
    params["request_note"] = json!(note);
    let mark = w.journal().await.len();
    let first = w.ok(&worker, "obj_review_request", params).await;
    let mut vote = approve(&first["review"]);
    vote["comment"] = json!(note);
    w.ok(&root, "obj_review_decide", vote).await;
    let journal = w.journal().await;
    assert_eq!(journal.len(), mark + 2);
    for ((kind, msg), to) in journal[mark..].iter().zip([ROOT, WORKER]) {
        assert_eq!(kind, "delivery");
        assert_eq!(msg["to"], json!([to]));
        assert_eq!(msg["obj"]["type"], "updated");
        assert!(!msg.to_string().contains(note));
    }
    set(&w, &id, json!({"body":"Revised"})).await;
    set(&w, &id, json!({"priority":1})).await;
    let second = approved(&w, &id, &root).await;
    let done = set(&w, &id, json!({"state":"done"})).await;
    let log = events(&w, &id).await;
    for pair in log.windows(2) {
        assert_eq!(pair[1]["seq"], pair[0]["seq"].as_i64().unwrap() + 1);
    }
    let reviews: Vec<_> = log
        .iter()
        .filter(|e| !e["changes"]["review"].is_null())
        .collect();
    let side = |r: &Value, state: &str| {
        json!({
            "id":r["id"],"state":state,"used_version":null,"dismissal":null
        })
    };
    let r1 = side(&first["review"], "requested");
    let a1 = side(&first["review"], "approved");
    let mut dismissed = side(&first["review"], "dismissed");
    dismissed["dismissal"] = json!("material_changed");
    let r2 = side(&second, "requested");
    let a2 = side(&second, "approved");
    let mut used = a2.clone();
    used["used_version"] = done["version"].clone();
    assert_eq!(reviews.len(), 6);
    assert_eq!(reviews[0]["seq"], first["review"]["request_seq"]);
    assert_eq!(reviews[3]["seq"], second["request_seq"]);
    for (e, (from, to, verb, actor)) in reviews.iter().zip([
        (Value::Null, r1.clone(), "requested", WORKER),
        (r1, a1.clone(), "approved", ROOT),
        (a1, dismissed, "dismissed", "ep_human"),
        (Value::Null, r2.clone(), "requested", "ep_human"),
        (r2, a2.clone(), "approved", ROOT),
        (a2, used, "approval used", "ep_human"),
    ]) {
        assert_eq!(e["type"], "updated");
        assert_eq!(e["record"], Value::Null);
        assert_eq!(e["actor"], actor);
        assert_eq!(e["summary"], format!("Independent review {verb}"));
        assert_eq!(e["changes"], json!({"review":{"from":from,"to":to}}));
    }
    assert!(!json!(reviews).to_string().contains(note));
    let inbox = w.ok(&root, "obj_inbox", json!({})).await;
    let reasons: Vec<_> = inbox["notifications"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| n["reason"].as_str().unwrap())
        .collect();
    assert_eq!(
        reasons,
        ["subscribed", "assigned", "subscribed", "assigned"]
    );
    assert!(!inbox.to_string().contains(note));
    let page = w.ok(&root, "obj_reviews", json!({"item":id})).await;
    assert_eq!(page["reviews"][1]["comment"], note);
    assert_eq!(page["reviews"][1]["request_note"], note);

    let (w, _) = setup(true, false).await;
    let id = create(&w, json!({"agent":WORKER})).await;
    let round = request(&w, &id, ROOT, &w.agent(WORKER)).await;
    let seq = round["request_seq"].as_i64().unwrap();
    for principal in [WORKER, ROOT] {
        w.ok(
            &human(),
            "obj_space_member",
            json!({
                "space":"work","principal":principal,"remove":true
            }),
        )
        .await;
    }
    assert_eq!(
        history(&w, &id).await["reviews"][0]["dismissal"],
        "ineligible"
    );
    assert!(
        w.obj
            .sql()
            .all(
                "SELECT id FROM obj_notifs WHERE item = ? AND seq > ? AND principal IN (?, ?)",
                &[id.as_str().into(), seq.into(), WORKER.into(), ROOT.into()],
            )
            .await
            .unwrap()
            .is_empty()
    );
}

async fn redaction() {
    let (w, _) = setup(true, true).await;
    let root = w.agent(ROOT);
    let id = create(&w, json!({})).await;
    w.ok(
        &human(),
        "obj_space_create",
        json!({"slug":"hidden","key":"HD"}),
    )
    .await;
    let hidden = create(&w, json!({"space":"hidden","title":"Private neighbor"})).await;
    w.ok(&root, "obj_subscribe", json!({"item":id})).await;
    w.ok(
        &human(),
        "obj_put",
        json!({
            "type":"relation","relation":"blocks","item":id,"to":hidden
        }),
    )
    .await;
    let mut p = pins(&w, &id, ROOT).await;
    p["request_note"] = json!(hidden);
    p["client_id"] = json!("original");
    let requested = w.ok(&human(), "obj_review_request", p).await;
    let read = json!({"item":id,"reviews":true,"include":["events","relations"]});
    let view = w.ok(&root, "obj_get", read.clone()).await;
    let ctx = w
        .ok(&root, "obj_context", json!({"item":id,"reviews":true}))
        .await;
    assert_eq!(ctx["related"], json!([]));
    let inbox = w.ok(&root, "obj_inbox", json!({})).await;
    let topic = w
        .ok(
            &root,
            "obj_subscribe",
            json!({"topic":"local/#obj.work.1","replay":20}),
        )
        .await;
    let target = ObjTarget::Item(id.clone());
    let recent = w.obj.recent_events(&root, &target, 20).await.unwrap();
    assert_eq!(topic["events"], json!(recent));
    assert_eq!(topic["events"], view["events"]["events"]);
    let frames = w.state.lock().unwrap().emitted.clone();
    let mut rendered = Vec::new();
    for frame in frames
        .iter()
        .filter(|f| f.item.as_deref() == Some(id.as_str()))
    {
        rendered.push(w.obj.event_for(&root, &frame.event).await.unwrap());
    }
    assert_eq!(rendered, recent);
    let relation = topic["events"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["type"] == "related")
        .unwrap();
    assert_eq!(
        relation["changes"]["relation"]["to"]["to"],
        json!({"hidden":true})
    );
    assert_eq!(relation["summary"], format!("blocks {HIDDEN_ITEM_TEXT}"));
    let journal = w.journal().await;
    assert!(journal.iter().any(|(_, d)| {
        d["to"] == json!([ROOT]) && d["text"].as_str().unwrap().contains(HIDDEN_ITEM_TEXT)
    }));
    for v in [view, ctx, topic, inbox, json!(journal)] {
        let text = v.to_string();
        for secret in [
            hidden.as_str(),
            "HD-1",
            "Private neighbor",
            "reviewer_controller",
        ] {
            assert!(!text.contains(secret), "{text}");
        }
    }

    let mut vote = approve(&requested["review"]);
    vote["comment"] = json!(hidden);
    vote["client_id"] = json!("vote");
    let batch = json!({
        "client_id":"decision","ops":[{"method":"obj_review_decide","params":vote}]
    });
    let answer = w.ok(&root, "obj_batch", batch.clone()).await;
    assert_eq!(answer["results"][0]["review"]["request_note"], hidden);
    assert_eq!(w.ok(&root, "obj_batch", batch.clone()).await, answer);
    assert_eq!(
        w.ok(&root, "obj_review_decide", vote.clone()).await,
        answer["results"][0]
    );
    let p = pins(&w, &id, ROOT).await;
    let before = w.journal().await;
    w.ok(
        &human(),
        "obj_batch",
        json!({"ops":[
            {"method":"obj_review_request","params":p},
            {"method":"obj_space_member","params":{"space":"work","principal":ROOT,"remove":true}}
        ]}),
    )
    .await;
    assert_eq!(w.journal().await, before);
    let page = history(&w, &id).await;
    assert_eq!(page["reviews"][0]["dismissal"], "ineligible");
    let seq = page["reviews"][0]["request_seq"].as_i64().unwrap();
    assert!(
        w.obj
            .sql()
            .all(
                "SELECT id FROM obj_notifs WHERE principal = ? AND item = ? AND seq > ?",
                &[ROOT.into(), id.as_str().into(), seq.into()],
            )
            .await
            .unwrap()
            .is_empty()
    );
    let before = effects(&w).await;
    for (method, params) in [
        ("obj_get", read),
        ("obj_context", json!({"item":id,"reviews":true})),
        ("obj_reviews", json!({"item":id})),
        ("obj_review_decide", vote),
        ("obj_batch", batch),
    ] {
        assert_eq!(w.code(&root, method, params).await, "not_found");
    }
    let lost = w.obj.recent_events(&root, &target, 20).await.unwrap_err();
    assert_eq!(lost.code.as_str(), "not_found");
    assert_eq!(
        w.ok(&root, "obj_inbox", json!({})).await["notifications"],
        json!([])
    );
    assert_eq!(effects(&w).await, before);
}

#[tokio::test]
async fn peer_visibility() {
    for concurrent in [false, true] {
        peer_pages(concurrent).await;
    }
    round_events().await;
    redaction().await;
}
