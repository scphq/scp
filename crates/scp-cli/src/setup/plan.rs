//! What `swarm setup` would change: one step per mount, rule list and hooks file, each applied later against the file as it is then.

use super::codex_hooks;
use super::codex_trust::hooks_disabled;
use super::files::{
    Apply, Edit, WriteOptions, agy_settings, backup, edit_field, edit_parts, exists, file_mode,
    fs_error, json_edit, link_problem, read_json, read_text, remove_with_backup, unreadable_agy,
    write_file,
};
use super::harness::{
    Change, FILE_MOUNTED, HOOKED, REMOTE_KEYS, RunResult, SERVER, added_item, agy_rules,
    agy_settings_file, entry_enabled, entry_right, entry_vars, env_key, forget, is_object,
    item_file, item_harness, item_kind, last_line, local_type, mounted_entry, muse_installed_file,
    native_vars, owning, read_manifest, redacted, remember, run_command, same_item, shell_words,
    shown, spawn_rules, spawn_warning, stray_agy_rules, without_remote, write_manifest,
};
use super::hook_cmd::{AGY_HOOK_SET, BLOCK_STOP, HookLaunch, has_our_hooks, merge_hooks};
use super::hooks_install::{
    HookError, LONE_SURROGATE, desired_hooks, gone_client_line, gone_clients, hooks_target,
    launcher_prefixes, lone_surrogate, mergeable, resolved,
};
use super::kimi::{kimi_hooks, kimi_hooks_toml, mine};
use crate::fleet::json::Json;
use crate::fleet::mounts::{entry_argv, mcp_file};
use crate::spawn::argv::{Mount, mount_vars, pin_mode};
use scp_core::protocol::CLI_NAME;
use scp_mcp::identity::git_toplevel;
use scp_mcp::ps::{Env, basename, dirname, join};
use scp_mcp::render::js_space;
use sha2::{Digest, Sha256};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

type Found = HashMap<&'static str, String>;

/// after a failed apply: what of the step is on disk anyway, which the manifest then records
type Landed = Box<dyn Fn() -> Option<String>>;

pub struct Step {
    pub harness: &'static str,
    pub label: &'static str,
    pub file: String,
    pub plan: Vec<String>,
    pub after_write: Vec<String>,
    pub apply: Apply,
    pub manifest: Option<Change>,
    pub landed: Option<Landed>,
}

/// the hooks a harness gets: the file, the installer it follows, and whether its stop is held
pub struct HookTarget {
    pub kind: &'static str,
    pub file: String,
    pub block_stop: bool,
    pub launch: HookLaunch,
}

pub enum Line {
    Text(String),
    Step(usize),
}

#[derive(Default)]
pub struct Plan {
    pub steps: Vec<Step>,
    pub lines: Vec<(&'static str, Line)>,
    pub problems: usize,
    pub warnings: HashSet<&'static str>,
    pub codex_review: bool,
    pub from_up: bool,
    pub agy_removals: Vec<String>,
    pub hooks: HashMap<&'static str, HookTarget>,
}

impl Plan {
    pub(super) fn defer_agy(&self) -> bool {
        self.from_up && !self.agy_removals.is_empty()
    }

    pub(super) fn note(&mut self, harness: &'static str, text: impl Into<String>) {
        self.lines.push((harness, Line::Text(text.into())));
    }

    /// a note for something setup could not do: the run then exits non-zero
    fn problem(&mut self, harness: &'static str, text: impl AsRef<str>) {
        self.problems += 1;
        self.note(harness, format!("! {}", text.as_ref()));
    }

    fn warn(&mut self, harness: &'static str, text: impl AsRef<str>) {
        self.warnings.insert(harness);
        self.note(harness, format!("! {}", text.as_ref()));
    }

