//! External entries and mirror settings (SPEC 21.12): the ids an item or record has in other trackers.
use super::query::timestamp_ms;
use super::*;
use crate::sql_args;
use crate::types::{
    ObjEventType, ObjExternal, ObjExternalMap, ObjMirrorDirection, ObjMirrorOwner,
    ObjMirrorSettings, ObjRecordType, js_order,
};
use futures_util::future::BoxFuture;
use std::collections::{BTreeMap, HashMap};

pub(crate) const EXTERNAL_MAX: usize = 16;
pub(crate) const EXT_ID_CHARS: usize = 256;
const EXT_FIELDS: [&str; 4] = ["id", "url", "synced_version", "synced_at"];
const MIRROR_KEYS: [&str; 3] = ["enabled", "direction", "owns"];
const MIRROR_FIELDS: [&str; 24] = [
    "title",
    "body",
    "state",
    "status",
    "priority",
    "estimate",
    "due",
    "start_on",
    "target_on",
    "labels",
    "owner",
    "agent",
    "parent",
    "cycle",
    "milestone",
    "members",
    "initiatives",
    "archived",
    "label",
    "template",
    "comment",
    "relation",
    "link",
    "update",
];

/// Whether a record of this type carries external entries: every type but a view.
pub(crate) fn carries_external(kind: ObjRecordType) -> bool {
    kind != ObjRecordType::View
}

/// A system name: 1 to 32 of a-z, 0-9 and -.
pub(crate) fn system_ok(s: &str) -> bool {
    (1..=32).contains(&s.len())
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// An http(s) URL with a host: `http[s]://[userinfo@]host[:port][/?#…]`, no whitespace or control characters.
pub(crate) fn http_url(url: &str) -> bool {
    let rest = if url
        .get(..7)
        .is_some_and(|p| p.eq_ignore_ascii_case("http://"))
    {
        &url[7..]
    } else if url
        .get(..8)
        .is_some_and(|p| p.eq_ignore_ascii_case("https://"))
    {
        &url[8..]
    } else {
        return false;
    };
    if url.chars().any(|c| c <= ' ' || c == '\u{7f}') {
        return false;
    }
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let hostport = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
    let (host, port) = if hostport.starts_with('[') {
        match hostport.find(']') {
            Some(end) => (&hostport[..=end], &hostport[end + 1..]),
            None => return false,
        }
    } else {
        match hostport.split_once(':') {
            Some((h, _)) => (h, &hostport[h.len()..]),
            None => (hostport, ""),
        }
    };
    let host_ok = match host.strip_prefix('[').and_then(|h| h.strip_suffix(']')) {
        Some(inner) => inner.parse::<std::net::Ipv6Addr>().is_ok(),
        None => {
            !host.is_empty()
                && host
                    .chars()
                    .all(|c| c.is_alphanumeric() || matches!(c, '.' | '_' | '~' | '-'))
        }
    };
    let port_ok = match port.strip_prefix(':') {
        None => port.is_empty(),
        Some(p) => {
            (1..=5).contains(&p.len())
                && p.bytes().all(|b| b.is_ascii_digit())
                && p.parse::<u32>().is_ok_and(|n| n <= 65535)
        }
    };
    host_ok && port_ok
}

/// An external filter value, `<system>:<id>`, as its parts.
pub(crate) fn external_value(v: Option<&Value>) -> Option<(&str, &str)> {
    let (system, id) = v?.as_str()?.split_once(':')?;
    (system_ok(system) && !id.is_empty() && id.encode_utf16().count() <= EXT_ID_CHARS)
        .then_some((system, id))
}

/// An entry as given.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ExtInput {
    pub id: String,
    pub url: Option<String>,
    pub synced_version: Option<String>,
    pub synced_at: Option<i64>,
}

/// A row of `obj_external`.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ExtRow {
    pub system: String,
    pub ext_id: String,
    pub url: Option<String>,
    pub synced_version: Option<String>,
    pub synced_at: Option<i64>,
}

impl ExtRow {
    fn from_row(r: &Row) -> Res<Self> {
        Ok(Self {
            system: r.str("system")?,
            ext_id: r.str("ext_id")?,
            url: r.opt_str("url")?,
            synced_version: r.opt_str("synced_version")?,
            synced_at: r.opt_int("synced_at")?,
        })
    }

    fn entry(&self) -> ObjExternal {
        ObjExternal {
            id: self.ext_id.clone(),
            url: self.url.clone(),
            synced_version: self.synced_version.clone(),
            synced_at: iso(self.synced_at),
        }
    }
}

