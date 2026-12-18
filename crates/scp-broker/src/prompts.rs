//! Operators and permission prompts (SPEC 6.13 and 8.11), in broker memory only: they end with the operator's connection or the broker.

use std::collections::{HashMap, HashSet};
use std::sync::{MutexGuard, PoisonError};

use scp_core::protocol::ErrorCode;
use serde_json::{Map, Value, json};
use tokio::sync::oneshot;

use crate::core::{Core, now_ms, text, timestamp};
use crate::proto::RpcError;
use crate::state::{ConnectionId, Mode, State};
use crate::store::Row;

pub const PER_ENDPOINT: usize = 4;
pub const PER_OPERATOR: usize = 32;
pub const PER_BROKER: usize = 64;
/// the largest `tool_input` a prompt shows, encoded
pub const INPUT_BYTES: usize = 65_536;
/// how long a prompt waits for its answer, from when its hook started, inside Claude Code's 600 s hook timeout
pub const WAIT_MS: i64 = 570_000;
/// the longest operator grant: it is read from a session file until a claim spends it
pub const GRANT_TTL_S: i64 = 600;

/// how long a prompt waits: `WAIT_MS`, or with `SCP_TEST_HOOKS=1` a shorter `SCP_TEST_PROMPT_WAIT_MS`
pub fn wait_ms() -> i64 {
    crate::objectives::test_hook("SCP_TEST_PROMPT_WAIT_MS")
        .and_then(|v| v.parse::<i64>().ok())
        .filter(|ms| (1..WAIT_MS).contains(ms))
        .unwrap_or(WAIT_MS)
}

#[derive(Default)]
pub struct Approvals {
    operators: HashMap<ConnectionId, Operator>,
    prompts: HashMap<String, Prompt>,
    /// the endpoints a takeover or an incarnation still being decided would take out of their sets, with why
    retiring: Vec<(String, &'static str)>,
}

#[derive(Default)]
struct Operator {
    /// the token hashes of its start grants no claim has presented yet
    grants: HashSet<String>,
    members: HashSet<String>,
}

struct Prompt {
    operator: ConnectionId,
    endpoint: String,
    ends: i64,
    /// whether the hook call it waits in still runs
    live: Box<dyn Fn() -> bool + Send>,
    answer: oneshot::Sender<bool>,
}

/// a prompt as its hook asks for it: the harness session that must hold a member, and what the operator is shown of the operation
pub struct Ask {
    pub process: String,
    pub session: String,
    pub fields: Map<String, Value>,
    pub ends: i64,
    pub live: Box<dyn Fn() -> bool + Send>,
}

impl Approvals {
    fn member_of(&self, endpoint: &str) -> Option<ConnectionId> {
        self.operators
            .iter()
            .find(|(_, o)| o.members.contains(endpoint))
            .map(|(conn, _)| *conn)
    }

    /// whether `operator` can take one more prompt of `endpoint` under the per-broker, per-operator and per-endpoint bounds
    fn room(&self, operator: ConnectionId, endpoint: &str) -> bool {
        let count = |f: &dyn Fn(&Prompt) -> bool| self.prompts.values().filter(|p| f(p)).count();
        self.prompts.len() < PER_BROKER
            && count(&|p| p.operator == operator) < PER_OPERATOR
            && count(&|p| p.endpoint == endpoint) < PER_ENDPOINT
    }

    /// the operator gone: its tree's approvals end and its prompts are withdrawn, their hooks printing nothing
    pub fn drop_operator(&mut self, conn: ConnectionId) {
        self.operators.remove(&conn);
        self.prompts.retain(|_, p| p.operator != conn);
    }

    /// whether `hash` is a start grant a connected operator minted that no claim presented yet
    pub fn outstanding(&self, hash: &str) -> bool {
        self.operators.values().any(|o| o.grants.contains(hash))
    }
}

fn frame(method: &str, params: Value) -> Value {
    json!({"jsonrpc": "2.0", "method": method, "params": params})
}

impl State {
    pub fn approvals(&self) -> MutexGuard<'_, Approvals> {
        self.approvals
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    fn tell(&self, conn: ConnectionId, method: &str, params: Value) {
        if let Some(events) = self.connections.get(&conn).and_then(|c| c.events.as_ref()) {
            let _ = events.send(frame(method, params));
        }
    }

