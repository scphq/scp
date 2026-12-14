//! Item views, reads and lists, with the filter and sort compiler.
use super::query::{
    check_filter, check_sort, date_value, decode_cursor, encode_cursor, parse_obj_query,
    prefix_end, prio_rank, priority_of, query_tokens, time_value, today_in,
};
use super::*;
use crate::sql_args;
use crate::types::{
    ObjCategory, ObjCond, ObjDecisionReason, ObjFilter, ObjHealth, ObjItemView, ObjKind, ObjOp,
    ObjRecordType, ObjRollup, ObjSort, ObjSortDir, js_number,
};
use futures_util::future::BoxFuture;
use indexmap::IndexMap;
use serde::Serialize;
use std::collections::{HashMap, HashSet};

const INCLUDES: &[&str] = &[
    "children",
    "comments",
    "relations",
    "links",
    "updates",
    "events",
];
const BUILTIN_VIEWS: &[&str] = &["my", "my_agents", "decisions"];
/// past this many issues under an item, an `under` filter scans rather than seeks the path index
const UNDER_INDEXED: f64 = 2000.0;
const INITIATIVE_PROJECTS_SHOWN: usize = 1000;
const DAY_MS: i64 = 86_400_000;
const PEER_REVIEW: &str =
    "i.id IN (SELECT item FROM obj_reviews WHERE reviewer = ? AND state = 'requested')";

fn review_principals(view: &ObjItemView, principals: &mut Vec<String>) {
    if let Some(round) = view.review.as_ref().and_then(|r| r.latest.as_ref()) {
        principals.extend([round.reviewer.clone(), round.requested_by.clone()]);
    }
}

pub(crate) fn done(cat: ObjCategory) -> bool {
    matches!(cat, ObjCategory::Completed | ObjCategory::Canceled)
}

/// An integer `Number(v)` in `1..=max`.
pub(crate) fn page_limit(v: Option<&Value>, default: f64, max: u64) -> Option<usize> {
    let n = v.map_or(default, js_to_number);
    (n.is_finite() && n.fract() == 0.0 && n >= 1.0 && n <= max as f64).then_some(n as usize)
}

/// A JSON number as the value a statement binds.
pub(crate) fn number_arg(v: &Value) -> SqlValue {
    match js_int(v) {
        Some(i) => SqlValue::Int(i),
        None => v.as_f64().map_or(SqlValue::Null, SqlValue::Real),
    }
}

/// A bound value as JSON, numbers printed as JS prints them.
pub(crate) fn sql_json(v: &SqlValue) -> Value {
    match v {
        SqlValue::Null => Value::Null,
        SqlValue::Int(i) => Value::from(*i),
        SqlValue::Real(f) => js_number(*f),
        SqlValue::Text(s) => Value::from(s.as_str()),
    }
}

/// A decoded cursor value, bound as the TS engine binds it.
/// A cursor value as a statement binds it: only what the engine itself writes into a cursor, a null, a finite number or a
/// text without U+0000.
pub(crate) fn cursor_arg(v: &Value) -> Res<SqlValue> {
    Ok(match v {
        Value::Null => SqlValue::Null,
        Value::Number(n) if n.as_f64().is_some_and(f64::is_finite) => number_arg(v),
        Value::String(s) if !s.contains('\0') => SqlValue::Text(s.clone()),
        _ => {
            return Err(invalid(
                "unknown or expired cursor: list again from the start",
            ));
        }
    })
}

pub(crate) fn to_json<T: Serialize>(v: &T) -> Res<Value> {
    serde_json::to_value(v).map_err(sql::storage)
}

fn json_list_of(values: &[SqlValue]) -> SqlValue {
    SqlValue::Text(Value::Array(values.iter().map(sql_json).collect()).to_string())
}

fn join_q(a: &str, b: &str) -> String {
    [a, b]
        .into_iter()
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

fn is_short_id(s: &str) -> bool {
    let Some((key, number)) = s.split_once('-') else {
        return false;
    };
    let mut k = key.bytes();
    k.next().is_some_and(|b| b.is_ascii_uppercase())
        && key.len() <= 10
        && k.all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
        && is_digits(number, 9)
}

fn is_digits(s: &str, max: usize) -> bool {
    !s.is_empty() && s.len() <= max && s.bytes().all(|b| b.is_ascii_digit())
}

fn constant(d: Dialect, value: bool) -> &'static str {
    match (d, value) {
        (Dialect::Sqlite, true) => "1",
        (Dialect::Sqlite, false) => "0",
        (Dialect::Postgres, true) => "TRUE",
        (Dialect::Postgres, false) => "FALSE",
    }
}

/// A condition as a 0 or 1 sort value.
fn flag(d: Dialect, cond: &str) -> String {
    match d {
        Dialect::Sqlite => format!("({cond})"),
        Dialect::Postgres => format!("(CASE WHEN {cond} THEN 1 ELSE 0 END)"),
    }
}

#[derive(Clone, Debug)]
pub(crate) struct SortKey {
    pub expr: String,
    pub dir: ObjSortDir,
    pub args: Vec<SqlValue>,
}

/// Whether a sort key's value is text; every other key orders by a number.
fn text_key(expr: &str) -> bool {
    expr == "i.id"
        || expr == "i.rank"
        || expr.starts_with("lower(")
        || expr.starts_with("IFNULL(i.")
}

fn key(expr: impl Into<String>, dir: ObjSortDir, args: Vec<SqlValue>) -> SortKey {
    SortKey {
        expr: expr.into(),
        dir,
        args,
    }
}

pub(crate) fn sort_exprs(s: &ObjSort, spaces: &[Space], d: Dialect) -> Vec<SortKey> {
    match s.field.as_str() {
        "priority" => vec![key("i.prio_rank", s.dir, vec![])],
        "due" | "target_on" => vec![
            key(
                flag(d, &format!("i.{} IS NULL", s.field)),
                ObjSortDir::Asc,
                vec![],
            ),
            key(format!("IFNULL(i.{}, '')", s.field), s.dir, vec![]),
        ],
        "title" => vec![key("lower(i.title)", s.dir, vec![])],
        "state" => {
            let mut seen = HashSet::new();
            let positions: Vec<Value> = spaces
                .iter()
                .filter(|sp| seen.insert(sp.row.id.as_str()))
                .flat_map(|sp| {
                    sp.st.iter().map(|st| {
                        json!({"space": sp.row.id, "id": st.id, "position": js_number(st.position)})
                    })
                })
                .collect();
            let position = match d {
                Dialect::Sqlite => {
                    "IFNULL((SELECT CAST(json_extract(st.value, '$.position') AS REAL) FROM json_each(?) st
            WHERE json_extract(st.value, '$.space') = i.space AND json_extract(st.value, '$.id') = i.state), 0)"
                }
                Dialect::Postgres => {
                    "COALESCE((SELECT (st.value ->> 'position')::double precision FROM json_array_elements(?::json) AS st(value) WHERE st.value ->> 'space' = i.space AND st.value ->> 'id' = i.state), 0)"
                }
            };
            vec![
                key(
                    "(CASE i.state_cat WHEN 'triage' THEN 0 WHEN 'backlog' THEN 1 WHEN 'unstarted' THEN 2 WHEN 'started' THEN 3 WHEN 'completed' THEN 4 ELSE 5 END)",
                    s.dir,
                    vec![],
                ),
                key(
                    position,
                    s.dir,
                    vec![SqlValue::Text(Value::Array(positions).to_string())],
                ),
                key("IFNULL(i.state, i.status)", s.dir, vec![]),
            ]
        }
        field => vec![key(format!("i.{field}"), s.dir, vec![])],
    }
}

/// The rows behind a filter value.
#[derive(Clone, Debug, Default)]
pub(crate) struct Resolved {
    pub ids: Vec<String>,
    pub path: Option<String>,
    pub size: Option<f64>,
}

struct Initiative {
    rollup: ObjRollup,
    visible: Vec<String>,
    hidden: u64,
    truncated: bool,
    health: Option<ObjHealth>,
    health_at: Option<i64>,
}

fn health_rank(h: ObjHealth) -> u8 {
    match h {
        ObjHealth::OffTrack => 0,
        ObjHealth::AtRisk => 1,
        ObjHealth::OnTrack => 2,
    }
}

impl Objectives {
    pub(crate) async fn labels_of(&self, ids: &[&str]) -> Res<HashMap<String, Vec<String>>> {
        let mut out: HashMap<String, Vec<String>> = HashMap::new();
        if ids.is_empty() {
            return Ok(out);
        }
        for r in self
            .sql()
            .all(
                "SELECT item, label FROM obj_item_labels WHERE item IN (SELECT value FROM json_each(?)) ORDER BY label",
                &[SqlValue::json_list(ids)],
            )
            .await?
        {
            out.entry(r.str("item")?).or_default().push(r.str("label")?);
        }
        Ok(out)
    }

