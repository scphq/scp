use crate::{Error, Holder, parse_publication};
use std::fs::File;
use std::io::{self, Read, Seek};

pub(crate) fn read_record(mut file: &File, limit: u64) -> io::Result<Vec<u8>> {
    file.rewind()?;
    let mut bytes = Vec::new();
    file.take(limit).read_to_end(&mut bytes)?;
    if file.metadata()?.len() != bytes.len() as u64 {
        bytes.clear();
    }
    Ok(bytes)
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Gap {
    Record,
    Publication,
    Exited,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Discovery<T> {
    Nobody,
    Gap(Gap),
    Live(T),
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
    pub(crate) fn unchanged(
        &self,
        lock: Option<Snapshot>,
        publication: Option<Snapshot>,
    ) -> Result<bool, Error> {
        let (Some(lock), Some(publication)) = (lock, publication) else {
            return Ok(false);
        };
        if lock != self.lock || publication != self.publication {
            return Err(Error::Identity);
        }
        Ok(true)
    }
}

pub(crate) fn check_pid(expected: u32, observed: u32) -> Result<(), Error> {
    if expected == 0 || expected != observed {
        return Err(Error::Identity);
    }
    Ok(())
}

pub(crate) fn decide<T>(
    locked: Option<Snapshot>,
    published: Option<Snapshot>,
    lookup: impl FnOnce(u32) -> Result<Option<(u64, T)>, Error>,
) -> Result<Discovery<Verified<T>>, Error> {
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
    let Some((created, peer)) = lookup(holder.pid)? else {
        return Ok(Discovery::Gap(Gap::Exited));
    };
    if created != holder.created {
        return Err(Error::Identity);
    }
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
        assert!(
            live.unchanged(Some(lock.clone()), Some(publication.clone()))
                .unwrap()
        );
        assert!(!live.unchanged(None, Some(publication.clone())).unwrap());
        assert!(!live.unchanged(Some(lock.clone()), None).unwrap());
        let changes: [fn(&mut Snapshot); 3] =
            [|f| f.volume += 1, |f| f.id[15] += 1, |f| f.bytes[0] += 1];
        for change in changes {
            let mut other = lock.clone();
            change(&mut other);
            assert!(matches!(
                live.unchanged(Some(other), Some(publication.clone())),
                Err(Error::Identity)
            ));
            let mut other = publication.clone();
            change(&mut other);
            assert!(matches!(
                live.unchanged(Some(lock.clone()), Some(other)),
                Err(Error::Identity)
            ));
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
            let result = decide::<()>(record, publication, |_| Err(Error::Identity));
            assert_eq!(result.unwrap(), expected);
        }

        let check = |result| {
            decide(lock.clone(), published.clone(), |pid| {
                assert_eq!(pid, holder.pid);
                result
            })
        };
        assert_eq!(
            check(Ok(Some((456, ())))).unwrap(),
            Discovery::Live(Verified {
                holder,
                peer: (),
                lock: file(record.as_bytes()),
                publication: file(publication.as_bytes()),
            })
        );
        assert_eq!(check(Ok(None)).unwrap(), Discovery::Gap(Gap::Exited));
        assert!(matches!(check(Ok(Some((457, ())))), Err(Error::Identity)));
        assert!(matches!(check(Err(Error::Identity)), Err(Error::Identity)));
        assert!(matches!(
            check(Err(Error::PossiblyMixed)),
            Err(Error::PossiblyMixed)
        ));
        assert!(matches!(
            check(Err(Error::MixedElevation)),
            Err(Error::MixedElevation)
        ));
    }
}