/// The input entries in the order given; `None` removes a system.
pub(crate) type ExternalInput = Vec<(String, Option<ExtInput>)>;

/// `external` as given: entries by system, null to remove one. `key` is an item's ext_key, and carries only its id.
pub(crate) fn external_input(v: &Value, item: bool) -> Res<ExternalInput> {
    let Value::Object(v) = v else {
        return Err(invalid("external is an object of system names"));
    };
    let mut out = Vec::new();
    for (system, e) in v {
        if !system_ok(system) {
            return Err(invalid("a system name is 1 to 32 of a-z, 0-9 and -"));
        }
        if system == "key" && !item {
            return Err(invalid("external.key is an item's ext_key"));
        }
        let e = match e {
            Value::Null => {
                out.push((system.clone(), None));
                continue;
            }
            Value::Object(e) => e,
            _ => {
                return Err(invalid(format!(
                    "external.{system} is {{id, url?, synced_version?, synced_at?}} or null"
                )));
            }
        };
        if let Some(k) = e.keys().find(|k| !EXT_FIELDS.contains(&k.as_str())) {
            return Err(invalid(format!("external.{system} has no field {k}")));
        }
        let id = e.get("id").and_then(Value::as_str);
        if system == "key" {
            if e.keys().any(|k| k != "id") {
                return Err(invalid("external.key carries only an id"));
            }
            let Some(id) = id.filter(|id| super::items::ext_key_ok(id)) else {
                return Err(invalid(
                    "ext_key is up to 128 of letters, digits and ._:/#-, or null",
                ));
            };
            out.push((
                system.clone(),
                Some(ExtInput {
                    id: id.to_owned(),
                    url: None,
                    synced_version: None,
                    synced_at: None,
                }),
            ));
            continue;
        }
        let Some(id) = id.filter(|id| !id.is_empty() && id.encode_utf16().count() <= EXT_ID_CHARS)
        else {
            return Err(invalid(format!(
                "external.{system}.id is 1 to {EXT_ID_CHARS} characters"
            )));
        };
        let url = match e.get("url") {
            None | Some(Value::Null) => None,
            Some(Value::String(u)) if u.encode_utf16().count() <= 2048 && http_url(u) => {
                Some(u.clone())
            }
            _ => {
                return Err(invalid(format!(
                    "external.{system}.url is an http(s) URL of at most 2048 characters, or null"
                )));
            }
        };
        let synced_version = match e.get("synced_version") {
            None | Some(Value::Null) => None,
            Some(Value::String(s)) if !s.is_empty() && s.encode_utf16().count() <= 128 => {
                Some(s.clone())
            }
            _ => {
                return Err(invalid(format!(
                    "external.{system}.synced_version is 1 to 128 characters, or null"
                )));
            }
        };
        let synced_at = match e.get("synced_at") {
            None | Some(Value::Null) => None,
            Some(Value::String(s)) if timestamp_ms(s).is_some() => timestamp_ms(s),
            _ => {
                return Err(invalid(format!(
                    "external.{system}.synced_at is an RFC 3339 timestamp with an offset, or null"
                )));
            }
        };
        out.push((
            system.clone(),
            Some(ExtInput {
                id: id.to_owned(),
                url,
                synced_version,
                synced_at,
            }),
        ));
    }
    Ok(out)
}

/// The entries of a target by system name, with an item's ext_key as `key`.
pub(crate) fn external_map(rows: &[ExtRow], ext_key: Option<&str>) -> ObjExternalMap {
    let mut out: ObjExternalMap = rows.iter().map(|r| (r.system.clone(), r.entry())).collect();
    if let Some(key) = ext_key {
        out.insert(
            "key".into(),
            ObjExternal {
                id: key.to_owned(),
                url: None,
                synced_version: None,
                synced_at: None,
            },
        );
    }
    out
}

/// A map as an answer's JSON, in the order a JavaScript server answers it.
pub(crate) fn external_json(map: &ObjExternalMap) -> Value {
    js_order(map, serde_json::value::Serializer).unwrap_or(Value::Null)
}

/// A map as it was before a change of it: the change's `to` systems removed, its `from` entries put back.
pub(crate) fn rewound(map: &Value, change: &Value) -> Value {
    let mut out: ObjExternalMap = serde_json::from_value(map.clone()).unwrap_or_default();
    if let Some(Value::Object(to)) = change.get("to") {
        for system in to.keys() {
            out.remove(system);
        }
    }
    if let Some(Value::Object(from)) = change.get("from") {
        for (system, e) in from {
            if let Ok(e) = serde_json::from_value(e.clone()) {
                out.insert(system.clone(), e);
            }
        }
    }
    external_json(&out)
}

