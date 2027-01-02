use super::{Handle, dial, listener};
use crate::descriptor::Kind;
use crate::{Acquired, Error, Listener, PrivateDir, RunId, RunLock};
use std::io;
use std::ptr::null_mut;
use std::time::Instant;
use windows_sys::Win32::Foundation::LocalFree;
use windows_sys::Win32::Security::Authorization::{
    ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};

/// Use the same anonymous, overlapped open as dial with a chosen access mask.
pub use super::dial::open_client;
/// Observe the server process ID or Windows error from each dial query.
pub use super::dial::set_server_pid_hook;
pub use super::dial::{DialStep, set_dial_hook};
/// Observe each process lookup during discovery.
pub use super::discovery::set_lookup_hook;
/// Borrow the idle instance to count connections before peer filtering.
pub use super::listener::with_waiting;
/// Observe publication and crash boundaries.
pub use super::lock::{Step, set_step_hook};
/// Check a pipe handle against a supplied user SID.
pub use super::security::{pipe as check_pipe, set_refusal_hook};
/// Check a live process against a supplied identity and retain its handle.
pub use super::token::{Peer, peer};
/// Supply the expected token facts to peer.
pub use crate::identity::Identity;

/// Return the aligned bytes used by state creation.
pub fn state_descriptor(user: &[u8], directory: bool) -> io::Result<Vec<u32>> {
    let kind = if directory {
        Kind::Directory
    } else {
        Kind::File
    };
    kind.build(user).map_err(io::Error::other)
}

/// Acquire and bind a known run without publishing it.
pub fn bind_fixed(dir: &PrivateDir, deadline: Instant, run: RunId) -> Result<Listener, Error> {
    match RunLock::acquire_with(dir, deadline, || Ok(run))? {
        Acquired::Ours(lock) => Listener::bind(&lock),
        Acquired::Held(_) => Err(Error::InUse),
    }
}

/// Release the lock byte without closing the broker.
pub fn release_lock(lock: &RunLock) -> Result<(), Error> {
    lock.release_byte()
}

/// Force loss of every server instance, including pending and accepted connections.
pub fn zero_instances(listener: &Listener) -> Result<(), Error> {
    listener.lose_instances()
}

/// Open a raw client with explicit file flags and SQOS bits, including zero for the control.
pub fn raw_client(name: &str, access: u32, flags: u32, sqos: u32) -> io::Result<Handle> {
    dial::open(name, access, flags | sqos)
}

/// Create an independent server with chosen open flags, pipe mode and SDDL.
pub fn raw_server(name: &str, flags: u32, mode: u32, sddl: &str) -> io::Result<Handle> {
    let text: Vec<_> = sddl.encode_utf16().chain([0]).collect();
    let mut sd = null_mut();
    // SAFETY: The input is terminated and sd receives a system-allocated descriptor.
    let ok = unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            text.as_ptr(),
            SDDL_REVISION_1,
            &mut sd,
            null_mut(),
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: Conversion succeeded and the descriptor stays allocated through pipe creation.
    unsafe {
        let handle = listener::create(name, flags, mode, sd);
        LocalFree(sd);
        handle
    }
}

/// Judge the real handle with simulated lock and pipe process IDs.
pub fn check_server(
    handle: &Handle,
    sid: &[u8],
    expected: u32,
    observed: u32,
) -> Result<(), Error> {
    dial::check_server(handle, sid, expected, |_| Ok(observed))
}
