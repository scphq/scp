//! The app loop: the human's connection to the broker, the keys and the screen, over any ratatui backend.

use crate::Human;
use crate::model::{Action, Approvals, Ask, Key, Model, Pending};
use crate::render;
use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::Terminal;
use ratatui::backend::Backend;
use ratatui::layout::Rect;
use scp_mcp::LocalFuture;
use scp_mcp::client::{CallError, Client};
use serde_json::{Value, json};
use std::collections::{BTreeSet, HashSet};
use std::rc::Rc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::sync::mpsc;
use tokio::time::Instant;

type Answer = Result<Value, CallError>;

/// why no connection was made: a `fatal` reason ends the app, any other is tried again
#[derive(Debug, Clone)]
pub struct Refused {
    pub message: String,
    pub fatal: bool,
}

/// the operator connection and its notifications, taken as it opened so that none is missed
pub type Operator = (Client, mpsc::UnboundedReceiver<Vec<u8>>);

/// a terminal event and when the terminal reader read it, which every delay of the answer keys is measured by
pub type Input = (Event, std::time::Instant);

/// a new connection to the broker bound as the human at a terminal
pub type Connect = Rc<dyn Fn() -> LocalFuture<'static, Result<(Client, Human), Refused>>>;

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
    /// how long after its first try a send a lost connection cut off is tried once more under its `client_id`, well inside the
    /// 24 h the broker keeps one
    pub resend_within: Duration,
}

impl Default for Pace {
    fn default() -> Self {
        Pace {
            reconcile: Duration::from_secs(15),
            retry: Duration::from_millis(500),
            retry_max: Duration::from_secs(30),
            quit: Duration::from_secs(3),
            resend_within: Duration::from_secs(600),
        }
    }
}

enum Done {
    Connected(Result<(Client, Human), Refused>),
    Snapshot(Answer),
    Resolved(Result<Option<Value>, CallError>),
    Mail(Answer),
    Acked(Vec<i64>),
    Sent(u64, Answer),
    /// the broker's answer to the human's answer to permission prompt `.0`
    Answered(String, Answer),
}

enum What {
    Message(String),
    Answer(Ask, String),
    /// swarm meta's own notice to the orchestrator, sent to its endpoint id alone and never put in a draft
    Notice(String),
}

impl What {
    fn text(&self) -> &str {
        match self {
            What::Message(text) | What::Answer(_, text) | What::Notice(text) => text,
        }
    }
}

/// a send not yet answered; `attempt` names its latest try, whose answer alone counts
struct Out {
    attempt: u64,
    params: Value,
    what: What,
    to_id: String,
    first: Instant,
    retried: bool,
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
    /// the connection's first snapshot is in, so sends may start
    ready: bool,
    /// a connection was lost since the last one was ready
    dropped: bool,
    snaps: usize,
    /// an event changed an agent while a snapshot was in flight, which may predate it: that snapshot is dropped for a new one
    stale: bool,
    after: Value,
    reading: bool,
    again: bool,
    read_failed: bool,
    read_noted: bool,
    sweep_due: bool,
    /// the ids a full inbox read has seen so far
    sweep: Option<HashSet<String>>,
    acks: BTreeSet<i64>,
    acking: bool,
    page: usize,
    outbox: Vec<Out>,
    attempts: u64,
    sends: u64,
    started: u128,
    /// the human endpoint's id
    human: String,
    quitting: bool,
    /// what quitting saw go undelivered, and why
    undone: Vec<String>,
}

pub(crate) fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64)
}

/// a lost connection rather than a refusal
fn transport(error: &CallError) -> bool {
    !error.is_relay() || error.is_broker_stopping()
}

impl Link {
    fn new(done: mpsc::UnboundedSender<(u64, Done)>, pace: Pace) -> Link {
        Link {
            client: None,
            epoch: 0,
            done,
            backoff: pace.retry,
            pace,
            retry_at: None,
            connecting: false,
            ready: false,
            dropped: false,
            snaps: 0,
            stale: false,
            after: json!(0),
            reading: false,
            again: false,
            read_failed: false,
            read_noted: false,
            sweep_due: false,
            sweep: None,
            acks: BTreeSet::new(),
            acking: false,
            page: 100,
            outbox: Vec::new(),
            attempts: 0,
            sends: 0,
            started: u128::try_from(now_ms()).unwrap_or(0),
            human: String::new(),
            quitting: false,
            undone: Vec::new(),
        }
    }

    /// whether the human connection is up: ready, and its client not closed, which it can be before the loop handles that
    fn human_ready(&self) -> bool {
        self.ready && self.client.as_ref().is_some_and(|c| !c.closed())
    }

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