    pub(crate) async fn initiatives_of(&self, project: &str) -> Res<Vec<String>> {
        self.sql()
            .all(
                "SELECT initiative FROM obj_initiative_projects WHERE project = ? ORDER BY initiative",
                &sql_args![project],
            )
            .await?
            .iter()
            .map(|r| r.str("initiative"))
            .collect()
    }

    async fn count_by(&self, query: &str, ids: &SqlValue) -> Res<HashMap<String, i64>> {
        self.sql()
            .all(query, std::slice::from_ref(ids))
            .await?
            .iter()
            .map(|r| Ok((r.str("k")?, r.int("n")?)))
            .collect()
    }

    /// An item as `caller` sees it without its body, or None when it cannot.
    pub async fn item_for(&self, caller: &ObjCaller, id: &str) -> Res<Option<ObjItemView>> {
        self.in_snapshot(Box::pin(async move {
            let view = self.item_for_now(caller, id).await?;
            serde_json::to_value(view).map_err(|e| sql::storage(format!("item view: {e}")))
        }))
        .await
    }

    async fn item_for_now(&self, caller: &ObjCaller, id: &str) -> Res<Option<ObjItemView>> {
        let Some(row) = self.item_row(id).await? else {
            return Ok(None);
        };
        let Some(space) = self.space_by_id(&row.space).await? else {
            return Ok(None);
        };
        if self.role_of(caller, &space).await?.is_none() {
            return Ok(None);
        }
        Ok(self.views(&[row], caller, false).await?.into_iter().next())
    }

    /// The view before adding side rows and rollups. A new childless issue has only labels and subscriptions.
    pub(super) fn base_view(
        &self,
        space: &Space,
        r: &ItemRow,
        body: bool,
        now: i64,
    ) -> Res<ObjItemView> {
        let today = today_in(&space.row.timezone, now)?;
        let deadline = if r.kind == ObjKind::Issue {
            &r.due
        } else {
            &r.target_on
        };
        let mut view = ObjItemView {
            id: r.id.clone(),
            kind: r.kind,
            space: self.space_address(space),
            number: r.number as u64,
            short_id: self.short_id(space, r),
            address: self.item_address(space, r, &space.row.key),
            slug: r.slug.clone(),
            title: r.title.clone(),
            body: None,
            excerpt: None,
            state: r.state.clone(),
            status: r.status,
            state_category: r.state_cat,
            priority: r.priority as u8,
            estimate: r.estimate,
            due: r.due.clone(),
            start_on: r.start_on.clone(),
            target_on: r.target_on.clone(),
            labels: Vec::new(),
            owner: r.owner.clone(),
            agent: r.agent.clone(),
            parent: r.parent.clone(),
            project: r.project.clone(),
            cycle: r.cycle.clone(),
            milestone: r.milestone.clone(),
            members: None,
            initiatives: None,
            projects: None,
            hidden_projects: None,
            projects_truncated: false,
            rank: r.rank.clone(),
            ext_key: r.ext_key.clone(),
            external: super::external::external_map(&[], r.ext_key.as_deref()),
            last_agent: r.last_agent.clone(),
            health: None,
            health_at: None,
            health_stale: false,
            overdue: !done(r.state_cat)
                && r.archived_at.is_none()
                && deadline.as_ref().is_some_and(|d| *d < today),
            rollup: None,
            subscribers: 0,
            subscribed: false,
            blocked: false,
            relations_count: 0,
            comments_count: 0,
            links_count: 0,
            creator: r.creator.clone(),
            created_at: iso_ms(r.created_at),
            updated_at: iso_ms(r.updated_at),
            started_at: iso(r.started_at),
            completed_at: iso(r.completed_at),
            canceled_at: iso(r.canceled_at),
            archived_at: iso(r.archived_at),
            version: r.version as u64,
            decision_reason: None,
            review: None,
            extra: Map::new(),
        };
        if body {
            view.body = Some(r.body.clone());
        } else {
            view.excerpt = Some(js_slice(&r.body, 200));
        }
        Ok(view)
    }

