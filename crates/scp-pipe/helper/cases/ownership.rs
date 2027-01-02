use super::{acquire, deadline, existing, private, records, serve};
use crate::child::{self, Group};
use crate::common::{Result, ok, outcome, signal, wait};
use crate::frame::{Job, check, fact, refusals, success};
use crate::raw;
use scp_pipe::fixtures::{self, DialStep, bind_fixed, check_server, open_client, raw_server};
use scp_pipe::{Error, RunId, dial, encode_publication, pipe_name, state_dir};
use std::cell::RefCell;
use std::collections::VecDeque;
use std::fs::{self, File};
use std::io::{self, Write};
use std::os::windows::io::{AsRawHandle, OwnedHandle};
use std::time::Instant;
use windows_sys::Win32::Foundation::{GENERIC_READ, GENERIC_WRITE};
use windows_sys::Win32::System::Pipes::{GetNamedPipeServerProcessId, PIPE_REJECT_REMOTE_CLIENTS};

pub fn preclaim(job: &Job) -> Result {
    let run = RunId::parse(&job.args["run"])?;
    if job.role == "s" {
        let dir = state_dir(Some(job.leaf().as_os_str()))?;
        fs::write(job.root.join("s/sid"), &job.me.id.sid)?;
        fs::write(job.root.join("s/dir"), dir.bytes())?;
        job.send("name")?;
        for key in ["public", "private"] {
            job.wait(key)?;
            let result = bind_fixed(&dir, deadline(), run);
            let published = job.leaf().join("broker.pipe").try_exists()?;
            check(
                key,
                matches!(result, Err(Error::InUse)) && !published,
                "InUse, unpublished",
                format!("{} published={published}", outcome(&result)),
            );
            drop(result);
            drop(success(&format!("free-{key}"), acquire(&dir))?);
            job.send(&format!("release-{key}"))?;
            job.wait(&format!("closed-{key}"))?;
            drop(success(
                &format!("bind-{key}"),
                bind_fixed(&dir, deadline(), run),
            )?);
            job.send(&format!("finished-{key}"))?;
        }
    } else {
        job.wait("name")?;
        let sid = fs::read(job.root.join("s/sid"))?;
        let dir = fs::read(job.root.join("s/dir"))?;
        let name = pipe_name(&sid, &dir, &run);
        let restricted = format!("D:P(A;;FA;;;{})", job.me.sid);
        for (key, sddl) in [("public", raw::PUBLIC), ("private", restricted.as_str())] {
            let pipe = success(key, raw::server(&name, sddl))?;
            job.send(key)?;
            job.wait(&format!("release-{key}"))?;
            drop(pipe);
            job.send(&format!("closed-{key}"))?;
            job.wait(&format!("finished-{key}"))?;
        }
    }
    Ok(())
}

fn count(job: &Job, pipe: &OwnedHandle, key: &str, expected: (usize, usize)) -> Result {
    let done = format!("tried-{key}");
    let got = raw::count(job, pipe, key, &done)?;
    check(
        key,
        got == expected,
        format!("{expected:?}"),
        format!("{got:?}"),
    );
    job.wait(&done)
}

pub(super) fn control(job: &Job, name: &str) -> Result {
    let name = format!("{name}-control");
    if job.role == "c" {
        job.wait("raw")?;
        success("raw", raw::byte(&name))?;
        job.send("tried-raw")
    } else {
        let pipe = raw::server(&name, raw::PUBLIC)?;
        count(job, &pipe, "raw", (1, 1))
    }
}

fn wrong_owner(seen: &[(String, String, String)]) -> bool {
    matches!(seen, [(object, reason, sddl)]
        if object == "pipe" && reason == "wrong owner" && !sddl.is_empty())
}

pub fn owner(job: &Job) -> Result {
    match job.role.as_str() {
        "s" => {
            let dir = state_dir(Some(job.leaf().as_os_str()))?;
            let lock = acquire(&dir)?;
            let name = pipe_name(&job.me.id.sid, dir.bytes(), lock.run());
            let mut file = File::from(dir.create_file("broker.pipe")?);
            success(
                "published",
                file.write_all(encode_publication(lock.run()).as_bytes()),
            )?;
            drop(file);
            fs::write(job.root.join("s/sid"), &job.me.id.sid)?;
            job.put("name", name)?;
            job.send("serving")?;
            job.wait("tried-raw")
        }
        "b" => {
            job.wait("serving")?;
            let name = job.get("s", "name")?;
            let pipe = raw::server(&name, raw::PUBLIC)?;
            let sid = fs::read(job.root.join("s/sid"))?;
            let pid = std::process::id();
            let result = check_server(&pipe, &sid, pid, pid);
            let seen = refusals();
            check(
                "matching",
                matches!(result, Err(Error::Identity)) && wrong_owner(&seen),
                "Identity, wrong owner",
                format!("{} {seen:?}", outcome(&result)),
            );
            count(job, &pipe, "other", (1, 0))?;
            control(job, &name)
        }
        _ => {
            job.wait("other")?;
            let result = dial(&existing(job)?, deadline());
            let seen = refusals();
            check(
                "owner",
                matches!(result, Err(Error::Identity)) && wrong_owner(&seen),
                "Identity, wrong owner",
                format!("{} {seen:?}", outcome(&result)),
            );
            drop(result);
            job.send("tried-other")?;
            control(job, &job.get("s", "name")?)
        }
    }
}

