//! The app loop: the human's connection to the broker, the keys and the screen, over any ratatui backend.

use crate::model::{Action, Ask, Key, Model, Pending};
use crate::render;
use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::Terminal;
use ratatui::backend::Backend;
use scp_mcp::LocalFuture;
use scp_mcp::client::{CallError, Client};
use serde_json::{Value, json};
use std::collections::{HashSet, VecDeque};
use std::rc::Rc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::sync::mpsc;
use tokio::time::Instant;

type Answer = Result<Value, CallError>;

/// a new connection to the broker bound as the human at a terminal, and the human's address
pub type Connect = Rc<dyn Fn() -> LocalFuture<'static, Result<(Client, String), String>>>;

/// how often the app reconciles with the broker and how it backs off
#[derive(Debug, Clone)]
pub struct Pace {
    /// a snapshot and a full inbox read, for what no event reports: a parent link, a request answered or expired elsewhere
    pub reconcile: Duration,
    /// the first wait after a failure, doubled up to `retry_max`
    pub retry: Duration,
    pub retry_max: Duration,
    /// how long quitting waits for sends in flight
    pub quit: Duration,
}

impl Default for Pace {
    fn default() -> Self {
        Pace {
            reconcile: Duration::from_secs(15),
            retry: Duration::from_millis(500),
            retry_max: Duration::from_secs(30),
            quit: Duration::from_secs(3),
        }
    }
}

enum Done {
    Connected(Result<(Client, String), String>),
    Snapshot(Answer),
    Resolved(Answer),
    Mail(Answer),
    Acked(Answer),
    Sent(String, Answer),
}

enum What {
    Message(String),
    Answer(Ask, String),
}

/// a send not yet answered, sent again under its `client_id` after a reconnect so the broker delivers it once
struct Out {
    id: String,
    params: Value,
    what: What,
    flying: bool,
}

/// the broker side: one connection at a time, results back through `done` tagged with the connection they went out on
struct Link {
    client: Option<Rc<Client>>,
    epoch: u64,
    done: mpsc::UnboundedSender<(u64, Done)>,
    pace: Pace,
    backoff: Duration,
    retry_at: Option<Instant>,
    connecting: bool,
    snaps: usize,
    /// an event changed an agent while a snapshot was in flight, which may predate it: one more snapshot follows
    stale: bool,
    after: Value,
    reading: bool,
    again: bool,
    read_failed: bool,
    sweep_due: bool,
    /// the ids a full inbox read has seen so far
    sweep: Option<HashSet<String>>,
    acks: VecDeque<Vec<Value>>,
    acking: bool,
    outbox: Vec<Out>,
    sends: u64,
    started: u128,
}

fn now_ms() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis())
}

/// a lost connection rather than a refusal: worth sending again once connected
fn transport(error: &CallError) -> bool {
    !error.is_relay() || error.is_broker_stopping()
}

impl Link {
    fn ask(
        &self,
        method: &'static str,
        params: Value,
        done: impl FnOnce(Answer) -> Done + 'static,
    ) -> bool {
        let Some(client) = self.client.clone() else {
            return false;
        };
        let (tx, epoch) = (self.done.clone(), self.epoch);
        tokio::task::spawn_local(async move {
            let _ = tx.send((epoch, done(client.request(method, params).await)));
        });
        true
    }

    fn later(&mut self) {
        self.retry_at = Some(Instant::now() + self.backoff);
        self.backoff = (self.backoff * 2).min(self.pace.retry_max);
    }

    fn watch(&mut self) {
        self.snaps += usize::from(self.ask("watch", json!({}), Done::Snapshot));
    }

    fn snapshot(&mut self) {
        if self.snaps > 0 {
            self.stale = true;
        } else {
            self.snaps += usize::from(self.ask("snapshot", json!({}), Done::Snapshot));
        }
    }

    /// reads the human's unread mail past the last page, or again once the read in flight is back; a due sweep starts from the first
    fn mail(&mut self) {
        if self.reading {
            self.again = true;
            return;
        }
        if self.sweep_due && self.client.is_some() {
            self.sweep_due = false;
            self.after = json!(0);
            self.sweep = Some(HashSet::new());
        }
        self.again = false;
        self.reading = self.ask("inbox", json!({"after": self.after}), Done::Mail);
    }

