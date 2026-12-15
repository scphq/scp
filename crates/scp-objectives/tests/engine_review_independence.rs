#![cfg(feature = "engine")]
mod support;

use scp_core::protocol::{ErrorCode, RelayError};
use scp_objectives::{
    engine::{Dialect, Objectives, ReviewPlacement, Row},
    types::{ObjCaller, ObjCallerKind},
};
use serde_json::{Value, json};
use std::sync::Arc;
use support::{Host, World, human, store};

const PEER: &str = "ep_bob";
const ROOT: &str = "ep_root";
const WORKER: &str = "ep_worker";
const CONTROLLER: &str = "mb_worker";
const UNIDENTIFIED: &str = "A contributor to this item could not be identified, so it cannot be approved. Open a new item for this work.";
const UNIDENTIFIED_REQUESTER: &str =
    "The requester could not be identified, so this request cannot be made.";

fn peer() -> ObjCaller {
    ObjCaller {
        principal: PEER.into(),
        kind: ObjCallerKind::Human,
        steward: false,
        read_only: false,
    }
}

fn required(class: &str) -> Value {
    json!({"mode":"required", "reviewer":class})
}

async fn world() -> World {
    let sql = store().await;
    let pg = std::env::var("SCP_TEST_PG_URL").or_else(|_| std::env::var("SCP_RELAY_TEST_PG"));
    let expected = if pg.is_ok() {
        Dialect::Postgres
    } else {
        Dialect::Sqlite
    };
    assert_eq!(sql.dialect(), expected);
    let w = World::with_reviews(sql, true).await;
    assert!(w.obj.reviews_enabled());
    w
}

async fn bind(w: &World, id: &str, controller: Option<&str>) {
    w.agent(id);
    w.change(&[], Some(id), |s| {
        s.controllers
            .insert(id.into(), controller.map(str::to_owned));
    })
    .await
    .unwrap();
}

async fn issue(w: &World, caller: &ObjCaller) -> String {
    let item = w
        .ok(
            caller,
            "obj_create",
            json!({
                "space":"work", "kind":"issue", "title":"Work"
            }),
        )
        .await;
    assert!(item.get("review_contributors").is_none());
    item["id"].as_str().unwrap().into()
}

struct Fixture {
    w: World,
    admin: ObjCaller,
    item: String,
}

impl Fixture {
    async fn new(policy: Value, access: &str) -> Self {
        let w = world().await;
        w.member(CONTROLLER);
        bind(&w, ROOT, Some(PEER)).await;
        bind(&w, WORKER, Some(CONTROLLER)).await;
        w.ok(
            &human(),
            "obj_space_create",
            json!({
                "slug":"work", "key":"WK", "access":access, "settings":{"review":policy}
            }),
        )
        .await;
        let item = issue(&w, &human()).await;
        Self {
            w,
            admin: human(),
            item,
        }
    }

    async fn either() -> Self {
        Self::new(required("either"), "org_write").await
    }

    async fn role(&self, id: &str, role: &str, tree: bool) {
        self.w
            .ok(
                &self.admin,
                "obj_space_member",
                json!({
                    "space":"work", "principal":id, "role":role, "tree":tree
                }),
            )
            .await;
    }

    async fn policy(&self, policy: Value) {
        let result = self.w.ok(&self.admin, "obj_space_update", json!({
            "space":"work", "set":{"settings":{"review":policy}}, "reason":"Change review policy"
        })).await;
        assert_eq!(result["settings"]["review"], policy);
    }

    async fn set(&self, set: Value) -> Value {
        self.w
            .ok(
                &self.admin,
                "obj_update",
                json!({"item":self.item, "set":set}),
            )
            .await
    }

    async fn item_row(&self) -> Row {
        self.w
            .obj
            .sql()
            .all(
                "SELECT * FROM obj_items WHERE id = ?",
                &[(&self.item).into()],
            )
            .await
            .unwrap()
            .pop()
            .unwrap()
    }

    async fn slots(&self, current: Option<&str>, last: Option<&str>) {
        let row = self.item_row().await;
        assert_eq!(row.opt_str("agent").unwrap().as_deref(), current);
        assert_eq!(row.opt_str("last_agent").unwrap().as_deref(), last);
    }

    async fn contributors(&self, expected: &[&str]) {
        let raw = self.item_row().await.str("review_contributors").unwrap();
        let mut actual: Vec<String> = serde_json::from_str(&raw).unwrap();
        let mut expected = expected.to_vec();
        actual.sort();
        expected.sort_unstable();
        assert_eq!(actual, expected);
    }

    async fn history(&self) -> Value {
        self.w
            .ok(&self.admin, "obj_reviews", json!({"item":self.item}))
            .await
    }

    async fn params(&self, reviewer: &str) -> Value {
        let pins = self.history().await;
        json!({
            "item":self.item, "reviewer":reviewer, "if_version":pins["version"],
            "if_review":pins["latest_id"], "if_material":pins["material"]
        })
    }

    async fn stored(&self) -> Vec<Vec<Row>> {
        let mut rows = Vec::new();
        for query in [
            "SELECT * FROM obj_spaces ORDER BY id",
            "SELECT * FROM obj_items ORDER BY id",
            "SELECT * FROM obj_review_policy ORDER BY space",
            "SELECT * FROM obj_review_items ORDER BY item",
            "SELECT * FROM obj_reviews ORDER BY id",
            "SELECT * FROM obj_events ORDER BY space, seq",
            "SELECT * FROM obj_notifs ORDER BY id",
            "SELECT * FROM obj_idem ORDER BY caller, client_id",
            "SELECT * FROM obj_wakes ORDER BY item, at, by, reason, outcome",
        ] {
            rows.push(self.w.obj.sql().all(query, &[]).await.unwrap());
        }
        rows
    }

