//! The `relay_objectives` tool's request, and objectives results as text, shared with the native CLI.

use crate::tools::{ToolInputError, bool_arg, get, js, js_trim, one_of, str_arg, truthy, whole};
use serde_json::{Map, Value};

type Input<T> = Result<T, ToolInputError>;

fn refuse<T>(message: impl Into<String>) -> Input<T> {
    Err(ToolInputError(message.into()))
}

const ACTIONS: [&str; 8] = [
    "list", "show", "create", "update", "claim", "comment", "link", "wake",
];
const INCLUDE: [&str; 6] = [
    "children",
    "comments",
    "relations",
    "links",
    "updates",
    "events",
];
const LINK_KINDS: [&str; 7] = [
    "pr",
    "commit",
    "release",
    "artifact",
    "doc",
    "attachment",
    "other",
];
const RELATIONS: [&str; 4] = ["blocks", "blocked_by", "related", "duplicate"];
const CREATE_OWN: [&str; 5] = ["kind", "title", "body", "space", "parent"];

fn allowed(action: &str) -> &'static [&'static str] {
    match action {
        "list" => &["query", "view", "space", "limit", "cursor"],
        "show" => &["item", "include"],
        "create" => &["kind", "title", "body", "space", "parent", "fields"],
        "update" => &["item", "set", "if_version"],
        "claim" => &["item", "release"],
        "comment" => &["item", "text"],
        "wake" => &["item", "note", "fresh"],
        _ => &["item", "url", "link_kind", "title", "relation", "to"],
    }
}

fn object<'a>(args: &'a Map<String, Value>, key: &str) -> Input<Option<&'a Map<String, Value>>> {
    match args.get(key) {
        None => Ok(None),
        Some(Value::Object(map)) => Ok(Some(map)),
        Some(_) => refuse(format!("{key} must be an object of item fields")),
    }
}

fn required(args: &Map<String, Value>, key: &str) -> Input<Value> {
    Ok(Value::String(str_arg(args, key, true)?.unwrap_or_default()))
}

fn put(map: &mut Map<String, Value>, key: &str, value: Option<Value>) {
    if let Some(value) = value {
        map.insert(key.to_owned(), value);
    }
}

fn is_url(url: &str) -> bool {
    let rest = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))
        .or_else(|| url.strip_prefix("scp:"));
    rest.is_some_and(|rest| {
        !rest.is_empty() && !url.chars().any(|c| c.is_whitespace() || c == '\u{feff}')
    })
}

/// a link's kind from its url, when the caller names none
pub fn link_kind(url: &str) -> &'static str {
    let Some(path) = url.strip_prefix("https://github.com/") else {
        return "other";
    };
    let parts: Vec<&str> = path.split('/').collect();
    if parts.len() < 4 || parts[0].is_empty() || parts[1].is_empty() {
        return "other";
    }
    let hex = |s: &str| {
        s.bytes()
            .take_while(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
            .count()
            >= 7
    };
    let leading_digit = |s: &str| s.bytes().next().is_some_and(|b| b.is_ascii_digit());
    match (parts[2], parts[3]) {
        ("pull", n) if leading_digit(n) => "pr",
        ("commit", sha) if hex(sha) => "commit",
        ("releases", "tag") if parts.len() >= 5 => "release",
        _ => "other",
    }
}

