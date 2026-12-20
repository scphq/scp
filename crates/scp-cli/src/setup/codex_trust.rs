//! Ask Codex about saved user hooks in a throwaway home.

use super::files::{make_temp_dir, parse_toml};
use super::harness::is_object;
use super::hook_cmd::{HookLaunch, ours};
use super::hooks_install::{hooks_target, launcher_prefixes};
use crate::claude::start::signal_name;
use crate::fleet::json::Json;
use crate::launch::launcher;
use crate::spawn::argv::which_on_path;
use indexmap::IndexSet;
use regex::Regex;
use scp_core::protocol::CLI_NAME;
use scp_mcp::identity::{private_dir, read_owned_file, relay_dir, safe_cwd};
use scp_mcp::ps::{Env, dirname, join, resolve};
use scp_mcp::render::js_space;
use scp_mcp::tools::truthy;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::fs;
use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

const FAILED: &str = "could not check hooks.json";
const CONFIG_ERROR: &str = "could not parse config.toml";
const TURNED_OFF: &str = "Codex hooks are turned off in Codex's config (features.hooks = false), \
                          so SCP's hooks will not run.";
const AMBIGUOUS: &str = "ambiguous hooks.json path";
const INVALID: &str = "invalid hooks.state in config.toml";
const MALFORMED: &str = "malformed hooks/list reply";
const MISMATCH: &str = "hooks/list did not match hooks.json";
const STDERR_LIMIT: usize = 4096;
const READ_ERROR: &str = "could not read the Codex reply";
const WRITE_ERROR: &str = "Codex closed its input";
const MISS: &str = "invalid cache";
const LIMIT: usize = 4 * 1024 * 1024;

type Probe<T> = Result<T, &'static str>;

struct Installed {
    event: String,
    suffix: String,
    command: String,
}

struct Hook {
    event: String,
    key: String,
    status: &'static str,
}

fn status(value: &Value) -> Option<&'static str> {
    let value = value.as_str()?;
    ["trusted", "modified", "untrusted", "managed"]
        .into_iter()
        .find(|&s| value == s)
}

fn installed(contents: &[u8], prefixes: &[String]) -> Probe<Vec<Installed>> {
    let config = Json::parse(String::from_utf8_lossy(contents).as_bytes()).ok_or(FAILED)?;
    if config == Json::Null {
        return Err(FAILED);
    }
    let mut result = Vec::new();
    let Some(hooks) = config.get("hooks") else {
        return Ok(result);
    };
    let boundary = Regex::new("([a-z])([A-Z])").unwrap();
    for (event, groups) in hooks.entries() {
        let name = boundary.replace_all(event, "${1}_${2}").to_lowercase();
        for (i, group) in groups.items().iter().enumerate() {
            let Some(handlers) = group.get("hooks") else {
                continue;
            };
            for (j, handler) in handlers.items().iter().enumerate() {
                if let Some(command) = handler.get("command").and_then(Json::as_str)
                    && ours(handler, prefixes).map_err(|_| FAILED)?
                {
                    result.push(Installed {
                        event: event.to_owned(),
                        suffix: format!(":{name}:{i}:{j}"),
                        command: command.to_owned(),
                    });
                }
            }
        }
    }
    Ok(result)
}

fn scratch_config(config: &Json, paths: &HashMap<String, String>) -> Probe<String> {
    let Some(state) = config.get("hooks").and_then(|h| h.get("state")) else {
        return Ok(String::new());
    };
    if !is_object(state) {
        return Err(INVALID);
    }
    let slot = Regex::new(r"^(.+):[a-z_]+:[0-9]+:[0-9]+$").unwrap();
    let mut entries = serde_json::Map::new();
    for (key, value) in state.entries() {
        let key = key.trim();
        let Some(parts) = slot.captures(key) else {
            continue;
        };
        let source = &parts[1];
        let Some(scratch) = paths.get(source) else {
            if paths.contains_key(&resolve(&safe_cwd(), source)) {
                return Err(AMBIGUOUS);
            }
            continue;
        };
        if !is_object(value)
            || !matches!(value.get("enabled"), None | Some(Json::Bool(_)))
            || !matches!(value.get("trusted_hash"), None | Some(Json::Str(_)))
            || !matches!(value.get("trusted_content_hash"), None | Some(Json::Str(_)))
        {
            return Err(INVALID);
        }
        let saved = entries
            .entry(format!("{scratch}{}", &key[source.len()..]))
            .or_insert_with(|| json!({}));
        for field in ["enabled", "trusted_hash"] {
            if let Some(v) = value.get(field) {
                saved[field] = v.to_value();
            }
        }
    }
    toml::to_string(&json!({"hooks": {"state": entries}})).map_err(|_| FAILED)
}

