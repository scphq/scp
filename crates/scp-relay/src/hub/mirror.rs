use super::*;
use scp_relay_store::mirror_holder;
use std::collections::{BTreeMap, HashSet};
use validation::{handle, labels, no_secret, pattern};

pub(super) fn grant_mirror<'a>(
    rows: &'a [Endpoint],
    machine: &str,
    handle: &str,
    expected: Option<&str>,
) -> Result<&'a Endpoint> {
    let Some(row) = rows
        .iter()
        .find(|e| e.machine == machine && e.handle == handle)
    else {
        let mut error = Error::new("unavailable", "waiting for the grant mirror");
        error.retry = Some(1);
        return Err(error);
    };
    let f = fields(row);
    let matches = match expected {
        None => handle.is_empty() && row.kind == "human",
        Some(h) => row.kind == "agent" && mirror_holder(&f) == Some(h),
    };
    if row.token_hash.is_some() || f["auth"] != "account+bridge" || !matches {
        return Err(Error::new(
            "unauthorized",
            "the grant mirror or its holder changed",
        ));
    }
    Ok(row)
}

impl AccountHub {
    pub(super) async fn mirror(&mut self, c: &Connection, p: &Value) -> Result<Value> {
        let list = p["endpoints"]
            .as_array()
            .ok_or_else(|| invalid("endpoints must be a list"))?;
        let cap = self.limits.cap("endpoints").unwrap_or(1_000_000);
        if list.len() as u64 > cap {
            return Err(Error::new(
                "too_large",
                &format!(
                    "at most {cap} endpoints on this relay, and this mirror carries {}; the deployment raises the endpoints key of SCP_LIMITS",
                    list.len()
                ),
            ));
        }
        let mut parsed = BTreeMap::new();
        for v in list {
            let (name, f) = parse(v, c.grant.as_ref())?;
            parsed.insert(name, (v.clone(), f));
        }
        let mut full = p["full"] == true;
        let mut seen = HashSet::new();
        let mut sync = None;
        let mut synced = false;
        let mut newly_broken = None;
        if let Some(s) = p.get("sync").filter(|v| !v.is_null()) {
            let id = string(s, "id");
            let part = s["part"].as_u64().unwrap_or(0);
            let parts = s["parts"].as_u64().unwrap_or(0);
            if id.is_empty()
                || id.encode_utf16().count() > 64
                || part == 0
                || parts == 0
                || part > parts
                || parts > 4096
            {
                return Err(invalid("invalid mirror sync"));
            }
            synced = true;
            sync = self.syncs.get(&c.machine).cloned();
            let broken = self
                .broken_syncs
                .iter()
                .any(|(machine, prior)| machine == &c.machine && prior == id);
            if part == 1 && !broken && sync.as_ref().is_none_or(|s| s.id != id) {
                sync = Some(SyncState {
                    id: id.into(),
                    parts,
                    next: 1,
                    seen: HashSet::new(),
                });
            }
            let intact = sync
                .as_ref()
                .is_some_and(|s| s.id == id && s.parts == parts && s.next == part);
            full = intact && part == parts;
            if intact {
                if let Some(s) = &mut sync {
                    seen = s.seen.clone();
                    s.next += 1;
                }
            } else {
                if !broken {
                    newly_broken = Some(id.to_owned());
                }
                sync = None;
            }
            if full {
                sync = None;
            }
        }
        let renames_any = parsed
            .values()
            .any(|(raw, _)| !string(raw, "was").is_empty());
        let original = if renames_any || self.limits.cap("endpoints").is_some() {
            self.endpoints().await?
        } else {
            self.mirror_rows(&c.machine, &parsed, full).await?
        };
        let mut endpoints = original.clone();
        let at: HashMap<&str, usize> = original
            .iter()
            .enumerate()
            .map(|(i, e)| (e.id.as_str(), i))
            .collect();
        let on_machine: HashMap<&str, &Endpoint> = original
            .iter()
            .filter(|e| e.machine == c.machine)
            .map(|e| (e.handle.as_str(), e))
            .collect();
        let by_id = |id: &str| at.get(id).map(|&i| &original[i]);
        let now = crate::now_ms();
        let mut changes = HubWrite {
            holder_at: Some(now),
            ..HubWrite::default()
        };
        let raw_views: BTreeMap<String, Value> = parsed
            .iter()
            .map(|(name, (raw, _))| (name.clone(), raw.clone()))
            .collect();
        let mut renames = BTreeMap::new();
        let renamed: HashSet<String> = parsed
            .values()
            .map(|(raw, _)| string(raw, "was").to_string())
            .filter(|was| !was.is_empty())
            .collect();
        let added = parsed
            .iter()
            .filter(|(name, (raw, _))| {
                let was = string(raw, "was");
                !(on_machine.contains_key(name.as_str())
                    || (handle(was) && on_machine.get(was).is_some_and(|e| e.token_hash.is_none())))
            })
            .count() as u64;
        if added > 0 {
            self.endpoint_room(&endpoints, added)?;
        }
        let moves = moves(&original, &c.machine, &parsed, &renamed);
        for (name, (raw, mut f)) in parsed {
            seen.insert(name.clone());
            if seen.len() > 65536 {
                return Err(Error::new(
                    "too_large",
                    "mirror sync has too many endpoints",
                ));
            }
            let named = on_machine
                .get(name.as_str())
                .copied()
                .filter(|e| !moves.values().any(|id| id == &e.id));
            let old = moves.get(&name).and_then(|id| by_id(id)).or(named).cloned();
            let existing = old
                .as_ref()
                .and_then(|old| at.get(old.id.as_str()).copied());
            if old.is_none() {
                self.endpoint_room(&endpoints, 1)?;
            }
            if old.as_ref().is_some_and(|e| e.token_hash.is_some()) {
                continue;
            }
            if let Some(old) = &old {
                let before = fields(old);
                if old.kind == "agent" && before["auth"] != "account+bridge" {
                    changes.adopt_claims.push((old.id.clone(), None, now));
                }
                if f["incarnation"].is_null() {
                    f["incarnation"] = before["incarnation"].clone();
                }
                let fresh = !f["incarnation"].is_null()
                    && !before["incarnation"].is_null()
                    && f["incarnation"] != before["incarnation"];
                for key in [
                    "tree",
                    "parent_ep",
                    "depth",
                    "parent_addr",
                    "rules",
                    "caps",
                    "title",
                    "wake",
                    "incarnation",
                ] {
                    if raw.get(key).is_none() {
                        f[key] = if fresh && key != "incarnation" {
                            Value::Null
                        } else {
                            before[key].clone()
                        };
                    }
                }
                if f["active_at"].is_null()
                    && let Some(o) = f.as_object_mut()
                {
                    o.remove("active_at");
                }
                if f["presence"] == "hibernated" {
                    f["waking_until"] = before["waking_until"].clone();
                }
                for key in ["received_at", "received_hop"] {
                    if let Some(value) = before.get(key) {
                        f[key] = value.clone();
                    }
                }
                if !fresh {
                    f["caps"] = scope::sticky_caps(&before["caps"], &f["caps"]);
                }
                if fresh
                    && mirror_holder(&f)
                        .zip(mirror_holder(&before))
                        .is_some_and(|(next, was)| next != was)
                {
                    changes.clear_inboxes.push(old.id.clone());
                }
                if old.handle != name {
                    renames.insert(old.id.clone(), old.handle.clone());
                }
            }
            f["auth"] = json!("account+bridge");
            let online = matches!(string(&f, "presence"), "online" | "idle");
            let parsed_seen = raw["last_seen"].as_str().and_then(validation::timestamp);
            let e = Endpoint {
                id: old
                    .as_ref()
                    .map_or_else(|| validation::new_id("ep_"), |e| e.id.clone()),
                machine: c.machine.clone(),
                handle: name,
                kind: string(&raw, "kind").into(),
                token_hash: None,
                last_seen: parsed_seen.or(if online {
                    Some(now)
                } else {
                    old.as_ref().and_then(|e| e.last_seen)
                }),
                created_at: old.as_ref().map_or(now, |e| e.created_at),
                fields: f.to_string(),
            };
            if let Some(i) = existing {
                if let Some(slot) = endpoints.get_mut(i) {
                    *slot = e;
                }
            } else {
                endpoints.push(e);
            }
        }
        let placed = endpoints.clone();
        let index: HashMap<_, _> = placed
            .iter()
            .map(|e| (format!("{}/{}", e.machine, e.handle), e))
            .collect();
        let agents: HashMap<_, _> = placed
            .iter()
            .filter(|e| e.machine == c.machine && e.kind == "agent" && e.token_hash.is_none())
            .map(|e| (e.handle.as_str(), e))
            .collect();
        let renaming: BTreeMap<String, String> = renames
            .iter()
            .filter_map(|(id, was)| {
                placed
                    .iter()
                    .find(|row| &row.id == id)
                    .map(|row| (was.clone(), row.handle.clone()))
            })
            .collect();
        let followed: BTreeMap<&String, &String> = renaming
            .iter()
            .filter(|(was, _)| !renaming.values().any(|to| to == *was))
            .collect();
        for e in &mut endpoints {
            let mut f = fields(e);
            let mut placed_scope = false;
            if e.machine == c.machine && e.kind == "agent" && raw_views.contains_key(&e.handle) {
                if let Some((tree, parent, depth)) =
                    placement(&e.handle, &agents, &raw_views, &mut HashSet::new())
                {
                    placed_scope = true;
                    f["tree"] = tree;
                    f["parent_ep"] = parent;
                    f["depth"] = depth;
                } else {
                    let previous = by_id(&e.id).map(fields);
                    let fresh = previous.as_ref().is_some_and(|old| {
                        !old["incarnation"].is_null() && old["incarnation"] != f["incarnation"]
                    });
                    for key in ["tree", "parent_ep", "depth"] {
                        f[key] = if fresh {
                            Value::Null
                        } else {
                            previous.as_ref().map_or(Value::Null, |v| v[key].clone())
                        };
                    }
                }
                if !f["parent_ep"].is_null() || linked_loop(e, &f, &index) {
                    f["parent_addr"] = Value::Null;
                }
            }
            let supplied = e.machine == c.machine
                && raw_views
                    .get(&e.handle)
                    .is_some_and(|view| view.get("parent_addr").is_some());
            if let Some(parent) = f["parent_addr"]
                .as_str()
                .and_then(|addr| addr.strip_prefix(&format!("{}/", c.machine)))
                .and_then(|name| {
                    if supplied {
                        followed.get(&name.to_owned()).copied()
                    } else {
                        renaming.get(name)
                    }
                })
            {
                f["parent_addr"] = json!(format!("{}/{}", c.machine, parent));
            }
            if e.machine == c.machine {
                rename_refs(&mut f["caps"], &renaming);
                for key in ["tree", "parent_ep"] {
                    if placed_scope {
                        continue;
                    }
                    if let Some(name) = f[key].as_str().and_then(|name| renaming.get(name)) {
                        f[key] = json!(name);
                    }
                }
            }
            if full && e.machine == c.machine && e.token_hash.is_none() && !seen.contains(&e.handle)
            {
                if f["wake"]
                    .as_str()
                    .is_some_and(|wake| !wake.starts_with("hook:"))
                {
                    f["wake"] = Value::Null;
                }
                match string(&f, "presence") {
                    "online" | "idle" => {
                        f["presence"] = json!("offline");
                        e.last_seen = Some(now);
                    }
                    "hibernated" => {
                        f["presence"] = json!("offline");
                        if let Some(o) = f.as_object_mut() {
                            o.remove("waking_until");
                        }
                    }
                    _ => {}
                }
            }
            e.fields = f.to_string();
        }
        let mut notifications = Vec::new();
        for e in endpoints {
            let old = by_id(&e.id);
            let shown = |e: &Endpoint| {
                let mut f = fields(e);
                if let Some(o) = f.as_object_mut() {
                    o.remove("active_at");
                }
                f
            };
            let changed = old.is_none_or(|old| {
                *old != e
                    && (old.handle != e.handle || old.kind != e.kind || shown(old) != shown(&e))
            });
            if changed && e.machine == c.machine {
                let mut view = self.view(&e);
                if let Some(was) = renames.get(&e.id) {
                    view["was"] = json!(was);
                }
                notifications.push(view);
            }
            if old != Some(&e) {
                changes.endpoints.push(e);
            }
        }
        if let Some(g) = &c.grant {
            changes
                .require_machines
                .push((c.machine.clone(), Some(g.token_id.clone())));
            changes
                .require_bindings
                .push((c.machine.clone(), c.binding.clone()));
        }
        self.write_bound(changes).await?;
        if notifications.iter().any(|v| {
            v["presence"] == "hibernated"
                && by_id(v["id"].as_str().unwrap_or_default())
                    .is_none_or(|e| fields(e)["presence"] != "hibernated")
        }) {
            self.forget_wake_hold(Some(&c.machine)).await?;
        }
        if let Some(id) = newly_broken {
            if self.broken_syncs.len() >= 256 {
                self.broken_syncs.pop_front();
            }
            self.broken_syncs.push_back((c.machine.clone(), id));
        }
        if synced && sync.is_none() {
            self.syncs.remove(&c.machine);
        }
        if let Some(mut state) = sync {
            state.seen = seen;
            self.syncs.insert(c.machine.clone(), state);
        }
        let announced = if full {
            let rows = self
                .store
                .endpoints(&self.account_id, Some(&c.machine))
                .await?;
            let moved: HashSet<&str> = notifications
                .iter()
                .filter_map(|v| v["id"].as_str())
                .collect();
            self.reachable_rows(&rows, |e| moved.contains(e.id.as_str()))
                .into_iter()
                .map(|e| self.view(e))
                .collect()
        } else {
            notifications.clone()
        };
        if full || !announced.is_empty() {
            self.announce(&c.machine, announced, full, false).await?;
        }
        let mut events = Vec::new();
        for v in &notifications {
            let before = by_id(v["id"].as_str().unwrap_or_default());
            if before.is_none_or(|e| fields(e)["presence"] != v["presence"])
                || v.get("was").is_some()
            {
                events.push(json!({"type":"presence","machine":c.machine,"endpoint":v["address"],"presence":v["presence"],"harness":v["harness"],"labels":v["labels"]}));
            }
            if before.is_some_and(|e| fields(e)["status"] != v["status"]) {
                events.push(json!({"type":"status","machine":c.machine,"endpoint":v["address"],"status":v["status"]}));
            }
        }
        self.fleet_many(events);
        if full
            || notifications.iter().any(|v| {
                v.get("was").is_some() || by_id(v["id"].as_str().unwrap_or_default()).is_none()
            })
        {
            self.dashboard_endpoints(&c.machine);
        }
        self.mirrored_full = full;
        Ok(json!({"changed":notifications.len()}))
    }
}
impl AccountHub {
    /// The rows a mirror without renames reads, by index: the rows its views name and their parents
    /// (every row of the machine for a full one, whose sweep reads them all), and the rows their
    /// `parent_addr` links lead through, so its cost follows the mirror and not the account
    async fn mirror_rows(
        &self,
        machine: &str,
        parsed: &BTreeMap<String, (Value, Value)>,
        full: bool,
    ) -> Result<Vec<Endpoint>> {
        let mut rows = if full {
            self.store
                .endpoints(&self.account_id, Some(machine))
                .await?
        } else {
            let mut handles: std::collections::BTreeSet<String> = parsed.keys().cloned().collect();
            for (raw, _) in parsed.values() {
                if let Some(parent) = raw["parent_ep"].as_str() {
                    handles.insert(parent.to_owned());
                }
            }
            let handles: Vec<String> = handles.into_iter().collect();
            self.store
                .endpoints_named(&self.account_id, machine, &handles)
                .await?
        };
        rows.retain(|e| !super::retired(e));
        let mut held: HashSet<String> = rows
            .iter()
            .map(|e| format!("{}/{}", e.machine, e.handle))
            .collect();
        let edges = |machine: &str, f: &Value| {
            let mut next = Vec::new();
            if let Some(p) = f["parent_ep"].as_str() {
                next.push(format!("{machine}/{p}"));
            }
            if let Some(p) = f["parent_addr"].as_str() {
                next.push(p.to_owned());
            }
            next
        };
        let mut wanted: Vec<String> = parsed
            .values()
            .flat_map(|(raw, _)| edges(machine, raw))
            .chain(rows.iter().flat_map(|e| edges(&e.machine, &fields(e))))
            .collect();
        for _ in 0..128 {
            wanted.retain(|key| !held.contains(key));
            if wanted.is_empty() {
                break;
            }
            let mut by_machine: BTreeMap<String, Vec<String>> = BTreeMap::new();
            for key in wanted.drain(..) {
                if let Some((m, h)) = key.rsplit_once('/') {
                    by_machine
                        .entry(m.to_owned())
                        .or_default()
                        .push(h.to_owned());
                }
                held.insert(key);
            }
            for (m, handles) in by_machine {
                for e in self
                    .store
                    .endpoints_named(&self.account_id, &m, &handles)
                    .await?
                {
                    wanted.extend(edges(&e.machine, &fields(&e)));
                    rows.push(e);
                }
            }
        }
        Ok(rows)
    }
}

