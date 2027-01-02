use super::{Handle, last_error};
use crate::{Error, RunLock};
use std::io;
use std::os::windows::io::{AsRawHandle, FromRawHandle};
use std::ptr::{null, null_mut};
use std::time::Instant;
use windows_sys::Win32::Foundation::{
    ERROR_IO_PENDING, ERROR_OPERATION_ABORTED, WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use windows_sys::Win32::Storage::FileSystem::{ReadFile, WriteFile};
use windows_sys::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
use windows_sys::Win32::System::Pipes::ConnectNamedPipe;
use windows_sys::Win32::System::Threading::{
    CreateEventW, INFINITE, SetEvent, WaitForMultipleObjects, WaitForSingleObject,
};

pub(super) fn event() -> io::Result<Handle> {
    // SAFETY: Null attributes and name create a private non-inheritable manual-reset event.
    let raw = unsafe { CreateEventW(null(), 1, 0, null()) };
    if raw.is_null() {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: The successful call returned a new event owned by this scope.
    Ok(unsafe { Handle::from_raw_handle(raw) })
}

pub(super) fn signal(cancel: &Handle) {
    // SAFETY: This event is kept open by the pipe until all waits have ended.
    unsafe { SetEvent(cancel.as_raw_handle()) };
}

pub(super) fn closed() -> Error {
    Error::Io(io::ErrorKind::BrokenPipe.into())
}

pub(super) fn check(cancel: &Handle) -> Result<(), Error> {
    // SAFETY: The event is borrowed for this nonblocking poll.
    match unsafe { WaitForSingleObject(cancel.as_raw_handle(), 0) } {
        WAIT_TIMEOUT => Ok(()),
        WAIT_OBJECT_0 => Err(closed()),
        _ => Err(Error::Io(io::Error::last_os_error())),
    }
}

pub(super) enum Operation<'a> {
    Connect(&'a RunLock),
    Read(&'a mut [u8]),
    Write(&'a [u8]),
}

fn timeout(deadline: Option<Instant>) -> Result<u32, Error> {
    let Some(end) = deadline else {
        return Ok(INFINITE);
    };
    let left = end.saturating_duration_since(Instant::now());
    if left.is_zero() {
        return Err(Error::Io(io::ErrorKind::TimedOut.into()));
    }
    Ok(left
        .as_nanos()
        .div_ceil(1_000_000)
        .min((INFINITE - 1) as u128) as u32)
}

fn wait(
    done: &Handle,
    cancel: &Handle,
    lock: Option<&RunLock>,
    deadline: Option<Instant>,
) -> Result<(), Error> {
    let events = [done.as_raw_handle(), cancel.as_raw_handle()];
    loop {
        let ms = if lock.is_some() {
            1000
        } else {
            timeout(deadline)?
        };
        // SAFETY: Both distinct manual-reset events remain open across the wait.
        match unsafe { WaitForMultipleObjects(2, events.as_ptr(), 0, ms) } {
            WAIT_OBJECT_0 => return Ok(()),
            n if n == WAIT_OBJECT_0 + 1 => return Err(closed()),
            WAIT_TIMEOUT => {
                if let Some(lock) = lock {
                    lock.check_idle()?;
                }
            }
            _ => return Err(Error::Io(io::Error::last_os_error())),
        }
    }
}

struct Pending<'a> {
    pipe: &'a Handle,
    op: *mut OVERLAPPED,
    complete: bool,
}

impl Pending<'_> {
    fn finish(&mut self, cancel: bool) -> io::Result<usize> {
        let pipe = self.pipe.as_raw_handle();
        let mut bytes = 0;
        // SAFETY: The originating frame keeps the operation, event and buffer live until this join.
        let ok = unsafe {
            if cancel {
                CancelIoEx(pipe, self.op);
            }
            GetOverlappedResult(pipe, self.op, &mut bytes, 1)
        };
        self.complete = true;
        if ok == 0 {
            let error = io::Error::last_os_error();
            if bytes == 0 || error.raw_os_error() != Some(ERROR_OPERATION_ABORTED as i32) {
                return Err(error);
            }
        }
        Ok(bytes as usize)
    }
}

impl Drop for Pending<'_> {
    fn drop(&mut self) {
        if !self.complete {
            let _ = self.finish(true);
        }
    }
}

pub(super) fn run(
    pipe: &Handle,
    cancel: &Handle,
    operation: Operation<'_>,
    deadline: Option<Instant>,
) -> Result<usize, Error> {
    check(cancel)?;
    timeout(deadline)?;
    let done = event().map_err(Error::Io)?;
    let mut overlapped = OVERLAPPED {
        hEvent: done.as_raw_handle(),
        ..OVERLAPPED::default()
    };
    let op = &raw mut overlapped;
    let raw = pipe.as_raw_handle();
    let mut lock = None;
    let size = |len: usize| len.min(u32::MAX as usize) as u32;
    // SAFETY: Buffers are borrowed through completion and op stays at this address until joined.
    let ok = unsafe {
        match operation {
            Operation::Connect(run) => {
                lock = Some(run);
                ConnectNamedPipe(raw, op)
            }
            Operation::Read(buf) => {
                ReadFile(raw, buf.as_mut_ptr(), size(buf.len()), null_mut(), op)
            }
            Operation::Write(buf) => WriteFile(raw, buf.as_ptr(), size(buf.len()), null_mut(), op),
        }
    };
    if ok == 0 {
        let code = last_error();
        if code != ERROR_IO_PENDING {
            return Err(Error::Io(io::Error::from_raw_os_error(code as i32)));
        }
    }
    let mut pending = Pending {
        pipe,
        op,
        complete: false,
    };
    let interrupted = if ok == 0 {
        wait(&done, cancel, lock, deadline).err()
    } else {
        None
    };
    let result = pending.finish(interrupted.is_some());
    // A transfer can win the race with cancellation. Never discard its bytes.
    match (interrupted, result) {
        (Some(reason), _) if lock.is_some() => Err(reason),
        (Some(reason), Err(e)) if e.raw_os_error() == Some(ERROR_OPERATION_ABORTED as i32) => {
            Err(reason)
        }
        (_, result) => result.map_err(Error::Io),
    }
}