    pub fn operate(&mut self, conn: ConnectionId) {
        self.bind(conn, None, Mode::Operator);
        self.approvals().operators.insert(conn, Operator::default());
    }

    /// a committed claim on `endpoint`, `kept` when the claim was a resume with the endpoint's token or a wake ticket's, `created_by`
    /// the grant it created and placed the endpoint with, `handed_off` when it also took an older session's handle. The first claim
    /// to present an operator's start grant spends it, telling the operator whether that grant placed the endpoint and, then, joining
    /// the operator's set unless the claim handed off; an endpoint created with a member's grant joins the member's set the same way.
    /// Any other claim of a member's endpoint, but a kept one that presents no start grant, ends its approvals first
    pub fn claimed(
        &self,
        endpoint: &str,
        address: &str,
        created_by: Option<&Row>,
        handed_off: bool,
        presented: Option<&str>,
        kept: bool,
    ) {
        let starter = presented.and_then(|hash| {
            self.approvals()
                .operators
                .iter_mut()
                .find_map(|(conn, o)| o.grants.remove(hash).then_some(*conn))
        });
        let joins = created_by.filter(|_| !handed_off);
        let leaves = joins.is_none() && (!kept || starter.is_some());
        if leaves && self.approvals().member_of(endpoint).is_some() {
            self.unmember(&[endpoint], "reclaim");
        }
        let by = created_by.and_then(|g| text(g, "token_hash"));
        if let Some(conn) = starter {
            let placed = by.is_some() && by == presented;
            let member = placed && !handed_off;
            if member && let Some(operator) = self.approvals().operators.get_mut(&conn) {
                operator.members.insert(endpoint.to_owned());
            }
            let view = json!({"endpoint": {"id": endpoint, "address": address}, "placed": placed, "approvals": member});
            return self.tell(conn, "started", view);
        }
        let mut approvals = self.approvals();
        if let Some(issuer) = joins.and_then(|g| text(g, "issuer"))
            && let Some(conn) = approvals.member_of(issuer)
            && let Some(operator) = approvals.operators.get_mut(&conn)
        {
            operator.members.insert(endpoint.to_owned());
        }
    }

    /// `ids` leave their sets once the takeover or incarnation that retires them commits (`settle`)
    pub fn retire(&self, ids: &[&str], why: &'static str) {
        let mut approvals = self.approvals();
        approvals
            .retiring
            .extend(ids.iter().map(|id| ((*id).to_owned(), why)));
    }

    /// how many retirements wait, for `keep_retiring` after a partial rollback
    pub fn retiring(&self) -> usize {
        self.approvals().retiring.len()
    }

    /// forgets the retirements after the first `count`, which a rolled back step asked for
    pub fn keep_retiring(&self, count: usize) {
        self.approvals().retiring.truncate(count);
    }

    /// what `retire` held: taken out of their sets when the change `committed`, else kept
    pub fn settle(&self, committed: bool) {
        let retiring = std::mem::take(&mut self.approvals().retiring);
        if committed {
            for (id, why) in retiring {
                self.unmember(&[id.as_str()], why);
            }
        }
    }

    /// `ids` leave every operator's set, their operators hear it with `why`, and their prompts are withdrawn
    pub fn unmember(&self, ids: &[&str], why: &str) {
        let mut approvals = self.approvals();
        let mut left = Vec::new();
        for (conn, operator) in approvals.operators.iter_mut() {
            for id in ids {
                if operator.members.remove(*id) {
                    left.push((*conn, (*id).to_owned()));
                }
            }
        }
        let gone: Vec<String> = approvals
            .prompts
            .iter()
            .filter(|(_, p)| ids.contains(&p.endpoint.as_str()))
            .map(|(id, _)| id.clone())
            .collect();
        let ended: Vec<(ConnectionId, String)> = gone
            .into_iter()
            .filter_map(|id| approvals.prompts.remove(&id).map(|p| (p.operator, id)))
            .collect();
        drop(approvals);
        for (conn, id) in ended {
            self.tell(conn, "prompt_end", json!({"id": id, "reason": "withdrawn"}));
        }
        for (conn, id) in left {
            let endpoint = json!({"id": id, "address": self.addresses.get(&id)});
            self.tell(
                conn,
                "member_end",
                json!({"endpoint": endpoint, "reason": why}),
            );
        }
    }

