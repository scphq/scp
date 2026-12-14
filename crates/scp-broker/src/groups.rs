use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::Arc;

use scp_core::protocol::ScopeDirection;
use scp_core::scope::valid_group_name;
use serde_json::{Map, Value, json};

use crate::authority::Actor;
use crate::core::{Core, integer, now_ms, text, timestamp};
use crate::objectives::Impact;
use crate::proto::RpcError;
use crate::rules::{
    DIRS, Namer, cap_id, caps_json, optional, rule_get, rules_json, selector_list, set_rule,
};
use crate::state::ConnectionId;
use crate::store::{Row, SqlValue};
use crate::views::address;
use crate::world::{Defaults, Group, GroupRules, World, caps_of};
use scp_core::protocol::ErrorCode;
use scp_core::protocol::{ScopeCap, ScopePreset};
use scp_core::scope::{ScopeCaps, ScopeRules, preset_lists};

pub const FAN_OUT_MAX: usize = 32;
pub const FAN_OUT_TOTAL: usize = 64;

pub(crate) fn grant_caps(grant: &Row) -> Vec<ScopeCap> {
    let issuer = text(grant, "issuer").unwrap_or_default();
    let caps: Vec<Value> = text(grant, "caps")
        .and_then(|v| serde_json::from_str(v).ok())
        .unwrap_or_default();
    caps.into_iter()
        .filter_map(|cap| {
            Some(ScopeCap {
                id: cap_id(),
                dir: serde_json::from_value(cap.get("dir")?.clone()).ok()?,
                by: issuer.to_owned(),
                sels: serde_json::from_value(cap.get("sels")?.clone()).ok()?,
            })
        })
        .collect()
}

fn row_id(row: &Row) -> &str {
    text(row, "id").unwrap_or_default()
}

fn s(value: &str) -> SqlValue {
    SqlValue::Text(value.into())
}

pub fn group_name(value: Option<&Value>) -> Result<String, RpcError> {
    value
        .and_then(Value::as_str)
        .filter(|v| valid_group_name(v) && *v != "self")
        .map(str::to_owned)
        .ok_or_else(|| RpcError::invalid_params("a group name is lowercase letters, digits, . _ -"))
}

pub fn group_names(value: Option<&Value>, field: &str) -> Result<Vec<String>, RpcError> {
    let Some(value) = value.filter(|v| !v.is_null()) else {
        return Ok(Vec::new());
    };
    let list = value.as_array().filter(|l| l.len() <= 16).ok_or_else(|| {
        RpcError::invalid_params(format!("{field} is a list of at most 16 group names"))
    })?;
    let mut out: Vec<String> = Vec::new();
    for v in list {
        let name = group_name(Some(v))?;
        if !out.contains(&name) {
            out.push(name);
        }
    }
    Ok(out)
}

fn group_view(world: &World, group: &Group, viewer: &Row) -> Value {
    let namer = Namer::new(world, viewer);
    let mut rules = json!({});
    for dir in DIRS {
        if let Some(list) = group.rules.get(dir) {
            rules[dir.as_str()] = namer.entries(list);
        }
    }
    json!({
        "name": group.name,
        "owner": owner_name(world, &group.owner),
        "tree": group.tree.as_deref().map_or(Value::Null, |t| namer.place(t)),
        "pinned": group.pinned,
        "policy": group.policy,
        "rules": rules,
        "members": world.members_for(row_id(viewer), group).into_iter().map(address).collect::<Vec<_>>(),
    })
}

fn owner_name(world: &World, owner: &str) -> String {
    if owner == "policy" {
        owner.to_owned()
    } else {
        world.row(owner).map_or_else(|| owner.to_owned(), address)
    }
}

impl Core {
    /// A group's rules from `rules` (both directions under symmetric presets, else out), `in` and `out`; entries new to a direction carry `via`.
    fn group_rules(
        &self,
        world: &World,
        me: &Row,
        params: &Map<String, Value>,
        prev: &GroupRules,
        via: Option<&str>,
    ) -> Result<GroupRules, RpcError> {
        let mut next: HashMap<ScopeDirection, Vec<String>> = HashMap::new();
        if let Some(v) = params.get("rules") {
            for dir in world.defaults.preset_dirs() {
                next.insert(*dir, selector_list(v, "rules", true)?);
            }
        }
        for dir in DIRS {
            if let Some(v) = params.get(dir.as_str()) {
                next.insert(dir, selector_list(v, dir.as_str(), true)?);
            }
        }
        for sels in next.values() {
            self.need_groups(world, me, sels, true)?;
        }
        let mut rules = prev.clone();
        for dir in DIRS {
            let Some(sels) = next.get(&dir) else { continue };
            let before = prev.get(dir);
            let mut unique: Vec<&String> = Vec::new();
            for sel in sels {
                if !unique.contains(&sel) {
                    unique.push(sel);
                }
            }
            let entries = unique
                .into_iter()
                .map(
                    |sel| match before.and_then(|b| b.iter().find(|e| &e.sel == sel)) {
                        Some(entry) => world.rebound(entry),
                        None => world.entry(sel, before.and(via)),
                    },
                )
                .collect();
            rules.set(dir, Some(entries));
        }
        Ok(rules)
    }

    async fn join(&self, name: &str, endpoint: &str, by: &str) -> Result<(), RpcError> {
        let statement = if self.obj.reconciles_reviews() {
            "INSERT OR IGNORE INTO group_members (name, endpoint, added_by, at)
             VALUES (?, ?, ?, ?)
             RETURNING EXISTS(SELECT 1 FROM obj_review_policy WHERE space = '') AS marked"
        } else {
            "INSERT OR IGNORE INTO group_members (name, endpoint, added_by, at)
             VALUES (?, ?, ?, ?) RETURNING endpoint"
        };
        let added = self
            .store
            .all(
                statement,
                &[s(name), s(endpoint), s(by), SqlValue::Int(now_ms())],
            )
            .await?;
        if let Some(row) = added.first() {
            Box::pin(self.obj_membership_changed(row)).await?;
        }
        Ok(())
    }

    /// A member leaves, and its allowances into the group's caps, and those its membership gave, go with it.
    pub(crate) async fn leave_group(&self, name: &str, endpoint: &str) -> Result<(), RpcError> {
        let (removed, endpoint_row) = if self.obj.reconciles_reviews() {
            let rows = self
                .store
                .all(
                    "DELETE FROM group_members WHERE name = ? AND endpoint = ?
                     RETURNING EXISTS(SELECT 1 FROM obj_review_policy WHERE space = '') AS marked,
                               EXISTS(SELECT 1 FROM topic_subs) AS subscribed,
                               (SELECT caps FROM endpoints WHERE id = ?) AS caps",
                    &[s(name), s(endpoint), s(endpoint)],
                )
                .await?;
            (rows, None)
        } else {
            let row = self.endpoint(endpoint).await?;
            let rows = self
                .store
                .all(
                    "DELETE FROM group_members WHERE name = ? AND endpoint = ? RETURNING endpoint",
                    &[s(name), s(endpoint)],
                )
                .await?;
            (rows, row)
        };
        let Some(change) = removed.first() else {
            return Ok(());
        };
        Box::pin(self.obj_membership_changed(change)).await?;
        if integer(change, "subscribed") != Some(0) {
            self.prune_topics().await?;
        }
        let row = endpoint_row.as_deref().unwrap_or(change);
        if text(row, "caps").is_none() {
            return Ok(());
        }
        let mut caps = caps_of(row);
        for dir in DIRS {
            caps.allow
                .remove(&scp_core::scope::group_cap_key(name, dir));
        }
        let sel = format!("group:{name}");
        for cap in &mut caps.caps {
            cap.sels.retain(|e| !(e.member && e.sel == sel));
        }
        for entries in caps.allow.values_mut() {
            entries.retain(|e| !(e.member && e.sel == sel));
        }
        self.store
            .all(
                "UPDATE endpoints SET caps = ? WHERE id = ?",
                &[crate::rules::caps_json(&mut caps), s(endpoint)],
            )
            .await?;
        Ok(())
    }

