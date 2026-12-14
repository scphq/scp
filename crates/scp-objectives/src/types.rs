//! The wire types of objectives (SPEC 21).
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Map, Value};
use std::collections::BTreeMap;

macro_rules! wire_enum {
    ($(#[$meta:meta])* $name:ident, $all:ident { $($variant:ident = $wire:literal),+ $(,)? }) => {
        $(#[$meta])*
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
        pub enum $name {
            $(#[serde(rename = $wire)] $variant,)+
        }
        pub const $all: &[$name] = &[$($name::$variant),+];
        impl $name {
            pub const fn as_str(self) -> &'static str {
                match self { $(Self::$variant => $wire,)+ }
            }
        }
        impl ::std::fmt::Display for $name {
            fn fmt(&self, f: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
                f.write_str(self.as_str())
            }
        }
        impl std::str::FromStr for $name {
            type Err = ();
            fn from_str(s: &str) -> Result<Self, ()> {
                match s { $($wire => Ok(Self::$variant),)+ _ => Err(()) }
            }
        }
    };
}
pub(crate) use wire_enum;

wire_enum!(ObjKind, OBJ_KINDS { Initiative = "initiative", Project = "project", Issue = "issue" });
wire_enum!(ObjCategory, OBJ_CATEGORIES {
    Triage = "triage",
    Backlog = "backlog",
    Unstarted = "unstarted",
    Started = "started",
    Completed = "completed",
    Canceled = "canceled",
});
wire_enum!(ObjStatus, OBJ_STATUSES {
    Backlog = "backlog",
    Planned = "planned",
    InProgress = "in_progress",
    Paused = "paused",
    Completed = "completed",
    Canceled = "canceled",
});
wire_enum!(ObjRole, OBJ_ROLES { Admin = "admin", Member = "member", Guest = "guest" });
wire_enum!(ObjAccess, OBJ_ACCESS { Private = "private", OrgRead = "org_read", OrgWrite = "org_write" });
wire_enum!(ObjHealth, OBJ_HEALTH { OnTrack = "on_track", AtRisk = "at_risk", OffTrack = "off_track" });
wire_enum!(ObjRecordType, OBJ_RECORD_TYPES {
    State = "state",
    Label = "label",
    Cycle = "cycle",
    Milestone = "milestone",
    View = "view",
    Template = "template",
    Comment = "comment",
    Relation = "relation",
    Link = "link",
    Update = "update",
});
wire_enum!(ObjRelationType, OBJ_RELATION_TYPES { Blocks = "blocks", Related = "related", Duplicate = "duplicate" });
wire_enum!(ObjLinkKind, OBJ_LINK_KINDS {
    Pr = "pr",
    Commit = "commit",
    Release = "release",
    Artifact = "artifact",
    Doc = "doc",
    Attachment = "attachment",
    Other = "other",
});
wire_enum!(ObjReason, OBJ_REASONS {
    Assigned = "assigned",
    Owner = "owner",
    Agent = "agent",
    Subscribed = "subscribed",
    Mention = "mention",
    Ancestor = "ancestor",
    Review = "review",
    Due = "due",
});
wire_enum!(ObjEventType, OBJ_EVENT_TYPES {
    Created = "created",
    Updated = "updated",
    State = "state",
    Assigned = "assigned",
    Moved = "moved",
    Archived = "archived",
    Unarchived = "unarchived",
    Commented = "commented",
    CommentEdited = "comment_edited",
    CommentDeleted = "comment_deleted",
    Related = "related",
    Unrelated = "unrelated",
    Linked = "linked",
    Unlinked = "unlinked",
    Posted = "posted",
    Cycle = "cycle",
    Space = "space",
    Asked = "asked",
    Answered = "answered",
    Woke = "woke",
    Chat = "chat",
    External = "external",
});
wire_enum!(ObjOp, OBJ_OPS {
    Eq = "eq",
    Neq = "neq",
    In = "in",
    Nin = "nin",
    Lt = "lt",
    Lte = "lte",
    Gt = "gt",
    Gte = "gte",
    Null = "null",
    NotNull = "not_null",
    Under = "under",
    Has = "has",
    HasAny = "has_any",
    HasAll = "has_all",
});
wire_enum!(ObjPrincipalKind, OBJ_PRINCIPAL_KINDS { Agent = "agent", Human = "human", Member = "member", System = "system" });
wire_enum!(ObjCallerKind, OBJ_CALLER_KINDS { Agent = "agent", Human = "human", Member = "member" });
wire_enum!(ObjPresence, OBJ_PRESENCES { Online = "online", Idle = "idle", Offline = "offline", Hibernated = "hibernated" });
wire_enum!(ObjSortDir, OBJ_SORT_DIRS { Asc = "asc", Desc = "desc" });
wire_enum!(ObjCycleStatus, OBJ_CYCLE_STATUSES { Upcoming = "upcoming", Current = "current", Past = "past" });
wire_enum!(ObjDecisionReason, OBJ_DECISION_REASONS {
    PeerReview = "peer_review",
    Review = "review",
    Blocked = "blocked",
    Mention = "mention",
    Unassigned = "unassigned",
});
wire_enum!(ObjReviewMode, OBJ_REVIEW_MODES { None = "none", Required = "required" });
wire_enum!(ObjReviewerClass, OBJ_REVIEWER_CLASSES {
    Human = "human",
    Orchestrator = "orchestrator",
    Either = "either",
});
wire_enum!(ObjReviewDecision, OBJ_REVIEW_DECISIONS {
    Approved = "approved",
    ChangesRequested = "changes_requested",
});
wire_enum!(ObjReviewState, OBJ_REVIEW_STATES {
    Requested = "requested",
    Approved = "approved",
    ChangesRequested = "changes_requested",
    Dismissed = "dismissed",
});
wire_enum!(ObjReviewDismissal, OBJ_REVIEW_DISMISSALS {
    Replaced = "replaced",
    MaterialChanged = "material_changed",
    PolicyChanged = "policy_changed",
    Ineligible = "ineligible",
    Canceled = "canceled",
    SpaceArchived = "space_archived",
});
wire_enum!(ObjAgentsEdit, OBJ_AGENTS_EDIT { Own = "own", All = "all" });
wire_enum!(ObjMirrorDirection, OBJ_MIRROR_DIRECTIONS { In = "in", Out = "out", Both = "both" });
wire_enum!(ObjMirrorOwner, OBJ_MIRROR_OWNERS { Scp = "scp", External = "external" });

/// An item's or record's entry in one external system (SPEC 21.12).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ObjExternal {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub synced_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub synced_at: Option<String>,
}

/// Entries by system name; `key` is an item's `ext_key`.
pub type ObjExternalMap = BTreeMap<String, ObjExternal>;

/// A space's mirror of one external system (SPEC 21.12).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ObjMirrorSettings {
    pub enabled: bool,
    pub direction: ObjMirrorDirection,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        serialize_with = "js_order_opt"
    )]
    pub owns: Option<BTreeMap<String, ObjMirrorOwner>>,
}

