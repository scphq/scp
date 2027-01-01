use super::conn::Pipe;
use super::lock::{Backoff, Exclusive};
use super::overlapped::{Operation, closed};
use super::token::Peer;
use super::{Handle, security, token};
use crate::descriptor::Kind;
use crate::instances::Instances;
use crate::status::Budget;
use crate::{Conn, Error, RunLock, pipe_name};
use std::ffi::c_void;
use std::io;
use std::os::windows::io::{AsRawHandle, FromRawHandle};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::{
    ERROR_BROKEN_PIPE, ERROR_COMMITMENT_LIMIT, ERROR_NO_DATA, ERROR_NO_SYSTEM_RESOURCES,
    ERROR_NONPAGED_SYSTEM_RESOURCES, ERROR_NOT_ENOUGH_MEMORY, ERROR_NOT_ENOUGH_QUOTA,
    ERROR_OUTOFMEMORY, ERROR_PAGED_SYSTEM_RESOURCES, ERROR_PIPE_BUSY, ERROR_PIPE_CONNECTED,
    ERROR_PIPE_NOT_CONNECTED, ERROR_TOO_MANY_OPEN_FILES, INVALID_HANDLE_VALUE,
};
use windows_sys::Win32::Security::SECURITY_ATTRIBUTES;
use windows_sys::Win32::Storage::FileSystem::{
    FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_FLAG_OVERLAPPED, PIPE_ACCESS_DUPLEX,
};
use windows_sys::Win32::System::Pipes::{
    CreateNamedPipeW, GetNamedPipeClientProcessId, PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS,
    PIPE_TYPE_BYTE, PIPE_UNLIMITED_INSTANCES, PIPE_WAIT,
};

/// # Safety
/// The descriptor must be null or point to a complete, aligned security descriptor.
pub(super) unsafe fn create(
    name: &str,
    flags: u32,
    mode: u32,
    descriptor: *mut c_void,
) -> io::Result<Handle> {
    let name: Vec<_> = name.encode_utf16().chain([0]).collect();
    let attrs = SECURITY_ATTRIBUTES {
        nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: descriptor,
        bInheritHandle: 0,
    };
    // SAFETY: The terminated name, attributes and caller's descriptor live through creation.
    let raw = unsafe {
        CreateNamedPipeW(
            name.as_ptr(),
            flags,
            mode,
            PIPE_UNLIMITED_INSTANCES,
            65536,
            65536,
            0,
            &attrs,
        )
    };
    if raw == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: Successful creation returns a new non-inheritable handle.
    Ok(unsafe { Handle::from_raw_handle(raw) })
}

fn instance(lock: &RunLock, first: bool) -> Result<Arc<Pipe>, Error> {
    let dir = lock.dir();
    let sid = &dir.identity.sid;
    let name = pipe_name(sid, dir.bytes(), lock.run());
    let mut sd = Kind::Pipe.build(sid).map_err(|_| Error::Identity)?;
    let mut flags = PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED;
    if first {
        flags |= FILE_FLAG_FIRST_PIPE_INSTANCE;
    }
    let mode = PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS;
    // SAFETY: Kind::Pipe builds a complete DWORD-aligned self-relative descriptor.
    let handle = unsafe { create(&name, flags, mode, sd.as_mut_ptr().cast()) }
        .map_err(|e| crate::status::bind_error(first, e))?;
    security::pipe(&handle, sid)?;
    Pipe::new(handle).map_err(Error::Io)
}

fn exhausted(error: &io::Error) -> bool {
    matches!(
        error.raw_os_error().map(|n| n as u32),
        Some(
            ERROR_NO_SYSTEM_RESOURCES
                | ERROR_NONPAGED_SYSTEM_RESOURCES
                | ERROR_PAGED_SYSTEM_RESOURCES
                | ERROR_NOT_ENOUGH_MEMORY
                | ERROR_NOT_ENOUGH_QUOTA
                | ERROR_OUTOFMEMORY
                | ERROR_COMMITMENT_LIMIT
                | ERROR_TOO_MANY_OPEN_FILES
                | ERROR_PIPE_BUSY
        )
    )
}

fn connect(pipe: &Pipe, lock: &RunLock) -> Result<bool, Error> {
    match pipe.run(Operation::Connect(lock), None) {
        Ok(_) => Ok(true),
        Err(Error::Io(e)) => match e.raw_os_error().map(|n| n as u32) {
            Some(ERROR_PIPE_CONNECTED) => Ok(true),
            Some(ERROR_NO_DATA | ERROR_BROKEN_PIPE | ERROR_PIPE_NOT_CONNECTED) => Ok(false),
            _ => Err(Error::Io(e)),
        },
        Err(error) => Err(error),
    }
}

fn client(pipe: &Handle, lock: &RunLock) -> Result<Peer, Error> {
    let mut pid = 0;
    // SAFETY: The server handle is borrowed and pid is a writable DWORD.
    if unsafe { GetNamedPipeClientProcessId(pipe.as_raw_handle(), &mut pid) } == 0 {
        return Err(Error::Identity);
    }
    token::peer(pid, &lock.dir().identity)?.ok_or(Error::Identity)
}

