//! What spawn fills in and notes before a worker starts: its title from the prompt, its name from the program, the headless agy note.

use super::argv::{has_flag, home, program_at, spawn_prompt};
use crate::args::{Parsed, Val};
use crate::setup::files::unreadable_agy;
use crate::setup::verify::agy_allow;
use scp_broker::render::text::{DIRECTIVE_CLOSE, PARENT_EXCEPTION};
use scp_broker::scrub::{find_secret, redact_secrets};
use scp_core::protocol::CLI_NAME;
use scp_mcp::ps::{Env, basename, join};
use scp_mcp::render::{PREAMBLE, js_space, strip_control, wrap_message};
use serde_json::Value;
use std::sync::LazyLock;

/// the title cap the broker enforces, in UTF-16 units
const TITLE_UNITS: usize = 64;

/// `text.replace(/\s+/g, " ").trim()`
fn squeeze(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut space = false;
    for c in text.chars() {
        if js_space(c) {
            space = true;
            continue;
        }
        if space && !out.is_empty() {
            out.push(' ');
        }
        space = false;
        out.push(c);
    }
    out
}

/// Redact the prompt's first nonempty line before clipping on a character boundary.
pub fn spawn_title(command: &[String]) -> Option<String> {
    let prompt = spawn_prompt(command)?;
    let first = prompt
        .split('\n')
        .map(|text| squeeze(&strip_control(text)))
        .find(|text| !text.is_empty())?;
    let line: Vec<u16> = redact_secrets(&first).encode_utf16().collect();
    let high = |u: u16| (0xd800..=0xdbff).contains(&u);
    let end = if line.len() > TITLE_UNITS && high(line[TITLE_UNITS - 1]) {
        TITLE_UNITS - 1
    } else {
        TITLE_UNITS
    };
    let clipped = String::from_utf16_lossy(&line[..end.min(line.len())]);
    let title = clipped.trim_matches(js_space);
    find_secret(title).is_none().then(|| title.to_owned())
}

const NAME_ALPHABET: &[u8] = b"abcdefghijklmnopqrstuvwxyz0123456789";

/// `N` random bytes
pub fn random_bytes<const N: usize>() -> [u8; N] {
    let mut bytes = [0u8; N];
    if std::fs::File::open("/dev/urandom")
        .and_then(|mut f| std::io::Read::read_exact(&mut f, &mut bytes))
        .is_err()
    {
        use std::hash::{BuildHasher, Hasher};
        for chunk in bytes.chunks_mut(8) {
            let seed = std::collections::hash_map::RandomState::new()
                .build_hasher()
                .finish();
            chunk.copy_from_slice(&seed.to_le_bytes()[..chunk.len()]);
        }
    }
    bytes
}

/// `bytes` as lowercase hex
pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// a random version 4 UUID, as `crypto.randomUUID` gives one
pub fn random_uuid() -> String {
    let mut bytes = random_bytes::<16>();
    bytes[6] = bytes[6] & 0x0f | 0x40;
    bytes[8] = bytes[8] & 0x3f | 0x80;
    let text = hex(&bytes);
    format!(
        "{}-{}-{}-{}-{}",
        &text[..8],
        &text[8..12],
        &text[12..16],
        &text[16..20],
        &text[20..]
    )
}

/// five random characters of the handle alphabet
pub fn name_suffix() -> String {
    random_bytes::<5>()
        .iter()
        .map(|b| NAME_ALPHABET[*b as usize % NAME_ALPHABET.len()] as char)
        .collect()
}

/// a worker's handle without --name: `<harness>-<5 random characters>`, the harness its program's basename as a valid handle
pub fn worker_name(command: &[String], random: impl FnOnce() -> String) -> String {
    let program = command.get(program_at(command)).map_or("", |p| basename(p));
    let mut dashed = String::new();
    let mut run = false;
    for c in program.to_lowercase().chars() {
        if c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '.' | '_' | '-') {
            dashed.push(c);
            run = false;
        } else if !run {
            dashed.push('-');
            run = true;
        }
    }
    let alnum = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit();
    let harness: String = dashed
        .trim_matches(|c: char| !alnum(c))
        .chars()
        .take(57)
        .collect();
    let harness = if harness.is_empty() {
        "worker"
    } else {
        &harness
    };
    format!("{harness}-{}", random())
}

