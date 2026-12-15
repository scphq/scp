use super::*;

pub(in crate::hub) async fn fixture() -> (Arc<Hub>, Grant) {
    fixture_limits(&[]).await
}
pub(in crate::hub) async fn fixture_limits(overrides: &[&str]) -> (Arc<Hub>, Grant) {
    fixture_judged(overrides, None).await
}
pub(in crate::hub) async fn fixture_judged(
    overrides: &[&str],
    judge: Option<JudgeSetup>,
) -> (Arc<Hub>, Grant) {
    let mut limits = crate::http::Limits::default();
    for raw in overrides {
        limits.apply(raw).unwrap();
    }
    fixture_at("sqlite::memory:", limits, judge).await
}
/// A hub on the relay store at `url`, with the objectives backend beside it.
pub(in crate::hub) async fn fixture_at(
    url: &str,
    limits: crate::http::Limits,
    judge: Option<JudgeSetup>,
) -> (Arc<Hub>, Grant) {
    let store = scp_relay_store::connect(url).await.unwrap();
    crate::admin::account(store.as_ref(), "acme").await.unwrap();
    let a = store.account("acme").await.unwrap().unwrap();
    let m = store
        .ensure_member(
            scp_relay_store::Member {
                id: "member".into(),
                account_id: a.id.clone(),
                name: "member".into(),
                email: None,
                role: Role::Member,
                created_at: crate::now_ms(),
            },
            true,
        )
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
    (
        Arc::new(
            Hub::new(store, limits)
                .with_judge(judge)
                .with_objectives(ObjBackend::beside(url)),
        ),
        crate::http::grant(&identity),
    )
}
pub(in crate::hub) async fn serve_socket(
    hub: &Arc<Hub>,
    g: &Grant,
    capacity: usize,
) -> (
    WebSocketStream<tokio::io::DuplexStream>,
    tokio::task::JoinHandle<()>,
) {
    use tokio_tungstenite::tungstenite::protocol::Role;
    let (near, far) = tokio::io::duplex(capacity);
    let served = WebSocketStream::from_raw_socket(near, Role::Server, None).await;
    let client = WebSocketStream::from_raw_socket(far, Role::Client, None).await;
    let request = crate::AuthRequest {
        method: axum::http::Method::GET,
        path: "/".into(),
        headers: axum::http::HeaderMap::new(),
        peer: "127.0.0.1:1".parse().unwrap(),
        tls_client_cert_der: None,
    };
    let serving = tokio::spawn(hub.clone().websocket(
        g.clone(),
        served,
        262_144,
        300_000,
        crate::AuthChain(Vec::new()),
        request,
    ));
    (client, serving)
}

