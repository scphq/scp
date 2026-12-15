//! Global topics `<account>/#<name>` (SPEC section 20), kept in the store's topic tables.
use super::*;
use scp_core::topic;
use scp_relay_store::{
    Idempotency, Machine, Message as StoredMessage, NewDelivery, PairEvent, TopicRecord, TopicSub,
};
use std::collections::{BTreeMap, HashMap, HashSet};
use validation::{no_secret, server_fields};

const METHODS: [&str; 9] = [
    "topic_create",
    "topic_add",
    "topic_open",
    "topic_rm",
    "topics",
    "subscribe",
    "unsubscribe",
    "mute",
    "publish",
];

pub(super) fn topic_method(method: &str) -> bool {
    METHODS.contains(&method)
}

/// A topic as one call reads it: its row, members and subscriptions.
#[derive(Clone, Debug)]
pub(super) struct Topic {
    pub row: TopicRecord,
    pub members: BTreeMap<String, bool>,
    pub subs: BTreeMap<String, TopicSub>,
    /// how many contact subscriptions the topic holds
    pub contacts: usize,
}

impl Topic {
    fn recent(&self) -> Vec<i64> {
        serde_json::from_str(&self.row.recent).unwrap_or_default()
    }
}

fn machine_key(machine: &str) -> String {
    format!("topic_machine:{machine}")
}

/// What a topic call acts as: an agent of this account, or a human with a full login.
pub(super) struct Actor {
    pub endpoint: Endpoint,
    pub tty: bool,
    /// a lineage shell's call, which only narrows
    pub narrow: bool,
}

fn conflict(e: scp_relay_store::StoreError) -> Error {
    match e {
        scp_relay_store::StoreError::Conflict => {
            Error::new("unavailable", "the topic changed meanwhile: try again")
        }
        other => other.into(),
    }
}

/// The machines a broker's bridge holds, whose broker checks scope between its own endpoints.
fn bridged(machines: &[Machine]) -> HashSet<String> {
    machines
        .iter()
        .filter(|m| m.kind == "bridge")
        .map(|m| m.name.clone())
        .collect()
}

impl AccountHub {
    pub(super) async fn topic_load(&self, name: &str) -> Result<Option<Topic>> {
        let Some(row) = self.store.topic(&self.account_id, name).await? else {
            return Ok(None);
        };
        let members = self
            .store
            .topic_members(&self.account_id, &row.id)
            .await?
            .into_iter()
            .collect();
        let subs = self
            .store
            .topic_subs(&self.account_id, &row.id)
            .await?
            .into_iter()
            .map(|s| (s.endpoint.clone(), s))
            .collect();
        let contacts = self
            .store
            .topic_xsubs(&self.account_id, &row.id)
            .await?
            .len();
        Ok(Some(Topic {
            row,
            members,
            subs,
            contacts,
        }))
    }

    async fn topic_write(&self, changes: HubWrite) -> Result<()> {
        self.store
            .hub_write(&self.account_id, changes)
            .await
            .map_err(conflict)
    }

    /// Whether a machine's endpoints take part in topics: the hub's own rows, a client machine, or one whose bridge said `topics`.
    pub(super) async fn topic_machine(&self, machine: &str, machines: &[Machine]) -> Result<bool> {
        if machine.is_empty()
            || machines
                .iter()
                .any(|m| m.name == machine && m.kind == "client")
        {
            return Ok(true);
        }
        Ok(self
            .store
            .state(&self.account_id, &machine_key(machine))
            .await?
            .is_some())
    }

    /// The machines whose subscribers topics reach: this hub's clients and every bridge that declared topics.
    pub(super) async fn topic_capable(&self, machines: &[Machine]) -> Result<HashSet<String>> {
        let keys: Vec<String> = machines
            .iter()
            .filter(|m| m.kind != "client")
            .map(|m| machine_key(&m.name))
            .collect();
        let held = self.store.states(&self.account_id, &keys).await?;
        Ok(machines
            .iter()
            .filter(|m| m.kind == "client" || held.contains_key(&machine_key(&m.name)))
            .map(|m| m.name.clone())
            .chain(std::iter::once(String::new()))
            .collect())
    }

    fn topic_local_in(row: &Endpoint, capable: &HashSet<String>) -> bool {
        matches!(row.kind.as_str(), "agent" | "human")
            && !retired(row)
            && capable.contains(&row.machine)
    }

    pub(super) fn topic_machine_change(machine: &str, topics: bool) -> (String, Option<String>) {
        (machine_key(machine), topics.then(|| "true".to_owned()))
    }

    fn topic_address(&self, name: &str) -> String {
        format!("{}/#{name}", self.account_name())
    }

    fn topic_name(&self, address: &Value) -> Result<String> {
        let text = address.as_str().unwrap_or_default();
        let parsed = topic::parse(text, &[]).ok_or_else(|| invalid("a topic is <org>/#<name>"))?;
        if parsed.org.as_deref() != Some(self.account_name()) {
            return Err(Error::new(
                "not_found",
                &format!("no topic {}", text.trim()),
            ));
        }
        Ok(parsed.name)
    }

