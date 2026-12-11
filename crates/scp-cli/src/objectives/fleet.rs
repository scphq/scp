//! A spawn's item: what its grant asks the broker to map, and what its hand-back writes, as `obj-fleet.ts` does.

use crate::args::Parsed;
use crate::{Fail, usage};
use scp_core::scrub::redact_secrets;
use scp_mcp::objectives::link_kind;
use scp_mcp::ps::Env;
use scp_mcp::tools::js_trim;
use serde_json::{Map, Value, json};
use std::collections::HashSet;

pub const OBJ_TEXT_BYTES: usize = 65536;
const LINKS_MAX: usize = 16;

/// `text` cut to at most `bytes` UTF-8 bytes, keeping its start or, with `tail`, its end
pub fn cut_bytes(text: &str, bytes: usize, tail: bool) -> String {
    if text.len() <= bytes {
        return text.to_owned();
    }
    if tail {
        let mut start = text.len() - bytes;
        while !text.is_char_boundary(start) {
            start += 1;
        }
        text[start..].to_owned()
    } else {
        let mut end = bytes;
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        text[..end].to_owned()
    }
}

/// the objective a spawn's grant carries: None when objectives are off for this shell, `false` with --no-obj
pub fn spawn_objective(
    values: &Parsed,
    prompt: Option<&str>,
    kind: &str,
    env: &Env,
) -> Result<Option<Value>, Fail> {
    let item = values.text("obj");
    let named = values.text("obj-kind");
    if values.on("no-obj") {
        if item.is_some() || named.is_some() {
            return Err(usage("--no-obj goes without --obj and --obj-kind"));
        }
        return Ok(Some(Value::Bool(false)));
    }
    if named.is_some_and(|k| !matches!(k, "issue" | "project" | "assign")) {
        return Err(usage("--obj-kind takes issue, project or assign"));
    }
    if named == Some("assign") && item.is_none_or(str::is_empty) {
        return Err(usage("--obj-kind assign needs --obj <item>"));
    }
    if item == Some("") {
        return Err(usage(
            "--obj takes an item: an obj_ id, a short id like SCP-142, or a path",
        ));
    }
    if env.get("SCP_OBJECTIVES_FLEET").is_some_and(|v| v == "0") {
        return Ok(None);
    }
    let mut objective = Map::new();
    if let Some(item) = item {
        objective.insert("item".into(), Value::from(item));
    }
    if named == Some("assign") {
        return Ok(Some(Value::Object(objective)));
    }
    objective.insert("kind".into(), Value::from(named.unwrap_or(kind)));
    if let Some(prompt) = prompt.filter(|p| !js_trim(p).is_empty()) {
        objective.insert(
            "brief".into(),
            Value::from(cut_bytes(&redact_secrets(prompt), OBJ_TEXT_BYTES, false)),
        );
    }
    Ok(Some(Value::Object(objective)))
}

fn link_at(text: &str, at: usize) -> Option<usize> {
    let rest = &text[at..];
    let path = rest.strip_prefix("https://github.com/")?;
    let base = at + "https://github.com/".len();
    let name = |s: &str| {
        s.bytes()
            .take_while(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'))
            .count()
    };
    let owner = name(path);
    if owner == 0 || path.as_bytes().get(owner) != Some(&b'/') {
        return None;
    }
    let after_owner = &path[owner + 1..];
    let repo = name(after_owner);
    if repo == 0 || after_owner.as_bytes().get(repo) != Some(&b'/') {
        return None;
    }
    let tail = &after_owner[repo + 1..];
    let offset = base + owner + 1 + repo + 1;
    let run = |s: &str, ok: fn(u8) -> bool| s.bytes().take_while(|b| ok(*b)).count();
    if let Some(n) = tail.strip_prefix("pull/") {
        let digits = run(n, |b| b.is_ascii_digit());
        return (digits > 0).then_some(offset + 5 + digits);
    }
    if let Some(sha) = tail.strip_prefix("commit/") {
        let hex = run(sha, |b| matches!(b, b'0'..=b'9' | b'a'..=b'f')).min(40);
        return (hex >= 7).then_some(offset + 7 + hex);
    }
    if let Some(tag) = tail.strip_prefix("releases/tag/") {
        let n = run(tag, |b| {
            b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'+' | b'-')
        });
        return (n > 0).then_some(offset + 13 + n);
    }
    None
}

/// the GitHub pull requests, commits and releases a hand-back names, each once, in order
pub fn handback_links(output: &str) -> Vec<String> {
    let mut seen: Vec<String> = Vec::new();
    let mut at = 0;
    while let Some(found) = output[at..].find("https://github.com/") {
        let start = at + found;
        match link_at(output, start) {
            Some(end) => {
                let link = output[start..end].to_owned();
                if !seen.contains(&link) {
                    seen.push(link);
                }
                if seen.len() == LINKS_MAX {
                    break;
                }
                at = end;
            }
            None => at = start + 1,
        }
    }
    seen
}

fn last_line(output: &str) -> &str {
    output
        .split('\n')
        .map(js_trim)
        .rfind(|line| !line.is_empty())
        .unwrap_or_default()
}

/// whether a hand-back reads as blocked: a failed exit, or a last line that starts with "blocked"
pub fn handback_blocked(code: i64, output: &str) -> bool {
    let line = last_line(output);
    let blocked = line
        .get(..7)
        .is_some_and(|start| start.eq_ignore_ascii_case("blocked"))
        && line[7..]
            .chars()
            .next()
            .is_none_or(|c| !(c.is_ascii_alphanumeric() || c == '_'));
    code != 0 || blocked
}

