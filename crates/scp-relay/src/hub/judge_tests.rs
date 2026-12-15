use super::*;
use scp_core::judge::provider::{JudgeClient, ProviderError};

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
async fn judged_at(url: &str, model: Model, enabled: bool) -> Judged {
    let store = scp_relay_store::connect(url).await.unwrap();
    crate::admin::account(store.as_ref(), "acme").await.unwrap();
    let (a, m) = crate::admin::member(store.as_ref(), "acme", "member", None, None)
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
    if enabled {
        store
            .set_judge_enabled(&a.id, true, crate::now_ms())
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
    let grant = crate::http::grant(&identity);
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
    let (account, bridge, _rx) = bridge(&hub, &grant, "source").await;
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
    async fn held(&self, params: &Value) -> scp_relay_store::Hold {
        self.model.answers.lock().unwrap().push_back(Ok(answer(
            "hold",
            &["private"],
            &[("plan", "private")],
        )));
        let sent = self.send(params.clone()).await;
        let id = sent["result"]["held"]["hold_id"].as_str().unwrap();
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
        self.hub
            .call(
                &self.account,
                &self.bridge,
                request(3, "forward", json!({"from":"sender","params":params})),
                false,
            )
            .await
    }
    async fn inbox(&self) -> Vec<Value> {
        let inbox = self
            .hub
            .rpc(
                self.grant.clone(),
                json!([
                    request(
                        1,
                        "hello",
                        json!({"protocol":"scp/1","machine":"direct","resume":self.agent})
                    ),
                    request(2, "inbox", json!({}))
                ]),
            )
            .await;
        inbox[1]["result"]["messages"]
            .as_array()
            .cloned()
            .unwrap_or_default()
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
    let redacted = j
        .send(json!({"to":"direct/agent","body":"about Project Falcon today"}))
        .await;
    assert_eq!(
        redacted["result"]["redacted"],
        json!({"n":1,"kinds":["private"]})
    );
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
    let bad = j.send(elsewhere).await;
    assert_eq!(bad["error"]["data"]["code"], "invalid_params");
    j.account.lock().await.judge_setup = None;
    assert_eq!(j.send(params).await["result"]["held"]["hold_id"], hold.id);
    assert_eq!(j.model.calls.load(Ordering::SeqCst), 1);
    assert!(j.inbox().await.is_empty());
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
    let dir = std::env::temp_dir().join(crate::random("scp-judge-"));
    std::fs::create_dir_all(&dir).unwrap();
    let url = format!("sqlite://{}", dir.join("relay.db").display());
    let j = judged_at(&url, Model::default(), true).await;
    let db = sqlx::SqlitePool::connect(&url).await.unwrap();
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