    fn add(&mut self, step: Step) {
        self.lines
            .push((step.harness, Line::Step(self.steps.len())));
        self.steps.push(step);
    }
}

pub struct Ctx {
    pub env: Rc<Env>,
    pub cwd: String,
    pub now_s: i64,
    pub found: Found,
    pub added: Vec<Json>,
    pub wanted: Vec<&'static str>,
    pub block_stop: bool,
    pub native: Option<String>,
    /// the argv prefix the Claude Code and codex hooks run, which desktop apps start without the login shell's PATH
    pub hook_launch: Option<Vec<String>>,
}

impl Ctx {
    /// the launch the Claude Code and codex hooks of this setup run
    fn launch(&self) -> HookLaunch {
        HookLaunch {
            launcher: self.hook_launch.clone(),
            native: self.native.clone(),
        }
    }
}

fn no_action() -> Apply {
    Box::new(|| Ok(None))
}

/// recheck tracked Kimi files even when the plan found our entry
fn install_item(ctx: &Ctx, item: Json, present: bool) -> Option<Json> {
    let tracked =
        item_harness(&item) == "kimi" && ctx.added.iter().any(|other| same_item(other, &item));
    (!present || tracked).then_some(item)
}

fn file_install(
    item: Option<Json>,
    launch: Option<HookLaunch>,
    apply: Apply,
) -> (Apply, Option<Change>) {
    let Some(item) = item else {
        return (apply, None);
    };
    if item_harness(&item) != "kimi" {
        return (apply, Some(remember(item)));
    }
    let file = item_file(&item).to_owned();
    let item = Rc::new(RefCell::new(item));
    let recorded = item.clone();
    let write = Box::new(move || {
        let missing = !exists(&file);
        let ours = !missing
            && match &launch {
                Some(launch) => has_hooks("kimi", &file, launch),
                None => mounted_entry("kimi", &file)?.is_some(),
            };
        let saved = apply()?;
        if missing && saved.is_none() {
            item.borrow_mut().set("created", Json::str("file"));
        } else if !ours {
            item.borrow_mut().set("clearCreated", Json::Bool(true));
        }
        Ok(saved)
    });
    let manifest: Change = Rc::new(move |added| remember(recorded.borrow().clone())(added));
    (write, Some(manifest))
}

/// Runs harness CLI commands that edit `target`: backed up first, its mode put back afterwards whatever happens. When a later command
/// fails, `rollback` puts back what the earlier ones changed.
fn run_editing(
    target: &str,
    now_s: i64,
    env: &Env,
    commands: &[Vec<String>],
    rollback: &[Vec<String>],
) -> Result<Option<String>, String> {
    let file = resolved(target)?;
    let before = if exists(&file) {
        Some(file_mode(&file)?)
    } else {
        None
    };
    let saved = match before {
        Some(_) => Some(backup(&file, now_s)?),
        None => None,
    };
    let ran = (|| {
        for (index, argv) in commands.iter().enumerate() {
            let result = run_command(argv, env, None);
            if result.code == 0 {
                continue;
            }
            let failed = format!(
                "{} {} exited {}: {}",
                basename(&argv[0]),
                argv[1..argv.len().min(3)].join(" "),
                result.code,
                last_line(&result.output)
            );
            if index == 0 || rollback.is_empty() {
                return Err(failed);
            }
            let undone = rollback
                .iter()
                .all(|step| run_command(step, env, None).code == 0);
            let how = if undone {
                "the previous mount is back".to_owned()
            } else {
                format!(
                    "putting the previous mount back failed too, it is in {}",
                    saved.as_deref().unwrap_or("undefined")
                )
            };
            return Err(format!("{failed}; {how}"));
        }
        Ok(())
    })();
    if let Some(before) = before
        && exists(&file)
        && file_mode(&file).is_ok_and(|mode| mode != before)
    {
        std::fs::set_permissions(&file, std::os::unix::fs::PermissionsExt::from_mode(before))
            .map_err(fs_error("chmod", &file))?;
    }
    ran.map(|()| saved)
}

/// the keys of a mount each harness CLI's `mcp add` writes; it drops the others
fn cli_keeps(harness: &str, key: &str) -> bool {
    let last = if harness == "agy" {
        "disabled"
    } else {
        "enabled"
    };
    ["command", "args", "env", last].contains(&key)
}

/// Claude's local-scope scp entries (in ~/.claude.json projects) and project-scope ones (a project's .mcp.json)
fn claude_shadows(file: &str, cwd: &str) -> Vec<String> {
    let mut found = Vec::new();
    let config = match resolved(file).and_then(|target| read_json(&target)) {
        Ok(config) => config,
        Err(_) => return found,
    };
    let mut dirs = vec![git_toplevel(cwd).unwrap_or_else(|| cwd.to_owned())];
    let projects = config.as_ref().and_then(|c| c.get("projects"));
    if let Some(projects) = projects.filter(|p| is_object(p)) {
        for (dir, project) in projects.entries() {
            if !dirs.iter().any(|known| known == dir) {
                dirs.push(dir.to_owned());
            }
            let servers = project.get("mcpServers").filter(|s| is_object(s));
            if servers.is_some_and(|s| s.get(SERVER).is_some()) {
                found.push(format!("a local-scope {SERVER} for {dir} (in {file})"));
            }
        }
    }
    for dir in dirs {
        let path = join(&[&dir, ".mcp.json"]);
        let Ok(Some(config)) = read_json(&path) else {
            continue;
        };
        let servers = config.get("mcpServers").filter(|s| is_object(s));
        if servers.is_some_and(|s| s.get(SERVER).is_some()) {
            found.push(format!("a project-scope {SERVER} in {path}"));
        }
    }
    found
}

fn strings(words: &[String]) -> Json {
    Json::Arr(words.iter().map(|w| Json::str(w.as_str())).collect())
}

/// `object` with `extra` set over it, a key it has keeping its place
fn spread(object: &Json, extra: &Json) -> Json {
    let mut out = object.clone();
    for (key, value) in extra.entries() {
        out.set(key, value.clone());
    }
    out
}

/// the JSON file a harness CLI is handed its entry from, read for what a rewrite through it would lose: a lone surrogate the entry holds
fn entry_loses(harness: &str, file: &str, entry: Option<&Json>) -> bool {
    let Some(entry) = entry.filter(|_| harness == "claude" || harness == "agy") else {
        return false;
    };
    entry.compact().contains('\u{fffd}') && read_text(file).is_ok_and(|text| lone_surrogate(&text))
}

/// whether a line of `text` starts with a comment: `/^\s*#/m`
fn has_comment(text: &str) -> bool {
    text.split(line_end)
        .any(|line| line.trim_start_matches(js_space).starts_with('#'))
}

fn line_end(c: char) -> bool {
    matches!(c, '\n' | '\r' | '\u{2028}' | '\u{2029}')
}

/// the mount step for one harness, or a note when it is already in place
pub fn plan_mount(
    plan: &mut Plan,
    harness: &'static str,
    mount: &Mount,
    ctx: &Ctx,
) -> Result<(), String> {
    let now_s = ctx.now_s;
    let cli = ctx.found[harness].clone();
    let file = mcp_file(harness, &ctx.env);
    let argv = &mount.argv;
    if let Some(blocked) = link_problem(&file, !FILE_MOUNTED.contains(&harness)) {
        plan.problem(harness, format!("mcp: skipped, {blocked}"));
        return Ok(());
    }
    let entry = match mounted_entry(harness, &file) {
        Ok(entry) => entry,
        Err(error) => {
            plan.problem(
                harness,
                format!("mcp: skipped, {file} is unreadable ({error}); fix it or rerun after"),
            );
            return Ok(());
        }
    };
    if harness == "claude" {
        for shadow in claude_shadows(&file, &ctx.cwd) {
            plan.note(
                harness,
                format!(
                    "mcp: warning, {shadow}: in that project it is used instead of the user mount"
                ),
            );
        }
    }
    let had = entry_vars(harness, entry.as_ref());
    let pinned = pin_mode(&had, &ctx.env);
    if let Some(entry) = &entry
        && entry_right(harness, entry, mount)
        && pinned == had
    {
        plan.note(harness, format!("mcp: up to date in {file}"));
        return Ok(());
    }
    if entry_loses(harness, &file, entry.as_ref()) {
        plan.problem(harness, format!("mcp: skipped, {file}: {LONE_SURROGATE}"));
        return Ok(());
    }
    let current = entry.as_ref().map(|entry| entry_argv(harness, entry));
    let revars = mount.native || native_vars(&had);
    let vars = if revars {
        mount_vars(&pinned, mount)
    } else {
        pinned.clone()
    };
    let with_vars = if revars || pinned != had {
        Json::object(vec![(env_key(harness), vars.clone())])
    } else {
        Json::Obj(Vec::new())
    };
    let item = install_item(ctx, added_item(harness, "mcp", &file), entry.is_some());
    let verb = match &entry {
        Some(entry) => {
            let now = current
                .as_deref()
                .map(shell_words)
                .filter(|text| !text.is_empty());
            format!(
                "update {SERVER} (now: {}{})",
                now.as_deref().unwrap_or("unparsed"),
                if entry_enabled(harness, entry) {
                    ""
                } else {
                    ", disabled; setup enables it"
                }
            )
        }
        None => format!("add {SERVER}"),
    };
    let dropped: Vec<&str> = REMOTE_KEYS
        .iter()
        .filter(|key| entry.as_ref().is_some_and(|e| e.get(key).is_some()))
        .copied()
        .collect();
    let cli_step = |plan: &mut Plan, commands: Vec<Vec<String>>, rollback: Vec<Vec<String>>| {
        let mut lines = vec![format!("{verb} in {file}")];
        lines.extend(commands.iter().map(|argv| shown(argv)));
        let (env, target) = (ctx.env.clone(), file.clone());
        let (landed_harness, landed_file) = (harness, file.clone());
        plan.add(Step {
            harness,
            label: "mcp",
            file: file.clone(),
            plan: lines,
            after_write: Vec::new(),
            apply: Box::new(move || run_editing(&target, now_s, &env, &commands, &rollback)),
            manifest: item.clone().map(remember),
            landed: Some(Box::new(move || {
                match mounted_entry(landed_harness, &landed_file) {
                    Ok(Some(_)) => Some("the mount it wrote".to_owned()),
                    _ => None,
                }
            })),
        });
    };
    let words = |list: &[&str]| -> Vec<String> { list.iter().map(|w| (*w).to_owned()).collect() };
    match harness {
        "claude" => {
            let add_json = |json: &Json| {
                let mut command = vec![cli.clone()];
                command.extend(words(&["mcp", "add-json", "--scope", "user", SERVER]));
                command.push(json.compact());
                command
            };
            let Some(entry) = &entry else {
                let command = if mount.env.is_empty() {
                    let mut command = vec![cli.clone()];
                    command.extend(words(&["mcp", "add", "--scope", "user", SERVER, "--"]));
                    command.extend(argv.iter().cloned());
                    command
                } else {
                    add_json(&Json::object(vec![
                        ("type", Json::str("stdio")),
                        ("command", Json::str(argv[0].as_str())),
                        ("args", strings(&argv[1..])),
                        ("env", vars.clone()),
                    ]))
                };
                cli_step(plan, vec![command], Vec::new());
                return Ok(());
            };
            let merged = spread(
                &spread(
                    &without_remote(entry),
                    &Json::object(vec![
                        ("type", Json::str("stdio")),
                        ("command", Json::str(argv[0].as_str())),
                        ("args", strings(&argv[1..])),
                    ]),
                ),
                &with_vars,
            );
            if !dropped.is_empty() {
                plan.note(
                    harness,
                    format!(
                        "mcp: the update drops {} from the entry; the backup keeps them",
                        dropped.join(", ")
                    ),
                );
            }
            let mut remove = vec![cli.clone()];
            remove.extend(words(&["mcp", "remove", "--scope", "user", SERVER]));
            cli_step(plan, vec![remove, add_json(&merged)], vec![add_json(entry)]);
        }
        "codex" | "grok" | "agy" => {
            let raw = entry
                .as_ref()
                .and_then(|e| e.get("env"))
                .filter(|vars| is_object(vars));
            let mut lost: Vec<String> = entry
                .as_ref()
                .map(|e| {
                    e.entries()
                        .into_iter()
                        .map(|(key, _)| key)
                        .filter(|key| !cli_keeps(harness, key))
                        .map(str::to_owned)
                        .collect()
                })
                .unwrap_or_default();
            if let Some(raw) = raw {
                lost.extend(
                    raw.entries()
                        .into_iter()
                        .filter(|(_, value)| !matches!(value, Json::Str(_)))
                        .map(|(key, _)| format!("env.{key}")),
                );
            }
            let mut command = vec![cli.clone(), "mcp".to_owned(), "add".to_owned()];
            if harness == "grok" {
                command.extend(words(&["--scope", "user"]));
            }
            for (key, value) in vars.entries() {
                command.push("--env".into());
                command.push(format!("{key}={}", value.as_str().unwrap_or_default()));
            }
            command.extend(words(&[SERVER, "--"]));
            command.extend(argv.iter().cloned());
            cli_step(plan, vec![command], Vec::new());
            if !lost.is_empty() {
                plan.note(
                    harness,
                    format!(
                        "mcp: {harness} mcp add writes the entry anew and drops {} from it; the backup keeps them",
                        lost.join(", ")
                    ),
                );
            }
            if harness == "grok" && exists(&file) && has_comment(&read_text(&file)?) {
                plan.note(
                    harness,
                    format!(
                        "mcp: grok mcp add rewrites {file} without its comments; the backup keeps them"
                    ),
                );
            }
        }
        _ => plan_json_mount(
            plan,
            harness,
            mount,
            JsonMount {
                file: &file,
                entry: entry.as_ref(),
                with_vars: &with_vars,
                verb: &verb,
                dropped: &dropped,
                item,
                now_s,
            },
        ),
    }
    Ok(())
}

/// the parts of a mount opencode, muse and kimi keep in a JSON file setup edits itself
struct JsonMount<'a> {
    file: &'a str,
    entry: Option<&'a Json>,
    with_vars: &'a Json,
    verb: &'a str,
    dropped: &'a [&'a str],
    item: Option<Json>,
    now_s: i64,
}

