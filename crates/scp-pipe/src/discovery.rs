use crate::{Error, Holder, parse_publication};
use std::fs::File;
use std::io::{self, Read, Seek};
use std::mem::{Discriminant, discriminant};

pub(crate) type FileError = (&'static str, io::Error);

pub(crate) fn read_record(mut file: &File, limit: u64) -> Result<Vec<u8>, FileError> {
    file.rewind().map_err(|e| ("SetFilePointerEx", e))?;
    let mut bytes = Vec::new();
    file.take(limit)
        .read_to_end(&mut bytes)
        .map_err(|e| ("NtReadFile", e))?;
    let info = file
        .metadata()
        .map_err(|e| ("GetFileInformationByHandle", e))?;
    if info.len() != bytes.len() as u64 {
        bytes.clear();
    }
    Ok(bytes)
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Gap {
    Record,
    Publication,
    Exited,
    Lookup,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Discovery<T> {
    Nobody,
    Gap(Gap),
    Live(T),
}

impl<T> Discovery<T> {
    pub(crate) fn candidate(self) -> Result<Option<T>, Error> {
        match self {
            Self::Nobody => Err(Error::NotRunning),
            Self::Gap(_) => Ok(None),
            Self::Live(live) => Ok(Some(live)),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Snapshot {
    pub volume: u64,
    pub id: [u8; 16],
    pub bytes: Vec<u8>,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Verified<T> {
    pub holder: Holder,
    pub peer: T,
    pub lock: Snapshot,
    pub publication: Snapshot,
}

impl<T> Verified<T> {
    pub(crate) fn unchanged(&self, lock: Option<Snapshot>, publication: Option<Snapshot>) -> bool {
        lock.as_ref() == Some(&self.lock) && publication.as_ref() == Some(&self.publication)
    }

    pub(crate) fn after_open(
        &self,
        checked: Result<(), Error>,
        lookup: Result<Option<T>, Error>,
        mut recheck: impl FnMut() -> (Result<bool, Error>, Result<bool, Error>),
        failed: &mut Option<Failure>,
    ) -> Result<bool, Error> {
        let mut present = || match recheck() {
            (Ok(false) | Err(Error::NotRunning), _) | (_, Ok(false)) => Ok(false),
            (same, alive) => same.and(alive),
        };
        let current = present();
        if matches!(lookup, Ok(None)) {
            return Ok(false);
        }
        let stable = match current {
            Ok(false) => return Ok(false),
            Ok(true) => true,
            Err(error) => match present() {
                Ok(false) => return Ok(false),
                // A recovered recheck requires fresh discovery before using a pipe.
                Ok(true) => false,
                Err(_) => return checked.and(Err(error)),
            },
        };
        checked?;
        if let Err(error) = lookup {
            *failed = Some(Failure {
                lock: self.lock.clone(),
                publication: self.publication.clone(),
                kind: discriminant(&error),
            });
            return Ok(false);
        }
        Ok(stable)
    }
}

pub(crate) fn check_pid(expected: u32, observed: u32) -> Result<(), Error> {
    if expected == 0 || expected != observed {
        return Err(Error::Identity);
    }
    Ok(())
}

pub(crate) fn while_alive<T>(result: Result<T, Error>, alive: bool) -> Result<Option<T>, Error> {
    if alive { result.map(Some) } else { Ok(None) }
}

pub(crate) fn validate_peer<T>(
    expected: Option<u64>,
    created: u64,
    validate: impl FnOnce() -> Result<Option<T>, Error>,
) -> Result<Option<T>, Error> {
    if expected.is_some_and(|time| time != created) {
        return Ok(None);
    }
    validate()
}

#[derive(PartialEq, Eq)]
pub(crate) struct Failure {
    lock: Snapshot,
    publication: Snapshot,
    kind: Discriminant<Error>,
}

pub(crate) fn decide<T>(
    failed: &mut Option<Failure>,
    locked: Option<Snapshot>,
    published: Option<Snapshot>,
    lookup: impl FnOnce(Holder) -> Result<Option<T>, Error>,
) -> Result<Discovery<Verified<T>>, Error> {
    let previous = failed.take();
    let Some(lock) = locked else {
        return Ok(Discovery::Nobody);
    };
    let Ok(holder) = Holder::parse(&lock.bytes) else {
        return Ok(Discovery::Gap(Gap::Record));
    };
    let Some(publication) = published else {
        return Ok(Discovery::Gap(Gap::Publication));
    };
    if parse_publication(&publication.bytes) != Ok(holder.run) {
        return Ok(Discovery::Gap(Gap::Publication));
    }
    let peer = match lookup(holder) {
        Ok(Some(peer)) => peer,
        Ok(None) => return Ok(Discovery::Gap(Gap::Exited)),
        Err(error) => {
            let failure = Failure {
                lock,
                publication,
                kind: discriminant(&error),
            };
            if previous.as_ref() == Some(&failure) {
                return Err(error);
            }
            *failed = Some(failure);
            return Ok(Discovery::Gap(Gap::Lookup));
        }
    };
    Ok(Discovery::Live(Verified {
        holder,
        peer,
        lock,
        publication,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{RunId, encode_publication};

    #[test]
    fn server_must_match_a_positive_record_pid() {
        let cases = [(0, 0, false), (1, 0, false), (2, 1, false), (2, 2, true)];
        for (expected, observed, valid) in cases {
            assert_eq!(check_pid(expected, observed).is_ok(), valid);
        }
    }

    fn file(bytes: &[u8]) -> Snapshot {
        Snapshot {
            bytes: bytes.to_vec(),
            ..Snapshot::default()
        }
    }

    #[test]
    fn reject_oversize_without_reading_past_the_limit() {
        let mut file = File::open(concat!(env!("CARGO_MANIFEST_DIR"), "/Cargo.toml")).unwrap();
        for limit in [66, 34] {
            assert!(read_record(&file, limit).unwrap().is_empty());
            assert_eq!(file.stream_position().unwrap(), limit);
        }
        let size = file.metadata().unwrap().len();
        assert_eq!(read_record(&file, size).unwrap().len() as u64, size);
    }

    #[test]
    fn fresh_discovery_after_open() {
        for gap in [Gap::Record, Gap::Publication, Gap::Exited, Gap::Lookup] {
            assert_eq!(Discovery::Live(1).candidate().unwrap(), Some(1));
            assert_eq!(Discovery::<()>::Gap(gap).candidate().unwrap(), None);
            let nobody = Discovery::<()>::Nobody.candidate();
            assert!(matches!(nobody, Err(Error::NotRunning)));
        }
    }

    #[test]
    fn recheck_requires_both_identities_and_contents() {
        let holder = Holder {
            pid: 3,
            created: 4,
            run: RunId::from_bytes([7; 16]),
        };
        let lock = file(holder.encode().as_bytes());
        let publication = file(encode_publication(&holder.run).as_bytes());
        let live = Verified {
            holder,
            peer: (),
            lock: lock.clone(),
            publication: publication.clone(),
        };
        let next = Holder {
            run: RunId::from_bytes([8; 16]),
            ..holder
        };
        for (record, published, valid) in [
            (Some(lock.clone()), Some(publication.clone()), true),
            (None, Some(publication.clone()), false),
            (Some(lock.clone()), None, false),
            (None, None, false),
            (
                Some(file(next.encode().as_bytes())),
                Some(file(encode_publication(&next.run).as_bytes())),
                false,
            ),
        ] {
            let same = live.unchanged(record, published);
            for alive in [true, false] {
                let check = |server, lookup| {
                    live.after_open(server, lookup, || (Ok(same), Ok(alive)), &mut None)
                };
                assert_eq!(check(Ok(()), Ok(Some(()))).unwrap(), valid && alive);
                assert!(!check(Ok(()), Ok(None)).unwrap());
                for error in [Error::Identity, Error::State("pipe: wrong label".into())] {
                    let expected = error.to_string();
                    let result = check(Err(error), Ok(Some(())));
                    if valid && alive {
                        assert_eq!(result.unwrap_err().to_string(), expected);
                    } else {
                        assert!(!result.unwrap());
                    }
                }
            }
        }
        let wrong_pid = Err(Error::Identity);
        for (checked, same, alive, expected) in [
            (Ok(()), Ok(true), Ok(true), None),
            (Ok(()), Ok(true), Ok(false), None),
            (Ok(()), Ok(false), Ok(true), None),
            (Ok(()), Err(Error::Busy), Ok(true), Some(Error::Busy)),
            (Ok(()), Ok(true), Err(Error::Busy), Some(Error::Busy)),
            (Ok(()), Err(Error::Busy), Ok(false), None),
            (wrong_pid, Ok(true), Ok(true), Some(Error::Identity)),
            (Err(Error::Identity), Ok(false), Ok(true), None),
        ] {
            let mut reads = [(Err(Error::Busy), Ok(true)), (same, alive)].into_iter();
            let recheck = || reads.next().unwrap();
            let result = live.after_open(checked, Ok(Some(())), recheck, &mut None);
            assert!(reads.next().is_none());
            if let Some(error) = expected {
                assert_eq!(discriminant(&result.unwrap_err()), discriminant(&error));
            } else {
                assert!(!result.unwrap());
            }
        }
        let mut failed = None;
        let checked = live.after_open(
            Ok(()),
            Err(Error::PossiblyMixed),
            || (Ok(true), Ok(true)),
            &mut failed,
        );
        assert!(!checked.unwrap());
        let next = decide::<()>(
            &mut failed,
            Some(lock.clone()),
            Some(publication.clone()),
            |_| Err(Error::PossiblyMixed),
        );
        assert!(matches!(next, Err(Error::PossiblyMixed)));
        let changes: [fn(&mut Snapshot); 3] =
            [|f| f.volume += 1, |f| f.id[15] += 1, |f| f.bytes[0] += 1];
        for change in changes {
            let mut other = lock.clone();
            change(&mut other);
            assert!(!live.unchanged(Some(other), Some(publication.clone())));
            let mut other = publication.clone();
            change(&mut other);
            assert!(!live.unchanged(Some(lock.clone()), Some(other)));
        }
    }

    #[test]
    fn discovery_table() {
        let run = RunId::from_bytes([1; 16]);
        let holder = Holder {
            pid: 23,
            created: 456,
            run,
        };
        let record = holder.encode();
        let publication = encode_publication(&run);
        let lock = Some(file(record.as_bytes()));
        let published = Some(file(publication.as_bytes()));
        let wrong = encode_publication(&RunId::from_bytes([2; 16]));
        for (record, publication, expected) in [
            (None, None, Discovery::Nobody),
            (None, published.clone(), Discovery::Nobody),
            (Some(file(b"")), None, Discovery::Gap(Gap::Record)),
            (
                Some(file(&record.as_bytes()[..record.len() / 2])),
                published.clone(),
                Discovery::Gap(Gap::Record),
            ),
            (lock.clone(), None, Discovery::Gap(Gap::Publication)),
            (
                lock.clone(),
                Some(file(b"bad")),
                Discovery::Gap(Gap::Publication),
            ),
            (
                lock.clone(),
                Some(file(wrong.as_bytes())),
                Discovery::Gap(Gap::Publication),
            ),
        ] {
            let result = decide::<()>(&mut None, record, publication, |_| Err(Error::Identity));
            assert_eq!(result.unwrap(), expected);
        }

        let check = |created| {
            decide(&mut None, lock.clone(), published.clone(), |record| {
                assert_eq!(record, holder);
                validate_peer(Some(record.created), created, || Ok(Some(())))
            })
        };
        assert_eq!(
            check(456).unwrap(),
            Discovery::Live(Verified {
                holder,
                peer: (),
                lock: file(record.as_bytes()),
                publication: file(publication.as_bytes()),
            })
        );
        assert_eq!(check(457).unwrap(), Discovery::Gap(Gap::Exited));
        let cases = [(None, 1, true), (Some(1), 1, true), (Some(1), 2, false)];
        for (expected, created, called) in cases {
            let result = validate_peer::<()>(expected, created, || Err(Error::PossiblyMixed));
            assert_eq!(result.is_err(), called);
        }
    }

    #[test]
    fn lookup_confirmation() {
        let holder = Holder {
            pid: 23,
            created: 456,
            run: RunId::from_bytes([1; 16]),
        };
        let lock = file(holder.encode().as_bytes());
        let published = file(encode_publication(&holder.run).as_bytes());
        let errors: [fn() -> Error; 3] = [
            || Error::Identity,
            || Error::MixedElevation,
            || Error::PossiblyMixed,
        ];
        for (i, first) in errors.into_iter().enumerate() {
            let mut failed = None;
            let mut check = |result| {
                decide::<()>(
                    &mut failed,
                    Some(lock.clone()),
                    Some(published.clone()),
                    |_| result,
                )
            };
            assert_eq!(check(Err(first())).unwrap(), Discovery::Gap(Gap::Lookup));
            assert!(matches!(check(Ok(Some(()))), Ok(Discovery::Live(_))));
            for (j, second) in errors.into_iter().enumerate() {
                assert_eq!(check(Err(first())).unwrap(), Discovery::Gap(Gap::Lookup));
                if i != j {
                    assert_eq!(check(Err(second())).unwrap(), Discovery::Gap(Gap::Lookup));
                }
                let error = check(Err(second())).unwrap_err();
                assert_eq!(discriminant(&error), discriminant(&second()));
            }
        }
        for change in 0..6 {
            let mut failed = None;
            let mut check = |lock, published, result| {
                decide::<()>(&mut failed, Some(lock), Some(published), |_| result)
            };
            let first = check(lock.clone(), published.clone(), Err(Error::PossiblyMixed));
            assert_eq!(first.unwrap(), Discovery::Gap(Gap::Lookup));
            let mut record = lock.clone();
            let mut publication = published.clone();
            match change {
                1 => record.id[0] += 1,
                2 => record.volume += 1,
                3 => record.bytes[0] += 1,
                4 => publication.id[0] += 1,
                5 => publication.volume += 1,
                _ => {}
            }
            let second = check(record, publication, Err(Error::PossiblyMixed));
            if change == 0 {
                assert!(matches!(second, Err(Error::PossiblyMixed)));
            } else {
                assert_eq!(second.unwrap(), Discovery::Gap(Gap::Lookup));
            }
            let exited = check(lock.clone(), published.clone(), Ok(None));
            assert_eq!(exited.unwrap(), Discovery::Gap(Gap::Exited));
            let again = check(lock.clone(), published.clone(), Err(Error::Identity));
            assert_eq!(again.unwrap(), Discovery::Gap(Gap::Lookup));
        }
    }

    #[test]
    fn exit_during_validation() {
        for alive in [true, false] {
            assert_eq!(while_alive(Ok(3), alive).unwrap(), alive.then_some(3));
            for error in [
                Error::Identity,
                Error::PossiblyMixed,
                Error::MixedElevation,
                Error::State("pipe: wrong mandatory label".into()),
            ] {
                let expected = error.to_string();
                let result = while_alive::<()>(Err(error), alive);
                if alive {
                    assert_eq!(result.unwrap_err().to_string(), expected);
                } else {
                    assert_eq!(result.unwrap(), None);
                }
            }
        }
    }
}
