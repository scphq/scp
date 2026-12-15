pub mod process;

use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::fs::{self, OpenOptions};
use std::io::{self, BufRead, BufReader, Read, Seek, Write};
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

struct Fd(i32);
impl Write for Fd {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let count = unsafe { libc::write(self.0, bytes.as_ptr().cast(), bytes.len()) };
        if count < 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(count as usize)
        }
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

pub const STDIN_CAP: u64 = 8 * 1024 * 1024;
const VERSION_PROBE_MS: u64 = 1000;
pub const LINE_LIMIT: usize = 245760;
const DAEMON_ENV: &[&str] = &[
    "PATH",
    "LANG",
    "LC_ALL",
    "LC_CTYPE",
    "TZ",
    "TMPDIR",
    "USER",
    "LOGNAME",
    "SCP_IDLE",
    "HOME",
    "XDG_CONFIG_HOME",
    "SCP_TOKEN",
    "SCP_RELAY",
    "SCP_MACHINE",
    "CODEX_HOME",
    "SCP_CODEX_BIN",
    "SCP_OPEN_BIN",
    "SCP_LSOF_BIN",
    "SCP_FUSER_BIN",
    "SCP_NATIVE",
    "SCP_SWARM_BIN",
    "SCP_CLAUDE_BG_EVERY_S",
    "SCP_BRIDGE_PARKED_MS",
    "SCP_STORE",
];

pub fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

pub fn parse_argv(args: &[String]) -> Option<(&[String], &[String])> {
    let index = args.iter().position(|arg| arg == "hook")?;
    Some((&args[..index], &args[index + 1..]))
}

pub fn cowork_live(env: &HashMap<String, String>) -> bool {
    env.get("CLAUDE_CODE_IS_COWORK").is_some_and(|v| v == "1")
        || env
            .get("CLAUDE_CODE_ENTRYPOINT")
            .is_some_and(|v| v == "remote_cowork")
}

pub fn subagent_skip(args: &[String], raw: &[u8]) -> bool {
    args.iter().any(|a| a == "--subagent")
        && !raw.windows(10).any(|s| s == b"\"agent_id\"")
        && !raw.windows(9).any(|s| s == b"\"agentId\"")
}

pub fn hook_ends(agy: bool, origin: u64, loaded: u64) -> u64 {
    if agy {
        (origin + 3500).min(loaded + 900)
    } else {
        origin + 3500
    }
}

/// `SCP_HOOK_DEADLINE_MS`: a hook's deadline from process start in place of 3500 ms and agy's, for a machine too loaded to meet them
pub fn deadline_override(env: &HashMap<String, String>) -> Option<u64> {
    env.get("SCP_HOOK_DEADLINE_MS")
        .filter(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
        .and_then(|s| s.parse::<u64>().ok())
        .filter(|ms| (1..=(1 << 31) - 1).contains(ms))
}

pub fn connect_budget(ends: u64, time: u64) -> u64 {
    ends.saturating_sub(time).saturating_sub(1000).min(2500)
}

fn connect_window(ends: u64, mut clock: impl FnMut() -> u64) -> (u64, u64) {
    let start = clock();
    let budget = connect_budget(ends, start);
    (budget, start + budget)
}

fn nonempty<'a>(env: &'a HashMap<String, String>, key: &str) -> Option<&'a String> {
    env.get(key).filter(|s| !s.is_empty())
}

fn normalize(path: &Path) -> PathBuf {
    let mut result = PathBuf::new();
    for part in path.components() {
        match part {
            Component::CurDir => (),
            Component::ParentDir => {
                if result.file_name().is_some_and(|name| name != "..") {
                    result.pop();
                } else if !path.is_absolute() {
                    result.push("..");
                }
            }
            _ => result.push(part),
        }
    }
    if result.as_os_str().is_empty() {
        result.push(".");
    }
    result
}

pub fn relay_dir(env: &HashMap<String, String>) -> PathBuf {
    if let Some(dir) = nonempty(env, "SCP_DIR") {
        return PathBuf::from(dir);
    }
    let state = nonempty(env, "XDG_STATE_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(
                nonempty(env, "HOME")
                    .cloned()
                    .or_else(process::home)
                    .unwrap_or_default(),
            )
            .join(".local/state")
        });
    normalize(&state.join("scp"))
}

pub fn socket_path(dir: &Path, uid: u32) -> PathBuf {
    let inside = normalize(&dir.join("relay.sock"));
    if inside.as_os_str().as_encoded_bytes().len() <= 100 {
        return inside;
    }
    let hash = Sha256::digest(dir.as_os_str().as_encoded_bytes());
    let key = hash[..6]
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect::<String>();
    PathBuf::from(format!("/tmp/scp-{uid}-{key}/relay.sock"))
}

pub fn shrink(value: &Value, cut: usize) -> Value {
    match value {
        Value::String(s) => Value::String(s.chars().take(cut).collect()),
        Value::Array(a) => Value::Array(a.iter().take(64).map(|v| shrink(v, cut)).collect()),
        Value::Object(o) => {
            Value::Object(o.iter().map(|(k, v)| (k.clone(), shrink(v, cut))).collect())
        }
        _ => value.clone(),
    }
}

