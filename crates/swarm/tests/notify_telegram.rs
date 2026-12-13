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

    /// `swarm notify-telegram` with only these variables, the event on stdin
    fn run(&self, vars: &[(&str, &str)]) -> Output {
        let event = json!({
            "scp": 1, "event": "decision", "id": "msg_1", "from": "local/worker", "title": "Ship it?", "body": "Ship it?\n\nOptions: ...",
            "options": [{"id": "yes", "label": "Ship"}, {"id": "no", "label": "Hold"}], "created_at": "2026-12-13T10:00:00.000Z",
            "age_s": 420, "machine": "mini",
        });
        let mut child = Command::new(env!("CARGO_BIN_EXE_swarm"))
            .arg("notify-telegram")
            .env_clear()
            .env("PATH", std::env::var("PATH").unwrap_or_default())
            .env("HOME", &self.0)
            .env("SCP_DIR", self.0.join("r"))
            .envs(vars.iter().copied())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        writeln!(child.stdin.take().unwrap(), "{event}").unwrap();
        child.wait_with_output().unwrap()
    }

    fn config(&self, mode: u32, value: Value) -> String {
        let dir = self.0.join(".config/scp");
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("telegram.json");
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

/// a server that answers one request with `status` and `reply`, and hands back the request line and body it got
fn fake(status: u16, reply: String) -> (String, mpsc::Receiver<(String, String)>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
    let (tx, got) = mpsc::channel();
    std::thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        let mut reader = BufReader::new(stream.try_clone().unwrap());
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        let mut length = 0;
        loop {
            let mut header = String::new();
            reader.read_line(&mut header).unwrap();
            if header == "\r\n" {
                break;
            }
            if let Some(value) = header.to_ascii_lowercase().strip_prefix("content-length:") {
                length = value.trim().parse().unwrap();
            }
        }
        let mut body = vec![0; length];
        reader.read_exact(&mut body).unwrap();
        let mut stream = stream;
        write!(stream, "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}", reply.len()).unwrap();
        tx.send((line.trim_end().to_owned(), String::from_utf8(body).unwrap()))
            .unwrap();
    });
    (url, got)
}

fn text(output: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

fn hides_the_token(output: &Output) {
    let all = text(output);
    assert!(!all.contains(SECRET), "{all}");
}

#[test]
fn posts_one_plain_message_to_send_message() {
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
    assert_eq!(body["chat_id"], "-100123");
    assert_eq!(
        body["text"],
        "A decision has waited 7 min on mini\nFrom: local/worker\n\nShip it?\n\nOptions:\n- [yes] Ship\n- [no] Hold\n\nAnswer it at the computer; a reply here does not reach it."
    );
    assert_eq!(body.as_object().unwrap().len(), 2);
}

#[test]
fn a_refusal_fails_with_the_status_and_description_and_no_token() {
    let temp = Temp::new();
    let (url, _got) = fake(
        401,
        json!({"ok": false, "error_code": 401, "description": format!("Unauthorized: {TOKEN} or {SECRET}")}).to_string(),
    );
    let output = temp.run(&[
        ("SCP_TELEGRAM_API_URL", &url),
        ("SCP_TELEGRAM_BOT_TOKEN", TOKEN),
        ("SCP_TELEGRAM_CHAT_ID", "42"),
    ]);
    assert_ne!(output.status.code(), Some(0));
    assert_eq!(
        String::from_utf8_lossy(&output.stderr),
        "swarm: Telegram refused the message (HTTP 401): Unauthorized: <token> or <token>\n"
    );
    hides_the_token(&output);
}

#[test]
fn an_unreachable_api_fails_without_the_token() {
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
        String::from_utf8_lossy(&output.stderr)
            .starts_with(&format!("swarm: could not reach Telegram at {url}: ")),
        "{}",
        text(&output)
    );
    hides_the_token(&output);
    let malformed = temp.run(&[
        ("SCP_TELEGRAM_API_URL", &url),
        ("SCP_TELEGRAM_BOT_TOKEN", "123456:SECRET/secret"),
        ("SCP_TELEGRAM_CHAT_ID", "42"),
    ]);
    assert_ne!(malformed.status.code(), Some(0));
    assert!(text(&malformed).contains("the Telegram bot token is malformed"));
    assert!(!text(&malformed).contains("SECRET"));
    let plain = temp.run(&[
        ("SCP_TELEGRAM_API_URL", "http://example.com"),
        ("SCP_TELEGRAM_BOT_TOKEN", TOKEN),
        ("SCP_TELEGRAM_CHAT_ID", "42"),
    ]);
    assert!(text(&plain).contains("SCP_TELEGRAM_API_URL must be an absolute https URL"));
}

#[test]
fn the_config_file_is_read_only_when_its_owner_alone_may() {
    let temp = Temp::new();
    let none = temp.run(&[]);
    assert_ne!(none.status.code(), Some(0));
    assert!(text(&none).contains("no Telegram credentials"));
    let path = temp.config(0o644, json!({"bot_token": TOKEN, "chat_id": -100123}));
    let open = temp.run(&[]);
    assert_ne!(open.status.code(), Some(0));
    assert_eq!(
        String::from_utf8_lossy(&open.stderr),
        format!(
            "swarm: {path} is open to group or others (mode 644), so it is not read: run chmod 600 {path}\n"
        )
    );
    hides_the_token(&open);
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    let (url, got) = fake(200, r#"{"ok":true}"#.into());
    let output = temp.run(&[("SCP_TELEGRAM_API_URL", &url)]);
    assert_eq!(output.status.code(), Some(0), "{}", text(&output));
    let (line, body) = got.recv_timeout(Duration::from_secs(5)).unwrap();
    assert_eq!(line, format!("POST /bot{TOKEN}/sendMessage HTTP/1.1"));
    assert_eq!(
        serde_json::from_str::<Value>(&body).unwrap()["chat_id"],
        "-100123"
    );
}