pub(in crate::hub) fn request(id: i64, method: &str, params: Value) -> Value {
    json!({"id":id,"method":method,"params":params})
}
async fn observer(hub: &Hub, grant: &Grant, method: &str, params: Value) -> Value {
    let responses = hub
        .rpc(
            grant.clone(),
            json!([
                request(1, "hello", json!({"protocol":"scp/1","observe":true})),
                request(2, method, params)
            ]),
        )
        .await;
    responses[1].clone()
}
pub(in crate::hub) async fn bridge(
    hub: &Hub,
    g: &Grant,
    machine: &str,
) -> (Arc<Mutex<AccountHub>>, String, mpsc::Receiver<String>) {
    bridge_with_topics(hub, g, machine, false).await
}
async fn bridge_with_topics(
    hub: &Hub,
    g: &Grant,
    machine: &str,
    topics: bool,
) -> (Arc<Mutex<AccountHub>>, String, mpsc::Receiver<String>) {
    let mut params = json!({"protocol":"scp/1","bridge":true,"machine":machine});
    if topics {
        params["topics"] = json!(true);
    }
    session(hub, g, params).await
}
async fn session(
    hub: &Hub,
    g: &Grant,
    hello: Value,
) -> (Arc<Mutex<AccountHub>>, String, mpsc::Receiver<String>) {
    let account = hub.account(g).await;
    let id = crate::random("socket_");
    let (texts, rx) = mpsc::channel(1024);
    let (close, _) = watch::channel(None);
    account.lock().await.connections.insert(
        id.clone(),
        Connection {
            grant: Some(g.clone()),
            socket: Some(SocketHandle { texts, close }),
            ..Connection::default()
        },
    );
    let result = hub
        .call(&account, &id, request(1, "hello", hello), false)
        .await;
    assert!(result.get("error").is_none(), "{result}");
    (account, id, rx)
}
pub(in crate::hub) fn view(name: &str) -> Value {
    json!({"address":format!("local/{name}"),"kind":"agent","presence":"online","harness":"cli","tree":name,"parent_ep":null,"depth":0})
}
#[tokio::test]
async fn claim_resume_long_poll_and_deduplication() {
    let (hub, g) = fixture().await;
    let claimed = hub
        .rpc(
            g.clone(),
            request(
                1,
                "hello",
                json!({"protocol":"scp/1","machine":"direct","claim":{"handle":"agent"}}),
            ),
        )
        .await;
    let token = claimed["result"]["token"].clone();
    let endpoint = claimed["result"]["endpoint"]["id"].clone();
    let waiting = {
        let hub = hub.clone();
        let g = g.clone();
        let token = token.clone();
        tokio::spawn(async move {
            hub.rpc(
                g,
                json!([
                    request(
                        1,
                        "hello",
                        json!({"protocol":"scp/1","machine":"direct","resume":token})
                    ),
                    request(2, "inbox", json!({"wait_s":2}))
                ]),
            )
            .await
        })
    };
    tokio::time::sleep(Duration::from_millis(50)).await;
    let (account, id, _rx) = bridge(&hub, &g, "source").await;
    let mirror = hub
        .call(
            &account,
            &id,
            request(
                2,
                "mirror",
                json!({"endpoints":[view("sender")],"full":true}),
            ),
            false,
        )
        .await;
    assert_eq!(mirror["result"]["changed"], 1);
    let send = request(
        3,
        "forward",
        json!({"from":"sender","params":{"to":"direct/agent","body":"hello","client_id":"stable"}}),
    );
    let sent = hub.call(&account, &id, send.clone(), false).await;
    assert!(sent.get("error").is_none(), "{sent}");
    let log = observer(&hub, &g, "log", json!({})).await;
    assert_eq!(
        log["result"]["rows"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["ref"] == sent["result"]["id"])
            .unwrap()["endpoint"],
        "acme/source/sender"
    );
    let inbox = waiting.await.unwrap();
    assert_eq!(inbox[0]["result"]["endpoint"]["id"], endpoint);
    assert_eq!(
        inbox[1]["result"]["messages"][0]["id"],
        sent["result"]["id"]
    );
    let duplicate = hub.call(&account, &id, send, false).await;
    assert_eq!(duplicate["result"]["duplicate"], true);
    assert_eq!(duplicate["result"]["id"], sent["result"]["id"]);
    let inbox = hub
        .rpc(
            g.clone(),
            json!([
                request(
                    1,
                    "hello",
                    json!({"protocol":"scp/1","machine":"direct","resume":token})
                ),
                request(2, "inbox", json!({}))
            ]),
        )
        .await;
    assert_eq!(inbox[1]["result"]["messages"].as_array().unwrap().len(), 1);
    let conflict=hub.call(&account,&id,request(4,"forward",json!({"from":"sender","params":{"to":"direct/agent","body":"different","client_id":"stable"}})),false).await;
    assert_eq!(conflict["error"]["data"]["code"], "invalid_params");
    account
        .lock()
        .await
        .limits
        .apply_json(r#"{"hopMax":64}"#)
        .unwrap();
    let hop=hub.call(&account,&id,request(5,"forward",json!({"from":"sender","hop_floor":65,"params":{"to":"direct/agent","body":"loop"}})),false).await;
    assert_eq!(hop["error"]["data"]["code"], "loop_guard");
}
#[tokio::test]
async fn mirror_sync_rename_placement_and_scope_caps() {
    let (hub, g) = fixture().await;
    let (account, id, _rx) = bridge(&hub, &g, "host").await;
    let call = |id, params| request(id, "mirror", params);
    let result = hub
        .call(
            &account,
            &id,
            call(
                2,
                json!({"endpoints":[view("old"),view("other")],"full":true}),
            ),
            false,
        )
        .await;
    assert_eq!(result["result"]["changed"], 2);
    let mut renamed_view = view("new");
    renamed_view["was"] = json!("old");
    let renamed = hub
        .call(
            &account,
            &id,
            call(3, json!({"endpoints":[renamed_view]})),
            false,
        )
        .await;
    assert!(renamed.get("error").is_none());
    let root = json!({"address":"local/root","kind":"agent","presence":"online","parent_ep":null,"depth":0});
    let child = json!({"address":"local/child","kind":"agent","presence":"online","parent_ep":"root","depth":15,"tree":"fake"});
    hub.call(
        &account,
        &id,
        call(
            4,
            json!({"endpoints":[child,root],"sync":{"id":"sync","part":1,"parts":2}}),
        ),
        false,
    )
    .await;
    hub.call(
        &account,
        &id,
        call(
            5,
            json!({"endpoints":[],"sync":{"id":"sync","part":2,"parts":2}}),
        ),
        false,
    )
    .await;
    let listed = observer(&hub, &g, "list", json!({"all":true})).await;
    let endpoints = listed["result"]["endpoints"].as_array().unwrap();
    let child = endpoints
        .iter()
        .find(|e| e["address"] == "acme/host/child")
        .unwrap();
    assert_eq!(child["depth"], 1);
    assert_eq!(child["tree"], "root");
    assert!(!endpoints.iter().any(|e| e["address"] == "acme/host/old"));
    assert_eq!(
        endpoints
            .iter()
            .find(|e| e["address"] == "acme/host/other")
            .unwrap()["presence"],
        "offline"
    );
    let secret=hub.call(&account,&id,call(6,json!({"endpoints":[{"address":"local/secret","kind":"agent","model":format!("kre_{}","a".repeat(64))}]})),false).await;
    assert_eq!(secret["error"]["data"]["code"], "secret_refused");
    let invalid = hub
        .call(
            &account,
            &id,
            call(
                7,
                json!({"endpoints":[{"address":"local/bad","kind":"agent","caps":[]}]}),
            ),
            false,
        )
        .await;
    assert_eq!(invalid["error"]["data"]["code"], "invalid_params");
    account.lock().await.closed(&id, false).await;
}
#[tokio::test]
async fn scoped_admission_and_thread_membership() {
    let (hub, g) = fixture().await;
    let (account, a, _) = bridge(&hub, &g, "source").await;
    let (_, b, _) = bridge(&hub, &g, "sink").await;
    hub.call(
        &account,
        &a,
        request(2, "mirror", json!({"endpoints":[view("sender")]})),
        false,
    )
    .await;
    let mut target = view("target");
    target["rules"] = json!({"in":[]});
    hub.call(
        &account,
        &b,
        request(2, "mirror", json!({"endpoints":[target]})),
        false,
    )
    .await;
    let send = request(
        3,
        "forward",
        json!({"from":"sender","params":{"to":"sink/target","body":"blocked"}}),
    );
    assert_eq!(
        hub.call(&account, &a, send.clone(), false).await["error"]["data"]["code"],
        "not_found"
    );
    let mut target = view("target");
    target["rules"] = json!({"in":["machine:source"]});
    hub.call(
        &account,
        &b,
        request(3, "mirror", json!({"endpoints":[target]})),
        false,
    )
    .await;
    let sent = hub.call(&account, &a, send, false).await;
    assert!(sent.get("error").is_none(), "{sent}");
    let mut stranger = view("stranger");
    stranger["rules"] = Value::Null;
    hub.call(
        &account,
        &b,
        request(4, "mirror", json!({"endpoints":[stranger]})),
        false,
    )
    .await;
    let result=hub.call(&account,&b,request(5,"forward",json!({"from":"stranger","params":{"to":"source/sender","body":"intrude","thread":sent["result"]["thread"]}})),false).await;
    assert_eq!(result["error"]["data"]["code"], "not_found");
}

#[tokio::test]
async fn periodic_expiry_releases_idle_clients_and_preserves_bridges() {
    let (hub, g) = fixture().await;
    let account = hub.account(&g).await;
    account
        .lock()
        .await
        .limits
        .apply("clientMachineIdleS=1")
        .unwrap();
    hub.rpc(
        g.clone(),
        request(
            1,
            "hello",
            json!({"protocol":"scp/1","machine":"idle","claim":{"handle":"agent"}}),
        ),
    )
    .await;
    let (_, bridge_id, _) = bridge(&hub, &g, "durable").await;
    account.lock().await.closed(&bridge_id, false).await;
    tokio::time::sleep(Duration::from_millis(1100)).await;
    hub.maintain_once(None).await;
    let machines = observer(&hub, &g, "machines", json!({})).await;
    let machines = machines["result"]["machines"].as_array().unwrap();
    assert!(
        !machines.iter().any(|m| m["name"] == "idle"),
        "{machines:?}"
    );
    assert!(machines.iter().any(|m| m["name"] == "durable"));
}

#[tokio::test]
async fn out_of_order_sync_parts_only_apply_deltas() {
    let (hub, g) = fixture().await;
    let (account, id, _) = bridge(&hub, &g, "host").await;
    hub.call(
        &account,
        &id,
        request(2, "mirror", json!({"endpoints":[view("keep")],"full":true})),
        false,
    )
    .await;
    for (n, part) in [1, 3, 1, 2, 3].into_iter().enumerate() {
        let result = hub
            .call(
                &account,
                &id,
                request(
                    n as i64 + 3,
                    "mirror",
                    json!({"endpoints":[view("new")],"sync":{"id":"broken","part":part,"parts":3}}),
                ),
                false,
            )
            .await;
        assert!(result.get("error").is_none(), "{result}");
    }
    let listed = observer(&hub, &g, "list", json!({"all":true})).await;
    assert_eq!(
        listed["result"]["endpoints"]
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["address"] == "acme/host/keep")
            .unwrap()["presence"],
        "online"
    );
}

