//! The engine's table rows, read from [`Row`]s.
use super::{
    Res, json_stored,
    query::js_normalize,
    sql::{Row, storage},
};
use crate::types::{
    ObjAccess, ObjAgentsEdit, ObjCategory, ObjCycleSettings, ObjSpaceSettings, ObjState,
};
use indexmap::IndexMap;
use serde::de::{MapAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::{Value, json, value::RawValue};
use std::{fmt, str::FromStr};

fn parse<T: FromStr>(row: &Row, column: &str) -> Res<T> {
    let text = row.str(column)?;
    T::from_str(&text).map_err(|_| super::sql::storage(format!("{column} holds {text:?}")))
}

fn opt_parse<T: FromStr>(row: &Row, column: &str) -> Res<Option<T>> {
    match row.opt_str(column)? {
        None => Ok(None),
        Some(text) => T::from_str(&text)
            .map(Some)
            .map_err(|_| super::sql::storage(format!("{column} holds {text:?}"))),
    }
}

/// Keep stored key order and borrow unknown values verbatim, including numeric literals.
#[derive(Default)]
struct SettingsObject<'a> {
    fields: IndexMap<String, &'a RawValue>,
}

impl<'de> Deserialize<'de> for SettingsObject<'de> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct SettingsVisitor;

        impl<'a> Visitor<'a> for SettingsVisitor {
            type Value = SettingsObject<'a>;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a settings object")
            }

            fn visit_map<A: MapAccess<'a>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut fields = IndexMap::new();
                while let Some((key, raw)) = map.next_entry()? {
                    fields.insert(key, raw);
                }
                Ok(SettingsObject { fields })
            }
        }

        deserializer.deserialize_map(SettingsVisitor)
    }
}

impl Serialize for SettingsObject<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_map(&self.fields)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct SpaceRow {
    pub id: String,
    pub slug: String,
    pub key: String,
    pub name: String,
    pub description: String,
    pub access: ObjAccess,
    pub timezone: String,
    pub cycles: Option<String>,
    pub settings: String,
    pub states: String,
    pub next_number: i64,
    pub seq: i64,
    pub checked_on: Option<String>,
    pub created_at: i64,
    pub created_by: String,
    pub archived_at: Option<i64>,
}

impl SpaceRow {
    pub fn from_row(r: &Row) -> Res<Self> {
        Ok(Self {
            id: r.str("id")?,
            slug: r.str("slug")?,
            key: r.str("key")?,
            name: r.str("name")?,
            description: r.str("description")?,
            access: parse(r, "access")?,
            timezone: r.str("timezone")?,
            cycles: r.opt_str("cycles")?,
            settings: r.str("settings")?,
            states: r.str("states")?,
            next_number: r.int("next_number")?,
            seq: r.int("seq")?,
            checked_on: r.opt_str("checked_on")?,
            created_at: r.int("created_at")?,
            created_by: r.str("created_by")?,
            archived_at: r.opt_int("archived_at")?,
        })
    }

    fn settings_object(text: &str) -> Res<SettingsObject<'_>> {
        if text.is_empty() {
            return Ok(SettingsObject::default());
        }
        serde_json::from_str::<Option<_>>(text)
            .map(Option::unwrap_or_default)
            .map_err(|e| storage(format!("space settings: {e}")))
    }

    pub(super) fn updated_settings(&self, settings: &ObjSpaceSettings) -> Res<String> {
        let bad = |e| storage(format!("serialize space settings: {e}"));
        let known = serde_json::to_string(settings).map_err(bad)?;
        let mut merged = Self::settings_object(&known)?;
        for (key, raw) in Self::settings_object(&self.settings)?.fields {
            merged.fields.entry(key).or_insert(raw);
        }
        serde_json::to_string(&merged).map_err(bad)
    }
}

pub fn default_settings() -> ObjSpaceSettings {
    ObjSpaceSettings {
        agents_edit: ObjAgentsEdit::Own,
        notify_ancestors: true,
        update_stale_days: 14,
        default_state: "backlog".into(),
        triage_state: "triage".into(),
        repo: None,
        fleet: true,
        chat_retention_days: 30,
        pr_source: None,
        mirrors: Default::default(),
    }
}

