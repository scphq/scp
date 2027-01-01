use crate::Error;
use std::io::{self, Read};
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Observation {
    Ours,
    Lost,
    Unknown,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Look {
    Active,
    Idle,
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
    // A stable oversized file cannot be our publication.
    let mut buffer = [0; 4096];
    let Ok(before) = length(&file) else {
        return Observation::Unknown;
    };
    let Ok(n) = file.read(&mut buffer) else {
        return Observation::Unknown;
    };
    if n as u64 != before.min(buffer.len() as u64) || length(&file).ok() != Some(before) {
        Observation::Unknown
    } else if before == n as u64 && &buffer[..n] == expected {
        Observation::Ours
    } else {
        Observation::Lost
    }
}

pub(crate) fn check(
    first: Option<Instant>,
    seen: Observation,
    look: Look,
    now: Instant,
) -> Result<Option<Instant>, Error> {
    match seen {
        Observation::Ours => Ok(None),
        Observation::Unknown => Ok(first),
        Observation::Lost => {
            let since = first.unwrap_or(now);
            let elapsed = now.saturating_duration_since(since);
            if look == Look::Idle && elapsed >= Duration::from_secs(1) {
                Err(Error::Identity)
            } else {
                Ok(Some(since))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::Look::*;
    use super::Observation::*;
    use super::*;

    #[test]
    fn stable_reads() {
        let full = "x".repeat(4096);
        for (bytes, before, after, seen) in [
            ("run", 3, 3, Ours),
            ("new", 3, 3, Lost),
            ("", 0, 0, Lost),
            ("other", 5, 5, Lost),
            ("ru", 3, 3, Unknown),
            ("ru", 3, 2, Unknown),
            ("run", 3, 4, Unknown),
            (full.as_str(), 4096, 4096, Lost),
            (full.as_str(), 4097, 4097, Lost),
            (full.as_str(), 4097, 4098, Unknown),
            ("ru", 4097, 4097, Unknown),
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
        for (ms, seen, look, first) in [
            (0, Unknown, Idle, None),
            (5000, Unknown, Idle, None),
            (5000, Lost, Idle, Some(5000)),
            (5000, Lost, Active, Some(5000)),
            (5999, Lost, Idle, Some(5000)),
            (6000, Ours, Active, None),
            (6000, Lost, Active, Some(6000)),
            (60000, Lost, Active, Some(6000)),
            (60001, Ours, Idle, None),
            (61000, Lost, Idle, Some(61000)),
            (61999, Unknown, Active, Some(61000)),
            (62000, Unknown, Idle, Some(61000)),
            (64000, Unknown, Idle, Some(61000)),
        ] {
            mark = check(mark, seen, look, at(ms)).unwrap();
            assert_eq!(mark, first.map(at));
        }
        assert!(matches!(
            check(mark, Lost, Idle, at(64000)),
            Err(Error::Identity)
        ));
        assert!(matches!(
            check(Some(start), Lost, Idle, at(1000)),
            Err(Error::Identity)
        ));
    }
}
