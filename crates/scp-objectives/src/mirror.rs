//! The mirror interface (SPEC 21.12): a seam for syncing objectives with an external tracker. Types and the trait only;
//! a sync runner drives an [`ObjMirror`] through an [`crate::ObjectivesClient`].
use crate::types::{ObjEvent, ObjExternal, ObjItemView};
use async_trait::async_trait;
use scp_core::protocol::RelayError;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

crate::types::wire_enum!(
    /// What a mirrored change is about: an item, or a record of a type.
    ObjMirrorKind, OBJ_MIRROR_KINDS {
    Item = "item",
    State = "state",
    Label = "label",
    Cycle = "cycle",
    Milestone = "milestone",
    Template = "template",
    Comment = "comment",
    Relation = "relation",
    Link = "link",
    Update = "update",
});

/// One change read from the external system.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ObjMirrorChange<Ext> {
    pub kind: ObjMirrorKind,
    /// the entry as SCP stores it under the mirror's system: the external id, and the version this change brings
    pub external: ObjExternal,
    /// the external record as the system holds it after the change
    pub data: Ext,
    /// the external system removed it
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub removed: bool,
}

/// A page of external changes, and the cursor to pull from next.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ObjMirrorPull<Ext> {
    pub changes: Vec<ObjMirrorChange<Ext>>,
    pub cursor: Option<String>,
}

/// An external record in SCP's terms: the item fields the mirror maps, or a record's `obj_put` fields.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ObjMirrorMapped {
    pub kind: ObjMirrorKind,
    pub fields: Map<String, Value>,
}

/// What `push` did with an event: the entry its target now has in the external system.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ObjMirrorPushed {
    pub kind: ObjMirrorKind,
    /// the item or record id in SCP
    pub target: String,
    pub external: ObjExternal,
    /// the item version pushed: a write-back passes it as `if_version`, so a change made meanwhile is pushed again
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<u64>,
}

/// A field both sides changed since the last sync, with SCP's value and the external value mapped in.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ObjMirrorConflictField {
    pub field: String,
    pub scp: Value,
    pub external: Value,
}

/// The fields both sides changed since the last sync.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ObjMirrorConflict<Ext> {
    pub system: String,
    /// the item as SCP has it now
    pub item: ObjItemView,
    /// the external change that met it
    pub change: ObjMirrorChange<Ext>,
    pub fields: Vec<ObjMirrorConflictField>,
}

/// How a conflict ends: keep SCP's values, take the external ones, or write a merge.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum ObjMirrorResolution {
    Take { take: ObjMirrorSide },
    Set { set: Map<String, Value> },
}

crate::types::wire_enum!(
    /// The side a resolution keeps.
    ObjMirrorSide, OBJ_MIRROR_SIDES { Scp = "scp", External = "external" });

/// A mirror of one external tracker (SPEC 21.12). It keeps the link between SCP and the external system in the
/// `external` entries under its [`system`](ObjMirror::system) name, and writes to SCP only through an objectives client,
/// with `if_version` on items, like any other client. A sync runner drives it: `pull` and `map_in` bring external
/// changes in, `push` and `map_out` send SCP events out, and `resolve` decides a field both sides changed. The space's
/// `settings.mirrors[system]` says whether it runs, in which direction, and which side owns each field.
#[async_trait]
pub trait ObjMirror: Send + Sync {
    /// the external system's own record
    type Ext: Send + Sync;

    /// the system name its entries live under: 1 to 32 of a-z, 0-9 and -, never `key`
    fn system(&self) -> &str;

    /// the external changes after `since` (an opaque cursor this mirror wrote; `None` from the start), oldest first
    async fn pull(&self, since: Option<&str>) -> Result<ObjMirrorPull<Self::Ext>, RelayError>;

    /// sends one SCP event to the external system: the entry its target now has there, or `None` when the event is not
    /// one it sends (another system's work, an `external` event, a field SCP does not own)
    async fn push(&self, event: &ObjEvent) -> Result<Option<ObjMirrorPushed>, RelayError>;

    /// an external record as SCP fields
    fn map_in(&self, change: &ObjMirrorChange<Self::Ext>) -> ObjMirrorMapped;

    /// an SCP item as the external system's record
    fn map_out(&self, item: &ObjItemView) -> Self::Ext;

    /// decides the fields both sides changed since the last sync
    async fn resolve(
        &self,
        conflict: &ObjMirrorConflict<Self::Ext>,
    ) -> Result<ObjMirrorResolution, RelayError>;
}
