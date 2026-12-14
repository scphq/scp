use std::path::PathBuf;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use scp_core::protocol::{BROKER_CAPABILITIES, ErrorCode, PROTOCOL};
use serde_json::{Map, Value, json};
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;
use tokio::sync::{Mutex, OwnedMutexGuard};

use crate::paths::Paths;
use crate::procs::Procs;
use crate::proto::{Limits, PREAMBLE, RpcError};
use crate::state::{ConnectionId, Mode, State};
use crate::store::{Row, SqlValue, Storage};

pub type SharedCore = Arc<Mutex<Core>>;

pub struct Core {
    pub store: Arc<dyn Storage>,
    pub endpoints: crate::endpoints::Endpoints,
    pub limits: Limits,
    pub policy: Option<Value>,
    pub procs: Procs,
    pub state: State,
    pub paths: Paths,
    pub policy_file: PathBuf,
    pub policy_error: Option<String>,
    pub judge: crate::judge::JudgeGate,
    pub policy_text: Option<Option<String>>,
    pub policy_binds: std::collections::HashMap<String, String>,
    pub noise: std::sync::Mutex<std::collections::HashMap<String, i64>>,
    pub federation: crate::bridge::Federation,
    pub wakers: crate::wake::Wakers,
    pub runners: Arc<crate::runners::Service>,
    pub runner_job: Option<crate::runners::Job>,
    pub hub_job: Option<crate::bridge::HubJob>,
    /// the subscribers the publish being judged would reach when its first round read them; kept across its rounds
    pub(crate) audience: Option<std::collections::HashSet<String>>,
    pub obj: crate::objectives::Obj,
    /// the broker renders hooks, so it serves operators and permission prompts (SPEC 6.13); set before it serves, without the lock
    pub approvals: Arc<std::sync::atomic::AtomicBool>,
}

impl Core {
    pub async fn new(
        store: Arc<dyn Storage>,
        limits: Limits,
        paths: Paths,
        policy_file: PathBuf,
    ) -> Result<Self, RpcError> {
        crate::store::schema::migrate(store.as_ref(), now_ms()).await?;
        store
            .all(
                "UPDATE judge_holds SET state = 'held' WHERE state = 'releasing'",
                &[],
            )
            .await?;
        store
            .all("UPDATE endpoints SET connections = 0, hook_seen = CASE WHEN kind = 'agent' AND hook_ended IS NULL AND remote IS NULL THEN MAX(COALESCE(hook_seen,0), ?) ELSE hook_seen END WHERE connections > 0", &[SqlValue::Int(now_ms()-1_740_000)])
            .await?;
        store
            .all(
                "UPDATE endpoints SET wakers = 0, waker_left = ? WHERE wakers > 0",
                &[SqlValue::Int(now_ms())],
            )
            .await?;
        let endpoints = crate::endpoints::Endpoints::track(store.as_ref()).await;
        let mut state = State::default();
        for (id, row) in endpoints.snapshot(store.as_ref()).await?.rows.iter() {
            state.presence.insert(id.clone(), 0);
            state
                .addresses
                .insert(id.clone(), crate::views::address(row));
        }
        let judge = crate::judge::JudgeGate::new(
            [
                "pairPerMinute",
                "pairPerHour",
                "treePerMinute",
                "treePerHour",
            ]
            .map(|key| limits.get(key)),
        );
        let wakers = crate::wake::Wakers::new(
            policy_file.parent().map_or_else(
                || PathBuf::from("wakers.json"),
                |dir| dir.join("wakers.json"),
            ),
            crate::wake::Wakers::builtin(),
        );
        let runners = Arc::new(crate::runners::Service::from_env(&policy_file));
        let obj = crate::objectives::Obj::new(store.clone(), paths.dir.clone());
        let mut core = Self {
            store,
            endpoints,
            limits,
            policy: None,
            procs: Procs::new(),
            state,
            paths,
            policy_file,
            policy_error: None,
            judge,
            policy_text: None,
            policy_binds: Default::default(),
            noise: Default::default(),
            federation: Default::default(),
            wakers,
            runners,
            runner_job: None,
            hub_job: None,
            audience: None,
            obj,
            approvals: Arc::default(),
        };
        core.load_policy().await?;
        core.hibernate_held(None).await?;
        Ok(core)
    }

    pub fn broker_info(&self) -> Value {
        let mut policy = json!({"file": self.policy_file, "state": if self.policy_error.is_some() { "error" } else if self.policy.is_some() { "loaded" } else { "open" }});
        if let Some(error) = &self.policy_error {
            policy["error"] = json!(error);
        }
        json!({"socket": self.paths.socket, "dir": self.paths.dir, "pid": std::process::id(), "policy": policy})
    }

