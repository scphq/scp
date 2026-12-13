//! `swarm notify-telegram`, a decision notifier the broker runs (notifiers.json): it posts the decision event on stdin to a Telegram chat
//! with the Bot API's sendMessage. The bot token is never printed, in errors neither.

use std::io::Read;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::time::Duration;

use crate::account::relay::{check_relay_url, config_file};
use crate::fleet::thrown;
use crate::{Call, Done, Fail, Run, Verb};
use scp_core::protocol::CLI_NAME;
use scp_mcp::ps::Env;
use serde_json::{Value, json};

pub const VERBS: &[Verb] = &[Verb {
    name: "notify-telegram",
    run: Run::Words(telegram),
}];

const API: &str = "https://api.telegram.org";
/// the UTF-16 units Telegram takes in one message
const TEXT_MAX: usize = 4096;
const REQUEST_S: u64 = 20;
const TRAILER: &str = "Answer it at the computer; a reply here does not reach it.";

fn telegram(call: &Call, words: &[String]) -> Done {
    if !words.is_empty() {
        return Err(thrown(format!(
            "{CLI_NAME} notify-telegram takes no arguments: it reads a decision event on stdin, as a notifier in notifiers.json"
        )));
    }
    let mut input = String::new();
    std::io::stdin()
        .read_to_string(&mut input)
        .map_err(|e| thrown(format!("could not read stdin: {e}")))?;
    let event = serde_json::from_str::<Value>(input.trim())
        .ok()
        .filter(|e| e["event"] == "decision" && e["title"].is_string())
        .ok_or_else(|| thrown("stdin is not a decision event".into()))?;
    let settings = settings(call.env)?;
    let base = check_relay_url(
        call.env
            .get("SCP_TELEGRAM_API_URL")
            .map_or(API, String::as_str),
        "SCP_TELEGRAM_API_URL",
    )?;
    let text = message(&event, settings.details);
    crate::open::block_on(send(&base, &settings.token, &settings.chat, &text))?
}

/// a bot token as BotFather gives it, `<digits>:<letters, digits, _ and ->`, so it cannot change the request's path
fn bot_token(token: &str) -> bool {
    token.split_once(':').is_some_and(|(id, secret)| {
        !id.is_empty()
            && id.bytes().all(|b| b.is_ascii_digit())
            && !secret.is_empty()
            && secret
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    })
}

/// the JSON object at `path`, None when there is no file: opened once without following a link, and read from that open file only when
/// it is a regular file of this user that no one else may read or write
fn private_json(path: &str) -> Result<Option<Value>, Fail> {
    let refused = |why: &str| {
        thrown(format!(
            "{path} {why}, so it is not read: make it a regular file of your own with chmod 600"
        ))
    };
    let mut file = match std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
    {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) if error.raw_os_error() == Some(libc::ELOOP) => {
            return Err(refused("is a symbolic link"));
        }
        Err(error) => return Err(thrown(format!("could not read {path}: {error}"))),
    };
    let meta = file
        .metadata()
        .map_err(|e| thrown(format!("could not read {path}: {e}")))?;
    if !meta.is_file() {
        return Err(refused("is not a regular file"));
    }
    // SAFETY: geteuid has no preconditions
    if meta.uid() != unsafe { libc::geteuid() } {
        return Err(refused("belongs to another user"));
    }
    if meta.mode() & 0o077 != 0 {
        return Err(thrown(format!(
            "{path} is open to group or others (mode {:o}), so it is not read: run chmod 600 {path}",
            meta.mode() & 0o777
        )));
    }
    let mut text = String::new();
    file.read_to_string(&mut text)
        .map_err(|e| thrown(format!("could not read {path}: {e}")))?;
    serde_json::from_str::<Value>(&text)
        .ok()
        .filter(Value::is_object)
        .map(Some)
        .ok_or_else(|| thrown(format!("{path} must contain a JSON object")))
}

struct Settings {
    token: String,
    chat: String,
    /// whether the message carries the decision's title and options
    details: bool,
}