/// No scope by default: the worker has the default reach, its whole tree and the roots. A title and a name fill in when absent.
pub fn spawn_defaults(
    values: &Parsed,
    command: &[String],
    random: impl FnOnce() -> String,
) -> Parsed {
    let mut out = values.clone();
    if !values.has("title")
        && let Some(title) = spawn_title(command)
    {
        out.values.push(("title".into(), Val::Text(title)));
    }
    if !values.has("name") {
        out.values
            .push(("name".into(), Val::Text(worker_name(command, random))));
    }
    out
}

/// Frames late parent messages for a resumed Codex worker, which has no stop hook.
pub fn steer_prompt(messages: &[Value]) -> String {
    let parent = messages
        .iter()
        .any(|m| m.get("relation").and_then(Value::as_str) == Some("parent"));
    let mut parts = vec![PREAMBLE.to_owned()];
    if parent {
        parts.push(PARENT_EXCEPTION.to_owned());
    }
    parts.extend(messages.iter().map(wrap_message));
    parts.push(DIRECTIVE_CLOSE.to_owned());
    parts.join("\n\n")
}

/// agy's CLI settings, which hold the permission rules setup writes
pub fn agy_settings_file(env: &Env) -> String {
    join(&[&home(env), ".gemini", "antigravity-cli", "settings.json"])
}

const AGY_DATA: &str = include_str!("../../../../packages/spec/schema/cli/agy-tools.json");
static AGY_TOOLS: LazyLock<Vec<String>> = LazyLock::new(|| {
    let mut data: Value = serde_json::from_str(AGY_DATA).expect("agy-tools.json");
    let active = data["active"]
        .as_str()
        .expect("active agy option")
        .to_owned();
    serde_json::from_value(data["options"][active].take()).expect("agy tool list")
});

pub fn agy_rules() -> Vec<String> {
    AGY_TOOLS
        .iter()
        .map(|tool| format!("mcp(scp/{tool})"))
        .collect()
}

fn glob(pattern: &str, value: &str) -> bool {
    let (pattern, value) = (pattern.as_bytes(), value.as_bytes());
    let (mut p, mut at, mut star, mut retry) = (0, 0, None, 0);
    while at < value.len() {
        if pattern.get(p) == Some(&b'*') {
            star = Some(p);
            p += 1;
            retry = at;
        } else if pattern.get(p) == Some(&b'?') || pattern.get(p) == Some(&value[at]) {
            p += 1;
            at += 1;
        } else if let Some(last) = star {
            p = last + 1;
            retry += 1;
            at = retry;
        } else {
            return false;
        }
    }
    pattern[p..].iter().all(|c| *c == b'*')
}

fn covers(rule: &str, tool: &str) -> bool {
    let lower = rule.trim_matches(js_space).to_lowercase();
    let Some(pattern) = lower.strip_prefix("mcp(").and_then(|s| s.strip_suffix(')')) else {
        return false;
    };
    let pattern = pattern.trim_matches(js_space);
    match pattern.split_once('/') {
        Some((server, name)) => {
            glob(server.trim_matches(js_space), "scp") && glob(name.trim_matches(js_space), tool)
        }
        None => glob(pattern, "scp"),
    }
}

pub fn stray_agy_rules<'a>(allow: impl IntoIterator<Item = &'a str>) -> Vec<String> {
    let extra: Vec<_> = scp_mcp::tools::tool_names(true)
        .iter()
        .filter(|name| !AGY_TOOLS.contains(name))
        .collect();
    let mut stray: Vec<String> = Vec::new();
    for rule in allow {
        if extra.iter().any(|tool| covers(rule, tool)) && !stray.iter().any(|seen| seen == rule) {
            stray.push(rule.to_owned());
        }
    }
    stray
}

/// those of `rules` that allow relay_spawn, each once
pub fn spawn_rules<'a>(rules: impl IntoIterator<Item = &'a str>) -> Vec<String> {
    let mut spawn: Vec<String> = Vec::new();
    for rule in rules {
        if covers(rule, "relay_spawn") && !spawn.iter().any(|seen| seen == rule) {
            spawn.push(rule.to_owned());
        }
    }
    spawn
}

pub fn stray_text(rules: &[String], tail: &str) -> String {
    let spawn = !spawn_rules(rules.iter().map(String::as_str)).is_empty();
    format!(
        "{} outside setup's allow list{tail}{}",
        rules.join(" "),
        if spawn {
            " (relay_spawn lets agy run any command without a prompt)"
        } else {
            ""
        }
    )
}

