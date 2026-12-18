use scp_core::protocol::ErrorCode;
use serde_json::{Map, Value, json};

use crate::claims::valid_handle;
use crate::core::{Core, integer, now_ms, text, timestamp};
use crate::proto::RpcError;
use crate::search::{self, AgentCandidate};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use crate::authority::Actor;
use crate::state::{ConnectionId, SurfaceSessions, WaitingCall};
use crate::store::{Row, SqlValue};
use crate::world::{HUMAN_HANDLE, World};

const HOOK_IDLE_MS: i64 = 1_800_000;

pub fn address(row: &Row) -> String {
    if let Some(remote) = text(row, "remote") {
        return crate::bridge::remote_address(remote);
    }
    scp_core::address::render("local", text(row, "handle").unwrap_or(""))
}

pub fn presence(row: &Row, now: i64) -> &'static str {
    if text(row, "hibernate").is_some() {
        return "hibernated";
    }
    session_presence(row, now)
}

/// the presence of the endpoint's session, whatever its hibernation says
pub fn session_presence(row: &Row, now: i64) -> &'static str {
    if integer(row, "connections").unwrap_or(0) > 0 {
        return if integer(row, "last_seen").unwrap_or(0) >= now - 60_000 {
            "online"
        } else {
            "idle"
        };
    }
    match integer(row, "hook_seen").unwrap_or(0) {
        seen if seen >= now - 300_000 => "online",
        seen if seen >= now - HOOK_IDLE_MS => "idle",
        _ if text(row, "wake").is_some_and(|v| v != "none")
            && (integer(row, "wakers").unwrap_or(0) > 0
                || integer(row, "waker_left").unwrap_or(0) >= now - 60_000) =>
        {
            "idle"
        }
        _ => "offline",
    }
}

/// whether the in-process subagent `row` belongs to its root's current session (`sub:<id>:<root session>`)
fn current_subagent(row: &Row, root: Option<&Row>) -> bool {
    let (Some(session), Some(root)) = (text(row, "session"), root) else {
        return false;
    };
    let owner = session
        .get(4..)
        .and_then(|rest| rest.find(':').map(|at| &rest[at + 1..]))
        .unwrap_or(session);
    let key = text(root, "session").or(text(root, "id")).unwrap_or("");
    owner == key || (session.chars().count() == 128 && key.starts_with(owner))
}

/// A local row's activity in SQL, as a view's `active_at` reads it.
pub const ACTIVE_SQL: &str = "MAX(created_at, COALESCE(last_seen,0), COALESCE(hook_seen,0), COALESCE(last_received_at,0), COALESCE(mail_at,0))";

#[derive(Default)]
struct ListOptions<'a> {
    diagnostics: bool,
    legacy: bool,
    now: Option<i64>,
    probe: Option<&'a [String]>,
    sender_unverified: Option<bool>,
}

impl Core {
    /// The activity below which a local agent lists only with `all`: a day back, or historicAfterS unless `historic`.
    pub fn active_floor(&self, historic: bool) -> i64 {
        self.active_floor_at(historic, now_ms())
    }

    fn active_floor_at(&self, historic: bool, now: i64) -> i64 {
        let day = now - 86_400_000;
        match self.limits.get("historicAfterS") {
            Some(s) if !historic => day
                .max(now.saturating_sub(i64::try_from(s).unwrap_or(i64::MAX).saturating_mul(1000))),
            _ => day,
        }
    }

    /// the rows of the endpoints whose ids `statement` selects, in its order, taken from the in-memory table
    pub async fn rows_by_id(
        &self,
        statement: &str,
        params: &[SqlValue],
    ) -> Result<Vec<Arc<Row>>, RpcError> {
        let ids = self.store.all(statement, params).await?;
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let rows = self.endpoints.snapshot(self.store.as_ref()).await?.rows;
        let mut out = Vec::with_capacity(ids.len());
        for id in ids.iter().filter_map(|row| text(row, "id")) {
            match rows.get(id) {
                Some(row) => out.push(row.clone()),
                None => out.extend(self.endpoint(id).await?),
            }
        }
        Ok(out)
    }
    /// the endpoint's row as the in-memory table holds it
    pub async fn endpoint(&self, id: &str) -> Result<Option<Arc<Row>>, RpcError> {
        Ok(self.endpoints.row(self.store.as_ref(), id).await?)
    }
    pub async fn by_id(&self, id: &str) -> Result<Option<Row>, RpcError> {
        Ok(self.endpoint(id).await?.map(Arc::unwrap_or_clone))
    }
    pub async fn by_handle(&self, handle: &str) -> Result<Option<Row>, RpcError> {
        Ok(self
            .store
            .all(
                "SELECT * FROM endpoints WHERE handle = ?",
                &[SqlValue::Text(handle.into())],
            )
            .await?
            .into_iter()
            .next())
    }
    pub async fn must_endpoint(&self, id: &str) -> Result<Row, RpcError> {
        self.by_id(id).await?.ok_or_else(|| {
            RpcError::new(ErrorCode::Unauthorized, "this connection has no endpoint")
        })
    }
    pub(crate) async fn alias_target(&self, handle: &str) -> Result<Option<String>, RpcError> {
        Ok(self
            .store
            .all(
                "SELECT endpoint FROM aliases WHERE handle = ?",
                &[opt(Some(handle))],
            )
            .await?
            .first()
            .and_then(|row| text(row, "endpoint"))
            .map(str::to_owned))
    }

    pub(crate) async fn mail_handle(&self, handle: &str) -> Result<Option<Row>, RpcError> {
        if let Some(row) = self.by_handle(handle).await?
            && !crate::world::is_gone(&row)
        {
            return Ok(Some(row));
        }
        Ok(self
            .store
            .all(
                "SELECT e.* FROM aliases a JOIN endpoints e ON e.id = a.endpoint
             WHERE a.handle = ? AND e.kind = 'agent' AND e.remote IS NULL
             AND substr(e.handle,1,6) != '_gone_' AND substr(e.handle,1,5) != 'gone:'",
                &[opt(Some(handle))],
            )
            .await?
            .into_iter()
            .next())
    }

    pub async fn lookup(&self, value: &str) -> Result<Row, RpcError> {
        self.resolve_address(value, false).await
    }
    pub(crate) async fn mail_target(&self, value: &str) -> Result<Row, RpcError> {
        self.resolve_address(value, true).await
    }
    async fn resolve_address(&self, value: &str, mail: bool) -> Result<Row, RpcError> {
        let value = value.trim();
        if value.is_empty() {
            return Err(RpcError::invalid_params(
                "an address is user/handle, or a handle",
            ));
        }
        if let Some(row) = self.resolve_remote(value).await? {
            return Ok(row);
        }
        let handle = if let Some((user, handle)) = value.split_once('/') {
            if !self.is_local_user(user) && Some(user) != self.federation.machine.as_deref() {
                return Err(not_found(value));
            }
            let handle = handle.rsplit('/').next().unwrap_or(handle);
            if handle.is_empty() { "_human" } else { handle }
        } else {
            value
        };
        if handle != "_human" && !valid_handle(handle) {
            return Err(not_found(value));
        }
        let row = if mail {
            self.mail_handle(handle).await?
        } else {
            self.by_handle(handle).await?
        };
        row.ok_or_else(|| not_found(value))
    }
    pub async fn address_of(&self, id: &str) -> Result<String, RpcError> {
        Ok(self
            .by_id(id)
            .await?
            .as_ref()
            .map(address)
            .unwrap_or_else(|| id.into()))
    }
    pub async fn view(&self, row: &Row) -> Result<Value, RpcError> {
        self.view_at(row, None).await
    }

    async fn presence_view(&self, row: &Row, now: Option<i64>) -> Result<Value, RpcError> {
        let mut view = self.endpoint_view_at(row, now)?;
        if text(row, "hibernate").is_none()
            && crate::wake::wake_of(row).is_none()
            && let Some(root) = self.root_wake(row, now.unwrap_or_else(now_ms)).await?
        {
            view["wake"] = json!(root.wake);
            if view["presence"] == "offline" {
                view["presence"] = json!("idle");
            }
        }
        Ok(view)
    }

