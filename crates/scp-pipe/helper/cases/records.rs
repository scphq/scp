use super::{acquire, admin_reason, busy, deadline, private, system_reason};
use crate::child::Group;
use crate::common::{Result, ok, outcome};
use crate::frame::{Job, check, success};
use crate::raw;
use scp_pipe::{
    Error, Holder, RunId, RunLock, dial, encode_publication, existing_state_dir, fixtures,
    pipe_name, state_dir,
};
use std::fs::{self, File};
use std::io::Write;
use std::os::windows::fs::{symlink_dir, symlink_file};
use std::os::windows::io::AsRawHandle;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};
use windows_sys::Win32::Storage::FileSystem::{
    LOCKFILE_EXCLUSIVE_LOCK, LOCKFILE_FAIL_IMMEDIATELY, LockFileEx, UnlockFileEx,
};
use windows_sys::Win32::System::IO::{OVERLAPPED, OVERLAPPED_0, OVERLAPPED_0_0};

static LOOKUPS: AtomicUsize = AtomicUsize::new(0);

pub(super) struct Held {
    file: File,
    offset: OVERLAPPED,
}

impl Held {
    pub(super) fn release(mut self) -> Result {
        // SAFETY: This synchronous file owns the single byte at the recorded offset.
        unsafe {
            ok(UnlockFileEx(
                self.file.as_raw_handle(),
                0,
                1,
                0,
                &mut self.offset,
            ))?
        };
        Ok(())
    }
}

fn hold(path: &Path) -> Result<Held> {
    let file = File::options().read(true).write(true).open(path)?;
    let mut op = OVERLAPPED {
        Anonymous: OVERLAPPED_0 {
            Anonymous: OVERLAPPED_0_0 {
                Offset: 128,
                OffsetHigh: 0,
            },
        },
        ..Default::default()
    };
    let flags = LOCKFILE_EXCLUSIVE_LOCK | LOCKFILE_FAIL_IMMEDIATELY;
    // SAFETY: The synchronous file handle and byte offset remain valid through the lock attempt.
    unsafe { ok(LockFileEx(file.as_raw_handle(), flags, 0, 1, 0, &mut op))? };
    Ok(Held { file, offset: op })
}

fn state<T>(key: &str, result: std::result::Result<T, Error>, reason: &str) {
    check(
        key,
        matches!(&result, Err(Error::State(s)) if s.ends_with(reason)),
        format!("State {reason}"),
        outcome(&result),
    );
}

fn links(job: &Job, holder: Holder) -> Result {
    for key in ["hard", "symbolic"] {
        let path = job.leaf().with_extension(key);
        let dir = state_dir(Some(path.as_os_str()))?;
        let lock = path.join("broker.lock");
        let publication = path.join("broker.pipe");
        let target = path.join("target");
        let data = encode_publication(&holder.run);
        fs::write(&lock, holder.encode())?;
        fs::write(&target, &data)?;
        let reason = if key == "hard" {
            success(key, fs::hard_link(&target, &publication))?;
            "expected one file link"
        } else {
            success(key, symlink_file(&target, &publication))?;
            "reparse point"
        };
        let held = hold(&lock)?;
        state(&format!("dial-{key}"), dial(&dir, deadline()), reason);
        held.release()?;
        let free = dial(&dir, deadline());
        check(
            &format!("free-{key}"),
            matches!(free, Err(Error::NotRunning)),
            "NotRunning",
            outcome(&free),
        );
        state(
            &format!("acquire-{key}"),
            RunLock::acquire(&dir, deadline()),
            reason,
        );
        let intact = if key == "hard" {
            crate::access::links(&target)? == 2
        } else {
            publication.is_symlink()
                && fs::canonicalize(&publication)? == fs::canonicalize(&target)?
        };
        let valid = intact
            && fs::read_to_string(&publication)? == data
            && fs::read_to_string(&lock)? == holder.encode();
        check(&format!("intact-{key}"), valid, "unchanged", valid);
    }
    let link = job.leaf().with_extension("link");
    success("folder-link", symlink_dir(job.leaf(), &link))?;
    state(
        "folder",
        existing_state_dir(Some(link.as_os_str())),
        "reparse point",
    );
    let intact = link.is_symlink() && fs::canonicalize(link)? == fs::canonicalize(job.leaf())?;
    check("folder-intact", intact, true, intact);
    Ok(())
}

fn own(job: &Job, directory: &[u8]) -> (Holder, String) {
    let holder = Holder {
        pid: std::process::id(),
        created: job.me.created,
        run: RunId::from_bytes([0xab; 16]),
    };
    (holder, pipe_name(&job.me.id.sid, directory, &holder.run))
}

