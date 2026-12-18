use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Arc, Weak};

use serde_json::{Value, json};
use tokio::sync::{Notify, mpsc};

use crate::session::HookOf;

pub type ConnectionId = u64;
#[derive(Clone, Default)]
pub(crate) struct SurfaceSessions {
    pub(crate) ids: HashMap<String, HashSet<String>>,
    pub(crate) counted_wakers: HashSet<String>,
    pub(crate) process_keys: HashMap<String, HashSet<String>>,
    pub(crate) draining: HashSet<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum Mode {
    #[default]
    Unbound,
    Agent,
    Human {
        tty: bool,
    },
    Observer,
    Transient,
    /// an operator client that starts agents and answers their permission prompts (SPEC 6.13)
    Operator,
}

#[derive(Debug, Clone, Default)]
pub struct Connection {
    pub id: ConnectionId,
    pub endpoint: Option<String>,
    /// sender ids this connection held before session repair
    pub(crate) previous_senders: Vec<String>,
    pub mode: Mode,
    pub lineage: Option<String>,
    pub lineage_keys: Vec<String>,
    pub self_keys: Vec<String>,
    pub harness_session: Option<String>,
    pub(crate) report_epoch: Option<i64>,
    pub brief: bool,
    pub(crate) session_hook: bool,
    pub own: bool,
    pub process: Option<String>,
    pub(crate) caller_process: Option<String>,
    pub(crate) caller_key: Option<String>,
    pub(crate) caller_session: Option<String>,
    pub(crate) process_owner: bool,
    pub terminal: bool,
    pub cwd: Option<String>,
    pub closed: Arc<Notify>,
    pub watching: bool,
    pub events: Option<mpsc::UnboundedSender<Value>>,
    /// the endpoint this connection counts as the waker of
    pub waker: Option<String>,
    /// claimed with a grant or a wake ticket: it may give a durable spawn ref
    pub holder: bool,
    /// the wake ticket a broker wake's run bound this connection with
    pub ticket: Option<String>,
    /// input ended, accepted requests are still draining
    pub ended: bool,
    /// the broker's own task process, matched by peer pid at accept
    pub task: bool,
    /// the connection holds its endpoint as a harness session's tool surface, which a newer one of that session supersedes
    pub surface: Option<Surface>,
    /// the frame the connection sends as the broker closes it
    pub farewell: Option<Value>,
}

/// a tool surface: its own id, the harness-instance key and the harness session id it claimed with
#[derive(Debug, Clone, Default)]
pub struct Surface {
    pub instance: String,
    pub process: Option<String>,
    pub harness_session: Option<String>,
}

/// superseded tool surfaces the broker keeps refusing, newest kept
const SUPERSEDED_KEPT: usize = 1024;

impl Connection {
    pub fn bound(&self) -> bool {
        self.mode != Mode::Unbound
    }
    pub fn counts_presence(&self) -> bool {
        self.endpoint.is_some()
            && self.lineage.is_none()
            && matches!(self.mode, Mode::Agent | Mode::Human { .. })
    }
}

/// Every endpoint's address by id, shared copy-on-write: a replica takes it without a copy, and a write that changes nothing copies nothing.
#[derive(Clone, Default)]
pub struct Addresses(Arc<HashMap<String, String>>);

impl std::ops::Deref for Addresses {
    type Target = HashMap<String, String>;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl Addresses {
    pub fn insert(&mut self, id: String, address: String) {
        if self.0.get(&id) != Some(&address) {
            Arc::make_mut(&mut self.0).insert(id, address);
        }
    }

    pub fn remove(&mut self, id: &str) {
        if self.0.contains_key(id) {
            Arc::make_mut(&mut self.0).remove(id);
        }
    }

    pub fn retain(&mut self, keep: impl Fn(&String, &String) -> bool) {
        if !self.0.iter().all(|(id, address)| keep(id, address)) {
            Arc::make_mut(&mut self.0).retain(|id, address| keep(id, address));
        }
    }
}

pub(crate) enum MailWait {
    Inbox(i64),
    Reply(String),
    Stop,
    Inject { prompt_only: bool },
}

#[derive(Clone)]
pub(crate) enum WaitingCall {
    Mail,
    Hook { hook: HookOf, stop: bool },
}

#[derive(Default)]
pub struct Waiters {
    notify: Arc<Notify>,
    polls: Vec<Weak<(ConnectionId, MailWait)>>,
}

#[derive(Default)]
pub struct State {
    pub(crate) hooks: Arc<crate::hooks::HookStats>,
    pub(crate) holder: Arc<crate::core::Holder>,
    pub connections: HashMap<ConnectionId, Connection>,
    /// Skip repeat literal checks only for spellings this broker already verified.
    pub(crate) checked_starts: HashMap<String, String>,
    pub(crate) frozen_sessions: Option<SurfaceSessions>,
    pub(crate) frozen_waits: HashMap<String, Vec<WaitingCall>>,
    pub presence: HashMap<String, usize>,
    pub(crate) human_id: String,
    pub addresses: Addresses,
    pub waiters: HashMap<String, Waiters>,
    ask_recipients: Vec<tokio::sync::watch::Sender<Vec<String>>>,
    pub closing: bool,
    pub stopping: Arc<Notify>,
    pub subagent_titles: VecDeque<(String, String)>,
    pub deferred: Option<(Option<String>, Value)>,
    /// the presence and address last reported to watchers, by endpoint id
    pub known: HashMap<String, (String, String)>,
    /// the instances of superseded tool surfaces, oldest first
    pub superseded: VecDeque<String>,
    pub approvals: std::sync::Mutex<crate::prompts::Approvals>,
    next_id: ConnectionId,
}

impl State {
    pub fn connect(&mut self) -> ConnectionId {
        self.next_id += 1;
        let id = self.next_id;
        self.connections.insert(
            id,
            Connection {
                id,
                ..Connection::default()
            },
        );
        id
    }

