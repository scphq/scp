use crate::core::{Core, integer, now_ms, text};
use crate::identity::{SessionCall, SessionInput, SessionProof};
use crate::objectives::Impact;
use crate::proto::RpcError;
use crate::reports::{RESET_REPORTS, admitted_epoch, bare_pid};
use crate::state::{ConnectionId, Mode};
use crate::store::{Row, SqlValue};
use crate::views::{address, opt, session_presence as presence};
use rand::RngCore;
use scp_core::protocol::ErrorCode;
use scp_mcp::ps::start_key::{self, HOST};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::sync::Arc;

pub fn valid_handle(value: &str) -> bool {
    !matches!(value, "user" | "me" | "relay") && valid_name(value, 63, b"._-")
}
pub fn valid_harness(value: &str) -> bool {
    valid_name(value, 32, b"-")
}
pub fn valid_label(value: &str) -> bool {
    valid_name(value, 32, b"._-")
}
fn valid_name(value: &str, max: usize, punct: &[u8]) -> bool {
    !value.is_empty()
        && value.len() <= max
        && value.as_bytes()[0]
            .is_ascii_lowercase()
            .then_some(())
            .or_else(|| value.as_bytes()[0].is_ascii_digit().then_some(()))
            .is_some()
        && value
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || punct.contains(&b))
}
pub fn generic(harness: Option<&str>) -> bool {
    harness.is_none_or(|v| matches!(v, "cli" | "hook" | "mcp" | "shell"))
}
pub fn harness_fits(held: Option<&str>, claimed: &str) -> bool {
    held == Some(claimed) || generic(held)
}
pub fn same_provider(held: Option<&str>, claimed: &str) -> bool {
    held.is_some_and(|v| v.split('-').next() == claimed.split('-').next())
}
pub fn process_key(value: &str, full: bool) -> bool {
    let Some(raw) = value.strip_prefix("pid:") else {
        return false;
    };
    let (pid, start) = raw
        .split_once(':')
        .map_or((raw, None), |(p, s)| (p, Some(s)));
    !pid.is_empty()
        && pid.bytes().all(|b| b.is_ascii_digit())
        && match start {
            None => !full,
            Some(v) => {
                !v.is_empty()
                    && v.len() <= 64
                    && v.bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b':' || b == b'-')
            }
        }
}
fn validate_process_hint(fields: &Map<String, Value>) -> Result<(), RpcError> {
    let Some(value) = fields.get("process_key") else {
        return Ok(());
    };
    if let Some(key) = value.as_str()
        && start_key::valid_key(HOST, key)
        && fields
            .get("process")
            .and_then(Value::as_str)
            .and_then(start_key::full_pid)
            == start_key::full_pid(key)
    {
        return Ok(());
    }
    Err(RpcError::invalid_params(
        "process_key requires a full process with the same pid and a valid host start",
    ))
}

pub fn same_harness(a: &str, b: &str) -> bool {
    a == b
        || (process_key(a, false) && !process_key(a, true) && b.starts_with(&format!("{a}:")))
        || (process_key(b, false) && !process_key(b, true) && a.starts_with(&format!("{b}:")))
}
pub fn harness_session(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value.as_bytes()[0].is_ascii_alphanumeric()
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._:-".contains(&b))
}
pub fn hash(value: &str) -> String {
    hex::encode(Sha256::digest(value.as_bytes()))
}
pub fn token(prefix: &str) -> String {
    let mut bytes = [0u8; 32];
    rand::thread_rng().fill_bytes(&mut bytes);
    format!("{prefix}_{}", hex::encode(bytes))
}
pub fn valid_token(value: &str, prefix: &str) -> bool {
    value.strip_prefix(prefix).is_some_and(|v| {
        v.len() == 64
            && v.bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    })
}
pub fn clean_text(
    value: Option<&Value>,
    field: &str,
    max: usize,
) -> Result<Option<String>, RpcError> {
    crate::session::clean_text(value, field, max as u64)
}
pub fn clean_labels(value: Option<&Value>) -> Result<Value, RpcError> {
    let Some(value) = value.filter(|v| !v.is_null()) else {
        return Ok(json!({}));
    };
    let labels = value
        .as_object()
        .ok_or_else(|| RpcError::invalid_params("labels must be an object of strings"))?;
    if labels.len() > 16 {
        return Err(RpcError::new(ErrorCode::TooLarge, "at most 16 labels"));
    }
    let mut out = Map::new();
    for (key, value) in labels {
        if !valid_label(key) {
            return Err(RpcError::invalid_params("label is not a valid name"));
        }
        out.insert(
            key.clone(),
            json!(clean_text(Some(value), key, 128)?.unwrap_or_default()),
        );
    }
    Ok(Value::Object(out))
}
pub fn lineage_keys(value: Option<&Value>) -> Result<Vec<String>, RpcError> {
    let Some(value) = value.filter(|v| !v.is_null()) else {
        return Ok(Vec::new());
    };
    let values = value
        .as_array()
        .ok_or_else(|| RpcError::invalid_params("lineage is a list of process keys"))?;
    if values
        .iter()
        .any(|v| v.as_str().is_none_or(|s| s.len() > 128))
    {
        return Err(RpcError::invalid_params(
            "lineage is a list of process keys",
        ));
    }
    Ok(values
        .iter()
        .take(16)
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect())
}

pub fn revivable(row: &Row) -> bool {
    text(row, "kind") == Some("agent")
        && text(row, "hibernate").is_some()
        && text(row, "revive").is_some()
}

pub fn busy_since(row: &Row, since: i64, created: bool, now: i64, grace_ms: i64) -> bool {
    let seen = integer(row, "hook_seen").unwrap_or(0);
    seen > since || (created && seen >= now - grace_ms)
}

struct Claimed {
    row: Row,
    proof: Option<SessionProof>,
    admitted: bool,
    align_from: Option<String>,
    resume: Option<String>,
    retired: Option<String>,
    retired_addresses: Vec<String>,
    created: bool,
    subagent: bool,
    superseded: bool,
    /// the claim joined, rehomed or handed off its session, whose marker then follows the row once the claim commits
    membership: bool,
}

#[derive(Clone)]
pub(crate) struct Fields {
    pub(crate) model: Option<String>,
    pub(crate) cwd: Option<String>,
    pub(crate) parent: Option<String>,
    pub(crate) labels: Value,
    pub(crate) session: Option<String>,
    pub(crate) process: Option<String>,
    original_process: Option<String>,
    process_key: Option<String>,
    pub(crate) harness_session: Option<String>,
    pub(crate) harness_origin: Option<String>,
    pub(crate) harness_handoff: bool,
    pub(crate) under: Option<String>,
    /// the handle is the client's default for its harness and cwd, not a name given
    pub(crate) derived: bool,
    /// a hook's claim that takes only what its session owns: no new row, none by handle search
    pub(crate) join_only: bool,
    /// the connecting tool surface's own id: a claim with it supersedes the older surfaces of its harness session (rule 1)
    pub(crate) instance: Option<String>,
    /// a connecting claim, not a hook's
    pub(crate) connecting: bool,
}
#[derive(Clone)]
pub(crate) struct Scope {
    pub(crate) handle: String,
    pub(crate) lineage: Vec<String>,
    pub(crate) grant: Option<String>,
    pub(crate) nearest: Option<String>,
    pub(crate) rules: Value,
    pub(crate) exact: bool,
    pub(crate) subagent: Option<Subagent>,
    pub(crate) ticket: Option<String>,
}
#[derive(Clone)]
pub(crate) struct Subagent {
    pub(crate) kind: Option<String>,
    pub(crate) root: String,
    stop: bool,
}
pub(crate) struct Placement {
    pub parent: Option<Row>,
    pub grant: Option<Row>,
    pub refused: Option<&'static str>,
    pub ignored: Option<&'static str>,
}

struct PlacementHint {
    held: Row,
    scope: Scope,
    hooks_id: Option<String>,
    harness_session: Option<String>,
}

#[derive(Default)]
enum ShellPlace {
    #[default]
    Unknown,
    None,
    Itself,
    Inside(String),
    Under(String),
}

impl Core {
    pub async fn lineage_rows(
        &self,
        keys: &[String],
        exclude: &[&str],
    ) -> Result<Vec<Arc<Row>>, RpcError> {
        if self
            .policy
            .as_ref()
            .and_then(|v| v.pointer("/defaults/verifyLineage"))
            == Some(&Value::Bool(true))
        {
            return Ok(Vec::new());
        }
        for key in keys.iter().filter(|v| process_key(v, true)) {
            let rows=self.rows_by_id("SELECT id FROM endpoints WHERE kind = 'agent' AND process = ? AND substr(handle,1,5) != 'gone:' AND substr(handle,1,6) != '_gone_' ORDER BY connections > 0 OR (session IS NOT NULL AND substr(session,1,4) != 'sub:') DESC,COALESCE(depth,0),created_at,id", &[opt(Some(key))]).await?;
            let mut out = Vec::new();
            for row in rows {
                if exclude.contains(&text(&row, "id").unwrap_or("")) {
                    continue;
                }
                if !exclude.is_empty()
                    && self
                        .ancestors(&row)
                        .await?
                        .iter()
                        .any(|id| exclude.contains(&id.as_str()))
                {
                    continue;
                }
                out.push(row);
            }
            if !out.is_empty() {
                return Ok(out);
            }
        }
        Ok(Vec::new())
    }
    async fn exact_alias(&self, handle: &str) -> Result<Option<Row>, RpcError> {
        if !valid_handle(handle) {
            return Ok(None);
        }
        Ok(self
            .mail_handle(handle)
            .await?
            .filter(|row| text(row, "handle") != Some(handle)))
    }

    pub async fn place_lineage(
        &self,
        value: Option<&Value>,
        handle: Option<&str>,
        session: Option<&str>,
    ) -> Result<Option<String>, RpcError> {
        let rows = self.lineage_rows(&lineage_keys(value)?, &[]).await?;
        let found = if let Some(handle) = handle {
            rows.iter().find(|r| text(r, "handle") == Some(handle))
        } else if let Some(session) = session {
            rows.iter()
                .find(|r| text(r, "harness_session") == Some(session))
                .or_else(|| rows.iter().find(|r| text(r, "harness_session").is_none()))
        } else {
            rows.first()
        };
        Ok(found.and_then(|r| text(r, "id")).map(str::to_owned))
    }
    pub async fn end_exited(&self) -> Result<(), RpcError> {
        let processes = match self.endpoints.hooked(self.store.as_ref()).await? {
            Some(processes) => processes,
            None => self.store.all("SELECT DISTINCT process FROM endpoints WHERE kind = 'agent' AND connections = 0 AND hook_seen IS NOT NULL AND process IS NOT NULL",&[]).await?.iter().filter_map(|row| text(row, "process").map(str::to_owned)).collect(),
        };
        let mut alive = std::collections::HashMap::new();
        for process in processes {
            let Some(pid) = process
                .strip_prefix("pid:")
                .and_then(|key| key.split(':').next())
                .filter(|pid| {
                    !pid.is_empty() && pid.bytes().all(|byte| byte.is_ascii_digit()) && *pid != "0"
                })
            else {
                continue;
            };
            let running = match alive.get(pid) {
                Some(running) => *running,
                None => {
                    let running = self.procs.alive(&format!("pid:{pid}")).await;
                    alive.insert(pid.to_owned(), running);
                    running
                }
            };
            if !running {
                self.store.all(&format!("UPDATE endpoints SET {RESET_REPORTS}, hook_seen = NULL, hook_ended = ?, session = NULL WHERE kind = 'agent' AND connections = 0 AND hook_seen IS NOT NULL AND process = ?"), &[SqlValue::Int(now_ms()),opt(Some(&process))]).await?;
            }
        }
        Ok(())
    }
    pub async fn released(&self, row: &Row) -> bool {
        text(row, "kind") == Some("agent")
            && integer(row, "connections").unwrap_or(0) == 0
            && (presence(row, now_ms()) == "offline"
                || match text(row, "process") {
                    Some(key) => !self.procs.alive(key).await,
                    None => false,
                })
    }
    /// whether the claim's unspent grant respawns the revivable `held` under its name: the grant names `held`'s handle and places the claim
    /// under `held`'s own parent, and `held` is a local row of a fitting harness whose session ended, no connection holding it and no
    /// harness instance of it running. Its issuer reuses the name of its own sleeping child, as a new incarnation
    pub(crate) async fn grant_revives(
        &self,
        held: &Row,
        scope: &Scope,
        harness: &str,
        hooks: Option<&Row>,
    ) -> Result<bool, RpcError> {
        if scope.grant.is_none()
            || scope.exact
            || scope.subagent.is_some()
            || !revivable(held)
            || text(held, "parent_ep").is_none()
            || integer(held, "connections").unwrap_or(0) > 0
            || !self.local_row(held)
            || !harness_fits(text(held, "harness"), harness)
        {
            return Ok(false);
        }
        if let Some(key) = text(held, "process")
            && self.procs.alive(key).await
        {
            return Ok(false);
        }
        let placement = match hooks {
            Some(hooks) => self.placement(scope, None, Some(hooks)).await?,
            None => self.placement(scope, Some(held), None).await?,
        };
        Ok(placement
            .grant
            .as_ref()
            .is_some_and(|grant| text(grant, "name") == text(held, "handle"))
            && placement.parent.as_ref().and_then(|p| text(p, "id")) == text(held, "parent_ep"))
    }
    /// Where the shell sits for this claim. An agent is named only when this shell's observer hello binds it, which tells the shell its name.
    async fn shell_place(
        &self,
        hint: &PlacementHint,
        self_keys: Option<&Value>,
    ) -> Result<ShellPlace, RpcError> {
        if self.policy.as_ref().is_some_and(|policy| {
            policy.pointer("/defaults/verifyLineage") == Some(&Value::Bool(true))
                || policy.pointer("/defaults/verify_lineage") == Some(&Value::Bool(true))
        }) {
            return Ok(ShellPlace::Unknown);
        }
        let held = &hint.held;
        let hooks = match &hint.hooks_id {
            Some(id) => Some(self.must_endpoint(id).await?),
            None => None,
        };
        let place = self.placement(&hint.scope, None, hooks.as_ref()).await?;
        if place.grant.is_some() || place.refused.is_some() || place.ignored.is_some() {
            return Ok(ShellPlace::Unknown);
        }
        let bound = self
            .place_lineage(self_keys, None, hint.harness_session.as_deref())
            .await?;
        if bound.as_deref() != place.parent.as_ref().and_then(|parent| text(parent, "id")) {
            return Ok(ShellPlace::Unknown);
        }
        let Some(parent) = place.parent else {
            return Ok(if text(held, "parent_ep").is_some() {
                ShellPlace::None
            } else {
                ShellPlace::Unknown
            });
        };
        if bound.as_deref() == text(held, "parent_ep") || !self.local_row(&parent) {
            return Ok(ShellPlace::Unknown);
        }
        if bound.as_deref() == text(held, "id") {
            return Ok(ShellPlace::Itself);
        }
        let above = self.ancestors(&parent).await?;
        if let Some(root) = above.last()
            && self
                .endpoint(root)
                .await?
                .is_none_or(|row| text(&row, "parent_ep").is_some())
        {
            return Ok(ShellPlace::Unknown);
        }
        let inside = above
            .iter()
            .any(|ancestor| Some(ancestor.as_str()) == text(held, "id"));
        Ok(if inside {
            ShellPlace::Inside(address(&parent))
        } else {
            ShellPlace::Under(address(&parent))
        })
    }

