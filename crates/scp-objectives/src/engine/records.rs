//! Records: states, labels, cycles, milestones, views, templates, comments, relations, links and updates.
use super::query::{
    ObjQuery, add_days, check_filter, check_sort, decode_cursor, encode_cursor, parse_obj_query,
    today_in,
};
use super::*;
use crate::sql_args;
use crate::types::{
    OBJ_CATEGORIES, OBJ_RECORD_TYPES, ObjCategory, ObjEventType, ObjKind, ObjRecordType, ObjState,
    js_number,
};
use std::collections::HashMap;

const RELEASE_PAGE: i64 = 200;
/// the days a cycle's history shows at most: the latest ones
const HISTORY_DAYS: i64 = 400;
const COMMENT_KINDS: &[&str] = &["comment", "question", "handback", "decision"];
const LINK_KINDS: &[&str] = &[
    "pr",
    "commit",
    "release",
    "artifact",
    "doc",
    "attachment",
    "other",
];
const RELATION_TYPES: &[&str] = &["blocks", "related", "duplicate"];
const GROUPS: &[&str] = &[
    "state",
    "priority",
    "owner",
    "agent",
    "project",
    "cycle",
    "label",
    "milestone",
    "none",
];

static NULL: Value = Value::Null;

/// A row of `obj_comments`.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct CommentRow {
    pub id: String,
    pub item: String,
    pub author: String,
    pub body: String,
    pub reply_to: Option<String>,
    pub created_at: i64,
    pub edited_at: Option<i64>,
    pub deleted_at: Option<i64>,
    pub kind: Option<String>,
    pub error: Option<String>,
}

impl CommentRow {
    pub fn from_row(r: &Row) -> Res<Self> {
        Ok(Self {
            id: r.str("id")?,
            item: r.str("item")?,
            author: r.str("author")?,
            body: r.str("body")?,
            reply_to: r.opt_str("reply_to")?,
            created_at: r.int("created_at")?,
            edited_at: r.opt_int("edited_at")?,
            deleted_at: r.opt_int("deleted_at")?,
            kind: r.opt_str("kind")?,
            error: r.opt_str("error")?,
        })
    }
}

/// A row of `obj_relations`.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct RelationRow {
    pub id: String,
    pub kind: String,
    pub src: String,
    pub dst: String,
    pub created_by: String,
    pub created_at: i64,
    pub removed_at: Option<i64>,
}

impl RelationRow {
    pub fn from_row(r: &Row) -> Res<Self> {
        Ok(Self {
            id: r.str("id")?,
            kind: r.str("type")?,
            src: r.str("src")?,
            dst: r.str("dst")?,
            created_by: r.str("created_by")?,
            created_at: r.int("created_at")?,
            removed_at: r.opt_int("removed_at")?,
        })
    }
}

/// A row of `obj_links`.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct LinkRow {
    pub id: String,
    pub item: String,
    pub url: String,
    pub kind: String,
    pub title: String,
    pub meta: String,
    pub created_by: String,
    pub created_at: i64,
    pub updated_at: i64,
}

impl LinkRow {
    pub fn from_row(r: &Row) -> Res<Self> {
        Ok(Self {
            id: r.str("id")?,
            item: r.str("item")?,
            url: r.str("url")?,
            kind: r.str("kind")?,
            title: r.str("title")?,
            meta: r.str("meta")?,
            created_by: r.str("created_by")?,
            created_at: r.int("created_at")?,
            updated_at: r.int("updated_at")?,
        })
    }
}

fn arg<'a>(p: &'a Params, k: &str) -> &'a Value {
    p.get(k).unwrap_or(&NULL)
}

fn nullish(v: Option<&Value>) -> bool {
    matches!(v, None | Some(Value::Null))
}

/// `p[a] ?? p[b]`
fn either<'a>(p: &'a Params, a: &str, b: &str) -> &'a Value {
    match p.get(a) {
        Some(v) if !v.is_null() => v,
        _ => arg(p, b),
    }
}

/// `String(v)` of a param that may be undefined.
fn shown(v: Option<&Value>) -> String {
    v.map_or_else(|| "undefined".to_owned(), js_string)
}

fn record_types() -> String {
    OBJ_RECORD_TYPES
        .iter()
        .map(|t| t.as_str())
        .collect::<Vec<_>>()
        .join(", ")
}

fn record_type(p: &Params) -> Res<ObjRecordType> {
    p.get("type")
        .and_then(Value::as_str)
        .and_then(|t| t.parse().ok())
        .ok_or_else(|| invalid(format!("type is {}", record_types())))
}

/// A value with integral numbers as JS holds them, so it prints as `JSON.stringify` does.
fn js_norm(v: &Value) -> Value {
    match v {
        Value::Number(n) => n.as_f64().map_or_else(|| v.clone(), js_number),
        Value::Array(a) => Value::Array(a.iter().map(js_norm).collect()),
        Value::Object(m) => Value::Object(m.iter().map(|(k, v)| (k.clone(), js_norm(v))).collect()),
        _ => v.clone(),
    }
}

/// `JSON.stringify(v)`.
fn js_json(v: &Value) -> String {
    super::query::js_stringify(v)
}

/// A cursor value as a SQL parameter.
fn sql_of(v: &Value) -> SqlValue {
    match v {
        Value::Null => SqlValue::Null,
        Value::Bool(b) => SqlValue::Int(i64::from(*b)),
        Value::Number(n) => n
            .as_i64()
            .map(SqlValue::Int)
            .unwrap_or_else(|| SqlValue::Real(n.as_f64().unwrap_or(f64::NAN))),
        Value::String(s) => SqlValue::Text(s.clone()),
        other => SqlValue::Text(other.to_string()),
    }
}

fn is_color(v: &Value) -> bool {
    v.as_str().is_some_and(|s| {
        s.len() == 7 && s.starts_with('#') && s[1..].chars().all(|c| c.is_ascii_hexdigit())
    })
}

/// `DATE.test(v)` and a date `Date.parse` accepts.
fn is_date(s: &str) -> bool {
    let b = s.as_bytes();
    if b.len() != 10 || b[4] != b'-' || b[7] != b'-' {
        return false;
    }
    let digits = |r: std::ops::Range<usize>| b[r].iter().all(u8::is_ascii_digit);
    if !(digits(0..4) && digits(5..7) && digits(8..10)) {
        return false;
    }
    let month: u32 = s[5..7].parse().unwrap_or(0);
    let day: u32 = s[8..10].parse().unwrap_or(0);
    (1..=12).contains(&month) && (1..=31).contains(&day)
}

fn obj(v: &Value) -> Option<&Map<String, Value>> {
    v.as_object()
}

fn data_of(text: &str) -> Res<Map<String, Value>> {
    Ok(match json_stored(Some(text), json!({}))? {
        Value::Object(m) => m,
        _ => Map::new(),
    })
}

/// A stored record's data for a read-modify-write: a row that does not parse is refused, never overwritten.
fn data_for_edit(id: &str, text: &str) -> Res<Map<String, Value>> {
    if text.is_empty() {
        return Ok(Map::new());
    }
    match serde_json::from_str(text) {
        Ok(Value::Object(m)) => Ok(m),
        Ok(Value::Null) => Ok(Map::new()),
        Ok(_) => Err(sql::storage(format!(
            "record {id} holds data that is no object"
        ))),
        Err(e) => Err(sql::storage(format!(
            "record {id} holds data that does not parse: {e}"
        ))),
    }
}

fn changes(v: Value) -> Option<Map<String, Value>> {
    match v {
        Value::Object(m) => Some(m),
        _ => None,
    }
}

fn record(kind: &str, id: &str) -> Option<Value> {
    Some(json!({ "type": kind, "id": id }))
}

/// `a < b` of JS strings where `b` may be undefined.
fn lt(a: &str, b: Option<&str>) -> bool {
    b.is_some_and(|b| a < b)
}

fn gt(a: &str, b: Option<&str>) -> bool {
    b.is_some_and(|b| a > b)
}

/// The `@` mentions of a text, in order: `@name`, `@local/name` or `@member:name`, after a space, `(` or the start.
pub(crate) fn mention_refs(body: &str) -> Vec<String> {
    let first = |c: char| c.is_ascii_alphanumeric() || c == '_';
    let rest = |c: char| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '/' | '-');
    let chars: Vec<char> = body.chars().collect();
    let member: Vec<char> = "member:".chars().collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        let at = if i == 0 && chars[0] == '@' {
            Some(0)
        } else if (js_space(chars[i]) || chars[i] == '(') && chars.get(i + 1) == Some(&'@') {
            Some(i + 1)
        } else {
            None
        };
        let Some(at) = at else {
            i += 1;
            continue;
        };
        let tail = &chars[at + 1..];
        let start =
            if tail.starts_with(&member) && tail.get(member.len()).is_some_and(|&c| first(c)) {
                at + 1 + member.len()
            } else if tail.first().is_some_and(|&c| first(c)) {
                at + 1
            } else {
                i += 1;
                continue;
            };
        let mut end = start + 1;
        while end < chars.len() && end - start < 127 && rest(chars[end]) {
            end += 1;
        }
        let name: String = chars[at + 1..end].iter().collect();
        out.push(
            name.trim_end_matches(['.', ',', ';', ':', '!', '?', ')'])
                .to_owned(),
        );
        i = end;
    }
    out
}

/// `body.replace(/\s+/g, " ").trim().slice(0, n)`
fn squash(body: &str, n: usize) -> String {
    let mut out = String::new();
    let mut space = false;
    for c in body.chars() {
        if js_space(c) {
            space = true;
            continue;
        }
        if space && !out.is_empty() {
            out.push(' ');
        }
        space = false;
        out.push(c);
    }
    js_slice(&out, n)
}

/// A record whose item the caller cannot see answers as a missing record, with the same text.
fn hidden<T>(kind: &str, id: &str, r: Res<T>) -> Res<T> {
    r.map_err(|e| {
        if e.code == ErrorCode::NotFound {
            err(ErrorCode::NotFound, format!("no {kind} {id}"))
        } else {
            e
        }
    })
}

fn agg_sql(dialect: Dialect, by: &str) -> String {
    let flag = |cat: &str| match dialect {
        Dialect::Sqlite => format!("SUM(state_cat = '{cat}')"),
        Dialect::Postgres => format!("SUM(CASE WHEN state_cat = '{cat}' THEN 1 ELSE 0 END)"),
    };
    format!(
        "SELECT COUNT(*) AS n, {} AS c, {} AS s, {} AS x,
        SUM(IFNULL(estimate, 1)) AS p, SUM(CASE WHEN state_cat = 'completed' THEN IFNULL(estimate, 1) ELSE 0 END) AS pc,
        SUM(CASE WHEN state_cat = 'started' THEN IFNULL(estimate, 1) ELSE 0 END) AS ps, SUM(CASE WHEN state_cat = 'canceled' THEN IFNULL(estimate, 1) ELSE 0 END) AS px
       FROM obj_items WHERE space = ? AND {by} = ? AND kind = 'issue' AND archived_at IS NULL",
        flag("completed"),
        flag("started"),
        flag("canceled")
    )
}

impl Objectives {
    async fn space_of(&self, id: &str) -> Res<Space> {
        self.space_by_id(id)
            .await?
            .ok_or_else(|| sql::storage(format!("space {id} is missing")))
    }

    async fn item_of(&self, id: &str) -> Res<ItemRow> {
        self.item_row(id)
            .await?
            .ok_or_else(|| sql::storage(format!("item {id} is missing")))
    }

    pub(crate) async fn record_row(
        &self,
        ctx: &mut Ctx,
        kind: ObjRecordType,
        reference: &Value,
    ) -> Res<RecordRow> {
        let Value::String(id) = reference else {
            return Err(invalid(format!("a {kind} is an id")));
        };
        let row = sql::one(
            self.sql(),
            "SELECT * FROM obj_records WHERE id = ? AND type = ?",
            &sql_args![id, kind.as_str()],
        )
        .await?
        .map(|r| RecordRow::from_row(&r))
        .transpose()?;
        let space_id = match &row {
            Some(RecordRow { space: Some(s), .. }) => Some(s.clone()),
            Some(RecordRow { item: Some(i), .. }) => self.item_row(i).await?.map(|r| r.space),
            _ => None,
        };
        let space = match &space_id {
            Some(s) => self.space_by_id(s).await?,
            None => None,
        };
        let missing = || err(ErrorCode::NotFound, format!("no {kind} {id}"));
        let Some(row) = row else {
            return Err(missing());
        };
        match &space {
            Some(s) if self.role_of(&ctx.caller, s).await?.is_none() => return Err(missing()),
            None if kind != ObjRecordType::View => return Err(missing()),
            _ => {}
        }
        if kind == ObjRecordType::View {
            let d = row.data()?;
            let owner = d.get("owner").and_then(Value::as_str);
            let shared = d.get("shared") == Some(&Value::Bool(true));
            if owner != Some(ctx.caller.principal.as_str()) && !(shared && space.is_some()) {
                return Err(err(ErrorCode::NotFound, format!("no view {id}")));
            }
        }
        Ok(row)
    }

