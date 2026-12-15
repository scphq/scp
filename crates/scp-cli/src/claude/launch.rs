//! `swarm claude`: Claude Code with the scp channel loaded, in the foreground, in the background (`claude --bg`) with an scp mount that
//! claims its name and grant, or attached to a background session.

use super::bg_cmd::backgrounded;
use super::bg_io::LAUNCHER_IDENTITY;
use super::bg_state::{bg_dir, private_dir};
use super::start::{
    CRITICAL_MEMORY_PCT, StartOutcome, memory_free_pct, memory_hint, signal_name, start_outcome,
};
use crate::args::Parsed;
use crate::fleet::json::Json;
use crate::fleet::mounts::{entry_argv, gone_command, mcp_file, mounted_entry};
use crate::fleet::view::text;
use crate::launch::attribute::{
    Attribution, Placement, attribute, attributed, options_before, under_text, validate_under,
};
use crate::launch::channel::Spool;
use crate::objectives::fleet::spawn_objective;
use crate::open::{block_on, errno_words, node_fs_error};
use crate::spawn::argv::{mcp_mount, mcp_words, mount_vars, pin_mode, which_on_path};
use crate::spawn::signals::Listener;
use crate::{Call, Done, Fail, route, term, usage};
use scp_core::address::valid_handle;
use scp_core::protocol::CLI_NAME;
use scp_mcp::client::CallError;
use scp_mcp::identity::{derive_handle, safe_cwd};
use scp_mcp::membership::manual_join;
use scp_mcp::ps::{Env, basename, join};
use std::io::{Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::process::ExitStatusExt;
use std::path::Path;
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::io::AsyncReadExt;

pub const CHANNEL_FLAGS: [&str; 2] = ["--dangerously-load-development-channels", "server:scp"];
/// where the shim finds the broker and its labels, passed on since a background session's environment is the daemon's
const SHIM_VARS: [&str; 3] = ["SCP_LABELS", "SCP_DIR", "XDG_STATE_HOME"];
/// the words of Claude Code's `swarm mcp` mount
const CLAUDE_MCP: [&str; 3] = ["--harness", "claude", "--channels"];
const CLAUDE_SESSION_ENV: [&str; 8] = [
    "CLAUDE_BG_SOURCE",
    "CLAUDE_CODE_SESSION_KIND",
    "CLAUDE_CODE_IS_COWORK",
    "CLAUDE_CODE_ENTRYPOINT",
    "CLAUDE_CODE_MESSAGING_SOCKET",
    "CLAUDE_CODE_MESSAGING_TOKEN",
    "CLAUDE_CODE_SESSION_ID",
    "CLAUDE_CODE_WORKSPACE_HOST_PATHS",
];
const CHANNELS_ENV: &str = "SCP_CHANNELS";
const AGENTS_TIMEOUT_MS: u64 = 15_000;
const AGENTS_MAX_BUFFER: usize = 1024 * 1024;

fn words(list: &[&str]) -> Vec<String> {
    list.iter().map(|w| (*w).to_owned()).collect()
}

fn set<'a>(env: &'a Env, key: &str) -> Option<&'a str> {
    env.get(key).map(String::as_str).filter(|v| !v.is_empty())
}

/// `swarm claude [--bg] [--name N | --as N] [--root] [--under ADDR] [--] [claude args...]`
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ClaudeArgv {
    pub name: Option<String>,
    pub bg: bool,
    pub root: bool,
    pub under: Option<String>,
    pub args: Vec<String>,
}

/// the handle, whether it runs in the background or as a root, and the arguments passed through to claude
pub fn claude_argv(argv: &[String]) -> Result<ClaudeArgv, Fail> {
    let mut parsed = ClaudeArgv::default();
    let mut i = 0;
    while let Some(arg) = argv.get(i) {
        if arg == "--bg" || arg == "--background" {
            parsed.bg = true;
            i += 1;
        } else if arg == "--under" || arg.starts_with("--under=") {
            let under = if arg == "--under" {
                i += 1;
                argv.get(i).cloned()
            } else {
                Some(arg["--under=".len()..].to_owned())
            };
            parsed.under = Some(under.ok_or_else(|| usage("--under takes an address"))?);
            i += 1;
        } else if arg == "--root" {
            parsed.root = true;
            i += 1;
        } else if arg == "--name" || arg == "--as" {
            let Some(name) = argv.get(i + 1) else {
                return Err(usage(format!("{CLI_NAME} claude {arg} takes a handle")));
            };
            parsed.name = Some(name.clone());
            i += 2;
        } else if arg.starts_with("--name=") || arg.starts_with("--as=") {
            parsed.name = Some(arg[arg.find('=').unwrap_or(0) + 1..].to_owned());
            i += 1;
        } else {
            break;
        }
    }
    if argv.get(i).is_some_and(|arg| arg == "--") {
        i += 1;
    }
    validate_under(parsed.under.as_deref(), parsed.root)?;
    if let Some(name) = parsed.name.take() {
        let name = scp_core::address::without_local(&name).to_owned();
        if !valid_handle(&name) {
            return Err(usage(format!(
                "--name {} is not a valid agent handle",
                crate::args::js_string(&name)
            )));
        }
        parsed.name = Some(name);
    }
    parsed.args = argv[i.min(argv.len())..].to_vec();
    if !parsed.bg {
        parsed.bg = options_before(&parsed.args)
            .iter()
            .any(|arg| arg == "--bg" || arg == "--background");
    }
    Ok(parsed)
}

/// `added` placed before any `--`, after the user's own arguments so a variadic option of ours never takes their prompt
fn before_dashes(args: &[String], added: Vec<String>) -> Vec<String> {
    let at = options_before(args).len();
    let mut out = args[..at].to_vec();
    out.extend(added);
    out.extend_from_slice(&args[at..]);
    out
}

/// claude's arguments with the scp channel and what SCP adds placed before any `--`
pub fn claude_launch_args(args: &[String], added: Vec<String>) -> Vec<String> {
    let loaded = format!("{}=server:scp", CHANNEL_FLAGS[0]);
    let has = options_before(args)
        .iter()
        .any(|arg| arg == "server:scp" || *arg == loaded);
    let mut all = if has {
        Vec::new()
    } else {
        words(&CHANNEL_FLAGS)
    };
    all.extend(added);
    before_dashes(args, all)
}

/// `vars` as an object: an array's items under their indexes, as spreading it gives them
fn as_object(vars: &Json) -> Json {
    match vars {
        Json::Arr(items) => Json::Obj(
            items
                .iter()
                .enumerate()
                .map(|(at, item)| (at.to_string(), item.clone()))
                .collect(),
        ),
        Json::Obj(_) => vars.clone(),
        _ => Json::Obj(Vec::new()),
    }
}