    /// a `fleet` notification to one watching connection
    pub fn notify_watcher(&self, conn: ConnectionId, event: Value, at: Option<String>) {
        let mut params = json!({"at": at});
        if let (Some(target), Some(fields)) = (params.as_object_mut(), event.as_object()) {
            target.extend(fields.clone());
        }
        let frame = json!({"jsonrpc": "2.0", "method": "fleet", "params": params});
        if let Some(connection) = self.connections.get(&conn)
            && connection.watching
            && let Some(events) = &connection.events
        {
            let _ = events.send(frame);
        }
    }

    pub fn waiter(&mut self, endpoint: &str) -> Arc<Notify> {
        self.waiters
            .entry(endpoint.to_owned())
            .or_default()
            .notify
            .clone()
    }

    /// The waiting task owns the registration, including on cancellation before it retakes the lock.
    pub(crate) fn mail_waiter(
        &mut self,
        endpoint: &str,
        conn: ConnectionId,
        wait: MailWait,
    ) -> (Arc<Notify>, Arc<(ConnectionId, MailWait)>) {
        let waits = self.waiters.entry(endpoint.to_owned()).or_default();
        waits.polls.retain(|p| p.strong_count() > 0);
        let poll = Arc::new((conn, wait));
        waits.polls.push(Arc::downgrade(&poll));
        (waits.notify.clone(), poll)
    }

    pub(crate) fn mail_waits(
        &self,
        endpoint: &str,
    ) -> impl Iterator<Item = Arc<(ConnectionId, MailWait)>> {
        self.waiters
            .get(endpoint)
            .into_iter()
            .flat_map(|w| w.polls.iter().filter_map(Weak::upgrade))
            .filter(move |p| {
                self.connections
                    .get(&p.0)
                    .is_some_and(|c| !c.ended && c.endpoint.as_deref() == Some(endpoint))
            })
    }