/// An array index as JavaScript orders an object's keys: a canonical decimal below 2^32 - 1.
fn js_index(k: &str) -> Option<u32> {
    (!k.is_empty() && (k == "0" || !k.starts_with('0')) && k.bytes().all(|b| b.is_ascii_digit()))
        .then(|| k.parse::<u32>().ok())
        .flatten()
        .filter(|n| *n < u32::MAX)
}

/// A map keyed by name in the order a JavaScript object of the sorted entries has: array indices ascending, then the rest.
pub fn js_order<S: serde::Serializer, V: Serialize>(
    m: &BTreeMap<String, V>,
    s: S,
) -> Result<S::Ok, S::Error> {
    use serde::ser::SerializeMap;
    let mut entries: Vec<_> = m.iter().collect();
    entries.sort_by(|a, b| match (js_index(a.0), js_index(b.0)) {
        (Some(x), Some(y)) => x.cmp(&y),
        (Some(_), None) => std::cmp::Ordering::Less,
        (None, Some(_)) => std::cmp::Ordering::Greater,
        (None, None) => a.0.cmp(b.0),
    });
    let mut out = s.serialize_map(Some(entries.len()))?;
    for (k, v) in entries {
        out.serialize_entry(k, v)?;
    }
    out.end()
}

fn js_order_opt<S: serde::Serializer, V: Serialize>(
    m: &Option<BTreeMap<String, V>>,
    s: S,
) -> Result<S::Ok, S::Error> {
    match m {
        Some(m) => js_order(m, s),
        None => s.serialize_none(),
    }
}