fn plan_json_mount(plan: &mut Plan, harness: &'static str, mount: &Mount, parts: JsonMount) {
    let JsonMount {
        file,
        entry,
        with_vars,
        verb,
        dropped,
        item,
        now_s,
    } = parts;
    let opencode = harness == "opencode";
    let key = if opencode { "mcp" } else { "mcpServers" };
    let argv = &mount.argv;
    let kind = local_type(harness).unwrap_or_default();
    let fresh = spread(
        &if opencode {
            Json::object(vec![
                ("type", Json::str("local")),
                ("command", strings(argv)),
                ("enabled", Json::Bool(true)),
            ])
        } else if harness == "kimi" {
            Json::object(vec![
                ("command", Json::str(argv[0].as_str())),
                ("args", strings(&argv[1..])),
                ("deferred", Json::Bool(false)),
            ])
        } else {
            Json::object(vec![
                ("type", Json::str("stdio")),
                ("command", Json::str(argv[0].as_str())),
                ("args", strings(&argv[1..])),
                ("mode", Json::str("optional")),
            ])
        },
        with_vars,
    );
    let mut changed = Json::Obj(Vec::new());
    if !kind.is_empty() && entry.is_some_and(|e| e.get("type").and_then(Json::as_str) != Some(kind))
    {
        changed.set("type", Json::str(kind));
    }
    if opencode {
        changed.set("command", strings(argv));
        changed.set("enabled", Json::Bool(true));
    } else {
        changed.set("command", Json::str(argv[0].as_str()));
        changed.set("args", strings(&argv[1..]));
        if entry.is_some_and(|e| e.get("enabled").is_some()) {
            changed.set("enabled", Json::Bool(true));
        }
    }
    let changed = spread(&changed, with_vars);
    let value = Rc::new(RefCell::new(fresh.clone()));
    let edit: Edit = {
        let (changed, value) = (changed.clone(), value.clone());
        Rc::new(move |config: &Json| {
            if harness == "muse" && config.get("mcp_servers").is_some() {
                return Err("it has a mcp_servers key, and Muse drops every MCP server when both mcp_servers and mcpServers exist; merge them by hand first".into());
            }
            let table = match config.get(key) {
                None | Some(Json::Null) => Json::Obj(Vec::new()),
                Some(table) => table.clone(),
            };
            if !is_object(&table) {
                return Err(format!("its {key} key is not an object"));
            }
            let next = match table.get(SERVER).filter(|e| is_object(e)) {
                Some(existing) => spread(&without_remote(existing), &changed),
                None => fresh.clone(),
            };
            *value.borrow_mut() = next.clone();
            let mut base = if config.entries().is_empty() && harness != "kimi" {
                if opencode {
                    Json::object(vec![(
                        "$schema",
                        Json::str("https://opencode.ai/config.json"),
                    )])
                } else {
                    Json::object(vec![("schema_version", Json::Num(1.0))])
                }
            } else {
                config.clone()
            };
            let mut servers = table;
            servers.set(SERVER, next);
            base.set(key, servers);
            Ok(Some(base))
        })
    };
    let (apply, manifest) = match json_edit(file, edit, now_s, None) {
        Ok(Some(edit)) => file_install(item, None, edit.apply),
        Ok(None) => return,
        Err(error) => {
            plan.problem(harness, format!("mcp: skipped, {file}: {error}"));
            return;
        }
    };
    let detail = if entry.is_some() {
        let fields: Vec<String> = changed
            .entries()
            .into_iter()
            .map(|(name, inner)| {
                let shown = redacted(&Json::object(vec![(name, inner.clone())]));
                let shown = shown.get(name).cloned().unwrap_or(Json::Null);
                format!("{key}.{SERVER}.{name} = {}", shown.compact())
            })
            .collect();
        let also = if dropped.is_empty() {
            String::new()
        } else {
            format!(", and {} dropped", dropped.join(", "))
        };
        format!("{} (its other keys kept{also})", fields.join(", "))
    } else {
        format!("{key}.{SERVER} = {}", redacted(&value.borrow()).compact())
    };
    plan.add(Step {
        harness,
        label: "mcp",
        file: file.to_owned(),
        plan: vec![format!("{verb} in {file}"), detail],
        after_write: Vec::new(),
        apply,
        manifest,
        landed: None,
    });
}

/// how `plan_agy_rules` treats the agy rules
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum AgyRules {
    /// add missing rules and drop what setup no longer writes
    Write,
    /// agy not found, yet `$SCP_AGY_BIN` can still run it: only drop what setup no longer writes
    Prune,
    /// drop all setup added
    Undo,
}

struct AgyEdit {
    content: Option<String>,
    remove_file: bool,
    keep_file: bool,
    removed: Vec<String>,
    added: Vec<String>,
    gone: usize,
    stray: Vec<String>,
    kept: usize,
    before: Option<Change>,
    after: Change,
}

fn agy_edit(item: &Json, records: &[Json], mode: AgyRules) -> Result<AgyEdit, String> {
    let (text, config) = agy_settings(item_file(item))?;
    let permissions = config.get("permissions");
    let list = permissions.and_then(|p| p.get("allow"));
    let allow = list.map_or(&[][..], Json::items);
    let record = records.iter().find(|other| same_item(other, item));
    let ours = record
        .and_then(|r| r.get("rules"))
        .map_or(&[][..], Json::items);
    let all = agy_rules();
    let wanted = if mode == AgyRules::Undo {
        &[][..]
    } else {
        all.as_slice()
    };
    let mut retained: HashMap<&str, usize> = HashMap::new();
    if let Some(rules) = record.and_then(|r| r.get("retained")) {
        for rule in rules.items().iter().filter_map(Json::as_str) {
            *retained.entry(rule).or_default() += 1;
        }
    }
    let mut copies: HashMap<&str, usize> = HashMap::new();
    for rule in allow.iter().filter_map(Json::as_str) {
        *copies.entry(rule).or_default() += 1;
    }
    // Only literal relay tools could have been written by setup. Additional copies belong to the user.
    let mut held = Vec::new();
    for rule in ours.iter().filter_map(Json::as_str) {
        if let Some(left) = copies.get_mut(rule)
            && *left > retained.get(rule).copied().unwrap_or_default()
            && rule
                .strip_prefix("mcp(scp/")
                .and_then(|s| s.strip_suffix(')'))
                .is_some_and(|tool| scp_mcp::tools::tool_names(true).iter().any(|n| n == tool))
        {
            *left -= 1;
            held.push(rule.to_owned());
        }
    }
    let mut removed = Vec::new();
    let keep: Vec<bool> = allow
        .iter()
        .map(|entry| {
            let Some(rule) = entry.as_str() else {
                return true;
            };
            if wanted.iter().any(|known| known == rule) {
                return true;
            }
            if let Some(left) = copies.get_mut(rule)
                && *left > 0
            {
                *left -= 1;
                return true;
            }
            removed.push(rule.to_owned());
            false
        })
        .collect();
    let mut added = Vec::new();
    if mode == AgyRules::Write {
        for rule in wanted {
            if !allow
                .iter()
                .any(|entry| entry.as_str() == Some(rule.as_str()))
            {
                added.push(rule.clone());
            }
        }
    }
    let next: Vec<&str> = allow
        .iter()
        .zip(&keep)
        .filter_map(|(entry, keep)| entry.as_str().filter(|_| *keep))
        .chain(added.iter().map(String::as_str))
        .collect();
    let owned: Vec<String> = held
        .iter()
        .filter(|rule| wanted.contains(rule))
        .chain(&added)
        .cloned()
        .collect();
    let kept = if mode == AgyRules::Undo {
        next.iter()
            .copied()
            .filter(|rule| all.iter().any(|known| known == *rule))
            .count()
    } else {
        0
    };
    let previous = record
        .and_then(|r| r.get("created"))
        .and_then(Json::as_str)
        .filter(|key| {
            matches!(
                *key,
                "file" | "permissions" | "permissions:null" | "allow" | "allow:null"
            )
        });
    let created = match (text.as_deref(), permissions, list) {
        (None, _, _) => Some("file"),
        (_, None, _) => Some("permissions"),
        (_, Some(Json::Null), _) => Some("permissions:null"),
        (_, _, None) => Some("allow"),
        (_, _, Some(Json::Null)) => Some("allow:null"),
        _ if !held.is_empty() || allow.is_empty() => previous,
        _ => None,
    };
    let mut tracked = item.clone();
    if let Some(key) = created {
        tracked.set("created", Json::str(key));
    }
    let blank = if permissions.is_none() {
        text.as_deref()
    } else {
        record.and_then(|r| r.get("blank")).and_then(Json::as_str)
    }
    .filter(|s| created == Some("permissions") && s.trim_matches(js_space).is_empty());
    if let Some(original) = blank {
        tracked.set("blank", Json::str(original));
    }
    let cleanup = mode == AgyRules::Undo
        && created.is_some()
        && matches!(list, Some(Json::Arr(entries)) if entries.is_empty());
    let empty =
        cleanup || (removed.len() == allow.len() && !removed.is_empty() && added.is_empty());
    let remove_file = empty
        && created == Some("file")
        && text.as_ref().is_some_and(|original| {
            let rules = Json::Arr(allow.to_vec()).compact();
            original == &format!("{{\"permissions\":{{\"allow\":{rules}}}}}\n")
        });
    let keep_file = mode == AgyRules::Undo
        && text.is_some()
        && previous == Some("file")
        && !remove_file
        && owned.is_empty();
    let duplicates: Vec<Json> = next
        .iter()
        .copied()
        .filter(|rule| removed.iter().any(|old| old == *rule))
        .map(Json::str)
        .collect();
    let content = (!removed.is_empty() || !added.is_empty() || cleanup).then(|| {
        let source = text
            .as_deref()
            .filter(|s| !s.trim_matches(js_space).is_empty());
        let edited = edit_field(source.unwrap_or("{}\n"), "permissions", |object| {
            if empty
                && matches!(created, Some("file" | "permissions" | "permissions:null"))
                && permissions.is_some_and(|p| p.entries().len() == 1)
            {
                return (created == Some("permissions:null")).then(|| "null".to_owned());
            }
            Some(edit_field(object.unwrap_or("{}"), "allow", |array| {
                if empty && created.is_some() {
                    return (created == Some("allow:null")).then(|| "null".to_owned());
                }
                Some(edit_parts(array.unwrap_or("[]"), |entries| {
                    let mut flags = keep.iter();
                    entries.retain(|_| flags.next().copied().unwrap_or(true));
                    entries.extend(added.iter().map(|rule| Json::str(rule.as_str()).compact()));
                }))
            }))
        });
        if empty
            && edited == "{}\n"
            && let Some(original) = blank
        {
            return original.to_owned();
        }
        edited
    });
    let gone = ours.len() - held.len();
    let after = owning(&tracked, &owned);
    let before = (!added.is_empty() || !duplicates.is_empty()).then(|| {
        if !duplicates.is_empty() {
            tracked.set("retained", Json::Arr(duplicates));
        }
        held.extend(added.iter().cloned());
        owning(&tracked, &held)
    });
    Ok(AgyEdit {
        content,
        remove_file,
        keep_file,
        removed,
        stray: stray_agy_rules(next),
        added,
        gone,
        kept,
        before,
        after,
    })
}