    pub fn hello_result(&self, endpoint: Value, token: Option<String>) -> Value {
        let mut capabilities: Vec<String> = BROKER_CAPABILITIES
            .iter()
            .map(|c| (*c).to_owned())
            .collect();
        capabilities.extend(self.obj.capabilities());
        let mut limits = serde_json::to_value(&self.limits).unwrap_or_else(|_| json!({}));
        if let Some(limits) = limits.as_object_mut() {
            limits.extend(self.obj.limits());
        }
        let mut result = json!({"endpoint": endpoint, "capabilities": capabilities, "server_time": timestamp(now_ms()), "limits": limits, "preamble": PREAMBLE, "broker": self.broker_info()});
        if let Some(token) = token {
            result["token"] = json!(token);
        }
        result
    }

    pub async fn dispatch(
        &mut self,
        conn: ConnectionId,
        method: &str,
        params: &Map<String, Value>,
    ) -> Result<Value, RpcError> {
        if method == "hello" {
            return self.hello(conn, params).await;
        }
        let connection = self.admit_call(conn, method).await?;
        let result = self.route_call(conn, method, params, connection).await;
        // a takeover a method's own transaction did not settle ends its approvals, failing safe
        self.state.settle(true);
        result
    }

    /// checks that the connection may call `method` and notes the caller's endpoint as seen
    pub(crate) async fn admit_call(
        &mut self,
        conn: ConnectionId,
        method: &str,
    ) -> Result<crate::state::Connection, RpcError> {
        let connection = self.connection(conn)?;
        if !connection.bound() {
            return Err(RpcError::new(ErrorCode::Unauthorized, "call hello first"));
        }
        // `Core::execute` refuses an operator the rest first, objectives' included; this holds for any other way in
        let operator = connection.mode == Mode::Operator;
        if operator && !matches!(method, "grant" | "prompt_answer") {
            return Err(RpcError::new(
                ErrorCode::Unauthorized,
                "an operator connection only starts agents and answers their permission prompts",
            ));
        }
        if !operator && method == "prompt_answer" {
            return Err(RpcError::new(
                ErrorCode::Unauthorized,
                "only the operator that started an agent answers its permission prompts",
            ));
        }
        let observes = OBSERVER_METHODS.contains(&method);
        let scoped = SCOPE_METHODS.contains(&method);
        if connection.mode == Mode::Observer
            && !observes
            && !(scoped && (connection.lineage.is_some() || method == "why"))
        {
            return Err(RpcError::new(
                ErrorCode::Unauthorized,
                "this connection only observes: say hello as an agent or the human",
            ));
        }
        if connection.mode == Mode::Transient {
            if scoped {
                return Err(RpcError::new(
                    ErrorCode::ScopeRefused,
                    "a hook connection cannot read or change scopes, groups or grants",
                ));
            }
            if !matches!(
                method,
                "event"
                    | "status"
                    | "whoami"
                    | "inject"
                    | "injected"
                    | "peek_turn"
                    | "stop_wait"
                    | "prompted"
                    | "title_infer"
                    | "subagent_title"
                    | "wake"
            ) {
                return Err(RpcError::new(
                    ErrorCode::Unauthorized,
                    "a hook connection only posts activity and status",
                ));
            }
        }
        if let Some(ticket) = &connection.ticket
            && self.wake_ticket_holder(&json!(ticket)).await? != connection.endpoint
        {
            return Err(RpcError::new(
                ErrorCode::Unauthorized,
                "the wake ticket is spent: its run ended",
            ));
        }
        if let Some(endpoint) = connection.endpoint.as_deref().filter(|e| !e.is_empty()) {
            self.touch(endpoint).await?;
        }
        Ok(connection)
    }