    /// Item views for rows the caller can see, with their counts read once per page.
    pub(crate) fn views<'b>(
        &'b self,
        rows: &'b [ItemRow],
        caller: &'b ObjCaller,
        body: bool,
    ) -> BoxFuture<'b, Res<Vec<ObjItemView>>> {
        self.views_with_reviews(rows, caller, body, false)
    }

    pub(in crate::engine) fn views_with_reviews<'b>(
        &'b self,
        rows: &'b [ItemRow],
        caller: &'b ObjCaller,
        body: bool,
        reviews: bool,
    ) -> BoxFuture<'b, Res<Vec<ObjItemView>>> {
        Box::pin(self.views_now(rows, caller, body, reviews))
    }

    async fn views_now(
        &self,
        rows: &[ItemRow],
        caller: &ObjCaller,
        body: bool,
        reviews: bool,
    ) -> Res<Vec<ObjItemView>> {
        if rows.is_empty() {
            return Ok(Vec::new());
        }
        let id_list: Vec<&str> = rows.iter().map(|r| r.id.as_str()).collect();
        let mut external = self.external_rows(&id_list, "item", None).await?;
        let ids = SqlValue::json_list(&id_list);
        let mut subs = HashMap::new();
        for row in self
            .sql()
            .all(
                "SELECT target, COUNT(*) AS n, SUM(CASE WHEN principal = ? THEN 1 ELSE 0 END) AS mine
                 FROM obj_subs WHERE target IN (SELECT value FROM json_each(?)) GROUP BY target",
                &sql_args![&caller.principal, ids.clone()],
            )
            .await?
        {
            subs.insert(
                row.str("target")?,
                (row.int("n")? as u64, row.int("mine")? > 0),
            );
        }
        let comments = self
            .count_by(
                "SELECT item AS k, COUNT(*) AS n FROM obj_comments WHERE item IN (SELECT value FROM json_each(?)) AND deleted_at IS NULL GROUP BY item",
                &ids,
            )
            .await?;
        let (links, material_links, latest) = if reviews {
            (
                HashMap::new(),
                self.review_links(&ids).await?,
                self.latest_reviews(rows).await?,
            )
        } else {
            let counts = self
                .count_by(
                    "SELECT item AS k, COUNT(*) AS n FROM obj_links WHERE item IN (SELECT value FROM json_each(?)) AND removed_at IS NULL GROUP BY item",
                    &ids,
                )
                .await?;
            (counts, HashMap::new(), HashMap::new())
        };
        let rel_src = self
            .count_by(
                "SELECT src AS k, COUNT(*) AS n FROM obj_relations WHERE src IN (SELECT value FROM json_each(?)) AND removed_at IS NULL GROUP BY src",
                &ids,
            )
            .await?;
        let rel_dst = self
            .count_by(
                "SELECT dst AS k, COUNT(*) AS n FROM obj_relations WHERE dst IN (SELECT value FROM json_each(?)) AND removed_at IS NULL GROUP BY dst",
                &ids,
            )
            .await?;
        let blocked: HashSet<String> = self
            .sql()
            .all(
                "SELECT DISTINCT r.dst FROM obj_relations r JOIN obj_items s ON s.id = r.src
           WHERE r.dst IN (SELECT value FROM json_each(?)) AND r.type = 'blocks' AND r.removed_at IS NULL AND s.state_cat NOT IN ('completed', 'canceled') AND s.archived_at IS NULL",
                std::slice::from_ref(&ids),
            )
            .await?
            .iter()
            .map(|r| r.str("dst"))
            .collect::<Res<_>>()?;
        let labels = self.labels_of(&id_list).await?;
        let mut spaces: HashMap<String, Space> = HashMap::new();
        let now = self.host.now();
        let n = |m: &HashMap<String, i64>, id: &str| m.get(id).copied().unwrap_or(0);
        let mut out = Vec::with_capacity(rows.len());
        for r in rows {
            if !spaces.contains_key(&r.space) {
                let s = self
                    .space_by_id(&r.space)
                    .await?
                    .ok_or_else(|| sql::storage(format!("item {} has no space", r.id)))?;
                spaces.insert(r.space.clone(), s);
            }
            let space = &spaces[&r.space];
            let mut rollup = (!(r.kind == ObjKind::Issue && r.r_issues == 0.0))
                .then(|| rollup_of(counters_of(r)));
            let mut health = r.health;
            let mut health_at = r.health_at;
            let mut view = self.base_view(space, r, body, now)?;
            view.labels = labels.get(&r.id).cloned().unwrap_or_default();
            if let Some(entries) = external.remove(&r.id) {
                view.external = super::external::external_map(&entries, r.ext_key.as_deref());
            }
            if let Some(&(count, mine)) = subs.get(&r.id) {
                view.subscribers = count;
                view.subscribed = mine;
            }
            view.blocked = blocked.contains(&r.id);
            view.relations_count = (n(&rel_src, &r.id) + n(&rel_dst, &r.id)) as u64;
            view.comments_count = n(&comments, &r.id) as u64;
            if reviews {
                let live = material_links
                    .get(&r.id)
                    .map(Vec::as_slice)
                    .unwrap_or_default();
                view.links_count = live.len() as u64;
                view.review = Some(crate::types::ObjReviewSummary {
                    mode: space.review.mode(),
                    material: review::material_digest(r, live)?,
                    latest: latest.get(&r.id).map(ReviewRow::latest),
                });
            } else {
                view.links_count = n(&links, &r.id) as u64;
            }
            if r.kind == ObjKind::Project {
                view.members = Some(
                    serde_json::from_value(json_stored(r.members.as_deref(), json!([]))?)
                        .unwrap_or_default(),
                );
                let mut readable = Vec::new();
                for id in self.initiatives_of(&r.id).await? {
                    if self.readable(caller, &id).await? {
                        readable.push(id);
                    }
                }
                view.initiatives = Some(readable);
            }
            if r.kind == ObjKind::Initiative {
                let ini = self.initiative_rollup(r, caller).await?;
                rollup = Some(ini.rollup);
                view.projects = Some(ini.visible);
                view.hidden_projects = Some(ini.hidden);
                view.projects_truncated = ini.truncated;
                if ini.health.is_some()
                    && health_at.is_none_or(|at| ini.health_at.is_some_and(|i| i >= at))
                {
                    health = ini.health;
                    health_at = ini.health_at;
                }
            }
            view.rollup = rollup;
            view.health = health;
            view.health_at = iso(health_at);
            view.health_stale = health_at
                .is_some_and(|at| at < now - i64::from(space.set.update_stale_days) * DAY_MS);
            out.push(view);
        }
        Ok(out)
    }

    /// An initiative's rollup over every linked project but those under another linked one: one pass over the links, each
    /// checked against the ancestors on its path, so the work is linear in the links. The visible projects are listed up to
    /// a page.
    async fn initiative_rollup(&self, r: &ItemRow, caller: &ObjCaller) -> Res<Initiative> {
        let mut linked: IndexMap<String, ItemRow> = IndexMap::new();
        let mut after = String::new();
        loop {
            let page = self
                .sql()
                .all(
                    "SELECT p.* FROM obj_initiative_projects ip JOIN obj_items p ON p.id = ip.project WHERE ip.initiative = ? AND p.id > ? ORDER BY p.id LIMIT 1000",
                    &sql_args![&r.id, &after],
                )
                .await?;
            let n = page.len();
            for row in &page {
                let p = ItemRow::from_row(row)?;
                after = p.id.clone();
                linked.insert(p.id.clone(), p);
            }
            if n < 1000 {
                break;
            }
        }
        let seen: HashSet<String> = self
            .visible_spaces(caller, true)
            .await?
            .into_iter()
            .map(|(s, _)| s.row.id)
            .collect();
        let mut sum = ZERO;
        let mut visible = Vec::new();
        let mut hidden = 0u64;
        let mut health: Option<ObjHealth> = None;
        let mut health_at: Option<i64> = None;
        for p in linked.values() {
            if !p
                .path_ids()
                .iter()
                .any(|id| *id != p.id && linked.contains_key(*id))
            {
                sum = add(sum, counters_of(p), 1.0);
            }
            if !seen.contains(&p.space) {
                hidden += 1;
                continue;
            }
            if visible.len() < INITIATIVE_PROJECTS_SHOWN {
                visible.push(p.id.clone());
            }
            if let Some(h) = p.health
                && health.is_none_or(|cur| health_rank(h) < health_rank(cur))
            {
                health = Some(h);
            }
            if let Some(at) = p.health_at.filter(|&at| at != 0)
                && health_at.is_none_or(|cur| at > cur)
            {
                health_at = Some(at);
            }
        }
        Ok(Initiative {
            rollup: rollup_of(sum),
            truncated: linked.len() as u64 - hidden > visible.len() as u64,
            visible,
            hidden,
            health,
            health_at,
        })
    }

    pub(crate) fn get<'b>(&'b self, ctx: &'b mut Ctx, p: &'b Params) -> BoxFuture<'b, Res<Value>> {
        Box::pin(self.get_now(ctx, p))
    }

    async fn get_now(&self, ctx: &mut Ctx, p: &Params) -> Res<Value> {
        if p.get("view") == Some(&Value::from("decision")) {
            let mut q = Params::new();
            for key in ["item", "reviews"] {
                if let Some(value) = p.get(key) {
                    q.insert(key.into(), value.clone());
                }
            }
            return self.context(ctx, &q).await;
        }
        if p.contains_key("view") {
            return Err(invalid("view is decision"));
        }
        let Found { item, space, .. } = self
            .item(ctx, p.get("item").unwrap_or(&Value::Null), "item")
            .await?;
        self.maintain(ctx, &space).await?;
        let row = self
            .item_row(&item.id)
            .await?
            .ok_or_else(|| sql::storage(format!("item {} is gone", item.id)))?;
        let caller = ctx.caller.clone();
        let reviews = p.get("reviews") == Some(&Value::Bool(true));
        let first = self
            .views_with_reviews(std::slice::from_ref(&row), &caller, true, reviews)
            .await?
            .into_iter()
            .next()
            .ok_or_else(|| sql::storage("no view"))?;
        let include: Vec<String> = match p.get("include") {
            None => Vec::new(),
            Some(Value::Array(list))
                if list
                    .iter()
                    .all(|x| x.as_str().is_some_and(|s| INCLUDES.contains(&s))) =>
            {
                list.iter()
                    .filter_map(|x| x.as_str().map(str::to_owned))
                    .collect()
            }
            Some(_) => {
                return Err(invalid(format!(
                    "include is a list of {}",
                    INCLUDES.join(", ")
                )));
            }
        };
        let mut principals: Vec<String> = [&first.owner, &first.agent]
            .into_iter()
            .flatten()
            .cloned()
            .chain([first.creator.clone()])
            .chain(first.members.clone().unwrap_or_default())
            .collect();
        review_principals(&first, &mut principals);
        let Value::Object(mut view) = to_json(&first)? else {
            return Err(sql::storage("an item view is not an object"));
        };
        for inc in include {
            if inc == "children" {
                let mut q = Params::new();
                if reviews {
                    q.insert("reviews".into(), Value::Bool(true));
                }
                q.insert("space".into(), Value::from(space.row.id.clone()));
                q.insert(
                    "filter".into(),
                    json!({"field": "parent", "op": "eq", "value": item.id}),
                );
                q.insert("sort".into(), json!([{"field": "rank", "dir": "asc"}]));
                let page = self.items(ctx, &q).await?;
                for c in page["items"].as_array().into_iter().flatten() {
                    for k in ["owner", "agent"] {
                        if let Some(s) = c[k].as_str() {
                            principals.push(s.to_owned());
                        }
                    }
                    for k in ["reviewer", "requested_by"] {
                        if let Some(s) = c["review"]["latest"][k].as_str() {
                            principals.push(s.to_owned());
                        }
                    }
                }
                view.insert("children".into(), page);
                continue;
            }
            let kind = match inc.as_str() {
                "comments" => Some("comment"),
                "relations" => Some("relation"),
                "links" => Some("link"),
                "updates" => Some("update"),
                _ => None,
            };
            if let Some(kind) = kind {
                let mut q = Params::new();
                q.insert("type".into(), Value::from(kind));
                q.insert("item".into(), Value::from(item.id.clone()));
                let page = self.records(ctx, &q).await?;
                for rec in page["records"].as_array().into_iter().flatten() {
                    let who = match &rec["author"] {
                        Value::Null => &rec["created_by"],
                        a => a,
                    };
                    if let Some(s) = who.as_str() {
                        principals.push(s.to_owned());
                    }
                }
                view.insert(
                    inc,
                    json!({"records": page["records"], "cursor": page["cursor"]}),
                );
            } else {
                let mut q = Params::new();
                q.insert("space".into(), Value::from(space.row.id.clone()));
                q.insert("item".into(), Value::from(item.id.clone()));
                let page = self.events_list(ctx, &q).await?;
                for e in page["events"].as_array().into_iter().flatten() {
                    if let Some(s) = e["actor"].as_str() {
                        principals.push(s.to_owned());
                    }
                }
                view.insert(
                    "events".into(),
                    json!({"events": page["events"], "cursor": page["cursor"]}),
                );
            }
        }
        let principals = self.principal_map(principals).await?;
        view.insert("principals".into(), to_json(&principals)?);
        Ok(Value::Object(view))
    }

    pub(crate) fn items<'b>(
        &'b self,
        ctx: &'b mut Ctx,
        p: &'b Params,
    ) -> BoxFuture<'b, Res<Value>> {
        Box::pin(self.items_now(ctx, p))
    }

    async fn items_now(&self, ctx: &mut Ctx, p: &Params) -> Res<Value> {
        let mut spaces: Vec<(Space, ObjRole)> = if let Some(s) = p.get("space") {
            vec![self.space(ctx, s).await?]
        } else if let Some(list) = p.get("spaces") {
            let Value::Array(list) = list.clone() else {
                return Err(invalid("spaces is a list of at most 64 spaces"));
            };
            if list.len() > 64 {
                return Err(invalid("spaces is a list of at most 64 spaces"));
            }
            let mut out = Vec::with_capacity(list.len());
            for s in &list {
                out.push(self.space(ctx, s).await?);
            }
            out
        } else {
            let caller = ctx.caller.clone();
            self.visible_spaces(&caller, false).await?
        };
        let max = self.limits.obj_page_max;
        let limit = page_limit(p.get("limit"), (max as f64).min(50.0), max)
            .ok_or_else(|| invalid(format!("limit is 1 to {max}")))?;
        if spaces.is_empty() {
            return Ok(json!({"items": [], "cursor": null, "total": 0, "principals": {}}));
        }
        for (s, _) in &spaces {
            self.maintain(ctx, s).await?;
        }
        let nodes = self.limits.obj_filter_nodes as usize;
        let mut filters: Vec<ObjFilter> = Vec::new();
        let mut q = match p.get("q") {
            None => String::new(),
            Some(Value::String(s)) => s.clone(),
            Some(_) => return Err(invalid("q is a string")),
        };
        let mut view_sort: Option<Value> = None;
        let mut decisions = false;
        if let Some(view) = p.get("view") {
            match view.as_str() {
                Some("my") => filters.push(filter_of(json!({"and": [
                    {"or": [
                        {"field": "owner", "op": "eq", "value": "me"},
                        {"field": "agent", "op": "eq", "value": ctx.caller.principal},
                    ]},
                    {"field": "state_category", "op": "nin", "value": ["completed", "canceled"]},
                ]}))?),
                Some("my_agents") => filters.push(filter_of(
                    json!({"field": "agent", "op": "in", "value": ["$my_agents"]}),
                )?),
                Some("decisions") => decisions = true,
                Some(s) if !s.starts_with("viw_") && !BUILTIN_VIEWS.contains(&s) => {
                    return Err(invalid("view is a view id, my, my_agents or decisions"));
                }
                _ => {
                    let v = self.record_row(ctx, ObjRecordType::View, view).await?;
                    if let Some(own) = &v.space {
                        spaces.retain(|(s, _)| &s.row.id == own);
                        if spaces.is_empty() {
                            return Ok(
                                json!({"items": [], "cursor": null, "total": 0, "principals": {}}),
                            );
                        }
                    }
                    let data = json_stored(Some(&v.data), json!({"filter": null, "sort": []}))?;
                    if let Some(f) = data.get("filter").filter(|f| truthy(f)) {
                        filters.push(check_filter(f, nodes)?);
                    }
                    if let Some(dq) = data.get("q").filter(|x| truthy(x)) {
                        q = join_q(&q, &js_string(dq));
                    }
                    view_sort = match data.get("sort") {
                        Some(Value::Array(a)) if !a.is_empty() => Some(Value::Array(a.clone())),
                        Some(Value::String(s)) if !s.is_empty() => Some(Value::from(s.clone())),
                        _ => None,
                    };
                }
            }
        }
        match p.get("filter") {
            Some(Value::String(text)) => {
                let parsed = parse_obj_query(text)?;
                if let Some(f) = parsed.filter {
                    filters.push(check_filter(&to_json(&f)?, nodes)?);
                }
                q = join_q(&q, &parsed.q);
            }
            None | Some(Value::Null) => {}
            Some(f) => filters.push(check_filter(f, nodes)?),
        }
        for filter in &filters {
            review::check_review_filter(filter, self.reviews_enabled())?;
        }
        let d = self.sql().dialect();
        let list: Vec<Space> = spaces.iter().map(|(s, _)| s.clone()).collect();
        let space_ids: Vec<&str> = list.iter().map(|s| s.row.id.as_str()).collect();
        let single = list.len() == 1;
        let mut where_: Vec<String> = vec![if single {
            "i.space = ?".into()
        } else {
            "i.space IN (SELECT value FROM json_each(?))".into()
        }];
        let mut args: Vec<SqlValue> = vec![if single {
            SqlValue::from(space_ids[0])
        } else {
            SqlValue::json_list(&space_ids)
        }];
        let mentions_archived = filters.iter().any(|f| names_field(f, "archived"));
        if p.get("include_archived") != Some(&Value::Bool(true)) && !mentions_archived {
            where_.push("i.archived_at IS NULL".into());
        }
        {
            let mut c = Compiler::new(self, ctx, &list);
            for f in &filters {
                let sql = c.filter(f).await?;
                where_.push(sql);
            }
            args.extend(c.args);
        }
        let mut sort_keys: Vec<SortKey> = Vec::new();
        let reviews = p.get("reviews") == Some(&Value::Bool(true));
        let peer_reviews = decisions && reviews;
        if decisions {
            let me = SqlValue::from(&ctx.caller.principal);
            let (nh_sql, nh_args) = needs_human(&list, d);
            let mut gargs = Vec::new();
            let (admit, rank) = if peer_reviews {
                args.push(me.clone());
                gargs.push(me.clone());
                (
                    format!("{PEER_REVIEW} OR "),
                    format!("WHEN {PEER_REVIEW} THEN 0 "),
                )
            } else {
                (String::new(), String::new())
            };
            let grp = format!(
                "(CASE {rank}WHEN i.owner = ? AND {nh_sql} THEN 1
        WHEN i.owner = ? AND EXISTS (SELECT 1 FROM obj_relations r JOIN obj_items s ON s.id = r.src WHERE r.dst = i.id AND r.type = 'blocks' AND r.removed_at IS NULL
          AND s.state_cat NOT IN ('completed', 'canceled') AND s.agent IS NULL AND s.archived_at IS NULL) THEN 2
        WHEN EXISTS (SELECT 1 FROM obj_notifs n WHERE n.principal = ? AND n.item = i.id AND n.reason IN ('mention', 'review') AND n.read_at IS NULL AND n.archived_at IS NULL) THEN 3
        WHEN i.owner = ? AND i.agent IS NULL AND i.state_cat = 'started' THEN 4 END)"
            );
            gargs.push(me.clone());
            gargs.extend(nh_args);
            gargs.extend([me.clone(), me.clone(), me.clone()]);
            where_.push(format!("({admit}i.owner = ? OR i.id IN (SELECT item FROM obj_notifs WHERE principal = ? AND reason IN ('mention', 'review') AND read_at IS NULL AND archived_at IS NULL))"));
            where_.push(format!(
                "{grp} IS NOT NULL AND i.state_cat NOT IN ('completed', 'canceled') AND i.archived_at IS NULL"
            ));
            args.extend([me.clone(), me]);
            args.extend(gargs.iter().cloned());
            sort_keys.push(key(grp, ObjSortDir::Asc, gargs));
            sort_keys.push(key("i.prio_rank", ObjSortDir::Asc, vec![]));
            sort_keys.push(key(flag(d, "i.due IS NULL"), ObjSortDir::Asc, vec![]));
            sort_keys.push(key("IFNULL(i.due, '')", ObjSortDir::Asc, vec![]));
            sort_keys.push(key("i.updated_at", ObjSortDir::Asc, vec![]));
        }
        let tokens = query_tokens(&q);
        let qt = js_trim(&q);
        let upper = qt.to_uppercase();
        let exact: Option<String> = if !qt.is_empty() && is_short_id(&upper) {
            self.by_short_id(&upper).await?.map(|r| r.id)
        } else if is_digits(qt, 9) && single {
            let n: i64 = qt.parse().unwrap_or_default();
            sql::one(
                self.sql(),
                "SELECT id FROM obj_items WHERE space = ? AND number = ?",
                &sql_args![space_ids[0], n],
            )
            .await?
            .map(|r| r.str("id"))
            .transpose()?
        } else {
            None
        };
        if !tokens.is_empty() || exact.is_some() {
            let term_conds: Vec<&str> = tokens
                .iter()
                .map(|_| "i.id IN (SELECT item FROM obj_terms WHERE space IN (SELECT value FROM json_each(?)) AND term >= ? AND term < ?)")
                .collect();
            let all_spaces = SqlValue::json_list(&space_ids);
            let match_sql = if term_conds.is_empty() {
                constant(d, false).to_owned()
            } else {
                term_conds.join(" AND ")
            };
            where_.push(if exact.is_some() {
                format!("(i.id = ? OR ({match_sql}))")
            } else {
                format!("({match_sql})")
            });
            if let Some(id) = &exact {
                args.push(SqlValue::from(id));
            }
            for t in &tokens {
                args.extend([
                    all_spaces.clone(),
                    SqlValue::from(t),
                    SqlValue::from(prefix_end(t)),
                ]);
            }
            let view_sorts = view_sort
                .as_ref()
                .is_some_and(|v| v.as_array().is_some_and(|a| !a.is_empty()));
            if !p.get("sort").is_some_and(truthy) && !view_sorts && !decisions {
                let in_title: Vec<&str> = tokens
                    .iter()
                    .map(|_| "EXISTS (SELECT 1 FROM obj_terms t WHERE t.space = i.space AND t.item = i.id AND t.title = 1 AND t.term >= ? AND t.term < ?)")
                    .collect();
                let exact_part = match (&exact, d) {
                    (None, _) => "0".to_owned(),
                    (Some(_), Dialect::Sqlite) => "(i.id = ?) * 2".to_owned(),
                    (Some(_), Dialect::Postgres) => {
                        "(CASE WHEN i.id = ? THEN 2 ELSE 0 END)".to_owned()
                    }
                };
                let title_part = if in_title.is_empty() {
                    "0".to_owned()
                } else {
                    flag(d, &in_title.join(" AND "))
                };
                let mut key_args: Vec<SqlValue> = exact.iter().map(SqlValue::from).collect();
                for t in &tokens {
                    key_args.extend([SqlValue::from(t), SqlValue::from(prefix_end(t))]);
                }
                sort_keys.push(key(
                    format!("({exact_part} + {title_part})"),
                    ObjSortDir::Desc,
                    key_args,
                ));
            }
        }
        let sort_in = match p.get("sort") {
            Some(v) if !v.is_null() => v.clone(),
            _ => view_sort.unwrap_or(Value::Null),
        };
        let sorts = check_sort(&sort_in)?;
        if sort_keys.is_empty() || !sorts.is_empty() {
            let list_sorts = if sorts.is_empty() {
                vec![ObjSort {
                    field: "updated_at".into(),
                    dir: ObjSortDir::Desc,
                }]
            } else {
                sorts
            };
            for s in &list_sorts {
                sort_keys.extend(sort_exprs(s, &list, d));
            }
        } else if !decisions {
            sort_keys.push(key("i.updated_at", ObjSortDir::Desc, vec![]));
        }
        let last_dir = sort_keys.last().map_or(ObjSortDir::Asc, |k| k.dir);
        sort_keys.push(key("i.id", last_dir, vec![]));
        let base_where = where_.join(" AND ");
        let mut total = Value::Null;
        if p.get("count") == Some(&Value::Bool(true)) {
            let alias = match d {
                Dialect::Sqlite => "",
                Dialect::Postgres => " AS c",
            };
            let n = sql::one(
                self.sql(),
                &format!(
                    "SELECT COUNT(*) AS n FROM (SELECT 1 FROM obj_items i WHERE {base_where} LIMIT 10001){alias}"
                ),
                &args,
            )
            .await?
            .ok_or_else(|| sql::storage("no count"))?
            .int("n")?;
            if n <= 10000 {
                total = Value::from(n);
            }
        }
        let mut page_where = vec![base_where];
        let mut page_args = args.clone();
        if let Some(cursor) = p.get("cursor").filter(|c| !c.is_null()) {
            let mut raw = decode_cursor(cursor, sort_keys.len() + usize::from(peer_reviews))?;
            let tagged =
                raw.last().and_then(Value::as_str) == Some(ObjDecisionReason::PeerReview.as_str());
            if decisions && tagged != peer_reviews {
                return Err(invalid("invalid review cursor"));
            }
            if peer_reviews {
                raw.pop();
            }
            let typed = raw.iter().zip(&sort_keys).all(|(v, k)| {
                v.is_null()
                    || if text_key(&k.expr) {
                        v.is_string()
                    } else {
                        v.is_number()
                    }
            });
            if !typed {
                return Err(invalid(
                    "unknown or expired cursor: list again from the start",
                ));
            }
            let values = raw.iter().map(cursor_arg).collect::<Res<Vec<_>>>()?;
            let mut ors = Vec::with_capacity(sort_keys.len());
            for (k, sk) in sort_keys.iter().enumerate() {
                let mut parts = Vec::with_capacity(k + 1);
                for (prev, value) in sort_keys[..k].iter().zip(&values) {
                    parts.push(format!("{} = ?", prev.expr));
                    page_args.extend(prev.args.iter().cloned());
                    page_args.push(value.clone());
                }
                let op = if sk.dir == ObjSortDir::Asc { ">" } else { "<" };
                parts.push(format!("{} {op} ?", sk.expr));
                page_args.extend(sk.args.iter().cloned());
                page_args.push(values[k].clone());
                ors.push(format!("({})", parts.join(" AND ")));
            }
            page_where.push(format!("({})", ors.join(" OR ")));
        }
        let select = sort_keys
            .iter()
            .enumerate()
            .map(|(i, k)| format!("{} AS k{i}", k.expr))
            .collect::<Vec<_>>()
            .join(", ");
        let order = sort_keys
            .iter()
            .map(|k| format!("{} {}", k.expr, k.dir.as_str().to_uppercase()))
            .collect::<Vec<_>>()
            .join(", ");
        let order_args: Vec<SqlValue> = sort_keys.iter().flat_map(|k| k.args.clone()).collect();
        let mut all_args = order_args.clone();
        all_args.extend(page_args);
        all_args.extend(order_args);
        all_args.push(SqlValue::Int(limit as i64 + 1));
        let rows = self
            .sql()
            .all(
                &format!(
                    "SELECT i.*, {select} FROM obj_items i WHERE {} ORDER BY {order} LIMIT ?",
                    page_where.join(" AND ")
                ),
                &all_args,
            )
            .await?;
        let more = rows.len() > limit;
        let page = &rows[..rows.len().min(limit)];
        let items = page
            .iter()
            .map(ItemRow::from_row)
            .collect::<Res<Vec<_>>>()?;
        let body =
            matches!(p.get("fields"), Some(Value::Array(f)) if f.contains(&Value::from("body")));
        let caller = ctx.caller.clone();
        let mut views = self
            .views_with_reviews(&items, &caller, body, reviews)
            .await?;
        if decisions {
            const REASONS: [ObjDecisionReason; 5] = [
                ObjDecisionReason::PeerReview,
                ObjDecisionReason::Review,
                ObjDecisionReason::Blocked,
                ObjDecisionReason::Mention,
                ObjDecisionReason::Unassigned,
            ];
            for (v, r) in views.iter_mut().zip(page) {
                let reason = REASONS
                    .get(r.int("k0")? as usize)
                    .copied()
                    .unwrap_or(ObjDecisionReason::Review);
                v.decision_reason = Some(reason);
            }
        }
        let mut principals = Vec::new();
        for v in &views {
            principals.extend(v.owner.iter().cloned());
            principals.extend(v.agent.iter().cloned());
            principals.push(v.creator.clone());
            review_principals(v, &mut principals);
        }
        let cursor = match page.last() {
            Some(last) if more => {
                let mut values = (0..sort_keys.len())
                    .map(|i| sql_json(last.get(&format!("k{i}"))))
                    .collect::<Vec<_>>();
                if peer_reviews {
                    values.push(Value::from(ObjDecisionReason::PeerReview.as_str()));
                }
                Value::from(encode_cursor(&values))
            }
            _ => Value::Null,
        };
        let principals = self.principal_map(principals).await?;
        Ok(json!({
            "items": to_json(&views)?,
            "cursor": cursor,
            "total": total,
            "principals": to_json(&principals)?,
        }))
    }

    /// For the compiler: the rows behind a filter value.
    pub(crate) fn resolve_for<'b>(
        &'b self,
        ctx: &'b mut Ctx,
        field: &'b str,
        v: Option<&'b Value>,
        spaces: &'b [Space],
    ) -> BoxFuture<'b, Res<Resolved>> {
        Box::pin(self.resolve_for_now(ctx, field, v, spaces))
    }

    async fn resolve_for_now(
        &self,
        ctx: &mut Ctx,
        field: &str,
        v: Option<&Value>,
        spaces: &[Space],
    ) -> Res<Resolved> {
        if field == "labels" {
            let Some(Value::String(name)) = v else {
                return Err(invalid("a label is an id or a name"));
            };
            let mut ids = Vec::new();
            for s in spaces {
                match self.label_id(s, &Value::from(name.as_str())).await {
                    Ok(id) => ids.push(id),
                    Err(e) if sql::is_storage(&e) => return Err(e),
                    Err(_) => {}
                }
            }
            return Ok(Resolved {
                ids,
                ..Default::default()
            });
        }
        if field == "cycle" {
            let which = v.and_then(Value::as_str);
            if let Some(which @ ("current" | "next" | "previous")) = which {
                let mut ids = Vec::new();
                for s in spaces {
                    let today = today_in(&s.row.timezone, self.host.now())?;
                    let mut cycles: Vec<(String, String, String)> = self
                        .sql()
                        .all(
                            "SELECT * FROM obj_records WHERE space = ? AND type = 'cycle' AND archived_at IS NULL",
                            &sql_args![&s.row.id],
                        )
                        .await?
                        .iter()
                        .map(|row| {
                            let r = RecordRow::from_row(row)?;
                            let data = r.data()?;
                            let date = |k: &str| data[k].as_str().unwrap_or_default().to_owned();
                            Ok((r.id.clone(), date("starts_on"), date("ends_on")))
                        })
                        .collect::<Res<_>>()?;
                    cycles.sort_by(|a, b| a.1.cmp(&b.1));
                    let hit = match which {
                        "current" => cycles.iter().find(|c| c.1 <= today && today <= c.2),
                        "next" => cycles.iter().find(|c| c.1 > today),
                        _ => cycles.iter().rev().find(|c| c.2 < today),
                    };
                    if let Some(c) = hit {
                        ids.push(c.0.clone());
                    }
                }
                return Ok(Resolved {
                    ids,
                    ..Default::default()
                });
            }
            return Ok(Resolved {
                ids: vec![v.map_or_else(|| "undefined".to_owned(), js_string)],
                ..Default::default()
            });
        }
        let v = v.unwrap_or(&Value::Null);
        if field == "space" {
            let (space, _) = self.space(ctx, v).await?;
            return Ok(Resolved {
                ids: vec![space.row.id],
                ..Default::default()
            });
        }
        let Found { item, .. } = self.item(ctx, v, field).await?;
        Ok(Resolved {
            ids: vec![item.id],
            path: Some(item.path),
            size: Some(item.r_issues),
        })
    }

    pub(crate) async fn my_agents(&self, caller: &ObjCaller) -> MyAgents {
        self.host.my_agents(caller).await
    }

    pub(crate) async fn principal_for(&self, ctx: &mut Ctx, v: &Value) -> Res<String> {
        self.principal_input(ctx, Some(v), "filter").await
    }
}

