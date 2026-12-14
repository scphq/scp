//! Holding a worker's endpoint for resumed runs of its harness session: what spawn itself runs, and what `swarm spawn-wake` shares with it.

use super::argv::{messaging_allow, program_at, resume_argv, which_on_path};
use super::muse::{muse_first_run, muse_resume_base};
use super::settings::parse_seconds;
use super::signals::Listener;
use super::text::random_uuid;
use crate::args::js_string;
use crate::{Fail, usage};
use scp_broker::scrub::find_secret;
use scp_core::protocol::{CLI_NAME, LIMITS, SPAWN_PROVIDER};
use scp_mcp::Claim;
use scp_mcp::client::{CallError, Client, connect_broker, relay_dir};
use scp_mcp::identity::{labels_for, private_dir, short_hostname};
use scp_mcp::ps::{Env, basename, join, resolve};
use scp_mcp::render::{PREAMBLE, js_space, list_of, wrap_message};
use scp_mcp::tools::{get, js_num};
use serde_json::{Map, Value, json};
use std::time::{Duration, Instant};

const STOPS: [i32; 3] = [libc::SIGINT, libc::SIGTERM, libc::SIGHUP];
const RECLAIM: Duration = Duration::from_secs(10);
const RECLAIM_PAUSE: Duration = Duration::from_millis(250);

/// `^[A-Za-z0-9][A-Za-z0-9._:-]{0,127}$`: a harness session, and an agy conversation
pub fn session_shaped(text: &str) -> bool {
    let bytes = text.as_bytes();
    (1..=128).contains(&bytes.len())
        && bytes[0].is_ascii_alphanumeric()
        && bytes
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b':' | b'-'))
}

/// `--idle <seconds|duration|Infinity>`: how long a held worker waits for a message; 0 holds nothing
pub fn idle_seconds(value: &str) -> Result<f64, Fail> {
    let trimmed = value.trim_matches(js_space);
    if trimmed == "Infinity" {
        return Ok(f64::INFINITY);
    }
    let (whole, fraction) = trimmed.split_once('.').unwrap_or((trimmed, ""));
    if !whole.is_empty() && whole.bytes().all(|b| b == b'0') && fraction.bytes().all(|b| b == b'0')
    {
        return Ok(0.0);
    }
    parse_seconds(value, "--idle").map_err(|message| usage(format!("{message}, or Infinity")))
}

/// the harness `command` runs, when spawn can resume its session
pub fn resumable(command: &[String]) -> Option<&'static str> {
    let name = basename(command.get(program_at(command))?);
    ["codex", "agy", "grok", "muse", "kimi"]
        .into_iter()
        .find(|harness| *harness == name)
}

struct ResumeSpec {
    refused: &'static [&'static str],
    prompt: &'static [&'static str],
    /// in pairs of aliases
    ids: &'static [&'static str],
    /// the valued flags only a turn that opens the conversation takes
    opens: &'static [&'static str],
}

const AGY: ResumeSpec = ResumeSpec {
    refused: &[
        "-i",
        "--prompt-interactive",
        "-c",
        "--continue",
        "--input-format",
        "--remote-control",
    ],
    prompt: &["-p", "--print", "--prompt"],
    ids: &["--conversation"],
    opens: &[],
};

const GROK: ResumeSpec = ResumeSpec {
    refused: &["-c", "--continue", "--fork-session"],
    prompt: &["-p", "--single", "--prompt-file", "--prompt-json"],
    ids: &["-s", "--session-id", "-r", "--resume"],
    opens: &[],
};

const KIMI: ResumeSpec = ResumeSpec {
    refused: &["-c", "--continue", "-C"],
    prompt: &["-p", "--prompt"],
    ids: &["-S", "--session", "-r", "--resume"],
    opens: &[
        "--agent",
        "--agent-file",
        "--environment",
        "--environment-cwd",
        "-w",
        "--worktree",
    ],
};