    async fn route_call(
        &mut self,
        conn: ConnectionId,
        method: &str,
        params: &Map<String, Value>,
        connection: crate::state::Connection,
    ) -> Result<Value, RpcError> {
        let endpoint = connection.endpoint.clone().unwrap_or_default();
        match method {
            "whoami" => {
                let row = self.must_endpoint(&endpoint).await?;
                let mut view = self.view(&row).await?;
                if connection.mode != Mode::Transient {
                    let state = self.peek_state(&endpoint).await?;
                    if let (Some(dst), Some(src)) = (view.as_object_mut(), state.as_object()) {
                        dst.extend(src.clone());
                    }
                    if let Some(pending) = self.link_pending_of(&endpoint).await? {
                        view["link_pending"] = pending;
                    }
                }
                Ok(view)
            }
            "peek_turn" => self.peek_turn(conn, params).await,
            "peek" => {
                if let Some(view) = self.via_peek_answer(conn, params).await? {
                    return Ok(view);
                }
                self.peek(conn, params).await
            }
            "peek_set" => self.peek_set(conn, params).await,
            "peek_who" => self.peek_who(conn, params).await,
            "list" => {
                let result = self.list_for(conn, params).await?;
                self.runner_job = self.list_job(&result).await?;
                Ok(result)
            }
            "rename" => {
                let was = self
                    .by_id(&endpoint)
                    .await?
                    .and_then(|r| text(&r, "handle").map(str::to_owned));
                let view = self.rename(conn, params).await?;
                if let (Some(id), Some(was)) = (view["id"].as_str(), was) {
                    self.bridge_renamed(id, &was);
                }
                if let Some(id) = view["id"].as_str() {
                    if let Some(row) = self.by_id(id).await? {
                        self.note_membership(&row, text(&row, "session"), true);
                    }
                    self.state.known.remove(id);
                    let id = id.to_owned();
                    self.presence_moved(&id, true, true).await?;
                }
                Ok(view)
            }
            "leave" => self.leave(conn, params).await,
            "adopt" => self.adopt(conn, params).await,
            "link_accept" => self.link_accept(conn, params).await,
            "unlink" => self.unlink(conn, params).await,
            "relink" => self.relink(conn, params).await,
            "event" => {
                let row = self.event(conn, params).await?;
                if !endpoint.is_empty() {
                    self.bridge_activity(&endpoint, &row);
                    self.presence_moved(&endpoint, true, true).await?;
                }
                Ok(row)
            }
            "log" => self.log_for(conn, params).await,
            "send" | "ask" => self.send_rpc(conn, method, params).await,
            "publish" => self.publish_rpc(conn, params).await,
            "subscribe" | "unsubscribe" | "mute" => {
                if let Some(out) = Box::pin(self.obj_subscription(conn, method, params)).await? {
                    return Ok(out);
                }
                self.subscription(conn, method, params).await
            }
            "topics" => self.topics(conn, params).await,
            "topic_create" | "topic_add" | "topic_open" | "topic_rm" => {
                self.topic_change(conn, method, params).await
            }
            "ask_wait" => self.ask_wait(&endpoint, params).await,
            "inbox" if crate::session::flag(params, "offer") => self.offer(&endpoint, params).await,
            "inbox" => self.inbox(&endpoint, params).await,
            "ack" => {
                self.ack(&endpoint, params.get("seqs").unwrap_or(&Value::Null))
                    .await
            }
            "message" => self.message_rpc(&endpoint, params).await,
            "receipts" => self.receipts(&endpoint, params).await,
            "watch" => self.watch(conn).await,
            "status" => {
                let result = self.status(&endpoint, params).await?;
                self.bridge_changed(&endpoint);
                Ok(result)
            }
            "title" => {
                self.title(&endpoint, params.get("text"), &connection.mode)
                    .await
            }
            "title_infer" => self.title_infer_rpc(conn, params).await,
            "prompted" => self.prompted_rpc(conn, params).await,
            "inject" => self.inject(conn, params).await,
            "injected" => self.injected_rpc(conn, params).await,
            "stop_wait" => self.stop_wait(conn, params, false).await,
            "subagent_title" => self.subagent_title(conn, params).await,
            "spawn_exit" => self.spawn_exit(conn, params).await,
            "spawn_steers" => self.spawn_steers(conn, params).await,
            "spawn_end" => match self.end_via(conn, params).await? {
                Some((record, endpoint)) => {
                    let record = crate::runners::Record::from_row(&record);
                    let input = self.runner_input(&record, "stop").await;
                    self.runner_job = Some(crate::runners::Job::Stop { record, input });
                    let mut ended = json!({"held": false});
                    if let Some(endpoint) = endpoint {
                        ended["endpoint"] = endpoint;
                    }
                    Ok(ended)
                }
                None => self.spawn_end(conn, params).await,
            },
            "spawn_via" => self.spawn_via(conn, params).await,
            "wake" => self.wake_rpc(conn, params).await,
            "agents" => self.agents(conn).await,
            "hibernate" => self.hibernate_rpc(conn, params).await,
            "holds" | "hold_show" | "hold_release" | "hold_refuse" => {
                let result = self.review_hold(conn, method, params).await?;
                if method == "hold_release"
                    && let Some(id) = params.get("id").and_then(Value::as_str)
                {
                    Box::pin(self.obj_hold_released(id, &result)).await?;
                }
                if method == "hold_refuse"
                    && let Some(id) = params.get("id").and_then(Value::as_str)
                {
                    Box::pin(self.obj_hold_refused(id)).await?;
                }
                Ok(result)
            }
            "rules" => self.scope_view(conn, params).await,
            "prompt_answer" => self.prompt_answer(conn, params),
            "rules_set" | "rules_widen" | "rules_lift" | "group" | "admin" | "grant" => {
                let result = match method {
                    "rules_set" => self.rules_set(conn, params).await,
                    "rules_widen" => self.rules_widen(conn, params).await,
                    "rules_lift" => self.rules_lift(conn, params).await,
                    "group" => self.group(conn, params).await,
                    "admin" => self.admin(conn, params).await,
                    _ => self.grant(conn, params).await,
                }?;
                if method != "admin"
                    && method != "grant"
                    && !matches!(
                        params.get("action").and_then(Value::as_str),
                        Some("ls" | "show")
                    )
                {
                    self.bridge_resync();
                }
                Ok(result)
            }
            "peers" => self.peers(conn, params).await,
            "why" => {
                let actor = self.actor_of(conn)?;
                let field = |key: &str| {
                    params
                        .get(key)
                        .and_then(Value::as_str)
                        .map(str::to_owned)
                        .ok_or_else(|| RpcError::invalid_params(format!("{key} is required")))
                };
                self.why(&actor, &field("from")?, &field("to")?).await
            }
            "snapshot" => self.snapshot_for(conn, params).await,
            "policy" => self.policy_view(conn).await,
            "policy_check" => self.policy_check(conn, params).await,
            "cloud_status" => Ok(self
                .bridge()
                .map_or_else(|| json!({"enabled": false}), |bridge| bridge.status())),
            "bridge_relink" => Ok(self.bridge_relink()),
            "machine_wake" => self.machine_wake(conn, params).await,
            _ => Err(RpcError::new(
                ErrorCode::MethodNotFound,
                format!("no method {method}"),
            )),
        }
    }

