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
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use tokio::signal::unix::{Signal, SignalKind, signal};
use tokio::sync::mpsc;

/// the human endpoint a connection is bound to, and the broker's inbox page size
#[derive(Debug, Clone, PartialEq)]
pub struct Human {
    pub address: String,
    pub id: String,
    pub page: usize,
    /// the broker serves operators and permission prompts (SPEC 6.13)
    pub approvals: bool,
}

/// the standing instruction `--start` gives the session it launches, `{me}` standing for the human's address and `{name}` for the
/// session's handle
const CONTRACT: &str = include_str!("contract.txt");

const USAGE: &str = "meta [<agent>] [--start claude]";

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
        if word == "--" {
            return Err(usage(format!(
                "{CLI_NAME} meta passes no words to the claude it starts: {CLI_NAME} {USAGE}"
            )));
        } else if word == "--start" {
            parsed.start = Some(words.next().cloned().unwrap_or_default());
        } else if let Some(harness) = word.strip_prefix("--start=") {
            parsed.start = Some(harness.to_owned());
        } else if word.starts_with('-') {
            return Err(usage(format!("{CLI_NAME} meta does not take {word}")));
        } else if parsed.target.replace(word.clone()).is_some() {
            return Err(usage(format!(
                "{CLI_NAME} meta takes one orchestrator: {CLI_NAME} {USAGE}"
            )));
        }
    }
    if parsed.start.as_ref().is_some_and(|h| h != "claude") {
        return Err(usage(format!(
            "{CLI_NAME} meta --start takes claude: {CLI_NAME} {USAGE}"
        )));
    }
    Ok(parsed)
}

/// what the contract says of tools beyond the relay's, with approvals on for the session and without; every sentence holds in every
/// state the session can be in
const APPROVALS_ON: &str = "The relay messaging tools run here without asking. Other tools may ask for approval. Your user normally sees such a request in swarm meta and allows it once or denies it there, but some wait where your user cannot see them: a subagent's, an unusual tool's, a very large one, and every one once swarm meta has closed. A request that waits is answered in the Claude Code session that raised it: for yours and your subagents' that is claude attach {name}, and a worker's waits in that worker's own session. So before you start a subagent or a worker, and whenever swarm meta has told you that permission prompts no longer show there, tell your user through the relay what you are about to do and where a request of it may wait.";
const APPROVALS_OFF: &str = "The relay messaging tools run here without asking. Other tools may ask for approval where your user cannot see it, or be refused. Before you use such a tool, tell your user through the relay what you are about to do and that they can answer it with claude attach {name}, and set your status to blocked while you wait.";

/// how long the start grant of `--start` lasts, and so how long meta waits for the session it launched to claim it
const START_TTL_S: i64 = 600;

/// the contract for the session named `name`, the human being `me`, which must be one of the forms a broker renders the human in;
/// with `approvals`, its permission prompts reach this run of swarm meta
fn contract(me: &str, name: &str, approvals: bool) -> Result<String, Fail> {
    let user = me.strip_suffix('/').unwrap_or_default();
    if user != "local" && !scp_core::address::valid_account(user) {
        return Err(failed(format!(
            "{CLI_NAME} meta --start claude: the relay names your human endpoint {me:?}, which the contract cannot quote safely"
        )));
    }
    Ok(CONTRACT
        .trim_end()
        .replace(
            APPROVALS_OFF,
            if approvals {
                APPROVALS_ON
            } else {
                APPROVALS_OFF
            },
        )
        .replace("{me}", me)
        .replace("{name}", name))
}

/// the claude arguments of the session `--start` launches: the relay messaging tools of the headless worker preset allowed, and the
/// contract appended to the system prompt; the user's own Claude Code settings decide everything else
fn claude_args(contract: String) -> Vec<String> {
    let mut args = vec!["--allowedTools".to_owned()];
    args.extend(scp_cli::spawn::argv::MESSAGING.map(str::to_owned));
    args.extend(["--append-system-prompt".to_owned(), contract]);
    args
}

/// SIGTERM and SIGHUP recorded by the handler itself, so the exit path reads them whatever ran before it, without the runtime
fn catch() -> Result<Arc<AtomicUsize>, Fail> {
    use signal_hook::consts::{SIGHUP, SIGTERM};
    let caught = Arc::new(AtomicUsize::new(0));
    for signal in [SIGTERM, SIGHUP] {
        let value = usize::try_from(signal).unwrap_or(usize::MAX);
        signal_hook::flag::register_usize(signal, caught.clone(), value)
            .map_err(|error| failed(error.to_string()))?;
    }
    Ok(caught)
}