fn filter_of(v: Value) -> Res<ObjFilter> {
    serde_json::from_value(v).map_err(sql::storage)
}

/// The states that need a human, per space, as SQL over `obj_items i`.
/// Whether a filter has a condition on `field`.
fn names_field(f: &ObjFilter, field: &str) -> bool {
    match f {
        ObjFilter::And { and } => and.iter().any(|x| names_field(x, field)),
        ObjFilter::Or { or } => or.iter().any(|x| names_field(x, field)),
        ObjFilter::Not { not } => names_field(not, field),
        ObjFilter::Cond(c) => c.field == field,
    }
}

fn needs_human(spaces: &[Space], d: Dialect) -> (String, Vec<SqlValue>) {
    let mut parts = Vec::new();
    let mut args = Vec::new();
    for s in spaces {
        let ids: Vec<&str> =
            s.st.iter()
                .filter(|x| x.needs_human)
                .map(|x| x.id.as_str())
                .collect();
        parts.push("(i.space = ? AND i.state IN (SELECT value FROM json_each(?)))");
        args.push(SqlValue::from(&s.row.id));
        args.push(SqlValue::json_list(&ids));
    }
    let sql = if parts.is_empty() {
        constant(d, false).to_owned()
    } else {
        format!("(i.state IS NOT NULL AND ({}))", parts.join(" OR "))
    };
    (sql, args)
}