    async fn view_at(&self, row: &Row, now: Option<i64>) -> Result<Value, RpcError> {
        let mut view = self.presence_view(row, now).await?;
        if let Some(parent) = text(row, "parent_ep") {
            view["parent"] = self
                .endpoint(parent)
                .await?
                .as_deref()
                .map(address)
                .map_or(Value::Null, Value::String);
        } else if text(row, "kind") == Some("agent") && text(row, "parent_addr").is_some() {
            view["parent"] = json!(self.linked_parent(row, None).await?);
        }
        if let Some(via) = self.via_for(row).await? {
            let mut runner = json!({"name": text(&via, "runner")});
            for key in ["ref", "attach"] {
                if let Some(value) = text(&via, key) {
                    runner[key] = json!(value);
                }
            }
            view["runner"] = runner;
        }
        if let Some(objective) = Box::pin(self.obj_objective_view(row)).await? {
            view["objective"] = objective;
        }
        Ok(view)
    }
    pub async fn ancestors(&self, row: &Row) -> Result<Vec<String>, RpcError> {
        let mut out = Vec::new();
        let mut next = text(row, "parent_ep").map(str::to_owned);
        while let Some(id) = next {
            if out.contains(&id) || out.len() >= 64 {
                break;
            }
            out.push(id.clone());
            next = self
                .endpoint(&id)
                .await?
                .and_then(|r| text(&r, "parent_ep").map(str::to_owned));
        }
        Ok(out)
    }
    pub async fn list_endpoints(
        &mut self,
        params: &Map<String, Value>,
        viewer: Option<&str>,
    ) -> Result<Value, RpcError> {
        self.list_views(params, viewer, false).await
    }

    pub(crate) async fn list_views(
        &mut self,
        params: &Map<String, Value>,
        viewer: Option<&str>,
        diagnostics: bool,
    ) -> Result<Value, RpcError> {
        self.list_rendered(params, viewer, diagnostics, false).await
    }

    async fn list_rendered(
        &self,
        params: &Map<String, Value>,
        viewer: Option<&str>,
        diagnostics: bool,
        legacy: bool,
    ) -> Result<Value, RpcError> {
        let mut options = ListOptions {
            diagnostics,
            ..ListOptions::default()
        };
        let Some(query) = params.get("query") else {
            let endpoints = self.list_rows(params, viewer, options).await?;
            return Ok(json!({"endpoints": endpoints}));
        };
        if params.get("contacts") == Some(&Value::Bool(true)) {
            return Err(RpcError::invalid_params(
                "query cannot be combined with contacts",
            ));
        }
        let tokens = search::validate_agent_query(query)?;
        let now = Some(now_ms());
        options.now = now;
        options.legacy = legacy;
        let rows = self.list_rows(params, viewer, options).await?;
        let mut result = search::search_agents(&rows, &tokens);
        if result["endpoints"].as_array().is_some_and(Vec::is_empty)
            && params.get("all") != Some(&Value::Bool(true))
        {
            let mut wider = params.clone();
            wider.insert("all".into(), Value::Bool(true));
            let probe = ListOptions {
                now,
                legacy,
                probe: Some(&tokens),
                ..ListOptions::default()
            };
            if !self.list_rows(&wider, viewer, probe).await?.is_empty() {
                result["more_in_all"] = json!(true);
            }
        }
        Ok(result)
    }

    pub(crate) async fn send_candidates(
        &self,
        sender: &str,
        address: &str,
        unverified: bool,
        legacy: bool,
    ) -> Result<Vec<AgentCandidate>, RpcError> {
        let Some(segment) = search::agent_target_segment(address, &self.federation.aliases) else {
            return Ok(Vec::new());
        };
        self.settle_listed().await?;
        let mut filters = Map::new();
        filters.insert("kind".into(), json!("agent"));
        let options = ListOptions {
            now: Some(now_ms()),
            legacy,
            sender_unverified: Some(unverified),
            ..ListOptions::default()
        };
        let rows = self.list_rows(&filters, Some(sender), options).await?;
        Ok(search::agent_candidates(&rows, segment))
    }

