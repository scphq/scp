use super::*;

const MAP: &str = "bridge_grant_map";

struct Link {
    hub: Arc<Hub>,
    grant: Grant,
    local: Arc<Mutex<AccountHub>>,
    id: String,
    binding: String,
    frames: mpsc::Receiver<String>,
}

impl Link {
    async fn open(hub: &Arc<Hub>, grant: &Grant) -> Self {
        let (local, id, frames) = objectives_bridge(hub, grant, "desk", true).await;
        let binding = local.lock().await.connections[&id].binding.clone().unwrap();
        let link = Self {
            hub: hub.clone(),
            grant: grant.clone(),
            local,
            id,
            binding,
            frames,
        };
        link.rpc(
            "mirror",
            &json!({"endpoints":[
                {"address":"local/impl","kind":"agent","harness":"codex","presence":"online",
                 "incarnation":"lead.0","parent_ep":null,"depth":0},
                {"address":"local/worker","kind":"agent","harness":"codex","presence":"online",
                 "incarnation":"first.0","parent_ep":"impl","depth":1}
            ]}),
        )
        .await
        .unwrap();
        link
    }

    async fn rpc(&self, method: &str, params: &Value) -> Result<Value> {
        self.hub
            .execute(&self.local, &self.id, method, params)
            .await
    }

    fn spend(&self, item: &Value) -> Value {
        json!({
            "binding":self.binding, "op_id":op(), "from":"impl", "from_holder":"lead",
            "child":"worker", "child_holder":"first", "title":"work",
            "objective":{"item":item,"kind":"issue"}
        })
    }

    async fn owner(&self, method: &str, params: Value) -> Value {
        let a = account(&self.hub, &self.grant).await;
        call(&self.hub, &a, &relay_owner(&self.grant), method, params)
            .await
            .unwrap()
    }

    async fn project(&self) -> Value {
        self.owner("obj_space_create", json!({"slug":"scp","key":"SCP"}))
            .await;
        let agent = format!("{}/desk/impl", self.grant.account);
        self.owner(
            "obj_space_member",
            json!({"space":"scp","principal":agent,"role":"member","tree":true}),
        )
        .await;
        self.owner(
            "obj_create",
            json!({"space":"scp","kind":"project","title":"project","agent":agent}),
        )
        .await
    }
}

fn op() -> String {
    format!("g_{}_{}", crate::now_ms(), &crate::random("")[..32])
}

#[test]
fn only_an_objectives_bridge_on_a_guarded_store_can_map() {
    deep(async {
        let (hub, g) = fixture().await;
        let mut conn = Connection {
            binding: Some("binding".into()),
            ..Connection::default()
        };
        let mut info = json!({});
        conn.offer_grants(None, &mut info);
        assert!(info.get("grant_maps").is_none() && !conn.grant_maps);

        for mut hello in [
            json!({"observe":true}),
            json!({"machine":"desk","human":true,"tty":true}),
            json!({"machine":"desk","claim":{"handle":"direct","harness":"codex"}}),
        ] {
            hello["protocol"] = json!("scp/1");
            hello["objectives"] = json!(true);
            let r = hub
                .rpc(
                    g.clone(),
                    json!([request(1, "hello", hello), request(2, MAP, json!({}))]),
                )
                .await;
            assert!(r[0].get("error").is_none(), "{r}");
            assert!(r[0]["result"].get("grant_maps").is_none());
            assert_eq!(r[1]["error"]["data"]["code"], "method_not_found", "{r}");
        }
        let link = Link::open(&hub, &g).await;
        let mut p = link.spend(&json!("SCP-1"));
        p["child"] = json!("direct");
        assert_eq!(link.rpc(MAP, &p).await.unwrap_err().code, "unauthorized");
        let a = account(&hub, &g).await;
        assert_eq!(
            call(&hub, &a, &relay_owner(&g), MAP, p.clone())
                .await
                .unwrap_err(),
            "method_not_found"
        );
        for (method, params) in [
            (MAP, p.clone()),
            ("obj_batch", json!({"ops":[{"method":MAP,"params":p}]})),
        ] {
            let forward = json!({"from":"impl","method":method,"params":params});
            let err = link.rpc("obj_forward", &forward).await.unwrap_err();
            assert_eq!(err.code, "invalid_params", "{err:?}");
        }

        let (local, id, _rx) = objectives_bridge(&hub, &g, "desk", false).await;
        let err = hub.execute(&local, &id, MAP, &p).await.unwrap_err();
        assert_eq!(err.code, "unauthorized");
        let off = Hub::new(hub.store.clone(), crate::http::Limits::default())
            .with_objectives(ObjBackend::Off);
        let (local, id, _rx) = objectives_bridge(&off, &g, "desk", true).await;
        let err = off.execute(&local, &id, MAP, &p).await.unwrap_err();
        assert_eq!(err.code, "method_not_found");
    });
}

