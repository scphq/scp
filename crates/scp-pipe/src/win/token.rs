use super::{Handle, last_error, state, state_error};
use crate::Error;
use crate::discovery::{validate_peer, while_alive};
use crate::identity::{Identity, integrity};
use std::ffi::OsString;
use std::os::windows::ffi::OsStringExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle};
use std::ptr::null_mut;
use windows_sys::Win32::Foundation::{
    ERROR_ACCESS_DENIED, ERROR_INVALID_PARAMETER, FILETIME, HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use windows_sys::Win32::Security::{
    GetTokenInformation, SECURITY_MAX_SID_SIZE, SID_AND_ATTRIBUTES, TOKEN_INFORMATION_CLASS,
    TOKEN_QUERY, TokenElevation, TokenIntegrityLevel, TokenIsAppContainer, TokenUser,
};
use windows_sys::Win32::Storage::FileSystem::SYNCHRONIZE;
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, GetProcessTimes, OpenProcess, OpenProcessToken,
    PROCESS_QUERY_LIMITED_INFORMATION, WaitForSingleObject,
};
use windows_sys::Win32::UI::Shell::GetUserProfileDirectoryW;

fn failure(code: u32) -> Error {
    if code == ERROR_ACCESS_DENIED {
        Error::PossiblyMixed
    } else {
        Error::Identity
    }
}

fn open(process: HANDLE) -> Result<Handle, Error> {
    let mut raw = null_mut();
    // SAFETY: The process is live or a pseudo-handle and raw receives a new token handle.
    if unsafe { OpenProcessToken(process, TOKEN_QUERY, &mut raw) } == 0 {
        return Err(failure(last_error()));
    }
    // SAFETY: Successful OpenProcessToken transfers sole ownership to us.
    Ok(unsafe { Handle::from_raw_handle(raw) })
}

#[repr(C)]
struct SidInfo {
    entry: SID_AND_ATTRIBUTES,
    storage: [u8; SECURITY_MAX_SID_SIZE as usize],
}

fn sid(token: &Handle, class: TOKEN_INFORMATION_CLASS) -> Result<Vec<u8>, Error> {
    let mut info = SidInfo {
        entry: SID_AND_ATTRIBUTES::default(),
        storage: [0; SECURITY_MAX_SID_SIZE as usize],
    };
    let mut len = 0;
    // SAFETY: Both TOKEN_USER and TOKEN_MANDATORY_LABEL begin with SID_AND_ATTRIBUTES.
    let ok = unsafe {
        GetTokenInformation(
            token.as_raw_handle(),
            class,
            (&raw mut info).cast(),
            size_of::<SidInfo>() as u32,
            &mut len,
        )
    };
    if ok == 0 {
        return Err(failure(last_error()));
    }
    let start = info
        .entry
        .Sid
        .addr()
        .checked_sub(info.storage.as_ptr().addr())
        .ok_or(Error::Identity)?;
    let bytes = info.storage.get(start..).ok_or(Error::Identity)?;
    let size = 8 + 4 * usize::from(*bytes.get(1).ok_or(Error::Identity)?);
    if size_of::<SID_AND_ATTRIBUTES>() + start + size > len as usize {
        return Err(Error::Identity);
    }
    Ok(bytes.get(..size).ok_or(Error::Identity)?.to_vec())
}

fn flag(token: &Handle, class: TOKEN_INFORMATION_CLASS) -> Result<bool, Error> {
    let mut value = 0u32;
    let mut len = 0;
    // SAFETY: TokenElevation and TokenIsAppContainer each return a single DWORD.
    let ok = unsafe {
        GetTokenInformation(
            token.as_raw_handle(),
            class,
            (&raw mut value).cast(),
            size_of::<u32>() as u32,
            &mut len,
        )
    };
    if ok == 0 {
        return Err(failure(last_error()));
    }
    if len != size_of::<u32>() as u32 {
        return Err(Error::Identity);
    }
    Ok(value != 0)
}

