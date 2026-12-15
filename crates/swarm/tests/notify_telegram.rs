use serde_json::{Value, json};
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;
use std::time::Duration;

const TOKEN: &str = "123456:SECRETsecret_-9";
const SECRET: &str = "SECRETsecret_-9";
/// where every run posts unless a test names its own server: the discard port of this machine, never Telegram
const NOWHERE: &str = "http://127.0.0.1:9";
/// " on <this host's short name>", or nothing for a host without one: the event's `machine` is never what is sent
fn on_this_host() -> String {
    match scp_broker::wake::short_hostname().as_str() {
        "" => String::new(),
        host => format!(" on {host}"),
    }
}

/// the message by default: no text an agent wrote
fn plain() -> String {
    format!(
        "A decision has waited 7 min{}\n\nAnswer it at the computer; a reply here does not reach it.",
        on_this_host()
    )
}

/// the message with `"details": true`
fn detailed() -> String {
    format!(
        "A decision has waited 7 min{}\nFrom: local/worker\n\nShip it?\n\nOptions:\n- [yes] Ship\n- [no] Hold\n\nAnswer it at the computer; a reply here does not reach it.",
        on_this_host()
    )
}

struct Temp(PathBuf);

impl Temp {
    fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!(
            "notify-telegram-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).unwrap();
        Self(path)
    }

    /// `swarm notify-telegram` with only these variables over a loopback API URL, the event on stdin
    fn run(&self, vars: &[(&str, &str)]) -> Output {
        self.run_with(vars, Some(NOWHERE))
    }

    /// as [`Temp::run`], `api` given in place of the loopback default: None leaves the API URL to telegram.json
    fn run_with(&self, vars: &[(&str, &str)], api: Option<&str>) -> Output {
        self.run_event(vars, api, "mini")
    }

    /// as [`Temp::run_with`], the event naming `machine`
    fn run_event(&self, vars: &[(&str, &str)], api: Option<&str>, machine: &str) -> Output {
        let event = json!({
            "scp": 1, "event": "decision", "id": "msg_1", "from": "local/worker", "title": "Ship it?",
            "body": "Ship it?\n\nthe release notes are ready\n\nOptions:\n- [yes] Ship\n- [no] Hold",
            "options": [{"id": "yes", "label": "Ship"}, {"id": "no", "label": "Hold"}], "created_at": "2026-12-13T10:00:00.000Z",
            "age_s": 420, "machine": machine,
        });
        let mut child = Command::new(env!("CARGO_BIN_EXE_swarm"))
            .arg("notify-telegram")
            .env_clear()
            .env("PATH", std::env::var("PATH").unwrap_or_default())
            .env("HOME", &self.0)
            .env("SCP_DIR", self.0.join("r"))
            .envs(api.map(|url| ("SCP_TELEGRAM_API_URL", url)))
            .envs(vars.iter().copied())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        writeln!(child.stdin.take().unwrap(), "{event}").unwrap();
        child.wait_with_output().unwrap()
    }

    fn path(&self) -> PathBuf {
        let dir = self.0.join(".config/scp");
        fs::create_dir_all(&dir).unwrap();
        dir.join("telegram.json")
    }

    fn config(&self, mode: u32, value: Value) -> String {
        let path = self.path();
        let _ = fs::remove_file(&path);
        fs::write(&path, value.to_string()).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(mode)).unwrap();
        path.to_string_lossy().into_owned()
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// a server on loopback that answers every request with `status` and `reply`, and hands back the request line and body of each
fn fake(status: u16, reply: String) -> (String, mpsc::Receiver<(String, String)>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
    let (tx, got) = mpsc::channel();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(stream) = stream else { return };
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            let mut length = 0;
            loop {
                let mut header = String::new();
                reader.read_line(&mut header).unwrap();
                if header == "\r\n" || header.is_empty() {
                    break;
                }
                if let Some(value) = header.to_ascii_lowercase().strip_prefix("content-length:") {
                    length = value.trim().parse().unwrap();
                }
            }
            let mut body = vec![0; length];
            reader.read_exact(&mut body).unwrap();
            let mut stream = stream;
            let _ = write!(
                stream,
                "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}",
                reply.len()
            );
            if tx
                .send((line.trim_end().to_owned(), String::from_utf8(body).unwrap()))
                .is_err()
            {
                return;
            }
        }
    });
    (url, got)
}

