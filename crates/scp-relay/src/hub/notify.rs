use super::*;
use scp_relay_store::{Delivery, Tombstone, bridge_must_drop_objective_mail};
use std::collections::{HashSet, hash_map::Entry};

/// the most rows one `endpoints` delta of agents that became reachable carries, well under what a bridge's mirror takes
const SURFACE_FRAME_ROWS: usize = 512;
/// the most views one part of an endpoint list carries
pub(super) const PART_VIEWS: usize = 4096;
/// the most bytes one part's views take, a frame less room for its envelope
pub(super) const PART_BYTES: usize = 262_144 - 1024;
/// the most parts one sync is sent in
pub(super) const SYNC_PARTS: usize = 4096;

/// the bytes `view` takes in a part
pub(super) fn part_bytes(view: &Value) -> usize {
    serde_json::to_string(view).map_or(0, |text| text.len()) + 1
}

/// the handles of its machine a view names: its parent, and the endpoints its caps were granted by or reach through
fn refs_of(view: &Value) -> Vec<String> {
    let mut refs: Vec<String> = view["parent_ep"]
        .as_str()
        .map(str::to_owned)
        .into_iter()
        .collect();
    let mut add = |value: &Value| {
        if let Some(handle) = value.as_str().and_then(|v| v.strip_prefix("ep:")) {
            refs.push(handle.to_owned());
        }
    };
    for cap in view["caps"]["caps"].as_array().into_iter().flatten() {
        add(&cap["by"]);
        for entry in cap["sels"].as_array().into_iter().flatten() {
            add(&entry["via"]);
        }
    }
    for list in view["caps"]["allow"]
        .as_object()
        .into_iter()
        .flat_map(|m| m.values())
    {
        for entry in list.as_array().into_iter().flatten() {
            add(&entry["via"]);
        }
    }
    refs
}

/// `views` with every view after the views of the same list it names, where no cycle prevents it, so a part never names a row a later part brings
fn referenced_first(views: Vec<Value>) -> Vec<Value> {
    let handle = |view: &Value| {
        let address = view["address"].as_str().unwrap_or_default();
        address.rsplit('/').next().unwrap_or_default().to_owned()
    };
    let by_handle: HashMap<String, usize> = views
        .iter()
        .enumerate()
        .map(|(i, view)| (handle(view), i))
        .collect();
    let mut placed = vec![false; views.len()];
    let mut open = vec![false; views.len()];
    let mut order = Vec::with_capacity(views.len());
    for root in 0..views.len() {
        if placed[root] {
            continue;
        }
        let mut stack = vec![(root, refs_of(&views[root]))];
        open[root] = true;
        while let Some((at, refs)) = stack.last_mut() {
            let at = *at;
            if let Some(next) = refs.pop() {
                if let Some(&i) = by_handle.get(&next)
                    && !placed[i]
                    && !open[i]
                {
                    open[i] = true;
                    stack.push((i, refs_of(&views[i])));
                }
                continue;
            }
            stack.pop();
            open[at] = false;
            placed[at] = true;
            order.push(at);
        }
    }
    let mut slots: Vec<Option<Value>> = views.into_iter().map(Some).collect();
    order.into_iter().filter_map(|i| slots[i].take()).collect()
}

/// a delta's views that must apply in one frame: those that carry `was`, those whose handle a `was` names, and every view of the delta they
/// name, transitively, so the frame never names a row a later frame brings; the rest go after it
fn rename_group(views: Vec<Value>) -> (Vec<Value>, Vec<Value>) {
    let handle = |view: &Value| {
        view["address"]
            .as_str()
            .unwrap_or_default()
            .rsplit('/')
            .next()
            .unwrap_or_default()
            .to_owned()
    };
    let renamed: HashSet<String> = views
        .iter()
        .filter_map(|v| v["was"].as_str().map(str::to_owned))
        .collect();
    let by_handle: HashMap<String, usize> = views
        .iter()
        .enumerate()
        .map(|(i, view)| (handle(view), i))
        .collect();
    let mut joined: Vec<bool> = views
        .iter()
        .map(|v| v.get("was").is_some_and(|was| !was.is_null()) || renamed.contains(&handle(v)))
        .collect();
    let mut queue: Vec<usize> = (0..views.len()).filter(|&i| joined[i]).collect();
    while let Some(at) = queue.pop() {
        for r in refs_of(&views[at]) {
            if let Some(&i) = by_handle.get(&r)
                && !joined[i]
            {
                joined[i] = true;
                queue.push(i);
            }
        }
    }
    let mut together = Vec::new();
    let mut rest = Vec::new();
    for (i, view) in views.into_iter().enumerate() {
        if joined[i] {
            together.push(view);
        } else {
            rest.push(view);
        }
    }
    (referenced_first(together), rest)
}

