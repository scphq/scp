//! Claims shared by a harness session's shim and hooks.

use crate::Claim;
use crate::agent_code::draw_handle;
use crate::client::{CONNECT_BUDGET_MS, CallError, Connect, connect_within};
use crate::membership::code_handles;
use crate::ps::{
    Env, PS_TIMEOUT_MS, PsCommTable, T3CODE, Table, app_server, basename, codex_desktop, dirname,
    inferring, join, js_trim, lineage, process_key, ps_start, read_ps_table, resolve, t3_hosted,
};
use scp_core::address::valid_handle;
use scp_core::protocol::{CLI_NAME, ErrorCode, GENERIC_HARNESSES, harness_fits, valid_harness};
use serde_json::{Map, Value};
use std::cell::OnceCell;
use std::collections::HashSet;
use std::fs;
use std::io::{self, Read, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::rc::Rc;
use std::time::Duration;

fn truthy<'a>(env: &'a Env, key: &str) -> Option<&'a str> {
    env.get(key).map(String::as_str).filter(|v| !v.is_empty())
}

fn is(env: &Env, key: &str, value: &str) -> bool {
    env.get(key).map(String::as_str) == Some(value)
}

/// whether this process runs inside a Cowork session, local or cloud
pub fn cowork_live(env: &Env) -> bool {
    is(env, "CLAUDE_CODE_IS_COWORK", "1") || is(env, "CLAUDE_CODE_ENTRYPOINT", "remote_cowork")
}

/// the harness this process runs under, from the markers each harness puts in its children's environment
/// (agy before Claude Code, Kimi's last since a harness started from a Kimi shell inherits it)
pub fn detect_harness(env: &Env) -> Option<&'static str> {
    if truthy(env, "GROK_SESSION_ID").is_some() || truthy(env, "GROK_HOOK_EVENT").is_some() {
        return Some("grok");
    }
    if truthy(env, "MUSE_SESSION_ID").is_some() {
        return Some("muse");
    }
    if is(env, "OPENCODE", "1") {
        return Some("opencode");
    }
    if is(env, "ANTIGRAVITY_AGENT", "1") || truthy(env, "ANTIGRAVITY_CONVERSATION_ID").is_some() {
        return Some("agy");
    }
    if is(env, "CLAUDECODE", "1") {
        return Some("claude-code");
    }
    if truthy(env, "CODEX_THREAD_ID").is_some() {
        return Some("codex");
    }
    if inferring(env)
        && (truthy(env, "CODEX_SANDBOX").is_some()
            || truthy(env, "CODEX_SANDBOX_NETWORK_DISABLED").is_some())
    {
        return Some("codex");
    }
    if cowork_live(env) {
        return Some("claude-code");
    }
    if truthy(env, "KIMI_CODE_SESSION_ID").is_some() {
        return Some("kimi");
    }
    None
}

/// the harnesses whose codex shim publishes a binding
const BOUND_HARNESSES: [&str; 3] = ["codex", "codex-desktop", "t3code"];

/// `^[0-9a-f]{1,128}$`
fn binding_key(text: &str) -> bool {
    (1..=128).contains(&text.len())
        && text
            .bytes()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
}

/// the pid of a `pid:<pid>:<start>` process key
fn binding_pid(key: &str) -> Option<&str> {
    let rest = key.strip_prefix("pid:")?;
    let colon = rest.find(':')?;
    let (pid, start) = (&rest[..colon], &rest[colon + 1..]);
    let digits =
        !pid.is_empty() && pid.as_bytes()[0] != b'0' && pid.bytes().all(|c| c.is_ascii_digit());
    let started = (1..=64).contains(&start.len())
        && start
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b':' || c == b'-');
    (digits && started).then_some(pid)
}

/// Whether to use Codex shell rules for shim recovery, broker startup and thread forwarding.
/// `walked` is the nearest harness found by the process walk or a shim binding. T3 Code's label alone leaves the provider unknown.
pub fn codex_shell(env: &Env, walked: Option<&str>) -> bool {
    if truthy(env, "KIMI_CODE_SESSION_ID").is_some()
        && let Some(harness) = walked
        && !matches!(harness, "" | T3CODE)
    {
        return matches!(harness, "codex" | "codex-desktop");
    }
    is(env, "SCP_HARNESS", "codex")
        || is(env, "SCP_HARNESS", "codex-desktop")
        || (inferring(env) && detect_harness(env) == Some("codex"))
}

/// `$SCP_DIR`, else `$XDG_STATE_HOME/scp`, else ~/.local/state/scp
pub fn relay_dir(env: &Env) -> String {
    if let Some(dir) = truthy(env, "SCP_DIR") {
        return dir.to_string();
    }
    match truthy(env, "XDG_STATE_HOME") {
        Some(state) => join(&[state, "scp"]),
        None => {
            let home = truthy(env, "HOME")
                .map(String::from)
                .unwrap_or_else(home_dir);
            join(&[&home, ".local", "state", "scp"])
        }
    }
}

/// `os.homedir()`: $HOME, else the user database
pub fn home_dir() -> String {
    if let Ok(home) = std::env::var("HOME")
        && !home.is_empty()
    {
        return home;
    }
    unsafe {
        let mut pwd = std::mem::zeroed::<libc::passwd>();
        let mut result = std::ptr::null_mut();
        let mut buffer = vec![0u8; 16384];
        if libc::getpwuid_r(
            libc::getuid(),
            &mut pwd,
            buffer.as_mut_ptr().cast(),
            buffer.len(),
            &mut result,
        ) != 0
            || result.is_null()
            || pwd.pw_dir.is_null()
        {
            return String::new();
        }
        std::ffi::CStr::from_ptr(pwd.pw_dir)
            .to_string_lossy()
            .into_owned()
    }
}

/// the working directory, never failing: when it is gone, $PWD, HOME, else "/"
pub fn safe_cwd() -> String {
    if let Ok(dir) = std::env::current_dir() {
        return dir.to_string_lossy().into_owned();
    }
    let pwd = std::env::var("PWD").ok();
    let home = std::env::var("HOME").ok();
    for dir in [pwd, home, Some(home_dir())].into_iter().flatten() {
        if dir.starts_with('/') {
            return dir;
        }
    }
    "/".into()
}

/// a private directory: created 0700, and refused when it is a link or someone else's
pub fn private_dir(path: &str) -> io::Result<()> {
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(path)?;
    let meta = fs::symlink_metadata(path)?;
    if !meta.is_dir() || meta.uid() != unsafe { libc::getuid() } {
        return Err(io::Error::other(format!(
            "{path} is not a directory this user owns"
        )));
    }
    fs::set_permissions(path, fs::Permissions::from_mode(0o700))
}

/// a regular file owned by this uid, read without blocking on a special file or following a link
pub fn read_owned_file(path: &str) -> io::Result<String> {
    let mut file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW)
        .open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() || meta.uid() != unsafe { libc::getuid() } {
        return Err(io::Error::other("file is not regular or owned by this uid"));
    }
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

fn write_private(path: &str, text: &str) -> io::Result<()> {
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(path)?;
    file.write_all(text.as_bytes())?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o600))
}

fn json_string(text: &str) -> String {
    serde_json::to_string(text).unwrap_or_else(|_| "\"\"".into())
}

/// what a codex shim publishes for shells whose sandbox hides its process
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShimBinding {
    pub process: String,
    pub handle: String,
    pub harness: String,
}

/// the binding files one shim wrote; [`Binding::remove`] deletes those that still hold its text
#[derive(Debug, Default)]
pub struct Binding {
    paths: Vec<String>,
    text: String,
}

impl Binding {
    pub fn remove(&mut self) {
        for path in self.paths.drain(..) {
            if read_owned_file(&path).is_ok_and(|text| text == self.text) {
                let _ = fs::remove_file(&path);
            }
        }
    }
}

/// publish the codex shim's harness key for shells whose sandbox hides its process
pub fn write_shim_binding(claim: &ShimBinding, env: &Env) -> Binding {
    let Some(pid) = binding_pid(&claim.process) else {
        return Binding::default();
    };
    if !BOUND_HARNESSES.contains(&claim.harness.as_str()) {
        return Binding::default();
    }
    let text = format!(
        "{{\"process\":{},\"handle\":{},\"harness\":{}}}",
        json_string(&claim.process),
        json_string(&claim.handle),
        json_string(&claim.harness)
    );
    let mut names = vec![format!("pid-{pid}")];
    if let Some(key) = env.get("SCP_SHIM_BINDING").filter(|k| binding_key(k)) {
        names.push(format!("key-{key}"));
    }
    let mut paths = Vec::new();
    for name in names {
        let dir = join(&[&relay_dir(env), "bindings"]);
        let path = join(&[&dir, &format!("{name}.json")]);
        if private_dir(&dir)
            .and_then(|()| write_private(&path, &text))
            .is_ok()
        {
            paths.push(path);
        }
    }
    Binding { paths, text }
}