    /// the claim's place: under the nearest lineage endpoint, or under a valid grant's endpoint at or below it; a stale grant refuses only a claim with no lineage
    pub(crate) async fn placement(
        &self,
        scope: &Scope,
        exclude: Option<&Row>,
        hooks: Option<&Row>,
    ) -> Result<Placement, RpcError> {
        let plain = |parent: Option<Row>| Placement {
            parent,
            grant: None,
            refused: None,
            ignored: None,
        };
        if let Some(sub) = &scope.subagent {
            return Ok(plain(self.by_id(&sub.root).await?));
        }
        let out: Vec<&str> = exclude
            .or(hooks)
            .and_then(|r| text(r, "id"))
            .into_iter()
            .collect();
        let lineage = self
            .lineage_rows(&scope.lineage, &out)
            .await?
            .into_iter()
            .next()
            .map(Arc::unwrap_or_clone);
        let Some(grant_hash) = &scope.grant else {
            return Ok(plain(lineage));
        };
        let grant = self
            .store
            .all(
                "SELECT * FROM grants WHERE token_hash = ?",
                &[opt(Some(grant_hash))],
            )
            .await?
            .into_iter()
            .next();
        if let Some(spender) = self
            .spent_grant(scope)
            .await?
            .as_ref()
            .and_then(|g| text(g, "used_by"))
            && let Some(parent) = &lineage
            && (text(parent, "id") == Some(spender)
                || self.ancestors(parent).await?.iter().any(|id| id == spender))
        {
            return Ok(plain(lineage));
        }
        let stale = |reason: &'static str, lineage: Option<Row>| match lineage {
            Some(parent) => Placement {
                parent: Some(parent),
                grant: None,
                refused: None,
                ignored: Some(reason),
            },
            None => Placement {
                parent: None,
                grant: None,
                refused: Some(reason),
                ignored: None,
            },
        };
        let refused = |reason: &'static str, lineage: Option<Row>| Placement {
            parent: lineage,
            grant: None,
            refused: Some(reason),
            ignored: None,
        };
        let Some(grant) = grant else {
            return Ok(stale("grant invalid", lineage));
        };
        let live = |row: &Option<Row>| {
            row.as_ref()
                .is_some_and(|r| !text(r, "handle").unwrap_or("").starts_with("gone:"))
        };
        let issuer = self.by_id(text(&grant, "issuer").unwrap_or("")).await?;
        let under = self.by_id(text(&grant, "under").unwrap_or("")).await?;
        if integer(&grant, "expires_at").unwrap_or(0) <= now_ms()
            || integer(&grant, "revoked_at").is_some()
            || !live(&issuer)
            || !live(&under)
            || under.as_ref().and_then(|r| text(r, "kind")) != Some("agent")
        {
            return Ok(stale("grant invalid", lineage));
        }
        if text(&grant, "used_by").is_some() {
            return Ok(stale("grant used", lineage));
        }
        let under = under.ok_or_else(RpcError::internal)?;
        let handle = exclude
            .and_then(|r| text(r, "handle"))
            .unwrap_or(&scope.handle);
        if text(&grant, "name").is_some_and(|name| name != handle) {
            return Ok(refused("grant for another name", lineage));
        }
        let under_above = self.ancestors(&under).await?;
        if let Some(row) = exclude
            && let Some(id) = text(row, "id")
            && (text(&under, "id") == Some(id) || under_above.iter().any(|v| v == id))
        {
            return Ok(refused("grant under the claimed endpoint", lineage));
        }
        if let Some(parent) = &lineage
            && text(&under, "id") != text(parent, "id")
            && !under_above
                .iter()
                .any(|id| Some(id.as_str()) == text(parent, "id"))
        {
            return Ok(refused("grant above lineage", lineage));
        }
        Ok(Placement {
            parent: Some(under),
            grant: Some(grant),
            refused: None,
            ignored: None,
        })
    }
    pub(crate) fn restarts(&self, row: &Row, parent: Option<&Row>, process: Option<&str>) -> bool {
        if parent.and_then(|r| text(r, "id")) == text(row, "id") {
            return process
                .zip(text(row, "process"))
                .is_some_and(|(a, b)| same_harness(a, b));
        }
        parent.and_then(|r| text(r, "id")) == text(row, "parent_ep")
            || (parent.is_none() && integer(row, "linked").is_some())
    }
    /// whether a claim that walked to `row`, a released row, by its `n`th handle may take it over: one at the claim's own handle that was given
    /// rather than derived, the claim's own harness session's or its origin's, one its own harness process holds, one whose grant the claim
    /// redeems, or one of no other harness session that `keeps` nothing. A handle collision alone never passes a session's endpoint to another
    async fn proven(
        &self,
        row: &Row,
        n: usize,
        scope: &Scope,
        fields: &Fields,
        harness: &str,
        hooks: Option<&Row>,
    ) -> Result<bool, RpcError> {
        let reported = text(row, "harness_session");
        if n == 1 && !fields.derived {
            return Ok(true);
        }
        if reported.is_some()
            && (reported == fields.harness_session.as_deref()
                || reported == fields.harness_origin.as_deref())
        {
            return Ok(true);
        }
        if fields
            .process
            .as_deref()
            .zip(text(row, "process"))
            .is_some_and(|(a, b)| same_harness(a, b))
        {
            return Ok(true);
        }
        let raw = Fields {
            process: fields.original_process.clone(),
            ..fields.clone()
        };
        if self.redeems(row, scope, &raw, harness, hooks).await? {
            return Ok(true);
        }
        let foreign = reported.is_some() && fields.harness_session.is_some();
        Ok(!foreign && !self.keeps(row, fields).await?)
    }
    /// what no claim without proof takes from `row`: a harness process still running its session, and, from a claim that reports a harness
    /// session `row` never did, its children, a worker it runs on another machine and its unread mail. A claim with no harness session cannot
    /// show a restart of its own session any other way, so it keeps those
    async fn keeps(&self, row: &Row, fields: &Fields) -> Result<bool, RpcError> {
        if integer(row, "hook_ended").is_none()
            && let Some(key) = text(row, "process")
            && self.procs.alive(key).await
        {
            return Ok(true);
        }
        if fields.harness_session.is_none() {
            return Ok(false);
        }
        let id = opt(text(row, "id"));
        if !self
            .store
            .all(
                "SELECT 1 AS y WHERE EXISTS (SELECT 1 FROM endpoints WHERE parent_ep = ? AND substr(handle,1,5) != 'gone:' AND substr(handle,1,6) != '_gone_') OR EXISTS (SELECT 1 FROM spawn_via WHERE spawner = ? AND ended_at IS NULL)",
                &[id.clone(), id.clone()],
            )
            .await?
            .is_empty()
        {
            return Ok(true);
        }
        Ok(!self
            .store
            .all(
                "SELECT 1 AS y FROM deliveries WHERE endpoint = ? AND acked_at IS NULL AND expires_at > ? LIMIT 1",
                &[id, SqlValue::Int(now_ms())],
            )
            .await?
            .is_empty())
    }
    async fn returns(
        &self,
        row: &Row,
        parent: Option<&Row>,
        scope: &Scope,
        fields: &Fields,
        harness: &str,
        hooks: Option<&Row>,
    ) -> Result<bool, RpcError> {
        if self.restarts(row, parent, fields.process.as_deref()) {
            return Ok(true);
        }
        let raw = Fields {
            process: fields.original_process.clone(),
            ..fields.clone()
        };
        if self.redeems(row, scope, &raw, harness, hooks).await? {
            return Ok(true);
        }
        Ok(parent.is_none()
            && scope.grant.is_none()
            && fields.harness_session.is_some()
            && text(row, "harness_session") == fields.harness_session.as_deref())
    }
    async fn named_or_granted(&self, row: &Row) -> Result<bool, RpcError> {
        Ok(integer(row, "named").is_some()
            || !self
                .store
                .all(
                    "SELECT 1 AS y FROM grants WHERE used_by = ? AND name = ? LIMIT 1",
                    &[opt(text(row, "id")), opt(text(row, "handle"))],
                )
                .await?
                .is_empty())
    }
    /// the row at the wanted handle that rule 6 takes back for a connecting claim's harness session, else its origin, once its hooks'
    /// endpoint lets go: a revivable row too, as a resumed session that forked under a new id takes back its stopped worker's name
    async fn resumed_for(
        &self,
        harness: &str,
        scope: &Scope,
        fields: &Fields,
        hooks: &Row,
    ) -> Result<Option<Row>, RpcError> {
        for reported in [&fields.harness_session, &fields.harness_origin]
            .into_iter()
            .flatten()
        {
            if let Some(found) = self
                .resumable(harness, reported, scope, fields, None, Some(hooks))
                .await?
                && text(&found, "id") != text(hooks, "id")
                && text(&found, "handle") == Some(scope.handle.as_str())
            {
                return Ok(Some(found));
            }
        }
        Ok(None)
    }
    async fn resumable(
        &self,
        harness: &str,
        session: &str,
        scope: &Scope,
        fields: &Fields,
        instead: Option<&Row>,
        hooks: Option<&Row>,
    ) -> Result<Option<Row>, RpcError> {
        let rows=self.store.all("SELECT * FROM endpoints WHERE kind = 'agent' AND harness_session = ? AND connections = 0 AND (session IS NULL OR substr(session,1,4) != 'sub:') AND substr(handle,1,5) != 'gone:' AND substr(handle,1,6) != '_gone_' ORDER BY named IS NULL,COALESCE(last_seen,created_at) DESC",&[opt(Some(session))]).await?;
        if rows.is_empty() {
            return Ok(None);
        }
        let parent = if let Some(row) = instead {
            match text(row, "parent_ep") {
                Some(id) => self.by_id(id).await?,
                None => None,
            }
        } else {
            self.placement(scope, None, hooks).await?.parent
        };
        let spender = if let Some(grant) = &scope.grant {
            Some(
                self.store
                    .all(
                        "SELECT used_by FROM grants WHERE token_hash = ? AND used_by IS NOT NULL AND revoked_at IS NULL",
                        &[opt(Some(grant))],
                    )
                    .await?
                    .first()
                    .and_then(|row| text(row, "used_by"))
                    .unwrap_or("")
                    .to_owned(),
            )
        } else {
            None
        };
        for row in rows {
            if spender
                .as_deref()
                .is_some_and(|id| Some(id) != text(&row, "id"))
            {
                continue;
            }
            if instead.is_some_and(|r| {
                text(r, "id") == text(&row, "id")
                    || integer(&row, "created_at").unwrap_or(0)
                        > integer(r, "created_at").unwrap_or(0)
            }) {
                continue;
            }
            if !harness_fits(text(&row, "harness"), harness)
                && !same_provider(text(&row, "harness"), harness)
            {
                continue;
            }
            if stored_elsewhere(
                &row,
                Some(session),
                fields,
                older_surface(fields, scope),
                false,
            ) {
                continue;
            }
            if self.released(&row).await
                && self
                    .returns(
                        &row,
                        parent.as_ref(),
                        scope,
                        &Fields {
                            harness_session: Some(session.into()),
                            ..fields.clone()
                        },
                        harness,
                        hooks,
                    )
                    .await?
            {
                return Ok(Some(row));
            }
        }
        Ok(None)
    }
    /// the agent an exact claim with `under` that no other rule lets take `held` re-homes it under, as a new endpoint of the claim would sit
    /// there: `held` is a root only `--as` claims held (a resume token, no trace of a harness session's hooks, process or waker, unplaced, no
    /// child on another machine nor worker there), released and of a fitting harness, and the claim's own placement puts it under that agent
    /// (placed) or nowhere, from where it links under it or the claim is refused
    /// whether a session's hooks row may take a held handle back: the outer test of the hooks claim loop
    async fn claimable_back(
        &self,
        held: &Row,
        scope: &Scope,
        harness: &str,
        hooks: &Row,
    ) -> Result<bool, RpcError> {
        Ok((!revivable(held)
            || self
                .grant_revives(held, scope, harness, Some(hooks))
                .await?)
            && self.released(held).await
            && harness_fits(text(held, "harness"), harness))
    }

    /// renames a connectionless, unrevivable agent row idle past the handle bound out of the way, freeing its handle and
    /// releasing its items (SPEC 6.4 rule 3)
    async fn retire_stale(&self, held: &Row, retired: &mut Vec<String>) -> Result<bool, RpcError> {
        let bound_ms = i64::try_from(
            self.limits
                .get("handleBoundS")
                .unwrap_or(scp_core::protocol::LIMITS.handle_bound_s),
        )
        .unwrap_or(i64::MAX)
        .saturating_mul(1000);
        let seen = integer(held, "last_seen")
            .or_else(|| integer(held, "created_at"))
            .unwrap_or(0);
        let Some(id) = text(held, "id").filter(|_| {
            text(held, "kind") == Some("agent")
                && integer(held, "connections").unwrap_or(0) == 0
                && !revivable(held)
                && seen < now_ms().saturating_sub(bound_ms)
        }) else {
            return Ok(false);
        };
        Box::pin(self.obj_before_binding(id)).await?;
        self.store
            .all(
                &format!("UPDATE endpoints SET {RESET_REPORTS}, handle = ?, session = NULL, session_key = NULL, process_key = NULL, peek = NULL WHERE id = ?"),
                &[
                    opt(Some(&format!("{}{id}", crate::world::GONE))),
                    opt(Some(id)),
                ],
            )
            .await?;
        self.store
            .all(
                "DELETE FROM peek_turns WHERE endpoint = ?",
                &[opt(Some(id))],
            )
            .await?;
        self.store
            .all("DELETE FROM aliases WHERE endpoint = ?", &[opt(Some(id))])
            .await?;
        Box::pin(self.obj_retire_in_tx(id)).await?;
        Box::pin(self.obj_changed(&[], Impact::All)).await?;
        retired.push(id.to_owned());
        Ok(true)
    }

    async fn rehomes(
        &self,
        held: &Row,
        harness: &str,
        fields: &Fields,
        scope: &Scope,
    ) -> Result<Option<(Row, bool)>, RpcError> {
        let Some(under) = fields.under.as_deref() else {
            return Ok(None);
        };
        let handle = text(held, "handle").unwrap_or_default();
        let bound_ms = i64::try_from(
            self.limits
                .get("handleBoundS")
                .unwrap_or(scp_core::protocol::LIMITS.handle_bound_s),
        )
        .unwrap_or(i64::MAX)
        .saturating_mul(1000);
        if revivable(held)
            || text(held, "token_hash").is_none()
            || [
                "hibernate",
                "process",
                "session",
                "harness_session",
                "harness_origin",
                "wake",
            ]
            .iter()
            .any(|column| text(held, column).is_some())
            || ["hook_seen", "hook_ended"]
                .iter()
                .any(|column| integer(held, column).is_some())
            || integer(held, "wakers").unwrap_or(0) > 0
            || !Core::is_local_row(held)
            || integer(held, "last_seen")
                .or_else(|| integer(held, "created_at"))
                .unwrap_or(0)
                < now_ms().saturating_sub(bound_ms)
            || !self.released(held).await
            || !self.unplaced(held).await?
            || !(harness_fits(text(held, "harness"), harness)
                || same_provider(text(held, "harness"), harness))
            || !self
                .store
                .all(
                    "SELECT 1 AS y WHERE EXISTS (SELECT 1 FROM endpoints WHERE parent_addr = ? OR substr(parent_addr, length(parent_addr) - length(?)) = ?) OR EXISTS (SELECT 1 FROM spawn_via WHERE spawner = ? AND ended_at IS NULL)",
                    &[
                        opt(Some(handle)),
                        opt(Some(handle)),
                        opt(Some(&format!("/{handle}"))),
                        opt(text(held, "id")),
                    ],
                )
                .await?
                .is_empty()
        {
            return Ok(None);
        }
        let placement = self.placement(scope, Some(held), None).await?;
        if placement.refused.is_some() || placement.grant.is_some() {
            return Ok(None);
        }
        let parent = match self.lookup(under).await {
            Ok(parent) => parent,
            Err(_) => return Ok(None),
        };
        if text(&parent, "kind") != Some("agent") || text(&parent, "id") == text(held, "id") {
            return Ok(None);
        }
        Ok(match &placement.parent {
            Some(placed) => (text(placed, "id") == text(&parent, "id")).then_some((parent, true)),
            None => self
                .may_link_under(held, &parent)
                .await?
                .then_some((parent, false)),
        })
    }
    /// a new row's tree, caps (besides those a reset kept), own rules and the grant's groups
    pub(crate) async fn place(
        &mut self,
        row: &Row,
        scope: &Scope,
        fields: &Fields,
    ) -> Result<(), RpcError> {
        let id = text(row, "id").ok_or_else(RpcError::internal)?;
        let place = self.placement(scope, Some(row), None).await?;
        if let Some(reason) = place.refused {
            return Err(self.grant_refused(scope, reason));
        }
        if let Some(reason) = place.ignored {
            self.audit(
                "scope_grant_ignored",
                Some(id),
                None,
                json!({"target": address(row), "reason": reason}),
            )
            .await?;
        }
        let depth = place
            .parent
            .as_ref()
            .map_or(0, |r| integer(r, "depth").unwrap_or(0) + 1);
        if depth > 32 {
            return Err(RpcError::new(
                ErrorCode::ScopeRefused,
                format!(
                    "{} would sit deeper than 32 under {}",
                    scope.handle,
                    place.parent.as_ref().map(address).unwrap_or_default()
                ),
            ));
        }
        if let Some(grant) = &place.grant {
            self.spend(grant, id, fields.cwd.as_deref()).await?;
            let mut labels = crate::grants::json_column(grant, "labels", json!({}));
            if let (Some(dst), Some(src)) = (
                labels.as_object_mut(),
                crate::grants::json_column(row, "labels", json!({})).as_object(),
            ) {
                dst.extend(src.clone());
            }
            self.store.all("UPDATE endpoints SET labels = ?,title = CASE WHEN title IS NULL OR title IS title_auto THEN COALESCE(?,title) ELSE title END,title_auto = CASE WHEN ? IS NOT NULL AND (title IS NULL OR title IS title_auto) THEN NULL ELSE title_auto END WHERE id = ?",&[opt(Some(&labels.to_string())),opt(text(grant,"title")),opt(text(grant,"title")),opt(Some(id))]).await?;
        }
        self.place_scope(
            row,
            place.parent.as_ref(),
            place.grant.as_ref(),
            depth,
            &scope.rules,
        )
        .await?;
        if let Some(grant) = &place.grant {
            let issuer = self.address_of(text(grant, "issuer").unwrap_or("")).await?;
            if text(grant, "peek") == Some("local")
                && !self.store.all("UPDATE endpoints SET peek = 'local' WHERE id = ? AND peek IS NULL RETURNING id",&[opt(Some(id))]).await?.is_empty()
            {
                self.audit("peek_set",Some(id),None,json!({"by":issuer,"auth":"grant","target":address(row),"before":null,"after":"local"})).await?;
            }
            if let Some(prompt) = text(grant, "prompt")
                && self
                    .by_id(id)
                    .await?
                    .is_some_and(|r| text(&r, "peek").is_some())
            {
                self.store
                    .all(
                        "INSERT INTO peek_turns (endpoint,at,role,text) VALUES (?,?,'user',?)",
                        &[opt(Some(id)), SqlValue::Int(now_ms()), opt(Some(prompt))],
                    )
                    .await?;
            }
            Box::pin(self.obj_map_in_tx(grant, id)).await?;
        }
        if let Some(parent) = &place.parent {
            let mut detail = json!({"by":match place.grant.as_ref().and_then(|r|text(r,"issuer")){Some(id)=>self.address_of(id).await?,None=>address(row)},"target":address(row),"parent":address(parent)});
            if place.grant.is_some() {
                detail["grant"] = json!(true);
            }
            self.audit("scope_place", Some(id), None, detail).await?;
        }
        Ok(())
    }

    async fn insert_claim(&self, handle: &str, harness: &str) -> Result<Row, RpcError> {
        self.store
            .all(
                "INSERT INTO endpoints (id,handle,kind,harness,labels,created_at,depth)
                 VALUES (?,?,'agent',?,'{}',?,0) RETURNING *",
                &[
                    opt(Some(&token("ep"))),
                    opt(Some(handle)),
                    opt(Some(harness)),
                    SqlValue::Int(now_ms()),
                ],
            )
            .await?
            .pop()
            .ok_or_else(RpcError::internal)
    }

    async fn claim_row(
        &mut self,
        harness: &str,
        fields: &Fields,
        scope: &Scope,
        transient: bool,
        hint: &mut Option<Box<PlacementHint>>,
    ) -> Result<Claimed, RpcError> {
        self.end_exited().await?;
        let ticketed = match &scope.ticket {
            Some(ticket) if !transient => Some(self.ticketed(ticket, harness).await?),
            _ => None,
        };
        let mut surfaced = if transient || ticketed.is_some() {
            None
        } else {
            self.surfaced_row(harness, fields, scope).await?
        };
        let mut row = if surfaced.is_some() {
            surfaced.clone()
        } else if let Some(session) = fields.session.as_ref().filter(|_| ticketed.is_none()) {
            // Bound the pid:N: prefix so ordinary claims still use the session index.
            let bare = transient && bare_pid(session);
            let lower = bare.then(|| format!("{session}:"));
            let upper = bare.then(|| format!("{session};"));
            self.store
                .all(
                    "SELECT * FROM endpoints WHERE kind = 'agent' AND (harness = ? OR harness IN ('cli','hook','mcp','shell'))
                     AND (session = ? OR (session >= ? AND session < ? AND (connections = 0 OR hook_seen >= ?)))
                     AND substr(handle,1,5) != 'gone:' AND substr(handle,1,6) != '_gone_'
                     ORDER BY COALESCE(last_seen,created_at) DESC LIMIT 1",
                    &[
                        opt(Some(harness)),
                        opt(Some(session)),
                        opt(lower.as_deref()),
                        opt(upper.as_deref()),
                        SqlValue::Int(now_ms() - scp_core::protocol::LIMITS.hook_online_s as i64 * 1000),
                    ],
                )
                .await?
                .into_iter()
                .next()
        } else {
            None
        };
        let mut proof = if harness == "claude-code"
            && !scope.exact
            && scope.subagent.is_none()
            && scope.ticket.is_none()
        {
            self.session_proof(SessionInput {
                call: if transient {
                    SessionCall::Hook
                } else {
                    SessionCall::Claim
                },
                process: fields.original_process.as_deref(),
                hint: fields.process_key.as_deref(),
                key: fields.session.as_deref(),
                reported: fields.harness_session.as_deref(),
                event: None,
                target: row.as_ref(),
            })
            .await?
        } else {
            None
        };
        let original = fields;
        let effective = proof.as_ref().and_then(|p| p.resolved.as_ref()).map(|r| {
            let process = text(r, "process").map(str::to_owned);
            Fields {
                session: fields.session.as_ref().and(process.clone()),
                process,
                ..fields.clone()
            }
        });
        if row.is_none()
            && let Some(candidate) = proof.as_ref().and_then(|p| p.resolved.as_ref())
            && let Some(accepted) = &effective
        {
            if !transient
                && let Some(held) = self.surfaced_row(harness, accepted, scope).await?
                && text(&held, "id") == text(candidate, "id")
            {
                surfaced = Some(held.clone());
                row = Some(held);
            } else if accepted.session.is_some()
                && text(candidate, "session") == accepted.session.as_deref()
            {
                row = Some(candidate.clone());
            }
        }
        let fields = effective
            .as_ref()
            .filter(|_| row.is_some())
            .unwrap_or(original);
        let hooks_id = row
            .as_ref()
            .filter(|r| {
                scope.exact
                    && !transient
                    && text(r, "token_hash").is_none()
                    && text(r, "session") == fields.session.as_deref()
            })
            .and_then(|r| text(r, "id"))
            .map(str::to_owned);
        let open = row
            .as_ref()
            .is_none_or(|r| presence(r, now_ms()) == "offline");
        let mut superseded = match &row {
            Some(held) if !transient && !open => {
                self.supersedes(held, harness, fields, scope, ticketed.is_some())?
            }
            _ => false,
        };
        let mut session = match &surfaced {
            Some(held) => text(held, "session").map(str::to_owned),
            None => fields.session.clone(),
        };
        let direct = if !transient
            && let Some(hooks) = &row
            && let Some(attempt) = proof.as_mut()
            && let Some(tool) = attempt.tool_for(text(hooks, "id").unwrap_or_default())
            && (integer(hooks, "named").is_some()
                || self
                    .resumed_for(harness, scope, original, hooks)
                    .await?
                    .is_none())
        {
            let tool_fields = Fields {
                process: text(tool, "process").map(str::to_owned),
                ..fields.clone()
            };
            superseded |= self.supersedes(tool, harness, &tool_fields, scope, false)?;
            attempt.direct = true;
            true
        } else {
            false
        };
        if !direct && let Some(held) = &row {
            if presence(held, now_ms()) == "offline" {
                self.store
                    .all(
                        "UPDATE endpoints SET session = NULL WHERE id = ?",
                        &[opt(text(held, "id"))],
                    )
                    .await?;
                row = None;
            } else if !transient {
                let other = self.other_surface(held, fields);
                let same = fields
                    .process
                    .as_deref()
                    .zip(text(held, "process"))
                    .is_some_and(|(a, b)| {
                        ((integer(held, "connections").unwrap_or(0) == 0
                            && if text(held, "token_hash").is_none() {
                                same_harness(a, b)
                            } else {
                                a == b && process_key(a, true)
                            })
                            || (text(held, "handle") == Some(scope.handle.as_str())
                                && integer(held, "connections").unwrap_or(0) > 0
                                && a == b
                                && process_key(a, true)))
                            && !other
                    });
                if !same && !superseded {
                    row = None;
                    session = None;
                }
            } else {
                session = text(held, "session").map(str::to_owned);
            }
        }
        if row.is_none() && session.is_some() && effective.is_some() {
            session = original.session.clone();
        }
        let fields = if row.is_some() { fields } else { original };
        let mut moved_hooks = None;
        let mut retired_addresses = Vec::new();
        if let Some(found) = &ticketed
            && let (Some(session), Some(process)) = (fields.session.as_deref(), fields.process.as_deref())
            && let Some(hooks) = self.store.all("SELECT * FROM endpoints WHERE kind = 'agent' AND (harness = ? OR harness IN ('cli','hook','mcp','shell')) AND session = ? AND id != ? AND token_hash IS NULL AND named IS NULL AND substr(handle,1,5) != 'gone:' AND substr(handle,1,6) != '_gone_' LIMIT 1",&[opt(Some(harness)),opt(Some(session)),opt(text(found,"id"))]).await?.into_iter().next()
            && text(&hooks, "process").is_some_and(|key| same_harness(key, process))
        {
            moved_hooks = Some(hooks);
        }
        let mut back = None;
        let mut returned = false;
        if !transient
            && !superseded
            && !direct
            && let Some(hooks) = row.clone()
            && text(&hooks, "token_hash").is_none()
            && integer(&hooks, "named").is_none()
            && text(&hooks, "handle") != Some(scope.handle.as_str())
        {
            let suffixed_hooks = text(&hooks, "handle").unwrap_or("").starts_with(&format!(
                "{}-",
                scope.handle.chars().take(58).collect::<String>()
            ));
            if !scope.exact {
                back = self.resumed_for(harness, scope, original, &hooks).await?;
            }
            if back.is_some() {
                moved_hooks = Some(hooks.clone());
                row = back.clone();
            }
            for n in 1..if back.is_some() || suffixed_hooks {
                1
            } else if scope.exact {
                2
            } else {
                1000
            } {
                let handle = suffixed(&scope.handle, n);
                let free = match self.by_handle(&handle).await? {
                    None => self.alias_target(&handle).await?.is_none(),
                    Some(held) => {
                        if self.claimable_back(&held, scope, harness, &hooks).await?
                            && self
                                .proven(&held, n, scope, original, harness, Some(&hooks))
                                .await?
                            && self
                                .returns(
                                    &held,
                                    self.placement(scope, None, Some(&hooks))
                                        .await?
                                        .parent
                                        .as_ref(),
                                    scope,
                                    original,
                                    harness,
                                    None,
                                )
                                .await?
                        {
                            moved_hooks = Some(hooks.clone());
                            row = Some(held);
                            returned = true;
                            break;
                        }
                        self.retire_stale(&held, &mut retired_addresses).await?
                    }
                };
                if free {
                    self.store
                        .all(
                            "UPDATE endpoints SET handle = ? WHERE id = ?",
                            &[opt(Some(&handle)), opt(text(&hooks, "id"))],
                        )
                        .await?;
                    Box::pin(self.obj_changed(&[], Impact::All)).await?;
                    row = self.by_id(text(&hooks, "id").unwrap_or("")).await?;
                    break;
                }
            }
        }
        let fields = if back.is_some() || returned {
            original
        } else {
            fields
        };
        if returned && effective.is_some() {
            session = original.session.clone();
        }
        let exact = scope.exact;
        let mut resumed = false;
        if let Some(found) = ticketed.clone() {
            row = Some(found);
            session = fields.session.clone();
            resumed = true;
        } else if back.is_some() {
            session = fields.session.clone();
            resumed = true;
        } else if row.is_none() && open && !exact && scope.subagent.is_none() {
            for reported in [&fields.harness_session, &fields.harness_origin]
                .into_iter()
                .flatten()
            {
                if let Some(found) = self
                    .resumable(harness, reported, scope, fields, None, None)
                    .await?
                {
                    row = Some(found);
                    session = fields.session.clone();
                    resumed = true;
                    break;
                }
            }
        }
        if row.is_none() && fields.join_only {
            return Err(RpcError::new(
                ErrorCode::NotFound,
                "this session has no endpoint yet: its tool surface makes it",
            ));
        }
        let mut joined = row.is_some() && !resumed && !returned;
        let mut created = false;
        let mut live = false;
        let mut own = false;
        if row.is_none() {
            for n in 1..if exact { 2 } else { 1000 } {
                let handle = suffixed(&scope.handle, n);
                let Some(held) = self.by_handle(&handle).await? else {
                    if self.alias_target(&handle).await?.is_some() {
                        continue;
                    }
                    row = Some(self.insert_claim(&handle, harness).await?);
                    created = true;
                    break;
                };
                let fields = effective
                    .as_ref()
                    .filter(|_| proof.as_ref().is_some_and(|p| p.admits(&held)))
                    .unwrap_or(original);
                let other_session = text(&held, "harness_session").is_some()
                    && fields.harness_session.is_some()
                    && text(&held, "harness_session") != fields.harness_session.as_deref()
                    && (crate::wake::broker_wake(&held)
                        || fields
                            .process
                            .as_deref()
                            .zip(text(&held, "process"))
                            .is_some_and(|(a, b)| same_harness(a, b)));
                let outlived = integer(&held, "connections").unwrap_or(0) > 0
                    && match text(&held, "process") {
                        Some(key) => {
                            !self
                                .procs
                                .alive(
                                    key.splitn(3, ':')
                                        .take(2)
                                        .collect::<Vec<_>>()
                                        .join(":")
                                        .as_str(),
                                )
                                .await
                        }
                        None => false,
                    };
                let foreign_sub = scope.subagent.as_ref().is_some_and(|sub| {
                    text(&held, "id") == Some(sub.root.as_str())
                        || text(&held, "session").is_some_and(|v| {
                            v.starts_with("sub:") && Some(v) != fields.session.as_deref()
                        })
                });
                let kept = stored_elsewhere(
                    &held,
                    fields.harness_session.as_deref(),
                    fields,
                    older_surface(fields, scope),
                    fields.derived
                        && scope.grant.is_none()
                        && !scope.exact
                        && scope.subagent.is_none(),
                );
                let retired = if text(&held, "kind") == Some("agent")
                    && (!revivable(&held)
                        || (!transient && self.grant_revives(&held, scope, harness, None).await?))
                    && (self.released(&held).await || (!transient && outlived))
                    && harness_fits(text(&held, "harness"), harness)
                    && (revivable(&held) || !other_session)
                    && !kept
                    && !foreign_sub
                {
                    let mine = transient
                        && fields
                            .process
                            .as_deref()
                            .zip(text(&held, "process"))
                            .is_some_and(|(a, b)| same_harness(a, b));
                    let ended = integer(&held, "hook_ended").is_some()
                        || integer(&held, "last_seen")
                            .or_else(|| integer(&held, "created_at"))
                            .unwrap_or(0)
                            < now_ms() - 60_000
                        || match text(&held, "process") {
                            Some(key) => !self.procs.alive(key).await,
                            None => false,
                        };
                    if (!transient || mine || ended)
                        && self.proven(&held, n, scope, fields, harness, None).await?
                        && self
                            .returns(
                                &held,
                                self.placement(scope, None, None).await?.parent.as_ref(),
                                scope,
                                fields,
                                harness,
                                None,
                            )
                            .await?
                    {
                        row = Some(held);
                        own = mine;
                        break;
                    }
                    self.retire_stale(&held, &mut retired_addresses).await?
                } else if exact
                    && text(&held, "kind") == Some("agent")
                    && text(&held, "process").is_none()
                    && text(&held, "session").is_none()
                    && harness_fits(text(&held, "harness"), harness)
                    && self.restarts(
                        &held,
                        self.placement(scope, None, None).await?.parent.as_ref(),
                        None,
                    )
                {
                    live = presence(&held, now_ms()) != "offline";
                    row = Some(held);
                    joined = true;
                    break;
                } else {
                    self.retire_stale(&held, &mut retired_addresses).await?
                };
                if retired {
                    row = Some(self.insert_claim(&handle, harness).await?);
                    created = true;
                    break;
                }
            }
        }
        let held = if row.is_none() && exact {
            self.by_handle(&scope.handle).await?
        } else {
            None
        };
        let rehome = match &held {
            Some(held) => self.rehomes(held, harness, fields, scope).await?,
            None => None,
        };
        let refuse = |held: &Row| {
            exact_refusal(held, &scope.handle, harness, || {
                *hint = Some(Box::new(PlacementHint {
                    held: held.clone(),
                    scope: scope.clone(),
                    hooks_id,
                    harness_session: original.harness_session.clone(),
                }));
            })
        };
        if rehome.is_some() {
            row = held;
        } else if let Some(held) = held {
            return Err(refuse(&held));
        }
        let Some(row) = row else {
            return Err(RpcError::new(
                if exact {
                    ErrorCode::Unauthorized
                } else {
                    ErrorCode::InvalidParams
                },
                format!("no free handle for {}", scope.handle),
            ));
        };
        let id = text(&row, "id").ok_or_else(RpcError::internal)?;
        let admitted = proof.as_ref().is_some_and(|p| p.admits(&row));
        let fields = effective.as_ref().filter(|_| admitted).unwrap_or(original);
        if admitted && surfaced.is_none() && session.is_some() {
            session = fields.session.clone();
        }
        let by_origin = resumed
            && fields.harness_origin.is_some()
            && text(&row, "harness_session") == fields.harness_origin.as_deref()
            && fields.harness_session.is_some()
            && fields.harness_session != fields.harness_origin;
        if harness == "claude-code"
            && (ticketed.is_some() || (by_origin && self.named_or_granted(&row).await?))
        {
            let hook_id = moved_hooks
                .as_ref()
                .and_then(|r| text(r, "id"))
                .map(str::to_owned);
            let hook_session = moved_hooks
                .as_ref()
                .and_then(|r| text(r, "harness_session"))
                .map(str::to_owned);
            let transcript = moved_hooks
                .as_ref()
                .and_then(|r| text(r, "harness_transcript"))
                .map(str::to_owned);
            let reported = fields
                .harness_session
                .clone()
                .or_else(|| hook_session.clone());
            if let Some(reported) = reported
                && !reported.is_empty()
                && text(&row, "harness_session") != Some(reported.as_str())
            {
                let moved_transcript = if hook_session.as_deref() == Some(reported.as_str()) {
                    transcript.clone()
                } else {
                    None
                };
                self.store
                    .all(
                        "UPDATE endpoints SET harness_session = ?, harness_transcript = ? WHERE id = ?",
                        &[opt(Some(reported.as_str())), opt(moved_transcript.as_deref()), opt(Some(id))],
                    )
                    .await?;
            }
            if hook_id.is_some() && transcript.is_some() {
                self.store
                    .all(
                        "UPDATE endpoints SET harness_transcript = NULL WHERE id = ?",
                        &[opt(hook_id.as_deref())],
                    )
                    .await?;
            }
        }
        let mut moved = Vec::new();
        let receipt_from = moved_hooks.as_ref();
        if let Some(hooks) = receipt_from {
            moved = self
                .store
                .all(
                    "SELECT seq FROM deliveries WHERE endpoint = ? AND acked_at IS NULL",
                    &[opt(text(hooks, "id"))],
                )
                .await?
                .iter()
                .filter_map(|r| integer(r, "seq"))
                .collect();
            self.store
                .all(
                    "UPDATE deliveries SET endpoint = ? WHERE endpoint = ? AND acked_at IS NULL",
                    &[opt(Some(id)), opt(text(hooks, "id"))],
                )
                .await?;
            self.store
                .all(
                    &format!("UPDATE endpoints SET {RESET_REPORTS}, session = NULL,session_key = NULL,hook_seen = NULL,harness_session = NULL,harness_transcript = NULL,harness_origin = NULL,process = NULL,process_key = NULL WHERE id = ?"),
                    &[opt(text(hooks, "id"))],
                )
                .await?;
            if let Some(hook) = text(hooks, "id") {
                self.bridge_source_changed(hook);
            }
            self.store
                .all(
                    "UPDATE endpoints SET stop_blocks = ? WHERE id = ?",
                    &[
                        SqlValue::Int(integer(hooks, "stop_blocks").unwrap_or(0)),
                        opt(Some(id)),
                    ],
                )
                .await?;
        }
        let foreign_hook = transient
            && joined
            && text(&row, "process").is_some()
            && !self.hook_owns(&row, fields.process.as_deref());
        let by_session = joined && !foreign_hook && text(&row, "token_hash").is_none();
        let fresh = if created || joined || resumed {
            None
        } else if revivable(&row) {
            Some("grant")
        } else {
            self.incarnates(&row, scope, fields.process.as_deref())
                .await?
        };
        if fresh.is_some() || foreign_hook {
            proof = None;
        } else if !created {
            proof = proof.and_then(|attempt| attempt.with_claimed_row(&row));
            if let Some(attempt) = proof.as_mut()
                && !attempt.direct
                && let Some(tool) = attempt.tool_for(id)
            {
                let tool_fields = Fields {
                    process: text(tool, "process").map(str::to_owned),
                    ..fields.clone()
                };
                superseded |= self.supersedes(tool, harness, &tool_fields, scope, false)?;
                attempt.direct = true;
            }
        }
        let resume = if transient || live {
            None
        } else {
            Some(token("kre"))
        };
        let keep = (transient && (joined || own)) || live;
        let align = admitted
            && !transient
            && !keep
            && surfaced.is_none()
            && !direct
            && proof.as_ref().is_some_and(|p| !p.skew())
            && session == fields.process
            && fields.process != original.process;
        let written = if align { original } else { fields };
        if align && session.is_some() {
            session = original.session.clone();
        }
        if !foreign_hook {
            let previous = text(&row, "session").or_else(|| text(&row, "session_key"));
            let process = text(&row, "process")
                .filter(|_| keep)
                .or(written.process.as_deref());
            let rebound = text(&row, "process") != process || previous != session.as_deref();
            let changed = !created && (fresh.is_some() || (!align && rebound));
            self.bind_reports(
                &row,
                process,
                session.as_deref(),
                fields.harness_session.as_deref().filter(|_| !transient),
                changed,
                receipt_from,
            )
            .await?;
        }
        let kept_harness = if generic(Some(harness)) && !generic(text(&row, "harness")) {
            text(&row, "harness").unwrap_or(harness)
        } else {
            harness
        };
        let field = |column: &str| {
            if transient || ticketed.is_some() {
                format!("COALESCE(?,{column})")
            } else {
                "?".into()
            }
        };
        let labels = fields.labels.to_string();
        let keep_labels = ticketed.is_some() || (transient && labels == "{}");
        let subject_changed = text(&row, "harness") != Some(kept_harness)
            || (!keep_labels && text(&row, "labels") != Some(labels.as_str()));
        let hook_id = proof
            .as_ref()
            .and_then(|attempt| attempt.hook_for_transfer(id, session.as_deref()?));
        let live_session = if let Some(hook) = hook_id
            && text(&self.must_endpoint(hook).await?, "session") == session.as_deref()
        {
            None
        } else {
            session.as_deref()
        };
        let replace =
            fresh.is_some() && self.obj.external.is_none() && self.obj.engine.reviews_enabled();
        let accepted_process = text(&row, "process")
            .filter(|_| keep)
            .or(written.process.as_deref());
        let owning_hook = transient
            && !foreign_hook
            && accepted_process.is_none_or(|p| {
                fields
                    .process
                    .as_deref()
                    .is_some_and(|s| same_harness(p, s))
            });
        let restore = if replace { ",handle = ?" } else { "" };
        let query = format!(
            "UPDATE endpoints SET harness = ?,model = {},cwd = {},parent = {},labels = {},session = ?,harness_origin = {},process = {},process_key = ?,token_hash = {},connections = connections + ?,last_seen = ?,hook_seen = CASE WHEN ? IS NOT NULL AND (hook_ended IS NULL OR hook_ended < ?) THEN ? ELSE hook_seen END,
             hook_turn = CASE WHEN ? THEN ? WHEN ? OR hook_seen IS NULL OR (? IS NOT NULL AND session IS NOT ?) OR hook_turn <= reset_at THEN NULL ELSE hook_turn END,
             hook_owned = CASE WHEN ? THEN ? WHEN process IS NOT ? THEN NULL ELSE hook_owned END,
             surface = CASE WHEN ? = 1 THEN ? ELSE surface END{restore} WHERE id = ?",
            field("model"),
            field("cwd"),
            field("parent"),
            field("labels"),
            field("harness_origin"),
            if keep { "COALESCE(process, ?)" } else { "?" },
            if keep { "token_hash" } else { "?" }
        );
        let mut args = vec![
            opt(Some(kept_harness)),
            opt(fields.model.as_deref()),
            opt(fields.cwd.as_deref()),
            opt(fields.parent.as_deref()),
            if keep_labels {
                SqlValue::Null
            } else {
                opt(Some(&labels))
            },
            opt(live_session),
            opt(fields.harness_origin.as_deref()),
            opt(written.process.as_deref()),
            if text(&row, "process").is_some()
                && (keep || admitted || text(&row, "process") == written.process.as_deref())
            {
                opt(text(&row, "process_key"))
            } else {
                SqlValue::Null
            },
        ];
        if !keep {
            args.push(opt(resume.as_ref().map(|s| hash(s)).as_deref()));
        }
        args.extend([
            SqlValue::Int(if transient { 0 } else { 1 }),
            SqlValue::Int(now_ms()),
            if transient {
                SqlValue::Int(now_ms())
            } else {
                SqlValue::Null
            },
            SqlValue::Int(now_ms() - 30_000),
            SqlValue::Int(now_ms()),
            SqlValue::Int(i64::from(scope.subagent.is_some())),
            if scope.subagent.as_ref().is_some_and(|sub| sub.stop) {
                SqlValue::Null
            } else {
                SqlValue::Int(now_ms())
            },
            SqlValue::Int(i64::from(fresh.is_some())),
            opt(session.as_deref()),
            opt(session.as_deref()),
            SqlValue::Int(i64::from(owning_hook)),
            SqlValue::Int(now_ms()),
            opt(accepted_process),
            SqlValue::Int(i64::from(
                !transient && !scope.exact && scope.subagent.is_none(),
            )),
            match &fields.instance {
                Some(_) => opt(fields.harness_session.as_deref()),
                None => SqlValue::Null,
            },
        ]);
        if fresh.is_some() {
            Box::pin(self.obj_before_binding(id)).await?;
        }
        // The same id must be ineligible between holders, even under the same controller.
        if replace {
            self.store
                .all(
                    "UPDATE endpoints SET handle = ? WHERE id = ?",
                    &[
                        opt(Some(&format!("{}{id}", crate::world::GONE))),
                        opt(Some(id)),
                    ],
                )
                .await?;
            Box::pin(self.obj_changed(&[], Impact::All)).await?;
            args.push(opt(text(&row, "handle")));
        }
        args.push(opt(Some(id)));
        self.store.all(&query, &args).await?;
        if created || fresh.is_some() {
            let incoming = [id.to_owned()];
            Box::pin(self.obj_changed(&incoming, Impact::Ids(&incoming))).await?;
        } else if subject_changed {
            Box::pin(self.obj_changed(&[], Impact::All)).await?;
        }
        if !transient && fields.cwd.is_some() {
            self.store
                .all(
                    "UPDATE grants SET spent_cwd = ? WHERE used_by = ?",
                    &[opt(fields.cwd.as_deref()), opt(Some(id))],
                )
                .await?;
        }
        if !(transient && joined) {
            let mut detail = json!({"handle":text(&row,"handle"),"harness":harness,"joined":joined,"resumed":resumed,"transient":transient});
            if superseded {
                detail["superseded"] = json!(true);
            }
            if let Some(sub) = &scope.subagent {
                detail["subagent"] = json!(sub.kind.as_deref().unwrap_or("agent"));
                detail["parent"] = json!(self.address_of(&sub.root).await?);
            }
            self.audit("claim", Some(id), None, detail).await?;
        }
        if let Some((parent, _)) = &rehome {
            self.audit(
                "claim_rehome",
                Some(id),
                None,
                json!({"target": address(&row), "parent": address(parent)}),
            )
            .await?;
        }
        if let Some(kind) = fresh {
            self.reset(&row, scope, kind, &moved).await?;
        }
        if let Some(key) = session.as_deref().filter(|v| !v.is_empty())
            && !foreign_hook
            && Core::is_local_row(&row)
            && text(&row, "kind") == Some("agent")
        {
            self.store
                .all(
                    &format!("UPDATE endpoints SET {RESET_REPORTS}, session = NULL WHERE session = ? AND harness = ? AND remote IS NULL AND id != ? AND id IS NOT ?"),
                    &[opt(Some(key)), opt(Some(kept_harness)), opt(Some(id)), opt(hook_id)],
                )
                .await?;
            if scope.subagent.is_none() && !key.starts_with("sub:") {
                self.clear_other_session_keys(key, Some(kept_harness), id, hook_id)
                    .await?;
                self.store
                    .all(
                        "UPDATE endpoints SET session_key = ? WHERE id = ?",
                        &[opt(Some(key)), opt(Some(id))],
                    )
                    .await?;
            }
        }
        if created || fresh == Some("grant") {
            self.place(&self.must_endpoint(id).await?, scope, fields)
                .await?;
        } else if let Some((_, true)) = &rehome {
            let placed = self.must_endpoint(id).await?;
            let scope = Scope {
                rules: crate::grants::json_column(&placed, "rules", scope.rules.clone()),
                ..scope.clone()
            };
            self.place(&placed, &scope, fields).await?;
        } else if scope.grant.is_some() {
            self.redeem(&self.must_endpoint(id).await?, scope, original, by_session)
                .await?;
        }
        if let Some((parent, false)) = &rehome {
            let me = self.must_endpoint(id).await?;
            let linked = if self.may_link_under(&me, parent).await? {
                self.link_endpoint(&me, parent, "session").await
            } else {
                Err(unreachable(&address(parent)))
            };
            if let Err(error) = linked {
                if crate::objectives::code_of(&error) == ErrorCode::Unavailable {
                    return Err(error);
                }
                return Err(refuse(&row));
            }
        }
        if scope.grant.is_some() {
            self.take_pending(id).await?;
        }
        if !transient {
            self.wake_done(id, "claim").await?;
        }
        let mut result = self.must_endpoint(id).await?;
        let mut rehomed = false;
        if transient
            && !exact
            && let Some(session) = &fields.harness_session
            && text(&result, "harness_session") != Some(session)
            && integer(&result, "named").is_none()
            && fields
                .process
                .as_deref()
                .zip(text(&result, "process"))
                .is_some_and(|(a, b)| same_harness(a, b))
        {
            for reported in [&fields.harness_session, &fields.harness_origin]
                .into_iter()
                .flatten()
            {
                if let Some(held) = self
                    .resumable(harness, reported, scope, fields, Some(&result), None)
                    .await?
                {
                    if text(&result, "parent_ep").is_none()
                        || self.default_of("rename") == Some("self")
                    {
                        self.store.all("UPDATE endpoints SET harness_session = ?,harness_transcript = ? WHERE id = ?",&[opt(Some(session)),if text(&held,"harness_session")==Some(session){opt(text(&held,"harness_transcript"))}else{SqlValue::Null},opt(Some(id))]).await?;
                        retired_addresses.push(self.retake_in_tx(&result, &held, false).await?);
                        result = self.must_endpoint(id).await?;
                        rehomed = true;
                    }
                    break;
                }
            }
        }
        let retired = if !rehomed && !exact && fields.harness_handoff {
            self.hand_off(&result, harness, fields, created).await?
        } else {
            None
        };
        if retired.is_some() {
            result = self.must_endpoint(id).await?;
        }
        if fresh.is_some()
            || (!created
                && ["harness", "cwd", "harness_session", "harness_transcript"]
                    .iter()
                    .any(|key| text(&row, key) != text(&result, key)))
        {
            self.bridge_source_changed(id);
        }
        Ok(Claimed {
            row: result,
            proof,
            admitted,
            align_from: text(&row, "process").filter(|_| align).map(str::to_owned),
            resume,
            membership: rehomed || retired.is_some(),
            retired,
            retired_addresses,
            created,
            subagent: scope.subagent.is_some(),
            superseded,
        })
    }
    /// the live endpoint a tool surface of the claim's harness instance holds with the claim's harness session, for a tool surface's claim:
    /// its session's own endpoint even where the session key names another session's, as in a process that hosts several
    async fn surfaced_row(
        &self,
        harness: &str,
        fields: &Fields,
        scope: &Scope,
    ) -> Result<Option<Row>, RpcError> {
        let (Some(session), Some(process)) =
            (fields.harness_session.as_deref(), fields.process.as_deref())
        else {
            return Ok(None);
        };
        if fields.instance.is_none()
            || scope.exact
            || scope.subagent.is_some()
            || !process_key(process, true)
        {
            return Ok(None);
        }
        for id in self.state.holders(process, session) {
            if let Some(row) = self.by_id(&id).await?
                && text(&row, "kind") == Some("agent")
                && integer(&row, "connections").unwrap_or(0) > 0
                && text(&row, "process") == Some(process)
                && text(&row, "harness") == Some(harness)
            {
                return Ok(Some(row));
            }
        }
        Ok(None)
    }
    /// whether `row` is another harness session's of the claim's harness instance: the tool surfaces of that instance holding it recorded
    /// only other sessions, or, with none recorded, it stored another one that its hooks did not report as the claim's since
    fn other_surface(&self, row: &Row, fields: &Fields) -> bool {
        let (Some(session), Some(process)) =
            (fields.harness_session.as_deref(), fields.process.as_deref())
        else {
            return false;
        };
        let surfaces: Vec<_> = self
            .state
            .surfaces(text(row, "id").unwrap_or(""), 0)
            .into_iter()
            .filter(|s| s.process.as_deref() == Some(process) && s.harness_session.is_some())
            .collect();
        if !surfaces.is_empty() {
            return !surfaces
                .iter()
                .any(|s| s.harness_session.as_deref() == Some(session));
        }
        text(row, "surface").is_some_and(|stored| stored != session)
            && text(row, "harness_session") != Some(session)
    }
    /// whether a connecting claim takes the live `row` its session holds from the older tool surfaces of its harness session (rule 1): a tool
    /// surface's claim with an instance, a harness session and a full harness-instance key, neither exact, a subagent's nor ticketed, of the
    /// row's harness and its very harness instance, where the row's hooks reported that harness session or a surface holding it claimed with
    /// it. A claim with no instance that such a surface holds the row for is refused `superseded`: it is an older surface of that session
    fn supersedes(
        &self,
        row: &Row,
        harness: &str,
        fields: &Fields,
        scope: &Scope,
        ticketed: bool,
    ) -> Result<bool, RpcError> {
        let (Some(session), Some(process)) =
            (fields.harness_session.as_deref(), fields.process.as_deref())
        else {
            return Ok(false);
        };
        if scope.exact || scope.subagent.is_some() || ticketed || !process_key(process, true) {
            return Ok(false);
        }
        if text(row, "kind") != Some("agent")
            || text(row, "process") != Some(process)
            || text(row, "harness") != Some(harness)
        {
            return Ok(false);
        }
        let surfaces: Vec<_> = self
            .state
            .surfaces(text(row, "id").unwrap_or(""), 0)
            .into_iter()
            .filter(|s| s.process.as_deref() == Some(process) && s.harness_session.is_some())
            .collect();
        let claimed = surfaces
            .iter()
            .any(|s| s.harness_session.as_deref() == Some(session));
        if fields.instance.is_none() {
            if claimed || text(row, "surface") == Some(session) {
                return Err(RpcError::new(
                    ErrorCode::Superseded,
                    format!(
                        "a newer tool surface of this session holds {}",
                        address(row)
                    ),
                ));
            }
            return Ok(false);
        }
        if integer(row, "connections").unwrap_or(0) == 0 {
            return Ok(false);
        }
        if !surfaces.is_empty() {
            return Ok(claimed);
        }
        Ok(text(row, "surface").or_else(|| text(row, "harness_session")) == Some(session))
    }
    async fn hand_off(
        &mut self,
        row: &Row,
        harness: &str,
        fields: &Fields,
        created: bool,
    ) -> Result<Option<String>, RpcError> {
        let (Some(origin), Some(session)) = (&fields.harness_origin, &fields.harness_session)
        else {
            return Ok(None);
        };
        if session == origin
            || text(row, "kind") != Some("agent")
            || integer(row, "named").is_some()
            || text(row, "harness_origin") != Some(origin)
            || text(row, "session").is_some_and(|s| s.starts_with("sub:"))
        {
            return Ok(None);
        }
        let id = text(row, "id").ok_or_else(RpcError::internal)?;
        let since = integer(row, "created_at").unwrap_or(0);
        let held = self.store.all("SELECT * FROM endpoints WHERE kind = 'agent' AND harness_session = ? AND id != ? AND created_at < ? AND (session IS NULL OR substr(session,1,4) != 'sub:') AND substr(handle,1,5) != 'gone:' AND substr(handle,1,6) != '_gone_' ORDER BY named IS NULL, COALESCE(last_seen,created_at) DESC", &[opt(Some(origin)),opt(Some(id)),SqlValue::Int(since)]).await?
            .into_iter().find(|held| !revivable(held) && (harness_fits(text(held,"harness"),harness) || same_provider(text(held,"harness"),harness)));
        let Some(held) = held else {
            return Ok(None);
        };
        if busy_since(
            &held,
            since,
            created,
            now_ms(),
            self.limits.get("restartGraceS").unwrap_or(60) as i64 * 1000,
        ) {
            return Ok(None);
        }
        if let Some(under) = &fields.under
            && let Ok(parent) = self.lookup(under).await
            && (text(&parent, "id") == text(&held, "id")
                || self
                    .ancestors(&parent)
                    .await?
                    .iter()
                    .any(|id| Some(id.as_str()) == text(&held, "id")))
        {
            self.audit(
                "handoff_refused",
                Some(id),
                None,
                json!({"from":text(row,"handle"),"to":text(&held,"handle"),"code":"scope_refused"}),
            )
            .await?;
            return Ok(None);
        }
        let tx = self.obj_directory();
        let result = tx
            .run(async {
                self.store
                    .all(
                        "UPDATE endpoints SET harness_session = ?,
                         harness_transcript = CASE WHEN harness_session = ? THEN harness_transcript END
                         WHERE id = ?",
                        &[opt(Some(session)), opt(Some(session)), opt(Some(id))],
                    )
                    .await?;
                self.retake_in_tx(&self.must_endpoint(id).await?, &held, false)
                    .await
            })
            .await;
        let retired = match result {
            Ok(retired) => retired,
            Err(error) => {
                if crate::objectives::code_of(&error) == ErrorCode::Unavailable {
                    return Err(error);
                }
                let Some(data) = error.data else {
                    return Err(error);
                };
                self.audit(
                    "handoff_refused",
                    Some(id),
                    None,
                    json!({"from":text(row,"handle"),"to":text(&held,"handle"),"code":data.code}),
                )
                .await?;
                return Ok(None);
            }
        };
        self.audit(
            "handoff",
            Some(id),
            None,
            json!({"from":text(row,"handle"),"to":text(&held,"handle"),"retired":retired}),
        )
        .await?;
        Ok(Some(retired))
    }
    async fn subagent_root(
        &mut self,
        scope: &Scope,
        harness: &str,
        fields: &Fields,
        transient: bool,
    ) -> Result<Row, RpcError> {
        let held = match &fields.session {
            Some(session) => self.store.all("SELECT * FROM endpoints WHERE kind = 'agent' AND harness = ? AND session = ? AND substr(handle,1,5) != 'gone:'",&[opt(Some(harness)),opt(Some(session))]).await?.into_iter().next(),
            None => None,
        };
        let root = match held {
            Some(row) => Some(row),
            None => self
                .lineage_rows(&scope.lineage, &[])
                .await?
                .into_iter()
                .next()
                .map(Arc::unwrap_or_clone),
        };
        if let Some(root) = &root
            && transient
            && text(root, "harness") == Some(harness)
            && fields
                .process
                .as_deref()
                .zip(text(root, "process"))
                .is_some_and(|(a, b)| same_harness(b, a))
        {
            return Ok(root.clone());
        }
        self.state.deferred = Some((
            root.as_ref().and_then(|r| text(r, "id")).map(str::to_owned),
            json!({"target":scope.handle,"reason":"subagent claim from another process"}),
        ));
        Err(RpcError::new(
            ErrorCode::Unauthorized,
            "a subagent claim comes only from a hook of the harness process that holds its lineage endpoint",
        ))
    }
    async fn claim_subagent(
        &mut self,
        harness: &str,
        mut fields: Fields,
        mut scope: Scope,
        transient: bool,
        (id, kind, stop): (String, Option<String>, bool),
    ) -> Result<Claimed, RpcError> {
        let root = self
            .subagent_root(&scope, harness, &fields, transient)
            .await?;
        let root_id = text(&root, "id").ok_or_else(RpcError::internal)?.to_owned();
        scope.handle = subagent_handle(text(&root, "handle").unwrap_or(""), &id, kind.as_deref());
        scope.grant = None;
        let session = format!("sub:{id}:{}", fields.session.as_deref().unwrap_or(&root_id));
        fields.session = Some(session.chars().take(128).collect());
        fields.under = None;
        fields.harness_handoff = false;
        let had = self.store.all("SELECT id FROM endpoints WHERE kind = 'agent' AND harness = ? AND (session = ? OR (handle = ? AND parent_ep = ?)) LIMIT 1",&[opt(Some(harness)),opt(fields.session.as_deref()),opt(Some(&scope.handle)),opt(Some(&root_id))]).await?;
        if stop && had.is_empty() {
            return Err(RpcError::new(
                ErrorCode::NotFound,
                "that subagent has no endpoint: it never ran a tool",
            ));
        }
        scope.subagent = Some(Subagent {
            kind,
            root: root_id.clone(),
            stop,
        });
        let claimed = self
            .claim_row(harness, &fields, &scope, true, &mut None)
            .await?;
        let endpoint = text(&claimed.row, "id")
            .ok_or_else(RpcError::internal)?
            .to_owned();
        let titled = self.take_subagent_title(&root_id, &id, &endpoint).await?;
        let resumed = !stop
            && !self.store.all("UPDATE endpoints SET status_state = 'working' WHERE id = ? AND status_state = 'done' RETURNING id",&[opt(Some(&endpoint))]).await?.is_empty();
        if !titled && !resumed {
            return Ok(claimed);
        }
        Ok(Claimed {
            row: self.must_endpoint(&endpoint).await?,
            ..claimed
        })
    }
    async fn take_subagent_title(
        &mut self,
        root: &str,
        id: &str,
        endpoint: &str,
    ) -> Result<bool, RpcError> {
        let key = format!("{root} {id}");
        let Some(at) = self
            .state
            .subagent_titles
            .iter()
            .position(|(k, _)| *k == key)
        else {
            return Ok(false);
        };
        let (_, title) = self
            .state
            .subagent_titles
            .remove(at)
            .ok_or_else(RpcError::internal)?;
        self.fill_title(endpoint, &title).await
    }
    pub async fn fill_title(&self, endpoint: &str, title: &str) -> Result<bool, RpcError> {
        Ok(!self.store.all("UPDATE endpoints SET title = ?,title_auto = ?,title_turn = NULL WHERE id = ? AND (title IS NULL OR title = title_auto) AND title IS NOT ? RETURNING id",&[opt(Some(title)),opt(Some(title)),opt(Some(endpoint)),opt(Some(title))]).await?.is_empty())
    }
    /// a title for the caller's in-process subagent `id`; the subagent's endpoint id when it changed one, else kept until its first claim
    pub async fn subagent_title(
        &mut self,
        conn: ConnectionId,
        params: &Map<String, Value>,
    ) -> Result<Value, RpcError> {
        let id = params
            .get("id")
            .and_then(Value::as_str)
            .filter(|id| subagent_of(Some(&json!({"id": id}))).is_ok())
            .ok_or_else(|| RpcError::invalid_params("id is the subagent's id"))?;
        let title = params
            .get("title")
            .and_then(Value::as_str)
            .ok_or_else(|| RpcError::invalid_params("title must be a string"))?;
        let (_, hook) = self.hook_of(conn)?;
        let row = self.actor_row(conn).await?;
        let title = crate::session::hook_title(title);
        let Some(title) = title.filter(|_| text(&row, "kind") == Some("agent")) else {
            return Ok(json!({"changed": false}));
        };
        if !self.holds(&row, &hook).await? {
            return Ok(json!({"changed": false}));
        }
        let root = text(&row, "id").ok_or_else(RpcError::internal)?.to_owned();
        let prefix = format!("sub:{id}:");
        let sub = self.store.all("SELECT id FROM endpoints WHERE kind = 'agent' AND parent_ep = ? AND substr(session,1,?) = ? ORDER BY COALESCE(last_seen,created_at) DESC LIMIT 1",&[opt(Some(&root)),SqlValue::Int(prefix.len() as i64),opt(Some(&prefix))]).await?.into_iter().next();
        if let Some(sub) = sub {
            let changed = self
                .fill_title(text(&sub, "id").unwrap_or(""), &title)
                .await?;
            return Ok(json!({"changed": changed}));
        }
        let key = format!("{root} {id}");
        self.state.subagent_titles.retain(|(k, _)| *k != key);
        self.state.subagent_titles.push_back((key, title));
        while self.state.subagent_titles.len() > 256 {
            self.state.subagent_titles.pop_front();
        }
        Ok(json!({"changed": false}))
    }
    /// a `machine` label naming this host by its hostname, as clients default it, names it by its machine name on the hub
    fn machine_label(&self, mut labels: Value) -> Value {
        if let Some(machine) = &self.federation.machine
            && labels["machine"].as_str() == Some(scp_mcp::identity::short_hostname().as_str())
        {
            labels["machine"] = json!(machine);
        }
        labels
    }

    /// this host's own agent rows labelled with another machine (its name before a rename, or its hostname) take its machine name on the hub
    pub(crate) async fn relabel_machine(&mut self) -> Result<(), RpcError> {
        let Some(machine) = self.federation.machine.clone() else {
            return Ok(());
        };
        let tx = self.obj_directory();
        tx.run(async {
            let rows = self
                .store
                .all(
                    "SELECT id, labels FROM endpoints WHERE kind = 'agent' AND remote IS NULL AND labels LIKE '%\"machine\"%'",
                    &[],
                )
                .await?;
            let mut changed = false;
            for row in &rows {
                let mut labels = crate::grants::json_column(row, "labels", json!({}));
                if labels["machine"].as_str().is_none_or(|own| own == machine.as_str()) {
                    continue;
                }
                labels["machine"] = json!(machine);
                self.store
                    .all(
                        "UPDATE endpoints SET labels = ? WHERE id = ?",
                        &[opt(Some(&labels.to_string())), opt(text(row, "id"))],
                    )
                    .await?;
                changed = true;
            }
            if changed {
                Box::pin(self.obj_changed(&[], Impact::All)).await?;
            }
            Ok(())
        })
        .await?;
        Box::pin(self.obj_flush()).await;
        Ok(())
    }

    async fn claim_agent(
        &mut self,
        claim: &Map<String, Value>,
        transient: bool,
        self_keys: Option<&Value>,
        instance: Option<&str>,
        hint: &mut Option<Box<PlacementHint>>,
    ) -> Result<Claimed, RpcError> {
        let subagent = subagent_of(claim.get("subagent"))?;
        let harness =
            clean_text(claim.get("harness"), "harness", 32)?.unwrap_or_else(|| "cli".into());
        if !valid_harness(&harness) {
            return Err(RpcError::invalid_params("harness is not a valid name"));
        }
        let wanted =
            clean_text(claim.get("handle"), "handle", 63)?.unwrap_or_else(|| harness.clone());
        if !valid_handle(&wanted) {
            return Err(RpcError::invalid_params(
                "handle is not valid: lowercase letters, digits, . _ -",
            ));
        }
        let process = clean_text(claim.get("process"), "process", 128)?;
        let mut fields = Fields {
            model: clean_text(claim.get("model"), "model", 128)?,
            cwd: clean_text(claim.get("cwd"), "cwd", 1024)?,
            parent: clean_text(claim.get("parent"), "parent", 128)?,
            labels: self.machine_label(clean_labels(claim.get("labels"))?),
            session: clean_text(claim.get("session"), "session", 128)?,
            original_process: process.clone(),
            process,
            process_key: claim
                .get("process_key")
                .and_then(Value::as_str)
                .map(str::to_owned),
            harness_session: clean_text(claim.get("harness_session"), "harness_session", 128)?,
            harness_origin: clean_text(claim.get("harness_origin"), "harness_origin", 128)?,
            harness_handoff: claim.get("harness_handoff") == Some(&Value::Bool(true)),
            under: clean_text(claim.get("under"), "under", 128)?.filter(|v| !v.is_empty()),
            derived: claim.get("derived") == Some(&Value::Bool(true)),
            join_only: transient
                && subagent.is_none()
                && claim.get("join_only") == Some(&Value::Bool(true)),
            instance: instance.map(str::to_owned),
            connecting: !transient,
        };
        if fields
            .process
            .as_ref()
            .is_some_and(|v| !process_key(v, false))
        {
            return Err(RpcError::invalid_params(
                "process is a key pid:<pid>[:<start time>]",
            ));
        }
        if [&fields.harness_session, &fields.harness_origin]
            .into_iter()
            .flatten()
            .any(|v| !harness_session(v))
        {
            return Err(RpcError::invalid_params(
                "harness session is not a valid id",
            ));
        }
        for value in [
            Some(wanted.as_str()),
            fields.model.as_deref(),
            fields.cwd.as_deref(),
            fields.parent.as_deref(),
            fields.session.as_deref(),
            fields.harness_session.as_deref(),
            fields.harness_origin.as_deref(),
            Some(fields.labels.to_string().as_str()),
        ]
        .into_iter()
        .flatten()
        {
            if crate::scrub::find_secret(value).is_some() {
                return Err(RpcError::new(
                    ErrorCode::SecretRefused,
                    "the claim carries a credential",
                ));
            }
        }
        if claim
            .get("harness_handoff")
            .is_some_and(|v| !v.is_boolean())
        {
            return Err(RpcError::invalid_params("harness_handoff is true or false"));
        }
        if claim.get("join_only").is_some_and(|v| !v.is_boolean()) {
            return Err(RpcError::invalid_params("join_only is true or false"));
        }
        if claim.get("derived").is_some_and(|v| !v.is_boolean()) {
            return Err(RpcError::invalid_params("derived is true or false"));
        }
        let lineage = lineage_keys(claim.get("lineage"))?;
        let keys = lineage_keys(self_keys)?;
        let nearest = keys
            .last()
            .filter(|v| process_key(v, true) && lineage.starts_with(&keys))
            .cloned();
        let grant = match claim.get("grant") {
            Some(v) => Some(hash(
                v.as_str()
                    .filter(|v| valid_token(v, "krt_"))
                    .ok_or_else(|| RpcError::invalid_params("grant is a krt_ token"))?,
            )),
            None => None,
        };
        let symmetric = crate::world::Defaults::of(self.policy.as_ref()).symmetric;
        let mut rules = json!({});
        for (dir, list) in crate::rules::expand(&crate::rules::rule_params(claim)?, symmetric)? {
            if let Some(list) = list {
                rules[dir.as_str()] = json!(list);
            }
        }
        let exact = claim.get("exact") == Some(&Value::Bool(true)) && subagent.is_none();
        let ticket = match claim.get("ticket") {
            Some(v) => Some(
                v.as_str()
                    .filter(|v| valid_token(v, "kwt_"))
                    .ok_or_else(|| RpcError::invalid_params("ticket is a kwt_ wake ticket"))?,
            ),
            None => None,
        };
        let mut scope = Scope {
            handle: wanted,
            lineage,
            grant,
            nearest,
            rules,
            exact,
            subagent: None,
            ticket: ticket.filter(|_| subagent.is_none()).map(hash),
        };
        if let Some((id, kind, stop)) = subagent {
            return self
                .claim_subagent(&harness, fields, scope, transient, (id, kind, stop))
                .await;
        }
        if scope.grant.is_none()
            && !exact
            && let Some(bound) = self.bound_grant(&scope, fields.process.as_deref()).await?
        {
            scope.grant = text(&bound, "token_hash").map(str::to_owned);
            if let Some(name) = text(&bound, "name") {
                scope.handle = name.into();
                fields.derived = false;
            }
        }
        let alias = if exact {
            self.exact_alias(&scope.handle).await?
        } else {
            None
        };
        if let Some(target) = &alias {
            scope.handle = text(target, "handle")
                .ok_or_else(RpcError::internal)?
                .into();
        }
        let claimed = self
            .claim_row(&harness, &fields, &scope, transient, hint)
            .await?;
        let row = &claimed.row;
        if alias
            .as_ref()
            .is_some_and(|target| text(target, "id") != text(row, "id"))
        {
            return Err(RpcError::new(ErrorCode::Unauthorized, "handle is reserved"));
        }
        if let Some(under) = &fields.under {
            if let Some(pending) = self.claim_under(row, under).await? {
                let tried = if self.federation.bridge.is_some() {
                    " and is tried again as the hub's endpoints arrive"
                } else {
                    ""
                };
                eprintln!(
                    "relay broker: {} is not linked under {} ({}: {}); it stays a root{tried}",
                    address(row),
                    pending.under,
                    pending.code,
                    pending.message
                );
            }
        } else if !transient && !exact {
            self.store
                .all(
                    "UPDATE endpoints SET link_under = NULL WHERE id = ? AND link_under IS NOT NULL",
                    &[opt(text(row, "id"))],
                )
                .await?;
        }
        Ok(Claimed {
            row: self.must_endpoint(text(row, "id").unwrap_or("")).await?,
            ..claimed
        })
    }
}
fn subagent_of(value: Option<&Value>) -> Result<Option<(String, Option<String>, bool)>, RpcError> {
    let Some(value) = value.filter(|v| !v.is_null()) else {
        return Ok(None);
    };
    let id = value
        .get("id")
        .and_then(Value::as_str)
        .filter(|id| {
            (1..=64).contains(&id.len())
                && id
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
                && id.bytes().any(|b| b.is_ascii_alphanumeric())
        })
        .ok_or_else(|| {
            RpcError::invalid_params("subagent is {id, type}: id letters, digits, _ and -")
        })?;
    let kind = match value.get("type") {
        None => None,
        Some(Value::String(kind)) if kind.encode_utf16().count() <= 64 => {
            Some(kind.clone()).filter(|v| !v.is_empty())
        }
        Some(_) => {
            return Err(RpcError::invalid_params(
                "subagent type is a name of at most 64 characters",
            ));
        }
    };
    let stop = match value.get("stop") {
        None => false,
        Some(Value::Bool(stop)) => *stop,
        Some(_) => return Err(RpcError::invalid_params("subagent stop is true or false")),
    };
    Ok(Some((id.into(), kind, stop)))
}