    async fn refuse(
        &self,
        caller: &ObjCaller,
        method: &str,
        params: Value,
        expected: &str,
    ) -> RelayError {
        let before = self.stored().await;
        let journal = self.w.journal().await;
        let emitted = self.w.state.lock().unwrap().emitted.len();
        let err = self
            .w
            .call(caller, method, params.clone())
            .await
            .unwrap_err();
        assert_eq!(self.stored().await, before, "{method} {params}");
        assert_eq!(self.w.journal().await, journal);
        assert_eq!(self.w.state.lock().unwrap().emitted.len(), emitted);
        if expected.starts_with("review_") {
            assert_eq!(
                err.code.as_str(),
                "scope_refused",
                "{method} {params}: {err:?}"
            );
            assert_eq!(
                json!(err.detail),
                json!({"reason":expected}),
                "{method} {params}"
            );
        } else {
            assert_eq!(err.code.as_str(), expected, "{method} {params}: {err:?}");
        }
        err
    }

    async fn deny(&self, reviewer: &str) {
        self.deny_as(&self.admin, reviewer).await;
    }

    async fn deny_as(&self, caller: &ObjCaller, reviewer: &str) -> RelayError {
        self.refuse(
            caller,
            "obj_review_request",
            self.params(reviewer).await,
            "review_ineligible",
        )
        .await
    }

    async fn blocked(&self, caller: &ObjCaller) {
        self.refuse(
            caller,
            "obj_update",
            json!({
                "item":self.item, "set":{"state":"done"}
            }),
            "review_required",
        )
        .await;
    }

    async fn check_round(&self, round: &Value, state: &str) {
        assert_eq!(round["state"], state);
        assert_eq!(round["item"], self.item);
        assert!(round.get("reviewer_controller").is_none());
        let history = self.history().await;
        assert_eq!(history["latest_id"], round["id"]);
        assert_eq!(&history["reviews"][0], round);
        let frame = self.w.state.lock().unwrap().emitted.last().unwrap().clone();
        assert_eq!(frame.item.as_ref(), Some(&self.item));
        let changes = json!(frame.event.changes);
        assert_eq!(changes["review"]["to"]["id"], round["id"]);
        assert_eq!(changes["review"]["to"]["state"], state);
        let event = self
            .w
            .obj
            .sql()
            .all(
                "SELECT changes FROM obj_events WHERE space = ? AND seq = ?",
                &[frame.space.into(), frame.seq.into()],
            )
            .await
            .unwrap()
            .pop()
            .unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&event.str("changes").unwrap()).unwrap(),
            changes
        );
        if state == "requested" {
            assert_eq!(round["request_seq"], frame.seq);
        }
    }

    async fn ask_as(&self, caller: &ObjCaller, reviewer: &str) -> Value {
        let params = self.params(reviewer).await;
        let out = self.w.ok(caller, "obj_review_request", params).await;
        let round = &out["review"];
        assert_eq!(round["requested_by"], caller.principal);
        assert_eq!(round["reviewer"], reviewer);
        self.check_round(round, "requested").await;
        round.clone()
    }

    async fn ask(&self, reviewer: &str) -> Value {
        self.ask_as(&self.admin, reviewer).await
    }

    async fn approve(&self, caller: &ObjCaller, round: &Value) -> Value {
        let out = self.w.ok(caller, "obj_review_decide", verdict(round)).await;
        assert_eq!(out["review"]["id"], round["id"]);
        assert_eq!(out["review"]["decision"], "approved");
        assert!(out["review"]["used_version"].is_null());
        self.check_round(&out["review"], "approved").await;
        out["review"].clone()
    }
}

fn verdict(round: &Value) -> Value {
    json!({"item":round["item"], "review":round["id"], "decision":"approved"})
}

#[tokio::test]
async fn p01_release() {
    let f = Fixture::either().await;
    f.set(json!({"owner":PEER, "agent":WORKER})).await;
    for released in [false, true] {
        if released {
            let result =
                f.w.ok(&human(), "obj_release", json!({"agent":WORKER}))
                    .await;
            assert_eq!(result["moved"], 1);
            f.set(json!({"owner":null})).await;
            assert!(f.item_row().await.get("owner").is_null());
            f.slots(None, Some(WORKER)).await;
        }
        f.contributors(&["ep_human", PEER, CONTROLLER]).await;
        for id in [PEER, CONTROLLER, ROOT] {
            f.deny(id).await;
        }
    }
}

#[tokio::test]
async fn p02_paths() {
    let f = Fixture::either().await;
    f.w.member("mb_child");
    bind(&f.w, "ep_child", Some("mb_child")).await;
    bind(&f.w, "ep_other", Some(PEER)).await;
    f.w.change(&[WORKER.into(), "ep_child".into()], None, |s| {
        s.principals.get_mut(WORKER).unwrap().address = Some("local/remote/worker".into());
        s.remote_parents.insert(WORKER.into(), "local/root".into());
        s.parents.insert("ep_child".into(), WORKER.into());
    })
    .await
    .unwrap();
    let host = f.w.obj.host().review_host().unwrap();
    let path = host.placement("ep_child").await.unwrap();
    assert_eq!(path.ancestors, [WORKER, ROOT]);
    f.set(json!({"agent":WORKER})).await;
    for last in [false, true] {
        if last {
            f.set(json!({"agent":null})).await;
        }
        f.slots((!last).then_some(WORKER), last.then_some(WORKER))
            .await;
        for id in [WORKER, ROOT, "ep_child"] {
            f.deny(id).await;
        }
        f.ask(PEER).await;
        f.ask("ep_other").await;
    }
}

