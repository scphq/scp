//! Ask Codex about saved user hooks in a throwaway home. Only status reuses a previous inventory.

use super::files::{exists, make_temp_dir, read_toml};
use super::harness::{detect_harnesses, is_object};
use super::hook_cmd::{HookLaunch, ours};
use super::hooks_install::{hooks_target, launcher_prefixes};
use crate::fleet::json::Json;
use crate::launch::launcher;
use crate::spawn::argv::which_on_path;
use indexmap::IndexSet;
use regex::Regex;
use scp_core::protocol::CLI_NAME;
use scp_mcp::identity::{private_dir, read_owned_file, relay_dir, safe_cwd};
use scp_mcp::ps::{Env, dirname, join, resolve};
use scp_mcp::tools::truthy;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::fs;
use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::os::unix::process::CommandExt;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

const FAILED: &str = "could not check hooks.json";
const AMBIGUOUS: &str = "ambiguous hooks.json path";
const INVALID: &str = "invalid hooks.state in config.toml";
const MALFORMED: &str = "malformed hooks/list reply";
const MISMATCH: &str = "hooks/list did not match hooks.json";
const TIMEOUT: &str = "timed out after 5 s";
const READ_ERROR: &str = "could not read the Codex reply";
const WRITE_ERROR: &str = "Codex closed its input";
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

fn scratch_config(config: &Json, file: &str, scratch: &str) -> Probe<String> {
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
        if source != file {
            if resolve(&safe_cwd(), source) == file {
                return Err(AMBIGUOUS);
            }
            continue;
        }
        if !is_object(value)
            || !matches!(value.get("enabled"), None | Some(Json::Bool(_)))
            || !matches!(value.get("trusted_hash"), None | Some(Json::Str(_)))
            || !matches!(value.get("trusted_content_hash"), None | Some(Json::Str(_)))
        {
            return Err(INVALID);
        }
        let saved = entries
            .entry(format!("{scratch}{}", &key[file.len()..]))
            .or_insert_with(|| json!({}));
        for field in ["enabled", "trusted_hash"] {
            if let Some(v) = value.get(field) {
                saved[field] = v.to_value();
            }
        }
    }
    toml::to_string(&json!({"hooks": {"state": entries}})).map_err(|_| FAILED)
}

struct Server(Child);

impl Drop for Server {
    fn drop(&mut self) {
        drop(self.0.stdin.take());
        // SAFETY: the launcher and server share a private group whose leader is still unreaped.
        if unsafe { libc::kill(-(self.0.id() as i32), libc::SIGKILL) } != 0 {
            let _ = self.0.kill();
        }
        drop(self.0.stdout.take());
        let _ = self.0.wait();
    }
}

fn wait_for(
    pipe: &impl AsRawFd,
    events: libc::c_short,
    deadline: Instant,
    error: &'static str,
) -> Probe<()> {
    let mut poll = libc::pollfd {
        fd: pipe.as_raw_fd(),
        events,
        revents: 0,
    };
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(TIMEOUT);
        }
        // SAFETY: one live pollfd for the pipe this call owns.
        let ready = unsafe { libc::poll(&mut poll, 1, left.as_millis().max(1) as i32) };
        if ready > 0 {
            return Ok(());
        }
        if ready < 0 && io::Error::last_os_error().kind() != io::ErrorKind::Interrupted {
            return Err(error);
        }
    }
}

