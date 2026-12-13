//! `swarm meta`: the human works with one orchestrator agent and sees decisions, not the traffic. It speaks SCP to the local broker
//! as the human at a terminal and reads no harness transcript.

pub mod app;
pub mod model;
pub mod render;

use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
use scp_cli::args::Parsed;
use scp_cli::open::Mode;
use scp_cli::{Fail, report, usage};
use scp_core::protocol::CLI_NAME;
use scp_mcp::client::{CallError, Client, relay_dir};
use scp_mcp::ps::Env;
use serde_json::json;
use std::io::IsTerminal;
use std::rc::Rc;
use tokio::sync::mpsc;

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

/// the local handle `--start` launches: the target without `local/` or `me/`, else lead
fn start_name(target: Option<&str>) -> Result<String, Fail> {
    let raw = target.unwrap_or("lead");
    let handle = scp_core::address::without_local(raw);
    if !scp_core::address::valid_handle(handle) {
        return Err(usage(format!(
            "{CLI_NAME} meta --start claude starts a local agent: name it <handle> or local/<handle>, not {raw}"
        )));
    }
    Ok(handle.to_owned())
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
    let start = match parsed.start {
        Some(_) => Some(start_name(parsed.target.as_deref())?),
        None => None,
    };
    if let Ok(exe) = std::env::current_exe() {
        scp_mcp::spawn::set_native_daemon(exe);
    }
    let env: Env = std::env::vars().collect();
    scp_cli::open::block_on(async move {
        let (client, me) = open(&env).await?;
        let mut model = model::Model::new(me.clone(), parsed.target);
        let mut started = None;
        if let Some(name) = start {
            let address = format!("{me}{name}");
            let snapshot = client.request("snapshot", json!({"all": true})).await?;
            let held = snapshot["endpoints"]
                .as_array()
                .is_some_and(|list| list.iter().any(|e| e["address"] == address.as_str()));
            if held {
                eprintln!(
                    "{CLI_NAME} meta: {address} is already on the relay: attaching to it without starting claude"
                );
            } else {
                start_claude(&name)?;
                model.starting = true;
                started = Some(address.clone());
            }
            model.want = Some(address);
        }
        let connect: app::Connect = Rc::new(move || {
            let env = env.clone();
            Box::pin(async move {
                open(&env).await.map_err(|fail| match fail {
                    Fail::Usage(message) | Fail::Call(CallError::Relay { message, .. }) => message,
                    Fail::Call(CallError::Io(message)) => message,
                })
            })
        });
        let ran = screen(client, connect, &mut model).await;
        if let (Err(_), Some(address)) = (&ran, started) {
            eprintln!(
                "{CLI_NAME} meta: the claude session started for {address} keeps running in the background: claude agents lists it, claude stop <id> stops it (its id is in the line above)"
            );
        }
        let unsent = ran.map_err(failed)?;
        for text in &unsent {
            eprintln!("{CLI_NAME} meta: not confirmed sent: {text}");
        }
        Ok(i32::from(!unsent.is_empty()))
    })?
}

/// a connection to the broker, started when none runs, bound as the human at this terminal
async fn open(env: &Env) -> Result<(Client, String), Fail> {
    let dir = relay_dir(env).to_string_lossy().into_owned();
    let client = scp_cli::open::connect_shell(&dir, env, "the scp MCP tools (relay_*)").await?;
    let me = bind_human(&client, env).await?;
    Ok((client, me))
}

/// the terminal set up for the app and given back as it was, also when setting it up fails or a signal ends the app
async fn screen(
    client: Client,
    connect: app::Connect,
    model: &mut model::Model,
) -> Result<Vec<String>, String> {
    let mut terminal = ratatui::try_init().map_err(|error| {
        ratatui::restore();
        error.to_string()
    })?;
    let _ = crossterm::execute!(std::io::stdout(), crossterm::event::EnableBracketedPaste);
    let (keys, mut events) = mpsc::unbounded_channel();
    let reader = keys.clone();
    std::thread::spawn(move || {
        while let Ok(event) = crossterm::event::read() {
            if reader.send(event).is_err() {
                break;
            }
        }
    });
    hang_up(keys);
    let ran = app::run(
        &mut terminal,
        &mut events,
        client,
        connect,
        model,
        app::Pace::default(),
    )
    .await;
    let _ = crossterm::execute!(std::io::stdout(), crossterm::event::DisableBracketedPaste);
    ratatui::restore();
    ran
}

/// SIGTERM and SIGHUP quit as Ctrl-C does, so they take the same way out
fn hang_up(keys: mpsc::UnboundedSender<Event>) {
    use tokio::signal::unix::{SignalKind, signal};
    let (Ok(mut term), Ok(mut hup)) = (
        signal(SignalKind::terminate()),
        signal(SignalKind::hangup()),
    ) else {
        return;
    };
    tokio::task::spawn_local(async move {
        tokio::select! {
            _ = term.recv() => {}
            _ = hup.recv() => {}
        }
        let quit = KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL);
        let _ = keys.send(Event::Key(quit));
    });
}

/// binds `client` as the human at a terminal with the hello the CLI's own human sends, lineage included; the human's address.
/// A shell whose lineage lands on an agent binds that agent instead, which `swarm meta` refuses
pub async fn bind_human(client: &Client, env: &Env) -> Result<String, Fail> {
    let shell = scp_cli::route::shell_pid();
    let plan = scp_cli::open::plan("meta", &Parsed::default(), env, shell, true)?;
    if plan.mode != Mode::Human || plan.hub.is_some() {
        return Err(usage(format!(
            "{CLI_NAME} meta acts as the human at this terminal: unset $SCP_NAME, $SCP_GRANT and $SCP_TRANSPORT, which name another identity"
        )));
    }
    let bound = client.hello(plan.hello).await?;
    let endpoint = &bound["endpoint"];
    if endpoint["kind"] != "human" {
        return Err(usage(format!(
            "{CLI_NAME} meta acts as the human, but this shell runs under the agent {}: run it from a terminal of your own",
            endpoint["address"].as_str().unwrap_or("?")
        )));
    }
    endpoint["address"]
        .as_str()
        .map(str::to_owned)
        .ok_or_else(|| failed("the relay broker bound this terminal to no endpoint"))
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
            "{CLI_NAME} claude --bg did not start local/{name}; if it left a background session, claude agents lists it and claude stop <id> stops it"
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

    #[test]
    fn start_launches_only_a_local_handle() {
        assert_eq!(start_name(None).ok().as_deref(), Some("lead"));
        assert_eq!(start_name(Some("me/boss")).ok().as_deref(), Some("boss"));
        assert_eq!(start_name(Some("local/boss")).ok().as_deref(), Some("boss"));
        for remote in ["mini/lead", "acme/mini/lead", "local/", "Bad Name"] {
            assert!(start_name(Some(remote)).is_err(), "{remote}");
        }
    }
}
