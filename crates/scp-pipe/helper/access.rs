pub mod authz;

use crate::common::{Result, Security, ok, owned, wide};
use crate::token::sid_text;
use std::fs::{File, OpenOptions};
use std::io;
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::{AsRawHandle, RawHandle};
use std::path::Path;
use std::ptr::null_mut;
use windows_sys::Win32::Foundation::{GENERIC_WRITE, LocalFree};
use windows_sys::Win32::Security::Authorization::{
    ConvertSecurityDescriptorToStringSecurityDescriptorW, GetSecurityInfo, SDDL_REVISION_1,
    SE_FILE_OBJECT, SE_KERNEL_OBJECT, SE_OBJECT_TYPE, SetSecurityInfo,
};
use windows_sys::Win32::Security::{
    ACCESS_ALLOWED_ACE, ACL, ACL_SIZE_INFORMATION, AclSizeInformation, DACL_SECURITY_INFORMATION,
    GetAce, GetAclInformation, GetSecurityDescriptorControl, GetSecurityDescriptorDacl,
    LABEL_SECURITY_INFORMATION, OWNER_SECURITY_INFORMATION, PROTECTED_DACL_SECURITY_INFORMATION,
    PSECURITY_DESCRIPTOR, PSID, SACL_SECURITY_INFORMATION, SE_DACL_PROTECTED, SECURITY_ATTRIBUTES,
};
use windows_sys::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, CREATE_NEW, CreateFileW, FILE_ATTRIBUTE_NORMAL,
    FILE_FLAG_BACKUP_SEMANTICS, FILE_READ_ATTRIBUTES, GetFileInformationByHandle, READ_CONTROL,
};

#[derive(Debug, PartialEq, Eq)]
pub struct Ace(pub u8, pub u8, pub u32, pub String);

#[derive(Debug)]
pub struct View {
    pub owner: String,
    pub protected: bool,
    pub entries: Vec<Ace>,
    pub labels: Vec<Ace>,
    pub free: u32,
    pub sddl: String,
}

impl View {
    pub fn owner_and_dacl(&self, user: &str, flags: u8) -> bool {
        self.owner == user
            && self.entries
                == [
                    Ace(1, flags, 0x1f01ff, "S-1-5-2".into()),
                    Ace(0, flags, 0x1f01ff, user.into()),
                ]
    }

    pub fn private(&self, user: &str, flags: u8) -> bool {
        self.owner_and_dacl(user, flags) && self.labels == [Ace(17, flags, 7, "S-1-16-8192".into())]
    }
}

unsafe fn entries(acl: *mut ACL) -> Result<(Vec<Ace>, u32)> {
    if acl.is_null() {
        return Ok((Vec::new(), 0));
    }
    let mut size = ACL_SIZE_INFORMATION::default();
    let mut list = Vec::new();
    // SAFETY: The system-supplied ACL stays allocated and only basic ACE layouts are decoded.
    unsafe {
        ok(GetAclInformation(
            acl,
            (&raw mut size).cast(),
            size_of::<ACL_SIZE_INFORMATION>() as u32,
            AclSizeInformation,
        ))?;
        for i in 0..size.AceCount {
            let mut raw = null_mut();
            ok(GetAce(acl, i, &mut raw))?;
            let ace = raw.cast::<ACCESS_ALLOWED_ACE>();
            let header = (*ace).Header;
            if !matches!(header.AceType, 0 | 1 | 17) {
                list.push(Ace(header.AceType, header.AceFlags, 0, "other".into()));
                continue;
            }
            let sid = sid_text((&raw mut (*ace).SidStart).cast())?;
            list.push(Ace(header.AceType, header.AceFlags, (*ace).Mask, sid));
        }
    }
    Ok((list, size.AclBytesFree))
}

const FIELDS: u32 =
    OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION | LABEL_SECURITY_INFORMATION;

pub struct Descriptor {
    raw: PSECURITY_DESCRIPTOR,
    owner: PSID,
    dacl: *mut ACL,
    sacl: *mut ACL,
}

impl Drop for Descriptor {
    fn drop(&mut self) {
        // SAFETY: The descriptor is the unique allocation returned by GetSecurityInfo.
        unsafe { LocalFree(self.raw) };
    }
}