fn stderr_line(tail: &[u8]) -> String {
    let ansi = Regex::new(
        r"(?:\x1b\[|\x9b)[0-?]*[ -/]*[@-~]|(?:\x1b\]|\x9d)[^\x07\x1b\x9c]*(?:\x07|\x1b\\|\x9c)|\x1b[ -/]*[0-~]",
    )
    .unwrap();
    let text = String::from_utf8_lossy(tail);
    for raw in ansi.replace_all(&text, "").rsplit('\n') {
        let line: String = raw.chars().filter(|c| !c.is_control()).collect();
        let line = line.trim_matches(js_space);
        if !line.is_empty() {
            return match line.char_indices().nth(200) {
                Some((end, _)) => format!("{}...", &line[..end]),
                None => line.to_owned(),
            };
        }
    }
    String::new()
}

struct Server {
    child: Child,
    deadline: Instant,
    tail: Vec<u8>,
    id: u8,
}

impl Drop for Server {
    fn drop(&mut self) {
        // SAFETY: the launcher and server share a private group whose leader is still unreaped.
        if unsafe { libc::kill(-(self.child.id() as i32), libc::SIGKILL) } != 0 {
            let _ = self.child.kill();
        }
        let _ = self.child.wait();
    }
}

impl Server {
    fn exit_reason(&self) -> Option<String> {
        let flags = libc::WEXITED | libc::WNOHANG | libc::WNOWAIT;
        // SAFETY: waitid writes a child status or leaves the zeroed pid when none is ready.
        let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
        if unsafe { libc::waitid(libc::P_PID, self.child.id(), &mut info, flags) } != 0 {
            return None;
        }
        #[cfg(target_os = "macos")]
        let (pid, status) = (info.si_pid, info.si_status);
        #[cfg(not(target_os = "macos"))]
        // SAFETY: waitid uses the child fields of siginfo_t.
        let (pid, status) = unsafe { (info.si_pid(), info.si_status()) };
        if pid == 0 {
            return None;
        }
        match info.si_code {
            libc::CLD_EXITED => Some(format!("exited with code {status}")),
            libc::CLD_KILLED | libc::CLD_DUMPED => {
                Some(format!("exited on signal {}", signal_name(status)))
            }
            _ => None,
        }
    }

    fn timeout(&mut self) -> String {
        let prefix = "timed out after 5 s; codex app-server";
        if let Some(exit) = self.exit_reason() {
            let mut reason = format!("{prefix} {exit}");
            // A descendant can keep writing after the leader exits.
            for _ in 0..16 {
                let Some(stderr) = &self.child.stderr else {
                    break;
                };
                let mut pipe = libc::pollfd {
                    fd: stderr.as_raw_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                };
                // SAFETY: poll borrows the live stderr descriptor.
                if unsafe { libc::poll(&mut pipe, 1, 0) } <= 0
                    || pipe.revents & (libc::POLLIN | libc::POLLHUP) == 0
                {
                    break;
                }
                self.drain_stderr();
            }
            let line = stderr_line(&self.tail);
            if !line.is_empty() {
                reason.push_str(": ");
                reason.push_str(&line);
            }
            reason
        } else if self.id == 1 {
            format!("{prefix} started but did not answer initialize")
        } else {
            format!("{prefix} answered initialize but not hooks/list")
        }
    }

