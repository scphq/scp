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

/// the standing instruction `--start` gives the session it launches, `{me}` standing for the human's address and `{name}` for the
/// session's handle
const CONTRACT: &str = include_str!("contract.txt");

/// the flags that set a claude session's system prompt, where the contract goes
const SYSTEM_PROMPT: [&str; 4] = [
    "--system-prompt",
    "--system-prompt-file",
    "--append-system-prompt",
    "--append-system-prompt-file",
];

/// a note for a session started without permission prompts
const UNPROMPTED: &str = "this orchestrator runs without permission prompts and takes instructions from the human endpoint, which any program running as you can use";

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
                "{CLI_NAME} meta takes one orchestrator: {CLI_NAME} meta [<address>] [--start claude [-- <claude args>]]"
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

/// the contract for the session named `name`, the human being `me`, which must be one of the forms a broker renders the human in
fn contract(me: &str, name: &str) -> Result<String, Fail> {
    let user = me.strip_suffix('/').unwrap_or_default();
    if user != "local" && !scp_core::address::valid_account(user) {
        return Err(failed(format!(
            "{CLI_NAME} meta --start claude: the relay names your human endpoint {me:?}, which the contract cannot quote safely"
        )));
    }
    Ok(CONTRACT
        .trim_end()
        .replace("{me}", me)
        .replace("{name}", name))
}

/// the user's claude words without their allow-list flags, and the tools those flags named, so the list is passed once
fn split_allowed(extra: &[String]) -> (Vec<String>, Vec<String>) {
    let (mut rest, mut tools) = (Vec::new(), Vec::new());
    let mut words = extra.iter();
    let mut taking = false;
    while let Some(word) = words.next() {
        if word == "--" {
            rest.push(word.clone());
            rest.extend(words.by_ref().cloned());
        } else if word == "--allowedTools" || word == "--allowed-tools" {
            taking = true;
        } else if let Some(tool) = word
            .strip_prefix("--allowedTools=")
            .or_else(|| word.strip_prefix("--allowed-tools="))
        {
            tools.push(tool.to_owned());
            taking = false;
        } else if taking && !word.starts_with('-') {
            tools.push(word.clone());
        } else {
            taking = false;
            rest.push(word.clone());
        }
    }
    (rest, tools)
}

/// whether the user's claude words start the session without permission prompts
fn unprompted(extra: &[String]) -> bool {
    let own = &extra[..extra.iter().position(|w| w == "--").unwrap_or(extra.len())];
    own.iter().enumerate().any(|(at, word)| {
        word == "--dangerously-skip-permissions"
            || word == "--permission-mode=bypassPermissions"
            || (word == "--permission-mode"
                && own.get(at + 1).is_some_and(|m| m == "bypassPermissions"))
    })
}

/// the claude arguments of the session `--start` launches. The relay messaging tools, the headless worker preset's allow-list, are
/// allowed whatever else the user allows, merged with the user's own list, and the contract is the appended system prompt. Both
/// come before the user's words, so a user option missing its value cannot take them, the contract last to end the tool list
fn claude_args(contract: String, extra: &[String]) -> Result<Vec<String>, Fail> {
    if scp_cli::spawn::argv::has_flag(extra, &SYSTEM_PROMPT) {
        return Err(usage(format!(
            "{CLI_NAME} meta --start claude sets the system prompt itself: it gives the session its contract with you"
        )));
    }
    let (rest, mut tools) = split_allowed(extra);
    if !scp_cli::spawn::argv::has_flag(extra, &["--dangerously-skip-permissions"]) {
        tools.extend(scp_cli::spawn::argv::MESSAGING.map(str::to_owned));
    }
    let mut args = Vec::new();
    if !tools.is_empty() {
        args.push("--allowedTools".to_owned());
        args.extend(tools);
    }
    args.extend(["--append-system-prompt".to_owned(), contract]);
    args.extend(rest);
    Ok(args)
}

