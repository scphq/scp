use super::tests::{fixture, fixture_at, fixture_judged, fixture_limits, request, serve_socket};
use super::*;
use scp_objectives::engine::SqlValue;
use scp_objectives::types::{ObjCaller, ObjCallerKind};
use tokio::sync::oneshot;

#[path = "grant_tests.rs"]
mod bridge_grants;

const ITEM: &str = "SELECT * FROM obj_items WHERE id = ?";
const SPACES: &str = "SELECT * FROM obj_spaces WHERE archived_at IS NULL ORDER BY slug LIMIT ?";
const CHAT: &str = "SELECT * FROM obj_chats WHERE id = ?";

struct Stop {
    query: &'static str,
    param: SqlValue,
    before: bool,
    skip: usize,
    arrive: oneshot::Sender<()>,
    resume: oneshot::Receiver<()>,
}

/// A specific transactional statement and binding on one home.
#[derive(Default)]
pub(super) struct StatementPause {
    next: std::sync::Mutex<Option<Stop>>,
    ask: std::sync::Mutex<Option<AskStop>>,
    pub reads: AtomicUsize,
    pub flushes: AtomicUsize,
}

impl StatementPause {
    fn arm(
        &self,
        query: &'static str,
        param: SqlValue,
        before: bool,
        skip: usize,
    ) -> (oneshot::Receiver<()>, oneshot::Sender<()>) {
        let (arrive, reached) = oneshot::channel();
        let (release, resume) = oneshot::channel();
        let mut next = self.next.lock().unwrap();
        assert!(
            next.replace(Stop {
                query,
                param,
                before,
                skip,
                arrive,
                resume
            })
            .is_none()
        );
        (reached, release)
    }

    pub(super) async fn hit(&self, query: &str, params: &[SqlValue], before: bool) {
        let stop = {
            let mut next = self.next.lock().unwrap();
            let Some(stop) = next.as_mut() else { return };
            if stop.query != query
                || params != std::slice::from_ref(&stop.param)
                || before != stop.before
            {
                return;
            }
            if stop.skip > 0 {
                stop.skip -= 1;
                return;
            }
            next.take().unwrap()
        };
        stop.arrive.send(()).unwrap();
        stop.resume.await.expect("paused statement interrupted");
    }
}

fn member(id: &str, role: Role, scoped: bool) -> ObjMember {
    ObjMember {
        id: id.into(),
        name: id.into(),
        role,
        scoped,
    }
}

/// Lists a test's member in the account, with its name as its id, unless another account already lists that id.
async fn enlist(hub: &Hub, a: &scp_relay_store::Account, m: &ObjMember) {
    if hub.store.member(&a.id, &m.name).await.unwrap().is_none() {
        let _ = hub
            .store
            .ensure_member(
                scp_relay_store::Member {
                    id: m.id.clone(),
                    account_id: a.id.clone(),
                    name: m.name.clone(),
                    email: None,
                    role: m.role,
                    created_at: crate::now_ms(),
                },
                false,
            )
            .await;
    }
}

async fn account(hub: &Hub, g: &Grant) -> scp_relay_store::Account {
    hub.store.account(&g.account).await.unwrap().unwrap()
}

async fn call(
    hub: &Hub,
    a: &scp_relay_store::Account,
    m: &ObjMember,
    method: &str,
    params: Value,
) -> std::result::Result<Value, String> {
    enlist(hub, a, m).await;
    let r = hub
        .obj_rpc(
            a,
            m,
            json!({"jsonrpc":"2.0","id":1,"method":method,"params":params}),
        )
        .await;
    match r.get("error") {
        Some(e) => Err(e["data"]["code"].as_str().unwrap_or_default().to_owned()),
        None => Ok(r["result"].clone()),
    }
}

async fn objectives_bridge(
    hub: &Hub,
    g: &Grant,
    machine: &str,
    objectives: bool,
) -> (Arc<Mutex<AccountHub>>, String, mpsc::Receiver<String>) {
    chat_bridge(hub, g, machine, objectives, false).await
}

async fn chat_bridge(
    hub: &Hub,
    g: &Grant,
    machine: &str,
    objectives: bool,
    offer: bool,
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
    let mut params = json!({
        "protocol":"scp/1", "bridge":true, "machine":machine, "objectives":objectives
    });
    if offer {
        params["chat_sync"] = json!(true);
    }
    let hello = hub
        .call(&account, &id, request(1, "hello", params), false)
        .await;
    let serves = hub.objectives_served();
    assert_eq!(
        hello["result"]["capabilities"]
            .as_array()
            .unwrap()
            .contains(&json!("objectives")),
        serves,
        "{hello}"
    );
    if offer && objectives && serves {
        assert_eq!(hello["result"]["chat_sync"], true, "{hello}");
    } else {
        assert!(hello["result"].get("chat_sync").is_none(), "{hello}");
    }
    assert!(hello["result"].get("binding").is_none());
    if objectives && serves {
        let binding = account.lock().await.connections[&id]
            .binding
            .clone()
            .unwrap();
        assert!(validation::pattern!(r"^b_[0-9a-f]{32}$", &binding));
        assert_eq!(
            hello["result"]["grant_maps"],
            json!({"version":1,"binding":binding}),
            "{hello}"
        );
    } else {
        assert!(hello["result"].get("grant_maps").is_none(), "{hello}");
    }
    for (n, (method, params)) in [
        (
            "mirror",
            json!({"full":true,"endpoints":[{"address":"local/","kind":"human","presence":"online"},{"address":"local/impl","kind":"agent","harness":"codex","presence":"online","parent_ep":null,"depth":0}]}),
        ),
        ("subscribe", json!({"after":0})),
    ]
    .into_iter()
    .enumerate()
    {
        let r = hub
            .call(&account, &id, request(n as i64 + 2, method, params), false)
            .await;
        assert!(r.get("error").is_none(), "{r}");
    }
    (account, id, rx)
}

fn obj_delivers(rx: &mut mpsc::Receiver<String>) -> Vec<Value> {
    let mut out = Vec::new();
    while let Ok(text) = rx.try_recv() {
        for line in text.lines() {
            let v: Value = serde_json::from_str(line).unwrap_or(Value::Null);
            if v["method"] == "deliver" && !v["params"]["message"]["obj"].is_null() {
                out.push(v["params"].clone());
            }
        }
    }
    out
}

#[tokio::test]
async fn members_are_principals_and_a_scoped_session_only_reads() {
    let (hub, g) = fixture().await;
    let a = account(&hub, &g).await;
    let owner = member("ana", Role::Owner, false);
    let space = call(
        &hub,
        &a,
        &owner,
        "obj_space_create",
        json!({"slug":"scp","key":"SCP"}),
    )
    .await
    .unwrap();
    assert_eq!(space["address"], "acme/scp");
    assert_eq!(space["role"], "admin");
    let item = call(
        &hub,
        &a,
        &owner,
        "obj_create",
        json!({"space":"acme/scp","kind":"issue","title":"hello"}),
    )
    .await
    .unwrap();
    assert_eq!(item["short_id"], "SCP-1");
    assert_eq!(item["owner"], "mb_ana");
    let scoped = member("ana", Role::Owner, true);
    assert_eq!(
        call(
            &hub,
            &a,
            &scoped,
            "obj_create",
            json!({"space":"acme/scp","kind":"issue","title":"x"})
        )
        .await
        .unwrap_err(),
        "unauthorized"
    );
    let bo = member("bo", Role::Member, false);
    assert_eq!(
        call(&hub, &a, &bo, "obj_get", json!({"item":"SCP-1"}))
            .await
            .unwrap_err(),
        "not_found"
    );
    call(
        &hub,
        &a,
        &owner,
        "obj_space_member",
        json!({"space":"scp","principal":"member:bo","role":"member"}),
    )
    .await
    .unwrap();
    assert_eq!(
        call(&hub, &a, &bo, "obj_get", json!({"item":"SCP-1"}))
            .await
            .unwrap()["title"],
        "hello"
    );
    let boot = hub.obj_bootstrap(&a, &bo).await.unwrap();
    assert_eq!(boot["me"]["id"], "mb_bo");
    assert_eq!(boot["me"]["kind"], "member");
    assert_eq!(boot["unread"], 0);
    assert!(
        boot["capabilities"]
            .as_array()
            .unwrap()
            .contains(&json!("objectives.chat"))
    );
    assert_eq!(boot["spaces"][0]["slug"], "scp");
    let forbidden = hub
        .obj_rpc(
            &a,
            &owner,
            json!({"jsonrpc":"2.0","id":1,"method":"obj_forward","params":{}}),
        )
        .await;
    assert_eq!(forbidden["error"]["data"]["code"], "method_not_found");
    let batch = hub
        .obj_rpc(
            &a,
            &owner,
            Value::Array(vec![
                json!({"jsonrpc":"2.0","id":1,"method":"obj_spaces"});
                21
            ]),
        )
        .await;
    assert_eq!(batch["error"]["data"]["code"], "too_large");
}

#[tokio::test]
async fn forwarded_calls_and_messages_only_through_bridges_that_serve_objectives() {
    let (hub, g) = fixture().await;
    let a = account(&hub, &g).await;
    let (laptop, lid, mut lrx) = objectives_bridge(&hub, &g, "laptop", true).await;
    let (_, _, mut drx) = objectives_bridge(&hub, &g, "desk", false).await;
    let owner = member("member", Role::Owner, false);
    call(
        &hub,
        &a,
        &owner,
        "obj_space_create",
        json!({"slug":"scp","key":"SCP"}),
    )
    .await
    .unwrap();
    for principal in ["acme/laptop/impl", "acme/desk/impl"] {
        call(
            &hub,
            &a,
            &owner,
            "obj_space_member",
            json!({"space":"scp","principal":principal,"role":"member"}),
        )
        .await
        .unwrap();
    }
    let forward = |n, from: &str, method: &str, params: Value| {
        request(
            n,
            "obj_forward",
            json!({"from":from,"method":method,"params":params}),
        )
    };
    let by_agent = hub
        .call(
            &laptop,
            &lid,
            forward(
                10,
                "impl",
                "obj_create",
                json!({"space":"acme/scp","kind":"issue","title":"from the laptop"}),
            ),
            false,
        )
        .await;
    assert_eq!(by_agent["result"]["short_id"], "SCP-1", "{by_agent}");
    assert!(by_agent["result"]["owner"].is_null());
    let by_human = hub
        .call(
            &laptop,
            &lid,
            forward(
                11,
                "",
                "obj_create",
                json!({"space":"acme/scp","kind":"issue","title":"by the member"}),
            ),
            false,
        )
        .await;
    assert_eq!(by_human["result"]["owner"], "mb_member", "{by_human}");
    call(
        &hub,
        &a,
        &owner,
        "obj_update",
        json!({"item":"SCP-2","set":{"agent":"acme/laptop/impl"}}),
    )
    .await
    .unwrap();
    call(
        &hub,
        &a,
        &owner,
        "obj_create",
        json!({"space":"acme/scp","kind":"issue","title":"old one","agent":"acme/desk/impl"}),
    )
    .await
    .unwrap();
    let delivered = obj_delivers(&mut lrx);
    assert!(
        delivered
            .iter()
            .any(|d| d["endpoint"] == "laptop/impl" && d["message"]["via"] == "acme/#obj.scp.2"),
        "{delivered:?}"
    );
    assert!(obj_delivers(&mut drx).is_empty());
    let refused = hub
        .call(
            &laptop,
            &lid,
            forward(
                12,
                "impl",
                "obj_space_update",
                json!({"space":"acme/scp","set":{"access":"org_write"}}),
            ),
            false,
        )
        .await;
    assert_eq!(
        refused["error"]["data"]["code"], "scope_refused",
        "{refused}"
    );
    let narrow = hub
        .call(
            &laptop,
            &lid,
            request(13, "obj_forward", json!({"from":"impl","method":"obj_create","narrow":true,"params":{"space":"acme/scp","kind":"issue","title":"x"}})),
            false,
        )
        .await;
    assert_eq!(narrow["error"]["data"]["code"], "unauthorized", "{narrow}");
}

#[tokio::test]
async fn a_retried_ask_returns_its_first_result_and_sends_once() {
    let (hub, g) = fixture().await;
    let a = account(&hub, &g).await;
    let (_, _, mut rx) = objectives_bridge(&hub, &g, "laptop", true).await;
    let owner = member("ana", Role::Owner, false);
    call(
        &hub,
        &a,
        &owner,
        "obj_space_create",
        json!({"slug":"scp","key":"SCP"}),
    )
    .await
    .unwrap();
    call(
        &hub,
        &a,
        &owner,
        "obj_space_member",
        json!({"space":"scp","principal":"acme/laptop/impl","role":"member"}),
    )
    .await
    .unwrap();
    let item = call(
        &hub,
        &a,
        &owner,
        "obj_create",
        json!({"space":"acme/scp","kind":"issue","title":"decide","agent":"acme/laptop/impl"}),
    )
    .await
    .unwrap();
    let ask = json!({"item":item["id"],"text":"A or B?","client_id":"ask-1"});
    let first = call(&hub, &a, &owner, "obj_ask", ask.clone())
        .await
        .unwrap();
    let again = call(&hub, &a, &owner, "obj_ask", ask).await.unwrap();
    assert!(first["message"].is_string(), "{first}");
    assert_eq!(first, again);
    let asks = obj_delivers(&mut rx)
        .into_iter()
        .filter(|d| {
            d["message"]["body"]["text"]
                .as_str()
                .is_some_and(|t| t.contains("A or B?"))
        })
        .count();
    assert_eq!(asks, 1);
}

#[tokio::test]
async fn an_account_that_keeps_objectives_is_never_idle() {
    let (hub, g) = fixture().await;
    let a = account(&hub, &g).await;
    let local = hub.account(&g).await;
    assert!(!local.lock().await.obj_holds().await.unwrap());
    call(
        &hub,
        &a,
        &member("ana", Role::Owner, false),
        "obj_space_create",
        json!({"slug":"scp","key":"SCP"}),
    )
    .await
    .unwrap();
    assert!(local.lock().await.obj_holds().await.unwrap());
    local
        .lock()
        .await
        .store
        .put_state(&a.id, "idle_since", Some("0"))
        .await
        .unwrap();
    local.lock().await.sweep().await.unwrap();
    assert!(
        local
            .lock()
            .await
            .store
            .state(&a.id, "idle_since")
            .await
            .unwrap()
            .is_none()
    );
}

#[test]
fn backends_sit_beside_the_store() {
    assert!(matches!(
        ObjBackend::beside("sqlite::memory:"),
        ObjBackend::Memory
    ));
    assert!(
        matches!(ObjBackend::beside("sqlite:///data/relay.db"), ObjBackend::Sqlite(p) if p == std::path::Path::new("/data/relay.db.obj"))
    );
    assert!(matches!(
        ObjBackend::beside("postgres://h/db"),
        ObjBackend::Postgres(_)
    ));
}

#[test]
fn forwarded_reads_use_socket_tasks_but_writes_and_memory_do_not() {
    let file = obj::ObjStores::new(ObjBackend::Sqlite("obj".into()));
    let memory = obj::ObjStores::new(ObjBackend::Memory);
    let forward = |method: &str| request(2, "obj_forward", json!({"method":method}));
    for method in scp_objectives::engine::OBJ_CONCURRENT_READS {
        assert!(file.socket_read(&forward(method)));
        assert!(!memory.socket_read(&forward(method)));
    }
    for method in scp_objectives::engine::OBJ_MUTATING {
        assert!(!file.socket_read(&forward(method)));
        assert!(!file.socket_read(&request(2, method, json!({}))));
    }
    for (method, waits) in [
        ("obj_get", false),
        ("obj_ask", true),
        ("obj_chat_messages", true),
    ] {
        let params = json!({"wait_s":1});
        assert_eq!(long_poll(&request(2, method, params.clone())), waits);
        assert_eq!(
            long_poll(&request(
                2,
                "obj_forward",
                json!({"method":method,"params":params})
            )),
            waits
        );
    }
}

type Client = WebSocketStream<tokio::io::DuplexStream>;

async fn socket_send(client: &mut Client, body: Value) {
    client
        .send(Message::Text(body.to_string().into()))
        .await
        .unwrap();
}

async fn socket_reply(client: &mut Client) -> Value {
    let frame = client.next().await.unwrap().unwrap();
    serde_json::from_str(frame.to_text().unwrap()).unwrap()
}

async fn human_socket(hub: &Arc<Hub>, g: &Grant) -> (Client, tokio::task::JoinHandle<()>) {
    let (mut client, serving) = serve_socket(hub, g, 64).await;
    socket_send(
        &mut client,
        request(
            1,
            "hello",
            json!({
                "protocol":"scp/1","human":true,"machine":"desk","tty":true
            }),
        ),
    )
    .await;
    let hello = socket_reply(&mut client).await;
    assert_eq!(hello["result"]["account"], "acme", "{hello}");
    (client, serving)
}

#[tokio::test]
async fn full_poll_window_still_takes_writes_and_answers() {
    let (hub, g) = fixture().await;
    let (mut client, serving) = human_socket(&hub, &g).await;
    tokio::time::timeout(Duration::from_secs(5), async {
        socket_send(
            &mut client,
            request(
                2,
                "send",
                json!({
                    "to":"acme/","kind":"request","body":"ready?"
                }),
            ),
        )
        .await;
        let sent = socket_reply(&mut client).await;
        let message = sent["result"]["id"].as_str().unwrap();
        socket_send(
            &mut client,
            request(3, "ask_wait", json!({"id":message,"wait_s":30})),
        )
        .await;
        for n in 4..35 {
            socket_send(
                &mut client,
                request(n, "inbox", json!({"after":1000,"wait_s":30})),
            )
            .await;
        }
        socket_send(
            &mut client,
            request(35, "status", json!({"state":"working"})),
        )
        .await;
        let write = socket_reply(&mut client).await;
        assert_eq!(write["id"], 35, "{write}");
        assert_eq!(write["result"]["status"]["state"], "working", "{write}");
        socket_send(
            &mut client,
            request(
                36,
                "send",
                json!({
                    "to":"acme/","kind":"reply","reply_to":message,"body":"yes"
                }),
            ),
        )
        .await;
        let mut replies = [
            socket_reply(&mut client).await,
            socket_reply(&mut client).await,
        ];
        replies.sort_by_key(|r| r["id"].as_i64().unwrap());
        assert_eq!(replies[0]["id"], 3);
        assert_eq!(replies[0]["result"]["reply"]["body"]["text"], "yes");
        assert_eq!(replies[1]["id"], 36);
        assert_eq!(
            replies[1]["result"]["id"],
            replies[0]["result"]["reply"]["id"]
        );
        drop(client);
        serving.await.unwrap();
    })
    .await
    .expect("a frame was parked behind 32 polls");
}

#[tokio::test]
async fn a_panic_after_sending_does_not_reply_twice() {
    let (texts, mut rx) = mpsc::channel(2);
    let (close, _closing) = watch::channel(None);
    let output = SocketHandle { texts, close };
    let mut requests = SocketRequests::default();
    let replied = Arc::new(AtomicBool::new(false));
    let sent = replied.clone();
    let socket = output.clone();
    let task = requests.tasks.spawn(async move {
        let text = json!({"jsonrpc":"2.0","id":7,"result":{}}).to_string();
        assert!(SocketRequest::reply(&socket, true, &sent, text).await);
        panic!("after sending");
    });
    requests.pending.insert(
        task.id(),
        SocketRequest {
            poll: false,
            read: true,
            id: Some(json!(7)),
            replied,
            abort: None,
        },
    );
    let joined = requests.tasks.join_next_with_id().await.unwrap();
    assert!(joined.as_ref().unwrap_err().is_panic());
    requests.joined(joined, &output);
    let answer: Value = serde_json::from_str(&rx.try_recv().unwrap()).unwrap();
    assert_eq!(answer["id"], 7);
    assert_eq!(answer["result"], json!({}));
    assert!(rx.try_recv().is_err());
}

#[tokio::test]
async fn only_an_excess_long_poll_closes_the_socket() {
    let (hub, g) = fixture().await;
    let local = hub.account(&g).await;
    let (mut client, serving) = human_socket(&hub, &g).await;
    let held = local.lock().await;
    for n in 2..=34 {
        socket_send(&mut client, request(n, "inbox", json!({"wait_s":10}))).await;
    }
    let close = tokio::time::timeout(Duration::from_secs(2), client.next())
        .await
        .unwrap();
    let Some(Ok(Message::Close(Some(frame)))) = close else {
        panic!("expected a close after 33 long polls");
    };
    assert_eq!(u16::from(frame.code), 1013);
    drop(held);
    drop(client);
    serving.await.unwrap();
}

#[tokio::test]
async fn pipelined_reads_cannot_overtake_a_paged_hello() {
    let (base, g) = fixture().await;
    let dir = std::env::temp_dir().join(crate::random("scp-obj-parts-"));
    let hub = Arc::new(
        Hub::new(base.store.clone(), crate::http::Limits::default())
            .with_objectives(ObjBackend::Sqlite(dir.clone())),
    );
    let local = hub.account(&g).await;
    local.lock().await.initialize().await.unwrap();
    for handle in ["one", "two"] {
        hub.store
            .put_endpoint(
                &g.user_id,
                Endpoint {
                    id: validation::new_id("ep_"),
                    machine: "big".into(),
                    handle: handle.into(),
                    kind: "agent".into(),
                    token_hash: None,
                    last_seen: None,
                    created_at: crate::now_ms(),
                    fields: json!({"presence":"online","title":"x".repeat(notify::PART_BYTES / 2)})
                        .to_string(),
                },
            )
            .await
            .unwrap();
    }
    let (mut client, serving) = serve_socket(&hub, &g, 65536).await;
    let read = |n| {
        request(
            n,
            "obj_forward",
            json!({"from":"missing","method":"obj_spaces"}),
        )
    };
    socket_send(&mut client, read(1)).await;
    socket_send(
        &mut client,
        request(
            2,
            "hello",
            json!({
                "protocol":"scp/1","bridge":true,"machine":"paged","parts":true
            }),
        ),
    )
    .await;
    socket_send(&mut client, read(3)).await;
    let early = socket_reply(&mut client).await;
    assert_eq!(early["id"], 1);
    assert_eq!(early["error"]["data"]["code"], "unauthorized");
    let hello = socket_reply(&mut client).await;
    assert_eq!(hello["id"], 2);
    assert_eq!(hello["result"]["follow"], json!(["big"]));
    for part in 1..=2 {
        let frame = socket_reply(&mut client).await;
        assert_eq!(frame["method"], "endpoints");
        assert_eq!(frame["params"]["sync"]["part"], part);
    }
    let late = socket_reply(&mut client).await;
    assert_eq!(late["id"], 3);
    assert_eq!(late["error"]["data"]["code"], "not_found");
    drop(client);
    serving.await.unwrap();
    let _ = std::fs::remove_dir_all(dir);
}

async fn socket_pipeline(hub: &Arc<Hub>, g: &Grant, id: &str) {
    let local = hub.account(g).await;
    let (mut client, serving) = human_socket(hub, g).await;
    let get = |n| request(n, "obj_get", json!({"item":id}));
    // Keep every task pending while the socket consumes its first window.
    let held = local.lock().await;
    let home = held.obj.get().unwrap().clone();
    for n in 2..34 {
        socket_send(&mut client, get(n)).await;
    }
    // The duplex buffer cannot hold eight more frames.
    let mut overflow = Box::pin(async {
        for n in 34..42 {
            socket_send(&mut client, get(n)).await;
        }
    });
    assert!(
        tokio::time::timeout(Duration::from_millis(100), &mut overflow)
            .await
            .is_err()
    );
    drop(held);
    overflow.await;
    let mut ids = Vec::new();
    for _ in 0..40 {
        let reply = socket_reply(&mut client).await;
        assert_eq!(reply["result"]["title"], "latest", "{reply}");
        ids.push(reply["id"].as_i64().unwrap());
    }
    ids.sort_unstable();
    assert_eq!(ids, (2..42).collect::<Vec<_>>());

    let (reached, release) = home.pause.arm(ITEM, id.into(), false, 0);
    socket_send(&mut client, get(42)).await;
    reached.await.unwrap();
    // Force request 43 to touch last_seen, regardless of how long the burst took.
    {
        let held = local.lock().await;
        let mut human = held
            .endpoints()
            .await
            .unwrap()
            .into_iter()
            .find(|e| e.machine.is_empty() && e.kind == "human")
            .unwrap();
        human.last_seen = None;
        hub.store.put_endpoint(&g.user_id, human).await.unwrap();
    }
    socket_send(
        &mut client,
        request(
            43,
            "obj_update",
            json!({
                "item":id,"set":{"title":"committed"}
            }),
        ),
    )
    .await;
    socket_send(&mut client, get(44)).await;
    let write = socket_reply(&mut client).await;
    assert_eq!(write["id"], 43, "{write}");
    assert_eq!(write["result"]["title"], "committed", "{write}");
    let after = socket_reply(&mut client).await;
    assert_eq!(after["id"], 44, "{after}");
    assert_eq!(after["result"]["title"], "committed");
    assert_eq!(after["result"]["version"], write["result"]["version"]);
    release.send(()).unwrap();
    let before = socket_reply(&mut client).await;
    assert_eq!(before["id"], 42, "{before}");
    assert_eq!(before["result"]["title"], "latest");

    let (reached, release) = home.pause.arm(ITEM, id.into(), false, 0);
    socket_send(
        &mut client,
        json!({"id":"panic","method":"obj_get","params":{"item":id}}),
    )
    .await;
    reached.await.unwrap();
    drop(release); // Panic inside the statement.
    let error = socket_reply(&mut client).await;
    assert_eq!(error["id"], "panic");
    assert_eq!(error["error"]["code"], -32603, "{error}");
    assert_eq!(error["error"]["data"]["code"], "unavailable");
    socket_send(&mut client, get(45)).await;
    let after = socket_reply(&mut client).await;
    assert_eq!(after["id"], 45);
    assert_eq!(after["result"]["title"], "committed", "{after}");
    drop(client);
    serving.await.unwrap();
}