#[tokio::test]
async fn p03_intersect() {
    let mut f = Fixture::either().await;
    for id in [
        "ep_common",
        "ep_left",
        "ep_right",
        "ep_other",
        "ep_unrelated",
    ] {
        bind(&f.w, id, Some(PEER)).await;
    }
    let host = f.w.obj.host().review_host().unwrap();
    for cousins in [false, true] {
        if cousins {
            f.item = issue(&f.w, &human()).await;
        }
        f.w.change(&[ROOT.into(), WORKER.into()], None, |s| {
            let (left, right) = if cousins {
                s.parents.insert("ep_left".into(), "ep_common".into());
                s.parents.insert("ep_right".into(), "ep_common".into());
                ("ep_left", "ep_right")
            } else {
                ("ep_common", "ep_common")
            };
            s.parents.insert(ROOT.into(), left.into());
            s.parents.insert(WORKER.into(), right.into());
            s.parents.insert("ep_unrelated".into(), "ep_other".into());
        })
        .await
        .unwrap();
        // Compare two non-roots so the root requirement cannot explain the difference.
        let worker = host.placement(WORKER).await.unwrap();
        for id in [ROOT, "ep_unrelated"] {
            let candidate = host.placement(id).await.unwrap();
            assert!(!candidate.ancestors.is_empty());
            let shared: Vec<_> = candidate
                .ancestors
                .iter()
                .filter(|a| worker.ancestors.contains(a))
                .map(String::as_str)
                .collect();
            assert_eq!(
                shared,
                if id == ROOT {
                    vec!["ep_common"]
                } else {
                    vec![]
                }
            );
            assert!(!host.authority(id, WORKER).await.unwrap());
            assert!(!host.authority(WORKER, id).await.unwrap());
        }
        for last in [false, true] {
            let agent = (!last).then_some(WORKER);
            f.set(json!({"agent":agent})).await;
            f.slots(agent, last.then_some(WORKER)).await;
            f.deny(ROOT).await;
            f.ask("ep_other").await;
        }
    }
}

#[tokio::test]
async fn p04_devices() {
    let f = Fixture::new(json!({"mode":"none"}), "org_write").await;
    f.w.member("mb_interim");
    bind(&f.w, "ep_other", Some(CONTROLLER)).await;
    bind(&f.w, "ep_interim", Some("mb_interim")).await;
    let worker = f.w.agent(WORKER);
    f.w.ok(&worker, "obj_claim", json!({"item":f.item})).await;
    bind(&f.w, WORKER, Some("mb_interim")).await;
    bind(&f.w, WORKER, Some(CONTROLLER)).await;
    f.w.ok(&worker, "obj_claim", json!({"item":f.item, "release":true}))
        .await;
    f.slots(None, Some(WORKER)).await;
    f.policy(required("either")).await;
    f.contributors(&["ep_human", CONTROLLER, "mb_interim"])
        .await;
    f.deny("mb_interim").await;
    f.deny("ep_interim").await;
    f.deny("ep_other").await;
    f.w.change(&["ep_other".into()], None, |s| {
        s.principals.get_mut("ep_other").unwrap().address = Some("local/second/other".into());
    })
    .await
    .unwrap();
    f.deny("ep_other").await;
    f.ask(ROOT).await;
}

#[tokio::test]
async fn p05_root() {
    let f = Fixture::either().await;
    f.set(json!({"agent":WORKER})).await;
    let root = f.w.agent(ROOT);
    let r = f.ask(ROOT).await;
    let journal = f.w.journal().await;
    assert_eq!(
        journal
            .iter()
            .filter(|(kind, payload)| {
                kind == "delivery"
                    && payload["to"] == json!([ROOT])
                    && payload["obj"]["seq"] == r["request_seq"]
            })
            .count(),
        1
    );
    f.refuse(&peer(), "obj_review_decide", verdict(&r), "scope_refused")
        .await;
    f.approve(&root, &r).await;
    for (method, params) in [
        (
            "obj_update",
            json!({"item":f.item, "set":{"title":"Other"}}),
        ),
        ("obj_update", json!({"item":f.item, "set":{"state":"done"}})),
        ("obj_claim", json!({"item":f.item, "steal":true})),
        ("obj_wake", json!({"item":f.item})),
    ] {
        f.refuse(&root, method, params, "scope_refused").await;
    }
    f.slots(Some(WORKER), None).await;
    let done = f.set(json!({"state":"done"})).await;
    assert_eq!(done["state"], "done");
    assert_eq!(
        f.history().await["reviews"][0]["used_version"],
        done["version"]
    );
}

#[tokio::test]
async fn p06_class() {
    let f = Fixture::either().await;
    f.w.change(&[ROOT.into()], None, |s| {
        s.parents.insert(ROOT.into(), WORKER.into());
    })
    .await
    .unwrap();
    f.deny(ROOT).await;
    f.w.change(&[ROOT.into()], None, |s| {
        s.parents.remove(ROOT);
    })
    .await
    .unwrap();
    f.ask(ROOT).await;
    f.ask(PEER).await;
    f.policy(required("human")).await;
    f.deny(ROOT).await;
    f.ask(PEER).await;
    f.policy(required("orchestrator")).await;
    f.deny(PEER).await;
    f.ask(ROOT).await;
}

