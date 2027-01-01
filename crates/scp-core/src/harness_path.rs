/// Accepts drive-absolute paths on Windows and paths starting with `/` elsewhere.
pub fn is_harness_path(path: &str, windows: bool) -> bool {
    if !windows {
        return path.starts_with('/');
    }
    matches!(path.as_bytes(), [drive, b':', b'\\' | b'/', ..] if drive.is_ascii_alphabetic())
}

fn device_name(session: &str) -> bool {
    let stem = session.split('.').next().unwrap_or_default();
    let upper = stem.to_ascii_uppercase();
    matches!(upper.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || matches!(
            upper.as_bytes(),
            [b'C', b'O', b'M', b'1'..=b'9'] | [b'L', b'P', b'T', b'1'..=b'9']
        )
}

/// Accepts a drive-absolute `<session>.jsonl`. Excludes `:` and DOS device names in the session
/// to avoid alternate data streams and devices.
pub fn is_windows_transcript(path: &str, session: &str) -> bool {
    let name = path.rsplit(['/', '\\']).next().unwrap_or_default();
    is_harness_path(path, true)
        && path.encode_utf16().count() <= 4096
        && !path.bytes().any(|b| b.is_ascii_control())
        && !session.contains(['/', '\\', ':'])
        && !device_name(session)
        && name.strip_suffix(".jsonl") == Some(session)
}

/// Accepts drive-absolute paths that resolve to the drive root after `.` and `..`.
pub fn is_drive_root(path: &str) -> bool {
    if !is_harness_path(path, true) {
        return false;
    }
    let mut depth = 0usize;
    for part in path[3..].split(['/', '\\']) {
        match part {
            "" | "." => {}
            ".." => depth = depth.saturating_sub(1),
            _ => depth += 1,
        }
    }
    depth == 0
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    #[test]
    fn harness_paths_and_drive_roots() {
        let cases: Vec<Value> = serde_json::from_str(include_str!(
            "../../../packages/core/src/testing/fixtures/harness-paths.json"
        ))
        .unwrap();
        assert!(!cases.is_empty());
        for case in cases {
            let path = case["path"].as_str().unwrap();
            assert_eq!(case["posix"], path.starts_with('/'), "{case}");
            assert_eq!(case["posix"], is_harness_path(path, false), "{case}");
            assert_eq!(case["win32"], is_harness_path(path, true), "{case}");
            assert_eq!(case["root"], is_drive_root(path), "{case}");
        }
    }

    #[test]
    fn windows_transcript_names() {
        let cases: Vec<Value> = serde_json::from_str(include_str!(
            "../../../packages/core/src/testing/fixtures/harness-transcripts.json"
        ))
        .unwrap();
        assert!(!cases.is_empty());
        for case in cases {
            let path = case["path"].as_str().unwrap();
            let session = case["session"].as_str().unwrap();
            assert_eq!(
                case["win32"],
                is_windows_transcript(path, session),
                "{case}"
            );
        }
    }

    #[test]
    fn windows_transcript_limit_counts_utf16_units() {
        let padding = "a".repeat(4096 - "C:/📂/s.jsonl".encode_utf16().count());
        let path = format!("C:/📂{padding}/s.jsonl");
        assert!(is_windows_transcript(&path, "s"));
        assert!(!is_windows_transcript(&path.replace('📂', "📂a"), "s"));
    }
}