/// The scp server of a background session: the user's mount with `--channels`, else this CLI's (`launch`), with the name, parent
/// request and grant in its env, and the session a resume continues as `SCP_HARNESS_ORIGIN`. Unless SCP_NATIVE=0 it runs the native
/// `swarm mcp` directly, with the user's mount's words when it has `--channels`, as it does through Node when the mount's command is
/// gone. It has the mount's name, so it replaces the mount for that session; the grant is set even when empty, so one in the daemon's
/// environment never applies
pub fn bg_mount(env: &Env, name: Option<&str>, origin: Option<&str>, launch: &[String]) -> Json {
    let entry = mounted_entry("claude", &mcp_file("claude", env))
        .ok()
        .flatten();
    let mounted = entry
        .as_ref()
        .map(|entry| entry_argv("claude", entry))
        .unwrap_or_default();
    let channels = mounted.iter().any(|word| word == "--channels");
    let words_of = if channels {
        mcp_words(&mounted, &words(&CLAUDE_MCP))
    } else {
        words(&CLAUDE_MCP)
    };
    let fresh = mcp_mount(launch, &words_of, env);
    let repaired = channels && gone_command(&mounted[0]);
    let argv = if fresh.native || !channels || repaired {
        fresh.argv.clone()
    } else {
        mounted
    };
    let mut base = match entry.as_ref().and_then(|entry| entry.get("env")) {
        Some(vars @ (Json::Obj(_) | Json::Arr(_))) => as_object(vars),
        _ => Json::Obj(Vec::new()),
    };
    // the root mark is the launch's own, never one saved in the configured mount
    if let Json::Obj(entries) = &mut base {
        entries.retain(|(key, _)| key != "SCP_ROOT");
    }
    let mut vars = if fresh.native || repaired {
        mount_vars(&base, &fresh)
    } else {
        pin_mode(&base, env)
    };
    for key in SHIM_VARS {
        if let Some(value) = set(env, key) {
            vars.set(key, Json::str(value));
        }
    }
    if let Some(name) = name {
        vars.set("SCP_NAME", Json::str(name));
    }
    let given = |key: &str| Json::str(env.get(key).map_or("", String::as_str));
    vars.set("SCP_UNDER", given("SCP_UNDER"));
    vars.set("SCP_GRANT", given("SCP_GRANT"));
    // a grant that places a root (an operator's start grant) keeps the session as protected from cleanup as --root does
    if set(env, "SCP_ROOT") == Some("1") && set(env, "SCP_GRANT").is_some() {
        vars.set("SCP_ROOT", Json::str("1"));
    }
    if let Some(origin) = origin {
        vars.set("SCP_HARNESS_ORIGIN", Json::str(origin));
    }
    Json::object(vec![
        ("type", Json::str("stdio")),
        ("command", Json::str(argv[0].as_str())),
        (
            "args",
            Json::Arr(argv[1..].iter().map(|w| Json::str(w.as_str())).collect()),
        ),
        ("env", vars),
    ])
}

fn strict_hint() -> String {
    format!(
        "{CLI_NAME} claude: --strict-mcp-config without --mcp-config drops the scp mount, so messages cannot wake this session"
    )
}

/// whether claude will mount an MCP server named scp from somewhere this launcher cannot see: a config passed on the command line
fn external_mcp(args: &[String]) -> bool {
    args.iter()
        .any(|arg| arg == "--mcp-config" || arg.starts_with("--mcp-config="))
}

/// without --name, the line that asks the session to name itself, unless it does not join at start or the arguments set a system prompt
pub fn name_prompt(name: Option<&str>, args: &[String], env: &Env, cwd: &str) -> Vec<String> {
    let prompted = args
        .iter()
        .any(|arg| arg.starts_with("--system-prompt") || arg.starts_with("--append-system-prompt"));
    if name.is_some() || manual_join(env) || prompted {
        return Vec::new();
    }
    let handle =
        set(env, "SCP_NAME").map_or_else(|| derive_handle("claude-code", cwd), str::to_owned);
    vec![
        "--append-system-prompt".into(),
        format!(
            "You are on the SCP network as {handle}. Pick a short descriptive name for yourself with `{CLI_NAME} name <name>` when you know what you're working on."
        ),
    ]
}

/// `config.projects[cwd].mcpServers.scp` of Claude Code's user config, when it is an object (or array)
fn local_entry(file: &str, cwd: &str) -> Result<Option<Json>, ()> {
    if std::fs::metadata(file).is_err() {
        return Ok(None);
    }
    let bytes = std::fs::read(file).map_err(|_| ())?;
    let config = Json::parse(String::from_utf8_lossy(&bytes).as_bytes()).ok_or(())?;
    let local = config
        .get("projects")
        .and_then(|projects| projects.get(cwd))
        .and_then(|project| project.get("mcpServers"))
        .and_then(|servers| servers.get("scp"));
    Ok(local
        .filter(|entry| matches!(entry, Json::Obj(_) | Json::Arr(_)))
        .cloned())
}

/// why Claude Code's scp mount cannot wake this session, with the fix, else None; user, local and project scopes count
pub fn mount_hint(env: &Env, cwd: &str) -> Option<String> {
    let file = mcp_file("claude", env);
    let mut entries: Vec<Json> = Vec::new();
    let read = mounted_entry("claude", &file).and_then(|user| {
        entries.extend(user);
        local_entry(&file, cwd)
    });
    match read {
        Ok(local) => entries.extend(local),
        Err(()) => {
            return Some(format!(
                "{CLI_NAME} claude: {file} is unreadable, so the scp mount is unchecked; fix it or run {CLI_NAME} setup --write"
            ));
        }
    }
    let project = join(&[cwd, ".mcp.json"]);
    if std::fs::metadata(&project).is_ok()
        && let Ok(Some(entry)) = mounted_entry("claude", &project)
    {
        entries.push(entry);
    }
    if entries.is_empty() {
        return Some(format!(
            "{CLI_NAME} claude: Claude Code has no scp MCP mount, so messages cannot wake this session; run {CLI_NAME} setup --write"
        ));
    }
    let channels: Vec<&Json> = entries
        .iter()
        .filter(|entry| {
            entry_argv("claude", entry)
                .iter()
                .any(|w| w == "--channels")
        })
        .collect();
    if channels.is_empty() {
        return Some(format!(
            "{CLI_NAME} claude: the scp mount lacks --channels, so messages cannot wake this session; run {CLI_NAME} setup --write"
        ));
    }
    let gone = |entry: &&Json| {
        entry
            .get("command")
            .and_then(Json::as_str)
            .is_some_and(gone_command)
    };
    if channels.iter().all(gone) {
        return Some(format!(
            "{CLI_NAME} claude: the scp mount runs {}, which is gone (moved by an upgrade?); run {CLI_NAME} setup --write",
            text(channels[0].get("command"))
        ));
    }
    None
}

