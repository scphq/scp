use crate::common::{Result, ok, owned};
use crate::frame::Job;
use scp_pipe::fixtures::{open_client, raw_server};
use std::io;
use std::os::windows::io::{AsRawHandle, OwnedHandle};
use std::ptr::{null, null_mut};
use windows_sys::Win32::Foundation::{
    ERROR_BROKEN_PIPE, ERROR_IO_PENDING, ERROR_OPERATION_ABORTED, ERROR_PIPE_CONNECTED,
    GENERIC_WRITE, GetLastError, WAIT_FAILED, WAIT_OBJECT_0,
};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_FLAG_OVERLAPPED, PIPE_ACCESS_DUPLEX, ReadFile, WriteFile,
};
use windows_sys::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
use windows_sys::Win32::System::Pipes::{ConnectNamedPipe, PIPE_REJECT_REMOTE_CLIENTS};
use windows_sys::Win32::System::Threading::{
    CreateEventW, INFINITE, SetEvent, WaitForMultipleObjects,
};

pub const PUBLIC: &str = "D:P(A;;FA;;;WD)";
pub const FLAGS: u32 = PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED;

pub fn server(name: &str, sddl: &str) -> io::Result<OwnedHandle> {
    raw_server(
        name,
        FLAGS | FILE_FLAG_FIRST_PIPE_INSTANCE,
        PIPE_REJECT_REMOTE_CLIENTS,
        sddl,
    )
}

fn event() -> io::Result<OwnedHandle> {
    // SAFETY: Null attributes and name create a private non-inheritable manual-reset event.
    unsafe { owned(CreateEventW(null(), 1, 0, null())) }
}

pub fn byte(name: &str) -> io::Result<()> {
    let client = open_client(name, GENERIC_WRITE)?;
    write_byte(&client)
}

pub fn write_byte(client: &OwnedHandle) -> io::Result<()> {
    let handle = client.as_raw_handle();
    let done = event()?;
    let mut op = OVERLAPPED {
        hEvent: done.as_raw_handle(),
        ..Default::default()
    };
    let op = &raw mut op;
    let mut bytes = 0;
    // SAFETY: The static byte, operation and event remain live until the blocking completion.
    unsafe {
        if WriteFile(handle, b"x".as_ptr(), 1, null_mut(), op) == 0
            && GetLastError() != ERROR_IO_PENDING
        {
            return Err(io::Error::last_os_error());
        }
        ok(GetOverlappedResult(handle, op, &mut bytes, 1))?;
    }
    if bytes != 1 {
        return Err(io::ErrorKind::WriteZero.into());
    }
    Ok(())
}

fn connect(
    pipe: &OwnedHandle,
    ready: &OwnedHandle,
    finished: &OwnedHandle,
    stop: &OwnedHandle,
) -> io::Result<bool> {
    let done = event()?;
    let handle = pipe.as_raw_handle();
    let mut op = OVERLAPPED {
        hEvent: done.as_raw_handle(),
        ..Default::default()
    };
    let handles = [op.hEvent, finished.as_raw_handle(), stop.as_raw_handle()];
    let op = &raw mut op;
    let mut bytes = 0;
    // SAFETY: Every pending connect is reaped before returning, including signal and wait errors.
    unsafe {
        if ConnectNamedPipe(handle, op) != 0 || GetLastError() == ERROR_PIPE_CONNECTED {
            ok(SetEvent(ready.as_raw_handle()))?;
            return Ok(true);
        }
        if GetLastError() != ERROR_IO_PENDING {
            return Err(io::Error::last_os_error());
        }
        let signalled = ok(SetEvent(ready.as_raw_handle()));
        let index = if signalled.is_ok() {
            WaitForMultipleObjects(3, handles.as_ptr(), 0, INFINITE)
        } else {
            WAIT_FAILED
        };
        let failure = (index == WAIT_FAILED).then(io::Error::last_os_error);
        if index != WAIT_OBJECT_0 {
            CancelIoEx(handle, op);
        }
        let result = ok(GetOverlappedResult(handle, op, &mut bytes, 1));
        signalled?;
        if let Some(error) = failure {
            return Err(error);
        }
        match result {
            Ok(()) => Ok(true),
            Err(e) if index == 1 && e.raw_os_error() == Some(ERROR_OPERATION_ABORTED as i32) => {
                Ok(false)
            }
            Err(e) => Err(e),
        }
    }
}

/// One fresh instance per observation. Arm the connect before releasing the client.
pub fn count(job: &Job, pipe: &OwnedHandle, ready: &str, finished: &str) -> Result<(usize, usize)> {
    let stop = job.event("stop")?;
    if !connect(pipe, &job.event(ready)?, &job.event(finished)?, &stop)? {
        return Ok((0, 0));
    }
    let handle = pipe.as_raw_handle();
    let mut total = 0;
    let mut buf = [0; 4096];
    loop {
        let done = event()?;
        let mut op = OVERLAPPED {
            hEvent: done.as_raw_handle(),
            ..Default::default()
        };
        let op = &raw mut op;
        let mut bytes = 0;
        // SAFETY: No early return between submission and completion, even for a pending read.
        let result = unsafe {
            if ReadFile(handle, buf.as_mut_ptr(), buf.len() as u32, null_mut(), op) == 0
                && GetLastError() != ERROR_IO_PENDING
            {
                Err(io::Error::last_os_error())
            } else {
                ok(GetOverlappedResult(handle, op, &mut bytes, 1))
            }
        };
        match result {
            Err(e) if e.raw_os_error() == Some(ERROR_BROKEN_PIPE as i32) => return Ok((1, total)),
            Err(e) => return Err(e.into()),
            Ok(()) => total += bytes as usize,
        }
    }
}

pub fn read_byte(job: &Job, pipe: &OwnedHandle, ready: &str) -> Result {
    let stop = job.event("stop")?;
    let finished = job.event(&format!("sent-{ready}"))?;
    if !connect(pipe, &job.event(ready)?, &finished, &stop)? {
        return Err("client left before connect".into());
    }
    let handle = pipe.as_raw_handle();
    let done = event()?;
    let mut op = OVERLAPPED {
        hEvent: done.as_raw_handle(),
        ..Default::default()
    };
    let op = &raw mut op;
    let mut byte = 0;
    let mut bytes = 0;
    // SAFETY: The byte and event stay live until the overlapped read completes.
    unsafe {
        if ReadFile(handle, &mut byte, 1, null_mut(), op) == 0 && GetLastError() != ERROR_IO_PENDING
        {
            return Err(io::Error::last_os_error().into());
        }
        ok(GetOverlappedResult(handle, op, &mut bytes, 1))?;
    }
    if bytes != 1 || byte != b'x' {
        return Err("invalid control byte".into());
    }
    job.wait(&format!("sent-{ready}"))
}