    async fn hello(
        &mut self,
        conn: ConnectionId,
        params: &Map<String, Value>,
    ) -> Result<Value, RpcError> {
        let connection = self
            .state
            .connections
            .get(&conn)
            .ok_or_else(|| RpcError::new(ErrorCode::Unauthorized, "connection is closed"))?;
        if connection.bound() {
            return Err(RpcError::invalid_params(
                "hello was already called on this connection",
            ));
        }
        if params.get("protocol").and_then(Value::as_str) != Some(PROTOCOL) {
            return Err(RpcError::invalid_params("this broker speaks scp/1"));
        }
        if params
            .get("resume")
            .is_some_and(|resume| !resume.is_string())
        {
            return Err(RpcError::invalid_params("resume is a token"));
        }
        if params.contains_key("operator") {
            return self.operator_hello(conn, params).await;
        }
        let result = crate::claims::hello_claim(self, conn, params).await?;
        let brief = self.state.connections.get(&conn).is_some_and(|c| c.brief);
        if let Some(id) = result["endpoint"]["id"].as_str() {
            let id = id.to_owned();
            self.presence_moved(&id, !brief, true).await?;
        }
        Ok(result)
    }

    /// records an endpoint's presence and address; when either moved since the last report and `notify`, watchers hear it
    pub async fn presence_moved(
        &mut self,
        id: &str,
        notify: bool,
        full: bool,
    ) -> Result<bool, RpcError> {
        let Some(row) = self.by_id(id).await? else {
            return Ok(false);
        };
        let view = self.endpoint_view(&row)?;
        let now = (
            view["presence"].as_str().unwrap_or("offline").to_owned(),
            view["address"].as_str().unwrap_or("").to_owned(),
        );
        let moved = self
            .state
            .known
            .get(id)
            .map_or(now.0 != "offline", |was| *was != now);
        self.state.known.insert(id.to_owned(), now);
        if moved {
            self.bridge_changed(id);
        }
        if !moved || !notify {
            return Ok(false);
        }
        let mut event =
            json!({"type": "presence", "endpoint": view["address"], "presence": view["presence"]});
        if full {
            event["harness"] = view["harness"].clone();
            event["labels"] = view["labels"].clone();
        }
        self.notify_watchers(event).await;
        Ok(true)
    }