#[derive(Clone, Copy)]
enum Conv<'f> {
    Str,
    Reviewer,
    Priority,
    PrioRank,
    Estimate,
    Date,
    Time,
    Principal(&'f str),
    Resolve(&'f str),
    Space,
}

/// Compiles a filter to SQL over `obj_items i`.
struct Compiler<'a> {
    obj: &'a Objectives,
    ctx: &'a mut Ctx,
    spaces: &'a [Space],
    args: Vec<SqlValue>,
    dialect: Dialect,
    /// the one instant every relative condition of the filter is measured from
    now: i64,
    /// the time zone relative dates resolve in while a condition is compiled for the spaces of one zone
    zone: Option<String>,
}

fn is_list_op(op: ObjOp) -> bool {
    matches!(op, ObjOp::In | ObjOp::Nin | ObjOp::HasAny | ObjOp::HasAll)
}

/// A condition's values: its list for a list op, else its one value (`None` when absent).
fn list(c: &ObjCond) -> Vec<Option<Value>> {
    match (&c.value, is_list_op(c.op)) {
        (Some(Value::Array(a)), true) => a.iter().cloned().map(Some).collect(),
        (v, _) => vec![v.clone()],
    }
}

/// A missing value where TS would stringify `undefined`.
fn or_undefined(v: Option<&Value>) -> Value {
    v.cloned().unwrap_or_else(|| Value::from("undefined"))
}

