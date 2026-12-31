use super::*;
use scp_core::judge::provider::{JudgeClient, ProviderError};

#[path = "judge_store.rs"]
mod judge_store;

#[derive(Default)]
struct Model {
    answers:
        std::sync::Mutex<std::collections::VecDeque<std::result::Result<String, ProviderError>>>,
    calls: AtomicUsize,
    gate: Option<Arc<tokio::sync::Semaphore>>,
    asked: Notify,
}
#[async_trait::async_trait]
impl JudgeClient for Model {
    async fn judge(&self, _: &str) -> std::result::Result<String, ProviderError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.asked.notify_one();
        if let Some(gate) = &self.gate {
            let _ = gate.acquire().await.expect("gate").forget();
        }
        self.answers
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or_else(|| Ok(answer("pass", &[], &[])))
    }
}
fn answer(verdict: &str, categories: &[&str], redactions: &[(&str, &str)]) -> String {
    json!({"verdict":verdict,"categories":categories,"reason":"model reason","redactions":redactions.iter().map(|(q,k)|json!({"quote":q,"kind":k})).collect::<Vec<_>>()}).to_string()
}
struct Judged {
    hub: Arc<Hub>,
    grant: Grant,
    model: Arc<Model>,
    account: Arc<Mutex<AccountHub>>,
    bridge: String,
    agent: Value,
}
async fn judged(model: Model, enabled: bool) -> Judged {
    judged_at("sqlite::memory:", model, enabled).await
}
async fn judged_db() -> (Judged, sqlx::SqlitePool, std::path::PathBuf) {
    let dir = std::env::temp_dir().join(crate::random("scp-judge-"));
    std::fs::create_dir_all(&dir).unwrap();
    let url = format!("sqlite://{}", dir.join("relay.db").display());
    let j = judged_at(&url, Model::default(), true).await;
    let db = sqlx::SqlitePool::connect(&url).await.unwrap();
    (j, db, dir)
}
async fn account_grant(store: &dyn RelayStore, handle: &str) -> Grant {
    crate::admin::account(store, handle).await.unwrap();
    let (a, m) = crate::admin::member(store, handle, "member", None, None)
        .await
        .unwrap();
    let (_, credential) = crate::admin::credential(&a, &m, true, "test".into(), None);
    store.create_credential(credential.clone()).await.unwrap();
    let identity = match store
        .credential_by_id(&credential.id, crate::now_ms())
        .await
        .unwrap()
    {
        CredentialLookup::Active(i) => i,
        _ => panic!("credential must be active"),
    };
    crate::http::grant(&identity)
}
async fn judged_at(url: &str, model: Model, enabled: bool) -> Judged {
    let store = scp_relay_store::connect(url).await.unwrap();
    judged_with(store, model, enabled).await
}
async fn legacy_store() -> Judged {
    let sqlite = scp_relay_store::SqliteStore::connect("sqlite::memory:")
        .await
        .unwrap();
    let store = Arc::new(judge_store::LegacyStore(sqlite));
    judged_with(store, Model::default(), true).await
}
async fn judged_with(store: Arc<dyn RelayStore>, model: Model, enabled: bool) -> Judged {
    let grant = account_grant(store.as_ref(), "acme").await;
    if enabled {
        store
            .set_judge_enabled(&grant.user_id, true, crate::now_ms())
            .await
            .unwrap();
    }
    let model = Arc::new(model);
    let hub = Arc::new(
        Hub::new(store, crate::http::Limits::default()).with_judge(Some(JudgeSetup::with_client(
            "openai/test-judge",
            model.clone(),
        ))),
    );
    let claimed = hub
        .rpc(
            grant.clone(),
            request(
                1,
                "hello",
                json!({"protocol":"scp/1","machine":"direct","claim":{"handle":"agent"}}),
            ),
        )
        .await;
    let agent = claimed["result"]["token"].clone();
    let (account, bridge, _rx) = bridge_with_topics(&hub, &grant, "source", true).await;
    let mirrored = hub
        .call(
            &account,
            &bridge,
            request(
                2,
                "mirror",
                json!({"endpoints":[view("sender")],"full":true}),
            ),
            false,
        )
        .await;
    assert!(mirrored.get("error").is_none(), "{mirrored}");
    Judged {
        hub,
        grant,
        model,
        account,
        bridge,
        agent,
    }
}
impl Judged {
    fn redact(&self) {
        self.model.answers.lock().unwrap().push_back(Ok(answer(
            "redact",
            &["private"],
            &[("plan", "private")],
        )));
    }

    async fn retry_records(&self, from: &str, key: &str) -> (Value, Value) {
        let store = &self.hub.store;
        let id = &self.grant.user_id;
        let sent = store.idempotency(id, from, key).await.unwrap().unwrap();
        let (_, judged) = store.judge_sent(id, from, key, 0).await.unwrap().unwrap();
        (
            serde_json::from_str(&sent.result).unwrap(),
            serde_json::from_str(&judged).unwrap(),
        )
    }

