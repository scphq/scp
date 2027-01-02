use crate::common::{Result, ok, owned, wait, wide};
use crate::token;
use std::io;
use std::os::windows::io::{AsRawHandle, OwnedHandle};
use std::path::Path;
use std::ptr::{null, null_mut};
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::{
    GetLastError, LUID, SetLastError, WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use windows_sys::Win32::Security::{
    AdjustTokenPrivileges, LUID_AND_ATTRIBUTES, LookupAccountNameW, LookupPrivilegeValueW,
    SE_DEBUG_NAME, SE_PRIVILEGE_ENABLED, TOKEN_ADJUST_PRIVILEGES, TOKEN_PRIVILEGES,
};
use windows_sys::Win32::Storage::FileSystem::SYNCHRONIZE;
use windows_sys::Win32::System::RemoteDesktop::{
    WTS_CURRENT_SERVER_HANDLE, WTS_PROCESS_INFOW, WTSEnumerateProcessesW, WTSFreeMemory,
};
use windows_sys::Win32::System::Threading::{
    OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_TERMINATE, QueryFullProcessImageNameW,
    TerminateProcess, WaitForSingleObject,
};

pub fn account(name: &str) -> Result<String> {
    let name = wide(format!("{}\\{name}", std::env::var("COMPUTERNAME")?));
    let mut sid = [0u32; 32];
    let mut domain = [0; 512];
    let mut n = std::mem::size_of_val(&sid) as u32;
    let mut d = domain.len() as u32;
    let mut kind = 0;
    // SAFETY: The SID buffer is DWORD-aligned, with size in bytes and domain length in WCHARs.
    unsafe {
        ok(LookupAccountNameW(
            null(),
            name.as_ptr(),
            sid.as_mut_ptr().cast(),
            &mut n,
            domain.as_mut_ptr(),
            &mut d,
            &mut kind,
        ))?;
        Ok(token::sid_text(sid.as_mut_ptr().cast())?)
    }
}

pub fn debug_privilege() -> Result {
    let token = token::open(TOKEN_ADJUST_PRIVILEGES)?;
    let mut id = LUID::default();
    // SAFETY: The name is terminated and the single-entry privilege list stays live.
    unsafe {
        ok(LookupPrivilegeValueW(null(), SE_DEBUG_NAME, &mut id))?;
        let state = TOKEN_PRIVILEGES {
            PrivilegeCount: 1,
            Privileges: [LUID_AND_ATTRIBUTES {
                Luid: id,
                Attributes: SE_PRIVILEGE_ENABLED,
            }],
        };
        SetLastError(0);
        ok(AdjustTokenPrivileges(
            token.as_raw_handle(),
            0,
            &state,
            0,
            null_mut(),
            null_mut(),
        ))?;
        if GetLastError() != 0 {
            return Err(io::Error::last_os_error().into());
        }
    }
    Ok(())
}

pub fn helper(pid: u32, created: u64, exe: &Path) -> Result<OwnedHandle> {
    let access = PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_TERMINATE | SYNCHRONIZE;
    // SAFETY: OpenProcess returns a new non-inheritable process handle.
    let handle = unsafe { owned(OpenProcess(access, 0, pid))? };
    let raw = handle.as_raw_handle();
    let mut path = vec![0; 32768];
    let mut length = path.len() as u32;
    // SAFETY: length is the number of writable UTF-16 units in path.
    unsafe {
        ok(QueryFullProcessImageNameW(
            raw,
            0,
            path.as_mut_ptr(),
            &mut length,
        ))?
    };
    let image = String::from_utf16(&path[..length as usize])?;
    if token::created(raw)? != created || !image.eq_ignore_ascii_case(&exe.to_string_lossy()) {
        return Err(format!("wrong helper pid {pid}, created {created}, image {image}").into());
    }
    Ok(handle)
}

pub fn ensure_stopped(handle: &OwnedHandle) -> Result {
    let raw = handle.as_raw_handle();
    // SAFETY: The retained handle names the verified helper process, independent of pid reuse.
    unsafe {
        match WaitForSingleObject(raw, 0) {
            WAIT_OBJECT_0 => return Ok(()),
            WAIT_TIMEOUT => ok(TerminateProcess(raw, 124))?,
            _ => return Err(io::Error::last_os_error().into()),
        }
    }
    wait(&[raw], Instant::now() + Duration::from_secs(2))?;
    Err("had to terminate helper".into())
}

struct Processes(*mut WTS_PROCESS_INFOW);

impl Drop for Processes {
    fn drop(&mut self) {
        // SAFETY: This is the unique allocation returned by WTSEnumerateProcessesW.
        unsafe { WTSFreeMemory(self.0.cast()) };
    }
}

fn remaining(a: &str, b: &str) -> Result<Vec<String>> {
    let mut list = null_mut();
    let mut count = 0;
    let mut found = Vec::new();
    // SAFETY: Both outputs are writable and the owned list keeps each name and SID live.
    unsafe {
        ok(WTSEnumerateProcessesW(
            WTS_CURRENT_SERVER_HANDLE,
            0,
            1,
            &mut list,
            &mut count,
        ))?;
        if list.is_null() {
            return Err("missing process list".into());
        }
        let processes = Processes(list);
        for entry in std::slice::from_raw_parts(processes.0, count as usize) {
            let name = if entry.pProcessName.is_null() {
                "<unknown>".into()
            } else {
                let mut len = 0;
                while *entry.pProcessName.add(len) != 0 {
                    len += 1;
                }
                String::from_utf16_lossy(std::slice::from_raw_parts(entry.pProcessName, len))
            };
            let test_account = if entry.pUserSid.is_null() {
                false
            } else {
                let sid = token::sid_text(entry.pUserSid)?;
                sid == a || sid == b
            };
            if test_account || name.eq_ignore_ascii_case("scp-pipe-helper.exe") {
                found.push(format!("pid={} name={name}", entry.ProcessId));
            }
        }
    }
    Ok(found)
}

pub fn no_helpers(a: &str, b: &str) -> Result {
    let until = Instant::now() + Duration::from_secs(5);
    loop {
        let found = remaining(a, b)?;
        if found.is_empty() {
            return Ok(());
        }
        let left = until.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(format!("processes still running: {}", found.join(", ")).into());
        }
        std::thread::sleep(left.min(Duration::from_millis(100)));
    }
}
