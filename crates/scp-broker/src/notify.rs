//! Notifiers (notifiers.json): commands the broker runs to tell this machine's human, on an outside channel, about a decision (SPEC
//! section 7.14) still open after a while. Each runs from its configured argv, never a shell, once per decision, with the decision on
//! stdin. A private decision, or one of another type than `choice`, is never handed to one.

use std::collections::{BTreeMap, HashSet};
use std::path::PathBuf;

use serde_json::{Value, json};

use crate::core::{Core, SharedCore, integer, now_ms, text, timestamp};
use crate::hibernate::wake_provider;
use crate::messages::stored_decision;
use crate::proto::RpcError;
use crate::store::SqlValue;
use crate::views::address;
use crate::wake::{
    ConfigFile, RunResult, WakeOutcome, WakerConfig, finish, hook_command, short_hostname, spawn,
    whole_seconds,
};

const AFTER_DEFAULT_S: u64 = 300;
const AFTER_MIN_S: u64 = 60;
const AFTER_MAX_S: u64 = 86_400;
const TIMEOUT_MAX_S: u64 = 300;
/// the wait after a first failed run, doubling after each one up to [`RETRY_MAX_S`], which every later retry waits while the decision is
/// open
const RETRY_S: i64 = 60;
const RETRY_MAX_S: i64 = 900;
/// runs in flight at once, across notifiers and for one
pub const RUNNING_MAX: usize = 4;
pub const RUNNING_PER_NOTIFIER: usize = 2;
/// the broker's SCP_ variables a notifier keeps, so a `swarm` it runs reaches the native swarm the broker runs on
const KEPT: [&str; 3] = ["SCP_NATIVE", "SCP_SWARM_BIN", "SCP_CLI_ARGV"];

/// an open decision a notifier may carry, unexpired at the one parameter: stored as SPEC 7.14 counts it, unanswered, public, of type
/// `choice`
const NOTIFIABLE: &str = "m.decision IS NOT NULL AND m.answered_at IS NULL AND m.expires_at > ? AND m.data_class = 'public' AND CASE WHEN json_valid(m.decision) THEN json_type(m.decision, '$.title') = 'text' AND json_type(m.decision, '$.options') = 'array' AND json_extract(m.decision, '$.type') = 'choice' ELSE 0 END";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NotifierConfig {
    pub hook: WakerConfig,
    pub after_s: u64,
}

pub type NotifierConfigs = BTreeMap<String, NotifierConfig>;

/// a notifiers.json object: `{"<name>": {"command": [argv...], "after_s"?: N, "timeout_s"?: N}}`, other fields ignored
pub fn parse_notifiers(value: &Value) -> Result<NotifierConfigs, String> {
    let entries = value
        .as_object()
        .ok_or("notifiers is an object of notifier names")?;
    let mut out = NotifierConfigs::new();
    for (name, entry) in entries {
        if !wake_provider(name) {
            return Err(format!("{} is not a notifier name", json!(name)));
        }
        let entry = entry
            .as_object()
            .ok_or_else(|| format!("notifier {name} is not an object"))?;
        let what = format!("notifier {name}");
        let hook = hook_command(entry, &what, TIMEOUT_MAX_S)?;
        let after_s = whole_seconds(entry, "after_s", AFTER_DEFAULT_S, AFTER_MIN_S, AFTER_MAX_S)
            .map_err(|e| format!("{what}: {e}"))?;
        out.insert(name.clone(), NotifierConfig { hook, after_s });
    }
    Ok(out)
}

/// the configured notifiers, the runs in flight and the runs whose result could not be recorded, by decision and notifier
pub struct Notifiers {
    file: ConfigFile<NotifierConfigs>,
    running: HashSet<(String, String)>,
    /// not run again by this process, so a store that refuses the record costs one resend per process, not one per pass
    unrecorded: HashSet<(String, String)>,
}

impl Notifiers {
    pub fn new(path: PathBuf) -> Self {
        Self {
            file: ConfigFile::new(
                path,
                parse_notifiers,
                "the notifiers are invalid; no notifier runs until they are fixed",
            ),
            running: HashSet::new(),
            unrecorded: HashSet::new(),
        }
    }

    pub fn detached(&self) -> Self {
        Self {
            file: self.file.detached(),
            running: HashSet::new(),
            unrecorded: HashSet::new(),
        }
    }

    pub fn configs(&self) -> NotifierConfigs {
        self.file.get()
    }

    /// the runs in flight
    pub fn in_flight(&self) -> usize {
        self.running.len()
    }
}

/// one due run: a decision and the notifier that tells the human about it, as configured when it was picked
#[derive(Debug, Clone)]
pub struct NoticeJob {
    pub decision: String,
    pub notifier: String,
    pub config: NotifierConfig,
}

