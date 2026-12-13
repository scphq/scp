//! `swarm meta` end to end: the real app loop on a test backend, against a real broker in a temp dir, with scripted agents.

use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
use ratatui::Terminal;
use ratatui::backend::{Backend, ClearType, TestBackend, WindowSize};
use ratatui::buffer::Cell;
use ratatui::layout::{Position, Size};
use scp_broker::paths::{Paths, socket_path};
use scp_broker::proto::Limits;
use scp_broker::server::{Broker, BrokerOptions};
use scp_broker::store::Engine;
use scp_mcp::client::Client;
use scp_meta::model::Model;
use serde_json::{Map, Value, json};
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::{Duration, Instant};
use tokio::sync::{mpsc, oneshot};

/// a broker on its own thread, in `/tmp/meta-<pid>`, stopped and removed on drop
struct Relay {
    home: PathBuf,
    stop: Option<oneshot::Sender<()>>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Relay {
    fn start() -> Self {
        let home = PathBuf::from(format!("/tmp/meta-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir(&home).unwrap();
        std::fs::set_permissions(&home, std::fs::Permissions::from_mode(0o700)).unwrap();
        let (stop, stopped) = oneshot::channel::<()>();
        let (ready, started) = std::sync::mpsc::channel();
        let dir = home.clone();
        let thread = std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            runtime.block_on(async move {
                let env = BTreeMap::from([
                    ("HOME".to_owned(), dir.to_string_lossy().into_owned()),
                    (
                        "SCP_DIR".to_owned(),
                        dir.join("r").to_string_lossy().into_owned(),
                    ),
                ]);
                let broker = Broker::start(BrokerOptions {
                    paths: Paths::new(dir.join("r")),
                    limits: Limits::default(),
                    policy_file: dir.join("policy.json"),
                    idle: Duration::from_secs(600),
                    env,
                    engine: Engine::default(),
                })
                .await
                .unwrap();
                ready.send(()).unwrap();
                broker
                    .run(async {
                        let _ = stopped.await;
                    })
                    .await
                    .unwrap();
            });
        });
        started.recv_timeout(Duration::from_secs(15)).unwrap();
        Relay {
            home,
            stop: Some(stop),
            thread: Some(thread),
        }
    }

    async fn connect(&self) -> Client {
        Client::connect(&socket_path(&self.home.join("r")))
            .await
            .unwrap()
    }

    /// an agent connection that claimed `handle`, under `parent` when given
    async fn agent(&self, handle: &str, harness: &str, parent: Option<&str>) -> Client {
        let client = self.connect().await;
        let mut claim = json!({"handle": handle, "harness": harness, "exact": true});
        if let Some(parent) = parent {
            claim["under"] = json!(parent);
        }
        let mut hello = Map::new();
        hello.insert("claim".into(), claim);
        let bound = client.hello(hello).await.unwrap();
        assert_eq!(bound["endpoint"]["address"], format!("local/{handle}"));
        client
    }
}

impl Drop for Relay {
    fn drop(&mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
        let _ = std::fs::remove_dir_all(&self.home);
    }
}

/// a test backend the test reads while the app draws into it
#[derive(Clone)]
struct Shared(Rc<RefCell<TestBackend>>);

impl Shared {
    fn screen(&self) -> String {
        let backend = self.0.borrow();
        let buffer = backend.buffer();
        buffer
            .content()
            .chunks(buffer.area.width as usize)
            .map(|row| row.iter().map(Cell::symbol).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n")
    }
}

impl Backend for Shared {
    type Error = <TestBackend as Backend>::Error;