    /// The row above `row`: its parent on its machine, else the row its link across machines names.
    fn topic_parent<'a>(row: &Endpoint, rows: &'a [Endpoint]) -> Option<&'a Endpoint> {
        let f = fields(row);
        if let Some(parent) = f["parent_ep"].as_str() {
            return rows
                .iter()
                .find(|r| r.machine == row.machine && r.handle == parent);
        }
        let (machine, handle) = f["parent_addr"].as_str()?.split_once('/')?;
        rows.iter()
            .find(|r| r.machine == machine && r.handle == handle)
    }

    fn topic_below(row: &Endpoint, ancestor: &str, rows: &[Endpoint]) -> bool {
        let mut seen = HashSet::new();
        let mut at = Self::topic_parent(row, rows);
        while let Some(r) = at {
            if !seen.insert(r.id.clone()) || seen.len() > 128 {
                return false;
            }
            if r.id == ancestor {
                return true;
            }
            at = Self::topic_parent(r, rows);
        }
        false
    }

    fn topic_top<'a>(row: &'a Endpoint, rows: &'a [Endpoint]) -> &'a Endpoint {
        let mut seen = HashSet::new();
        let mut at = row;
        while let Some(up) = Self::topic_parent(at, rows) {
            if !seen.insert(up.id.clone()) || seen.len() > 128 {
                break;
            }
            at = up;
        }
        at
    }

    async fn topic_local(&self, row: &Endpoint, machines: &[Machine]) -> Result<bool> {
        Ok(matches!(row.kind.as_str(), "agent" | "human")
            && !retired(row)
            && self.topic_machine(&row.machine, machines).await?)
    }

    fn topic_admits(t: &Topic, row: &Endpoint, rows: &[Endpoint], local: bool) -> bool {
        if !local {
            return false;
        }
        if row.kind == "human"
            || row.id == t.row.owner
            || t.members.contains_key(&row.id)
            || Self::topic_below(row, &t.row.owner, rows)
        {
            return true;
        }
        match t.row.access.as_str() {
            "tree" => rows
                .iter()
                .find(|r| r.id == t.row.owner)
                .is_some_and(|owner| {
                    Self::topic_top(row, rows).id == Self::topic_top(owner, rows).id
                }),
            "org" | "all" => true,
            _ => false,
        }
    }

    fn topic_steward(t: &Topic, me: &Endpoint, rows: &[Endpoint]) -> bool {
        me.kind == "human"
            || me.id == t.row.owner
            || rows
                .iter()
                .find(|r| r.id == t.row.owner)
                .is_some_and(|owner| Self::topic_below(owner, &me.id, rows))
    }

    fn topic_publisher(t: &Topic, row: &Endpoint, rows: &[Endpoint], local: bool) -> bool {
        Self::topic_admits(t, row, rows, local)
            && (t.row.publish != "restricted"
                || Self::topic_steward(t, row, rows)
                || t.members.get(&row.id).copied().unwrap_or(false))
    }

    fn topic_view(
        &self,
        t: &Topic,
        viewer: Option<&Endpoint>,
        rows: &[Endpoint],
        now: i64,
    ) -> Value {
        let owner = rows
            .iter()
            .find(|r| r.id == t.row.owner)
            .map_or_else(|| t.row.owner.clone(), |r| self.address(r));
        let mut view = json!({
            "topic": self.topic_address(&t.row.name),
            "owner": owner,
            "access": t.row.access,
            "publish": t.row.publish,
            "retain": t.row.retain,
            "seq": t.row.seq,
            "subscribers": t.subs.len() + t.contacts,
            "created_at": iso(t.row.created_at),
            "last_at": t.row.last_at.map(iso),
            "rate_1m": t.recent().iter().filter(|at| **at > now - 60_000).count(),
            "subscribed": false,
            "may_publish": viewer.is_some_and(|v| Self::topic_publisher(t, v, rows, true)),
        });
        if let Some(v) = viewer
            && let Some(sub) = t.subs.get(&v.id)
        {
            view["subscribed"] = json!(true);
            view["muted"] = json!(sub.muted);
            view["cursor"] = json!(sub.cursor);
            view["behind"] = json!((t.row.seq - sub.cursor).max(0));
        }
        if viewer.is_none_or(|v| Self::topic_steward(t, v, rows)) {
            view["members"] = json!(
                t.members
                    .iter()
                    .filter_map(|(id, publish)| rows
                        .iter()
                        .find(|r| &r.id == id)
                        .map(|r| json!({"address":self.address(r),"publish":publish})))
                    .collect::<Vec<_>>()
            );
        }
        view
    }

    /// Drops the subscriptions of every topic that a mirror's change of placement ended.
    pub(super) async fn topics_prune(&self) -> Result<()> {
        let topics = self.store.topics(&self.account_id).await?;
        if topics.is_empty() {
            return Ok(());
        }
        let rows = self.endpoints().await?;
        let machines = self.store.machines(&self.account_id).await?;
        let mut changes = HubWrite::default();
        for topic in topics {
            if let Some(mut t) = self.topic_load(&topic.name).await? {
                self.topic_prune(&mut t, &rows, &machines, &mut changes)
                    .await?;
            }
        }
        if !changes.topic_subs.is_empty() {
            self.store.hub_write(&self.account_id, changes).await?;
        }
        Ok(())
    }

    /// The subscriptions the topic no longer admits, muted ones too: removed from `t` and added to `changes`.
    async fn topic_prune(
        &self,
        t: &mut Topic,
        rows: &[Endpoint],
        machines: &[Machine],
        changes: &mut HubWrite,
    ) -> Result<()> {
        let capable = self.topic_capable(machines).await?;
        let by_id: HashMap<&str, &Endpoint> = rows.iter().map(|r| (r.id.as_str(), r)).collect();
        let mut gone = Vec::new();
        for id in t.subs.keys() {
            let keep = by_id.get(id.as_str()).is_some_and(|row| {
                Self::topic_admits(t, row, rows, Self::topic_local_in(row, &capable))
            });
            if !keep {
                gone.push(id.clone());
            }
        }
        for id in gone {
            t.subs.remove(&id);
            changes.topic_subs.push((t.row.id.clone(), id, None));
        }
        Ok(())
    }

    fn topic_retain(&self, v: &Value) -> Result<i64> {
        let n = v
            .as_u64()
            .ok_or_else(|| invalid("retain is a message count"))?;
        if let Some(cap) = self.limits.cap("topicRetainMax")
            && n > cap
        {
            return Err(Error::new(
                "too_large",
                &format!("retain {n} is more than a topic keeps (topicRetainMax {cap})"),
            ));
        }
        Ok(i64::try_from(n).unwrap_or(i64::MAX))
    }

    fn topic_cap(&self, t: &Topic) -> Result<()> {
        if let Some(cap) = self.limits.cap("topicSubscribers")
            && (t.subs.len() + t.contacts) as u64 >= cap
        {
            return Err(Error::new(
                "too_large",
                &format!(
                    "{} has {} subscribers, the most a topic takes (topicSubscribers {cap})",
                    self.topic_address(&t.row.name),
                    t.subs.len()
                ),
            ));
        }
        Ok(())
    }

    /// Whether an audit row with this `detail` is about no topic, or one `viewer` is admitted to or stewards: its writer records the
    /// topic in `detail.topic`.
    pub(super) async fn topic_row_shown(
        &self,
        viewer: &Endpoint,
        detail: &Value,
        rows: &[Endpoint],
        seen: &mut HashMap<String, bool>,
    ) -> Result<bool> {
        let Some(address) = detail["topic"].as_str() else {
            return Ok(true);
        };
        if let Some(&shown) = seen.get(address) {
            return Ok(shown);
        }
        let topic = match self.topic_name(&detail["topic"]) {
            Ok(name) => self.topic_load(&name).await?,
            Err(_) => None,
        };
        let shown = topic.is_some_and(|t| {
            Self::topic_admits(&t, viewer, rows, true) || Self::topic_steward(&t, viewer, rows)
        });
        seen.insert(address.to_owned(), shown);
        Ok(shown)
    }

    /// A topic method other than publish, as the actor.
    pub(super) async fn topic_call(
        &mut self,
        actor: Actor,
        method: &str,
        p: &Value,
    ) -> Result<Value> {
        let rows = self.endpoints().await?;
        let machines = self.store.machines(&self.account_id).await?;
        if !self.topic_local(&actor.endpoint, &machines).await? {
            return Err(invalid(
                "this endpoint is on a machine whose broker does not serve topics",
            ));
        }
        let me = actor.endpoint.clone();
        let now = crate::now_ms();
        if method == "topics" && p.get("topic").is_none_or(Value::is_null) {
            let mut topics = Vec::new();
            for row in self.store.topics(&self.account_id).await? {
                if let Some(t) = self.topic_load(&row.name).await?
                    && (Self::topic_admits(&t, &me, &rows, true)
                        || Self::topic_steward(&t, &me, &rows))
                {
                    topics.push(self.topic_view(&t, Some(&me), &rows, now));
                }
            }
            return Ok(json!({"topics":topics}));
        }
        let name = self.topic_name(&p["topic"])?;
        if method == "topic_create" {
            return self.topic_create(&actor, &name, p, &rows).await;
        }
        if matches!(method, "topic_add" | "topic_open" | "topic_rm")
            && me.kind == "human"
            && !actor.tty
        {
            return Err(Error::new(
                "scope_refused",
                "only the human at a terminal sets caps, grants, groups and admins",
            ));
        }
        let missing = || {
            Error::new(
                "not_found",
                &format!("no topic {}", string(p, "topic").trim()),
            )
        };
        let mut t = self.topic_load(&name).await?.ok_or_else(missing)?;
        if !(Self::topic_admits(&t, &me, &rows, true) || Self::topic_steward(&t, &me, &rows)) {
            return Err(missing());
        }
        let address = self.topic_address(&name);
        let steward = Self::topic_steward(&t, &me, &rows);
        let refused = |message: &str| Error::new("scope_refused", message);
        let topic_id = t.row.id.clone();
        match method {
            "topics" => {
                let mut changes = HubWrite::default();
                self.topic_prune(&mut t, &rows, &machines, &mut changes)
                    .await?;
                if !changes.topic_subs.is_empty() {
                    self.topic_write(changes).await?;
                }
                Ok(json!({"topics":[self.topic_view(&t, Some(&me), &rows, now)]}))
            }
            "topic_open" => {
                if !steward {
                    return Err(refused(&format!(
                        "only {address}'s owner, its ancestors or the human change it"
                    )));
                }
                if p.get("to").is_none() && p.get("publish").is_none() && p.get("retain").is_none()
                {
                    return Err(invalid("topic_open takes to, publish or retain"));
                }
                let access = match p.get("to") {
                    None => t.row.access.clone(),
                    Some(v) => topic::access(v.as_str().unwrap_or_default())
                        .ok_or_else(|| invalid("a topic opens to private, tree, org or all"))?,
                };
                if access.starts_with("group:") {
                    return Err(invalid(
                        "a global topic opens to no group: groups are per machine",
                    ));
                }
                let publish = match p.get("publish") {
                    None => t.row.publish.clone(),
                    Some(v) => publish_mode(v)?,
                };
                let retain = match p.get("retain") {
                    None => t.row.retain,
                    Some(v) => self.topic_retain(v)?,
                };
                let widens = !topic::narrows(&t.row.access, &access)
                    || (publish == "subscribers" && t.row.publish == "restricted");
                if widens && actor.narrow {
                    return Err(refused("a narrow-only actor only narrows a topic"));
                }
                let seq = t.row.seq;
                t.row.access = access;
                t.row.publish = publish;
                t.row.retain = retain;
                let mut changes = audit_change(
                    "topic_open",
                    &me.id,
                    &topic_id,
                    json!({"topic":address,"access":t.row.access,"publish":t.row.publish,"retain":t.row.retain}),
                );
                self.topic_prune(&mut t, &rows, &machines, &mut changes)
                    .await?;
                if t.row.access != "all" {
                    for x in self.store.topic_xsubs(&self.account_id, &topic_id).await? {
                        changes
                            .topic_xsubs
                            .push((topic_id.clone(), x.peer_account, x.peer, None));
                    }
                }
                changes
                    .topic_retain_floor
                    .push((topic_id.clone(), seq - retain));
                changes.topics.push((t.row.clone(), Some(seq)));
                let view = self.topic_view(&t, Some(&me), &rows, now);
                self.topic_write(changes).await?;
                Ok(view)
            }
            "topic_rm" => {
                if !steward {
                    return Err(refused(&format!(
                        "only {address}'s owner, its ancestors or the human remove it"
                    )));
                }
                let mut changes =
                    audit_change("topic_rm", &me.id, &topic_id, json!({"topic":address}));
                changes.remove_topics.push(topic_id);
                self.topic_write(changes).await?;
                Ok(json!({"removed":address}))
            }
            "topic_add" => {
                let target = self
                    .resolve(&p["endpoint"], &me.machine, &rows)
                    .ok()
                    .filter(|e| e.kind == "agent")
                    .cloned()
                    .ok_or_else(|| Error::new("not_found", "no endpoint at address"))?;
                if !self.topic_local(&target, &machines).await? {
                    return Err(Error::new("not_found", "no endpoint at address"));
                }
                for k in ["publish", "subscribe", "remove"] {
                    if p.get(k).is_some_and(|v| !v.is_boolean()) {
                        return Err(invalid(&format!("{k} is true or false")));
                    }
                }
                let below = me.kind == "human" || Self::topic_below(&target, &me.id, &rows);
                let mut changes = audit_change(
                    "topic_add",
                    &me.id,
                    &topic_id,
                    json!({"topic":address,"endpoint":self.address(&target)}),
                );
                if p["remove"] == true {
                    if !steward && !below {
                        return Err(refused(
                            "only the topic's owner, its ancestors or an ancestor of the endpoint removes it",
                        ));
                    }
                    t.members.remove(&target.id);
                    changes
                        .topic_members
                        .push((topic_id.clone(), target.id.clone(), None));
                    if !Self::topic_admits(&t, &target, &rows, true) {
                        t.subs.remove(&target.id);
                        changes
                            .topic_subs
                            .push((topic_id.clone(), target.id.clone(), None));
                    }
                } else {
                    if !below {
                        return Err(refused(
                            "the endpoint is not below you: an agent adds only the agents it spawned and their descendants",
                        ));
                    }
                    if !Self::topic_admits(&t, &target, &rows, true) && (!steward || actor.narrow) {
                        return Err(refused(
                            "the endpoint is outside the topic's access: only its owner or the owner's ancestors admit it",
                        ));
                    }
                    if p["publish"] == true && (!steward || actor.narrow) {
                        return Err(refused(
                            "only the topic's owner or the owner's ancestors let a member publish",
                        ));
                    }
                    let publish = match p.get("publish") {
                        None => t.members.get(&target.id).copied().unwrap_or(false),
                        Some(v) => v == true,
                    };
                    t.members.insert(target.id.clone(), publish);
                    changes.topic_members.push((
                        topic_id.clone(),
                        target.id.clone(),
                        Some(publish),
                    ));
                    if p["subscribe"] != false && !t.subs.contains_key(&target.id) {
                        self.topic_cap(&t)?;
                        let sub = TopicSub {
                            endpoint: target.id.clone(),
                            cursor: t.row.seq,
                            muted: false,
                            at: now,
                        };
                        t.subs.insert(target.id.clone(), sub.clone());
                        changes
                            .topic_subs
                            .push((topic_id.clone(), target.id.clone(), Some(sub)));
                    }
                }
                let view = self.topic_view(&t, Some(&me), &rows, now);
                self.topic_write(changes).await?;
                Ok(view)
            }
            "subscribe" => {
                if !Self::topic_admits(&t, &me, &rows, true) {
                    return Err(missing());
                }
                let replay = p.get("replay");
                if replay.is_some_and(|r| !r.is_boolean() && !r.as_u64().is_some_and(|n| n >= 1)) {
                    return Err(invalid("replay is true or a message count"));
                }
                let mut changes = HubWrite::default();
                self.topic_prune(&mut t, &rows, &machines, &mut changes)
                    .await?;
                let held = t.subs.get(&me.id).cloned();
                if held.is_none() {
                    self.topic_cap(&t)?;
                }
                let cursor = held.as_ref().map_or(t.row.seq, |s| s.cursor);
                let after = match replay {
                    None | Some(Value::Bool(false)) => None,
                    Some(Value::Bool(true)) => Some(if held.is_none() { 0 } else { cursor }),
                    Some(v) => Some(
                        (t.row.seq - i64::try_from(v.as_u64().unwrap_or(0)).unwrap_or(i64::MAX))
                            .max(0),
                    ),
                };
                let next = if after.is_some() { t.row.seq } else { cursor };
                let sub = TopicSub {
                    endpoint: me.id.clone(),
                    cursor: next,
                    muted: held.as_ref().is_some_and(|s| s.muted),
                    at: held.as_ref().map_or(now, |s| s.at),
                };
                changes
                    .topic_subs
                    .push((topic_id.clone(), me.id.clone(), Some(sub)));
                let deliveries = match after {
                    Some(after) => {
                        self.topic_replay(&t, &me, after, &rows, &machines, changes)
                            .await?
                    }
                    None => {
                        self.topic_write(changes).await?;
                        Vec::new()
                    }
                };
                let replayed = deliveries.len();
                self.push(&deliveries).await?;
                Ok(json!({"topic":address,"cursor":next,"replayed":replayed}))
            }
            "unsubscribe" => {
                let had = t.subs.contains_key(&me.id);
                if had {
                    self.topic_write(HubWrite {
                        topic_subs: vec![(topic_id, me.id.clone(), None)],
                        ..HubWrite::default()
                    })
                    .await?;
                }
                Ok(json!({"unsubscribed":had}))
            }
            "mute" => {
                let muted = p["muted"]
                    .as_bool()
                    .ok_or_else(|| invalid("muted is true or false"))?;
                let mut sub = t
                    .subs
                    .get(&me.id)
                    .cloned()
                    .ok_or_else(|| invalid(&format!("you are not subscribed to {address}")))?;
                sub.muted = muted;
                self.topic_write(HubWrite {
                    topic_subs: vec![(topic_id, me.id.clone(), Some(sub))],
                    ..HubWrite::default()
                })
                .await?;
                Ok(json!({"topic":address,"muted":muted}))
            }
            _ => Err(Error::new("method_not_found", "no method")),
        }
    }

    async fn topic_create(
        &mut self,
        actor: &Actor,
        name: &str,
        p: &Value,
        rows: &[Endpoint],
    ) -> Result<Value> {
        let me = &actor.endpoint;
        if me.kind == "human" && !actor.tty {
            return Err(Error::new(
                "scope_refused",
                "only the human at a terminal sets caps, grants, groups and admins",
            ));
        }
        let access = match p.get("open") {
            None | Some(Value::Bool(false)) => "private".to_owned(),
            Some(Value::Bool(true)) => "all".to_owned(),
            Some(v) => topic::access(v.as_str().unwrap_or_default())
                .ok_or_else(|| invalid("a topic opens to private, tree, org or all"))?,
        };
        if access.starts_with("group:") {
            return Err(invalid(
                "a global topic opens to no group: groups are per machine",
            ));
        }
        let publish = match p.get("publish") {
            None => "subscribers".to_owned(),
            Some(v) => publish_mode(v)?,
        };
        let retain = match p.get("retain") {
            None => 0,
            Some(v) => self.topic_retain(v)?,
        };
        if p.get("subscribe").is_some_and(|v| !v.is_boolean()) {
            return Err(invalid("subscribe is true or false"));
        }
        if access != "private" && actor.narrow {
            return Err(Error::new(
                "scope_refused",
                "a narrow-only actor creates only private topics",
            ));
        }
        let address = self.topic_address(name);
        if self.store.topic(&self.account_id, name).await?.is_some() {
            return Err(invalid(&format!(
                "topic {address} exists; pick another name"
            )));
        }
        let count = self.store.topics(&self.account_id).await?.len();
        if let Some(cap) = self.limits.cap("topicsMax")
            && count as u64 >= cap
        {
            return Err(Error::new(
                "too_large",
                &format!("{count} topics exist, the most this relay keeps (topicsMax {cap})"),
            ));
        }
        let now = crate::now_ms();
        let row = TopicRecord {
            id: validation::new_id("top_"),
            name: name.to_owned(),
            owner: me.id.clone(),
            access,
            publish,
            retain,
            seq: 0,
            created_at: now,
            last_at: None,
            recent: "[]".into(),
        };
        let mut t = Topic {
            row: row.clone(),
            members: BTreeMap::new(),
            subs: BTreeMap::new(),
            contacts: 0,
        };
        let mut changes = audit_change(
            "topic_create",
            &me.id,
            &row.id,
            json!({"topic":address,"access":row.access,"publish":row.publish,"retain":row.retain}),
        );
        changes.topics.push((row.clone(), None));
        if p["subscribe"] != false {
            let sub = TopicSub {
                endpoint: me.id.clone(),
                cursor: 0,
                muted: false,
                at: now,
            };
            t.subs.insert(me.id.clone(), sub.clone());
            changes
                .topic_subs
                .push((row.id.clone(), me.id.clone(), Some(sub)));
        }
        self.topic_write(changes).await.map_err(|e| {
            if e.code == "unavailable" {
                invalid(&format!("topic {address} exists; pick another name"))
            } else {
                e
            }
        })?;
        Ok(self.topic_view(&t, Some(me), rows, now))
    }

    /// Delivers the retained messages past `after` that `row` lacks, through the publisher's scope and the per-recipient checks.
    /// With the judge on, nothing is replayed: a retained message was judged only for the audience it had.
    async fn topic_replay(
        &self,
        t: &Topic,
        row: &Endpoint,
        after: i64,
        rows: &[Endpoint],
        machines: &[Machine],
        mut changes: HubWrite,
    ) -> Result<Vec<scp_relay_store::Delivery>> {
        let now = crate::now_ms();
        if self.judging().await? {
            self.topic_write(changes).await?;
            return Ok(Vec::new());
        }
        let bridges = bridged(machines);
        let mut planned = Vec::new();
        let all = self.sender_pairs(&row.id, now - 3_600_000).await?;
        for (seq, id) in self
            .store
            .topic_retained(&self.account_id, &t.row.id)
            .await?
        {
            if seq <= after {
                continue;
            }
            let Some(message) = self.store.message(&self.account_id, &id).await? else {
                continue;
            };
            if message.expires_at <= now || message.from_ep == row.id {
                continue;
            }
            let Some(sender) = rows.iter().find(|r| r.id == message.from_ep) else {
                continue;
            };
            let verified = sender.kind == "human"
                && serde_json::from_str::<Value>(&message.envelope)
                    .is_ok_and(|e| e["from"]["claims"]["tty"] == true);
            if !topic_scope(sender, row, rows, verified, &bridges) {
                continue;
            }
            if self
                .store
                .message_deliveries(&self.account_id, &id)
                .await?
                .iter()
                .any(|d| d.endpoint == row.id)
            {
                continue;
            }
            let mut pairs: Vec<scp_relay_store::PairEvent> = all.clone();
            pairs.extend(changes.pairs.iter().map(|(e, _)| e.clone()));
            match self.recipient_refusal(sender, row, &pairs, now).await? {
                Some(code) if code == "inbox_full" => break,
                Some(_) => continue,
                None => {}
            }
            if self
                .store
                .open_delivery_count(&self.account_id, &row.id, now)
                .await?
                + planned.len() as i64
                >= 1000
            {
                break;
            }
            planned.push((
                id.clone(),
                vec![NewDelivery {
                    endpoint: row.id.clone(),
                    expires_at: message.expires_at,
                    state: "{}".into(),
                }],
            ));
            changes.pairs.push((
                PairEvent {
                    from_ep: sender.id.clone(),
                    to_ep: row.id.clone(),
                    at: now,
                },
                false,
            ));
        }
        self.store
            .add_deliveries_many(&self.account_id, planned, changes)
            .await
            .map_err(conflict)
    }

    /// The subscribers a publish from `from` reaches now, as a judge reads them.
    pub(super) async fn topic_audience(
        &self,
        from: &Endpoint,
        to: &Value,
        rows: &[Endpoint],
        verified: bool,
    ) -> Result<Vec<Endpoint>> {
        let name = self.topic_name(to)?;
        let t = self
            .topic_load(&name)
            .await?
            .ok_or_else(|| Error::new("not_found", "no topic"))?;
        let bridges = bridged(&self.store.machines(&self.account_id).await?);
        Ok(t.subs
            .values()
            .filter(|s| !s.muted && s.endpoint != from.id)
            .filter_map(|s| rows.iter().find(|r| r.id == s.endpoint))
            .filter(|row| topic_scope(from, row, rows, verified, &bridges))
            .cloned()
            .collect())
    }

    /// One message to every unmuted subscriber but the publisher, with the send's checks once and the per-recipient ones per subscriber.
    pub(super) async fn publish(
        &mut self,
        c: &Connection,
        from: &str,
        p: &Value,
        floor: u64,
    ) -> Result<Value> {
        server_fields(p)?;
        for k in ["reply_to", "require_reply", "live"] {
            if p.get(k).is_some() {
                return Err(invalid(&format!("{k} goes only on a send")));
            }
        }
        if p.get("attachments").is_some() {
            return Err(invalid("a global topic takes no attachments"));
        }
        let rows = self.endpoints().await?;
        let machines = self.store.machines(&self.account_id).await?;
        let bridges = bridged(&machines);
        let sender = rows
            .iter()
            .find(|e| e.id == from)
            .cloned()
            .ok_or_else(|| Error::new("not_found", "no sender"))?;
        let name = self.topic_name(&p["to"])?;
        let address = self.topic_address(&name);
        let missing = || Error::new("not_found", &format!("no topic {address}"));
        let mut t = self.topic_load(&name).await?.ok_or_else(missing)?;
        let local = self.topic_local(&sender, &machines).await?;
        if !Self::topic_publisher(&t, &sender, &rows, local) {
            if !Self::topic_admits(&t, &sender, &rows, local) {
                return Err(missing());
            }
            return Err(Error::new(
                "scope_refused",
                &format!(
                    "{address} is publish-restricted: only its owner, the owner's ancestors and members added with publish post to it"
                ),
            ));
        }
        let body = p["body"]
            .as_str()
            .ok_or_else(|| invalid("body must be a string"))?;
        let most = scp_core::protocol::LIMITS.body_bytes;
        if body.len() as u64 > most {
            return Err(Error::new(
                "too_large",
                &format!("body exceeds {most} bytes"),
            ));
        }
        no_secret(body)?;
        let kind = p
            .get("kind")
            .map_or(Some("message"), Value::as_str)
            .filter(|k| matches!(*k, "message" | "request" | "status"))
            .ok_or_else(|| invalid("a publish is a message, request or status"))?;
        let data_class = p
            .get("data_class")
            .map_or(Some("public"), Value::as_str)
            .filter(|d| matches!(*d, "public" | "private"))
            .ok_or_else(|| invalid("data_class must be public or private"))?;
        let ttl = match p.get("ttl_s") {
            None => 604_800,
            Some(v) => v
                .as_i64()
                .filter(|n| *n > 0 && *n <= 2_592_000)
                .ok_or_else(|| invalid("ttl_s must be 1 to 2592000"))?,
        };
        let mime = text(p.get("mime"), "mime", 64)?
            .as_str()
            .unwrap_or("text/markdown")
            .to_owned();
        let client_id = text(p.get("client_id"), "client_id", 128)?
            .as_str()
            .unwrap_or("")
            .to_owned();
        let requested = text(p.get("thread"), "thread", 64)?;
        let now = crate::now_ms();
        let payload = crate::hash(
            &json!([
                format!("topic:{}", t.row.id),
                body,
                kind,
                requested,
                data_class,
                mime,
                ttl
            ])
            .to_string(),
        );
        if !client_id.is_empty()
            && let Some(seen) = self
                .store
                .idempotency(&self.account_id, from, &client_id)
                .await?
            && seen.created_at >= now - 86_400_000
        {
            if seen.payload_hash != payload {
                return Err(invalid(
                    "client_id was already used for a different message",
                ));
            }
            let mut result: Value = serde_json::from_str(&seen.result)
                .map_err(|_| Error::new("unavailable", "invalid stored result"))?;
            if let Some(object) = result.as_object_mut()
                && let Some(at) = object.remove("pending_at").and_then(|v| v.as_i64())
            {
                let waiting = object
                    .remove("pending_contacts")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(0);
                if at > now - 600_000 {
                    return Err(Error::rate(
                        &format!(
                            "the publish under client_id {client_id} is still reaching subscribers of other accounts"
                        ),
                        1,
                    ));
                }
                let refused = object.get("refused").and_then(Value::as_u64).unwrap_or(0);
                object.insert("refused".into(), json!(refused + waiting));
            }
            result["duplicate"] = json!(true);
            return Ok(result);
        }
        let sf = fields(&sender);
        let causal = if sf["received_at"]
            .as_i64()
            .is_some_and(|at| at >= now - 120_000)
        {
            sf["received_hop"].as_u64().unwrap_or(0).saturating_add(1)
        } else {
            0
        };
        let hop = floor.max(causal);
        if let Some(limit) = self.limits.cap("hopMax")
            && hop > limit
        {
            return Err(Error::new(
                "loop_guard",
                &format!("message exceeds the hop limit of {limit}"),
            ));
        }
        let thread = requested
            .as_str()
            .map_or_else(|| validation::new_id("thr_"), str::to_owned);
        if requested.is_string()
            && !self
                .store
                .messages(&self.account_id, Some(&thread), 0, 1)
                .await?
                .is_empty()
            && !self
                .store
                .thread_member(&self.account_id, &thread, from)
                .await?
        {
            return Err(Error::new("not_found", "no thread to continue"));
        }
        self.send_guards(&sender, &[], &thread, None, kind, now)
            .await?;
        if sender.kind == "agent" {
            let tree = if self.limits.cap("treePerMinute").is_some()
                || self.limits.cap("treePerHour").is_some()
            {
                self.store
                    .pairs(&self.account_id, None, None, now - 3_600_000, false)
                    .await?
            } else {
                Vec::new()
            };
            self.tree_guard(&sender, 1, &tree, now).await?;
        }
        let mut recent = t.recent();
        recent.retain(|at| *at > now - 60_000);
        if let Some(limit) = self.limits.cap("topicPerMinute")
            && recent.len() as u64 >= limit
        {
            let first = recent.first().copied().unwrap_or(now);
            return Err(Error::rate(
                &format!("{limit} messages to {address} in 60 s"),
                (first + 60_000 - now + 999) / 1000,
            ));
        }
        let verified = sender.kind == "human" && c.tty;
        let mut changes = HubWrite::default();
        self.topic_prune(&mut t, &rows, &machines, &mut changes)
            .await?;
        let all = self.sender_pairs(from, now - 3_600_000).await?;
        let mut accepted = Vec::new();
        let mut refusals = Vec::new();
        let by_id: HashMap<&str, &Endpoint> = rows.iter().map(|r| (r.id.as_str(), r)).collect();
        let mut reachable = Vec::new();
        for sub in t.subs.values() {
            if sub.muted || sub.endpoint == from {
                continue;
            }
            let Some(row) = by_id.get(sub.endpoint.as_str()).copied() else {
                continue;
            };
            if !topic_scope(&sender, row, &rows, verified, &bridges) {
                refusals.push((row.clone(), "not_found".to_owned()));
            } else if self.audience.as_ref().is_some_and(|a| !a.contains(&row.id)) {
                refusals.push((row.clone(), "judge_refused".to_owned()));
            } else {
                reachable.push(row);
            }
        }
        let verdicts = self
            .recipient_refusals(&sender, &reachable, &all, now)
            .await?;
        for (row, verdict) in reachable.into_iter().zip(verdicts) {
            match verdict {
                Some(code) => refusals.push((row.clone(), code)),
                None => accepted.push(row.clone()),
            }
        }
        let id = validation::new_id("msg_");
        let expires = c.delivery_expiry(now + ttl * 1000);
        let read_seq = t.row.seq;
        let seq = read_seq + 1;
        recent.push(now);
        t.row.seq = seq;
        t.row.last_at = Some(now);
        t.row.recent = json!(recent).to_string();
        changes.topics.push((t.row.clone(), Some(read_seq)));
        let moved: Vec<String> = accepted
            .iter()
            .map(|e| e.id.clone())
            .chain(t.subs.contains_key(from).then(|| from.to_owned()))
            .collect();
        changes.topic_cursors.push((t.row.id.clone(), seq, moved));
        if t.contacts > 0 {
            changes.topic_xcursors.push((t.row.id.clone(), seq));
        }
        if t.row.retain > 0 {
            changes
                .topic_retained
                .push((t.row.id.clone(), seq, id.clone()));
            changes
                .topic_retain_floor
                .push((t.row.id.clone(), seq - t.row.retain));
        }
        let auth = sf["auth"].as_str().unwrap_or("account");
        let mut claims = json!({"harness":sf["harness"],"model":sf["model"]});
        if sender.kind == "human" {
            claims["tty"] = json!(c.tty);
        }
        let mut envelope = json!({"id":id,"thread":thread,"reply_to":null,"kind":kind,"from":{"address":self.address(&sender),"endpoint":from,"user":self.account_name(),"auth":auth,"claims":claims,"machine":sender.machine},"to":address,"body":{"text":body,"mime":mime},"data_class":data_class,"attachments":[],"hop":hop,"created_at":iso(now),"expires_at":iso(expires),"via":address});
        if sender.machine.is_empty()
            && let Some(f) = envelope["from"].as_object_mut()
        {
            f.remove("machine");
        }
        if sender.kind == "human" && !sender.machine.is_empty() && c.tty {
            envelope["from"]["human"] = json!(true);
        }
        let queued = accepted
            .iter()
            .filter(|e| {
                matches!(
                    fields(e)["presence"].as_str(),
                    Some("offline" | "hibernated")
                )
            })
            .count();
        let named: Vec<Value> = refusals
            .iter()
            .filter(|(row, _)| {
                verified
                    || (sender.kind == "agent" && scope::allowed(row, &sender, &rows, false, false))
            })
            .map(|(row, code)| json!({"address":self.address(row),"code":code}))
            .collect();
        let mut result = json!({"id":id,"thread":thread,"hop":hop,"topic":address,"seq":seq,"reached":accepted.len()-queued,"queued":queued,"refused":refusals.len()});
        if !named.is_empty() {
            result["refusals"] = json!(named);
        }
        for e in &accepted {
            changes.pairs.push((
                PairEvent {
                    from_ep: from.into(),
                    to_ep: e.id.clone(),
                    at: now,
                },
                false,
            ));
        }
        changes
            .states
            .extend(self.ping_pong(&sender, &accepted, now).await?);
        let agents = accepted.iter().filter(|e| e.kind != "human").count();
        changes
            .states
            .extend(self.tree_published(&sender, agents, now).await?);
        let codes: Vec<&str> = refusals
            .iter()
            .map(|(_, c)| c.as_str())
            .collect::<HashSet<_>>()
            .into_iter()
            .collect();
        changes.events.push(super::audit(
            "publish",
            Some(from),
            Some(&id),
            json!({"topic":address,"kind":kind,"hop":hop,"thread":thread,"bytes":body.len(),"data_class":data_class,"reached":accepted.len()-queued,"queued":queued,"refused":refusals.len(),"codes":codes}),
        ));
        let waiting = if t.row.access == "all" && !client_id.is_empty() {
            self.store
                .topic_xsubs(&self.account_id, &t.row.id)
                .await?
                .iter()
                .filter(|x| !x.muted)
                .count()
        } else {
            0
        };
        c.stage_release(&mut changes, &mut result, waiting > 0)?;
        let idem = (!client_id.is_empty()).then(|| {
            let mut stored = result.clone();
            if waiting > 0 {
                stored["pending_at"] = json!(now);
                stored["pending_contacts"] = json!(waiting);
            }
            Idempotency {
                from_ep: from.into(),
                client_id: client_id.clone(),
                payload_hash: payload,
                result: stored.to_string(),
                created_at: now,
            }
        });
        let deliveries = self
            .store
            .route_message(
                &self.account_id,
                StoredMessage {
                    id: id.clone(),
                    thread: thread.clone(),
                    reply_to: None,
                    kind: kind.into(),
                    from_ep: from.into(),
                    to_addr: address.clone(),
                    created_at: now,
                    expires_at: expires,
                    envelope: envelope.to_string(),
                },
                accepted
                    .iter()
                    .map(|e| NewDelivery {
                        endpoint: e.id.clone(),
                        expires_at: expires,
                        state: "{}".into(),
                    })
                    .collect(),
                idem,
                changes,
            )
            .await
            .map_err(conflict)?;
        self.observe(from, now);
        for e in &accepted {
            self.observe(&e.id, now);
        }
        c.after_delivery(self.surface().await)?;
        c.after_delivery(self.push(&deliveries).await)?;
        self.fleet(json!({"type":"message","id":id,"thread":thread,"kind":kind,"from":self.address(&sender),"to":accepted.iter().map(|e|self.address(e)).collect::<Vec<_>>(),"hop":hop}));
        self.topic_fanout = match self
            .topic_contacts(&sender, &t.row, &envelope, p, expires)
            .await
        {
            Ok(fanout) => fanout,
            Err(_) if c.release.is_some() => {
                tracing::warn!("contact subscriptions unavailable after hold release");
                result["refused"] = json!(refusals.len() + waiting);
                None
            }
            Err(error) => return Err(error),
        };
        Ok(result)
    }

    /// A call on a contact account's topic: the sender this connection acts as, checked here, then the step that reaches that account.
    pub(super) async fn topic_step(
        &mut self,
        request: obj::Request<'_>,
        conn: &Connection,
        method: &str,
        p: &Value,
    ) -> Result<Option<xacct::Dispatch>> {
        if method != "topic_forward" && !topic_method(method) {
            return Ok(None);
        }
        let rows = self.endpoints().await?;
        let (sender, method, params) = if conn.role == "bridge" && method == "topic_forward" {
            let from = string(p, "from");
            let Some(sender) = rows
                .iter()
                .find(|e| e.machine == conn.machine && e.handle == from && e.token_hash.is_none())
            else {
                return Ok(None);
            };
            (
                sender.clone(),
                string(p, "method").to_owned(),
                p["params"].clone(),
            )
        } else if conn.role != "bridge" && !conn.endpoint.is_empty() && topic_method(method) {
            let Some(sender) = rows.iter().find(|e| e.id == conn.endpoint) else {
                return Ok(None);
            };
            (sender.clone(), method.to_owned(), p.clone())
        } else {
            return Ok(None);
        };
        let name = params["topic"]
            .as_str()
            .map(|t| t.rsplit_once('#').map_or(t, |(_, n)| n))
            .unwrap_or_default();
        if self.obj_served() && name.starts_with("obj.") {
            if !matches!(method.as_str(), "subscribe" | "unsubscribe" | "mute") {
                return Err(invalid(
                    "an objectives topic takes subscribe, unsubscribe and mute only",
                ));
            }
            let on = method == "subscribe" || (method == "mute" && params["muted"] == false);
            let mut call = json!({"topic":params["topic"],"on":on});
            if method == "subscribe"
                && let Some(replay) = params.get("replay")
            {
                call["replay"] = replay.clone();
            }
            return if conn.role == "bridge" {
                let forward = json!({"from":sender.handle,"method":"obj_subscribe","params":call,"narrow":p["narrow"]});
                self.obj_forward(request, conn, &forward).await.map(Some)
            } else {
                self.obj_client(request, conn, "obj_subscribe", &call, rows)
                    .await
                    .map(Some)
            };
        }
        if method == "publish" || method == "topics" {
            return Ok(None);
        }
        let foreign = params["topic"]
            .as_str()
            .and_then(|text| topic::parse(text, &[]))
            .and_then(|t| t.org)
            .is_some_and(|org| org != self.account_name());
        if foreign {
            let machines = self.store.machines(&self.account_id).await?;
            if !self.topic_local(&sender, &machines).await? {
                return Err(invalid(&format!(
                    "{} is on a machine whose broker does not serve topics",
                    self.address(&sender)
                )));
            }
        }
        self.xtopic_step(&sender, &method, &params).await
    }

    /// Every topic with its newest retained messages' sender, kind, size and time, for a dashboard.
    pub(super) async fn topic_board(&self) -> Result<Value> {
        if !self.topics {
            return Ok(json!({"topics":[]}));
        }
        let rows = self.endpoints().await?;
        let now = crate::now_ms();
        let mut topics = Vec::new();
        for row in self.store.topics(&self.account_id).await? {
            let Some(t) = self.topic_load(&row.name).await? else {
                continue;
            };
            let retained = self.store.topic_retained(&self.account_id, &row.id).await?;
            let mut recent = Vec::new();
            for (_, id) in retained.iter().rev().take(5) {
                if let Some(m) = self.store.message(&self.account_id, id).await? {
                    let from = rows
                        .iter()
                        .find(|r| r.id == m.from_ep)
                        .map_or_else(|| m.from_ep.clone(), |r| self.address(r));
                    let envelope: Value = serde_json::from_str(&m.envelope).unwrap_or(Value::Null);
                    let bytes = envelope["body"]["text"].as_str().map_or(0, str::len);
                    recent.push(
                        json!({"from":from,"kind":m.kind,"bytes":bytes,"at":iso(m.created_at)}),
                    );
                }
            }
            let mut view = self.topic_view(&t, None, &rows, now);
            view["recent"] = json!(recent);
            topics.push(view);
        }
        Ok(json!({"topics":topics}))
    }
    /// `topics` for the hub's observers: every topic, as the human sees them.
    pub(super) async fn topics_observed(&self, p: &Value) -> Result<Value> {
        let rows = self.endpoints().await?;
        let now = crate::now_ms();
        let wanted = match p.get("topic") {
            None | Some(Value::Null) => None,
            Some(v) => Some(self.topic_name(v)?),
        };
        let mut topics = Vec::new();
        for row in self.store.topics(&self.account_id).await? {
            if wanted.as_ref().is_some_and(|w| w != &row.name) {
                continue;
            }
            if let Some(t) = self.topic_load(&row.name).await? {
                topics.push(self.topic_view(&t, None, &rows, now));
            }
        }
        if wanted.is_some() && topics.is_empty() {
            return Err(Error::new("not_found", "no topic"));
        }
        Ok(json!({"topics":topics}))
    }
}

/// Whether scope lets `sender` reach the subscriber `row`: a subscriber on the publisher's own bridged machine is left to its broker.
fn topic_scope(
    sender: &Endpoint,
    row: &Endpoint,
    rows: &[Endpoint],
    verified: bool,
    bridges: &HashSet<String>,
) -> bool {
    if !sender.machine.is_empty()
        && sender.machine == row.machine
        && bridges.contains(&sender.machine)
    {
        return true;
    }
    scope::allowed(sender, row, rows, false, verified)
}

fn publish_mode(v: &Value) -> Result<String> {
    v.as_str()
        .filter(|s| matches!(*s, "subscribers" | "restricted"))
        .map(str::to_owned)
        .ok_or_else(|| invalid("publish is subscribers or restricted"))
}

fn audit_change(kind: &str, endpoint: &str, reference: &str, detail: Value) -> HubWrite {
    HubWrite {
        events: vec![super::audit(kind, Some(endpoint), Some(reference), detail)],
        ..HubWrite::default()
    }
}