/// a headless agy, grok or kimi command as its launcher reads its arguments
#[derive(Debug, Clone, PartialEq)]
pub struct ResumeWords {
    /// the first turn's arguments when they hold a prompt
    pub first: Option<Vec<String>>,
    /// the arguments without prompt and conversation flags
    pub base: Vec<String>,
    /// the conversation to resume, when known before a turn ran
    pub id: Option<String>,
    worktree: bool,
}

fn given(word: &str, flag: &str) -> bool {
    word == flag
        || word
            .strip_prefix(flag)
            .is_some_and(|rest| rest.starts_with('='))
}

/// `extra` before a `--` in `args`, else after them
fn insert(args: &[String], extra: Vec<String>) -> Vec<String> {
    let end = args.iter().position(|w| w == "--").unwrap_or(args.len());
    let mut out = args[..end].to_vec();
    out.extend(extra);
    out.extend_from_slice(&args[end..]);
    out
}

/// `resumeLaunch`'s words for `rest`, a harness's own arguments.
/// Returns `None` if `resumeLaunch` refuses them or a kimi command opens a worktree.
pub fn resume_words(
    harness: &str,
    rest: &[String],
    uuid: impl FnOnce() -> String,
) -> Option<ResumeWords> {
    parsed_launch(harness, rest, uuid).filter(|words| !words.worktree)
}

pub(super) fn kimi_worktree(command: &[String]) -> bool {
    resumable(command) == Some("kimi")
        && parsed_launch("kimi", &command[program_at(command) + 1..], random_uuid)
            .is_some_and(|words| words.worktree)
}

fn parsed_launch(
    harness: &str,
    rest: &[String],
    uuid: impl FnOnce() -> String,
) -> Option<ResumeWords> {
    let spec = match harness {
        "agy" => &AGY,
        "kimi" => &KIMI,
        _ => &GROK,
    };
    if harness == "agy" && rest.first().is_some_and(|w| w == "remote-control") {
        return None;
    }
    let mut base = Vec::new();
    let mut ids: Vec<(&str, String)> = Vec::new();
    let mut prompt = false;
    let mut opened = false;
    let mut worktree = false;
    let mut j = 0;
    while j < rest.len() {
        let arg = &rest[j];
        if arg == "--" {
            base.extend_from_slice(&rest[j..]);
            break;
        }
        if spec.refused.iter().any(|flag| given(arg, flag)) {
            return None;
        }
        let flags = spec.prompt.iter().chain(spec.ids).chain(spec.opens);
        let Some(valued) = flags.copied().find(|flag| given(arg, flag)) else {
            base.push(arg.clone());
            j += 1;
            continue;
        };
        let value = if arg == valued {
            j += 1;
            rest.get(j)?.clone()
        } else {
            arg[valued.len() + 1..].to_owned()
        };
        if spec.prompt.contains(&valued) {
            prompt = true;
        } else if spec.opens.contains(&valued) {
            opened = true;
            worktree |= matches!(valued, "-w" | "--worktree");
        } else {
            if harness == "kimi" && (value.is_empty() || value.starts_with('-')) {
                return None;
            }
            ids.retain(|(flag, _)| *flag != valued);
            ids.push((valued, value));
        }
        j += 1;
    }
    let id_of = |flag: &str| ids.iter().find(|(f, _)| *f == flag).map(|(_, v)| v.clone());
    if harness != "grok" {
        // as kimi reads them: its --session ahead of its --resume, the last given of each
        let id = spec.ids.chunks(2).find_map(|pair| {
            let given = ids.iter().rev().find(|(flag, _)| pair.contains(flag));
            given.map(|(_, value)| value.clone())
        });
        return (id.is_none() || !opened).then(|| ResumeWords {
            first: prompt.then(|| rest.to_vec()),
            base,
            id,
            worktree,
        });
    }
    let chosen = id_of("-r")
        .or_else(|| id_of("--resume"))
        .or_else(|| id_of("-s"))
        .or_else(|| id_of("--session-id"));
    let named = chosen.as_ref().is_some_and(|id| !id.is_empty());
    let id = chosen.unwrap_or_else(uuid);
    let first = prompt.then(|| {
        let mut extra = Vec::new();
        if !named {
            extra.extend(["-s".to_owned(), id.clone()]);
        }
        extra.extend(messaging_allow("grok", rest));
        insert(rest, extra)
    });
    Some(ResumeWords {
        first,
        base,
        id: Some(id),
        worktree,
    })
}

