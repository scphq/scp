//! Subscriptions, events, notifications and the inbox.
use super::query::{decode_cursor, encode_cursor, timestamp_ms};
use super::views::{cursor_arg, done, number_arg, page_limit, to_json};
use super::*;
use crate::sql_args;
use crate::types::{
    ObjChange, ObjEvent, ObjEventRecord, ObjEventType, ObjItemRef, ObjKind, ObjNotification,
    ObjReason, ObjReviewDismissal, ObjReviewState,
};
use indexmap::{IndexMap, IndexSet};
use std::collections::{BTreeMap, HashMap};

#[derive(Clone, Copy)]
pub(in crate::engine) struct RoundEvent<'a> {
    pub id: &'a str,
    pub reviewer: &'a str,
    pub requested_by: &'a str,
    pub state: ObjReviewState,
    pub used_version: Option<i64>,
    pub dismissal: Option<ObjReviewDismissal>,
}

impl<'a> From<&'a ReviewRow> for RoundEvent<'a> {
    fn from(row: &'a ReviewRow) -> Self {
        Self {
            id: &row.id,
            reviewer: &row.reviewer,
            requested_by: &row.requested_by,
            state: row.state,
            used_version: row.used_version,
            dismissal: row.dismissal,
        }
    }
}

impl RoundEvent<'_> {
    fn side(self) -> Value {
        json!({
            "id": self.id,
            "state": self.state,
            "used_version": self.used_version,
            "dismissal": self.dismissal,
        })
    }
}

#[derive(Clone, Copy)]
pub(in crate::engine) struct ReviewAudience<'a> {
    reviewer: &'a str,
    requester: &'a str,
    assigned: bool,
    status: Option<&'a str>,
}

const LOUD: &[ObjEventType] = &[
    ObjEventType::Assigned,
    ObjEventType::State,
    ObjEventType::Commented,
    ObjEventType::Related,
    ObjEventType::Posted,
];
const REASON_RANK: &[ObjReason] = &[
    ObjReason::Assigned,
    ObjReason::Mention,
    ObjReason::Review,
    ObjReason::Owner,
    ObjReason::Agent,
    ObjReason::Ancestor,
    ObjReason::Subscribed,
    ObjReason::Due,
];

/// What a `#obj.<space>[.<n>]` topic names.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ObjTarget {
    Item(String),
    Space(String),
}

/// What an event shows in place of an item its reader cannot read (SPEC 21.7).
pub const HIDDEN_ITEM_TEXT: &str = "an item you can't see";

/// The other items a change names: a relation's other end, a project's initiatives.
fn refs_of(changes: &Map<String, Value>) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(rel) = changes.get("relation") {
        for side in ["from", "to"] {
            if let Some(Value::Object(end)) = rel.get(side) {
                for k in ["to", "from"] {
                    if let Some(Value::String(id)) = end.get(k) {
                        out.push(id.clone());
                    }
                }
            }
        }
    }
    if let Some(ini) = changes.get("initiatives") {
        for side in ["from", "to"] {
            if let Some(Value::Array(ids)) = ini.get(side) {
                out.extend(ids.iter().filter_map(Value::as_str).map(str::to_owned));
            }
        }
    }
    out
}

/// Changes with every reference to a hidden item replaced by `{hidden: true}`.
fn hide_refs(changes: &mut BTreeMap<String, ObjChange>, hidden: &IndexSet<String>) {
    let hide = |v: &mut Value| {
        if v.as_str().is_some_and(|id| hidden.contains(id)) {
            *v = json!({"hidden": true});
        }
    };
    if let Some(rel) = changes.get_mut("relation") {
        for side in [&mut rel.from, &mut rel.to] {
            if let Value::Object(end) = side {
                for k in ["to", "from"] {
                    if let Some(v) = end.get_mut(k) {
                        hide(v);
                    }
                }
            }
        }
    }
    if let Some(ini) = changes.get_mut("initiatives") {
        for side in [&mut ini.from, &mut ini.to] {
            if let Value::Array(ids) = side {
                ids.iter_mut().for_each(hide);
            }
        }
    }
}

/// `text` with the short id `id` replaced wherever it stands alone.
pub fn replace_short_id(text: &str, id: &str, by: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    let mut before: Option<char> = None;
    while let Some(at) = rest.find(id) {
        let prev = rest[..at].chars().last().or(before);
        let next = rest[at + id.len()..].chars().next();
        let alone = !prev.is_some_and(|c| c.is_ascii_alphanumeric() || c == '-')
            && !next.is_some_and(|c| c.is_ascii_digit());
        out.push_str(&rest[..at]);
        out.push_str(if alone { by } else { id });
        before = id.chars().last();
        rest = &rest[at + id.len()..];
    }
    out.push_str(rest);
    out
}

fn rank(r: ObjReason) -> usize {
    REASON_RANK
        .iter()
        .position(|x| *x == r)
        .unwrap_or(usize::MAX)
}

fn changes_of(m: &Map<String, Value>) -> BTreeMap<String, ObjChange> {
    m.iter()
        .map(|(k, v)| {
            (
                k.clone(),
                ObjChange {
                    from: v.get("from").cloned().unwrap_or(Value::Null),
                    to: v.get("to").cloned().unwrap_or(Value::Null),
                },
            )
        })
        .collect()
}

