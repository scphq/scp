//! Windows named pipes for the local SCP broker.
//! Off Windows, only pipe names and discovery records are available.

mod name;
#[cfg(test)]
mod path;
mod record;

pub use name::{RunId, directory_bytes, pipe_name};
pub use record::{Holder, encode_publication, parse_publication};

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
