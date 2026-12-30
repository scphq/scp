use crate::authority::Actor;
use crate::claims::{busy_since, harness_fits, revivable, same_provider, valid_handle};
use crate::core::{Core, integer, now_ms, text};
use crate::objectives::Impact;
use crate::proto::RpcError;
use crate::reports::RESET_REPORTS;
use crate::rules::{cap_id, caps_json};
use crate::state::{ConnectionId, Mode};
use crate::store::{Row, SqlValue};
use crate::views::{address, not_found, opt, presence};
use crate::world::caps_of;
use scp_core::protocol::CLI_NAME;
use scp_core::protocol::ErrorCode;
use scp_core::protocol::{ScopeCap, ScopeDirection, ScopePreset};
use scp_core::scope::{admits, has_scope, matches, preset_lists};
use scp_mcp::membership::{SessionMarker, write_session_marker};
use scp_mcp::ps::start_key::{self, HOST, Observation};
use serde_json::{Map, Value, json};
use std::collections::HashSet;

impl Core {
    /// the session marker that hooks and the MCP shim read before they claim, after a join, rename, hand-over or leave of `row`; a
    /// subagent's session has none
    pub(crate) fn note_membership(&self, row: &Row, session: Option<&str>, joined: bool) {
        let Some(session) = session.filter(|s| !s.is_empty() && !s.starts_with("sub:")) else {
            return;
        };
        let marker = SessionMarker {
            joined,
            handle: text(row, "handle").map(str::to_owned),
        };
        if let Err(error) =
            write_session_marker(&self.paths.dir.to_string_lossy(), session, &marker)
        {
            crate::core::log(&format!(
                "relay broker: the session marker was not written: {error}"
            ));
        }
    }

    pub async fn rename(
        &mut self,
        conn: ConnectionId,
        params: &Map<String, Value>,
    ) -> Result<Value, RpcError> {
        if params.get("take_over").is_some_and(|v| !v.is_boolean()) {
            return Err(RpcError::invalid_params("take_over is true or false"));
        }
        self.need_terminal(conn).await?;
        let me = self.actor_row(conn).await?;
        let c = self.connection(conn)?;
        if c.lineage.is_some() && !c.own {
            return Err(RpcError::new(
                ErrorCode::ScopeRefused,
                "only the session itself renames it",
            ));
        }
        let target = match params.get("endpoint") {
            Some(v) => {
                self.lookup(
                    v.as_str()
                        .ok_or_else(|| RpcError::invalid_params("endpoint is an address"))?,
                )
                .await?
            }
            None => me.clone(),
        };
        let human = matches!(c.mode, Mode::Human { .. });
        if !human && text(&target, "id") != text(&me, "id") {
            return Err(RpcError::new(
                ErrorCode::ScopeRefused,
                "an agent renames only itself",
            ));
        }
        if text(&target, "kind") != Some("agent") {
            return Err(RpcError::invalid_params(
                "only a local agent endpoint can be renamed",
            ));
        }
        let renamed = self
            .rename_row(
                &target,
                params.get("handle").unwrap_or(&Value::Null),
                human,
                params.get("take_over") == Some(&Value::Bool(true)),
            )
            .await;
        self.state.settle(renamed.is_ok());
        renamed?;
        let id = text(&target, "id").ok_or_else(RpcError::internal)?;
        if let Some(was) = text(&target, "handle") {
            self.bridge_renamed(id, was);
        }
        self.view(&self.must_endpoint(id).await?).await
    }
    pub async fn rename_row(
        &mut self,
        row: &Row,
        value: &Value,
        human: bool,
        take_over: bool,
    ) -> Result<Option<String>, RpcError> {
        let raw = value.as_str().unwrap_or("").trim();
        let handle = scp_core::address::without_local(raw);
        if !valid_handle(handle) {
            return Err(RpcError::invalid_params(
                "handle is not valid: lowercase letters, digits, . _ -",
            ));
        }
        if crate::scrub::find_secret(handle).is_some() {
            return Err(RpcError::new(
                ErrorCode::SecretRefused,
                "the handle carries a credential",
            ));
        }
        let id = text(row, "id").ok_or_else(RpcError::internal)?;
        if text(row, "handle") == Some(handle) {
            self.store
                .all(
                    "UPDATE endpoints SET named = COALESCE(named,?) WHERE id = ?",
                    &[SqlValue::Int(now_ms()), opt(Some(id))],
                )
                .await?;
            return Ok(None);
        }
        if !human && text(row, "parent_ep").is_some() && self.default_of("rename") != Some("self") {
            return Err(RpcError::new(
                ErrorCode::ScopeRefused,
                "a spawned agent's name is set by its spawner",
            ));
        }
        let tx = self.obj_directory();
        let retired = tx
            .run(self.rename_in_tx(row, handle, human, take_over))
            .await?;
        self.handle_committed(id, handle, retired.as_deref()).await;
        Ok(retired)
    }

    async fn rename_in_tx(
        &self,
        row: &Row,
        handle: &str,
        human: bool,
        take_over: bool,
    ) -> Result<Option<String>, RpcError> {
        let id = text(row, "id").ok_or_else(RpcError::internal)?;
        if let Some(owner) = self.alias_target(handle).await? {
            if owner != id {
                return Err(RpcError::invalid_params(
                    "handle is held by another endpoint",
                ));
            }
            self.store
                .all(
                    "DELETE FROM aliases WHERE handle = ? AND endpoint = ?",
                    &[opt(Some(handle)), opt(Some(id))],
                )
                .await?;
        }
        let mut retired = None;
        if let Some(held) = self.by_handle(handle).await? {
            let offline = text(&held, "kind") == Some("agent")
                && integer(&held, "connections").unwrap_or(0) == 0
                && presence(&held, now_ms()) == "offline";
            let same = text(&held, "harness_session").is_some()
                && text(&held, "harness_session") == text(row, "harness_session");
            if take_over && !human && !same {
                return Err(RpcError::new(
                    ErrorCode::ScopeRefused,
                    "only the human at a terminal takes over another endpoint",
                ));
            }
            if !offline
                || text(&held, "session").is_some_and(|v| v.starts_with("sub:"))
                || !(same
                    || (take_over
                        && harness_fits(
                            text(&held, "harness"),
                            text(row, "harness").unwrap_or("cli"),
                        )))
            {
                return Err(RpcError::invalid_params(
                    "handle is held by another endpoint",
                ));
            }
            retired = Some(
                self.take_over_in_tx(row, &held, if same { "session" } else { "human" })
                    .await?,
            );
        }
        self.move_handle_in_tx(row, handle).await?;
        Ok(retired)
    }

    async fn handle_committed(&mut self, id: &str, handle: &str, retired: Option<&str>) {
        if !crate::store::has_active() {
            if let Some(old) = retired {
                self.state.addresses.remove(old);
            }
            self.state
                .addresses
                .insert(id.into(), scp_core::address::render("local", handle));
            Box::pin(self.obj_flush()).await;
        }
    }

    pub async fn move_handle(&mut self, row: &Row, handle: &str) -> Result<(), RpcError> {
        let id = text(row, "id").ok_or_else(RpcError::internal)?;
        let tx = self.obj_directory();
        tx.run(self.move_handle_in_tx(row, handle)).await?;
        self.handle_committed(id, handle, None).await;
        Ok(())
    }

    async fn move_handle_in_tx(&self, row: &Row, handle: &str) -> Result<(), RpcError> {
        let id = text(row, "id").ok_or_else(RpcError::internal)?;
        let from = text(row, "handle").unwrap_or("");
        if from == handle {
            return Ok(());
        }
        if let Some(bridge) = self.bridge() {
            bridge.remember_rename(self, row, from).await?;
        }
        self.store
            .all(
                "UPDATE endpoints SET handle = ?,named = ? WHERE id = ?",
                &[opt(Some(handle)), SqlValue::Int(now_ms()), opt(Some(id))],
            )
            .await?;
        self.store
            .all(
                "UPDATE grants SET name = ? WHERE used_by = ? AND name = ?",
                &[opt(Some(handle)), opt(Some(id)), opt(Some(from))],
            )
            .await?;
        self.rewrite_selectors(from, handle).await?;
        if let Some(machine) = self.federation.machine.clone() {
            self.store
                .all(
                    "UPDATE endpoints SET parent_addr = ? WHERE parent_addr = ?",
                    &[
                        opt(Some(&format!("{machine}/{handle}"))),
                        opt(Some(&format!("{machine}/{from}"))),
                    ],
                )
                .await?;
        }
        Box::pin(self.obj_changed(&[], Impact::All)).await?;
        self.audit("rename", Some(id), None, json!({"from":from,"to":handle}))
            .await
    }
    pub async fn link_endpoint(&self, row: &Row, parent: &Row, auth: &str) -> Result<(), RpcError> {
        self.link(row, parent, json!({"by": address(row), "auth": auth}))
            .await
    }
    /// `row`, a root, and its subtree moved under `parent`, a local agent that is neither `row` nor below it; `by` is the actor detail
    pub async fn link(&self, row: &Row, parent: &Row, by: Value) -> Result<(), RpcError> {
        let tx = self.obj_directory();
        tx.run(self.link_in_tx(row, parent, by)).await
    }

    async fn link_in_tx(&self, row: &Row, parent: &Row, by: Value) -> Result<(), RpcError> {
        let id = text(row, "id").ok_or_else(RpcError::internal)?;
        let parent_id = text(parent, "id").ok_or_else(RpcError::internal)?;
        if !Core::is_local_row(parent) {
            let key = self.link_across(row, parent).await?;
            if text(row, "parent_addr") == Some(key.as_str()) {
                return Ok(());
            }
            if text(row, "parent_ep").is_some() || text(row, "parent_addr").is_some() {
                return Err(self.already_linked(row).await?);
            }
            self.store
                .all(
                    "UPDATE endpoints SET parent_addr = ?,linked = ?,link_under = NULL WHERE id = ?",
                    &[opt(Some(&key)), SqlValue::Int(now_ms()), opt(Some(id))],
                )
                .await?;
            Box::pin(self.obj_changed(&[], Impact::Ids(&[id.into(), parent_id.into()]))).await?;
            let request = by.get("request").and_then(Value::as_str).map(str::to_owned);
            let mut detail = by;
            detail["target"] = json!(address(row));
            detail["parent"] = json!(address(parent));
            self.audit("adopt", Some(id), request.as_deref(), detail)
                .await?;
            return self.prune_topics().await;
        }
        if text(parent, "kind") != Some("agent") {
            return Err(RpcError::invalid_params("the parent is an agent endpoint"));
        }
        if text(row, "parent_ep") == Some(parent_id) {
            return Ok(());
        }
        if id == parent_id || self.ancestors(parent).await?.iter().any(|v| v == id) {
            return Err(RpcError::new(
                ErrorCode::ScopeRefused,
                format!(
                    "{} sits under {}: a session cannot go under its own descendant",
                    address(parent),
                    address(row)
                ),
            ));
        }
        if text(row, "parent_ep").is_some() || text(row, "parent_addr").is_some() {
            return Err(self.already_linked(row).await?);
        }
        let depth = integer(parent, "depth").unwrap_or(0) + 1;
        let shift = depth - integer(row, "depth").unwrap_or(0);
        let tree = text(parent, "tree").unwrap_or(parent_id);
        self.shift_subtree(id, tree, shift).await?;
        let world = self.world().await?;
        let mut caps = caps_of(row);
        if let Ok(preset) = world.defaults.child_default.parse::<ScopePreset>()
            && let Some(list) = preset_lists(preset)
            && !caps.caps.iter().any(|cap| cap.by == "policy")
        {
            for dir in world.defaults.preset_dirs() {
                caps.caps.push(ScopeCap {
                    id: cap_id(),
                    dir: *dir,
                    by: "policy".into(),
                    sels: list.iter().map(|sel| world.entry(sel, None)).collect(),
                });
            }
        }
        self.store.all("UPDATE endpoints SET parent_ep = ?,parent_addr = NULL,tree = ?,depth = ?,linked = ?,caps = ?,link_under = NULL WHERE id = ?",&[opt(Some(parent_id)),opt(Some(tree)),SqlValue::Int(depth),SqlValue::Int(now_ms()),caps_json(&mut caps),opt(Some(id))]).await?;
        Box::pin(self.obj_changed(&[], Impact::Ids(&[id.into(), parent_id.into()]))).await?;
        let request = by.get("request").and_then(Value::as_str).map(str::to_owned);
        let mut detail = by;
        detail["target"] = json!(address(row));
        detail["parent"] = json!(address(parent));
        self.audit("adopt", Some(id), request.as_deref(), detail)
            .await?;
        self.prune_topics().await
    }
    /// whether `me`, a root, may link under `parent`: it may message it, or with no scope of its own it may message the tree's root and `parent` admits it
    pub async fn may_link_under(&self, me: &Row, parent: &Row) -> Result<bool, RpcError> {
        let world = self.world().await?;
        let (me_id, parent_id) = (
            text(me, "id").unwrap_or_default(),
            text(parent, "id").unwrap_or_default(),
        );
        if !world.is_agent(parent_id) || world.may_message(me_id, parent_id, false, false) {
            return Ok(true);
        }
        let Some(node) = world.node_of(me_id) else {
            return Ok(false);
        };
        if has_scope(node) {
            return Ok(false);
        }
        let Some(root) = world.ancestors_of(parent_id).last().cloned() else {
            return Ok(false);
        };
        if !world.is_agent(&root) || !world.may_message(me_id, &root, false, false) {
            return Ok(false);
        }
        if world.policy_refusal(me_id, parent_id).is_some() {
            return Ok(false);
        }
        let Some(target) = world.node_of(parent_id) else {
            return Ok(false);
        };
        Ok(admits(&world, target, ScopeDirection::In, node, None).ok)
    }
    async fn shift_subtree(&self, id: &str, tree: &str, shift: i64) -> Result<(), RpcError> {
        let below = "WITH RECURSIVE below(id) AS (SELECT id FROM endpoints WHERE parent_ep = ? UNION SELECT e.id FROM endpoints e JOIN below b ON e.parent_ep = b.id)";
        let deepest=self.store.all(&format!("{below} SELECT MAX(depth) AS d FROM endpoints WHERE id IN (SELECT id FROM below)"),&[opt(Some(id))]).await?.into_iter().next().and_then(|r|integer(&r,"d")).unwrap_or(0);
        if deepest + shift > 32 {
            return Err(RpcError::new(
                ErrorCode::ScopeRefused,
                "subtree would exceed depthMax",
            ));
        }
        self.store.all(&format!("{below} UPDATE endpoints SET tree = ?,depth = depth + ? WHERE id IN (SELECT id FROM below)"),&[opt(Some(id)),opt(Some(tree)),SqlValue::Int(shift)]).await?;
        Ok(())
    }
    /// `row`, a root, and its subtree moved to where a grant placed `held`: under its parent, bound by its caps as well as its own
    async fn place_as(&self, row: &Row, held: &Row) -> Result<(), RpcError> {
        let id = text(row, "id").ok_or_else(RpcError::internal)?;
        if self.ancestors(held).await?.iter().any(|v| v == id) {
            return Err(RpcError::new(
                ErrorCode::ScopeRefused,
                format!(
                    "{} sits under {}: a session cannot go under its own descendant",
                    address(held),
                    address(row)
                ),
            ));
        }
        let depth = integer(held, "depth").unwrap_or(1);
        let tree = text(held, "tree")
            .or(text(held, "parent_ep"))
            .ok_or_else(RpcError::internal)?;
        self.shift_subtree(id, tree, depth - integer(row, "depth").unwrap_or(0))
            .await?;
        let mut caps = caps_of(row);
        let its = caps_of(held);
        caps.caps.extend(its.caps);
        let mut allow = its.allow;
        allow.extend(std::mem::take(&mut caps.allow));
        caps.allow = allow;
        self.store
            .all(
                "UPDATE endpoints SET tree = ?,parent_ep = ?,depth = ?,caps = ? WHERE id = ?",
                &[
                    opt(Some(tree)),
                    opt(text(held, "parent_ep")),
                    SqlValue::Int(depth),
                    caps_json(&mut caps),
                    opt(Some(id)),
                ],
            )
            .await?;
        Ok(())
    }
    /// an outermost call, which settles the retirements it queued by its own outcome: never run it inside another directory
    /// transaction, whose takeovers go through `take_over_in_tx` and settle with it
    pub async fn take_over(&self, row: &Row, held: &Row, by: &str) -> Result<String, RpcError> {
        let tx = self.obj_directory();
        let taken = tx.run(self.take_over_in_tx(row, held, by)).await;
        self.state.settle(taken.is_ok());
        taken
    }