    /// the one endpoint a live tool surface of harness instance `process` and harness session `session` holds, read only
    fn bound(&self, process: &str, session: &str) -> Option<String> {
        let mut held: Vec<String> = self
            .connections
            .values()
            .filter(|c| c.mode == Mode::Agent && !c.ended)
            .filter(|c| {
                c.surface.as_ref().is_some_and(|s| {
                    s.process.as_deref() == Some(process)
                        && s.harness_session.as_deref() == Some(session)
                })
            })
            .filter_map(|c| c.endpoint.clone())
            .collect();
        held.sort();
        held.dedup();
        match held.as_slice() {
            [one] => Some(one.clone()),
            _ => None,
        }
    }

    /// opens a prompt for the member the asking session is bound to, telling its operator; None when it is not one, its operator
    /// is gone or a bound is reached
    pub fn open_prompt(&self, ask: Ask) -> Option<(String, oneshot::Receiver<bool>)> {
        let endpoint = self.bound(&ask.process, &ask.session)?;
        let now = now_ms();
        let mut approvals = self.approvals();
        let operator = approvals.member_of(&endpoint)?;
        if ask.ends <= now || !approvals.room(operator, &endpoint) {
            return None;
        }
        let id = format!("prm_{}", hex::encode(rand::random::<[u8; 8]>()));
        let (answer, waiting) = oneshot::channel();
        approvals.prompts.insert(
            id.clone(),
            Prompt {
                operator,
                endpoint: endpoint.clone(),
                ends: ask.ends,
                live: ask.live,
                answer,
            },
        );
        drop(approvals);
        let mut view = ask.fields;
        view.insert("id".into(), json!(id));
        view.insert(
            "endpoint".into(),
            json!({"id": endpoint, "address": self.addresses.get(&endpoint)}),
        );
        view.insert("created_at".into(), json!(timestamp(now)));
        view.insert("ends_at".into(), json!(timestamp(ask.ends)));
        self.tell(operator, "prompt", json!({"prompt": view}));
        Some((id, waiting))
    }

    /// a permission request of harness session `session` of harness instance `process` that its hook did not offer, `why`: the
    /// operator of the member the session is bound to hears it, as the request waits in the session's own dialog, when the prompt
    /// would otherwise have opened, before `ends`
    pub fn withhold(&self, process: &str, session: &str, why: &str, ends: i64) {
        if ends <= now_ms() {
            return;
        }
        let Some(endpoint) = self.bound(process, session) else {
            return;
        };
        let operator = {
            let approvals = self.approvals();
            approvals
                .member_of(&endpoint)
                .filter(|operator| approvals.room(*operator, &endpoint))
        };
        let Some(operator) = operator else {
            return;
        };
        let endpoint = json!({"id": endpoint, "address": self.addresses.get(&endpoint)});
        self.tell(
            operator,
            "prompt_withheld",
            json!({"endpoint": endpoint, "reason": why}),
        );
    }

    /// the prompt ended unanswered; its operator hears it when it was still open
    pub fn close_prompt(&self, id: &str, reason: &str) {
        let closed = self.approvals().prompts.remove(id);
        if let Some(prompt) = closed {
            self.tell(
                prompt.operator,
                "prompt_end",
                json!({"id": id, "reason": reason}),
            );
        }
    }