pub fn hook_frame(mut params: Value) -> Value {
    let original = params["payload"].clone();
    let frame = |p: Value| json!({"jsonrpc":"2.0","id":2,"method":"hook","params":p});
    if encoded_len(&frame(params.clone())) <= LINE_LIMIT {
        return frame(params);
    }
    for cut in [8192, 1024, 128] {
        params["payload"] = shrink(&original, cut);
        if encoded_len(&frame(params.clone())) <= LINE_LIMIT {
            return frame(params);
        }
    }
    params["payload"] = Value::Object(
        original
            .as_object()
            .into_iter()
            .flatten()
            .filter(|(_, v)| match v {
                Value::String(s) => s.chars().count() <= 128,
                Value::Null | Value::Bool(_) | Value::Number(_) => true,
                _ => false,
            })
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect(),
    );
    frame(params)
}

fn encoded_len(value: &Value) -> usize {
    serde_json::to_vec(value).map_or(usize::MAX, |s| s.len() + 1)
}

struct State {
    ends: u64,
    printed: bool,
    attempted: bool,
    child: Option<i32>,
}
#[derive(Clone)]
pub struct Deadline {
    shared: Arc<(Mutex<State>, Condvar)>,
    agy: bool,
}

impl Deadline {
    pub fn new(ends: u64, agy: bool) -> Self {
        Self {
            shared: Arc::new((
                Mutex::new(State {
                    ends,
                    printed: false,
                    attempted: false,
                    child: None,
                }),
                Condvar::new(),
            )),
            agy,
        }
    }
    pub fn ends(&self) -> u64 {
        self.shared.0.lock().unwrap_or_else(|e| e.into_inner()).ends
    }
    pub fn move_to(&self, ends: u64) {
        self.shared.0.lock().unwrap_or_else(|e| e.into_inner()).ends = ends;
        self.shared.1.notify_all();
    }
    pub fn watchdog(&self) {
        let deadline = self.clone();
        std::thread::spawn(move || {
            let (mutex, condvar) = &*deadline.shared;
            let mut state = mutex.lock().unwrap_or_else(|e| e.into_inner());
            loop {
                let left = state.ends.saturating_sub(now());
                if left == 0 {
                    if let Some(pid) = state.child {
                        unsafe {
                            libc::kill(pid, libc::SIGKILL);
                        }
                    }
                    if !state.attempted && deadline.agy {
                        let _ = Fd(1).write_all(b"{}\n");
                    }
                    unsafe {
                        libc::_exit(0);
                    }
                }
                state = condvar
                    .wait_timeout(state, Duration::from_millis(left))
                    .unwrap_or_else(|e| e.into_inner())
                    .0;
            }
        });
    }
    pub fn print(&self, text: Option<&str>) -> bool {
        let mut state = self.shared.0.lock().unwrap_or_else(|e| e.into_inner());
        if state.attempted {
            return false;
        }
        state.attempted = true;
        let text = if now() >= state.ends { None } else { text };
        let text = text
            .filter(|s| !s.is_empty())
            .or(if self.agy { Some("{}") } else { None });
        if let Some(text) = text {
            drop(state);
            let printed = Fd(1).write_all(format!("{text}\n").as_bytes()).is_ok();
            self.shared
                .0
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .printed = printed;
            return printed;
        }
        state.printed
    }
}

fn private_dir(path: &Path, create: bool) -> io::Result<()> {
    if create {
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(path)?;
    }
    let meta = fs::symlink_metadata(path)?;
    if !meta.is_dir()
        || meta.uid() != unsafe { libc::getuid() }
        || (!create && meta.mode() & 0o022 != 0)
    {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "untrusted relay directory",
        ));
    }
    if create {
        fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

fn executable_file(path: &Path) -> bool {
    fs::metadata(path).is_ok_and(|meta| meta.is_file() && meta.mode() & 0o111 != 0)
}

/// unless `SCP_NATIVE` is 0 or mcp, the native `swarm` that runs the broker itself: `$SCP_SWARM_BIN`, else this executable when it
/// is `swarm`, else the `swarm` next to it in the native package, when its `--version` is this hook's
pub fn native_broker(env: &HashMap<String, String>, exe: Option<PathBuf>) -> Option<PathBuf> {
    if env
        .get("SCP_NATIVE")
        .is_some_and(|mode| mode == "0" || mode == "mcp")
    {
        return None;
    }
    let bin = match nonempty(env, "SCP_SWARM_BIN") {
        Some(bin) => std::path::absolute(bin).ok()?,
        None => {
            let exe = exe?;
            if exe.file_name().is_some_and(|name| name == "swarm") {
                return Some(exe);
            }
            exe.parent()?.join("swarm")
        }
    };
    if !executable_file(&bin) {
        return None;
    }
    let mut probe = Command::new(&bin)
        .arg("--version")
        .env_clear()
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()
        .ok()?;
    let group = probe.id() as i32;
    let stop = |probe: &mut std::process::Child| {
        unsafe { libc::killpg(group, libc::SIGKILL) };
        let _ = probe.wait();
    };
    let mut pipe = probe.stdout.take()?;
    let (sent, read) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut stdout = Vec::new();
        let _ = (&mut pipe).take(256).read_to_end(&mut stdout);
        let _ = sent.send(stdout);
    });
    let until = now() + VERSION_PROBE_MS;
    let status = loop {
        match probe.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if now() < until => std::thread::sleep(Duration::from_millis(5)),
            _ => {
                stop(&mut probe);
                return None;
            }
        }
    };
    let Ok(stdout) = read.recv_timeout(Duration::from_millis(until.saturating_sub(now()))) else {
        stop(&mut probe);
        return None;
    };
    (status.success() && stdout == format!("swarm {}\n", env!("SCP_HOOK_VERSION")).as_bytes())
        .then_some(bin)
}