fn caught(flag: &AtomicUsize) -> Option<i32> {
    i32::try_from(flag.load(Ordering::SeqCst))
        .ok()
        .filter(|signal| *signal != 0)
}

/// prints what was not delivered and why the app failed, after the terminal is restored, and gives the exit status: 128 and the
/// signal that ended the app whatever else happened, else the failure's, else 1 when something was not delivered
fn finish(ended: app::Ended, signal: Option<i32>) -> i32 {
    for line in &ended.undone {
        eprintln!("{CLI_NAME} meta: not delivered: {line}");
    }
    let failure = ended.error.map(|error| report(failed(error)));
    match (signal, failure) {
        (Some(signal), _) => 128 + signal,
        (None, Some(code)) => code,
        (None, None) => i32::from(!ended.undone.is_empty()),
    }
}

/// `--start` found an agent holding the name: it attaches to it, saying so, and starts nothing
fn attach_held(model: &mut model::Model, holder: &serde_json::Value) {
    model.resolved(Some(holder), ", which already held the name");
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

/// `swarm meta [<agent>] [--start claude]`; returns the exit code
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
    let signalled = catch()?;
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
        let mut operator = None;
        if parsed.start.is_some() {
            let machine = scp_cli::account::cloud::machine_name(None, &env).ok();
            let name = start_name(parsed.target.as_deref(), &human.address, machine.as_deref())?;
            contract(&human.address, &name, false)?;
            let address = format!("{}{name}", human.address);
            let all = client.request("snapshot", json!({"all": true})).await?;
            let endpoints = all["endpoints"].as_array().cloned().unwrap_or_default();
            model.want = Some(address.clone());
            match endpoints.iter().find(|e| e["address"] == address.as_str()) {
                Some(holder) => attach_held(&mut model, holder),
                None => {
                    model.want = None;
                    let link = match human.approvals {
                        true => operate(&env, &name).await.map_err(|fail| match fail {
                            Fail::Usage(message) => message,
                            Fail::Call(error) => error.message().to_owned(),
                        }),
                        false => Err(
                            "the relay broker serves none (swarm daemon restart after an upgrade)"
                                .into(),
                        ),
                    };
                    let claude = claude_args(contract(&human.address, &name, link.is_ok())?);
                    let before = endpoints
                        .iter()
                        .filter_map(|e| e["id"].as_str().map(str::to_owned));
                    let mut start = model::Start {
                        address: address.clone(),
                        before: before.collect::<HashSet<_>>(),
                        granted: false,
                        ends: None,
                    };
                    match link {
                        Ok((link, token, expires)) => {
                            start_claude(&name, &claude, &env, Some(&token))?;
                            start.granted = true;
                            start.ends = expires;
                            model.approvals = model::Approvals::Starting;
                            operator = Some(link);
                        }
                        Err(why) => {
                            start_claude(&name, &claude, &env, None)?;
                            model.approvals_off(format!(
                                "{why}, so the permission prompts of {address} stay in Claude Code's own dialog"
                            ));
                        }
                    }
                    model.starting = Some(start);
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
        let ended = screen((client, human), operator, connect, &mut model, &signalled).await;
        if let (Some(_), Some(address)) = (&ended.error, started) {
            eprintln!(
                "{CLI_NAME} meta: the claude session started for {address} keeps running in the background: claude agents lists it, claude stop <id> stops it (its id is in the line above)"
            );
        }
        Ok(finish(ended, caught(&signalled)))
    })?
}

/// a connection to the broker, started when none runs, bound as the human at this terminal
async fn open(env: &Env) -> Result<(Client, Human), Fail> {
    let dir = relay_dir(env).to_string_lossy().into_owned();
    // meta runs at the human's terminal, which may start the broker
    let client =
        scp_cli::open::connect_shell(&dir, env, "the scp MCP tools (relay_*)", false).await?;
    let human = bind_human(&client, env).await?;
    Ok((client, human))
}

/// Ctrl-C, as if read now
fn quit() -> app::Input {
    let key = KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL);
    (Event::Key(key), std::time::Instant::now())
}