fn parse(v: &Value, grant: Option<&Grant>) -> Result<(String, Value)> {
    if !v.is_object() {
        return Err(invalid("an endpoint is an object"));
    }
    let address = v["address"]
        .as_str()
        .ok_or_else(|| invalid("an endpoint needs an address"))?;
    let name = address.rsplit('/').next().unwrap_or("");
    let kind = string(v, "kind");
    if !matches!(kind, "agent" | "human")
        || (kind == "human" && !name.is_empty())
        || (kind == "agent" && !handle(name))
    {
        return Err(invalid("invalid endpoint address or kind"));
    }
    let mut f = json!({});
    if let Some(at) = v["active_at"]
        .as_str()
        .filter(|_| kind == "agent")
        .and_then(validation::timestamp)
    {
        f["active_at"] = json!(iso(at.min(crate::now_ms())));
    }
    for (key, max) in [("harness", 32), ("model", 128), ("cwd", 1024)] {
        f[key] = text(v.get(key), key, max)?;
    }
    let title = validation::one_line(v.get("title")).filter(Value::is_string);
    f["title"] = text(title.as_ref().or(v.get("title")), "title", 64)?;
    if f["title"] == "" {
        f["title"] = Value::Null;
    }
    if !f["harness"].is_null() && !scp_core::protocol::valid_harness(string(&f, "harness")) {
        return Err(invalid("invalid harness"));
    }
    f["labels"] = labels(v.get("labels"), grant)?;
    f["presence"] = v.get("presence").cloned().unwrap_or(json!("offline"));
    if !matches!(
        string(&f, "presence"),
        "online" | "idle" | "offline" | "hibernated"
    ) {
        return Err(invalid("invalid presence"));
    }
    f["status"] = match v.get("status") {
        None | Some(Value::Null) => Value::Null,
        Some(s) => {
            if !matches!(
                string(s, "state"),
                "working" | "waiting" | "blocked" | "done"
            ) {
                return Err(invalid("invalid status state"));
            }
            json!({"state":s["state"],"note":text(s.get("note"),"note",280)?.as_str().unwrap_or("")})
        }
    };
    if kind == "agent" {
        for key in ["tree", "parent_ep"] {
            f[key] = text(v.get(key), key, 128)?;
            if f[key] == "" {
                return Err(invalid("invalid tree field"));
            }
        }
        f["depth"] = v.get("depth").cloned().unwrap_or(Value::Null);
        if !f["depth"].is_null() && f["depth"].as_u64().is_none_or(|n| n > 1000) {
            return Err(invalid("invalid depth"));
        }
        f["parent_addr"] = v.get("parent_addr").cloned().unwrap_or(Value::Null);
        if !f["parent_addr"].is_null() {
            let addr = string(&f, "parent_addr");
            let (m, h) = addr.split_once('/').unwrap_or(("", ""));
            if !crate::valid_name(m) || !handle(h) {
                return Err(invalid("invalid parent_addr"));
            }
        }
        f["rules"] = v.get("rules").cloned().unwrap_or(Value::Null);
        scope::validate_rules(&f["rules"])?;
        f["caps"] = v.get("caps").cloned().unwrap_or(Value::Null);
        scope::validate_caps(&f["caps"])?;
        if json!([f["rules"], f["caps"]]).to_string().len() > 16384 {
            return Err(Error::new("too_large", "rules and caps exceed 16384 bytes"));
        }
        f["incarnation"] = v.get("incarnation").cloned().unwrap_or(Value::Null);
        if !f["incarnation"].is_null()
            && !pattern!(r"^[A-Za-z0-9._:-]{1,128}$", string(&f, "incarnation"))
        {
            return Err(invalid("invalid incarnation"));
        }
        f["wake"] = v
            .get("wake")
            .filter(|v| {
                v.as_str().is_some_and(|s| {
                    include_str!("wakes.txt").lines().any(|wake| wake == s)
                        || s.strip_prefix("hook:")
                            .is_some_and(scp_core::protocol::valid_harness)
                })
            })
            .cloned()
            .unwrap_or(Value::Null);
    }
    no_secret(name)?;
    for scanned in [&f["model"], &f["cwd"], &f["status"]["note"], &f["title"]] {
        if let Some(text) = scanned.as_str() {
            no_secret(text)?;
        }
    }
    no_secret(&f["labels"].to_string())?;
    Ok((name.into(), f))
}

