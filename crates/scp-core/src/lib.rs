//! Pure SCP protocol types and rules: no I/O, no async runtime, no database. The `judge` feature adds the relay judge, whose model
//! client calls a provider over HTTPS.
pub mod address;
#[cfg(feature = "judge")]
pub mod judge;
pub mod protocol;
pub mod rollout;
pub mod scope;
#[cfg(feature = "judge")]
pub mod scrub;
pub mod topic;