/// the short id `claude --bg` prints for a session: eight lowercase hex digits
fn short_id(text: &str) -> bool {
    text.len() == 8
        && text
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// a session id, any case
fn session_id(text: &str) -> bool {
    let parts: Vec<&str> = text.split('-').collect();
    parts.len() == 5
        && parts
            .iter()
            .zip([8, 4, 4, 4, 12])
            .all(|(part, len)| part.len() == len && part.bytes().all(|b| b.is_ascii_hexdigit()))
}

/// a short id or a session id typed in any case, in the lower case Claude Code lists it in; anything else as given
fn id_case(text: &str) -> String {
    if short_id(&text.to_ascii_lowercase()) || session_id(text) {
        text.to_ascii_lowercase()
    } else {
        text.to_owned()
    }
}

/// `bin args` as `spawnSync` runs it, with stdin closed and stderr dropped: its stdout whatever its exit, what it printed before the
/// timeout's SIGTERM, or the first `max` bytes once it printed more, which ends it too; and whether it exited successfully
fn stdout_of(
    bin: &str,
    args: &[&str],
    env: &Env,
    timeout_ms: u64,
    max: usize,
) -> Option<(String, bool)> {
    let mut child = std::process::Command::new(bin)
        .args(args)
        .env_clear()
        .envs(env)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let mut pipe = child.stdout.take()?;
    let kept = Arc::new(Mutex::new(Vec::new()));
    let (tx, ended) = std::sync::mpsc::channel();
    let shared = kept.clone();
    std::thread::spawn(move || {
        let mut chunk = [0u8; 65536];
        let mut over = false;
        while let Ok(n) = pipe.read(&mut chunk) {
            if n == 0 {
                break;
            }
            let mut out = shared
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let room = max.saturating_sub(out.len());
            out.extend_from_slice(&chunk[..n.min(room)]);
            if n > room {
                over = true;
                break;
            }
        }
        let _ = tx.send(over);
    });
    let deadline = Instant::now() + Duration::from_millis(timeout_ms);
    let over = ended
        .recv_timeout(deadline.saturating_duration_since(Instant::now()))
        .ok();
    let succeeded = loop {
        match child.try_wait() {
            Ok(None) if over == Some(true) || Instant::now() >= deadline => {
                // SAFETY: signals the child it started and has not reaped
                unsafe { libc::kill(child.id() as i32, libc::SIGTERM) };
                let _ = child.wait();
                break false;
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(2)),
            Ok(Some(status)) => break status.success(),
            Err(_) => break false,
        }
    };
    if over.is_none() {
        let _ = ended.recv_timeout(Duration::from_millis(100));
    }
    let out = kept.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    Some((String::from_utf8_lossy(&out).into_owned(), succeeded))
}

/// claude's live background sessions, from `claude agents --json`
fn live_agents(bin: &str, env: &Env) -> Vec<Json> {
    let Some((listed, _)) = stdout_of(
        bin,
        &["agents", "--json"],
        env,
        AGENTS_TIMEOUT_MS,
        AGENTS_MAX_BUFFER,
    ) else {
        return Vec::new();
    };
    match Json::parse(listed.as_bytes()) {
        Some(Json::Arr(agents)) => agents
            .into_iter()
            .filter(|agent| {
                agent.get("id").and_then(Json::as_str).is_some()
                    && agent.get("state").and_then(Json::as_str) != Some("failed")
            })
            .collect(),
        _ => Vec::new(),
    }
}

fn field<'a>(agent: &'a Json, key: &str) -> Option<&'a str> {
    agent.get(key).and_then(Json::as_str)
}

/// the short id Claude Code lists the background session `session` under, from `claude agents --json --all` run without the
/// launcher's identity, so that the caller's grant and root mark never reach it; Err when that listing did not exit successfully or
/// printed no JSON list
fn listed_short(bin: &str, env: &Env, session: &str) -> Result<Option<String>, String> {
    let listed = stdout_of(
        bin,
        &["agents", "--json", "--all"],
        &without(env, &LAUNCHER_IDENTITY),
        AGENTS_TIMEOUT_MS,
        AGENTS_MAX_BUFFER,
    );
    let parsed = listed
        .filter(|(_, succeeded)| *succeeded)
        .and_then(|(listed, _)| Json::parse(listed.as_bytes()));
    let Some(Json::Arr(agents)) = parsed else {
        return Err("claude agents --json --all failed or printed no JSON list".into());
    };
    let agent = agents
        .iter()
        .find(|agent| field(agent, "sessionId") == Some(session));
    Ok(agent
        .and_then(|agent| field(agent, "id"))
        .map(str::to_owned))
}