/// A map with an item's ext_key as its `key` entry.
pub(crate) fn with_key(map: &Value, ext_key: Option<&str>) -> Value {
    let mut m: ObjExternalMap = serde_json::from_value(map.clone()).unwrap_or_default();
    m.remove("key");
    if let Some(key) = ext_key {
        m.insert(
            "key".into(),
            ObjExternal {
                id: key.to_owned(),
                url: None,
                synced_version: None,
                synced_at: None,
            },
        );
    }
    external_json(&m)
}

/// A space's mirrors setting.
pub(crate) fn mirrors_of(v: &Value) -> Res<BTreeMap<String, ObjMirrorSettings>> {
    let Value::Object(v) = v else {
        return Err(invalid("mirrors is an object of system names"));
    };
    if v.len() > EXTERNAL_MAX {
        return Err(invalid(format!(
            "mirrors names at most {EXTERNAL_MAX} systems"
        )));
    }
    let mut out = BTreeMap::new();
    for (system, m) in v {
        if !system_ok(system) {
            return Err(invalid("a system name is 1 to 32 of a-z, 0-9 and -"));
        }
        if system == "key" {
            return Err(invalid("key is the import key, not a mirror"));
        }
        let Value::Object(m) = m else {
            return Err(invalid(format!(
                "mirrors.{system} is {{enabled, direction, owns?}}"
            )));
        };
        if let Some(k) = m.keys().find(|k| !MIRROR_KEYS.contains(&k.as_str())) {
            return Err(invalid(format!("mirrors.{system} has no setting {k}")));
        }
        let Some(Value::Bool(enabled)) = m.get("enabled") else {
            return Err(invalid(format!("mirrors.{system}.enabled is a boolean")));
        };
        let Some(direction) = m
            .get("direction")
            .and_then(Value::as_str)
            .and_then(|d| d.parse::<ObjMirrorDirection>().ok())
        else {
            return Err(invalid(format!(
                "mirrors.{system}.direction is in, out or both"
            )));
        };
        let owns = match m.get("owns") {
            None => None,
            Some(Value::Object(owns)) => {
                let mut out = BTreeMap::new();
                for (field, owner) in owns {
                    if !MIRROR_FIELDS.contains(&field.as_str()) {
                        return Err(invalid(format!(
                            "mirrors.{system}.owns names no field {field}"
                        )));
                    }
                    let Some(owner) = owner
                        .as_str()
                        .and_then(|o| o.parse::<ObjMirrorOwner>().ok())
                    else {
                        return Err(invalid(format!(
                            "mirrors.{system}.owns.{field} is scp or external"
                        )));
                    };
                    out.insert(field.clone(), owner);
                }
                Some(out)
            }
            Some(_) => {
                return Err(invalid(format!(
                    "mirrors.{system}.owns is an object of fields"
                )));
            }
        };
        out.insert(
            system.clone(),
            ObjMirrorSettings {
                enabled: *enabled,
                direction,
                owns,
            },
        );
    }
    Ok(out)
}

/// A checked change of a target's entries: its event changes, and the writes to apply.
pub(crate) struct ExternalPlan {
    pub changes: Option<Map<String, Value>>,
    space: String,
    target: String,
    kind: String,
    writes: Vec<(String, Option<ExtInput>)>,
}

/// `external` split off an item's fields, with its `key` entry moved to `ext_key`.
pub(crate) fn item_external(mut set: Params) -> Res<(Params, Option<ExternalInput>)> {
    let Some(raw) = set.shift_remove("external") else {
        return Ok((set, None));
    };
    let mut input = external_input(&raw, true)?;
    if let Some(at) = input.iter().position(|(s, _)| s == "key") {
        let (_, entry) = input.remove(at);
        let key = entry.map(|e| Value::from(e.id)).unwrap_or(Value::Null);
        if let Some(given) = set.get("ext_key")
            && *given != key
        {
            return Err(invalid("ext_key and external.key differ"));
        }
        set.insert("ext_key".into(), key);
    }
    Ok((set, Some(input)))
}

