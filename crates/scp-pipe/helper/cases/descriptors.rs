use super::{acquire, deadline, lifecycle, serve, start};
use crate::access;
use crate::common::{Result, outcome};
use crate::frame::{Job, check, fact, refusals, success};
use crate::raw;
use scp_pipe::fixtures::{check_pipe, open_client};
use scp_pipe::{Error, dial, encode_publication, pipe_name, state_dir};
use std::fs::File;
use std::io::Write;
use windows_sys::Win32::Foundation::{GENERIC_READ, GENERIC_WRITE};
use windows_sys::Win32::Storage::FileSystem::WRITE_DAC;

const LABEL: &str = "S:(ML;;NWNRNX;;;ME)";
const DENY: &str = "(D;;FA;;;NU)";
const READ_WRITE: u32 = GENERIC_READ | GENERIC_WRITE;

pub fn pipe(job: &Job) -> Result {
    if job.role == "s" {
        let (_listener, _) = success("published", serve(job))?;
        job.wait("read")?;
    } else {
        job.wait("serving")?;
        let name = job.get("s", "name")?;
        let handle = open_client(&name, READ_WRITE)?;
        let view = access::pipe(&handle)?;
        fact(&view.sddl);
        check(
            "pipe",
            view.protected && view.private(&job.me.sid, 0),
            "owner, protected deny NU / allow owner, ME 7",
            format!("{view:?}"),
        );
        let other = format!("{name}-plain");
        let sddl = format!("D:{DENY}(A;;FA;;;{}){LABEL}", job.me.sid);
        let _plain = raw::server(&other, &sddl)?;
        let view = access::pipe(&open_client(&other, READ_WRITE)?)?;
        fact(&view.sddl);
        check(
            "unprotected",
            !view.protected,
            "not protected",
            format!("{view:?}"),
        );
        job.send("read")?;
    }
    Ok(())
}

struct Row {
    key: &'static str,
    sddl: String,
    reason: &'static str,
}

fn rows(user: &str) -> Vec<Row> {
    let allow = format!("(A;;FA;;;{user})");
    let full = format!("D:P{DENY}{allow}");
    let row = |key, sddl, reason| Row { key, sddl, reason };
    vec![
        row(
            "unprotected",
            format!("D:{DENY}{allow}{LABEL}"),
            "unprotected DACL",
        ),
        row(
            "missing",
            format!("D:P{allow}{LABEL}"),
            "network deny must be first",
        ),
        row(
            "order",
            format!("D:P{allow}{DENY}{LABEL}"),
            "network deny must be first",
        ),
        row(
            "partial",
            format!("D:P(D;;FR;;;NU){allow}{LABEL}"),
            "incomplete network deny",
        ),
        row(
            "everyone",
            format!("{full}(A;;FR;;;WD){LABEL}"),
            "unexpected pipe ACE count",
        ),
        row("null", format!("D:NO_ACCESS_CONTROL{LABEL}"), "null DACL"),
        row("absent", full.clone(), "found 0 mandatory labels"),
        row(
            "nw",
            format!("{full}S:(ML;;NW;;;ME)"),
            "wrong mandatory label S-1-16-8192 mask 0x1 flags 0x0",
        ),
        row(
            "nwnr",
            format!("{full}S:(ML;;NWNR;;;ME)"),
            "wrong mandatory label S-1-16-8192 mask 0x3 flags 0x0",
        ),
        row(
            "low",
            format!("{full}S:(ML;;NWNRNX;;;LW)"),
            "wrong mandatory label S-1-16-4096 mask 0x7 flags 0x0",
        ),
        row("good", format!("{full}{LABEL}"), ""),
        row("raw", format!("{full}{LABEL}"), ""),
    ]
}

fn verdict<T>(row: &Row, result: &std::result::Result<T, Error>, count: Option<(usize, usize)>) {
    let seen = refusals();
    let mut expected = "Ok".to_owned();
    let mut valid = result.is_ok() && seen.is_empty();
    if !row.reason.is_empty() {
        let label = row.reason.contains("mandatory label");
        expected = if label {
            format!("State(pipe: {})", row.reason)
        } else {
            "Identity".into()
        };
        valid = matches!(seen.as_slice(), [(object, reason, sddl)]
            if object == "pipe" && reason == row.reason && !sddl.is_empty())
            && match result {
                Err(Error::State(detail)) if label => *detail == format!("pipe: {}", row.reason),
                Err(Error::Identity) => !label,
                _ => false,
            };
    }
    let bytes = usize::from(row.reason.is_empty());
    if let Some(actual) = count {
        valid &= actual == (1, bytes);
        expected.push_str(&format!(" clients=1 bytes={bytes}"));
    }
    check(
        row.key,
        valid,
        format!("{expected} {}", row.reason),
        format!("{} refusals={seen:?} count={count:?}", outcome(result)),
    );
}

