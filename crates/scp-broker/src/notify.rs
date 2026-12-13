//! Notifiers (notifiers.json): commands the broker runs to tell this machine's human, on an outside channel, about a decision (SPEC
//! section 7.14) still open after a while. Each runs from its argv, never a shell, once per decision, with the decision on stdin. The
//! notifier named `telegram` is built in: without a `command` it runs the CLI's `notify-telegram`, found as the built-in wakers find
//! theirs. A private decision, or one of another type than `choice`, is never handed to one.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;

use serde_json::{Value, json};

use crate::core::{Core, SharedCore, integer, now_ms, text, timestamp};
use crate::hibernate::wake_provider;
use crate::messages::stored_decision;
use crate::proto::RpcError;
use crate::store::SqlValue;
use crate::views::address;
use crate::wake::{
    ConfigFile, RunResult, TIMEOUT_DEFAULT_S, WakeOutcome, WakerConfig, finish, hook_command,
    short_hostname, spawn, whole_seconds,
};

/// the built-in notifier and the CLI verb it runs
pub const TELEGRAM: &str = "telegram";
const TELEGRAM_VERB: &str = "notify-telegram";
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

/// an open decision a notifier may carry: stored as SPEC 7.14 counts it, unanswered, public, of type `choice`
const NOTIFIABLE: &str = "m.decision IS NOT NULL AND m.answered_at IS NULL AND m.data_class = 'public' AND CASE WHEN json_valid(m.decision) THEN json_type(m.decision, '$.title') = 'text' AND json_type(m.decision, '$.options') = 'array' AND json_extract(m.decision, '$.type') = 'choice' ELSE 0 END";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NotifierConfig {
    /// an empty command is the built-in one, which [`Notifiers::configs`] fills in
    pub hook: WakerConfig,
    pub after_s: u64,
}

pub type NotifierConfigs = BTreeMap<String, NotifierConfig>;

/// a notifiers.json object: `{"<name>": {"command"?: [argv...], "after_s"?: N, "timeout_s"?: N}}`, other fields ignored; only the
/// built-in name may leave out `command`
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
        let hook = if name == TELEGRAM && entry.get("command").is_none_or(Value::is_null) {
            WakerConfig {
                command: Vec::new(),
                timeout_s: whole_seconds(entry, "timeout_s", TIMEOUT_DEFAULT_S, 1, TIMEOUT_MAX_S)
                    .map_err(|e| format!("{what}: {e}"))?,
            }
        } else {
            hook_command(entry, &what, TIMEOUT_MAX_S)?
        };
        let after_s = whole_seconds(entry, "after_s", AFTER_DEFAULT_S, AFTER_MIN_S, AFTER_MAX_S)
            .map_err(|e| format!("{what}: {e}"))?;
        out.insert(name.clone(), NotifierConfig { hook, after_s });
    }
    Ok(out)
}

type Key = (String, String);

/// a result the store refused, kept to be written again by later passes
#[derive(Debug, Clone)]
struct Pending {
    outcome: WakeOutcome,
    at: i64,
}

/// the configured notifiers, the runs in flight, the results not written yet and where the next pass starts, by decision and notifier
pub struct Notifiers {
    file: ConfigFile<NotifierConfigs>,
    builtin: Vec<String>,
    running: HashSet<Key>,
    pending: HashMap<Key, Pending>,
    cursor: usize,
}

impl Notifiers {
    pub fn new(path: PathBuf) -> Self {
        Self {
            file: ConfigFile::new(
                path,
                parse_notifiers,
                "the notifiers are invalid; no notifier runs until they are fixed",
            ),
            builtin: crate::launch::verb_command(&["swarm".to_owned()], TELEGRAM_VERB),
            running: HashSet::new(),
            pending: HashMap::new(),
            cursor: 0,
        }
    }

    pub fn detached(&self) -> Self {
        Self {
            file: self.file.detached(),
            builtin: self.builtin.clone(),
            running: HashSet::new(),
            pending: HashMap::new(),
            cursor: 0,
        }
    }