    async fn list_rows(
        &self,
        params: &Map<String, Value>,
        viewer: Option<&str>,
        options: ListOptions<'_>,
    ) -> Result<Vec<Value>, RpcError> {
        let now = || options.now.unwrap_or_else(now_ms);
        let complete = options.probe.is_none() && options.sender_unverified.is_none();
        let mut world = self.world().await?;
        if options.sender_unverified.is_some() {
            world.view_as(viewer, false);
        }
        let shown = viewer
            .filter(|_| complete)
            .and_then(|id| world.row(id))
            .map(|row| world.visible(row))
            .unwrap_or_default();
        let unverified = options
            .sender_unverified
            .unwrap_or_else(|| viewer.is_some_and(|id| world.is_human(id)));
        let sessions = self.listing_sessions();
        let peeker = match (complete, viewer) {
            (false, _) => None,
            (true, Some(id)) => self.by_id(id).await?,
            (true, None) => self.by_handle(HUMAN_HANDLE).await?,
        };
        let reader = peeker.as_ref().and_then(|r| text(r, "id"));
        let mut splits = HashSet::new();
        let notes = if options.diagnostics {
            self.wake_notes(
                &world,
                viewer,
                unverified,
                &sessions,
                reader.map(|id| (id, &mut splits)),
            )
            .await?
        } else {
            HashMap::new()
        };
        let viewer_is_human = peeker
            .as_ref()
            .is_some_and(|row| viewer.is_some() && text(row, "kind") == Some("human"));
        let all = params.get("all") == Some(&Value::Bool(true));
        let historic = params.get("historic") == Some(&Value::Bool(true));
        let rows = self.rows_by_id(&format!("SELECT id FROM endpoints WHERE kind != 'system' AND substr(handle,1,5) != 'gone:' AND substr(handle,1,6) != '_gone_' AND (remote IS NULL OR substr(remote,1,1) != '@') AND (? OR kind != 'agent' OR remote IS NOT NULL OR {ACTIVE_SQL} >= ?) ORDER BY created_at, id"), &[SqlValue::Int(i64::from(all)), SqlValue::Int(self.active_floor_at(historic, now()))]).await?;
        let mut endpoints = Vec::new();
        for row in rows {
            if ["harness", "kind"].iter().any(|k| {
                params
                    .get(*k)
                    .and_then(Value::as_str)
                    .is_some_and(|v| text(&row, k) != Some(v))
            }) {
                continue;
            }
            let active = [
                "created_at",
                "last_seen",
                "hook_seen",
                "last_received_at",
                "mail_at",
            ]
            .iter()
            .filter_map(|k| integer(&row, k))
            .max()
            .unwrap_or(0);
            let active = if text(&row, "remote").is_some() {
                crate::bridge::rows::remote_active(&row, &self.federation.observed)
            } else {
                active
            };
            if !all && text(&row, "kind") == Some("agent") {
                if active < now() - 86_400_000 {
                    continue;
                }
                if !historic
                    && self
                        .limits
                        .get("historicAfterS")
                        .is_some_and(|s| now() - active >= s as i64 * 1000)
                {
                    continue;
                }
            }
            if params
                .get("presence")
                .and_then(Value::as_str)
                .is_some_and(|v| {
                    let base = presence(&row, now());
                    match text(&row, "remote") {
                        Some(_) => v != crate::bridge::rows::remote_presence(&row, base),
                        None => v != base,
                    }
                })
            {
                continue;
            }
            if let Some(viewer) = viewer {
                let id = text(&row, "id").unwrap_or_default();
                if (id == viewer && options.sender_unverified.is_some())
                    || (id != viewer && !world.may_message(viewer, id, unverified, false))
                {
                    continue;
                }
            }
            let mut view = if complete {
                self.view_at(&row, options.now).await?
            } else {
                self.presence_view(&row, options.now).await?
            };
            if options.legacy {
                scp_core::address::legacy_addresses(&mut view["address"]);
            }
            if let Some(tokens) = options.probe {
                if search::tier(&view, tokens).is_some() {
                    endpoints.push(view);
                    break;
                }
                continue;
            }
            if !complete {
                endpoints.push(view);
                continue;
            }
            if viewer.is_some() {
                if text(&row, "parent_ep").is_some_and(|p| !shown.contains(p)) {
                    view["parent"] = Value::Null;
                } else if text(&row, "parent_ep").is_none() && text(&row, "kind") == Some("agent") {
                    view["parent"] = json!(self.linked_parent(&row, Some(&shown)).await?);
                }
            }
            if let Some(peeker) = &peeker
                && let Some(level) = text(&row, "peek")
                && crate::peek::may_peek_world(
                    &world,
                    peeker,
                    &row,
                    text(peeker, "kind") == Some("human") && !viewer_is_human,
                )
            {
                view["peekable"] = json!(level);
            }
            if matches!(view["presence"].as_str(), Some("online" | "idle"))
                && crate::reports::show_note(&row, &sessions)
            {
                view["hook_note"] = json!("no_hook_reported");
            }
            if let Some(note) = notes.get(text(&row, "id").unwrap_or_default())
                && (view["wake"].is_null() || matches!(note, WakeNote::Superseded))
            {
                note.show(&mut view);
            }
            if options.diagnostics
                && let Some(sender) = reader
                && let Some(note) = self
                    .delivery_note(
                        &row,
                        now(),
                        sender,
                        viewer.is_none(),
                        splits.contains(text(&row, "id").unwrap_or_default()),
                    )
                    .await?
            {
                view["delivery_note"] = json!(note);
            }
            endpoints.push(view);
        }
        Ok(endpoints)
    }
    pub async fn audit(
        &self,
        event: &str,
        endpoint: Option<&str>,
        reference: Option<&str>,
        detail: Value,
    ) -> Result<(), RpcError> {
        self.store
            .all(
                "INSERT INTO audit (at,event,endpoint,ref,detail) VALUES (?,?,?,?,?)",
                &[
                    SqlValue::Int(now_ms()),
                    SqlValue::Text(event.into()),
                    opt(endpoint),
                    opt(reference),
                    SqlValue::Text(detail.to_string()),
                ],
            )
            .await?;
        Ok(())
    }
    pub async fn touch(&self, id: &str) -> Result<(), RpcError> {
        let at = now_ms();
        if self.store.touch(id, at).await? {
            self.endpoints.seen(id, at).await;
        }
        Ok(())
    }
    pub async fn audit_log(
        &self,
        params: &Map<String, Value>,
        viewer: Option<&str>,
    ) -> Result<Value, RpcError> {
        let seen = match viewer {
            Some(viewer) => {
                let world = self.world().await?;
                let shown = world
                    .row(viewer)
                    .map(|row| world.visible(row))
                    .unwrap_or_default();
                Some((world, shown))
            }
            None => None,
        };
        let mut sql = "SELECT * FROM audit WHERE id > ?".to_owned();
        for (key, clause) in [
            ("scope", " AND substr(event,1,6) = 'scope_'"),
            ("judge", " AND substr(event,1,6) = 'judge_'"),
            ("peek", " AND event IN ('peek','peek_set')"),
        ] {
            if params.get(key) == Some(&Value::Bool(true)) {
                sql.push_str(clause);
            }
        }
        sql.push_str(if params.contains_key("since") {
            " ORDER BY id ASC LIMIT ?"
        } else {
            " ORDER BY id DESC LIMIT ?"
        });
        let mut rows = self
            .store
            .all(
                &sql,
                &[
                    SqlValue::Int(
                        params
                            .get("since")
                            .and_then(Value::as_i64)
                            .unwrap_or(0)
                            .max(0),
                    ),
                    SqlValue::Int(
                        params
                            .get("limit")
                            .and_then(Value::as_i64)
                            .unwrap_or(200)
                            .clamp(1, 1000),
                    ),
                ],
            )
            .await?;
        if !params.contains_key("since") {
            rows.reverse();
        }
        let entries = match &seen {
            Some(_) => self.all_topics().await?,
            None => Vec::new(),
        };
        let mut values = Vec::new();
        for row in rows {
            if let Some((world, shown)) = &seen {
                let listed = text(&row, "endpoint").is_some_and(|id| shown.contains(id));
                let detail = text(&row, "detail")
                    .and_then(|v| serde_json::from_str::<Value>(v).ok())
                    .unwrap_or(json!({}));
                let reference = text(&row, "ref").map_or(Value::Null, |v| json!(v));
                if !listed
                    || mentions_hidden(world, shown, &reference)
                    || mentions_hidden(world, shown, &detail)
                    || crate::topics::about_hidden(
                        world,
                        &entries,
                        viewer.unwrap_or_default(),
                        &detail,
                    )
                {
                    continue;
                }
            }
            let event = text(&row, "event");
            let mut detail = text(&row, "detail")
                .and_then(|v| serde_json::from_str::<Value>(v).ok())
                .unwrap_or(json!({}));
            if seen.is_some() && event.is_some_and(|e| e.starts_with("judge_")) {
                detail = judge_detail_for_agents(detail);
            }
            values.push(json!({"id":integer(&row,"id"),"at":integer(&row,"at").and_then(timestamp),"event":event,"endpoint":match text(&row,"endpoint") {Some(id)=>Some(self.address_of(id).await?),None=>None},"ref":text(&row,"ref"),"detail":detail}));
        }
        Ok(json!({"rows":values}))
    }
}

/// A judge row as anyone but the human at a terminal reads it: no free text, no redaction kinds.
pub(crate) fn judge_detail_for_agents(detail: Value) -> Value {
    let Value::Object(mut map) = detail else {
        return detail;
    };
    map.remove("reason");
    let n = map
        .remove("redacted")
        .and_then(|r| r.get("n").filter(|n| n.is_number()).cloned());
    if let Some(n) = n {
        map.insert("redacted".to_owned(), json!({ "n": n }));
    }
    Value::Object(map)
}

/// Whether a value names, as `local/<handle>` or `me/<handle>`, an endpoint outside `shown`.
fn mentions_hidden(world: &World, shown: &HashSet<String>, value: &Value) -> bool {
    match value {
        Value::String(text) => addresses_in(text).iter().any(|address| {
            let handle = address.split_once('/').map_or("", |(_, h)| h);
            let handle = if handle.is_empty() {
                HUMAN_HANDLE
            } else {
                handle
            };
            !world
                .by_handle(handle)
                .and_then(|row| text_of(row, "id"))
                .is_some_and(|id| shown.contains(id))
        }),
        Value::Array(values) => values.iter().any(|v| mentions_hidden(world, shown, v)),
        Value::Object(map) => map.values().any(|v| mentions_hidden(world, shown, v)),
        _ => false,
    }
}

fn address_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || "._/-".contains(c)
}

fn addresses_in(value: &str) -> Vec<&str> {
    let mut out = Vec::new();
    for user in ["local/", "me/"] {
        for (at, _) in value.match_indices(user) {
            if value[..at].chars().next_back().is_some_and(address_char) {
                continue;
            }
            let end = value[at..]
                .char_indices()
                .find(|(_, c)| !address_char(*c))
                .map_or(value.len(), |(i, _)| at + i);
            out.push(&value[at..end]);
        }
    }
    out
}

fn text_of<'a>(row: &'a Row, key: &str) -> Option<&'a str> {
    text(row, key)
}

impl Core {
    pub async fn list_for(
        &mut self,
        conn: ConnectionId,
        params: &Map<String, Value>,
    ) -> Result<Value, RpcError> {
        self.settle_listed().await?;
        self.list_for_settled(conn, params).await
    }

    pub(crate) async fn list_for_settled(
        &self,
        conn: ConnectionId,
        params: &Map<String, Value>,
    ) -> Result<Value, RpcError> {
        let viewer = self.viewer_of(conn);
        let legacy = self.offers.get(&conn).is_some_and(|offer| offer.legacy);
        self.list_rendered(params, viewer.as_deref(), true, legacy)
            .await
    }

