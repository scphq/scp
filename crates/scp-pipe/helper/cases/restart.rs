use super::ownership::Pause;
use super::{acquire, deadline, existing};
use crate::child::{Child, Group};
use crate::common::{Result, ok, outcome};
use crate::frame::{Job, check, fact, refusals, success};
use scp_pipe::fixtures::DialStep;
use scp_pipe::{Error, Listener, PrivateDir, dial, state_dir};
use std::fmt::Write;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};
use windows_sys::Win32::System::Performance::QueryPerformanceCounter;

fn tick() -> i64 {
    let mut time = 0;
    // SAFETY: The output is a writable LARGE_INTEGER.
    unsafe { ok(QueryPerformanceCounter(&mut time)).unwrap() };
    time
}

fn broker(job: &Job) -> Result {
    let role = &job.role;
    let dir = state_dir(Some(job.leaf().as_os_str()))?;
    let lock = acquire(&dir);
    let ours = tick();
    let lock = success("ours", lock)?;
    let listener = Listener::bind(&lock)?;
    if role == "f9" {
        job.send("delayed")?;
        job.wait("publish")?;
    }
    let publishing = tick();
    let result = listener.publish();
    let published = tick();
    success("published", result)?;
    job.send(&format!("live-{role}"))?;
    thread::scope(|scope| -> Result {
        let accepting = scope.spawn(|| {
            let mut peers = Vec::new();
            loop {
                match listener.accept() {
                    Ok(conn) => peers.push(conn),
                    Err(error) => break error,
                }
            }
        });
        let stop = job.wait(&format!("stop-{role}"));
        let early = accepting.is_finished();
        let stopping = tick();
        let close = listener.close();
        let closed = tick();
        let error = accepting.join().unwrap();
        stop?;
        close?;
        check(
            "close",
            !early && listener.closed_reason().as_deref() == Some("listener closed"),
            "orderly shutdown",
            format!(
                "early={early} accept={error} reason={:?}",
                listener.closed_reason()
            ),
        );
        let times = format!("{ours} {publishing} {published} {stopping} {closed}");
        fact(format!(
            "QPC ours publishing published stopping closed {times}"
        ));
        job.put("ticks", times)?;
        job.send(&format!("closed-{role}"))?;
        if matches!(role.as_str(), "f4" | "f6") {
            job.wait(&format!("return-{role}"))?;
        }
        Ok(())
    })
}

fn launch(group: &Group, job: &Job, role: &str) -> Result<Child> {
    let child = group.spawn(job, role, 0)?;
    child.wait(job, &format!("live-{role}"))?;
    Ok(child)
}

fn close(job: &Job, child: &Child) -> Result {
    job.send(&format!("stop-{}", child.role))?;
    child.wait(job, &format!("closed-{}", child.role))
}

fn parent(job: &Job) -> Result {
    let group = Group::new()?;
    for n in [0, 2, 4, 6, 8] {
        let role = format!("f{n}");
        let old = launch(&group, job, &role)?;
        old.wait(job, &format!("at-{role}"))?;
        close(job, &old)?;
        let alive = if matches!(n, 4 | 6) {
            Some(old)
        } else {
            old.join(0)?;
            None
        };
        let next = if n == 8 {
            None
        } else {
            Some(launch(&group, job, &format!("f{}", n + 1))?)
        };
        job.send(&format!("resume-{role}"))?;
        job.wait(&format!("return-{role}"))?;
        if let Some(child) = alive {
            child.join(0)?;
        }
        if let Some(child) = next {
            close(job, &child)?;
            child.join(0)?;
        }
    }
    let delayed = launch(&group, job, "f9")?;
    delayed.wait(job, "return-f9")?;
    close(job, &delayed)?;
    delayed.join(0)?;
    job.wait("dialing")?;
    for n in 0..=100 {
        let child = launch(&group, job, &format!("r{n}"))?;
        thread::sleep(Duration::from_millis(40));
        close(job, &child)?;
        child.join(0)?;
    }
    job.send("finished")?;
    Ok(())
}

