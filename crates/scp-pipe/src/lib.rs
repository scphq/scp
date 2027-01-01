//! Windows named pipes for the local SCP broker.
//! Off Windows, only pipe names and discovery records are available.

#[cfg(any(windows, test))]
mod descriptor;
#[cfg(any(windows, test))]
mod discovery;
#[cfg(any(windows, test))]
mod error;
#[cfg(any(windows, test))]
mod identity;
#[cfg(any(windows, test))]
mod instances;
mod name;
#[cfg(any(windows, test))]
mod path;
#[cfg(any(windows, test))]
mod publication;
mod record;
#[cfg(any(windows, test))]
mod status;
#[cfg(windows)]
mod win;

#[cfg(any(windows, test))]
pub use error::Error;
pub use name::{RunId, directory_bytes, pipe_name};
pub use record::{Holder, encode_publication, parse_publication};
#[cfg(windows)]
pub use win::conn::Conn;
#[cfg(windows)]
pub use win::dial::dial;
#[cfg(windows)]
pub use win::dir::{FileOptions, PrivateDir, PrivateFile, existing_state_dir, state_dir};
#[cfg(all(windows, feature = "fixtures"))]
pub use win::fixtures;
#[cfg(windows)]
pub use win::listener::Listener;
#[cfg(windows)]
pub use win::lock::{Acquired, RunLock};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ParseError {
    RunId,
    Directory,
    Holder,
    Publication,
}

impl std::fmt::Display for ParseError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::RunId => "invalid run ID",
            Self::Directory => "invalid final directory path",
            Self::Holder => "invalid broker lock record",
            Self::Publication => "invalid broker publication",
        })
    }
}

impl std::error::Error for ParseError {}
