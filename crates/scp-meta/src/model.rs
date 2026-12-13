//! The view model: the broker's snapshot, its `fleet` events and the human's mail folded into what the screen shows. No I/O.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use serde_json::Value;
use std::collections::HashSet;

#[derive(Debug, Clone, PartialEq)]
pub struct Agent {
    pub address: String,
    pub harness: Option<String>,
    pub parent: Option<String>,
    pub presence: String,
    pub state: Option<String>,
    pub note: Option<String>,
    pub human: bool,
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
    /// the chips of one thread
    Thread {
        id: String,
        chips: Vec<Chip>,
        open: bool,
    },
    Answered {
        to: String,
        question: String,
        answer: String,
    },
    Note(String),
}

/// a request to the human, waiting for its answer
#[derive(Debug, Clone, PartialEq)]
pub struct Ask {
    pub id: String,
    pub thread: String,
    pub from: String,
    pub text: String,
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

/// what a fleet event asks the app to fetch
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

#[derive(Debug, Default)]
pub struct Model {
    /// the human's address
    pub me: String,
    pub orch: Option<String>,
    pub agents: Vec<Agent>,
    pub timeline: Vec<Entry>,
    pub dock: Vec<Ask>,
    pub focus: Focus,
    pub input: String,
    pub picked: usize,
    pub timeline_at: usize,
    pub dock_at: usize,
    pub fleet_at: usize,
    pub folded: HashSet<String>,
    /// message ids already placed, from events and from mail
    events: HashSet<String>,
    mail: HashSet<String>,
}

fn text(value: &Value) -> Option<String> {
    value.as_str().filter(|s| !s.is_empty()).map(str::to_owned)
}

/// the handle in an address: `local/lead` is lead
pub fn name(address: &str) -> &str {
    address.rsplit('/').next().unwrap_or(address)
}

/// `lead` as the orchestrator's address: a bare handle is a local agent
pub fn address(given: &str) -> String {
    if given.contains('/') {
        given.to_owned()
    } else {
        format!("local/{given}")
    }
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
            address: text(&e["address"]).unwrap_or_default(),
            harness: text(&e["harness"]),
            parent: text(&e["parent"]),
            presence: text(&e["presence"]).unwrap_or_else(|| "offline".into()),
            state: text(&status["state"]),
            note: text(&status["note"]),
            human: e["kind"] == "human",
        }
    }
}

impl Model {
    pub fn new(me: String, orch: Option<String>) -> Self {
        Model {
            me,
            orch,
            ..Model::default()
        }
    }

    /// the agents the picker offers
    pub fn pickable(&self) -> Vec<&Agent> {
        self.agents.iter().filter(|a| !a.human).collect()
    }

    pub fn agent(&self, address: &str) -> Option<&Agent> {
        self.agents.iter().find(|a| a.address == address)
    }

