//! `obj`, `space`, `initiative` and `cycle`: the objectives tracker from the command line.

pub mod call;
pub mod fleet;
pub mod import;
pub mod prs;

use crate::fleet::json::Json;
use crate::fleet::result_of;
use crate::messages::read_body;
use crate::open::{Opened, with_opened};
use crate::spawn::text::random_uuid;
use crate::term::{note, out};
use crate::{Call, Done, Fail, Run, Verb};
use call::{ObjCall, obj_call, obj_reads_stdin, resolve_obj_call};
use scp_core::protocol::CLI_NAME;
use scp_core::protocol::RelayError;
use scp_mcp::LocalFuture;
use scp_mcp::client::CallError;
use scp_mcp::obj_client::{call_error, with_objectives};
use scp_mcp::objectives::{obj_event_line, obj_lines};
use scp_objectives::ObjectivesClient;
use serde_json::{Map, Value};
use std::cell::RefCell;
use std::future::Future;

pub const VERBS: &[Verb] = &[
    Verb {
        name: "obj",
        run: Run::Parsed(objectives),
    },
    Verb {
        name: "space",
        run: Run::Parsed(objectives),
    },
    Verb {
        name: "initiative",
        run: Run::Parsed(objectives),
    },
    Verb {
        name: "cycle",
        run: Run::Parsed(objectives),
    },
];

fn objectives(call: &Call) -> Done {
    let words = &call.parsed.positionals;
    let mut checked = words.clone();
    if obj_reads_stdin(call.verb, words) {
        checked.truncate(2);
        checked.push("-".into());
        checked.extend(words.iter().skip(3).cloned());
    }
    let checked = obj_call(call.verb, &call.parsed, &checked, &mut random_uuid)?;
    if checked.method == "obj_import" && checked.params.get("apply") != Some(&Value::Bool(true)) {
        let plan = import_plan(&checked.params)?;
        if call.parsed.on("json") {
            let items: Vec<Value> = plan.items.iter().map(|row| row.to_json()).collect();
            let shown = serde_json::json!({
                "space": plan.space,
                "rosterSpace": plan.roster_space,
                "items": items,
                "skipped": plan.skipped,
            });
            out(&serde_json::to_string_pretty(&shown).unwrap_or_default());
        } else {
            for line in import::plan_lines(&plan) {
                out(&line);
            }
            note(&format!(
                "a dry run: nothing written; {CLI_NAME} obj import-ledger ... --apply writes it"
            ));
        }
        return Ok(0);
    }
    with_opened(call, run)
}

/// `obj pr-sync`: reads the space's PR links with the user's own gh, only when the space's pr_source is gh, once or every `interval` s
async fn pr_sync_loop(
    client: &ObjectivesClient,
    params: &Map<String, Value>,
    json: bool,
    env: &scp_mcp::ps::Env,
    page_max: Option<u64>,
) -> Done {
    let asker = asker(client);
    let space = params
        .get("space")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if prs::pr_source(asker, space).await?.as_deref() != Some("gh") {
        return Err(crate::usage(format!(
            "{space} does not read pull requests: {CLI_NAME} space set {space} --pr-source gh turns it on"
        )));
    }
    let Some(gh) = crate::spawn::argv::which_on_path("gh", env) else {
        return Err(crate::usage(
            "obj pr-sync reads pull requests with gh, which is not on PATH",
        ));
    };
    let view = |url: &str| -> Result<Value, String> {
        let child = std::process::Command::new(&gh)
            .args(["pr", "view", url, "--json", prs::GH_PR_FIELDS])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .map_err(|error| error.to_string())?;
        let pid = child.id();
        let (done, waited) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = done.send(child.wait_with_output());
        });
        let run = match waited.recv_timeout(std::time::Duration::from_secs(30)) {
            Ok(run) => run.map_err(|error| error.to_string())?,
            Err(_) => {
                // SAFETY: signals the gh child this call started, which has not been reaped
                unsafe { libc::kill(pid as libc::pid_t, libc::SIGKILL) };
                return Err("gh did not answer within 30 s".into());
            }
        };
        if !run.status.success() {
            let stderr = String::from_utf8_lossy(&run.stderr);
            let first = stderr.trim().lines().next().unwrap_or_default().to_owned();
            return Err(if first.is_empty() {
                format!("gh exited {}", run.status.code().unwrap_or(1))
            } else {
                first
            });
        }
        serde_json::from_slice(&run.stdout).map_err(|error| error.to_string())
    };
    let once = params.get("once") == Some(&Value::Bool(true));
    let interval = params
        .get("interval")
        .and_then(Value::as_u64)
        .unwrap_or(300);
    loop {
        if prs::pr_source(asker, space).await?.as_deref() != Some("gh") {
            note(&format!(
                "{space} no longer reads pull requests (its pr_source changed); stopping"
            ));
            return Ok(0);
        }
        let report = prs::pr_sync(asker, space, &view, &mut random_uuid, page_max).await?;
        if json {
            out(&report.to_json().to_string());
        } else {
            for (_, url, signal) in &report.signals {
                out(&format!("{signal}  {url}"));
            }
            for (url, error) in &report.failed {
                note(&format!("could not read {url}: {error}"));
            }
            out(&format!(
                "{} pull requests read, {} updated, {} signals",
                report.checked,
                report.written,
                report.signals.len()
            ));
        }
        if once {
            return Ok(if report.failed.is_empty() { 0 } else { 1 });
        }
        tokio::time::sleep(std::time::Duration::from_secs(interval)).await;
    }
}