fn subagent_kind(kind: Option<&str>) -> String {
    let kind = kind.unwrap_or("");
    if kind.eq_ignore_ascii_case("general-purpose") {
        return "gp".into();
    }
    let mut word = String::new();
    let mut prev: Option<char> = None;
    for c in kind.chars() {
        if !c.is_ascii_alphanumeric() {
            if !word.is_empty() {
                break;
            }
        } else if c.is_ascii_uppercase()
            && prev.is_some_and(|p| p.is_ascii_lowercase() || p.is_ascii_digit())
            && !word.is_empty()
        {
            break;
        } else {
            word.push(c);
        }
        prev = Some(c);
    }
    if word.is_empty() {
        "agent".into()
    } else {
        word.to_ascii_lowercase().chars().take(16).collect()
    }
}

/// `<root handle>-<short type>-<first 4 alphanumerics of id>`, the root's part clipped to leave room for a `-<n>` suffix
pub fn subagent_handle(root: &str, id: &str, kind: Option<&str>) -> String {
    let short: String = id
        .to_ascii_lowercase()
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .take(4)
        .collect();
    let tail = format!("-{}-{short}", subagent_kind(kind));
    let head: String = root
        .chars()
        .take(58usize.saturating_sub(tail.len()))
        .collect();
    format!("{}{tail}", head.trim_end_matches(['-', '.']))
}

