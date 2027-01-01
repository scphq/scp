use super::dir::FileOptions;
use super::{Handle, last_error, security, state, state_error};
use crate::{Error, descriptor::Kind, path};
use std::os::windows::io::{AsRawHandle, FromRawHandle};
use std::ptr::{null, null_mut};
use windows_sys::Wdk::Foundation::OBJECT_ATTRIBUTES;
use windows_sys::Wdk::Storage::FileSystem::{
    FILE_CREATE, FILE_DIRECTORY_FILE, FILE_NON_DIRECTORY_FILE, FILE_OPEN, FILE_OPEN_IF,
    FILE_OPEN_REPARSE_POINT, FILE_SYNCHRONOUS_IO_NONALERT, NtCreateFile,
};
use windows_sys::Win32::Foundation::{
    OBJ_CASE_INSENSITIVE, RtlNtStatusToDosError, STATUS_OBJECT_NAME_NOT_FOUND,
    STATUS_OBJECT_PATH_NOT_FOUND, STATUS_SUCCESS, UNICODE_STRING,
};
use windows_sys::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, DELETE, FILE_ATTRIBUTE_DEVICE, FILE_ATTRIBUTE_DIRECTORY,
    FILE_ATTRIBUTE_NORMAL, FILE_ATTRIBUTE_REPARSE_POINT, FILE_ATTRIBUTE_TAG_INFO,
    FILE_GENERIC_READ, FILE_GENERIC_WRITE, FILE_LIST_DIRECTORY, FILE_READ_ATTRIBUTES,
    FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, FILE_STANDARD_INFO, FILE_TRAVERSE,
    FILE_TYPE_DISK, FileAttributeTagInfo, FileStandardInfo, GetFileInformationByHandle,
    GetFileInformationByHandleEx, GetFileType, READ_CONTROL, SYNCHRONIZE,
};
use windows_sys::Win32::System::IO::IO_STATUS_BLOCK;
use windows_sys::Win32::System::WindowsProgramming::{FILE_CREATED, FILE_OPENED};

pub(super) const DIR_ACCESS: u32 =
    FILE_LIST_DIRECTORY | FILE_TRAVERSE | FILE_READ_ATTRIBUTES | READ_CONTROL | SYNCHRONIZE;
pub(super) const SHARE: u32 = FILE_SHARE_READ | FILE_SHARE_WRITE;

#[derive(Clone, Copy)]
pub(super) enum Mode {
    Ancestor,
    Directory { create: bool },
    File(FileOptions),
}

impl Mode {
    fn kind(self) -> Option<Kind> {
        match self {
            Self::Ancestor => None,
            Self::Directory { .. } => Some(Kind::Directory),
            Self::File(_) => Some(Kind::File),
        }
    }

    fn access(self) -> u32 {
        match self {
            Self::File(FileOptions::Read | FileOptions::ReadSharedDelete) => FILE_GENERIC_READ,
            Self::File(FileOptions::Remove) => FILE_GENERIC_READ | DELETE,
            Self::File(_) => FILE_GENERIC_READ | FILE_GENERIC_WRITE,
            _ => DIR_ACCESS,
        }
    }

    fn disposition(self) -> u32 {
        match self {
            Self::Directory { create: true } | Self::File(FileOptions::OpenOrCreate) => {
                FILE_OPEN_IF
            }
            Self::File(FileOptions::CreateNew) => FILE_CREATE,
            _ => FILE_OPEN,
        }
    }
}