async fn agent_reads(hub: &Arc<Hub>, g: &Grant) {
    let local = hub.account(g).await;
    let home = local.lock().await.obj_home().await.unwrap();
    let (mut client, serving) = serve_socket(hub, g, 65536).await;
    socket_send(
        &mut client,
        request(
            1,
            "hello",
            json!({
                "protocol":"scp/1","machine":"direct","claim":{"handle":"reader"}
            }),
        ),
    )
    .await;
    let hello = socket_reply(&mut client).await;
    assert!(hello["result"]["token"].is_string(), "{hello}");
    let limit = (home.engine.limits.obj_spaces_max * 4) as i64;
    let spaces = |n| request(n, "obj_spaces", json!({}));
    let calls = home.pause.reads.load(Ordering::SeqCst);
    let flushes = home.pause.flushes.load(Ordering::SeqCst);
    let (reached, release) = home.pause.arm(SPACES, limit.into(), false, 0);
    socket_send(&mut client, spaces(2)).await;
    reached.await.unwrap();
    {
        let held = local.lock().await;
        let mut other = held
            .endpoints()
            .await
            .unwrap()
            .into_iter()
            .find(|e| e.machine == "laptop" && e.handle == "impl")
            .unwrap();
        let mut f = fields(&other);
        f["status"] = json!({"state":"waiting","note":"on review"});
        other.fields = f.to_string();
        other.last_seen = Some(other.last_seen.unwrap_or_default() + 1);
        hub.store.put_endpoint(&g.user_id, other).await.unwrap();
        let mut machine = hub
            .store
            .machines(&g.user_id)
            .await
            .unwrap()
            .into_iter()
            .find(|m| m.name == "direct")
            .unwrap();
        machine.last_seen = None;
        hub.store.put_machine(&g.user_id, machine).await.unwrap();
    }
    release.send(()).unwrap();
    let read = socket_reply(&mut client).await;
    assert_eq!(read["id"], 2);
    assert_eq!(read["result"]["spaces"], json!([]), "{read}");
    assert_eq!(home.pause.reads.load(Ordering::SeqCst), calls + 1);
    assert_eq!(home.pause.flushes.load(Ordering::SeqCst), flushes);

    // The same caller inherits access across machines only while its parent link holds.
    let reader = {
        let held = local.lock().await;
        let reader = held
            .endpoints()
            .await
            .unwrap()
            .into_iter()
            .find(|e| e.machine == "direct" && e.handle == "reader")
            .unwrap();
        let mut child = reader.clone();
        let mut f = fields(&child);
        f["parent_addr"] = json!("laptop/impl");
        child.fields = f.to_string();
        hub.store.put_endpoint(&g.user_id, child).await.unwrap();
        reader
    };
    socket_send(&mut client, spaces(6)).await;
    assert_eq!(
        socket_reply(&mut client).await["result"]["spaces"][0]["address"],
        "acme/scp"
    );
    let (reached, release) = home.pause.arm(SPACES, limit.into(), false, 0);
    socket_send(&mut client, spaces(7)).await;
    reached.await.unwrap();
    {
        let _held = local.lock().await;
        hub.store.put_endpoint(&g.user_id, reader).await.unwrap();
    }
    release.send(()).unwrap();
    assert_eq!(
        socket_reply(&mut client).await["result"]["spaces"],
        json!([])
    );
    assert_eq!(home.pause.reads.load(Ordering::SeqCst), calls + 4);

    let (reached, release) = home.pause.arm(SPACES, limit.into(), false, 0);
    socket_send(&mut client, spaces(3)).await;
    reached.await.unwrap();
    socket_send(&mut client, request(4, "leave", json!({}))).await;
    let leave = socket_reply(&mut client).await;
    assert_eq!(leave["id"], 4, "{leave}");
    assert!(leave.get("error").is_none(), "{leave}");
    release.send(()).unwrap();
    let refused = socket_reply(&mut client).await;
    assert_eq!(refused["id"], 3);
    assert_eq!(
        refused["error"]["data"]["code"], "unauthorized",
        "{refused}"
    );
    assert_eq!(refused["error"]["message"], "endpoint released");
    socket_send(&mut client, spaces(5)).await;
    assert_eq!(socket_reply(&mut client).await["error"], refused["error"]);
    assert_eq!(home.pause.reads.load(Ordering::SeqCst), calls + 5);
    drop(client);
    serving.await.unwrap();
}

async fn unlocked_chat_ticks(
    hub: &Hub,
    a: &scp_relay_store::Account,
    owner: &ObjMember,
    item: &Value,
) -> Value {
    let chat = call(hub, a, owner, "obj_chat_start", json!({"item":item["id"]}))
        .await
        .unwrap();
    let local = hub.account_by_id(&a.id, &a.handle).await;
    let mut held = local.lock().await;
    let home = held.obj_home().await.unwrap();
    let step = held
        .obj_member_request(
            "wait",
            owner,
            "obj_chat_messages",
            &json!({
                "chat":chat["id"],"after":1000,"wait_s":0.5
            }),
        )
        .await
        .unwrap();
    // Even with a flush pending, the initial query and two ticks must run under contention.
    home.host.staged_pending.fetch_add(1, Ordering::Release);
    let (reached, release) = home
        .pause
        .arm(CHAT, chat["id"].as_str().unwrap().into(), false, 2);
    let mut wait = Box::pin(hub.complete(&local, step));
    tokio::select! {
        hit = reached => hit.unwrap(),
        out = &mut wait => panic!("chat wait missed its tick: {out:?}"),
        _ = tokio::time::sleep(Duration::from_secs(5)) => panic!("chat tick waited for the account"),
    }
    release.send(()).unwrap();
    assert!(
        tokio::time::timeout(Duration::from_millis(100), &mut wait)
            .await
            .is_err()
    );
    drop(held);
    assert_eq!(wait.await.unwrap()["messages"], json!([]));
    assert!(!home.host.needs_flush());
    chat
}

async fn cancelled_read_retries_only_unpublished_frames(
    hub: &Hub,
    a: &scp_relay_store::Account,
    owner: &ObjMember,
    chat: &Value,
) {
    let local = hub.account_by_id(&a.id, &a.handle).await;
    let home = local.lock().await.obj_home().await.unwrap();
    let mut frames = local.lock().await.dashboard.subscribe();
    let host: &dyn scp_objectives::engine::ObjHost = home.host.as_ref();
    let id = chat["id"].as_str().unwrap();
    for seq in [1, 2] {
        host.chat_message(scp_objectives::engine::ObjChatMessageOut {
            chat: id.into(),
            owner: format!("mb_{}", owner.id),
            space: "scp".into(),
            message: serde_json::from_value(json!({"seq":seq,"from":"chat","text":"hi"})).unwrap(),
        })
        .await
        .unwrap();
    }

    // Drop a retry while the dashboard checks the second turn's audience.
    let members = hub.store.members(&a.id).await.unwrap();
    assert!(!members.is_empty());
    let retry = Some((
        home.host.staged_pending.load(Ordering::Acquire),
        tokio::time::Instant::now() + Duration::from_secs(5),
    ));
    *home.host.tick_retry.lock().unwrap() = retry;
    let (reached, _release) = home.pause.arm(CHAT, id.into(), false, members.len());
    let read = Box::pin(call(hub, a, owner, "obj_spaces", json!({})));
    tokio::select! {
        hit = reached => hit.unwrap(),
        out = read => panic!("read missed publication: {out:?}"),
    }
    assert_eq!(frames.try_recv().unwrap()["message"]["seq"], 1);
    assert!(frames.try_recv().is_err());
    assert!(home.host.needs_flush());
    assert_eq!(home.host.out.lock().unwrap().messages.len(), 1);
    assert_eq!(*home.host.tick_retry.lock().unwrap(), retry);
    call(hub, a, owner, "obj_spaces", json!({})).await.unwrap();
    assert_eq!(frames.try_recv().unwrap()["message"]["seq"], 2);
    assert!(frames.try_recv().is_err());
    assert!(!home.host.needs_flush());
    assert!(home.host.tick_retry.lock().unwrap().is_none());
}

async fn chat_ticks_back_off_only_unchanged_failures(
    hub: &Hub,
    a: &scp_relay_store::Account,
    owner: &ObjMember,
    chat: &Value,
) {
    let local = hub.account_by_id(&a.id, &a.handle).await;
    let home = local.lock().await.obj_home().await.unwrap();
    let host = &home.host;
    let id = chat["id"].as_str().unwrap();
    let before = home.pause.flushes.load(Ordering::SeqCst);
    host.stage("fail", &json!({})).await.unwrap();
    let (tick, resume) = home.pause.arm(CHAT, id.into(), true, 2);
    let mut wait = Box::pin(call(
        hub,
        a,
        owner,
        "obj_chat_messages",
        json!({"chat":id,"after":1000,"wait_s":10}),
    ));
    tokio::select! {
        hit = tick => hit.unwrap(),
        out = &mut wait => panic!("chat wait missed its tick: {out:?}"),
    }
    assert_eq!(home.pause.flushes.load(Ordering::SeqCst), before + 1);
    assert!(host.needs_flush());
    assert!(!host.tick_due());

    // New work makes the next tick retry the failed row without passing it.
    host.stage("purge", &json!({"thread":"chat:gone"}))
        .await
        .unwrap();
    assert!(host.tick_due());
    let (next, _resume) = home.pause.arm(CHAT, id.into(), true, 0);
    resume.send(()).unwrap();
    tokio::select! {
        hit = next => hit.unwrap(),
        out = wait => panic!("chat wait ended before the next tick: {out:?}"),
    }
    assert_eq!(home.pause.flushes.load(Ordering::SeqCst), before + 2);
    let remaining = host.staged(2).await.unwrap();
    assert_eq!(remaining.len(), 2);
    assert_eq!(remaining[0].kind, "fail");
    assert_eq!(remaining[1].kind, "purge");
    assert!(host.needs_flush());
    assert!(!host.tick_due());

    // A final locked read must retry even during the tick delay.
    host.unstage(remaining[0].id).await.unwrap();
    call(hub, a, owner, "obj_spaces", json!({})).await.unwrap();
    assert_eq!(home.pause.flushes.load(Ordering::SeqCst), before + 3);
    assert!(host.staged(1).await.unwrap().is_empty());
    assert!(!host.needs_flush());
}

async fn chat_tick_publishes_rollover(
    hub: &Hub,
    a: &scp_relay_store::Account,
    owner: &ObjMember,
    chat: &Value,
) {
    let local = hub.account_by_id(&a.id, &a.handle).await;
    let home = local.lock().await.obj_home().await.unwrap();
    let mut frames = local.lock().await.dashboard.subscribe();
    let id = chat["id"].as_str().unwrap();
    let (tick, resume) = home.pause.arm(CHAT, id.into(), true, 1);
    let mut wait = Box::pin(call(
        hub,
        a,
        owner,
        "obj_chat_messages",
        json!({"chat":id,"after":1000,"wait_s":10}),
    ));
    tokio::select! {
        hit = tick => hit.unwrap(),
        out = &mut wait => panic!("chat wait missed its tick: {out:?}"),
    }

    // Drop the retry after its rollover committed, leaving the cycle event in the engine queue.
    home.host.skew.store(21 * 86_400_000, Ordering::Relaxed);
    let limit = (home.engine.limits.obj_spaces_max * 4) as i64;
    let (committed, _release) = home.pause.arm(SPACES, limit.into(), false, 1);
    let rollover = Box::pin(call(hub, a, owner, "obj_spaces", json!({})));
    tokio::select! {
        hit = committed => hit.unwrap(),
        out = rollover => panic!("missed rollover: {out:?}"),
    }
    assert!(frames.try_recv().is_err());
    let (next, _resume) = home.pause.arm(CHAT, id.into(), true, 0);
    resume.send(()).unwrap();
    tokio::select! {
        hit = next => hit.unwrap(),
        out = &mut wait => panic!("chat wait ended before publication: {out:?}"),
    }
    let frame = frames.try_recv().expect("tick missed the cycle event");
    assert_eq!(frame["type"], "obj");
    assert_eq!(frame["event"]["type"], "cycle");
}

async fn close_during_upkeep_retry(hub: &Arc<Hub>, g: &Grant) {
    let local = hub.account(g).await;
    let connections = local.lock().await.connections.len();
    let (mut client, mut serving) = human_socket(hub, g).await;
    let home = local.lock().await.obj_home().await.unwrap();
    let mut frames = local.lock().await.dashboard.subscribe();
    home.host.skew.store(14 * 86_400_000, Ordering::Relaxed);
    let limit = (home.engine.limits.obj_spaces_max * 4) as i64;
    // The second pass starts after rollover committed and before the engine drains its queue.
    let (reached, release) = home.pause.arm(SPACES, limit.into(), false, 1);
    socket_send(&mut client, request(2, "obj_spaces", json!({}))).await;
    reached.await.unwrap();
    assert!(frames.try_recv().is_err());
    client.close(None).await.unwrap();
    drop(client);
    assert!(
        tokio::time::timeout(Duration::from_millis(100), &mut serving)
            .await
            .is_err()
    );
    release.send(()).expect("teardown aborted the read");
    serving.await.unwrap();
    assert_eq!(local.lock().await.connections.len(), connections);
    let mut seen = Vec::new();
    while let Ok(frame) = frames.try_recv() {
        if frame["type"] == "obj" && frame["event"]["type"] == "cycle" {
            seen.push(frame);
        }
    }
    assert_eq!(seen.len(), 1, "{seen:?}");
    assert!(home.host.take().is_empty());
    assert!(home.host.staged(1).await.unwrap().is_empty());
}

async fn close_with_stuck_read(hub: &Arc<Hub>, g: &Grant) {
    let local = hub.account(g).await;
    let connections = local.lock().await.connections.len();
    let (mut client, serving) = human_socket(hub, g).await;
    let home = local.lock().await.obj_home().await.unwrap();
    let limit = (home.engine.limits.obj_spaces_max * 4) as i64;
    let (reached, mut release) = home.pause.arm(SPACES, limit.into(), false, 0);
    socket_send(&mut client, request(2, "obj_spaces", json!({}))).await;
    reached.await.unwrap();
    client.close(None).await.unwrap();
    drop(client);
    tokio::time::timeout(hub.close_left() + Duration::from_secs(2), async {
        release.closed().await;
        serving.await.unwrap();
        assert_eq!(local.lock().await.connections.len(), connections);
    })
    .await
    .expect("a stuck read kept the socket open");
}

#[tokio::test]
async fn demotion_before_the_snapshot_hides_a_later_private_edit() {
    let dir = std::env::temp_dir().join(crate::random("scp-obj-demote-"));
    std::fs::create_dir_all(&dir).unwrap();
    let url = format!("sqlite://{}", dir.join("relay.db").display());
    tokio::time::timeout(Duration::from_secs(30), async {
        let (hub, g) = fixture_at(&url, crate::http::Limits::default(), None).await;
        let a = account(&hub, &g).await;
        let owner = member("ana", Role::Owner, false);
        call(
            &hub,
            &a,
            &owner,
            "obj_space_create",
            json!({"slug":"priv","key":"PRIV"}),
        )
        .await
        .unwrap();
        let item = call(
            &hub,
            &a,
            &owner,
            "obj_create",
            json!({
                "space":"priv","kind":"issue","title":"original"
            }),
        )
        .await
        .unwrap();
        let local = hub.account(&g).await;
        let home = local.lock().await.obj_home().await.unwrap();
        let (mut client, serving) = human_socket(&hub, &g).await;
        let get = |n| request(n, "obj_get", json!({"item":item["id"]}));
        socket_send(&mut client, get(2)).await;
        assert_eq!(
            socket_reply(&mut client).await["result"]["title"],
            "original"
        );
        let (reached, release) = home
            .pause
            .arm(ITEM, item["id"].as_str().unwrap().into(), true, 0);
        socket_send(&mut client, get(3)).await;
        reached.await.unwrap();
        let reader = member("member", Role::Owner, false);
        let (batch_reached, resume_batch) =
            home.pause
                .arm(ITEM, item["id"].as_str().unwrap().into(), true, 0);
        let checks = AtomicUsize::new(0);
        let mut batch = Box::pin(hub.obj_rpc_while(
            &a,
            &reader,
            json!([
                {"jsonrpc":"2.0","id":7,"method":"obj_get","params":{"item":item["id"]}},
                {"jsonrpc":"2.0","id":8,"method":"obj_spaces"}
            ]),
            || {
                checks.fetch_add(1, Ordering::SeqCst);
                async { SignedIn::Ended }
            },
        ));
        tokio::select! {
            hit = batch_reached => hit.unwrap(),
            out = &mut batch => panic!("member read missed its pause: {out}"),
        }
        assert!(futures_util::poll!(&mut batch).is_pending());
        assert_eq!(checks.load(Ordering::SeqCst), 0);
        {
            let _held = local.lock().await;
            let mut reader = hub.store.member(&a.id, "member").await.unwrap().unwrap();
            reader.role = Role::Member;
            let db = sqlx::SqlitePool::connect(&url).await.unwrap();
            let changed = sqlx::query(
                "UPDATE members SET role = 'member', payload = ? WHERE account_id = ? AND id = ?",
            )
            .bind(serde_json::to_string(&reader).unwrap())
            .bind(&a.id)
            .bind(&reader.id)
            .execute(&db)
            .await
            .unwrap();
            assert_eq!(changed.rows_affected(), 1);
            db.close().await;
        }
        call(
            &hub,
            &a,
            &owner,
            "obj_update",
            json!({
                "item":item["id"],"set":{"title":"private edit"}
            }),
        )
        .await
        .unwrap();
        release.send(()).unwrap();
        let paused = socket_reply(&mut client).await;
        assert_eq!(paused["id"], 3);
        assert!(paused.get("result").is_none(), "{paused}");
        assert_eq!(paused["error"]["data"]["code"], "not_found");
        resume_batch.send(()).unwrap();
        let replies = batch.await;
        assert_eq!(replies[0]["id"], 7);
        assert_eq!(replies[0]["error"], paused["error"]);
        assert_eq!(replies[1]["id"], 8);
        assert_eq!(replies[1]["error"]["data"]["code"], "unauthorized");
        assert_eq!(checks.load(Ordering::SeqCst), 1);
        socket_send(&mut client, get(4)).await;
        assert_eq!(paused["error"], socket_reply(&mut client).await["error"]);
        drop(client);
        serving.await.unwrap();
    })
    .await
    .expect("demotion test stalled");
    let _ = std::fs::remove_dir_all(dir);
}

async fn writers_serialize(
    hub: &Hub,
    a: &scp_relay_store::Account,
    owner: &ObjMember,
    item: &Value,
) {
    let local = hub.account_by_id(&a.id, &a.handle).await;
    let home = local.lock().await.obj_home().await.unwrap();
    let update = |title: &str| {
        call(
            hub,
            a,
            owner,
            "obj_update",
            json!({"item":item["id"],"if_version":item["version"],"set":{"title":title}}),
        )
    };
    let (reached, release) = home
        .pause
        .arm(ITEM, item["id"].as_str().unwrap().into(), false, 0);
    let mut first = Box::pin(update("changed"));
    tokio::select! {
        hit = reached => hit.unwrap(),
        out = &mut first => panic!("write missed its pause: {out:?}"),
    }
    assert!(local.try_lock().is_err());
    let mut second = Box::pin(update("stale"));
    assert!(
        tokio::time::timeout(Duration::from_millis(100), &mut second)
            .await
            .is_err()
    );
    release.send(()).unwrap();
    assert_eq!(first.await.unwrap()["title"], "changed");
    assert_eq!(second.await.unwrap_err(), "conflict");
}

async fn concurrent_reads(backend: ObjBackend) {
    let (base, g) = fixture().await;
    let hub = Arc::new(
        Hub::new(base.store.clone(), crate::http::Limits::default()).with_objectives(backend),
    );
    let a = account(&hub, &g).await;
    let b = crate::admin::account(hub.store.as_ref(), "beta")
        .await
        .unwrap();
    let owner = member("member", Role::Owner, false);
    let other = member("bea", Role::Owner, false);
    let (local, _, _rx) = objectives_bridge(&hub, &g, "laptop", true).await;
    for (org, who) in [(&a, &owner), (&b, &other)] {
        call(
            &hub,
            org,
            who,
            "obj_space_create",
            json!({"slug":"scp","key":"SCP"}),
        )
        .await
        .unwrap();
    }
    call(
        &hub,
        &a,
        &owner,
        "obj_space_member",
        json!({"space":"scp","principal":"acme/laptop/impl","role":"member","tree":true}),
    )
    .await
    .unwrap();
    let item = call(
        &hub,
        &a,
        &owner,
        "obj_create",
        json!({"space":"scp","kind":"issue","title":"original","agent":"acme/laptop/impl"}),
    )
    .await
    .unwrap();
    let peer = call(
        &hub,
        &b,
        &other,
        "obj_create",
        json!({"space":"scp","kind":"issue","title":"other account"}),
    )
    .await
    .unwrap();
    assert_eq!(item["short_id"], peer["short_id"]);
    let home = local.lock().await.obj_home().await.unwrap();
    let beta = hub.account_by_id(&b.id, &b.handle).await;
    let peer_home = beta.lock().await.obj_home().await.unwrap();
    let id = item["id"].as_str().unwrap();
    peer_home
        .host
        .sql
        .all(
            "UPDATE obj_items SET id = ?, path = ? WHERE id = ?",
            &[
                id.into(),
                format!("/{id}/").into(),
                peer["id"].as_str().unwrap().into(),
            ],
        )
        .await
        .unwrap();

    let (mut client, serving) = serve_socket(&hub, &g, 65536).await;
    let frame = |v: Value| Message::Text(v.to_string().into());
    client
        .send(frame(request(
            1,
            "hello",
            json!({"protocol":"scp/1","observe":true}),
        )))
        .await
        .unwrap();
    let hello = socket_reply(&mut client).await;
    assert_eq!(hello["result"]["account"], "acme", "{hello}");
    let (slow, release_slow) = home.pause.arm(ITEM, id.into(), false, 0);
    home.engine.sweep_chats().await.unwrap();
    client
        .send(frame(
            json!({"id":"slow","method":"obj_get","params":{"item":id}}),
        ))
        .await
        .unwrap();
    slow.await.unwrap();
    let limit = (home.engine.limits.obj_spaces_max * 4) as i64;
    let (fast, release_fast) = home.pause.arm(SPACES, limit.into(), false, 0);
    client
        .send(frame(request(42, "obj_spaces", json!({}))))
        .await
        .unwrap();
    fast.await.unwrap();
    assert!(local.try_lock().is_ok());

    let theirs = call(&hub, &b, &other, "obj_get", json!({"item":id}))
        .await
        .unwrap();
    assert_eq!(theirs["id"], id);
    assert_eq!(theirs["title"], "other account");
    assert_eq!(theirs["space"], "beta/scp");
    assert_eq!(theirs["principals"]["mb_bea"]["name"], "bea");
    release_fast.send(()).unwrap();
    let fast = socket_reply(&mut client).await;
    assert_eq!(fast["id"], 42, "{fast}");
    assert_eq!(fast["result"]["spaces"][0]["address"], "acme/scp");

    writers_serialize(&hub, &a, &owner, &item).await;
    let (reached, release) = home.pause.arm(ITEM, id.into(), false, 0);
    let checks = AtomicUsize::new(0);
    let mut batch = Box::pin(hub.obj_rpc_while(&a, &owner, json!([
        {"jsonrpc":"2.0","id":7,"method":"obj_get","params":{"item":id}},
        {"jsonrpc":"2.0","id":8,"method":"obj_update","params":{"item":id,"set":{"title":"latest"}}},
        {"jsonrpc":"2.0","id":9,"method":"obj_get","params":{"item":id}}
    ]), || {
        checks.fetch_add(1, Ordering::SeqCst);
        async { SignedIn::Holds }
    }));
    tokio::select! {
        hit = reached => hit.unwrap(),
        out = &mut batch => panic!("member read missed its pause: {out}"),
    }
    assert!(local.try_lock().is_ok());
    assert!(futures_util::poll!(&mut batch).is_pending());
    assert_eq!(
        checks.load(Ordering::SeqCst),
        0,
        "entry 8 started before 7 finished"
    );
    release.send(()).unwrap();
    let replies = batch.await;
    assert_eq!(checks.load(Ordering::SeqCst), 2);
    for (reply, id, title) in [
        (&replies[0], 7, "changed"),
        (&replies[1], 8, "latest"),
        (&replies[2], 9, "latest"),
    ] {
        assert_eq!(reply["id"], id);
        assert_eq!(reply["result"]["title"], title, "{reply}");
    }
    // Replace both hub caches before the old snapshot renders its principals.
    home.host.refresh_view(
        Vec::new(),
        obj_host::Directory {
            members: Vec::new(),
            machines: Vec::new(),
        },
    );
    release_slow.send(()).unwrap();
    let slow = socket_reply(&mut client).await;
    assert_eq!(slow["id"], "slow", "{slow}");
    let old = &slow["result"];
    assert_eq!(old["id"], id);
    assert_eq!(old["title"], "original");
    assert_eq!(old["space"], "acme/scp");
    assert_eq!(old["principals"]["mb_member"]["name"], "member");
    assert_eq!(
        old["principals"][item["agent"].as_str().unwrap()]["name"],
        "impl"
    );
    // The member keeps its role, but the machine no longer contributes to my_agents.
    let mine = |n| request(n, "obj_items", json!({"view":"my_agents"}));
    socket_send(&mut client, mine(50)).await;
    assert_eq!(
        socket_reply(&mut client).await["result"]["items"][0]["id"],
        id
    );
    let (reached, release) = home.pause.arm(SPACES, limit.into(), false, 0);
    socket_send(&mut client, mine(51)).await;
    reached.await.unwrap();
    let machine = {
        let _held = local.lock().await;
        let machine = hub
            .store
            .machines(&a.id)
            .await
            .unwrap()
            .into_iter()
            .find(|m| m.name == "laptop")
            .unwrap();
        hub.store
            .remove_machine(&a.id, "laptop", None)
            .await
            .unwrap();
        machine
    };
    release.send(()).unwrap();
    let refreshed = socket_reply(&mut client).await;
    assert_eq!(refreshed["id"], 51);
    assert_eq!(refreshed["result"]["items"], json!([]), "{refreshed}");
    hub.store.put_machine(&a.id, machine).await.unwrap();
    drop(client);
    serving.await.unwrap();
    socket_pipeline(&hub, &g, id).await;
    agent_reads(&hub, &g).await;
    let chat = unlocked_chat_ticks(&hub, &a, &owner, &item).await;
    cancelled_read_retries_only_unpublished_frames(&hub, &a, &owner, &chat).await;
    chat_ticks_back_off_only_unchanged_failures(&hub, &a, &owner, &chat).await;
    check_upkeep_on_error(&hub, &g, &a, &owner).await;
    close_during_upkeep_retry(&hub, &g).await;
    chat_tick_publishes_rollover(&hub, &a, &owner, &chat).await;
    close_with_stuck_read(&hub, &g).await;

    for home in [home, peer_home] {
        if home.host.sql.dialect() == scp_objectives::engine::Dialect::Postgres {
            let schema = obj::ObjStores::schema(&home.host.account_id);
            home.host
                .sql
                .all(&format!("DROP SCHEMA \"{schema}\" CASCADE"), &[])
                .await
                .unwrap();
        }
    }
}

