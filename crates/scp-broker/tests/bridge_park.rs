use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU8, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::watch;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::protocol::CloseFrame;
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;

const OK: u8 = 0;
const REFUSE: u8 = 1;
const REVOKE: u8 = 2;
const DENY: u8 = 3;
const BUSY: u8 = 4;
const SLOW: u8 = 5;
const ROLLOUT: u8 = 6;
const SLOW_ROLLOUT: u8 = 7;

/// a hub whose answer to a bridge's hello the test sets: link it, refuse it (`SLOW`: after 700 ms), revoke it, deny the socket, refuse
/// yielding hellos, or turn it away with the rollout notice and 4012 (`SLOW_ROLLOUT`: after 700 ms)
struct Hub {
    mode: AtomicU8,
    sockets: AtomicUsize,
    hellos: Mutex<Vec<Value>>,
    replace: watch::Sender<u64>,
}

impl Hub {
    fn set(&self, mode: u8) {
        self.mode.store(mode, Ordering::SeqCst);
    }

    fn hellos(&self) -> Vec<Value> {
        self.hellos.lock().expect("hellos").clone()
    }

    /// closes every open bridge socket with 4000, as a newer bridge for the machine would
    fn replace(&self) {
        self.replace.send_modify(|n| *n += 1);
    }
}