#[test]
fn binding_survives_reconnect_but_not_unbind_or_member_change() {
    deep(async {
        let (hub, g) = fixture().await;
        let first = Link::open(&hub, &g).await;
        let p = first.spend(&json!("SCP-1"));
        let back = Link::open(&hub, &g).await;
        assert_eq!(first.binding, back.binding);
        assert_eq!(first.rpc(MAP, &p).await.unwrap_err().code, "unauthorized");
        hub.store
            .remove_machine(&g.user_id, "desk", None)
            .await
            .unwrap();
        assert_eq!(back.rpc(MAP, &p).await.unwrap_err().code, "unauthorized");
        let rebound = Link::open(&hub, &g).await;
        assert_ne!(back.binding, rebound.binding);
        assert_eq!(rebound.rpc(MAP, &p).await.unwrap_err().code, "unauthorized");
        let changed = Grant {
            actor_id: "another".into(),
            ..g.clone()
        };
        let other = Link::open(&hub, &changed).await;
        assert_ne!(other.binding, rebound.binding);
        let p = other.spend(&json!("SCP-1"));
        assert_eq!(other.rpc(MAP, &p).await.unwrap_err().code, "unauthorized");
        let again = Link::open(&hub, &g).await;
        hub.store
            .revoke_credential(&g.token_id, crate::now_ms())
            .await
            .unwrap();
        let p = again.spend(&json!("SCP-1"));
        assert_eq!(again.rpc(MAP, &p).await.unwrap_err().code, "unauthorized");
    });
}

#[test]
fn a_rebound_machine_rejects_mirrors_from_the_old_bridge_with_the_same_token() {
    deep(async {
        let dir = std::env::temp_dir().join(crate::random("scp-grant-mirror-"));
        std::fs::create_dir_all(&dir).unwrap();
        let file = format!("sqlite://{}", dir.join("relay.db").display());
        for url in relay_stores(&file) {
            let (hub, g) = relay_fixture(&url, None).await;
            let old = Link::open(&hub, &g).await;
            let store = scp_relay_store::connect(&url).await.unwrap();
            store
                .remove_machine(&g.user_id, "desk", None)
                .await
                .unwrap();
            let peer = Arc::new(
                Hub::new(store.clone(), crate::http::Limits::default())
                    .with_objectives(ObjBackend::beside(&url)),
            );
            let current = Link::open(&peer, &g).await;
            assert_ne!(old.binding, current.binding);
            let before = store.endpoints(&g.user_id, None).await.unwrap();
            let mirror = json!({"endpoints":[
                {"address":"local/late","kind":"agent","incarnation":"first.0",
                 "parent_ep":"impl","depth":1}
            ]});
            let err = old.rpc("mirror", &mirror).await.unwrap_err();
            assert_eq!(err.code, "unauthorized");
            assert_eq!(store.endpoints(&g.user_id, None).await.unwrap(), before);
            let mut p = current.spend(&json!("SCP-1"));
            p["child"] = json!("late");
            let err = current.rpc(MAP, &p).await.unwrap_err();
            assert_eq!(err.code, "unavailable");
            assert_eq!(err.retry, Some(1));
        }
        let _ = std::fs::remove_dir_all(dir);
    });
}

#[test]
fn a_grant_rechecks_denial_after_dispatch_and_ignores_a_malformed_timestamp() {
    deep(async {
        let dir = std::env::temp_dir().join(crate::random("scp-grant-denied-"));
        std::fs::create_dir_all(&dir).unwrap();
        let file = format!("sqlite://{}", dir.join("relay.db").display());
        for url in relay_stores(&file) {
            let (hub, g) = relay_fixture(&url, None).await;
            let link = Link::open(&hub, &g).await;
            let item = link.project().await;
            let p = link.spend(&item["id"]);
            let other = scp_relay_store::connect(&url).await.unwrap();
            let key = format!("denied:{}", g.token_id);
            {
                let mut local = link.local.lock().await;
                let conn = local.connections[&link.id].clone();
                local.refuse_denied(&link.id, &conn).await.unwrap();
                let now = crate::now_ms().to_string();
                other.put_state(&g.user_id, &key, Some(&now)).await.unwrap();
                let err = local.bridge_grant_map(&conn, &p).await.unwrap_err();
                assert_eq!(err.code, "unauthorized");
            }
            other.put_state(&g.user_id, &key, Some("{}")).await.unwrap();
            let answer = link.rpc(MAP, &p).await.unwrap();
            assert_eq!(answer["mapping"]["short_id"], "SCP-2");
        }
        let _ = std::fs::remove_dir_all(dir);
    });
}