fn identity(token: &Handle, own: Option<&Identity>) -> Result<Identity, Error> {
    let id = Identity {
        sid: sid(token, TokenUser)?,
        integrity: integrity(&sid(token, TokenIntegrityLevel)?)?,
        elevated: flag(token, TokenElevation)?,
        app_container: flag(token, TokenIsAppContainer)?,
    };
    id.check(own)?;
    Ok(id)
}

pub(super) fn own() -> Result<(Identity, Handle), Error> {
    // SAFETY: GetCurrentProcess returns a borrowed pseudo-handle.
    let token = open(unsafe { GetCurrentProcess() })?;
    Ok((identity(&token, None)?, token))
}

pub(super) fn profile(token: &Handle) -> Result<OsString, Error> {
    let mut path = vec![0u16; 32768];
    let mut len = path.len() as u32;
    // SAFETY: len is the writable capacity in UTF-16 units and the token is borrowed.
    let ok =
        unsafe { GetUserProfileDirectoryW(token.as_raw_handle(), path.as_mut_ptr(), &mut len) };
    if ok == 0 {
        return Err(state_error(
            "profile",
            "GetUserProfileDirectoryW",
            last_error(),
        ));
    }
    let path = path
        .get(..len as usize)
        .and_then(|path| path.strip_suffix(&[0]))
        .filter(|path| !path.is_empty())
        .ok_or_else(|| state("profile", "invalid path"))?;
    Ok(OsString::from_wide(path))
}

pub(super) fn creation_time(process: HANDLE) -> Result<u64, Error> {
    let [mut created, mut exit, mut kernel, mut user] = [FILETIME::default(); 4];
    // SAFETY: Each output points to a separate writable FILETIME.
    if unsafe { GetProcessTimes(process, &mut created, &mut exit, &mut kernel, &mut user) } == 0 {
        return Err(failure(last_error()));
    }
    Ok((u64::from(created.dwHighDateTime) << 32) | u64::from(created.dwLowDateTime))
}

pub struct Peer {
    process: Handle,
    pub pid: u32,
    pub created: u64,
}

fn alive(process: &Handle) -> Result<bool, Error> {
    // SAFETY: The process handle remains open throughout the wait.
    match unsafe { WaitForSingleObject(process.as_raw_handle(), 0) } {
        WAIT_TIMEOUT => Ok(true),
        WAIT_OBJECT_0 => Ok(false),
        _ => Err(failure(last_error())),
    }
}

impl Peer {
    pub fn alive(&self) -> Result<bool, Error> {
        alive(&self.process)
    }
}

pub fn peer(pid: u32, own: &Identity) -> Result<Option<Peer>, Error> {
    lookup(pid, own, None)
}

pub(super) fn lookup(
    pid: u32,
    own: &Identity,
    expected: Option<u64>,
) -> Result<Option<Peer>, Error> {
    if pid == 0 {
        return Err(Error::Identity);
    }
    let access = PROCESS_QUERY_LIMITED_INFORMATION | SYNCHRONIZE;
    // SAFETY: OpenProcess takes only values and returns a new non-inheritable handle.
    let raw = unsafe { OpenProcess(access, 0, pid) };
    if raw.is_null() {
        return match last_error() {
            ERROR_INVALID_PARAMETER => Ok(None),
            code => Err(failure(code)),
        };
    }
    // SAFETY: A non-null OpenProcess result is exclusively owned.
    let process = unsafe { Handle::from_raw_handle(raw) };
    let time = creation_time(process.as_raw_handle());
    let Some(created) = while_alive(time, alive(&process)?)? else {
        return Ok(None);
    };
    let peer = Peer {
        pid,
        created,
        process,
    };
    validate_peer(expected, peer.created, || {
        let checked =
            open(peer.process.as_raw_handle()).and_then(|token| identity(&token, Some(own)));
        let alive = peer.alive()?;
        while_alive(checked.map(|_| peer), alive)
    })
}