    pub(crate) async fn drop_group(&self, name: &str) -> Result<(), RpcError> {
        let tx = self.obj_directory();
        tx.run(self.drop_group_in_tx(name)).await
    }

    async fn drop_group_in_tx(&self, name: &str) -> Result<(), RpcError> {
        for row in self
            .store
            .all(
                "SELECT endpoint FROM group_members WHERE name = ?",
                &[s(name)],
            )
            .await?
        {
            self.leave_group(name, text(&row, "endpoint").unwrap_or_default())
                .await?;
        }
        let dropped = self
            .store
            .all("DELETE FROM groups WHERE name = ? RETURNING id", &[s(name)])
            .await?;
        if !dropped.is_empty() {
            Box::pin(self.obj_changed(&[], Impact::All)).await?;
        }
        Ok(())
    }

    pub async fn group(
        &mut self,
        conn: ConnectionId,
        params: &Map<String, Value>,
    ) -> Result<Value, RpcError> {
        let actor = self.actor_of(conn)?;
        let action = params.get("action").and_then(Value::as_str).unwrap_or("");
        let me = if matches!(action, "add" | "remove")
            && actor.at_terminal()
            && self.obj.reconciles_reviews()
            && let Some(id) = self.state.connections[&conn].endpoint.as_deref()
            && let Some(row) = self.endpoint(id).await?
            && text(&row, "handle") == Some(crate::world::HUMAN_HANDLE)
        {
            row
        } else {
            Arc::new(self.actor_endpoint(&actor).await?)
        };
        let target_text = params.get("name").map(|n| {
            format!(
                "group:{}",
                n.as_str().map_or_else(|| n.to_string(), str::to_owned)
            )
        });
        self.need_tty(&actor, &me, target_text).await?;
        let world = self.world().await?;
        let me_id = row_id(&me).to_owned();
        if action == "ls" {
            return Ok(self.group_ls(&world, &me));
        }
        if action == "create" {
            return self.group_create(&world, &actor, &me, params).await;
        }
        if !matches!(
            action,
            "add" | "remove" | "rules" | "show" | "drop" | "pin" | "unpin"
        ) {
            return Err(RpcError::invalid_params(
                "action is create, add, remove, rules, ls, show, drop, pin or unpin",
            ));
        }
        let name = group_name(params.get("name"))?;
        let group = world.group_by_name(&name);
        let under_owner = action == "add"
            && group
                .as_ref()
                .is_some_and(|g| world.descendant_of(&me_id, &g.owner));
        let Some(group) = group.filter(|g| world.sees_group(&me_id, g) || under_owner) else {
            return Err(RpcError::new(
                ErrorCode::NotFound,
                format!("no group {name}"),
            ));
        };
        let detail = json!({"by": address(&me), "auth": actor.auth(), "target": format!("group:{name}"), "action": action});
        match action {
            "show" => Ok(group_view(&world, &group, &me)),
            "add" => {
                self.group_add(&world, &actor, &me, &group, params, detail)
                    .await
            }
            "remove" => {
                self.group_remove(&world, &actor, &me, &group, params, detail)
                    .await
            }
            "rules" => {
                self.group_set_rules(&world, &actor, &me, &group, params, detail)
                    .await
            }
            "drop" => self.group_drop(&world, &actor, &me, &group, detail).await,
            _ => self.group_pin(&actor, &me, &group, action, detail).await,
        }
    }

    async fn group_refused(
        &self,
        actor: &Actor,
        me: &Row,
        group: &Group,
        reason: &str,
        message: &str,
    ) -> RpcError {
        self.refused(
            actor,
            me,
            json!({"target": format!("group:{}", group.name), "reason": reason}),
            message,
        )
        .await
    }

    fn group_ls(&self, world: &World, me: &Row) -> Value {
        let me_id = row_id(me);
        let human = text(me, "kind") == Some("human");
        let mut out = Vec::new();
        for group in world.all_groups() {
            if !world.sees_group(me_id, &group) {
                continue;
            }
            out.push(json!({"name": group.name, "owner": owner_name(world, &group.owner), "members": world.members_for(me_id, &group).len(), "pinned": group.pinned, "policy": group.policy}));
            if human
                && group.policy
                && let Some(shadowed) = world.runtime_group(&group.name)
            {
                out.push(json!({"name": shadowed.name, "owner": owner_name(world, &shadowed.owner), "members": world.runtime_members(&shadowed.name).len(), "pinned": shadowed.pinned, "policy": false, "ignored": "a policy group has this name"}));
            }
        }
        json!(out)
    }

    async fn group_create(
        &self,
        world: &World,
        actor: &Actor,
        me: &Row,
        params: &Map<String, Value>,
    ) -> Result<Value, RpcError> {
        let name = group_name(params.get("name"))?;
        if let Some(taken) = world.group_by_name(&name) {
            let owner = if taken.policy {
                "the policy file".to_owned()
            } else {
                Namer::new(world, me)
                    .place(&taken.owner)
                    .as_str()
                    .map_or_else(|| "another endpoint".to_owned(), str::to_owned)
            };
            return Err(RpcError::invalid_params(format!(
                "group {name} is owned by {owner}; pick another name"
            )));
        }
        let rules = self.group_rules(world, me, params, &GroupRules::default(), None)?;
        let now = now_ms();
        let agent = text(me, "kind") == Some("agent");
        let tree = agent.then(|| text(me, "tree").unwrap_or(row_id(me)).to_owned());
        let id = format!("grp_{now:x}{}", &crate::claims::token("g")[2..14]);
        let tx = self.obj_directory();
        tx.run(async {
            self.store
                .all(
                    "INSERT INTO groups (name, owner, tree, rules, pinned, created_at, id) VALUES (?, ?, ?, ?, 0, ?, ?)",
                    &[s(&name), s(row_id(me)), crate::views::opt(tree.as_deref()), s(&json!(rules).to_string()), SqlValue::Int(now), s(&id)],
                )
                .await?;
            Box::pin(self.obj_changed(&[], Impact::All)).await?;
            self.audit("scope_group", Some(row_id(me)), None, json!({"by": address(me), "auth": actor.auth(), "target": format!("group:{name}"), "action": "create", "after": rules}))
                .await?;
            let world = self.world().await?;
            let group = world.group_by_name(&name).ok_or_else(RpcError::internal)?;
            Ok(group_view(&world, &group, me))
        })
        .await
    }

