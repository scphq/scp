//! Topics (SPEC section 20): local ones kept, opened and fanned out here, global ones sent to the hub once the core is released.

use std::collections::{HashMap, HashSet};

use scp_core::protocol::{CLI_NAME, ErrorCode, LIMITS};
use scp_core::topic::{TopicRef, is_topic, narrows, parse};
use serde_json::{Map, Value, json};

use crate::authority::Actor;
use crate::bridge::{HubJob, TopicAnswer};
use crate::core::{Core, integer, now_ms, text, timestamp};
use crate::limits::{SendGuard, pair_key};
use crate::messages::{Origin, SendFields, check_attachments, new_id, unreachable, validate_send};
use crate::proto::RpcError;
use crate::scrub::find_secret;
use crate::state::{ConnectionId, Mode};
use crate::store::{Row, SqlValue, transaction};
use crate::views::{address, opt, presence};
use crate::world::{World, is_gone};

/// rows one batched statement names, well under the engines' bound-parameter cap
const BATCH: usize = 200;
/// how old an endpoint's mail watermark may get before a publish moves it: each move re-reads the endpoint's cached row
const MAILED_MS: i64 = 1000;

fn s(value: impl Into<String>) -> SqlValue {
    SqlValue::Text(value.into())
}

fn row_id(row: &Row) -> &str {
    text(row, "id").unwrap_or_default()
}

fn kind_of(row: &Row) -> &str {
    text(row, "kind").unwrap_or_default()
}

fn tree_of(row: &Row) -> &str {
    text(row, "tree").unwrap_or_else(|| row_id(row))
}

fn marks(n: usize, one: &str) -> String {
    vec![one; n].join(", ")
}

/// a topic and its explicit members, each with whether it may publish
#[derive(Clone)]
pub(crate) struct Topic {
    id: String,
    name: String,
    owner: String,
    access: String,
    grp: Option<String>,
    restricted: bool,
    retain: i64,
    seq: i64,
    created_at: i64,
    last_at: Option<i64>,
    members: Vec<(String, bool)>,
}

impl Topic {
    fn of(row: &Row) -> Self {
        let get = |key: &str| text(row, key).unwrap_or_default().to_owned();
        let number = |key: &str| integer(row, key).unwrap_or(0);
        Self {
            id: get("id"),
            name: get("name"),
            owner: get("owner"),
            access: get("access"),
            grp: text(row, "grp").map(str::to_owned),
            restricted: text(row, "publish") == Some("restricted"),
            retain: number("retain"),
            seq: number("seq"),
            created_at: number("created_at"),
            last_at: integer(row, "last_at"),
            members: Vec::new(),
        }
    }

    fn address(&self) -> String {
        format!("local/#{}", self.name)
    }

    fn publish(&self) -> &'static str {
        if self.restricted {
            "restricted"
        } else {
            "subscribers"
        }
    }

    /// the counter its publishes are kept under in `tree_events`
    fn rate_key(&self) -> String {
        format!("topic:{}", self.id)
    }

    fn member(&self, id: &str) -> Option<bool> {
        self.members
            .iter()
            .find(|(member, _)| member == id)
            .map(|(_, publish)| *publish)
    }

    /// whether it admits `row`: its owner, the owner's descendants, its members, the human and, as opened, the owner's tree, a group or every agent
    fn admits(&self, world: &World, row: &Row) -> bool {
        if !local(row) {
            return false;
        }
        let id = row_id(row);
        if kind_of(row) == "human"
            || id == self.owner
            || self.member(id).is_some()
            || world.descendant_of(id, &self.owner)
        {
            return true;
        }
        match self.access.as_str() {
            "private" => false,
            "tree" => world
                .row(&self.owner)
                .is_some_and(|owner| kind_of(owner) == "agent" && tree_of(row) == tree_of(owner)),
            access => match access.strip_prefix("group:") {
                Some(name) => {
                    world
                        .group_by_name(name)
                        .is_some_and(|group| Some(&group.id) == self.grp.as_ref())
                        && world.groups_of(id).iter().any(|group| group == name)
                }
                None => true,
            },
        }
    }

    /// the owner, an ancestor or tree admin of the owner, or the human
    fn stewarded(&self, world: &World, me: &Row) -> bool {
        let id = row_id(me);
        if kind_of(me) == "human" || id == self.owner {
            return true;
        }
        let Some(owner) = world
            .row(&self.owner)
            .filter(|owner| kind_of(owner) == "agent")
        else {
            return false;
        };
        world.descendant_of(&self.owner, id)
            || world
                .admin_rows(id)
                .any(|admin| admin.scope_kind == "tree" && admin.scope == tree_of(owner))
    }

    fn seen_by(&self, world: &World, me: &Row) -> bool {
        self.admits(world, me) || self.stewarded(world, me)
    }

    fn takes_from(&self, world: &World, row: &Row) -> bool {
        self.admits(world, row)
            && (!self.restricted
                || self.stewarded(world, row)
                || self.member(row_id(row)) == Some(true))
    }
}

/// whether a topic can admit `row`: this machine's own agents and human
fn local(row: &Row) -> bool {
    matches!(kind_of(row), "agent" | "human") && Core::is_local_row(row) && !is_gone(row)
}

/// whether an audit row's `detail` is about a topic `viewer` may not see: its writer records that topic in `detail.topic`
pub(crate) fn about_hidden(world: &World, topics: &[Topic], viewer: &str, detail: &Value) -> bool {
    detail["topic"]
        .as_str()
        .is_some_and(|address| !shown(world, topics, viewer, address))
}

fn shown(world: &World, topics: &[Topic], viewer: &str, address: &str) -> bool {
    let (Some(named), Some(me)) = (
        parse(address, &scp_core::address::LOCAL_USERS),
        world.row(viewer),
    ) else {
        return false;
    };
    named.org.is_none()
        && topics
            .iter()
            .any(|topic| topic.name == named.name && topic.seen_by(world, me))
}

fn topic_ref(value: Option<&Value>) -> Result<TopicRef, RpcError> {
    value
        .and_then(Value::as_str)
        .and_then(|address| parse(address, &scp_core::address::LOCAL_USERS))
        .ok_or_else(|| {
            RpcError::invalid_params(
                "a topic is local/#<name> or <org>/#<name>, its name lowercase letters, digits, '.', '_' and '-', at most 63",
            )
        })
}

fn no_topic(value: Option<&Value>) -> RpcError {
    let named = value.and_then(Value::as_str).unwrap_or_default().trim();
    RpcError::new(ErrorCode::NotFound, format!("no topic {named}"))
}

fn flag(params: &Map<String, Value>, key: &str) -> Result<Option<bool>, RpcError> {
    match params.get(key) {
        None => Ok(None),
        Some(Value::Bool(value)) => Ok(Some(*value)),
        Some(_) => Err(RpcError::invalid_params(format!("{key} is true or false"))),
    }
}

/// a whole number as JSON writes it, `2` or `2.0`
fn whole(value: &Value) -> Option<i64> {
    value
        .as_f64()
        .filter(|n| n.fract() == 0.0 && n.abs() < 9e15)
        .map(|n| n as i64)
}

fn access_of(value: &Value) -> Result<String, RpcError> {
    value
        .as_str()
        .and_then(scp_core::topic::access)
        .ok_or_else(|| {
            RpcError::invalid_params("a topic opens to private, tree, group:<name>, org or all")
        })
}

fn restricted_of(value: &Value) -> Result<bool, RpcError> {
    match value.as_str() {
        Some("subscribers") => Ok(false),
        Some("restricted") => Ok(true),
        _ => Err(RpcError::invalid_params(
            "publish is subscribers or restricted",
        )),
    }
}