    async fn take_over_in_tx(&self, row: &Row, held: &Row, by: &str) -> Result<String, RpcError> {
        let id = text(row, "id").ok_or_else(RpcError::internal)?;
        let retired = text(held, "id").ok_or_else(RpcError::internal)?;
        if self.ancestors(row).await?.iter().any(|v| v == retired) {
            return Err(RpcError::new(
                ErrorCode::ScopeRefused,
                "an endpoint cannot take over its own ancestor",
            ));
        }
        Box::pin(self.obj_before_binding(retired)).await?;
        Box::pin(self.obj_before_binding(id)).await?;
        self.state.retire(&[id, retired], "takeover");
        if text(row, "parent_ep").is_none() && text(row, "parent_addr").is_none() {
            let parent = match text(held, "parent_ep") {
                Some(parent) => self.by_id(parent).await?,
                None => None,
            };
            if text(held, "parent_addr").is_some() {
                self.store
                    .all(
                        "UPDATE endpoints SET parent_addr = ?,linked = ? WHERE id = ?",
                        &[
                            opt(text(held, "parent_addr")),
                            integer(held, "linked").map_or(SqlValue::Null, SqlValue::Int),
                            opt(Some(id)),
                        ],
                    )
                    .await?;
            } else if let Some(parent) = parent {
                if integer(held, "linked").is_some() {
                    self.link_in_tx(row, &parent, json!({"by":address(row),"auth":by}))
                        .await?;
                } else {
                    self.place_as(row, held).await?;
                }
            }
        }
        let place = self.must_endpoint(id).await?;
        self.shift_subtree(
            retired,
            text(&place, "tree").unwrap_or(id),
            integer(&place, "depth").unwrap_or(0) - integer(held, "depth").unwrap_or(0),
        )
        .await?;
        let children = self
            .store
            .all(
                "UPDATE endpoints SET parent_ep = ? WHERE parent_ep = ? RETURNING id",
                &[opt(Some(id)), opt(Some(retired))],
            )
            .await?
            .len();
        self.store
            .all(
                "UPDATE deliveries SET endpoint = ? WHERE endpoint = ? AND acked_at IS NULL",
                &[opt(Some(id)), opt(Some(retired))],
            )
            .await?;
        self.transfer_references(held, id, retired).await?;
        self.store
            .all(
                "DELETE FROM aliases WHERE endpoint = ?",
                &[opt(Some(retired))],
            )
            .await?;
        self.store.all(&format!("UPDATE endpoints SET {RESET_REPORTS}, handle = ?,session = NULL,session_key = NULL,process_key = NULL,token_hash = NULL,peek = NULL WHERE id = ?"),&[opt(Some(&format!("{}{retired}", crate::world::GONE))),opt(Some(retired))]).await?;
        Box::pin(self.obj_retire_in_tx(retired)).await?;
        Box::pin(self.obj_changed(&[id.into()], Impact::All)).await?;
        self.wake_done(retired, "retired").await?;
        self.bridge_source_changed(retired);
        self.audit("take_over",Some(id),None,json!({"from":text(row,"handle"),"to":text(held,"handle"),"retired":retired,"children":children,"by":by})).await?;
        Ok(retired.into())
    }

    async fn transfer_references(
        &self,
        held: &Row,
        id: &str,
        retired: &str,
    ) -> Result<(), RpcError> {
        for column in ["issuer", "under", "used_by"] {
            self.store
                .all(
                    &format!("UPDATE grants SET {column} = ? WHERE {column} = ?"),
                    &[opt(Some(id)), opt(Some(retired))],
                )
                .await?;
        }
        self.store.all("DELETE FROM spawn_via AS old WHERE spawner = ? AND EXISTS (SELECT 1 FROM spawn_via AS newer WHERE newer.spawner = ? AND newer.name = old.name AND newer.created_at > old.created_at)",&[opt(Some(retired)),opt(Some(id))]).await?;
        self.store.all("DELETE FROM spawn_via WHERE spawner = ? AND name IN (SELECT name FROM spawn_via WHERE spawner = ?)",&[opt(Some(id)),opt(Some(retired))]).await?;
        self.store
            .all(
                "UPDATE spawn_via SET spawner = ? WHERE spawner = ?",
                &[opt(Some(id)), opt(Some(retired))],
            )
            .await?;
        self.store
            .all(
                "UPDATE groups SET owner = ? WHERE owner = ?",
                &[opt(Some(id)), opt(Some(retired))],
            )
            .await?;
        self.store.all("INSERT OR IGNORE INTO group_members (name,endpoint,added_by,at) SELECT name,?,added_by,at FROM group_members WHERE endpoint = ?",&[opt(Some(id)),opt(Some(retired))]).await?;
        self.store
            .all(
                "DELETE FROM group_members WHERE endpoint = ?",
                &[opt(Some(retired))],
            )
            .await?;
        self.store.all("UPDATE endpoints SET harness_session = ?,harness_transcript = ? WHERE id = ? AND harness_session IS NULL",&[opt(text(held,"harness_session")),opt(text(held,"harness_transcript")),opt(Some(id))]).await?;
        Ok(())
    }
    pub async fn retake(&mut self, row: &Row, held: &Row, human: bool) -> Result<String, RpcError> {
        let id = text(row, "id").ok_or_else(RpcError::internal)?;
        let handle = text(held, "handle").ok_or_else(RpcError::internal)?;
        let tx = self.obj_directory();
        let retired = tx.run(self.retake_in_tx(row, held, human)).await?;
        self.handle_committed(id, handle, Some(&retired)).await;
        Ok(retired)
    }