    /// the writes a listing settles first: agents whose process exited end, and offline ones drop a stale status
    pub async fn settle_listed(&self) -> Result<(), RpcError> {
        self.end_exited().await?;
        self.settle_offline().await
    }

    /// the local agents' facts for the human, retired and in-process subagent rows aside
    pub async fn agents(&self, conn: ConnectionId) -> Result<Value, RpcError> {
        if !matches!(self.actor_of(conn)?, Actor::Human { .. }) {
            return Err(RpcError::new(
                ErrorCode::Unauthorized,
                "only the human lists the local agents' facts",
            ));
        }
        let now = now_ms();
        let live = crate::world::LIVE_HANDLE;
        let rows = self
            .rows_by_id(&format!("SELECT id FROM endpoints WHERE kind = 'agent' AND {live} AND remote IS NULL AND (session IS NULL OR substr(session,1,4) != 'sub:') ORDER BY handle"), &[])
            .await?;
        let all = self.endpoints.snapshot(self.store.as_ref()).await?.rows;
        let mut children = std::collections::HashMap::new();
        for row in self.store.all(&format!("SELECT parent_ep AS parent, COUNT(*) AS n FROM endpoints WHERE parent_ep IS NOT NULL AND {live} AND (session IS NULL OR substr(session,1,4) != 'sub:') GROUP BY parent_ep"), &[]).await? {
            if let (Some(parent), Some(n)) = (text(&row, "parent"), integer(&row, "n")) {
                children.insert(parent.to_owned(), n);
            }
        }
        let mut subagents = std::collections::HashMap::<String, i64>::new();
        for row in self.rows_by_id(&format!("SELECT id FROM endpoints WHERE kind = 'agent' AND parent_ep IS NOT NULL AND substr(session,1,4) = 'sub:' AND {live} AND (status_state IS NULL OR status_state != 'done')"), &[]).await? {
            let Some(parent) = text(&row, "parent_ep") else { continue };
            let root = match all.get(parent) {
                Some(root) => Some(root.clone()),
                None => self.by_id(parent).await?.map(Arc::new),
            };
            if current_subagent(&row, root.as_deref()) {
                *subagents.entry(parent.to_owned()).or_default() += 1;
            }
        }
        let handed_back: HashSet<String> = self
            .store
            .all("SELECT DISTINCT used_by FROM grants WHERE used_by IS NOT NULL AND handback IS NOT NULL", &[])
            .await?
            .iter()
            .filter_map(|row| text(row, "used_by").map(str::to_owned))
            .collect();
        let unread = self.unread_at().await?;
        let historic_after = self.limits.get("historicAfterS");
        let mut agents = Vec::with_capacity(rows.len());
        for row in &rows {
            let row = row.as_ref();
            let id = text(row, "id").unwrap_or_default();
            let parent = match text(row, "parent_ep") {
                Some(parent) => match all.get(parent) {
                    Some(parent) => Some(address(parent)),
                    None => self.by_id(parent).await?.as_ref().map(address),
                },
                None => text(row, "parent_addr").map(str::to_owned),
            };
            let at = |key: &str| integer(row, key).unwrap_or(0);
            let worked = at("created_at")
                .max(at("hook_seen"))
                .max(at("last_received_at"))
                .max(at("mail_at"));
            let active = worked.max(at("last_seen"));
            let unread_at = unread.get(id).copied();
            agents.push(json!({
                "id": id,
                "address": address(row),
                "handle": text(row, "handle"),
                "harness": text(row, "harness"),
                "cwd": text(row, "cwd"),
                "parent": parent,
                "children": children.get(id).copied().unwrap_or(0),
                "subagents": subagents.get(id).copied().unwrap_or(0),
                "harness_session": text(row, "harness_session"),
                "harness_origin": text(row, "harness_origin"),
                "surface": text(row, "surface"),
                "state": text(row, "status_state"),
                "presence": presence(row, now),
                "historic": historic_after.is_some_and(|s| now - active >= s as i64 * 1000),
                "worked_at": timestamp(worked),
                "mail_at": integer(row, "mail_at").and_then(timestamp),
                "connections": integer(row, "connections").unwrap_or(0),
                "hibernate": text(row, "hibernate"),
                "unread": unread_at.is_some(),
                "unread_at": unread_at.and_then(timestamp),
                "handed_back": handed_back.contains(id),
            }));
        }
        Ok(json!({"agents": agents}))
    }

    pub async fn log_for(
        &self,
        conn: ConnectionId,
        params: &Map<String, Value>,
    ) -> Result<Value, RpcError> {
        let viewer = self.viewer_of(conn);
        self.audit_log(params, viewer.as_deref()).await
    }

    /// The addresses `viewer` sees: those it may message or be messaged by, and itself.
    pub async fn visible_to(&self, viewer: &str) -> Result<HashSet<String>, RpcError> {
        let world = self.world().await?;
        let Some(row) = world.row(viewer) else {
            return Ok(HashSet::new());
        };
        Ok(world
            .visible(row)
            .iter()
            .filter_map(|id| world.row(id).map(address))
            .collect())
    }

    pub async fn snapshot_for(
        &mut self,
        conn: ConnectionId,
        params: &Map<String, Value>,
    ) -> Result<Value, RpcError> {
        let viewer = self.viewer_of(conn);
        self.snapshot(params, viewer.as_deref()).await
    }

