//! SCP objectives (SPEC 21): the wire types, a typed client over any transport, and the provider interface a broker or hub
//! delegates `obj_*` calls to, with the reference HTTP provider (Appendix I).
pub mod client;
#[cfg(feature = "engine")]
pub mod engine;
pub mod mirror;
pub mod provider;
#[cfg(feature = "engine")]
pub mod store;
pub mod types;

#[cfg(feature = "http")]
pub use client::{HttpClientOptions, HttpTransport};
pub use client::{ObjTransport, ObjectivesClient};
pub use mirror::{
    ObjMirror, ObjMirrorChange, ObjMirrorConflict, ObjMirrorConflictField, ObjMirrorKind,
    ObjMirrorMapped, ObjMirrorPull, ObjMirrorPushed, ObjMirrorResolution, ObjMirrorSide,
};
pub use provider::{
    CursorStore, LocalObjectivesProvider, OBJ_PARTS, ObjEngine, ObjProviderCaller,
    ObjProviderFrame, ObjectivesProvider, ProviderTransport, Subscription, obj_parts,
};
#[cfg(feature = "http")]
pub use provider::{HttpObjectivesProvider, HttpProviderOptions, ProviderSecret};
pub use types::*;