    pub(crate) async fn label_view(&self, r: &RecordRow) -> Res<Value> {
        let space = self
            .space_of(r.space.as_deref().unwrap_or_default())
            .await?;
        let mut m = Map::new();
        m.insert("id".into(), r.id.clone().into());
        m.insert("space".into(), self.space_address(&space).into());
        match json_stored(Some(&r.data), Value::Null)? {
            Value::Object(d) => m.extend(d),
            Value::Null => {
                m.insert("name".into(), "".into());
                m.insert("color".into(), "#000000".into());
                m.insert("parent".into(), Value::Null);
            }
            _ => {}
        }
        m.insert("created_by".into(), r.created_by.clone().into());
        m.insert("created_at".into(), iso_ms(r.created_at).into());
        m.insert("updated_at".into(), iso_ms(r.updated_at).into());
        m.insert("archived_at".into(), iso(r.archived_at).into());
        Ok(Value::Object(m))
    }

    async fn rollup_by(&self, by: &str, space: &str, id: &str) -> Res<crate::types::ObjRollup> {
        let q = agg_sql(self.sql.dialect(), by);
        let agg = sql::one(self.sql(), &q, &sql_args![space, id])
            .await?
            .unwrap_or_default();
        let mut c = ZERO;
        for (i, k) in ["n", "c", "s", "x", "p", "pc", "ps", "px"]
            .iter()
            .enumerate()
        {
            c[i] = agg.opt_num(k)?.unwrap_or(0.0);
        }
        Ok(rollup_of(c))
    }

    pub(crate) async fn cycle_rollup(
        &self,
        space: &str,
        cycle: &str,
    ) -> Res<crate::types::ObjRollup> {
        self.rollup_by("cycle", space, cycle).await
    }