    /// The fleet now: the listed endpoints, the latest activity, and unread mail of each endpoint the viewer may message.
    pub async fn snapshot(
        &mut self,
        params: &Map<String, Value>,
        viewer: Option<&str>,
    ) -> Result<Value, RpcError> {
        let viewer = viewer.map(str::to_owned);
        let mut filters = Map::new();
        for key in ["all", "historic"] {
            if params.get(key) == Some(&Value::Bool(true)) {
                filters.insert(key.into(), Value::Bool(true));
            }
        }
        self.settle_listed().await?;
        let endpoints =
            self.list_endpoints(&filters, viewer.as_deref()).await?["endpoints"].clone();
        let world = self.world().await?;
        let mut unread = Map::new();
        for row in self.store.all("SELECT endpoint, COUNT(*) AS n FROM deliveries WHERE acked_at IS NULL AND expires_at > ? GROUP BY endpoint", &[SqlValue::Int(now_ms())]).await? {
            let id = text(&row, "endpoint").unwrap_or_default();
            let Some(target) = world.row(id) else { continue };
            if text(target, "kind") == Some("system") || crate::world::is_gone(target) {
                continue;
            }
            if let Some(viewer) = viewer.as_deref()
                && id != viewer
                && !world.may_message(viewer, id, world.is_human(viewer), false)
            {
                continue;
            }
            unread.insert(address(target), json!(integer(&row, "n").unwrap_or(0)));
        }
        let among: Vec<String> = endpoints
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|v| v["id"].as_str().map(str::to_owned))
            .collect();
        let limit = params
            .get("activity")
            .and_then(Value::as_i64)
            .unwrap_or(50)
            .clamp(1, 1000);
        let activity = self.activity_among(&world, &among, limit).await?;
        Ok(
            json!({"endpoints": endpoints, "activity": activity, "unread": unread, "broker": self.broker_info()}),
        )
    }

    async fn activity_among(
        &self,
        world: &World,
        among: &[String],
        limit: i64,
    ) -> Result<Vec<Value>, RpcError> {
        if among.is_empty() {
            return Ok(Vec::new());
        }
        let marks = vec!["?"; among.len()].join(", ");
        let mut values: Vec<SqlValue> = among.iter().map(|id| SqlValue::Text(id.clone())).collect();
        values.push(SqlValue::Int(limit));
        let mut rows = self
            .store
            .all(
                &format!(
                    "SELECT * FROM activity WHERE endpoint IN ({marks}) ORDER BY id DESC LIMIT ?"
                ),
                &values,
            )
            .await?;
        rows.reverse();
        Ok(rows
            .iter()
            .map(|row| {
                let endpoint = text(row, "endpoint").unwrap_or_default();
                json!({"id": integer(row, "id"), "at": integer(row, "at").and_then(timestamp), "endpoint": world.row(endpoint).map_or_else(|| endpoint.to_owned(), address), "kind": text(row, "kind"), "tool": text(row, "tool"), "summary": text(row, "summary"), "agent": text(row, "agent")})
            })
            .collect())
    }

    /// The endpoints the viewer may message under its scope and the policy, with the rule that admits each.
    pub async fn peers(
        &mut self,
        conn: ConnectionId,
        params: &Map<String, Value>,
    ) -> Result<Value, RpcError> {
        let viewer = match self.viewer_of(conn) {
            Some(viewer) => viewer,
            None => self
                .connection(conn)?
                .endpoint
                .ok_or_else(RpcError::internal)?,
        };
        let me = self.must_endpoint(&viewer).await?;
        let unverified = text(&me, "kind") == Some("human") && !self.at_terminal(conn);
        let historic = params.get("all") == Some(&Value::Bool(true))
            || params.get("historic") == Some(&Value::Bool(true));
        let mut world = self.world().await?;
        let notes = self
            .wake_notes(
                &world,
                Some(&viewer),
                unverified,
                &self.listing_sessions(),
                None,
            )
            .await?;
        world.view_as(Some(&viewer), true);
        let mut peers = Vec::new();
        for row in world.listed() {
            let id = text(row, "id").unwrap_or_default();
            if id == viewer || !world.may_message(&viewer, id, unverified, false) {
                continue;
            }
            let view = self.view(row).await?;
            if !historic && view.get("historic") == Some(&Value::Bool(true)) {
                continue;
            }
            let decision = world.decide(&viewer, id, false, unverified, false);
            let reason = match &decision.admitted {
                None => decision.reasons.join("; "),
                Some(admitted) => {
                    let (Some(peer), Some(mine)) = (world.subject(id), world.subject(&viewer))
                    else {
                        return Err(RpcError::internal());
                    };
                    let list = if admitted.is_empty() {
                        "open".to_owned()
                    } else {
                        admitted.join(", ")
                    };
                    format!("{} ({list})", scp_core::scope::relation_text(peer, mine))
                }
            };
            let mut peer = json!({"address": view["address"], "kind": view["kind"], "presence": view["presence"], "title": view["title"], "status": view["status"], "reason": reason});
            if let Some(level) = text(row, "peek").filter(|_| {
                crate::peek::may_peek_world(
                    &world,
                    &me,
                    row,
                    text(&me, "kind") == Some("human") && !unverified,
                )
            }) {
                peer["peekable"] = json!(level);
            }
            if view.get("historic") == Some(&Value::Bool(true)) {
                peer["historic"] = json!(true);
            }
            if view["wake"].is_null()
                && let Some(note) = notes.get(id)
            {
                note.show(&mut peer);
            }
            peers.push(peer);
        }
        Ok(json!({"peers": peers}))
    }

    /// Whether `from` may message `to` and why; an agent asks only about pairs it holds or has authority over, each side one it sees.
    pub async fn why(&self, actor: &Actor, from: &str, to: &str) -> Result<Value, RpcError> {
        let me = self.actor_endpoint(actor).await?;
        let (a, b) = (self.lookup(from).await?, self.lookup(to).await?);
        let me_id = text(&me, "id").unwrap_or_default().to_owned();
        let (a_id, b_id) = (
            text(&a, "id").unwrap_or_default(),
            text(&b, "id").unwrap_or_default(),
        );
        let mut world = self.world().await?;
        if text(&me, "kind") == Some("agent") {
            let mine = |id: &str| id == me_id || world.authority(&me_id, id);
            let hidden = [a_id, b_id]
                .iter()
                .position(|id| !mine(id) && !world.sees(&me_id, id));
            if hidden.is_some() || !(mine(a_id) || mine(b_id)) {
                return Err(not_found(if hidden == Some(1) { to } else { from }));
            }
            world.view_as(Some(&me_id), true);
        } else if !actor.at_terminal()
            && let Some(hidden) = [a_id, b_id]
                .iter()
                .position(|id| *id != me_id && !world.may_message(&me_id, id, true, false))
        {
            return Err(not_found(if hidden == 0 { from } else { to }));
        }
        let decision = world.decide(a_id, b_id, false, false, false);
        let policy = world.policy_refusal(a_id, b_id);
        let limits = self.pair_state(a_id, b_id, now_ms()).await?;
        let mut reasons = decision.reasons.clone();
        reasons.extend(policy.clone());
        reasons.extend(limits.lines);
        let mut result = json!({"allowed": decision.allowed && policy.is_none() && !limits.held, "reasons": reasons});
        if let Some(pair) = limits.pair {
            result["pair"] = serde_json::to_value(pair).map_err(|_| RpcError::internal())?;
        }
        Ok(result)
    }
}

pub fn opt(value: Option<&str>) -> SqlValue {
    value.map_or(SqlValue::Null, |v| SqlValue::Text(v.into()))
}
pub fn not_found(value: &str) -> RpcError {
    RpcError::new(ErrorCode::NotFound, format!("no endpoint {value}"))
}

impl Core {
    /// an agent endpoint left offline drops a working or waiting status, which no one is left to keep current
    pub async fn settle_offline(&self) -> Result<(), RpcError> {
        let now = now_ms();
        for row in self.store.all("SELECT * FROM endpoints WHERE kind = 'agent' AND connections = 0 AND remote IS NULL AND status_state IN ('working', 'waiting')", &[]).await? {
            if presence(&row, now) == "offline" {
                self.store
                    .all(
                        "UPDATE endpoints SET status_state = NULL, status_note = NULL WHERE id = ?",
                        &[opt(text(&row, "id"))],
                    )
                    .await?;
            }
        }
        Ok(())
    }
}

enum WakeNote {
    Split(Option<String>),
    NoTool,
    Superseded,
}

impl WakeNote {
    fn show(&self, view: &mut Value) {
        match self {
            Self::Split(address) => {
                view["wake_note"] = json!("split");
                if let Some(address) = address {
                    view["wake_on"] = json!(address);
                }
            }
            Self::NoTool => view["wake_note"] = json!("no_tool_surface"),
            Self::Superseded => view["wake"] = Value::Null,
        }
    }
}

fn mcp_wake(row: &Row) -> bool {
    matches!(text(row, "wake"), Some("channels" | "claude-inbox"))
}

fn discovery_hook(row: &Row) -> bool {
    integer(row, "hook_seen").is_some()
        && integer(row, "wakers").unwrap_or(0) == 0
        && (crate::wake::wake_of(row).is_none()
            || (integer(row, "connections").unwrap_or(0) == 0
                && text(row, "token_hash").is_some()
                && text(row, "harness_session").is_none()
                && text(row, "surface").is_none()
                && mcp_wake(row)))
}

fn verified_process_without_session_id(
    row: &Row,
    sessions: &crate::state::SurfaceSessions,
    observed: &scp_mcp::ps::start_key::Observation,
) -> bool {
    let id = text(row, "id").unwrap_or_default();
    crate::identity::session_key(row) == text(row, "process")
        && !sessions.draining.contains(id)
        && !sessions.ids.contains_key(id)
        && text(row, "harness_session").is_none()
        && text(row, "surface").is_none()
        && crate::identity::verified_process(row, observed, false)
}