pub(super) fn publish(job: &Job) -> Result<(Held, String)> {
    let path = job.leaf();
    let dir = state_dir(Some(path.as_os_str()))?;
    let (holder, name) = own(job, dir.bytes());
    File::from(dir.create_file("broker.lock")?).write_all(holder.encode().as_bytes())?;
    let held = hold(&path.join("broker.lock"))?;
    File::from(dir.create_file("broker.pipe")?)
        .write_all(encode_publication(&holder.run).as_bytes())?;
    Ok((held, name))
}

pub fn stale(job: &Job) -> Result {
    if job.role == "dead" {
        check(
            "pid",
            std::process::id() != 0,
            "positive",
            std::process::id(),
        );
        return Ok(());
    }
    let group = Group::new()?;
    group.spawn(job, "dead", 0)?.join(0)?;
    let path = job.leaf();
    let dir = state_dir(Some(path.as_os_str()))?;
    let (holder, name) = own(job, dir.bytes());
    let identity = job.get("dead", "identity")?;
    let time = identity
        .lines()
        .find_map(|s| s.strip_prefix("created="))
        .ok_or("no time")?;
    let dead = Holder {
        pid: job.pid("dead")?,
        created: time.parse()?,
        ..holder
    };
    let admin = Holder {
        pid: job.args["admin"].parse()?,
        created: job.args["created"].parse()?,
        ..holder
    };
    let system = Holder {
        pid: 4,
        created: 1,
        ..holder
    };
    let lock = path.join("broker.lock");
    let publication = path.join("broker.pipe");
    let record = holder.encode();
    let other = encode_publication(&RunId::from_bytes([5; 16]));
    let right = encode_publication(&holder.run);
    let _server = raw::server(&name, &private(job))?;
    let limit = Duration::from_millis(500);
    for (key, text) in [
        ("empty", String::new()),
        ("half", record[..record.len() / 2].to_owned()),
        ("upper", record.to_ascii_uppercase()),
        ("crlf", record.replace('\n', "\r\n")),
        ("long", "a".repeat(67)),
        ("dead", dead.encode()),
    ] {
        fs::write(&lock, &text)?;
        fs::write(&publication, &other)?;
        let free = dial(&dir, deadline());
        check(
            &format!("free-{key}"),
            matches!(free, Err(Error::NotRunning)),
            "NotRunning",
            outcome(&free),
        );
        drop(success(&format!("ours-{key}"), acquire(&dir))?);
        fs::write(&lock, text)?;
        fs::write(&publication, &right)?;
        let held = hold(&lock)?;
        busy(key, limit, |end| dial(&dir, end));
        held.release()?;
    }
    fs::write(&lock, &record)?;
    fs::remove_file(&publication)?;
    let held = hold(&lock)?;
    busy("missing", limit, |end| dial(&dir, end));
    fs::write(&publication, other)?;
    busy("another", limit, |end| dial(&dir, end));
    held.release()?;
    fs::write(&publication, right)?;
    let reused = Holder {
        created: holder.created + 1,
        ..holder
    };
    fs::write(&lock, reused.encode())?;
    let held = hold(&lock)?;
    busy("reused", limit, |end| dial(&dir, end));
    held.release()?;
    assert!(fixtures::set_lookup_hook(|_| {
        LOOKUPS.fetch_add(1, Ordering::Relaxed);
    }));
    for (key, peer) in [("admin", admin), ("system", system)] {
        fs::write(&lock, peer.encode())?;
        let held = hold(&lock)?;
        let (valid, reason) = if key == "admin" {
            admin_reason(job, peer.pid)
        } else {
            system_reason()
        };
        LOOKUPS.store(0, Ordering::Relaxed);
        let end = deadline();
        let result = dial(&dir, end);
        let early = Instant::now() < end;
        let count = LOOKUPS.load(Ordering::Relaxed);
        let (correct, expected) = if key == "admin" {
            (matches!(result, Err(Error::Identity)), "Identity")
        } else {
            (matches!(result, Err(Error::PossiblyMixed)), "PossiblyMixed")
        };
        let actual = outcome(&result);
        check(
            key,
            valid && correct && count == 2 && early,
            format!("{expected} after two lookups before deadline"),
            format!("{actual} {reason} lookups={count} before_deadline={early}"),
        );
        held.release()?;
    }
    fs::write(&lock, record)?;
    let held = hold(&lock)?;
    drop(success("good", dial(&dir, deadline()))?);
    held.release()?;
    links(job, holder)
}
