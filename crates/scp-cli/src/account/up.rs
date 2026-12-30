//! `swarm up`: logs in when needed, links the broker to the hub, installs the hooks and MCP mounts, and starts the broker.

use super::cloud::{enable, relink_broker};
use super::login::{Values, sign_in};
use super::relay::{active_relay, env_token, relay_credential};
use crate::fleet::json::Json;
use crate::fleet::view::{text, truthy};
use crate::setup::command::{SetupOptions, relay_setup};
use crate::setup::handles::{apply_settings, policy_dir};
use crate::setup::harness::{SETUP_HARNESSES, detect_harnesses, detect_t3};
use crate::spawn::argv::which_on_path;
use crate::term::out;
use crate::{Call, Done, usage};
use scp_core::protocol::CLI_NAME;
use scp_mcp::identity::safe_cwd;

/// how each harness starts so peer messages wake it, not only reach it at its next turn boundary
fn wake_launch() -> [(&'static str, String); 8] {
    [
        (
            "claude",
            format!("{CLI_NAME} claude --name <name>     Claude Code with the scp channel: messages wake it"),
        ),
        (
            "codex",
            format!("{CLI_NAME} codex --name <name>      messages start or steer its turns"),
        ),
        (
            "pi",
            format!("{CLI_NAME} pi --name <name>         messages arrive as turns"),
        ),
        (
            "opencode",
            "opencode                          its scp plugin wakes an idle session (on by default)".to_owned(),
        ),
        (
            "agy",
            format!("{CLI_NAME} agy --name <name>        headless: each message resumes its conversation"),
        ),
        (
            "grok",
            format!("{CLI_NAME} grok --name <name>       headless: each message resumes its session"),
        ),
        (
            "kimi",
            format!("{CLI_NAME} kimi --name <name>       headless: each message resumes its session"),
        ),
        (
            "t3code",
            format!("{CLI_NAME} t3code --thread <id>    T3 Code: messages start or steer the thread's turns"),
        ),
    ]
}

/// what `swarm up` prints last: the wake-enabled launch of each installed harness, and the fallback for a running session
fn next_steps(installed: &[&str]) -> Vec<String> {
    let mut lines = vec!["next: start each agent session wake-enabled:".to_owned()];
    lines.extend(
        wake_launch()
            .iter()
            .filter(|(harness, _)| installed.contains(harness))
            .map(|(_, line)| format!("  {line}")),
    );
    lines.push(format!(
        "  {CLI_NAME} join <name>                 in a session already running: it sees messages only at turn boundaries until relaunched as above"
    ));
    lines.push(format!(
        "  {CLI_NAME} setup                       checks the hooks and MCP mounts (it lists nothing to do once they are installed)"
    ));
    lines
}

fn setup_options() -> SetupOptions {
    SetupOptions {
        write: true,
        from_up: true,
        ..SetupOptions::default()
    }
}

/// `swarm up [--token T] [--label L] [--machine NAME] [--no-browser]`
pub fn up(call: &Call) -> Done {
    let flags = &call.parsed;
    let env = call.env;
    if !flags.positionals.is_empty() {
        return Err(usage(format!("{CLI_NAME} up takes only flags")));
    }
    let (url, _) = active_relay(env)?;
    apply_settings(
        env,
        None,
        None,
        flags.has("token"),
        Some(&policy_dir()),
        &out,
    )?;
    let headless = flags.has("token") || env_token(env).is_some();
    if headless || relay_credential(env, &url)?.token.is_none() {
        let values = Values {
            token: flags.text("token"),
            label: flags.text("label"),
            no_browser: flags.on("no-browser"),
            json: false,
        };
        let code = crate::open::block_on(sign_in(env, &values))??;
        if code != 0 {
            return Ok(code);
        }
    } else {
        out(&format!("already logged in to {url}"));
    }
    enable(flags.text("machine"), false, env)?;
    let mut setup_env = env.clone();
    crate::route::caller_argv(&mut setup_env);
    let code = relay_setup(&setup_options(), setup_env, &safe_cwd())?;
    if code != 0 {
        return Ok(code);
    }
    let broker: Json = crate::open::block_on(relink_broker(env))??;
    if !truthy(broker.get("enabled")) {
        out(&format!(
            "the broker is still local-only; run `{CLI_NAME} daemon restart` to link it to {url}"
        ));
    } else {
        let linked = match broker.get("url") {
            None | Some(Json::Null) => url.clone(),
            some => text(some),
        };
        let state = if truthy(broker.get("connected")) {
            ""
        } else {
            " (connecting)"
        };
        out(&format!("broker linked to {linked}{state}"));
    }
    let which = |name: &str| which_on_path(name, env);
    let found = detect_harnesses(env, &which);
    let mut installed: Vec<&str> = SETUP_HARNESSES
        .iter()
        .filter(|harness| found.contains_key(*harness))
        .copied()
        .collect();
    if which("pi").is_some() {
        installed.push("pi");
    }
    if detect_t3(env, &which).is_some() {
        installed.push("t3code");
    }
    out("");
    for line in next_steps(&installed) {
        out(&line);
    }
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn up_defers_agy_permissions_until_setup_write() {
        use crate::fleet::mounts::mcp_file;
        use crate::setup::command::relay_setup_with_output;
        use crate::setup::files::make_temp_dir;
        use crate::setup::harness::{
            added_item, agy_settings_file, manifest_file, owning, write_manifest,
        };
        use crate::setup::hooks_install::{hook_content, hooks_target};
        use crate::support::write_executable;
        use scp_mcp::ps::{Env, dirname, join};
        use std::cell::RefCell;
        use std::fs;

        let home = make_temp_dir(&join(&[&std::env::temp_dir().to_string_lossy(), "up-"])).unwrap();
        let env = Env::from([
            ("HOME".to_owned(), home.clone()),
            ("PATH".to_owned(), home.clone()),
            ("SCP_NATIVE".to_owned(), "0".to_owned()),
            ("SCP_ENGINE".to_owned(), "ts".to_owned()),
        ]);
        let swarm = join(&[&home, "swarm"]);
        write_executable(&swarm, "#!/bin/sh\necho 'swarm mcp swarm hook'\n", 0o755);
        let file = agy_settings_file(&env);
        fs::create_dir_all(dirname(&file)).unwrap();
        let original = r#"{"permissions":{"allow":["command(git)","mcp(scp/relay_spawn)"]}}"#;
        fs::write(&file, original).unwrap();
        let item = added_item("agy", "rules", &file);
        let change = owning(&item, &["mcp(scp/relay_spawn)".to_owned()]);
        write_manifest(&env, 1_800_000_000, &change).unwrap();
        let manifest = fs::read(manifest_file(&env)).unwrap();
        let agy = join(&[&home, "agy"]);
        write_executable(
            &agy,
            "#!/bin/sh\necho \"scp: $HOME/swarm mcp --harness agy\"\n",
            0o755,
        );
        let mcp = mcp_file("agy", &env);
        fs::create_dir_all(dirname(&mcp)).unwrap();
        let entry = serde_json::json!({"command": swarm, "args": ["mcp", "--harness", "agy"]});
        let config = serde_json::json!({"mcpServers": {"scp": entry}});
        fs::write(&mcp, config.to_string()).unwrap();
        let hooks = hooks_target("agy", "user", &env, &home);
        let content = hook_content("agy", None, false, &Default::default()).unwrap();
        fs::write(&hooks, content).unwrap();
        let run = || {
            let stdout = RefCell::new(Vec::new());
            let stderr = RefCell::new(Vec::new());
            let code = relay_setup_with_output(
                &setup_options(),
                env.clone(),
                &home,
                1_800_000_000,
                &|line| stdout.borrow_mut().push(line.to_owned()),
                &|line| stderr.borrow_mut().push(line.to_owned()),
            );
            assert_eq!(code, Ok(0));
            (stdout.into_inner().join("\n"), stderr.into_inner())
        };
        for installed in [true, false] {
            if !installed {
                fs::remove_file(&agy).unwrap();
            }
            for _ in 0..2 {
                let (stdout, stderr) = run();
                assert_eq!(
                    stderr,
                    [
                        "swarm up: agy settings ~/.gemini/antigravity-cli/settings.json still allow mcp(scp/relay_spawn). Run swarm setup --write to remove the listed rules."
                    ]
                );
                assert!(!stdout.contains("relay_spawn"));
                assert!(!stdout.contains("marked !"));
                assert!(stdout.contains("verify:"));
                assert_eq!(stdout.contains("agy hooks: in place"), installed);
                assert_eq!(fs::read_to_string(&file).unwrap(), original);
                assert_eq!(fs::read(manifest_file(&env)).unwrap(), manifest);
            }
        }
        let write = SetupOptions {
            write: true,
            ..SetupOptions::default()
        };
        assert_eq!(relay_setup(&write, env.clone(), &home), Ok(0));
        assert_eq!(
            fs::read_to_string(&file).unwrap(),
            r#"{"permissions":{"allow":["command(git)"]}}"#
        );
        assert!(run().1.is_empty());
        fs::write(&file, original).unwrap();
        assert!(run().1.is_empty());
        assert_eq!(fs::read_to_string(&file).unwrap(), original);
        fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn the_launches_are_those_of_what_is_installed() {
        let lines = next_steps(&["codex", "opencode"]);
        assert_eq!(lines.len(), 5);
        assert!(lines[1].starts_with("  swarm codex --name"));
        assert!(lines[2].starts_with("  opencode "));
    }
}
