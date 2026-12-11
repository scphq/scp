#![cfg(feature = "engine")]
mod support;

use scp_objectives::engine::{ObjSql, Objectives, SqlValue};
use scp_objectives::types::{ObjCaller, ObjCallerKind};
use serde_json::{Value, json};
use std::sync::Arc;
use support::*;

fn bob() -> ObjCaller {
    ObjCaller {
        principal: "ep_bob".into(),
        kind: ObjCallerKind::Human,
        steward: false,
        read_only: false,
    }
}

async fn member(w: &World, space: &str, principal: &str, role: &str) {
    w.ok(
        &human(),
        "obj_space_member",
        json!({"space": space, "principal": principal, "role": role}),
    )
    .await;
}

async fn remove(w: &World, space: &str, principal: &str) {
    w.ok(
        &human(),
        "obj_space_member",
        json!({"space": space, "principal": principal, "remove": true}),
    )
    .await;
}

async fn private_space(w: &World) {
    w.ok(
        &human(),
        "obj_space_create",
        json!({"slug": "priv", "key": "PRV", "name": "P", "access": "private"}),
    )
    .await;
}

#[tokio::test]
async fn a_replay_refuses_once_any_space_its_result_names_is_out_of_scope() {
    let (w, _) = World::seeded().await;
    let h = human();
    private_space(&w).await;
    member(&w, "scp", "ep_bob", "member").await;
    member(&w, "priv", "ep_bob", "member").await;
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
            json!({"space": "scp", "kind": "project", "title": "p", "initiatives": [ini["id"]]}),
        )
        .await;
    let noop = json!({"item": p["id"], "set": {}, "client_id": "k-noop"});
    let first = w.ok(&bob(), "obj_update", noop.clone()).await;
    assert_eq!(first["initiatives"], json!([ini["id"]]));
    remove(&w, "priv", "ep_bob").await;
    assert_eq!(w.code(&bob(), "obj_update", noop).await, "not_found");

    let legacy = json!({"space": "scp", "kind": "issue", "title": "x", "client_id": "k-legacy"});
    w.ok(&bob(), "obj_create", legacy.clone()).await;
    w.obj
        .sql()
        .all(
            "UPDATE obj_idem SET spaces = '[]' WHERE client_id = 'k-legacy'",
            &[],
        )
        .await
        .unwrap();
    assert_eq!(w.code(&bob(), "obj_create", legacy).await, "not_found");
}

#[tokio::test]
async fn put_by_id_answers_a_hidden_record_like_a_missing_one() {
    let (w, _) = World::seeded().await;
    let h = human();
    private_space(&w).await;
    member(&w, "scp", "ep_bob", "member").await;
    let a = w
        .ok(
            &h,
            "obj_create",
            json!({"space": "scp", "kind": "issue", "title": "a"}),
        )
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
    let id = rel["id"].as_str().unwrap();
    match w
        .call(&bob(), "obj_put", json!({"type": "relation", "id": id}))
        .await
    {
        Err(e) => assert_eq!(e.message, format!("no relation {id}")),
        Ok(v) => panic!("{v}"),
    }
    let link = w
        .ok(
            &h,
            "obj_put",
            json!({"type": "link", "item": b["id"], "url": "https://example.com/p"}),
        )
        .await;
    let lid = link["id"].as_str().unwrap();
    match w
        .call(
            &bob(),
            "obj_put",
            json!({"type": "link", "id": lid, "url": "https://example.com/other"}),
        )
        .await
    {
        Err(e) => assert_eq!(e.message, format!("no link {lid}")),
        Ok(v) => panic!("{v}"),
    }
}

#[tokio::test]
async fn unsharing_a_view_announces_the_name_it_was_shared_under_and_a_label_brought_back_keeps_a_flat_hierarchy()
 {
    let (w, _) = World::seeded().await;
    let h = human();
    let view = w
        .ok(
            &h,
            "obj_put",
            json!({"type": "view", "space": "scp", "name": "team", "shared": true}),
        )
        .await;
    w.ok(
        &h,
        "obj_put",
        json!({"type": "view", "id": view["id"], "name": "my secret plan", "shared": false}),
    )
    .await;
    let events = w.ok(&h, "obj_events", json!({"space": "scp"})).await;
    let text = events.to_string();
    assert!(text.contains("stopped sharing view team"), "{text}");
    assert!(!text.contains("my secret plan"));

    let put = |p: Value| w.call(&h, "obj_put", p);
    let g1 = put(json!({"type": "label", "space": "scp", "name": "g1"}))
        .await
        .unwrap();
    let g2 = put(json!({"type": "label", "space": "scp", "name": "g2"}))
        .await
        .unwrap();
    let child = put(json!({"type": "label", "space": "scp", "name": "c", "parent": g1["id"]}))
        .await
        .unwrap();
    w.ok(&h, "obj_rm", json!({"type": "label", "id": child["id"]}))
        .await;
    put(json!({"type": "label", "id": g1["id"], "parent": g2["id"]}))
        .await
        .unwrap();
    assert_eq!(
        w.code(
            &h,
            "obj_put",
            json!({"type": "label", "id": child["id"], "archived": false}),
        )
        .await,
        "invalid_params"
    );
}