    pub fn endpoint_view(&self, row: &Row) -> Result<Value, RpcError> {
        let handle = text(row, "handle").ok_or_else(RpcError::internal)?;
        let labels = text(row, "labels")
            .map(serde_json::from_str::<Value>)
            .transpose()
            .map_err(|_| RpcError::internal())?
            .unwrap_or_else(|| json!({}));
        let status = text(row, "status_state")
            .map(|state| json!({"state":state,"note":text(row,"status_note").unwrap_or("")}));
        let remote = text(row, "remote");
        let presence = crate::views::presence(row, now_ms());
        let presence = match remote {
            Some(_) => crate::bridge::rows::remote_presence(row, presence),
            None => presence.to_owned(),
        };
        let mut view = json!({
            "id": text(row, "id"), "address": if remote.is_some() { crate::views::address(row) } else if handle == "_human" { "local/".to_owned() } else { format!("local/{handle}") },
            "kind": text(row, "kind"), "harness": text(row, "harness"), "model": text(row, "model"), "cwd": text(row, "cwd"),
            "labels": labels, "title": text(row, "title"), "presence": presence,
            "status": status, "last_seen": integer(row, "last_seen").and_then(timestamp),
        });
        if text(row, "kind") == Some("agent") {
            view["parent"] = text(row, "parent_ep")
                .and_then(|id| self.state.addresses.get(id))
                .map_or_else(
                    || text(row, "parent_addr").map_or(Value::Null, |v| json!(v)),
                    |v| json!(v),
                );
            view["depth"] = json!(integer(row, "depth").unwrap_or(0));
            view["scope"] = json!(crate::rules::scope_of(
                row,
                crate::world::Defaults::of(self.policy.as_ref()).symmetric,
            ));
            view["wake"] = match text(row, "hibernate") {
                Some(provider) => json!(format!("hook:{provider}")),
                None => crate::wake::wake_of(row).map_or(Value::Null, |v| json!(v)),
            };
            let active = [
                "created_at",
                "last_seen",
                "hook_seen",
                "last_received_at",
                "mail_at",
            ]
            .iter()
            .filter_map(|k| integer(row, k))
            .max()
            .unwrap_or(0);
            let active = if remote.is_some() {
                crate::bridge::rows::remote_active(row, &self.federation.observed)
            } else {
                active
            };
            view["active_at"] = json!(timestamp(active));
            if self
                .limits
                .get("historicAfterS")
                .is_some_and(|s| now_ms() - active >= s as i64 * 1000)
            {
                view["historic"] = json!(true);
            }
        }
        let shows_wake = text(row, "hibernate").is_some()
            || text(row, "wake").is_some_and(|w| w == "codex-queue");
        if shows_wake && let Some(note) = text(row, "wake_note") {
            view["wake_failed"] = json!(note.strip_prefix("wake_failed: ").unwrap_or(note));
        }
        if shows_wake && let Some(declined) = text(row, "wake_declined") {
            view["wake_declined"] = json!(declined);
        }
        if crate::claims::revivable(row) {
            view["revivable"] = json!(true);
        }
        Ok(view)
    }

    pub async fn disconnect(&mut self, conn: ConnectionId) {
        let connection = self.state.disconnect(conn);
        if self.state.closing {
            return;
        }
        if let Some(waker) = connection.as_ref().and_then(|c| c.waker.clone()) {
            let transient = connection
                .as_ref()
                .is_some_and(|c| c.mode == Mode::Transient);
            if let Err(error) = self.waker_closed(&waker, transient).await {
                tracing::error!(%error, "waker close failed");
            }
        }
        if let Some(connection) = connection
            && connection.counts_presence()
            && let Some(endpoint) = connection.endpoint
        {
            let result = self.store.all("UPDATE endpoints SET connections = MAX(connections - 1, 0), last_seen = ?, session = CASE WHEN connections <= 1 AND (hook_seen IS NULL OR hook_seen < ?) THEN NULL ELSE session END WHERE id = ?", &[SqlValue::Int(now_ms()), SqlValue::Int(now_ms()-1_800_000), SqlValue::Text(endpoint.clone())]).await;
            if let Err(error) = result {
                tracing::error!(%error, "disconnect failed");
            } else if !connection.brief {
                let settled = self.store.all("UPDATE endpoints SET status_state = NULL, status_note = NULL WHERE id = ? AND connections = 0 AND (hook_seen IS NULL OR hook_seen < ?) AND status_state IN ('working','waiting') RETURNING id", &[SqlValue::Text(endpoint.clone()), SqlValue::Int(now_ms()-1_800_000)]).await;
                if let Err(error) = self.presence_moved(&endpoint, true, false).await {
                    tracing::error!(%error, "disconnect presence failed");
                }
                match settled {
                    Err(error) => tracing::error!(%error, "disconnect settlement failed"),
                    Ok(rows) if !rows.is_empty() => {
                        let address = self.state.addresses.get(&endpoint).cloned();
                        if let Some(address) = address {
                            self.notify_watchers(
                                json!({"type": "status", "endpoint": address, "status": null}),
                            )
                            .await;
                        }
                    }
                    Ok(_) => {}
                }
            } else {
                let _ = self.presence_moved(&endpoint, false, false).await;
            }
        }
    }