/// a publish's wire result: no per-subscriber deliveries; a held one reaches nobody yet
fn publish_wire(mut result: Value, topic: &str) -> Value {
    if let Some(held) = result.get("held") {
        return json!({"id": result["id"], "thread": result["thread"], "hop": result["hop"], "topic": topic.trim(), "seq": 0, "reached": 0, "queued": 0, "refused": 0, "held": held});
    }
    if let Some(fields) = result.as_object_mut() {
        fields.remove("deliveries");
    }
    result
}

impl Core {
    async fn topics_where(&self, clause: &str, value: &[SqlValue]) -> Result<Vec<Topic>, RpcError> {
        let rows = self
            .store
            .all(
                &format!("SELECT * FROM topics {clause} ORDER BY name"),
                value,
            )
            .await?;
        let mut topics: Vec<Topic> = rows.iter().map(Topic::of).collect();
        if topics.is_empty() {
            return Ok(topics);
        }
        let members = match topics.as_slice() {
            [one] => {
                self.store
                    .all(
                        "SELECT * FROM topic_members WHERE topic = ? ORDER BY at",
                        &[s(&one.id)],
                    )
                    .await?
            }
            _ => {
                self.store
                    .all("SELECT * FROM topic_members ORDER BY at", &[])
                    .await?
            }
        };
        let mut by_topic: HashMap<&str, Vec<(String, bool)>> = HashMap::new();
        for row in &members {
            by_topic
                .entry(text(row, "topic").unwrap_or_default())
                .or_default()
                .push((
                    text(row, "endpoint").unwrap_or_default().to_owned(),
                    integer(row, "publish") == Some(1),
                ));
        }
        for topic in &mut topics {
            topic.members = by_topic.remove(topic.id.as_str()).unwrap_or_default();
        }
        Ok(topics)
    }

    pub(crate) async fn all_topics(&self) -> Result<Vec<Topic>, RpcError> {
        self.topics_where("", &[]).await
    }

    async fn topic_by_id(&self, id: &str) -> Result<Topic, RpcError> {
        self.topics_where("WHERE id = ?", &[s(id)])
            .await?
            .pop()
            .ok_or_else(RpcError::internal)
    }

    async fn topic_named(&self, value: Option<&Value>) -> Result<Topic, RpcError> {
        let named = topic_ref(value)?;
        if named.org.is_some() {
            return Err(no_topic(value));
        }
        self.topics_where("WHERE name = ?", &[s(named.name)])
            .await?
            .pop()
            .ok_or_else(|| no_topic(value))
    }

    /// the topic `value` names when `me` may see it (admitted or a steward), else not_found, as for no topic
    async fn seen_topic(
        &self,
        world: &World,
        me: &Row,
        value: Option<&Value>,
    ) -> Result<Topic, RpcError> {
        let topic = self.topic_named(value).await?;
        if topic.seen_by(world, me) {
            Ok(topic)
        } else {
            Err(no_topic(value))
        }
    }

    /// whether `viewer` may see the topic `address` names
    pub(crate) async fn topic_visible(
        &self,
        viewer: &str,
        address: &str,
    ) -> Result<bool, RpcError> {
        let Some(me) = self.by_id(viewer).await? else {
            return Ok(false);
        };
        let world = self.world().await?;
        Ok(self
            .seen_topic(&world, &me, Some(&json!(address)))
            .await
            .is_ok())
    }

    /// an agent a topic can admit that `me` finds by address: one it discovers or sits above; else not_found, as for an unknown one
    async fn topic_target(
        &self,
        world: &World,
        me: &Row,
        value: Option<&Value>,
    ) -> Result<Row, RpcError> {
        let named = value
            .and_then(Value::as_str)
            .ok_or_else(|| RpcError::invalid_params("endpoint is an agent's address"))?;
        let row = self.lookup(named).await?;
        let (me_id, id) = (row_id(me), row_id(&row));
        if kind_of(&row) != "agent"
            || !local(&row)
            || !(world.discovers(me_id, id) || world.descendant_of(id, me_id))
        {
            return Err(unreachable(named));
        }
        Ok(row)
    }

    fn topic_group(
        &self,
        world: &World,
        me: &Row,
        access: &str,
    ) -> Result<Option<String>, RpcError> {
        let Some(name) = access.strip_prefix("group:") else {
            return Ok(None);
        };
        self.need_groups(world, me, &[access.to_owned()], false)?;
        Ok(world.group_by_name(name).map(|group| group.id))
    }

    fn topic_retain(&self, value: &Value) -> Result<i64, RpcError> {
        let retain = whole(value)
            .filter(|n| *n >= 0)
            .ok_or_else(|| RpcError::invalid_params("retain is a message count"))?;
        match self.rate("topicRetainMax").filter(|max| retain > *max) {
            Some(max) => Err(RpcError::new(
                ErrorCode::TooLarge,
                format!("retain {retain} is more than a topic keeps (topicRetainMax {max})"),
            )),
            None => Ok(retain),
        }
    }

    async fn subscription_of(&self, topic: &Topic, id: &str) -> Result<Option<Row>, RpcError> {
        Ok(self
            .store
            .all(
                "SELECT * FROM topic_subs WHERE topic = ? AND endpoint = ?",
                &[s(&topic.id), s(id)],
            )
            .await?
            .into_iter()
            .next())
    }

    async fn topic_view(
        &self,
        world: &World,
        topic: &Topic,
        viewer: Option<&Row>,
    ) -> Result<Value, RpcError> {
        let subscribers = self
            .count(
                "SELECT COUNT(*) AS n FROM topic_subs WHERE topic = ?",
                &[s(&topic.id)],
            )
            .await?;
        let rate = self
            .count(
                "SELECT COUNT(*) AS n FROM tree_events WHERE tree = ? AND at > ?",
                &[s(topic.rate_key()), SqlValue::Int(now_ms() - 60_000)],
            )
            .await?;
        let sub = match viewer {
            Some(me) => self.subscription_of(topic, row_id(me)).await?,
            None => None,
        };
        let mut view = json!({
            "topic": topic.address(),
            "owner": world.row(&topic.owner).map_or_else(|| topic.owner.clone(), address),
            "access": topic.access,
            "publish": topic.publish(),
            "retain": topic.retain,
            "seq": topic.seq,
            "subscribers": subscribers,
            "created_at": timestamp(topic.created_at),
            "last_at": topic.last_at.and_then(timestamp),
            "rate_1m": rate,
            "subscribed": sub.is_some(),
            "may_publish": viewer.is_some_and(|me| topic.takes_from(world, me)),
        });
        if let Some(sub) = sub {
            let cursor = integer(&sub, "cursor").unwrap_or(0);
            view["muted"] = json!(integer(&sub, "muted") == Some(1));
            view["cursor"] = json!(cursor);
            view["behind"] = json!((topic.seq - cursor).max(0));
        }
        if viewer.is_none_or(|me| topic.stewarded(world, me)) {
            view["members"] = topic
                .members
                .iter()
                .filter_map(|(id, publish)| {
                    Some(json!({"address": address(world.row(id)?), "publish": publish}))
                })
                .collect();
        }
        Ok(view)
    }

    /// `topic_create`, `topic_add`, `topic_open` and `topic_rm`
    pub async fn topic_change(
        &mut self,
        conn: ConnectionId,
        method: &str,
        params: &Map<String, Value>,
    ) -> Result<Value, RpcError> {
        if self.global_topic(params.get("topic"))? {
            return self
                .forward_topic(conn, method, params, TopicAnswer::Plain)
                .await;
        }
        let actor = self.actor_of(conn)?;
        let me = self.actor_endpoint(&actor).await?;
        let target = params
            .get("topic")
            .map(|v| v.as_str().map_or_else(|| v.to_string(), str::to_owned));
        if matches!(actor, Actor::Human { tty: false }) {
            return Err(self
                .refused(
                    &actor,
                    &me,
                    json!({"target": target, "topic": target, "reason": "no terminal"}),
                    "only the human at a terminal sets caps, grants, groups and admins",
                )
                .await);
        }
        match method {
            "topic_create" => self.topic_create(&actor, &me, params).await,
            "topic_add" => self.topic_add(&actor, &me, params).await,
            "topic_open" => self.topic_open(&actor, &me, params).await,
            _ => self.topic_rm(&actor, &me, params).await,
        }
    }

