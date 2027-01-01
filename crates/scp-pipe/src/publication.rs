use crate::Error;
use std::io::{self, Read};
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Observation {
    Ours,
    Lost,
    Unknown,
}

pub(crate) fn observe<F: Read>(
    expected: &[u8],
    opened: Result<F, Error>,
    mut length: impl FnMut(&F) -> io::Result<u64>,
) -> Observation {
    let mut file = match opened {
        Ok(file) => file,
        Err(Error::NotRunning) => return Observation::Lost,
        Err(_) => return Observation::Unknown,
    };
    // One bounded read. A prefix is never evidence of loss.
    let mut buffer = [0; 4096];
    let Ok(before) = length(&file) else {
        return Observation::Unknown;
    };
    let Ok(n) = file.read(&mut buffer) else {
        return Observation::Unknown;
    };
    if n > buffer.len() || before != n as u64 || length(&file).ok() != Some(before) {
        Observation::Unknown
    } else if &buffer[..n] == expected {
        Observation::Ours
    } else {
        Observation::Lost
    }
}

pub(crate) fn check(
    first: Option<Instant>,
    seen: Observation,
    now: Instant,
) -> Result<Option<Instant>, Error> {
    match seen {
        Observation::Ours => Ok(None),
        Observation::Unknown => Ok(first),
        Observation::Lost => {
            let since = first.unwrap_or(now);
            if now.saturating_duration_since(since) >= Duration::from_secs(1) {
                Err(Error::Identity)
            } else {
                Ok(Some(since))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::Observation::*;
    use super::*;

    #[test]
    fn only_a_complete_read_counts() {
        for (bytes, before, after, seen) in [
            ("run", 3, 3, Ours),
            ("new", 3, 3, Lost),
            ("", 0, 0, Lost),
            ("other", 5, 5, Lost),
            ("ru", 3, 3, Unknown),
            ("ru", 3, 2, Unknown),
            ("run", 3, 4, Unknown),
        ] {
            let mut lengths = [before, after].into_iter();
            let got = observe(b"run", Ok(bytes.as_bytes()), |_| {
                Ok(lengths.next().unwrap())
            });
            assert_eq!(got, seen);
        }
        let failed = observe(b"run", Ok(io::empty()), |_| {
            Err(io::ErrorKind::WouldBlock.into())
        });
        assert_eq!(failed, Unknown);
        assert_eq!(observe(b"run", Ok(io::repeat(0)), |_| Ok(8192)), Unknown);
    }

    #[test]
    fn a_read_conflict_is_inconclusive() {
        struct Locked;

        impl Read for Locked {
            fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
                Err(io::ErrorKind::WouldBlock.into())
            }
        }

        assert_eq!(observe(b"run", Ok(Locked), |_| Ok(3)), Unknown);
    }

    #[test]
    fn only_a_missing_name_is_loss_on_open() {
        for (error, seen) in [
            (Error::NotRunning, Lost),
            (Error::Busy, Unknown),
            (Error::Identity, Unknown),
            (Error::State("pending deletion".into()), Unknown),
            (Error::State("expected one file link".into()), Unknown),
            (Error::State("invalid owner grant".into()), Unknown),
            (Error::Io(io::ErrorKind::PermissionDenied.into()), Unknown),
            (Error::Io(io::ErrorKind::TimedOut.into()), Unknown),
        ] {
            let opened: Result<io::Empty, _> = Err(error);
            assert_eq!(observe(b"run", opened, |_| Ok(0)), seen);
        }
    }

    #[test]
    fn loss_requires_time_and_confirmation() {
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let mut mark = None;
        for (ms, seen, first) in [
            (0, Unknown, None),
            (5000, Unknown, None),
            (5000, Lost, Some(5000)),
            (5000, Lost, Some(5000)),
            (5999, Lost, Some(5000)),
            (6000, Ours, None),
            (6000, Lost, Some(6000)),
            (6999, Unknown, Some(6000)),
            (7000, Unknown, Some(6000)),
            (9000, Unknown, Some(6000)),
        ] {
            mark = check(mark, seen, at(ms)).unwrap();
            assert_eq!(mark, first.map(at));
        }
        assert!(matches!(check(mark, Lost, at(9000)), Err(Error::Identity)));
        assert!(matches!(
            check(Some(start), Lost, at(1000)),
            Err(Error::Identity)
        ));
    }
}