async fn serve(listener: TcpListener, hub: Arc<Hub>) {
    loop {
        let Ok((mut tcp, _)) = listener.accept().await else {
            return;
        };
        let hub = hub.clone();
        hub.sockets.fetch_add(1, Ordering::SeqCst);
        tokio::spawn(async move {
            if hub.mode.load(Ordering::SeqCst) == DENY {
                let mut request = Vec::new();
                let mut chunk = [0u8; 1024];
                while !request.windows(4).any(|w| w == b"\r\n\r\n") {
                    match tcp.read(&mut chunk).await {
                        Ok(n) if n > 0 => request.extend_from_slice(&chunk[..n]),
                        _ => return,
                    }
                }
                let body = r#"{"error":"revoked"}"#;
                let response = format!(
                    "HTTP/1.1 401 Unauthorized\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = tcp.write_all(response.as_bytes()).await;
                return;
            }
            let Ok(mut socket) = tokio_tungstenite::accept_async(tcp).await else {
                return;
            };
            let mut replaced = hub.replace.subscribe();
            loop {
                let message = tokio::select! {
                    message = socket.next() => message,
                    _ = replaced.changed() => {
                        let _ = socket.send(Message::Close(Some(CloseFrame { code: CloseCode::from(4000), reason: "replaced by a newer bridge".into() }))).await;
                        return;
                    }
                };
                let Some(Ok(Message::Text(text))) = message else {
                    return;
                };
                let frame: Value = serde_json::from_str(text.as_str()).unwrap_or_default();
                if !frame["id"].is_u64() {
                    continue;
                }
                let method = frame["method"].as_str().unwrap_or_default();
                let mut reply = json!({"jsonrpc": "2.0", "id": frame["id"], "result": {}});
                if method == "hello" {
                    let mode = hub.mode.load(Ordering::SeqCst);
                    hub.hellos
                        .lock()
                        .expect("hellos")
                        .push(frame["params"].clone());
                    let yielding = frame["params"]["yield"] == true;
                    match mode {
                        mode @ (REFUSE | SLOW) => {
                            if mode == SLOW {
                                tokio::time::sleep(Duration::from_millis(700)).await;
                            }
                            reply = json!({"jsonrpc": "2.0", "id": frame["id"], "error": {"code": -32000, "message": "the token is not valid here", "data": {"code": "unauthorized"}}});
                        }
                        mode @ (ROLLOUT | SLOW_ROLLOUT) => {
                            if mode == SLOW_ROLLOUT {
                                tokio::time::sleep(Duration::from_millis(700)).await;
                            }
                            let notice = json!({"jsonrpc": "2.0", "method": "rollout", "params": {"id": "r1", "wait_s": 300, "poll_s": 60, "jitter_s": 0}});
                            let _ = socket.send(Message::text(notice.to_string())).await;
                            let _ = socket
                                .send(Message::Close(Some(CloseFrame {
                                    code: CloseCode::from(4012),
                                    reason: "the hub is updating".into(),
                                })))
                                .await;
                            return;
                        }
                        REVOKE => {
                            let revoked = json!({"jsonrpc": "2.0", "method": "revoked", "params": {"reason": "the token was revoked"}});
                            let _ = socket.send(Message::text(revoked.to_string())).await;
                            let _ = socket
                                .send(Message::Close(Some(CloseFrame {
                                    code: CloseCode::Policy,
                                    reason: "the token was revoked".into(),
                                })))
                                .await;
                            return;
                        }
                        BUSY if yielding => {
                            reply = json!({"jsonrpc": "2.0", "id": frame["id"], "error": {"code": -32000, "message": "a newer bridge for machine m1 is connected", "data": {"code": "unavailable"}}});
                        }
                        _ => {
                            reply["result"] =
                                json!({"account": "acct", "others": [], "endpoints": []});
                        }
                    }
                }
                if socket.send(Message::text(reply.to_string())).await.is_err() {
                    return;
                }
            }
        });
    }
}

async fn hub(mode: u8) -> (String, Arc<Hub>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let url = format!("http://{}", listener.local_addr().expect("address"));
    let hub = Arc::new(Hub {
        mode: AtomicU8::new(mode),
        sockets: AtomicUsize::new(0),
        hellos: Mutex::new(Vec::new()),
        replace: watch::channel(0).0,
    });
    tokio::spawn(serve(listener, hub.clone()));
    (url, hub)
}

struct Broker {
    child: Child,
    home: PathBuf,
}

impl Broker {
    fn start(hub: &str, parked_ms: u64) -> Broker {
        let home = PathBuf::from(format!("/tmp/scp-bp-{:08x}", rand::random::<u32>()));
        let config = home.join(".config");
        std::fs::create_dir_all(config.join("scp")).expect("config");
        std::fs::write(
            config.join("scp/cloud.json"),
            json!({"bridge": true, "machine": "m1"}).to_string(),
        )
        .expect("cloud.json");
        let log = std::fs::File::create(home.join("broker.log")).expect("log");
        let child = Command::new(env!("CARGO_BIN_EXE_scp-broker"))
            .args(["daemon", "--idle", "120", "--policy"])
            .arg(home.join("policy.json"))
            .env_clear()
            .env("HOME", &home)
            .env("PATH", "/usr/bin:/bin")
            .env("SCP_DIR", home.join("relay"))
            .env("XDG_CONFIG_HOME", &config)
            .env("SCP_RELAY", hub)
            .env("SCP_TOKEN", "t")
            .env("SCP_BRIDGE_PARKED_MS", parked_ms.to_string())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(log)
            .spawn()
            .expect("run scp-broker");
        Broker { child, home }
    }

    fn dir(&self) -> PathBuf {
        self.home.join("relay")
    }

    fn call(&self, method: &str) -> Value {
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            if let Some(answer) = call(&self.dir(), method) {
                return answer;
            }
            assert!(
                Instant::now() < deadline,
                "the broker never answered {method}"
            );
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    fn status(&self) -> Value {
        self.call("cloud_status")
    }

    /// the status once `until` holds, or None after `wait`
    fn status_until(&self, wait: Duration, until: impl Fn(&Value) -> bool) -> Option<Value> {
        let deadline = Instant::now() + wait;
        loop {
            let status = self.status();
            if until(&status) {
                return Some(status);
            }
            if Instant::now() > deadline {
                return None;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    fn linked_within(&self, wait: Duration) -> bool {
        self.status_until(wait, |s| s["connected"] == true)
            .is_some()
    }

    fn down_with(&self, prefix: &str) -> Value {
        self.status_until(Duration::from_secs(15), |s| {
            s["connected"] == false
                && s["last_error"]
                    .as_str()
                    .is_some_and(|e| e.starts_with(prefix))
        })
        .unwrap_or_else(|| panic!("the bridge never showed {prefix:?}: {}", self.status()))
    }

    /// the log lines that say the link went down
    fn downs(&self) -> usize {
        std::fs::read_to_string(self.home.join("broker.log"))
            .unwrap_or_default()
            .lines()
            .filter(|line| line.contains("not linked to the hub"))
            .count()
    }
}

impl Drop for Broker {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = std::fs::remove_dir_all(&self.home);
    }
}

fn call(dir: &Path, method: &str) -> Option<Value> {
    let stream = UnixStream::connect(dir.join("relay.sock")).ok()?;
    stream.set_read_timeout(Some(Duration::from_secs(5))).ok()?;
    let mut reader = BufReader::new(stream.try_clone().ok()?);
    let mut stream = stream;
    for (id, (method, params)) in [
        ("hello", json!({"protocol": "scp/1", "human": true})),
        (method, json!({})),
    ]
    .into_iter()
    .enumerate()
    {
        let frame = json!({"jsonrpc": "2.0", "id": id + 1, "method": method, "params": params});
        writeln!(stream, "{frame}").ok()?;
        let mut line = String::new();
        reader.read_line(&mut line).ok()?;
        let answer: Value = serde_json::from_str(&line).ok()?;
        if id == 1 {
            return answer.get("result").cloned();
        }
    }
    None
}

/// a bridge turned away with `refusal`; whether it links on its own once the hub takes it again
async fn recovers(refusal: u8, then: u8, shown: &'static str, parked_ms: u64) -> bool {
    let (url, hub) = hub(refusal).await;
    tokio::task::spawn_blocking(move || {
        let broker = Broker::start(&url, parked_ms);
        let parked = broker.down_with(shown);
        hub.set(then);
        std::thread::sleep(Duration::from_millis(1500));
        let still = broker.status();
        assert_eq!(still["connected"], false);
        assert_eq!(still["last_error"], parked["last_error"], "{still}");
        hub.set(OK);
        let linked = broker.linked_within(Duration::from_secs(3));
        if !linked {
            assert_eq!(
                hub.sockets.load(Ordering::SeqCst),
                1,
                "a parked bridge retried at the backoff"
            );
        }
        assert_eq!(
            broker.downs(),
            1,
            "a parked bridge logged more than its state change"
        );
        linked
    })
    .await
    .expect("test")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_handshake_refused_unauthorized_links_again_once_the_hub_recovers() {
    assert!(recovers(REFUSE, REFUSE, "the hub refused this bridge: ", 400).await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_bridge_closed_with_1008_links_again_once_the_hub_recovers() {
    for then in [DENY, REFUSE] {
        assert!(
            recovers(
                REVOKE,
                then,
                "revoked or unauthorized: the token was revoked",
                400
            )
            .await
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_relink_during_a_parked_attempt_gets_a_fresh_attempt_once_that_one_is_refused() {
    let (url, hub) = hub(REFUSE).await;
    tokio::task::spawn_blocking(move || {
        let broker = Broker::start(&url, 60_000);
        broker.down_with("the hub refused this bridge: ");
        hub.set(SLOW);
        broker.call("bridge_relink");
        let deadline = Instant::now() + Duration::from_secs(5);
        while hub.hellos().len() < 2 {
            assert!(Instant::now() < deadline, "the relink never said hello");
            std::thread::sleep(Duration::from_millis(20));
        }
        broker.call("bridge_relink");
        hub.set(OK);
        assert!(broker.linked_within(Duration::from_secs(4)));
        assert_eq!(hub.sockets.load(Ordering::SeqCst), 3);
    })
    .await
    .expect("test");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_parked_bridge_turned_away_by_a_rollout_stays_parked_with_its_refusal() {
    assert!(recovers(REFUSE, ROLLOUT, "the hub refused this bridge: ", 400).await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_relink_during_an_attempt_turned_away_for_a_rollout_gets_a_fresh_attempt_at_once() {
    let (url, hub) = hub(REFUSE).await;
    tokio::task::spawn_blocking(move || {
        let broker = Broker::start(&url, 60_000);
        broker.down_with("the hub refused this bridge: ");
        hub.set(SLOW_ROLLOUT);
        broker.call("bridge_relink");
        let deadline = Instant::now() + Duration::from_secs(5);
        while hub.hellos().len() < 2 {
            assert!(Instant::now() < deadline, "the relink never said hello");
            std::thread::sleep(Duration::from_millis(20));
        }
        broker.call("bridge_relink");
        hub.set(OK);
        assert!(broker.linked_within(Duration::from_secs(4)));
        assert_eq!(hub.sockets.load(Ordering::SeqCst), 3);
    })
    .await
    .expect("test");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_refused_bridge_waits_the_parked_interval_not_the_backoff() {
    assert!(!recovers(REFUSE, REFUSE, "the hub refused this bridge: ", 60_000).await);
    assert!(!recovers(REVOKE, DENY, "revoked or unauthorized: ", 60_000).await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_replaced_bridge_yields_while_the_machine_is_held_and_takes_it_once_free() {
    let (url, hub) = hub(OK).await;
    tokio::task::spawn_blocking(move || {
        let broker = Broker::start(&url, 300);
        assert!(broker.linked_within(Duration::from_secs(15)));
        assert!(hub.hellos().iter().all(|h| h.get("yield").is_none()));
        hub.set(BUSY);
        hub.replace();
        let replaced = broker.down_with("replaced: replaced by a newer bridge");
        std::thread::sleep(Duration::from_millis(1500));
        assert_eq!(broker.status()["last_error"], replaced["last_error"]);
        let after = hub.hellos()[1..].to_vec();
        assert!(after.len() >= 2, "the replaced bridge never tried again");
        assert!(after.iter().all(|h| h["yield"] == true), "{after:?}");
        hub.set(OK);
        assert!(broker.linked_within(Duration::from_secs(3)));
        assert_eq!(hub.hellos().last().expect("hello")["yield"], true);

        hub.set(BUSY);
        hub.replace();
        broker.down_with("replaced: ");
        let before = hub.hellos().len();
        broker.call("bridge_relink");
        assert!(broker.linked_within(Duration::from_secs(3)));
        let relinked = &hub.hellos()[before..];
        assert!(
            relinked.iter().any(|h| h.get("yield").is_none()),
            "{relinked:?}"
        );
    })
    .await
    .expect("test");
}
