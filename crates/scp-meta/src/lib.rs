//! `swarm meta`: the human works with one orchestrator agent and sees decisions, not the traffic. It speaks SCP to the local broker
//! as the human at a terminal and reads no harness transcript.

pub mod app;
pub mod model;
pub mod render;

use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
use scp_cli::args::Parsed;
use scp_cli::open::Mode;
use scp_cli::{Fail, report, usage};
use scp_core::address::{Host, Located, Users, locate, valid_handle};
use scp_core::protocol::CLI_NAME;
use scp_mcp::client::{CallError, Client, relay_dir};
use scp_mcp::ps::Env;
use serde_json::json;
use std::collections::HashSet;
use std::io::IsTerminal;
use std::rc::Rc;
use tokio::signal::unix::{Signal, SignalKind, signal};
use tokio::sync::mpsc;

/// the human endpoint a connection is bound to, and the broker's inbox page size
#[derive(Debug, Clone, PartialEq)]
pub struct Human {
    pub address: String,
    pub id: String,
    pub page: usize,
}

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

/// the local handle `--start` launches, `me` being the human's address and `machine` this machine's name: the target as any local
/// address form names it, else lead
fn start_name(target: Option<&str>, me: &str, machine: Option<&str>) -> Result<String, Fail> {
    let raw = target.unwrap_or("lead");
    let host = Host {
        users: Users {
            user: me.trim_end_matches('/'),
            aliases: &[],
        },
        machine,
        scope: None,
        known_account: &|_| false,
    };
    match locate(raw, &host) {
        Ok(Located {
            machine: None,
            handle,
        }) if valid_handle(handle) => Ok(handle.to_owned()),
        _ => Err(usage(format!(
            "{CLI_NAME} meta --start claude starts an agent of this machine: name it <handle> or local/<handle>, not {raw}"
        ))),
    }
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
    if let Ok(exe) = std::env::current_exe() {
        scp_mcp::spawn::set_native_daemon(exe);
    }
    let env: Env = std::env::vars().collect();
    scp_cli::open::block_on(async move {
        let (client, human) = open(&env).await?;
        let mut model = model::Model::new(
            human.address.clone(),
            human.id.clone(),
            parsed.target.clone(),
        );
        let mut started = None;
        if parsed.start.is_some() {
            let machine = scp_cli::account::cloud::machine_name(None, &env).ok();
            let name = start_name(parsed.target.as_deref(), &human.address, machine.as_deref())?;
            let address = format!("{}{name}", human.address);
            let all = client.request("snapshot", json!({"all": true})).await?;
            let endpoints = all["endpoints"].as_array().cloned().unwrap_or_default();
            model.want = Some(address.clone());
            match endpoints.iter().find(|e| e["address"] == address.as_str()) {
                Some(holder) => {
                    model.resolved(Some(holder));
                    model.note(format!(
                        "{address} is already on the relay: attached to it without starting claude"
                    ));
                }
                None => {
                    model.want = None;
                    start_claude(&name)?;
                    let before = endpoints
                        .iter()
                        .filter_map(|e| e["id"].as_str().map(str::to_owned));
                    model.starting = Some(model::Start {
                        address: address.clone(),
                        before: before.collect::<HashSet<_>>(),
                    });
                    started = Some(address);
                }
            }
        }
        let connect: app::Connect = Rc::new(move || {
            let env = env.clone();
            Box::pin(async move {
                open(&env).await.map_err(|fail| match fail {
                    Fail::Usage(message) => app::Refused {
                        message,
                        fatal: true,
                    },
                    Fail::Call(error) => app::Refused {
                        message: error.message().to_owned(),
                        fatal: false,
                    },
                })
            })
        });
        let ran = screen((client, human), connect, &mut model).await;
        if let (Err(_), Some(address)) = (&ran, started) {
            eprintln!(
                "{CLI_NAME} meta: the claude session started for {address} keeps running in the background: claude agents lists it, claude stop <id> stops it (its id is in the line above)"
            );
        }
        let undone = ran.map_err(failed)?;
        for line in &undone {
            eprintln!("{CLI_NAME} meta: not delivered: {line}");
        }
        Ok(i32::from(!undone.is_empty()))
    })?
}

/// a connection to the broker, started when none runs, bound as the human at this terminal
async fn open(env: &Env) -> Result<(Client, Human), Fail> {
    let dir = relay_dir(env).to_string_lossy().into_owned();
    let client = scp_cli::open::connect_shell(&dir, env, "the scp MCP tools (relay_*)").await?;
    let human = bind_human(&client, env).await?;
    Ok((client, human))
}

fn quit() -> Event {
    Event::Key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL))
}

/// the terminal set up for the app and given back as it was. SIGTERM and SIGHUP are caught before the terminal changes, and they
/// and a failed key reader quit as Ctrl-C does, so every way out restores it
async fn screen(
    bound: (Client, Human),
    connect: app::Connect,
    model: &mut model::Model,
) -> Result<Vec<String>, String> {
    let term = signal(SignalKind::terminate()).map_err(|error| error.to_string())?;
    let hup = signal(SignalKind::hangup()).map_err(|error| error.to_string())?;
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
                return;
            }
        }
        let _ = reader.send(quit());
    });
    hang_up(term, hup, keys);
    let ran = app::run(
        &mut terminal,
        &mut events,
        bound,
        connect,
        model,
        app::Pace::default(),
    )
    .await;
    let _ = crossterm::execute!(std::io::stdout(), crossterm::event::DisableBracketedPaste);
    ratatui::restore();
    ran
}

fn hang_up(mut term: Signal, mut hup: Signal, keys: mpsc::UnboundedSender<Event>) {
    tokio::task::spawn_local(async move {
        tokio::select! {
            _ = term.recv() => {}
            _ = hup.recv() => {}
        }
        let _ = keys.send(quit());
    });
}

/// binds `client` as the human at a terminal with the hello the CLI's own human sends, lineage included. A shell whose lineage
/// lands on an agent binds that agent instead, which `swarm meta` refuses
pub async fn bind_human(client: &Client, env: &Env) -> Result<Human, Fail> {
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
    let text = |key: &str| endpoint[key].as_str().map(str::to_owned);
    let (Some(address), Some(id)) = (text("address"), text("id")) else {
        return Err(failed(
            "the relay broker bound this terminal to no endpoint",
        ));
    };
    let page = bound["limits"]["inboxPage"].as_u64().unwrap_or(100).max(1);
    Ok(Human {
        address,
        id,
        page: usize::try_from(page).unwrap_or(100),
    })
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
    fn start_launches_only_an_agent_of_this_machine() {
        let start = |target| start_name(target, "local/", Some("mini")).ok();
        assert_eq!(start(None).as_deref(), Some("lead"));
        for local in ["boss", "me/boss", "local/boss", "mini/boss", "me/mini/boss"] {
            assert_eq!(start(Some(local)).as_deref(), Some("boss"), "{local}");
        }
        for other in ["other/lead", "acme/mini/lead", "local/", "Bad Name"] {
            assert_eq!(start(Some(other)), None, "{other}");
        }
    }
}
