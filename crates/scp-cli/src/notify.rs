//! `swarm notify-telegram`, a decision notifier the broker runs (notifiers.json): it posts the decision event on stdin to a Telegram chat
//! with the Bot API's sendMessage. The bot token is never printed, in errors neither.

use std::io::Read;
use std::os::unix::fs::PermissionsExt;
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
    let (token, chat) = credentials(call.env)?;
    let base = check_relay_url(
        call.env
            .get("SCP_TELEGRAM_API_URL")
            .map_or(API, String::as_str),
        "SCP_TELEGRAM_API_URL",
    )?;
    crate::open::block_on(send(&base, &token, &chat, &message(&event)))?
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

/// the bot token and chat id: `$SCP_TELEGRAM_BOT_TOKEN` and `$SCP_TELEGRAM_CHAT_ID`, else `bot_token` and `chat_id` of telegram.json
/// in the config directory, which no one but its owner may read or write
pub fn credentials(env: &Env) -> Result<(String, String), Fail> {
    let var = |key: &str| {
        env.get(key)
            .map(|v| v.trim().to_owned())
            .filter(|v| !v.is_empty())
    };
    let (mut token, mut chat) = (var("SCP_TELEGRAM_BOT_TOKEN"), var("SCP_TELEGRAM_CHAT_ID"));
    if token.is_none() || chat.is_none() {
        let path = config_file(env, "telegram.json")?;
        let mode = match std::fs::metadata(&path) {
            Ok(meta) => meta.permissions().mode(),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Err(thrown(format!(
                    "no Telegram credentials: set SCP_TELEGRAM_BOT_TOKEN and SCP_TELEGRAM_CHAT_ID, or write {path} with bot_token and chat_id (chmod 600)"
                )));
            }
            Err(error) => return Err(thrown(format!("could not read {path}: {error}"))),
        };
        if mode & 0o077 != 0 {
            return Err(thrown(format!(
                "{path} is open to group or others (mode {:o}), so it is not read: run chmod 600 {path}",
                mode & 0o777
            )));
        }
        let file = std::fs::read_to_string(&path)
            .ok()
            .and_then(|text| serde_json::from_str::<Value>(&text).ok())
            .filter(Value::is_object)
            .ok_or_else(|| thrown(format!("{path} must contain a JSON object")))?;
        let field = |key: &str| match &file[key] {
            Value::String(s) => Some(s.trim().to_owned()).filter(|s| !s.is_empty()),
            Value::Number(n) => Some(n.to_string()),
            _ => None,
        };
        token = token.or_else(|| field("bot_token"));
        chat = chat.or_else(|| field("chat_id"));
    }
    let token = token.ok_or_else(|| {
        thrown(
            "no Telegram bot token: set SCP_TELEGRAM_BOT_TOKEN or bot_token in telegram.json"
                .into(),
        )
    })?;
    if !bot_token(&token) {
        return Err(thrown(
            "the Telegram bot token is malformed: it is <digits>:<secret>, as BotFather gives it"
                .into(),
        ));
    }
    let chat = chat
        .filter(|c| !c.chars().any(|c| c.is_whitespace() || c.is_control()))
        .ok_or_else(|| {
            thrown(
                "no Telegram chat id: set SCP_TELEGRAM_CHAT_ID or chat_id in telegram.json".into(),
            )
        })?;
    Ok((token, chat))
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

/// the plain text sent: who asks, how long it waited, the question and its options, and where it is answered
pub fn message(event: &Value) -> String {
    let field = |key: &str| event[key].as_str().unwrap_or("");
    let machine = match field("machine") {
        "" => String::new(),
        machine => format!(" on {machine}"),
    };
    let mut lines = vec![
        format!(
            "A decision has waited {}{machine}",
            waited(event["age_s"].as_i64().unwrap_or(0))
        ),
        format!("From: {}", field("from")),
        String::new(),
        field("title").to_owned(),
        String::new(),
        "Options:".to_owned(),
    ];
    for option in event["options"].as_array().into_iter().flatten() {
        lines.push(format!(
            "- [{}] {}",
            option["id"].as_str().unwrap_or(""),
            option["label"].as_str().unwrap_or("")
        ));
    }
    lines.extend([
        String::new(),
        "Answer it at the computer; a reply here does not reach it.".to_owned(),
    ]);
    let text = lines.join("\n");
    let mut units = 0;
    match text.char_indices().find(|(_, c)| {
        units += c.len_utf16();
        units > TEXT_MAX
    }) {
        Some((at, _)) => text[..at].to_owned(),
        None => text,
    }
}

/// `text` with the token, or its secret part, replaced
fn hide(text: &str, token: &str) -> String {
    let secret = token.split_once(':').map_or(token, |(_, s)| s);
    text.replace(token, "<token>").replace(secret, "<token>")
}

/// posts `text` to `chat` through `base`; a failure names the HTTP status and Telegram's description, never the token
pub async fn send(base: &str, token: &str, chat: &str, text: &str) -> Done {
    let http = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(REQUEST_S))
        .build()
        .map_err(|e| thrown(hide(&e.without_url().to_string(), token)))?;
    let body = json!({"chat_id": chat, "text": text}).to_string();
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
    if status.is_success() {
        return Ok(0);
    }
    let reply = response.text().await.unwrap_or_default();
    let description = serde_json::from_str::<Value>(&reply)
        .ok()
        .and_then(|v| v["description"].as_str().map(str::to_owned))
        .map(|d| {
            let line: String = d.chars().filter(|c| !c.is_control()).take(200).collect();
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
        let event = json!({"from": "local/worker", "title": "Ship it?", "options": [{"id": "yes", "label": "Ship"}, {"id": "no", "label": "Hold"}], "age_s": 3725, "machine": "mini"});
        assert_eq!(
            message(&event),
            "A decision has waited 1 h 2 min on mini\nFrom: local/worker\n\nShip it?\n\nOptions:\n- [yes] Ship\n- [no] Hold\n\nAnswer it at the computer; a reply here does not reach it."
        );
        assert_eq!(
            [0, 59, 60, 3599, 3600, 3659, 7260].map(waited),
            ["0 s", "59 s", "1 min", "59 min", "1 h", "1 h", "2 h 1 min"]
        );
        let long = json!({"title": "\u{1F600}".repeat(3000), "options": []});
        let text = message(&long);
        assert!(text.encode_utf16().count() <= TEXT_MAX);
        assert!(text.ends_with('\u{1F600}'));
    }

    #[test]
    fn hide_replaces_the_token_and_its_secret() {
        assert_eq!(hide("a 1:abc b abc", "1:abc"), "a <token> b <token>");
    }
}
