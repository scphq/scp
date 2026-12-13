//! Decisions: context, asks, wakes, side chats, batches and cycle upkeep.
use super::query::{add_days, today_in};
use super::records::{CommentRow, LinkRow};
use super::review::write::{BatchStep, match_handback};
use super::*;
use crate::sql_args;
use crate::types::{
    ObjCategory, ObjEventType, ObjPrincipalKind, ObjPrincipalView, ObjPrincipals, ObjStatus,
};
use indexmap::IndexMap;
use std::collections::HashSet;

#[derive(Clone, Debug)]
pub(super) struct ReviewWake {
    pub delivery: usize,
    pub op: Option<usize>,
    pub keys: IndexMap<String, bool>,
    event: usize,
    key: i64,
    target: String,
    round: String,
    live: bool,
}

/// rows a bulk change reads or writes per statement
const RELEASE_PAGE: i64 = 200;
/// methods a batch refuses: a batch never sends a message the host must carry
const NOT_BATCHED: &[&str] = &[
    "obj_batch",
    "obj_ask",
    "obj_chat_send",
    "obj_chat_state",
    "obj_chat_reply",
    "obj_grant_map",
    "obj_ask_sent",
    "obj_answered",
    "obj_chat_unsend",
    "obj_chat_sent",
    "obj_idem_store",
    "obj_chat_failed",
];
const WAKE_DEBOUNCE_MS: i64 = 60_000;
/// what a chat seed as of an earlier event cannot know: counts, rollups and flags derived from the item's present
const AS_OF_DERIVED: &[&str] = &[
    "excerpt",
    "health_stale",
    "overdue",
    "rollup",
    "subscribers",
    "subscribed",
    "blocked",
    "relations_count",
    "comments_count",
    "links_count",
    "updated_at",
    "version",
    "decision_reason",
    "hidden_projects",
    "projects_truncated",
    "health_at",
    "started_at",
    "completed_at",
    "canceled_at",
    "archived_at",
    "last_agent",
];
const WAKES_PER_HOUR: f64 = 20.0;
const WAKES_PER_CALLER_HOUR: f64 = 60.0;
const CHAT_IDLE_MS: i64 = 6 * 3_600_000;
/// harnesses whose sessions fork natively (`--resume <id> --fork-session`); a `claude-*` label counts as claude
const FORK_HARNESSES: &[&str] = &["claude"];
const MAX_SAFE_INTEGER: i64 = 9_007_199_254_740_991;
const ASK_TTL_MS: i64 = 7 * 86_400_000;

fn status_cat(status: &Value) -> Option<ObjCategory> {
    let status: ObjStatus = status.as_str()?.parse().ok()?;
    Some(match status {
        ObjStatus::Backlog => ObjCategory::Backlog,
        ObjStatus::Planned | ObjStatus::Paused => ObjCategory::Unstarted,
        ObjStatus::InProgress => ObjCategory::Started,
        ObjStatus::Completed => ObjCategory::Completed,
        ObjStatus::Canceled => ObjCategory::Canceled,
    })
}

/// `Number.isInteger(n)`.
fn js_integer(n: f64) -> Option<i64> {
    (n.is_finite() && n.fract() == 0.0).then_some(n as i64)
}

/// `s.replace(/\s+/g, " ")`.
fn collapse_ws(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut gap = false;
    for c in s.chars() {
        if js_space(c) {
            if !gap {
                out.push(' ');
            }
            gap = true;
        } else {
            out.push(c);
            gap = false;
        }
    }
    out
}

/// A record of the item, by its alias `t`, written at or before the anchor event and not changed after it: the events that wrote
/// it carry its id. Binds the anchor seq twice.
fn recorded_by(t: &str) -> String {
    format!(
        "EXISTS (SELECT 1 FROM obj_events e WHERE e.item = {t}.item AND e.seq <= ? AND length(replace(e.record, '\"id\":\"' || {t}.id || '\"', '')) < length(e.record)) AND NOT EXISTS (SELECT 1 FROM obj_events e WHERE e.item = {t}.item AND e.seq > ? AND length(replace(e.record, '\"id\":\"' || {t}.id || '\"', '')) < length(e.record))"
    )
}

/// `addDays(date, n)`; a stored date it cannot read is a storage failure.
fn day(date: &str, n: i64) -> Res<String> {
    add_days(date, n).ok_or_else(|| sql::storage(format!("{date} is no date")))
}

/// A space's `chat_retention_days` from its stored settings, read the way SQLite's `json_extract` arithmetic reads it.
fn retention_days(settings: Option<&str>) -> f64 {
    let value = settings
        .and_then(|t| serde_json::from_str::<Value>(t).ok())
        .and_then(|v| v.get("chat_retention_days").cloned());
    match value {
        Some(Value::Number(n)) => n.as_f64().unwrap_or(30.0),
        Some(Value::String(s)) => {
            let n = str_number(&s);
            if n.is_nan() { 0.0 } else { n }
        }
        Some(Value::Bool(b)) => f64::from(u8::from(b)),
        _ => 30.0,
    }
}

fn is_obj(v: Option<&Value>) -> Option<&Map<String, Value>> {
    v.and_then(Value::as_object)
}

fn to_map<T: serde::Serialize>(v: &T) -> Map<String, Value> {
    match serde_json::to_value(v) {
        Ok(Value::Object(m)) => m,
        _ => Map::new(),
    }
}

fn opt(v: Option<String>) -> Value {
    v.map_or(Value::Null, Value::from)
}

fn param<'a>(p: &'a Params, key: &str) -> &'a Value {
    p.get(key).unwrap_or(&Value::Null)
}

fn not_found() -> RelayError {
    err(ErrorCode::NotFound, "no such item or space")
}

/// A batch op's error, named by its op; a storage failure too, which stays one.
pub(super) fn op_error(e: RelayError, i: usize) -> RelayError {
    let mut detail = e.detail.unwrap_or_default();
    detail.insert("op".into(), json!(i));
    RelayError {
        code: e.code,
        message: format!("op {i}: {}", e.message),
        retry_after_s: e.retry_after_s,
        detail: Some(detail),
    }
}

/// A cycle record and its data.
struct Cyc {
    row: RecordRow,
    d: Value,
}

impl Cyc {
    fn text(&self, key: &str) -> String {
        self.d
            .get(key)
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned()
    }

    fn starts_on(&self) -> String {
        self.text("starts_on")
    }

    fn ends_on(&self) -> String {
        self.text("ends_on")
    }

    fn number(&self) -> f64 {
        self.d.get("number").and_then(Value::as_f64).unwrap_or(0.0)
    }
}

/// The items a context lists beside its item, and how many it could not show.
struct Related<'a> {
    own: &'a str,
    seen: &'a HashSet<String>,
    limit: usize,
    rows: Vec<(ItemRow, String)>,
    visited: HashSet<String>,
    hidden: i64,
}

impl Related<'_> {
    async fn add(&mut self, obj: &Objectives, id: Option<&str>, relation: &str) -> Res<()> {
        let Some(id) = id.filter(|i| !i.is_empty()) else {
            return Ok(());
        };
        if id == self.own || !self.visited.insert(id.to_owned()) {
            return Ok(());
        }
        let Some(row) = obj.item_row(id).await? else {
            return Ok(());
        };
        if !self.seen.contains(&row.space) {
            self.hidden += 1;
            return Ok(());
        }
        if self.rows.len() < self.limit {
            self.rows.push((row, relation.to_owned()));
        }
        Ok(())
    }
}

impl Objectives {
    /// The endpoint a wake of an item reaches: its previous agent while there is no current one, the current one is gone, or the
    /// previous one is its spawn descendant or handed the item up by a release; otherwise its agent.
    pub async fn wake_target(
        &self,
        id: Option<&str>,
        agent: Option<&str>,
        last_agent: Option<&str>,
    ) -> Res<Option<String>> {
        self.wake_target_at(id, agent, last_agent, None).await
    }

    /// `wake_target` as of an event: a release after it does not count.
    async fn wake_target_at(
        &self,
        id: Option<&str>,
        agent: Option<&str>,
        last_agent: Option<&str>,
        upto: Option<i64>,
    ) -> Res<Option<String>> {
        if let Some(last) = last_agent.filter(|l| !l.is_empty()) {
            let take = match agent.filter(|a| !a.is_empty()) {
                None => true,
                Some(a) => {
                    self.host.ancestors(last).await.iter().any(|x| x == a)
                        || (upto.is_none() && self.gone(a).await)
                        || self.released_from(id, agent, last, upto).await?
                }
            };
            if take {
                return Ok(Some(last.to_owned()));
            }
        }
        Ok(agent.map(str::to_owned))
    }

    /// whether an endpoint is gone: retired, or no longer addressable
    async fn gone(&self, ep: &str) -> bool {
        self.host.endpoint(ep).await.is_some_and(|s| s.retired)
            || !self
                .host
                .principal(ep)
                .await
                .and_then(|p| p.address)
                .is_some_and(|a| !a.is_empty())
    }

    /// `wakeTarget(item)` of an item row.
    pub(crate) async fn wake_target_row(&self, item: &ItemRow) -> Res<Option<String>> {
        self.wake_target(
            Some(&item.id),
            item.agent.as_deref(),
            item.last_agent.as_deref(),
        )
        .await
    }

    /// The `changes` of an item's `assigned` events up to `upto`, newest first, a page at a time, until `pick` answers.
    async fn newest_assignment<T>(
        &self,
        item: &str,
        upto: i64,
        pick: impl Fn(&Value) -> Option<T> + Send,
    ) -> Res<Option<T>> {
        let mut before = upto.saturating_add(1);
        loop {
            let rows = self
                .sql
                .all(
                    "SELECT seq, changes FROM obj_events WHERE item = ? AND seq < ? AND type = 'assigned' ORDER BY seq DESC LIMIT 200",
                    &sql_args![item, before],
                )
                .await?;
            for row in &rows {
                before = row.int("seq")?;
                let changes = json_stored(row.opt_str("changes")?.as_deref(), json!({}))?;
                if let Some(found) = pick(&changes) {
                    return Ok(Some(found));
                }
            }
            if rows.len() < 200 {
                return Ok(None);
            }
        }
    }

    /// whether the item's agent took it from `last_agent` by a release: a lane that ended handed it up, and the lane is gone now
    async fn released_from(
        &self,
        id: Option<&str>,
        agent: Option<&str>,
        last: &str,
        upto: Option<i64>,
    ) -> Res<bool> {
        let Some(id) = id.filter(|i| !i.is_empty()) else {
            return Ok(false);
        };
        let live = self
            .host
            .principal(last)
            .await
            .and_then(|p| p.address)
            .is_some_and(|a| !a.is_empty());
        if live {
            return Ok(false);
        }
        let to = agent.map_or(Value::Null, Value::from);
        let last = Value::from(last);
        let found = self
            .newest_assignment(id, upto.unwrap_or(MAX_SAFE_INTEGER), |changes| {
                let change = changes.get("agent").filter(|c| truthy(c))?;
                Some(change.get("from") == Some(&last) && change.get("to") == Some(&to))
            })
            .await?;
        Ok(found == Some(true))
    }

    /// an item's previous agent as of an event: the agent the newest change of agent up to it moved away from
    async fn last_agent_at(&self, item: &str, seq: i64) -> Res<Option<String>> {
        self.newest_assignment(item, seq, |changes| {
            changes
                .get("agent")
                .and_then(|a| a.get("from"))
                .and_then(Value::as_str)
                .map(str::to_owned)
        })
        .await
    }