/// what a launcher hands a muse process's shim and hooks in place of SCP_NAME, SCP_GRANT, SCP_SESSION and SCP_HARNESS_PID
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MuseLaunch {
    pub name: Option<String>,
    pub grant: Option<String>,
    pub under: Option<String>,
    pub session: Option<String>,
    pub launcher: Option<String>,
}

/// `^[A-Za-z0-9][A-Za-z0-9._:-]{0,127}$`
fn session_shaped(text: &str) -> bool {
    let b = text.as_bytes();
    (1..=128).contains(&b.len())
        && b[0].is_ascii_alphanumeric()
        && b.iter()
            .all(|c| c.is_ascii_alphanumeric() || b"._:-".contains(c))
}

/// what a launcher left for this muse process, when the file names exactly that process
pub fn read_muse_launch(key: &str, env: &Env, dir: Option<&str>) -> Option<MuseLaunch> {
    let pid = binding_pid(key)?;
    let base = dir.map(String::from).unwrap_or_else(|| relay_dir(env));
    let path = join(&[&base, "launch", &format!("muse-{pid}.json")]);
    let launch: Value = serde_json::from_str(&read_owned_file(&path).ok()?).ok()?;
    let launch = launch.as_object()?;
    if launch.get("process").and_then(Value::as_str) != Some(key) {
        return None;
    }
    let field = |name: &str, ok: &dyn Fn(&str) -> bool| {
        launch
            .get(name)
            .and_then(Value::as_str)
            .filter(|v| ok(v))
            .map(String::from)
    };
    Some(MuseLaunch {
        name: field("name", &valid_handle),
        grant: field("grant", &|v| !v.is_empty()),
        under: field("under", &|v| !v.is_empty()),
        session: field("session", &session_shaped),
        launcher: field("launcher", &|v| binding_pid(v).is_some()),
    })
}

/// a shim binding by launch key, else the first ancestor pid missing from the sandbox's process table
pub fn read_shim_binding(env: &Env, pid: i64, table: Option<&PsCommTable>) -> Option<ShimBinding> {
    // A Kimi shell can inherit both the Codex launch key and SCP_HARNESS from its parent.
    if table.is_none() && truthy(env, "KIMI_CODE_SESSION_ID").is_some() {
        return None;
    }
    let dir = relay_dir(env);
    let read = |name: &str, expected: Option<i64>| -> Option<ShimBinding> {
        let value: Value = serde_json::from_str(
            &read_owned_file(&join(&[&dir, "bindings", &format!("{name}.json")])).ok()?,
        )
        .ok()?;
        let process = value.get("process")?.as_str()?;
        let pid: f64 = binding_pid(process)?.parse().ok()?;
        let harness = value.get("harness").and_then(Value::as_str).unwrap_or("");
        let handle = value.get("handle")?.as_str()?;
        (pid > 1.0
            && expected.is_none_or(|e| e as f64 == pid)
            && BOUND_HARNESSES.contains(&harness)
            && valid_handle(handle))
        .then(|| ShimBinding {
            process: process.into(),
            handle: handle.into(),
            harness: harness.into(),
        })
    };
    if let Some(key) = env.get("SCP_SHIM_BINDING").filter(|k| binding_key(k))
        && let Some(binding) = read(&format!("key-{key}"), None)
    {
        return Some(binding);
    }
    let mut seen = HashSet::new();
    let mut pid = pid;
    while pid > 1 && seen.insert(pid) {
        match table.and_then(|t| t.get(&pid)) {
            None => return read(&format!("pid-{pid}"), Some(pid)),
            Some(entry) => pid = entry.ppid,
        }
    }
    None
}

/// `text.toLowerCase().replace(<runs of characters outside allowed>, "-")`
fn dash_runs(text: &str, allowed: &dyn Fn(char) -> bool) -> String {
    let mut out = String::with_capacity(text.len());
    let mut gap = false;
    for c in text.to_lowercase().chars() {
        if allowed(c) {
            out.push(c);
            gap = false;
        } else if !gap {
            out.push('-');
            gap = true;
        }
    }
    out
}

/// a harness name the relay accepts: lowercase, invalid characters to `-`; `fallback` when nothing is left
pub fn normalize_harness(raw: Option<&str>, fallback: &str) -> String {
    let name = dash_runs(raw.unwrap_or(""), &|c| {
        c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-'
    });
    let name: String = name.trim_start_matches('-').chars().take(32).collect();
    let name = name.trim_end_matches('-');
    if name == "claude" {
        return "claude-code".into();
    }
    if valid_harness(name) {
        name.into()
    } else {
        fallback.into()
    }
}

/// `--harness` or $SCP_HARNESS, else the detected harness, else `fallback`
pub fn resolve_harness(explicit: Option<&str>, env: &Env, fallback: &str) -> String {
    match explicit
        .or(env.get("SCP_HARNESS").map(String::as_str))
        .filter(|n| !n.is_empty())
    {
        Some(named) => normalize_harness(Some(named), fallback),
        None => detect_harness(env)
            .map(String::from)
            .unwrap_or_else(|| normalize_harness(Some(fallback), "mcp")),
    }
}

/// the directory holding `.git` (a repository or a linked worktree) at or above `cwd`
pub fn git_toplevel(cwd: &str) -> Option<String> {
    let mut dir = resolve(&safe_cwd(), cwd);
    loop {
        if fs::metadata(join(&[&dir, ".git"])).is_ok() {
            return Some(dir);
        }
        let up = dirname(&dir);
        if up == dir {
            return None;
        }
        dir = up;
    }
}

pub(crate) fn handle_prefix(raw: &str, limit: usize) -> String {
    let handle = dash_runs(raw, &|c| {
        c.is_ascii_lowercase() || c.is_ascii_digit() || "._-".contains(c)
    });
    let handle =
        handle.trim_start_matches(|c: char| !(c.is_ascii_lowercase() || c.is_ascii_digit()));
    let handle: String = handle.chars().take(limit).collect();
    match handle.trim_end_matches(['-', '.']) {
        "" => "agent".into(),
        prefix => prefix.into(),
    }
}

/// a valid handle from free text, reserved names suffixed with '-agent'
pub fn to_handle(raw: &str) -> String {
    let mut handle = handle_prefix(raw, 63);
    if !valid_handle(&handle) {
        handle = format!("{}-agent", handle.chars().take(56).collect::<String>());
    }
    handle
}

pub(crate) fn short_name(harness: &str) -> &str {
    if harness == "claude-code" {
        "claude"
    } else {
        harness
    }
}

/// `<harness short>-<worktree>`: the worktree is the git toplevel's directory name, else the cwd's
pub fn derive_handle(harness: &str, cwd: &str) -> String {
    let top = git_toplevel(cwd).unwrap_or_else(|| resolve(&safe_cwd(), cwd));
    let base = basename(&top);
    to_handle(&format!(
        "{}-{}",
        short_name(harness),
        if base.is_empty() { "root" } else { base }
    ))
}

/// the first `count` UTF-16 units of `text`
fn utf16_prefix(text: &str, count: usize) -> String {
    String::from_utf16_lossy(&text.encode_utf16().take(count).collect::<Vec<_>>())
}

/// the first attached folder, else the local Cowork session id
pub fn cowork_handle(env: &Env) -> String {
    let raw = env
        .get("CLAUDE_CODE_WORKSPACE_HOST_PATHS")
        .map(String::as_str)
        .unwrap_or("");
    let paths: Vec<Value> = if js_trim(raw).starts_with('[') {
        match serde_json::from_str::<Value>(raw) {
            Ok(Value::Array(items)) => items,
            _ => Vec::new(),
        }
    } else {
        raw.split(':').map(|p| Value::String(p.into())).collect()
    };
    let first = paths
        .iter()
        .filter_map(Value::as_str)
        .find(|p| !js_trim(p).is_empty());
    let folder = first
        .map(|p| basename(p.trim_end_matches(['\\', '/'])).to_string())
        .unwrap_or_default();
    let session = env
        .get("CLAUDE_CODE_SESSION_ID")
        .map(|s| utf16_prefix(s, 8))
        .filter(|s| !s.is_empty());
    let name = if !folder.is_empty() {
        folder
    } else {
        session.unwrap_or_else(|| "session".into())
    };
    to_handle(&format!("cowork-{name}"))
}

/// `^[a-z0-9][a-z0-9._-]{0,31}$`
fn label_key(key: &str) -> bool {
    let b = key.as_bytes();
    let plain = |c: &u8| c.is_ascii_lowercase() || c.is_ascii_digit();
    (1..=32).contains(&b.len()) && plain(&b[0]) && b.iter().all(|c| plain(c) || b"._-".contains(c))
}

