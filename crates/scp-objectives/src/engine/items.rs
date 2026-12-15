//! Items: resolution, rights, creation, writes, moves, claims and releases.
use super::query::{
    date_parse, is_date, prefix_end, prio_rank, priority_of, rank_after, rank_between, terms_of,
    timestamp_ms, today_in,
};
use super::review::facts::ContributionChange;
use super::spaces::{change, gone, space_key_ok};
use super::*;
use crate::types::{
    ObjAgentsEdit, ObjCategory, ObjEventType, ObjItemView, ObjKind, ObjPrincipals, ObjRecordType,
    ObjState, ObjStatus, js_number,
};
use futures_util::future::BoxFuture;
use indexmap::{IndexMap, IndexSet};
use unicode_normalization::UnicodeNormalization;

/// A savepoint rollback that answers null. A receipt reserves this marker for mapping refusals.
const MAPPING_FAILED: &str = "the objective mapping failed";
/// Rows a bulk change reads or writes per statement.
pub(in crate::engine) const RELEASE_PAGE: i64 = 200;
/// What a guest may set on the issue it files.
const GUEST_FIELDS: &[&str] = &[
    "kind",
    "space",
    "parent",
    "title",
    "body",
    "priority",
    "labels",
    "estimate",
    "due",
    "subscribe",
    "client_id",
];
const STATUSES: &[ObjStatus] = &[
    ObjStatus::Backlog,
    ObjStatus::Planned,
    ObjStatus::InProgress,
    ObjStatus::Paused,
    ObjStatus::Completed,
    ObjStatus::Canceled,
];
/// Columns a write keeps out of its `changes`: derived, or moved by [`Objectives::move_item`].
const DERIVED: &[&str] = &[
    "prio_rank",
    "state_cat",
    "started_at",
    "completed_at",
    "canceled_at",
    "path",
    "depth",
    "project",
    "version",
    "updated_at",
    "last_agent",
    "review_contributors",
    "child_epoch",
];

/// Active labels in record order. An exact id takes precedence over a name.
#[derive(Default)]
pub(super) struct Labels {
    ids: IndexSet<String>,
    names: IndexMap<String, String>,
}

impl Labels {
    fn resolve(&self, obj: &Objectives, space: &Space, v: &Value) -> Res<String> {
        let Value::String(v) = v else {
            return Err(invalid("a label is an id or a name"));
        };
        self.ids
            .get(v)
            .or_else(|| self.names.get(&v.to_lowercase()))
            .cloned()
            .ok_or_else(|| invalid(format!("{v} is no label of {}", obj.space_address(space))))
    }
}

/// Side-table ids resolved while validating the fields.
#[derive(Default)]
pub(super) struct Side {
    pub labels: IndexSet<String>,
    pub initiatives: IndexSet<String>,
}

struct GrantReceipt<'a> {
    scope: &'a str,
    op_id: &'a str,
    spent: i64,
    inputs: String,
}

/// Where a release hands an agent's items.
enum ReleaseTo {
    Parent,
    Nobody,
    Agent(String),
}

impl ReleaseTo {
    /// `"parent"`, `null` or an agent's id.
    fn of(to: Option<&str>) -> Self {
        match to {
            Some("parent") => Self::Parent,
            None => Self::Nobody,
            Some(a) => Self::Agent(a.to_owned()),
        }
    }
}

/// What a release runs in.
enum ReleaseIn<'a> {
    /// a call's context, inside its transaction
    Ctx(&'a mut Ctx),
    /// the host's open transaction, publishing into the outbox
    HostTx(&'a mut ObjOutbox),
    /// a transaction of its own
    Own,
}

pub(crate) fn status_cat(s: ObjStatus) -> ObjCategory {
    match s {
        ObjStatus::Backlog => ObjCategory::Backlog,
        ObjStatus::Planned | ObjStatus::Paused => ObjCategory::Unstarted,
        ObjStatus::InProgress => ObjCategory::Started,
        ObjStatus::Completed => ObjCategory::Completed,
        ObjStatus::Canceled => ObjCategory::Canceled,
    }
}

/// `SHORT_ID`: `^([A-Z][A-Z0-9]{0,9})-(\d{1,9})$`, as the key and the number.
pub(crate) fn short_id_parts(s: &str) -> Option<(&str, i64)> {
    let (key, number) = s.split_once('-')?;
    if !space_key_ok(key)
        || number.is_empty()
        || number.len() > 9
        || !number.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    Some((key, number.parse().ok()?))
}

/// `PROJECT_SLUG`: `^[a-z0-9][a-z0-9-]{0,47}$`.
fn project_slug_ok(s: &str) -> bool {
    let b = s.as_bytes();
    !b.is_empty()
        && b.len() <= 48
        && (b[0].is_ascii_lowercase() || b[0].is_ascii_digit())
        && b[1..]
            .iter()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'-')
}

/// `EXT_KEY`: `^[A-Za-z0-9][A-Za-z0-9._:/#-]{0,127}$`.
pub(crate) fn ext_key_ok(s: &str) -> bool {
    let b = s.as_bytes();
    !b.is_empty()
        && b.len() <= 128
        && b[0].is_ascii_alphanumeric()
        && b[1..]
            .iter()
            .all(|c| c.is_ascii_alphanumeric() || b"._:/#-".contains(c))
}

/// A `YYYY-MM-DD` field value, or null.
fn day_field(v: &Value, k: &str) -> Res<Option<String>> {
    match v {
        Value::Null => Ok(None),
        Value::String(s) if is_date(s) && date_parse(&format!("{s}T00:00:00Z")).is_some() => {
            Ok(Some(s.clone()))
        }
        _ => Err(invalid(format!("{k} is YYYY-MM-DD or null"))),
    }
}

/// Whether a JSON value is the same as a nullable text column (`v === column`).
fn same(v: &Value, column: &Option<String>) -> bool {
    match (v, column) {
        (Value::Null, None) => true,
        (Value::String(s), Some(c)) => s == c,
        _ => false,
    }
}

/// An item's columns in table order, as the store holds them.
pub(crate) fn item_values(r: &ItemRow) -> Vec<(&'static str, SqlValue)> {
    vec![
        ("id", r.id.clone().into()),
        ("space", r.space.clone().into()),
        ("number", r.number.into()),
        ("kind", r.kind.as_str().into()),
        ("slug", (&r.slug).into()),
        ("title", r.title.clone().into()),
        ("body", r.body.clone().into()),
        ("state", (&r.state).into()),
        ("status", r.status.map(ObjStatus::as_str).into()),
        ("state_cat", r.state_cat.as_str().into()),
        ("priority", r.priority.into()),
        ("prio_rank", r.prio_rank.into()),
        ("estimate", r.estimate.into()),
        ("due", (&r.due).into()),
        ("start_on", (&r.start_on).into()),
        ("target_on", (&r.target_on).into()),
        ("owner", (&r.owner).into()),
        ("agent", (&r.agent).into()),
        ("creator", r.creator.clone().into()),
        ("parent", (&r.parent).into()),
        ("project", (&r.project).into()),
        ("path", r.path.clone().into()),
        ("depth", r.depth.into()),
        ("cycle", (&r.cycle).into()),
        ("milestone", (&r.milestone).into()),
        ("members", (&r.members).into()),
        ("rank", r.rank.clone().into()),
        ("ext_key", (&r.ext_key).into()),
        ("last_agent", (&r.last_agent).into()),
        ("health", r.health.map(|h| h.as_str()).into()),
        ("health_at", r.health_at.into()),
        ("r_issues", (r.r_issues as i64).into()),
        ("r_completed", (r.r_completed as i64).into()),
        ("r_started", (r.r_started as i64).into()),
        ("r_canceled", (r.r_canceled as i64).into()),
        ("p_total", r.p_total.into()),
        ("p_completed", r.p_completed.into()),
        ("p_started", r.p_started.into()),
        ("p_canceled", r.p_canceled.into()),
        ("created_at", r.created_at.into()),
        ("updated_at", r.updated_at.into()),
        ("started_at", r.started_at.into()),
        ("completed_at", r.completed_at.into()),
        ("canceled_at", r.canceled_at.into()),
        ("archived_at", r.archived_at.into()),
        ("version", r.version.into()),
        (
            "review_contributors",
            review::contributor_text(&r.review_contributors).into(),
        ),
        ("child_epoch", r.child_epoch.into()),
    ]
}

/// A column value as JSON, numbers as JS prints them.
fn jv(v: &SqlValue) -> Value {
    match v {
        SqlValue::Real(f) => js_number(*f),
        v => v.to_json(),
    }
}

fn to_json<T: serde::Serialize>(v: &T) -> Res<Value> {
    serde_json::to_value(v).map_err(|e| sql::storage(format!("serialize: {e}")))
}

fn first_view(views: Vec<ObjItemView>) -> Res<ObjItemView> {
    views.into_iter().next().ok_or_else(|| gone("item"))
}

fn set_of(pairs: &[(&str, Value)]) -> Params {
    pairs
        .iter()
        .map(|(k, v)| ((*k).to_owned(), v.clone()))
        .collect()
}

impl Objectives {
    pub(crate) async fn principal_input(
        &self,
        ctx: &Ctx,
        v: Option<&Value>,
        field: &str,
    ) -> Res<String> {
        let t = match v {
            Some(Value::String(s)) if !js_trim(s).is_empty() => js_trim(s).to_owned(),
            _ => {
                return Err(invalid(format!(
                    "{field} is a principal: an id, an address, me or member:<name>"
                )));
            }
        };
        let id = if t == "me" {
            Some(ctx.caller.principal.clone())
        } else {
            match self.host.resolve(&t).await {
                Some(id) => Some(id),
                None if self.host.principal(&t).await.is_some() => Some(t.clone()),
                None => None,
            }
        };
        let view = match &id {
            Some(id) => self.host.principal(id).await,
            None => None,
        };
        match (id, view) {
            (Some(_), Some(view))
                if ctx.caller.kind == ObjCallerKind::Member
                    && view.kind == ObjPrincipalKind::Human =>
            {
                Ok(ctx.caller.principal.clone())
            }
            (Some(id), Some(_)) => Ok(id),
            _ => Err(err(ErrorCode::NotFound, format!("no principal {t}"))),
        }
    }

    pub(crate) async fn principal_map(
        &self,
        ids: impl IntoIterator<Item = String>,
    ) -> Res<ObjPrincipals> {
        let ids: Vec<String> = ids.into_iter().collect();
        let mut out = ObjPrincipals::new();
        for id in ids {
            if id.is_empty() || id == "system" || out.contains_key(&id) {
                continue;
            }
            let view = match self.host.principal(&id).await {
                Some(v) => v,
                None => crate::types::ObjPrincipalView {
                    id: id.clone(),
                    kind: ObjPrincipalKind::Agent,
                    address: None,
                    name: "gone".into(),
                    presence: None,
                    harness: None,
                    status: None,
                },
            };
            out.insert(id, view);
        }
        Ok(out)
    }

    pub(crate) fn scan(&self, texts: &[&str]) -> Res<()> {
        for t in texts {
            if !t.is_empty() && self.host.secret(t).is_some() {
                return Err(err(
                    ErrorCode::SecretRefused,
                    "that text holds a credential: remove it, then try again",
                ));
            }
        }
        Ok(())
    }

    pub(crate) async fn item_row(&self, id: &str) -> Res<Option<ItemRow>> {
        sql::one(
            self.sql(),
            "SELECT * FROM obj_items WHERE id = ?",
            &sql_args![id],
        )
        .await?
        .map(|r| ItemRow::from_row(&r))
        .transpose()
    }

    /// An item that must exist: it was read or written earlier in this call.
    pub(crate) async fn item_fresh(&self, id: &str) -> Res<ItemRow> {
        self.item_row(id).await?.ok_or_else(|| gone("item"))
    }

