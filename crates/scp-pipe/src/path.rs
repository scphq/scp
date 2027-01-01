pub(crate) const PUBLICATION: &str = "broker.pipe";

#[derive(Clone, Copy, Debug, Default)]
pub enum FileOptions {
    #[default]
    Read,
    ReadSharedDelete,
    ReadWrite,
    OpenOrCreate,
    CreateNew,
    Remove,
}

impl FileOptions {
    pub(crate) fn publication_reader(self, name: &str) -> bool {
        matches!(self, Self::Read | Self::ReadSharedDelete)
            && name.eq_ignore_ascii_case(PUBLICATION)
    }

    pub(crate) fn share_delete(self, name: &str) -> bool {
        matches!(self, Self::ReadSharedDelete) || self.publication_reader(name)
    }
}

pub(crate) fn parse(input: &[u16]) -> Option<(char, Vec<String>)> {
    if input.len() > 240 {
        return None;
    }
    let path = String::from_utf16(input).ok()?;
    let [drive, b':', b'\\' | b'/', ..] = path.as_bytes() else {
        return None;
    };
    if !drive.is_ascii_alphabetic() {
        return None;
    }
    let rest = &path[3..];
    let rest = rest.strip_suffix(['\\', '/']).unwrap_or(rest);
    let mut parts = Vec::new();
    for part in rest.split(['\\', '/']) {
        if !valid_component(part) {
            return None;
        }
        parts.push(part.to_owned());
    }
    Some((char::from(*drive), parts))
}

pub(crate) fn valid_component(part: &str) -> bool {
    if part.is_empty()
        || part.ends_with([' ', '.'])
        || part.chars().any(char::is_control)
        || part.contains(['\\', '/', ':', '<', '>', '"', '|', '?', '*'])
    {
        return false;
    }
    let stem = part.split_once('.').map_or(part, |(stem, _)| stem);
    let stem = stem.trim_end_matches(' ').to_ascii_uppercase();
    if matches!(
        stem.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$" | "CLOCK$"
    ) {
        return false;
    }
    let port = stem
        .strip_prefix("COM")
        .or_else(|| stem.strip_prefix("LPT"));
    !matches!(
        port,
        Some("0" | "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³")
    )
}

pub(crate) fn file_links(standard: u32, details: u32) -> u32 {
    if standard > 1 || details > 1 {
        standard.max(details)
    } else {
        standard.min(details)
    }
}

#[derive(Clone, Copy)]
pub(crate) struct Entry {
    pub disk: bool,
    pub device: bool,
    pub reparse: bool,
    pub directory: bool,
    pub pending: bool,
    pub links: u32,
}

impl Entry {
    pub(crate) fn check(self, directory: bool, publication: bool) -> Result<bool, &'static str> {
        if self.reparse {
            return Err("reparse point");
        }
        if !self.disk || self.device || self.directory != directory {
            return Err("wrong object type");
        }
        if !directory && publication && self.links <= 1 && (self.pending || self.links == 0) {
            return Ok(false);
        }
        if self.pending {
            return Err("pending deletion");
        }
        if self.links == 0 || (!directory && self.links != 1) {
            return Err("expected one file link");
        }
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opened_entries() {
        let file = Entry {
            disk: true,
            device: false,
            reparse: false,
            directory: false,
            pending: false,
            links: 1,
        };
        let dir = Entry {
            directory: true,
            ..file
        };
        for (entry, directory, result) in [
            (file, false, Ok(true)),
            (dir, true, Ok(true)),
            (dir, false, Err("wrong object type")),
            (file, true, Err("wrong object type")),
            (
                Entry {
                    disk: false,
                    ..file
                },
                false,
                Err("wrong object type"),
            ),
            (
                Entry {
                    device: true,
                    ..file
                },
                false,
                Err("wrong object type"),
            ),
            (
                Entry {
                    pending: true,
                    ..file
                },
                false,
                Err("pending deletion"),
            ),
            (
                Entry {
                    reparse: true,
                    ..file
                },
                false,
                Err("reparse point"),
            ),
            (
                Entry {
                    reparse: true,
                    ..dir
                },
                true,
                Err("reparse point"),
            ),
            (
                Entry { links: 0, ..file },
                false,
                Err("expected one file link"),
            ),
            (
                Entry { links: 2, ..file },
                false,
                Err("expected one file link"),
            ),
        ] {
            assert_eq!(entry.check(directory, false), result);
        }
    }