fn descriptor(handle: RawHandle, kind: SE_OBJECT_TYPE) -> Result<Descriptor> {
    let mut sd = null_mut();
    let mut owner = null_mut();
    let mut dacl = null_mut();
    let mut sacl = null_mut();
    // SAFETY: Each output points to distinct storage and the handle is borrowed.
    let code = unsafe {
        GetSecurityInfo(
            handle,
            kind,
            FIELDS,
            &mut owner,
            null_mut(),
            &mut dacl,
            &mut sacl,
            &mut sd,
        )
    };
    if code != 0 {
        return Err(io::Error::from_raw_os_error(code as i32).into());
    }
    Ok(Descriptor {
        raw: sd,
        owner,
        dacl,
        sacl,
    })
}

fn read(handle: RawHandle, kind: SE_OBJECT_TYPE) -> Result<View> {
    let sd = descriptor(handle, kind)?;
    let mut text = null_mut();
    let mut control = 0;
    let mut revision = 0;
    // SAFETY: All pointers refer to the live descriptor. The converter owns a separate string.
    unsafe {
        ok(GetSecurityDescriptorControl(
            sd.raw,
            &mut control,
            &mut revision,
        ))?;
        ok(ConvertSecurityDescriptorToStringSecurityDescriptorW(
            sd.raw,
            SDDL_REVISION_1,
            FIELDS | SACL_SECURITY_INFORMATION,
            &mut text,
            null_mut(),
        ))?;
        let mut len = 0;
        while *text.add(len) != 0 {
            len += 1;
        }
        let sddl = String::from_utf16_lossy(std::slice::from_raw_parts(text, len));
        LocalFree(text.cast());
        let (entries, free) = entries(sd.dacl)?;
        Ok(View {
            owner: sid_text(sd.owner)?,
            protected: control & SE_DACL_PROTECTED != 0,
            entries,
            labels: self::entries(sd.sacl)?.0,
            free,
            sddl,
        })
    }
}

pub fn pipe_descriptor(handle: &impl AsRawHandle) -> Result<Descriptor> {
    descriptor(handle.as_raw_handle(), SE_KERNEL_OBJECT)
}

pub fn pipe(handle: &impl AsRawHandle) -> Result<View> {
    read(handle.as_raw_handle(), SE_KERNEL_OBJECT)
}

pub fn open(path: &Path, access: u32) -> io::Result<File> {
    OpenOptions::new()
        .access_mode(access)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(path)
}

pub fn file(path: &Path) -> Result<View> {
    read(open(path, READ_CONTROL)?.as_raw_handle(), SE_FILE_OBJECT)
}

pub fn links(path: &Path) -> io::Result<u32> {
    let file = open(path, FILE_READ_ATTRIBUTES)?;
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: The live file handle and writable output cover this synchronous query.
    unsafe { ok(GetFileInformationByHandle(file.as_raw_handle(), &mut info))? };
    Ok(info.nNumberOfLinks)
}

pub fn create(path: &Path, security: &Security) -> io::Result<()> {
    // SAFETY: The attributes own the descriptor until creation returns.
    unsafe { create_file(path, &security.0) }
}

/// # Safety
/// Attributes must be null or refer to a live security descriptor for this call.
pub unsafe fn create_file(path: &Path, attributes: *const SECURITY_ATTRIBUTES) -> io::Result<()> {
    // SAFETY: The path is terminated and the caller keeps the attributes live.
    unsafe {
        owned(CreateFileW(
            wide(path).as_ptr(),
            GENERIC_WRITE,
            0,
            attributes,
            CREATE_NEW,
            FILE_ATTRIBUTE_NORMAL,
            null_mut(),
        ))?;
    }
    Ok(())
}

pub fn set_pipe_dacl(handle: &impl AsRawHandle, sddl: &str) -> Result {
    let sd = Security::new(sddl)?;
    let mut dacl = null_mut();
    let mut present = 0;
    let mut defaulted = 0;
    // SAFETY: The attributes own the DACL until SetSecurityInfo returns.
    let code = unsafe {
        ok(GetSecurityDescriptorDacl(
            sd.0.lpSecurityDescriptor,
            &mut present,
            &mut dacl,
            &mut defaulted,
        ))?;
        if present == 0 || dacl.is_null() || !sddl.starts_with("D:P") {
            return Err("expected a protected pipe DACL".into());
        }
        SetSecurityInfo(
            handle.as_raw_handle(),
            SE_KERNEL_OBJECT,
            DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
            null_mut(),
            null_mut(),
            dacl,
            null_mut(),
        )
    };
    if code != 0 {
        return Err(io::Error::from_raw_os_error(code as i32).into());
    }
    Ok(())
}
