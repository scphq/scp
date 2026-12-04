//! Rolling hub updates: the close code, the `rollout` notification and the `GET /v1/rollout` status (SPEC section 14.1).

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// The close code of a hub that is updating, or too busy to take this bridge now.
pub const ROLLOUT_CLOSE: u16 = 4012;

/// The hub's rollout status, relative to its origin.
pub const ROLLOUT_PATH: &str = "/v1/rollout";

/// How long a rollout status answer may be cached.
pub const ROLLOUT_CACHE_S: u64 = 5;

/// Forwards one sender may keep in the outbox while the hub is updating.
pub const OUTBOX_PER_SENDER: usize = 1000;

/// The warning on a forward kept in the outbox.
pub const OUTBOX_WARNING: &str = "queued: the hub is updating; sent when the bridge links again";

const WAIT_S: (f64, f64) = (1.0, 3600.0);
const POLL_S: (f64, f64) = (1.0, 300.0);
const JITTER_S: (f64, f64) = (0.0, 600.0);

/// What a hub tells a bridge before closing it with [`ROLLOUT_CLOSE`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RolloutNotice {
    /// The rollout, or the hub instance, the bridge waits on.
    pub id: String,
    /// The longest the bridge waits before linking again anyway.
    pub wait_s: f64,
    /// How often it reads the rollout status.
    pub poll_s: f64,
    /// The window its next link is spread over.
    pub jitter_s: f64,
}

impl Default for RolloutNotice {
    /// A bridge's wait after a 4012 that came without a notification.
    fn default() -> Self {
        Self {
            id: String::new(),
            wait_s: 300.0,
            poll_s: 15.0,
            jitter_s: 10.0,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RolloutState {
    Updating,
    Done,
    Aborted,
}

/// A `GET /v1/rollout` answer.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RolloutStatus {
    #[serde(flatten)]
    pub notice: RolloutNotice,
    pub state: RolloutState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub step: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub steps: Option<u64>,
}

fn seconds(value: Option<&Value>, (min, max): (f64, f64), default: f64) -> f64 {
    value
        .and_then(Value::as_f64)
        .filter(|v| v.is_finite())
        .map_or(default, |v| v.clamp(min, max))
}

/// A rollout or hub instance id: 1 to 64 ASCII letters, digits, `.`, `_`, `:` or `-`, so every engine counts its length alike.
pub fn valid_rollout_id(id: &str) -> bool {
    (1..=64).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b':' | b'-'))
}

fn rollout_id(value: Option<&Value>) -> Option<String> {
    value
        .and_then(Value::as_str)
        .filter(|id| valid_rollout_id(id))
        .map(str::to_owned)
}

/// A progress counter: a nonnegative integer JavaScript holds exactly.
fn counter(value: Option<&Value>) -> Option<u64> {
    value.and_then(Value::as_u64).filter(|n| *n < (1 << 53))
}

fn timing(record: &Map<String, Value>, id: String) -> RolloutNotice {
    let defaults = RolloutNotice::default();
    RolloutNotice {
        id,
        wait_s: seconds(record.get("wait_s"), WAIT_S, defaults.wait_s),
        poll_s: seconds(record.get("poll_s"), POLL_S, defaults.poll_s),
        jitter_s: seconds(record.get("jitter_s"), JITTER_S, defaults.jitter_s),
    }
}

/// A `rollout` notification's params, clamped to the bounds, or `None` when they name no rollout.
pub fn rollout_notice(value: &Value) -> Option<RolloutNotice> {
    let record = value.as_object()?;
    let id = rollout_id(record.get("id"))?;
    Some(timing(record, id))
}

/// A `GET /v1/rollout` answer, or `None` when it is not one, a malformed id included: a bad answer never ends a wait.
pub fn rollout_status(value: &Value) -> Option<RolloutStatus> {
    let record = value.as_object()?;
    let state = match record.get("state").and_then(Value::as_str)? {
        "updating" => RolloutState::Updating,
        "done" => RolloutState::Done,
        "aborted" => RolloutState::Aborted,
        _ => return None,
    };
    Some(RolloutStatus {
        notice: timing(record, rollout_id(record.get("id"))?),
        state,
        version: record
            .get("version")
            .and_then(Value::as_str)
            .map(str::to_owned),
        step: counter(record.get("step")),
        steps: counter(record.get("steps")),
    })
}

/// A uniformly random delay of up to `jitter_s`, for `random` in `[0, 1)`.
pub fn jitter(jitter_s: f64, random: f64) -> std::time::Duration {
    std::time::Duration::from_secs_f64((jitter_s.max(0.0) * random.clamp(0.0, 1.0)).max(0.0))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_notice_is_clamped_and_needs_an_id() {
        let notice =
            rollout_notice(&json!({"id": "r1", "wait_s": 99999, "poll_s": 0, "jitter_s": -3}))
                .unwrap();
        assert_eq!(
            (notice.wait_s, notice.poll_s, notice.jitter_s),
            (3600.0, 1.0, 0.0)
        );
        assert!(rollout_notice(&json!({"wait_s": 5})).is_none());
        assert!(rollout_notice(&json!({"id": ""})).is_none());
        assert!(rollout_notice(&json!({"id": "x".repeat(65)})).is_none());
        assert!(rollout_notice(&json!({"id": "r/1"})).is_none());
        assert_eq!(
            rollout_notice(&json!({"id": "r2"})).unwrap(),
            RolloutNotice {
                id: "r2".into(),
                ..RolloutNotice::default()
            }
        );
    }

    #[test]
    fn a_status_needs_a_known_state() {
        let status =
            rollout_status(&json!({"id": "r1", "state": "updating", "step": 2, "steps": 3}))
                .unwrap();
        assert_eq!(status.state, RolloutState::Updating);
        assert_eq!((status.step, status.steps), (Some(2), Some(3)));
        assert!(rollout_status(&json!({"state": "done"})).is_none());
        assert!(rollout_status(&json!({"id": "é", "state": "updating"})).is_none());
        let wide =
            rollout_status(&json!({"id": "r1", "state": "done", "step": -1, "steps": 1_u64 << 60}))
                .unwrap();
        assert_eq!((wide.step, wide.steps), (None, None));
        assert!(rollout_status(&json!({"id": "r1", "state": "paused"})).is_none());
        assert!(rollout_status(&json!([])).is_none());
    }

    #[test]
    fn jitter_stays_within_the_window() {
        assert_eq!(jitter(10.0, 0.0), std::time::Duration::ZERO);
        assert_eq!(jitter(10.0, 0.5), std::time::Duration::from_secs(5));
        assert_eq!(jitter(-1.0, 0.5), std::time::Duration::ZERO);
    }
}