    #[test]
    fn publication_reads() {
        use FileOptions::*;
        for (first, second, expected) in [(0, 0, 0), (0, 1, 0), (1, 1, 1), (0, 2, 2), (1, 2, 2)] {
            assert_eq!(file_links(first, second), expected);
            assert_eq!(file_links(second, first), expected);
        }
        for (options, name, reader, shared) in [
            (Read, PUBLICATION, true, true),
            (ReadSharedDelete, "BROKER.PIPE", true, true),
            (Read, "broker.lock", false, false),
            (ReadSharedDelete, "broker.lock", false, true),
            (ReadWrite, PUBLICATION, false, false),
            (Remove, PUBLICATION, false, false),
            (OpenOrCreate, PUBLICATION, false, false),
            (CreateNew, PUBLICATION, false, false),
        ] {
            assert_eq!(options.publication_reader(name), reader);
            assert_eq!(options.share_delete(name), shared);
        }
        for (pending, links, expected) in [
            (false, 0, Some(false)),
            (false, 1, Some(true)),
            (true, 0, Some(false)),
            (true, 1, Some(false)),
            (false, 2, None),
            (true, 2, None),
        ] {
            let file = Entry {
                disk: true,
                device: false,
                reparse: false,
                directory: false,
                pending,
                links,
            };
            assert_eq!(file.check(false, true).ok(), expected);
            assert_eq!(file.check(false, false).is_ok(), !pending && links == 1);
            let dir = Entry {
                directory: true,
                ..file
            };
            assert_eq!(dir.check(true, false).is_ok(), !pending && links > 0);
        }
    }

    fn wide(path: &str) -> Vec<u16> {
        path.encode_utf16().collect()
    }

    #[test]
    fn drive_paths() {
        let limit = format!("{}x", "🦀".repeat(118));
        let accept = |drive, parts: &[&str]| {
            let parts = parts.iter().map(|s| s.to_string()).collect::<Vec<_>>();
            Some((drive, parts))
        };
        let mut cases = vec![
            (wide(r"C:\scp"), accept('C', &["scp"])),
            (wide("z:/SCP/"), accept('z', &["SCP"])),
            (
                wide(r"D:\PROGRA~1/Ω\Scp\"),
                accept('D', &["PROGRA~1", "Ω", "Scp"]),
            ),
            (wide(r"E:\a b\.scp"), accept('E', &["a b", ".scp"])),
            (
                wide(r"C:\COM10\LPT\NULx"),
                accept('C', &["COM10", "LPT", "NULx"]),
            ),
            (wide(&format!("C:/{limit}")), accept('C', &[&limit])),
            (wide(&format!("C:/{limit}/")), None),
            (vec![67, 58, 92, 0xd800], None),
            (vec![67, 58, 92, 0xdc00], None),
        ];
        for path in [
            "",
            "scp",
            "C:",
            "C:scp",
            "1:/scp",
            "é:/scp",
            "CC:/scp",
            r"\scp",
            "/scp",
            r"\\host\share\scp",
            "//host/share/scp",
            r"\\?\C:\scp",
            r"\\.\C:\scp",
            r"\??\C:\scp",
            r"C:\",
            "C:/",
            r"C:\.\scp",
            "C:/a/../scp",
            r"C:\\scp",
            r"C:\a\\scp",
            r"C:\scp\/",
            "C:/scp//",
            "C:/scp:stream",
            "C:/a:/scp",
            "C:/a /scp",
            "C:/a./scp",
            "C:/scp ",
            "C:/scp.",
        ] {
            cases.push((wide(path), None));
        }
        for c in "\0\t\n\u{1f}\u{7f}\u{85}<>\"|?*".chars() {
            cases.push((wide(&format!("C:/a{c}b")), None));
        }
        let mut devices = vec!["con", "PrN", "aux", "NUL", "conin$", "ConOut$", "clock$"]
            .into_iter()
            .map(String::from)
            .collect::<Vec<_>>();
        for digit in "0123456789¹²³".chars() {
            devices.push(format!("cOm{digit}"));
            devices.push(format!("LpT{digit}"));
        }
        for device in devices {
            for suffix in ["", ".txt", "  .txt.bak"] {
                cases.push((wide(&format!("C:/{device}{suffix}/scp")), None));
            }
        }
        for (input, expected) in cases {
            let path = String::from_utf16_lossy(&input);
            assert_eq!(parse(&input), expected, "path {path:?}");
        }
    }
}
