//! The `obj_*` request an objectives command sends, checked as `objCall` checks it.

use crate::args::Parsed;
use crate::{Fail, usage};
use scp_core::protocol::CLI_NAME;
use scp_mcp::objectives::link_kind;
use scp_mcp::tools::js_trim;
use serde_json::{Map, Value};

/// the request, plus what the caller resolves before sending it
#[derive(Debug, Clone, PartialEq)]
pub struct ObjCall {
    pub method: &'static str,
    pub params: Map<String, Value>,
    /// read the item first and send `initiatives` with `id` added or removed
    pub merge: Option<Merge>,
    /// `obj_watch` for one item: resolve its space and keep that item's events
    pub item: Option<String>,
    /// a close: read the item's kind, and a project or initiative gets a status instead of a state
    pub close: Option<&'static str>,
    /// a cycle named by alias: resolve it to the cycle's id in the item's space
    pub cycle: Option<&'static str>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Merge {
    pub id: String,
    pub remove: bool,
}

impl ObjCall {
    fn read(method: &'static str, params: Map<String, Value>) -> Self {
        ObjCall {
            method,
            params,
            merge: None,
            item: None,
            close: None,
            cycle: None,
        }
    }

    /// as `objCall` returns it, for the goldens
    pub fn to_json(&self) -> Value {
        let mut out = Map::new();
        out.insert("method".into(), Value::from(self.method));
        out.insert("params".into(), Value::Object(self.params.clone()));
        if let Some(merge) = &self.merge {
            out.insert(
                "merge".into(),
                serde_json::json!({"field": "initiatives", "id": merge.id, "remove": merge.remove}),
            );
        }
        if let Some(item) = &self.item {
            out.insert("item".into(), Value::from(item.as_str()));
        }
        if let Some(close) = self.close {
            out.insert("close".into(), Value::from(close));
        }
        if let Some(cycle) = self.cycle {
            out.insert("cycle".into(), Value::from(cycle));
        }
        Value::Object(out)
    }
}

pub const OBJ_VERBS: [&str; 4] = ["obj", "space", "initiative", "cycle"];

const ITEM_FIELDS: [&str; 13] = [
    "title", "body", "state", "prio", "estimate", "due", "start", "target", "owner", "agent",
    "parent", "cycle", "label",
];

const OBJ_FLAGS: [&str; 48] = [
    "kind",
    "space",
    "state",
    "status",
    "prio",
    "estimate",
    "due",
    "start",
    "target",
    "owner",
    "agent",
    "parent",
    "cycle",
    "label",
    "body",
    "view",
    "cursor",
    "release",
    "steal",
    "if-version",
    "comments",
    "links",
    "events",
    "children",
    "canceled",
    "comment",
    "blocks",
    "blocked-by",
    "related",
    "duplicate",
    "health",
    "off",
    "unread",
    "read",
    "read-all",
    "access",
    "timezone",
    "org",
    "archived",
    "role",
    "roster",
    "roster-space",
    "repo",
    "apply",
    "fresh",
    "pr-source",
    "once",
    "interval",
];
const SHARED_FLAGS: [&str; 7] = ["name", "title", "limit", "all", "rm", "reply-to", "tree"];

fn action_flags(verb: &str, action: &str) -> Option<Vec<&'static str>> {
    let item = || ITEM_FIELDS.to_vec();
    let with = |mut base: Vec<&'static str>, more: &[&'static str]| {
        base.extend_from_slice(more);
        base
    };
    Some(match (verb, action) {
        ("obj", "new") => with(vec!["kind", "space", "status"], &ITEM_FIELDS),
        ("obj", "ls") => vec!["space", "view", "limit", "cursor", "all"],
        ("obj", "show") | ("initiative", "show") => vec!["comments", "links", "events", "children"],
        ("obj", "claim") => vec!["release", "steal"],
        ("obj", "set") => with(item(), &["status", "if-version"]),
        ("obj", "mv") => vec!["if-version"],
        ("obj", "close") => vec!["canceled", "comment"],
        ("obj", "comment") => vec!["reply-to"],
        ("obj", "link") => vec![
            "kind",
            "title",
            "blocks",
            "blocked-by",
            "related",
            "duplicate",
        ],
        ("obj", "update") => vec!["health"],
        ("obj", "sub") => vec!["off"],
        ("obj", "inbox") => vec!["unread", "read", "read-all", "limit", "cursor"],
        ("obj", "import-ledger") => vec!["space", "roster", "roster-space", "repo", "apply"],
        ("obj", "wake") => vec!["fresh"],
        ("obj", "pr-sync") => vec!["once", "interval"],
        ("obj", "unlink" | "watch") => vec![],
        ("space", "ls") => vec!["all"],
        ("space", "new") => vec!["name", "body", "access", "timezone", "org"],
        ("space", "show") => vec![],
        ("space", "set") => vec![
            "name",
            "body",
            "access",
            "timezone",
            "archived",
            "pr-source",
        ],
        ("space", "member") => vec!["role", "tree", "rm"],
        ("initiative", "ls") => vec!["space", "limit", "cursor", "all"],
        ("initiative", "new") => vec![
            "space", "title", "body", "status", "prio", "owner", "target", "start", "label",
        ],
        ("initiative", "set") => vec![
            "title",
            "body",
            "status",
            "prio",
            "owner",
            "target",
            "start",
            "label",
            "if-version",
        ],
        ("initiative", "link") => vec!["rm"],
        ("cycle", "ls" | "add") => vec![],
        ("cycle", "new") => vec!["name"],
        _ => return None,
    })
}