    pub(crate) async fn retake_in_tx(
        &self,
        row: &Row,
        held: &Row,
        human: bool,
    ) -> Result<String, RpcError> {
        if !human && text(row, "parent_ep").is_some() && self.default_of("rename") != Some("self") {
            return Err(RpcError::new(
                ErrorCode::ScopeRefused,
                "a spawned agent's name is set by its spawner",
            ));
        }
        let handle = text(held, "handle").ok_or_else(RpcError::internal)?;
        let retired = self
            .take_over_in_tx(row, held, if human { "human" } else { "session" })
            .await?;
        self.move_handle_in_tx(row, handle).await?;
        let inferred =
            text(row, "title").is_none() || text(row, "title") == text(row, "title_auto");
        self.store.all("UPDATE endpoints SET named = ?,title = CASE WHEN ? THEN ? ELSE title END,title_auto = CASE WHEN ? THEN ? ELSE title_auto END WHERE id = ?",&[integer(held,"named").map_or(SqlValue::Null,SqlValue::Int),SqlValue::Int(i64::from(inferred)),opt(text(held,"title")),SqlValue::Int(i64::from(inferred)),opt(text(held,"title_auto")),opt(text(row,"id"))]).await?;
        Ok(retired)
    }
    pub async fn leave(
        &mut self,
        conn: ConnectionId,
        params: &Map<String, Value>,
    ) -> Result<Value, RpcError> {
        self.need_terminal(conn).await?;
        let c = self.connection(conn)?;
        let me = self.actor_row(conn).await?;
        if c.lineage.is_some() && !c.own {
            return Err(RpcError::new(
                ErrorCode::ScopeRefused,
                "only the session itself leaves",
            ));
        }
        let target = match params.get("endpoint") {
            Some(v) => {
                self.lookup(
                    v.as_str()
                        .ok_or_else(|| RpcError::invalid_params("endpoint is an address"))?,
                )
                .await?
            }
            None => me.clone(),
        };
        if !matches!(c.mode, Mode::Human { .. }) && text(&target, "id") != text(&me, "id") {
            return Err(RpcError::new(
                ErrorCode::ScopeRefused,
                "an agent leaves only for itself",
            ));
        }
        if text(&target, "kind") != Some("agent") {
            return Err(RpcError::invalid_params(
                "only a local agent endpoint can leave",
            ));
        }
        if text(&target, "parent_ep").is_some() && integer(&target, "linked").is_none() {
            return Err(RpcError::new(
                ErrorCode::ScopeRefused,
                "a spawned worker stays joined while it runs",
            ));
        }
        let id = text(&target, "id").ok_or_else(RpcError::internal)?;
        let tx = self.obj_directory();
        tx.run(async {
            let aliases = self
                .store
                .all(
                    "DELETE FROM aliases WHERE endpoint = ? RETURNING handle",
                    &[opt(Some(id))],
                )
                .await?;
            if !aliases.is_empty() {
                Box::pin(self.obj_changed(&[], Impact::All)).await?;
            }
            self.store
                .all(
                    &format!("UPDATE endpoints SET {RESET_REPORTS}, session = NULL,session_key = NULL,process_key = NULL,token_hash = NULL,
                     hook_seen = NULL,hook_ended = ?,wake = NULL,hold_ref = NULL WHERE id = ?"),
                    &[SqlValue::Int(now_ms()), opt(Some(id))],
                )
                .await?;
            self.wake_done(id, "leave").await?;
            self.audit(
                "leave",
                Some(id),
                None,
                json!({"handle":text(&target,"handle")}),
            )
            .await
        })
        .await?;
        Box::pin(self.obj_flush()).await;
        for connection in self.state.connections.values_mut() {
            if connection.endpoint.as_deref() == Some(id) {
                connection.session_hook = false;
                connection.process_owner = false;
                connection.report_epoch = None;
            }
        }
        let left = self.must_endpoint(id).await?;
        self.note_membership(
            &left,
            text(&target, "session").or_else(|| text(&target, "session_key")),
            false,
        );
        self.view(&left).await
    }
    fn actor_detail(actor: &Actor, me: &Row) -> Value {
        json!({"by": address(me), "auth": actor.auth()})
    }
    /// the human links a local root directly; an agent adopts a root it may message under itself, and asks a child of another parent to link
    pub async fn adopt(
        &mut self,
        conn: ConnectionId,
        params: &Map<String, Value>,
    ) -> Result<Value, RpcError> {
        let actor = self.actor_of(conn)?;
        let terminal = self.connection(conn)?.terminal;
        let human = matches!(actor, Actor::Human { .. });
        if !human && !terminal {
            self.policy_gate().await?;
        }
        let me = self.actor_endpoint(&actor).await?;
        let named = params.get("endpoint").and_then(Value::as_str);
        if human {
            self.need_tty(&actor, &me, named.map(str::to_owned)).await?;
        }
        let named = named.ok_or_else(|| RpcError::invalid_params("endpoint is an address"))?;
        let target = self.lookup(named).await?;
        if text(&target, "kind") != Some("agent") || !Core::is_local_row(&target) {
            return Err(RpcError::invalid_params(
                "only a local agent endpoint can be linked",
            ));
        }
        let parent = match params.get("parent").filter(|v| !v.is_null()) {
            Some(value) => {
                let value = value
                    .as_str()
                    .filter(|v| !v.is_empty())
                    .ok_or_else(|| RpcError::invalid_params("parent is an address"))?;
                self.lookup(value).await?
            }
            None if !human => me.clone(),
            None => {
                return Err(RpcError::invalid_params(
                    "the human names the parent to link under",
                ));
            }
        };
        let detail = json!({"target": address(&target), "reason": "adopt"});
        if !human && text(&parent, "id") != text(&me, "id") {
            return Err(self
                .refused(&actor, &me, detail, "an agent adopts only under itself")
                .await);
        }
        let mut result = json!({"endpoint": self.view(&target).await?, "parent": address(&parent)});
        let target_id = text(&target, "id")
            .ok_or_else(RpcError::internal)?
            .to_owned();
        if human || terminal {
            self.link(&target, &parent, Self::actor_detail(&actor, &me))
                .await?;
            Box::pin(self.obj_flush()).await;
            result["endpoint"] = self.view(&self.must_endpoint(&target_id).await?).await?;
            return Ok(result);
        }
        if !self
            .world()
            .await?
            .discovers(text(&me, "id").unwrap_or_default(), &target_id)
        {
            return Err(not_found(named));
        }
        let reason = if text(&target, "id") == text(&me, "id") {
            Some("an agent cannot adopt itself".to_owned())
        } else if self.ancestors(&me).await?.contains(&target_id) {
            Some(format!(
                "{} sits above you: an agent cannot adopt its own ancestor",
                address(&target)
            ))
        } else if text(&target, "session").is_some_and(|v| v.starts_with("sub:")) {
            Some(format!(
                "{} is a subagent's endpoint: it stays under its root",
                address(&target)
            ))
        } else {
            None
        };
        if let Some(reason) = reason {
            return Err(self.refused(&actor, &me, detail, &reason).await);
        }
        if text(&target, "parent_ep") == text(&me, "id") {
            return Ok(result);
        }
        if text(&target, "parent_ep").is_some() || text(&target, "parent_addr").is_some() {
            if actor.auth() == "lineage" {
                return Err(self
                    .refused(
                        &actor,
                        &me,
                        detail,
                        "only the session itself may ask a child that sits under another parent to link",
                    )
                    .await);
            }
            let under = self.parent_address(&target).await?;
            let parent = address(&parent);
            let params = json!({"to":address(&target),"kind":"request","ttl_s":86_400,"body":format!("{parent} asks you to link under it as its worker. You sit under {under} now: you can accept only once you are a root again. To accept, run {CLI_NAME} link accept <id> with this message's id, or {CLI_NAME} join --under {parent} (relay_link_accept {{id}} or relay_join {{under: \"{parent}\"}}).")});
            let sent = self
                .send_link_request(
                    text(&me, "id").ok_or_else(RpcError::internal)?,
                    &target_id,
                    params.as_object().ok_or_else(RpcError::internal)?,
                )
                .await?;
            if let Some(held) = sent.get("held").filter(|v| !v.is_null()) {
                result["held"] = held.clone();
            } else {
                result["requested"] = sent["id"].clone();
            }
            return Ok(result);
        }
        self.check_scope(&me, &target, named, None, false).await?;
        if let Some(policy) = self.policy_refusal(&me, &target).await? {
            return Err(RpcError::new(
                ErrorCode::PolicyRefused,
                format!("{policy} ({})", address(&target)),
            ));
        }
        self.link(&target, &me, Self::actor_detail(&actor, &me))
            .await?;
        Box::pin(self.obj_flush()).await;
        result["endpoint"] = self.view(&self.must_endpoint(&target_id).await?).await?;
        Ok(result)
    }
    /// a link request delivered to `endpoint`: by its id, a delivery seq, or a unique id suffix
    async fn delivered_request(&self, endpoint: &str, id: &str) -> Result<Option<Row>, RpcError> {
        let query = "SELECT m.*, d.seq AS seq FROM deliveries d JOIN messages m ON m.id = d.message_id WHERE d.endpoint = ? AND d.expires_at > ?";
        let now = SqlValue::Int(now_ms());
        if let Some(row) = self
            .store
            .all(
                &format!("{query} AND m.id = ? ORDER BY d.seq LIMIT 1"),
                &[opt(Some(endpoint)), now.clone(), opt(Some(id))],
            )
            .await?
            .into_iter()
            .next()
        {
            return Ok(Some(row));
        }
        if !id.is_empty()
            && id.len() <= 15
            && id.bytes().all(|b| b.is_ascii_digit())
            && let Some(row) = self
                .store
                .all(
                    &format!("{query} AND d.seq = ?"),
                    &[
                        opt(Some(endpoint)),
                        now.clone(),
                        SqlValue::Int(id.parse().unwrap_or(0)),
                    ],
                )
                .await?
                .into_iter()
                .next()
        {
            return Ok(Some(row));
        }
        if id.len() < 4
            || !id
                .bytes()
                .all(|b| b.is_ascii_digit() || b.is_ascii_lowercase())
        {
            return Ok(None);
        }
        let rows = self
            .store
            .all(
                &format!("{query} AND substr(m.id, -?) = ? ORDER BY d.seq DESC LIMIT 50"),
                &[
                    opt(Some(endpoint)),
                    now,
                    SqlValue::Int(id.len() as i64),
                    opt(Some(id)),
                ],
            )
            .await?;
        let ids: HashSet<&str> = rows.iter().filter_map(|r| text(r, "id")).collect();
        if ids.len() > 1 {
            return Err(RpcError::invalid_params(format!(
                "{id} matches more than one message delivered to you; give more of the id"
            )));
        }
        Ok(rows.into_iter().next())
    }
    /// accepts a broker-issued link request delivered to the caller's own session
    pub async fn link_accept(
        &mut self,
        conn: ConnectionId,
        params: &Map<String, Value>,
    ) -> Result<Value, RpcError> {
        let actor = self.actor_of(conn)?;
        if matches!(actor, Actor::Human { .. }) || actor.auth() == "lineage" {
            return Err(RpcError::new(
                ErrorCode::ScopeRefused,
                "only the session itself accepts a link request",
            ));
        }
        let me = self.actor_endpoint(&actor).await?;
        let id = params
            .get("id")
            .and_then(Value::as_str)
            .ok_or_else(|| RpcError::invalid_params("id is a message id"))?;
        let request = self
            .delivered_request(text(&me, "id").unwrap_or_default(), id)
            .await?
            .filter(|r| text(r, "link_parent").is_some() && text(r, "kind") == Some("request"))
            .ok_or_else(|| {
                RpcError::new(
                    ErrorCode::NotFound,
                    "no link request delivered to this endpoint",
                )
            })?;
        let parent = self
            .must_endpoint(text(&request, "from_ep").unwrap_or_default())
            .await?;
        if text(&parent, "kind") != Some("agent") {
            return Err(RpcError::invalid_params(
                "the requesting parent is no longer an agent",
            ));
        }
        let mut by = Self::actor_detail(&actor, &me);
        by["request"] = json!(text(&request, "id"));
        self.link(&me, &parent, by).await?;
        Box::pin(self.obj_flush()).await;
        Ok(
            json!({"endpoint": self.view(&self.must_endpoint(text(&me, "id").unwrap_or_default()).await?).await?, "parent": address(&parent)}),
        )
    }
    /// a linked agent back to a root with its subtree; the human at a terminal unlinks any, an agent itself only when the policy lets it
    pub async fn unlink(
        &mut self,
        conn: ConnectionId,
        params: &Map<String, Value>,
    ) -> Result<Value, RpcError> {
        let actor = self.actor_of(conn)?;
        let me = self.actor_endpoint(&actor).await?;
        let named = params.get("endpoint").filter(|v| !v.is_null());
        let human = matches!(actor, Actor::Human { .. });
        if human {
            self.need_tty(
                &actor,
                &me,
                named.and_then(Value::as_str).map(str::to_owned),
            )
            .await?;
        } else if actor.auth() == "lineage" {
            return Err(RpcError::new(
                ErrorCode::ScopeRefused,
                "only the session itself unlinks it: run this from the session's own shell",
            ));
        }
        let target = match named {
            Some(value) => {
                self.lookup(
                    value
                        .as_str()
                        .ok_or_else(|| RpcError::invalid_params("endpoint is an address"))?,
                )
                .await?
            }
            None => me.clone(),
        };
        if !human && text(&target, "id") != text(&me, "id") {
            return Err(RpcError::new(
                ErrorCode::ScopeRefused,
                "an agent unlinks only itself",
            ));
        }
        if text(&target, "kind") != Some("agent") || !Core::is_local_row(&target) {
            return Err(RpcError::invalid_params(
                "only a local agent endpoint can be unlinked",
            ));
        }
        if text(&target, "parent_ep").is_none() && text(&target, "parent_addr").is_none() {
            return Err(RpcError::invalid_params(format!(
                "{} is a root: it has no parent",
                address(&target)
            )));
        }
        if !human && self.default_of("unlink") != Some("self") {
            return Err(self
                .refused(
                    &actor,
                    &me,
                    json!({"target": address(&target), "reason": "unlink"}),
                    "unlinking widens a worker's scope: only the human at a terminal unlinks it (policy defaults.unlink: self lets it)",
                )
                .await);
        }
        let id = text(&target, "id")
            .ok_or_else(RpcError::internal)?
            .to_owned();
        let from = self.parent_address(&target).await?;
        let mut detail = Self::actor_detail(&actor, &me);
        detail["target"] = json!(address(&target));
        detail["parent"] = json!(from);
        let tx = self.obj_directory();
        tx.run(async {
            if text(&target, "parent_ep").is_none() {
                self.store
                    .all(
                        "UPDATE endpoints SET parent_addr = NULL,linked = NULL,link_under = NULL WHERE id = ?",
                        &[opt(Some(&id))],
                    )
                    .await?;
            } else {
                let shift = integer(&target, "depth").unwrap_or(0);
                let mut caps = caps_of(&target);
                caps.caps.retain(|cap| cap.by != "policy");
                self.store.all("WITH RECURSIVE below(id) AS (SELECT id FROM endpoints WHERE parent_ep = ? UNION SELECT e.id FROM endpoints e JOIN below b ON e.parent_ep = b.id) UPDATE endpoints SET tree = ?, depth = depth - ? WHERE id IN (SELECT id FROM below)",&[opt(Some(&id)),opt(Some(&id)),SqlValue::Int(shift)]).await?;
                self.store.all("UPDATE endpoints SET tree = NULL,parent_ep = NULL,depth = 0,linked = NULL,caps = ?,link_under = NULL WHERE id = ?",&[caps_json(&mut caps),opt(Some(&id))]).await?;
            }
            Box::pin(self.obj_changed(&[], Impact::All)).await?;
            self.audit("unlink", Some(&id), None, detail).await?;
            self.prune_topics().await
        })
        .await?;
        Box::pin(self.obj_flush()).await;
        Ok(json!({"endpoint": self.view(&self.must_endpoint(&id).await?).await?, "parent": from}))
    }
    /// the address of the parent `row` sits under, local or on another machine
    pub(crate) async fn parent_address(&self, row: &Row) -> Result<String, RpcError> {
        if let Some(parent) = text(row, "parent_ep")
            && let Some(parent) = self.by_id(parent).await?
        {
            return Ok(address(&parent));
        }
        Ok(match text(row, "parent_addr") {
            Some(key) => self
                .linked_parent(row, None)
                .await?
                .unwrap_or_else(|| key.to_owned()),
            None => "another agent".into(),
        })
    }
    /// a link of `row`, which already sits under a parent, to another one
    async fn already_linked(&self, row: &Row) -> Result<RpcError, RpcError> {
        Ok(RpcError::new(
            ErrorCode::ScopeRefused,
            format!(
                "{} already sits under {}; unlink it first",
                address(row),
                self.parent_address(row).await?
            ),
        ))
    }
    pub async fn relink(
        &mut self,
        conn: ConnectionId,
        params: &Map<String, Value>,
    ) -> Result<Value, RpcError> {
        if params.get("dry_run").is_some_and(|v| !v.is_boolean()) {
            return Err(RpcError::invalid_params("dry_run is true or false"));
        }
        if params.get("live").is_some_and(|v| !v.is_boolean()) {
            return Err(RpcError::invalid_params("live is true or false"));
        }
        if !self.at_terminal(conn) {
            return Err(RpcError::new(
                ErrorCode::ScopeRefused,
                "only the human at a terminal relinks endpoints",
            ));
        }
        let rows=self.store.all("SELECT * FROM endpoints WHERE kind = 'agent' AND substr(handle,1,5) != 'gone:' AND substr(handle,1,6) != '_gone_' AND (session IS NULL OR substr(session,1,4) != 'sub:') ORDER BY COALESCE(last_seen,created_at) DESC",&[]).await?;
        let grants = self
            .store
            .all(
                "SELECT used_by FROM grants WHERE name IS NOT NULL AND used_by IS NOT NULL",
                &[],
            )
            .await?;
        let chosen: HashSet<String> = rows
            .iter()
            .filter(|r| {
                integer(r, "named").is_some()
                    || grants.iter().any(|g| text(g, "used_by") == text(r, "id"))
            })
            .filter_map(|r| text(r, "id").map(str::to_owned))
            .collect();
        let now = now_ms();
        let mut pairs = Vec::new();
        for row in &rows {
            if chosen.contains(text(row, "id").unwrap_or("")) {
                continue;
            }
            for held in &rows {
                if !chosen.contains(text(held, "id").unwrap_or(""))
                    || (!harness_fits(text(held, "harness"), text(row, "harness").unwrap_or("cli"))
                        && !same_provider(
                            text(held, "harness"),
                            text(row, "harness").unwrap_or("cli"),
                        ))
                {
                    continue;
                }
                if text(held, "parent_ep") != text(row, "parent_ep")
                    && !(text(row, "parent_ep").is_none() && text(row, "parent_addr").is_none())
                {
                    continue;
                }
                let hs = text(held, "harness_session");
                let by = if hs.is_some() && hs == text(row, "harness_session") {
                    Some("session")
                } else if hs.is_some() && hs == text(row, "harness_origin") {
                    Some("origin")
                } else {
                    None
                };
                if let Some(by) = by {
                    let live = !self.released(held).await;
                    if live
                        && (by != "origin"
                            || integer(held, "created_at").unwrap_or(0)
                                >= integer(row, "created_at").unwrap_or(0)
                            || revivable(held)
                            || busy_since(
                                held,
                                integer(row, "created_at").unwrap_or(0),
                                false,
                                now,
                                self.limits.get("restartGraceS").unwrap_or(60) as i64 * 1000,
                            ))
                    {
                        continue;
                    }
                    pairs.push((row.clone(), held.clone(), by, live));
                }
            }
        }
        pairs.sort_by_key(|(row, _, by, live)| {
            (
                *live,
                *by != "session",
                presence(row, now) == "offline",
                -integer(row, "last_seen")
                    .or_else(|| integer(row, "created_at"))
                    .unwrap_or(0),
            )
        });
        let mut taken = HashSet::new();
        let mut relinked = Vec::new();
        for (row, held, by, live) in pairs {
            let id = text(&row, "id").unwrap_or("");
            let retired = text(&held, "id").unwrap_or("");
            if taken.contains(id) || taken.contains(retired) {
                continue;
            }
            taken.insert(id.to_owned());
            taken.insert(retired.to_owned());
            let mut pair =
                json!({"endpoint":id,"from":text(&row,"handle"),"to":text(&held,"handle"),"by":by});
            if live {
                pair["live"] = json!(true);
            }
            if params.get("dry_run") != Some(&Value::Bool(true))
                && (!live || params.get("live") == Some(&Value::Bool(true)))
            {
                let retaken = self.retake(&row, &held, true).await;
                self.state.settle(retaken.is_ok());
                if let Err(error) = retaken {
                    if crate::objectives::code_of(&error) == ErrorCode::Unavailable {
                        return Err(error);
                    }
                    let Some(data) = error.data else {
                        return Err(error);
                    };
                    self.audit(
                        "relink_refused",
                        Some(id),
                        None,
                        json!({"from":pair["from"],"to":pair["to"],"code":data.code}),
                    )
                    .await?;
                    continue;
                }
                pair["retired"] = json!(retired);
                let taken_over = self.must_endpoint(id).await?;
                self.note_membership(&taken_over, text(&taken_over, "session"), true);
                self.audit("relink", Some(id), None, pair.clone()).await?;
                self.state.close_endpoint(retired, conn);
            }
            relinked.push(pair);
        }
        Ok(json!({"relinked":relinked}))
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum SessionCall {
    Hook,
    Claim,
    Resume,
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct SessionPair {
    pub tool: String,
    pub hook: String,
    pub key: String,
    pub process_key: Option<String>,
}

impl SessionPair {
    pub(crate) fn includes(&self, id: &str) -> bool {
        self.tool == id || self.hook == id
    }
}

pub(crate) struct SessionInput<'a> {
    pub call: SessionCall,
    pub process: Option<&'a str>,
    pub hint: Option<&'a str>,
    pub key: Option<&'a str>,
    pub reported: Option<&'a str>,
    pub event: Option<&'a str>,
    pub target: Option<&'a Row>,
}

/// Evidence a successful claim can overwrite before the final consistency check.
pub(crate) struct SessionProof {
    call: SessionCall,
    process: String,
    key: Option<String>,
    reported: Option<String>,
    before: Vec<Row>,
    holders: Vec<String>,
    selected: Option<SessionPair>,
    pub(crate) direct: bool,
    observed: Option<Observation>,
    alternatives: bool,
    pub(crate) occupied: bool,
    pub(crate) resolved: Option<Row>,
    hint: Option<String>,
    near_ok: bool,
    token_only: bool,
    literal_id: Option<String>,
}

impl SessionProof {
    pub(crate) fn admits(&self, row: &Row) -> bool {
        self.resolved.as_ref().is_some_and(|r| {
            text(r, "id") == text(row, "id") && text(r, "process") == text(row, "process")
        })
    }

    pub(crate) fn skew(&self) -> bool {
        self.selected
            .as_ref()
            .is_some_and(|p| p.process_key.is_some())
    }

    fn pair_age_ok(&self, a: &Row, b: &Row, o: &Observation) -> bool {
        self.call == SessionCall::Resume
            || self
                .reported
                .as_deref()
                .is_some_and(|h| text(a, "harness_session") == Some(h))
            || (old_enough(a, o) && old_enough(b, o))
    }

    fn verified_key<'a>(&'a self, row: &Row, created: bool) -> Option<&'a str> {
        let o = self.observed.as_ref()?;
        let process = text(row, "process")?;
        let current = text(row, "process_key");
        let id = text(row, "id")?;
        let literal = process == self.process && self.literal_id.as_deref() == Some(id);
        let stale = current.is_some_and(|key| key != o.key);
        if (self.token_only && current.is_some())
            || (self.alternatives && (!stale || process != self.process))
            || !session_agent(row)
            || (process != self.process && !self.admits(row))
            || (!created && !literal && !old_enough(row, o))
            || start_key::canonical(
                HOST,
                &self.process,
                self.hint.as_deref(),
                Some(o),
                self.near_ok,
            )
            .is_none()
        {
            return None;
        }
        start_key::canonical(HOST, process, None, Some(o), self.near_ok)
    }

    pub(crate) fn with_claimed_row(mut self, row: &Row) -> Option<Self> {
        if !session_agent(row) {
            return None;
        }
        let process = text(row, "process");
        if self.admits(row) {
            return Some(self);
        }
        if self.resolved.is_some() {
            return None;
        }
        if process != Some(self.process.as_str()) {
            if process.is_some() && self.call == SessionCall::Claim {
                return None;
            }
            // The process lookup missed this row before the claim overwrote its surface and keys.
            self.before.push(row.clone());
        }
        Some(self)
    }

    pub(crate) fn tool_for(&self, hook: &str) -> Option<&Row> {
        if self.call != SessionCall::Claim {
            return None;
        }
        let pair = self.selected.as_ref().filter(|p| p.hook == hook)?;
        self.before
            .iter()
            .find(|r| text(r, "id") == Some(pair.tool.as_str()))
    }

    pub(crate) fn hook_for_transfer(&self, tool: &str, key: &str) -> Option<&str> {
        if self.call == SessionCall::Hook || self.direct || self.skew() {
            return None;
        }
        let mut hooks = self.before.iter().filter(|row| {
            text(row, "id") != Some(tool)
                && text(row, "process") == Some(self.process.as_str())
                && session_agent(row)
                && !tool_holder(row)
                && integer(row, "hook_seen").is_some()
                && integer(row, "wakers").unwrap_or(0) == 0
                && session_key(row) == Some(key)
        });
        let hook = text(hooks.next()?, "id")?;
        hooks.next().is_none().then_some(hook)
    }
}

pub(crate) fn session_key(row: &Row) -> Option<&str> {
    text(row, "session")
        .or_else(|| text(row, "session_key"))
        .filter(|v| !v.is_empty())
}

pub(crate) fn tool_holder(row: &Row) -> bool {
    text(row, "token_hash").is_some() || integer(row, "connections").unwrap_or(0) > 0
}

fn session_agent(row: &Row) -> bool {
    Core::is_local_row(row)
        && !crate::world::is_gone(row)
        && text(row, "kind") == Some("agent")
        && text(row, "harness") == Some("claude-code")
        && !["session", "session_key"]
            .iter()
            .any(|k| text(row, k).is_some_and(|s| s.starts_with("sub:")))
        && !["hibernate", "wake_ticket", "wake_tickets", "hold_ref"]
            .iter()
            .any(|k| text(row, k).is_some_and(|s| !s.is_empty()))
}

pub(crate) fn session_candidate(row: &Row) -> bool {
    // The socket can outlive the session it explicitly left.
    if integer(row, "hook_ended").is_some()
        && integer(row, "hook_seen").is_none()
        && text(row, "token_hash").is_none()
        && session_key(row).is_none()
    {
        return false;
    }
    session_agent(row) && (session_key(row).is_some() || tool_holder(row))
}

// A pending binding has no holder. The confirmed binding can outlive its item.
fn objective_binding(row: &Row) -> bool {
    if text(row, "obj_spend").is_some() {
        return true;
    }
    let Some(binding) = text(row, "obj_provider") else {
        return false;
    };
    let binding: Value = serde_json::from_str(binding).unwrap_or_default();
    text(row, "objective").is_some()
        || (binding["op_id"].as_str().is_some_and(|id| !id.is_empty())
            && binding["holder"].as_str().is_none_or(str::is_empty))
}

fn conflicts(row: &Row, key: &str) -> bool {
    ["session", "session_key"]
        .iter()
        .filter_map(|k| text(row, k))
        .any(|k| !k.is_empty() && k != key)
}

fn consistent_sessions<'a>(
    rows: impl IntoIterator<Item = &'a Row>,
    surfaces: &'a crate::state::SurfaceSessions,
    reported: Option<&'a str>,
) -> bool {
    let mut known = reported;
    for row in rows {
        let live = surfaces
            .ids
            .get(text(row, "id").unwrap_or_default())
            .into_iter()
            .flatten()
            .map(String::as_str);
        for id in [text(row, "harness_session"), text(row, "surface")]
            .into_iter()
            .flatten()
            .chain(live)
        {
            if known.is_some_and(|h| h != id) {
                return false;
            }
            known = Some(id);
        }
    }
    true
}

