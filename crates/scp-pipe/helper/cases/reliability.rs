pub mod inheritance;
pub mod readers;

use super::{acquire, deadline};
use crate::access::{self, Ace};
use crate::common::{Result, Security, outcome};
use crate::frame::{Job, check, success};
use scp_pipe::fixtures::release_lock;
use scp_pipe::{
    Acquired, Conn, Error, Holder, Listener, PrivateDir, RunId, RunLock, dial, encode_publication,
    state_dir,
};
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::AsRawHandle;
use std::path::Path;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::thread;
use std::time::{Duration, Instant};
use windows_sys::Wdk::Storage::FileSystem::NtSetSecurityObject;
use windows_sys::Win32::Security::{
    DACL_SECURITY_INFORMATION, PROTECTED_DACL_SECURITY_INFORMATION,
};
use windows_sys::Win32::Storage::FileSystem::WRITE_DAC;

const TWO: Duration = Duration::from_secs(2);
const FIVE: Duration = Duration::from_secs(5);

struct Broker {
    dir: PrivateDir,
    lock: RunLock,
    listener: Listener,
    client: Conn,
    server: Conn,
}

impl Broker {
    fn new(path: &Path) -> Result<Self> {
        let dir = state_dir(Some(path.as_os_str()))?;
        let lock = acquire(&dir)?;
        let listener = Listener::bind(&lock)?;
        listener.publish()?;
        let client = dial(&dir, deadline())?;
        let server = listener.accept()?;
        Ok(Self {
            dir,
            lock,
            listener,
            client,
            server,
        })
    }
}

fn eof(key: &str, conn: &Conn) {
    let read = conn.read(&mut [0], Some(Instant::now() + TWO));
    check(key, matches!(read, Ok(0)), "Ok(0)", format!("{read:?}"));
}

fn blocked(key: &str, result: io::Result<()>, folder: bool) {
    let code = result.as_ref().err().and_then(io::Error::raw_os_error);
    check(
        key,
        code == Some(32) || (folder && code == Some(5)),
        if folder { "code 32 or 5" } else { "code 32" },
        outcome(&result),
    );
}

fn rename(path: &Path, target: &Path) -> io::Result<()> {
    // The last mutation worker may still be dropping its directory handle.
    let until = Instant::now() + TWO;
    loop {
        match fs::rename(path, target) {
            Err(e) if matches!(e.raw_os_error(), Some(5 | 32)) && Instant::now() < until => {
                thread::sleep(Duration::from_millis(10));
            }
            result => return result,
        }
    }
}

fn set_dacl(folder: &File, sd: &Security) -> Result {
    let flags = DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION;
    // SAFETY: The WRITE_DAC handle and converted descriptor live through this synchronous call.
    let status =
        unsafe { NtSetSecurityObject(folder.as_raw_handle(), flags, sd.0.lpSecurityDescriptor) };
    if status != 0 {
        return Err(format!("NtSetSecurityObject: {status:#x}").into());
    }
    Ok(())
}

fn narrow(job: &Job, path: &Path, observe: impl FnOnce(Instant) -> Result) -> Result {
    let before = access::file(path)?;
    if !before.protected || !before.private(&job.me.sid, 3) {
        return Err(format!("unexpected initial folder: {}", before.sddl).into());
    }
    let original = Security::new(&before.sddl)?;
    let limited = Security::new(&format!(
        "D:P(D;OICI;FA;;;NU)(A;OICI;0x1e01ff;;;{})",
        job.me.sid
    ))?;
    let folder = access::open(path, WRITE_DAC)?;
    let since = Instant::now();
    set_dacl(&folder, &limited)?;
    let result = access::file(path).and_then(|view| {
        let entries = [
            Ace(1, 3, 0x1f01ff, "S-1-5-2".into()),
            Ace(0, 3, 0x1e01ff, job.me.sid.clone()),
        ];
        check(
            "folder-narrow",
            view.protected
                && view.owner == before.owner
                && view.entries == entries
                && view.labels == before.labels,
            "only DELETE removed",
            view.sddl,
        );
        observe(since)
    });
    set_dacl(&folder, &original)?;
    let after = access::file(path)?;
    check(
        "folder-restore",
        after.protected && after.private(&job.me.sid, 3),
        before.sddl,
        after.sddl,
    );
    result
}