fn start_daemon(dir: &Path, launcher: &[String], env: &HashMap<String, String>) -> io::Result<()> {
    let native = native_broker(env, std::env::current_exe().ok());
    let (program, words) = match (&native, launcher.split_first()) {
        (Some(bin), _) => (bin.as_os_str().to_owned(), &[][..]),
        (None, Some((program, words))) => (program.into(), words),
        (None, None) => return Err(io::Error::other("no launcher")),
    };
    private_dir(dir, true)?;
    let log = OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .open(dir.join("broker.log"))?;
    if log.metadata()?.len() > 1024 * 1024 {
        log.set_len(0)?;
    }
    let mut cmd = Command::new(program);
    cmd.args(words)
        .arg("daemon")
        .env_clear()
        .env("SCP_DIR", dir)
        .current_dir(dir)
        .stdin(Stdio::null())
        .stdout(log.try_clone()?)
        .stderr(log);
    for key in DAEMON_ENV {
        if let Some(value) = env.get(*key) {
            cmd.env(key, value);
        }
    }
    if native.is_some() {
        if !launcher.is_empty() {
            cmd.env("SCP_CLI_ARGV", serde_json::to_string(launcher)?);
        } else if let Some(words) = env.get("SCP_CLI_ARGV") {
            cmd.env("SCP_CLI_ARGV", words);
        }
    }
    unsafe {
        cmd.pre_exec(|| {
            if libc::setsid() < 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let mut child = cmd.spawn()?;
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

fn broker_live(dir: &Path) -> bool {
    let Ok(content) = fs::read_to_string(dir.join("broker.lock")) else {
        return false;
    };
    let mut fields = content.trim().split(':');
    let Some(pid) = fields
        .next()
        .and_then(|v| v.parse::<i32>().ok())
        .filter(|pid| *pid > 0)
    else {
        return false;
    };
    if let Some(started) = fields.next().and_then(|v| v.parse::<u64>().ok()) {
        #[cfg(target_os = "macos")]
        let boot = {
            let mut boot = unsafe { std::mem::zeroed::<libc::timeval>() };
            let mut size = std::mem::size_of_val(&boot);
            let mut mib = [libc::CTL_KERN, libc::KERN_BOOTTIME];
            if unsafe {
                libc::sysctl(
                    mib.as_mut_ptr(),
                    2,
                    (&mut boot as *mut libc::timeval).cast(),
                    &mut size,
                    std::ptr::null_mut(),
                    0,
                )
            } == 0
            {
                boot.tv_sec as u64
            } else {
                0
            }
        };
        #[cfg(target_os = "linux")]
        let boot = fs::read_to_string("/proc/stat")
            .ok()
            .and_then(|s| {
                s.lines()
                    .find_map(|l| l.strip_prefix("btime ").and_then(|v| v.parse::<u64>().ok()))
            })
            .unwrap_or(0);
        if started < boot.saturating_sub(60) {
            return false;
        }
    }
    unsafe {
        libc::kill(pid, 0) == 0 || io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
    }
}

fn timed_connect(path: &Path, until: u64) -> io::Result<UnixStream> {
    let mut addr = unsafe { std::mem::zeroed::<libc::sockaddr_un>() };
    let bytes = path.as_os_str().as_encoded_bytes();
    if bytes.len() >= addr.sun_path.len() {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    addr.sun_family = libc::AF_UNIX as libc::sa_family_t;
    for (slot, byte) in addr.sun_path.iter_mut().zip(bytes) {
        *slot = *byte as libc::c_char;
    }
    let size =
        (std::mem::offset_of!(libc::sockaddr_un, sun_path) + bytes.len() + 1) as libc::socklen_t;
    #[cfg(target_os = "macos")]
    {
        addr.sun_len = size as u8;
    }
    let fd = unsafe { libc::socket(libc::AF_UNIX, libc::SOCK_STREAM, 0) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    let stream = unsafe { UnixStream::from_raw_fd(fd) };
    unsafe {
        libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC);
    }
    stream.set_nonblocking(true)?;
    if unsafe { libc::connect(fd, (&addr as *const libc::sockaddr_un).cast(), size) } < 0 {
        let error = io::Error::last_os_error();
        if error.raw_os_error() != Some(libc::EINPROGRESS) {
            return Err(error);
        }
        loop {
            let mut poll = libc::pollfd {
                fd: stream.as_raw_fd(),
                events: libc::POLLOUT,
                revents: 0,
            };
            let left = until.saturating_sub(now()).min(i32::MAX as u64) as i32;
            let count = unsafe { libc::poll(&mut poll, 1, left) };
            if count == 0 {
                return Err(io::ErrorKind::TimedOut.into());
            }
            if count < 0 {
                if io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(io::Error::last_os_error());
            }
            if let Some(error) = stream.take_error()? {
                return Err(error);
            }
            break;
        }
    }
    stream.set_nonblocking(false)?;
    Ok(stream)
}

fn error_code(error: &io::Error) -> &'static str {
    match error.raw_os_error() {
        Some(libc::EPERM) => "EPERM",
        Some(libc::EACCES) => "EACCES",
        Some(libc::ENOENT) => "ENOENT",
        Some(libc::EAGAIN) => "EAGAIN",
        Some(libc::ECONNREFUSED) => "ECONNREFUSED",
        _ => "refused",
    }
}

fn warning(message: &str) {
    let _ = writeln!(
        io::stderr(),
        "swarm hook: relay broker unreachable, hook skipped: {message}"
    );
}

fn connect(
    dir: &Path,
    launcher: &[String],
    env: &HashMap<String, String>,
    start: bool,
    deadline: &Deadline,
) -> io::Result<UnixStream> {
    let path = socket_path(dir, unsafe { libc::getuid() });
    let (budget, until) = connect_window(deadline.ends(), now);
    let mut started = false;
    let mut attempt = 0;
    loop {
        let error = match timed_connect(&path, until) {
            Ok(stream) => {
                private_dir(path.parent().unwrap_or(Path::new(".")), false)?;
                return Ok(stream);
            }
            Err(error) => error,
        };
        let code = error_code(&error);
        let live = broker_live(dir);
        if ["EPERM", "EACCES"].contains(&code)
            || (live
                && ["CODEX_SANDBOX", "CODEX_SANDBOX_NETWORK_DISABLED"]
                    .iter()
                    .any(|k| nonempty(env, k).is_some())
                && code != "ENOENT")
        {
            warning(&format!(
                "the sandbox blocks the relay socket ({code}); allow {} or run outside the sandbox",
                path.display()
            ));
            return Err(error);
        }
        if !live && !started {
            if !start {
                return Err(error);
            }
            start_daemon(dir, launcher, env)?;
            started = true;
        }
        let left = until.saturating_sub(now());
        if left == 0 || (live && !["ECONNREFUSED", "EAGAIN", "ENOENT"].contains(&code)) {
            if live {
                warning(&format!(
                    "the relay broker is running but did not accept a connection within {budget} ms ({code}): it is busy; swarm status shows it"
                ));
            }
            return Err(error);
        }
        let base = (50u64 << attempt.min(3)).min(400);
        let jitter = u64::from(std::process::id()) ^ now();
        std::thread::sleep(Duration::from_millis(
            (base + jitter % (base / 2 + 1)).min(400).min(left),
        ));
        attempt += 1;
    }
}

struct Rpc {
    reader: BufReader<UnixStream>,
    deadline: Deadline,
}
impl Rpc {
    fn send(&mut self, frame: &Value) -> io::Result<()> {
        let left = self.deadline.ends().saturating_sub(now());
        if left == 0 {
            return Err(io::ErrorKind::TimedOut.into());
        }
        self.reader
            .get_mut()
            .set_write_timeout(Some(Duration::from_millis(left)))?;
        let mut bytes = serde_json::to_vec(frame)?;
        bytes.push(b'\n');
        self.reader.get_mut().write_all(&bytes)
    }
    /// one line, read whole before the deadline however many reads it takes, and refused once the deadline passed
    fn line(&mut self) -> io::Result<Vec<u8>> {
        const CAP: usize = 64 * 1024 * 1024;
        let mut bytes = Vec::new();
        loop {
            let left = self.deadline.ends().saturating_sub(now());
            if left == 0 {
                return Err(io::ErrorKind::TimedOut.into());
            }
            if self.reader.buffer().is_empty() {
                let timeout = Some(Duration::from_millis(left));
                match self.reader.get_mut().set_read_timeout(timeout) {
                    // macOS refuses a timeout on a socket its peer shut down, whose reads no longer block
                    Err(error) if error.raw_os_error() != Some(libc::EINVAL) => return Err(error),
                    _ => {}
                }
            }
            let buffer = match self.reader.fill_buf() {
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                read => read?,
            };
            if buffer.is_empty() {
                return Err(io::ErrorKind::UnexpectedEof.into());
            }
            let (taken, whole) = match buffer.iter().position(|b| *b == b'\n') {
                Some(at) => (at + 1, true),
                None => (buffer.len(), false),
            };
            bytes.extend_from_slice(&buffer[..taken]);
            self.reader.consume(taken);
            if bytes.len() > CAP {
                return Err(io::ErrorKind::UnexpectedEof.into());
            }
            if whole {
                break;
            }
        }
        if now() >= self.deadline.ends() {
            return Err(io::ErrorKind::TimedOut.into());
        }
        Ok(bytes)
    }
    /// the result of request `id`; a `hook_deadline` moves the deadline only with `extend`, while the hook result is awaited
    fn response(&mut self, id: u64, extend: bool) -> io::Result<Value> {
        loop {
            let bytes = self.line()?;
            if bytes.iter().all(|b| b.is_ascii_whitespace()) {
                continue;
            }
            let frame: Value = serde_json::from_slice(&bytes)?;
            if frame["method"] == "hook_deadline" {
                if extend && let Some(ends) = frame["params"]["ends"].as_u64() {
                    self.deadline.move_to(ends);
                }
            } else if frame["id"].as_u64() == Some(id) {
                return frame
                    .get("result")
                    .cloned()
                    .ok_or_else(|| io::Error::other("RPC error"));
            }
        }
    }
}

/// `raw` as a file open for reading from its start, with no name left on disk
fn unnamed_file(raw: &[u8]) -> io::Result<fs::File> {
    let path = std::env::temp_dir().join(format!("scp-hook-{}-{}", std::process::id(), now()));
    let mut file = OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&path)?;
    fs::remove_file(&path)?;
    file.write_all(raw)?;
    file.seek(io::SeekFrom::Start(0))?;
    Ok(file)
}

/// the CLI's own hook in place of this process, reading `raw`: its parent stays the harness that a child of this process would not see,
/// and it counts from this hook's start to this hook's deadline
fn replace_with_cli(
    origin: u64,
    launcher: &[String],
    args: &[String],
    raw: &[u8],
    deadline: &Deadline,
) -> io::Result<()> {
    let Some(program) = launcher.first() else {
        return Ok(());
    };
    let input = unnamed_file(raw)?;
    if unsafe { libc::dup2(input.as_raw_fd(), 0) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Err(Command::new(program)
        .args(&launcher[1..])
        .arg("hook")
        .args(args)
        .env("SCP_ROUTED", "ts")
        .env(HOOK_ORIGIN, origin.to_string())
        .env(
            "SCP_HOOK_DEADLINE_MS",
            deadline.ends().saturating_sub(origin).max(1).to_string(),
        )
        .exec())
}

fn fallback(
    origin: u64,
    launcher: &[String],
    args: &[String],
    raw: Vec<u8>,
    env: &HashMap<String, String>,
    deadline: &Deadline,
    caller: Caller,
) -> io::Result<()> {
    if caller.routed {
        return replace_with_cli(origin, launcher, args, &raw, deadline);
    }
    let Some(program) = launcher.first() else {
        return Ok(());
    };
    let mut command = Command::new(program);
    if let Some(tz) = env.get("TZ") {
        command.env("TZ", tz);
    }
    let mut child = command
        .args(&launcher[1..])
        .arg("hook")
        .args(args)
        .env("SCP_ROUTED", "ts")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()?;
    if let Some(mut input) = child.stdin.take() {
        std::thread::spawn(move || {
            let _ = input.write_all(&raw);
        });
    }
    deadline
        .shared
        .0
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .child = Some(child.id() as i32);
    let forwarding = child.stdout.take().map(|mut output| {
        let deadline = deadline.clone();
        std::thread::spawn(move || {
            let mut bytes = [0u8; 8192];
            loop {
                match output.read(&mut bytes) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        deadline
                            .shared
                            .0
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .attempted = true;
                        let _ = Fd(1).write_all(&bytes[..n]);
                    }
                }
            }
        })
    });
    loop {
        if child.try_wait()?.is_some() {
            deadline
                .shared
                .0
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .child = None;
            if let Some(thread) = forwarding {
                let _ = thread.join();
            }
            deadline.print(None);
            return Ok(());
        }
        if now() >= deadline.ends() {
            let _ = child.kill();
            let _ = child.wait();
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// `run` as a binary entry: silent on panic and on errors, since a hook never fails its harness
/// set by the router and on the CLI a hook gives way to: when the hook began, in epoch ms, which the process running it did not see
pub const HOOK_ORIGIN: &str = "SCP_HOOK_ORIGIN";

/// who a hook runs for
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Caller {
    /// the process that ran the hook command, which is not this one's parent when a router stands between them
    pub ppid: i32,
    /// whether the CLI's router handed this hook over, so the CLI's own hook takes this process's place rather than starting under it
    pub routed: bool,
}

pub fn entry(origin: u64, argv: &[String]) {
    // SAFETY: getppid cannot fail
    let ppid = unsafe { libc::getppid() };
    entry_for(
        origin,
        argv,
        Caller {
            ppid,
            routed: false,
        },
    );
}

pub fn entry_for(origin: u64, argv: &[String], caller: Caller) {
    std::panic::set_hook(Box::new(|_| {}));
    let _ = std::panic::catch_unwind(|| run(origin, argv, caller));
}

pub fn run(origin: u64, argv: &[String], caller: Caller) -> io::Result<()> {
    let Some((launcher, args)) = parse_argv(argv) else {
        return Ok(());
    };
    let env: HashMap<String, String> = std::env::vars_os()
        .map(|(k, v)| {
            (
                k.to_string_lossy().into_owned(),
                v.to_string_lossy().into_owned(),
            )
        })
        .collect();
    process::system_zone();
    if args.iter().any(|a| a == "--cowork-only") && !cowork_live(&env) {
        return Ok(());
    }
    if env.get("SCP_OBJ_CHAT").is_some_and(|chat| !chat.is_empty()) {
        return Ok(());
    }
    let agy = args.first().is_some_and(|a| a == "agy");
    let ends = deadline_override(&env).map_or_else(
        || hook_ends(agy, origin, now()),
        |ms| origin.saturating_add(ms),
    );
    let deadline = Deadline::new(ends, agy);
    deadline.watchdog();
    let mut raw = Vec::new();
    if let Err(error) = io::stdin().take(STDIN_CAP).read_to_end(&mut raw) {
        deadline.print(None);
        return Err(error);
    }
    if subagent_skip(args, &raw) {
        return Ok(());
    }
    let payload: Value = serde_json::from_slice(&raw).unwrap_or(json!({}));
    if event_of(args, &payload) == "permissionrequest" {
        let result = permission_rpc(origin, caller, args, &raw, payload, &env, &deadline);
        deadline.print(None);
        return result;
    }
    if env.get("SCP_ENGINE").is_some_and(|s| s == "ts") {
        let result = fallback(origin, launcher, args, raw, &env, &deadline, caller);
        deadline.print(None);
        return result;
    }
    let result = run_rpc(origin, caller, launcher, args, raw, &env, &deadline);
    deadline.print(None);
    result
}

pub fn session_start(args: &[String], payload: &Value, env: &HashMap<String, String>) -> bool {
    if env.get("SCP_TRANSPORT").is_some_and(|s| s == "cloud")
        || args.iter().any(|s| s == "--subagent")
    {
        return false;
    }
    if let Some(index) = args.iter().position(|s| s == "--wake")
        && args
            .get(index + 1)
            .and_then(|s| s.parse::<f64>().ok())
            .is_some_and(|n| n.is_finite() && n > 0.0)
    {
        return false;
    }
    event_of(args, payload) == "sessionstart"
}

/// the event a hook runs for, as the broker's renderer reads it: the payload's name, else the second positional word; its ASCII
/// letters, lowercase
pub fn event_of(args: &[String], payload: &Value) -> String {
    let positional: Vec<_> = args
        .iter()
        .enumerate()
        .filter(|(i, arg)| {
            ![
                "--cowork-only",
                "--block-stop-on-unread",
                "--no-inject",
                "--subagent",
                "--push-wait",
                "--wake",
            ]
            .contains(&arg.as_str())
                && !i
                    .checked_sub(1)
                    .is_some_and(|prev| ["--push-wait", "--wake"].contains(&args[prev].as_str()))
        })
        .map(|(_, s)| s)
        .collect();
    let named = payload
        .get("hook_event_name")
        .filter(|v| !v.is_null())
        .or_else(|| payload.get("hookEventName"));
    let event = named
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| positional.get(1).map(|s| s.as_str()))
        .unwrap_or("");
    event
        .chars()
        .filter(|c| c.is_ascii_alphabetic())
        .collect::<String>()
        .to_ascii_lowercase()
}

/// the hook frame of a permission request: its payload never shrunk and `--whole` added to its args, or None when that line would
/// be over the limit, as then no request is sent (SPEC 8.10)
pub fn whole_frame(mut params: Value) -> Option<Value> {
    if let Some(args) = params["args"].as_array_mut() {
        args.push(json!("--whole"));
    }
    let frame = json!({"jsonrpc":"2.0","id":2,"method":"hook","params":params});
    (encoded_len(&frame) <= LINE_LIMIT).then_some(frame)
}

fn run_rpc(
    origin: u64,
    caller: Caller,
    launcher: &[String],
    args: &[String],
    raw: Vec<u8>,
    env: &HashMap<String, String>,
    deadline: &Deadline,
) -> io::Result<()> {
    let mut payload: Value = serde_json::from_slice(&raw).unwrap_or(json!({}));
    if !payload.is_object() {
        payload = json!({});
    }
    let ppid = caller.ppid;
    let procs = process::collect(ppid, env);
    let dir = relay_dir(env);
    let start = session_start(args, &payload, env)
        && !(env
            .get("CLAUDE_CODE_ENTRYPOINT")
            .is_some_and(|s| s == "remote_cowork")
            && !dir.exists());
    let stream = connect(&dir, launcher, env, start, deadline)?;
    let mut rpc = Rpc {
        reader: BufReader::new(stream),
        deadline: deadline.clone(),
    };
    rpc.send(&json!({"jsonrpc":"2.0","id":1,"method":"hello","params":{"protocol":"scp/1","capabilities":["local_addresses"],"observe":true}}))?;
    let hello = rpc.response(1, false)?;
    if !hello["capabilities"]
        .as_array()
        .is_some_and(|a| a.iter().any(|c| c == "hook"))
    {
        drop(rpc);
        return fallback(origin, launcher, args, raw, env, deadline, caller);
    }
    let params = hook_params(origin, args, payload, env, deadline, ppid, procs)?;
    rpc.send(&hook_frame(params))?;
    deliver(rpc, deadline)
}

/// the `hook` params of this run
fn hook_params(
    origin: u64,
    args: &[String],
    payload: Value,
    env: &HashMap<String, String>,
    deadline: &Deadline,
    ppid: i32,
    procs: Vec<process::Proc>,
) -> io::Result<Value> {
    let names: Vec<String> = serde_json::from_str(include_str!(
        "../../../packages/spec/schema/broker/hook-env.json"
    ))?;
    let filtered: HashMap<_, _> = env.iter().filter(|(k, _)| names.contains(k)).collect();
    let mut params = json!({"args":args,"payload":payload,"env":filtered,"origin":origin,"ends":deadline.ends(),"ppid":ppid,"procs":procs});
    if let Some(cwd) = std::env::current_dir()
        .ok()
        .and_then(|cwd| cwd.to_str().map(str::to_owned))
    {
        params["cwd"] = json!(cwd);
    }
    Ok(params)
}

/// the connect and hello budget of a permission request: a broker that does not answer at once gets no request
const PERMISSION_REACH_MS: u64 = 500;

/// a Claude Code permission request (SPEC 8.11): sent whole, only to a broker that serves approvals and answers at once, and never
/// to the CLI, which would print nothing for it; anything else prints nothing and leaves Claude Code's own dialog to decide
fn permission_rpc(
    origin: u64,
    caller: Caller,
    args: &[String],
    raw: &[u8],
    payload: Value,
    env: &HashMap<String, String>,
    deadline: &Deadline,
) -> io::Result<()> {
    if raw.len() as u64 >= STDIN_CAP
        || !payload.is_object()
        || env.get("SCP_TRANSPORT").is_some_and(|s| s == "cloud")
        || env.get("SCP_ENGINE").is_some_and(|s| s == "ts")
    {
        return Ok(());
    }
    let reach = Deadline::new(now() + PERMISSION_REACH_MS, false);
    let path = socket_path(&relay_dir(env), unsafe { libc::getuid() });
    let Ok(stream) = timed_connect(&path, reach.ends()) else {
        return Ok(());
    };
    let mut rpc = Rpc {
        reader: BufReader::new(stream),
        deadline: reach,
    };
    rpc.send(&json!({"jsonrpc":"2.0","id":1,"method":"hello","params":{"protocol":"scp/1","capabilities":["local_addresses"],"observe":true}}))?;
    let hello = rpc.response(1, false)?;
    if !reached(&hello, &rpc.deadline) {
        return Ok(());
    }
    rpc.deadline = deadline.clone();
    let procs = process::collect(caller.ppid, env);
    let params = hook_params(origin, args, payload, env, deadline, caller.ppid, procs)?;
    let Some(frame) = whole_frame(params) else {
        return Ok(());
    };
    rpc.send(&frame)?;
    deliver(rpc, deadline)
}

/// whether a broker that serves hooks and approvals answered `hello` within `reach`: decoded and checked before it ran out
fn reached(hello: &Value, reach: &Deadline) -> bool {
    let serves = |name: &str| {
        hello["capabilities"]
            .as_array()
            .is_some_and(|a| a.iter().any(|c| c == name))
    };
    serves("hook") && serves("approvals") && now() < reach.ends()
}

/// prints the `hook` result and confirms what was printed
fn deliver(mut rpc: Rpc, deadline: &Deadline) -> io::Result<()> {
    let result = rpc.response(2, true)?;
    if let Some(stderr) = result["stderr"].as_str().filter(|s| !s.is_empty()) {
        let _ = writeln!(io::stderr(), "{}", stderr.lines().next().unwrap_or(""));
    }
    let stdout = result["stdout"].as_str().filter(|s| !s.is_empty());
    let printed = deadline.print(stdout);
    if printed
        && stdout.is_some()
        && now() < deadline.ends()
        && let Some(commit) = result["commit"].as_str()
    {
        rpc.send(
            &json!({"jsonrpc":"2.0","id":3,"method":"hook_commit","params":{"commit":commit}}),
        )?;
        rpc.response(3, false)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn params(payload: Value) -> Value {
        json!({"args": ["claude", "PermissionRequest"], "payload": payload, "env": {}, "origin": 1, "ends": 2, "ppid": 3, "procs": []})
    }

    /// an RPC with `ms` left, whose broker side `script` writes
    fn scripted(ms: u64, script: impl FnOnce(UnixStream) + Send + 'static) -> Rpc {
        let (client, broker) = UnixStream::pair().unwrap();
        std::thread::spawn(move || script(broker));
        Rpc {
            reader: BufReader::new(client),
            deadline: Deadline::new(now() + ms, false),
        }
    }

    fn frame(value: Value) -> Vec<u8> {
        format!("{value}\n").into_bytes()
    }

    #[test]
    fn a_hello_counts_against_one_deadline_and_only_the_hook_result_may_move_it() {
        let hello = frame(
            json!({"jsonrpc": "2.0", "id": 1, "result": {"capabilities": ["hook", "approvals"]}}),
        );
        let dribbled = hello.clone();
        let mut rpc = scripted(300, move |mut broker| {
            for byte in dribbled {
                std::thread::sleep(Duration::from_millis(15));
                let _ = broker.write_all(&[byte]);
            }
        });
        let started = now();
        assert!(
            rpc.response(1, false).is_err(),
            "a hello in parts past the budget"
        );
        assert!(
            now() - started < 1_000,
            "given up at the deadline, not per read"
        );

        let moved = frame(
            json!({"jsonrpc": "2.0", "method": "hook_deadline", "params": {"ends": now() + 60_000}}),
        );
        let late = hello.clone();
        let mut rpc = scripted(300, move |mut broker| {
            let _ = broker.write_all(&moved);
            std::thread::sleep(Duration::from_millis(600));
            let _ = broker.write_all(&late);
        });
        let ends = rpc.deadline.ends();
        assert!(
            rpc.response(1, false).is_err(),
            "no extension before the hello"
        );
        assert_eq!(rpc.deadline.ends(), ends);

        let moved = frame(
            json!({"jsonrpc": "2.0", "method": "hook_deadline", "params": {"ends": now() + 60_000}}),
        );
        let result = frame(json!({"jsonrpc": "2.0", "id": 2, "result": {"stdout": ""}}));
        let mut rpc = scripted(300, move |mut broker| {
            let _ = broker.write_all(&moved);
            std::thread::sleep(Duration::from_millis(600));
            let _ = broker.write_all(&result);
        });
        assert!(
            rpc.response(2, true).is_ok(),
            "the hook result may take the time it asks for"
        );
    }

    #[test]
    fn a_hello_counts_only_when_it_was_checked_within_the_reach() {
        let hello = json!({"capabilities": ["hook", "approvals"]});
        assert!(reached(&hello, &Deadline::new(now() + 1_000, false)));
        assert!(
            !reached(&hello, &Deadline::new(now(), false)),
            "checked once the reach ran out"
        );
        let hook_only = json!({"capabilities": ["hook"]});
        assert!(!reached(&hook_only, &Deadline::new(now() + 1_000, false)));
    }

    extern "C" fn nothing(_: libc::c_int) {}

    #[test]
    fn a_read_a_signal_interrupts_is_tried_again() {
        // a handler without SA_RESTART, so that the signal interrupts the blocked receive
        unsafe {
            let mut action: libc::sigaction = std::mem::zeroed();
            action.sa_sigaction = nothing as extern "C" fn(libc::c_int) as usize;
            libc::sigaction(libc::SIGUSR2, &action, std::ptr::null_mut());
        }
        let line = frame(json!({"jsonrpc": "2.0", "id": 1, "result": {"capabilities": ["hook"]}}));
        let mut rpc = scripted(2_000, move |mut broker| {
            std::thread::sleep(Duration::from_millis(400));
            let _ = broker.write_all(&line);
        });
        let reader = unsafe { libc::pthread_self() } as usize;
        let interrupt = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(150));
            unsafe { libc::pthread_kill(reader as libc::pthread_t, libc::SIGUSR2) };
        });
        assert!(
            rpc.response(1, false).is_ok(),
            "the interrupted read went on"
        );
        interrupt.join().unwrap();
    }

    /// a request whose line is `size` bytes, newline included
    fn sized(size: usize) -> Value {
        let line = |fill: usize| {
            let payload = json!({"hook_event_name": "PermissionRequest", "tool_input": {"command": "x".repeat(fill)}});
            encoded_len(&whole_frame(params(payload)).unwrap_or(json!({}))).max(1)
        };
        let fill = size - (line(10) - 10);
        let payload = json!({"hook_event_name": "PermissionRequest", "tool_input": {"command": "x".repeat(fill)}});
        params(payload)
    }

    #[test]
    fn a_permission_request_goes_whole_or_not_at_all() {
        let frame = whole_frame(sized(LINE_LIMIT)).unwrap();
        assert_eq!(encoded_len(&frame), LINE_LIMIT);
        assert_eq!(
            frame["params"]["args"],
            json!(["claude", "PermissionRequest", "--whole"])
        );
        assert_eq!(frame["params"]["payload"], sized(LINE_LIMIT)["payload"]);
        assert!(
            whole_frame(sized(LINE_LIMIT + 1)).is_none(),
            "one byte over"
        );
        let items: Vec<Value> = (0..65).map(|i| json!(i)).collect();
        let wide = whole_frame(params(json!({"tool_input": {"edits": items}}))).unwrap();
        assert_eq!(
            wide["params"]["payload"]["tool_input"]["edits"]
                .as_array()
                .unwrap()
                .len(),
            65
        );
        let mut deep = params(json!({"tool_input": {}}));
        deep["procs"] = json!([{"pid": 1, "ppid": 0, "start": null, "args": "y".repeat(LINE_LIMIT), "comm": "z"}]);
        assert!(
            whole_frame(deep).is_none(),
            "the frame, not only the payload, is measured"
        );
        let mut big = params(json!({"tool_input": {}}));
        big["env"] = json!({"HOME": "h".repeat(LINE_LIMIT)});
        assert!(whole_frame(big).is_none());
        let shrunk = hook_frame(sized(LINE_LIMIT + 1));
        assert!(
            shrunk["params"]["args"]
                .as_array()
                .unwrap()
                .iter()
                .all(|a| a != "--whole"),
            "other events still shrink"
        );
    }

    #[test]
    fn the_event_is_read_as_the_renderer_reads_it() {
        let args = |words: &[&str]| words.iter().map(|w| w.to_string()).collect::<Vec<_>>();
        assert_eq!(
            event_of(
                &args(&["claude"]),
                &json!({"hook_event_name": " PermissionRequest "})
            ),
            "permissionrequest"
        );
        assert_eq!(
            event_of(
                &args(&["claude", "--no-inject", "PermissionRequest"]),
                &json!({})
            ),
            "permissionrequest"
        );
        assert_eq!(
            event_of(
                &args(&["claude", "Stop"]),
                &json!({"hookEventName": "SessionStart"})
            ),
            "sessionstart"
        );
    }

    #[test]
    fn connect_budget_and_cutoff_share_one_clock_reading() {
        let mut time = 2999;
        let window = connect_window(5000, || {
            time += 1;
            time
        });
        assert_eq!(window, (1000, 4000));
    }

    #[test]
    fn a_reply_written_before_the_broker_closed_is_still_read() {
        let (stream, mut broker) = UnixStream::pair().unwrap();
        let mut rpc = Rpc {
            reader: BufReader::new(stream),
            deadline: Deadline::new(now() + 5000, false),
        };
        let reply = r#"{"jsonrpc":"2.0","id":2,"result":{"stdout":"started"}}"#;
        writeln!(broker, "{reply}").unwrap();
        drop(broker);

        assert_eq!(rpc.response(2, false).unwrap()["stdout"], "started");
    }

    #[test]
    fn process_frame_stays_legacy_only() {
        let proc = super::process::Proc {
            pid: 42,
            ppid: 2,
            start: Some("Mon-Jan-1-00:00:00-2024".into()),
            args: "agent".into(),
            comm: "agent".into(),
        };
        assert_eq!(
            serde_json::to_value(proc).unwrap(),
            serde_json::json!({
                "pid":42, "ppid":2, "start":"Mon-Jan-1-00:00:00-2024", "args":"agent", "comm":"agent"
            })
        );
    }

    #[test]
    fn a_started_broker_keeps_the_native_mode_and_store() {
        for key in ["SCP_NATIVE", "SCP_SWARM_BIN", "SCP_STORE"] {
            assert!(DAEMON_ENV.contains(&key), "{key}");
        }
    }
}