/// a headless agy, grok or kimi command (a prompt flag, no `--`) as its launch reads it, with the words before its arguments
fn headless(
    harness: &str,
    command: &[String],
    uuid: impl FnOnce() -> String,
) -> Option<(Vec<String>, ResumeWords)> {
    let at = program_at(command);
    let words = resume_words(harness, command.get(at + 1..).unwrap_or(&[]), uuid)?;
    (words.first.is_some() && !words.base.iter().any(|w| w == "--"))
        .then(|| (command[..at + 1].to_vec(), words))
}

/// the first run of a command spawn may resume, and the session it names: a grok or muse exec without a session of its own starts one
pub fn first_run(
    command: &[String],
    uuid: impl FnOnce() -> String,
) -> (Vec<String>, Option<String>) {
    match resumable(command) {
        Some("muse") => match muse_first_run(command, uuid) {
            Some((command, session)) => (command, Some(session)),
            None => (command.to_vec(), None),
        },
        Some("grok") => match headless("grok", command, uuid) {
            Some((mut prefix, words)) => match (words.first, words.id) {
                (Some(first), Some(id)) if !id.is_empty() => {
                    prefix.extend(first);
                    (prefix, Some(id))
                }
                _ => (command.to_vec(), None),
            },
            None => (command.to_vec(), None),
        },
        _ => (command.to_vec(), None),
    }
}

/// the session a resumed run of `command` names: codex's from its hooks or its output, agy's and kimi's from the file their hooks report it
/// in, grok's and muse's the one it was given
pub fn resume_session(command: &[String], session: Option<&str>) -> Option<String> {
    let session = match (session, resumable(command)) {
        (session, Some("kimi")) => {
            let (_, words) = headless("kimi", command, random_uuid)?;
            session.map(str::to_owned).or(words.id)
        }
        (None, Some("agy")) => headless("agy", command, random_uuid).and_then(|(_, w)| w.id),
        (session, _) => session.map(str::to_owned),
    };
    session.filter(|s| session_shaped(s))
}

/// a resumed run's words before its prompt, which goes last; None for any other command, an ephemeral codex, a muse without a session log, or one that is not headless
pub fn resume_base(command: &[String], session: &str) -> Option<Vec<String>> {
    if !session_shaped(session) {
        return None;
    }
    let harness = resumable(command)?;
    if harness == "codex" {
        let mut argv = resume_argv(command, session, "")?;
        argv.pop();
        return Some(argv);
    }
    if harness == "muse" {
        return muse_resume_base(command, session);
    }
    let (mut out, words) = headless(harness, command, random_uuid)?;
    out.extend(words.base);
    let flag = match harness {
        "agy" => "--conversation",
        "kimi" => "-S",
        _ => "--resume",
    };
    out.extend([flag.to_owned(), session.to_owned(), "-p".to_owned()]);
    Some(out)
}

/// messages as one resume prompt: each framed as a channel push, joined by a blank line
pub fn framed(messages: &[Value]) -> String {
    messages
        .iter()
        .map(|message| format!("{PREAMBLE}\n\n{}", wrap_message(message)))
        .collect::<Vec<_>>()
        .join("\n\n")
}