type Accepted = (std::result::Result<Conn, Error>, Instant);

fn pending(key: &str, rx: &Receiver<Accepted>, duration: Duration) -> Result {
    let start = Instant::now();
    let result = rx.recv_timeout(duration);
    let elapsed = start.elapsed();
    let pass = matches!(result, Err(RecvTimeoutError::Timeout)) && elapsed >= duration;
    let got = match result {
        Ok((result, _)) => outcome(&result),
        Err(error) => format!("{error:?}"),
    };
    check(
        key,
        pass,
        format!("pending for {duration:?}"),
        format!("{got} after {elapsed:?}"),
    );
    if !pass {
        return Err(format!("{key}: accept did not stay pending").into());
    }
    Ok(())
}

fn stopped(key: &str, broker: &Broker, rx: &Receiver<Accepted>, since: Instant) -> Result {
    let (result, at) = rx.recv_timeout(FIVE.saturating_sub(since.elapsed()))?;
    let elapsed = at.checked_duration_since(since);
    let min = if key == "publication" {
        Duration::from_secs(1)
    } else {
        Duration::ZERO
    };
    let expected = if key == "folder" {
        Error::State("directory: invalid owner grant".into())
    } else {
        Error::Identity
    };
    let correct = match (&result, &expected) {
        (Err(Error::Identity), Error::Identity) => true,
        (Err(Error::State(got)), Error::State(want)) => got == want,
        _ => false,
    };
    check(
        &format!("{key}-stop"),
        correct && elapsed.is_some_and(|t| (min..=FIVE).contains(&t)),
        format!("{expected:?} in {min:?}..5s"),
        format!("{} elapsed={elapsed:?}", outcome(&result)),
    );
    let reason = broker.listener.closed_reason();
    check(
        &format!("{key}-reason"),
        reason == Some(expected.to_string()),
        expected,
        format!("{reason:?}"),
    );
    eof(&format!("{key}-client"), &broker.client);
    eof(&format!("{key}-server"), &broker.server);
    Ok(())
}

fn replace_record(job: &Job, path: &Path, run: RunId) -> Result {
    let file = path.join("broker.lock");
    let mut bytes = Vec::new();
    File::open(&file)?.take(66).read_to_end(&mut bytes)?;
    let mut holder = Holder::parse(&bytes)?;
    if holder.run != run || holder.pid != std::process::id() || holder.created != job.me.created {
        return Err("wrong original holder".into());
    }
    holder.run = RunId::from_bytes(if run == RunId::from_bytes([0; 16]) {
        [1; 16]
    } else {
        [0; 16]
    });
    let other = holder.encode();
    check(
        "record-size",
        other.len() == bytes.len(),
        bytes.len(),
        other.len(),
    );
    File::options()
        .write(true)
        .open(file)?
        .write_all(other.as_bytes())?;
    Ok(())
}

fn restart(key: &str, dir: &PrivateDir) -> Result<(Listener, RunId)> {
    let acquired = RunLock::acquire(dir, Instant::now());
    check(
        &format!("{key}-free"),
        matches!(acquired, Ok(Acquired::Ours(_))),
        "Ours on first attempt",
        match &acquired {
            Ok(Acquired::Ours(_)) => "Ours".into(),
            Ok(Acquired::Held(h)) => format!("Held({h:?})"),
            Err(error) => format!("{error:?} ({error})"),
        },
    );
    let Acquired::Ours(lock) = acquired? else {
        return Err("lock still held".into());
    };
    let listener = Listener::bind(&lock)?;
    listener.publish()?;
    Ok((listener, *lock.run()))
}

fn resumed(key: &str, dir: &PrivateDir, listener: &Listener) -> Result {
    let _client = success(&format!("{key}-dial"), dial(dir, deadline()))?;
    let _server = listener.accept()?;
    listener.close()?;
    Ok(())
}

