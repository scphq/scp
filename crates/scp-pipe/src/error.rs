use std::{fmt, io};

#[derive(Debug)]
pub enum Error {
    NotRunning,
    Busy,
    InUse,
    MixedElevation,
    PossiblyMixed,
    Identity,
    State(String),
    Io(io::Error),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotRunning => f.write_str("broker is not running"),
            Self::Busy => f.write_str("broker pipe busy"),
            Self::InUse => f.write_str("broker pipe in use or inaccessible"),
            Self::MixedElevation | Self::PossiblyMixed => {
                if matches!(self, Self::PossiblyMixed) {
                    f.write_str("possible ")?;
                }
                f.write_str("mixed elevation: run both processes in a normal, non-elevated shell")
            }
            Self::Identity => f.write_str("broker identity check failed"),
            Self::State(detail) => {
                write!(f, "broker state is not private: {detail}")?;
                if detail.ends_with(": access denied") {
                    f.write_str(". In a sandboxed shell, use the MCP tools.")?;
                }
                Ok(())
            }
            Self::Io(error) => error.fmt(f),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages() {
        for (error, text) in [
            (Error::NotRunning, "broker is not running"),
            (Error::Busy, "broker pipe busy"),
            (Error::InUse, "broker pipe in use or inaccessible"),
            (
                Error::MixedElevation,
                "mixed elevation: run both processes in a normal, non-elevated shell",
            ),
            (
                Error::PossiblyMixed,
                "possible mixed elevation: run both processes in a normal, non-elevated shell",
            ),
            (Error::Identity, "broker identity check failed"),
            (
                Error::State("directory: wrong owner".into()),
                "broker state is not private: directory: wrong owner",
            ),
            (
                Error::State("file: access denied".into()),
                "broker state is not private: file: access denied. In a sandboxed shell, use the MCP tools.",
            ),
            (Error::Io(io::Error::other("broken pipe")), "broken pipe"),
        ] {
            assert_eq!(error.to_string(), text);
        }
    }
}