fn old_enough(row: &Row, o: &Observation) -> bool {
    integer(row, "created_at")
        .zip(o.seconds.checked_mul(1000))
        .is_some_and(|(created, start)| created >= start)
}

fn equal_report(
    row: &Row,
    surfaces: &crate::state::SurfaceSessions,
    reported: Option<&str>,
) -> bool {
    let Some(h) = reported.filter(|h| crate::claims::harness_session(h)) else {
        return false;
    };
    consistent_sessions([row], surfaces, Some(h))
        && (text(row, "harness_session") == Some(h)
            || text(row, "surface") == Some(h)
            || surfaces
                .ids
                .get(text(row, "id").unwrap_or_default())
                .is_some_and(|ids| ids.contains(h)))
}

pub(crate) fn plausible_start(process: &str, observed: Option<&Observation>) -> bool {
    match observed {
        Some(o) => start_key::canonical(HOST, process, None, Some(o), true).is_some(),
        None => start_key::recognized(HOST, process),
    }
}

pub(crate) fn verified_process(row: &Row, o: &Observation, near_ok: bool) -> bool {
    text(row, "process").is_some_and(|p| {
        !conflicts(row, p)
            && start_key::canonical(HOST, p, text(row, "process_key"), Some(o), near_ok).is_some()
    })
}

fn verified_row(row: &Row, o: &Observation) -> bool {
    text(row, "harness_session").is_some_and(crate::claims::harness_session)
        && verified_process(row, o, true)
}

pub(crate) fn possible_split(
    hook: &Row,
    tool: &Row,
    surfaces: &crate::state::SurfaceSessions,
    observed: &Observation,
) -> Option<SessionPair> {
    let quiet = text(hook, "id")?;
    let active = text(tool, "id")?;
    if text(hook, "process") == text(tool, "process")
        || (text(hook, "harness_session").is_some() && text(tool, "harness_session").is_some())
        || integer(hook, "hook_seen").is_none()
        || integer(hook, "connections")? != 0
        || integer(hook, "wakers")? != 0
        || crate::wake::wake_of(hook).is_some()
        || integer(tool, "connections")? <= 0
        || integer(tool, "wakers")? <= 0
        || !surfaces.counted_wakers.contains(active)
        || !consistent_sessions([hook, tool], surfaces, None)
    {
        return None;
    }
    for row in [hook, tool] {
        let id = text(row, "id")?;
        if surfaces.draining.contains(id)
            || session_key(row)? != text(row, "process")?
            || surfaces
                .process_keys
                .get(id)
                .is_some_and(|keys| keys.iter().any(|key| key != &observed.key))
            || !old_enough(row, observed)
            || !verified_process(row, observed, false)
            || [text(row, "harness_session"), text(row, "surface")]
                .into_iter()
                .flatten()
                .chain(
                    surfaces
                        .ids
                        .get(id)
                        .into_iter()
                        .flatten()
                        .map(String::as_str),
                )
                .any(|s| !crate::claims::harness_session(s))
        {
            return None;
        }
    }
    Some(SessionPair {
        tool: active.into(),
        hook: quiet.into(),
        key: session_key(hook)?.into(),
        process_key: Some(observed.key.clone()),
    })
}