fn list(command: &mut Command, cwd: &str, deadline: Instant) -> Probe<Value> {
    let child = command
        .arg("app-server")
        .current_dir(cwd)
        .process_group(0)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| "could not start codex")?;
    let mut server = Server(child);
    let stdin = server.0.stdin.as_mut().ok_or(FAILED)?;
    let stdout = server.0.stdout.as_mut().ok_or(FAILED)?;
    let mut send = |value: Value| -> Probe<()> {
        // Stay within POSIX's minimum PIPE_BUF even with a long scratch path.
        for part in format!("{value}\n").as_bytes().chunks(512) {
            wait_for(stdin, libc::POLLOUT, deadline, WRITE_ERROR)?;
            stdin.write_all(part).map_err(|_| WRITE_ERROR)?;
        }
        Ok(())
    };
    send(json!({"id": 1, "method": "initialize", "params": {
        "clientInfo": {"name": CLI_NAME, "version": "1"}
    }}))?;
    let mut id = 1;
    let mut chunk = vec![0; 65536];
    let mut buffer = Vec::new();
    let mut bytes = 0;
    loop {
        wait_for(stdout, libc::POLLIN, deadline, READ_ERROR)?;
        let n = match stdout.read(&mut chunk) {
            Ok(0) => return Err("Codex exited before replying"),
            Ok(n) => n,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => return Err(READ_ERROR),
        };
        bytes += n;
        if bytes > LIMIT {
            return Err("Codex reply too large");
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
            if reply["id"].as_f64() != Some(f64::from(id)) {
                return Err(MALFORMED);
            }
            if truthy(reply.get("error")) {
                return Err(if id == 1 {
                    "Codex initialization failed"
                } else {
                    "hooks/list failed or is unsupported"
                });
            }
            if !reply["result"].is_object() {
                return Err(MALFORMED);
            }
            if id == 2 {
                return Ok(reply["result"].take());
            }
            id = 2;
            send(json!({"method": "initialized"}))?;
            send(json!({"id": 2, "method": "hooks/list", "params": {"cwds": [cwd]}}))?;
        }
    }
}