impl NoticeJob {
    fn key(&self) -> (String, String) {
        (self.decision.clone(), self.notifier.clone())
    }
}

/// how long after `fails` failed runs the next one waits, in ms
fn retry_wait(fails: i64) -> i64 {
    (RETRY_S << (fails - 1).clamp(0, 10)).min(RETRY_MAX_S) * 1000
}

impl Core {
    /// the runs due at `now`, each counted in flight: an open decision older than the notifier's `after_s`, not notified through it and
    /// not within the backoff of its last failed run. Every notifier is read before any run is counted; runs are taken a notifier at a
    /// time, at most [`RUNNING_PER_NOTIFIER`] for one and [`RUNNING_MAX`] in all
    pub async fn notices_due(&mut self, now: i64) -> Result<Vec<NoticeJob>, RpcError> {
        let mut due = Vec::new();
        for (notifier, config) in self.notifiers.configs() {
            let rows = self.store.all(&format!("SELECT m.id, n.tried_at, n.fails FROM messages m LEFT JOIN decision_notices n ON n.message_id = m.id AND n.notifier = ? WHERE {NOTIFIABLE} AND m.created_at <= ? AND n.notified_at IS NULL ORDER BY m.id"), &[
                SqlValue::Text(notifier.clone()), SqlValue::Int(now), SqlValue::Int(now - config.after_s as i64 * 1000),
            ]).await?;
            let jobs: Vec<NoticeJob> = rows
                .iter()
                .filter(|row| {
                    let fails = integer(row, "fails").unwrap_or(0);
                    integer(row, "tried_at").is_none_or(|t| now - t >= retry_wait(fails))
                })
                .filter_map(|row| text(row, "id"))
                .map(|decision| NoticeJob {
                    decision: decision.to_owned(),
                    notifier: notifier.clone(),
                    config: config.clone(),
                })
                .collect();
            due.push(jobs);
        }
        let notifiers = &mut self.notifiers;
        let mut taken = Vec::new();
        for round in 0..due.iter().map(Vec::len).max().unwrap_or(0) {
            for job in due.iter().filter_map(|jobs| jobs.get(round)) {
                let theirs = notifiers
                    .running
                    .iter()
                    .filter(|(_, n)| *n == job.notifier)
                    .count();
                if notifiers.running.len() < RUNNING_MAX
                    && theirs < RUNNING_PER_NOTIFIER
                    && !notifiers.unrecorded.contains(&job.key())
                    && notifiers.running.insert(job.key())
                {
                    taken.push(job.clone());
                }
            }
        }
        Ok(taken)
    }

    /// what the run hands its notifier, when at `now` its decision is still open, unexpired, old enough under the notifier's
    /// `after_s` and not notified through it, and the notifier is configured as it was when the job was picked
    pub async fn notice_event(
        &self,
        job: &NoticeJob,
        now: i64,
        machine: &str,
    ) -> Result<Option<Value>, RpcError> {
        if self.notifiers.configs().get(&job.notifier) != Some(&job.config) {
            return Ok(None);
        }
        let Some(row) = self.store.all(&format!("SELECT m.* FROM messages m WHERE m.id = ? AND {NOTIFIABLE} AND m.created_at <= ? AND NOT EXISTS (SELECT 1 FROM decision_notices n WHERE n.message_id = m.id AND n.notifier = ? AND n.notified_at IS NOT NULL)"), &[
            SqlValue::Text(job.decision.clone()), SqlValue::Int(now), SqlValue::Int(now - job.config.after_s as i64 * 1000), SqlValue::Text(job.notifier.clone()),
        ]).await?.into_iter().next() else {
            return Ok(None);
        };
        let decision = stored_decision(text(&row, "decision")).unwrap_or_default();
        let created = integer(&row, "created_at").unwrap_or(now);
        let from = match text(&row, "from_ep") {
            Some(id) => self.by_id(id).await?.map(|r| address(&r)),
            None => None,
        };
        let options: Vec<Value> = decision["options"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|o| json!({"id": o["id"], "label": o["label"]}))
            .collect();
        Ok(Some(json!({
            "scp": 1, "event": "decision", "id": job.decision, "from": from, "title": decision["title"], "body": text(&row, "body"),
            "options": options, "created_at": timestamp(created), "age_s": (now - created).max(0) / 1000, "machine": machine,
        })))
    }

