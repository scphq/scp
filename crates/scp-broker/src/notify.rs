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
    ConfigFile, WakeOutcome, WakerConfig, audit_error, exec, hook_command, short_hostname,
    whole_seconds,
};

const AFTER_DEFAULT_S: u64 = 300;
const AFTER_MIN_S: u64 = 60;
const AFTER_MAX_S: u64 = 86_400;
/// the wait after a first failed run, doubling after each one up to [`RETRY_MAX_S`]
const RETRY_S: i64 = 60;
const RETRY_MAX_S: i64 = 900;
/// failed runs after which a notifier gives a decision up
pub const TRIES: i64 = 8;
/// runs in flight at once, across notifiers
const RUNNING_MAX: usize = 4;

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
        let hook = hook_command(entry, &what)?;
        let after_s = whole_seconds(entry, "after_s", AFTER_DEFAULT_S, AFTER_MIN_S, AFTER_MAX_S)
            .map_err(|e| format!("{what}: {e}"))?;
        out.insert(name.clone(), NotifierConfig { hook, after_s });
    }
    Ok(out)
}

/// the configured notifiers and the runs in flight, by decision and notifier
pub struct Notifiers {
    file: ConfigFile<NotifierConfigs>,
    running: HashSet<(String, String)>,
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
        }
    }

    pub fn detached(&self) -> Self {
        Self {
            file: self.file.detached(),
            running: HashSet::new(),
        }
    }

    pub fn configs(&self) -> NotifierConfigs {
        self.file.get()
    }
}

/// one due run: a decision and the notifier that tells the human about it
#[derive(Debug, Clone)]
pub struct NoticeJob {
    pub decision: String,
    pub notifier: String,
    pub config: NotifierConfig,
}

/// how long after `fails` failed runs the next one waits, in ms
fn retry_wait(fails: i64) -> i64 {
    (RETRY_S << (fails - 1).clamp(0, 10)).min(RETRY_MAX_S) * 1000
}

impl Core {
    /// the runs due at `now`, each counted in flight: an open decision older than the notifier's `after_s`, not notified through it, that
    /// failed fewer than [`TRIES`] times and not within the backoff, at most [`RUNNING_MAX`] runs in flight
    pub async fn notices_due(&mut self, now: i64) -> Result<Vec<NoticeJob>, RpcError> {
        let mut jobs = Vec::new();
        for (notifier, config) in self.notifiers.configs() {
            let rows = self.store.all(&format!("SELECT m.id, n.tried_at, n.fails FROM messages m LEFT JOIN decision_notices n ON n.message_id = m.id AND n.notifier = ? WHERE {NOTIFIABLE} AND m.created_at <= ? AND n.notified_at IS NULL AND COALESCE(n.fails, 0) < ? ORDER BY m.id"), &[
                SqlValue::Text(notifier.clone()), SqlValue::Int(now), SqlValue::Int(now - config.after_s as i64 * 1000), SqlValue::Int(TRIES),
            ]).await?;
            for row in rows {
                let Some(decision) = text(&row, "id") else {
                    continue;
                };
                let fails = integer(&row, "fails").unwrap_or(0);
                let waited = integer(&row, "tried_at").is_none_or(|t| now - t >= retry_wait(fails));
                if waited
                    && self.notifiers.running.len() < RUNNING_MAX
                    && self
                        .notifiers
                        .running
                        .insert((decision.to_owned(), notifier.clone()))
                {
                    jobs.push(NoticeJob {
                        decision: decision.to_owned(),
                        notifier: notifier.clone(),
                        config: config.clone(),
                    });
                }
            }
        }
        Ok(jobs)
    }