#[test]
fn removing_objectives_from_the_machine_blocks_grant_replay() {
    deep(async {
        for url in relay_stores("sqlite::memory:") {
            let (hub, g) = relay_fixture(&url, None).await;
            let link = Link::open(&hub, &g).await;
            let item = link.project().await;
            let p = link.spend(&item["id"]);
            let answer = link.rpc(MAP, &p).await.unwrap();
            assert_eq!(answer["mapping"]["short_id"], "SCP-2");
            hub.store
                .put_state(&g.user_id, "obj_machine:desk", None)
                .await
                .unwrap();
            assert_eq!(link.rpc(MAP, &p).await.unwrap_err().code, "unauthorized");
        }
    });
}

#[test]
fn an_expired_stored_credential_refuses_a_grant_on_a_live_connection() {
    deep(async {
        for url in relay_stores("sqlite::memory:") {
            let (hub, mut g) = relay_fixture(&url, None).await;
            let a = account(&hub, &g).await;
            let m = hub.store.member(&a.id, "member").await.unwrap().unwrap();
            let (_, credential) =
                crate::admin::credential(&a, &m, true, "expired".into(), Some(crate::now_ms()));
            g.token_id = credential.id.clone();
            let link = Link::open(&hub, &g).await;
            let item = link.project().await;
            let p = link.spend(&item["id"]);
            let answer = link.rpc(MAP, &p).await.unwrap();
            assert_eq!(answer["mapping"]["short_id"], "SCP-2");
            hub.store.create_credential(credential).await.unwrap();
            assert!(g.expires_at > crate::now_ms());
            assert_eq!(link.rpc(MAP, &p).await.unwrap_err().code, "unauthorized");
        }
    });
}

#[test]
fn invalid_spends_and_changed_holders_never_reserve_a_receipt() {
    deep(async {
        let (hub, mut g) = fixture().await;
        g.scoped = true;
        let link = Link::open(&hub, &g).await;
        let p = link.spend(&json!("acme/scp/SCP-1"));
        for (key, value) in [
            ("steward", json!(true)),
            ("op_id", json!("bad")),
            ("from", json!("desk/impl")),
            ("from_holder", Value::Null),
            ("child", json!("")),
            ("child_holder", json!("first.0")),
            ("title", json!(" ")),
            ("title", json!("🦀".repeat(129))),
            ("objective", json!({"item":"local/scp/SCP-1"})),
            ("objective", json!({"item":"else/scp/SCP-1"})),
            ("objective", json!({"item":"SCP-1","role":"admin"})),
            ("objective", json!({"kind":"issue"})),
            ("objective", json!({"item":"SCP-1","kind":"other"})),
            (
                "objective",
                json!({"item":"SCP-1","brief":"é".repeat(32_769)}),
            ),
            ("granter_item", json!("obj_parent")),
        ] {
            let mut bad = p.clone();
            bad[key] = value;
            let err = link.rpc(MAP, &bad).await.unwrap_err();
            assert_eq!(err.code, "invalid_params", "{key}: {err:?}");
        }
        let mut bad = p.clone();
        bad["objective"]["brief"] = json!(crate::random("krt_"));
        assert_eq!(
            link.rpc(MAP, &bad).await.unwrap_err().code,
            "secret_refused"
        );
        for key in ["binding", "from_holder", "child_holder"] {
            let mut wrong = p.clone();
            wrong[key] = json!("different");
            assert_eq!(
                link.rpc(MAP, &wrong).await.unwrap_err().code,
                "unauthorized"
            );
        }
        let mut human = p.clone();
        human["from"] = json!("");
        human.as_object_mut().unwrap().remove("from_holder");
        assert_eq!(
            link.rpc(MAP, &human).await.unwrap_err().code,
            "unauthorized"
        );
        let (_, other, _rx) = objectives_bridge(&hub, &g, "another", true).await;
        hub.execute(
            &link.local,
            &other,
            "mirror",
            &json!({"endpoints":[
                {"address":"local/absent","kind":"agent","incarnation":"first.0"}
            ]}),
        )
        .await
        .unwrap();
        for key in ["from", "child"] {
            let mut missing = p.clone();
            missing[key] = json!("absent");
            let err = link.rpc(MAP, &missing).await.unwrap_err();
            assert_eq!(err.code, "unavailable");
            assert_eq!(err.retry, Some(1));
        }
        let home = link.local.lock().await.obj_home().await.unwrap();
        let rows = home
            .engine
            .sql()
            .all("SELECT op_id FROM obj_grant_receipts", &[])
            .await
            .unwrap();
        assert!(rows.is_empty());
    });
}