/// the name, grant, parent request and root mark the scp mount of the background session `--resume` names ran with, from
/// `<short id>.json`: a resumed session, or a fork of it under a new id, claims them again rather than the caller's. Anything longer
/// than a short id names a session only by its full id, given or as a `<id>.jsonl` transcript path, and its short id is the one
/// `short_of` looks up, never its first characters; with no record at all there is nothing to protect and no lookup is made. Err when
/// that lookup failed, or when the listing leaves out a full id whose first characters name a recorded mount, which may be that
/// session's
fn prior_mount(
    args: &[String],
    env: &Env,
    short_of: impl Fn(&str) -> Result<Option<String>, String>,
) -> Result<Option<[(&'static str, String); 4]>, String> {
    let Some(target) = resume_target(args) else {
        return Ok(None);
    };
    if short_id(&target) {
        return recorded_mount(env, &target);
    }
    let Some(session) = resumed_session(args).filter(|_| any_record(env)) else {
        return Ok(None);
    };
    if let Some(short) = short_of(&session)?.filter(|short| short_id(short)) {
        return recorded_mount(env, &short);
    }
    let prefix = &session[..8];
    match recorded_mount(env, prefix)? {
        Some(_) => Err(format!(
            "claude agents --json --all does not list {session}, and a background session recorded here as {prefix} may be it"
        )),
        None => Ok(None),
    }
}

/// whether a `<short id>.json` record exists, or may: a directory that cannot be listed counts
fn any_record(env: &Env) -> bool {
    match std::fs::read_dir(bg_dir(env)) {
        Ok(entries) => entries.flatten().any(|entry| {
            entry
                .file_name()
                .to_str()
                .and_then(|name| name.strip_suffix(".json"))
                .is_some_and(short_id)
        }),
        Err(error) => error.kind() != std::io::ErrorKind::NotFound,
    }
}

/// the scp mount variables recorded for the background session `short`: none when no record exists, Err when one exists but cannot
/// be read, as while a rename rewrites it
fn recorded_mount(env: &Env, short: &str) -> Result<Option<[(&'static str, String); 4]>, String> {
    let unreadable = || format!("the background session record {short}.json cannot be read");
    let file = bg_dir(env).join(format!("{short}.json"));
    let bytes = match std::fs::read(&file) {
        Ok(bytes) => bytes,
        // a link whose target is gone is a record that cannot be read, not an absent one
        Err(error)
            if error.kind() == std::io::ErrorKind::NotFound
                && std::fs::symlink_metadata(&file).is_err() =>
        {
            return Ok(None);
        }
        Err(_) => return Err(unreadable()),
    };
    let vars = Json::parse(String::from_utf8_lossy(&bytes).as_bytes())
        .and_then(|config| config.get("mcpServers")?.get("scp")?.get("env").cloned())
        .filter(|vars| matches!(vars, Json::Obj(_) | Json::Arr(_)))
        .ok_or_else(unreadable)?;
    let of = |key: &str| {
        vars.get(key)
            .and_then(Json::as_str)
            .unwrap_or("")
            .to_owned()
    };
    Ok(Some([
        ("SCP_NAME", of("SCP_NAME")),
        ("SCP_GRANT", of("SCP_GRANT")),
        ("SCP_UNDER", of("SCP_UNDER")),
        ("SCP_ROOT", of("SCP_ROOT")),
    ]))
}

/// whether claude's options resume or continue a stored session
pub fn resumes(args: &[String]) -> bool {
    options_before(args).iter().any(|arg| {
        ["-c", "--continue", "-r", "--resume", "--from-pr"].contains(&arg.as_str())
            || arg.starts_with("--resume=")
    })
}

/// the session `--resume`/`-r` names among claude's options, an id in lower case
pub fn resume_target(args: &[String]) -> Option<String> {
    let options = options_before(args);
    for (i, arg) in options.iter().enumerate() {
        if let Some(target) = arg.strip_prefix("--resume=") {
            return Some(id_case(target));
        }
        if (arg == "--resume" || arg == "-r")
            && let Some(next) = options
                .get(i + 1)
                .filter(|next| !next.is_empty() && !next.starts_with('-'))
        {
            return Some(id_case(next));
        }
    }
    None
}

/// the session id `--resume` names, by id or `<id>.jsonl` transcript path: Claude Code may resume a background session under a new id,
/// whose claims then carry it as their origin; in lower case, as the broker matches it
pub fn resumed_session(args: &[String]) -> Option<String> {
    resume_name(args)
        .filter(|id| session_id(id))
        .map(|id| id.to_ascii_lowercase())
}

/// what `--resume` names with a `<id>.jsonl` transcript path read as its id
fn resume_name(args: &[String]) -> Option<String> {
    let target = resume_target(args)?;
    Some(match target.strip_suffix(".jsonl") {
        Some(path) => basename(path).to_owned(),
        None => target,
    })
}

/// claude's arguments with the id `--resume` or `-r` names in lower case, so the session's claims carry the origin its mount records
fn resume_case(args: &[String]) -> Vec<String> {
    let options = options_before(args).len();
    args.iter()
        .enumerate()
        .map(|(i, arg)| match arg.strip_prefix("--resume=") {
            _ if i >= options => arg.clone(),
            Some(target) => format!("--resume={}", id_case(target)),
            None if i > 0 && matches!(args[i - 1].as_str(), "--resume" | "-r") => id_case(arg),
            None => arg.clone(),
        })
        .collect()
}

/// `128 + n` for the signals Node numbers here, else 129
fn signal_code(signal: i32) -> i32 {
    128 + match signal {
        libc::SIGHUP | libc::SIGINT | libc::SIGKILL | libc::SIGTERM => signal,
        _ => 1,
    }
}

/// a finished claude run: its exit code, the signal that killed it, and with its stdout piped what it printed and the tee still
/// writing it
struct Ran {
    code: i32,
    signal: Option<i32>,
    printed: Vec<u8>,
    tee: Option<Spool>,
}

/// runs claude with the terminal passed through, its stdout also kept when `pipe`
fn run_claude(bin: &str, args: &[String], env: &Env, cwd: &str, pipe: bool) -> Result<Ran, Fail> {
    let mut command = tokio::process::Command::new(bin);
    command
        .args(args)
        .env_clear()
        .envs(env)
        .current_dir(cwd)
        .stdin(Stdio::inherit())
        .stdout(if pipe {
            Stdio::piped()
        } else {
            Stdio::inherit()
        })
        .stderr(Stdio::inherit());
    crate::launch::channel::default_signals(command.as_std_mut());
    block_on(async move {
        let mut signals = Listener::new(&[libc::SIGINT, libc::SIGTERM, libc::SIGHUP]);
        let mut child = command.spawn().map_err(|error| {
            let code =
                errno_words(&error).map_or_else(|| error.to_string(), |(code, _)| code.to_owned());
            Fail::Call(CallError::Io(format!("spawn {bin} {code}")))
        })?;
        let pid = child.id().map_or(0, |pid| pid as i32);
        let mut out = child.stdout.take();
        let tee = out.is_some().then(Spool::default);
        let mut printed = Vec::new();
        let mut chunk = vec![0u8; 65536];
        let mut status = None;
        while status.is_none() || out.is_some() {
            tokio::select! {
                read = async { out.as_mut().unwrap().read(&mut chunk).await }, if out.is_some() => match read {
                    Ok(n) if n > 0 => {
                        if let Some(tee) = &tee {
                            tee.send(chunk[..n].to_vec());
                        }
                        printed.extend_from_slice(&chunk[..n]);
                    }
                    _ => out = None,
                },
                done = child.wait(), if status.is_none() => status = Some(done),
                signal = signals.recv() => {
                    if signal != libc::SIGINT && status.is_none() {
                        // SAFETY: signals the child it started and has not reaped
                        unsafe { libc::kill(pid, signal) };
                    }
                }
            }
        }
        let (code, signal) = match status {
            Some(Ok(status)) => match status.code() {
                Some(code) => (code, None),
                None => (status.signal().map_or(1, signal_code), status.signal()),
            },
            _ => (1, None),
        };
        Ok(Ran {
            code,
            signal,
            printed,
            tee,
        })
    })?
}

fn io_fail(error: &std::io::Error, syscall: &str, path: &Path) -> Fail {
    Fail::Call(CallError::Io(node_fs_error(
        error,
        syscall,
        &path.to_string_lossy(),
    )))
}

/// writes `text` to `path` as `writeFileSync(path, text, { mode: 0o600 })` does: a new file gets the mode, a link is followed
fn write_file(path: &Path, text: &str) -> Result<(), Fail> {
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(path)
        .map_err(|error| io_fail(&error, "open", path))?;
    file.write_all(text.as_bytes())
        .map_err(|error| io_fail(&error, "write", path))
}

fn without(env: &Env, keys: &[&str]) -> Env {
    env.iter()
        .filter(|(key, _)| !keys.contains(&key.as_str()))
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect()
}

/// what a launch shares across its steps
struct Launch<'a> {
    bin: String,
    cwd: String,
    /// this CLI as the words a fresh mount runs
    words: Vec<String>,
    call: &'a Call<'a>,
}

impl Launch<'_> {
    /// `swarm claude --bg`: claude in the background with an scp mount that claims the name and the caller's grant, since the session's
    /// env is the daemon's
    fn background(
        &self,
        name: Option<&str>,
        args: &[String],
        env: &Env,
        attribution: Option<&Attribution>,
    ) -> Done {
        let handle = name.or_else(|| set(env, "SCP_NAME")).map(str::to_owned);
        if let Some(free) = memory_free_pct(env).filter(|free| *free < CRITICAL_MEMORY_PCT) {
            term::err(&format!(
                "{CLI_NAME} claude: free memory is at {free}%, so the background session may be killed as it starts"
            ));
        }
        let dir = bg_dir(env);
        private_dir(&dir).map_err(|message| Fail::Call(CallError::Io(message)))?;
        let random: [u8; 8] = rand::random();
        let file = dir.join(format!(
            "{}.json",
            random
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect::<String>()
        ));
        let origin = resumed_session(args);
        let mount = bg_mount(env, handle.as_deref(), origin.as_deref(), &self.words);
        let record = Json::object(vec![("mcpServers", Json::object(vec![("scp", mount)]))]);
        write_file(&file, &format!("{}\n", record.pretty()))?;
        let options = options_before(args);
        let mut added = Vec::new();
        if !options
            .iter()
            .any(|arg| arg == "--bg" || arg == "--background")
        {
            added.push("--bg".to_owned());
        }
        let named = options
            .iter()
            .any(|arg| arg == "-n" || arg == "--name" || arg.starts_with("--name="));
        if let Some(handle) = handle.as_ref().filter(|_| !named) {
            added.extend(["--name".to_owned(), handle.clone()]);
        }
        added.extend(name_prompt(handle.as_deref(), args, env, &self.cwd));
        added.extend([
            "--mcp-config".to_owned(),
            file.to_string_lossy().into_owned(),
        ]);
        let clean = without(env, &LAUNCHER_IDENTITY);
        let Ran {
            code,
            signal,
            printed,
            tee,
        } = run_claude(
            &self.bin,
            &before_dashes(args, added),
            &clean,
            &self.cwd,
            true,
        )?;
        let printed = String::from_utf8_lossy(&printed);
        let ended = match signal {
            Some(signal) => Some(format!("was killed by {}", signal_name(signal))),
            None if code != 0 => Some(format!("exited with code {code}")),
            None => None,
        };
        let Some(id) = backgrounded(&printed) else {
            std::fs::remove_file(&file).map_err(|error| io_fail(&error, "unlink", &file))?;
            term::err(&match &ended {
                Some(ended) => format!(
                    "{CLI_NAME} claude: claude --bg {ended} before it started a background session{}",
                    memory_hint(env)
                ),
                None => format!(
                    "{CLI_NAME} claude: claude --bg exited without starting a background session"
                ),
            });
            return Ok(if code == 0 { 1 } else { code });
        };
        let link = dir.join(format!("{id}.json"));
        let _ = std::fs::remove_file(&link);
        let target = file
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        std::os::unix::fs::symlink(&target, &link).map_err(|error| {
            let words = errno_words(&error).map(|(code, words)| {
                format!(
                    "{code}: {words}, symlink '{target}' -> '{}'",
                    link.display()
                )
            });
            Fail::Call(CallError::Io(words.unwrap_or_else(|| error.to_string())))
        })?;
        let named = handle.clone();
        let claimed = handle.unwrap_or_else(|| derive_handle("claude-code", &self.cwd));
        let (shown, asked) = match block_on(start_outcome(id, &claimed, env))? {
            StartOutcome::Died(died) => {
                drop(tee);
                term::err(&format!(
                    "{CLI_NAME} claude: background session {id} died as it started: {died}{}{}",
                    ended
                        .map(|ended| format!("; claude --bg {ended}"))
                        .unwrap_or_default(),
                    memory_hint(env)
                ));
                return Ok(1);
            }
            StartOutcome::Started { endpoint, asked } => (endpoint, asked),
        };
        let held = shown.as_ref().filter(|agent| agent.connections > 0.0);
        if let (Some(agent), Some(named)) = (held, &named)
            && &agent.handle != named
        {
            drop(tee);
            term::err(&format!(
                "{CLI_NAME} claude: background session {id} is {} on SCP, not local/{named}: its claim of local/{named} was refused",
                agent.address
            ));
            return Ok(1);
        }
        let line = match held {
            Some(agent) => format!(
                "{CLI_NAME} claude: background session {id} is {} on SCP{}; messages wake it through its inbox. {CLI_NAME} claude attach {id} opens it\n",
                agent.address,
                agent
                    .parent
                    .as_deref()
                    .map(|parent| format!(" under {parent}"))
                    .unwrap_or_default()
            ),
            None if asked => format!(
                "{CLI_NAME} claude: background session {id} is not on SCP yet: it claims local/{claimed}{} once its scp server connects{}. {CLI_NAME} claude attach {id} opens it\n",
                under_text(attribution),
                shown
                    .as_ref()
                    .map(|agent| format!(", and its hooks show it as {}", agent.address))
                    .unwrap_or_default()
            ),
            None => format!(
                "{CLI_NAME} claude: background session {id} is local/{claimed} on SCP{}; messages wake it through its inbox. {CLI_NAME} claude attach {id} opens it\n",
                under_text(attribution)
            ),
        };
        match &tee {
            Some(tee) => tee.send(line.into_bytes()),
            None => term::print(&line),
        }
        Ok(code)
    }

    /// `swarm claude attach <id|name> [--name N]`: `claude attach`, renaming the session's endpoint first
    fn attach(&self, argv: &[String], env: &Env) -> Done {
        let mut target: Option<String> = None;
        let mut rename: Option<String> = None;
        let mut i = 0;
        while let Some(arg) = argv.get(i) {
            if arg == "--name" || arg == "--as" {
                i += 1;
                let Some(name) = argv.get(i) else {
                    return Err(usage(format!(
                        "{CLI_NAME} claude attach {arg} takes a handle"
                    )));
                };
                rename = Some(name.clone());
            } else if arg.starts_with("--name=") || arg.starts_with("--as=") {
                rename = Some(arg[arg.find('=').unwrap_or(0) + 1..].to_owned());
            } else if target.is_none() {
                target = Some(arg.clone());
            } else {
                return Err(usage(format!(
                    "{CLI_NAME} claude attach takes one session: <id|name> [--name N]"
                )));
            }
            i += 1;
        }
        let Some(target) = target else {
            return Err(usage(format!(
                "{CLI_NAME} claude attach takes a background session: <id|name> [--name N]"
            )));
        };
        if let Some(rename) = rename {
            let rename = scp_core::address::without_local(&rename).to_owned();
            if !valid_handle(&rename) {
                return Err(usage(format!(
                    "--name {} is not a valid agent handle",
                    crate::args::js_string(&rename)
                )));
            }
            self.rename_background(&target, &rename, env)?;
        }
        let attach = ["attach".to_owned(), target];
        Ok(run_claude(&self.bin, &attach, env, &self.cwd, false)?.code)
    }

    /// renames the endpoint of the background session `target` (its short id, or its name) to `to`, and the name its scp mount claims
    /// on resume; an id in upper case is its short id unless a session has that exact name
    fn rename_background(&self, target: &str, to: &str, env: &Env) -> Result<(), Fail> {
        let key = id_case(target);
        let agent = if short_id(target) {
            None
        } else {
            live_agents(&self.bin, env).into_iter().find(|agent| {
                field(agent, "name") == Some(target)
                    || field(agent, "sessionId") == Some(key.as_str())
            })
        };
        let short =
            short_id(&key) && agent.as_ref().and_then(|agent| field(agent, "name")) != Some(target);
        let id = agent
            .as_ref()
            .and_then(|agent| field(agent, "id"))
            .map(str::to_owned)
            .or_else(|| short.then(|| key.clone()));
        let link = id.map(|id| bg_dir(env).join(format!("{id}.json")));
        let mut config = link
            .as_ref()
            .and_then(|link| std::fs::read(link).ok())
            .and_then(|bytes| Json::parse(String::from_utf8_lossy(&bytes).as_bytes()));
        let vars = config
            .as_ref()
            .and_then(|config| config.get("mcpServers"))
            .and_then(|servers| servers.get("scp"))
            .and_then(|scp| scp.get("env"))
            .filter(|vars| crate::fleet::view::truthy(Some(vars)));
        let from = match vars.and_then(|vars| vars.get("SCP_NAME")) {
            Some(Json::Null) | None => (!short).then(|| target.to_owned()),
            Some(name) => Some(text(Some(name))),
        };
        let (Some(link), true, Some(from)) = (link, vars.is_some(), from) else {
            term::err(&format!(
                "{CLI_NAME} claude: {target} was not started by {CLI_NAME} claude --bg --name, so its name is unknown; run {CLI_NAME} name {to} in it"
            ));
            return Ok(());
        };
        if from == to {
            return Ok(());
        }
        let words = [
            "--endpoint".to_owned(),
            format!("local/{from}"),
            to.to_owned(),
        ];
        let code = crate::run_verb("name", &words, self.call.env, self.call.host)?;
        if code != 0 {
            term::err(&format!("{CLI_NAME} claude: local/{from} keeps its name"));
            return Ok(());
        }
        let Some(config) = config.as_mut() else {
            return Ok(());
        };
        set_name(config, to);
        write_file(&link, &format!("{}\n", config.pretty()))
    }
}

