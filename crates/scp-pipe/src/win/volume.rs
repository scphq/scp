use super::open::{DIR_ACCESS, SHARE};
use super::{Handle, last_error, state, state_error};
use crate::{Error, name::volume_root};
use std::os::windows::io::{AsRawHandle, FromRawHandle};
use std::ptr::{null, null_mut};
use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_NAME_NORMALIZED,
    GetDriveTypeW, GetFinalPathNameByHandleW, GetVolumeInformationByHandleW, OPEN_EXISTING,
    VOLUME_NAME_GUID,
};
use windows_sys::Win32::System::WindowsProgramming::DRIVE_FIXED;

pub(super) fn final_path(handle: &Handle) -> Result<Vec<u16>, Error> {
    let mut path = vec![0u16; 260];
    for attempt in 0..2 {
        // SAFETY: path has space for the indicated number of UTF-16 units.
        let len = unsafe {
            GetFinalPathNameByHandleW(
                handle.as_raw_handle(),
                path.as_mut_ptr(),
                path.len() as u32,
                FILE_NAME_NORMALIZED | VOLUME_NAME_GUID,
            )
        } as usize;
        if len == 0 {
            return Err(state_error("final path", last_error()));
        }
        if len < path.len() {
            path.truncate(len);
            return Ok(path);
        }
        if attempt != 0 || len > 32768 {
            break;
        }
        path.resize(len, 0);
    }
    Err(state("final path", "invalid length"))
}

pub(super) fn root(drive: char) -> Result<Handle, Error> {
    let path = [drive as u16, b':' as u16, b'\\' as u16, 0];
    // SAFETY: path is a NUL-terminated drive root.
    if unsafe { GetDriveTypeW(path.as_ptr()) } != DRIVE_FIXED {
        return Err(state("drive", "not a local fixed drive"));
    }
    // SAFETY: The path is terminated and both optional inputs are null.
    let raw = unsafe {
        CreateFileW(
            path.as_ptr(),
            DIR_ACCESS,
            SHARE,
            null(),
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
            null_mut(),
        )
    };
    if raw == INVALID_HANDLE_VALUE {
        return Err(state_error("drive", last_error()));
    }
    // SAFETY: CreateFileW returned a new, exclusively owned handle.
    let handle = unsafe { Handle::from_raw_handle(raw) };
    if !volume_root(&final_path(&handle)?) {
        return Err(state("drive", "not a volume root"));
    }
    let mut fs = [0u16; 32];
    // SAFETY: fs is writable for its declared length and unused outputs are null.
    let ok = unsafe {
        GetVolumeInformationByHandleW(
            handle.as_raw_handle(),
            null_mut(),
            0,
            null_mut(),
            null_mut(),
            null_mut(),
            fs.as_mut_ptr(),
            fs.len() as u32,
        )
    };
    if ok == 0 {
        return Err(state_error("drive", last_error()));
    }
    if !fs[..5].iter().copied().eq("NTFS\0".encode_utf16()) {
        return Err(state("drive", "not NTFS"));
    }
    Ok(handle)
}