/// the obj_* request a relay_objectives call sends: its method and params
pub fn obj_tool_call(
    args: &Map<String, Value>,
    client_id: &mut dyn FnMut() -> String,
) -> Input<(&'static str, Map<String, Value>)> {
    let action = if args.contains_key("action") {
        one_of(args, "action", &ACTIONS)?
    } else {
        "list".to_owned()
    };
    let keys = allowed(&action);
    if let Some(key) = args
        .keys()
        .filter(|key| *key != "action" && !keys.contains(&key.as_str()))
        .min_by(|a, b| a.encode_utf16().cmp(b.encode_utf16()))
    {
        return refuse(format!("{key} does not go with action {action}"));
    }
    let mut mutate = |method: &'static str, mut params: Map<String, Value>| {
        params.insert("client_id".into(), Value::String(client_id()));
        (method, params)
    };
    let mut params = Map::new();
    match action.as_str() {
        "list" => {
            let query = str_arg(args, "query", false)?;
            let view = str_arg(args, "view", false)?;
            let space = str_arg(args, "space", false)?;
            let limit = whole(args, "limit")?;
            let cursor = str_arg(args, "cursor", false)?;
            put(&mut params, "space", space.map(Value::String));
            put(&mut params, "view", view.map(Value::String));
            put(
                &mut params,
                "filter",
                query.filter(|q| !js_trim(q).is_empty()).map(Value::String),
            );
            put(&mut params, "limit", limit.map(Value::from));
            put(&mut params, "cursor", cursor.map(Value::String));
            Ok(("obj_items", params))
        }
        "show" => {
            let include = args.get("include");
            if let Some(include) = include {
                let fits = include.as_array().is_some_and(|parts| {
                    parts
                        .iter()
                        .all(|p| p.as_str().is_some_and(|p| INCLUDE.contains(&p)))
                });
                if !fits {
                    return refuse(format!("include must be a list of {}", INCLUDE.join(", ")));
                }
            }
            params.insert("item".into(), required(args, "item")?);
            if let Some(include) = include.filter(|i| i.as_array().is_some_and(|a| !a.is_empty())) {
                params.insert("include".into(), include.clone());
            }
            Ok(("obj_get", params))
        }
        "create" => {
            let kind = if args.contains_key("kind") {
                one_of(args, "kind", &["issue", "project", "initiative"])?
            } else {
                "issue".to_owned()
            };
            let space = str_arg(args, "space", false)?;
            let parent = str_arg(args, "parent", false)?;
            if space.is_none() == parent.is_none() {
                return refuse("create takes space or parent, one of them");
            }
            if kind == "initiative" && parent.is_some() {
                return refuse("an initiative has no parent");
            }
            let fields = object(args, "fields")?;
            if let Some(clash) =
                fields.and_then(|f| f.keys().find(|k| CREATE_OWN.contains(&k.as_str())))
            {
                return refuse(format!(
                    "{clash} is an argument of its own, not one of fields"
                ));
            }
            let body = str_arg(args, "body", false)?;
            if let Some(fields) = fields {
                params.extend(fields.clone());
            }
            match space {
                Some(space) => params.insert("space".into(), Value::String(space)),
                None => params.insert("parent".into(), Value::from(parent)),
            };
            params.insert("kind".into(), Value::String(kind));
            params.insert("title".into(), required(args, "title")?);
            put(&mut params, "body", body.map(Value::String));
            Ok(mutate("obj_create", params))
        }
        "update" => {
            let set = object(args, "set")?.filter(|s| !s.is_empty());
            let Some(set) = set else {
                return refuse("set must name at least one field, like state, priority or agent");
            };
            let version = whole(args, "if_version")?;
            params.insert("item".into(), required(args, "item")?);
            params.insert("set".into(), Value::Object(set.clone()));
            put(&mut params, "if_version", version.map(Value::from));
            Ok(mutate("obj_update", params))
        }
        "claim" => {
            params.insert("item".into(), required(args, "item")?);
            if bool_arg(args, "release")? == Some(true) {
                params.insert("release".into(), Value::Bool(true));
            }
            Ok(mutate("obj_claim", params))
        }
        "wake" => {
            params.insert("item".into(), required(args, "item")?);
            if let Some(note) = str_arg(args, "note", false)? {
                params.insert("note".into(), Value::String(note));
            }
            if bool_arg(args, "fresh")? == Some(true) {
                params.insert("fresh".into(), Value::Bool(true));
            }
            Ok(mutate("obj_wake", params))
        }
        "comment" => {
            params.insert("type".into(), Value::from("comment"));
            params.insert("item".into(), required(args, "item")?);
            params.insert("body".into(), required(args, "text")?);
            Ok(mutate("obj_put", params))
        }
        _ => {
            let url = str_arg(args, "url", false)?;
            let relation = if args.contains_key("relation") {
                Some(one_of(args, "relation", &RELATIONS)?)
            } else {
                None
            };
            if url.is_none() == relation.is_none() {
                return refuse("link takes url, or relation and to");
            }
            if let Some(relation) = relation {
                if args.contains_key("link_kind") || args.contains_key("title") {
                    return refuse("link_kind and title go with url");
                }
                params.insert("type".into(), Value::from("relation"));
                params.insert("item".into(), required(args, "item")?);
                params.insert("relation".into(), Value::String(relation));
                params.insert("to".into(), required(args, "to")?);
                return Ok(mutate("obj_put", params));
            }
            let url = url.unwrap_or_default();
            if args.contains_key("to") {
                return refuse("to goes with relation");
            }
            if !is_url(&url) {
                return refuse("url must be an http(s) or scp: url");
            }
            let kind = if args.contains_key("link_kind") {
                one_of(args, "link_kind", &LINK_KINDS)?
            } else {
                link_kind(&url).to_owned()
            };
            let title = str_arg(args, "title", false)?;
            params.insert("type".into(), Value::from("link"));
            params.insert("item".into(), required(args, "item")?);
            params.insert("url".into(), Value::String(url));
            params.insert("kind".into(), Value::String(kind));
            put(&mut params, "title", title.map(Value::String));
            Ok(mutate("obj_put", params))
        }
    }
}

