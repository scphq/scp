use super::conn::Pipe;
use super::discovery::{self, Live};
use super::lock::Backoff;
use super::{Handle, security, token};
use crate::discovery::{Failure, while_alive};
use crate::status::Budget;
use crate::{Conn, Error, PrivateDir, pipe_name};
use std::io;
use std::os::windows::io::{AsRawHandle, FromRawHandle};
use std::ptr::{null, null_mut};
use std::time::Instant;
use windows_sys::Win32::Foundation::{
    ERROR_FILE_NOT_FOUND, ERROR_PIPE_BUSY, GENERIC_READ, GENERIC_WRITE, INVALID_HANDLE_VALUE,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAG_OVERLAPPED, OPEN_EXISTING, READ_CONTROL, SECURITY_ANONYMOUS,
    SECURITY_SQOS_PRESENT,
};
use windows_sys::Win32::System::Pipes::GetNamedPipeServerProcessId;

pub(super) fn open(name: &str, access: u32, flags: u32) -> io::Result<Handle> {
    let name: Vec<_> = name.encode_utf16().chain([0]).collect();
    // SAFETY: The terminated name lives through the call and null attributes disable inheritance.
    let raw = unsafe {
        CreateFileW(
            name.as_ptr(),
            access,
            0,
            null(),
            OPEN_EXISTING,
            flags,
            null_mut(),
        )
    };
    if raw == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: Successful CreateFileW transfers ownership of a new handle.
    Ok(unsafe { Handle::from_raw_handle(raw) })
}

pub fn open_client(name: &str, access: u32) -> io::Result<Handle> {
    open(
        name,
        access,
        FILE_FLAG_OVERLAPPED | SECURITY_SQOS_PRESENT | SECURITY_ANONYMOUS,
    )
}

fn server_pid(handle: &Handle) -> Result<u32, Error> {
    let mut pid = 0;
    // SAFETY: The client handle is borrowed and pid is a writable DWORD.
    if unsafe { GetNamedPipeServerProcessId(handle.as_raw_handle(), &mut pid) } == 0 {
        #[cfg(feature = "fixtures")]
        observe_server_pid(Err(super::last_error()));
        return Err(Error::Identity);
    }
    #[cfg(feature = "fixtures")]
    observe_server_pid(Ok(pid));
    Ok(pid)
}

#[cfg(feature = "fixtures")]
type ServerPidHook = fn(Result<u32, u32>);

#[cfg(feature = "fixtures")]
static SERVER_PID_HOOK: std::sync::OnceLock<ServerPidHook> = std::sync::OnceLock::new();

#[cfg(feature = "fixtures")]
pub fn set_server_pid_hook(hook: ServerPidHook) -> bool {
    SERVER_PID_HOOK.set(hook).is_ok()
}

#[cfg(feature = "fixtures")]
fn observe_server_pid(result: Result<u32, u32>) {
    if let Some(hook) = SERVER_PID_HOOK.get() {
        hook(result);
    }
}

pub(super) fn check_server(
    handle: &Handle,
    sid: &[u8],
    expected: u32,
    pid: impl FnOnce(&Handle) -> Result<u32, Error>,
) -> Result<(), Error> {
    security::pipe(handle, sid)?;
    crate::discovery::check_pid(expected, pid(handle)?)
}

#[cfg(feature = "fixtures")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DialStep {
    BeforeOpen,
    BeforeRecheck,
}

#[cfg(feature = "fixtures")]
static HOOK: std::sync::OnceLock<fn(DialStep)> = std::sync::OnceLock::new();

#[cfg(feature = "fixtures")]
pub fn set_dial_hook(hook: fn(DialStep)) -> bool {
    HOOK.set(hook).is_ok()
}

fn attempt(
    dir: &PrivateDir,
    live: Live<'_>,
    budget: Budget,
    failed: &mut Option<Failure>,
) -> Result<Option<Conn>, Error> {
    let holder = live.verified.holder;
    let sid = &dir.identity.sid;
    let name = pipe_name(sid, dir.bytes(), &holder.run);
    if Instant::now() >= budget.end {
        return Err(Error::Busy);
    }
    if !live.verified.peer.alive()? {
        return Ok(None);
    }
    #[cfg(feature = "fixtures")]
    if let Some(hook) = HOOK.get() {
        hook(DialStep::BeforeOpen);
    }
    let handle = match open_client(&name, GENERIC_READ | GENERIC_WRITE | READ_CONTROL) {
        Ok(handle) => handle,
        Err(error) => match error.raw_os_error().map(|n| n as u32) {
            Some(ERROR_PIPE_BUSY | ERROR_FILE_NOT_FOUND) => return Ok(None),
            _ => return while_alive(Err(Error::Identity), live.verified.peer.alive()?),
        },
    };
    let checked = check_server(&handle, sid, holder.pid, server_pid);
    #[cfg(feature = "fixtures")]
    if let Some(hook) = HOOK.get() {
        hook(DialStep::BeforeRecheck);
    }
    let lookup = token::lookup(holder.pid, &dir.identity, Some(holder.created));
    let peer = &live.verified.peer;
    let recheck = || (discovery::still_same(&live, budget), peer.alive());
    if !live.verified.after_open(checked, lookup, recheck, failed)? {
        return Ok(None);
    }
    if Instant::now() >= budget.end {
        return Err(Error::Busy);
    }
    let pipe = Pipe::new(handle).map_err(Error::Io)?;
    Conn::new(pipe, live.verified.peer, None).map(Some)
}

pub fn dial(dir: &PrivateDir, deadline: Instant) -> Result<Conn, Error> {
    let budget = Budget::new(Some(deadline));
    let mut retry = Backoff::new();
    let mut failed = None;
    loop {
        let result = discovery::discover(dir, budget, &mut failed)?;
        if let Some(live) = result.candidate()?
            && let Some(conn) = attempt(dir, live, budget, &mut failed)?
        {
            return Ok(conn);
        }
        retry.wait(deadline)?;
    }
}