/// telegram.json in the config directory, read whenever it exists: `bot_token`, `chat_id` and `details` (default true);
/// `$SCP_TELEGRAM_BOT_TOKEN` and `$SCP_TELEGRAM_CHAT_ID` take the place of the first two
fn settings(env: &Env) -> Result<Settings, Fail> {
    let path = config_file(env, "telegram.json").ok();
    let file = match &path {
        Some(path) => private_json(path)?,
        None => None,
    };
    let shown = path.as_deref().unwrap_or("telegram.json");
    let var = |key: &str| {
        env.get(key)
            .map(|v| v.trim().to_owned())
            .filter(|v| !v.is_empty())
    };
    let field = |key: &str| match file.as_ref().map(|f| &f[key]) {
        Some(Value::String(s)) => Some(s.trim().to_owned()).filter(|s| !s.is_empty()),
        Some(Value::Number(n)) => Some(n.to_string()),
        _ => None,
    };
    let token = var("SCP_TELEGRAM_BOT_TOKEN").or_else(|| field("bot_token"));
    let chat = var("SCP_TELEGRAM_CHAT_ID").or_else(|| field("chat_id"));
    if file.is_none() && (token.is_none() || chat.is_none()) {
        return Err(thrown(format!(
            "no Telegram credentials: write {shown} with bot_token and chat_id (chmod 600)"
        )));
    }
    let token = token.ok_or_else(|| thrown(format!("{shown} has no bot_token")))?;
    if !bot_token(&token) {
        return Err(thrown(
            "the Telegram bot token is malformed: it is <digits>:<secret>, as BotFather gives it"
                .into(),
        ));
    }
    let chat = chat
        .filter(|c| !c.chars().any(|c| c.is_whitespace() || c.is_control()))
        .ok_or_else(|| thrown(format!("{shown} has no chat_id")))?;
    let details = match file.as_ref().map(|f| &f["details"]) {
        None | Some(Value::Null) => true,
        Some(Value::Bool(details)) => *details,
        Some(_) => return Err(thrown(format!("details in {shown} is true or false"))),
    };
    Ok(Settings {
        token,
        chat,
        details,
    })
}

/// `seconds` as a person reads a wait
fn waited(seconds: i64) -> String {
    match seconds.max(0) {
        s if s < 60 => format!("{s} s"),
        s if s < 3600 => format!("{} min", s / 60),
        s if s % 3600 < 60 => format!("{} h", s / 3600),
        s => format!("{} h {} min", s / 3600, s % 3600 / 60),
    }
}

fn units(text: &str) -> usize {
    text.encode_utf16().count()
}

/// `text` up to `max` UTF-16 units, cut between characters
fn cut(text: &str, max: usize) -> &str {
    let mut used = 0;
    match text.char_indices().find(|(_, c)| {
        used += c.len_utf16();
        used > max
    }) {
        Some((at, _)) => &text[..at],
        None => text,
    }
}

/// the plain text sent: who asks, how long it waited and on which machine, with `details` the question and its options, and always
/// where it is answered. The decision's context is never sent; option labels are shortened to fit
fn message(event: &Value, details: bool) -> String {
    let field = |key: &str| event[key].as_str().unwrap_or("");
    let machine = match field("machine") {
        "" => String::new(),
        machine => format!(" on {machine}"),
    };
    let from = match field("from") {
        "" => "an agent",
        from => from,
    };
    let mut text = format!(
        "A decision has waited {}{machine}\nFrom: {from}",
        waited(event["age_s"].as_i64().unwrap_or(0))
    );
    if details {
        text.push_str(&format!("\n\n{}\n\nOptions:", field("title")));
        let options: Vec<(&str, &str)> = event["options"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|o| {
                (
                    o["id"].as_str().unwrap_or(""),
                    o["label"].as_str().unwrap_or(""),
                )
            })
            .collect();
        let fixed = units(&text)
            + 2
            + units(TRAILER)
            + options.iter().map(|(id, _)| units(id) + 6).sum::<usize>();
        let room = TEXT_MAX.saturating_sub(fixed);
        let share = if options.iter().map(|(_, l)| units(l)).sum::<usize>() <= room {
            usize::MAX
        } else {
            room / options.len().max(1)
        };
        for (id, label) in options {
            if units(label) <= share {
                text.push_str(&format!("\n- [{id}] {label}"));
            } else {
                text.push_str(&format!(
                    "\n- [{id}] {}...",
                    cut(label, share.saturating_sub(3))
                ));
            }
        }
    }
    let body = cut(&text, TEXT_MAX.saturating_sub(units(TRAILER) + 2));
    format!("{body}\n\n{TRAILER}")
}

/// `text` with the token, or its secret part, replaced
fn hide(text: &str, token: &str) -> String {
    let secret = token.split_once(':').map_or(token, |(_, s)| s);
    text.replace(token, "<token>").replace(secret, "<token>")
}