/// whether a released `held` is kept from a claim of harness session `session` by the one its last tool surface stored: for a claim with
/// neither a name nor a grant (`derived`), another one its hooks did not report as the claim's since; for an older surface's claim (`older`)
/// from its harness instance, the claim's own
fn stored_elsewhere(
    held: &Row,
    session: Option<&str>,
    fields: &Fields,
    older: bool,
    derived: bool,
) -> bool {
    let (Some(session), Some(stored)) = (session, text(held, "surface")) else {
        return false;
    };
    if stored != session {
        return derived && text(held, "harness_session") != Some(session);
    }
    older && fields.process.is_some() && text(held, "process") == fields.process.as_deref()
}
/// whether the claim is a connecting one with no instance, as an older tool surface makes it
fn older_surface(fields: &Fields, scope: &Scope) -> bool {
    fields.connecting
        && fields.instance.is_none()
        && !scope.exact
        && scope.subagent.is_none()
        && scope.ticket.is_none()
}
fn placement_refusal(handle: &str, place: ShellPlace) -> String {
    let reason =
        format!("{handle} is placed in another tree or under another parent than this shell");
    let shell = format!("{reason}, which runs under");
    match place {
        ShellPlace::Unknown => reason,
        ShellPlace::None => format!("{shell} no agent"),
        ShellPlace::Itself => format!("{shell} {handle} itself"),
        ShellPlace::Inside(parent) => {
            format!("{shell} {parent} inside {handle}'s tree: give this job its own name")
        }
        ShellPlace::Under(parent) => format!("{shell} {parent}"),
    }
}