    pub async fn execute(
        shared: SharedCore,
        mut guard: OwnedMutexGuard<Self>,
        conn: ConnectionId,
        method: String,
        params: Map<String, Value>,
    ) -> Result<Value, RpcError> {
        took(&method);
        // before any dispatch of its own, objectives' included: an operator connection only grants and answers
        if !matches!(method.as_str(), "hello" | "grant" | "prompt_answer")
            && guard
                .state
                .connections
                .get(&conn)
                .is_some_and(|c| c.mode == Mode::Operator)
        {
            return Err(RpcError::new(
                ErrorCode::Unauthorized,
                "an operator connection only starts agents and answers their permission prompts",
            ));
        }
        if OFF_CORE_METHODS.contains(&method.as_str()) {
            return Self::read_off_core(shared, guard, conn, &method, &params).await;
        }
        if matches!(method.as_str(), "inbox" | "ask" | "ask_wait") {
            return Self::poll(shared, guard, conn, &method, &params).await;
        }
        if method == "stop_wait" && guard.connection(conn)?.bound() {
            return Self::stop_wait_poll(shared, guard, conn, params).await;
        }
        if method.starts_with("obj_") {
            let out = Box::pin(crate::objectives::execute(
                shared.clone(),
                guard,
                conn,
                method,
                params,
            ))
            .await;
            if out.is_err() {
                Box::pin(shared.lock().await.obj_flush()).await;
            }
            return out;
        }
        if matches!(method.as_str(), "subscribe" | "unsubscribe" | "mute")
            && crate::objectives::org_obj_topic(&params).is_some()
        {
            return Box::pin(crate::objectives::org_subscription(
                shared, guard, conn, &method, &params,
            ))
            .await;
        }
        if matches!(method.as_str(), "subscribe" | "unsubscribe" | "mute")
            && guard.obj.external.is_some()
            && crate::objectives::obj_topic(&params).is_some()
        {
            return Box::pin(crate::objectives::provider_subscription(
                shared, guard, conn, &method, &params,
            ))
            .await;
        }
        guard.runner_job = None;
        guard.hub_job = None;
        let (held, result) = Self::dispatch_judged(&shared, guard, conn, &method, &params).await;
        guard = held;
        Box::pin(guard.obj_flush()).await;
        let mut result = result?;
        if let Some(job) = guard.hub_job.take() {
            drop(guard);
            return job.finish(&shared, result).await;
        }
        if let Some(job) = guard.runner_job.take() {
            let runners = guard.runners.clone();
            drop(guard);
            job.finish(&shared, &runners, &mut result).await;
            return Ok(result);
        }
        let wait_s = params
            .get("wait_s")
            .and_then(Value::as_f64)
            .filter(|v| v.is_finite() && *v > 0.0)
            .unwrap_or(0.0)
            .min(guard.limits.get("waitMaxS").unwrap_or(50) as f64);
        let list = "offered";
        let waits = method == "inject"
            && !crate::session::flag(&params, "stop")
            && !crate::session::flag(&params, "count");
        if !waits || wait_s == 0.0 {
            return Ok(result);
        }
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs_f64(wait_s);
        loop {
            if !result
                .get(list)
                .and_then(Value::as_array)
                .is_some_and(Vec::is_empty)
            {
                return Ok(result);
            }
            let connection =
                guard.state.connections.get(&conn).ok_or_else(|| {
                    RpcError::new(ErrorCode::Unauthorized, "connection is closed")
                })?;
            let endpoint = connection
                .endpoint
                .clone()
                .ok_or_else(|| RpcError::new(ErrorCode::Unauthorized, "call hello first"))?;
            let closed = connection.closed.clone();
            let waiter = guard.state.waiter(&endpoint);
            let notified = waiter.notified();
            let disconnected = closed.notified();
            tokio::pin!(notified, disconnected);
            notified.as_mut().enable();
            disconnected.as_mut().enable();
            drop(guard);
            tokio::select! {
                _ = &mut notified => {},
                _ = &mut disconnected => return Ok(result),
                _ = tokio::time::sleep_until(deadline) => return Ok(result),
            }
            guard = shared.clone().lock_owned().await;
            took(&method);
            if !guard.state.connections.contains_key(&conn) {
                return Ok(result);
            }
            result = guard.dispatch(conn, &method, &params).await?;
        }
    }
}

/// how many times a send is judged off the core before it is refused for a state that kept moving
const JUDGE_ROUNDS: usize = 3;

