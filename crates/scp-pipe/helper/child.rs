use crate::common::{Result, ok, owned, wait, wide};
use crate::frame::{self, Job};
use crate::token;
use std::io;
use std::mem::size_of_val;
use std::os::windows::io::{AsRawHandle, OwnedHandle};
use std::ptr::{null, null_mut};
use std::time::Instant;
use windows_sys::Win32::Foundation::HANDLE;
use windows_sys::Win32::Security::{
    DuplicateTokenEx, SID_AND_ATTRIBUTES, SecurityImpersonation, SetTokenInformation,
    TOKEN_ADJUST_DEFAULT, TOKEN_ASSIGN_PRIMARY, TOKEN_DUPLICATE, TOKEN_MANDATORY_LABEL,
    TOKEN_QUERY, TokenIntegrityLevel, TokenPrimary,
};
use windows_sys::Win32::System::JobObjects::{
    CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, JOBOBJECT_BASIC_LIMIT_INFORMATION,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
    SetInformationJobObject,
};
use windows_sys::Win32::System::SystemServices::SE_GROUP_INTEGRITY;
use windows_sys::Win32::System::Threading::{
    CREATE_NO_WINDOW, CreateProcessAsUserW, CreateProcessW, DeleteProcThreadAttributeList,
    EXTENDED_STARTUPINFO_PRESENT, GetCurrentProcess, GetExitCodeProcess,
    InitializeProcThreadAttributeList, PROC_THREAD_ATTRIBUTE_JOB_LIST, PROCESS_INFORMATION,
    STARTF_USESTDHANDLES, STARTUPINFOEXW, STARTUPINFOW, TerminateProcess,
    UpdateProcThreadAttribute,
};

#[repr(C)]
struct LowLabel {
    label: TOKEN_MANDATORY_LABEL,
    sid: [u32; 3],
}

fn low_token() -> io::Result<OwnedHandle> {
    let source = token::open(TOKEN_DUPLICATE | TOKEN_QUERY)?;
    let mut copy = null_mut();
    // SAFETY: Only our own primary token is copied. The label owns the aligned S-1-16-4096 SID.
    unsafe {
        ok(DuplicateTokenEx(
            source.as_raw_handle(),
            TOKEN_ASSIGN_PRIMARY | TOKEN_DUPLICATE | TOKEN_QUERY | TOKEN_ADJUST_DEFAULT,
            null(),
            SecurityImpersonation,
            TokenPrimary,
            &mut copy,
        ))?;
        let copy = owned(copy)?;
        let mut data = LowLabel {
            label: TOKEN_MANDATORY_LABEL::default(),
            sid: [0x101, 0x10000000, 4096],
        };
        data.label.Label = SID_AND_ATTRIBUTES {
            Sid: data.sid.as_mut_ptr().cast(),
            Attributes: SE_GROUP_INTEGRITY as u32,
        };
        ok(SetTokenInformation(
            copy.as_raw_handle(),
            TokenIntegrityLevel,
            (&raw const data).cast(),
            size_of_val(&data) as u32,
        ))?;
        Ok(copy)
    }
}

pub struct Group(OwnedHandle);

impl Group {
    pub fn new() -> Result<Self> {
        let limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION {
            BasicLimitInformation: JOBOBJECT_BASIC_LIMIT_INFORMATION {
                LimitFlags: JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
                ..Default::default()
            },
            ..Default::default()
        };
        // SAFETY: The unnamed job is non-inheritable and the buffer matches the selected class.
        unsafe {
            let group = owned(CreateJobObjectW(null(), null()))?;
            ok(SetInformationJobObject(
                group.as_raw_handle(),
                JobObjectExtendedLimitInformation,
                (&raw const limits).cast(),
                size_of_val(&limits) as u32,
            ))?;
            Ok(Self(group))
        }
    }

