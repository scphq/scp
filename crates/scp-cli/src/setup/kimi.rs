//! Kimi's hooks: the `[[hooks]]` tables of its config.toml, edited as text so the rest of the file stays as written.

use super::files::parse_toml;
use super::hook_cmd::{KimiRule, ours};
use crate::fleet::json::Json;
use scp_mcp::render::js_space;

fn skip_space(text: &str) -> &str {
    text.trim_start_matches(js_space)
}

/// `^\s*(#[^\n]*)?$`
fn blank(line: &str) -> bool {
    let rest = skip_space(line);
    rest.is_empty() || rest.starts_with('#')
}

/// `^\s*\[`
fn table_line(line: &str) -> bool {
    skip_space(line).starts_with('[')
}

/// `^\s*\[\[\s*hooks\s*\]\]\s*(#[^\n]*)?$`
fn hooks_line(line: &str) -> bool {
    skip_space(line)
        .strip_prefix("[[")
        .and_then(|rest| skip_space(rest).strip_prefix("hooks"))
        .and_then(|rest| skip_space(rest).strip_prefix("]]"))
        .is_some_and(blank)
}

/// `text` as a TOML basic string
fn toml_string(text: &str) -> String {
    let mut out = String::from("\"");
    for c in text.chars() {
        match c {
            '\\' | '"' => {
                out.push('\\');
                out.push(c);
            }
            c if (c as u32) < 0x20 || c == '\u{7f}' => {
                out.push_str(&format!("\\u{:04x}", c as u32))
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn table(rule: &KimiRule, eol: &str) -> String {
    format!(
        "[[hooks]]{eol}event = {}{eol}command = {}{eol}timeout = {}{eol}",
        toml_string(rule.event),
        toml_string(&rule.command),
        rule.timeout
    )
}

/// `value` with every object's keys sorted, so two parses compare whatever their key order
fn sorted(value: &Json) -> Json {
    match value {
        Json::Arr(items) => Json::Arr(items.iter().map(sorted).collect()),
        Json::Obj(entries) => {
            let mut entries: Vec<(String, Json)> = entries
                .iter()
                .map(|(key, inner)| (key.clone(), sorted(inner)))
                .collect();
            entries.sort_by(|a, b| a.0.cmp(&b.0));
            Json::Obj(entries)
        }
        other => other.clone(),
    }
}

/// the keys Kimi takes in a hooks table
const KEYS: [&str; 4] = ["event", "matcher", "command", "timeout"];

/// a config.toml as parsed; the parser's own message is not passed on, since the TypeScript one quotes lines of a file that holds API keys
fn document(text: &str) -> Result<Json, String> {
    parse_toml(text).map_err(|_| "it cannot be read as TOML".to_owned())
}

/// whether a hooks table is one setup wrote: our command, and no key Kimi does not take
pub fn mine(rule: &Json, prefixes: &[String]) -> Result<bool, String> {
    let known =
        matches!(rule, Json::Obj(_)) && rule.entries().iter().all(|(key, _)| KEYS.contains(key));
    Ok(known && ours(rule, prefixes)?)
}

fn hooks_of(config: &Json) -> Result<Vec<Json>, String> {
    match config.get("hooks") {
        None => Ok(Vec::new()),
        Some(Json::Arr(hooks)) => Ok(hooks.clone()),
        Some(_) => Err("its hooks key is not a list of tables".into()),
    }
}

/// the `[[hooks]]` tables of a Kimi config.toml; an error when the file is not TOML or its hooks key is not a list
pub fn kimi_hooks(text: &str) -> Result<Vec<Json>, String> {
    hooks_of(&document(text)?)
}

/// A Kimi config.toml with `rules` as its only hooks of ours, and how many tables of ours were cut: each `[[hooks]]` table of ours is
/// cut from the text, the rest is kept as written, and `rules` go last. An error when the result would not parse to exactly that, as
/// with a `hooks = [...]` array no table can follow.
pub fn kimi_hooks_toml(
    existing: Option<&str>,
    rules: &[KimiRule],
    prefixes: &[String],
) -> Result<(String, usize), String> {
    let existing = existing.unwrap_or_default();
    let before = document(existing)?;
    let had = hooks_of(&before)?;
    let lines: Vec<&str> = existing.split('\n').collect();
    let crlf = lines.len() > 1 && lines[0].ends_with('\r');
    let eol = if crlf { "\r\n" } else { "\n" };
    let mut kept: Vec<&str> = Vec::new();
    let mut removed = 0;
    let mut at = 0;
    while at < lines.len() {
        if !hooks_line(lines[at]) {
            kept.push(lines[at]);
            at += 1;
            continue;
        }
        let mut end = at + 1;
        while end < lines.len() && !table_line(lines[end]) {
            end += 1;
        }
        let mut last = end;
        while last > at + 1 && blank(lines[last - 1]) {
            last -= 1;
        }
        let mine = kimi_hooks(&format!("{}\n", lines[at..last].join("\n"))).is_ok_and(|found| {
            !found.is_empty() && found.iter().all(|rule| mine(rule, prefixes) == Ok(true))
        });
        if mine {
            removed += 1;
            if crlf && kept.last() == Some(&"\r") {
                kept.pop();
            }
        }
        kept.extend_from_slice(&lines[if mine { last } else { at }..end]);
        at = end;
    }
    let kept = kept.join("\n");
    let mut next = if crlf {
        kept
    } else {
        kept.trim_end_matches(js_space).to_owned()
    };
    if !next.is_empty() && !next.ends_with('\n') {
        next.push_str(if next.ends_with('\r') { "\n" } else { eol });
    }
    for rule in rules {
        if !next.is_empty() {
            next.push_str(eol);
        }
        next.push_str(&table(rule, eol));
    }
    let mut hooks = Vec::new();
    let empty = before.get("hooks").is_some() && had.is_empty();
    for rule in had {
        if !mine(&rule, prefixes)? {
            hooks.push(rule);
        }
    }
    hooks.extend(rules.iter().map(|rule| {
        Json::object(vec![
            ("event", Json::str(rule.event)),
            ("command", Json::str(rule.command.as_str())),
            ("timeout", Json::Num(f64::from(rule.timeout))),
        ])
    }));
    let mut wanted = Json::Obj(
        before
            .entries()
            .into_iter()
            .filter(|(key, _)| *key != "hooks")
            .map(|(key, value)| (key.to_owned(), value.clone()))
            .collect(),
    );
    if !hooks.is_empty() || empty {
        wanted.set("hooks", Json::Arr(hooks));
    }
    // compared as text, as JSON.stringify compares them: a NaN is not equal to itself
    if parse_toml(&next).ok().map(|after| sorted(&after).compact())
        != Some(sorted(&wanted).compact())
    {
        return Err("its [[hooks]] tables cannot be edited in place".into());
    }
    Ok((next, removed))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::setup::hook_cmd::{HookOptions, kimi_hook_rules};

    const CONFIG: &str = "default_model = \"k\"\n\n[[hooks]]\nevent = \"Stop\" # mine\ncommand = \"say done\"\n\n# keep me\n[mcp]\ndefault_deferred = true\n";

    #[test]
    fn our_tables_go_last_and_come_out_again_leaving_the_file_as_it_was() {
        let rules = kimi_hook_rules(&HookOptions::default());
        let (text, removed) = kimi_hooks_toml(Some(CONFIG), &rules, &[]).unwrap();
        assert_eq!(removed, 0);
        assert!(text.starts_with(&format!(
            "{CONFIG}\n[[hooks]]\nevent = \"SessionStart\"\ncommand = \"swarm hook kimi\"\ntimeout = 10\n"
        )));
        assert_eq!(kimi_hooks(&text).unwrap().len(), 6);
        assert_eq!(
            kimi_hooks_toml(Some(&text), &rules, &[]).unwrap(),
            (text.clone(), 5)
        );
        assert_eq!(
            kimi_hooks_toml(Some(&text), &[], &[]).unwrap(),
            (CONFIG.to_owned(), 5)
        );
        assert_eq!(rules[3].command, "swarm hook kimi --push-wait 570");
        assert_eq!(rules[3].timeout, 600);
    }

    #[test]
    fn hooks_follow_the_first_line_break_and_leave_a_crlf_config_intact() {
        let rules = kimi_hook_rules(&HookOptions::default());
        let (tables, _) = kimi_hooks_toml(None, &rules, &[]).unwrap();
        let tables = tables.replace('\n', "\r\n");
        for config in [
            CONFIG.replace('\n', "\r\n"),
            "# keep  \r\n\r\n".to_owned(),
            "# first\r\n# second\n# last\r\n".to_owned(),
        ] {
            let (text, _) = kimi_hooks_toml(Some(&config), &rules, &[]).unwrap();
            assert_eq!(text, format!("{config}\r\n{tables}"));
            assert_eq!(kimi_hooks_toml(Some(&text), &rules, &[]).unwrap().0, text);
            let unterminated = text.trim_end();
            assert_eq!(
                kimi_hooks_toml(Some(unterminated), &[], &[]).unwrap().0,
                config
            );
            assert_eq!(
                kimi_hooks_toml(Some(&text), &[], &[]).unwrap(),
                (config, rules.len())
            );
        }
    }

    #[test]
    fn an_inline_hooks_array_is_refused_and_a_missing_file_starts_with_the_tables() {
        let rules = kimi_hook_rules(&HookOptions::default());
        let inline = "hooks = [{ event = \"Stop\", command = \"x\" }]\n";
        assert_eq!(
            kimi_hooks_toml(Some(inline), &rules, &[]),
            Err("its [[hooks]] tables cannot be edited in place".into())
        );
        let (text, _) = kimi_hooks_toml(None, &rules, &[]).unwrap();
        assert!(text.starts_with("[[hooks]]\nevent = \"SessionStart\"\n"));
        assert_eq!(toml_string("a\"b\\c\n"), "\"a\\\"b\\\\c\\u000a\"");
        assert_eq!(
            kimi_hooks_toml(Some("hooks = []\n"), &[], &[]),
            Ok(("hooks = []\n".into(), 0))
        );
        assert_eq!(
            kimi_hooks_toml(Some("rate = nan\n"), &[], &[]),
            Ok(("rate = nan\n".into(), 0))
        );
        assert_eq!(
            kimi_hooks_toml(Some("api_key = \"secret\"\n[bad\n"), &rules, &[]),
            Err("it cannot be read as TOML".into())
        );
        let extra = "[[hooks]]\nevent = \"Stop\"\ncommand = \"swarm hook kimi\"\nmine = 1\n";
        assert_eq!(
            kimi_hooks_toml(Some(extra), &[], &[]),
            Ok((extra.into(), 0))
        );
    }
}