/// posts `text` to `chat` through `base`, without link previews. Only a 2xx answer whose JSON says `ok: true` is a success; a failure
/// names the HTTP status and Telegram's description, the token masked before anything is cut
async fn send(base: &str, token: &str, chat: &str, text: &str) -> Done {
    let http = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(REQUEST_S))
        .build()
        .map_err(|e| thrown(hide(&e.without_url().to_string(), token)))?;
    let body =
        json!({"chat_id": chat, "text": text, "link_preview_options": {"is_disabled": true}})
            .to_string();
    let response = http
        .post(format!("{base}/bot{token}/sendMessage"))
        .header("Content-Type", "application/json")
        .body(body)
        .send()
        .await
        .map_err(|e| {
            let e = e.without_url();
            let mut reason = e.to_string();
            let mut cause = std::error::Error::source(&e);
            while let Some(inner) = cause {
                reason = format!("{reason}: {inner}");
                cause = inner.source();
            }
            thrown(hide(
                &format!("could not reach Telegram at {base}: {reason}"),
                token,
            ))
        })?;
    let status = response.status();
    let reply = serde_json::from_str::<Value>(&response.text().await.unwrap_or_default()).ok();
    if status.is_success() && reply.as_ref().is_some_and(|r| r["ok"] == true) {
        return Ok(0);
    }
    let description = reply
        .as_ref()
        .and_then(|r| r["description"].as_str())
        .map(|d| {
            let line: String = hide(d, token)
                .chars()
                .filter(|c| !c.is_control())
                .take(200)
                .collect();
            format!(": {line}")
        })
        .unwrap_or_default();
    Err(thrown(hide(
        &format!(
            "Telegram refused the message (HTTP {}){description}",
            status.as_u16()
        ),
        token,
    )))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokens_are_digits_and_a_secret() {
        assert!(bot_token("123456:AA-bb_9"));
        for bad in [
            "", "123456", ":abc", "12a:abc", "123:", "123:a/b", "123:a?b", "123:a b",
        ] {
            assert!(!bot_token(bad), "{bad}");
        }
    }

    #[test]
    fn the_message_says_who_asks_what_how_long_and_where_to_answer() {
        let event = json!({"from": "local/worker", "title": "Ship it?", "body": "Ship it?\n\nthe notes are ready", "options": [{"id": "yes", "label": "Ship"}, {"id": "no", "label": "Hold"}], "age_s": 3725, "machine": "mini"});
        assert_eq!(
            message(&event, true),
            "A decision has waited 1 h 2 min on mini\nFrom: local/worker\n\nShip it?\n\nOptions:\n- [yes] Ship\n- [no] Hold\n\nAnswer it at the computer; a reply here does not reach it."
        );
        assert_eq!(
            message(&event, false),
            "A decision has waited 1 h 2 min on mini\nFrom: local/worker\n\nAnswer it at the computer; a reply here does not reach it."
        );
        assert_eq!(
            [0, 59, 60, 3599, 3600, 3659, 7260].map(waited),
            ["0 s", "59 s", "1 min", "59 min", "1 h", "1 h", "2 h 1 min"]
        );
    }

    #[test]
    fn the_largest_decision_keeps_every_option_and_the_trailer() {
        let options: Vec<Value> = (0..16)
            .map(|n| json!({"id": format!("{n:0>32}"), "label": "\u{1F600}".repeat(100)}))
            .collect();
        let event = json!({"from": format!("local/{}", "h".repeat(64)), "title": "t".repeat(200), "options": options, "age_s": 600, "machine": "m".repeat(63)});
        let text = message(&event, true);
        assert!(units(&text) <= TEXT_MAX);
        assert!(text.ends_with(&format!("\n\n{TRAILER}")));
        assert_eq!(text.matches("\n- [").count(), 16);
        assert!(text.contains(&"t".repeat(200)));
        let lines: Vec<&str> = text.lines().filter(|l| l.starts_with("- [")).collect();
        assert!(lines.iter().all(|l| l.ends_with("...")));
        let long = json!({"title": "\u{1F600}".repeat(3000), "options": []});
        let text = message(&long, true);
        assert!(units(&text) <= TEXT_MAX);
        assert!(text.ends_with(TRAILER));
    }

    #[test]
    fn hide_replaces_the_token_and_its_secret() {
        assert_eq!(hide("a 1:abc b abc", "1:abc"), "a <token> b <token>");
    }
}