/// prints what was not delivered, or why the app failed, and gives the exit status: 128 and the signal that ended the app whatever
/// else happened, else the failure's, else 1 when something was not delivered
fn finish(ran: Result<Vec<String>, String>, signal: Option<i32>) -> Result<i32, Fail> {
    let undone = match (ran, signal) {
        (Ok(undone), _) => undone,
        (Err(error), Some(_)) => {
            report(failed(error));
            Vec::new()
        }
        (Err(error), None) => return Err(failed(error)),
    };
    for line in &undone {
        eprintln!("{CLI_NAME} meta: not delivered: {line}");
    }
    Ok(signal.map_or(i32::from(!undone.is_empty()), |signal| 128 + signal))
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
            let machine = scp_cli::account::cloud::machine_name(None, &env).ok();
            let name = start_name(parsed.target.as_deref(), &human.address, machine.as_deref())?;
            let claude = claude_args(contract(&human.address, &name)?, &parsed.claude)?;
            let address = format!("{}{name}", human.address);
            let all = client.request("snapshot", json!({"all": true})).await?;
            let endpoints = all["endpoints"].as_array().cloned().unwrap_or_default();
            model.want = Some(address.clone());
            match endpoints.iter().find(|e| e["address"] == address.as_str()) {
                Some(holder) => {
                    let also = if parsed.claude.is_empty() {
                        ", which already held the name"
                    } else {
                        ", which already held the name, so the claude arguments after -- were not applied"
                    };
                    model.resolved(Some(holder), also);
                }
                None => {
                    model.want = None;
                    start_claude(&name, &claude)?;
                    if unprompted(&parsed.claude) {
                        model.note(UNPROMPTED.into());
                    }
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
        let caught = Rc::new(Cell::new(None));
        let ran = screen((client, human), connect, &mut model, caught.clone()).await;
        if let (Err(_), Some(address)) = (&ran, started) {
            eprintln!(
                "{CLI_NAME} meta: the claude session started for {address} keeps running in the background: claude agents lists it, claude stop <id> stops it (its id is in the line above)"
            );
        }
        finish(ran, caught.get())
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

/// the terminal set up for the app and given back as it was, with what was not delivered. SIGTERM and SIGHUP are caught before the
/// terminal changes, into `caught`, and they and a failed key reader quit as Ctrl-C does, so every way out restores it
async fn screen(
    bound: (Client, Human),
    connect: app::Connect,
    model: &mut model::Model,
    caught: Rc<Cell<Option<i32>>>,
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
    hang_up(term, hup, keys, caught);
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

    fn messaging() -> Vec<String> {
        scp_cli::spawn::argv::MESSAGING.map(str::to_owned).to_vec()
    }

    #[test]
    fn the_contract_quotes_only_an_address_a_broker_renders_the_human_in() {
        let text = contract("local/", "lead").unwrap();
        assert!(text.starts_with("You are the orchestrator for one person"));
        assert!(text.contains("from=\"local/\" exactly") && text.contains("claude attach lead"));
        assert!(!text.contains('{') && !text.contains('\u{2014}') && !text.contains('\u{2013}'));
        assert!(
            !text.contains("swarm send") && !text.contains("swarm reply"),
            "no shell way out"
        );
        assert!(
            contract("acme/", "lead")
                .unwrap()
                .contains("from=\"acme/\"")
        );
        for bad in ["", "local", "local/x", "a b/", "q\"x/", "Acme/"] {
            assert!(contract(bad, "lead").is_err(), "{bad:?}");
        }
    }

    #[test]
    fn start_grants_the_messaging_tools_and_passes_meta_flags_first() {
        let contract = || "C".to_owned();
        let mut plain = vec!["--allowedTools".to_owned()];
        plain.extend(messaging());
        plain.extend(["--append-system-prompt".to_owned(), "C".to_owned()]);
        assert_eq!(claude_args(contract(), &[]).unwrap(), plain);
        assert!(
            !plain
                .iter()
                .any(|a| a.contains("Bash") || a.contains("spawn"))
        );

        let extra = words(&["--model", "--", "first prompt"]);
        let args = claude_args(contract(), &extra).unwrap();
        assert_eq!(
            args[..plain.len()],
            plain,
            "a value-less option takes nothing of ours"
        );
        assert_eq!(args[plain.len()..], extra);

        for decided in [
            &["--permission-mode", "plan"][..],
            &["--permission-mode=dontAsk"],
        ] {
            let args = claude_args(contract(), &words(decided)).unwrap();
            assert_eq!(args[..plain.len()], plain, "{decided:?}");
        }

        let mine = words(&[
            "--allowedTools",
            "Bash(git:*)",
            "Edit",
            "--model",
            "opus",
            "--allowed-tools=Read",
        ]);
        let args = claude_args(contract(), &mine).unwrap();
        assert_eq!(
            args.iter().filter(|a| a.starts_with("--allowed")).count(),
            1,
            "{args:?}"
        );
        let mut merged = words(&["--allowedTools", "Bash(git:*)", "Edit", "Read"]);
        merged.extend(messaging());
        assert_eq!(args[..merged.len()], merged);
        assert_eq!(
            args[merged.len()..],
            words(&["--append-system-prompt", "C", "--model", "opus"])
        );

        let bare = claude_args(contract(), &words(&["--dangerously-skip-permissions"])).unwrap();
        assert_eq!(
            bare,
            words(&[
                "--append-system-prompt",
                "C",
                "--dangerously-skip-permissions"
            ])
        );

        for flag in SYSTEM_PROMPT {
            for spelled in [words(&[flag, "x"]), vec![format!("{flag}=x")]] {
                assert!(claude_args(contract(), &spelled).is_err(), "{spelled:?}");
            }
        }

        assert_eq!(
            start_words("lead", &words(&["--x"])),
            ["claude", "--bg", "--root", "--name", "lead", "--", "--x"]
        );
    }

    #[test]
    fn a_session_without_permission_prompts_is_named() {
        for yes in [
            &["--dangerously-skip-permissions"][..],
            &["--permission-mode", "bypassPermissions"],
            &["--model", "x", "--permission-mode=bypassPermissions"],
        ] {
            assert!(unprompted(&words(yes)), "{yes:?}");
        }
        for no in [
            &["--permission-mode", "plan"][..],
            &["--", "--dangerously-skip-permissions"],
            &[],
        ] {
            assert!(!unprompted(&words(no)), "{no:?}");
        }
    }

    #[test]
    fn the_exit_status_is_the_signals_whatever_the_run_returned() {
        let term = SignalKind::terminate().as_raw_value();
        assert_eq!(finish(Ok(Vec::new()), Some(term)).ok(), Some(128 + term));
        assert_eq!(finish(Ok(vec!["x".into()]), Some(1)).ok(), Some(129));
        assert_eq!(
            finish(Err("the terminal is gone".into()), Some(1)).ok(),
            Some(129)
        );
        assert_eq!(finish(Ok(Vec::new()), None).ok(), Some(0));
        assert_eq!(finish(Ok(vec!["x".into()]), None).ok(), Some(1));
        assert!(finish(Err("broken".into()), None).is_err());
    }

    #[test]
    fn a_caught_hangup_quits_the_app_and_decides_the_exit_status() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        tokio::task::LocalSet::new().block_on(&runtime, async {
            let term = signal(SignalKind::terminate()).unwrap();
            let hup = signal(SignalKind::hangup()).unwrap();
            let (keys, mut events) = mpsc::unbounded_channel();
            let caught = Rc::new(Cell::new(None));
            hang_up(term, hup, keys, caught.clone());
            let pid = std::process::id().to_string();
            let sent = std::process::Command::new("kill")
                .args(["-HUP", &pid])
                .status();
            assert!(sent.unwrap().success());
            let deadline = std::time::Duration::from_secs(10);
            let quit_key = tokio::time::timeout(deadline, events.recv()).await.unwrap();
            assert_eq!(quit_key, Some(quit()));
            assert_eq!(caught.get(), Some(SignalKind::hangup().as_raw_value()));
            assert_eq!(
                finish(Err("the terminal is gone".into()), caught.get()).ok(),
                Some(129)
            );
        });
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
