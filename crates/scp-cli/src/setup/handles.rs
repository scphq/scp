use super::files::{exists, rewritable_text};
use super::harness::{claude_version_file, home, manifest_file};
use crate::account::relay::{config_dir, config_file, read_object, write_private_json};
use crate::fleet::json::Json;
use crate::{Fail, usage};
use scp_core::protocol::CLI_NAME;
use scp_mcp::identity::relay_dir;
use scp_mcp::ps::{Env, join};
use std::collections::BTreeSet;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Fresh {
    Existing,
    Code,
    Folder,
}

// Code mode covers Claude Code sessions with swarm hooks and workers started with swarm spawn.
// Codex and other harnesses keep folder names because resume by session id is unavailable in some setups.
// swarm up and swarm setup --write install hooks. Only setup accepts --no-hooks.
fn fresh_handles(found: &[String], token: bool, ci: Option<&str>) -> Fresh {
    if !found.is_empty() {
        return Fresh::Existing;
    }
    if token || !matches!(ci, None | Some("" | "0" | "false")) {
        Fresh::Folder
    } else {
        Fresh::Code
    }
}

fn present(path: &str) -> bool {
    match std::fs::symlink_metadata(path) {
        Ok(_) => true,
        Err(error) => error.kind() != std::io::ErrorKind::NotFound,
    }
}

pub(crate) fn policy_dir() -> String {
    scp_mcp::ps::dirname(&crate::spawn::remote::runners_path(&Env::new()))
}

fn initial_handles(env: &Env, token: bool, policy: Option<&str>) -> Fresh {
    let Ok(config) = config_dir(env) else {
        return Fresh::Existing;
    };
    let mut paths = vec![
        join(&[&config, "config.json"]),
        manifest_file(env),
        claude_version_file(env),
    ];
    let mut defaults = Env::from([("HOME".into(), home(env))]);
    let default = relay_dir(&defaults);
    if let Some(state) = env.get("XDG_STATE_HOME") {
        defaults.insert("XDG_STATE_HOME".into(), state.clone());
    }
    let states = BTreeSet::from([relay_dir(env), relay_dir(&defaults), default]);
    let policy = policy.map_or_else(|| join(&[&home(env), ".config", "scp"]), str::to_owned);
    let mut policies = BTreeSet::from([config, policy]);
    for dir in states {
        for name in ["relay.db", "setup.json", "claude-version"] {
            paths.push(join(&[&dir, name]));
        }
        policies.insert(dir);
    }
    for dir in policies {
        for name in ["policy.json", "wakers.json", "runners.json"] {
            paths.push(join(&[&dir, name]));
        }
    }
    if let Some(path) = env.get("SCP_RUNNERS_FILE").filter(|p| !p.is_empty()) {
        paths.push(path.clone());
    }
    paths.retain(|path| present(path));
    fresh_handles(&paths, token, env.get("CI").map(String::as_str))
}

pub(crate) fn apply_settings(
    env: &Env,
    mode: Option<&str>,
    handles: Option<&str>,
    token: bool,
    policy: Option<&str>,
    out: &dyn Fn(&str),
) -> Result<(), Fail> {
    let fresh = prepare_settings(env, mode, handles, token, policy)?;
    apply_fresh_handles(env, fresh, out)
}

pub(super) fn prepare_settings(
    env: &Env,
    mode: Option<&str>,
    handles: Option<&str>,
    token: bool,
    policy: Option<&str>,
) -> Result<Fresh, Fail> {
    let fresh = if handles.is_some() {
        Fresh::Existing
    } else {
        initial_handles(env, token, policy)
    };
    if mode.is_some() || handles.is_some() {
        set_setup_config(env, mode, handles)?;
    }
    Ok(fresh)
}

fn set_setup_config(env: &Env, mode: Option<&str>, handles: Option<&str>) -> Result<(), Fail> {
    let path = config_file(env, "config.json")?;
    if exists(&path) {
        rewritable_text(&path).map_err(|error| usage(format!("{path}: {error}")))?;
    }
    let mut config = read_object(&path)?.unwrap_or(Json::Obj(Vec::new()));
    if let Some(mode) = mode {
        config.set("join", Json::str(mode));
    }
    if let Some(handles) = handles {
        config.set("handles", Json::str(handles));
    }
    write_private_json(&path, &config)
}

