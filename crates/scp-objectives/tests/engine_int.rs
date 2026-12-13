#![cfg(feature = "engine")]
mod support;

use scp_objectives::engine::query::{rank_after, rank_between};
use scp_objectives::engine::{Dialect, schema};
use scp_objectives::types::{ObjCaller, ObjCallerKind};
use serde_json::json;
use support::*;

#[test]
fn appended_ranks_stay_short_and_sorted_and_a_rank_fits_between_any_two() {
    let mut last: Option<String> = None;
    let mut appended = Vec::new();
    for _ in 0..20000 {
        let next = rank_after(last.as_deref());
        appended.push(next.clone());
        last = Some(next);
    }
    let mut sorted = appended.clone();
    sorted.sort();
    assert_eq!(sorted, appended);
    assert_eq!(appended.last().unwrap().len(), 5);

    let mut lo: Option<String> = None;
    let mut ranks = Vec::new();
    for _ in 0..50 {
        let next = rank_between(lo.as_deref(), None).unwrap();
        ranks.push(next.clone());
        lo = Some(next);
    }
    let mut sorted = ranks.clone();
    sorted.sort();
    assert_eq!(sorted, ranks);
    let mid = rank_between(Some("a"), Some("b")).unwrap();
    assert!(mid.as_str() > "a" && mid.as_str() < "b");
}