/// `views` in parts of at most PART_VIEWS views and PART_BYTES bytes; a single view over the byte bound is too_large. A list that takes more
/// than one part goes out with each view after the views it names
pub(super) fn endpoint_parts(views: Vec<Value>) -> Result<Vec<Vec<Value>>> {
    let parts = split(views)?;
    if parts.len() == 1 {
        return Ok(parts);
    }
    split(referenced_first(parts.into_iter().flatten().collect()))
}

fn split(views: Vec<Value>) -> Result<Vec<Vec<Value>>> {
    let mut parts: Vec<Vec<Value>> = vec![Vec::new()];
    let mut bytes = 0;
    for view in views {
        let size = part_bytes(&view);
        if size > PART_BYTES {
            return Err(Error::new(
                "too_large",
                &format!(
                    "{} mirrors {size} bytes, over the hub's {PART_BYTES} byte frame",
                    string(&view, "address")
                ),
            ));
        }
        let fits = parts.last().is_some_and(|last| {
            last.is_empty() || (last.len() < PART_VIEWS && bytes + size <= PART_BYTES)
        });
        if fits {
            bytes += size;
            if let Some(last) = parts.last_mut() {
                last.push(view);
            }
        } else {
            bytes = size;
            parts.push(vec![view]);
        }
    }
    Ok(parts)
}

/// an `endpoints` notification as the frames it is sent in: one when its views fit a part, else parts in order. A full list's parts share a
/// `sync` and only the first says `full`, so a bridge that knows no sync applies the first as full and the rest as deltas. A delta's
/// renames, which apply together, stay in one frame whatever its size
pub(super) fn endpoint_frames(
    machine: &str,
    endpoints: Vec<Value>,
    full: bool,
    released: bool,
    own: Option<bool>,
) -> Result<Vec<String>> {
    let frame = |endpoints: Vec<Value>, full: bool, sync: Option<Value>| {
        let mut p = json!({"machine":machine,"endpoints":endpoints,"full":full});
        if let Some(sync) = sync {
            p["sync"] = sync;
        }
        if released {
            p["released"] = json!(true);
        }
        if let Some(own) = own {
            p["own"] = json!(own);
        }
        json!({"jsonrpc":"2.0","method":"endpoints","params":p}).to_string()
    };
    let total = endpoints.len();
    let mut parts = endpoint_parts(endpoints)?;
    if parts.len() == 1 {
        return Ok(vec![frame(parts.pop().unwrap_or_default(), full, None)]);
    }
    if !full {
        let views: Vec<Value> = parts.into_iter().flatten().collect();
        let (together, rest) = rename_group(views);
        let mut frames = Vec::new();
        if !together.is_empty() {
            frames.push(frame(together, false, None));
        }
        if !rest.is_empty() {
            frames.extend(
                endpoint_parts(rest)?
                    .into_iter()
                    .map(|part| frame(part, false, None)),
            );
        }
        return Ok(frames);
    }
    if parts.len() > SYNC_PARTS {
        return Err(Error::new(
            "too_large",
            &format!("{machine} lists {total} endpoints, over {SYNC_PARTS} parts"),
        ));
    }
    let id = format!("sync_{}", &crate::random("")[..32]);
    let count = parts.len();
    Ok(parts
        .into_iter()
        .enumerate()
        .map(|(i, part)| {
            frame(
                part,
                i == 0,
                Some(json!({"id":id,"part":i + 1,"parts":count})),
            )
        })
        .collect())
}

