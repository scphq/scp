//! The view model: the broker's snapshot, its `fleet` events and the human's mail folded into what the screen shows, and keys
//! turned into actions. No I/O and no terminal types, so another front end can drive it.

use scp_mcp::render::strip_control;
use serde_json::Value;
use std::collections::{HashMap, HashSet, VecDeque};

/// the most timeline entries kept, the oldest dropped first; pending requests live in the dock and are never dropped
const HISTORY: usize = 1000;
/// the most chips one thread keeps; `count` still counts the dropped ones
const CHIPS: usize = 100;
/// how many message ids each dedup remembers
const RECENT: usize = 1024;

#[derive(Debug, Clone, PartialEq)]
pub struct Agent {
    pub id: String,
    pub address: String,
    pub harness: Option<String>,
    /// the parent's address
    pub parent: Option<String>,
    pub presence: String,
    pub state: Option<String>,
    pub note: Option<String>,
    /// an agent, not the human or the relay's own endpoint
    pub agent: bool,
}

/// the orchestrator: its endpoint id, which a rename keeps, and its address as of the latest snapshot
#[derive(Debug, Clone, PartialEq)]
pub struct Orch {
    pub id: String,
    pub address: String,
}

/// a chip's direction: from the orchestrator to the other agent, or to the orchestrator
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Dir {
    Out,
    In,
}

/// one message between the orchestrator and another agent; the broker never shows the human its body
#[derive(Debug, Clone, PartialEq)]
pub struct Chip {
    pub dir: Dir,
    pub other: String,
    pub kind: String,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Entry {
    /// what the human sent the orchestrator
    You(String),
    /// a message to the human, whole
    Said {
        from: String,
        text: String,
    },
    /// a request to the human, whole; the dock holds it until it is answered
    Asked {
        from: String,
        text: String,
    },
    /// the chips of one thread; `count` includes chips dropped past `CHIPS`
    Thread {
        id: String,
        chips: Vec<Chip>,
        count: usize,
        open: bool,
    },
    Answered {
        to: String,
        question: String,
        answer: String,
    },
    Note(String),
}

/// a timeline entry; `key` names it while entries before it move or go
#[derive(Debug, Clone, PartialEq)]
pub struct Item {
    pub key: u64,
    pub entry: Entry,
}

/// where the human's answer to a request is
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pending {
    Waiting,
    Sending,
    /// the judge held the answer: the human reviews it with `swarm holds`
    Held,
    /// the bridge queued the answer until it links again
    Queued,
}

/// a request to the human, waiting for its answer
#[derive(Debug, Clone, PartialEq)]
pub struct Ask {
    pub id: String,
    pub thread: String,
    pub from: String,
    /// the endpoint that asked: by the time the answer goes, `from` may name another one
    pub from_id: String,
    pub text: String,
    /// unix milliseconds
    pub expires: Option<i64>,
    pub state: Pending,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Focus {
    #[default]
    Input,
    Dock,
    Timeline,
    Fleet,
}

const FOCUS: [Focus; 4] = [Focus::Input, Focus::Dock, Focus::Timeline, Focus::Fleet];

/// a key as the front end reads it
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Key {
    Char(char),
    Enter,
    Backspace,
    Tab,
    BackTab,
    Esc,
    Up,
    Down,
    PageUp,
    PageDown,
    Quit,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Action {
    Send {
        to: String,
        text: String,
    },
    Reply {
        ask: Ask,
        text: String,
    },
    /// the orchestrator was picked: its mail is due
    Picked,
    Quit,
}

/// what the app should fetch
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Due {
    pub mail: bool,
    pub snapshot: bool,
}

/// one line of the fleet tree
#[derive(Debug, PartialEq)]
pub struct Row<'a> {
    pub agent: &'a Agent,
    pub depth: usize,
    pub kids: bool,
    pub folded: bool,
}

/// message ids seen lately, the oldest forgotten first
#[derive(Debug, Default)]
struct Recent(VecDeque<String>);

impl Recent {
    /// false when `id` was seen
    fn insert(&mut self, id: &str) -> bool {
        if self.0.iter().any(|seen| seen == id) {
            return false;
        }
        if self.0.len() == RECENT {
            self.0.pop_front();
        }
        self.0.push_back(id.to_owned());
        true
    }
}

#[derive(Debug, Default)]
pub struct Model {
    /// the human's address
    pub me: String,
    pub orch: Option<Orch>,
    /// the orchestrator asked for: as given until the broker resolves it, then as the broker renders it
    pub want: Option<String>,
    /// the broker is resolving `want`, so a snapshot without it does not fall back to the picker yet
    pub resolving: bool,
    /// `--start` launched the orchestrator: nothing is sent until it is online
    pub starting: bool,
    /// why the broker connection is down, while it is
    pub link: Option<String>,
    pub agents: Vec<Agent>,
    pub timeline: VecDeque<Item>,
    pub dock: Vec<Ask>,
    pub focus: Focus,
    /// the draft to the orchestrator
    pub input: String,
    /// drafts of answers, by request id
    pub drafts: HashMap<String, String>,
    /// the picker's selection, an endpoint id
    pub picked: Option<String>,
    /// the dock's selection, a request id
    pub dock_at: Option<String>,
    /// the fleet's selection, an endpoint id
    pub fleet_at: Option<String>,
    /// the timeline's cursor: an entry's key and a line offset in it, which the screen normalizes; none follows the newest line
    pub cursor: Option<(u64, isize)>,
    /// lines the selected request is scrolled by in the dock
    pub dock_scroll: usize,
    /// the timeline's and the dock's heights as last drawn, what PageUp and PageDown move
    pub page: usize,
    pub dock_page: usize,
    /// endpoint ids
    pub folded: HashSet<String>,
    snapshotted: bool,
    next_key: u64,
    chipped: Recent,
    read: Recent,
}

/// a text field of the broker's, without the control and bidirectional format characters an agent could use to garble a row
fn text(value: &Value) -> Option<String> {
    value.as_str().map(strip_control).filter(|s| !s.is_empty())
}

/// the handle in an address: `local/lead` is lead
pub fn name(address: &str) -> &str {
    address.rsplit('/').next().unwrap_or(address)
}

/// a message body, as the envelope carries it (`{text}`) or as a string
fn body(message: &Value) -> String {
    let body = &message["body"];
    text(&body["text"])
        .or_else(|| text(body))
        .unwrap_or_default()
}

impl Agent {
    fn from(e: &Value) -> Self {
        let status = &e["status"];
        Agent {
            id: text(&e["id"]).unwrap_or_default(),
            address: text(&e["address"]).unwrap_or_default(),
            harness: text(&e["harness"]),
            parent: text(&e["parent"]),
            presence: text(&e["presence"]).unwrap_or_else(|| "offline".into()),
            state: text(&status["state"]),
            note: text(&status["note"]),
            agent: e["kind"] == "agent",
        }
    }
}

impl Model {
    pub fn new(me: String, want: Option<String>) -> Self {
        Model {
            me,
            want,
            page: 1,
            dock_page: 1,
            ..Model::default()
        }
    }