    /// the built-in notifier runs through `cli`, the words that start the CLI, as the built-in wakers do
    pub fn set_cli(&mut self, cli: &[String]) {
        self.builtin = crate::launch::verb_command(cli, TELEGRAM_VERB);
    }

    /// the file's notifiers, the built-in one's command filled in
    pub fn configs(&self) -> NotifierConfigs {
        let mut configs = self.file.get();
        for config in configs.values_mut() {
            if config.hook.command.is_empty() {
                config.hook.command = self.builtin.clone();
            }
        }
        configs
    }

    /// the runs in flight
    pub fn in_flight(&self) -> usize {
        self.running.len()
    }

    /// the results waiting to be written
    pub fn unwritten(&self) -> usize {
        self.pending.len()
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
    fn key(&self) -> Key {
        (self.decision.clone(), self.notifier.clone())
    }
}

/// how long after `fails` failed runs the next one waits, in ms
fn retry_wait(fails: i64) -> i64 {
    (RETRY_S << (fails - 1).clamp(0, 10)).min(RETRY_MAX_S) * 1000
}

/// [`retry_wait`] of `n.fails`, in SQL
fn retry_sql() -> String {
    let steps: String = (1..=4)
        .map(|fails| format!(" WHEN {fails} THEN {}", retry_wait(fails)))
        .collect();
    format!("CASE n.fails{steps} ELSE {} END", retry_wait(5))
}

impl Core {
    /// the runs due at `now`, each counted in flight. Results the store refused before are written first. A pass starts one notifier
    /// further on than the last; each notifier stages at most what the free slots could take of its open decisions older than its
    /// `after_s`, not notified through it and past the backoff of their last failed run. Slots are taken only once every notifier was
    /// read, a notifier at a time, at most [`RUNNING_PER_NOTIFIER`] for one and [`RUNNING_MAX`] in all
    pub async fn notices_due(&mut self, now: i64) -> Result<Vec<NoticeJob>, RpcError> {
        self.write_pending(now).await;
        let configs: Vec<(String, NotifierConfig)> = self.notifiers.configs().into_iter().collect();
        if configs.is_empty() {
            return Ok(Vec::new());
        }
        let start = self.notifiers.cursor % configs.len();
        self.notifiers.cursor = self.notifiers.cursor.wrapping_add(1);
        let free = RUNNING_MAX.saturating_sub(self.notifiers.running.len());
        let mut staged = Vec::new();
        for (notifier, config) in configs[start..].iter().chain(&configs[..start]) {
            let theirs = |key: &Key| key.1 == *notifier;
            let want = RUNNING_PER_NOTIFIER
                .saturating_sub(self.notifiers.running.iter().filter(|k| theirs(k)).count())
                .min(free);
            if want == 0 {
                staged.push(Vec::new());
                continue;
            }
            let held = self.notifiers.running.iter().filter(|k| theirs(k)).count()
                + self.notifiers.pending.keys().filter(|k| theirs(k)).count();
            let rows = self.store.all(&format!("SELECT m.id, n.fails FROM messages m LEFT JOIN decision_notices n ON n.message_id = m.id AND n.notifier = ? WHERE {NOTIFIABLE} AND m.expires_at > ? AND m.created_at <= ? AND n.notified_at IS NULL AND (n.tried_at IS NULL OR ? - n.tried_at >= {}) ORDER BY m.id LIMIT ?", retry_sql()), &[
                SqlValue::Text(notifier.clone()), SqlValue::Int(now), SqlValue::Int(now - config.after_s as i64 * 1000), SqlValue::Int(now), SqlValue::Int((want + held) as i64),
            ]).await?;
            let jobs: Vec<NoticeJob> = rows
                .iter()
                .filter_map(|row| {
                    let key = (text(row, "id")?.to_owned(), notifier.clone());
                    let due = match self.notifiers.pending.get(&key) {
                        Some(pending) => {
                            !pending.outcome.ok
                                && now - pending.at
                                    >= retry_wait(integer(row, "fails").unwrap_or(0) + 1)
                        }
                        None => !self.notifiers.running.contains(&key),
                    };
                    due.then(|| NoticeJob {
                        decision: key.0,
                        notifier: notifier.clone(),
                        config: config.clone(),
                    })
                })
                .take(want)
                .collect();
            staged.push(jobs);
        }
        let notifiers = &mut self.notifiers;
        let mut taken = Vec::new();
        for round in 0..RUNNING_PER_NOTIFIER {
            for job in staged.iter().filter_map(|jobs| jobs.get(round)) {
                if notifiers.running.len() < RUNNING_MAX && notifiers.running.insert(job.key()) {
                    taken.push(job.clone());
                }
            }
        }
        Ok(taken)
    }