/// `k=v,k=v` with invalid keys dropped
pub fn parse_labels(value: Option<&str>) -> Map<String, Value> {
    let mut labels = Map::new();
    for pair in value.unwrap_or("").split(',') {
        let Some(eq) = pair.find('=').filter(|eq| *eq > 0) else {
            continue;
        };
        let key = js_trim(&pair[..eq]);
        if label_key(key) {
            labels.insert(key.into(), Value::String(js_trim(&pair[eq + 1..]).into()));
        }
    }
    sorted(labels)
}

/// A map in key order, however the build orders `serde_json::Map`.
fn sorted(map: Map<String, Value>) -> Map<String, Value> {
    let mut entries: Vec<_> = map.into_iter().collect();
    entries.sort_by(|a, b| a.0.cmp(&b.0));
    entries.into_iter().collect()
}

fn system_hostname() -> String {
    if cfg!(target_os = "macos")
        && let Some(name) = crate::ps::capture(
            &["scutil", "--get", "LocalHostName"],
            None,
            Some(2000),
            None,
        )
        && !js_trim(&name).is_empty()
    {
        return js_trim(&name).to_string();
    }
    let mut buffer = [0u8; 256];
    if unsafe { libc::gethostname(buffer.as_mut_ptr().cast(), buffer.len()) } != 0 {
        return String::new();
    }
    let end = buffer.iter().position(|c| *c == 0).unwrap_or(buffer.len());
    String::from_utf8_lossy(&buffer[..end]).into_owned()
}

/// this machine's name, read once (`thisHostname`)
pub fn this_hostname() -> &'static str {
    static HOST: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    HOST.get_or_init(system_hostname)
}

/// the lowercased first label of this machine's name: agents' machine label
pub fn short_hostname() -> String {
    let name = this_hostname();
    let first = name.split('.').next().unwrap_or("");
    let short = dash_runs(first, &|c| {
        c.is_ascii_lowercase() || c.is_ascii_digit() || "._-".contains(c)
    });
    if short.is_empty() {
        "unknown".into()
    } else {
        short
    }
}

/// $SCP_LABELS plus `machine=<short hostname>` unless it names a machine itself
pub fn labels_for(env: &Env, host: &dyn Fn() -> String) -> Map<String, Value> {
    let mut labels = parse_labels(env.get("SCP_LABELS").map(String::as_str));
    if !labels.contains_key("machine") {
        labels.insert("machine".into(), Value::String(host()));
    }
    sorted(labels)
}

/// `env:<$SCP_SESSION>`, never shaped like a process key, else the process key
pub fn session_key(env: &Env, harness_process: &str) -> String {
    match truthy(env, "SCP_SESSION") {
        Some(session) => format!("env:{session}"),
        None => harness_process.into(),
    }
}

/// the provider's hook format for hosted and desktop sessions
pub fn hook_format<'a>(claimed: &'a str, provider: &'a str) -> &'a str {
    let harness = if claimed == T3CODE { provider } else { claimed };
    match harness {
        "claude-desktop" | "claude-cowork" => "claude-code",
        "codex-desktop" => "codex",
        _ => harness,
    }
}

/// the session label shared by shims, hooks and shells
pub fn harness_variant(
    detected: &str,
    env: &Env,
    pid: i64,
    table: &dyn Fn() -> Table,
    hosted: Option<&dyn Fn(i64) -> bool>,
) -> String {
    let provider = hook_format(detected, detected);
    if provider == "codex" || provider == "claude-code" {
        let is_hosted = match hosted {
            Some(hosted) => hosted(pid),
            None => t3_hosted(env, pid, table),
        };
        if is_hosted {
            return T3CODE.into();
        }
    }
    if provider == "claude-code" {
        if detected == "claude-cowork" || cowork_live(env) {
            return "claude-cowork".into();
        }
        if detected == "claude-desktop" || is(env, "CLAUDE_CODE_ENTRYPOINT", "claude-desktop") {
            return "claude-desktop".into();
        }
    }
    if provider == "codex" && (detected == "codex-desktop" || codex_desktop(env, pid, table)) {
        return "codex-desktop".into();
    }
    provider.into()
}

/// what a claim is made from: flags, the environment and how to read the process table
#[derive(Clone)]
pub struct IdentityInput {
    pub state_dir: Option<String>,
    pub as_: Option<String>,
    pub harness: Option<String>,
    /// the harness when none is named or detected
    pub fallback_harness: String,
    pub cwd: String,
    pub env: Env,
    pub harness_pid: Rc<dyn Fn(&str) -> i64>,
    /// the harness the harness process runs, for a claim that names none and detects none
    pub infer_harness: Option<Rc<dyn Fn(i64) -> Option<String>>>,
    pub start_of: Option<Rc<dyn Fn(i64) -> Option<String>>>,
    /// process keys of the harness and its ancestors (default [`lineage`])
    pub lineage_of: Option<Rc<dyn Fn(i64) -> Vec<String>>>,
    /// a Claude Code hook's payload session id, or a codex hook's thread id
    pub harness_session: Option<String>,
    pub t3_hosted: Option<Rc<dyn Fn(i64) -> bool>>,
    /// process table shared by hosted harness detection and lineage
    pub ps_table: Option<Rc<dyn Fn() -> Table>>,
}

/// a Codex thread id: a UUID of any version
pub fn codex_thread(text: &str) -> bool {
    let b = text.as_bytes();
    b.len() == 36
        && b.iter().enumerate().all(|(i, c)| {
            if [8, 13, 18, 23].contains(&i) {
                *c == b'-'
            } else {
                c.is_ascii_hexdigit()
            }
        })
}

/// the session key prefix of a codex thread claimed by its id
pub const CODEX_THREAD_KEY: &str = "codex:";

/// the session a Claude Code command line forks: with `--fork-session`, the id `--resume` (`-r`) names, or the `<id>.jsonl` transcript
/// path it names
pub fn fork_origin(args: Option<&str>) -> Option<String> {
    let words = args.map(crate::ps::js_words).unwrap_or_default();
    if !words.contains(&"--fork-session") {
        return None;
    }
    for (i, word) in words.iter().enumerate() {
        let value = match word.strip_prefix("--resume=") {
            Some(value) => Some(value),
            None if *word == "--resume" || *word == "-r" => words.get(i + 1).copied(),
            None => None,
        };
        let Some(value) = value.filter(|v| !v.starts_with('-')) else {
            continue;
        };
        return resumed_session(value);
    }
    None
}

/// the session a resume value names: an id, or the id of a `<id>.jsonl` transcript path
fn resumed_session(value: &str) -> Option<String> {
    let base = basename(value);
    let id = base.strip_suffix(".jsonl").unwrap_or(base);
    session_shaped(id).then(|| id.to_string())
}

/// what Claude Code's daemon was asked to start a background session with: who asked (`source`) and the session a forking resume
/// continues
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaudeDispatch {
    pub source: Option<String>,
    pub origin: Option<String>,
}

/// the dispatch of background session `session` in Claude Code's daemon roster (`daemon/roster.json` under `$CLAUDE_CONFIG_DIR`, else
/// `~/.claude`). Its `source` is what Claude Code also passes as `CLAUDE_BG_SOURCE`, and the command line of a session that claimed a spare
/// keeps naming the spare, so this is where both outlive the environment Claude Code no longer hands its hooks and shells
pub fn claude_dispatch(env: &Env, session: &str) -> Option<ClaudeDispatch> {
    let root = match truthy(env, "CLAUDE_CONFIG_DIR") {
        Some(dir) => dir.to_string(),
        None => join(&[truthy(env, "HOME")?, ".claude"]),
    };
    let text = read_owned_file(&join(&[&root, "daemon", "roster.json"])).ok()?;
    let roster: Value = serde_json::from_str(&text).ok()?;
    let dispatch = roster
        .get("workers")?
        .as_object()?
        .values()
        .filter(|w| w.get("sessionId").and_then(Value::as_str) == Some(session))
        .find_map(|w| w.get("dispatch")?.as_object())?;
    let launch = dispatch.get("launch");
    let field = |key: &str| launch.and_then(|l| l.get(key));
    let origin = (field("mode").and_then(Value::as_str) == Some("resume")
        && field("fork").and_then(Value::as_bool) == Some(true))
    .then(|| field("sessionId").and_then(Value::as_str))
    .flatten()
    .and_then(resumed_session);
    Some(ClaudeDispatch {
        source: dispatch
            .get("source")
            .and_then(Value::as_str)
            .map(String::from),
        origin,
    })
}

/// whether this Claude Code session is the background session its terminal session was moved to: its environment says so, or its daemon
/// `dispatch`, as Claude Code may drop those variables from what its hooks and shells inherit
pub fn background_handoff(env: &Env, dispatch: Option<&ClaudeDispatch>) -> bool {
    (is(env, "CLAUDE_CODE_SESSION_KIND", "bg") && is(env, "CLAUDE_BG_SOURCE", "slash"))
        || dispatch.is_some_and(|d| d.source.as_deref() == Some("slash"))
}

