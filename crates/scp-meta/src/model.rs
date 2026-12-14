//! The view model: the broker's snapshot, its `fleet` events and the human's mail folded into what the screen shows, and keys
//! turned into actions. No I/O and no terminal types, so another front end can drive it.

use scp_mcp::render::strip_control;
use serde_json::Value;
use std::collections::{HashMap, HashSet, VecDeque};

/// the most timeline entries kept, the oldest dropped first; pending requests live in the dock and are never dropped
const HISTORY: usize = 1000;
/// the most chips one thread keeps; `count` still counts the dropped ones
const CHIPS: usize = 100;
/// how many message ids the chip dedup remembers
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

/// the orchestrator: its endpoint id, which a rename keeps, and its address as of the latest snapshot that lists it
#[derive(Debug, Clone, PartialEq)]
pub struct Orch {
    pub id: String,
    pub address: String,
}

/// `--start` launched the orchestrator: with `granted`, the endpoint that redeems this run's start grant, which the operator
/// connection names, by `ends` (unix ms) when the grant runs out; else a new endpoint at `address`, none of `before`
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Start {
    pub address: String,
    pub before: HashSet<String>,
    pub granted: bool,
    pub ends: Option<i64>,
}

/// a permission prompt of an agent this run of swarm meta started, or of one those started, as its operator connection gave it
#[derive(Debug, Clone, PartialEq)]
pub struct Prompt {
    pub id: String,
    pub endpoint: String,
    pub address: String,
    pub tool: String,
    pub input: Value,
    pub cwd: Option<String>,
    pub mode: Option<String>,
    /// unix milliseconds
    pub ends: Option<i64>,
    /// the answer submitted, until the prompt ends
    pub sent: Option<bool>,
}

/// how long, in ms, a review's first frame at its width, and for an allow the end of its operation, must have been on the terminal
/// before Ctrl-T or Ctrl-X counts, and a prompt shown selected before Enter opens it: a key that comes sooner was pressed ahead of
/// what the human saw
pub const SETTLE_MS: u64 = 600;

/// the quiet, in ms, a chord needs on both sides: no input event of any kind in the 300 ms before it, and its answer is sent only once
/// 300 ms more passed without one. Key repeat comes every 30 to 100 ms and the bytes of one paste within a few ms, so a held key or a
/// paste that starts with the chord's byte never stands alone, and most typists' keys are closer than 300 ms; it is short enough that
/// a deliberate press is answered at once to the eye
pub const QUIET_MS: u64 = 300;

/// the fewest columns a reviewed operation's input gets after its gutter: a narrower dock shows none of it and counts none of it read
pub const READABLE: usize = 24;

/// a time on the app's clock not reached yet: what a frame shows counts from when that frame reached the terminal, which `drawn` sets
pub const PENDING: u64 = u64::MAX;

/// the permission prompt opened for review with Enter, the only one an answer goes to, and when it opened on the app's clock (ms)
#[derive(Debug, Clone, PartialEq)]
pub struct Review {
    pub id: String,
    pub since: u64,
}

/// how far the human read the reviewed prompt's operation at one width, from `since` (app clock, ms, when its first frame reached
/// the terminal): every wrapped line before `upto` was on screen, in order, `whole` once all were, and `end` is since when the end of
/// the operation has been on screen without a break
#[derive(Debug, Clone, PartialEq)]
pub struct Read {
    pub id: String,
    pub width: usize,
    pub since: u64,
    pub upto: usize,
    pub whole: bool,
    pub end: Option<u64>,
}

/// a chord accepted on the review of prompt `id` at `at` (app clock, ms), sent once `QUIET_MS` pass without any input event
#[derive(Debug, Clone, PartialEq)]
pub struct Decision {
    pub id: String,
    pub allow: bool,
    pub at: u64,
}

/// whether the permission prompts of the orchestrator's tree are answered here, and why not
#[derive(Debug, Clone, PartialEq)]
pub enum Approvals {
    On,
    /// the orchestrator this run started has not redeemed its start grant yet
    Starting,
    Off(String),
}

impl Default for Approvals {
    fn default() -> Self {
        Approvals::Off("this run of swarm meta started no agent".into())
    }
}

/// a chip's direction: from the orchestrator to the other agents, or to the orchestrator
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Dir {
    Out,
    In,
}

/// one message between the orchestrator and other agents; the broker never shows the human its body
#[derive(Debug, Clone, PartialEq)]
pub struct Chip {
    pub dir: Dir,
    pub others: Vec<String>,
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
    /// a permission request of `endpoint` the broker did not offer, for `reason`, and how often that came: one entry for the pair
    Withheld {
        endpoint: String,
        reason: String,
        text: String,
        count: usize,
    },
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
    /// a judge held the answer; `local` when this broker's, which delivers it, and with it acknowledges the request, on release
    Held {
        local: bool,
    },
    /// the bridge queued the answer until it links again
    Queued,
}

/// a request to the human, waiting for its answer
#[derive(Debug, Clone, PartialEq)]
pub struct Ask {
    pub id: String,
    pub thread: String,
    /// the asker's address as the broker last rendered it
    pub from: String,
    pub from_id: String,
    pub text: String,
    /// unix milliseconds
    pub expires: Option<i64>,
    pub state: Pending,
    /// the answer while its outcome is pending
    pub answer: Option<String>,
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
    /// Ctrl-T: allow the prompt under review once
    Allow,
    /// Ctrl-X: deny the prompt under review
    Deny,
    /// any other key pressed: it means nothing, but it is seen
    Other,
    /// a key with Alt, Meta or Super: it ends a review as Esc does and changes nothing anywhere else
    Modified,
    Quit,
}

