//! `topic`, `sub`, `unsub` and `pub`: topics an agent publishes to once for all their subscribers.

use crate::args::Parsed;
use crate::fleet::ask;
use crate::messages::{attachments, read_body};
use crate::open::{Opened, with_opened};
use crate::scope::rules::Params;
use crate::term::out;
use crate::{Call, Done, Fail, usage};
use scp_core::protocol::CLI_NAME;
use scp_mcp::LocalFuture;
use scp_mcp::client::CallError;
use scp_mcp::tools::{publish_text, topic_text};
use serde_json::Value;

const FLAGS: [&str; 8] = [
    "open",
    "restricted",
    "unrestricted",
    "retain",
    "no-sub",
    "pub",
    "rm",
    "all",
];

/// a topic as a shell names it: `#` starts a comment there, so `news` is `#news` and `acme/news` is `acme/#news`
pub fn topic_arg(word: &str) -> String {
    let at = word.rfind('/').map_or(0, |slash| slash + 1);
    let (owner, name) = word.split_at(at);
    if name.starts_with('#') {
        word.to_owned()
    } else {
        format!("{owner}#{name}")
    }
}

fn count(value: &str, flag: &str) -> Result<Value, Fail> {
    (value.len() <= 9 && value.bytes().all(|b| b.is_ascii_digit()))
        .then(|| value.parse::<u32>().ok())
        .flatten()
        .map(Value::from)
        .ok_or_else(|| usage(format!("{flag} takes a message count")))
}

fn words_of(verb: &str) -> Fail {
    usage(match verb {
        "topic" => format!(
            "{CLI_NAME} topic takes create <name> [--open] [--restricted] [--retain N] [--no-sub], add <topic> <agent> [--pub] [--no-sub] [--rm], open <topic> [tree|group:<name>|org|private|--all] [--restricted|--unrestricted] [--retain N], ls [topic] or rm <topic>"
        ),
        "sub" => {
            format!("{CLI_NAME} sub takes <topic> [--replay [N]], or <topic> --mute|--unmute")
        }
        _ => format!("{CLI_NAME} unsub takes <topic>"),
    })
}

/// the request a `topic`, `sub` or `unsub` command sends, checked as `topicCall` checks it
pub fn topic_call(verb: &str, parsed: &Parsed) -> Result<(&'static str, Params), Fail> {
    if verb == "topic" {
        return topic_command(parsed);
    }
    let words = &parsed.positionals;
    let Some(name) = words.first().filter(|name| !name.is_empty()) else {
        return Err(words_of(verb));
    };
    let mut params: Params = vec![("topic", Value::from(topic_arg(name)))];
    if verb == "unsub" {
        return if words.len() > 1 {
            Err(words_of(verb))
        } else {
            Ok(("unsubscribe", params))
        };
    }
    let (mute, unmute, replay) = (parsed.on("mute"), parsed.on("unmute"), parsed.on("replay"));
    let last = words.get(1);
    if words.len() > 2
        || (last.is_some() && !replay)
        || ((mute || unmute) && (replay || mute == unmute))
    {
        return Err(words_of(verb));
    }
    if mute || unmute {
        params.push(("muted", Value::Bool(mute)));
        return Ok(("mute", params));
    }
    if replay {
        let replay = last.map_or(Ok(Value::Bool(true)), |n| count(n, "--replay"))?;
        params.push(("replay", replay));
    }
    Ok(("subscribe", params))
}