/// the plan an import-ledger call makes from its files, read relative to the working directory
fn import_plan(params: &Map<String, Value>) -> Result<import::ImportPlan, Fail> {
    let read = |key: &str| -> Result<Option<(String, String)>, Fail> {
        let Some(path) = params.get(key).and_then(Value::as_str) else {
            return Ok(None);
        };
        let text = std::fs::read_to_string(path)
            .map_err(|error| crate::usage(format!("cannot read {path}: {error}")))?;
        let source = path.rsplit('/').next().unwrap_or(path).to_owned();
        Ok(Some((text, source)))
    };
    let ledger = read("ledger")?;
    let roster = read("roster")?;
    let repos: std::collections::HashMap<String, String> = params
        .get("repos")
        .and_then(Value::as_object)
        .map(|repos| {
            repos
                .iter()
                .filter_map(|(k, v)| v.as_str().map(|v| (k.clone(), v.to_owned())))
                .collect()
        })
        .unwrap_or_default();
    let text = |key: &str| params.get(key).and_then(Value::as_str).unwrap_or_default();
    Ok(import::plan_import(
        ledger
            .as_ref()
            .map(|(text, source)| import::Source { text, source }),
        roster
            .as_ref()
            .map(|(text, source)| import::Source { text, source }),
        text("space"),
        text("roster_space"),
        &repos,
    ))
}

/// an objectives refusal, or the connection's error, as the command's failure
pub(crate) fn obj_fail(error: RelayError) -> Fail {
    Fail::Call(call_error(error))
}

type Asked<'a> = std::pin::Pin<Box<dyn Future<Output = Result<Value, Fail>> + 'a>>;

/// the `ask` the objectives helpers take, over the objectives client
fn asker<'a>(
    client: &'a ObjectivesClient,
) -> impl FnMut(&'static str, Map<String, Value>) -> Asked<'a> + Copy + 'a {
    move |method: &'static str, params: Map<String, Value>| -> Asked<'a> {
        Box::pin(async move { client.call_raw(method, params).await.map_err(obj_fail) })
    }
}

/// `work` with the objectives client over the command's broker connection; `last` keeps the latest reply as the broker wrote it
async fn with_broker<W, WF, T>(opened: &Opened, last: &RefCell<Option<Json>>, work: W) -> T
where
    W: FnOnce(ObjectivesClient) -> WF,
    WF: Future<Output = T>,
{
    with_objectives(
        |method, params| async move {
            let reply = opened.client.request_line(&method, params).await?;
            let json = result_of(&reply).map_err(|fail| match fail {
                Fail::Call(error) => error,
                Fail::Usage(message) => CallError::Io(message),
            })?;
            let value = json.to_value();
            *last.borrow_mut() = Some(json);
            Ok(value)
        },
        work,
    )
    .await
}

fn run<'a>(call: &'a Call<'a>, opened: &'a Opened) -> LocalFuture<'a, Done> {
    Box::pin(async move {
        if !opened.capabilities.iter().any(|c| c == "objectives") {
            return Err(Fail::Call(CallError::Relay {
                code: "unavailable".into(),
                message: format!("{} serves no objectives: update it", opened.place()),
                retry_after_s: None,
            }));
        }
        let mut parsed = call.parsed.clone();
        if parsed.text("body") == Some("-") {
            let body = read_body(None).await?;
            for (key, value) in parsed.values.iter_mut() {
                if key == "body" {
                    *value = crate::args::Val::Text(body.clone());
                }
            }
        }
        let positionals = &parsed.positionals;
        let words: Vec<String> = if obj_reads_stdin(call.verb, positionals) {
            let mut words = positionals[..2.min(positionals.len())].to_vec();
            words.push(read_body(None).await?);
            words.extend(positionals.iter().skip(3).cloned());
            words
        } else {
            positionals.clone()
        };
        let call_made = obj_call(call.verb, &parsed, &words, &mut random_uuid)?;
        if call_made.method == "obj_wake"
            && !opened.capabilities.iter().any(|c| c == "objectives.wake")
        {
            return Err(Fail::Call(CallError::Relay {
                code: "unavailable".into(),
                message: format!("{} serves no wakes (objectives.wake)", opened.place()),
                retry_after_s: None,
            }));
        }
        let last = RefCell::new(None);
        let (parsed, last) = (&parsed, &last);
        with_broker(opened, last, |client| async move {
            send(call, opened, parsed, call_made, &client, last).await
        })
        .await
    })
}