/// whether a hook's or a join's claim only joins what its session owns: a daemon-hosted Claude Code session's hook has the daemon's environment
/// and a command line that names no session, so it cannot tell whose endpoint it is, and its tool surface makes or takes it back. Claude Code
/// may drop `CLAUDE_CODE_SESSION_KIND` from what its hooks and shells inherit, so a harness process that runs as a background spare (`args`,
/// its command line) is one too
pub fn joins_only(env: &Env, format: &str, args: Option<&str>) -> bool {
    format == "claude-code" && (is(env, "CLAUDE_CODE_SESSION_KIND", "bg") || background_spare(args))
}

/// whether a Claude Code command line is a background spare's, claimed or not
pub fn background_spare(args: Option<&str>) -> bool {
    args.is_some_and(|args| {
        args.split(crate::render::js_space)
            .any(|word| word == "--bg-spare" || word.starts_with("--bg-spare="))
    })
}

/// An immediate identity when there is no connection to observe.
pub fn relay_identity(input: &IdentityInput) -> Claim {
    let mut claim = initial_claim(input, code_handles(&input.env));
    if !claim.contains_key("handle") {
        let handle = client_handle(&claim, &input.env);
        claim.insert("handle".into(), Value::String(handle));
    }
    claim
}

struct SessionSource {
    keys: &'static [&'static str],
    valid: fn(&str) -> bool,
}

fn session_source(harness: &str) -> Option<SessionSource> {
    match hook_format(harness, harness) {
        "claude-code" => Some(SessionSource {
            keys: &["CLAUDE_CODE_SESSION_ID"],
            valid: session_shaped,
        }),
        "codex" => Some(SessionSource {
            keys: &["CODEX_THREAD_ID", "SCP_CODEX_THREAD"],
            valid: codex_thread,
        }),
        _ => None,
    }
}

pub fn draws_code(harness: &str) -> bool {
    matches!(
        normalize_harness(Some(harness), "mcp").as_str(),
        "claude-code" | "claude-desktop"
    )
}

/// A missing handle waits for the broker connection in code mode.
pub fn initial_claim(input: &IdentityInput, codes: bool) -> Claim {
    initial_identity(input, codes).0
}

/// A T3 Code session follows its provider.
pub fn initial_identity(input: &IdentityInput, codes: bool) -> (Claim, bool) {
    let env = &input.env;
    let resolved = resolve_harness(input.harness.as_deref(), env, &input.fallback_harness);
    let pid = (input.harness_pid)(&resolved);
    let inferred = if GENERIC_HARNESSES.contains(&resolved.as_str()) {
        input
            .infer_harness
            .as_ref()
            .and_then(|infer| infer(pid))
            .filter(|h| !h.is_empty())
    } else {
        None
    };
    let detected = inferred.unwrap_or_else(|| resolved.clone());
    let provider = hook_format(&detected, &detected);
    let table: OnceCell<Table> = OnceCell::new();
    let ps = || -> Table {
        table
            .get_or_init(|| match &input.ps_table {
                Some(read) => read(),
                None => read_ps_table(PS_TIMEOUT_MS).map(Rc::new),
            })
            .clone()
    };
    let hosted = input
        .t3_hosted
        .as_ref()
        .map(|h| h.as_ref() as &dyn Fn(i64) -> bool);
    let harness = harness_variant(&detected, env, pid, &ps, hosted);
    let codes = codes
        && draws_code(if harness == T3CODE {
            &detected
        } else {
            &harness
        });
    let cwd = if input.cwd.starts_with('/') {
        input.cwd.clone()
    } else {
        resolve(&safe_cwd(), &input.cwd)
    };
    let own = match &input.start_of {
        Some(start_of) => process_key(pid, start_of.as_ref()),
        None => process_key(pid, &ps_start),
    };
    let launched = if harness == "muse"
        && truthy(env, "SCP_NAME").is_none()
        && truthy(env, "SCP_GRANT").is_none()
    {
        read_muse_launch(&own, env, input.state_dir.as_deref())
    } else {
        None
    };
    let named = input
        .as_
        .clone()
        .or_else(|| env.get("SCP_NAME").cloned())
        .or_else(|| launched.as_ref().and_then(|l| l.name.clone()));
    let derived = named.is_none();
    let handle = named.or_else(|| {
        (!codes).then(|| {
            if harness == "claude-cowork" {
                cowork_handle(env)
            } else {
                derive_handle(&harness, &cwd)
            }
        })
    });
    let grant = truthy(env, "SCP_GRANT")
        .map(String::from)
        .or_else(|| launched.as_ref().and_then(|l| l.grant.clone()));
    let under = truthy(env, "SCP_UNDER")
        .map(String::from)
        .or_else(|| launched.as_ref().and_then(|l| l.under.clone()));
    let launcher = launched.as_ref().and_then(|l| l.launcher.clone());
    let harness_process = launcher.clone().unwrap_or_else(|| own.clone());
    let claimed = launcher
        .as_deref()
        .and_then(binding_pid)
        .and_then(|p| p.parse::<i64>().ok())
        .unwrap_or(pid);
    let session_env;
    let key_env = match launched.as_ref().and_then(|l| l.session.clone()) {
        Some(session) => {
            let mut copy = env.clone();
            copy.insert("SCP_SESSION".into(), session);
            session_env = copy;
            &session_env
        }
        None => env,
    };
    let keys = match &input.lineage_of {
        Some(lineage_of) => lineage_of(claimed),
        None => ps().map(|t| lineage(claimed, &t)).unwrap_or_default(),
    };
    let harness_session = session_source(provider).and_then(|source| {
        input
            .harness_session
            .iter()
            .chain(source.keys.iter().filter_map(|key| env.get(*key)))
            .find(|id| (source.valid)(id))
            .cloned()
    });
    let args_of = |at: i64| ps().and_then(|t| t.get(&at).map(|e| e.args.clone()));
    let claude_args = if provider == "claude-code" {
        args_of(pid)
    } else {
        None
    };
    let dispatch = harness_session.as_deref().and_then(|session| {
        let args = claude_args.as_deref();
        (background_spare(args) || fork_origin(args).is_some())
            .then(|| claude_dispatch(env, session))
            .flatten()
    });
    let forked = if provider == "claude-code" {
        fork_origin(claude_args.as_deref())
            .or_else(|| dispatch.as_ref().and_then(|d| d.origin.clone()))
            .or_else(|| {
                truthy(env, "SCP_HARNESS_ORIGIN")
                    .filter(|id| session_shaped(id))
                    .map(String::from)
            })
    } else {
        None
    };
    let origin = forked.filter(|f| Some(f) != harness_session.as_ref());
    let threaded = harness_session.is_some()
        && (harness == "codex" || harness == "codex-desktop")
        && launched.is_none()
        && truthy(env, "SCP_SESSION").is_none()
        && truthy(env, "SCP_SHIM_BINDING").is_none()
        && (harness == "codex-desktop" || app_server(args_of(pid).as_deref()));

    let mut claim = Map::new();
    let text = |s: &str| Value::String(s.into());
    if let Some(handle) = handle {
        claim.insert("handle".into(), Value::String(handle));
    }
    claim.insert("harness".into(), text(&harness));
    claim.insert("cwd".into(), text(&cwd));
    let session = match (&harness_session, threaded) {
        (Some(id), true) => format!("{CODEX_THREAD_KEY}{id}"),
        _ => session_key(key_env, &harness_process),
    };
    claim.insert("session".into(), Value::String(session));
    claim.insert("process".into(), text(&harness_process));
    claim.insert(
        "labels".into(),
        Value::Object(labels_for(env, &short_hostname)),
    );
    if let Some(parent) = truthy(env, "SCP_PARENT") {
        claim.insert("parent".into(), text(parent));
    }
    if let Some(under) = under {
        claim.insert("under".into(), Value::String(under));
    }
    let bare = format!("pid:{pid}");
    let lineage: Vec<String> = if threaded {
        keys.into_iter()
            .filter(|k| *k != own && *k != bare)
            .collect()
    } else {
        keys
    };
    if threaded || !lineage.is_empty() {
        claim.insert(
            "lineage".into(),
            Value::Array(lineage.into_iter().map(Value::String).collect()),
        );
    }
    if let Some(grant) = grant {
        claim.insert("grant".into(), Value::String(grant));
    }
    if let Some(id) = harness_session {
        claim.insert("harness_session".into(), Value::String(id));
    }
    if let Some(origin) = origin {
        claim.insert("harness_origin".into(), Value::String(origin));
        if background_handoff(env, dispatch.as_ref()) {
            claim.insert("harness_handoff".into(), Value::Bool(true));
        }
    }
    mark_derived(&mut claim, derived);
    (claim, codes)
}

/// A failed observation must never stand in for an empty one.
pub enum Observation {
    Found(String),
    None,
    Unanswered(CallError),
}

impl Observation {
    pub fn apply(self, claim: &mut Claim) -> Result<(), CallError> {
        self.apply_with(claim, |claim| draw_handle(field(claim, "harness")))
    }