#[tokio::test]
async fn p07_human() {
    for class in ["human", "either"] {
        let f = Fixture::new(required(class), "org_write").await;
        f.set(json!({"owner":CONTROLLER})).await;
        // Both machines resolve the same member id.
        let second = f.w.member(CONTROLLER);
        f.deny(&second.principal).await;
        f.deny(&format!("member:{CONTROLLER}")).await;
        let r = f.ask(PEER).await;
        f.refuse(&second, "obj_review_decide", verdict(&r), "scope_refused")
            .await;
        f.approve(&peer(), &r).await;
    }
}

#[tokio::test]
async fn p08_authority() {
    let f = Fixture::either().await;
    f.role(PEER, "admin", false).await;
    bind(&f.w, "ep_other", Some(PEER)).await;
    f.set(json!({"agent":WORKER})).await;
    let host = f.w.obj.host().review_host().unwrap();
    for id in [ROOT, WORKER] {
        assert!(host.placement(id).await.unwrap().ancestors.is_empty());
    }
    // The host exposes tree and group grants as the same directed authority relation.
    for last in [false, true] {
        if last {
            f.set(json!({"agent":null})).await;
        }
        f.slots((!last).then_some(WORKER), last.then_some(WORKER))
            .await;
        for (a, b) in [(ROOT, WORKER), (WORKER, ROOT)] {
            f.w.change(&[ROOT.into(), WORKER.into()], None, |s| {
                s.admins.insert(format!("{PEER}>{WORKER}"));
                s.admins.insert(format!("{a}>{b}"));
            })
            .await
            .unwrap();
            assert!(host.authority(a, b).await.unwrap());
            assert!(!host.authority(b, a).await.unwrap());
            assert!(host.authority(PEER, WORKER).await.unwrap());
            f.deny(ROOT).await;
            let r = f.ask(PEER).await;
            f.approve(&peer(), &r).await;
            f.ask("ep_other").await;
            f.w.change(&[ROOT.into(), WORKER.into()], None, |s| {
                s.admins.remove(&format!("{a}>{b}"));
            })
            .await
            .unwrap();
            f.ask(ROOT).await;
        }
    }
}

#[tokio::test]
async fn p09_rotate() {
    let f = Fixture::new(json!({"mode":"none"}), "org_write").await;
    for id in ["mb_first", "mb_second", "mb_owner", "mb_next"] {
        f.w.member(id);
    }
    bind(&f.w, "ep_first", Some("mb_first")).await;
    bind(&f.w, "ep_second", Some("mb_second")).await;
    f.w.change(&["ep_first".into()], None, |s| {
        s.parents.insert("ep_first".into(), ROOT.into());
    })
    .await
    .unwrap();
    f.set(json!({"owner":"mb_owner", "agent":"ep_first"})).await;
    f.w.ok(
        &human(),
        "obj_release",
        json!({"agent":"ep_first", "to":"none"}),
    )
    .await;
    f.set(json!({"agent":"ep_second"})).await;
    f.set(json!({"owner":"mb_next", "agent":WORKER})).await;
    f.slots(Some(WORKER), Some("ep_second")).await;
    f.w.change(
        &["ep_first".into(), "ep_second".into()],
        Some("ep_first"),
        |s| {
            s.retired.insert("ep_first".into());
            s.controllers.remove("ep_first");
            s.principals.get_mut("ep_second").unwrap().name = "renamed".into();
        },
    )
    .await
    .unwrap();
    f.policy(required("either")).await;
    f.contributors(&[
        "ep_human",
        "mb_owner",
        "mb_next",
        "mb_first",
        "mb_second",
        CONTROLLER,
    ])
    .await;
    for id in [
        "mb_first",
        "mb_second",
        CONTROLLER,
        "mb_owner",
        "mb_next",
        "renamed",
    ] {
        f.deny(id).await;
    }
    f.ask(ROOT).await;
}

#[tokio::test]
async fn p10_seed() {
    let f = Fixture::either().await;
    let requester = f.w.member(CONTROLLER);
    let next = f.w.member("mb_next");
    bind(&f.w, "ep_creator", Some("ep_human")).await;
    bind(&f.w, "ep_next", Some("mb_next")).await;
    f.set(json!({"owner":null, "agent":null})).await;
    f.w.ok(
        &peer(),
        "obj_update",
        json!({
            "item":f.item, "set":{"title":"Revision", "body":"Details"}
        }),
    )
    .await;
    f.w.ok(
        &peer(),
        "obj_put",
        json!({
            "item":f.item, "type":"link", "kind":"pr", "url":"https://example.invalid/pr/8"
        }),
    )
    .await;
    f.refuse(
        &peer(),
        "obj_review_request",
        f.params(ROOT).await,
        "review_ineligible",
    )
    .await;
    f.contributors(&["ep_human"]).await;
    let first = f.ask_as(&requester, PEER).await;
    f.refuse(
        &requester,
        "obj_review_request",
        f.params("ep_human").await,
        "review_ineligible",
    )
    .await;
    assert_eq!(f.history().await["reviews"], json!([first]));
    f.ask_as(&next, ROOT).await;
    f.ask(PEER).await;
    f.contributors(&["ep_human", CONTROLLER, "mb_next"]).await;
    for id in [
        "ep_human",
        "ep_creator",
        CONTROLLER,
        WORKER,
        "mb_next",
        "ep_next",
    ] {
        f.deny(id).await;
    }
    let history = f.history().await;
    assert_eq!(history["reviews"][2]["id"], first["id"]);
    assert_eq!(history["reviews"][2]["dismissal"], "replaced");
}