#[tokio::test]
async fn subscribe_pages_and_acknowledgements_share_a_durable_cursor() {
    let (hub, g) = fixture().await;
    let (account, id, _rx) = bridge(&hub, &g, "host").await;
    hub.call(
        &account,
        &id,
        request(2, "mirror", json!({"endpoints":[view("agent")]})),
        false,
    )
    .await;
    let endpoint = account
        .lock()
        .await
        .endpoints()
        .await
        .unwrap()
        .into_iter()
        .find(|e| e.handle == "agent")
        .unwrap();
    let store = account.lock().await.store.clone();
    let now = crate::now_ms();
    for n in 0..201 {
        let message_id = format!("msg_{n:016x}");
        let envelope = json!({"id":message_id,"thread":"thr_queue","reply_to":null,"kind":"message","from":{"address":"acme/source/sender","endpoint":"sender","user":"acme","auth":"account","claims":{"harness":"cli","model":null}},"to":"host/agent","body":{"text":"queued","mime":"text/markdown"},"attachments":[],"data_class":"public","hop":0,"created_at":iso(now),"expires_at":iso(now+60000)});
        store
            .store_message(
                &g.user_id,
                scp_relay_store::Message {
                    id: message_id,
                    thread: "thr_queue".into(),
                    reply_to: None,
                    kind: "message".into(),
                    from_ep: "sender".into(),
                    to_addr: "host/agent".into(),
                    created_at: now,
                    expires_at: now + 60000,
                    envelope: envelope.to_string(),
                },
                vec![scp_relay_store::NewDelivery {
                    endpoint: endpoint.id.clone(),
                    expires_at: now + 60000,
                    state: "{}".into(),
                }],
                None,
            )
            .await
            .unwrap();
    }
    let (texts, mut replay_rx) = mpsc::channel(32);
    let mut hub_state = account.lock().await;
    let socket = hub_state
        .connections
        .get_mut(&id)
        .unwrap()
        .socket
        .as_mut()
        .unwrap();
    socket.texts = texts;
    let closing = socket.close.subscribe();
    drop(hub_state);
    let replay = hub.call(
        &account,
        &id,
        request(3, "subscribe", json!({"after":0})),
        false,
    );
    let drain = async {
        let mut seqs = Vec::new();
        while seqs.len() < 201 {
            let frame = replay_rx.recv().await.unwrap();
            let frame: Value = serde_json::from_str(&frame).unwrap();
            assert_eq!(frame["method"], "deliver");
            seqs.push(frame["params"]["seq"].as_i64().unwrap());
        }
        seqs
    };
    let (replay, seqs) = tokio::time::timeout(Duration::from_secs(10), async {
        tokio::join!(replay, drain)
    })
    .await
    .unwrap();
    assert_eq!(replay["result"]["replayed"], 201);
    assert!(closing.borrow().is_none());
    assert_eq!(seqs.len(), 201);
    assert!(seqs.windows(2).all(|w| w[0] < w[1]));
    for page in seqs.chunks(100) {
        let ack = hub
            .call(
                &account,
                &id,
                request(4, "ack", json!({"seqs":page})),
                false,
            )
            .await;
        assert_eq!(ack["result"]["acked"], page.len());
    }
    let replay = hub
        .call(
            &account,
            &id,
            request(5, "subscribe", json!({"after":0})),
            false,
        )
        .await;
    assert_eq!(replay["result"]["replayed"], 0);
}

#[tokio::test]
async fn objectives_claim_member_survives_join_resume_and_leave() {
    let (hub, g) = fixture().await;
    let claim = json!({"protocol":"scp/1","machine":"desk","claim":{"handle":"lead","exact":true}});
    let issued = hub.rpc(g.clone(), request(1, "hello", claim.clone())).await;
    let view = &issued["result"]["endpoint"];
    let id = view["id"].as_str().unwrap();
    assert!(!view.to_string().contains(&g.actor_id));
    let next = Grant {
        actor_id: "another".into(),
        ..g.clone()
    };
    let resume = json!({"protocol":"scp/1","machine":"desk","resume":issued["result"]["token"]});
    let (account, resumed, _rx) = session(&hub, &next, resume).await;
    let (_, joined, _joined_rx) = session(&hub, &next, claim.clone()).await;
    account.lock().await.closed(&joined, false).await;
    let left = hub
        .execute(&account, &resumed, "leave", &json!({}))
        .await
        .unwrap();
    assert_eq!(left["id"], id);
    assert_eq!(
        hub.store.claim_member(&g.user_id, id).await.unwrap(),
        Some(g.actor_id)
    );
    let fresh = hub.rpc(next.clone(), request(2, "hello", claim)).await;
    assert_eq!(fresh["result"]["endpoint"]["id"], id);
    assert!(fresh["result"]["token"].is_string());
    assert_eq!(
        hub.store.claim_member(&g.user_id, id).await.unwrap(),
        Some(next.actor_id)
    );
}

#[tokio::test]
async fn objectives_adoption_on_hello() {
    check_adoption("hello").await;
}

#[tokio::test]
async fn objectives_adoption_on_disconnect() {
    check_adoption("disconnect").await;
}

#[tokio::test]
async fn objectives_adoption_on_first_mirror_after_leave() {
    check_adoption("leave").await;
}

async fn mail_space(hub: &Hub, g: &Grant, access: &str) -> String {
    let hello = json!({"protocol":"scp/1","machine":"source","human":true,"tty":true});
    let (account, owner, _rx) = session(hub, g, hello).await;
    hub.execute(
        &account,
        &owner,
        "obj_space_create",
        &json!({"slug":"work","key":"WORK","access":access}),
    )
    .await
    .unwrap();
    owner
}

