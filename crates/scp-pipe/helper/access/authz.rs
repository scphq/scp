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

fn access(key: &str, context: &Result<Context>, sd: &Result<Descriptor>, expected: u32) {
    let want = format!("code {expected}");
    let (context, sd) = match (context, sd) {
        (Ok(context), Ok(sd)) => (context, sd),
        (Err(context), Err(sd)) => {
            let errors = format!("{context}, GetSecurityInfo: {sd}");
            return check(key, false, want, errors);
        }
        (Err(error), _) => return check(key, false, want, error),
        (_, Err(error)) => return check(key, false, want, format!("GetSecurityInfo: {error}")),
    };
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
    let result = unsafe {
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
        ))
    };
    if let Err(error) = result {
        return check(key, false, want, format!("AuthzAccessCheck: {error}"));
    }
    let full = granted & rights == rights;
    check(
        key,
        code == expected && full == (expected == 0),
        want,
        format!("code {code} granted={granted:#x} requested={rights:#x}"),
    );
}

fn manager() -> Result<Manager> {
    let mut manager = null_mut();
    // SAFETY: The output is writable and no callback or audit data is supplied.
    unsafe {
        ok(AuthzInitializeResourceManager(
            AUTHZ_RM_FLAG_NO_AUDIT,
            None,
            None,
            None,
            null(),
            &mut manager,
        ))
        .map_err(|e| format!("AuthzInitializeResourceManager: {e}"))?;
    }
    Ok(Manager(manager))
}

fn local(manager: &Result<Manager>) -> Result<Context> {
    let manager = manager.as_ref().map_err(ToString::to_string)?;
    let token = token::open(TOKEN_QUERY).map_err(|e| format!("OpenProcessToken: {e}"))?;
    let mut local = null_mut();
    // SAFETY: The token is live for initialization and the manager outlives both contexts.
    unsafe {
        ok(AuthzInitializeContextFromToken(
            0,
            token.as_raw_handle(),
            manager.0,
            null(),
            LUID::default(),
            null(),
            &mut local,
        ))
        .map_err(|e| format!("AuthzInitializeContextFromToken: {e}"))?;
    }
    Ok(Context(local))
}

fn network(
    local: &Result<Context>,
    sid: &mut [u32; SECURITY_MAX_SID_SIZE as usize / 4],
) -> Result<Context> {
    let local = local.as_ref().map_err(ToString::to_string)?;
    let mut network = null_mut();
    let mut size = SECURITY_MAX_SID_SIZE;
    // SAFETY: The local context is live and the aligned SID buffer outlives both contexts.
    unsafe {
        let group = SID_AND_ATTRIBUTES {
            Sid: sid.as_mut_ptr().cast(),
            Attributes: SE_GROUP_ENABLED as u32,
        };
        ok(CreateWellKnownSid(
            WinNetworkSid,
            null_mut(),
            group.Sid,
            &mut size,
        ))
        .map_err(|e| format!("CreateWellKnownSid: {e}"))?;
        ok(AuthzAddSidsToContext(
            local.0,
            &group,
            1,
            null(),
            0,
            &mut network,
        ))
        .map_err(|e| format!("AuthzAddSidsToContext: {e}"))?;
    }
    Ok(Context(network))
}

pub fn verify(pipe: &OwnedHandle, grant: &Result<Descriptor>) {
    let product = pipe_descriptor(pipe);
    let manager = manager();
    let mut sid = [0u32; SECURITY_MAX_SID_SIZE as usize / 4];
    let local = local(&manager);
    let network = network(&local, &mut sid);
    access("authz-local", &local, &product, 0);
    access("authz-network", &network, &product, ERROR_ACCESS_DENIED);
    access("authz-grant", &network, grant, 0);
}