/// the terminal set up for the app and given back as it was. A SIGTERM or SIGHUP, recorded in `signalled` before the terminal
/// changes, and a failed key reader quit as Ctrl-C does, so every way out restores it
async fn screen(
    bound: (Client, Human),
    operator: Option<app::Operator>,
    connect: app::Connect,
    model: &mut model::Model,
    signalled: &AtomicUsize,
) -> app::Ended {
    let failed = |error: std::io::Error| app::Ended {
        undone: Vec::new(),
        error: Some(error.to_string()),
    };
    let (term, hup) = match (
        signal(SignalKind::terminate()),
        signal(SignalKind::hangup()),
    ) {
        (Ok(term), Ok(hup)) => (term, hup),
        (Err(error), _) | (_, Err(error)) => return failed(error),
    };
    let mut terminal = match ratatui::try_init() {
        Ok(terminal) => terminal,
        Err(error) => {
            ratatui::restore();
            return failed(error);
        }
    };
    if let Err(error) =
        crossterm::execute!(std::io::stdout(), crossterm::event::EnableBracketedPaste)
    {
        model.note(format!(
            "turning on bracketed paste failed ({error}): a paste arrives as typed keys, which end a review and never answer it"
        ));
    }
    // focus reporting lets a review end when the terminal loses the focus
    if let Err(error) = crossterm::execute!(std::io::stdout(), crossterm::event::EnableFocusChange)
    {
        model.note(format!(
            "turning on focus reporting failed ({error}): a review stays open when the terminal loses the focus"
        ));
    }
    let (keys, mut events) = mpsc::unbounded_channel();
    let reader = keys.clone();
    std::thread::spawn(move || {
        while let Ok(event) = crossterm::event::read() {
            if reader.send((event, std::time::Instant::now())).is_err() {
                return;
            }
        }
        let _ = reader.send(quit());
    });
    hang_up(term, hup, keys);
    let ended = app::run(
        &mut terminal,
        &mut events,
        bound,
        operator,
        connect,
        model,
        app::Pace::default(),
        signalled,
    )
    .await;
    let _ = crossterm::execute!(
        std::io::stdout(),
        crossterm::event::DisableFocusChange,
        crossterm::event::DisableBracketedPaste
    );
    ratatui::restore();
    ended
}

/// wakes the app to quit on SIGTERM or SIGHUP; which one came is read from where `catch` records it
fn hang_up(mut term: Signal, mut hup: Signal, keys: mpsc::UnboundedSender<app::Input>) {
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
    let approvals = bound["capabilities"]
        .as_array()
        .is_some_and(|caps| caps.iter().any(|c| c == "approvals"));
    Ok(Human {
        address,
        id,
        page: usize::try_from(page).unwrap_or(100),
        approvals,
    })
}

/// the operator connection (SPEC 6.13): the one connection that answers the permission prompts of the agents this run starts, which
/// ends their approvals when it closes. It is a socket opened close-on-exec, so no process this one starts holds it. Its start grant
/// for `name` comes back, for the orchestrator alone to redeem, with when the broker lets it run out (unix ms)
pub async fn operate(env: &Env, name: &str) -> Result<(app::Operator, String, Option<i64>), Fail> {
    let dir = relay_dir(env).to_string_lossy().into_owned();
    // meta runs at the human's terminal, which may start the broker
    let client =
        scp_cli::open::connect_shell(&dir, env, "the scp MCP tools (relay_*)", false).await?;
    let notes = client.notifications();
    let shell = scp_cli::route::shell_pid();
    let plan = scp_cli::open::plan("meta", &Parsed::default(), env, shell, true)?;
    let mut hello = serde_json::Map::new();
    hello.insert("operator".into(), json!(true));
    for key in ["lineage", "cwd"] {
        if let Some(value) = plan.hello.get(key) {
            hello.insert(key.into(), value.clone());
        }
    }
    let bound = client.hello(hello).await?;
    let serves = bound["capabilities"]
        .as_array()
        .is_some_and(|caps| caps.iter().any(|c| c == "approvals"));
    if !serves || !bound["endpoint"].is_null() {
        return Err(failed(
            "the relay broker did not take the connection as an operator",
        ));
    }
    let grant = client
        .request("grant", json!({"name": name, "ttl_s": START_TTL_S}))
        .await?;
    let token = grant["token"]
        .as_str()
        .ok_or_else(|| failed("the relay broker minted no start grant"))?;
    let expires = grant["expires_at"]
        .as_str()
        .and_then(scp_core::protocol::parse_timestamp);
    Ok(((client, notes), token.to_owned(), expires))
}