    fn drain_stderr(&mut self) {
        let Some(stderr) = self.child.stderr.as_mut() else {
            return;
        };
        let mut buf = [0; STDERR_LIMIT];
        match stderr.read(&mut buf) {
            Ok(0) => self.child.stderr = None,
            Ok(n) => {
                let discard = (self.tail.len() + n).saturating_sub(STDERR_LIMIT);
                self.tail.drain(..discard);
                self.tail.extend_from_slice(&buf[..n]);
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(_) => self.child.stderr = None,
        }
    }

    fn wait_for(
        &mut self,
        pipe: &impl AsRawFd,
        events: libc::c_short,
        error: &str,
    ) -> Result<(), String> {
        let fd = |fd, events| libc::pollfd {
            fd,
            events,
            revents: 0,
        };
        loop {
            let left = self.deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(self.timeout());
            }
            let stderr = self.child.stderr.as_ref().map_or(-1, AsRawFd::as_raw_fd);
            let mut pipes = [fd(pipe.as_raw_fd(), events), fd(stderr, libc::POLLIN)];
            // SAFETY: poll borrows both descriptors, ignoring the negative one after stderr EOF.
            let ready =
                unsafe { libc::poll(pipes.as_mut_ptr(), 2, left.as_millis().max(1) as i32) };
            if ready < 0 {
                if io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(error.into());
            }
            if Instant::now() >= self.deadline {
                return Err(self.timeout());
            }
            if pipes[1].revents != 0 {
                self.drain_stderr();
            }
            if pipes[0].revents != 0 {
                return Ok(());
            }
        }
    }
}

fn list(
    command: &mut Command,
    cwd: &str,
    deadline: Instant,
) -> Result<(Value, Option<String>), String> {
    let child = command
        .arg("app-server")
        .current_dir(cwd)
        .process_group(0)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|_| "could not start codex")?;
    let mut server = Server {
        child,
        deadline,
        tail: Vec::with_capacity(STDERR_LIMIT),
        id: 1,
    };
    let mut stdin = server.child.stdin.take().ok_or(FAILED)?;
    let mut stdout = server.child.stdout.take().ok_or(FAILED)?;
    let mut send = |server: &mut Server, value: Value| -> Result<(), String> {
        // Stay within POSIX's minimum PIPE_BUF even with a long scratch path.
        for part in format!("{value}\n").as_bytes().chunks(512) {
            server.wait_for(&stdin, libc::POLLOUT, WRITE_ERROR)?;
            stdin.write_all(part).map_err(|_| WRITE_ERROR)?;
        }
        Ok(())
    };
    send(
        &mut server,
        json!({"id": 1, "method": "initialize", "params": {
            "clientInfo": {"name": CLI_NAME, "version": "1"}
        }}),
    )?;
    let mut version = None;
    let mut chunk = vec![0; 65536];
    let mut buffer = Vec::new();
    let mut bytes = 0;
    loop {
        server.wait_for(&stdout, libc::POLLIN, READ_ERROR)?;
        let n = match stdout.read(&mut chunk) {
            Ok(0) => return Err("Codex exited before replying".into()),
            Ok(n) => n,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => return Err(READ_ERROR.into()),
        };
        bytes += n;
        if bytes > LIMIT {
            return Err("Codex reply too large".into());
        }
        for part in chunk[..n].split_inclusive(|&b| b == b'\n') {
            buffer.extend_from_slice(part);
            if !part.ends_with(b"\n") {
                continue;
            }
            let mut reply: Value = serde_json::from_slice(&buffer).map_err(|_| MALFORMED)?;
            buffer.clear();
            if reply.get("id").is_none() && reply["method"].is_string() {
                continue;
            }
            if reply["id"].as_f64() != Some(f64::from(server.id)) {
                return Err(MALFORMED.into());
            }
            if truthy(reply.get("error")) {
                return Err(if server.id == 1 {
                    "Codex initialization failed".into()
                } else {
                    "hooks/list failed or is unsupported".into()
                });
            }
            if !reply["result"].is_object() {
                return Err(MALFORMED.into());
            }
            if server.id == 2 {
                return Ok((reply["result"].take(), version));
            }
            version = reply["result"]["userAgent"]
                .as_str()
                .and_then(|agent| agent.split(' ').next()?.split_once('/'))
                .filter(|(name, _)| !name.is_empty())
                .map(|(_, version)| version.to_owned());
            server.id = 2;
            send(&mut server, json!({"method": "initialized"}))?;
            send(
                &mut server,
                json!({"id": 2, "method": "hooks/list", "params": {"cwds": [cwd]}}),
            )?;
        }
    }
}