/// a note for a headless agy whose settings lack the permission rules `swarm setup` writes, or allow relay_spawn
pub fn agy_note(command: &[String], env: &Env, verb: &str) -> Option<String> {
    let at = program_at(command);
    let args = command.get(at + 1..).unwrap_or(&[]);
    if command.get(at).is_none_or(|p| basename(p) != "agy")
        || !has_flag(args, &["-p", "--print", "--prompt"])
        || has_flag(args, &["--dangerously-skip-permissions"])
    {
        return None;
    }
    let file = agy_settings_file(env);
    let allow = match agy_allow(&file) {
        Ok(allow) => allow,
        Err(reason) => {
            let warning = unreadable_agy(&file, &reason);
            return Some(format!("{CLI_NAME} {verb}: {warning}"));
        }
    };
    let mut notes = Vec::new();
    if !AGY_TOOLS
        .iter()
        .all(|tool| allow.iter().any(|rule| covers(rule, tool)))
    {
        notes.push(format!(
            "headless agy denies the relay tools without the permission rules {CLI_NAME} setup writes to {file}; run {CLI_NAME} setup"
        ));
    }
    let spawn = spawn_rules(allow.iter().map(String::as_str));
    if !spawn.is_empty() {
        notes.push(format!(
            "{} lets agy run any command without a prompt: remove it from {file} unless you added it",
            spawn.join(" ")
        ));
    }
    (!notes.is_empty()).then(|| format!("{CLI_NAME} {verb}: {}", notes.join("; ")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::spawn::argv::MESSAGING;

    #[test]
    fn agy_rules_follow_the_selected_tool_list() {
        let data: Value = serde_json::from_str(AGY_DATA).unwrap();
        let options = &data["options"];
        assert_eq!(
            options["A"],
            serde_json::json!(scp_mcp::tools::tool_names(false))
        );
        let mut messaging = MESSAGING
            .map(|rule| rule.trim_start_matches("mcp__scp__"))
            .to_vec();
        assert_eq!(options["B"], serde_json::json!(messaging));
        messaging.push("relay_status");
        assert_eq!(options["B+status"], serde_json::json!(messaging));
        let tools = options[data["active"].as_str().unwrap()]
            .as_array()
            .unwrap();
        let expected: Vec<_> = tools
            .iter()
            .map(|name| format!("mcp(scp/{})", name.as_str().unwrap()))
            .collect();
        assert_eq!(agy_rules(), expected);
        assert!(stray_agy_rules(expected.iter().map(String::as_str)).is_empty());
    }

    #[test]
    fn agy_server_and_tool_patterns_cover_spawn() {
        let cases = [
            "mcp(scp/relay_*)",
            "mcp(*/relay_spawn)",
            "mcp(*/*)",
            "mcp(scp)",
            "  McP(S?p/Re**y_S?aw*)  ",
        ];
        for rule in cases {
            assert_eq!(spawn_rules([rule, rule]), vec![rule]);
            assert_eq!(stray_agy_rules([rule]), vec![rule]);
        }
        let other = ["mcp(other/*)", "mcp(*/relay_sen?)", "mcp(scp/relay.spawn)"];
        assert!(spawn_rules(other).is_empty());
        assert!(stray_agy_rules(other).is_empty());
    }

    #[test]
    fn agy_unreadable_settings_do_not_imply_denial() {
        let command = ["agy", "-p", "x"].map(str::to_owned);
        for case in ["surrogate", "bytes", "comment", "truncated", "invalid"] {
            let fixtures = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/spawn/agy");
            let home = format!("{fixtures}/{case}");
            let env = Env::from([("HOME".to_owned(), home)]);
            for verb in ["agy", "spawn"] {
                let note = agy_note(&command, &env, verb).unwrap();
                assert!(note.contains("may still allow relay tools"), "{case}");
                assert!(!note.contains("denies"), "{case}");
            }
        }
    }

    #[test]
    fn every_messaging_tool_is_a_relay_tool() {
        let names = scp_mcp::tools::tool_names(true);
        for rule in MESSAGING {
            let tool = rule.trim_start_matches("mcp__scp__");
            assert!(names.iter().any(|name| name == tool), "{tool}");
        }
    }
}