    async fn held(&self, params: &Value) -> scp_relay_store::Hold {
        self.model.answers.lock().unwrap().push_back(Ok(answer(
            "hold",
            &["private"],
            &[("plan", "private")],
        )));
        let sent = self.send(params.clone()).await;
        let id = sent["result"]["held"]["hold_id"].as_str().unwrap();
        self.stored_hold(id).await
    }
    async fn stored_hold(&self, id: &str) -> scp_relay_store::Hold {
        self.hub
            .store
            .hold(&self.grant.user_id, id)
            .await
            .unwrap()
            .unwrap()
    }
    async fn unconfirmed(&self, params: &Value) -> scp_relay_store::Hold {
        let mut hold = self.held(params).await;
        hold.state = "releasing".into();
        assert!(
            self.hub
                .store
                .update_hold(&self.grant.user_id, hold.clone(), "held")
                .await
                .unwrap()
        );
        hold
    }
    async fn send(&self, params: Value) -> Value {
        let call = if params.get("topic").is_some() {
            request(
                3,
                "topic_forward",
                json!({"from":"sender","method":"publish","params":params}),
            )
        } else {
            request(3, "forward", json!({"from":"sender","params":params}))
        };
        self.hub
            .call(&self.account, &self.bridge, call, false)
            .await
    }
    async fn agent_call(&self, method: &str, params: Value) -> Value {
        let response = self
            .hub
            .rpc(
                self.grant.clone(),
                json!([
                    request(
                        1,
                        "hello",
                        json!({"protocol":"scp/1","machine":"direct","resume":self.agent})
                    ),
                    request(2, method, params)
                ]),
            )
            .await;
        assert!(response[1].get("error").is_none(), "{response}");
        response[1]["result"].clone()
    }
    async fn topic(&self) {
        let created = self
            .agent_call("topic_create", json!({"topic":"acme/#news","open":"all"}))
            .await;
        assert_eq!(created["subscribed"], true, "{created}");
    }
    async fn contact_subscriber(&self) -> String {
        let store = &self.hub.store;
        let peer = account_grant(store.as_ref(), "peer").await;
        let now = crate::now_ms();
        store
            .contact_invite(&self.grant.user_id, &peer.user_id, now)
            .await
            .unwrap();
        store
            .contact_accept(&peer.user_id, &self.grant.user_id, now)
            .await
            .unwrap();
        let (account, bridge, _rx) = bridge_with_topics(&self.hub, &peer, "desk", true).await;
        let mirror = request(
            2,
            "mirror",
            json!({"endpoints":[view("reader")],"full":true}),
        );
        let subscribe = request(
            3,
            "topic_forward",
            json!({"from":"reader","method":"subscribe","params":{"topic":"acme/#news"}}),
        );
        for call in [mirror, subscribe] {
            let result = self.hub.call(&account, &bridge, call, false).await;
            assert!(result.get("error").is_none(), "{result}");
        }
        peer.user_id
    }
    async fn retry(&self, params: Value, mut expected: Value) {
        expected["duplicate"] = json!(true);
        let again = self.send(params).await;
        assert_eq!(again["result"], expected, "{again}");
    }
    async fn inbox(&self) -> Vec<Value> {
        let inbox = self.agent_call("inbox", json!({})).await;
        inbox["messages"].as_array().unwrap().clone()
    }
    async fn audit(&self) -> Vec<scp_relay_store::Event> {
        let id = self.account.lock().await.account_id.clone();
        self.hub
            .store
            .events(&id, scp_relay_store::EventLog::Audit, 0)
            .await
            .unwrap()
            .into_iter()
            .filter(|e| e.kind.starts_with("judge_"))
            .collect()
    }
    async fn sender_notices(&self) -> Vec<String> {
        let hub = self.account.lock().await;
        let sender = hub
            .endpoints()
            .await
            .unwrap()
            .into_iter()
            .find(|e| e.handle == "sender")
            .unwrap();
        let mut notices = Vec::new();
        for d in hub
            .store
            .open_deliveries(&hub.account_id, &sender.id, 0, crate::now_ms(), 100)
            .await
            .unwrap()
        {
            let m = hub
                .store
                .message(&hub.account_id, &d.message_id)
                .await
                .unwrap()
                .unwrap();
            let envelope: Value = serde_json::from_str(&m.envelope).unwrap();
            notices.push(envelope["body"]["text"].as_str().unwrap_or("").to_owned());
        }
        notices
    }
    fn account_ref(&self) -> scp_relay_store::Account {
        scp_relay_store::Account {
            id: self.grant.user_id.clone(),
            handle: self.grant.account.clone(),
            created_at: 0,
        }
    }
}

#[tokio::test]
async fn store_defaults_refuse_new_keyed_judgments_before_calling_the_model() {
    let j = legacy_store().await;
    let params = json!({"to":"direct/agent","body":"plan","client_id":"c1"});
    let error = j.send(params.clone()).await;
    assert_eq!(error["error"]["data"]["code"], "unavailable", "{error}");
    assert_eq!(j.model.calls.load(Ordering::SeqCst), 0);
    assert!(j.inbox().await.is_empty());

    j.hub
        .store
        .set_judge_enabled(&j.grant.user_id, false, crate::now_ms())
        .await
        .unwrap();
    let sent = j.send(params.clone()).await;
    assert!(sent["result"]["id"].is_string(), "{sent}");
    j.retry(params, sent["result"].clone()).await;
    assert_eq!(j.inbox().await.len(), 1);
}

#[tokio::test]
async fn store_defaults_block_equivalent_hold_keys_even_with_judging_off() {
    for releasing in [false, true] {
        let j = legacy_store().await;
        let store = &j.hub.store;
        let account = &j.grant.user_id;
        let mut params = json!({"to":"direct/agent","body":"plan"});
        let mut legacy = if releasing {
            j.unconfirmed(&params).await
        } else {
            j.held(&params).await
        };
        let raw = " c\u{200b}1 ";
        params["client_id"] = json!(raw);
        legacy.id = validation::new_id("hold_");
        legacy.client_id = Some(raw.into());
        legacy.params = params.to_string();
        store.put_hold(account, legacy).await.unwrap();
        store
            .set_judge_enabled(account, false, crate::now_ms())
            .await
            .unwrap();
        params["client_id"] = json!("c1");
        let error = j.send(params).await;
        assert_eq!(error["error"]["data"]["code"], "unavailable", "{error}");
        assert!(j.inbox().await.is_empty());
    }
}

#[tokio::test]
async fn store_defaults_unblock_keyed_sends_when_an_unconfirmed_release_expires() {
    let j = legacy_store().await;
    j.topic().await;
    let peer = j.contact_subscriber().await;
    let hold = j
        .unconfirmed(&json!({"to":"direct/agent","body":"plan"}))
        .await;
    let expiry = hold.expires_at;
    let account = &j.grant.user_id;
    let due = j.hub.store.due_holds(account, expiry).await.unwrap();
    assert!(due.is_empty());
    let mut local = j.account.lock().await;
    local.judge_setup = None;
    local.judge_sweep(expiry - 1).await.unwrap();
    drop(local);

    let params = json!({"to":"direct/agent","body":"other","client_id":"zzz"});
    for send in [
        params.clone(),
        json!({"topic":"acme/#news","body":"other","client_id":"post"}),
        json!({"to":"peer/desk/reader","body":"other","client_id":"forward"}),
    ] {
        let error = j.send(send).await;
        assert_eq!(error["error"]["data"]["code"], "unavailable", "{error}");
    }
    assert!(j.inbox().await.is_empty());
    assert!(j.hub.store.xinbox(&peer).await.unwrap().is_empty());

    j.account.lock().await.judge_sweep(expiry).await.unwrap();
    assert_eq!(j.stored_hold(&hold.id).await.state, "expired");
    let sent = j.send(params).await;
    assert!(sent["result"]["id"].is_string(), "{sent}");
    assert_eq!(j.inbox().await.len(), 1);
}

#[tokio::test]
async fn store_defaults_keep_an_exact_retry_held_and_refuse_release() {
    let j = legacy_store().await;
    let mut params = json!({"to":"direct/agent","body":"plan"});
    let hold = j.held(&params).await;
    params["client_id"] = json!(hold.id);
    let retry = j.send(params).await;
    assert_eq!(retry["result"]["held"]["hold_id"], hold.id);
    let error = j
        .hub
        .judge_release(&j.account_ref(), &hold.id, false, "owner")
        .await
        .unwrap_err();
    assert_eq!(error["data"]["code"], "unavailable", "{error}");
    assert_eq!(j.stored_hold(&hold.id).await, hold);
    assert!(j.inbox().await.is_empty());
}