/// a durable spawn's hibernation ref, as `JSON.stringify` writes it for `parseHoldRef`, its program found on PATH so the broker's waker runs the same binary
pub fn durable_ref(
    harness: &str,
    session: &str,
    cwd: &str,
    base: &[String],
    idle_s: f64,
    parent: &str,
    env: &Env,
) -> String {
    let at = program_at(base);
    let word = &base[at];
    let program = if word.contains('/') {
        resolve(cwd, word)
    } else {
        which_on_path(word, env).unwrap_or_else(|| word.clone())
    };
    let argv: Vec<String> = base
        .iter()
        .enumerate()
        .map(|(i, word)| js_string(if i == at { &program } else { word }))
        .collect();
    let idle = if idle_s.is_finite() {
        js_num(idle_s)
    } else {
        "null".to_owned()
    };
    format!(
        "{{\"harness\":{},\"session\":{},\"cwd\":{},\"argv\":[{}],\"idle_s\":{idle},\"parent\":{}}}",
        js_string(harness),
        js_string(session),
        js_string(cwd),
        argv.join(","),
        js_string(parent)
    )
}

/// why a durable spawn cannot keep `reference`, else None
pub fn ref_problem(reference: &str) -> Option<String> {
    let chars = reference.encode_utf16().count();
    if chars > LIMITS.wake_ref_chars as usize {
        return Some(format!(
            "its resume command and directory take {chars} characters, over {}",
            LIMITS.wake_ref_chars
        ));
    }
    if reference.chars().any(|c| c <= '\u{1f}' || c == '\u{7f}') {
        return Some("its resume command holds control characters".to_owned());
    }
    find_secret(reference).map(|_| "its resume command looks like it carries a credential".into())
}

/// the claim with which a spawn holds its worker's endpoint once the harness exited: its grant, the spawner's lineage, `process` its own
pub struct HoldClaim<'a> {
    pub name: &'a str,
    pub harness: &'a str,
    pub cwd: &'a str,
    pub session: &'a str,
    pub lineage: &'a [String],
    pub grant: &'a str,
    pub process: &'a str,
    pub env: &'a Env,
}

pub fn hold_claim(options: &HoldClaim) -> Claim {
    let mut claim = Claim::new();
    claim.insert("handle".into(), Value::from(options.name));
    claim.insert("harness".into(), Value::from(options.harness));
    claim.insert("cwd".into(), Value::from(options.cwd));
    claim.insert(
        "session".into(),
        Value::from(format!("env:{}", options.session)),
    );
    claim.insert("process".into(), Value::from(options.process));
    claim.insert("exact".into(), Value::Bool(true));
    claim.insert(
        "labels".into(),
        Value::Object(labels_for(options.env, &short_hostname)),
    );
    if !options.lineage.is_empty() {
        claim.insert("lineage".into(), Value::from(options.lineage.to_vec()));
    }
    claim.insert("grant".into(), Value::from(options.grant));
    claim
}

/// the durable ref a hold keeps for its endpoint, if any
pub type Durable<'a> = &'a dyn Fn(&Value) -> Option<String>;

/// a held endpoint
pub struct Held {
    pub client: Client,
    pub endpoint: Value,
    /// the durable ref the broker took, when it did
    pub durable: Option<String>,
    /// the session's resume token, before any harness run claims the session and replaces it
    pub token: Option<String>,
}

async fn claim_and_wake(
    client: &Client,
    claim: Claim,
    handle: &str,
    durable: Option<Durable<'_>>,
    log: &mut dyn FnMut(&str),
) -> Result<(Value, Option<String>, Option<String>), CallError> {
    let mut hello = Map::new();
    hello.insert("claim".into(), Value::Object(claim));
    let reply = client.hello(hello).await?;
    let endpoint = get(&reply, "endpoint")
        .filter(|value| value.is_object())
        .ok_or_else(|| CallError::relay("unauthorized", "the claim returned no endpoint"))?;
    let token = get(&reply, "token")
        .and_then(Value::as_str)
        .filter(|t| !t.is_empty())
        .map(str::to_owned);
    let mut kept = durable.and_then(|durable| durable(endpoint));
    let mut wake = json!({ "via": "spawn-resume" });
    if let Some(kept) = &kept {
        wake["ref"] = Value::from(kept.as_str());
    }
    if let Err(error) = client.request("wake", wake).await {
        if kept.is_none()
            || !matches!(&error, CallError::Relay { code, .. } if code != "unauthorized")
        {
            return Err(error);
        }
        client
            .request("wake", json!({ "via": "spawn-resume" }))
            .await?;
        kept = None;
        log(&format!(
            "{CLI_NAME} spawn: {handle} is held, not durably: {}",
            error.message()
        ));
    }
    Ok((endpoint.clone(), kept, token))
}