/// `config.mcpServers.scp.env.SCP_NAME = to`, where that env is an object
fn set_name(config: &mut Json, to: &str) {
    let Json::Obj(top) = config else { return };
    let Some((_, Json::Obj(servers))) = top.iter_mut().find(|(k, _)| k == "mcpServers") else {
        return;
    };
    let Some((_, Json::Obj(scp))) = servers.iter_mut().find(|(k, _)| k == "scp") else {
        return;
    };
    if let Some((_, vars @ Json::Obj(_))) = scp.iter_mut().find(|(k, _)| k == "env") {
        vars.set("SCP_NAME", Json::str(to));
    }
}

/// `swarm claude`: claude with the scp channel loaded and the terminal passed through, or in the background, or attached, or the
/// background sessions' `ls` and `prune`; returns its exit code
pub fn claude(call: &Call, argv: &[String]) -> Done {
    let first = argv.first().map(String::as_str);
    if matches!(first, Some("--help" | "-h")) {
        return crate::help::show_claude();
    }
    if matches!(first, Some("ls" | "prune")) {
        return super::bg_cmd::claude(argv, call.env, call.host);
    }
    if let Ok(exe) = std::env::current_exe() {
        scp_mcp::spawn::set_native_daemon(exe);
    }
    let mut env = call.env.clone();
    route::caller_argv(&mut env);
    let bin = which_on_path("claude", &env);
    let launch = |bin: String| Launch {
        bin,
        cwd: safe_cwd(),
        words: crate::spawn::run::self_words(call, call.env),
        call,
    };
    if first == Some("attach") {
        let bin = bin.ok_or_else(|| usage("claude is not on PATH"))?;
        return launch(bin).attach(&argv[1..], &env);
    }
    let parsed = claude_argv(argv)?;
    let bin = bin.ok_or_else(|| usage("claude is not on PATH"))?;
    let launch = launch(bin);
    let args = &resume_case(&parsed.args);
    let lane = if parsed.bg {
        spawn_objective(&Parsed::default(), None, "project", call.env)?
    } else {
        None
    };
    let placement = Placement {
        name: parsed.name.as_deref(),
        root: parsed.root,
        under: parsed.under.as_deref(),
        resume: resumes(args),
        dir: None,
        objective: lane.as_ref(),
    };
    let warn = |line: &str| term::err(line);
    if parsed.bg {
        let attribution = block_on(attribute("claude", placement, call.env, &launch.cwd, &warn))??;
        let prior = if attribution.is_some() || parsed.root {
            None
        } else {
            prior_mount(args, &env, |session| {
                listed_short(&launch.bin, &env, session)
            })
            .map_err(|why| {
                Fail::Call(CallError::Io(format!(
                    "{CLI_NAME} claude: cannot tell which background session --resume names ({why}), so it is not resumed under this shell's name and grant"
                )))
            })?
        };
        if let Some(prior) = prior {
            let mut resumed = env.clone();
            for (key, value) in &prior {
                resumed.insert((*key).to_owned(), value.clone());
            }
            let name = parsed
                .name
                .clone()
                .or_else(|| Some(prior[0].1.clone()).filter(|n| !n.is_empty()));
            return launch.background(name.as_deref(), args, &resumed, None);
        }
        let launched = attributed(&env, attribution.as_ref());
        return launch.background(
            parsed.name.as_deref(),
            args,
            &launched,
            attribution.as_ref(),
        );
    }
    if let Some(resume) = resume_target(args) {
        let live = live_agents(&launch.bin, &env).into_iter().find(|agent| {
            field(agent, "id") == Some(resume.as_str())
                || field(agent, "sessionId") == Some(resume.as_str())
        });
        if let Some(id) = live.as_ref().and_then(|agent| field(agent, "id")) {
            term::err(&format!(
                "{CLI_NAME} claude: {resume} is a live background session, already woken through claude-inbox; attaching to it (claude attach {id})"
            ));
            let attach = ["attach".to_owned(), id.to_owned()];
            return Ok(run_claude(&launch.bin, &attach, &env, &launch.cwd, false)?.code);
        }
    }
    let external = external_mcp(args);
    let hint = if external {
        None
    } else if args.iter().any(|arg| arg == "--strict-mcp-config") {
        Some(strict_hint())
    } else {
        mount_hint(&env, &launch.cwd)
    };
    if let Some(hint) = hint {
        return Err(usage(hint));
    }
    if external {
        term::err(&format!(
            "{CLI_NAME} claude: using your --mcp-config; it needs the scp server with --channels for messages to wake this session"
        ));
    }
    let attribution = block_on(attribute("claude", placement, call.env, &launch.cwd, &warn))??;
    let launch_env = attributed(&env, attribution.as_ref());
    let added = name_prompt(parsed.name.as_deref(), args, &launch_env, &launch.cwd);
    let mut run_env = without(&launch_env, &CLAUDE_SESSION_ENV);
    // the root mark is consumed here: only a launcher that records a session keeps it
    run_env.remove("SCP_ROOT");
    if let Some(name) = &parsed.name {
        run_env.insert("SCP_NAME".into(), name.clone());
    }
    run_env.insert(CHANNELS_ENV.into(), std::process::id().to_string());
    Ok(run_claude(
        &launch.bin,
        &claude_launch_args(args, added),
        &run_env,
        &launch.cwd,
        false,
    )?
    .code)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn w(list: &[&str]) -> Vec<String> {
        words(list)
    }

    #[test]
    fn a_start_grant_marked_root_keeps_its_session_a_root_for_cleanup() {
        let parented = |vars: &[(&str, &str)]| {
            let env: Env = vars
                .iter()
                .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
                .collect();
            let mount = bg_mount(&env, Some("lead"), None, &w(&["swarm"]));
            let record = Json::object(vec![("mcpServers", Json::object(vec![("scp", mount)]))]);
            super::super::bg_state::BgRecord::parse("r.json".into(), &record.pretty())
                .unwrap()
                .parented
        };
        assert!(!parented(&[("SCP_GRANT", "krt_start"), ("SCP_ROOT", "1")]));
        assert!(parented(&[("SCP_GRANT", "krt_spawn")]));
        assert!(parented(&[("SCP_UNDER", "lead"), ("SCP_ROOT", "1")]));
        assert!(!parented(&[("SCP_ROOT", "1")]));
        assert!(!parented(&[]));
    }

    #[test]
    fn a_root_mark_saved_in_the_configured_mount_reaches_no_session() {
        let home = std::env::temp_dir().join(format!("scp-saved-root-{}", std::process::id()));
        std::fs::create_dir_all(&home).unwrap();
        let mount = r#"{"mcpServers": {"scp": {"type": "stdio", "command": "swarm", "args": ["mcp", "--harness", "claude", "--channels"], "env": {"SCP_ROOT": "1"}}}}"#;
        std::fs::write(home.join(".claude.json"), mount).unwrap();
        let env = env_of(&[("HOME", home.to_str().unwrap()), ("SCP_GRANT", "krt_spawn")]);
        let vars = bg_mount(&env, Some("w1"), None, &w(&["swarm"]))
            .get("env")
            .cloned()
            .unwrap();
        assert_eq!(vars.get("SCP_ROOT"), None, "{vars:?}");
        assert!(
            parented_mount(&env),
            "a worker under a saved mark is still a worker"
        );
        let _ = std::fs::remove_dir_all(&home);
    }

    fn env_of(vars: &[(&str, &str)]) -> Env {
        vars.iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect()
    }

    fn parented_mount(env: &Env) -> bool {
        let mount = bg_mount(env, Some("lead"), None, &w(&["swarm"]));
        let record = Json::object(vec![("mcpServers", Json::object(vec![("scp", mount)]))]);
        super::super::bg_state::BgRecord::parse("r.json".into(), &record.pretty())
            .unwrap()
            .parented
    }

    #[test]
    fn the_listing_a_resume_reads_gets_no_grant_or_root_mark_and_a_failed_one_is_an_error() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("scp-listed-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let bin = dir.join("claude");
        let script = |body: &str| {
            let text = format!("#!/bin/sh\nenv > '{}/env'\n{body}\n", dir.display());
            std::fs::write(&bin, text).unwrap();
            std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        };
        let caller = env_of(&[
            ("PATH", "/usr/bin:/bin"),
            ("SCP_GRANT", "krt_start"),
            ("SCP_ROOT", "1"),
            ("SCP_NAME", "lead"),
        ]);
        let bin_path = bin.to_str().unwrap();
        let session = "0f0f0f0f-0000-4000-8000-000000000000";
        script(&format!(
            r#"echo '[{{"id": "0f0f0f0f", "sessionId": "{session}"}}]'"#
        ));
        assert_eq!(
            listed_short(bin_path, &caller, session),
            Ok(Some("0f0f0f0f".into()))
        );
        let seen = std::fs::read_to_string(dir.join("env")).unwrap();
        for key in ["SCP_GRANT", "SCP_ROOT", "SCP_NAME"] {
            assert!(
                !seen.contains(&format!("{key}=")),
                "{key} reached the listing: {seen}"
            );
        }
        assert_eq!(
            listed_short(bin_path, &caller, "0f0f0f0f-1111-4000-8000-000000000000"),
            Ok(None)
        );
        let listing = format!(r#"echo '[{{"id": "0f0f0f0f", "sessionId": "{session}"}}]'"#);
        for body in [
            "exit 1",
            "echo 'not json'",
            r#"echo '{"id": "0f0f0f0f"}'"#,
            &format!("{listing}; exit 1"),
            "echo '[]'; exit 3",
        ] {
            script(body);
            assert!(listed_short(bin_path, &caller, session).is_err(), "{body}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_root_mark_reaches_no_worker_and_no_later_session_but_survives_a_resume_of_its_root() {
        let shell = env_of(&[
            ("PATH", "/bin"),
            ("SCP_ROOT", "1"),
            ("SCP_GRANT", "krt_start"),
        ]);
        let mut grant = serde_json::Map::new();
        grant.insert("SCP_GRANT".into(), serde_json::json!("krt_spawn"));
        let worker = crate::spawn::grant::spawn_environment(&shell, &grant, None);
        assert_eq!(worker.get("SCP_ROOT"), None);
        assert!(
            parented_mount(&worker),
            "a worker of a marked shell is no root"
        );
        assert_eq!(
            without(&shell, &LAUNCHER_IDENTITY).get("SCP_ROOT"),
            None,
            "claude's daemon keeps none of it for the sessions it starts later"
        );

        let dir = std::env::temp_dir().join(format!("scp-root-{}", std::process::id()));
        let env = env_of(&[("SCP_DIR", dir.to_str().unwrap())]);
        std::fs::create_dir_all(bg_dir(&env)).unwrap();
        let record = |short: &str, vars: &str| {
            let text = format!(r#"{{"mcpServers": {{"scp": {{"env": {vars}}}}}}}"#);
            std::fs::write(bg_dir(&env).join(format!("{short}.json")), text).unwrap();
        };
        record(
            "1a2b3c4d",
            r#"{"SCP_NAME": "lead", "SCP_GRANT": "krt_start", "SCP_UNDER": "", "SCP_ROOT": "1"}"#,
        );
        record(
            "0f0f0f0f",
            r#"{"SCP_NAME": "w1", "SCP_GRANT": "krt_spawn", "SCP_UNDER": ""}"#,
        );
        // what `claude agents --json --all` lists: each recorded session under its full id
        let listed = |session: &str| {
            Ok(["1a2b3c4d", "0f0f0f0f"]
                .into_iter()
                .find(|short| session == format!("{short}-0000-4000-8000-000000000000"))
                .map(str::to_owned))
        };
        let resumed = |short: &str, caller: &Env| {
            let args = w(&["--resume", &format!("{short}-0000-4000-8000-000000000000")]);
            let mut env = caller.clone();
            for (key, value) in prior_mount(&args, &env, listed).unwrap().unwrap() {
                env.insert(key.to_owned(), value);
            }
            env
        };
        let root = resumed("1a2b3c4d", &env);
        assert_eq!(root.get("SCP_ROOT").map(String::as_str), Some("1"));
        assert!(
            !parented_mount(&root),
            "a resumed granted root stays a root"
        );
        let mut marked = env.clone();
        marked.insert("SCP_ROOT".into(), "1".into());
        marked.insert("SCP_GRANT".into(), "krt_start".into());
        assert!(
            parented_mount(&resumed("0f0f0f0f", &marked)),
            "a resumed worker takes no mark from the caller"
        );
        let transcript = w(&[
            "--resume",
            "/home/u/.claude/projects/p/0f0f0f0f-0000-4000-8000-000000000000.jsonl",
        ]);
        let mut worker = marked.clone();
        for (key, value) in prior_mount(&transcript, &marked, listed).unwrap().unwrap() {
            worker.insert(key.to_owned(), value);
        }
        for other in ["0f0f0f0f-not-a-session", "0f0f0f0fzzzz"] {
            assert_eq!(
                prior_mount(&w(&["--resume", other]), &marked, listed),
                Ok(None),
                "{other} is no session id and only starts like a recorded session"
            );
        }
        // a full id the listing leaves out, whose first characters name a recorded mount: that mount may be its own, so no resume
        for other in [
            "/home/u/.claude/projects/p/0f0f0f0f-1111-4000-8000-000000000000.jsonl",
            "0f0f0f0f-1111-4000-8000-000000000000",
        ] {
            assert!(
                prior_mount(&w(&["--resume", other]), &marked, listed).is_err(),
                "{other}"
            );
        }
        for target in [
            "0e0e0e0e-1111-4000-8000-000000000000",
            "/home/u/.claude/projects/p/0e0e0e0e-1111-4000-8000-000000000000.jsonl",
        ] {
            assert_eq!(
                prior_mount(&w(&["--resume", target]), &marked, listed),
                Ok(None),
                "{target}, unlisted with no record under its first characters, is a fresh session"
            );
            assert!(
                prior_mount(
                    &w(&["--resume", target]),
                    &marked,
                    |_| Err("no list".into())
                )
                .is_err(),
                "with records here, a failed listing stops the resume of {target}"
            );
        }
        // a session listed under a short id that is not its first characters: that record's mount
        let forked = |session: &str| match session {
            "7a7a7a7a-0000-4000-8000-000000000000" => Ok(Some("1a2b3c4d".to_owned())),
            _ => listed(session),
        };
        let prior = prior_mount(
            &w(&["--resume", "7A7A7A7A-0000-4000-8000-000000000000"]),
            &env,
            forked,
        );
        assert_eq!(prior.unwrap().unwrap()[3], ("SCP_ROOT", "1".to_owned()));
        // with no record at all there is nothing to protect: a fresh session, and no listing
        let empty = env_of(&[("SCP_DIR", dir.join("none").to_str().unwrap())]);
        assert_eq!(
            prior_mount(
                &w(&["--resume", "0e0e0e0e-1111-4000-8000-000000000000"]),
                &empty,
                |_| panic!("no listing without a record to protect")
            ),
            Ok(None)
        );
        // a link whose target is gone is a record that cannot be read
        let dangling = bg_dir(&env).join("09090909.json");
        let _ = std::fs::remove_file(&dangling);
        std::os::unix::fs::symlink("gone.json", &dangling).unwrap();
        for target in ["09090909", "09090909-1111-4000-8000-000000000000"] {
            assert!(
                prior_mount(&w(&["--resume", target]), &marked, listed).is_err(),
                "{target}"
            );
        }
        // an id in upper case is the one Claude Code lists in lower case
        for target in ["0F0F0F0F", "0F0F0F0F-0000-4000-8000-000000000000"] {
            let prior = prior_mount(&w(&["--resume", target]), &marked, listed).unwrap();
            assert_eq!(prior.unwrap()[0], ("SCP_NAME", "w1".to_owned()), "{target}");
        }
        // a record that exists but cannot be read, as while a rename rewrites it, is no absent record: the resume stops
        for (short, text) in [
            ("0c0c0c0c", ""),
            ("0b0b0b0b", r#"{"mcpServers": {"scp": {"env""#),
        ] {
            std::fs::write(bg_dir(&env).join(format!("{short}.json")), text).unwrap();
            for target in [
                format!("{short}-1111-4000-8000-000000000000"),
                short.to_owned(),
            ] {
                assert!(
                    prior_mount(&w(&["--resume", &target]), &marked, listed).is_err(),
                    "{target} with {text:?} recorded"
                );
            }
        }
        assert!(
            prior_mount(&w(&["--resume", "0f0f0f0f"]), &marked, |_| Err(
                "unused".into()
            ))
            .unwrap()
            .is_some(),
            "a short id needs no listing"
        );
        for target in [
            "/home/u/.claude/projects/p/0f0f0f0f-0000-4000-8000-000000000000.jsonl",
            "0f0f0f0f-0000-4000-8000-000000000000",
        ] {
            assert_eq!(
                prior_mount(
                    &w(&["--resume", target]),
                    &marked,
                    |_| Err("no list".into())
                ),
                Err("no list".to_owned()),
                "a failed listing stops the resume of {target}"
            );
        }
        assert_eq!(
            worker.get("SCP_GRANT").map(String::as_str),
            Some("krt_spawn")
        );
        assert!(
            parented_mount(&worker),
            "a worker resumed by its transcript path takes no mark or grant from the caller"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_leading_name_is_taken_and_everything_else_goes_to_claude() {
        assert_eq!(claude_argv(&[]).unwrap(), ClaudeArgv::default());
        let parsed = claude_argv(&w(&["--name", "lead", "-c", "--model", "opus"])).unwrap();
        assert_eq!(
            (parsed.name.as_deref(), parsed.args),
            (Some("lead"), w(&["-c", "--model", "opus"]))
        );
        let parsed = claude_argv(&w(&["--name=lead", "--", "--name", "x"])).unwrap();
        assert_eq!(
            (parsed.name.as_deref(), parsed.args),
            (Some("lead"), w(&["--name", "x"]))
        );
        assert_eq!(
            claude_argv(&w(&["--name"])),
            Err(usage(format!("{CLI_NAME} claude --name takes a handle")))
        );
        assert_eq!(
            claude_argv(&w(&["--name", "me"])),
            Err(usage("--name \"me\" is not a valid agent handle"))
        );
        let parsed = claude_argv(&w(&[
            "--as",
            "local/lead",
            "--name",
            "x",
            "--model",
            "opus",
        ]))
        .unwrap();
        assert_eq!(
            (parsed.name.as_deref(), parsed.args),
            (Some("x"), w(&["--model", "opus"]))
        );
        let parsed = claude_argv(&w(&["--model", "opus", "--name", "session"])).unwrap();
        assert_eq!(
            (parsed.name, parsed.args),
            (None, w(&["--model", "opus", "--name", "session"]))
        );
    }

    #[test]
    fn bg_counts_before_the_terminator_and_under_stays_with_its_value() {
        let parsed = claude_argv(&w(&["--", "--model", "opus", "--bg"])).unwrap();
        assert!(parsed.bg);
        assert_eq!(parsed.args, w(&["--model", "opus", "--bg"]));
        let parsed = claude_argv(&w(&["--bg", "--name", "x", "--", "-p", "--", "--bg"])).unwrap();
        assert!(parsed.bg);
        assert_eq!(parsed.args, w(&["-p", "--", "--bg"]));
        assert!(!claude_argv(&w(&["--", "-p", "--", "--bg"])).unwrap().bg);
        let parsed = claude_argv(&w(&[
            "--under=me/vm/lead",
            "--bg",
            "--",
            "--resume",
            "session",
        ]))
        .unwrap();
        assert_eq!(
            (parsed.under.as_deref(), parsed.bg, parsed.args),
            (Some("me/vm/lead"), true, w(&["--resume", "session"]))
        );
        assert_eq!(
            claude_argv(&w(&["--", "--under", "prompt"])).unwrap().args,
            w(&["--under", "prompt"])
        );
        for args in [
            w(&["--root", "--under=lead"]),
            w(&["--under=lead", "--root"]),
            w(&["--under"]),
            w(&["--under=me/vm/lead/extra"]),
        ] {
            assert!(
                matches!(claude_argv(&args), Err(Fail::Usage(_))),
                "{args:?}"
            );
        }
    }

    #[test]
    fn the_channel_goes_before_any_terminator_once() {
        let flags = w(&CHANNEL_FLAGS);
        let mut want = w(&["fix the bug"]);
        want.extend(flags.clone());
        assert_eq!(claude_launch_args(&w(&["fix the bug"]), Vec::new()), want);
        let mut want = w(&["--resume", "abc"]);
        want.extend(flags.clone());
        want.extend(w(&["--", "-p"]));
        assert_eq!(
            claude_launch_args(&w(&["--resume", "abc", "--", "-p"]), Vec::new()),
            want
        );
        let own = w(&[CHANNEL_FLAGS[0], "server:mine", "server:scp"]);
        assert_eq!(claude_launch_args(&own, Vec::new()), own);
    }

    #[test]
    fn resume_targets_and_sessions() {
        assert_eq!(resume_target(&w(&["--resume=abc"])).as_deref(), Some("abc"));
        assert_eq!(resume_target(&w(&["--resume", "--model", "x"])), None);
        assert_eq!(resume_target(&w(&["--", "--resume", "abc"])), None);
        assert_eq!(resume_target(&w(&["-r", ""])), None);
        let session = "1A2B3C4D-0000-4000-8000-000000000000";
        // the origin a resume writes is the id in lower case, as the broker matches it
        assert_eq!(
            resumed_session(&w(&["-r", &format!("/t/{session}.jsonl")])).as_deref(),
            Some("1a2b3c4d-0000-4000-8000-000000000000")
        );
        assert_eq!(
            resume_target(&w(&["-r", "0F0F0F0F"])).as_deref(),
            Some("0f0f0f0f")
        );
        assert_eq!(
            resume_target(&w(&["--resume=Lead-Run"])).as_deref(),
            Some("Lead-Run")
        );
        assert_eq!(resumed_session(&w(&["-r", "1a2b3c4d"])), None);
        // a path names a session only by a `<id>.jsonl` file
        assert_eq!(
            resumed_session(&w(&["-r", "/tmp/1a2b3c4d-0000-4000-8000-000000000000/"])),
            None
        );
        // the id claude is given is the lower-cased one, before any `--` and nothing else
        assert_eq!(
            resume_case(&w(&[
                "-r",
                session,
                "--resume=0F0F0F0F",
                "--model",
                "ABCDEF12",
                "--",
                "--resume",
                "0F0F0F0F"
            ])),
            w(&[
                "-r",
                "1a2b3c4d-0000-4000-8000-000000000000",
                "--resume=0f0f0f0f",
                "--model",
                "ABCDEF12",
                "--",
                "--resume",
                "0F0F0F0F"
            ])
        );
        assert_eq!(
            resume_case(&w(&["-r", "/T/X.jsonl", "-r", "Lead-Run"])),
            w(&["-r", "/T/X.jsonl", "-r", "Lead-Run"])
        );
        assert!(resumes(&w(&["--from-pr"])));
        assert!(resumes(&w(&["--resume=x"])));
        assert!(!resumes(&w(&["--", "-c"])));
    }

    #[test]
    fn signals_map_as_node_numbers_them() {
        assert_eq!(signal_code(libc::SIGTERM), 143);
        assert_eq!(signal_code(libc::SIGKILL), 137);
        assert_eq!(signal_code(libc::SIGSEGV), 129);
    }
}