fn usage_of(verb: &str) -> Fail {
    usage(match verb {
        "obj" => format!(
            "{CLI_NAME} obj takes new <title>, ls [query], show <item>, claim <item> [--release|--steal], set <item> <flags>, mv <item> <state>, close <item> [--canceled] [--comment text], comment <item> <text>, link <item> <url>|--blocks|--blocked-by|--related|--duplicate <item>, unlink <link or relation id>, update <item> --health on_track|at_risk|off_track <text>, watch [item|space], sub <item|space> [--off], inbox [--unread] [--read id,...|--read-all], wake <item> [note] [--fresh], pr-sync <space> [--once|--interval S] or import-ledger <ledger.md> [--roster roster.md] [--space S] [--roster-space S] [--repo name=owner/repo]... [--apply]"
        ),
        "space" => format!(
            "{CLI_NAME} space takes ls, new <slug> <KEY> [--name] [--access private|org_read|org_write], show <space>, set <space> <flags> or member <space> <principal> [--role admin|member|guest] [--tree] [--rm]"
        ),
        "initiative" => format!(
            "{CLI_NAME} initiative takes ls [query], new <title>, show <initiative>, set <initiative> <flags> or link <initiative> <project> [--rm]"
        ),
        _ => format!(
            "{CLI_NAME} cycle takes ls <space>, new <space> <starts_on> <ends_on> [--name] or add <item> <cycle|current|next|none>"
        ),
    })
}

const PRIORITIES: [(&str, i64); 5] = [
    ("none", 0),
    ("urgent", 1),
    ("high", 2),
    ("medium", 3),
    ("low", 4),
];
const HEALTH: [&str; 3] = ["on_track", "at_risk", "off_track"];
const ACCESS: [&str; 3] = ["private", "org_read", "org_write"];
const ROLES: [&str; 3] = ["admin", "member", "guest"];
const KINDS: [&str; 3] = ["issue", "project", "initiative"];
const LINK_KINDS: [&str; 7] = [
    "pr",
    "commit",
    "release",
    "artifact",
    "doc",
    "attachment",
    "other",
];

fn digits(text: &str) -> bool {
    !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit())
}

fn is_date(text: &str) -> bool {
    let b = text.as_bytes();
    b.len() == 10
        && b[4] == b'-'
        && b[7] == b'-'
        && [&text[0..4], &text[5..7], &text[8..10]]
            .iter()
            .all(|part| digits(part))
}

fn one_of(parsed: &Parsed, key: &str, allowed: &[&str]) -> Result<Option<String>, Fail> {
    match parsed.text(key) {
        Some(value) if !allowed.contains(&value) => {
            Err(usage(format!("--{key} takes {}", allowed.join(", "))))
        }
        value => Ok(value.map(str::to_owned)),
    }
}

fn count(value: Option<&str>, flag: &str) -> Result<Option<Value>, Fail> {
    match value {
        None => Ok(None),
        Some(text) if digits(text) && text.len() <= 9 => {
            Ok(Some(Value::from(text.parse::<u64>().unwrap_or(0))))
        }
        Some(_) => Err(usage(format!("--{flag} takes a whole number"))),
    }
}

fn priority(value: Option<&str>) -> Result<Option<Value>, Fail> {
    let Some(value) = value else { return Ok(None) };
    let lower = value.to_lowercase();
    if let Some((_, n)) = PRIORITIES.iter().find(|(name, _)| *name == lower) {
        return Ok(Some(Value::from(*n)));
    }
    if value.len() == 1 && (b'0'..=b'4').contains(&value.as_bytes()[0]) {
        return Ok(Some(Value::from(i64::from(value.as_bytes()[0] - b'0'))));
    }
    Err(usage(
        "--prio takes urgent, high, medium, low, none or 0 to 4",
    ))
}

fn date(parsed: &Parsed, key: &str) -> Result<Option<Value>, Fail> {
    match parsed.text(key) {
        None => Ok(None),
        Some("none") => Ok(Some(Value::Null)),
        Some(text) if is_date(text) => Ok(Some(Value::from(text))),
        Some(_) => Err(usage(format!("--{key} takes a date YYYY-MM-DD, or none"))),
    }
}

fn nullable(value: Option<&str>) -> Option<Value> {
    value.map(|v| {
        if v == "none" {
            Value::Null
        } else {
            Value::from(v)
        }
    })
}

/// a number as `Number(text)` reads it, written as an integer when it is one
fn number(text: &str) -> Value {
    let n: f64 = text.parse().unwrap_or(0.0);
    if n.fract() == 0.0 && n.abs() < 1e15 {
        Value::from(n as i64)
    } else {
        Value::from(n)
    }
}