pub(crate) fn session_pair(
    cohort: &[&Row],
    surfaces: &crate::state::SurfaceSessions,
    owner: Option<&str>,
    reported: Option<&str>,
    before: &[Row],
    observed: Option<&Observation>,
) -> Option<SessionPair> {
    let &[first, second] = cohort else {
        return None;
    };
    let (a, b) = match (tool_holder(first), tool_holder(second)) {
        (true, false) => (first, second),
        (false, true) => (second, first),
        _ => return None,
    };
    let process = text(a, "process")?;
    let key = session_key(b)?;
    let tool = text(a, "id")?;
    let hook = text(b, "id")?;
    if tool == hook
        || surfaces.draining.contains(tool)
        || surfaces.draining.contains(hook)
        || !crate::claims::process_key(process, true)
        || integer(b, "wakers").unwrap_or(0) != 0
        || owner.map_or_else(|| integer(b, "hook_seen").is_none(), |id| id != hook)
        || conflicts(b, key)
    {
        return None;
    }
    let skew = text(b, "process")? != process;
    let process_key = if skew {
        let o = observed?;
        if crate::wake::wake_of(b).is_some()
            || !verified_row(a, o)
            || !verified_row(b, o)
            || !consistent_sessions(before.iter().chain([a, b]), surfaces, reported)
        {
            return None;
        }
        Some(o.key.clone())
    } else {
        if observed.is_some() || conflicts(a, key) {
            return None;
        }
        None
    };
    let pair = SessionPair {
        tool: tool.into(),
        hook: hook.into(),
        key: key.into(),
        process_key,
    };
    if skew {
        return Some(pair);
    }
    // The harness session id can change while both endpoints hold the same key.
    let shared = [a, b].into_iter().all(|row| {
        let prior = before
            .iter()
            .find(|old| text(old, "id") == text(row, "id"))
            .unwrap_or(row);
        session_key(prior) == Some(key)
    });
    if !shared {
        let previous = before
            .iter()
            .filter(|row| pair.includes(text(row, "id").unwrap_or_default()));
        if !consistent_sessions(previous.chain([a, b]), surfaces, reported) {
            return None;
        }
    }
    Some(pair)
}

pub(crate) struct SessionMerge {
    pair: SessionPair,
    tool_process: Option<String>,
    tool_epoch: Option<i64>,
    offline: Vec<(ConnectionId, String)>,
    pub row: Row,
}

impl Core {
    async fn session_cohort(&self, process: &str, pid: Option<u32>) -> Result<Vec<Row>, RpcError> {
        let mut rows = if let Some(pid) = pid {
            self.store.all(
                "SELECT * FROM endpoints WHERE process >= ? AND process < ? AND harness = 'claude-code' AND kind = 'agent' AND remote IS NULL",
                &[SqlValue::Text(format!("pid:{pid}:")), SqlValue::Text(format!("pid:{pid};"))],
            ).await?
        } else {
            self.store.all("SELECT * FROM endpoints WHERE process = ? AND harness = 'claude-code' AND kind = 'agent' AND remote IS NULL", &[opt(Some(process))]).await?
        };
        let mut counts = std::collections::HashMap::<&str, (i64, i64)>::new();
        for c in self.state.connections.values().filter(|c| !c.ended) {
            if c.counts_presence()
                && let Some(id) = c.endpoint.as_deref()
            {
                counts.entry(id).or_default().0 += 1;
            }
            if let Some(id) = c.waker.as_deref() {
                counts.entry(id).or_default().1 += 1;
            }
        }
        for row in &mut rows {
            let id = text(row, "id").ok_or_else(RpcError::internal)?;
            let (connections, wakers) = counts.get(id).copied().unwrap_or_default();
            row.insert("connections".into(), SqlValue::Int(connections));
            row.insert("wakers".into(), SqlValue::Int(wakers));
        }
        Ok(rows)
    }

    async fn session_holders(&self, key: &str) -> Result<Vec<String>, RpcError> {
        Ok(self.store.all(
            "SELECT id FROM endpoints WHERE session = ? AND substr(handle,1,6) != '_gone_' AND substr(handle,1,5) != 'gone:'",
            &[opt(Some(key))],
        ).await?.iter().filter_map(|row| text(row,"id").map(str::to_owned)).collect())
    }

    async fn pid_holders(
        &self,
        pid: u32,
        process: &str,
        observed: Option<&Observation>,
    ) -> Result<Vec<String>, RpcError> {
        Ok(self
            .store
            .all(
                "SELECT id,session FROM endpoints WHERE session >= ? AND session < ?
             AND kind = 'agent' AND remote IS NULL
             AND substr(handle,1,6) != '_gone_' AND substr(handle,1,5) != 'gone:'",
                &[
                    SqlValue::Text(format!("pid:{pid}:")),
                    SqlValue::Text(format!("pid:{pid};")),
                ],
            )
            .await?
            .iter()
            .filter(|r| {
                text(r, "session").is_some_and(|k| k == process || plausible_start(k, observed))
            })
            .filter_map(|r| text(r, "id").map(str::to_owned))
            .collect())
    }

    pub(crate) async fn session_proof(
        &self,
        input: SessionInput<'_>,
    ) -> Result<Option<SessionProof>, RpcError> {
        let SessionInput {
            call,
            process,
            hint,
            key,
            reported,
            event,
            target,
        } = input;
        let token_only = call == SessionCall::Resume && process.is_none();
        let process = if token_only {
            target.and_then(|r| text(r, "process"))
        } else {
            process
        };
        let Some(process) = process.filter(|p| crate::claims::process_key(p, true)) else {
            return Ok(None);
        };
        if key.is_some_and(|k| k.starts_with("sub:")) {
            return Ok(None);
        }
        let key = key.filter(|s| !s.is_empty());
        let pid = start_key::full_pid(process).filter(|_| start_key::recognized(HOST, process));
        let rows = self.session_cohort(process, pid).await?;
        let exact: Vec<_> = rows
            .iter()
            .filter(|r| text(r, "process") == Some(process))
            .cloned()
            .collect();
        let cohort: Vec<_> = exact.iter().filter(|r| session_candidate(r)).collect();
        if cohort.len() > 2 {
            return Ok(None);
        }
        let sessions = self.state.surface_sessions();
        let target_id = target.and_then(|r| text(r, "id"));
        let target_matches = |r: &Row| target_id.is_none() || text(r, "id") == target_id;
        let mut proof = SessionProof {
            call,
            process: process.into(),
            key: key.map(str::to_owned),
            reported: event.or(reported).map(str::to_owned),
            before: Vec::new(),
            holders: match key {
                Some(key) => self.session_holders(key).await?,
                None => Vec::new(),
            },
            selected: None,
            direct: false,
            observed: None,
            alternatives: false,
            resolved: None,
            occupied: false,
            hint: hint.map(str::to_owned),
            near_ok: false,
            token_only,
            literal_id: target
                .filter(|r| !token_only && text(r, "process") == Some(process))
                .and(target_id)
                .map(str::to_owned),
        };
        if cohort.len() == 2
            && call == SessionCall::Claim
            && key.is_some()
            && let Some(pair) = session_pair(&cohort, &sessions, None, reported, &[], None)
            && key == Some(pair.key.as_str())
            && proof.holders.iter().all(|id| pair.includes(id))
            && self.merge_graph(&pair).await?.is_some()
        {
            proof.selected = Some(pair);
        }
        if let Some(pid) = pid
            && cohort.len() < 2
        {
            let derived = key.is_none_or(|k| k == process);
            let mut possible: Vec<_> = rows
                .iter()
                .filter(|r| {
                    session_candidate(r)
                        && text(r, "process").is_some_and(|p| start_key::recognized(HOST, p))
                })
                .collect();
            let alternate = possible.iter().any(|r| text(r, "process") != Some(process));
            let literal = target.or_else(|| cohort.first().copied());
            let reported = reported.or(event);
            let agrees = event.is_none() || event == reported;
            let consistent =
                agrees && literal.is_none_or(|r| consistent_sessions([r], &sessions, reported));
            let checked = literal
                .and_then(|r| text(r, "process_key"))
                .is_some_and(|key| {
                    token_only
                        || (hint.is_none_or(|h| h == key)
                            && self
                                .state
                                .checked_starts
                                .get(process)
                                .is_some_and(|k| k == key))
                });
            if (derived && alternate) || (consistent && !checked) {
                proof.observed = crate::procs::sample(pid);
            }
            let o = proof.observed.as_ref();
            possible.retain(|r| {
                text(r, "process").is_some_and(|p| {
                    p == process
                        || plausible_start(p, o)
                        || start_key::same_instance(
                            HOST,
                            process,
                            hint,
                            p,
                            text(r, "process_key"),
                            None,
                            false,
                        )
                })
            });
            let occupied = if derived {
                self.pid_holders(pid, process, o).await?
            } else {
                Vec::new()
            };
            proof.occupied = occupied.iter().any(|id| Some(id.as_str()) != target_id);
            proof.alternatives = o.is_some() && alternate && possible.len() > 1;
            proof.near_ok = agrees && literal.is_some_and(|r| equal_report(r, &sessions, reported));
            if derived && alternate && agrees {
                match *possible.as_slice() {
                    [row] if target_matches(row) => {
                        let p = text(row, "process").unwrap_or_default();
                        let accepted = text(row, "process_key");
                        let near = equal_report(row, &sessions, reported);
                        if p != process
                            && !conflicts(row, p)
                            && o.is_none_or(|o| accepted.is_none_or(|key| key == o.key))
                            && occupied
                                .iter()
                                .all(|id| Some(id.as_str()) == text(row, "id"))
                            && consistent_sessions([row], &sessions, reported)
                            && (start_key::carried(HOST, p, accepted).is_some()
                                || o.is_some_and(|o| old_enough(row, o)))
                            && start_key::same_instance(HOST, process, hint, p, accepted, o, near)
                        {
                            proof.near_ok = near;
                            proof.resolved = Some(row.clone());
                        }
                    }
                    [first, second] if text(first, "process") != text(second, "process") => {
                        let owner = if call == SessionCall::Hook {
                            target_id.or_else(|| {
                                [first, second]
                                    .into_iter()
                                    .find(|r| !tool_holder(r))
                                    .and_then(|r| text(r, "id"))
                            })
                        } else {
                            None
                        };
                        if let Some(o) = o
                            && start_key::canonical(HOST, process, hint, Some(o), true).is_some()
                            && let Some(pair) =
                                session_pair(&possible, &sessions, owner, reported, &[], Some(o))
                            && proof.pair_age_ok(first, second, o)
                            && occupied.iter().all(|id| pair.includes(id))
                            && target_id.is_none_or(|id| pair.includes(id))
                        {
                            let wanted = target_id.unwrap_or(if call == SessionCall::Hook {
                                &pair.hook
                            } else {
                                &pair.tool
                            });
                            let direct = call == SessionCall::Claim && wanted == pair.hook;
                            if call == SessionCall::Claim
                                && (key.is_none()
                                    || (direct && self.merge_graph(&pair).await?.is_none()))
                            {
                                proof.before = exact;
                                return Ok(Some(proof));
                            }
                            proof.near_ok = true;
                            proof.resolved = possible
                                .iter()
                                .copied()
                                .find(|r| text(r, "id") == Some(wanted))
                                .cloned();
                            proof.before = vec![first.clone(), second.clone()];
                            proof.selected = Some(pair);
                            return Ok(Some(proof));
                        }
                    }
                    _ => {}
                }
            }
        }
        proof.before = exact;
        Ok(Some(proof))
    }