/// Why an exact claim of `handle`, which `held` holds, is refused.
fn exact_refusal(held: &Row, handle: &str, harness: &str, on_placement: impl FnOnce()) -> RpcError {
    let seen = integer(held, "connections").unwrap_or(0) > 0
        || integer(held, "hook_seen").is_some_and(|seen| seen >= now_ms() - 1_800_000);
    let message = if (text(held, "session").is_some() || text(held, "process").is_some()) && seen {
        format!(
            "local/{handle} is held by a live session; a detached job can't act as it. Give the job its own name, e.g. SCP_UNDER={handle} {} send --as {handle}-wake ...",
            scp_core::protocol::CLI_NAME
        )
    } else if !harness_fits(text(held, "harness"), harness) {
        let held = text(held, "harness").unwrap_or_default();
        format!("{handle} is a {held} endpoint: pass --harness {held}")
    } else {
        on_placement();
        placement_refusal(handle, ShellPlace::Unknown)
    };
    RpcError::new(ErrorCode::Unauthorized, message)
}
pub fn unreachable(value: &str) -> RpcError {
    RpcError::new(
        ErrorCode::NotFound,
        format!(
            "no endpoint {} that you can reach ({} peers lists who you may message)",
            value.trim(),
            scp_core::protocol::CLI_NAME
        ),
    )
}