#[tokio::test]
async fn p11_roles() {
    let mut f = Fixture::new(required("either"), "private").await;
    let root = f.w.agent(ROOT);
    let params = f.params(ROOT).await;
    f.refuse(&peer(), "obj_reviews", json!({"item":f.item}), "not_found")
        .await;
    f.refuse(&peer(), "obj_review_request", params.clone(), "not_found")
        .await;
    f.role(ROOT, "member", false).await;
    f.deny(ROOT).await;
    f.role(PEER, "guest", false).await;
    f.deny(ROOT).await;
    f.refuse(&peer(), "obj_review_request", params, "scope_refused")
        .await;
    f.role(PEER, "member", false).await;
    f.role(ROOT, "guest", false).await;
    f.deny(ROOT).await;
    f.role(ROOT, "member", false).await;
    let r = f.ask(ROOT).await;
    f.refuse(
        &f.w.member(CONTROLLER),
        "obj_review_decide",
        verdict(&r),
        "not_found",
    )
    .await;
    f.role(CONTROLLER, "guest", false).await;
    f.refuse(
        &f.w.member(CONTROLLER),
        "obj_review_decide",
        verdict(&r),
        "scope_refused",
    )
    .await;
    // At the engine boundary observers, scoped humans and lineage share read_only.
    for caller in [human(), peer(), root.clone()] {
        let reader = ObjCaller {
            read_only: true,
            ..caller
        };
        f.refuse(
            &reader,
            "obj_review_request",
            f.params(ROOT).await,
            "unauthorized",
        )
        .await;
        f.refuse(&reader, "obj_review_decide", verdict(&r), "unauthorized")
            .await;
    }
    let system = ObjCaller {
        principal: "system".into(),
        ..human()
    };
    f.refuse(
        &system,
        "obj_review_request",
        f.params(ROOT).await,
        "scope_refused",
    )
    .await;
    f.refuse(&system, "obj_review_decide", verdict(&r), "scope_refused")
        .await;
    f.approve(&root, &r).await;

    f.role(WORKER, "member", true).await;
    bind(&f.w, "ep_child", Some(CONTROLLER)).await;
    f.w.change(&["ep_child".into()], None, |s| {
        s.parents.insert("ep_child".into(), WORKER.into());
    })
    .await
    .unwrap();
    let child = f.w.agent("ep_child");
    let history = f.w.ok(&child, "obj_reviews", json!({"item":f.item})).await;
    assert_eq!(history["reviews"][0]["id"], r["id"]);
    f.deny("ep_child").await;
    f.refuse(
        &child,
        "obj_review_request",
        f.params(ROOT).await,
        "scope_refused",
    )
    .await;
    f.set(json!({"agent":"ep_child"})).await;
    f.ask_as(&child, ROOT).await;

    f.item = issue(&f.w, &human()).await;
    f.w.ok(
        &human(),
        "obj_space_update",
        json!({"space":"work", "set":{"access":"org_read"}}),
    )
    .await;
    f.deny(CONTROLLER).await;
    f.w.ok(
        &human(),
        "obj_space_update",
        json!({"space":"work", "set":{"access":"org_write"}}),
    )
    .await;
    f.ask(CONTROLLER).await;
}

async fn reverse_loss(f: &Fixture, cause: &str) {
    for lost in [true, false] {
        match cause {
            "role" => {
                f.role(PEER, if lost { "guest" } else { "member" }, false)
                    .await
            }
            "holder" => {
                let owner = if lost { PEER } else { "ep_human" };
                f.set(json!({"owner":owner})).await;
            }
            "reviewer binding" => {
                bind(&f.w, ROOT, Some(if lost { "mb_other" } else { PEER })).await;
            }
            "worker binding" => {
                bind(&f.w, WORKER, Some(if lost { PEER } else { CONTROLLER })).await;
            }
            _ => {
                f.w.change(&[ROOT.into()], None, |s| match (cause, lost) {
                    ("retired", true) => {
                        s.retired.insert(ROOT.into());
                    }
                    ("retired", false) => {
                        s.retired.remove(ROOT);
                    }
                    ("parent", true) => {
                        s.parents.insert(ROOT.into(), WORKER.into());
                    }
                    ("parent", false) => {
                        s.parents.remove(ROOT);
                    }
                    ("authority", true) => {
                        s.admins.insert(format!("{ROOT}>{WORKER}"));
                    }
                    ("authority", false) => {
                        s.admins.remove(&format!("{ROOT}>{WORKER}"));
                    }
                    _ => unreachable!(),
                })
                .await
                .unwrap();
            }
        }
    }
}