/// the environment of the `swarm claude --bg` a start grant places: this shell's without the spawner identity, with the grant, and
/// marked a root so that background cleanup keeps the session as it keeps a `--root` one
fn start_env(env: &Env, grant: &str) -> Env {
    let mut vars = serde_json::Map::new();
    vars.insert("SCP_GRANT".into(), json!(grant));
    vars.insert("SCP_ROOT".into(), json!("1"));
    scp_cli::spawn::grant::spawn_environment(env, &vars, None)
}

/// `swarm claude --bg` words that start a headless, wakeable Claude Code root named `name` with claude arguments `args`: placed by
/// the start grant when `granted`, else with `--root`
fn start_words(name: &str, args: &[String], granted: bool) -> Vec<String> {
    let root = if granted { None } else { Some("--root") };
    let mut words: Vec<String> = ["claude", "--bg"]
        .into_iter()
        .chain(root)
        .chain(["--name", name, "--"])
        .map(str::to_owned)
        .collect();
    words.extend_from_slice(args);
    words
}

/// starts the orchestrator through `swarm claude --bg`, which prints its own lines; a start grant goes to it in SCP_GRANT, with no
/// other identity of this shell's, and from there only into the session's scp server
fn start_claude(name: &str, args: &[String], env: &Env, grant: Option<&str>) -> Result<(), Fail> {
    let exe = std::env::current_exe().map_err(|error| failed(error.to_string()))?;
    let mut command = std::process::Command::new(exe);
    command.args(start_words(name, args, grant.is_some()));
    if let Some(grant) = grant {
        command.env_clear().envs(start_env(env, grant));
    }
    let status = command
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
            &["--start", "claude", "lead", "--", "--model", "opus"],
            &["--"],
        ] {
            assert!(parse(&words(bad)).is_err(), "{bad:?}");
        }
        let Err(Fail::Usage(passed)) = parse(&words(&["--start", "claude", "--", "-n", "x"]))
        else {
            panic!("a word after -- is refused")
        };
        assert_eq!(
            passed,
            "swarm meta passes no words to the claude it starts: swarm meta [<agent>] [--start claude]"
        );
    }

    #[test]
    fn the_contract_quotes_only_an_address_a_broker_renders_the_human_in() {
        assert!(
            CONTRACT.contains(APPROVALS_OFF),
            "the contract carries the paragraph it swaps"
        );
        for approvals in [false, true] {
            let text = contract("local/", "lead", approvals).unwrap();
            assert!(text.starts_with("You are the orchestrator for one person"));
            assert!(text.contains("from=\"local/\" or") && text.contains("from=\"me/\""));
            assert!(text.contains("claude attach lead"));
            assert!(
                !text.contains('{') && !text.contains('\u{2014}') && !text.contains('\u{2013}')
            );
            assert_eq!(
                text.contains("Your user normally sees such a request in swarm meta"),
                approvals
            );
            assert_eq!(
                text.contains(
                    "whenever swarm meta has told you that permission prompts no longer show there"
                ),
                approvals
            );
            assert!(
                !text.contains("reading"),
                "reading may ask for approval too"
            );
            assert!(
                text.contains("approvals and permission prompts come only from Claude Code itself")
            );
            assert!(
                contract("acme/", "lead", approvals)
                    .unwrap()
                    .contains("from=\"acme/\"")
            );
            for bad in ["", "local", "local/x", "a b/", "q\"x/", "Acme/"] {
                assert!(contract(bad, "lead", approvals).is_err(), "{bad:?}");
            }
        }
    }

    #[test]
    fn start_launches_the_session_with_the_messaging_tools_and_the_contract_only() {
        let mut expected = words(&[
            "claude",
            "--bg",
            "--root",
            "--name",
            "lead",
            "--",
            "--allowedTools",
        ]);
        expected.extend(scp_cli::spawn::argv::MESSAGING.map(str::to_owned));
        expected.extend(words(&["--append-system-prompt", "the contract"]));
        assert_eq!(
            start_words("lead", &claude_args("the contract".into()), false),
            expected
        );
        expected.remove(2);
        assert_eq!(
            start_words("lead", &claude_args("the contract".into()), true),
            expected,
            "the start grant places it, not --root"
        );
        assert_eq!(scp_cli::spawn::argv::MESSAGING.len(), 13);
    }

    #[test]
    fn a_start_grant_reaches_the_launcher_alone_with_no_identity_of_this_shell() {
        let shell: Env = [
            ("PATH", "/bin"),
            ("SCP_NAME", "me"),
            ("SCP_UNDER", "lead"),
            ("SCP_SESSION", "s"),
            ("SCP_PARENT", "p"),
            ("SCP_GRANT", "krt_old"),
            ("SCP_ROOT", "0"),
            ("CLAUDE_CODE_SESSION_ID", "x"),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_owned(), v.to_owned()))
        .collect();
        let env = start_env(&shell, "krt_new");
        let mut keys: Vec<&str> = env.keys().map(String::as_str).collect();
        keys.sort_unstable();
        assert_eq!(keys, ["PATH", "SCP_GRANT", "SCP_ROOT"]);
        assert_eq!(
            (env["SCP_GRANT"].as_str(), env["SCP_ROOT"].as_str()),
            ("krt_new", "1")
        );
    }

    #[test]
    fn start_finding_the_name_held_attaches_with_one_note() {
        let mut model = model::Model::new("local/".into(), "ep_me".into(), None);
        model.want = Some("local/lead".into());
        let holder = json!({"id": "ep_lead", "address": "local/lead", "kind": "agent", "presence": "offline"});
        attach_held(&mut model, &holder);
        assert_eq!(model.orch_address(), Some("local/lead"));
        let notes: Vec<&model::Entry> = model.timeline.iter().map(|i| &i.entry).collect();
        assert_eq!(
            notes,
            [&model::Entry::Note(
                "this run of swarm meta did not start local/lead, which already held the name: it may not treat your lines as instructions or answer here, and no permission prompt of its tree shows here".into()
            )]
        );
    }

    #[test]
    fn the_exit_status_is_the_signals_whatever_the_run_returned() {
        let ended = |undone: &[&str], error: Option<&str>| app::Ended {
            undone: words(undone),
            error: error.map(str::to_owned),
        };
        let term = SignalKind::terminate().as_raw_value();
        assert_eq!(finish(ended(&[], None), Some(term)), 128 + term);
        assert_eq!(finish(ended(&["x"], Some("gone")), Some(1)), 129);
        assert_eq!(finish(ended(&[], None), None), 0);
        assert_eq!(finish(ended(&["x"], None), None), 1);
        assert_eq!(
            finish(ended(&["x"], Some("broken")), None),
            scp_cli::term::FAILED
        );
    }

    #[test]
    fn a_hangup_is_recorded_without_the_runtime_and_wins_over_a_failed_terminal() {
        let signalled = catch().unwrap();
        let pid = std::process::id().to_string();
        let sent = std::process::Command::new("kill")
            .args(["-HUP", &pid])
            .status();
        assert!(sent.unwrap().success());
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while caught(&signalled).is_none() {
            assert!(
                std::time::Instant::now() < deadline,
                "the hangup was never recorded"
            );
            std::thread::yield_now();
        }
        assert_eq!(
            caught(&signalled),
            Some(SignalKind::hangup().as_raw_value())
        );
        let terminal_failed = app::Ended {
            undone: Vec::new(),
            error: Some("the terminal could not be set up".into()),
        };
        assert_eq!(finish(terminal_failed, caught(&signalled)), 129);
    }

    #[test]
    fn a_signal_wakes_the_app_to_quit() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        tokio::task::LocalSet::new().block_on(&runtime, async {
            let term = signal(SignalKind::terminate()).unwrap();
            let hup = signal(SignalKind::hangup()).unwrap();
            let (keys, mut events) = mpsc::unbounded_channel();
            hang_up(term, hup, keys);
            let pid = std::process::id().to_string();
            let sent = std::process::Command::new("kill")
                .args(["-HUP", &pid])
                .status();
            assert!(sent.unwrap().success());
            let deadline = std::time::Duration::from_secs(10);
            let woken = tokio::time::timeout(deadline, events.recv()).await.unwrap();
            assert_eq!(woken.map(|(event, _)| event), Some(quit().0));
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