fn exercise(job: &Job, key: &str, broker: &Broker, rx: &Receiver<Accepted>) -> Result {
    let path = job.leaf().with_extension(key);
    let publication = path.join("broker.pipe");
    let dir = &broker.dir;
    pending(&format!("{key}-idle"), rx, Duration::from_millis(1500))?;
    match key {
        "kept" => {
            blocked(
                "kept-rename",
                fs::rename(&path, path.with_extension("moved")),
                true,
            );
            blocked(
                "kept-lock",
                fs::remove_file(path.join("broker.lock")),
                false,
            );
            pending("kept-pending", rx, Duration::from_secs(3))?;
            let _client = success("kept-dial", dial(dir, deadline()))?;
            let _server = success("kept-accept", rx.recv_timeout(FIVE)?.0)?;
            return Ok(());
        }
        "free" => {
            let since = Instant::now();
            release_lock(&broker.lock)?;
            stopped(key, broker, rx, since)?;
        }
        "lock" => {
            let held = RunLock::acquire(dir, Instant::now() + TWO)?;
            let valid = matches!(&held, Acquired::Held(h) if h.pid == std::process::id()
                && h.run == *broker.lock.run());
            let got = match held {
                Acquired::Held(h) => format!("{h:?}"),
                Acquired::Ours(_) => "Ours".into(),
            };
            check("lock-held", valid, "Held by this broker", got);
            let since = Instant::now();
            release_lock(&broker.lock)?;
            let (next, run) = restart(key, dir)?;
            stopped(key, broker, rx, since)?;
            let bytes = fs::read(&publication)?;
            let expected = encode_publication(&run);
            check(
                "lock-survived",
                bytes == expected.as_bytes() && run != *broker.lock.run(),
                expected,
                String::from_utf8_lossy(&bytes),
            );
            return resumed(key, dir, &next);
        }
        "folder" => {
            narrow(job, &path, |since| {
                stopped(key, broker, rx, since)?;
                let exists = publication.try_exists()?;
                check("folder-retained", exists, true, exists);
                Ok(())
            })?;
        }
        "record" => {
            let since = Instant::now();
            replace_record(job, &path, *broker.lock.run())?;
            stopped(key, broker, rx, since)?;
            let exists = publication.try_exists()?;
            check("record-withdrawn", !exists, false, exists);
        }
        "publication" => {
            let held = File::options()
                .read(true)
                .share_mode(0)
                .open(&publication)?;
            blocked(
                "publication-busy",
                File::open(&publication).map(drop),
                false,
            );
            pending("publication-pending", rx, Duration::from_secs(3))?;
            drop(held);
            let since = Instant::now();
            fs::remove_file(publication)?;
            stopped(key, broker, rx, since)?;
        }
        _ => return Err("unknown loss row".into()),
    }
    let (next, _) = restart(key, dir)?;
    resumed(key, dir, &next)
}

pub fn loss(job: &Job) -> Result {
    for key in ["kept", "record", "free", "lock", "folder", "publication"] {
        let path = job.leaf().with_extension(key);
        let broker = Broker::new(&path)?;
        thread::scope(|scope| -> Result {
            let (started, ready) = mpsc::channel();
            let (tx, rx) = mpsc::channel();
            let listener = &broker.listener;
            scope.spawn(move || {
                let _ = started.send(());
                let _ = tx.send((listener.accept(), Instant::now()));
            });
            let result = ready
                .recv_timeout(TWO)
                .map_err(Into::into)
                .and_then(|()| exercise(job, key, &broker, &rx));
            listener.close()?;
            result
        })?;
        drop(broker);
        if key == "kept" {
            success("kept-moved", rename(&path, &path.with_extension("moved")))?;
        }
    }
    Ok(())
}

fn missing(key: &str, name: &str) {
    use scp_pipe::fixtures::open_client;
    use windows_sys::Win32::Foundation::GENERIC_READ;

    let result = open_client(name, GENERIC_READ);
    let absent = result.as_ref().is_err_and(|e| e.raw_os_error() == Some(2));
    check(key, absent, "code 2", outcome(&result));
}