fn retry_hold(error: &CallError, ticket: bool) -> bool {
    error.is_broker_stopping()
        || (!error.is_relay() && !error.is_sandbox_blocked())
        || (ticket && matches!(error, CallError::Relay { code, .. } if code == "unavailable"))
}

/// Reclaim with the same grant or ticket. A resumed connection alone cannot install a durable wake.
pub async fn hold_endpoint(
    env: &Env,
    claim: Claim,
    durable: Option<Durable<'_>>,
    log: &mut dyn FnMut(&str),
) -> Option<Held> {
    let handle = claim
        .get("handle")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let dir = relay_dir(env);
    let deadline = tokio::time::Instant::now() + RECLAIM;
    loop {
        let install = async {
            let client = connect_broker(&dir, None).await?;
            let (endpoint, durable, token) =
                claim_and_wake(&client, claim.clone(), handle, durable, log).await?;
            Ok::<_, CallError>(Held {
                client,
                endpoint,
                durable,
                token,
            })
        };
        let error = match tokio::time::timeout_at(deadline, install).await {
            Ok(Ok(held)) => return Some(held),
            Ok(Err(error)) => error,
            Err(_) => CallError::Io("the relay broker did not answer in time".into()),
        };
        if !retry_hold(&error, claim.contains_key("ticket"))
            || tokio::time::Instant::now() + RECLAIM_PAUSE >= deadline
        {
            log(&cannot_hold(handle, &error));
            return None;
        }
        tokio::time::sleep(RECLAIM_PAUSE).await;
    }
}

fn cannot_hold(handle: &str, error: &CallError) -> String {
    format!(
        "{CLI_NAME} spawn: {handle} cannot be held for a resume: {}",
        error.message()
    )
}

/// SIGINT, SIGTERM and SIGHUP caught from now on, instead of ending the process, until the listener drops
pub fn watch_signals() -> Listener {
    Listener::new(&STOPS)
}

/// why a hold let go
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HoldEnd {
    Idle,
    Ended,
    Signal,
}

async fn let_go(held: &Held, why: HoldEnd) -> HoldEnd {
    if let Some(reference) = &held.durable {
        let params = json!({ "wake": SPAWN_PROVIDER, "ref": reference });
        let _ = held.client.request("hibernate", params).await;
    }
    held.client.close();
    why
}

fn elapsed_ms(start: Instant) -> f64 {
    start.elapsed().as_secs_f64() * 1000.0
}

