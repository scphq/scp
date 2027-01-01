use crate::Error;
use std::io;
use std::sync::mpsc::RecvTimeoutError;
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

const FILE_TIMEOUT: Duration = Duration::from_secs(2);

#[derive(Clone, Copy)]
pub(crate) struct Budget {
    pub end: Instant,
    caller: bool,
}

impl Budget {
    pub(crate) fn new(deadline: Option<Instant>) -> Self {
        Self {
            end: deadline.unwrap_or_else(|| Instant::now() + FILE_TIMEOUT),
            caller: deadline.is_some(),
        }
    }

    pub(crate) fn for_start(mut self, now: Instant) -> Self {
        if self.end <= now {
            self.end = now + FILE_TIMEOUT;
        }
        self
    }

    pub(crate) fn publish(now: Instant) -> Self {
        Self {
            end: now + Duration::from_secs(10),
            caller: false,
        }
    }

    pub(crate) fn check(self, name: &str, now: Instant) -> Result<(), Error> {
        if now >= self.end {
            return Err(self.expired(name));
        }
        Ok(())
    }

    pub(crate) fn expired(self, name: &str) -> Error {
        if self.caller {
            Error::Busy
        } else {
            Error::State(format!("{name}: timed out waiting for file access"))
        }
    }

    pub(crate) fn wait_for_mutation(
        self,
        name: &str,
        mut now: impl FnMut() -> Instant,
        mut receive: impl FnMut(Duration, bool) -> Result<Result<(), Error>, RecvTimeoutError>,
    ) -> Result<(), Error> {
        let mut wait = self.end.saturating_duration_since(now());
        let mut first_cancel = None;
        loop {
            match receive(wait, first_cancel.is_some()) {
                Ok(_) if first_cancel.is_some() => return Err(self.expired(name)),
                Ok(result) => return result,
                Err(RecvTimeoutError::Disconnected) => {
                    return Err(Error::State(format!("{name}: file operation failed")));
                }
                Err(RecvTimeoutError::Timeout) => {}
            }
            let time = now();
            let elapsed = time.saturating_duration_since(*first_cancel.get_or_insert(time));
            let remaining = Duration::from_millis(200).saturating_sub(elapsed);
            if remaining.is_zero() {
                return Err(Error::State(format!("{name}: file operation did not stop")));
            }
            wait = remaining.min(Duration::from_millis(10));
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

pub(crate) fn open(status: i32, publication: bool) -> Open {
    match status {
        STATUS_SUCCESS => Open::Ready,
        STATUS_OPLOCK_BREAK_IN_PROGRESS => Open::CloseAndRetry,
        STATUS_SHARING_VIOLATION => Open::Retry,
        STATUS_DELETE_PENDING if publication => Open::Missing,
        _ => Open::Failed,
    }
}

pub(crate) fn retry_mutation(error: &io::Error) -> bool {
    error.raw_os_error() == Some(ERROR_SHARING_VIOLATION as i32)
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
    fn start_and_publish_budgets() {
        let start = Instant::now();
        let now = start + Duration::from_secs(5);
        for (limit, end) in [(0, 7), (5, 7), (6, 6), (20, 20)] {
            let deadline = start + Duration::from_secs(limit);
            let acquire = Budget::new(Some(deadline));
            let record = acquire.for_start(now);
            assert_eq!(acquire.check("broker.lock", now).is_err(), deadline <= now);
            assert_eq!(record.end, start + Duration::from_secs(end));
            record.check("broker.lock", now).unwrap();
            let timeout = record.check("broker.lock", record.end);
            assert!(matches!(timeout, Err(Error::Busy)));
        }
        let publish = Budget::publish(now);
        for (seconds, expired) in [(2, false), (9, false), (10, true), (11, true)] {
            let result = publish.check("broker.pipe", now + Duration::from_secs(seconds));
            if expired {
                assert!(matches!(result, Err(Error::State(_))));
            } else {
                result.unwrap();
            }
        }
    }

    #[test]
    fn cancellation_window() {
        let start = Instant::now();
        let ms = Duration::from_millis;
        let budget = Budget::new(Some(start + ms(50)));
        for (begin, first, timeouts, waits) in [
            (0, 50, 0, vec![50u128]),
            (0, 50, 1, vec![50, 10]),
            (0, 50, 3, vec![50, 10, 10, 1]),
            (0, 50, 4, vec![50, 10, 10, 1]),
            (0, 500, 3, vec![50, 10, 10, 1]),
            (500, 500, 0, vec![0]),
            (500, 500, 1, vec![0, 10]),
            (500, 500, 4, vec![0, 10, 10, 1]),
        ] {
            let mut times = [begin, first, first + 10, first + 199, first + 200].into_iter();
            let now = || start + ms(times.next().unwrap());
            let mut seen = Vec::new();
            let result = budget.wait_for_mutation("broker.lock", now, |wait, cancel| {
                assert_eq!(cancel, !seen.is_empty());
                seen.push(wait.as_millis());
                if seen.len() <= timeouts {
                    return Err(RecvTimeoutError::Timeout);
                }
                if begin >= 50 {
                    return Ok(Err(budget.expired("broker.lock")));
                }
                Ok(Ok(()))
            });
            assert_eq!(seen, waits);
            match timeouts {
                0 if begin == 0 => result.unwrap(),
                4 => {
                    let message = "broker.lock: file operation did not stop";
                    assert!(matches!(result, Err(Error::State(s)) if s == message));
                }
                _ => assert!(matches!(result, Err(Error::Busy))),
            }
        }
    }

    #[test]
    fn open_results() {
        for (code, reader, result) in [
            (0, false, Open::Ready),
            (0x108, false, Open::CloseAndRetry),
            (0x108, true, Open::CloseAndRetry),
            (0x103, false, Open::Failed),
            (STATUS_DELETE_PENDING, true, Open::Missing),
            (STATUS_DELETE_PENDING, false, Open::Failed),
            (STATUS_SHARING_VIOLATION, false, Open::Retry),
            (STATUS_SHARING_VIOLATION, true, Open::Retry),
            (-1, true, Open::Failed),
        ] {
            assert_eq!(open(code, reader), result);
        }
        for code in [5, 32, 80, 183] {
            let error = io::Error::from_raw_os_error(code);
            assert_eq!(retry_mutation(&error), code == 32);
        }
        assert!(!retry_mutation(&io::Error::other("write failed")));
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
