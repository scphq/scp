//! Recognition of installed hook commands, shared by setup and claims.

use crate::identity::{git_toplevel, home_dir};
use crate::ps::{Env, join};
use crate::render::js_space;
use scp_core::protocol::CLI_NAME;
use serde_json::Value;

/// a word of a hook command's launcher: no space, quote or shell operator
fn word_char(c: char) -> bool {
    !(js_space(c)
        || matches!(
            c,
            '\'' | '"' | ';' | '|' | '&' | '<' | '>' | '`' | '$' | '\\'
        ))
}

/// the end of `lit` when `s` has it at `at`
fn lit(s: &[char], at: usize, lit: &str) -> Option<usize> {
    let mut end = at;
    for c in lit.chars() {
        if s.get(end) != Some(&c) {
            return None;
        }
        end += 1;
    }
    Some(end)
}

fn word_end(s: &[char], at: usize) -> usize {
    s[at.min(s.len())..]
        .iter()
        .position(|c| !word_char(*c))
        .map_or(s.len(), |n| at + n)
}

/// every place `(?:[^']|'\\'')*` from `at` can end, shortest first
fn quoted_ends(s: &[char], at: usize) -> Vec<usize> {
    let mut ends = vec![at];
    let mut end = at;
    while end < s.len() {
        end = if s[end] != '\'' {
            end + 1
        } else if let Some(next) = lit(s, end, "'\\''") {
            next
        } else {
            break;
        };
        ends.push(end);
    }
    ends
}

/// every place `\s+` from `at` can end
fn spaces(s: &[char], at: usize) -> Vec<usize> {
    let mut ends = Vec::new();
    let mut end = at;
    while end < s.len() && js_space(s[end]) {
        end += 1;
        ends.push(end);
    }
    ends
}

/// every place a launcher word ending in `ending` can end: bare or with a path, plain or single-quoted
fn word_ending(s: &[char], at: usize, ending: &str) -> Vec<usize> {
    let slashed = format!("/{ending}");
    let mut ends: Vec<usize> = (at..=word_end(s, at))
        .filter_map(|p| lit(s, p, &slashed))
        .collect();
    ends.extend(lit(s, at, ending));
    if s.get(at) == Some(&'\'') {
        let quoted = format!("/{ending}'");
        ends.extend(
            quoted_ends(s, at + 1)
                .into_iter()
                .filter_map(|p| lit(s, p, &quoted)),
        );
    }
    ends.extend(lit(s, at, &format!("'{ending}'")));
    ends
}

const CLI_SCRIPTS: [&str; 2] = ["/@scp-dev/cli/dist/cli.js", "/packages/cli/dist/cli.js"];

/// every place the CLI's script path, plain or single-quoted, can end
fn script_ends(s: &[char], at: usize) -> Vec<usize> {
    let mut ends: Vec<usize> = (at..=word_end(s, at))
        .flat_map(|p| CLI_SCRIPTS.iter().filter_map(move |tail| lit(s, p, tail)))
        .collect();
    if s.get(at) == Some(&'\'') {
        for p in quoted_ends(s, at + 1) {
            for tail in CLI_SCRIPTS {
                ends.extend(lit(s, p, &format!("{tail}'")));
            }
        }
    }
    ends
}

fn word_break(s: &[char], at: usize) -> bool {
    at == s.len() || js_space(s[at])
}

/// whether a command (its guard removed) starts this CLI's hook: the launcher is the first command word, never an argument or a later
/// shell command
fn runs_our_hook(command: &str) -> bool {
    let s: Vec<char> = command.chars().collect();
    let s = s.as_slice();
    let mut starts = vec![0];
    for end in word_ending(s, 0, "scp-hook") {
        starts.extend(spaces(s, end));
    }
    starts.iter().any(|&start| {
        let swarm = word_ending(s, start, CLI_NAME).into_iter().any(|end| {
            spaces(s, end)
                .into_iter()
                .any(|at| lit(s, at, "hook").is_some_and(|h| word_break(s, h)))
        });
        swarm
            || word_ending(s, start, "node").into_iter().any(|end| {
                spaces(s, end).into_iter().any(|at| {
                    script_ends(s, at).into_iter().any(|script| {
                        spaces(s, script).into_iter().any(|at| {
                            lit(s, at, "hook").is_some_and(|h| {
                                spaces(s, h).into_iter().any(|at| {
                                    s.get(at).is_some_and(char::is_ascii_lowercase) && {
                                        let end = s[at + 1..]
                                            .iter()
                                            .position(|c| {
                                                !(c.is_ascii_lowercase()
                                                    || c.is_ascii_digit()
                                                    || *c == '-')
                                            })
                                            .map_or(s.len(), |n| at + 1 + n);
                                        word_break(s, end)
                                    }
                                })
                            })
                        })
                    })
                })
            })
    })
}