    pub(crate) async fn reconcile(
        &mut self,
        proof: SessionProof,
        trigger: &mut Row,
        created: bool,
    ) -> Result<Option<SessionMerge>, RpcError> {
        if !session_agent(trigger) {
            return Ok(None);
        }
        if let Some(key) = proof.verified_key(trigger, created)
            && consistent_sessions(
                [&*trigger],
                &self.state.surface_sessions(),
                proof.reported.as_deref(),
            )
        {
            if text(trigger, "process_key") != Some(key) {
                self.store
                    .all(
                        "UPDATE endpoints SET process_key = ? WHERE id = ?",
                        &[opt(Some(key)), opt(text(trigger, "id"))],
                    )
                    .await?;
                trigger.insert("process_key".into(), SqlValue::Text(key.into()));
            }
            if self.state.checked_starts.len() >= 4096 {
                self.state.checked_starts.clear();
            }
            if let Some(process) = text(trigger, "process") {
                self.state.checked_starts.insert(process.into(), key.into());
            }
        }
        let id = text(trigger, "id").ok_or_else(RpcError::internal)?;
        let skew = proof.skew();
        if proof.alternatives && !skew {
            return Ok(None);
        }
        if skew {
            if !proof.admits(trigger) {
                return Ok(None);
            }
        } else if text(trigger, "process") != Some(proof.process.as_str()) {
            return Ok(None);
        }
        let observation = proof.observed.as_ref().filter(|_| skew);
        let mut rows = self
            .session_cohort(&proof.process, observation.map(|o| o.pid))
            .await?;
        if skew {
            rows.retain(|r| text(r, "process").is_some_and(|p| plausible_start(p, observation)));
        }
        // The connecting claim can be the hook endpoint's only tool connection.
        let direct = proof.direct;
        if proof.call != SessionCall::Hook {
            let Some(current) = rows.iter_mut().find(|r| text(r, "id") == Some(id)) else {
                return Ok(None);
            };
            let connections = integer(current, "connections").unwrap_or(0);
            if direct {
                if connections != 0
                    || text(current, "token_hash").is_none()
                    || proof.selected.as_ref().is_none_or(|p| p.hook != id)
                {
                    return Ok(None);
                }
                current.insert("token_hash".into(), SqlValue::Null);
            } else {
                current.insert("connections".into(), SqlValue::Int(connections + 1));
            }
        }
        let cohort: Vec<_> = rows.iter().filter(|r| session_candidate(r)).collect();
        let surfaces = self.state.surface_sessions();
        let hook = (proof.call == SessionCall::Hook).then_some(id);
        let Some(pair) = session_pair(
            &cohort,
            &surfaces,
            hook,
            proof.reported.as_deref(),
            &proof.before,
            observation,
        ) else {
            return Ok(None);
        };
        if !pair.includes(id)
            || (proof.call != SessionCall::Hook && !direct && pair.tool != id)
            || (!skew && proof.key.as_ref().is_some_and(|key| *key != pair.key))
            || proof.selected.as_ref().is_some_and(|p| p != &pair)
            || proof.holders.iter().any(|other| !pair.includes(other))
            || self
                .session_holders(&pair.key)
                .await?
                .iter()
                .any(|other| !pair.includes(other))
        {
            return Ok(None);
        }
        if let Some(o) = observation {
            let prior = |id: &str| proof.before.iter().find(|r| text(r, "id") == Some(id));
            let (Some(a), Some(b)) = (prior(&pair.tool), prior(&pair.hook)) else {
                return Ok(None);
            };
            if !proof.pair_age_ok(a, b, o)
                || !verified_row(a, o)
                || !verified_row(b, o)
                || self
                    .pid_holders(o.pid, &proof.process, Some(o))
                    .await?
                    .iter()
                    .any(|id| !pair.includes(id))
            {
                return Ok(None);
            }
        }
        for old in &proof.before {
            if pair.includes(text(old, "id").unwrap_or_default()) {
                if !session_agent(old)
                    || (!skew && conflicts(old, &pair.key))
                    || (skew
                        && !cohort.iter().any(|r| {
                            text(r, "id") == text(old, "id")
                                && text(r, "process") == text(old, "process")
                                && integer(r, "created_at") == integer(old, "created_at")
                        }))
                    || (text(old, "id") == Some(pair.hook.as_str())
                        && (tool_holder(old) || integer(old, "wakers").unwrap_or(0) > 0))
                {
                    return Ok(None);
                }
            } else if session_candidate(old) {
                return Ok(None);
            }
        }
        let a = self.must_endpoint(&pair.tool).await?;
        let b = self.must_endpoint(&pair.hook).await?;
        let Some((graph, world)) = self.merge_graph(&pair).await? else {
            // Only a live binding routes the next hook back to its endpoint.
            if !skew
                && pair.tool == id
                && text(&a, "session") == Some(pair.key.as_str())
                && text(&b, "session").is_none()
                && !proof.before.iter().any(|row| {
                    text(row, "id") == Some(id) && text(row, "session") == Some(pair.key.as_str())
                })
            {
                self.store
                    .all(
                        "UPDATE endpoints SET session = CASE WHEN id = ? THEN ? END WHERE id IN (?, ?)",
                        &[opt(Some(&pair.hook)), opt(Some(&pair.key)), opt(Some(id)), opt(Some(&pair.hook))],
                    )
                    .await?;
                trigger.insert("session".into(), SqlValue::Null);
            }
            return Ok(None);
        };
        let mut offline = Vec::new();
        for c in self.state.connections.values().filter(|c| c.watching) {
            if self
                .viewer_of(c.id)
                .is_none_or(|v| world.visible_row(&v, &pair.tool))
            {
                offline.push((c.id, address(&a)));
            }
        }
        drop(world);
        let winner: &Row = if proof.call == SessionCall::Claim {
            trigger
        } else {
            &a
        };
        self.merge_session(
            &pair,
            &a,
            &b,
            winner,
            graph,
            proof.call != SessionCall::Hook,
        )
        .await?;
        let row = self.must_endpoint(&pair.hook).await?;
        let tool_process = text(&a, "process").map(str::to_owned);
        Ok(Some(SessionMerge {
            pair,
            tool_process,
            tool_epoch: integer(&a, "report_epoch"),
            offline,
            row,
        }))
    }

    pub(crate) fn apply_merge(&mut self, merged: &SessionMerge) {
        let pair = &merged.pair;
        if pair.process_key.is_some()
            && let (Some(from), Some(process)) =
                (merged.tool_process.as_deref(), text(&merged.row, "process"))
        {
            self.state.align_process(&pair.tool, from, process);
        }
        self.state.rebind(
            &pair.tool,
            &pair.hook,
            address(&merged.row),
            merged.tool_epoch,
            integer(&merged.row, "report_epoch"),
        );
        for (conn, from) in &merged.offline {
            let event = json!({"type":"presence","endpoint":from,"presence":"offline"});
            self.state
                .notify_watcher(*conn, event, crate::core::timestamp(now_ms()));
        }
        self.note_membership(&merged.row, Some(&pair.key), true);
        self.bridge_resync();
    }

    pub(crate) async fn report_merge(&mut self, id: &str) -> Result<(), RpcError> {
        self.presence_moved(id, true, true).await?;
        for sub in self.subagents_of(id).await? {
            self.presence_moved(&sub, true, false).await?;
        }
        Ok(())
    }
}

pub(crate) struct MergeGraph {
    compatible: bool,
    detach: bool,
    move_pause: bool,
    root: String,
    depth: i64,
    descendants: Vec<(String, i64)>,
}

#[derive(Default)]
pub(crate) struct SessionTree {
    children: std::collections::HashMap<String, Vec<String>>,
    parents: std::collections::HashMap<String, Vec<String>>,
    aliases: HashSet<String>,
    paused: bool,
    selectors: crate::policy::SessionSelectors,
}

fn compatible_rules(tool: &Row, hook: &Row) -> bool {
    let (Some(left), Some(right)) = (text(tool, "rules"), text(hook, "rules")) else {
        return true;
    };
    left == right
        || matches!(
            (serde_json::from_str::<Value>(left), serde_json::from_str::<Value>(right)),
            (Ok(left), Ok(right)) if left == right
        )
}

// Cap ids are local to the row. Preserve each issuer's restrictions, including selector bindings.
fn preserves_caps(tool: &Row, hook: &Row) -> bool {
    if text(tool, "caps") == text(hook, "caps") {
        return true;
    }
    let tool = caps_of(tool);
    let hook = caps_of(hook);
    tool.caps.iter().all(|a| {
        hook.caps.iter().any(|b| {
            b.dir == a.dir && b.by == a.by && b.sels.iter().all(|entry| a.sels.contains(entry))
        })
    }) && hook.allow.iter().all(|(key, entries)| {
        entries
            .iter()
            .all(|entry| tool.allow.get(key).is_some_and(|prev| prev.contains(entry)))
    }) && hook
        .lifted
        .iter()
        .flatten()
        .all(|dir| tool.lifted.as_ref().is_some_and(|prev| prev.contains(dir)))
}

impl SessionTree {
    pub(crate) fn project(
        &self,
        world: &crate::world::World,
        pair: &SessionPair,
    ) -> Option<MergeGraph> {
        let (old, id) = (pair.tool.as_str(), pair.hook.as_str());
        let a = world.row(old)?;
        let b = world.row(id)?;
        if self.aliases.contains(text(a, "handle")?) {
            return None;
        }
        let mut path = HashSet::new();
        let mut next = text(b, "parent_ep");
        let mut root = b;
        let mut detach = false;
        let mut depth = 0;
        while let Some(parent) = next {
            if parent == id || !path.insert(parent) {
                return None;
            }
            let row = world.row(parent)?;
            if parent == old {
                detach = true;
                root = b;
                depth = 0;
            } else {
                root = row;
                depth += 1;
            }
            next = text(row, "parent_ep");
        }
        let place = if detach { a } else { b };
        let fits = |child: &str, parent: Option<&str>| {
            self.parents
                .get(child)
                .into_iter()
                .flatten()
                .all(|under| Some(if under == old { id } else { under.as_str() }) == parent)
        };
        let parent = text(place, "parent_ep");
        let different = text(a, "caps") != text(b, "caps");
        if depth > 32 || !fits(old, parent) || !fits(id, parent) {
            return None;
        }
        let mut caps_compatible = preserves_caps(a, b);
        if different && self.parents.contains_key(old) && !caps_of(a).caps.is_empty() {
            caps_compatible = false;
        }
        if world.defaults.child_default == "inherit" {
            let inherited = |ep: &str| {
                world
                    .node_of(ep)
                    .is_some_and(|node| node.caps.caps.iter().any(|cap| cap.by == "inherited"))
            };
            let moved = self
                .children
                .get(old)
                .is_some_and(|children| children.iter().any(|child| child != id));
            if (text(a, "parent_ep") != parent && inherited(old)) || (detach && inherited(id)) {
                caps_compatible = false;
            }
            if moved {
                let from = world.node_of(old)?;
                let limited = !from.caps.caps.is_empty()
                    || !from.policy.is_empty()
                    || from
                        .groups
                        .iter()
                        .any(|g| g.r#in.is_some() || g.out.is_some());
                if different && limited {
                    caps_compatible = false;
                }
            }
        }
        let mut descendants = Vec::new();
        let mut pending = vec![(id, depth)];
        let mut visited = HashSet::new();
        while let Some((parent, level)) = pending.pop() {
            if !visited.insert(parent) || level > 32 {
                return None;
            }
            if parent != id {
                descendants.push((parent.to_owned(), level));
            }
            for source in [Some(parent), (parent == id).then_some(old)]
                .into_iter()
                .flatten()
            {
                for child in self.children.get(source).into_iter().flatten() {
                    if child == old || (detach && child == id) {
                        continue;
                    }
                    if !fits(child, Some(parent)) {
                        return None;
                    }
                    pending.push((child.as_str(), level + 1));
                }
            }
        }
        // Conflicting settings prevent a merge but leave a recognizable split for discovery.
        let from = world.node_of(old)?;
        let to = world.node_of(id)?;
        let mut placement = self.selectors.placement;
        placement.include_rules(from);
        placement.include_rules(to);
        let tool = &from.subject;
        let hook = &to.subject;
        let siblings = text(a, "parent_ep").is_some_and(|p| text(b, "parent_ep") == Some(p));
        let root_handle = text(root, "handle")?;
        let root_id = text(root, "id")?;
        let prior_root = text(a, "tree").unwrap_or(old);
        let same_tree = prior_root == text(b, "tree").unwrap_or(id);
        let move_pause = self.paused && same_tree && prior_root == old && detach && root_id == id;
        let bound = |name: &str| world.bound(name);
        let compatible = caps_compatible
            && (!self.paused || move_pause || (same_tree && root_id == prior_root))
            && compatible_rules(a, b)
            && (!placement.tree_relations || detach || siblings)
            && (!placement.named_fleet
                || tool.scope.as_ref().is_some_and(|s| s.root_handle == root_handle))
            && self.selectors.ordinary.iter().all(|sel| {
                matches(sel, tool, None, Some(&bound)) == matches(sel, hook, None, Some(&bound))
            })
            // The survivor may gain judge coverage but must keep the tool's coverage.
            && self.selectors.judge.iter().all(|sel| {
                !matches(sel, tool, None, Some(&bound)) || matches(sel, hook, None, Some(&bound))
            });
        Some(MergeGraph {
            compatible,
            detach,
            move_pause,
            root: root_id.into(),
            depth,
            descendants,
        })
    }
}

impl Core {
    pub(crate) async fn session_tree(
        &self,
        world: &crate::world::World,
    ) -> Result<SessionTree, RpcError> {
        let mut tree = SessionTree {
            selectors: world
                .policy
                .as_ref()
                .map(crate::policy::session_selectors)
                .unwrap_or_default(),
            ..SessionTree::default()
        };
        for row in world.agents() {
            if let (Some(parent), Some(id)) = (text(row, "parent_ep"), text(row, "id")) {
                tree.children
                    .entry(parent.into())
                    .or_default()
                    .push(id.into());
            }
        }
        for row in self
            .store
            .all(
                "SELECT used_by,under FROM grants WHERE used_by IS NOT NULL",
                &[],
            )
            .await?
        {
            if let (Some(id), Some(parent)) = (text(&row, "used_by"), text(&row, "under")) {
                tree.parents
                    .entry(id.into())
                    .or_default()
                    .push(parent.into());
            }
        }
        for row in self.store.all("SELECT handle FROM aliases", &[]).await? {
            if let Some(name) = text(&row, "handle") {
                tree.aliases.insert(name.into());
            }
        }
        Ok(tree)
    }

