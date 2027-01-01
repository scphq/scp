pub(crate) mod conn;
pub(crate) mod dial;
pub(crate) mod dir;
mod discovery;
#[cfg(feature = "fixtures")]
pub mod fixtures;
pub(crate) mod listener;
pub(crate) mod lock;
mod open;
mod overlapped;
mod security;
mod token;
mod volume;

use crate::Error;
use std::os::windows::io::OwnedHandle as Handle;
use windows_sys::Win32::Foundation::{ERROR_ACCESS_DENIED, GetLastError};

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