/// `command` without a leading native guard `[ -x N ] && exec N `
fn strip_guard(command: &str) -> String {
    let s: Vec<char> = command.chars().collect();
    let Some(at) = lit(&s, 0, "[ -x ") else {
        return command.to_owned();
    };
    let mut ends: Vec<usize> = (at..=word_end(&s, at)).rev().collect();
    if s.get(at) == Some(&'\'') {
        ends.extend(
            quoted_ends(&s, at + 1)
                .into_iter()
                .rev()
                .filter(|p| s.get(*p) == Some(&'\''))
                .map(|p| p + 1),
        );
    }
    for end in ends {
        let native = &s[at..end];
        let Some(after) = lit(&s, end, " ] && exec ") else {
            continue;
        };
        if s.len() > after + native.len()
            && s[after..after + native.len()] == *native
            && s[after + native.len()] == ' '
        {
            return s[after + native.len() + 1..].iter().collect();
        }
    }
    command.to_owned()
}

fn strip_launcher<'a>(command: &'a str, prefix: &str, windows: bool) -> Option<&'a str> {
    if !windows {
        return command.strip_prefix(prefix);
    }
    let (head, tail) = command.split_at_checked(prefix.len())?;
    head.eq_ignore_ascii_case(prefix).then_some(tail)
}

pub fn our_command(full: &str, prefixes: &[String]) -> bool {
    our_command_for(full, prefixes, cfg!(windows))
}

fn our_command_for(full: &str, prefixes: &[String], windows: bool) -> bool {
    let command = strip_guard(full);
    runs_our_hook(&command)
        || prefixes.iter().any(|prefix| {
            strip_launcher(&command, prefix, windows).is_some_and(|rest| rest.starts_with(" hook "))
        })
}

pub fn claude_settings(env: &Env, project: &str, scope: &str) -> String {
    match scope {
        "user" => {
            let config = env.get("CLAUDE_CONFIG_DIR").filter(|s| !s.is_empty());
            let dir = config.cloned().unwrap_or_else(|| {
                let home = env.get("HOME").filter(|s| !s.is_empty()).cloned();
                join(&[&home.unwrap_or_else(home_dir), ".claude"])
            });
            join(&[&dir, "settings.json"])
        }
        "local" => join(&[project, ".claude", "settings.local.json"]),
        _ => join(&[project, ".claude", "settings.json"]),
    }
}

/// Setup parses with its ordered JSON reader, while claims only need the matching handlers.
pub fn has_handler<'a, T: 'a>(
    groups: impl IntoIterator<Item = &'a T>,
    handlers: impl Fn(&'a T) -> &'a [T],
    matches: impl Fn(&T) -> Result<bool, String>,
) -> bool {
    for handler in groups.into_iter().flat_map(handlers) {
        match matches(handler) {
            Ok(true) => return true,
            Ok(false) => {}
            Err(_) => return false,
        }
    }
    false
}

/// `word` as one POSIX shell word
pub fn shell_quote(word: &str) -> String {
    let plain = !word.is_empty()
        && word
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "._/=@:+-".contains(c));
    if plain {
        word.to_owned()
    } else {
        format!("'{}'", word.replace('\'', "'\\''"))
    }
}

fn claude_start(handler: &Value, prefixes: &[String], windows: bool) -> bool {
    let Some(command) = handler["command"].as_str() else {
        return false;
    };
    if handler["type"] != "command" || !our_command_for(command, prefixes, windows) {
        return false;
    }
    let plain = strip_guard(command);
    let plain = prefixes
        .iter()
        .find_map(|prefix| strip_launcher(&plain, prefix, windows))
        .filter(|rest| rest.starts_with(" hook "))
        .unwrap_or(&plain);
    let mut words = plain.split(js_space).filter(|s| !s.is_empty());
    words.any(|word| word == "hook")
        && words.next() == Some("claude")
        && !words.any(|word| word == "--cowork-only")
}

pub fn claude_hooks_installed(env: &Env, cwd: &str) -> bool {
    claude_hooks_installed_for(env, cwd, cfg!(windows))
}