#[tokio::test]
async fn the_judge_asks_nothing_until_the_account_turns_it_on() {
    let j = judged(Model::default(), false).await;
    let sent = j
        .send(json!({"to":"direct/agent","body":"plain work"}))
        .await;
    assert!(sent.get("error").is_none(), "{sent}");
    assert_eq!(j.model.calls.load(Ordering::SeqCst), 0);
    let id = j.grant.user_id.clone();
    j.hub
        .store
        .set_judge_enabled(&id, true, crate::now_ms())
        .await
        .unwrap();
    let sent = j
        .send(json!({"to":"direct/agent","body":"more work"}))
        .await;
    assert!(sent.get("error").is_none(), "{sent}");
    assert_eq!(j.model.calls.load(Ordering::SeqCst), 1);
    assert_eq!(j.inbox().await.len(), 2);
}

#[tokio::test]
async fn enabling_the_judge_does_not_hold_an_earlier_delivery() {
    let j = judged(Model::default(), false).await;
    let mut params = json!({"to":"direct/agent","body":"plan","client_id":"c1"});
    let first = j.send(params.clone()).await;
    assert!(first["result"]["id"].is_string(), "{first}");
    j.hub
        .store
        .set_judge_enabled(&j.grant.user_id, true, crate::now_ms())
        .await
        .unwrap();
    j.model
        .answers
        .lock()
        .unwrap()
        .push_back(Ok(answer("hold", &["private"], &[])));
    params["client_id"] = json!(" c\u{200b}1 ");
    j.retry(params.clone(), first["result"].clone()).await;
    assert_eq!(j.model.calls.load(Ordering::SeqCst), 0);
    params["body"] = json!("new plan");
    let changed = j.send(params).await;
    assert_eq!(changed["error"]["data"]["code"], "invalid_params");
    assert_eq!(j.model.calls.load(Ordering::SeqCst), 0);
    let holds = j.hub.store.holds(&j.grant.user_id, None, 1).await.unwrap();
    assert!(holds.is_empty());
    assert!(j.audit().await.is_empty());
    assert_eq!(j.inbox().await.len(), 1);
}

#[tokio::test]
async fn redacting_a_different_body_cannot_make_it_a_duplicate() {
    let j = judged(Model::default(), false).await;
    let params = json!({"to":"direct/agent","body":"[redacted private]","client_id":"c1"});
    let first = j.send(params.clone()).await;
    assert!(first["result"]["id"].is_string(), "{first}");
    j.hub
        .store
        .set_judge_enabled(&j.grant.user_id, true, crate::now_ms())
        .await
        .unwrap();
    j.redact();
    let mut changed = params.clone();
    changed["body"] = json!("plan");
    let conflict = j.send(changed).await;
    assert_eq!(conflict["error"]["data"]["code"], "invalid_params");
    j.retry(params, first["result"].clone()).await;
    assert_eq!(j.model.calls.load(Ordering::SeqCst), 0);
    assert_eq!(j.inbox().await.len(), 1);
    assert!(j.audit().await.is_empty());
}

#[tokio::test]
async fn reusing_a_publish_key_for_a_different_body_never_calls_the_model() {
    let j = judged(Model::default(), false).await;
    j.topic().await;
    let mut params = json!({"topic":"acme/#news","body":"plan","client_id":"post"});
    let first = j.send(params.clone()).await;
    assert!(first["result"]["id"].is_string(), "{first}");
    j.hub
        .store
        .set_judge_enabled(&j.grant.user_id, true, crate::now_ms())
        .await
        .unwrap();
    params["body"] = json!("another plan");
    let changed = j.send(params).await;
    assert_eq!(changed["error"]["data"]["code"], "invalid_params");
    assert_eq!(j.model.calls.load(Ordering::SeqCst), 0);
    assert_eq!(j.inbox().await.len(), 1);
    assert!(j.audit().await.is_empty());
}

#[tokio::test]
async fn a_judged_publish_replays_before_and_after_contact_fanout() {
    for redact in [true, false] {
        let j = judged(Model::default(), true).await;
        j.topic().await;
        let peer = j.contact_subscriber().await;
        if redact {
            j.redact();
        }
        let params = json!({"topic":"acme/#news","body":"plan","client_id":"post"});
        let call = json!({"from":"sender","method":"publish","params":params});
        let mut local = j.account.lock().await;
        let step = local
            .dispatch(&j.bridge, "post", "topic_forward", &call, true)
            .await
            .unwrap();
        let xacct::Dispatch::Fanout(fanout) = step else {
            panic!("expected a contact delivery");
        };
        let rows = local.endpoints().await.unwrap();
        let sender = rows.iter().find(|e| e.handle == "sender").unwrap();
        drop(local);
        let retry = j.send(params.clone()).await;
        assert_eq!(retry["error"]["data"]["code"], "rate_limited", "{retry}");
        let (sent, judged) = j.retry_records(&sender.id, "post").await;
        assert_eq!(judged, sent);
        assert_eq!(judged["pending_contacts"], 1);
        assert!(judged["pending_at"].is_number());
        assert_eq!(judged["redacted"].is_object(), redact);
        let settled = j.hub.fanout(&j.account, *fanout).await.unwrap();
        assert_eq!(settled["refused"], 0);
        assert_eq!(settled["id"], sent["id"]);
        assert!(settled.get("pending_at").is_none());
        assert!(settled.get("pending_contacts").is_none());
        let (sent, judged) = j.retry_records(&sender.id, "post").await;
        assert_eq!(sent, settled);
        assert_eq!(judged, settled);
        j.retry(params, settled).await;
        assert_eq!(j.model.calls.load(Ordering::SeqCst), 1);
        assert_eq!(j.inbox().await.len(), 1);
        assert_eq!(j.hub.store.xinbox(&peer).await.unwrap().len(), 1);
    }
}

