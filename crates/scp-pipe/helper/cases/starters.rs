use super::{LINE, acquire, deadline, echo, exchange, existing, start};
use crate::child::{self, Child, Group};
use crate::common::{Result, outcome};
use crate::frame::{Job, check, success};
use scp_pipe::fixtures::{self, Step};
use scp_pipe::{
    Acquired, Error, Holder, Listener, RunId, RunLock, dial, encode_publication, state_dir,
};
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::Path;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};

fn contender(job: &Job) -> Result {
    let dir = existing(job)?;
    for round in 0..20 {
        job.send(&format!("waiting-{round}-{}", job.role))?;
        job.wait(&format!("go-{round}"))?;
        let key = format!("round{round}");
        let result = RunLock::acquire(&dir, deadline());
        let (record, listener) = match result {
            Ok(Acquired::Ours(lock)) => {
                let listener = Listener::bind(&lock)?;
                listener.publish()?;
                let record = Holder {
                    pid: std::process::id(),
                    created: job.me.created,
                    run: *lock.run(),
                };
                (format!("ours={}", record.encode()), Some(listener))
            }
            Ok(Acquired::Held(holder)) => (format!("held={}", holder.encode()), None),
            Err(error) => {
                check(&key, false, "Ours or Held", format!("{error:?} ({error})"));
                return Err(error.into());
            }
        };
        check(&key, true, "Ours or Held", &record);
        job.put(&key, record)?;
        job.send(&format!("reported-{round}-{}", job.role))?;
        job.wait(&format!("release-{round}"))?;
        if let Some(listener) = listener {
            listener.close()?;
        }
        job.send(&format!("closed-{round}-{}", job.role))?;
    }
    if matches!(job.role.as_str(), "w0" | "w1") {
        let path = job.leaf().with_extension(&job.role);
        let dir = state_dir(Some(path.as_os_str()))?;
        let _lock = success("separate", acquire(&dir))?;
        job.send(&format!("separate-{}", job.role))?;
        job.wait("both")?;
    }
    Ok(())
}

fn barrier(job: &Job, children: &[Child], point: &str, round: usize) -> Result {
    for child in children {
        child.wait(job, &format!("{point}-{round}-{}", child.role))?;
    }
    Ok(())
}

pub fn race(job: &Job) -> Result {
    if job.role != "s" {
        return contender(job);
    }
    let dir = state_dir(Some(job.leaf().as_os_str()))?;
    let group = Group::new()?;
    let children = (0..8)
        .map(|n| group.spawn(job, &format!("w{n}"), 0))
        .collect::<Result<Vec<_>>>()?;
    for child in &children {
        child.ready(job)?;
    }
    for round in 0..20 {
        barrier(job, &children, "waiting", round)?;
        job.send(&format!("go-{round}"))?;
        barrier(job, &children, "reported", round)?;
        let key = format!("round{round}");
        let mut winners = Vec::new();
        let mut held = Vec::new();
        for child in &children {
            let text = job.get(&child.role, &key)?;
            let (kind, record) = text.split_once('=').ok_or("missing outcome")?;
            let holder = Holder::parse(record.as_bytes())?;
            match kind {
                "ours" if holder.pid == child.pid => winners.push(holder),
                "held" => held.push(holder),
                _ => return Err(format!("invalid winner: {text}").into()),
            }
        }
        let pass = matches!(winners.as_slice(), [winner] if held == [*winner; 7]);
        check(
            &key,
            pass,
            "one winner, seven matching holders",
            format!("ours={winners:?} held={held:?}"),
        );
        job.send(&format!("release-{round}"))?;
        barrier(job, &children, "closed", round)?;
        drop(success(&format!("next{round}"), acquire(&dir))?);
    }
    for child in &children[..2] {
        child.wait(job, &format!("separate-{}", child.role))?;
    }
    job.send("both")?;
    for child in children {
        child.join(0)?;
    }
    Ok(())
}

const STEPS: [Step; 8] = [
    Step::Locked,
    Step::StaleRemoved,
    Step::HalfRecord,
    Step::RecordWritten,
    Step::TempCreated,
    Step::TempWritten,
    Step::Renamed,
    Step::Withdrawn,
];
static TARGET: OnceLock<usize> = OnceLock::new();
static PUBLISHED: AtomicBool = AtomicBool::new(false);

