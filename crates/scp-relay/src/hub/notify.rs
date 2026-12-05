use super::*;
use scp_relay_store::{Delivery, Tombstone};

/// the most rows one `endpoints` delta of agents that became reachable carries, well under what a bridge's mirror takes
const SURFACE_FRAME_ROWS: usize = 512;

impl AccountHub {
    pub(super) fn address(&self, e: &Endpoint) -> String {
        super::judge::endpoint_address(self.account_name(), e)
    }
    pub(super) fn view(&self, e: &Endpoint) -> Value {
        let f = fields(e);
        let mut view = json!({"id":e.id,"address":self.address(e),"machine":e.machine,"kind":e.kind,"harness":f["harness"],"model":f["model"],"cwd":f["cwd"],"labels":f.get("labels").cloned().unwrap_or_else(||json!({})),"status":f["status"],"presence":f.get("presence").cloned().unwrap_or(json!("offline")),"last_seen":e.last_seen.map(iso),"title":f["title"]});
        if e.kind == "agent" {
            let now = crate::now_ms();
            view["active_at"] = json!(iso(self.active_at(e, now)));
            if self.historic(e, now) {
                view["historic"] = json!(true);
            }
            for key in [
                "tree",
                "parent_ep",
                "parent_addr",
                "depth",
                "rules",
                "caps",
                "incarnation",
            ] {
                view[key] = f[key].clone();
            }
            let parent = f["parent_addr"]
                .as_str()
                .map(|s| format!("{}/{s}", self.account_name()))
                .or_else(|| {
                    f["parent_ep"]
                        .as_str()
                        .map(|s| format!("{}/{}/{s}", self.account_name(), e.machine))
                });
            view["parent"] = json!(parent);
            view["wake"] = f["wake"].clone();
            view["scope"] = json!(scope::preset(e));
        }
        if e.token_hash.is_none()
            && f["presence"] == "hibernated"
            && f["waking_until"]
                .as_i64()
                .is_some_and(|at| at > crate::now_ms())
        {
            view["waking"] = json!(true);
        }
        view
    }
    /// a mirrored agent its machine no longer shows reachable: historic, offline, not hibernated and with no wake, as a full mirror leaves one out
    pub(super) fn unreachable(&self, e: &Endpoint, now: i64) -> bool {
        self.unreachable_seen(e, now, self.observed_activity.get(&e.id).copied())
    }
    /// `unreachable` had this hub seen the activity of `e` only up to `seen`
    fn unreachable_seen(&self, e: &Endpoint, now: i64, seen: Option<i64>) -> bool {
        let f = fields(e);
        e.kind == "agent"
            && e.token_hash.is_none()
            && !matches!(string(&f, "presence"), "online" | "idle" | "hibernated")
            && f["wake"]
                .as_str()
                .is_none_or(|wake| wake == "none" || wake.starts_with("hook:"))
            && self.historic_seen(e, now, seen)
    }
    /// the other bridges learn the mirrored agents that activity seen here made reachable since the last call, which hello and
    /// full announcements left out until then: by machine, each after its parents on that machine; kept for the next call on failure
    pub(super) async fn surface(&mut self) -> Result<()> {
        if self.touched.is_empty() {
            return Ok(());
        }
        let touched = std::mem::take(&mut self.touched);
        let result = self.surface_touched(&touched).await;
        if result.is_err() {
            for (id, was) in touched {
                self.touched.entry(id).or_insert(was);
            }
        }
        result
    }
    async fn surface_touched(&self, touched: &HashMap<String, Option<i64>>) -> Result<()> {
        let rows = self.endpoints().await?;
        let now = crate::now_ms();
        let by_id: HashMap<&str, &Endpoint> = rows.iter().map(|e| (e.id.as_str(), e)).collect();
        let by_handle: HashMap<(&str, &str), &Endpoint> = rows
            .iter()
            .map(|e| ((e.machine.as_str(), e.handle.as_str()), e))
            .collect();
        let mut listed: std::collections::HashSet<&str> = std::collections::HashSet::new();
        let mut machines: Vec<(String, Vec<Value>)> = Vec::new();
        for (id, was) in touched {
            let Some(e) = by_id.get(id.as_str()).copied() else {
                continue;
            };
            if self.unreachable(e, now) || !self.unreachable_seen(e, now, *was) {
                continue;
            }
            let mut chain: Vec<&Endpoint> = Vec::new();
            let mut at = Some(e);
            while let Some(row) = at {
                if listed.contains(row.id.as_str()) || chain.iter().any(|c| c.id == row.id) {
                    break;
                }
                chain.insert(0, row);
                at = fields(row)["parent_ep"]
                    .as_str()
                    .and_then(|parent| by_handle.get(&(row.machine.as_str(), parent)).copied());
            }
            let index = match machines.iter().position(|(m, _)| *m == e.machine) {
                Some(index) => index,
                None => {
                    machines.push((e.machine.clone(), Vec::new()));
                    machines.len() - 1
                }
            };
            for row in chain {
                listed.insert(row.id.as_str());
                machines[index].1.push(self.view(row));
            }
        }
        for (machine, endpoints) in machines {
            for chunk in endpoints.chunks(SURFACE_FRAME_ROWS) {
                self.announce(&machine, chunk.to_vec(), false, false)
                    .await?;
            }
        }
        Ok(())
    }
    /// `endpoints` but the agents no peer can reach, unless `keep` names one or a kept row sits under it on its machine
    pub(super) fn reachable_rows<'a>(
        &self,
        endpoints: &'a [Endpoint],
        keep: impl Fn(&Endpoint) -> bool,
    ) -> Vec<&'a Endpoint> {
        let now = crate::now_ms();
        let by_handle: std::collections::HashMap<(&str, &str), &Endpoint> = endpoints
            .iter()
            .map(|e| ((e.machine.as_str(), e.handle.as_str()), e))
            .collect();
        let mut kept: std::collections::HashSet<&str> = std::collections::HashSet::new();
        for e in endpoints {
            if self.unreachable(e, now) && !keep(e) {
                continue;
            }
            let mut at = Some(e);
            while let Some(row) = at {
                if !kept.insert(row.id.as_str()) {
                    break;
                }
                at = fields(row)["parent_ep"]
                    .as_str()
                    .and_then(|parent| by_handle.get(&(row.machine.as_str(), parent)).copied());
            }
        }
        endpoints
            .iter()
            .filter(|e| kept.contains(e.id.as_str()))
            .collect()
    }
    pub(super) fn notification(socket: &SocketHandle, method: &str, params: &Value) {
        socket.send(json!({"jsonrpc":"2.0","method":method,"params":params}).to_string());
    }
    pub(super) fn fleet(&self, mut event: Value) {
        event["at"] = json!(iso(crate::now_ms()));
        if let Some(dash) = super::dashboard::dashboard_event(&event) {
            let _ = self.dashboard.send(dash);
        }
        for c in self.connections.values().filter(|c| c.watching) {
            if let Some(s) = &c.socket {
                Self::notification(s, "fleet", &event);
            }
        }
    }
    pub(super) fn dashboard_endpoints(&self, machine: &str) {
        let _ = self
            .dashboard
            .send(json!({"type":"endpoints","at":iso(crate::now_ms()),"machine":machine}));
    }
    pub(super) async fn announce(
        &self,
        machine: &str,
        endpoints: Vec<Value>,
        full: bool,
        released: bool,
    ) -> Result<()> {
        if released {
            self.dashboard_endpoints(machine);
        }
        if endpoints.is_empty() && !full {
            return Ok(());
        }
        let machines = self.store.machines(&self.account_id).await?;
        let bound = machines.iter().find(|m| m.name == machine);
        for c in self
            .connections
            .values()
            .filter(|c| c.role == "bridge" && c.machine != machine)
        {
            if let Some(s) = &c.socket {
                let mut p = json!({"machine":machine,"endpoints":endpoints,"full":full});
                if let Some(bound) = bound {
                    p["own"] = json!(
                        c.grant
                            .as_ref()
                            .is_some_and(|g| g.actor_id == bound.actor_id)
                    );
                }
                if released {
                    p["released"] = json!(true);
                }
                Self::notification(s, "endpoints", &p);
            }
        }
        Ok(())
    }
    pub(super) async fn closed(&mut self, id: &str, replaced: bool) {
        self.handshakes.remove(id);
        let Some(c) = self.connections.get(id).cloned() else {
            return;
        };
        let mut changes = HubWrite::default();
        let offline_bridge = c.role == "bridge"
            && !replaced
            && !self.connections.iter().any(|(key, other)| {
                key != id && other.role == "bridge" && other.machine == c.machine
            });
        let rows = match self.endpoints().await {
            Ok(rows) => rows,
            Err(_) => {
                self.connections.remove(id);
                return;
            }
        };
        let mut updated = Vec::new();
        let mut adopted = Vec::new();
        let bound = c.role == "bridge"
            || rows
                .iter()
                .any(|e| e.id == c.endpoint && e.machine == c.machine);
        for mut e in rows {
            let direct = c.role == "client"
                && e.id == c.endpoint
                && !self
                    .connections
                    .iter()
                    .any(|(key, other)| key != id && other.endpoint == e.id);
            if direct || (offline_bridge && e.machine == c.machine && e.token_hash.is_none()) {
                let mut f = fields(&e);
                let changed = !matches!(string(&f, "presence"), "hibernated" | "offline");
                if changed {
                    f["presence"] = json!("offline");
                }
                e.fields = f.to_string();
                if direct
                    && e.token_hash.is_some()
                    && self
                        .connections
                        .values()
                        .any(|other| other.role == "bridge" && other.machine == e.machine)
                {
                    e.token_hash = None;
                    changes
                        .renew_deliveries
                        .push((e.id.clone(), crate::now_ms()));
                    adopted.push(e.id.clone());
                }
                if changed || direct {
                    e.last_seen = Some(crate::now_ms());
                }
                if changed {
                    updated.push(self.view(&e));
                }
                changes.endpoints.push(e);
            }
        }
        if bound
            && let Ok(machines) = self.store.machines(&self.account_id).await
            && let Some(mut m) = machines.into_iter().find(|m| m.name == c.machine)
        {
            m.last_seen = Some(crate::now_ms());
            changes.machines.push(m);
        }
        if bound && let Some(g) = &c.grant {
            changes
                .require_machines
                .push((c.machine.clone(), Some(g.token_id.clone())));
        }
        if self.write_rows(changes).await.is_ok() {
            if bound {
                let _ = self
                    .announce(&c.machine, updated.clone(), false, false)
                    .await;
            }
            for view in updated {
                self.fleet(json!({"type":"presence","machine":c.machine,"endpoint":view["address"],"presence":view["presence"]}));
            }
            for endpoint in &adopted {
                if let Ok(pending) = self.pending(endpoint, 0).await {
                    let _ = self.push(&pending).await;
                }
            }
        }
        self.connections.remove(id);
        if let Some(g) = &c.grant
            && !self.connections.values().any(|other| {
                other.socket.is_some()
                    && other
                        .grant
                        .as_ref()
                        .is_some_and(|grant| grant.token_id == g.token_id)
            })
        {
            self.revalidation_errors.remove(&g.token_id);
            let _ = self
                .store
                .put_state(
                    &self.account_id,
                    &format!("revalidate_error:{}", g.token_id),
                    None,
                )
                .await;
        }
        if !self
            .connections
            .values()
            .any(|other| other.machine == c.machine && other.role == "bridge")
        {
            self.syncs.remove(&c.machine);
            self.broken_syncs
                .retain(|(machine, _)| machine != &c.machine);
        }
    }
    pub(super) async fn revoke(&mut self, token: &str) {
        let tokens = std::collections::BTreeSet::from([token.to_owned()]);
        if self.revoked(&tokens).await.is_err() {
            tracing::warn!("revocation unavailable");
        }
    }
    /// credentials were revoked: their sockets close 1008 after a `revoked` notice, and their machines are released
    pub(super) async fn revoked(
        &mut self,
        tokens: &std::collections::BTreeSet<String>,
    ) -> Result<()> {
        let ids: Vec<String> = self
            .connections
            .iter()
            .filter(|(_, c)| {
                c.grant
                    .as_ref()
                    .is_some_and(|g| tokens.contains(&g.token_id))
            })
            .map(|(id, _)| id.clone())
            .collect();
        let sockets = ids.len();
        for id in ids {
            self.kick(&id, "the token was revoked", 1008).await;
        }
        if sockets > 0 {
            let (log, event) = super::audit("revoke", None, None, json!({"sockets":sockets}));
            self.store
                .append_event(&self.account_id, log, event)
                .await?;
        }
        revoke_tokens(self.store.as_ref(), &self.account_id, tokens).await
    }
}
/// tombstones each machine one of `tokens` still binds, reading the account's machines once,
/// and refuses each token for `deniedS`
pub(super) async fn revoke_tokens(
    store: &dyn RelayStore,
    account_id: &str,
    tokens: &std::collections::BTreeSet<String>,
) -> Result<()> {
    let now = crate::now_ms();
    for m in store.machines(account_id).await? {
        if !tokens.contains(&m.token_id) {
            continue;
        }
        let tombstone = Tombstone {
            name: m.name.clone(),
            actor_id: Some(m.actor_id),
            user_id: Some(m.user_id),
            at: now,
        };
        let release = HubWrite {
            require_machines: vec![(m.name.clone(), Some(m.token_id.clone()))],
            remove_machines: vec![m.name.clone()],
            tombstones: vec![tombstone],
            events: vec![super::audit(
                "machine_unbind",
                None,
                Some(&m.name),
                json!({"machine":m.name}),
            )],
            ..HubWrite::default()
        };
        match store.hub_write(account_id, release).await {
            Ok(()) | Err(scp_relay_store::StoreError::Conflict) => {}
            Err(error) => return Err(error.into()),
        }
    }
    for token in tokens {
        let key = format!("denied:{token}");
        if store.state(account_id, &key).await?.is_none() {
            store
                .put_state(account_id, &key, Some(&json!(now).to_string()))
                .await?;
        }
    }
    Ok(())
}
impl AccountHub {
    pub(super) async fn delivery_value(&self, d: &Delivery, inbox: bool) -> Result<Value> {
        let message = self
            .store
            .message(&self.account_id, &d.message_id)
            .await?
            .ok_or_else(|| Error::new("not_found", "message expired"))?;
        let mut value: Value = serde_json::from_str(&message.envelope)
            .map_err(|_| Error::new("unavailable", "invalid stored message"))?;
        let endpoints = self.all_endpoints().await?;
        if let Some(e) = endpoints.iter().find(|e| e.id == d.endpoint) {
            if value["to"].as_str().is_some_and(|s| s.contains(',')) {
                value["to"] = json!(self.address(e));
            }
            if let Some(sender) = endpoints.iter().find(|e| e.id == message.from_ep) {
                value["from"]["address"] = json!(self.address(sender));
                let f = fields(sender);
                value["from"]["claims"]["harness"] = f["harness"].clone();
                value["from"]["claims"]["model"] = f["model"].clone();
                if let Some(rel) = scope::relation(sender, e) {
                    value["from"]["rel"] = json!(if sender.kind == "human"
                        && value["from"]["claims"]["tty"] == false
                    {
                        "human, no terminal".into()
                    } else {
                        rel
                    });
                }
            }
        }
        if inbox {
            value["seq"] = json!(d.seq);
        }
        Ok(value)
    }
    pub(super) async fn push(&self, deliveries: &[Delivery]) -> Result<()> {
        self.push_with_capacity(deliveries, false).await
    }
    pub(super) async fn push_with_capacity(
        &self,
        deliveries: &[Delivery],
        wait: bool,
    ) -> Result<()> {
        let endpoints = self.endpoints().await?;
        for d in deliveries {
            let Some(e) = endpoints.iter().find(|e| e.id == d.endpoint) else {
                continue;
            };
            let mut pushed = false;
            for c in self.connections.values().filter(|c| {
                c.role == "bridge"
                    && c.subscribed
                    && c.machine == e.machine
                    && e.token_hash.is_none()
            }) {
                if let Some(s) = &c.socket {
                    pushed = true;
                    let frame = json!({"jsonrpc":"2.0","method":"deliver","params":{"seq":d.seq,"endpoint":format!("{}/{}",e.machine,e.handle),"message":self.delivery_value(d,false).await?}}).to_string();
                    if wait {
                        if !s.send_wait(frame).await {
                            return Err(Error::new("unavailable", "connection closed"));
                        }
                    } else {
                        s.send(frame);
                    }
                }
            }
            if !pushed && e.token_hash.is_none() {
                let message = self.delivery_value(d, false).await?;
                if message["from"]["account"]
                    .as_str()
                    .is_none_or(|a| a == self.handle)
                    && self
                        .machine_wake(&e.machine, &e.id, &message, None)
                        .await
                        .is_err()
                {
                    tracing::warn!("machine wake unavailable");
                }
            }
        }
        Ok(())
    }
}