#[tokio::test]
async fn a_redacted_send_replays_even_when_the_post_commit_audit_fails() {
    let (j, db, dir) = judged_db().await;
    sqlx::query(
        "CREATE TRIGGER reject_audit BEFORE INSERT ON audit
         WHEN NEW.kind IN ('judge_redact','judge_skipped')
         BEGIN SELECT RAISE(ABORT, 'no audit'); END",
    )
    .execute(&db)
    .await
    .unwrap();
    let params = json!({"to":"direct/agent","body":"plan","client_id":"c1"});
    j.redact();
    let first = j.send(params.clone()).await;
    assert!(first.get("error").is_none(), "{first}");
    j.retry(params, first["result"].clone()).await;
    let inbox = j.inbox().await;
    assert_eq!(inbox.len(), 1);
    assert_eq!(inbox[0]["body"]["text"], "[redacted private]");
    assert_eq!(first["result"]["id"], inbox[0]["id"]);
    assert_eq!(first["result"]["deliveries"][0]["seq"], inbox[0]["seq"]);
    assert_eq!(first["result"]["redacted"]["n"], 1);
    assert_eq!(j.model.calls.load(Ordering::SeqCst), 1);
    j.model
        .answers
        .lock()
        .unwrap()
        .push_back(Err(ProviderError::Outage));
    let sent = j.send(json!({"to":"direct/agent","body":"work"})).await;
    assert!(sent["result"]["id"].is_string(), "{sent}");
    assert_eq!(j.inbox().await.len(), 2);
    assert!(j.audit().await.is_empty());
    db.close().await;
    drop(j);
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn a_failed_judged_write_rolls_back_both_pass_and_redact() {
    let (j, db, dir) = judged_db().await;
    sqlx::query(
        "CREATE TRIGGER reject_result BEFORE INSERT ON judge_sent
         BEGIN SELECT RAISE(ABORT, 'no result'); END",
    )
    .execute(&db)
    .await
    .unwrap();
    for body in ["work", "plan"] {
        if body == "plan" {
            j.redact();
        }
        let sent = j
            .send(json!({"to":"direct/agent","body":body,"client_id":body}))
            .await;
        assert_eq!(sent["error"]["data"]["code"], "unavailable", "{sent}");
        assert!(j.inbox().await.is_empty());
    }
    assert_eq!(
        j.hub.store.sent_count(&j.grant.user_id, 0).await.unwrap(),
        0
    );
    assert!(j.audit().await.is_empty());
    db.close().await;
    drop(j);
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn a_released_publish_without_contacts_replays_its_local_counts() {
    let j = judged(Model::default(), true).await;
    j.topic().await;
    let params = json!({"topic":"acme/#news","body":"plan","client_id":"post"});
    let hold = j.held(&params).await;
    let sent = j
        .hub
        .judge_release(&j.account_ref(), &hold.id, true, "owner")
        .await
        .unwrap();
    assert_eq!(sent["seq"], 1);
    assert_eq!(sent["refused"], 0);
    assert_eq!(sent["redacted"]["n"], 1);
    j.retry(params, sent).await;
    assert_eq!(j.inbox().await.len(), 1);
}

#[tokio::test]
async fn a_released_publish_records_pending_contacts_before_fanout() {
    let j = judged(Model::default(), true).await;
    j.topic().await;
    let peer = j.contact_subscriber().await;
    let params = json!({"topic":"acme/#news","body":"plan","client_id":"post"});
    let hold = j.held(&params).await;
    let mut local = j.account.lock().await;
    let sent = local.hold_release(&hold.id, true, "owner").await.unwrap();
    let mut fanout = local.topic_fanout.take().unwrap();
    fanout.result = sent.clone();
    drop(local);
    let (digest, saved) = j
        .hub
        .store
        .judge_sent(&j.grant.user_id, &hold.from_ep, "post", 0)
        .await
        .unwrap()
        .unwrap();
    let mut pending: Value = serde_json::from_str(&saved).unwrap();
    assert_eq!(pending["id"], sent["id"]);
    assert_eq!(pending["pending_contacts"], 1);
    assert_eq!(pending["redacted"]["n"], 1);
    let retry = j.send(params.clone()).await;
    assert_eq!(retry["error"]["data"]["code"], "rate_limited", "{retry}");
    let now = crate::now_ms();
    pending["pending_at"] = json!(now - 600_001);
    j.hub
        .store
        .put_judge_sent(
            &j.grant.user_id,
            &hold.from_ep,
            "post",
            &digest,
            &pending.to_string(),
            now,
        )
        .await
        .unwrap();
    let mut expired = sent;
    expired["refused"] = json!(1);
    j.retry(params.clone(), expired).await;
    let settled = j.hub.fanout(&j.account, fanout).await.unwrap();
    assert_eq!(settled["refused"], 0);
    j.retry(params, settled).await;
    assert_eq!(j.inbox().await.len(), 1);
    assert_eq!(j.hub.store.xinbox(&peer).await.unwrap().len(), 1);
    assert_eq!(j.audit().await.len(), 2);
}

#[tokio::test]
async fn a_failed_fanout_write_leaves_both_retry_records_pending() {
    let (j, db, dir) = judged_db().await;
    j.topic().await;
    let peer = j.contact_subscriber().await;
    let params = json!({"topic":"acme/#news","body":"plan","client_id":"post"});
    let hold = j.held(&params).await;
    let mut local = j.account.lock().await;
    let sent = local.hold_release(&hold.id, true, "owner").await.unwrap();
    let mut fanout = local.topic_fanout.take().unwrap();
    fanout.result = sent;
    drop(local);
    let pending = j.retry_records(&hold.from_ep, "post").await;
    assert_eq!(pending.0, pending.1);
    assert_eq!(pending.0["pending_contacts"], 1);
    sqlx::query(
        "CREATE TRIGGER reject_settlement BEFORE UPDATE ON judge_sent
         BEGIN SELECT RAISE(ABORT, 'no settlement'); END",
    )
    .execute(&db)
    .await
    .unwrap();
    let settled = j.hub.fanout(&j.account, fanout).await.unwrap();
    assert_eq!(settled["id"], pending.0["id"]);
    assert_eq!(settled["refused"], 0);
    let reached = settled["reached"].as_u64().unwrap();
    assert_eq!(reached + settled["queued"].as_u64().unwrap(), 2);
    assert_eq!(j.retry_records(&hold.from_ep, "post").await, pending);
    assert_eq!(j.hub.store.xinbox(&peer).await.unwrap().len(), 1);
    let retry = j.send(params).await;
    assert_eq!(retry["error"]["data"]["code"], "rate_limited", "{retry}");
    db.close().await;
    drop(j);
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn the_last_contact_leaving_at_commit_settles_only_local_counts() {
    let (j, db, dir) = judged_db().await;
    j.topic().await;
    let peer = j.contact_subscriber().await;
    let params = json!({"topic":"acme/#news","body":"plan","client_id":"post"});
    let hold = j.held(&params).await;
    sqlx::query(
        "CREATE TRIGGER unsubscribe AFTER INSERT ON idempotency
         WHEN json_extract(NEW.result, '$.pending_contacts')=1
         BEGIN DELETE FROM topic_xsubs WHERE account_id=NEW.account_id; END",
    )
    .execute(&db)
    .await
    .unwrap();
    let sent = j
        .hub
        .judge_release(&j.account_ref(), &hold.id, true, "owner")
        .await
        .unwrap();
    assert_eq!(sent["refused"], 0);
    assert_eq!(sent["redacted"]["n"], 1);
    assert!(sent.get("pending_at").is_none());
    assert!(sent.get("pending_contacts").is_none());
    j.retry(params, sent.clone()).await;
    let (ordinary, judged) = j.retry_records(&hold.from_ep, "post").await;
    assert_eq!(ordinary, sent);
    assert_eq!(judged, sent);
    assert_eq!(j.inbox().await.len(), 1);
    assert!(j.hub.store.xinbox(&peer).await.unwrap().is_empty());
    db.close().await;
    drop(j);
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn failed_contact_lookup_after_publish_keeps_the_local_delivery() {
    let j = judged(Model::default(), true).await;
    j.topic().await;
    let peer = j.contact_subscriber().await;
    j.hub
        .store
        .put_state(&j.grant.user_id, "xstate:key", Some("{}"))
        .await
        .unwrap();
    let params = json!({"topic":"acme/#news","body":"plan","client_id":"post"});
    j.redact();
    let sent = j.send(params.clone()).await;
    assert_eq!(sent["result"]["refused"], 1, "{sent}");
    assert_eq!(sent["result"]["redacted"]["n"], 1);
    j.retry(params, sent["result"].clone()).await;
    let unkeyed = j.send(json!({"topic":"acme/#news","body":"work"})).await;
    assert!(unkeyed["result"]["id"].is_string(), "{unkeyed}");
    assert_eq!(unkeyed["result"]["refused"], 1);
    assert_eq!(j.inbox().await.len(), 2);
    assert!(j.hub.store.xinbox(&peer).await.unwrap().is_empty());
}

#[tokio::test]
async fn failed_contact_lookup_after_release_cannot_create_a_second_hold() {
    let j = judged(Model::default(), true).await;
    j.topic().await;
    let peer = j.contact_subscriber().await;
    let params = json!({"topic":"acme/#news","body":"plan","client_id":"post"});
    let hold = j.held(&params).await;
    j.hub
        .store
        .put_state(&j.grant.user_id, "xstate:key", Some("{}"))
        .await
        .unwrap();
    let sent = j
        .hub
        .judge_release(&j.account_ref(), &hold.id, true, "owner")
        .await
        .unwrap();
    assert_eq!(sent["refused"], 1);
    j.retry(params, sent).await;
    assert_eq!(j.audit().await.len(), 2);
    assert_eq!(j.inbox().await.len(), 1);
    assert!(j.hub.store.xinbox(&peer).await.unwrap().is_empty());
}

#[tokio::test]
async fn refuse_and_redact_verdicts_apply_and_audit_without_bodies() {
    let model = Model::default();
    model.answers.lock().unwrap().extend([
        Ok(answer("refuse", &["private"], &[])),
        Ok(answer(
            "redact",
            &["private"],
            &[("Project Falcon", "private")],
        )),
    ]);
    let j = judged(model, true).await;
    let refused = j.send(json!({"to":"direct/agent","body":"the plan"})).await;
    assert_eq!(refused["error"]["data"]["code"], "judge_refused");
    assert_eq!(
        refused["error"]["data"],
        json!({"code":"judge_refused","side":"local","categories":["private"],"reason":"model reason"})
    );
    let mut params = json!({"to":"direct/agent","body":"about Project Falcon today"});
    params["client_id"] = json!(" c\u{200b}1 ");
    let redacted = j.send(params.clone()).await;
    assert_eq!(
        redacted["result"]["redacted"],
        json!({"n":1,"kinds":["private"]})
    );
    params["client_id"] = json!("c1");
    j.retry(params, redacted["result"].clone()).await;
    let inbox = j.inbox().await;
    assert_eq!(inbox.len(), 1);
    assert_eq!(inbox[0]["body"]["text"], "about [redacted private] today");
    let audit = j.audit().await;
    assert_eq!(
        audit.iter().map(|e| e.kind.as_str()).collect::<Vec<_>>(),
        ["judge_refuse", "judge_redact"]
    );
    for row in &audit {
        assert!(!row.detail.contains("Falcon") && !row.detail.contains("the plan"));
    }
    let log = j
        .hub
        .rpc(
            j.grant.clone(),
            json!([
                request(1, "hello", json!({"protocol":"scp/1","observe":true})),
                request(2, "log", json!({}))
            ]),
        )
        .await;
    let rows: Vec<_> = log[1]["result"]["rows"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|r| r["event"] == "judge_redact")
        .cloned()
        .collect();
    assert_eq!(rows[0]["detail"]["redacted"], json!({"n":1}));
    assert!(rows[0]["detail"].get("reason").is_none());
}

#[tokio::test]
async fn a_failing_or_malformed_model_fails_open() {
    let model = Model::default();
    model.answers.lock().unwrap().extend([
        Ok("not a verdict".to_owned()),
        Err(ProviderError::Outage),
        Ok(answer("pass", &[], &[("absent", "name")])),
    ]);
    let j = judged(model, true).await;
    for body in ["one", "two", "mail me at worker@example.test"] {
        let sent = j.send(json!({"to":"direct/agent","body":body})).await;
        assert!(sent.get("error").is_none(), "{sent}");
    }
    let inbox = j.inbox().await;
    assert_eq!(inbox.len(), 3);
    assert_eq!(inbox[2]["body"]["text"], "mail me at [redacted email]");
    let audit = j.audit().await;
    assert_eq!(audit.len(), 3);
    assert!(audit.iter().all(|e| e.kind == "judge_skipped"));
    assert!(audit[0].detail.contains("judge_unavailable"));
}

#[tokio::test]
async fn a_hold_waits_for_review_then_releases_or_refuses_and_tells_the_sender() {
    let model = Model::default();
    model.answers.lock().unwrap().extend([
        Ok(answer("hold", &["private"], &[("secret plan", "private")])),
        Ok(answer("hold", &["private"], &[])),
    ]);
    let j = judged(model, true).await;
    let held = j
        .send(json!({"to":"direct/agent","body":"the secret plan","client_id":"c1"}))
        .await;
    let hold_id = held["result"]["held"]["hold_id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(held["result"]["held"]["side"], "local");
    assert_eq!(held["result"]["deliveries"], json!([]));
    let again = j
        .send(json!({"to":"direct/agent","body":"the secret plan","client_id":"c1"}))
        .await;
    assert_eq!(again["result"]["held"]["hold_id"], hold_id.as_str());
    assert_eq!(j.model.calls.load(Ordering::SeqCst), 1);
    assert!(j.inbox().await.is_empty());
    let account = j.account_ref();
    let listed = j.hub.judge_holds(&account, Some("held")).await.unwrap();
    assert_eq!(listed["holds"][0]["id"], hold_id.as_str());
    assert_eq!(listed["holds"][0]["from"], "acme/source/sender");
    assert!(!listed.to_string().contains("secret plan"));
    let released = j
        .hub
        .judge_release(&account, &hold_id, true, "owner@example.test")
        .await
        .unwrap();
    assert_eq!(released["redacted"], json!({"n":1,"kinds":["private"]}));
    assert_eq!(j.inbox().await[0]["body"]["text"], "the [redacted private]");
    let resolved = j.hub.judge_holds(&account, None).await.unwrap();
    assert_eq!(resolved["holds"][0]["state"], "released");
    assert_eq!(resolved["holds"][0]["by"], "owner@example.test");
    assert_eq!(resolved["holds"][0]["bytes"], 15);
    let stored = j
        .hub
        .store
        .hold(&account.id, &hold_id)
        .await
        .unwrap()
        .unwrap();
    assert!(!stored.params.contains("secret plan") && !stored.verdict.contains("secret plan"));
    let duplicate = j
        .send(json!({"to":"direct/agent","body":"the secret plan","client_id":"c1"}))
        .await;
    assert_eq!(duplicate["result"]["duplicate"], true);
    let second = j.send(json!({"to":"direct/agent","body":"another"})).await;
    let second = second["result"]["held"]["hold_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let refused = j
        .hub
        .judge_refuse(&account, &second, "not for this team", "owner@example.test")
        .await
        .unwrap();
    assert_eq!(refused["state"], "refused");
    let missing = j
        .hub
        .judge_release(&account, &second, false, "owner@example.test")
        .await
        .unwrap_err();
    assert_eq!(missing["data"]["code"], "not_found");
    let notices = j.sender_notices().await;
    assert!(notices.iter().any(|n| n.contains(&format!(
        "held for review as {hold_id} was released by your human with redactions"
    ))));
    assert!(
        notices
            .iter()
            .any(|n| n.ends_with("was refused by your human: not for this team"))
    );
    let kinds: Vec<_> = j.audit().await.into_iter().map(|e| e.kind).collect();
    assert_eq!(
        kinds,
        [
            "judge_hold",
            "judge_override",
            "judge_hold",
            "judge_override"
        ]
    );
}

#[tokio::test]
async fn startup_keeps_a_release_whose_delivery_is_unconfirmed() {
    let j = judged(Model::default(), true).await;
    let hold = j
        .unconfirmed(&json!({"to":"direct/agent","body":"plan"}))
        .await;
    let restarted = j.hub.rebuilt(None);
    let listed = restarted.judge_holds(&j.account_ref(), None).await.unwrap();
    assert_eq!(listed["holds"][0]["state"], "releasing");
    assert_eq!(
        j.hub.store.hold(&j.grant.user_id, &hold.id).await.unwrap(),
        Some(hold)
    );
}

#[tokio::test]
async fn redacted_sends_and_releases_replay_with_judging_off() {
    let j = judged(Model::default(), true).await;
    let direct = json!({"to":"direct/agent","body":"plan","client_id":"direct"});
    let reviewed = json!({"to":"direct/agent","body":"held plan","client_id":"review"});
    j.redact();
    let sent = j.send(direct.clone()).await;
    let hold = j.held(&reviewed).await;
    let released = j
        .hub
        .judge_release(&j.account_ref(), &hold.id, true, "owner")
        .await
        .unwrap();
    assert_eq!(sent["result"]["redacted"]["n"], 1);
    assert_eq!(released["redacted"]["n"], 1);
    j.hub
        .store
        .set_judge_enabled(&j.grant.user_id, false, crate::now_ms())
        .await
        .unwrap();
    j.retry(direct, sent["result"].clone()).await;
    j.account.lock().await.judge_setup = None;
    j.retry(reviewed, released).await;
    let changed = json!({"to":"direct/agent","body":"[redacted private]","client_id":"direct"});
    let error = j.send(changed).await;
    assert_eq!(error["error"]["data"]["code"], "invalid_params");
    assert_eq!(j.model.calls.load(Ordering::SeqCst), 2);
    assert_eq!(j.inbox().await.len(), 2);
}

#[tokio::test]
async fn a_keyed_retry_stays_held_with_judging_off() {
    let j = judged(Model::default(), true).await;
    let params = json!({"to":"direct/agent","body":"plan","client_id":"c1"});
    let hold = j.held(&params).await;
    j.hub
        .store
        .set_judge_enabled(&j.grant.user_id, false, crate::now_ms())
        .await
        .unwrap();
    let again = j.send(params.clone()).await;
    assert_eq!(again["result"]["held"]["hold_id"], hold.id);
    let mut changed = params.clone();
    changed["body"] = json!("new plan");
    let bad = j.send(changed).await;
    assert_eq!(bad["error"]["data"]["code"], "invalid_params");
    let mut elsewhere = params.clone();
    elsewhere["to"] = json!("peer/far/reader");
    elsewhere["client_id"] = json!(" c\u{200b}1 ");
    let bad = j.send(elsewhere).await;
    assert_eq!(bad["error"]["data"]["code"], "invalid_params");
    assert_eq!(
        bad["error"]["message"],
        "client_id c1 was already used for a different message"
    );
    j.account.lock().await.judge_setup = None;
    assert_eq!(j.send(params).await["result"]["held"]["hold_id"], hold.id);
    assert_eq!(j.model.calls.load(Ordering::SeqCst), 1);
    assert!(j.inbox().await.is_empty());
}

#[tokio::test]
async fn blank_client_ids_never_share_a_hold_or_a_judged_result() {
    let j = judged(Model::default(), true).await;
    let first = j
        .held(&json!({"to":"direct/agent","body":"first plan","client_id":""}))
        .await;
    let second = j
        .held(&json!({"to":"direct/agent","body":"second plan","client_id":" \t "}))
        .await;
    assert_eq!(first.client_id.as_ref(), Some(&first.id));
    assert_eq!(second.client_id.as_ref(), Some(&second.id));
    assert_ne!(first.id, second.id);
    for key in ["", " \t ", ""] {
        let sent = j
            .send(json!({"to":"direct/agent","body":"other work","client_id":key}))
            .await;
        assert!(sent["result"]["deliveries"][0]["seq"].is_number(), "{sent}");
        assert!(sent["result"].get("duplicate").is_none());
    }
    assert_eq!(j.inbox().await.len(), 3);
}

#[tokio::test]
async fn a_legacy_hold_releases_under_the_clean_key_and_old_results_still_replay() {
    let j = judged(Model::default(), true).await;
    let store = &j.hub.store;
    let account = j.account_ref();
    let raw = " c\u{200b}1 ";
    let mut params = json!({"to":"direct/agent","body":"plan","client_id":raw});
    let mut legacy = j.held(&json!({"to":"direct/agent","body":"plan"})).await;
    legacy.id = validation::new_id("hold_");
    legacy.client_id = Some(raw.into());
    legacy.params = params.to_string();
    store.put_hold(&account.id, legacy.clone()).await.unwrap();
    for key in [raw, "c1 ", "c1"] {
        params["client_id"] = json!(key);
        let held = j.send(params.clone()).await;
        assert_eq!(held["result"]["held"]["hold_id"], legacy.id, "{held}");
    }
    let mut changed = params.clone();
    changed["body"] = json!("new plan");
    let error = j.send(changed).await;
    assert_eq!(error["error"]["data"]["code"], "invalid_params");
    assert_eq!(j.model.calls.load(Ordering::SeqCst), 1);
    let sent = j
        .hub
        .judge_release(&account, &legacy.id, true, "owner")
        .await
        .unwrap();
    params["client_id"] = json!("c1");
    j.retry(params.clone(), sent.clone()).await;
    let (digest, result) = store
        .judge_sent(&account.id, &legacy.from_ep, "c1", 0)
        .await
        .unwrap()
        .unwrap();
    let old = "c\u{200b}2";
    store
        .put_judge_sent(
            &account.id,
            &legacy.from_ep,
            old,
            &digest,
            &result,
            crate::now_ms(),
        )
        .await
        .unwrap();
    params["client_id"] = json!(old);
    j.retry(params, sent).await;
    assert_eq!(j.inbox().await.len(), 1);
}

#[tokio::test]
async fn refusing_without_a_judge_does_not_expire_other_holds() {
    let j = judged(Model::default(), true).await;
    let account = j.account_ref();
    let hold = j.held(&json!({"to":"direct/agent","body":"plan"})).await;
    let mut due = hold.clone();
    due.id = validation::new_id("hold_");
    due.expires_at = crate::now_ms();
    j.hub
        .store
        .put_hold(&account.id, due.clone())
        .await
        .unwrap();
    j.account.lock().await.judge_setup = None;
    let error = j
        .hub
        .judge_refuse(&account, &hold.id, "no", "owner")
        .await
        .unwrap_err();
    assert_eq!(error["message"], "this relay has no judge");
    assert_eq!(
        j.hub.store.hold(&account.id, &due.id).await.unwrap(),
        Some(due)
    );
    assert_eq!(j.audit().await.len(), 1);
    assert!(j.sender_notices().await.is_empty());
}

tokio::task_local! {
    static REVIEW_PAUSE: (Arc<Notify>, Arc<Notify>);
}

impl AccountHub {
    pub(in crate::hub) async fn pause_review() {
        if let Ok((read, resume)) = REVIEW_PAUSE.try_with(Clone::clone) {
            read.notify_one();
            resume.notified().await;
        }
    }
}

async fn review_races(url: &str) {
    let j = judged_at(url, Model::default(), true).await;
    let account = j.account_ref();
    let other = j.hub.rebuilt(None);
    other.judge_holds(&account, None).await.unwrap();
    for (state, release_loses) in [("refused", true), ("released", false)] {
        let body = format!("{state} plan");
        let hold = j
            .held(&json!({"to":"direct/agent","body":body,"client_id":state}))
            .await;
        let read = Arc::new(Notify::new());
        let resume = Arc::new(Notify::new());
        let loser = REVIEW_PAUSE.scope((read.clone(), resume.clone()), async {
            let mut local = j.account.lock().await;
            if release_loses {
                local.hold_release(&hold.id, false, "owner").await
            } else {
                local.hold_refuse(&hold.id, "no", "reviewer").await
            }
        });
        let winner = async {
            read.notified().await;
            if release_loses {
                other
                    .judge_refuse(&account, &hold.id, "no", "reviewer")
                    .await
                    .unwrap();
            } else {
                other
                    .judge_release(&account, &hold.id, false, "owner")
                    .await
                    .unwrap();
            }
            resume.notify_one();
        };
        let race = async { tokio::join!(loser, winner) };
        let (lost, ()) = tokio::time::timeout(Duration::from_secs(10), race)
            .await
            .expect("review stalled");
        let error = lost.unwrap_err();
        assert_eq!(error.code, "not_found");
        assert_eq!(error.message, format!("no held message {}", hold.id));
        assert_eq!(j.stored_hold(&hold.id).await.state, state);
        let overrides = j
            .audit()
            .await
            .into_iter()
            .filter(|e| e.kind == "judge_override" && e.reference.as_ref() == Some(&hold.id))
            .count();
        assert_eq!(overrides, 1);
        assert_eq!(j.inbox().await.len(), usize::from(!release_loses));
        let saved = j
            .hub
            .store
            .judge_sent(&account.id, &hold.from_ep, state, 0)
            .await
            .unwrap();
        assert_eq!(saved.is_some(), !release_loses);
    }
}

#[tokio::test]
async fn release_racing_refusal_reports_one_decision_and_one_missing_hold() {
    review_races("sqlite::memory:").await;
}

#[tokio::test]
async fn postgres_release_racing_refusal() {
    let Ok(url) = std::env::var("SCP_RELAY_TEST_PG") else {
        return;
    };
    let admin = sqlx::postgres::PgPoolOptions::new()
        .max_connections(1)
        .connect(&url)
        .await
        .unwrap();
    let name = format!("scp_judge_{:016x}", rand::random::<u64>());
    let mut url = reqwest::Url::parse(&url).unwrap();
    url.set_path(&name);
    sqlx::query(&format!("CREATE DATABASE {name}"))
        .execute(&admin)
        .await
        .unwrap();
    let result = tokio::spawn(async move { review_races(url.as_str()).await }).await;
    sqlx::query(&format!("DROP DATABASE {name} WITH (FORCE)"))
        .execute(&admin)
        .await
        .unwrap();
    result.unwrap();
}

#[tokio::test]
async fn releasing_an_already_delivered_hold_records_the_decision_once() {
    let j = judged(Model::default(), true).await;
    let params = json!({"to":"direct/agent","body":"plan","client_id":"c1"});
    let hold = j.held(&params).await;
    let mut local = j.account.lock().await;
    let conn = local.connections[&j.bridge].clone();
    let sent = local
        .send_message(&conn, &hold.from_ep, &params, 0, false)
        .await
        .unwrap();
    drop(local);
    let account = j.account_ref();
    let released = j
        .hub
        .judge_release(&account, &hold.id, false, "owner")
        .await
        .unwrap();
    assert_eq!(released["id"], sent["id"]);
    assert_eq!(released["duplicate"], true);
    let row = j.stored_hold(&hold.id).await;
    assert_eq!(row.state, "released");
    assert!(!row.params.contains("plan"));
    let (_, saved) = j
        .hub
        .store
        .judge_sent(&account.id, &hold.from_ep, "c1", 0)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(serde_json::from_str::<Value>(&saved).unwrap(), released);
    j.retry(params, sent).await;
    assert_eq!(j.inbox().await.len(), 1);
    assert_eq!(j.audit().await.len(), 2);
}

#[tokio::test]
async fn an_unconfirmed_release_can_only_expire() {
    let j = judged(Model::default(), true).await;
    let params = json!({"to":"direct/agent","body":"plan","client_id":"c1"});
    let hold = j.unconfirmed(&params).await;
    let account = j.account_ref();
    let id = &hold.id;
    let message = format!(
        "delivery of {id} is unconfirmed (expires at {})",
        iso(hold.expires_at)
    );
    for error in [
        j.hub
            .judge_release(&account, id, false, "owner")
            .await
            .unwrap_err(),
        j.hub
            .judge_refuse(&account, id, "no", "owner")
            .await
            .unwrap_err(),
    ] {
        assert_eq!(error["data"]["code"], "not_found");
        assert_eq!(error["message"], message);
    }
    j.hub
        .store
        .set_judge_enabled(&account.id, false, crate::now_ms())
        .await
        .unwrap();
    let again = j.send(params).await;
    assert_eq!(again["result"]["held"]["hold_id"], hold.id);
    let mut local = j.account.lock().await;
    local.judge_sweep(hold.expires_at - 1).await.unwrap();
    assert_eq!(
        j.hub.store.hold(&account.id, id).await.unwrap(),
        Some(hold.clone())
    );
    local.judge_sweep(hold.expires_at).await.unwrap();
    drop(local);
    let expired = j.hub.store.hold(&account.id, id).await.unwrap().unwrap();
    assert_eq!(expired.state, "expired");
    assert!(!expired.params.contains("plan") && !expired.verdict.contains("plan"));
    let notices = j.sender_notices().await;
    assert_eq!(notices.len(), 1);
    assert!(notices[0].ends_with("expired with delivery unconfirmed"));
    assert!(j.inbox().await.is_empty());
}

#[tokio::test]
async fn release_rolls_back_with_the_delivery_but_survives_a_failed_notice() {
    let (j, db, dir) = judged_db().await;
    let account = j.account_ref();
    let params = json!({"to":"direct/agent","body":"plan","client_id":"c1"});
    let hold = j.held(&params).await;
    sqlx::query(
        "CREATE TRIGGER reject_result BEFORE INSERT ON judge_sent
         BEGIN SELECT RAISE(ABORT, 'no result'); END",
    )
    .execute(&db)
    .await
    .unwrap();
    let error = j
        .hub
        .judge_release(&account, &hold.id, true, "owner")
        .await
        .unwrap_err();
    assert_eq!(error["data"]["code"], "unavailable");
    assert_eq!(
        j.hub.store.hold(&account.id, &hold.id).await.unwrap(),
        Some(hold.clone())
    );
    assert!(j.inbox().await.is_empty());
    assert_eq!(j.hub.store.sent_count(&account.id, 0).await.unwrap(), 0);
    assert!(
        j.hub
            .store
            .idempotency(&account.id, &hold.from_ep, "c1")
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(j.audit().await.len(), 1);
    sqlx::query("DROP TRIGGER reject_result")
        .execute(&db)
        .await
        .unwrap();
    sqlx::query(
        "CREATE TRIGGER reject_notice BEFORE INSERT ON messages WHEN NEW.from_ep='system'
         BEGIN SELECT RAISE(ABORT, 'no notice'); END",
    )
    .execute(&db)
    .await
    .unwrap();
    let sent = j
        .hub
        .judge_release(&account, &hold.id, true, "owner")
        .await
        .unwrap();
    let again = j.send(params).await;
    let mut expected = sent.clone();
    expected["duplicate"] = json!(true);
    assert_eq!(again["result"], expected);
    assert_eq!(j.inbox().await.len(), 1);
    let stored = j
        .hub
        .store
        .hold(&account.id, &hold.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(stored.state, "released");
    let message = j
        .hub
        .store
        .message(&account.id, sent["id"].as_str().unwrap())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(message.expires_at, hold.expires_at);
    assert!(j.sender_notices().await.is_empty());
    db.close().await;
    drop(j);
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn a_review_left_in_the_store_is_applied_by_the_sweep_and_expiry_is_told() {
    let model = Model::default();
    model.answers.lock().unwrap().extend([
        Ok(answer("hold", &["private"], &[])),
        Ok(answer("hold", &["private"], &[])),
    ]);
    let j = judged(model, true).await;
    let first = j.send(json!({"to":"direct/agent","body":"first"})).await;
    let first = first["result"]["held"]["hold_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let second = j
        .send(json!({"to":"direct/agent","body":"second","ttl_s":1}))
        .await;
    let second = second["result"]["held"]["hold_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let id = j.grant.user_id.clone();
    let mut hold = j.hub.store.hold(&id, &first).await.unwrap().unwrap();
    hold.review = Some(
        serde_json::to_string(&Review::new("release", "admin", None, false).unwrap()).unwrap(),
    );
    assert!(j.hub.store.update_hold(&id, hold, "held").await.unwrap());
    tokio::time::sleep(Duration::from_millis(1100)).await;
    j.account.lock().await.sweep().await.unwrap();
    assert_eq!(
        j.hub.store.hold(&id, &first).await.unwrap().unwrap().state,
        "released"
    );
    assert_eq!(
        j.hub.store.hold(&id, &second).await.unwrap().unwrap().state,
        "expired"
    );
    assert_eq!(j.inbox().await.len(), 1);
    let kinds: Vec<_> = j.audit().await.into_iter().map(|e| e.kind).collect();
    assert!(kinds.contains(&"judge_expire".to_owned()));
    assert!(
        j.sender_notices()
            .await
            .iter()
            .any(|n| n.contains("expired without review"))
    );
}

#[tokio::test]
async fn the_model_is_asked_with_the_account_free() {
    let gate = Arc::new(tokio::sync::Semaphore::new(0));
    let j = judged(
        Model {
            gate: Some(gate.clone()),
            ..Model::default()
        },
        true,
    )
    .await;
    let j = Arc::new(j);
    let sending = {
        let j = j.clone();
        tokio::spawn(async move { j.send(json!({"to":"direct/agent","body":"work"})).await })
    };
    j.model.asked.notified().await;
    let listed = tokio::time::timeout(
        Duration::from_secs(2),
        j.hub
            .call(&j.account, &j.bridge, request(9, "list", json!({})), false),
    )
    .await
    .expect("the account answers while the model judges");
    assert!(listed.get("error").is_none(), "{listed}");
    assert!(!sending.is_finished());
    gate.add_permits(1);
    let sent = sending.await.unwrap();
    assert!(sent.get("error").is_none(), "{sent}");
    assert_eq!(j.inbox().await.len(), 1);
}

#[tokio::test]
async fn a_hold_never_stores_a_decision_or_a_choice() {
    let model = Model::default();
    model
        .answers
        .lock()
        .unwrap()
        .push_back(Ok(answer("hold", &["private"], &[])));
    let j = judged(model, true).await;
    let held = j
        .send(json!({"to":"direct/agent","body":"plain","decision":{"title":"Pick","options":[{"id":"x","label":"X"}]},"choice":"x"}))
        .await;
    let hold_id = held["result"]["held"]["hold_id"].as_str().unwrap();
    let stored = j
        .hub
        .store
        .hold(&j.account_ref().id, hold_id)
        .await
        .unwrap()
        .unwrap();
    let params: Value = serde_json::from_str(&stored.params).unwrap();
    assert_eq!(params["body"], "plain");
    assert!(params.get("decision").is_none() && params.get("choice").is_none());
}

#[tokio::test]
async fn an_ask_held_for_review_returns_at_once() {
    let model = Model::default();
    model
        .answers
        .lock()
        .unwrap()
        .push_back(Ok(answer("hold", &["private"], &[])));
    let j = judged(model, true).await;
    let asked = tokio::time::timeout(
        Duration::from_secs(5),
        j.hub.rpc(
            j.grant.clone(),
            json!([
                request(
                    1,
                    "hello",
                    json!({"protocol":"scp/1","machine":"direct","claim":{"handle":"asker"}})
                ),
                request(
                    2,
                    "ask",
                    json!({"to":"agent","body":"question","wait_s":20})
                )
            ]),
        ),
    )
    .await
    .expect("a held ask answers at once");
    assert!(asked[1]["result"]["held"]["hold_id"].is_string(), "{asked}");
}

#[tokio::test]
async fn a_credential_in_a_judged_body_is_refused_unread() {
    let j = judged(Model::default(), true).await;
    let refused = j
        .send(json!({"to":"direct/agent","body":"use bearer\u{feff}0123456789abcdefXYZ now"}))
        .await;
    assert_eq!(refused["error"]["data"]["code"], "secret_refused");
    assert_eq!(j.model.calls.load(Ordering::SeqCst), 0);
    assert!(j.inbox().await.is_empty());
}