/// holds a worker's endpoint until it was idle for `idle_s` seconds, a signal came or its connection closed (`spawn_end`, or the broker going
/// away). Each batch of messages, taken and marked read once nothing else runs, starts one resumed run (`resume`); the idle time starts again
/// after it. `before_go` runs as the hold lets go; a durable hold then hibernates the endpoint by the built-in waker, waiting for the answer
pub async fn hold_loop<R, F>(
    held: &Held,
    idle_s: f64,
    signals: &mut Listener,
    mut resume: R,
    before_go: impl FnOnce(),
) -> HoldEnd
where
    R: FnMut(Vec<Value>) -> F,
    F: Future<Output = ()>,
{
    let client = &held.client;
    let idle_ms = idle_s * 1000.0;
    let start = Instant::now();
    let mut deadline = idle_ms;
    loop {
        if signals.caught() {
            before_go();
            return let_go(held, HoldEnd::Signal).await;
        }
        let left = deadline - elapsed_ms(start);
        let wait_s = if left > 0.0 {
            (left / 1000.0).min(LIMITS.wait_max_s as f64)
        } else {
            0.0
        };
        let params = json!({ "wait_s": wait_s, "offer": true });
        let page = tokio::select! {
            page = client.request("inbox", params) => page,
            () = signals.next() => {
                before_go();
                return let_go(held, HoldEnd::Signal).await;
            }
        };
        let Ok(page) = page else {
            client.close();
            return HoldEnd::Ended;
        };
        let messages = list_of(get(&page, "messages"));
        if !messages.is_empty() {
            let seqs: Vec<Value> = messages
                .iter()
                .filter_map(|message| get(message, "seq").cloned())
                .collect();
            let mut injected = json!({ "seqs": seqs, "read": seqs });
            if let Some(hold) = get(&page, "hold") {
                injected["hold"] = hold.clone();
            }
            let status = json!({ "state": "working", "note": "" });
            let told = match client.request("injected", injected).await {
                Ok(_) => client.request("status", status).await,
                Err(error) => Err(error),
            };
            if told.is_err() {
                client.close();
                return HoldEnd::Ended;
            }
            resume(messages.to_vec()).await;
            deadline = elapsed_ms(start) + idle_ms;
            continue;
        }
        if left <= 0.0 {
            before_go();
            return let_go(held, HoldEnd::Idle).await;
        }
    }
}

/// the message that woke a run and came from the worker's parent, the newest of them
pub fn woke_by(messages: &[Value]) -> Option<String> {
    messages
        .iter()
        .rev()
        .find(|m| get(m, "relation").and_then(Value::as_str) == Some("parent"))
        .and_then(|m| get(m, "id"))
        .and_then(Value::as_str)
        .map(str::to_owned)
}

/// the conversation id a harness's hooks wrote to `file`, when it is one
pub fn read_conversation(file: Option<&str>) -> Option<String> {
    let bytes = std::fs::read(file?).ok()?;
    let text = String::from_utf8_lossy(&bytes);
    let id = text.trim_matches(js_space);
    session_shaped(id).then(|| id.to_owned())
}

/// the variable that names the file a harness's hooks report its conversation in, for the ones that choose their own id
pub fn reported(harness: &str) -> Option<&'static str> {
    match harness {
        "agy" => Some("SCP_AGY_CONVERSATION_FILE"),
        "kimi" => Some("SCP_KIMI_SESSION_FILE"),
        _ => None,
    }
}