    /// what the run hands its notifier, when its decision is still open and not notified through it
    pub async fn notice_event(
        &self,
        job: &NoticeJob,
        now: i64,
        machine: &str,
    ) -> Result<Option<Value>, RpcError> {
        let Some(row) = self.store.all(&format!("SELECT m.* FROM messages m WHERE m.id = ? AND {NOTIFIABLE} AND NOT EXISTS (SELECT 1 FROM decision_notices n WHERE n.message_id = m.id AND n.notifier = ? AND n.notified_at IS NOT NULL)"), &[
            SqlValue::Text(job.decision.clone()), SqlValue::Int(now), SqlValue::Text(job.notifier.clone()),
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

    /// ends a run: a success marks the decision notified through the notifier, a failure counts toward its backoff. Audited
    /// `notify {notifier, decision, ok, code?, ms, error?}`, never the decision's text
    pub async fn notice_result(
        &mut self,
        job: &NoticeJob,
        outcome: Option<WakeOutcome>,
        now: i64,
    ) -> Result<(), RpcError> {
        self.notifiers
            .running
            .remove(&(job.decision.clone(), job.notifier.clone()));
        let Some(outcome) = outcome else {
            return Ok(());
        };
        let ok = outcome.ok;
        let mut detail = json!({"notifier": job.notifier, "decision": job.decision, "ok": ok});
        if let Some(code) = outcome.code {
            detail["code"] = json!(code);
        }
        detail["ms"] = json!(outcome.ms.max(0));
        if let Some(error) = outcome
            .error
            .as_deref()
            .map(audit_error)
            .filter(|e| !e.is_empty())
        {
            detail["error"] = json!(error);
        }
        self.audit("notify", None, Some(&job.decision), detail)
            .await?;
        let query = if ok {
            "INSERT INTO decision_notices (message_id, notifier, notified_at, tried_at, fails) VALUES (?, ?, ?, ?, 0) ON CONFLICT (message_id, notifier) DO UPDATE SET notified_at = excluded.notified_at, tried_at = excluded.tried_at"
        } else {
            "INSERT INTO decision_notices (message_id, notifier, notified_at, tried_at, fails) VALUES (?, ?, NULL, ?, 1) ON CONFLICT (message_id, notifier) DO UPDATE SET tried_at = excluded.tried_at, fails = decision_notices.fails + 1"
        };
        let mut args = vec![
            SqlValue::Text(job.decision.clone()),
            SqlValue::Text(job.notifier.clone()),
            SqlValue::Int(now),
        ];
        if ok {
            args.push(SqlValue::Int(now));
        }
        self.store.all(query, &args).await?;
        Ok(())
    }
}

/// the child environment: the broker's own without any SCP_ variable, then the relay directory
fn child_env(dir: &str) -> Vec<(String, String)> {
    let mut env: Vec<(String, String)> = std::env::vars()
        .filter(|(key, _)| !key.starts_with("SCP_"))
        .collect();
    env.push(("SCP_DIR".into(), dir.into()));
    env
}

/// starts the runs due at `now` off the core, which each takes only to check its decision is still open and to record its result
pub async fn pass(core: &SharedCore, now: i64) -> Vec<tokio::task::JoinHandle<()>> {
    let jobs = {
        let mut guard = core.lock().await;
        if guard.state.closing {
            return Vec::new();
        }
        match guard.notices_due(now).await {
            Ok(jobs) => jobs,
            Err(error) => {
                tracing::error!(%error, "the notifier pass failed");
                return Vec::new();
            }
        }
    };
    jobs.into_iter()
        .map(|job| tokio::spawn(run(core.clone(), job, now)))
        .collect()
}

/// one run: the decision checked open again, the notifier run off the core, its result recorded
pub async fn run(core: SharedCore, job: NoticeJob, now: i64) {
    let ready = {
        let guard = core.lock().await;
        let event = if guard.state.closing {
            Ok(None)
        } else {
            guard.notice_event(&job, now, &short_hostname()).await
        };
        event.map(|event| event.map(|e| (e, guard.paths.dir.to_string_lossy().into_owned())))
    };
    let outcome = match ready {
        Ok(Some((event, dir))) => {
            let started = now_ms();
            let result = exec(&job.config.hook, format!("{event}\n"), child_env(&dir)).await;
            Some(WakeOutcome {
                ok: result.ok,
                code: result.code,
                error: result.error,
                ms: now_ms() - started,
                ..WakeOutcome::default()
            })
        }
        Ok(None) => None,
        Err(error) => {
            tracing::error!(%error, "a notifier did not start");
            None
        }
    };
    if let Err(error) = core.lock().await.notice_result(&job, outcome, now).await {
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
        let set = parse_notifiers(&json!({"t": {"command": ["a"], "after_s": 60, "timeout_s": 5}}))
            .unwrap();
        assert_eq!((set["t"].after_s, set["t"].hook.timeout_s), (60, 5));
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
            json!({"t": {"command": ["a"], "timeout_s": 3601}}),
        ] {
            assert!(parse_notifiers(&bad).is_err(), "{bad}");
        }
        assert_eq!(
            parse_notifiers(&json!({"t": {"command": ["a"], "after_s": 10}})).unwrap_err(),
            "notifier t: after_s is a whole number of seconds from 60 to 86400"
        );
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
    fn retries_back_off_from_a_minute_to_fifteen() {
        let waits: Vec<i64> = (1..=6).map(|f| retry_wait(f) / 1000).collect();
        assert_eq!(waits, [60, 120, 240, 480, 900, 900]);
    }

    #[test]
    fn child_env_keeps_no_scp_variable_but_the_relay_directory() {
        let env = child_env("/relay");
        assert!(
            env.iter()
                .all(|(k, _)| !k.starts_with("SCP_") || k == "SCP_DIR")
        );
        assert!(env.contains(&("SCP_DIR".into(), "/relay".into())));
    }
}