fn topic_command(parsed: &Parsed) -> Result<(&'static str, Params), Fail> {
    let refused = || words_of("topic");
    let words = &parsed.positionals;
    let action = words.first().map_or("ls", String::as_str);
    let name = words.get(1).filter(|name| !name.is_empty());
    let third = words.get(2).filter(|word| !word.is_empty());
    let flags: &[&str] = match action {
        "create" => &["open", "restricted", "retain", "no-sub"],
        "add" => &["pub", "no-sub", "rm"],
        "open" => &["all", "restricted", "unrestricted", "retain"],
        "ls" | "rm" => &[],
        _ => return Err(refused()),
    };
    let most = if matches!(action, "add" | "open") {
        3
    } else {
        2
    };
    if words.len() > most || (name.is_none() && action != "ls") {
        return Err(refused());
    }
    if let Some(flag) = FLAGS
        .iter()
        .find(|flag| parsed.has(flag) && !flags.contains(flag))
    {
        return Err(usage(format!(
            "{CLI_NAME} topic {action} does not take --{flag}"
        )));
    }
    let mut params: Params = Vec::new();
    if let Some(name) = name {
        params.push(("topic", Value::from(topic_arg(name))));
    }
    let retain = parsed
        .text("retain")
        .map(|n| count(n, "--retain"))
        .transpose()?
        .map(|n| ("retain", n));
    let unsubscribed = parsed
        .on("no-sub")
        .then_some(("subscribe", Value::Bool(false)));
    let restricted = parsed
        .on("restricted")
        .then(|| ("publish", Value::from("restricted")));
    let method = match action {
        "create" => {
            params.extend(parsed.on("open").then_some(("open", Value::Bool(true))));
            params.extend(restricted);
            params.extend(retain);
            params.extend(unsubscribed);
            "topic_create"
        }
        "add" => {
            let remove = parsed.on("rm");
            let Some(agent) =
                third.filter(|_| !(remove && (parsed.on("pub") || parsed.on("no-sub"))))
            else {
                return Err(refused());
            };
            params.push(("endpoint", Value::from(agent.as_str())));
            params.extend(parsed.on("pub").then_some(("publish", Value::Bool(true))));
            params.extend(unsubscribed);
            params.extend(remove.then_some(("remove", Value::Bool(true))));
            "topic_add"
        }
        "open" => {
            let all = parsed.on("all");
            if (all && third.is_some()) || (parsed.on("restricted") && parsed.on("unrestricted")) {
                return Err(refused());
            }
            let to = if all {
                Some("all")
            } else {
                third.map(String::as_str)
            };
            params.extend(to.map(|to| ("to", Value::from(to))));
            params.extend(restricted);
            params.extend(
                parsed
                    .on("unrestricted")
                    .then(|| ("publish", Value::from("subscribers"))),
            );
            params.extend(retain);
            if params.len() == 1 {
                return Err(refused());
            }
            "topic_open"
        }
        "rm" => "topic_rm",
        _ => "topics",
    };
    Ok((method, params))
}

pub fn topic(call: &Call) -> Done {
    topic_call(call.verb, &call.parsed)?;
    with_opened(call, run)
}

/// the lines a topic method's answer, or a publish's, prints
pub fn topic_lines(method: &str, result: &Value) -> Vec<String> {
    if method == "publish" {
        publish_text(result)
    } else {
        topic_text(method, result)
    }
}

pub fn run<'a>(call: &'a Call<'a>, opened: &'a Opened) -> LocalFuture<'a, Done> {
    Box::pin(async move {
        let parsed = &call.parsed;
        let words = &parsed.positionals;
        let publishes = call.verb == "pub";
        let name = words.first().filter(|n| !n.is_empty() && words.len() <= 2);
        if publishes && name.is_none() {
            return Err(usage(format!(
                "{CLI_NAME} pub needs a topic: {CLI_NAME} pub <topic> [text|-]"
            )));
        }
        if !opened.capabilities.iter().any(|c| c == "topics") {
            return Err(Fail::Call(CallError::Relay {
                code: "unavailable".into(),
                message: format!("{} serves no topics: update it", opened.place()),
                retry_after_s: None,
            }));
        }
        let (method, params) = match name.filter(|_| publishes) {
            Some(name) => {
                let body = read_body(words.get(1).map(String::as_str)).await?;
                let mut params: Params = vec![
                    ("topic", Value::from(topic_arg(name))),
                    ("body", Value::from(body)),
                ];
                if let Some(thread) = parsed.text("thread").filter(|t| !t.is_empty()) {
                    params.push(("thread", Value::from(thread)));
                }
                if parsed.on("private") {
                    params.push(("data_class", Value::from("private")));
                }
                let attached = attachments(parsed.list("attach"));
                if !attached.is_empty() {
                    params.push(("attachments", Value::Array(attached)));
                }
                ("publish", params)
            }
            None => topic_call(call.verb, parsed)?,
        };
        let result = ask(opened, method, params).await?;
        if parsed.on("json") {
            out(&result.pretty());
        } else {
            for line in topic_lines(method, &result.to_value()) {
                out(&line);
            }
        }
        Ok(0)
    })
}