#[tokio::test]
async fn cursors_hold_only_what_the_engine_writes_and_recent_events_need_the_target() {
    use scp_objectives::engine::ObjTarget;
    use scp_objectives::engine::query::encode_cursor;
    let (w, _) = World::seeded().await;
    let h = human();
    let bad = encode_cursor(&[json!("a\u{0}b"), json!("obj_x")]);
    assert_eq!(
        w.code(
            &h,
            "obj_items",
            json!({"space": "scp", "sort": [{"field": "title"}], "cursor": bad}),
        )
        .await,
        "invalid_params"
    );
    let flag = encode_cursor(&[json!(true), json!(1), json!("ntf_x")]);
    assert_eq!(
        w.code(&h, "obj_inbox", json!({"cursor": flag})).await,
        "invalid_params"
    );
    private_space(&w).await;
    let space = w.ok(&h, "obj_spaces", json!({"space": "priv"})).await["spaces"][0]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(
        w.obj
            .recent_events(&bob(), &ObjTarget::Space(space), 5)
            .await
            .unwrap_err()
            .code
            .as_str(),
        "not_found"
    );
}

#[tokio::test]
async fn a_self_demotion_answers_with_the_new_role_and_an_unchanged_slug_is_free() {
    let (w, _) = World::seeded().await;
    let h = human();
    member(&w, "scp", "ep_bob", "admin").await;
    let view = w
        .ok(
            &bob(),
            "obj_space_member",
            json!({"space": "scp", "principal": "ep_bob", "role": "member"}),
        )
        .await;
    assert_eq!(view["role"], "member");
    assert!(view.get("members").is_none());
    let p = w
        .ok(
            &h,
            "obj_create",
            json!({"space": "scp", "kind": "project", "title": "Core", "slug": "core"}),
        )
        .await;
    assert_eq!(
        w.ok(
            &h,
            "obj_update",
            json!({"item": p["id"], "set": {"slug": "core"}}),
        )
        .await["slug"],
        "core"
    );
}

#[tokio::test]
async fn an_inbox_page_holds_visible_notifications_and_hides_a_snoozed_archived_one() {
    let (w, _) = World::seeded().await;
    let h = human();
    private_space(&w).await;
    member(&w, "scp", "ep_bob", "member").await;
    member(&w, "priv", "ep_bob", "member").await;
    let seen = w
        .ok(
            &h,
            "obj_create",
            json!({"space": "scp", "kind": "issue", "title": "seen"}),
        )
        .await;
    let hidden = w
        .ok(
            &h,
            "obj_create",
            json!({"space": "priv", "kind": "issue", "title": "hidden"}),
        )
        .await;
    for item in [&seen, &hidden] {
        w.ok(&bob(), "obj_subscribe", json!({"item": item["id"]}))
            .await;
    }
    w.ok(
        &h,
        "obj_update",
        json!({"item": seen["id"], "set": {"title": "seen 2"}}),
    )
    .await;
    w.advance(1);
    w.ok(
        &h,
        "obj_update",
        json!({"item": hidden["id"], "set": {"title": "hidden 2"}}),
    )
    .await;
    remove(&w, "priv", "ep_bob").await;
    let page = w.ok(&bob(), "obj_inbox", json!({"limit": 1})).await;
    assert_eq!(page["notifications"].as_array().unwrap().len(), 1, "{page}");
    let note = page["notifications"][0]["id"].clone();
    w.ok(
        &bob(),
        "obj_inbox_mark",
        json!({"ids": [note], "snooze_until": "2099-01-01T00:00:00Z"}),
    )
    .await;
    w.ok(
        &bob(),
        "obj_inbox_mark",
        json!({"ids": [note], "archived": true}),
    )
    .await;
    let archived = w.ok(&bob(), "obj_inbox", json!({"archived": true})).await;
    assert_eq!(archived["notifications"], json!([]));
}