#[tokio::test]
async fn sqlite_objectives_reads_overlap_on_one_socket_and_stay_in_their_account() {
    let dir = std::env::temp_dir().join(crate::random("scp-obj-reads-"));
    tokio::time::timeout(
        Duration::from_secs(30),
        concurrent_reads(ObjBackend::Sqlite(dir.clone())),
    )
    .await
    .expect("SQLite relay stalled");
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn postgres_objectives_reads_overlap_on_one_socket_and_stay_in_their_account() {
    let Ok(url) = std::env::var("SCP_RELAY_TEST_PG").or_else(|_| std::env::var("SCP_TEST_PG_URL"))
    else {
        return;
    };
    tokio::time::timeout(
        Duration::from_secs(30),
        concurrent_reads(ObjBackend::Postgres(url)),
    )
    .await
    .expect("PostgreSQL relay stalled");
}

#[tokio::test]
async fn each_org_has_its_own_engine_and_a_waiting_call_stalls_no_one() {
    let (hub, g) = fixture().await;
    let a = account(&hub, &g).await;
    let b = crate::admin::account(hub.store.as_ref(), "beta")
        .await
        .unwrap();
    let (_, _, _rx) = objectives_bridge(&hub, &g, "laptop", true).await;
    let owner = member("member", Role::Owner, false);
    call(
        &hub,
        &a,
        &owner,
        "obj_space_create",
        json!({"slug":"scp","key":"SCP"}),
    )
    .await
    .unwrap();
    call(
        &hub,
        &a,
        &owner,
        "obj_space_member",
        json!({"space":"scp","principal":"acme/laptop/impl","role":"member"}),
    )
    .await
    .unwrap();
    let item = call(
        &hub,
        &a,
        &owner,
        "obj_create",
        json!({"space":"acme/scp","kind":"issue","title":"decide","agent":"acme/laptop/impl"}),
    )
    .await
    .unwrap();
    let waiting = {
        let (hub, a, owner) = (hub.clone(), a.clone(), owner.clone());
        tokio::spawn(async move {
            call(
                &hub,
                &a,
                &owner,
                "obj_ask",
                json!({"item":item["id"],"text":"A or B?","wait_s":20}),
            )
            .await
        })
    };
    tokio::time::sleep(Duration::from_millis(300)).await;
    let started = tokio::time::Instant::now();
    let other = call(
        &hub,
        &b,
        &owner,
        "obj_space_create",
        json!({"slug":"ops","key":"OPS"}),
    )
    .await
    .unwrap();
    assert_eq!(other["address"], "beta/ops");
    assert_eq!(
        call(&hub, &a, &owner, "obj_spaces", json!({}))
            .await
            .unwrap()["spaces"][0]["slug"],
        "scp"
    );
    assert_eq!(
        call(&hub, &b, &owner, "obj_spaces", json!({}))
            .await
            .unwrap()["spaces"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert!(started.elapsed() < Duration::from_secs(10));
    assert!(!waiting.is_finished());
    waiting.abort();
}

#[test]
fn an_unpaired_surrogate_is_refused_as_invalid_params() {
    for (text, id) in [
        (
            r#"{"jsonrpc":"2.0","id":7,"method":"obj_create","params":{"title":"a\ud800b"}}"#,
            json!(7),
        ),
        (
            r#"{"jsonrpc":"2.0","id":"x","method":"obj_create","params":{"title":"\udc00"}}"#,
            json!("x"),
        ),
        (
            r#"{"jsonrpc":"2.0","id":8,"method":"obj_create","params":{"\ud800":1}}"#,
            json!(8),
        ),
    ] {
        let r = unparsable(text);
        assert_eq!(r["id"], id, "{text}");
        assert_eq!(r["error"]["data"]["code"], "invalid_params", "{text}");
        assert_eq!(r["error"]["code"], -32602);
    }
    assert!(serde_json::from_str::<Value>(r#"{"t":"😀"}"#).is_ok());
    for text in [r#"{"t":"\\ud800"#, "{not json", r#"{"t":"\é"}"#] {
        assert_eq!(unparsable(text)["error"]["code"], -32700, "{text}");
    }
}

#[test]
fn deep_nesting_and_an_overflowing_number_are_refused_as_invalid_params() {
    let nested = |levels: usize| {
        format!(
            r#"{{"jsonrpc":"2.0","id":9,"method":"obj_create","params":{{"title":{}"x"{}}}}}"#,
            "[".repeat(levels - 2),
            "]".repeat(levels - 2)
        )
    };
    assert!(serde_json::from_str::<Value>(&nested(127)).is_ok());
    let r = unparsable(&nested(128));
    assert_eq!(r["id"], 9, "{r}");
    assert_eq!(r["error"]["code"], -32602, "{r}");
    assert_eq!(r["error"]["data"]["code"], "invalid_params");
    assert_eq!(r["error"]["message"], "a request nests at most 127 deep");
    for (text, id) in [
        (
            r#"{"jsonrpc":"2.0","id":"n","method":"obj_create","params":{"estimate":1e309}}"#,
            json!("n"),
        ),
        (
            r#"{"jsonrpc":"2.0","method":"obj_create","params":{"estimate":-1e400},"id":4}"#,
            json!(4),
        ),
        (
            r#"[{"jsonrpc":"2.0","id":1,"params":[1e309]}]"#,
            Value::Null,
        ),
    ] {
        let r = unparsable(text);
        assert_eq!(r["id"], id, "{text}");
        assert_eq!(r["error"]["code"], -32602, "{text}");
        assert_eq!(r["error"]["data"]["code"], "invalid_params", "{text}");
        assert_eq!(r["error"]["message"], "a number is out of range", "{text}");
    }
    assert_eq!(
        unparsable(r#"{"id":1,"params":[1e309"#)["error"]["code"],
        -32700
    );
}

async fn two_agents(
    hub: &Hub,
    g: &Grant,
) -> (
    Arc<Mutex<AccountHub>>,
    Arc<obj::ObjHome>,
    Endpoint,
    Endpoint,
) {
    let (account, id, rx) = objectives_bridge(hub, g, "laptop", true).await;
    std::mem::forget(rx);
    let r = hub
        .call(
            &account,
            &id,
            request(
                9,
                "mirror",
                json!({"endpoints":[{"address":"local/other","kind":"agent","harness":"codex","presence":"online","parent_ep":null,"depth":0}]}),
            ),
            false,
        )
        .await;
    assert!(r.get("error").is_none(), "{r}");
    let local = account.lock().await;
    let home = local.obj_home().await.unwrap();
    let rows = local.all_endpoints().await.unwrap();
    home.host.refresh(rows.clone());
    let find = |h: &str| rows.iter().find(|e| e.handle == h).cloned().unwrap();
    let (a, b) = (find("impl"), find("other"));
    drop(local);
    (account, home, a, b)
}

fn wake(from: &Endpoint, to: &Endpoint) -> scp_objectives::engine::ObjRequest {
    scp_objectives::engine::ObjRequest {
        actor: from.id.clone(),
        to: to.id.clone(),
        kind: "message".into(),
        text: "wake up".into(),
        thread: "obj:item".into(),
        via: None,
        obj: None,
        strict: true,
        chat: false,
    }
}

#[tokio::test]
async fn a_request_past_the_pair_rate_is_refused_as_the_hub_words_it() {
    let (hub, g) = fixture_limits(&["pairPerMinute=1"]).await;
    let (account, home, a, b) = two_agents(&hub, &g).await;
    let host: &dyn scp_objectives::engine::ObjHost = home.host.as_ref();
    host.request(wake(&a, &b)).await.unwrap();
    account.lock().await.obj_flush().await;
    let refused = host.request(wake(&a, &b)).await.unwrap_err();
    assert_eq!(refused.code.as_str(), "rate_limited");
    assert!(
        refused.message.starts_with(
            "2 messages from acme/laptop/impl to acme/laptop/other in 60 s (limit 1): retry after "
        ),
        "{}",
        refused.message
    );
    assert!(refused.retry_after_s.is_some());
}

#[tokio::test]
async fn a_request_past_the_tree_rate_pauses_the_tree_and_tells_the_human() {
    let (hub, g) = fixture_limits(&["treePerMinute=1"]).await;
    let (account, home, a, b) = two_agents(&hub, &g).await;
    let host: &dyn scp_objectives::engine::ObjHost = home.host.as_ref();
    host.request(wake(&a, &b)).await.unwrap();
    account.lock().await.obj_flush().await;
    let refused = host.request(wake(&a, &b)).await.unwrap_err();
    assert_eq!(refused.code.as_str(), "loop_guard");
    assert_eq!(
        refused.message,
        "the tree of acme/laptop/impl sent too many messages and is paused for 10 minutes"
    );
    assert_eq!(refused.retry_after_s, Some(600));
    account.lock().await.obj_flush().await;
    let again = host.request(wake(&a, &b)).await.unwrap_err();
    assert_eq!(
        again.message,
        "the tree of acme/laptop/impl is paused: it sent too many messages; only the human can be messaged"
    );
    let local = account.lock().await;
    let human = local
        .endpoints()
        .await
        .unwrap()
        .into_iter()
        .find(|e| e.kind == "human" && e.machine.is_empty())
        .unwrap();
    let notices = local
        .store
        .open_deliveries(&local.account_id, &human.id, 0, crate::now_ms(), 100)
        .await
        .unwrap();
    let mut texts = Vec::new();
    for d in notices {
        let m = local
            .store
            .message(&local.account_id, &d.message_id)
            .await
            .unwrap()
            .unwrap();
        texts.push(m.envelope);
    }
    assert!(
        texts.iter().any(|t| t.contains(
            "relay paused the tree of acme/laptop/impl for 10 minutes: 1 messages in the last minute, 0 in the last hour. Messages to the human still pass."
        )),
        "{texts:?}"
    );
}

#[tokio::test]
async fn routed_messages_stay_with_the_sending_tree() {
    check_sending_tree("sqlite::memory:").await;
    with_postgres(|url| async move { check_sending_tree(&url).await }).await;
}

async fn with_postgres<F>(check: impl FnOnce(String) -> F)
where
    F: std::future::Future<Output = ()> + Send + 'static,
{
    let Ok(url) = std::env::var("SCP_RELAY_TEST_PG") else {
        return;
    };
    let admin = sqlx::postgres::PgPoolOptions::new()
        .max_connections(1)
        .connect(&url)
        .await
        .unwrap();
    let name = format!("scp_obj_{:016x}", rand::random::<u64>());
    let mut url = reqwest::Url::parse(&url).unwrap();
    url.set_path(&name);
    sqlx::query(&format!("CREATE DATABASE {name}"))
        .execute(&admin)
        .await
        .unwrap();
    let result = tokio::spawn(check(url.to_string())).await;
    sqlx::query(&format!("DROP DATABASE {name} WITH (FORCE)"))
        .execute(&admin)
        .await
        .unwrap();
    result.unwrap();
}

async fn check_sending_tree(url: &str) {
    use super::tests::view;
    let mut limits = crate::http::Limits::default();
    limits.apply("treePerHour=1").unwrap();
    let (hub, g) = fixture_at(url, limits, None).await;
    let (account, id, _rx) = objectives_bridge(&hub, &g, "laptop", true).await;
    let mut local = account.lock().await;
    let bridge = local.connections[&id].clone();
    let home = local.obj_home().await.unwrap();
    let host: &dyn scp_objectives::engine::ObjHost = home.host.as_ref();
    let placement = |parent: &str| {
        let mut child = view("worker");
        child["parent_ep"] = json!(parent);
        child["depth"] = json!(1);
        json!({"endpoints":[view("first"),view("second"),view("third"),child]})
    };
    let send = json!({"to":"laptop/impl","body":"hello"});
    local.mirror(&bridge, &placement("first")).await.unwrap();
    let rows = local.endpoints().await.unwrap();
    let find = |name: &str| rows.iter().find(|r| r.handle == name).unwrap();
    let (worker, target) = (find("worker"), find("impl"));
    assert_eq!(fields(worker)["tree"], "first");
    local
        .send_message(&bridge, &worker.id, &send, 0, false)
        .await
        .unwrap();

    local.mirror(&bridge, &placement("second")).await.unwrap();
    home.host.refresh(local.all_endpoints().await.unwrap());
    let message = host.request(wake(worker, target)).await.unwrap();
    local.obj_flush().await;
    let stored = hub.store.message(&g.user_id, &message).await.unwrap();
    assert!(stored.is_some());

    local.mirror(&bridge, &placement("third")).await.unwrap();
    home.host.refresh(local.all_endpoints().await.unwrap());
    local
        .send_message(&bridge, &worker.id, &send, 0, false)
        .await
        .unwrap();
    let first = host.request(wake(find("first"), target)).await.unwrap_err();
    assert_eq!(first.code.as_str(), "loop_guard");
    assert!(first.message.contains("sent too many messages"));
    let second = local
        .send_message(&bridge, &find("second").id, &send, 0, false)
        .await
        .unwrap_err();
    assert_eq!(second.message, "tree rate limit");

    let after = crate::now_ms() + 3_600_000;
    for root in ["first", "second"] {
        local
            .send_guards(
                find(root),
                std::slice::from_ref(target),
                "fresh",
                None,
                "message",
                after,
            )
            .await
            .unwrap();
    }
}

#[tokio::test]
async fn a_purged_side_chat_takes_its_messages_and_deliveries_with_it() {
    let (hub, g) = fixture().await;
    let (account, home, a, b) = two_agents(&hub, &g).await;
    let host: &dyn scp_objectives::engine::ObjHost = home.host.as_ref();
    let mut turn = wake(&a, &b);
    turn.thread = "chat:c1".into();
    host.request(turn.clone()).await.unwrap();
    let mut kept = turn;
    kept.thread = "chat:c2".into();
    host.request(kept).await.unwrap();
    account.lock().await.obj_flush().await;
    {
        let local = account.lock().await;
        assert_eq!(
            local
                .store
                .messages(&local.account_id, Some("chat:c1"), 0, 10)
                .await
                .unwrap()
                .len(),
            1
        );
    }
    host.purge_thread("chat:c1").await.unwrap();
    account.lock().await.obj_flush().await;
    let local = account.lock().await;
    assert_eq!(
        local
            .store
            .messages(&local.account_id, Some("chat:c1"), 0, 10)
            .await
            .unwrap()
            .len(),
        0
    );
    assert_eq!(
        local
            .store
            .messages(&local.account_id, Some("chat:c2"), 0, 10)
            .await
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        local
            .store
            .open_deliveries(&local.account_id, &b.id, 0, crate::now_ms(), 100)
            .await
            .unwrap()
            .len(),
        1
    );
}

#[tokio::test]
async fn concurrent_mail_checks_and_objectives_calls_share_one_home_after_restart() {
    let dir = std::env::temp_dir().join(crate::random("scp-obj-mail-"));
    let backend = ObjBackend::Sqlite(dir.clone());
    let (hub, g) = fixture().await;
    let restart = || {
        Hub::new(hub.store.clone(), crate::http::Limits::default()).with_objectives(backend.clone())
    };
    {
        let first = restart();
        let local = first.account(&g).await;
        let account = local.lock().await;
        assert!(account.mail_context().await.unwrap().is_none());
        account.obj_home().await.unwrap();
    }
    {
        let next = restart();
        let local = next.account(&g).await;
        let account = local.lock().await;
        let (a, b) = tokio::join!(account.mail_context(), account.mail_context());
        let (a, _) = a.unwrap().unwrap();
        let (b, _) = b.unwrap().unwrap();
        assert!(Arc::ptr_eq(&a, &b));
        assert!(Arc::ptr_eq(&a, &account.obj_home().await.unwrap()));
    }
    {
        let next = restart();
        let local = next.account(&g).await;
        let (home, _) = local.lock().await.mail_context().await.unwrap().unwrap();
        let weak = Arc::downgrade(&home);
        drop(home);
        next.accounts.lock().await.remove(&g.user_id);
        drop(local);
        assert!(weak.upgrade().is_none());
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn after_a_restart_maintenance_opens_the_objectives_of_every_account_that_keeps_them() {
    let dir = std::env::temp_dir().join(&crate::random("scp-obj-restart-")[..40]);
    std::fs::create_dir_all(&dir).unwrap();
    let url = format!("sqlite://{}", dir.join("relay.db").display());
    let backend = ObjBackend::beside(&url);
    let store = scp_relay_store::connect(&url).await.unwrap();
    let a = crate::admin::account(store.as_ref(), "acme").await.unwrap();
    let hub =
        Hub::new(store.clone(), crate::http::Limits::default()).with_objectives(backend.clone());
    call(
        &hub,
        &a,
        &member("ana", Role::Owner, false),
        "obj_space_create",
        json!({"slug":"scp","key":"SCP"}),
    )
    .await
    .unwrap();
    drop(hub);
    let restarted = Hub::new(store, crate::http::Limits::default()).with_objectives(backend);
    restarted.maintain_once(None).await;
    let loaded = restarted.accounts.lock().await.get(&a.id).cloned().unwrap();
    assert!(loaded.lock().await.obj.initialized());
    let _ = std::fs::remove_dir_all(&dir);
}

/// The Monday of this week, as a cycle's `starts_on`.
fn this_monday() -> String {
    let days = crate::now_ms().div_euclid(86_400_000);
    let monday = days - (days + 3).rem_euclid(7);
    let date = time::OffsetDateTime::from_unix_timestamp(monday * 86_400)
        .unwrap()
        .date();
    format!(
        "{:04}-{:02}-{:02}",
        date.year(),
        u8::from(date.month()),
        date.day()
    )
}

#[tokio::test]
async fn upkeep_a_failing_read_committed_still_reaches_the_dashboards() {
    let (hub, g) = fixture().await;
    let a = account(&hub, &g).await;
    let owner = member("member", Role::Owner, false);
    call(
        &hub,
        &a,
        &owner,
        "obj_space_create",
        json!({"slug":"scp","key":"SCP"}),
    )
    .await
    .unwrap();
    check_upkeep_on_error(&hub, &g, &a, &owner).await;
}

async fn check_upkeep_on_error(
    hub: &Hub,
    g: &Grant,
    a: &scp_relay_store::Account,
    owner: &ObjMember,
) {
    call(
        hub,
        a,
        owner,
        "obj_space_update",
        json!({"space":"scp","set":{"cycles":{"weeks":1,"starts_on":this_monday()}}}),
    )
    .await
    .unwrap();
    let cycles = call(
        hub,
        a,
        owner,
        "obj_records",
        json!({"type":"cycle","space":"scp"}),
    )
    .await
    .unwrap();
    let item = call(
        hub,
        a,
        owner,
        "obj_create",
        json!({"space":"scp","kind":"issue","title":"x","cycle":cycles["records"][0]["id"]}),
    )
    .await
    .unwrap();
    let local = hub.account(g).await;
    let mut frames = local.lock().await.dashboard.subscribe();
    local
        .lock()
        .await
        .obj
        .get()
        .unwrap()
        .host
        .skew
        .store(7 * 86_400_000, std::sync::atomic::Ordering::Relaxed);
    assert_eq!(
        call(
            hub,
            a,
            owner,
            "obj_get",
            json!({"item":item["id"],"include":["nothing"]})
        )
        .await
        .unwrap_err(),
        "invalid_params"
    );
    let mut seen = Vec::new();
    while let Ok(frame) = frames.try_recv() {
        seen.push(frame);
    }
    assert!(seen.iter().any(|f| f["type"] == "obj"), "{seen:?}");
}

#[tokio::test]
async fn staged_work_survives_a_restart_and_goes_out_with_the_next_flush() {
    let dir = std::env::temp_dir().join(&crate::random("scp-obj-staged-")[..40]);
    std::fs::create_dir_all(&dir).unwrap();
    let url = format!("sqlite://{}", dir.join("relay.db").display());
    let backend = ObjBackend::beside(&url);
    let store = scp_relay_store::connect(&url).await.unwrap();
    crate::admin::account(store.as_ref(), "acme").await.unwrap();
    let (acct, m) = crate::admin::member(store.as_ref(), "acme", "member", None, None)
        .await
        .unwrap();
    let (_, credential) = crate::admin::credential(&acct, &m, true, "test".into(), None);
    store.create_credential(credential.clone()).await.unwrap();
    let CredentialLookup::Active(identity) = store
        .credential_by_id(&credential.id, crate::now_ms())
        .await
        .unwrap()
    else {
        panic!("credential must be active");
    };
    let g = crate::http::grant(&identity);
    let hub =
        Hub::new(store.clone(), crate::http::Limits::default()).with_objectives(backend.clone());
    let (_, home, a, b) = two_agents(&hub, &g).await;
    let host: &dyn scp_objectives::engine::ObjHost = home.host.as_ref();
    let id = host.request(wake(&a, &b)).await.unwrap();
    drop(hub);
    let restarted =
        Hub::new(store.clone(), crate::http::Limits::default()).with_objectives(backend);
    restarted.maintain_once(None).await;
    assert!(store.message(&acct.id, &id).await.unwrap().is_some());
    assert_eq!(
        store
            .open_deliveries(&acct.id, &b.id, 0, crate::now_ms(), 100)
            .await
            .unwrap()
            .len(),
        1
    );
    let local = restarted
        .accounts
        .lock()
        .await
        .get(&acct.id)
        .cloned()
        .unwrap();
    let mut local = local.lock().await;
    local.obj_flush().await;
    assert_eq!(
        store
            .open_deliveries(&acct.id, &b.id, 0, crate::now_ms(), 100)
            .await
            .unwrap()
            .len(),
        1
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn a_refused_chat_turn_never_reaches_a_live_watcher() {
    let (hub, g) = fixture().await;
    let (account, home, _, _) = two_agents(&hub, &g).await;
    let mut frames = account.lock().await.dashboard.subscribe();
    let host: &dyn scp_objectives::engine::ObjHost = home.host.as_ref();
    let turn = |seq: i64| scp_objectives::engine::ObjChatMessageOut {
        chat: "c1".into(),
        owner: "mb_member".into(),
        space: "s".into(),
        message: serde_json::from_value(json!({"seq":seq,"from":"human","text":"hi"})).unwrap(),
    };
    host.chat_message(turn(1)).await.unwrap();
    host.chat_message(turn(2)).await.unwrap();
    home.host.drop_turn("c1", 2.0);
    account.lock().await.obj_flush().await;
    let mut seqs = Vec::new();
    while let Ok(frame) = frames.try_recv() {
        if frame["type"] == "obj_chat" {
            seqs.push(frame["message"]["seq"].clone());
        }
    }
    assert_eq!(seqs, vec![json!(1)]);
}

#[tokio::test]
async fn a_hold_that_expires_unreviewed_takes_its_chat_turn_back() {
    let (hub, g) = fixture().await;
    let (account, home, a, b) = two_agents(&hub, &g).await;
    let sql = home.engine.sql();
    sql.all(
        "INSERT INTO obj_chat_messages (chat, seq, from_kind, by, text, at) VALUES ('c1', 1, 'pending', 'mb_member', 'hi', 0)",
        &[],
    )
    .await
    .unwrap();
    let turn = json!({"chat":"c1","seq":1}).to_string();
    let ask = json!({"comment":"k1","to":null,"via":null,"obj":null}).to_string();
    home.host.set_state("hold:h1", Some(&turn)).await.unwrap();
    home.host.set_state("hold:h2", Some(&ask)).await.unwrap();
    let account_id = account.lock().await.account_id.clone();
    let now = crate::now_ms();
    for id in ["h1", "h2"] {
        hub.store
            .put_hold(
                &account_id,
                scp_relay_store::Hold {
                    id: id.into(),
                    from_ep: a.id.clone(),
                    client_id: None,
                    params: json!({"to":format!("local/{}", b.handle),"body":"hi"}).to_string(),
                    origin: json!({"machine":"laptop"}).to_string(),
                    verdict: json!({"verdict":"hold","categories":["private"],"to":[]}).to_string(),
                    created_at: now - 2_000,
                    expires_at: now - 1_000,
                    state: "held".into(),
                    by: None,
                    resolved_at: None,
                    review: None,
                },
            )
            .await
            .unwrap();
    }
    let kind = || async {
        sql.all(
            "SELECT from_kind FROM obj_chat_messages WHERE chat = 'c1' AND seq = 1",
            &[],
        )
        .await
        .unwrap()[0]
            .str("from_kind")
            .unwrap()
    };
    for _ in 0..2 {
        account.lock().await.sweep().await.unwrap();
        for id in ["h1", "h2"] {
            assert_eq!(
                hub.store
                    .hold(&account_id, id)
                    .await
                    .unwrap()
                    .unwrap()
                    .state,
                "expired"
            );
            assert_eq!(home.host.state(&format!("hold:{id}")).await.unwrap(), None);
        }
        assert_eq!(kind().await, "unsent");
    }
}

#[tokio::test]
async fn a_retry_while_its_first_send_runs_is_told_to_wait() {
    let (hub, g) = fixture().await;
    let a = account(&hub, &g).await;
    let (_, _, _rx) = objectives_bridge(&hub, &g, "laptop", true).await;
    let owner = member("member", Role::Owner, false);
    call(
        &hub,
        &a,
        &owner,
        "obj_space_create",
        json!({"slug":"scp","key":"SCP"}),
    )
    .await
    .unwrap();
    call(
        &hub,
        &a,
        &owner,
        "obj_space_member",
        json!({"space":"scp","principal":"acme/laptop/impl","role":"member"}),
    )
    .await
    .unwrap();
    let item = call(
        &hub,
        &a,
        &owner,
        "obj_create",
        json!({"space":"acme/scp","kind":"issue","title":"decide","agent":"acme/laptop/impl"}),
    )
    .await
    .unwrap();
    hub.account(&g)
        .await
        .lock()
        .await
        .obj_sending
        .insert("mb_member\u{0}ask-1".into());
    let ask = json!({"item":item["id"],"text":"A or B?","client_id":"ask-1"});
    assert_eq!(
        call(&hub, &a, &owner, "obj_ask", ask.clone())
            .await
            .unwrap_err(),
        "unavailable"
    );
    hub.account(&g).await.lock().await.obj_sending.clear();
    assert!(call(&hub, &a, &owner, "obj_ask", ask).await.unwrap()["message"].is_string());
}

#[tokio::test]
async fn a_chat_may_start_from_an_agent_its_objectives_machine_knows() {
    let (hub, g) = fixture().await;
    let (_, home, a, _) = two_agents(&hub, &g).await;
    let host: &dyn scp_objectives::engine::ObjHost = home.host.as_ref();
    assert!(host.endpoint(&a.id).await.unwrap().session.is_some());
}

#[tokio::test]
async fn a_reply_on_an_asks_thread_answers_the_ask_even_within_a_waits_last_interval() {
    let (hub, g) = fixture().await;
    let a = account(&hub, &g).await;
    let (laptop, lid, _rx) = objectives_bridge(&hub, &g, "laptop", true).await;
    let owner = member("member", Role::Owner, false);
    call(
        &hub,
        &a,
        &owner,
        "obj_space_create",
        json!({"slug":"scp","key":"SCP"}),
    )
    .await
    .unwrap();
    call(
        &hub,
        &a,
        &owner,
        "obj_space_member",
        json!({"space":"scp","principal":"acme/laptop/impl","role":"member"}),
    )
    .await
    .unwrap();
    let item = call(
        &hub,
        &a,
        &owner,
        "obj_create",
        json!({"space":"acme/scp","kind":"issue","title":"decide","agent":"acme/laptop/impl"}),
    )
    .await
    .unwrap();
    let asked = call(
        &hub,
        &a,
        &owner,
        "obj_ask",
        json!({"item":item["id"],"text":"A or B?"}),
    )
    .await
    .unwrap();
    let message = asked["message"].as_str().unwrap().to_owned();
    let reply = hub
        .call(
            &laptop,
            &lid,
            request(
                20,
                "forward",
                json!({"from":"impl","params":{"to":"acme/","kind":"reply","reply_to":message,"body":"B, because it is smaller"}}),
            ),
            false,
        )
        .await;
    assert!(reply.get("error").is_none(), "{reply}");
    let home = laptop.lock().await.obj_home().await.unwrap();
    let mut wait = obj::ObjWait::for_test(
        home.engine.clone(),
        hub.store.clone(),
        &g.user_id,
        "mb_member",
    );
    wait.set_deadline(tokio::time::Instant::now() + Duration::from_millis(200));
    wait.set_ask(asked["ask"]["id"].as_str().unwrap());
    let waited = wait.run().await.unwrap();
    assert_eq!(waited["pending"], false, "{waited}");
    assert!(waited["answer"].is_object(), "{waited}");
    let events = call(
        &hub,
        &a,
        &owner,
        "obj_events",
        json!({"space":"acme/scp","item":item["id"]}),
    )
    .await
    .unwrap();
    assert!(
        events["events"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["type"] == "answered"),
        "{events}"
    );
}

#[tokio::test]
async fn staged_requests_count_against_one_another_before_they_are_written() {
    let (hub, g) = fixture_limits(&["pairPerMinute=1"]).await;
    let (_, home, a, b) = two_agents(&hub, &g).await;
    let host: &dyn scp_objectives::engine::ObjHost = home.host.as_ref();
    host.request(wake(&a, &b)).await.unwrap();
    let refused = host.request(wake(&a, &b)).await.unwrap_err();
    assert_eq!(refused.code.as_str(), "rate_limited");
}

#[tokio::test]
async fn a_wait_reads_its_callers_authority_again_and_ends_when_it_is_gone() {
    let (hub, g) = fixture().await;
    let local = hub.account(&g).await;
    let home = local.lock().await.obj_home().await.unwrap();
    let wait = |principal: &str| {
        obj::ObjWait::for_test(
            home.engine.clone(),
            hub.store.clone(),
            &g.user_id,
            principal,
        )
    };
    let caller = |principal: &str, steward: bool| ObjCaller {
        principal: principal.into(),
        kind: ObjCallerKind::Member,
        steward,
        read_only: false,
    };
    let role = hub
        .store
        .members(&g.user_id)
        .await
        .unwrap()
        .into_iter()
        .find(|m| m.name == "member")
        .unwrap()
        .role;
    let kept = wait("mb_member")
        .reauthorized(caller("mb_member", false))
        .await
        .unwrap();
    assert_eq!(kept.steward, matches!(role, Role::Owner | Role::Admin));
    let dropped = wait("mb_member")
        .reauthorized(caller("mb_member", true))
        .await
        .unwrap();
    assert_eq!(dropped.steward, kept.steward);
    assert_eq!(
        wait("mb_ghost")
            .reauthorized(caller("mb_ghost", true))
            .await
            .unwrap_err()
            .code,
        "unauthorized"
    );
}

#[test]
fn a_wait_reads_its_seconds_as_javascript_numbers() {
    assert_eq!(obj::wait_ms(Some(&json!([1])), 25), 1000);
    assert_eq!(obj::wait_ms(Some(&json!("0x1")), 25), 1000);
    assert_eq!(obj::wait_ms(Some(&json!("Infinity")), 25), 25_000);
    assert_eq!(obj::wait_ms(Some(&json!(-3)), 25), 0);
    assert_eq!(obj::wait_ms(Some(&json!("x")), 25), 0);
}

fn delivers_of(rx: &mut mpsc::Receiver<String>) -> Vec<Value> {
    let mut out = Vec::new();
    while let Ok(text) = rx.try_recv() {
        for line in text.lines() {
            let v: Value = serde_json::from_str(line).unwrap_or(Value::Null);
            if v["method"] == "deliver" {
                out.push(v["params"].clone());
            }
        }
    }
    out
}

async fn held_ask(
    hub: &Hub,
    g: &Grant,
    legacy: bool,
) -> (
    Endpoint,
    Endpoint,
    scp_relay_store::Machine,
    scp_relay_store::Hold,
) {
    let a = account(hub, g).await;
    enlist(hub, &a, &member("next", Role::Member, false)).await;
    let store = &hub.store;
    let now = crate::now_ms();
    let sender = human_row(now - 2);
    let machine = scp_relay_store::Machine {
        name: "desk".into(),
        token_id: g.token_id.clone(),
        actor_id: g.actor_id.clone(),
        user_id: a.id.clone(),
        binding: Some("first".into()),
        kind: "bridge".into(),
        created_at: now - 2,
        last_seen: Some(now - 2),
    };
    let to = Endpoint {
        id: "target".into(),
        machine: machine.name.clone(),
        handle: "agent".into(),
        kind: "agent".into(),
        token_hash: None,
        created_at: now - 2,
        last_seen: Some(now - 2),
        fields: json!({"auth":"account+bridge","presence":"offline"}).to_string(),
    };
    let setup = HubWrite {
        machines: vec![machine.clone()],
        endpoints: vec![sender.clone(), to.clone()],
        ..HubWrite::default()
    };
    store.hub_write(&a.id, setup).await.unwrap();
    let local = hub.account(g).await;
    let home = local.lock().await.obj_home().await.unwrap();
    let ask = json!({"comment":"k1","to":to.id,"via":null,"obj":{"type":"asked","item":"item"}});
    home.host
        .set_state("hold:h1", Some(&ask.to_string()))
        .await
        .unwrap();
    let mut params = json!({"to":"desk/agent","kind":"request","body":"question"});
    let mut origin = json!({"machine":"","tty":true});
    if legacy {
        params["thread"] = json!("obj:item");
        params["client_id"] = json!("h1");
    } else {
        let holder = obj_host::MailHolder::read(
            Some(store.as_ref()),
            &a.id,
            &to,
            std::slice::from_ref(&machine),
        )
        .await
        .unwrap();
        origin["obj_holder"] = json!(holder);
        origin["obj_tag"] = json!([null, ask["obj"]]);
        params["client_id"] = json!("c1");
    }
    let hold = scp_relay_store::Hold {
        id: "h1".into(),
        from_ep: sender.id.clone(),
        client_id: params["client_id"].as_str().map(str::to_owned),
        params: params.to_string(),
        origin: origin.to_string(),
        verdict: json!({"verdict":"hold","categories":["private"],"to":["desk/agent"]}).to_string(),
        created_at: now - 1,
        expires_at: now + 60_000,
        state: "held".into(),
        by: None,
        resolved_at: None,
        review: None,
    };
    store.put_hold(&a.id, hold.clone()).await.unwrap();
    assert!(store.deliveries(&a.id, &to.id, 0).await.unwrap().is_empty());
    (sender, to, machine, hold)
}

async fn rebind_ask(hub: &Hub, g: &Grant, mut machine: scp_relay_store::Machine) {
    machine.actor_id = "next".into();
    machine.binding = Some("replacement".into());
    machine.last_seen = Some(crate::now_ms());
    hub.store.put_machine(&g.user_id, machine).await.unwrap();
}

#[tokio::test]
async fn legacy_hold_drops_after_a_store_rebind_with_an_empty_inbox() {
    let judge = JudgeSetup::new(Some("test"), None, None, |_| Some("test".into())).unwrap();
    let (hub, g) = fixture_judged(&[], judge).await;
    let a = account(&hub, &g).await;
    let (sender, to, machine, _) = held_ask(&hub, &g, true).await;
    rebind_ask(&hub, &g, machine).await;

    let error = hub
        .judge_release(&a, "h1", false, "owner")
        .await
        .unwrap_err();
    assert_eq!(error, obj::recipient_changed().wire());
    let hold = hub.store.hold(&a.id, "h1").await.unwrap().unwrap();
    assert_eq!(hold.state, "refused");
    let home = hub.account(&g).await.lock().await.obj_home().await.unwrap();
    assert_eq!(home.host.state("hold:h1").await.unwrap(), None);
    assert_carry_drop(&hub, &g, &sender, &to, "h1").await;
}

#[tokio::test]
async fn ordinary_holds_check_the_bare_handle_on_the_senders_machine() {
    for params in [
        json!({"to":"other","body":"question","kind":"request","thread":"obj:ordinary"}),
        json!({"to":"other","body":"turn","thread":"chat:ordinary"}),
    ] {
        for changed in [false, true] {
            let judge = Arc::new(GatedJudge {
                gate: Arc::new(tokio::sync::Semaphore::new(1)),
                calls: AtomicUsize::new(0),
                hold_next: AtomicBool::new(true),
            });
            let setup = JudgeSetup::with_client("openai/test-judge", judge);
            let (hub, g) = fixture_judged(&[], Some(setup)).await;
            let a = account(&hub, &g).await;
            hub.store
                .set_judge_enabled(&a.id, true, crate::now_ms())
                .await
                .unwrap();
            let (local, _, sender, to) = two_agents(&hub, &g).await;
            let conn = Connection {
                machine: sender.machine.clone(),
                ..Connection::default()
            };
            let held = local
                .lock()
                .await
                .judged_send(&conn, &sender.id, &params, 0)
                .await
                .unwrap();
            let id = held["held"]["hold_id"].as_str().unwrap();
            let hold = hub.store.hold(&a.id, id).await.unwrap().unwrap();
            assert_eq!(hold.state, "held");
            if changed {
                let key = format!("obj_holder:{}", to.id);
                let at = (hold.created_at + 1).to_string();
                hub.store.put_state(&a.id, &key, Some(&at)).await.unwrap();
            }
            let result = hub.judge_release(&a, id, false, "owner").await;
            let retry = hub.judge_release(&a, id, false, "owner").await;
            assert_eq!(retry.unwrap_err()["data"]["code"], "not_found");
            let saved = hub.store.hold(&a.id, id).await.unwrap().unwrap();
            if changed {
                assert_eq!(result.unwrap_err(), obj::recipient_changed().wire());
                assert_eq!(saved.state, "refused");
                assert_carry_drop(&hub, &g, &sender, &to, id).await;
            } else {
                let result = result.unwrap();
                assert_eq!(saved.state, "released");
                let mail = hub.store.deliveries(&a.id, &to.id, 0).await.unwrap();
                assert_eq!(mail.len(), 1);
                assert_eq!(result["id"], mail[0].message_id);
            }
        }
    }
}

#[tokio::test]
async fn legacy_hold_without_a_record_checks_the_ask_recipient() {
    legacy_hold_without_record(false).await;
}

#[tokio::test]
async fn legacy_hold_without_a_record_checks_the_chat_recipient() {
    legacy_hold_without_record(true).await;
}

async fn legacy_hold_without_record(chat: bool) {
    for changed in [false, true] {
        let judge = JudgeSetup::new(Some("test"), None, None, |_| Some("test".into())).unwrap();
        let (hub, g) = fixture_judged(&[], judge).await;
        let a = account(&hub, &g).await;
        let (sender, to, machine, mut hold) = held_ask(&hub, &g, true).await;
        let home = hub.account(&g).await.lock().await.obj_home().await.unwrap();
        home.host.set_state("hold:h1", None).await.unwrap();
        if chat {
            hold.params = json!({
                "to":"desk/agent","body":"turn","thread":"chat:c1","client_id":"h1"
            })
            .to_string();
            assert!(hub.store.update_hold(&a.id, hold, "held").await.unwrap());
        }
        if changed {
            rebind_ask(&hub, &g, machine).await;
        }
        let result = hub.judge_release(&a, "h1", false, "owner").await;
        let retry = hub.judge_release(&a, "h1", false, "owner").await;
        assert_eq!(retry.unwrap_err()["data"]["code"], "not_found");
        let saved = hub.store.hold(&a.id, "h1").await.unwrap().unwrap();
        if changed {
            assert_eq!(result.unwrap_err(), obj::recipient_changed().wire());
            assert_eq!(saved.state, "refused");
            assert_carry_drop(&hub, &g, &sender, &to, "h1").await;
        } else {
            let result = result.unwrap();
            assert_eq!(saved.state, "released");
            let mail = hub.store.deliveries(&a.id, &to.id, 0).await.unwrap();
            assert_eq!(mail.len(), 1);
            assert_eq!(result["id"], mail[0].message_id);
        }
    }
}

#[tokio::test]
async fn legacy_hold_checks_the_recipient_even_with_objectives_off() {
    let judge = JudgeSetup::new(Some("test"), None, None, |_| Some("test".into())).unwrap();
    let (hub, g) = fixture_judged(&[], judge).await;
    let a = account(&hub, &g).await;
    let (sender, to, machine, _) = held_ask(&hub, &g, true).await;
    rebind_ask(&hub, &g, machine).await;
    let off = hub.rebuilt(None).with_objectives(ObjBackend::Off);
    let result = off.judge_release(&a, "h1", false, "owner").await;
    assert_eq!(result.unwrap_err(), obj::recipient_changed().wire());
    assert_carry_drop(&off, &g, &sender, &to, "h1").await;
}

#[tokio::test]
async fn legacy_hold_stays_reviewable_when_the_objectives_store_cannot_open() {
    let judge = JudgeSetup::new(Some("test"), None, None, |_| Some("test".into())).unwrap();
    let (hub, g) = fixture_judged(&[], judge).await;
    let a = account(&hub, &g).await;
    let (_, to, _, hold) = held_ask(&hub, &g, true).await;
    let dir = std::env::temp_dir().join(crate::random("scp-obj-hold-"));
    let schema = obj::ObjStores::schema(&a.id);
    let name = schema.strip_prefix("obj_").unwrap();
    // A directory in place of the account file passes the existence check.
    std::fs::create_dir_all(dir.join(format!("{name}.db"))).unwrap();
    let broken = hub
        .rebuilt(None)
        .with_objectives(ObjBackend::Sqlite(dir.clone()));
    let failed = broken.judge_release(&a, "h1", false, "owner").await;
    std::fs::remove_dir_all(dir).unwrap();
    let error = failed.unwrap_err();
    assert_eq!(error["data"]["code"], "unavailable");
    assert_eq!(error["data"]["retry_after"], 1);
    assert_eq!(hub.store.hold(&a.id, "h1").await.unwrap(), Some(hold));
    let mail = hub.store.deliveries(&a.id, &to.id, 0).await.unwrap();
    assert!(mail.is_empty());
    let retry = hub.judge_release(&a, "h1", false, "owner").await.unwrap();
    let mail = hub.store.deliveries(&a.id, &to.id, 0).await.unwrap();
    assert_eq!(mail.len(), 1);
    assert_eq!(retry["id"], mail[0].message_id);
}

#[tokio::test]
async fn legacy_hold_stays_reviewable_when_the_objectives_record_read_fails() {
    let judge = JudgeSetup::new(Some("test"), None, None, |_| Some("test".into())).unwrap();
    let (hub, g) = fixture_judged(&[], judge).await;
    let a = account(&hub, &g).await;
    let (sender, to, machine, hold) = held_ask(&hub, &g, true).await;
    rebind_ask(&hub, &g, machine).await;
    let home = hub.account(&g).await.lock().await.obj_home().await.unwrap();
    let sql = home.engine.sql();
    sql.all("ALTER TABLE obj_host_state RENAME TO saved_state", &[])
        .await
        .unwrap();
    let failed = hub.judge_release(&a, "h1", false, "owner").await;
    let error = failed.unwrap_err();
    assert_eq!(error["data"]["code"], "unavailable");
    assert_eq!(error["data"]["retry_after"], 1);
    assert_eq!(hub.store.hold(&a.id, "h1").await.unwrap(), Some(hold));
    for ep in [&sender, &to] {
        let mail = hub.store.deliveries(&a.id, &ep.id, 0).await.unwrap();
        assert!(mail.is_empty());
    }
    sql.all("ALTER TABLE saved_state RENAME TO obj_host_state", &[])
        .await
        .unwrap();
    let retry = hub.judge_release(&a, "h1", false, "owner").await;
    assert_eq!(retry.unwrap_err(), obj::recipient_changed().wire());
    assert_carry_drop(&hub, &g, &sender, &to, "h1").await;
}

#[tokio::test]
async fn carry_drop_survives_a_lost_release_response_and_keyed_retries_with_judging_off() {
    let judge = JudgeSetup::new(Some("test"), None, None, |_| Some("test".into())).unwrap();
    let (hub, g) = fixture_judged(&[], judge).await;
    let a = account(&hub, &g).await;
    let (sender, to, machine, hold) = held_ask(&hub, &g, false).await;
    rebind_ask(&hub, &g, machine).await;
    let _ = hub.judge_release(&a, &hold.id, false, "owner").await;
    let hub = hub.rebuilt(None);
    let again = hub.judge_release(&a, &hold.id, false, "owner").await;
    assert_eq!(again.unwrap_err()["data"]["code"], "not_found");
    let saved = hub.store.hold(&a.id, &hold.id).await.unwrap().unwrap();
    assert_eq!(saved.state, "refused");
    assert!(saved.review.is_none());
    assert!(!saved.params.contains("question"));
    let local = hub.account(&g).await;
    let mut local = local.lock().await;
    assert!(!local.judging().await.unwrap());
    let conn = Connection {
        tty: true,
        ..Connection::default()
    };
    let mut params: Value = serde_json::from_str(&hold.params).unwrap();
    let retry = local.judged_send(&conn, &sender.id, &params, 0).await;
    assert_eq!(retry.unwrap_err().wire(), obj::recipient_changed().wire());
    params["body"] = json!("another question");
    let changed = local.judged_send(&conn, &sender.id, &params, 0).await;
    assert_eq!(changed.unwrap_err().code, "invalid_params");
    assert_carry_drop(&hub, &g, &sender, &to, &hold.id).await;
}

#[tokio::test]
async fn carry_drop_rolls_back_if_the_sender_notice_fails() {
    failed_carry_drop("INSERT ON messages WHEN NEW.from_ep='system'").await;
}

#[tokio::test]
async fn carry_drop_rolls_back_if_the_hold_update_fails() {
    failed_carry_drop("UPDATE ON judge_holds WHEN NEW.state='refused'").await;
}

#[tokio::test]
async fn carry_drop_rolls_back_if_the_retry_write_fails() {
    failed_carry_drop("INSERT ON judge_sent").await;
}

async fn carry_store() -> (Arc<Hub>, Grant, sqlx::SqlitePool, std::path::PathBuf) {
    let dir = std::env::temp_dir().join(crate::random("scp-obj-drop-"));
    std::fs::create_dir_all(&dir).unwrap();
    let url = format!("sqlite://{}", dir.join("relay.db").display());
    let judge = JudgeSetup::new(Some("test"), None, None, |_| Some("test".into())).unwrap();
    let (hub, g) = fixture_at(&url, crate::http::Limits::default(), judge).await;
    let db = sqlx::SqlitePool::connect(&url).await.unwrap();
    (hub, g, db, dir)
}

#[tokio::test]
async fn carry_drop_rechecks_legacy_evidence_in_the_release_transaction() {
    let (hub, g, db, dir) = carry_store().await;
    let a = account(&hub, &g).await;
    let (sender, to, machine, hold) = held_ask(&hub, &g, true).await;
    sqlx::query(
        "CREATE TRIGGER changed AFTER INSERT ON messages WHEN NEW.kind='request'
         BEGIN UPDATE hub_state SET payload='9223372036854775807'
         WHERE account_id=NEW.account_id AND key='obj_binding:desk'; END",
    )
    .execute(&db)
    .await
    .unwrap();
    let failed = hub.judge_release(&a, &hold.id, false, "owner").await;
    assert_eq!(failed.unwrap_err()["data"]["code"], "unavailable");
    assert_eq!(hub.store.hold(&a.id, "h1").await.unwrap(), Some(hold));
    rebind_ask(&hub, &g, machine).await;
    let retry = hub.judge_release(&a, "h1", false, "owner").await;
    assert_eq!(retry.unwrap_err(), obj::recipient_changed().wire());
    assert_carry_drop(&hub, &g, &sender, &to, "h1").await;
    db.close().await;
    drop(hub);
    std::fs::remove_dir_all(dir).unwrap();
}

async fn failed_carry_drop(on: &str) {
    let (hub, g, db, dir) = carry_store().await;
    let a = account(&hub, &g).await;
    let (sender, to, machine, hold) = held_ask(&hub, &g, false).await;
    rebind_ask(&hub, &g, machine).await;
    sqlx::query(&format!(
        "CREATE TRIGGER reject_drop BEFORE {on} BEGIN SELECT RAISE(ABORT, 'no drop'); END"
    ))
    .execute(&db)
    .await
    .unwrap();
    let failed = hub.judge_release(&a, &hold.id, false, "owner").await;
    assert_eq!(failed.unwrap_err()["data"]["code"], "unavailable");
    let store = &hub.store;
    assert_eq!(store.hold(&a.id, "h1").await.unwrap(), Some(hold));
    assert!(
        store
            .deliveries(&a.id, &sender.id, 0)
            .await
            .unwrap()
            .is_empty()
    );
    assert!(
        store
            .judge_sent(&a.id, &sender.id, "c1", 0)
            .await
            .unwrap()
            .is_none()
    );
    let audit = store
        .events(&a.id, scp_relay_store::EventLog::Audit, 0)
        .await
        .unwrap();
    assert!(!audit.iter().any(|e| e.kind == "objectives_mail_dropped"));
    sqlx::query("DROP TRIGGER reject_drop")
        .execute(&db)
        .await
        .unwrap();
    let retry = hub.judge_release(&a, "h1", false, "owner").await;
    assert_eq!(retry.unwrap_err(), obj::recipient_changed().wire());
    assert_carry_drop(&hub, &g, &sender, &to, "h1").await;
    db.close().await;
    drop(hub);
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn legacy_staged_wake_reaches_an_unchanged_holder() {
    legacy_staged_wake(false).await;
}

#[tokio::test]
async fn legacy_staged_wake_notifies_once_after_a_holder_change_with_an_empty_inbox() {
    legacy_staged_wake(true).await;
}

async fn legacy_staged_wake(changed: bool) {
    let (hub, g) = fixture().await;
    let (account, home, sender, mut to) = two_agents(&hub, &g).await;
    let mut local = account.lock().await;
    let claim = |member: &str, at: i64| HubWrite {
        claim_members: vec![(to.id.clone(), member.to_owned())],
        holder_at: Some(at),
        ..HubWrite::default()
    };
    hub.store
        .hub_write(&g.user_id, claim("first", to.created_at))
        .await
        .unwrap();
    let id = validation::new_id("msg_");
    let mut request = json!(wake(&sender, &to));
    request["obj"] = json!({"space":"work","item":"item","seq":1,"type":"woke"});
    let payload = json!({"id":id,"sender":sender.id,"to":to.id,"request":request});
    home.host.stage("request", &payload).await.unwrap();
    home.host.stage("request", &payload).await.unwrap();
    let later = crate::now_ms() + 1;
    to.last_seen = Some(later);
    hub.store
        .put_endpoint(&g.user_id, to.clone())
        .await
        .unwrap();
    if changed {
        hub.store
            .hub_write(&g.user_id, claim("next", later))
            .await
            .unwrap();
    }
    local.obj_flush().await;
    assert!(home.host.staged(1).await.unwrap().is_empty());
    if changed {
        assert_carry_drop(&hub, &g, &sender, &to, &id).await;
    } else {
        let mail = hub.store.deliveries(&g.user_id, &to.id, 0).await.unwrap();
        assert_eq!(mail.len(), 1);
        assert_eq!(mail[0].message_id, id);
        assert!(
            hub.store
                .deliveries(&g.user_id, &sender.id, 0)
                .await
                .unwrap()
                .is_empty()
        );
    }
}

async fn assert_carry_drop(hub: &Hub, g: &Grant, sender: &Endpoint, to: &Endpoint, id: &str) {
    let mail = hub.store.deliveries(&g.user_id, &to.id, 0).await.unwrap();
    assert!(mail.is_empty());
    let notices = hub
        .store
        .deliveries(&g.user_id, &sender.id, 0)
        .await
        .unwrap();
    assert_eq!(notices.len(), 1);
    let notice = hub
        .store
        .message(&g.user_id, &notices[0].message_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(notice.kind, "status");
    assert!(notice.envelope.contains(id));
    assert!(notice.envelope.contains("the objectives recipient changed"));
    let events = hub
        .store
        .events(&g.user_id, scp_relay_store::EventLog::Audit, 0)
        .await
        .unwrap();
    let mut drops = events
        .iter()
        .filter(|e| e.kind == "objectives_mail_dropped");
    let drop = drops.next().unwrap();
    assert_eq!(drop.endpoint.as_ref(), Some(&to.id));
    assert_eq!(
        serde_json::from_str::<Value>(&drop.detail).unwrap(),
        json!({"deliveries":1,"reason":"carry"})
    );
    assert!(drops.next().is_none());
}

#[tokio::test]
async fn staged_assignment_and_wake_drop_once_when_the_binding_changes_member() {
    let (hub, g) = fixture().await;
    let (account, _, mut rx) = objectives_bridge(&hub, &g, "laptop", true).await;
    let mut local = account.lock().await;
    let caller = local
        .obj_member_caller(Some("member"), Some(Role::Owner), false, Some("member"))
        .await
        .unwrap();
    for (method, params) in [
        ("obj_space_create", json!({"slug":"work","key":"WORK"})),
        (
            "obj_space_member",
            json!({"space":"work","principal":"acme/laptop/impl","role":"member"}),
        ),
    ] {
        local.obj_engine(&caller, method, params).await.unwrap();
    }
    let item = local
        .obj_engine(
            &caller,
            "obj_create",
            json!({"space":"work","kind":"issue","title":"Work","agent":"acme/laptop/impl"}),
        )
        .await
        .unwrap();
    local
        .obj_engine(&caller, "obj_wake", json!({"item":item["id"]}))
        .await
        .unwrap();
    let home = local.obj_home().await.unwrap();
    let staged = home.host.staged(10).await.unwrap();
    assert!(staged.iter().any(|entry| entry.kind == "deliver"));
    let wake = staged.last().unwrap();
    assert_eq!(wake.kind, "request");
    // Simulate retrying the head after its audit committed.
    home.host.stage(&wake.kind, &wake.payload).await.unwrap();
    let mut machine = hub.store.machines(&g.user_id).await.unwrap().remove(0);
    machine.actor_id = "other".into();
    machine.binding = Some("replacement".into());
    hub.store.put_machine(&g.user_id, machine).await.unwrap();
    local.obj_flush().await;
    assert!(home.host.staged(1).await.unwrap().is_empty());
    assert!(obj_delivers(&mut rx).is_empty());
    let notices: Vec<_> = hub
        .store
        .messages(&g.user_id, None, 0, 100)
        .await
        .unwrap()
        .into_iter()
        .filter(|m| m.kind == "status" && m.envelope.contains("the objectives recipient changed"))
        .collect();
    assert_eq!(notices.len(), 2);
    for entry in &staged {
        let id = string(&entry.payload, "id");
        assert!(notices.iter().any(|m| m.envelope.contains(id)));
    }
    let endpoint = item["agent"].as_str().unwrap();
    assert!(
        hub.store
            .deliveries(&g.user_id, endpoint, 0)
            .await
            .unwrap()
            .is_empty()
    );
    let drops: Vec<_> = hub
        .store
        .events(&g.user_id, scp_relay_store::EventLog::Audit, 0)
        .await
        .unwrap()
        .into_iter()
        .filter(|event| event.kind == "objectives_mail_dropped")
        .collect();
    assert_eq!(drops.len(), 2);
    for row in drops {
        assert_eq!(row.endpoint.as_deref(), Some(endpoint));
        assert_eq!(row.reference, None);
        assert_eq!(
            serde_json::from_str::<Value>(&row.detail).unwrap(),
            json!({"deliveries":1,"reason":"carry"})
        );
    }
}

#[tokio::test]
async fn a_staged_message_goes_only_to_agents_that_may_still_read_its_event() {
    let (hub, g) = fixture().await;
    let a = account(&hub, &g).await;
    let (laptop, _, mut rx) = objectives_bridge(&hub, &g, "laptop", true).await;
    let owner = member("member", Role::Owner, false);
    call(
        &hub,
        &a,
        &owner,
        "obj_space_create",
        json!({"slug":"scp","key":"SCP","access":"private"}),
    )
    .await
    .unwrap();
    call(
        &hub,
        &a,
        &owner,
        "obj_space_member",
        json!({"space":"scp","principal":"acme/laptop/impl","role":"member"}),
    )
    .await
    .unwrap();
    delivers_of(&mut rx);
    let caller = {
        let mut local = laptop.lock().await;
        local
            .obj_member_caller(Some("member"), Some(Role::Owner), false, Some("member"))
            .await
            .unwrap()
    };
    {
        let local = laptop.lock().await;
        let home = local.obj_home().await.unwrap();
        home.host.refresh(local.all_endpoints().await.unwrap());
        home.engine
            .call(
                &caller,
                "obj_create",
                json!({"space":"acme/scp","kind":"issue","title":"secret plan","agent":"acme/laptop/impl"}),
            )
            .await
            .unwrap();
    }
    call(
        &hub,
        &a,
        &owner,
        "obj_space_member",
        json!({"space":"scp","principal":"acme/laptop/impl","remove":true}),
    )
    .await
    .unwrap();
    let sent = delivers_of(&mut rx);
    assert!(
        !sent
            .iter()
            .any(|d| d["message"]["obj"]["type"] == "assigned"),
        "{sent:?}"
    );
}

#[tokio::test]
async fn cancelling_a_staging_transaction_marks_work_after_a_racing_empty_drain() {
    let (hub, g) = fixture().await;
    let account = hub.account(&g).await;
    let home = account.lock().await.obj_home().await.unwrap();
    let (staged, reached) = oneshot::channel();
    let host = &home.host;
    let mut write = home.engine.sql().transaction(Box::pin(async move {
        host.stage("purge", &json!({"thread":"chat:gone"})).await?;
        staged.send(()).unwrap();
        std::future::pending().await
    }));
    tokio::select! {
        hit = reached => hit.unwrap(),
        out = &mut write => panic!("transaction ended before cancellation: {out:?}"),
    }
    // A concurrent empty SELECT may clear the marker before the INSERT is visible.
    assert_ne!(home.host.staged_pending.swap(0, Ordering::AcqRel), 0);
    drop(write);
    assert!(home.host.needs_flush());
    account.lock().await.obj_flush().await;
    assert!(!home.host.needs_flush());
    assert!(home.host.staged(1).await.unwrap().is_empty());
}

#[tokio::test]
async fn live_work_a_flush_could_not_publish_stays_for_the_next() {
    let (hub, g) = fixture().await;
    let (account, home, _, _) = two_agents(&hub, &g).await;
    home.host
        .out
        .lock()
        .unwrap()
        .unstaged
        .push(("fail".into(), json!({})));
    let host: &dyn scp_objectives::engine::ObjHost = home.host.as_ref();
    host.chat_message(scp_objectives::engine::ObjChatMessageOut {
        chat: "c1".into(),
        owner: "mb_member".into(),
        space: "s".into(),
        message: serde_json::from_value(json!({"seq":1,"from":"human","text":"hi"})).unwrap(),
    })
    .await
    .unwrap();
    account.lock().await.obj_flush().await;
    let kept = home.host.take();
    assert_eq!(kept.unstaged.len(), 1);
    assert_eq!(kept.messages.len(), 1);
}

#[tokio::test]
async fn a_staged_wake_routes_again_from_its_stored_message_and_is_stored_for_a_gone_recipient() {
    let (hub, g) = fixture().await;
    let (account, id, mut rx) = objectives_bridge(&hub, &g, "laptop", true).await;
    let mirror = hub
        .call(
            &account,
            &id,
            request(
                9,
                "mirror",
                json!({"endpoints":[{"address":"local/other","kind":"agent","harness":"codex","presence":"online","parent_ep":null,"depth":0}]}),
            ),
            false,
        )
        .await;
    assert!(mirror.get("error").is_none(), "{mirror}");
    delivers_of(&mut rx);
    let mut local = account.lock().await;
    let home = local.obj_home().await.unwrap();
    let rows = local.all_endpoints().await.unwrap();
    home.host.refresh(rows.clone());
    let find = |h: &str| rows.iter().find(|e| e.handle == h).cloned().unwrap();
    let (a, b) = (find("impl"), find("other"));
    let host: &dyn scp_objectives::engine::ObjHost = home.host.as_ref();
    let message = host.request(wake(&a, &b)).await.unwrap();
    local.obj_flush().await;
    let staged = json!({"id":message,"sender":a.id,"to":b.id,"request":wake(&a, &b)});
    home.host.stage("request", &staged).await.unwrap();
    local.obj_flush().await;
    let again: Vec<_> = delivers_of(&mut rx)
        .into_iter()
        .filter(|d| d["message"]["id"] == message.as_str())
        .collect();
    assert_eq!(again.len(), 2);
    let ghost =
        json!({"id":"msg_to_a_gone_agent","sender":a.id,"to":"ep_gone","request":wake(&a, &b)});
    home.host.stage("request", &ghost).await.unwrap();
    local.obj_flush().await;
    assert!(
        local
            .store
            .message(&local.account_id, "msg_to_a_gone_agent")
            .await
            .unwrap()
            .is_some()
    );
}

#[tokio::test]
async fn replies_to_different_asks_handed_over_together_each_answer_their_ask() {
    let (hub, g) = fixture().await;
    let a = account(&hub, &g).await;
    let (laptop, _, _rx) = objectives_bridge(&hub, &g, "laptop", true).await;
    let owner = member("member", Role::Owner, false);
    call(
        &hub,
        &a,
        &owner,
        "obj_space_create",
        json!({"slug":"scp","key":"SCP"}),
    )
    .await
    .unwrap();
    call(
        &hub,
        &a,
        &owner,
        "obj_space_member",
        json!({"space":"scp","principal":"acme/laptop/impl","role":"member"}),
    )
    .await
    .unwrap();
    let mut asks = Vec::new();
    for title in ["decide", "choose"] {
        let item = call(
            &hub,
            &a,
            &owner,
            "obj_create",
            json!({"space":"acme/scp","kind":"issue","title":title,"agent":"acme/laptop/impl"}),
        )
        .await
        .unwrap();
        let asked = call(
            &hub,
            &a,
            &owner,
            "obj_ask",
            json!({"item":item["id"],"text":"A or B?"}),
        )
        .await
        .unwrap();
        asks.push((item, asked));
    }
    let impl_id = {
        let local = laptop.lock().await;
        local
            .all_endpoints()
            .await
            .unwrap()
            .into_iter()
            .find(|e| e.handle == "impl")
            .unwrap()
            .id
    };
    {
        let mut local = laptop.lock().await;
        let mut handoffs = Vec::new();
        for (_, asked) in &asks {
            handoffs.push(
                local
                    .obj_answer_handoff(asked["message"].as_str().unwrap(), &impl_id, "B")
                    .await
                    .unwrap(),
            );
        }
        for (key, value) in &handoffs {
            local
                .store
                .put_state(&local.account_id, key, value.as_deref())
                .await
                .unwrap();
        }
        local.obj_sweep().await;
        let keys: Vec<String> = handoffs.into_iter().map(|(key, _)| key).collect();
        assert!(
            local
                .store
                .states(&local.account_id, &keys)
                .await
                .unwrap()
                .is_empty()
        );
    }
    for (item, _) in &asks {
        let events = call(
            &hub,
            &a,
            &owner,
            "obj_events",
            json!({"space":"acme/scp","item":item["id"]}),
        )
        .await
        .unwrap();
        assert!(
            events["events"]
                .as_array()
                .unwrap()
                .iter()
                .any(|e| e["type"] == "answered"),
            "{events}"
        );
    }
}

#[tokio::test]
async fn a_send_whose_final_result_was_not_recorded_answers_with_it_once_it_is() {
    let (hub, g) = fixture().await;
    let a = account(&hub, &g).await;
    let (_, _, _rx) = objectives_bridge(&hub, &g, "laptop", true).await;
    let owner = member("member", Role::Owner, false);
    call(
        &hub,
        &a,
        &owner,
        "obj_space_create",
        json!({"slug":"scp","key":"SCP"}),
    )
    .await
    .unwrap();
    call(
        &hub,
        &a,
        &owner,
        "obj_space_member",
        json!({"space":"scp","principal":"acme/laptop/impl","role":"member"}),
    )
    .await
    .unwrap();
    let item = call(
        &hub,
        &a,
        &owner,
        "obj_create",
        json!({"space":"acme/scp","kind":"issue","title":"decide","agent":"acme/laptop/impl"}),
    )
    .await
    .unwrap();
    let ask = json!({"item":item["id"],"text":"A or B?","client_id":"ask-9"});
    let first = call(&hub, &a, &owner, "obj_ask", ask.clone())
        .await
        .unwrap();
    let mut recorded = first.clone();
    recorded["message"] = json!("msg_recorded_late");
    {
        let local = hub.account(&g).await;
        let mut local = local.lock().await;
        local.obj_sending.insert("mb_member\u{0}ask-9".into());
        local
            .obj_unsettled
            .insert("mb_member\u{0}ask-9".into(), recorded.clone());
    }
    assert_eq!(
        call(&hub, &a, &owner, "obj_ask", ask.clone())
            .await
            .unwrap(),
        recorded
    );
    assert_eq!(
        call(&hub, &a, &owner, "obj_ask", ask).await.unwrap(),
        recorded
    );
}

#[tokio::test]
async fn a_wait_never_reads_past_its_deadline() {
    let (hub, g) = fixture().await;
    let local = hub.account(&g).await;
    let home = local.lock().await.obj_home().await.unwrap();
    let mut wait = obj::ObjWait::for_test(
        home.engine.clone(),
        hub.store.clone(),
        &g.user_id,
        "mb_member",
    );
    wait.set_deadline(tokio::time::Instant::now() + Duration::from_millis(60));
    let started = tokio::time::Instant::now();
    wait.run().await.unwrap();
    assert!(started.elapsed() < Duration::from_millis(200));
}

#[tokio::test]
async fn a_request_whose_change_rolled_back_reserves_nothing() {
    let (hub, g) = fixture_limits(&["pairPerMinute=1"]).await;
    let (_, home, a, b) = two_agents(&hub, &g).await;
    let host = home.host.clone();
    let (ra, rb) = (a.clone(), b.clone());
    let rolled = home
        .engine
        .sql()
        .transaction(Box::pin(async move {
            let host: &dyn scp_objectives::engine::ObjHost = host.as_ref();
            host.request(wake(&ra, &rb)).await?;
            Err(scp_core::protocol::RelayError::new(
                scp_core::protocol::ErrorCode::Unavailable,
                "rolled back",
            ))
        }))
        .await;
    assert!(rolled.is_err());
    let host: &dyn scp_objectives::engine::ObjHost = home.host.as_ref();
    host.request(wake(&a, &b)).await.unwrap();
}

/// Runs a test on a runtime whose thread has the stack the relay gives its own: a side chat runs a deep tree of futures.
fn deep(test: impl std::future::Future<Output = ()> + Send + 'static) {
    std::thread::Builder::new()
        .stack_size(16 << 20)
        .spawn(move || {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap()
                .block_on(test)
        })
        .unwrap()
        .join()
        .unwrap();
}

#[test]
fn a_watcher_sees_a_human_chat_turn_only_once_it_was_sent() {
    deep(a_watcher_sees_a_human_chat_turn());
}

async fn a_watcher_sees_a_human_chat_turn() {
    let (hub, g) = fixture_limits(&["pairPerMinute=1"]).await;
    let a = account(&hub, &g).await;
    let (laptop, lid, mut rx) = objectives_bridge(&hub, &g, "laptop", true).await;
    let owner = member("member", Role::Owner, false);
    call(
        &hub,
        &a,
        &owner,
        "obj_space_create",
        json!({"slug":"scp","key":"SCP"}),
    )
    .await
    .unwrap();
    call(
        &hub,
        &a,
        &owner,
        "obj_space_member",
        json!({"space":"scp","principal":"acme/laptop/impl","role":"member"}),
    )
    .await
    .unwrap();
    let item = call(
        &hub,
        &a,
        &owner,
        "obj_create",
        json!({"space":"acme/scp","kind":"issue","title":"decide","agent":"acme/laptop/impl"}),
    )
    .await
    .unwrap();
    let chat = call(
        &hub,
        &a,
        &owner,
        "obj_chat_start",
        json!({"item":item["id"]}),
    )
    .await
    .unwrap();
    let mut token = None;
    while let Ok(text) = rx.try_recv() {
        for line in text.lines() {
            let v: Value = serde_json::from_str(line).unwrap_or(Value::Null);
            if v["method"] == "obj_chat" {
                token = v["params"]["token"].as_str().map(str::to_owned);
            }
        }
    }
    let token = token.expect("the bridge was told to start the chat");
    let endpoint = chat["endpoint"].as_str().unwrap_or_default().to_owned();
    let mirror = hub
        .call(
            &laptop,
            &lid,
            request(
                31,
                "mirror",
                json!({"endpoints":[{"address":format!("local/{endpoint}"),"kind":"agent","harness":"codex","presence":"online","parent_ep":null,"depth":0}]}),
            ),
            false,
        )
        .await;
    assert!(mirror.get("error").is_none(), "{mirror}");
    let ready = hub
        .call(
            &laptop,
            &lid,
            request(
                30,
                "obj_forward",
                json!({"from":endpoint,"method":"obj_chat_state","params":{"chat":chat["id"],"state":"ready","token":token}}),
            ),
            false,
        )
        .await;
    assert!(ready.get("error").is_none(), "{ready}");
    let mut frames = laptop.lock().await.dashboard.subscribe();
    let turns = |frames: &mut tokio::sync::broadcast::Receiver<Value>| {
        let mut out = Vec::new();
        while let Ok(frame) = frames.try_recv() {
            if frame["type"] == "obj_chat" && frame["message"]["from"] == "human" {
                out.push(frame["message"]["text"].clone());
            }
        }
        out
    };
    let sent = call(
        &hub,
        &a,
        &owner,
        "obj_chat_send",
        json!({"chat":chat["id"],"text":"first"}),
    )
    .await;
    assert!(sent.is_ok(), "{sent:?}");
    assert_eq!(turns(&mut frames), vec![json!("first")]);
    let refused = call(
        &hub,
        &a,
        &owner,
        "obj_chat_send",
        json!({"chat":chat["id"],"text":"second"}),
    )
    .await;
    assert_eq!(refused.unwrap_err(), "rate_limited");
    assert!(turns(&mut frames).is_empty());
    let history = call(
        &hub,
        &a,
        &owner,
        "obj_chat_messages",
        json!({"chat":chat["id"]}),
    )
    .await
    .unwrap();
    let texts: Vec<_> = history["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|m| m["from"] == "human")
        .map(|m| m["text"].clone())
        .collect();
    assert_eq!(texts, vec![json!("first")]);
}

/// The `deliver` frames a bridge was sent on one thread, in order.
fn thread_delivers(rx: &mut mpsc::Receiver<String>, thread: &str) -> Vec<Value> {
    let mut out = Vec::new();
    while let Ok(text) = rx.try_recv() {
        for line in text.lines() {
            let v: Value = serde_json::from_str(line).unwrap_or(Value::Null);
            if v["method"] == "deliver" && v["params"]["message"]["thread"] == thread {
                out.push(v["params"]["message"].clone());
            }
        }
    }
    out
}

/// A side chat on `item` whose launcher on the laptop reported ready.
async fn ready_chat(
    hub: &Hub,
    a: &scp_relay_store::Account,
    owner: &ObjMember,
    (laptop, lid, rx): (&Arc<Mutex<AccountHub>>, &str, &mut mpsc::Receiver<String>),
    item: &Value,
) -> Value {
    let chat = call(hub, a, owner, "obj_chat_start", json!({"item":item["id"]}))
        .await
        .unwrap();
    let mut token = None;
    while let Ok(text) = rx.try_recv() {
        for line in text.lines() {
            let v: Value = serde_json::from_str(line).unwrap_or(Value::Null);
            if v["method"] == "obj_chat" && v["params"]["chat"] == chat["id"] {
                token = v["params"]["token"].as_str().map(str::to_owned);
            }
        }
    }
    let token = token.expect("the bridge was told to start the chat");
    let endpoint = chat["endpoint"].as_str().unwrap_or_default().to_owned();
    let mirror = hub
        .call(
            laptop,
            lid,
            request(
                31,
                "mirror",
                json!({"endpoints":[{"address":format!("local/{endpoint}"),"kind":"agent","harness":"codex","presence":"online","parent_ep":null,"depth":0}]}),
            ),
            false,
        )
        .await;
    assert!(mirror.get("error").is_none(), "{mirror}");
    let ready = hub
        .call(
            laptop,
            lid,
            request(
                32,
                "obj_forward",
                json!({"from":endpoint,"method":"obj_chat_state","params":{"chat":chat["id"],"state":"ready","token":token}}),
            ),
            false,
        )
        .await;
    assert!(ready.get("error").is_none(), "{ready}");
    chat
}

const SYNC: &str = "obj_chat_sync";

fn probe(chat: &Value) -> Value {
    json!({"chat":chat["id"], "endpoint":chat["endpoint"]})
}

async fn sync_chats(hub: &Hub, local: &Arc<Mutex<AccountHub>>, id: &str, chats: Value) -> Value {
    let reply = hub
        .call(local, id, request(50, SYNC, json!({"chats":chats})), false)
        .await;
    assert!(reply.get("error").is_none(), "{reply}");
    reply["result"]["states"].clone()
}

fn chat_frames(rx: &mut mpsc::Receiver<String>, method: &str) -> Vec<Value> {
    let mut frames = Vec::new();
    while let Ok(text) = rx.try_recv() {
        for line in text.lines() {
            let frame: Value = serde_json::from_str(line).unwrap();
            if frame["method"] == method {
                frames.push(frame["params"].clone());
            }
        }
    }
    frames
}

#[test]
fn chat_sync_is_only_on_the_bridge_that_negotiated_it() {
    use scp_objectives::{
        LocalObjectivesProvider, ObjEngine, ObjProviderCaller, ObjectivesProvider,
    };
    use serde_json::Map;

    struct ProviderEngine(Arc<scp_objectives::engine::Objectives>);

    #[async_trait::async_trait]
    impl ObjEngine for ProviderEngine {
        fn limits(&self) -> Map<String, Value> {
            Map::new()
        }

        async fn call(
            &self,
            caller: &ObjCaller,
            method: &str,
            params: Map<String, Value>,
        ) -> std::result::Result<Value, scp_core::protocol::RelayError> {
            self.0.call(caller, method, Value::Object(params)).await
        }
    }

    deep(async {
        let (hub, g) = fixture().await;
        let a = account(&hub, &g).await;
        let owner = member("member", Role::Owner, false);
        let params = json!({"chats":[{"chat":"chat_abcdef","endpoint":"chat-abcdef"}]});
        let (local, id, _rx) = chat_bridge(&hub, &g, "laptop", true, true).await;
        let op = json!({"method":SYNC, "params":params});
        let batch = json!({"ops":[op]});
        for (method, p) in [(SYNC, &params), ("obj_batch", &batch)] {
            let forward = json!({"from":"", "method":method, "params":p});
            let r = hub
                .call(&local, &id, request(4, "obj_forward", forward), false)
                .await;
            assert_eq!(r["error"]["data"]["code"], "method_not_found", "{r}");
            assert_eq!(
                call(&hub, &a, &owner, method, p.clone()).await.unwrap_err(),
                "method_not_found"
            );
        }
        for mut hello in [
            json!({"protocol":"scp/1", "machine":"direct", "human":true, "tty":true}),
            json!({"protocol":"scp/1", "observe":true}),
        ] {
            hello["objectives"] = json!(true);
            hello["chat_sync"] = json!(true);
            let r = hub
                .rpc(
                    g.clone(),
                    json!([request(1, "hello", hello), request(2, SYNC, params.clone())]),
                )
                .await;
            assert!(r[0].get("error").is_none(), "{r}");
            assert!(r[0]["result"].get("chat_sync").is_none());
            assert_eq!(r[1]["error"]["data"]["code"], "method_not_found", "{r}");
        }

        let home = local.lock().await.obj_home().await.unwrap();
        let provider = LocalObjectivesProvider::new(ProviderEngine(home.engine.clone()));
        let caller = ObjProviderCaller {
            principal: "mb_member".into(),
            name: "member".into(),
            kind: ObjCallerKind::Member,
            steward: true,
            read_only: false,
        };
        let err = provider
            .call(&caller, SYNC, params.as_object().unwrap().clone())
            .await
            .unwrap_err();
        assert_eq!(err.code.as_str(), "method_not_found");

        let off = Hub::new(hub.store.clone(), crate::http::Limits::default())
            .with_objectives(ObjBackend::Off);
        for (relay, objectives, offer) in [
            (hub.as_ref(), true, false),
            (hub.as_ref(), false, true),
            (&off, true, true),
        ] {
            let (account, socket, _rx) = chat_bridge(relay, &g, "laptop", objectives, offer).await;
            let r = relay
                .call(&account, &socket, request(5, SYNC, params.clone()), false)
                .await;
            assert_eq!(r["error"]["data"]["code"], "method_not_found", "{r}");
        }
        let stale = hub.call(&local, &id, request(6, SYNC, params), false).await;
        assert_eq!(stale["error"]["data"]["code"], "unauthorized", "{stale}");
    });
}

#[test]
fn chat_sync_validates_the_entire_list_before_reading() {
    deep(async {
        let (hub, g) = fixture().await;
        let (local, id, _rx) = chat_bridge(&hub, &g, "laptop", true, true).await;
        let entry = json!({"chat":"chat_abcdef", "endpoint":"chat-abcdef"});
        for params in [
            json!({}),
            json!({"chats":null}),
            json!({"chats":{}}),
            json!({"chats":[]}),
            json!({"chats":[null]}),
            json!({"chats":[{}]}),
            json!({"chats":[{"chat":1,"endpoint":"chat-abcdef"}]}),
            json!({"chats":[{"chat":"chat_abcdef","endpoint":false}]}),
            json!({"chats":[{"chat":"abcdef","endpoint":"chat-abcdef"}]}),
            json!({"chats":[{"chat":"chat_abcdef","endpoint":"other/chat-abcdef"}]}),
            json!({"chats":[entry,{"chat":"chat_abcdef","endpoint":"chat-000000"}]}),
            json!({"chats":[entry], "machine":"laptop"}),
            json!({"chats":[entry], "account":"acme"}),
            json!({"chats":[{"chat":"chat_abcdef","endpoint":"chat-abcdef","machine":"laptop"}]}),
        ] {
            let r = hub.call(&local, &id, request(4, SYNC, params), false).await;
            assert_eq!(r["error"]["data"]["code"], "invalid_params", "{r}");
        }
        let chats: Vec<_> = (0..64)
            .map(|i| json!({"chat":format!("chat_abcdef{i}"),"endpoint":"chat-abcdef"}))
            .collect();
        let states = sync_chats(&hub, &local, &id, Value::Array(chats)).await;
        assert_eq!(states, json!(vec!["unknown"; 64]));
        let too_many = json!({"chats":vec![entry; 65]});
        let r = hub
            .call(&local, &id, request(5, SYNC, too_many), false)
            .await;
        assert_eq!(r["error"]["data"]["code"], "too_large", "{r}");
    });
}

async fn chat_item(hub: &Hub, a: &scp_relay_store::Account, owner: &ObjMember) -> Value {
    call(
        hub,
        a,
        owner,
        "obj_space_create",
        json!({"slug":"scp","key":"SCP"}),
    )
    .await
    .unwrap();
    call(
        hub,
        a,
        owner,
        "obj_space_member",
        json!({"space":"scp","principal":"acme/laptop/impl","role":"member"}),
    )
    .await
    .unwrap();
    call(
        hub,
        a,
        owner,
        "obj_create",
        json!({"space":"acme/scp","kind":"issue","title":"decide","agent":"acme/laptop/impl"}),
    )
    .await
    .unwrap()
}

#[test]
fn maintenance_expires_asks_after_idle_purge_with_objectives_disabled() {
    deep(async {
        let dir = std::env::temp_dir().join(&crate::random("scp-obj-sweep-")[..40]);
        std::fs::create_dir_all(&dir).unwrap();
        let url = format!("sqlite://{}", dir.join("relay.db").display());
        check_objectives_sweep(&url).await;
        let _ = std::fs::remove_dir_all(&dir);
        with_postgres(|url| async move { check_objectives_sweep(&url).await }).await;
    });
}

async fn check_objectives_sweep(url: &str) {
    let (hub, g) = fixture_at(url, crate::http::Limits::default(), None).await;
    let a = account(&hub, &g).await;
    call(
        &hub,
        &a,
        &member("member", Role::Owner, false),
        "obj_space_create",
        json!({"slug":"scp","key":"SCP"}),
    )
    .await
    .unwrap();
    let db = hub.objectives.open(&a.id).await.unwrap().unwrap();
    db.all(
        "INSERT INTO obj_asks (message, item, comment, asker, target, created_at, expires_at)
         VALUES ('expired', 'item', 'comment', 'member', 'agent', 0, 1)",
        &[],
    )
    .await
    .unwrap();
    drop(db);
    let store = hub.store.clone();
    drop(hub);

    crate::admin::account(store.as_ref(), "empty")
        .await
        .unwrap();
    let off =
        Hub::new(store.clone(), crate::http::Limits::default()).with_objectives(ObjBackend::Off);
    store
        .put_state(&a.id, "idle_since", Some("0"))
        .await
        .unwrap();
    off.maintain_once(None).await;
    drop(off);
    assert!(store.hub_accounts().await.unwrap().is_empty());

    let back =
        Hub::new(store, crate::http::Limits::default()).with_objectives(ObjBackend::beside(url));
    back.maintain_once(None).await;
    let db = back.objectives.open(&a.id).await.unwrap().unwrap();
    let asks = db.all("SELECT message FROM obj_asks", &[]).await.unwrap();
    let spaces = db.all("SELECT id FROM obj_spaces", &[]).await.unwrap();
    assert!(asks.is_empty());
    assert_eq!(spaces.len(), 1);
    assert_eq!(back.accounts.lock().await.len(), 1);
}

#[test]
fn sweep_removes_orphan_pins_and_idle_purge_reopens_the_home_for_recent_pins() {
    deep(async {
        let dir = std::env::temp_dir().join(&crate::random("scp-obj-purge-")[..40]);
        std::fs::create_dir_all(&dir).unwrap();
        let url = format!("sqlite://{}", dir.join("relay.db").display());
        let (hub, g) = fixture_at(&url, crate::http::Limits::default(), None).await;
        let local = hub.account(&g).await;
        let home = local.lock().await.obj_home().await.unwrap();
        let db = home.engine.sql();
        let keys = "PRAGMA foreign_key_list(hub_chat_binding)";
        assert!(db.all(keys, &[]).await.unwrap().is_empty());
        db.all(
            "INSERT INTO obj_chats
             (id, space, item, started_by, mode, source, endpoint, launch_hash, state,
              at_seq, created_at, last_at, ended_at)
             VALUES ('chat_recent', 'gone', 'item', 'owner', 'seeded', 'agent',
                     'chat-recent', 'hash', 'ended', 1, 0, 0, ?)",
            &[crate::now_ms().into()],
        )
        .await
        .unwrap();
        db.all(
            "INSERT INTO hub_chat_binding (chat, binding)
             VALUES ('chat_recent', 'binding'), ('chat_orphan', 'binding')",
            &[],
        )
        .await
        .unwrap();
        let pins = "SELECT chat FROM hub_chat_binding";
        local.lock().await.obj_sweep().await;
        let kept = db.all(pins, &[]).await.unwrap();
        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0].str("chat").unwrap(), "chat_recent");
        drop(home);
        drop(local);
        let back = Hub::new(hub.store.clone(), crate::http::Limits::default())
            .with_objectives(ObjBackend::beside(&url));
        drop(hub);
        let local = back.account(&g).await;
        back.store
            .put_state(&g.user_id, "idle_since", Some("0"))
            .await
            .unwrap();
        let mut account = local.lock().await;
        assert!(!account.obj.initialized());
        account.sweep().await.unwrap();
        let db = account.obj.get().unwrap().engine.sql();
        assert!(db.all(pins, &[]).await.unwrap().is_empty());
        let chats = db.all("SELECT id FROM obj_chats", &[]).await.unwrap();
        assert_eq!(chats.len(), 1);
        drop(account);
        drop(local);
        drop(back);
        let _ = std::fs::remove_dir_all(&dir);
    });
}

#[test]
fn chat_sync_recovers_offline_stops_from_committed_rows_after_restart() {
    deep(async {
        let dir = std::env::temp_dir().join(&crate::random("scp-obj-sync-")[..40]);
        std::fs::create_dir_all(&dir).unwrap();
        let url = format!("sqlite://{}", dir.join("relay.db").display());
        let (hub, g) = fixture_at(&url, crate::http::Limits::default(), None).await;
        let a = account(&hub, &g).await;
        let owner = member("member", Role::Owner, false);
        let (local, id, mut rx) = chat_bridge(&hub, &g, "laptop", true, true).await;
        let item = chat_item(&hub, &a, &owner).await;
        let ready = ready_chat(&hub, &a, &owner, (&local, &id, &mut rx), &item).await;
        call(
            &hub,
            &a,
            &owner,
            "obj_chat_send",
            json!({"chat":ready["id"], "text":"a turn"}),
        )
        .await
        .unwrap();
        let thread = format!("chat:{}", ready["id"].as_str().unwrap());
        let start = || {
            call(
                &hub,
                &a,
                &owner,
                "obj_chat_start",
                json!({"item":item["id"]}),
            )
        };
        let idle = start().await.unwrap();
        let failed = start().await.unwrap();
        let chats = json!([probe(&idle), probe(&ready), probe(&failed)]);
        let home = local.lock().await.obj_home().await.unwrap();
        let db = home.engine.sql();
        let times = "SELECT id, last_at FROM obj_chats ORDER BY id";
        let before = db.all(times, &[]).await.unwrap();
        home.host.skew.store(60_000, Ordering::Relaxed);
        assert_eq!(
            sync_chats(&hub, &local, &id, chats.clone()).await,
            json!(["starting", "ready", "starting"])
        );
        let other_handle = if ready["endpoint"] == "chat-000000" {
            "chat-111111"
        } else {
            "chat-000000"
        };
        let wrong = json!([{"chat":ready["id"],"endpoint":other_handle}]);
        assert_eq!(
            sync_chats(&hub, &local, &id, wrong).await,
            json!(["unknown"])
        );
        let (_, desk, _rx) = chat_bridge(&hub, &g, "desk", true, true).await;
        assert_eq!(
            sync_chats(&hub, &local, &desk, chats.clone()).await,
            json!(["unknown", "unknown", "unknown"])
        );
        assert_eq!(db.all(times, &[]).await.unwrap(), before);
        local.lock().await.closed(&id, false).await;
        call(
            &hub,
            &a,
            &owner,
            "obj_chat_end",
            json!({"chat":ready["id"]}),
        )
        .await
        .unwrap();
        assert!(home.host.staged(1).await.unwrap().is_empty());
        home.engine
            .host_chat_failed(failed["id"].as_str().unwrap(), "launcher failed", false)
            .await
            .unwrap();
        home.host.skew.store(6 * 3_600_000 + 1, Ordering::Relaxed);
        home.engine.sweep_chats().await.unwrap();
        assert_eq!(home.host.staged(1).await.unwrap()[0].kind, "end");
        home.host
            .stage("purge", &json!({"thread":thread}))
            .await
            .unwrap();
        assert!(chat_frames(&mut rx, "obj_chat_end").is_empty());
        let ended = db
            .all("SELECT id, state, reason, ended_at FROM obj_chats", &[])
            .await
            .unwrap();
        assert_eq!(ended.len(), 3);
        assert!(ended.iter().any(|r| r.str("state").unwrap() == "failed"));
        assert!(
            ended
                .iter()
                .any(|r| r.opt_str("reason").unwrap().as_deref() == Some("idle"))
        );
        let pins = "SELECT chat, binding FROM hub_chat_binding";
        assert_eq!(db.all(pins, &[]).await.unwrap().len(), 3);
        let store = hub.store.clone();
        drop(home);
        drop(local);
        drop(hub);

        let back = Hub::new(store, crate::http::Limits::default())
            .with_objectives(ObjBackend::beside(&url));
        let (local, id, _rx) = chat_bridge(&back, &g, "laptop", true, true).await;
        let home = local.lock().await.obj_home().await.unwrap();
        home.host.skew.store(7 * 3_600_000, Ordering::Relaxed);
        assert_eq!(
            sync_chats(&back, &local, &id, chats.clone()).await,
            json!(["stop", "stop", "stop"])
        );
        assert_eq!(home.host.staged(1).await.unwrap()[0].kind, "end");
        let messages = || back.store.messages(&a.id, Some(&thread), 0, 10);
        assert!(!messages().await.unwrap().is_empty());
        local.lock().await.obj_flush().await;
        assert!(messages().await.unwrap().is_empty());
        assert!(home.host.staged(1).await.unwrap().is_empty());
        assert_eq!(
            sync_chats(&back, &local, &id, chats.clone()).await,
            json!(["stop", "stop", "stop"])
        );
        let binding = local.lock().await.connections[&id].binding.clone().unwrap();
        for row in ended {
            let id = row.str("id").unwrap();
            let entry = chats
                .as_array()
                .unwrap()
                .iter()
                .find(|e| e["chat"] == id)
                .unwrap();
            let endpoint = entry["endpoint"].as_str().unwrap();
            let requested = HashMap::from([(id.as_str(), (0, endpoint))]);
            let until = row.int("ended_at").unwrap() + 86_400_000;
            for (now, state) in [(until - 1, "stop"), (until, "unknown")] {
                let result = home
                    .chat_states("laptop", &binding, &requested, now)
                    .await
                    .unwrap();
                assert_eq!(result, json!({"states":[state]}));
            }
        }
        home.host.skew.store(32 * 3_600_000, Ordering::Relaxed);
        assert_eq!(
            sync_chats(&back, &local, &id, chats).await,
            json!(["unknown", "unknown", "unknown"])
        );
        local.lock().await.obj_sweep().await;
        assert!(home.engine.sql().all(pins, &[]).await.unwrap().is_empty());
        assert_eq!(home.engine.sql().all(times, &[]).await.unwrap(), before);
        drop(home);
        drop(local);
        drop(back);
        let _ = std::fs::remove_dir_all(&dir);
    });
}

#[test]
fn immediate_chat_ends_follow_a_reconnect_but_never_a_rebound_machine() {
    deep(async {
        let (hub, g) = fixture().await;
        let a = account(&hub, &g).await;
        let owner = member("member", Role::Owner, false);
        let (local, _, _rx) = objectives_bridge(&hub, &g, "laptop", true).await;
        let item = chat_item(&hub, &a, &owner).await;
        let start = || {
            call(
                &hub,
                &a,
                &owner,
                "obj_chat_start",
                json!({"item":item["id"]}),
            )
        };
        let end = |chat: &Value| call(&hub, &a, &owner, "obj_chat_end", json!({"chat":chat["id"]}));
        let legacy = start().await.unwrap();
        let (_, id, _rx) = chat_bridge(&hub, &g, "laptop", true, true).await;
        let first = start().await.unwrap();
        let second = start().await.unwrap();
        let binding = local.lock().await.connections[&id].binding.clone().unwrap();
        assert!(validation::pattern!(r"^b_[0-9a-f]{32}$", &binding));
        let (_, back, mut rx) = chat_bridge(&hub, &g, "laptop", true, true).await;
        assert_eq!(
            local.lock().await.connections[&back].binding,
            Some(binding.clone())
        );
        let chats = json!([probe(&legacy), probe(&first), probe(&second)]);
        assert_eq!(
            sync_chats(&hub, &local, &back, chats.clone()).await,
            json!(["unknown", "starting", "starting"])
        );
        end(&legacy).await.unwrap();
        end(&first).await.unwrap();
        assert_eq!(
            chat_frames(&mut rx, "obj_chat_end"),
            vec![probe(&legacy), probe(&first)]
        );
        let removed = hub
            .rpc(
                g.clone(),
                json!([
                    request(1, "hello", json!({"protocol":"scp/1","observe":true})),
                    request(2, "machines_rm", json!({"name":"laptop"}))
                ]),
            )
            .await;
        assert_eq!(removed[1]["result"]["removed"], "laptop", "{removed}");
        let (_, new_id, mut new_rx) = chat_bridge(&hub, &g, "laptop", true, true).await;
        assert_ne!(
            local.lock().await.connections[&new_id].binding,
            Some(binding)
        );
        assert_eq!(
            sync_chats(&hub, &local, &new_id, chats).await,
            json!(["unknown", "unknown", "unknown"])
        );
        assert_eq!(end(&second).await.unwrap()["state"], "ended");
        assert!(chat_frames(&mut new_rx, "obj_chat_end").is_empty());
    });
}

#[test]
fn a_bridge_unbound_by_another_relay_loses_chat_sync() {
    deep(async {
        let (hub, g) = fixture().await;
        let a = account(&hub, &g).await;
        let owner = member("member", Role::Owner, false);
        let (local, id, mut rx) = chat_bridge(&hub, &g, "laptop", true, true).await;
        let item = chat_item(&hub, &a, &owner).await;
        let chat = ready_chat(&hub, &a, &owner, (&local, &id, &mut rx), &item).await;
        let binding = local.lock().await.connections[&id].binding.clone();
        let tomb = scp_relay_store::Tombstone {
            name: "laptop".into(),
            actor_id: Some(g.actor_id.clone()),
            user_id: Some(g.user_id.clone()),
            at: crate::now_ms(),
        };
        assert!(
            hub.store
                .release_machine(&a.id, "laptop", &g.token_id, tomb)
                .await
                .unwrap()
        );
        let chats = json!([probe(&chat)]);
        let params = json!({"chats":chats});
        let r = hub.call(&local, &id, request(4, SYNC, params), false).await;
        assert_eq!(r["error"]["data"]["code"], "unauthorized", "{r}");
        let (_, new_id, _rx) = chat_bridge(&hub, &g, "laptop", true, true).await;
        assert_ne!(local.lock().await.connections[&new_id].binding, binding);
        assert_eq!(
            sync_chats(&hub, &local, &new_id, chats).await,
            json!(["unknown"])
        );
    });
}

#[test]
fn a_replayed_start_cannot_move_a_pin_to_another_member() {
    deep(async {
        let (hub, g) = fixture().await;
        let a = account(&hub, &g).await;
        let owner = member("member", Role::Owner, false);
        let (local, id, mut rx) = chat_bridge(&hub, &g, "laptop", true, true).await;
        let item = chat_item(&hub, &a, &owner).await;
        let caller = ObjCaller {
            principal: "mb_member".into(),
            kind: ObjCallerKind::Member,
            steward: true,
            read_only: false,
        };
        let home = local.lock().await.obj_home().await.unwrap();
        let binding = local.lock().await.connections[&id].binding.clone().unwrap();
        let chat = local
            .lock()
            .await
            .obj_engine(&caller, "obj_chat_start", json!({"item":item["id"]}))
            .await
            .unwrap();
        let start = home
            .host
            .staged(100)
            .await
            .unwrap()
            .into_iter()
            .find(|work| work.kind == "start")
            .unwrap();
        let pins = "SELECT chat, binding FROM hub_chat_binding";
        home.engine
            .sql()
            .all(
                "CREATE TRIGGER reject_repin BEFORE INSERT ON hub_chat_binding
                 WHEN EXISTS (SELECT 1 FROM hub_chat_binding WHERE chat = NEW.chat)
                 BEGIN SELECT RAISE(ABORT, 'repeated pin'); END",
                &[],
            )
            .await
            .unwrap();
        home.host.stage("start", &start.payload).await.unwrap();
        local.lock().await.obj_flush().await;
        let launches = chat_frames(&mut rx, "obj_chat");
        assert_eq!(launches.len(), 2);
        assert!(launches.iter().all(|p| p.get("binding").is_none()));
        let original = home.engine.sql().all(pins, &[]).await.unwrap();
        assert_eq!(original.len(), 1);
        assert_eq!(original[0].str("binding").unwrap(), binding);
        assert_eq!(original[0].str("chat").unwrap(), chat["id"]);
        let other = Grant {
            actor_id: "another".into(),
            ..g.clone()
        };
        let (_, back, mut new_rx) = chat_bridge(&hub, &other, "laptop", true, true).await;
        assert_ne!(local.lock().await.connections[&back].binding, Some(binding));
        home.host.stage("start", &start.payload).await.unwrap();
        local.lock().await.obj_flush().await;
        assert_eq!(home.engine.sql().all(pins, &[]).await.unwrap(), original);
        assert!(chat_frames(&mut new_rx, "obj_chat").is_empty());
        assert_eq!(
            sync_chats(&hub, &local, &back, json!([probe(&chat)])).await,
            json!(["unknown"])
        );
    });
}

#[test]
fn a_failed_pin_fails_the_launch_and_a_failed_read_is_unavailable() {
    deep(async {
        let (hub, g) = fixture().await;
        let a = account(&hub, &g).await;
        let owner = member("member", Role::Owner, false);
        let (local, id, mut rx) = chat_bridge(&hub, &g, "laptop", true, true).await;
        let item = chat_item(&hub, &a, &owner).await;
        let home = local.lock().await.obj_home().await.unwrap();
        let db = home.engine.sql();
        db.all(
            "CREATE TRIGGER reject_pin BEFORE INSERT ON hub_chat_binding
             BEGIN SELECT RAISE(ABORT, 'no pin'); END",
            &[],
        )
        .await
        .unwrap();
        let chat = call(
            &hub,
            &a,
            &owner,
            "obj_chat_start",
            json!({"item":item["id"]}),
        )
        .await
        .unwrap();
        assert!(chat_frames(&mut rx, "obj_chat").is_empty());
        let rows = db.all("SELECT state FROM obj_chats", &[]).await.unwrap();
        assert_eq!(rows[0].str("state").unwrap(), "failed");
        assert!(home.host.staged(1).await.unwrap().is_empty());
        db.all("DROP TABLE hub_chat_binding", &[]).await.unwrap();
        let params = json!({"chats":[probe(&chat)]});
        let r = hub.call(&local, &id, request(4, SYNC, params), false).await;
        assert_eq!(r["error"]["data"]["code"], "unavailable", "{r}");
    });
}

#[test]
fn a_chat_turn_carries_its_chat_tag_and_an_ordinary_message_on_a_chat_thread_none() {
    deep(a_chat_turn_carries_its_chat_tag());
}

async fn a_chat_turn_carries_its_chat_tag() {
    let (hub, g) = fixture().await;
    let a = account(&hub, &g).await;
    let (laptop, lid, mut rx) = objectives_bridge(&hub, &g, "laptop", true).await;
    let (_, did, _drx) = objectives_bridge(&hub, &g, "desk", true).await;
    let owner = member("member", Role::Owner, false);
    call(
        &hub,
        &a,
        &owner,
        "obj_space_create",
        json!({"slug":"scp","key":"SCP"}),
    )
    .await
    .unwrap();
    call(
        &hub,
        &a,
        &owner,
        "obj_space_member",
        json!({"space":"scp","principal":"acme/laptop/impl","role":"member"}),
    )
    .await
    .unwrap();
    let item = call(
        &hub,
        &a,
        &owner,
        "obj_create",
        json!({"space":"acme/scp","kind":"issue","title":"decide","agent":"acme/laptop/impl"}),
    )
    .await
    .unwrap();
    let probed = ready_chat(&hub, &a, &owner, (&laptop, &lid, &mut rx), &item).await;
    let thread = format!("chat:{}", probed["id"].as_str().unwrap());
    let to = format!("acme/laptop/{}", probed["endpoint"].as_str().unwrap());
    let forged =
        json!({"space":"acme/scp","item":item["id"],"seq":1,"type":"chat","chat":probed["id"]});
    for (n, params) in [
        json!({"to":to,"body":"untagged","thread":thread}),
        json!({"to":to,"body":"forged","thread":thread,"obj":forged}),
    ]
    .into_iter()
    .enumerate()
    {
        hub.call(
            &laptop,
            &did,
            request(40 + n as i64, "forward", json!({"from":"","params":params})),
            false,
        )
        .await;
    }
    let ordinary = thread_delivers(&mut rx, &thread);
    assert!(
        ordinary.iter().any(|m| m["body"]["text"] == "untagged"),
        "{ordinary:?}"
    );
    assert!(ordinary.iter().all(|m| m["obj"].is_null()), "{ordinary:?}");
    let chat = ready_chat(&hub, &a, &owner, (&laptop, &lid, &mut rx), &item).await;
    call(
        &hub,
        &a,
        &owner,
        "obj_chat_send",
        json!({"chat":chat["id"],"text":"a real turn"}),
    )
    .await
    .unwrap();
    let turns = thread_delivers(&mut rx, &format!("chat:{}", chat["id"].as_str().unwrap()));
    assert_eq!(turns.len(), 1, "{turns:?}");
    assert_eq!(turns[0]["body"]["text"], "a real turn");
    assert_eq!(turns[0]["obj"]["type"], "chat");
    assert_eq!(turns[0]["obj"]["chat"], chat["id"]);
    assert_eq!(turns[0]["obj"]["item"], item["id"]);
}

#[test]
fn a_chat_turn_goes_out_when_someone_else_wrote_on_its_thread_first() {
    deep(a_chat_turn_after_another_writer());
}

async fn a_chat_turn_after_another_writer() {
    let (hub, g) = fixture().await;
    let a = account(&hub, &g).await;
    let (laptop, lid, mut rx) = objectives_bridge(&hub, &g, "laptop", true).await;
    let (_, did, _drx) = objectives_bridge(&hub, &g, "desk", true).await;
    let owner = member("member", Role::Owner, false);
    call(
        &hub,
        &a,
        &owner,
        "obj_space_create",
        json!({"slug":"scp","key":"SCP"}),
    )
    .await
    .unwrap();
    call(
        &hub,
        &a,
        &owner,
        "obj_space_member",
        json!({"space":"scp","principal":"acme/laptop/impl","role":"member"}),
    )
    .await
    .unwrap();
    let item = call(
        &hub,
        &a,
        &owner,
        "obj_create",
        json!({"space":"acme/scp","kind":"issue","title":"decide","agent":"acme/laptop/impl"}),
    )
    .await
    .unwrap();
    let chat = ready_chat(&hub, &a, &owner, (&laptop, &lid, &mut rx), &item).await;
    let thread = format!("chat:{}", chat["id"].as_str().unwrap());
    let to = format!("acme/laptop/{}", chat["endpoint"].as_str().unwrap());
    let first = hub
        .call(
            &laptop,
            &did,
            request(
                40,
                "forward",
                json!({"from":"","params":{"to":to,"body":"first","thread":thread}}),
            ),
            false,
        )
        .await;
    assert!(first.get("result").is_some(), "{first}");
    call(
        &hub,
        &a,
        &owner,
        "obj_chat_send",
        json!({"chat":chat["id"],"text":"a real turn"}),
    )
    .await
    .unwrap();
    let turns: Vec<_> = thread_delivers(&mut rx, &thread)
        .into_iter()
        .filter(|m| m["obj"]["type"] == "chat")
        .collect();
    assert_eq!(turns.len(), 1, "{turns:?}");
    assert_eq!(turns[0]["body"]["text"], "a real turn");
}

#[tokio::test]
async fn a_request_that_is_not_json_rpc_2_0_changes_nothing() {
    let (hub, g) = fixture().await;
    let a = account(&hub, &g).await;
    let owner = member("ana", Role::Owner, false);
    for body in [
        json!({"jsonrpc":"1.0","id":1,"method":"obj_space_create","params":{"slug":"one","key":"ONE"}}),
        json!({"id":2,"method":"obj_space_create","params":{"slug":"two","key":"TWO"}}),
        json!({"jsonrpc":"2.0","id":{"x":1},"method":"obj_space_create","params":{"slug":"three","key":"THR"}}),
    ] {
        let r = hub.obj_rpc(&a, &owner, body.clone()).await;
        assert_eq!(r["error"]["code"], -32600, "{r}");
        let batch = hub.obj_rpc(&a, &owner, json!([body])).await;
        assert_eq!(batch[0]["error"]["code"], -32600, "{batch}");
    }
    let spaces = call(&hub, &a, &owner, "obj_spaces", json!({}))
        .await
        .unwrap();
    assert_eq!(spaces["spaces"], json!([]));
}

#[tokio::test]
async fn a_machines_human_is_its_member_as_the_account_lists_it_now() {
    let (hub, g) = fixture().await;
    let a = account(&hub, &g).await;
    let owner = member("member", Role::Owner, false);
    for space in [
        json!({"slug":"priv","key":"PRIV"}),
        json!({"slug":"open","key":"OPEN","access":"org_write"}),
    ] {
        call(&hub, &a, &owner, "obj_space_create", space)
            .await
            .unwrap();
    }
    let bo = member("bo", Role::Member, false);
    enlist(&hub, &a, &bo).await;
    let grant = Grant {
        actor_id: "bo".into(),
        role: Role::Member,
        ..g.clone()
    };
    let (bridge, bid, _rx) = objectives_bridge(&hub, &grant, "bo-box", true).await;
    let home = bridge.lock().await.obj_home().await.unwrap();
    home.host
        .note_member("mb_bo", "bo", Some("admin"))
        .await
        .unwrap();
    let forward = |n, from: &str, method: &str, params: Value| {
        request(
            n,
            "obj_forward",
            json!({"from":from,"method":method,"params":params}),
        )
    };
    let spaces = hub
        .call(
            &bridge,
            &bid,
            forward(10, "", "obj_spaces", json!({})),
            false,
        )
        .await;
    let slugs: Vec<&str> = spaces["result"]["spaces"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|s| s["slug"].as_str())
        .collect();
    assert_eq!(slugs, ["open"], "{spaces}");
    let owned = call(
        &hub,
        &a,
        &owner,
        "obj_create",
        json!({"space":"acme/open","kind":"issue","title":"owned","owner":"acme/bo-box/me"}),
    )
    .await
    .unwrap();
    assert_eq!(owned["owner"], "mb_bo");
    call(
        &hub,
        &a,
        &owner,
        "obj_create",
        json!({"space":"acme/open","kind":"issue","title":"bo's","agent":"acme/bo-box/impl"}),
    )
    .await
    .unwrap();
    let titles = |r: &Value| -> Vec<String> {
        r["items"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|i| i["title"].as_str().map(str::to_owned))
            .collect()
    };
    let theirs = hub
        .call(
            &bridge,
            &bid,
            forward(
                11,
                "",
                "obj_items",
                json!({"space":"acme/open","view":"my_agents"}),
            ),
            false,
        )
        .await;
    assert_eq!(titles(&theirs["result"]), ["bo's"], "{theirs}");
    let mine = call(
        &hub,
        &a,
        &owner,
        "obj_items",
        json!({"space":"acme/open","view":"my_agents"}),
    )
    .await
    .unwrap();
    assert!(titles(&mine).is_empty(), "{mine}");
}

#[tokio::test]
async fn a_member_is_named_by_its_id_and_by_its_name_before_its_first_call() {
    let (hub, g) = fixture().await;
    let a = account(&hub, &g).await;
    let owner = member("member", Role::Owner, false);
    call(
        &hub,
        &a,
        &owner,
        "obj_space_create",
        json!({"slug":"scp","key":"SCP"}),
    )
    .await
    .unwrap();
    hub.store
        .ensure_member(
            scp_relay_store::Member {
                id: "mem_dee".into(),
                account_id: a.id.clone(),
                name: "dee".into(),
                email: None,
                role: Role::Member,
                created_at: crate::now_ms(),
            },
            false,
        )
        .await
        .unwrap();
    call(
        &hub,
        &a,
        &owner,
        "obj_space_member",
        json!({"space":"scp","principal":"member:dee","role":"member"}),
    )
    .await
    .unwrap();
    let assigned = call(
        &hub,
        &a,
        &owner,
        "obj_create",
        json!({"space":"acme/scp","kind":"issue","title":"for dee","owner":"member:dee"}),
    )
    .await
    .unwrap();
    assert_eq!(assigned["owner"], "mb_mem_dee", "{assigned}");
    let dee = ObjMember {
        id: "mem_dee".into(),
        name: "dee".into(),
        role: Role::Member,
        scoped: false,
    };
    let item = call(
        &hub,
        &a,
        &dee,
        "obj_create",
        json!({"space":"acme/scp","kind":"issue","title":"by dee"}),
    )
    .await
    .unwrap();
    assert_eq!(item["owner"], "mb_mem_dee");
    let boot = hub.obj_bootstrap(&a, &dee).await.unwrap();
    assert_eq!(boot["me"]["id"], "mb_mem_dee");
    assert_eq!(boot["member"]["name"], "dee");
}

#[tokio::test]
async fn the_objectives_limits_are_configured_with_the_hubs_and_hello_reports_them() {
    let (hub, g) = fixture_limits(&["objPageMax=50"]).await;
    let a = account(&hub, &g).await;
    let local = hub.account(&g).await;
    let id = crate::random("socket_");
    local.lock().await.connections.insert(
        id.clone(),
        Connection {
            grant: Some(g.clone()),
            ..Connection::default()
        },
    );
    let hello = hub
        .call(
            &local,
            &id,
            request(1, "hello", json!({"protocol":"scp/1","observe":true})),
            false,
        )
        .await;
    assert_eq!(hello["result"]["limits"]["objPageMax"], 50, "{hello}");
    assert_eq!(hello["result"]["limits"]["objBatchOps"], 100, "{hello}");
    let owner = member("member", Role::Owner, false);
    call(
        &hub,
        &a,
        &owner,
        "obj_space_create",
        json!({"slug":"scp","key":"SCP"}),
    )
    .await
    .unwrap();
    assert_eq!(
        call(
            &hub,
            &a,
            &owner,
            "obj_items",
            json!({"space":"acme/scp","limit":60})
        )
        .await
        .unwrap_err(),
        "invalid_params"
    );
    let boot = hub.obj_bootstrap(&a, &owner).await.unwrap();
    assert_eq!(boot["views"], json!([]), "{boot}");
}

#[tokio::test]
async fn an_objectives_wait_over_a_socket_runs_to_the_websocket_limit_and_over_http_to_25_seconds()
{
    let (hub, g) = fixture().await;
    let a = account(&hub, &g).await;
    let (laptop, lid, _rx) = objectives_bridge(&hub, &g, "laptop", true).await;
    let owner = member("member", Role::Owner, false);
    call(
        &hub,
        &a,
        &owner,
        "obj_space_create",
        json!({"slug":"scp","key":"SCP"}),
    )
    .await
    .unwrap();
    call(
        &hub,
        &a,
        &owner,
        "obj_space_member",
        json!({"space":"scp","principal":"acme/laptop/impl","role":"member"}),
    )
    .await
    .unwrap();
    let item = call(
        &hub,
        &a,
        &owner,
        "obj_create",
        json!({"space":"acme/scp","kind":"issue","title":"decide","agent":"acme/laptop/impl"}),
    )
    .await
    .unwrap();
    let mut account = laptop.lock().await;
    let conn = account.connections[&lid].clone();
    let started = tokio::time::Instant::now();
    let step = account
        .obj_forward(
            obj::Request {
                key: "wait",
                connection: Some(&lid),
            },
            &conn,
            &json!({"from":"","method":"obj_ask","params":{"item":item["id"],"text":"A or B?","wait_s":40}}),
        )
        .await
        .unwrap();
    let xacct::Dispatch::ObjWait(wait) = step else {
        panic!("the ask does not wait");
    };
    assert!(wait.until() >= started + Duration::from_secs(40));
    conn.socket.as_ref().unwrap().close(1000, "closed");
    let closed = tokio::time::timeout(Duration::from_secs(1), wait.run())
        .await
        .expect("the forwarded wait missed its socket closing");
    assert_eq!(closed.unwrap_err().code, "unauthorized");
    let step = account
        .obj_member_request(
            "http",
            &owner,
            "obj_ask",
            &json!({"item":item["id"],"text":"C or D?","wait_s":40}),
        )
        .await
        .unwrap();
    let xacct::Dispatch::ObjWait(wait) = step else {
        panic!("the ask does not wait");
    };
    assert!(wait.until() < tokio::time::Instant::now() + Duration::from_secs(26));
}

#[test]
fn removing_a_member_out_of_band_withholds_private_mail_without_deleting_it() {
    deep(async {
        let dir = std::env::temp_dir().join(crate::random("scp-member-"));
        std::fs::create_dir_all(&dir).unwrap();
        let url = format!("sqlite://{}", dir.join("relay.db").display());
        check_removed_member(&url).await;
        let _ = std::fs::remove_dir_all(&dir);
        with_postgres(|url| async move { check_removed_member(&url).await }).await;
    });
}

async fn check_removed_member(url: &str) {
    let (hub, g) = fixture_at(url, crate::http::Limits::default(), None).await;
    let a = account(&hub, &g).await;
    let (local, id, _rx) = objectives_bridge(&hub, &g, "laptop", true).await;
    let mut sleeper = super::tests::view("impl");
    sleeper["presence"] = json!("hibernated");
    sleeper["wake"] = json!("hook:vm");
    hub.execute(&local, &id, "mirror", &json!({"endpoints":[sleeper]}))
        .await
        .unwrap();
    local.lock().await.closed(&id, false).await;
    let owner = member("other", Role::Owner, false);
    let item = chat_item(&hub, &a, &owner).await;
    let endpoint = item["agent"].as_str().unwrap();
    let ask = async |text: &str| {
        let result = call(
            &hub,
            &a,
            &owner,
            "obj_ask",
            json!({"item":item["id"],"text":text}),
        )
        .await
        .unwrap();
        assert!(result["message"].is_string(), "{result}");
        result["message"].clone()
    };
    let first = ask("Private question").await;
    let queued = hub.store.deliveries(&a.id, endpoint, 0).await.unwrap();
    assert_eq!(queued.len(), 2);
    // A mirrored agent has no direct socket. Exercise its client reads by endpoint id.
    let client = Connection {
        endpoint: endpoint.into(),
        ..Connection::default()
    };
    let read = async |method: &str, params: Value| {
        local
            .lock()
            .await
            .client_method("reader", &client, method, &params)
            .await
            .unwrap()
    };
    let before = read("inbox", json!({})).await;
    assert_eq!(before["messages"][0]["obj"]["type"], "assigned");
    assert_eq!(before["messages"][1]["id"], first);

    remove_fixture_member(url, &g.actor_id).await;
    let retained = hub.store.deliveries(&a.id, endpoint, 0).await.unwrap();
    assert_eq!(retained, queued);

    assert_no_queued_wake(&local, &g).await;
    let (_, _, mut rx) = objectives_bridge(&hub, &g, "laptop", true).await;
    assert!(delivers_of(&mut rx).is_empty());
    let second = ask("Another private question").await;
    assert!(delivers_of(&mut rx).is_empty());

    let inbox = read("inbox", json!({})).await;
    assert_eq!(inbox["messages"], json!([]));
    for id in [&before["messages"][0]["id"], &first, &second] {
        let result = read("message", json!({"id":id})).await;
        assert_eq!(result, json!({"message":null}));
    }
    let kept = hub.store.deliveries(&a.id, endpoint, 0).await.unwrap();
    assert_eq!(kept.len(), 3);
    assert_eq!(&kept[..2], queued.as_slice());
    assert_eq!(second, kept[2].message_id);
    let events = hub
        .store
        .events(&a.id, scp_relay_store::EventLog::Audit, 0)
        .await
        .unwrap();
    assert!(events.iter().all(|e| e.kind != "objectives_mail_dropped"));
}

async fn remove_fixture_member(url: &str, member: &str) {
    // The relay has no account membership removal API.
    macro_rules! remove_member {
        ($pool:expr) => {{
            let pool = $pool;
            let mut tx = pool.begin().await.unwrap();
            for sql in [
                "DELETE FROM credentials WHERE member_id=$1",
                "DELETE FROM members WHERE id=$1",
            ] {
                let result = sqlx::query(sql)
                    .bind(member)
                    .execute(&mut *tx)
                    .await
                    .unwrap();
                assert_eq!(result.rows_affected(), 1);
            }
            tx.commit().await.unwrap();
            pool.close().await;
        }};
    }
    if url.starts_with("sqlite:") {
        remove_member!(sqlx::SqlitePool::connect(url).await.unwrap());
    } else {
        remove_member!(sqlx::PgPool::connect(url).await.unwrap());
    }
}

async fn assert_no_queued_wake(local: &Mutex<AccountHub>, g: &Grant) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/wake", listener.local_addr().unwrap());
    let account = local.lock().await;
    account
        .set_machine_wake(
            "laptop",
            Some(&g.token_id),
            &json!({"url":url,"secret":"wake-test-secret"}),
        )
        .await
        .unwrap();
    account.wake_queued("laptop", false).await.unwrap();
    // A wake reserves its call before releasing the account lock.
    assert!(
        account
            .store
            .state(&account.account_id, "wake_state:laptop")
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn a_bridge_that_serves_no_objectives_counts_as_replayed_only_what_it_was_sent() {
    let (hub, g) = fixture().await;
    let a = account(&hub, &g).await;
    let (desk, did, _drx) = objectives_bridge(&hub, &g, "desk", false).await;
    let owner = member("member", Role::Owner, false);
    call(
        &hub,
        &a,
        &owner,
        "obj_space_create",
        json!({"slug":"scp","key":"SCP"}),
    )
    .await
    .unwrap();
    call(
        &hub,
        &a,
        &owner,
        "obj_space_member",
        json!({"space":"scp","principal":"acme/desk/impl","role":"member"}),
    )
    .await
    .unwrap();
    call(
        &hub,
        &a,
        &owner,
        "obj_create",
        json!({"space":"acme/scp","kind":"issue","title":"assigned","agent":"acme/desk/impl"}),
    )
    .await
    .unwrap();
    let queued = hub
        .store
        .pending_machine_x(&a.id, "desk", 0, 0, crate::now_ms(), 200)
        .await
        .unwrap();
    let r = hub
        .call(
            &desk,
            &did,
            request(9, "subscribe", json!({"after":0})),
            false,
        )
        .await;
    assert!(r.get("error").is_none(), "{r}");
    assert!(!queued.is_empty());
    assert_eq!(r["result"]["replayed"], 0, "{r}");
}

#[tokio::test]
async fn a_human_endpoint_named_as_an_owner_by_id_or_as_the_account_human_is_stored_as_its_member()
{
    let (hub, g) = fixture().await;
    let a = account(&hub, &g).await;
    let (laptop, _, _rx) = objectives_bridge(&hub, &g, "laptop", true).await;
    let owner = member("member", Role::Owner, false);
    call(
        &hub,
        &a,
        &owner,
        "obj_space_create",
        json!({"slug":"scp","key":"SCP","access":"org_write"}),
    )
    .await
    .unwrap();
    let humans: Vec<String> = laptop
        .lock()
        .await
        .all_endpoints()
        .await
        .unwrap()
        .into_iter()
        .filter(|e| e.kind == "human")
        .map(|e| e.id)
        .collect();
    assert!(humans.len() > 1, "{humans:?}");
    for input in humans.iter().map(String::as_str).chain(["acme/"]) {
        let item = call(
            &hub,
            &a,
            &owner,
            "obj_create",
            json!({"space":"acme/scp","kind":"issue","title":input,"owner":input}),
        )
        .await
        .unwrap();
        assert_eq!(item["owner"], "mb_member", "{input}");
    }
}

#[tokio::test]
async fn an_agent_linked_under_a_tree_member_across_machines_inherits_its_role() {
    let (hub, g) = fixture().await;
    let a = account(&hub, &g).await;
    let (_laptop, _, _lrx) = objectives_bridge(&hub, &g, "laptop", true).await;
    let (desk, did, _drx) = objectives_bridge(&hub, &g, "desk", true).await;
    let mirror = hub
        .call(
            &desk,
            &did,
            request(
                20,
                "mirror",
                json!({"endpoints":[{"address":"local/sub","kind":"agent","harness":"codex","presence":"online","parent_ep":null,"depth":0,"parent_addr":"laptop/impl"}]}),
            ),
            false,
        )
        .await;
    assert!(mirror.get("error").is_none(), "{mirror}");
    let owner = member("member", Role::Owner, false);
    call(
        &hub,
        &a,
        &owner,
        "obj_space_create",
        json!({"slug":"priv","key":"PRIV"}),
    )
    .await
    .unwrap();
    call(
        &hub,
        &a,
        &owner,
        "obj_space_member",
        json!({"space":"priv","principal":"acme/laptop/impl","role":"member","tree":true}),
    )
    .await
    .unwrap();
    let item = call(
        &hub,
        &a,
        &owner,
        "obj_create",
        json!({"space":"acme/priv","kind":"issue","title":"secret"}),
    )
    .await
    .unwrap();
    let got = hub
        .call(
            &desk,
            &did,
            request(
                21,
                "obj_forward",
                json!({"from":"sub","method":"obj_get","params":{"item":item["id"]}}),
            ),
            false,
        )
        .await;
    assert_eq!(got["result"]["title"], "secret", "{got}");
}

struct GatedJudge {
    gate: Arc<tokio::sync::Semaphore>,
    calls: std::sync::atomic::AtomicUsize,
    hold_next: AtomicBool,
}
#[async_trait::async_trait]
impl scp_core::judge::provider::JudgeClient for GatedJudge {
    async fn judge(
        &self,
        _: &str,
    ) -> std::result::Result<String, scp_core::judge::provider::ProviderError> {
        self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        self.gate
            .acquire()
            .await
            .map_err(|_| scp_core::judge::provider::ProviderError::Outage)?
            .forget();
        if self.hold_next.swap(false, Ordering::SeqCst) {
            let hold = json!({
                "verdict":"hold","categories":["private"],"reason":"review","redactions":[]
            });
            return Ok(hold.to_string());
        }
        Ok(json!({"verdict":"pass","categories":[],"reason":"ok","redactions":[]}).to_string())
    }
}

#[tokio::test]
async fn judged_asks_running_at_once_on_one_connection_each_send_their_own_message() {
    let judge = Arc::new(GatedJudge {
        gate: Arc::new(tokio::sync::Semaphore::new(0)),
        calls: std::sync::atomic::AtomicUsize::new(0),
        hold_next: AtomicBool::new(false),
    });
    let (hub, g) = fixture_judged(
        &[],
        Some(JudgeSetup::with_client("openai/test-judge", judge.clone())),
    )
    .await;
    let a = account(&hub, &g).await;
    hub.store
        .set_judge_enabled(&a.id, true, crate::now_ms())
        .await
        .unwrap();
    let (laptop, lid, mut rx) = objectives_bridge(&hub, &g, "laptop", true).await;
    let owner = member("ana", Role::Owner, false);
    call(
        &hub,
        &a,
        &owner,
        "obj_space_create",
        json!({"slug":"scp","key":"SCP"}),
    )
    .await
    .unwrap();
    for principal in ["acme/laptop/impl", "mb_member"] {
        call(
            &hub,
            &a,
            &owner,
            "obj_space_member",
            json!({"space":"scp","principal":principal,"role":"member"}),
        )
        .await
        .unwrap();
    }
    let item = call(
        &hub,
        &a,
        &owner,
        "obj_create",
        json!({"space":"acme/scp","kind":"issue","title":"decide","agent":"acme/laptop/impl"}),
    )
    .await
    .unwrap();
    let asking = ["first", "second"].map(|text| {
        let (hub, laptop, lid) = (hub.clone(), laptop.clone(), lid.clone());
        let params = json!({"from":"","method":"obj_ask","params":{"item":item["id"],"text":text,"client_id":text}});
        tokio::spawn(async move {
            hub.call(&laptop, &lid, request(30, "obj_forward", params), false)
                .await
        })
    });
    tokio::time::timeout(Duration::from_secs(10), async {
        while judge.calls.load(std::sync::atomic::Ordering::SeqCst) < 2 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("both asks reach the judge");
    judge.gate.add_permits(16);
    let mut asks = Vec::new();
    for task in asking {
        let answer = task.await.unwrap();
        assert!(answer.get("error").is_none(), "{answer}");
        asks.push(answer["result"]["ask"]["id"].as_str().unwrap().to_owned());
    }
    assert_ne!(asks[0], asks[1]);
    let mut texts: Vec<String> = obj_delivers(&mut rx)
        .iter()
        .filter_map(|d| d["message"]["body"]["text"].as_str().map(str::to_owned))
        .filter(|t| t.contains("first") || t.contains("second"))
        .collect();
    texts.sort();
    texts.dedup();
    assert_eq!(texts.len(), 2, "{texts:?}");
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum AskPoint {
    Held,
    Routed,
    Registering,
}

struct AskStop {
    point: AskPoint,
    arrive: oneshot::Sender<()>,
    resume: oneshot::Receiver<()>,
}

impl AccountHub {
    pub(super) async fn pause_ask(&self, point: AskPoint) {
        let Some(home) = self.obj.get() else { return };
        let stop = home.pause.ask.lock().unwrap().take_if(|s| s.point == point);
        if let Some(stop) = stop {
            stop.arrive.send(()).unwrap();
            stop.resume.await.unwrap();
        }
    }
}

impl JudgedItem {
    async fn drop_at<T: std::fmt::Debug>(&self, point: AskPoint, caller: impl Future<Output = T>) {
        let (arrive, reached) = oneshot::channel();
        let (release, resume) = oneshot::channel();
        let home = self.local.lock().await.obj.get().unwrap().clone();
        let stop = AskStop {
            point,
            arrive,
            resume,
        };
        assert!(home.pause.ask.lock().unwrap().replace(stop).is_none());
        let mut caller = Box::pin(caller);
        tokio::select! {
            result = &mut caller => panic!("finished before {point:?}: {result:?}"),
            hit = tokio::time::timeout(Duration::from_secs(10), reached) => hit.unwrap().unwrap(),
        }
        drop(caller);
        let _ = release.send(());
        let _local = tokio::time::timeout(Duration::from_secs(10), self.local.lock())
            .await
            .expect("account still locked after dropping the caller");
    }

    async fn await_settlement(&self) {
        tokio::time::timeout(Duration::from_secs(10), async {
            while !self.local.lock().await.obj_sending.is_empty() {
                tokio::task::yield_now().await;
            }
            self.check_settled().await;
        })
        .await
        .expect("ask did not settle and release the account");
    }

    fn question(&self, text: &str) -> Value {
        json!({"item":self.item["id"],"text":text,"client_id":text,"wait_s":0.001})
    }

    async fn ask(&self, forward: bool, p: &Value) -> Value {
        if forward {
            let params = json!({"from":"","method":"obj_ask","params":p});
            let rpc = request(42, "obj_forward", params);
            self.hub.call(&self.local, &self.id, rpc, false).await
        } else {
            let rpc = json!({"jsonrpc":"2.0","id":42,"method":"obj_ask","params":p});
            self.hub.obj_rpc(&self.account, &self.owner, rpc).await
        }
    }

    async fn requests_for(&self, p: &Value) -> Vec<Value> {
        let thread = format!("obj:{}", self.item["id"].as_str().unwrap());
        let suffix = format!(": {}", p["text"].as_str().unwrap());
        self.hub
            .store
            .messages(&self.account.id, Some(&thread), 0, 2001)
            .await
            .unwrap()
            .into_iter()
            .filter(|m| m.kind == "request")
            .map(|m| serde_json::from_str::<Value>(&m.envelope).unwrap())
            .filter(|m| string(&m["body"], "text").ends_with(&suffix))
            .collect()
    }

    async fn ack_mail(&mut self) -> Vec<Value> {
        let frames = delivers_of(&mut self.rx);
        if !frames.is_empty() {
            let seqs: Vec<_> = frames.iter().map(|f| &f["seq"]).collect();
            let ack = request(43, "ack", json!({"seqs":seqs}));
            let reply = self.hub.call(&self.local, &self.id, ack, false).await;
            assert_eq!(reply["result"]["acked"], seqs.len(), "{reply}");
        }
        frames
    }

    async fn check_ask(&mut self, forward: bool, p: &Value, held: Option<&Value>) -> Value {
        let requests = self.requests_for(p).await;
        assert_eq!(requests.len(), 1, "{p}: {requests:?}");
        let message = &requests[0];
        let id = message["id"].as_str().unwrap();
        assert_eq!(message["obj"]["type"], "asked");
        assert_eq!(message["obj"]["item"], self.item["id"]);
        let frames = self.ack_mail().await;
        let live = frames.iter().filter(|f| f["message"]["id"] == id).count();
        assert_eq!(live, 1, "{message}: {frames:?}");

        let home = self.local.lock().await.obj.get().unwrap().clone();
        let sql = home.engine.sql();
        let open = "SELECT message, item, comment, target FROM obj_asks";
        let asks = sql.all(open, &[]).await.unwrap();
        assert_eq!(asks.len(), 1, "{message}: {asks:?}");
        let ask = &asks[0];
        assert_eq!(id, ask.str("message").unwrap());
        assert_eq!(self.item["id"], ask.str("item").unwrap());
        assert_eq!(self.item["agent"], ask.str("target").unwrap());
        let comment = ask.str("comment").unwrap();

        let retry = self.ask(forward, p).await;
        assert_eq!(retry["result"]["ask"]["id"], comment, "{retry}");
        if let Some(held) = held {
            assert_eq!(&retry["result"], held);
        } else {
            assert_eq!(retry["result"]["message"], id);
        }
        assert_eq!(self.requests_for(p).await, requests);
        assert!(self.ack_mail().await.is_empty(), "{retry}");

        let body = format!("answer to {}", p["text"].as_str().unwrap());
        let params = json!({"from":"impl","params":{
            "to":message["from"]["address"],"kind":"reply","reply_to":id,"body":body
        }});
        let reply = self
            .hub
            .call(&self.local, &self.id, request(44, "forward", params), false)
            .await;
        assert!(reply["result"]["id"].is_string(), "{reply}");
        let _ = self.ack_mail().await;
        let answers = sql
            .all(
                "SELECT id, author, body FROM obj_comments WHERE reply_to = ? AND kind = 'answer'",
                &[comment.into()],
            )
            .await
            .unwrap();
        assert_eq!(answers.len(), 1, "{message}: {answers:?}");
        assert_eq!(answers[0].str("body").unwrap(), body);
        assert_eq!(self.item["agent"], answers[0].str("author").unwrap());
        let events = sql
            .all(
                "SELECT seq FROM obj_events WHERE type = 'answered' AND item = ?
                 AND json_extract(record, '$.id') = ?",
                &[
                    ask.str("item").unwrap().into(),
                    answers[0].str("id").unwrap().into(),
                ],
            )
            .await
            .unwrap();
        assert_eq!(events.len(), 1, "{message}: {events:?}");
        assert!(sql.all(open, &[]).await.unwrap().is_empty());
        retry["result"].clone()
    }
}

fn sqlite_asks<F: Future<Output = ()> + Send + 'static>(
    test: impl Fn(JudgedItem) -> F + Send + Sync + 'static,
) {
    deep(async move {
        let dir = std::env::temp_dir().join(crate::random("scp-obj-ask-"));
        std::fs::create_dir_all(&dir).unwrap();
        let file = format!("sqlite://{}", dir.join("relay.db").display());
        for url in [file.as_str(), "sqlite::memory:"] {
            test(JudgedItem::new(url).await).await;
        }
        let _ = std::fs::remove_dir_all(dir);
    });
}

#[test]
fn dropped_member_ask_still_delivers_and_links_the_answer() {
    sqlite_asks(|t| dropped_ask(t, false));
}

#[test]
fn dropped_forwarded_ask_still_delivers_and_links_the_answer() {
    sqlite_asks(|t| dropped_ask(t, true));
}

async fn dropped_ask(mut t: JudgedItem, forward: bool) {
    use std::task::Poll;
    const MAX_POLLS: usize = 256;
    for polls in 1..=MAX_POLLS {
        let next = t.judge.calls.load(Ordering::SeqCst) + 1;
        let p = t.question(&format!("poll {polls}"));
        let mut caller = Box::pin(t.ask(forward, &p));
        let mut left = polls;
        let done = std::future::poll_fn(|cx| match caller.as_mut().poll(cx) {
            Poll::Ready(reply) => Poll::Ready(Some(reply)),
            Poll::Pending if left == 1 => Poll::Ready(None),
            Poll::Pending => {
                left -= 1;
                Poll::Pending
            }
        })
        .await;
        t.paused(next).await;
        drop(caller);
        if polls == 1 {
            let busy = t.ask(forward, &p).await;
            assert_eq!(busy["error"]["data"]["code"], "unavailable", "{busy}");
            assert_eq!(busy["error"]["data"]["retry_after"], 1, "{busy}");
            t.judge.gate.add_permits(2 * (MAX_POLLS + 2));
        }
        t.await_settlement().await;
        let replay = t.check_ask(forward, &p, None).await;
        if let Some(reply) = done {
            assert_eq!(reply["result"], replay);
            for point in [AskPoint::Routed, AskPoint::Registering] {
                let p = t.question(&format!("drop at {point:?}"));
                t.drop_at(point, t.ask(forward, &p)).await;
                t.check_ask(forward, &p, None).await;
            }
            return;
        }
    }
    panic!("ask did not finish in {MAX_POLLS} polls");
}

#[test]
fn dropped_ask_release_after_commit_still_delivers_and_links_the_answer() {
    sqlite_asks(|t| dropped_release(t, AskPoint::Routed));
}

#[test]
fn dropped_ask_release_before_registration_still_links_the_answer() {
    sqlite_asks(|t| dropped_release(t, AskPoint::Registering));
}

async fn dropped_release(mut t: JudgedItem, point: AskPoint) {
    t.judge.gate.add_permits(2);
    t.judge.hold_next.store(true, Ordering::SeqCst);
    let p = t.question("held ask");
    t.drop_at(AskPoint::Held, t.ask(false, &p)).await;
    let holds = t.hub.judge_holds(&t.account, Some("held")).await.unwrap();
    let id = holds["holds"][0]["id"].as_str().unwrap();
    let home = t.local.lock().await.obj_home().await.unwrap();
    let key = format!("hold:{id}");
    let raw = home.host.state(&key).await.unwrap().unwrap();
    let saved: Value = serde_json::from_str(&raw).unwrap();
    let retry = t.ask(false, &p).await;
    let held = &retry["result"];
    assert_eq!(held["held"], true, "{retry}");
    assert_eq!(held["pending"], false);
    assert!(held["message"].is_null());
    assert_eq!(saved["comment"], held["ask"]["id"]);
    assert_eq!(saved["to"], t.item["agent"]);
    assert_eq!(saved["obj"]["item"], t.item["id"]);
    assert!(t.requests_for(&p).await.is_empty());

    let release = t.hub.judge_release(&t.account, id, false, "owner");
    t.drop_at(point, release).await;
    t.check_ask(false, &p, Some(held)).await;
    let hold = t.hub.store.hold(&t.account.id, id).await.unwrap().unwrap();
    assert_eq!(hold.state, "released");
    assert_eq!(hold.by.as_deref(), Some("owner"));
    assert_eq!(home.host.state(&key).await.unwrap(), None);
}

#[test]
fn a_waiting_ask_dropped_at_any_point_leaves_both_stores_free() {
    deep(async {
        let dir = std::env::temp_dir().join(&crate::random("scp-obj-dropped-")[..40]);
        std::fs::create_dir_all(&dir).unwrap();
        let file = format!("sqlite://{}", dir.join("relay.db").display());
        for url in [file.as_str(), "sqlite::memory:"] {
            a_waiting_ask_dropped_at_any_point(url).await;
        }
        let _ = std::fs::remove_dir_all(&dir);
    });
}

async fn a_waiting_ask_dropped_at_any_point(url: &str) {
    const MAX_POLLS: usize = 1999;
    let (hub, g) = fixture_at(url, crate::http::Limits::default(), None).await;
    let a = account(&hub, &g).await;
    let (laptop, lid, mut rx) = objectives_bridge(&hub, &g, "laptop", true).await;
    let (_, did, _drx) = objectives_bridge(&hub, &g, "desk", true).await;
    let owner = member("member", Role::Owner, false);
    call(
        &hub,
        &a,
        &owner,
        "obj_space_create",
        json!({"slug":"scp","key":"SCP"}),
    )
    .await
    .unwrap();
    call(
        &hub,
        &a,
        &owner,
        "obj_space_member",
        json!({"space":"scp","principal":"acme/laptop/impl","role":"member"}),
    )
    .await
    .unwrap();
    let item = call(
        &hub,
        &a,
        &owner,
        "obj_create",
        json!({"space":"acme/scp","kind":"issue","title":"decide","agent":"acme/laptop/impl"}),
    )
    .await
    .unwrap();
    let recipient = item["agent"].as_str().unwrap();
    let ack = async |seqs: &[i64]| {
        let req = request(51, "ack", json!({"seqs":seqs}));
        hub.call(&laptop, &lid, req, false).await
    };
    let setup = delivers_of(&mut rx);
    assert_eq!(setup.len(), 1, "{url}: {setup:?}");
    assert_eq!(setup[0]["message"]["obj"]["type"], "assigned");
    let reply = ack(&[setup[0]["seq"].as_i64().unwrap()]).await;
    assert_eq!(reply["result"]["acked"], 1, "{url}: {reply}");

    for polls in 1..=MAX_POLLS {
        let mut ask = Box::pin(call(
            &hub,
            &a,
            &owner,
            "obj_ask",
            json!({"item":item["id"],"text":format!("ask {polls}"),"wait_s":1}),
        ));
        let mut left = polls;
        let answer = std::future::poll_fn(|cx| {
            if left == 0 {
                return std::task::Poll::Ready(None);
            }
            left -= 1;
            ask.as_mut().poll(cx).map(Some)
        })
        .await;
        drop(ask);
        let started = tokio::time::Instant::now();
        let updated = tokio::time::timeout(
            Duration::from_secs(30),
            call(
                &hub,
                &a,
                &owner,
                "obj_update",
                json!({"item":item["id"],"set":{"title":format!("decide {polls}")}}),
            ),
        )
        .await;
        let objectives = started.elapsed();
        assert!(
            matches!(updated, Ok(Ok(_))),
            "{url}: poll {polls} {updated:?}"
        );
        let started = tokio::time::Instant::now();
        let probe = hub
            .store
            .create_member(scp_relay_store::Member {
                id: format!("probe{polls}"),
                account_id: a.id.clone(),
                name: format!("probe{polls}"),
                email: None,
                role: Role::Member,
                created_at: crate::now_ms(),
            })
            .await;
        assert!(
            probe.is_ok(),
            "{url}: a relay store write after an ask dropped at poll {polls}: {probe:?} in {:?}",
            started.elapsed()
        );
        let started = tokio::time::Instant::now();
        let body = format!("plain {polls}");
        let plain = tokio::time::timeout(
            Duration::from_secs(30),
            hub.call(
                &laptop,
                &did,
                request(
                    50,
                    "forward",
                    json!({"from":"","params":{"to":"acme/laptop/impl","body":body}}),
                ),
                false,
            ),
        )
        .await;
        let relay = started.elapsed();
        let open = hub
            .store
            .open_deliveries(&a.id, recipient, 0, crate::now_ms(), 3)
            .await
            .unwrap_or_else(|e| panic!("{url}: poll {polls} open deliveries: {e}"));
        let frames = delivers_of(&mut rx);
        let done = answer.is_some();
        let context = || format!("{url}: poll {polls} open={open:?} frames={frames:?}");
        assert!(
            plain.as_ref().is_ok_and(|p| p.get("error").is_none()),
            "{}: forward {plain:?} in {relay:?}",
            context()
        );
        assert!(open.len() <= 2, "{}", context());
        let mut forwarded = false;
        let mut ask_id = None;
        for d in &open {
            let stored = hub
                .store
                .message(&a.id, &d.message_id)
                .await
                .unwrap_or_else(|e| panic!("{}: {e}", context()))
                .unwrap_or_else(|| panic!("{}: missing {}", context(), d.message_id));
            let m: Value = serde_json::from_str(&stored.envelope)
                .unwrap_or_else(|e| panic!("{}: {e}", context()));
            assert_eq!(m["id"], d.message_id, "{}", context());
            if m["kind"] == "message" && m["body"]["text"] == body {
                forwarded = true;
            } else if m["kind"] == "request"
                && m["obj"]["type"] == "asked"
                && m["obj"]["item"] == item["id"]
                && m["body"]["text"]
                    .as_str()
                    .is_some_and(|s| s.ends_with(&format!(": ask {polls}")))
            {
                ask_id = Some(d.message_id.as_str());
            } else {
                panic!("{}: unexpected message {m}", context());
            }
        }
        let asked = ask_id.is_some();
        assert!(
            forwarded && open.len() == 1 + usize::from(asked) && (!done || asked),
            "{}: done={done} forwarded={forwarded} asked={asked}",
            context()
        );
        let mut seen = std::collections::HashSet::new();
        for frame in &frames {
            let seq = frame["seq"].as_i64();
            let known = open
                .iter()
                .any(|d| Some(d.seq) == seq && frame["message"]["id"] == d.message_id);
            assert!(known && seen.insert(seq), "{}", context());
        }
        assert!(
            objectives < Duration::from_secs(2) && relay < Duration::from_secs(2),
            "{}: objectives store {objectives:?}, relay store {relay:?}",
            context()
        );
        let seqs: Vec<_> = open.iter().map(|d| d.seq).collect();
        let reply = ack(&seqs).await;
        assert_eq!(
            reply["result"]["acked"],
            open.len(),
            "{}: {reply}",
            context()
        );
        if let Some(answer) = answer {
            let result = answer.unwrap_or_else(|e| panic!("{}: {e}", context()));
            assert_eq!(result["message"].as_str(), ask_id, "{}", context());
            return;
        }
    }
    panic!("{url}: ask did not finish in {MAX_POLLS} polls");
}

fn relay_stores(sqlite: &str) -> impl Iterator<Item = String> {
    std::iter::once(sqlite.to_owned()).chain(std::env::var("SCP_RELAY_TEST_PG").ok())
}

/// PostgreSQL tests share the database, so each uses a fresh account and objectives schema.
async fn relay_fixture(url: &str, judge: Option<JudgeSetup>) -> (Arc<Hub>, Grant) {
    if url.starts_with("sqlite:") {
        return fixture_at(url, crate::http::Limits::default(), judge).await;
    }
    let store = scp_relay_store::connect(url).await.unwrap();
    let name = &crate::random("obj")[..24];
    crate::admin::account(store.as_ref(), name).await.unwrap();
    let (account, member) = crate::admin::member(store.as_ref(), name, "member", None, None)
        .await
        .unwrap();
    let (_, credential) = crate::admin::credential(&account, &member, true, "test".into(), None);
    store.create_credential(credential.clone()).await.unwrap();
    let grant = crate::http::grant(&scp_relay_store::Identity {
        credential,
        account,
        member,
    });
    let hub = Hub::new(store, crate::http::Limits::default())
        .with_judge(judge)
        .with_objectives(ObjBackend::beside(url));
    (Arc::new(hub), grant)
}

fn relay_owner(g: &Grant) -> ObjMember {
    ObjMember {
        name: "member".into(),
        ..member(&g.actor_id, g.role, false)
    }
}

#[test]
fn retired_lanes_are_handed_back_once_at_startup_or_on_sweep() {
    deep(async {
        for restart in [true, false] {
            let dir = std::env::temp_dir().join(&crate::random("scp-lanes-")[..40]);
            std::fs::create_dir_all(&dir).unwrap();
            let file = format!("sqlite://{}", dir.join("relay.db").display());
            for url in relay_stores(&file) {
                retired_lane(&url, restart).await;
            }
            let _ = std::fs::remove_dir_all(&dir);
        }
    });
}

async fn retired_lane(url: &str, restart: bool) {
    let (hub, g) = relay_fixture(url, None).await;
    let a = account(&hub, &g).await;
    let owner = relay_owner(&g);
    let (_, _, _parent) = objectives_bridge(&hub, &g, "laptop", true).await;
    let (local, id, _child) = super::tests::bridge(&hub, &g, "desk").await;
    let mirror = hub
        .call(
            &local,
            &id,
            request(
                20,
                "mirror",
                json!({"full":true,"endpoints":[{"address":"local/sub","kind":"agent","harness":"codex","presence":"online","parent_ep":null,"depth":0,"parent_addr":"laptop/impl"}]}),
            ),
            false,
        )
        .await;
    assert!(mirror.get("error").is_none(), "{mirror}");
    call(
        &hub,
        &a,
        &owner,
        "obj_space_create",
        json!({"slug":"scp","key":"SCP"}),
    )
    .await
    .unwrap();
    for agent in ["laptop/impl", "desk/sub"] {
        call(
            &hub,
            &a,
            &owner,
            "obj_space_member",
            json!({"space":"scp","principal":format!("{}/{agent}", a.handle),"role":"member"}),
        )
        .await
        .unwrap();
    }
    let item = call(
        &hub,
        &a,
        &owner,
        "obj_create",
        json!({"space":"scp","kind":"issue","title":"hand back","agent":format!("{}/desk/sub", a.handle)}),
    )
    .await
    .unwrap();
    let parent = {
        let mut h = local.lock().await;
        let parent = h
            .endpoints()
            .await
            .unwrap()
            .into_iter()
            .find(|e| e.machine == "laptop" && e.handle == "impl")
            .unwrap();
        let home = h.obj_home().await.unwrap();
        home.host.failed.store(true, Ordering::SeqCst);
        let conn = h.connections[&id].clone();
        let removed = h
            .remove_machine(&id, &conn, &json!({"name":"desk"}))
            .await
            .unwrap();
        assert_eq!(removed["endpoints"], 1);
        assert!(!home.host.failed.load(Ordering::SeqCst));
        assert!(
            h.endpoints()
                .await
                .unwrap()
                .iter()
                .all(|e| e.machine != "desk")
        );
        let rows = home
            .engine
            .sql()
            .all("SELECT agent FROM obj_items", &[])
            .await
            .unwrap();
        assert_eq!(json!(rows[0].str("agent").unwrap()), item["agent"]);
        parent.id
    };
    drop(local);
    let hub = if restart {
        let store = hub.store.clone();
        drop(hub);
        let backend = ObjBackend::beside(url);
        Arc::new(Hub::new(store, crate::http::Limits::default()).with_objectives(backend))
    } else {
        hub
    };
    let local = hub.account(&g).await;
    if restart {
        local.lock().await.initialize().await.unwrap();
    } else {
        local.lock().await.sweep().await.unwrap();
    }
    for _ in 0..2 {
        let got = call(&hub, &a, &owner, "obj_get", json!({"item":item["id"]}))
            .await
            .unwrap();
        assert_eq!(got["agent"], parent, "{got}");
        assert_eq!(got["last_agent"], item["agent"], "{got}");
        assert_eq!(got["owner"], item["owner"], "{got}");
        assert_eq!(
            got["version"].as_i64().unwrap(),
            item["version"].as_i64().unwrap() + 1
        );
        local.lock().await.sweep().await.unwrap();
    }
    let events = call(
        &hub,
        &a,
        &owner,
        "obj_events",
        json!({"space":"scp","item":item["id"]}),
    )
    .await
    .unwrap();
    let moved = events["events"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["type"] == "assigned" && e["changes"]["agent"]["from"] == item["agent"])
        .count();
    assert_eq!(moved, 1, "{events}");
}

#[test]
fn live_repeats_are_local_to_a_space_or_chat_and_failed_publication_retries() {
    deep(async {
        for url in relay_stores("sqlite::memory:") {
            live_repeats(&url).await;
        }
    });
}

async fn live_repeats(url: &str) {
    let (hub, g) = relay_fixture(url, None).await;
    let a = account(&hub, &g).await;
    let owner = relay_owner(&g);
    let account = hub.account(&g).await;
    let mut events = Vec::new();
    for (slug, key) in [("one", "ONE"), ("two", "TWO")] {
        call(
            &hub,
            &a,
            &owner,
            "obj_space_create",
            json!({"slug":slug,"key":key}),
        )
        .await
        .unwrap();
        let mut local = account.lock().await;
        let caller = local
            .obj_member_caller(Some(&owner.id), Some(owner.role), false, None)
            .await
            .unwrap();
        local
            .obj_engine(
                &caller,
                "obj_create",
                json!({"space":slug,"kind":"issue","title":slug}),
            )
            .await
            .unwrap();
        let out = local.obj.get().unwrap().host.take();
        events.push(out.events.into_iter().next().unwrap());
    }
    let [first, second] = events.as_slice() else {
        unreachable!()
    };
    assert_eq!(first.seq, second.seq);
    let mut local = account.lock().await;
    let home = local.obj_home().await.unwrap();
    let host: &dyn scp_objectives::engine::ObjHost = home.host.as_ref();
    let mut frames = local.dashboard.subscribe();
    home.host
        .out
        .lock()
        .unwrap()
        .unstaged
        .push(("fail".into(), json!({})));
    host.emit(first.clone()).await.unwrap();
    local.obj_flush().await;
    assert!(frames.try_recv().is_err());
    home.host.out.lock().unwrap().unstaged.clear();
    local.obj_flush().await;
    assert_eq!(frames.try_recv().unwrap()["space"], first.event.space);
    host.emit(first.clone()).await.unwrap();
    host.emit(second.clone()).await.unwrap();
    for chat in ["left", "left", "right"] {
        host.chat_message(scp_objectives::engine::ObjChatMessageOut {
            chat: chat.into(),
            owner: format!("mb_{}", owner.id),
            space: first.space.clone(),
            message: serde_json::from_value(json!({"seq":1,"from":"human","text":"hi"})).unwrap(),
        })
        .await
        .unwrap();
    }
    local.obj_flush().await;
    assert_eq!(frames.try_recv().unwrap()["space"], second.event.space);
    assert_eq!(frames.try_recv().unwrap()["chat"], "left");
    assert_eq!(frames.try_recv().unwrap()["chat"], "right");
    assert!(frames.try_recv().is_err());
}

struct JudgedItem {
    hub: Arc<Hub>,
    local: Arc<Mutex<AccountHub>>,
    id: String,
    rx: mpsc::Receiver<String>,
    account: scp_relay_store::Account,
    owner: ObjMember,
    item: Value,
    judge: Arc<GatedJudge>,
}

impl JudgedItem {
    async fn new(url: &str) -> Self {
        let judge = Arc::new(GatedJudge {
            gate: Arc::new(tokio::sync::Semaphore::new(0)),
            calls: AtomicUsize::new(0),
            hold_next: AtomicBool::new(false),
        });
        let setup = JudgeSetup::with_client("openai/test-judge", judge.clone());
        let (hub, g) = relay_fixture(url, Some(setup)).await;
        let account = account(&hub, &g).await;
        hub.store
            .set_judge_enabled(&account.id, true, crate::now_ms())
            .await
            .unwrap();
        let (local, id, rx) = objectives_bridge(&hub, &g, "laptop", true).await;
        let owner = relay_owner(&g);
        call(
            &hub,
            &account,
            &owner,
            "obj_space_create",
            json!({"slug":"scp","key":"SCP"}),
        )
        .await
        .unwrap();
        let agent = format!("{}/laptop/impl", account.handle);
        call(
            &hub,
            &account,
            &owner,
            "obj_space_member",
            json!({"space":"scp","principal":agent,"role":"member"}),
        )
        .await
        .unwrap();
        let item = call(
            &hub,
            &account,
            &owner,
            "obj_create",
            json!({"space":"scp","kind":"issue","title":"decide","agent":agent}),
        )
        .await
        .unwrap();
        Self {
            hub,
            local,
            id,
            rx,
            account,
            owner,
            item,
            judge,
        }
    }

    async fn paused(&self, n: usize) {
        tokio::time::timeout(Duration::from_secs(10), async {
            while self.judge.calls.load(Ordering::SeqCst) < n {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("the send reached the judge");
    }

    fn forward(&self, method: &str, params: Value) -> tokio::task::JoinHandle<Value> {
        let (hub, local, id) = (self.hub.clone(), self.local.clone(), self.id.clone());
        let p = json!({"from":"","method":method,"params":params});
        tokio::spawn(async move {
            hub.call(&local, &id, request(42, "obj_forward", p), false)
                .await
        })
    }

    async fn cancel_read(&self) {
        let home = self.local.lock().await.obj_home().await.unwrap();
        home.engine
            .exclusive(
                false,
                Box::pin(async {
                    let read = request(
                        42,
                        "obj_forward",
                        json!({"from":"impl","method":"obj_spaces"}),
                    );
                    let mut socket = Box::pin(self.hub.call(&self.local, &self.id, read, false));
                    assert!(futures_util::poll!(socket.as_mut()).is_pending());
                    assert!(self.local.try_lock().is_err());
                    drop(socket);
                    Ok(Value::Null)
                }),
            )
            .await
            .unwrap();
    }

    async fn check_settled(&self) {
        let local = self.local.lock().await;
        assert!(local.obj_kept.is_empty());
        assert!(local.obj_sending.is_empty());
        assert!(local.obj_unsettled.is_empty());
        let sql = local.obj.get().unwrap().engine.sql();
        let pending = sql
            .all(
                "SELECT seq FROM obj_chat_messages WHERE from_kind = 'pending'",
                &[],
            )
            .await
            .unwrap();
        assert!(pending.is_empty());
    }
}

#[test]
fn an_interrupted_judged_turn_can_be_retried_over_http() {
    deep(async {
        for url in relay_stores("sqlite::memory:") {
            interrupted_turn(&url, true).await;
            interrupted_turn(&url, false).await;
        }
    });
}

async fn interrupted_turn(url: &str, abort: bool) {
    let mut t = JudgedItem::new(url).await;
    let chat = ready_chat(
        &t.hub,
        &t.account,
        &t.owner,
        (&t.local, &t.id, &mut t.rx),
        &t.item,
    )
    .await;
    let p = json!({"chat":chat["id"],"client_id":"turn","text":"one turn","wait_s":1});
    let sending = t.forward("obj_chat_send", p.clone());
    t.paused(1).await;
    if abort {
        sending.abort();
        assert!(sending.await.unwrap_err().is_cancelled());
        t.judge.gate.add_permits(8);
    } else {
        t.local.lock().await.connections.remove(&t.id);
        t.judge.gate.close();
        let refused = sending.await.unwrap();
        assert_eq!(
            refused["error"]["data"]["code"], "unauthorized",
            "{refused}"
        );
    }
    let retry = call(&t.hub, &t.account, &t.owner, "obj_chat_send", p.clone())
        .await
        .unwrap();
    assert!(retry["id"].is_string(), "{retry}");
    let again = call(&t.hub, &t.account, &t.owner, "obj_chat_send", p)
        .await
        .unwrap();
    assert_eq!(retry, again);
    t.check_settled().await;
    let thread = format!("chat:{}", chat["id"].as_str().unwrap());
    let sent = t
        .hub
        .store
        .messages(&t.account.id, Some(&thread), 0, 10)
        .await
        .unwrap();
    assert_eq!(sent.len(), 1);
    let shown = call(
        &t.hub,
        &t.account,
        &t.owner,
        "obj_chat_messages",
        json!({"chat":chat["id"]}),
    )
    .await
    .unwrap();
    assert_eq!(shown["messages"].as_array().unwrap().len(), 1, "{shown}");
    assert_eq!(shown["messages"][0]["seq"], retry["seq"]);
}

#[test]
fn a_cancelled_ask_is_settled_before_the_same_key_replays() {
    deep(async {
        for url in relay_stores("sqlite::memory:") {
            let t = JudgedItem::new(&url).await;
            let p = json!({"item":t.item["id"],"client_id":"ask","text":"which?","wait_s":1});
            let asking = t.forward("obj_ask", p.clone());
            t.paused(1).await;
            asking.abort();
            assert!(asking.await.unwrap_err().is_cancelled());
            let busy = call(&t.hub, &t.account, &t.owner, "obj_ask", p.clone()).await;
            assert_eq!(busy.unwrap_err(), "unavailable");
            t.local.lock().await.connections.remove(&t.id);
            t.judge.gate.add_permits(1);
            t.await_settlement().await;
            let retry = call(&t.hub, &t.account, &t.owner, "obj_ask", p.clone())
                .await
                .unwrap();
            assert_eq!(retry["pending"], false, "{retry}");
            assert_eq!(retry["error"], "unavailable");
            assert!(retry.get("send").is_none());
            assert_eq!(
                retry,
                call(&t.hub, &t.account, &t.owner, "obj_ask", p)
                    .await
                    .unwrap()
            );
            t.check_settled().await;
        }
    });
}

#[test]
fn a_round_limited_ask_needs_a_new_client_id() {
    deep(async {
        for url in relay_stores("sqlite::memory:") {
            let t = JudgedItem::new(&url).await;
            let mut p = json!({"item":t.item["id"],"client_id":"ask","text":"which?"});
            let asking = t.forward("obj_ask", p.clone());
            for round in 1..=2 {
                t.paused(round).await;
                // A new policy invalidates the answer just as a changed recipient would.
                let mut local = t.local.lock().await;
                let mut policy = local.judge.policy.clone().unwrap();
                policy["timeout_s"] = json!(12 + round);
                local.judge.configure(Some(&policy));
                t.judge.gate.add_permits(1);
            }
            let refused = asking.await.unwrap();
            let error = &refused["error"];
            assert_eq!(error["data"]["code"], "unavailable", "{refused}");
            assert!(
                string(error, "message").contains("new client_id"),
                "{refused}"
            );
            let replay = call(&t.hub, &t.account, &t.owner, "obj_ask", p.clone())
                .await
                .unwrap();
            assert_eq!(replay["error"], "unavailable", "{replay}");
            p["client_id"] = json!("fresh");
            t.judge.gate.add_permits(1);
            let sent = call(&t.hub, &t.account, &t.owner, "obj_ask", p)
                .await
                .unwrap();
            assert!(sent["message"].is_string(), "{sent}");
            t.check_settled().await;
        }
    });
}

#[test]
fn cancelling_a_read_does_not_defer_the_next_inline_judgement() {
    deep(async {
        for url in relay_stores("sqlite::memory:") {
            let t = JudgedItem::new(&url).await;
            t.cancel_read().await;
            t.judge.gate.add_permits(1);
            let to = format!("{}/laptop/impl", t.account.handle);
            let p = json!({"from":"","params":{"to":to,"body":"after the read"}});
            let sent = t.hub.poll(&t.local, &t.id, "forward", &p).await.unwrap();
            assert!(sent["id"].is_string(), "{sent}");
            assert_eq!(t.judge.calls.load(Ordering::SeqCst), 1);
            assert!(!t.local.lock().await.judge.has_pending());
        }
    });
}

#[test]
fn aborting_a_snapshot_preserves_a_judged_ask_and_its_charge_on_the_same_socket() {
    deep(async {
        let dir = std::env::temp_dir().join(crate::random("scp-obj-judge-"));
        std::fs::create_dir_all(&dir).unwrap();
        let file = format!("sqlite://{}", dir.join("relay.db").display());
        for url in relay_stores(&file) {
            let t = JudgedItem::new(&url).await;
            let home = {
                let mut local = t.local.lock().await;
                let mut policy = local.judge.policy.clone().unwrap();
                policy["budget"]["per_minute"] = json!(1);
                local.judge.configure(Some(&policy));
                local.obj_home().await.unwrap()
            };
            let p = json!({"item":t.item["id"],"client_id":"ask","text":"which?"});
            let asking = t.forward("obj_ask", p.clone());
            t.paused(1).await;

            let limit = (home.engine.limits.obj_spaces_max * 4) as i64;
            let (reached, _release) = home.pause.arm(SPACES, limit.into(), false, 0);
            let read = t.forward("obj_spaces", json!({}));
            tokio::time::timeout(Duration::from_secs(5), reached)
                .await
                .unwrap()
                .unwrap();
            let mut local = t.local.try_lock().expect("snapshot held the account");
            read.abort();
            assert!(read.await.unwrap_err().is_cancelled());
            assert_eq!(local.obj_kept.len(), 1);
            assert!(!local.obj_kept.contains_key(&t.id));
            assert_eq!(local.obj_sending.len(), 1);
            assert!(!local.judge.has_pending());
            assert!(
                local
                    .judge
                    .spend("other", "other", crate::now_ms())
                    .is_err()
            );
            drop(local);

            t.judge.gate.add_permits(1);
            let sent = asking.await.unwrap();
            assert!(sent["result"]["message"].is_string(), "{sent}");
            let replay = call(&t.hub, &t.account, &t.owner, "obj_ask", p)
                .await
                .unwrap();
            assert_eq!(replay, sent["result"]);
            assert_eq!(t.judge.calls.load(Ordering::SeqCst), 1);
            t.check_settled().await;
        }
        let _ = std::fs::remove_dir_all(dir);
    });
}

#[test]
fn cancelling_a_forward_during_review_refunds_the_judge_budget() {
    deep(async {
        for url in relay_stores("sqlite::memory:") {
            let t = JudgedItem::new(&url).await;
            {
                let mut local = t.local.lock().await;
                let mut policy = local.judge.policy.clone().unwrap();
                policy["fail"] = json!("prefilter");
                policy["budget"]["per_minute"] = json!(1);
                local.judge.configure(Some(&policy));
            }
            let to = format!("{}/laptop/impl", t.account.handle);
            let forward = |id, body: &str| {
                let p = json!({"from":"","params":{"to":to,"body":body}});
                request(id, "forward", p)
            };
            let mut socket = Box::pin(t.hub.call(&t.local, &t.id, forward(1, "first"), false));
            tokio::select! {
                r = &mut socket => panic!("forward finished before review: {r}"),
                _ = t.paused(1) => {}
            }
            assert!(t.local.try_lock().is_ok());
            drop(socket);

            t.judge.gate.add_permits(1);
            let second = forward(2, "second");
            let sent = t.hub.call(&t.local, &t.id, second, false).await;
            assert!(sent["result"]["id"].is_string(), "{sent}");
            assert_eq!(t.judge.calls.load(Ordering::SeqCst), 2);
        }
    });
}

#[test]
fn cancelling_a_topic_dispatch_clears_the_judge_and_its_audience() {
    deep(async {
        for url in relay_stores("sqlite::memory:") {
            let t = JudgedItem::new(&url).await;
            t.hub
                .store
                .put_state(&t.account.id, "topic_machine:laptop", Some("true"))
                .await
                .unwrap();
            let topic = format!("{}/#updates", t.account.handle);
            let forward = |from: &str, method: &str, params: Value| json!({"from":from,"method":method,"params":params});
            for p in [
                forward("impl", "topic_create", json!({"topic":topic,"open":"org"})),
                forward("", "subscribe", json!({"topic":topic})),
            ] {
                let r = t
                    .hub
                    .call(&t.local, &t.id, request(1, "topic_forward", p), false)
                    .await;
                assert!(r.get("error").is_none(), "{r}");
            }
            let p = forward("", "publish", json!({"topic":topic,"body":"first"}));
            let publish = request(2, "topic_forward", p);
            let mut socket = Box::pin(t.hub.call(&t.local, &t.id, publish, false));
            tokio::select! {
                r = &mut socket => panic!("publish finished before review: {r}"),
                _ = t.paused(1) => {}
            }
            // The second dispatch restores the first audience before its first store read.
            t.judge.gate.add_permits(1);
            assert!(futures_util::poll!(socket.as_mut()).is_pending());
            assert!(t.local.try_lock().is_err());
            drop(socket);

            let p = forward("impl", "publish", json!({"topic":topic,"body":"second"}));
            t.judge.gate.add_permits(1);
            let sent = t
                .hub
                .poll(&t.local, &t.id, "topic_forward", &p)
                .await
                .unwrap();
            assert_eq!(sent["refused"], 0, "{sent}");
            assert_eq!(sent["reached"], 1, "{sent}");
            assert_eq!(t.judge.calls.load(Ordering::SeqCst), 2);
            assert!(!t.local.lock().await.judge.has_pending());
        }
    });
}

#[test]
fn cancelling_socket_dispatch_cannot_alias_two_http_judge_rounds() {
    deep(async {
        for url in relay_stores("sqlite::memory:") {
            let t = JudgedItem::new(&url).await;
            t.cancel_read().await;
            let asks = ["alpha", "beta"].map(|text| {
                let (hub, a, owner) = (t.hub.clone(), t.account.clone(), t.owner.clone());
                let p = json!({"item":t.item["id"],"client_id":text,"text":text});
                tokio::spawn(async move { call(&hub, &a, &owner, "obj_ask", p).await })
            });
            t.paused(2).await;
            assert_eq!(t.local.lock().await.obj_kept.len(), 2);
            t.judge.gate.close();
            let [first, second] = asks;
            let first = first.await.unwrap().unwrap();
            let second = second.await.unwrap().unwrap();
            assert!(first["message"].is_string(), "{first}");
            assert!(second["message"].is_string(), "{second}");
            assert_ne!(first["message"], second["message"]);
            assert_ne!(first["ask"]["id"], second["ask"]["id"]);
            t.check_settled().await;
        }
    });
}