    pub fn pickable(&self) -> Vec<&Agent> {
        self.agents.iter().filter(|a| a.agent).collect()
    }

    pub fn agent(&self, address: &str) -> Option<&Agent> {
        self.agents.iter().find(|a| a.address == address)
    }

    fn by_id(&self, id: &str) -> Option<&Agent> {
        self.agents.iter().find(|a| a.id == id)
    }

    pub fn orch_address(&self) -> Option<&str> {
        self.orch.as_ref().map(|o| o.address.as_str())
    }

    pub fn selected(&self) -> Option<&Ask> {
        let id = self.dock_at.as_deref()?;
        self.dock.iter().find(|a| a.id == id)
    }

    /// what the human is typing: the answer to the selected request with the dock focused, else the message to the orchestrator
    pub fn draft(&self) -> &str {
        match self.selected().filter(|_| self.focus == Focus::Dock) {
            Some(ask) => self.drafts.get(&ask.id).map_or("", String::as_str),
            None => &self.input,
        }
    }

    fn draft_mut(&mut self) -> &mut String {
        match self.dock_at.clone().filter(|_| self.focus == Focus::Dock) {
            Some(id) => self.drafts.entry(id).or_default(),
            None => &mut self.input,
        }
    }

    /// a snapshot's endpoints replace the known agents
    pub fn snapshot(&mut self, snapshot: &Value) -> Due {
        self.agents = snapshot["endpoints"]
            .as_array()
            .map(|list| list.iter().map(Agent::from).collect())
            .unwrap_or_default();
        self.snapshotted = true;
        let address = self.orch.as_ref().and_then(|o| self.by_id(&o.id));
        if let Some(address) = address.map(|a| a.address.clone())
            && let Some(orch) = &mut self.orch
        {
            orch.address = address;
        }
        self.settle()
    }

    /// the broker's address for `want`, or none when it could not resolve it and `want` stays as given
    pub fn resolved(&mut self, address: Option<String>) -> Due {
        self.resolving = false;
        if address.is_some() {
            self.want = address;
        }
        self.settle()
    }

    /// takes `want` as the orchestrator once an agent holds it; after the first snapshot, falls back to the picker without one
    fn settle(&mut self) -> Due {
        let mut due = Due::default();
        if self.orch.is_none()
            && let Some(want) = self.want.clone()
        {
            match self.agents.iter().find(|a| a.address == want && a.agent) {
                Some(agent) => {
                    self.orch = Some(Orch {
                        id: agent.id.clone(),
                        address: agent.address.clone(),
                    });
                    self.want = None;
                    due.mail = true;
                }
                None if self.snapshotted && !self.resolving && !self.starting => {
                    self.want = None;
                    self.note(format!(
                        "{want} is no agent on the relay: pick the orchestrator"
                    ));
                }
                None => {}
            }
        }
        if self.starting
            && let Some(orch) = &self.orch
            && self
                .by_id(&orch.id)
                .is_some_and(|a| a.presence != "offline")
        {
            self.starting = false;
        }
        due
    }

    /// one `fleet` notification's params
    pub fn fleet(&mut self, event: &Value) -> Due {
        let mut due = Due::default();
        let endpoint = text(&event["endpoint"]).unwrap_or_default();
        match event["type"].as_str() {
            Some("presence") => match self.agents.iter_mut().find(|a| a.address == endpoint) {
                Some(agent) => agent.presence = text(&event["presence"]).unwrap_or_default(),
                None => due.snapshot = true,
            },
            Some("status") => match self.agents.iter_mut().find(|a| a.address == endpoint) {
                Some(agent) => {
                    agent.state = text(&event["status"]["state"]);
                    agent.note = text(&event["status"]["note"]);
                }
                None => due.snapshot = true,
            },
            Some("message") => due.mail = self.message(event) && self.orch.is_some(),
            Some("lagged") => {
                self.note(
                    "the relay dropped events here, so lines between agents may be missing".into(),
                );
                due = Due {
                    mail: self.orch.is_some(),
                    snapshot: true,
                };
            }
            _ => {}
        }
        self.settle();
        due
    }