fn placement(
    name: &str,
    rows: &HashMap<&str, &Endpoint>,
    raw: &BTreeMap<String, Value>,
    trail: &mut HashSet<String>,
) -> Option<(Value, Value, Value)> {
    let unknown = || (Value::Null, Value::Null, Value::Null);
    if !trail.insert(name.into()) || trail.len() > 128 {
        return Some(unknown());
    }
    let result = if let Some(view) = raw.get(name) {
        if view.get("parent_ep").is_none() && view.get("depth").is_none() {
            None
        } else if view.get("parent_ep").is_none() {
            Some(unknown())
        } else if view["parent_ep"].is_null() {
            Some(if view["depth"] == 0 {
                (json!(name), Value::Null, json!(0))
            } else {
                unknown()
            })
        } else if let Some(parent) = view["parent_ep"].as_str().and_then(|h| rows.get(h)) {
            let f = fields(parent);
            let up = placement(&parent.handle, rows, raw, trail).unwrap_or((
                f["tree"].clone(),
                f["parent_ep"].clone(),
                f["depth"].clone(),
            ));
            Some(if let Some(depth) = up.2.as_u64().filter(|d| *d < 32) {
                (
                    if up.0.is_null() {
                        json!(parent.handle)
                    } else {
                        up.0
                    },
                    json!(parent.handle),
                    json!(depth + 1),
                )
            } else {
                unknown()
            })
        } else {
            Some(unknown())
        }
    } else {
        None
    };
    trail.remove(name);
    result
}
fn linked_loop(e: &Endpoint, fields: &Value, rows: &HashMap<String, &Endpoint>) -> bool {
    let Some(mut key) = fields["parent_addr"].as_str().map(str::to_owned) else {
        return false;
    };
    let mut seen = HashSet::from([format!("{}/{}", e.machine, e.handle)]);
    for _ in 0..128 {
        if !seen.insert(key.clone()) {
            return true;
        }
        let Some(row) = rows.get(&key) else {
            return false;
        };
        let f = validation::fields(row);
        if let Some(p) = f["parent_ep"].as_str() {
            key = format!("{}/{p}", row.machine);
        } else if let Some(p) = f["parent_addr"].as_str() {
            key = p.into();
        } else {
            return false;
        }
    }
    true
}