fn estimate(value: Option<&str>) -> Result<Option<Value>, Fail> {
    let Some(value) = value else { return Ok(None) };
    if value == "none" {
        return Ok(Some(Value::Null));
    }
    let (whole, fraction) = match value.split_once('.') {
        Some((whole, fraction)) => (whole, Some(fraction)),
        None => (value, None),
    };
    let fits =
        digits(whole) && whole.len() <= 6 && fraction.is_none_or(|f| digits(f) && f.len() <= 3);
    if !fits {
        return Err(usage("--estimate takes a number, or none"));
    }
    Ok(Some(number(value)))
}

fn put(map: &mut Map<String, Value>, key: &str, value: Option<Value>) {
    if let Some(value) = value {
        map.insert(key.to_owned(), value);
    }
}

fn text(parsed: &Parsed, key: &str) -> Option<Value> {
    parsed.text(key).map(Value::from)
}

fn item_fields(parsed: &Parsed, kind: Option<&str>) -> Result<Map<String, Value>, Fail> {
    let status = parsed.text("status");
    if status.is_some() && kind == Some("issue") {
        return Err(usage("an issue has a --state, not a --status"));
    }
    let mut set = Map::new();
    put(&mut set, "title", text(parsed, "title"));
    put(&mut set, "body", text(parsed, "body"));
    put(&mut set, "state", text(parsed, "state"));
    put(&mut set, "status", status.map(Value::from));
    put(&mut set, "priority", priority(parsed.text("prio"))?);
    put(&mut set, "estimate", estimate(parsed.text("estimate"))?);
    put(&mut set, "due", date(parsed, "due")?);
    put(&mut set, "start_on", date(parsed, "start")?);
    put(&mut set, "target_on", date(parsed, "target")?);
    put(&mut set, "owner", nullable(parsed.text("owner")));
    put(&mut set, "agent", nullable(parsed.text("agent")));
    put(&mut set, "parent", nullable(parsed.text("parent")));
    put(&mut set, "cycle", nullable(parsed.text("cycle")));
    if let Some(labels) = parsed.text("label") {
        let names: Vec<Value> = if labels == "none" {
            Vec::new()
        } else {
            labels
                .split(',')
                .map(js_trim)
                .filter(|name| !name.is_empty())
                .map(Value::from)
                .collect()
        };
        set.insert("labels".into(), Value::Array(names));
    }
    Ok(set)
}

fn include(parsed: &Parsed, params: &mut Map<String, Value>) {
    let parts: Vec<Value> = [
        ("children", &["children"][..]),
        ("comments", &["comments"]),
        ("links", &["links", "relations"]),
        ("events", &["events"]),
    ]
    .iter()
    .filter(|(flag, _)| parsed.on(flag))
    .flat_map(|(_, parts)| parts.iter().map(|part| Value::from(*part)))
    .collect();
    if !parts.is_empty() {
        params.insert("include".into(), Value::Array(parts));
    }
}

fn versioned(parsed: &Parsed, params: &mut Map<String, Value>) -> Result<(), Fail> {
    put(
        params,
        "if_version",
        count(parsed.text("if-version"), "if-version")?,
    );
    Ok(())
}

fn page(parsed: &Parsed, params: &mut Map<String, Value>) -> Result<(), Fail> {
    put(params, "limit", count(parsed.text("limit"), "limit")?);
    put(params, "cursor", text(parsed, "cursor"));
    Ok(())
}

fn needs(words: &[String], least: usize, most: usize, verb: &str) -> Result<(), Fail> {
    if words.len() < least || words.len() > most {
        Err(usage_of(verb))
    } else {
        Ok(())
    }
}

fn params(entries: Vec<(&str, Value)>) -> Map<String, Value> {
    entries
        .into_iter()
        .map(|(k, v)| (k.to_owned(), v))
        .collect()
}

fn set_of(entries: Vec<(&str, Value)>) -> Value {
    Value::Object(params(entries))
}

/// a space is named by `local/<slug>`, `<org>/<slug>` or a bare slug: no short id, no deeper path
fn is_space(word: &str) -> bool {
    let slug = match word.split_once('/') {
        Some((owner, slug)) if !owner.is_empty() && !slug.contains('/') => slug,
        Some(_) => return false,
        None => word,
    };
    is_slug(slug, 32) && !word.starts_with(|c: char| c.is_ascii_uppercase())
}

fn is_slug(word: &str, most: usize) -> bool {
    let b = word.as_bytes();
    !b.is_empty()
        && b.len() <= most
        && (b[0].is_ascii_lowercase() || b[0].is_ascii_digit())
        && b.iter()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'-')
}

fn is_key(word: &str) -> bool {
    let b = word.as_bytes();
    !b.is_empty()
        && b.len() <= 10
        && b[0].is_ascii_uppercase()
        && b.iter()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit())
}

fn is_url(url: &str) -> bool {
    let rest = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))
        .or_else(|| url.strip_prefix("scp:"));
    rest.is_some_and(|rest| !rest.is_empty() && !url.chars().any(char::is_whitespace))
}