    async fn merge_graph(
        &self,
        pair: &SessionPair,
    ) -> Result<Option<(MergeGraph, crate::world::World)>, RpcError> {
        let world = self.world().await?;
        let (Some(tool), Some(hook)) = (world.row(&pair.tool), world.row(&pair.hook)) else {
            return Ok(None);
        };
        if self.holds_objective(tool).await?
            || objective_binding(tool)
            || objective_binding(hook)
            || self.obj_host_bound(&pair.tool, &pair.hook).await?
        {
            return Ok(None);
        }
        // A launch reserves its handle before the launcher can claim it.
        if !self
            .store
            .all(
                "SELECT 1 FROM broker_chat_launches WHERE state = 'active'
                 AND (endpoint_id IN (?, ?) OR endpoint IN (?, ?)) LIMIT 1",
                &[
                    opt(Some(&pair.tool)),
                    opt(Some(&pair.hook)),
                    opt(text(tool, "handle")),
                    opt(text(hook, "handle")),
                ],
            )
            .await?
            .is_empty()
        {
            return Ok(None);
        }
        let mut tree = self.session_tree(&world).await?;
        tree.paused = !self
            .store
            .all(
                "SELECT 1 FROM blocks WHERE pair IN (?, ?) AND until > ? LIMIT 1",
                &[
                    SqlValue::Text(format!("tree:{}", Self::tree_of(tool))),
                    SqlValue::Text(format!("tree:{}", Self::tree_of(hook))),
                    SqlValue::Int(now_ms()),
                ],
            )
            .await?
            .is_empty();
        Ok(tree
            .project(&world, pair)
            .filter(|graph| graph.compatible)
            .map(|graph| (graph, world)))
    }

    async fn merge_session(
        &self,
        pair: &SessionPair,
        a: &Row,
        b: &Row,
        winner: &Row,
        graph: MergeGraph,
        connecting: bool,
    ) -> Result<(), RpcError> {
        let (old, id) = (pair.tool.as_str(), pair.hook.as_str());
        let handle = text(a, "handle").ok_or_else(RpcError::internal)?;
        let redirect = [opt(Some(id)), opt(Some(old))];
        let connections = self
            .state
            .connections
            .values()
            .filter(|c| {
                c.counts_presence() && c.endpoint.as_deref().is_some_and(|ep| pair.includes(ep))
            })
            .count() as i64
            + i64::from(connecting);
        let wakers = self
            .state
            .connections
            .values()
            .filter(|c| c.waker.as_deref().is_some_and(|ep| pair.includes(ep)))
            .count() as i64;

        Box::pin(self.obj_before_binding(old)).await?;
        Box::pin(self.obj_before_binding(id)).await?;
        self.store
            .all(
                "UPDATE aliases SET endpoint = ? WHERE endpoint = ?",
                &redirect,
            )
            .await?;
        self.store
            .all(
                "INSERT INTO aliases (handle,endpoint,created_at) VALUES (?,?,?)",
                &[opt(Some(handle)), opt(Some(id)), SqlValue::Int(now_ms())],
            )
            .await?;
        Box::pin(self.obj_retire_in_tx(old)).await?;
        self.wake_done(old, "retired").await?;
        self.store
            .all(
                "DELETE FROM peek_turns WHERE endpoint = ?",
                &[opt(Some(old))],
            )
            .await?;
        if graph.detach {
            self.store.all("UPDATE endpoints SET parent_ep = ?,parent_addr = ?,linked = ?,link_under = ? WHERE id = ?", &[
                opt(text(a,"parent_ep")),opt(text(a,"parent_addr")), integer(a,"linked").map_or(SqlValue::Null,SqlValue::Int),
                opt(text(a,"link_under")),opt(Some(id))
            ]).await?;
        }
        self.store
            .all(
                "UPDATE endpoints SET parent_ep = ? WHERE parent_ep = ?",
                &redirect,
            )
            .await?;
        self.store
            .all(
                "UPDATE endpoints SET tree = ?,depth = ? WHERE id = ?",
                &[
                    opt((graph.depth != 0).then_some(graph.root.as_str())),
                    SqlValue::Int(graph.depth),
                    opt(Some(id)),
                ],
            )
            .await?;
        for (child, depth) in graph.descendants {
            self.store
                .all(
                    "UPDATE endpoints SET tree = ?,depth = ? WHERE id = ?",
                    &[
                        opt(Some(&graph.root)),
                        SqlValue::Int(depth),
                        opt(Some(&child)),
                    ],
                )
                .await?;
        }
        self.merge_mail(old, id).await?;
        self.merge_blocks(old, id, graph.move_pause).await?;
        self.store
            .all(
                "UPDATE OR IGNORE admins SET subject = ? WHERE subject = ?",
                &redirect,
            )
            .await?;
        self.store
            .all("DELETE FROM admins WHERE subject = ?", &[opt(Some(old))])
            .await?;
        if !self
            .store
            .all(
                "SELECT 1 AS n FROM sqlite_master WHERE type = 'table' AND name = 'judge_holds'",
                &[],
            )
            .await?
            .is_empty()
        {
            self.store
                .all(
                    "UPDATE judge_holds SET from_ep = ? WHERE from_ep = ?",
                    &redirect,
                )
                .await?;
        }
        self.transfer_references(a, id, old).await?;
        self.store
            .all("UPDATE topics SET owner = ? WHERE owner = ?", &redirect)
            .await?;
        for (table, columns) in [
            ("topic_members", "publish,added_by,at"),
            ("topic_subs", "cursor,muted,at"),
        ] {
            self.store
                .all(
                    &format!(
                        "INSERT OR IGNORE INTO {table} (topic,endpoint,{columns})
                        SELECT topic,?,{columns} FROM {table} WHERE endpoint = ?"
                    ),
                    &redirect,
                )
                .await?;
            self.store
                .all(
                    &format!("DELETE FROM {table} WHERE endpoint = ?"),
                    &[opt(Some(old))],
                )
                .await?;
        }
        self.store
            .all(
                "UPDATE groups SET tree = ? WHERE tree = ?",
                &[opt(Some(&graph.root)), opt(Some(old))],
            )
            .await?;
        self.store.all(&format!("UPDATE endpoints SET {RESET_REPORTS}, handle = ?,token_hash = NULL,session = NULL,session_key = NULL,process = NULL,process_key = NULL,
            surface = NULL,hook_seen = NULL,wake = NULL,waker_left = NULL,peek = NULL,connections = 0,wakers = 0,
            parent_ep = NULL,parent_addr = NULL,linked = NULL,link_under = NULL,tree = NULL,depth = 0 WHERE id = ?"),
            &[opt(Some(&format!("{}{old}",crate::world::GONE))), opt(Some(old))]
        ).await?;
        self.merge_reports(b, a, &pair.key).await?;
        self.store
            .all(
                "UPDATE endpoints SET token_hash = ?,surface = ?,session = ?,session_key = ?,process_key = ?,
                 wake = ?,waker_left = ?,connections = ?,wakers = ?,rules = COALESCE(rules,?),
                 title = COALESCE(title,?),title_auto = CASE WHEN title IS NULL THEN ? ELSE title_auto END,
                 status_state = COALESCE(status_state,?),status_note = CASE WHEN status_state IS NULL THEN ? ELSE status_note END,
                 peek = COALESCE(peek,?) WHERE id = ?",
                &[
                    opt(text(winner, "token_hash")),
                    opt(text(winner, "surface")),
                    opt(Some(&pair.key)),
                    opt(Some(&pair.key)),
                    opt(pair.process_key.as_deref().or_else(|| text(b, "process_key")).or_else(|| text(a, "process_key"))),
                    opt(text(a, "wake")),
                    integer(a, "waker_left").map_or(SqlValue::Null, SqlValue::Int),
                    SqlValue::Int(connections),
                    SqlValue::Int(wakers),
                    opt(text(a, "rules")),
                    opt(text(a, "title")),
                    opt(text(a, "title_auto")),
                    opt(text(a, "status_state")),
                    opt(text(a, "status_note")),
                    opt(text(a, "peek")),
                    opt(Some(id)),
                ],
            )
            .await?;
        Box::pin(self.obj_changed(&[id.into()], Impact::All)).await?;
        self.audit(
            "merge",
            Some(id),
            None,
            json!({"from":address(a),"to":address(b),"reason":"session"}),
        )
        .await
    }
}

#[cfg(test)]
mod directory_writes {
    use super::*;
    use crate::paths::Paths;
    use crate::proto::Limits;
    use crate::store::Engine;
    use std::sync::atomic::Ordering;

    pub(super) async fn open() -> Core {
        let dir =
            std::env::temp_dir().join(format!("scp-identity-{:032x}", rand::random::<u128>()));
        std::fs::create_dir(&dir).unwrap();
        let paths = Paths::new(dir.clone());
        let store = Engine::Sqlite.open(&paths.database).unwrap();
        Core::new(store, Limits::default(), paths, dir.join("policy.json"))
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn unmarked_claim_link_and_rename_only_publish_committed_changes() -> Result<(), RpcError>
    {
        let mut core = open().await;
        let conn = core.state.connect();
        let claim = json!({"claim":{"handle":"root","exact":true}});
        let epoch = core.obj_cache_epoch();
        let start = epoch.load(Ordering::Acquire);
        let result = Box::pin(crate::claims::hello_claim(
            &mut core,
            conn,
            claim.as_object().unwrap(),
        ))
        .await?;
        let id = result["endpoint"]["id"].as_str().unwrap();
        assert_eq!(epoch.load(Ordering::Acquire), start + 1);
        let row = core.must_endpoint(id).await?;
        let tx = core.obj_directory();
        let aborted = tx
            .run(async {
                Box::pin(core.move_handle(&row, "next")).await?;
                assert_eq!(text(&core.must_endpoint(id).await?, "handle"), Some("next"));
                assert_eq!(core.state.addresses[id], "local/root");
                Err::<(), _>(RpcError::internal())
            })
            .await;
        assert!(aborted.is_err());
        assert_eq!(text(&core.must_endpoint(id).await?, "handle"), Some("root"));
        assert_eq!(core.state.addresses[id], "local/root");
        let views = json!([{"address":"local/remote","kind":"agent","parent_ep":null,"depth":0}]);
        Box::pin(core.mirror("laptop", &views, false)).await?;
        let parent = core.by_remote("laptop/remote").await?.unwrap();
        let before = epoch.load(Ordering::Acquire);
        Box::pin(core.link_endpoint(&row, &parent, "session")).await?;
        let linked = core.must_endpoint(id).await?;
        assert_eq!(text(&linked, "parent_addr"), Some("laptop/remote"));
        Box::pin(core.link_endpoint(&linked, &parent, "session")).await?;
        assert_eq!(epoch.load(Ordering::Acquire), before + 1);
        let tty = core.state.connect();
        let human = core.human_id().await?;
        core.state.bind(tty, human, Mode::Human { tty: true });
        let target = json!({"endpoint":"root"});
        Box::pin(core.unlink(tty, target.as_object().unwrap())).await?;
        assert_eq!(text(&core.must_endpoint(id).await?, "parent_addr"), None);
        assert_eq!(epoch.load(Ordering::Acquire), before + 2);
        assert!(
            core.store
                .all("SELECT 1 FROM obj_review_policy WHERE space = ''", &[])
                .await?
                .is_empty()
        );
        let _ = std::fs::remove_dir_all(&core.paths.dir);
        Ok(())
    }
}

#[cfg(all(test, not(feature = "turso")))]
pub(crate) mod review_identity {
    use super::*;
    use scp_objectives::types::{ObjCaller, ObjCallerKind};

    pub(crate) async fn execute(core: &Core, sql: &str) {
        core.store.all(sql, &[]).await.expect(sql);
    }

    async fn call(core: &Core, actor: &ObjCaller, method: &str, params: Value) -> Value {
        Box::pin(core.lend(core.obj.engine.call(actor, method, params)))
            .await
            .expect(method)
    }

    pub(crate) async fn home() -> Core {
        let mut core = directory_writes::open().await;
        assert!(core.obj.engine.reviews_enabled());
        core.federation.machine = Some("desk".into());
        execute(
            &core,
            "INSERT INTO endpoints (id,handle,kind,harness,created_at,depth) VALUES
             ('ep_peer','peer','human',NULL,1,0),
             ('ep_review','review','agent','cli',1,0),
             ('ep_other','other','agent','cli',1,0),
             ('ep_child','child','agent','cli',1,0)",
        )
        .await;
        core.state
            .addresses
            .insert("ep_review".into(), "local/review".into());
        let owner = core
            .obj_caller(Some(&Actor::Human { tty: true }))
            .await
            .unwrap();
        call(
            &core,
            &owner,
            "obj_space_create",
            json!({"slug":"work","key":"WK","access":"org_write",
                   "settings":{"review":{"mode":"required","reviewer":"either"}}}),
        )
        .await;
        core
    }

    pub(crate) async fn revision(core: &Core) -> u64 {
        core.lend(async {
            let host = core.obj.engine.host().review_host().unwrap();
            host.identity_revision().unwrap()
        })
        .await
    }

    pub(crate) async fn issue(core: &Core) -> Value {
        call(
            core,
            &peer(),
            "obj_create",
            json!({"space":"work","title":"Task","kind":"issue","state":"in_progress"}),
        )
        .await
    }