    fn apply_with(
        self,
        claim: &mut Claim,
        default: impl FnOnce(&Claim) -> String,
    ) -> Result<(), CallError> {
        let handle = match self {
            Self::Found(handle) => handle,
            Self::None => default(claim),
            Self::Unanswered(error) => return Err(error),
        };
        claim.insert("handle".into(), Value::String(handle));
        Ok(())
    }
}

pub fn observe_fields(claim: &Claim) -> Result<Map<String, Value>, CallError> {
    let process = field(claim, "process");
    if process.is_empty() {
        return Err(CallError::Io("the claim has no process to observe".into()));
    }
    let mut fields = Map::new();
    fields.insert("observe".into(), Value::Bool(true));
    fields.insert("self".into(), Value::Array(vec![Value::from(process)]));
    let session = field(claim, "harness_session");
    if !session.is_empty() {
        fields.insert("harness_session".into(), Value::from(session));
    }
    Ok(fields)
}

pub fn observation(claim: &Claim, reply: Result<Value, CallError>) -> Observation {
    let hello = match reply {
        Ok(hello) => hello,
        Err(CallError::Relay { code, message, .. })
            if code == "method_not_found" && message == "no method hello" =>
        {
            return Observation::None;
        }
        Err(error) => return Observation::Unanswered(error),
    };
    let invalid = || Observation::Unanswered(CallError::Io("invalid observation reply".into()));
    if !hello["capabilities"].is_array() {
        return invalid();
    }
    let endpoint = match hello.get("endpoint") {
        Some(Value::Null) => return Observation::None,
        Some(endpoint) => endpoint,
        None => return invalid(),
    };
    let harness = match endpoint.get("harness") {
        Some(Value::Null) => None,
        Some(Value::String(name)) if valid_harness(name) => Some(name.as_str()),
        _ => return invalid(),
    };
    let Some((_, handle)) = endpoint["address"]
        .as_str()
        .and_then(|address| address.rsplit_once('/'))
        .filter(|(prefix, handle)| !prefix.is_empty() && valid_handle(handle))
    else {
        return invalid();
    };
    if harness_fits(harness, field(claim, "harness")) {
        Observation::Found(handle.into())
    } else {
        Observation::None
    }
}

pub fn code_observer(dir: &str) -> Connect {
    let dir = std::path::PathBuf::from(dir);
    Rc::new(move || {
        let dir = dir.clone();
        Box::pin(async move { connect_within(&dir, None, CONNECT_BUDGET_MS).await })
    })
}

async fn lookup_claim(claim: &Claim, connect: &Connect) -> Observation {
    let budget = Duration::from_millis(CONNECT_BUDGET_MS);
    let request = async {
        let fields = observe_fields(claim)?;
        let client = connect().await?;
        client.hello(fields).await
    };
    match tokio::time::timeout(budget, request).await {
        Ok(reply) => observation(claim, reply),
        Err(_) => Observation::Unanswered(CallError::Io(
            "the relay broker did not answer in time".into(),
        )),
    }
}

fn client_handle(claim: &Claim, env: &Env) -> String {
    let harness = field(claim, "harness");
    let cwd = field(claim, "cwd");
    if crate::hook_settings::claude_hooks_installed(env, cwd) {
        draw_handle(harness)
    } else {
        derive_handle(harness, cwd)
    }
}

pub async fn resolve_code_claim(
    claim: &mut Claim,
    connect: &Connect,
    env: &Env,
) -> Result<(), CallError> {
    if claim.contains_key("handle") || claim.get("derived") != Some(&Value::Bool(true)) {
        return Ok(());
    }
    let answer = lookup_claim(claim, connect).await;
    answer.apply_with(claim, |claim| client_handle(claim, env))
}

/// a generated handle: `derived: true`, else no key
fn mark_derived(claim: &mut Claim, derived: bool) {
    if derived {
        claim.insert("derived".into(), Value::Bool(true));
    }
}

/// `$SCP_WAKE_TICKET` as a claim's `ticket`: a waker that revives a session hands it to the session's shim
pub fn wake_ticket(env: &Env) -> Option<String> {
    let ticket = env.get("SCP_WAKE_TICKET")?;
    let hex = ticket.strip_prefix("kwt_")?;
    (hex.len() == 64
        && hex
            .bytes()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c)))
    .then(|| ticket.clone())
}

/// Only direct local clients add evidence to the final claim.
pub fn attach_process_key(claim: &mut Claim, env: &Env) {
    if !is(env, "SCP_TRANSPORT", "cloud")
        && field(claim, "harness") == "claude-code"
        && !claim.contains_key("subagent")
        && !field(claim, "session").starts_with("sub:")
        && let Some(pid) = crate::ps::start_key::full_pid(field(claim, "process"))
        && let Some(key) = crate::ps::start_hint(pid)
    {
        claim.insert("process_key".into(), Value::String(key));
    }
}

/// A broker validating the closed 1.2 hello schema can refuse the optional hint.
pub async fn hello_with_process_key<T, F>(
    mut fields: Map<String, Value>,
    send: impl Fn(Map<String, Value>) -> F,
) -> Result<T, CallError>
where
    F: std::future::Future<Output = Result<T, CallError>>,
{
    if !fields.contains_key("process_key")
        && fields
            .get("claim")
            .and_then(|c| c.get("process_key"))
            .is_none()
    {
        return send(fields).await;
    }
    let reply = send(fields.clone()).await;
    if matches!(&reply, Err(CallError::Relay { code, .. }) if code == ErrorCode::InvalidParams.as_str())
    {
        fields.remove("process_key");
        if let Some(claim) = fields.get_mut("claim").and_then(Value::as_object_mut) {
            claim.remove("process_key");
        }
        eprintln!("{CLI_NAME}: hello returned invalid_params, retrying without process_key");
        return send(fields).await;
    }
    reply
}