/// the request an objectives command sends, checked before any connection
pub fn obj_call(
    verb: &str,
    parsed: &Parsed,
    words: &[String],
    client_id: &mut dyn FnMut() -> String,
) -> Result<ObjCall, Fail> {
    let action = words.first().map_or("ls", String::as_str);
    let rest = words.get(1..).unwrap_or(&[]);
    let Some(flags) = action_flags(verb, action) else {
        return Err(usage_of(verb));
    };
    for key in OBJ_FLAGS.iter().chain(SHARED_FLAGS.iter()) {
        if parsed.has(key) && !flags.contains(key) {
            return Err(usage(format!(
                "{CLI_NAME} {verb} {action} does not take --{key}"
            )));
        }
    }
    let mut mutate = |method: &'static str, mut params: Map<String, Value>| {
        params.insert("client_id".into(), Value::from(client_id()));
        ObjCall::read(method, params)
    };
    match verb {
        "obj" => item_command(action, rest, parsed, &mut mutate),
        "initiative" => initiative_command(action, rest, parsed, &mut mutate),
        "space" => space_command(action, rest, parsed, &mut mutate),
        _ => cycle_command(action, rest, parsed, &mut mutate),
    }
}

type Mutate<'m> = dyn FnMut(&'static str, Map<String, Value>) -> ObjCall + 'm;

fn word(words: &[String], at: usize) -> Value {
    Value::from(words[at].as_str())
}

