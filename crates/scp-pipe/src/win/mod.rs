pub(crate) mod dir;
mod discovery;
pub(crate) mod lock;
mod open;
mod security;
mod token;
mod volume;

use crate::Error;
use std::os::windows::io::OwnedHandle as Handle;
use windows_sys::Win32::Foundation::{ERROR_ACCESS_DENIED, GetLastError};

#[cfg(feature = "fixtures")]
pub mod fixtures {
    pub use super::lock::{Step, set_step_hook};
    /// Check a pipe handle against a supplied user SID.
    pub use super::security::pipe as check_pipe;
    /// Check a live process against a supplied identity and retain its handle.
    pub use super::token::{Peer, peer};
    pub use crate::identity::Identity;
}

fn last_error() -> u32 {
    // SAFETY: Reads only this thread's last error.
    unsafe { GetLastError() }
}

fn state(object: &str, reason: &str) -> Error {
    Error::State(format!("{object}: {reason}"))
}

fn state_error(object: &str, code: u32) -> Error {
    if code == ERROR_ACCESS_DENIED {
        state(object, "access denied")
    } else {
        let error = std::io::Error::from_raw_os_error(code as i32);
        state(object, &error.to_string())
    }
}