    /// how a wake would reach an endpoint
    fn wakeable(state: Option<&ObjEndpointState>) -> &'static str {
        let Some(state) = state else {
            return "unwakeable";
        };
        let declined = state.declined.as_deref();
        if state.retired || declined == Some("unresumable") || declined == Some("gone") {
            return "unwakeable";
        }
        if state.waking {
            return "waking";
        }
        if state.presence == "online" {
            return "awake";
        }
        if state.presence == "idle"
            || state.presence == "hibernated"
            || state.revivable
            || state.wake.as_deref().is_some_and(|w| !w.is_empty())
        {
            return "sleeping";
        }
        if state.stale {
            "unwakeable"
        } else {
            "sleeping"
        }
    }

    pub(crate) fn context<'b>(
        &'b self,
        ctx: &'b mut Ctx,
        p: &'b Params,
    ) -> BoxFuture<'b, Res<Value>> {
        Box::pin(self.context_now(ctx, p))
    }

    async fn context_now(&self, ctx: &mut Ctx, p: &Params) -> Res<Value> {
        self.context_as_of(ctx, p, None).await
    }

    /// The decision context; `as_of` (`(seq, at)`, for a side chat's seed) leaves out what came after that event.
    pub(crate) async fn context_as_of(
        &self,
        ctx: &mut Ctx,
        p: &Params,
        as_of: Option<(i64, i64)>,
    ) -> Res<Value> {
        let found = self.item(ctx, param(p, "item"), "item").await?;
        let events_n = p.get("events").map_or(20.0, js_to_number);
        let related_n = p.get("related").map_or(20.0, js_to_number);
        let Some(events_n) = js_integer(events_n).filter(|n| (1..=100).contains(n)) else {
            return Err(invalid("events is 1 to 100"));
        };
        let Some(related_n) = js_integer(related_n).filter(|n| (1..=50).contains(n)) else {
            return Err(invalid("related is 1 to 50"));
        };
        self.maintain(ctx, &found.space).await?;
        let item = self.item_row(&found.item.id).await?.ok_or_else(not_found)?;
        let space = self
            .space_by_id(&found.space.row.id)
            .await?
            .ok_or_else(not_found)?;
        let anchor = as_of.map_or(MAX_SAFE_INTEGER, |(seq, _)| seq);
        let at_anchor = |t: &str| {
            if as_of.is_some() {
                format!(" AND {}", recorded_by(t))
            } else {
                String::new()
            }
        };
        let anchor_args = |args: &mut Vec<SqlValue>| {
            if as_of.is_some() {
                args.push(anchor.into());
                args.push(anchor.into());
            }
        };
        let reviews = as_of.is_none() && p.get("reviews") == Some(&Value::Bool(true));
        let current = self
            .views_with_reviews(std::slice::from_ref(&item), &ctx.caller, true, reviews)
            .await?
            .into_iter()
            .next()
            .ok_or_else(not_found)?;
        let mut view = to_map(&current);
        if let Some((seq, _)) = as_of {
            let mut later = Vec::new();
            let mut before = MAX_SAFE_INTEGER;
            loop {
                let page = self
                    .sql
                    .all(
                        "SELECT seq, changes, record FROM obj_events WHERE item = ? AND seq > ? AND seq < ? ORDER BY seq DESC LIMIT 5000",
                        &sql_args![&item.id, seq, before],
                    )
                    .await?;
                let full = page.len() == 5000;
                if let Some(last) = page.last() {
                    before = last.int("seq")?;
                }
                later.extend(page);
                if !full {
                    break;
                }
            }
            for e in later {
                let Value::Object(changes) =
                    json_stored(e.opt_str("changes")?.as_deref(), json!({}))?
                else {
                    continue;
                };
                let of_record = e.opt_str("record")?.is_some();
                for (field, change) in changes {
                    if field == "external" {
                        if of_record {
                            continue;
                        }
                        let current = view.get("external").cloned().unwrap_or(json!({}));
                        view.insert(field, super::external::rewound(&current, &change));
                        continue;
                    }
                    if field == "initiatives"
                        && let Some(Value::Array(now)) = view.get("initiatives")
                    {
                        let side = |k: &str| change.get(k).and_then(Value::as_array).cloned();
                        let from = side("from").unwrap_or_default();
                        let to = side("to").unwrap_or_default();
                        let mut was: Vec<Value> = now
                            .iter()
                            .filter(|id| !to.contains(id) || from.contains(id))
                            .cloned()
                            .collect();
                        for id in from {
                            if !was.contains(&id) {
                                was.push(id);
                            }
                        }
                        view.insert(field, Value::Array(was));
                        continue;
                    }
                    if field == "id" || !view.contains_key(&field) {
                        continue;
                    }
                    match change.get("from") {
                        Some(from) => {
                            view.insert(field, from.clone());
                        }
                        None => {
                            view.shift_remove(&field);
                        }
                    }
                }
            }
            let key = view
                .get("ext_key")
                .and_then(Value::as_str)
                .map(str::to_owned);
            let current = view.get("external").cloned().unwrap_or(json!({}));
            view.insert(
                "external".into(),
                super::external::with_key(&current, key.as_deref()),
            );
            for field in AS_OF_DERIVED {
                view.shift_remove(*field);
            }
            if let Some(Value::Array(ids)) = view.get("initiatives").cloned() {
                let mut shown = Vec::new();
                for id in ids {
                    if let Some(i) = id.as_str()
                        && self.readable(&ctx.caller, i).await?
                    {
                        shown.push(id);
                    }
                }
                view.insert("initiatives".into(), Value::Array(shown));
            }
            let was = if view.get("kind").and_then(Value::as_str) == Some("issue") {
                let state = view.get("state").and_then(Value::as_str);
                space
                    .st
                    .iter()
                    .find(|x| Some(x.id.as_str()) == state)
                    .map(|x| x.category)
            } else {
                view.get("status").and_then(status_cat)
            };
            match was {
                Some(c) => {
                    view.insert("state_category".into(), Value::from(c.as_str()));
                }
                None => {
                    view.shift_remove("state_category");
                }
            }
        }
        let (then_agent, then_last) = match as_of {
            Some((seq, _)) => (
                view.get("agent").and_then(Value::as_str).map(str::to_owned),
                self.last_agent_at(&item.id, seq).await?,
            ),
            None => (item.agent.clone(), item.last_agent.clone()),
        };
        let owner = match as_of {
            Some(_) => view.get("owner").and_then(Value::as_str).map(str::to_owned),
            None => item.owner.clone(),
        };
        let mut principals: Vec<String> = [
            owner,
            then_agent.clone(),
            then_last.clone(),
            Some(item.creator.clone()),
        ]
        .into_iter()
        .flatten()
        .collect();
        if let Some(latest) = current.review.and_then(|r| r.latest) {
            principals.extend([latest.requested_by, latest.reviewer]);
        }
        let target = self
            .wake_target_at(
                Some(&item.id),
                then_agent.as_deref(),
                then_last.as_deref(),
                as_of.map(|(seq, _)| seq),
            )
            .await?;
        let state = match &target {
            Some(t) => self.host.endpoint(t).await,
            None => None,
        };
        let agents: Vec<String> = [then_agent.clone(), then_last.clone()]
            .into_iter()
            .flatten()
            .filter(|a| !a.is_empty())
            .collect();
        let mut question: Option<Map<String, Value>> = None;
        let asked = if agents.is_empty() {
            None
        } else {
            let mut args = vec![SqlValue::from(&item.id)];
            anchor_args(&mut args);
            args.push(SqlValue::json_list(&agents));
            sql::one(
                self.sql(),
                &format!(
                    "SELECT id, author, body, created_at FROM obj_comments c WHERE item = ? AND kind = 'question' AND deleted_at IS NULL{}
           AND author IN (SELECT value FROM json_each(?)) ORDER BY created_at DESC, id DESC LIMIT 1",
                    at_anchor("c")
                ),
                &args,
            )
            .await?
        };
        if let Some(asked) = asked {
            let asked_seq = sql::one(
                self.sql(),
                "SELECT MIN(seq) AS s FROM obj_events WHERE item = ? AND length(replace(record, '\"id\":\"' || ? || '\"', '')) < length(record)",
                &sql_args![&item.id, asked.str("id")?],
            )
            .await?
            .map(|r| r.opt_int("s"))
            .transpose()?
            .flatten()
            .unwrap_or(0);
            let mut answered = false;
            let mut after = String::new();
            'pages: loop {
                let authors = self
                    .sql
                    .all(
                        "SELECT DISTINCT author FROM obj_comments c WHERE item = ? AND deleted_at IS NULL AND kind IN ('comment', 'decision', 'ask')
           AND author NOT IN (SELECT value FROM json_each(?)) AND author > ?
           AND (SELECT MIN(e.seq) FROM obj_events e WHERE e.item = c.item AND length(replace(e.record, '\"id\":\"' || c.id || '\"', '')) < length(e.record)) BETWEEN ? AND ?
           ORDER BY author LIMIT 100",
                        &sql_args![
                            &item.id,
                            SqlValue::json_list(&agents),
                            &after,
                            asked_seq + 1,
                            anchor
                        ],
                    )
                    .await?;
                for r in &authors {
                    after = r.str("author")?;
                    let kind = self.host.principal(&after).await.map(|p| p.kind);
                    if matches!(
                        kind,
                        Some(ObjPrincipalKind::Human | ObjPrincipalKind::Member)
                    ) {
                        answered = true;
                        break 'pages;
                    }
                }
                if authors.len() < 100 {
                    break;
                }
            }
            if !answered {
                let mut q = Map::new();
                q.insert("text".into(), asked.str("body")?.into());
                q.insert("kind".into(), "question".into());
                q.insert("by".into(), asked.str("author")?.into());
                q.insert("at".into(), opt(iso(Some(asked.int("created_at")?))));
                q.insert("comment".into(), asked.str("id")?.into());
                question = Some(q);
            }
        }
        if question.is_none()
            && as_of.is_none()
            && let (Some(status), Some(t)) =
                (state.as_ref().and_then(|s| s.status.as_ref()), &target)
            && (status.state == "blocked" || status.state == "waiting")
        {
            let mut q = Map::new();
            q.insert("text".into(), status.note.clone().into());
            q.insert("kind".into(), "status".into());
            q.insert("by".into(), t.clone().into());
            q.insert(
                "at".into(),
                opt(state.as_ref().and_then(|s| s.status_at.clone())),
            );
            question = Some(q);
        }
        let state_now = match as_of {
            Some(_) => view.get("state").and_then(Value::as_str).map(str::to_owned),
            None => item.state.clone(),
        };
        if question.is_none()
            && item.kind == crate::types::ObjKind::Issue
            && let Some(st) = space
                .st
                .iter()
                .find(|x| Some(&x.id) == state_now.as_ref() && x.needs_human)
        {
            let mut q = Map::new();
            q.insert("text".into(), st.name.clone().into());
            q.insert("kind".into(), "state".into());
            q.insert(
                "by".into(),
                then_agent
                    .clone()
                    .unwrap_or_else(|| item.creator.clone())
                    .into(),
            );
            q.insert(
                "at".into(),
                opt(iso(Some(as_of.map_or(item.updated_at, |(_, at)| at)))),
            );
            question = Some(q);
        }
        let mut args = vec![SqlValue::from(&item.id)];
        anchor_args(&mut args);
        let last_comment = sql::one(
            self.sql(),
            &format!(
                "SELECT kind, body, author, created_at FROM obj_comments c WHERE item = ? AND kind IN ('handback', 'answer') AND deleted_at IS NULL{}
       ORDER BY created_at DESC, id DESC LIMIT 1",
                at_anchor("c")
            ),
            &args,
        )
        .await?;
        let last_update = sql::one(
            self.sql(),
            &format!(
                "SELECT * FROM obj_records r WHERE item = ? AND type = 'update'{} ORDER BY created_at DESC, id DESC LIMIT 1",
                at_anchor("r")
            ),
            &args,
        )
        .await?
        .map(|r| RecordRow::from_row(&r))
        .transpose()?;
        let mut last: Option<Map<String, Value>> = None;
        let comment_at = last_comment
            .as_ref()
            .map(|c| c.int("created_at"))
            .transpose()?;
        if let (Some(c), Some(at)) = (&last_comment, comment_at)
            && last_update.as_ref().is_none_or(|u| at >= u.created_at)
        {
            let mut l = Map::new();
            l.insert("kind".into(), c.str("kind")?.into());
            l.insert("text".into(), c.str("body")?.into());
            l.insert("by".into(), c.str("author")?.into());
            l.insert("at".into(), opt(iso(Some(at))));
            last = Some(l);
        } else if let Some(u) = &last_update {
            let d = json_stored(Some(&u.data), json!({"body": "", "health": "on_track"}))?;
            let mut l = Map::new();
            l.insert("kind".into(), "update".into());
            if let Some(body) = d.get("body") {
                l.insert("text".into(), body.clone());
            }
            l.insert("by".into(), u.created_by.clone().into());
            l.insert("at".into(), opt(iso(Some(u.created_at))));
            if let Some(health) = d.get("health") {
                l.insert("health".into(), health.clone());
            }
            last = Some(l);
        }
        if let Some(by) = last.as_ref().and_then(|l| l.get("by")) {
            principals.push(js_string(by));
        }
        if let Some(by) = question.as_ref().and_then(|q| q.get("by")) {
            principals.push(js_string(by));
        }
        let prs: Vec<Value> = self
            .sql
            .all(
                &format!(
                    "SELECT * FROM obj_links l WHERE item = ? AND kind = 'pr' AND removed_at IS NULL{} ORDER BY updated_at DESC, id DESC LIMIT ?",
                    at_anchor("l")
                ),
                &{
                    let mut a = args.clone();
                    a.push((self.limits.obj_links_max as i64).into());
                    a
                },
            )
            .await?
            .iter()
            .map(|l| self.link_view(&LinkRow::from_row(l)?))
            .collect::<Res<_>>()?;
        let prs = self.with_external(prs, "link", None).await?;
        let mut activity = Vec::new();
        for e in self
            .sql
            .all(
                "SELECT * FROM obj_events WHERE item = ? AND seq <= ? ORDER BY seq DESC LIMIT ?",
                &sql_args![&item.id, anchor, events_n],
            )
            .await?
        {
            let event = self.event_view(&EventRow::from_row(&e)?).await?;
            activity.push(self.event_for(&ctx.caller, &event).await?);
        }
        principals.extend(activity.iter().map(|e| e.actor.clone()));
        let seen: HashSet<String> = self
            .visible_spaces(&ctx.caller, true)
            .await?
            .into_iter()
            .map(|(s, _)| s.row.id)
            .collect();
        let mut related = Related {
            own: &item.id,
            seen: &seen,
            limit: related_n as usize,
            rows: Vec::new(),
            visited: HashSet::new(),
            hidden: 0,
        };
        for r in self
            .sql
            .all(
                "SELECT type, src, dst FROM obj_relations WHERE (src = ? OR dst = ?) AND removed_at IS NULL ORDER BY created_at, id LIMIT 200",
                &sql_args![&item.id, &item.id],
            )
            .await?
        {
            let (kind, src, dst) = (r.str("type")?, r.str("src")?, r.str("dst")?);
            let other = if src == item.id { &dst } else { &src };
            let blocked_by = kind == "blocks" && dst == item.id;
            related
                .add(self, Some(other), if blocked_by { "blocked_by" } else { &kind })
                .await?;
            if blocked_by {
                for b in self
                    .sql
                    .all(
                        "SELECT src FROM obj_relations WHERE dst = ? AND type = 'blocks' AND removed_at IS NULL ORDER BY created_at, id LIMIT 20",
                        &sql_args![other],
                    )
                    .await?
                {
                    related
                        .add(self, Some(&b.str("src")?), "blocked_by")
                        .await?;
                }
            }
        }
        related.add(self, item.parent.as_deref(), "parent").await?;
        for c in self
            .sql
            .all(
                "SELECT id FROM obj_items WHERE parent = ? AND state_cat NOT IN ('completed', 'canceled') AND archived_at IS NULL ORDER BY rank, id LIMIT ?",
                &sql_args![&item.id, related_n],
            )
            .await?
        {
            related.add(self, Some(&c.str("id")?), "child").await?;
        }
        let (rows, hidden) = if as_of.is_some() {
            (Vec::new(), 0)
        } else {
            (related.rows, related.hidden)
        };
        let mut related_views = Vec::new();
        if !rows.is_empty() {
            let items: Vec<ItemRow> = rows.iter().map(|(r, _)| r.clone()).collect();
            for (v, (_, relation)) in self
                .views_with_reviews(&items, &ctx.caller, false, reviews)
                .await?
                .into_iter()
                .zip(rows.iter())
            {
                if let Some(latest) = v.review.as_ref().and_then(|r| r.latest.as_ref()) {
                    principals.extend([latest.requested_by.clone(), latest.reviewer.clone()]);
                }
                let mut m = to_map(&v);
                m.insert("relation".into(), relation.clone().into());
                related_views.push(Value::Object(m));
            }
        }
        let mut decisions = Params::new();
        decisions.insert("space".into(), space.row.id.clone().into());
        decisions.insert("view".into(), "decisions".into());
        decisions.insert(
            "filter".into(),
            json!({"field": "item", "op": "eq", "value": item.id}),
        );
        decisions.insert("limit".into(), 1.into());
        if reviews {
            decisions.insert("reviews".into(), true.into());
        }
        let decision = self.items(ctx, &decisions).await?;
        let reason = decision
            .get("items")
            .and_then(|i| i.get(0))
            .and_then(|d| d.get("decision_reason"))
            .cloned()
            .unwrap_or(Value::Null);
        let past = as_of.is_some();
        let then = |mut p: ObjPrincipalView| {
            if past {
                p.presence = None;
                p.harness = None;
                p.status = None;
            }
            p
        };
        let target_principal = match &target {
            Some(t) => self
                .principal_map(vec![t.clone()])
                .await?
                .remove(t)
                .map(then),
            None => None,
        };
        let principal_of = |agent: &mut Map<String, Value>| {
            if let Some(p) = &target_principal {
                agent.insert(
                    "principal".into(),
                    serde_json::to_value(p).unwrap_or(Value::Null),
                );
            }
        };
        let mut out = Map::new();
        out.insert("item".into(), Value::Object(view));
        out.insert(
            "question".into(),
            question.map_or(Value::Null, Value::Object),
        );
        out.insert(
            "last_update".into(),
            last.map_or(Value::Null, Value::Object),
        );
        if as_of.is_some() {
            out.insert("reason".into(), Value::Null);
            out.insert("prs".into(), Value::Array(prs));
            out.insert(
                "activity".into(),
                serde_json::to_value(&activity).unwrap_or_default(),
            );
            out.insert("related".into(), json!([]));
            out.insert("related_hidden".into(), 0.into());
            out.insert(
                "agent".into(),
                match &target {
                    Some(_) => {
                        let mut a = Map::new();
                        principal_of(&mut a);
                        Value::Object(a)
                    }
                    None => Value::Null,
                },
            );
            out.insert("chats".into(), json!([]));
            let principals: ObjPrincipals = self
                .principal_map(principals)
                .await?
                .into_iter()
                .map(|(k, v)| (k, then(v)))
                .collect();
            out.insert(
                "principals".into(),
                serde_json::to_value(principals).unwrap_or_default(),
            );
            return Ok(Value::Object(out));
        }
        let meta = |l: &Value, key: &str| l.get("meta").and_then(|m| m.get(key)).cloned();
        let checks_failing = prs
            .iter()
            .filter(|l| meta(l, "checks") == Some("fail".into()))
            .count();
        let review_pending = prs
            .iter()
            .filter(|l| {
                let r = meta(l, "review");
                r == Some("pending".into()) || r == Some("changes_requested".into())
            })
            .count();
        out.insert("reason".into(), reason);
        out.insert("prs".into(), Value::Array(prs));
        out.insert("checks_failing".into(), checks_failing.into());
        out.insert("review_pending".into(), review_pending.into());
        out.insert(
            "activity".into(),
            serde_json::to_value(&activity).unwrap_or_default(),
        );
        out.insert("related".into(), Value::Array(related_views));
        out.insert("related_hidden".into(), hidden.into());
        let agent = match (&target, &state) {
            (Some(_), Some(state)) => {
                let mut a = Map::new();
                principal_of(&mut a);
                a.insert("presence".into(), state.presence.clone().into());
                a.insert(
                    "status".into(),
                    state
                        .status
                        .as_ref()
                        .map_or(Value::Null, |s| json!({"state": s.state, "note": s.note})),
                );
                a.insert("revivable".into(), state.revivable.into());
                a.insert("hibernated".into(), (state.presence == "hibernated").into());
                a.insert("wake".into(), opt(state.wake.clone()));
                a.insert("title".into(), opt(state.title.clone()));
                a.insert("machine".into(), opt(state.machine.clone()));
                a.insert("wakeable".into(), Self::wakeable(Some(state)).into());
                Value::Object(a)
            }
            (Some(_), None) => {
                let mut a = Map::new();
                principal_of(&mut a);
                a.insert("presence".into(), "offline".into());
                a.insert("status".into(), Value::Null);
                a.insert("revivable".into(), false.into());
                a.insert("hibernated".into(), false.into());
                a.insert("wake".into(), Value::Null);
                a.insert("title".into(), Value::Null);
                a.insert("machine".into(), Value::Null);
                a.insert("wakeable".into(), "unwakeable".into());
                Value::Object(a)
            }
            (None, _) => Value::Null,
        };
        out.insert("agent".into(), agent);
        out.insert(
            "chats".into(),
            Value::Array(self.chat_list(ctx, &item.id, &space).await?),
        );
        out.insert(
            "principals".into(),
            serde_json::to_value(self.principal_map(principals).await?).unwrap_or_default(),
        );
        Ok(Value::Object(out))
    }

    /// whether the caller may wake or, with `ask`, ask through an item: its owner, a human member, or an agent with authority over
    /// the target (or, to ask, the target itself); a guest only asks, and only as the item's owner
    async fn may_reach(
        &self,
        ctx: &Ctx,
        role: ObjRole,
        item: &ItemRow,
        target: Option<&str>,
        ask: bool,
    ) -> bool {
        if ctx.caller.read_only {
            return false;
        }
        if role == ObjRole::Guest && !ask {
            return false;
        }
        if ctx.caller.kind != ObjCallerKind::Agent {
            return role != ObjRole::Guest
                || item.owner.as_deref() == Some(ctx.caller.principal.as_str());
        }
        let me = ctx.caller.principal.as_str();
        if let Some(t) = target
            && ((ask && t == me) || self.host.authority(me, t).await)
        {
            return true;
        }
        item.owner.as_deref() == Some(me)
    }

    /// Stores an ask's comment and answers what the host sends: the host passes the message through its ordinary send path (every
    /// send check and the judge) and reports it with `obj_ask_sent`.
    pub(crate) fn ask<'b>(&'b self, ctx: &'b mut Ctx, p: &'b Params) -> BoxFuture<'b, Res<Value>> {
        Box::pin(self.ask_now(ctx, p))
    }

    async fn ask_now(&self, ctx: &mut Ctx, p: &Params) -> Res<Value> {
        let Found { item, space, role } = self.item(ctx, param(p, "item"), "item").await?;
        let target = self.wake_target_row(&item).await?;
        if !self
            .may_reach(ctx, role, &item, target.as_deref(), true)
            .await
        {
            return Err(err(
                ErrorCode::ScopeRefused,
                format!("you may not ask through {}", self.short_id(&space, &item)),
            ));
        }
        let address = match &target {
            Some(t) => self
                .host
                .principal(t)
                .await
                .and_then(|p| p.address)
                .filter(|a| !a.is_empty()),
            None => None,
        };
        let (Some(target), Some(address)) = (target, address) else {
            return Err(invalid(format!(
                "{} has no agent to ask",
                self.short_id(&space, &item)
            )));
        };
        let body = str_param(p.get("text"), "text", 16_384, false)?;
        if body.len() > 16_384 {
            return Err(err(ErrorCode::TooLarge, "text is at most 16384 bytes"));
        }
        self.scan(&[&body])?;
        let now = self.host.now();
        let comment = self
            .insert_comment(
                &space,
                &item,
                &ctx.caller.principal,
                &body,
                None,
                "ask",
                now,
            )
            .await?;
        let comment_id = comment.str("id")?;
        let current = self
            .space_by_id(&space.row.id)
            .await?
            .ok_or_else(not_found)?;
        let summary = format!(
            "asked {}: {}",
            self.name_of(&target).await,
            js_slice(&body, 140)
        );
        self.event(
            ctx,
            &current,
            Some(&item),
            ObjEventType::Asked,
            None,
            Some(json!({"type": "comment", "id": comment_id})),
            &summary,
            None,
            &[],
        )
        .await?;
        let fresh = self
            .space_by_id(&space.row.id)
            .await?
            .ok_or_else(not_found)?;
        let text = format!(
            "{} question from {}: {}",
            self.short_id(&space, &item),
            self.name_of(&ctx.caller.principal).await,
            body
        );
        let ask = self
            .one_with_external(
                self.comment_view(&CommentRow::from_row(&comment)?),
                "comment",
                None,
            )
            .await?;
        Ok(json!({
            "ask": ask,
            "answer": null,
            "pending": true,
            "send": {
                "to": target,
                "address": address,
                "text": text,
                "thread": format!("obj:{}", item.id),
                "via": self.item_topic(&space, Some(&item)),
                "obj": {
                    "space": self.space_address(&space),
                    "item": item.id,
                    "seq": fresh.row.seq,
                    "type": "asked",
                },
                "comment": comment_id,
            },
        }))
    }

    /// Replaces the result a caller's `client_id` answers with, once the host finished the call (an ask or chat turn it sent); null
    /// forgets it.
    pub(crate) async fn idem_store(&self, caller: &str, key: &str, result: Value) -> Res<()> {
        if result.is_null() {
            self.sql
                .all(
                    "DELETE FROM obj_idem WHERE caller = ? AND client_id = ?",
                    &sql_args![caller, key],
                )
                .await?;
            return Ok(());
        }
        let seen = sql::one(
            self.sql(),
            "SELECT spaces FROM obj_idem WHERE caller = ? AND client_id = ?",
            &sql_args![caller, key],
        )
        .await?;
        let spaces = match seen.map(|r| r.opt_str("spaces")).transpose()?.flatten() {
            Some(text) => match idem_spaces(Some(&text)) {
                Some(known) => {
                    let mut spaces: IndexSet<String> = known.into_iter().collect();
                    self.spaces_named(None, &result, &mut spaces).await?;
                    Some(idem_spaces_text(&spaces))
                }
                None => Some(text),
            },
            None => None,
        };
        self.sql
            .all(
                "UPDATE obj_idem SET result = ?, spaces = ? WHERE caller = ? AND client_id = ?",
                &sql_args![result.to_string(), spaces, caller, key],
            )
            .await?;
        Ok(())
    }

    /// Whether an ask already has its answer.
    async fn ask_answered(&self, comment: &str) -> Res<bool> {
        Ok(sql::one(
            self.sql(),
            "SELECT id FROM obj_comments WHERE reply_to = ? AND kind = 'answer' LIMIT 1",
            &sql_args![comment],
        )
        .await?
        .is_some())
    }

    /// An ask's message was sent, so answers to it are stored; or its send was refused, which the comment keeps. The first
    /// sent report wins: a later one, a failure reported after it, a report on an answered ask and one past the ask's
    /// window (counted from the comment) change nothing.
    pub(crate) async fn ask_sent(&self, comment: &str, outcome: AskSent) -> Res<()> {
        let Some(c) = sql::one(
            self.sql(),
            "SELECT item, author, created_at FROM obj_comments WHERE id = ? AND kind = 'ask'",
            &sql_args![comment],
        )
        .await?
        else {
            return Ok(());
        };
        let now = self.host.now();
        let settled = sql::one(
            self.sql(),
            "SELECT 1 AS one FROM obj_asks WHERE comment = ?",
            &sql_args![comment],
        )
        .await?
        .is_some();
        if settled || c.int("created_at")? + ASK_TTL_MS < now || self.ask_answered(comment).await? {
            return Ok(());
        }
        let (message, to) = match outcome {
            AskSent::Failed { error } => {
                self.sql
                    .all(
                        "UPDATE obj_comments SET error = ? WHERE id = ?",
                        &sql_args![js_slice(&error, 200), comment],
                    )
                    .await?;
                return Ok(());
            }
            AskSent::Sent { message, to } => (message, to),
        };
        self.sql
            .all(
                "UPDATE obj_comments SET error = NULL WHERE id = ?",
                &sql_args![comment],
            )
            .await?;
        let item = c.str("item")?;
        let target = match to {
            Some(to) => to,
            None => match self.item_row(&item).await? {
                Some(row) => self.wake_target_row(&row).await?.unwrap_or_default(),
                None => String::new(),
            },
        };
        self.sql
            .all(
                "INSERT OR IGNORE INTO obj_asks (message, item, comment, asker, target, created_at, expires_at) VALUES (?, ?, ?, ?, ?, ?, ?)",
                &sql_args![
                    message,
                    item,
                    comment,
                    c.str("author")?,
                    target,
                    now,
                    now + ASK_TTL_MS
                ],
            )
            .await?;
        Ok(())
    }

    /// An agent's reply to an `obj_ask` message, stored as its answer; false when the message was no open ask. Its events go to
    /// `out`, which publishes them once the change commits.
    pub(crate) async fn answered(
        &self,
        out: &mut Ctx,
        message: &str,
        from: &str,
        body: &str,
    ) -> Res<bool> {
        let Some(ask) = sql::one(
            self.sql(),
            "SELECT item, comment, target FROM obj_asks WHERE message = ? AND expires_at >= ?",
            &sql_args![message, self.host.now()],
        )
        .await?
        else {
            return Ok(false);
        };
        if ask.str("target")? != from {
            return Ok(false);
        }
        let reply_to = ask.str("comment")?;
        if self.ask_answered(&reply_to).await? {
            self.sql
                .all(
                    "DELETE FROM obj_asks WHERE message = ?",
                    &sql_args![message],
                )
                .await?;
            return Ok(false);
        }
        let Some(row) = self.item_row(&ask.str("item")?).await? else {
            return Ok(false);
        };
        let Some(space) = self.space_by_id(&row.space).await? else {
            return Ok(false);
        };
        let mut ctx = Ctx::new(ObjCaller {
            principal: from.to_owned(),
            kind: ObjCallerKind::Agent,
            steward: false,
            read_only: false,
        });
        ctx.in_tx = true;
        let answer = self
            .insert_comment(
                &space,
                &row,
                from,
                &js_slice(body, BODY_BYTES),
                Some(&reply_to),
                "answer",
                self.host.now(),
            )
            .await?;
        self.sql
            .all(
                "DELETE FROM obj_asks WHERE message = ?",
                &sql_args![message],
            )
            .await?;
        let summary = format!("answered: {}", js_slice(&collapse_ws(body), 140));
        self.event(
            &mut ctx,
            &space,
            Some(&row),
            ObjEventType::Answered,
            None,
            Some(json!({"type": "comment", "id": answer.str("id")?})),
            &summary,
            Some(from),
            &[],
        )
        .await?;
        out.events.append(&mut ctx.events);
        out.deliveries.append(&mut ctx.deliveries);
        Ok(true)
    }

    async fn ask_answer_now(&self, caller: &ObjCaller, ask_comment: &str) -> Res<Option<Value>> {
        let Some(row) = sql::one(
            self.sql(),
            "SELECT * FROM obj_comments WHERE reply_to = ? AND kind = 'answer' ORDER BY created_at LIMIT 1",
            &sql_args![ask_comment],
        )
        .await?
        else {
            return Ok(None);
        };
        let Some(space) = self.space_by_id(&row.str("space")?).await? else {
            return Ok(None);
        };
        if self.role_of(caller, &space).await?.is_none() {
            return Ok(None);
        }
        Ok(Some(
            self.one_with_external(
                self.comment_view(&CommentRow::from_row(&row)?),
                "comment",
                None,
            )
            .await?,
        ))
    }

    /// The answer to an ask, once it came, for a caller who may still see its item.
    pub async fn ask_answer(&self, caller: &ObjCaller, ask_comment: &str) -> Res<Option<Value>> {
        let out = self
            .lookup(Box::pin(async move {
                Ok(self
                    .ask_answer_now(caller, ask_comment)
                    .await?
                    .unwrap_or(Value::Null))
            }))
            .await?;
        Ok((!out.is_null()).then_some(out))
    }

    /// Writes a comment row and answers it as read back.
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn insert_comment(
        &self,
        space: &Space,
        item: &ItemRow,
        author: &str,
        body: &str,
        reply: Option<&str>,
        kind: &str,
        now: i64,
    ) -> Res<Row> {
        let id = new_id("cmt", now);
        self.sql
            .all(
                "INSERT INTO obj_comments (id, space, item, author, body, reply_to, created_at, edited_at, deleted_at, kind) VALUES (?, ?, ?, ?, ?, ?, ?, NULL, NULL, ?)",
                &sql_args![&id, &space.row.id, &item.id, author, body, reply, now, kind],
            )
            .await?;
        let mut row = Row::default();
        for (k, v) in [
            ("id", SqlValue::from(&id)),
            ("space", SqlValue::from(&space.row.id)),
            ("item", SqlValue::from(&item.id)),
            ("author", SqlValue::from(author)),
            ("body", SqlValue::from(body)),
            ("reply_to", SqlValue::from(reply)),
            ("created_at", SqlValue::from(now)),
            ("edited_at", SqlValue::Null),
            ("deleted_at", SqlValue::Null),
            ("kind", SqlValue::from(kind)),
            ("error", SqlValue::Null),
        ] {
            row.0.insert(k.to_owned(), v);
        }
        Ok(row)
    }

    pub(crate) fn wake_call<'b>(
        &'b self,
        ctx: &'b mut Ctx,
        p: &'b Params,
    ) -> BoxFuture<'b, Res<Value>> {
        Box::pin(self.wake_call_now(ctx, p))
    }

    async fn wake_call_now(&self, ctx: &mut Ctx, p: &Params) -> Res<Value> {
        let Found { item, space, role } = self.item(ctx, param(p, "item"), "item").await?;
        let target = self.wake_target_row(&item).await?;
        if !self
            .may_reach(ctx, role, &item, target.as_deref(), false)
            .await
        {
            return Err(err(
                ErrorCode::ScopeRefused,
                format!(
                    "you may not wake the lane of {}",
                    self.short_id(&space, &item)
                ),
            ));
        }
        let note = match p.get("note") {
            None => String::new(),
            Some(n) => str_param(Some(n), "note", 2048, true)?,
        };
        self.scan(&[&note])?;
        let fresh = match p.get("fresh") {
            None => false,
            Some(Value::Bool(true)) => true,
            Some(_) => return Err(invalid("fresh is true")),
        };
        self.wake(ctx, &space, &item, "explicit", &note, fresh, true)
            .await
    }

    /// Wakes an item's lane: a request to its wake target through the existing wake paths, or a fresh lane asked of the nearest
    /// live ancestor agent when the target cannot be woken; rate-limited per item and caller.
    #[allow(clippy::too_many_arguments)]
    fn wake<'b>(
        &'b self,
        ctx: &'b mut Ctx,
        space: &'b Space,
        item: &'b ItemRow,
        reason: &'b str,
        note: &'b str,
        fresh: bool,
        explicit: bool,
    ) -> BoxFuture<'b, Res<Value>> {
        Box::pin(self.wake_now(ctx, space, item, reason, note, fresh, explicit, None))
    }

    pub(super) async fn review_wake(
        &self,
        ctx: &mut Ctx,
        space: &Space,
        item: &ItemRow,
        round: &str,
    ) -> Res<Value> {
        self.wake_now(ctx, space, item, "sent_back", "", false, false, Some(round))
            .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn wake_now(
        &self,
        ctx: &mut Ctx,
        space: &Space,
        item: &ItemRow,
        reason: &str,
        note: &str,
        fresh: bool,
        explicit: bool,
        review: Option<&str>,
    ) -> Res<Value> {
        let now = self.host.now();
        let recent = sql::one(
            self.sql(),
            "SELECT SUM(CASE WHEN at > ? THEN 1 ELSE 0 END) AS minute, COUNT(*) AS hour, MAX(at) AS last FROM obj_wakes WHERE item = ? AND at > ? AND outcome != 'throttled'",
            &sql_args![now - WAKE_DEBOUNCE_MS, &item.id, now - 3_600_000],
        )
        .await?
        .unwrap_or_default();
        let minute = recent.opt_num("minute")?.unwrap_or(0.0);
        let hour = recent.opt_num("hour")?.unwrap_or(0.0);
        let last = recent.opt_int("last")?;
        let by_caller = sql::one(
            self.sql(),
            "SELECT COUNT(*) AS n FROM obj_wakes WHERE by = ? AND at > ? AND outcome != 'throttled'",
            &sql_args![&ctx.caller.principal, now - 3_600_000],
        )
        .await?
        .map(|r| r.opt_num("n"))
        .transpose()?
        .flatten()
        .unwrap_or(0.0);
        let target = self.wake_target_row(item).await?;
        if review.is_some()
            && let Some(id) = &target
        {
            Self::withhold(ctx, id, &item.id, false);
        }
        let limited = minute > 0.0 || hour >= WAKES_PER_HOUR || by_caller >= WAKES_PER_CALLER_HOUR;
        self.sql
            .all(
                "DELETE FROM obj_wakes WHERE at < ?",
                &sql_args![now - 86_400_000],
            )
            .await?;
        let spaced = reason.replacen('_', " ", 1);
        let changes = |outcome: &str| -> Map<String, Value> {
            let mut m = Map::new();
            m.insert(
                "wake".into(),
                json!({"from": null, "to": {"reason": reason, "target": target, "outcome": outcome}}),
            );
            m
        };
        if limited {
            if explicit {
                let retry = if minute != 0.0 {
                    ((last.unwrap_or(now) + WAKE_DEBOUNCE_MS - now) as f64 / 1000.0).ceil() as i64
                } else {
                    60
                };
                return Err(err(
                    ErrorCode::RateLimited,
                    format!("{} was woken a moment ago", self.short_id(space, item)),
                )
                .with_retry(retry.max(1) as u64));
            }
            self.sql
                .all(
                    "INSERT INTO obj_wakes (item, at, by, reason, outcome) VALUES (?, ?, ?, ?, 'throttled')",
                    &sql_args![&item.id, now, &ctx.caller.principal, reason],
                )
                .await?;
            if let Some(t) = target.as_ref().filter(|t| !t.is_empty()) {
                Self::withhold(ctx, t, &item.id, explicit);
            }
            let current = self
                .space_by_id(&space.row.id)
                .await?
                .ok_or_else(not_found)?;
            let row = self.item_row(&item.id).await?.ok_or_else(not_found)?;
            let actor = if review.is_some() {
                ctx.caller.principal.clone()
            } else {
                "system".into()
            };
            self.event(
                ctx,
                &current,
                Some(&row),
                ObjEventType::Woke,
                Some(changes("throttled")),
                None,
                &format!("held back a wake ({spaced})"),
                Some(&actor),
                &[],
            )
            .await?;
            return Ok(json!({"outcome": "throttled", "target": target}));
        }
        let state = match &target {
            Some(t) => self.host.endpoint(t).await,
            None => None,
        };
        let wakeable = Self::wakeable(state.as_ref());
        let member = match target.as_ref().filter(|t| !t.is_empty()) {
            Some(t) if review.is_some() => self.status_recipient(t, space).await?,
            Some(t) => self.principal_role(t, space).await?.is_some(),
            None => false,
        };
        let mut message = None;
        let mut to = None;
        let outcome = match &target {
            Some(t) if !t.is_empty() && !fresh && wakeable != "unwakeable" && member => {
                if review.is_none() {
                    let why = if reason == "explicit" {
                        format!("by {}", self.name_of(&ctx.caller.principal).await)
                    } else {
                        spaced.clone()
                    };
                    let note_line = if note.is_empty() {
                        String::new()
                    } else {
                        format!("\n{note}")
                    };
                    let sent = self
                        .host
                        .request(ObjRequest {
                            actor: ctx.caller.principal.clone(),
                            to: t.clone(),
                            kind: "request".into(),
                            text: format!(
                                "{} woken: {why}{note_line}\n{}: read it with obj_context",
                                self.short_id(space, item),
                                self.item_address(space, item, &space.row.key)
                            ),
                            thread: format!("obj:{}", item.id),
                            via: Some(self.item_topic(space, Some(item))),
                            obj: Some(ObjRef {
                                space: self.space_address(space),
                                item: item.id.clone(),
                                seq: space.row.seq + 1,
                                kind: ObjEventType::Woke,
                            }),
                            strict: explicit,
                            chat: false,
                        })
                        .await?;
                    message = Some(sent);
                    Self::withhold(ctx, t, &item.id, explicit);
                }
                if wakeable == "awake" {
                    "live"
                } else if state.as_ref().is_some_and(|s| {
                    s.presence == "offline"
                        && s.wake.as_deref().is_none_or(str::is_empty)
                        && !s.revivable
                }) {
                    "queued"
                } else {
                    "waking"
                }
            }
            _ => {
                if !explicit && !fresh {
                    Box::pin(self.needs_lane(ctx, space, item, "needs a fresh lane")).await?;
                } else {
                    to = Box::pin(self.fresh_lane(ctx, space, item, note)).await?;
                }
                "fresh"
            }
        };
        let insert = "INSERT INTO obj_wakes (item, at, by, reason, outcome) VALUES (?, ?, ?, ?, ?)";
        let args = sql_args![&item.id, now, &ctx.caller.principal, reason, outcome];
        let pending = if let (Some(round), Some(target)) = (review, &target)
            && outcome != "fresh"
        {
            let returning = match self.sql.dialect() {
                Dialect::Sqlite => "rowid AS wake_key",
                Dialect::Postgres => "at AS wake_key",
            };
            let row = sql::one(
                self.sql(),
                &format!("{insert} RETURNING {returning}"),
                &args,
            )
            .await?
            .ok_or_else(|| sql::storage("missing wake"))?;
            Some((round, target, row.int("wake_key")?))
        } else {
            self.sql.all(insert, &args).await?;
            None
        };
        let summary = if review.is_some() {
            "Independent review sent work back".to_owned()
        } else if outcome == "fresh" {
            format!("asked for a fresh lane ({spaced})")
        } else {
            let whom = match target.as_ref().filter(|t| !t.is_empty()) {
                Some(t) => self.name_of(t).await,
                None => "the lane".to_owned(),
            };
            format!("woke {whom} ({spaced})")
        };
        let current = self
            .space_by_id(&space.row.id)
            .await?
            .ok_or_else(not_found)?;
        let row = self.item_row(&item.id).await?.ok_or_else(not_found)?;
        let actor = if explicit || review.is_some() {
            ctx.caller.principal.clone()
        } else {
            "system".to_owned()
        };
        self.event(
            ctx,
            &current,
            Some(&row),
            ObjEventType::Woke,
            Some(changes(outcome)),
            None,
            &summary,
            Some(&actor),
            &[],
        )
        .await?;
        if let Some((round, target, key)) = pending {
            ctx.review_wakes.push(ReviewWake {
                delivery: ctx.deliveries.len(),
                op: ctx.batch_op,
                keys: IndexMap::new(),
                event: ctx.events.len() - 1,
                key,
                target: target.clone(),
                round: round.to_owned(),
                live: outcome == "live",
            });
        }
        let mut out = Map::new();
        out.insert("outcome".into(), outcome.into());
        out.insert("target".into(), opt(target));
        if let Some(m) = message.filter(|m| !m.is_empty()) {
            out.insert("message".into(), m.into());
        }
        if let Some(t) = to.filter(|t| !t.is_empty()) {
            out.insert("to".into(), t.into());
        }
        Ok(Value::Object(out))
    }

    pub(super) async fn finish_review_wake(
        &self,
        ctx: &mut Ctx,
        wake: &ReviewWake,
        out: &mut Value,
    ) -> Res<()> {
        let emitted = &ctx.events[wake.event];
        let id = emitted
            .item
            .as_deref()
            .ok_or_else(|| sql::storage("missing wake item"))?;
        let item = self.item_fresh(id).await?;
        let space = self.space_fresh(&item.space).await?;
        let target = &wake.target;
        let eligible = self.wake_target_row(&item).await?.as_ref() == Some(target)
            && self.status_recipient(target, &space).await?;
        let host = self.review_facts()?;
        let obj = ObjRef {
            space: self.space_address(&space),
            item: item.id.clone(),
            seq: emitted.seq,
            kind: ObjEventType::Woke,
        };
        let actor = emitted.event.actor.clone();
        let via = self.item_topic(&space, Some(&item));
        let sent = if !eligible {
            false
        } else if wake.live {
            host.deliver_status(ObjDelivery {
                actor,
                to: vec![target.clone()],
                text: format!("{} sent back for changes", self.short_id(&space, &item)),
                via,
                obj,
            })
            .await
            .map_err(enlist_error)?
        } else {
            host.request_wake(ObjRequest {
                actor,
                to: target.clone(),
                kind: "request".into(),
                text: format!(
                    "{} woken: sent back\n{}: read it with obj_context",
                    self.short_id(&space, &item),
                    self.item_address(&space, &item, &space.row.key),
                ),
                thread: format!("obj:{}", item.id),
                via: Some(via),
                obj: Some(obj),
                strict: false,
                chat: false,
            })
            .await
            .map_err(enlist_error)?
        };
        if sent {
            return Ok(());
        }
        let rows = match self.sql.dialect() {
            Dialect::Sqlite => {
                self.sql
                    .all(
                        "UPDATE obj_wakes SET outcome = 'skipped' WHERE rowid = ? RETURNING item",
                        &sql_args![wake.key],
                    )
                    .await?
            }
            Dialect::Postgres => {
                self.sql
                    .all(
                        "UPDATE obj_wakes SET outcome = 'skipped' WHERE item = ? AND at = ? AND by = ?
                         AND reason = 'sent_back' AND outcome != 'throttled' RETURNING item",
                        &sql_args![&item.id, wake.key, &ctx.caller.principal],
                    )
                    .await?
            }
        };
        let [row] = rows.as_slice() else {
            return Err(sql::storage("expected one wake row"));
        };
        if row.str("item")? != item.id {
            return Err(sql::storage("wake item changed"));
        }
        let event = &mut ctx.events[wake.event];
        let changes = event
            .event
            .changes
            .as_mut()
            .ok_or_else(|| sql::storage("missing wake change"))?;
        let change = changes
            .get_mut("wake")
            .ok_or_else(|| sql::storage("missing wake change"))?;
        change.to["outcome"] = "skipped".into();
        sql::one(
            self.sql(),
            "UPDATE obj_events SET changes = ? WHERE space = ? AND seq = ? RETURNING id",
            &sql_args![
                serde_json::to_string(changes).map_err(sql::storage)?,
                &event.space,
                event.seq
            ],
        )
        .await?
        .ok_or_else(|| sql::storage("missing wake event"))?;
        if let Some(results) = out.get_mut("results").and_then(Value::as_array_mut) {
            for result in results {
                if result["review"]["id"].as_str() == Some(wake.round.as_str()) {
                    result["wake"]["outcome"] = "skipped".into();
                }
            }
        } else {
            out["wake"]["outcome"] = "skipped".into();
        }
        for (key, batch) in &wake.keys {
            let result = match wake.op {
                Some(index) if !*batch => &out["results"][index],
                _ => &*out,
            };
            self.repair_result(&ctx.caller.principal, key, result)
                .await?;
        }
        Ok(())
    }

    pub(super) fn withhold_since(ctx: &mut Ctx, target: &str, item: &str, mark: usize) {
        for d in &mut ctx.deliveries[mark..] {
            if d.obj.item == item {
                d.to.retain(|p| p != target);
            }
        }
    }

    fn withhold(ctx: &mut Ctx, target: &str, item: &str, drop_empty: bool) {
        let mark = ctx.delivery_mark.min(ctx.deliveries.len());
        Self::withhold_since(ctx, target, item, mark);
        if drop_empty {
            let tail = ctx.deliveries.split_off(mark);
            ctx.deliveries
                .extend(tail.into_iter().filter(|d| !d.to.is_empty()));
        }
    }

    /// asks the nearest live agent above the item for a fresh lane on it; without one, its owner and the space's admins are told
    async fn fresh_lane(
        &self,
        ctx: &mut Ctx,
        space: &Space,
        item: &ItemRow,
        note: &str,
    ) -> Res<Option<String>> {
        let above: Vec<String> = item
            .path_ids()
            .into_iter()
            .filter(|id| *id != item.id)
            .rev()
            .map(str::to_owned)
            .collect();
        for id in above {
            let Some(agent) = self
                .item_row(&id)
                .await?
                .and_then(|r| r.agent)
                .filter(|a| !a.is_empty())
            else {
                continue;
            };
            let live = self.host.endpoint(&agent).await.is_some_and(|st| {
                !st.retired && (st.presence == "online" || st.presence == "idle")
            });
            if !live || self.principal_role(&agent, space).await?.is_none() {
                continue;
            }
            let short = self.short_id(space, item);
            let note_line = if note.is_empty() {
                String::new()
            } else {
                format!("\n{note}")
            };
            let sent = self
                .host
                .request(ObjRequest {
                    actor: ctx.caller.principal.clone(),
                    to: agent.clone(),
                    kind: "request".into(),
                    text: format!(
                        "{short} needs a fresh lane: {}\n{}{note_line}\nSpawn one with the grant objective {{item: \"{short}\"}}; obj_context has its history and last hand-back.",
                        item.title,
                        self.item_address(space, item, &space.row.key)
                    ),
                    thread: format!("obj:{}", item.id),
                    via: Some(self.item_topic(space, Some(item))),
                    obj: Some(ObjRef {
                        space: self.space_address(space),
                        item: item.id.clone(),
                        seq: space.row.seq + 1,
                        kind: ObjEventType::Woke,
                    }),
                    strict: false,
                    chat: false,
                })
                .await;
            match sent {
                Ok(_) => return Ok(Some(agent)),
                Err(e) if e.code == ErrorCode::Unavailable => return Err(e),
                Err(_) => {}
            }
        }
        self.needs_lane(ctx, space, item, "needs a fresh lane")
            .await?;
        Ok(None)
    }

    async fn needs_lane(
        &self,
        ctx: &mut Ctx,
        space: &Space,
        item: &ItemRow,
        summary: &str,
    ) -> Res<()> {
        let now = self.host.now();
        let mut admins = Vec::new();
        for r in self
            .sql
            .all(
                "SELECT principal FROM obj_members WHERE space = ? AND role = 'admin'",
                &sql_args![&space.row.id],
            )
            .await?
        {
            let p = r.str("principal")?;
            if self.host.principal(&p).await.map(|v| v.kind) != Some(ObjPrincipalKind::Agent) {
                admins.push(p);
            }
        }
        let mut seen = HashSet::new();
        let to: Vec<String> = item
            .owner
            .iter()
            .cloned()
            .chain(admins)
            .filter(|p| !p.is_empty() && seen.insert(p.clone()))
            .collect();
        for principal in to {
            if self.principal_role(&principal, space).await?.is_none() {
                continue;
            }
            let seq = self
                .space_by_id(&space.row.id)
                .await?
                .ok_or_else(not_found)?
                .row
                .seq;
            self.sql
                .all(
                    "INSERT INTO obj_notifs (id, principal, space, item, event, seq, reason, actor, summary, created_at, read_at, snoozed_until, archived_at)
         VALUES (?, ?, ?, ?, '', ?, 'review', ?, ?, ?, NULL, NULL, NULL)",
                    &sql_args![
                        new_id("ntf", now),
                        &principal,
                        &space.row.id,
                        &item.id,
                        seq,
                        &ctx.caller.principal,
                        summary,
                        now
                    ],
                )
                .await?;
            self.trim_inbox(&principal).await?;
        }
        Ok(())
    }

    /// An implicit wake after a change; fails only on a storage failure, the host's included.
    pub(crate) fn implicit_wake<'b>(
        &'b self,
        ctx: &'b mut Ctx,
        space: &'b Space,
        item: &'b ItemRow,
        reason: &'b str,
    ) -> BoxFuture<'b, Res<()>> {
        Box::pin(self.implicit_wake_now(ctx, space, item, reason))
    }

    async fn implicit_wake_now(
        &self,
        ctx: &mut Ctx,
        space: &Space,
        item: &ItemRow,
        reason: &str,
    ) -> Res<()> {
        let out = self.implicit_wake_inner(ctx, space, item, reason).await;
        match out {
            Err(e) if e.code == ErrorCode::Unavailable => Err(e),
            _ => Ok(()),
        }
    }

    async fn implicit_wake_inner(
        &self,
        ctx: &mut Ctx,
        space: &Space,
        item: &ItemRow,
        reason: &str,
    ) -> Res<()> {
        let target = self.wake_target_row(item).await?.filter(|t| !t.is_empty());
        if target.as_deref() == Some(ctx.caller.principal.as_str()) {
            return Ok(());
        }
        let target = match target {
            Some(target) if self.principal_role(&target, space).await?.is_some() => Some(target),
            _ => None,
        };
        match &target {
            None if reason == "comment" => return Ok(()),
            None => {}
            Some(target) => {
                let state = self.host.endpoint(target).await;
                if state.is_some_and(|s| s.presence == "online") && reason != "pr" {
                    return Ok(());
                }
            }
        }
        let read_only = std::mem::replace(&mut ctx.caller.read_only, false);
        let out = Box::pin(self.wake(ctx, space, item, reason, "", false, false)).await;
        ctx.caller.read_only = read_only;
        out.map(|_| ())
    }

    pub(crate) async fn chat_row(&self, ctx: &mut Ctx, id: &Value, owner: bool) -> Res<ChatRow> {
        let Value::String(id) = id else {
            return Err(invalid("chat is a chat id"));
        };
        let missing = || err(ErrorCode::NotFound, format!("no chat {id}"));
        let Some(row) = self.chat_by_id(id).await? else {
            return Err(missing());
        };
        let Some(space) = self.space_by_id(&row.space).await? else {
            return Err(missing());
        };
        let Some(role) = self.role_of(&ctx.caller, &space).await? else {
            return Err(missing());
        };
        if owner && row.started_by != ctx.caller.principal && role != ObjRole::Admin {
            return Err(missing());
        }
        ctx.touch(&row.space);
        Ok(row)
    }

    async fn chat_by_id(&self, id: &str) -> Res<Option<ChatRow>> {
        sql::one(
            self.sql(),
            "SELECT * FROM obj_chats WHERE id = ?",
            &sql_args![id],
        )
        .await?
        .map(|r| ChatRow::from_row(&r))
        .transpose()
    }

    fn chat_view(r: &ChatRow, full: bool) -> Value {
        let mut m = Map::new();
        m.insert("id".into(), r.id.clone().into());
        m.insert("item".into(), r.item.clone().into());
        m.insert("started_by".into(), r.started_by.clone().into());
        m.insert("state".into(), r.state.clone().into());
        m.insert("created_at".into(), opt(iso(Some(r.created_at))));
        m.insert("ended_at".into(), opt(iso(r.ended_at)));
        if full {
            m.insert("harness".into(), opt(r.harness.clone()));
            m.insert("mode".into(), r.mode.clone().into());
            m.insert("machine".into(), opt(r.machine.clone()));
            m.insert("endpoint".into(), r.endpoint.clone().into());
            m.insert("reason".into(), opt(r.reason.clone()));
            m.insert("at_seq".into(), r.at_seq.into());
            m.insert("purged_at".into(), opt(iso(r.purged_at)));
        }
        Value::Object(m)
    }

    async fn chat_list(&self, ctx: &Ctx, item: &str, space: &Space) -> Res<Vec<Value>> {
        let role = self.role_of(&ctx.caller, space).await?;
        let mut out = Vec::new();
        for r in self
            .sql
            .all(
                "SELECT * FROM obj_chats WHERE item = ? AND state IN ('starting', 'ready') ORDER BY created_at, id LIMIT 16",
                &sql_args![item],
            )
            .await?
        {
            let r = ChatRow::from_row(&r)?;
            let full = r.started_by == ctx.caller.principal || role == Some(ObjRole::Admin);
            out.push(Self::chat_view(&r, full));
        }
        Ok(out)
    }

    pub(crate) fn chat_start<'b>(
        &'b self,
        ctx: &'b mut Ctx,
        p: &'b Params,
    ) -> BoxFuture<'b, Res<Value>> {
        Box::pin(self.chat_start_now(ctx, p))
    }

    async fn chat_start_now(&self, ctx: &mut Ctx, p: &Params) -> Res<Value> {
        let Found { item, space, role } = self.item(ctx, param(p, "item"), "item").await?;
        if ctx.caller.kind == ObjCallerKind::Agent || role == ObjRole::Guest || ctx.caller.read_only
        {
            return Err(err(
                ErrorCode::ScopeRefused,
                "a human space member starts a side chat",
            ));
        }
        let target = self.wake_target_row(&item).await?;
        let source = match &target {
            Some(t) => self.host.endpoint(t).await,
            None => None,
        };
        let (Some(target), Some(source)) = (
            target.filter(|t| !t.is_empty()),
            source.filter(|s| !s.retired),
        ) else {
            return Err(invalid(format!(
                "{} has no agent whose session could be forked",
                self.short_id(&space, &item)
            )));
        };
        let known = |v: &Option<String>| v.as_deref().is_some_and(|s| !s.is_empty());
        if !known(&source.session) && !known(&source.transcript) {
            return Err(invalid("the agent's harness session is not known"));
        }
        let native = FORK_HARNESSES.iter().any(|h| {
            source
                .harness
                .as_deref()
                .is_some_and(|x| x == *h || x.starts_with(&format!("{h}-")))
        });
        let mode = match p.get("mode") {
            None => (if native { "fork" } else { "seeded" }).to_owned(),
            Some(Value::String(m)) if m == "fork" || m == "seeded" => m.clone(),
            Some(_) => return Err(invalid("mode is fork or seeded")),
        };
        if mode == "fork" && !native {
            return Err(invalid(format!(
                "{} has no session fork: use mode seeded",
                source.harness.as_deref().unwrap_or("this harness")
            )));
        }
        let at_seq = match p.get("at") {
            None => sql::one(
                self.sql(),
                "SELECT MAX(seq) AS s FROM obj_events WHERE item = ?",
                &sql_args![&item.id],
            )
            .await?
            .map(|r| r.opt_int("s"))
            .transpose()?
            .flatten()
            .unwrap_or(0),
            Some(at) => match js_integer(js_to_number(at)) {
                Some(n) => n,
                None => return Err(invalid("at is an event seq of the item")),
            },
        };
        let Some(at_event) = sql::one(
            self.sql(),
            "SELECT at FROM obj_events WHERE space = ? AND seq = ? AND item = ?",
            &sql_args![&space.row.id, at_seq, &item.id],
        )
        .await?
        else {
            return Err(invalid("at is an event seq of the item"));
        };
        let at_event = at_event.int("at")?;
        let open = sql::one(
            self.sql(),
            "SELECT SUM(CASE WHEN item = ? THEN 1 ELSE 0 END) AS i, SUM(CASE WHEN started_by = ? THEN 1 ELSE 0 END) AS o FROM obj_chats WHERE state IN ('starting', 'ready') AND (item = ? OR started_by = ?)",
            &sql_args![&item.id, &ctx.caller.principal, &item.id, &ctx.caller.principal],
        )
        .await?
        .unwrap_or_default();
        if open.opt_num("i")?.unwrap_or(0.0) >= 4.0 {
            return Err(err(
                ErrorCode::TooLarge,
                "an item has at most 4 open side chats",
            ));
        }
        if open.opt_num("o")?.unwrap_or(0.0) >= 16.0 {
            return Err(err(
                ErrorCode::TooLarge,
                "you have 16 open side chats: end one first",
            ));
        }
        let now = self.host.now();
        let id = new_id("chat", now);
        let endpoint = format!("chat-{}", &id[id.len().saturating_sub(6)..]);
        let token = random_token();
        self.sql
            .all(
                "INSERT INTO obj_chats (id, space, item, started_by, harness, mode, machine, source, endpoint, endpoint_id, launch_hash, state, reason, at_seq, created_at, last_at, ended_at, purged_at)
       VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, NULL, ?, 'starting', NULL, ?, ?, ?, NULL, NULL)",
                &sql_args![
                    &id,
                    &space.row.id,
                    &item.id,
                    &ctx.caller.principal,
                    &source.harness,
                    &mode,
                    &source.machine,
                    &target,
                    &endpoint,
                    self.host.hash(&token),
                    at_seq,
                    now,
                    now
                ],
            )
            .await?;
        let mut changes = Map::new();
        changes.insert(
            "chat".into(),
            json!({"from": null, "to": {"chat": id, "state": "starting"}}),
        );
        self.event(
            ctx,
            &space,
            Some(&item),
            ObjEventType::Chat,
            Some(changes),
            None,
            "started a side chat",
            None,
            &[],
        )
        .await?;
        let mut seed_params = Params::new();
        seed_params.insert("item".into(), item.id.clone().into());
        seed_params.insert("events".into(), 30.into());
        let context = self
            .context_as_of(ctx, &seed_params, Some((at_seq, at_event)))
            .await?;
        let seed = json!({"context": context, "at_seq": at_seq}).to_string();
        let chat = self.chat_by_id(&id).await?.ok_or_else(not_found)?;
        ctx.chats.push(ObjChatLaunch {
            chat: id,
            source: target,
            endpoint,
            mode,
            seed,
            item: item.id.clone(),
            at_seq,
            token,
            harness: source.harness,
            session: source.session,
            transcript: source.transcript,
            cwd: source.cwd,
        });
        Ok(Self::chat_view(&chat, true))
    }

    pub(crate) async fn chat_send(&self, ctx: &mut Ctx, p: &Params) -> Res<Value> {
        let chat = self.chat_row(ctx, param(p, "chat"), true).await?;
        let Some(endpoint_id) = chat
            .endpoint_id
            .clone()
            .filter(|e| chat.state == "ready" && !e.is_empty())
        else {
            return Err(invalid(format!("the chat is {}", chat.state)));
        };
        let body = text_param(p.get("text"), "text")?;
        if js_trim(&body).is_empty() || body.len() > 16_384 {
            return Err(invalid("text is 1 to 16384 bytes"));
        }
        self.scan(&[&body])?;
        let me = ctx.caller.principal.clone();
        let seq = self.chat_append(ctx, &chat, "human", &me, &body).await?;
        let address = self
            .host
            .principal(&endpoint_id)
            .await
            .and_then(|p| p.address);
        let space = self.space_fresh(&chat.space).await?;
        Ok(json!({
            "seq": seq,
            "send": {
                "to": endpoint_id,
                "address": address,
                "text": body,
                "thread": format!("chat:{}", chat.id),
                "obj": {
                    "space": self.space_address(&space),
                    "item": chat.item,
                    "seq": space.row.seq,
                    "type": "chat",
                    "chat": chat.id,
                },
            },
        }))
    }

    async fn chat_append(
        &self,
        ctx: &mut Ctx,
        chat: &ChatRow,
        from: &str,
        by: &str,
        body: &str,
    ) -> Res<i64> {
        let now = self.host.now();
        let seq = sql::one(
            self.sql(),
            "SELECT MAX(seq) AS s FROM obj_chat_messages WHERE chat = ?",
            &sql_args![&chat.id],
        )
        .await?
        .map(|r| r.opt_int("s"))
        .transpose()?
        .flatten()
        .unwrap_or(0)
            + 1;
        let stored = if from == "human" { "pending" } else { from };
        self.sql
            .all(
                "INSERT INTO obj_chat_messages (chat, seq, from_kind, by, text, at) VALUES (?, ?, ?, ?, ?, ?)",
                &sql_args![&chat.id, seq, stored, by, body, now],
            )
            .await?;
        self.sql
            .all(
                "UPDATE obj_chats SET last_at = ? WHERE id = ?",
                &sql_args![now, &chat.id],
            )
            .await?;
        if stored != "pending" {
            Self::chat_frame(ctx, chat, seq, from, by, body, now);
        }
        Ok(seq)
    }

    fn chat_frame(
        ctx: &mut Ctx,
        chat: &ChatRow,
        seq: i64,
        from: &str,
        by: &str,
        body: &str,
        at: i64,
    ) {
        let mut message = Map::new();
        message.insert("seq".into(), seq.into());
        message.insert("from".into(), from.into());
        message.insert("by".into(), by.into());
        message.insert("text".into(), body.into());
        message.insert("at".into(), opt(iso(Some(at))));
        ctx.chat_messages.push(ObjChatMessageOut {
            chat: chat.id.clone(),
            owner: chat.started_by.clone(),
            space: chat.space.clone(),
            message,
        });
    }

    /// The host sent a human turn's message: the turn shows, and its watchers hear of it. A turn already shown or taken back
    /// changes nothing.
    pub(crate) async fn chat_sent(&self, ctx: &mut Ctx, chat: &str, seq: f64) -> Res<()> {
        let Some(seq) = js_integer(seq) else {
            return Ok(());
        };
        let Some(row) = sql::one(
            self.sql(),
            "SELECT by, text, at FROM obj_chat_messages WHERE chat = ? AND seq = ? AND from_kind = 'pending'",
            &sql_args![chat, seq],
        )
        .await?
        else {
            return Ok(());
        };
        let Some(c) = self.chat_by_id(chat).await? else {
            return Ok(());
        };
        self.sql
            .all(
                "UPDATE obj_chat_messages SET from_kind = 'human' WHERE chat = ? AND seq = ? AND from_kind = 'pending'",
                &sql_args![chat, seq],
            )
            .await?;
        Self::chat_frame(
            ctx,
            &c,
            seq,
            "human",
            &row.str("by")?,
            &row.str("text")?,
            row.int("at")?,
        );
        Ok(())
    }

    pub(crate) async fn chat_messages(&self, ctx: &mut Ctx, p: &Params) -> Res<Value> {
        let chat = self.chat_row(ctx, param(p, "chat"), true).await?;
        let after = match p.get("after") {
            None | Some(Value::Null) => 0.0,
            Some(a) => js_to_number(a),
        };
        if js_integer(after).is_none() || after < 0.0 {
            return Err(invalid("after is a seq"));
        }
        let bound = if after < MAX_SAFE_INTEGER as f64 {
            SqlValue::Int(after as i64)
        } else {
            SqlValue::Real(after)
        };
        let rows = self
            .sql
            .all(
                "SELECT * FROM obj_chat_messages WHERE chat = ? AND seq > ? AND from_kind NOT IN ('unsent', 'pending') ORDER BY seq LIMIT 200",
                &[SqlValue::from(&chat.id), bound.clone()],
            )
            .await?;
        let pending = sql::one(
            self.sql(),
            "SELECT MIN(seq) AS s FROM obj_chat_messages WHERE chat = ? AND seq > ? AND from_kind = 'pending'",
            &[SqlValue::from(&chat.id), bound],
        )
        .await?
        .map(|r| r.opt_int("s"))
        .transpose()?
        .flatten();
        let mut messages = Vec::new();
        let mut next = crate::types::js_number(after);
        for r in &rows {
            let seq = r.int("seq")?;
            if pending.is_none_or(|p| seq < p) {
                next = seq.into();
            }
            messages.push(json!({
                "seq": seq,
                "from": r.str("from_kind")?,
                "by": r.str("by")?,
                "text": r.str("text")?,
                "at": iso(Some(r.int("at")?)),
            }));
        }
        Ok(json!({"messages": messages, "next": next, "state": chat.state}))
    }

    pub(crate) async fn chat_end(&self, ctx: &mut Ctx, p: &Params) -> Res<Value> {
        let chat = self.chat_row(ctx, param(p, "chat"), true).await?;
        let now = self.host.now();
        let mut posted = None;
        if let Some(post) = p.get("post") {
            let kind = match is_obj(Some(post)).and_then(|m| m.get("kind")) {
                Some(Value::String(k)) if k == "comment" || k == "decision" => k.clone(),
                _ => return Err(invalid("post is {kind: comment | decision, text}")),
            };
            let body = text_param(post.get("text"), "text")?;
            if js_trim(&body).is_empty() {
                return Err(invalid("text is empty"));
            }
            self.scan(&[&body])?;
            let item = self.item_row(&chat.item).await?.ok_or_else(not_found)?;
            let space = self.space_by_id(&chat.space).await?.ok_or_else(not_found)?;
            let row = self
                .insert_comment(
                    &space,
                    &item,
                    &ctx.caller.principal,
                    &body,
                    None,
                    &kind,
                    now,
                )
                .await?;
            let view = self
                .one_with_external(
                    self.comment_view(&CommentRow::from_row(&row)?),
                    "comment",
                    None,
                )
                .await?;
            let verb = if kind == "decision" {
                "decided"
            } else {
                "commented"
            };
            self.event(
                ctx,
                &space,
                Some(&item),
                ObjEventType::Commented,
                None,
                Some(json!({"type": "comment", "id": row.str("id")?})),
                &format!("{verb}: {}", js_slice(&body, 140)),
                None,
                &[],
            )
            .await?;
            posted = Some(view);
        }
        if chat.state == "starting" || chat.state == "ready" {
            self.sql
                .all(
                    "UPDATE obj_chats SET state = 'ended', ended_at = ? WHERE id = ?",
                    &sql_args![now, &chat.id],
                )
                .await?;
            if let Some(item) = self.item_row(&chat.item).await? {
                let space = self.space_by_id(&chat.space).await?.ok_or_else(not_found)?;
                let mut changes = Map::new();
                changes.insert(
                    "chat".into(),
                    json!({"from": null, "to": {"chat": chat.id, "state": "ended"}}),
                );
                self.event(
                    ctx,
                    &space,
                    Some(&item),
                    ObjEventType::Chat,
                    Some(changes),
                    None,
                    "ended a side chat",
                    None,
                    &[],
                )
                .await?;
            }
            ctx.chats_ended.push(ObjChatStop {
                chat: chat.id.clone(),
                endpoint: chat.endpoint.clone(),
                machine: chat.machine.clone(),
            });
        }
        let row = self.chat_by_id(&chat.id).await?.ok_or_else(not_found)?;
        let mut out = Self::chat_view(&row, true);
        if let (Some(posted), Value::Object(m)) = (posted, &mut out) {
            m.insert("posted".into(), posted);
        }
        Ok(out)
    }

    pub(crate) async fn chats(&self, ctx: &mut Ctx, p: &Params) -> Res<Value> {
        let Found { item, space, .. } = self.item(ctx, param(p, "item"), "item").await?;
        let role = self.role_of(&ctx.caller, &space).await?;
        let mut chats = Vec::new();
        for r in self
            .sql
            .all(
                "SELECT * FROM obj_chats WHERE item = ? ORDER BY created_at DESC, id DESC LIMIT 100",
                &sql_args![&item.id],
            )
            .await?
        {
            let r = ChatRow::from_row(&r)?;
            let full = r.started_by == ctx.caller.principal || role == Some(ObjRole::Admin);
            chats.push(Self::chat_view(&r, full));
        }
        Ok(json!({ "chats": chats }))
    }

    /// The chat launcher reports its state or a reply; only the chat's own endpoint may.
    pub(crate) async fn chat_launcher(
        &self,
        ctx: &mut Ctx,
        method: &str,
        p: &Params,
    ) -> Res<Value> {
        let Some(Value::String(chat_id)) = p.get("chat") else {
            return Err(invalid("chat is a chat id"));
        };
        let missing = || err(ErrorCode::NotFound, format!("no chat {chat_id}"));
        let Some(chat) = self.chat_by_id(chat_id).await? else {
            return Err(missing());
        };
        let me = self.host.principal(&ctx.caller.principal).await;
        let bound = chat.endpoint_id.as_deref() == Some(ctx.caller.principal.as_str());
        let token = matches!(p.get("token"), Some(Value::String(t)) if self.host.hash(t) == chat.launch_hash);
        let is_endpoint = me
            .and_then(|m| m.address)
            .is_some_and(|a| a.ends_with(&format!("/{}", chat.endpoint)));
        let state = p.get("state");
        let failed = state == Some(&Value::from("failed"));
        let allowed = bound
            || (method == "obj_chat_state"
                && token
                && (failed || (chat.endpoint_id.is_none() && is_endpoint)));
        if !allowed {
            return Err(missing());
        }
        if method == "obj_chat_state" {
            let ready = state == Some(&Value::from("ready"));
            if !ready && !failed {
                return Err(invalid("state is ready or failed"));
            }
            if failed && p.get("clean") == Some(&Value::Bool(true)) {
                let reason = match p.get("reason") {
                    None => "the launcher exited".to_owned(),
                    Some(r) => str_param(Some(r), "reason", 200, false)?,
                };
                self.chat_failed(&chat.id, &reason, true).await?;
            } else if chat.state == "starting" || (chat.state == "ready" && failed) {
                let reason = match p.get("reason") {
                    None => None,
                    Some(r) => Some(str_param(Some(r), "reason", 200, false)?),
                };
                self.sql
                    .all(
                        "UPDATE obj_chats SET state = ?, reason = ?, ended_at = ?, endpoint_id = ? WHERE id = ?",
                        &sql_args![
                            if failed { "failed" } else { "ready" },
                            reason,
                            failed.then(|| self.host.now()),
                            ready.then(|| ctx.caller.principal.clone()),
                            &chat.id
                        ],
                    )
                    .await?;
            }
            let row = self.chat_by_id(&chat.id).await?.ok_or_else(missing)?;
            return Ok(json!({ "state": row.state }));
        }
        if chat.state != "ready" && chat.state != "starting" {
            return Err(invalid(format!("the chat is {}", chat.state)));
        }
        let body = text_param(p.get("text"), "text")?;
        let me = ctx.caller.principal.clone();
        let seq = self
            .chat_append(ctx, &chat, "chat", &me, &self.host.redact(&body))
            .await?;
        Ok(json!({ "seq": seq }))
    }

    /// Takes back a human turn whose message the host could not send. The turn keeps its seq as an unsent row, so a later turn
    /// never reuses it and a repeated report finds no other turn.
    pub(crate) async fn chat_unsend(&self, chat: &str, seq: f64) -> Res<()> {
        let Some(seq) = js_integer(seq) else {
            return Ok(());
        };
        self.sql
            .all(
                "UPDATE obj_chat_messages SET from_kind = 'unsent', text = '' WHERE chat = ? AND seq = ? AND from_kind IN ('human', 'pending')",
                &sql_args![chat, seq],
            )
            .await?;
        Ok(())
    }

    async fn chat_reader_now(&self, caller: &ObjCaller, chat: &str) -> Res<bool> {
        let Some(row) = self.chat_by_id(chat).await? else {
            return Ok(false);
        };
        let Some(space) = self.space_by_id(&row.space).await? else {
            return Ok(false);
        };
        let Some(role) = self.role_of(caller, &space).await? else {
            return Ok(false);
        };
        Ok(row.started_by == caller.principal || role == ObjRole::Admin)
    }

    /// Whether a caller may read a chat's messages: its owner or an admin of its space.
    pub async fn chat_reader(&self, caller: &ObjCaller, chat: &str) -> Res<bool> {
        let out = self
            .lookup(Box::pin(async move {
                self.chat_reader_now(caller, chat).await.map(Value::Bool)
            }))
            .await?;
        Ok(out == Value::Bool(true))
    }

    /// A chat whose launcher could not start or exited: a failure while it starts or runs, an ending for a clean exit once it ran.
    pub(crate) async fn chat_failed(&self, chat: &str, reason: &str, clean: bool) -> Res<()> {
        let Some(row) = self.chat_by_id(chat).await? else {
            return Ok(());
        };
        if row.state != "starting" && row.state != "ready" {
            return Ok(());
        }
        let state = if clean && row.state == "ready" {
            "ended"
        } else {
            "failed"
        };
        self.sql
            .all(
                "UPDATE obj_chats SET state = ?, reason = ?, ended_at = ? WHERE id = ?",
                &sql_args![state, js_slice(reason, 200), self.host.now(), chat],
            )
            .await?;
        Ok(())
    }

    /// The sweep's writes; answers the launchers to stop and the threads to purge once they commit.
    async fn sweep_chats_now(&self) -> Res<(Vec<ObjChatStop>, Vec<String>)> {
        let now = self.host.now();
        let mut stops = Vec::new();
        for r in self
            .sql
            .all(
                "SELECT * FROM obj_chats WHERE state IN ('starting', 'ready') AND last_at < ? ORDER BY last_at, id LIMIT 200",
                &sql_args![now - CHAT_IDLE_MS],
            )
            .await?
        {
            let r = ChatRow::from_row(&r)?;
            self.sql
                .all(
                    "UPDATE obj_chats SET state = 'ended', reason = 'idle', ended_at = ? WHERE id = ?",
                    &sql_args![now, &r.id],
                )
                .await?;
            stops.push(ObjChatStop {
                chat: r.id,
                endpoint: r.endpoint,
                machine: r.machine,
            });
        }
        let mut due = Vec::new();
        for space in self
            .sql
            .all(
                "SELECT s.id, s.settings FROM obj_spaces s WHERE EXISTS (SELECT 1 FROM obj_chats c WHERE c.space = s.id AND c.ended_at IS NOT NULL AND c.purged_at IS NULL) ORDER BY s.id",
                &[],
            )
            .await?
        {
            let days = retention_days(space.opt_str("settings")?.as_deref());
            let before = now as f64 - days * 86_400_000.0;
            for r in self
                .sql
                .all(
                    "SELECT id, ended_at FROM obj_chats WHERE space = ? AND ended_at IS NOT NULL AND purged_at IS NULL AND ended_at < ? ORDER BY ended_at, id LIMIT 200",
                    &sql_args![space.str("id")?, before],
                )
                .await?
            {
                due.push((r.int("ended_at")?, r.str("id")?));
            }
        }
        due.sort();
        let purges: Vec<String> = due.into_iter().take(200).map(|(_, id)| id).collect();
        for id in &purges {
            self.sql
                .all(
                    "DELETE FROM obj_chat_messages WHERE chat = ?",
                    &sql_args![id],
                )
                .await?;
            self.sql
                .all(
                    "UPDATE obj_chats SET purged_at = ? WHERE id = ?",
                    &sql_args![now, id],
                )
                .await?;
        }
        self.sql
            .all("DELETE FROM obj_asks WHERE expires_at < ?", &sql_args![now])
            .await?;
        Ok((stops, purges))
    }

    /// Ends idle chats (their launchers are told to stop) and purges ended chats' messages past their space's retention, with the
    /// ordinary messages that carried their turns; run by the host's sweep. The host hears of the stops and purges once they
    /// commit.
    pub async fn sweep_chats(&self) -> Res<()> {
        let mut done = None;
        let done_ref = &mut done;
        let (out, gate) = self
            .exclusive_held(
                true,
                Box::pin(async move {
                    let (stops, purges) = self.sweep_chats_now().await?;
                    let swept = ObjOutbox {
                        chats_ended: stops,
                        purges: purges.into_iter().map(|id| format!("chat:{id}")).collect(),
                        ..ObjOutbox::default()
                    };
                    *self.lock_committing() = Some(swept.clone());
                    *done_ref = Some(swept);
                    Ok(Value::Null)
                }),
            )
            .await;
        if out.is_ok()
            && let Some(swept) = done
        {
            self.enqueue(swept);
        }
        drop(gate);
        self.drain().await;
        out.map(|_| ())
    }

    /// `obj_idem_store` for the host, as its own unit of work.
    pub async fn host_idem_store(&self, caller: &str, key: &str, result: Value) -> Res<()> {
        self.exclusive(
            true,
            Box::pin(async move {
                self.idem_store(caller, key, result)
                    .await
                    .map(|()| Value::Null)
            }),
        )
        .await
        .map(|_| ())
    }

    /// `obj_ask_sent` for the host, as its own unit of work.
    pub async fn host_ask_sent(&self, comment: &str, outcome: AskSent) -> Res<()> {
        self.exclusive(
            true,
            Box::pin(async move { self.ask_sent(comment, outcome).await.map(|()| Value::Null) }),
        )
        .await
        .map(|_| ())
    }

    /// `obj_answered` for the host, as its own unit of work.
    pub async fn host_answered(&self, message: &str, from: &str, body: &str) -> Res<bool> {
        let mut ctx = Ctx::system();
        ctx.in_tx = true;
        let ctx_ref = &mut ctx;
        let (out, gate) = self
            .exclusive_held(
                true,
                Box::pin(async move {
                    let stored = self.answered(ctx_ref, message, from, body).await?;
                    self.deliver(ctx_ref).await?;
                    self.stage(ctx_ref);
                    Ok(Value::Bool(stored))
                }),
            )
            .await;
        if out.is_ok() {
            self.enqueue(ctx.outbox());
        }
        drop(gate);
        self.drain().await;
        Ok(out? == Value::Bool(true))
    }

    /// `obj_chat_sent` for the host, as its own unit of work: the turn's frame is published once it commits.
    pub async fn host_chat_sent(&self, chat: &str, seq: f64) -> Res<()> {
        let mut ctx = Ctx::system();
        ctx.in_tx = true;
        let ctx_ref = &mut ctx;
        let (out, gate) = self
            .exclusive_held(
                true,
                Box::pin(async move {
                    self.chat_sent(ctx_ref, chat, seq).await?;
                    self.stage(ctx_ref);
                    Ok(Value::Null)
                }),
            )
            .await;
        if out.is_ok() {
            self.enqueue(ctx.outbox());
        }
        drop(gate);
        self.drain().await;
        out.map(|_| ())
    }

    /// `obj_chat_unsend` for the host, as its own unit of work.
    pub async fn host_chat_unsend(&self, chat: &str, seq: f64) -> Res<()> {
        self.exclusive(
            true,
            Box::pin(async move { self.chat_unsend(chat, seq).await.map(|()| Value::Null) }),
        )
        .await
        .map(|_| ())
    }

    /// `obj_chat_failed` for the host, as its own unit of work.
    pub async fn host_chat_failed(&self, chat: &str, reason: &str, clean: bool) -> Res<()> {
        self.exclusive(
            true,
            Box::pin(async move {
                self.chat_failed(chat, reason, clean)
                    .await
                    .map(|()| Value::Null)
            }),
        )
        .await
        .map(|_| ())
    }

    pub(crate) async fn batch(&self, ctx: &mut Ctx, p: &Params) -> Res<Value> {
        let ops = match p.get("ops") {
            Some(Value::Array(ops)) if !ops.is_empty() => ops,
            _ => {
                return Err(invalid("ops is a non-empty list of {method, params}"));
            }
        };
        let max = self.limits.obj_batch_ops;
        if ops.len() as u64 > max {
            return Err(err(
                ErrorCode::TooLarge,
                format!("objBatchOps: at most {max} ops in a batch"),
            ));
        }
        let mut results: Vec<Value> = Vec::new();
        let mut steps = Vec::new();
        let mut creates = creates::Creates::default();
        for (i, op) in ops.iter().enumerate() {
            creates.op = i;
            ctx.batch_op = Some(i);
            match self.batch_op(ctx, op, &results, &mut creates).await {
                Ok((out, step)) => {
                    results.push(out);
                    if self.reviews_enabled()
                        && let Some(handback) = match_handback(&ctx.events, &steps, &step, &results)
                    {
                        let write = self.review_write(ctx).map_err(|e| op_error(e, i))?;
                        Box::pin(self.review_handback(&write, ctx, handback, &mut results))
                            .await
                            .map_err(|e| op_error(e, i))?;
                    }
                    ctx.delivery_ends.push(ctx.deliveries.len());
                    steps.push(step);
                }
                // A failed statement may already have aborted the transaction.
                Err(e) if sql::is_storage(&e) => return Err(op_error(e, creates.op)),
                Err(e) => {
                    // A pending write can fail before this op's validation does.
                    let error = creates.flush(self).await.err().unwrap_or(e);
                    return Err(op_error(error, creates.op));
                }
            }
        }
        creates
            .flush(self)
            .await
            .map_err(|e| op_error(e, creates.op))?;
        ctx.batch_op = None;
        Ok(json!({ "results": results }))
    }

    async fn batch_op(
        &self,
        ctx: &mut Ctx,
        op: &Value,
        results: &[Value],
        creates: &mut creates::Creates,
    ) -> Res<(Value, BatchStep)> {
        let method = match is_obj(Some(op)).and_then(|o| o.get("method")) {
            Some(Value::String(m))
                if OBJ_MUTATING.contains(&m.as_str()) && !NOT_BATCHED.contains(&m.as_str()) =>
            {
                m.as_str()
            }
            _ => {
                return Err(invalid(
                    "a batch op is {method, params} naming a mutating obj_ method other than obj_batch",
                ));
            }
        };
        let params = match op.get("params") {
            None | Some(Value::Null) => json!({}),
            Some(v) => resolve_refs(v, results)?,
        };
        let Value::Object(params) = params else {
            return Err(invalid("params is an object"));
        };
        let deferred = creates::Creates::accepts(method, &params);
        if !deferred {
            creates.flush(self).await?;
        }
        let settings = match method {
            "obj_space_create" => params.get("settings"),
            "obj_space_update" => params.get("set").and_then(|v| v.get("settings")),
            _ => None,
        };
        if settings.is_some_and(|s| s.get("review").is_some()) {
            return Err(invalid("review policy must be set outside a batch"));
        }
        ctx.delivery_mark = ctx.deliveries.len();
        ctx.replayed = false;
        let mark = ctx.events.len();
        let result = if deferred {
            let view = self.create_inner(ctx, &params, Some(creates)).await?;
            super::views::to_json(&view)?
        } else {
            self.idempotent(ctx, method, params.clone()).await?
        };
        Ok((
            result,
            BatchStep {
                method: method.to_owned(),
                params,
                index: results.len(),
                replay: ctx.replayed,
                events: mark..ctx.events.len(),
            },
        ))
    }

    /// Creates upcoming cycles, rolls over ended ones and records today's cycle history; once a day per space.
    pub(crate) fn maintain<'b>(
        &'b self,
        ctx: &'b mut Ctx,
        space: &'b Space,
    ) -> BoxFuture<'b, Res<()>> {
        Box::pin(self.maintain_now(ctx, space))
    }

    async fn maintain_now(&self, ctx: &mut Ctx, space: &Space) -> Res<()> {
        let today = today_in(&space.row.timezone, self.host.now())?;
        if space.row.checked_on.as_deref() == Some(today.as_str()) {
            return Ok(());
        }
        if ctx.in_tx {
            return self.maintain_run(ctx, space, &today).await;
        }
        if ctx.snapshot {
            ctx.upkeep.insert(space.row.id.clone());
            return Ok(());
        }
        let mut local = Ctx::new(ctx.caller.clone());
        local.in_tx = true;
        let local_ref = &mut local;
        let id = &space.row.id;
        self.sql
            .transaction(Box::pin(async move {
                let fresh = self.space_fresh(id).await?;
                let today = today_in(&fresh.row.timezone, self.host.now())?;
                if fresh.row.checked_on.as_deref() == Some(today.as_str()) {
                    return Ok(Value::Null);
                }
                self.maintain_run(local_ref, &fresh, &today).await?;
                self.deliver(local_ref).await?;
                Ok(Value::Null)
            }))
            .await?;
        ctx.events.append(&mut local.events);
        ctx.chats.append(&mut local.chats);
        ctx.chats_ended.append(&mut local.chats_ended);
        ctx.chat_messages.append(&mut local.chat_messages);
        Ok(())
    }

    async fn cycles(&self, space: &str) -> Res<Vec<Cyc>> {
        let mut list = Vec::new();
        for r in self
            .sql
            .all(
                "SELECT * FROM obj_records WHERE space = ? AND type = 'cycle' AND archived_at IS NULL",
                &sql_args![space],
            )
            .await?
        {
            let row = RecordRow::from_row(&r)?;
            let d = json_stored(
                Some(&row.data),
                json!({"number": 0, "starts_on": "", "ends_on": "", "completed_at": null, "name": null}),
            )?;
            list.push(Cyc { row, d });
        }
        list.sort_by_key(Cyc::starts_on);
        Ok(list)
    }

    async fn maintain_run(&self, ctx: &mut Ctx, space: &Space, today: &str) -> Res<()> {
        let today = today.to_owned();
        if let Some(cyc) = &space.cyc {
            let len = i64::from(cyc.weeks) * 7;
            let mut list = self.cycles(&space.row.id).await?;
            let started = cyc.starts_on <= today;
            let covered = |list: &[Cyc]| {
                list.iter()
                    .any(|c| c.starts_on() <= today && today <= c.ends_on())
            };
            let mut start = match list.last() {
                Some(last) if covered(&list) || !started => day(&last.ends_on(), 1)?,
                _ => cyc.starts_on.clone(),
            };
            while start <= today && day(&start, len - 1)? < today {
                start = day(&start, len)?;
            }
            let mut guard = 0;
            loop {
                let future = list.iter().filter(|c| c.starts_on() > today).count();
                let needs_current = started && !covered(&list);
                if !(future < cyc.upcoming as usize || needs_current) {
                    break;
                }
                let g = guard;
                guard += 1;
                if g >= 16 {
                    break;
                }
                let ends = day(&start, len - 1)?;
                if list
                    .iter()
                    .any(|c| !(ends < c.starts_on() || start > c.ends_on()))
                {
                    start = day(&start, len)?;
                    continue;
                }
                let number = list.iter().fold(0.0_f64, |m, c| m.max(c.number())) + 1.0;
                let now = self.host.now();
                self.sql
                    .all(
                        "INSERT INTO obj_records (id, space, item, type, position, data, created_by, created_at, updated_at, archived_at) VALUES (?, ?, NULL, 'cycle', ?, ?, 'system', ?, ?, NULL)",
                        &sql_args![
                            new_id("cyc", now),
                            &space.row.id,
                            js_integer(number).map_or(SqlValue::Real(number), SqlValue::Int),
                            json!({
                                "number": crate::types::js_number(number),
                                "name": null,
                                "starts_on": start,
                                "ends_on": ends,
                                "completed_at": null,
                            })
                            .to_string(),
                            now,
                            now
                        ],
                    )
                    .await?;
                list = self.cycles(&space.row.id).await?;
                start = day(&ends, 1)?;
            }
        }
        let list = self.cycles(&space.row.id).await?;
        let rollover = space.cyc.as_ref().is_none_or(|c| c.rollover);
        for (i, c) in list.iter().enumerate() {
            let (starts_on, ends_on) = (c.starts_on(), c.ends_on());
            if ends_on < today && c.d.get("completed_at") == Some(&Value::Null) {
                self.record_day(&c.row.id, space, &ends_on).await?;
                let fin = self.cycle_rollup(&space.row.id, &c.row.id).await?;
                let next = list[i + 1..].iter().find(|n| n.ends_on() >= today);
                while let Some(next) = next.filter(|_| rollover) {
                    let page = self
                        .sql
                        .all(
                            "SELECT * FROM obj_items WHERE space = ? AND cycle = ? AND kind = 'issue' AND state_cat NOT IN ('completed', 'canceled') AND archived_at IS NULL ORDER BY id LIMIT ?",
                            &sql_args![&space.row.id, &c.row.id, RELEASE_PAGE],
                        )
                        .await?;
                    let n = page.len();
                    for r in page {
                        let mut row = ItemRow::from_row(&r)?;
                        self.sql
                            .all(
                                "UPDATE obj_items SET cycle = ?, updated_at = ?, version = version + 1 WHERE id = ?",
                                &sql_args![&next.row.id, self.host.now(), &row.id],
                            )
                            .await?;
                        row.cycle = Some(next.row.id.clone());
                        let current = self
                            .space_by_id(&space.row.id)
                            .await?
                            .ok_or_else(not_found)?;
                        let mut changes = Map::new();
                        changes
                            .insert("cycle".into(), json!({"from": c.row.id, "to": next.row.id}));
                        let number = next
                            .d
                            .get("number")
                            .map_or_else(|| "undefined".to_owned(), js_string);
                        self.event(
                            ctx,
                            &current,
                            Some(&row),
                            ObjEventType::Cycle,
                            Some(changes),
                            None,
                            &format!("rolled over to cycle {number}"),
                            Some("system"),
                            &[],
                        )
                        .await?;
                        self.note_cycle_add(&next.row.id, row.estimate.unwrap_or(1.0), &today)
                            .await?;
                    }
                    if (n as i64) < RELEASE_PAGE {
                        break;
                    }
                }
                let mut data = match c.row.data()? {
                    Value::Object(m) => m,
                    _ => Map::new(),
                };
                data.insert("completed_at".into(), self.host.now().into());
                data.insert(
                    "final".into(),
                    serde_json::to_value(fin).unwrap_or(Value::Null),
                );
                self.sql
                    .all(
                        "UPDATE obj_records SET data = ? WHERE id = ?",
                        &sql_args![Value::Object(data).to_string(), &c.row.id],
                    )
                    .await?;
            } else if starts_on <= today && today <= ends_on {
                self.record_day(&c.row.id, space, &today).await?;
            }
        }
        self.sql
            .all(
                "UPDATE obj_spaces SET checked_on = ? WHERE id = ?",
                &sql_args![&today, &space.row.id],
            )
            .await?;
        Ok(())
    }

    pub(crate) async fn record_day(&self, cycle: &str, space: &Space, date: &str) -> Res<()> {
        let a = sql::one(
            self.sql(),
            "SELECT SUM(CASE WHEN state_cat != 'canceled' THEN IFNULL(estimate, 1) ELSE 0 END) AS p, SUM(CASE WHEN state_cat = 'completed' THEN IFNULL(estimate, 1) ELSE 0 END) AS pc,
        SUM(CASE WHEN state_cat = 'started' THEN IFNULL(estimate, 1) ELSE 0 END) AS ps FROM obj_items WHERE space = ? AND cycle = ? AND kind = 'issue' AND archived_at IS NULL",
            &sql_args![&space.row.id, cycle],
        )
        .await?
        .unwrap_or_default();
        self.sql
            .all(
                "INSERT OR IGNORE INTO obj_cycle_days (cycle, date, points, completed, started) VALUES (?, ?, ?, ?, ?)",
                &sql_args![
                    cycle,
                    date,
                    a.opt_num("p")?.unwrap_or(0.0),
                    a.opt_num("pc")?.unwrap_or(0.0),
                    a.opt_num("ps")?.unwrap_or(0.0)
                ],
            )
            .await?;
        Ok(())
    }
}

