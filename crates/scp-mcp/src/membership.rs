//! Whether a harness session is on the relay now, from the marker the broker leaves for it.

use crate::Membership;
use crate::identity::{read_owned_file, relay_dir};
use crate::ps::{Env, join};
use scp_core::protocol::CLI_NAME;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::io::{self, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};

/// what the broker last decided about a harness session: whether it joined or left, and the handle it goes by
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionMarker {
    pub joined: bool,
    pub handle: Option<String>,
}

fn marker_path(dir: &str, session: &str) -> String {
    let hash = hex::encode(Sha256::digest(session.as_bytes()));
    join(&[dir, "sessions", &format!("{}.json", &hash[..32])])
}

pub fn read_session_marker(dir: &str, session: &str) -> Option<SessionMarker> {
    let value: Value =
        serde_json::from_str(&read_owned_file(&marker_path(dir, session)).ok()?).ok()?;
    let joined = value.get("joined")?.as_bool()?;
    Some(SessionMarker {
        joined,
        handle: value
            .get("handle")
            .and_then(Value::as_str)
            .map(String::from),
    })
}

/// records the broker's decision for a harness session, written aside and renamed into place so a reader never sees part of it
pub fn write_session_marker(dir: &str, session: &str, marker: &SessionMarker) -> io::Result<()> {
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(join(&[dir, "sessions"]))?;
    let path = marker_path(dir, session);
    let temp = format!("{path}.{}.tmp", hex::encode(rand::random::<[u8; 16]>()));
    let mut value = json!({ "joined": marker.joined });
    if let Some(handle) = &marker.handle {
        value["handle"] = Value::String(handle.clone());
    }
    let written = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&temp)
        .and_then(|mut file| file.write_all(value.to_string().as_bytes()))
        .and_then(|()| std::fs::rename(&temp, &path));
    if written.is_err() {
        let _ = std::fs::remove_file(&temp);
    }
    written
}

/// how hooked sessions join: manual only when the config says so; auto when unset or unreadable
pub fn manual_join(env: &Env) -> bool {
    config_is(env, "join", "manual")
}

pub fn code_handles(env: &Env) -> bool {
    config_is(env, "handles", "code")
}

fn config_is(env: &Env, key: &str, expected: &str) -> bool {
    let nonempty = |key: &str| env.get(key).filter(|v| !v.is_empty());
    let base = match (nonempty("XDG_CONFIG_HOME"), nonempty("HOME")) {
        (Some(config), _) => config.clone(),
        (None, Some(home)) => join(&[home, ".config"]),
        (None, None) => return false,
    };
    let Ok(text) = read_owned_file(&join(&[&base, "scp", "config.json"])) else {
        return false;
    };
    serde_json::from_str::<Value>(&text)
        .is_ok_and(|config| config.get(key).and_then(Value::as_str) == Some(expected))
}

/// whether a harness session is on the relay now: off it after a leave, or in manual join mode before a join; else the handle it joined
/// under
pub fn membership(env: &Env, session: &str, dir: Option<&str>) -> Membership {
    if env.get("SCP_OBJ_CHAT").is_some_and(|chat| !chat.is_empty()) {
        return Membership::Dark("a side chat's harness stays off the relay".into());
    }
    let dir = dir.map(String::from).unwrap_or_else(|| relay_dir(env));
    let marker = read_session_marker(&dir, session);
    if marker.as_ref().is_some_and(|m| !m.joined) {
        return Membership::Dark(format!(
            "this session left the relay; {CLI_NAME} join (or relay_join) joins it again"
        ));
    }
    if marker.is_none() && manual_join(env) {
        return Membership::Dark(format!(
            "this session has not joined the relay; {CLI_NAME} join <name> (or relay_join) joins it"
        ));
    }
    Membership::Joined(marker.and_then(|m| m.handle).filter(|h| !h.is_empty()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn only_a_readable_owned_config_can_select_code_handles() {
        let root = std::env::temp_dir().join(format!("scp-mcp-handles-{}", std::process::id()));
        let path = root.join("scp/config.json");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let env = Env::from([("XDG_CONFIG_HOME".into(), root.to_str().unwrap().into())]);
        assert!(!code_handles(&Env::new()));
        assert!(!code_handles(&env));
        let fixture: Value = serde_json::from_str(include_str!(
            "../../../packages/cli/src/testing/fixtures/handles.json"
        ))
        .unwrap();
        for case in fixture["config"].as_array().unwrap() {
            fs::write(&path, case["text"].as_str().unwrap()).unwrap();
            assert_eq!(code_handles(&env), case["mode"] == "code", "{case}");
        }
        fs::write(&path, r#"{"handles":"code"}"#).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o000)).unwrap();
        if fs::read(&path).is_err() {
            assert!(!code_handles(&env));
        }
        fs::remove_file(&path).unwrap();
        fs::create_dir(&path).unwrap();
        assert!(!code_handles(&env));
        fs::remove_dir(&path).unwrap();
        let target = root.join("target");
        fs::write(&target, r#"{"handles":"code"}"#).unwrap();
        std::os::unix::fs::symlink(target, path).unwrap();
        assert!(!code_handles(&env));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn markers_and_join_mode() {
        let root = std::env::temp_dir().join(format!("scp-mcp-member-{}", std::process::id()));
        let dir = root.join("state");
        let home = root.join("home");
        fs::create_dir_all(dir.join("sessions")).unwrap();
        fs::create_dir_all(home.join(".config/scp")).unwrap();
        let mut env = Env::new();
        env.insert("HOME".into(), home.to_str().unwrap().into());
        env.insert("SCP_DIR".into(), dir.to_str().unwrap().into());
        assert_eq!(membership(&env, "pid:1:x", None), Membership::Joined(None));
        let mut chat = env.clone();
        chat.insert("SCP_OBJ_CHAT".into(), "chat_1".into());
        assert_eq!(
            membership(&chat, "pid:1:x", None),
            Membership::Dark("a side chat's harness stays off the relay".into())
        );
        fs::write(home.join(".config/scp/config.json"), r#"{"join":"manual"}"#).unwrap();
        assert!(
            matches!(membership(&env, "pid:1:x", None), Membership::Dark(text) if text.contains("has not joined"))
        );
        let path = marker_path(dir.to_str().unwrap(), "pid:1:x");
        fs::write(&path, r#"{"joined":true,"handle":"named"}"#).unwrap();
        assert_eq!(
            membership(&env, "pid:1:x", None),
            Membership::Joined(Some("named".into()))
        );
        write_session_marker(
            dir.to_str().unwrap(),
            "pid:1:x",
            &SessionMarker {
                joined: false,
                handle: Some("named".into()),
            },
        )
        .unwrap();
        assert_eq!(
            read_session_marker(dir.to_str().unwrap(), "pid:1:x"),
            Some(SessionMarker {
                joined: false,
                handle: Some("named".into())
            })
        );
        assert_eq!(
            membership(&env, "pid:1:x", None),
            Membership::Dark(
                "this session left the relay; swarm join (or relay_join) joins it again".into()
            )
        );
        fs::remove_dir_all(&root).unwrap();
    }
}