pub fn default_states() -> Vec<ObjState> {
    let s = |id: &str,
             name: &str,
             category: ObjCategory,
             color: &str,
             position: f64,
             needs_human: bool| ObjState {
        id: id.into(),
        name: name.into(),
        category,
        color: color.into(),
        position,
        needs_human,
        description: None,
        extra: Default::default(),
    };
    vec![
        s(
            "triage",
            "Triage",
            ObjCategory::Triage,
            "#fc7840",
            0.0,
            true,
        ),
        s(
            "backlog",
            "Backlog",
            ObjCategory::Backlog,
            "#bec2c8",
            1.0,
            false,
        ),
        s(
            "todo",
            "Todo",
            ObjCategory::Unstarted,
            "#e2e2e2",
            2.0,
            false,
        ),
        s(
            "in_progress",
            "In Progress",
            ObjCategory::Started,
            "#f2c94c",
            3.0,
            false,
        ),
        s(
            "in_review",
            "In Review",
            ObjCategory::Started,
            "#0f783c",
            4.0,
            true,
        ),
        s(
            "blocked",
            "Blocked",
            ObjCategory::Started,
            "#eb5757",
            5.0,
            true,
        ),
        s(
            "done",
            "Done",
            ObjCategory::Completed,
            "#5e6ad2",
            6.0,
            false,
        ),
        s(
            "canceled",
            "Canceled",
            ObjCategory::Canceled,
            "#95a2b3",
            7.0,
            false,
        ),
    ]
}

/// A space with its states, settings and cycle settings parsed.
#[derive(Clone, Debug, PartialEq)]
pub struct Space {
    pub row: SpaceRow,
    pub st: Vec<ObjState>,
    pub set: ObjSpaceSettings,
    pub cyc: Option<ObjCycleSettings>,
}

impl Space {
    /// `load(row)`: stored settings over the defaults. A stored value of the wrong shape is a storage failure, never
    /// silently the defaults.
    pub fn load(row: SpaceRow) -> Res<Self> {
        let bad =
            |what: &str, e: serde_json::Error| storage(format!("space {} {what}: {e}", row.id));
        let st = serde_json::from_value(js_normalize(json_stored(Some(&row.states), json!([]))?))
            .map_err(|e| bad("states", e))?;
        let mut set = match serde_json::to_value(default_settings()) {
            Ok(Value::Object(m)) => m,
            _ => Default::default(),
        };
        for (key, raw) in SpaceRow::settings_object(&row.settings)?.fields {
            if let Some(value) = set.get_mut(&key) {
                *value =
                    js_normalize(serde_json::from_str(raw.get()).map_err(|e| bad("settings", e))?);
            }
        }
        let set = serde_json::from_value(Value::Object(set)).map_err(|e| bad("settings", e))?;
        let cyc = serde_json::from_value(js_normalize(json_stored(
            row.cycles.as_deref(),
            Value::Null,
        )?))
        .map_err(|e| bad("cycles", e))?;
        Ok(Self { row, st, set, cyc })
    }