/// A number as JS prints it: an integral float without its `.0`.
pub fn js_number(f: f64) -> Value {
    if f.fract() == 0.0 && f.abs() < 9.007_199_254_740_992e15 {
        Value::from(f as i64)
    } else {
        serde_json::Number::from_f64(f).map_or(Value::Null, Value::Number)
    }
}

pub(crate) fn js_f64<S: serde::Serializer>(f: &f64, s: S) -> Result<S::Ok, S::Error> {
    js_number(*f).serialize(s)
}

pub(crate) fn js_opt_f64<S: serde::Serializer>(f: &Option<f64>, s: S) -> Result<S::Ok, S::Error> {
    f.map(js_number).serialize(s)
}

/// Deserializes a field that may be absent (`None`), `null` (`Some(None)`) or set.
pub(crate) fn nullable<'de, D: Deserializer<'de>, T: Deserialize<'de>>(
    d: D,
) -> Result<Option<Option<T>>, D::Error> {
    Option::<T>::deserialize(d).map(Some)
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ObjAgentStatus {
    pub state: String,
    pub note: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ObjPrincipalView {
    pub id: String,
    pub kind: ObjPrincipalKind,
    pub address: Option<String>,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub presence: Option<ObjPresence>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "nullable"
    )]
    pub harness: Option<Option<String>>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "nullable"
    )]
    pub status: Option<Option<ObjAgentStatus>>,
}

