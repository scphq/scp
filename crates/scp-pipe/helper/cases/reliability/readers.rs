use super::super::{LINE, acquire, busy, deadline, echo, exchange, peer, start};
use super::{TWO, missing};
use crate::child::{self, Group};
use crate::common::{Result, outcome};
use crate::frame::{Job, check, success};
use scp_pipe::{
    Error, FileOptions, PrivateDir, RunLock, dial, existing_state_dir, parse_publication,
    pipe_name, state_dir,
};
use std::fs::{self, File};
use std::io::{Read, Seek};
use std::os::windows::fs::OpenOptionsExt;
use std::path::Path;
use std::time::{Duration, Instant};
use windows_sys::Win32::Storage::FileSystem::{FILE_SHARE_READ, FILE_SHARE_WRITE};

fn not_running(key: &str, dir: &PrivateDir) {
    let start = Instant::now();
    let result = dial(dir, deadline());
    let elapsed = start.elapsed();
    check(
        key,
        matches!(result, Err(Error::NotRunning)) && elapsed < TWO,
        "NotRunning within 2s",
        format!("{} elapsed={elapsed:?}", outcome(&result)),
    );
}

fn foreign_server(job: &Job, dir: &PrivateDir) -> Result {
    let (listener, _) = start(job, dir)?;
    job.send("foreign")?;
    job.wait("held-foreign")?;
    let began = Instant::now();
    let result = listener.close();
    let elapsed = began.elapsed();
    let expected = "broker.pipe: timed out waiting for file access";
    check(
        "foreign-close",
        matches!(&result, Err(Error::State(reason)) if reason == expected)
            && (TWO..=Duration::from_secs(4)).contains(&elapsed),
        format!("State({expected}) in 2..4s"),
        format!("{} elapsed={elapsed:?}", outcome(&result)),
    );
    busy("foreign-busy", TWO, |end| RunLock::acquire(dir, end));
    job.send("closed-foreign")?;
    job.wait("released-foreign")?;
    drop(success("foreign-free", acquire(dir))?);
    Ok(())
}

fn server(job: &Job, key: &str, path: &Path) -> Result {
    let dir = state_dir(Some(path.as_os_str()))?;
    match key {
        "foreign" => return foreign_server(job, &dir),
        "crash" => {
            let group = Group::new()?;
            success("crash-exit", group.spawn(job, "seed", 0)?.join(82))?;
            job.send("crash")?;
            job.wait("held-crash")?;
        }
        _ => {
            let (listener, _) = start(job, &dir)?;
            job.send("close")?;
            job.wait("held-close")?;
            success("close-ok", listener.close())?;
            let exists = path.join("broker.pipe").try_exists()?;
            check("close-gone", !exists, false, exists);
            job.send("closed-close")?;
            job.wait("absent-close")?;
        }
    }

    let began = Instant::now();
    let result = start(job, &dir);
    let elapsed = began.elapsed();
    check(
        &format!("{key}-start"),
        result.is_ok() && elapsed < TWO,
        "Ok within 2s",
        format!("{} elapsed={elapsed:?}", outcome(&result)),
    );
    let (listener, _) = result?;
    job.send(&format!("serving-{key}"))?;
    let conn = listener.accept()?;
    success(&format!("{key}-echo"), echo(&conn, LINE.len()))?;
    job.wait(&format!("answered-{key}"))?;
    listener.close()?;
    Ok(())
}

fn reader(job: &Job, key: &str, path: &Path) -> Result {
    job.wait(key)?;
    let dir = existing_state_dir(Some(path.as_os_str()))?;
    let publication = path.join("broker.pipe");
    if key == "foreign" {
        let file = File::options()
            .read(true)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
            .open(publication);
        let held = success("foreign-held", file)?;
        job.send("held-foreign")?;
        job.wait("closed-foreign")?;
        not_running("foreign-absent", &dir);
        drop(held);
        return job.send("released-foreign");
    }

    let held = dir.open_file("broker.pipe", FileOptions::Read)?;
    let mut file = File::from(dir.open_file("broker.pipe", FileOptions::Read)?);
    success(&format!("{key}-held"), held.check())?;
    let mut old = Vec::new();
    file.read_to_end(&mut old)?;
    check(&format!("{key}-size"), old.len() == 33, 33, old.len());
    let run = parse_publication(&old)?;
    job.send(&format!("held-{key}"))?;
    if key == "close" {
        job.wait("closed-close")?;
        not_running("close-absent", &dir);
        job.send("absent-close")?;
    }
    job.wait(&format!("serving-{key}"))?;
    let result = held.check();
    check(
        &format!("{key}-unlinked"),
        matches!(result, Err(Error::NotRunning)),
        "NotRunning",
        outcome(&result),
    );
    let mut again = Vec::new();
    file.rewind()?;
    file.read_to_end(&mut again)?;
    check(
        &format!("{key}-old"),
        again == old,
        run,
        String::from_utf8_lossy(&again),
    );
    let fresh = parse_publication(&fs::read(publication)?)?;
    check(
        &format!("{key}-new"),
        fresh != run,
        format!("different from {run}"),
        fresh,
    );
    let name = pipe_name(&job.me.id.sid, dir.bytes(), &run);
    missing(&format!("{key}-gone"), &name);
    let conn = success(&format!("{key}-dial"), dial(&dir, deadline()))?;
    peer(&format!("{key}-peer"), &conn, job.pid("s")?);
    success(&format!("{key}-line"), exchange(&conn, LINE))?;
    job.send(&format!("answered-{key}"))
}

pub fn run(job: &Job) -> Result {
    if job.role == "seed" {
        let path = job.leaf().with_extension("crash");
        let dir = state_dir(Some(path.as_os_str()))?;
        let (_listener, _) = success("stale", start(job, &dir))?;
        child::crash(82);
    }
    for key in ["crash", "close", "foreign"] {
        let path = job.leaf().with_extension(key);
        if job.role == "s" {
            server(job, key, &path)?;
        } else {
            reader(job, key, &path)?;
        }
    }
    Ok(())
}