fn rename_refs(value: &mut Value, renames: &BTreeMap<String, String>) {
    match value {
        Value::Object(map) => {
            for (key, value) in map {
                if matches!(key.as_str(), "by" | "via")
                    && let Some(name) = value
                        .as_str()
                        .and_then(|s| s.strip_prefix("ep:"))
                        .and_then(|s| renames.get(s))
                {
                    *value = json!(format!("ep:{name}"));
                    continue;
                }
                rename_refs(value, renames);
            }
        }
        Value::Array(values) => {
            for value in values {
                rename_refs(value, renames);
            }
        }
        _ => {}
    }
}

/// The rows a mirror's `was` moves, by the handle each moves to, read before any moves (SPEC 14.2):
/// a handle the same mirror renames away is free for another row, so a swap or a chain keeps each
/// row's id and queued mail, and a move onto a handle a row keeps is dropped, so that view updates
/// the row it names.
fn moves(
    original: &[Endpoint],
    machine: &str,
    parsed: &BTreeMap<String, (Value, Value)>,
    away: &HashSet<String>,
) -> HashMap<String, String> {
    let row = |name: &str| {
        original
            .iter()
            .find(|e| e.machine == machine && e.handle == name)
    };
    let mut moves: Vec<(String, String)> = Vec::new();
    let mut taken = HashSet::new();
    for (name, (raw, _)) in parsed {
        let was = string(raw, "was");
        if was.is_empty() || !handle(was) || (row(name).is_some() && !away.contains(name)) {
            continue;
        }
        let Some(old) = row(was)
            .filter(|old| old.token_hash.is_none() && old.kind == string(raw, "kind"))
        else {
            continue;
        };
        if taken.insert(old.id.clone()) {
            moves.push((name.clone(), old.id.clone()));
        }
    }
    loop {
        let leaving: HashSet<String> = moves.iter().map(|(_, id)| id.clone()).collect();
        let before = moves.len();
        moves.retain(|(name, id)| {
            row(name).is_none_or(|held| &held.id == id || leaving.contains(&held.id))
        });
        if moves.len() == before {
            return moves.into_iter().collect();
        }
    }
}