async fn loss(cause: &str, approve: bool) {
    let mut f = Fixture::new(required("either"), "private").await;
    f.w.member("mb_other");
    for id in [PEER, ROOT, WORKER, CONTROLLER, "mb_other"] {
        f.role(id, "member", false).await;
    }
    f.set(json!({"agent":WORKER})).await;
    let root = f.w.agent(ROOT);
    let mut round = f.ask(ROOT).await;
    if approve {
        round = f.approve(&root, &round).await;
    }
    reverse_loss(&f, cause).await;
    let rows =
        f.w.obj
            .sql()
            .all(
                "SELECT state, dismissal, used_version FROM obj_reviews WHERE item = ?",
                &[(&f.item).into()],
            )
            .await
            .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(
        rows[0].str("state").unwrap(),
        "dismissed",
        "{cause}, approved={approve}"
    );
    assert_eq!(rows[0].str("dismissal").unwrap(), "ineligible");
    assert!(rows[0].get("used_version").is_null());

    reopen(&mut f).await;
    assert!(f.w.obj.reviews_enabled());
    let history = f.history().await;
    let dismissed = &history["reviews"][0];
    assert_eq!(dismissed["id"], round["id"]);
    assert_eq!(dismissed["state"], "dismissed");
    assert_eq!(dismissed["decision"], round["decision"]);
    assert_eq!(dismissed["decided_at"], round["decided_at"]);
    assert!(dismissed["dismissed_at"].is_string());
    f.refuse(&root, "obj_review_decide", verdict(&round), "review_stale")
        .await;
    f.blocked(&human()).await;
    if matches!(cause, "holder" | "worker binding") {
        f.deny(PEER).await;
        f.contributors(&["ep_human", CONTROLLER, PEER]).await;
    }
    let events =
        f.w.obj
            .sql()
            .all(
                "SELECT seq, actor, changes FROM obj_events WHERE item = ? AND summary = ?",
                &[(&f.item).into(), "Independent review dismissed".into()],
            )
            .await
            .unwrap();
    assert_eq!(events.len(), 1);
    let changes: Value = serde_json::from_str(&events[0].str("changes").unwrap()).unwrap();
    assert_eq!(changes["review"]["from"]["state"], round["state"]);
    assert_eq!(changes["review"]["to"]["dismissal"], "ineligible");
    if !matches!(cause, "role" | "holder") {
        assert_eq!(events[0].str("actor").unwrap(), "system");
    }
    let s = f.w.state.lock().unwrap();
    let frames: Vec<_> = s
        .emitted
        .iter()
        .filter(|e| e.event.summary == "Independent review dismissed")
        .collect();
    assert_eq!(frames.len(), 1);
    assert_eq!(frames[0].seq, events[0].int("seq").unwrap());
    assert_eq!(json!(frames[0].event.changes), changes);
}

#[tokio::test]
async fn p12_loss() {
    for cause in [
        "role",
        "retired",
        "parent",
        "holder",
        "reviewer binding",
        "worker binding",
        "authority",
    ] {
        for approve in [false, true] {
            Box::pin(loss(cause, approve)).await;
        }
    }
}

#[tokio::test]
async fn p13_admin() {
    let mut f = Fixture::new(required("human"), "org_write").await;
    f.role(PEER, "admin", false).await;
    f.deny("ep_human").await;
    for caller in [human(), peer()] {
        f.blocked(&caller).await;
        f.refuse(
            &caller,
            "obj_update",
            json!({
                "item":f.item, "set":{"state":"done", "waive_review":true}
            }),
            "invalid_params",
        )
        .await;
    }
    let r = f.ask(PEER).await;
    f.approve(&peer(), &r).await;
    f.item = issue(&f.w, &peer()).await;
    f.deny(PEER).await;
    let r = f.ask_as(&peer(), "ep_human").await;
    f.approve(&human(), &r).await;

    f.item = issue(&f.w, &human()).await;
    let mut disable = json!({"space":"work", "set":{"settings":{"review":{"mode":"none"}}}});
    f.refuse(
        &peer(),
        "obj_space_update",
        disable.clone(),
        "invalid_params",
    )
    .await;
    f.blocked(&peer()).await;
    disable["reason"] = json!("End independent review");
    f.w.ok(&peer(), "obj_space_update", disable).await;
    let audit = f.w.state.lock().unwrap().emitted.last().unwrap().clone();
    assert!(audit.item.is_none());
    assert_eq!(audit.event.actor, PEER);
    let changes = json!(audit.event.changes);
    assert_eq!(
        changes["reason"],
        json!({"from":null, "to":"End independent review"})
    );
    assert_eq!(
        changes["review"],
        json!({"from":required("human"), "to":{"mode":"none"}})
    );
    let events =
        f.w.obj
            .sql()
            .all(
                "SELECT changes FROM obj_events WHERE item IS NULL AND actor = ?",
                &[PEER.into()],
            )
            .await
            .unwrap();
    assert_eq!(events.len(), 1);
    assert_eq!(
        serde_json::from_str::<Value>(&events[0].str("changes").unwrap()).unwrap(),
        changes
    );
    assert_eq!(f.set(json!({"state":"done"})).await["state"], "done");
}

#[tokio::test]
async fn p14_contact() {
    let f = Fixture::either().await;
    f.w.change(&[PEER.into(), ROOT.into()], None, |s| {
        s.principals.get_mut(PEER).unwrap().address = Some("elsewhere/member".into());
        s.principals.get_mut(ROOT).unwrap().address = Some("elsewhere/agent".into());
    })
    .await
    .unwrap();
    let missing = RelayError::new(ErrorCode::NotFound, "no such principal");
    for id in [
        PEER,
        ROOT,
        "elsewhere/member",
        "elsewhere/agent",
        "ep_unknown",
    ] {
        let policy = json!({"mode":"required", "reviewer":"either", "default_reviewer":id});
        for (method, params) in [
            ("obj_review_request", f.params(id).await),
            (
                "obj_space_update",
                json!({
                    "space":"work", "set":{"settings":{"review":policy}}, "reason":"Choose a default"
                }),
            ),
        ] {
            let err = f.refuse(&f.admin, method, params, "not_found").await;
            assert_eq!(err, missing, "{method} {id}");
        }
    }
    assert_eq!(f.history().await["reviews"], json!([]));
}