fn op(method: &str, params: Value) -> Value {
    json!({ "method": method, "params": params })
}

/// what a worker's hand-back writes to its item: a comment, the GitHub links it names that the item does not have yet (`linked`), a state
/// move, then the item goes back to the spawn parent
pub fn handback_ops(
    item: &Value,
    worker_id: &str,
    worker_address: &str,
    code: i64,
    output: &str,
    linked: &HashSet<String>,
) -> Vec<Value> {
    let id = item.get("id").cloned().unwrap_or(Value::Null);
    let shown = if js_trim(output).is_empty() {
        String::new()
    } else {
        format!("\n\n{output}")
    };
    let body = cut_bytes(
        &format!("{worker_address} handed back (exit {code}){shown}"),
        OBJ_TEXT_BYTES,
        true,
    );
    let mut ops = vec![op(
        "obj_put",
        json!({ "type": "comment", "kind": "handback", "item": id, "body": body }),
    )];
    for url in handback_links(output)
        .into_iter()
        .filter(|url| !linked.contains(url))
    {
        let kind = link_kind(&url);
        ops.push(op(
            "obj_put",
            json!({ "type": "link", "item": id, "url": url, "kind": kind }),
        ));
    }
    let category = item.get("state_category").and_then(Value::as_str);
    let settled = matches!(category, Some("completed" | "canceled"));
    let blocked = handback_blocked(code, output);
    if !settled && item.get("kind").and_then(Value::as_str) == Some("issue") {
        let state = if blocked { "blocked" } else { "in_review" };
        ops.push(op(
            "obj_update",
            json!({ "item": id, "set": { "state": state } }),
        ));
    } else if !settled {
        if blocked {
            ops.push(op(
                "obj_update",
                json!({ "item": id, "set": { "status": "paused" } }),
            ));
        }
        let line = last_line(output);
        let summary = if line.is_empty() {
            format!("exit {code}")
        } else {
            cut_bytes(line, OBJ_TEXT_BYTES, false)
        };
        let health = if blocked { "at_risk" } else { "on_track" };
        ops.push(op(
            "obj_put",
            json!({ "type": "update", "item": id, "health": health, "body": summary }),
        ));
    }
    ops.push(op(
        "obj_release",
        json!({ "agent": worker_id, "to": "parent" }),
    ));
    ops
}

/// a hand-back onto the worker's item, when the spawn mapped one: reads the item, then writes `handback_ops` in one batch
pub async fn fleet_handback<F, R>(
    mut ask: F,
    exited: &Value,
    code: i64,
    output: &str,
    client_id: String,
    known: Option<&str>,
    page_max: Option<u64>,
) -> Result<Option<Value>, Fail>
where
    F: FnMut(&'static str, Map<String, Value>) -> R,
    R: std::future::Future<Output = Result<Value, Fail>>,
{
    let endpoint = exited.get("endpoint").filter(|e| e.is_object());
    let wanted = endpoint
        .and_then(|e| e.get("objective"))
        .and_then(|o| o.get("item"))
        .and_then(Value::as_str)
        .filter(|item| !item.is_empty())
        .or(known);
    let worker = endpoint
        .and_then(|e| e.get("id"))
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty());
    let (Some(wanted), Some(worker)) = (wanted, worker) else {
        return Ok(None);
    };
    let address = endpoint
        .and_then(|e| e.get("address"))
        .and_then(Value::as_str)
        .unwrap_or(worker);
    let mut get = Map::new();
    get.insert("item".into(), Value::from(wanted));
    let item = ask("obj_get", get).await?;
    let mut linked = HashSet::new();
    if !handback_links(output).is_empty() {
        let mut cursor: Option<String> = None;
        loop {
            let mut query = Map::new();
            query.insert("type".into(), Value::from("link"));
            query.insert(
                "item".into(),
                item.get("id").cloned().unwrap_or(Value::Null),
            );
            if let Some(limit) = page_max {
                query.insert("limit".into(), Value::from(limit));
            }
            if let Some(cursor) = &cursor {
                query.insert("cursor".into(), Value::from(cursor.as_str()));
            }
            let page = ask("obj_records", query).await?;
            for link in page
                .get("records")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                if let Some(url) = link.get("url").and_then(Value::as_str) {
                    linked.insert(url.to_owned());
                }
            }
            cursor = page
                .get("cursor")
                .and_then(Value::as_str)
                .filter(|c| !c.is_empty())
                .map(str::to_owned);
            if cursor.is_none() {
                break;
            }
        }
    }
    let mut batch = Map::new();
    batch.insert(
        "ops".into(),
        Value::Array(handback_ops(&item, worker, address, code, output, &linked)),
    );
    batch.insert("client_id".into(), Value::from(client_id));
    ask("obj_batch", batch).await?;
    Ok(Some(item.get("id").cloned().unwrap_or(Value::Null)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_is_cut_on_a_character_boundary_from_either_end() {
        assert_eq!(cut_bytes(&"é".repeat(10), 5, false), "éé");
        assert_eq!(cut_bytes(&"é".repeat(10), 5, true), "éé");
        assert_eq!(cut_bytes("abc", 5, false), "abc");
        let long = format!("{}z", "é".repeat(40000));
        assert_eq!(
            cut_bytes(&long, OBJ_TEXT_BYTES, false).len(),
            OBJ_TEXT_BYTES
        );
        assert!(cut_bytes(&long, OBJ_TEXT_BYTES, true).ends_with('z'));
    }
}