    async fn topic_refused(
        &self,
        actor: &Actor,
        me: &Row,
        target: &str,
        reason: &str,
        message: String,
    ) -> RpcError {
        self.refused(
            actor,
            me,
            json!({"target": target, "topic": target, "reason": reason}),
            &message,
        )
        .await
    }

    async fn topic_create(
        &self,
        actor: &Actor,
        me: &Row,
        params: &Map<String, Value>,
    ) -> Result<Value, RpcError> {
        let name = topic_ref(params.get("topic"))?.name;
        if name.starts_with("obj.") {
            return Err(RpcError::invalid_params(
                "topic names starting obj. are reserved for objectives",
            ));
        }
        let named = format!("local/#{name}");
        let access = match params.get("open") {
            None | Some(Value::Bool(false)) => "private".to_owned(),
            Some(Value::Bool(true)) => "all".to_owned(),
            Some(value) => access_of(value)?,
        };
        let restricted = params
            .get("publish")
            .map(restricted_of)
            .transpose()?
            .unwrap_or(false);
        let retain = self.topic_retain(params.get("retain").unwrap_or(&json!(0)))?;
        let subscribe = flag(params, "subscribe")?.unwrap_or(true);
        if access != "private" && actor.narrow_only() {
            return Err(self
                .topic_refused(
                    actor,
                    me,
                    &named,
                    "narrow-only",
                    "a narrow-only actor creates only private topics".into(),
                )
                .await);
        }
        let world = self.world().await?;
        let grp = self.topic_group(&world, me, &access)?;
        if self
            .count(
                "SELECT COUNT(*) AS n FROM topics WHERE name = ?",
                &[s(&name)],
            )
            .await?
            > 0
        {
            return Err(RpcError::invalid_params(format!(
                "topic {named} exists; pick another name"
            )));
        }
        let count = self.count("SELECT COUNT(*) AS n FROM topics", &[]).await?;
        if let Some(max) = self.rate("topicsMax").filter(|max| count >= *max) {
            return Err(RpcError::new(
                ErrorCode::TooLarge,
                format!("{count} topics exist, the most this relay keeps (topicsMax {max})"),
            ));
        }
        let now = now_ms();
        let id = new_id("top", now);
        let tree = (kind_of(me) == "agent").then(|| tree_of(me));
        transaction(self.store.clone(), async {
            self.store
                .all(
                    "INSERT INTO topics (id, name, owner, tree, access, grp, publish, retain, seq, created_at, last_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, 0, ?, NULL)",
                    &[
                        s(&id),
                        s(&name),
                        s(row_id(me)),
                        opt(tree),
                        s(&access),
                        opt(grp.as_deref()),
                        s(if restricted { "restricted" } else { "subscribers" }),
                        SqlValue::Int(retain),
                        SqlValue::Int(now),
                    ],
                )
                .await?;
            let topic = self.topic_by_id(&id).await?;
            if subscribe {
                self.insert_subscription(&topic, row_id(me), now).await?;
            }
            self.audit("topic_create", Some(row_id(me)), Some(&id), json!({"by": address(me), "auth": actor.auth(), "topic": named, "access": access, "publish": topic.publish(), "retain": retain}))
                .await?;
            self.topic_view(&world, &topic, Some(me)).await
        })
        .await
    }

    async fn topic_add(
        &self,
        actor: &Actor,
        me: &Row,
        params: &Map<String, Value>,
    ) -> Result<Value, RpcError> {
        let world = self.world().await?;
        let topic = self.seen_topic(&world, me, params.get("topic")).await?;
        let target = self
            .topic_target(&world, me, params.get("endpoint"))
            .await?;
        let named = topic.address();
        let (id, shown) = (row_id(&target), address(&target));
        let steward = topic.stewarded(&world, me);
        let refused = async |reason: &str, message: String| {
            self.refused(
                actor,
                me,
                json!({"target": named, "topic": named, "endpoint": shown, "reason": reason}),
                &message,
            )
            .await
        };
        let publish = flag(params, "publish")?;
        let subscribe = flag(params, "subscribe")?.unwrap_or(true);
        let remove = flag(params, "remove")?.unwrap_or(false);
        let over = world.authority(row_id(me), id) || world.descendant_of(id, row_id(me));
        let detail =
            json!({"by": address(me), "auth": actor.auth(), "topic": named, "endpoint": shown});
        let audit = async |extra: Value| {
            let mut detail = detail.clone();
            if let (Some(detail), Value::Object(extra)) = (detail.as_object_mut(), extra) {
                detail.extend(extra);
            }
            self.audit("topic_add", Some(row_id(me)), Some(&topic.id), detail)
                .await
        };
        if remove {
            if !steward && !over {
                return Err(refused(
                    "no authority",
                    format!(
                        "only {named}'s owner, its ancestors or an ancestor of {shown} removes it"
                    ),
                )
                .await);
            }
            return transaction(self.store.clone(), async {
                self.store
                    .all(
                        "DELETE FROM topic_members WHERE topic = ? AND endpoint = ?",
                        &[s(&topic.id), s(id)],
                    )
                    .await?;
                let after = self.topic_by_id(&topic.id).await?;
                if !after.admits(&world, &target) {
                    self.drop_subscriptions(&after, &[id.to_owned()]).await?;
                }
                audit(json!({"remove": true})).await?;
                self.topic_view(&world, &after, Some(me)).await
            })
            .await;
        }
        if kind_of(me) != "human" && !over {
            return Err(refused(
                "no authority",
                format!("{shown} is not below you: an agent adds only the agents it spawned and their descendants"),
            )
            .await);
        }
        let widens = steward && !actor.narrow_only();
        if !topic.admits(&world, &target) && !widens {
            return Err(refused(
                "outside access",
                format!("{shown} is outside {named}'s access: only its owner or the owner's ancestors admit it"),
            )
            .await);
        }
        if publish == Some(true) && !widens {
            return Err(refused(
                "not a steward",
                format!("only {named}'s owner or the owner's ancestors let a member publish"),
            )
            .await);
        }
        let now = now_ms();
        let publish = publish.or(topic.member(id)).unwrap_or(false);
        transaction(self.store.clone(), async {
            self.store
                .all(
                    "INSERT OR REPLACE INTO topic_members (topic, endpoint, publish, added_by, at) VALUES (?, ?, ?, ?, ?)",
                    &[
                        s(&topic.id),
                        s(id),
                        SqlValue::Int(i64::from(publish)),
                        s(row_id(me)),
                        SqlValue::Int(now),
                    ],
                )
                .await?;
            let after = self.topic_by_id(&topic.id).await?;
            if subscribe {
                self.subscribe_row(&world, &after, &target, now).await?;
            }
            audit(json!({"publish": publish})).await?;
            self.topic_view(&world, &after, Some(me)).await
        })
        .await
    }