fn item_command(
    action: &str,
    words: &[String],
    parsed: &Parsed,
    mutate: &mut Mutate,
) -> Result<ObjCall, Fail> {
    let verb = "obj";
    match action {
        "new" => {
            needs(words, 1, 1, verb)?;
            let kind = one_of(parsed, "kind", &KINDS)?.unwrap_or_else(|| "issue".into());
            let space = parsed.text("space").filter(|s| !s.is_empty());
            let parent = parsed.text("parent").filter(|s| !s.is_empty());
            if space.is_none() && parent.is_none() {
                return Err(usage(format!(
                    "{CLI_NAME} obj new needs --space or --parent"
                )));
            }
            if kind == "initiative" && parent.is_some() {
                return Err(usage("an initiative has no parent"));
            }
            let fields = item_fields(parsed, Some(&kind))?;
            let marked = aliased(ObjCall::read("obj_create", Map::new()), &fields);
            let mut params = Map::new();
            put(&mut params, "space", space.map(Value::from));
            params.extend(fields);
            params.insert("kind".into(), Value::from(kind));
            params.insert("title".into(), word(words, 0));
            Ok(ObjCall {
                cycle: marked.cycle,
                ..mutate("obj_create", params)
            })
        }
        "ls" => {
            let mut params = Map::new();
            put(
                &mut params,
                "space",
                parsed
                    .text("space")
                    .filter(|s| !s.is_empty())
                    .map(Value::from),
            );
            put(
                &mut params,
                "view",
                parsed
                    .text("view")
                    .filter(|s| !s.is_empty())
                    .map(Value::from),
            );
            if !words.is_empty() {
                params.insert("filter".into(), Value::from(words.join(" ")));
            }
            page(parsed, &mut params)?;
            if parsed.on("all") {
                params.insert("include_archived".into(), Value::Bool(true));
            }
            Ok(ObjCall::read("obj_items", params))
        }
        "show" => {
            needs(words, 1, 1, verb)?;
            let mut params = params(vec![("item", word(words, 0))]);
            include(parsed, &mut params);
            Ok(ObjCall::read("obj_get", params))
        }
        "claim" => {
            needs(words, 1, 1, verb)?;
            if parsed.on("release") && parsed.on("steal") {
                return Err(usage_of(verb));
            }
            let mut params = params(vec![("item", word(words, 0))]);
            for flag in ["release", "steal"] {
                if parsed.on(flag) {
                    params.insert(flag.into(), Value::Bool(true));
                }
            }
            Ok(mutate("obj_claim", params))
        }
        "set" => {
            needs(words, 1, 1, verb)?;
            let set = item_fields(parsed, None)?;
            if set.is_empty() {
                return Err(usage(format!(
                    "{CLI_NAME} obj set needs a field flag, like --state, --prio or --owner"
                )));
            }
            let marked = aliased(ObjCall::read("obj_update", Map::new()), &set);
            let mut params = params(vec![("item", word(words, 0)), ("set", Value::Object(set))]);
            versioned(parsed, &mut params)?;
            Ok(ObjCall {
                cycle: marked.cycle,
                ..mutate("obj_update", params)
            })
        }
        "mv" => {
            needs(words, 2, 2, verb)?;
            let mut params = params(vec![
                ("item", word(words, 0)),
                ("set", set_of(vec![("state", word(words, 1))])),
            ]);
            versioned(parsed, &mut params)?;
            Ok(mutate("obj_update", params))
        }
        "close" => {
            needs(words, 1, 1, verb)?;
            let state = if parsed.on("canceled") {
                "canceled"
            } else {
                "done"
            };
            let close = params(vec![
                ("item", word(words, 0)),
                ("set", set_of(vec![("state", Value::from(state))])),
            ]);
            let Some(comment) = parsed.text("comment") else {
                return Ok(ObjCall {
                    close: Some(state),
                    ..mutate("obj_update", close)
                });
            };
            let comment = set_of(vec![
                ("type", Value::from("comment")),
                ("item", word(words, 0)),
                ("body", Value::from(comment)),
            ]);
            let ops = Value::Array(vec![
                set_of(vec![
                    ("method", Value::from("obj_put")),
                    ("params", comment),
                ]),
                set_of(vec![
                    ("method", Value::from("obj_update")),
                    ("params", Value::Object(close)),
                ]),
            ]);
            Ok(ObjCall {
                close: Some(state),
                ..mutate("obj_batch", params(vec![("ops", ops)]))
            })
        }
        "comment" => {
            needs(words, 2, 2, verb)?;
            let mut params = params(vec![
                ("type", Value::from("comment")),
                ("item", word(words, 0)),
                ("body", word(words, 1)),
            ]);
            put(
                &mut params,
                "reply_to",
                parsed
                    .text("reply-to")
                    .filter(|s| !s.is_empty())
                    .map(Value::from),
            );
            Ok(mutate("obj_put", params))
        }
        "link" => link_command(words, parsed, mutate),
        "unlink" => {
            needs(words, 1, 1, verb)?;
            let id = &words[0];
            let kind = if id.starts_with("lnk_") {
                "link"
            } else if id.starts_with("rel_") {
                "relation"
            } else {
                return Err(usage(format!(
                    "{CLI_NAME} obj unlink takes a link (lnk_) or relation (rel_) id, as obj show --links shows them"
                )));
            };
            Ok(mutate(
                "obj_rm",
                params(vec![("type", Value::from(kind)), ("id", word(words, 0))]),
            ))
        }
        "update" => {
            needs(words, 2, 2, verb)?;
            let Some(health) = one_of(parsed, "health", &HEALTH)?.filter(|h| !h.is_empty()) else {
                return Err(usage(format!(
                    "{CLI_NAME} obj update needs --health on_track|at_risk|off_track"
                )));
            };
            Ok(mutate(
                "obj_put",
                params(vec![
                    ("type", Value::from("update")),
                    ("item", word(words, 0)),
                    ("health", Value::from(health)),
                    ("body", word(words, 1)),
                ]),
            ))
        }
        "watch" => {
            needs(words, 0, 1, verb)?;
            Ok(match words.first() {
                None => ObjCall::read("obj_watch", Map::new()),
                Some(target) if is_space(target) => ObjCall::read(
                    "obj_watch",
                    params(vec![("spaces", Value::from(vec![target.as_str()]))]),
                ),
                Some(target) => ObjCall {
                    item: Some(target.clone()),
                    ..ObjCall::read("obj_watch", Map::new())
                },
            })
        }
        "sub" => {
            needs(words, 1, 1, verb)?;
            let key = if is_space(&words[0]) { "space" } else { "item" };
            let mut params = params(vec![(key, word(words, 0))]);
            if parsed.on("off") {
                params.insert("on".into(), Value::Bool(false));
            }
            Ok(mutate("obj_subscribe", params))
        }
        "pr-sync" => {
            needs(words, 1, 1, verb)?;
            let interval = count(parsed.text("interval"), "interval")?;
            if interval
                .as_ref()
                .and_then(Value::as_u64)
                .is_some_and(|n| n < 60)
            {
                return Err(usage("--interval takes seconds, 60 or more"));
            }
            if interval.is_some() && parsed.on("once") {
                return Err(usage_of(verb));
            }
            let mut params = params(vec![("space", word(words, 0))]);
            if parsed.on("once") {
                params.insert("once".into(), Value::Bool(true));
            } else {
                params.insert("interval".into(), interval.unwrap_or(Value::from(300)));
            }
            Ok(ObjCall::read("obj_pr_sync", params))
        }
        "wake" => {
            needs(words, 1, 2, verb)?;
            let mut params = params(vec![("item", word(words, 0))]);
            if words.len() > 1 {
                params.insert("note".into(), word(words, 1));
            }
            if parsed.on("fresh") {
                params.insert("fresh".into(), Value::Bool(true));
            }
            Ok(mutate("obj_wake", params))
        }
        "import-ledger" => {
            needs(words, 1, 1, verb)?;
            let pair =
                regex::Regex::new(r"^([a-z0-9][a-z0-9-]*)=([A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+)$")
                    .expect("a valid pattern");
            let mut repos = Map::new();
            for given in parsed.list("repo") {
                let Some(found) = pair.captures(given) else {
                    return Err(usage(
                        "--repo takes <name>=<owner>/<repo>, like platform=acme/platform",
                    ));
                };
                repos.insert(found[1].to_owned(), Value::from(&found[2]));
            }
            let mut params = params(vec![("ledger", word(words, 0))]);
            put(&mut params, "roster", text(parsed, "roster"));
            params.insert(
                "space".into(),
                Value::from(parsed.text("space").unwrap_or("local/platform")),
            );
            params.insert(
                "roster_space".into(),
                Value::from(parsed.text("roster-space").unwrap_or("local/scp")),
            );
            params.insert("repos".into(), Value::Object(repos));
            params.insert("apply".into(), Value::Bool(parsed.on("apply")));
            Ok(ObjCall::read("obj_import", params))
        }
        "inbox" => {
            needs(words, 0, 0, verb)?;
            let read = parsed.text("read");
            let all = parsed.on("read-all");
            if read.is_some() || all {
                if read.is_some() && all {
                    return Err(usage_of(verb));
                }
                let mut params = match read {
                    Some(ids) => params(vec![(
                        "ids",
                        Value::from(
                            ids.split(',')
                                .filter(|id| !id.is_empty())
                                .collect::<Vec<_>>(),
                        ),
                    )]),
                    None => params(vec![("all", Value::Bool(true))]),
                };
                params.insert("read".into(), Value::Bool(true));
                return Ok(mutate("obj_inbox_mark", params));
            }
            let mut params = Map::new();
            if parsed.on("unread") {
                params.insert("unread".into(), Value::Bool(true));
            }
            page(parsed, &mut params)?;
            Ok(ObjCall::read("obj_inbox", params))
        }
        _ => Err(usage_of(verb)),
    }
}

