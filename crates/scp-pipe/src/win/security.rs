use super::{Handle, state, state_error};
use crate::Error;
use crate::descriptor::{self, Refusal};
use std::os::windows::io::AsRawHandle;
use std::ptr::null_mut;
use windows_sys::Win32::Foundation::{ERROR_INVALID_SECURITY_DESCR, ERROR_SUCCESS, LocalFree};
use windows_sys::Win32::Security::Authorization::{
    GetSecurityInfo, SE_FILE_OBJECT, SE_KERNEL_OBJECT, SE_OBJECT_TYPE,
};
use windows_sys::Win32::Security::{
    DACL_SECURITY_INFORMATION, GetSecurityDescriptorLength, LABEL_SECURITY_INFORMATION,
    OWNER_SECURITY_INFORMATION,
};

fn read(handle: &Handle, kind: SE_OBJECT_TYPE) -> Result<Vec<u8>, u32> {
    let mut sd = null_mut();
    // SAFETY: The handle is borrowed and the only requested output has a valid pointer.
    let code = unsafe {
        GetSecurityInfo(
            handle.as_raw_handle(),
            kind,
            OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION | LABEL_SECURITY_INFORMATION,
            null_mut(),
            null_mut(),
            null_mut(),
            null_mut(),
            &mut sd,
        )
    };
    if code != ERROR_SUCCESS {
        return Err(code);
    }
    if sd.is_null() {
        return Err(ERROR_INVALID_SECURITY_DESCR);
    }
    // SAFETY: GetSecurityInfo returned a contiguous descriptor owned until LocalFree.
    let bytes = unsafe {
        let len = GetSecurityDescriptorLength(sd) as usize;
        let bytes = std::slice::from_raw_parts(sd.cast::<u8>(), len).to_vec();
        LocalFree(sd);
        bytes
    };
    Ok(bytes)
}

pub(super) fn check(
    handle: &Handle,
    name: &str,
    kind: Option<descriptor::Kind>,
    user: &[u8],
) -> Result<(), Error> {
    let bytes = read(handle, SE_FILE_OBJECT).map_err(|code| state_error(name, code))?;
    match kind {
        Some(kind) => kind.judge(&bytes, user).map_err(|reason| match reason {
            Refusal::Invalid(detail) => state(name, detail),
            Refusal::Label(detail) => state(name, &detail),
        }),
        None => descriptor::ancestor(&bytes, user).map_err(|reason| state(name, &reason)),
    }
}

pub fn pipe(handle: &Handle, user: &[u8]) -> Result<(), Error> {
    let bytes = read(handle, SE_KERNEL_OBJECT).map_err(|_| Error::Identity)?;
    descriptor::Kind::Pipe
        .judge(&bytes, user)
        .map_err(|reason| match reason {
            Refusal::Invalid(_) => Error::Identity,
            Refusal::Label(detail) => state("pipe", &detail),
        })
}
