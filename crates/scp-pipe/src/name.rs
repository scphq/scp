use crate::ParseError;
use sha2::{Digest, Sha256};
use std::fmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RunId(u128);

impl RunId {
    pub fn from_bytes(bytes: [u8; 16]) -> Self {
        Self(u128::from_be_bytes(bytes))
    }

    pub fn parse(text: &str) -> Result<Self, ParseError> {
        if text.len() != 32 || !text.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
            return Err(ParseError::RunId);
        }
        u128::from_str_radix(text, 16)
            .map(Self)
            .map_err(|_| ParseError::RunId)
    }
}

impl fmt::Display for RunId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:032x}", self.0)
    }
}

pub fn pipe_name(sid: &[u8], dir: &[u8], run: &RunId) -> String {
    let sid = Sha256::digest(sid);
    let dir = Sha256::digest(dir);
    format!(r"\\.\pipe\scp-{sid:x}-{dir:x}-{run}")
}

const PREFIX: &str = r"\\?\Volume{";

fn split_volume(path: &str) -> Result<(&str, &str), ParseError> {
    let (guid, rest) = path
        .strip_prefix(PREFIX)
        .and_then(|path| path.split_once(r"}\"))
        .ok_or(ParseError::Directory)?;
    if guid.len() != 36 {
        return Err(ParseError::Directory);
    }
    for (i, byte) in guid.bytes().enumerate() {
        let valid = match i {
            8 | 13 | 18 | 23 => byte == b'-',
            _ => byte.is_ascii_hexdigit(),
        };
        if !valid {
            return Err(ParseError::Directory);
        }
    }
    Ok((guid, rest))
}

#[cfg(any(windows, test))]
pub(crate) fn volume_root(path: &[u16]) -> bool {
    String::from_utf16(path).is_ok_and(|s| split_volume(&s).is_ok_and(|(_, rest)| rest.is_empty()))
}

pub fn directory_bytes(final_path: &[u16]) -> Result<Vec<u8>, ParseError> {
    let path = String::from_utf16(final_path).map_err(|_| ParseError::Directory)?;
    let (guid, rest) = split_volume(&path)?;
    let rest = rest.strip_suffix('\\').unwrap_or(rest);
    if rest.is_empty() || rest.contains('\0') {
        return Err(ParseError::Directory);
    }
    let guid = guid.to_ascii_lowercase();
    Ok([PREFIX, &guid, r"}\", rest].concat().into_bytes())
}

#[test]
fn only_bare_volume_roots() {
    let root = r"\\?\Volume{abcdef01-2345-6789-ABCD-EF0123456789}\";
    for (path, expected) in [
        (root.to_owned(), true),
        (root.replace('9', "g"), false),
        (root.trim_end_matches('\\').to_owned(), false),
        (format!("{root}folder"), false),
        (format!("{root}\\"), false),
        (r"C:\".to_owned(), false),
    ] {
        assert_eq!(
            volume_root(&path.encode_utf16().collect::<Vec<_>>()),
            expected
        );
    }
}