pub fn plan_agy_rules(plan: &mut Plan, ctx: &Ctx, mode: AgyRules) {
    let file = agy_settings_file(&ctx.env);
    let item = added_item("agy", "rules", &file);
    if mode == AgyRules::Prune
        && !ctx.added.iter().any(|other| same_item(other, &item))
        && !exists(&file)
    {
        return;
    }
    // a harness setup did not find is no reason to fail
    let report = |plan: &mut Plan, text: String| {
        if mode == AgyRules::Prune {
            plan.note("agy", text);
        } else {
            plan.problem("agy", text);
        }
    };
    if let Some(blocked) = link_problem(&file, false) {
        report(plan, format!("permissions: skipped, {blocked}"));
        return;
    }
    let planned = match agy_edit(&item, &ctx.added, mode) {
        Ok(planned) => planned,
        Err(error) => {
            let issue = format!("permissions: {}", unreadable_agy(&file, &error));
            if mode == AgyRules::Prune {
                plan.note("agy", format!("! {issue}"));
            } else {
                plan.problem("agy", issue);
            }
            return;
        }
    };
    let AgyEdit {
        content,
        removed,
        added,
        gone,
        stray,
        kept,
        keep_file,
        after,
        ..
    } = planned;
    if mode != AgyRules::Undo && !removed.is_empty() {
        plan.agy_removals.clone_from(&removed);
        if !plan.from_up {
            for rule in &removed {
                plan.note(
                    "agy",
                    format!("! permissions: will remove {rule} from {file}"),
                );
            }
        }
    }
    if keep_file {
        plan.note(
            "agy",
            format!("permissions: keeps {file} because it changed after setup created it"),
        );
    }
    if kept > 0 {
        plan.note(
            "agy",
            format!(
                "permissions: keeps {kept} relay tool rule{} in {file} that setup did not add",
                if kept == 1 { "" } else { "s" }
            ),
        );
    }
    let spawn = spawn_rules(stray.iter().map(String::as_str));
    let extra: Vec<_> = stray.into_iter().filter(|r| !spawn.contains(r)).collect();
    if !extra.is_empty() {
        plan.note(
            "agy",
            format!("permissions: keeps {} in {file}", extra.join(" ")),
        );
    }
    if !spawn.is_empty() {
        plan.warn(
            "agy",
            format!(
                "permissions: {file} allows {}",
                spawn_warning(
                    &spawn,
                    ", which setup has no record of adding: remove what you did not add yourself"
                )
            ),
        );
    }
    if plan.defer_agy() {
        return;
    }
    if content.is_none() && mode == AgyRules::Write {
        plan.note(
            "agy",
            format!(
                "permissions: {} relay tool rules already in {file}",
                agy_rules().len()
            ),
        );
    }
    if content.is_none() && gone == 0 {
        return;
    }
    let mut lines = Vec::new();
    if content.is_none() {
        lines.push(format!(
            "forget {gone} rules setup added to {file} that are gone"
        ));
    }
    if !added.is_empty() {
        lines.push(format!(
            "add {} permissions.allow rules to {file} (headless agy denies MCP tools without them)",
            added.len()
        ));
        lines.push(added.join(" "));
    }
    if !removed.is_empty() {
        lines.push(format!(
            "remove {} permissions.allow rule{}{}{}",
            removed.len(),
            if removed.len() == 1 { "" } else { "s" },
            if added.is_empty() {
                format!(" from {file}")
            } else {
                String::new()
            },
            if mode == AgyRules::Undo {
                ""
            } else {
                " that setup added and no longer writes"
            }
        ));
        if mode == AgyRules::Undo {
            lines.push(removed.join(" "));
        }
    }
    if lines.is_empty() {
        lines.push(format!(
            "remove the empty permissions.allow setup created in {file}"
        ));
    }
    let change = Rc::new(RefCell::new(after));
    let apply: Apply = {
        let (file, env, change) = (file.clone(), ctx.env.clone(), change.clone());
        let now_s = ctx.now_s;
        Box::new(move || {
            let applied = agy_edit(&item, &read_manifest(&env)?, mode)?;
            if mode != AgyRules::Undo && applied.removed != removed {
                return Err(format!(
                    "the agy rules to remove changed after planning. Rerun {CLI_NAME} setup"
                ));
            }
            *change.borrow_mut() = applied.after;
            let Some(content) = applied.content else {
                return Ok(None);
            };
            // Until the settings rename succeeds, the manifest must cover both additions and removals.
            if let Some(before) = applied.before {
                write_manifest(&env, now_s, &before)?;
            }
            if applied.remove_file {
                return remove_with_backup(&resolved(&file)?, now_s);
            }
            write_file(&file, &content, now_s, WriteOptions::default())
        })
    };
    let manifest: Change = Rc::new(move |added| change.borrow()(added));
    plan.add(Step {
        harness: "agy",
        label: "permissions",
        file,
        plan: lines,
        after_write: Vec::new(),
        apply,
        manifest: Some(manifest),
        landed: None,
    });
}

/// whether a hooks file holds stops while messages are unread
fn holds_stops(kind: &str, target: &str, launch: &HookLaunch) -> bool {
    let held = || -> Option<bool> {
        let file = resolved(target).ok()?;
        if !exists(&file) {
            return Some(false);
        }
        let text = read_text(&file).ok()?;
        if kind == "opencode" {
            return Some(text.contains("const BLOCK_STOP = true"));
        }
        if kind == "kimi" {
            let hooks = Json::Arr(kimi_hooks(&text).ok()?);
            return Some(
                hooks
                    .compact()
                    .contains(&format!(" hook {kind} {BLOCK_STOP}")),
            );
        }
        let config = Json::parse(text.as_bytes()).filter(is_object)?;
        Some(match kind {
            "codex" => codex_hooks::commands(&config, &launcher_prefixes(launch))
                .ok()?
                .iter()
                .any(|command| command.contains(&format!(" hook codex {BLOCK_STOP}"))),
            "muse" => config.compact().contains(BLOCK_STOP),
            "agy" => config
                .get(AGY_HOOK_SET)
                .map_or_else(|| "null".to_owned(), Json::compact)
                .contains(BLOCK_STOP),
            _ => config
                .get("hooks")
                .map_or_else(|| "null".to_owned(), Json::compact)
                .contains(&format!(" hook {kind} {BLOCK_STOP}")),
        })
    };
    held().unwrap_or(false)
}

/// whether a hooks file already has hooks of ours, whatever their version
fn has_hooks(kind: &str, target: &str, launch: &HookLaunch) -> bool {
    let has = || -> Option<bool> {
        let file = resolved(target).ok()?;
        if !exists(&file) {
            return Some(false);
        }
        Some(match kind {
            "opencode" | "muse" => true,
            "kimi" => {
                let prefixes = launcher_prefixes(launch);
                let mut found = false;
                for rule in kimi_hooks(&read_text(&file).ok()?).ok()? {
                    found = found || mine(&rule, &prefixes).ok()?;
                }
                found
            }
            "agy" => read_json(&file)
                .ok()?
                .is_some_and(|c| c.get(AGY_HOOK_SET).is_some()),
            "codex" => {
                let config = read_json(&file).ok().flatten()?;
                let commands = codex_hooks::commands(&config, &launcher_prefixes(launch)).ok()?;
                !commands.is_empty()
            }
            _ => has_our_hooks(&file, &launcher_prefixes(launch)),
        })
    };
    has().unwrap_or(false)
}

/// identifies plugin files that setup may remove
const OPENCODE_MARK: &str = "// scp:";

fn sha256(text: &str) -> String {
    let digest = Sha256::digest(text.as_bytes());
    let hex: String = digest.iter().map(|byte| format!("{byte:02x}")).collect();
    format!("sha256:{hex}")
}

/// Muse's record of the scp plugin, from its installed.json: None when there is none, an error when the file cannot say
fn muse_installed(env: &Env) -> Result<Option<Json>, String> {
    let Some(config) = read_json(&muse_installed_file(env))? else {
        return Ok(None);
    };
    Ok(config
        .get("plugins")
        .filter(|plugins| is_object(plugins))
        .and_then(|plugins| plugins.get(SERVER))
        .filter(|record| is_object(record))
        .cloned())
}

fn installed_from(record: Option<&Json>) -> Option<String> {
    let source = record?.get("source").filter(|source| is_object(source))?;
    Some(crate::fleet::view::text(source.get("path")))
}

/// whether two paths name the same file, so Muse's canonical /private/tmp matches /tmp
pub fn same_path(a: Option<&str>, b: &str) -> bool {
    let Some(a) = a else {
        return false;
    };
    a == b
        || matches!(
            (std::fs::canonicalize(a), std::fs::canonicalize(b)),
            (Ok(one), Ok(other)) if one == other
        )
}

/// whether Muse still holds some of the scp plugin's hooks for review: a headless muse exec runs none of those
fn muse_review_needed(cli: &str, env: &Env) -> bool {
    let argv: Vec<String> = [cli, "plugins", "inspect", SERVER, "--json"]
        .iter()
        .map(|w| (*w).to_owned())
        .collect();
    let RunResult { output, .. } = run_command(&argv, env, None);
    Json::parse(output.as_bytes())
        .and_then(|report| report.get("runtime_capabilities").cloned())
        .is_some_and(|caps| {
            caps.items().iter().any(|cap| {
                is_object(cap) && cap.get("status").and_then(Json::as_str) == Some("review_needed")
            })
        })
}