/// sends the command's objectives call, with the reads it needs first, and shows the answer
async fn send(
    call: &Call<'_>,
    opened: &Opened,
    parsed: &crate::args::Parsed,
    mut call_made: ObjCall,
    client: &ObjectivesClient,
    last: &RefCell<Option<Json>>,
) -> Done {
    if call_made.method == "obj_pr_sync" {
        return pr_sync_loop(
            client,
            &call_made.params,
            parsed.on("json"),
            call.env,
            opened.obj_page_max,
        )
        .await;
    }
    if call_made.method == "obj_import" {
        let plan = import_plan(&call_made.params)?;
        let report =
            import::apply_import(&plan, asker(client), &mut random_uuid, opened.obj_page_max)
                .await?;
        if parsed.on("json") {
            out(&serde_json::to_string_pretty(&report.to_json()).unwrap_or_default());
        } else {
            for line in import::report_lines(&report) {
                out(&line);
            }
        }
        return Ok(if report.failed.is_empty() { 0 } else { 1 });
    }
    resolve_obj_call(&mut call_made, asker(client)).await?;
    let json = parsed.on("json");
    if call_made.method == "obj_watch" {
        return watch(opened, client, call_made, json).await;
    }
    let result = client
        .call_raw(call_made.method, call_made.params)
        .await
        .map_err(obj_fail)?;
    if json {
        let written = last.borrow_mut().take();
        out(&written.unwrap_or_else(|| Json::from(&result)).pretty());
    } else {
        for line in obj_lines(call_made.method, &result) {
            out(&line);
        }
    }
    Ok(0)
}

extern "C" fn interrupted(_: libc::c_int) {
    // SAFETY: _exit is async-signal-safe, and every line went out unbuffered
    unsafe { libc::_exit(0) }
}

/// streams objectives events until Ctrl-C; one item's events when the call names one
async fn watch(opened: &Opened, client: &ObjectivesClient, mut call: ObjCall, json: bool) -> Done {
    // SAFETY: installs a handler that only calls _exit
    unsafe {
        libc::signal(
            libc::SIGINT,
            interrupted as extern "C" fn(libc::c_int) as libc::sighandler_t,
        );
    }
    let mut item = None;
    if let Some(wanted) = call.item.take() {
        let mut get = Map::new();
        get.insert("item".into(), Value::from(wanted));
        let view = client.call_raw("obj_get", get).await.map_err(obj_fail)?;
        item = view.get("id").and_then(Value::as_str).map(str::to_owned);
        let space = view.get("space").cloned().unwrap_or(Value::Null);
        call.params
            .insert("spaces".into(), Value::from(vec![space]));
    }
    let mut events = opened.client.notifications();
    let watching = Json::from(
        &client
            .call_raw("obj_watch", call.params)
            .await
            .map_err(obj_fail)?,
    );
    if !json {
        let names: Vec<&str> = watching
            .get("watching")
            .map(Json::items)
            .unwrap_or_default()
            .iter()
            .filter_map(Json::as_str)
            .collect();
        let names = if names.is_empty() {
            "nothing".to_owned()
        } else {
            names.join(", ")
        };
        note(&format!("watching {names} (Ctrl-C to stop)"));
    }
    while let Some(line) = events.recv().await {
        let Some(message) = Json::parse(&line) else {
            continue;
        };
        if message.get("method").and_then(Json::as_str) != Some("obj") {
            continue;
        }
        let params = message.get("params").cloned().unwrap_or(Json::Null);
        if params.get("type").and_then(Json::as_str) == Some("lagged") {
            note(
                "watch fell behind and stopped: run it again, missed events are in obj show --events",
            );
            return Ok(1);
        }
        let of = params
            .get("event")
            .and_then(|e| e.get("item"))
            .and_then(Json::as_str);
        if item.is_some() && of != item.as_deref() {
            continue;
        }
        out(&if json {
            params.compact()
        } else {
            obj_event_line(&params.to_value())
        });
    }
    Ok(0)
}