    pub fn spawn(&self, job: &Job, role: &str, inherit: i32) -> Result<Child> {
        let exe = std::env::current_exe()?;
        let path = job.root.join(format!("{role}.job"));
        let mut command = wide(format!("\"{}\" \"{}\"", exe.display(), path.display()));
        let exe = wide(exe);
        let token = (role == "low").then(low_token).transpose()?;
        let mut bytes = 0;
        // SAFETY: A null first call queries the size of one attribute.
        unsafe { InitializeProcThreadAttributeList(null_mut(), 1, 0, &mut bytes) };
        if bytes == 0 {
            return Err(io::Error::last_os_error().into());
        }
        let mut storage = vec![0usize; bytes.div_ceil(size_of::<usize>())];
        let list = storage.as_mut_ptr().cast();
        let startup = STARTUPINFOEXW {
            StartupInfo: STARTUPINFOW {
                cb: size_of::<STARTUPINFOEXW>() as u32,
                dwFlags: STARTF_USESTDHANDLES,
                ..Default::default()
            },
            lpAttributeList: list,
        };
        let mut process = PROCESS_INFORMATION::default();
        let flags = CREATE_NO_WINDOW | EXTENDED_STARTUPINFO_PRESENT;
        let group = self.0.as_raw_handle();
        // SAFETY: Aligned list, job, startup and mutable command live through creation and cleanup.
        unsafe {
            ok(InitializeProcThreadAttributeList(list, 1, 0, &mut bytes))?;
            let result = ok(UpdateProcThreadAttribute(
                list,
                0,
                PROC_THREAD_ATTRIBUTE_JOB_LIST as usize,
                (&raw const group).cast(),
                size_of::<HANDLE>(),
                null_mut(),
                null(),
            ))
            .and_then(|_| {
                if let Some(token) = token {
                    ok(CreateProcessAsUserW(
                        token.as_raw_handle(),
                        exe.as_ptr(),
                        command.as_mut_ptr(),
                        null(),
                        null(),
                        inherit,
                        flags,
                        null(),
                        null(),
                        &startup.StartupInfo,
                        &mut process,
                    ))
                } else {
                    ok(CreateProcessW(
                        exe.as_ptr(),
                        command.as_mut_ptr(),
                        null(),
                        null(),
                        inherit,
                        flags,
                        null(),
                        null(),
                        &startup.StartupInfo,
                        &mut process,
                    ))
                }
            });
            DeleteProcThreadAttributeList(list);
            result?;
            drop(owned(process.hThread)?);
            Ok(Child {
                process: owned(process.hProcess)?,
                role: role.to_owned(),
                pid: process.dwProcessId,
                until: job.until,
            })
        }
    }
}

pub struct Child {
    process: OwnedHandle,
    pub role: String,
    pub pid: u32,
    until: Instant,
}

impl Child {
    pub fn wait(&self, job: &Job, name: &str) -> Result {
        let event = job.event(name)?;
        let stop = job.event("stop")?;
        let handles = [
            event.as_raw_handle(),
            self.process.as_raw_handle(),
            stop.as_raw_handle(),
        ];
        if wait(&handles, self.until)? != 0 {
            return Err(format!("{} stopped before {name}", self.role).into());
        }
        Ok(())
    }

    pub fn ready(&self, job: &Job) -> Result {
        self.wait(job, &format!("ready-{}", self.role))?;
        if self.pid != job.pid(&self.role)? {
            return Err("wrong child pid".into());
        }
        Ok(())
    }

    pub fn join(self, expected: u32) -> Result {
        let handle = self.process.as_raw_handle();
        wait(&[handle], self.until)?;
        let mut code = 0;
        // SAFETY: The process handle remains live and the output is a DWORD.
        unsafe { ok(GetExitCodeProcess(handle, &mut code))? };
        if code != expected {
            return Err(format!("{} exit {code}, expected {expected}", self.role).into());
        }
        Ok(())
    }
}

pub fn crash(code: u32) -> ! {
    frame::end().unwrap();
    // SAFETY: The pseudo-handle represents only this test child.
    unsafe { TerminateProcess(GetCurrentProcess(), code) };
    std::process::exit(125)
}