/// a value as a template string writes it, or `fallback` when it is missing or null
fn or(value: Option<&Value>, fallback: &str) -> String {
    match value {
        None | Some(Value::Null) => fallback.to_owned(),
        value => js(value),
    }
}

fn list<'a>(value: &'a Value, key: &str) -> &'a [Value] {
    get(value, key)
        .and_then(Value::as_array)
        .map_or(&[], Vec::as_slice)
}

fn who(id: Option<&Value>, principals: Option<&Value>) -> String {
    if !truthy(id) {
        return "-".into();
    }
    let id = js(id);
    let principal = principals.and_then(|p| get(p, &id));
    let named = |key: &str| principal.and_then(|p| get(p, key)).filter(|v| !v.is_null());
    named("address")
        .or_else(|| named("name"))
        .map_or(id, |v| js(Some(v)))
}

const PRIORITY_NAMES: [&str; 5] = ["-", "urgent", "high", "medium", "low"];

fn item_line(row: &Value, principals: Option<&Value>) -> String {
    let progress = if get(row, "kind").and_then(Value::as_str) == Some("issue") {
        get(row, "state")
    } else {
        get(row, "status")
    };
    let priority = match get(row, "priority") {
        None | Some(Value::Null) => "-",
        Some(n) => n
            .as_u64()
            .and_then(|n| PRIORITY_NAMES.get(n as usize))
            .copied()
            .unwrap_or("-"),
    };
    [
        or(get(row, "short_id"), "?"),
        or(progress, "-"),
        priority.to_owned(),
        or(get(row, "title"), ""),
        format!("@{}", who(get(row, "agent"), principals)),
    ]
    .join("  ")
}

/// one live objectives event as a terminal line
pub fn obj_event_line(params: &Value) -> String {
    let event = get(params, "event");
    let field = |key: &str| or(event.and_then(|e| get(e, key)), "");
    let item = get(params, "item")
        .and_then(|i| get(i, "short_id"))
        .filter(|v| !v.is_null())
        .or_else(|| get(params, "space"));
    [field("at"), or(item, ""), field("type"), field("summary")]
        .into_iter()
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join("  ")
}

