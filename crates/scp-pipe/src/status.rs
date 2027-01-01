use crate::Error;
use std::io;
use std::time::{Duration, Instant};
#[cfg(windows)]
use windows_sys::Win32::Foundation::{
    ERROR_ACCESS_DENIED, ERROR_BROKEN_PIPE, ERROR_NO_DATA, ERROR_PIPE_BUSY,
    ERROR_PIPE_NOT_CONNECTED, ERROR_SHARING_VIOLATION, STATUS_DELETE_PENDING,
    STATUS_OPLOCK_BREAK_IN_PROGRESS, STATUS_SHARING_VIOLATION, STATUS_SUCCESS,
};

#[cfg(not(windows))]
mod codes {
    pub const ERROR_ACCESS_DENIED: u32 = 5;
    pub const ERROR_BROKEN_PIPE: u32 = 109;
    pub const ERROR_NO_DATA: u32 = 232;
    pub const ERROR_PIPE_BUSY: u32 = 231;
    pub const ERROR_PIPE_NOT_CONNECTED: u32 = 233;
    pub const ERROR_SHARING_VIOLATION: u32 = 32;
    pub const STATUS_SUCCESS: i32 = 0;
    pub const STATUS_OPLOCK_BREAK_IN_PROGRESS: i32 = 0x108;
    pub const STATUS_DELETE_PENDING: i32 = 0xc0000056u32 as i32;
    pub const STATUS_SHARING_VIOLATION: i32 = 0xc0000043u32 as i32;
}

#[cfg(not(windows))]
use codes::*;

#[derive(Clone, Copy)]
pub(crate) struct Budget {
    pub end: Instant,
    caller: bool,
}

impl Budget {
    pub(crate) fn new(deadline: Option<Instant>) -> Self {
        Self {
            end: deadline.unwrap_or_else(|| Instant::now() + Duration::from_secs(2)),
            caller: deadline.is_some(),
        }
    }

    pub(crate) fn expired(self, name: &str) -> Error {
        if self.caller {
            Error::Busy
        } else {
            Error::State(format!("{name}: timed out waiting for file access"))
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Open {
    Ready,
    CloseAndRetry,
    Retry,
    Missing,
    Failed,
}

pub(crate) fn open(status: i32, publication: bool, remove: bool) -> Open {
    match status {
        STATUS_SUCCESS => Open::Ready,
        STATUS_OPLOCK_BREAK_IN_PROGRESS => Open::CloseAndRetry,
        STATUS_SHARING_VIOLATION if remove => Open::Retry,
        STATUS_DELETE_PENDING if publication => Open::Missing,
        _ => Open::Failed,
    }
}

pub(crate) fn retry_mutation(code: u32) -> bool {
    code == ERROR_SHARING_VIOLATION
}

pub(crate) fn bind_error(first: bool, error: io::Error) -> Error {
    if !first {
        return Error::Io(error);
    }
    match error.raw_os_error().map(|n| n as u32) {
        Some(ERROR_ACCESS_DENIED | ERROR_PIPE_BUSY) => Error::InUse,
        Some(code) => Error::State(format!("pipe: CreateNamedPipeW failed with error {code}")),
        None => Error::State(format!("pipe: CreateNamedPipeW failed: {error}")),
    }
}

pub(crate) fn read(
    len: usize,
    mut receive: impl FnMut() -> Result<usize, Error>,
) -> Result<usize, Error> {
    if len == 0 {
        return Ok(0);
    }
    loop {
        match receive() {
            Ok(0) => continue,
            Ok(n) if n > len => return Err(Error::Io(io::ErrorKind::InvalidData.into())),
            Err(Error::Io(e))
                if e.kind() == io::ErrorKind::BrokenPipe
                    || matches!(
                        e.raw_os_error().map(|n| n as u32),
                        Some(ERROR_BROKEN_PIPE | ERROR_PIPE_NOT_CONNECTED | ERROR_NO_DATA)
                    ) =>
            {
                return Ok(0);
            }
            result => return result,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn budgets() {
        let start = Instant::now();
        for deadline in [None, Some(start)] {
            let budget = Budget::new(deadline);
            let error = budget.expired("broker.pipe");
            if deadline.is_some() {
                assert_eq!(budget.end, start);
                assert!(matches!(error, Error::Busy));
            } else {
                assert!(budget.end >= start + Duration::from_secs(2));
                assert!(budget.end <= Instant::now() + Duration::from_secs(2));
                assert!(matches!(error, Error::State(text) if text.contains("broker.pipe")));
            }
        }
    }

    #[test]
    fn open_results() {
        for (code, reader, remove, result) in [
            (0, false, false, Open::Ready),
            (0x108, false, false, Open::CloseAndRetry),
            (0x108, true, false, Open::CloseAndRetry),
            (0x108, false, true, Open::CloseAndRetry),
            (0x103, false, false, Open::Failed),
            (STATUS_DELETE_PENDING, true, false, Open::Missing),
            (STATUS_DELETE_PENDING, false, true, Open::Failed),
            (STATUS_DELETE_PENDING, false, false, Open::Failed),
            (STATUS_SHARING_VIOLATION, false, true, Open::Retry),
            (STATUS_SHARING_VIOLATION, false, false, Open::Failed),
            (-1, true, false, Open::Failed),
        ] {
            assert_eq!(open(code, reader, remove), result);
        }
        for code in [5, 32, 80, 183] {
            assert_eq!(retry_mutation(code), code == 32);
        }
    }

    #[test]
    fn first_instance() {
        for code in [5, 8, 87, 231, 1314, 1338] {
            let bind = |first| bind_error(first, io::Error::from_raw_os_error(code));
            assert!(matches!(bind(false), Error::Io(_)));
            let error = bind(true);
            if matches!(code, 5 | 231) {
                assert!(matches!(error, Error::InUse));
            } else {
                assert!(matches!(error, Error::State(text) if text.contains(&code.to_string())));
            }
        }
    }

    #[test]
    fn pipe_reads() {
        for (len, replies, expected) in [
            (0, vec![], Some(0)),
            (4, vec![0, 0, 3], Some(3)),
            (4, vec![0, -109], Some(0)),
            (4, vec![-232], Some(0)),
            (4, vec![-233], Some(0)),
            (4, vec![0, -995], None),
            (4, vec![5], None),
        ] {
            let mut replies = replies.into_iter();
            let result = read(len, || match replies.next().unwrap() {
                n if n < 0 => Err(Error::Io(io::Error::from_raw_os_error(-n))),
                n => Ok(n as usize),
            });
            assert_eq!(result.ok(), expected);
            assert_eq!(replies.next(), None);
        }
        let closed = || Err(Error::Io(io::ErrorKind::BrokenPipe.into()));
        assert_eq!(read(1, closed).unwrap(), 0);
    }
}