fn server_pid(pipe: &OwnedHandle) -> io::Result<u32> {
    let mut pid = 0;
    // SAFETY: The server handle is borrowed and pid is a writable DWORD.
    unsafe { ok(GetNamedPipeServerProcessId(pipe.as_raw_handle(), &mut pid))? };
    Ok(pid)
}

fn second_instance(job: &Job, name: &str) -> Result<u32> {
    let first = job.get("s", "first")?;
    if first != "Ok" {
        return Err(format!("first instance: {first}").into());
    }
    let pipe = raw_server(
        &format!("{name}-fact"),
        raw::FLAGS,
        PIPE_REJECT_REMOTE_CLIENTS,
        raw::PUBLIC,
    )?;
    Ok(server_pid(&pipe)?)
}

pub fn pid(job: &Job) -> Result {
    match job.role.as_str() {
        "s" => {
            let (held, name) = records::publish(job)?;
            job.put("published", &name)?;
            let first = raw::server(&format!("{name}-fact"), raw::PUBLIC);
            let _ = job.put("first", outcome(&first));
            job.send("published")?;
            job.wait("gone")?;
            drop(first);
            held.release()?;
            let (listener, name) = serve(job)?;
            let good = open_client(&name, GENERIC_READ | GENERIC_WRITE)?;
            let sid = &job.me.id.sid;
            let pid = std::process::id();
            success("equal", check_server(&good, sid, pid, pid))?;
            let result = check_server(&good, sid, job.pid("c")?, pid);
            check(
                "unequal",
                matches!(result, Err(Error::Identity)),
                "Identity",
                outcome(&result),
            );
            drop(listener.accept()?);
            drop(good);
            job.send("available")?;
            job.wait("connected")
        }
        "other" => {
            job.wait("published")?;
            let name = job.get("s", "published")?;
            let recorded = job.pid("s")?;
            let own = std::process::id();
            let observed = match second_instance(job, &name) {
                Ok(pid) => pid.to_string(),
                Err(e) => format!("error: {e}"),
            };
            fact(format!(
                "server-pid second-instance reported={observed} own={own} first={recorded}"
            ));
            let pipe = raw::server(&name, &private(job))?;
            let reported = server_pid(&pipe);
            let got = raw::count(job, &pipe, "second", "tried-second")?;
            check(
                "second",
                got == (1, 0) && matches!(reported, Ok(pid) if pid == own && pid != recorded),
                "(1, 0), reported == own != recorded",
                format!("{got:?} reported={reported:?} own={own} recorded={recorded}"),
            );
            job.wait("tried-second")?;
            drop(pipe);
            control(job, &name)?;
            job.send("gone")
        }
        _ => {
            job.wait("second")?;
            let dir = existing(job)?;
            let other = job.pid("other")?;
            let recorded = job.pid("s")?;
            let report = |key: &str| {
                let ids = crate::frame::server_pids();
                fact(format!(
                    "server-pid client dial={key} queried={ids:?} recorded={recorded} other={other}"
                ));
                ids
            };
            crate::frame::server_pids();
            let result = dial(&dir, deadline());
            let queried = report("pid");
            let seen = refusals();
            check(
                "pid",
                matches!(result, Err(Error::Identity))
                    && seen.is_empty()
                    && queried == [Ok(other)]
                    && other != recorded,
                "Identity, no refusal, one server id read: other's, not the recorded one",
                format!(
                    "{} refusals={seen:?} queried={queried:?} other={other} recorded={recorded}",
                    outcome(&result),
                ),
            );
            drop(result);
            job.send("tried-second")?;
            control(job, &job.get("s", "published")?)?;
            job.wait("available")?;
            let good = dial(&dir, deadline());
            report("good");
            let _conn = success("good", good)?;
            job.send("connected")
        }
    }
}

