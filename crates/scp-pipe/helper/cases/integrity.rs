use super::{LINE, acquire, busy, deadline, echo, exchange, existing, opens, peer, serve, start};
use crate::child::{self, Group};
use crate::common::{Result, outcome, owned};
use crate::frame::{Job, check, success};
use crate::raw;
use scp_pipe::fixtures::{self, DialStep, open_client};
use scp_pipe::{Error, RunLock, dial, state_dir};
use std::io::Write;
use std::os::windows::io::OwnedHandle;
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};
use windows_sys::Wdk::Foundation::OBJECT_ATTRIBUTES;
use windows_sys::Wdk::Storage::FileSystem::{FILE_OPEN, NtCreateFile};
use windows_sys::Win32::Foundation::{
    GENERIC_READ, GENERIC_WRITE, OBJ_CASE_INSENSITIVE, STATUS_ACCESS_DENIED, UNICODE_STRING,
};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_NORMAL, FILE_EXECUTE, FILE_SHARE_READ, FILE_SHARE_WRITE,
};
use windows_sys::Win32::System::IO::IO_STATUS_BLOCK;

pub fn access(job: &Job) -> Result {
    if job.role == "s" {
        let (listener, name) = serve(job)?;
        let sddl = format!("D:P(A;;FA;;;{})S:(ML;;NWNRNX;;;LW)", job.me.sid);
        let _low = raw::server(&format!("{name}-low"), &sddl)?;
        std::thread::scope(|scope| -> Result {
            let pending = scope.spawn(|| listener.accept());
            if let Err(error) = job.send("low-open").and_then(|_| job.wait("denied")) {
                listener.close()?;
                return Err(error);
            }
            let finished = pending.is_finished();
            check(
                "nobody",
                !finished,
                "still waiting",
                format!("finished={finished}"),
            );
            let low = fixtures::peer(job.pid("low")?, &job.me.id);
            check(
                "low-peer",
                matches!(low, Err(Error::MixedElevation)),
                "MixedElevation",
                outcome(&low),
            );
            let medium = fixtures::peer(job.pid("c")?, &job.me.id);
            check(
                "medium-peer",
                matches!(medium, Ok(Some(_))),
                "Ok(Some)",
                outcome(&medium),
            );
            if let Err(error) = job.send("controls") {
                listener.close()?;
                return Err(error);
            }
            let first = pending.join().unwrap()?;
            peer("read-peer", &first, job.pid("c")?);
            job.send("read-open")?;
            let second = listener.accept()?;
            peer("duplex-peer", &second, job.pid("c")?);
            job.send("duplex-open")?;
            job.wait("complete")
        })?;
    } else {
        let low = job.role == "low";
        job.wait(if low { "low-open" } else { "controls" })?;
        let result = existing(job);
        if low {
            check(
                "existing",
                matches!(result, Err(Error::MixedElevation)),
                "MixedElevation",
                outcome(&result),
            );
        } else {
            success("existing", result)?;
        }
        let name = job.get("s", "name")?;
        opens(job, &job.leaf(), &name, low)?;
        if low {
            let control = format!("{name}-low");
            success(
                "low-pipe",
                open_client(&control, GENERIC_READ | GENERIC_WRITE),
            )?;
            job.send("denied")?;
        } else {
            job.send("complete")?;
        }
    }
    Ok(())
}

fn execute(job: &Job, key: &str, path: &str, share: u32) -> Result<Option<OwnedHandle>> {
    let mut wide: Vec<_> = path.encode_utf16().collect();
    let len = u16::try_from(wide.len() * 2)?;
    let name = UNICODE_STRING {
        Length: len,
        MaximumLength: len,
        Buffer: wide.as_mut_ptr(),
    };
    let attributes = OBJECT_ATTRIBUTES {
        Length: size_of::<OBJECT_ATTRIBUTES>() as u32,
        RootDirectory: null_mut(),
        ObjectName: &name,
        Attributes: OBJ_CASE_INSENSITIVE,
        SecurityDescriptor: null(),
        SecurityQualityOfService: null(),
    };
    let mut handle = null_mut();
    let mut io = IO_STATUS_BLOCK::default();
    // SAFETY: The counted name, attributes and outputs remain live through the open.
    let status = unsafe {
        NtCreateFile(
            &mut handle,
            FILE_EXECUTE,
            &attributes,
            &mut io,
            null(),
            FILE_ATTRIBUTE_NORMAL,
            share,
            FILE_OPEN,
            0,
            null(),
            0,
        )
    };
    let low = job.role == "low";
    let expected = if low { STATUS_ACCESS_DENIED } else { 0 };
    check(
        key,
        status == expected,
        format!("{expected:#x}"),
        format!("{path} status={status:#x}"),
    );
    if status < 0 {
        return Ok(None);
    }
    // SAFETY: A successful open transfers the new non-inheritable handle.
    let handle = unsafe { owned(handle)? };
    if low {
        job.retained.lock().unwrap().push(handle);
        return Ok(None);
    }
    Ok(Some(handle))
}