    fn sweep(&mut self) {
        self.sweep_due = true;
        self.mail();
    }

    fn acks(&mut self) {
        if self.acking {
            return;
        }
        if let Some(seqs) = self.acks.front().cloned() {
            self.acking = self.ask("ack", json!({"seqs": seqs}), Done::Acked);
        }
    }

    fn flush(&mut self) {
        for at in 0..self.outbox.len() {
            if !self.outbox[at].flying {
                let id = self.outbox[at].id.clone();
                let params = self.outbox[at].params.clone();
                self.outbox[at].flying =
                    self.ask("send", params, move |answer| Done::Sent(id, answer));
            }
        }
    }

    fn push(&mut self, what: What, mut params: Value) {
        self.sends += 1;
        let id = format!(
            "meta-{}-{}-{}",
            std::process::id(),
            self.started,
            self.sends
        );
        params["client_id"] = json!(id);
        self.outbox.push(Out {
            id,
            params,
            what,
            flying: false,
        });
        self.flush();
    }

    fn connect(&mut self, connect: &Connect) {
        if self.connecting {
            return;
        }
        self.connecting = true;
        let (connect, tx, epoch) = (connect.clone(), self.done.clone(), self.epoch);
        tokio::task::spawn_local(async move {
            let _ = tx.send((epoch, Done::Connected(connect().await)));
        });
    }

    /// takes a bound connection: watches, reads the whole inbox once the orchestrator is known, and sends what waited
    fn up(&mut self, client: Client, model: &Model) -> mpsc::UnboundedReceiver<Vec<u8>> {
        self.epoch += 1;
        let fleet = client.notifications();
        self.client = Some(Rc::new(client));
        self.backoff = self.pace.retry;
        (self.snaps, self.stale, self.reading, self.acking) = (0, false, false, false);
        self.watch();
        if model.orch.is_some() {
            self.sweep();
        }
        self.acks();
        self.flush();
        fleet
    }

    fn down(&mut self, model: &mut Model, connect: &Connect) {
        self.client = None;
        self.epoch += 1;
        for out in &mut self.outbox {
            out.flying = false;
        }
        model.link = Some("the relay broker closed the connection: reconnecting".into());
        self.connect(connect);
    }
}

fn key_of(key: KeyEvent) -> Option<Key> {
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    Some(match key.code {
        KeyCode::Char('c' | 'q') if ctrl => Key::Quit,
        KeyCode::Char(c) if !ctrl => Key::Char(c),
        KeyCode::Enter => Key::Enter,
        KeyCode::Backspace => Key::Backspace,
        KeyCode::Tab => Key::Tab,
        KeyCode::BackTab => Key::BackTab,
        KeyCode::Esc => Key::Esc,
        KeyCode::Up => Key::Up,
        KeyCode::Down => Key::Down,
        KeyCode::PageUp => Key::PageUp,
        KeyCode::PageDown => Key::PageDown,
        _ => return None,
    })
}

async fn next(fleet: &mut Option<mpsc::UnboundedReceiver<Vec<u8>>>) -> Option<Vec<u8>> {
    match fleet {
        Some(fleet) => fleet.recv().await,
        None => std::future::pending().await,
    }
}