    pub fn from_row(r: &Row) -> Res<Self> {
        Self::load(SpaceRow::from_row(r)?)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ItemRow {
    pub id: String,
    pub space: String,
    pub number: i64,
    pub kind: crate::types::ObjKind,
    pub slug: Option<String>,
    pub title: String,
    pub body: String,
    pub state: Option<String>,
    pub status: Option<crate::types::ObjStatus>,
    pub state_cat: ObjCategory,
    pub priority: i64,
    pub prio_rank: i64,
    pub estimate: Option<f64>,
    pub due: Option<String>,
    pub start_on: Option<String>,
    pub target_on: Option<String>,
    pub owner: Option<String>,
    pub agent: Option<String>,
    pub creator: String,
    pub parent: Option<String>,
    pub project: Option<String>,
    pub path: String,
    pub depth: i64,
    pub cycle: Option<String>,
    pub milestone: Option<String>,
    pub members: Option<String>,
    pub rank: String,
    pub ext_key: Option<String>,
    pub last_agent: Option<String>,
    pub health: Option<crate::types::ObjHealth>,
    pub health_at: Option<i64>,
    pub r_issues: f64,
    pub r_completed: f64,
    pub r_started: f64,
    pub r_canceled: f64,
    pub p_total: f64,
    pub p_completed: f64,
    pub p_started: f64,
    pub p_canceled: f64,
    pub created_at: i64,
    pub updated_at: i64,
    pub started_at: Option<i64>,
    pub completed_at: Option<i64>,
    pub canceled_at: Option<i64>,
    pub archived_at: Option<i64>,
    pub version: i64,
}

impl ItemRow {
    pub fn from_row(r: &Row) -> Res<Self> {
        Ok(Self {
            id: r.str("id")?,
            space: r.str("space")?,
            number: r.int("number")?,
            kind: parse(r, "kind")?,
            slug: r.opt_str("slug")?,
            title: r.str("title")?,
            body: r.str("body")?,
            state: r.opt_str("state")?,
            status: opt_parse(r, "status")?,
            state_cat: parse(r, "state_cat")?,
            priority: r.int("priority")?,
            prio_rank: r.int("prio_rank")?,
            estimate: r.opt_num("estimate")?,
            due: r.opt_str("due")?,
            start_on: r.opt_str("start_on")?,
            target_on: r.opt_str("target_on")?,
            owner: r.opt_str("owner")?,
            agent: r.opt_str("agent")?,
            creator: r.str("creator")?,
            parent: r.opt_str("parent")?,
            project: r.opt_str("project")?,
            path: r.str("path")?,
            depth: r.int("depth")?,
            cycle: r.opt_str("cycle")?,
            milestone: r.opt_str("milestone")?,
            members: r.opt_str("members")?,
            rank: r.str("rank")?,
            ext_key: r.opt_str("ext_key")?,
            last_agent: r.opt_str("last_agent")?,
            health: opt_parse(r, "health")?,
            health_at: r.opt_int("health_at")?,
            r_issues: r.num("r_issues")?,
            r_completed: r.num("r_completed")?,
            r_started: r.num("r_started")?,
            r_canceled: r.num("r_canceled")?,
            p_total: r.num("p_total")?,
            p_completed: r.num("p_completed")?,
            p_started: r.num("p_started")?,
            p_canceled: r.num("p_canceled")?,
            created_at: r.int("created_at")?,
            updated_at: r.int("updated_at")?,
            started_at: r.opt_int("started_at")?,
            completed_at: r.opt_int("completed_at")?,
            canceled_at: r.opt_int("canceled_at")?,
            archived_at: r.opt_int("archived_at")?,
            version: r.int("version")?,
        })
    }

    /// `pathIds(path)`: the ancestors and the item, root first.
    pub fn path_ids(&self) -> Vec<&str> {
        self.path.split('/').filter(|s| !s.is_empty()).collect()
    }
}

/// The eight rollup counters: issues, completed, started, canceled, then the same in points.
pub type Counters = [f64; 8];
pub const ZERO: Counters = [0.0; 8];

/// What an item adds to its ancestors' rollups.
pub fn contribution(
    kind: crate::types::ObjKind,
    archived_at: Option<i64>,
    state_cat: ObjCategory,
    estimate: Option<f64>,
) -> Counters {
    if kind != crate::types::ObjKind::Issue || archived_at.is_some() {
        return ZERO;
    }
    let w = estimate.unwrap_or(1.0);
    let is = |c: ObjCategory| if state_cat == c { 1.0 } else { 0.0 };
    [
        1.0,
        is(ObjCategory::Completed),
        is(ObjCategory::Started),
        is(ObjCategory::Canceled),
        w,
        is(ObjCategory::Completed) * w,
        is(ObjCategory::Started) * w,
        is(ObjCategory::Canceled) * w,
    ]
}

pub fn counters_of(r: &ItemRow) -> Counters {
    [
        r.r_issues,
        r.r_completed,
        r.r_started,
        r.r_canceled,
        r.p_total,
        r.p_completed,
        r.p_started,
        r.p_canceled,
    ]
}

pub fn add(a: Counters, b: Counters, sign: f64) -> Counters {
    std::array::from_fn(|i| a[i] + sign * b[i])
}

/// `rollupOf(c)`, as JSON numbers the way JS prints them.
pub fn rollup_of(c: Counters) -> crate::types::ObjRollup {
    let denom = c[4] - c[7];
    crate::types::ObjRollup {
        issues: c[0],
        completed: c[1],
        started: c[2],
        canceled: c[3],
        points: c[4],
        points_completed: c[5],
        points_started: c[6],
        points_canceled: c[7],
        progress: if denom > 0.0 { c[5] / denom } else { 0.0 },
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct RecordRow {
    pub id: String,
    pub space: Option<String>,
    pub item: Option<String>,
    pub kind: crate::types::ObjRecordType,
    pub position: f64,
    pub data: String,
    pub created_by: String,
    pub created_at: i64,
    pub updated_at: i64,
    pub archived_at: Option<i64>,
}

impl RecordRow {
    pub fn from_row(r: &Row) -> Res<Self> {
        Ok(Self {
            id: r.str("id")?,
            space: r.opt_str("space")?,
            item: r.opt_str("item")?,
            kind: parse(r, "type")?,
            position: r.num("position")?,
            data: r.str("data")?,
            created_by: r.str("created_by")?,
            created_at: r.int("created_at")?,
            updated_at: r.int("updated_at")?,
            archived_at: r.opt_int("archived_at")?,
        })
    }

    /// Its stored data; data that does not parse is a storage failure, never an empty record.
    pub fn data(&self) -> Res<Value> {
        json_stored(Some(&self.data), json!({}))
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ChatRow {
    pub id: String,
    pub space: String,
    pub item: String,
    pub started_by: String,
    pub harness: Option<String>,
    pub mode: String,
    pub machine: Option<String>,
    pub source: String,
    pub endpoint: String,
    pub endpoint_id: Option<String>,
    pub launch_hash: String,
    pub state: String,
    pub reason: Option<String>,
    pub at_seq: i64,
    pub created_at: i64,
    pub last_at: i64,
    pub ended_at: Option<i64>,
    pub purged_at: Option<i64>,
}

impl ChatRow {
    pub fn from_row(r: &Row) -> Res<Self> {
        Ok(Self {
            id: r.str("id")?,
            space: r.str("space")?,
            item: r.str("item")?,
            started_by: r.str("started_by")?,
            harness: r.opt_str("harness")?,
            mode: r.str("mode")?,
            machine: r.opt_str("machine")?,
            source: r.str("source")?,
            endpoint: r.str("endpoint")?,
            endpoint_id: r.opt_str("endpoint_id")?,
            launch_hash: r.str("launch_hash")?,
            state: r.str("state")?,
            reason: r.opt_str("reason")?,
            at_seq: r.int("at_seq")?,
            created_at: r.int("created_at")?,
            last_at: r.int("last_at")?,
            ended_at: r.opt_int("ended_at")?,
            purged_at: r.opt_int("purged_at")?,
        })
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct EventRow {
    pub space: String,
    pub seq: i64,
    pub id: String,
    pub at: i64,
    pub actor: String,
    pub item: Option<String>,
    pub kind: crate::types::ObjEventType,
    pub changes: Option<String>,
    pub record: Option<String>,
    pub summary: String,
}

impl EventRow {
    pub fn from_row(r: &Row) -> Res<Self> {
        Ok(Self {
            space: r.str("space")?,
            seq: r.int("seq")?,
            id: r.str("id")?,
            at: r.int("at")?,
            actor: r.str("actor")?,
            item: r.opt_str("item")?,
            kind: parse(r, "type")?,
            changes: r.opt_str("changes")?,
            record: r.opt_str("record")?,
            summary: r.str("summary")?,
        })
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct NotifRow {
    pub id: String,
    pub principal: String,
    pub space: String,
    pub item: String,
    pub event: String,
    pub seq: i64,
    pub reason: crate::types::ObjReason,
    pub actor: String,
    pub summary: String,
    pub created_at: i64,
    pub read_at: Option<i64>,
    pub snoozed_until: Option<i64>,
    pub archived_at: Option<i64>,
}

impl NotifRow {
    pub fn from_row(r: &Row) -> Res<Self> {
        Ok(Self {
            id: r.str("id")?,
            principal: r.str("principal")?,
            space: r.str("space")?,
            item: r.str("item")?,
            event: r.str("event")?,
            seq: r.int("seq")?,
            reason: parse(r, "reason")?,
            actor: r.str("actor")?,
            summary: r.str("summary")?,
            created_at: r.int("created_at")?,
            read_at: r.opt_int("read_at")?,
            snoozed_until: r.opt_int("snoozed_until")?,
            archived_at: r.opt_int("archived_at")?,
        })
    }
}