    pub(crate) fn waiting_calls(&self, endpoint: &str) -> impl Iterator<Item = WaitingCall> {
        let frozen = self.frozen_waits.get(endpoint).into_iter().flatten();
        self.mail_waits(endpoint)
            .filter_map(move |poll| {
                let (conn, wait) = poll.as_ref();
                let stop = match wait {
                    MailWait::Inbox(_) | MailWait::Reply(_) => return Some(WaitingCall::Mail),
                    MailWait::Stop => true,
                    MailWait::Inject { .. } => false,
                };
                let c = self.connections.get(conn)?;
                Some(WaitingCall::Hook {
                    hook: HookOf {
                        transient: c.mode == Mode::Transient,
                        process: c.process.clone(),
                        harness_session: c.harness_session.clone(),
                        connection: Some(*conn),
                    },
                    stop,
                })
            })
            .chain(frozen.cloned())
    }

    pub fn wake(&self, endpoint: &str) {
        if let Some(waiter) = self.waiters.get(endpoint) {
            waiter.notify.notify_waiters();
        }
    }

    pub fn bind(&mut self, id: ConnectionId, endpoint: Option<String>, mode: Mode) {
        if let Some(connection) = self.connections.get_mut(&id) {
            connection.endpoint = endpoint;
            connection.mode = mode;
            if connection.counts_presence()
                && let Some(endpoint) = &connection.endpoint
            {
                *self.presence.entry(endpoint.clone()).or_default() += 1;
            }
        }
    }

    /// the tool surfaces connections other than `except` hold `endpoint` with
    pub fn surfaces(&self, endpoint: &str, except: ConnectionId) -> Vec<Surface> {
        self.connections
            .values()
            .filter(|c| c.id != except && c.endpoint.as_deref() == Some(endpoint))
            .filter_map(|c| c.surface.clone())
            .collect()
    }

    /// the endpoints connections hold as tool surfaces of harness instance `process` and harness session `session`
    pub fn holders(&self, process: &str, session: &str) -> Vec<String> {
        self.connections
            .values()
            .filter(|c| {
                c.surface.as_ref().is_some_and(|s| {
                    s.process.as_deref() == Some(process)
                        && s.harness_session.as_deref() == Some(session)
                })
            })
            .filter_map(|c| c.endpoint.clone())
            .collect()
    }

    /// tells the tool surfaces of `process` other than `except` holding `endpoint` (at `address`) that a newer one took it over, closes
    /// them, and refuses their instances from now on
    pub fn supersede(
        &mut self,
        endpoint: &str,
        address: &str,
        process: Option<&str>,
        except: ConnectionId,
    ) {
        let mut retired = Vec::new();
        for connection in self.connections.values_mut() {
            let Some(surface) = &connection.surface else {
                continue;
            };
            if connection.id == except
                || connection.endpoint.as_deref() != Some(endpoint)
                || surface.process.as_deref() != process
            {
                continue;
            }
            retired.push(surface.instance.clone());
            connection.farewell = Some(
                json!({"jsonrpc": "2.0", "method": "superseded", "params": {"endpoint": address}}),
            );
            connection.closed.notify_waiters();
        }
        for instance in retired {
            self.superseded.retain(|v| *v != instance);
            self.superseded.push_back(instance);
        }
        while self.superseded.len() > SUPERSEDED_KEPT {
            self.superseded.pop_front();
        }
    }

    pub fn close_endpoint(&self, endpoint: &str, except: ConnectionId) {
        for connection in self.connections.values() {
            if connection.id != except && connection.endpoint.as_deref() == Some(endpoint) {
                connection.closed.notify_waiters();
            }
        }
    }

