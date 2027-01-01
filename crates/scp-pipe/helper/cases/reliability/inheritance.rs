use super::super::private;
use super::{Broker, blocked, eof, missing, rename};
use crate::child::Group;
use crate::common::{Result, ok};
use crate::frame::{Job, check, success};
use crate::raw;
use scp_pipe::{fixtures::open_client, pipe_name};
use std::fs::{self, File};
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::AsRawHandle;
use windows_sys::Win32::Foundation::{GENERIC_READ, HANDLE_FLAG_INHERIT, SetHandleInformation};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_FLAG_BACKUP_SEMANTICS, FILE_SHARE_READ, FILE_SHARE_WRITE,
};

fn inherit(handle: &impl AsRawHandle) -> Result {
    let flag = HANDLE_FLAG_INHERIT;
    // SAFETY: Only the borrowed control handle's inheritance bit is changed.
    unsafe { ok(SetHandleInformation(handle.as_raw_handle(), flag, flag))? };
    Ok(())
}

pub fn run(job: &Job) -> Result {
    if job.role == "heir" {
        let pid = std::process::id();
        let expected = job.pid("heir")?;
        check("alive", pid == expected, expected, pid);
        job.send("live")?;
        return job.wait("checked");
    }
    let path = job.leaf().with_extension("broker");
    let broker = Broker::new(&path)?;
    let name = pipe_name(&job.me.id.sid, broker.dir.bytes(), broker.lock.run());
    let control = format!("{name}-control");
    let sibling = path.with_extension("sibling");
    let moved = path.with_extension("control");
    fs::create_dir(&sibling)?;
    let folder = File::options()
        .access_mode(GENERIC_READ)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(&sibling)?;
    let pipe = raw::server(&control, &private(job))?;
    inherit(&folder)?;
    inherit(&pipe)?;
    let group = Group::new()?;
    let child = success("spawn", group.spawn(job, "heir", 1))?;
    drop((folder, pipe));
    child.ready(job)?;
    child.wait(job, "live")?;

    let lock = path.join("broker.lock");
    blocked("lock-held", fs::remove_file(&lock), false);
    broker.server.close();
    eof("client", &broker.client);
    success("close", broker.listener.close())?;
    drop(broker);
    missing("pipe-gone", &name);
    success("lock-free", fs::remove_file(lock))?;
    success("folder-free", rename(&path, &path.with_extension("moved")))?;

    blocked("control-held", fs::rename(&sibling, &moved), true);
    drop(success(
        "control-live",
        open_client(&control, GENERIC_READ),
    )?);
    job.send("checked")?;
    success("joined", child.join(0))?;
    success("control-free", rename(&sibling, &moved))?;
    missing("control-gone", &control);
    Ok(())
}