fn link_command(words: &[String], parsed: &Parsed, mutate: &mut Mutate) -> Result<ObjCall, Fail> {
    let relations: Vec<&str> = ["blocks", "blocked-by", "related", "duplicate"]
        .into_iter()
        .filter(|kind| parsed.has(kind))
        .collect();
    if relations.len() > 1 {
        return Err(usage_of("obj"));
    }
    if let Some(relation) = relations.first() {
        needs(words, 1, 1, "obj")?;
        if parsed.has("kind") || parsed.has("title") {
            return Err(usage_of("obj"));
        }
        let to = parsed.get(relation).map_or(Value::Null, |v| v.to_json());
        return Ok(mutate(
            "obj_put",
            params(vec![
                ("type", Value::from("relation")),
                ("item", word(words, 0)),
                ("relation", Value::from(relation.replacen('-', "_", 1))),
                ("to", to),
            ]),
        ));
    }
    needs(words, 2, 2, "obj")?;
    let url = &words[1];
    if !is_url(url) {
        return Err(usage("a link is an http(s) or scp: url"));
    }
    let kind = one_of(parsed, "kind", &LINK_KINDS)?
        .filter(|k| !k.is_empty())
        .unwrap_or_else(|| link_kind(url).to_owned());
    let mut params = params(vec![
        ("type", Value::from("link")),
        ("item", word(words, 0)),
        ("url", word(words, 1)),
        ("kind", Value::from(kind)),
    ]);
    put(&mut params, "title", text(parsed, "title"));
    Ok(mutate("obj_put", params))
}

fn initiative_command(
    action: &str,
    words: &[String],
    parsed: &Parsed,
    mutate: &mut Mutate,
) -> Result<ObjCall, Fail> {
    let verb = "initiative";
    match action {
        "ls" => {
            let mut params = Map::new();
            put(
                &mut params,
                "space",
                parsed
                    .text("space")
                    .filter(|s| !s.is_empty())
                    .map(Value::from),
            );
            let filter: Vec<&str> = std::iter::once("kind:initiative")
                .chain(words.iter().map(String::as_str))
                .collect();
            params.insert("filter".into(), Value::from(filter.join(" ")));
            page(parsed, &mut params)?;
            if parsed.on("all") {
                params.insert("include_archived".into(), Value::Bool(true));
            }
            Ok(ObjCall::read("obj_items", params))
        }
        "new" => {
            needs(words, 1, 1, verb)?;
            let Some(space) = parsed.text("space").filter(|s| !s.is_empty()) else {
                return Err(usage(format!("{CLI_NAME} initiative new needs --space")));
            };
            let mut params = params(vec![("space", Value::from(space))]);
            params.extend(item_fields(parsed, Some("initiative"))?);
            params.insert("kind".into(), Value::from("initiative"));
            params.insert("title".into(), word(words, 0));
            Ok(mutate("obj_create", params))
        }
        "show" => {
            needs(words, 1, 1, verb)?;
            let mut params = params(vec![("item", word(words, 0))]);
            include(parsed, &mut params);
            Ok(ObjCall::read("obj_get", params))
        }
        "set" => {
            needs(words, 1, 1, verb)?;
            let set = item_fields(parsed, Some("initiative"))?;
            if set.is_empty() {
                return Err(usage(format!(
                    "{CLI_NAME} initiative set needs a field flag"
                )));
            }
            let mut params = params(vec![("item", word(words, 0)), ("set", Value::Object(set))]);
            versioned(parsed, &mut params)?;
            Ok(mutate("obj_update", params))
        }
        "link" => {
            needs(words, 2, 2, verb)?;
            let call = mutate(
                "obj_update",
                params(vec![("item", word(words, 1)), ("set", set_of(vec![]))]),
            );
            Ok(ObjCall {
                merge: Some(Merge {
                    id: words[0].clone(),
                    remove: parsed.on("rm"),
                }),
                ..call
            })
        }
        _ => Err(usage_of(verb)),
    }
}

