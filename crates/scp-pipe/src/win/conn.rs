use super::Handle;
use super::listener::Shared;
use super::overlapped::{self, Operation, closed};
use super::token::Peer;
use crate::Error;
use std::io;
use std::sync::{Arc, RwLock};
use std::time::Instant;
use windows_sys::Win32::Foundation::{ERROR_BROKEN_PIPE, ERROR_NO_DATA, ERROR_PIPE_NOT_CONNECTED};

struct Open {
    handle: Handle,
    cancel: Handle,
    _peer: Option<Peer>,
}

pub(super) struct Pipe {
    open: RwLock<Option<Open>>,
}

impl Pipe {
    pub(super) fn new(handle: Handle) -> io::Result<Arc<Self>> {
        Ok(Arc::new(Self {
            open: RwLock::new(Some(Open {
                handle,
                cancel: overlapped::event()?,
                _peer: None,
            })),
        }))
    }

    pub(super) fn with<T>(
        &self,
        f: impl FnOnce(&Handle, &Handle) -> Result<T, Error>,
    ) -> Result<T, Error> {
        let guard = self.open.read().map_err(|_| closed())?;
        let open = guard.as_ref().ok_or_else(closed)?;
        f(&open.handle, &open.cancel)
    }

    pub(super) fn run(
        &self,
        operation: Operation<'_>,
        deadline: Option<Instant>,
    ) -> Result<usize, Error> {
        self.with(|handle, cancel| overlapped::run(handle, cancel, operation, deadline))
    }

    pub(super) fn cancel(&self) {
        let guard = self.open.read().unwrap_or_else(|e| e.into_inner());
        if let Some(open) = guard.as_ref() {
            overlapped::signal(&open.cancel);
        }
    }

    // The exclusive guard joins both directions, including their cancellation waits.
    pub(super) fn drain(&self) {
        let mut guard = self.open.write().unwrap_or_else(|e| e.into_inner());
        *guard = None;
    }

    pub(super) fn close(&self) {
        self.cancel();
        self.drain();
    }
}

pub struct Conn {
    pipe: Arc<Pipe>,
    owner: Option<Arc<Shared>>,
    pid: u32,
}

impl Conn {
    pub(super) fn new(
        pipe: Arc<Pipe>,
        peer: Peer,
        owner: Option<Arc<Shared>>,
    ) -> Result<Self, Error> {
        let pid = peer.pid;
        {
            let mut guard = pipe.open.write().map_err(|_| closed())?;
            guard.as_mut().ok_or_else(closed)?._peer = Some(peer);
        }
        Ok(Self { pipe, owner, pid })
    }

    pub fn peer_pid(&self) -> u32 {
        self.pid
    }

    pub fn read(&self, buf: &mut [u8], deadline: Option<Instant>) -> Result<usize, Error> {
        if buf.is_empty() {
            return Ok(0);
        }
        match self.pipe.run(Operation::Read(buf), deadline) {
            Err(Error::Io(e))
                if matches!(
                    e.raw_os_error().map(|n| n as u32),
                    Some(ERROR_BROKEN_PIPE | ERROR_PIPE_NOT_CONNECTED | ERROR_NO_DATA)
                ) =>
            {
                Ok(0)
            }
            Ok(n) if n > buf.len() => Err(Error::Io(io::ErrorKind::InvalidData.into())),
            result => result,
        }
    }

    /// A failed write closes the stream. The peer may have received a prefix. Never replay it.
    pub fn write_all(&self, mut bytes: &[u8], deadline: Option<Instant>) -> Result<(), Error> {
        let total = bytes.len();
        while !bytes.is_empty() {
            let error = match self.pipe.run(Operation::Write(bytes), deadline) {
                Ok(0) => io::ErrorKind::WriteZero.into(),
                Ok(n) if n > bytes.len() => io::ErrorKind::InvalidData.into(),
                Ok(n) => {
                    bytes = &bytes[n..];
                    continue;
                }
                Err(Error::Io(error)) => error,
                Err(error) => {
                    self.close();
                    return Err(error);
                }
            };
            self.close();
            let written = total - bytes.len();
            return Err(Error::Io(io::Error::new(
                error.kind(),
                format!("{written} of {total} bytes confirmed, stream closed: {error}"),
            )));
        }
        Ok(())
    }

    /// Writes complete directly on the pipe. There is no userspace buffer to drain.
    pub fn flush(&self) -> Result<(), Error> {
        self.pipe.with(|_, cancel| overlapped::check(cancel))
    }

    pub fn close(&self) {
        if let Some(owner) = &self.owner {
            owner.release(&self.pipe);
        } else {
            self.pipe.close();
        }
    }
}

impl Drop for Conn {
    fn drop(&mut self) {
        self.close();
    }
}