pub type ObjPrincipals = BTreeMap<String, ObjPrincipalView>;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ObjState {
    pub id: String,
    pub name: String,
    pub category: ObjCategory,
    pub color: String,
    #[serde(serialize_with = "js_f64")]
    pub position: f64,
    pub needs_human: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ObjCycleSettings {
    pub weeks: u32,
    pub starts_on: String,
    pub upcoming: u32,
    pub rollover: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case", deny_unknown_fields)]
pub enum ObjReviewPolicy {
    #[default]
    None,
    Required {
        reviewer: ObjReviewerClass,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        default_reviewer: Option<String>,
    },
}

impl ObjReviewPolicy {
    pub fn mode(&self) -> ObjReviewMode {
        match self {
            Self::None => ObjReviewMode::None,
            Self::Required { .. } => ObjReviewMode::Required,
        }
    }

    pub fn required(&self) -> bool {
        matches!(self, Self::Required { .. })
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ObjReview {
    pub id: String,
    pub item: String,
    pub requested_by: String,
    pub reviewer: String,
    pub version: u64,
    pub material: String,
    pub generation: u64,
    pub request_seq: u64,
    pub requested_at: String,
    pub request_note: Option<String>,
    pub state: ObjReviewState,
    pub decided_at: Option<String>,
    pub decision: Option<ObjReviewDecision>,
    pub comment: Option<String>,
    pub dismissed_at: Option<String>,
    pub dismissal: Option<ObjReviewDismissal>,
    pub used_version: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ObjReviewLatest {
    pub id: String,
    pub reviewer: String,
    pub requested_by: String,
    pub version: u64,
    pub material: String,
    pub state: ObjReviewState,
    pub used_version: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ObjReviewSummary {
    pub mode: ObjReviewMode,
    pub material: String,
    pub latest: Option<ObjReviewLatest>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ObjSpaceSettings {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review: Option<ObjReviewPolicy>,
    pub agents_edit: ObjAgentsEdit,
    pub notify_ancestors: bool,
    pub update_stale_days: u32,
    pub default_state: String,
    pub triage_state: String,
    pub repo: Option<String>,
    pub fleet: bool,
    pub chat_retention_days: u32,
    /// where the fleet reads a space's pull requests: `gh`, or none
    pub pr_source: Option<String>,
    /// the space's mirrors, by system name (SPEC 21.12)
    #[serde(default, serialize_with = "js_order")]
    pub mirrors: BTreeMap<String, ObjMirrorSettings>,
}

/// The settable subset of [`ObjSpaceSettings`].
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ObjSpaceSettingsPatch {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review: Option<ObjReviewPolicy>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agents_edit: Option<ObjAgentsEdit>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notify_ancestors: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub update_stale_days: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_state: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub triage_state: Option<String>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "nullable"
    )]
    pub repo: Option<Option<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fleet: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chat_retention_days: Option<u32>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "nullable"
    )]
    pub pr_source: Option<Option<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mirrors: Option<BTreeMap<String, ObjMirrorSettings>>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ObjMember {
    pub principal: String,
    pub role: ObjRole,
    pub tree: bool,
    pub added_by: String,
    pub added_at: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ObjRollup {
    #[serde(serialize_with = "js_f64")]
    pub issues: f64,
    #[serde(serialize_with = "js_f64")]
    pub completed: f64,
    #[serde(serialize_with = "js_f64")]
    pub started: f64,
    #[serde(serialize_with = "js_f64")]
    pub canceled: f64,
    #[serde(serialize_with = "js_f64")]
    pub points: f64,
    #[serde(serialize_with = "js_f64")]
    pub points_completed: f64,
    #[serde(serialize_with = "js_f64")]
    pub points_started: f64,
    #[serde(serialize_with = "js_f64")]
    pub points_canceled: f64,
    #[serde(serialize_with = "js_f64")]
    pub progress: f64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ObjLabel {
    pub id: String,
    pub space: String,
    pub name: String,
    pub color: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub parent: Option<String>,
    pub created_by: String,
    pub created_at: String,
    pub updated_at: String,
    pub archived_at: Option<String>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ObjCycleDay {
    pub date: String,
    #[serde(serialize_with = "js_f64")]
    pub points: f64,
    #[serde(serialize_with = "js_f64")]
    pub points_completed: f64,
    #[serde(serialize_with = "js_f64")]
    pub points_started: f64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ObjCycleRollup {
    #[serde(flatten)]
    pub rollup: ObjRollup,
    #[serde(serialize_with = "js_f64")]
    pub scope_added: f64,
    pub history: Vec<ObjCycleDay>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ObjCycleView {
    pub id: String,
    pub space: String,
    pub number: u64,
    pub name: Option<String>,
    pub starts_on: String,
    pub ends_on: String,
    pub status: ObjCycleStatus,
    pub rollup: ObjCycleRollup,
    pub completed_at: Option<String>,
    pub created_by: String,
    pub created_at: String,
    pub updated_at: String,
    pub archived_at: Option<String>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ObjCounts {
    pub items: u64,
    pub open: u64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ObjSpaceView {
    pub id: String,
    pub address: String,
    pub slug: String,
    pub key: String,
    pub name: String,
    pub description: String,
    pub access: ObjAccess,
    pub timezone: String,
    pub cycles: Option<ObjCycleSettings>,
    pub settings: ObjSpaceSettings,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub members: Option<Vec<ObjMember>>,
    pub role: Option<ObjRole>,
    pub counts: ObjCounts,
    pub seq: u64,
    pub states: Vec<ObjState>,
    pub labels: Vec<ObjLabel>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub labels_truncated: bool,
    pub current_cycle: Option<ObjCycleView>,
    pub created_at: String,
    pub created_by: String,
    pub archived_at: Option<String>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ObjItemView {
    pub id: String,
    pub kind: ObjKind,
    pub space: String,
    pub number: u64,
    pub short_id: String,
    pub address: String,
    pub slug: Option<String>,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub excerpt: Option<String>,
    pub state: Option<String>,
    pub status: Option<ObjStatus>,
    pub state_category: ObjCategory,
    pub priority: u8,
    #[serde(serialize_with = "js_opt_f64")]
    pub estimate: Option<f64>,
    pub due: Option<String>,
    pub start_on: Option<String>,
    pub target_on: Option<String>,
    pub labels: Vec<String>,
    pub owner: Option<String>,
    pub agent: Option<String>,
    pub parent: Option<String>,
    pub project: Option<String>,
    pub cycle: Option<String>,
    pub milestone: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub members: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub initiatives: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub projects: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hidden_projects: Option<u64>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub projects_truncated: bool,
    pub rank: String,
    pub ext_key: Option<String>,
    #[serde(default, serialize_with = "js_order")]
    pub external: ObjExternalMap,
    pub last_agent: Option<String>,
    pub health: Option<ObjHealth>,
    pub health_at: Option<String>,
    pub health_stale: bool,
    pub overdue: bool,
    pub rollup: Option<ObjRollup>,
    pub subscribers: u64,
    pub subscribed: bool,
    pub blocked: bool,
    pub relations_count: u64,
    pub comments_count: u64,
    pub links_count: u64,
    pub creator: String,
    pub created_at: String,
    pub updated_at: String,
    pub started_at: Option<String>,
    pub completed_at: Option<String>,
    pub canceled_at: Option<String>,
    pub archived_at: Option<String>,
    pub version: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decision_reason: Option<ObjDecisionReason>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review: Option<ObjReviewSummary>,
    /// fields a method adds beside the view, such as `relation` in a context's related items
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ObjChange {
    pub from: Value,
    pub to: Value,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ObjEventRecord {
    #[serde(rename = "type")]
    pub kind: String,
    pub id: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ObjEvent {
    pub id: String,
    pub space: String,
    pub seq: u64,
    pub at: String,
    pub actor: String,
    pub item: Option<String>,
    #[serde(rename = "type")]
    pub kind: ObjEventType,
    pub changes: Option<BTreeMap<String, ObjChange>>,
    pub record: Option<ObjEventRecord>,
    pub summary: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ObjItemRef {
    pub id: String,
    pub short_id: String,
    pub address: String,
    pub title: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ObjNotification {
    pub id: String,
    pub principal: String,
    pub item: ObjItemRef,
    pub event: String,
    pub seq: u64,
    pub reason: ObjReason,
    pub actor: String,
    pub summary: String,
    pub created_at: String,
    pub read_at: Option<String>,
    pub snoozed_until: Option<String>,
    pub archived_at: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ObjCond {
    pub field: String,
    pub op: ObjOp,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<Value>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum ObjFilter {
    And { and: Vec<ObjFilter> },
    Or { or: Vec<ObjFilter> },
    Not { not: Box<ObjFilter> },
    Cond(ObjCond),
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ObjSort {
    pub field: String,
    pub dir: ObjSortDir,
}

/// Who calls an objectives method: a principal, with the home's steward right.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ObjCaller {
    pub principal: String,
    pub kind: ObjCallerKind,
    pub steward: bool,
    /// an unscoped observer or a scoped dashboard session: reads only
    #[serde(
        default,
        rename = "readOnly",
        skip_serializing_if = "std::ops::Not::not"
    )]
    pub read_only: bool,
}

/// The limits of objectives (SPEC Appendix D), as `hello` reports them.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ObjLimits {
    pub obj_spaces_max: u64,
    pub obj_items_max: u64,
    pub obj_depth_max: u64,
    pub obj_batch_ops: u64,
    pub obj_filter_nodes: u64,
    pub obj_page_max: u64,
    pub obj_inbox_max: u64,
    pub obj_members_max: u64,
    pub obj_labels_max: u64,
    pub obj_relations_max: u64,
    pub obj_links_max: u64,
    pub obj_views_max: u64,
}

pub const OBJ_LIMITS: ObjLimits = ObjLimits {
    obj_spaces_max: 256,
    obj_items_max: 1_000_000,
    obj_depth_max: 16,
    obj_batch_ops: 100,
    obj_filter_nodes: 64,
    obj_page_max: 200,
    obj_inbox_max: 10_000,
    obj_members_max: 1000,
    obj_labels_max: 1000,
    obj_relations_max: 256,
    obj_links_max: 256,
    obj_views_max: 500,
};

impl Default for ObjLimits {
    fn default() -> Self {
        OBJ_LIMITS
    }
}

impl ObjLimits {
    /// The limits as `hello`'s `limits` object.
    pub fn to_map(&self) -> Map<String, Value> {
        match serde_json::to_value(self) {
            Ok(Value::Object(map)) => map,
            _ => Map::new(),
        }
    }
}
