use super::discovery::{self, Discovery, file_error};
use super::{last_error, state_error, token};
use crate::discovery::Snapshot;
use crate::{Error, FileOptions, Holder, PrivateDir, RunId, encode_publication, parse_publication};
use std::fs::File;
use std::io::{Seek, Write};
use std::os::windows::io::AsRawHandle;
use std::ptr::null_mut;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::{
    ERROR_LOCK_VIOLATION, ERROR_SHARING_VIOLATION, STATUS_SUCCESS,
};
use windows_sys::Win32::Security::Cryptography::{
    BCRYPT_USE_SYSTEM_PREFERRED_RNG, BCryptGenRandom,
};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_DISPOSITION_FLAG_DELETE, FILE_DISPOSITION_FLAG_POSIX_SEMANTICS, FILE_DISPOSITION_INFO_EX,
    FileDispositionInfoEx, LOCKFILE_EXCLUSIVE_LOCK, LOCKFILE_FAIL_IMMEDIATELY, LockFileEx,
    MoveFileExW, SetFileInformationByHandle, UnlockFileEx,
};
use windows_sys::Win32::System::IO::{OVERLAPPED, OVERLAPPED_0, OVERLAPPED_0_0};
use windows_sys::Win32::System::Threading::GetCurrentProcess;

pub(super) const LOCK: &str = "broker.lock";
pub(super) const PUBLICATION: &str = "broker.pipe";
const TEMP: &str = "broker.pipe.tmp";

#[cfg(feature = "fixtures")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    Locked,
    StaleRemoved,
    HalfRecord,
    RecordWritten,
    TempCreated,
    TempWritten,
    Renamed,
    Withdrawn,
}

#[cfg(feature = "fixtures")]
static HOOK: std::sync::OnceLock<fn(Step)> = std::sync::OnceLock::new();

#[cfg(feature = "fixtures")]
/// Install one process-wide callback for crash tests.
pub fn set_step_hook(hook: fn(Step)) -> bool {
    HOOK.set(hook).is_ok()
}

#[cfg(feature = "fixtures")]
fn step(at: Step) {
    if let Some(hook) = HOOK.get() {
        hook(at);
    }
}

fn random_bytes() -> Result<[u8; 16], Error> {
    let mut bytes = [0; 16];
    // SAFETY: The system RNG requires a null algorithm and bytes has 16 writable bytes.
    let status = unsafe {
        BCryptGenRandom(
            null_mut(),
            bytes.as_mut_ptr(),
            16,
            BCRYPT_USE_SYSTEM_PREFERRED_RNG,
        )
    };
    if status != STATUS_SUCCESS {
        return Err(Error::Identity);
    }
    Ok(bytes)
}

pub(super) struct Backoff(u64);

impl Backoff {
    pub(super) fn new() -> Self {
        Self(5)
    }

    pub(super) fn wait(&mut self, deadline: Instant) -> Result<(), Error> {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(Error::Busy);
        }
        let jitter = u64::from(random_bytes()?[0] % 4);
        std::thread::sleep(remaining.min(Duration::from_millis(self.0 + jitter)));
        self.0 = (self.0 * 2).min(97);
        if Instant::now() >= deadline {
            return Err(Error::Busy);
        }
        Ok(())
    }
}

fn offset() -> OVERLAPPED {
    OVERLAPPED {
        Anonymous: OVERLAPPED_0 {
            Anonymous: OVERLAPPED_0_0 {
                Offset: 128,
                OffsetHigh: 0,
            },
        },
        ..OVERLAPPED::default()
    }
}

fn try_lock(file: &File, flags: u32) -> Result<bool, Error> {
    let flags = flags | LOCKFILE_FAIL_IMMEDIATELY;
    // SAFETY: The file is synchronous, so the offset lives through completion.
    if unsafe { LockFileEx(file.as_raw_handle(), flags, 0, 1, 0, &mut offset()) } != 0 {
        return Ok(true);
    }
    match last_error() {
        ERROR_LOCK_VIOLATION => Ok(false),
        code => Err(state_error(LOCK, code)),
    }
}