/// what a send came back with: delivered, held by the judge, queued for the bridge, or refused
fn report(model: &mut Model, what: What, answer: Answer) {
    let fate = match &answer {
        Ok(sent) if sent.get("held").is_some_and(|h| !h.is_null()) => Some(Pending::Held),
        Ok(sent) if sent["queued"] == true => Some(Pending::Queued),
        _ => None,
    };
    match (what, answer) {
        (What::Message(text), Err(error)) => {
            model.note(format!("not sent ({}): {text}", error.message()));
        }
        (What::Answer(ask, text), Err(error)) => model.unanswered(&ask.id, text, error.message()),
        (What::Message(text), Ok(_)) => match fate {
            Some(Pending::Held) => model.note(format!(
                "held by the judge, not delivered (swarm holds reviews it): {text}"
            )),
            Some(_) => model.note(format!("queued until the bridge links again: {text}")),
            None => model.sent(text),
        },
        (What::Answer(ask, text), Ok(_)) => match fate {
            Some(state) => {
                model.pending(&ask.id, state);
                let why = if state == Pending::Held {
                    "held by the judge, not delivered (swarm holds reviews it)"
                } else {
                    "queued until the bridge links again"
                };
                model.note(format!("your answer to {}: {why}: {text}", ask.from));
            }
            None => model.answered(&ask.id, text),
        },
    }
}

