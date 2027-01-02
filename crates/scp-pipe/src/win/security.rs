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

#[cfg(feature = "fixtures")]
type RefusalHook = fn(&str, &str, &str);

#[cfg(feature = "fixtures")]
static HOOK: std::sync::OnceLock<RefusalHook> = std::sync::OnceLock::new();

#[cfg(feature = "fixtures")]
pub fn set_refusal_hook(hook: RefusalHook) -> bool {
    HOOK.set(hook).is_ok()
}

#[cfg(feature = "fixtures")]
fn refused(name: &str, reason: &str, bytes: &[u8]) {
    use windows_sys::Win32::Security::Authorization::{
        ConvertSecurityDescriptorToStringSecurityDescriptorW, SDDL_REVISION_1,
    };
    use windows_sys::Win32::Security::SACL_SECURITY_INFORMATION;

    let Some(hook) = HOOK.get() else {
        return;
    };
    let mut aligned = vec![0u32; bytes.len().div_ceil(4)];
    let mut text = null_mut();
    let mut len = 0;
    // SAFETY: The GetSecurityInfo descriptor is copied intact into DWORD-aligned storage.
    let sddl = unsafe {
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), aligned.as_mut_ptr().cast(), bytes.len());
        let ok = ConvertSecurityDescriptorToStringSecurityDescriptorW(
            aligned.as_mut_ptr().cast(),
            SDDL_REVISION_1,
            OWNER_SECURITY_INFORMATION
                | DACL_SECURITY_INFORMATION
                | SACL_SECURITY_INFORMATION
                | LABEL_SECURITY_INFORMATION,
            &mut text,
            &mut len,
        );
        if ok == 0 {
            String::new()
        } else {
            let wide = std::slice::from_raw_parts(text, len as usize);
            let result = String::from_utf16_lossy(wide.strip_suffix(&[0]).unwrap_or(wide));
            LocalFree(text.cast());
            result
        }
    };
    hook(name, reason, &sddl);
}

fn read_checked(handle: &Handle, name: &str, kind: SE_OBJECT_TYPE) -> Result<Vec<u8>, Error> {
    read(handle, kind).map_err(|code| {
        #[cfg(feature = "fixtures")]
        if let Some(hook) = HOOK.get() {
            hook(name, &code.to_string(), "");
        }
        if kind == SE_KERNEL_OBJECT {
            Error::Identity
        } else {
            state_error(name, "GetSecurityInfo", code)
        }
    })
}

pub(super) fn check(
    handle: &Handle,
    name: &str,
    kind: Option<descriptor::Kind>,
    user: &[u8],
) -> Result<(), Error> {
    let bytes = read_checked(handle, name, SE_FILE_OBJECT)?;
    let result = match kind {
        Some(kind) => kind.judge(&bytes, user).map_err(|reason| match reason {
            Refusal::Invalid(detail) => detail.to_owned(),
            Refusal::Label(detail) => detail,
        }),
        None => descriptor::ancestor(&bytes, user),
    };
    result.map_err(|reason| {
        #[cfg(feature = "fixtures")]
        refused(name, &reason, &bytes);
        state(name, &reason)
    })
}

pub fn pipe(handle: &Handle, user: &[u8]) -> Result<(), Error> {
    let bytes = read_checked(handle, "pipe", SE_KERNEL_OBJECT)?;
    descriptor::Kind::Pipe
        .judge(&bytes, user)
        .map_err(|reason| {
            #[cfg(feature = "fixtures")]
            refused(
                "pipe",
                match &reason {
                    Refusal::Invalid(detail) => detail,
                    Refusal::Label(detail) => detail,
                },
                &bytes,
            );
            match reason {
                Refusal::Invalid(_) => Error::Identity,
                Refusal::Label(detail) => state("pipe", &detail),
            }
        })
}