impl AccountHub {
    pub(super) fn address(&self, e: &Endpoint) -> String {
        super::judge::endpoint_address(self.account_name(), e)
    }
    pub(super) fn view(&self, e: &Endpoint) -> Value {
        let f = fields(e);
        let mut view = json!({"id":e.id,"address":self.address(e),"machine":e.machine,"kind":e.kind,"harness":f["harness"],"model":f["model"],"cwd":f["cwd"],"labels":f.get("labels").cloned().unwrap_or_else(||json!({})),"status":f["status"],"presence":f.get("presence").cloned().unwrap_or(json!("offline")),"last_seen":e.last_seen.map(iso),"title":f["title"]});
        if e.kind == "agent" {
            let now = crate::now_ms();
            let seen = self.observed_activity.get(&e.id).copied();
            view["active_at"] = json!(iso(Self::active_at_parsed(e, &f, now, seen)));
            if self.historic_parsed(e, &f, now, seen) {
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
            view["scope"] = json!(scope::preset(&f));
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
            && self.historic_parsed(e, &f, now, seen)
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
    pub(super) fn fleet(&self, event: Value) {
        self.fleet_many(vec![event]);
    }
    /// fleet events of one call, queued on each watcher as one slot, so a mirror of many rows cannot fill a
    /// watcher's queue and close it as a slow client
    pub(super) fn fleet_many(&self, events: Vec<Value>) {
        if events.is_empty() {
            return;
        }
        let at = json!(iso(crate::now_ms()));
        let frames: Vec<String> = events
            .into_iter()
            .map(|mut event| {
                event["at"] = at.clone();
                if let Some(dash) = super::dashboard::dashboard_event(&event) {
                    let _ = self.dashboard.send(dash);
                }
                json!({"jsonrpc":"2.0","method":"fleet","params":event}).to_string()
            })
            .collect();
        for c in self.connections.values().filter(|c| c.watching) {
            if let Some(s) = &c.socket {
                s.send_many(frames.clone());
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
        let mut frames: HashMap<Option<bool>, Vec<String>> = HashMap::new();
        for (id, c) in self
            .connections
            .iter()
            .filter(|(_, c)| c.role == "bridge" && c.machine != machine)
        {
            if let Some(s) = &c.socket {
                let own = bound.map(|bound| {
                    c.grant
                        .as_ref()
                        .is_some_and(|g| g.actor_id == bound.actor_id)
                });
                let list = match frames.entry(own) {
                    std::collections::hash_map::Entry::Occupied(entry) => entry.into_mut(),
                    std::collections::hash_map::Entry::Vacant(entry) => entry.insert(
                        endpoint_frames(machine, endpoints.clone(), full, released, own)
                            .inspect_err(|error| {
                                tracing::warn!(machine, error = %error.message, "the endpoints of a machine were not announced");
                            })?,
                    ),
                };
                let mut held = self.follow_ups.lock().ok();
                match held.as_mut().and_then(|held| held.get_mut(id)) {
                    Some(pending) => pending.extend(list.iter().cloned()),
                    None => {
                        s.send_many(list.clone());
                    }
                }
            }
        }
        Ok(())
    }
    /// the frames held for a bridge until its hello's response is out
    pub(super) fn take_follow_ups(&self, id: &str) -> Vec<String> {
        self.follow_ups
            .lock()
            .ok()
            .and_then(|mut held| held.remove(id))
            .unwrap_or_default()
    }
    pub(super) async fn closed(&mut self, id: &str, replaced: bool) {
        self.handshakes.remove(id);
        self.take_follow_ups(id);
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
                    e.fields = f.to_string();
                } else if !direct {
                    continue;
                }
                if direct
                    && e.token_hash.is_some()
                    && self
                        .connections
                        .values()
                        .any(|other| other.role == "bridge" && other.machine == e.machine)
                {
                    changes
                        .adopt_claims
                        .push((e.id.clone(), e.token_hash.take(), crate::now_ms()));
                    adopted.push(e.id.clone());
                }
                e.last_seen = Some(crate::now_ms());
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
            changes
                .require_bindings
                .push((c.machine.clone(), c.binding.clone()));
        }
        if self.write_rows(changes).await.is_ok() {
            if bound {
                let _ = self
                    .announce(&c.machine, updated.clone(), false, false)
                    .await;
            }
            self.fleet_many(
                updated
                    .iter()
                    .map(|view| json!({"type":"presence","machine":c.machine,"endpoint":view["address"],"presence":view["presence"]}))
                    .collect(),
            );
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
        self.delivery_with_rows(d, inbox, &self.all_endpoints().await?)
            .await
    }
    pub(super) async fn delivery_with_rows(
        &self,
        d: &Delivery,
        inbox: bool,
        endpoints: &[Endpoint],
    ) -> Result<Value> {
        let message = self
            .store
            .message(&self.account_id, &d.message_id)
            .await?
            .ok_or_else(|| Error::new("not_found", "message expired"))?;
        let value: Value = serde_json::from_str(&message.envelope)
            .map_err(|_| Error::new("unavailable", "invalid stored message"))?;
        Ok(self.render_delivery(value, &message.from_ep, d, endpoints, inbox))
    }
    fn render_delivery(
        &self,
        mut value: Value,
        from_ep: &str,
        d: &Delivery,
        endpoints: &[Endpoint],
        inbox: bool,
    ) -> Value {
        if let Some(e) = endpoints.iter().find(|e| e.id == d.endpoint) {
            if value["to"].as_str().is_some_and(|s| s.contains(',')) {
                value["to"] = json!(self.address(e));
            }
            if let Some(sender) = endpoints.iter().find(|e| e.id == from_ep) {
                value["from"]["address"] = json!(self.address(sender));
                let f = fields(sender);
                value["from"]["claims"]["harness"] = f["harness"].clone();
                value["from"]["claims"]["model"] = f["model"].clone();
                if let Some(rel) = scope::relation(sender, e).filter(|_| value["via"].is_null()) {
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
        value
    }
    pub(super) async fn push(&self, deliveries: &[Delivery]) -> Result<()> {
        self.push_with_capacity(deliveries, false).await.map(|_| ())
    }
    pub(super) async fn push_with_capacity(
        &self,
        deliveries: &[Delivery],
        wait: bool,
    ) -> Result<usize> {
        let everyone = self.all_endpoints().await?;
        let mut messages: HashMap<String, (Value, String)> = HashMap::new();
        for d in deliveries {
            if !messages.contains_key(&d.message_id) {
                let message = self
                    .store
                    .message(&self.account_id, &d.message_id)
                    .await?
                    .ok_or_else(|| Error::new("not_found", "message expired"))?;
                let value = serde_json::from_str(&message.envelope)
                    .map_err(|_| Error::new("unavailable", "invalid stored message"))?;
                messages.insert(d.message_id.clone(), (value, message.from_ep));
            }
        }
        let by_id: HashMap<&str, &Endpoint> = everyone
            .iter()
            .filter(|e| !retired(e))
            .map(|e| (e.id.as_str(), e))
            .collect();
        let mut batches: HashMap<String, (super::SocketHandle, Vec<String>)> = HashMap::new();
        let mut access = obj::MailAccess::default();
        let mut machines = None;
        let mut serves: HashMap<String, bool> = HashMap::new();
        let mut changed_claims = HashMap::new();
        let mut sent = 0;
        for d in deliveries {
            let Some(e) = by_id.get(d.endpoint.as_str()).copied() else {
                continue;
            };
            let (value, from_ep) = &messages[&d.message_id];
            if !access.can_receive(self, &e.id, value).await? {
                continue;
            }
            if !value["obj"].is_null() && !e.machine.is_empty() {
                if machines.is_none() && access.machines().is_none() {
                    machines = Some(self.store.machines(&self.account_id).await?);
                }
                let known = access
                    .machines()
                    .or(machines.as_deref())
                    .unwrap_or_default();
                if !serves.contains_key(&e.machine) {
                    serves.insert(
                        e.machine.clone(),
                        self.obj_machine(&e.machine, known).await?,
                    );
                }
                if serves.get(&e.machine) == Some(&false) {
                    continue;
                }
                // A bridge can subscribe after leave but before its first mirror.
                if e.token_hash.is_none()
                    && fields(e)["auth"] == "account"
                    && let Some(bridge) = known
                        .iter()
                        .find(|m| m.name == e.machine && m.kind == "bridge")
                {
                    let changed = match changed_claims.entry(e.id.as_str()) {
                        Entry::Occupied(entry) => *entry.get(),
                        Entry::Vacant(entry) => {
                            let member = self.store.claim_member(&self.account_id, &e.id).await?;
                            let actor = Some(bridge.actor_id.as_str());
                            let drop_mail =
                                bridge_must_drop_objective_mail(member.as_deref(), actor);
                            *entry.insert(drop_mail)
                        }
                    };
                    if changed {
                        continue;
                    }
                }
            }
            let rendered = self.render_delivery(value.clone(), from_ep, d, &everyone, false);
            let mut pushed = false;
            for (id, c) in self.connections.iter().filter(|(_, c)| {
                c.role == "bridge"
                    && c.subscribed
                    && c.machine == e.machine
                    && e.token_hash.is_none()
            }) {
                if let Some(s) = &c.socket {
                    pushed = true;
                    let frame = json!({"jsonrpc":"2.0","method":"deliver","params":{"seq":d.seq,"endpoint":format!("{}/{}",e.machine,e.handle),"message":rendered.clone()}}).to_string();
                    if wait {
                        if !s.send_wait(frame).await {
                            return Err(Error::new("unavailable", "connection closed"));
                        }
                    } else {
                        batches
                            .entry(id.clone())
                            .or_insert_with(|| (s.clone(), Vec::new()))
                            .1
                            .push(frame);
                    }
                }
            }
            if pushed {
                sent += 1;
            }
            if !pushed && e.token_hash.is_none() {
                let message = rendered;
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
        for (socket, frames) in batches.into_values() {
            socket.send_many(frames);
        }
        Ok(sent)
    }
}