impl Core {
    /// Dispatches `method`. A send, ask, publish or adopt whose judge must ask the model leaves those calls: they run with the core released, and the
    /// request is dispatched again with their answers, every check and scope read anew, so what commits is judged against the state it
    /// commits to. A send whose targets or policy moved meanwhile asks again; past [`JUDGE_ROUNDS`] it is refused. A shadow judgement
    /// of a delivered send is audited once its answers are in.
    pub(crate) async fn dispatch_judged(
        shared: &SharedCore,
        mut guard: OwnedMutexGuard<Self>,
        conn: ConnectionId,
        method: &str,
        params: &Map<String, Value>,
    ) -> (OwnedMutexGuard<Self>, Result<Value, RpcError>) {
        let defer = matches!(method, "send" | "ask" | "adopt" | "publish");
        let mut round = 0;
        let mut charged = Vec::new();
        let mut audience = None;
        loop {
            guard.judge.begin_round(defer, std::mem::take(&mut charged));
            guard.audience = audience.take();
            let result = guard.dispatch(conn, method, params).await;
            audience = guard.audience.take();
            charged = guard.judge.take_charged();
            let calls = guard.judge.take_pending();
            let shadow = guard.judge.shadow.take();
            guard.judge.end_round();
            if calls.is_empty() {
                return (guard, result);
            }
            if round + 1 >= JUDGE_ROUNDS && shadow.is_none() {
                guard.judge.abandon(calls);
                guard.judge.refund(charged);
                return (
                    guard,
                    Err(RpcError::new(
                        ErrorCode::Unavailable,
                        "the recipients or the policy kept changing while the relay judge ran: send again",
                    )),
                );
            }
            drop(guard);
            let answers = futures_util::future::join_all(calls.iter().map(|c| c.ask())).await;
            guard = shared.clone().lock_owned().await;
            took(method);
            guard.judge.deposit(calls, answers);
            if let Some(shadow) = shadow {
                let audited = guard.finish_shadow(shadow).await;
                guard.judge.end_round();
                return (guard, audited.and(result));
            }
            round += 1;
        }
    }

    /// A listing: admitted and settled under the core, then read off it from a replica over a pinned read of the store, which holds
    /// what the core holds at the release. Without a free reader it reads under the core.
    async fn read_off_core(
        shared: SharedCore,
        mut guard: OwnedMutexGuard<Self>,
        conn: ConnectionId,
        method: &str,
        params: &Map<String, Value>,
    ) -> Result<Value, RpcError> {
        guard.admit_call(conn, method).await?;
        if method == "list" {
            guard.settle_listed().await?;
        }
        let others = crate::bridge::others_moved();
        let mut held = Some(guard);
        if let Some(mut replica) = held.as_ref().expect("held core").replica(conn).await? {
            held = None;
            tokio::task::yield_now().await;
            let read = Self::read_with(&mut replica, conn, method, params).await;
            drop(replica);
            if others == crate::bridge::others_moved() {
                return Self::finish_listing(&shared, read?).await;
            }
        }
        let mut guard = match held {
            Some(guard) => guard,
            None => {
                let mut guard = shared.clone().lock_owned().await;
                took(method);
                guard.admit_call(conn, method).await?;
                guard
            }
        };
        let read = Self::read_with(&mut guard, conn, method, params).await;
        drop(guard);
        Self::finish_listing(&shared, read?).await
    }

    async fn read_with(
        core: &mut Self,
        conn: ConnectionId,
        method: &str,
        params: &Map<String, Value>,
    ) -> Result<
        (
            Value,
            Option<crate::runners::Job>,
            Arc<crate::runners::Service>,
        ),
        RpcError,
    > {
        let result = core.read_listing(conn, method, params).await?;
        let job = core.listing_job(method, &result).await?;
        Ok((result, job, core.runners.clone()))
    }

    async fn finish_listing(
        shared: &SharedCore,
        (mut result, job, runners): (
            Value,
            Option<crate::runners::Job>,
            Arc<crate::runners::Service>,
        ),
    ) -> Result<Value, RpcError> {
        if let Some(job) = job {
            job.finish(shared, &runners, &mut result).await;
        }
        Ok(result)
    }

    pub(crate) async fn read_listing(
        &mut self,
        conn: ConnectionId,
        method: &str,
        params: &Map<String, Value>,
    ) -> Result<Value, RpcError> {
        match method {
            "list" => {
                let viewer = self.viewer_of(conn);
                self.list_views(params, viewer.as_deref(), true).await
            }
            "peers" => self.peers(conn, params).await,
            _ => self.agents(conn).await,
        }
    }

    async fn listing_job(
        &self,
        method: &str,
        result: &Value,
    ) -> Result<Option<crate::runners::Job>, RpcError> {
        if method == "list" {
            self.list_job(result).await
        } else {
            Ok(None)
        }
    }