fn unlock(file: &File) -> Result<(), Error> {
    // SAFETY: The synchronous handle owns this one-byte range at the supplied offset.
    if unsafe { UnlockFileEx(file.as_raw_handle(), 0, 1, 0, &mut offset()) } == 0 {
        return Err(state_error(LOCK, last_error()));
    }
    Ok(())
}

pub(super) fn probe(file: &File) -> Result<bool, Error> {
    if !try_lock(file, 0)? {
        return Ok(true);
    }
    unlock(file)?;
    Ok(false)
}

pub(super) struct Exclusive(File);

impl Drop for Exclusive {
    fn drop(&mut self) {
        let _ = unlock(&self.0);
    }
}

struct Inner {
    exclusive: Mutex<Option<Exclusive>>,
    dir: PrivateDir,
    record: Snapshot,
    run: RunId,
}

#[derive(Clone)]
pub struct RunLock(Arc<Inner>);

pub enum Acquired {
    Ours(RunLock),
    Held(Holder),
}

impl RunLock {
    pub fn acquire(dir: &PrivateDir, deadline: Instant) -> Result<Acquired, Error> {
        Self::acquire_with(dir, deadline, || Ok(RunId::from_bytes(random_bytes()?)))
    }

    pub(super) fn acquire_with(
        dir: &PrivateDir,
        deadline: Instant,
        run: impl FnOnce() -> Result<RunId, Error>,
    ) -> Result<Acquired, Error> {
        let mut retry = Backoff::new();
        loop {
            dir.check()?;
            let file = File::from(dir.open_file(LOCK, FileOptions::OpenOrCreate)?);
            if try_lock(&file, LOCKFILE_EXCLUSIVE_LOCK)? {
                return Self::start(dir, Exclusive(file), run).map(Acquired::Ours);
            }
            if let Discovery::Live(live) = discovery::discover(dir)? {
                return Ok(Acquired::Held(live.verified.holder));
            }
            retry.wait(deadline)?;
        }
    }

    fn start(
        dir: &PrivateDir,
        mut lock: Exclusive,
        run: impl FnOnce() -> Result<RunId, Error>,
    ) -> Result<Self, Error> {
        #[cfg(feature = "fixtures")]
        step(Step::Locked);
        dir.check()?;
        remove(dir, PUBLICATION, None)?;
        remove(dir, TEMP, None)?;
        #[cfg(feature = "fixtures")]
        step(Step::StaleRemoved);
        let run = run()?;
        // SAFETY: The current process pseudo-handle is valid for this query.
        let created = token::creation_time(unsafe { GetCurrentProcess() })?;
        let holder = Holder {
            pid: std::process::id(),
            created,
            run,
        };
        if holder.pid == 0 || created == 0 {
            return Err(Error::Identity);
        }
        let bytes = holder.encode().into_bytes();
        write_record(&mut lock.0, &bytes).map_err(|error| file_error(LOCK, error))?;
        #[cfg(feature = "fixtures")]
        step(Step::RecordWritten);
        let ours = Self(Arc::new(Inner {
            record: discovery::snapshot(LOCK, &lock.0, bytes)?,
            exclusive: Mutex::new(Some(lock)),
            dir: dir.clone(),
            run,
        }));
        ours.check()?;
        Ok(ours)
    }

    pub fn run(&self) -> &RunId {
        &self.0.run
    }

    pub(super) fn claim(&self) -> Result<Exclusive, Error> {
        self.0
            .exclusive
            .lock()
            .map_err(|_| Error::Identity)?
            .take()
            .ok_or(Error::InUse)
    }

    pub(super) fn dir(&self) -> &PrivateDir {
        &self.0.dir
    }