    async fn topic_open(
        &self,
        actor: &Actor,
        me: &Row,
        params: &Map<String, Value>,
    ) -> Result<Value, RpcError> {
        let world = self.world().await?;
        let topic = self.seen_topic(&world, me, params.get("topic")).await?;
        let named = topic.address();
        if !topic.stewarded(&world, me) {
            return Err(self
                .topic_refused(
                    actor,
                    me,
                    &named,
                    "not a steward",
                    format!("only {named}'s owner, its ancestors or the human change it"),
                )
                .await);
        }
        let (to, publish, retain) = (
            params.get("to"),
            params.get("publish"),
            params.get("retain"),
        );
        if to.is_none() && publish.is_none() && retain.is_none() {
            return Err(RpcError::invalid_params(
                "topic_open takes to, publish or retain",
            ));
        }
        let access = to
            .map(access_of)
            .transpose()?
            .unwrap_or_else(|| topic.access.clone());
        let restricted = publish
            .map(restricted_of)
            .transpose()?
            .unwrap_or(topic.restricted);
        let retain = match retain {
            Some(value) => self.topic_retain(value)?,
            None => topic.retain,
        };
        let grp = if access == topic.access {
            topic.grp.clone()
        } else {
            self.topic_group(&world, me, &access)?
        };
        let widens = !narrows(&topic.access, &access) || (topic.restricted && !restricted);
        if widens && actor.narrow_only() {
            return Err(self
                .topic_refused(
                    actor,
                    me,
                    &named,
                    "narrow-only",
                    "a narrow-only actor only narrows a topic".into(),
                )
                .await);
        }
        transaction(self.store.clone(), async {
            self.store
                .all(
                    "UPDATE topics SET access = ?, grp = ?, publish = ?, retain = ? WHERE id = ?",
                    &[
                        s(&access),
                        opt(grp.as_deref()),
                        s(if restricted { "restricted" } else { "subscribers" }),
                        SqlValue::Int(retain),
                        s(&topic.id),
                    ],
                )
                .await?;
            let after = self.topic_by_id(&topic.id).await?;
            self.prune_topic(&world, &after).await?;
            self.store
                .all(
                    "DELETE FROM topic_retained WHERE topic = ? AND seq <= ?",
                    &[s(&after.id), SqlValue::Int(after.seq - retain)],
                )
                .await?;
            self.audit("topic_open", Some(row_id(me)), Some(&after.id), json!({"by": address(me), "auth": actor.auth(), "topic": named, "access": access, "publish": after.publish(), "retain": retain}))
                .await?;
            self.topic_view(&world, &after, Some(me)).await
        })
        .await
    }

    async fn topic_rm(
        &self,
        actor: &Actor,
        me: &Row,
        params: &Map<String, Value>,
    ) -> Result<Value, RpcError> {
        let world = self.world().await?;
        let topic = self.seen_topic(&world, me, params.get("topic")).await?;
        let named = topic.address();
        if !topic.stewarded(&world, me) {
            return Err(self
                .topic_refused(
                    actor,
                    me,
                    &named,
                    "not a steward",
                    format!("only {named}'s owner, its ancestors or the human remove it"),
                )
                .await);
        }
        transaction(self.store.clone(), async {
            self.drop_topic(&topic.id).await?;
            self.audit(
                "topic_rm",
                Some(row_id(me)),
                Some(&topic.id),
                json!({"by": address(me), "auth": actor.auth(), "topic": named}),
            )
            .await
        })
        .await?;
        Ok(json!({"removed": named}))
    }

    async fn drop_topic(&self, id: &str) -> Result<(), RpcError> {
        for table in ["topic_subs", "topic_members", "topic_retained"] {
            self.store
                .all(&format!("DELETE FROM {table} WHERE topic = ?"), &[s(id)])
                .await?;
        }
        self.store
            .all("DELETE FROM topics WHERE id = ?", &[s(id)])
            .await?;
        Ok(())
    }

    /// `topics`: the local ones the connection may see and, while the bridge is linked to a hub that serves them, the hub's
    pub async fn topics(
        &mut self,
        conn: ConnectionId,
        params: &Map<String, Value>,
    ) -> Result<Value, RpcError> {
        let named = params.get("topic");
        if named.is_some() && self.global_topic(named)? {
            return self
                .forward_topic(conn, "topics", params, TopicAnswer::Plain)
                .await;
        }
        let me = match self.viewer_of(conn) {
            Some(viewer) => Some(self.must_endpoint(&viewer).await?),
            None => None,
        };
        let world = self.world().await?;
        let found = match (named, &me) {
            (Some(_), Some(me)) => vec![self.seen_topic(&world, me, named).await?],
            (Some(_), None) => vec![self.topic_named(named).await?],
            (None, _) => self.all_topics().await?,
        };
        let mut views = Vec::new();
        for topic in &found {
            if me.as_ref().is_none_or(|me| topic.seen_by(&world, me)) {
                views.push(self.topic_view(&world, topic, me.as_ref()).await?);
            }
        }
        let linked = self
            .bridge()
            .is_some_and(|bridge| bridge.topics() && bridge.connected());
        if named.is_some() || !linked {
            return Ok(json!({"topics": views}));
        }
        self.forward_topic(conn, "topics", &Map::new(), TopicAnswer::Listed(views))
            .await
    }

    /// `subscribe`, `unsubscribe` and `mute`
    pub async fn subscription(
        &mut self,
        conn: ConnectionId,
        method: &str,
        params: &Map<String, Value>,
    ) -> Result<Value, RpcError> {
        if self.global_topic(params.get("topic"))? {
            return self
                .forward_topic(conn, method, params, TopicAnswer::Plain)
                .await;
        }
        let me = self.actor_row(conn).await?;
        if method == "subscribe" {
            return self.subscribe(&me, params).await;
        }
        let world = self.world().await?;
        let topic = self.seen_topic(&world, &me, params.get("topic")).await?;
        let had = self.subscription_of(&topic, row_id(&me)).await?.is_some();
        if method == "unsubscribe" {
            if had {
                self.drop_subscriptions(&topic, &[row_id(&me).to_owned()])
                    .await?;
            }
            return Ok(json!({"unsubscribed": had}));
        }
        let muted = params
            .get("muted")
            .and_then(Value::as_bool)
            .ok_or_else(|| RpcError::invalid_params("muted is true or false"))?;
        if !had {
            return Err(RpcError::invalid_params(format!(
                "you are not subscribed to {}",
                topic.address()
            )));
        }
        self.store
            .all(
                "UPDATE topic_subs SET muted = ? WHERE topic = ? AND endpoint = ?",
                &[
                    SqlValue::Int(i64::from(muted)),
                    s(&topic.id),
                    s(row_id(&me)),
                ],
            )
            .await?;
        Ok(json!({"topic": topic.address(), "muted": muted}))
    }

    /// subscribes `me`; `replay` delivers the retained messages it lacks, past its cursor or the last `n`
    async fn subscribe(
        &mut self,
        me: &Row,
        params: &Map<String, Value>,
    ) -> Result<Value, RpcError> {
        let replay = params
            .get("replay")
            .filter(|replay| **replay != Value::Bool(false));
        self.load_policy().await?;
        if replay.is_some()
            && let Some(error) = &self.policy_error
        {
            return Err(RpcError::new(ErrorCode::PolicyRefused, error.clone()));
        }
        let world = self.world().await?;
        let topic = self.seen_topic(&world, me, params.get("topic")).await?;
        if !topic.admits(&world, me) {
            return Err(no_topic(params.get("topic")));
        }
        let last =
            match replay {
                None | Some(Value::Bool(_)) => None,
                Some(count) => Some(whole(count).filter(|n| *n >= 1).ok_or_else(|| {
                    RpcError::invalid_params("replay is true or a message count")
                })?),
            };
        let now = now_ms();
        let named = topic.address();
        let (cursor, replayed) = transaction(self.store.clone(), async {
            let held = self.subscribe_row(&world, &topic, me, now).await?;
            let mut replayed = 0;
            let mut cursor = held.unwrap_or(topic.seq);
            if replay.is_some() {
                let after = match last {
                    Some(n) => (topic.seq - n).max(0),
                    None => held.unwrap_or(0),
                };
                replayed = self.replay(&world, &topic, me, after, now).await?;
                cursor = topic.seq;
                self.move_cursors(&topic, cursor, &[row_id(me).to_owned()])
                    .await?;
            }
            self.audit(
                "topic_sub",
                Some(row_id(me)),
                Some(&topic.id),
                json!({"topic": named, "replayed": replayed}),
            )
            .await?;
            Ok::<_, RpcError>((cursor, replayed))
        })
        .await?;
        if replayed > 0 {
            self.delivered(row_id(me)).await;
        }
        Ok(json!({"topic": named, "cursor": cursor, "replayed": replayed}))
    }