/// a private directory under the relay's directory for `harness` (agy or kimi) for one spawn's conversation file
pub fn conversation_dir(env: &Env, harness: &str) -> std::io::Result<String> {
    let parent = join(&[&scp_mcp::identity::relay_dir(env), harness]);
    private_dir(&parent)?;
    let template = std::ffi::CString::new(join(&[&parent, "spawn-XXXXXX"]))?;
    let mut bytes = template.into_bytes_with_nul();
    // SAFETY: mkdtemp rewrites the template, a NUL-terminated buffer it owns for the call
    if unsafe { libc::mkdtemp(bytes.as_mut_ptr().cast()) }.is_null() {
        return Err(std::io::Error::last_os_error());
    }
    bytes.pop();
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::open::tests::{answer, scripted};
    use scp_core::protocol::BROKER_STOPPING;

    #[test]
    fn a_sandbox_blocked_socket_ends_the_hold_even_with_a_ticket() {
        let blocked = CallError::Io("the sandbox blocks the relay socket (EPERM)".into());
        for ticket in [false, true] {
            assert!(!retry_hold(&blocked, ticket));
            assert!(retry_hold(&CallError::Io("EOF".into()), ticket));
        }
    }

    #[test]
    fn a_missing_endpoint_fails_before_wake_or_reconnect() {
        let ((held, log), seen) = scripted(
            "no-endpoint",
            |_, _| Some(json!({ "result": { "endpoint": null } })),
            |env| async move {
                let mut log = Vec::new();
                let mut claim = Claim::new();
                claim.insert("handle".into(), json!("w"));
                let mut note = |line: &str| log.push(line.to_owned());
                let held = hold_endpoint(&env, claim, None, &mut note).await;
                (held, log)
            },
        );
        assert!(held.is_none());
        assert_eq!(seen.len(), 1);
        assert_eq!(
            log,
            ["swarm spawn: w cannot be held for a resume: the claim returned no endpoint"]
        );
    }

    #[test]
    fn a_refused_durable_wake_falls_back_and_logs_only_after_success() {
        for code in ["unavailable", "invalid_params"] {
            let ((held, log), seen) = scripted(
                "fallback",
                move |at, request| match request["method"].as_str() {
                    Some("hello") => Some(answer(None)),
                    Some("wake") if request["params"]["ref"] == "durable" => Some(json!({
                        "error": { "message": "ref refused", "data": { "code": code } }
                    })),
                    Some("wake") if at == 1 => None,
                    _ => Some(json!({ "result": {} })),
                },
                |env| async move {
                    let mut log = Vec::new();
                    let mut claim = Claim::new();
                    claim.insert("handle".into(), json!("w"));
                    let keep = |_: &Value| Some("durable".to_owned());
                    let mut note = |line: &str| log.push(line.to_owned());
                    let held = hold_endpoint(&env, claim, Some(&keep), &mut note).await;
                    (held, log)
                },
            );
            assert!(held.unwrap().durable.is_none());
            assert_eq!(log, ["swarm spawn: w is held, not durably: ref refused"]);
            assert_eq!(seen.len(), 6);
            for at in [2, 5] {
                assert_eq!(seen[at].1["params"], json!({ "via": "spawn-resume" }));
            }
        }
    }

    #[test]
    fn the_initial_hold_reclaims_its_session_after_a_stop_or_eof_but_not_a_denial() {
        for first in [BROKER_STOPPING, "EOF", "denied"] {
            let ((held, log), seen) = scripted(
                "hold",
                move |at, request| match (at, request["method"].as_str().unwrap_or_default()) {
                    (_, "hello") => Some(json!({
                        "result": { "endpoint": { "id": "worker" }, "token": format!("token-{at}") }
                    })),
                    (1, "wake") if first == "EOF" => None,
                    (1, "wake") => Some(answer(Some(first))),
                    _ => Some(json!({ "result": { "ok": true } })),
                },
                |env| async move {
                    let claim = json!({
                        "handle": "w", "harness": "codex", "session": "env:one",
                        "grant": "g", "exact": true,
                    });
                    let claim = claim.as_object().unwrap().clone();
                    let mut log = Vec::new();
                    let mut note = |line: &str| log.push(line.to_owned());
                    let keep = |_: &Value| Some("durable".to_owned());
                    let held = hold_endpoint(&env, claim, Some(&keep), &mut note).await;
                    if let Some(held) = &held {
                        let reply = held.client.request("whoami", json!({})).await;
                        assert_eq!(reply, Ok(json!({ "ok": true })));
                    }
                    (held, log)
                },
            );
            if first == "denied" {
                assert!(held.is_none());
                assert_eq!(seen.len(), 2);
                assert_eq!(log, ["swarm spawn: w cannot be held for a resume: denied"]);
                continue;
            }
            assert!(log.is_empty());
            let held = held.unwrap();
            assert_eq!(held.token.as_deref(), Some("token-2"));
            assert_eq!(held.durable.as_deref(), Some("durable"));
            assert_eq!(seen.len(), 5);
            assert_eq!(seen[0].1["params"], seen[2].1["params"]);
            assert_eq!(seen[1].1["params"], seen[3].1["params"]);
            assert_eq!(seen[3].1["params"]["ref"], "durable");
            assert_eq!(seen[4].0, 2);
        }
    }
}