pub fn plugin_dir(manifest: &str) -> String {
    dirname(&dirname(manifest))
}

fn hook_message(error: &HookError) -> String {
    error.message().to_owned()
}

fn hooked(harness: &str) -> Option<&'static str> {
    HOOKED.iter().find(|kind| **kind == harness).copied()
}

enum CodexAction {
    Install { block_stop: bool, held: String },
    Undo(Change),
}

fn plan_codex_hooks(plan: &mut Plan, file: &str, ctx: &Ctx, action: CodexAction) {
    let harness = "codex";
    let block_stop = match &action {
        CodexAction::Install { block_stop, .. } => Some(*block_stop),
        CodexAction::Undo(_) => None,
    };
    let (snapshot, mut report) = match codex_hooks::read_setup(file, block_stop, &ctx.launch()) {
        Ok(result) => result,
        Err(error) => {
            plan.problem(
                harness,
                format!("hooks: skipped, {file} is unreadable ({})", error.message()),
            );
            return;
        }
    };
    let manual = report.manual();
    let mut details = Vec::new();
    for line in report.lines {
        if line.manual {
            plan.warn(harness, format!("hooks: {file}: {}", line.text));
        } else {
            details.push(line.text);
        }
    }
    let (head, manifest) = match action {
        CodexAction::Install { held, .. } => {
            if report.replacement.is_none() {
                if !manual {
                    plan.note(harness, format!("hooks: up to date in {file}{held}"));
                }
                return;
            }
            let record = (!report.had_hooks).then(|| remember(added_item(harness, "hooks", file)));
            (
                format!("merge the {CLI_NAME} hooks into {file}{held}"),
                record,
            )
        }
        CodexAction::Undo(forget) => {
            let head = if report.replacement.is_some() {
                format!("remove the {CLI_NAME} hooks from {file}")
            } else if manual {
                return;
            } else if snapshot.original.is_none() {
                format!("forget {file}, which is gone")
            } else {
                format!("forget {file}, which has no {CLI_NAME} hooks left")
            };
            (head, (!manual).then_some(forget))
        }
    };
    let mut lines = vec![head];
    lines.extend(details);
    if !report.review.is_empty() && hooks_disabled(file) {
        report.review.clear();
    }
    lines.extend(report.review.iter().cloned());
    plan.codex_review = !report.review.is_empty();
    let file = file.to_owned();
    let now_s = ctx.now_s;
    plan.add(Step {
        harness,
        label: "hooks",
        file: file.clone(),
        plan: lines,
        after_write: report.review.into_iter().take(1).collect(),
        apply: Box::new(move || {
            snapshot.check(&file, &resolved(&file)?, "setup")?;
            match &report.replacement {
                Some(next) => write_file(&file, next, now_s, hook_write()),
                None => Ok(None),
            }
        }),
        manifest,
        landed: None,
    });
}

pub fn plan_hooks(plan: &mut Plan, harness: &'static str, ctx: &Ctx) -> Result<(), String> {
    let (env, cwd, now_s) = (&ctx.env, ctx.cwd.as_str(), ctx.now_s);
    let kind = if harness == "grok" {
        if ctx.found.contains_key("claude") {
            plan.note(
                harness,
                "hooks: Grok runs the Claude Code hooks from ~/.claude/settings.json and labels them grok",
            );
            return Ok(());
        }
        "claude"
    } else {
        match hooked(harness) {
            Some(kind) => kind,
            None => return Ok(()),
        }
    };
    let file = hooks_target(kind, "user", env, cwd);
    let launch = HookLaunch {
        launcher: ctx
            .hook_launch
            .clone()
            .filter(|_| kind == "claude" || kind == "codex"),
        native: ctx.native.clone(),
    };
    let had = holds_stops(kind, &file, &launch);
    let block_stop = ctx.block_stop || had;
    plan.hooks.insert(
        harness,
        HookTarget {
            kind,
            file: file.clone(),
            block_stop,
            launch: launch.clone(),
        },
    );
    if kind == "claude" || kind == "codex" {
        let others = if kind == "claude" {
            vec![
                hooks_target("claude", "local", env, cwd),
                hooks_target("claude", "project", env, cwd),
            ]
        } else {
            vec![hooks_target("codex", "project", env, cwd)]
        };
        for (at, other) in others.iter().enumerate() {
            if !others[..at].contains(other) && *other != file && has_hooks(kind, other, &launch) {
                plan.note(
                    harness,
                    format!(
                        "hooks: warning, {other} already runs the {CLI_NAME} hooks: in that project every event reports twice; remove them there"
                    ),
                );
            }
        }
    }
    if let Some(blocked) = link_problem(&file, false) {
        plan.problem(harness, format!("hooks: skipped, {blocked}"));
        return Ok(());
    }
    for client in gone_clients(kind, &resolved(&file)?) {
        plan.note(harness, format!("hooks: {}", gone_client_line(&client)));
    }
    let held = if had && !ctx.block_stop {
        format!(" (it keeps {BLOCK_STOP}, which the file has)")
    } else if ctx.block_stop && !had {
        format!(", with {BLOCK_STOP}")
    } else {
        String::new()
    };
    if kind == "codex" {
        plan_codex_hooks(plan, &file, ctx, CodexAction::Install { block_stop, held });
        return Ok(());
    }
    let content = match desired_hooks(kind, &file, block_stop, &launch) {
        Ok(content) => content,
        Err(error) => {
            plan.problem(
                harness,
                format!("hooks: skipped, {file} is unreadable ({})", error.message()),
            );
            return Ok(());
        }
    };
    let item = install_item(
        ctx,
        added_item(harness, "hooks", &file),
        has_hooks(kind, &file, &ctx.launch()),
    );
    if kind == "muse" {
        let dir = plugin_dir(&file);
        let record = muse_installed(env).ok().flatten();
        let from = installed_from(record.as_ref());
        let current = match &content {
            Some(content) => content.clone(),
            None => read_text(&resolved(&file)?)?,
        };
        let disabled = record
            .as_ref()
            .is_some_and(|r| r.get("enabled") == Some(&Json::Bool(false)));
        let install = content.is_some()
            || !same_path(from.as_deref(), &dir)
            || record
                .as_ref()
                .and_then(|r| r.get("manifest_sha256"))
                .and_then(Json::as_str)
                != Some(sha256(&current).as_str());
        let cli = ctx.found["muse"].clone();
        let review = install || muse_review_needed(&cli, env);
        if !install && !disabled && !review {
            plan.note(harness, format!("hooks: up to date in {file}{held}"));
            return Ok(());
        }
        let command = |words: &[&str]| -> Vec<String> {
            std::iter::once(cli.clone())
                .chain(words.iter().map(|w| (*w).to_owned()))
                .collect()
        };
        let mut commands = Vec::new();
        if install {
            commands.push(command(&["plugins", "install", &dir, "--scope", "user"]));
        }
        if disabled {
            commands.push(command(&["plugins", "enable", SERVER]));
        }
        if review {
            commands.push(command(&["plugins", "approve", SERVER]));
        }
        let head = if install {
            let replacing = match &from {
                Some(from) if !same_path(Some(from), &dir) => {
                    format!(", replacing the scp plugin installed from {from}")
                }
                _ => String::new(),
            };
            format!(
                "{} the {CLI_NAME} plugin {file}{held}{replacing}{}",
                if content.is_some() {
                    "write"
                } else {
                    "install"
                },
                if disabled {
                    ", and enable it, which Muse has disabled"
                } else {
                    ""
                }
            )
        } else if disabled {
            format!("enable the {CLI_NAME} plugin {file}, which Muse has disabled")
        } else {
            format!(
                "approve the hooks of the {CLI_NAME} plugin {file}, which Muse holds for review"
            )
        };
        let mut lines = vec![head];
        lines.extend(commands.iter().map(|argv| shown(argv)));
        if review {
            lines.push(
                "approves its hooks: a headless muse exec runs no hook Muse holds for review"
                    .into(),
            );
        }
        let (target, run_env) = (file.clone(), env.clone());
        let landed_file = file.clone();
        plan.add(Step {
            harness,
            label: "hooks",
            file: file.clone(),
            plan: lines,
            after_write: Vec::new(),
            apply: Box::new(move || {
                let next = if install {
                    desired_hooks(kind, &target, block_stop, &launch)
                        .map_err(|error| hook_message(&error))?
                } else {
                    None
                };
                let saved = match next {
                    Some(next) => write_file(&target, &next, now_s, hook_write())?,
                    None => None,
                };
                for argv in &commands {
                    let result = run_command(argv, &run_env, None);
                    if result.code != 0 {
                        return Err(format!(
                            "muse plugins {} exited {}: {}",
                            argv[2],
                            result.code,
                            last_line(&result.output)
                        ));
                    }
                }
                Ok(saved)
            }),
            manifest: item.map(remember),
            landed: Some(Box::new(move || {
                resolved(&landed_file)
                    .is_ok_and(|path| exists(&path))
                    .then(|| "the plugin it wrote".to_owned())
            })),
        });
        return Ok(());
    }
    if content.as_deref().is_none_or(str::is_empty) {
        plan.note(harness, format!("hooks: up to date in {file}{held}"));
        return Ok(());
    }
    let what = if kind == "opencode" {
        format!("write the {CLI_NAME} plugin {file}")
    } else {
        format!("merge the {CLI_NAME} hooks into {file}")
    };
    let why = if harness == "grok" {
        " (Grok runs the Claude Code hooks; claude is not installed)"
    } else {
        ""
    };
    let target = file.clone();
    let (apply, manifest) = file_install(
        item,
        Some(launch.clone()),
        Box::new(move || {
            match desired_hooks(kind, &target, block_stop, &launch)
                .map_err(|error| hook_message(&error))?
            {
                Some(next) => write_file(&target, &next, now_s, hook_write()),
                None => Ok(None),
            }
        }),
    );
    plan.add(Step {
        harness,
        label: "hooks",
        file,
        plan: vec![format!("{what}{why}{held}")],
        after_write: Vec::new(),
        apply,
        manifest,
        landed: None,
    });
    Ok(())
}