    /// An item by id, short id or address, visible to the caller.
    pub(crate) fn item<'b>(
        &'b self,
        ctx: &'b mut Ctx,
        reference: &'b Value,
        field: &'b str,
    ) -> BoxFuture<'b, Res<Found>> {
        Box::pin(self.item_now(ctx, reference, field, None))
    }

    async fn item_now(
        &self,
        ctx: &mut Ctx,
        reference: &Value,
        field: &str,
        creates: Option<&mut creates::Creates>,
    ) -> Res<Found> {
        let t = match reference {
            Value::String(s) if !js_trim(s).is_empty() => js_trim(s).to_owned(),
            _ => {
                return Err(invalid(format!(
                    "{field} is an id, a short id like SCP-142 or an address"
                )));
            }
        };
        let parts: Vec<&str> = t.split('/').collect();
        let mut row = None;
        if t.starts_with("obj_") {
            row = match creates.as_ref().and_then(|b| b.parents.get(&t)) {
                Some(parent) => Some(parent.clone()),
                None => self.item_row(&t).await?,
            };
        } else if let Some((key, number)) = short_id_parts(&t) {
            row = match creates.as_ref().and_then(|b| b.by_number(key, number)) {
                Some(parent) => Some(parent.clone()),
                None => self.by_short_id(&t).await?,
            };
        } else if parts.len() >= 3
            && self.host.is_home(parts[0])
            && let Some(space) = self.space_by_slug(parts[1]).await?
        {
            if parts.len() == 3 && short_id_parts(parts[2]).is_some() {
                row = self
                    .by_short_id(parts[2])
                    .await?
                    .filter(|r| r.space == space.row.id);
            } else {
                row = self.by_slug_path(&space.row.id, &parts[2..]).await?;
            }
        }
        let space = match &row {
            Some(r) => match creates.as_ref().and_then(|b| b.spaces.get(&r.space)) {
                Some(space) => Some(space.clone()),
                None => self.space_by_id(&r.space).await?,
            },
            None => None,
        };
        let role = match &space {
            Some(s) => self.role_of(&ctx.caller, s).await?,
            None => None,
        };
        let (Some(row), Some(space), Some(role)) = (row, space, role) else {
            return Err(err(ErrorCode::NotFound, format!("no item {t}")));
        };
        ctx.touch(&space.row.id);
        if ctx.in_tx
            && space.row.checked_on.as_deref()
                != Some(today_in(&space.row.timezone, self.host.now())?.as_str())
        {
            if let Some(batch) = creates {
                batch.flush(self).await?;
            }
            self.maintain(ctx, &space).await?;
            return Ok(Found {
                item: self.item_fresh(&row.id).await?,
                space: self.space_fresh(&space.row.id).await?,
                role,
            });
        }
        Ok(Found {
            item: row,
            space,
            role,
        })
    }

    pub(crate) async fn by_short_id(&self, text: &str) -> Res<Option<ItemRow>> {
        let Some((key, number)) = short_id_parts(text) else {
            return Ok(None);
        };
        sql::one(
            self.sql(),
            "SELECT i.* FROM obj_items i JOIN obj_spaces s ON s.id = i.space WHERE s.key = ? AND i.number = ?",
            &sql_args![key, number],
        )
        .await?
        .map(|r| ItemRow::from_row(&r))
        .transpose()
    }

    pub(crate) async fn by_slug_path(&self, space: &str, slugs: &[&str]) -> Res<Option<ItemRow>> {
        let mut parent: Option<String> = None;
        let mut row = None;
        for slug in slugs {
            let found = match &parent {
                None => {
                    sql::one(
                        self.sql(),
                        "SELECT * FROM obj_items WHERE space = ? AND kind = 'project' AND slug = ? AND parent IS NULL",
                        &sql_args![space, *slug],
                    )
                    .await?
                }
                Some(p) => {
                    sql::one(
                        self.sql(),
                        "SELECT * FROM obj_items WHERE space = ? AND kind = 'project' AND slug = ? AND parent = ?",
                        &sql_args![space, *slug, p],
                    )
                    .await?
                }
            };
            let Some(found) = found else {
                return Ok(None);
            };
            let found = ItemRow::from_row(&found)?;
            parent = Some(found.id.clone());
            row = Some(found);
        }
        Ok(row)
    }

    /// Whether the caller may edit an item's fields (section 7.3).
    pub(crate) async fn can_edit(
        &self,
        ctx: &Ctx,
        role: ObjRole,
        space: &Space,
        item: &ItemRow,
    ) -> Res<bool> {
        if ctx.caller.read_only {
            return Ok(false);
        }
        match role {
            ObjRole::Admin => return Ok(true),
            ObjRole::Guest => return Ok(false),
            ObjRole::Member => {}
        }
        if ctx.caller.kind != ObjCallerKind::Agent {
            return Ok(true);
        }
        let me = &ctx.caller.principal;
        if space.set.agents_edit == ObjAgentsEdit::All || &item.creator == me {
            return Ok(true);
        }
        let mut agents: IndexSet<String> = IndexSet::new();
        if let Some(a) = &item.agent {
            agents.insert(a.clone());
        }
        let above: Vec<&str> = item
            .path_ids()
            .into_iter()
            .filter(|id| *id != item.id)
            .collect();
        if !above.is_empty() {
            for r in self
                .sql
                .all(
                    "SELECT agent FROM obj_items WHERE id IN (SELECT value FROM json_each(?)) AND agent IS NOT NULL",
                    &sql_args![SqlValue::json_list(&above)],
                )
                .await?
            {
                agents.insert(r.str("agent")?);
            }
        }
        if agents.contains(me) {
            return Ok(true);
        }
        for a in &agents {
            if self.host.authority(me, a).await || self.host.authority(a, me).await {
                return Ok(true);
            }
        }
        Ok(false)
    }

    pub(crate) async fn must_edit(
        &self,
        ctx: &Ctx,
        role: ObjRole,
        space: &Space,
        item: &ItemRow,
    ) -> Res<()> {
        if self.can_edit(ctx, role, space, item).await? {
            return Ok(());
        }
        let short = self.short_id(space, item);
        Err(err(
            ErrorCode::ScopeRefused,
            if ctx.caller.kind == ObjCallerKind::Agent && role != ObjRole::Guest {
                format!(
                    "{short} is not yours to change: an agent edits items it or its tree works on, or that it created"
                )
            } else {
                format!("you may not change {short}")
            },
        ))
    }

    pub fn short_id(&self, space: &Space, item: &ItemRow) -> String {
        format!("{}-{}", space.row.key, item.number)
    }

    pub fn item_address(&self, space: &Space, item: &ItemRow, key: &str) -> String {
        format!(
            "{}/{}/{key}-{}",
            self.host.home(),
            space.row.slug,
            item.number
        )
    }

    pub fn item_topic(&self, space: &Space, item: Option<&ItemRow>) -> String {
        format!(
            "{}/#obj.{}{}",
            self.host.home(),
            space.row.slug,
            item.map_or(String::new(), |i| format!(".{}", i.number))
        )
    }

    pub(crate) async fn create(&self, ctx: &mut Ctx, p: &Params) -> Res<Value> {
        to_json(&self.create_item(ctx, p.clone()).await?)
    }

    pub(crate) fn create_item<'a>(
        &'a self,
        ctx: &'a mut Ctx,
        p: Params,
    ) -> BoxFuture<'a, Res<ObjItemView>> {
        Box::pin(async move { self.create_inner(ctx, &p, None).await })
    }

    pub(super) fn create_inner<'b>(
        &'b self,
        ctx: &'b mut Ctx,
        p: &'b Params,
        creates: Option<&'b mut creates::Creates>,
    ) -> BoxFuture<'b, Res<ObjItemView>> {
        Box::pin(self.create_inner_now(ctx, p, creates))
    }

    async fn create_inner_now(
        &self,
        ctx: &mut Ctx,
        p: &Params,
        mut creates: Option<&mut creates::Creates>,
    ) -> Res<ObjItemView> {
        let mut parent: Option<ItemRow> = None;
        let (space, role) = match p.get("parent").filter(|v| !v.is_null()) {
            Some(pv) => {
                let mut found =
                    Box::pin(self.item_now(ctx, pv, "parent", creates.as_deref_mut())).await?;
                if let Some(batch) = &mut creates {
                    batch
                        .parents
                        .entry(found.item.id.clone())
                        .or_insert_with(|| found.item.clone());
                    if p.contains_key("space") {
                        batch
                            .spaces
                            .entry(found.space.row.id.clone())
                            .or_insert_with(|| found.space.clone());
                    }
                }
                if let Some(sv) = p.get("space") {
                    let (space, _) =
                        Box::pin(self.space_now(ctx, sv, creates.as_deref_mut())).await?;
                    if space.row.id != found.space.row.id {
                        return Err(invalid("a parent is in the same space"));
                    }
                    found.space = space;
                }
                parent = Some(found.item);
                (found.space, found.role)
            }
            None => {
                Box::pin(self.space_now(
                    ctx,
                    p.get("space").unwrap_or(&Value::Null),
                    creates.as_deref_mut(),
                ))
                .await?
            }
        };
        if space.row.archived_at.is_some() {
            return Err(invalid(format!(
                "{} is archived",
                self.space_address(&space)
            )));
        }
        if let (Some(parent), Some(batch)) = (&parent, creates.as_deref_mut())
            && (space.review.required() || !batch.parents.contains_key(&parent.id))
        {
            batch.flush(self).await?;
            return self.create_inner(ctx, p, None).await;
        }
        let mut fields: Params = p.clone();
        let mut children: Vec<Value> = Vec::new();
        if let Some(tv) = p.get("template") {
            let tpl = self.record_row(ctx, ObjRecordType::Template, tv).await?;
            if tpl.space.as_deref() != Some(space.row.id.as_str()) {
                return Err(invalid("the template is of another space"));
            }
            let data = json_stored(
                Some(&tpl.data),
                json!({ "kind": "issue", "fields": {}, "children": [] }),
            )?;
            let mut f = match data.get("fields") {
                Some(Value::Object(m)) => m.clone(),
                _ => Map::new(),
            };
            match data.get("kind") {
                Some(k) => {
                    f.insert("kind".into(), k.clone());
                }
                None => {
                    f.shift_remove("kind");
                }
            }
            f.extend(p.iter().map(|(k, v)| (k.clone(), v.clone())));
            fields = f;
            if let Some(Value::Array(c)) = data.get("children") {
                children.extend(c.iter().cloned());
            }
        }
        let kind = match fields.get("kind").and_then(Value::as_str) {
            Some("initiative") => ObjKind::Initiative,
            Some("project") => ObjKind::Project,
            Some("issue") => ObjKind::Issue,
            _ => return Err(invalid("kind is initiative, project or issue")),
        };
        if ctx.caller.read_only || (role == ObjRole::Guest && kind != ObjKind::Issue) {
            return Err(err(ErrorCode::ScopeRefused, "a guest only files issues"));
        }
        if ctx.caller.kind == ObjCallerKind::Agent && kind != ObjKind::Issue {
            let works_on = match &parent {
                _ if kind == ObjKind::Initiative => space.set.agents_edit == ObjAgentsEdit::All,
                Some(par) => self.can_edit(ctx, role, &space, par).await?,
                None => false,
            };
            if !works_on {
                return Err(err(
                    ErrorCode::ScopeRefused,
                    "an agent creates a project only under a project it works on",
                ));
            }
        }
        if role == ObjRole::Guest {
            let extra: Vec<&str> = fields
                .keys()
                .map(String::as_str)
                .filter(|k| !GUEST_FIELDS.contains(k))
                .collect();
            if !extra.is_empty() {
                return Err(err(
                    ErrorCode::ScopeRefused,
                    format!(
                        "a guest files an issue to triage, without {}",
                        extra.join(", ")
                    ),
                ));
            }
        }
        let count = space.row.next_number - 1;
        let max = self.limits.obj_items_max as i64;
        if count >= max {
            return Err(err(
                ErrorCode::TooLarge,
                format!("objItemsMax: {max} items, and this would be {}", count + 1),
            ));
        }
        let now = self.host.now();
        let id = new_id("obj", now);
        let title = str_param(fields.get("title"), "title", TITLE_CHARS, false)?;
        let body = match fields.get("body") {
            None => String::new(),
            v => text_param(v, "body")?,
        };
        self.scan(&[&title, &body])?;
        let mut base = ItemRow {
            id: id.clone(),
            space: space.row.id.clone(),
            number: space.row.next_number,
            kind,
            slug: None,
            title: title.clone(),
            body,
            state: None,
            status: None,
            state_cat: ObjCategory::Backlog,
            priority: 0,
            prio_rank: 5,
            estimate: None,
            due: None,
            start_on: None,
            target_on: None,
            owner: None,
            agent: None,
            creator: ctx.caller.principal.clone(),
            parent: None,
            project: None,
            path: format!("/{id}/"),
            depth: 0,
            cycle: None,
            milestone: None,
            members: (kind == ObjKind::Project).then(|| "[]".to_owned()),
            rank: String::new(),
            ext_key: None,
            last_agent: None,
            health: None,
            health_at: None,
            r_issues: 0.0,
            r_completed: 0.0,
            r_started: 0.0,
            r_canceled: 0.0,
            p_total: 0.0,
            p_completed: 0.0,
            p_started: 0.0,
            p_canceled: 0.0,
            created_at: now,
            updated_at: now,
            started_at: None,
            completed_at: None,
            canceled_at: None,
            archived_at: None,
            version: 1,
            review_contributors: IndexSet::new(),
            child_epoch: 0,
        };
        if kind == ObjKind::Issue {
            let st = if role == ObjRole::Guest {
                space.set.triage_state.clone()
            } else {
                space.set.default_state.clone()
            };
            base.state_cat = self.state_of(&space, &Value::from(st.as_str()))?.category;
            base.state = Some(st);
        } else {
            base.status = Some(ObjStatus::Planned);
            base.state_cat = status_cat(ObjStatus::Planned);
        }
        if let Some(par) = &parent {
            check_parent(kind, par)?;
            base.parent = Some(par.id.clone());
            base.path = format!("{}{id}/", par.path);
            base.depth = par.depth + 1;
            let depth_max = self.limits.obj_depth_max as i64;
            if base.depth >= depth_max {
                return Err(invalid(format!(
                    "objDepthMax: items nest at most {depth_max} deep"
                )));
            }
            base.project = if par.kind == ObjKind::Project {
                Some(par.id.clone())
            } else {
                par.project.clone()
            };
            base.owner = par.owner.clone();
        }
        if base.owner.is_none() && ctx.caller.kind != ObjCallerKind::Agent {
            base.owner = Some(ctx.caller.principal.clone());
        }
        let last = match creates
            .as_ref()
            .and_then(|b| b.ranks.get(&(space.row.id.clone(), base.parent.clone())))
        {
            Some(rank) => Some(rank.clone()),
            None => {
                self.last_rank(&space.row.id, base.parent.as_deref())
                    .await?
            }
        };
        base.rank = rank_after(last.as_deref());
        if kind == ObjKind::Project {
            let from = match fields.get("slug") {
                Some(v) if !v.is_null() => v.clone(),
                _ => Value::from(title.as_str()),
            };
            base.slug = Some(
                self.free_slug(
                    &space.row.id,
                    base.parent.as_deref(),
                    &from,
                    fields.contains_key("slug"),
                    None,
                )
                .await?,
            );
        }
        let mut settable = fields.clone();
        for k in [
            "slug",
            "kind",
            "space",
            "parent",
            "title",
            "body",
            "template",
            "subscribe",
            "created_at",
        ] {
            settable.shift_remove(k);
        }
        let (settable, external) = super::external::item_external(settable)?;
        if let Some(created_at) = fields.get("created_at") {
            if role != ObjRole::Admin || settable.get("ext_key").is_none_or(Value::is_null) {
                return Err(err(
                    if role == ObjRole::Admin {
                        ErrorCode::InvalidParams
                    } else {
                        ErrorCode::ScopeRefused
                    },
                    "only a space admin sets created_at, and only with an ext_key",
                ));
            }
            match created_at.as_str().and_then(timestamp_ms) {
                Some(at) if at <= now => base.created_at = at,
                _ => {
                    return Err(invalid(
                        "created_at is an RFC 3339 timestamp with an offset, no later than now",
                    ));
                }
            }
        }
        let (mut after, side) = self
            .apply_fields(
                ctx,
                &space,
                role,
                &base,
                &settable,
                true,
                creates.as_deref_mut(),
            )
            .await?;
        let ext = match &external {
            Some(input) => Some(
                Box::pin(self.plan_external(
                    &space,
                    "item",
                    &after.id,
                    input,
                    after.ext_key.is_some() as usize,
                ))
                .await?,
            ),
            None => None,
        };
        review::check_lifecycle(&space.review, &after)?;
        if space.review.required() && after.state_cat == ObjCategory::Completed {
            return Err(review::write::required());
        }
        after.review_contributors = self
            .add_contributors(&after, ContributionChange::Create)
            .await?;
        if space.review.required()
            && let Some(id) = &after.parent
        {
            Box::pin(self.child_added(ctx, &space, id)).await?;
        }
        let mut subs: IndexSet<String> = [after.owner.clone(), after.agent.clone()]
            .into_iter()
            .flatten()
            .collect();
        if p.get("subscribe") != Some(&Value::Bool(false)) {
            subs.insert(ctx.caller.principal.clone());
        }
        let fast_view = after.kind == ObjKind::Issue && children.is_empty() && ext.is_none();
        if creates.is_some()
            && (!fast_view || after.cycle.is_some() || !side.initiatives.is_empty())
        {
            debug_assert!(
                !creates::Creates::accepts("obj_create", p),
                "Creates::accepts admitted an unsupported deferred create"
            );
            return Err(sql::storage("unsupported deferred create"));
        }
        let labels: Vec<_> = side.labels.iter().cloned().collect();
        let mut row = creates::Created::prepare(
            self,
            ctx,
            &space,
            after.clone(),
            side,
            ext,
            &subs,
            creates.as_deref_mut(),
        )
        .await?;
        Box::pin(self.event_now(
            ctx,
            &space,
            Some(&after),
            ObjEventType::Created,
            None,
            None,
            &format!("created {} {title}", kind.as_str()),
            None,
            &[],
            Some(&mut row),
            None,
        ))
        .await?;
        if let Some(agent) = after.agent.clone().filter(|a| *a != ctx.caller.principal) {
            let mut changes = Map::new();
            changes.insert(
                "agent".into(),
                change(Value::Null, Value::from(agent.as_str())),
            );
            let summary = format!("assigned to {}", self.name_of(&agent).await);
            Box::pin(self.event_now(
                ctx,
                &space,
                Some(&after),
                ObjEventType::Assigned,
                Some(changes),
                None,
                &summary,
                None,
                &[],
                Some(&mut row),
                None,
            ))
            .await?;
        }
        let changes = if let Some(batch) = creates {
            batch.push(&space, row);
            None
        } else {
            creates::write(self, std::slice::from_ref(&row)).await?;
            row.external.and_then(|plan| plan.changes)
        };
        if fast_view {
            let mut view = self.base_view(&space, &after, true, self.host.now())?;
            view.labels = labels;
            view.labels.sort_unstable();
            view.subscribers = subs.len() as u64;
            view.subscribed = subs.contains(&ctx.caller.principal);
            return Ok(view);
        }
        if let Some(changes) = changes {
            let fresh = self.space_fresh(&space.row.id).await?;
            Box::pin(self.external_event(ctx, &fresh, Some(&after), changes, None, None)).await?;
        }
        for child in children {
            let mut c = match child {
                Value::Object(m) => m,
                _ => Map::new(),
            };
            c.insert("parent".into(), Value::from(after.id.as_str()));
            c.shift_remove("space");
            self.create_item(ctx, c).await?;
        }
        let caller = ctx.caller.clone();
        first_view(
            self.views(&[self.item_fresh(&id).await?], &caller, true)
                .await?,
        )
    }

    async fn last_rank(&self, space: &str, parent: Option<&str>) -> Res<Option<String>> {
        let last = match parent {
            Some(par) => {
                sql::one(
                    self.sql(),
                    "SELECT rank FROM obj_items WHERE space = ? AND parent = ? ORDER BY rank DESC LIMIT 1",
                    &sql_args![space, par],
                )
                .await?
            }
            None => {
                sql::one(
                    self.sql(),
                    "SELECT rank FROM obj_items WHERE space = ? AND parent IS NULL ORDER BY rank DESC LIMIT 1",
                    &sql_args![space],
                )
                .await?
            }
        };
        last.map(|r| r.str("rank")).transpose()
    }

    pub(crate) async fn free_slug(
        &self,
        space: &str,
        parent: Option<&str>,
        from: &Value,
        explicit: bool,
        skip: Option<&str>,
    ) -> Res<String> {
        let text = js_string(from);
        let mut raw = String::new();
        let mut run = false;
        for c in text.to_lowercase().nfkd() {
            if c.is_ascii_lowercase() || c.is_ascii_digit() {
                raw.push(c);
                run = false;
            } else if !run {
                raw.push('-');
                run = true;
            }
        }
        let mut raw = raw.trim_matches('-').to_owned();
        raw.truncate(48);
        let raw = raw.trim_end_matches('-');
        if explicit && !project_slug_ok(&text) {
            return Err(invalid(
                "a project slug is lowercase letters, digits and '-', at most 48",
            ));
        }
        let base = if explicit {
            text
        } else if project_slug_ok(raw) {
            raw.to_owned()
        } else {
            "project".to_owned()
        };
        if !self.slug_taken(space, parent, &base, skip).await? {
            return Ok(base);
        }
        if explicit {
            return Err(invalid(format!("slug {base} is taken among its siblings")));
        }
        let stem = &base[..base.len().min(44)];
        for i in 2..1000 {
            let s = format!("{stem}-{i}");
            if !self.slug_taken(space, parent, &s, skip).await? {
                return Ok(s);
            }
        }
        Err(invalid("no free slug: pass one"))
    }

    async fn slug_taken(
        &self,
        space: &str,
        parent: Option<&str>,
        slug: &str,
        skip: Option<&str>,
    ) -> Res<bool> {
        Ok(match parent {
            Some(p) => sql::one(
                self.sql(),
                "SELECT 1 FROM obj_items WHERE space = ? AND kind = 'project' AND slug = ? AND parent = ? AND id IS NOT ?",
                &sql_args![space, slug, p, skip],
            )
            .await?,
            None => sql::one(
                self.sql(),
                "SELECT 1 FROM obj_items WHERE space = ? AND kind = 'project' AND slug = ? AND parent IS NULL AND id IS NOT ?",
                &sql_args![space, slug, skip],
            )
            .await?,
        }
        .is_some())
    }

    pub(crate) fn state_of(&self, space: &Space, id: &Value) -> Res<ObjState> {
        space
            .st
            .iter()
            .find(|x| id.as_str() == Some(x.id.as_str()))
            .cloned()
            .ok_or_else(|| {
                invalid(format!(
                    "{} is no state of {}",
                    js_string(id),
                    self.space_address(space)
                ))
            })
    }

    /// Validates `set` and returns the resulting item and side-table ids. A new item can inherit its owner.
    #[allow(clippy::too_many_arguments)]
    fn apply_fields<'b>(
        &'b self,
        ctx: &'b mut Ctx,
        space: &'b Space,
        role: ObjRole,
        row: &'b ItemRow,
        set: &'b Params,
        creating: bool,
        creates: Option<&'b mut creates::Creates>,
    ) -> BoxFuture<'b, Res<(ItemRow, Side)>> {
        Box::pin(self.apply_fields_now(ctx, space, role, row, set, creating, creates))
    }

    #[allow(clippy::too_many_arguments)]
    async fn apply_fields_now(
        &self,
        ctx: &mut Ctx,
        space: &Space,
        role: ObjRole,
        row: &ItemRow,
        set: &Params,
        creating: bool,
        mut creates: Option<&mut creates::Creates>,
    ) -> Res<(ItemRow, Side)> {
        let mut side = Side::default();
        let mut out = row.clone();
        let kind = row.kind;
        let only = |k: &str, kinds: &[ObjKind]| -> Res<()> {
            if kinds.contains(&kind) {
                Ok(())
            } else {
                Err(invalid(format!(
                    "{k} is not a field of a {}",
                    kind.as_str()
                )))
            }
        };
        for (k, v) in set {
            match k.as_str() {
                "title" => out.title = str_param(Some(v), "title", TITLE_CHARS, false)?,
                "body" => out.body = text_param(Some(v), "body")?,
                "state" => {
                    only(k, &[ObjKind::Issue])?;
                    let st = self.state_of(space, v)?;
                    out.state = Some(st.id.clone());
                    out.state_cat = st.category;
                }
                "status" => {
                    only(k, &[ObjKind::Project, ObjKind::Initiative])?;
                    let status = v
                        .as_str()
                        .and_then(|s| s.parse::<ObjStatus>().ok())
                        .ok_or_else(|| {
                            invalid(format!(
                                "status is {}",
                                STATUSES
                                    .iter()
                                    .map(|s| s.as_str())
                                    .collect::<Vec<_>>()
                                    .join(", ")
                            ))
                        })?;
                    out.status = Some(status);
                    out.state_cat = status_cat(status);
                }
                "priority" => {
                    out.priority = priority_of(v)?;
                    out.prio_rank = prio_rank(out.priority);
                }
                "estimate" => {
                    only(k, &[ObjKind::Issue])?;
                    out.estimate = match v {
                        Value::Null => None,
                        _ => Some(js_num(v).filter(|n| (0.0..=1e6).contains(n)).ok_or_else(
                            || invalid("estimate is a number 0 to 1000000, or null"),
                        )?),
                    };
                }
                "due" => {
                    only(k, &[ObjKind::Issue])?;
                    out.due = day_field(v, k)?;
                }
                "start_on" | "target_on" => {
                    only(k, &[ObjKind::Project, ObjKind::Initiative])?;
                    let day = day_field(v, k)?;
                    if k == "start_on" {
                        out.start_on = day;
                    } else {
                        out.target_on = day;
                    }
                }
                "owner" => {
                    if ctx.caller.kind == ObjCallerKind::Agent && !same(v, &row.owner) {
                        return Err(err(
                            ErrorCode::ScopeRefused,
                            "an agent never sets an owner: owners are humans",
                        ));
                    }
                    if v.is_null() {
                        out.owner = None;
                    } else {
                        let id = self.principal_input(ctx, Some(v), "owner").await?;
                        let info = self
                            .host
                            .principal(&id)
                            .await
                            .ok_or_else(|| gone("principal"))?;
                        if !matches!(
                            info.kind,
                            ObjPrincipalKind::Human | ObjPrincipalKind::Member
                        ) {
                            return Err(invalid("an owner is a human, never an agent"));
                        }
                        if self.principal_role(&id, space).await?.is_none() {
                            return Err(invalid(format!(
                                "{} is not a member of {}",
                                info.name,
                                self.space_address(space)
                            )));
                        }
                        out.owner = Some(id);
                    }
                }
                "agent" => {
                    if v.is_null() {
                        out.agent = None;
                    } else {
                        let id = self.principal_input(ctx, Some(v), "agent").await?;
                        let info = self
                            .host
                            .principal(&id)
                            .await
                            .ok_or_else(|| gone("principal"))?;
                        if info.kind != ObjPrincipalKind::Agent {
                            return Err(invalid("the agent field names an agent endpoint"));
                        }
                        if self.principal_role(&id, space).await?.is_none() {
                            return Err(invalid(format!(
                                "{} is not a member of {}",
                                info.name,
                                self.space_address(space)
                            )));
                        }
                        out.agent = Some(id);
                    }
                    if ctx.caller.kind == ObjCallerKind::Agent
                        && out.agent != row.agent
                        && let Some(agent) = &out.agent
                        && *agent != ctx.caller.principal
                        && !self.host.authority(&ctx.caller.principal, agent).await
                    {
                        return Err(err(
                            ErrorCode::ScopeRefused,
                            "an agent sets itself or an agent it has authority over as the agent",
                        ));
                    }
                }
                "parent" => {
                    only(k, &[ObjKind::Project, ObjKind::Issue])?;
                    if !creating {
                        out.parent = if v.is_null() {
                            None
                        } else {
                            Some(self.item(ctx, v, "parent").await?.item.id)
                        };
                    }
                }
                "cycle" => {
                    only(k, &[ObjKind::Issue])?;
                    if v.is_null() {
                        out.cycle = None;
                    } else {
                        let c = self.record_row(ctx, ObjRecordType::Cycle, v).await?;
                        if c.space.as_deref() != Some(space.row.id.as_str()) {
                            return Err(invalid("the cycle is of another space"));
                        }
                        out.cycle = Some(c.id);
                    }
                }
                "milestone" => {
                    only(k, &[ObjKind::Issue])?;
                    out.milestone = if v.is_null() {
                        None
                    } else {
                        Some(self.record_row(ctx, ObjRecordType::Milestone, v).await?.id)
                    };
                }
                "members" => {
                    only(k, &[ObjKind::Project])?;
                    let list = match v {
                        Value::Array(a) if a.len() <= 256 => a,
                        _ => {
                            return Err(invalid("members is a list of at most 256 principals"));
                        }
                    };
                    let mut ids: IndexSet<String> = IndexSet::new();
                    for m in list {
                        ids.insert(self.principal_input(ctx, Some(m), "members").await?);
                    }
                    out.members = Some(json!(ids.into_iter().collect::<Vec<_>>()).to_string());
                }
                "labels" => {
                    let list = match v {
                        Value::Array(a) if a.len() <= 32 => a,
                        _ => return Err(invalid("labels is a list of at most 32 labels")),
                    };
                    if let Some(first) = list.first() {
                        if !first.is_string() {
                            return Err(invalid("a label is an id or a name"));
                        }
                        let local;
                        let active = if let Some(batch) = &mut creates {
                            if !batch.labels.contains_key(&space.row.id) {
                                let rows = self.active_labels(space).await?;
                                batch.labels.insert(space.row.id.clone(), rows);
                            }
                            &batch.labels[&space.row.id]
                        } else {
                            local = self.active_labels(space).await?;
                            &local
                        };
                        for label in list {
                            side.labels.insert(active.resolve(self, space, label)?);
                        }
                    }
                }
                "initiatives" => {
                    only(k, &[ObjKind::Project])?;
                    let list = match v {
                        Value::Array(a) if a.len() <= 64 => a,
                        _ => {
                            return Err(invalid("initiatives is a list of at most 64 initiatives"));
                        }
                    };
                    for i in list {
                        let initiative = self.item(ctx, i, "initiatives").await?.item;
                        if initiative.kind != ObjKind::Initiative {
                            return Err(invalid(format!("{} is not an initiative", js_string(i))));
                        }
                        side.initiatives.insert(initiative.id);
                    }
                }
                "rank" => {
                    if !creating {
                        out.rank = self.rank_for(ctx, &out, v).await?;
                    }
                }
                "slug" => {
                    only(k, &[ObjKind::Project])?;
                    let parent = match set.get("parent") {
                        Some(Value::Null) if !creating => None,
                        Some(p) if !creating => Some(self.item(ctx, p, "parent").await?.item.id),
                        _ => out.parent.clone(),
                    };
                    out.slug = Some(
                        self.free_slug(&space.row.id, parent.as_deref(), v, true, Some(&row.id))
                            .await?,
                    );
                }
                "ext_key" => {
                    let key = match v {
                        Value::Null => None,
                        Value::String(s) if ext_key_ok(s) => Some(s.clone()),
                        _ => {
                            return Err(invalid(
                                "ext_key is up to 128 of letters, digits and ._:/#-, or null",
                            ));
                        }
                    };
                    if let Some(key) = &key
                        && Some(key) != row.ext_key.as_ref()
                        && let Some(taken) = sql::one(
                            self.sql(),
                            "SELECT number FROM obj_items WHERE space = ? AND ext_key = ? AND id != ?",
                            &sql_args![&space.row.id, key, &row.id],
                        )
                        .await?
                    {
                        return Err(invalid(format!(
                            "ext_key {key} is taken by {}-{}",
                            space.row.key,
                            taken.int("number")?
                        )));
                    }
                    if role == ObjRole::Guest {
                        return Err(err(ErrorCode::ScopeRefused, "a guest sets no ext_key"));
                    }
                    out.ext_key = key;
                }
                "archived" => {
                    let Value::Bool(b) = v else {
                        return Err(invalid("archived is a boolean"));
                    };
                    out.archived_at = if *b {
                        Some(row.archived_at.unwrap_or_else(|| self.host.now()))
                    } else {
                        None
                    };
                }
                _ => return Err(invalid(format!("cannot set {k}"))),
            }
        }
        if let Some(ms_id) = out.milestone.clone() {
            let project = if out.parent == row.parent {
                out.project.clone()
            } else {
                match &out.parent {
                    Some(pid) => self.item_row(pid).await?.and_then(|above| {
                        if above.kind == ObjKind::Project {
                            Some(above.id)
                        } else {
                            above.project
                        }
                    }),
                    None => None,
                }
            };
            let ms = self
                .sql
                .all(
                    "SELECT * FROM obj_records WHERE id = ? AND type = 'milestone'",
                    &sql_args![&ms_id],
                )
                .await?
                .first()
                .map(RecordRow::from_row)
                .transpose()?;
            if ms.is_none_or(|ms| ms.item != project) {
                if set.contains_key("milestone") {
                    return Err(invalid(
                        "the milestone belongs to another project than the issue's",
                    ));
                }
                out.milestone = None;
            }
        }
        let now = self.host.now();
        if out.state_cat != row.state_cat || creating {
            let was = if creating { None } else { Some(row.state_cat) };
            let is = out.state_cat;
            if is == ObjCategory::Started && was != Some(ObjCategory::Started) {
                out.started_at = Some(out.started_at.unwrap_or(now));
            }
            if !matches!(
                is,
                ObjCategory::Started | ObjCategory::Completed | ObjCategory::Canceled
            ) {
                out.started_at = None;
            }
            out.completed_at = if is == ObjCategory::Completed {
                if was == Some(ObjCategory::Completed) {
                    row.completed_at
                } else {
                    Some(now)
                }
            } else {
                None
            };
            out.canceled_at = if is == ObjCategory::Canceled {
                if was == Some(ObjCategory::Canceled) {
                    row.canceled_at
                } else {
                    Some(now)
                }
            } else {
                None
            };
        }
        self.scan(&[&out.title, &out.body])?;
        Ok((out, side))
    }

    fn rank_for<'b>(
        &'b self,
        ctx: &'b mut Ctx,
        row: &'b ItemRow,
        v: &'b Value,
    ) -> BoxFuture<'b, Res<String>> {
        Box::pin(self.rank_for_now(ctx, row, v))
    }

    async fn rank_for_now(&self, ctx: &mut Ctx, row: &ItemRow, v: &Value) -> Res<String> {
        let Value::Object(v) = v else {
            return Err(invalid("rank is {before?: item, after?: item}"));
        };
        let before = self.neighbour(ctx, v.get("before")).await?;
        let after = self.neighbour(ctx, v.get("after")).await?;
        let lo = match (&after, &before) {
            (Some(a), _) => Some(a.rank.clone()),
            (None, Some(b)) => sql::one(
                self.sql(),
                "SELECT rank FROM obj_items WHERE space = ? AND rank < ? AND id != ? ORDER BY rank DESC LIMIT 1",
                &sql_args![&row.space, &b.rank, &row.id],
            )
            .await?
            .map(|r| r.str("rank"))
            .transpose()?,
            (None, None) => return Err(invalid("rank names before or after")),
        };
        let hi = match (&before, &after) {
            (Some(b), _) => Some(b.rank.clone()),
            (None, Some(a)) => sql::one(
                self.sql(),
                "SELECT rank FROM obj_items WHERE space = ? AND rank > ? AND id != ? ORDER BY rank LIMIT 1",
                &sql_args![&row.space, &a.rank, &row.id],
            )
            .await?
            .map(|r| r.str("rank"))
            .transpose()?,
            (None, None) => None,
        };
        let hi = if hi == lo { None } else { hi };
        rank_between(lo.as_deref(), hi.as_deref())
    }

    async fn neighbour(&self, ctx: &mut Ctx, r: Option<&Value>) -> Res<Option<ItemRow>> {
        match r {
            None | Some(Value::Null) => Ok(None),
            Some(r) => Ok(Some(self.item(ctx, r, "rank").await?.item)),
        }
    }

    async fn active_labels(&self, space: &Space) -> Res<Labels> {
        let rows = self
            .sql
            .all(
                "SELECT * FROM obj_records WHERE space = ? AND type = 'label' AND archived_at IS NULL ORDER BY position, id",
                &sql_args![&space.row.id],
            )
            .await?;
        let mut labels = Labels::default();
        for row in &rows {
            let r = RecordRow::from_row(row)?;
            let name = r
                .data()?
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_lowercase();
            labels.ids.insert(r.id.clone());
            labels.names.entry(name).or_insert(r.id);
        }
        Ok(labels)
    }

    pub(crate) async fn label_id(&self, space: &Space, v: &Value) -> Res<String> {
        if !v.is_string() {
            return Err(invalid("a label is an id or a name"));
        }
        self.active_labels(space).await?.resolve(self, space, v)
    }

    pub(super) async fn insert_initiatives(
        &self,
        project: &str,
        ids: &IndexSet<String>,
    ) -> Res<()> {
        if !ids.is_empty() {
            let ids: Vec<_> = ids.iter().collect();
            self.sql
                .all(
                    "INSERT OR IGNORE INTO obj_initiative_projects (initiative, project) SELECT value, ? FROM json_each(?)",
                    &sql_args![project, SqlValue::json_list(&ids)],
                )
                .await?;
        }
        Ok(())
    }

    async fn write_side(&self, ctx: &Ctx, row: &ItemRow, set: &Params, mut side: Side) -> Res<()> {
        if set.contains_key("labels") {
            self.sql
                .all(
                    "DELETE FROM obj_item_labels WHERE item = ?",
                    &sql_args![&row.id],
                )
                .await?;
            if !side.labels.is_empty() {
                let labels: Vec<_> = side.labels.iter().collect();
                self.sql
                    .all(
                        "INSERT INTO obj_item_labels (item, label, space) SELECT ?, value, ? FROM json_each(?)",
                        &sql_args![&row.id, &row.space, SqlValue::json_list(&labels)],
                    )
                    .await?;
            }
        }
        if set.contains_key("initiatives") {
            for i in self.initiatives_of(&row.id).await? {
                if !self.readable(&ctx.caller, &i).await? {
                    side.initiatives.insert(i);
                }
            }
            if side.initiatives.len() > 64 {
                return Err(invalid("initiatives is a list of at most 64 initiatives"));
            }
            self.sql
                .all(
                    "DELETE FROM obj_initiative_projects WHERE project = ?",
                    &sql_args![&row.id],
                )
                .await?;
            self.insert_initiatives(&row.id, &side.initiatives).await?;
        }
        Ok(())
    }

    pub(super) async fn insert_items(&self, items: &[&ItemRow]) -> Res<()> {
        let mut names = Vec::new();
        let mut args = Vec::new();
        for row in items {
            let values = item_values(row);
            if names.is_empty() {
                names.extend(values.iter().map(|(c, _)| *c));
            }
            args.extend(values.into_iter().map(|(_, v)| v));
        }
        sql::insert_rows(self.sql(), "obj_items", &names, &args, false).await
    }

    /// Pack small indexes together and bind large term lists as a single parameter.
    pub(super) async fn insert_terms(&self, items: &[&ItemRow]) -> Res<()> {
        let mut args = Vec::new();
        for row in items {
            let title: IndexSet<String> = terms_of(&row.title).into_iter().collect();
            let body: Vec<String> = terms_of(&row.body)
                .into_iter()
                .filter(|t| !title.contains(t))
                .collect();
            for (terms, flag) in [(title.into_iter().collect::<Vec<_>>(), 1i64), (body, 0)] {
                if terms.is_empty() {
                    continue;
                }
                if items.len() == 1 || terms.len() > 200 {
                    self.sql
                        .all(
                            "INSERT INTO obj_terms (space, term, item, title) SELECT ?, value, ?, ? FROM json_each(?)",
                            &sql_args![&row.space, &row.id, flag, SqlValue::json_list(&terms)],
                        )
                        .await?;
                } else {
                    for term in terms {
                        args.extend(sql_args![&row.space, term, &row.id, flag]);
                    }
                }
            }
        }
        sql::insert_rows(
            self.sql(),
            "obj_terms",
            &["space", "term", "item", "title"],
            &args,
            false,
        )
        .await
    }

    pub(crate) async fn bump_ancestors(&self, path: &str, me: &str, delta: Counters) -> Res<()> {
        self.bump_with_parent(path, me, delta, None).await
    }

    pub(super) async fn bump_with_parent(
        &self,
        path: &str,
        me: &str,
        delta: Counters,
        added_to: Option<&str>,
    ) -> Res<()> {
        if delta == ZERO {
            if let Some(parent) = added_to {
                self.sql
                    .all(
                        "UPDATE obj_items SET child_epoch = child_epoch + 1 WHERE id = ?",
                        &sql_args![parent],
                    )
                    .await?;
            }
            return Ok(());
        }
        let above: Vec<&str> = path
            .split('/')
            .filter(|s| !s.is_empty() && *s != me)
            .collect();
        if above.is_empty() {
            return Ok(());
        }
        let count = |x: f64| SqlValue::Int(x as i64);
        self.sql
            .all(
                "UPDATE obj_items SET r_issues = r_issues + ?, r_completed = r_completed + ?, r_started = r_started + ?, r_canceled = r_canceled + ?,
       p_total = p_total + ?, p_completed = p_completed + ?, p_started = p_started + ?, p_canceled = p_canceled + ?,
       child_epoch = child_epoch + CASE WHEN id = ? THEN 1 ELSE 0 END
       WHERE id IN (SELECT value FROM json_each(?))",
                &[
                    count(delta[0]),
                    count(delta[1]),
                    count(delta[2]),
                    count(delta[3]),
                    SqlValue::Real(delta[4]),
                    SqlValue::Real(delta[5]),
                    SqlValue::Real(delta[6]),
                    SqlValue::Real(delta[7]),
                    SqlValue::from(added_to.unwrap_or("")),
                    SqlValue::json_list(&above),
                ],
            )
            .await?;
        Ok(())
    }

    pub(crate) async fn sub(&self, target: &str, principal: &str, space: &str) -> Res<()> {
        self.sql
            .all(
                "INSERT OR IGNORE INTO obj_subs (target, principal, space, at) VALUES (?, ?, ?, ?)",
                &sql_args![target, principal, space, self.host.now()],
            )
            .await?;
        Ok(())
    }

    pub(crate) fn update<'b>(
        &'b self,
        ctx: &'b mut Ctx,
        p: &'b Params,
    ) -> BoxFuture<'b, Res<Value>> {
        Box::pin(self.update_now(ctx, p))
    }

    async fn update_now(&self, ctx: &mut Ctx, p: &Params) -> Res<Value> {
        let Found { item, space, role } = self
            .item(ctx, p.get("item").unwrap_or(&Value::Null), "item")
            .await?;
        let Some(Value::Object(set)) = p.get("set") else {
            return Err(invalid("set is an object"));
        };
        if let Some(v) = p.get("if_version")
            && js_num(v) != Some(item.version as f64)
        {
            let mut detail = Map::new();
            detail.insert("version".into(), item.version.into());
            return Err(err(
                ErrorCode::Conflict,
                format!(
                    "{} changed: it is at version {}",
                    self.short_id(&space, &item),
                    item.version
                ),
            )
            .with_detail(detail));
        }
        self.must_edit(ctx, role, &space, &item).await?;
        self.maintain(ctx, &space).await?;
        let current = self.item_fresh(&item.id).await?;
        self.write(ctx, &space, role, &current, set.clone(), None)
            .await?;
        let caller = ctx.caller.clone();
        to_json(&first_view(
            self.views(&[self.item_fresh(&item.id).await?], &caller, true)
                .await?,
        )?)
    }

    /// Applies `set` to an item and records its events.
    pub(crate) fn write<'b>(
        &'b self,
        ctx: &'b mut Ctx,
        space: &'b Space,
        role: ObjRole,
        item: &'b ItemRow,
        set: Params,
        actor: Option<&'b str>,
    ) -> BoxFuture<'b, Res<ItemRow>> {
        Box::pin(self.write_now(ctx, space, role, item, set, actor, false))
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) async fn write_now(
        &self,
        ctx: &mut Ctx,
        space: &Space,
        role: ObjRole,
        item: &ItemRow,
        set: Params,
        actor: Option<&str>,
        skip_state_wake: bool,
    ) -> Res<ItemRow> {
        let state_only = set.len() == 1
            && set.contains_key(if item.kind == ObjKind::Issue {
                "state"
            } else {
                "status"
            });
        let (set, external) = super::external::item_external(set)?;
        let set = &set;
        let (mut after, side) = self
            .apply_fields(ctx, space, role, item, set, false, None)
            .await?;
        if after.agent != item.agent && item.agent.is_some() {
            after.last_agent = item.agent.clone();
        }
        let mut changes: IndexMap<String, Value> = IndexMap::new();
        for (k, v) in set {
            if k == "labels" || k == "initiatives" {
                let before = if k == "labels" {
                    self.labels_of(&[item.id.as_str()])
                        .await?
                        .remove(&item.id)
                        .unwrap_or_default()
                } else {
                    let mut seen = Vec::new();
                    for i in self.initiatives_of(&item.id).await? {
                        if self.readable(&ctx.caller, &i).await? {
                            seen.push(i);
                        }
                    }
                    seen
                };
                let after = if k == "initiatives" {
                    json!(side.initiatives.iter().collect::<Vec<_>>())
                } else {
                    v.clone()
                };
                changes.insert(k.clone(), change(json!(before), after));
            }
        }
        if after.parent != item.parent {
            self.move_item(ctx, space, item, &mut after, set).await?;
        }
        if after.owner != item.owner || after.agent != item.agent {
            after.review_contributors = self
                .add_contributors(&after, ContributionChange::Before(item))
                .await?;
        }
        let was = item_values(item);
        let is = item_values(&after);
        let cols: Vec<&'static str> = is
            .iter()
            .zip(&was)
            .filter(|((_, a), (_, b))| a != b)
            .map(|((c, _), _)| *c)
            .collect();
        for ((c, a), (_, b)) in is.iter().zip(&was) {
            if a == b || DERIVED.contains(c) {
                continue;
            }
            if *c == "archived_at" {
                changes.insert(
                    "archived".into(),
                    change(
                        Value::Bool(item.archived_at.is_some()),
                        Value::Bool(after.archived_at.is_some()),
                    ),
                );
            } else {
                changes.insert((*c).to_owned(), change(jv(b), jv(a)));
            }
        }
        let ext = match &external {
            Some(input) => Some(
                Box::pin(self.plan_external(
                    space,
                    "item",
                    &item.id,
                    input,
                    after.ext_key.is_some() as usize,
                ))
                .await?,
            ),
            None if after.ext_key.is_some() && item.ext_key.is_none() => {
                Some(Box::pin(self.plan_external(space, "item", &item.id, &Vec::new(), 1)).await?)
            }
            None => None,
        };
        review::check_lifecycle(&space.review, &after)?;
        review::protect_completed(
            &space.review,
            item,
            item.title != after.title || item.body != after.body,
        )?;
        if changes.is_empty() && ext.as_ref().is_none_or(|p| p.changes.is_none()) {
            return Ok(item.clone());
        }
        let now = self.host.now();
        after.updated_at = now;
        after.version = item.version + 1;
        let mut write: IndexSet<&'static str> = cols
            .iter()
            .copied()
            .filter(|c| !matches!(*c, "path" | "depth" | "project"))
            .collect();
        write.insert("updated_at");
        write.insert("version");
        let values: IndexMap<&'static str, SqlValue> = item_values(&after).into_iter().collect();
        let mut args: Vec<SqlValue> = write
            .iter()
            .map(|c| values.get(c).cloned().unwrap_or(SqlValue::Null))
            .collect();
        args.push(item.id.clone().into());
        let approved = if space.review.required()
            && item.state_cat != ObjCategory::Completed
            && after.state_cat == ObjCategory::Completed
        {
            let witness = self.review_write(ctx)?;
            let id = Box::pin(self.require_approval(&witness, item, state_only)).await?;
            Some((witness, id))
        } else {
            None
        };
        self.sql
            .all(
                &format!(
                    "UPDATE obj_items SET {} WHERE id = ?",
                    write
                        .iter()
                        .map(|c| format!("{c} = ?"))
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
                &args,
            )
            .await?;
        Box::pin(self.write_side(ctx, &after, set, side)).await?;
        if let Some(plan) = &ext {
            Box::pin(self.apply_external(plan)).await?;
        }
        if changes.contains_key("title") || changes.contains_key("body") {
            self.sql
                .all(
                    "DELETE FROM obj_terms WHERE item = ?",
                    &sql_args![&after.id],
                )
                .await?;
            self.insert_terms(&[&after]).await?;
        }
        let fresh = self.item_fresh(&item.id).await?;
        self.bump_ancestors(
            &fresh.path,
            &fresh.id,
            add(
                contribution(
                    fresh.kind,
                    fresh.archived_at,
                    fresh.state_cat,
                    fresh.estimate,
                ),
                contribution(item.kind, item.archived_at, item.state_cat, item.estimate),
                -1.0,
            ),
        )
        .await?;
        if let Some(cycle) = &fresh.cycle
            && fresh.kind == ObjKind::Issue
        {
            let today = today_in(&space.row.timezone, now)?;
            let points = if fresh.cycle != item.cycle {
                fresh.estimate.unwrap_or(1.0)
            } else {
                fresh.estimate.unwrap_or(1.0) - item.estimate.unwrap_or(1.0)
            };
            self.note_cycle_add(cycle, points, &today).await?;
        }
        for (k, who) in [("owner", &after.owner), ("agent", &after.agent)] {
            if changes.contains_key(k)
                && let Some(who) = who
            {
                self.sub(&item.id, who, &space.row.id).await?;
            }
        }
        let by = actor.unwrap_or(&ctx.caller.principal).to_owned();
        let pick = |keys: &[&str]| -> Option<Map<String, Value>> {
            let o: Map<String, Value> = keys
                .iter()
                .filter_map(|k| changes.get(*k).map(|c| ((*k).to_owned(), c.clone())))
                .collect();
            (!o.is_empty()).then_some(o)
        };
        let mut sent_back = false;
        if let Some(st) = pick(&["state", "status"]) {
            let to = if after.kind == ObjKind::Issue {
                self.state_of(space, &after.state.clone().map_or(Value::Null, Value::from))?
                    .name
                    .clone()
            } else {
                after.status.map_or("null", ObjStatus::as_str).to_owned()
            };
            self.event(
                ctx,
                &self.space_fresh(&space.row.id).await?,
                Some(&fresh),
                ObjEventType::State,
                Some(st),
                None,
                &format!("moved to {to}"),
                Some(&by),
                &[],
            )
            .await?;
            let was_human = item.state_cat == ObjCategory::Completed
                || (item.kind == ObjKind::Issue
                    && space
                        .st
                        .iter()
                        .find(|x| Some(&x.id) == item.state.as_ref())
                        .is_some_and(|x| x.needs_human));
            sent_back = was_human
                && matches!(
                    fresh.state_cat,
                    ObjCategory::Unstarted | ObjCategory::Started
                )
                && ctx.caller.kind != ObjCallerKind::Agent;
        }
        if let Some(asg) = pick(&["owner", "agent"]) {
            let mut parts = Vec::new();
            for k in ["owner", "agent"] {
                if let Some(c) = asg.get(k) {
                    let to = match c.get("to") {
                        Some(Value::String(s)) if !s.is_empty() => self.name_of(s).await,
                        _ => "cleared".to_owned(),
                    };
                    parts.push(format!("{k} {to}"));
                }
            }
            self.event(
                ctx,
                &self.space_fresh(&space.row.id).await?,
                Some(&fresh),
                ObjEventType::Assigned,
                Some(asg),
                None,
                &parts.join(", "),
                Some(&by),
                &[],
            )
            .await?;
        }
        if let Some(moved) = pick(&["parent"]) {
            let under = match &after.parent {
                Some(p) => self.short_of(p).await?,
                None => "the top".to_owned(),
            };
            self.event(
                ctx,
                &self.space_fresh(&space.row.id).await?,
                Some(&fresh),
                ObjEventType::Moved,
                Some(moved),
                None,
                &format!("moved under {under}"),
                Some(&by),
                &[],
            )
            .await?;
        }
        if let Some(archived) = pick(&["archived"]) {
            let (kind, summary) = if after.archived_at.is_some() {
                (ObjEventType::Archived, "archived")
            } else {
                (ObjEventType::Unarchived, "unarchived")
            };
            self.event(
                ctx,
                &self.space_fresh(&space.row.id).await?,
                Some(&fresh),
                kind,
                Some(archived),
                None,
                summary,
                Some(&by),
                &[],
            )
            .await?;
        }
        let rest: Vec<&str> = changes
            .keys()
            .map(String::as_str)
            .filter(|k| !["state", "status", "owner", "agent", "parent", "archived"].contains(k))
            .collect();
        if let Some(r) = pick(&rest) {
            self.event(
                ctx,
                &self.space_fresh(&space.row.id).await?,
                Some(&fresh),
                ObjEventType::Updated,
                Some(r),
                None,
                &format!("changed {}", rest.join(", ")),
                Some(&by),
                &[],
            )
            .await?;
        }
        if let Some(changes) = ext.and_then(|p| p.changes) {
            let fresh_space = self.space_fresh(&space.row.id).await?;
            Box::pin(self.external_event(
                ctx,
                &fresh_space,
                Some(&fresh),
                changes,
                None,
                Some(&by),
            ))
            .await?;
        }
        if let Some((witness, id)) = approved {
            Box::pin(self.consume_approval(&witness, ctx, &after, &id)).await?;
        } else if space.review.required() {
            let witness = self.review_write(ctx)?;
            Box::pin(self.reconcile_item(&witness, ctx, space, &fresh)).await?;
        }
        if review::child_added_by_change(item, &fresh)
            && let Some(parent) = &fresh.parent
        {
            Box::pin(self.child_added(ctx, space, parent)).await?;
        }
        if sent_back && !skip_state_wake {
            let fresh_space = self.space_fresh(&space.row.id).await?;
            Box::pin(self.implicit_wake(ctx, &fresh_space, &fresh, "sent_back")).await?;
        }
        Ok(fresh)
    }

    pub(crate) async fn short_of(&self, id: &str) -> Res<String> {
        let r = sql::one(
            self.sql(),
            "SELECT s.key, i.number FROM obj_items i JOIN obj_spaces s ON s.id = i.space WHERE i.id = ?",
            &sql_args![id],
        )
        .await?;
        Ok(match r {
            Some(r) => format!("{}-{}", r.str("key")?, r.int("number")?),
            None => id.to_owned(),
        })
    }

    pub(crate) async fn name_of(&self, principal: &str) -> String {
        match self.host.principal(principal).await {
            Some(p) => p.address.unwrap_or(p.name),
            None => principal.to_owned(),
        }
    }

    /// Reparents an item: refuses cycles and depth, rewrites its subtree's paths and moves its rollup between the ancestor
    /// chains.
    pub(crate) fn move_item<'b>(
        &'b self,
        ctx: &'b mut Ctx,
        space: &'b Space,
        item: &'b ItemRow,
        after: &'b mut ItemRow,
        set: &'b Params,
    ) -> BoxFuture<'b, Res<()>> {
        Box::pin(self.move_item_now(ctx, space, item, after, set))
    }

    async fn move_item_now(
        &self,
        ctx: &mut Ctx,
        space: &Space,
        item: &ItemRow,
        after: &mut ItemRow,
        set: &Params,
    ) -> Res<()> {
        let mut parent: Option<ItemRow> = None;
        if let Some(pid) = &after.parent {
            let par = self.item_fresh(pid).await?;
            if par.space != space.row.id {
                return Err(invalid("a parent is in the same space"));
            }
            check_parent(item.kind, &par)?;
            if par.path_ids().contains(&item.id.as_str()) {
                return Err(invalid(
                    "an item cannot move under itself or its descendants",
                ));
            }
            if ctx.caller.kind == ObjCallerKind::Agent {
                let role = self
                    .role_of(&ctx.caller, space)
                    .await?
                    .ok_or_else(|| gone("role"))?;
                if !self.can_edit(ctx, role, space, &par).await? {
                    return Err(err(
                        ErrorCode::ScopeRefused,
                        "an agent moves items only under items it works on",
                    ));
                }
            }
            parent = Some(par);
        }
        let new_path = format!(
            "{}{}/",
            parent.as_ref().map_or("/", |p| p.path.as_str()),
            item.id
        );
        let delta = parent.as_ref().map_or(0, |p| p.depth + 1) - item.depth;
        let deepest = sql::one(
            self.sql(),
            "SELECT MAX(depth) AS d FROM obj_items WHERE space = ? AND path >= ? AND path < ?",
            &sql_args![&space.row.id, &item.path, prefix_end(&item.path)],
        )
        .await?
        .map(|r| r.opt_int("d"))
        .transpose()?
        .flatten()
        .unwrap_or(0);
        let depth_max = self.limits.obj_depth_max as i64;
        if deepest + delta >= depth_max {
            return Err(invalid(format!(
                "objDepthMax: items nest at most {depth_max} deep"
            )));
        }
        let subtree = add(
            contribution(item.kind, item.archived_at, item.state_cat, item.estimate),
            counters_of(item),
            1.0,
        );
        self.bump_ancestors(&item.path, &item.id, add(ZERO, subtree, -1.0))
            .await?;
        loop {
            let done = self
                .sql
                .all(
                    "UPDATE obj_items SET path = ? || substr(path, ?), depth = depth + ?
         WHERE id IN (SELECT id FROM obj_items WHERE space = ? AND path >= ? AND path < ? LIMIT ?) RETURNING id",
                    &sql_args![
                        &new_path,
                        item.path.len() as i64 + 1,
                        delta,
                        &space.row.id,
                        &item.path,
                        prefix_end(&item.path),
                        RELEASE_PAGE
                    ],
                )
                .await?;
            if (done.len() as i64) < RELEASE_PAGE {
                break;
            }
        }
        self.bump_ancestors(&new_path, &item.id, subtree).await?;
        if item.kind == ObjKind::Issue {
            let project = parent.as_ref().and_then(|p| {
                if p.kind == ObjKind::Project {
                    Some(p.id.clone())
                } else {
                    p.project.clone()
                }
            });
            if project != item.project {
                let now = self.host.now();
                loop {
                    let cleared = self
                        .sql
                        .all(
                            "SELECT * FROM obj_items WHERE space = ? AND path >= ? AND path < ? AND id != ? AND milestone IS NOT NULL ORDER BY id LIMIT ?",
                            &sql_args![
                                &space.row.id,
                                &new_path,
                                prefix_end(&new_path),
                                &item.id,
                                RELEASE_PAGE
                            ],
                        )
                        .await?;
                    for row in &cleared {
                        let mut row = ItemRow::from_row(row)?;
                        self.sql
                            .all(
                                "UPDATE obj_items SET milestone = NULL, updated_at = ?, version = version + 1 WHERE id = ?",
                                &sql_args![now, &row.id],
                            )
                            .await?;
                        let from = row.milestone.take();
                        row.version += 1;
                        row.updated_at = now;
                        let mut changes = Map::new();
                        changes.insert("milestone".into(), json!({"from": from, "to": null}));
                        self.event(
                            ctx,
                            space,
                            Some(&row),
                            ObjEventType::Updated,
                            Some(changes),
                            None,
                            "changed milestone",
                            None,
                            &[],
                        )
                        .await?;
                    }
                    if (cleared.len() as i64) < RELEASE_PAGE {
                        break;
                    }
                }
                loop {
                    let done = self
                        .sql
                        .all(
                            "UPDATE obj_items SET project = ?, milestone = NULL WHERE id IN (SELECT id FROM obj_items WHERE space = ? AND path >= ? AND path < ?
             AND (project IS NOT ? OR milestone IS NOT NULL) LIMIT ?) RETURNING id",
                            &sql_args![
                                &project,
                                &space.row.id,
                                &new_path,
                                prefix_end(&new_path),
                                &project,
                                RELEASE_PAGE
                            ],
                        )
                        .await?;
                    if (done.len() as i64) < RELEASE_PAGE {
                        break;
                    }
                }
                if !set.contains_key("milestone") {
                    after.milestone = None;
                }
            }
            after.project = project;
        }
        after.path = new_path;
        after.depth = item.depth + delta;
        if item.kind == ObjKind::Project
            && !set.contains_key("slug")
            && let Some(slug) = item.slug.as_deref().filter(|s| !s.is_empty())
        {
            after.slug = Some(
                self.free_slug(
                    &space.row.id,
                    after.parent.as_deref(),
                    &Value::from(slug),
                    false,
                    Some(&item.id),
                )
                .await?,
            );
        }
        Ok(())
    }

    pub(crate) fn claim<'b>(
        &'b self,
        ctx: &'b mut Ctx,
        p: &'b Params,
    ) -> BoxFuture<'b, Res<Value>> {
        Box::pin(self.claim_now(ctx, p))
    }

    async fn claim_now(&self, ctx: &mut Ctx, p: &Params) -> Res<Value> {
        if ctx.caller.kind != ObjCallerKind::Agent {
            return Err(invalid(
                "only an agent claims: a human sets the agent field",
            ));
        }
        let Found { item, space, role } = self
            .item(ctx, p.get("item").unwrap_or(&Value::Null), "item")
            .await?;
        if role == ObjRole::Guest || ctx.caller.read_only {
            return Err(err(ErrorCode::ScopeRefused, "a guest claims nothing"));
        }
        let me = ctx.caller.principal.clone();
        if p.get("release") == Some(&Value::Bool(true)) {
            if item.agent.as_deref() != Some(me.as_str()) {
                return Err(invalid(format!(
                    "{} is not claimed by you",
                    self.short_id(&space, &item)
                )));
            }
            self.write(
                ctx,
                &space,
                ObjRole::Admin,
                &item,
                set_of(&[("agent", Value::Null)]),
                None,
            )
            .await?;
        } else if item.agent.as_deref() != Some(me.as_str()) {
            if let Some(holder) = &item.agent {
                let steal = p.get("steal") == Some(&Value::Bool(true))
                    && self.can_edit(ctx, role, &space, &item).await?;
                if !steal {
                    return Err(err(
                        ErrorCode::ScopeRefused,
                        format!(
                            "{} is claimed by {}",
                            self.short_id(&space, &item),
                            self.name_of(holder).await
                        ),
                    ));
                }
            }
            self.write(
                ctx,
                &space,
                ObjRole::Admin,
                &item,
                set_of(&[("agent", Value::from(me.as_str()))]),
                None,
            )
            .await?;
        }
        let caller = ctx.caller.clone();
        to_json(&first_view(
            self.views(&[self.item_fresh(&item.id).await?], &caller, true)
                .await?,
        )?)
    }

    pub(crate) async fn release_call(&self, ctx: &mut Ctx, p: &Params) -> Res<Value> {
        let agent = self.principal_input(ctx, p.get("agent"), "agent").await?;
        let me = ctx.caller.principal.clone();
        if !ctx.caller.steward
            && agent != me
            && !(ctx.caller.kind == ObjCallerKind::Agent && self.host.authority(&me, &agent).await)
        {
            return Err(err(
                ErrorCode::ScopeRefused,
                "only the agent itself, an agent above it or the human releases its items",
            ));
        }
        let to = match p.get("to") {
            None | Some(Value::Null) => ReleaseTo::Parent,
            Some(Value::String(s)) if s == "parent" => ReleaseTo::Parent,
            Some(Value::String(s)) if s == "none" => ReleaseTo::Nobody,
            v => ReleaseTo::Agent(self.principal_input(ctx, v, "to").await?),
        };
        let moved = self.release_in(&agent, to, ReleaseIn::Ctx(ctx)).await?;
        Ok(json!({ "moved": moved }))
    }

    /// Hands every open item an agent works on to its spawn parent (`to` is `"parent"`), to the agent `to`, or to no agent
    /// (`None`), in pages so no statement reads more than a page, in a transaction of its own.
    pub async fn release(&self, agent: &str, to: Option<&str>) -> Res<i64> {
        self.release_in(agent, ReleaseTo::of(to), ReleaseIn::Own)
            .await
    }

    /// [`Objectives::release`] inside the host's open transaction, as when the endpoint is retired; the host publishes the
    /// answered outbox once its transaction commits. It runs in a savepoint of that transaction, taking no engine gate: the
    /// host's transaction already holds the store, so taking the gate there would deadlock against a call waiting for the
    /// store. Called outside one, it is [`Objectives::release`], which publishes itself and answers an empty outbox.
    pub async fn release_in_tx(&self, agent: &str, to: Option<&str>) -> Res<(i64, ObjOutbox)> {
        if !self.host_transaction()? {
            return Ok((self.release(agent, to).await?, ObjOutbox::default()));
        }
        let mut out = ObjOutbox::default();
        let n = self
            .release_in(agent, ReleaseTo::of(to), ReleaseIn::HostTx(&mut out))
            .await?;
        Ok((n, out))
    }

    /// Whether a host-transaction method runs inside the host's open transaction; outside one it commits on its own, under
    /// the engine gate and publishing in commit order. Refuses a store that cannot tell: run blind, it could open a
    /// transaction of its own beside the host's.
    fn host_transaction(&self) -> Res<bool> {
        match self.sql.in_transaction() {
            Some(inside) => Ok(inside),
            None => Err(invalid(
                "this store cannot tell whether a host transaction is open: implement ObjSql::in_transaction",
            )),
        }
    }

    async fn host_writer_pin(
        &self,
        inside: bool,
    ) -> Res<(Option<Box<dyn ReviewPin>>, Option<u64>)> {
        if inside {
            let revision = self
                .host
                .review_host()
                .map(|host| host.identity_revision().map_err(lookup_error))
                .transpose()?;
            return Ok((None, revision));
        }
        let (pin, revision) = self.pin_reviews().await?;
        if self.reviews_enabled()
            && let Some(expected) = revision
        {
            Box::pin(self.reconcile_host(expected)).await?;
        }
        Ok((pin, revision))
    }

    async fn release_in(&self, agent: &str, to: ReleaseTo, outer: ReleaseIn<'_>) -> Res<i64> {
        let (pin, revision) = match &outer {
            ReleaseIn::Ctx(_) => (None, None),
            ReleaseIn::HostTx(_) => self.host_writer_pin(true).await?,
            ReleaseIn::Own => self.host_writer_pin(false).await?,
        };
        let parent = match &to {
            ReleaseTo::Parent => {
                let above = self.host.ancestors(agent).await.into_iter().next();
                match above {
                    Some(a)
                        if self
                            .host
                            .principal(&a)
                            .await
                            .is_some_and(|p| p.kind == ObjPrincipalKind::Agent) =>
                    {
                        Some(a)
                    }
                    _ => None,
                }
            }
            ReleaseTo::Nobody => None,
            ReleaseTo::Agent(a) => Some(a.clone()),
        };
        if let ReleaseTo::Agent(a) = &to
            && !self
                .host
                .principal(a)
                .await
                .is_some_and(|p| p.kind == ObjPrincipalKind::Agent)
        {
            return Err(invalid("items are handed to an agent"));
        }
        match outer {
            ReleaseIn::Ctx(ctx) => self.release_run(ctx, agent, parent.as_deref()).await,
            ReleaseIn::HostTx(outbox) => {
                let mut ctx = Ctx::system();
                ctx.in_tx = true;
                let ctx_ref = &mut ctx;
                let parent = parent.as_deref();
                let n = self
                    .sql
                    .transaction(Box::pin(async move {
                        self.check_revision(revision)?;
                        let n = self.release_run(ctx_ref, agent, parent).await?;
                        self.deliver(ctx_ref).await?;
                        self.check_revision(revision)?;
                        Ok(json!(n))
                    }))
                    .await?;
                *outbox = ctx.outbox();
                Ok(n.as_i64().unwrap_or(0))
            }
            ReleaseIn::Own => {
                let mut ctx = Ctx::system();
                ctx.in_tx = true;
                let ctx_ref = &mut ctx;
                let parent = parent.as_deref();
                let (out, gate) = self
                    .exclusive_held(
                        true,
                        Box::pin(async move {
                            self.check_revision(revision)?;
                            let n = self.release_run(ctx_ref, agent, parent).await?;
                            self.deliver(ctx_ref).await?;
                            self.check_revision(revision)?;
                            self.stage(ctx_ref);
                            Ok(json!(n))
                        }),
                    )
                    .await;
                if out.is_ok() {
                    self.enqueue(ctx.outbox());
                }
                drop(gate);
                drop(pin);
                self.drain().await;
                Ok(out?.as_i64().unwrap_or(0))
            }
        }
    }

    fn release_run<'b>(
        &'b self,
        ctx: &'b mut Ctx,
        agent: &'b str,
        parent: Option<&'b str>,
    ) -> BoxFuture<'b, Res<i64>> {
        Box::pin(self.release_run_now(ctx, agent, parent))
    }

    async fn release_run_now(&self, ctx: &mut Ctx, agent: &str, parent: Option<&str>) -> Res<i64> {
        let write = self
            .reviews_enabled()
            .then(|| self.review_write(ctx))
            .transpose()?;
        let mut moved = 0;
        let mut cursor = String::new();
        loop {
            let rows = self
                .sql
                .all(
                    "SELECT * FROM obj_items WHERE agent = ? AND id > ? AND state_cat NOT IN ('completed', 'canceled') AND archived_at IS NULL ORDER BY id LIMIT ?",
                    &sql_args![agent, &cursor, RELEASE_PAGE],
                )
                .await?;
            for row in &rows {
                let row = ItemRow::from_row(row)?;
                let space = self.space_fresh(&row.space).await?;
                let next = match parent {
                    Some(p) if self.principal_role(p, &space).await?.is_some() => {
                        Some(p.to_owned())
                    }
                    _ => None,
                };
                if next == row.agent {
                    continue;
                }
                let mut fresh = row.clone();
                fresh.agent = next.clone();
                fresh.last_agent = row.agent.clone();
                fresh.review_contributors = self
                    .add_contributors(&fresh, ContributionChange::Before(&row))
                    .await?;
                fresh.updated_at = self.host.now();
                fresh.version = row.version + 1;
                self.sql
                    .all(
                        "UPDATE obj_items SET agent = ?, last_agent = ?, updated_at = ?, version = ?,
                         review_contributors = ? WHERE id = ?",
                        &sql_args![&next, &row.agent, fresh.updated_at, fresh.version,
                            review::contributor_text(&fresh.review_contributors), &row.id],
                    )
                    .await?;
                if let Some(n) = &next {
                    self.sub(&row.id, n, &space.row.id).await?;
                }
                let mut changes = Map::new();
                changes.insert(
                    "agent".into(),
                    change(
                        Value::from(agent),
                        next.clone().map_or(Value::Null, Value::from),
                    ),
                );
                let to = match &next {
                    Some(n) => self.name_of(n).await,
                    None => "no agent".to_owned(),
                };
                let actor = ctx.caller.principal.clone();
                self.event(
                    ctx,
                    &space,
                    Some(&fresh),
                    ObjEventType::Assigned,
                    Some(changes),
                    None,
                    &format!("handed back to {to}"),
                    Some(&actor),
                    &[],
                )
                .await?;
                if let Some(write) = &write {
                    Box::pin(self.reconcile_item(write, ctx, &space, &fresh)).await?;
                }
                moved += 1;
            }
            if (rows.len() as i64) < RELEASE_PAGE {
                break;
            }
            match rows.last() {
                Some(last) => cursor = last.str("id")?,
                None => break,
            }
        }
        Ok(moved)
    }

    /// Maps a spawn grant's objective onto the endpoint that spent it, with the granter's rights, inside the claim's
    /// transaction: without `kind` the item is handed to the endpoint, with it a child of `item` (or of the granter's own
    /// objective) is created for it, in a savepoint of the host's transaction: any failure, a storage failure too, rolls
    /// back the mapping alone and answers null, so the claim goes on. The host publishes the answered outbox once its
    /// transaction commits.
    pub async fn map_objective(
        &self,
        granter: &ObjCaller,
        endpoint: &str,
        spec: &Params,
        title: &str,
        granter_item: Option<&str>,
    ) -> Res<(Value, ObjOutbox)> {
        let inside = self.host_transaction()?;
        let (pin, revision) = self.host_writer_pin(inside).await?;
        let mut ctx = Ctx::new(granter.clone());
        ctx.in_tx = true;
        let ctx_ref = &mut ctx;
        let work = Box::pin(async move {
            self.check_revision(revision)?;
            if self.reviews_enabled() {
                self.review_write(ctx_ref)?;
            }
            let mapped = self
                .map_into(ctx_ref, endpoint, spec, title, granter_item)
                .await
                .map_err(|_| err(ErrorCode::Unavailable, MAPPING_FAILED))?;
            if mapped.is_null() {
                return Err(err(ErrorCode::Unavailable, MAPPING_FAILED));
            }
            self.deliver(ctx_ref).await?;
            self.check_revision(revision)?;
            if !inside {
                self.stage(ctx_ref);
            }
            Ok(mapped)
        });
        let out = if inside {
            self.sql.transaction(work).await
        } else {
            let (out, gate) = self.exclusive_held(true, work).await;
            if out.is_ok() {
                self.enqueue(ctx.outbox());
            }
            drop(gate);
            drop(pin);
            self.drain().await;
            out
        };
        match out {
            Ok(mapped) => Ok((mapped, ctx.outbox())),
            Err(e) if e.message == MAPPING_FAILED => Ok((Value::Null, ObjOutbox::default())),
            Err(e) => Err(e),
        }
    }

    /// Maps one authenticated spend under the host's binding. The host resolves the caller
    /// and endpoints on every attempt. This entry owns its objectives transaction.
    pub async fn map_grant_receipt(
        &self,
        scope: &str,
        op_id: &str,
        caller: &ObjCaller,
        input: GrantInputs<'_>,
    ) -> Res<Value> {
        if self.host_transaction()? {
            return Err(invalid("a grant receipt needs its own transaction"));
        }
        let receipt = GrantReceipt {
            scope,
            op_id,
            spent: grant_spent(op_id).ok_or_else(|| invalid("invalid grant spend"))?,
            inputs: input.stored()?,
        };
        let mut outbox = ObjOutbox::default();
        let work = self.grant_receipt(receipt, caller, input, &mut outbox);
        let (out, gate) = self.exclusive_held(true, Box::pin(work)).await;
        if out.is_ok() {
            self.enqueue(outbox);
        }
        drop(gate);
        self.flush().await;
        out
    }

    async fn grant_receipt(
        &self,
        receipt: GrantReceipt<'_>,
        caller: &ObjCaller,
        input: GrantInputs<'_>,
        outbox: &mut ObjOutbox,
    ) -> Res<Value> {
        let GrantReceipt {
            scope,
            op_id,
            spent,
            inputs,
        } = receipt;
        let expires = spent + IDEMPOTENCY_MS;
        let reserved = sql::one(
            self.sql(),
            "INSERT INTO obj_grant_receipts (scope, op_id, inputs, answer, expires_at) VALUES (?, ?, ?, '{}', ?) ON CONFLICT (scope, op_id) DO NOTHING RETURNING op_id",
            &sql_args![scope, op_id, &inputs, expires],
        )
        .await?;
        let now = self.host.now();
        if spent > now.saturating_add(300_000) {
            return Err(invalid("grant spend is in the future"));
        }
        self.sql
            .all(
                "DELETE FROM obj_grant_receipts WHERE expires_at <= ?",
                &sql_args![now],
            )
            .await?;
        if expires <= now {
            return Ok(json!({ "mapping": null }));
        }
        if reserved.is_none() {
            let seen = sql::one(
                self.sql(),
                "SELECT inputs, answer FROM obj_grant_receipts WHERE scope = ? AND op_id = ?",
                &sql_args![scope, op_id],
            )
            .await?
            .ok_or_else(|| gone("grant receipt"))?;
            if seen.str("inputs")? != inputs {
                return Err(invalid("op_id was already used for a different grant"));
            }
            let answer: Value = serde_json::from_str(&seen.str("answer")?)
                .map_err(|e| sql::storage(format!("grant receipt answer: {e}")))?;
            if answer.get("mapping") == Some(&Value::Null) {
                return Ok(answer);
            }
            let id = answer["mapping"]["item"]
                .as_str()
                .ok_or_else(|| sql::storage("invalid grant receipt answer"))?;
            let child = ObjCaller {
                principal: input.child.to_owned(),
                kind: ObjCallerKind::Agent,
                steward: false,
                read_only: false,
            };
            if let Some(item) = self.item_row(id).await?
                && let Some(space) = self.space_by_id(&item.space).await?
                && self.role_of(caller, &space).await?.is_some()
                && self.role_of(&child, &space).await?.is_some()
            {
                return Ok(answer);
            }
            return Ok(json!({ "mapping": null }));
        }

        let mut ctx = Ctx::new(caller.clone());
        ctx.in_tx = true;
        let mapped = self
            .sql
            .transaction(Box::pin(async {
                let mapping = self
                    .map_objective_run(
                        &mut ctx,
                        input.child,
                        input.objective,
                        input.title,
                        input.granter_item,
                    )
                    .await?;
                if mapping.is_null() {
                    return Err(err(ErrorCode::Unavailable, MAPPING_FAILED));
                }
                Ok(mapping)
            }))
            .await;
        let answer = match mapped {
            Ok(mapping) => json!({ "endpoint": input.child, "mapping": mapping }),
            Err(e) if e.code == ErrorCode::Unavailable && e.message == MAPPING_FAILED => {
                json!({ "mapping": null })
            }
            Err(e) => return Err(e),
        };
        sql::one(
            self.sql(),
            "UPDATE obj_grant_receipts SET answer = ? WHERE scope = ? AND op_id = ? RETURNING op_id",
            &sql_args![answer.to_string(), scope, op_id],
        )
        .await?
        .ok_or_else(|| gone("grant receipt"))?;
        if !answer["mapping"].is_null() {
            self.deliver(&mut ctx).await?;
            self.stage(&ctx);
            *outbox = ctx.outbox();
        }
        Ok(answer)
    }

    pub(crate) async fn map_objective_run(
        &self,
        ctx: &mut Ctx,
        endpoint: &str,
        spec: &Params,
        title: &str,
        granter_item: Option<&str>,
    ) -> Res<Value> {
        let result = self
            .sql
            .transaction(Box::pin(async move {
                match self
                    .map_into(ctx, endpoint, spec, title, granter_item)
                    .await
                {
                    Ok(v) if !v.is_null() => Ok(v),
                    Err(e) if e.code == ErrorCode::Unavailable => Err(e),
                    _ => Err(err(ErrorCode::ScopeRefused, MAPPING_FAILED)),
                }
            }))
            .await;
        match result {
            Err(e) if e.code == ErrorCode::ScopeRefused && e.message == MAPPING_FAILED => {
                Ok(Value::Null)
            }
            other => other,
        }
    }

    fn map_into<'b>(
        &'b self,
        ctx: &'b mut Ctx,
        endpoint: &'b str,
        spec: &'b Params,
        title: &'b str,
        granter_item: Option<&'b str>,
    ) -> BoxFuture<'b, Res<Value>> {
        Box::pin(self.map_into_now(ctx, endpoint, spec, title, granter_item))
    }

    async fn map_into_now(
        &self,
        ctx: &mut Ctx,
        endpoint: &str,
        spec: &Params,
        title: &str,
        granter_item: Option<&str>,
    ) -> Res<Value> {
        let kind = spec.get("kind").filter(|k| truthy(k));
        let target = match spec.get("item").filter(|v| !v.is_null()) {
            Some(v) => v.clone(),
            None => match (kind, granter_item) {
                (Some(_), Some(g)) if self.objective_open(g, &ctx.caller.principal).await? => {
                    Value::from(g)
                }
                _ => Value::Null,
            },
        };
        if !truthy(&target) {
            return Ok(Value::Null);
        }
        let found = self.item(ctx, &target, "item").await?;
        if !found.space.set.fleet || found.space.row.archived_at.is_some() {
            return Ok(Value::Null);
        }
        if !self
            .can_edit(ctx, found.role, &found.space, &found.item)
            .await?
        {
            return Ok(Value::Null);
        }
        let row = match kind {
            Some(k) => {
                let Some(kind) = k.as_str().and_then(|s| s.parse::<ObjKind>().ok()) else {
                    return Ok(Value::Null);
                };
                check_parent(kind, &found.item)?;
                let sliced = js_slice(title, 256);
                let mut params = set_of(&[
                    ("parent", Value::from(found.item.id.as_str())),
                    ("kind", k.clone()),
                    (
                        "title",
                        Value::from(if sliced.is_empty() {
                            "worker"
                        } else {
                            sliced.as_str()
                        }),
                    ),
                    ("agent", Value::from(endpoint)),
                ]);
                if let Some(brief) = spec.get("brief").filter(|b| truthy(b)) {
                    params.insert("body".into(), brief.clone());
                }
                let made = self.create_item(ctx, params).await?;
                self.item_fresh(&made.id).await?
            }
            None => {
                self.write(
                    ctx,
                    &found.space,
                    found.role,
                    &found.item,
                    set_of(&[("agent", Value::from(endpoint))]),
                    None,
                )
                .await?
            }
        };
        let space = self.space_fresh(&row.space).await?;
        Ok(json!({
            "item": row.id,
            "short_id": self.short_id(&space, &row),
            "address": self.item_address(&space, &row, &space.row.key),
        }))
    }

    /// Whether a reference names an item, space, chat, record or workflow state of this home.
    pub async fn has_ref(&self, reference: &str) -> Res<bool> {
        if reference.starts_with("obj_") {
            return Ok(self.item_row(reference).await?.is_some());
        }
        let probe = |q: &'static str| async move {
            Ok::<_, RelayError>(
                sql::one(self.sql(), q, &sql_args![reference])
                    .await?
                    .is_some(),
            )
        };
        if reference.starts_with("spc_") {
            return probe("SELECT 1 FROM obj_spaces WHERE id = ?").await;
        }
        if reference.starts_with("chat_") {
            return probe("SELECT 1 FROM obj_chats WHERE id = ?").await;
        }
        if reference.starts_with("cmt_") {
            return probe("SELECT 1 FROM obj_comments WHERE id = ?").await;
        }
        if reference.starts_with("rel_") {
            return probe("SELECT 1 FROM obj_relations WHERE id = ?").await;
        }
        if reference.starts_with("lnk_") {
            return probe("SELECT 1 FROM obj_links WHERE id = ?").await;
        }
        if ["lbl_", "cyc_", "ms_", "viw_", "tpl_", "upd_"]
            .iter()
            .any(|p| reference.starts_with(p))
        {
            return probe("SELECT 1 FROM obj_records WHERE id = ?").await;
        }
        if reference.starts_with("st_") {
            for row in self.sql.all("SELECT states FROM obj_spaces", &[]).await? {
                let states: Value = serde_json::from_str(&row.str("states")?).unwrap_or_default();
                if states
                    .as_array()
                    .is_some_and(|states| states.iter().any(|s| s["id"] == reference))
                {
                    return Ok(true);
                }
            }
            return Ok(false);
        }
        if short_id_parts(reference).is_some() {
            return Ok(self.by_short_id(reference).await?.is_some());
        }
        Ok(false)
    }

    /// Whether a space key is one of this home's.
    pub async fn has_key(&self, key: &str) -> Res<bool> {
        Ok(sql::one(
            self.sql(),
            "SELECT 1 FROM obj_spaces WHERE key = ?",
            &sql_args![key],
        )
        .await?
        .is_some())
    }

    /// Whether an endpoint is still the agent of the open item a grant mapped it to.
    pub async fn objective_open(&self, item: &str, endpoint: &str) -> Res<bool> {
        Ok(sql::one(
            self.sql(),
            "SELECT 1 FROM obj_items WHERE id = ? AND agent = ? AND state_cat NOT IN ('completed', 'canceled') AND archived_at IS NULL",
            &sql_args![item, endpoint],
        )
        .await?
        .is_some())
    }
}

pub(crate) fn check_parent(kind: ObjKind, parent: &ItemRow) -> Res<()> {
    match kind {
        ObjKind::Initiative => Err(invalid(
            "an initiative has no parent: link projects to it instead",
        )),
        ObjKind::Project if parent.kind != ObjKind::Project => {
            Err(invalid("a project's parent is a project"))
        }
        ObjKind::Issue if parent.kind == ObjKind::Initiative => {
            Err(invalid("an issue's parent is a project or an issue"))
        }
        _ => Ok(()),
    }
}