/// a claim field as text
pub fn field<'a>(claim: &'a Claim, key: &str) -> &'a str {
    claim.get(key).and_then(Value::as_str).unwrap_or("")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn only_invalid_params_retries_a_hinted_hello_once() {
        use serde_json::json;
        use std::cell::RefCell;

        for (hinted, plain) in [
            (
                json!({"claim":{"process":"pid:7:start","process_key":"pid:7:u1"},"transient":true}),
                json!({"claim":{"process":"pid:7:start"},"transient":true}),
            ),
            (
                json!({"resume":"token","process":"pid:7:start","process_key":"pid:7:u1"}),
                json!({"resume":"token","process":"pid:7:start"}),
            ),
        ] {
            for (request, code, retry) in [
                (&hinted, "invalid_params", true),
                (&hinted, "unauthorized", false),
                (&plain, "invalid_params", false),
            ] {
                let sent = RefCell::new(Vec::new());
                let result =
                    hello_with_process_key(request.as_object().unwrap().clone(), |fields| {
                        sent.borrow_mut().push(Value::Object(fields));
                        std::future::ready(Err::<(), _>(CallError::relay(code, "refused")))
                    })
                    .await;
                assert_eq!(result, Err(CallError::relay(code, "refused")));
                let mut expected = vec![request.clone()];
                if retry {
                    expected.push(plain.clone());
                }
                assert_eq!(sent.into_inner(), expected);
            }
        }
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn hint_preserves_the_claimed_spelling() {
        let pid = std::process::id();
        let process = format!("pid:{pid}:Mon-Jan-1-00:00:00-2024");
        let mut claim =
            serde_json::json!({"process":process, "session":process, "harness":"claude-code"})
                .as_object()
                .unwrap()
                .clone();
        attach_process_key(&mut claim, &env(&[("SCP_TRANSPORT", "cloud")]));
        assert!(!claim.contains_key("process_key"));
        attach_process_key(&mut claim, &Env::new());
        assert_eq!(
            field(&claim, "process_key"),
            crate::ps::observe_start(pid).unwrap().key
        );
        assert_eq!(field(&claim, "process"), process);
        assert_eq!(field(&claim, "session"), process);
        claim.remove("process_key");
        claim.insert("process".into(), Value::String(format!("pid:{pid}")));
        attach_process_key(&mut claim, &Env::new());
        assert!(!claim.contains_key("process_key"));
        claim.insert("process".into(), Value::String(process));
        claim.insert("harness".into(), Value::String("cli".into()));
        attach_process_key(&mut claim, &Env::new());
        assert!(!claim.contains_key("process_key"));
    }

    fn env(pairs: &[(&str, &str)]) -> Env {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    #[test]
    fn a_background_spare_command_line_makes_a_claude_claim_join_only() {
        let spare = Some("claude bg-spare --bg-spare /tmp/d/a.claim.sock");
        assert!(joins_only(
            &env(&[("CLAUDE_CODE_SESSION_KIND", "bg")]),
            "claude-code",
            None
        ));
        assert!(joins_only(&Env::new(), "claude-code", spare));
        assert!(joins_only(
            &Env::new(),
            "claude-code",
            Some("/opt/claude/versions/2.1.332 --bg-spare=/tmp/d/b.claim.sock")
        ));
        assert!(!joins_only(
            &Env::new(),
            "claude-code",
            Some("claude --resume abc")
        ));
        assert!(!joins_only(&Env::new(), "claude-code", None));
        assert!(!joins_only(&Env::new(), "codex", spare));
    }

    fn input(env: Env, cwd: &str) -> IdentityInput {
        IdentityInput {
            state_dir: None,
            as_: None,
            harness: None,
            fallback_harness: "mcp".into(),
            cwd: cwd.into(),
            env,
            harness_pid: Rc::new(|_| 4242),
            infer_harness: None,
            start_of: Some(Rc::new(|_| Some("Mon-Jan-1-00:00:00-2026".into()))),
            lineage_of: Some(Rc::new(|pid| {
                vec![
                    format!("pid:{pid}:Mon-Jan-1-00:00:00-2026"),
                    "pid:1000:x".into(),
                ]
            })),
            harness_session: None,
            t3_hosted: Some(Rc::new(|_| false)),
            ps_table: Some(Rc::new(|| None)),
        }
    }

    #[test]
    fn harness_names() {
        assert_eq!(normalize_harness(Some("Claude"), "x"), "claude-code");
        assert_eq!(normalize_harness(Some("--My Harness!!"), "x"), "my-harness");
        assert_eq!(normalize_harness(Some("___"), "x"), "x");
        assert_eq!(
            resolve_harness(None, &env(&[("CLAUDECODE", "1")]), "mcp"),
            "claude-code"
        );
        assert_eq!(
            resolve_harness(Some(""), &env(&[("SCP_HARNESS", "codex")]), "mcp"),
            "mcp"
        );
        assert_eq!(
            resolve_harness(None, &env(&[("SCP_HARNESS", "codex")]), "mcp"),
            "codex"
        );
        assert_eq!(
            detect_harness(&env(&[
                ("CODEX_SANDBOX", "seatbelt"),
                ("SCP_HARNESS_DETECT", "0")
            ])),
            None
        );
    }

    #[test]
    fn other_markers_take_precedence_over_an_inherited_kimi_session() {
        let kimi = ("KIMI_CODE_SESSION_ID", "session_k");
        assert_eq!(detect_harness(&env(&[kimi])), Some("kimi"));
        assert_eq!(
            detect_harness(&env(&[kimi, ("CLAUDECODE", "0")])),
            Some("kimi")
        );
        assert_eq!(detect_harness(&env(&[("KIMI_CODE_SESSION_ID", "")])), None);
        for (key, value, harness) in [
            ("GROK_SESSION_ID", "g", "grok"),
            ("GROK_HOOK_EVENT", "post_tool_use", "grok"),
            ("MUSE_SESSION_ID", "m", "muse"),
            ("OPENCODE", "1", "opencode"),
            ("ANTIGRAVITY_AGENT", "1", "agy"),
            ("ANTIGRAVITY_CONVERSATION_ID", "c1", "agy"),
            ("CLAUDECODE", "1", "claude-code"),
            ("CODEX_THREAD_ID", "t", "codex"),
            ("CLAUDE_CODE_IS_COWORK", "1", "claude-code"),
            ("CLAUDE_CODE_ENTRYPOINT", "remote_cowork", "claude-code"),
        ] {
            assert_eq!(
                detect_harness(&env(&[kimi, (key, value)])),
                Some(harness),
                "{key}"
            );
        }
        for sandbox in [
            ("CODEX_SANDBOX", "seatbelt"),
            ("CODEX_SANDBOX_NETWORK_DISABLED", "1"),
        ] {
            assert_eq!(detect_harness(&env(&[kimi, sandbox])), Some("codex"));
            assert_eq!(
                detect_harness(&env(&[kimi, sandbox, ("SCP_HARNESS_DETECT", "0")])),
                Some("kimi")
            );
        }
    }

    #[test]
    fn kimi_uses_the_nearest_harness_then_codex_markers_when_hidden() {
        let kimi = ("KIMI_CODE_SESSION_ID", "k");
        let disabled = ("SCP_HARNESS_DETECT", "0");
        for marker in [
            ("CODEX_THREAD_ID", "t"),
            ("CODEX_SANDBOX", "seatbelt"),
            ("CODEX_SANDBOX_NETWORK_DISABLED", "1"),
        ] {
            let both = env(&[kimi, marker]);
            assert!(codex_shell(&both, None));
            assert!(!codex_shell(&env(&[kimi, marker, disabled]), None));
            assert!(!codex_shell(&both, Some("kimi")));
            let empty = env(&[marker, ("KIMI_CODE_SESSION_ID", "")]);
            assert!(codex_shell(&empty, Some("kimi")));
            assert!(codex_shell(&env(&[marker]), Some("claude-code")));
        }
        for harness in ["codex", "codex-desktop"] {
            let explicit = ("SCP_HARNESS", harness);
            assert!(codex_shell(&env(&[kimi, explicit]), None));
            assert!(!codex_shell(&env(&[kimi, explicit]), Some("kimi")));
            assert!(codex_shell(&env(&[kimi]), Some(harness)));
            assert!(codex_shell(&env(&[kimi, disabled]), Some(harness)));
            assert!(!codex_shell(
                &env(&[kimi, explicit, disabled]),
                Some("kimi")
            ));
            assert!(codex_shell(&env(&[kimi, explicit, disabled]), None));
        }
    }

    #[test]
    fn a_t3code_walk_with_a_kimi_session_uses_the_provider_markers() {
        let kimi = ("KIMI_CODE_SESSION_ID", "k");
        let thread = ("CODEX_THREAD_ID", "t");
        let explicit = ("SCP_HARNESS", "codex");
        let claude = ("CLAUDECODE", "1");
        assert!(codex_shell(&env(&[kimi, thread]), Some(T3CODE)));
        assert!(codex_shell(&env(&[kimi, explicit]), Some(T3CODE)));
        assert!(!codex_shell(&env(&[kimi, claude, thread]), Some(T3CODE)));
        assert!(!codex_shell(&env(&[kimi]), Some(T3CODE)));
    }

    #[test]
    fn handles() {
        assert_eq!(to_handle("Hello World"), "hello-world");
        assert_eq!(to_handle("..."), "agent");
        assert_eq!(to_handle("me"), "me-agent");
        assert_eq!(to_handle(&"a".repeat(80)).len(), 63);
        assert_eq!(
            cowork_handle(&env(&[(
                "CLAUDE_CODE_WORKSPACE_HOST_PATHS",
                "[\"/x/My Proj/\"]"
            )])),
            "cowork-my-proj"
        );
        assert_eq!(
            cowork_handle(&env(&[("CLAUDE_CODE_SESSION_ID", "ABCDEFGHIJ")])),
            "cowork-abcdefgh"
        );
        assert_eq!(
            cowork_handle(&env(&[("CLAUDE_CODE_WORKSPACE_HOST_PATHS", "[bad")])),
            "cowork-session"
        );
    }

    #[test]
    fn labels() {
        let labels = labels_for(&env(&[("SCP_LABELS", " team = a ,=x,Bad=y,ok=")]), &|| {
            "host".into()
        });
        assert_eq!(
            serde_json::to_string(&labels).unwrap(),
            r#"{"machine":"host","ok":"","team":"a"}"#
        );
        let named = labels_for(&env(&[("SCP_LABELS", "machine=m")]), &|| "host".into());
        assert_eq!(named["machine"], "m");
    }

    #[test]
    fn forks() {
        assert_eq!(
            fork_origin(Some("claude --fork-session -r abc")).as_deref(),
            Some("abc")
        );
        assert_eq!(
            fork_origin(Some("claude --fork-session --resume=/x/abc.jsonl")).as_deref(),
            Some("abc")
        );
        assert_eq!(fork_origin(Some("claude --resume abc")), None);
        assert_eq!(fork_origin(Some("claude --fork-session --resume -x")), None);
    }

    #[test]
    fn threads_and_tickets() {
        assert!(codex_thread("0199a1b2-c3d4-7e8f-9a0b-1c2d3e4f5a6b"));
        assert!(codex_thread("0199A1B2-C3D4-7E8F-9A0B-1C2D3E4F5A6B"));
        assert!(!codex_thread("0199a1b2c3d47e8f9a0b1c2d3e4f5a6b"));
        let ticket = format!("kwt_{}", "a".repeat(64));
        assert_eq!(
            wake_ticket(&env(&[("SCP_WAKE_TICKET", &ticket)])),
            Some(ticket)
        );
        assert_eq!(wake_ticket(&env(&[("SCP_WAKE_TICKET", "kwt_x")])), None);
    }

    #[tokio::test]
    async fn the_observer_retries_a_live_broker_whose_socket_appears_late() {
        tokio::task::LocalSet::new()
            .run_until(async {
                let dir = std::env::temp_dir().join(format!("scp-observe-{}", std::process::id()));
                private_dir(dir.to_str().unwrap()).unwrap();
                fs::write(dir.join("broker.lock"), std::process::id().to_string()).unwrap();
                let connect = code_observer(dir.to_str().unwrap());
                let (client, _listener) = tokio::join!(connect(), async {
                    tokio::time::sleep(Duration::from_millis(60)).await;
                    std::os::unix::net::UnixListener::bind(crate::client::socket_path(&dir))
                        .unwrap()
                });
                client.unwrap().close();
                fs::remove_dir_all(dir).unwrap();
            })
            .await;
    }

    #[test]
    fn only_a_definite_observation_can_supply_a_handle() {
        use serde_json::json;
        let claim = initial_claim(&input(env(&[("CLAUDECODE", "1")]), "/fern"), true);
        assert!(!claim.contains_key("handle"));
        assert_eq!(claim["derived"], true);
        for reply in [
            Ok(json!(null)),
            Ok(json!({"endpoint":null})),
            Ok(json!({"capabilities":[]})),
            Ok(json!({"capabilities":[],"endpoint":{"address":"local/kept"}})),
            Ok(json!({"capabilities":[],"endpoint":{"address":"local/kept","harness":"bad name"}})),
            Ok(json!({"capabilities":[],"endpoint":{"address":"kept","harness":"mcp"}})),
            Ok(json!({"capabilities":[],"endpoint":{"address":"local/me","harness":"mcp"}})),
            Err(CallError::relay("unauthorized", "no method hello")),
            Err(CallError::relay("method_not_found", "other")),
            Err(CallError::Io("closed".into())),
        ] {
            let mut pending = claim.clone();
            assert!(observation(&claim, reply).apply(&mut pending).is_err());
            assert_eq!(pending, claim);
        }
        for reply in [
            Ok(json!({"capabilities":[],"endpoint":null})),
            Err(CallError::relay("method_not_found", "no method hello")),
            Ok(json!({"capabilities":[],"endpoint":{"address":"local/kept","harness":"grok"}})),
        ] {
            let mut pending = claim.clone();
            observation(&claim, reply).apply(&mut pending).unwrap();
            assert!(crate::agent_code::code_label(field(&pending, "handle")).is_some());
        }
    }

    #[test]
    fn different_codex_hosts_are_distinct_harnesses() {
        let mut i = input(Env::new(), "/fern");
        i.harness = Some("codex".into());
        let claim = initial_claim(&i, true);
        for harness in ["codex-desktop", "t3code"] {
            let reply = serde_json::json!({
                "capabilities":[], "endpoint":{"harness":harness,"address":"local/kept"}
            });
            assert!(matches!(observation(&claim, Ok(reply)), Observation::None));
        }
    }

    #[test]
    fn only_claude_code_draws_independently_of_session_ids() {
        let cases: std::collections::HashMap<String, bool> = serde_json::from_str(include_str!(
            "../../../packages/cli/src/testing/fixtures/draws-code.json"
        ))
        .unwrap();
        let mut i = input(Env::new(), "/fern");
        for (harness, draws) in cases {
            assert_eq!(draws_code(&harness), draws, "{harness}");
            i.harness = Some(harness);
            i.harness_session = None;
            let (claim, codes) = initial_identity(&i, true);
            assert_eq!(codes, draws);
            assert_eq!(claim.contains_key("handle"), !draws);
            if !draws {
                assert_eq!(claim, initial_claim(&i, false));
            }
            i.harness_session = Some("0199a1b2-c3d4-7e5f-8a9b-0c1d2e3f4a5b".into());
            let with_id = initial_claim(&i, true);
            let carries_id = matches!(
                field(&claim, "harness"),
                "codex" | "codex-desktop" | "claude-cowork"
            ) || draws;
            assert_eq!(with_id.contains_key("harness_session"), carries_id);
        }
        i.harness = Some("codex".into());
        i.t3_hosted = Some(Rc::new(|_| true));
        let (hosted, codes) = initial_identity(&i, true);
        assert!(!codes);
        assert_eq!(hosted["handle"], "t3code-fern");
        i.harness = Some("claude".into());
        let (hosted, codes) = initial_identity(&i, true);
        assert!(codes);
        assert_eq!(hosted["harness"], "t3code");
        assert!(!hosted.contains_key("handle"));
    }

    #[test]
    fn code_identity_keeps_cowork_and_launcher_folders_and_given_names() {
        let root = std::env::temp_dir().join(format!("scp-codes-{}", std::process::id()));
        fs::create_dir_all(root.join("scp")).unwrap();
        fs::create_dir_all(root.join("launch")).unwrap();
        fs::write(root.join("scp/config.json"), r#"{"handles":"code"}"#).unwrap();
        let dir = root.to_str().unwrap();
        let mut i = input(env(&[("XDG_CONFIG_HOME", dir), ("SCP_DIR", dir)]), "/fern");
        for harness in ["claude-cowork", "agy", "grok", "kimi", "t3code"] {
            i.harness = Some(harness.into());
            let initial = initial_claim(&i, true);
            let immediate = relay_identity(&i);
            if harness == "claude-cowork" {
                assert_eq!(initial["handle"], "cowork-session");
            } else {
                assert_eq!(initial["handle"], format!("{harness}-fern"));
            }
            assert_eq!(immediate, initial);
            i.as_ = Some("picked".into());
            assert_eq!(initial_claim(&i, true)["handle"], "picked");
            i.as_ = None;
        }
        i.harness = Some("muse".into());
        let process = initial_claim(&i, true)["process"].clone();
        fs::write(
            root.join("launch/muse-4242.json"),
            serde_json::json!({"process":process,"name":"launched"}).to_string(),
        )
        .unwrap();
        assert_eq!(initial_claim(&i, true)["handle"], "launched");
        i.env.insert("SCP_NAME".into(), "named".into());
        assert_eq!(initial_claim(&i, true)["handle"], "named");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn deferred_codex_claim_uses_the_folder_and_the_tools_thread() {
        use crate::ps::PsEntry;
        let mut i = input(Env::new(), "/fern");
        i.harness = Some("codex".into());
        i.ps_table = Some(Rc::new(|| {
            let entry = PsEntry {
                ppid: 1,
                start: "fixture".into(),
                args: "codex app-server".into(),
            };
            Some(Rc::new(PsCommTable::from([(4242, entry)])))
        }));
        let claim = initial_claim(&i, true);
        let threads = crate::shim::thread_claims(&i, &claim, true).unwrap();
        let id = "0199a1b2-c3d4-7e8f-9a0b-1c2d3e4f5a6b";
        let mut meta = Map::new();
        meta.insert("threadId".into(), Value::from(id));
        let thread = threads(&meta).unwrap();
        assert_eq!(thread["handle"], "codex-fern");
        assert_eq!(thread["session"], format!("codex:{id}"));
        assert_eq!(thread["harness_session"], id);
        assert_eq!(thread["process"], claim["process"]);
    }

    #[test]
    fn claims() {
        let dir = std::env::temp_dir().join(format!("scp-mcp-id-{}", std::process::id()));
        let project = dir.join("Proj One");
        fs::create_dir_all(project.join(".git")).unwrap();
        let cwd = project.to_str().unwrap().to_string();
        let claim = relay_identity(&input(
            env(&[
                ("CLAUDECODE", "1"),
                ("CLAUDE_CODE_SESSION_ID", "sess-1"),
                ("SCP_LABELS", "machine=m"),
            ]),
            &cwd,
        ));
        assert_eq!(
            Value::Object(claim),
            serde_json::json!({
                "handle": "claude-proj-one", "harness": "claude-code", "cwd": cwd, "session": "pid:4242:Mon-Jan-1-00:00:00-2026",
                "process": "pid:4242:Mon-Jan-1-00:00:00-2026", "labels": {"machine": "m"},
                "lineage": ["pid:4242:Mon-Jan-1-00:00:00-2026", "pid:1000:x"], "harness_session": "sess-1", "derived": true,
            })
        );
        let named = relay_identity(&input(
            env(&[
                ("SCP_NAME", "worker"),
                ("SCP_SESSION", "s1"),
                ("SCP_GRANT", "g"),
                ("SCP_UNDER", "local/boss"),
                ("SCP_PARENT", "local/p"),
                ("SCP_LABELS", "machine=m"),
            ]),
            &cwd,
        ));
        assert_eq!(named["handle"], "worker");
        assert_eq!(named["harness"], "mcp");
        assert_eq!(named["session"], "env:s1");
        assert_eq!(named["grant"], "g");
        assert_eq!(named["under"], "local/boss");
        assert_eq!(named["parent"], "local/p");
        assert!(!named.contains_key("derived"));
        let resumed = |origin: &str| {
            relay_identity(&input(
                env(&[
                    ("CLAUDECODE", "1"),
                    ("CLAUDE_CODE_SESSION_ID", "sess-2"),
                    ("SCP_HARNESS_ORIGIN", origin),
                ]),
                &cwd,
            ))
        };
        assert_eq!(resumed("sess-1")["harness_origin"], "sess-1");
        assert!(!resumed("sess-2").contains_key("harness_origin"));
        assert!(!resumed("-bad").contains_key("harness_origin"));
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn background_hand_off_without_the_bg_environment() {
        use crate::ps::PsEntry;
        const OLD: &str = "0199a1b2-c3d4-7e5f-8a9b-0c1d2e3f4a5b";
        const NEW: &str = "0199a1b2-c3d4-7e5f-8a9b-0c1d2e3f4a5c";
        let dir = std::env::temp_dir().join(format!("scp-mcp-bg-{}", std::process::id()));
        let config = |name: &str, session: &str, dispatch: Value| {
            let root = dir.join(name);
            fs::create_dir_all(root.join("daemon")).unwrap();
            let roster = serde_json::json!({"proto": 1, "workers": {"w": {"pid": 7, "sessionId": session, "dispatch": dispatch}}});
            fs::write(root.join("daemon/roster.json"), roster.to_string()).unwrap();
            root.to_str().unwrap().to_string()
        };
        let moved = |source: &str, fork: bool, resumed: &str| serde_json::json!({"source": source, "sessionId": NEW, "launch": {"mode": "resume", "sessionId": resumed, "fork": fork}});
        let claim = |args: &str, root: &str| {
            let mut with = input(
                env(&[("CLAUDECODE", "1"), ("CLAUDE_CONFIG_DIR", root)]),
                "/",
            );
            with.harness_session = Some(NEW.into());
            let args = args.to_string();
            with.ps_table = Some(Rc::new(move || {
                Some(Rc::new(PsCommTable::from([(
                    4242,
                    PsEntry {
                        ppid: 1,
                        start: "x".into(),
                        args: args.clone(),
                    },
                )])))
            }));
            relay_identity(&with)
        };
        let fork = format!("claude --session-id {NEW} --fork-session --resume {OLD}");
        let spare = "claude bg-spare --bg-spare /tmp/cc-daemon/spare/a.claim.sock";
        let transcript = format!("/home/u/.claude/projects/p/{OLD}.jsonl");

        let fresh = claim(&fork, &config("fresh", NEW, moved("slash", true, OLD)));
        assert_eq!(fresh["harness_origin"], OLD);
        assert_eq!(fresh["harness_handoff"], true);
        let claimed = claim(
            spare,
            &config("spare", NEW, moved("slash", true, &transcript)),
        );
        assert_eq!(claimed["harness_session"], NEW);
        assert_eq!(claimed["harness_origin"], OLD);
        assert_eq!(claimed["harness_handoff"], true);

        let shell = config("shell", NEW, moved("shell", true, OLD));
        assert!(!claim(&fork, &shell).contains_key("harness_handoff"));
        assert_eq!(claim(spare, &shell)["harness_origin"], OLD);
        assert!(!claim(spare, &shell).contains_key("harness_handoff"));
        let other = config("other", OLD, moved("slash", true, OLD));
        assert!(!claim(&fork, &other).contains_key("harness_handoff"));
        let unforked = config("unforked", NEW, moved("slash", false, OLD));
        assert!(!claim(spare, &unforked).contains_key("harness_origin"));
        let terminal = config("terminal", NEW, moved("slash", true, OLD));
        assert!(
            !claim(&format!("claude --resume {OLD}"), &terminal).contains_key("harness_origin")
        );

        assert_eq!(
            claude_dispatch(&env(&[("CLAUDE_CONFIG_DIR", &terminal)]), NEW),
            Some(ClaudeDispatch {
                source: Some("slash".into()),
                origin: Some(OLD.into()),
            })
        );
        let home = dir.join("home");
        fs::create_dir_all(home.join(".claude/daemon")).unwrap();
        let home_env = env(&[("HOME", home.to_str().unwrap())]);
        assert_eq!(claude_dispatch(&home_env, NEW), None);
        fs::write(home.join(".claude/daemon/roster.json"), "{").unwrap();
        assert_eq!(claude_dispatch(&home_env, NEW), None);
        fs::write(
            home.join(".claude/daemon/roster.json"),
            serde_json::json!({"workers": {"a": {"sessionId": NEW, "dispatch": {"source": "slash"}}}}).to_string(),
        )
        .unwrap();
        assert_eq!(
            claude_dispatch(&home_env, NEW),
            Some(ClaudeDispatch {
                source: Some("slash".into()),
                origin: None,
            })
        );
        assert_eq!(claude_dispatch(&Env::new(), NEW), None);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn threaded_codex_claims() {
        let thread = "0199a1b2-c3d4-7e8f-9a0b-1c2d3e4f5a6b";
        let mut with = input(
            env(&[
                ("SCP_HARNESS", "codex-desktop"),
                ("SCP_LABELS", "machine=m"),
            ]),
            "/",
        );
        with.harness_session = Some(thread.into());
        let claim = relay_identity(&with);
        assert_eq!(claim["session"], format!("codex:{thread}"));
        assert_eq!(claim["lineage"], serde_json::json!(["pid:1000:x"]));
    }

    #[test]
    fn a_hidden_codex_under_kimi_recovers_its_pid_binding() {
        use crate::ps::parse_ps_comm_table;
        use crate::spawn::walk_now;

        let dir = std::env::temp_dir().join(format!("scp-mcp-pid-{}", std::process::id()));
        let mut kimi = env(&[
            ("SCP_DIR", dir.to_str().unwrap()),
            ("KIMI_CODE_SESSION_ID", "k"),
            ("CODEX_SANDBOX", "seatbelt"),
        ]);
        let claim = ShimBinding {
            process: "pid:77:Mon-x".into(),
            handle: "codex-a".into(),
            harness: "codex".into(),
        };
        let mut binding = write_shim_binding(&claim, &kimi);
        let table = Rc::new(parse_ps_comm_table("3 77 Thu Oct 16 09:00:00 2026 sh"));
        let mut bound = lineage(3, &table);
        bound.push(claim.process);
        assert_eq!(
            walk_now(&kimi, 3, Some(table.clone())),
            serde_json::json!({ "keys": bound, "self": bound, "harness": "codex" })
        );
        assert_eq!(
            walk_now(&kimi, 77, None),
            serde_json::json!({ "keys": [], "self": [], "unread": true })
        );
        kimi.insert("SCP_HARNESS_DETECT".into(), "0".into());
        let disabled = walk_now(&kimi, 3, Some(table));
        assert_eq!(disabled["self"], serde_json::json!([]));
        binding.remove();
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn bindings_round_trip() {
        use crate::ps::parse_ps_comm_table;
        use crate::spawn::walk_now;

        let dir = std::env::temp_dir().join(format!("scp-mcp-bind-{}", std::process::id()));
        let e = env(&[
            ("SCP_DIR", dir.to_str().unwrap()),
            ("SCP_SHIM_BINDING", "abc"),
        ]);
        let claim = ShimBinding {
            process: "pid:77:Mon-x".into(),
            handle: "codex-a".into(),
            harness: "codex".into(),
        };
        let mut binding = write_shim_binding(&claim, &e);
        assert_eq!(binding.paths.len(), 2);
        let text = fs::read_to_string(dir.join("bindings/pid-77.json")).unwrap();
        assert_eq!(
            text,
            r#"{"process":"pid:77:Mon-x","handle":"codex-a","harness":"codex"}"#
        );
        assert_eq!(read_shim_binding(&e, 77, None), Some(claim.clone()));
        let mut kimi = e.clone();
        kimi.insert("KIMI_CODE_SESSION_ID".into(), "k".into());
        kimi.insert("CODEX_THREAD_ID".into(), "t".into());
        let unread = serde_json::json!({ "keys": [], "self": [], "unread": true });
        assert_eq!(walk_now(&kimi, 3, None), unread);
        kimi.insert("SCP_HARNESS".into(), "codex".into());
        assert_eq!(walk_now(&kimi, 3, None), unread);
        let table = Rc::new(parse_ps_comm_table("3 1 Thu Oct 16 09:00:00 2026 sh"));
        let mut bound = lineage(3, &table);
        bound.push(claim.process.clone());
        assert_eq!(
            walk_now(&kimi, 3, Some(table)),
            serde_json::json!({ "keys": bound, "self": bound, "harness": "codex" })
        );
        kimi.insert("KIMI_CODE_SESSION_ID".into(), String::new());
        let empty = walk_now(&kimi, 3, None);
        assert_eq!(empty["self"], serde_json::json!([claim.process]));
        let mut none = write_shim_binding(
            &ShimBinding {
                harness: "claude-code".into(),
                ..claim
            },
            &e,
        );
        assert!(none.paths.is_empty());
        none.remove();
        binding.remove();
        assert!(!dir.join("bindings/pid-77.json").exists());
        fs::remove_dir_all(&dir).unwrap();
    }
}