/// Replaces `$<n>` and `$<n>.<field>` strings with the id or a field of an earlier op's result.
fn resolve_refs(v: &Value, results: &[Value]) -> Res<Value> {
    match v {
        Value::String(s) => {
            let Some((index, field)) = batch_ref(s) else {
                return Ok(v.clone());
            };
            let r = index
                .parse::<usize>()
                .ok()
                .and_then(|i| results.get(i))
                .filter(|r| truthy(r))
                .ok_or_else(|| invalid(format!("{s} refers to an op that has not run")))?;
            r.get(field.unwrap_or("id"))
                .cloned()
                .ok_or_else(|| invalid(format!("{s} names no field of that result")))
        }
        Value::Array(a) => a
            .iter()
            .map(|x| resolve_refs(x, results))
            .collect::<Res<Vec<_>>>()
            .map(Value::Array),
        Value::Object(o) => o
            .iter()
            .map(|(k, x)| Ok((k.clone(), resolve_refs(x, results)?)))
            .collect::<Res<Map<_, _>>>()
            .map(Value::Object),
        _ => Ok(v.clone()),
    }
}

/// `/^\$(\d+)(?:\.([a-z_]+))?$/`
fn batch_ref(s: &str) -> Option<(&str, Option<&str>)> {
    let rest = s.strip_prefix('$')?;
    let (index, field) = match rest.split_once('.') {
        Some((i, f)) => (i, Some(f)),
        None => (rest, None),
    };
    if index.is_empty() || !index.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    if let Some(f) = field
        && (f.is_empty() || !f.bytes().all(|b| b.is_ascii_lowercase() || b == b'_'))
    {
        return None;
    }
    Some((index, field))
}