pub(super) fn relative(
    parent: &Handle,
    name: &str,
    mode: Mode,
    user: &[u8],
) -> Result<Handle, Error> {
    if !path::valid_component(name) || name.encode_utf16().count() > 240 {
        return Err(state("component", "invalid name"));
    }
    let mut wide: Vec<_> = name.encode_utf16().collect();
    let len = (wide.len() * 2) as u16;
    let component = UNICODE_STRING {
        Length: len,
        MaximumLength: len,
        Buffer: wide.as_mut_ptr(),
    };
    let disposition = mode.disposition();
    let descriptor = match (disposition, mode.kind()) {
        (FILE_OPEN, _) => None,
        (_, Some(kind)) => Some(kind.build(user).map_err(|why| state(name, why))?),
        _ => return Err(Error::Identity),
    };
    let attrs = OBJECT_ATTRIBUTES {
        Length: size_of::<OBJECT_ATTRIBUTES>() as u32,
        RootDirectory: parent.as_raw_handle(),
        ObjectName: &component,
        Attributes: OBJ_CASE_INSENSITIVE,
        SecurityDescriptor: descriptor.as_ref().map_or(null(), |sd| sd.as_ptr().cast()),
        SecurityQualityOfService: null(),
    };
    let share = match mode {
        Mode::File(FileOptions::ReadSharedDelete) => SHARE | FILE_SHARE_DELETE,
        _ => SHARE,
    };
    let options = match mode {
        Mode::File(_) => FILE_NON_DIRECTORY_FILE,
        _ => FILE_DIRECTORY_FILE,
    };
    let mut raw = null_mut();
    let mut io = IO_STATUS_BLOCK::default();
    // SAFETY: The parent, counted name and aligned descriptor outlive this synchronous call.
    let status = unsafe {
        NtCreateFile(
            &mut raw,
            mode.access(),
            &attrs,
            &mut io,
            null(),
            FILE_ATTRIBUTE_NORMAL,
            share,
            disposition,
            options | FILE_OPEN_REPARSE_POINT | FILE_SYNCHRONOUS_IO_NONALERT,
            null(),
            0,
        )
    };
    if status != STATUS_SUCCESS {
        if matches!(
            status,
            STATUS_OBJECT_NAME_NOT_FOUND | STATUS_OBJECT_PATH_NOT_FOUND
        ) && disposition == FILE_OPEN
            && !matches!(mode, Mode::Ancestor)
        {
            return Err(Error::NotRunning);
        }
        // SAFETY: The status is a value returned by NtCreateFile.
        let code = unsafe { RtlNtStatusToDosError(status) };
        return Err(state_error(name, code));
    }
    // SAFETY: A successful NtCreateFile returned one new handle.
    let handle = unsafe { Handle::from_raw_handle(raw) };
    let result = u32::try_from(io.Information).map_err(|_| state(name, "invalid open result"))?;
    match (disposition, result) {
        (FILE_CREATE | FILE_OPEN_IF, FILE_CREATED) | (FILE_OPEN | FILE_OPEN_IF, FILE_OPENED) => {}
        _ => return Err(state(name, "unexpected open result")),
    }
    check(&handle, name, mode.kind(), user)?;
    Ok(handle)
}

pub(super) fn check(
    handle: &Handle,
    name: &str,
    kind: Option<Kind>,
    user: &[u8],
) -> Result<(), Error> {
    let raw = handle.as_raw_handle();
    let mut tag = FILE_ATTRIBUTE_TAG_INFO::default();
    let mut info = FILE_STANDARD_INFO::default();
    // SAFETY: The borrowed handle stays live and both output types match their info classes.
    let ok = unsafe {
        GetFileInformationByHandleEx(
            raw,
            FileAttributeTagInfo,
            (&raw mut tag).cast(),
            size_of::<FILE_ATTRIBUTE_TAG_INFO>() as u32,
        ) != 0
            && GetFileInformationByHandleEx(
                raw,
                FileStandardInfo,
                (&raw mut info).cast(),
                size_of::<FILE_STANDARD_INFO>() as u32,
            ) != 0
    };
    if !ok {
        return Err(state_error(name, last_error()));
    }
    let mut details = BY_HANDLE_FILE_INFORMATION::default();
    if kind == Some(Kind::File) {
        // SAFETY: details is writable and the handle is still borrowed.
        if unsafe { GetFileInformationByHandle(raw, &mut details) } == 0 {
            return Err(state_error(name, last_error()));
        }
    }
    let entry = path::Entry {
        // SAFETY: The handle is borrowed for this query.
        disk: unsafe { GetFileType(raw) } == FILE_TYPE_DISK,
        device: tag.FileAttributes & FILE_ATTRIBUTE_DEVICE != 0,
        reparse: tag.FileAttributes & FILE_ATTRIBUTE_REPARSE_POINT != 0,
        directory: tag.FileAttributes & FILE_ATTRIBUTE_DIRECTORY != 0,
        pending: info.DeletePending,
        links: details.nNumberOfLinks,
    };
    entry
        .check(kind != Some(Kind::File))
        .map_err(|why| state(name, why))?;
    security::check(handle, name, kind, user)
}