fn hook_write() -> WriteOptions {
    WriteOptions {
        mode: 0o644,
        ..WriteOptions::default()
    }
}

pub fn plan_unhooks(plan: &mut Plan, harness: &'static str, ctx: &Ctx) -> Result<(), String> {
    let kind = if harness == "grok" {
        "claude"
    } else {
        match hooked(harness) {
            Some(kind) => kind,
            None => return Ok(()),
        }
    };
    let file = hooks_target(kind, "user", &ctx.env, &ctx.cwd);
    let items: Vec<Json> = ctx
        .added
        .iter()
        .filter(|item| {
            let owner = item_harness(item);
            item_kind(item) == "hooks"
                && if kind == "claude" {
                    owner == "claude" || owner == "grok"
                } else {
                    owner == harness
                }
        })
        .cloned()
        .collect();
    if harness == "grok" && !items.is_empty() {
        if ctx.wanted.contains(&"claude") {
            return Ok(());
        }
        if ctx.found.contains_key("claude") {
            plan.note(
                harness,
                format!(
                    "hooks: keeps the hooks in {file}, which Claude Code runs too; undo them with --harness claude"
                ),
            );
            return Ok(());
        }
    }
    if items.is_empty() {
        if harness != "grok" && has_hooks(kind, &file, &ctx.launch()) {
            plan.note(
                harness,
                format!("hooks: keeps the hooks in {file}, which setup did not add"),
            );
        }
        return Ok(());
    }
    let mut paths: Vec<&str> = Vec::new();
    for item in &items {
        if !paths.contains(&item_file(item)) {
            paths.push(item_file(item));
        }
    }
    for path in paths {
        let of_path: Vec<Json> = items
            .iter()
            .filter(|item| item_file(item) == path)
            .cloned()
            .collect();
        plan_unhook(plan, harness, kind, path, of_path, ctx)?;
    }
    Ok(())
}

fn plan_unhook(
    plan: &mut Plan,
    harness: &'static str,
    kind: &'static str,
    file: &str,
    items: Vec<Json>,
    ctx: &Ctx,
) -> Result<(), String> {
    let now_s = ctx.now_s;
    let target = match resolved(file) {
        Ok(target) => target,
        Err(error) => {
            plan.problem(harness, format!("hooks: skipped, {error}"));
            return Ok(());
        }
    };
    let created = items
        .iter()
        .any(|item| item.get("created").and_then(Json::as_str) == Some("file"));
    let forgotten: Change = Rc::new(move |added| {
        added
            .into_iter()
            .filter(|other| !items.iter().any(|item| same_item(item, other)))
            .collect()
    });
    if kind == "codex" {
        plan_codex_hooks(plan, file, ctx, CodexAction::Undo(forgotten));
        return Ok(());
    }
    let gone = |lines: Vec<String>, forgotten: &Change| Step {
        harness,
        label: "hooks",
        file: file.to_owned(),
        plan: lines,
        after_write: Vec::new(),
        apply: no_action(),
        manifest: Some(forgotten.clone()),
        landed: None,
    };
    let is_gone = format!("forget {file}, which is gone");
    let remove_file = |target: &str| -> Apply {
        let target = target.to_owned();
        Box::new(move || remove_with_backup(&target, now_s))
    };
    if kind == "muse" {
        let cli = ctx.found.get("muse").cloned();
        let record = match muse_installed(&ctx.env) {
            Ok(record) => record,
            Err(error) => {
                plan.problem(
                    harness,
                    format!(
                        "hooks: skipped, {} is unreadable ({error})",
                        muse_installed_file(&ctx.env)
                    ),
                );
                return Ok(());
            }
        };
        let installed = same_path(
            installed_from(record.as_ref()).as_deref(),
            &plugin_dir(file),
        );
        if !exists(&target) && !installed {
            plan.add(gone(vec![is_gone], &forgotten));
            return Ok(());
        }
        let remove = match (installed, cli) {
            (true, None) => {
                plan.problem(
                    harness,
                    "hooks: Muse still has the scp plugin, and muse is not installed to remove it",
                );
                return Ok(());
            }
            (true, Some(cli)) => Some(vec![
                cli,
                "plugins".to_owned(),
                "remove".to_owned(),
                SERVER.to_owned(),
            ]),
            (false, _) => None,
        };
        let mut lines = vec![format!("remove the {CLI_NAME} plugin {file}")];
        lines.extend(remove.iter().map(|argv| shown(argv)));
        let (env, delete, path) = (ctx.env.clone(), remove_file(&target), target.clone());
        plan.add(Step {
            harness,
            label: "hooks",
            file: file.to_owned(),
            plan: lines,
            after_write: Vec::new(),
            apply: Box::new(move || {
                if let Some(argv) = &remove {
                    let result = run_command(argv, &env, None);
                    if result.code != 0 {
                        return Err(format!(
                            "muse plugins remove exited {}: {}",
                            result.code,
                            last_line(&result.output)
                        ));
                    }
                }
                if !exists(&path) {
                    return Ok(None);
                }
                delete()
            }),
            manifest: Some(forgotten),
            landed: None,
        });
        return Ok(());
    }
    if !exists(&target) {
        plan.add(gone(vec![is_gone], &forgotten));
        return Ok(());
    }
    if kind == "opencode" {
        let text = match read_text(&target) {
            Ok(text) => text,
            Err(error) => {
                plan.problem(
                    harness,
                    format!("hooks: skipped, {file} is unreadable ({error})"),
                );
                return Ok(());
            }
        };
        let plugin = text.starts_with(OPENCODE_MARK)
            && text.split(line_end).any(|line| {
                line == "const BLOCK_STOP = true" || line == "const BLOCK_STOP = false"
            });
        if !plugin {
            plan.note(
                harness,
                format!("hooks: {file} is not a {CLI_NAME} plugin any more; left in place"),
            );
            return Ok(());
        }
        plan.add(Step {
            harness,
            label: "hooks",
            file: file.to_owned(),
            plan: vec![format!("remove the plugin file {file}")],
            after_write: Vec::new(),
            apply: remove_file(&target),
            manifest: Some(forgotten),
            landed: None,
        });
        return Ok(());
    }
    let prefixes = launcher_prefixes(&ctx.launch());
    if kind == "kimi" {
        let cut = {
            let (target, prefixes) = (target.clone(), prefixes.clone());
            move || kimi_hooks_toml(Some(&read_text(&target)?), &[], &prefixes)
        };
        let (text, found) = match cut() {
            Ok(result) => result,
            Err(error) => {
                plan.problem(
                    harness,
                    format!("hooks: skipped, {file} is unreadable ({error})"),
                );
                return Ok(());
            }
        };
        let remove = created && text.trim_matches(js_space).is_empty();
        if found == 0 && !remove {
            plan.add(gone(
                vec![format!("forget {file}, which has no {CLI_NAME} hooks left")],
                &forgotten,
            ));
            return Ok(());
        }
        let path = file.to_owned();
        plan.add(Step {
            harness,
            label: "hooks",
            file: file.to_owned(),
            plan: vec![if remove {
                format!("remove the file setup created at {file}")
            } else {
                format!("remove the {CLI_NAME} hooks from {file}")
            }],
            after_write: Vec::new(),
            apply: Box::new(move || {
                let (text, removed) = cut()?;
                if created && text.trim_matches(js_space).is_empty() {
                    return remove_with_backup(&target, now_s);
                }
                if removed == 0 {
                    return Ok(None);
                }
                write_file(&path, &text, now_s, WriteOptions::default())
            }),
            manifest: Some(forgotten),
            landed: None,
        });
        return Ok(());
    }
    let edit: Edit = Rc::new(move |config: &Json| {
        if kind == "agy" {
            let Json::Obj(entries) = config else {
                return Ok(None);
            };
            if config.get(AGY_HOOK_SET).is_none() {
                return Ok(None);
            }
            return Ok(Some(Json::Obj(
                entries
                    .iter()
                    .filter(|(key, _)| key != AGY_HOOK_SET)
                    .cloned()
                    .collect(),
            )));
        }
        let Some(hooks) = config.get("hooks").filter(|hooks| is_object(hooks)) else {
            return Ok(None);
        };
        mergeable(config).map_err(|error| hook_message(&error))?;
        let merged = merge_hooks(config, &Json::Obj(Vec::new()), &prefixes)?;
        let same = merged.get("hooks").map(Json::compact) == Some(hooks.compact());
        Ok((!same).then_some(merged))
    });
    let apply = match json_edit(file, edit, now_s, None) {
        Ok(edit) => edit.map(|edit| edit.apply),
        Err(error) => {
            plan.problem(
                harness,
                format!("hooks: skipped, {file} is unreadable ({error})"),
            );
            return Ok(());
        }
    };
    plan.add(match apply {
        Some(apply) => Step {
            harness,
            label: "hooks",
            file: file.to_owned(),
            plan: vec![format!("remove the {CLI_NAME} hooks from {file}")],
            after_write: Vec::new(),
            apply,
            manifest: Some(forgotten),
            landed: None,
        },
        None => gone(
            vec![format!("forget {file}, which has no {CLI_NAME} hooks left")],
            &forgotten,
        ),
    });
    Ok(())
}