    /// settles prompt `id` once, for its own operator only, while its hook call runs, before its deadline and while its endpoint is
    /// still a member
    pub fn answer_prompt(&self, conn: ConnectionId, id: &str, allow: bool) -> Result<(), RpcError> {
        let ended = || {
            RpcError::new(
                ErrorCode::NotFound,
                "no open permission prompt with that id",
            )
        };
        let mut approvals = self.approvals();
        let open = approvals
            .prompts
            .get(id)
            .filter(|p| p.operator == conn)
            .ok_or_else(ended)?;
        let valid = now_ms() < open.ends
            && (open.live)()
            && approvals
                .operators
                .get(&conn)
                .is_some_and(|o| o.members.contains(&open.endpoint));
        let prompt = approvals.prompts.remove(id).ok_or_else(ended)?;
        drop(approvals);
        let delivered = valid && prompt.answer.send(allow).is_ok();
        let reason = if delivered { "answered" } else { "withdrawn" };
        self.tell(conn, "prompt_end", json!({"id": id, "reason": reason}));
        if delivered { Ok(()) } else { Err(ended()) }
    }
}

impl Core {
    /// an operator's hello (SPEC 6.13): alone but for lineage and cwd, announcing local addresses, from no agent's shell
    pub async fn operator_hello(
        &mut self,
        conn: ConnectionId,
        params: &Map<String, Value>,
    ) -> Result<Value, RpcError> {
        if !self.approvals.load(std::sync::atomic::Ordering::SeqCst) {
            return Err(RpcError::invalid_params("this broker serves no operators"));
        }
        if params.get("operator") != Some(&Value::Bool(true)) {
            return Err(RpcError::invalid_params("operator is true"));
        }
        if let Some(key) = params.keys().find(|k| {
            !matches!(
                k.as_str(),
                "protocol" | "operator" | "capabilities" | "lineage" | "cwd"
            )
        }) {
            return Err(RpcError::invalid_params(format!(
                "operator goes alone, with lineage and cwd: not {key}"
            )));
        }
        let local = params
            .get("capabilities")
            .and_then(Value::as_array)
            .is_some_and(|caps| caps.iter().any(|c| c == scp_core::address::LOCAL_ADDRESSES));
        if !local {
            return Err(RpcError::invalid_params(
                "an operator connection announces local_addresses",
            ));
        }
        if self
            .place_lineage(params.get("lineage"), None, None)
            .await?
            .is_some()
        {
            return Err(RpcError::new(
                ErrorCode::Unauthorized,
                "an agent's shell cannot be an operator",
            ));
        }
        self.state.operate(conn);
        Ok(self.hello_result(Value::Null, None))
    }

    /// `grant {name, ttl_s?}` on an operator connection: a single-use grant that places a root named `name`, stored issued by and
    /// under the human, which no other grant can be
    pub async fn operator_grant(
        &self,
        conn: ConnectionId,
        params: &Map<String, Value>,
    ) -> Result<Value, RpcError> {
        if let Some(key) = params
            .keys()
            .find(|k| !matches!(k.as_str(), "name" | "ttl_s"))
        {
            return Err(RpcError::invalid_params(format!(
                "an operator grant takes only name and ttl_s: not {key}"
            )));
        }
        let name = crate::claims::clean_text(params.get("name"), "name", 63)?
            .filter(|v| crate::claims::valid_handle(v))
            .ok_or_else(|| RpcError::invalid_params("name is a valid handle"))?;
        if self.alias_target(&name).await?.is_some() {
            return Err(RpcError::invalid_params(
                "handle is held by another endpoint",
            ));
        }
        let ttl = match params.get("ttl_s") {
            None => GRANT_TTL_S,
            Some(v) => v
                .as_i64()
                .filter(|v| (1..=GRANT_TTL_S).contains(v))
                .ok_or_else(|| {
                    RpcError::invalid_params(format!("ttl_s must be 1 to {GRANT_TTL_S}"))
                })?,
        };
        let human = self.human_id().await?.ok_or_else(RpcError::internal)?;
        let value = crate::claims::token("krt");
        let hash = crate::claims::hash(&value);
        let now = now_ms();
        self.store.all("INSERT INTO grants (token_hash,issuer,under,name,labels,caps,groups,created_at,expires_at) VALUES (?,?,?,?,'{}','[]','[]',?,?)",&[crate::views::opt(Some(&hash)),crate::views::opt(Some(&human)),crate::views::opt(Some(&human)),crate::views::opt(Some(&name)),crate::store::SqlValue::Int(now),crate::store::SqlValue::Int(now + ttl * 1000)]).await?;
        let detail = json!({"by": "local/", "auth": "operator", "target": "local/", "caps": [], "groups": [], "expires_at": timestamp(now + ttl * 1000), "name": name});
        self.audit("scope_grant", Some(&human), None, detail)
            .await?;
        if let Some(operator) = self.state.approvals().operators.get_mut(&conn) {
            operator.grants.insert(hash);
        }
        Ok(
            json!({"token": value, "env": {"SCP_GRANT": value, "SCP_NAME": name, "SCP_ROOT": "1"}, "expires_at": timestamp(now + ttl * 1000)}),
        )
    }