#[test]
fn retry_after_rename_and_epoch_change_returns_one_child_and_no_new_effects() {
    deep(async {
        let (hub, mut g) = fixture().await;
        g.scoped = true;
        let mut link = Link::open(&hub, &g).await;
        let item = link.project().await;
        let mut p = link.spend(&item["address"]);
        p["objective"]["item"] = json!("  acme/scp/SCP-1  ");
        p["objective"]["brief"] = json!("");
        let home = link.local.lock().await.obj_home().await.unwrap();
        let db = home.engine.sql();
        let events = "SELECT id FROM obj_events ORDER BY seq";
        let before = db.all(events, &[]).await.unwrap();
        obj_delivers(&mut link.frames);
        let flushes = home.pause.flushes.load(Ordering::SeqCst);
        home.host.failed.store(true, Ordering::SeqCst);
        assert_eq!(link.rpc(MAP, &p).await.unwrap_err().code, "unavailable");
        assert_eq!(home.pause.flushes.load(Ordering::SeqCst), flushes);
        assert_eq!(db.all(events, &[]).await.unwrap(), before);
        assert!(home.host.staged(1).await.unwrap().is_empty());
        assert!(obj_delivers(&mut link.frames).is_empty());
        let answer = link.rpc(MAP, &p).await.unwrap();
        assert_eq!(answer["mapping"]["short_id"], "SCP-2", "{answer}");
        assert!(answer["endpoint"].is_string());
        assert!(obj_delivers(&mut link.frames).iter().any(|d| {
            d["endpoint"] == "desk/worker"
                && d["message"]["obj"]["item"] == answer["mapping"]["item"]
        }));
        assert!(home.host.staged(1).await.unwrap().is_empty());
        let receipts = db
            .all("SELECT scope FROM obj_grant_receipts", &[])
            .await
            .unwrap();
        assert_eq!(receipts.len(), 1);
        assert_eq!(
            receipts[0].str("scope").unwrap(),
            format!("bridge:acme:{}", link.binding)
        );
        let after = db.all(events, &[]).await.unwrap();
        assert!(after.len() > before.len());
        p["objective"] = json!({"kind":"issue","item":item["address"]});
        assert_eq!(link.rpc(MAP, &p).await.unwrap(), answer);
        assert!(obj_delivers(&mut link.frames).is_empty());
        let mut back = Link::open(&hub, &g).await;
        back.rpc(
            "mirror",
            &json!({"endpoints":[{
                "address":"local/renamed","was":"worker","kind":"agent","presence":"online",
                "incarnation":"first.9","parent_ep":"impl","depth":1
            }]}),
        )
        .await
        .unwrap();
        obj_delivers(&mut back.frames);
        p["child"] = json!("renamed");
        assert_eq!(back.rpc(MAP, &p).await.unwrap(), answer);
        assert!(obj_delivers(&mut back.frames).is_empty());
        assert_eq!(db.all(events, &[]).await.unwrap(), after);
        let list = back.owner("obj_items", json!({"space":"scp"})).await;
        assert_eq!(list["items"].as_array().unwrap().len(), 2);
        let mapped = back.owner("obj_get", json!({"item":"SCP-2"})).await;
        assert_eq!(mapped["agent"], answer["endpoint"]);
        p["title"] = json!("changed");
        assert_eq!(back.rpc(MAP, &p).await.unwrap_err().code, "invalid_params");
        p["title"] = json!("work");
        back.rpc(
            "mirror",
            &json!({"endpoints":[
                {"address":"local/renamed","kind":"agent","incarnation":"next.0"}
            ]}),
        )
        .await
        .unwrap();
        assert_eq!(back.rpc(MAP, &p).await.unwrap_err().code, "unauthorized");
    });
}