    /// delivers the retained messages past `after` that `row` lacks and their publisher may still reach, as long as its inbox takes them;
    /// none crosses a boundary the judge enforces, since its publish was judged only for the audience it had then
    async fn replay(
        &self,
        world: &World,
        topic: &Topic,
        row: &Row,
        after: i64,
        now: i64,
    ) -> Result<usize, RpcError> {
        let id = row_id(row);
        let mut replayed = 0;
        let retained = self
            .store
            .all(
                "SELECT m.* FROM topic_retained r JOIN messages m ON m.id = r.message_id WHERE r.topic = ? AND r.seq > ? AND m.expires_at > ? ORDER BY r.seq",
                &[s(&topic.id), SqlValue::Int(after), SqlValue::Int(now)],
            )
            .await?;
        for message in retained {
            let Some(sender) = world
                .row(text(&message, "from_ep").unwrap_or_default())
                .filter(|sender| row_id(sender) != id)
            else {
                continue;
            };
            let unverified =
                kind_of(sender) == "human" && integer(&message, "sender_tty") == Some(0);
            if world
                .refusal(row_id(sender), id, unverified, false)
                .is_some()
            {
                continue;
            }
            if self.crosses(sender, id).await? {
                continue;
            }
            let message_id = row_id(&message);
            let had = self
                .count(
                    "SELECT COUNT(*) AS n FROM deliveries WHERE message_id = ? AND endpoint = ?",
                    &[s(message_id), s(id)],
                )
                .await?;
            if had > 0 {
                continue;
            }
            match self
                .fan_out_refusals(world, sender, &[row], now)
                .await?
                .pop()
                .flatten()
            {
                Some(ErrorCode::InboxFull) => break,
                Some(_) => continue,
                None => {}
            }
            self.insert_delivery(
                message_id,
                id,
                integer(&message, "expires_at").unwrap_or(now),
            )
            .await?;
            self.record_send(sender, row, false, now).await?;
            self.detect_ping_pong(sender, row, now).await?;
            replayed += 1;
        }
        Ok(replayed)
    }

    async fn insert_subscription(
        &self,
        topic: &Topic,
        endpoint: &str,
        now: i64,
    ) -> Result<(), RpcError> {
        self.store
            .all(
                "INSERT INTO topic_subs (topic, endpoint, cursor, muted, at) VALUES (?, ?, ?, 0, ?)",
                &[
                    s(&topic.id),
                    s(endpoint),
                    SqlValue::Int(topic.seq),
                    SqlValue::Int(now),
                ],
            )
            .await?;
        Ok(())
    }

    /// subscribes `row`, refused past the topic's subscriber cap; the cursor of a subscription it already had, which is kept as it is
    async fn subscribe_row(
        &self,
        world: &World,
        topic: &Topic,
        row: &Row,
        now: i64,
    ) -> Result<Option<i64>, RpcError> {
        if let Some(had) = self.subscription_of(topic, row_id(row)).await? {
            return Ok(integer(&had, "cursor"));
        }
        let count = self.prune_topic(world, topic).await?.len() as i64;
        if let Some(max) = self.rate("topicSubscribers").filter(|max| count >= *max) {
            return Err(RpcError::new(
                ErrorCode::TooLarge,
                format!(
                    "{} has {count} subscribers, the most a topic takes (topicSubscribers {max})",
                    topic.address()
                ),
            ));
        }
        self.insert_subscription(topic, row_id(row), now).await?;
        Ok(None)
    }

    async fn drop_subscriptions(&self, topic: &Topic, ids: &[String]) -> Result<(), RpcError> {
        for ids in ids.chunks(BATCH) {
            let mut values = vec![s(&topic.id)];
            values.extend(ids.iter().map(s));
            self.store
                .all(
                    &format!(
                        "DELETE FROM topic_subs WHERE topic = ? AND endpoint IN ({})",
                        marks(ids.len(), "?")
                    ),
                    &values,
                )
                .await?;
        }
        Ok(())
    }

    async fn move_cursors(&self, topic: &Topic, seq: i64, ids: &[String]) -> Result<(), RpcError> {
        for ids in ids.chunks(BATCH) {
            let mut values = vec![SqlValue::Int(seq), s(&topic.id)];
            values.extend(ids.iter().map(s));
            self.store
                .all(
                    &format!(
                        "UPDATE topic_subs SET cursor = ? WHERE topic = ? AND endpoint IN ({})",
                        marks(ids.len(), "?")
                    ),
                    &values,
                )
                .await?;
        }
        Ok(())
    }

    /// drops the subscriptions, muted ones too, of endpoints the topic no longer admits; the ones it keeps, as endpoint and muted
    async fn prune_topic(
        &self,
        world: &World,
        topic: &Topic,
    ) -> Result<Vec<(String, bool)>, RpcError> {
        let rows = self
            .store
            .all(
                "SELECT endpoint, muted FROM topic_subs WHERE topic = ? ORDER BY at, endpoint",
                &[s(&topic.id)],
            )
            .await?;
        let (kept, dropped): (Vec<_>, Vec<_>) = rows
            .iter()
            .map(|row| {
                (
                    text(row, "endpoint").unwrap_or_default().to_owned(),
                    integer(row, "muted") == Some(1),
                )
            })
            .partition(|(id, _)| world.row(id).is_some_and(|row| topic.admits(world, row)));
        let dropped: Vec<String> = dropped.into_iter().map(|(id, _)| id).collect();
        self.drop_subscriptions(topic, &dropped).await?;
        Ok(kept)
    }

    /// prunes every topic: after a change of groups or placement that can end an admission
    pub(crate) async fn prune_topics(&self) -> Result<(), RpcError> {
        let topics = self
            .topics_where("WHERE id IN (SELECT topic FROM topic_subs)", &[])
            .await?;
        if topics.is_empty() {
            return Ok(());
        }
        let world = self.world().await?;
        for topic in &topics {
            self.prune_topic(&world, topic).await?;
        }
        Ok(())
    }

    /// drops the topics of deleted owners and what gone endpoints hold in the others
    pub(crate) async fn sweep_topics(&self) -> Result<(), RpcError> {
        for row in self
            .store
            .all(
                "SELECT id FROM topics WHERE owner NOT IN (SELECT id FROM endpoints)",
                &[],
            )
            .await?
        {
            self.drop_topic(row_id(&row)).await?;
        }
        self.prune_topics().await?;
        for table in ["topic_subs", "topic_members"] {
            self.store
                .all(
                    &format!("DELETE FROM {table} WHERE endpoint NOT IN (SELECT id FROM endpoints WHERE {})", crate::world::LIVE_HANDLE),
                    &[],
                )
                .await?;
        }
        Ok(())
    }