pub fn plan_unmount(plan: &mut Plan, harness: &'static str, ctx: &Ctx) {
    let now_s = ctx.now_s;
    let cli = ctx.found.get(harness).cloned();
    let item = ctx
        .added
        .iter()
        .find(|other| item_harness(other) == harness && item_kind(other) == "mcp")
        .cloned();
    let file = item.as_ref().map_or_else(
        || mcp_file(harness, &ctx.env),
        |item| item_file(item).to_owned(),
    );
    let entry = match mounted_entry(harness, &file) {
        Ok(entry) => entry,
        Err(error) => {
            plan.problem(
                harness,
                format!("mcp: skipped, {file} is unreadable ({error})"),
            );
            return;
        }
    };
    let Some(item) = item else {
        if entry.is_some() {
            plan.note(
                harness,
                format!("mcp: keeps the {SERVER} in {file}, which setup did not add"),
            );
        }
        return;
    };
    let created = harness == "kimi" && item.get("created").and_then(Json::as_str) == Some("file");
    let gone = || Step {
        harness,
        label: "mcp",
        file: file.clone(),
        plan: vec![format!("forget {SERVER} in {file}, which is gone")],
        after_write: Vec::new(),
        apply: no_action(),
        manifest: Some(forget(item.clone())),
        landed: None,
    };
    if entry.is_none() && !created {
        plan.add(gone());
        return;
    }
    let by_edit = FILE_MOUNTED.contains(&harness);
    if !by_edit && cli.is_none() {
        plan.problem(
            harness,
            format!(
                "mcp: {file} still mounts {SERVER}, and {harness} is not installed to remove it; remove it by hand"
            ),
        );
        return;
    }
    if let Some(cli) = cli.filter(|_| !by_edit) {
        let mut command = vec![cli, "mcp".to_owned(), "remove".to_owned()];
        if harness == "claude" || harness == "grok" {
            command.extend(["--scope".to_owned(), "user".to_owned()]);
        }
        command.push(SERVER.to_owned());
        let lines = vec![format!("remove {SERVER} from {file}"), shown(&command)];
        let (env, target) = (ctx.env.clone(), file.clone());
        plan.add(Step {
            harness,
            label: "mcp",
            file,
            plan: lines,
            after_write: Vec::new(),
            apply: Box::new(move || {
                run_editing(&target, now_s, &env, std::slice::from_ref(&command), &[])
            }),
            manifest: Some(forget(item)),
            landed: None,
        });
        return;
    }
    let key = if harness == "opencode" {
        "mcp"
    } else {
        "mcpServers"
    };
    let edit: Edit = Rc::new(move |config: &Json| {
        let Some(Json::Obj(servers)) = config.get(key) else {
            return Ok(None);
        };
        if !servers.iter().any(|(k, v)| k == SERVER && is_object(v)) {
            return Ok(None);
        }
        let mut next = config.clone();
        let rest = servers
            .iter()
            .filter(|(name, _)| name != SERVER)
            .cloned()
            .collect();
        next.set(key, Json::Obj(rest));
        Ok(Some(next))
    });
    let empty = created.then(|| Json::object(vec![("mcpServers", Json::Obj(Vec::new()))]));
    match json_edit(&file, edit, now_s, empty) {
        Ok(Some(edit)) => plan.add(Step {
            harness,
            label: "mcp",
            file: file.clone(),
            plan: vec![if edit.remove {
                format!("remove the file setup created at {file}")
            } else {
                format!("remove {key}.{SERVER} from {file}")
            }],
            after_write: Vec::new(),
            apply: edit.apply,
            manifest: Some(forget(item)),
            landed: None,
        }),
        Ok(None) => plan.add(gone()),
        Err(error) => plan.problem(harness, format!("mcp: skipped, {file}: {error}")),
    }
}

#[cfg(test)]
mod kimi_tests {
    use super::*;
    use crate::setup::files::make_temp_dir;
    use crate::setup::harness::setup_mount;
    use std::fs;

    fn scratch() -> (Ctx, String, String) {
        let prefix = std::env::temp_dir().join("setup-kimi-");
        let root = make_temp_dir(&prefix.to_string_lossy()).unwrap();
        let ctx = Ctx {
            env: Rc::new(Env::from([("HOME".to_owned(), root.clone())])),
            cwd: root,
            now_s: 1_800_000_000,
            found: HashMap::from([("kimi", "kimi".to_owned())]),
            added: Vec::new(),
            wanted: vec!["kimi"],
            block_stop: false,
            native: None,
            hook_launch: None,
        };
        let mcp = mcp_file("kimi", &ctx.env);
        let hooks = hooks_target("kimi", "user", &ctx.env, &ctx.cwd);
        fs::create_dir_all(dirname(&mcp)).unwrap();
        (ctx, mcp, hooks)
    }

    fn apply(ctx: &mut Ctx, plan: Plan) {
        assert_eq!(plan.problems, 0);
        for step in plan.steps {
            (step.apply)().unwrap();
            if let Some(change) = step.manifest {
                write_manifest(&ctx.env, ctx.now_s, &change).unwrap();
            }
        }
        ctx.added = read_manifest(&ctx.env).unwrap();
    }

    fn install_plan(ctx: &Ctx, bin: &str) -> Plan {
        let mount = setup_mount("kimi", &[bin.to_owned()], None, &ctx.env);
        let mut plan = Plan::default();
        plan_mount(&mut plan, "kimi", &mount, ctx).unwrap();
        plan_hooks(&mut plan, "kimi", ctx).unwrap();
        plan
    }

    fn install(ctx: &mut Ctx) {
        let plan = install_plan(ctx, "swarm");
        apply(ctx, plan);
    }

    fn undo(ctx: &Ctx) -> Plan {
        let mut plan = Plan::default();
        plan_unmount(&mut plan, "kimi", ctx);
        plan_unhooks(&mut plan, "kimi", ctx).unwrap();
        plan
    }

    const EMPTY: &str = r#"{"mcpServers":{}}"#;

    #[test]
    fn kimi_undo_removes_only_files_setup_created() {
        for existing in ["neither", "mcp", "hooks"] {
            let (mut ctx, mcp, hooks) = scratch();
            if existing == "mcp" {
                fs::write(&mcp, EMPTY).unwrap();
            }
            if existing == "hooks" {
                fs::write(&hooks, "").unwrap();
            }
            install(&mut ctx);
            install(&mut ctx);
            let plan = undo(&ctx);
            apply(&mut ctx, plan);
            assert!(ctx.added.is_empty());
            assert_eq!(exists(&mcp), existing == "mcp");
            assert_eq!(exists(&hooks), existing == "hooks");
            if existing == "mcp" {
                assert_eq!(read_json(&mcp).unwrap().unwrap().compact(), EMPTY);
            }
            if existing == "hooks" {
                assert_eq!(read_text(&hooks).unwrap(), "");
            }
            fs::remove_dir_all(ctx.cwd).unwrap();
        }
    }

    #[test]
    fn kimi_undo_removes_files_setup_recreated_after_deletion() {
        let (mut ctx, mcp, hooks) = scratch();
        fs::write(&mcp, EMPTY).unwrap();
        fs::write(&hooks, "").unwrap();
        install(&mut ctx);
        fs::remove_file(&mcp).unwrap();
        fs::remove_file(&hooks).unwrap();
        install(&mut ctx);
        assert_eq!(ctx.added.len(), 2);
        for item in &ctx.added {
            assert_eq!(item.get("created").and_then(Json::as_str), Some("file"));
        }
        let plan = undo(&ctx);
        apply(&mut ctx, plan);
        assert!(!exists(&mcp));
        assert!(!exists(&hooks));
        fs::remove_dir_all(ctx.cwd).unwrap();
    }

    #[test]
    fn kimi_undo_removes_files_setup_rewrote_after_a_fresh_install() {
        for overlap in [false, true] {
            let (mut ctx, mcp, hooks) = scratch();
            if !overlap {
                install(&mut ctx);
            }
            ctx.block_stop = true;
            let rewrite = install_plan(&ctx, "/new/swarm");
            if overlap {
                ctx.block_stop = false;
                install(&mut ctx);
            }
            apply(&mut ctx, rewrite);
            assert!(read_text(&mcp).unwrap().contains("/new/swarm"));
            assert!(read_text(&hooks).unwrap().contains(BLOCK_STOP));
            let plan = undo(&ctx);
            apply(&mut ctx, plan);
            assert!(!exists(&mcp));
            assert!(!exists(&hooks));
            fs::remove_dir_all(ctx.cwd).unwrap();
        }
    }

    #[test]
    fn kimi_undo_keeps_files_setup_created_when_the_user_edited_them_and_setup_ran_again() {
        let (mut ctx, mcp, hooks) = scratch();
        install(&mut ctx);
        let mut config = read_json(&mcp).unwrap().unwrap();
        let mut servers = config.get("mcpServers").unwrap().clone();
        servers.set("other", Json::object(vec![("command", Json::str("mine"))]));
        config.set("mcpServers", servers);
        fs::write(&mcp, config.compact()).unwrap();
        let user = "default_model = \"k\"\n";
        fs::write(&hooks, format!("{user}{}", read_text(&hooks).unwrap())).unwrap();

        ctx.block_stop = true;
        let rewrite = install_plan(&ctx, "/new/swarm");
        apply(&mut ctx, rewrite);
        assert!(read_text(&mcp).unwrap().contains("/new/swarm"));
        assert!(read_text(&hooks).unwrap().contains(BLOCK_STOP));
        assert_eq!(ctx.added.len(), 2);
        for file in [mcp.as_str(), hooks.as_str()] {
            let item = ctx.added.iter().find(|i| item_file(i) == file).unwrap();
            assert_eq!(item.get("created").and_then(Json::as_str), Some("file"));
        }

        let plan = undo(&ctx);
        apply(&mut ctx, plan);
        assert_eq!(
            read_json(&mcp).unwrap().unwrap().compact(),
            r#"{"mcpServers":{"other":{"command":"mine"}}}"#
        );
        assert_eq!(read_text(&hooks).unwrap(), user);
        fs::remove_dir_all(ctx.cwd).unwrap();
    }

