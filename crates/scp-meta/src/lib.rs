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
use std::cell::Cell;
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

/// the standing instruction `--start` gives the session it launches, `{me}` standing for the human's address
const CONTRACT: &str = include_str!("contract.txt");

struct Args {
    target: Option<String>,
    start: Option<String>,
    /// the words after `--`, for the claude that `--start` launches
    claude: Vec<String>,
}

fn parse(args: &[String]) -> Result<Args, Fail> {
    let mut parsed = Args {
        target: None,
        start: None,
        claude: Vec::new(),
    };
    let mut words = args.iter();
    while let Some(word) = words.next() {
        if word == "--" {
            parsed.claude = words.by_ref().cloned().collect();
        } else if word == "--start" {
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
            "{CLI_NAME} meta --start takes claude: {CLI_NAME} meta --start claude [<name>] [-- <claude args>]"
        )));
    }
    if parsed.start.is_none() && !parsed.claude.is_empty() {
        return Err(usage(format!(
            "{CLI_NAME} meta passes the words after -- to the claude it starts: add --start claude"
        )));
    }
    Ok(parsed)
}

/// the claude arguments of the session `--start` launches: the user's own, then the contract as an appended system prompt and the
/// relay messaging tools allowed, as the headless worker preset allows them, both before any `--` of the user's
fn claude_args(me: &str, extra: &[String]) -> Result<Vec<String>, Fail> {
    if scp_cli::spawn::argv::has_flag(extra, &["--system-prompt", "--append-system-prompt"]) {
        return Err(usage(format!(
            "{CLI_NAME} meta --start claude sets the system prompt itself: it gives the session its contract with you"
        )));
    }
    let mut ours = vec![
        "--append-system-prompt".to_owned(),
        CONTRACT.trim_end().replace("{me}", me),
    ];
    ours.extend(scp_cli::spawn::argv::messaging_allow("claude", extra));
    let at = extra.iter().position(|w| w == "--").unwrap_or(extra.len());
    let mut args = extra[..at].to_vec();
    args.extend(ours);
    args.extend_from_slice(&extra[at..]);
    Ok(args)
}

/// the exit status: 128 and the signal that ended the app, else 1 when something was not delivered
fn status(signal: Option<i32>, undone: &[String]) -> i32 {
    signal.map_or(i32::from(!undone.is_empty()), |signal| 128 + signal)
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
        return Err(failed(format!("{CLI_NAME} meta needs a terminal")));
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
            let claude = claude_args(&human.address, &parsed.claude)?;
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
                    start_claude(&name, &claude)?;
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
        let (undone, signal) = ran.map_err(failed)?;
        for line in &undone {
            eprintln!("{CLI_NAME} meta: not delivered: {line}");
        }
        Ok(status(signal, &undone))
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

/// the terminal set up for the app and given back as it was, with what was not delivered and the signal that ended the app, if one
/// did. SIGTERM and SIGHUP are caught before the terminal changes, and they and a failed key reader quit as Ctrl-C does, so every
/// way out restores it
async fn screen(
    bound: (Client, Human),
    connect: app::Connect,
    model: &mut model::Model,
) -> Result<(Vec<String>, Option<i32>), String> {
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
    let caught = Rc::new(Cell::new(None));
    hang_up(term, hup, keys, caught.clone());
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
    ran.map(|undone| (undone, caught.get()))
}

fn hang_up(
    mut term: Signal,
    mut hup: Signal,
    keys: mpsc::UnboundedSender<Event>,
    caught: Rc<Cell<Option<i32>>>,
) {
    tokio::task::spawn_local(async move {
        let kind = tokio::select! {
            _ = term.recv() => SignalKind::terminate(),
            _ = hup.recv() => SignalKind::hangup(),
        };
        caught.set(Some(kind.as_raw_value()));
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

/// `swarm claude --bg` words that start a headless, wakeable Claude Code root named `name` with claude arguments `args`
fn start_words(name: &str, args: &[String]) -> Vec<String> {
    let mut words: Vec<String> = ["claude", "--bg", "--root", "--name", name, "--"]
        .map(str::to_owned)
        .to_vec();
    words.extend_from_slice(args);
    words
}

/// starts the orchestrator through `swarm claude --bg`, which prints its own lines
fn start_claude(name: &str, args: &[String]) -> Result<(), Fail> {
    let exe = std::env::current_exe().map_err(|error| failed(error.to_string()))?;
    let status = std::process::Command::new(exe)
        .args(start_words(name, args))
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
        let parsed = parse(&words(&[
            "--start", "claude", "boss", "--", "--model", "opus",
        ]))
        .unwrap();
        assert_eq!(parsed.target.as_deref(), Some("boss"));
        assert_eq!(parsed.claude, ["--model", "opus"]);
        for bad in [
            &["a", "b"][..],
            &["--as", "x"],
            &["--start", "codex"],
            &["--start"],
            &["lead", "--", "--model", "opus"],
        ] {
            assert!(parse(&words(bad)).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn start_gives_the_session_its_contract_and_only_the_messaging_tools() {
        let args = claude_args("local/", &[]).unwrap();
        assert_eq!(args[0], "--append-system-prompt");
        assert!(args[1].starts_with("You are the orchestrator for one person"));
        assert!(args[1].contains("from=\"local/\"") && !args[1].contains("{me}"));
        assert!(!args[1].contains('\u{2014}') && !args[1].contains('\u{2013}'));
        assert_eq!(args[2], "--allowedTools");
        assert_eq!(args[3..], scp_cli::spawn::argv::MESSAGING);
        assert!(
            !args.iter().any(|a| a.contains("Bash")
                || a.contains("spawn")
                || a.starts_with("--dangerously"))
        );

        let extra = words(&["--model", "opus", "--", "first prompt"]);
        let args = claude_args("acme/", &extra).unwrap();
        assert_eq!(args[..2], ["--model", "opus"]);
        assert!(args[3].contains("send to acme/"));
        assert_eq!(args[args.len() - 2..], ["--", "first prompt"]);

        let decided = claude_args("local/", &words(&["--permission-mode", "plan"])).unwrap();
        assert!(
            !decided.iter().any(|a| a == "--allowedTools"),
            "the user decides the tools"
        );
        assert!(claude_args("local/", &words(&["--append-system-prompt", "x"])).is_err());

        assert_eq!(
            start_words("lead", &words(&["--x"])),
            ["claude", "--bg", "--root", "--name", "lead", "--", "--x"]
        );
    }

    #[test]
    fn a_signal_exits_with_its_conventional_status() {
        let term = SignalKind::terminate().as_raw_value();
        assert_eq!(status(Some(term), &[]), 128 + term);
        assert_eq!(
            status(Some(SignalKind::hangup().as_raw_value()), &["x".into()]),
            129
        );
        assert_eq!(status(None, &[]), 0);
        assert_eq!(status(None, &["x".into()]), 1);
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