    /// Points added to a running cycle after it started, for its `scope_added`.
    pub(crate) async fn note_cycle_add(&self, cycle: &str, points: f64, today: &str) -> Res<()> {
        if points.is_nan() || points <= 0.0 {
            return Ok(());
        }
        let Some(row) = sql::one(
            self.sql(),
            "SELECT * FROM obj_records WHERE id = ? AND type = 'cycle'",
            &sql_args![cycle],
        )
        .await?
        else {
            return Ok(());
        };
        let mut d = match json_stored(row.opt_str("data")?.as_deref(), Value::Null)? {
            Value::Object(d) => d,
            Value::Null => data_of(r#"{"starts_on":"","ends_on":"","completed_at":null}"#)?,
            _ => Map::new(),
        };
        let open = matches!(d.get("completed_at"), Some(Value::Null));
        let starts = d.get("starts_on").and_then(Value::as_str);
        let ends = d.get("ends_on").and_then(Value::as_str);
        let before = starts.is_some_and(|s| today <= s);
        if !open || before || gt(today, ends) {
            return Ok(());
        }
        let added = match d.get("added") {
            None | Some(Value::Null) => 0.0,
            Some(v) => js_to_number(v),
        };
        d.insert("added".into(), js_number(added + points));
        self.sql
            .all(
                "UPDATE obj_records SET data = ? WHERE id = ?",
                &sql_args![js_json(&Value::Object(d)), cycle],
            )
            .await?;
        Ok(())
    }

    pub(crate) async fn cycle_view(&self, r: &RecordRow, space: &Space) -> Res<Value> {
        let d = match json_stored(Some(&r.data), Value::Null)? {
            Value::Object(d) => d,
            Value::Null => data_of(
                r#"{"number":0,"name":null,"starts_on":"","ends_on":"","completed_at":null}"#,
            )?,
            _ => Map::new(),
        };
        let today = today_in(&space.row.timezone, self.host.now())?;
        let starts = d.get("starts_on").and_then(Value::as_str);
        let ends = d.get("ends_on").and_then(Value::as_str);
        let completed = d.get("completed_at").filter(|v| !v.is_null());
        let closed = !matches!(d.get("completed_at"), Some(Value::Null));
        let fin = d.get("final").filter(|v| truthy(v));
        let mut rollup = match (closed, fin) {
            (true, Some(f)) => obj(f).cloned().unwrap_or_default(),
            _ => match serde_json::to_value(self.cycle_rollup(&space.row.id, &r.id).await?) {
                Ok(Value::Object(m)) => m,
                _ => Map::new(),
            },
        };
        let rows = self
            .sql
            .all(
                "SELECT * FROM obj_cycle_days WHERE cycle = ? ORDER BY date",
                &sql_args![&r.id],
            )
            .await?;
        let mut days = Vec::with_capacity(rows.len());
        for h in &rows {
            days.push((
                h.str("date")?,
                h.num("points")?,
                h.num("completed")?,
                h.num("started")?,
            ));
        }
        let mut history = Vec::new();
        let last = if lt(&today, ends) {
            Some(today.as_str())
        } else {
            ends
        };
        if let Some(first) = days.first() {
            let by_date: HashMap<&str, usize> = days
                .iter()
                .enumerate()
                .map(|(i, h)| (h.0.as_str(), i))
                .collect();
            let mut date = match starts {
                Some(s) if s < first.0.as_str() => s.to_owned(),
                _ => first.0.clone(),
            };
            if let Some(window) = last.and_then(|l| add_days(l, -(HISTORY_DAYS - 1)))
                && date < window
            {
                date = window;
            }
            let mut carry = days.iter().rposition(|h| h.0 <= date).unwrap_or(0);
            while last.is_some_and(|l| date.as_str() <= l) {
                carry = by_date.get(date.as_str()).copied().unwrap_or(carry);
                let h = &days[carry];
                history.push(json!({
                    "date": date,
                    "points": js_number(h.1),
                    "points_completed": js_number(h.2),
                    "points_started": js_number(h.3),
                }));
                date = match add_days(&date, 1) {
                    Some(d) => d,
                    None => break,
                };
            }
        }
        rollup.insert(
            "scope_added".into(),
            match d.get("added") {
                None | Some(Value::Null) => 0.into(),
                Some(v) => v.clone(),
            },
        );
        rollup.insert("history".into(), Value::Array(history));
        let status = if lt(&today, starts) {
            "upcoming"
        } else if gt(&today, ends) {
            "past"
        } else {
            "current"
        };
        let mut m = Map::new();
        m.insert("id".into(), r.id.clone().into());
        m.insert("space".into(), self.space_address(space).into());
        for k in ["number", "name", "starts_on", "ends_on"] {
            if let Some(v) = d.get(k) {
                m.insert(k.into(), v.clone());
            }
        }
        m.insert("status".into(), status.into());
        m.insert("rollup".into(), Value::Object(rollup));
        m.insert(
            "completed_at".into(),
            iso(completed.and_then(Value::as_f64).map(|f| f as i64)).into(),
        );
        m.insert("created_by".into(), r.created_by.clone().into());
        m.insert("created_at".into(), iso_ms(r.created_at).into());
        m.insert("updated_at".into(), iso_ms(r.updated_at).into());
        m.insert("archived_at".into(), iso(r.archived_at).into());
        Ok(Value::Object(m))
    }

    pub(crate) async fn record_view(&self, r: &RecordRow) -> Res<Value> {
        let space = match &r.space {
            Some(s) => Some(self.space_of(s).await?),
            None => None,
        };
        match r.kind {
            ObjRecordType::Label => return self.label_view(r).await,
            ObjRecordType::Cycle => {
                let Some(space) = &space else {
                    return Err(sql::storage(format!("cycle {} has no space", r.id)));
                };
                return self.cycle_view(r, space).await;
            }
            _ => {}
        }
        let d = data_of(&r.data)?;
        let mut m = Map::new();
        m.insert("id".into(), r.id.clone().into());
        m.insert("type".into(), r.kind.as_str().into());
        if let Some(space) = &space {
            m.insert("space".into(), self.space_address(space).into());
        } else if r.kind == ObjRecordType::View {
            m.insert("space".into(), Value::Null);
        }
        if let Some(item) = &r.item {
            let key = if r.kind == ObjRecordType::Milestone {
                "project"
            } else {
                "item"
            };
            m.insert(key.into(), item.clone().into());
        }
        let edited = d.get("edited_at").and_then(Value::as_f64).map(|f| f as i64);
        m.extend(d);
        if r.kind == ObjRecordType::Update {
            m.insert("author".into(), r.created_by.clone().into());
            m.insert("created_at".into(), iso(Some(r.created_at)).into());
            m.insert("edited_at".into(), iso(edited).into());
        }
        if r.kind == ObjRecordType::Milestone {
            let rollup = self
                .milestone_rollup(&r.id, r.item.as_deref().unwrap_or_default())
                .await?;
            m.insert(
                "rollup".into(),
                serde_json::to_value(rollup).unwrap_or(Value::Null),
            );
        }
        if r.kind != ObjRecordType::Update {
            m.insert("created_by".into(), r.created_by.clone().into());
            m.insert("created_at".into(), iso(Some(r.created_at)).into());
            m.insert("updated_at".into(), iso(Some(r.updated_at)).into());
        }
        m.insert("archived_at".into(), iso(r.archived_at).into());
        Ok(Value::Object(m))
    }

    async fn milestone_rollup(&self, id: &str, project: &str) -> Res<crate::types::ObjRollup> {
        let Some(p) = self.item_row(project).await? else {
            return Ok(rollup_of(ZERO));
        };
        self.rollup_by("milestone", &p.space, id).await
    }

    pub(crate) fn comment_view(&self, r: &CommentRow) -> Value {
        let mut m = Map::new();
        m.insert("id".into(), r.id.clone().into());
        m.insert("type".into(), "comment".into());
        m.insert(
            "kind".into(),
            r.kind.clone().unwrap_or_else(|| "comment".into()).into(),
        );
        if let Some(e) = r.error.as_ref().filter(|e| !e.is_empty()) {
            m.insert("error".into(), e.clone().into());
        }
        m.insert("item".into(), r.item.clone().into());
        m.insert("author".into(), r.author.clone().into());
        let deleted = r.deleted_at.is_some();
        m.insert(
            "body".into(),
            if deleted {
                String::new()
            } else {
                r.body.clone()
            }
            .into(),
        );
        m.insert("reply_to".into(), r.reply_to.clone().into());
        m.insert("created_at".into(), iso(Some(r.created_at)).into());
        m.insert("edited_at".into(), iso(r.edited_at).into());
        m.insert("deleted_at".into(), iso(r.deleted_at).into());
        Value::Object(m)
    }

    pub(crate) async fn relation_view(&self, r: &RelationRow, side: Option<&str>) -> Res<Value> {
        let relation = if r.kind == "blocks" && side == Some(r.dst.as_str()) {
            "blocked_by"
        } else {
            r.kind.as_str()
        };
        Ok(json!({
            "id": r.id,
            "relation": relation,
            "from": r.src,
            "to": r.dst,
            "from_short_id": self.short_of(&r.src).await?,
            "to_short_id": self.short_of(&r.dst).await?,
            "created_by": r.created_by,
            "created_at": iso_ms(r.created_at),
        }))
    }

    pub(crate) fn link_view(&self, r: &LinkRow) -> Res<Value> {
        Ok(json!({
            "id": r.id,
            "item": r.item,
            "url": r.url,
            "kind": r.kind,
            "title": r.title,
            "meta": json_stored(Some(&r.meta), json!({}))?,
            "created_by": r.created_by,
            "created_at": iso_ms(r.created_at),
            "updated_at": iso_ms(r.updated_at),
        }))
    }

    pub(crate) fn records<'b>(
        &'b self,
        ctx: &'b mut Ctx,
        p: &'b Params,
    ) -> BoxFuture<'b, Res<Value>> {
        Box::pin(self.records_now(ctx, p))
    }

    async fn records_now(&self, ctx: &mut Ctx, p: &Params) -> Res<Value> {
        let kind = record_type(p)?;
        let removed = p.get("removed").is_some();
        let listed = matches!(kind, ObjRecordType::Link | ObjRecordType::Relation);
        if removed && !(listed && p.get("removed") == Some(&Value::Bool(true))) {
            return Err(invalid("removed is true, with type link or relation"));
        }
        let max = self.limits.obj_page_max;
        let limit = match p.get("limit") {
            None => (max as f64).min(50.0),
            Some(v) => js_to_number(v),
        };
        if !(limit.fract() == 0.0 && (1.0..=max as f64).contains(&limit)) {
            return Err(invalid(format!("limit is 1 to {max}")));
        }
        let limit = limit as usize;
        let after = if nullish(p.get("cursor")) {
            None
        } else {
            let a = decode_cursor(arg(p, "cursor"), 2)?;
            if !(a[0].as_f64().is_some_and(f64::is_finite)
                && a[1].as_str().is_some_and(|id| !id.contains('\0')))
            {
                return Err(invalid(
                    "unknown or expired cursor: list again from the start",
                ));
            }
            Some(a)
        };
        let key_args: Vec<SqlValue> = after
            .as_ref()
            .map(|a| vec![sql_of(&a[0]), sql_of(&a[0]), sql_of(&a[1])])
            .unwrap_or_default();
        let keyset = if after.is_some() {
            "AND (created_at > ? OR (created_at = ? AND id > ?))"
        } else {
            ""
        };
        let fetch = |q: String, mut args: Vec<SqlValue>| {
            args.extend(key_args.iter().cloned());
            args.push(SqlValue::Int(limit as i64 + 1));
            async move { self.sql.all(&q, &args).await }
        };
        let cursor_of = |more: bool, key: Value, id: &str| {
            if more {
                Value::from(encode_cursor(&[key, Value::from(id)]))
            } else {
                Value::Null
            }
        };
        match kind {
            ObjRecordType::State => {
                let (space, _) = self.space(ctx, arg(p, "space")).await?;
                self.maintain(ctx, &space).await?;
                let mut st = space.st.clone();
                st.sort_by(|a, b| a.position.total_cmp(&b.position));
                let st = st
                    .iter()
                    .map(|s| serde_json::to_value(s).unwrap_or(Value::Null))
                    .collect();
                let records = self.with_external(st, "state", Some(&space.row.id)).await?;
                return Ok(json!({ "records": records, "cursor": null, "principals": {} }));
            }
            ObjRecordType::Comment | ObjRecordType::Relation | ObjRecordType::Link => {
                let found = self.item(ctx, arg(p, "item"), "item").await?;
                self.maintain(ctx, &found.space).await?;
                let item = found.item;
                let mut principals = IndexSet::new();
                let mut records = Vec::new();
                let cursor;
                match kind {
                    ObjRecordType::Comment => {
                        let rows = fetch(
                            format!("SELECT * FROM obj_comments WHERE item = ? {keyset} ORDER BY created_at, id LIMIT ?"),
                            vec![item.id.clone().into()],
                        )
                        .await?;
                        let more = rows.len() > limit;
                        let list = rows
                            .iter()
                            .take(limit)
                            .map(CommentRow::from_row)
                            .collect::<Res<Vec<_>>>()?;
                        cursor = list
                            .last()
                            .map_or(Value::Null, |l| cursor_of(more, l.created_at.into(), &l.id));
                        for r in &list {
                            principals.insert(r.author.clone());
                            records.push(self.comment_view(r));
                        }
                    }
                    ObjRecordType::Relation => {
                        let seen: Vec<String> = self
                            .visible_spaces(&ctx.caller, true)
                            .await?
                            .into_iter()
                            .map(|(s, _)| s.row.id)
                            .collect();
                        let keyset = keyset
                            .replace("created_at", "r.created_at")
                            .replace("id >", "r.id >");
                        let live = if removed {
                            ""
                        } else {
                            " AND r.removed_at IS NULL"
                        };
                        let rows = fetch(
                            format!(
                                "SELECT r.* FROM obj_relations r JOIN obj_items o ON o.id = CASE WHEN r.src = ? THEN r.dst ELSE r.src END
           WHERE (r.src = ? OR r.dst = ?){live} AND o.space IN (SELECT value FROM json_each(?))
           {keyset} ORDER BY r.created_at, r.id LIMIT ?"
                            ),
                            vec![
                                item.id.clone().into(),
                                item.id.clone().into(),
                                item.id.clone().into(),
                                SqlValue::json_list(&seen),
                            ],
                        )
                        .await?;
                        let more = rows.len() > limit;
                        let list = rows
                            .iter()
                            .take(limit)
                            .map(RelationRow::from_row)
                            .collect::<Res<Vec<_>>>()?;
                        cursor = list
                            .last()
                            .map_or(Value::Null, |l| cursor_of(more, l.created_at.into(), &l.id));
                        for r in &list {
                            principals.insert(r.created_by.clone());
                            let mut view = self.relation_view(r, Some(&item.id)).await?;
                            if let Some(at) = r.removed_at {
                                view["removed_at"] = iso_ms(at).into();
                            }
                            records.push(view);
                        }
                    }
                    _ => {
                        let live = if removed {
                            ""
                        } else {
                            " AND removed_at IS NULL"
                        };
                        let rows = fetch(
                            format!("SELECT * FROM obj_links WHERE item = ?{live} {keyset} ORDER BY created_at, id LIMIT ?"),
                            vec![item.id.clone().into()],
                        )
                        .await?;
                        let more = rows.len() > limit;
                        let list = rows
                            .iter()
                            .take(limit)
                            .map(LinkRow::from_row)
                            .collect::<Res<Vec<_>>>()?;
                        cursor = list
                            .last()
                            .map_or(Value::Null, |l| cursor_of(more, l.created_at.into(), &l.id));
                        for (r, row) in list.iter().zip(&rows) {
                            principals.insert(r.created_by.clone());
                            let mut view = self.link_view(r)?;
                            if let Some(at) = row.opt_int("removed_at")? {
                                view["removed_at"] = iso_ms(at).into();
                            }
                            records.push(view);
                        }
                    }
                }
                let records = self.with_external(records, kind.as_str(), None).await?;
                let principals = self.principal_map(principals).await?;
                let mut out =
                    json!({ "records": records, "cursor": cursor, "principals": principals });
                if removed {
                    out["removed"] = true.into();
                }
                return Ok(out);
            }
            _ => {}
        }
        let rows = if matches!(kind, ObjRecordType::Milestone | ObjRecordType::Update) {
            let found = self.item(ctx, either(p, "item", "project"), "item").await?;
            self.maintain(ctx, &found.space).await?;
            let item = found.item;
            fetch(
                format!("SELECT * FROM obj_records WHERE item = ? AND type = ? {keyset} ORDER BY created_at, id LIMIT ?"),
                vec![item.id.clone().into(), kind.as_str().into()],
            )
            .await?
        } else {
            let space_id = if kind == ObjRecordType::View && nullish(p.get("space")) {
                None
            } else {
                Some(self.space(ctx, arg(p, "space")).await?.0.row.id)
            };
            if let Some(id) = &space_id {
                let space = self.space_of(id).await?;
                self.maintain(ctx, &space).await?;
            }
            let mut wh = vec![
                if space_id.is_some() {
                    "space = ?"
                } else {
                    "space IS NULL"
                },
                "type = ?",
            ];
            let mut args: Vec<SqlValue> = space_id.iter().map(SqlValue::from).collect();
            args.push(kind.as_str().into());
            if kind == ObjRecordType::View {
                let pg = self.sql.dialect() == Dialect::Postgres;
                wh.push(match (space_id.is_some(), pg) {
                    (true, false) => {
                        "(json_type(data, '$.shared') = 'true' OR (json_type(data, '$.owner') = 'text' AND json_extract(data, '$.owner') = ?))"
                    }
                    (true, true) => {
                        "(json_typeof(data::json -> 'shared') = 'boolean' AND (data::json ->> 'shared') = 'true' OR json_typeof(data::json -> 'owner') = 'string' AND (data::json ->> 'owner') = ?)"
                    }
                    (false, false) => "(json_type(data, '$.owner') = 'text' AND json_extract(data, '$.owner') = ?)",
                    (false, true) => "(json_typeof(data::json -> 'owner') = 'string' AND (data::json ->> 'owner') = ?)",
                });
                args.push(ctx.caller.principal.clone().into());
            }
            if let Some(a) = &after {
                wh.push("(position > ? OR (position = ? AND id > ?))");
                args.extend([sql_of(&a[0]), sql_of(&a[0]), sql_of(&a[1])]);
            }
            args.push(SqlValue::Int(limit as i64 + 1));
            let rows = self
                .sql
                .all(
                    &format!(
                        "SELECT * FROM obj_records WHERE {} ORDER BY position, id LIMIT ?",
                        wh.join(" AND ")
                    ),
                    &args,
                )
                .await?;
            let more = rows.len() > limit;
            let list = rows
                .iter()
                .take(limit)
                .map(RecordRow::from_row)
                .collect::<Res<Vec<_>>>()?;
            let mut principals = IndexSet::new();
            let mut records = Vec::new();
            for r in &list {
                principals.insert(r.created_by.clone());
                records.push(self.record_view(r).await?);
            }
            let cursor = list.last().map_or(Value::Null, |l| {
                cursor_of(more, js_number(l.position), &l.id)
            });
            if kind != ObjRecordType::View {
                records = self.with_external(records, kind.as_str(), None).await?;
            }
            let principals = self.principal_map(principals).await?;
            return Ok(json!({ "records": records, "cursor": cursor, "principals": principals }));
        };
        let more = rows.len() > limit;
        let list = rows
            .iter()
            .take(limit)
            .map(RecordRow::from_row)
            .collect::<Res<Vec<_>>>()?;
        let mut principals = IndexSet::new();
        let mut records = Vec::new();
        for r in &list {
            principals.insert(r.created_by.clone());
            records.push(self.record_view(r).await?);
        }
        let cursor = list
            .last()
            .map_or(Value::Null, |l| cursor_of(more, l.created_at.into(), &l.id));
        let records = self.with_external(records, kind.as_str(), None).await?;
        let principals = self.principal_map(principals).await?;
        Ok(json!({ "records": records, "cursor": cursor, "principals": principals }))
    }

    pub(crate) fn put<'b>(&'b self, ctx: &'b mut Ctx, p: &'b Params) -> BoxFuture<'b, Res<Value>> {
        Box::pin(self.put_now(ctx, p))
    }

    async fn put_now(&self, ctx: &mut Ctx, p: &Params) -> Res<Value> {
        use super::external::carries_external;
        let kind = record_type(p)?;
        if p.get("archived").is_some_and(|a| !a.is_boolean()) {
            return Err(invalid("archived is a boolean"));
        }
        if p.contains_key("external") {
            return Box::pin(self.put_external(ctx, kind, p)).await;
        }
        let out = match kind {
            ObjRecordType::State => {
                serde_json::to_value(self.put_state(ctx, p).await?).unwrap_or(Value::Null)
            }
            ObjRecordType::Comment => self.put_comment(ctx, p).await?,
            ObjRecordType::Relation if p.contains_key("id") => {
                self.put_by_id(ctx, ObjRecordType::Relation, p).await?
            }
            ObjRecordType::Link if p.contains_key("id") => {
                self.put_by_id(ctx, ObjRecordType::Link, p).await?
            }
            ObjRecordType::Relation => self.put_relation(ctx, p).await?,
            ObjRecordType::Link => self.put_link(ctx, p).await?,
            kind => self.put_record(ctx, kind, p).await?,
        };
        if !carries_external(kind) {
            return Ok(out);
        }
        let space = if kind == ObjRecordType::State {
            Some(self.space(ctx, arg(p, "space")).await?.0.row.id)
        } else {
            None
        };
        self.one_with_external(out, kind.as_str(), space.as_deref())
            .await
    }

    /// `obj_put` with `external`: the record's put, or only a check of the right to put it, then its entries.
    async fn put_external(&self, ctx: &mut Ctx, kind: ObjRecordType, p: &Params) -> Res<Value> {
        use super::external::{carries_external, external_input};
        let raw = arg(p, "external");
        if !carries_external(kind) {
            return Err(invalid(format!("a {kind} carries no external")));
        }
        let input = external_input(raw, false)?;
        let mut rest = p.clone();
        rest.shift_remove("external");
        let only = rest.contains_key("id")
            && rest
                .keys()
                .all(|k| matches!(k.as_str(), "type" | "id" | "space" | "client_id"));
        let view = if only {
            Box::pin(self.external_target(ctx, kind, &rest)).await?
        } else {
            Box::pin(self.put_typed(ctx, kind, &rest)).await?
        };
        let id = view
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        let (space, item) = Box::pin(self.external_home(ctx, kind, &id, &rest)).await?;
        let plan = self
            .plan_external(&space, kind.as_str(), &id, &input, 0)
            .await?;
        Box::pin(self.apply_external(&plan)).await?;
        if let Some(changes) = plan.changes {
            let fresh = self.space_fresh(&space.row.id).await?;
            Box::pin(self.external_event(
                ctx,
                &fresh,
                item.as_ref(),
                changes,
                record(kind.as_str(), &id),
                None,
            ))
            .await?;
        }
        let state = (kind == ObjRecordType::State).then(|| space.row.id.clone());
        self.one_with_external(view, kind.as_str(), state.as_deref())
            .await
    }

    /// A record changed only in its external entries: whoever may put it, and its view.
    async fn external_target(&self, ctx: &mut Ctx, kind: ObjRecordType, p: &Params) -> Res<Value> {
        let Some(Value::String(id)) = p.get("id") else {
            return Err(invalid(format!("id is a {kind} id")));
        };
        match kind {
            ObjRecordType::State => {
                let (space, role) = self.space(ctx, arg(p, "space")).await?;
                self.must_admin(ctx, role, "change workflow states")?;
                let Some(st) = space.st.iter().find(|s| s.id == *id) else {
                    return Err(err(ErrorCode::NotFound, format!("no state {id}")));
                };
                Ok(serde_json::to_value(st).unwrap_or(Value::Null))
            }
            ObjRecordType::Comment => {
                let Some(row) = sql::one(
                    self.sql(),
                    "SELECT * FROM obj_comments WHERE id = ?",
                    &sql_args![id],
                )
                .await?
                else {
                    return Err(err(ErrorCode::NotFound, format!("no comment {id}")));
                };
                let c = CommentRow::from_row(&row)?;
                let found = hidden(
                    "comment",
                    id,
                    self.item(ctx, &Value::from(c.item.as_str()), "item").await,
                )?;
                if c.author != ctx.caller.principal && found.role != ObjRole::Admin {
                    return Err(err(
                        ErrorCode::ScopeRefused,
                        "only its author or a space admin edits a comment",
                    ));
                }
                Ok(self.comment_view(&c))
            }
            ObjRecordType::Relation => {
                let Some(row) = sql::one(
                    self.sql(),
                    "SELECT * FROM obj_relations WHERE id = ?",
                    &sql_args![id],
                )
                .await?
                else {
                    return Err(err(ErrorCode::NotFound, format!("no relation {id}")));
                };
                let r = RelationRow::from_row(&row)?;
                let a = hidden(
                    "relation",
                    id,
                    self.item(ctx, &Value::from(r.src.as_str()), "item").await,
                )?;
                let b = hidden(
                    "relation",
                    id,
                    self.item(ctx, &Value::from(r.dst.as_str()), "item").await,
                )?;
                if !self.can_edit(ctx, a.role, &a.space, &a.item).await?
                    && !self.can_edit(ctx, b.role, &b.space, &b.item).await?
                {
                    return Err(err(
                        ErrorCode::ScopeRefused,
                        "relating items needs edit rights on one of them",
                    ));
                }
                self.relation_view(&r, None).await
            }
            ObjRecordType::Link => {
                let Some(row) = sql::one(
                    self.sql(),
                    "SELECT * FROM obj_links WHERE id = ?",
                    &sql_args![id],
                )
                .await?
                else {
                    return Err(err(ErrorCode::NotFound, format!("no link {id}")));
                };
                let l = LinkRow::from_row(&row)?;
                let found = hidden(
                    "link",
                    id,
                    self.item(ctx, &Value::from(l.item.as_str()), "item").await,
                )?;
                self.must_edit(ctx, found.role, &found.space, &found.item)
                    .await?;
                self.link_view(&l)
            }
            _ => {
                let row = self
                    .record_row(ctx, kind, &Value::from(id.as_str()))
                    .await?;
                if let Some(item) = &row.item {
                    let found = self.item(ctx, &Value::from(item.as_str()), "item").await?;
                    self.must_edit(ctx, found.role, &found.space, &found.item)
                        .await?;
                    if kind == ObjRecordType::Update
                        && row.created_by != ctx.caller.principal
                        && found.role != ObjRole::Admin
                    {
                        return Err(err(
                            ErrorCode::ScopeRefused,
                            "only its author or a space admin edits a status update",
                        ));
                    }
                } else {
                    let space = self
                        .space_of(row.space.as_deref().unwrap_or_default())
                        .await?;
                    let role = self
                        .role_of(&ctx.caller, &space)
                        .await?
                        .ok_or_else(|| err(ErrorCode::NotFound, format!("no {kind} {id}")))?;
                    if kind == ObjRecordType::Cycle {
                        self.must_admin(ctx, role, "change cycles")?;
                    }
                    if role == ObjRole::Guest || ctx.caller.kind == ObjCallerKind::Agent {
                        return Err(err(
                            ErrorCode::ScopeRefused,
                            format!("only space members who are human, or admins, change {kind}s"),
                        ));
                    }
                }
                self.record_view(&row).await
            }
        }
    }

    /// The space whose external ids a record's entries count in, and the item its events go on.
    async fn external_home(
        &self,
        ctx: &mut Ctx,
        kind: ObjRecordType,
        id: &str,
        p: &Params,
    ) -> Res<(Space, Option<ItemRow>)> {
        let at = |space: String, item: Option<String>| async move {
            let space = self.space_of(&space).await?;
            let item = match item {
                Some(i) => Some(self.item_of(&i).await?),
                None => None,
            };
            Ok::<_, RelayError>((space, item))
        };
        match kind {
            ObjRecordType::State => Ok((self.space(ctx, arg(p, "space")).await?.0, None)),
            ObjRecordType::Comment | ObjRecordType::Link => {
                let table = if kind == ObjRecordType::Comment {
                    "obj_comments"
                } else {
                    "obj_links"
                };
                let r = sql::one(
                    self.sql(),
                    &format!("SELECT space, item FROM {table} WHERE id = ?"),
                    &sql_args![id],
                )
                .await?
                .ok_or_else(|| sql::storage(format!("{kind} {id} is missing")))?;
                at(r.str("space")?, Some(r.str("item")?)).await
            }
            ObjRecordType::Relation => {
                let r = sql::one(
                    self.sql(),
                    "SELECT src FROM obj_relations WHERE id = ?",
                    &sql_args![id],
                )
                .await?
                .ok_or_else(|| sql::storage(format!("relation {id} is missing")))?;
                let src = self.item_of(&r.str("src")?).await?;
                at(src.space.clone(), Some(src.id)).await
            }
            _ => {
                let r = sql::one(
                    self.sql(),
                    "SELECT space, item FROM obj_records WHERE id = ?",
                    &sql_args![id],
                )
                .await?
                .ok_or_else(|| sql::storage(format!("{kind} {id} is missing")))?;
                match r.opt_str("item")? {
                    Some(item) => {
                        let row = self.item_of(&item).await?;
                        at(row.space, Some(item)).await
                    }
                    None => {
                        let space = r
                            .opt_str("space")?
                            .ok_or_else(|| sql::storage(format!("{kind} {id} has no space")))?;
                        at(space, None).await
                    }
                }
            }
        }
    }

    async fn put_typed(&self, ctx: &mut Ctx, kind: ObjRecordType, p: &Params) -> Res<Value> {
        match kind {
            ObjRecordType::State => {
                Ok(serde_json::to_value(self.put_state(ctx, p).await?).unwrap_or(Value::Null))
            }
            ObjRecordType::Comment => self.put_comment(ctx, p).await,
            ObjRecordType::Relation if p.contains_key("id") => {
                self.put_by_id(ctx, ObjRecordType::Relation, p).await
            }
            ObjRecordType::Link if p.contains_key("id") => {
                self.put_by_id(ctx, ObjRecordType::Link, p).await
            }
            ObjRecordType::Relation => self.put_relation(ctx, p).await,
            ObjRecordType::Link => self.put_link(ctx, p).await,
            kind => self.put_record(ctx, kind, p).await,
        }
    }

    fn put_state<'b>(&'b self, ctx: &'b mut Ctx, p: &'b Params) -> BoxFuture<'b, Res<ObjState>> {
        Box::pin(self.put_state_now(ctx, p))
    }

    async fn put_state_now(&self, ctx: &mut Ctx, p: &Params) -> Res<ObjState> {
        let (space, role) = self.space(ctx, arg(p, "space")).await?;
        self.must_admin(ctx, role, "change workflow states")?;
        let states = &space.st;
        let existing = match p.get("id") {
            None => None,
            Some(id) => Some(
                states
                    .iter()
                    .find(|s| id.as_str() == Some(s.id.as_str()))
                    .ok_or_else(|| {
                        err(ErrorCode::NotFound, format!("no state {}", js_string(id)))
                    })?,
            ),
        };
        let mut next = existing.cloned().unwrap_or_else(|| ObjState {
            id: new_id("st", self.host.now()),
            name: String::new(),
            category: ObjCategory::Unstarted,
            color: "#e2e2e2".into(),
            position: states.iter().fold(0.0, |m: f64, s| m.max(s.position + 1.0)),
            needs_human: false,
            description: None,
            extra: Map::new(),
        });
        if p.contains_key("name") || existing.is_none() {
            next.name = str_param(p.get("name"), "name", 32, false)?;
        }
        if let Some(c) = p.get("category") {
            let Some(category) = c.as_str().and_then(|c| c.parse::<ObjCategory>().ok()) else {
                let all: Vec<&str> = OBJ_CATEGORIES.iter().map(|c| c.as_str()).collect();
                return Err(invalid(format!("category is {}", all.join(", "))));
            };
            if let Some(e) = existing
                && e.category != category
                && sql::one(
                    self.sql(),
                    "SELECT 1 FROM obj_items WHERE space = ? AND state = ? LIMIT 1",
                    &sql_args![&space.row.id, &e.id],
                )
                .await?
                .is_some()
            {
                return Err(invalid(
                    "a state in use keeps its category: add a new state and move its items",
                ));
            }
            if let Some(e) = existing
                && e.category != category
                && e.category != ObjCategory::Triage
                && !states
                    .iter()
                    .any(|s| s.id != e.id && s.category == e.category)
            {
                return Err(invalid(format!(
                    "{} is the last {} state",
                    e.name,
                    e.category.as_str()
                )));
            }
            next.category = category;
        }
        if let Some(c) = p.get("color") {
            if !is_color(c) {
                return Err(invalid("color is #rrggbb"));
            }
            next.color = c.as_str().unwrap_or_default().to_owned();
        }
        if let Some(pos) = p.get("position") {
            next.position = js_num(pos).ok_or_else(|| invalid("position is a number"))?;
        }
        if let Some(h) = p.get("needs_human") {
            next.needs_human = h
                .as_bool()
                .ok_or_else(|| invalid("needs_human is a boolean"))?;
        }
        if p.contains_key("description") {
            next.description = Some(str_param(p.get("description"), "description", 512, true)?);
        }
        let lower = next.name.to_lowercase();
        if states
            .iter()
            .any(|s| s.id != next.id && s.name.to_lowercase() == lower)
        {
            return Err(invalid(format!("a state {} exists", next.name)));
        }
        if states.len() >= 64 && existing.is_none() {
            return Err(err(ErrorCode::TooLarge, "a space has at most 64 states"));
        }
        self.scan(&[&next.name, next.description.as_deref().unwrap_or("")])?;
        let mut list = states.clone();
        if let Some(slot) = list.iter_mut().find(|s| s.id == next.id) {
            *slot = next.clone();
        } else {
            list.push(next.clone());
        }
        review::check_defaults(&space.review, &space.set, &list)?;
        self.sql
            .all(
                "UPDATE obj_spaces SET states = ? WHERE id = ?",
                &sql_args![js_json(&json!(list)), &space.row.id],
            )
            .await?;
        let fresh = self.space_of(&space.row.id).await?;
        self.event(
            ctx,
            &fresh,
            None,
            ObjEventType::Space,
            changes(json!({ "state": { "from": existing, "to": next } })),
            record("state", &next.id),
            &format!("state {}", next.name),
            None,
            &[],
        )
        .await?;
        Ok(next)
    }

    fn rm_state<'b>(&'b self, ctx: &'b mut Ctx, p: &'b Params) -> BoxFuture<'b, Res<()>> {
        Box::pin(self.rm_state_now(ctx, p))
    }

    async fn rm_state_now(&self, ctx: &mut Ctx, p: &Params) -> Res<()> {
        let (space, role) = self.space(ctx, arg(p, "space")).await?;
        self.must_admin(ctx, role, "change workflow states")?;
        let Some(st) = space
            .st
            .iter()
            .find(|s| p.get("id").and_then(Value::as_str) == Some(s.id.as_str()))
            .cloned()
        else {
            return Err(err(
                ErrorCode::NotFound,
                format!("no state {}", shown(p.get("id"))),
            ));
        };
        let used = sql::one(
            self.sql(),
            "SELECT 1 FROM obj_items WHERE space = ? AND state = ? LIMIT 1",
            &sql_args![&space.row.id, &st.id],
        )
        .await?;
        if used.is_some() {
            let Some(move_to) = p.get("move_to") else {
                return Err(invalid(format!(
                    "state {} is in use: pass move_to",
                    st.name
                )));
            };
            let to = self.state_of(&space, move_to)?;
            if to.id == st.id {
                return Err(invalid("move_to is another state"));
            }
            loop {
                let rows = self
                    .sql
                    .all(
                        "SELECT id FROM obj_items WHERE space = ? AND state = ? ORDER BY id LIMIT ?",
                        &sql_args![&space.row.id, &st.id, RELEASE_PAGE],
                    )
                    .await?;
                for row in &rows {
                    let row = self.item_fresh(&row.str("id")?).await?;
                    let mut set = Params::new();
                    set.insert("state".into(), to.id.clone().into());
                    self.write(ctx, &space, ObjRole::Admin, &row, set, None)
                        .await?;
                }
                if (rows.len() as i64) < RELEASE_PAGE {
                    break;
                }
            }
        }
        if !space
            .st
            .iter()
            .any(|s| s.id != st.id && s.category == st.category)
            && st.category != ObjCategory::Triage
        {
            return Err(invalid(format!(
                "{} is the last {} state",
                st.name, st.category
            )));
        }
        if space.set.default_state == st.id || space.set.triage_state == st.id {
            return Err(invalid(format!(
                "{} is a default in the space settings",
                st.name
            )));
        }
        let fresh = self.space_of(&space.row.id).await?;
        let left: Vec<&ObjState> = fresh.st.iter().filter(|s| s.id != st.id).collect();
        self.sql
            .all(
                "UPDATE obj_spaces SET states = ? WHERE id = ?",
                &sql_args![js_json(&json!(left)), &space.row.id],
            )
            .await?;
        self.sql
            .all(
                "DELETE FROM obj_external WHERE space = ? AND target = ? AND kind = 'state'",
                &sql_args![&space.row.id, &st.id],
            )
            .await?;
        let fresh = self.space_of(&space.row.id).await?;
        self.event(
            ctx,
            &fresh,
            None,
            ObjEventType::Space,
            changes(json!({ "state": { "from": st, "to": null } })),
            record("state", &st.id),
            &format!("removed state {}", st.name),
            None,
            &[],
        )
        .await
    }

    fn put_comment<'b>(&'b self, ctx: &'b mut Ctx, p: &'b Params) -> BoxFuture<'b, Res<Value>> {
        Box::pin(self.put_comment_now(ctx, p))
    }

    async fn put_comment_now(&self, ctx: &mut Ctx, p: &Params) -> Res<Value> {
        let now = self.host.now();
        if let Some(id) = p.get("id") {
            let id = js_string(id);
            let Some(c) = sql::one(
                self.sql(),
                "SELECT * FROM obj_comments WHERE id = ?",
                &sql_args![&id],
            )
            .await?
            else {
                return Err(err(ErrorCode::NotFound, format!("no comment {id}")));
            };
            let mut c = CommentRow::from_row(&c)?;
            let found = hidden(
                "comment",
                &c.id,
                self.item(ctx, &Value::from(c.item.clone()), "item").await,
            )?;
            if c.author != ctx.caller.principal && found.role != ObjRole::Admin {
                return Err(err(
                    ErrorCode::ScopeRefused,
                    "only its author or a space admin edits a comment",
                ));
            }
            if c.deleted_at.is_some() {
                return Err(invalid("the comment is deleted"));
            }
            let body = text_param(p.get("body"), "body")?;
            if js_trim(&body).is_empty() {
                return Err(invalid("body is empty"));
            }
            self.scan(&[&body])?;
            self.sql
                .all(
                    "UPDATE obj_comments SET body = ?, edited_at = ? WHERE id = ?",
                    &sql_args![&body, now, &c.id],
                )
                .await?;
            self.event(
                ctx,
                &found.space,
                Some(&found.item),
                ObjEventType::CommentEdited,
                None,
                record("comment", &c.id),
                "edited a comment",
                None,
                &[],
            )
            .await?;
            c.body = body;
            c.edited_at = Some(now);
            return Ok(self.comment_view(&c));
        }
        let Found { item, space, .. } = self.item(ctx, arg(p, "item"), "item").await?;
        if ctx.caller.read_only {
            return Err(err(
                ErrorCode::Unauthorized,
                "this session only reads objectives",
            ));
        }
        let kind = match p.get("kind") {
            None | Some(Value::Null) => "comment",
            Some(Value::String(k)) if COMMENT_KINDS.contains(&k.as_str()) => k.as_str(),
            _ => {
                return Err(invalid("kind is comment, question, handback or decision"));
            }
        };
        let body = text_param(p.get("body"), "body")?;
        if js_trim(&body).is_empty() {
            return Err(invalid("body is empty"));
        }
        self.scan(&[&body])?;
        let mut reply: Option<String> = None;
        let reply_ref = p.get("reply_to").filter(|v| !v.is_null()).map(js_string);
        if let Some(r) = &reply_ref {
            let parent = sql::one(
                self.sql(),
                "SELECT id, item, reply_to FROM obj_comments WHERE id = ?",
                &sql_args![r],
            )
            .await?;
            let parent = match parent {
                Some(row) if row.str("item")? == item.id => row,
                _ => {
                    return Err(err(
                        ErrorCode::NotFound,
                        format!("no comment {r} on this item"),
                    ));
                }
            };
            reply = Some(match parent.opt_str("reply_to")? {
                Some(up) => up,
                None => parent.str("id")?,
            });
        }
        let id = self
            .insert_comment(
                &space,
                &item,
                &ctx.caller.principal,
                &body,
                reply.as_deref(),
                kind,
                now,
            )
            .await?
            .str("id")?;
        let mentioned = self.mentions(&body, &space).await?;
        self.event(
            ctx,
            &space,
            Some(&item),
            ObjEventType::Commented,
            None,
            record("comment", &id),
            &format!("commented: {}", squash(&body, 140)),
            None,
            &mentioned,
        )
        .await?;
        let target = self.wake_target_row(&item).await?;
        if let Some(target) = target
            && ctx.caller.kind != ObjCallerKind::Agent
        {
            let replies_to_target = match (&reply, &reply_ref) {
                (Some(reply), Some(r)) => sql::one(
                    self.sql(),
                    "SELECT 1 FROM obj_comments WHERE id IN (?, ?) AND author = ?",
                    &sql_args![reply, r, &target],
                )
                .await?
                .is_some(),
                _ => false,
            };
            if mentioned.contains(&target) || replies_to_target {
                let fresh_space = self.space_of(&space.row.id).await?;
                let fresh_item = self.item_of(&item.id).await?;
                Box::pin(self.implicit_wake(ctx, &fresh_space, &fresh_item, "comment")).await?;
            }
        }
        Ok(self.comment_view(&CommentRow {
            id,
            item: item.id.clone(),
            author: ctx.caller.principal.clone(),
            body,
            reply_to: reply,
            created_at: now,
            edited_at: None,
            deleted_at: None,
            kind: Some(kind.to_owned()),
            error: None,
        }))
    }

    async fn mentions(&self, body: &str, space: &Space) -> Res<Vec<String>> {
        let mut out = IndexSet::new();
        for r in mention_refs(body) {
            if let Some(id) = self.host.resolve(&r).await
                && self.principal_role(&id, space).await?.is_some()
            {
                out.insert(id);
            }
            if out.len() >= 32 {
                break;
            }
        }
        Ok(out.into_iter().collect())
    }

    fn put_relation<'b>(&'b self, ctx: &'b mut Ctx, p: &'b Params) -> BoxFuture<'b, Res<Value>> {
        Box::pin(self.put_relation_now(ctx, p))
    }

    async fn put_relation_now(&self, ctx: &mut Ctx, p: &Params) -> Res<Value> {
        let asked = match p.get("relation") {
            Some(Value::String(a)) if RELATION_TYPES.contains(&a.as_str()) || a == "blocked_by" => {
                a.as_str()
            }
            _ => {
                return Err(invalid(
                    "relation is blocks, blocked_by, related or duplicate",
                ));
            }
        };
        let kind = if asked == "blocked_by" {
            "blocks"
        } else {
            asked
        };
        let first = self.item(ctx, either(p, "from", "item"), "item").await?;
        let second = self.item(ctx, arg(p, "to"), "to").await?;
        let (a, b) = if asked == "blocked_by" {
            (second, first)
        } else {
            (first, second)
        };
        if a.item.id == b.item.id {
            return Err(invalid("an item relates to another item"));
        }
        if !self.can_edit(ctx, a.role, &a.space, &a.item).await?
            && !self.can_edit(ctx, b.role, &b.space, &b.item).await?
        {
            return Err(err(
                ErrorCode::ScopeRefused,
                "relating items needs edit rights on one of them",
            ));
        }
        let (src, dst) = if kind == "related" && a.item.id > b.item.id {
            (b.item.id.clone(), a.item.id.clone())
        } else {
            (a.item.id.clone(), b.item.id.clone())
        };
        let dup = sql::one(
            self.sql(),
            "SELECT * FROM obj_relations WHERE type = ? AND src = ? AND dst = ?",
            &sql_args![kind, &src, &dst],
        )
        .await?
        .map(|r| RelationRow::from_row(&r))
        .transpose()?;
        if let Some(d) = &dup
            && d.removed_at.is_none()
        {
            return self.relation_view(d, None).await;
        }
        let max = self.limits.obj_relations_max;
        for end in [&a.item.id, &b.item.id] {
            let n = self
                .count(
                    "SELECT COUNT(*) AS n FROM obj_relations WHERE (src = ? OR dst = ?) AND removed_at IS NULL",
                    &sql_args![end, end],
                )
                .await?;
            if n as u64 >= max {
                return Err(err(
                    ErrorCode::TooLarge,
                    format!(
                        "objRelationsMax: {max} relations, and this would be {}",
                        n + 1
                    ),
                ));
            }
        }
        let now = self.host.now();
        let id = dup
            .as_ref()
            .map_or_else(|| new_id("rel", now), |d| d.id.clone());
        if dup.is_some() {
            self.sql
                .all(
                    "UPDATE obj_relations SET removed_at = NULL, created_by = ?, created_at = ? WHERE id = ?",
                    &sql_args![&ctx.caller.principal, now, &id],
                )
                .await?;
        } else {
            self.sql
                .all(
                    "INSERT INTO obj_relations (id, space, type, src, dst, created_by, created_at, removed_at) VALUES (?, ?, ?, ?, ?, ?, ?, NULL)",
                    &sql_args![&id, &a.space.row.id, kind, &src, &dst, &ctx.caller.principal, now],
                )
                .await?;
        }
        let (verb, back) = match kind {
            "blocks" => ("blocks", "blocked by"),
            "duplicate" => ("duplicates", "duplicated by"),
            _ => ("relates to", "related to"),
        };
        let summary = format!("{verb} {}", self.short_id(&b.space, &b.item));
        self.event(
            ctx,
            &a.space,
            Some(&a.item),
            ObjEventType::Related,
            changes(
                json!({ "relation": { "from": null, "to": { "type": kind, "to": b.item.id } } }),
            ),
            record("relation", &id),
            &summary,
            None,
            &[],
        )
        .await?;
        let b_space = self.space_of(&b.space.row.id).await?;
        self.event(
            ctx,
            &b_space,
            Some(&b.item),
            ObjEventType::Related,
            changes(
                json!({ "relation": { "from": null, "to": { "type": kind, "from": a.item.id } } }),
            ),
            record("relation", &id),
            &format!("{back} {}", self.short_id(&a.space, &a.item)),
            None,
            &[],
        )
        .await?;
        if kind == "duplicate"
            && a.item.kind == ObjKind::Issue
            && !matches!(
                a.item.state_cat,
                ObjCategory::Completed | ObjCategory::Canceled
            )
        {
            let mut st = a.space.st.clone();
            st.sort_by(|x, y| x.position.total_cmp(&y.position));
            if let Some(canceled) = st.iter().find(|s| s.category == ObjCategory::Canceled) {
                let space = self.space_of(&a.space.row.id).await?;
                let row = self.item_of(&a.item.id).await?;
                let mut set = Params::new();
                set.insert("state".into(), canceled.id.clone().into());
                self.write(ctx, &space, ObjRole::Admin, &row, set, None)
                    .await?;
            }
        }
        self.relation_view(
            &RelationRow {
                id,
                kind: kind.to_owned(),
                src,
                dst,
                created_by: ctx.caller.principal.clone(),
                created_at: now,
                removed_at: None,
            },
            None,
        )
        .await
    }

    async fn count(&self, q: &str, args: &[SqlValue]) -> Res<i64> {
        match sql::one(self.sql(), q, args).await? {
            Some(r) => r.int("n"),
            None => Ok(0),
        }
    }

    fn put_link<'b>(&'b self, ctx: &'b mut Ctx, p: &'b Params) -> BoxFuture<'b, Res<Value>> {
        Box::pin(self.put_link_now(ctx, p))
    }

    async fn put_link_now(&self, ctx: &mut Ctx, p: &Params) -> Res<Value> {
        let out = self.put_link_record(ctx, p).await?;
        if let Some(signal) = ctx.signal.take() {
            let row = self.item_of(&signal).await?;
            let space = self.space_of(&row.space).await?;
            Box::pin(self.implicit_wake(ctx, &space, &row, "pr")).await?;
        }
        Ok(out)
    }

    async fn reconcile_link(&self, ctx: &mut Ctx, space: &Space, item: &ItemRow) -> Res<()> {
        if space.review.required() {
            let write = self.review_write(ctx)?;
            Box::pin(self.reconcile_item(&write, ctx, space, item)).await?;
        }
        Ok(())
    }

    fn put_link_record<'b>(&'b self, ctx: &'b mut Ctx, p: &'b Params) -> BoxFuture<'b, Res<Value>> {
        Box::pin(self.put_link_record_now(ctx, p))
    }

    async fn put_link_record_now(&self, ctx: &mut Ctx, p: &Params) -> Res<Value> {
        let Found { item, space, role } = self.item(ctx, arg(p, "item"), "item").await?;
        self.must_edit(ctx, role, &space, &item).await?;
        let url = str_param(p.get("url"), "url", 2048, false)?;
        let lower = url.to_ascii_lowercase();
        if !(lower.starts_with("http://")
            || lower.starts_with("https://")
            || lower.starts_with("scp:"))
        {
            return Err(invalid("url is http(s) or scp:"));
        }
        let kind = match p.get("kind") {
            None | Some(Value::Null) => "other",
            Some(Value::String(k)) if LINK_KINDS.contains(&k.as_str()) => k.as_str(),
            _ => return Err(invalid(format!("kind is {}", LINK_KINDS.join(", ")))),
        };
        if let Some(signal) = p.get("signal") {
            if !matches!(signal.as_str(), Some("review" | "comment" | "check_failed")) {
                return Err(invalid("signal is review, comment or check_failed"));
            }
            if kind != "pr" {
                return Err(invalid("a signal is for a pr link"));
            }
            ctx.signal = Some(item.id.clone());
        }
        let title = match p.get("title") {
            None => js_slice(&url, 256),
            t => str_param(t, "title", 256, false)?,
        };
        let meta = p.get("meta").cloned().unwrap_or_else(|| json!({}));
        let meta_json = js_json(&meta);
        if !meta.is_object() || meta_json.len() > 2048 {
            return Err(invalid("meta is an object of at most 2048 bytes"));
        }
        self.scan(&[&url, &title, &meta_json])?;
        let now = self.host.now();
        let existing = sql::one(
            self.sql(),
            "SELECT id, created_by, created_at, removed_at, kind, meta FROM obj_links WHERE item = ? AND url = ?",
            &sql_args![&item.id, &url],
        )
        .await?;
        let active = "SELECT COUNT(*) AS n FROM obj_links WHERE item = ? AND removed_at IS NULL";
        let max = self.limits.obj_links_max;
        if let Some(e) = &existing {
            if e.opt_int("removed_at")?.is_some()
                && self.count(active, &sql_args![&item.id]).await? as u64 >= max
            {
                let n = self.count(active, &sql_args![&item.id]).await?;
                return Err(err(
                    ErrorCode::TooLarge,
                    format!("objLinksMax: {max} links, and this would be {}", n + 1),
                ));
            }
            let id = e.str("id")?;
            let old_kind = e.str("kind")?;
            let old_meta = json_stored(e.opt_str("meta")?.as_deref(), json!({}))?;
            let before = e
                .opt_int("removed_at")?
                .is_none()
                .then_some((old_kind.as_str(), &old_meta));
            let material = review::link_changes_material(before, (kind, &meta));
            review::protect_completed(&space.review, &item, material)?;
            self.sql
                .all(
                    "UPDATE obj_links SET kind = ?, title = ?, meta = ?, updated_at = ?, removed_at = NULL WHERE id = ?",
                    &sql_args![kind, &title, &meta_json, now, &id],
                )
                .await?;
            self.event(
                ctx,
                &space,
                Some(&item),
                ObjEventType::Linked,
                changes(json!({ "link": { "from": null, "to": { "url": url, "kind": kind, "meta": js_norm(&meta) } } })),
                record("link", &id),
                &format!("updated link {title}"),
                None,
                &[],
            )
            .await?;
            if material {
                self.reconcile_link(ctx, &space, &item).await?;
            }
            return self.link_view(&LinkRow {
                id,
                item: item.id.clone(),
                url,
                kind: kind.to_owned(),
                title,
                meta: meta_json,
                created_by: e.str("created_by")?,
                created_at: e.int("created_at")?,
                updated_at: now,
            });
        }
        let n = self.count(active, &sql_args![&item.id]).await?;
        if n as u64 >= max {
            return Err(err(
                ErrorCode::TooLarge,
                format!("objLinksMax: {max} links, and this would be {}", n + 1),
            ));
        }
        review::protect_completed(&space.review, &item, true)?;
        let id = new_id("lnk", now);
        self.sql
            .all(
                "INSERT INTO obj_links (id, space, item, url, kind, title, meta, created_by, created_at, updated_at, removed_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, NULL)",
                &sql_args![
                    &id,
                    &space.row.id,
                    &item.id,
                    &url,
                    kind,
                    &title,
                    &meta_json,
                    &ctx.caller.principal,
                    now,
                    now
                ],
            )
            .await?;
        self.event(
            ctx,
            &space,
            Some(&item),
            ObjEventType::Linked,
            changes(json!({ "link": { "from": null, "to": { "url": url, "kind": kind } } })),
            record("link", &id),
            &format!("linked {kind} {title}"),
            None,
            &[],
        )
        .await?;
        self.reconcile_link(ctx, &space, &item).await?;
        self.link_view(&LinkRow {
            id,
            item: item.id.clone(),
            url,
            kind: kind.to_owned(),
            title,
            meta: meta_json,
            created_by: ctx.caller.principal.clone(),
            created_at: now,
            updated_at: now,
        })
    }

    fn put_record<'b>(
        &'b self,
        ctx: &'b mut Ctx,
        kind: ObjRecordType,
        p: &'b Params,
    ) -> BoxFuture<'b, Res<Value>> {
        Box::pin(self.put_record_now(ctx, kind, p))
    }

    async fn put_record_now(&self, ctx: &mut Ctx, kind: ObjRecordType, p: &Params) -> Res<Value> {
        use ObjRecordType as T;
        let now = self.host.now();
        let mut existing = match p.get("id") {
            None => None,
            Some(id) => Some(self.record_row(ctx, kind, id).await?),
        };
        if p.get("archived").is_some_and(|a| !a.is_boolean()) {
            return Err(invalid("archived is a boolean"));
        }
        let mut space: Option<Space> = None;
        let mut item: Option<ItemRow> = None;
        let mut role = ObjRole::Guest;
        let agent = ctx.caller.kind == ObjCallerKind::Agent;
        let owner_of = |r: &RecordRow| -> Res<Option<String>> {
            Ok(r.data()?
                .get("owner")
                .and_then(Value::as_str)
                .map(str::to_owned))
        };
        if matches!(kind, T::Milestone | T::Update) {
            let reference = match &existing {
                Some(e) => e.item.clone().map_or(Value::Null, Value::from),
                None => either(p, "item", "project").clone(),
            };
            let found = self.item(ctx, &reference, "item").await?;
            if kind == T::Milestone && found.item.kind != ObjKind::Project {
                return Err(invalid("a milestone belongs to a project"));
            }
            if kind == T::Update && found.item.kind == ObjKind::Issue {
                return Err(invalid(
                    "a status update is posted on a project or an initiative",
                ));
            }
            self.must_edit(ctx, found.role, &found.space, &found.item)
                .await?;
            if kind == T::Update
                && let Some(e) = &existing
                && e.created_by != ctx.caller.principal
                && found.role != ObjRole::Admin
            {
                return Err(err(
                    ErrorCode::ScopeRefused,
                    "only its author or a space admin edits a status update",
                ));
            }
            role = found.role;
            space = Some(found.space);
            item = Some(found.item);
        } else if kind == T::View
            && match &existing {
                Some(e) => e.space.is_none(),
                None => nullish(p.get("space")),
            }
        {
            if let Some(e) = &existing
                && owner_of(e)?.as_deref() != Some(ctx.caller.principal.as_str())
            {
                return Err(err(
                    ErrorCode::ScopeRefused,
                    "only its owner changes a view",
                ));
            }
        } else {
            let (s, r) = match &existing {
                Some(e) => {
                    let s = self
                        .space_of(e.space.as_deref().unwrap_or_default())
                        .await?;
                    let r = self
                        .role_of(&ctx.caller, &s)
                        .await?
                        .ok_or_else(|| err(ErrorCode::NotFound, format!("no {kind} {}", e.id)))?;
                    ctx.touch(&s.row.id);
                    (s, r)
                }
                None => self.space(ctx, arg(p, "space")).await?,
            };
            if kind == T::Cycle {
                self.must_admin(ctx, r, "change cycles")?;
            }
            if matches!(kind, T::Label | T::Template) && (r == ObjRole::Guest || agent) {
                return Err(err(
                    ErrorCode::ScopeRefused,
                    format!("only space members who are human, or admins, change {kind}s"),
                ));
            }
            if kind == T::View
                && let Some(e) = &existing
                && owner_of(e)?.as_deref() != Some(ctx.caller.principal.as_str())
                && r != ObjRole::Admin
            {
                return Err(err(
                    ErrorCode::ScopeRefused,
                    "only its owner or a space admin changes a view",
                ));
            }
            if kind == T::View
                && let Some(e) = &existing
                && json_stored(Some(&e.data), json!({}))?.get("shared") == Some(&Value::Bool(true))
                && (r == ObjRole::Guest || agent)
            {
                return Err(err(
                    ErrorCode::ScopeRefused,
                    "a shared view needs a human space member",
                ));
            }
            if let Some(id) = p.get("id") {
                self.maintain(ctx, &s).await?;
                existing = Some(self.record_row(ctx, kind, id).await?);
            }
            space = Some(s);
            role = r;
        }
        let mut data = match &existing {
            Some(e) => data_for_edit(&e.id, &e.data)?,
            None => Map::new(),
        };
        let fresh = existing.is_none();
        let pick = |k: &str| p.contains_key(k) || fresh;
        let field = |data: &Map<String, Value>, k: &str| shown(data.get(k));
        match kind {
            T::Label => {
                let space = space.as_ref().ok_or_else(|| invalid("space"))?;
                if pick("name") {
                    data.insert(
                        "name".into(),
                        str_param(p.get("name"), "name", 48, false)?.into(),
                    );
                }
                if pick("color") {
                    let color = match p.get("color") {
                        None | Some(Value::Null) => Value::from("#bec2c8"),
                        Some(c) => c.clone(),
                    };
                    if !is_color(&color) {
                        return Err(invalid("color is #rrggbb"));
                    }
                    data.insert("color".into(), color);
                }
                if p.contains_key("description") {
                    data.insert(
                        "description".into(),
                        str_param(p.get("description"), "description", 512, true)?.into(),
                    );
                }
                if pick("parent") {
                    let parent = p.get("parent").cloned().unwrap_or(Value::Null);
                    if !parent.is_null() {
                        let pr = self.record_row(ctx, T::Label, &parent).await?;
                        let mut nested = pr.data()?.get("parent").is_some_and(truthy);
                        if let Some(e) = &existing
                            && !nested
                        {
                            nested = pr.id == e.id
                                || self
                                    .sql
                                    .all(
                                        "SELECT * FROM obj_records WHERE space = ? AND type = 'label' AND archived_at IS NULL",
                                        &sql_args![&space.row.id],
                                    )
                                    .await?
                                    .iter()
                                    .map(RecordRow::from_row)
                                    .collect::<Res<Vec<_>>>()?
                                    .iter()
                                    .map(RecordRow::data)
                                    .collect::<Res<Vec<_>>>()?
                                    .iter()
                                    .any(|d| d.get("parent") == Some(&Value::from(e.id.as_str())));
                        }
                        if pr.space.as_deref() != Some(space.row.id.as_str()) || nested {
                            return Err(invalid("a label group is a top-level label of the space"));
                        }
                    }
                    data.insert("parent".into(), parent);
                }
                let siblings = self
                    .sql
                    .all(
                        "SELECT * FROM obj_records WHERE space = ? AND type = 'label' AND archived_at IS NULL",
                        &sql_args![&space.row.id],
                    )
                    .await?
                    .iter()
                    .map(RecordRow::from_row)
                    .collect::<Res<Vec<_>>>()?;
                for s in &siblings {
                    s.data()?;
                }
                let max = self.limits.obj_labels_max;
                let active = match p.get("archived") {
                    None => existing.as_ref().is_none_or(|e| e.archived_at.is_none()),
                    Some(v) => *v != Value::Bool(true),
                };
                let joining = active && existing.as_ref().is_none_or(|e| e.archived_at.is_some());
                if active
                    && (joining || pick("parent"))
                    && let Some(Value::String(parent)) = data.get("parent")
                {
                    let group = siblings.iter().find(|x| &x.id == parent);
                    if group.is_none_or(|g| {
                        g.data()
                            .unwrap_or_default()
                            .get("parent")
                            .is_some_and(truthy)
                    }) {
                        return Err(invalid("a label group is a top-level label of the space"));
                    }
                }
                if joining && siblings.len() as u64 >= max {
                    return Err(err(
                        ErrorCode::TooLarge,
                        format!(
                            "objLabelsMax: {max} labels, and this would be {}",
                            siblings.len() + 1
                        ),
                    ));
                }
                let name = field(&data, "name").to_lowercase();
                let taken = active
                    && siblings.iter().any(|s| {
                        let d = s.data().unwrap_or_default();
                        Some(&s.id) != existing.as_ref().map(|e| &e.id)
                            && d.get("name")
                                .map(js_string)
                                .is_some_and(|n| n.to_lowercase() == name)
                            && d.get("parent") == data.get("parent")
                    });
                if taken {
                    return Err(invalid(format!("a label {} exists", field(&data, "name"))));
                }
                let description = match data.get("description") {
                    None | Some(Value::Null) => String::new(),
                    Some(d) => js_string(d),
                };
                self.scan(&[&field(&data, "name"), &description])?;
            }
            T::Cycle => {
                let space = space.as_ref().ok_or_else(|| invalid("space"))?;
                if pick("starts_on") {
                    data.insert(
                        "starts_on".into(),
                        self.date_field(p.get("starts_on"), "starts_on")?.into(),
                    );
                }
                if pick("ends_on") {
                    data.insert(
                        "ends_on".into(),
                        self.date_field(p.get("ends_on"), "ends_on")?.into(),
                    );
                }
                if let Some(n) = p.get("name") {
                    let name = if n.is_null() {
                        Value::Null
                    } else {
                        str_param(Some(n), "name", 64, false)?.into()
                    };
                    data.insert("name".into(), name);
                }
                if fresh && nullish(data.get("name")) {
                    data.insert("name".into(), Value::Null);
                }
                if let Some(Value::String(name)) = data.get("name") {
                    self.scan(&[name.as_str()])?;
                }
                let starts = field(&data, "starts_on");
                let ends = field(&data, "ends_on");
                if ends < starts {
                    return Err(invalid("a cycle ends on or after it starts"));
                }
                let others = self
                    .sql
                    .all(
                        "SELECT * FROM obj_records WHERE space = ? AND type = 'cycle' AND archived_at IS NULL",
                        &sql_args![&space.row.id],
                    )
                    .await?
                    .iter()
                    .map(RecordRow::from_row)
                    .collect::<Res<Vec<_>>>()?;
                let mut number = 0.0_f64;
                for o in &others {
                    let d = o.data()?;
                    let n = d.get("number").map_or(f64::NAN, js_to_number);
                    number = if number.is_nan() || n.is_nan() {
                        f64::NAN
                    } else {
                        number.max(n)
                    };
                    if Some(&o.id) == existing.as_ref().map(|e| &e.id) {
                        continue;
                    }
                    let os = d.get("starts_on").and_then(Value::as_str);
                    let oe = d.get("ends_on").and_then(Value::as_str);
                    if !(lt(&ends, os) || gt(&starts, oe)) {
                        return Err(invalid("cycles of a space never overlap"));
                    }
                }
                if fresh {
                    data.insert("number".into(), js_number(number + 1.0));
                    data.insert("completed_at".into(), Value::Null);
                }
            }
            T::Milestone => {
                if pick("name") {
                    data.insert(
                        "name".into(),
                        str_param(p.get("name"), "name", 64, false)?.into(),
                    );
                }
                if pick("target_on") {
                    let v = if nullish(p.get("target_on")) {
                        Value::Null
                    } else {
                        self.date_field(p.get("target_on"), "target_on")?.into()
                    };
                    data.insert("target_on".into(), v);
                }
                if pick("description") {
                    let v = match p.get("description") {
                        None => String::new(),
                        d => str_param(d, "description", 4096, true)?,
                    };
                    data.insert("description".into(), v.into());
                }
                let description = match data.get("description") {
                    None | Some(Value::Null) => String::new(),
                    Some(d) => js_string(d),
                };
                self.scan(&[&field(&data, "name"), &description])?;
            }
            T::Update => {
                if pick("health") {
                    let h = p.get("health").and_then(Value::as_str);
                    if !matches!(h, Some("on_track" | "at_risk" | "off_track")) {
                        return Err(invalid("health is on_track, at_risk or off_track"));
                    }
                    data.insert("health".into(), h.unwrap_or_default().into());
                }
                if pick("body") {
                    let v = match p.get("body") {
                        None => String::new(),
                        b => text_param(b, "body")?,
                    };
                    data.insert("body".into(), v.into());
                }
                if !fresh {
                    data.insert("edited_at".into(), now.into());
                }
                self.scan(&[&field(&data, "body")])?;
            }
            T::View => {
                if pick("name") {
                    data.insert(
                        "name".into(),
                        str_param(p.get("name"), "name", 64, false)?.into(),
                    );
                }
                if fresh {
                    data.insert("owner".into(), ctx.caller.principal.clone().into());
                }
                if pick("shared") {
                    let shared = match p.get("shared") {
                        None | Some(Value::Null) => false,
                        Some(Value::Bool(b)) => *b,
                        Some(_) => return Err(invalid("shared is a boolean")),
                    };
                    if shared && (space.is_none() || role == ObjRole::Guest || agent) {
                        return Err(err(
                            ErrorCode::ScopeRefused,
                            "a shared view needs a human space member",
                        ));
                    }
                    data.insert("shared".into(), shared.into());
                }
                if pick("layout") {
                    let layout = match p.get("layout") {
                        None | Some(Value::Null) => Some("list"),
                        Some(l) => l.as_str(),
                    };
                    if !matches!(layout, Some("list" | "board" | "timeline")) {
                        return Err(invalid("layout is list, board or timeline"));
                    }
                    data.insert("layout".into(), layout.unwrap_or_default().into());
                }
                if pick("filter") {
                    let f = p.get("filter").cloned().unwrap_or(Value::Null);
                    let (filter, q) = match f {
                        Value::String(s) => {
                            let ObjQuery { filter, q } = parse_obj_query(&s)?;
                            (
                                json!(filter),
                                if q.is_empty() { Value::Null } else { q.into() },
                            )
                        }
                        other => (other, Value::Null),
                    };
                    let filter = if filter.is_null() {
                        Value::Null
                    } else {
                        let tree = check_filter(&filter, self.limits.obj_filter_nodes as usize)?;
                        review::check_review_filter(&tree, self.reviews_enabled())?;
                        json!(tree)
                    };
                    data.insert("filter".into(), filter);
                    data.insert("q".into(), q);
                }
                if pick("sort") {
                    let sort =
                        check_sort(p.get("sort").filter(|s| !s.is_null()).unwrap_or(&json!([])))?;
                    data.insert(
                        "sort".into(),
                        serde_json::to_value(sort).unwrap_or(Value::Null),
                    );
                }
                for g in ["group", "sub_group"] {
                    if pick(g) {
                        let v = match p.get(g) {
                            None | Some(Value::Null) => {
                                if g == "group" {
                                    Value::from("state")
                                } else {
                                    Value::Null
                                }
                            }
                            Some(v) => v.clone(),
                        };
                        if !(v.is_null() || v.as_str().is_some_and(|s| GROUPS.contains(&s))) {
                            return Err(invalid(format!("{g} is {}", GROUPS.join(", "))));
                        }
                        data.insert(g.into(), v);
                    }
                }
                if pick("show_sub_issues") {
                    let v = match p.get("show_sub_issues") {
                        None | Some(Value::Null) => Value::Bool(true),
                        Some(v) => v.clone(),
                    };
                    data.insert("show_sub_issues".into(), v);
                }
                if pick("show_completed") {
                    let v = match p.get("show_completed") {
                        None | Some(Value::Null) => Some("week"),
                        Some(v) => v.as_str(),
                    };
                    if !matches!(v, Some("all" | "week" | "none")) {
                        return Err(invalid("show_completed is all, week or none"));
                    }
                    data.insert("show_completed".into(), v.unwrap_or_default().into());
                }
                if pick("columns") {
                    let v = p.get("columns").cloned().unwrap_or(Value::Null);
                    let ok = match &v {
                        Value::Null => true,
                        Value::Array(a) => a.len() <= 32 && a.iter().all(Value::is_string),
                        _ => false,
                    };
                    if !ok {
                        return Err(invalid("columns is a list of field names"));
                    }
                    data.insert("columns".into(), v);
                }
                if fresh && let Some(space) = &space {
                    let n = self
                        .count(
                            "SELECT COUNT(*) AS n FROM obj_records WHERE space = ? AND type = 'view'",
                            &sql_args![&space.row.id],
                        )
                        .await?;
                    let max = self.limits.obj_views_max;
                    if n as u64 >= max {
                        return Err(err(
                            ErrorCode::TooLarge,
                            format!("objViewsMax: {max} views, and this would be {}", n + 1),
                        ));
                    }
                }
                self.scan(&[&field(&data, "name")])?;
            }
            T::Template => {
                if pick("name") {
                    data.insert(
                        "name".into(),
                        str_param(p.get("name"), "name", 64, false)?.into(),
                    );
                }
                if pick("kind") {
                    let k = p.get("kind").and_then(Value::as_str);
                    if !matches!(k, Some("issue" | "project")) {
                        return Err(invalid("a template is of kind issue or project"));
                    }
                    data.insert("kind".into(), k.unwrap_or_default().into());
                }
                if pick("fields") {
                    let f = match p.get("fields") {
                        None | Some(Value::Null) => json!({}),
                        Some(f) => f.clone(),
                    };
                    let ok = obj(&f).is_some_and(|m| {
                        !m.contains_key("space")
                            && !m.contains_key("kind")
                            && !m.contains_key("parent")
                    });
                    if !ok {
                        return Err(invalid(
                            "fields is an item create without space, kind and parent",
                        ));
                    }
                    if obj(&f)
                        .is_some_and(|m| m.contains_key("external") || m.contains_key("ext_key"))
                    {
                        return Err(invalid(
                            "a template carries no external entries: they name one item",
                        ));
                    }
                    data.insert("fields".into(), f);
                }
                if pick("children") {
                    let c = match p.get("children") {
                        None | Some(Value::Null) => json!([]),
                        Some(c) => c.clone(),
                    };
                    let ok = c.as_array().is_some_and(|a| {
                        a.len() <= 50
                            && a.iter().all(|x| {
                                obj(x).is_some_and(|m| {
                                    !m.contains_key("space") && !m.contains_key("parent")
                                })
                            })
                    });
                    if !ok {
                        return Err(invalid("children is a list of at most 50 item creates"));
                    }
                    if c.as_array().is_some_and(|a| {
                        a.iter().any(|x| {
                            obj(x).is_some_and(|m| {
                                m.contains_key("external") || m.contains_key("ext_key")
                            })
                        })
                    }) {
                        return Err(invalid(
                            "a template carries no external entries: they name one item",
                        ));
                    }
                    data.insert("children".into(), c);
                }
                let whole = js_json(&Value::Object(data.clone()));
                if js_len(&whole) > 262_144 {
                    return Err(err(ErrorCode::TooLarge, "a template is at most 256 KiB"));
                }
                self.scan(&[&whole])?;
            }
            _ => {}
        }
        if let Some(pos) = p.get("position")
            && js_num(pos).is_none()
        {
            return Err(invalid("position is a number"));
        }
        let position = match p.get("position").and_then(js_num) {
            Some(pos) => pos,
            None => match &existing {
                Some(e) => e.position,
                None if kind == T::Cycle => data.get("number").map_or(f64::NAN, js_to_number),
                None => now as f64,
            },
        };
        let archived = match p.get("archived") {
            None => existing.as_ref().and_then(|e| e.archived_at),
            Some(Value::Bool(true)) => {
                Some(existing.as_ref().and_then(|e| e.archived_at).unwrap_or(now))
            }
            Some(_) => None,
        };
        let data_json = js_json(&Value::Object(data.clone()));
        let id = match &existing {
            Some(e) => {
                self.sql
                    .all(
                        "UPDATE obj_records SET data = ?, position = ?, updated_at = ?, archived_at = ? WHERE id = ?",
                        &sql_args![&data_json, position, now, archived, &e.id],
                    )
                    .await?;
                e.id.clone()
            }
            None => {
                let prefix = match kind {
                    T::Label => "lbl",
                    T::Cycle => "cyc",
                    T::Milestone => "ms",
                    T::View => "viw",
                    T::Template => "tpl",
                    T::Update => "upd",
                    _ => "rec",
                };
                let id = new_id(prefix, now);
                self.sql
                    .all(
                        "INSERT INTO obj_records (id, space, item, type, position, data, created_by, created_at, updated_at, archived_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
                        &sql_args![
                            &id,
                            space.as_ref().map(|s| s.row.id.clone()),
                            item.as_ref().map(|i| i.id.clone()),
                            kind.as_str(),
                            position,
                            &data_json,
                            &ctx.caller.principal,
                            now,
                            now,
                            archived
                        ],
                    )
                    .await?;
                if kind == T::Cycle
                    && let Some(space) = &space
                {
                    let today = today_in(&space.row.timezone, now)?;
                    if field(&data, "starts_on").as_str() <= today.as_str()
                        && today.as_str() <= field(&data, "ends_on").as_str()
                    {
                        self.record_day(&id, space, &today).await?;
                    }
                }
                id
            }
        };
        let row = sql::one(
            self.sql(),
            "SELECT * FROM obj_records WHERE id = ?",
            &sql_args![&id],
        )
        .await?
        .ok_or_else(|| sql::storage(format!("record {id} is missing")))?;
        let row = RecordRow::from_row(&row)?;
        match (&item, &space) {
            (Some(item), Some(space)) if kind == T::Update => {
                let latest = sql::one(
                    self.sql(),
                    "SELECT * FROM obj_records WHERE item = ? AND type = 'update' ORDER BY created_at DESC, id DESC LIMIT 1",
                    &sql_args![&item.id],
                )
                .await?
                .ok_or_else(|| sql::storage("no latest update"))?;
                let latest = RecordRow::from_row(&latest)?;
                let health = match json_stored(Some(&latest.data), Value::Null)? {
                    Value::Object(d) => d.get("health").cloned().unwrap_or(Value::Null),
                    Value::Null => Value::from("on_track"),
                    _ => Value::Null,
                };
                let was = Value::from(item.health.map(|h| h.as_str()));
                if health != was || Some(latest.created_at) != item.health_at {
                    self.sql
                        .all(
                            "UPDATE obj_items SET health = ?, health_at = ?, version = version + 1, updated_at = ? WHERE id = ?",
                            &sql_args![health.as_str(), latest.created_at, now, &item.id],
                        )
                        .await?;
                }
                let fresh_item = self.item_of(&item.id).await?;
                let ch = if health != was {
                    changes(json!({ "health": { "from": was, "to": health } }))
                } else {
                    None
                };
                if fresh {
                    let h = js_string(&health).replacen('_', " ", 1);
                    self.event(
                        ctx,
                        space,
                        Some(&fresh_item),
                        ObjEventType::Posted,
                        ch,
                        record("update", &row.id),
                        &format!("posted an update: {h}"),
                        None,
                        &[],
                    )
                    .await?;
                } else {
                    self.event(
                        ctx,
                        space,
                        Some(&fresh_item),
                        ObjEventType::Updated,
                        ch,
                        record("update", &row.id),
                        "edited a status update",
                        None,
                        &[],
                    )
                    .await?;
                }
            }
            (_, Some(space)) if kind != T::View => {
                let target = match &item {
                    Some(i) => self.item_row(&i.id).await?,
                    None => None,
                };
                let fresh_space = self.space_of(&space.row.id).await?;
                let name = match data.get("name") {
                    None | Some(Value::Null) => String::new(),
                    Some(n) => js_string(n),
                };
                let verb = if fresh { "added" } else { "changed" };
                let summary = format!("{verb} {kind} {name}");
                self.event(
                    ctx,
                    &fresh_space,
                    target.as_ref(),
                    if target.is_some() {
                        ObjEventType::Updated
                    } else {
                        ObjEventType::Space
                    },
                    None,
                    record(kind.as_str(), &row.id),
                    js_trim(&summary),
                    None,
                    &[],
                )
                .await?;
            }
            (_, Some(space))
                if kind == T::View
                    && (data.get("shared") == Some(&Value::Bool(true))
                        || existing.as_ref().is_some_and(|e| {
                            json_or(Some(&e.data), json!({})).get("shared")
                                == Some(&Value::Bool(true))
                        })) =>
            {
                let before = existing.as_ref().map(|e| json_or(Some(&e.data), json!({})));
                let shown = if data.get("shared") == Some(&Value::Bool(true))
                    && row.archived_at.is_none()
                {
                    data.get("name")
                } else {
                    before
                        .as_ref()
                        .filter(|b| b.get("shared") == Some(&Value::Bool(true)))
                        .and_then(|b| b.get("name"))
                        .or_else(|| data.get("name"))
                };
                let name = match shown {
                    None | Some(Value::Null) => String::new(),
                    Some(n) => js_string(n),
                };
                let verb = if row.archived_at.is_some() {
                    "archived"
                } else if fresh {
                    "shared"
                } else if data.get("shared") == Some(&Value::Bool(true)) {
                    "changed"
                } else {
                    "stopped sharing"
                };
                let summary = format!("{verb} view {name}");
                self.event(
                    ctx,
                    &self.space_of(&space.row.id).await?,
                    None,
                    ObjEventType::Space,
                    None,
                    record(kind.as_str(), &row.id),
                    js_trim(&summary),
                    None,
                    &[],
                )
                .await?;
            }
            _ => {}
        }
        self.record_view(&row).await
    }

    pub(crate) fn date_field(&self, v: Option<&Value>, k: &str) -> Res<String> {
        match v {
            Some(Value::String(s)) if is_date(s) => Ok(s.clone()),
            _ => Err(invalid(format!("{k} is YYYY-MM-DD"))),
        }
    }

    /// A relation or link put by its id, as other records are: `archived: true` archives it as `obj_rm` does, otherwise it is
    /// put again.
    fn put_by_id<'b>(
        &'b self,
        ctx: &'b mut Ctx,
        kind: ObjRecordType,
        p: &'b Params,
    ) -> BoxFuture<'b, Res<Value>> {
        Box::pin(self.put_by_id_now(ctx, kind, p))
    }

    async fn put_by_id_now(&self, ctx: &mut Ctx, kind: ObjRecordType, p: &Params) -> Res<Value> {
        let Some(Value::String(id)) = p.get("id") else {
            return Err(invalid(format!("id is a {kind} id")));
        };
        let archived = match p.get("archived") {
            None => false,
            Some(Value::Bool(b)) => *b,
            Some(_) => return Err(invalid("archived is a boolean")),
        };
        let table = if kind == ObjRecordType::Relation {
            "obj_relations"
        } else {
            "obj_links"
        };
        let select = format!("SELECT * FROM {table} WHERE id = ?");
        let Some(row) = sql::one(self.sql(), &select, &sql_args![id]).await? else {
            return Err(err(ErrorCode::NotFound, format!("no {kind} {id}")));
        };
        let ends = if kind == ObjRecordType::Relation {
            vec![row.str("src")?, row.str("dst")?]
        } else {
            vec![row.str("item")?]
        };
        for end in ends {
            hidden(
                kind.as_str(),
                id,
                self.item(ctx, &Value::from(end), "item").await,
            )?;
        }
        if archived {
            let mut rm = Params::new();
            rm.insert("type".into(), kind.as_str().into());
            rm.insert("id".into(), id.clone().into());
            self.rm(ctx, &rm).await?;
            let row = sql::one(self.sql(), &select, &sql_args![id])
                .await?
                .ok_or_else(|| sql::storage(format!("{kind} {id} is gone")))?;
            return if kind == ObjRecordType::Relation {
                self.relation_view(&RelationRow::from_row(&row)?, None)
                    .await
            } else {
                self.link_view(&LinkRow::from_row(&row)?)
            };
        }
        if kind == ObjRecordType::Relation {
            let r = RelationRow::from_row(&row)?;
            let mut again = Params::new();
            again.insert("item".into(), r.src.clone().into());
            again.insert("relation".into(), r.kind.clone().into());
            again.insert("to".into(), r.dst.clone().into());
            return self.put_relation(ctx, &again).await;
        }
        let l = LinkRow::from_row(&row)?;
        if p.get("url")
            .is_some_and(|u| u.as_str() != Some(l.url.as_str()))
        {
            return Err(invalid(
                "a link's url is its identity: put a new link instead",
            ));
        }
        let mut again = Params::new();
        again.insert("kind".into(), l.kind.clone().into());
        again.insert("title".into(), l.title.clone().into());
        again.insert("meta".into(), json_stored(Some(&l.meta), json!({}))?);
        for (k, v) in p {
            if k != "id" && k != "archived" {
                again.insert(k.clone(), v.clone());
            }
        }
        again.insert("item".into(), l.item.clone().into());
        again.insert("url".into(), l.url.clone().into());
        self.put_link(ctx, &again).await
    }

    pub(crate) fn rm<'b>(&'b self, ctx: &'b mut Ctx, p: &'b Params) -> BoxFuture<'b, Res<Value>> {
        Box::pin(self.rm_now(ctx, p))
    }

    async fn rm_now(&self, ctx: &mut Ctx, p: &Params) -> Res<Value> {
        let kind = record_type(p)?;
        let now = self.host.now();
        let removed = json!({ "removed": true });
        let id = shown(p.get("id"));
        match kind {
            ObjRecordType::State => {
                self.rm_state(ctx, p).await?;
            }
            ObjRecordType::Comment => {
                let Some(c) = sql::one(
                    self.sql(),
                    "SELECT * FROM obj_comments WHERE id = ?",
                    &sql_args![&id],
                )
                .await?
                else {
                    return Err(err(ErrorCode::NotFound, format!("no comment {id}")));
                };
                let c = CommentRow::from_row(&c)?;
                let found = hidden(
                    "comment",
                    &c.id,
                    self.item(ctx, &Value::from(c.item.clone()), "item").await,
                )?;
                if c.author != ctx.caller.principal && found.role != ObjRole::Admin {
                    return Err(err(
                        ErrorCode::ScopeRefused,
                        "only its author or a space admin deletes a comment",
                    ));
                }
                if c.deleted_at.is_none() {
                    self.sql
                        .all(
                            "UPDATE obj_comments SET deleted_at = ? WHERE id = ?",
                            &sql_args![now, &c.id],
                        )
                        .await?;
                    self.event(
                        ctx,
                        &found.space,
                        Some(&found.item),
                        ObjEventType::CommentDeleted,
                        None,
                        record("comment", &c.id),
                        "deleted a comment",
                        None,
                        &[],
                    )
                    .await?;
                }
            }
            ObjRecordType::Relation => {
                let Some(r) = sql::one(
                    self.sql(),
                    "SELECT * FROM obj_relations WHERE id = ?",
                    &sql_args![&id],
                )
                .await?
                else {
                    return Err(err(ErrorCode::NotFound, format!("no relation {id}")));
                };
                let r = RelationRow::from_row(&r)?;
                let a = hidden(
                    "relation",
                    &r.id,
                    self.item(ctx, &Value::from(r.src.clone()), "item").await,
                )?;
                let b = hidden(
                    "relation",
                    &r.id,
                    self.item(ctx, &Value::from(r.dst.clone()), "item").await,
                )?;
                if r.removed_at.is_some() {
                    return Ok(removed);
                }
                if !self.can_edit(ctx, a.role, &a.space, &a.item).await?
                    && !self.can_edit(ctx, b.role, &b.space, &b.item).await?
                {
                    return Err(err(
                        ErrorCode::ScopeRefused,
                        "removing a relation needs edit rights on one end",
                    ));
                }
                self.sql
                    .all(
                        "UPDATE obj_relations SET removed_at = ? WHERE id = ?",
                        &sql_args![now, &r.id],
                    )
                    .await?;
                self.event(
                    ctx,
                    &a.space,
                    Some(&a.item),
                    ObjEventType::Unrelated,
                    changes(json!({ "relation": { "from": { "type": r.kind, "to": r.dst }, "to": null } })),
                    record("relation", &r.id),
                    &format!("no longer {} {}", r.kind, self.short_id(&b.space, &b.item)),
                    None,
                    &[],
                )
                .await?;
                let back = match r.kind.as_str() {
                    "blocks" => "blocked by",
                    "duplicate" => "duplicated by",
                    _ => "related to",
                };
                let b_space = self.space_of(&b.space.row.id).await?;
                self.event(
                    ctx,
                    &b_space,
                    Some(&b.item),
                    ObjEventType::Unrelated,
                    changes(json!({ "relation": { "from": { "type": r.kind, "from": r.src }, "to": null } })),
                    record("relation", &r.id),
                    &format!("no longer {back} {}", self.short_id(&a.space, &a.item)),
                    None,
                    &[],
                )
                .await?;
            }
            ObjRecordType::Link => {
                let Some(l) = sql::one(
                    self.sql(),
                    "SELECT * FROM obj_links WHERE id = ?",
                    &sql_args![&id],
                )
                .await?
                else {
                    return Err(err(ErrorCode::NotFound, format!("no link {id}")));
                };
                let lid = l.str("id")?;
                let url = l.str("url")?;
                let Found { item, space, role } = hidden(
                    "link",
                    &lid,
                    self.item(ctx, &Value::from(l.str("item")?), "item").await,
                )?;
                if l.opt_int("removed_at")?.is_some() {
                    return Ok(removed);
                }
                self.must_edit(ctx, role, &space, &item).await?;
                review::protect_completed(&space.review, &item, true)?;
                self.sql
                    .all(
                        "UPDATE obj_links SET removed_at = ? WHERE id = ?",
                        &sql_args![now, &lid],
                    )
                    .await?;
                self.event(
                    ctx,
                    &space,
                    Some(&item),
                    ObjEventType::Unlinked,
                    changes(json!({ "link": { "from": { "url": url }, "to": null } })),
                    record("link", &lid),
                    &format!("unlinked {url}"),
                    None,
                    &[],
                )
                .await?;
                self.reconcile_link(ctx, &space, &item).await?;
            }
            kind => {
                let mut q = Params::new();
                match p.get("id") {
                    Some(id) if !id.is_null() => {
                        q.insert("id".into(), id.clone());
                    }
                    _ => return Err(invalid("id names the record to remove")),
                }
                q.insert("archived".into(), true.into());
                self.put_record(ctx, kind, &q).await?;
            }
        }
        Ok(removed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mentions_follow_the_pattern() {
        assert_eq!(
            mention_refs("@a hi (@b), @member:c. x@d @e!? @ f @member: g"),
            vec!["a", "b", "member:c", "e", "member"]
        );
        assert_eq!(mention_refs("@local/bob."), vec!["local/bob"]);
        assert_eq!(mention_refs("\u{feff}@x"), vec!["x"]);
        assert_eq!(mention_refs("\u{85}@x"), Vec::<String>::new());
        let long = format!("@{}", "a".repeat(200));
        assert_eq!(mention_refs(&long)[0].len(), 127);
    }

    #[test]
    fn dates_are_what_date_parse_accepts() {
        for ok in ["2026-02-30", "2024-02-29", "0000-01-01", "2026-04-31"] {
            assert!(is_date(ok), "{ok}");
        }
        for bad in [
            "2026-13-01",
            "2026-00-10",
            "2026-01-00",
            "2026-01-32",
            "2026-1-01",
            "２０２６-01-01",
        ] {
            assert!(!is_date(bad), "{bad}");
        }
    }

    #[test]
    fn number_converts_as_js_does() {
        assert_eq!(js_to_number(&json!(null)), 0.0);
        assert_eq!(js_to_number(&json!(" 12 ")), 12.0);
        assert_eq!(js_to_number(&json!("")), 0.0);
        assert_eq!(js_to_number(&json!("0x10")), 16.0);
        assert_eq!(js_to_number(&json!(true)), 1.0);
        assert_eq!(js_to_number(&json!([7])), 7.0);
        assert!(js_to_number(&json!("inf")).is_nan());
        assert!(js_to_number(&json!("12px")).is_nan());
        assert!(js_to_number(&json!({})).is_nan());
        assert_eq!(js_to_number(&json!("-Infinity")), f64::NEG_INFINITY);
    }

    #[test]
    fn summaries_squash_whitespace() {
        assert_eq!(squash("  a \n\t b  ", 140), "a b");
        assert_eq!(squash(&"x".repeat(200), 140).len(), 140);
        assert_eq!(
            js_json(&json!({"a": 1.0, "b": [2.5, 3.0]})),
            r#"{"a":1,"b":[2.5,3]}"#
        );
    }
}