fn inventory(
    reply: &Value,
    cwd: &str,
    paths: &HashMap<String, String>,
    file: &str,
    expected: &[Installed],
) -> Probe<Vec<Hook>> {
    let [entry] = reply["data"].as_array().ok_or(MALFORMED)?.as_slice() else {
        return Err(MALFORMED);
    };
    let inventory = entry["hooks"].as_array().ok_or(MALFORMED)?;
    if entry["cwd"] != cwd {
        return Err(MALFORMED);
    }
    for field in ["warnings", "errors"] {
        if !entry[field].as_array().ok_or(MALFORMED)?.is_empty() {
            return Err("Codex reported problems loading hooks");
        }
    }
    let mut by_key = HashMap::new();
    for hook in inventory {
        let key = hook["key"].as_str().ok_or(MALFORMED)?;
        if by_key.insert(key, hook).is_some() {
            return Err(MALFORMED);
        }
    }
    let mut hooks = Vec::new();
    let mut selected = None;
    for slot in expected {
        let mut matches = paths.values().filter_map(|path| {
            let key = format!("{path}{}", slot.suffix);
            by_key.get(key.as_str()).map(|&hook| (path.as_str(), hook))
        });
        let (scratch, hook) = matches.next().ok_or(MISMATCH)?;
        if matches.next().is_some() || selected.is_some_and(|path| path != scratch) {
            return Err(MISMATCH);
        }
        selected = Some(scratch);
        let mut chars = slot.event.chars();
        let event = chars.next().ok_or(FAILED)?.to_lowercase().to_string() + chars.as_str();
        if hook["source"] != "user"
            || hook["sourcePath"] != scratch
            || hook["command"] != slot.command
            || hook["eventName"] != event
        {
            return Err(MISMATCH);
        }
        let trust = status(&hook["trustStatus"]).ok_or(MALFORMED)?;
        let enabled = hook["enabled"].as_bool().ok_or(MALFORMED)?;
        if hook["currentHash"].as_str().is_none_or(str::is_empty) {
            return Err(MALFORMED);
        }
        hooks.push(Hook {
            event: slot.event.clone(),
            key: format!("{file}{}", slot.suffix),
            status: if enabled { trust } else { "disabled" },
        });
    }
    Ok(hooks)
}