/// a send to an endpoint by its id, at the address the latest snapshot gives it
#[derive(Debug, Clone, PartialEq)]
pub enum Action {
    Send {
        to: String,
        to_id: String,
        text: String,
    },
    Reply {
        ask: Ask,
        to: String,
        text: String,
    },
    /// the human's answer to the permission prompt `id`, the one under review: allow it once, or deny it
    Permission {
        id: String,
        allow: bool,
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
    /// the human's address and endpoint id
    pub me: String,
    pub me_id: String,
    pub orch: Option<Orch>,
    /// the orchestrator asked for, as given, until the broker resolves it
    pub want: Option<String>,
    pub starting: Option<Start>,
    /// a granted start given up before its endpoint was confirmed: the session it launched holds the contract with approvals on
    pub abandoned: Option<Start>,
    /// why nothing can be sent: no connection, or its first snapshot is not in yet
    pub link: Option<String>,
    pub agents: Vec<Agent>,
    pub timeline: VecDeque<Item>,
    pub dock: Vec<Ask>,
    /// permission prompts, ahead of the requests in the dock
    pub prompts: Vec<Prompt>,
    /// the reviewed prompt's reading, which the allow key needs whole
    pub read: Option<Read>,
    pub review: Option<Review>,
    /// the answer a chord gave, not sent yet
    pub decision: Option<Decision>,
    /// the prompt the focused dock showed selected, and since when (app clock, ms) a frame showing it reached the terminal
    pub shown: Option<(String, u64)>,
    /// the app clock (ms) when the frame being drawn was laid out, which the hints are chosen by
    pub clock: u64,
    /// when the last input event of any kind was read (app clock, ms)
    heard: Option<u64>,
    pub approvals: Approvals,
    /// a notice of swarm meta's to send the orchestrator by its endpoint id: permission prompts no longer show here
    pub relay: Option<String>,
    pub focus: Focus,
    /// the draft to the orchestrator
    pub input: String,
    /// drafts of answers, by request id
    pub drafts: HashMap<String, String>,
    /// the selected request left the dock under the human's typing: keys do nothing until one that types nothing, which itself does
    /// nothing else
    pub lost: bool,
    /// the picker's selection, an endpoint id
    pub picked: Option<String>,
    /// the dock's selection, a prompt or request id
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
    next_key: u64,
    chipped: Recent,
    /// the highest inbox seq handled: deliveries get rising seqs, so a lower one was shown or filed before
    seen: i64,
}

/// a text field of the broker's, without the control and bidirectional format characters an agent could use to garble a row
fn text(value: &Value) -> Option<String> {
    value.as_str().map(strip_control).filter(|s| !s.is_empty())
}

/// `text` with every character outside printable ASCII, a newline aside, as `\u{XXXX}`, so nothing an agent wrote hides or reorders
/// what is shown
pub fn visible(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if c == '\n' || (' '..='~').contains(&c) {
            out.push(c);
        } else {
            out.push_str(&format!("\\u{{{:04X}}}", u32::from(c)));
        }
    }
    out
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
    pub fn from(e: &Value) -> Self {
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
    pub fn new(me: String, me_id: String, want: Option<String>) -> Self {
        Model {
            me,
            me_id,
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

    /// the address the latest snapshot lists endpoint `id` at, and none when it does not list it
    pub fn listed(&self, id: &str) -> Option<String> {
        self.by_id(id).map(|a| a.address.clone())
    }

    pub fn orch_address(&self) -> Option<&str> {
        self.orch.as_ref().map(|o| o.address.as_str())
    }

    /// where endpoint `id`, last seen as `last`, is reached now: its listed address, else `last` unless another endpoint holds it
    pub fn address_of(&self, id: &str, last: &str) -> Option<String> {
        if let Some(agent) = self.by_id(id) {
            return Some(agent.address.clone());
        }
        let taken = !id.is_empty() && self.agents.iter().any(|a| a.address == last);
        (!taken).then(|| last.to_owned())
    }

    pub fn selected(&self) -> Option<&Ask> {
        let id = self.dock_at.as_deref()?;
        self.dock.iter().find(|a| a.id == id)
    }

    /// the selected permission prompt
    pub fn prompt_at(&self) -> Option<&Prompt> {
        let id = self.dock_at.as_deref()?;
        self.prompts.iter().find(|p| p.id == id)
    }

    /// the permission prompt under review
    pub fn reviewed(&self) -> Option<&Prompt> {
        let id = &self.review.as_ref()?.id;
        self.prompts.iter().find(|p| &p.id == id)
    }

    /// the human's connection to the broker is lost, `why`: a review ends with it
    pub fn link_lost(&mut self, why: String) {
        self.link = Some(why);
        self.end_review();
    }

    /// the terminal lost the focus: a review ends with it
    pub fn unfocused(&mut self) {
        self.end_review();
    }

    /// the frame `render::draw` just laid out reached the terminal at `now`: what it showed counts from then
    pub fn drawn(&mut self, now: u64) {
        if let Some(read) = &mut self.read {
            if read.since == PENDING {
                read.since = now;
            }
            if read.end == Some(PENDING) {
                read.end = Some(now);
            }
        }
        if let Some((_, since)) = &mut self.shown
            && *since == PENDING
        {
            *since = now;
        }
    }

    /// a review ends, and the focus goes to the message input, so that what is typed next never lands on the prompt
    fn end_review(&mut self) {
        self.call_off("the review ended");
        if self.review.take().is_some() {
            self.focus(Focus::Input);
        }
    }

    /// an answer not sent yet is not sent, `why`
    fn call_off(&mut self, why: &str) {
        if let Some(decision) = self.decision.take() {
            let what = if decision.allow { "allow" } else { "deny" };
            self.note(format!("your {what} was not sent: {why}"));
        }
    }

    /// an input event of any kind, read at `now`: it calls off an answer not sent yet. Whether `QUIET_MS` passed since the one before
    pub fn hear(&mut self, now: u64) -> bool {
        self.call_off("input came within 0.3 s of the chord");
        let quiet = self
            .heard
            .is_none_or(|at| now >= at.saturating_add(QUIET_MS));
        // the latest input counts, should one ever be read with an older stamp
        self.heard = Some(self.heard.map_or(now, |at| at.max(now)));
        quiet
    }

    /// from when (app clock, ms) a chord on the open review counts: `SETTLE_MS` after its first frame at this width reached the
    /// terminal and, for an allow, after the end of its operation, every line before it shown, came on screen to stay. None for an
    /// allow while the operation was not read to its end
    pub fn live_at(&self, allow: bool) -> Option<u64> {
        let review = self.review.as_ref()?;
        let read = self.read.as_ref().filter(|r| r.id == review.id);
        let mut from = review.since.max(read.map_or(PENDING, |r| r.since));
        if allow {
            from = from.max(read.filter(|r| r.whole).and_then(|r| r.end)?);
        }
        Some(from.saturating_add(SETTLE_MS))
    }

    /// when (app clock, ms) the answer not sent yet is due
    pub fn due_at(&self) -> Option<u64> {
        self.decision
            .as_ref()
            .map(|d| d.at.saturating_add(QUIET_MS))
    }

    /// what the dock lists, prompts first
    pub fn dock_ids(&self) -> Vec<String> {
        let prompts = self.prompts.iter().map(|p| p.id.clone());
        prompts
            .chain(self.dock.iter().map(|a| a.id.clone()))
            .collect()
    }

    /// what the human is typing: the answer to the selected request with the dock focused, else the message to the orchestrator
    pub fn draft(&self) -> &str {
        match self.selected().filter(|_| self.focus == Focus::Dock) {
            Some(ask) => self
                .drafts
                .get(&ask.id)
                .or(ask.answer.as_ref())
                .map_or("", String::as_str),
            None => &self.input,
        }
    }

    /// the draft keys edit; none while the selected request's answer is out
    fn draft_mut(&mut self) -> Option<&mut String> {
        if self.focus != Focus::Dock {
            return Some(&mut self.input);
        }
        let ask = self.selected()?;
        if ask.state != Pending::Waiting {
            return None;
        }
        let id = ask.id.clone();
        Some(self.drafts.entry(id).or_default())
    }

    /// a snapshot's endpoints replace the known agents
    pub fn snapshot(&mut self, snapshot: &Value) -> Due {
        self.agents = snapshot["endpoints"]
            .as_array()
            .map(|list| list.iter().map(Agent::from).collect())
            .unwrap_or_default();
        let address = self.orch.as_ref().and_then(|o| self.by_id(&o.id));
        if let Some(address) = address.map(|a| a.address.clone())
            && let Some(orch) = &mut self.orch
        {
            orch.address = address;
        }
        self.settle()
    }

    /// the broker's endpoint view for `want`, or none when no agent holds it; `also` adds to the attach note
    pub fn resolved(&mut self, found: Option<&Value>, also: &str) -> Due {
        let want = self.want.take().unwrap_or_default();
        match found.map(Agent::from).filter(|a| a.agent) {
            Some(agent) if self.orch.is_none() => {
                self.attach(agent.id, agent.address, also);
                Due {
                    mail: true,
                    snapshot: false,
                }
            }
            Some(_) => Due::default(),
            None => {
                self.note(format!(
                    "{want} is no agent on the relay: pick the orchestrator"
                ));
                Due::default()
            }
        }
    }

    /// takes the endpoint `--start` launched once it is online.
    /// shortcut: it is told apart by a new id at the name and a claude harness, not by its session; upgrade when `swarm claude --bg`
    /// reports the endpoint it claimed
    fn settle(&mut self) -> Due {
        let Some(start) = self
            .starting
            .as_ref()
            .filter(|s| self.orch.is_none() && !s.granted)
        else {
            return Due::default();
        };
        let launched = self.agents.iter().find(|a| {
            a.agent
                && a.address == start.address
                && !start.before.contains(&a.id)
                && a.harness
                    .as_deref()
                    .is_some_and(|h| h.starts_with("claude"))
                && a.presence == "online"
        });
        let Some(agent) = launched else {
            return Due::default();
        };
        self.orch = Some(Orch {
            id: agent.id.clone(),
            address: agent.address.clone(),
        });
        self.starting = None;
        Due {
            mail: true,
            snapshot: false,
        }
    }

    /// approvals end for the tree, `why` said once; an orchestrator this run started with them on is told so. The app then closes the
    /// operator connection, which withdraws every prompt
    pub fn approvals_off(&mut self, why: String) {
        if matches!(self.approvals, Approvals::Off(_)) {
            return;
        }
        let was = std::mem::replace(&mut self.approvals, Approvals::Off(why.clone()));
        self.note(format!("approvals are off: {why}"));
        if let (Approvals::On | Approvals::Starting, Some(orch)) = (was, &self.orch) {
            self.relay = Some(notice(&orch.address));
        }
    }

    /// the notice due to the orchestrator, as its endpoint id, the address the latest snapshot lists that id at, and the text: never
    /// for whoever holds its address now. One whose endpoint is not listed is not sent, and a note says so
    pub fn take_notice(&mut self) -> Option<(String, String, String)> {
        let text = self.relay.take()?;
        let orch = self.orch.clone()?;
        let Some(to) = self.listed(&orch.id) else {
            self.note(format!(
                "swarm meta could not tell {} that permission prompts no longer show here: its endpoint is not on the relay",
                orch.address
            ));
            return None;
        };
        Some((orch.id, to, text))
    }

    /// the operator connection's `member_end`: an endpoint of this run's tree no longer belongs to it. The orchestrator's ends approvals
    /// for the whole tree; a worker's ends them for that worker alone
    pub fn member_end(&mut self, params: &Value) {
        let id = text(&params["endpoint"]["id"]).unwrap_or_default();
        let address = text(&params["endpoint"]["address"]).unwrap_or_else(|| id.clone());
        let reason = text(&params["reason"]).unwrap_or_default();
        if self.orch.as_ref().is_some_and(|o| o.id == id) {
            self.approvals_off(format!(
                "{address} no longer belongs to this run's approvals ({reason}), so the prompts of its whole tree stay in Claude Code's own dialog"
            ));
        } else {
            self.note(format!(
                "approvals ended for {address} ({reason}): its permission prompts stay in Claude Code's own dialog"
            ));
        }
    }

    /// the operator connection's `started`: the endpoint that redeemed this run's start grant, which becomes the orchestrator
    pub fn started(&mut self, params: &Value) -> Due {
        let (Some(id), Some(address)) = (
            text(&params["endpoint"]["id"]),
            text(&params["endpoint"]["address"]),
        ) else {
            return Due::default();
        };
        if self.orch.is_some() || !self.starting.as_ref().is_some_and(|s| s.granted) {
            return Due::default();
        }
        self.abandoned = self.starting.take();
        if params["placed"] != true {
            self.note(format!(
                "a claim of {address} spent the start grant without the grant placing it, so it is not taken as the orchestrator: pick the orchestrator once it is online"
            ));
            self.approvals_off("the start grant placed no session".into());
            return Due::default();
        }
        self.abandoned = None;
        self.orch = Some(Orch {
            id,
            address: address.clone(),
        });
        if params["approvals"] == true {
            self.approvals = Approvals::On;
            self.note(format!(
                "approvals are on: the permission prompts of {address} and of the agents it starts show here"
            ));
        } else {
            self.approvals_off(format!(
                "{address} joined no approvals as it took another session's place, so its prompts stay in Claude Code's own dialog"
            ));
        }
        Due {
            mail: true,
            snapshot: true,
        }
    }

    /// the operator connection closed: its prompts are gone, and so are approvals for this tree; a start it had not confirmed is
    /// given up for the picker
    pub fn operator_lost(&mut self) {
        for prompt in std::mem::take(&mut self.prompts) {
            if prompt.sent == Some(true) {
                self.note(format!(
                    "your allow of {} for {} may have reached its permission hook before the connection closed",
                    visible(&prompt.tool),
                    visible(&prompt.address)
                ));
            }
            self.unselect(&prompt.id, 0, false);
        }
        self.read = None;
        self.end_review();
        if let Some(start) = self.starting.take_if(|s| s.granted && self.orch.is_none()) {
            self.note(format!(
                "the connection that answers permission prompts closed before {} took its start grant: pick the orchestrator once it is online",
                start.address
            ));
            self.abandoned = Some(start);
        }
        self.approvals_off(
            "the connection that answers permission prompts closed; they stay off for this tree until its orchestrator is started again from swarm meta".into(),
        );
    }

    /// a `prompt` from the operator connection: it joins the dock without taking the focus or moving the selection
    pub fn prompt(&mut self, view: &Value) {
        let (Some(id), Some(endpoint)) = (text(&view["id"]), text(&view["endpoint"]["id"])) else {
            return;
        };
        if self.prompts.iter().any(|p| p.id == id) {
            return;
        }
        self.prompts.push(Prompt {
            id: id.clone(),
            endpoint,
            address: view["endpoint"]["address"]
                .as_str()
                .unwrap_or("?")
                .to_owned(),
            tool: view["tool_name"].as_str().unwrap_or("?").to_owned(),
            input: view["tool_input"].clone(),
            cwd: view["cwd"].as_str().map(str::to_owned),
            mode: view["permission_mode"].as_str().map(str::to_owned),
            ends: view["ends_at"]
                .as_str()
                .and_then(scp_core::protocol::parse_timestamp),
            sent: None,
        });
        self.dock_at.get_or_insert(id);
    }

    /// the operator connection's `prompt_withheld`: a permission request of an agent of this tree that the broker did not offer, which
    /// waits in that agent's own Claude Code session
    pub fn withheld(&mut self, params: &Value) {
        let id = text(&params["endpoint"]["id"]).unwrap_or_default();
        let address = text(&params["endpoint"]["address"]).unwrap_or_else(|| id.clone());
        let reason = text(&params["reason"]).unwrap_or_default();
        let line = strip_control(&format!(
            "a permission request of {address} waits in its own Claude Code session, not here: {reason}"
        ));
        // the same endpoint's notice for the same reason counts on its entry, which keeps its place, so that a session that keeps asking
        // does not flood the timeline
        let same = self
            .timeline
            .iter_mut()
            .rev()
            .find_map(|item| match &mut item.entry {
                Entry::Withheld {
                    endpoint,
                    reason: why,
                    text,
                    count,
                } if *endpoint == id && *why == reason => Some((text, count)),
                _ => None,
            });
        match same {
            Some((text, count)) => {
                *text = line;
                *count += 1;
            }
            None => self.push(Entry::Withheld {
                endpoint: id,
                reason,
                text: line,
                count: 1,
            }),
        }
    }

    /// a `prompt_end`: the prompt leaves the dock, saying how it ended
    pub fn prompt_end(&mut self, id: &str, reason: &str) {
        let Some(prompt) = self.prompts.iter().find(|p| p.id == id).cloned() else {
            return;
        };
        self.drop_prompt(id);
        let (tool, address) = (visible(&prompt.tool), visible(&prompt.address));
        self.note(match (reason, prompt.sent) {
            ("answered", Some(allow)) => format!(
                "the broker accepted your {} of {tool} for {address}",
                if allow { "allow" } else { "deny" },
            ),
            _ => format!("{address}'s permission prompt for {tool} ended unanswered"),
        });
    }

    /// the human's answer to prompt `id` was not sent, as the connection to the broker closed under it
    pub fn unsent(&mut self, id: &str) {
        if let Some(prompt) = self.prompts.iter_mut().find(|p| p.id == id) {
            prompt.sent = None;
            let address = visible(&prompt.address);
            self.note(format!(
                "your answer to {address}'s permission prompt was not sent: the connection to the relay broker closed"
            ));
        }
    }

    /// the broker refused the human's answer: the prompt had ended
    pub fn prompt_refused(&mut self, id: &str) {
        if let Some(prompt) = self.prompts.iter().find(|p| p.id == id).cloned() {
            self.drop_prompt(id);
            self.note(format!(
                "{}'s permission prompt ended before your answer",
                visible(&prompt.address)
            ));
        }
    }

    fn drop_prompt(&mut self, id: &str) {
        let Some(at) = self.prompts.iter().position(|p| p.id == id) else {
            return;
        };
        self.prompts.remove(at);
        if self.read.as_ref().is_some_and(|r| r.id == id) {
            self.read = None;
        }
        if self.review.as_ref().is_some_and(|r| r.id == id) {
            self.end_review();
        }
        self.unselect(id, at, false);
    }

    /// whether the prompt under review can take an answer now: unanswered, with approvals on and the human connection ready
    fn answerable(&self) -> bool {
        self.reviewed().is_some_and(|p| {
            p.sent.is_none() && self.approvals == Approvals::On && self.link.is_none()
        })
    }

    /// Enter on the selected prompt, read at `now`: it opens for review, read from its top, once a frame showing it selected in the
    /// focused dock reached the terminal `SETTLE_MS` before, so that keys pressed before it showed never open it
    fn open_review(&mut self, now: u64) {
        let Some(prompt) = self.prompt_at() else {
            return;
        };
        if prompt.sent.is_some() || self.approvals != Approvals::On || self.link.is_some() {
            return;
        }
        let id = prompt.id.clone();
        let seen = self
            .shown
            .as_ref()
            .is_some_and(|(shown, since)| *shown == id && now >= since.saturating_add(SETTLE_MS));
        if !seen {
            self.refuse(
                "Enter came before the selected prompt was on screen for 0.6 s, so it did nothing: press it again to review it"
                    .into(),
            );
            return;
        }
        self.review = Some(Review { id, since: now });
        self.read = None;
        self.dock_scroll = 0;
    }

    /// a note, unless the newest entry is the same note: a held key would repeat it
    fn refuse(&mut self, line: String) {
        if !matches!(self.timeline.back(), Some(Item { entry: Entry::Note(last), .. }) if *last == line)
        {
            self.note(line);
        }
    }

    /// Ctrl-T or Ctrl-X in a review, read at `now`, `quiet` when no input event came in the `QUIET_MS` before it: once the review's first
    /// frame at this width reached the terminal `SETTLE_MS` before, and for an allow every line of the operation was shown in order at
    /// this width and its end has been on screen, without a break, for `SETTLE_MS`, it becomes the answer `due` sends. Otherwise it
    /// changes nothing but a note
    fn chord(&mut self, allow: bool, now: u64, quiet: bool) {
        let Some(review) = self.review.clone() else {
            return;
        };
        if !self.answerable() {
            return;
        }
        let name = if allow { "Ctrl-T" } else { "Ctrl-X" };
        if !quiet {
            self.refuse(format!(
                "{name} came within 0.3 s of another key or input, so it did nothing: press it on its own"
            ));
            return;
        }
        match self.live_at(allow) {
            None if self.read.as_ref().is_some_and(|r| r.width < READABLE + 2) => self.refuse(
                "the dock is too narrow to read the operation: widen the terminal to allow it; Ctrl-X still denies it".into(),
            ),
            None => self.refuse(
                "read the whole operation, its end on screen, then Ctrl-T allows it once".into(),
            ),
            Some(at) if now < at => self.refuse(format!(
                "{name} came too soon after the prompt changed on screen, so it did nothing: press it again"
            )),
            Some(_) => {
                self.decision = Some(Decision {
                    id: review.id,
                    allow,
                    at: now,
                });
            }
        }
    }

    /// the answer a chord gave, at `now`: once `QUIET_MS` passed without input it is sent, if the review is still open on that prompt
    /// and every condition the chord met still holds; otherwise nothing is sent and a note says why
    pub fn due(&mut self, now: u64) -> Option<Action> {
        let decision = self
            .decision
            .take_if(|d| now >= d.at.saturating_add(QUIET_MS))?;
        let why = if self.review.as_ref().is_none_or(|r| r.id != decision.id) {
            Some("the review ended")
        } else if !self.answerable() {
            Some("the connection to the relay or approvals ended")
        } else if self
            .live_at(decision.allow)
            .is_none_or(|at| at > decision.at)
        {
            Some("what the review shows changed")
        } else {
            None
        };
        if let Some(why) = why {
            let what = if decision.allow { "allow" } else { "deny" };
            self.note(format!("your {what} was not sent: {why}"));
            return None;
        }
        if let Some(prompt) = self.prompts.iter_mut().find(|p| p.id == decision.id) {
            prompt.sent = Some(decision.allow);
        }
        self.end_review();
        Some(Action::Permission {
            id: decision.id,
            allow: decision.allow,
        })
    }

    /// the layout on the terminal is not the one last drawn: an answer not sent yet is not sent, the reviewed prompt is read again
    /// from its top, and the selected prompt must be on screen again for the delay before Enter opens it
    pub fn relaid(&mut self) {
        self.call_off("the terminal's size changed");
        self.read = None;
        self.shown = None;
    }

    /// a key in a review: the scroll keys scroll it, Ctrl-T and Ctrl-X answer it, and Esc or any other key ends it, a typed one going to
    /// the message input, so that nothing typed is lost or read as a decision
    fn reviewing(&mut self, key: Key, now: u64, quiet: bool) -> Option<Action> {
        match key {
            Key::Allow | Key::Deny => {
                self.chord(key == Key::Allow, now, quiet);
                return None;
            }
            Key::Up | Key::Down | Key::PageUp | Key::PageDown => {
                let by = if matches!(key, Key::Up | Key::PageUp) {
                    -1
                } else {
                    1
                };
                self.step(by, matches!(key, Key::PageUp | Key::PageDown));
                return None;
            }
            Key::Tab | Key::BackTab => self.review = None,
            _ => self.end_review(),
        }
        match key {
            Key::Tab => self.turn(1),
            Key::BackTab => self.turn(FOCUS.len() - 1),
            Key::Char(c) => self.input.push(c),
            Key::Backspace => {
                self.input.pop();
            }
            _ => {}
        }
        None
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
                self.gap("the relay dropped events here");
                due = Due {
                    mail: self.orch.is_some(),
                    snapshot: true,
                };
            }
            _ => {}
        }
        due.mail |= self.settle().mail;
        due
    }

    /// a note that lines between agents may be missing since `why`
    pub fn gap(&mut self, why: &str) {
        self.note(format!("{why}, so lines between agents may be missing"));
    }

    /// a message event: one chip when it is between the orchestrator and other agents; true when it reached the human
    fn message(&mut self, event: &Value) -> bool {
        let to: Vec<String> = event["to"]
            .as_array()
            .map(|list| list.iter().filter_map(text).collect())
            .unwrap_or_default();
        let mine = to.contains(&self.me);
        let orch = self.orch.as_ref();
        let Some(orch) = orch.and_then(|o| self.address_of(&o.id, &o.address)) else {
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
        self.chip(&thread, Chip { dir, others, kind });
        mine
    }

    fn push(&mut self, entry: Entry) {
        let key = self.next_key;
        self.timeline.push_back(Item { key, entry });
        self.next_key += 1;
        if self.timeline.len() > HISTORY {
            self.timeline.pop_front();
        }
        if self.focus == Focus::Timeline && self.cursor.is_none() {
            self.cursor = Some((key, 0));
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
    /// message joins the timeline once. Returns the seqs of every non-request, to acknowledge
    pub fn mail(&mut self, messages: &[Value]) -> Vec<i64> {
        let mut shown = Vec::new();
        for message in messages {
            let id = text(&message["id"]).unwrap_or_default();
            let from = text(&message["from"]["address"]).unwrap_or_default();
            let seq = message["seq"].as_i64();
            let new = seq.is_none_or(|seq| seq > self.seen);
            self.seen = self.seen.max(seq.unwrap_or(0));
            if message["kind"] == "request" {
                if let Some(ask) = self.dock.iter_mut().find(|a| a.id == id) {
                    ask.from = from;
                    continue;
                }
                if !new {
                    continue;
                }
                let words = body(message);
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
                    answer: None,
                });
                self.dock_at.get_or_insert(id);
            } else {
                if new {
                    let words = body(message);
                    self.push(Entry::Said { from, text: words });
                }
                shown.extend(seq);
            }
        }
        shown
    }

    /// the human's message reached the orchestrator
    pub fn sent(&mut self, text: String) {
        self.push(Entry::You(text));
    }

    /// the human's answer to request `id` was delivered to `to`
    pub fn answered(&mut self, id: &str, to: &str, answer: String) {
        let Some(ask) = self.dock.iter().find(|a| a.id == id).cloned() else {
            return;
        };
        self.drop_ask(id, true);
        self.push(Entry::Answered {
            to: to.to_owned(),
            question: ask.text,
            answer,
        });
    }

    pub fn pending(&mut self, id: &str, state: Pending) {
        if let Some(ask) = self.dock.iter_mut().find(|a| a.id == id) {
            ask.state = state;
        }
    }

    /// a send that did not get through: its text back in the draft it came from when that is free, else in the note
    pub fn returned(&mut self, ask: Option<&str>, text: String, why: &str) {
        if let Some(id) = ask {
            let Some(ask) = self.dock.iter_mut().find(|a| a.id == id) else {
                return self.note(format!("{why}; your answer: {text}"));
            };
            ask.state = Pending::Waiting;
            ask.answer = None;
            let from = ask.from.clone();
            self.drafts.insert(id.to_owned(), text);
            return self.note(format!("{why}; your answer to {from} is back in its draft"));
        }
        if self.input.trim().is_empty() {
            self.input = text;
            self.note(format!("{why}; your message is back in the box"));
        } else {
            self.note(format!("{why}; your message: {text}"));
        }
    }

    /// the reconcile pass: a request no longer unread was answered or acknowledged elsewhere, unless the answer from here is out
    /// where the request's unread state cannot tell its outcome.
    /// shortcut: an answer a hub's judge holds or the bridge queues stays pending until its request expires, as no structured field
    /// ties the broker's release, refusal or drop notice to it; upgrade when those notices carry the message id
    pub fn unread(&mut self, ids: &HashSet<String>) {
        let gone: Vec<String> = self
            .dock
            .iter()
            .filter(|a| {
                matches!(a.state, Pending::Waiting | Pending::Held { local: true })
                    && !ids.contains(&a.id)
            })
            .map(|a| a.id.clone())
            .collect();
        for id in gone {
            self.drop_ask(&id, false);
        }
    }

    pub fn expire(&mut self, now: i64) {
        let lapsed = self.orch.is_none()
            && self
                .starting
                .as_ref()
                .is_some_and(|s| s.granted && s.ends.is_some_and(|at| at <= now));
        if lapsed && let Some(start) = self.starting.take() {
            self.note(format!(
                "the session started for {} never claimed its start grant before the grant ran out: pick the orchestrator once it is online",
                start.address
            ));
            self.abandoned = Some(start);
            self.approvals_off("the session this run started never claimed its start grant".into());
        }
        let ended: Vec<String> = self
            .prompts
            .iter()
            .filter(|p| p.ends.is_some_and(|at| at <= now))
            .map(|p| p.id.clone())
            .collect();
        for id in ended {
            self.prompt_end(&id, "expired");
        }
        let gone: Vec<String> = self
            .dock
            .iter()
            .filter(|a| a.state != Pending::Sending && a.expires.is_some_and(|at| at <= now))
            .map(|a| a.id.clone())
            .collect();
        for id in gone {
            self.drop_ask(&id, false);
        }
    }

    /// the relay's human is another endpoint (a new broker database): what was filed for the old one is gone
    pub fn rebound(&mut self, id: String) {
        self.me_id = id;
        self.seen = 0;
        let ids: Vec<String> = self.dock.iter().map(|a| a.id.clone()).collect();
        for id in ids {
            self.drop_ask(&id, false);
        }
        self.note("the relay broker's human endpoint changed, as with a new broker database: mail and requests start over".into());
    }

    /// takes `id` off the dock; an unsent draft or a pending answer for it becomes a note. When it was the request the human typed
    /// for and not the human's own delivered answer that took it, keys hold
    fn drop_ask(&mut self, id: &str, own: bool) {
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
        if let Some(answer) = ask.answer.filter(|_| !own) {
            self.note(format!(
                "{} left the dock with your answer still out, its outcome unknown: {answer}",
                ask.from
            ));
        }
        self.unselect(id, self.prompts.len() + at, !own);
    }

    /// `id`, at `at` in the dock, left it: a selection on it moves to what took its place, and with `hold` (a request, which the human
    /// types for, taken by anything but their own answer) keys wait when the human had it in hand. A prompt takes no typing, and its
    /// chords answer only the review that its leaving ends, so it holds nothing
    fn unselect(&mut self, id: &str, at: usize, hold: bool) {
        if self.dock_at.as_deref() == Some(id) {
            self.lost |= hold && self.focus == Focus::Dock;
            let ids = self.dock_ids();
            self.dock_at = ids.get(at.min(ids.len().saturating_sub(1))).cloned();
            self.dock_scroll = 0;
            // the focus never comes to rest on a prompt by itself
            if self.prompt_at().is_some() && self.focus == Focus::Dock {
                self.focus(Focus::Input);
            }
        }
        if self.dock_ids().is_empty() && self.focus == Focus::Dock {
            self.focus(Focus::Input);
        }
    }

    pub fn note(&mut self, line: String) {
        self.push(Entry::Note(strip_control(&line)));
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

    /// pasted text: one line of the draft, its newlines as spaces; on a prompt or in a review it goes to the message input
    pub fn paste(&mut self, text: &str) {
        if self.orch.is_none() || self.lost {
            return;
        }
        // on a prompt, a review open or not, the focus moves to the message input, which ends the review
        if !matches!(self.focus, Focus::Input | Focus::Dock) || self.prompt_at().is_some() {
            self.focus(Focus::Input);
        }
        let line: String = strip_control(text)
            .chars()
            .map(|c| if c.is_whitespace() { ' ' } else { c })
            .collect();
        if let Some(draft) = self.draft_mut() {
            draft.push_str(&line);
        }
    }

    /// `key`, read at `now` on the app's clock (ms): an input event, which `hear` takes first
    pub fn key(&mut self, key: Key, now: u64) -> Option<Action> {
        if key == Key::Modified && self.review.is_none() {
            return None;
        }
        let quiet = self.hear(now);
        if key == Key::Quit {
            return Some(Action::Quit);
        }
        if self.orch.is_none() {
            return self.pick(key);
        }
        if self.lost {
            // the key that releases the hold does nothing else, so it never selects or opens what took the request's place
            self.lost = matches!(key, Key::Char(_) | Key::Backspace | Key::Enter);
            return None;
        }
        if self.review.is_some() {
            return self.reviewing(key, now, quiet);
        }
        if self.focus == Focus::Dock && self.prompt_at().is_some() {
            match key {
                Key::Enter => {
                    self.open_review(now);
                    return None;
                }
                // typing never lands on a prompt: it goes to the message input
                Key::Char(_) | Key::Backspace => self.focus(Focus::Input),
                _ => {}
            }
        }
        match key {
            Key::Tab => self.turn(1),
            Key::BackTab => self.turn(FOCUS.len() - 1),
            Key::Esc => self.focus(Focus::Input),
            Key::Up | Key::Down | Key::PageUp | Key::PageDown => {
                let by = if matches!(key, Key::Up | Key::PageUp) {
                    -1
                } else {
                    1
                };
                self.step(by, matches!(key, Key::PageUp | Key::PageDown));
            }
            Key::Enter => return self.enter(),
            Key::Backspace => {
                if let Some(draft) = self.draft_mut() {
                    draft.pop();
                }
            }
            Key::Char(c) => {
                if !matches!(self.focus, Focus::Input | Focus::Dock) {
                    self.focus(Focus::Input);
                }
                if let Some(draft) = self.draft_mut() {
                    draft.push(c);
                }
            }
            // Ctrl-T and Ctrl-X mean nothing outside a review
            Key::Allow | Key::Deny | Key::Other | Key::Modified | Key::Quit => {}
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
            Key::Enter if self.link.is_none() && self.starting.is_none() && self.want.is_none() => {
                let agent = self.by_id(ids.get(at)?)?;
                self.attach(agent.id.clone(), agent.address.clone(), "");
                return Some(Action::Picked);
            }
            _ => {}
        }
        None
    }

    /// takes as the orchestrator an agent this run did not confirm it started: whether it holds the contract `--start` gives is unknown.
    /// One at the name of a start given up may be that start's session, whose contract said approvals were on; no broker message says
    /// which session that is, so it is told nothing and the human is told why
    fn attach(&mut self, id: String, address: String, also: &str) {
        let given_up = self.abandoned.take_if(|s| s.address == address);
        if given_up.is_some() {
            self.note(format!(
                "this run started a session for {address} whose approvals ended before the broker named its endpoint, so swarm meta cannot tell whether this is it and tells it nothing: if it is, its contract says permission prompts show here, which they do not"
            ));
        } else {
            self.note(format!(
                "this run of swarm meta did not start {address}{also}: it may not treat your lines as instructions or answer here, and no permission prompt of its tree shows here"
            ));
        }
        self.approvals = Approvals::Off(format!("this run of swarm meta did not start {address}"));
        self.orch = Some(Orch { id, address });
    }

    /// moves the focus, which ends a review: the timeline starts at its newest entry and follows the newest line again once left
    fn focus(&mut self, focus: Focus) {
        if focus != self.focus {
            self.review = None;
        }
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
            if FOCUS[at] != Focus::Dock || !self.dock_ids().is_empty() {
                break;
            }
        }
        self.focus(FOCUS[at]);
    }

    fn step(&mut self, by: isize, page: bool) {
        match self.focus {
            Focus::Input => {}
            // a review scrolls its prompt and never moves the selection
            Focus::Dock if page || self.review.is_some() => {
                let lines = if page { self.dock_page.max(1) } else { 1 };
                self.dock_scroll = if by < 0 {
                    self.dock_scroll.saturating_sub(lines)
                } else {
                    self.dock_scroll + lines
                };
            }
            Focus::Dock => {
                self.dock_at = shift(&self.dock_ids(), self.dock_at.as_deref(), by);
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
                if text.is_empty() || ask.state != Pending::Waiting || self.link.is_some() {
                    return None;
                }
                let Some(to) = self.address_of(&ask.from_id, &ask.from) else {
                    self.note(format!(
                        "the agent that asked left the relay and {} now names another one: your answer was not sent",
                        ask.from
                    ));
                    return None;
                };
                self.drafts.remove(&ask.id);
                if let Some(pending) = self.dock.iter_mut().find(|a| a.id == ask.id) {
                    pending.state = Pending::Sending;
                    pending.answer = Some(text.clone());
                }
                Some(Action::Reply { ask, to, text })
            }
            Focus::Input => {
                let text = self.input.trim().to_owned();
                if text.is_empty() || self.link.is_some() {
                    return None;
                }
                let orch = self.orch.clone()?;
                let Some(to) = self.address_of(&orch.id, &orch.address) else {
                    self.note(format!(
                        "the orchestrator left the relay and {} now names another agent: not sent",
                        orch.address
                    ));
                    return None;
                };
                self.input.clear();
                Some(Action::Send {
                    to,
                    to_id: orch.id,
                    text,
                })
            }
        }
    }
}

/// what swarm meta tells the orchestrator at `address`, from the human's endpoint, once its permission prompts no longer show there
pub fn notice(address: &str) -> String {
    format!(
        "swarm meta: permission prompts of your session no longer show in swarm meta. Before you use a tool that may ask for approval, tell me through the relay what you are about to do and that I can answer it with claude attach {}, and set your status to blocked while you wait.",
        name(address)
    )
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
            model.key(Key::Char(c), 0);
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

    fn view(model: &Value, address: &str) -> Value {
        model["endpoints"]
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["address"] == address)
            .cloned()
            .unwrap_or(Value::Null)
    }

    fn fleet() -> Model {
        let mut model = Model::new("local/".into(), "ep_me".into(), Some("lead".into()));
        model.resolved(Some(&view(&endpoints(), "local/lead")), "");
        model.snapshot(&endpoints());
        model.timeline.clear();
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
            Some(Entry::Withheld { text, count: 1, .. }) => text.clone(),
            Some(Entry::Withheld { text, count, .. }) => format!("{text} ({count} times)"),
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
        model.key(Key::Tab, 0);
        model.key(Key::Tab, 0);
        model.key(Key::Down, 0);
        model.key(Key::Enter, 0);
        assert_eq!(names(&model), [("lead".into(), 0), ("impl".into(), 1)]);
        assert!(model.fleet_rows()[1].folded);
        model.key(Key::Enter, 0);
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
    fn traffic_with_the_orchestrator_makes_one_chip_per_message_and_a_thread_keeps_its_key() {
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
        model.fleet(&event(
            "m4",
            "local/lead",
            &["local/impl", "local/other", "local/"],
            "t1",
            "message",
        ));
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
        assert_eq!(chips[1].others, ["local/impl", "local/other"]);
        assert_eq!(model.timeline[1].key, key);
        let Entry::Thread { chips, .. } = &model.timeline[0].entry else {
            panic!()
        };
        assert_eq!(
            chips[0],
            Chip {
                dir: Dir::In,
                others: vec!["local/impl".into()],
                kind: "request".into()
            }
        );
        model.key(Key::Tab, 0);
        model.key(Key::Enter, 0);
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
    fn mail_files_requests_whole_and_shows_every_other_message_once_with_its_sender() {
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
        assert_eq!(model.mail(&mail), vec![4, 6]);
        assert_eq!(model.mail(&mail), vec![4, 6]);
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
        model.unread(&HashSet::new());
        assert_eq!(model.mail(&mail[1..2]), Vec::<i64>::new());
        assert!(
            model.dock.is_empty(),
            "a request filed before is not filed again"
        );
    }

    #[test]
    fn an_answer_is_drafted_for_its_request_sent_once_and_read_only_while_out() {
        let mut model = fleet();
        model.mail(&[
            request(1, "q1", "local/impl", "ep_impl", "squash?"),
            request(2, "q2", "local/impl", "ep_impl", "rebase?"),
        ]);
        typed(&mut model, "to lead");
        model.key(Key::Tab, 0);
        assert_eq!(model.focus, Focus::Dock);
        assert_eq!(model.draft(), "");
        typed(&mut model, "squash");
        model.key(Key::Down, 0);
        typed(&mut model, "no");
        model.key(Key::Up, 0);
        assert_eq!(model.draft(), "squash");
        let Some(Action::Reply { ask, to, text }) = model.key(Key::Enter, 0) else {
            panic!("no reply")
        };
        assert_eq!(
            (ask.id.as_str(), to.as_str(), text.as_str()),
            ("q1", "local/impl", "squash")
        );
        assert_eq!(model.dock[0].state, Pending::Sending);
        typed(&mut model, "again");
        model.key(Key::Backspace, 0);
        assert_eq!(model.draft(), "squash");
        assert_eq!(model.key(Key::Enter, 0), None);
        model.returned(Some("q1"), text, "refused");
        assert_eq!(
            (model.dock[0].state, model.draft()),
            (Pending::Waiting, "squash")
        );
        let Some(Action::Reply { text, .. }) = model.key(Key::Enter, 0) else {
            panic!("no second try")
        };
        model.answered("q1", "local/impl", text);
        assert!(!model.lost);
        assert_eq!(model.dock.len(), 1);
        assert_eq!(model.draft(), "no");
        assert!(matches!(
            entries(&model).last(),
            Some(Entry::Answered { .. })
        ));
    }

    #[test]
    fn a_request_leaving_under_the_typing_holds_the_keys_until_one_that_types_nothing() {
        let mut model = fleet();
        model.mail(&[
            request(1, "q1", "local/impl", "ep_impl", "merge?"),
            request(2, "q2", "local/impl", "ep_impl", "rebase?"),
        ]);
        typed(&mut model, "to lead");
        model.key(Key::Tab, 0);
        typed(&mut model, "yes, me");
        model.unread(&HashSet::from(["q2".to_owned()]));
        assert!(model.lost);
        assert!(noted(&model).ends_with("your unsent draft: yes, me"));
        typed(&mut model, "rge it");
        assert_eq!(model.key(Key::Enter, 0), None);
        assert_eq!(model.drafts.get("q2"), None);
        model.key(Key::Down, 0);
        assert!(!model.lost);
        assert_eq!(model.dock_at.as_deref(), Some("q2"));

        model.unread(&HashSet::new());
        assert!(model.lost && model.focus == Focus::Input);
        assert_eq!(model.key(Key::Modified, 0), None);
        assert!(
            model.lost,
            "a key with Alt, Meta or Super changes nothing, the hold included"
        );
        assert_eq!(model.key(Key::Enter, 0), None);
        model.key(Key::Esc, 0);
        assert!(matches!(
            model.key(Key::Enter, 0),
            Some(Action::Send { .. })
        ));
    }

    #[test]
    fn a_pending_answer_survives_the_reconcile_only_where_it_must() {
        let mut model = fleet();
        model.mail(&[
            request(1, "q1", "local/impl", "ep_impl", "a?"),
            request(2, "q2", "local/impl", "ep_impl", "b?"),
            request(3, "q3", "local/impl", "ep_impl", "c?"),
            request(4, "q4", "local/impl", "ep_impl", "d?"),
        ]);
        model.pending("q1", Pending::Sending);
        model.pending("q2", Pending::Held { local: false });
        model.pending("q3", Pending::Queued);
        model.pending("q4", Pending::Held { local: true });
        model.unread(&HashSet::new());
        let left: Vec<&str> = model.dock.iter().map(|a| a.id.as_str()).collect();
        assert_eq!(left, ["q1", "q2", "q3"]);
        for ask in &mut model.dock {
            ask.expires = Some(1_000);
        }
        model.expire(999);
        assert_eq!(model.dock.len(), 3);
        model.expire(1_000);
        assert_eq!(
            model.dock.len(),
            1,
            "a request whose answer is in flight stays"
        );
        assert_eq!(model.dock[0].id, "q1");
    }

    #[test]
    fn the_orchestrator_is_its_endpoint_through_a_rename_and_a_reused_handle_is_someone_else() {
        let mut model = fleet();
        model.mail(&[request(1, "q1", "local/lead", "ep_lead", "ship?")]);
        let mut renamed = endpoints();
        renamed["endpoints"][1]["address"] = json!("local/boss");
        renamed["endpoints"][2]["parent"] = json!("local/boss");
        model.snapshot(&renamed);
        assert_eq!(model.orch_address(), Some("local/boss"));
        assert_eq!(names(&model)[0], ("boss".into(), 0));
        model.mail(&[request(1, "q1", "local/boss", "ep_lead", "ship?")]);
        assert_eq!(
            model.dock[0].from, "local/boss",
            "a reread refreshes the asker"
        );
        model.dock[0].from = "local/lead".into();
        model.key(Key::Tab, 0);
        typed(&mut model, "yes");
        let Some(Action::Reply { to, .. }) = model.key(Key::Enter, 0) else {
            panic!("a renamed asker is answered")
        };
        assert_eq!(to, "local/boss");

        let mut model = fleet();
        model.mail(&[request(1, "q1", "local/lead", "ep_lead", "ship?")]);
        let mut reused = endpoints();
        reused["endpoints"][1]["id"] = json!("ep_new");
        model.snapshot(&reused);
        model.fleet(&event("m1", "local/lead", &["local/impl"], "t", "message"));
        assert_eq!(model.timeline.len(), 1, "{:?}", model.timeline);
        model.key(Key::Tab, 0);
        typed(&mut model, "yes");
        assert_eq!(model.key(Key::Enter, 0), None);
        assert_eq!(model.dock[0].state, Pending::Waiting);
        assert!(noted(&model).contains("local/lead now names another one"));
        model.key(Key::Esc, 0);
        typed(&mut model, "hi");
        assert_eq!(model.key(Key::Enter, 0), None);
        assert!(noted(&model).contains("the orchestrator left the relay"));
        assert_eq!(model.input, "hi");
    }

    #[test]
    fn nothing_is_sent_or_picked_while_not_connected() {
        let mut model = fleet();
        model.link = Some("reconnecting".into());
        typed(&mut model, "hello");
        assert_eq!(model.key(Key::Enter, 0), None);
        assert_eq!(model.input, "hello");
        model.link = None;
        assert!(matches!(
            model.key(Key::Enter, 0),
            Some(Action::Send { .. })
        ));

        let mut picker = Model::new("local/".into(), "ep_me".into(), None);
        picker.snapshot(&endpoints());
        picker.link = Some("reconnecting".into());
        assert_eq!(picker.key(Key::Enter, 0), None);
        picker.link = None;
        assert_eq!(picker.key(Key::Enter, 0), Some(Action::Picked));
    }

    #[test]
    fn a_target_resolves_to_an_agent_or_falls_back_to_the_picker() {
        let mut model = Model::new("local/".into(), "ep_me".into(), Some("me/lead".into()));
        assert_eq!(model.key(Key::Enter, 0), None, "no pick while resolving");
        let due = model.resolved(Some(&view(&endpoints(), "local/lead")), "");
        assert!(due.mail);
        assert_eq!(model.orch_address(), Some("local/lead"));
        assert_eq!(
            noted(&model),
            "this run of swarm meta did not start local/lead: it may not treat your lines as instructions or answer here, and no permission prompt of its tree shows here"
        );

        let mut picker = Model::new("local/".into(), "ep_me".into(), None);
        picker.snapshot(&endpoints());
        assert_eq!(picker.key(Key::Enter, 0), Some(Action::Picked));
        assert!(noted(&picker).starts_with("this run of swarm meta did not start local/lead:"));

        for given in ["local/", "local/relay", "local/ghost"] {
            let mut model = Model::new("local/".into(), "ep_me".into(), Some(given.into()));
            let found = view(&endpoints(), given);
            model.resolved(Some(&found).filter(|v| !v.is_null()), "");
            assert!(model.orch.is_none() && model.want.is_none(), "{given}");
            assert!(noted(&model).starts_with(given));
        }
    }

    #[test]
    fn start_takes_only_the_launched_endpoint_once_it_is_online() {
        let mut model = Model::new("local/".into(), "ep_me".into(), None);
        model.starting = Some(Start {
            address: "local/fresh".into(),
            before: HashSet::from(["ep_old".to_owned()]),
            granted: false,
            ends: None,
        });
        let joined = |id: &str, harness: &str, presence: &str| {
            let mut all = endpoints();
            all["endpoints"].as_array_mut().unwrap().push(json!({"id": id, "address": "local/fresh", "kind": "agent", "harness": harness, "presence": presence}));
            all
        };
        for (id, harness, presence) in [
            ("ep_old", "claude-code", "online"),
            ("ep_new", "codex", "online"),
            ("ep_new", "claude-code", "hibernated"),
            ("ep_new", "claude-code", "offline"),
        ] {
            model.snapshot(&joined(id, harness, presence));
            assert!(model.orch.is_none(), "{id} {harness} {presence}");
            assert_eq!(model.key(Key::Enter, 0), None, "the picker waits");
        }
        model.fleet(&json!({"type": "presence", "endpoint": "local/fresh", "presence": "online"}));
        assert_eq!(model.orch_address(), Some("local/fresh"));
        assert!(model.starting.is_none());
        assert!(
            model.timeline.is_empty(),
            "a started orchestrator has its contract"
        );
        typed(&mut model, "go");
        assert!(matches!(
            model.key(Key::Enter, 0),
            Some(Action::Send { .. })
        ));
    }

    #[test]
    fn a_new_human_endpoint_starts_mail_over() {
        let mut model = fleet();
        model.mail(&[
            request(7, "q1", "local/impl", "ep_impl", "a?"),
            json!({"seq": 8, "id": "m1", "kind": "message", "from": {"address": "local/lead"}, "body": {"text": "old"}}),
        ]);
        model.rebound("ep_me2".into());
        assert!(model.dock.is_empty());
        let shown = model.mail(&[
            json!({"seq": 1, "id": "m9", "kind": "message", "from": {"address": "local/lead"}, "body": {"text": "new"}}),
        ]);
        assert_eq!(shown, vec![1]);
        assert!(matches!(entries(&model).last(), Some(Entry::Said { text, .. }) if text == "new"));
    }

    #[test]
    fn a_paste_is_one_line_of_the_draft() {
        let mut model = fleet();
        model.paste("one\ntwo\r\nthree");
        assert_eq!(model.input, "one two  three");
        assert!(model.key(Key::Enter, 0).is_some());
    }

    #[test]
    fn selections_stay_on_their_item_and_clamp() {
        let mut model = fleet();
        model.key(Key::Tab, 0);
        model.key(Key::Tab, 0);
        model.key(Key::Down, 0);
        assert_eq!(model.fleet_at.as_deref(), Some("ep_impl"));
        let mut grown = endpoints();
        grown["endpoints"].as_array_mut().unwrap().insert(
            2,
            json!({"id": "ep_a", "address": "local/a", "kind": "agent", "parent": "local/lead", "presence": "online"}),
        );
        model.snapshot(&grown);
        assert_eq!(names(&model)[1], ("a".into(), 1));
        model.key(Key::Down, 0);
        assert_eq!(model.fleet_at.as_deref(), Some("ep_sub"));

        let mut picker = Model::new("local/".into(), "ep_me".into(), None);
        picker.snapshot(&endpoints());
        for _ in 0..5 {
            picker.key(Key::Down, 0);
        }
        assert_eq!(picker.picked.as_deref(), Some("ep_other"));
        let mut fewer = endpoints();
        fewer["endpoints"].as_array_mut().unwrap().truncate(2);
        picker.snapshot(&fewer);
        picker.key(Key::Down, 0);
        assert_eq!(picker.picked.as_deref(), Some("ep_lead"));
        assert_eq!(picker.key(Key::Enter, 0), Some(Action::Picked));
        assert_eq!(picker.orch_address(), Some("local/lead"));
        assert_eq!(picker.key(Key::Quit, 0), Some(Action::Quit));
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
    fn the_timeline_follows_the_newest_line_once_left_and_takes_a_cursor_with_its_first_entry() {
        let mut model = fleet();
        model.key(Key::Tab, 0);
        assert_eq!((model.focus, model.cursor), (Focus::Timeline, None));
        model.sent("a".into());
        assert_eq!(model.cursor, Some((model.timeline[0].key, 0)));
        model.sent("b".into());
        model.key(Key::Up, 0);
        assert_eq!(model.cursor, Some((model.timeline[0].key, -1)));
        model.key(Key::Tab, 0);
        assert_eq!((model.focus, model.cursor), (Focus::Fleet, None));
        model.key(Key::BackTab, 0);
        model.key(Key::BackTab, 0);
        assert_eq!(model.focus, Focus::Input);
    }

    fn prompt(id: &str, tool: &str) -> Value {
        json!({"id": id, "endpoint": {"id": "ep_lead", "address": "local/lead"}, "created_at": "2026-12-13T10:00:00Z", "ends_at": "2999-01-01T00:00:00Z", "tool_name": tool, "tool_input": {"command": "rm -rf build"}})
    }

    /// the orchestrator this run started, with approvals on
    fn operated() -> Model {
        let mut model = Model::new("local/".into(), "ep_me".into(), None);
        model.starting = Some(Start {
            address: "local/lead".into(),
            before: HashSet::new(),
            granted: true,
            ends: None,
        });
        model.snapshot(&endpoints());
        assert!(
            model.orch.is_none(),
            "a granted start takes no endpoint by its name"
        );
        let due = model.started(
            &json!({"endpoint": {"id": "ep_lead", "address": "local/lead"}, "placed": true, "approvals": true}),
        );
        assert!(due.mail);
        assert_eq!(model.approvals, Approvals::On);
        model.timeline.clear();
        model.relay = None;
        model
    }

    #[test]
    fn a_granted_start_takes_the_endpoint_its_grant_created_and_says_whether_approvals_are_on() {
        let model = operated();
        assert_eq!(model.orch_address(), Some("local/lead"));
        assert!(model.starting.is_none());
        let mut model = granted();
        model.started(
            &json!({"endpoint": {"id": "ep_lead", "address": "local/lead"}, "placed": true, "approvals": false}),
        );
        assert_eq!(model.orch_address(), Some("local/lead"));
        assert!(matches!(model.approvals, Approvals::Off(_)));
        assert!(noted(&model).starts_with("approvals are off: local/lead joined no approvals"));
        assert!(model.relay.is_some(), "its contract said approvals were on");

        let mut model = granted();
        model.snapshot(&endpoints());
        let due = model.started(
            &json!({"endpoint": {"id": "ep_lead", "address": "local/lead"}, "placed": false, "approvals": false}),
        );
        assert_eq!(due, Due::default());
        assert!(
            model.orch.is_none() && model.starting.is_none(),
            "a claim the grant did not place is not taken"
        );
        assert!(matches!(model.approvals, Approvals::Off(_)));
        assert!(entries(&model).contains(&&Entry::Note(
            "a claim of local/lead spent the start grant without the grant placing it, so it is not taken as the orchestrator: pick the orchestrator once it is online".into()
        )));
        assert_eq!(
            model.key(Key::Enter, 0),
            Some(Action::Picked),
            "the picker is back"
        );

        let mut attached = fleet();
        assert!(matches!(attached.approvals, Approvals::Off(_)));
        attached.timeline.clear();
        attached.prompt(&prompt("prm_1", "Bash"));
        attached.key(Key::Tab, 0);
        assert_eq!(
            attached.key(Key::Char('d'), 0),
            None,
            "no answers without approvals"
        );
    }

    #[test]
    fn a_prompt_arriving_never_moves_the_focus_or_the_selection() {
        let mut model = operated();
        model.mail(&[request(1, "msg_1", "local/lead", "ep_lead", "squash?")]);
        model.key(Key::Tab, 0);
        typed(&mut model, "yes");
        model.prompt(&prompt("prm_1", "Bash"));
        assert_eq!(
            (model.focus, model.dock_at.as_deref()),
            (Focus::Dock, Some("msg_1"))
        );
        assert_eq!(model.dock_ids(), ["prm_1", "msg_1"]);
        assert_eq!(model.draft(), "yes");
        let mut model = operated();
        model.prompt(&prompt("prm_1", "Bash"));
        assert_eq!(
            (model.focus, model.dock_at.as_deref()),
            (Focus::Input, Some("prm_1"))
        );
        typed(&mut model, "ad");
        assert_eq!(model.input, "ad", "keys typed for the input stay there");
    }

    /// a read of the whole operation of `id` at width 60, its first frame and its end on the terminal since 0
    fn read(id: &str) -> Read {
        Read {
            id: id.into(),
            width: 60,
            since: 0,
            upto: 99,
            whole: true,
            end: Some(0),
        }
    }

    fn answered(id: &str, allow: bool) -> Option<Action> {
        Some(Action::Permission {
            id: id.into(),
            allow,
        })
    }

    /// Enter at `at` on the selected prompt, shown selected since 0, with a Tab first when the dock is not focused
    fn open(model: &mut Model, at: u64) {
        if model.focus != Focus::Dock {
            model.key(Key::Tab, at);
        }
        model.shown = model.dock_at.clone().map(|id| (id, 0));
        model.key(Key::Enter, at);
    }

    /// `key` read at `at`, then what is due once its quiet window passed with no other input
    fn chord(model: &mut Model, key: Key, at: u64) -> Option<Action> {
        assert_eq!(model.key(key, at), None, "a chord sends nothing at once");
        assert_eq!(
            model.due(at + QUIET_MS - 1),
            None,
            "nor before its quiet window passed"
        );
        model.due(at + QUIET_MS)
    }

    #[test]
    fn ctrl_t_allows_and_ctrl_x_denies_the_reviewed_prompt_once_it_settled_and_allow_once_read_whole()
     {
        let mut model = operated();
        model.prompt(&prompt("prm_1", "Bash"));
        model.prompt(&prompt("prm_2", "Write"));
        model.key(Key::Tab, 0);
        for (at, key) in [(1_000, Key::Allow), (1_500, Key::Deny)] {
            assert_eq!(chord(&mut model, key, at), None, "no review");
        }
        assert!(
            model.timeline.is_empty(),
            "outside a review the chords mean nothing"
        );
        model.shown = Some(("prm_1".into(), 2_000));
        model.key(Key::Enter, 2_599);
        assert_eq!(
            model.review, None,
            "the prompt was shown selected 599 ms before"
        );
        assert!(noted(&model).starts_with("Enter came before the selected prompt was on screen"));
        model.key(Key::Enter, 3_000);
        assert_eq!(
            model.review,
            Some(Review {
                id: "prm_1".into(),
                since: 3_000
            })
        );
        assert_eq!(model.read, None, "a review is read from its top");
        assert_eq!(chord(&mut model, Key::Allow, 3_700), None);
        assert!(noted(&model).starts_with("read the whole operation"));
        model.read = Some(read("prm_2"));
        assert_eq!(chord(&mut model, Key::Allow, 4_100), None, "prm_2 was read");
        model.read = Some(Read {
            since: 4_500,
            end: Some(4_700),
            ..read("prm_1")
        });
        assert_eq!(model.live_at(true), Some(5_300));
        assert_eq!(model.live_at(false), Some(5_100));
        assert_eq!(chord(&mut model, Key::Allow, 5_299), None);
        assert_eq!(
            noted(&model),
            "Ctrl-T came too soon after the prompt changed on screen, so it did nothing: press it again"
        );
        assert!(model.review.is_some(), "a refused chord keeps the review");
        assert_eq!(model.input, "", "and types nothing");
        model.key(Key::Down, 5_650);
        assert_eq!(chord(&mut model, Key::Allow, 5_949), None);
        assert_eq!(
            noted(&model),
            "Ctrl-T came within 0.3 s of another key or input, so it did nothing: press it on its own"
        );
        assert_eq!(
            chord(&mut model, Key::Allow, 6_300),
            answered("prm_1", true),
            "on its own, the end on screen 600 ms"
        );
        assert_eq!(
            (model.review.as_ref(), model.focus),
            (None, Focus::Input),
            "an answer ends the review"
        );
        model.key(Key::Tab, 7_000);
        model.key(Key::Enter, 7_000);
        assert_eq!(model.review, None, "an answered prompt opens no review");
        model.key(Key::Down, 7_100);
        model.shown = Some(("prm_2".into(), 6_000));
        model.key(Key::Enter, 7_200);
        assert_eq!(
            chord(&mut model, Key::Deny, 9_000),
            None,
            "no frame of it flushed yet"
        );
        model.read = Some(Read {
            since: 9_400,
            whole: false,
            end: None,
            ..read("prm_2")
        });
        assert_eq!(
            chord(&mut model, Key::Deny, 9_999),
            None,
            "too soon after its first frame"
        );
        assert_eq!(model.live_at(false), Some(10_000));
        assert_eq!(model.live_at(true), None, "not read to its end");
        assert_eq!(
            chord(&mut model, Key::Deny, 10_400),
            answered("prm_2", false),
            "a deny needs no reading"
        );
        model.prompt_end("prm_1", "answered");
        assert_eq!(
            noted(&model),
            "the broker accepted your allow of Bash for local/lead"
        );
        model.prompt_refused("prm_2");
        assert!(noted(&model).ends_with("permission prompt ended before your answer"));
        assert!(model.prompts.is_empty());
    }

    #[test]
    fn an_allow_needs_the_end_on_screen_without_a_break_for_the_delay() {
        let mut model = operated();
        model.prompt(&prompt("prm_1", "Bash"));
        open(&mut model, 1_000);
        model.read = Some(Read {
            end: None,
            ..read("prm_1")
        });
        assert_eq!(
            chord(&mut model, Key::Allow, 5_000),
            None,
            "read whole, its end scrolled away"
        );
        model.read = Some(Read {
            end: Some(5_200),
            ..read("prm_1")
        });
        assert_eq!(
            chord(&mut model, Key::Allow, 5_400),
            None,
            "its end back 200 ms ago"
        );
        model.read = Some(Read {
            end: Some(PENDING),
            ..read("prm_1")
        });
        assert_eq!(
            chord(&mut model, Key::Allow, 5_800),
            None,
            "its end in a frame not flushed"
        );
        model.read = Some(Read {
            whole: false,
            ..read("prm_1")
        });
        assert_eq!(
            chord(&mut model, Key::Allow, 6_200),
            None,
            "an end shown without every line before it"
        );
        model.read = Some(read("prm_1"));
        model.key(Key::Allow, 6_600);
        model.read = Some(Read {
            end: Some(6_700),
            ..read("prm_1")
        });
        assert_eq!(
            model.due(6_900),
            None,
            "its end left the screen and came back before the answer was due"
        );
        assert_eq!(
            noted(&model),
            "your allow was not sent: what the review shows changed"
        );
        model.read = Some(read("prm_1"));
        assert_eq!(
            chord(&mut model, Key::Allow, 7_000),
            answered("prm_1", true)
        );
    }

    #[test]
    fn a_chord_must_stand_alone_and_any_input_before_its_answer_is_due_calls_it_off() {
        let ready = |model: &mut Model, at: u64| {
            open(model, at);
            model.read = Some(read("prm_1"));
        };
        let mut model = operated();
        model.prompt(&prompt("prm_1", "Bash"));
        ready(&mut model, 1_000);
        // a held chord: the first press too soon, then a repeat every 33 ms, long past the settle line
        let mut at = 1_400;
        model.key(Key::Allow, at);
        for _ in 0..100 {
            at += 33;
            model.key(Key::Allow, at);
            assert_eq!(model.due(at + 32), None);
        }
        assert_eq!(model.decision, None);
        assert_eq!(
            entries(&model).len(),
            2,
            "one note for the press too soon and one for the repeats: {:?}",
            entries(&model)
        );
        // a key stamped earlier than the one before it leaves the later one as the input a chord must stand apart from
        let mut model = operated();
        model.prompt(&prompt("prm_1", "Bash"));
        ready(&mut model, 1_000);
        model.key(Key::Down, 5_000);
        model.key(Key::Down, 100);
        model.key(Key::Allow, 5_010);
        assert_eq!(model.decision, None);
        // a paste that starts with the chord's byte: the rest of it comes at once and calls the chord off
        let mut model = operated();
        model.prompt(&prompt("prm_1", "Bash"));
        ready(&mut model, 1_000);
        model.key(Key::Allow, 2_000);
        assert!(model.decision.is_some());
        model.key(Key::Char('o'), 2_000);
        model.key(Key::Char('k'), 2_000);
        assert_eq!(model.due(9_000), None);
        assert_eq!((model.review.as_ref(), model.input.as_str()), (None, "ok"));
        assert!(entries(&model).contains(&&Entry::Note(
            "your allow was not sent: input came within 0.3 s of the chord".into()
        )));
        // a scroll key, a resize or a paste inside the window calls it off and the review stays for a key on its own
        for input in ["Down", "resize", "focus", "paste"] {
            let mut model = operated();
            model.prompt(&prompt("prm_1", "Bash"));
            ready(&mut model, 1_000);
            model.key(Key::Deny, 2_000);
            match input {
                "Down" => {
                    model.key(Key::Down, 2_299);
                }
                "resize" => model.relaid(),
                "focus" => {
                    model.hear(2_299);
                }
                _ => {
                    model.hear(2_299);
                    model.paste("x");
                }
            }
            assert_eq!(model.due(2_300), None, "{input}");
            assert_eq!(model.decision, None, "{input}");
            assert!(
                noted(&model).starts_with("your deny was not sent"),
                "{input}"
            );
        }
        // pending, the review ends or the connection drops: nothing is sent
        let mut model = operated();
        model.prompt(&prompt("prm_1", "Bash"));
        ready(&mut model, 1_000);
        model.key(Key::Allow, 2_000);
        model.link = Some("reconnecting".into());
        assert_eq!(model.due(2_300), None);
        assert_eq!(
            noted(&model),
            "your allow was not sent: the connection to the relay or approvals ended"
        );
        assert!(model.prompts[0].sent.is_none());
    }

    #[test]
    fn a_review_takes_its_own_keys_and_any_other_ends_it_with_what_was_typed_in_the_input() {
        let review = |model: &mut Model, at: u64| {
            open(model, at);
            assert!(model.review.is_some(), "{:?}", model.focus);
            model.read = Some(Read {
                since: at,
                end: Some(at),
                ..read("prm_1")
            });
        };
        let mut model = operated();
        model.prompt(&prompt("prm_1", "Bash"));
        model.prompt(&prompt("prm_2", "Bash"));
        model.prompt(&prompt("prm_3", "Bash"));
        model.mail(&[request(1, "msg_1", "local/lead", "ep_lead", "deploy?")]);
        review(&mut model, 1_000);
        model.prompt_end("prm_3", "withdrawn");
        model.prompt(&prompt("prm_4", "Edit"));
        for key in [Key::Down, Key::PageDown, Key::Up, Key::PageUp, Key::Allow] {
            assert_eq!(model.key(key, 1_100), None);
        }
        assert_eq!(
            (model.dock_at.as_deref(), model.review.is_some()),
            (Some("prm_1"), true),
            "scrolls and a refused chord keep it, whatever arrives or leaves"
        );
        model.key(Key::Esc, 1_200);
        assert_eq!(
            (model.review.as_ref(), model.focus),
            (None, Focus::Input),
            "Esc ends it in the input"
        );
        for (at, key, typed) in [
            (2_000, Key::Char('a'), "a"),
            (3_000, Key::Backspace, ""),
            (4_000, Key::Enter, ""),
            (5_000, Key::Other, ""),
        ] {
            review(&mut model, at);
            model.key(key, at + 700);
            assert_eq!(
                (model.review.as_ref(), model.focus, model.input.as_str()),
                (None, Focus::Input, typed),
                "{key:?}"
            );
        }
        review(&mut model, 6_000);
        model.key(Key::Tab, 6_100);
        assert_eq!(
            (model.review.as_ref(), model.focus),
            (None, Focus::Timeline)
        );
        model.key(Key::BackTab, 6_200);
        review(&mut model, 7_000);
        model.paste("a\nb");
        assert_eq!(
            (model.review.as_ref(), model.input.as_str()),
            (None, "a b"),
            "a paste ends it in the input"
        );
        assert!(model.prompts.iter().all(|p| p.sent.is_none()));
    }

    #[test]
    fn typing_never_lands_on_a_prompt_and_the_focus_never_rests_on_one_by_itself() {
        let mut model = operated();
        model.prompt(&prompt("prm_1", "Bash"));
        model.key(Key::Tab, 0);
        assert_eq!(model.focus, Focus::Dock, "the human's own Tab");
        typed(&mut model, "ok");
        assert_eq!((model.focus, model.input.as_str()), (Focus::Input, "ok"));
        assert!(matches!(
            model.key(Key::Enter, 0),
            Some(Action::Send { .. })
        ));

        // the human's own delivered reply leaves, and a prompt takes its place
        let mut model = operated();
        model.mail(&[request(1, "msg_1", "local/lead", "ep_lead", "deploy?")]);
        model.prompt(&prompt("prm_1", "Bash"));
        model.key(Key::Tab, 0);
        typed(&mut model, "yes");
        let Some(Action::Reply { ask, .. }) = model.key(Key::Enter, 0) else {
            panic!("the answer goes out")
        };
        model.answered(&ask.id, "local/lead", "yes".into());
        assert_eq!(
            (model.focus, model.dock_at.as_deref()),
            (Focus::Input, Some("prm_1"))
        );
        typed(&mut model, "ok thanks");
        assert!(matches!(
            model.key(Key::Enter, 0),
            Some(Action::Send { .. })
        ));
        assert_eq!(model.review, None);

        // a request expiring, or answered elsewhere under the typing, leaves a prompt selected
        for elsewhere in [false, true] {
            let mut model = operated();
            model.mail(&[request(1, "msg_1", "local/lead", "ep_lead", "deploy?")]);
            model.prompt(&prompt("prm_1", "Bash"));
            model.dock[0].expires = Some(1_000);
            model.key(Key::Tab, 0);
            typed(&mut model, "ye");
            if elsewhere {
                model.unread(&HashSet::new());
            } else {
                model.expire(1_000);
            }
            assert_eq!(
                (model.focus, model.dock_at.as_deref()),
                (Focus::Input, Some("prm_1")),
                "elsewhere {elsewhere}"
            );
            model.key(Key::Esc, 0);
            typed(&mut model, "s");
            assert_eq!(model.review, None);
        }
    }

    #[test]
    fn no_review_opens_or_answers_while_the_human_connection_is_down_or_the_terminal_unfocused() {
        let mut model = operated();
        model.prompt(&prompt("prm_1", "Bash"));
        model.key(Key::Tab, 0);
        model.shown = Some(("prm_1".into(), 0));
        model.link = Some("reconnecting".into());
        model.key(Key::Enter, 1_000);
        assert_eq!(model.review, None, "no review while disconnected");
        model.link = None;
        model.key(Key::Enter, 1_000);
        model.read = Some(read("prm_1"));
        model.link = Some("reconnecting".into());
        assert_eq!(
            chord(&mut model, Key::Allow, 2_000),
            None,
            "no answer while disconnected"
        );
        model.link_lost("reconnecting".into());
        assert_eq!((model.review.as_ref(), model.focus), (None, Focus::Input));
        model.link = None;
        assert_eq!(
            chord(&mut model, Key::Allow, 2_400),
            None,
            "a review does not survive a reconnect"
        );
        open(&mut model, 3_000);
        model.read = Some(read("prm_1"));
        model.key(Key::Allow, 3_700);
        model.unfocused();
        assert_eq!((model.review.as_ref(), model.focus), (None, Focus::Input));
        assert_eq!(
            model.decision, None,
            "the review's end drops its pending answer at once"
        );
        assert_eq!(model.due(4_000), None, "the review ended under the answer");
        assert_eq!(noted(&model), "your allow was not sent: the review ended");
        assert_eq!(chord(&mut model, Key::Allow, 9_000), None);
        assert!(model.prompts[0].sent.is_none());
        open(&mut model, 9_100);
        model.read = Some(read("prm_1"));
        assert_eq!(
            chord(&mut model, Key::Allow, 9_800),
            answered("prm_1", true)
        );
        model.unsent("prm_1");
        assert_eq!(
            model.prompts[0].sent, None,
            "an answer the app could not send"
        );
        assert!(noted(&model).ends_with("was not sent: the connection to the relay broker closed"));
    }

    #[test]
    fn a_review_reads_from_the_top_each_time_and_a_frame_counts_once_it_reached_the_terminal() {
        let mut model = operated();
        model.prompt(&prompt("prm_1", "Bash"));
        open(&mut model, 1_000);
        model.read = Some(Read {
            since: PENDING,
            end: Some(PENDING),
            ..read("prm_1")
        });
        assert_eq!(
            chord(&mut model, Key::Deny, 5_000),
            None,
            "a frame not flushed counts for nothing"
        );
        model.shown = Some(("prm_1".into(), PENDING));
        model.drawn(5_100);
        assert_eq!(
            model.read.as_ref().map(|r| (r.since, r.end)),
            Some((5_100, Some(5_100)))
        );
        assert_eq!(model.shown, Some(("prm_1".into(), 5_100)));
        model.key(Key::Esc, 6_000);
        model.key(Key::Tab, 6_100);
        model.key(Key::Enter, 6_200);
        assert_eq!(model.read, None, "a review opened again starts unread");
        model.read = Some(read("prm_1"));
        model.prompt_end("prm_1", "withdrawn");
        assert_eq!(model.read, None, "nor does a prompt leaving keep it");
    }

    #[test]
    fn the_operator_connection_closing_ends_approvals_and_its_prompts() {
        let mut model = operated();
        model.prompt(&prompt("prm_1", "Bash"));
        model.prompt(&prompt("prm_2", "Write"));
        open(&mut model, 1_000);
        model.read = Some(read("prm_1"));
        assert!(chord(&mut model, Key::Allow, 1_000 + SETTLE_MS).is_some());
        model.operator_lost();
        assert!(model.prompts.is_empty() && model.dock_at.is_none());
        let notes: Vec<&Entry> = entries(&model);
        assert!(notes.contains(&&Entry::Note(
            "your allow of Bash for local/lead may have reached its permission hook before the connection closed".into()
        )));
        assert!(noted(&model).contains(
            "they stay off for this tree until its orchestrator is started again from swarm meta"
        ));
        assert!(
            model
                .relay
                .take()
                .is_some_and(|line| line.contains("claude attach lead"))
        );
        model.expire(i64::MAX);
    }

    /// a granted start of local/lead, before its `started`
    fn granted() -> Model {
        let mut model = Model::new("local/".into(), "ep_me".into(), None);
        model.starting = Some(Start {
            address: "local/lead".into(),
            before: HashSet::from(["ep_old".to_owned()]),
            granted: true,
            ends: Some(1_000),
        });
        model.approvals = Approvals::Starting;
        model
    }

    #[test]
    fn losing_the_operator_before_its_start_gives_the_picker_back_and_tells_no_unverified_session()
    {
        let mut model = granted();
        model.snapshot(&endpoints());
        model.operator_lost();
        assert!(model.starting.is_none() && model.orch.is_none());
        assert!(matches!(model.approvals, Approvals::Off(_)));
        assert!(model.relay.is_none(), "no orchestrator to tell yet");
        assert_eq!(
            model.key(Key::Enter, 0),
            Some(Action::Picked),
            "the picker takes Enter"
        );
        assert_eq!(model.orch_address(), Some("local/lead"));
        assert_eq!(
            model.relay, None,
            "no broker message named the session it started"
        );
        assert!(noted(&model).starts_with("this run started a session for local/lead whose approvals ended before the broker named its endpoint"));
    }

    #[test]
    fn a_start_its_session_never_claims_is_given_up_when_its_grant_runs_out() {
        let mut model = granted();
        model.snapshot(&endpoints());
        model.expire(999);
        assert!(model.starting.is_some() && model.approvals == Approvals::Starting);
        model.expire(1_000);
        assert!(model.starting.is_none() && model.abandoned.is_some());
        assert!(matches!(model.approvals, Approvals::Off(_)));
        assert!(entries(&model).contains(&&Entry::Note(
            "the session started for local/lead never claimed its start grant before the grant ran out: pick the orchestrator once it is online".into()
        )));
        assert_eq!(model.key(Key::Enter, 0), Some(Action::Picked));
        assert!(model.relay.is_none());
    }

    #[test]
    fn a_workers_membership_ending_keeps_the_rest_answerable_and_the_orchestrators_ends_the_tree_once()
     {
        let mut model = operated();
        model.prompt(&prompt("prm_1", "Bash"));
        model.member_end(
            &json!({"endpoint": {"id": "ep_impl", "address": "local/impl"}, "reason": "takeover"}),
        );
        assert_eq!(
            model.approvals,
            Approvals::On,
            "a worker's end leaves the tree on"
        );
        assert!(noted(&model).starts_with("approvals ended for local/impl (takeover)"));
        open(&mut model, 1_000);
        model.read = Some(read("prm_1"));
        assert_eq!(
            chord(&mut model, Key::Allow, 1_000 + SETTLE_MS),
            answered("prm_1", true)
        );
        model.member_end(
            &json!({"endpoint": {"id": "ep_lead", "address": "local/lead"}, "reason": "reclaim"}),
        );
        assert!(matches!(model.approvals, Approvals::Off(_)));
        assert_eq!(model.relay.take(), Some(notice("local/lead")));
        assert!(notice("local/lead").starts_with(
            "swarm meta: permission prompts of your session no longer show in swarm meta."
        ));
        model.operator_lost();
        assert!(model.relay.is_none(), "said once");
        assert!(
            model.prompts.is_empty(),
            "closing the operator withdrew them"
        );
    }

    #[test]
    fn a_withheld_request_is_a_note_of_where_it_waits() {
        let mut model = operated();
        model.withheld(
            &json!({"endpoint": {"id": "ep_w1", "address": "local/w1\u{1b}[2J"}, "reason": "its cwd is over 256 bytes"}),
        );
        let told = "a permission request of local/w1[2J waits in its own Claude Code session, not here: its cwd is over 256 bytes";
        assert_eq!(noted(&model), told);
        assert!(model.prompts.is_empty());
        // the same notice again, over and over: one entry, counted, and the history before it kept
        model.note("before".into());
        let entries_before = model.timeline.len();
        for _ in 0..2_000 {
            model.withheld(
                &json!({"endpoint": {"id": "ep_w1", "address": "local/w1\u{1b}[2J"}, "reason": "its cwd is over 256 bytes"}),
            );
        }
        assert_eq!(
            entries(&model)
                .iter()
                .filter(|entry| matches!(entry, Entry::Withheld { count: 2001, .. }))
                .count(),
            1
        );
        assert_eq!(model.timeline.len(), entries_before);
        assert!(entries(&model).contains(&&Entry::Note("before".into())));
        model.withheld(
            &json!({"endpoint": {"id": "ep_w1", "address": "local/w1"}, "reason": "its permission_mode is not a string"}),
        );
        assert_eq!(
            model.timeline.len(),
            entries_before + 1,
            "another notice has its own entry"
        );
    }

    #[test]
    fn withheld_notices_fold_by_endpoint_and_reason_in_place() {
        let notice = |id: &str, address: &str| json!({"endpoint": {"id": id, "address": address}, "reason": "its cwd is over 256 bytes"});
        // two endpoints that held one address at different times never share an entry
        let mut model = operated();
        model.withheld(&notice("ep_a", "local/build"));
        model.withheld(&notice("ep_b", "local/build"));
        assert_eq!(model.timeline.len(), 2);
        // one endpoint keeps its entry across a rename, its count going up and its address the latest
        let mut model = operated();
        model.withheld(&notice("ep_w1", "local/w1"));
        model.withheld(&notice("ep_w1", "local/renamed"));
        assert_eq!(model.timeline.len(), 1);
        assert_eq!(
            noted(&model),
            "a permission request of local/renamed waits in its own Claude Code session, not here: its cwd is over 256 bytes (2 times)"
        );
        // a cursor on the notice stays on it as the notice repeats under newer entries
        let mut model = operated();
        model.withheld(&notice("ep_w1", "local/w1"));
        let key = model.timeline.back().unwrap().key;
        model.note("later".into());
        model.cursor = Some((key, 0));
        model.withheld(&notice("ep_w1", "local/w1"));
        assert_eq!(model.cursor, Some((key, 0)));
        assert!(matches!(
            model
                .timeline
                .iter()
                .find(|item| item.key == key)
                .map(|item| &item.entry),
            Some(Entry::Withheld { count: 2, .. })
        ));
        assert!(matches!(
            model.timeline.back().map(|item| &item.entry),
            Some(Entry::Note(note)) if note == "later"
        ));
    }

    #[test]
    fn the_notice_goes_to_the_orchestrators_endpoint_id_alone() {
        let mut model = operated();
        model.member_end(
            &json!({"endpoint": {"id": "ep_lead", "address": "local/lead"}, "reason": "reclaim"}),
        );
        let mut renamed = endpoints();
        renamed["endpoints"][1]["address"] = json!("local/boss");
        model.snapshot(&renamed);
        assert_eq!(
            model.take_notice(),
            Some(("ep_lead".into(), "local/boss".into(), notice("local/lead")))
        );
        assert_eq!(model.take_notice(), None, "once");

        let mut model = operated();
        model.member_end(
            &json!({"endpoint": {"id": "ep_lead", "address": "local/lead"}, "reason": "takeover"}),
        );
        let mut taken = endpoints();
        taken["endpoints"][1]["id"] = json!("ep_new");
        model.snapshot(&taken);
        assert_eq!(model.take_notice(), None, "local/lead is someone else now");
        assert_eq!(
            noted(&model),
            "swarm meta could not tell local/lead that permission prompts no longer show here: its endpoint is not on the relay"
        );
    }

    #[test]
    fn what_an_agent_wrote_is_shown_escaped() {
        assert_eq!(
            visible("ok é\u{202e}\u{200b}\t\n"),
            "ok \\u{00E9}\\u{202E}\\u{200B}\\u{0009}\n"
        );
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