#[tokio::test]
async fn p15_solo() {
    for personal in [false, true] {
        let w = world().await;
        let admin = if personal { w.member("mb_0") } else { human() };
        w.change(&[PEER.into(), "ep_human".into()], None, |s| {
            s.principals.retain(|id, _| id == &admin.principal);
        })
        .await
        .unwrap();
        bind(&w, ROOT, Some(&admin.principal)).await;
        let policy = json!({"mode":"required", "reviewer":"either", "default_reviewer":ROOT});
        let space = w
            .ok(
                &admin,
                "obj_space_create",
                json!({
                    "slug":"work", "key":"WK", "access":"org_write", "settings":{"review":policy}
                }),
            )
            .await;
        assert_eq!(space["settings"]["review"], policy);
        let warning = "Independent review needs a second human account.";
        assert!(
            w.state.lock().unwrap().emitted[0]
                .event
                .summary
                .contains(warning)
        );
        let events = w
            .obj
            .sql()
            .all("SELECT summary FROM obj_events ORDER BY seq", &[])
            .await
            .unwrap();
        assert!(events[0].str("summary").unwrap().contains(warning));
        let item = issue(&w, &admin).await;
        let f = Fixture { w, admin, item };
        f.set(json!({"agent":ROOT})).await;
        for id in ["me", f.admin.principal.as_str(), ROOT] {
            f.deny(id).await;
        }
        f.contributors(&[&f.admin.principal]).await;
        f.blocked(&f.admin).await;
        f.policy(json!({"mode":"none"})).await;
        assert_eq!(f.set(json!({"state":"done"})).await["state"], "done");
    }
}

#[tokio::test]
async fn p16_unknown() {
    let f = Fixture::either().await;
    bind(&f.w, "ep_unbound", None).await;
    f.deny("ep_unbound").await;
    for placement in [
        ReviewPlacement {
            complete: true,
            depth: None,
            ..Default::default()
        },
        ReviewPlacement {
            complete: false,
            depth: Some(0),
            ..Default::default()
        },
        ReviewPlacement {
            complete: true,
            depth: Some(0),
            parent_addr: Some("local/missing".into()),
            ..Default::default()
        },
        ReviewPlacement {
            complete: true,
            depth: Some(0),
            parent_ep: Some(ROOT.into()),
            ..Default::default()
        },
    ] {
        f.w.change(&[ROOT.into()], None, |s| {
            s.placements.insert(ROOT.into(), placement);
        })
        .await
        .unwrap();
        f.deny(ROOT).await;
    }
    f.w.change(&[ROOT.into()], None, |s| {
        s.placements.remove(ROOT);
    })
    .await
    .unwrap();
    f.w.member("mb_past");
    f.w.member("mb_owner");
    f.set(json!({"owner":"mb_owner", "agent":WORKER})).await;
    f.set(json!({"agent":"ep_unbound"})).await;
    f.slots(Some("ep_unbound"), Some(WORKER)).await;
    f.contributors(&["ep_human", "mb_owner", CONTROLLER, "!unknown-controller"])
        .await;
    f.deny(PEER).await;
    f.w.obj
        .sql()
        .all(
            "UPDATE obj_items SET review_contributors = ? WHERE id = ?",
            &[json!(["mb_past"]).to_string().into(), (&f.item).into()],
        )
        .await
        .unwrap();
    f.w.change(&["ep_unbound".into()], None, |s| {
        s.parents.insert("ep_unbound".into(), ROOT.into());
    })
    .await
    .unwrap();
    f.deny(ROOT).await;
    f.w.change(&["ep_unbound".into()], None, |s| {
        s.parents.remove("ep_unbound");
    })
    .await
    .unwrap();
    f.deny("mb_owner").await;
    f.deny(CONTROLLER).await;
    f.contributors(&["mb_past"]).await;
    let requester = f.w.member("mb_requester");
    let r = f.ask_as(&requester, ROOT).await;
    let seeded = [
        "mb_past",
        "ep_human",
        "mb_owner",
        CONTROLLER,
        "mb_requester",
    ];
    f.contributors(&seeded).await;
    f.set(json!({"owner":null, "agent":null})).await;
    f.w.change(&[WORKER.into()], Some(WORKER), |s| {
        s.retired.insert(WORKER.into());
        s.controllers.remove(WORKER);
    })
    .await
    .unwrap();
    f.contributors(&seeded).await;
    for id in ["mb_past", "mb_owner", CONTROLLER] {
        f.deny(id).await;
    }
    assert_eq!(f.history().await["reviews"], json!([r]));
}

#[tokio::test]
async fn p16_unknown_requester() {
    let f = Fixture::either().await;
    let requester = f.w.agent("ep_unbound");
    f.w.set_parent(WORKER, &requester.principal);
    f.w.state
        .lock()
        .unwrap()
        .principals
        .get_mut(WORKER)
        .unwrap()
        .address = Some("local/remote/worker".into());
    f.set(json!({"agent":WORKER})).await;
    let round = f.ask(PEER).await;
    let error = f.deny_as(&requester, ROOT).await;
    assert_eq!(error.message, UNIDENTIFIED_REQUESTER);
    f.contributors(&["ep_human", CONTROLLER]).await;
    f.approve(&peer(), &round).await;
    let retry = f.ask(ROOT).await;
    f.approve(&f.w.agent(ROOT), &retry).await;
    assert_eq!(f.set(json!({"state":"done"})).await["state"], "done");
}