    /// `prompt_answer {id, choice}`: the operator's allow once or deny
    pub fn prompt_answer(
        &self,
        conn: ConnectionId,
        params: &Map<String, Value>,
    ) -> Result<Value, RpcError> {
        if let Some(key) = params
            .keys()
            .find(|k| !matches!(k.as_str(), "id" | "choice"))
        {
            return Err(RpcError::invalid_params(format!(
                "prompt_answer takes id and choice: not {key}"
            )));
        }
        let id = params
            .get("id")
            .and_then(Value::as_str)
            .ok_or_else(|| RpcError::invalid_params("id is a prompt id"))?;
        let allow = match params.get("choice").and_then(Value::as_str) {
            Some("allow") => true,
            Some("deny") => false,
            _ => return Err(RpcError::invalid_params("choice is allow or deny")),
        };
        self.state.answer_prompt(conn, id, allow)?;
        Ok(json!({}))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::Surface;
    use tokio::sync::mpsc;

    struct Fixture {
        state: State,
        notes: mpsc::UnboundedReceiver<Value>,
        operator: ConnectionId,
    }

    fn grant(hash: &str, issuer: &str) -> Row {
        let mut row = Row::default();
        row.insert(
            "token_hash".into(),
            crate::store::SqlValue::Text(hash.into()),
        );
        row.insert("issuer".into(), crate::store::SqlValue::Text(issuer.into()));
        row
    }

    /// an operator whose start grant `g1` created `ep_lead`, whose tool surface holds harness session `s1` of process `p1`
    fn fixture() -> Fixture {
        let mut state = State::default();
        let operator = state.connect();
        let (tx, notes) = mpsc::unbounded_channel();
        state.connections.get_mut(&operator).unwrap().events = Some(tx);
        state.operate(operator);
        state
            .approvals()
            .operators
            .get_mut(&operator)
            .unwrap()
            .grants
            .insert("g1".into());
        let shim = state.connect();
        state.bind(shim, Some("ep_lead".into()), Mode::Agent);
        state.connections.get_mut(&shim).unwrap().surface = Some(Surface {
            instance: "mcp-1".into(),
            process: Some("p1".into()),
            harness_session: Some("s1".into()),
        });
        state
            .addresses
            .insert("ep_lead".into(), "local/lead".into());
        state.claimed(
            "ep_lead",
            "local/lead",
            Some(&grant("g1", "ep_human")),
            false,
            Some("g1"),
            false,
        );
        Fixture {
            state,
            notes,
            operator,
        }
    }

    fn ask(session: &str) -> Ask {
        let mut fields = Map::new();
        fields.insert("tool_name".into(), json!("Bash"));
        Ask {
            process: "p1".into(),
            session: session.into(),
            fields,
            ends: now_ms() + 60_000,
            live: Box::new(|| true),
        }
    }

    fn methods(notes: &mut mpsc::UnboundedReceiver<Value>) -> Vec<String> {
        let mut seen = Vec::new();
        while let Ok(note) = notes.try_recv() {
            seen.push(note["method"].as_str().unwrap_or_default().to_owned());
        }
        seen
    }

    #[test]
    fn a_start_grant_joins_only_the_endpoint_it_created_and_only_once() {
        let mut f = fixture();
        assert_eq!(methods(&mut f.notes), ["started"]);
        assert_eq!(f.state.approvals().member_of("ep_lead"), Some(f.operator));
        f.state.claimed(
            "ep_other",
            "local/other",
            Some(&grant("g1", "ep_human")),
            false,
            Some("g1"),
            false,
        );
        assert_eq!(
            f.state.approvals().member_of("ep_other"),
            None,
            "single use"
        );
        f.state.claimed(
            "ep_w1",
            "local/w1",
            Some(&grant("g2", "ep_lead")),
            false,
            Some("g2"),
            false,
        );
        assert_eq!(
            f.state.approvals().member_of("ep_w1"),
            Some(f.operator),
            "a member's grant"
        );
        f.state.claimed(
            "ep_x",
            "local/x",
            Some(&grant("g3", "ep_human")),
            false,
            Some("g3"),
            false,
        );
        assert_eq!(
            f.state.approvals().member_of("ep_x"),
            None,
            "the human's grant"
        );
        f.state
            .claimed("ep_lead", "local/lead", None, false, None, true);
        assert!(
            f.state.approvals().member_of("ep_lead").is_some(),
            "a ticket or resume keeps it"
        );
        f.state
            .claimed("ep_lead", "local/lead", None, false, Some("g1"), false);
        assert_eq!(
            f.state.approvals().member_of("ep_lead"),
            None,
            "a reclaim ends it"
        );
    }

    #[test]
    fn another_operators_start_grant_on_a_member_takes_it_out_first() {
        let mut f = fixture();
        let (_, waiting) = f.state.open_prompt(ask("s1")).unwrap();
        let other = f.state.connect();
        let (tx, mut heard) = mpsc::unbounded_channel();
        f.state.connections.get_mut(&other).unwrap().events = Some(tx);
        f.state.operate(other);
        f.state
            .approvals()
            .operators
            .get_mut(&other)
            .unwrap()
            .grants
            .insert("g9".into());
        f.state
            .claimed("ep_lead", "local/lead", None, false, Some("g9"), true);
        assert_eq!(f.state.approvals().member_of("ep_lead"), None);
        assert!(waiting.blocking_recv().is_err(), "its prompt was withdrawn");
        assert_eq!(
            methods(&mut f.notes),
            ["started", "prompt", "prompt_end", "member_end"]
        );
        let started = heard.try_recv().unwrap();
        assert_eq!(started["params"]["approvals"], false);
    }

    #[test]
    fn a_session_repair_takes_the_merged_rows_out() {
        let mut f = fixture();
        let (_, waiting) = f.state.open_prompt(ask("s1")).unwrap();
        f.state
            .rebind("ep_lead", "ep_hook", "local/lead".into(), None, None);
        assert_eq!(f.state.approvals().member_of("ep_lead"), None);
        assert_eq!(f.state.approvals().member_of("ep_hook"), None);
        assert!(waiting.blocking_recv().is_err());
        let notes: Vec<Value> = std::iter::from_fn(|| f.notes.try_recv().ok()).collect();
        assert_eq!(notes.last().unwrap()["params"]["reason"], "repair");
    }

    #[test]
    fn a_takeover_takes_members_out_only_once_it_commits() {
        let mut f = fixture();
        let (id, waiting) = f.state.open_prompt(ask("s1")).unwrap();
        f.state.retire(&["ep_lead"], "takeover");
        f.state.settle(false);
        assert!(
            f.state.approvals().member_of("ep_lead").is_some(),
            "rolled back"
        );
        f.state.answer_prompt(f.operator, &id, true).unwrap();
        assert_eq!(waiting.blocking_recv(), Ok(true), "still answerable");
        f.state.retire(&["ep_lead"], "takeover");
        f.state.settle(true);
        assert_eq!(f.state.approvals().member_of("ep_lead"), None);
        let notes: Vec<Value> = std::iter::from_fn(|| f.notes.try_recv().ok()).collect();
        let ended = notes.last().unwrap();
        assert_eq!(ended["method"], "member_end");
        assert_eq!(
            ended["params"],
            json!({"endpoint": {"id": "ep_lead", "address": "local/lead"}, "reason": "takeover"})
        );
    }

    #[test]
    fn a_start_grant_presented_by_a_claim_it_did_not_create_is_spent_without_approvals() {
        let mut state = State::default();
        let operator = state.connect();
        let (tx, mut notes) = mpsc::unbounded_channel();
        state.connections.get_mut(&operator).unwrap().events = Some(tx);
        state.operate(operator);
        state
            .approvals()
            .operators
            .get_mut(&operator)
            .unwrap()
            .grants
            .insert("g1".into());
        state.claimed("ep_old", "local/lead", None, false, Some("g1"), false);
        let started = notes.try_recv().unwrap();
        assert_eq!(
            started["params"],
            json!({"endpoint": {"id": "ep_old", "address": "local/lead"}, "placed": false, "approvals": false})
        );
        assert_eq!(state.approvals().member_of("ep_old"), None);
        state.claimed(
            "ep_new",
            "local/lead",
            Some(&grant("g1", "ep_human")),
            false,
            Some("g1"),
            false,
        );
        assert_eq!(
            state.approvals().member_of("ep_new"),
            None,
            "spent at its first presentation"
        );
    }

    #[test]
    fn a_claim_that_creates_an_endpoint_and_hands_it_off_joins_no_set() {
        let mut f = fixture();
        methods(&mut f.notes);
        f.state
            .approvals()
            .operators
            .get_mut(&f.operator)
            .unwrap()
            .grants
            .insert("g5".into());
        f.state.claimed(
            "ep_fork",
            "local/old",
            Some(&grant("g5", "ep_human")),
            true,
            Some("g5"),
            false,
        );
        let started = f.notes.try_recv().unwrap();
        assert_eq!(
            started["params"],
            json!({"endpoint": {"id": "ep_fork", "address": "local/old"}, "placed": true, "approvals": false})
        );
        f.state.claimed(
            "ep_w1",
            "local/w1",
            Some(&grant("g6", "ep_lead")),
            true,
            Some("g6"),
            false,
        );
        for id in ["ep_fork", "ep_w1"] {
            assert_eq!(f.state.approvals().member_of(id), None, "{id}");
        }
    }

    #[test]
    fn a_withheld_request_of_a_members_session_is_told_to_its_operator_alone() {
        let mut f = fixture();
        let _ = methods(&mut f.notes);
        let ends = now_ms() + 60_000;
        f.state
            .withhold("p1", "s1", "its cwd is over 256 bytes", now_ms() - 1);
        assert!(
            methods(&mut f.notes).is_empty(),
            "past the prompt's deadline no prompt would open"
        );
        f.state
            .withhold("p1", "s1", "its cwd is over 256 bytes", ends);
        let told = f.notes.try_recv().unwrap();
        assert_eq!(told["method"], "prompt_withheld");
        assert_eq!(
            told["params"],
            json!({"endpoint": {"id": "ep_lead", "address": "local/lead"}, "reason": "its cwd is over 256 bytes"})
        );
        let open: Vec<_> = (0..PER_ENDPOINT)
            .map(|_| f.state.open_prompt(ask("s1")).unwrap())
            .collect();
        let _ = methods(&mut f.notes);
        f.state
            .withhold("p1", "s1", "its cwd is over 256 bytes", ends);
        assert!(
            methods(&mut f.notes).is_empty(),
            "a fifth request breaks the per-endpoint bound too"
        );
        drop(open);
        f.state.approvals().prompts.clear();
        f.state
            .withhold("p1", "s2", "its cwd is over 256 bytes", ends);
        f.state.unmember(&["ep_lead"], "takeover");
        let _ = methods(&mut f.notes);
        f.state
            .withhold("p1", "s1", "its cwd is over 256 bytes", ends);
        assert!(
            methods(&mut f.notes).is_empty(),
            "no surface holds s2, and ep_lead is no member any more"
        );
    }

    #[test]
    fn only_its_operator_answers_a_prompt_once_while_it_is_open() {
        let mut f = fixture();
        let (id, waiting) = f.state.open_prompt(ask("s1")).unwrap();
        assert_eq!(methods(&mut f.notes), ["started", "prompt"]);
        let other = f.state.connect();
        f.state.operate(other);
        let code = |r: Result<(), RpcError>| r.unwrap_err().data.unwrap().code;
        assert_eq!(
            code(f.state.answer_prompt(other, &id, true)),
            ErrorCode::NotFound
        );
        f.state.answer_prompt(f.operator, &id, true).unwrap();
        assert_eq!(waiting.blocking_recv(), Ok(true));
        assert_eq!(
            code(f.state.answer_prompt(f.operator, &id, false)),
            ErrorCode::NotFound
        );
        assert_eq!(methods(&mut f.notes), ["prompt_end"]);
    }

    #[test]
    fn an_expired_or_ended_call_or_a_lost_member_cannot_be_answered() {
        let mut f = fixture();
        let mut late = ask("s1");
        late.ends = now_ms() - 1;
        assert!(f.state.open_prompt(late).is_none(), "past its deadline");
        let (id, waiting) = f.state.open_prompt(ask("s1")).unwrap();
        f.state.approvals().prompts.get_mut(&id).unwrap().ends = now_ms() - 1;
        assert!(f.state.answer_prompt(f.operator, &id, true).is_err());
        assert!(waiting.blocking_recv().is_err(), "expired, nothing allowed");
        let mut dead = ask("s1");
        dead.live = Box::new(|| false);
        let (id, waiting) = f.state.open_prompt(dead).unwrap();
        assert!(f.state.answer_prompt(f.operator, &id, true).is_err());
        assert!(waiting.blocking_recv().is_err(), "its hook call ended");
        let (id, waiting) = f.state.open_prompt(ask("s1")).unwrap();
        f.state.unmember(&["ep_lead"], "takeover");
        assert!(f.state.answer_prompt(f.operator, &id, true).is_err());
        assert!(
            waiting.blocking_recv().is_err(),
            "withdrawn with its membership"
        );
        assert!(
            f.state.open_prompt(ask("s1")).is_none(),
            "no longer a member"
        );
        let _ = methods(&mut f.notes);
    }

    #[test]
    fn prompts_need_one_bound_member_with_its_operator_connected_and_are_bounded() {
        let mut f = fixture();
        assert!(
            f.state.open_prompt(ask("s2")).is_none(),
            "no surface holds it"
        );
        let held: Vec<_> = (0..PER_ENDPOINT)
            .map(|_| f.state.open_prompt(ask("s1")).unwrap())
            .collect();
        assert!(f.state.open_prompt(ask("s1")).is_none(), "per endpoint");
        drop(held);
        f.state.approvals().prompts.clear();
        let twin = f.state.connect();
        f.state.bind(twin, Some("ep_twin".into()), Mode::Agent);
        f.state.connections.get_mut(&twin).unwrap().surface = Some(Surface {
            instance: "mcp-2".into(),
            process: Some("p1".into()),
            harness_session: Some("s1".into()),
        });
        assert!(
            f.state.open_prompt(ask("s1")).is_none(),
            "two endpoints hold the session"
        );
        f.state.disconnect(twin);
        let (_, waiting) = f.state.open_prompt(ask("s1")).unwrap();
        f.state.disconnect(f.operator);
        assert!(
            waiting.blocking_recv().is_err(),
            "withdrawn with its operator"
        );
        assert!(
            f.state.open_prompt(ask("s1")).is_none(),
            "approvals ended for the tree"
        );
    }

    /// endpoint `id`, its tool surface on harness session `session` of process `p1`, claimed with grant `by`
    fn member(state: &mut State, id: &str, session: &str, by: &Row, presented: Option<&str>) {
        let conn = state.connect();
        state.bind(conn, Some(id.into()), Mode::Agent);
        state.connections.get_mut(&conn).unwrap().surface = Some(Surface {
            instance: format!("mcp-{id}"),
            process: Some("p1".into()),
            harness_session: Some(session.into()),
        });
        state.addresses.insert(id.into(), format!("local/{id}"));
        state.claimed(
            id,
            &format!("local/{id}"),
            Some(by),
            false,
            presented,
            false,
        );
    }

    #[test]
    fn prompts_are_bounded_per_operator_and_per_broker() {
        let mut f = fixture();
        let mut open = Vec::new();
        for i in 0..8 {
            let worker = format!("ep_a{i}");
            member(
                &mut f.state,
                &worker,
                &format!("a{i}"),
                &grant(&format!("ha{i}"), "ep_lead"),
                None,
            );
            for _ in 0..PER_ENDPOINT {
                open.push(f.state.open_prompt(ask(&format!("a{i}"))).unwrap());
            }
        }
        assert_eq!(open.len(), PER_OPERATOR);
        assert!(f.state.open_prompt(ask("s1")).is_none(), "per operator");
        let second = f.state.connect();
        f.state.operate(second);
        f.state
            .approvals()
            .operators
            .get_mut(&second)
            .unwrap()
            .grants
            .insert("g2".into());
        member(
            &mut f.state,
            "ep_lead2",
            "b",
            &grant("g2", "ep_human"),
            Some("g2"),
        );
        for i in 0..8 {
            let worker = format!("ep_b{i}");
            member(
                &mut f.state,
                &worker,
                &format!("b{i}"),
                &grant(&format!("hb{i}"), "ep_lead2"),
                None,
            );
            for _ in 0..PER_ENDPOINT {
                open.push(f.state.open_prompt(ask(&format!("b{i}"))).unwrap());
            }
        }
        assert_eq!(open.len(), PER_BROKER);
        let third = f.state.connect();
        f.state.operate(third);
        f.state
            .approvals()
            .operators
            .get_mut(&third)
            .unwrap()
            .grants
            .insert("g3".into());
        member(
            &mut f.state,
            "ep_lead3",
            "c",
            &grant("g3", "ep_human"),
            Some("g3"),
        );
        assert!(f.state.open_prompt(ask("c")).is_none(), "per broker");
        let (id, _) = &open[PER_OPERATOR];
        f.state.answer_prompt(second, id, false).unwrap();
        assert!(
            f.state.open_prompt(ask("c")).is_some(),
            "an answer frees a slot"
        );
    }
}