fn fixed(job: &Job) -> Result {
    Pause::install();
    for n in [0, 2, 4, 6, 8] {
        let role = format!("f{n}");
        job.wait(&format!("live-{role}"))?;
        let dir = existing(job)?;
        let step = if matches!(n, 2 | 6) {
            DialStep::BeforeRecheck
        } else {
            DialStep::BeforeOpen
        };
        Pause::arm(job, step, &role)?;
        let begin = Instant::now();
        let result = dial(&dir, deadline());
        let elapsed = begin.elapsed();
        let got = result.as_ref().ok().map(|conn| conn.peer_pid());
        let (valid, expected) = if n == 8 {
            (
                matches!(result, Err(Error::NotRunning)) && elapsed < Duration::from_secs(2),
                "NotRunning within 2s".to_owned(),
            )
        } else {
            let pid = job.pid(&format!("f{}", n + 1))?;
            (got == Some(pid), format!("Ok pid={pid}"))
        };
        check(
            &role,
            valid && Pause::complete(),
            expected,
            format!("{} pid={got:?} elapsed={elapsed:?}", outcome(&result)),
        );
        drop(result);
        job.send(&format!("return-{role}"))?;
    }
    job.wait("delayed")?;
    let dir = existing(job)?;
    let expected = job.pid("f9")?;
    thread::scope(|scope| -> Result {
        let (send, receive) = std::sync::mpsc::sync_channel(0);
        let publish = scope.spawn(move || {
            receive.recv().unwrap();
            thread::sleep(Duration::from_secs(1));
            job.send("publish").map_err(|e| e.to_string())
        });
        let begin = Instant::now();
        send.send(())?;
        let result = dial(&dir, deadline());
        let elapsed = begin.elapsed();
        publish.join().unwrap()?;
        let got = result.as_ref().ok().map(|conn| conn.peer_pid());
        check(
            "delayed",
            got == Some(expected) && elapsed >= Duration::from_secs(1),
            format!("Ok pid={expected} after 1s"),
            format!("{} pid={got:?} elapsed={elapsed:?}", outcome(&result)),
        );
        job.send("return-f9")
    })
}

struct Attempt {
    begin: i64,
    end: i64,
    outcome: &'static str,
}

fn sample(dir: &PrivateDir, finished: &AtomicBool) -> Vec<Attempt> {
    let mut samples = Vec::new();
    while !finished.load(Ordering::Acquire) {
        let begin = tick();
        let limit = Duration::from_secs(2);
        let start = Instant::now();
        let result = dial(dir, start + limit);
        let end = tick();
        let elapsed = start.elapsed();
        let outcome = match result {
            Ok(_) => "Ok",
            Err(Error::NotRunning) => "NotRunning",
            Err(Error::Busy) if elapsed >= limit && elapsed <= limit * 2 => "Busy",
            Err(error) => {
                fact(format!(
                    "QPC {begin} {end} {error:?} ({error}) elapsed={elapsed:?} hook={:?}",
                    refusals()
                ));
                "bad"
            }
        };
        samples.push(Attempt {
            begin,
            end,
            outcome,
        });
    }
    samples
}

fn stress(job: &Job) -> Result {
    let dir = existing(job)?;
    let done = AtomicBool::new(false);
    let samples = thread::scope(|scope| -> Result<Vec<Vec<Attempt>>> {
        let clients: Vec<_> = (0..4)
            .map(|_| scope.spawn(|| sample(&dir, &done)))
            .collect();
        let result = job.send("dialing").and_then(|_| job.wait("finished"));
        done.store(true, Ordering::Release);
        result?;
        Ok(clients
            .into_iter()
            .map(|thread| thread.join().unwrap())
            .collect())
    })?;
    let mut windows = Vec::new();
    for n in 0..=100 {
        let text = job.get(&format!("r{n}"), "ticks")?;
        let ticks = text
            .split_whitespace()
            .map(str::parse::<i64>)
            .collect::<std::result::Result<Vec<_>, _>>()?;
        if ticks.len() != 5 || !ticks.is_sorted() {
            return Err(format!("invalid broker ticks: {text}").into());
        }
        windows.push(ticks);
    }
    let mut crossings = 0;
    let mut retries = 0;
    let mut failures = 0;
    for (index, attempts) in samples.iter().enumerate() {
        let mut lines = String::new();
        for a in attempts {
            writeln!(lines, "{} {} {}", a.begin, a.end, a.outcome)?;
            let missed = a.outcome == "NotRunning"
                && windows.iter().any(|t| t[0] <= a.begin && a.end <= t[3]);
            if missed {
                fact(format!(
                    "QPC {} {} NotRunning during service",
                    a.begin, a.end
                ));
            }
            if a.outcome == "bad" || missed {
                failures += 1;
            }
            if windows[..100]
                .iter()
                .any(|t| a.begin < t[3] && t[3] < a.end)
            {
                crossings += 1;
            }
            if a.outcome == "Ok" && windows.iter().any(|t| a.begin < t[1] && t[2] <= a.end) {
                retries += 1;
            }
        }
        job.put(&format!("qpc-{index}"), lines)?;
        check(
            &format!("thread{index}"),
            !attempts.is_empty(),
            "at least one dial",
            attempts.len(),
        );
    }
    check("outcomes", failures == 0, "0 invalid dials", failures);
    check("crossings", crossings >= 50, "at least 50", crossings);
    check("retries", retries > 0, "at least one", retries);
    Ok(())
}

pub fn run(job: &Job) -> Result {
    match job.role.as_str() {
        "s" => success("restarts", parent(job)),
        "c" => {
            fixed(job)?;
            stress(job)
        }
        _ => broker(job),
    }
}