    /// the unmuted subscribers but `sender`, after a prune
    async fn unmuted<'w>(
        &self,
        world: &'w World,
        topic: &Topic,
        sender: &Row,
    ) -> Result<Vec<&'w Row>, RpcError> {
        Ok(self
            .prune_topic(world, topic)
            .await?
            .into_iter()
            .filter(|(id, muted)| !muted && id != row_id(sender))
            .filter_map(|(id, _)| world.row(&id))
            .collect())
    }

    /// the subscribers a publish from `sender` would reach, as a judge counts them: admitted, unmuted, in scope
    pub(crate) async fn topic_reach(
        &self,
        sender: &Row,
        address: &str,
        unverified: bool,
    ) -> Result<Vec<Row>, RpcError> {
        let world = self.world().await?;
        let topic = self
            .seen_topic(&world, sender, Some(&json!(address)))
            .await?;
        Ok(self
            .unmuted(&world, &topic, sender)
            .await?
            .into_iter()
            .filter(|row| {
                world
                    .refusal(row_id(sender), row_id(row), unverified, false)
                    .is_none()
            })
            .cloned()
            .collect())
    }

    /// whether `to` joined after the judge read the publish's audience, across a boundary it enforces
    async fn unjudged(&self, sender: &Row, to: &str) -> Result<bool, RpcError> {
        if self
            .audience
            .as_ref()
            .is_none_or(|audience| audience.contains(to))
        {
            return Ok(false);
        }
        self.crosses(sender, to).await
    }

    /// whether the judge enforces a boundary between `sender` and `to`
    async fn crosses(&self, sender: &Row, to: &str) -> Result<bool, RpcError> {
        match &self.judge.policy {
            Some(policy) if policy["mode"] == "enforce" => Ok(!self
                .judge_boundaries(policy, sender, &[to.to_owned()])
                .await?
                .is_empty()),
            _ => Ok(false),
        }
    }

    /// per recipient, the first check a publish from `sender` fails: pair pause, burst, pair rates, policy, inbox capacity
    async fn fan_out_refusals(
        &self,
        world: &World,
        sender: &Row,
        recipients: &[&Row],
        now: i64,
    ) -> Result<Vec<Option<ErrorCode>>, RpcError> {
        let from = row_id(sender);
        let paused: HashMap<String, i64> = self
            .store
            .all(
                "SELECT pair, until FROM blocks WHERE until > ?",
                &[SqlValue::Int(now)],
            )
            .await?
            .iter()
            .filter_map(|row| Some((text(row, "pair")?.to_owned(), integer(row, "until")?)))
            .collect();
        let mut full = HashSet::new();
        for rows in recipients.chunks(BATCH) {
            let ids: Vec<SqlValue> = rows.iter().map(|row| s(row_id(row))).collect();
            for row in self
                .store
                .all(
                    &format!(
                        "SELECT endpoint, COUNT(*) AS n FROM deliveries WHERE endpoint IN ({}) AND acked_at IS NULL GROUP BY endpoint",
                        marks(ids.len(), "?")
                    ),
                    &ids,
                )
                .await?
            {
                let max = LIMITS.inbox_max as i64;
                let id = text(&row, "endpoint").unwrap_or_default();
                if integer(&row, "n").unwrap_or(0) >= max
                    && self
                        .count(
                            "SELECT COUNT(*) AS n FROM deliveries WHERE endpoint = ? AND acked_at IS NULL AND expires_at > ?",
                            &[s(id), SqlValue::Int(now)],
                        )
                        .await?
                        >= max
                {
                    full.insert(id.to_owned());
                }
            }
        }
        let mut refusals = Vec::new();
        for row in recipients {
            let to = row_id(row);
            let until = paused.get(&pair_key(from, to)).copied();
            refusals.push(match self.pair_refusal(sender, row, until, now).await? {
                Some(refusal) => Some(refusal.code),
                None if world.policy_refusal(from, to).is_some() => Some(ErrorCode::PolicyRefused),
                None => full.contains(to).then_some(ErrorCode::InboxFull),
            });
        }
        Ok(refusals)
    }

    /// one delivery per recipient, in their order, with the seq of each; pair events only while a pair limit reads them
    async fn insert_deliveries(
        &self,
        message: &str,
        from: &str,
        recipients: &[&Row],
        expires: i64,
        now: i64,
    ) -> Result<HashMap<String, i64>, RpcError> {
        let paired = [
            "pairBurst",
            "pairPerMinute",
            "pairPerHour",
            "pingPongAlternations",
        ]
        .iter()
        .any(|limit| self.rate(limit).is_some());
        let mut seqs = HashMap::new();
        for rows in recipients.chunks(BATCH) {
            let ids: Vec<SqlValue> = rows.iter().map(|row| s(row_id(row))).collect();
            let each = |before: SqlValue, after: i64| -> Vec<SqlValue> {
                ids.iter()
                    .flat_map(|id| [before.clone(), id.clone(), SqlValue::Int(after)])
                    .collect()
            };
            let values = marks(rows.len(), "(?, ?, ?)");
            for row in self
                .store
                .all(
                    &format!("INSERT INTO deliveries (message_id, endpoint, expires_at) VALUES {values} RETURNING seq, endpoint"),
                    &each(s(message), expires),
                )
                .await?
            {
                seqs.insert(
                    text(&row, "endpoint").unwrap_or_default().to_owned(),
                    integer(&row, "seq").unwrap_or(0),
                );
            }
            if paired {
                self.store
                    .all(
                        &format!("INSERT INTO pair_events (from_ep, to_ep, at) VALUES {values}"),
                        &each(s(from), now),
                    )
                    .await?;
            }
            let mut mailed = vec![SqlValue::Int(now)];
            mailed.extend(
                rows.iter()
                    .filter(|row| integer(row, "mail_at").is_none_or(|at| at <= now - MAILED_MS))
                    .map(|row| s(row_id(row))),
            );
            if mailed.len() > 1 {
                self.store
                    .all(
                        &format!(
                            "UPDATE endpoints SET mail_at = ? WHERE id IN ({})",
                            marks(mailed.len() - 1, "?")
                        ),
                        &mailed,
                    )
                    .await?;
            }
        }
        Ok(seqs)
    }

    /// `publish` from a connection: checked and judged as a send, or sent to the hub that keeps the topic
    pub async fn publish_rpc(
        &mut self,
        conn: ConnectionId,
        params: &Map<String, Value>,
    ) -> Result<Value, RpcError> {
        if params.contains_key("to") {
            return Err(RpcError::invalid_params(
                "a publish names its topic, not to",
            ));
        }
        if params.contains_key("decision") || params.contains_key("choice") {
            return Err(RpcError::invalid_params(
                "a publish carries no decision or choice",
            ));
        }
        let named = params
            .get("topic")
            .and_then(Value::as_str)
            .filter(|topic| is_topic(topic))
            .ok_or_else(|| RpcError::invalid_params("topic is local/#<name> or <org>/#<name>"))?;
        if named.contains("#obj.") {
            return Err(RpcError::invalid_params(
                "objectives topics are published by the relay alone",
            ));
        }
        validate_send(params, &self.limits)?;
        self.policy_gate().await?;
        let connection = self.connection(conn)?;
        let from = connection
            .endpoint
            .clone()
            .ok_or_else(|| RpcError::new(ErrorCode::Unauthorized, "call hello first"))?;
        if self.global_topic(params.get("topic"))? {
            if let Some(pattern) = self.world().await?.send_to_rule(&from) {
                return Err(RpcError::new(
                    ErrorCode::PolicyRefused,
                    format!(
                        "the relay policy ({pattern}, send_to) limits whom this endpoint messages, which a global topic cannot check"
                    ),
                ));
            }
            let then = TopicAnswer::Published {
                from,
                params: params.clone(),
            };
            return self.forward_topic(conn, "publish", params, then).await;
        }
        let mut send = params.clone();
        send.remove("topic");
        send.insert("to".into(), json!(named));
        if let Some(attachments) =
            check_attachments(params.get("attachments"), connection.cwd.as_deref()).await?
        {
            send.insert("attachments".into(), attachments);
        }
        let origin = match connection.mode {
            Mode::Human { tty } => Origin {
                tty: Some(tty),
                unverified: !tty,
                ..Origin::default()
            },
            _ => Origin::default(),
        };
        let sender = self.must_endpoint(&from).await?;
        let world = self.world().await?;
        self.seen_topic(&world, &sender, params.get("topic"))
            .await?;
        if self.audience.is_none()
            && self
                .judge
                .policy
                .as_ref()
                .is_some_and(|p| p["mode"] != "off")
        {
            let reach = self.topic_reach(&sender, named, origin.unverified).await?;
            self.audience = Some(reach.iter().map(|row| row_id(row).to_owned()).collect());
        }
        let result = self.judged_send(&from, &send, origin).await?;
        Ok(publish_wire(result, named))
    }

    /// one message to every unmuted subscriber of the local topic `to` but the publisher: the send's own checks once, then scope, pair
    /// limits, policy and inbox capacity per subscriber, where a refusal counts for that subscriber alone
    pub(crate) async fn publish(
        &mut self,
        from: &str,
        params: &Map<String, Value>,
        origin: Origin<'_>,
    ) -> Result<Value, RpcError> {
        let SendFields {
            sender,
            sender_tty,
            unverified,
            now,
            client_id,
            body,
            kind,
            data_class,
            mime,
            ttl,
            attachments,
            ..
        } = self.send_fields(from, params, origin).await?;
        if params.contains_key("require_reply") {
            return Err(RpcError::invalid_params(
                "a publish requires no reply: ask the agent whose answer you need",
            ));
        }
        if params.contains_key("live") {
            return Err(RpcError::invalid_params("live goes only on a send"));
        }
        if kind == "reply" || params.contains_key("reply_to") {
            return Err(RpcError::invalid_params(
                "a publish is not a reply: answer a published message with a reply to its publisher",
            ));
        }
        if params
            .get("to")
            .and_then(Value::as_str)
            .is_some_and(|to| to.contains("#obj."))
        {
            return Err(RpcError::invalid_params(
                "objectives topics are published by the relay alone",
            ));
        }
        let world = self.world().await?;
        let topic = self.seen_topic(&world, &sender, params.get("to")).await?;
        let named = topic.address();
        if !topic.admits(&world, &sender) {
            return Err(no_topic(Some(&json!(named))));
        }
        if !topic.takes_from(&world, &sender) {
            return Err(self
                .refuse(
                    from,
                    ErrorCode::ScopeRefused,
                    format!("{named} is publish-restricted: only its owner, the owner's ancestors and members added with publish post to it"),
                    None,
                    json!({"topic": named}),
                )
                .await?);
        }
        let requested = self
            .thread_ref(
                from,
                crate::session::clean_text(params.get("thread"), "thread", 64)?,
            )
            .await?;
        let mut paths: Vec<&str> = attachments.iter().map(String::as_str).collect();
        paths.sort_unstable();
        let payload_hash = crate::claims::hash(
            &json!([
                topic.rate_key(),
                body,
                kind,
                requested,
                data_class,
                paths,
                mime,
                ttl
            ])
            .to_string(),
        );
        if let Some(client_id) = &client_id
            && let Some(mut earlier) = self.repeated(from, client_id, &payload_hash, now).await?
        {
            earlier["duplicate"] = json!(true);
            return Ok(earlier);
        }
        let continues = match &requested {
            Some(thread) => {
                self.count(
                    "SELECT COUNT(*) AS n FROM messages WHERE thread = ?",
                    &[s(thread)],
                )
                .await?
                    > 0
            }
            None => false,
        };
        let thread = requested.unwrap_or_else(|| new_id("thr", now));
        if continues && !self.thread_member(&thread, from).await? {
            return Err(RpcError::new(
                ErrorCode::NotFound,
                format!("no thread {thread} to continue"),
            ));
        }
        let hop = if sender_tty == Some(1) {
            0
        } else {
            match integer(&sender, "last_received_at") {
                Some(at) if at >= now - LIMITS.causal_window_s as i64 * 1000 => {
                    integer(&sender, "last_received_hop").unwrap_or(0) + 1
                }
                _ => 0,
            }
        };
        let addressed = [named.clone()];
        self.check_send(
            &SendGuard {
                sender: &sender,
                recipients: &[],
                addressed: &addressed,
                topic: Some(&named),
                thread: &thread,
                hop,
                has_parent: false,
                tty: sender_tty,
                fan_out: &[],
            },
            now,
        )
        .await?;
        let agent = kind_of(&sender) == "agent";
        if agent {
            self.tree_guard(&sender, 1, now, &addressed, Some(&named))
                .await?;
        }
        let rate_key = topic.rate_key();
        self.topic_rate(from, &rate_key, &named, now).await?;

        let mut refusals: Vec<(&Row, ErrorCode)> = Vec::new();
        let mut reachable = Vec::new();
        for row in self.unmuted(&world, &topic, &sender).await? {
            let to = row_id(row);
            if world.refusal(from, to, unverified, false).is_some() {
                let known = agent && world.authority(from, to);
                refusals.push((
                    row,
                    if known {
                        ErrorCode::ScopeRefused
                    } else {
                        ErrorCode::NotFound
                    },
                ));
            } else if self.unjudged(&sender, to).await? {
                refusals.push((row, ErrorCode::JudgeRefused));
            } else {
                reachable.push(row);
            }
        }
        let checked = self
            .fan_out_refusals(&world, &sender, &reachable, now)
            .await?;
        let mut accepted = Vec::new();
        for (row, refusal) in reachable.into_iter().zip(checked) {
            match refusal {
                Some(code) => refusals.push((row, code)),
                None => accepted.push(row),
            }
        }

        let id = new_id("msg", now);
        let expires = now.saturating_add(ttl.saturating_mul(1000));
        let seq = topic.seq + 1;
        let attached: Value = attachments
            .iter()
            .map(|path| json!({"kind": "path", "path": path}))
            .collect();
        let result = transaction(self.store.clone(), async {
            self.store
                .all(
                    "INSERT INTO messages (id, thread, reply_to, kind, from_ep, to_addr, body, mime, data_class, attachments, hop, created_at, expires_at, sender_tty, require_reply, link_parent, via, topic_seq) VALUES (?, ?, NULL, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, NULL, NULL, ?, ?)",
                    &[
                        s(&id),
                        s(&thread),
                        s(kind),
                        s(from),
                        s(&named),
                        s(body),
                        s(&mime),
                        s(data_class),
                        s(attached.to_string()),
                        SqlValue::Int(hop),
                        SqlValue::Int(now),
                        SqlValue::Int(expires),
                        sender_tty.map_or(SqlValue::Null, SqlValue::Int),
                        s(&named),
                        SqlValue::Int(seq),
                    ],
                )
                .await?;
            self.store
                .all(
                    "UPDATE topics SET seq = ?, last_at = ? WHERE id = ?",
                    &[SqlValue::Int(seq), SqlValue::Int(now), s(&topic.id)],
                )
                .await?;
            let seqs = self
                .insert_deliveries(&id, from, &accepted, expires, now)
                .await?;
            let mut queued = 0;
            let mut deliveries = Vec::new();
            for row in &accepted {
                let state = presence(row, now);
                let mut delivery = json!({
                    "endpoint": row_id(row), "address": address(row), "seq": seqs.get(row_id(row)),
                    "offline": state == "offline", "last_seen": integer(row, "last_seen").and_then(timestamp),
                });
                if matches!(state, "offline" | "hibernated") {
                    queued += 1;
                    delivery["queued"] = json!(true);
                }
                deliveries.push(delivery);
            }
            let read: Vec<String> = std::iter::once(from)
                .chain(accepted.iter().map(|row| row_id(row)))
                .map(str::to_owned)
                .collect();
            self.move_cursors(&topic, seq, &read).await?;
            for key in agent
                .then(|| Self::tree_of(&sender))
                .into_iter()
                .chain([rate_key])
            {
                self.store
                    .all(
                        "INSERT INTO tree_events (tree, at) VALUES (?, ?)",
                        &[s(key), SqlValue::Int(now)],
                    )
                    .await?;
            }
            if topic.retain > 0 {
                self.store
                    .all(
                        "INSERT INTO topic_retained (topic, seq, message_id) VALUES (?, ?, ?)",
                        &[s(&topic.id), SqlValue::Int(seq), s(&id)],
                    )
                    .await?;
                self.store
                    .all(
                        "DELETE FROM topic_retained WHERE topic = ? AND seq <= ?",
                        &[s(&topic.id), SqlValue::Int(seq - topic.retain)],
                    )
                    .await?;
            }
            let reached = accepted.len() - queued;
            let mut result = json!({"id": id, "thread": thread, "hop": hop, "topic": named, "seq": seq, "reached": reached, "queued": queued, "refused": refusals.len(), "deliveries": []});
            let shown: Vec<Value> = refusals
                .iter()
                .filter(|(row, _)| match kind_of(&sender) {
                    "human" => !unverified,
                    "agent" => {
                        world.sees(from, row_id(row)) || world.authority(from, row_id(row))
                    }
                    _ => false,
                })
                .map(|(row, code)| json!({"address": address(row), "code": code}))
                .collect();
            if !shown.is_empty() {
                result["refusals"] = json!(shown);
            }
            if let Some(client_id) = &client_id {
                self.store
                    .all(
                        "INSERT OR REPLACE INTO idempotency (from_ep, client_id, payload_hash, result, created_at) VALUES (?, ?, ?, ?, ?)",
                        &[
                            s(from),
                            s(client_id),
                            s(&payload_hash),
                            s(result.to_string()),
                            SqlValue::Int(now),
                        ],
                    )
                    .await?;
            }
            result["deliveries"] = json!(deliveries);
            let mut detail = json!({"topic": named, "kind": kind, "bytes": body.len(), "hop": hop, "thread": thread, "data_class": data_class, "reached": reached, "queued": queued, "refused": refusals.len()});
            if !refusals.is_empty() {
                let mut codes: Vec<ErrorCode> = Vec::new();
                for (_, code) in &refusals {
                    if !codes.contains(code) {
                        codes.push(*code);
                    }
                }
                detail["codes"] = json!(codes);
            }
            self.audit("publish", Some(from), Some(&id), detail).await?;
            for row in &accepted {
                self.detect_ping_pong(&sender, row, now).await?;
            }
            Ok::<_, RpcError>(result)
        })
        .await?;
        for row in &accepted {
            let id = row_id(row);
            self.state.wake(id);
            if text(row, "status_state") == Some("done") {
                self.delivered(id).await;
            } else if crate::wake::broker_wakes(row) {
                self.wakers.kick(id);
            }
        }
        let to: Vec<String> = accepted.iter().map(|row| address(row)).collect();
        self.notify_watchers(json!({"type": "message", "id": result["id"], "thread": result["thread"], "kind": kind, "from": address(&sender), "to": to, "hop": hop, "via": named}))
            .await;
        Ok(result)
    }

    /// whether `value` names a topic of the org's hub; refused when this broker has no hub or the hub serves no topics
    fn global_topic(&self, value: Option<&Value>) -> Result<bool, RpcError> {
        if topic_ref(value)?.org.is_none() {
            return Ok(false);
        }
        let named = value.and_then(Value::as_str).unwrap_or_default().trim();
        match self.bridge() {
            None => Err(RpcError::new(
                ErrorCode::NotFound,
                format!(
                    "no topic {named}: this broker is not linked to a hub ({CLI_NAME} cloud enable)"
                ),
            )),
            Some(bridge) if !bridge.topics() => Err(RpcError::new(
                ErrorCode::Unavailable,
                format!(
                    "the hub does not serve topics, so {named} cannot be reached; local topics are local/#<name>"
                ),
            )),
            Some(_) => Ok(true),
        }
    }

    /// leaves a method on a global topic for the hub to run as the connection's endpoint, once the core is released
    async fn forward_topic(
        &mut self,
        conn: ConnectionId,
        method: &str,
        params: &Map<String, Value>,
        then: TopicAnswer,
    ) -> Result<Value, RpcError> {
        let bridge = self.bridge().ok_or_else(RpcError::internal)?;
        let connection = self.connection(conn)?;
        let from = match connection.lineage.clone().or(connection.endpoint.clone()) {
            Some(id) if !id.is_empty() => id,
            _ => self.human_id().await?.ok_or_else(RpcError::internal)?,
        };
        let sender = self.must_endpoint(&from).await?;
        if !self.mirrored(&bridge.config.mirror, &sender) {
            return Err(RpcError::new(
                ErrorCode::PolicyRefused,
                format!(
                    "{} is not mirrored to the hub (the bridge's mirror selectors), so it can't reach global topics",
                    address(&sender)
                ),
            ));
        }
        let handle = if kind_of(&sender) == "human" {
            ""
        } else {
            text(&sender, "handle").unwrap_or_default()
        };
        let mut request = json!({"from": handle, "method": method, "params": params});
        if method == "publish" {
            if params.get("data_class") == Some(&json!("private")) && !bridge.config.private_ok {
                return Err(RpcError::new(
                    ErrorCode::DataClassRefused,
                    "a private message stays on this machine; allow private messages in the bridge configuration to publish them",
                ));
            }
            if params.contains_key("attachments") {
                return Err(RpcError::invalid_params(
                    "a global topic takes no attachments",
                ));
            }
            if let Some(secret) = params
                .get("body")
                .and_then(Value::as_str)
                .and_then(find_secret)
            {
                return Err(RpcError::new(
                    ErrorCode::SecretRefused,
                    format!(
                        "the message looks like it carries a credential ({secret}); send a reference instead"
                    ),
                ));
            }
        }
        if let Mode::Human { tty } = connection.mode {
            request["tty"] = json!(tty);
        }
        if connection.lineage.is_some() && !connection.own {
            request["narrow"] = json!(true);
        }
        self.hub_job = Some(HubJob::Topic {
            bridge,
            request,
            then,
        });
        Ok(Value::Null)
    }

    /// a publish the hub accepted for a local endpoint, kept with no deliveries so a subscriber's reply to it is known here
    pub(crate) async fn record_publish(
        &self,
        from: &str,
        params: &Map<String, Value>,
        result: &Value,
    ) -> Result<(), RpcError> {
        let Some(id) = result["id"].as_str().filter(|_| result["held"].is_null()) else {
            return Ok(());
        };
        let now = now_ms();
        let ttl = params
            .get("ttl_s")
            .and_then(whole)
            .unwrap_or(LIMITS.ttl_default_s as i64);
        let given = |key: &str, default: &str| {
            s(params.get(key).and_then(Value::as_str).unwrap_or(default))
        };
        let topic = s(result["topic"].as_str().unwrap_or_default());
        self.store
            .all(
                "INSERT OR IGNORE INTO messages (id, thread, reply_to, kind, from_ep, to_addr, body, mime, data_class, attachments, hop, created_at, expires_at, sender_tty, via) VALUES (?, ?, NULL, ?, ?, ?, ?, ?, ?, '[]', ?, ?, ?, NULL, ?)",
                &[
                    s(id),
                    s(result["thread"].as_str().unwrap_or_default()),
                    given("kind", "message"),
                    s(from),
                    topic.clone(),
                    given("body", ""),
                    given("mime", "text/markdown"),
                    given("data_class", "public"),
                    SqlValue::Int(result["hop"].as_i64().unwrap_or(0)),
                    SqlValue::Int(now),
                    SqlValue::Int(now + ttl * 1000),
                    topic,
                ],
            )
            .await?;
        Ok(())
    }
}