    /// ends a run at `now`, in one transaction: a success marks the decision notified through the notifier, a failure counts toward its
    /// backoff, and the run is audited `notify {notifier, decision, ok, code?, ms, error?}` with the error as the broker words it, never
    /// the command's output nor the decision's text. A run that cannot be recorded is not run again by this process
    pub async fn notice_result(
        &mut self,
        job: &NoticeJob,
        outcome: &WakeOutcome,
        now: i64,
    ) -> Result<(), RpcError> {
        self.notifiers.running.remove(&job.key());
        let this = &*self;
        let recorded = crate::store::transaction(this.store.clone(), async {
            let query = if outcome.ok {
                "INSERT INTO decision_notices (message_id, notifier, notified_at, tried_at, fails) VALUES (?, ?, ?, ?, 0) ON CONFLICT (message_id, notifier) DO UPDATE SET notified_at = excluded.notified_at, tried_at = excluded.tried_at"
            } else {
                "INSERT INTO decision_notices (message_id, notifier, notified_at, tried_at, fails) VALUES (?, ?, NULL, ?, 1) ON CONFLICT (message_id, notifier) DO UPDATE SET tried_at = excluded.tried_at, fails = decision_notices.fails + 1"
            };
            let mut args = vec![
                SqlValue::Text(job.decision.clone()),
                SqlValue::Text(job.notifier.clone()),
                SqlValue::Int(now),
            ];
            if outcome.ok {
                args.push(SqlValue::Int(now));
            }
            this.store.all(query, &args).await?;
            let mut detail =
                json!({"notifier": job.notifier, "decision": job.decision, "ok": outcome.ok});
            if let Some(code) = outcome.code {
                detail["code"] = json!(code);
            }
            detail["ms"] = json!(outcome.ms.max(0));
            if let Some(error) = &outcome.error {
                detail["error"] = json!(error);
            }
            this.audit("notify", None, Some(&job.decision), detail)
                .await
        })
        .await;
        if recorded.is_err() {
            self.notifiers.unrecorded.insert(job.key());
        }
        recorded
    }
}

/// the child environment: the broker's own (`vars`) without its SCP_ variables but [`KEPT`], then the relay directory
fn child_env(vars: impl Iterator<Item = (String, String)>, dir: &str) -> Vec<(String, String)> {
    let mut env: Vec<(String, String)> = vars
        .filter(|(key, _)| !key.starts_with("SCP_") || KEPT.contains(&key.as_str()))
        .collect();
    env.push(("SCP_DIR".into(), dir.into()));
    env
}

/// starts the runs due now off the core, which each takes only to check its decision and start its command, then to record its
/// result. The pass and its runs read the clock `skew` ms ahead: 0 but in tests
pub async fn pass(core: &SharedCore, skew: i64) -> Vec<tokio::task::JoinHandle<()>> {
    let jobs = {
        let mut guard = core.lock().await;
        if guard.state.closing {
            return Vec::new();
        }
        match guard.notices_due(now_ms() + skew).await {
            Ok(jobs) => jobs,
            Err(error) => {
                tracing::error!(%error, "the notifier pass failed");
                return Vec::new();
            }
        }
    };
    jobs.into_iter()
        .map(|job| tokio::spawn(run(core.clone(), job, skew)))
        .collect()
}