    /// a message event: a chip when it is between the orchestrator and another agent; true when it reached the human
    fn message(&mut self, event: &Value) -> bool {
        let to: Vec<String> = event["to"]
            .as_array()
            .map(|list| list.iter().filter_map(text).collect())
            .unwrap_or_default();
        let mine = to.contains(&self.me);
        let Some(orch) = self.orch_address().map(str::to_owned) else {
            return mine;
        };
        let from = text(&event["from"]).unwrap_or_default();
        let (dir, others): (Dir, Vec<String>) = if from == orch {
            let others = to.into_iter().filter(|t| *t != self.me && *t != orch);
            (Dir::Out, others.collect())
        } else if from != self.me && to.contains(&orch) {
            (Dir::In, vec![from])
        } else {
            return mine;
        };
        // a bridge reports a fan-out once per local recipient, under one id
        let id = text(&event["id"]).unwrap_or_default();
        if others.is_empty() || !self.chipped.insert(&id) {
            return mine;
        }
        let thread = text(&event["thread"]).unwrap_or_default();
        let kind = text(&event["kind"]).unwrap_or_else(|| "message".into());
        for other in others {
            let chip = Chip {
                dir,
                other,
                kind: kind.clone(),
            };
            self.chip(&thread, chip);
        }
        mine
    }

    fn push(&mut self, entry: Entry) {
        self.timeline.push_back(Item {
            key: self.next_key,
            entry,
        });
        self.next_key += 1;
        if self.timeline.len() > HISTORY {
            self.timeline.pop_front();
        }
    }

    /// files a chip under its thread, which moves to the end of the timeline with its key
    fn chip(&mut self, thread: &str, chip: Chip) {
        let at = self
            .timeline
            .iter()
            .position(|i| matches!(&i.entry, Entry::Thread { id, .. } if id == thread));
        let Some(mut item) = at.and_then(|at| self.timeline.remove(at)) else {
            return self.push(Entry::Thread {
                id: thread.to_owned(),
                chips: vec![chip],
                count: 1,
                open: false,
            });
        };
        if let Entry::Thread { chips, count, .. } = &mut item.entry {
            if chips.len() == CHIPS {
                chips.remove(0);
            }
            chips.push(chip);
            *count += 1;
        }
        self.timeline.push_back(item);
    }

    /// the human's unread messages from `inbox`: requests join the timeline whole and pin to the dock until answered, every other
    /// message joins the timeline. Returns the seqs of the ones now shown, to acknowledge
    pub fn mail(&mut self, messages: &[Value]) -> Vec<Value> {
        let mut shown = Vec::new();
        for message in messages {
            let id = text(&message["id"]).unwrap_or_default();
            let from = text(&message["from"]["address"]).unwrap_or_default();
            let words = body(message);
            if message["kind"] == "request" {
                if self.dock.iter().any(|a| a.id == id) || !self.read.insert(&id) {
                    continue;
                }
                self.push(Entry::Asked {
                    from: from.clone(),
                    text: words.clone(),
                });
                self.dock.push(Ask {
                    id: id.clone(),
                    thread: text(&message["thread"]).unwrap_or_default(),
                    from,
                    from_id: text(&message["from"]["endpoint"]).unwrap_or_default(),
                    text: words,
                    expires: message["expires_at"]
                        .as_str()
                        .and_then(scp_core::protocol::parse_timestamp),
                    state: Pending::Waiting,
                });
                self.dock_at.get_or_insert(id);
            } else {
                if self.read.insert(&id) {
                    self.push(Entry::Said { from, text: words });
                }
                shown.push(message["seq"].clone());
            }
        }
        shown
    }

    /// the human's message reached the orchestrator
    pub fn sent(&mut self, text: String) {
        self.push(Entry::You(text));
    }

    /// the human's answer to request `id` was delivered
    pub fn answered(&mut self, id: &str, answer: String) {
        let Some(ask) = self.dock.iter().find(|a| a.id == id).cloned() else {
            return;
        };
        self.drop_ask(id);
        self.push(Entry::Answered {
            to: ask.from,
            question: ask.text,
            answer,
        });
    }

    pub fn pending(&mut self, id: &str, state: Pending) {
        if let Some(ask) = self.dock.iter_mut().find(|a| a.id == id) {
            ask.state = state;
        }
    }

    /// the answer to `id` was refused: the request waits again, the answer back in its draft
    pub fn unanswered(&mut self, id: &str, answer: String, why: &str) {
        let Some(ask) = self.dock.iter_mut().find(|a| a.id == id) else {
            return;
        };
        ask.state = Pending::Waiting;
        let from = ask.from.clone();
        self.drafts.entry(id.to_owned()).or_insert(answer);
        self.note(format!("your answer to {from} was not sent: {why}"));
    }

    /// the reconcile pass: a request no longer unread and not being answered here was answered or acknowledged elsewhere
    pub fn unread(&mut self, ids: &HashSet<String>) {
        let gone: Vec<String> = self
            .dock
            .iter()
            .filter(|a| a.state != Pending::Sending && !ids.contains(&a.id))
            .map(|a| a.id.clone())
            .collect();
        for id in gone {
            self.drop_ask(&id);
        }
    }