    #[test]
    fn kimi_undo_keeps_files_the_user_replaced_after_setup_planned_a_rewrite() {
        let (mut ctx, mcp, hooks) = scratch();
        install(&mut ctx);
        ctx.block_stop = true;
        let rewrite = install_plan(&ctx, "/new/swarm");
        fs::write(&mcp, EMPTY).unwrap();
        fs::write(&hooks, "").unwrap();
        apply(&mut ctx, rewrite);
        assert!(read_text(&mcp).unwrap().contains("/new/swarm"));
        assert!(read_text(&hooks).unwrap().contains(BLOCK_STOP));
        let plan = undo(&ctx);
        apply(&mut ctx, plan);
        assert_eq!(read_json(&mcp).unwrap().unwrap().compact(), EMPTY);
        assert_eq!(read_text(&hooks).unwrap(), "");
        fs::remove_dir_all(ctx.cwd).unwrap();
    }

    #[test]
    fn kimi_undo_keeps_files_the_user_replaced_before_setup_ran_again() {
        let (mut ctx, mcp, hooks) = scratch();
        install(&mut ctx);
        fs::remove_file(&mcp).unwrap();
        fs::remove_file(&hooks).unwrap();
        fs::write(&mcp, EMPTY).unwrap();
        fs::write(&hooks, "").unwrap();
        install(&mut ctx);
        assert_eq!(ctx.added.len(), 2);
        for item in &ctx.added {
            assert!(item.get("created").is_none());
        }
        let plan = undo(&ctx);
        apply(&mut ctx, plan);
        assert_eq!(read_json(&mcp).unwrap().unwrap().compact(), EMPTY);
        assert_eq!(read_text(&hooks).unwrap(), "");
        fs::remove_dir_all(ctx.cwd).unwrap();
    }

    #[test]
    fn kimi_undo_keeps_edits_made_after_planning() {
        let (mut ctx, mcp, hooks) = scratch();
        install(&mut ctx);
        let plan = undo(&ctx);
        assert_eq!(plan.steps.len(), 2);
        for step in &plan.steps {
            assert_eq!(
                step.plan[0],
                format!("remove the file setup created at {}", step.file)
            );
        }
        let mut config = read_json(&mcp).unwrap().unwrap();
        config.set("keep", Json::Bool(true));
        fs::write(&mcp, config.compact()).unwrap();
        let user = "# keep me\n";
        fs::write(&hooks, format!("{user}{}", read_text(&hooks).unwrap())).unwrap();
        apply(&mut ctx, plan);
        assert_eq!(
            read_json(&mcp).unwrap().unwrap().compact(),
            r#"{"mcpServers":{},"keep":true}"#
        );
        assert_eq!(read_text(&hooks).unwrap(), user);
        fs::remove_dir_all(ctx.cwd).unwrap();
    }

    #[test]
    fn kimi_undo_removes_created_files_already_empty() {
        let (mut ctx, mcp, hooks) = scratch();
        install(&mut ctx);
        fs::write(&mcp, EMPTY).unwrap();
        fs::write(&hooks, " \r\n\t").unwrap();
        let plan = undo(&ctx);
        apply(&mut ctx, plan);
        assert!(!exists(&mcp));
        assert!(!exists(&hooks));
        fs::remove_dir_all(ctx.cwd).unwrap();
    }
}

#[cfg(test)]
mod agy_tests {
    use super::*;
    use crate::setup::files::make_temp_dir;
    use crate::setup::harness::write_manifest;
    use std::fs;

    fn scratch() -> (Ctx, String) {
        let root =
            make_temp_dir(&join(&[&std::env::temp_dir().to_string_lossy(), "agy-"])).unwrap();
        let ctx = Ctx {
            env: Rc::new(Env::from([("HOME".to_owned(), root.clone())])),
            cwd: root,
            now_s: 1_800_000_000,
            found: HashMap::new(),
            added: Vec::new(),
            wanted: vec!["agy"],
            block_stop: false,
            native: None,
            hook_launch: None,
        };
        let file = agy_settings_file(&ctx.env);
        fs::create_dir_all(dirname(&file)).unwrap();
        (ctx, file)
    }

    fn apply(ctx: &mut Ctx, mode: AgyRules) -> Result<(), String> {
        ctx.added = read_manifest(&ctx.env)?;
        let mut plan = Plan::default();
        plan_agy_rules(&mut plan, ctx, mode);
        for step in plan.steps {
            (step.apply)()?;
            if let Some(change) = step.manifest {
                write_manifest(&ctx.env, ctx.now_s, &change)?;
            }
        }
        Ok(())
    }

    #[test]
    fn agy_refuses_a_removal_that_was_not_in_the_plan() {
        let (mut ctx, file) = scratch();
        let item = added_item("agy", "rules", &file);
        let change = owning(&item, &["mcp(scp/relay_spawn)".to_owned()]);
        write_manifest(&ctx.env, ctx.now_s, &change).unwrap();
        ctx.added = read_manifest(&ctx.env).unwrap();
        let mut plan = Plan::default();
        plan_agy_rules(&mut plan, &ctx, AgyRules::Write);
        assert!(plan.agy_removals.is_empty());
        let original = r#"{"permissions":{"allow":["mcp(scp/relay_spawn)"]}}"#;
        fs::write(&file, original).unwrap();
        let error = (plan.steps[0].apply)().unwrap_err();
        assert!(error.contains("the agy rules to remove changed after planning"));
        assert_eq!(fs::read_to_string(&file).unwrap(), original);
        fs::remove_dir_all(ctx.cwd).unwrap();
    }

    #[test]
    fn agy_keeps_unrelated_rules_and_removes_the_last_owned_copy() {
        let (mut ctx, file) = scratch();
        let item = added_item("agy", "rules", &file);
        let spawn = "mcp(scp/relay_spawn)";
        let rules = [spawn, "command(git)", "mcp(other/x)", "mcp(scp/*)"].map(str::to_owned);
        write_manifest(&ctx.env, ctx.now_s, &owning(&item, &rules)).unwrap();
        let user = r#"{"permissions":{"allow":["mcp(scp/relay_spawn)","command(git)","mcp(other/x)","mcp(scp/*)"]}}"#;
        fs::write(&file, user.replace(']', &format!(",\"{spawn}\"]"))).unwrap();
        apply(&mut ctx, AgyRules::Write).unwrap();
        let record = read_manifest(&ctx.env).unwrap();
        assert_eq!(
            record[0].get("rules").unwrap().items().len(),
            agy_rules().len()
        );
        apply(&mut ctx, AgyRules::Undo).unwrap();
        assert_eq!(fs::read_to_string(&file).unwrap(), user);
        fs::remove_dir_all(ctx.cwd).unwrap();
    }

    #[test]
    fn agy_retry_does_not_remove_a_user_copy_twice() {
        let (mut ctx, file) = scratch();
        let item = added_item("agy", "rules", &file);
        let spawn = "mcp(scp/relay_spawn)";
        let rules = owning(&item, &[spawn.to_owned()]);
        write_manifest(&ctx.env, ctx.now_s, &rules).unwrap();
        let user = r#"{"permissions":{"allow":["mcp(scp/relay_spawn)"]}}"#;
        fs::write(&file, user.replace(']', &format!(",\"{spawn}\"]"))).unwrap();
        ctx.added = read_manifest(&ctx.env).unwrap();
        let mut plan = Plan::default();
        plan_agy_rules(&mut plan, &ctx, AgyRules::Prune);
        (plan.steps[0].apply)().unwrap();
        apply(&mut ctx, AgyRules::Prune).unwrap();
        assert_eq!(fs::read_to_string(&file).unwrap(), user);
        assert!(read_manifest(&ctx.env).unwrap().is_empty());
        fs::remove_dir_all(ctx.cwd).unwrap();
    }

    #[test]
    fn agy_records_additions_before_a_failed_write() {
        let (mut ctx, file) = scratch();
        let blocker = join(&[
            &dirname(&file),
            &format!(".settings.json.tmp-{}", std::process::id()),
        ]);
        fs::create_dir(&blocker).unwrap();
        assert!(apply(&mut ctx, AgyRules::Write).is_err());
        assert!(!exists(&file));
        let record = read_manifest(&ctx.env).unwrap();
        assert_eq!(
            record[0].get("rules").unwrap().items().len(),
            agy_rules().len()
        );
        fs::remove_dir(blocker).unwrap();
        apply(&mut ctx, AgyRules::Write).unwrap();
        assert!(exists(&file));
        fs::write(&file, "{\"permissions\":{\"allow\":[]}}\n").unwrap();
        apply(&mut ctx, AgyRules::Undo).unwrap();
        assert!(!exists(&file));
        fs::remove_dir_all(ctx.cwd).unwrap();
    }

    #[test]
    fn agy_prune_warns_on_unreadable_settings() {
        let (ctx, file) = scratch();
        for text in [r#"{"note":"\ud83d"}"#, "// comment\n{}", "\u{feff}{}", "{"] {
            fs::write(&file, text).unwrap();
            let mut plan = Plan::default();
            plan_agy_rules(&mut plan, &ctx, AgyRules::Prune);
            assert!(plan.steps.is_empty());
            assert!(plan.lines.iter().any(|(_, line)| {
                matches!(line, Line::Text(s) if s.starts_with('!') && s.contains("may still allow relay tools"))
            }));
        }
        fs::remove_dir_all(ctx.cwd).unwrap();
    }
}