#[tokio::test]
async fn p16_unknown_reassignment() {
    let f = Fixture::either().await;
    f.set(json!({"agent":WORKER})).await;
    bind(&f.w, WORKER, None).await;
    let error = f.deny_as(&f.w.agent(WORKER), PEER).await;
    assert_eq!(error.message, UNIDENTIFIED_REQUESTER);
    f.contributors(&["ep_human", CONTROLLER]).await;
    f.set(json!({"agent":null})).await;
    f.set(json!({"agent":WORKER})).await;
    f.contributors(&["ep_human", CONTROLLER, "!unknown-controller"])
        .await;
    assert_eq!(f.deny_as(&human(), PEER).await.message, UNIDENTIFIED);
}

#[tokio::test]
async fn p16_unknown_review_off() {
    let f = Fixture::new(json!({"mode":"none"}), "org_write").await;
    bind(&f.w, "ep_unbound", None).await;
    let assigned = f.set(json!({"agent":"ep_unbound"})).await;
    assert!(assigned.get("review").is_none());
    assert!(assigned.get("review_contributors").is_none());
    f.set(json!({"agent":null})).await;
    bind(&f.w, "ep_unbound", Some(CONTROLLER)).await;
    let done = f.set(json!({"state":"done"})).await;
    assert_eq!(done["state_category"], "completed");
    f.contributors(&["ep_human", "!unknown-controller"]).await;
    f.set(json!({"state":"todo"})).await;
    f.policy(required("either")).await;
    f.deny(PEER).await;
    f.deny(ROOT).await;
}

#[tokio::test]
async fn p16_legacy_contributors() {
    for seed in [
        "UPDATE obj_items SET creator = 'ep_former' WHERE id = ?",
        "UPDATE obj_items SET last_agent = 'ep_former' WHERE id = ?",
        "UPDATE obj_reviews SET requested_by = 'ep_former' WHERE item = ?",
    ] {
        let f = Fixture::either().await;
        bind(&f.w, "ep_former", Some(PEER)).await;
        f.ask(PEER).await;
        f.w.obj.sql().all(seed, &[(&f.item).into()]).await.unwrap();
        f.w.state.lock().unwrap().revision += 1;
        assert_eq!(f.history().await["reviews"][0]["state"], "requested");
        f.contributors(&["ep_human"]).await;
        bind(&f.w, "ep_former", None).await;
        assert_eq!(f.history().await["reviews"][0]["state"], "requested");
        f.contributors(&["ep_human"]).await;
        f.ask(PEER).await;
    }
}

#[tokio::test]
async fn p16_legacy_rounds() {
    for state in ["requested", "approved", "used"] {
        let mut f = Fixture::either().await;
        f.set(json!({"agent":WORKER})).await;
        let round = f.ask(PEER).await;
        if state != "requested" {
            f.approve(&peer(), &round).await;
        }
        if state == "used" {
            f.set(json!({"state":"done"})).await;
        }
        let before = f.history().await;
        f.w.state.lock().unwrap().controllers.remove(WORKER);
        f.w.obj
            .sql()
            .all(
                "UPDATE obj_items SET review_contributors = ? WHERE id = ?",
                &[
                    json!(["ep_human", CONTROLLER]).to_string().into(),
                    (&f.item).into(),
                ],
            )
            .await
            .unwrap();
        reopen(&mut f).await;
        assert_eq!(f.history().await, before);
        f.contributors(&["ep_human", CONTROLLER]).await;
        if state == "requested" {
            f.approve(&peer(), &round).await;
        }
        if state != "used" {
            assert_eq!(f.set(json!({"state":"done"})).await["state"], "done");
        }
        assert_eq!(f.item_row().await.str("state").unwrap(), "done");
    }
}

async fn reopen(f: &mut Fixture) {
    let sql = f.w.state.lock().unwrap().journal.clone().unwrap();
    f.w.obj = Objectives::new(sql, Arc::new(Host(f.w.state.clone())), None);
    f.w.obj.migrate().await.unwrap();
}

#[tokio::test]
async fn p16_unknown_creator_and_holder() {
    for creator in [true, false] {
        let mut f = Fixture::either().await;
        let worker = f.w.agent("ep_unbound");
        if creator {
            f.item = issue(&f.w, &worker).await;
            f.contributors(&["!unknown-controller"]).await;
        } else {
            f.set(json!({"agent":worker.principal})).await;
            f.contributors(&["ep_human", "!unknown-controller"]).await;
        }
        let error = f.deny_as(&human(), PEER).await;
        assert_eq!(error.message, UNIDENTIFIED);
    }
}

#[tokio::test]
async fn p16_binding_loss() {
    let f = Fixture::either().await;
    f.set(json!({"agent":WORKER})).await;
    let round = f.ask(PEER).await;
    let approved = f.approve(&peer(), &round).await;
    bind(&f.w, WORKER, None).await;
    f.w.state.lock().unwrap().revision += 1;
    assert_eq!(f.history().await["reviews"], json!([approved]));
    f.contributors(&["ep_human", CONTROLLER]).await;
    f.set(json!({"agent":null})).await;
    f.contributors(&["ep_human", CONTROLLER]).await;
    assert_eq!(f.set(json!({"state":"done"})).await["state"], "done");
}

#[tokio::test]
async fn p16_transfer() {
    let f = Fixture::either().await;
    let fourth = f.w.member("mb_fourth");
    f.set(json!({"agent":WORKER})).await;
    bind(&f.w, WORKER, None).await;
    bind(&f.w, WORKER, Some(PEER)).await;
    f.contributors(&["ep_human", CONTROLLER, PEER]).await;
    for id in [CONTROLLER, PEER] {
        let error = f.deny_as(&human(), id).await;
        assert_eq!(error.message, "Reviewer is ineligible");
    }
    let round = f.ask(&fourth.principal).await;
    f.approve(&fourth, &round).await;
}