pub struct Pause {
    step: DialStep,
    at: OwnedHandle,
    resume: OwnedHandle,
    stop: OwnedHandle,
    until: Instant,
}

thread_local! {
    static PAUSES: RefCell<VecDeque<Pause>> = const { RefCell::new(VecDeque::new()) };
}

impl Pause {
    pub fn install() {
        assert!(fixtures::set_dial_hook(|step| {
            PAUSES.with_borrow_mut(|queue| {
                if let Some(pause) = queue.pop_front_if(|p| p.step == step) {
                    signal(&pause.at).unwrap();
                    let handles = [pause.resume.as_raw_handle(), pause.stop.as_raw_handle()];
                    assert_eq!(wait(&handles, pause.until).unwrap(), 0);
                }
            });
        }));
    }

    pub fn arm(job: &Job, step: DialStep, key: &str) -> Result {
        let pause = Self {
            step,
            at: job.event(&format!("at-{key}"))?,
            resume: job.event(&format!("resume-{key}"))?,
            stop: job.event("stop")?,
            until: job.until,
        };
        PAUSES.with_borrow_mut(|queue| queue.push_back(pause));
        Ok(())
    }

    pub fn complete() -> bool {
        PAUSES.with_borrow(|queue| queue.is_empty())
    }
}

fn broker(job: &Job) -> Result {
    let dir = state_dir(Some(job.leaf().as_os_str()))?;
    let (listener, name) = success("published", super::start(job, &dir))?;
    job.put("name", name)?;
    job.send(&format!("live-{}", job.role))?;
    job.wait(&format!("end-{}", job.role))?;
    if job.role != "control" {
        child::crash(83);
    }
    listener.close()?;
    Ok(())
}

fn sequence(job: &Job) -> Result {
    let group = Group::new()?;
    for key in ["after", "open", "recheck", "control"] {
        let child = group.spawn(job, key, 0)?;
        child.wait(job, &format!("live-{key}"))?;
        if key == "control" {
            for step in ["first", "last"] {
                child.wait(job, &format!("at-{step}"))?;
                job.send(&format!("resume-{step}"))?;
            }
            child.wait(job, "tried-control")?;
        } else if key != "after" {
            child.wait(job, &format!("at-{key}"))?;
        }
        job.send(&format!("end-{key}"))?;
        success(key, child.join(if key == "control" { 0 } else { 83 }))?;
        if matches!(key, "after" | "open") {
            job.send(&format!("dead-{key}"))?;
            job.wait(&format!("counted-{key}"))?;
        } else if key == "recheck" {
            job.send("resume-recheck")?;
            job.wait("tried-recheck")?;
        }
    }
    Ok(())
}

pub fn substitute(job: &Job) -> Result {
    match job.role.as_str() {
        "s" => sequence(job),
        "b" => {
            for key in ["after", "open"] {
                job.wait(&format!("dead-{key}"))?;
                let name = job.get(key, "name")?;
                let pipe = raw::server(&name, raw::PUBLIC)?;
                let clients = usize::from(key == "open");
                count(job, &pipe, &format!("resume-{key}"), (clients, 0))?;
                job.send(&format!("counted-{key}"))?;
            }
            control(job, &job.get("open", "name")?)
        }
        "c" => {
            Pause::install();
            for key in ["after", "open", "recheck", "control"] {
                job.wait(&format!("live-{key}"))?;
                match key {
                    "after" => job.wait("resume-after")?,
                    "open" => Pause::arm(job, DialStep::BeforeOpen, key)?,
                    "recheck" => Pause::arm(job, DialStep::BeforeRecheck, key)?,
                    _ => {
                        Pause::arm(job, DialStep::BeforeOpen, "first")?;
                        Pause::arm(job, DialStep::BeforeRecheck, "last")?;
                    }
                }
                let result = dial(&existing(job)?, deadline());
                let seen = refusals();
                let valid = if key == "control" {
                    let pid = job.pid(key)?;
                    result.as_ref().is_ok_and(|conn| conn.peer_pid() == pid)
                } else {
                    matches!(result, Err(Error::NotRunning))
                };
                let hook = if key == "open" {
                    wrong_owner(&seen)
                } else {
                    seen.is_empty()
                };
                let expected = if key == "control" { "Ok" } else { "NotRunning" };
                check(
                    key,
                    valid && hook && Pause::complete(),
                    expected,
                    format!("{} {seen:?}", outcome(&result)),
                );
                drop(result);
                if matches!(key, "after" | "open") {
                    job.send(&format!("tried-resume-{key}"))?;
                } else {
                    job.send(&format!("tried-{key}"))?;
                }
            }
            control(job, &job.get("open", "name")?)
        }
        _ => broker(job),
    }
}