fn sha256(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

#[derive(PartialEq)]
struct BinaryStamp {
    size: u64,
    mtime_ns: i128,
    ino: u64,
    ctime_ns: i128,
    package_hash: Option<String>,
}

fn binary_stamp(path: &str) -> io::Result<BinaryStamp> {
    let meta = fs::metadata(path)?;
    let package_hash = match fs::read(join(&[&dirname(&dirname(path)), "package.json"])) {
        Ok(bytes) => Some(sha256(&bytes)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => None,
        Err(e) => return Err(e),
    };
    Ok(BinaryStamp {
        size: meta.len(),
        mtime_ns: i128::from(meta.mtime()) * 1_000_000_000 + i128::from(meta.mtime_nsec()),
        ino: meta.ino(),
        ctime_ns: i128::from(meta.ctime()) * 1_000_000_000 + i128::from(meta.ctime_nsec()),
        package_hash,
    })
}

fn cache_stamp(bin: &str, path: &str) -> Option<BinaryStamp> {
    let name = Path::new(path).file_name()?.to_str()?;
    if !matches!(name, "codex" | "codex.js")
        || bin.split('/').chain(path.split('/')).any(|s| s == "shims")
    {
        return None;
    }
    binary_stamp(path).ok()
}

fn cache_key(
    file: &str,
    contents: &[u8],
    config: Option<&[u8]>,
    binary: &str,
    stamp: &BinaryStamp,
    version: &str,
    linked: Option<(&str, bool)>,
) -> String {
    let mut inputs = json!([
        file,
        sha256(contents),
        config.map(sha256),
        binary,
        stamp.size.to_string(),
        stamp.mtime_ns.to_string(),
        stamp.ino.to_string(),
        stamp.ctime_ns.to_string(),
        stamp.package_hash,
        version
    ]);
    if let Some((real, explicit)) = linked {
        inputs
            .as_array_mut()
            .unwrap()
            .extend([json!(real), json!(explicit)]);
    }
    sha256(inputs.to_string().as_bytes())
}

fn outside_codex_home(dir: &str, home: &str) -> bool {
    // The cache directory may not exist until the first successful probe.
    for path in Path::new(dir).ancestors() {
        match fs::canonicalize(path) {
            Ok(real) => return !real.starts_with(home),
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(_) => return false,
        }
    }
    false
}

fn release(version: &str) -> bool {
    Regex::new(r"^[0-9]+\.[0-9]+\.[0-9]+(?:[-+][0-9A-Za-z.+-]+)?$")
        .unwrap()
        .is_match(version)
}

fn read_cache(path: &str, now: i64) -> Option<Value> {
    const MAX_SAFE_INTEGER: i64 = 9_007_199_254_740_991;
    let saved: Value = serde_json::from_str(&read_owned_file(path).ok()?).ok()?;
    if !saved["key"].is_string()
        || !saved["hooks"].is_array()
        || !release(saved["version"].as_str()?)
        || !saved["disabled"].is_boolean()
        || !(0..=now.min(MAX_SAFE_INTEGER)).contains(&saved["checkedAt"].as_i64()?)
    {
        return None;
    }
    Some(saved)
}

fn cached_hooks(saved: &Value, key: &str, file: &str, expected: &[Installed]) -> Option<Vec<Hook>> {
    let hooks = saved["hooks"].as_array()?;
    if saved["key"] != key || hooks.len() != expected.len() {
        return None;
    }
    hooks
        .iter()
        .zip(expected)
        .map(|(hook, slot)| {
            let key = format!("{file}{}", slot.suffix);
            if hook["event"] != slot.event || hook["key"] != key {
                return None;
            }
            Some(Hook {
                event: slot.event.clone(),
                key,
                status: if hook["status"] == "disabled" {
                    "disabled"
                } else {
                    status(&hook["status"])?
                },
            })
        })
        .collect()
}

fn save_cache(
    path: &str,
    key: &str,
    version: &str,
    now: i64,
    disabled: bool,
    hooks: &[Hook],
) -> io::Result<()> {
    let summary: Vec<_> = hooks
        .iter()
        .map(|hook| json!({"event":hook.event,"key":hook.key,"status":hook.status}))
        .collect();
    let saved = json!({
        "key": key, "version": version, "checkedAt": now, "disabled": disabled, "hooks": summary
    });
    private_dir(&dirname(path))?;
    let temp = format!("{path}.{}.tmp", std::process::id());
    let mut out = fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(&temp)?;
    let result = out
        .write_all(saved.to_string().as_bytes())
        .and_then(|_| fs::rename(&temp, path));
    if result.is_err() {
        let _ = fs::remove_file(temp);
    }
    result
}

struct Scratch(String);

impl Scratch {
    fn remove(&mut self) -> Probe<()> {
        let path = std::mem::take(&mut self.0);
        for attempt in 0..=2 {
            match fs::remove_dir_all(&path) {
                Ok(()) => break,
                Err(e) if e.kind() == io::ErrorKind::NotFound => break,
                Err(_) if attempt == 2 => return Err(FAILED),
                Err(_) => std::thread::sleep(Duration::from_millis(100 * (attempt + 1))),
            }
        }
        Ok(())
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        if !self.0.is_empty() {
            let _ = self.remove();
        }
    }
}

fn real(path: &str) -> Probe<String> {
    fs::canonicalize(path)
        .map(|p| p.to_string_lossy().into_owned())
        .map_err(|_| FAILED)
}

#[derive(Default)]
struct Report {
    disabled: bool,
    age: Option<i64>,
}

struct HookConfig {
    bytes: Probe<Option<Vec<u8>>>,
    parsed: Probe<Json>,
    disabled: bool,
}

fn hook_config(file: &str) -> HookConfig {
    let bytes = match fs::read(join(&[&dirname(file), "config.toml"])) {
        Ok(data) => Ok(Some(data)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(_) => Err(CONFIG_ERROR),
    };
    let parsed = match &bytes {
        Ok(Some(data)) => parse_toml(&String::from_utf8_lossy(data)).map_err(|_| CONFIG_ERROR),
        _ => Ok(Json::Null),
    };
    let disabled = parsed.as_ref().is_ok_and(|config| {
        config.get("features").and_then(|f| f.get("hooks")) == Some(&Json::Bool(false))
    });
    HookConfig {
        bytes,
        parsed,
        disabled,
    }
}

pub(super) fn hooks_disabled(file: &str) -> bool {
    hook_config(file).disabled
}

fn check(
    env: &Env,
    file: &str,
    bin: &str,
    prefixes: &[String],
    cached: bool,
    now: i64,
    report: &mut Report,
) -> Result<Vec<Hook>, String> {
    let deadline = Instant::now() + Duration::from_secs(5);
    let config = hook_config(file);
    if config.disabled {
        report.disabled = true;
        return Ok(Vec::new());
    }
    let contents = match fs::read(file) {
        Ok(contents) => contents,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(_) => return Err(FAILED.into()),
    };
    let expected = installed(&contents, prefixes)?;
    if expected.is_empty() {
        return Ok(Vec::new());
    }
    let file = resolve(&safe_cwd(), file);
    let dir = dirname(&file);
    let codex_home = real(&dir)?;
    let linked = codex_home != dir;
    let explicit = env.get("CODEX_HOME").is_some_and(|v| !v.is_empty());
    let binary = real(bin).map_err(|_| "codex not found")?;
    let stamp = cache_stamp(bin, &binary);
    let path = resolve(&safe_cwd(), &join(&[&relay_dir(env), "codex-trust.json"]));
    let saved = if cached {
        let stamp = stamp.as_ref().ok_or(MISS)?;
        if !outside_codex_home(&dirname(&path), &codex_home) {
            return Err(MISS.into());
        }
        Some((read_cache(&path, now).ok_or(MISS)?, stamp))
    } else {
        None
    };
    let bytes = config.bytes?;
    let key = |stamp: &BinaryStamp, version: &str| {
        cache_key(
            &file,
            &contents,
            bytes.as_deref(),
            &binary,
            stamp,
            version,
            linked.then_some((codex_home.as_str(), explicit)),
        )
    };
    if let Some((saved, stamp)) = saved {
        let key = key(stamp, saved["version"].as_str().ok_or(MISS)?);
        let hooks = cached_hooks(&saved, &key, &file, &expected).ok_or(MISS)?;
        report.disabled = saved["disabled"].as_bool().ok_or(MISS)?;
        report.age = Some((now - saved["checkedAt"].as_i64().ok_or(MISS)?) / 60);
        return Ok(hooks);
    }
    let config = config.parsed?;
    let base = join(&[&std::env::temp_dir().to_string_lossy(), "scp-codex-trust-"]);
    let mut root = Scratch(make_temp_dir(&base).map_err(|_| FAILED)?);
    let base = real(&root.0)?;
    let cwd = join(&[&base, "work"]);
    let mkdir = |path: &str| {
        fs::DirBuilder::new()
            .mode(0o700)
            .create(path)
            .map_err(|_| FAILED)
    };
    let (home, real_home) = if linked {
        let home = join(&[&base, "link"]);
        let real_home = join(&[&base, "home"]);
        mkdir(&real_home)?;
        std::os::unix::fs::symlink(&real_home, &home).map_err(|_| FAILED)?;
        (home, real_home)
    } else {
        (base.clone(), base.clone())
    };
    let scratch = join(&[&real_home, ".codex"]);
    mkdir(&cwd)?;
    mkdir(&scratch)?;
    let mut command = Command::new(&binary);
    command
        .env_clear()
        .env("PATH", env.get("PATH").map_or("", String::as_str))
        .env("HOME", &home);
    if !linked || explicit {
        command.env("CODEX_HOME", join(&[&home, ".codex"]));
    }
    for (name, subdir) in [
        ("XDG_CONFIG_HOME", ".config"),
        ("XDG_DATA_HOME", ".data"),
        ("XDG_STATE_HOME", ".state"),
        ("XDG_CACHE_HOME", ".cache"),
    ] {
        let path = join(&[&base, subdir]);
        mkdir(&path)?;
        command.env(name, path);
    }
    // Codex may resolve an explicit home before looking up trust.
    let mut paths = HashMap::from([(file.clone(), join(&[&home, ".codex", "hooks.json"]))]);
    let copy = join(&[&scratch, "hooks.json"]);
    if linked {
        paths.insert(join(&[&codex_home, "hooks.json"]), copy.clone());
    }
    fs::write(copy, &contents).map_err(|_| FAILED)?;
    fs::write(
        join(&[&scratch, "config.toml"]),
        scratch_config(&config, &paths)?,
    )
    .map_err(|_| FAILED)?;
    let (reply, version) = list(&mut command, &cwd, deadline)?;
    let hooks = inventory(&reply, &cwd, &paths, &file, &expected)?;
    root.remove()?;
    if let Some(stamp) = stamp
        && let Some(version) = version.as_deref().filter(|v| release(v))
        && binary_stamp(&binary).is_ok_and(|after| after == stamp)
        && outside_codex_home(&dirname(&path), &codex_home)
    {
        let digest = key(&stamp, version);
        let _ = save_cache(&path, &digest, version, now, report.disabled, &hooks);
    }
    Ok(hooks)
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Mode {
    Write,
    Plan,
    Warning,
}

fn lines(
    env: &Env,
    file: &str,
    bin: &str,
    prefixes: &[String],
    mode: Mode,
    review_shown: bool,
    now: i64,
) -> Vec<String> {
    let mut report = Report::default();
    let cached = mode != Mode::Write;
    let result = check(env, file, bin, prefixes, cached, now, &mut report);
    trust_lines(file, mode, review_shown, report, result)
}

fn trusted(hooks: &[Hook]) -> bool {
    !hooks.is_empty()
        && hooks
            .iter()
            .all(|hook| matches!(hook.status, "trusted" | "managed"))
}

fn trust_lines(
    file: &str,
    mode: Mode,
    review_shown: bool,
    report: Report,
    result: Result<Vec<Hook>, String>,
) -> Vec<String> {
    let mut lines = Vec::new();
    if report.disabled {
        if mode == Mode::Write {
            lines.push(TURNED_OFF.into());
        }
        return lines;
    }
    if mode == Mode::Plan {
        let Ok(hooks) = &result else {
            return vec![format!(
                "Codex hook trust not checked. `{CLI_NAME} hooks install --harness codex --scope user --write` installs or updates SCP's Codex hooks, then checks trust."
            )];
        };
        if hooks.is_empty() {
            return vec!["SCP's Codex hooks are not installed.".into()];
        }
        let age = match report.age {
            Some(minutes) if minutes > 0 => format!("{minutes} min"),
            _ => "less than a minute".to_owned(),
        };
        let summary = if trusted(hooks) {
            format!(" All {CLI_NAME} hooks are trusted or managed.")
        } else {
            String::new()
        };
        lines.push(format!("Codex hook trust (cached {age} ago).{summary}"));
    }
    let hooks = match result {
        Ok(hooks) => hooks,
        Err(_) if mode == Mode::Warning => return lines,
        Err(reason) => {
            lines.push(format!(
                "Cannot tell whether Codex trusts the {CLI_NAME} hooks ({reason})."
            ));
            return lines;
        }
    };
    let events = |states: &[&str]| {
        hooks
            .iter()
            .filter(|hook| states.contains(&hook.status))
            .map(|hook| hook.event.as_str())
            .collect::<IndexSet<_>>()
            .into_iter()
            .collect::<Vec<_>>()
            .join(", ")
    };
    let disabled = events(&["disabled"]);
    if mode != Mode::Warning && !disabled.is_empty() {
        lines.push(format!(
            "! Codex has disabled the {CLI_NAME} hooks for {disabled} in {file}."
        ));
    }
    let skipped = events(&["modified", "untrusted"]);
    if !skipped.is_empty() {
        lines.push(format!(
            "! Codex is skipping the {CLI_NAME} hooks for {skipped} in {file}: they are not trusted."
        ));
        if mode != Mode::Warning && !review_shown {
            lines.push(super::codex_hooks::review_action());
        }
    }
    lines
}

pub(super) fn setup(
    env: &Env,
    target: &super::plan::HookTarget,
    mode: Mode,
    review_shown: bool,
    now: i64,
    out: &dyn Fn(&str),
) {
    let Some(bin) = which_on_path("codex", env) else {
        if mode == Mode::Write && hooks_disabled(&target.file) {
            out(TURNED_OFF);
        }
        return;
    };
    let prefixes = launcher_prefixes(&target.launch);
    for line in lines(env, &target.file, &bin, &prefixes, mode, review_shown, now) {
        out(&line);
    }
}

fn installed_binary(env: &Env) -> Option<(String, Vec<String>)> {
    let which = |name: &str| which_on_path(name, env);
    let bin = which("codex")?;
    let launch = HookLaunch {
        launcher: which(CLI_NAME).map(|path| launcher(&path, env, &which).argv),
        native: None,
    };
    Some((bin, launcher_prefixes(&launch)))
}

pub(crate) fn installed_lines(env: &Env, cwd: &str, mode: Mode, review_shown: bool) -> Vec<String> {
    let file = hooks_target("codex", "user", env, cwd);
    let Some((bin, prefixes)) = installed_binary(env) else {
        if mode == Mode::Write && hooks_disabled(&file) {
            return vec![TURNED_OFF.into()];
        }
        return Vec::new();
    };
    lines(
        env,
        &file,
        &bin,
        &prefixes,
        mode,
        review_shown,
        super::command::now_s(),
    )
}

pub enum HookAdvice {
    TurnedOff,
    Setup,
    Review,
}

impl HookAdvice {
    pub(crate) fn line(self) -> String {
        match self {
            Self::TurnedOff => TURNED_OFF.into(),
            Self::Setup => format!(
                "Run `{CLI_NAME} setup` to check that {CLI_NAME}'s hooks are installed for codex."
            ),
            Self::Review => super::codex_hooks::review_action(),
        }
    }
}

pub(crate) fn hook_status(env: &Env, cwd: &str) -> (Vec<String>, HookAdvice) {
    let file = hooks_target("codex", "user", env, cwd);
    let mut report = Report::default();
    let result = if let Some((bin, prefixes)) = installed_binary(env) {
        let now = super::command::now_s();
        check(env, &file, &bin, &prefixes, true, now, &mut report)
    } else {
        report.disabled = hooks_disabled(&file);
        Ok(Vec::new())
    };
    let advice = if report.disabled {
        HookAdvice::TurnedOff
    } else if result.as_ref().is_ok_and(|hooks| trusted(hooks)) {
        HookAdvice::Setup
    } else {
        HookAdvice::Review
    };
    let warnings = trust_lines(&file, Mode::Warning, false, report, result);
    (warnings, advice)
}

#[cfg(test)]
mod tests;