#[tokio::test]
async fn watchers_get_an_item_as_they_may_see_it_not_as_its_writer_sees_it() {
    let (w, _) = World::seeded().await;
    let made = w
        .ok(
            &human(),
            "obj_create",
            json!({"space": "scp", "kind": "issue", "title": "x"}),
        )
        .await;
    let id = made["id"].as_str().unwrap();
    let nobody = ObjCaller {
        principal: "ep_nobody".into(),
        kind: ObjCallerKind::Agent,
        steward: false,
        read_only: false,
    };
    assert!(w.obj.item_for(&nobody, id).await.unwrap().is_none());
    let seen = w.obj.item_for(&human(), id).await.unwrap().unwrap();
    assert_eq!(seen.id, id);
    assert!(
        w.obj
            .item_for(&human(), "obj_nothing")
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn an_older_store_gains_the_new_columns() {
    let sql = store().await;
    sql.all(
        "CREATE TABLE obj_links (id TEXT PRIMARY KEY, space TEXT NOT NULL, item TEXT NOT NULL, url TEXT NOT NULL, kind TEXT NOT NULL, title TEXT NOT NULL, meta TEXT NOT NULL, created_by TEXT NOT NULL, created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL)",
        &[],
    )
    .await
    .unwrap();
    schema::migrate(sql.as_ref()).await.unwrap();
    let columns = match sql.dialect() {
        Dialect::Sqlite => "SELECT name FROM pragma_table_info('obj_links')",
        Dialect::Postgres => {
            "SELECT column_name AS name FROM information_schema.columns WHERE table_schema = current_schema() AND table_name = 'obj_links'"
        }
    };
    let names: Vec<String> = sql
        .all(columns, &[])
        .await
        .unwrap()
        .iter()
        .map(|r| r.str("name").unwrap())
        .collect();
    assert!(names.iter().any(|n| n == "removed_at"), "{names:?}");
}

#[tokio::test]
async fn a_repeated_client_id_answers_nothing_once_its_caller_no_longer_sees_the_space() {
    let (w, _) = World::seeded().await;
    let bob = ObjCaller {
        principal: "ep_bob".into(),
        kind: ObjCallerKind::Human,
        steward: false,
        read_only: false,
    };
    w.ok(
        &human(),
        "obj_space_member",
        json!({"space": "scp", "principal": "ep_bob", "role": "member"}),
    )
    .await;
    let create = json!({"space": "scp", "kind": "issue", "title": "secret", "body": "hidden", "client_id": "k-rev"});
    let made = w.ok(&bob, "obj_create", create.clone()).await;
    assert_eq!(
        w.ok(&bob, "obj_create", create.clone()).await["id"],
        made["id"]
    );
    w.ok(
        &human(),
        "obj_space_member",
        json!({"space": "scp", "principal": "ep_bob", "remove": true}),
    )
    .await;
    assert_eq!(w.code(&bob, "obj_create", create).await, "not_found");
}

fn emitted(w: &World) -> usize {
    w.state.lock().unwrap().emitted.len()
}

#[tokio::test]
async fn grant_mapping_and_release_outside_a_host_transaction_commit_and_publish_under_the_engine_gate()
 {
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
    let before = emitted(&w);
    let spec = json!({"item": p["id"]});
    let (mapped, out) = w
        .obj
        .map_objective(&h, "ep_new", spec.as_object().unwrap(), "w", None)
        .await
        .unwrap();
    assert_eq!(mapped["short_id"], "SCP-1");
    assert!(out.is_empty());
    assert!(emitted(&w) > before);

    let before = emitted(&w);
    let (moved, out) = w.obj.release_in_tx("ep_new", None).await.unwrap();
    assert_eq!(moved, 1);
    assert!(out.is_empty());
    assert_eq!(emitted(&w), before + 1);
}

#[tokio::test]
async fn a_kind_only_grant_creates_under_the_granters_objective_only_while_it_is_the_agent_of_that_open_item()
 {
    let (w, _) = World::seeded().await;
    let h = human();
    let lead = w.agent("ep_lead");
    w.agent("ep_new");
    w.set_parent("ep_new", "ep_lead");
    for principal in ["ep_lead", "ep_new"] {
        w.ok(
            &h,
            "obj_space_member",
            json!({"space": "scp", "principal": principal, "role": "member"}),
        )
        .await;
    }
    let project = w
        .ok(
            &h,
            "obj_create",
            json!({"space": "scp", "kind": "project", "title": "p", "agent": "ep_lead"}),
        )
        .await;
    let other = w
        .ok(
            &h,
            "obj_create",
            json!({"space": "scp", "kind": "project", "title": "q"}),
        )
        .await;
    let spec = json!({"kind": "issue"});
    let map = |granter_item: String| {
        let (w, lead, spec) = (&w, &lead, &spec);
        async move {
            w.obj
                .map_objective(
                    lead,
                    "ep_new",
                    spec.as_object().unwrap(),
                    "w",
                    Some(granter_item.as_str()),
                )
                .await
                .unwrap()
                .0
        }
    };
    let id = |v: &serde_json::Value| v["id"].as_str().unwrap().to_owned();
    assert_eq!(map(id(&project)).await["short_id"], "SCP-3");
    w.ok(
        &h,
        "obj_update",
        json!({"item": project["id"], "set": {"status": "completed"}}),
    )
    .await;
    assert!(map(id(&project)).await.is_null());
    assert!(map(id(&other)).await.is_null());
}

#[tokio::test]
async fn a_grant_maps_with_the_granters_own_rights_never_as_a_steward() {
    let w = World::new().await;
    let h = human();
    w.ok(
        &h,
        "obj_space_create",
        json!({"slug": "priv", "key": "PRV", "name": "P", "access": "private"}),
    )
    .await;
    w.agent("ep_new");
    w.ok(
        &h,
        "obj_space_member",
        json!({"space": "priv", "principal": "ep_new", "role": "member"}),
    )
    .await;
    let item = w
        .ok(
            &h,
            "obj_create",
            json!({"space": "priv", "kind": "issue", "title": "secret"}),
        )
        .await;
    let system = ObjCaller {
        principal: "system".into(),
        kind: ObjCallerKind::Human,
        steward: true,
        read_only: false,
    };
    assert_eq!(
        w.ok(
            &system,
            "obj_grant_map",
            json!({"granter": "ep_bob", "endpoint": "ep_new", "objective": {"item": item["id"]}}),
        )
        .await,
        serde_json::Value::Null
    );
    assert!(
        w.ok(
            &system,
            "obj_grant_map",
            json!({"granter": "ep_human", "endpoint": "ep_new", "objective": {"item": item["id"]}}),
        )
        .await["item"]
            .is_string()
    );
}

fn bob() -> ObjCaller {
    ObjCaller {
        principal: "ep_bob".into(),
        kind: ObjCallerKind::Human,
        steward: false,
        read_only: false,
    }
}

#[tokio::test]
async fn a_replayed_space_change_shows_the_member_list_only_to_a_caller_still_admin() {
    let (w, _) = World::seeded().await;
    let h = human();
    w.ok(
        &h,
        "obj_space_member",
        json!({"space": "scp", "principal": "ep_bob", "role": "admin"}),
    )
    .await;
    let p = json!({"space": "scp", "set": {"name": "Renamed"}, "client_id": "k-roster"});
    assert!(w.ok(&bob(), "obj_space_update", p.clone()).await["members"].is_array());
    w.ok(
        &h,
        "obj_space_member",
        json!({"space": "scp", "principal": "ep_bob", "role": "member"}),
    )
    .await;
    let replay = w.ok(&bob(), "obj_space_update", p).await;
    assert!(replay.get("members").is_none(), "{replay}");
}

#[tokio::test]
async fn a_retry_hashes_its_params_as_javascript_prints_them() {
    let (w, _) = World::seeded().await;
    let h = human();
    let made = w
        .ok(
            &h,
            "obj_create",
            json!({"space": "scp", "kind": "issue", "title": "x", "estimate": 2, "client_id": "k-num"}),
        )
        .await;
    let again = w
        .ok(
            &h,
            "obj_create",
            json!({"space": "scp", "kind": "issue", "title": "x", "estimate": 2.0, "client_id": "k-num"}),
        )
        .await;
    assert_eq!(again["id"], made["id"]);
}

#[tokio::test]
async fn a_sqlite_statement_from_outside_a_transaction_waits_for_it_and_a_dropped_one_rolls_back() {
    use scp_objectives::engine::{ObjSql, SqlValue};
    use scp_objectives::store::SqliteObjStore;
    use std::sync::Arc;
    let store = Arc::new(SqliteObjStore::open(":memory:").await.unwrap());
    store
        .all("CREATE TABLE t (n INTEGER NOT NULL)", &[])
        .await
        .unwrap();
    let (go, wait) = tokio::sync::oneshot::channel::<()>();
    let inner = store.clone();
    let tx = tokio::spawn(async move {
        let sql = inner.clone();
        inner
            .transaction(Box::pin(async move {
                sql.all("INSERT INTO t (n) VALUES (?)", &[SqlValue::Int(1)])
                    .await?;
                let _ = wait.await;
                Ok(serde_json::Value::Null)
            }))
            .await
    });
    tokio::task::yield_now().await;
    let reader = store.clone();
    let read = tokio::spawn(async move { reader.all("SELECT n FROM t", &[]).await });
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    assert!(!read.is_finished());
    tx.abort();
    let _ = tx.await;
    drop(go);
    let seen = read.await.unwrap().unwrap();
    assert!(seen.is_empty(), "{seen:?}");
    store
        .all("INSERT INTO t (n) VALUES (?)", &[SqlValue::Int(2)])
        .await
        .unwrap();
    assert_eq!(store.all("SELECT n FROM t", &[]).await.unwrap().len(), 1);
}

#[tokio::test]
async fn a_project_links_the_initiatives_its_references_resolve_to_once_each() {
    let (w, _) = World::seeded().await;
    let h = human();
    let ini = w
        .ok(
            &h,
            "obj_create",
            json!({"space": "scp", "kind": "initiative", "title": "goal"}),
        )
        .await;
    let id = ini["id"].as_str().unwrap();
    let p = w
        .ok(
            &h,
            "obj_create",
            json!({"space": "scp", "kind": "project", "title": "p", "initiatives": [format!("{id} "), " SCP-1 ", id]}),
        )
        .await;
    let got = w.ok(&h, "obj_get", json!({"item": id})).await;
    assert_eq!(got["projects"].as_array().unwrap().len(), 1, "{got}");
    assert_eq!(
        w.ok(&h, "obj_get", json!({"item": p["id"]})).await["initiatives"],
        json!([id])
    );
}

#[tokio::test]
async fn an_edit_never_overwrites_record_data_it_cannot_read() {
    use scp_objectives::engine::SqlValue;
    let (w, _) = World::seeded().await;
    let h = human();
    let t = w
        .ok(
            &h,
            "obj_put",
            json!({"type": "template", "space": "scp", "name": "t", "kind": "issue"}),
        )
        .await;
    let id = t["id"].as_str().unwrap();
    let stored = r#"{"name":"t","kind":"issue","fields":{"title":"\ud800"},"children":[]}"#;
    w.obj
        .sql()
        .all(
            "UPDATE obj_records SET data = ? WHERE id = ?",
            &[SqlValue::from(stored), SqlValue::from(id)],
        )
        .await
        .unwrap();
    assert_eq!(
        w.code(
            &h,
            "obj_put",
            json!({"type": "template", "id": id, "name": "renamed"}),
        )
        .await,
        "unavailable"
    );
    let row = w
        .obj
        .sql()
        .all(
            "SELECT data FROM obj_records WHERE id = ?",
            &[SqlValue::from(id)],
        )
        .await
        .unwrap();
    assert_eq!(row[0].str("data").unwrap(), stored);
}

#[tokio::test]
async fn saved_views_need_the_space_on_replay_and_a_human_member_when_shared_and_cycle_names_are_scanned()
 {
    let (w, _) = World::seeded().await;
    let h = human();
    w.ok(
        &h,
        "obj_space_member",
        json!({"space": "scp", "principal": "ep_bob", "role": "member"}),
    )
    .await;
    let view = w
        .ok(
            &bob(),
            "obj_put",
            json!({"type": "view", "space": "scp", "name": "mine", "shared": true}),
        )
        .await;
    let edit = json!({"type": "view", "id": view["id"], "name": "renamed", "client_id": "k-view"});
    assert_eq!(
        w.ok(&bob(), "obj_put", edit.clone()).await["name"],
        "renamed"
    );
    w.ok(
        &h,
        "obj_space_member",
        json!({"space": "scp", "principal": "ep_bob", "role": "guest"}),
    )
    .await;
    assert_eq!(
        w.code(
            &bob(),
            "obj_put",
            json!({"type": "view", "id": view["id"], "name": "again"}),
        )
        .await,
        "scope_refused"
    );
    w.ok(
        &h,
        "obj_space_member",
        json!({"space": "scp", "principal": "ep_bob", "remove": true}),
    )
    .await;
    assert_eq!(w.code(&bob(), "obj_put", edit).await, "not_found");
    let admin = w.agent("ep_admin");
    w.ok(
        &h,
        "obj_space_member",
        json!({"space": "scp", "principal": "ep_admin", "role": "admin"}),
    )
    .await;
    assert_eq!(
        w.code(
            &admin,
            "obj_put",
            json!({"type": "view", "id": view["id"], "name": "taken"}),
        )
        .await,
        "scope_refused"
    );
    assert_eq!(
        w.code(
            &h,
            "obj_put",
            json!({"type": "cycle", "space": "scp", "name": "scp_t_secret", "starts_on": "2027-03-01", "ends_on": "2027-03-07"}),
        )
        .await,
        "secret_refused"
    );
}

#[tokio::test]
async fn a_topic_subscription_follows_its_topic_even_beside_an_item() {
    let (w, _) = World::seeded().await;
    let h = human();
    w.ok(
        &h,
        "obj_space_create",
        json!({"slug": "priv", "key": "PRV", "name": "P", "access": "private"}),
    )
    .await;
    for space in ["scp", "priv"] {
        w.ok(
            &h,
            "obj_space_member",
            json!({"space": space, "principal": "ep_bob", "role": "member"}),
        )
        .await;
    }
    w.ok(
        &h,
        "obj_create",
        json!({"space": "priv", "kind": "issue", "title": "hidden"}),
    )
    .await;
    let open = w
        .ok(
            &h,
            "obj_create",
            json!({"space": "scp", "kind": "issue", "title": "open"}),
        )
        .await;
    let sub = json!({"topic": "local/#obj.priv", "item": open["id"], "replay": true, "client_id": "k-mixed"});
    let first = w.ok(&bob(), "obj_subscribe", sub.clone()).await;
    assert!(!first["events"].as_array().unwrap().is_empty());
    w.ok(
        &h,
        "obj_space_member",
        json!({"space": "priv", "principal": "ep_bob", "remove": true}),
    )
    .await;
    assert_eq!(w.code(&bob(), "obj_subscribe", sub).await, "not_found");
}

#[tokio::test]
async fn a_state_sort_over_a_space_named_twice_lists_each_item_once() {
    let (w, _) = World::seeded().await;
    let h = human();
    for title in ["a", "b"] {
        w.ok(
            &h,
            "obj_create",
            json!({"space": "scp", "kind": "issue", "title": title}),
        )
        .await;
    }
    let r = w
        .ok(
            &h,
            "obj_items",
            json!({"spaces": ["scp", "local/scp"], "sort": [{"field": "state", "dir": "asc"}]}),
        )
        .await;
    assert_eq!(r["items"].as_array().unwrap().len(), 2, "{r}");
}

struct Failing {
    inner: std::sync::Arc<dyn scp_objectives::engine::ObjSql>,
    fail: std::sync::Mutex<Option<&'static str>>,
    savepoint_error: std::sync::Mutex<Option<scp_core::protocol::RelayError>>,
}

impl Failing {
    async fn new() -> Self {
        Self {
            inner: store().await,
            fail: Default::default(),
            savepoint_error: Default::default(),
        }
    }
}

#[async_trait::async_trait]
impl scp_objectives::engine::ObjSql for Failing {
    fn dialect(&self) -> Dialect {
        self.inner.dialect()
    }

    async fn all(
        &self,
        query: &str,
        params: &[scp_objectives::engine::SqlValue],
    ) -> Result<Vec<scp_objectives::engine::Row>, scp_core::protocol::RelayError> {
        let failing = *self.fail.lock().unwrap();
        if failing.is_some_and(|prefix| query.starts_with(prefix)) {
            self.inner
                .all("SELECT * FROM obj_no_such_table", &[])
                .await?;
            return Err(scp_core::protocol::RelayError::new(
                scp_core::protocol::ErrorCode::Unavailable,
                "disk gone",
            ));
        }
        self.inner.all(query, params).await
    }

    async fn transaction<'a>(
        &'a self,
        work: scp_objectives::engine::sql::TxWork<'a>,
    ) -> Result<serde_json::Value, scp_core::protocol::RelayError> {
        let nested = self.inner.in_transaction() == Some(true);
        let fail = *self.fail.lock().unwrap();
        if !nested && fail == Some("COMMIT") {
            return self
                .inner
                .transaction(Box::pin(async move {
                    let answer = work.await.expect("mapping must finish before commit");
                    self.inner
                        .all("INSERT INTO fail_commit (item) VALUES ('missing')", &[])
                        .await
                        .unwrap();
                    Ok(answer)
                }))
                .await;
        }
        let result = self.inner.transaction(work).await;
        if nested {
            *self.savepoint_error.lock().unwrap() = result.as_ref().err().cloned();
        }
        result
    }

    fn in_transaction(&self) -> Option<bool> {
        self.inner.in_transaction()
    }
}

#[tokio::test]
async fn a_store_failure_of_its_own_wording_still_fails_a_grant_map_rather_than_refusing_it() {
    use scp_objectives::engine::Objectives;
    use std::sync::Arc;
    let base = World::new().await;
    let failing = Arc::new(Failing::new().await);
    let obj = Objectives::new(failing.clone(), Arc::new(Host(base.state.clone())), None);
    obj.migrate().await.unwrap();
    let w = World {
        obj,
        state: base.state,
    };
    let h = human();
    w.ok(
        &h,
        "obj_space_create",
        json!({"slug": "scp", "key": "SCP", "name": "SCP"}),
    )
    .await;
    w.agent("ep_new");
    w.ok(
        &h,
        "obj_space_member",
        json!({"space": "scp", "principal": "ep_new", "role": "member"}),
    )
    .await;
    let item = w
        .ok(
            &h,
            "obj_create",
            json!({"space": "scp", "kind": "issue", "title": "x"}),
        )
        .await;
    *failing.fail.lock().unwrap() = Some("UPDATE obj_items");
    let system = ObjCaller {
        principal: "system".into(),
        kind: ObjCallerKind::Human,
        steward: true,
        read_only: false,
    };
    assert_eq!(
        w.code(
            &system,
            "obj_grant_map",
            json!({"granter": "ep_human", "endpoint": "ep_new", "objective": {"item": item["id"]}}),
        )
        .await,
        "unavailable"
    );
}

mod grant_receipts {
    use super::*;
    use scp_core::protocol::ErrorCode;
    use scp_objectives::engine::sql::is_storage;
    use scp_objectives::engine::{GrantInputs, ObjSql, Objectives, Res, Row};
    use scp_objectives::store::{PostgresObjStore, SqliteObjStore};
    use serde_json::Value;
    use std::sync::Arc;

    const SCOPE: &str = "bridge:test";

    fn op(at: i64) -> String {
        format!("g_{at}_{}", "a".repeat(32))
    }

    struct Spend {
        w: World,
        lead: ObjCaller,
        parent: String,
        objective: Value,
    }

    impl Spend {
        async fn new(sql: Arc<dyn ObjSql>) -> Self {
            let mut w = World::with_store(sql).await;
            w.obj = w.obj.with_concurrent_reads();
            let lead = w.agent("ep_lead");
            w.agent("ep_worker");
            w.set_parent("ep_worker", "ep_lead");
            w.ok(
                &human(),
                "obj_space_create",
                json!({"slug": "scp", "key": "SCP", "name": "SCP"}),
            )
            .await;
            w.ok(
                &human(),
                "obj_space_member",
                json!({"space": "scp", "principal": "ep_lead", "role": "member", "tree": true}),
            )
            .await;
            let parent = w
                .ok(
                    &human(),
                    "obj_create",
                    json!({"space": "scp", "kind": "project", "agent": "ep_lead", "title": "work"}),
                )
                .await;
            Self {
                w,
                lead,
                parent: parent["id"].as_str().unwrap().to_owned(),
                objective: json!({"kind": "issue", "brief": "hello"}),
            }
        }

        fn input(&self) -> GrantInputs<'_> {
            GrantInputs {
                from: "ep_lead",
                from_holder: Some("lead"),
                child: "ep_worker",
                child_holder: Some("worker"),
                objective: self.objective.as_object().unwrap(),
                title: "test",
                granter_item: Some(&self.parent),
            }
        }

        async fn map(&self, id: &str) -> Res<Value> {
            self.w
                .obj
                .map_grant_receipt(SCOPE, id, &self.lead, self.input())
                .await
        }

        fn effects(&self) -> (usize, usize) {
            let state = self.w.state.lock().unwrap();
            (state.emitted.len(), state.delivered.len())
        }

        async fn rows(&self, query: &str) -> Vec<Row> {
            self.w.obj.sql().all(query, &[]).await.unwrap()
        }
    }

    #[tokio::test]
    async fn only_the_original_inputs_replay_and_only_while_the_child_can_read() {
        let mut g = Spend::new(store().await).await;
        let id = op(START);
        let first = g.map(&id).await.unwrap();
        assert_eq!(first["endpoint"], "ep_worker");
        assert_eq!(first["mapping"]["short_id"], "SCP-2");
        assert_eq!(first["mapping"]["address"], "local/scp/SCP-2");
        let before = g.effects();
        g.objective = json!({"brief": "hello", "kind": "issue"});
        assert_eq!(g.map(&id).await.unwrap(), first);
        let input = g.input();
        for changed in [
            GrantInputs {
                from: "other",
                ..input
            },
            GrantInputs {
                from_holder: Some("other"),
                ..input
            },
            GrantInputs {
                child: "other",
                ..input
            },
            GrantInputs {
                child_holder: Some("other"),
                ..input
            },
            GrantInputs {
                title: "other",
                ..input
            },
            GrantInputs {
                granter_item: Some("other"),
                ..input
            },
        ] {
            let result =
                g.w.obj
                    .map_grant_receipt(SCOPE, &id, &g.lead, changed)
                    .await;
            assert_eq!(result.unwrap_err().code, ErrorCode::InvalidParams);
        }
        for objective in [
            json!({"kind": "project", "brief": "hello"}),
            json!({"kind": "issue", "brief": "other"}),
            json!({"kind": "issue", "brief": "hello", "item": g.parent}),
        ] {
            g.objective = objective;
            assert_eq!(g.map(&id).await.unwrap_err().code, ErrorCode::InvalidParams);
        }
        g.objective = json!({"kind": "issue", "brief": "hello"});
        assert_eq!(g.effects(), before);
        g.w.ok(
            &human(),
            "obj_space_member",
            json!({"space": "scp", "principal": "ep_lead", "role": "member", "tree": false}),
        )
        .await;
        let before = g.effects();
        assert_eq!(g.map(&id).await.unwrap(), json!({"mapping": null}));
        assert_eq!(g.effects(), before);
        g.w.ok(
            &human(),
            "obj_space_member",
            json!({"space": "scp", "principal": "ep_worker", "role": "guest"}),
        )
        .await;
        assert_eq!(g.map(&id).await.unwrap(), first);
    }

    #[tokio::test]
    async fn a_member_losing_access_withholds_the_mapping_even_when_the_child_can_read() {
        let g = Spend::new(store().await).await;
        let objective = json!({"item": g.parent});
        let input = GrantInputs {
            from: "ep_human",
            from_holder: None,
            objective: objective.as_object().unwrap(),
            granter_item: None,
            ..g.input()
        };
        let id = op(START);
        let map = async |steward| {
            let member = ObjCaller {
                principal: "mb_owner".into(),
                kind: ObjCallerKind::Member,
                steward,
                read_only: false,
            };
            g.w.obj
                .map_grant_receipt(SCOPE, &id, &member, input)
                .await
                .unwrap()
        };
        let first = map(true).await;
        assert_eq!(first["mapping"]["item"], g.parent);
        assert_eq!(
            g.w.state
                .lock()
                .unwrap()
                .emitted
                .last()
                .unwrap()
                .event
                .actor,
            "mb_owner"
        );
        let before = g.effects();
        assert_eq!(map(false).await, json!({"mapping": null}));
        assert_eq!(map(true).await, first);
        assert_eq!(g.effects(), before);
    }

    #[tokio::test]
    async fn expiry_survives_collection_and_future_skew_stops_at_five_minutes() {
        let mut g = Spend::new(store().await).await;
        let id = op(START);
        let before = g.effects();
        for bad in [
            op(START + 300_001),
            op(-1),
            id.replace("g_", "g_0"),
            id.replace("g_", "g_+"),
            id.to_uppercase(),
            id.replace('a', "A"),
            id[1..].to_owned(),
            id[..id.len() - 1].to_owned(),
            op(9_007_199_254_740_992),
            format!("g_100000000000000000000_{}", "a".repeat(32)),
        ] {
            assert_eq!(
                g.map(&bad).await.unwrap_err().code,
                ErrorCode::InvalidParams
            );
        }
        g.objective["brief"] = json!("bad\0text");
        assert_eq!(g.map(&id).await.unwrap_err().code, ErrorCode::InvalidParams);
        g.objective["brief"] = json!("hello");
        assert_eq!(g.map(&op(0)).await.unwrap(), json!({"mapping": null}));
        assert!(g.rows("SELECT * FROM obj_grant_receipts").await.is_empty());
        assert_eq!(g.effects(), before);
        let future = g.map(&op(START + 300_000)).await.unwrap();
        assert_eq!(future["mapping"]["short_id"], "SCP-2");
        let first = g.map(&id).await.unwrap();
        assert_eq!(first["mapping"]["short_id"], "SCP-3");
        let before = g.effects();
        g.w.advance(86_399_999);
        assert_eq!(g.map(&id).await.unwrap(), first);
        g.w.advance(1);
        assert_eq!(g.map(&id).await.unwrap(), json!({"mapping": null}));
        let rows = g.rows("SELECT op_id FROM obj_grant_receipts").await;
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].str("op_id").unwrap(), op(START + 300_000));
        assert_eq!(g.map(&id).await.unwrap(), json!({"mapping": null}));
        assert_eq!(g.effects(), before);
    }

    #[tokio::test]
    async fn failures_roll_back_the_child_and_events_but_a_refusal_commits_a_stable_null() {
        let sql = Arc::new(Failing::new().await);
        let g = Spend::new(sql.clone()).await;
        let id = op(START);
        let before = g.effects();
        let events = g.rows("SELECT id FROM obj_events ORDER BY seq").await;
        for (fail, delivery) in [
            (Some("INSERT INTO obj_events"), false),
            (Some("UPDATE obj_grant_receipts"), false),
            (None, true),
        ] {
            *sql.fail.lock().unwrap() = fail;
            g.w.state.lock().unwrap().deliver_fails = delivery;
            assert_eq!(g.map(&id).await.unwrap_err().code, ErrorCode::Unavailable);
            assert_eq!(g.effects(), before);
            assert!(g.rows("SELECT * FROM obj_grant_receipts").await.is_empty());
            assert_eq!(g.rows("SELECT id FROM obj_items").await.len(), 1);
            assert_eq!(
                g.rows("SELECT id FROM obj_events ORDER BY seq").await,
                events
            );
        }
        g.w.state.lock().unwrap().deliver_fails = false;
        for agent in [Value::Null, json!("ep_lead")] {
            g.w.ok(
                &human(),
                "obj_update",
                json!({"item": g.parent, "set": {"agent": agent}}),
            )
            .await;
            let before = g.effects();
            assert_eq!(g.map(&id).await.unwrap(), json!({"mapping": null}));
            assert_eq!(g.effects(), before);
        }
        let rows = g.rows("SELECT answer FROM obj_grant_receipts").await;
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].str("answer").unwrap(), r#"{"mapping":null}"#);
        let fresh = g.map(&op(START + 1)).await.unwrap();
        assert_eq!(fresh["mapping"]["short_id"], "SCP-2");
    }

    #[tokio::test]
    async fn only_a_mapping_refusal_commits_null_when_both_rollbacks_are_unavailable() {
        let sql = Arc::new(Failing::new().await);
        let g = Spend::new(sql.clone()).await;
        let id = op(START);
        let before = g.effects();
        *sql.fail.lock().unwrap() = Some("SELECT 1 FROM obj_items WHERE id = ? AND agent = ?");
        let failure = g.map(&id).await.unwrap_err();
        assert_eq!(failure.code, ErrorCode::Unavailable);
        assert!(is_storage(&failure));
        assert_eq!(sql.savepoint_error.lock().unwrap().take(), Some(failure));
        assert!(g.rows("SELECT * FROM obj_grant_receipts").await.is_empty());
        assert_eq!(g.rows("SELECT id FROM obj_items").await.len(), 1);

        *sql.fail.lock().unwrap() = None;
        g.w.state.lock().unwrap().parents.remove("ep_worker");
        let none = json!({"mapping": null});
        assert_eq!(g.map(&id).await.unwrap(), none);
        let refusal = sql.savepoint_error.lock().unwrap().take().unwrap();
        assert_eq!(refusal.code, ErrorCode::Unavailable);
        assert!(!is_storage(&refusal));
        let rows = g.rows("SELECT op_id, answer FROM obj_grant_receipts").await;
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].str("op_id").unwrap(), id);
        assert_eq!(rows[0].str("answer").unwrap(), none.to_string());
        g.w.set_parent("ep_worker", "ep_lead");
        assert_eq!(g.map(&id).await.unwrap(), none);
        assert_eq!(g.effects(), before);
        assert_eq!(g.rows("SELECT id FROM obj_items").await.len(), 1);
    }

    #[tokio::test]
    async fn a_failed_commit_leaves_the_same_spend_free_to_map_once() {
        let sql = Arc::new(Failing::new().await);
        let g = Spend::new(sql.clone()).await;
        if sql.dialect() == Dialect::Sqlite {
            g.rows("PRAGMA foreign_keys = ON").await;
        }
        g.rows(
            "CREATE TABLE fail_commit (item TEXT REFERENCES obj_items(id) DEFERRABLE INITIALLY DEFERRED)",
        )
        .await;
        let id = op(START);
        let events = g.rows("SELECT id FROM obj_events ORDER BY seq").await;
        let emitted = g.effects().0;
        *sql.fail.lock().unwrap() = Some("COMMIT");
        assert!(is_storage(&g.map(&id).await.unwrap_err()));
        assert!(g.rows("SELECT * FROM obj_grant_receipts").await.is_empty());
        assert_eq!(g.rows("SELECT id FROM obj_items").await.len(), 1);
        assert_eq!(
            g.rows("SELECT id FROM obj_events ORDER BY seq").await,
            events
        );
        assert_eq!(g.effects().0, emitted);

        *sql.fail.lock().unwrap() = None;
        let answer = g.map(&id).await.unwrap();
        assert_eq!(answer["mapping"]["short_id"], "SCP-2");
        assert_eq!(g.effects().0, emitted + 2);
        let after = g.effects();
        assert_eq!(g.map(&id).await.unwrap(), answer);
        assert_eq!(g.effects(), after);
        let children = g
            .rows("SELECT id FROM obj_items WHERE parent IS NOT NULL")
            .await;
        assert_eq!(children.len(), 1);
        assert_eq!(answer["mapping"]["item"], children[0].str("id").unwrap());
        let rows = g.rows("SELECT answer FROM obj_grant_receipts").await;
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].str("answer").unwrap(), answer.to_string());
    }

    #[tokio::test]
    async fn assignment_refusal_rolls_back_upkeep_and_a_new_binding_can_map() {
        let g = Spend::new(store().await).await;
        g.w.ok(
            &human(),
            "obj_space_member",
            json!({"space": "scp", "principal": "ep_worker", "role": "member"}),
        )
        .await;
        g.w.state.lock().unwrap().parents.remove("ep_worker");
        let checked = checked_on(&g.w).await;
        g.w.advance(86_400_000);
        let id = op(START + 86_400_000);
        let before = g.effects();
        assert_eq!(g.map(&id).await.unwrap(), json!({"mapping": null}));
        assert_eq!(checked_on(&g.w).await, checked);
        g.w.set_parent("ep_worker", "ep_lead");
        assert_eq!(g.map(&id).await.unwrap(), json!({"mapping": null}));
        assert_eq!(g.effects(), before);
        let other =
            g.w.obj
                .map_grant_receipt("bridge:other", &id, &g.lead, g.input())
                .await
                .unwrap();
        assert_eq!(other["mapping"]["short_id"], "SCP-2");
        assert_ne!(checked_on(&g.w).await, checked);
    }

    #[tokio::test]
    async fn two_connections_racing_one_spend_commit_one_child_and_one_answer() {
        async fn race(one: Arc<dyn ObjSql>, two: Arc<dyn ObjSql>) {
            let g = Spend::new(one).await;
            let host = Arc::new(Host(g.w.state.clone()));
            let peer = Objectives::new(two, host, None).with_concurrent_reads();
            peer.migrate().await.unwrap();
            let id = op(START);
            let (events, deliveries) = g.effects();
            let (a, b) = tokio::join!(
                g.map(&id),
                peer.map_grant_receipt(SCOPE, &id, &g.lead, g.input()),
            );
            let answer = a.unwrap();
            assert_eq!(answer["mapping"]["short_id"], "SCP-2");
            assert_eq!(b.unwrap(), answer);
            assert_eq!(g.effects(), (events + 2, deliveries + 1));
            let children = g
                .rows("SELECT id FROM obj_items WHERE parent IS NOT NULL")
                .await;
            assert_eq!(children.len(), 1);
            assert_eq!(answer["mapping"]["item"], children[0].str("id").unwrap());
            let rows = g
                .rows("SELECT inputs, answer, expires_at FROM obj_grant_receipts")
                .await;
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0].str("answer").unwrap(), answer.to_string());
            assert_eq!(rows[0].int("expires_at").unwrap(), START + 86_400_000);
            let inputs = json!([
                "ep_lead",
                "lead",
                "ep_worker",
                "worker",
                null,
                "issue",
                "hello",
                "test",
                g.parent
            ]);
            assert_eq!(rows[0].str("inputs").unwrap(), inputs.to_string());

            let next = op(START + 1);
            let mut waiting = Box::pin(peer.map_grant_receipt(SCOPE, &next, &g.lead, g.input()));
            g.w.obj
                .sql()
                .transaction(Box::pin(async {
                    for (id, title) in [("bad", "test"), (next.as_str(), "bad\0text")] {
                        let input = GrantInputs { title, ..g.input() };
                        let mut invalid =
                            Box::pin(peer.map_grant_receipt(SCOPE, id, &g.lead, input));
                        let poll = futures_util::poll!(invalid.as_mut());
                        let std::task::Poll::Ready(result) = poll else {
                            panic!("invalid spend waited for the writer");
                        };
                        let err = result.unwrap_err();
                        assert_eq!(err.code, ErrorCode::InvalidParams);
                        assert_eq!(err.message, "invalid grant spend");
                    }
                    assert!(futures_util::poll!(waiting.as_mut()).is_pending());
                    g.w.advance(86_400_001);
                    Ok(Value::Null)
                }))
                .await
                .unwrap();
            assert_eq!(waiting.await.unwrap(), json!({"mapping": null}));
            assert!(g.rows("SELECT * FROM obj_grant_receipts").await.is_empty());
            assert_eq!(g.effects(), (events + 2, deliveries + 1));
        }

        if let Some(pool) = pg_pool().await {
            race(
                Arc::new(PostgresObjStore::from_pool(pool.clone())),
                Arc::new(PostgresObjStore::from_pool(pool)),
            )
            .await;
        } else {
            let dir = std::env::temp_dir().join(format!("objgrant-{:016x}", rand::random::<u64>()));
            std::fs::create_dir(&dir).unwrap();
            let path = dir.join("obj.db");
            let path = path.to_str().unwrap();
            race(
                Arc::new(SqliteObjStore::open(path).await.unwrap()),
                Arc::new(SqliteObjStore::open(path).await.unwrap()),
            )
            .await;
            std::fs::remove_dir_all(dir).unwrap();
        }
    }
}