#[tokio::test]
async fn a_cancelled_savepoint_never_commits_what_its_work_wrote() {
    let store = store().await;
    store
        .all("CREATE TABLE t_sp (n INTEGER NOT NULL)", &[])
        .await
        .unwrap();
    let s = store.clone();
    store
        .transaction(Box::pin(async move {
            let inner = s.clone();
            let nested = s.transaction(Box::pin(async move {
                inner
                    .all("INSERT INTO t_sp (n) VALUES (?)", &[SqlValue::Int(1)])
                    .await?;
                std::future::pending::<()>().await;
                Ok(Value::Null)
            }));
            assert!(
                tokio::time::timeout(std::time::Duration::from_millis(50), nested)
                    .await
                    .is_err()
            );
            s.all("INSERT INTO t_sp (n) VALUES (?)", &[SqlValue::Int(2)])
                .await?;
            Ok(Value::Null)
        }))
        .await
        .unwrap();
    let rows = store
        .all("SELECT n FROM t_sp ORDER BY n", &[])
        .await
        .unwrap();
    let ns: Vec<i64> = rows.iter().map(|r| r.int("n").unwrap()).collect();
    assert_eq!(ns, [2]);
}

#[tokio::test]
async fn a_retirement_outside_a_transaction_is_still_all_or_nothing() {
    let (w, _) = World::seeded().await;
    let h = human();
    w.agent("ep_old");
    member(&w, "scp", "ep_old", "member").await;
    for title in ["a", "b"] {
        w.ok(
            &h,
            "obj_create",
            json!({"space": "scp", "kind": "issue", "title": title, "agent": "ep_old"}),
        )
        .await;
    }
    let before: Vec<String> = w.ok(&h, "obj_items", json!({"space": "scp"})).await["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["agent"].to_string())
        .collect();
    if w.obj.sql().dialect() == scp_objectives::engine::Dialect::Sqlite {
        w.obj
            .sql()
            .all(
                "CREATE TRIGGER fail_event AFTER INSERT ON obj_events WHEN (SELECT COUNT(*) FROM obj_events WHERE type = 'assigned' AND summary LIKE 'handed back%') >= 2 BEGIN SELECT RAISE(ABORT, 'disk gone'); END",
                &[],
            )
            .await
            .unwrap();
        assert!(w.obj.release_in_tx("ep_old", None).await.is_err());
        let after: Vec<String> = w.ok(&h, "obj_items", json!({"space": "scp"})).await["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|i| i["agent"].to_string())
            .collect();
        assert_eq!(after, before);
    }
}

#[tokio::test]
async fn a_host_callback_may_call_the_engine_while_frames_are_published() {
    let base = World::new().await;
    let obj = Arc::new(Objectives::new(
        store().await,
        Arc::new(Host(base.state.clone())),
        None,
    ));
    obj.migrate().await.unwrap();
    base.state.lock().unwrap().reenter = Some(Arc::downgrade(&obj));
    let made = tokio::time::timeout(std::time::Duration::from_secs(10), async {
        obj.call(
            &human(),
            "obj_space_create",
            json!({"slug": "scp", "key": "SCP", "name": "SCP"}),
        )
        .await
        .unwrap();
        obj.call(
            &human(),
            "obj_create",
            json!({"space": "scp", "kind": "issue", "title": "x"}),
        )
        .await
    })
    .await
    .expect("a callback into the engine deadlocked the publisher");
    assert!(made.is_ok());
    assert!(!base.state.lock().unwrap().emitted.is_empty());
}

#[tokio::test]
async fn a_read_on_a_one_connection_pool_still_runs_its_daily_upkeep() {
    use scp_objectives::store::PostgresObjStore;
    let Some(pool) = pg_pool_sized(1).await else {
        return;
    };
    let base = World::new().await;
    let obj = Objectives::new(
        Arc::new(PostgresObjStore::from_pool(pool)),
        Arc::new(Host(base.state.clone())),
        None,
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
        json!({"slug": "scp", "key": "SCP", "name": "SCP", "cycles": {"weeks": 1, "starts_on": "2026-12-07"}}),
    )
    .await;
    w.advance(7 * 86_400_000);
    let spaces = tokio::time::timeout(
        std::time::Duration::from_secs(20),
        w.call(&h, "obj_spaces", json!({"space": "scp"})),
    )
    .await
    .expect("the read waited for a second connection")
    .unwrap();
    assert!(spaces["spaces"][0]["current_cycle"].is_object());
}

#[tokio::test]
async fn sqlite_reads_see_one_snapshot_when_two_engines_share_the_file() {
    use scp_objectives::store::SqliteObjStore;
    let dir = std::env::temp_dir().join(format!(
        "objsnap-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("obj.db");
    let path = path.to_str().unwrap();
    let one = Arc::new(SqliteObjStore::open(path).await.unwrap());
    let two = SqliteObjStore::open(path).await.unwrap();
    one.all("CREATE TABLE t_snap (n INTEGER)", &[])
        .await
        .unwrap();
    one.all("INSERT INTO t_snap (n) VALUES (1)", &[])
        .await
        .unwrap();
    let reader = one.clone();
    let seen = one
        .read(Box::pin(async move {
            let first = reader.all("SELECT COUNT(*) AS c FROM t_snap", &[]).await?;
            two.all("INSERT INTO t_snap (n) VALUES (2)", &[]).await?;
            let second = reader.all("SELECT COUNT(*) AS c FROM t_snap", &[]).await?;
            Ok(json!([first[0].int("c")?, second[0].int("c")?]))
        }))
        .await
        .unwrap();
    assert_eq!(seen, json!([1, 1]));
    assert!(one.snapshots());
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn a_message_the_host_cannot_enlist_fails_the_change_it_belongs_to() {
    let (w, _) = World::seeded().await;
    let h = human();
    w.agent("ep_a");
    member(&w, "scp", "ep_a", "member").await;
    let i = w
        .ok(
            &h,
            "obj_create",
            json!({"space": "scp", "kind": "issue", "title": "x", "agent": "ep_a"}),
        )
        .await;
    async fn events(w: &World, id: &Value) -> usize {
        w.ok(&human(), "obj_events", json!({"space": "scp", "item": id}))
            .await["events"]
            .as_array()
            .unwrap()
            .len()
    }
    let before = events(&w, &i["id"]).await;
    w.state.lock().unwrap().deliver_fails = true;
    assert_eq!(
        w.code(
            &h,
            "obj_put",
            json!({"type": "comment", "item": i["id"], "body": "hello"}),
        )
        .await,
        "unavailable"
    );
    w.state.lock().unwrap().deliver_fails = false;
    assert_eq!(events(&w, &i["id"]).await, before);
    let comments = w
        .ok(
            &h,
            "obj_records",
            json!({"type": "comment", "item": i["id"]}),
        )
        .await;
    assert_eq!(comments["records"], json!([]));
}

#[tokio::test]
async fn a_callback_cancelled_mid_emit_is_published_again_and_in_order() {
    let (w, _) = World::seeded().await;
    let h = human();
    w.state.lock().unwrap().emitted.clear();
    w.state.lock().unwrap().stall_emit = true;
    let mut first = Box::pin(w.call(
        &h,
        "obj_create",
        json!({"space": "scp", "kind": "issue", "title": "first"}),
    ));
    tokio::select! {
        out = &mut first => panic!("the stalled call returned: {out:?}"),
        () = async {
            while w.state.lock().unwrap().stall_emit {
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
        } => {}
    }
    drop(first);
    w.ok(
        &h,
        "obj_create",
        json!({"space": "scp", "kind": "issue", "title": "second"}),
    )
    .await;
    let seqs: Vec<i64> = w
        .state
        .lock()
        .unwrap()
        .emitted
        .iter()
        .map(|e| e.seq)
        .collect();
    assert!(seqs.len() >= 2, "{seqs:?}");
    assert!(seqs.windows(2).all(|p| p[0] < p[1]), "{seqs:?}");
    let items: std::collections::HashSet<Option<String>> = w
        .state
        .lock()
        .unwrap()
        .emitted
        .iter()
        .map(|e| e.item.clone())
        .collect();
    assert_eq!(items.len(), 2, "{items:?}");
}

#[tokio::test]
async fn a_replayed_batch_keeps_a_space_roster_from_a_caller_no_longer_admin() {
    let (w, _) = World::seeded().await;
    member(&w, "scp", "ep_bob", "admin").await;
    let call = json!({
        "ops": [{"method": "obj_space_update", "params": {"space": "scp", "set": {"description": "d"}}}],
        "client_id": "k-batch",
    });
    let first = w.ok(&bob(), "obj_batch", call.clone()).await;
    assert!(first["results"][0].get("members").is_some(), "{first}");
    member(&w, "scp", "ep_bob", "member").await;
    let again = w.ok(&bob(), "obj_batch", call).await;
    assert!(again["results"][0].get("members").is_none(), "{again}");
}

#[tokio::test]
async fn a_replay_of_an_unshared_view_needs_the_view_still_readable() {
    let (w, _) = World::seeded().await;
    let h = human();
    member(&w, "scp", "ep_bob", "admin").await;
    let view = w
        .ok(
            &h,
            "obj_put",
            json!({"type": "view", "space": "scp", "name": "team", "shared": true}),
        )
        .await;
    let unshare =
        json!({"type": "view", "id": view["id"], "shared": false, "client_id": "k-unshare"});
    w.ok(&bob(), "obj_put", unshare.clone()).await;
    assert_eq!(w.code(&bob(), "obj_put", unshare).await, "not_found");
}

#[tokio::test]
async fn sharing_and_archiving_a_private_view_at_once_never_publishes_its_private_name() {
    let (w, _) = World::seeded().await;
    let h = human();
    let view = w
        .ok(
            &h,
            "obj_put",
            json!({"type": "view", "space": "scp", "name": "my secret plan"}),
        )
        .await;
    w.ok(
        &h,
        "obj_put",
        json!({"type": "view", "id": view["id"], "name": "roadmap", "shared": true, "archived": true}),
    )
    .await;
    let text = w
        .ok(&h, "obj_events", json!({"space": "scp"}))
        .await
        .to_string();
    assert!(!text.contains("my secret plan"), "{text}");
    assert!(text.contains("archived view roadmap"), "{text}");
}

#[tokio::test]
async fn only_a_stored_true_shares_a_view_on_every_path() {
    let (w, _) = World::seeded().await;
    let h = human();
    member(&w, "scp", "ep_bob", "member").await;
    for (name, flag) in [("text", "\"true\""), ("one", "1"), ("word", "\"false\"")] {
        let view = w
            .ok(
                &h,
                "obj_put",
                json!({"type": "view", "space": "scp", "name": name}),
            )
            .await;
        let id = view["id"].as_str().unwrap().to_owned();
        w.obj
            .sql()
            .all(
                &format!(
                    "UPDATE obj_records SET data = '{{\"owner\":\"ep_human\",\"name\":\"{name}\",\"shared\":{flag}}}' WHERE id = ?"
                ),
                &[SqlValue::from(id.as_str())],
            )
            .await
            .unwrap();
        assert_eq!(
            w.code(
                &bob(),
                "obj_put",
                json!({"type": "view", "id": id, "name": "x"}),
            )
            .await,
            "not_found",
            "{name}"
        );
    }
    let listed = w
        .ok(
            &bob(),
            "obj_records",
            json!({"type": "view", "space": "scp"}),
        )
        .await;
    assert_eq!(listed["records"], json!([]));
}

#[tokio::test]
async fn text_that_looks_like_an_id_is_no_dependency_of_a_replay() {
    let (w, _) = World::seeded().await;
    let h = human();
    private_space(&w).await;
    member(&w, "scp", "ep_bob", "member").await;
    member(&w, "priv", "ep_bob", "member").await;
    let hidden = w
        .ok(
            &h,
            "obj_create",
            json!({"space": "priv", "kind": "issue", "title": "p"}),
        )
        .await;
    let i = w
        .ok(
            &h,
            "obj_create",
            json!({"space": "scp", "kind": "issue", "title": "a"}),
        )
        .await;
    let comment =
        json!({"type": "comment", "item": i["id"], "body": hidden["id"], "client_id": "k-text"});
    w.ok(&bob(), "obj_put", comment.clone()).await;
    remove(&w, "priv", "ep_bob").await;
    w.ok(&bob(), "obj_put", comment).await;
}

#[tokio::test]
async fn host_transaction_methods_refuse_a_store_that_cannot_tell_a_transaction_is_open() {
    struct Blind(Arc<dyn ObjSql>);
    #[async_trait::async_trait]
    impl ObjSql for Blind {
        fn dialect(&self) -> scp_objectives::engine::Dialect {
            self.0.dialect()
        }
        async fn all(
            &self,
            query: &str,
            params: &[SqlValue],
        ) -> Result<Vec<scp_objectives::engine::Row>, scp_core::protocol::RelayError> {
            self.0.all(query, params).await
        }
        async fn transaction<'a>(
            &'a self,
            work: scp_objectives::engine::sql::TxWork<'a>,
        ) -> Result<Value, scp_core::protocol::RelayError> {
            self.0.transaction(work).await
        }
    }
    let base = World::new().await;
    let obj = Objectives::new(
        Arc::new(Blind(store().await)),
        Arc::new(Host(base.state.clone())),
        None,
    );
    obj.migrate().await.unwrap();
    let e = obj.release_in_tx("ep_x", None).await.unwrap_err();
    assert_eq!(e.code, scp_core::protocol::ErrorCode::InvalidParams);
    let e = obj
        .map_objective(&human(), "ep_x", &serde_json::Map::new(), "w", None)
        .await
        .unwrap_err();
    assert_eq!(e.code, scp_core::protocol::ErrorCode::InvalidParams);
}

#[tokio::test]
async fn validation_reports_the_first_field_in_javascript_property_order() {
    let (w, _) = World::seeded().await;
    let h = human();
    let i = w
        .ok(
            &h,
            "obj_create",
            json!({"space": "scp", "kind": "issue", "title": "a"}),
        )
        .await;
    let params: Value = serde_json::from_str(&format!(
        r#"{{"item": "{}", "set": {{"2": 0, "1": 0}}}}"#,
        i["id"].as_str().unwrap()
    ))
    .unwrap();
    let e = w.call(&h, "obj_update", params).await.unwrap_err();
    assert_eq!(e.message, "cannot set 1");
}

#[tokio::test]
async fn a_comment_deleted_at_the_epoch_stays_deleted() {
    let (w, _) = World::seeded().await;
    let h = human();
    let i = w
        .ok(
            &h,
            "obj_create",
            json!({"space": "scp", "kind": "issue", "title": "a"}),
        )
        .await;
    let c = w
        .ok(
            &h,
            "obj_put",
            json!({"type": "comment", "item": i["id"], "body": "secret"}),
        )
        .await;
    w.state.lock().unwrap().now = 0;
    w.ok(&h, "obj_rm", json!({"type": "comment", "id": c["id"]}))
        .await;
    async fn events(w: &World, id: &Value) -> usize {
        w.ok(&human(), "obj_events", json!({"space": "scp", "item": id}))
            .await["events"]
            .as_array()
            .unwrap()
            .len()
    }
    let before = events(&w, &i["id"]).await;
    w.ok(&h, "obj_rm", json!({"type": "comment", "id": c["id"]}))
        .await;
    assert_eq!(events(&w, &i["id"]).await, before);
    let listed = w
        .ok(
            &h,
            "obj_records",
            json!({"type": "comment", "item": i["id"]}),
        )
        .await;
    assert!(!listed.to_string().contains("secret"), "{listed}");
    assert_eq!(
        w.code(
            &h,
            "obj_put",
            json!({"type": "comment", "id": c["id"], "body": "again"}),
        )
        .await,
        "invalid_params"
    );
}

#[tokio::test]
async fn a_saved_views_owner_matches_only_as_text() {
    let (w, _) = World::seeded().await;
    let h = human();
    let numeric = ObjCaller {
        principal: "42".into(),
        kind: ObjCallerKind::Human,
        steward: false,
        read_only: false,
    };
    let view = w
        .ok(&h, "obj_put", json!({"type": "view", "name": "n"}))
        .await;
    w.obj
        .sql()
        .all(
            "UPDATE obj_records SET data = '{\"owner\":42,\"name\":\"n\"}' WHERE id = ?",
            &[SqlValue::from(view["id"].as_str().unwrap())],
        )
        .await
        .unwrap();
    let mine = w.ok(&numeric, "obj_records", json!({"type": "view"})).await;
    assert_eq!(mine["records"], json!([]));
}

#[tokio::test]
async fn a_replayed_inbox_mark_depends_on_the_notifications_spaces() {
    let (w, _) = World::seeded().await;
    let h = human();
    private_space(&w).await;
    member(&w, "priv", "ep_bob", "member").await;
    let hidden = w
        .ok(
            &h,
            "obj_create",
            json!({"space": "priv", "kind": "issue", "title": "p"}),
        )
        .await;
    w.ok(&bob(), "obj_subscribe", json!({"item": hidden["id"]}))
        .await;
    w.ok(
        &h,
        "obj_update",
        json!({"item": hidden["id"], "set": {"title": "p 2"}}),
    )
    .await;
    let note = w.ok(&bob(), "obj_inbox", json!({})).await["notifications"][0]["id"].clone();
    let mark = json!({"ids": [note], "read": true, "client_id": "k-mark"});
    assert_eq!(
        w.ok(&bob(), "obj_inbox_mark", mark.clone()).await["updated"],
        json!(1)
    );
    remove(&w, "priv", "ep_bob").await;
    assert_eq!(w.code(&bob(), "obj_inbox_mark", mark).await, "not_found");
}

#[tokio::test]
async fn a_refused_emit_stays_queued_until_the_host_takes_it() {
    let (w, _) = World::seeded().await;
    let h = human();
    w.state.lock().unwrap().emitted.clear();
    w.state.lock().unwrap().emit_fails = true;
    w.ok(
        &h,
        "obj_create",
        json!({"space": "scp", "kind": "issue", "title": "first"}),
    )
    .await;
    assert!(w.state.lock().unwrap().emitted.is_empty());
    w.state.lock().unwrap().emit_fails = false;
    w.obj.flush().await;
    let summaries: Vec<String> = w
        .state
        .lock()
        .unwrap()
        .emitted
        .iter()
        .map(|e| e.event.summary.clone())
        .collect();
    assert!(!summaries.is_empty());
}

#[tokio::test]
async fn a_records_archived_is_a_boolean() {
    let (w, _) = World::seeded().await;
    let h = human();
    let label = w
        .ok(
            &h,
            "obj_put",
            json!({"type": "label", "space": "scp", "name": "l", "archived": true}),
        )
        .await;
    assert_eq!(
        w.code(
            &h,
            "obj_put",
            json!({"type": "label", "id": label["id"], "archived": "no"}),
        )
        .await,
        "invalid_params"
    );
}

#[tokio::test]
async fn every_record_put_refuses_a_non_boolean_archived_before_writing() {
    let (w, _) = World::seeded().await;
    let h = human();
    let a = w
        .ok(
            &h,
            "obj_create",
            json!({"space": "scp", "kind": "issue", "title": "a"}),
        )
        .await;
    let b = w
        .ok(
            &h,
            "obj_create",
            json!({"space": "scp", "kind": "issue", "title": "b"}),
        )
        .await;
    for put in [
        json!({"type": "link", "item": a["id"], "url": "https://example.com/doc", "archived": "true"}),
        json!({"type": "comment", "item": a["id"], "body": "hi", "archived": "true"}),
        json!({"type": "relation", "item": a["id"], "relation": "blocks", "to": b["id"], "archived": "true"}),
        json!({"type": "state", "space": "scp", "name": "Extra", "category": "started", "archived": "true"}),
    ] {
        assert_eq!(w.code(&h, "obj_put", put).await, "invalid_params");
    }
    for kind in ["link", "comment", "relation"] {
        let listed = w
            .ok(&h, "obj_records", json!({"type": kind, "item": a["id"]}))
            .await;
        assert_eq!(listed["records"].as_array().unwrap().len(), 0, "{kind}");
    }
    let space = w.ok(&h, "obj_spaces", json!({"space": "scp"})).await;
    assert!(
        !space["spaces"][0]["states"]
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s["name"] == "Extra")
    );
}

#[tokio::test]
async fn opaque_view_columns_are_no_replay_dependency_and_a_legacy_row_is_not_found_before_any_hash_check()
 {
    let (w, _) = World::seeded().await;
    let h = human();
    let put = json!({"type": "view", "space": "scp", "name": "cols", "columns": ["chat_0000000000000000000000000"], "client_id": "k-cols"});
    w.ok(&h, "obj_put", put.clone()).await;
    w.ok(&h, "obj_put", put).await;
    w.ok(
        &h,
        "obj_create",
        json!({"space": "scp", "kind": "issue", "title": "x", "client_id": "k-legacy"}),
    )
    .await;
    w.obj
        .sql()
        .all(
            "UPDATE obj_idem SET spaces = '[]' WHERE client_id = 'k-legacy'",
            &[],
        )
        .await
        .unwrap();
    assert_eq!(
        w.code(
            &h,
            "obj_create",
            json!({"space": "scp", "kind": "issue", "title": "other", "client_id": "k-legacy"}),
        )
        .await,
        "not_found"
    );
}

#[tokio::test]
async fn an_inbox_cursor_holds_a_time_a_seq_and_an_id() {
    use scp_objectives::engine::query::encode_cursor;
    let (w, _) = World::seeded().await;
    let bad = encode_cursor(&[json!("2026-01-01"), json!(1), json!("ntf_x")]);
    assert_eq!(
        w.code(&human(), "obj_inbox", json!({"cursor": bad})).await,
        "invalid_params"
    );
}

#[tokio::test]
async fn an_item_cursor_holds_a_number_for_a_number_key_and_text_for_a_text_key() {
    use scp_objectives::engine::query::encode_cursor;
    let (w, _) = World::seeded().await;
    for bad in [
        encode_cursor(&[json!("2026-01-01"), json!("obj_x")]),
        encode_cursor(&[json!(1), json!(2)]),
    ] {
        assert_eq!(
            w.code(
                &human(),
                "obj_items",
                json!({"space": "scp", "cursor": bad})
            )
            .await,
            "invalid_params"
        );
    }
}

#[tokio::test]
async fn a_unit_dropped_after_its_commit_still_publishes_its_frames() {
    struct Stall {
        inner: Arc<dyn ObjSql>,
        stall: std::sync::atomic::AtomicBool,
    }
    #[async_trait::async_trait]
    impl ObjSql for Stall {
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
            let out = self.inner.transaction(work).await;
            if self.stall.swap(false, std::sync::atomic::Ordering::SeqCst) {
                std::future::pending::<()>().await;
            }
            out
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
    let base = World::new().await;
    let stall = Arc::new(Stall {
        inner: store().await,
        stall: std::sync::atomic::AtomicBool::new(false),
    });
    let obj = Objectives::new(stall.clone(), Arc::new(Host(base.state.clone())), None);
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
    w.state.lock().unwrap().emitted.clear();
    stall.stall.store(true, std::sync::atomic::Ordering::SeqCst);
    let call = w.call(
        &h,
        "obj_create",
        json!({"space": "scp", "kind": "issue", "title": "kept"}),
    );
    assert!(
        tokio::time::timeout(std::time::Duration::from_secs(3), call)
            .await
            .is_err()
    );
    w.obj.flush().await;
    assert!(!w.state.lock().unwrap().emitted.is_empty());
}

#[tokio::test]
async fn an_initiatives_replay_depends_on_a_linked_project_past_the_1000_id_cap() {
    let (w, _) = World::seeded().await;
    let h = human();
    private_space(&w).await;
    member(&w, "scp", "ep_bob", "member").await;
    member(&w, "priv", "ep_bob", "member").await;
    let ini = w
        .ok(
            &h,
            "obj_create",
            json!({"space": "scp", "kind": "initiative", "title": "goal"}),
        )
        .await;
    for b in 0..20 {
        let ops: Vec<Value> = (0..50)
            .map(|i| json!({"method": "obj_create", "params": {"space": "scp", "kind": "project", "title": format!("p{b}-{i}"), "initiatives": [ini["id"]]}}))
            .collect();
        w.ok(&h, "obj_batch", json!({ "ops": ops })).await;
    }
    w.advance(1000);
    w.ok(
        &h,
        "obj_create",
        json!({"space": "priv", "kind": "project", "title": "late", "initiatives": [ini["id"]]}),
    )
    .await;
    let noop = json!({"item": ini["id"], "set": {}, "client_id": "k-ini"});
    w.ok(&bob(), "obj_update", noop.clone()).await;
    remove(&w, "priv", "ep_bob").await;
    assert_eq!(w.code(&bob(), "obj_update", noop).await, "not_found");
}

#[tokio::test]
async fn a_callback_the_host_refuses_for_good_is_dropped_and_holds_back_nothing_after_it() {
    let (w, _) = World::seeded().await;
    let h = human();
    w.state.lock().unwrap().emit_poison = Some("poison".into());
    w.ok(
        &h,
        "obj_create",
        json!({"space": "scp", "kind": "issue", "title": "poison"}),
    )
    .await;
    for _ in 0..5 {
        w.obj.flush().await;
    }
    w.state.lock().unwrap().emitted.clear();
    w.ok(
        &h,
        "obj_create",
        json!({"space": "scp", "kind": "issue", "title": "fine"}),
    )
    .await;
    let summaries: Vec<String> = w
        .state
        .lock()
        .unwrap()
        .emitted
        .iter()
        .map(|e| e.event.summary.clone())
        .collect();
    assert!(
        summaries.iter().any(|s| s.contains("fine")),
        "{summaries:?}"
    );
}

#[tokio::test]
async fn inbox_marking_takes_only_absolute_times_for_before_and_snooze_until_and_a_seq_for_before()
{
    let (w, _) = World::seeded().await;
    let h = human();
    for p in [
        json!({"all": true, "read": true, "before": "-1d"}),
        json!({"all": true, "snooze_until": "-1h"}),
        json!({"all": true, "snooze_until": "2026-12-10"}),
    ] {
        assert_eq!(w.code(&h, "obj_inbox_mark", p).await, "invalid_params");
    }
    for p in [
        json!({"all": true, "read": true, "before": "2026-12-10T00:00:00+01:00"}),
        json!({"all": true, "read": true, "before": 5}),
        json!({"all": true, "snooze_until": "2026-12-11T00:00:00Z"}),
    ] {
        assert_eq!(w.ok(&h, "obj_inbox_mark", p).await, json!({"updated": 0}));
    }
}
