use std::ffi::OsStr;
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::Path;
use std::ptr::null_mut;
use std::time::Instant;
use windows_sys::Win32::Foundation::{
    HANDLE, INVALID_HANDLE_VALUE, LocalFree, WAIT_FAILED, WAIT_TIMEOUT,
};
use windows_sys::Win32::Security::Authorization::{
    ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows_sys::Win32::Security::SECURITY_ATTRIBUTES;
use windows_sys::Win32::Storage::FileSystem::CreateDirectoryW;
use windows_sys::Win32::System::Threading::{SetEvent, WaitForMultipleObjects};

pub type Result<T = ()> = std::result::Result<T, Box<dyn std::error::Error>>;

pub fn wide(text: impl AsRef<OsStr>) -> Vec<u16> {
    text.as_ref().encode_wide().chain([0]).collect()
}

pub fn ok(value: i32) -> io::Result<()> {
    if value == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

/// # Safety
/// Pass a newly acquired, exclusively owned handle or a failure sentinel.
pub unsafe fn owned(raw: HANDLE) -> io::Result<OwnedHandle> {
    if raw.is_null() || raw == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: The caller transfers ownership of a newly acquired handle.
    Ok(unsafe { OwnedHandle::from_raw_handle(raw) })
}

pub struct Security(pub SECURITY_ATTRIBUTES);

impl Security {
    pub fn new(sddl: &str) -> io::Result<Self> {
        let mut sd = null_mut();
        // SAFETY: The terminated string lives through conversion and sd receives a LocalAlloc block.
        unsafe {
            ok(ConvertStringSecurityDescriptorToSecurityDescriptorW(
                wide(sddl).as_ptr(),
                SDDL_REVISION_1,
                &mut sd,
                null_mut(),
            ))?;
        }
        Ok(Self(SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: sd,
            bInheritHandle: 0,
        }))
    }

    pub fn mkdir(&self, path: &Path) -> io::Result<()> {
        // SAFETY: The name is terminated and the attributes own the live descriptor.
        unsafe { ok(CreateDirectoryW(wide(path).as_ptr(), &self.0)) }
    }
}

impl Drop for Security {
    fn drop(&mut self) {
        // SAFETY: This is the unique allocation returned by the SDDL converter.
        unsafe { LocalFree(self.0.lpSecurityDescriptor) };
    }
}

pub fn signal(event: &OwnedHandle) -> io::Result<()> {
    // SAFETY: The event is borrowed through SetEvent.
    unsafe { ok(SetEvent(event.as_raw_handle())) }
}

pub fn wait(handles: &[HANDLE], until: Instant) -> io::Result<usize> {
    let remaining = until.saturating_duration_since(Instant::now());
    let ms = remaining.as_millis().min(u128::from(u32::MAX - 1)) as u32;
    // SAFETY: All entries are borrowed for this wait and the count matches the slice.
    match unsafe { WaitForMultipleObjects(handles.len() as u32, handles.as_ptr(), 0, ms) } {
        WAIT_FAILED => Err(io::Error::last_os_error()),
        WAIT_TIMEOUT => Err(io::ErrorKind::TimedOut.into()),
        index => Ok(index as usize),
    }
}

pub struct Log {
    file: std::fs::File,
    checks: usize,
}

fn field(text: impl ToString) -> String {
    text.to_string().replace(['\r', '\n', '\t'], " ")
}

impl Log {
    pub fn create(path: &Path) -> io::Result<Self> {
        Ok(Self {
            file: std::fs::File::create_new(path)?,
            checks: 0,
        })
    }

    pub fn line(&mut self, kind: &str, value: impl ToString) -> io::Result<()> {
        use std::io::Write;
        writeln!(self.file, "{kind}={}", field(value))
    }

    pub fn check(&mut self, name: &str, pass: bool, expected: impl ToString, got: impl ToString) {
        use std::io::Write;
        let status = if pass { "ok" } else { "bad" };
        let expected = field(expected);
        let got = field(got);
        writeln!(self.file, "check={name}\t{status}\t{expected}\t{got}").unwrap();
        self.checks += 1;
    }

    pub fn end(&mut self) -> io::Result<()> {
        self.line("end", self.checks)
    }
}

pub fn outcome<T, E: std::fmt::Debug + std::fmt::Display>(
    result: &std::result::Result<T, E>,
) -> String {
    match result {
        Ok(_) => "Ok".into(),
        Err(e) => format!("{e:?} ({e})"),
    }
}