#[test]
fn human_uses_the_current_member_and_a_refusal_stays_null() {
    deep(async {
        let dir = std::env::temp_dir().join(crate::random("scp-grant-"));
        std::fs::create_dir_all(&dir).unwrap();
        let url = format!("sqlite://{}", dir.join("relay.db").display());
        let (hub, g) = relay_fixture(&url, None).await;
        let link = Link::open(&hub, &g).await;
        link.owner("obj_space_create", json!({"slug":"scp","key":"SCP"}))
            .await;
        let item = link
            .owner(
                "obj_create",
                json!({"space":"scp","kind":"issue","title":"private"}),
            )
            .await;
        let mut p = json!({
            "binding":link.binding,"op_id":op(),"from":"","child":"worker","child_holder":"first",
            "objective":{"item":item["id"]},"title":"work"
        });
        let none = json!({"mapping":null});
        assert_eq!(link.rpc(MAP, &p).await.unwrap(), none);
        link.owner(
            "obj_space_member",
            json!({"space":"scp","principal":"acme/desk/worker","role":"member"}),
        )
        .await;
        assert_eq!(link.rpc(MAP, &p).await.unwrap(), none);
        p["op_id"] = json!(op());
        let answer = link.rpc(MAP, &p).await.unwrap();
        assert_eq!(answer["mapping"]["item"], item["id"]);
        let db = sqlx::SqlitePool::connect(&url).await.unwrap();
        sqlx::query("DELETE FROM credentials WHERE member_id = ?")
            .bind(&g.actor_id)
            .execute(&db)
            .await
            .unwrap();
        sqlx::query("DELETE FROM members WHERE id = ?")
            .bind(&g.actor_id)
            .execute(&db)
            .await
            .unwrap();
        assert_eq!(link.rpc(MAP, &p).await.unwrap_err().code, "unauthorized");
        let agent = link.spend(&item["id"]);
        assert_eq!(
            link.rpc(MAP, &agent).await.unwrap_err().code,
            "unauthorized"
        );
        db.close().await;
        drop(link);
        drop(hub);
        let _ = std::fs::remove_dir_all(dir);
    });
}

#[test]
fn a_dropped_call_keeps_ancestry_locked_until_the_receipt_commits() {
    deep(async {
        let dir = std::env::temp_dir().join(crate::random("scp-grant-race-"));
        std::fs::create_dir_all(&dir).unwrap();
        let file = format!("sqlite://{}", dir.join("relay.db").display());
        for url in relay_stores(&file) {
            let (hub, g) = relay_fixture(&url, None).await;
            let link = Link::open(&hub, &g).await;
            let item = link.project().await;
            let mut p = link.spend(&item["id"]);
            p["objective"] = json!({"kind":"issue"});
            p["granter_item"] = item["id"].clone();
            let other = scp_relay_store::connect(&url).await.unwrap();
            let mut child = other
                .endpoints(&g.user_id, Some("desk"))
                .await
                .unwrap()
                .into_iter()
                .find(|e| e.handle == "worker")
                .unwrap();
            let original = child.clone();
            let mut f = fields(&child);
            f["parent_ep"] = Value::Null;
            f["tree"] = json!("worker");
            f["depth"] = json!(0);
            child.fields = f.to_string();
            let home = link.local.lock().await.obj_home().await.unwrap();
            let (reached, resume) =
                home.pause
                    .arm(ITEM, item["id"].as_str().unwrap().into(), false, 0);
            let mut mapping = Box::pin(link.rpc(MAP, &p));
            tokio::select! {
                hit = reached => hit.unwrap(),
                out = &mut mapping => panic!("mapping missed its pause: {out:?}"),
            }
            drop(mapping);
            let mut change = other.put_endpoint(&g.user_id, child);
            assert!(
                tokio::time::timeout(Duration::from_millis(100), &mut change)
                    .await
                    .is_err()
            );
            resume.send(()).unwrap();
            change.await.unwrap();
            let receipts = home
                .engine
                .sql()
                .all("SELECT answer FROM obj_grant_receipts", &[])
                .await
                .unwrap();
            assert_eq!(receipts.len(), 1);
            let answer: Value = serde_json::from_str(&receipts[0].str("answer").unwrap()).unwrap();
            assert_eq!(answer["mapping"]["short_id"], "SCP-2");
            assert_eq!(answer["endpoint"], original.id);
            assert_eq!(link.rpc(MAP, &p).await.unwrap(), json!({"mapping":null}));
            other.put_endpoint(&g.user_id, original).await.unwrap();
            assert_eq!(link.rpc(MAP, &p).await.unwrap(), answer);
        }
        let _ = std::fs::remove_dir_all(dir);
    });
}