fn space_command(
    action: &str,
    words: &[String],
    parsed: &Parsed,
    mutate: &mut Mutate,
) -> Result<ObjCall, Fail> {
    let verb = "space";
    match action {
        "ls" => {
            needs(words, 0, 0, verb)?;
            let mut params = Map::new();
            if parsed.on("all") {
                params.insert("include_archived".into(), Value::Bool(true));
            }
            Ok(ObjCall::read("obj_spaces", params))
        }
        "show" => {
            needs(words, 1, 1, verb)?;
            Ok(ObjCall::read(
                "obj_spaces",
                params(vec![("space", word(words, 0))]),
            ))
        }
        "new" => {
            needs(words, 2, 2, verb)?;
            if !is_slug(&words[0], 32) {
                return Err(usage(
                    "a space slug is lowercase letters, digits and -, at most 32",
                ));
            }
            if !is_key(&words[1]) {
                return Err(usage(
                    "a space key is an uppercase letter, then up to 9 uppercase letters or digits",
                ));
            }
            let mut params = params(vec![("slug", word(words, 0)), ("key", word(words, 1))]);
            put(&mut params, "name", text(parsed, "name"));
            put(&mut params, "description", text(parsed, "body"));
            put(&mut params, "timezone", text(parsed, "timezone"));
            put(
                &mut params,
                "access",
                one_of(parsed, "access", &ACCESS)?.map(Value::from),
            );
            if parsed.on("org") {
                params.insert("org".into(), Value::Bool(true));
            }
            Ok(mutate("obj_space_create", params))
        }
        "set" => {
            needs(words, 1, 1, verb)?;
            let mut set = Map::new();
            put(&mut set, "name", text(parsed, "name"));
            put(&mut set, "description", text(parsed, "body"));
            put(&mut set, "timezone", text(parsed, "timezone"));
            put(
                &mut set,
                "access",
                one_of(parsed, "access", &ACCESS)?.map(Value::from),
            );
            if parsed.on("archived") {
                set.insert("archived".into(), Value::Bool(true));
            }
            if let Some(source) = parsed.text("pr-source") {
                let source = match source {
                    "gh" => Value::from("gh"),
                    "none" => Value::Null,
                    _ => return Err(usage("--pr-source takes gh or none")),
                };
                set.insert(
                    "settings".into(),
                    serde_json::json!({ "pr_source": source }),
                );
            }
            if set.is_empty() {
                return Err(usage(format!(
                    "{CLI_NAME} space set needs --name, --body, --access, --timezone, --archived or --pr-source"
                )));
            }
            Ok(mutate(
                "obj_space_update",
                params(vec![("space", word(words, 0)), ("set", Value::Object(set))]),
            ))
        }
        "member" => {
            needs(words, 2, 2, verb)?;
            let role = one_of(parsed, "role", &ROLES)?.filter(|r| !r.is_empty());
            let remove = parsed.on("rm");
            if remove && (role.is_some() || parsed.on("tree")) {
                return Err(usage_of(verb));
            }
            let mut params = params(vec![
                ("space", word(words, 0)),
                ("principal", word(words, 1)),
            ]);
            if remove {
                params.insert("remove".into(), Value::Bool(true));
            } else {
                params.insert(
                    "role".into(),
                    Value::from(role.unwrap_or_else(|| "member".into())),
                );
            }
            if parsed.on("tree") {
                params.insert("tree".into(), Value::Bool(true));
            }
            Ok(mutate("obj_space_member", params))
        }
        _ => Err(usage_of(verb)),
    }
}

fn cycle_command(
    action: &str,
    words: &[String],
    parsed: &Parsed,
    mutate: &mut Mutate,
) -> Result<ObjCall, Fail> {
    let verb = "cycle";
    match action {
        "ls" => {
            needs(words, 1, 1, verb)?;
            Ok(ObjCall::read(
                "obj_records",
                params(vec![
                    ("type", Value::from("cycle")),
                    ("space", word(words, 0)),
                ]),
            ))
        }
        "new" => {
            needs(words, 3, 3, verb)?;
            if !is_date(&words[1]) || !is_date(&words[2]) {
                return Err(usage("a cycle takes its first and last day as YYYY-MM-DD"));
            }
            let mut params = params(vec![
                ("type", Value::from("cycle")),
                ("space", word(words, 0)),
                ("starts_on", word(words, 1)),
                ("ends_on", word(words, 2)),
            ]);
            put(&mut params, "name", text(parsed, "name"));
            Ok(mutate("obj_put", params))
        }
        "add" => {
            needs(words, 2, 2, verb)?;
            let cycle = if words[1] == "none" {
                Value::Null
            } else {
                word(words, 1)
            };
            let call = mutate(
                "obj_update",
                params(vec![
                    ("item", word(words, 0)),
                    ("set", set_of(vec![("cycle", cycle)])),
                ]),
            );
            let fields = params(vec![("cycle", word(words, 1))]);
            Ok(aliased(call, &fields))
        }
        _ => Err(usage_of(verb)),
    }
}

/// marks a cycle alias in `fields` for the caller to resolve
fn aliased(call: ObjCall, fields: &Map<String, Value>) -> ObjCall {
    let cycle = match fields.get("cycle").and_then(Value::as_str) {
        Some("current") => Some("current"),
        Some("next") => Some("next"),
        _ => None,
    };
    ObjCall { cycle, ..call }
}

/// whether a command's text comes from stdin: obj comment and obj update without one, or with -
pub fn obj_reads_stdin(verb: &str, words: &[String]) -> bool {
    verb == "obj"
        && matches!(
            words.first().map(String::as_str),
            Some("comment" | "update")
        )
        && words.get(2).is_none_or(|w| w == "-")
}

/// how many pages of a space's cycles a cycle alias reads at most
const CYCLE_PAGES: usize = 20;