/// an included list of obj_get: the list itself, or the first page `{<name>|items|records, cursor}`
fn included<'a>(value: &'a Value, key: &str) -> Option<&'a [Value]> {
    match get(value, key)? {
        Value::Array(rows) => Some(rows),
        page @ Value::Object(_) => [key, "items", "records"]
            .iter()
            .find_map(|k| get(page, k).and_then(Value::as_array))
            .map(Vec::as_slice),
        _ => None,
    }
}

fn first_line(text: Option<&Value>) -> String {
    match text {
        Some(Value::String(text)) => text.split('\n').next().unwrap_or_default().to_owned(),
        _ => String::new(),
    }
}

fn truthy_parts(row: &Value, keys: &[&str]) -> String {
    keys.iter()
        .filter_map(|key| get(row, key).filter(|v| truthy(Some(v))))
        .map(|v| js(Some(v)))
        .collect::<Vec<_>>()
        .join("  ")
}

/// the lists obj_get included, each under its name
fn included_lines(value: &Value, principals: Option<&Value>) -> Vec<String> {
    let mut lines = Vec::new();
    let mut section = |key: &str, line: &dyn Fn(&Value) -> String| {
        let Some(rows) = included(value, key) else {
            return;
        };
        lines.push(String::new());
        lines.push(format!("{key}:"));
        if rows.is_empty() {
            lines.push("  none".into());
        }
        lines.extend(rows.iter().map(|row| format!("  {}", line(row))));
        let page = get(value, key).filter(|page| page.is_object());
        if truthy(page.and_then(|page| get(page, "cursor"))) {
            lines.push("  more not shown".into());
        }
    };
    section("children", &|row| item_line(row, principals));
    section("comments", &|row| {
        format!(
            "{}  {}  {}  {}",
            or(get(row, "id"), ""),
            who(get(row, "author"), principals),
            or(get(row, "created_at"), ""),
            first_line(get(row, "body"))
        )
    });
    section("links", &|row| {
        truthy_parts(row, &["id", "kind", "url", "title"])
    });
    section("relations", &|row| {
        let other = if get(row, "to") == get(value, "id") {
            get(row, "from_short_id")
                .filter(|v| !v.is_null())
                .or_else(|| get(row, "from"))
        } else {
            get(row, "to_short_id")
                .filter(|v| !v.is_null())
                .or_else(|| get(row, "to"))
        };
        format!(
            "{}  {}  {}",
            or(get(row, "id"), ""),
            or(get(row, "relation"), ""),
            or(other, "")
        )
    });
    section("updates", &|row| {
        format!(
            "{}  {}  {}  {}",
            or(get(row, "id"), ""),
            or(get(row, "health"), ""),
            or(get(row, "created_at"), ""),
            first_line(get(row, "body"))
        )
    });
    section("events", &|row| {
        truthy_parts(row, &["at", "type", "summary"])
    });
    lines
}