    pub fn expire(&mut self, now: i64) {
        let gone: Vec<String> = self
            .dock
            .iter()
            .filter(|a| a.expires.is_some_and(|at| at <= now))
            .map(|a| a.id.clone())
            .collect();
        for id in gone {
            self.drop_ask(&id);
        }
    }

    /// takes `id` off the dock, its selection to the next request; an unsent draft for it becomes a note
    fn drop_ask(&mut self, id: &str) {
        let Some(at) = self.dock.iter().position(|a| a.id == id) else {
            return;
        };
        let ask = self.dock.remove(at);
        if let Some(draft) = self.drafts.remove(id).filter(|d| !d.trim().is_empty()) {
            self.note(format!(
                "{} no longer waits for an answer; your unsent draft: {draft}",
                ask.from
            ));
        }
        if self.dock_at.as_deref() == Some(id) {
            self.dock_at = self
                .dock
                .get(at.min(self.dock.len().saturating_sub(1)))
                .map(|a| a.id.clone());
            self.dock_scroll = 0;
        }
        if self.dock.is_empty() && self.focus == Focus::Dock {
            self.focus = Focus::Input;
        }
    }

    pub fn note(&mut self, line: String) {
        self.push(Entry::Note(line));
    }

    /// whether the address that asked now names another endpoint, or the endpoint that asked goes by another address
    fn asker_moved(&self, ask: &Ask) -> bool {
        !ask.from_id.is_empty()
            && self.agents.iter().any(|a| {
                (a.address == ask.from && a.id != ask.from_id)
                    || (a.id == ask.from_id && a.address != ask.from)
            })
    }

    /// the orchestrator's subtree, folder style: folded agents hide their children
    pub fn fleet_rows(&self) -> Vec<Row<'_>> {
        let mut rows = Vec::new();
        let mut seen = HashSet::new();
        if let Some(root) = self.orch.as_ref().and_then(|o| self.by_id(&o.id)) {
            self.walk(root, 0, &mut seen, &mut rows);
        }
        rows
    }

    fn walk<'a>(
        &'a self,
        agent: &'a Agent,
        depth: usize,
        seen: &mut HashSet<&'a str>,
        rows: &mut Vec<Row<'a>>,
    ) {
        if !seen.insert(&agent.id) {
            return;
        }
        let kids: Vec<&Agent> = self
            .agents
            .iter()
            .filter(|a| a.parent.as_deref() == Some(&agent.address) && a.id != agent.id)
            .collect();
        let folded = self.folded.contains(&agent.id);
        rows.push(Row {
            agent,
            depth,
            kids: !kids.is_empty(),
            folded,
        });
        if !folded {
            for kid in kids {
                self.walk(kid, depth + 1, seen, rows);
            }
        }
    }

    /// pasted text: one line of the draft, its newlines as spaces
    pub fn paste(&mut self, text: &str) {
        if self.orch.is_none() {
            return;
        }
        if !matches!(self.focus, Focus::Input | Focus::Dock) {
            self.focus(Focus::Input);
        }
        let line: String = strip_control(text)
            .chars()
            .map(|c| if c.is_whitespace() { ' ' } else { c })
            .collect();
        self.draft_mut().push_str(&line);
    }

    pub fn key(&mut self, key: Key) -> Option<Action> {
        if key == Key::Quit {
            return Some(Action::Quit);
        }
        if self.orch.is_none() {
            return self.pick(key);
        }
        match key {
            Key::Tab => self.turn(1),
            Key::BackTab => self.turn(FOCUS.len() - 1),
            Key::Esc => self.focus(Focus::Input),
            Key::Up => self.step(-1, false),
            Key::Down => self.step(1, false),
            Key::PageUp => self.step(-1, true),
            Key::PageDown => self.step(1, true),
            Key::Enter => return self.enter(),
            Key::Backspace => {
                self.draft_mut().pop();
            }
            Key::Char(c) => {
                if !matches!(self.focus, Focus::Input | Focus::Dock) {
                    self.focus(Focus::Input);
                }
                self.draft_mut().push(c);
            }
            Key::Quit => {}
        }
        None
    }

    fn pick(&mut self, key: Key) -> Option<Action> {
        let ids: Vec<String> = self.pickable().iter().map(|a| a.id.clone()).collect();
        let at = self
            .picked
            .as_ref()
            .and_then(|p| ids.iter().position(|id| id == p))
            .unwrap_or(0);
        match key {
            Key::Up => self.picked = ids.get(at.saturating_sub(1)).cloned(),
            Key::Down => self.picked = ids.get((at + 1).min(ids.len().saturating_sub(1))).cloned(),
            Key::Esc => return Some(Action::Quit),
            Key::Enter => {
                let agent = self.by_id(ids.get(at)?)?;
                self.orch = Some(Orch {
                    id: agent.id.clone(),
                    address: agent.address.clone(),
                });
                return Some(Action::Picked);
            }
            _ => {}
        }
        None
    }

    /// moves the focus: the timeline starts at its newest entry and follows the newest line again once left
    fn focus(&mut self, focus: Focus) {
        if focus == Focus::Timeline && self.focus != Focus::Timeline {
            self.cursor = self.timeline.back().map(|i| (i.key, 0));
        } else if focus != Focus::Timeline {
            self.cursor = None;
        }
        self.focus = focus;
    }

