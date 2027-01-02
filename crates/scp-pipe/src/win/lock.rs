use super::discovery::{self, Discovery, file_error};
use super::{last_error, state_error, token};
use crate::discovery::{FileError, Snapshot};
use crate::path::PUBLICATION;
use crate::publication::{self, Look};
use crate::status::{Budget, retry_mutation};
use crate::{Error, FileOptions, Holder, PrivateDir, RunId, encode_publication, parse_publication};
use std::fs::File;
use std::io::{self, Seek, Write};
use std::os::windows::io::AsRawHandle;
use std::ptr::null_mut;
use std::sync::mpsc;
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::{ERROR_LOCK_VIOLATION, STATUS_SUCCESS};
use windows_sys::Win32::Security::Cryptography::{
    BCRYPT_USE_SYSTEM_PREFERRED_RNG, BCryptGenRandom,
};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_DISPOSITION_FLAG_DELETE, FILE_DISPOSITION_FLAG_POSIX_SEMANTICS, FILE_DISPOSITION_INFO_EX,
    FileDispositionInfoEx, LOCKFILE_EXCLUSIVE_LOCK, LOCKFILE_FAIL_IMMEDIATELY, LockFileEx,
    MoveFileExW, SetFileInformationByHandle, UnlockFileEx,
};
use windows_sys::Win32::System::IO::{
    CancelSynchronousIo, OVERLAPPED, OVERLAPPED_0, OVERLAPPED_0_0,
};
use windows_sys::Win32::System::Threading::GetCurrentProcess;

pub(super) const LOCK: &str = "broker.lock";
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

    pub(super) fn wait_for(&mut self, budget: Budget, name: &str) -> Result<(), Error> {
        match self.wait(budget.end) {
            Err(Error::Busy) => Err(budget.expired(name)),
            result => result,
        }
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
        code => Err(state_error(LOCK, "LockFileEx", code)),
    }
}

