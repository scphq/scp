//! Inputs for a negotiated hub launch. Only the harness and modes leave this machine.

use std::ffi::CString;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::Path;

use scp_core::harness_path::is_windows_transcript;

use crate::claims::{harness_session, valid_harness};
use crate::core::{Core, text};
use crate::store::Row;

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct ChatSource {
    pub handle: String,
    pub incarnation: String,
    pub harness: String,
    pub session: Option<String>,
    pub cwd: Option<String>,
    pub transcript: Option<String>,
    file: Option<(u64, u64)>,
    revived: bool,
}

fn accessible(path: &Path, mode: libc::c_int) -> bool {
    CString::new(path.as_os_str().as_bytes())
        .is_ok_and(|path| unsafe { libc::access(path.as_ptr(), mode) == 0 })
}

fn launcher(command: &[String]) -> bool {
    let Some(program) = command.first().filter(|s| !s.is_empty()) else {
        return false;
    };
    let executable = |path: &Path| path.is_file() && accessible(path, libc::X_OK);
    if program.contains('/') {
        return executable(Path::new(program));
    }
    let path = std::env::var_os("PATH").unwrap_or_default();
    std::env::split_paths(&path).any(|dir| executable(&dir.join(program)))
}

fn history(path: &str) -> Option<(u64, u64)> {
    let path = Path::new(path);
    if !path.is_absolute() {
        return None;
    }
    let meta = path.metadata().ok()?;
    (meta.is_file() && meta.len() > 0 && accessible(path, libc::R_OK))
        .then(|| (meta.dev(), meta.ino()))
}

fn session_log(path: &str, session: &str, windows: bool) -> bool {
    if windows {
        return is_windows_transcript(path, session);
    }
    path.starts_with('/')
        && path.encode_utf16().count() <= 4096
        && !path.bytes().any(|b| b.is_ascii_control())
        && path.ends_with(&format!("/{session}.jsonl"))
}

fn claude(harness: &str) -> bool {
    harness == "claude" || harness.starts_with("claude-")
}

impl ChatSource {
    pub fn modes(&self) -> &'static [&'static str] {
        match (
            claude(&self.harness) && self.session.is_some(),
            self.file.is_some(),
        ) {
            (true, true) => &["fork", "seeded"],
            (true, false) => &["fork"],
            (false, true) => &["seeded"],
            (false, false) => &[],
        }
    }
}

impl Core {
    pub(crate) fn obj_chat_source(&self, row: &Row, incarnation: &str) -> Option<ChatSource> {
        let (holder, _) = incarnation.split_once('.')?;
        if holder.is_empty()
            || text(row, "kind") != Some("agent")
            || !self.local_row(row)
            || crate::world::is_gone(row)
        {
            return None;
        }
        let live = text(row, "harness_session");
        let revive = if live.is_none() {
            crate::hibernate::revive_record(text(row, "wake_ref"))
        } else {
            None
        };
        // A revive record proves no association with a transcript left on the row.
        let (harness, session, cwd, transcript) = match &revive {
            Some(record) => (
                record["harness"].as_str()?,
                record["session"].as_str(),
                record["cwd"].as_str(),
                None,
            ),
            None => (
                text(row, "harness")?,
                live,
                text(row, "cwd"),
                text(row, "harness_transcript").filter(|path| {
                    live.is_none_or(|session| session_log(path, session, cfg!(windows)))
                }),
            ),
        };
        if !valid_harness(harness)
            || !(claude(harness)
                || matches!(
                    harness,
                    "codex" | "agy" | "grok" | "pi" | "opencode" | "muse"
                ))
            || session.is_some_and(|s| !harness_session(s))
            || (session.is_none() && transcript.is_none())
        {
            return None;
        }
        let source = ChatSource {
            handle: text(row, "handle")?.to_owned(),
            incarnation: incarnation.to_owned(),
            harness: harness.to_owned(),
            session: session.map(str::to_owned),
            cwd: cwd.map(str::to_owned),
            transcript: transcript.map(str::to_owned),
            file: transcript.and_then(history),
            revived: revive.is_some(),
        };
        if source.modes().is_empty()
            || !launcher(self.obj.chat_command.as_deref()?)
            || cwd.is_some_and(|dir| {
                let path = Path::new(dir);
                !path.is_dir() || !accessible(path, libc::X_OK)
            })
        {
            return None;
        }
        Some(source)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    #[test]
    fn session_log_paths() {
        let cases: Vec<Value> = serde_json::from_str(include_str!(
            "../../../../packages/core/src/testing/fixtures/harness-transcripts.json"
        ))
        .unwrap();
        assert!(!cases.is_empty());
        for case in cases {
            let path = case["path"].as_str().unwrap();
            let session = case["session"].as_str().unwrap();
            for (windows, key) in [(true, "win32"), (false, "posix_limited")] {
                assert_eq!(case[key], session_log(path, session, windows), "{case}");
            }
        }
    }

    #[test]
    fn session_log_limit_counts_utf16_units() {
        for (root, windows) in [("C:/", true), ("/", false)] {
            let padding = "a".repeat(4096 - root.len() - 2 - "/s.jsonl".len());
            let path = format!("{root}📂{padding}/s.jsonl");
            assert!(session_log(&path, "s", windows));
            assert!(!session_log(&path.replace('📂', "📂a"), "s", windows));
        }
    }
}