impl Objectives {
    /// The stored entries of targets of one kind, by target; states also by space, since their ids repeat across spaces.
    pub(crate) fn external_rows<'a>(
        &'a self,
        targets: &'a [&'a str],
        kind: &'a str,
        space: Option<&'a str>,
    ) -> BoxFuture<'a, Res<HashMap<String, Vec<ExtRow>>>> {
        Box::pin(self.external_rows_now(targets, kind, space))
    }

    async fn external_rows_now(
        &self,
        targets: &[&str],
        kind: &str,
        space: Option<&str>,
    ) -> Res<HashMap<String, Vec<ExtRow>>> {
        let mut out: HashMap<String, Vec<ExtRow>> = HashMap::new();
        if targets.is_empty() {
            return Ok(out);
        }
        let mut args = vec![SqlValue::json_list(targets), SqlValue::from(kind)];
        if let Some(space) = space {
            args.push(space.into());
        }
        let rows = self
            .sql
            .all(
                &format!(
                    "SELECT * FROM obj_external WHERE target IN (SELECT value FROM json_each(?)) AND kind = ?{} ORDER BY system",
                    if space.is_some() { " AND space = ?" } else { "" }
                ),
                &args,
            )
            .await?;
        for r in &rows {
            out.entry(r.str("target")?)
                .or_default()
                .push(ExtRow::from_row(r)?);
        }
        Ok(out)
    }

    /// Record views of one kind with their `external`.
    pub(crate) fn with_external<'a>(
        &'a self,
        views: Vec<Value>,
        kind: &'a str,
        space: Option<&'a str>,
    ) -> BoxFuture<'a, Res<Vec<Value>>> {
        Box::pin(self.with_external_now(views, kind, space))
    }

    async fn with_external_now(
        &self,
        mut views: Vec<Value>,
        kind: &str,
        space: Option<&str>,
    ) -> Res<Vec<Value>> {
        let ids: Vec<String> = views
            .iter()
            .filter_map(|v| v.get("id").and_then(Value::as_str).map(str::to_owned))
            .collect();
        let id_refs: Vec<&str> = ids.iter().map(String::as_str).collect();
        let rows = self.external_rows(&id_refs, kind, space).await?;
        for v in &mut views {
            let id = v.get("id").and_then(Value::as_str).unwrap_or_default();
            let map = external_map(rows.get(id).map_or(&[][..], Vec::as_slice), None);
            if let Value::Object(m) = v {
                m.insert("external".into(), external_json(&map));
            }
        }
        Ok(views)
    }

    pub(crate) fn one_with_external<'a>(
        &'a self,
        view: Value,
        kind: &'a str,
        space: Option<&'a str>,
    ) -> BoxFuture<'a, Res<Value>> {
        Box::pin(self.one_with_external_now(view, kind, space))
    }

    async fn one_with_external_now(
        &self,
        view: Value,
        kind: &str,
        space: Option<&str>,
    ) -> Res<Value> {
        Ok(self
            .with_external(vec![view], kind, space)
            .await?
            .pop()
            .unwrap_or(Value::Null))
    }

    /// Checks a change of a target's entries. `keys` counts the target's ext_key after the change toward the limit.
    pub(crate) fn plan_external<'a>(
        &'a self,
        space: &'a Space,
        kind: &'a str,
        target: &'a str,
        input: &'a ExternalInput,
        keys: usize,
    ) -> BoxFuture<'a, Res<ExternalPlan>> {
        Box::pin(self.plan_external_now(space, kind, target, input, keys))
    }

    async fn plan_external_now(
        &self,
        space: &Space,
        kind: &str,
        target: &str,
        input: &ExternalInput,
        keys: usize,
    ) -> Res<ExternalPlan> {
        for url in input.iter().filter_map(|(_, e)| e.as_ref()?.url.as_deref()) {
            self.scan(&[url])?;
        }
        let current: BTreeMap<String, ExtRow> = self
            .external_rows(&[target], kind, Some(&space.row.id))
            .await?
            .remove(target)
            .unwrap_or_default()
            .into_iter()
            .map(|r| (r.system.clone(), r))
            .collect();
        let mut next: BTreeMap<String, ExtRow> = current.clone();
        for (system, e) in input {
            match e {
                None => {
                    next.remove(system);
                }
                Some(e) => {
                    next.insert(
                        system.clone(),
                        ExtRow {
                            system: system.clone(),
                            ext_id: e.id.clone(),
                            url: e.url.clone(),
                            synced_version: e.synced_version.clone(),
                            synced_at: e.synced_at,
                        },
                    );
                }
            }
        }
        if next.len() + keys > EXTERNAL_MAX {
            return Err(invalid(format!(
                "external names at most {EXTERNAL_MAX} systems"
            )));
        }
        let mut from = ObjExternalMap::new();
        let mut to = ObjExternalMap::new();
        let mut writes = Vec::new();
        for (system, e) in input {
            let was = current.get(system);
            let is = next.get(system);
            if was.map(ExtRow::entry) == is.map(ExtRow::entry) {
                continue;
            }
            if let Some(is) = is
                && Some(&is.ext_id) != was.map(|w| &w.ext_id)
            {
                let taken = sql::one(
                    self.sql(),
                    "SELECT target, kind FROM obj_external WHERE system = ? AND ext_id = ? AND space = ? AND kind = ? AND target != ?",
                    &sql_args![system, &is.ext_id, &space.row.id, kind, target],
                )
                .await?;
                if let Some(t) = taken {
                    let (t_target, t_kind) = (t.str("target")?, t.str("kind")?);
                    let holder = if t_kind == "item" {
                        self.short_of(&t_target).await?
                    } else {
                        format!("{t_kind} {t_target}")
                    };
                    return Err(invalid(format!(
                        "external {system}:{} is taken by {holder}",
                        is.ext_id
                    )));
                }
            }
            if let Some(was) = was {
                from.insert(system.clone(), was.entry());
            }
            if let Some(is) = is {
                to.insert(system.clone(), is.entry());
            }
            writes.push((system.clone(), e.clone()));
        }
        let changes = (!writes.is_empty()).then(|| {
            let mut m = Map::new();
            m.insert("from".into(), external_json(&from));
            m.insert("to".into(), external_json(&to));
            m
        });
        Ok(ExternalPlan {
            changes,
            space: space.row.id.clone(),
            target: target.to_owned(),
            kind: kind.to_owned(),
            writes,
        })
    }

    pub(crate) fn apply_external<'a>(&'a self, plan: &'a ExternalPlan) -> BoxFuture<'a, Res<()>> {
        Box::pin(self.apply_external_now(plan))
    }

    async fn apply_external_now(&self, plan: &ExternalPlan) -> Res<()> {
        if plan.writes.is_empty() {
            return Ok(());
        }
        let systems: Vec<_> = plan.writes.iter().map(|(s, _)| s).collect();
        self.sql
            .all(
                "DELETE FROM obj_external WHERE space = ? AND target = ? AND system IN (SELECT value FROM json_each(?))",
                &sql_args![&plan.space, &plan.target, SqlValue::json_list(&systems)],
            )
            .await?;
        let mut args = Vec::new();
        for (system, e) in &plan.writes {
            if let Some(e) = e {
                args.extend(sql_args![
                    &plan.space,
                    &plan.target,
                    &plan.kind,
                    system,
                    &e.id,
                    &e.url,
                    &e.synced_version,
                    e.synced_at
                ]);
            }
        }
        sql::insert_rows(
            self.sql(),
            "obj_external",
            &[
                "space",
                "target",
                "kind",
                "system",
                "ext_id",
                "url",
                "synced_version",
                "synced_at",
            ],
            &args,
            false,
        )
        .await
    }

    /// The `external` event of a change: no notification and no message.
    pub(crate) fn external_event<'a>(
        &'a self,
        ctx: &'a mut Ctx,
        space: &'a Space,
        item: Option<&'a ItemRow>,
        changes: Map<String, Value>,
        record: Option<Value>,
        actor: Option<&'a str>,
    ) -> BoxFuture<'a, Res<()>> {
        Box::pin(self.external_event_now(ctx, space, item, changes, record, actor))
    }

    async fn external_event_now(
        &self,
        ctx: &mut Ctx,
        space: &Space,
        item: Option<&ItemRow>,
        changes: Map<String, Value>,
        record: Option<Value>,
        actor: Option<&str>,
    ) -> Res<()> {
        let mut systems: Vec<String> = ["from", "to"]
            .iter()
            .filter_map(|k| changes.get(*k).and_then(Value::as_object))
            .flat_map(|m| m.keys().cloned())
            .collect();
        systems.sort();
        systems.dedup();
        let of = record
            .as_ref()
            .and_then(|r| r.get("type"))
            .and_then(Value::as_str)
            .map(|t| format!(" of {t}"))
            .unwrap_or_default();
        let mut wrapped = Map::new();
        wrapped.insert("external".into(), Value::Object(changes));
        self.event(
            ctx,
            space,
            item,
            ObjEventType::External,
            Some(wrapped),
            record,
            &format!("changed external {}{of}", systems.join(", ")),
            actor,
            &[],
        )
        .await
    }
}