    /// A core that reads what this one holds now, for `conn`, over a pinned read of the store: it shares no state with this one and
    /// cannot write. `None` when the store has no free reader or no tracked endpoint table.
    pub async fn replica(&self, conn: ConnectionId) -> Result<Option<Self>, RpcError> {
        let Some(store) = self.store.pinned().await? else {
            return Ok(None);
        };
        let Some(endpoints) = self
            .endpoints
            .frozen(self.store.as_ref(), store.as_ref())
            .await?
        else {
            return Ok(None);
        };
        let mut state = State::default();
        if let Some(connection) = self.state.connections.get(&conn) {
            state.connections.insert(conn, connection.clone());
        }
        state.addresses = self.state.addresses.clone();
        state.frozen_sessions = Some(self.state.surface_sessions());
        let federation = crate::bridge::Federation {
            machine: self.federation.machine.clone(),
            account: self.federation.account.clone(),
            aliases: self.federation.aliases.clone(),
            bridge: self.federation.bridge.clone(),
            observed: self.federation.observed.clone(),
            env: self.federation.env.clone(),
            restart: self.federation.restart.clone(),
            outbox_ready: self.federation.outbox_ready,
        };
        let store_for_obj = store.clone();
        Ok(Some(Self {
            store,
            endpoints,
            limits: self.limits.clone(),
            policy: self.policy.clone(),
            procs: Procs::new(),
            state,
            paths: self.paths.clone(),
            policy_file: self.policy_file.clone(),
            policy_error: self.policy_error.clone(),
            judge: crate::judge::JudgeGate::default(),
            policy_text: self.policy_text.clone(),
            policy_binds: self.policy_binds.clone(),
            noise: Default::default(),
            federation,
            wakers: self.wakers.detached(),
            runners: self.runners.clone(),
            runner_job: None,
            hub_job: None,
            audience: None,
            obj: self.obj.replica(store_for_obj),
            approvals: self.approvals.clone(),
        }))
    }
}

/// read-only listings, served off the core
const OFF_CORE_METHODS: [&str; 3] = ["list", "peers", "agents"];

const OBSERVER_METHODS: [&str; 9] = [
    "list",
    "snapshot",
    "watch",
    "log",
    "policy",
    "policy_check",
    "cloud_status",
    "bridge_relink",
    "topics",
];
const SCOPE_METHODS: [&str; 20] = [
    "rules",
    "rules_set",
    "rules_widen",
    "rules_lift",
    "grant",
    "group",
    "admin",
    "peers",
    "why",
    "spawn_exit",
    "spawn_steers",
    "spawn_end",
    "spawn_via",
    "peek",
    "peek_set",
    "peek_who",
    "topic_create",
    "topic_add",
    "topic_open",
    "topic_rm",
];

static LAST_TAKEN: std::sync::Mutex<Option<(String, std::time::Instant)>> =
    std::sync::Mutex::new(None);

pub(crate) fn took(method: &str) {
    let mut last = LAST_TAKEN.lock().unwrap_or_else(|e| e.into_inner());
    *last = Some((method.to_owned(), std::time::Instant::now()));
}

/// the request that took the core last and how long ago, for a log line about a core that stays held
pub fn last_taken() -> String {
    let last = LAST_TAKEN.lock().unwrap_or_else(|e| e.into_inner());
    match &*last {
        Some((method, at)) => format!(
            "the last request to take it was {method}, {} s ago",
            at.elapsed().as_secs()
        ),
        None => "no request took it yet".to_owned(),
    }
}

pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis().min(i64::MAX as u128) as i64)
        .unwrap_or(0)
}

/// RFC 3339 in UTC with milliseconds, as JavaScript's toISOString writes it
pub fn timestamp(ms: i64) -> Option<String> {
    let at = OffsetDateTime::from_unix_timestamp_nanos(i128::from(ms) * 1_000_000).ok()?;
    let seconds = at.replace_nanosecond(0).ok()?.format(&Rfc3339).ok()?;
    Some(format!(
        "{}.{:03}Z",
        seconds.strip_suffix('Z')?,
        at.millisecond()
    ))
}

pub fn text<'a>(row: &'a Row, key: &str) -> Option<&'a str> {
    match row.get(key) {
        Some(SqlValue::Text(value)) => Some(value),
        _ => None,
    }
}

pub fn integer(row: &Row, key: &str) -> Option<i64> {
    match row.get(key) {
        Some(SqlValue::Int(value)) => Some(*value),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::timestamp;

    #[test]
    fn timestamps_always_carry_milliseconds() {
        assert_eq!(timestamp(0).unwrap(), "1970-01-01T00:00:00.000Z");
        assert_eq!(
            timestamp(1_762_171_200_120).unwrap(),
            "2025-11-03T12:00:00.120Z"
        );
        assert_eq!(timestamp(-1).unwrap(), "1969-12-31T23:59:59.999Z");
    }
}