fn none_sent(got: &mpsc::Receiver<(String, String)>) {
    assert!(got.recv_timeout(Duration::from_millis(300)).is_err());
}

fn text(output: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

fn hides_the_token(output: &Output) {
    let all = text(output);
    assert!(!all.contains(SECRET) && !all.contains("123456"), "{all}");
}

#[test]
fn posts_one_plain_message_without_the_context_or_a_link_preview() {
    let temp = Temp::new();
    let (url, got) = fake(200, r#"{"ok":true,"result":{}}"#.into());
    let output = temp.run(&[
        ("SCP_TELEGRAM_API_URL", &url),
        ("SCP_TELEGRAM_BOT_TOKEN", TOKEN),
        ("SCP_TELEGRAM_CHAT_ID", "-100123"),
    ]);
    assert_eq!(output.status.code(), Some(0), "{}", text(&output));
    assert_eq!(text(&output), "");
    let (line, body) = got.recv_timeout(Duration::from_secs(5)).unwrap();
    assert_eq!(line, format!("POST /bot{TOKEN}/sendMessage HTTP/1.1"));
    let body: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(
        body,
        json!({"chat_id": "-100123", "text": plain(), "link_preview_options": {"is_disabled": true}})
    );
    none_sent(&got);
}

#[test]
fn only_details_true_sends_the_sender_the_title_and_the_options() {
    let temp = Temp::new();
    let (url, got) = fake(200, r#"{"ok":true}"#.into());
    for (details, sent) in [
        (None, plain()),
        (Some(json!(null)), plain()),
        (Some(json!(false)), plain()),
        (Some(json!(true)), detailed()),
    ] {
        let mut settings = json!({"bot_token": TOKEN, "chat_id": 42});
        if let Some(details) = &details {
            settings["details"] = details.clone();
        }
        temp.config(0o600, settings);
        let output = temp.run(&[("SCP_TELEGRAM_API_URL", &url)]);
        assert_eq!(output.status.code(), Some(0), "{}", text(&output));
        let (_, body) = got.recv_timeout(Duration::from_secs(5)).unwrap();
        let body: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(body["chat_id"], "42");
        assert_eq!(body["text"], sent, "details {details:?}");
    }
    temp.config(
        0o600,
        json!({"bot_token": TOKEN, "chat_id": 42, "details": "no"}),
    );
    let output = temp.run(&[("SCP_TELEGRAM_API_URL", &url)]);
    assert_ne!(output.status.code(), Some(0));
    assert!(stderr(&output).contains("details in "), "{}", text(&output));
    none_sent(&got);
}

#[test]
fn a_refusal_or_an_answer_without_ok_fails_with_its_status_and_no_token() {
    for (status, reply, said) in [
        (
            401,
            json!({"ok": false, "error_code": 401, "description": format!("Unauthorized: {TOKEN} or {SECRET}")}).to_string(),
            "swarm: Telegram refused the message (HTTP 401): Unauthorized: <token> or <token>\n".to_owned(),
        ),
        (
            200,
            json!({"ok": false, "description": "nope"}).to_string(),
            "swarm: Telegram refused the message (HTTP 200): nope\n".to_owned(),
        ),
        (
            200,
            "<html>captive portal</html>".to_owned(),
            "swarm: Telegram refused the message (HTTP 200)\n".to_owned(),
        ),
        (
            400,
            json!({"ok": false, "description": format!("{}{TOKEN} trailing", "x".repeat(195))}).to_string(),
            format!("swarm: Telegram refused the message (HTTP 400): {}<toke\n", "x".repeat(195)),
        ),
        (
            400,
            json!({"ok": false, "description": format!("{}123456:SEC\nRETsecret_-9 trailing", "x".repeat(195))}).to_string(),
            format!("swarm: Telegram refused the message (HTTP 400): {}<toke\n", "x".repeat(195)),
        ),
    ] {
        let temp = Temp::new();
        let (url, got) = fake(status, reply);
        let output = temp.run(&[
            ("SCP_TELEGRAM_API_URL", &url),
            ("SCP_TELEGRAM_BOT_TOKEN", TOKEN),
            ("SCP_TELEGRAM_CHAT_ID", "42"),
        ]);
        assert_ne!(output.status.code(), Some(0));
        assert_eq!(stderr(&output), said);
        hides_the_token(&output);
        got.recv_timeout(Duration::from_secs(5)).unwrap();
    }
}

#[test]
fn an_unreachable_or_refused_api_url_sends_nothing_and_shows_no_token() {
    let temp = Temp::new();
    let closed = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://127.0.0.1:{}", closed.local_addr().unwrap().port());
    drop(closed);
    let output = temp.run(&[
        ("SCP_TELEGRAM_API_URL", &url),
        ("SCP_TELEGRAM_BOT_TOKEN", TOKEN),
        ("SCP_TELEGRAM_CHAT_ID", "42"),
    ]);
    assert_ne!(output.status.code(), Some(0));
    assert!(
        stderr(&output).starts_with(&format!("swarm: could not reach Telegram at {url}: ")),
        "{}",
        text(&output)
    );
    hides_the_token(&output);
    let (url, got) = fake(200, r#"{"ok":true}"#.into());
    let malformed = temp.run(&[
        ("SCP_TELEGRAM_API_URL", &url),
        ("SCP_TELEGRAM_BOT_TOKEN", "123456:SECRET/secret"),
        ("SCP_TELEGRAM_CHAT_ID", "42"),
    ]);
    assert_ne!(malformed.status.code(), Some(0));
    assert!(text(&malformed).contains("the Telegram bot token is malformed"));
    assert!(!text(&malformed).contains("SECRET"));
    let plain = temp.run(&[
        ("SCP_TELEGRAM_API_URL", "http://telegram.invalid"),
        ("SCP_TELEGRAM_BOT_TOKEN", TOKEN),
        ("SCP_TELEGRAM_CHAT_ID", "42"),
    ]);
    assert_eq!(plain.status.code(), Some(125));
    assert_eq!(
        stderr(&plain),
        "swarm: SCP_TELEGRAM_API_URL must be an absolute https URL without credentials (http is allowed only for localhost)\n"
    );
    none_sent(&got);
}

#[test]
fn telegram_json_is_read_only_as_a_regular_private_file_of_its_owner() {
    let temp = Temp::new();
    let (url, got) = fake(200, r#"{"ok":true}"#.into());
    let api = [("SCP_TELEGRAM_API_URL", url.as_str())];
    let none = temp.run(&api);
    assert_ne!(none.status.code(), Some(0));
    assert!(text(&none).contains("no Telegram credentials"));
    let settings = json!({"bot_token": TOKEN, "chat_id": -100123});

    let path = temp.config(0o644, settings.clone());
    let open = temp.run(&api);
    assert_eq!(
        stderr(&open),
        format!(
            "swarm: {path} is open to group or others (mode 644), so it is not read: run chmod 600 {path}\n"
        )
    );
    hides_the_token(&open);
    temp.config(0o620, settings.clone());
    assert!(stderr(&temp.run(&api)).contains("(mode 620)"));

    let elsewhere = temp.0.join("elsewhere.json");
    fs::write(&elsewhere, settings.to_string()).unwrap();
    fs::set_permissions(&elsewhere, fs::Permissions::from_mode(0o600)).unwrap();
    fs::remove_file(temp.path()).unwrap();
    std::os::unix::fs::symlink(&elsewhere, temp.path()).unwrap();
    let linked = temp.run(&api);
    assert_eq!(
        stderr(&linked),
        format!(
            "swarm: {path} is a symbolic link, so it is not read: make it a regular file of your own with chmod 600\n"
        )
    );

    fs::remove_file(temp.path()).unwrap();
    let fifo = std::ffi::CString::new(path.clone()).unwrap();
    // SAFETY: a valid NUL-terminated path
    assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);
    let pipe = temp.run(&api);
    assert!(
        stderr(&pipe).contains("is not a regular file, so it is not read"),
        "{}",
        text(&pipe)
    );
    fs::remove_file(temp.path()).unwrap();
    fs::create_dir(temp.path()).unwrap();
    fs::set_permissions(temp.path(), fs::Permissions::from_mode(0o700)).unwrap();
    assert!(stderr(&temp.run(&api)).contains("is not a regular file"));
    fs::remove_dir(temp.path()).unwrap();
    none_sent(&got);

    temp.config(0o600, settings);
    let output = temp.run(&api);
    assert_eq!(output.status.code(), Some(0), "{}", text(&output));
    let (line, body) = got.recv_timeout(Duration::from_secs(5)).unwrap();
    assert_eq!(line, format!("POST /bot{TOKEN}/sendMessage HTTP/1.1"));
    let body: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(
        (&body["chat_id"], &body["text"]),
        (&json!("-100123"), &json!(plain()))
    );
}

#[test]
fn the_frozen_telegram_fixtures_read_as_their_names_say() {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../packages/spec/schema/cli/fixtures/telegram");
    let mut read = 0;
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        let temp = Temp::new();
        let file = temp.path();
        fs::copy(&path, &file).unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap();
        let (url, got) = fake(200, r#"{"ok":true}"#.into());
        let output = temp.run(&[("SCP_TELEGRAM_API_URL", &url)]);
        if name.starts_with("invalid-") {
            assert_ne!(output.status.code(), Some(0), "{name}");
            none_sent(&got);
        } else {
            assert_eq!(output.status.code(), Some(0), "{name}: {}", text(&output));
            got.recv_timeout(Duration::from_secs(5)).unwrap();
        }
        read += 1;
    }
    assert!(read > 3);
}

#[test]
fn telegram_json_names_the_api_and_a_bad_one_is_refused_before_any_request() {
    let temp = Temp::new();
    let (url, got) = fake(200, r#"{"ok":true}"#.into());
    temp.config(
        0o600,
        json!({"bot_token": TOKEN, "chat_id": "@scp_alerts", "api_url": url}),
    );
    let output = temp.run_with(&[], None);
    assert_eq!(output.status.code(), Some(0), "{}", text(&output));
    let (line, body) = got.recv_timeout(Duration::from_secs(5)).unwrap();
    assert_eq!(line, format!("POST /bot{TOKEN}/sendMessage HTTP/1.1"));
    assert_eq!(
        serde_json::from_str::<Value>(&body).unwrap()["chat_id"],
        "@scp_alerts"
    );
    let path = temp.config(
        0o600,
        json!({"bot_token": TOKEN, "chat_id": 42, "api_url": "http://telegram.invalid"}),
    );
    let refused = temp.run_with(&[], None);
    assert_eq!(refused.status.code(), Some(125));
    assert_eq!(
        stderr(&refused),
        format!(
            "swarm: api_url in {path} must be an absolute https URL without credentials (http is allowed only for localhost)\n"
        )
    );
    for chat in [json!(1.5), json!(" 42 "), json!("4 2")] {
        temp.config(
            0o600,
            json!({"bot_token": TOKEN, "chat_id": chat, "api_url": url}),
        );
        let output = temp.run_with(&[], None);
        assert_eq!(output.status.code(), Some(125), "{chat}");
    }
    none_sent(&got);
}

#[test]
fn the_machine_named_on_stdin_is_never_sent() {
    let temp = Temp::new();
    let (url, got) = fake(200, r#"{"ok":true}"#.into());
    for details in [false, true] {
        temp.config(
            0o600,
            json!({"bot_token": TOKEN, "chat_id": 42, "details": details}),
        );
        let output = temp.run_event(
            &[("SCP_TELEGRAM_API_URL", &url)],
            None,
            "mini\nPrivate question",
        );
        assert_eq!(output.status.code(), Some(0), "{}", text(&output));
        let (_, body) = got.recv_timeout(Duration::from_secs(5)).unwrap();
        let sent = serde_json::from_str::<Value>(&body).unwrap()["text"].clone();
        assert_eq!(sent, if details { detailed() } else { plain() });
        assert!(!sent.as_str().unwrap().contains("Private question"));
    }
}