    fn draw<'a, I>(&mut self, content: I) -> Result<(), Self::Error>
    where
        I: Iterator<Item = (u16, u16, &'a Cell)>,
    {
        self.0.borrow_mut().draw(content)
    }
    fn hide_cursor(&mut self) -> Result<(), Self::Error> {
        self.0.borrow_mut().hide_cursor()
    }
    fn show_cursor(&mut self) -> Result<(), Self::Error> {
        self.0.borrow_mut().show_cursor()
    }
    fn get_cursor_position(&mut self) -> Result<Position, Self::Error> {
        self.0.borrow_mut().get_cursor_position()
    }
    fn set_cursor_position<P: Into<Position>>(&mut self, position: P) -> Result<(), Self::Error> {
        self.0.borrow_mut().set_cursor_position(position)
    }
    fn clear(&mut self) -> Result<(), Self::Error> {
        self.0.borrow_mut().clear()
    }
    fn clear_region(&mut self, clear_type: ClearType) -> Result<(), Self::Error> {
        self.0.borrow_mut().clear_region(clear_type)
    }
    fn size(&self) -> Result<Size, Self::Error> {
        self.0.borrow().size()
    }
    fn window_size(&mut self) -> Result<WindowSize, Self::Error> {
        self.0.borrow_mut().window_size()
    }
    fn flush(&mut self) -> Result<(), Self::Error> {
        self.0.borrow_mut().flush()
    }
}

/// waits until the screen shows every one of `parts`
async fn shows(backend: &Shared, parts: &[&str]) -> String {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let screen = backend.screen();
        if parts.iter().all(|part| screen.contains(part)) {
            return screen;
        }
        assert!(
            Instant::now() < deadline,
            "never showed {parts:?}:\n{screen}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

async fn call(client: &Client, method: &str, params: Value) -> Value {
    client.request(method, params).await.unwrap()
}

fn press(keys: &mpsc::UnboundedSender<Event>, code: KeyCode) {
    keys.send(Event::Key(KeyEvent::new(code, KeyModifiers::NONE)))
        .unwrap();
}

fn type_line(keys: &mpsc::UnboundedSender<Event>, line: &str) {
    for c in line.chars() {
        press(keys, KeyCode::Char(c));
    }
}

#[test]
fn the_human_sees_decisions_answers_an_ask_and_steers_the_orchestrator() {
    let relay = Relay::start();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    tokio::task::LocalSet::new().block_on(&runtime, async {
        let lead = relay.agent("lead", "claude-code", None).await;
        let worker = relay.agent("impl", "codex", Some("local/lead")).await;
        let rev = relay.agent("rev", "codex", Some("local/lead")).await;
        let x = relay.agent("x", "pi", None).await;
        let _y = relay.agent("y", "pi", None).await;
        call(
            &worker,
            "status",
            json!({"state": "working", "note": "writing hook tests"}),
        )
        .await;

        let human = Rc::new(relay.connect().await);
        let me = scp_meta::bind_human(&human).await.unwrap();
        let backend = Shared(Rc::new(RefCell::new(TestBackend::new(100, 30))));
        let mut terminal = Terminal::new(backend.clone()).unwrap();
        let (keys, mut events) = mpsc::unbounded_channel();
        let app = tokio::task::spawn_local({
            let human = human.clone();
            let me = me.clone();
            async move {
                let mut model = Model::new(me, Some("local/lead".into()));
                scp_meta::app::run(&mut terminal, &mut events, human, &mut model).await
            }
        });

        let screen = shows(
            &backend,
            &["▾ lead", "impl", "\"writing hook tests\"", "rev"],
        )
        .await;
        assert!(!screen.contains(" x "), "{screen}");

        call(
            &lead,
            "send",
            json!({"to": me, "body": "plan is 2 workers, starting now"}),
        )
        .await;
        shows(&backend, &["lead: plan is 2 workers, starting now"]).await;
        let unread = call(&human, "inbox", json!({})).await;
        assert_eq!(unread["messages"], json!([]), "shown mail is acknowledged");

        let sent = call(
            &lead,
            "send",
            json!({"to": "local/impl", "body": "write the hook tests"}),
        )
        .await;
        call(
            &worker,
            "send",
            json!({"to": "local/lead", "body": "on it", "kind": "reply", "reply_to": sent["id"]}),
        )
        .await;
        call(
            &x,
            "send",
            json!({"to": "local/y", "body": "worker to worker"}),
        )
        .await;
        call(
            &rev,
            "send",
            json!({"to": "local/lead", "body": "found 2 issues"}),
        )
        .await;
        let screen = shows(
            &backend,
            &["◂ [cx] impl ×2 (thread collapsed)", "◂ [cx] rev: message"],
        )
        .await;
        assert!(
            !screen.contains("] y") && !screen.contains("] x"),
            "{screen}"
        );

        let asked = tokio::task::spawn_local({
            let me = me.clone();
            async move {
                call(
                    &rev,
                    "ask",
                    json!({"to": me, "body": "squash or keep commits?", "wait_s": 30}),
                )
                .await
            }
        });
        shows(
            &backend,
            &["needs you (1)", "1 rev: squash or keep commits?"],
        )
        .await;
        press(&keys, KeyCode::Tab);
        type_line(&keys, "squash");
        press(&keys, KeyCode::Enter);
        let answer = asked.await.unwrap();
        assert_eq!(answer["reply"]["body"]["text"], "squash", "{answer}");
        let screen = shows(
            &backend,
            &[
                "needs you (0)",
                "✓ you → rev: squash (re: squash or keep commits?)",
            ],
        )
        .await;
        assert!(screen.contains("nothing waiting"), "{screen}");

        press(&keys, KeyCode::Esc);
        type_line(&keys, "ship it");
        press(&keys, KeyCode::Enter);
        shows(&backend, &["you: ship it"]).await;
        let mail = call(&lead, "inbox", json!({})).await;
        let texts: Vec<&Value> = mail["messages"]
            .as_array()
            .unwrap()
            .iter()
            .map(|m| &m["body"]["text"])
            .collect();
        assert!(texts.contains(&&json!("ship it")), "{mail}");

        call(&worker, "status", json!({"state": "done"})).await;
        shows(&backend, &["impl  ✓ done"]).await;

        drop(keys);
        app.await.unwrap().unwrap();
    });
}