fn unlock(file: &File) -> Result<(), Error> {
    // SAFETY: The synchronous handle owns this one-byte range at the supplied offset.
    if unsafe { UnlockFileEx(file.as_raw_handle(), 0, 1, 0, &mut offset()) } == 0 {
        return Err(state_error(LOCK, "UnlockFileEx", last_error()));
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

struct Published {
    bytes: Vec<u8>,
    lost_since: Option<Instant>,
}

struct Inner {
    published: Mutex<Option<Published>>,
    exclusive: Mutex<Option<Arc<Exclusive>>>,
    active: Weak<Exclusive>,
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
    /// Try once even if the deadline has passed. Wait for contention only until the deadline.
    /// After taking the lock, cleanup and record initialization have until the later of
    /// the caller's deadline and two seconds from lock acquisition.
    pub fn acquire(dir: &PrivateDir, deadline: Instant) -> Result<Acquired, Error> {
        Self::acquire_with(dir, deadline, || Ok(RunId::from_bytes(random_bytes()?)))
    }

    pub(super) fn acquire_with(
        dir: &PrivateDir,
        deadline: Instant,
        run: impl FnOnce() -> Result<RunId, Error>,
    ) -> Result<Acquired, Error> {
        let budget = Budget::new(Some(deadline));
        let mut retry = Backoff::new();
        let mut failed = None;
        loop {
            dir.check()?;
            let file = File::from(dir.open_with(LOCK, FileOptions::OpenOrCreate, budget)?);
            if try_lock(&file, LOCKFILE_EXCLUSIVE_LOCK)? {
                let start_budget = budget.for_start(Instant::now());
                return Self::start(dir, Arc::new(Exclusive(file)), run, start_budget)
                    .map(Acquired::Ours);
            }
            if let Discovery::Live(live) = discovery::discover(dir, budget, &mut failed)? {
                return Ok(Acquired::Held(live.verified.holder));
            }
            retry.wait(deadline)?;
        }
    }

    fn start(
        dir: &PrivateDir,
        lock: Arc<Exclusive>,
        run: impl FnOnce() -> Result<RunId, Error>,
        budget: Budget,
    ) -> Result<Self, Error> {
        #[cfg(feature = "fixtures")]
        step(Step::Locked);
        dir.check()?;
        remove(dir, &lock, PUBLICATION, None, budget)?;
        remove(dir, &lock, TEMP, None, budget)?;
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
        let record = discovery::snapshot(LOCK, &lock.0, bytes.clone())?;
        mutate(dir, &lock, LOCK, budget, move |lock| {
            write_record(&lock.0, &bytes)
        })?;
        #[cfg(feature = "fixtures")]
        step(Step::RecordWritten);
        let ours = Self(Arc::new(Inner {
            record,
            published: Mutex::new(None),
            active: Arc::downgrade(&lock),
            exclusive: Mutex::new(Some(lock)),
            dir: dir.clone(),
            run,
        }));
        ours.check_with(budget)?;
        Ok(ours)
    }

    pub fn run(&self) -> &RunId {
        &self.0.run
    }

    #[cfg(feature = "fixtures")]
    pub(super) fn release_byte(&self) -> Result<(), Error> {
        unlock(&self.0.active.upgrade().ok_or(Error::Identity)?.0)
    }

    pub(super) fn claim(&self) -> Result<Arc<Exclusive>, Error> {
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
        self.check_with(Budget::new(None))
    }

    pub(super) fn check_with(&self, budget: Budget) -> Result<(), Error> {
        self.check_at(budget, Look::Active)
    }

    pub(super) fn check_idle(&self) -> Result<(), Error> {
        self.check_at(Budget::new(None), Look::Idle)
    }

    fn check_at(&self, budget: Budget, look: Look) -> Result<(), Error> {
        self.check_record(budget)?;
        let mut published = self.0.published.lock().map_err(|_| Error::Identity)?;
        if let Some(current) = published.as_mut() {
            let seen = self.dir().observe_publication(&current.bytes);
            current.lost_since =
                publication::check(current.lost_since, seen, look, Instant::now())?;
        }
        Ok(())
    }

    pub(super) fn check_record(&self, budget: Budget) -> Result<(), Error> {
        if discovery::locked(self.dir(), budget)?.as_ref() != Some(&self.0.record) {
            return Err(Error::Identity);
        }
        Ok(())
    }

    pub(super) fn publish(&self) -> Result<(), Error> {
        let budget = Budget::publish(Instant::now());
        self.check_with(budget)?;
        let dir = self.dir();
        let mut file = File::from(dir.open_with(TEMP, FileOptions::CreateNew, budget)?);
        #[cfg(feature = "fixtures")]
        step(Step::TempCreated);
        let bytes = encode_publication(self.run()).into_bytes();
        let expected = discovery::snapshot(TEMP, &file, bytes.clone())?;
        let lock = self.0.active.upgrade().ok_or(Error::Identity)?;
        mutate(dir, &lock, TEMP, budget, move |_| {
            file.rewind().map_err(|e| ("SetFilePointerEx", e))?;
            file.write_all(&bytes).map_err(|e| ("NtWriteFile", e))?;
            file.sync_all().map_err(|e| ("FlushFileBuffers", e))
        })?;
        #[cfg(feature = "fixtures")]
        step(Step::TempWritten);
        rename(dir, &lock, budget)?;
        #[cfg(feature = "fixtures")]
        step(Step::Renamed);
        self.check_with(budget)?;
        if discovery::publication(dir, budget)?.as_ref() != Some(&expected) {
            return Err(Error::Identity);
        }
        budget.check(PUBLICATION, Instant::now())?;
        *self.0.published.lock().map_err(|_| Error::Identity)? = Some(Published {
            bytes: expected.bytes,
            lost_since: None,
        });
        Ok(())
    }

    pub(super) fn withdraw(&self) -> Result<(), Error> {
        *self.0.published.lock().map_err(|_| Error::Identity)? = None;
        self.dir().check()?;
        let lock = self.0.active.upgrade().ok_or(Error::Identity)?;
        remove(
            self.dir(),
            &lock,
            PUBLICATION,
            Some(self.run()),
            Budget::new(None),
        )?;
        #[cfg(feature = "fixtures")]
        step(Step::Withdrawn);
        Ok(())
    }
}

fn write_record(mut file: &File, bytes: &[u8]) -> Result<(), FileError> {
    let len = bytes.len() as u64;
    file.rewind().map_err(|e| ("SetFilePointerEx", e))?;
    #[cfg(feature = "fixtures")]
    let bytes = {
        let (first, rest) = bytes.split_at(bytes.len() / 2);
        file.write_all(first).map_err(|e| ("NtWriteFile", e))?;
        step(Step::HalfRecord);
        rest
    };
    file.write_all(bytes).map_err(|e| ("NtWriteFile", e))?;
    file.set_len(len)
        .map_err(|e| ("SetFileInformationByHandle", e))?;
    file.sync_all().map_err(|e| ("FlushFileBuffers", e))
}

// Cancellation can race a blocking call. The worker retains the directory,
// exclusive lock and operation even if the caller stops waiting.
fn mutate(
    dir: &PrivateDir,
    lock: &Arc<Exclusive>,
    name: &'static str,
    budget: Budget,
    mut operation: impl FnMut(&Exclusive) -> Result<(), FileError> + Send + 'static,
) -> Result<(), Error> {
    let dir = dir.clone();
    let lock = lock.clone();
    let (send, receive) = mpsc::channel();
    let worker = std::thread::Builder::new()
        .spawn(move || {
            let mut retry = Backoff::new();
            let result = (|| {
                loop {
                    dir.check()?;
                    budget.check(name, Instant::now())?;
                    match operation(&lock) {
                        Ok(()) => return Ok(()),
                        Err((_, error)) if retry_mutation(&error) => {
                            retry.wait_for(budget, name)?
                        }
                        Err(error) => return Err(file_error(name, error)),
                    }
                }
            })();
            drop(operation);
            drop(lock);
            let _ = send.send(result);
        })
        .map_err(|error| file_error(name, ("CreateThread", error)))?;
    budget.wait_for_mutation(name, Instant::now, |wait, cancel| {
        if cancel {
            // SAFETY: The join handle owns this dedicated thread handle throughout cancellation.
            unsafe { CancelSynchronousIo(worker.as_raw_handle()) };
        }
        receive.recv_timeout(wait)
    })
}

fn file_result(call: &'static str, ok: i32) -> Result<(), FileError> {
    if ok == 0 {
        return Err((call, io::Error::last_os_error()));
    }
    Ok(())
}

fn remove(
    dir: &PrivateDir,
    lock: &Arc<Exclusive>,
    name: &'static str,
    run: Option<&RunId>,
    budget: Budget,
) -> Result<(), Error> {
    let file = match dir.open_with(name, FileOptions::Remove, budget) {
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
    mutate(dir, lock, name, budget, move |_| {
        // SAFETY: The judged DELETE handle stays live and the buffer matches FileDispositionInfoEx.
        let ok = unsafe {
            SetFileInformationByHandle(
                file.as_raw_handle(),
                FileDispositionInfoEx,
                (&raw const disposition).cast(),
                size_of::<FILE_DISPOSITION_INFO_EX>() as u32,
            )
        };
        file_result("SetFileInformationByHandle", ok)
    })
}

fn rename(dir: &PrivateDir, lock: &Arc<Exclusive>, budget: Budget) -> Result<(), Error> {
    let base = std::str::from_utf8(dir.bytes()).map_err(|_| Error::Identity)?;
    let path = |name| {
        format!("{base}\\{name}\0")
            .encode_utf16()
            .collect::<Vec<_>>()
    };
    let from = path(TEMP);
    let to = path(PUBLICATION);
    mutate(dir, lock, PUBLICATION, budget, move |_| {
        // SAFETY: Both paths are NUL-terminated UTF-16 and live throughout the call.
        let ok = unsafe { MoveFileExW(from.as_ptr(), to.as_ptr(), 0) };
        file_result("MoveFileExW", ok)
    })
}