    fn peer() -> ObjCaller {
        ObjCaller {
            principal: "ep_peer".into(),
            kind: ObjCallerKind::Human,
            steward: true,
            read_only: false,
        }
    }

    pub(crate) async fn rounds(core: &mut Core, reviewer: &str) {
        let reviewer = ObjCaller {
            principal: reviewer.into(),
            kind: ObjCallerKind::Agent,
            steward: false,
            read_only: false,
        };
        for approve in [false, true] {
            let item = issue(core).await;
            let history = call(core, &peer(), "obj_reviews", json!({"item":item["id"]})).await;
            let requested = call(
                core,
                &peer(),
                "obj_review_request",
                json!({"item":item["id"],"reviewer":reviewer.principal,
                       "if_version":history["version"],"if_material":history["material"],
                       "if_review":history["latest_id"]}),
            )
            .await;
            assert_eq!(requested["review"]["state"], "requested");
            if approve {
                let approved = call(
                    core,
                    &reviewer,
                    "obj_review_decide",
                    json!({"item":item["id"],"review":requested["review"]["id"],
                           "decision":"approved"}),
                )
                .await;
                assert_eq!(approved["review"]["state"], "approved");
            }
        }
        Box::pin(core.obj_flush()).await;
    }

    pub(crate) async fn history(core: &Core) -> Vec<Vec<Row>> {
        let mut all = Vec::new();
        for table in [
            "obj_spaces",
            "obj_items",
            "obj_reviews",
            "obj_review_items",
            "obj_review_policy",
            "obj_events",
            "obj_notifs",
            "obj_terms",
            "obj_idem",
            "obj_wakes",
            "messages",
            "deliveries",
        ] {
            all.push(
                core.store
                    .all(&format!("SELECT * FROM {table} ORDER BY rowid"), &[])
                    .await
                    .unwrap(),
            );
        }
        all
    }

    pub(crate) async fn dismissed(core: &Core, reviewer: &str) {
        let rows = core
            .store
            .all(
                "SELECT r.*, (SELECT count(*) FROM obj_events e WHERE e.item = r.item
             AND e.summary = 'Independent review dismissed') AS events
             FROM obj_reviews r WHERE reviewer = ? ORDER BY request_seq",
                &[opt(Some(reviewer))],
            )
            .await
            .unwrap();
        assert_eq!(rows.len(), 2);
        let controller = core.human_id().await.unwrap().unwrap();
        for row in &rows {
            assert_eq!(text(row, "state"), Some("dismissed"));
            assert_eq!(text(row, "dismissal"), Some("ineligible"));
            assert_eq!(integer(row, "events"), Some(1));
            assert_eq!(text(row, "requested_by"), Some("ep_peer"));
            assert_eq!(text(row, "reviewer_controller"), Some(controller.as_str()));
        }
        assert_eq!(text(&rows[0], "decision"), None);
        assert_eq!(text(&rows[1], "decision"), Some("approved"));
    }

    async fn terminal(core: &mut Core) -> ConnectionId {
        let conn = core.state.connect();
        let id = core.human_id().await.unwrap().unwrap();
        core.state.bind(conn, Some(id), Mode::Human { tty: true });
        conn
    }

    #[tokio::test]
    async fn link_and_unlink_reconcile_before_reversal_and_rollback() {
        let mut core = home().await;
        rounds(&mut core, "ep_review").await;
        rounds(&mut core, "ep_other").await;
        execute(
            &core,
            "UPDATE endpoints SET parent_ep = 'ep_other', tree = 'ep_other', depth = 1
                        WHERE id = 'ep_child'",
        )
        .await;
        execute(
            &core,
            "UPDATE obj_items SET last_agent = 'ep_child' WHERE id IN
                        (SELECT item FROM obj_reviews WHERE reviewer = 'ep_review')",
        )
        .await;
        let conn = terminal(&mut core).await;
        let before = history(&core).await;
        let initial = revision(&core).await;
        let tx = core.obj_directory();
        for commit in [false, true] {
            let outcome = tx
                .run(async {
                    let adopt = json!({"endpoint":"other","parent":"review"});
                    let unlink = json!({"endpoint":"other"});
                    Box::pin(core.adopt(conn, adopt.as_object().unwrap())).await?;
                    assert_eq!(revision(&core).await, initial + 1);
                    dismissed(&core, "ep_review").await;
                    dismissed(&core, "ep_other").await;
                    Box::pin(core.adopt(conn, adopt.as_object().unwrap())).await?;
                    assert_eq!(revision(&core).await, initial + 1);
                    Box::pin(core.unlink(conn, unlink.as_object().unwrap())).await?;
                    assert_eq!(revision(&core).await, initial + 2);
                    dismissed(&core, "ep_review").await;
                    if !commit {
                        return Err(RpcError::internal());
                    }
                    Ok(())
                })
                .await;
            assert_eq!(outcome.is_ok(), commit);
            if !commit {
                assert_eq!(history(&core).await, before);
                assert_eq!(revision(&core).await, initial);
            }
        }
        assert_eq!(revision(&core).await, initial + 2);
        dismissed(&core, "ep_review").await;
        dismissed(&core, "ep_other").await;
        let _ = std::fs::remove_dir_all(&core.paths.dir);
    }

    #[tokio::test]
    async fn rename_rewrites_links_without_leaking_a_rolled_back_address() {
        let mut core = home().await;
        rounds(&mut core, "ep_review").await;
        execute(
            &core,
            "UPDATE endpoints SET parent_addr = 'desk/review' WHERE id = 'ep_child'",
        )
        .await;
        execute(
            &core,
            "UPDATE endpoints SET parent_addr = 'desk/next' WHERE id = 'ep_other'",
        )
        .await;
        execute(&core, "UPDATE obj_items SET last_agent = 'ep_other'").await;
        let before = history(&core).await;
        let initial = revision(&core).await;
        let conn = terminal(&mut core).await;
        let change = json!({"endpoint":"review","handle":"next"});
        let tx = core.obj_directory();
        let result = tx
            .run(async {
                Box::pin(core.rename(conn, change.as_object().unwrap())).await?;
                assert_eq!(core.state.addresses["ep_review"], "local/review");
                assert_eq!(
                    text(&core.must_endpoint("ep_child").await?, "parent_addr"),
                    Some("desk/next")
                );
                dismissed(&core, "ep_review").await;
                Err::<(), _>(RpcError::internal())
            })
            .await;
        assert!(result.is_err());
        assert_eq!(history(&core).await, before);
        assert_eq!(revision(&core).await, initial);
        assert_eq!(core.state.addresses["ep_review"], "local/review");
        Box::pin(core.rename(conn, change.as_object().unwrap()))
            .await
            .unwrap();
        assert_eq!(core.state.addresses["ep_review"], "local/next");
        assert_eq!(revision(&core).await, initial + 1);
        let undo = json!({"endpoint":"next","handle":"review"});
        Box::pin(core.rename(conn, undo.as_object().unwrap()))
            .await
            .unwrap();
        assert_eq!(revision(&core).await, initial + 2);
        dismissed(&core, "ep_review").await;
        let _ = std::fs::remove_dir_all(&core.paths.dir);
    }

    #[tokio::test]
    async fn transfer_retires_the_old_reviewer_and_moves_its_subtree() {
        let mut core = home().await;
        rounds(&mut core, "ep_review").await;
        rounds(&mut core, "ep_other").await;
        let work = issue(&core).await;
        let item = opt(work["id"].as_str());
        core.store
            .all(
                "UPDATE obj_items SET agent = 'ep_review' WHERE id = ?",
                std::slice::from_ref(&item),
            )
            .await
            .unwrap();
        execute(
            &core,
            "UPDATE endpoints SET parent_ep = 'ep_review', tree = 'ep_review', depth = 1
                        WHERE id = 'ep_child'",
        )
        .await;
        execute(
            &core,
            "UPDATE obj_items SET last_agent = 'ep_child' WHERE id IN
                        (SELECT item FROM obj_reviews WHERE reviewer = 'ep_other')",
        )
        .await;
        let initial = revision(&core).await;
        let held = core.must_endpoint("ep_review").await.unwrap();
        let next = core.must_endpoint("ep_other").await.unwrap();
        let before = history(&core).await;
        execute(
            &core,
            "CREATE TRIGGER reject_transfer BEFORE INSERT ON audit
            WHEN NEW.event = 'take_over' BEGIN SELECT RAISE(ABORT, 'transfer failed'); END",
        )
        .await;
        assert!(
            Box::pin(core.take_over(&next, &held, "human"))
                .await
                .is_err()
        );
        assert_eq!(history(&core).await, before);
        assert_eq!(revision(&core).await, initial);
        execute(&core, "DROP TRIGGER reject_transfer").await;
        Box::pin(core.take_over(&next, &held, "human"))
            .await
            .unwrap();
        let released = core
            .store
            .all(
                "SELECT agent, last_agent FROM obj_items WHERE id = ?",
                &[item],
            )
            .await
            .unwrap();
        assert_eq!(text(&released[0], "agent"), None);
        assert_eq!(text(&released[0], "last_agent"), Some("ep_review"));
        assert_eq!(revision(&core).await, initial + 1);
        assert_eq!(
            text(&core.must_endpoint("ep_child").await.unwrap(), "parent_ep"),
            Some("ep_other")
        );
        dismissed(&core, "ep_review").await;
        dismissed(&core, "ep_other").await;
        let _ = std::fs::remove_dir_all(&core.paths.dir);
    }
}

#[cfg(test)]
pub(crate) mod repair_tests {
    use super::*;

    pub(crate) struct Split {
        pub(crate) conn: ConnectionId,
        tool: String,
        hook: String,
        process: String,
    }

    impl Split {
        /// Reuse a writer's endpoint without changing its id, incarnation or objective state.
        pub(crate) async fn new(core: &mut Core, tool: &str, hook: &str) -> Self {
            let process = format!("pid:{}:fixture", std::process::id());
            let now = SqlValue::Int(now_ms());
            for id in [tool, hook] {
                core.store
                    .all(
                        "INSERT OR IGNORE INTO endpoints (id, handle, kind, created_at)
                         VALUES (?, ?, 'agent', ?)",
                        &[opt(Some(id)), opt(Some(id)), now.clone()],
                    )
                    .await
                    .unwrap();
            }
            core.store
                .all(
                    "UPDATE endpoints SET harness = 'claude-code', process = ?, connections = 1
                     WHERE id = ?",
                    &[opt(Some(&process)), opt(Some(tool))],
                )
                .await
                .unwrap();
            core.store
                .all(
                    "UPDATE endpoints SET harness = 'claude-code', process = ?, connections = 0,
                     session = 'env:team', session_key = 'env:team', token_hash = NULL,
                     hook_seen = ?, named = ? WHERE id = ?",
                    &[opt(Some(&process)), now.clone(), now, opt(Some(hook))],
                )
                .await
                .unwrap();
            let conn = core.state.connect();
            core.state.bind(conn, Some(tool.into()), Mode::Agent);
            let wake = json!({"via": "claude-inbox"});
            core.dispatch(conn, "wake", wake.as_object().unwrap())
                .await
                .unwrap();
            Self {
                conn,
                tool: tool.into(),
                hook: hook.into(),
                process,
            }
        }

        async fn attempt(&self, core: &mut Core) {
            let conn = core.state.connect();
            let hello = json!({
                "protocol": "scp/1", "transient": true,
                "claim": {"harness": "claude-code", "process": self.process, "session": "env:team"}
            });
            let result = core
                .dispatch(conn, "hello", hello.as_object().unwrap())
                .await
                .unwrap();
            assert_eq!(result["endpoint"]["id"], self.hook);
        }

        pub(crate) async fn refused(&self, core: &mut Core) {
            self.attempt(core).await;
            let row = core.must_endpoint(&self.tool).await.unwrap();
            assert!(!crate::world::is_gone(&row));
            for sql in [
                "SELECT handle FROM aliases",
                "SELECT id FROM audit WHERE event = 'merge'",
            ] {
                assert!(core.store.all(sql, &[]).await.unwrap().is_empty(), "{sql}");
            }
            let human = core.state.connect();
            let hello = json!({"protocol": "scp/1", "human": true, "tty": true});
            core.dispatch(human, "hello", hello.as_object().unwrap())
                .await
                .unwrap();
            let list = core.dispatch(human, "list", &Map::new()).await.unwrap();
            let hook = list["endpoints"]
                .as_array()
                .unwrap()
                .iter()
                .find(|row| row["id"] == self.hook)
                .expect("hook in list");
            assert_eq!(hook["wake_note"], "split");
            assert_eq!(hook["wake_on"], address(&row));
        }

        pub(crate) async fn repaired(&self, core: &mut Core) {
            let row = core.must_endpoint(&self.tool).await.unwrap();
            let handle = text(&row, "handle").unwrap();
            self.attempt(core).await;
            let retired = core.must_endpoint(&self.tool).await.unwrap();
            assert!(crate::world::is_gone(&retired));
            let alias = core.alias_target(handle).await.unwrap();
            assert_eq!(alias.as_ref(), Some(&self.hook));
            let who = core
                .dispatch(self.conn, "whoami", &Map::new())
                .await
                .unwrap();
            assert_eq!(who["id"], self.hook);
        }
    }
}