    pub(super) fn check(&self) -> Result<(), Error> {
        if discovery::locked(self.dir())?.as_ref() != Some(&self.0.record) {
            return Err(Error::Identity);
        }
        Ok(())
    }

    pub(super) fn publish(&self) -> Result<(), Error> {
        self.check()?;
        let dir = self.dir();
        let mut file = File::from(dir.create_file(TEMP)?);
        #[cfg(feature = "fixtures")]
        step(Step::TempCreated);
        let bytes = encode_publication(self.run()).into_bytes();
        file.write_all(&bytes)
            .and_then(|_| file.sync_all())
            .map_err(|error| file_error(TEMP, error))?;
        #[cfg(feature = "fixtures")]
        step(Step::TempWritten);
        let expected = discovery::snapshot(TEMP, &file, bytes)?;
        drop(file);
        rename(dir, Instant::now() + Duration::from_secs(1))?;
        #[cfg(feature = "fixtures")]
        step(Step::Renamed);
        self.check()?;
        if discovery::publication(dir)? != Some(expected) {
            return Err(Error::Identity);
        }
        Ok(())
    }

    pub(super) fn withdraw(&self) -> Result<(), Error> {
        self.dir().check()?;
        remove(self.dir(), PUBLICATION, Some(self.run()))?;
        #[cfg(feature = "fixtures")]
        step(Step::Withdrawn);
        Ok(())
    }
}

fn write_record(file: &mut File, bytes: &[u8]) -> std::io::Result<()> {
    let len = bytes.len() as u64;
    file.rewind()?;
    #[cfg(feature = "fixtures")]
    let bytes = {
        let (first, rest) = bytes.split_at(bytes.len() / 2);
        file.write_all(first)?;
        step(Step::HalfRecord);
        rest
    };
    file.write_all(bytes)?;
    file.set_len(len)?;
    file.sync_all()
}

fn remove(dir: &PrivateDir, name: &str, run: Option<&RunId>) -> Result<(), Error> {
    let file = match dir.open_file(name, FileOptions::Remove) {
        Ok(file) => File::from(file),
        Err(Error::NotRunning) => return Ok(()),
        Err(error) => return Err(error),
    };
    if let Some(run) = run
        && parse_publication(&discovery::read(name, &file)?) != Ok(*run)
    {
        return Ok(());
    }
    let disposition = FILE_DISPOSITION_INFO_EX {
        Flags: FILE_DISPOSITION_FLAG_DELETE | FILE_DISPOSITION_FLAG_POSIX_SEMANTICS,
    };
    // SAFETY: The judged DELETE handle stays live and the buffer matches FileDispositionInfoEx.
    let ok = unsafe {
        SetFileInformationByHandle(
            file.as_raw_handle(),
            FileDispositionInfoEx,
            (&raw const disposition).cast(),
            size_of::<FILE_DISPOSITION_INFO_EX>() as u32,
        )
    };
    if ok == 0 {
        return Err(state_error(name, last_error()));
    }
    Ok(())
}

fn rename(dir: &PrivateDir, deadline: Instant) -> Result<(), Error> {
    let base = std::str::from_utf8(dir.bytes()).map_err(|_| Error::Identity)?;
    let path = |name| {
        format!("{base}\\{name}\0")
            .encode_utf16()
            .collect::<Vec<_>>()
    };
    let from = path(TEMP);
    let to = path(PUBLICATION);
    let mut retry = Backoff::new();
    loop {
        dir.check()?;
        // SAFETY: Both paths are NUL-terminated UTF-16 and live throughout the call.
        if unsafe { MoveFileExW(from.as_ptr(), to.as_ptr(), 0) } != 0 {
            return Ok(());
        }
        match last_error() {
            ERROR_SHARING_VIOLATION => retry.wait(deadline)?,
            code => return Err(state_error(PUBLICATION, code)),
        }
    }
}