fn inventory(
    reply: &Value,
    cwd: &str,
    scratch: &str,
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
    for slot in expected {
        let key = format!("{scratch}{}", slot.suffix);
        let hook = by_key.get(key.as_str()).ok_or(MISMATCH)?;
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

fn stamp(path: &str) -> Probe<Option<Value>> {
    let meta = match fs::metadata(path) {
        Ok(meta) => meta,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(FAILED),
    };
    // Node's Stats.mtimeMs adds the subsecond part after converting seconds to milliseconds.
    let ms = meta.mtime() as f64 * 1000.0 + meta.mtime_nsec() as f64 / 1e6;
    Ok(Some(json!([meta.len(), Json::Num(ms).to_value()])))
}

fn cached_hooks(path: &str, key: &str, file: &str, expected: &[Installed]) -> Option<Vec<Hook>> {
    let saved: Value = serde_json::from_str(&read_owned_file(path).ok()?).ok()?;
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

fn save_cache(path: &str, key: &str, hooks: &[Hook]) -> io::Result<()> {
    let summary = hooks
        .iter()
        .map(|hook| {
            Json::object(vec![
                ("event", Json::str(hook.event.as_str())),
                ("key", Json::str(hook.key.as_str())),
                ("status", Json::str(hook.status)),
            ])
        })
        .collect();
    let saved = Json::object(vec![("key", Json::str(key)), ("hooks", Json::Arr(summary))]);
    private_dir(&dirname(path))?;
    let temp = format!("{path}.{}.tmp", std::process::id());
    let mut out = fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(&temp)?;
    let result = out
        .write_all(saved.compact().as_bytes())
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

fn check(
    env: &Env,
    file: &str,
    bin: &str,
    prefixes: &[String],
    cached: bool,
    disabled: &mut bool,
) -> Probe<Vec<Hook>> {
    let deadline = Instant::now() + Duration::from_secs(5);
    let Some(hooks_stamp) = stamp(file)? else {
        return Ok(Vec::new());
    };
    let contents = fs::read(file).map_err(|_| FAILED)?;
    let expected = installed(&contents, prefixes)?;
    if expected.is_empty() {
        return Ok(Vec::new());
    }
    stamp(bin)?.ok_or("codex not found")?;
    let file = resolve(&safe_cwd(), file);
    if real(&file)? != file {
        return Err(AMBIGUOUS);
    }
    let dir = dirname(&file);
    let config_path = join(&[&dir, "config.toml"]);
    let config_stamp = stamp(&config_path)?;
    let config = read_toml(&config_path)
        .map_err(|_| "could not parse config.toml")?
        .unwrap_or(Json::Null);
    *disabled = config.get("features").and_then(|f| f.get("hooks")) == Some(&Json::Bool(false));
    let binary = real(bin)?;
    let key = json!([file, hooks_stamp, config_stamp, binary, stamp(&binary)?]).to_string();
    let path = resolve(&safe_cwd(), &join(&[&relay_dir(env), "codex-trust.json"]));
    let cache = cached && !path.starts_with(&format!("{dir}/"));
    if cache && let Some(hooks) = cached_hooks(&path, &key, &file, &expected) {
        return Ok(hooks);
    }

    let base = join(&[&std::env::temp_dir().to_string_lossy(), "scp-codex-trust-"]);
    let mut root = Scratch(make_temp_dir(&base).map_err(|_| FAILED)?);
    let home = real(&root.0)?;
    let cwd = join(&[&home, "work"]);
    let mut command = Command::new(binary);
    command
        .env_clear()
        .env("PATH", env.get("PATH").map_or("", String::as_str))
        .env("HOME", &home);
    let mkdir = |path: &str| {
        fs::DirBuilder::new()
            .mode(0o700)
            .create(path)
            .map_err(|_| FAILED)
    };
    mkdir(&cwd)?;
    for (name, subdir) in [
        ("CODEX_HOME", ".codex"),
        ("XDG_CONFIG_HOME", ".config"),
        ("XDG_DATA_HOME", ".data"),
        ("XDG_STATE_HOME", ".state"),
        ("XDG_CACHE_HOME", ".cache"),
    ] {
        let path = join(&[&home, subdir]);
        mkdir(&path)?;
        command.env(name, path);
    }
    let scratch = join(&[&home, ".codex", "hooks.json"]);
    fs::write(&scratch, contents).map_err(|_| FAILED)?;
    fs::write(
        join(&[&home, ".codex", "config.toml"]),
        scratch_config(&config, &file, &scratch)?,
    )
    .map_err(|_| FAILED)?;
    let reply = list(&mut command, &cwd, deadline)?;
    let hooks = inventory(&reply, &cwd, &scratch, &file, &expected)?;
    root.remove()?;
    if cache {
        let _ = save_cache(&path, &key, &hooks);
    }
    Ok(hooks)
}

fn lines(
    env: &Env,
    file: &str,
    bin: &str,
    prefixes: &[String],
    cached: bool,
    review_shown: bool,
) -> Vec<String> {
    let mut disabled = false;
    let result = check(env, file, bin, prefixes, cached, &mut disabled);
    let mut lines = Vec::new();
    if disabled {
        lines.push("! Codex hooks are disabled by features.hooks = false in config.toml.".into());
    }
    let hooks = match result {
        Ok(hooks) => hooks,
        Err(reason) => {
            if !cached {
                lines.push(format!(
                    "Cannot tell whether Codex trusts the {CLI_NAME} hooks ({reason})."
                ));
            }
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
    if !disabled.is_empty() {
        lines.push(format!(
            "! Codex has disabled the {CLI_NAME} hooks for {disabled} in {file}."
        ));
    }
    let skipped = events(&["modified", "untrusted"]);
    if !skipped.is_empty() {
        lines.push(format!(
            "! Codex is skipping the {CLI_NAME} hooks for {skipped} in {file}: they are not trusted."
        ));
        if !review_shown {
            lines.push(super::codex_hooks::review_action());
        }
    }
    lines
}

pub(super) fn setup(
    env: &Env,
    bin: &str,
    target: &super::plan::HookTarget,
    review_shown: bool,
    out: &dyn Fn(&str),
) {
    let prefixes = launcher_prefixes(&target.launch);
    for line in lines(env, &target.file, bin, &prefixes, false, review_shown) {
        out(&line);
    }
}

pub(crate) fn installed_lines(
    env: &Env,
    cwd: &str,
    cached: bool,
    review_shown: bool,
) -> Vec<String> {
    let file = hooks_target("codex", "user", env, cwd);
    if !exists(&file) {
        return Vec::new();
    }
    let which = |name: &str| which_on_path(name, env);
    let found = detect_harnesses(env, &which);
    let Some(bin) = found.get("codex") else {
        return Vec::new();
    };
    let launch = HookLaunch {
        launcher: which(CLI_NAME).map(|path| launcher(&path, env, &which).argv),
        native: None,
    };
    lines(
        env,
        &file,
        bin,
        &launcher_prefixes(&launch),
        cached,
        review_shown,
    )
}

#[cfg(test)]
mod tests;