    pub(crate) fn surface_sessions(&self) -> SurfaceSessions {
        let mut sessions = SurfaceSessions::default();
        for c in self.connections.values() {
            if c.ended {
                // A draining socket still owes its original row a disconnect.
                if c.counts_presence() {
                    sessions.draining.extend(c.endpoint.iter().cloned());
                }
                sessions.draining.extend(c.waker.iter().cloned());
                continue;
            }
            if !c.counts_presence() || c.mode != Mode::Agent {
                continue;
            }
            if c.waker == c.endpoint {
                sessions.counted_wakers.extend(c.endpoint.iter().cloned());
            }
            if let (Some(id), Some(key)) = (&c.endpoint, &c.caller_key) {
                sessions
                    .process_keys
                    .entry(id.clone())
                    .or_default()
                    .insert(key.clone());
            }
            if let (Some(id), Some(session)) = (
                &c.endpoint,
                c.surface
                    .as_ref()
                    .and_then(|s| s.harness_session.as_ref())
                    .or(c.harness_session.as_ref()),
            ) {
                sessions
                    .ids
                    .entry(id.clone())
                    .or_default()
                    .insert(session.clone());
            }
        }
        sessions
    }

    pub(crate) fn track_ask(
        &mut self,
        recipients: Vec<String>,
    ) -> tokio::sync::watch::Receiver<Vec<String>> {
        let (tx, rx) = tokio::sync::watch::channel(recipients);
        self.ask_recipients.retain(|ask| !ask.is_closed());
        self.ask_recipients.push(tx);
        rx
    }

    pub(crate) fn align_process(&mut self, endpoint: &str, from: &str, process: &str) {
        for c in self.connections.values_mut().filter(|c| {
            c.endpoint.as_deref() == Some(endpoint)
                && c.lineage.is_none()
                && c.process_owner
                && c.process.as_deref() == Some(from)
                && !c.ended
        }) {
            c.process = Some(process.into());
            if let Some(surface) = &mut c.surface {
                surface.process = c.process.clone();
            }
        }
    }

    pub(crate) fn rebind(
        &mut self,
        old: &str,
        id: &str,
        address: String,
        old_epoch: Option<i64>,
        new_epoch: Option<i64>,
    ) {
        self.ask_recipients.retain(|ask| !ask.is_closed());
        for ask in &self.ask_recipients {
            ask.send_modify(|recipients| {
                for recipient in recipients {
                    if recipient.as_str() == old {
                        *recipient = id.to_owned();
                    }
                }
            });
        }
        let mut count = 0;
        for c in self.connections.values_mut() {
            if c.lineage.as_deref().or(c.endpoint.as_deref()) == Some(old) {
                c.previous_senders.push(old.to_owned());
            }
            if c.endpoint.as_deref() == Some(old) {
                c.report_epoch =
                    new_epoch.filter(|_| old_epoch.is_some() && c.report_epoch == old_epoch);
            }
            for binding in [&mut c.endpoint, &mut c.lineage, &mut c.waker] {
                if binding.as_deref() == Some(old) {
                    *binding = Some(id.to_owned());
                }
            }
            if c.endpoint.as_deref() == Some(id) && c.counts_presence() {
                count += 1;
            }
        }
        self.unmember(&[old, id], "repair");
        let prefix = format!("{old} ");
        for (key, _) in &mut self.subagent_titles {
            if let Some(sub) = key.strip_prefix(&prefix) {
                *key = format!("{id} {sub}");
            }
        }
        self.presence.remove(old);
        self.presence.insert(id.to_owned(), count);
        self.addresses.remove(old);
        self.addresses.insert(id.to_owned(), address);
        self.known.remove(old);
        self.known.remove(id);
        if let Some(waiter) = self.waiters.remove(old) {
            waiter.notify.notify_waiters();
        }
        self.wake(id);
    }

    pub fn disconnect(&mut self, id: ConnectionId) -> Option<Connection> {
        let connection = self.connections.remove(&id)?;
        connection.closed.notify_waiters();
        if connection.mode == Mode::Operator {
            self.approvals().drop_operator(id);
        }
        if connection.counts_presence()
            && let Some(endpoint) = &connection.endpoint
        {
            if let Some(count) = self.presence.get_mut(endpoint) {
                *count = count.saturating_sub(1);
            }
            self.wake(endpoint);
        }
        Some(connection)
    }
}