    /// writes the results the store refused before, dropping those whose decision is no longer open at `now`
    async fn write_pending(&mut self, now: i64) {
        let keys: Vec<Key> = self.notifiers.pending.keys().cloned().collect();
        for key in keys {
            let open = self
                .store
                .all(
                    &format!("SELECT 1 FROM messages m WHERE m.id = ? AND {NOTIFIABLE} AND m.expires_at > ?"),
                    &[SqlValue::Text(key.0.clone()), SqlValue::Int(now)],
                )
                .await;
            match open {
                Ok(rows) if rows.is_empty() => {
                    self.notifiers.pending.remove(&key);
                }
                Ok(_) => {
                    let Some(pending) = self.notifiers.pending.get(&key).cloned() else {
                        continue;
                    };
                    if self
                        .record(&key, &pending.outcome, pending.at)
                        .await
                        .is_ok()
                    {
                        self.notifiers.pending.remove(&key);
                    }
                }
                Err(error) => {
                    tracing::error!(%error, "an unwritten notifier result was not checked")
                }
            }
        }
    }

    /// what the run hands its notifier, when the notifier is configured as it was when the job was picked and, by the clock read after
    /// everything this depends on, the decision is still open, unexpired, old enough under its `after_s` and not notified through it
    pub async fn notice_event(
        &self,
        job: &NoticeJob,
        skew: i64,
        machine: &str,
    ) -> Result<Option<Value>, RpcError> {
        if self.notifiers.configs().get(&job.notifier) != Some(&job.config) {
            return Ok(None);
        }
        let Some(row) = self.store.all(&format!("SELECT m.*, EXISTS (SELECT 1 FROM decision_notices n WHERE n.message_id = m.id AND n.notifier = ? AND n.notified_at IS NOT NULL) AS notified FROM messages m WHERE m.id = ? AND {NOTIFIABLE}"), &[
            SqlValue::Text(job.notifier.clone()), SqlValue::Text(job.decision.clone()),
        ]).await?.into_iter().next() else {
            return Ok(None);
        };
        let from = match text(&row, "from_ep") {
            Some(id) => self.by_id(id).await?.map(|r| address(&r)),
            None => None,
        };
        let now = now_ms() + skew;
        let created = integer(&row, "created_at").unwrap_or(now);
        if integer(&row, "notified") != Some(0)
            || integer(&row, "expires_at").unwrap_or(0) <= now
            || created > now - job.config.after_s as i64 * 1000
        {
            return Ok(None);
        }
        let decision = stored_decision(text(&row, "decision")).unwrap_or_default();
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

    /// ends a run that ended at `at`. A result the store refuses is kept and written by a later pass, the command not run again
    pub async fn notice_result(
        &mut self,
        job: &NoticeJob,
        outcome: &WakeOutcome,
        at: i64,
    ) -> Result<(), RpcError> {
        let key = job.key();
        self.notifiers.running.remove(&key);
        let recorded = self.record(&key, outcome, at).await;
        match &recorded {
            Ok(()) => {
                self.notifiers.pending.remove(&key);
            }
            Err(_) => {
                self.notifiers.pending.insert(
                    key,
                    Pending {
                        outcome: outcome.clone(),
                        at,
                    },
                );
            }
        }
        recorded
    }

    /// in one transaction, the notice row first: a success marks the decision notified through the notifier, a failure counts toward
    /// its backoff; then the audit `notify {notifier, decision, ok, code?, ms, error?}`, the error in the broker's words, never the
    /// command's output nor the decision's text
    async fn record(&self, key: &Key, outcome: &WakeOutcome, at: i64) -> Result<(), RpcError> {
        crate::store::transaction(self.store.clone(), async {
            let query = if outcome.ok {
                "INSERT INTO decision_notices (message_id, notifier, notified_at, tried_at, fails) VALUES (?, ?, ?, ?, 0) ON CONFLICT (message_id, notifier) DO UPDATE SET notified_at = excluded.notified_at, tried_at = excluded.tried_at"
            } else {
                "INSERT INTO decision_notices (message_id, notifier, notified_at, tried_at, fails) VALUES (?, ?, NULL, ?, 1) ON CONFLICT (message_id, notifier) DO UPDATE SET tried_at = excluded.tried_at, fails = decision_notices.fails + 1"
            };
            let mut args = vec![
                SqlValue::Text(key.0.clone()),
                SqlValue::Text(key.1.clone()),
                SqlValue::Int(at),
            ];
            if outcome.ok {
                args.push(SqlValue::Int(at));
            }
            self.store.all(query, &args).await?;
            let mut detail = json!({"notifier": key.1, "decision": key.0, "ok": outcome.ok});
            if let Some(code) = outcome.code {
                detail["code"] = json!(code);
            }
            detail["ms"] = json!(outcome.ms.max(0));
            if let Some(error) = &outcome.error {
                detail["error"] = json!(error);
            }
            self.audit("notify", None, Some(&key.0), detail).await
        })
        .await
    }
}

/// the child environment: the broker's own (`vars`) without any SCP_ variable, then the relay directory, as for a waker
fn child_env(vars: impl Iterator<Item = (String, String)>, dir: &str) -> Vec<(String, String)> {
    let mut env: Vec<(String, String)> = vars.filter(|(key, _)| !key.starts_with("SCP_")).collect();
    env.push(("SCP_DIR".into(), dir.into()));
    env
}

/// starts the runs due now off the core, which each takes only to check its decision, then to record its result. The pass and its
/// runs read the clock `skew` ms ahead: 0 but in tests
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

/// one run: the decision and the notifier checked under the core, then, off it, the command started at once, fed and waited for; then
/// its result recorded with the time it ended
pub async fn run(core: SharedCore, job: NoticeJob, skew: i64) {
    let ready = {
        let mut guard = core.lock().await;
        let event = if guard.state.closing {
            Ok(None)
        } else {
            guard.notice_event(&job, skew, &short_hostname()).await
        };
        match event {
            Ok(Some(event)) => Some((
                event,
                child_env(std::env::vars(), &guard.paths.dir.to_string_lossy()),
            )),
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
    let Some((event, env)) = ready else {
        return;
    };
    let started = now_ms();
    let result: RunResult = match spawn(&job.config.hook, env) {
        Ok(child) => finish(child, format!("{event}\n"), job.config.hook.timeout_s).await,
        Err(failed) => failed,
    };
    let ended = now_ms();
    let outcome = WakeOutcome {
        ok: result.ok,
        code: result.code,
        error: result.reason,
        ms: ended - started,
        ..WakeOutcome::default()
    };
    let mut guard = core.lock().await;
    if let Err(error) = guard.notice_result(&job, &outcome, ended + skew).await {
        tracing::error!(%error, "a notifier result was not written; a later pass writes it");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_notifiers() {
        let parsed = parse_notifiers(
            &json!({"pager": {"command": ["/opt/page-me"], "other": 1}, "telegram": {}}),
        )
        .unwrap();
        assert_eq!(
            parsed["pager"],
            NotifierConfig {
                hook: WakerConfig {
                    command: vec!["/opt/page-me".into()],
                    timeout_s: 60
                },
                after_s: 300
            }
        );
        assert_eq!(
            parsed["telegram"],
            NotifierConfig {
                hook: WakerConfig {
                    command: Vec::new(),
                    timeout_s: 60
                },
                after_s: 300
            }
        );
        let set = parse_notifiers(
            &json!({"t": {"command": ["a"], "after_s": 60, "timeout_s": 300}, "telegram": {"after_s": 600, "timeout_s": 30, "command": null}}),
        )
        .unwrap();
        assert_eq!((set["t"].after_s, set["t"].hook.timeout_s), (60, 300));
        assert_eq!(
            (set["telegram"].after_s, set["telegram"].hook.timeout_s),
            (600, 30)
        );
        for bad in [
            json!([]),
            json!({"Tele gram": {"command": ["a"]}}),
            json!({"t": []}),
            json!({"t": {}}),
            json!({"t": {"command": []}}),
            json!({"t": {"command": ["a", ""]}}),
            json!({"t": {"command": "a"}}),
            json!({"telegram": {"command": []}}),
            json!({"telegram": {"timeout_s": 301}}),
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
    fn the_built_in_runs_the_cli_and_an_entry_with_a_command_replaces_it() {
        let dir =
            std::env::temp_dir().join(format!("scp-notifiers-{:032x}", rand::random::<u128>()));
        std::fs::create_dir(&dir).unwrap();
        let path = dir.join("notifiers.json");
        let mut notifiers = Notifiers::new(path.clone());
        std::fs::write(&path, r#"{"telegram": {}}"#).unwrap();
        assert_eq!(
            notifiers.configs()["telegram"].hook.command,
            crate::launch::verb_command(&["swarm".to_owned()], TELEGRAM_VERB)
        );
        notifiers.set_cli(&["/opt/node".to_owned(), "/opt/cli.js".to_owned()]);
        assert_eq!(
            notifiers.configs()["telegram"].hook.command,
            crate::launch::verb_command(
                &["/opt/node".to_owned(), "/opt/cli.js".to_owned()],
                TELEGRAM_VERB
            )
        );
        std::fs::write(&path, r#"{"telegram": {"command": ["/opt/mine"]}}"#).unwrap();
        assert_eq!(notifiers.configs()["telegram"].hook.command, ["/opt/mine"]);
        std::fs::remove_dir_all(dir).unwrap();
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
        assert_eq!(
            retry_sql(),
            "CASE n.fails WHEN 1 THEN 60000 WHEN 2 THEN 120000 WHEN 3 THEN 240000 WHEN 4 THEN 480000 ELSE 900000 END"
        );
    }

    #[test]
    fn child_env_keeps_no_scp_variable_but_the_relay_directory() {
        let broker = [
            ("PATH", "/usr/bin"),
            ("HOME", "/home/u"),
            ("SCP_DIR", "/elsewhere"),
            ("SCP_NATIVE", "1"),
            ("SCP_SWARM_BIN", "/opt/swarm"),
            ("SCP_CLI_ARGV", "[\"node\",\"/cli.js\"]"),
            ("SCP_TELEGRAM_BOT_TOKEN", "1:secret"),
            ("SCP_TELEGRAM_API_URL", "http://127.0.0.1:9"),
        ]
        .map(|(k, v)| (k.to_owned(), v.to_owned()));
        let mut env = child_env(broker.into_iter(), "/relay");
        env.sort();
        assert_eq!(
            env,
            [
                ("HOME".to_owned(), "/home/u".to_owned()),
                ("PATH".to_owned(), "/usr/bin".to_owned()),
                ("SCP_DIR".to_owned(), "/relay".to_owned())
            ]
        );
    }
}