fn at_step(step: Step) {
    let index = *TARGET.get().unwrap();
    if step == Step::Withdrawn && !PUBLISHED.load(Ordering::Acquire) {
        return;
    }
    if step == STEPS[index] {
        check("step", true, format!("{step:?}"), format!("{step:?}"));
        child::crash(90 + index as u32);
    }
}

fn record_bytes(path: &Path) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    File::open(path.join("broker.lock"))?
        .take(66)
        .read_to_end(&mut bytes)?;
    Ok(bytes)
}

fn contents(path: &Path) -> Result<Option<Vec<u8>>> {
    match fs::read(path) {
        Ok(data) => Ok(Some(data)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

fn verify(job: &Job, index: usize, step: Step, path: &Path, old: Holder, run: RunId) -> Result {
    let role = format!("crash{index}");
    let identity = job.get(&role, "identity")?;
    let created = identity
        .lines()
        .find_map(|s| s.strip_prefix("created="))
        .ok_or("no time")?;
    let new = Holder {
        pid: job.pid(&role)?,
        created: created.parse()?,
        run,
    };
    let old_record = old.encode().into_bytes();
    let new_record = new.encode().into_bytes();
    let stale = encode_publication(&old.run).into_bytes();
    let fresh = encode_publication(&new.run).into_bytes();
    let expected = match step {
        Step::Locked => (old_record, Some(stale.clone()), Some(stale)),
        Step::StaleRemoved => (old_record, None, None),
        Step::HalfRecord => {
            let mut half = old_record;
            let n = new_record.len() / 2;
            half[..n].copy_from_slice(&new_record[..n]);
            (half, None, None)
        }
        Step::RecordWritten | Step::Withdrawn => (new_record, None, None),
        Step::TempCreated => (new_record, None, Some(Vec::new())),
        Step::TempWritten => (new_record, None, Some(fresh)),
        Step::Renamed => (new_record, Some(fresh), None),
    };
    let got = (
        record_bytes(path)?,
        contents(&path.join("broker.pipe"))?,
        contents(&path.join("broker.pipe.tmp"))?,
    );
    check(
        &format!("files{index}"),
        got == expected,
        format!("{step:?} {expected:?}"),
        format!("{got:?}"),
    );
    Ok(())
}

pub fn crashes(job: &Job) -> Result {
    if let Some(i) = job.role.strip_prefix("crash") {
        let index = i.parse::<usize>()?;
        let path = job.leaf().with_extension(&job.role);
        let dir = state_dir(Some(path.as_os_str()))?;
        TARGET.set(index).unwrap();
        assert!(fixtures::set_step_hook(at_step));
        let run = RunId::parse(&job.get("s", &job.role)?)?;
        let listener = fixtures::bind_fixed(&dir, deadline(), run)?;
        listener.publish()?;
        PUBLISHED.store(true, Ordering::Release);
        listener.withdraw()?;
        return Err("missed crash step".into());
    }
    let group = Group::new()?;
    for (index, step) in STEPS.into_iter().enumerate() {
        let role = format!("crash{index}");
        let path = job.leaf().with_extension(&role);
        let dir = state_dir(Some(path.as_os_str()))?;
        let stale = acquire(&dir)?;
        let old = Holder::parse(&record_bytes(&path)?)?;
        for file in ["broker.pipe", "broker.pipe.tmp"] {
            let data = encode_publication(stale.run());
            File::from(dir.create_file(file)?).write_all(data.as_bytes())?;
        }
        drop(stale);
        let run = RunId::from_bytes([index as u8 + 1; 16]);
        job.put(&role, run)?;
        let child = group.spawn(job, &role, 0)?;
        success(&format!("exit{index}"), child.join(90 + index as u32))?;
        verify(job, index, step, &path, old, run)?;
        let absent = dial(&dir, deadline());
        check(
            &format!("absent{index}"),
            matches!(absent, Err(Error::NotRunning)),
            "NotRunning",
            outcome(&absent),
        );
        let (listener, _) = start(job, &dir)?;
        let fresh = Holder::parse(&record_bytes(&path)?)?;
        check(
            &format!("fresh{index}"),
            fresh.run != run && fresh.run != old.run,
            "Ours with new run",
            fresh.run,
        );
        let conn = dial(&dir, deadline())?;
        let server = listener.accept()?;
        std::thread::scope(|scope| -> Result {
            let answer = scope.spawn(|| echo(&server, LINE.len()).map_err(|e| e.to_string()));
            success(&format!("echo{index}"), exchange(&conn, LINE))?;
            answer.join().unwrap()?;
            Ok(())
        })?;
        listener.close()?;
    }
    Ok(())
}