pub fn wrong(job: &Job) -> Result {
    if job.role == "s" {
        std::fs::create_dir(job.leaf())?;
    }
    for row in rows(&job.me.sid) {
        let key = row.key;
        let finished = format!("finish-{key}");
        if job.role == "s" {
            let path = job.leaf().join(key);
            let dir = state_dir(Some(path.as_os_str()))?;
            let lock = acquire(&dir)?;
            let name = pipe_name(&job.me.id.sid, dir.bytes(), lock.run());
            let mut publication = File::from(dir.create_file("broker.pipe")?);
            publication.write_all(encode_publication(lock.run()).as_bytes())?;
            drop(publication);
            let pipe = raw::server(&name, &row.sddl)?;
            job.put(key, &name)?;
            let result = check_pipe(&pipe, &job.me.id.sid);
            let count = raw::count(job, &pipe, key, &finished)?;
            job.wait(&finished)?;
            verdict(&row, &result, Some(count));
        } else {
            job.wait(key)?;
            if key == "raw" {
                success(key, raw::byte(&job.get("s", key)?))?;
            } else {
                let path = job.leaf().join(key);
                let dir = scp_pipe::existing_state_dir(Some(path.as_os_str()))?;
                let result = dial(&dir, deadline());
                if key == "good"
                    && let Ok(conn) = &result
                {
                    conn.write_all(b"x", Some(deadline()))?;
                }
                verdict(&row, &result, None);
            }
            job.send(&finished)?;
        }
    }
    Ok(())
}

pub fn changed(job: &Job) -> Result {
    if job.role == "s" {
        let dir = state_dir(Some(job.leaf().as_os_str()))?;
        let (control, name) = start(job, &dir)?;
        job.put("control", name)?;
        job.send("baseline")?;
        job.wait("opened")?;
        drop(success("control", control.accept())?);
        control.close()?;
        let (listener, name) = start(job, &dir)?;
        job.put("name", &name)?;
        job.send("serving")?;
        job.wait("changed")?;
        let result = listener.accept();
        let seen = refusals();
        let reason = "unexpected pipe ACE count";
        let refused = matches!(seen.as_slice(), [(object, detail, sddl)]
            if object == "pipe" && detail == reason && !sddl.is_empty());
        check(
            "accept",
            matches!(result, Err(Error::Identity)) && refused,
            format!("Identity, {reason}"),
            format!("{} refusals={seen:?}", outcome(&result)),
        );
        if result.is_ok() {
            let next = open_client(&name, GENERIC_READ)?;
            fact(format!("replacement {}", access::pipe(&next)?.sddl));
            listener.close()?;
        }
        lifecycle::closed(job, &listener)?;
        lifecycle::free(&dir);
        job.send("checked")?;
    } else {
        job.wait("baseline")?;
        let mask = READ_WRITE | WRITE_DAC;
        let _control = success("control", open_client(&job.get("s", "control")?, mask))?;
        job.send("opened")?;
        job.wait("serving")?;
        let handle = open_client(&job.get("s", "name")?, mask)?;
        fact(format!("before {}", access::pipe(&handle)?.sddl));
        let sddl = format!("D:P{DENY}(A;;FA;;;{})(A;;FR;;;WD)", job.me.sid);
        access::set_pipe_dacl(&handle, &sddl)?;
        let view = access::pipe(&handle)?;
        fact(format!("after {}", view.sddl));
        let added = view
            .entries
            .last()
            .is_some_and(|ace| ace.0 == 0 && ace.2 == 0x120089 && ace.3 == "S-1-1-0");
        check(
            "changed",
            view.protected && added,
            "protected DACL with Everyone read",
            format!("{view:?}"),
        );
        job.send("changed")?;
        job.wait("checked")?;
    }
    Ok(())
}