/// an objectives call's answer as text lines
pub fn obj_lines(method: &str, result: &Value) -> Vec<String> {
    let principals = get(result, "principals");
    match method {
        "obj_items" => {
            let items = list(result, "items");
            let mut lines: Vec<String> = if items.is_empty() {
                vec!["no items".into()]
            } else {
                items.iter().map(|row| item_line(row, principals)).collect()
            };
            if truthy(get(result, "cursor")) {
                lines.push(format!("more: --cursor {}", js(get(result, "cursor"))));
            }
            lines
        }
        "obj_create" | "obj_update" | "obj_claim" | "obj_get" => {
            let mut lines = vec![item_line(result, principals)];
            if method == "obj_get" {
                if truthy(get(result, "address")) {
                    lines.push(js(get(result, "address")));
                }
                lines.push(format!("owner {}", who(get(result, "owner"), principals)));
                if truthy(get(result, "body")) {
                    lines.push(String::new());
                    lines.push(js(get(result, "body")));
                }
                lines.extend(included_lines(result, principals));
            }
            lines
        }
        "obj_spaces" => {
            let spaces = list(result, "spaces");
            if spaces.is_empty() {
                return vec!["no spaces".into()];
            }
            spaces
                .iter()
                .map(|space| {
                    let open = get(space, "counts").and_then(|c| get(c, "open"));
                    format!(
                        "{}  {}  {}  {} open",
                        or(get(space, "key"), "?"),
                        or(get(space, "address"), "?"),
                        or(get(space, "name"), ""),
                        or(open, "0")
                    )
                })
                .collect()
        }
        "obj_space_create" | "obj_space_update" | "obj_space_member" => vec![format!(
            "{}  {}",
            or(get(result, "key"), "?"),
            or(get(result, "address"), "?")
        )],
        "obj_release" => vec![format!(
            "{} item(s) handed back",
            or(get(result, "moved"), "0")
        )],
        "obj_inbox" => {
            let mut lines = vec![format!("{} unread", or(get(result, "unread"), "0"))];
            lines.extend(list(result, "notifications").iter().map(|row| {
                format!(
                    "{} {}  {}  {}  ({})",
                    if truthy(get(row, "read_at")) {
                        " "
                    } else {
                        "*"
                    },
                    or(get(row, "item").and_then(|i| get(i, "short_id")), "?"),
                    or(get(row, "reason"), ""),
                    or(get(row, "summary"), ""),
                    js(get(row, "id"))
                )
            }));
            lines
        }
        "obj_inbox_mark" => vec![format!("{} marked", or(get(result, "updated"), "0"))],
        "obj_watch" => {
            let names = crate::tools::join(list(result, "watching"), ", ");
            vec![format!(
                "watching {}",
                if names.is_empty() { "nothing" } else { &names }
            )]
        }
        "obj_subscribe" => vec![
            if truthy(get(result, "subscribed")) {
                "subscribed"
            } else {
                "unsubscribed"
            }
            .into(),
        ],
        "obj_rm" => vec!["removed".into()],
        "obj_records" => {
            let records = list(result, "records");
            if records.is_empty() {
                return vec!["none".into()];
            }
            records
                .iter()
                .map(|row| {
                    let id = get(row, "id")
                        .filter(|v| truthy(Some(v)))
                        .map(|v| js(Some(v)));
                    id.into_iter()
                        .chain(
                            ["name", "starts_on", "ends_on", "status"]
                                .iter()
                                .map(|key| or(get(row, key), "")),
                        )
                        .filter(|part| !part.is_empty())
                        .collect::<Vec<_>>()
                        .join("  ")
                })
                .collect()
        }
        "obj_put" => vec![
            format!("saved {}", or(get(result, "id"), ""))
                .trim()
                .to_owned(),
        ],
        "obj_wake" => {
            let target = get(result, "target").filter(|t| truthy(Some(t)));
            vec![format!(
                "{}{}",
                or(get(result, "outcome"), "?"),
                target.map_or(String::new(), |t| format!(" {}", who(Some(t), principals)))
            )]
        }
        "obj_batch" => vec![format!(
            "{} change(s) applied",
            list(result, "results").len()
        )],
        _ => vec![serde_json::to_string(result).unwrap_or_default()],
    }
}

const CONTEXT_FIELD_BYTES: usize = 4096;
const CONTEXT_ACTIVITY: usize = 10;
const CONTEXT_PRS: usize = 16;

/// `text` cut to at most `bytes` UTF-8 bytes at a character boundary, marked when cut
fn cut_text(text: &str, bytes: usize) -> String {
    if text.len() <= bytes {
        return text.to_owned();
    }
    let mut end = bytes;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{} [cut]", &text[..end])
}

/// a value's text when it is truthy, as a template string writes it
fn shown(value: Option<&Value>) -> Option<String> {
    truthy(value).then(|| js(value))
}