impl<'a> Compiler<'a> {
    /// An item's external entries: `eq`/`in` by `<system>:<id>`, `has` a system, `null`/`not_null` any; `key` is the ext_key.
    fn external(&mut self, c: &ObjCond) -> Res<String> {
        use super::external::{external_value, system_ok};
        let dialect = self.dialect;
        let mut matches = |values: Vec<Option<Value>>| -> Res<String> {
            let mut keys = Vec::new();
            let mut others = Vec::new();
            for v in &values {
                let Some((system, id)) = external_value(v.as_ref()) else {
                    return Err(invalid("external takes <system>:<id>"));
                };
                if system == "key" {
                    keys.push(format!("key:{id}"));
                } else {
                    others.push(format!("{system}:{id}"));
                }
            }
            let mut parts = Vec::new();
            if !keys.is_empty() {
                self.args.push(SqlValue::json_list(&keys));
                parts.push(
                    "(i.ext_key IS NOT NULL AND i.ext_key IN (SELECT substr(value, 5) FROM json_each(?)))",
                );
            }
            if !others.is_empty() {
                self.args.push(SqlValue::json_list(&others));
                parts.push(match dialect {
                    Dialect::Sqlite => "i.id IN (SELECT x.target FROM json_each(?) v JOIN obj_external x ON x.system = substr(v.value, 1, instr(v.value, ':') - 1) AND x.ext_id = substr(v.value, instr(v.value, ':') + 1) WHERE x.kind = 'item')",
                    Dialect::Postgres => "i.id IN (SELECT x.target FROM json_each(?) v JOIN obj_external x ON x.system = split_part(v.value, ':', 1) AND x.ext_id = substr(v.value, strpos(v.value, ':') + 1) WHERE x.kind = 'item')",
                });
            }
            Ok(if parts.is_empty() {
                constant(dialect, false).to_owned()
            } else {
                format!("({})", parts.join(" OR "))
            })
        };
        let any = "(i.ext_key IS NOT NULL OR EXISTS (SELECT 1 FROM obj_external x WHERE x.target = i.id AND x.kind = 'item'))";
        match c.op {
            ObjOp::Eq | ObjOp::In => matches(list(c)),
            ObjOp::Neq | ObjOp::Nin => Ok(format!("NOT {}", matches(list(c))?)),
            ObjOp::Has => {
                let Some(system) = c
                    .value
                    .as_ref()
                    .and_then(Value::as_str)
                    .filter(|s| system_ok(s))
                else {
                    return Err(invalid("external has a system name"));
                };
                if system == "key" {
                    return Ok("i.ext_key IS NOT NULL".into());
                }
                self.args.push(system.into());
                Ok("EXISTS (SELECT 1 FROM obj_external x WHERE x.target = i.id AND x.kind = 'item' AND x.system = ?)".into())
            }
            ObjOp::Null => Ok(format!("NOT {any}")),
            ObjOp::NotNull => Ok(any.to_owned()),
            op => Err(invalid(format!("external takes no {op}"))),
        }
    }

    fn new(obj: &'a Objectives, ctx: &'a mut Ctx, spaces: &'a [Space]) -> Self {
        Self {
            obj,
            ctx,
            spaces,
            args: Vec::new(),
            dialect: obj.sql().dialect(),
            now: obj.host.now(),
            zone: None,
        }
    }

    fn tz(&self) -> &str {
        match (&self.zone, self.spaces) {
            (Some(zone), _) => zone,
            (None, [one]) => &one.row.timezone,
            _ => "UTC",
        }
    }

    fn filter<'b>(&'b mut self, f: &'b ObjFilter) -> BoxFuture<'b, Res<String>> {
        Box::pin(async move {
            match f {
                ObjFilter::And { and } => {
                    if and.is_empty() {
                        return Ok(constant(self.dialect, true).to_owned());
                    }
                    let mut parts = Vec::with_capacity(and.len());
                    for x in and {
                        parts.push(self.filter(x).await?);
                    }
                    Ok(format!("({})", parts.join(" AND ")))
                }
                ObjFilter::Or { or } => {
                    if or.is_empty() {
                        return Ok(constant(self.dialect, false).to_owned());
                    }
                    let mut parts = Vec::with_capacity(or.len());
                    for x in or {
                        parts.push(self.filter(x).await?);
                    }
                    Ok(format!("({})", parts.join(" OR ")))
                }
                ObjFilter::Not { not } => Ok(format!(
                    "NOT COALESCE({}, {})",
                    self.filter(not).await?,
                    constant(self.dialect, false)
                )),
                ObjFilter::Cond(c) => self.cond(c).await,
            }
        })
    }