/// the obj_update params a call changes: its own, or a close batch's update
fn update_of(call: &mut ObjCall) -> &mut Map<String, Value> {
    let batched = call.method == "obj_batch"
        && call
            .params
            .get("ops")
            .and_then(Value::as_array)
            .and_then(|ops| ops.last())
            .and_then(|op| op.get("params"))
            .is_some_and(Value::is_object);
    if !batched {
        return &mut call.params;
    }
    call.params
        .get_mut("ops")
        .and_then(Value::as_array_mut)
        .and_then(|ops| ops.last_mut())
        .and_then(|op| op.get_mut("params"))
        .and_then(Value::as_object_mut)
        .expect("checked above")
}

fn field<'v>(value: &'v Value, key: &str) -> Option<&'v Value> {
    value.as_object()?.get(key)
}

/// fills in what an objectives call needs read first: an initiative link's list, a close's field, a cycle alias
pub async fn resolve_obj_call<F, R>(call: &mut ObjCall, mut ask: F) -> Result<(), Fail>
where
    F: FnMut(&'static str, Map<String, Value>) -> R,
    R: std::future::Future<Output = Result<Value, Fail>>,
{
    let item_of = |call: &mut ObjCall| update_of(call).get("item").cloned().unwrap_or(Value::Null);
    if let Some(merge) = call.merge.clone() {
        let item = item_of(call);
        let project = ask("obj_get", params(vec![("item", item)])).await?;
        let initiative = ask(
            "obj_get",
            params(vec![("item", Value::from(merge.id.as_str()))]),
        )
        .await?;
        let id = field(&initiative, "id")
            .filter(|v| !v.is_null())
            .cloned()
            .unwrap_or_else(|| Value::from(merge.id.as_str()));
        let mut list: Vec<Value> = field(&project, "initiatives")
            .and_then(Value::as_array)
            .map(|list| list.iter().filter(|other| **other != id).cloned().collect())
            .unwrap_or_default();
        if !merge.remove {
            list.push(id);
        }
        let update = update_of(call);
        update.insert(
            "set".into(),
            set_of(vec![("initiatives", Value::Array(list))]),
        );
        if let Some(version) = field(&project, "version").filter(|v| !v.is_null()) {
            update.insert("if_version".into(), version.clone());
        }
    }
    if let Some(close) = call.close {
        let item = item_of(call);
        let read = ask("obj_get", params(vec![("item", item)])).await?;
        let kind = field(&read, "kind").and_then(Value::as_str);
        if kind.is_some_and(|kind| kind != "issue") {
            let status = if close == "canceled" {
                "canceled"
            } else {
                "completed"
            };
            update_of(call).insert("set".into(), set_of(vec![("status", Value::from(status))]));
        }
    }
    if let Some(alias) = call.cycle {
        let create = call.method == "obj_create";
        let space = match call.params.get("space").filter(|_| create) {
            Some(Value::String(space)) => Value::from(space.as_str()),
            _ => {
                let item = if create {
                    call.params.get("parent").cloned().unwrap_or(Value::Null)
                } else {
                    item_of(call)
                };
                let read = ask("obj_get", params(vec![("item", item)])).await?;
                field(&read, "space").cloned().unwrap_or(Value::Null)
            }
        };
        let status = |cycle: &Value| {
            field(cycle, "status")
                .and_then(Value::as_str)
                .map(str::to_owned)
        };
        let mut records: Vec<Value> = Vec::new();
        let mut cursor: Option<String> = None;
        for _ in 0..CYCLE_PAGES {
            let mut asked = params(vec![
                ("type", Value::from("cycle")),
                ("space", space.clone()),
            ]);
            if let Some(cursor) = &cursor {
                asked.insert("cursor".into(), Value::from(cursor.as_str()));
            }
            let read = ask("obj_records", asked).await?;
            records.extend(
                field(&read, "records")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default(),
            );
            cursor = field(&read, "cursor")
                .and_then(Value::as_str)
                .filter(|c| !c.is_empty())
                .map(str::to_owned);
            let found = alias == "current"
                && records
                    .iter()
                    .any(|cycle| status(cycle).as_deref() == Some("current"));
            if cursor.is_none() || found {
                break;
            }
        }
        let wanted = if alias == "current" {
            records
                .iter()
                .find(|cycle| status(cycle).as_deref() == Some("current"))
                .cloned()
        } else {
            let mut upcoming: Vec<&Value> = records
                .iter()
                .filter(|cycle| status(cycle).as_deref() == Some("upcoming"))
                .collect();
            let starts = |cycle: &Value| {
                field(cycle, "starts_on")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned()
            };
            upcoming.sort_by_key(|cycle| starts(cycle));
            upcoming.first().map(|cycle| (*cycle).clone())
        };
        let Some(wanted) = wanted else {
            let space = match &space {
                Value::String(space) => space.clone(),
                Value::Null => "undefined".into(),
                other => other.to_string(),
            };
            return Err(usage(format!("{space} has no {alias} cycle")));
        };
        let id = field(&wanted, "id").cloned().unwrap_or(Value::Null);
        let fields = if create {
            &mut call.params
        } else {
            match update_of(call)
                .get_mut("set")
                .and_then(Value::as_object_mut)
            {
                Some(set) => set,
                None => return Ok(()),
            }
        };
        fields.insert("cycle".into(), id);
    }
    Ok(())
}
