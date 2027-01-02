use super::{Descriptor, pipe_descriptor};
use crate::common::{Result, ok};
use crate::frame::check;
use crate::token;
use std::os::windows::io::{AsRawHandle, OwnedHandle};
use std::ptr::{null, null_mut};
use windows_sys::Win32::Foundation::{ERROR_ACCESS_DENIED, LUID};
use windows_sys::Win32::Security::Authorization::{
    AUTHZ_ACCESS_REPLY, AUTHZ_ACCESS_REQUEST, AUTHZ_CLIENT_CONTEXT_HANDLE,
    AUTHZ_RESOURCE_MANAGER_HANDLE, AUTHZ_RM_FLAG_NO_AUDIT, AuthzAccessCheck, AuthzAddSidsToContext,
    AuthzFreeContext, AuthzFreeResourceManager, AuthzInitializeContextFromToken,
    AuthzInitializeResourceManager,
};
use windows_sys::Win32::Security::{
    CreateWellKnownSid, SECURITY_MAX_SID_SIZE, SID_AND_ATTRIBUTES, TOKEN_QUERY, WinNetworkSid,
};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_GENERIC_READ, FILE_GENERIC_WRITE, READ_CONTROL,
};
use windows_sys::Win32::System::SystemServices::SE_GROUP_ENABLED;

struct Manager(AUTHZ_RESOURCE_MANAGER_HANDLE);
struct Context(AUTHZ_CLIENT_CONTEXT_HANDLE);

impl Drop for Manager {
    fn drop(&mut self) {
        // SAFETY: All contexts from this manager have already been released.
        unsafe { AuthzFreeResourceManager(self.0) };
    }
}

impl Drop for Context {
    fn drop(&mut self) {
        // SAFETY: This context is uniquely owned and its resource manager is live.
        unsafe { AuthzFreeContext(self.0) };
    }
}

fn access(key: &str, context: &Context, sd: &Descriptor, expected: u32) -> Result {
    let rights = FILE_GENERIC_READ | FILE_GENERIC_WRITE | READ_CONTROL;
    let request = AUTHZ_ACCESS_REQUEST {
        DesiredAccess: rights,
        ..Default::default()
    };
    let mut granted = 0;
    let mut audit = 0;
    let mut code = u32::MAX;
    let mut reply = AUTHZ_ACCESS_REPLY {
        ResultListLength: 1,
        GrantedAccessMask: &mut granted,
        SaclEvaluationResults: &mut audit,
        Error: &mut code,
    };
    // SAFETY: The context and descriptor are live and each output has room for one result.
    unsafe {
        ok(AuthzAccessCheck(
            0,
            context.0,
            &request,
            null_mut(),
            sd.raw,
            null(),
            0,
            &mut reply,
            null_mut(),
        ))?;
    }
    let full = granted & rights == rights;
    check(
        key,
        code == expected && full == (expected == 0),
        format!("code {expected}"),
        format!("code {code} granted={granted:#x} requested={rights:#x}"),
    );
    Ok(())
}

pub fn verify(pipe: &OwnedHandle, grant: &Descriptor) -> Result {
    let product = pipe_descriptor(pipe)?;
    let token = token::open(TOKEN_QUERY)?;
    let mut manager = null_mut();
    let mut local = null_mut();
    let mut network = null_mut();
    let mut size = SECURITY_MAX_SID_SIZE;
    let mut sid = [0u32; SECURITY_MAX_SID_SIZE as usize / 4];
    // SAFETY: Every handle has a distinct output and the aligned SID outlives both contexts.
    unsafe {
        ok(AuthzInitializeResourceManager(
            AUTHZ_RM_FLAG_NO_AUDIT,
            None,
            None,
            None,
            null(),
            &mut manager,
        ))?;
        let manager = Manager(manager);
        ok(AuthzInitializeContextFromToken(
            0,
            token.as_raw_handle(),
            manager.0,
            null(),
            LUID::default(),
            null(),
            &mut local,
        ))?;
        let local = Context(local);
        let group = SID_AND_ATTRIBUTES {
            Sid: sid.as_mut_ptr().cast(),
            Attributes: SE_GROUP_ENABLED as u32,
        };
        ok(CreateWellKnownSid(
            WinNetworkSid,
            null_mut(),
            group.Sid,
            &mut size,
        ))?;
        ok(AuthzAddSidsToContext(
            local.0,
            &group,
            1,
            null(),
            0,
            &mut network,
        ))?;
        let network = Context(network);
        access("authz-local", &local, &product, 0)?;
        access("authz-network", &network, &product, ERROR_ACCESS_DENIED)?;
        access("authz-grant", &network, grant, 0)
    }
}