    /// moves the focus `by` panes on, past an empty dock
    fn turn(&mut self, by: usize) {
        let mut at = FOCUS.iter().position(|f| *f == self.focus).unwrap_or(0);
        loop {
            at = (at + by) % FOCUS.len();
            if FOCUS[at] != Focus::Dock || !self.dock.is_empty() {
                break;
            }
        }
        self.focus(FOCUS[at]);
    }

    fn step(&mut self, by: isize, page: bool) {
        match self.focus {
            Focus::Input => {}
            Focus::Dock if page => {
                let lines = self.dock_page.max(1);
                self.dock_scroll = if by < 0 {
                    self.dock_scroll.saturating_sub(lines)
                } else {
                    self.dock_scroll + lines
                };
            }
            Focus::Dock => {
                let ids: Vec<String> = self.dock.iter().map(|a| a.id.clone()).collect();
                self.dock_at = shift(&ids, self.dock_at.as_deref(), by);
                self.dock_scroll = 0;
            }
            Focus::Timeline => {
                let lines = if page { self.page.max(1) as isize } else { 1 };
                if let Some((_, off)) = &mut self.cursor {
                    *off += by * lines;
                }
            }
            Focus::Fleet => {
                let ids: Vec<String> = self
                    .fleet_rows()
                    .iter()
                    .map(|r| r.agent.id.clone())
                    .collect();
                let by = if page {
                    by * self.page.max(1) as isize
                } else {
                    by
                };
                self.fleet_at = shift(&ids, self.fleet_at.as_deref(), by);
            }
        }
    }

    fn enter(&mut self) -> Option<Action> {
        match self.focus {
            Focus::Timeline => {
                let key = self.cursor?.0;
                let item = self.timeline.iter_mut().find(|i| i.key == key)?;
                if let Entry::Thread { open, .. } = &mut item.entry {
                    *open = !*open;
                }
                None
            }
            Focus::Fleet => {
                let rows = self.fleet_rows();
                let at = self
                    .fleet_at
                    .as_ref()
                    .and_then(|f| rows.iter().position(|r| &r.agent.id == f))
                    .unwrap_or(0);
                let id = rows.get(at)?.agent.id.clone();
                if !self.folded.remove(&id) {
                    self.folded.insert(id);
                }
                None
            }
            Focus::Dock => {
                let ask = self.selected()?.clone();
                let text = self.draft().trim().to_owned();
                if text.is_empty() || matches!(ask.state, Pending::Sending | Pending::Queued) {
                    return None;
                }
                if self.asker_moved(&ask) {
                    self.note(format!(
                        "{} now names another agent than the one that asked: your answer was not sent",
                        ask.from
                    ));
                    return None;
                }
                self.drafts.remove(&ask.id);
                self.pending(&ask.id, Pending::Sending);
                Some(Action::Reply { ask, text })
            }
            Focus::Input => {
                let text = self.input.trim().to_owned();
                if text.is_empty() || self.starting {
                    return None;
                }
                let to = self.orch_address()?.to_owned();
                self.input.clear();
                Some(Action::Send { to, text })
            }
        }
    }
}

/// the id `by` places on from `at` in `ids`, held at either end; from the first one when `at` is not in them, as the screen shows it
fn shift(ids: &[String], at: Option<&str>, by: isize) -> Option<String> {
    let at = at
        .and_then(|at| ids.iter().position(|id| id == at))
        .unwrap_or(0);
    let to = at
        .saturating_add_signed(by)
        .min(ids.len().saturating_sub(1));
    ids.get(to).cloned()
}

/// the two letter badge of a harness
pub fn badge(harness: Option<&str>) -> String {
    let Some(harness) = harness else {
        return "--".into();
    };
    let known = [
        ("claude", "cc"),
        ("codex", "cx"),
        ("opencode", "oc"),
        ("muse", "mu"),
        ("grok", "gk"),
        ("agy", "ag"),
        ("t3code", "t3"),
        ("pi", "pi"),
    ];
    let family = harness.split('-').next().unwrap_or(harness);
    if let Some((_, tag)) = known.iter().find(|(name, _)| *name == family) {
        return (*tag).into();
    }
    let tag: String = harness
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .take(2)
        .collect::<String>()
        .to_lowercase();
    if tag.is_empty() { "--".into() } else { tag }
}