/// an item's decision context (obj_context) as plain text, for a side chat's seed or a woken lane's prompt
pub fn obj_context_text(context: &Value) -> String {
    let empty = Value::Object(Map::new());
    let item = get(context, "item")
        .filter(|v| !v.is_null())
        .unwrap_or(&empty);
    let principals = get(context, "principals");
    let progress = if get(item, "kind").and_then(Value::as_str) == Some("issue") {
        get(item, "state")
    } else {
        get(item, "status")
    };
    let address = shown(get(item, "address")).map_or(String::new(), |a| format!(" {a}"));
    let mut lines = vec![
        format!(
            "{} {} ({}, {}){address}",
            or(get(item, "short_id"), "?"),
            or(get(item, "title"), ""),
            or(get(item, "kind"), "item"),
            or(progress, "-"),
        ),
        format!(
            "owner {}, agent {}",
            who(get(item, "owner"), principals),
            who(get(item, "agent"), principals)
        ),
    ];
    if let Some(reason) = shown(get(context, "reason")) {
        lines.push(format!("needs a decision: {reason}"));
    }
    if let Some(question) = get(context, "question")
        && let Some(text) = shown(get(question, "text"))
    {
        lines.push(format!(
            "open {} from {}: {}",
            or(get(question, "kind"), "question"),
            who(get(question, "by"), principals),
            cut_text(&text, CONTEXT_FIELD_BYTES)
        ));
    }
    if let Some(update) = get(context, "last_update")
        && let Some(text) = shown(get(update, "text"))
    {
        let at = shown(get(update, "at")).map_or(String::new(), |at| format!(" at {at}"));
        lines.push(format!(
            "latest {} from {}{at}:",
            or(get(update, "kind"), "update"),
            who(get(update, "by"), principals)
        ));
        lines.push(cut_text(&text, CONTEXT_FIELD_BYTES));
    }
    for pr in list(context, "prs").iter().take(CONTEXT_PRS) {
        let meta = get(pr, "meta").filter(|m| truthy(Some(m)));
        let detail = meta.map_or(String::new(), |meta| {
            let parts: Vec<String> = [
                shown(get(meta, "state")),
                shown(get(meta, "checks")).map(|c| format!("checks {c}")),
                shown(get(meta, "review")).map(|r| format!("review {r}")),
            ]
            .into_iter()
            .flatten()
            .collect();
            format!(" {}", parts.join(", "))
        });
        lines.push(format!("pr {}{detail}", or(get(pr, "url"), "?")));
    }
    let activity = list(context, "activity");
    if !activity.is_empty() {
        lines.push("recent activity:".into());
        for event in activity.iter().take(CONTEXT_ACTIVITY) {
            let parts: Vec<String> = [
                shown(get(event, "at")),
                shown(get(event, "type")),
                Some(who(get(event, "actor"), principals)),
                shown(get(event, "summary")),
            ]
            .into_iter()
            .flatten()
            .collect();
            lines.push(format!("  {}", parts.join("  ")));
        }
    }
    if let Some(body) = get(item, "body").and_then(Value::as_str).map(js_trim)
        && !body.is_empty()
    {
        lines.push("body:".into());
        lines.push(cut_text(body, CONTEXT_FIELD_BYTES));
    }
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tool_calls_match_the_typescript_server() {
        let rows: Vec<Value> =
            serde_json::from_str(include_str!("../obj-tool.json")).expect("obj-tool.json");
        assert!(rows.len() > 30);
        for row in rows {
            let args = row["args"].as_object().unwrap();
            let mut n = 0;
            let mut next = || {
                n += 1;
                format!("c{n}")
            };
            match (obj_tool_call(args, &mut next), row.get("error")) {
                (Ok((method, params)), None) => {
                    assert_eq!(method, row["call"]["method"], "{row}");
                    assert_eq!(Value::Object(params), row["call"]["params"], "{row}");
                }
                (Err(ToolInputError(message)), Some(expected)) => {
                    assert_eq!(message, expected.as_str().unwrap(), "{row}")
                }
                (got, _) => panic!("{row}: got {got:?}"),
            }
        }
    }
}