    /// asks the broker for the agent `want` names: its canonical address from `rules`, then that address among all endpoints,
    /// listed or not
    fn resolve(&self, want: String) {
        let Some(client) = self.client.clone() else {
            return;
        };
        let (tx, epoch) = (self.done.clone(), self.epoch);
        tokio::task::spawn_local(async move {
            let found = async {
                let address = match client.request("rules", json!({"endpoint": want})).await {
                    Ok(view) => view["address"].as_str().unwrap_or(&want).to_owned(),
                    Err(error) if transport(&error) => return Err(error),
                    Err(_) => want,
                };
                let all = client.request("snapshot", json!({"all": true})).await?;
                Ok(all["endpoints"]
                    .as_array()
                    .and_then(|list| list.iter().find(|e| e["address"] == address.as_str()))
                    .cloned())
            };
            let _ = tx.send((epoch, Done::Resolved(found.await)));
        });
    }

    /// reads the human's unread mail past the last page, or again once the read in flight is back; a due sweep starts from the first
    fn mail(&mut self) {
        if self.reading {
            self.again = true;
            return;
        }
        if self.read_failed || self.client.is_none() {
            return;
        }
        if self.sweep_due {
            self.sweep_due = false;
            self.after = json!(0);
            self.sweep = Some(HashSet::new());
        }
        self.again = false;
        self.reading = self.ask("inbox", json!({"after": self.after}), Done::Mail);
    }

    /// a full inbox read, unless one is still on its way to the last page
    fn sweep(&mut self) {
        if self.sweep.is_none() {
            self.sweep_due = true;
        }
        self.mail();
    }

    fn acks(&mut self) {
        if self.acking || self.acks.is_empty() {
            return;
        }
        let batch: Vec<i64> = self.acks.iter().take(self.page).copied().collect();
        let seqs = batch.clone();
        self.acking = self.ask("ack", json!({"seqs": seqs}), move |_| Done::Acked(batch));
    }

    fn send(&mut self, at: usize) {
        self.attempts += 1;
        let attempt = self.attempts;
        self.outbox[at].attempt = attempt;
        let params = self.outbox[at].params.clone();
        self.outbox[at].flying =
            self.ask("send", params, move |answer| Done::Sent(attempt, answer));
    }

