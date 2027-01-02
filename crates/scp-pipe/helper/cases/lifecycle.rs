use super::{LINE, deadline, echo, exchange, existing, start};
use crate::common::{Result, outcome};
use crate::frame::{Job, check, success};
use crate::raw;
use scp_pipe::fixtures::{open_client, zero_instances};
use scp_pipe::{
    Acquired, Error, Listener, PrivateDir, RunLock, dial, existing_state_dir, state_dir,
};
use std::thread;
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::GENERIC_READ;

pub fn closed(job: &Job, listener: &Listener) -> Result {
    let reason = listener.closed_reason();
    check(
        "reason",
        reason.as_deref() == Some("broker identity check failed"),
        "broker identity check failed",
        format!("{reason:?}"),
    );
    let exists = job.leaf().join("broker.pipe").try_exists()?;
    check("withdrawn", !exists, false, exists);
    let accept = listener.accept();
    check("later-accept", accept.is_err(), "error", outcome(&accept));
    let publish = listener.publish();
    check(
        "later-publish",
        publish.is_err(),
        "error",
        outcome(&publish),
    );
    Ok(())
}

pub fn free(dir: &PrivateDir) {
    let lock = RunLock::acquire(dir, Instant::now());
    check(
        "free",
        matches!(lock, Ok(Acquired::Ours(_))),
        "Ours",
        outcome(&lock),
    );
}

pub fn loss(job: &Job) -> Result {
    match job.role.as_str() {
        "s" => {
            let dir = state_dir(Some(job.leaf().as_os_str()))?;
            let (listener, name) = start(job, &dir)?;
            job.put("name", &name)?;
            job.send("serving")?;
            success("first", echo(&listener.accept()?, LINE.len()))?;
            job.wait("closed")?;
            thread::scope(|scope| -> Result {
                let (tx, rx) = std::sync::mpsc::channel();
                let server = &listener;
                let pending = scope.spawn(move || {
                    tx.send(()).unwrap();
                    let start = Instant::now();
                    let result = server.accept();
                    let elapsed = start.elapsed();
                    tx.send(()).unwrap();
                    (result, elapsed)
                });
                rx.recv()?;
                let waiting = matches!(
                    rx.recv_timeout(Duration::from_millis(50)),
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout)
                );
                zero_instances(&listener)?;
                let (result, elapsed) = pending.join().unwrap();
                let broken = matches!(&result, Err(Error::Io(e))
                    if e.kind() == std::io::ErrorKind::BrokenPipe);
                check(
                    "waiting",
                    waiting && broken && elapsed >= Duration::from_millis(40),
                    "pending for at least 40ms then Io(BrokenPipe)",
                    format!("{} elapsed={elapsed:?}", outcome(&result)),
                );
                Ok(())
            })?;
            closed(job, &listener)?;
            job.send("released")?;
            job.wait("restart")?;
            free(&dir);
            let (second, fresh) = start(job, &dir)?;
            check(
                "fresh",
                name != fresh,
                format!("different from {name}"),
                fresh,
            );
            job.send("again")?;
            success("second", echo(&second.accept()?, LINE.len()))?;
        }
        "b" => {
            job.wait("released")?;
            let name = job.get("s", "name")?;
            let pipe = raw::server(&name, raw::PUBLIC)?;
            let empty = raw::count(job, &pipe, "substitute", "tried")?;
            check(
                "empty",
                empty == (0, 0),
                "0 clients, 0 bytes",
                format!("{empty:?}"),
            );
            let control = raw::server(&format!("{name}-control"), raw::PUBLIC)?;
            let got = raw::count(job, &control, "raw-open", "raw-done")?;
            check("raw", got == (1, 1), "1 client, 1 byte", format!("{got:?}"));
            job.send("restart")?;
            job.wait("again")?;
        }
        _ => {
            job.wait("serving")?;
            let dir = existing(job)?;
            success("first", exchange(&dial(&dir, deadline())?, LINE))?;
            job.send("closed")?;
            job.wait("substitute")?;
            let result = dial(&dir, deadline());
            check(
                "absent",
                matches!(result, Err(Error::NotRunning)),
                "NotRunning",
                outcome(&result),
            );
            drop(result);
            job.send("tried")?;
            job.wait("raw-open")?;
            success(
                "raw",
                raw::byte(&format!("{}-control", job.get("s", "name")?)),
            )?;
            job.send("raw-done")?;
            job.wait("again")?;
            success("second", exchange(&dial(&dir, deadline())?, LINE))?;
        }
    }
    Ok(())
}

fn aliases(job: &Job, dir: &PrivateDir) -> Result {
    let path = job.leaf().display().to_string();
    for (name, alias) in [
        ("case", path.to_ascii_uppercase()),
        ("slash", path.replace('\\', "/")),
        ("trailing", format!("{path}\\")),
    ] {
        let other = existing_state_dir(Some(alias.as_ref()))?;
        check(
            name,
            other.bytes() == dir.bytes(),
            String::from_utf8_lossy(dir.bytes()),
            String::from_utf8_lossy(other.bytes()),
        );
    }
    let other = state_dir(Some(job.leaf().with_extension("other").as_os_str()))?;
    check(
        "other",
        other.bytes() != dir.bytes(),
        "different path",
        String::from_utf8_lossy(other.bytes()),
    );
    Ok(())
}

pub fn starts(job: &Job) -> Result {
    if job.role == "s" {
        let dir = state_dir(Some(job.leaf().as_os_str()))?;
        aliases(job, &dir)?;
        let mut runs = Vec::new();
        let mut names = Vec::new();
        for index in 0..3 {
            let lock = super::acquire(&dir)?;
            let name = scp_pipe::pipe_name(&job.me.id.sid, dir.bytes(), lock.run());
            let listener = Listener::bind(&lock)?;
            listener.publish()?;
            let key = format!("start{index}");
            job.put(&key, &name)?;
            if !runs.contains(lock.run()) {
                runs.push(*lock.run());
            }
            if !names.contains(&name) {
                names.push(name);
            }
            job.send(&key)?;
            echo(&listener.accept()?, LINE.len())?;
            drop(listener.accept()?);
            job.send(&format!("accepted{index}"))?;
            job.wait(&format!("finish{index}"))?;
            listener.close()?;
        }
        check("runs", runs.len() == 3, "three runs", format!("{runs:?}"));
        check(
            "names",
            names.len() == 3,
            "three names",
            format!("{names:?}"),
        );
    } else {
        for index in 0..3 {
            let key = format!("start{index}");
            job.wait(&key)?;
            if index != 0 {
                let old = job.get("s", &format!("start{}", index - 1))?;
                let result = open_client(&old, GENERIC_READ);
                let missing = result.as_ref().is_err_and(|e| e.raw_os_error() == Some(2));
                check(&format!("old{index}"), missing, "code 2", outcome(&result));
            }
            success(&key, exchange(&dial(&existing(job)?, deadline())?, LINE))?;
            let name = job.get("s", &key)?;
            let client = success(&format!("current{index}"), open_client(&name, GENERIC_READ))?;
            job.wait(&format!("accepted{index}"))?;
            drop(client);
            job.send(&format!("finish{index}"))?;
        }
    }
    Ok(())
}