fn suffixed(handle: &str, n: usize) -> String {
    if n == 1 {
        handle.into()
    } else {
        format!("{}-{n}", handle.chars().take(58).collect::<String>())
    }
}

pub async fn hello_claim(
    core: &mut Core,
    conn: ConnectionId,
    params: &Map<String, Value>,
) -> Result<Value, RpcError> {
    validate_process_hint(params)?;
    if let Some(claim) = params.get("claim").and_then(Value::as_object) {
        validate_process_hint(claim)?;
    }
    let transient = params.get("transient") == Some(&Value::Bool(true));
    if transient
        && (params.get("human") == Some(&Value::Bool(true))
            || params.get("observe") == Some(&Value::Bool(true))
            || params.contains_key("resume"))
    {
        return Err(RpcError::invalid_params(
            "transient does not go with human, observe or resume",
        ));
    }
    let session = params.get("harness_session").and_then(Value::as_str);
    if !transient && params.get("observe") == Some(&Value::Bool(true)) {
        if let Some(ticket) = params.get("ticket") {
            let holder = core.wake_ticket_holder(ticket).await?.ok_or_else(|| {
                RpcError::new(
                    ErrorCode::Unauthorized,
                    "the wake ticket is unknown or spent",
                )
            })?;
            bind_lineage(core, conn, &holder, params, true)?;
            if let Some(c) = core.state.connections.get_mut(&conn) {
                c.ticket = ticket.as_str().map(str::to_owned);
            }
            return Ok(
                core.hello_result(core.view(&core.must_endpoint(&holder).await?).await?, None)
            );
        }
        let own = core
            .place_lineage(params.get("self"), None, session)
            .await?;
        if let Some(grant) = params.get("grant")
            && !core.grant_binds(grant, own.as_deref()).await?
        {
            return Err(RpcError::new(
                ErrorCode::Unauthorized,
                "grant does not bind this endpoint",
            ));
        }
        if let Some(id) = own {
            bind_lineage(core, conn, &id, params, true)?;
            let mut result =
                core.hello_result(core.view(&core.must_endpoint(&id).await?).await?, None);
            if params.contains_key("grant") {
                result["grant_bound"] = json!(true);
            }
            return Ok(result);
        }
        let lineage = core
            .place_lineage(params.get("lineage"), None, session)
            .await?;
        core.state.bind(conn, None, Mode::Observer);
        if let Some(c) = core.state.connections.get_mut(&conn) {
            c.lineage = lineage;
            c.self_keys = lineage_keys(params.get("self"))?;
            c.lineage_keys = lineage_keys(params.get("lineage"))?;
            c.harness_session = session.map(str::to_owned);
        }
        return Ok(core.hello_result(Value::Null, None));
    }
    let instance = if transient {
        None
    } else {
        params.get("instance")
    };
    if let Some(value) = instance {
        let valid = value.as_str().filter(|v| harness_session(v));
        let Some(value) = valid else {
            return Err(RpcError::invalid_params(
                "instance is an id of letters, digits, . _ : -",
            ));
        };
        if core.state.superseded.iter().any(|v| v == value) {
            return Err(RpcError::new(
                ErrorCode::Superseded,
                "a newer tool surface of this session took over its endpoint",
            ));
        }
    }
    if !transient && !params.contains_key("resume") {
        if params.get("human") == Some(&Value::Bool(true)) {
            if let Some(id) = core
                .place_lineage(params.get("lineage"), None, session)
                .await?
            {
                bind_lineage(core, conn, &id, params, false)?;
                if let Some(c) = core.state.connections.get_mut(&conn) {
                    c.terminal = params.get("tty") == Some(&Value::Bool(true));
                }
                return Ok(
                    core.hello_result(core.view(&core.must_endpoint(&id).await?).await?, None)
                );
            }
        } else if let Some(claim) = params.get("claim").and_then(Value::as_object)
            && !claim.contains_key("process")
            && let Some(handle) = claim.get("handle").and_then(Value::as_str)
        {
            let alias = if claim.get("exact") == Some(&Value::Bool(true))
                && claim.get("subagent").is_none_or(Value::is_null)
            {
                core.exact_alias(handle).await?
            } else {
                None
            };
            let handle = alias
                .as_ref()
                .and_then(|row| text(row, "handle"))
                .unwrap_or(handle);
            if let Some(id) = core
                .place_lineage(claim.get("lineage"), Some(handle), None)
                .await?
                && (claim.get("grant").is_none()
                    || core
                        .grant_binds(claim.get("grant").unwrap_or(&Value::Null), Some(&id))
                        .await?)
            {
                let own = core
                    .place_lineage(params.get("self"), Some(handle), None)
                    .await?
                    == Some(id.clone());
                bind_lineage(core, conn, &id, params, own)?;
                return Ok(
                    core.hello_result(core.view(&core.must_endpoint(&id).await?).await?, None)
                );
            }
        }
    }
    if params.contains_key("resume") || params.get("claim").and_then(|c| c.get("process")).is_some()
    {
        core.load_policy().await?;
    }
    core.state.deferred = None;
    let addresses = core.state.addresses.clone();
    let mut retry = false;
    let (claimed, merged) = loop {
        let mut retry_direct = false;
        let mut hint = None;
        let attempt = crate::procs::checked_transaction(core.obj_directory(), retry, async {
            let mut claimed =
                Box::pin(hello_transaction(core, params, transient, &mut hint)).await?;
            let direct = claimed.proof.as_ref().is_some_and(|p| p.direct && p.skew());
            let merged = match claimed.proof.take() {
                Some(proof) => {
                    Box::pin(core.reconcile(proof, &mut claimed.row, claimed.created)).await?
                }
                None => None,
            };
            if direct && merged.is_none() {
                // Roll back the provisional supersession and retry the ordinary claim.
                retry_direct = true;
                return Err(RpcError::internal());
            }
            Ok::<_, RpcError>((claimed, merged))
        })
        .await;
        match attempt {
            Ok(Some(claimed)) => break claimed,
            Ok(None) => {}
            Err(_) if retry_direct && !retry => {}
            Err(mut error) => {
                core.state.addresses = addresses;
                // Rollback restores session ordering and any endpoint the claim tried to rehome.
                if let Some(hint) = hint
                    && crate::objectives::code_of(&error) == ErrorCode::Unauthorized
                {
                    let own = params.get("self").filter(|_| !transient);
                    let place = core.shell_place(&hint, own).await.unwrap_or_default();
                    error.message = placement_refusal(&hint.scope.handle, place);
                }
                if let Some((endpoint, detail)) = core.state.deferred.take() {
                    core.audit("scope_refused", endpoint.as_deref(), None, detail)
                        .await?;
                }
                return Err(error);
            }
        }
        retry = true;
        core.state.addresses = addresses.clone();
        core.state.deferred = None;
    };
    drop(addresses);
    let repaired = merged.is_some();
    let row = if let Some(merged) = merged {
        core.apply_merge(&merged);
        merged.row
    } else {
        if claimed.membership {
            core.note_membership(&claimed.row, text(&claimed.row, "session"), true);
        }
        claimed.row
    };
    let id = text(&row, "id").ok_or_else(RpcError::internal)?.to_owned();
    let mode = if transient {
        Mode::Transient
    } else if text(&row, "kind") == Some("human") {
        Mode::Human {
            tty: params.get("tty") == Some(&Value::Bool(true)),
        }
    } else {
        Mode::Agent
    };
    let accepted = claimed.admitted || repaired;
    let raw = params
        .get("claim")
        .and_then(|v| v.get("process"))
        .and_then(Value::as_str);
    let effective = if accepted { text(&row, "process") } else { raw };
    if let (Some(from), Some(process)) = (claimed.align_from.as_deref(), effective) {
        core.state.align_process(&id, from, process);
    }
    core.state.bind(conn, Some(id.clone()), mode);
    if let Some(instance) = instance.and_then(Value::as_str)
        && text(&row, "kind") == Some("agent")
    {
        let claim = params.get("claim");
        let field = |name: &str| {
            claim
                .and_then(|c| c.get(name))
                .and_then(Value::as_str)
                .map(str::to_owned)
        };
        let surface = if params.contains_key("resume") {
            Some(crate::state::Surface {
                instance: instance.to_owned(),
                process: if accepted {
                    text(&row, "process")
                } else {
                    params
                        .get("process")
                        .and_then(Value::as_str)
                        .or_else(|| text(&row, "process"))
                }
                .map(str::to_owned),
                harness_session: params
                    .get("harness_session")
                    .and_then(Value::as_str)
                    .map(str::to_owned),
            })
        } else if claim.and_then(|c| c.get("exact")) != Some(&Value::Bool(true))
            && !claimed.subagent
        {
            Some(crate::state::Surface {
                instance: instance.to_owned(),
                process: effective.map(str::to_owned),
                harness_session: field("harness_session"),
            })
        } else {
            None
        };
        if let Some(c) = core.state.connections.get_mut(&conn) {
            c.surface = surface;
        }
    }
    if claimed.superseded {
        core.state.supersede(&id, &address(&row), effective, conn);
    }
    if let Some(retired) = claimed.retired {
        core.state.close_endpoint(&retired, conn);
        core.state.addresses.remove(&retired);
    }
    for retired in claimed.retired_addresses {
        core.state.addresses.remove(&retired);
    }
    core.state.addresses.insert(id.clone(), address(&row));
    if let Some(c) = core.state.connections.get_mut(&conn) {
        c.brief = params.get("brief") == Some(&Value::Bool(true));
        c.cwd = params
            .get("cwd")
            .and_then(Value::as_str)
            .or_else(|| text(&row, "cwd"))
            .map(str::to_owned);
        let claim = params.get("claim");
        c.session_hook = transient
            && !claimed.subagent
            && claim.is_some_and(|v| {
                v.get("exact") != Some(&Value::Bool(true)) && v.get("ticket").is_none()
            });
        if params.contains_key("resume") {
            c.process = text(&row, "process").map(str::to_owned);
            c.harness_session = session.map(str::to_owned);
        } else {
            c.process = effective.map(str::to_owned);
            c.harness_session = claim
                .and_then(|v| v.get("harness_session"))
                .and_then(Value::as_str)
                .map(str::to_owned);
        }
        let caller = if params.contains_key("resume") {
            Some(params)
        } else {
            claim.and_then(Value::as_object)
        };
        let field = |key: &str| {
            caller
                .and_then(|m| m.get(key))
                .and_then(Value::as_str)
                .map(str::to_owned)
        };
        c.caller_process = field("process");
        c.caller_key = field("process_key");
        c.caller_session = field("session");
        if !claimed.subagent && !c.ended {
            c.report_epoch = admitted_epoch(&row, c, accepted);
        }
        c.process_owner = c
            .process
            .as_deref()
            .zip(text(&row, "process"))
            .is_some_and(|(a, b)| a == b && process_key(a, true))
            && (accepted || c.caller_process.is_none() || c.caller_process == c.process);
        c.holder = params.get("claim").is_some_and(|v| {
            v.get("grant").is_some_and(Value::is_string)
                || v.get("ticket").is_some_and(Value::is_string)
        });
    }
    Box::pin(core.obj_flush()).await;
    if repaired {
        core.report_merge(&id).await?;
    }
    let mut result = core.hello_result(core.view(&row).await?, claimed.resume);
    if claimed.subagent {
        result["subagent"] = json!(true);
        if claimed.created {
            result["created"] = json!(true);
        }
    }
    Ok(result)
}