    fn push(&mut self, what: What, to_id: String, mut params: Value) {
        self.sends += 1;
        let id = format!(
            "meta-{}-{}-{}",
            std::process::id(),
            self.started,
            self.sends
        );
        params["client_id"] = json!(id);
        self.outbox.push(Out {
            attempt: 0,
            params,
            what,
            to_id,
            first: Instant::now(),
            retried: false,
            flying: false,
        });
        self.send(self.outbox.len() - 1);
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

    /// what did not get through: back to the draft it came from, and in the quit report while quitting
    fn undelivered(&mut self, model: &mut Model, what: What, why: &str) {
        if self.quitting {
            self.undone.push(format!("{why}: {}", what.text()));
        }
        match what {
            What::Message(text) => model.returned(None, text, why),
            What::Answer(ask, text) => model.returned(Some(&ask.id), text, why),
            What::Notice(_) => model.note(format!(
                "swarm meta could not tell the orchestrator that permission prompts no longer show here: {why}"
            )),
        }
    }

    /// what a send came back with: delivered, held by a judge, queued for the bridge, or refused
    fn report(&mut self, model: &mut Model, what: What, to: &str, answer: Answer) {
        let sent = match answer {
            Ok(sent) => sent,
            Err(error) => {
                let why = format!("not sent ({})", error.message());
                return self.undelivered(model, what, &why);
            }
        };
        let fate = if sent.get("held").is_some_and(|h| !h.is_null()) {
            Some(Pending::Held {
                local: sent["held"]["side"] == "local",
            })
        } else if sent["queued"] == true {
            Some(Pending::Queued)
        } else {
            None
        };
        let why = match fate {
            None => {
                return match what {
                    What::Message(text) => model.sent(text),
                    What::Answer(ask, text) => model.answered(&ask.id, to, text),
                    What::Notice(_) => model.note(format!(
                        "swarm meta told {to} that permission prompts no longer show here"
                    )),
                };
            }
            Some(Pending::Held { local: true }) => "held by the judge (swarm holds reviews it)",
            Some(Pending::Held { local: false }) => "held by the hub's judge",
            Some(_) => "queued until the bridge links again",
        };
        match what {
            What::Message(text) | What::Notice(text) => {
                if self.quitting {
                    self.undone.push(format!("{why}: {text}"));
                }
                model.note(format!("{why}, not delivered: {text}"));
            }
            What::Answer(ask, text) => {
                model.pending(&ask.id, fate.unwrap_or(Pending::Queued));
                model.note(format!("your answer to {} is {why}: {text}", ask.from));
            }
        }
    }

    /// takes a bound connection: watches, resolves a target still unresolved and reads the whole inbox. Acks waiting from the last
    /// connection are dropped, as the sweep finds what to acknowledge again
    fn up(
        &mut self,
        client: Client,
        human: Human,
        model: &mut Model,
    ) -> mpsc::UnboundedReceiver<Vec<u8>> {
        self.epoch += 1;
        let fleet = client.notifications();
        self.client = Some(Rc::new(client));
        (self.ready, self.snaps, self.stale) = (false, 0, false);
        (self.reading, self.read_failed, self.acking) = (false, false, false);
        self.acks.clear();
        self.page = human.page;
        if !self.human.is_empty() && human.id != self.human {
            model.rebound(human.id.clone());
            for out in std::mem::take(&mut self.outbox) {
                self.undelivered(
                    model,
                    out.what,
                    "outcome unknown: the relay's human changed",
                );
            }
            self.after = json!(0);
            self.sweep = None;
        }
        self.human = human.id;
        model.me = human.address;
        model.me_id = self.human.clone();
        self.watch();
        if model.orch.is_none()
            && model.starting.is_none()
            && let Some(want) = model.want.clone()
        {
            self.resolve(want);
        }
        if model.orch.is_some() {
            self.sweep();
        }
        fleet
    }

    fn down(&mut self, model: &mut Model) {
        self.client = None;
        self.epoch += 1;
        (self.ready, self.dropped) = (false, true);
        (self.reading, self.acking, self.snaps) = (false, false, 0);
        self.acks.clear();
        for out in &mut self.outbox {
            out.flying = false;
        }
        model.link_lost("the relay broker closed the connection: reconnecting".into());
        self.later();
    }

    /// the connection's first snapshot is in: sends may start, and a send a lost connection cut off is tried once more when it
    /// still can be, under its `client_id`, else returned with its outcome unknown
    fn ready(&mut self, model: &mut Model) {
        self.ready = true;
        self.backoff = self.pace.retry;
        model.link = None;
        if std::mem::take(&mut self.dropped) {
            model.gap("the connection to the relay was lost");
        }
        let mut at = 0;
        while at < self.outbox.len() {
            let out = &self.outbox[at];
            if out.flying {
                at += 1;
                continue;
            }
            let last = out.params["to"].as_str().unwrap_or_default();
            let asks = match &out.what {
                What::Answer(ask, _) => model.dock.iter().any(|a| {
                    a.id == ask.id
                        && a.state == Pending::Sending
                        && a.expires.is_none_or(|at| at > now_ms())
                }),
                What::Message(_) | What::Notice(_) => true,
            };
            let fresh = !out.retried && out.first.elapsed() < self.pace.resend_within;
            let to = match &out.what {
                What::Notice(_) => model.listed(&out.to_id),
                _ => model.address_of(&out.to_id, last),
            };
            match to.filter(|_| asks && fresh) {
                Some(to) => {
                    self.outbox[at].retried = true;
                    self.outbox[at].params["to"] = json!(to);
                    self.send(at);
                    at += 1;
                }
                None => {
                    let out = self.outbox.remove(at);
                    let why = "outcome unknown: the connection was lost while it was sent";
                    self.undelivered(model, out.what, why);
                }
            }
        }
    }
}

/// sends swarm meta's notice to the orchestrator, when one is due
fn tell(link: &mut Link, model: &mut Model) {
    if let Some((id, to, text)) = model.take_notice() {
        let params = json!({"to": to, "body": text, "kind": "message"});
        link.push(What::Notice(text), id, params);
    }
}

/// a terminal key event as the model reads it: a press or repeat the model has no use for is `Other`, so that it still ends a review,
/// and a release is none. A key with Alt, Meta or Super may have begun with an Esc at the terminal (a multiplexer or a slow link merges
/// Esc with the next key), so it is `Modified`: it never types or answers. Only a press of `t` or `x` with exactly Control and no lock
/// state is a chord, as the bare control byte of a legacy terminal reads
fn key_of(key: KeyEvent) -> Option<Key> {
    if key.kind == KeyEventKind::Release {
        return None;
    }
    // before repeats, so that a held key with Alt, Meta or Super is ignored like its press
    let merged = KeyModifiers::ALT | KeyModifiers::META | KeyModifiers::SUPER;
    if key.modifiers.intersects(merged) {
        return Some(Key::Modified);
    }
    if key.kind == KeyEventKind::Repeat {
        return Some(Key::Other);
    }
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    let chord = key.modifiers == KeyModifiers::CONTROL && key.state.is_empty();
    Some(match key.code {
        KeyCode::Char('c' | 'q') if ctrl => Key::Quit,
        KeyCode::Char('t') if chord => Key::Allow,
        KeyCode::Char('x') if chord => Key::Deny,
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
        _ => Key::Other,
    })
}

/// sends the human's answer to prompt `id` on the operator connection, enqueued in the same turn that finds the human client open, so
/// that a close of it already seen stops the answer; otherwise the model hears that it was not sent
fn answer_prompt(
    link: &Link,
    operator: Option<&Rc<Client>>,
    model: &mut Model,
    id: String,
    allow: bool,
) {
    match operator {
        Some(client) if link.human_ready() => {
            let choice = if allow { "allow" } else { "deny" };
            let reply = client.request_line("prompt_answer", json!({"id": id, "choice": choice}));
            let (tx, epoch) = (link.done.clone(), link.epoch);
            tokio::task::spawn_local(async move {
                let answer = reply.await.map(|_| Value::Null);
                let _ = tx.send((epoch, Done::Answered(id, answer)));
            });
        }
        _ => model.unsent(&id),
    }
}

/// the answer due by `clock`, unless an input read before it still waits in `events`, which is handled first and calls it off, or the
/// terminal no longer has the size of the frame last flushed
fn answer_due<B: Backend>(
    terminal: &Terminal<B>,
    laid: Option<Rect>,
    events: &mpsc::UnboundedReceiver<Input>,
    link: &Link,
    operator: Option<&Rc<Client>>,
    model: &mut Model,
    clock: u64,
) {
    if model.due_at().is_none_or(|at| at > clock) || !events.is_empty() {
        return;
    }
    if !same_size(terminal, laid) {
        model.relaid();
    }
    if let Some(Action::Permission { id, allow }) = model.due(clock) {
        answer_prompt(link, operator, model, id, allow);
    }
}

/// whether the terminal is still the size of the frame last flushed to it
fn same_size<B: Backend>(terminal: &Terminal<B>, laid: Option<Rect>) -> bool {
    match (terminal.size(), laid) {
        (Ok(size), Some(laid)) => size.width == laid.width && size.height == laid.height,
        _ => false,
    }
}

async fn next(fleet: &mut Option<mpsc::UnboundedReceiver<Vec<u8>>>) -> Option<Vec<u8>> {
    match fleet {
        Some(fleet) => fleet.recv().await,
        None => std::future::pending().await,
    }
}

/// how the app ended: what was not delivered, each with why (refused, held, queued or of unknown outcome), and the error that ended
/// it, if one did
#[derive(Debug, Clone, PartialEq)]
pub struct Ended {
    pub undone: Vec<String>,
    pub error: Option<String>,
}

fn ended(link: &mut Link, model: &Model, error: Option<String>) -> Ended {
    let mut undone = std::mem::take(&mut link.undone);
    undone.extend(
        link.outbox
            .iter()
            .map(|out| format!("outcome unknown: {}", out.what.text())),
    );
    undone.extend(model.dock.iter().filter_map(|ask| {
        let why = match ask.state {
            Pending::Held { .. } => "held by a judge",
            Pending::Queued => "queued for the bridge",
            _ => return None,
        };
        let answer = ask.answer.as_deref().unwrap_or_default();
        Some(format!("your answer to {} is {why}: {answer}", ask.from))
    }));
    Ended { undone, error }
}

/// runs until the human quits or `events` ends, on `bound`, a connection bound as the human at a terminal, and on `connect` once
/// that is lost; `operator`, the operator connection of the orchestrator this run started, is never made again once it closes. Once
/// `signalled` holds a signal it draws nothing more, as the terminal may be gone
#[allow(clippy::too_many_arguments)]
pub async fn run<B: Backend>(
    terminal: &mut Terminal<B>,
    events: &mut mpsc::UnboundedReceiver<Input>,
    bound: (Client, Human),
    operator: Option<Operator>,
    connect: Connect,
    model: &mut Model,
    pace: Pace,
    signalled: &AtomicUsize,
) -> Ended {
    let (tx, mut done) = mpsc::unbounded_channel();
    let mut link = Link::new(tx, pace);
    model.link = Some("loading the fleet".into());
    let mut fleet = Some(link.up(bound.0, bound.1, model));
    let (mut operator, mut prompts) = match operator {
        Some((client, notes)) => (Some(Rc::new(client)), Some(notes)),
        None => (None, None),
    };
    let mut reconcile_at = Instant::now() + link.pace.reconcile;
    let mut quit_at: Option<Instant> = None;
    // the clock that times a review, monotonic and in ms: an input counts from when the reader read it, a frame from when it was flushed
    let started = std::time::Instant::now();
    let stamp = |at: std::time::Instant| {
        u64::try_from(at.saturating_duration_since(started).as_millis()).unwrap_or(u64::MAX)
    };
    let at_ms = |ms: u64| {
        started
            .checked_add(Duration::from_millis(ms))
            .map(Instant::from_std)
    };
    // the area of the frame last flushed, which an answer needs the terminal still to have
    let mut laid: Option<Rect> = None;
    // a quit draws once more, to say what it waits for, and then no more
    let mut farewell = false;
    loop {
        // approvals ended for the whole tree: closing the operator connection withdraws every prompt, and its hooks abstain at once
        if prompts.is_some() && matches!(model.approvals, Approvals::Off(_)) {
            if let Some(client) = operator.take() {
                client.close();
            }
            prompts = None;
            model.operator_lost();
        }
        tell(&mut link, model);
        let draws = quit_at.is_none() || std::mem::take(&mut farewell);
        if draws && signalled.load(Ordering::SeqCst) == 0 {
            model.clock = stamp(std::time::Instant::now());
            match terminal.draw(|frame| render::draw(frame, model)) {
                Ok(frame) => {
                    let resized = laid.is_some_and(|was| {
                        was.width != frame.area.width || was.height != frame.area.height
                    });
                    laid = Some(frame.area);
                    // a frame of another size starts the reading, the selection's delay and a pending answer over, whatever drew it
                    if resized {
                        model.relaid();
                        continue;
                    }
                    model.drawn(stamp(std::time::Instant::now()));
                }
                Err(error) => return ended(&mut link, model, Some(error.to_string())),
            }
        }
        if quit_at.is_some_and(|at| link.outbox.is_empty() || Instant::now() >= at) {
            return ended(&mut link, model, None);
        }
        // a pending start is given up the moment its grant runs out
        let start_at = model.starting.as_ref().and_then(|s| s.ends).map(|ends| {
            Instant::now() + Duration::from_millis(u64::try_from(ends - now_ms()).unwrap_or(0))
        });
        // an answer due, and a redraw when a chord starts to count, so that the hint says so
        let clock = stamp(std::time::Instant::now());
        let review = [model.due_at(), model.live_at(false), model.live_at(true)]
            .into_iter()
            .flatten()
            .filter(|at| *at > clock || model.due_at() == Some(*at))
            .filter_map(at_ms);
        let wake = [link.retry_at, quit_at, start_at]
            .into_iter()
            .flatten()
            .chain(review)
            .fold(reconcile_at, Instant::min);
        tokio::select! {
            line = next(&mut prompts) => {
                let Some(line) = line else {
                    prompts = None;
                    model.operator_lost();
                    continue;
                };
                let Ok(message) = serde_json::from_slice::<Value>(&line) else { continue };
                let params = &message["params"];
                match message["method"].as_str() {
                    Some("started") => {
                        let due = model.started(params);
                        if due.mail {
                            link.sweep();
                        }
                        if due.snapshot {
                            link.snapshot();
                        }
                    }
                    Some("prompt") => model.prompt(&params["prompt"]),
                    Some("member_end") => model.member_end(params),
                    Some("prompt_withheld") => model.withheld(params),
                    Some("prompt_end") => model.prompt_end(
                        params["id"].as_str().unwrap_or_default(),
                        params["reason"].as_str().unwrap_or_default(),
                    ),
                    _ => {}
                }
            }
            line = next(&mut fleet) => {
                let Some(line) = line else {
                    fleet = None;
                    link.down(model);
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
                    Some((Event::Key(key), at)) => {
                        // a release changes nothing
                        let action = key_of(key).and_then(|key| model.key(key, stamp(at)));
                        // a chord counts only against the layout the terminal shows: a resize not read yet starts the reading over
                        if model.decision.is_some() && !same_size(terminal, laid) {
                            model.relaid();
                        }
                        action
                    }
                    // every input event calls off an answer not sent yet and is what a chord must stand apart from
                    Some((event, at)) => {
                        model.hear(stamp(at));
                        match event {
                            Event::Paste(text) => model.paste(&text),
                            // a resize reads a reviewed prompt again from its top, which restarts the chords' delay
                            Event::Resize(..) => model.read = None,
                            Event::FocusLost => model.unfocused(),
                            _ => {}
                        }
                        None
                    }
                };
                match action {
                    Some(Action::Quit) => {
                        quit_at = Some(Instant::now() + link.pace.quit);
                        link.quitting = true;
                        if prompts.is_some() {
                            model.approvals_off("swarm meta is quitting".into());
                            tell(&mut link, model);
                        }
                        if !link.outbox.is_empty() {
                            model.note(format!("quitting once {} sends are answered", link.outbox.len()));
                            farewell = true;
                        }
                    }
                    Some(Action::Picked) => link.mail(),
                    Some(Action::Send { to, to_id, text }) => {
                        // a request: the relay frames it as a question to answer with relay_reply, not as information
                        let params = json!({"to": to, "body": text, "kind": "request"});
                        link.push(What::Message(text), to_id, params);
                    }
                    Some(Action::Reply { ask, to, text }) => {
                        let params = json!({"to": to, "body": text, "kind": "reply", "reply_to": ask.id, "thread": ask.thread});
                        let to_id = ask.from_id.clone();
                        link.push(What::Answer(ask, text), to_id, params);
                    }
                    // an answer is sent only by `due`, when its quiet window passed
                    Some(Action::Permission { .. }) | None => {}
                }
            }
            Some((epoch, answer)) = done.recv() => {
                if epoch != link.epoch && !matches!(answer, Done::Sent(..) | Done::Connected(_) | Done::Answered(..)) {
                    continue;
                }
                match answer {
                    Done::Connected(Ok((client, human))) => {
                        link.connecting = false;
                        model.link = Some("reconnected: loading the fleet".into());
                        fleet = Some(link.up(client, human, model));
                    }
                    Done::Connected(Err(refused)) if refused.fatal => {
                        return ended(&mut link, model, Some(refused.message));
                    }
                    Done::Connected(Err(refused)) => {
                        link.connecting = false;
                        model.link = Some(format!("the relay broker is unreachable ({}): reconnecting", refused.message));
                        link.later();
                    }
                    Done::Snapshot(answer) => {
                        link.snaps = link.snaps.saturating_sub(1);
                        match answer {
                            Ok(_) if link.stale => {
                                if link.snaps == 0 {
                                    link.stale = false;
                                    link.snapshot();
                                }
                            }
                            Ok(snapshot) => {
                                if model.snapshot(&snapshot).mail {
                                    link.mail();
                                }
                                if !link.ready {
                                    link.ready(model);
                                }
                            }
                            Err(error) if !transport(&error) => model.note(error.message().to_owned()),
                            Err(_) => {}
                        }
                    }
                    Done::Resolved(Ok(found)) => {
                        if model.want.is_some() && model.orch.is_none() && model.resolved(found.as_ref(), "").mail {
                            link.sweep();
                        }
                    }
                    Done::Resolved(Err(error)) => {
                        if !transport(&error) && model.want.is_some() {
                            model.resolved(None, "");
                        }
                    }
                    Done::Mail(Ok(page)) => {
                        link.reading = false;
                        link.read_noted = false;
                        let messages = page["messages"].as_array().cloned().unwrap_or_default();
                        if !page["next"].is_null() {
                            link.after = page["next"].clone();
                        }
                        if let Some(seen) = &mut link.sweep {
                            seen.extend(messages.iter().filter_map(|m| m["id"].as_str().map(str::to_owned)));
                        }
                        link.acks.extend(model.mail(&messages));
                        link.acks();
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
                        if !transport(&error) && !std::mem::replace(&mut link.read_noted, true) {
                            model.note(format!("reading your inbox failed, retrying: {}", error.message()));
                        }
                        link.later();
                    }
                    Done::Acked(batch) => {
                        // best effort: a failed batch is dropped, and the next sweep acknowledges what is still unread
                        link.acking = false;
                        for seq in batch {
                            link.acks.remove(&seq);
                        }
                        link.acks();
                    }
                    Done::Answered(id, Err(error)) if !transport(&error) => model.prompt_refused(&id),
                    Done::Answered(..) => {}
                    Done::Sent(attempt, answer) => {
                        let Some(at) = link.outbox.iter().position(|out| out.attempt == attempt) else { continue };
                        match answer {
                            Err(error) if transport(&error) => link.outbox[at].flying = false,
                            answer => {
                                let out = link.outbox.remove(at);
                                let to = out.params["to"].as_str().unwrap_or_default();
                                link.report(model, out.what, to, answer);
                            }
                        }
                    }
                }
            }
            _ = tokio::time::sleep_until(wake) => {
                model.expire(now_ms());
                let clock = stamp(std::time::Instant::now());
                let answering = operator.as_ref().filter(|_| prompts.is_some());
                answer_due(terminal, laid, events, &link, answering, model, clock);
                let now = Instant::now();
                if now >= reconcile_at {
                    reconcile_at = now + link.pace.reconcile;
                    model.expire(now_ms());
                    link.snapshot();
                    if model.orch.is_some() {
                        link.sweep();
                    }
                }
                if link.retry_at.is_some_and(|at| now >= at) {
                    link.retry_at = None;
                    if link.client.is_none() {
                        link.connect(&connect);
                    } else if std::mem::take(&mut link.read_failed) {
                        link.mail();
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pressed(code: KeyCode, modifiers: KeyModifiers) -> Option<Key> {
        key_of(KeyEvent::new(code, modifiers))
    }

    #[test]
    fn only_a_press_of_t_or_x_with_exactly_control_is_a_chord_and_a_key_with_alt_meta_or_super_never_types()
     {
        use crossterm::event::KeyEventState;
        let none = KeyModifiers::NONE;
        let ctrl = KeyModifiers::CONTROL;
        assert_eq!(pressed(KeyCode::Char('t'), ctrl), Some(Key::Allow));
        assert_eq!(pressed(KeyCode::Char('x'), ctrl), Some(Key::Deny));
        assert_eq!(pressed(KeyCode::Char('a'), none), Some(Key::Char('a')));
        assert_eq!(pressed(KeyCode::Esc, none), Some(Key::Esc));
        for code in [
            KeyCode::Left,
            KeyCode::Right,
            KeyCode::Delete,
            KeyCode::Home,
            KeyCode::End,
            KeyCode::F(5),
        ] {
            assert_eq!(pressed(code, none), Some(Key::Other), "{code:?}");
        }
        // the pager keys of less and vim, and every chord with another modifier or a lock state
        for (code, modifiers) in [
            (KeyCode::Char('y'), ctrl),
            (KeyCode::Char('n'), ctrl),
            (KeyCode::Char('u'), ctrl),
            (KeyCode::Char('T'), ctrl),
            (KeyCode::Char('X'), ctrl),
            (KeyCode::Char('T'), ctrl | KeyModifiers::SHIFT),
            (KeyCode::Char('t'), ctrl | KeyModifiers::SHIFT),
            (KeyCode::Char('t'), ctrl | KeyModifiers::HYPER),
            (KeyCode::Char('x'), ctrl | KeyModifiers::HYPER),
        ] {
            assert_eq!(
                pressed(code, modifiers),
                Some(Key::Other),
                "{modifiers:?} {code:?}"
            );
        }
        for merged in [KeyModifiers::ALT, KeyModifiers::SUPER, KeyModifiers::META] {
            assert_eq!(
                pressed(KeyCode::Char('t'), ctrl | merged),
                Some(Key::Modified),
                "{merged:?}"
            );
        }
        let mut locked = KeyEvent::new(KeyCode::Char('t'), ctrl);
        locked.state = KeyEventState::CAPS_LOCK;
        assert_eq!(key_of(locked), Some(Key::Other));
        for merged in [KeyModifiers::ALT, KeyModifiers::META, KeyModifiers::SUPER] {
            for code in [
                KeyCode::Char('a'),
                KeyCode::Enter,
                KeyCode::Up,
                KeyCode::Char('t'),
            ] {
                assert_eq!(
                    pressed(code, merged),
                    Some(Key::Modified),
                    "{merged:?} {code:?}"
                );
            }
        }
        for code in [KeyCode::Char('t'), KeyCode::Char('x'), KeyCode::Char('a')] {
            let mut repeat = KeyEvent::new(code, ctrl);
            repeat.kind = KeyEventKind::Repeat;
            assert_eq!(key_of(repeat), Some(Key::Other), "{code:?}");
            repeat.kind = KeyEventKind::Release;
            assert_eq!(key_of(repeat), None, "{code:?}");
        }
    }

    /// Alt-Up in the picker is no Esc there, so it does not quit
    #[test]
    fn a_key_with_alt_in_the_picker_does_not_quit() {
        let mut model = Model::new("local/".into(), "ep_me".into(), None);
        let key = pressed(KeyCode::Up, KeyModifiers::ALT).unwrap();
        assert_eq!(model.key(key, 0), None);
        assert_eq!(model.key(Key::Esc, 1), Some(Action::Quit));
    }

    /// the timer branch finds the answer due while an input read inside its quiet window still waits in the channel: it sends nothing,
    /// and the input, handled next, calls the answer off; with nothing queued the answer is due and sent
    #[test]
    fn an_answer_due_waits_for_an_input_already_queued() {
        use crate::model::Decision;
        let terminal = Terminal::new(ratatui::backend::TestBackend::new(100, 30)).unwrap();
        let laid = Some(Rect::new(0, 0, 100, 30));
        let (tx, _done) = mpsc::unbounded_channel();
        let link = Link::new(tx, Pace::default());
        let (keys, events) = mpsc::unbounded_channel::<Input>();
        let mut model = Model::new("local/".into(), "ep_me".into(), None);
        model.decision = Some(Decision {
            id: "prm_1".into(),
            allow: true,
            at: 1_000,
        });
        let down = KeyEvent::new(KeyCode::Down, KeyModifiers::NONE);
        keys.send((Event::Key(down), std::time::Instant::now()))
            .unwrap();
        answer_due(&terminal, laid, &events, &link, None, &mut model, 1_400);
        assert!(
            model.decision.is_some(),
            "nothing is due while an input waits"
        );
        model.key(Key::Down, 1_100);
        assert_eq!(model.decision, None, "the input read at 1.1 s calls it off");

        let (_keys, events) = mpsc::unbounded_channel::<Input>();
        model.decision = Some(Decision {
            id: "prm_1".into(),
            allow: true,
            at: 2_000,
        });
        answer_due(&terminal, laid, &events, &link, None, &mut model, 2_299);
        assert!(
            model.decision.is_some(),
            "not due before its quiet window passed"
        );
        answer_due(&terminal, laid, &events, &link, None, &mut model, 2_300);
        assert_eq!(model.decision, None, "due with nothing queued");
    }

    /// Alt+Up pressed and held while keys hold after a request left: neither the press nor its repeat releases the hold
    #[test]
    fn a_held_key_with_alt_keeps_the_typing_hold() {
        let mut model = Model::new("local/".into(), "ep_me".into(), None);
        model.orch = Some(crate::model::Orch {
            id: "ep_lead".into(),
            address: "local/lead".into(),
        });
        model.lost = true;
        let mut held = KeyEvent::new(KeyCode::Up, KeyModifiers::ALT);
        for kind in [
            KeyEventKind::Press,
            KeyEventKind::Repeat,
            KeyEventKind::Repeat,
        ] {
            held.kind = kind;
            if let Some(key) = key_of(held) {
                model.key(key, 0);
            }
            assert!(model.lost, "{kind:?}");
        }
        assert_eq!(key_of(held), Some(Key::Modified));
    }

    /// the operator side of a socket pair, and the client of the other end
    async fn pair(dir: &std::path::Path, name: &str) -> (Client, tokio::net::UnixStream) {
        let path = dir.join(name);
        let _ = std::fs::remove_file(&path);
        let listener = tokio::net::UnixListener::bind(&path).unwrap();
        let client = Client::connect(&path).await.unwrap();
        let (peer, _) = listener.accept().await.unwrap();
        (client, peer)
    }

    /// what reached `peer` within `ms`
    async fn received(peer: &mut tokio::net::UnixStream, ms: u64) -> String {
        use tokio::io::AsyncReadExt;
        let mut got = vec![0u8; 4096];
        match tokio::time::timeout(Duration::from_millis(ms), peer.read(&mut got)).await {
            Ok(Ok(n)) => String::from_utf8_lossy(&got[..n]).into_owned(),
            _ => String::new(),
        }
    }

    #[test]
    fn an_answer_goes_out_only_in_the_turn_that_finds_the_human_client_open() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        tokio::task::LocalSet::new().block_on(&runtime, async {
            let dir = std::env::temp_dir().join(format!("meta-send-{}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            let (human, human_peer) = pair(&dir, "h").await;
            let (operator, mut operator_peer) = pair(&dir, "o").await;
            let operator = Rc::new(operator);
            let (tx, _done) = mpsc::unbounded_channel();
            let mut link = Link::new(tx, Pace::default());
            link.client = Some(Rc::new(human));
            link.ready = true;
            let mut model = Model::new("local/".into(), "ep_me".into(), None);
            model.prompt(&json!({"id": "prm_1", "endpoint": {"id": "ep_lead", "address": "local/lead"}, "tool_name": "Bash", "tool_input": {}}));
            model.prompts[0].sent = Some(true);
            answer_prompt(&link, Some(&operator), &mut model, "prm_1".into(), true);
            // closing flushes only what was already written: an answer enqueued later, behind an await, would not reach the peer
            operator.close();
            let sent = received(&mut operator_peer, 2_000).await;
            assert!(
                sent.contains("\"prompt_answer\"") && sent.contains("\"prm_1\"") && sent.contains("\"allow\""),
                "{sent}"
            );
            assert_eq!(model.prompts[0].sent, Some(true));

            // the broker closed the human connection and the loop has not handled it: `ready` still says so
            drop(human_peer);
            let deadline = Instant::now() + Duration::from_secs(5);
            while link.client.as_ref().is_some_and(|c| !c.closed()) {
                assert!(Instant::now() < deadline, "the client never saw the close");
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            assert!(link.ready);
            let (operator, mut operator_peer) = pair(&dir, "o2").await;
            let operator = Rc::new(operator);
            answer_prompt(&link, Some(&operator), &mut model, "prm_1".into(), false);
            assert_eq!(received(&mut operator_peer, 300).await, "", "nothing reached the operator connection");
            assert_eq!(model.prompts[0].sent, None, "the model hears it was not sent");
            let noted = format!("{:?}", model.timeline.back());
            assert!(noted.contains("was not sent: the connection to the relay broker closed"), "{noted}");

            model.prompts[0].sent = Some(false);
            answer_prompt(&link, None, &mut model, "prm_1".into(), false);
            assert_eq!(model.prompts[0].sent, None, "no operator connection, nothing sent");
            let _ = std::fs::remove_dir_all(&dir);
        });
    }

    #[test]
    fn an_answer_needs_the_human_client_open_whatever_the_loop_handled_first() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        tokio::task::LocalSet::new().block_on(&runtime, async {
            let dir = std::env::temp_dir().join(format!("meta-gate-{}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            let path = dir.join("s");
            let _ = std::fs::remove_file(&path);
            let listener = tokio::net::UnixListener::bind(&path).unwrap();
            let client = Client::connect(&path).await.unwrap();
            let (peer, _) = listener.accept().await.unwrap();
            let (tx, _done) = mpsc::unbounded_channel();
            let mut link = Link::new(tx, Pace::default());
            link.client = Some(Rc::new(client));
            assert!(!link.human_ready(), "not ready before its first snapshot");
            link.ready = true;
            assert!(link.human_ready());
            // the broker closes it; the loop has not handled that yet, so `ready` still says so
            drop(peer);
            let deadline = Instant::now() + Duration::from_secs(5);
            while link.client.as_ref().is_some_and(|c| !c.closed()) {
                assert!(Instant::now() < deadline, "the client never saw the close");
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            assert!(link.ready);
            assert!(!link.human_ready(), "a closed client stops an answer");
            let _ = std::fs::remove_dir_all(&dir);
        });
    }
}