#[tokio::test]
async fn stored_space_settings_keep_their_values_when_a_number_is_written_as_a_float() {
    use scp_objectives::engine::SqlValue;
    let (w, space) = World::seeded().await;
    let h = human();
    w.obj
        .sql()
        .all(
            "UPDATE obj_spaces SET settings = ? WHERE id = ?",
            &[
                SqlValue::from(r#"{"update_stale_days":14.0,"fleet":false}"#),
                SqlValue::from(space["id"].as_str().unwrap()),
            ],
        )
        .await
        .unwrap();
    let got = w.ok(&h, "obj_spaces", json!({"space": "scp"})).await;
    assert_eq!(got["spaces"][0]["settings"]["fleet"], json!(false), "{got}");
    assert_eq!(got["spaces"][0]["settings"]["update_stale_days"], json!(14));
    w.obj
        .sql()
        .all(
            "UPDATE obj_spaces SET settings = ? WHERE id = ?",
            &[
                SqlValue::from(r#"{"fleet":"maybe"}"#),
                SqlValue::from(space["id"].as_str().unwrap()),
            ],
        )
        .await
        .unwrap();
    assert_eq!(
        w.code(&h, "obj_spaces", json!({"space": "scp"})).await,
        "unavailable"
    );
}

#[tokio::test]
async fn a_label_name_two_groups_share_resolves_to_the_first_by_position() {
    let (w, _) = World::seeded().await;
    let h = human();
    let g1 = w
        .ok(
            &h,
            "obj_put",
            json!({"type": "label", "space": "scp", "name": "g1"}),
        )
        .await;
    let g2 = w
        .ok(
            &h,
            "obj_put",
            json!({"type": "label", "space": "scp", "name": "g2"}),
        )
        .await;
    w.ok(
        &h,
        "obj_put",
        json!({"type": "label", "space": "scp", "name": "x", "parent": g2["id"], "position": 5}),
    )
    .await;
    let first = w
        .ok(
            &h,
            "obj_put",
            json!({"type": "label", "space": "scp", "name": "x", "parent": g1["id"], "position": 1}),
        )
        .await;
    let made = w
        .ok(
            &h,
            "obj_create",
            json!({"space": "scp", "kind": "issue", "title": "t", "labels": ["x"]}),
        )
        .await;
    assert_eq!(made["labels"], json!([first["id"]]));
}

#[tokio::test]
async fn a_move_takes_a_milestone_and_a_slug_of_its_destination() {
    let (w, _) = World::seeded().await;
    let h = human();
    let create = |p: serde_json::Value| w.ok(&h, "obj_create", p);
    let p1 = create(json!({"space": "scp", "kind": "project", "title": "one"})).await;
    let p2 = create(json!({"space": "scp", "kind": "project", "title": "two"})).await;
    let m2 = w
        .ok(
            &h,
            "obj_put",
            json!({"type": "milestone", "item": p2["id"], "name": "m2"}),
        )
        .await;
    let issue = create(json!({"parent": p1["id"], "kind": "issue", "title": "i"})).await;
    let moved = w
        .ok(
            &h,
            "obj_update",
            json!({"item": issue["id"], "set": {"parent": p2["id"], "milestone": m2["id"]}}),
        )
        .await;
    assert_eq!(moved["milestone"], m2["id"]);
    let sub = create(json!({"parent": p1["id"], "kind": "project", "title": "sub"})).await;
    create(json!({"parent": p1["id"], "kind": "project", "title": "taken", "slug": "taken"})).await;
    let moved = w
        .ok(
            &h,
            "obj_update",
            json!({"item": sub["id"], "set": {"slug": "taken", "parent": null}}),
        )
        .await;
    assert_eq!(moved["slug"], "taken");
}

#[tokio::test]
async fn upkeep_a_failing_read_committed_still_reaches_live_watchers() {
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
        .await;
    let i = w
        .ok(
            &h,
            "obj_create",
            json!({"space": "scp", "kind": "issue", "title": "x", "cycle": cycles["records"][0]["id"]}),
        )
        .await;
    w.advance(7 * 86_400_000);
    let before = emitted(&w);
    assert_eq!(
        w.code(
            &h,
            "obj_get",
            json!({"item": i["id"], "include": ["nothing"]}),
        )
        .await,
        "invalid_params"
    );
    assert!(emitted(&w) > before);
}

#[tokio::test]
async fn an_initiative_takes_its_projects_health_when_its_own_report_is_not_newer() {
    let (w, _) = World::seeded().await;
    let h = human();
    let ini = w
        .ok(
            &h,
            "obj_create",
            json!({"space": "scp", "kind": "initiative", "title": "goal"}),
        )
        .await;
    let p = w
        .ok(
            &h,
            "obj_create",
            json!({"space": "scp", "kind": "project", "title": "p", "initiatives": [ini["id"]]}),
        )
        .await;
    w.ok(
        &h,
        "obj_put",
        json!({"type": "update", "item": ini["id"], "health": "on_track", "body": "fine"}),
    )
    .await;
    w.ok(
        &h,
        "obj_put",
        json!({"type": "update", "item": p["id"], "health": "off_track", "body": "late"}),
    )
    .await;
    assert_eq!(
        w.ok(&h, "obj_get", json!({"item": ini["id"]})).await["health"],
        "off_track"
    );
}

#[tokio::test]
async fn filter_edges_empty_sets_needs_human_false_and_archived_only_by_its_field() {
    let (w, _) = World::seeded().await;
    let h = human();
    let issue = w
        .ok(
            &h,
            "obj_create",
            json!({"space": "scp", "kind": "issue", "title": "i"}),
        )
        .await;
    let project = w
        .ok(
            &h,
            "obj_create",
            json!({"space": "scp", "kind": "project", "title": "p"}),
        )
        .await;
    let ids = |filter: serde_json::Value| {
        let w = &w;
        let h = &h;
        async move {
            let r = w
                .ok(h, "obj_items", json!({"space": "scp", "filter": filter}))
                .await;
            let mut out: Vec<String> = r["items"]
                .as_array()
                .unwrap()
                .iter()
                .map(|x| x["id"].as_str().unwrap().to_owned())
                .collect();
            out.sort();
            out
        }
    };
    let mut all = vec![
        issue["id"].as_str().unwrap().to_owned(),
        project["id"].as_str().unwrap().to_owned(),
    ];
    all.sort();
    assert_eq!(
        ids(json!({"field": "labels", "op": "has_all", "value": []})).await,
        all
    );
    assert!(
        ids(json!({"field": "members", "op": "has_any", "value": []}))
            .await
            .is_empty()
    );
    assert_eq!(
        ids(json!({"field": "members", "op": "nin", "value": []})).await,
        all
    );
    assert_eq!(
        ids(json!({"field": "members", "op": "has_all", "value": []})).await,
        all
    );
    assert_eq!(
        ids(json!({"field": "needs_human", "op": "eq", "value": false})).await,
        all
    );
    let gone = w
        .ok(
            &h,
            "obj_create",
            json!({"space": "scp", "kind": "issue", "title": "gone", "ext_key": "archived"}),
        )
        .await;
    w.ok(
        &h,
        "obj_update",
        json!({"item": gone["id"], "set": {"archived": true}}),
    )
    .await;
    assert!(
        ids(json!({"field": "ext_key", "op": "eq", "value": "archived"}))
            .await
            .is_empty()
    );
}

#[tokio::test]
async fn link_meta_is_at_most_2048_bytes_not_characters() {
    let (w, _) = World::seeded().await;
    let h = human();
    let item = w
        .ok(
            &h,
            "obj_create",
            json!({"space": "scp", "kind": "issue", "title": "x"}),
        )
        .await;
    assert_eq!(
        w.code(
            &h,
            "obj_put",
            json!({"type": "link", "item": item["id"], "url": "https://example.com/a", "meta": {"t": "é".repeat(1100)}}),
        )
        .await,
        "invalid_params"
    );
}

#[tokio::test]
async fn a_listing_without_a_limit_pages_within_an_obj_page_max_below_50() {
    use scp_objectives::engine::Objectives;
    use scp_objectives::types::ObjLimits;
    use std::sync::Arc;
    let base = World::new().await;
    let limits = ObjLimits {
        obj_page_max: 2,
        ..ObjLimits::default()
    };
    let obj = Objectives::new(
        store().await,
        Arc::new(Host(base.state.clone())),
        Some(limits),
    );
    obj.migrate().await.unwrap();
    let w = World {
        obj,
        state: base.state,
    };
    let h = human();
    w.ok(&h, "obj_space_create", json!({"slug": "scp", "key": "SCP"}))
        .await;
    for n in 0..3 {
        w.ok(
            &h,
            "obj_create",
            json!({"space": "scp", "kind": "issue", "title": format!("i{n}")}),
        )
        .await;
    }
    let items = w.ok(&h, "obj_items", json!({"space": "scp"})).await;
    assert_eq!(items["items"].as_array().unwrap().len(), 2, "{items}");
    assert!(items["cursor"].is_string(), "{items}");
    let states = w
        .ok(&h, "obj_records", json!({"type": "state", "space": "scp"}))
        .await;
    assert!(states["records"].is_array(), "{states}");
    let inbox = w.ok(&h, "obj_inbox", json!({})).await;
    assert!(inbox["notifications"].is_array(), "{inbox}");
}

#[tokio::test]
async fn labels_keep_groups_top_level_count_a_label_brought_back_and_never_block_archiving_on_a_reused_name()
 {
    use scp_objectives::engine::Objectives;
    use scp_objectives::types::ObjLimits;
    use std::sync::Arc;
    let base = World::new().await;
    let limits = ObjLimits {
        obj_labels_max: 4,
        ..ObjLimits::default()
    };
    let obj = Objectives::new(
        store().await,
        Arc::new(Host(base.state.clone())),
        Some(limits),
    );
    obj.migrate().await.unwrap();
    let w = World {
        obj,
        state: base.state,
    };
    let h = human();
    w.ok(
        &h,
        "obj_space_create",
        json!({"slug": "scp", "key": "SCP", "name": "SCP"}),
    )
    .await;
    let put = |p: serde_json::Value| w.call(&h, "obj_put", p);
    let g1 = put(json!({"type": "label", "space": "scp", "name": "g1"}))
        .await
        .unwrap();
    let g2 = put(json!({"type": "label", "space": "scp", "name": "g2"}))
        .await
        .unwrap();
    put(json!({"type": "label", "space": "scp", "name": "child", "parent": g1["id"]}))
        .await
        .unwrap();
    for p in [
        json!({"type": "label", "id": g2["id"], "parent": g2["id"]}),
        json!({"type": "label", "id": g1["id"], "parent": g2["id"]}),
    ] {
        assert_eq!(w.code(&h, "obj_put", p).await, "invalid_params");
    }
    let old = put(json!({"type": "label", "space": "scp", "name": "old"}))
        .await
        .unwrap();
    w.ok(&h, "obj_rm", json!({"type": "label", "id": old["id"]}))
        .await;
    put(json!({"type": "label", "space": "scp", "name": "old"}))
        .await
        .unwrap();
    w.ok(&h, "obj_rm", json!({"type": "label", "id": old["id"]}))
        .await;
    assert_eq!(
        w.code(
            &h,
            "obj_put",
            json!({"type": "label", "id": old["id"], "archived": false}),
        )
        .await,
        "too_large"
    );
}

#[tokio::test]
async fn the_last_state_of_a_category_keeps_its_category() {
    let (w, _) = World::seeded().await;
    assert_eq!(
        w.code(
            &human(),
            "obj_put",
            json!({"type": "state", "space": "scp", "id": "canceled", "category": "completed"}),
        )
        .await,
        "invalid_params"
    );
}

#[tokio::test]
async fn a_record_cursor_of_the_wrong_types_is_refused_before_any_statement_binds_it() {
    use scp_objectives::engine::query::encode_cursor;
    let (w, _) = World::seeded().await;
    for values in [json!([true, "x"]), json!([[1], "x"]), json!([1, 2])] {
        let cursor = encode_cursor(values.as_array().unwrap());
        assert_eq!(
            w.code(
                &human(),
                "obj_records",
                json!({"type": "label", "space": "scp", "cursor": cursor}),
            )
            .await,
            "invalid_params",
            "{values}"
        );
    }
}

#[test]
fn times_render_as_javascript_renders_them_past_year_9999_and_before_year_0() {
    use scp_objectives::engine::iso_ms;
    assert_eq!(iso_ms(253_402_300_800_000), "+010000-01-01T00:00:00.000Z");
    assert_eq!(iso_ms(-62_198_755_200_000), "-000001-01-01T00:00:00.000Z");
    assert_eq!(iso_ms(1_796_817_600_000), "2026-12-09T12:00:00.000Z");
}

#[tokio::test]
async fn a_link_signal_is_only_for_a_pr_link() {
    let (w, _) = World::seeded().await;
    let h = human();
    let item = w
        .ok(
            &h,
            "obj_create",
            json!({"space": "scp", "kind": "issue", "title": "x"}),
        )
        .await;
    for p in [
        json!({"type": "link", "item": item["id"], "url": "https://example.com/d", "signal": "review"}),
        json!({"type": "link", "item": item["id"], "url": "https://example.com/d", "kind": "doc", "signal": "review"}),
    ] {
        assert_eq!(w.code(&h, "obj_put", p).await, "invalid_params");
    }
}

#[tokio::test]
async fn a_string_holding_nul_is_refused_keys_and_nested_values_too() {
    let (w, _) = World::seeded().await;
    let h = human();
    for p in [
        json!({"space": "scp", "kind": "issue", "title": "a\u{0}b"}),
        json!({"space": "scp", "kind": "issue", "title": "x", "ext": {"k\u{0}": 1}}),
    ] {
        assert_eq!(w.code(&h, "obj_create", p).await, "invalid_params");
    }
    assert_eq!(
        w.code(
            &h,
            "obj_items",
            json!({"space": "scp", "filter": {"field": "title", "op": "contains", "value": "\u{0}"}}),
        )
        .await,
        "invalid_params"
    );
    assert!(serde_json::from_str::<serde_json::Value>(r#"{"title":"a\ud800b"}"#).is_err());
    assert_eq!(
        w.ok(
            &h,
            "obj_create",
            json!({"space": "scp", "kind": "issue", "title": "ok \u{1F600}"}),
        )
        .await["title"],
        "ok \u{1F600}"
    );
}

#[tokio::test]
async fn a_timestamp_parameter_needs_an_rfc_3339_offset() {
    let (w, _) = World::seeded().await;
    let h = human();
    for created_at in ["2026-12-01T10:00:00", "2026-12-01", "Dec 1 2026"] {
        assert_eq!(
            w.code(
                &h,
                "obj_create",
                json!({"space": "scp", "kind": "issue", "title": "i", "ext_key": "gh:1", "created_at": created_at}),
            )
            .await,
            "invalid_params",
            "{created_at}"
        );
    }
    let made = w
        .ok(
            &h,
            "obj_create",
            json!({"space": "scp", "kind": "issue", "title": "i", "ext_key": "gh:1", "created_at": "2026-12-01T11:00:00+01:00"}),
        )
        .await;
    assert_eq!(made["created_at"], "2026-12-01T10:00:00.000Z");
    assert_eq!(
        w.code(
            &h,
            "obj_inbox_mark",
            json!({"all": true, "snooze_until": "2099-01-01T00:00:00"}),
        )
        .await,
        "invalid_params"
    );
    assert_eq!(
        w.code(
            &h,
            "obj_items",
            json!({"space": "scp", "filter": {"field": "created_at", "op": "gt", "value": "2026-12-01T00:00:00"}}),
        )
        .await,
        "invalid_params"
    );
    let r = w
        .ok(
            &h,
            "obj_items",
            json!({"space": "scp", "filter": {"field": "created_at", "op": "gt", "value": "2026-11-30T00:00:00Z"}}),
        )
        .await;
    assert_eq!(r["items"].as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn events_and_views_never_disclose_an_item_outside_the_readers_read_scope() {
    let (w, _) = World::seeded().await;
    let h = human();
    w.agent("ep_lane");
    w.ok(
        &h,
        "obj_space_create",
        json!({"slug": "priv", "key": "PRV", "name": "P", "access": "private"}),
    )
    .await;
    for who in ["ep_bob", "ep_lane"] {
        w.ok(
            &h,
            "obj_space_member",
            json!({"space": "scp", "principal": who, "role": "member"}),
        )
        .await;
    }
    let a = w
        .ok(
            &h,
            "obj_create",
            json!({"space": "scp", "kind": "issue", "title": "a", "agent": "ep_lane"}),
        )
        .await;
    w.ok(&bob(), "obj_subscribe", json!({"item": a["id"]}))
        .await;
    let b = w
        .ok(
            &h,
            "obj_create",
            json!({"space": "priv", "kind": "issue", "title": "b"}),
        )
        .await;
    let rel = w
        .ok(
            &h,
            "obj_put",
            json!({"type": "relation", "item": a["id"], "relation": "blocks", "to": b["id"]}),
        )
        .await;
    let find = |events: &serde_json::Value, kind: &str| {
        events["events"]
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["type"] == kind)
            .cloned()
            .unwrap()
    };
    let mine = find(
        &w.ok(
            &bob(),
            "obj_events",
            json!({"space": "scp", "item": a["id"]}),
        )
        .await,
        "related",
    );
    assert_eq!(
        mine["changes"]["relation"]["to"]["to"],
        json!({"hidden": true})
    );
    assert_eq!(mine["changes"]["relation"]["to"]["type"], "blocks");
    assert_eq!(mine["summary"], "blocks an item you can't see");
    let full = find(
        &w.ok(&h, "obj_events", json!({"space": "scp", "item": a["id"]}))
            .await,
        "related",
    );
    assert_eq!(full["changes"]["relation"]["to"]["to"], b["id"]);
    assert_eq!(full["summary"], "blocks PRV-1");
    let all = w.ok(&bob(), "obj_events", json!({"space": "scp"})).await;
    assert!(!all.to_string().contains(b["id"].as_str().unwrap()));
    let inbox = w.ok(&bob(), "obj_inbox", json!({})).await;
    assert_eq!(
        inbox["notifications"][0]["summary"],
        "blocks an item you can't see"
    );
    let delivered = w.state.lock().unwrap().delivered.clone();
    let to_lane = delivered
        .iter()
        .rev()
        .find(|d| d.to.iter().any(|t| t == "ep_lane"))
        .unwrap();
    assert_eq!(to_lane.text, "SCP-1 blocks an item you can't see");
    let replay = w
        .ok(
            &bob(),
            "obj_subscribe",
            json!({"topic": "local/#obj.scp", "replay": true}),
        )
        .await;
    assert!(!replay.to_string().contains("PRV-1"));
    w.ok(&h, "obj_rm", json!({"type": "relation", "id": rel["id"]}))
        .await;
    let gone = find(
        &w.ok(
            &bob(),
            "obj_events",
            json!({"space": "scp", "item": a["id"]}),
        )
        .await,
        "unrelated",
    );
    assert_eq!(
        gone["changes"]["relation"]["from"]["to"],
        json!({"hidden": true})
    );
    assert_eq!(gone["summary"], "no longer blocks an item you can't see");
    let ini = w
        .ok(
            &h,
            "obj_create",
            json!({"space": "priv", "kind": "initiative", "title": "goal"}),
        )
        .await;
    let p = w
        .ok(
            &h,
            "obj_create",
            json!({"space": "scp", "kind": "project", "title": "p"}),
        )
        .await;
    w.ok(
        &h,
        "obj_update",
        json!({"item": p["id"], "set": {"initiatives": ["PRV-2"]}}),
    )
    .await;
    assert_eq!(
        w.ok(&bob(), "obj_get", json!({"item": p["id"]})).await["initiatives"],
        json!([])
    );
    assert_eq!(
        w.ok(&h, "obj_get", json!({"item": p["id"]})).await["initiatives"],
        json!([ini["id"]])
    );
    let events = w
        .ok(
            &bob(),
            "obj_events",
            json!({"space": "scp", "item": p["id"]}),
        )
        .await;
    let last = events["events"].as_array().unwrap().last().unwrap().clone();
    assert_eq!(
        last["changes"]["initiatives"]["to"],
        json!([{"hidden": true}])
    );
}

#[tokio::test]
async fn the_64_initiative_cap_counts_the_links_a_caller_cannot_read() {
    let (w, _) = World::seeded().await;
    let h = human();
    w.ok(
        &h,
        "obj_space_create",
        json!({"slug": "priv", "key": "PRV", "name": "P", "access": "private"}),
    )
    .await;
    w.ok(
        &h,
        "obj_space_member",
        json!({"space": "scp", "principal": "ep_bob", "role": "member"}),
    )
    .await;
    let mut hidden = Vec::new();
    for i in 0..64 {
        let made = w
            .ok(
                &h,
                "obj_create",
                json!({"space": "priv", "kind": "initiative", "title": format!("h{i}")}),
            )
            .await;
        hidden.push(made["id"].clone());
    }
    let seen = w
        .ok(
            &h,
            "obj_create",
            json!({"space": "scp", "kind": "initiative", "title": "seen"}),
        )
        .await;
    let p = w
        .ok(
            &h,
            "obj_create",
            json!({"space": "scp", "kind": "project", "title": "p", "initiatives": hidden}),
        )
        .await;
    assert_eq!(
        w.code(
            &bob(),
            "obj_update",
            json!({"item": p["id"], "set": {"initiatives": [seen["id"]]}})
        )
        .await,
        "invalid_params"
    );
    let count = |v: serde_json::Value| v["initiatives"].as_array().unwrap().len();
    assert_eq!(
        count(w.ok(&h, "obj_get", json!({"item": p["id"]})).await),
        64
    );
}

#[tokio::test]
async fn setting_initiatives_keeps_the_links_its_caller_cannot_read_and_never_names_them() {
    let (w, _) = World::seeded().await;
    let h = human();
    w.ok(
        &h,
        "obj_space_create",
        json!({"slug": "priv", "key": "PRV", "name": "P", "access": "private"}),
    )
    .await;
    w.ok(
        &h,
        "obj_space_member",
        json!({"space": "scp", "principal": "ep_bob", "role": "member"}),
    )
    .await;
    let mut ids = Vec::new();
    for (space, title) in [("priv", "secret"), ("scp", "seen"), ("scp", "other")] {
        let made = w
            .ok(
                &h,
                "obj_create",
                json!({"space": space, "kind": "initiative", "title": title}),
            )
            .await;
        ids.push(made["id"].as_str().unwrap().to_string());
    }
    let [secret, seen, other] = <[String; 3]>::try_from(ids).unwrap();
    let p = w
        .ok(
            &h,
            "obj_create",
            json!({"space": "scp", "kind": "project", "title": "p", "initiatives": [secret, seen]}),
        )
        .await;
    let view = w
        .ok(
            &bob(),
            "obj_update",
            json!({"item": p["id"], "set": {"initiatives": [other]}}),
        )
        .await;
    assert_eq!(view["initiatives"], json!([other]));
    assert!(!view.to_string().contains(&secret));
    assert_eq!(
        w.ok(&bob(), "obj_get", json!({"item": p["id"]})).await["initiatives"],
        json!([other])
    );
    let mut all: Vec<String> = serde_json::from_value(
        w.ok(&h, "obj_get", json!({"item": p["id"]})).await["initiatives"].clone(),
    )
    .unwrap();
    all.sort();
    let mut want = vec![secret.clone(), other.clone()];
    want.sort();
    assert_eq!(all, want);
    let events = w
        .ok(&h, "obj_events", json!({"space": "scp", "item": p["id"]}))
        .await;
    let last = events["events"].as_array().unwrap().last().unwrap().clone();
    assert_eq!(
        last["changes"]["initiatives"],
        json!({"from": [seen], "to": [other]})
    );
    let theirs = w
        .ok(
            &bob(),
            "obj_events",
            json!({"space": "scp", "item": p["id"]}),
        )
        .await;
    assert!(!theirs.to_string().contains(&secret));
    w.ok(
        &bob(),
        "obj_update",
        json!({"item": p["id"], "set": {"initiatives": []}}),
    )
    .await;
    assert_eq!(
        w.ok(&h, "obj_get", json!({"item": p["id"]})).await["initiatives"],
        json!([secret])
    );
}

#[test]
fn a_short_id_is_replaced_only_where_it_stands_alone() {
    use scp_objectives::engine::replace_short_id;
    assert_eq!(replace_short_id("blocks SCP-1", "SCP-1", "x"), "blocks x");
    assert_eq!(
        replace_short_id("blocks SCP-12", "SCP-1", "x"),
        "blocks SCP-12"
    );
    assert_eq!(
        replace_short_id("XSCP-1 and SCP-1.", "SCP-1", "x"),
        "XSCP-1 and x."
    );
}

#[tokio::test]
async fn a_retry_hashes_keys_in_javascript_order_wherever_client_id_stands() {
    let (w, _) = World::seeded().await;
    let h = human();
    let item = w
        .ok(
            &h,
            "obj_create",
            json!({"space": "scp", "kind": "issue", "title": "x"}),
        )
        .await;
    let first: serde_json::Value = serde_json::from_str(&format!(
        r#"{{"client_id": "k-order", "type": "link", "item": "{}", "url": "https://example.com/a", "meta": {{"2": 1, "1": 2, "b": 3}}}}"#,
        item["id"].as_str().unwrap()
    ))
    .unwrap();
    let again: serde_json::Value = serde_json::from_str(&format!(
        r#"{{"type": "link", "item": "{}", "url": "https://example.com/a", "meta": {{"1": 2, "2": 1, "b": 3}}, "client_id": "k-order"}}"#,
        item["id"].as_str().unwrap()
    ))
    .unwrap();
    let made = w.ok(&h, "obj_put", first).await;
    assert_eq!(w.ok(&h, "obj_put", again).await["id"], made["id"]);
}

#[tokio::test]
async fn a_retirement_inside_the_hosts_transaction_never_deadlocks_against_a_waiting_call() {
    let (w, _) = World::seeded().await;
    let h = human();
    w.agent("ep_old");
    w.ok(
        &h,
        "obj_space_member",
        json!({"space": "scp", "principal": "ep_old", "role": "member"}),
    )
    .await;
    w.ok(
        &h,
        "obj_create",
        json!({"space": "scp", "kind": "issue", "title": "x", "agent": "ep_old"}),
    )
    .await;
    let obj = &w.obj;
    let host = obj.sql().transaction(Box::pin(async move {
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        let (n, _) = obj.release_in_tx("ep_old", None).await?;
        Ok(serde_json::Value::from(n))
    }));
    let call = async {
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        w.call(
            &h,
            "obj_create",
            json!({"space": "scp", "kind": "issue", "title": "y"}),
        )
        .await
    };
    let (released, made) = tokio::time::timeout(std::time::Duration::from_secs(10), async {
        tokio::join!(host, call)
    })
    .await
    .expect("the retirement and the call deadlocked");
    assert_eq!(released.unwrap(), serde_json::Value::from(1));
    assert!(made.is_ok());
}

#[tokio::test]
async fn upkeep_that_rolls_back_publishes_nothing() {
    use scp_objectives::engine::Objectives;
    use std::sync::Arc;
    let base = World::new().await;
    let failing = Arc::new(Failing::new().await);
    let obj = Objectives::new(failing.clone(), Arc::new(Host(base.state.clone())), None);
    obj.migrate().await.unwrap();
    let w = World {
        obj,
        state: base.state,
    };
    let h = human();
    w.ok(
        &h,
        "obj_space_create",
        json!({"slug": "scp", "key": "SCP", "name": "SCP", "cycles": {"weeks": 1, "starts_on": "2026-12-07"}}),
    )
    .await;
    let cycles = w
        .ok(&h, "obj_records", json!({"type": "cycle", "space": "scp"}))
        .await;
    w.ok(
        &h,
        "obj_create",
        json!({"space": "scp", "kind": "issue", "title": "x", "cycle": cycles["records"][0]["id"]}),
    )
    .await;
    w.advance(7 * 86_400_000);
    *failing.fail.lock().unwrap() = Some("UPDATE obj_spaces SET checked_on");
    let before = emitted(&w);
    assert_eq!(
        w.code(&h, "obj_spaces", json!({"space": "scp"})).await,
        "unavailable"
    );
    assert_eq!(emitted(&w), before);
    *failing.fail.lock().unwrap() = None;
    w.ok(&h, "obj_spaces", json!({"space": "scp"})).await;
    assert!(emitted(&w) > before);
}

#[tokio::test]
async fn stored_json_that_does_not_parse_fails_closed() {
    use scp_objectives::engine::SqlValue;
    let (w, space) = World::seeded().await;
    let h = human();
    let tpl = w
        .ok(
            &h,
            "obj_put",
            json!({"type": "template", "space": "scp", "name": "t", "kind": "issue"}),
        )
        .await;
    w.obj
        .sql()
        .all(
            "UPDATE obj_records SET data = ? WHERE id = ?",
            &[
                SqlValue::from(r#"{"kind":"issue","fields":{"#),
                SqlValue::from(tpl["id"].as_str().unwrap()),
            ],
        )
        .await
        .unwrap();
    assert_eq!(
        w.code(
            &h,
            "obj_create",
            json!({"space": "scp", "kind": "issue", "title": "x", "template": tpl["id"]}),
        )
        .await,
        "unavailable"
    );
    w.obj
        .sql()
        .all(
            "UPDATE obj_spaces SET settings = ? WHERE id = ?",
            &[
                SqlValue::from(r#"{"fleet": fals"#),
                SqlValue::from(space["id"].as_str().unwrap()),
            ],
        )
        .await
        .unwrap();
    assert_eq!(
        w.code(&h, "obj_spaces", json!({"space": "scp"})).await,
        "unavailable"
    );
}

#[tokio::test]
async fn round_two_core_edges_slug_bom_impossible_cycle_start_and_unrecorded_replay_spaces() {
    use scp_objectives::engine::SqlValue;
    let (w, _) = World::seeded().await;
    let h = human();
    let made = w
        .ok(
            &h,
            "obj_space_create",
            json!({"slug": "\u{feff}bom", "key": "\u{feff}BOM", "name": "B"}),
        )
        .await;
    assert_eq!(made["slug"], "bom");
    assert_eq!(made["key"], "BOM");
    assert_eq!(
        w.code(
            &h,
            "obj_space_create",
            json!({"slug": "nel\u{85}", "key": "NEL", "name": "N"}),
        )
        .await,
        "invalid_params"
    );
    assert_eq!(
        w.code(
            &h,
            "obj_space_update",
            json!({"space": "scp", "set": {"cycles": {"weeks": 1, "starts_on": "2000-99-99"}}}),
        )
        .await,
        "invalid_params"
    );
    let p = json!({"space": "scp", "kind": "issue", "title": "x", "client_id": "k-null"});
    w.ok(&bob_member(&w).await, "obj_create", p.clone()).await;
    w.obj
        .sql()
        .all(
            "UPDATE obj_idem SET spaces = NULL WHERE client_id = ?",
            &[SqlValue::from("k-null")],
        )
        .await
        .unwrap();
    assert_eq!(w.code(&bob(), "obj_create", p).await, "not_found");
}

async fn bob_member(w: &World) -> ObjCaller {
    w.ok(
        &human(),
        "obj_space_member",
        json!({"space": "scp", "principal": "ep_bob", "role": "member"}),
    )
    .await;
    bob()
}

#[tokio::test]
async fn a_topic_retry_depends_only_on_the_topics_space() {
    let (w, _) = World::seeded().await;
    let h = human();
    w.ok(
        &h,
        "obj_space_create",
        json!({"slug": "other", "key": "OTH", "name": "O"}),
    )
    .await;
    for space in ["scp", "other"] {
        w.ok(
            &h,
            "obj_space_member",
            json!({"space": space, "principal": "ep_bob", "role": "member"}),
        )
        .await;
    }
    let sub = json!({"topic": "local/#obj.scp", "space": "other", "client_id": "k-topic"});
    w.ok(&bob(), "obj_subscribe", sub.clone()).await;
    w.ok(
        &h,
        "obj_space_member",
        json!({"space": "other", "principal": "ep_bob", "remove": true}),
    )
    .await;
    assert_eq!(w.ok(&bob(), "obj_subscribe", sub).await["subscribed"], true);
}

#[tokio::test]
async fn a_new_state_goes_after_every_existing_one() {
    let (w, _) = World::seeded().await;
    let h = human();
    w.ok(
        &h,
        "obj_put",
        json!({"type": "state", "space": "scp", "id": "todo", "position": 50}),
    )
    .await;
    let made = w
        .ok(
            &h,
            "obj_put",
            json!({"type": "state", "space": "scp", "name": "Later"}),
        )
        .await;
    assert_eq!(made["position"], 51);
}

#[tokio::test]
async fn a_move_that_clears_a_descendants_milestone_bumps_its_version_and_records_the_change() {
    let (w, _) = World::seeded().await;
    let h = human();
    let create = |p: serde_json::Value| w.ok(&h, "obj_create", p);
    let p1 = create(json!({"space": "scp", "kind": "project", "title": "one"})).await;
    let p2 = create(json!({"space": "scp", "kind": "project", "title": "two"})).await;
    let m1 = w
        .ok(
            &h,
            "obj_put",
            json!({"type": "milestone", "item": p1["id"], "name": "m1"}),
        )
        .await;
    let top = create(json!({"parent": p1["id"], "kind": "issue", "title": "top"})).await;
    let sub = create(
        json!({"parent": top["id"], "kind": "issue", "title": "sub", "milestone": m1["id"]}),
    )
    .await;
    w.ok(
        &h,
        "obj_update",
        json!({"item": top["id"], "set": {"parent": p2["id"]}}),
    )
    .await;
    let after = w.ok(&h, "obj_get", json!({"item": sub["id"]})).await;
    assert_eq!(after["milestone"], serde_json::Value::Null);
    assert_eq!(after["version"], sub["version"].as_i64().unwrap() + 1);
    let events = w
        .ok(&h, "obj_events", json!({"space": "scp", "item": sub["id"]}))
        .await;
    let last = events["events"].as_array().unwrap().last().unwrap().clone();
    assert_eq!(last["type"], "updated");
    assert_eq!(
        last["changes"]["milestone"],
        json!({"from": m1["id"], "to": null})
    );
}

#[tokio::test]
async fn a_failed_native_grant_mapping_rolls_back_alone_and_the_claim_goes_on() {
    use scp_objectives::engine::{Objectives, SqlValue};
    use std::sync::Arc;
    let base = World::new().await;
    let failing = Arc::new(Failing::new().await);
    let obj = Objectives::new(failing.clone(), Arc::new(Host(base.state.clone())), None);
    obj.migrate().await.unwrap();
    let w = World {
        obj,
        state: base.state,
    };
    let h = human();
    let space = w
        .ok(
            &h,
            "obj_space_create",
            json!({"slug": "scp", "key": "SCP", "name": "SCP"}),
        )
        .await;
    w.agent("ep_new");
    w.ok(
        &h,
        "obj_space_member",
        json!({"space": "scp", "principal": "ep_new", "role": "member"}),
    )
    .await;
    let item = w
        .ok(
            &h,
            "obj_create",
            json!({"space": "scp", "kind": "issue", "title": "x"}),
        )
        .await;
    *failing.fail.lock().unwrap() = Some("UPDATE obj_items");
    let obj = &w.obj;
    let spec = json!({"item": item["id"]});
    let space_id = space["id"].as_str().unwrap().to_owned();
    let claimed = obj
        .sql()
        .transaction(Box::pin(async move {
            let (mapped, out) = obj
                .map_objective(&h, "ep_new", spec.as_object().unwrap(), "w", None)
                .await?;
            assert_eq!(mapped, serde_json::Value::Null);
            assert!(out.is_empty());
            obj.sql()
                .all(
                    "UPDATE obj_spaces SET name = ? WHERE id = ?",
                    &[SqlValue::from("claimed"), SqlValue::from(space_id.as_str())],
                )
                .await?;
            Ok(serde_json::Value::Bool(true))
        }))
        .await;
    assert_eq!(claimed.unwrap(), serde_json::Value::Bool(true));
    *failing.fail.lock().unwrap() = None;
    let h = human();
    assert_eq!(
        w.ok(&h, "obj_get", json!({"item": item["id"]})).await["agent"],
        serde_json::Value::Null
    );
    assert_eq!(
        w.ok(&h, "obj_spaces", json!({"space": "scp"})).await["spaces"][0]["name"],
        "claimed"
    );
}

#[tokio::test]
async fn a_read_sees_one_snapshot_so_a_revocation_mid_read_leaks_nothing_written_after_it() {
    use scp_objectives::engine::{ObjSql, Objectives, Row, SqlValue};
    use scp_objectives::store::PostgresObjStore;
    use std::sync::{Arc, Mutex};
    let Some(pool) = pg_pool().await else {
        return;
    };
    struct Racing {
        inner: PostgresObjStore,
        other: PostgresObjStore,
        armed: Mutex<Option<String>>,
    }
    #[async_trait::async_trait]
    impl ObjSql for Racing {
        fn dialect(&self) -> Dialect {
            self.inner.dialect()
        }
        async fn all(
            &self,
            query: &str,
            params: &[SqlValue],
        ) -> Result<Vec<Row>, scp_core::protocol::RelayError> {
            let space = self
                .armed
                .lock()
                .unwrap()
                .take_if(|_| query.starts_with("SELECT * FROM obj_events"));
            if let Some(space) = space {
                self.other
                    .all(
                        "DELETE FROM obj_members WHERE space = ? AND principal = 'ep_bob'",
                        &[SqlValue::from(space.as_str())],
                    )
                    .await?;
                self.other
                    .all(
                        "INSERT INTO obj_events (space, seq, id, at, actor, item, type, changes, record, summary) SELECT space, seq + 1000, id || 'late', at, actor, item, type, changes, record, 'written after the revocation' FROM obj_events WHERE space = ? ORDER BY seq LIMIT 1",
                        &[SqlValue::from(space.as_str())],
                    )
                    .await?;
            }
            self.inner.all(query, params).await
        }
        async fn transaction<'a>(
            &'a self,
            work: scp_objectives::engine::sql::TxWork<'a>,
        ) -> Result<serde_json::Value, scp_core::protocol::RelayError> {
            self.inner.transaction(work).await
        }
        async fn read<'a>(
            &'a self,
            work: scp_objectives::engine::sql::TxWork<'a>,
        ) -> Result<serde_json::Value, scp_core::protocol::RelayError> {
            self.inner.read(work).await
        }
        fn snapshots(&self) -> bool {
            self.inner.snapshots()
        }
    }
    let racing = Arc::new(Racing {
        inner: PostgresObjStore::from_pool(pool.clone()),
        other: PostgresObjStore::from_pool(pool),
        armed: Mutex::new(None),
    });
    let base = World::new().await;
    let obj = Objectives::new(racing.clone(), Arc::new(Host(base.state.clone())), None);
    obj.migrate().await.unwrap();
    let w = World {
        obj,
        state: base.state,
    };
    let h = human();
    let space = w
        .ok(
            &h,
            "obj_space_create",
            json!({"slug": "scp", "key": "SCP", "name": "SCP"}),
        )
        .await;
    w.ok(
        &h,
        "obj_space_member",
        json!({"space": "scp", "principal": "ep_bob", "role": "member"}),
    )
    .await;
    w.ok(
        &h,
        "obj_create",
        json!({"space": "scp", "kind": "issue", "title": "x"}),
    )
    .await;
    *racing.armed.lock().unwrap() = Some(space["id"].as_str().unwrap().to_owned());
    let read = w.ok(&bob(), "obj_events", json!({"space": "scp"})).await;
    assert!(
        !read.to_string().contains("written after the revocation"),
        "{read}"
    );
    assert_eq!(
        w.code(&bob(), "obj_events", json!({"space": "scp"})).await,
        "not_found"
    );
}

#[tokio::test]
async fn contract_answers_archived_snooze_view_sort_progress_fields_view_events_links_by_id_and_overflow()
 {
    let (w, _) = World::seeded().await;
    let h = human();
    w.ok(
        &h,
        "obj_space_member",
        json!({"space": "scp", "principal": "ep_bob", "role": "member"}),
    )
    .await;
    let watched = w
        .ok(
            &h,
            "obj_create",
            json!({"space": "scp", "kind": "issue", "title": "watched"}),
        )
        .await;
    w.ok(&bob(), "obj_subscribe", json!({"item": watched["id"]}))
        .await;
    w.ok(
        &h,
        "obj_update",
        json!({"item": watched["id"], "set": {"title": "watched again"}}),
    )
    .await;
    let note = w.ok(&bob(), "obj_inbox", json!({})).await["notifications"][0]["id"].clone();
    w.ok(
        &bob(),
        "obj_inbox_mark",
        json!({"ids": [note], "archived": true}),
    )
    .await;
    assert_eq!(
        w.code(
            &bob(),
            "obj_inbox_mark",
            json!({"ids": [note], "snooze_until": "2099-01-01T00:00:00Z"}),
        )
        .await,
        "invalid_params"
    );
    assert_eq!(
        w.ok(
            &bob(),
            "obj_inbox_mark",
            json!({"all": true, "snooze_until": "2099-01-01T00:00:00Z"}),
        )
        .await["updated"],
        0
    );

    let titled = w
        .ok(
            &h,
            "obj_create",
            json!({"space": "scp", "kind": "issue", "title": "zzz needle"}),
        )
        .await;
    let bodied = w
        .ok(
            &h,
            "obj_create",
            json!({"space": "scp", "kind": "issue", "title": "aaa", "body": "needle"}),
        )
        .await;
    let view = w
        .ok(
            &h,
            "obj_put",
            json!({"type": "view", "space": "scp", "name": "by title", "sort": [{"field": "title", "dir": "asc"}]}),
        )
        .await;
    let ids = |r: serde_json::Value| -> Vec<serde_json::Value> {
        r["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|i| i["id"].clone())
            .collect()
    };
    assert_eq!(
        ids(w
            .ok(&h, "obj_items", json!({"space": "scp", "q": "needle"}))
            .await),
        vec![titled["id"].clone(), bodied["id"].clone()]
    );
    assert_eq!(
        ids(w
            .ok(
                &h,
                "obj_items",
                json!({"space": "scp", "q": "needle", "view": view["id"]}),
            )
            .await),
        vec![bodied["id"].clone(), titled["id"].clone()]
    );

    let p = w
        .ok(
            &h,
            "obj_create",
            json!({"space": "scp", "kind": "project", "title": "p"}),
        )
        .await;
    for state in ["done", "todo", "todo"] {
        w.ok(
            &h,
            "obj_create",
            json!({"parent": p["id"], "kind": "issue", "title": "i", "state": state}),
        )
        .await;
    }
    assert_eq!(
        w.ok(&h, "obj_get", json!({"item": p["id"]})).await["rollup"]["progress"],
        json!(1.0 / 3.0)
    );

    let label = w
        .ok(
            &h,
            "obj_put",
            json!({"type": "label", "space": "scp", "name": "bug"}),
        )
        .await;
    assert_eq!(label["created_by"], "ep_human");
    assert!(label["created_at"].is_string() && label["updated_at"].is_string());
    assert_eq!(label["archived_at"], serde_json::Value::Null);
    let cycle = w
        .ok(
            &h,
            "obj_put",
            json!({"type": "cycle", "space": "scp", "starts_on": "2026-12-07", "ends_on": "2026-12-13"}),
        )
        .await;
    assert_eq!(cycle["created_by"], "ep_human");
    assert_eq!(cycle["archived_at"], serde_json::Value::Null);
    let dates: Vec<&str> = cycle["rollup"]["history"]
        .as_array()
        .unwrap()
        .iter()
        .map(|d| d["date"].as_str().unwrap())
        .collect();
    assert_eq!(dates, ["2026-12-07", "2026-12-08", "2026-12-09"]);

    let shared = w
        .ok(
            &h,
            "obj_put",
            json!({"type": "view", "space": "scp", "name": "team", "shared": true}),
        )
        .await;
    w.ok(&h, "obj_rm", json!({"type": "view", "id": shared["id"]}))
        .await;
    let summaries: Vec<String> =
        w.ok(&bob(), "obj_events", json!({"space": "scp"})).await["events"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| e["summary"].as_str().unwrap().to_owned())
            .collect();
    assert!(
        summaries.contains(&"shared view team".to_owned()),
        "{summaries:?}"
    );
    assert!(summaries.contains(&"archived view team".to_owned()));
    assert!(!summaries.contains(&"shared view by title".to_owned()));

    let link = w
        .ok(
            &h,
            "obj_put",
            json!({"type": "link", "item": watched["id"], "url": "https://example.com/a"}),
        )
        .await;
    assert_eq!(
        w.ok(
            &h,
            "obj_put",
            json!({"type": "link", "id": link["id"], "title": "renamed"}),
        )
        .await["title"],
        "renamed"
    );
    assert_eq!(
        w.code(
            &h,
            "obj_put",
            json!({"type": "link", "id": link["id"], "url": "https://example.com/b"}),
        )
        .await,
        "invalid_params"
    );
    w.ok(
        &h,
        "obj_put",
        json!({"type": "link", "id": link["id"], "archived": true}),
    )
    .await;
    assert_eq!(
        w.ok(&h, "obj_get", json!({"item": watched["id"]})).await["links_count"],
        0
    );
    let rel = w
        .ok(
            &h,
            "obj_put",
            json!({"type": "relation", "item": titled["id"], "relation": "related", "to": bodied["id"]}),
        )
        .await;
    w.ok(
        &h,
        "obj_put",
        json!({"type": "relation", "id": rel["id"], "archived": true}),
    )
    .await;
    assert_eq!(
        w.ok(
            &h,
            "obj_records",
            json!({"type": "relation", "item": titled["id"]}),
        )
        .await["records"],
        json!([])
    );
    w.ok(&h, "obj_put", json!({"type": "relation", "id": rel["id"]}))
        .await;
    assert_eq!(
        w.ok(
            &h,
            "obj_records",
            json!({"type": "relation", "item": titled["id"]}),
        )
        .await["records"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        w.code(
            &h,
            "obj_items",
            json!({"space": "scp", "filter": format!("estimate:{}", "9".repeat(400))}),
        )
        .await,
        "invalid_params"
    );
}

#[tokio::test]
async fn a_storage_failure_inside_a_batch_names_its_op() {
    use scp_objectives::engine::Objectives;
    use std::sync::Arc;
    let base = World::new().await;
    let failing = Arc::new(Failing::new().await);
    let obj = Objectives::new(failing.clone(), Arc::new(Host(base.state.clone())), None);
    obj.migrate().await.unwrap();
    let w = World {
        obj,
        state: base.state,
    };
    let h = human();
    w.ok(
        &h,
        "obj_space_create",
        json!({"slug": "scp", "key": "SCP", "name": "SCP"}),
    )
    .await;
    let item = w
        .ok(
            &h,
            "obj_create",
            json!({"space": "scp", "kind": "issue", "title": "x"}),
        )
        .await;
    *failing.fail.lock().unwrap() = Some("UPDATE obj_items");
    let e = w
        .call(
            &h,
            "obj_batch",
            json!({"ops": [
                {"method": "obj_put", "params": {"type": "label", "space": "scp", "name": "l"}},
                {"method": "obj_update", "params": {"item": item["id"], "set": {"title": "y"}}},
            ]}),
        )
        .await
        .unwrap_err();
    *failing.fail.lock().unwrap() = None;
    assert_eq!(e.code, scp_core::protocol::ErrorCode::Unavailable);
    assert_eq!(e.message, "op 1: the objectives store failed");
    assert_eq!(e.detail.as_ref().unwrap()["op"], json!(1));
    let labels = w
        .ok(&h, "obj_records", json!({"type": "label", "space": "scp"}))
        .await;
    assert_eq!(labels["records"], json!([]));
}

/// A store that fails the next statement with a given prefix once, and moves the host clock a day on after each of its
/// first `days` checked-day writes, so the next read finds the day's upkeep due again.
struct Upkept {
    inner: std::sync::Arc<dyn scp_objectives::engine::ObjSql>,
    state: std::sync::Arc<std::sync::Mutex<State>>,
    fail: std::sync::Mutex<Option<&'static str>>,
    days: std::sync::Mutex<u32>,
}

#[async_trait::async_trait]
impl scp_objectives::engine::ObjSql for Upkept {
    fn dialect(&self) -> Dialect {
        self.inner.dialect()
    }

    async fn all(
        &self,
        query: &str,
        params: &[scp_objectives::engine::SqlValue],
    ) -> Result<Vec<scp_objectives::engine::Row>, scp_core::protocol::RelayError> {
        if self
            .fail
            .lock()
            .unwrap()
            .take_if(|prefix| query.starts_with(*prefix))
            .is_some()
        {
            return Err(scp_core::protocol::RelayError::new(
                scp_core::protocol::ErrorCode::Unavailable,
                "disk gone",
            ));
        }
        let out = self.inner.all(query, params).await;
        if query.starts_with("UPDATE obj_spaces SET checked_on") {
            let mut days = self.days.lock().unwrap();
            if *days > 0 {
                *days -= 1;
                self.state.lock().unwrap().now += 86_400_000;
            }
        }
        out
    }

    async fn transaction<'a>(
        &'a self,
        work: scp_objectives::engine::sql::TxWork<'a>,
    ) -> Result<serde_json::Value, scp_core::protocol::RelayError> {
        self.inner.transaction(work).await
    }

    async fn read<'a>(
        &'a self,
        work: scp_objectives::engine::sql::TxWork<'a>,
    ) -> Result<serde_json::Value, scp_core::protocol::RelayError> {
        self.inner.read(work).await
    }

    fn snapshots(&self) -> bool {
        self.inner.snapshots()
    }

    fn in_transaction(&self) -> Option<bool> {
        self.inner.in_transaction()
    }
}

async fn upkept() -> (World, std::sync::Arc<Upkept>, serde_json::Value) {
    use scp_objectives::engine::Objectives;
    use std::sync::Arc;
    let base = World::new().await;
    let store = Arc::new(Upkept {
        inner: store().await,
        state: base.state.clone(),
        fail: Default::default(),
        days: Default::default(),
    });
    let obj = Objectives::new(store.clone(), Arc::new(Host(base.state.clone())), None);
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
    let item = w
        .ok(
            &human(),
            "obj_create",
            json!({"space": "scp", "kind": "issue", "title": "x"}),
        )
        .await;
    (w, store, item)
}

async fn checked_on(w: &World) -> String {
    w.obj
        .sql()
        .all("SELECT checked_on FROM obj_spaces WHERE slug = 'scp'", &[])
        .await
        .unwrap()[0]
        .str("checked_on")
        .unwrap()
}

#[tokio::test]
async fn a_read_that_finds_the_upkeep_due_and_fails_answers_its_first_failure() {
    let (w, store, item) = upkept().await;
    w.advance(86_400_000);
    *store.fail.lock().unwrap() = Some("SELECT type, src, dst FROM obj_relations");
    assert_eq!(
        w.code(&human(), "obj_context", json!({"item": item["id"]}))
            .await,
        "unavailable"
    );
    assert_eq!(checked_on(&w).await, "2026-12-10");
    assert_eq!(
        w.code(&human(), "obj_context", json!({"item": item["id"]}))
            .await,
        "ok"
    );
}

#[tokio::test]
async fn a_read_whose_upkeep_keeps_coming_due_returns_with_no_upkeep_pending() {
    let (w, store, item) = upkept().await;
    w.advance(86_400_000);
    *store.days.lock().unwrap() = 3;
    w.ok(&human(), "obj_context", json!({"item": item["id"]}))
        .await;
    assert_eq!(checked_on(&w).await, "2026-12-13");
}

/// A store that records each statement and whether it ran inside one of the store's transactions.
struct Recorded {
    inner: std::sync::Arc<dyn scp_objectives::engine::ObjSql>,
    log: std::sync::Mutex<Vec<(String, Option<bool>)>>,
}

#[async_trait::async_trait]
impl scp_objectives::engine::ObjSql for Recorded {
    fn dialect(&self) -> Dialect {
        self.inner.dialect()
    }

    async fn all(
        &self,
        query: &str,
        params: &[scp_objectives::engine::SqlValue],
    ) -> Result<Vec<scp_objectives::engine::Row>, scp_core::protocol::RelayError> {
        self.log
            .lock()
            .unwrap()
            .push((query.to_owned(), self.inner.in_transaction()));
        self.inner.all(query, params).await
    }

    async fn transaction<'a>(
        &'a self,
        work: scp_objectives::engine::sql::TxWork<'a>,
    ) -> Result<serde_json::Value, scp_core::protocol::RelayError> {
        self.inner.transaction(work).await
    }

    fn in_transaction(&self) -> Option<bool> {
        self.inner.in_transaction()
    }
}

#[tokio::test]
async fn migrations_run_in_one_writer_transaction_and_postgres_builds_the_due_order_index_concurrently_after_it()
 {
    let recorded = Recorded {
        inner: store().await,
        log: Default::default(),
    };
    schema::migrate(&recorded).await.unwrap();
    let log = recorded.log.into_inner().unwrap();
    match recorded.inner.dialect() {
        Dialect::Sqlite => {
            assert!(log.iter().all(|(_, tx)| *tx == Some(true)), "{log:#?}");
        }
        Dialect::Postgres => {
            let split = log
                .iter()
                .position(|(_, tx)| *tx != Some(true))
                .expect("a statement after the transaction");
            let (inside, after) = log.split_at(split);
            assert!(
                inside
                    .iter()
                    .all(|(q, _)| !q.contains("obj_items_due_order")),
                "{log:#?}"
            );
            assert!(after.iter().all(|(_, tx)| *tx == Some(false)), "{log:#?}");
            assert_eq!(
                after
                    .iter()
                    .filter(|(q, _)| q.starts_with(
                        "CREATE INDEX CONCURRENTLY IF NOT EXISTS obj_items_due_order "
                    ))
                    .count(),
                1,
                "{log:#?}"
            );
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn postgres_stores_migrating_at_once_all_succeed_with_one_valid_due_order_index() {
    use scp_objectives::store::PostgresObjStore;
    for _ in 0..8 {
        let Some(pool) = pg_pool_sized(8).await else {
            return;
        };
        let stores: Vec<PostgresObjStore> = (0..4)
            .map(|_| PostgresObjStore::from_pool(pool.clone()))
            .collect();
        let (a, b, c, d) = tokio::join!(
            schema::migrate(&stores[0]),
            schema::migrate(&stores[1]),
            schema::migrate(&stores[2]),
            schema::migrate(&stores[3]),
        );
        for out in [a, b, c, d] {
            if let Err(e) = out {
                panic!(
                    "a concurrent migration failed: {} {}",
                    e.code.as_str(),
                    e.message
                );
            }
        }
        let sql = &stores[0];
        let tables = scp_objectives::engine::ObjSql::all(
            sql,
            "SELECT COUNT(*) AS n FROM information_schema.tables WHERE table_schema = current_schema() AND table_name LIKE 'obj_%'",
            &[],
        )
        .await
        .unwrap()[0]
            .int("n")
            .unwrap();
        let expected = schema::OBJ_SCHEMA
            .iter()
            .filter(|s| s.starts_with("CREATE TABLE"))
            .count() as i64;
        assert_eq!(tables, expected);
        let index = scp_objectives::engine::ObjSql::all(
            sql,
            "SELECT COUNT(*) AS n FROM pg_index x JOIN pg_class c ON c.oid = x.indexrelid JOIN pg_namespace n ON n.oid = c.relnamespace WHERE n.nspname = current_schema() AND c.relname = 'obj_items_due_order' AND x.indisvalid",
            &[],
        )
        .await
        .unwrap()[0]
            .int("n")
            .unwrap();
        assert_eq!(index, 1);
    }
}

#[tokio::test]
async fn a_postgres_migration_rebuilds_a_due_order_index_a_failed_build_left_invalid() {
    use scp_objectives::store::PostgresObjStore;
    let Some(pool) = pg_pool_sized(2).await else {
        return;
    };
    let store = PostgresObjStore::from_pool(pool.clone());
    schema::migrate(&store).await.unwrap();
    let valid = "SELECT COUNT(*) AS n FROM pg_index x JOIN pg_class c ON c.oid = x.indexrelid JOIN pg_namespace n ON n.oid = c.relnamespace WHERE n.nspname = current_schema() AND c.relname = 'obj_items_due_order' AND x.indisvalid";
    let invalidated = sqlx::query(
        "UPDATE pg_index SET indisvalid = false WHERE indexrelid = 'obj_items_due_order'::regclass",
    )
    .execute(&pool)
    .await;
    if invalidated.is_err() {
        return;
    }
    let count = |rows: Vec<scp_objectives::engine::Row>| rows[0].int("n").unwrap();
    assert_eq!(
        count(
            scp_objectives::engine::ObjSql::all(&store, valid, &[])
                .await
                .unwrap()
        ),
        0
    );
    schema::migrate(&store).await.unwrap();
    assert_eq!(
        count(
            scp_objectives::engine::ObjSql::all(&store, valid, &[])
                .await
                .unwrap()
        ),
        1
    );
}
