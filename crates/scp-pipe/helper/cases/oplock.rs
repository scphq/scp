use super::{acquire, busy, deadline, existing, serve};
use crate::common::{Result, ok, outcome, owned, signal, wait};
use crate::frame::{Job, check, success};
use scp_pipe::fixtures::{Step, set_step_hook};
use scp_pipe::{RunLock, dial};
use std::fs::{self, File};
use std::io;
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::AsRawHandle;
use std::ptr::{null, null_mut};
use std::sync::Mutex;
use std::time::Duration;
use windows_sys::Win32::Foundation::{ERROR_IO_PENDING, GetLastError};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_FLAG_OVERLAPPED, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
};
use windows_sys::Win32::System::IO::{
    CancelIoEx, DeviceIoControl, GetOverlappedResult, OVERLAPPED,
};
use windows_sys::Win32::System::Ioctl::{FSCTL_REQUEST_BATCH_OPLOCK, FSCTL_REQUEST_FILTER_OPLOCK};
use windows_sys::Win32::System::Threading::CreateEventW;

static STEPS: Mutex<Vec<Step>> = Mutex::new(Vec::new());

fn hold(job: &Job, key: &str, file: &str, request: u32) -> Result {
    job.wait(&format!("request-{key}"))?;
    let file = File::options()
        .read(true)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
        .custom_flags(FILE_FLAG_OVERLAPPED)
        .open(job.leaf().join(file))?;
    let handle = file.as_raw_handle();
    let ready = job.event(&format!("pending-{key}"))?;
    let release = job.event(&format!("release-{key}"))?;
    let stop = job.event("stop")?;
    // SAFETY: Null attributes and name create a private non-inheritable manual-reset event.
    let event = unsafe { owned(CreateEventW(null(), 1, 0, null()))? };
    let handles = [
        event.as_raw_handle(),
        release.as_raw_handle(),
        stop.as_raw_handle(),
    ];
    let mut op = OVERLAPPED {
        hEvent: handles[0],
        ..Default::default()
    };
    let op = &raw mut op;
    let mut bytes = 0;
    // SAFETY: Every pending request is reaped before the file, event or OVERLAPPED can drop.
    let (observed, result) = unsafe {
        let issued = DeviceIoControl(handle, request, null(), 0, null_mut(), 0, null_mut(), op);
        let code = if issued == 0 { GetLastError() } else { 0 };
        if code != ERROR_IO_PENDING {
            check(key, false, "ERROR_IO_PENDING", code);
            return Err(format!("oplock not pending: {code}").into());
        }
        let observed = signal(&ready).and_then(|_| wait(&handles, job.until));
        if !matches!(observed, Ok(0)) {
            CancelIoEx(handle, op);
        }
        let result = ok(GetOverlappedResult(handle, op, &mut bytes, 1));
        (observed, result)
    };
    check(
        key,
        matches!(observed, Ok(0)) && result.is_ok(),
        "pending, then break",
        format!("event={observed:?} completion={}", outcome(&result)),
    );
    if observed? != 0 {
        return Err(io::Error::other("no oplock break").into());
    }
    result?;
    job.send(&format!("break-{key}"))?;
    job.wait(&format!("release-{key}"))?;
    drop(file);
    job.send(&format!("closed-{key}"))
}

pub fn run(job: &Job) -> Result {
    match job.role.as_str() {
        "h" => {
            hold(job, "batch", "broker.pipe", FSCTL_REQUEST_BATCH_OPLOCK)?;
            hold(job, "filter", "broker.lock", FSCTL_REQUEST_FILTER_OPLOCK)
        }
        "c" => {
            job.wait("serving")?;
            let dir = existing(job)?;
            let first = success("before", dial(&dir, deadline()))?;
            job.wait("accepted")?;
            drop(first);
            job.send("request-batch")?;
            job.wait("pending-batch")?;
            busy("batch", Duration::from_secs(3), |end| dial(&dir, end));
            job.wait("break-batch")?;
            job.send("release-batch")?;
            job.wait("closed-batch")?;
            let _last = success("after", dial(&dir, deadline()))?;
            job.send("answered")
        }
        _ => {
            let (listener, _) = serve(job)?;
            drop(listener.accept()?);
            job.send("accepted")?;
            job.wait("answered")?;
            listener.close()?;
            let dir = existing(job)?;
            let path = job.leaf().join("broker.lock");
            let before = fs::read(&path)?;
            job.send("request-filter")?;
            job.wait("pending-filter")?;
            assert!(set_step_hook(|step| STEPS.lock().unwrap().push(step)));
            busy("filter", Duration::from_secs(2), |end| {
                RunLock::acquire(&dir, end)
            });
            let stalled = std::mem::take(&mut *STEPS.lock().unwrap());
            job.wait("break-filter")?;
            job.send("release-filter")?;
            job.wait("closed-filter")?;
            let after = fs::read(&path)?;
            check(
                "unchanged",
                before == after,
                format!("{before:?}"),
                format!("{after:?}"),
            );
            drop(success("retry", acquire(&dir))?);
            let retry = std::mem::take(&mut *STEPS.lock().unwrap());
            let expected = [
                Step::Locked,
                Step::StaleRemoved,
                Step::HalfRecord,
                Step::RecordWritten,
            ];
            check(
                "steps",
                stalled.is_empty() && retry == expected,
                format!("stalled=[] retry={expected:?}"),
                format!("stalled={stalled:?} retry={retry:?}"),
            );
            Ok(())
        }
    }
}