    /// a snapshot's endpoints replace the known agents
    pub fn snapshot(&mut self, snapshot: &Value) {
        self.agents = snapshot["endpoints"]
            .as_array()
            .map(|list| list.iter().map(Agent::from).collect())
            .unwrap_or_default();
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
            Some("message") => due.mail = self.message(event),
            Some("lagged") => {
                due = Due {
                    mail: true,
                    snapshot: true,
                }
            }
            _ => {}
        }
        due
    }

    /// a message event: a chip when it is between the orchestrator and another agent; true when it reached the human
    fn message(&mut self, event: &Value) -> bool {
        let id = text(&event["id"]).unwrap_or_default();
        if !self.events.insert(id) {
            return false;
        }
        let from = text(&event["from"]).unwrap_or_default();
        let to: Vec<String> = event["to"]
            .as_array()
            .map(|list| list.iter().filter_map(text).collect())
            .unwrap_or_default();
        let mine = to.contains(&self.me);
        let Some(orch) = self.orch.clone() else {
            return mine;
        };
        let (dir, others) = if from == orch {
            let others = to.into_iter().filter(|t| *t != self.me && *t != orch);
            (Dir::Out, others.collect())
        } else if from != self.me && to.contains(&orch) {
            (Dir::In, vec![from])
        } else {
            return mine;
        };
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

    /// files a chip under its thread, which moves to the end of the timeline
    fn chip(&mut self, thread: &str, chip: Chip) {
        let at = self
            .timeline
            .iter()
            .position(|e| matches!(e, Entry::Thread { id, .. } if id == thread));
        let mut entry = match at {
            Some(at) => self.timeline.remove(at),
            None => Entry::Thread {
                id: thread.to_owned(),
                chips: Vec::new(),
                open: false,
            },
        };
        if let Entry::Thread { chips, .. } = &mut entry {
            chips.push(chip);
        }
        self.timeline.push(entry);
    }

    /// the human's unread messages from `inbox`: requests pin to the dock, the orchestrator's messages join the timeline. Returns the
    /// seqs of the ones now shown, to acknowledge
    pub fn mail(&mut self, messages: &[Value]) -> Vec<Value> {
        let mut shown = Vec::new();
        for message in messages {
            let id = text(&message["id"]).unwrap_or_default();
            let from = text(&message["from"]["address"]).unwrap_or_default();
            if message["kind"] == "request" {
                if self.mail.insert(id.clone()) {
                    self.dock.push(Ask {
                        id,
                        thread: text(&message["thread"]).unwrap_or_default(),
                        from,
                        text: body(message),
                    });
                }
            } else if self.orch.as_ref() == Some(&from) {
                if self.mail.insert(id) {
                    self.timeline.push(Entry::Said {
                        from,
                        text: body(message),
                    });
                }
                shown.push(message["seq"].clone());
            }
        }
        shown
    }

    /// the human's message reached the orchestrator
    pub fn sent(&mut self, text: String) {
        self.timeline.push(Entry::You(text));
    }

    /// the human's answer to `ask` went out
    pub fn answered(&mut self, ask: &Ask, answer: String) {
        self.dock.retain(|a| a.id != ask.id);
        self.dock_at = self.dock_at.min(self.dock.len().saturating_sub(1));
        if self.dock.is_empty() && self.focus == Focus::Dock {
            self.focus = Focus::Input;
        }
        self.timeline.push(Entry::Answered {
            to: ask.from.clone(),
            question: ask.text.clone(),
            answer,
        });
    }

    pub fn note(&mut self, line: String) {
        self.timeline.push(Entry::Note(line));
    }

    /// the orchestrator's subtree, folder style: folded agents hide their children
    pub fn fleet_rows(&self) -> Vec<Row<'_>> {
        let mut rows = Vec::new();
        let mut seen = HashSet::new();
        if let Some(root) = self.orch.as_deref().and_then(|o| self.agent(o)) {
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
        if !seen.insert(&agent.address) {
            return;
        }
        let kids: Vec<&Agent> = self
            .agents
            .iter()
            .filter(|a| a.parent.as_deref() == Some(&agent.address) && a.address != agent.address)
            .collect();
        let folded = self.folded.contains(&agent.address);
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

    /// a key the human pressed; what the app should do about it
    pub fn key(&mut self, key: KeyEvent) -> Option<Action> {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        if ctrl && matches!(key.code, KeyCode::Char('c' | 'q')) {
            return Some(Action::Quit);
        }
        if self.orch.is_none() {
            return self.pick(key.code);
        }
        match key.code {
            KeyCode::Tab => self.turn(1),
            KeyCode::BackTab => self.turn(FOCUS.len() - 1),
            KeyCode::Esc => self.focus = Focus::Input,
            KeyCode::Up => self.step(-1),
            KeyCode::Down => self.step(1),
            KeyCode::Enter => return self.enter(),
            KeyCode::Backspace => {
                self.input.pop();
            }
            KeyCode::Char(c) if !ctrl => {
                if !matches!(self.focus, Focus::Input | Focus::Dock) {
                    self.focus = Focus::Input;
                }
                self.input.push(c);
            }
            _ => {}
        }
        None
    }

    fn pick(&mut self, code: KeyCode) -> Option<Action> {
        let count = self.pickable().len();
        match code {
            KeyCode::Up => self.picked = self.picked.saturating_sub(1),
            KeyCode::Down => self.picked = (self.picked + 1).min(count.saturating_sub(1)),
            KeyCode::Esc => return Some(Action::Quit),
            KeyCode::Enter => {
                let address = self.pickable().get(self.picked)?.address.clone();
                self.orch = Some(address);
                return Some(Action::Picked);
            }
            _ => {}
        }
        None
    }

    /// moves the focus `by` panes on, past an empty dock; the timeline starts at its newest entry
    fn turn(&mut self, by: usize) {
        let mut at = FOCUS.iter().position(|f| *f == self.focus).unwrap_or(0);
        loop {
            at = (at + by) % FOCUS.len();
            if FOCUS[at] != Focus::Dock || !self.dock.is_empty() {
                break;
            }
        }
        self.focus = FOCUS[at];
        if self.focus == Focus::Timeline {
            self.timeline_at = self.timeline.len().saturating_sub(1);
        }
    }

    fn step(&mut self, by: isize) {
        let (at, count) = match self.focus {
            Focus::Input => return,
            Focus::Dock => (&mut self.dock_at, self.dock.len()),
            Focus::Timeline => (&mut self.timeline_at, self.timeline.len()),
            Focus::Fleet => {
                let count = self.fleet_rows().len();
                (&mut self.fleet_at, count)
            }
        };
        *at = at.saturating_add_signed(by).min(count.saturating_sub(1));
    }

    fn enter(&mut self) -> Option<Action> {
        match self.focus {
            Focus::Timeline => {
                if let Some(Entry::Thread { open, .. }) = self.timeline.get_mut(self.timeline_at) {
                    *open = !*open;
                }
                None
            }
            Focus::Fleet => {
                let address = self.fleet_rows().get(self.fleet_at)?.agent.address.clone();
                if !self.folded.remove(&address) {
                    self.folded.insert(address);
                }
                None
            }
            Focus::Input | Focus::Dock => {
                let text = self.input.trim().to_owned();
                if text.is_empty() {
                    return None;
                }
                let action = if self.focus == Focus::Dock {
                    Action::Reply {
                        ask: self.dock.get(self.dock_at)?.clone(),
                        text,
                    }
                } else {
                    Action::Send {
                        to: self.orch.clone()?,
                        text,
                    }
                };
                self.input.clear();
                Some(action)
            }
        }
    }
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

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn typed(model: &mut Model, line: &str) {
        for c in line.chars() {
            model.key(key(KeyCode::Char(c)));
        }
    }

    fn fleet() -> Model {
        let mut model = Model::new("local/".into(), Some("local/lead".into()));
        model.snapshot(&json!({"endpoints": [
            {"address": "local/", "kind": "human", "presence": "online"},
            {"address": "local/lead", "kind": "agent", "harness": "claude-code", "presence": "online", "status": {"state": "working"}},
            {"address": "local/impl", "kind": "agent", "harness": "codex", "parent": "local/lead", "presence": "online"},
            {"address": "local/sub-1", "kind": "agent", "harness": "codex", "parent": "local/impl", "presence": "idle"},
            {"address": "local/other", "kind": "agent", "harness": "pi", "presence": "online"},
        ]}));
        model
    }

    fn names(model: &Model) -> Vec<(String, usize)> {
        model
            .fleet_rows()
            .iter()
            .map(|r| (name(&r.agent.address).to_owned(), r.depth))
            .collect()
    }

    #[test]
    fn the_tree_is_the_orchestrators_subtree_and_folds() {
        let mut model = fleet();
        assert_eq!(
            names(&model),
            [("lead".into(), 0), ("impl".into(), 1), ("sub-1".into(), 2)]
        );
        model.focus = Focus::Fleet;
        model.key(key(KeyCode::Down));
        model.key(key(KeyCode::Enter));
        assert_eq!(names(&model), [("lead".into(), 0), ("impl".into(), 1)]);
        assert!(model.fleet_rows()[1].folded);
        model.key(key(KeyCode::Enter));
        assert_eq!(names(&model).len(), 3);
    }

    #[test]
    fn status_and_presence_events_update_the_agent_and_a_stranger_asks_a_snapshot() {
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
        assert!(model.fleet(&json!({"type": "lagged"})).snapshot);
    }

    #[test]
    fn only_traffic_with_the_orchestrator_makes_chips_and_a_thread_collapses() {
        let mut model = fleet();
        let event = |id: &str, from: &str, to: &[&str], thread: &str, kind: &str| json!({"type": "message", "id": id, "from": from, "to": to, "thread": thread, "kind": kind});
        model.fleet(&event("m1", "local/lead", &["local/impl"], "t1", "message"));
        model.fleet(&event("m2", "local/impl", &["local/lead"], "t2", "request"));
        model.fleet(&event(
            "m3",
            "local/impl",
            &["local/sub-1"],
            "t3",
            "message",
        ));
        model.fleet(&event("m4", "local/lead", &["local/impl"], "t1", "message"));
        model.fleet(&event("m4", "local/lead", &["local/impl"], "t1", "message"));
        assert_eq!(model.timeline.len(), 2);
        let Entry::Thread { id, chips, open } = &model.timeline[1] else {
            panic!("{:?}", model.timeline)
        };
        assert_eq!((id.as_str(), chips.len(), *open), ("t1", 2, false));
        let Entry::Thread { chips, .. } = &model.timeline[0] else {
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
        model.focus = Focus::Timeline;
        model.key(key(KeyCode::Down));
        model.key(key(KeyCode::Enter));
        assert!(matches!(
            &model.timeline[1],
            Entry::Thread { open: true, .. }
        ));
    }

    #[test]
    fn mail_to_the_human_asks_for_the_inbox_and_files_requests_and_the_orchestrators_messages() {
        let mut model = fleet();
        let due = model.fleet(&json!({"type": "message", "id": "m1", "from": "local/lead", "to": ["local/"], "thread": "t", "kind": "message"}));
        assert!(due.mail);
        assert!(model.timeline.is_empty());
        let mail = [
            json!({"seq": 4, "id": "m1", "kind": "message", "thread": "t", "from": {"address": "local/lead"}, "body": {"text": "plan: 3 workers"}}),
            json!({"seq": 5, "id": "m2", "kind": "request", "thread": "u", "from": {"address": "local/impl"}, "body": {"text": "squash?"}}),
            json!({"seq": 6, "id": "m3", "kind": "message", "thread": "v", "from": {"address": "local/other"}, "body": {"text": "hi"}}),
        ];
        assert_eq!(model.mail(&mail), vec![json!(4)]);
        assert_eq!(model.mail(&mail), vec![json!(4)]);
        assert_eq!(
            model.timeline,
            [Entry::Said {
                from: "local/lead".into(),
                text: "plan: 3 workers".into()
            }]
        );
        assert_eq!(model.dock.len(), 1);
        model.focus = Focus::Dock;
        typed(&mut model, "squash");
        let Some(Action::Reply { ask, text }) = model.key(key(KeyCode::Enter)) else {
            panic!("no reply")
        };
        assert_eq!((ask.id.as_str(), text.as_str()), ("m2", "squash"));
        model.answered(&ask, text);
        assert!(model.dock.is_empty());
        assert!(matches!(
            model.timeline.last(),
            Some(Entry::Answered { .. })
        ));
    }

    #[test]
    fn typing_sends_to_the_orchestrator_and_the_picker_picks() {
        let mut model = fleet();
        model.focus = Focus::Fleet;
        typed(&mut model, "ship it");
        assert_eq!(model.focus, Focus::Input);
        assert_eq!(
            model.key(key(KeyCode::Enter)),
            Some(Action::Send {
                to: "local/lead".into(),
                text: "ship it".into()
            })
        );
        assert!(model.input.is_empty());
        assert_eq!(model.key(key(KeyCode::Enter)), None);

        let mut picker = fleet();
        picker.orch = None;
        picker.key(key(KeyCode::Down));
        assert_eq!(picker.key(key(KeyCode::Enter)), Some(Action::Picked));
        assert_eq!(picker.orch.as_deref(), Some("local/impl"));
        let ctrl_c = KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL);
        assert_eq!(picker.key(ctrl_c), Some(Action::Quit));
    }

    #[test]
    fn tab_skips_an_empty_dock_and_lands_on_the_newest_entry() {
        let mut model = fleet();
        model.sent("a".into());
        model.sent("b".into());
        model.key(key(KeyCode::Tab));
        assert_eq!((model.focus, model.timeline_at), (Focus::Timeline, 1));
        model.key(key(KeyCode::Tab));
        assert_eq!(model.focus, Focus::Fleet);
        model.key(key(KeyCode::BackTab));
        model.key(key(KeyCode::BackTab));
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
