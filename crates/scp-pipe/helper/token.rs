use crate::common::{Result, ok, owned};
use scp_pipe::fixtures::Identity;
use std::io;
use std::mem::offset_of;
use std::os::windows::io::{AsRawHandle, OwnedHandle};
use std::ptr::{null, null_mut};
use windows_sys::Win32::Foundation::{FILETIME, HANDLE, LUID, LocalFree};
use windows_sys::Win32::Security::Authentication::Identity::{
    LsaFreeReturnBuffer, LsaGetLogonSessionData,
};
use windows_sys::Win32::Security::Authorization::ConvertSidToStringSidW;
use windows_sys::Win32::Security::{
    GetLengthSid, GetTokenInformation, LUID_AND_ATTRIBUTES, LookupAccountSidW,
    LookupPrivilegeValueW, PSID, SE_IMPERSONATE_NAME, SE_PRIVILEGE_ENABLED, SID_AND_ATTRIBUTES,
    TOKEN_GROUPS, TOKEN_INFORMATION_CLASS, TOKEN_PRIVILEGES, TOKEN_QUERY, TOKEN_STATISTICS,
    TokenElevation, TokenGroups, TokenIntegrityLevel, TokenIsAppContainer, TokenPrivileges,
    TokenStatistics, TokenUser,
};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes, OpenProcessToken};

pub fn created(process: HANDLE) -> io::Result<u64> {
    let [mut start, mut end, mut kernel, mut user] = [FILETIME::default(); 4];
    // SAFETY: Each output points to a separate writable FILETIME.
    unsafe {
        ok(GetProcessTimes(
            process,
            &mut start,
            &mut end,
            &mut kernel,
            &mut user,
        ))?
    };
    Ok(u64::from(start.dwLowDateTime) | (u64::from(start.dwHighDateTime) << 32))
}

/// # Safety
/// The SID must be valid and remain allocated throughout conversion.
pub unsafe fn sid_text(sid: PSID) -> io::Result<String> {
    let mut text = null_mut();
    // SAFETY: Caller provides a live SID and conversion returns a terminated LocalAlloc string.
    unsafe {
        ok(ConvertSidToStringSidW(sid, &mut text))?;
        let mut len = 0;
        while *text.add(len) != 0 {
            len += 1;
        }
        let result = String::from_utf16_lossy(std::slice::from_raw_parts(text, len));
        LocalFree(text.cast());
        Ok(result)
    }
}

pub fn open(access: u32) -> io::Result<OwnedHandle> {
    // SAFETY: GetCurrentProcess returns a borrowed pseudo-handle.
    open_for(unsafe { GetCurrentProcess() }, access)
}

pub fn open_for(process: HANDLE, access: u32) -> io::Result<OwnedHandle> {
    let mut raw = null_mut();
    // SAFETY: The process is borrowed and the output receives a new token handle.
    unsafe {
        ok(OpenProcessToken(process, access, &mut raw))?;
        owned(raw)
    }
}

pub fn info(token: &OwnedHandle, class: TOKEN_INFORMATION_CLASS) -> io::Result<Vec<u64>> {
    let mut size = 0;
    let raw = token.as_raw_handle();
    // SAFETY: The first call queries the required size, the second writes to aligned storage.
    unsafe {
        GetTokenInformation(raw, class, null_mut(), 0, &mut size);
        if size == 0 {
            return Err(io::Error::last_os_error());
        }
        let mut data = vec![0u64; (size as usize).div_ceil(8)];
        ok(GetTokenInformation(
            raw,
            class,
            data.as_mut_ptr().cast(),
            size,
            &mut size,
        ))?;
        Ok(data)
    }
}

fn name(sid: PSID) -> String {
    let mut user = [0; 512];
    let mut domain = [0; 512];
    let mut n = user.len() as u32;
    let mut d = domain.len() as u32;
    let mut kind = 0;
    // SAFETY: The group SID is live and both lengths describe writable UTF-16 buffers.
    let found = unsafe {
        LookupAccountSidW(
            null(),
            sid,
            user.as_mut_ptr(),
            &mut n,
            domain.as_mut_ptr(),
            &mut d,
            &mut kind,
        )
    };
    if found == 0 {
        return format!("<{}>", io::Error::last_os_error());
    }
    format!(
        "{}\\{}",
        String::from_utf16_lossy(&domain[..d as usize]),
        String::from_utf16_lossy(&user[..n as usize])
    )
}