    async fn conv(&mut self, conv: Conv<'_>, v: Option<&Value>, now: i64) -> Res<SqlValue> {
        Ok(match conv {
            Conv::Str => SqlValue::Text(js_string(&or_undefined(v))),
            Conv::Reviewer => match v {
                Some(Value::Null) => SqlValue::from(""),
                Some(Value::String(s)) if s == "me" => SqlValue::from(&self.ctx.caller.principal),
                Some(Value::String(s)) => SqlValue::from(s),
                _ => return Err(invalid("invalid reviewer filter value")),
            },
            Conv::Priority => SqlValue::Int(priority_of(&or_undefined(v))?),
            Conv::PrioRank => SqlValue::Int(prio_rank(priority_of(&or_undefined(v))?)),
            Conv::Estimate => match v {
                Some(n @ Value::Number(_)) => number_arg(n),
                _ => return Err(invalid("estimate takes a number")),
            },
            Conv::Date => {
                let tz = self.tz().to_owned();
                SqlValue::Text(date_value(&or_undefined(v), &tz, now)?)
            }
            Conv::Time => SqlValue::Int(time_value(&or_undefined(v), now)?),
            Conv::Principal(field) => self.principal(field, v).await?,
            Conv::Resolve(field) => {
                if v == Some(&Value::Null) {
                    SqlValue::Null
                } else {
                    self.resolve(field, v).await?
                }
            }
            Conv::Space => self.resolve("space", v).await?,
        })
    }

    async fn resolve(&mut self, field: &str, v: Option<&Value>) -> Res<SqlValue> {
        let r = self
            .obj
            .resolve_for(self.ctx, field, v, self.spaces)
            .await?;
        Ok(r.ids.into_iter().next().into())
    }

    async fn scalar(&mut self, col: &str, c: &ObjCond, conv: Conv<'_>, now: i64) -> Res<String> {
        let v = c.value.as_ref();
        Ok(match c.op {
            ObjOp::Null => format!("{col} IS NULL"),
            ObjOp::NotNull => format!("{col} IS NOT NULL"),
            ObjOp::Eq | ObjOp::Has => {
                if v == Some(&Value::Null) {
                    return Ok(format!("{col} IS NULL"));
                }
                let x = self.conv(conv, v, now).await?;
                self.args.push(x);
                format!("{col} = ?")
            }
            ObjOp::Neq => {
                if v == Some(&Value::Null) {
                    return Ok(format!("{col} IS NOT NULL"));
                }
                let x = self.conv(conv, v, now).await?;
                self.args.push(x);
                format!("({col} IS NULL OR {col} != ?)")
            }
            ObjOp::In | ObjOp::HasAny | ObjOp::Nin => {
                let mut values = Vec::new();
                for x in list(c) {
                    values.push(self.conv(conv, x.as_ref(), now).await?);
                }
                self.args.push(json_list_of(&values));
                let value = match (self.dialect, conv) {
                    (Dialect::Postgres, Conv::Priority | Conv::PrioRank | Conv::Time) => {
                        "value::bigint"
                    }
                    (Dialect::Postgres, Conv::Estimate) => "value::double precision",
                    _ => "value",
                };
                if c.op == ObjOp::Nin {
                    format!("({col} IS NULL OR {col} NOT IN (SELECT {value} FROM json_each(?)))")
                } else {
                    format!("{col} IN (SELECT {value} FROM json_each(?))")
                }
            }
            ObjOp::Lt | ObjOp::Lte | ObjOp::Gt | ObjOp::Gte => {
                let x = self.conv(conv, v, now).await?;
                self.args.push(x);
                let sym = match c.op {
                    ObjOp::Lt => "<",
                    ObjOp::Lte => "<=",
                    ObjOp::Gt => ">",
                    _ => ">=",
                };
                format!("{col} {sym} ?")
            }
            _ => return Err(invalid(format!("{} takes no {}", c.field, c.op))),
        })
    }

    fn bool(c: &ObjCond, sql: &str) -> String {
        let want = match c.op {
            ObjOp::Neq => c.value != Some(Value::Bool(true)),
            ObjOp::Eq => c.value != Some(Value::Bool(false)),
            op => op == ObjOp::NotNull,
        };
        if want {
            sql.to_owned()
        } else {
            format!("NOT {sql}")
        }
    }

    async fn principal(&mut self, field: &str, v: Option<&Value>) -> Res<SqlValue> {
        match v {
            Some(Value::String(s)) if s == "me" => Ok(SqlValue::from(&self.ctx.caller.principal)),
            Some(text @ Value::String(s)) => match self.obj.principal_for(self.ctx, text).await {
                Ok(id) => Ok(SqlValue::from(id)),
                Err(e) if sql::is_storage(&e) => Err(e),
                Err(_) => Ok(SqlValue::from(format!("unknown:{s}"))),
            },
            _ => Err(invalid(format!("{field} takes a principal"))),
        }
    }