pub(super) fn apply_fresh_handles(env: &Env, fresh: Fresh, out: &dyn Fn(&str)) -> Result<(), Fail> {
    match fresh {
        Fresh::Code => {
            set_setup_config(env, None, Some("code"))?;
            out(&format!(
                "Claude Code sessions with {CLI_NAME} hooks and workers started with {CLI_NAME} spawn get short names like claude-3fa9c2. Other sessions keep folder names. To use folder names for all, run `{CLI_NAME} setup --handles folder --write`."
            ));
        }
        Fresh::Folder => out(&format!(
            "To give Claude Code sessions with {CLI_NAME} hooks and workers started with {CLI_NAME} spawn short names like claude-3fa9c2, run `{CLI_NAME} setup --handles code --write`. Other sessions keep folder names."
        )),
        Fresh::Existing => {}
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::setup::files::make_temp_dir;
    use scp_mcp::membership::code_handles;
    use serde_json::Value;
    use std::cell::RefCell;
    use std::fs;
    use std::path::PathBuf;

    struct Machine {
        root: PathBuf,
        env: Env,
        config: PathBuf,
        policy: String,
    }

    impl Machine {
        fn new() -> Self {
            let base = join(&[&std::env::temp_dir().to_string_lossy(), "handles-"]);
            let home = make_temp_dir(&base).unwrap();
            let root = PathBuf::from(&home);
            let env = Env::from([
                ("HOME".into(), home.clone()),
                ("XDG_CONFIG_HOME".into(), join(&[&home, "config"])),
                ("XDG_STATE_HOME".into(), join(&[&home, "state"])),
                ("SCP_DIR".into(), join(&[&home, "custom"])),
            ]);
            Self {
                config: root.join("config/scp/config.json"),
                policy: join(&[&home, "account", ".config", "scp"]),
                root,
                env,
            }
        }

        fn put(&self, name: &str, text: &str) {
            let path = self.root.join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }

        fn up(&self, token: bool) -> Vec<String> {
            let lines = RefCell::new(Vec::new());
            apply_settings(&self.env, None, None, token, Some(&self.policy), &|line| {
                lines.borrow_mut().push(line.to_owned())
            })
            .unwrap();
            lines.into_inner()
        }
    }

    impl Drop for Machine {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    fn fixture() -> Value {
        serde_json::from_str(include_str!(
            "../../../../packages/cli/src/testing/fixtures/handles.json"
        ))
        .unwrap()
    }

    #[test]
    fn fresh_rule_and_up_agree_on_ci_and_token() {
        for case in fixture()["fresh"].as_array().unwrap() {
            let found: Vec<String> = serde_json::from_value(case["found"].clone()).unwrap();
            let token = case["token"].as_bool().unwrap();
            let ci = case["ci"].as_str();
            let expected = match case["mode"].as_str().unwrap() {
                "code" => Fresh::Code,
                "folder" => Fresh::Folder,
                "existing" => Fresh::Existing,
                _ => panic!("{case}"),
            };
            assert_eq!(fresh_handles(&found, token, ci), expected, "{case}");
            if !found.is_empty() {
                continue;
            }
            let mut m = Machine::new();
            if let Some(ci) = ci {
                m.env.insert("CI".into(), ci.into());
            }
            m.env.insert("SCP_TOKEN".into(), "from-environment".into());
            m.put("config/scp/credentials.json", "{}");
            m.put("config/scp/cloud.json", "{}");
            let lines = m.up(token);
            assert_eq!(lines.len(), 1);
            let code = expected == Fresh::Code;
            let switch = if code { "folder" } else { "code" };
            assert!(lines[0].contains(&format!("--handles {switch} --write")));
            assert_eq!(m.config.exists(), code);
            assert_eq!(code_handles(&m.env), code);
            if code {
                assert!(m.up(false).is_empty());
            }
        }
    }

    #[test]
    fn each_installation_file_alone_preserves_folder_names() {
        let files = [
            "relay.db",
            "setup.json",
            "claude-version",
            "policy.json",
            "wakers.json",
            "runners.json",
        ];
        for (dir, names) in [
            ("custom", &files[..]),
            ("state/scp", &files[..]),
            (".local/state/scp", &files[..]),
            ("config/scp", &files[1..]),
            ("account/.config/scp", &files[3..]),
        ] {
            for file in names {
                let m = Machine::new();
                m.put(&format!("{dir}/{file}"), "");
                assert!(m.up(false).is_empty(), "{dir}/{file}");
                assert!(!m.config.exists());
                assert!(!code_handles(&m.env));
            }
        }
        let mut m = Machine::new();
        let runners = m.root.join("elsewhere");
        m.env
            .insert("SCP_RUNNERS_FILE".into(), runners.display().to_string());
        m.put("elsewhere", "");
        assert!(m.up(false).is_empty());
        m.env.remove("SCP_RUNNERS_FILE");
        m.put("custom", "");
        assert!(m.up(false).is_empty());
        fs::remove_file(m.root.join("custom")).unwrap();
        fs::create_dir_all(m.config.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(m.root.join("missing"), &m.config).unwrap();
        assert!(m.up(false).is_empty());
        assert!(!code_handles(&m.env));
    }

    #[test]
    fn repeated_up_leaves_any_config_alone() {
        use std::os::unix::fs::MetadataExt;
        for case in fixture()["config"].as_array().unwrap() {
            let m = Machine::new();
            let text = case["text"].as_str().unwrap();
            m.put("config/scp/config.json", text);
            let ino = fs::metadata(&m.config).unwrap().ino();
            assert!(m.up(false).is_empty());
            assert!(m.up(true).is_empty());
            assert_eq!(fs::metadata(&m.config).unwrap().ino(), ino);
            assert_eq!(fs::read_to_string(&m.config).unwrap(), text);
        }
    }
}