type Live = Instances<Pipe, Arc<Exclusive>>;

struct State {
    live: Option<Live>,
    reason: Option<String>,
}

pub(super) struct Shared {
    lock: RunLock,
    state: Mutex<State>,
}

impl Shared {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn stop(&self, state: &mut State, cause: Option<&Error>) -> Result<(), Error> {
        let Some(live) = state.live.take() else {
            return Ok(());
        };
        let result = live.shutdown(|| self.lock.withdraw(), Pipe::cancel, Pipe::drain);
        state.reason = Some(match cause.or(result.as_ref().err()) {
            Some(error) => error.to_string(),
            None => "listener closed".into(),
        });
        result
    }

    fn checked<T>(&self, action: impl FnOnce(&mut Live) -> Result<T, Error>) -> Result<T, Error> {
        let mut state = self.state();
        let live = state.live.as_mut().ok_or_else(closed)?;
        let result = action(live);
        if let Err(error) = &result {
            let _ = self.stop(&mut state, Some(error));
        }
        result
    }

    pub(super) fn release(&self, pipe: &Arc<Pipe>) {
        if let Some(live) = &mut self.state().live {
            live.release(pipe, Pipe::close);
        }
    }

    fn replace(&self) -> Result<(), Error> {
        let limit = || Instant::now() + Duration::from_millis(250);
        let mut deadline = None;
        let mut retry = Backoff::new();
        loop {
            let retry_until = self.checked(|live| {
                self.lock.check_with(Budget::new(Some(limit())))?;
                let end = *deadline.get_or_insert_with(limit);
                match instance(&self.lock, false) {
                    Ok(next) => {
                        live.replace(next);
                        Ok(None)
                    }
                    Err(Error::Io(e)) if exhausted(&e) => Ok(Some(end)),
                    Err(error) => Err(error),
                }
            })?;
            let Some(end) = retry_until else {
                return Ok(());
            };
            // Let other connections close and free resources between attempts.
            if let Err(error) = retry.wait(end) {
                return self.checked(|_| Err(error));
            }
        }
    }
}

pub struct Listener {
    shared: Arc<Shared>,
    accepting: Mutex<()>,
}

#[cfg(feature = "fixtures")]
pub fn with_waiting<T>(
    listener: &mut Listener,
    observe: impl FnOnce(&Handle) -> T,
) -> Result<T, Error> {
    let pipe = listener.shared.checked(|live| Ok(live.waiting()))?;
    pipe.with(|handle, _| Ok(observe(handle)))
}

impl Listener {
    /// Claim this run once. Closing the listener releases the lock even if clones remain.
    pub fn bind(lock: &RunLock) -> Result<Self, Error> {
        let exclusive = lock.claim()?;
        lock.check()?;
        let first = instance(lock, true)?;
        Ok(Self {
            shared: Arc::new(Shared {
                lock: lock.clone(),
                state: Mutex::new(State {
                    live: Some(Instances::new(first, exclusive)),
                    reason: None,
                }),
            }),
            accepting: Mutex::new(()),
        })
    }

    pub fn publish(&self) -> Result<(), Error> {
        self.shared.checked(|_| self.shared.lock.publish())
    }

    pub fn withdraw(&self) -> Result<(), Error> {
        self.shared.checked(|_| {
            self.shared.lock.check_record(Budget::new(None))?;
            self.shared.lock.withdraw()
        })
    }

    fn next(&self) -> Result<Option<Arc<Pipe>>, Error> {
        let _guard = self.accepting.lock().map_err(|_| Error::Identity)?;
        let shared = &self.shared;
        let pipe = shared.checked(|live| {
            shared.lock.check()?;
            Ok(live.waiting())
        })?;
        let connected = match connect(&pipe, &shared.lock) {
            Ok(connected) => connected,
            Err(error) => return shared.checked(|_| Err(error)),
        };
        shared.replace()?;
        if !connected {
            shared.release(&pipe);
            return Ok(None);
        }
        Ok(Some(pipe))
    }

    pub fn accept(&self) -> Result<Conn, Error> {
        loop {
            let Some(pipe) = self.next()? else {
                continue;
            };
            let Ok(peer) = pipe.with(|h, _| client(h, &self.shared.lock)) else {
                self.shared.release(&pipe);
                continue;
            };
            return self.shared.checked(|_| {
                self.shared.lock.check()?;
                Conn::new(pipe, peer, Some(self.shared.clone()))
            });
        }
    }

    pub fn closed_reason(&self) -> Option<String> {
        self.shared.state().reason.clone()
    }

    pub fn close(&self) -> Result<(), Error> {
        self.shared.stop(&mut self.shared.state(), None)
    }

    #[cfg(feature = "fixtures")]
    pub(super) fn lose_instances(&self) -> Result<(), Error> {
        self.shared
            .stop(&mut self.shared.state(), Some(&Error::Identity))
    }
}

impl Drop for Listener {
    fn drop(&mut self) {
        let _ = self.close();
    }
}
