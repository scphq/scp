use super::lock::{LOCK, probe};
use super::token::{self, Peer};
use super::{last_error, state, state_error};
pub(super) use crate::discovery::Discovery;
use crate::discovery::{Failure, FileError, Snapshot, Verified, decide, read_record};
use crate::path::PUBLICATION;
use crate::status::Budget;
use crate::{Error, FileOptions, PrivateDir};
use std::fs::File;
use std::os::windows::io::AsRawHandle;
use windows_sys::Win32::Storage::FileSystem::{
    FILE_ID_INFO, FileIdInfo, GetFileInformationByHandleEx,
};

pub(super) struct Live<'a> {
    dir: &'a PrivateDir,
    pub verified: Verified<Peer>,
}

pub(super) fn file_error(name: &str, (call, error): FileError) -> Error {
    match error.raw_os_error() {
        Some(code) => state_error(name, call, code as u32),
        None => state(name, &error.to_string()),
    }
}

pub(super) fn snapshot(name: &str, file: &File, bytes: Vec<u8>) -> Result<Snapshot, Error> {
    let mut info = FILE_ID_INFO::default();
    // SAFETY: The handle is borrowed and info has the size and alignment required for FileIdInfo.
    let ok = unsafe {
        GetFileInformationByHandleEx(
            file.as_raw_handle(),
            FileIdInfo,
            (&raw mut info).cast(),
            size_of::<FILE_ID_INFO>() as u32,
        )
    };
    if ok == 0 {
        return Err(state_error(
            name,
            "GetFileInformationByHandleEx",
            last_error(),
        ));
    }
    Ok(Snapshot {
        volume: info.VolumeSerialNumber,
        id: info.FileId.Identifier,
        bytes,
    })
}

pub(super) fn read(name: &str, file: &File) -> Result<Vec<u8>, Error> {
    let limit = if name == LOCK { 66 } else { 34 };
    read_record(file, limit).map_err(|error| file_error(name, error))
}

fn inspect(dir: &PrivateDir, name: &str, budget: Budget) -> Result<Option<Snapshot>, Error> {
    let file = match dir.open_with(name, FileOptions::Read, budget) {
        Ok(file) => File::from(file),
        Err(Error::NotRunning) => return Ok(None),
        Err(error) => return Err(error),
    };
    if name == LOCK && !probe(&file)? {
        return Ok(None);
    }
    snapshot(name, &file, read(name, &file)?).map(Some)
}

pub(super) fn locked(dir: &PrivateDir, budget: Budget) -> Result<Option<Snapshot>, Error> {
    dir.check()?;
    inspect(dir, LOCK, budget)
}

pub(super) fn publication(dir: &PrivateDir, budget: Budget) -> Result<Option<Snapshot>, Error> {
    inspect(dir, PUBLICATION, budget)
}

#[cfg(feature = "fixtures")]
static LOOKUP: std::sync::OnceLock<fn(u32)> = std::sync::OnceLock::new();

#[cfg(feature = "fixtures")]
pub fn set_lookup_hook(hook: fn(u32)) -> bool {
    LOOKUP.set(hook).is_ok()
}

pub(super) fn discover<'a>(
    dir: &'a PrivateDir,
    budget: Budget,
    failed: &mut Option<Failure>,
) -> Result<Discovery<Live<'a>>, Error> {
    let lock = locked(dir, budget)?;
    let publication = match lock {
        Some(_) => publication(dir, budget)?,
        None => None,
    };
    let result = decide(failed, lock, publication, |holder| {
        #[cfg(feature = "fixtures")]
        if let Some(hook) = LOOKUP.get() {
            hook(holder.pid);
        }
        token::lookup(holder.pid, &dir.identity, Some(holder.created))
    })?;
    Ok(match result {
        Discovery::Nobody => Discovery::Nobody,
        Discovery::Gap(why) => Discovery::Gap(why),
        Discovery::Live(verified) => Discovery::Live(Live { dir, verified }),
    })
}

pub(super) fn still_same(live: &Live<'_>, budget: Budget) -> Result<bool, Error> {
    let old = &live.verified;
    let lock = locked(live.dir, budget)?;
    if lock.as_ref() != Some(&old.lock) {
        return Ok(false);
    }
    Ok(old.unchanged(lock, publication(live.dir, budget)?))
}