fn pipe(job: &Job) -> Result {
    let name = job.get("s", "name")?;
    let suffix = name.strip_prefix(r"\\.\pipe\").ok_or("invalid pipe")?;
    drop(execute(job, "pipe", &format!(r"\??\pipe\{suffix}"), 0)?);
    Ok(())
}

pub fn rights(job: &Job) -> Result {
    if job.role == "s" {
        let (_listener, _) = success("serving", serve(job))?;
        return job.wait("complete");
    }
    let low = job.role == "low";
    job.wait(if low { "serving" } else { "done-low" })?;
    let dir = format!(r"\??\{}", job.leaf().display());
    for (key, path) in [
        ("folder", dir.clone()),
        ("lock", format!(r"{dir}\broker.lock")),
        ("publication", format!(r"{dir}\broker.pipe")),
    ] {
        drop(execute(
            job,
            key,
            &path,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
        )?);
    }
    pipe(job)?;
    if !low {
        job.send("complete")?;
    }
    Ok(())
}

static TRIES: AtomicUsize = AtomicUsize::new(0);

pub fn slot(job: &Job) -> Result {
    match job.role.as_str() {
        "s" => {
            let (listener, _) = serve(job)?;
            job.wait("first")?;
            listener.close()?;
            let (_second, name) = start(job, &existing(job)?)?;
            let _taken = success("taken", open_client(&name, GENERIC_READ | GENERIC_WRITE))?;
            job.send("taken")?;
            job.wait("complete")?;
        }
        "low" => {
            job.wait("serving")?;
            pipe(job)?;
        }
        _ => {
            job.wait("done-low")?;
            let dir = existing(job)?;
            assert!(fixtures::set_dial_hook(|step| {
                if step == DialStep::BeforeOpen {
                    TRIES.fetch_add(1, Ordering::Relaxed);
                }
            }));
            let limit = Duration::from_secs(2);
            let result = dial(&dir, Instant::now() + limit);
            let tries = TRIES.load(Ordering::Relaxed);
            check(
                "first",
                result.is_ok() && tries == 1,
                "Ok on first open",
                format!("{} opens={tries}", outcome(&result)),
            );
            drop(result);
            job.send("first")?;
            job.wait("taken")?;
            busy("occupied", limit, |end| dial(&dir, end));
            job.send("complete")?;
        }
    }
    Ok(())
}

pub fn sharing(job: &Job) -> Result {
    if job.role == "seed" {
        let dir = state_dir(Some(job.leaf().as_os_str()))?;
        let (_listener, _) = success("stale", start(job, &dir))?;
        child::crash(82);
    }
    if job.role == "s" {
        let group = Group::new()?;
        success("crash", group.spawn(job, "seed")?.join(82))?;
        let stale = std::fs::read(job.leaf().join("broker.pipe"))?;
        job.send("stale")?;
        job.wait("done-low")?;
        let dir = existing(job)?;
        let (listener, _) = success("start", start(job, &dir))?;
        job.send("serving")?;
        success("echo", echo(&listener.accept()?, LINE.len()))?;
        job.wait("answered")?;
        success("close", listener.close())?;
        let exists = job.leaf().join("broker.pipe").try_exists()?;
        check("withdrawn", !exists, false, exists);
        for key in ["lock", "publication"] {
            if key == "publication" {
                let mut file = std::fs::File::from(dir.create_file("broker.pipe")?);
                file.write_all(&stale)?;
                drop(file);
            }
            job.send(&format!("ready-for-{key}"))?;
            job.wait(&format!("held-{key}"))?;
            busy(key, Duration::from_secs(2), |end| {
                RunLock::acquire(&dir, end)
            });
            job.send(&format!("release-{key}"))?;
            job.wait(&format!("free-{key}"))?;
            drop(success(&format!("ours-{key}"), acquire(&dir))?);
        }
    } else {
        let low = job.role == "low";
        if low {
            job.wait("stale")?;
        } else {
            job.wait("serving")?;
            success(
                "answer",
                exchange(&dial(&existing(job)?, deadline())?, LINE),
            )?;
            job.send("answered")?;
        }
        for (key, file) in [("lock", "broker.lock"), ("publication", "broker.pipe")] {
            if !low {
                job.wait(&format!("ready-for-{key}"))?;
            }
            let path = format!(r"\??\{}\{file}", job.leaf().display());
            let held = execute(job, key, &path, 0)?;
            if !low {
                job.send(&format!("held-{key}"))?;
                job.wait(&format!("release-{key}"))?;
                drop(held);
                job.send(&format!("free-{key}"))?;
            }
        }
    }
    Ok(())
}