/// one run: under the core, the decision and the notifier checked at the current time and the command started; then, off it, the
/// command fed and waited for; then its result recorded
pub async fn run(core: SharedCore, job: NoticeJob, skew: i64) {
    let started = {
        let mut guard = core.lock().await;
        let event = if guard.state.closing {
            Ok(None)
        } else {
            guard
                .notice_event(&job, now_ms() + skew, &short_hostname())
                .await
        };
        match event {
            Ok(Some(event)) => {
                let env = child_env(std::env::vars(), &guard.paths.dir.to_string_lossy());
                Some((now_ms(), event, spawn(&job.config.hook, env)))
            }
            Ok(None) => {
                guard.notifiers.running.remove(&job.key());
                None
            }
            Err(error) => {
                tracing::error!(%error, "a notifier did not start");
                guard.notifiers.running.remove(&job.key());
                None
            }
        }
    };
    let Some((started, event, child)) = started else {
        return;
    };
    let result: RunResult = match child {
        Ok(child) => finish(child, format!("{event}\n"), job.config.hook.timeout_s).await,
        Err(failed) => failed,
    };
    let outcome = WakeOutcome {
        ok: result.ok,
        code: result.code,
        error: result.reason,
        ms: now_ms() - started,
        ..WakeOutcome::default()
    };
    let mut guard = core.lock().await;
    if let Err(error) = guard.notice_result(&job, &outcome, now_ms() + skew).await {
        tracing::error!(%error, "a notifier result was not recorded");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_notifiers() {
        let parsed = parse_notifiers(
            &json!({"telegram": {"command": ["swarm", "notify-telegram"], "other": 1}}),
        )
        .unwrap();
        assert_eq!(
            parsed["telegram"],
            NotifierConfig {
                hook: WakerConfig {
                    command: vec!["swarm".into(), "notify-telegram".into()],
                    timeout_s: 60
                },
                after_s: 300
            }
        );
        let set =
            parse_notifiers(&json!({"t": {"command": ["a"], "after_s": 60, "timeout_s": 300}}))
                .unwrap();
        assert_eq!((set["t"].after_s, set["t"].hook.timeout_s), (60, 300));
        assert_eq!(
            parse_notifiers(&json!({"t": {"command": ["a"], "after_s": 86400}})).unwrap()["t"]
                .after_s,
            86400
        );
        for bad in [
            json!([]),
            json!({"Tele gram": {"command": ["a"]}}),
            json!({"t": []}),
            json!({"t": {}}),
            json!({"t": {"command": []}}),
            json!({"t": {"command": ["a", ""]}}),
            json!({"t": {"command": "a"}}),
            json!({"t": {"command": ["a"], "after_s": 59}}),
            json!({"t": {"command": ["a"], "after_s": 86401}}),
            json!({"t": {"command": ["a"], "after_s": 90.5}}),
            json!({"t": {"command": ["a"], "after_s": "300"}}),
            json!({"t": {"command": ["a"], "timeout_s": 0}}),
            json!({"t": {"command": ["a"], "timeout_s": 301}}),
        ] {
            assert!(parse_notifiers(&bad).is_err(), "{bad}");
        }
        assert_eq!(
            parse_notifiers(&json!({"t": {"command": ["a"], "after_s": 10}})).unwrap_err(),
            "notifier t: after_s is a whole number of seconds from 60 to 86400"
        );
    }

    #[test]
    fn the_frozen_fixtures_read_as_their_names_say() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../packages/spec/schema/cli/fixtures/notifiers");
        let mut read = 0;
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            let name = path.file_name().unwrap().to_string_lossy().into_owned();
            let parsed = serde_json::from_str::<Value>(&std::fs::read_to_string(&path).unwrap())
                .map_err(|e| e.to_string())
                .and_then(|value| parse_notifiers(&value));
            assert_eq!(parsed.is_err(), name.starts_with("invalid-"), "{name}");
            read += 1;
        }
        assert!(read > 1);
    }

    #[test]
    fn a_malformed_file_configures_nothing_until_it_is_fixed() {
        let dir =
            std::env::temp_dir().join(format!("scp-notifiers-{:032x}", rand::random::<u128>()));
        std::fs::create_dir(&dir).unwrap();
        let path = dir.join("notifiers.json");
        let notifiers = Notifiers::new(path.clone());
        assert!(notifiers.configs().is_empty());
        std::fs::write(&path, "{not json").unwrap();
        assert!(notifiers.configs().is_empty());
        std::fs::write(&path, r#"{"t": {"command": ["a"]}}"#).unwrap();
        assert_eq!(notifiers.configs()["t"].after_s, 300);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn retries_back_off_from_a_minute_to_fifteen_and_stay_there() {
        let waits: Vec<i64> = (1..=12).map(|f| retry_wait(f) / 1000).collect();
        assert_eq!(
            waits,
            [60, 120, 240, 480, 900, 900, 900, 900, 900, 900, 900, 900]
        );
        assert_eq!(retry_wait(i64::MAX) / 1000, 900);
    }

    #[test]
    fn child_env_keeps_only_the_scp_variables_that_reach_the_native_swarm() {
        let broker = [
            ("PATH", "/usr/bin"),
            ("HOME", "/home/u"),
            ("SCP_DIR", "/elsewhere"),
            ("SCP_NATIVE", "1"),
            ("SCP_SWARM_BIN", "/opt/swarm"),
            ("SCP_CLI_ARGV", "[\"node\",\"/cli.js\"]"),
            ("SCP_TELEGRAM_BOT_TOKEN", "1:secret"),
            ("SCP_TELEGRAM_API_URL", "http://127.0.0.1:9"),
            ("SCP_TOKEN", "t"),
        ]
        .map(|(k, v)| (k.to_owned(), v.to_owned()));
        let mut env = child_env(broker.into_iter(), "/relay");
        env.sort();
        let keys: Vec<&str> = env.iter().map(|(k, _)| k.as_str()).collect();
        assert_eq!(
            keys,
            [
                "HOME",
                "PATH",
                "SCP_CLI_ARGV",
                "SCP_DIR",
                "SCP_NATIVE",
                "SCP_SWARM_BIN"
            ]
        );
        assert!(env.contains(&("SCP_DIR".into(), "/relay".into())));
    }
}