/// an agent's glyph and word: its status state, else its presence
pub fn glyph(agent: &Agent) -> (&'static str, String) {
    let word = agent
        .state
        .clone()
        .unwrap_or_else(|| agent.presence.clone());
    let glyph = match word.as_str() {
        "working" | "online" => "●",
        "waiting" => "◐",
        "blocked" => "✗",
        "done" => "✓",
        "idle" => "○",
        "hibernated" => "◌",
        _ => "·",
    };
    (glyph, word)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn typed(model: &mut Model, line: &str) {
        for c in line.chars() {
            model.key(Key::Char(c));
        }
    }

    fn endpoints() -> Value {
        json!({"endpoints": [
            {"id": "ep_me", "address": "local/", "kind": "human", "presence": "online"},
            {"id": "ep_lead", "address": "local/lead", "kind": "agent", "harness": "claude-code", "presence": "online", "status": {"state": "working"}},
            {"id": "ep_impl", "address": "local/impl", "kind": "agent", "harness": "codex", "parent": "local/lead", "presence": "online"},
            {"id": "ep_sub", "address": "local/sub-1", "kind": "agent", "harness": "codex", "parent": "local/impl", "presence": "idle"},
            {"id": "ep_other", "address": "local/other", "kind": "agent", "harness": "pi", "presence": "online"},
            {"id": "ep_sys", "address": "local/relay", "kind": "system", "presence": "online"},
        ]})
    }

    fn fleet() -> Model {
        let mut model = Model::new("local/".into(), Some("local/lead".into()));
        model.snapshot(&endpoints());
        model
    }

    fn names(model: &Model) -> Vec<(String, usize)> {
        model
            .fleet_rows()
            .iter()
            .map(|r| (name(&r.agent.address).to_owned(), r.depth))
            .collect()
    }

    fn event(id: &str, from: &str, to: &[&str], thread: &str, kind: &str) -> Value {
        json!({"type": "message", "id": id, "from": from, "to": to, "thread": thread, "kind": kind})
    }

    fn request(seq: u64, id: &str, from: &str, from_id: &str, text: &str) -> Value {
        json!({"seq": seq, "id": id, "kind": "request", "thread": format!("t-{id}"), "from": {"address": from, "endpoint": from_id}, "body": {"text": text}})
    }

    fn entries(model: &Model) -> Vec<&Entry> {
        model.timeline.iter().map(|i| &i.entry).collect()
    }

    fn noted(model: &Model) -> String {
        match entries(model).last() {
            Some(Entry::Note(note)) => note.clone(),
            other => panic!("no note: {other:?}"),
        }
    }

    #[test]
    fn the_tree_is_the_orchestrators_subtree_and_folds() {
        let mut model = fleet();
        assert_eq!(
            model.orch,
            Some(Orch {
                id: "ep_lead".into(),
                address: "local/lead".into()
            })
        );
        assert_eq!(
            names(&model),
            [("lead".into(), 0), ("impl".into(), 1), ("sub-1".into(), 2)]
        );
        model.key(Key::Tab);
        model.key(Key::Tab);
        model.key(Key::Down);
        model.key(Key::Enter);
        assert_eq!(names(&model), [("lead".into(), 0), ("impl".into(), 1)]);
        assert!(model.fleet_rows()[1].folded);
        model.key(Key::Enter);
        assert_eq!(names(&model).len(), 3);
    }

    #[test]
    fn status_and_presence_events_update_the_agent_and_a_stranger_or_a_lag_asks_a_snapshot() {
        let mut model = fleet();
        let due = model.fleet(&json!({"type": "status", "endpoint": "local/impl", "status": {"state": "working", "note": "writing tests"}}));
        assert_eq!(due, Due::default());
        let impl_ = model.agent("local/impl").unwrap();
        assert_eq!(
            (impl_.state.as_deref(), impl_.note.as_deref()),
            (Some("working"), Some("writing tests"))
        );
        model.fleet(&json!({"type": "presence", "endpoint": "local/sub-1", "presence": "offline"}));
        assert_eq!(model.agent("local/sub-1").unwrap().presence, "offline");
        let due = model
            .fleet(&json!({"type": "presence", "endpoint": "local/new", "presence": "online"}));
        assert!(due.snapshot);
        let due = model.fleet(&json!({"type": "lagged"}));
        assert_eq!(
            due,
            Due {
                mail: true,
                snapshot: true
            }
        );
        assert!(noted(&model).contains("may be missing"));
    }

    #[test]
    fn only_traffic_with_the_orchestrator_makes_chips_one_per_message_and_a_thread_keeps_its_key() {
        let mut model = fleet();
        model.fleet(&event("m1", "local/lead", &["local/impl"], "t1", "message"));
        model.fleet(&event("m2", "local/impl", &["local/lead"], "t2", "request"));
        model.fleet(&event(
            "m3",
            "local/impl",
            &["local/sub-1"],
            "t3",
            "message",
        ));
        let key = model.timeline[0].key;
        model.fleet(&event("m4", "local/lead", &["local/impl"], "t1", "message"));
        model.fleet(&event(
            "m4",
            "local/lead",
            &["local/other"],
            "t1",
            "message",
        ));
        assert_eq!(model.timeline.len(), 2);
        let Entry::Thread {
            id,
            chips,
            count,
            open,
        } = &model.timeline[1].entry
        else {
            panic!("{:?}", model.timeline)
        };
        assert_eq!(
            (id.as_str(), chips.len(), *count, *open),
            ("t1", 2, 2, false)
        );
        assert_eq!(model.timeline[1].key, key);
        let Entry::Thread { chips, .. } = &model.timeline[0].entry else {
            panic!()
        };
        assert_eq!(
            chips[0],
            Chip {
                dir: Dir::In,
                other: "local/impl".into(),
                kind: "request".into()
            }
        );
        model.key(Key::Tab);
        model.key(Key::Enter);
        assert!(matches!(
            &model.timeline[1].entry,
            Entry::Thread { open: true, .. }
        ));
    }

    #[test]
    fn a_fan_out_reported_per_recipient_still_wakes_the_human() {
        let mut model = fleet();
        let due = model.fleet(&event("m1", "local/lead", &["local/impl"], "t", "request"));
        assert!(!due.mail);
        let due = model.fleet(&event("m1", "local/lead", &["local/"], "t", "request"));
        assert!(due.mail);
        assert_eq!(model.timeline.len(), 1);
    }

    #[test]
    fn mail_files_requests_whole_and_shows_every_other_message_with_its_sender() {
        let mut model = fleet();
        let due = model.fleet(&event("m1", "local/lead", &["local/"], "t", "message"));
        assert!(due.mail);
        assert!(model.timeline.is_empty());
        let mail = [
            json!({"seq": 4, "id": "m1", "kind": "message", "thread": "t", "from": {"address": "local/lead"}, "body": {"text": "plan: 3 workers"}}),
            request(
                5,
                "m2",
                "local/impl",
                "ep_impl",
                "squash?\nor keep the commits",
            ),
            json!({"seq": 6, "id": "m3", "kind": "message", "thread": "v", "from": {"address": "mini/other"}, "body": {"text": "hi \u{202e}olleh\u{2066}"}}),
        ];
        assert_eq!(model.mail(&mail), vec![json!(4), json!(6)]);
        assert_eq!(model.mail(&mail), vec![json!(4), json!(6)]);
        assert_eq!(
            entries(&model),
            [
                &Entry::Said {
                    from: "local/lead".into(),
                    text: "plan: 3 workers".into()
                },
                &Entry::Asked {
                    from: "local/impl".into(),
                    text: "squash?\nor keep the commits".into()
                },
                &Entry::Said {
                    from: "mini/other".into(),
                    text: "hi olleh".into()
                },
            ]
        );
        assert_eq!(model.dock.len(), 1);
        assert_eq!(model.dock_at.as_deref(), Some("m2"));
    }

    #[test]
    fn an_answer_is_drafted_for_its_request_and_sent_once() {
        let mut model = fleet();
        model.mail(&[
            request(1, "q1", "local/impl", "ep_impl", "squash?"),
            request(2, "q2", "local/impl", "ep_impl", "rebase?"),
        ]);
        typed(&mut model, "to lead");
        model.key(Key::Tab);
        assert_eq!(model.focus, Focus::Dock);
        assert_eq!(model.draft(), "");
        typed(&mut model, "squash");
        model.key(Key::Down);
        typed(&mut model, "no");
        model.key(Key::Up);
        assert_eq!(model.draft(), "squash");
        let Some(Action::Reply { ask, text }) = model.key(Key::Enter) else {
            panic!("no reply")
        };
        assert_eq!((ask.id.as_str(), text.as_str()), ("q1", "squash"));
        assert_eq!(model.dock[0].state, Pending::Sending);
        typed(&mut model, "again");
        assert_eq!(model.key(Key::Enter), None);
        model.answered("q1", text);
        assert_eq!(model.dock.len(), 1);
        assert_eq!(model.draft(), "no");
        assert!(matches!(
            entries(&model).last(),
            Some(Entry::Answered { .. })
        ));
        model.unread(&HashSet::new());
        assert!(model.dock.is_empty());
        assert_eq!(model.focus, Focus::Input);
        assert_eq!(model.draft(), "to lead");
        assert!(noted(&model).ends_with("your unsent draft: no"));
    }

    #[test]
    fn a_held_or_refused_answer_waits_and_a_reconcile_spares_the_one_in_flight() {
        let mut model = fleet();
        model.mail(&[
            request(1, "q1", "local/impl", "ep_impl", "a?"),
            request(2, "q2", "local/impl", "ep_impl", "b?"),
        ]);
        model.pending("q1", Pending::Sending);
        model.pending("q2", Pending::Held);
        model.unread(&HashSet::from(["q2".to_owned()]));
        assert_eq!(model.dock.len(), 2);
        model.unanswered("q1", "yes".into(), "judge_refused");
        assert_eq!(model.dock[0].state, Pending::Waiting);
        assert_eq!(model.drafts["q1"], "yes");
        model.dock[1].expires = Some(1_000);
        model.expire(999);
        assert_eq!(model.dock.len(), 2);
        model.expire(1_000);
        assert_eq!(model.dock.len(), 1);
    }

    #[test]
    fn the_orchestrator_is_its_endpoint_through_a_rename_and_a_reused_handle_is_someone_else() {
        let mut model = fleet();
        model.mail(&[request(1, "q1", "local/lead", "ep_lead", "ship?")]);
        let mut renamed = endpoints();
        renamed["endpoints"][1]["address"] = json!("local/boss");
        renamed["endpoints"][2]["parent"] = json!("local/boss");
        renamed["endpoints"].as_array_mut().unwrap().push(
            json!({"id": "ep_new", "address": "local/lead", "kind": "agent", "presence": "online"}),
        );
        model.snapshot(&renamed);
        assert_eq!(model.orch_address(), Some("local/boss"));
        assert_eq!(names(&model)[0], ("boss".into(), 0));
        model.fleet(&event("m1", "local/lead", &["local/impl"], "t", "message"));
        assert_eq!(model.timeline.len(), 1, "{:?}", model.timeline);
        model.fleet(&event("m2", "local/boss", &["local/impl"], "t", "message"));
        assert_eq!(model.timeline.len(), 2);
        model.key(Key::Tab);
        typed(&mut model, "yes");
        assert_eq!(model.key(Key::Enter), None);
        assert_eq!(model.dock[0].state, Pending::Waiting);
        assert!(noted(&model).contains("local/lead now names another agent"));
        model.key(Key::Esc);
        typed(&mut model, "hi");
        assert_eq!(
            model.key(Key::Enter),
            Some(Action::Send {
                to: "local/boss".into(),
                text: "hi".into()
            })
        );
    }

    #[test]
    fn a_target_resolves_to_an_agent_or_falls_back_to_the_picker() {
        let mut model = Model::new("local/".into(), Some("me/lead".into()));
        model.resolving = true;
        model.snapshot(&endpoints());
        assert!(model.orch.is_none() && model.want.is_some());
        let due = model.resolved(Some("local/lead".into()));
        assert!(due.mail);
        assert_eq!(model.orch_address(), Some("local/lead"));

        for given in ["local/", "local/relay", "local/ghost"] {
            let mut model = Model::new("local/".into(), Some(given.into()));
            model.snapshot(&endpoints());
            assert!(model.orch.is_none() && model.want.is_none(), "{given}");
            assert!(noted(&model).starts_with(given));
        }
    }

    #[test]
    fn a_started_orchestrator_takes_messages_once_it_is_online() {
        let mut model = Model::new("local/".into(), Some("local/fresh".into()));
        model.starting = true;
        model.snapshot(&endpoints());
        assert!(model.orch.is_none() && model.want.is_some());
        let mut joined = endpoints();
        joined["endpoints"]
            .as_array_mut()
            .unwrap()
            .push(json!({"id": "ep_fresh", "address": "local/fresh", "kind": "agent", "presence": "offline"}));
        model.snapshot(&joined);
        assert_eq!(model.orch_address(), Some("local/fresh"));
        typed(&mut model, "go");
        assert_eq!(model.key(Key::Enter), None);
        model.fleet(&json!({"type": "presence", "endpoint": "local/fresh", "presence": "online"}));
        assert!(!model.starting);
        assert!(matches!(model.key(Key::Enter), Some(Action::Send { .. })));
    }

    #[test]
    fn a_paste_is_one_line_of_the_draft() {
        let mut model = fleet();
        model.paste("one\ntwo\r\nthree");
        assert_eq!(model.input, "one two  three");
        assert!(model.key(Key::Enter).is_some());
    }

    #[test]
    fn selections_stay_on_their_item_and_clamp() {
        let mut model = fleet();
        model.key(Key::Tab);
        model.key(Key::Tab);
        model.key(Key::Down);
        assert_eq!(model.fleet_at.as_deref(), Some("ep_impl"));
        let mut grown = endpoints();
        grown["endpoints"].as_array_mut().unwrap().insert(
            2,
            json!({"id": "ep_a", "address": "local/a", "kind": "agent", "parent": "local/lead", "presence": "online"}),
        );
        model.snapshot(&grown);
        assert_eq!(names(&model)[1], ("a".into(), 1));
        model.key(Key::Down);
        assert_eq!(model.fleet_at.as_deref(), Some("ep_sub"));

        let mut picker = Model::new("local/".into(), None);
        picker.snapshot(&endpoints());
        for _ in 0..5 {
            picker.key(Key::Down);
        }
        assert_eq!(picker.picked.as_deref(), Some("ep_other"));
        let mut fewer = endpoints();
        fewer["endpoints"].as_array_mut().unwrap().truncate(2);
        picker.snapshot(&fewer);
        picker.key(Key::Down);
        assert_eq!(picker.picked.as_deref(), Some("ep_lead"));
        assert_eq!(picker.key(Key::Enter), Some(Action::Picked));
        assert_eq!(picker.orch_address(), Some("local/lead"));
        assert_eq!(picker.key(Key::Quit), Some(Action::Quit));
    }

    #[test]
    fn history_is_capped_but_a_pending_request_is_kept() {
        let mut model = fleet();
        model.mail(&[request(1, "q1", "local/impl", "ep_impl", "keep me")]);
        for n in 0..HISTORY + 10 {
            model.note(format!("{n}"));
        }
        assert_eq!(model.timeline.len(), HISTORY);
        assert_eq!(model.dock.len(), 1);
        for n in 0..CHIPS + 5 {
            model.fleet(&event(
                &format!("c{n}"),
                "local/lead",
                &["local/impl"],
                "t",
                "message",
            ));
        }
        let Some(Entry::Thread { chips, count, .. }) = entries(&model).last().copied() else {
            panic!()
        };
        assert_eq!((chips.len(), *count), (CHIPS, CHIPS + 5));
    }

    #[test]
    fn tab_skips_an_empty_dock_and_the_timeline_follows_the_newest_line_once_left() {
        let mut model = fleet();
        model.sent("a".into());
        model.sent("b".into());
        model.key(Key::Tab);
        assert_eq!(model.focus, Focus::Timeline);
        assert_eq!(model.cursor, Some((model.timeline[1].key, 0)));
        model.key(Key::Up);
        assert_eq!(model.cursor, Some((model.timeline[1].key, -1)));
        model.key(Key::Tab);
        assert_eq!((model.focus, model.cursor), (Focus::Fleet, None));
        model.key(Key::BackTab);
        model.key(Key::BackTab);
        assert_eq!(model.focus, Focus::Input);
    }

    #[test]
    fn badges_know_the_harnesses_and_fall_back() {
        assert_eq!(badge(Some("claude-code")), "cc");
        assert_eq!(badge(Some("codex-desktop")), "cx");
        assert_eq!(badge(Some("Zed")), "ze");
        assert_eq!(badge(Some("-")), "--");
        assert_eq!(badge(None), "--");
    }
}