fn claude_hooks_installed_for(env: &Env, cwd: &str, windows: bool) -> bool {
    let project = git_toplevel(cwd).unwrap_or_else(|| cwd.to_owned());
    let launcher = crate::spawn::named_launcher(env).unwrap_or_else(|| {
        std::env::args_os()
            .take(1)
            .map(|s| s.to_string_lossy().into_owned())
            .collect()
    });
    let prefix = launcher
        .iter()
        .map(|word| shell_quote(word))
        .collect::<Vec<_>>()
        .join(" ");
    let prefixes = [prefix];
    let mut found = false;
    for scope in ["user", "project", "local"] {
        let file = claude_settings(env, &project, scope);
        let Ok(bytes) = std::fs::read(file) else {
            continue;
        };
        let Ok(config) = serde_json::from_slice::<Value>(&bytes) else {
            continue;
        };
        if config["disableAllHooks"] == true {
            return false;
        }
        found |= has_handler(
            config["hooks"]["SessionStart"]
                .as_array()
                .into_iter()
                .flatten(),
            |group| {
                group["hooks"]
                    .as_array()
                    .map(Vec::as_slice)
                    .unwrap_or_default()
            },
            |handler| Ok(claude_start(handler, &prefixes, windows)),
        );
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn posix_claude_start_checks_only_the_first_matching_prefix() {
        let prefixes = [
            "/bin/tool".to_owned(),
            "/bin/tool 'a hook other'".to_owned(),
        ];
        let handler = serde_json::json!({
            "type": "command",
            "command": "/bin/tool 'a hook other' hook claude"
        });
        assert!(claude_start(&handler, &prefixes[1..], false));
        assert!(!claude_start(&handler, &prefixes, false));
    }

    #[test]
    fn hook_launcher_case_and_session_start() {
        let cases: Vec<Value> = serde_json::from_str(include_str!(
            "../../../packages/cli/src/testing/fixtures/hook-launchers.json"
        ))
        .unwrap();
        assert!(!cases.is_empty());
        let root = std::env::temp_dir().join(format!("scp-launchers-{}", std::process::id()));
        fs::create_dir_all(root.join(".git")).unwrap();
        let project = root.to_str().unwrap();
        for case in cases {
            let env = Env::from([
                ("CLAUDE_CONFIG_DIR".into(), project.into()),
                (crate::spawn::CLI_ARGV.into(), case["launcher"].to_string()),
            ]);
            let command = case["command"].as_str().unwrap();
            let prefix = crate::spawn::named_launcher(&env)
                .unwrap()
                .iter()
                .map(|word| shell_quote(word))
                .collect::<Vec<_>>()
                .join(" ");
            let prefixes = [prefix];
            for (windows, key) in [(true, "win32"), (false, "posix")] {
                let ours = our_command_for(command, &prefixes, windows);
                assert_eq!(case[key], ours, "{case}");
                for (line, enabled) in [
                    (command.to_owned(), true),
                    (command.replace(" claude", " CLAUDE"), false),
                    (format!("{command} --cowork-only"), false),
                    (format!("{command} --COWORK-ONLY"), true),
                ] {
                    let handler = serde_json::json!({"type": "command", "command": line});
                    let config = serde_json::json!({
                        "hooks": {"SessionStart": [{"hooks": [handler]}]}
                    });
                    fs::write(root.join("settings.json"), config.to_string()).unwrap();
                    let installed = claude_hooks_installed_for(&env, project, windows);
                    assert_eq!(installed, ours && enabled, "{case}");
                }
            }
        }
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn only_enabled_session_start_hooks_count() {
        let cases: Vec<Value> = serde_json::from_str(include_str!(
            "../../../packages/cli/src/testing/fixtures/claude-hooks.json"
        ))
        .unwrap();
        let root = std::env::temp_dir().join(format!("scp-hook-settings-{}", std::process::id()));
        for (index, case) in cases.iter().enumerate() {
            let home = root.join(index.to_string());
            let project = home.join("fern");
            fs::create_dir_all(project.join(".git")).unwrap();
            let custom = case["custom"] == true;
            let user = home.join(if custom { "custom" } else { ".claude" });
            let mut env = Env::from([("HOME".into(), home.to_str().unwrap().into())]);
            if case["launcher"].is_array() {
                env.insert(crate::spawn::CLI_ARGV.into(), case["launcher"].to_string());
            }
            if custom {
                env.insert("CLAUDE_CONFIG_DIR".into(), user.to_str().unwrap().into());
            }
            for (scope, path) in [
                ("user", user.join("settings.json")),
                ("project", project.join(".claude/settings.json")),
                ("local", project.join(".claude/settings.local.json")),
            ] {
                let value = &case[scope];
                fs::create_dir_all(path.parent().unwrap()).unwrap();
                match value.as_str() {
                    Some("directory") => fs::create_dir(path).unwrap(),
                    Some("broken") => fs::write(path, "{").unwrap(),
                    _ if value.is_null() => {}
                    _ => fs::write(path, value.to_string()).unwrap(),
                }
            }
            let cwd = project.join("nested");
            fs::create_dir(&cwd).unwrap();
            assert_eq!(
                claude_hooks_installed(&env, cwd.to_str().unwrap()),
                case["draw"] == true,
                "{case}"
            );
        }
        fs::remove_dir_all(root).unwrap();
    }
}