    async fn review_cond(&mut self, c: &ObjCond) -> Res<String> {
        let state = c.field == "review";
        let field = if state { "state" } else { "reviewer" };
        let col = format!(
            "(SELECT r.{field} FROM obj_review_items p JOIN obj_reviews r ON r.id = p.latest_id
              WHERE p.item = i.id AND (r.used_version IS NULL OR i.state_cat = 'completed'))"
        );
        let (expr, conv) = if state {
            (format!("IFNULL({col}, 'none')"), Conv::Str)
        } else if matches!(c.op, ObjOp::Null | ObjOp::NotNull) || c.value == Some(Value::Null) {
            (col, Conv::Reviewer)
        } else {
            (format!("IFNULL({col}, '')"), Conv::Reviewer)
        };
        self.scalar(&expr, c, conv, self.now).await
    }

    async fn cond(&mut self, c: &ObjCond) -> Res<String> {
        let now = self.now;
        let field = c.field.as_str();
        match field {
            "kind" | "state" | "status" | "state_category" => {
                let col = if field == "state_category" {
                    "state_cat"
                } else {
                    field
                };
                self.scalar(&format!("i.{col}"), c, Conv::Str, now).await
            }
            "priority" => {
                if matches!(c.op, ObjOp::Lt | ObjOp::Lte | ObjOp::Gt | ObjOp::Gte) {
                    self.scalar("i.prio_rank", c, Conv::PrioRank, now).await
                } else {
                    self.scalar("i.priority", c, Conv::Priority, now).await
                }
            }
            "estimate" => self.scalar("i.estimate", c, Conv::Estimate, now).await,
            "due" | "start_on" | "target_on" => {
                let col = format!("i.{field}");
                let spaces = self.spaces;
                let values = list(c);
                let mut groups: indexmap::IndexMap<Vec<String>, (&str, Vec<&str>)> =
                    indexmap::IndexMap::new();
                let mut plain = None;
                for s in spaces {
                    let zone = s.row.timezone.as_str();
                    let key = values
                        .iter()
                        .map(|v| date_value(&or_undefined(v.as_ref()), zone, now))
                        .collect::<Res<Vec<String>>>();
                    let Ok(key) = key else {
                        plain = Some(zone);
                        break;
                    };
                    groups
                        .entry(key)
                        .or_insert_with(|| (zone, Vec::new()))
                        .1
                        .push(s.row.id.as_str());
                }
                if plain.is_some() || groups.len() < 2 {
                    self.zone = plain
                        .or_else(|| groups.first().map(|(_, (zone, _))| *zone))
                        .map(str::to_owned);
                    let cond = self.scalar(&col, c, Conv::Date, now).await;
                    self.zone = None;
                    return cond;
                }
                let mut parts = Vec::with_capacity(groups.len());
                for (zone, ids) in groups.into_values() {
                    self.args.push(SqlValue::json_list(&ids));
                    self.zone = Some(zone.to_owned());
                    let cond = self.scalar(&col, c, Conv::Date, now).await;
                    self.zone = None;
                    parts.push(format!(
                        "(i.space IN (SELECT value FROM json_each(?)) AND {})",
                        cond?
                    ));
                }
                Ok(format!("({})", parts.join(" OR ")))
            }
            "created_at" | "updated_at" | "completed_at" => {
                self.scalar(&format!("i.{field}"), c, Conv::Time, now).await
            }
            "review" | "reviewer" => self.review_cond(c).await,
            "owner" | "creator" => {
                self.scalar(&format!("i.{field}"), c, Conv::Principal(field), now)
                    .await
            }
            "agent" => self.agent(c, now).await,
            "labels" => self.labels(c).await,
            "members" => self.members(c).await,
            "project" | "parent" | "item" => {
                let col = if field == "item" {
                    "i.id".to_owned()
                } else {
                    format!("i.{field}")
                };
                if matches!(c.op, ObjOp::Null | ObjOp::NotNull) {
                    return self.scalar(&col, c, Conv::Str, now).await;
                }
                if c.op == ObjOp::Under {
                    let refs: Vec<Option<Value>> = list(c)
                        .into_iter()
                        .filter(|v| v.as_ref() != Some(&Value::Null))
                        .collect();
                    let mut parts = Vec::with_capacity(refs.len());
                    for v in &refs {
                        let r = self
                            .obj
                            .resolve_for(self.ctx, field, v.as_ref(), self.spaces)
                            .await?;
                        let path = r.path.unwrap_or_default();
                        self.args.push(SqlValue::from(path.clone()));
                        self.args.push(SqlValue::from(format!("{path}\u{10ffff}")));
                        let scan = r.size.unwrap_or(0.0) > UNDER_INDEXED;
                        parts.push(match (scan, self.dialect) {
                            (true, Dialect::Sqlite) => "(+i.path >= ? AND +i.path < ?)",
                            _ => "(i.path >= ? AND i.path < ?)",
                        });
                    }
                    return Ok(if parts.is_empty() {
                        constant(self.dialect, false).to_owned()
                    } else {
                        format!("({})", parts.join(" OR "))
                    });
                }
                self.scalar(&col, c, Conv::Resolve(field), now).await
            }
            "initiative" => {
                let mut ids = Vec::new();
                for v in list(c) {
                    let r = self
                        .obj
                        .resolve_for(self.ctx, "item", v.as_ref(), self.spaces)
                        .await?;
                    ids.extend(r.ids.into_iter().next());
                }
                self.args.push(SqlValue::json_list(&ids));
                let sql = "EXISTS (SELECT 1 FROM obj_initiative_projects ip JOIN obj_items p ON p.id = ip.project
          WHERE ip.initiative IN (SELECT value FROM json_each(?)) AND i.path >= p.path AND i.path < p.path || '\u{10ffff}')";
                Ok(if matches!(c.op, ObjOp::Neq | ObjOp::Nin) {
                    format!("NOT {sql}")
                } else {
                    sql.to_owned()
                })
            }
            "cycle" => match c.op {
                ObjOp::Null | ObjOp::NotNull => self.scalar("i.cycle", c, Conv::Str, now).await,
                ObjOp::Eq | ObjOp::In | ObjOp::Neq | ObjOp::Nin => {
                    let mut ids = Vec::new();
                    for v in list(c) {
                        if v == Some(Value::Null) {
                            continue;
                        }
                        let r = self
                            .obj
                            .resolve_for(self.ctx, "cycle", v.as_ref(), self.spaces)
                            .await?;
                        ids.extend(r.ids);
                    }
                    let op = match c.op {
                        ObjOp::Eq => ObjOp::In,
                        ObjOp::Neq => ObjOp::Nin,
                        op => op,
                    };
                    let as_list = ObjCond {
                        field: c.field.clone(),
                        op,
                        value: Some(json!(ids)),
                    };
                    self.scalar("i.cycle", &as_list, Conv::Str, now).await
                }
                op => Err(invalid(format!("cycle takes no {op}"))),
            },
            "milestone" => self.scalar("i.milestone", c, Conv::Str, now).await,
            "ext_key" => self.scalar("i.ext_key", c, Conv::Str, now).await,
            "external" => self.external(c),
            "space" => self.scalar("i.space", c, Conv::Space, now).await,
            "archived" => Ok(Self::bool(c, "i.archived_at IS NOT NULL")),
            "subscribed" => {
                self.args.push(SqlValue::from(&self.ctx.caller.principal));
                Ok(Self::bool(
                    c,
                    "EXISTS (SELECT 1 FROM obj_subs s WHERE s.target = i.id AND s.principal = ?)",
                ))
            }
            "blocked" => Ok(Self::bool(
                c,
                "EXISTS (SELECT 1 FROM obj_relations r JOIN obj_items s ON s.id = r.src WHERE r.dst = i.id AND r.type = 'blocks' AND r.removed_at IS NULL AND s.state_cat NOT IN ('completed', 'canceled') AND s.archived_at IS NULL)",
            )),
            "blocking" => Ok(Self::bool(
                c,
                "EXISTS (SELECT 1 FROM obj_relations r JOIN obj_items d ON d.id = r.dst WHERE r.src = i.id AND r.type = 'blocks' AND r.removed_at IS NULL AND d.state_cat NOT IN ('completed', 'canceled') AND d.archived_at IS NULL)",
            )),
            "needs_human" => {
                let (sql, args) = needs_human(self.spaces, self.dialect);
                self.args.extend(args);
                Ok(Self::bool(c, &sql))
            }
            _ => Err(invalid(format!("unknown filter field {}", c.field))),
        }
    }

    async fn agent(&mut self, c: &ObjCond, now: i64) -> Res<String> {
        let values = list(c);
        let human = self.ctx.caller.kind != ObjCallerKind::Agent;
        let mine = |v: &Option<Value>| {
            let s = v.as_ref().and_then(Value::as_str);
            s == Some("$my_agents") || (s == Some("me") && human)
        };
        let expand = values.iter().any(&mine);
        if !expand || matches!(c.op, ObjOp::Null | ObjOp::NotNull) {
            return self
                .scalar("i.agent", c, Conv::Principal("agent"), now)
                .await;
        }
        let caller = self.ctx.caller.clone();
        let agents = self.obj.my_agents(&caller).await;
        let mut rest = Vec::new();
        for v in values.iter().filter(|v| !mine(v)) {
            rest.push(self.principal("agent", v.as_ref()).await?);
        }
        let neg = matches!(c.op, ObjOp::Neq | ObjOp::Nin);
        match agents {
            MyAgents::All => Ok(if neg {
                "i.agent IS NULL".into()
            } else if rest.is_empty() {
                "i.agent IS NOT NULL".into()
            } else {
                "(i.agent IS NOT NULL)".into()
            }),
            MyAgents::Some(list) => {
                let mut all: Vec<SqlValue> = list.into_iter().map(SqlValue::from).collect();
                all.extend(rest);
                self.args.push(json_list_of(&all));
                Ok(if neg {
                    "(i.agent IS NULL OR i.agent NOT IN (SELECT value FROM json_each(?)))".into()
                } else {
                    "i.agent IN (SELECT value FROM json_each(?))".into()
                })
            }
        }
    }

    fn label_exists(&mut self, ids: &[String]) -> String {
        self.args.push(SqlValue::json_list(ids));
        "EXISTS (SELECT 1 FROM obj_item_labels l WHERE l.item = i.id AND l.label IN (SELECT value FROM json_each(?)))".into()
    }

    async fn labels(&mut self, c: &ObjCond) -> Res<String> {
        match c.op {
            ObjOp::Null => {
                return Ok(
                    "NOT EXISTS (SELECT 1 FROM obj_item_labels l WHERE l.item = i.id)".into(),
                );
            }
            ObjOp::NotNull => {
                return Ok("EXISTS (SELECT 1 FROM obj_item_labels l WHERE l.item = i.id)".into());
            }
            _ => {}
        }
        let mut groups = Vec::new();
        for v in list(c) {
            groups.push(
                self.obj
                    .resolve_for(self.ctx, "labels", v.as_ref(), self.spaces)
                    .await?
                    .ids,
            );
        }
        Ok(match c.op {
            ObjOp::HasAll if groups.is_empty() => constant(self.dialect, true).to_owned(),
            ObjOp::HasAll => {
                let parts: Vec<String> = groups.iter().map(|g| self.label_exists(g)).collect();
                format!("({})", parts.join(" AND "))
            }
            ObjOp::Nin | ObjOp::Neq => format!("NOT {}", self.label_exists(&groups.concat())),
            _ => self.label_exists(&groups.concat()),
        })
    }

    async fn members(&mut self, c: &ObjCond) -> Res<String> {
        match c.op {
            ObjOp::Null => return Ok("(i.members IS NULL OR i.members = '[]')".into()),
            ObjOp::NotNull => return Ok("(i.members IS NOT NULL AND i.members != '[]')".into()),
            _ => {}
        }
        let mut ids: Vec<String> = Vec::new();
        for v in list(c) {
            if let SqlValue::Text(id) = self.principal("members", v.as_ref()).await? {
                ids.push(id);
            }
        }
        if ids.is_empty() {
            return Ok(match c.op {
                ObjOp::HasAll | ObjOp::Nin | ObjOp::Neq => constant(self.dialect, true),
                _ => constant(self.dialect, false),
            }
            .to_owned());
        }
        self.args.push(SqlValue::json_list(&ids));
        let any = "EXISTS (SELECT 1 FROM json_each(i.members) m WHERE m.value IN (SELECT value FROM json_each(?)))";
        Ok(match c.op {
            ObjOp::HasAll => "NOT EXISTS (SELECT 1 FROM json_each(?) w WHERE w.value NOT IN (SELECT m.value FROM json_each(i.members) m))".to_owned(),
            ObjOp::Nin | ObjOp::Neq => format!("NOT {any}"),
            _ => any.to_owned(),
        })
    }
}