impl Core {
    fn listing_sessions(&self) -> std::borrow::Cow<'_, SurfaceSessions> {
        self.state
            .frozen_sessions
            .as_ref()
            .map(std::borrow::Cow::Borrowed)
            .unwrap_or_else(|| std::borrow::Cow::Owned(self.state.surface_sessions()))
    }

    async fn delivery_note(
        &self,
        row: &Row,
        now: i64,
        sender: &str,
        terminal: bool,
        split: bool,
    ) -> Result<Option<&'static str>, RpcError> {
        if !Self::is_local_row(row)
            || text(row, "kind") != Some("agent")
            || crate::world::is_gone(row)
            || integer(row, "connections") != Some(0)
            || ["wake_ticket", "wake_tickets", "hold_ref"]
                .iter()
                .any(|key| text(row, key).is_some())
            || Self::has_push(row, Self::wake_declined(row, sender))
            || (text(row, "status_state") == Some("done")
                && self
                    .root_wake(row, now)
                    .await?
                    .is_some_and(|wake| wake.connected))
        {
            return Ok(None);
        }
        let since = integer(row, "hook_owned")
            .unwrap_or(self.started)
            .max(integer(row, "created_at").unwrap_or(now))
            .max(integer(row, "reset_at").unwrap_or(0));
        if terminal
            && text(row, "hibernate").is_none()
            && since < now - 3_600_000
            && let Some(process) = text(row, "process")
            && let Some(pid) = scp_mcp::ps::start_key::full_pid(process)
            && !self
                .store
                .all(
                    "SELECT 1 FROM deliveries WHERE endpoint = ? AND acked_at IS NULL AND expires_at > ? LIMIT 1",
                    &[opt(text(row, "id")), SqlValue::Int(now)],
                )
                .await?
                .is_empty()
            && let Some(o) = crate::procs::observe(pid)
            && scp_mcp::ps::start_key::canonical(
                scp_mcp::ps::start_key::HOST,
                process,
                text(row, "process_key"),
                Some(&o),
                false,
            )
            .is_some()
        {
            return Ok(Some("unattended"));
        }
        if integer(row, "hook_seen").is_some_and(|seen| seen >= now - HOOK_IDLE_MS)
            && text(row, "status_state") != Some("done")
            && !Self::mid_turn(row, now)
        {
            for wait in self
                .state
                .waiting_calls(text(row, "id").unwrap_or_default())
            {
                let WaitingCall::Hook { hook, stop } = wait else {
                    return Ok(None);
                };
                if self.would_hold(row, &hook).await
                    && (!stop || self.stop_shows(row, None, now).await?)
                {
                    return Ok(None);
                }
            }
            return Ok(Some(if split { "possible_split" } else { "no_push" }));
        }
        Ok(None)
    }

    async fn wake_notes(
        &self,
        world: &World,
        viewer: Option<&str>,
        unverified: bool,
        sessions: &SurfaceSessions,
        mut splits: Option<(&str, &mut HashSet<String>)>,
    ) -> Result<HashMap<String, WakeNote>, RpcError> {
        use crate::identity::{
            plausible_start, session_candidate, session_key, session_pair, tool_holder,
        };
        use scp_mcp::ps::start_key::{self, HOST};

        let mut notes = HashMap::new();
        let mut processes = HashMap::<&str, Vec<&Row>>::new();
        let mut by_pid = HashMap::<u32, Vec<&Row>>::new();
        let mut bound = HashMap::<u32, Vec<(&str, &str)>>::new();
        let mut remembered = HashMap::<u32, Vec<(&str, &str)>>::new();
        let mut observations = HashMap::new();
        let mut holders = HashMap::<&str, Vec<&str>>::new();
        let mut tools = HashSet::<&str>::new();
        let mut hooks = Vec::new();
        for row in world.listed() {
            if splits.is_some()
                && Core::is_local_row(row)
                && text(row, "kind") == Some("agent")
                && let Some(key) = text(row, "session_key")
                && Some(key) != text(row, "session")
                && let Some(pid) = start_key::full_pid(key)
            {
                remembered
                    .entry(pid)
                    .or_default()
                    .push((key, text(row, "id").unwrap_or_default()));
            }
            if let Some(key) = text(row, "session") {
                if Core::is_local_row(row)
                    && text(row, "kind") == Some("agent")
                    && let Some(pid) = start_key::full_pid(key)
                    && start_key::recognized(HOST, key)
                {
                    bound
                        .entry(pid)
                        .or_default()
                        .push((key, text(row, "id").unwrap_or_default()));
                }
                holders
                    .entry(key)
                    .or_default()
                    .push(text(row, "id").unwrap_or_default());
            }
            if !session_candidate(row) {
                continue;
            }
            if let Some(p) = text(row, "process").filter(|p| crate::claims::process_key(p, true)) {
                processes.entry(p).or_default().push(row);
                if let Some(pid) = start_key::full_pid(p)
                    && start_key::recognized(HOST, p)
                {
                    by_pid.entry(pid).or_default().push(row);
                }
            }
            if tool_holder(row) {
                tools.extend(
                    [text(row, "session"), text(row, "session_key")]
                        .into_iter()
                        .flatten(),
                );
            }
            if discovery_hook(row) {
                hooks.push(row);
            }
        }
        let mut tree = None;
        for hook in hooks {
            let Some(key) = session_key(hook) else {
                continue;
            };
            let id = text(hook, "id").unwrap_or_default();
            let cohort = processes
                .get(text(hook, "process").unwrap_or_default())
                .map(Vec::as_slice)
                .unwrap_or_default();
            let mut held = holders
                .get(key)
                .into_iter()
                .flatten()
                .copied()
                .filter(|other| *other != id);
            let no_tool = !tool_holder(hook)
                && !tools.contains(key)
                && holders
                    .get(key)
                    .into_iter()
                    .flatten()
                    .all(|other| *other == id);
            let pair = if cohort.len() > 1 {
                session_pair(cohort, sessions, None, None, &[], None)
            } else if let Some(p) = text(hook, "process")
                && let Some(pid) = start_key::full_pid(p).filter(|_| start_key::recognized(HOST, p))
                && let Some(candidates) = by_pid.get(&pid)
                && (candidates.len() > 1
                    || bound
                        .get(&pid)
                        .is_some_and(|ids| ids.iter().any(|(_, other)| *other != id)))
            {
                let Some(o) = observations
                    .entry(pid)
                    .or_insert_with(|| crate::procs::observe(pid))
                    .as_ref()
                else {
                    continue;
                };
                let mut possible: Vec<_> = candidates
                    .iter()
                    .copied()
                    .filter(|r| text(r, "process").is_some_and(|p| plausible_start(p, Some(o))))
                    .collect();
                let mut occupied = bound
                    .get(&pid)
                    .into_iter()
                    .flatten()
                    .filter(|(k, other)| *other != id && plausible_start(k, Some(o)));
                let Some(other) = possible.iter().find(|r| text(r, "id") != Some(id)) else {
                    if no_tool && occupied.next().is_none() {
                        notes.insert(id.to_owned(), WakeNote::NoTool);
                    }
                    continue;
                };
                if let Some((reader, split_ids)) = splits.as_mut()
                    && possible.len() == 2
                    && possible.iter().any(|r| text(r, "id") == Some(id))
                    && mcp_wake(other)
                    && let Some(pair) = crate::identity::possible_split(hook, other, sessions, o)
                    && occupied.clone().all(|(_, holder)| pair.includes(holder))
                    && remembered
                        .get(&pid)
                        .into_iter()
                        .flatten()
                        .all(|(key, holder)| {
                            pair.includes(holder) || !plausible_start(key, Some(o))
                        })
                {
                    if tree.is_none() {
                        tree = Some(self.session_tree(world).await?);
                    }
                    if tree
                        .as_ref()
                        .is_some_and(|t| t.project(world, &pair).is_some())
                        && world.may_message(reader, id, unverified, false)
                        && world.may_message(reader, &pair.tool, unverified, false)
                    {
                        split_ids.insert(id.to_owned());
                    }
                }
                // Without session ids, report each literal binding's own MCP surface.
                if possible.len() == 2
                    && possible.iter().any(|r| text(r, "id") == Some(id))
                    && tool_holder(other)
                    && possible
                        .iter()
                        .all(|row| verified_process_without_session_id(row, sessions, o))
                {
                    if occupied.any(|(_, holder)| Some(*holder) != text(other, "id")) {
                        continue;
                    }
                    if no_tool {
                        notes.insert(id.to_owned(), WakeNote::NoTool);
                    }
                    if mcp_wake(hook)
                        && integer(other, "connections").unwrap_or(0) > 0
                        && integer(other, "wakers").unwrap_or(0) > 0
                        && mcp_wake(other)
                    {
                        notes.insert(id.to_owned(), WakeNote::Superseded);
                    }
                    continue;
                }
                // A veto can leave the hook with a separate token. Discount it only for discovery.
                let mut projected;
                if tool_holder(hook)
                    && let Some(slot) = possible.iter_mut().find(|r| text(r, "id") == Some(id))
                {
                    projected = hook.clone();
                    projected.insert("token_hash".into(), SqlValue::Null);
                    projected.insert("connections".into(), SqlValue::Int(0));
                    *slot = &projected;
                }
                session_pair(&possible, sessions, None, None, &[], Some(o))
                    .filter(|pair| occupied.all(|(_, other)| pair.includes(other)))
            } else {
                if no_tool {
                    notes.insert(id.to_owned(), WakeNote::NoTool);
                }
                continue;
            };
            let Some(pair) = pair else {
                continue;
            };
            let Some(tool) = world.row(&pair.tool) else {
                continue;
            };
            if pair.hook != id
                || held.any(|other| other != pair.tool)
                || integer(tool, "connections").unwrap_or(0) == 0
                || integer(tool, "wakers").unwrap_or(0) == 0
                || crate::wake::wake_of(tool).is_none()
            {
                continue;
            }
            if tree.is_none() {
                tree = Some(self.session_tree(world).await?);
            }
            if tree
                .as_ref()
                .is_none_or(|t| t.project(world, &pair).is_none())
            {
                continue;
            }
            let visible = viewer.is_none_or(|v| {
                v == pair.tool || world.may_message(v, &pair.tool, unverified, false)
            });
            notes.insert(
                id.to_owned(),
                WakeNote::Split(visible.then(|| address(tool))),
            );
        }
        Ok(notes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_addresses_follow_handles() {
        for (kind, handle, expected) in [
            ("human", "_human", "local/"),
            ("system", "_relay", "local/relay"),
            ("agent", "worker", "local/worker"),
            ("human", "_gone_ep_old", "local/_gone_ep_old"),
        ] {
            let row = Row::from([
                ("kind".into(), opt(Some(kind))),
                ("handle".into(), opt(Some(handle))),
            ]);
            assert_eq!(address(&row), expected);
        }
    }

    #[tokio::test]
    async fn human_viewers_ignore_retired_mirrors_and_rendered_addresses() -> Result<(), RpcError> {
        use crate::endpoints::tests::fixture;
        use crate::state::Mode;
        use crate::store::Engine;

        let mut core = fixture().await?;
        let human = core.human_id().await?.expect("local human");
        let views = json!([{"address":"local/","kind":"human","presence":"online"}]);
        let mut retired = Vec::new();
        for i in 0..8 {
            let machine = format!("old{i}");
            Box::pin(core.mirror(&machine, &views, true)).await?;
            retired.push(core.remote_endpoint(&machine, "").await?);
            assert_eq!(Box::pin(core.drop_machine(&machine)).await?, 1);
        }
        let paths = core.paths.clone();
        let dir = paths.dir.clone();
        drop(core);
        let mut core = Core::new(
            Engine::Sqlite.open(&paths.database)?,
            Default::default(),
            paths,
            dir.join("policy.json"),
        )
        .await?;
        assert_eq!(core.state.addresses[&human], "local/");
        for id in retired {
            assert_eq!(core.state.addresses[&id], format!("local/_gone_{id}"));
        }
        core.state.addresses.remove(&human);
        let script = core.state.connect();
        core.state
            .bind(script, Some(human.clone()), Mode::Human { tty: false });
        let observer = core.state.connect();
        core.state.bind(observer, None, Mode::Observer);
        for conn in [script, observer] {
            assert_eq!(core.viewer_of(conn).as_deref(), Some(human.as_str()));
            let reader = core.replica(conn).await?.expect("reader");
            assert_eq!(reader.viewer_of(conn).as_deref(), Some(human.as_str()));
        }
        drop(core);
        tokio::fs::remove_dir_all(dir).await.expect("cleanup");
        Ok(())
    }

    #[tokio::test]
    async fn only_hook_waits_require_the_holder_and_stops_need_workers() -> Result<(), RpcError> {
        use crate::endpoints::tests::fixture;
        use crate::state::{MailWait, Mode};

        let mut core = fixture().await?;
        let now = now_ms();
        let holder = format!("pid:{}:holder", std::process::id());
        core.store
            .all(
                "UPDATE endpoints SET process = ?, hook_seen = ? WHERE id = 'worker'",
                &[opt(Some(&holder)), SqlValue::Int(now)],
            )
            .await?;
        let worker = core.must_endpoint("worker").await?;
        let conn = core.state.connect();
        core.state
            .bind(conn, Some("worker".into()), Mode::Transient);
        let caller = core.state.connections.get_mut(&conn).unwrap();
        caller.process = Some("pid:1:other".into());
        let params = json!({"to":"worker","body":"check"});
        let params = params.as_object().unwrap();
        let inbox = core.state.mail_waiter("worker", conn, MailWait::Inbox(0));
        let sent = core
            .send_message("parent", params, Default::default())
            .await?;
        assert_eq!(sent["deliveries"][0]["state"], "running");
        assert!(sent["deliveries"][0].get("reach").is_none());
        assert_eq!(
            core.delivery_note(&worker, now, "parent", false, false)
                .await?,
            None
        );
        drop(inbox);
        let reply = core
            .state
            .mail_waiter("worker", conn, MailWait::Reply("r".into()));
        assert_eq!(
            core.delivery_note(&worker, now, "parent", false, false)
                .await?,
            None
        );
        drop(reply);
        core.state.connections.get_mut(&conn).unwrap().process = Some(holder);
        let _stop = core.state.mail_waiter("worker", conn, MailWait::Stop);
        assert!(core.pushes_left(&worker) > 0);
        let sent = core
            .send_message("parent", params, Default::default())
            .await?;
        assert_eq!(sent["deliveries"][0]["reach"], "prompt");
        assert_eq!(
            core.delivery_note(&worker, now, "parent", false, false)
                .await?,
            Some("no_push")
        );
        let dir = core.paths.dir.clone();
        drop(core);
        tokio::fs::remove_dir_all(dir).await.expect("cleanup");
        Ok(())
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[tokio::test]
    async fn unattended_requires_life_and_unread_mail() -> Result<(), RpcError> {
        use crate::endpoints::tests::{fixture, terminal};
        use scp_mcp::ps::start_key::{Observation, linux_key};

        let mut core = fixture().await?;
        let conn = terminal(&mut core);
        let now = now_ms();
        let key = if cfg!(target_os = "linux") {
            linux_key(42, 1, 2)
        } else {
            "pid:42:u1704067200".to_owned()
        };
        core.store
            .all(
                "UPDATE endpoints SET process = ?, hook_owned = ?, hook_seen = ?, last_seen = ? WHERE id = 'worker'",
                &[
                    opt(Some(&key)),
                    SqlValue::Int(now - 3_600_000),
                    SqlValue::Int(now),
                    SqlValue::Int(now),
                ],
            )
            .await?;
        core.store
            .all(
                "INSERT INTO deliveries (message_id, endpoint, expires_at, injected_at) VALUES ('m', 'worker', ?, ?)",
                &[SqlValue::Int(now + 60_000), SqlValue::Int(now)],
            )
            .await?;
        let worker = core.must_endpoint("worker").await?;
        let observe = move |pid| {
            Some(Observation {
                pid,
                key: key.clone(),
                seconds: 1_704_067_200,
            })
        };
        crate::procs::with_observer(observe, async {
            assert_eq!(
                core.delivery_note(&worker, now, "human", true, true)
                    .await?,
                Some("possible_split")
            );
            assert_eq!(
                core.delivery_note(&worker, now + 1, "human", true, true)
                    .await?,
                Some("unattended")
            );
            assert_eq!(
                core.delivery_note(&worker, now + 1, "parent", false, false)
                    .await?,
                Some("no_push")
            );
            assert_eq!(
                core.delivery_note(&worker, now + 60_000, "human", true, false)
                    .await?,
                Some("no_push")
            );
            core.store
                .all(
                    "UPDATE endpoints SET hook_owned = hook_owned - 1 WHERE id = 'worker'",
                    &[],
                )
                .await?;
            let listing = core.read_listing(conn, "list", &Map::new()).await?;
            assert!(
                listing["endpoints"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|e| e["id"] == "worker" && e["delivery_note"] == "unattended")
            );
            core.store
                .all("UPDATE deliveries SET acked_at = 1", &[])
                .await?;
            assert_eq!(
                core.delivery_note(&worker, now + 1, "human", true, false)
                    .await?,
                Some("no_push")
            );
            let mut grace = worker.clone();
            grace.insert("wake".into(), opt(Some("channels")));
            grace.insert("waker_left".into(), SqlValue::Int(now));
            grace.insert("hook_seen".into(), SqlValue::Int(now - HOOK_IDLE_MS - 1));
            assert_eq!(
                core.delivery_note(&grace, now, "human", true, false)
                    .await?,
                None
            );
            Ok::<_, RpcError>(())
        })
        .await?;
        let dir = core.paths.dir.clone();
        drop(core);
        tokio::fs::remove_dir_all(dir).await.expect("cleanup");
        Ok(())
    }

    #[tokio::test]
    async fn wake_notes_respect_the_viewer() {
        use crate::state::Mode;
        use crate::store::{Storage, sqlite::SqliteStore};
        let dir = std::env::temp_dir().join(format!("scp-wake-{:016x}", rand::random::<u64>()));
        tokio::fs::create_dir(&dir).await.expect("dir");
        let paths = crate::paths::Paths::new(dir.clone());
        let store = Arc::new(SqliteStore::open(&paths.database).expect("store"));
        let mut core = Core::new(
            store.clone(),
            Default::default(),
            paths,
            dir.join("policy.json"),
        )
        .await
        .expect("core");
        let now = now_ms();
        let process = format!("pid:{}:session", std::process::id());
        store.all("INSERT INTO endpoints (id,handle,kind,harness,process,session,hook_seen,token_hash,connections,wakers,wake,created_at)
            VALUES ('a','tool','agent','claude-code',?,NULL,NULL,'opaque',1,1,'claude-inbox',?),
            ('b','coordinator','agent','claude-code',?,'key',?,NULL,0,0,NULL,?),
            ('c','lone','agent','claude-code',NULL,'standalone',?,NULL,0,0,NULL,?)",
            &[opt(Some(&process)),SqlValue::Int(now),opt(Some(&process)),SqlValue::Int(now),SqlValue::Int(now),SqlValue::Int(now),SqlValue::Int(now)]).await.expect("rows");
        let terminal = core.state.connect();
        let unverified = core.state.connect();
        let human = core.human_id().await.expect("human");
        core.state
            .bind(terminal, human.clone(), Mode::Human { tty: true });
        core.state
            .bind(unverified, human, Mode::Human { tty: false });
        let tool = core.state.connect();
        core.state.bind(tool, Some("a".into()), Mode::Agent);
        let empty = Map::new();
        let find = |listing: &Value, field: &str, address: &str| {
            listing[field]
                .as_array()
                .expect("rows")
                .iter()
                .find(|r| r["address"] == address)
                .expect("shown")
                .clone()
        };
        for (method, field) in [("list", "endpoints"), ("peers", "peers")] {
            let listing = core
                .read_listing(terminal, method, &empty)
                .await
                .expect("listing");
            let mut hook = find(&listing, field, "local/coordinator");
            assert_eq!(hook["wake_note"], "split");
            assert_eq!(hook["wake_on"], "local/tool");
            if method == "peers" {
                assert!(hook["reason"].is_string());
            } else {
                assert!(hook["wake"].is_null());
            }
            assert_eq!(
                find(&listing, field, "local/lone")["wake_note"],
                "no_tool_surface"
            );
            scp_core::address::legacy_addresses(&mut hook);
            assert_eq!(hook["wake_on"], "me/tool");
            let mut replica = core.replica(terminal).await.expect("pin").expect("reader");
            let pinned = replica
                .read_listing(terminal, method, &empty)
                .await
                .expect("pinned");
            assert_eq!(
                find(&pinned, field, "local/coordinator")["wake_on"],
                "local/tool"
            );
        }
        core.state.connections.get_mut(&tool).expect("tool").ended = true;
        let mut replica = core.replica(terminal).await.expect("pin").expect("reader");
        core.state.connections.get_mut(&tool).expect("tool").ended = false;
        for (method, field) in [("list", "endpoints"), ("peers", "peers")] {
            let listing = replica
                .read_listing(terminal, method, &empty)
                .await
                .expect("pinned drain");
            let hook = find(&listing, field, "local/coordinator");
            assert!(hook.get("wake_note").is_none());
            assert!(hook.get("wake_on").is_none());
        }
        drop(replica);
        let snapshot = core.snapshot(&empty, None).await.expect("snapshot");
        assert!(!snapshot.to_string().contains("wake_note"));
        core.rules_set(
            tool,
            json!({"in":["tree:children"]}).as_object().expect("params"),
        )
        .await
        .expect("hide");
        for (method, field) in [("list", "endpoints"), ("peers", "peers")] {
            let listing = core
                .read_listing(unverified, method, &empty)
                .await
                .expect("restricted");
            let hook = find(&listing, field, "local/coordinator");
            assert_eq!(hook["wake_note"], "split");
            assert!(hook.get("wake_on").is_none());
        }
        store
            .all(
                "UPDATE endpoints SET surface = 'different' WHERE id = 'a'",
                &[],
            )
            .await
            .expect("stored id");
        core.state
            .connections
            .get_mut(&tool)
            .expect("tool")
            .harness_session = Some("current".into());
        let mut replica = core.replica(terminal).await.expect("pin").expect("reader");
        let pinned = replica
            .read_listing(terminal, "list", &empty)
            .await
            .expect("pinned");
        assert!(
            find(&pinned, "endpoints", "local/coordinator")
                .get("wake_note")
                .is_none()
        );
        drop(replica);
        for sql in [
            "UPDATE endpoints SET surface = NULL,wakers = 0,waker_left = created_at WHERE id = 'a'",
            "UPDATE endpoints SET wakers = 1,connections = 0 WHERE id = 'a'",
            "UPDATE endpoints SET connections = 1,wake = NULL WHERE id = 'a'",
            "UPDATE endpoints SET wake = 'claude-inbox' WHERE id = 'a'",
        ] {
            store.all(sql, &[]).await.expect("update");
            if sql.contains("claude-inbox") {
                store
                    .all(
                        "UPDATE endpoints SET process = ? WHERE id = 'c'",
                        &[opt(Some(&process))],
                    )
                    .await
                    .expect("ambiguous");
            }
            let listing = core
                .read_listing(terminal, "list", &empty)
                .await
                .expect("listing");
            assert!(
                find(&listing, "endpoints", "local/coordinator")
                    .get("wake_note")
                    .is_none()
            );
        }
        store.all("UPDATE endpoints SET hibernate = 'provider',wake_note = 'wake_failed: offline' WHERE id = 'c'",&[]).await.expect("failure");
        let listing = core
            .read_listing(terminal, "list", &empty)
            .await
            .expect("listing");
        let lone = find(&listing, "endpoints", "local/lone");
        assert_eq!(lone["wake_failed"], "offline");
        assert!(lone.get("wake_note").is_none());
        drop(core);
        drop(store);
        tokio::fs::remove_dir_all(dir).await.expect("cleanup");
    }

    #[test]
    fn judge_rows_for_agents_drop_the_reason_and_redaction_kinds() {
        let detail = json!({"verdict":"redact","reason":"note","redacted":{"n":2,"kinds":["pii"]},"to":["local/b"]});
        assert_eq!(
            judge_detail_for_agents(detail),
            json!({"verdict":"redact","redacted":{"n":2},"to":["local/b"]})
        );
        assert_eq!(
            judge_detail_for_agents(json!({"reason":"x","redacted":{"kinds":[]}})),
            json!({})
        );
    }
}