fn bind_lineage(
    core: &mut Core,
    conn: ConnectionId,
    id: &str,
    params: &Map<String, Value>,
    own: bool,
) -> Result<(), RpcError> {
    if let Some(c) = core.state.connections.get_mut(&conn) {
        c.endpoint = Some(id.into());
        c.lineage = Some(id.into());
        c.mode = Mode::Agent;
        c.own = own;
        c.brief = true;
        c.cwd = params.get("cwd").and_then(Value::as_str).map(str::to_owned);
        c.terminal = false;
    }
    Ok(())
}
impl Core {
    async fn clear_other_session_keys(
        &self,
        key: &str,
        harness: Option<&str>,
        id: &str,
        hook_id: Option<&str>,
    ) -> Result<(), RpcError> {
        self.store
            .all(
                &format!("UPDATE endpoints SET {RESET_REPORTS}, session_key = NULL WHERE session_key = ? AND harness = ? AND remote IS NULL AND id != ? AND id IS NOT ?"),
                &[opt(Some(key)), opt(harness), opt(Some(id)), opt(hook_id)],
            )
            .await?;
        Ok(())
    }

    async fn resume_session(
        &self,
        row: &Row,
        params: &Map<String, Value>,
    ) -> Result<Option<SessionProof>, RpcError> {
        if !Core::is_local_row(row) || text(row, "kind") != Some("agent") {
            return Ok(None);
        }
        let cwd = clean_text(params.get("cwd"), "cwd", 1024)?;
        let session = clean_text(params.get("session"), "session", 128)?;
        let process = clean_text(params.get("process"), "process", 128)?;
        let reported = clean_text(params.get("harness_session"), "harness_session", 128)?;
        if process.as_deref().is_some_and(|p| !process_key(p, false)) {
            return Err(RpcError::invalid_params(
                "process is a key pid:<pid>[:<start time>]",
            ));
        }
        if reported.as_deref().is_some_and(|h| !harness_session(h)) {
            return Err(RpcError::invalid_params(
                "harness session is not a valid id",
            ));
        }
        if [&session, &cwd, &reported]
            .into_iter()
            .flatten()
            .any(|v| crate::scrub::find_secret(v).is_some())
        {
            return Err(RpcError::new(
                ErrorCode::SecretRefused,
                "the claim carries a credential",
            ));
        }
        let stored = text(row, "process");
        if [
            text(row, "session"),
            text(row, "session_key"),
            session.as_deref(),
        ]
        .into_iter()
        .flatten()
        .any(|s| s.starts_with("sub:"))
        {
            return Ok(None);
        }
        let proof = if text(row, "harness") == Some("claude-code") {
            self.session_proof(SessionInput {
                call: SessionCall::Resume,
                process: process.as_deref(),
                hint: params.get("process_key").and_then(Value::as_str),
                key: session.as_deref(),
                reported: reported.as_deref(),
                event: None,
                target: Some(row),
            })
            .await?
        } else {
            None
        };
        let mismatch = process
            .as_deref()
            .zip(stored)
            .is_some_and(|(p, held)| p != held);
        if mismatch && !proof.as_ref().is_some_and(|p| p.admits(row)) {
            return Ok(None);
        }
        let supplied = if mismatch && session.is_some() && session == process {
            stored
        } else {
            session.as_deref()
        };
        let current = text(row, "session").or_else(|| text(row, "session_key"));
        let key = supplied.or_else(|| text(row, "session_key"));
        let mut bound = current;
        if text(row, "session").is_none()
            && let Some(key) = key.filter(|s| !s.is_empty())
            && !(Some(key) == stored && proof.as_ref().is_some_and(|p| p.occupied))
        {
            let id = text(row, "id").ok_or_else(RpcError::internal)?;
            let restored = self.store
                .all(
                    "UPDATE endpoints SET session = ?,session_key = ? WHERE id = ? AND session IS NULL
                     AND NOT EXISTS (SELECT 1 FROM endpoints e WHERE e.session = ? AND e.id != ?
                     AND substr(e.handle,1,6) != '_gone_' AND substr(e.handle,1,5) != 'gone:') RETURNING id",
                    &[opt(Some(key)), opt(Some(key)), opt(Some(id)), opt(Some(key)), opt(Some(id))],
                )
                .await?;
            if !restored.is_empty() {
                bound = Some(key);
                let hook_id = proof
                    .as_ref()
                    .and_then(|attempt| attempt.hook_for_transfer(id, key));
                self.clear_other_session_keys(key, text(row, "harness"), id, hook_id)
                    .await?;
            }
        }
        let thread = reported
            .as_deref()
            .filter(|_| integer(row, "connections") == Some(0) && key == bound);
        self.bind_reports(row, stored, bound, thread, bound != current, None)
            .await?;
        Ok(proof)
    }
}

async fn hello_transaction(
    core: &mut Core,
    params: &Map<String, Value>,
    transient: bool,
    hint: &mut Option<Box<PlacementHint>>,
) -> Result<Claimed, RpcError> {
    if !transient {
        if let Some(resume) = params.get("resume").and_then(Value::as_str) {
            let row=core.store.all("SELECT * FROM endpoints WHERE token_hash = ? AND substr(handle,1,5) != 'gone:' AND substr(handle,1,6) != '_gone_'",&[opt(Some(&hash(resume)))]).await?.into_iter().next().ok_or_else(||RpcError::new(ErrorCode::Unauthorized,"unknown resume token"))?;
            let id = text(&row, "id").ok_or_else(RpcError::internal)?;
            let proof = core.resume_session(&row, params).await?;
            let admitted = proof.as_ref().is_some_and(|p| p.admits(&row));
            core.store
                .all(
                    "UPDATE endpoints SET connections = connections + 1,last_seen = ? WHERE id = ?",
                    &[SqlValue::Int(now_ms()), opt(Some(id))],
                )
                .await?;
            core.audit("resume", Some(id), None, json!({})).await?;
            return Ok(Claimed {
                proof,
                row: core.must_endpoint(id).await?,
                resume: None,
                retired: None,
                retired_addresses: Vec::new(),
                created: false,
                admitted,
                align_from: None,
                subagent: false,
                superseded: false,
                membership: false,
            });
        }
        if params.get("human") == Some(&Value::Bool(true)) {
            let row=core.store.all("UPDATE endpoints SET connections = connections + 1,last_seen = ? WHERE handle = '_human' RETURNING *",&[SqlValue::Int(now_ms())]).await?.into_iter().next().ok_or_else(RpcError::internal)?;
            core.audit("claim",text(&row,"id"),None,json!({"handle":"","harness":"human","tty":params.get("tty")==Some(&Value::Bool(true))})).await?;
            return Ok(Claimed {
                row,
                proof: None,
                resume: None,
                retired: None,
                retired_addresses: Vec::new(),
                created: false,
                admitted: false,
                align_from: None,
                subagent: false,
                superseded: false,
                membership: false,
            });
        }
    }
    let empty = Map::new();
    let claim = params
        .get("claim")
        .and_then(Value::as_object)
        .unwrap_or(&empty);
    if transient && let Some(join) = params.get("join") {
        let join = join
            .as_object()
            .ok_or_else(|| RpcError::invalid_params("join is {handle?, under?}"))?;
        let mut claimed = core.claim_agent(claim, true, None, None, hint).await?;
        let row = &claimed.row;
        if let Some(handle) = join
            .get("handle")
            .filter(|v| !v.is_null() && v.as_str() != Some(""))
            && let Some(retired) = core.rename_row(row, handle, false, false).await?
        {
            claimed.retired_addresses.push(retired);
        }
        let id = text(row, "id").unwrap_or("").to_owned();
        core.store
            .all(
                "UPDATE endpoints SET hook_seen = ?, hook_ended = NULL WHERE id = ?",
                &[SqlValue::Int(now_ms()), SqlValue::Text(id.clone())],
            )
            .await?;
        core.wake_done(&id, "join").await?;
        let row = core.must_endpoint(&id).await?;
        core.audit(
            "join",
            Some(&id),
            None,
            json!({"handle": text(&row, "handle")}),
        )
        .await?;
        if let Some(under) = join
            .get("under")
            .and_then(Value::as_str)
            .filter(|v| !v.is_empty())
        {
            let parent = core.lookup(under).await?;
            if text(&parent, "id") != text(&row, "parent_ep")
                && !core.may_link_under(&row, &parent).await?
            {
                return Err(unreachable(under));
            }
            core.link_endpoint(&row, &parent, "session").await?;
        }
        return Ok(Claimed {
            row: core.must_endpoint(text(&row, "id").unwrap_or("")).await?,
            resume: None,
            membership: true,
            ..claimed
        });
    }
    core.claim_agent(
        claim,
        transient,
        params.get("self"),
        params.get("instance").and_then(Value::as_str),
        hint,
    )
    .await
}

/// a claim's link under a parent that was refused and is tried again: the address it asked for, and why it is refused
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LinkPending {
    pub under: String,
    pub code: String,
    pub message: String,
}

impl LinkPending {
    pub fn parse(value: Option<&str>) -> Option<Self> {
        serde_json::from_str(value?).ok()
    }

    fn of(under: &str, error: &RpcError) -> Option<Self> {
        let code = serde_json::to_value(error.data.as_ref()?.code).ok()?;
        Some(Self {
            under: under.to_owned(),
            code: code.as_str()?.to_owned(),
            message: error.message.clone(),
        })
    }

    fn text(&self) -> String {
        serde_json::to_string(self).unwrap_or_default()
    }
}

#[cfg(test)]
mod link_pending_tests {
    use super::LinkPending;