#[tokio::test]
async fn undeclared_store_logs_once_and_keeps_objectives_mail_for_replay() {
    #[derive(Clone, Default)]
    struct Log(Arc<std::sync::Mutex<Vec<u8>>>);
    impl std::io::Write for Log {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    let (sqlite, g) = fixture().await;
    let store = Arc::new(undeclared_store::UndeclaredStore(sqlite.store.clone()));
    let log = Log::default();
    let writer = log.clone();
    let subscriber = tracing_subscriber::fmt()
        .without_time()
        .with_ansi(false)
        .with_writer(move || writer.clone())
        .finish();
    let hub = tracing::subscriber::with_default(subscriber, || {
        crate::http::AppState::new(store.clone(), String::new(), crate::http::Limits::default())
            .with_objectives(ObjBackend::Memory)
            .with_topics(true)
            .with_judge(None)
            .hub
    });
    let startup = String::from_utf8(log.0.lock().unwrap().clone()).unwrap();
    assert_eq!(startup.matches("ERROR").count(), 1, "{startup}");
    assert!(startup.contains("supports_objective_mail"), "{startup}");
    assert!(startup.contains("objectives mail") && startup.contains("withheld"));

    let hello = json!({"protocol":"scp/1","machine":"desk","claim":{"handle":"lead"}});
    let (account, direct, _rx) = session(&hub, &g, hello).await;
    let owner = mail_space(&hub, &g, "private").await;
    let call = async |socket: &str, method: &str, p: Value| {
        hub.execute(&account, socket, method, &p).await.unwrap()
    };
    let principal = format!("{}/desk/lead", g.account);
    let grant = json!({"space":"work","principal":principal,"role":"member"});
    call(&owner, "obj_space_member", grant.clone()).await;
    let item = call(
        &owner,
        "obj_create",
        json!({"space":"work","kind":"issue","title":"Private","agent":principal}),
    )
    .await;
    let ask = call(
        &owner,
        "obj_ask",
        json!({"item":item["id"],"text":"Ready?"}),
    )
    .await;
    let endpoint = item["agent"].as_str().unwrap();
    let queued = store.deliveries(&g.user_id, endpoint, 0).await.unwrap();
    assert_eq!(queued.len(), 2);
    assert_eq!(ask["message"], queued[1].message_id);
    assert_eq!(
        call(&direct, "inbox", json!({})).await["messages"],
        json!([])
    );
    let peek = call(&direct, "message", json!({"id":ask["message"]})).await;
    assert!(peek["message"].is_null());
    assert_eq!(
        store.deliveries(&g.user_id, endpoint, 0).await.unwrap(),
        queued
    );

    let ordinary = call(
        &owner,
        "send",
        json!({"to":principal,"body":"Hello","thread":"chat:ordinary"}),
    )
    .await;
    assert!(ordinary["id"].is_string(), "{ordinary}");
    let inbox = call(&direct, "inbox", json!({"limit":1})).await;
    assert_eq!(inbox["messages"][0]["id"], ordinary["id"]);

    let reply = json!({"kind":"reply","thread":format!("obj:{}", item["id"].as_str().unwrap())});
    let visible = async || {
        let local = account.lock().await;
        obj::MailAccess::default()
            .can_receive(&local, endpoint, &reply)
            .await
            .unwrap()
    };
    assert!(visible().await);
    call(
        &owner,
        "obj_space_member",
        json!({"space":"work","principal":principal,"remove":true}),
    )
    .await;
    assert!(!visible().await);
    call(&owner, "obj_space_member", grant).await;
    account.lock().await.store = sqlite.store.clone();
    let replay = call(&direct, "inbox", json!({})).await;
    for (i, delivery) in queued.iter().enumerate() {
        assert_eq!(replay["messages"][i]["id"], delivery.message_id);
    }
}

#[tokio::test]
async fn carried_mail_follows_a_legacy_binding_until_it_changes() {
    let (hub, g) = fixture().await;
    let hello = json!({"protocol":"scp/1","machine":"desk","claim":{"handle":"lead"}});
    let (_account, _direct, _rx) = session(&hub, &g, hello).await;
    let store = hub.store.as_ref();
    let a = &g.user_id;
    let row = store.endpoints(a, Some("desk")).await.unwrap().remove(0);
    store.remove_endpoint(a, &row.id).await.unwrap();
    store.put_endpoint(a, row.clone()).await.unwrap();
    let mut machine = store.machines(a).await.unwrap().remove(0);
    let read = async |m: &scp_relay_store::Machine| {
        obj_host::MailHolder::read(Some(store), a, &row, std::slice::from_ref(m))
            .await
            .unwrap()
    };
    machine.binding = None;
    let legacy = read(&machine).await;
    assert!(legacy.matches(&read(&machine).await));
    machine.binding = Some("first".into());
    let bound = read(&machine).await;
    assert!(legacy.matches(&bound));
    machine.token_id = "other".into();
    let changed = read(&machine).await;
    assert!(!legacy.matches(&changed));
    assert!(!bound.matches(&changed));
    machine.token_id.clone_from(&g.token_id);
    machine.binding = Some("second".into());
    assert!(!bound.matches(&read(&machine).await));
    machine.created_at += 1;
    assert!(!legacy.matches(&read(&machine).await));
}

#[tokio::test]
async fn objectives_replay_holds_hidden_mail_until_access_returns() {
    let (hub, g) = fixture().await;
    let hello = json!({"protocol":"scp/1","machine":"desk","claim":{"handle":"lead"}});
    let (account, direct, _rx) = session(&hub, &g, hello).await;
    let principal = format!("{}/desk/lead", g.account);
    let owner = mail_space(&hub, &g, "private").await;
    let call = async |socket: &str, method: &str, p: Value| {
        hub.execute(&account, socket, method, &p).await.unwrap()
    };
    let grant = json!({"space":"work","principal":principal,"role":"member"});
    call(&owner, "obj_space_member", grant.clone()).await;
    call(
        &owner,
        "obj_create",
        json!({"space":"work","kind":"issue","title":"Private","agent":principal}),
    )
    .await;
    let id = call(&direct, "inbox", json!({})).await["messages"][0]["id"].clone();
    assert!(id.is_string());
    call(
        &owner,
        "obj_space_member",
        json!({"space":"work","principal":principal,"remove":true}),
    )
    .await;
    assert_eq!(
        call(&direct, "inbox", json!({})).await["messages"],
        json!([])
    );
    let peek = call(&direct, "message", json!({"id":id})).await;
    assert_eq!(peek, json!({"message":null}));
    account.lock().await.closed(&direct, false).await;
    let hello = json!({"protocol":"scp/1","machine":"desk","bridge":true,"objectives":true});
    let (_, bridge, _rx) = session(&hub, &g, hello).await;
    let replay = async || call(&bridge, "subscribe", json!({"after":0})).await;
    assert_eq!(replay().await["replayed"], 0);
    call(&owner, "obj_space_member", grant).await;
    assert_eq!(replay().await["replayed"], 1);
}

async fn check_adoption(path: &str) {
    for controller in ["changed", "same", "legacy", "unknown"] {
        let (hub, g) = fixture().await;
        let (account, direct, _rx) = session(
            &hub,
            &g,
            json!({"protocol":"scp/1","machine":"desk","claim":{"handle":"lead"}}),
        )
        .await;
        let store = &hub.store;
        let a = &g.user_id;
        let endpoint = store.endpoints(a, Some("desk")).await.unwrap().remove(0);
        assert_eq!(
            store.claim_member(a, &endpoint.id).await.unwrap().as_ref(),
            Some(&g.actor_id)
        );
        assert!(!endpoint.fields.contains(&g.actor_id));
        if controller == "legacy" {
            // A row inserted without a claim member models a pre-upgrade claim.
            store.remove_endpoint(a, &endpoint.id).await.unwrap();
            store.put_endpoint(a, endpoint.clone()).await.unwrap();
        }
        let owner = mail_space(&hub, &g, "org_read").await;
        let item = hub
            .execute(
                &account,
                &owner,
                "obj_create",
                &json!({"space":"work","kind":"issue","title":"Work"}),
            )
            .await
            .unwrap();
        // Queue after binding so only adoption can remove the messages.
        let name = if matches!(controller, "changed" | "legacy") {
            "other"
        } else {
            "member"
        };
        let (org, member) = crate::admin::member(store.as_ref(), &g.account, name, None, None)
            .await
            .unwrap();
        let (_, credential) = crate::admin::credential(&org, &member, true, "bridge".into(), None);
        store.create_credential(credential.clone()).await.unwrap();
        let mut binder = Grant {
            actor_id: member.id,
            token_id: credential.id,
            role: member.role,
            ..g.clone()
        };
        if controller == "unknown" {
            binder.actor_id.clear();
        }
        let mut machine = store.machines(a).await.unwrap().remove(0);
        machine.token_id.clone_from(&binder.token_id);
        machine.actor_id.clone_from(&binder.actor_id);
        machine.binding = None;
        store.put_machine(a, machine).await.unwrap();
        let now = crate::now_ms();
        for (id, kind) in [("assigned", "status"), ("asked", "request")] {
            let thread = format!("obj:{}", item["id"].as_str().unwrap());
            let envelope = json!({
                "id":id,"kind":kind,"to":"desk/lead","thread":thread,
                "obj":{"item":item["id"],"space":"work","type":id}
            });
            store
                .store_message(
                    a,
                    scp_relay_store::Message {
                        id: id.into(),
                        thread,
                        reply_to: None,
                        kind: kind.into(),
                        from_ep: "sender".into(),
                        to_addr: "desk/lead".into(),
                        created_at: now,
                        expires_at: now + 60000,
                        envelope: envelope.to_string(),
                    },
                    vec![scp_relay_store::NewDelivery {
                        endpoint: endpoint.id.clone(),
                        expires_at: now + 60000,
                        state: "{}".into(),
                    }],
                    None,
                )
                .await
                .unwrap();
        }
        let inbox = hub
            .execute(&account, &direct, "inbox", &json!({}))
            .await
            .unwrap();
        assert_eq!(inbox["messages"][0]["id"], "assigned");
        assert_eq!(inbox["messages"][1]["id"], "asked");
        if path == "leave" {
            hub.execute(&account, &direct, "leave", &json!({}))
                .await
                .unwrap();
        }
        if path != "disconnect" {
            account.lock().await.closed(&direct, false).await;
        }

        let hello = json!({"protocol":"scp/1","machine":"desk","bridge":true,"objectives":true});
        let subscribe = json!({"after":0});
        if path == "disconnect" {
            let (_, bridge, _rx) = session(&hub, &binder, hello.clone()).await;
            let first = hub
                .execute(&account, &bridge, "subscribe", &subscribe)
                .await
                .unwrap();
            assert_eq!(first["replayed"], 0);
            let queued = store.deliveries(a, &endpoint.id, 0).await.unwrap();
            account.lock().await.closed(&direct, false).await;
            // The old client's binding cannot adopt for the replacement bridge.
            let held = store.endpoints(a, Some("desk")).await.unwrap().remove(0);
            assert_eq!(held.token_hash, endpoint.token_hash);
            assert_eq!(store.deliveries(a, &endpoint.id, 0).await.unwrap(), queued);
            let after = hub
                .execute(&account, &bridge, "subscribe", &subscribe)
                .await
                .unwrap();
            assert_eq!(after["replayed"], 0);
        }
        let (_, bridge, mut rx) = session(&hub, &binder, hello).await;
        let keep = controller != "changed";
        if path == "leave" {
            let first = hub
                .execute(&account, &bridge, "subscribe", &subscribe)
                .await
                .unwrap();
            assert_eq!(first["replayed"], if keep { 2 } else { 0 });
        }
        let before_mirror = store.deliveries(a, &endpoint.id, 0).await.unwrap();
        let mut agent = view("lead");
        if path == "leave" {
            agent = view("renamed");
            agent["was"] = json!("lead");
        }
        hub.execute(
            &account,
            &bridge,
            "mirror",
            &json!({"endpoints":[agent],"full":true}),
        )
        .await
        .unwrap();
        if path != "leave" {
            hub.execute(&account, &bridge, "subscribe", &subscribe)
                .await
                .unwrap();
        }
        let mut ids = Vec::new();
        let mut seqs = Vec::new();
        while let Ok(batch) = rx.try_recv() {
            for frame in batch.lines() {
                let v: Value = serde_json::from_str(frame).unwrap();
                if v["method"] == "deliver" {
                    ids.push(v["params"]["message"]["id"].clone());
                    seqs.push(v["params"]["seq"].as_i64().unwrap());
                }
            }
        }
        let expected = if keep {
            json!(["assigned", "asked"])
        } else {
            json!([])
        };
        assert_eq!(json!(ids), expected, "{path} {controller}");
        assert_eq!(
            before_mirror.len(),
            if keep || path == "leave" { 2 } else { 0 }
        );
        assert!(seqs.windows(2).all(|pair| pair[0] < pair[1]));
        if !seqs.is_empty() {
            let ack = hub
                .execute(&account, &bridge, "ack", &json!({"seqs":seqs}))
                .await
                .unwrap();
            assert_eq!(ack["acked"], seqs.len());
        }
        let again = hub
            .execute(&account, &bridge, "subscribe", &subscribe)
            .await
            .unwrap();
        assert_eq!(again["replayed"], 0);
        let drops: Vec<_> = store
            .events(a, scp_relay_store::EventLog::Audit, 0)
            .await
            .unwrap()
            .into_iter()
            .filter(|event| event.kind == "objectives_mail_dropped")
            .collect();
        assert_eq!(drops.len(), usize::from(!keep));
        if let Some(drop) = drops.first() {
            assert_eq!(drop.endpoint.as_ref(), Some(&endpoint.id));
            assert_eq!(drop.reference, None);
            assert_eq!(
                serde_json::from_str::<Value>(&drop.detail).unwrap(),
                json!({"deliveries":2,"reason":"adoption"})
            );
        }
    }
}

#[tokio::test]
async fn a_human_mirror_cannot_take_an_agents_id_or_objectives_mail() {
    let (hub, g) = fixture().await;
    let hello = json!({"protocol":"scp/1","machine":"desk","bridge":true,"objectives":true});
    let (account, bridge, _rx) = session(&hub, &g, hello).await;
    hub.execute(
        &account,
        &bridge,
        "mirror",
        &json!({"endpoints":[view("lead")]}),
    )
    .await
    .unwrap();
    let owner = mail_space(&hub, &g, "private").await;
    let principal = format!("{}/desk/lead", g.account);
    hub.execute(
        &account,
        &owner,
        "obj_space_member",
        &json!({"space":"work","principal":principal,"role":"member"}),
    )
    .await
    .unwrap();
    hub.execute(
        &account,
        &owner,
        "obj_create",
        &json!({"space":"work","kind":"issue","title":"Work","agent":principal}),
    )
    .await
    .unwrap();
    let store = &hub.store;
    let a = &g.user_id;
    let agent = store.endpoints(a, Some("desk")).await.unwrap().remove(0);
    let queued = store.deliveries(a, &agent.id, 0).await.unwrap();
    assert_eq!(queued.len(), 1);
    hub.execute(
        &account,
        &bridge,
        "mirror",
        &json!({"endpoints":[{"address":"local/","kind":"human","was":"lead"}]}),
    )
    .await
    .unwrap();
    let rows = store.endpoints(a, Some("desk")).await.unwrap();
    assert!(rows.iter().any(|e| e.kind == "human" && e.id != agent.id));
    assert!(rows.iter().any(|e| e.handle == "lead" && e.id == agent.id));
    assert_eq!(store.deliveries(a, &agent.id, 0).await.unwrap(), queued);
    let events = store
        .events(a, scp_relay_store::EventLog::Audit, 0)
        .await
        .unwrap();
    assert!(events.iter().all(|e| e.kind != "objectives_mail_dropped"));
}

#[tokio::test]
async fn null_incarnation_keeps_caps_and_a_new_holder_discards_delivery_rows() {
    let (hub, g) = fixture().await;
    let (account, source, _) = bridge(&hub, &g, "source").await;
    let (_, target, _) = bridge(&hub, &g, "sink").await;
    hub.call(
        &account,
        &source,
        request(2, "mirror", json!({"endpoints":[view("sender")]})),
        false,
    )
    .await;
    let mut endpoint = view("target");
    endpoint["incarnation"] = json!("holder.0");
    endpoint["caps"] =
        json!({"caps":[{"id":"bound","dir":"in","by":"human","sels":[{"sel":"machine:source"}]}]});
    hub.call(
        &account,
        &target,
        request(2, "mirror", json!({"endpoints":[endpoint]})),
        false,
    )
    .await;
    let sent = hub
        .call(
            &account,
            &source,
            request(
                3,
                "forward",
                json!({"from":"sender","params":{"to":"sink/target","body":"for the old holder"}}),
            ),
            false,
        )
        .await;
    assert!(sent.get("error").is_none(), "{sent}");
    let mut endpoint = view("target");
    endpoint["incarnation"] = Value::Null;
    endpoint["caps"] = Value::Null;
    hub.call(
        &account,
        &target,
        request(3, "mirror", json!({"endpoints":[endpoint]})),
        false,
    )
    .await;
    let rows = account.lock().await.endpoints().await.unwrap();
    let row = rows.iter().find(|e| e.handle == "target").unwrap();
    assert_eq!(fields(row)["incarnation"], "holder.0");
    assert_eq!(fields(row)["caps"]["caps"].as_array().unwrap().len(), 1);
    let store = account.lock().await.store.clone();
    assert_eq!(
        store
            .message_deliveries(&g.user_id, sent["result"]["id"].as_str().unwrap())
            .await
            .unwrap()
            .len(),
        1
    );
    let mut endpoint = view("target");
    endpoint["incarnation"] = json!("replacement.1");
    hub.call(
        &account,
        &target,
        request(4, "mirror", json!({"endpoints":[endpoint]})),
        false,
    )
    .await;
    assert!(
        store
            .message_deliveries(&g.user_id, sent["result"]["id"].as_str().unwrap())
            .await
            .unwrap()
            .is_empty()
    );
    hub.call(
        &account,
        &target,
        request(
            5,
            "mirror",
            json!({"endpoints":[{"address":"local/unknown","kind":"agent","tree":"fake"}]}),
        ),
        false,
    )
    .await;
    let rows = account.lock().await.endpoints().await.unwrap();
    let unknown = rows.iter().find(|e| e.handle == "unknown").unwrap();
    assert!(fields(unknown)["tree"].is_null());
    assert!(fields(unknown)["depth"].is_null());
}

#[tokio::test]
async fn a_stale_hello_cannot_restore_a_replaced_binding() {
    let (hub, g) = fixture().await;
    let (local, _, _rx) = bridge(&hub, &g, "desk").await;
    let machines = hub.store.machines(&g.user_id).await.unwrap();
    let mut next = Connection {
        machine: "desk".into(),
        ..Connection::default()
    };
    let mut stale = HubWrite::default();
    next.stage_machine(&mut stale, &g, Some(&machines[0]), "bridge");
    let other = Grant {
        actor_id: "another".into(),
        ..g.clone()
    };
    let (_, _, _back) = bridge(&hub, &other, "desk").await;
    let current = hub.store.machines(&g.user_id).await.unwrap();
    assert_ne!(current[0].binding, next.binding);
    let error = local.lock().await.write_rows(stale).await.unwrap_err();
    assert_eq!(error.code, "unauthorized");
    assert_eq!(hub.store.machines(&g.user_id).await.unwrap(), current);
}

#[tokio::test]
async fn a_stale_disconnect_cannot_take_a_rebound_bridge_offline() {
    let (hub, g) = fixture().await;
    let (old, id, _rx) = bridge(&hub, &g, "desk").await;
    let other = Grant {
        actor_id: "another".into(),
        ..g.clone()
    };
    let relay = Hub::new(hub.store.clone(), crate::http::Limits::default());
    let (local, back, _new_rx) = bridge(&relay, &other, "desk").await;
    let mirror = json!({"full":true,"endpoints":[view("impl")]});
    let result = relay
        .call(&local, &back, request(2, "mirror", mirror), false)
        .await;
    assert!(result.get("error").is_none(), "{result}");
    let current = hub.store.machines(&g.user_id).await.unwrap();
    let previous = old.lock().await.connections[&id].binding.clone();
    assert_ne!(current[0].binding, previous);
    old.lock().await.closed(&id, false).await;
    assert_eq!(hub.store.machines(&g.user_id).await.unwrap(), current);
    let rows = local.lock().await.endpoints().await.unwrap();
    let agent = rows.iter().find(|e| e.handle == "impl").unwrap();
    assert_eq!(fields(agent)["presence"], "online");
}

#[tokio::test]
async fn idle_purge_preserves_tombstones() {
    let (hub, g) = fixture().await;
    let (account, id, _) = bridge(&hub, &g, "host").await;
    hub.call(
        &account,
        &id,
        request(2, "mirror", json!({"endpoints":[view("agent")]})),
        false,
    )
    .await;
    let mut account = account.lock().await;
    account.limits.apply("idlePurgeS=1").unwrap();
    account.revoke(&g.token_id).await;
    account.closed(&id, false).await;
    account
        .store
        .put_state(
            &g.user_id,
            "idle_since",
            Some(&json!(crate::now_ms() - 2000).to_string()),
        )
        .await
        .unwrap();
    account.sweep().await.unwrap();
    assert_eq!(account.store.tombstones(&g.user_id).await.unwrap().len(), 1);
    assert!(!account.endpoints().await.unwrap().is_empty());
    assert!(
        account
            .store
            .state(&g.user_id, "idle_since")
            .await
            .unwrap()
            .is_none()
    );
}

#[test]
fn credential_scanning_and_redaction_handle_unicode_boundaries() {
    let token = format!("scp_t_{}", "a".repeat(64));
    assert!(validation::secret(&format!("文{token}")));
    assert_eq!(
        validation::redact(&format!("文{token}")),
        "文[redacted implementation token]"
    );
    let ordinary = "token=abcdefghijklmnopqrst";
    assert!(!validation::secret(ordinary));
    let text = format!("{ordinary}; secret=abcdefghijklmnopqr12");
    assert_eq!(
        validation::redact(&text),
        format!("{ordinary}; [redacted assigned secret]")
    );
}

#[tokio::test]
async fn observer_hello_resets_idle_retention() {
    let (hub, g) = fixture().await;
    let account = hub.account(&g).await;
    account
        .lock()
        .await
        .store
        .put_state(&g.user_id, "idle_since", Some("0"))
        .await
        .unwrap();
    let response = observer(&hub, &g, "list", json!({})).await;
    assert!(response.get("error").is_none());
    assert!(
        account
            .lock()
            .await
            .store
            .state(&g.user_id, "idle_since")
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn an_empty_http_batch_registers_no_connection() {
    let (hub, g) = fixture().await;
    let result = hub.rpc(g.clone(), json!([])).await;
    assert_eq!(result["error"]["code"], -32600);
    assert!(hub.account(&g).await.lock().await.connections.is_empty());
    let batch = vec![request(1, "missing", json!({})); 65];
    assert_eq!(hub.rpc(g, json!(batch)).await.as_array().unwrap().len(), 65);
}

#[tokio::test]
async fn cancelled_http_wait_removes_connection_with_large_wait_limit() {
    let (hub, g) = fixture().await;
    let store = hub.store.clone();
    let mut limits = crate::http::Limits::default();
    limits.apply("httpWaitS=18446744073709551615").unwrap();
    let hub = Arc::new(Hub::new(store, limits));
    let account = hub.account(&g).await;
    let task = {
        let hub = hub.clone();
        tokio::spawn(async move {
            hub.rpc(
                g,
                json!([
                    request(
                        1,
                        "hello",
                        json!({"protocol":"scp/1","machine":"direct","claim":{"handle":"waiting"}})
                    ),
                    request(2, "inbox", json!({"wait_s":1e300}))
                ]),
            )
            .await
        })
    };
    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            if account
                .lock()
                .await
                .connections
                .values()
                .any(|c| !c.endpoint.is_empty())
            {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(!task.is_finished());
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
    tokio::time::timeout(Duration::from_secs(2), async {
        while !account.lock().await.connections.is_empty() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn bridge_close_announces_only_presence_changes() {
    let (hub, g) = fixture().await;
    let (account, source, _source_rx) = bridge(&hub, &g, "source").await;
    let (_, _, mut watcher_rx) = bridge(&hub, &g, "watcher").await;
    let mut sleeping = view("sleeping");
    sleeping["presence"] = json!("hibernated");
    sleeping["last_seen"] = json!("2026-01-01T00:00:00.000Z");
    let mut offline = view("offline");
    offline["presence"] = json!("offline");
    let result = hub
        .call(
            &account,
            &source,
            request(
                2,
                "mirror",
                json!({"endpoints":[view("awake"), sleeping, offline]}),
            ),
            false,
        )
        .await;
    assert!(result.get("error").is_none(), "{result}");
    while watcher_rx.try_recv().is_ok() {}
    let rows = account.lock().await.endpoints().await.unwrap();
    let sleeping = rows.iter().find(|e| e.handle == "sleeping").unwrap();
    assert_eq!(
        account.lock().await.view(sleeping)["last_seen"],
        "2026-01-01T00:00:00.000Z"
    );
    account.lock().await.closed(&source, false).await;
    let frame: Value = serde_json::from_str(&watcher_rx.recv().await.unwrap()).unwrap();
    assert_eq!(frame["method"], "endpoints");
    assert_eq!(frame["params"]["full"], false);
    let endpoints = frame["params"]["endpoints"].as_array().unwrap();
    assert_eq!(endpoints.len(), 1);
    assert!(
        endpoints[0]["address"]
            .as_str()
            .unwrap()
            .ends_with("/awake")
    );
    assert_eq!(endpoints[0]["presence"], "offline");
    let rows = account.lock().await.endpoints().await.unwrap();
    assert_eq!(
        fields(rows.iter().find(|e| e.handle == "sleeping").unwrap())["presence"],
        "hibernated"
    );
}

#[path = "dashboard_tests.rs"]
mod dashboard_tests;
#[path = "judge_tests.rs"]
mod judge_tests;
#[path = "limit_tests.rs"]
mod limit_tests;
#[path = "rollout_tests.rs"]
mod rollout_tests;
#[path = "undeclared_store.rs"]
mod undeclared_store;
#[path = "xacct_tests.rs"]
mod xacct_tests;
async fn bridge_hello(
    hub: &Hub,
    g: &Grant,
    machine: &str,
    yielding: bool,
) -> (Value, watch::Receiver<Option<Closure>>) {
    let account = hub.account(g).await;
    let id = crate::random("socket_");
    let (texts, _rx) = mpsc::channel(1024);
    let (close, closing) = watch::channel(None);
    account.lock().await.connections.insert(
        id.clone(),
        Connection {
            grant: Some(g.clone()),
            socket: Some(SocketHandle { texts, close }),
            ..Connection::default()
        },
    );
    let mut params = json!({"protocol":"scp/1","bridge":true,"machine":machine});
    if yielding {
        params["yield"] = json!(true);
    }
    let answer = hub
        .call(&account, &id, request(1, "hello", params), false)
        .await;
    (answer, closing)
}

async fn bridge_mail(topics: bool) -> (Arc<Hub>, Grant, String) {
    let (hub, g) = fixture().await;
    let (account, id, _rx) = bridge_with_topics(&hub, &g, "desk", topics).await;
    let mirror = request(2, "mirror", json!({"endpoints":[view("reader")]}));
    let result = hub.call(&account, &id, mirror, false).await;
    assert_eq!(result["result"]["changed"], 1, "{result}");
    let rows = hub.store.endpoints(&g.user_id, Some("desk")).await.unwrap();
    let endpoint = rows[0].id.clone();
    if topics {
        let topic = format!("{}/#news", g.account);
        let create = request(
            3,
            "topic_forward",
            json!({"from":"reader","method":"topic_create","params":{"topic":topic}}),
        );
        let result = hub.call(&account, &id, create, false).await;
        assert!(result.get("error").is_none(), "{result}");
    }
    queue_topic_mail(&hub, &g, &endpoint).await;
    (hub, g, endpoint)
}

async fn queue_topic_mail(hub: &Hub, g: &Grant, endpoint: &str) {
    let now = crate::now_ms();
    let topic = format!("{}/#news", g.account);
    let item = format!("{}/#obj.work.1", g.account);
    let assignment = json!({"via":item,"obj":{"type":"assigned"}});
    let ask = json!({"via":item,"obj":{"type":"asked"}});
    for (id, kind, envelope) in [
        ("publish", "message", json!({"via":topic})),
        ("assignment", "status", assignment),
        ("ask", "request", ask),
    ] {
        hub.store
            .store_message(
                &g.user_id,
                scp_relay_store::Message {
                    id: id.into(),
                    thread: id.into(),
                    reply_to: None,
                    kind: kind.into(),
                    from_ep: "sender".into(),
                    to_addr: string(&envelope, "via").into(),
                    created_at: now,
                    expires_at: now + 60_000,
                    envelope: envelope.to_string(),
                },
                vec![scp_relay_store::NewDelivery {
                    endpoint: endpoint.into(),
                    expires_at: now + 60_000,
                    state: "{}".into(),
                }],
                None,
            )
            .await
            .unwrap();
    }
}

async fn topic_drops(hub: &Hub, g: &Grant) -> Vec<Value> {
    let log = observer(hub, g, "log", json!({})).await;
    log["result"]["rows"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|row| row["event"] == "topic_mail_dropped")
        .map(|row| row["detail"].clone())
        .collect()
}

#[tokio::test]
async fn bridge_hello_without_prior_topics_keeps_mail_on_ten_reconnects() {
    let (hub, g, endpoint) = bridge_mail(false).await;
    let queued = hub
        .store
        .deliveries(&g.user_id, &endpoint, 0)
        .await
        .unwrap();
    assert_eq!(queued.len(), 3);
    for _ in 0..10 {
        bridge(&hub, &g, "desk").await;
        assert_eq!(
            hub.store
                .deliveries(&g.user_id, &endpoint, 0)
                .await
                .unwrap(),
            queued
        );
    }
    assert!(topic_drops(&hub, &g).await.is_empty());
}

#[tokio::test]
async fn bridge_hello_drops_direct_client_topic_mail_once_while_adoption_keeps_objectives_mail() {
    let (hub, g) = fixture().await;
    let topic = format!("{}/#news", g.account);
    let claimed = hub
        .rpc(
            g.clone(),
            json!([
                request(
                    1,
                    "hello",
                    json!({"protocol":"scp/1","machine":"desk","claim":{"handle":"reader"}})
                ),
                request(2, "topic_create", json!({"topic":topic}))
            ]),
        )
        .await;
    assert!(claimed[1].get("error").is_none(), "{claimed}");
    let endpoint = claimed[0]["result"]["endpoint"]["id"].as_str().unwrap();
    queue_topic_mail(&hub, &g, endpoint).await;
    check_reconnects_without_topics(&hub, &g, endpoint).await;
}

#[tokio::test]
async fn bridge_hello_drops_topic_mail_once_when_topics_stop() {
    let (hub, g, endpoint) = bridge_mail(true).await;
    bridge_with_topics(&hub, &g, "desk", true).await;
    check_reconnects_without_topics(&hub, &g, &endpoint).await;
}

async fn check_reconnects_without_topics(hub: &Hub, g: &Grant, endpoint: &str) {
    let a = &g.user_id;
    let topic = hub.store.topic(a, "news").await.unwrap().unwrap();
    assert_eq!(hub.store.deliveries(a, endpoint, 0).await.unwrap().len(), 3);
    assert_eq!(hub.store.topic_subs(a, &topic.id).await.unwrap().len(), 1);
    assert!(topic_drops(hub, g).await.is_empty());
    for _ in 0..=10 {
        bridge(hub, g, "desk").await;
        check_topic_drop(hub, g, &topic.id).await;
        let left = hub.store.deliveries(a, endpoint, 0).await.unwrap();
        assert_eq!(left.len(), 2);
        assert_eq!(left[0].message_id, "assignment");
        assert_eq!(left[1].message_id, "ask");
    }
}

async fn check_topic_drop(hub: &Hub, g: &Grant, topic: &str) {
    let a = &g.user_id;
    let published = hub.store.message_deliveries(a, "publish").await.unwrap();
    assert!(published.is_empty());
    assert!(hub.store.topic_subs(a, topic).await.unwrap().is_empty());
    assert_eq!(
        topic_drops(hub, g).await,
        [json!({"machine":"desk","deliveries":1,"subscriptions":1})]
    );
}

#[tokio::test]
async fn bridge_hello_omits_retired_broker_wakes_but_keeps_sleepers_and_parents() {
    let (hub, g) = fixture().await;
    let (account, source, _rx) = bridge(&hub, &g, "source").await;
    let now = crate::now_ms();
    let offline = |name: &str, ago: i64, wake: &str| {
        let mut row = view(name);
        row["presence"] = json!("offline");
        row["active_at"] = json!(iso(now - ago));
        row["wake"] = json!(wake);
        row
    };
    let recent = 7_200_000;
    let old = 2 * 86_400_000;
    let mut child = view("child");
    child["parent_ep"] = json!("parent");
    child["tree"] = json!("parent");
    child["depth"] = json!(1);
    let mut sleeper = offline("sleeper", old, "hook:vm");
    sleeper["presence"] = json!("hibernated");
    let mut retired = offline("quiet", old, "channels");
    retired["wake"] = Value::Null;
    let mut parent = offline("parent", old, "channels");
    parent["wake"] = Value::Null;
    let initial = vec![
        offline("quiet", recent, "channels"),
        offline("kept", old, "channels"),
        offline("recent", recent, "channels"),
        offline("hook", recent, "hook:vm"),
        parent,
        child,
        sleeper,
    ];
    for endpoints in [initial, vec![retired]] {
        let response = hub
            .call(
                &account,
                &source,
                request(2, "mirror", json!({"endpoints":endpoints})),
                false,
            )
            .await;
        assert!(response.get("error").is_none(), "{response}");
    }
    let (hello, _) = bridge_hello(&hub, &g, "peer", false).await;
    let rows = hello["result"]["endpoints"].as_array().unwrap();
    let listed = |name: &str| {
        let address = format!("acme/source/{name}");
        rows.iter().any(|v| v["address"] == address)
    };
    assert!(!listed("quiet") && !listed("hook"), "{rows:?}");
    for name in ["kept", "recent", "parent", "child", "sleeper"] {
        assert!(listed(name), "{rows:?}");
    }
}

#[tokio::test]
async fn a_full_mirror_withdraws_omitted_broker_wakes_only_after_the_last_part() {
    let (hub, g) = fixture().await;
    let (account, source, _rx) = bridge(&hub, &g, "source").await;
    let old = crate::now_ms() - 2 * 86_400_000;
    let offline = |name: &str| {
        let mut row = view(name);
        row["presence"] = json!("offline");
        row["last_seen"] = json!(iso(old));
        row["wake"] = json!("channels");
        row
    };
    let mut hook = offline("hook");
    hook["presence"] = json!("hibernated");
    hook["wake"] = json!("hook:vm");
    let mut live = view("live");
    live["wake"] = json!("channels");
    let initial = json!({"endpoints":[offline("quiet"),offline("kept"),hook,live]});
    let answer = hub
        .call(&account, &source, request(2, "mirror", initial), false)
        .await;
    assert!(answer.get("error").is_none(), "{answer}");
    for (part, row) in [(1, offline("kept")), (2, view("last"))] {
        let params = json!({
            "endpoints":[row], "full":part == 1,
            "sync":{"id":"relink","part":part,"parts":2}
        });
        let answer = hub
            .call(
                &account,
                &source,
                request(2 + part, "mirror", params),
                false,
            )
            .await;
        assert!(answer.get("error").is_none(), "{answer}");
        let rows = account.lock().await.endpoints().await.unwrap();
        let find = |name: &str| rows.iter().find(|e| e.handle == name).unwrap();
        let quiet = find("quiet");
        if part == 1 {
            assert_eq!(fields(quiet)["wake"], "channels");
            continue;
        }
        assert!(fields(quiet)["wake"].is_null());
        assert_eq!(quiet.last_seen, Some(old));
        assert_eq!(fields(find("kept"))["wake"], "channels");
        assert_eq!(fields(find("hook"))["wake"], "hook:vm");
        assert_eq!(fields(find("hook"))["presence"], "offline");
        assert!(fields(find("live"))["wake"].is_null());
    }
    let (hello, _) = bridge_hello(&hub, &g, "peer", false).await;
    let rows = hello["result"]["endpoints"].as_array().unwrap();
    assert!(!rows.iter().any(|v| v["address"] == "acme/source/quiet"));
    assert!(rows.iter().any(|v| v["address"] == "acme/source/kept"));
}

#[tokio::test]
async fn a_yielding_bridge_binds_only_a_machine_no_other_bridge_holds() {
    let (hub, g) = fixture().await;
    let (first, older) = bridge_hello(&hub, &g, "desk", false).await;
    assert!(first.get("error").is_none(), "{first}");
    let (newer, newer_closing) = bridge_hello(&hub, &g, "desk", false).await;
    assert!(newer.get("error").is_none(), "{newer}");
    assert_eq!(older.borrow().as_ref().unwrap().code, 4000);
    let (refused, refused_closing) = bridge_hello(&hub, &g, "desk", true).await;
    assert_eq!(refused["error"]["data"]["code"], "unavailable", "{refused}");
    assert!(newer_closing.borrow().is_none());
    assert!(refused_closing.borrow().is_none());
    let (free, _) = bridge_hello(&hub, &g, "laptop", true).await;
    assert!(free.get("error").is_none(), "{free}");
    let (taken, _) = bridge_hello(&hub, &g, "desk", false).await;
    assert!(taken.get("error").is_none(), "{taken}");
    assert_eq!(newer_closing.borrow().as_ref().unwrap().code, 4000);
}
#[tokio::test]
async fn a_rejected_relay_notice_sends_no_notice_back() {
    let (hub, g) = fixture().await;
    let (account, id, _rx) = bridge(&hub, &g, "alpha").await;
    let mirrored = hub
        .call(
            &account,
            &id,
            request(2, "mirror", json!({"endpoints":[view("x")],"full":true})),
            false,
        )
        .await;
    assert!(mirrored.get("error").is_none(), "{mirrored}");
    let h = account.lock().await;
    let x = h
        .endpoints()
        .await
        .unwrap()
        .into_iter()
        .find(|e| e.handle == "x")
        .unwrap();
    h.post_notice(Some(&x), false, "a relay notice", HubWrite::default())
        .await
        .unwrap();
    let seq = h.store.deliveries(&h.account_id, &x.id, 0).await.unwrap()[0].seq;
    drop(h);
    let rejected = hub
        .call(
            &account,
            &id,
            request(3, "reject", json!({"seq":seq,"code":"policy"})),
            false,
        )
        .await;
    assert_eq!(rejected["result"], json!({"rejected":true}), "{rejected}");
    let h = account.lock().await;
    assert!(
        h.store
            .deliveries(&h.account_id, "system", 0)
            .await
            .unwrap()
            .is_empty()
    );
}
#[tokio::test]
async fn maintenance_sweeps_an_account_no_one_touched_since_a_restart() {
    let (hub, g) = fixture().await;
    let now = crate::now_ms();
    hub.store
        .put_machine(
            &g.user_id,
            scp_relay_store::Machine {
                name: "idle".into(),
                binding: None,
                token_id: g.token_id.clone(),
                actor_id: g.actor_id.clone(),
                user_id: g.user_id.clone(),
                kind: "client".into(),
                created_at: now - 10_000,
                last_seen: Some(now - 10_000),
            },
        )
        .await
        .unwrap();
    let mut limits = crate::http::Limits::default();
    limits.apply("clientMachineIdleS=1").unwrap();
    let restarted = Hub::new(hub.store.clone(), limits);
    let swept = restarted.maintain_once(None).await;
    assert!(swept.is_some());
    assert!(hub.store.machines(&g.user_id).await.unwrap().is_empty());
    assert_eq!(restarted.maintain_once(swept).await, swept);
}
#[tokio::test]
async fn a_relay_sharing_the_store_cannot_bring_back_a_machine_another_released() {
    let (hub, g) = fixture().await;
    let other = Arc::new(Hub::new(hub.store.clone(), crate::http::Limits::default()));
    let (account, id, _rx) = bridge(&hub, &g, "desk").await;
    let mirrored = hub
        .call(
            &account,
            &id,
            request(2, "mirror", json!({"endpoints":[view("x")],"full":true})),
            false,
        )
        .await;
    assert!(mirrored.get("error").is_none(), "{mirrored}");
    let released = observer(&other, &g, "machines_rm", json!({"name":"desk"})).await;
    assert_eq!(released["result"]["removed"], "desk", "{released}");
    let again = hub
        .call(
            &account,
            &id,
            request(
                3,
                "mirror",
                json!({"endpoints":[view("x"), view("y")],"full":true}),
            ),
            false,
        )
        .await;
    assert_eq!(again["error"]["data"]["code"], "unauthorized", "{again}");
    let waker = hub
        .call(
            &account,
            &id,
            request(
                4,
                "machine_wake",
                json!({"url":"https://wake.example/hook","secret":"0123456789abcdef"}),
            ),
            false,
        )
        .await;
    assert_eq!(waker["error"]["data"]["code"], "unauthorized", "{waker}");
    account.lock().await.closed(&id, false).await;
    let store = &hub.store;
    assert!(store.machines(&g.user_id).await.unwrap().is_empty());
    assert!(
        store
            .state(&g.user_id, "wake:desk")
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        store
            .endpoints(&g.user_id, Some("desk"))
            .await
            .unwrap()
            .is_empty()
    );
}

#[test]
fn a_released_machine_drops_its_cross_account_mail_by_endpoint_id() {
    let mut changes = HubWrite::default();
    AccountHub::retire(
        vec![Endpoint {
            id: "ep_root".into(),
            machine: "desk".into(),
            handle: "root".into(),
            kind: "agent".into(),
            token_hash: None,
            last_seen: None,
            created_at: 0,
            fields: "{}".into(),
        }],
        true,
        &mut changes,
    );
    assert_eq!(changes.drop_xinbox, vec!["ep_root".to_owned()]);
}
