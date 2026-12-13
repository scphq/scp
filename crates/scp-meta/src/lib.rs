//! `swarm meta`: the human works with one orchestrator agent and sees decisions, not the traffic. It speaks SCP to the local broker
//! as the human at a terminal and reads no harness transcript.

pub mod app;
pub mod model;
pub mod render;

use scp_cli::{Fail, report, usage};
use scp_core::protocol::CLI_NAME;
use scp_mcp::client::{CallError, relay_dir};
use serde_json::{Map, Value};
use std::io::IsTerminal;
use std::rc::Rc;

struct Args {
    target: Option<String>,
    start: Option<String>,
}

fn parse(args: &[String]) -> Result<Args, Fail> {
    let mut parsed = Args {
        target: None,
        start: None,
    };
    let mut words = args.iter();
    while let Some(word) = words.next() {
        if word == "--start" {
            parsed.start = Some(words.next().cloned().unwrap_or_default());
        } else if let Some(harness) = word.strip_prefix("--start=") {
            parsed.start = Some(harness.to_owned());
        } else if word.starts_with('-') {
            return Err(usage(format!("{CLI_NAME} meta does not take {word}")));
        } else if parsed.target.replace(word.clone()).is_some() {
            return Err(usage(format!(
                "{CLI_NAME} meta takes one orchestrator: {CLI_NAME} meta [<address>] [--start claude]"
            )));
        }
    }
    if parsed.start.as_ref().is_some_and(|h| h != "claude") {
        return Err(usage(format!(
            "{CLI_NAME} meta --start takes claude: {CLI_NAME} meta --start claude [<name>]"
        )));
    }
    Ok(parsed)
}

fn failed(message: impl Into<String>) -> Fail {
    Fail::Call(CallError::Io(message.into()))
}

/// `swarm meta [<address>] [--start claude]`; returns the exit code
pub fn main(args: &[String]) -> i32 {
    match meta(args) {
        Ok(code) => code,
        Err(fail) => report(fail),
    }
}

fn meta(args: &[String]) -> Result<i32, Fail> {
    let parsed = parse(args)?;
    if !std::io::stdin().is_terminal() || !std::io::stdout().is_terminal() {
        return Err(usage(format!("{CLI_NAME} meta needs a terminal")));
    }
    let mut target = parsed.target.as_deref().map(model::address);
    if parsed.start.is_some() {
        let name = target.as_deref().map_or("lead", model::name).to_owned();
        start_claude(&name)?;
        target = Some(model::address(&name));
    }
    if let Ok(exe) = std::env::current_exe() {
        scp_mcp::spawn::set_native_daemon(exe);
    }
    let env: scp_mcp::ps::Env = std::env::vars().collect();
    scp_cli::open::block_on(async move {
        let dir = relay_dir(&env).to_string_lossy().into_owned();
        let client =
            scp_cli::open::connect_shell(&dir, &env, "the scp MCP tools (relay_*)").await?;
        let client = Rc::new(client);
        let me = bind_human(&client).await?;
        let mut model = model::Model::new(me, target);
        let mut terminal = ratatui::try_init().map_err(|error| failed(error.to_string()))?;
        let (keys, mut events) = tokio::sync::mpsc::unbounded_channel();
        std::thread::spawn(move || {
            while let Ok(event) = crossterm::event::read() {
                if keys.send(event).is_err() {
                    break;
                }
            }
        });
        let ran = app::run(&mut terminal, &mut events, client.clone(), &mut model).await;
        ratatui::restore();
        client.close();
        ran.map(|()| 0).map_err(failed)
    })?
}

/// binds `client` as the human at a terminal; the human's address
pub async fn bind_human(client: &scp_mcp::client::Client) -> Result<String, Fail> {
    let mut hello = Map::new();
    hello.insert("human".into(), Value::Bool(true));
    hello.insert("tty".into(), Value::Bool(true));
    if let Ok(cwd) = std::env::current_dir() {
        hello.insert("cwd".into(), Value::from(cwd.to_string_lossy()));
    }
    let bound = client.hello(hello).await?;
    bound["endpoint"]["address"]
        .as_str()
        .map(str::to_owned)
        .ok_or_else(|| failed("the relay broker bound this terminal to no human endpoint"))
}

/// starts a headless, wakeable Claude Code root named `name` through `swarm claude --bg`, which prints its own lines
fn start_claude(name: &str) -> Result<(), Fail> {
    let exe = std::env::current_exe().map_err(|error| failed(error.to_string()))?;
    let status = std::process::Command::new(exe)
        .args(["claude", "--bg", "--root", "--name", name])
        .status()
        .map_err(|error| failed(error.to_string()))?;
    if status.success() {
        Ok(())
    } else {
        Err(failed(format!(
            "{CLI_NAME} claude --bg did not start local/{name}"
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(list: &[&str]) -> Vec<String> {
        list.iter().map(|w| w.to_string()).collect()
    }

    #[test]
    fn the_words_name_one_orchestrator_and_start_only_claude() {
        let parsed = parse(&words(&["lead", "--start", "claude"])).unwrap();
        assert_eq!(
            (parsed.target.as_deref(), parsed.start.as_deref()),
            (Some("lead"), Some("claude"))
        );
        assert!(parse(&words(&["--start=claude"])).unwrap().target.is_none());
        for bad in [
            &["a", "b"][..],
            &["--as", "x"],
            &["--start", "codex"],
            &["--start"],
        ] {
            assert!(parse(&words(bad)).is_err(), "{bad:?}");
        }
    }
}