fn record_of(v: &Value) -> Option<ObjEventRecord> {
    serde_json::from_value(v.clone()).ok()
}

/// A slug and an optional item number from `obj.<space>[.<n>]`.
fn topic_parts(name: &str) -> Option<(&str, Option<&str>)> {
    let rest = name.strip_prefix("obj.")?;
    let (slug, number) = match rest.split_once('.') {
        Some((slug, n)) => (slug, Some(n)),
        None => (rest, None),
    };
    let mut b = slug.bytes();
    let first = b.next()?;
    let ok = (first.is_ascii_lowercase() || first.is_ascii_digit())
        && slug.len() <= 32
        && b.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-');
    let number_ok = number
        .is_none_or(|n| !n.is_empty() && n.len() <= 9 && n.bytes().all(|c| c.is_ascii_digit()));
    (ok && number_ok).then_some((slug, number))
}

impl Objectives {
    pub(crate) fn subscribe<'b>(
        &'b self,
        ctx: &'b mut Ctx,
        p: &'b Params,
    ) -> BoxFuture<'b, Res<Value>> {
        Box::pin(self.subscribe_now(ctx, p))
    }

    async fn subscribe_now(&self, ctx: &mut Ctx, p: &Params) -> Res<Value> {
        let Some(Value::String(topic)) = p.get("topic") else {
            return self.subscribe_to(ctx, p).await;
        };
        let home = topic.rsplit_once('#').map_or("", |(h, _)| h);
        let home = home.strip_suffix('/').unwrap_or(home);
        if !home.is_empty() && !self.host.is_home(home) {
            return Err(err(ErrorCode::NotFound, format!("no topic {topic}")));
        }
        let name = topic.rsplit_once('#').map_or(topic.as_str(), |(_, n)| n);
        let caller = ctx.caller.clone();
        let Some(target) = self.topic_target(&caller, name).await? else {
            return Err(invalid("topic is <home>/#obj.<space>[.<n>]"));
        };
        let mut rest = p.clone();
        rest.shift_remove("topic");
        rest.shift_remove("item");
        rest.shift_remove("space");
        let replay = rest.shift_remove("replay");
        match &target {
            ObjTarget::Item(id) => rest.insert("item".into(), Value::from(id.clone())),
            ObjTarget::Space(id) => rest.insert("space".into(), Value::from(id.clone())),
        };
        let mut out = self.subscribe_to(ctx, &rest).await?;
        let n = match &replay {
            Some(Value::Bool(true)) => 20,
            Some(Value::Number(n)) => n.as_f64().unwrap_or(0.0).floor().clamp(0.0, 100.0) as i64,
            _ => 0,
        };
        if n > 0 && out["subscribed"] == Value::Bool(true) {
            let events = self.recent_events(&ctx.caller, &target, n).await?;
            out["events"] = to_json(&events)?;
        }
        Ok(out)
    }

    async fn subscribe_to(&self, ctx: &mut Ctx, p: &Params) -> Res<Value> {
        let on = match p.get("on") {
            None | Some(Value::Null) => true,
            Some(Value::Bool(b)) => *b,
            Some(_) => return Err(invalid("on is a boolean")),
        };
        let (target, space, role) = if let Some(item) = p.get("item") {
            let f = self.item(ctx, item, "item").await?;
            (f.item.id, f.space, f.role)
        } else {
            let (space, role) = self
                .space(ctx, p.get("space").unwrap_or(&Value::Null))
                .await?;
            (space.row.id.clone(), space, role)
        };
        let mut principal = ctx.caller.principal.clone();
        if let Some(v) = p.get("principal") {
            principal = self.principal_input(ctx, Some(v), "principal").await?;
            if principal != ctx.caller.principal
                && role != ObjRole::Admin
                && !(ctx.caller.kind == ObjCallerKind::Agent
                    && self.host.authority(&ctx.caller.principal, &principal).await)
            {
                return Err(err(
                    ErrorCode::ScopeRefused,
                    "subscribing another principal needs a space admin or authority over that agent",
                ));
            }
            if self.principal_role(&principal, &space).await?.is_none() {
                return Err(invalid("that principal is not a member of the space"));
            }
        }
        if on {
            self.sub(&target, &principal, &space.row.id).await?;
        } else {
            self.sql
                .all(
                    "DELETE FROM obj_subs WHERE target = ? AND principal = ?",
                    &sql_args![&target, &principal],
                )
                .await?;
        }
        Ok(json!({ "subscribed": on }))
    }

    /// The item or space a `#obj.<space>[.<n>]` topic name names, for SPEC 20 subscribe, or `None`.
    pub async fn topic_target(&self, caller: &ObjCaller, name: &str) -> Res<Option<ObjTarget>> {
        let out: Option<(bool, String)> = self
            .in_snapshot(Box::pin(async move {
                let target = self.topic_target_now(caller, name).await?.map(|t| match t {
                    ObjTarget::Item(id) => (true, id),
                    ObjTarget::Space(id) => (false, id),
                });
                Ok(json!(target))
            }))
            .await?;
        Ok(out.map(|(item, id)| {
            if item {
                ObjTarget::Item(id)
            } else {
                ObjTarget::Space(id)
            }
        }))
    }

    async fn topic_target_now(&self, caller: &ObjCaller, name: &str) -> Res<Option<ObjTarget>> {
        let Some((slug, number)) = topic_parts(name) else {
            return Ok(None);
        };
        let mut ctx = Ctx::new(caller.clone());
        let (space, _) = self.space(&mut ctx, &Value::from(slug)).await?;
        let Some(number) = number else {
            return Ok(Some(ObjTarget::Space(space.row.id)));
        };
        let n: i64 = number.parse().unwrap_or_default();
        let row = sql::one(
            self.sql(),
            "SELECT id FROM obj_items WHERE space = ? AND number = ?",
            &sql_args![&space.row.id, n],
        )
        .await?;
        match row {
            Some(r) => Ok(Some(ObjTarget::Item(r.str("id")?))),
            None => Err(err(
                ErrorCode::NotFound,
                format!("no topic {}/#{name}", self.host.home()),
            )),
        }
    }

    /// Replays the last `n` events of an item or space to a subscriber as notifications only.
    pub async fn recent_events(
        &self,
        caller: &ObjCaller,
        target: &ObjTarget,
        n: i64,
    ) -> Res<Vec<ObjEvent>> {
        self.in_snapshot(Box::pin(async move {
            let events = self.recent_events_now(caller, target, n).await?;
            serde_json::to_value(events).map_err(|e| sql::storage(format!("events: {e}")))
        }))
        .await
    }

    /// A direct reader's work in one storage snapshot, so its authorization and the data it guards come from one commit.
    pub(crate) async fn in_snapshot<T: serde::de::DeserializeOwned>(
        &self,
        work: sql::TxWork<'_>,
    ) -> Res<T> {
        let out = self.sql.read(work).await?;
        serde_json::from_value(out).map_err(|e| sql::storage(format!("snapshot read: {e}")))
    }

    async fn recent_events_now(
        &self,
        caller: &ObjCaller,
        target: &ObjTarget,
        n: i64,
    ) -> Res<Vec<ObjEvent>> {
        let space = match target {
            ObjTarget::Item(id) => self.item_row(id).await?.map(|r| r.space),
            ObjTarget::Space(id) => Some(id.clone()),
        };
        let visible = match &space {
            Some(space) => self.sees(caller, space).await?,
            None => false,
        };
        if !visible {
            return Err(err(ErrorCode::NotFound, "no such item or space"));
        }
        let rows = match target {
            ObjTarget::Item(id) => {
                self.sql
                    .all(
                        "SELECT * FROM obj_events WHERE item = ? ORDER BY seq DESC LIMIT ?",
                        &sql_args![id, n],
                    )
                    .await?
            }
            ObjTarget::Space(id) => {
                self.sql
                    .all(
                        "SELECT * FROM obj_events WHERE space = ? ORDER BY seq DESC LIMIT ?",
                        &sql_args![id, n],
                    )
                    .await?
            }
        };
        let mut out = Vec::with_capacity(rows.len());
        for r in rows.iter().rev() {
            let event = self.event_view(&EventRow::from_row(r)?).await?;
            out.push(self.event_for(caller, &event).await?);
        }
        Ok(out)
    }

    /// A principal as a caller, as [`Objectives::principal_role`] sees it.
    pub(crate) async fn caller_of(&self, principal: &str) -> ObjCaller {
        let kind = match self.host.principal(principal).await.map(|p| p.kind) {
            Some(ObjPrincipalKind::Agent) => ObjCallerKind::Agent,
            Some(ObjPrincipalKind::Member) => ObjCallerKind::Member,
            _ => ObjCallerKind::Human,
        };
        let steward = kind != ObjCallerKind::Agent && self.host.steward(principal).await;
        ObjCaller {
            principal: principal.to_owned(),
            kind,
            steward,
            read_only: false,
        }
    }

    /// Whether `caller` may read the item `id`.
    pub(crate) async fn readable(&self, caller: &ObjCaller, id: &str) -> Res<bool> {
        let Some(row) = self.item_row(id).await? else {
            return Ok(false);
        };
        Ok(match self.space_by_id(&row.space).await? {
            Some(space) => self.role_of(caller, &space).await?.is_some(),
            None => false,
        })
    }

    /// The items a change names that `caller` cannot read.
    async fn hidden_in(
        &self,
        caller: &ObjCaller,
        changes: Option<&Map<String, Value>>,
    ) -> Res<IndexSet<String>> {
        let mut out = IndexSet::new();
        for id in changes.map(refs_of).unwrap_or_default() {
            if !out.contains(&id) && !self.readable(caller, &id).await? {
                out.insert(id);
            }
        }
        Ok(out)
    }

    /// `text` with the short ids of `hidden` items replaced by the placeholder.
    async fn hide_short_ids(&self, text: &str, hidden: &IndexSet<String>) -> Res<String> {
        let mut out = text.to_owned();
        for id in hidden {
            if let Some(row) = self.item_row(id).await?
                && let Some(space) = self.space_by_id(&row.space).await?
            {
                out = replace_short_id(&out, &self.short_id(&space, &row), HIDDEN_ITEM_TEXT);
            }
        }
        Ok(out)
    }

    /// An event as `caller` may see it (SPEC 21.7): another item it names that the caller cannot read shows as
    /// `{hidden: true}`, and its short id in the summary as the placeholder text.
    pub async fn event_for(&self, caller: &ObjCaller, event: &ObjEvent) -> Res<ObjEvent> {
        let changes = match event.changes.as_ref().map(serde_json::to_value) {
            Some(Ok(Value::Object(m))) => Some(m),
            _ => None,
        };
        let hidden = self.hidden_in(caller, changes.as_ref()).await?;
        if hidden.is_empty() {
            return Ok(event.clone());
        }
        let mut out = event.clone();
        if let Some(c) = &mut out.changes {
            hide_refs(c, &hidden);
        }
        out.summary = self.hide_short_ids(&event.summary, &hidden).await?;
        Ok(out)
    }

    pub(crate) async fn event_view(&self, r: &EventRow) -> Res<ObjEvent> {
        let space = self
            .space_by_id(&r.space)
            .await?
            .ok_or_else(|| sql::storage(format!("event {} has no space", r.id)))?;
        let changes = match json_stored(r.changes.as_deref(), Value::Null)? {
            Value::Object(m) => Some(changes_of(&m)),
            _ => None,
        };
        let record = record_of(&json_stored(r.record.as_deref(), Value::Null)?);
        Ok(ObjEvent {
            id: r.id.clone(),
            space: self.space_address(&space),
            seq: r.seq as u64,
            at: iso_ms(r.at),
            actor: r.actor.clone(),
            item: r.item.clone(),
            kind: r.kind,
            changes,
            record,
            summary: r.summary.clone(),
        })
    }

    pub(crate) fn events_list<'b>(
        &'b self,
        ctx: &'b mut Ctx,
        p: &'b Params,
    ) -> BoxFuture<'b, Res<Value>> {
        Box::pin(self.events_list_now(ctx, p))
    }

    async fn events_list_now(&self, ctx: &mut Ctx, p: &Params) -> Res<Value> {
        let (space, _) = self
            .space(ctx, p.get("space").unwrap_or(&Value::Null))
            .await?;
        let after = match p.get("after") {
            None | Some(Value::Null) => 0.0,
            Some(v) => js_to_number(v),
        };
        if !(after.is_finite() && after.fract() == 0.0 && after >= 0.0) {
            return Err(invalid("after is a seq"));
        }
        let after = after as i64;
        let limit =
            page_limit(p.get("limit"), 100.0, 500).ok_or_else(|| invalid("limit is 1 to 500"))?;
        let rows = if let Some(item) = p.get("item") {
            let f = self.item(ctx, item, "item").await?;
            self.sql
                .all(
                    "SELECT * FROM obj_events WHERE item = ? AND seq > ? AND space = ? ORDER BY seq LIMIT ?",
                    &sql_args![&f.item.id, after, &space.row.id, limit as i64 + 1],
                )
                .await?
        } else {
            self.sql
                .all(
                    "SELECT * FROM obj_events WHERE space = ? AND seq > ? ORDER BY seq LIMIT ?",
                    &sql_args![&space.row.id, after, limit as i64 + 1],
                )
                .await?
        };
        let more = rows.len() > limit;
        let mut events = Vec::new();
        let mut actors = Vec::new();
        for r in rows.iter().take(limit) {
            let r = EventRow::from_row(r)?;
            actors.push(r.actor.clone());
            let event = self.event_view(&r).await?;
            events.push(self.event_for(&ctx.caller, &event).await?);
        }
        let cursor = match events.last() {
            Some(last) if more => Value::from(last.seq.to_string()),
            _ => Value::Null,
        };
        let principals = self.principal_map(actors).await?;
        Ok(json!({
            "events": to_json(&events)?,
            "cursor": cursor,
            "principals": to_json(&principals)?,
        }))
    }

    /// Appends an event, notifies its audience and queues its live emission and messages.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn event<'b>(
        &'b self,
        ctx: &'b mut Ctx,
        space: &'b Space,
        item: Option<&'b ItemRow>,
        kind: ObjEventType,
        changes: Option<Map<String, Value>>,
        record: Option<Value>,
        summary: &'b str,
        actor: Option<&'b str>,
        mentioned: &'b [String],
    ) -> BoxFuture<'b, Res<()>> {
        Box::pin(async move {
            self.event_now(
                ctx, space, item, kind, changes, record, summary, actor, mentioned, None, None,
            )
            .await
            .map(|_| ())
        })
    }

    pub(in crate::engine) async fn review_change(
        &self,
        ctx: &mut Ctx,
        space: &Space,
        item: &ItemRow,
        before: Option<&ReviewRow>,
        after: RoundEvent<'_>,
    ) -> Res<i64> {
        let (summary, status) = match after.state {
            ObjReviewState::Requested => ("Independent review requested", Some(after.reviewer)),
            ObjReviewState::Approved if after.used_version.is_some() => {
                ("Independent review approval used", None)
            }
            ObjReviewState::Approved => ("Independent review approved", Some(after.requested_by)),
            ObjReviewState::ChangesRequested => (
                "Independent review requested changes",
                Some(after.requested_by),
            ),
            ObjReviewState::Dismissed => ("Independent review dismissed", None),
        };
        let audience = ReviewAudience {
            reviewer: after.reviewer,
            requester: after.requested_by,
            assigned: after.state == ObjReviewState::Requested,
            status,
        };
        let from = before.map_or(Value::Null, |row| RoundEvent::from(row).side());
        let mut changes = Map::new();
        changes.insert("review".into(), spaces::change(from, after.side()));
        Box::pin(self.event_now(
            ctx,
            space,
            Some(item),
            ObjEventType::Updated,
            Some(changes),
            None,
            summary,
            None,
            &[],
            None,
            Some(audience),
        ))
        .await
    }

    /// keeps a principal's inbox within `objInboxMax`, dropping read notifications first, then the oldest
    pub(crate) async fn trim_inbox(&self, principal: &str) -> Res<()> {
        let count = sql::one(
            self.sql(),
            "SELECT COUNT(*) AS n FROM obj_notifs WHERE principal = ?",
            &sql_args![principal],
        )
        .await?
        .ok_or_else(|| sql::storage("no count"))?
        .int("n")?;
        let over = count - self.limits.obj_inbox_max as i64;
        if over > 0 {
            self.sql
                .all(
                    "DELETE FROM obj_notifs WHERE id IN (SELECT id FROM obj_notifs WHERE principal = ? ORDER BY read_at IS NULL, created_at, id LIMIT ?)",
                    &sql_args![principal, over],
                )
                .await?;
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) async fn event_now(
        &self,
        ctx: &mut Ctx,
        space: &Space,
        item: Option<&ItemRow>,
        kind: ObjEventType,
        changes: Option<Map<String, Value>>,
        record: Option<Value>,
        summary: &str,
        actor: Option<&str>,
        mentioned: &[String],
        mut create: Option<&mut creates::Created>,
        review: Option<ReviewAudience<'_>>,
    ) -> Res<i64> {
        let now = self.host.now();
        let actor = actor.map_or_else(|| ctx.caller.principal.clone(), str::to_owned);
        let seq = if let Some(row) = &mut create {
            row.seq = row
                .seq
                .checked_add(1)
                .ok_or_else(|| sql::storage("event seq overflow"))?;
            row.seq
        } else {
            sql::one(
                self.sql(),
                "UPDATE obj_spaces SET seq = seq + 1 WHERE id = ? RETURNING seq",
                &sql_args![&space.row.id],
            )
            .await?
            .ok_or_else(|| sql::storage(format!("no space {}", space.row.id)))?
            .int("seq")?
        };
        let id = new_id("evt", now);
        let short = js_slice(summary, 200);
        let record = record.filter(|r| !r.is_null());
        let changes_text = changes
            .as_ref()
            .map(|c| Value::Object(c.clone()).to_string());
        let args = sql_args![
            &space.row.id,
            seq,
            &id,
            now,
            &actor,
            item.map(|i| i.id.as_str()),
            kind.as_str(),
            changes_text.clone(),
            record.as_ref().map(Value::to_string),
            &short
        ];
        let quiet = if let Some(row) = create {
            row.events.extend(args);
            row.quiet
        } else {
            creates::insert_events(self.sql(), &args).await?;
            false
        };
        let event = ObjEvent {
            id: id.clone(),
            space: self.space_address(space),
            seq: seq as u64,
            at: iso_ms(now),
            actor: actor.clone(),
            item: item.map(|i| i.id.clone()),
            kind,
            changes: changes.as_ref().map(changes_of),
            record: record.as_ref().and_then(record_of),
            summary: short.clone(),
        };
        ctx.events.push(ObjEmitted {
            space: space.row.id.clone(),
            seq,
            event,
            item: item.map(|i| i.id.clone()),
        });
        let Some(item) = item.filter(|_| !quiet && kind != ObjEventType::External) else {
            return Ok(seq);
        };
        let audience = self
            .audience(
                space,
                item,
                kind,
                changes.as_ref(),
                &actor,
                mentioned,
                review,
            )
            .await?;
        if audience.is_empty() {
            return Ok(seq);
        }
        let short_id = self.short_id(space, item);
        let changes_json = changes_text.unwrap_or_else(|| "null".into());
        let loud = LOUD.contains(&kind)
            && (kind != ObjEventType::Related || changes_json.contains("\"blocks\""));
        let mut loud_to = Vec::new();
        for (principal, reason) in &audience {
            self.sql
                .all(
                    "INSERT INTO obj_notifs (id, principal, space, item, event, seq, reason, actor, summary, created_at, read_at, snoozed_until, archived_at)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, NULL, NULL, NULL)",
                    &sql_args![
                        new_id("ntf", now),
                        principal,
                        &space.row.id,
                        &item.id,
                        &id,
                        seq,
                        reason.as_str(),
                        &actor,
                        &short,
                        now
                    ],
                )
                .await?;
            self.trim_inbox(principal).await?;
            if (loud
                || *reason == ObjReason::Mention
                || review.and_then(|r| r.status) == Some(principal.as_str()))
                && self
                    .host
                    .principal(principal)
                    .await
                    .is_some_and(|p| p.kind == ObjPrincipalKind::Agent)
            {
                loud_to.push(principal.clone());
            }
        }
        let mut texts: IndexMap<String, Vec<String>> = IndexMap::new();
        for principal in loud_to {
            let caller = self.caller_of(&principal).await;
            let hidden = self.hidden_in(&caller, changes.as_ref()).await?;
            let text = if hidden.is_empty() {
                format!("{short_id} {short}")
            } else {
                format!("{short_id} {}", self.hide_short_ids(&short, &hidden).await?)
            };
            texts.entry(text).or_default().push(principal);
        }
        for (text, to) in texts {
            ctx.deliveries.push(ObjDelivery {
                actor: actor.clone(),
                to,
                text,
                via: self.item_topic(space, Some(item)),
                obj: ObjRef {
                    space: self.space_address(space),
                    item: item.id.clone(),
                    seq,
                    kind,
                },
            });
        }
        Ok(seq)
    }

    pub(super) async fn status_recipient(&self, id: &str, space: &Space) -> Res<bool> {
        let facts = self
            .review_facts()?
            .principal_facts(id)
            .await
            .map_err(lookup_error)?;
        Ok(
            facts.is_some_and(|p| !p.retired && p.view.kind == ObjPrincipalKind::Agent)
                && self.principal_role(id, space).await?.is_some(),
        )
    }

    pub(super) async fn deliver_checked(&self, ctx: &Ctx, mut d: ObjDelivery) -> Res<()> {
        if d.to.is_empty() {
            return Ok(());
        }
        let item = self.item_fresh(&d.obj.item).await?;
        let space = self.space_fresh(&item.space).await?;
        let event = || {
            ctx.events
                .iter()
                .find(|e| e.space == item.space && e.seq == d.obj.seq)
                .map(|e| &e.event)
        };
        let related = if d.obj.kind == ObjEventType::Related {
            Some(event().ok_or_else(|| sql::storage("missing relation event"))?)
        } else {
            None
        };
        let review_status = d.obj.kind == ObjEventType::Updated
            && event()
                .and_then(|e| e.changes.as_ref())
                .is_some_and(|changes| changes.contains_key("review"));
        let mut groups = IndexMap::<String, Vec<String>>::new();
        for id in std::mem::take(&mut d.to) {
            if !self.status_recipient(&id, &space).await? {
                continue;
            }
            if review_status {
                let mut status = d.clone();
                status.to.push(id);
                let _ = self
                    .review_facts()?
                    .deliver_status(status)
                    .await
                    .map_err(enlist_error)?;
                continue;
            }
            let text = if let Some(event) = related {
                let rendered = self.event_for(&self.caller_of(&id).await, event).await?;
                format!("{} {}", self.short_id(&space, &item), rendered.summary)
            } else {
                d.text.clone()
            };
            groups.entry(text).or_default().push(id);
        }
        for (text, to) in groups {
            self.host
                .deliver(ObjDelivery {
                    text,
                    to,
                    ..d.clone()
                })
                .await
                .map_err(enlist_error)?;
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    async fn audience(
        &self,
        space: &Space,
        item: &ItemRow,
        kind: ObjEventType,
        changes: Option<&Map<String, Value>>,
        actor: &str,
        mentioned: &[String],
        review: Option<ReviewAudience<'_>>,
    ) -> Res<IndexMap<String, ObjReason>> {
        let mut out: IndexMap<String, ObjReason> = IndexMap::new();
        let give = |out: &mut IndexMap<String, ObjReason>, p: Option<&str>, r: ObjReason| {
            let Some(p) = p.filter(|p| !p.is_empty() && *p != actor && *p != "system") else {
                return;
            };
            if out.get(p).is_none_or(|had| rank(r) < rank(*had)) {
                out.insert(p.to_owned(), r);
            }
        };
        for s in self
            .sql
            .all(
                "SELECT principal FROM obj_subs WHERE target IN (?, ?)",
                &sql_args![&item.id, &space.row.id],
            )
            .await?
        {
            give(
                &mut out,
                Some(s.str("principal")?.as_str()),
                ObjReason::Subscribed,
            );
        }
        let review_state = kind == ObjEventType::State
            && item.kind == ObjKind::Issue
            && item.state.as_ref().is_some_and(|st| {
                space
                    .st
                    .iter()
                    .find(|s| &s.id == st)
                    .is_some_and(|s| s.needs_human)
            });
        let ancestors = (kind == ObjEventType::State && (done(item.state_cat) || review_state))
            || kind == ObjEventType::Posted;
        if ancestors && space.set.notify_ancestors {
            let above: Vec<&str> = item
                .path_ids()
                .into_iter()
                .filter(|x| *x != item.id)
                .collect();
            if !above.is_empty() {
                for r in self
                    .sql
                    .all(
                        "SELECT owner FROM obj_items WHERE id IN (SELECT value FROM json_each(?)) AND owner IS NOT NULL",
                        &[SqlValue::json_list(&above)],
                    )
                    .await?
                {
                    give(&mut out, Some(r.str("owner")?.as_str()), ObjReason::Ancestor);
                }
            }
        }
        if let Some(review) = review {
            let reason = if review.assigned {
                ObjReason::Assigned
            } else {
                ObjReason::Subscribed
            };
            give(&mut out, Some(review.reviewer), reason);
            give(&mut out, Some(review.requester), ObjReason::Subscribed);
        }
        give(&mut out, item.agent.as_deref(), ObjReason::Agent);
        give(
            &mut out,
            item.owner.as_deref(),
            if review_state {
                ObjReason::Review
            } else {
                ObjReason::Owner
            },
        );
        for m in mentioned {
            give(&mut out, Some(m.as_str()), ObjReason::Mention);
        }
        if kind == ObjEventType::Assigned
            && let Some(changes) = changes
        {
            for field in ["owner", "agent"] {
                let to = changes.get(field).map(|c| &c["to"]);
                if let Some(to) = to.filter(|t| truthy(t)) {
                    give(&mut out, Some(js_string(to).as_str()), ObjReason::Assigned);
                }
            }
        }
        if kind == ObjEventType::Created {
            for who in [&item.owner, &item.agent].into_iter().flatten() {
                if who != actor {
                    out.insert(who.clone(), ObjReason::Assigned);
                }
            }
        }
        let keys: Vec<String> = out.keys().cloned().collect();
        for principal in keys {
            if self.principal_role(&principal, space).await?.is_none() {
                out.shift_remove(&principal);
            }
        }
        Ok(out)
    }

    pub(crate) async fn inbox(&self, ctx: &mut Ctx, p: &Params) -> Res<Value> {
        let max = self.limits.obj_page_max;
        let limit = page_limit(p.get("limit"), (max as f64).min(50.0), max)
            .ok_or_else(|| invalid(format!("limit is 1 to {max}")))?;
        let now = self.host.now();
        let archived = p.get("archived") == Some(&Value::Bool(true));
        let mut where_ = vec![
            "principal = ?",
            if archived {
                "archived_at IS NOT NULL"
            } else {
                "archived_at IS NULL"
            },
        ];
        let mut args: Vec<SqlValue> = vec![SqlValue::from(&ctx.caller.principal)];
        where_.push("(snoozed_until IS NULL OR snoozed_until <= ?)");
        args.push(SqlValue::Int(now));
        let seen: Vec<String> = self
            .visible_spaces(&ctx.caller, true)
            .await?
            .into_iter()
            .map(|(s, _)| s.row.id)
            .collect();
        where_.push("space IN (SELECT value FROM json_each(?))");
        args.push(SqlValue::json_list(&seen));
        if p.get("unread") == Some(&Value::Bool(true)) {
            where_.push("read_at IS NULL");
        }
        if let Some(cursor) = p.get("cursor").filter(|c| !c.is_null()) {
            let raw = decode_cursor(cursor, 3)?;
            if !(raw[0].as_f64().is_some_and(f64::is_finite)
                && raw[1].as_f64().is_some_and(f64::is_finite)
                && raw[2].is_string())
            {
                return Err(invalid(
                    "unknown or expired cursor: list again from the start",
                ));
            }
            let values = raw.iter().map(cursor_arg).collect::<Res<Vec<_>>>()?;
            let [at, seq, id] = <[SqlValue; 3]>::try_from(values)
                .map_err(|_| invalid("unknown or expired cursor: list again from the start"))?;
            where_
                .push("(created_at < ? OR (created_at = ? AND (seq < ? OR (seq = ? AND id < ?))))");
            args.extend([at.clone(), at, seq.clone(), seq, id]);
        }
        args.push(SqlValue::Int(limit as i64 + 1));
        let rows = self
            .sql
            .all(
                &format!(
                    "SELECT * FROM obj_notifs WHERE {} ORDER BY created_at DESC, seq DESC, id DESC LIMIT ?",
                    where_.join(" AND ")
                ),
                &args,
            )
            .await?;
        let more = rows.len() > limit;
        let page = rows
            .iter()
            .take(limit)
            .map(NotifRow::from_row)
            .collect::<Res<Vec<_>>>()?;
        let mut list = Vec::new();
        for r in &page {
            let Some(s) = self.space_by_id(&r.space).await? else {
                continue;
            };
            if self.role_of(&ctx.caller, &s).await?.is_some() {
                list.push(r);
            }
        }
        let unread = self.unread_at(&ctx.caller, now).await?;
        let mut items: HashMap<String, ObjItemRef> = HashMap::new();
        for r in &list {
            if items.contains_key(&r.item) {
                continue;
            }
            let row = self.item_row(&r.item).await?;
            let space = match &row {
                Some(row) => self.space_by_id(&row.space).await?,
                None => None,
            };
            let reference = match (row, space) {
                (Some(row), Some(space)) => ObjItemRef {
                    id: row.id.clone(),
                    short_id: self.short_id(&space, &row),
                    address: self.item_address(&space, &row, &space.row.key),
                    title: row.title,
                },
                _ => ObjItemRef {
                    id: r.item.clone(),
                    short_id: String::new(),
                    address: String::new(),
                    title: String::new(),
                },
            };
            items.insert(r.item.clone(), reference);
        }
        let mut changes_of_event: HashMap<String, Map<String, Value>> = HashMap::new();
        for r in &list {
            if let Some(e) = sql::one(
                self.sql(),
                "SELECT changes FROM obj_events WHERE space = ? AND seq = ?",
                &sql_args![&r.space, r.seq],
            )
            .await?
                && let Value::Object(m) =
                    json_stored(e.opt_str("changes")?.as_deref(), Value::Null)?
            {
                changes_of_event.insert(r.event.clone(), m);
            }
        }
        let mut summaries = Vec::with_capacity(list.len());
        for r in &list {
            let hidden = self
                .hidden_in(&ctx.caller, changes_of_event.get(&r.event))
                .await?;
            summaries.push(if hidden.is_empty() {
                r.summary.clone()
            } else {
                self.hide_short_ids(&r.summary, &hidden).await?
            });
        }
        let notifications: Vec<ObjNotification> = list
            .iter()
            .zip(summaries)
            .map(|(r, summary)| ObjNotification {
                id: r.id.clone(),
                principal: r.principal.clone(),
                item: items[&r.item].clone(),
                event: r.event.clone(),
                seq: r.seq as u64,
                reason: r.reason,
                actor: r.actor.clone(),
                summary,
                created_at: iso_ms(r.created_at),
                read_at: iso(r.read_at),
                snoozed_until: iso(r.snoozed_until),
                archived_at: iso(r.archived_at),
            })
            .collect();
        let cursor = match page.last() {
            Some(last) if more => Value::from(encode_cursor(&[
                Value::from(last.created_at),
                Value::from(last.seq),
                Value::from(last.id.clone()),
            ])),
            _ => Value::Null,
        };
        let principals = self
            .principal_map(list.iter().map(|r| r.actor.clone()).collect::<Vec<_>>())
            .await?;
        Ok(json!({
            "notifications": to_json(&notifications)?,
            "unread": unread,
            "cursor": cursor,
            "principals": to_json(&principals)?,
        }))
    }

    /// A principal's unread count, for the dashboard's `obj_inbox` event.
    pub async fn unread(&self, principal: &str) -> Res<i64> {
        let caller = self.caller_of(principal).await;
        let caller = &caller;
        self.in_snapshot(Box::pin(async move {
            Ok(Value::from(self.unread_at(caller, self.host.now()).await?))
        }))
        .await
    }

    /// The unread notifications of a caller at `now`, counting only those of spaces it still sees.
    async fn unread_at(&self, caller: &ObjCaller, now: i64) -> Res<i64> {
        let mut n = 0;
        for r in self
            .sql
            .all(
                "SELECT space, COUNT(*) AS n FROM obj_notifs WHERE principal = ? AND read_at IS NULL AND archived_at IS NULL AND (snoozed_until IS NULL OR snoozed_until <= ?) GROUP BY space",
                &sql_args![&caller.principal, now],
            )
            .await?
        {
            if self.sees(caller, &r.str("space")?).await? {
                n += r.int("n")?;
            }
        }
        Ok(n)
    }

    pub(crate) async fn inbox_mark(&self, ctx: &mut Ctx, p: &Params) -> Res<Value> {
        let actions = ["read", "archived", "snooze_until"]
            .iter()
            .filter(|k| p.contains_key(**k))
            .count();
        if actions != 1 {
            return Err(invalid("mark read, archived or snooze_until, exactly one"));
        }
        let now = self.host.now();
        let mut set_args: Vec<SqlValue> = Vec::new();
        let set = if let Some(read) = p.get("read") {
            let Value::Bool(read) = read else {
                return Err(invalid("read is a boolean"));
            };
            if *read {
                set_args.push(SqlValue::Int(now));
                "read_at = IFNULL(read_at, ?)"
            } else {
                "read_at = NULL"
            }
        } else if let Some(archived) = p.get("archived") {
            let Value::Bool(archived) = archived else {
                return Err(invalid("archived is a boolean"));
            };
            if *archived {
                set_args.push(SqlValue::Int(now));
                "archived_at = IFNULL(archived_at, ?)"
            } else {
                "archived_at = NULL"
            }
        } else {
            let until = match p.get("snooze_until") {
                Some(Value::Null) | None => SqlValue::Null,
                Some(v) => SqlValue::Int(instant(v)?),
            };
            set_args.push(until);
            "snoozed_until = ?"
        };
        let mut where_ = vec!["principal = ?"];
        let mut args: Vec<SqlValue> = vec![SqlValue::from(&ctx.caller.principal)];
        if let Some(ids) = p.get("ids") {
            let Value::Array(list) = ids else {
                return Err(invalid("ids is a list of at most 500 notification ids"));
            };
            if list.len() > 500 {
                return Err(invalid("ids is a list of at most 500 notification ids"));
            }
            where_.push("id IN (SELECT value FROM json_each(?))");
            args.push(SqlValue::Text(ids.to_string()));
        } else if p.get("all") == Some(&Value::Bool(true)) {
            match p.get("before") {
                None => {}
                Some(n @ Value::Number(_)) => {
                    where_.push("seq <= ?");
                    args.push(number_arg(n));
                }
                Some(v) => {
                    where_.push("created_at <= ?");
                    args.push(SqlValue::Int(instant(v)?));
                }
            }
        } else {
            return Err(invalid("name ids or all"));
        }
        if matches!(p.get("snooze_until"), Some(v) if !v.is_null()) {
            if p.contains_key("ids") {
                let archived = sql::one(
                    self.sql(),
                    &format!(
                        "SELECT 1 AS n FROM obj_notifs WHERE {} AND archived_at IS NOT NULL LIMIT 1",
                        where_.join(" AND ")
                    ),
                    &args,
                )
                .await?;
                if archived.is_some() {
                    return Err(invalid("an archived notification is not snoozed"));
                }
            } else {
                where_.push("archived_at IS NULL");
            }
        }
        set_args.extend(args);
        let rows = self
            .sql
            .all(
                &format!(
                    "UPDATE obj_notifs SET {set} WHERE {} RETURNING id, space",
                    where_.join(" AND ")
                ),
                &set_args,
            )
            .await?;
        for r in &rows {
            ctx.touch(&r.str("space")?);
        }
        Ok(json!({ "updated": rows.len() }))
    }
}

/// A timestamp parameter: RFC 3339 with an offset, never a relative form.
fn instant(value: &Value) -> Res<i64> {
    value.as_str().and_then(timestamp_ms).ok_or_else(|| {
        invalid(format!(
            "{} is not a time: RFC 3339 with an offset",
            js_string(value)
        ))
    })
}