    #[test]
    fn a_pending_link_keeps_its_field_order_and_refuses_partial_text() {
        let pending = LinkPending {
            under: "me/desk/lead".into(),
            code: "not_found".into(),
            message: "no endpoint me/desk/lead".into(),
        };
        let text = pending.text();
        assert_eq!(
            text,
            r#"{"under":"me/desk/lead","code":"not_found","message":"no endpoint me/desk/lead"}"#
        );
        assert_eq!(LinkPending::parse(Some(&text)), Some(pending));
        assert_eq!(
            LinkPending::parse(Some(r#"{"under":"x","code":"y"}"#)),
            None
        );
        assert_eq!(
            LinkPending::parse(Some(r#"{"under":1,"code":"y","message":"z"}"#)),
            None
        );
        assert_eq!(LinkPending::parse(Some("not json")), None);
        assert_eq!(LinkPending::parse(None), None);
    }
}

#[cfg(test)]
mod exact_refusal_tests {
    use super::{ShellPlace, exact_refusal, hello_claim, placement_refusal};
    use crate::core::now_ms;
    use crate::store::{Row, SqlValue};
    use scp_core::protocol::ErrorCode;
    use serde_json::json;

    fn row(texts: &[(&str, &str)], ints: &[(&str, i64)]) -> Row {
        texts
            .iter()
            .map(|(k, v)| ((*k).to_owned(), SqlValue::Text((*v).into())))
            .chain(
                ints.iter()
                    .map(|(k, v)| ((*k).to_owned(), SqlValue::Int(*v))),
            )
            .collect()
    }

    fn refused(held: &Row, harness: &str) -> (ErrorCode, String) {
        let error = exact_refusal(held, "lane", harness, || {});
        (error.data.map(|d| d.code).unwrap(), error.message)
    }

    #[test]
    fn placement_refusals_name_only_the_shells_agent() {
        let reason = "writer is placed in another tree or under another parent than this shell";
        assert_eq!(placement_refusal("writer", ShellPlace::Unknown), reason);
        assert_eq!(
            placement_refusal("writer", ShellPlace::None),
            format!("{reason}, which runs under no agent")
        );
        assert_eq!(
            placement_refusal("writer", ShellPlace::Itself),
            format!("{reason}, which runs under writer itself")
        );
        assert_eq!(
            placement_refusal("writer", ShellPlace::Inside("local/reader".into())),
            format!(
                "{reason}, which runs under local/reader inside writer's tree: give this job its own name"
            )
        );
        assert_eq!(
            placement_refusal("writer", ShellPlace::Under("local/reader".into())),
            format!("{reason}, which runs under local/reader")
        );
    }

    #[tokio::test]
    async fn exact_refusal_uses_lineage_order_before_clearing_an_offline_session() {
        let mut core = crate::endpoints::tests::fixture().await.unwrap();
        core.store
            .all(
                "INSERT INTO endpoints
                 (id, handle, kind, harness, created_at, depth, parent_ep, connections,
                  process, session, token_hash) VALUES
                 ('reader', 'reader', 'agent', 'cli', 1, 0, NULL, 0,
                  'pid:1:root', 'pid:1:root', 'reader-token'),
                 ('other', 'other', 'agent', 'cli', 2, 1, 'reader', 1,
                  'pid:1:root', NULL, NULL),
                 ('writer', 'writer', 'agent', 'cli', 3, 0, NULL, 1, NULL, NULL, NULL)",
                &[],
            )
            .await
            .unwrap();
        let lineage = json!(["pid:3:shell", "pid:1:root"]);
        let input = json!({
            "self": lineage,
            "claim": {
                "handle": "writer", "exact": true, "session": "pid:1:root", "lineage": lineage
            }
        });
        let conn = core.state.connect();
        assert_eq!(
            core.place_lineage(Some(&lineage), None, None)
                .await
                .unwrap(),
            Some("reader".into())
        );
        let error = Box::pin(hello_claim(&mut core, conn, input.as_object().unwrap()))
            .await
            .unwrap_err();
        assert_eq!(error.data.unwrap().code, ErrorCode::Unauthorized);
        assert_eq!(
            error.message,
            "writer is placed in another tree or under another parent than this shell, \
             which runs under local/reader"
        );
        assert_eq!(
            core.place_lineage(Some(&lineage), None, None)
                .await
                .unwrap(),
            Some("reader".into())
        );
        let _ = std::fs::remove_dir_all(&core.paths.dir);
    }

    #[test]
    fn a_live_session_holding_the_row_is_named_with_a_name_the_job_can_take() {
        let live = row(
            &[("harness", "codex"), ("process", "pid:4242")],
            &[("hook_seen", now_ms())],
        );
        assert_eq!(
            refused(&live, "codex"),
            (
                ErrorCode::Unauthorized,
                "local/lane is held by a live session; a detached job can't act as it. Give the job its own name, e.g. SCP_UNDER=lane swarm send --as lane-wake ...".into()
            )
        );
        let connected = row(
            &[("harness", "codex"), ("session", "pid:4242")],
            &[("connections", 1), ("last_seen", now_ms())],
        );
        assert!(
            refused(&connected, "cli")
                .1
                .contains("held by a live session")
        );
    }

    #[test]
    fn an_offline_row_is_refused_for_its_harness_or_its_place() {
        let ended = row(
            &[("harness", "codex"), ("process", "pid:4242")],
            &[("hook_seen", now_ms() - 3_600_000)],
        );
        assert_eq!(
            refused(&ended, "claude-code"),
            (
                ErrorCode::Unauthorized,
                "lane is a codex endpoint: pass --harness codex".into()
            )
        );
        assert_eq!(
            refused(&ended, "codex").1,
            "lane is placed in another tree or under another parent than this shell"
        );
        let job = row(&[("harness", "cli")], &[("connections", 1)]);
        assert_eq!(
            refused(&job, "codex").1,
            "lane is placed in another tree or under another parent than this shell"
        );
    }

    #[test]
    fn a_waker_alone_does_not_make_the_session_live() {
        let woken = row(
            &[
                ("harness", "codex"),
                ("session", "pid:4242"),
                ("wake", "codex-queue"),
            ],
            &[("wakers", 1), ("hook_seen", now_ms() - 3_600_000)],
        );
        assert_eq!(
            refused(&woken, "codex").1,
            "lane is placed in another tree or under another parent than this shell"
        );
    }
}

/// the pending links of claims tried again: the (address, parent) pairs that linked, and those still refused for a new reason
#[derive(Debug, Default)]
pub struct Retried {
    pub linked: Vec<(String, String)>,
    pub refused: Vec<(String, LinkPending)>,
}

impl Core {
    /// links a claimed root under `under` as a join under does; a refusal keeps it a root with the request pending on the row
    async fn claim_under(&self, row: &Row, under: &str) -> Result<Option<LinkPending>, RpcError> {
        if text(row, "kind") != Some("agent") || !Core::is_local_row(row) {
            return Ok(None);
        }
        if text(row, "parent_ep").is_some() || text(row, "parent_addr").is_some() {
            self.clear_link_under(row).await?;
            return Ok(None);
        }
        Ok(self
            .try_under(row, under)
            .await?
            .map(|(pending, _)| pending))
    }

    async fn clear_link_under(&self, row: &Row) -> Result<(), RpcError> {
        if text(row, "link_under").is_some() {
            self.store
                .all(
                    "UPDATE endpoints SET link_under = NULL WHERE id = ?",
                    &[opt(text(row, "id"))],
                )
                .await?;
        }
        Ok(())
    }

    /// links `me`, a local root, under `under`; the pending request it keeps when refused, and whether its reason is new, audited `claim_under_refused` then
    async fn try_under(
        &self,
        me: &Row,
        under: &str,
    ) -> Result<Option<(LinkPending, bool)>, RpcError> {
        let linked = match self.lookup(under).await {
            Ok(parent) if !self.may_link_under(me, &parent).await? => Err(unreachable(under)),
            Ok(parent) => self.link_endpoint(me, &parent, "session").await,
            Err(error) => Err(error),
        };
        let error = match linked {
            Ok(()) => {
                self.clear_link_under(me).await?;
                return Ok(None);
            }
            Err(error) => error,
        };
        if crate::objectives::code_of(&error) == ErrorCode::Unavailable {
            return Err(error);
        }
        let Some(pending) = LinkPending::of(under, &error) else {
            return Err(error);
        };
        let value = pending.text();
        let changed = text(me, "link_under") != Some(value.as_str());
        if changed {
            let id = text(me, "id");
            self.store
                .all(
                    "UPDATE endpoints SET link_under = ? WHERE id = ?",
                    &[opt(Some(&value)), opt(id)],
                )
                .await?;
            self.audit(
                "claim_under_refused",
                id,
                None,
                json!({"target": address(me), "under": under, "code": pending.code}),
            )
            .await?;
        }
        Ok(Some((pending, changed)))
    }

    /// the link under a parent the endpoint's claim asked for and is still refused, for whoami
    pub fn link_pending_row(row: &Row) -> Option<LinkPending> {
        if text(row, "parent_ep").is_some() || text(row, "parent_addr").is_some() {
            return None;
        }
        LinkPending::parse(text(row, "link_under"))
    }

    async fn retry_under(&self) -> Result<Retried, RpcError> {
        let mut out = Retried::default();
        let rows = self
            .store
            .all("SELECT * FROM endpoints WHERE link_under IS NOT NULL", &[])
            .await?;
        for row in rows {
            let pending = LinkPending::parse(text(&row, "link_under"));
            let Some(pending) = pending.filter(|_| {
                text(&row, "kind") == Some("agent")
                    && Core::is_local_row(&row)
                    && text(&row, "parent_ep").is_none()
                    && text(&row, "parent_addr").is_none()
            }) else {
                self.clear_link_under(&row).await?;
                continue;
            };
            match self.try_under(&row, &pending.under).await? {
                None => {
                    let id = text(&row, "id").unwrap_or_default();
                    let parent = self.parent_address(&self.must_endpoint(id).await?).await?;
                    out.linked.push((address(&row), parent));
                }
                Some((pending, true)) => out.refused.push((address(&row), pending)),
                Some(_) => {}
            }
        }
        Ok(out)
    }
}

/// tries the pending links of local claims under a parent on another machine again, now that its endpoints arrived
pub async fn retry_link_under(core: &mut Core) -> Result<Retried, RpcError> {
    let tx = core.obj_directory();
    let retried = tx.run(core.retry_under()).await?;
    Box::pin(core.obj_flush()).await;
    Ok(retried)
}

#[cfg(test)]
pub(crate) fn grant_fields() -> Fields {
    Fields {
        model: None,
        cwd: Some("/work".into()),
        parent: None,
        labels: json!({}),
        session: None,
        process: None,
        original_process: None,
        process_key: None,
        harness_session: None,
        harness_origin: None,
        harness_handoff: false,
        under: None,
        derived: false,
        join_only: false,
        instance: None,
        connecting: true,
    }
}

#[cfg(all(test, not(feature = "turso")))]
mod review_claims {
    use super::*;
    use crate::identity::review_identity::{dismissed, execute, history, home, revision, rounds};

    #[tokio::test]
    async fn changed_process_rolls_back_the_binding_and_review_dismissals() {
        use crate::procs::{checked_transaction, sample, with_observer};
        use scp_mcp::ps::start_key::Observation;
        use std::sync::atomic::{AtomicBool, Ordering};

        let mut core = home().await;
        rounds(&mut core, "ep_review").await;
        execute(
            &core,
            "UPDATE endpoints SET parent_addr = 'desk/next' WHERE id = 'ep_other'",
        )
        .await;
        execute(&core, "UPDATE obj_items SET last_agent = 'ep_other'").await;
        let before = history(&core).await;
        let initial = revision(&core).await;
        let row = core.must_endpoint("ep_review").await.unwrap();
        let first = AtomicBool::new(true);
        let result = with_observer(
            move |pid| {
                first.swap(false, Ordering::SeqCst).then(|| Observation {
                    pid,
                    key: format!("pid:{pid}:u1"),
                    seconds: 1,
                })
            },
            checked_transaction(core.obj_directory(), false, async {
                assert!(sample(12).is_some());
                Box::pin(core.move_handle(&row, "next")).await?;
                dismissed(&core, "ep_review").await;
                Ok(())
            }),
        )
        .await
        .unwrap();
        assert_eq!(result, None);
        Box::pin(core.obj_flush()).await;
        assert_eq!(history(&core).await, before);
        assert_eq!(revision(&core).await, initial);
        assert_eq!(
            text(&core.must_endpoint("ep_review").await.unwrap(), "handle"),
            Some("review")
        );
        assert_eq!(core.state.addresses["ep_review"], "local/review");
        let _ = std::fs::remove_dir_all(&core.paths.dir);
    }

    #[tokio::test]
    async fn a_reused_id_and_a_stale_handle_both_end_the_old_rounds() {
        for reuse in [true, false] {
            let mut core = home().await;
            rounds(&mut core, "ep_review").await;
            if !reuse {
                execute(
                    &core,
                    "UPDATE endpoints SET harness = 'runner', last_seen = 1 WHERE id = 'ep_review'",
                )
                .await;
            }
            let initial = revision(&core).await;
            let before = history(&core).await;
            let conn = core.state.connect();
            let input = json!({"claim":{"handle":"review","harness":"cli","exact":true}});
            execute(
                &core,
                "CREATE TRIGGER reject_claim BEFORE INSERT ON audit
                WHEN NEW.event = 'claim' BEGIN SELECT RAISE(ABORT, 'claim failed'); END",
            )
            .await;
            assert!(
                Box::pin(hello_claim(&mut core, conn, input.as_object().unwrap()))
                    .await
                    .is_err()
            );
            assert_eq!(history(&core).await, before);
            assert_eq!(revision(&core).await, initial);
            assert_eq!(
                text(&core.must_endpoint("ep_review").await.unwrap(), "handle"),
                Some("review")
            );
            execute(&core, "DROP TRIGGER reject_claim").await;
            let claimed = Box::pin(hello_claim(&mut core, conn, input.as_object().unwrap()))
                .await
                .unwrap();
            assert_eq!(claimed["endpoint"]["id"] == "ep_review", reuse);
            assert_eq!(core.state.addresses.contains_key("ep_review"), reuse);
            assert_eq!(revision(&core).await, initial + 2);
            dismissed(&core, "ep_review").await;
            let resume = json!({"resume":claimed["token"]});
            let joined = core.state.connect();
            let after = revision(&core).await;
            Box::pin(hello_claim(&mut core, joined, resume.as_object().unwrap()))
                .await
                .unwrap();
            assert_eq!(revision(&core).await, after);
            dismissed(&core, "ep_review").await;
            let _ = std::fs::remove_dir_all(&core.paths.dir);
        }
    }

    #[tokio::test]
    async fn a_joined_session_can_change_policy_membership_without_changing_id() {
        let mut core = home().await;
        rounds(&mut core, "ep_review").await;
        core.policy = Some(json!({"groups":[{"name":"ops","members":["label:team=ops"]}]}));
        execute(
            &core,
            "INSERT INTO admins (subject, scope_kind, scope, scope_id, granted_at)
            VALUES ('ep_review','group','ops','policy',1)",
        )
        .await;
        execute(
            &core,
            "UPDATE endpoints SET session = 'env:current', hook_seen = 9000000000000
            WHERE id = 'ep_other'",
        )
        .await;
        execute(&core, "UPDATE obj_items SET last_agent = 'ep_other'").await;
        let start = revision(&core).await;
        for (team, change) in [("ops", 1), ("ops", 1), ("tools", 2)] {
            let conn = core.state.connect();
            let input = json!({"transient":true,"claim":{"handle":"other","harness":"cli",
                "session":"env:current","exact":true,"labels":{"team":team}}});
            let result = Box::pin(hello_claim(&mut core, conn, input.as_object().unwrap()))
                .await
                .unwrap();
            assert_eq!(result["endpoint"]["id"], "ep_other");
            assert_eq!(revision(&core).await, start + change);
            assert_eq!(
                core.world()
                    .await
                    .unwrap()
                    .authority("ep_review", "ep_other"),
                team == "ops"
            );
            dismissed(&core, "ep_review").await;
        }
        let _ = std::fs::remove_dir_all(&core.paths.dir);
    }

    #[tokio::test]
    async fn a_relabel_to_the_hub_name_moves_policy_membership_once() {
        let mut core = home().await;
        rounds(&mut core, "ep_review").await;
        core.policy = Some(json!({"groups":[{"name":"ops","members":["label:machine=desk"]}]}));
        execute(
            &core,
            "INSERT INTO admins (subject, scope_kind, scope, scope_id, granted_at)
            VALUES ('ep_review','group','ops','policy',1)",
        )
        .await;
        execute(
            &core,
            r#"UPDATE endpoints SET labels = '{"lane":"x","machine":"old-name"}' WHERE id = 'ep_other'"#,
        )
        .await;
        execute(
            &core,
            r#"INSERT INTO endpoints (id, handle, kind, created_at, depth, remote, labels)
            VALUES ('ep_lab','_r_ep_lab','agent',1,0,'lab/worker','{"machine":"lab"}')"#,
        )
        .await;
        execute(&core, "UPDATE obj_items SET last_agent = 'ep_other'").await;
        let start = revision(&core).await;
        core.federation.machine = None;
        core.relabel_machine().await.unwrap();
        assert_eq!(revision(&core).await, start);
        core.federation.machine = Some("desk".into());
        for _ in 0..2 {
            core.relabel_machine().await.unwrap();
            assert_eq!(revision(&core).await, start + 1);
            for (id, labels) in [
                ("ep_other", json!({"lane":"x","machine":"desk"})),
                ("ep_lab", json!({"machine":"lab"})),
            ] {
                let row = core.must_endpoint(id).await.unwrap();
                assert_eq!(
                    crate::grants::json_column(&row, "labels", Value::Null),
                    labels
                );
            }
            assert!(
                core.world()
                    .await
                    .unwrap()
                    .authority("ep_review", "ep_other")
            );
            dismissed(&core, "ep_review").await;
        }
        let _ = std::fs::remove_dir_all(&core.paths.dir);
    }

    #[tokio::test]
    async fn pending_link_cannot_swallow_a_failed_dismissal() {
        let mut core = home().await;
        rounds(&mut core, "ep_review").await;
        let pending = LinkPending {
            under: "other".into(),
            code: "not_found".into(),
            message: "missing".into(),
        };
        core.store
            .all(
                "UPDATE endpoints SET link_under = ? WHERE id = 'ep_review'",
                &[opt(Some(&pending.text()))],
            )
            .await
            .unwrap();
        let initial = revision(&core).await;
        let before = history(&core).await;
        execute(
            &core,
            "CREATE TRIGGER reject_review BEFORE UPDATE ON obj_reviews
            BEGIN SELECT RAISE(ABORT, 'failed'); END",
        )
        .await;
        assert!(Box::pin(retry_link_under(&mut core)).await.is_err());
        assert_eq!(history(&core).await, before);
        assert_eq!(revision(&core).await, initial);
        assert_eq!(
            text(&core.must_endpoint("ep_review").await.unwrap(), "parent_ep"),
            None
        );
        execute(&core, "DROP TRIGGER reject_review").await;
        let retry = Box::pin(retry_link_under(&mut core)).await.unwrap();
        assert_eq!(retry.linked.len(), 1);
        assert_eq!(revision(&core).await, initial + 1);
        dismissed(&core, "ep_review").await;
        let _ = std::fs::remove_dir_all(&core.paths.dir);
    }
}