/// runs until the human quits or `events` ends, on `client`, bound as the human at a terminal, and on `connect` once that connection
/// is lost. Returns the texts of sends still unconfirmed when quitting stopped waiting for them
pub async fn run<B: Backend>(
    terminal: &mut Terminal<B>,
    events: &mut mpsc::UnboundedReceiver<Event>,
    client: Client,
    connect: Connect,
    model: &mut Model,
    pace: Pace,
) -> Result<Vec<String>, String> {
    let (tx, mut done) = mpsc::unbounded_channel();
    let mut link = Link {
        client: None,
        epoch: 0,
        done: tx,
        backoff: pace.retry,
        pace,
        retry_at: None,
        connecting: false,
        snaps: 0,
        stale: false,
        after: json!(0),
        reading: false,
        again: false,
        read_failed: false,
        sweep_due: false,
        sweep: None,
        acks: VecDeque::new(),
        acking: false,
        outbox: Vec::new(),
        sends: 0,
        started: now_ms(),
    };
    let mut fleet = Some(link.up(client, model));
    if model.orch.is_none() && model.want.is_some() && !model.starting {
        let want = model.want.clone();
        model.resolving = link.ask("rules", json!({"endpoint": want}), Done::Resolved);
    }
    let mut reconcile_at = Instant::now() + link.pace.reconcile;
    let mut quit_at: Option<Instant> = None;
    loop {
        terminal
            .draw(|frame| render::draw(frame, model))
            .map_err(|error| error.to_string())?;
        if quit_at.is_some_and(|at| link.outbox.is_empty() || Instant::now() >= at) {
            return Ok(link
                .outbox
                .into_iter()
                .map(|out| match out.what {
                    What::Message(text) | What::Answer(_, text) => text,
                })
                .collect());
        }
        let wake = [link.retry_at, quit_at]
            .into_iter()
            .flatten()
            .fold(reconcile_at, Instant::min);
        tokio::select! {
            line = next(&mut fleet) => {
                let Some(line) = line else {
                    fleet = None;
                    link.down(model, &connect);
                    continue;
                };
                let Ok(message) = serde_json::from_slice::<Value>(&line) else { continue };
                if message["method"] != "fleet" {
                    continue;
                }
                let event = &message["params"];
                let due = model.fleet(event);
                match event["type"].as_str() {
                    // the broker unsubscribed this watcher
                    Some("lagged") => link.watch(),
                    Some("presence" | "status") if link.snaps > 0 => link.stale = true,
                    _ if due.snapshot => link.snapshot(),
                    _ => {}
                }
                if due.mail {
                    link.mail();
                }
            }
            event = events.recv(), if quit_at.is_none() => {
                let action = match event {
                    None => Some(Action::Quit),
                    Some(Event::Paste(text)) => {
                        model.paste(&text);
                        None
                    }
                    Some(Event::Key(key)) if key.kind == KeyEventKind::Press => {
                        key_of(key).and_then(|key| model.key(key))
                    }
                    Some(_) => None,
                };
                match action {
                    Some(Action::Quit) => {
                        quit_at = Some(Instant::now() + link.pace.quit);
                        if !link.outbox.is_empty() {
                            model.note(format!("quitting once {} sends are confirmed", link.outbox.len()));
                        }
                    }
                    Some(Action::Picked) => link.mail(),
                    Some(Action::Send { to, text }) => {
                        let params = json!({"to": to, "body": text});
                        link.push(What::Message(text), params);
                    }
                    Some(Action::Reply { ask, text }) => {
                        let params = json!({"to": ask.from, "body": text, "kind": "reply", "reply_to": ask.id, "thread": ask.thread});
                        link.push(What::Answer(ask, text), params);
                    }
                    None => {}
                }
            }
            Some((epoch, answer)) = done.recv() => {
                if epoch != link.epoch && !matches!(answer, Done::Sent(..) | Done::Connected(_)) {
                    continue;
                }
                match answer {
                    Done::Connected(Ok((client, me))) => {
                        link.connecting = false;
                        model.me = me;
                        model.link = None;
                        fleet = Some(link.up(client, model));
                    }
                    Done::Connected(Err(error)) => {
                        link.connecting = false;
                        model.link = Some(format!("the relay broker is unreachable ({error}): reconnecting"));
                        link.later();
                    }
                    Done::Snapshot(answer) => {
                        link.snaps = link.snaps.saturating_sub(1);
                        match answer {
                            Ok(snapshot) => {
                                if model.snapshot(&snapshot).mail {
                                    link.mail();
                                }
                            }
                            Err(error) if !transport(&error) => model.note(error.message().to_owned()),
                            Err(_) => {}
                        }
                        if link.stale && link.snaps == 0 {
                            link.stale = false;
                            link.snapshot();
                        }
                    }
                    Done::Resolved(answer) => {
                        let address = answer.ok().and_then(|view| view["address"].as_str().map(str::to_owned));
                        if model.resolved(address).mail {
                            link.mail();
                        }
                    }
                    Done::Mail(Ok(page)) => {
                        link.reading = false;
                        link.backoff = link.pace.retry;
                        let messages = page["messages"].as_array().cloned().unwrap_or_default();
                        if !page["next"].is_null() {
                            link.after = page["next"].clone();
                        }
                        if let Some(seen) = &mut link.sweep {
                            seen.extend(messages.iter().filter_map(|m| m["id"].as_str().map(str::to_owned)));
                        }
                        let seqs = model.mail(&messages);
                        if !seqs.is_empty() {
                            link.acks.push_back(seqs);
                            link.acks();
                        }
                        if messages.is_empty() && let Some(seen) = link.sweep.take() {
                            model.unread(&seen);
                        }
                        // the broker's page size is its own: any page that was not empty may have more behind it
                        if link.again || !messages.is_empty() {
                            link.mail();
                        }
                    }
                    Done::Mail(Err(error)) => {
                        link.reading = false;
                        link.read_failed = true;
                        if !transport(&error) {
                            model.note(format!("reading your inbox failed, retrying: {}", error.message()));
                        }
                        link.later();
                    }
                    Done::Acked(Ok(_)) => {
                        link.acking = false;
                        link.acks.pop_front();
                        link.acks();
                    }
                    Done::Acked(Err(_)) => {
                        link.acking = false;
                        link.later();
                    }
                    Done::Sent(id, answer) => {
                        let Some(at) = link.outbox.iter().position(|out| out.id == id) else { continue };
                        match answer {
                            Err(error) if transport(&error) => {
                                link.outbox[at].flying = false;
                                link.later();
                            }
                            answer => {
                                let out = link.outbox.remove(at);
                                report(model, out.what, answer);
                            }
                        }
                    }
                }
            }
            _ = tokio::time::sleep_until(wake) => {
                let now = Instant::now();
                if now >= reconcile_at {
                    reconcile_at = now + link.pace.reconcile;
                    model.expire(now_ms() as i64);
                    link.snapshot();
                    if model.orch.is_some() {
                        link.sweep();
                    }
                }
                if link.retry_at.is_some_and(|at| now >= at) {
                    link.retry_at = None;
                    if link.client.is_none() {
                        link.connect(&connect);
                    } else {
                        if std::mem::take(&mut link.read_failed) {
                            link.mail();
                        }
                        link.acks();
                        link.flush();
                    }
                }
            }
        }
    }
}