    fn local_member<'a>(&self, world: &'a World, actor: &Actor, value: &str) -> Option<&'a Row> {
        if !actor.at_terminal() || !self.obj.reconciles_reviews() {
            return None;
        }
        let handle = scp_core::address::without_local(value.trim());
        if !crate::claims::valid_handle(handle) {
            return None;
        }
        world.by_handle(handle).filter(|row| {
            Self::is_local_row(row)
                && text(row, "kind") == Some("agent")
                && text(row, "caps").is_none()
                && text(row, "parent_ep").is_none()
        })
    }

    async fn audit_membership(
        &self,
        target: &Row,
        mut detail: Value,
        cached: bool,
    ) -> Result<(), RpcError> {
        detail["endpoint"] = json!(address(target));
        if !cached {
            return self
                .audit("scope_group", Some(row_id(target)), None, detail)
                .await;
        }
        // The snapshot preceded BEGIN IMMEDIATE. A stale target must roll back the membership too.
        let rows = self
            .store
            .all(
                "INSERT INTO audit (at, event, endpoint, detail)
                 SELECT ?, 'scope_group', id, ? FROM endpoints
                 WHERE id = ? AND handle = ? AND kind = 'agent' AND remote IS NULL
                   AND caps IS NULL AND parent_ep IS NULL RETURNING id",
                &[
                    SqlValue::Int(now_ms()),
                    SqlValue::Text(detail.to_string()),
                    s(row_id(target)),
                    crate::views::opt(text(target, "handle")),
                ],
            )
            .await?;
        if rows.is_empty() {
            return Err(RpcError::new(
                ErrorCode::Unavailable,
                "group member changed",
            ));
        }
        Ok(())
    }

    async fn group_add(
        &self,
        world: &World,
        actor: &Actor,
        me: &Row,
        group: &Group,
        params: &Map<String, Value>,
        detail: Value,
    ) -> Result<Value, RpcError> {
        if group.policy {
            return Err(self
                .group_refused(
                    actor,
                    me,
                    group,
                    "policy group",
                    "the policy file sets this group's members",
                )
                .await);
        }
        let endpoint = optional(params, "endpoint")?;
        let cached = endpoint
            .as_deref()
            .and_then(|v| self.local_member(world, actor, v));
        let target = match (cached, endpoint) {
            (Some(row), _) => Cow::Borrowed(row),
            (_, None) => Cow::Borrowed(me),
            (_, Some(value)) => Cow::Owned(self.scope_target(world, me, &value).await?),
        };
        if text(&target, "kind") != Some("agent") {
            return Err(RpcError::invalid_params("only agent endpoints join groups"));
        }
        let (me_id, id) = (row_id(me), row_id(&target));
        if id != me_id && actor.narrow_only() {
            return Err(self
                .group_refused(
                    actor,
                    me,
                    group,
                    "narrow only",
                    "adding another endpoint to a group needs an authenticated session",
                )
                .await);
        }
        let ok = if id == me_id {
            id == group.owner || world.descendant_of(id, &group.owner)
        } else {
            world.is_human(me_id)
                || (me_id == group.owner && world.descendant_of(id, me_id))
                || world.administers_id(me_id, id)
        };
        if !ok {
            return Err(self
                .group_refused(
                    actor,
                    me,
                    group,
                    "no authority",
                    &format!("no authority to add {} to {}", address(&target), group.name),
                )
                .await);
        }
        let tx = self.obj_directory();
        let terminal = (actor.at_terminal() && self.obj.reconciles_reviews()).then_some(me_id);
        tx.run_with_terminal(terminal, async {
            self.join(&group.name, id, me_id).await?;
            // A membership can widen other limits, never the joining group's own caps.
            let widen = id != me_id
                && world.authority(me_id, id)
                && (self.policy.is_some()
                    || text(&target, "caps").is_some()
                    || text(&target, "parent_ep").is_some()
                    || !world.groups_of(id).is_empty());
            let allowance = widen.then(|| detail.clone());
            self.audit_membership(&target, detail, cached.is_some())
                .await?;
            if let Some(mut row) = allowance {
                let sel = vec![format!("group:{}", group.name)];
                let lists = HashMap::from([
                    (ScopeDirection::In, sel.clone()),
                    (ScopeDirection::Out, sel),
                ]);
                row["via"] = json!(address(me));
                row["target"] = json!(address(&target));
                row["group"] = json!(group.name);
                self.allow_into(me, &target, &lists, row, Some(&group.name))
                    .await?;
            }
            Ok(json!({"name": group.name, "endpoint": address(&target), "member": true}))
        })
        .await
    }

    /// Whether `me` may loosen the group's caps on every runtime member.
    fn loosens_all(&self, world: &World, me: &Row, group: &Group) -> bool {
        let me_id = row_id(me);
        world.runtime_members(&group.name).iter().all(|row| {
            let id = row_id(row);
            (id == me_id || world.authority(me_id, id))
                && world.may_loosen(
                    me_id,
                    id,
                    &format!("group:{}", group.name),
                    Some(&group.owner),
                )
        })
    }

    async fn group_remove(
        &self,
        world: &World,
        actor: &Actor,
        me: &Row,
        group: &Group,
        params: &Map<String, Value>,
        detail: Value,
    ) -> Result<Value, RpcError> {
        if group.policy {
            return Err(self
                .group_refused(
                    actor,
                    me,
                    group,
                    "policy group",
                    "the policy file sets this group's members",
                )
                .await);
        }
        let me_id = row_id(me);
        let endpoint = optional(params, "endpoint")?;
        let cached = endpoint
            .as_deref()
            .and_then(|v| self.local_member(world, actor, v))
            .filter(|r| world.is_member(&group.name, row_id(r)));
        let named = match (cached, &endpoint, world.stewards(me_id, group)) {
            (Some(row), _, _) => Some(Cow::Borrowed(row)),
            (_, Some(value), true) => self.lookup(value).await.ok().map(Cow::Owned),
            _ => None,
        };
        let target = match named.filter(|r| world.is_member(&group.name, row_id(r))) {
            Some(row) => row,
            None => match &endpoint {
                None => Cow::Borrowed(me),
                Some(value) => Cow::Owned(self.scope_target(world, me, value).await?),
            },
        };
        let id = row_id(&target);
        if !world.is_member(&group.name, id) {
            return Err(RpcError::new(
                ErrorCode::NotFound,
                format!("{} is not in {}", address(&target), group.name),
            ));
        }
        if group.rules.ruled() {
            if actor.narrow_only() {
                return Err(self.group_refused(actor, me, group, "narrow only", "removing a member lifts the group's caps: it needs an authenticated session").await);
            }
            if !world.authority(me_id, id)
                || !world.may_loosen(
                    me_id,
                    id,
                    &format!("group:{}", group.name),
                    Some(&group.owner),
                )
            {
                return Err(self
                    .group_refused(
                        actor,
                        me,
                        group,
                        "no authority",
                        &format!(
                            "removing {} from {} lifts its caps, which needs widening authority",
                            address(&target),
                            group.name
                        ),
                    )
                    .await);
            }
        } else if id != me_id
            && !world.is_human(me_id)
            && me_id != group.owner
            && !world.authority(me_id, id)
        {
            return Err(self
                .group_refused(
                    actor,
                    me,
                    group,
                    "no authority",
                    &format!("no authority over {}", address(&target)),
                )
                .await);
        }
        let tx = self.obj_directory();
        let terminal = (actor.at_terminal() && self.obj.reconciles_reviews()).then_some(me_id);
        tx.run_with_terminal(terminal, async {
            self.leave_group(&group.name, id).await?;
            self.audit_membership(&target, detail, cached.is_some())
                .await?;
            Ok(json!({"name": group.name, "endpoint": address(&target), "member": false}))
        })
        .await
    }

    async fn group_set_rules(
        &self,
        world: &World,
        actor: &Actor,
        me: &Row,
        group: &Group,
        params: &Map<String, Value>,
        detail: Value,
    ) -> Result<Value, RpcError> {
        if group.policy {
            return Err(self
                .group_refused(
                    actor,
                    me,
                    group,
                    "policy group",
                    "the policy file sets this group's rules",
                )
                .await);
        }
        let me_id = row_id(me);
        if !world.stewards(me_id, group) {
            return Err(self
                .group_refused(
                    actor,
                    me,
                    group,
                    "no authority",
                    &format!(
                        "only the owner, its ancestors, an admin or the human change {}'s rules",
                        group.name
                    ),
                )
                .await);
        }
        let via = if world.is_human(me_id) {
            "human"
        } else {
            me_id
        };
        let rules = self.group_rules(world, me, params, &group.rules, Some(via))?;
        let widened = DIRS.iter().any(|dir| {
            group
                .rules
                .get(*dir)
                .is_some_and(|before| match rules.get(*dir) {
                    None => true,
                    Some(after) => after
                        .iter()
                        .any(|e| !before.iter().any(|b| b.sel == e.sel && b.group == e.group)),
                })
        });
        if widened && actor.narrow_only() {
            return Err(self
                .group_refused(
                    actor,
                    me,
                    group,
                    "narrow only",
                    "loosening a group needs an authenticated session",
                )
                .await);
        }
        if widened && !self.loosens_all(world, me, group) {
            return Err(self.group_refused(actor, me, group, "no authority", &format!("loosening {} lifts caps on its members, which needs widening authority over each", group.name)).await);
        }
        let tx = self.obj_directory();
        tx.run(async {
            self.store
                .all(
                    "UPDATE groups SET rules = ? WHERE name = ?",
                    &[s(&json!(rules).to_string()), s(&group.name)],
                )
                .await?;
            if rules != group.rules {
                Box::pin(self.obj_changed(&[], Impact::All)).await?;
            }
            let mut row = detail;
            if widened {
                row["via"] = json!(address(me));
            }
            row["before"] = json!(group.rules);
            row["after"] = json!(rules);
            self.audit("scope_group", Some(me_id), None, row).await?;
            let world = self.world().await?;
            let fresh = world
                .group_by_name(&group.name)
                .ok_or_else(RpcError::internal)?;
            Ok(group_view(&world, &fresh, me))
        })
        .await
    }

    async fn group_drop(
        &self,
        world: &World,
        actor: &Actor,
        me: &Row,
        group: &Group,
        detail: Value,
    ) -> Result<Value, RpcError> {
        if group.policy {
            return Err(self
                .group_refused(
                    actor,
                    me,
                    group,
                    "policy group",
                    "the policy file defines this group",
                )
                .await);
        }
        if !world.stewards(row_id(me), group) {
            return Err(self
                .group_refused(
                    actor,
                    me,
                    group,
                    "no authority",
                    &format!(
                        "only the owner, its ancestors, an admin or the human drop {}",
                        group.name
                    ),
                )
                .await);
        }
        let ruled = group.rules.ruled();
        if ruled && actor.narrow_only() {
            return Err(self
                .group_refused(
                    actor,
                    me,
                    group,
                    "narrow only",
                    "dropping a group lifts its caps: it needs an authenticated session",
                )
                .await);
        }
        if ruled && !self.loosens_all(world, me, group) {
            return Err(self.group_refused(actor, me, group, "no authority", &format!("dropping {} lifts caps on its members, which needs widening authority over each", group.name)).await);
        }
        let tx = self.obj_directory();
        tx.run(async {
            self.drop_group_in_tx(&group.name).await?;
            self.audit("scope_group", Some(row_id(me)), None, detail)
                .await?;
            Ok(json!({"name": group.name, "dropped": true}))
        })
        .await
    }

    async fn group_pin(
        &self,
        actor: &Actor,
        me: &Row,
        group: &Group,
        action: &str,
        detail: Value,
    ) -> Result<Value, RpcError> {
        if !actor.at_terminal() {
            return Err(self
                .group_refused(
                    actor,
                    me,
                    group,
                    "human only",
                    "only the human at a terminal pins a group",
                )
                .await);
        }
        if group.policy {
            return Err(RpcError::invalid_params("a policy group is always pinned"));
        }
        let tx = self.obj_directory();
        tx.run(async {
            self.store
                .all(
                    "UPDATE groups SET pinned = ? WHERE name = ?",
                    &[SqlValue::Int(i64::from(action == "pin")), s(&group.name)],
                )
                .await?;
            self.audit("scope_group", Some(row_id(me)), None, detail)
                .await?;
            let world = self.world().await?;
            let fresh = world
                .group_by_name(&group.name)
                .ok_or_else(RpcError::internal)?;
            Ok(group_view(&world, &fresh, me))
        })
        .await
    }

    /// Admins of a tree or a group: granted and revoked by the human at a terminal; an agent lists its own, a row of a dropped group as stale.
    pub async fn admin(
        &mut self,
        conn: ConnectionId,
        params: &Map<String, Value>,
    ) -> Result<Value, RpcError> {
        let actor = self.actor_of(conn)?;
        let me = self.actor_endpoint(&actor).await?;
        let subject_text = params
            .get("subject")
            .map(|v| v.as_str().map_or_else(|| v.to_string(), str::to_owned));
        self.need_tty(&actor, &me, subject_text.clone()).await?;
        let action = params.get("action").and_then(Value::as_str).unwrap_or("");
        let agent = text(&me, "kind") == Some("agent");
        if action == "ls" {
            let rows = if agent {
                self.store.all("SELECT * FROM admins WHERE revoked_at IS NULL AND subject = ? ORDER BY granted_at", &[s(row_id(&me))]).await?
            } else {
                self.store
                    .all(
                        "SELECT * FROM admins WHERE revoked_at IS NULL ORDER BY granted_at",
                        &[],
                    )
                    .await?
            };
            return self.admins_listed(rows).await;
        }
        if action != "grant" && action != "revoke" {
            return Err(RpcError::invalid_params("action is grant, revoke or ls"));
        }
        if !actor.at_terminal() {
            return Err(self
                .refused(
                    &actor,
                    &me,
                    json!({"target": subject_text, "reason": "human only"}),
                    "only the human at a terminal grants or revokes admins",
                )
                .await);
        }
        let subject = self.lookup(&subject_text.unwrap_or_default()).await?;
        if text(&subject, "kind") != Some("agent") {
            return Err(RpcError::invalid_params("an admin is an agent endpoint"));
        }
        let (tree, group) = (optional(params, "tree")?, params.get("group"));
        if tree.is_some() == group.is_some() {
            return Err(RpcError::invalid_params("name a tree or a group"));
        }
        let (kind, scope, scope_id) = if let Some(tree) = tree {
            let root = self.lookup(&tree).await?;
            if text(&root, "kind") != Some("agent") {
                return Err(RpcError::invalid_params(
                    "a tree is named by one of its endpoints",
                ));
            }
            (
                "tree",
                text(&root, "tree").unwrap_or(row_id(&root)).to_owned(),
                None,
            )
        } else {
            let name = group_name(group)?;
            let found = self.world().await?.group_by_name(&name);
            if found.is_none() && action == "grant" {
                return Err(RpcError::new(
                    ErrorCode::NotFound,
                    format!("no group {name}"),
                ));
            }
            ("group", name, found.map(|g| g.id))
        };
        let tx = self.obj_directory();
        tx.run(async {
            let now = SqlValue::Int(now_ms());
            let held = "subject = ? AND scope_kind = ? AND scope = ? AND revoked_at IS NULL";
            let keys = [s(row_id(&subject)), s(kind), s(&scope)];
            if action == "grant" {
                let mut probe = keys.to_vec();
                probe.push(crate::views::opt(scope_id.as_deref()));
                let active = self
                    .store
                    .all(
                        &format!("SELECT 1 FROM admins WHERE {held} AND scope_id IS ?"),
                        &probe,
                    )
                    .await?;
                if active.is_empty() {
                    let mut update = vec![now.clone()];
                    update.extend(keys);
                    self.store
                        .all(
                            &format!("UPDATE admins SET revoked_at = ? WHERE {held}"),
                            &update,
                        )
                        .await?;
                    probe.push(now);
                    self.store
                        .all(
                            "INSERT INTO admins (subject, scope_kind, scope, scope_id, granted_at)
                             VALUES (?, ?, ?, ?, ?)",
                            &probe,
                        )
                        .await?;
                    if kind == "tree" {
                        let ids = [row_id(&subject).to_owned(), scope.clone()];
                        Box::pin(self.obj_changed(&[], Impact::Ids(&ids))).await?;
                    } else {
                        Box::pin(self.obj_changed(&[], Impact::All)).await?;
                    }
                }
            } else {
                let mut update = vec![now];
                update.extend(keys);
                let revoked = self
                    .store
                    .all(
                        &format!("UPDATE admins SET revoked_at = ? WHERE {held} RETURNING subject"),
                        &update,
                    )
                    .await?;
                if revoked.is_empty() {
                    return Err(RpcError::new(
                        ErrorCode::NotFound,
                        format!("{} is no admin of that {kind}", address(&subject)),
                    ));
                }
                Box::pin(self.obj_changed(&[], Impact::All)).await?;
            }
            let mut detail = json!({"by": address(&me), "auth": actor.auth(), "target": address(&subject), "action": action});
            if kind == "tree" {
                detail["tree"] = json!(self.address_of(&scope).await?);
            } else {
                detail["group"] = json!(scope);
            }
            self.audit("scope_admin", Some(row_id(&subject)), None, detail)
                .await?;
            let rows = self
                .store
                .all(
                    "SELECT * FROM admins WHERE subject = ? AND revoked_at IS NULL ORDER BY granted_at",
                    &[s(row_id(&subject))],
                )
                .await?;
            self.admins_listed(rows).await
        })
        .await
    }

    async fn admins_listed(&self, rows: Vec<Row>) -> Result<Value, RpcError> {
        let world = self.world().await?;
        let mut out = Vec::new();
        for row in rows {
            let kind = text(&row, "scope_kind").unwrap_or_default();
            let scope = text(&row, "scope").unwrap_or_default();
            let mut item = json!({"subject": self.address_of(text(&row, "subject").unwrap_or_default()).await?, "granted_at": crate::core::integer(&row, "granted_at").and_then(timestamp)});
            if kind == "tree" {
                item["tree"] = json!(self.address_of(scope).await?);
            } else {
                item["group"] = json!(scope);
                let admin = crate::world::Admin {
                    subject: String::new(),
                    scope_kind: kind.into(),
                    scope: scope.into(),
                    scope_id: text(&row, "scope_id").map(str::to_owned),
                };
                if world.stale(&admin) {
                    item["stale"] = json!(true);
                }
            }
            out.push(item);
        }
        Ok(json!(out))
    }

    /// The members of `group:<name>` (the sender must be one) or the sender's `tree:children` in its scope, the sender excluded; a reply reaches the asker.
    pub(crate) async fn expand(
        &self,
        sender: &Row,
        value: &str,
        reply_to: Option<&Row>,
    ) -> Result<Vec<Row>, RpcError> {
        let world = self.world().await?;
        let sender_id = row_id(sender);
        let members: Vec<Row> = if value == "tree:children" {
            let mut rows: Vec<Row> = world
                .agents()
                .filter(|r| text(r, "parent_ep") == Some(sender_id))
                .cloned()
                .collect();
            rows.sort_by_key(|r| text(r, "handle").unwrap_or_default().to_owned());
            rows
        } else {
            let name = &value["group:".len()..];
            let group = valid_group_name(name)
                .then(|| world.group_by_name(name))
                .flatten();
            match group {
                Some(group)
                    if text(sender, "kind") == Some("agent")
                        && world.groups_of(sender_id).contains(&group.name) =>
                {
                    world.group_members(&group).into_iter().cloned().collect()
                }
                _ => return Err(crate::messages::unreachable(value)),
            }
        };
        let mut reached = Vec::new();
        for row in members {
            if row_id(&row) == sender_id {
                continue;
            }
            let solicited = self.solicited(sender, &row, reply_to).await?;
            if world
                .decide(sender_id, row_id(&row), solicited, false, false)
                .allowed
            {
                reached.push(row);
            }
        }
        if reached.is_empty() {
            return Err(crate::messages::unreachable(value));
        }
        if reached.len() > FAN_OUT_MAX {
            return Err(RpcError::new(
                ErrorCode::TooLarge,
                format!(
                    "{value} reaches {} endpoints, more than {FAN_OUT_MAX}",
                    reached.len()
                ),
            ));
        }
        Ok(reached)
    }

    /// A placed claim's own rules, bound to the groups named now, with its grant's caps and groups and the policy's child default.
    pub async fn place_scope(
        &self,
        row: &Row,
        parent: Option<&Row>,
        grant: Option<&Row>,
        depth: i64,
        rules: &Value,
    ) -> Result<(), RpcError> {
        let tx = self.obj_directory();
        tx.run(self.place_scope_in_tx(row, parent, grant, depth, rules))
            .await
    }

    async fn place_scope_in_tx(
        &self,
        row: &Row,
        parent: Option<&Row>,
        grant: Option<&Row>,
        depth: i64,
        rules: &Value,
    ) -> Result<(), RpcError> {
        let id = row_id(row).to_owned();
        let mut caps = ScopeCaps::default();
        if let Some(grant) = grant {
            caps.caps.extend(grant_caps(grant));
        }
        let own: ScopeRules = serde_json::from_value(rules.clone()).unwrap_or_default();
        let ruled = DIRS.iter().any(|dir| rule_get(&own, *dir).is_some());
        let defaults = Defaults::of(self.policy.as_ref());
        let preset = defaults
            .child_default
            .parse::<ScopePreset>()
            .ok()
            .and_then(preset_lists)
            .filter(|_| parent.is_some() && caps.caps.is_empty());
        let world = if ruled || preset.is_some() {
            Some(self.world().await?)
        } else {
            None
        };
        let mut bound = ScopeRules::default();
        if let Some(world) = &world {
            for dir in DIRS {
                if let Some(list) = rule_get(&own, dir) {
                    set_rule(world, &mut bound, dir, Some(list.clone()));
                }
            }
        }
        if let (Some(world), Some(list)) = (&world, preset) {
            for dir in defaults.preset_dirs() {
                caps.caps.push(ScopeCap {
                    id: cap_id(),
                    dir: *dir,
                    by: "policy".into(),
                    sels: list.iter().map(|sel| world.entry(sel, None)).collect(),
                });
            }
        }
        caps.caps.extend(caps_of(row).caps);
        let tree = parent.map(|p| text(p, "tree").unwrap_or(row_id(p)).to_owned());
        let parent_id = parent.map(row_id);
        let old_parent = text(row, "parent_ep");
        let old_tree = text(row, "tree");
        let lost = text(row, "parent_addr").is_some()
            || (old_parent.is_some() && old_parent != parent_id)
            || (old_tree.is_some() && old_tree != tree.as_deref());
        let rules = rules_json(&bound);
        let caps = caps_json(&mut caps);
        let changed = old_parent != parent_id
            || old_tree != tree.as_deref()
            || integer(row, "depth") != Some(depth)
            || row.get("rules") != Some(&rules)
            || row.get("caps") != Some(&caps);
        let placed = self
            .store
            .all(
                "UPDATE endpoints SET tree = ?, parent_ep = ?, parent_addr = NULL,
                 depth = ?, rules = ?, caps = ? WHERE id = ? RETURNING labels",
                &[
                    crate::views::opt(tree.as_deref()),
                    crate::views::opt(parent_id),
                    SqlValue::Int(depth),
                    rules,
                    caps,
                    s(&id),
                ],
            )
            .await?
            .pop()
            .ok_or_else(RpcError::internal)?;
        // A grant can change policy group membership through its labels before placement.
        if lost || text(&placed, "labels") != text(row, "labels") {
            Box::pin(self.obj_changed(&[], Impact::All)).await?;
        } else if changed {
            let mut ids = vec![id.clone()];
            ids.extend(parent_id.map(str::to_owned));
            Box::pin(self.obj_changed(&[], Impact::Ids(&ids))).await?;
        }
        if ruled {
            let world = self.world().await?;
            let placed = world.row(&id).cloned().ok_or_else(RpcError::internal)?;
            for dir in DIRS {
                if let Some(list) = rule_get(&own, dir) {
                    self.need_groups(&world, &placed, list, false)?;
                }
            }
        }
        if let Some(grant) = grant {
            self.join_grant(grant, &id).await?;
        }
        Ok(())
    }

    /// The grant's groups, each while it is still the group it was issued for, with the issuer's membership allowance when it could widen.
    pub(crate) async fn join_grant(&self, grant: &Row, endpoint: &str) -> Result<(), RpcError> {
        let entries: Vec<Value> = text(grant, "groups")
            .and_then(|v| serde_json::from_str(v).ok())
            .unwrap_or_default();
        let issuer = text(grant, "issuer").unwrap_or_default().to_owned();
        for entry in entries {
            let world = self.world().await?;
            let Some(group) = entry["name"].as_str().and_then(|n| world.group_by_name(n)) else {
                continue;
            };
            if group.policy || Some(group.id.as_str()) != entry["id"].as_str() {
                continue;
            }
            self.join(&group.name, endpoint, &issuer).await?;
            let world = self.world().await?;
            let (Some(by), Some(target)) =
                (world.row(&issuer).cloned(), world.row(endpoint).cloned())
            else {
                continue;
            };
            if entry["allow"] == Value::Bool(true)
                && !crate::world::is_gone(&by)
                && world.authority(&issuer, endpoint)
            {
                let sel = vec![format!("group:{}", group.name)];
                let lists = HashMap::from([
                    (ScopeDirection::In, sel.clone()),
                    (ScopeDirection::Out, sel),
                ]);
                let detail = json!({"by": address(&by), "auth": "grant", "via": address(&by), "target": address(&target), "group": group.name});
                self.allow_into(&by, &target, &lists, detail, Some(&group.name))
                    .await?;
            }
        }
        Ok(())
    }

    /// A grant's caps by its issuer and its groups, each checked as the actor may name and add to it.
    pub async fn grant_scope(
        &self,
        actor: &Actor,
        me: &Row,
        params: &Map<String, Value>,
    ) -> Result<(Value, Value), RpcError> {
        let world = self.world().await?;
        let expanded = crate::rules::expand(
            &crate::rules::rule_params(params)?,
            world.defaults.symmetric,
        )?;
        let mut caps = Vec::new();
        for dir in DIRS {
            if let Some(Some(sels)) = expanded.get(&dir) {
                self.need_groups(&world, me, sels, false)?;
                caps.push(json!({"dir": dir, "sels": sels.iter().map(|sel| world.entry(sel, None)).collect::<Vec<_>>()}));
            }
        }
        if actor.narrow_only()
            && let Ok(preset) = world.defaults.child_default.parse::<ScopePreset>()
            && let Some(list) = preset_lists(preset)
        {
            for dir in world.defaults.preset_dirs() {
                caps.push(json!({"dir": dir, "sels": list.iter().map(|sel| json!({"sel": sel})).collect::<Vec<_>>()}));
            }
        }
        let me_id = row_id(me);
        let mut groups = Vec::new();
        for name in group_names(params.get("groups"), "groups")? {
            let group = world
                .group_by_name(&name)
                .filter(|g| !g.policy && world.sees_group(me_id, g))
                .ok_or_else(|| RpcError::new(ErrorCode::NotFound, format!("no group {name}")))?;
            if world.is_agent(me_id) && group.owner != me_id && !world.admin_of_group(me_id, &group)
            {
                return Err(self
                    .refused(
                        actor,
                        me,
                        json!({"target": format!("group:{name}"), "reason": "not the owner"}),
                        &format!("only the owner adds to group {name}"),
                    )
                    .await);
            }
            let mut entry = json!({"name": group.name, "id": group.id});
            if !actor.narrow_only() {
                entry["allow"] = json!(true);
            }
            groups.push(entry);
        }
        Ok((json!(caps), json!(groups)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::endpoints::tests::{fixture, terminal};
    use std::sync::atomic::Ordering;

    async fn group(core: &mut Core, conn: ConnectionId, action: &str) -> Result<Value, RpcError> {
        let mut params = json!({"action":action,"name":"ops"});
        match action {
            "add" | "remove" => params["endpoint"] = json!("worker"),
            "rules" => params["in"] = json!([]),
            _ => {}
        }
        Box::pin(core.group(conn, params.as_object().unwrap())).await
    }

    async fn admin(
        core: &mut Core,
        conn: ConnectionId,
        action: &str,
        tree: bool,
    ) -> Result<Value, RpcError> {
        let mut params = json!({"action":action,"subject":"admin"});
        if action != "ls" {
            if tree {
                params["tree"] = json!("worker");
            } else {
                params["group"] = json!("ops");
            }
        }
        Box::pin(core.admin(conn, params.as_object().unwrap())).await
    }

    #[tokio::test]
    async fn membership_and_admin_changes_are_atomic_and_skip_noops() -> Result<(), RpcError> {
        let mut core = fixture().await?;
        let conn = terminal(&mut core);
        let epoch = core.obj_cache_epoch();
        let at = || epoch.load(Ordering::Acquire);
        core.store
            .all(
                "CREATE TRIGGER reject_scope BEFORE INSERT ON audit
                 WHEN NEW.event IN ('scope_group','scope_admin')
                 BEGIN SELECT RAISE(ABORT, 'scope audit failed'); END",
                &[],
            )
            .await?;
        assert!(group(&mut core, conn, "add").await.is_err());
        assert!(group(&mut core, conn, "pin").await.is_err());
        assert!(group(&mut core, conn, "rules").await.is_err());
        assert!(admin(&mut core, conn, "grant", true).await.is_err());
        let world = core.world().await?;
        let ops = world.group_by_name("ops").unwrap();
        assert!(!ops.pinned);
        assert!(!ops.rules.ruled());
        assert!(!world.is_member("ops", "worker"));
        assert!(!world.authority("admin", "worker"));
        core.store.all("DROP TRIGGER reject_scope", &[]).await?;

        let before = at();
        for _ in 0..2 {
            group(&mut core, conn, "add").await?;
            assert_eq!(at(), before + 1);
        }
        for tree in [false, true] {
            let start = at();
            for _ in 0..2 {
                admin(&mut core, conn, "grant", tree).await?;
                assert!(core.world().await?.authority("admin", "worker"));
                assert_eq!(at(), start + 1);
            }
            admin(&mut core, conn, "revoke", tree).await?;
            assert!(!core.world().await?.authority("admin", "worker"));
            assert_eq!(at(), start + 2);
        }
        group(&mut core, conn, "remove").await?;
        assert!(!core.world().await?.is_member("ops", "worker"));
        assert_eq!(at(), before + 6);
        for _ in 0..2 {
            group(&mut core, conn, "rules").await?;
            assert_eq!(at(), before + 7);
        }
        let _ = std::fs::remove_dir_all(&core.paths.dir);
        Ok(())
    }

    #[cfg(not(feature = "turso"))]
    #[tokio::test]
    async fn unmarked_membership_coalesces_terminal_touches() -> Result<(), RpcError> {
        use crate::state::Mode;
        use crate::store::Engine;

        let mut core = fixture().await?;
        assert!(core.obj.local_review_writer());
        let human = core.human_id().await?.unwrap();
        let conn = core.state.connect();
        core.state
            .bind(conn, Some(human.clone()), Mode::Human { tty: true });
        let reset = "UPDATE endpoints SET last_seen = 1 WHERE handle = '_human'";
        core.store.all(reset, &[]).await?;
        assert!(core.store.touch("worker", 7).await?);
        let other = Engine::Sqlite.open(&core.paths.database)?;
        let seen = "SELECT last_seen FROM endpoints WHERE handle = '_human'";
        let mut last = 0;
        for action in ["add", "remove"] {
            let params = json!({"action":action,"name":"ops","endpoint":"local/worker"});
            let args = params.as_object().unwrap();
            let result = Box::pin(core.dispatch(conn, "group", args)).await?;
            assert_eq!(result["member"], action == "add");
            let row = core.must_endpoint(&human).await?;
            last = integer(&row, "last_seen").unwrap();
            assert!(last > 1);
            let overlaid = core.by_handle("_human").await?.unwrap();
            assert_eq!(integer(&overlaid, "last_seen"), Some(last));
            let disk = other.all(seen, &[]).await?;
            assert_eq!(integer(&disk[0], "last_seen"), Some(1));
        }
        let worker = "SELECT last_seen FROM endpoints WHERE id = 'worker'";
        let disk = other.all(worker, &[]).await?;
        assert_eq!(integer(&disk[0], "last_seen"), Some(7));
        core.store.flush().await?;
        let disk = other.all(seen, &[]).await?;
        assert_eq!(integer(&disk[0], "last_seen"), Some(last));
        drop(other);
        let _ = std::fs::remove_dir_all(&core.paths.dir);
        Ok(())
    }

    #[cfg(not(feature = "turso"))]
    #[tokio::test]
    async fn lost_membership_waiter_publishes_only_a_committed_revision() -> Result<(), RpcError> {
        use crate::identity::review_identity::revision;
        use crate::store::review_completion::{ACKNOWLEDGED, Gate};

        let mut core = fixture().await?;
        assert!(core.obj.local_review_writer());
        let conn = terminal(&mut core);
        let human = core.human_id().await?.unwrap();
        let before = revision(&core).await;
        for sql in [
            "PRAGMA foreign_keys = ON",
            "CREATE TABLE check_commit (
                id TEXT REFERENCES endpoints(id) DEFERRABLE INITIALLY DEFERRED)",
            "CREATE TRIGGER reject_commit AFTER INSERT ON group_members
             BEGIN INSERT INTO check_commit VALUES ('missing'); END",
        ] {
            core.store.all(sql, &[]).await?;
        }
        let members = "SELECT 1 FROM group_members WHERE name = 'ops' AND endpoint = 'worker'";
        let audits = "SELECT 1 FROM audit WHERE event = 'scope_group' AND endpoint = 'worker'";
        for commit in [false, true] {
            if commit {
                core.store.all("DROP TRIGGER reject_commit", &[]).await?;
            }
            assert!(core.store.touch(&human, 42).await?);
            let gate = Gate::default();
            ACKNOWLEDGED
                .scope(gate.clone(), async {
                    let work = group(&mut core, conn, "add");
                    tokio::pin!(work);
                    tokio::select! {
                        _ = gate.started.notified() => {}
                        _ = &mut work => panic!("missing inline commit acknowledgement"),
                    }
                })
                .await;
            assert_eq!(revision(&core).await, before);
            for sql in [members, audits] {
                assert_eq!(core.store.all(sql, &[]).await?.len(), usize::from(commit));
            }
            gate.release.notify_one();
            let gone = core.state.connect();
            core.obj.watch.insert(gone, crate::objectives::Watch::All);
            let _ = core.state.disconnect(gone);
            for _ in 0..2 {
                Box::pin(core.obj_flush()).await;
                assert_eq!(revision(&core).await, before + u64::from(commit));
                assert!(!core.obj.watch.contains_key(&gone));
            }
            assert_eq!(core.world().await?.is_member("ops", "worker"), commit);
            let overlaid = core.by_handle("_human").await?.unwrap();
            assert_eq!(integer(&overlaid, "last_seen"), Some(42));
        }
        let _ = std::fs::remove_dir_all(&core.paths.dir);
        Ok(())
    }

    #[cfg(not(feature = "turso"))]
    #[tokio::test]
    async fn stale_member_snapshot_rolls_back_the_group_write() -> Result<(), RpcError> {
        use crate::identity::review_identity::revision;

        let mut core = fixture().await?;
        let conn = terminal(&mut core);
        let before = revision(&core).await;
        core.store
            .all(
                "CREATE TRIGGER move_member AFTER INSERT ON group_members
                 BEGIN UPDATE endpoints SET handle = 'moved' WHERE id = NEW.endpoint; END",
                &[],
            )
            .await?;
        let err = group(&mut core, conn, "add").await.unwrap_err();
        assert_eq!(err.data.unwrap().code, ErrorCode::Unavailable);
        assert_eq!(revision(&core).await, before);
        assert!(!core.world().await?.is_member("ops", "worker"));
        assert!(core.by_handle("worker").await?.is_some());
        let audit = "SELECT 1 FROM audit WHERE event = 'scope_group' AND endpoint = 'worker'";
        assert!(core.store.all(audit, &[]).await?.is_empty());
        core.store.all("DROP TRIGGER move_member", &[]).await?;
        group(&mut core, conn, "add").await?;
        assert_eq!(revision(&core).await, before + 1);
        assert_eq!(core.store.all(audit, &[]).await?.len(), 1);
        let _ = std::fs::remove_dir_all(&core.paths.dir);
        Ok(())
    }

    #[tokio::test]
    async fn leaving_a_group_prunes_its_topic_subscriptions() -> Result<(), RpcError> {
        let mut core = fixture().await?;
        let conn = terminal(&mut core);
        group(&mut core, conn, "add").await?;
        core.store
            .all(
                "INSERT INTO topics (id, name, owner, access, grp, publish, retain, seq, created_at)
                 VALUES ('t', 'news', 'parent', 'group:ops', 'g', 'subscribers', 0, 0, 1)",
                &[],
            )
            .await?;
        core.store
            .all(
                "INSERT INTO topic_subs (topic, endpoint, cursor, muted, at)
                 VALUES ('t', 'worker', 0, 1, 1), ('t', 'parent', 0, 0, 1)",
                &[],
            )
            .await?;
        group(&mut core, conn, "remove").await?;
        let rows = core
            .store
            .all("SELECT endpoint FROM topic_subs", &[])
            .await?;
        assert_eq!(rows.len(), 1);
        assert_eq!(text(&rows[0], "endpoint"), Some("parent"));
        let _ = std::fs::remove_dir_all(&core.paths.dir);
        Ok(())
    }

    #[tokio::test]
    async fn membership_allows_and_then_prunes_existing_caps() -> Result<(), RpcError> {
        let mut core = fixture().await?;
        let conn = terminal(&mut core);
        let cap = ScopeCap {
            id: cap_id(),
            dir: ScopeDirection::Out,
            by: "human".into(),
            sels: Vec::new(),
        };
        core.store
            .all(
                "UPDATE endpoints SET caps = ? WHERE id = 'worker'",
                &[s(&json!({"caps":[cap],"allow":{}}).to_string())],
            )
            .await?;
        group(&mut core, conn, "add").await?;
        let caps = caps_of(&core.must_endpoint("worker").await?);
        let entry = &caps.caps[0].sels[0];
        assert!(entry.member);
        assert_eq!(entry.sel, "group:ops");
        assert_eq!(entry.group.as_deref(), Some("g"));
        group(&mut core, conn, "remove").await?;
        let caps = caps_of(&core.must_endpoint("worker").await?);
        assert!(caps.caps[0].sels.is_empty());
        let _ = std::fs::remove_dir_all(&core.paths.dir);
        Ok(())
    }

    #[tokio::test]
    async fn recreated_group_does_not_inherit_grants_members_or_admins() -> Result<(), RpcError> {
        let mut core = fixture().await?;
        let conn = terminal(&mut core);
        group(&mut core, conn, "add").await?;
        admin(&mut core, conn, "grant", false).await?;
        assert!(core.world().await?.authority("admin", "worker"));
        let old = Row::from([
            ("issuer".into(), s("parent")),
            ("groups".into(), s(r#"[{"name":"ops","id":"g"}]"#)),
        ]);
        let tx = core.obj_directory();
        for commit in [false, true] {
            let epoch = core.obj_cache_epoch();
            let start = epoch.load(Ordering::Acquire);
            let result = tx
                .run(async {
                    if commit {
                        group(&mut core, conn, "drop").await?;
                    } else {
                        core.drop_group("ops").await?;
                    }
                    assert_eq!(epoch.load(Ordering::Acquire), start + 2);
                    assert!(core.world().await?.group_by_name("ops").is_none());
                    group(&mut core, conn, "create").await?;
                    let group_id = core.world().await?.group_by_name("ops").unwrap().id;
                    assert_ne!(group_id, "g");
                    core.join_grant(&old, "worker").await?;
                    assert!(!core.world().await?.is_member("ops", "worker"));
                    assert_eq!(epoch.load(Ordering::Acquire), start + 3);
                    group(&mut core, conn, "add").await?;
                    assert!(!core.world().await?.authority("admin", "worker"));
                    let rows = admin(&mut core, conn, "ls", false).await?;
                    assert_eq!(rows[0]["stale"], true);
                    if !commit {
                        return Err(RpcError::internal());
                    }
                    Ok(())
                })
                .await;
            if commit {
                result?;
            } else {
                assert_eq!(result.unwrap_err().message, "internal error");
            }
            let world = core.world().await?;
            assert!(world.is_member("ops", "worker"));
            assert_eq!(world.authority("admin", "worker"), !commit);
        }
        let rows = admin(&mut core, conn, "grant", false).await?;
        assert_eq!(rows.as_array().unwrap().len(), 1);
        assert!(rows[0].get("stale").is_none());
        assert!(core.world().await?.authority("admin", "worker"));
        let _ = std::fs::remove_dir_all(&core.paths.dir);
        Ok(())
    }

    #[cfg(not(feature = "turso"))]
    #[tokio::test]
    async fn next_join_reconciles_rounds_activated_by_another_writer() -> Result<(), RpcError> {
        use crate::identity::review_identity::{dismissed, execute, revision, rounds};
        use crate::proto::Limits;
        use crate::store::Engine;

        let mut core = fixture().await?;
        assert!(core.obj.local_review_writer());
        execute(
            &core,
            "INSERT INTO endpoints (id, handle, kind, created_at, depth)
             VALUES ('ep_peer', 'peer', 'human', 1, 0)",
        )
        .await;
        let mut other = Core::new(
            Engine::Sqlite.open(&core.paths.database)?,
            Limits::default(),
            core.paths.clone(),
            core.policy_file.clone(),
        )
        .await?;
        let conn = terminal(&mut core);
        admin(&mut core, conn, "grant", false).await?;
        let start = revision(&core).await;
        group(&mut core, conn, "add").await?;
        group(&mut core, conn, "remove").await?;
        assert_eq!(revision(&core).await, start + 2);
        let marker = "SELECT 1 FROM obj_review_policy WHERE space = ''";
        assert!(core.store.all(marker, &[]).await?.is_empty());

        let owner = other.obj_caller(Some(&Actor::Human { tty: true })).await?;
        let space = json!({"slug":"work","key":"WK","access":"org_write",
                           "settings":{"review":{"mode":"required","reviewer":"either"}}});
        Box::pin(other.obj_call(
            &owner,
            "obj_space_create",
            space.as_object().unwrap().clone(),
        ))
        .await?;
        rounds(&mut other, "admin").await;
        execute(&other, "UPDATE obj_items SET last_agent = 'worker'").await;
        assert_eq!(core.store.all(marker, &[]).await?.len(), 1);
        let human = core.human_id().await?.unwrap();
        assert!(core.store.touch(&human, 42).await?);
        group(&mut core, conn, "add").await?;
        let seen = "SELECT last_seen FROM endpoints WHERE handle = '_human'";
        let disk = other.store.all(seen, &[]).await?;
        assert_eq!(integer(&disk[0], "last_seen"), Some(42));
        dismissed(&core, "admin").await;
        group(&mut core, conn, "remove").await?;
        dismissed(&core, "admin").await;
        assert_eq!(revision(&core).await, start + 4);
        drop(other);
        let _ = std::fs::remove_dir_all(&core.paths.dir);
        Ok(())
    }

    #[cfg(not(feature = "turso"))]
    #[tokio::test]
    async fn authority_reversals_never_revive_rounds() -> Result<(), RpcError> {
        use crate::identity::review_identity::{
            dismissed, execute, history, home, revision, rounds,
        };

        for change in ["tree", "group", "membership", "placement"] {
            let mut core = home().await;
            crate::endpoints::tests::seed(&core).await?;
            let conn = terminal(&mut core);
            if change == "group" {
                group(&mut core, conn, "add").await?;
            } else if change == "membership" {
                admin(&mut core, conn, "grant", false).await?;
            }
            rounds(&mut core, "admin").await;
            // Isolate authority from the common controller of all local agents.
            execute(&core, "UPDATE obj_items SET last_agent = 'worker'").await;
            let before = history(&core).await;
            let tx = core.obj_directory();
            let start = revision(&core).await;
            for commit in [false, true] {
                let result = tx
                    .run(async {
                        for grant in [true, false] {
                            match change {
                                "membership" => {
                                    let action = if grant { "add" } else { "remove" };
                                    group(&mut core, conn, action).await?;
                                }
                                "placement" => {
                                    let worker = core.must_endpoint("worker").await?;
                                    let parent = core.must_endpoint("admin").await?;
                                    core.place_scope(
                                        &worker,
                                        grant.then_some(&parent),
                                        None,
                                        i64::from(grant),
                                        &json!({}),
                                    )
                                    .await?;
                                }
                                _ => {
                                    let action = if grant { "grant" } else { "revoke" };
                                    admin(&mut core, conn, action, change == "tree").await?;
                                }
                            }
                            assert_eq!(core.world().await?.authority("admin", "worker"), grant);
                            dismissed(&core, "admin").await;
                        }
                        if change == "membership" {
                            group(&mut core, conn, "add").await?;
                            group(&mut core, conn, "remove").await?;
                            dismissed(&core, "admin").await;
                        }
                        if !commit {
                            return Err(RpcError::internal());
                        }
                        Ok(())
                    })
                    .await;
                if commit {
                    result?;
                } else {
                    assert_eq!(result.unwrap_err().message, "internal error");
                }
                let transitions = if change == "membership" { 4 } else { 2 };
                let expected = if commit { start + transitions } else { start };
                assert_eq!(revision(&core).await, expected);
                assert!(!core.world().await?.authority("admin", "worker"));
                if commit {
                    dismissed(&core, "admin").await;
                } else {
                    assert_eq!(history(&core).await, before);
                }
            }
            let _ = std::fs::remove_dir_all(&core.paths.dir);
        }
        Ok(())
    }
}
