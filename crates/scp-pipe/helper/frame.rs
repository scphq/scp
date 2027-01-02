use crate::child::Group;
use crate::common::{Log, Result, outcome, owned, signal, wait, wide};
use crate::{cases, token};
use scp_pipe::fixtures;
use std::collections::BTreeMap;
use std::fs;
use std::os::windows::io::{AsRawHandle, OwnedHandle};
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};
use windows_sys::Win32::Storage::FileSystem::SYNCHRONIZE;
use windows_sys::Win32::System::Threading::{EVENT_MODIFY_STATE, OpenEventW};

type ServerPid = std::result::Result<u32, u32>;

static LOG: OnceLock<Mutex<Log>> = OnceLock::new();
static REFUSALS: Mutex<Vec<(String, String, String)>> = Mutex::new(Vec::new());
static SERVER_PIDS: Mutex<Vec<ServerPid>> = Mutex::new(Vec::new());

fn log() -> std::sync::MutexGuard<'static, Log> {
    LOG.get().unwrap().lock().unwrap()
}

fn refusal(object: &str, reason: &str, sddl: &str) {
    log()
        .line("refusal", format!("{object} | {reason} | {sddl}"))
        .unwrap();
    REFUSALS
        .lock()
        .unwrap()
        .push((object.into(), reason.into(), sddl.into()));
}

pub fn refusals() -> Vec<(String, String, String)> {
    std::mem::take(&mut *REFUSALS.lock().unwrap())
}

pub fn server_pids() -> Vec<ServerPid> {
    std::mem::take(&mut *SERVER_PIDS.lock().unwrap())
}

pub fn fact(value: impl ToString) {
    log().line("fact", value).unwrap();
}

pub fn check(name: &str, pass: bool, expected: impl ToString, got: impl ToString) {
    log().check(name, pass, expected, got);
}

pub fn success<T, E: std::fmt::Debug + std::fmt::Display>(
    name: &str,
    result: std::result::Result<T, E>,
) -> std::result::Result<T, E> {
    check(name, result.is_ok(), "Ok", outcome(&result));
    result
}

pub struct Job {
    pub retained: Mutex<Vec<OwnedHandle>>,
    pub args: BTreeMap<String, String>,
    pub root: PathBuf,
    pub role: String,
    pub me: token::Facts,
    pub until: Instant,
}

impl Job {
    pub fn leaf(&self) -> PathBuf {
        PathBuf::from(std::env::var_os("LOCALAPPDATA").unwrap()).join(&self.args["leaf"])
    }

    pub fn put(&self, key: &str, value: impl ToString) -> Result {
        fs::write(self.root.join(&self.role).join(key), value.to_string())?;
        Ok(())
    }

    pub fn get(&self, role: &str, key: &str) -> Result<String> {
        Ok(fs::read_to_string(self.root.join(role).join(key))?)
    }

    pub fn pid(&self, role: &str) -> Result<u32> {
        let id = self.get(role, "identity")?;
        Ok(id
            .lines()
            .next()
            .and_then(|s| s.strip_prefix("pid="))
            .ok_or("no pid")?
            .parse()?)
    }

    pub fn event(&self, name: &str) -> Result<OwnedHandle> {
        event(&self.args["events"], name)
    }

    pub fn send(&self, name: &str) -> Result {
        signal(&self.event(name)?)?;
        Ok(())
    }

    pub fn wait(&self, name: &str) -> Result {
        let event = self.event(name)?;
        let stop = self.event("stop")?;
        if wait(&[event.as_raw_handle(), stop.as_raw_handle()], self.until)? != 0 {
            return Err(format!("stop while waiting for {name}").into());
        }
        Ok(())
    }
}

fn event(prefix: &str, name: &str) -> Result<OwnedHandle> {
    let path = wide(format!("{prefix}-{name}"));
    // SAFETY: The event name is terminated and OpenEvent returns a new non-inheritable handle.
    Ok(unsafe {
        owned(OpenEventW(
            EVENT_MODIFY_STATE | SYNCHRONIZE,
            0,
            path.as_ptr(),
        ))?
    })
}

pub fn end() -> std::io::Result<()> {
    log().end()
}

pub fn run() -> Result {
    let path = PathBuf::from(std::env::args_os().nth(1).ok_or("missing job")?);
    let args: BTreeMap<String, String> = fs::read_to_string(&path)?
        .lines()
        .map(|s| {
            s.split_once('=')
                .map(|(k, v)| (k.to_owned(), v.to_owned()))
                .ok_or("invalid job")
        })
        .collect::<std::result::Result<_, _>>()?;
    let limit = Duration::from_secs(args["seconds"].parse::<u64>()?.clamp(1, 150));
    let until = Instant::now() + limit;
    std::thread::spawn(move || {
        std::thread::sleep(limit);
        std::process::exit(124);
    });
    let root = path.parent().ok_or("missing job directory")?.to_owned();
    let role = args["role"].clone();
    let result = root.join(&role).join("result");
    LOG.set(Mutex::new(Log::create(&result)?))
        .map_err(|_| "duplicate log")?;
    std::panic::set_hook(Box::new(|info| {
        if let Ok(mut log) = LOG.get().unwrap().try_lock() {
            let _ = log.line("panic", info);
            let _ = log.end();
        }
    }));
    let low_stop = (role == "low")
        .then(|| event(&args["events"], "stop"))
        .transpose()?;
    let result = execute(root, role, args, until);
    if let Err(error) = &result {
        if let Some(stop) = low_stop {
            signal(&stop)?;
        }
        log().line("error", format!("{error:?} ({error})"))?;
    }
    end()?;
    result
}

fn execute(root: PathBuf, role: String, args: BTreeMap<String, String>, until: Instant) -> Result {
    let job = Job {
        retained: Mutex::default(),
        root,
        role,
        args,
        me: token::read()?,
        until,
    };
    job.put("identity", job.me.record())?;
    assert!(fixtures::set_refusal_hook(refusal));
    assert!(fixtures::set_server_pid_hook(|result| {
        SERVER_PIDS.lock().unwrap().push(result);
    }));
    job.send(&format!("ready-{}", job.role))?;
    job.wait("start")?;
    let cleanup = cases::cleanup::prepare(&job)?;
    let result = run_case(&job);
    job.retained.lock().unwrap().clear();
    cleanup.remove();
    result
}

fn run_case(job: &Job) -> Result {
    let low = if job.role == "c" && matches!(job.args["case"].as_str(), "10" | "25" | "27" | "28") {
        let group = Group::new()?;
        let child = success("spawn", group.spawn(job, "low", 0))?;
        child.ready(job)?;
        Some((group, child))
    } else {
        None
    };
    cases::run(job)?;
    if let Some((_, child)) = &low {
        child.wait(job, "done-low")?;
    }
    if job.args["child"] == "true" && job.role != "low" {
        return Ok(());
    }
    job.send(&format!("done-{}", job.role))?;
    let stop = job.event("stop")?;
    wait(&[stop.as_raw_handle()], job.until)?;
    if let Some((_group, child)) = low {
        child.join(0)?;
    }
    Ok(())
}