fn logon(token: &OwnedHandle) -> Result<u32> {
    let stats = info(token, TokenStatistics)?;
    let mut data = null_mut();
    // SAFETY: TokenStatistics returned an aligned TOKEN_STATISTICS with a live AuthenticationId.
    let status = unsafe {
        let stats = &*stats.as_ptr().cast::<TOKEN_STATISTICS>();
        LsaGetLogonSessionData(&stats.AuthenticationId, &mut data)
    };
    if status != 0 || data.is_null() {
        return Err(format!("LsaGetLogonSessionData: {status:#x}").into());
    }
    // SAFETY: A successful LSA query owns this buffer until LsaFreeReturnBuffer.
    unsafe {
        let value = (*data).LogonType;
        LsaFreeReturnBuffer(data.cast());
        Ok(value)
    }
}

fn impersonate_enabled(token: &OwnedHandle) -> io::Result<bool> {
    let privileges = info(token, TokenPrivileges)?;
    let mut id = LUID::default();
    // SAFETY: TokenPrivileges supplied the count and inline LUID entries in this live allocation.
    let entries = unsafe {
        ok(LookupPrivilegeValueW(null(), SE_IMPERSONATE_NAME, &mut id))?;
        let ptr = privileges.as_ptr().cast::<u8>();
        std::slice::from_raw_parts(
            ptr.add(offset_of!(TOKEN_PRIVILEGES, Privileges))
                .cast::<LUID_AND_ATTRIBUTES>(),
            *ptr.cast::<u32>() as usize,
        )
    };
    Ok(entries.iter().any(|entry| {
        entry.Luid.LowPart == id.LowPart
            && entry.Luid.HighPart == id.HighPart
            && entry.Attributes & SE_PRIVILEGE_ENABLED != 0
    }))
}

pub struct Facts {
    pub id: Identity,
    pub sid: String,
    pub groups: Vec<(String, String, u32)>,
    pub created: u64,
    pub logon: u32,
    pub impersonate: bool,
}

impl Facts {
    pub fn has(&self, sid: &str) -> bool {
        self.groups.iter().any(|group| group.0 == sid)
    }

    pub fn record(&self) -> String {
        format!(
            "pid={}\ncreated={}\nsid={}\nintegrity={:#x}\nelevated={}\nlogon={}\nnetwork={}\nimpersonate={}\n",
            std::process::id(),
            self.created,
            self.sid,
            self.id.integrity,
            self.id.elevated,
            self.logon,
            self.has("S-1-5-2"),
            self.impersonate,
        )
    }
}

pub fn read() -> Result<Facts> {
    let token = open(TOKEN_QUERY)?;
    let user = info(&token, TokenUser)?;
    let label = info(&token, TokenIntegrityLevel)?;
    let groups = info(&token, TokenGroups)?;
    // SAFETY: Each queried token class has the indicated layout and all buffers stay live.
    let (sid, bytes, level, groups) = unsafe {
        let user = (*user.as_ptr().cast::<SID_AND_ATTRIBUTES>()).Sid;
        let label = (*label.as_ptr().cast::<SID_AND_ATTRIBUTES>()).Sid;
        let ptr = groups.as_ptr().cast::<u8>();
        let entries = std::slice::from_raw_parts(
            ptr.add(offset_of!(TOKEN_GROUPS, Groups))
                .cast::<SID_AND_ATTRIBUTES>(),
            *ptr.cast::<u32>() as usize,
        );
        let mut list = Vec::new();
        for entry in entries {
            list.push((sid_text(entry.Sid)?, name(entry.Sid), entry.Attributes));
        }
        let bytes = std::slice::from_raw_parts(user.cast::<u8>(), GetLengthSid(user) as usize);
        (sid_text(user)?, bytes.to_vec(), sid_text(label)?, list)
    };
    // SAFETY: GetCurrentProcess returns a borrowed pseudo-handle.
    let process = unsafe { GetCurrentProcess() };
    Ok(Facts {
        id: Identity {
            sid: bytes,
            integrity: level
                .strip_prefix("S-1-16-")
                .ok_or("invalid integrity")?
                .parse()?,
            elevated: info(&token, TokenElevation)?[0] != 0,
            app_container: info(&token, TokenIsAppContainer)?[0] != 0,
        },
        sid,
        groups,
        created: created(process)?,
        logon: logon(&token)?,
        impersonate: impersonate_enabled(&token)?,
    })
}
