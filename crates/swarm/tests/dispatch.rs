use serde_json::{Value, json};
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

struct Temp(std::path::PathBuf);
impl Temp {
    fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let path = std::path::PathBuf::from(format!(
            "/tmp/swarm-test-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
        Self(path)
    }
    fn swarm(&self, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_swarm"));
        command
            .args(args)
            .env_clear()
            .env("PATH", std::env::var("PATH").unwrap_or_default())
            .env("HOME", &self.0)
            .env("SCP_DIR", self.0.join("r"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        command
    }
}
impl Drop for Temp {
    fn drop(&mut self) {
        if let Ok(text) = fs::read_to_string(self.0.join("r/broker.lock"))
            && let Ok(pid) = text.split(':').next().unwrap_or("").parse::<i32>()
            && scp_broker::daemon::broker_pid(&self.0.join("r")) == Some(pid)
        {
            // SAFETY: the pid of the broker this test started, checked with ps
            unsafe { libc::kill(pid, libc::SIGTERM) };
        }
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn output(mut command: Command) -> Output {
    command.stdin(Stdio::null());
    command.output().unwrap()
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

#[test]
fn version_usage_and_errors() {
    let temp = Temp::new();
    let version = output(temp.swarm(&["--version"]));
    assert!(version.status.success());
    let cli: Value =
        serde_json::from_str(&fs::read_to_string("../../packages/cli/package.json").unwrap())
            .unwrap();
    assert_eq!(
        text(&version.stdout),
        format!("swarm {}\n", cli["version"].as_str().unwrap())
    );
    let mcp = output(temp.swarm(&["mcp", "extra"]));
    assert_eq!(mcp.status.code(), Some(125));
    assert!(text(&mcp.stderr).contains("mcp takes no arguments"));
    let unknown = output(temp.swarm(&["frobnicate"]));
    assert_eq!(unknown.status.code(), Some(125));
    assert_eq!(
        text(&unknown.stderr),
        "swarm: unknown command \"frobnicate\"\nswarm: run `swarm --help` for usage\n"
    );
    let mesh = output(temp.swarm(&["mesh"]));
    assert_eq!(mesh.status.code(), Some(125));
    assert!(text(&mesh.stderr).contains("mesh is not native in this swarm"));
    let mut handed = temp.swarm(&["--as", "x", "mesh", "a"]);
    handed.env(
        "SCP_CLI_ARGV",
        r#"["/bin/sh","-c","echo \"$SCP_ROUTED $*\"","sh"]"#,
    );
    let handed = output(handed);
    assert_eq!(text(&handed.stdout), "ts --as x mesh a\n");
    let brief = output(temp.swarm(&[]));
    assert_eq!(brief.status.code(), Some(0));
    assert_eq!(brief.stdout, output(temp.swarm(&["--help"])).stdout);
    assert_eq!(brief.stdout, output(temp.swarm(&["-h"])).stdout);
    assert_eq!(brief.stdout, output(temp.swarm(&["help"])).stdout);
    assert!(text(&brief.stdout).contains("swarm help --all"));
    let send = output(temp.swarm(&["help", "send"]));
    assert_eq!(send.stdout, output(temp.swarm(&["send", "--help"])).stdout);
    assert!(text(&send.stdout).starts_with("  swarm send "));
    assert_eq!(
        text(&output(temp.swarm(&["version"])).stdout),
        format!("{}\n", cli["version"].as_str().unwrap())
    );
    let bad = output(temp.swarm(&["daemon", "start"]));
    assert_eq!(bad.status.code(), Some(2));
    let idle = output(temp.swarm(&["daemon", "--idle", "soon"]));
    assert_eq!(idle.status.code(), Some(2));
}

#[test]
fn hook_as_a_later_word_runs_the_cli_not_the_hook() {
    let temp = Temp::new();
    for args in [&["mesh", "x", "hook"][..], &["mesh", "hook", "--help"]] {
        let mut command = temp.swarm(args);
        command.env(
            "SCP_CLI_ARGV",
            r#"["/bin/sh","-c","echo \"$SCP_ROUTED $*\"","sh"]"#,
        );
        let handed = output(command);
        assert_eq!(text(&handed.stdout), format!("ts {}\n", args.join(" ")));
    }
    for args in [
        &["swarm", "hook", "claude"][..],
        &["/usr/bin/node", "/x/cli.js", "hook", "claude"],
    ] {
        let hook = output(temp.swarm(args));
        assert_eq!(hook.status.code(), Some(0), "{args:?}");
        assert_eq!(text(&hook.stdout), "", "{args:?}");
    }
}

#[test]
fn mcp_serves_stdio_in_process() {
    let temp = Temp::new();
    let mut command = temp.swarm(&["mcp", "--harness", "claude"]);
    command
        .env("SCP_CLI_ARGV", r#"["/usr/bin/false"]"#)
        .env("SCP_NATIVE", "0")
        .env("SCP_HARNESS_DETECT", "0");
    let mut child = command.spawn().unwrap();
    let mut stdin = child.stdin.take().unwrap();
    for request in [
        json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"t","version":"0"}}}),
        json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
        json!({"jsonrpc":"2.0","id":2,"method":"tools/list"}),
    ] {
        writeln!(stdin, "{request}").unwrap();
    }
    drop(stdin);
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success(), "{}", text(&out.stderr));
    let replies: Vec<Value> = text(&out.stdout)
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(replies.len(), 2);
    assert_eq!(replies[0]["result"]["serverInfo"]["name"], "scp");
    let tools = replies[1]["result"]["tools"].as_array().unwrap();
    assert!(tools.iter().any(|tool| tool["name"] == "relay_whoami"));
}

#[test]
fn mcp_help_and_install_run_here_never_in_the_shim() {
    let temp = Temp::new();
    let out = output(temp.swarm(&["mcp", "--help"]));
    assert!(out.status.success(), "{}", text(&out.stderr));
    assert!(text(&out.stdout).contains("\n  swarm mcp "));
    let install = output(temp.swarm(&["mcp", "install", "--harness", "claude"]));
    assert!(install.status.success(), "{}", text(&install.stderr));
    assert!(text(&install.stdout).contains("claude mcp add"));
    let bad = output(temp.swarm(&["mcp", "--nope"]));
    assert_eq!(bad.status.code(), Some(125));
    assert!(text(&bad.stderr).contains("Unknown option '--nope'"));
}

#[test]
fn idle_takes_seconds_and_durations() {
    use scp_broker::daemon::idle_seconds;
    assert_eq!(idle_seconds("90"), Ok(90.0));
    assert_eq!(idle_seconds("1h30m"), Ok(5400.0));
    assert_eq!(idle_seconds("1.5s"), Ok(1.5));
    assert_eq!(idle_seconds("250ms"), Ok(0.25));
    for bad in ["", "m", "1x", "-3", "30 m", "inf"] {
        assert!(idle_seconds(bad).is_err(), "{bad}");
    }
}

fn line(reader: &mut BufReader<UnixStream>) -> Value {
    let mut text = String::new();
    assert_ne!(reader.read_line(&mut text).unwrap(), 0);
    serde_json::from_str(&text).unwrap()
}

fn send(reader: &mut BufReader<UnixStream>, value: Value) {
    writeln!(reader.get_mut(), "{value}").unwrap();
}

#[test]
fn codex_trust_is_on_user_install_stdout_and_status_stderr() {
    let temp = Temp::new();
    let root = temp.0.canonicalize().unwrap();
    let bin = root.join("codex");
    fs::write(
        &bin,
        include_str!("../../scp-cli/tests/fixtures/codex-trust.sh"),
    )
    .unwrap();
    fs::set_permissions(&bin, fs::Permissions::from_mode(0o700)).unwrap();
    fs::write(root.join("mode"), "install\n").unwrap();
    let run = |args: &[&str]| {
        let mut command = temp.swarm(args);
        command
            .current_dir(&root)
            .env("HOME", &root)
            .env("PATH", &root);
        let result = output(command);
        assert!(result.status.success(), "{}", text(&result.stderr));
        result
    };
    let user = ["hooks", "install", "--harness", "codex", "--scope", "user"];
    let absent = run(&user);
    assert!(!text(&absent.stdout).contains("# SCP's Codex hooks are not installed."));
    assert!(text(&absent.stdout).contains("# --write: Codex will skip"));
    assert!(!root.join("calls").exists());
    let install = run(&[&user[..], &["--write"]].concat());
    assert!(install.stderr.is_empty());
    let stdout = text(&install.stdout);
    assert_eq!(stdout.matches("Run `codex` interactively").count(), 1);
    let warning = format!(
        "! Codex is skipping the swarm hooks for SessionStart, UserPromptSubmit in {}/.codex/hooks.json: they are not trusted.",
        root.display()
    );
    assert!(stdout.contains(&warning));
    assert!(stdout.contains("! Codex has disabled"));
    let printed = run(&[&user[..], &["--print"]].concat());
    assert!(!text(&printed.stdout).contains("Run `codex` interactively"));
    let change = run(&[&user[..], &["--push-wait", "0"]].concat());
    let notes = text(&change.stdout);
    assert!(notes.contains("# --write: Codex will skip"));
    assert_eq!(notes.matches("Run `codex` interactively").count(), 1);
    for notes in [text(&printed.stdout), notes] {
        assert!(notes.ends_with(&format!("# {warning}\n")));
        assert_eq!(notes.matches("Codex is skipping").count(), 1);
        assert!(!notes.contains("Codex hook trust"));
        assert!(!notes.contains("! Codex has disabled"));
    }
    let project = run(&["hooks", "install", "--harness", "codex", "--print"]);
    assert!(!text(&project.stdout).contains("! Codex"));
    let cache = root.join("r/codex-trust.json");
    let saved = fs::read(&cache).unwrap();

    fs::create_dir_all(root.join("r")).unwrap();
    fs::set_permissions(root.join("r"), fs::Permissions::from_mode(0o700)).unwrap();
    let listener = UnixListener::bind(root.join("r/relay.sock")).unwrap();
    let server = std::thread::spawn(move || {
        for method in ["receipts", "snapshot", "snapshot"] {
            let (stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(6)))
                .unwrap();
            let mut reader = BufReader::new(stream);
            assert_eq!(line(&mut reader)["method"], "hello");
            send(
                &mut reader,
                json!({"id":1,"result":{"broker":{},"endpoint":{"kind":"human"}}}),
            );
            assert_eq!(line(&mut reader)["method"], method);
            let result = if method == "receipts" {
                json!({"id":"msg_1","recipients":[]})
            } else {
                json!({"endpoints":[]})
            };
            send(&mut reader, json!({"id":2,"result":result}));
        }
    });
    let receipt = run(&["status", "msg_1", "--json"]);
    assert!(receipt.stderr.is_empty());
    assert_eq!(fs::read(&cache).unwrap(), saved);
    for corrupt in [false, true] {
        if corrupt {
            fs::write(&cache, "{").unwrap();
        }
        let status = run(&["status", "--all", "--json"]);
        let snapshot: Value = serde_json::from_slice(&status.stdout).unwrap();
        assert_eq!(
            snapshot,
            json!({"endpoints":[],"mcp":{"mode":"all","mounts":[]}})
        );
        if corrupt {
            assert!(status.stderr.is_empty());
            assert_eq!(fs::read_to_string(&cache).unwrap(), "{");
        } else {
            assert_eq!(text(&status.stderr), format!("{warning}\n"));
        }
    }
    server.join().unwrap();
    assert_eq!(
        fs::read_to_string(root.join("calls")).unwrap(),
        "app-server\n"
    );
    let again = run(&[&user[..], &["--write"]].concat());
    assert!(text(&again.stdout).contains("already has the swarm hooks"));
    assert_eq!(
        fs::read_to_string(root.join("calls")).unwrap(),
        "app-server\napp-server\n"
    );
}

#[test]
fn a_routed_hook_serves_the_routers_parent() {
    let temp = Temp::new();
    fs::create_dir(temp.0.join("r")).unwrap();
    let listener = UnixListener::bind(temp.0.join("r/relay.sock")).unwrap();
    let server = std::thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(6)))
            .unwrap();
        let mut reader = BufReader::new(stream);
        line(&mut reader);
        send(
            &mut reader,
            json!({"jsonrpc":"2.0","id":1,"result":{"capabilities":["hook"]}}),
        );
        let request = line(&mut reader);
        send(&mut reader, json!({"id":2,"result":{"exit":0}}));
        request["params"].clone()
    });
    let mut command = temp.swarm(&["--as", "x", "hook", "claude"]);
    command
        .env("SCP_ROUTED", "native")
        .env("SCP_CLI_PARENT", format!("{}:4242", std::process::id()));
    let mut child = command.spawn().unwrap();
    drop(child.stdin.take());
    let out = child.wait_with_output().unwrap();
    let params = server.join().unwrap();
    assert!(out.status.success());
    assert_eq!(params["ppid"], 4242);
    assert_eq!(params["args"], json!(["--as", "x", "claude"]));
}

#[test]
fn a_routed_hook_gives_way_to_the_cli_in_place_when_the_broker_runs_no_hooks() {
    let temp = Temp::new();
    fs::create_dir(temp.0.join("r")).unwrap();
    let listener = UnixListener::bind(temp.0.join("r/relay.sock")).unwrap();
    let server = std::thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        let mut reader = BufReader::new(stream);
        line(&mut reader);
        send(
            &mut reader,
            json!({"jsonrpc":"2.0","id":1,"result":{"capabilities":[]}}),
        );
    });
    let origin = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis()
        .to_string();
    let script = temp.0.join("cli.sh");
    fs::write(
        &script,
        format!(
            "test \"$SCP_HOOK_ORIGIN\" = {origin} || exit 9\ntest \"$SCP_HOOK_DEADLINE_MS\" = 3500 || exit 9\necho \"$SCP_ROUTED $PPID $*\"\ncat\n"
        ),
    )
    .unwrap();
    let mut command = temp.swarm(&["hook", "claude"]);
    command
        .env("SCP_ROUTED", "native")
        .env("SCP_HOOK_ORIGIN", &origin)
        .env(
            "SCP_CLI_ARGV",
            json!(["/bin/sh", script.to_str().unwrap()]).to_string(),
        );
    let mut child = command.spawn().unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(br#"{"hello":true}"#)
        .unwrap();
    let out = child.wait_with_output().unwrap();
    server.join().unwrap();
    assert!(out.status.success(), "{}", text(&out.stderr));
    assert_eq!(
        text(&out.stdout),
        format!("ts {} hook claude\n{{\"hello\":true}}", std::process::id())
    );
}

#[test]
fn hook_runs_in_process() {
    let temp = Temp::new();
    fs::create_dir(temp.0.join("r")).unwrap();
    let listener = UnixListener::bind(temp.0.join("r/relay.sock")).unwrap();
    let server = std::thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(6)))
            .unwrap();
        let mut reader = BufReader::new(stream);
        assert_eq!(
            line(&mut reader)["params"],
            json!({"protocol":"scp/1","capabilities":["local_addresses"],"observe":true})
        );
        send(
            &mut reader,
            json!({"jsonrpc":"2.0","id":1,"result":{"capabilities":["hook"]}}),
        );
        let request = line(&mut reader);
        assert_eq!(request["method"], "hook");
        assert_eq!(request["params"]["args"], json!(["claude"]));
        assert_eq!(request["params"]["payload"], json!({"hello":true}));
        send(
            &mut reader,
            json!({"id":2,"result":{"stdout":"reply","exit":0,"commit":"token"}}),
        );
        assert_eq!(line(&mut reader)["method"], "hook_commit");
        send(&mut reader, json!({"id":3,"result":{}}));
    });
    let mut child = temp.swarm(&["hook", "claude"]).spawn().unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(br#"{"hello":true}"#)
        .unwrap();
    let out = child.wait_with_output().unwrap();
    server.join().unwrap();
    assert!(out.status.success());
    assert_eq!(text(&out.stdout), "reply\n");
}

#[test]
fn hook_without_broker_is_silent() {
    let temp = Temp::new();
    let mut child = temp.swarm(&["hook", "claude"]).spawn().unwrap();
    child.stdin.take().unwrap().write_all(b"{}").unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success());
    assert!(out.stdout.is_empty() && out.stderr.is_empty());
}

#[test]
fn hook_renders_against_the_native_broker() {
    let temp = Temp::new();
    let start = output(temp.swarm(&["daemon", "restart"]));
    assert!(start.status.success(), "{}", text(&start.stderr));
    let mut command = temp.swarm(&["hook", "claude"]);
    command
        .env("CLAUDECODE", "1")
        .env("CLAUDE_PID", std::process::id().to_string())
        .env("SCP_SESSION", "native-hook")
        .env("SCP_NAME", "subject")
        .env("SCP_TLDR_EVERY", "0");
    let mut child = command.spawn().unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(br#"{"hook_event_name":"SessionStart","source":"startup"}"#)
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success());
    let reply: Value = serde_json::from_str(&text(&out.stdout)).unwrap();
    assert_eq!(reply["hookSpecificOutput"]["hookEventName"], "SessionStart");
    assert!(
        reply["hookSpecificOutput"]["additionalContext"]
            .as_str()
            .unwrap()
            .contains("relay_set_title")
    );
}

#[test]
fn daemon_stop_and_restart() {
    let temp = Temp::new();
    let stop = output(temp.swarm(&["daemon", "stop"]));
    assert!(stop.status.success());
    assert_eq!(text(&stop.stdout), "no relay broker runs\n");
    let start = output(temp.swarm(&["daemon", "restart"]));
    assert!(start.status.success(), "{}", text(&start.stderr));
    assert!(text(&start.stdout).starts_with("started a fresh one (pid "));
    let first = scp_broker::daemon::broker_pid(&temp.0.join("r")).unwrap();
    let again = output(temp.swarm(&["daemon", "restart"]));
    assert!(again.status.success(), "{}", text(&again.stderr));
    assert!(
        text(&again.stdout).starts_with(&format!("replaced the relay broker (pid {first}) with"))
    );
    let second = scp_broker::daemon::broker_pid(&temp.0.join("r")).unwrap();
    assert_ne!(first, second);
    let twice = output(temp.swarm(&["daemon"]));
    assert!(twice.status.success());
    assert!(text(&twice.stderr).contains("a relay broker already runs"));
    let stopped = output(temp.swarm(&["daemon", "stop"]));
    assert_eq!(
        text(&stopped.stdout),
        format!("stopped the relay broker (pid {second}); the next command starts a fresh one\n")
    );
    assert!(scp_broker::daemon::broker_pid(&temp.0.join("r")).is_none());
}

#[test]
fn daemon_stop_knows_a_broker_the_cli_script_runs() {
    let temp = Temp::new();
    let tool = std::path::PathBuf::from(format!("/tmp/cli-direct-{}", std::process::id()));
    let dir = tool.join("r");
    fs::create_dir_all(&dir).unwrap();
    let script = tool.join("cli.js").display().to_string();
    fs::write(&script, "").unwrap();
    let broker = || {
        let mut child = Command::new("/bin/sh")
            .args(["-c", "sleep 30; :", &script, "daemon"])
            .spawn()
            .unwrap();
        let pid = child.id();
        fs::write(dir.join("broker.lock"), format!("{pid}:0")).unwrap();
        std::thread::sleep(Duration::from_millis(200));
        (pid, std::thread::spawn(move || child.wait()))
    };
    let stop = |argv: Option<String>| {
        let mut command = temp.swarm(&["daemon", "stop"]);
        command.env("SCP_DIR", &dir);
        if let Some(argv) = argv {
            command.env("SCP_CLI_ARGV", argv);
        }
        let done = output(command);
        format!("{}{}", text(&done.stdout), text(&done.stderr))
    };
    let stopped = |pid: u32| {
        format!("stopped the relay broker (pid {pid}); the next command starts a fresh one\n")
    };
    let (first, reaped) = broker();
    assert_eq!(stop(None), "no relay broker runs\n");
    assert_eq!(
        stop(Some(format!(r#"["node",{script:?}]"#))),
        stopped(first)
    );
    let _ = reaped.join();
    let (second, reaped) = broker();
    fs::write(
        dir.join("cli-argv.json"),
        format!(r#"["/bin/sh",{script:?}]"#),
    )
    .unwrap();
    assert_eq!(stop(None), stopped(second));
    let _ = reaped.join();
    let _ = fs::remove_dir_all(&tool);
}

#[test]
fn builtin_wakers_run_the_named_cli() {
    use scp_broker::wake::{Wakers, cli_argv};
    let env = |value: &str| [("SCP_CLI_ARGV".to_owned(), value.to_owned())].into();
    let cli = cli_argv(&env(r#"["node","/opt/cli.js"]"#)).unwrap();
    assert_eq!(cli, ["node", "/opt/cli.js"]);
    for bad in ["[]", r#"[""]"#, "node", r#"{"a":1}"#] {
        assert!(cli_argv(&env(bad)).is_none(), "{bad}");
    }
    assert!(cli_argv(&Default::default()).is_none());
    let wakers = Wakers::builtin_for(&cli);
    assert_eq!(
        wakers["claude-bg"].command,
        ["node", "/opt/cli.js", "claude-wake"]
    );
    assert_eq!(
        Wakers::builtin()["codex-queue"].command,
        ["swarm", "codex-wake"]
    );
}

#[test]
fn a_broker_with_no_cli_runs_the_claude_bg_task_itself() {
    let temp = Temp::new();
    let bin = temp.0.join("bin");
    let log = temp.0.join("claude.log");
    fs::create_dir(&bin).unwrap();
    fs::write(
        bin.join("claude"),
        format!("#!/bin/sh\necho \"$*\" >> '{}'\necho '[]'\n", log.display()),
    )
    .unwrap();
    fs::set_permissions(bin.join("claude"), fs::Permissions::from_mode(0o755)).unwrap();
    let records = temp.0.join("r/claude-bg");
    fs::create_dir_all(&records).unwrap();
    fs::write(records.join("1a2b3c4d.json"), "{}").unwrap();
    let mut daemon = temp.swarm(&["daemon"]);
    daemon
        .env("PATH", format!("{}:/usr/bin:/bin", bin.display()))
        .env("SCP_CLAUDE_BG_EVERY_S", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let mut child = daemon.spawn().unwrap();
    let mut listed = false;
    for _ in 0..200 {
        listed = fs::read_to_string(&log).is_ok_and(|text| text.contains("agents --json --all"));
        if listed {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    child.kill().unwrap();
    child.wait().unwrap();
    assert!(listed, "no claude-bg task ran");
}

fn cold_start(temp: &Temp, mode: Option<&str>) -> Option<String> {
    let script = temp.0.join("cli.sh");
    let started = temp.0.join("started");
    fs::write(
        &script,
        format!(
            "#!/bin/sh\necho \"$*\" > '{}.tmp' && mv '{}.tmp' '{}'\n",
            started.display(),
            started.display(),
            started.display()
        ),
    )
    .unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
    let mut command = temp.swarm(&["mcp", "--harness", "claude"]);
    if let Some(mode) = mode {
        command.env("SCP_NATIVE", mode);
    }
    command
        .env(
            "SCP_CLI_ARGV",
            serde_json::to_string(&[script.to_str().unwrap()]).unwrap(),
        )
        .env("SCP_HARNESS_DETECT", "0")
        .env("SCP_NAME", "cold")
        .stderr(Stdio::null());
    let mut child = command.spawn().unwrap();
    let mut stdin = child.stdin.take().unwrap();
    for request in [
        json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"t","version":"0"}}}),
        json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
        json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"relay_whoami","arguments":{}}}),
    ] {
        writeln!(stdin, "{request}").unwrap();
    }
    let lock = temp.0.join("r/broker.lock");
    let deadline = std::time::Instant::now() + Duration::from_secs(15);
    let mut seen = None;
    while std::time::Instant::now() < deadline {
        if let Ok(text) = fs::read_to_string(&started) {
            seen = Some(text.trim().to_owned());
            break;
        }
        if lock.exists() {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let _ = child.kill();
    let _ = child.wait();
    seen
}

#[test]
fn scp_native_mcp_cold_starts_the_cli_broker_and_never_a_native_one() {
    let temp = Temp::new();
    assert_eq!(cold_start(&temp, Some("mcp")).as_deref(), Some("daemon"));
    assert!(!temp.0.join("r/broker.lock").exists());
    for args in [
        &["daemon"][..],
        &["daemon", "restart"],
        &["daemon", "--idle", "5"],
    ] {
        let mut command = temp.swarm(args);
        command.env("SCP_NATIVE", "mcp");
        let out = output(command);
        assert_eq!(out.status.code(), Some(2), "{args:?}");
        assert!(text(&out.stderr).contains("SCP_NATIVE=mcp keeps the TypeScript broker"));
    }
    assert!(!temp.0.join("r/broker.lock").exists());
}

#[test]
fn scp_native_1_cold_starts_the_native_broker() {
    let temp = Temp::new();
    assert_eq!(cold_start(&temp, Some("1")), None);
    assert!(temp.0.join("r/broker.lock").exists());
}

#[test]
fn unset_scp_native_cold_starts_the_native_broker_and_0_the_cli_one() {
    let temp = Temp::new();
    assert_eq!(cold_start(&temp, None), None);
    assert!(temp.0.join("r/broker.lock").exists());
    let temp = Temp::new();
    assert_eq!(cold_start(&temp, Some("0")).as_deref(), Some("daemon"));
    assert!(!temp.0.join("r/broker.lock").exists());
}

/// a connection to the test broker that said hello with `params`, and the hello's result
fn hello(temp: &Temp, mut params: Value) -> (BufReader<UnixStream>, Value) {
    let stream = UnixStream::connect(temp.0.join("r/relay.sock")).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(20)))
        .unwrap();
    let mut reader = BufReader::new(stream);
    params["protocol"] = json!("scp/1");
    params["capabilities"] = json!(["local_addresses"]);
    let result = call(&mut reader, "hello", params);
    (reader, result)
}

/// the result of `method`, else its error frame
fn call(reader: &mut BufReader<UnixStream>, method: &str, params: Value) -> Value {
    send(
        reader,
        json!({"jsonrpc":"2.0","id":9,"method":method,"params":params}),
    );
    let frame = until(reader, |f| f["id"] == 9);
    frame.get("result").cloned().unwrap_or(frame)
}

fn until(reader: &mut BufReader<UnixStream>, wanted: impl Fn(&Value) -> bool) -> Value {
    loop {
        let frame = line(reader);
        if wanted(&frame) {
            return frame;
        }
    }
}

/// this test process's harness key, as the native hook client reads it for a hook that names it in CLAUDE_PID
fn own_key() -> String {
    let pid = std::process::id().to_string();
    let started = Command::new("ps")
        .args(["-o", "lstart=", "-p", &pid])
        .env("LC_ALL", "C")
        .env_remove("TZ")
        .output()
        .unwrap();
    let words: Vec<&str> = std::str::from_utf8(&started.stdout)
        .unwrap()
        .split_whitespace()
        .collect();
    format!("pid:{pid}:{}", words.join("-"))
}

/// `swarm hook claude PermissionRequest` for harness session `session`, its payload sent; it runs as this process's Claude Code hook
fn permission(temp: &Temp, session: &str, command: &str) -> std::process::Child {
    let mut hook = temp.swarm(&["hook", "claude", "PermissionRequest"]);
    hook.env("CLAUDECODE", "1")
        .env("CLAUDE_PID", std::process::id().to_string())
        .env("SCP_SESSION", session)
        .env("SCP_TLDR_EVERY", "0");
    let mut child = hook.spawn().unwrap();
    let payload = json!({"hook_event_name": "PermissionRequest", "session_id": session, "cwd": temp.0, "permission_mode": "default", "tool_name": "Bash", "tool_input": {"command": command, "description": "clean"}});
    child
        .stdin
        .take()
        .unwrap()
        .write_all(payload.to_string().as_bytes())
        .unwrap();
    child
}

#[test]
fn a_session_started_with_a_start_grants_env_is_recorded_as_a_root() {
    let temp = Temp::new();
    let start = output(temp.swarm(&["daemon", "restart"]));
    assert!(start.status.success(), "{}", text(&start.stderr));
    let (mut operator, _) = hello(&temp, json!({"operator": true}));
    let answer = call(&mut operator, "grant", json!({"name": "lead"}));
    assert_eq!(
        answer["env"],
        json!({"SCP_GRANT": answer["token"], "SCP_NAME": "lead", "SCP_ROOT": "1"})
    );
    let mut env: scp_mcp::ps::Env = answer["env"]
        .as_object()
        .unwrap()
        .iter()
        .map(|(key, value)| (key.clone(), value.as_str().unwrap().to_owned()))
        .collect();
    env.insert("HOME".into(), temp.0.display().to_string());
    let mount = scp_cli::claude::launch::bg_mount(&env, Some("lead"), None, &["swarm".into()]);
    let record = scp_cli::fleet::json::Json::object(vec![(
        "mcpServers",
        scp_cli::fleet::json::Json::object(vec![("scp", mount)]),
    )]);
    let record =
        scp_cli::claude::bg_state::BgRecord::parse("r.json".into(), &record.pretty()).unwrap();
    assert_eq!(record.handle.as_deref(), Some("lead"));
    assert!(!record.parented, "cleanup keeps the operator's root");
}

#[test]
fn the_foreground_launcher_consumes_the_root_mark_and_gives_claude_a_resumed_id_in_lower_case() {
    let temp = Temp::new();
    let bin = temp.0.join("bin");
    fs::create_dir(&bin).unwrap();
    let seen = temp.0.join("seen");
    fs::write(
        bin.join("claude"),
        format!(
            "#!/bin/sh\n[ \"$1\" = agents ] && {{ echo '[]'; exit 0; }}\n{{ env; echo \"ARGS $*\"; }} > '{}'\n",
            seen.display()
        ),
    )
    .unwrap();
    fs::set_permissions(bin.join("claude"), fs::Permissions::from_mode(0o755)).unwrap();
    fs::write(
        temp.0.join(".claude.json"),
        r#"{"mcpServers": {"scp": {"type": "stdio", "command": "swarm", "args": ["mcp", "--harness", "claude", "--channels"]}}}"#,
    )
    .unwrap();
    let mut command = temp.swarm(&[
        "claude",
        "--root",
        "-r",
        "0F0F0F0F-0000-4000-8000-000000000000",
    ]);
    command
        .env("PATH", format!("{}:/usr/bin:/bin", bin.display()))
        .env("SCP_ROOT", "1")
        .env("SCP_HARNESS_DETECT", "0");
    let ran = output(command);
    assert!(ran.status.success(), "{}", text(&ran.stderr));
    let seen = fs::read_to_string(&seen).unwrap();
    assert!(!seen.contains("SCP_ROOT="), "{seen}");
    assert!(
        seen.contains("ARGS -r 0f0f0f0f-0000-4000-8000-000000000000 "),
        "{seen}"
    );
}

#[test]
fn a_permission_request_waits_for_the_operator_that_started_its_agent() {
    const ALLOW: &str = r#"{"hookSpecificOutput":{"hookEventName":"PermissionRequest","decision":{"behavior":"allow"}}}"#;
    const DENY: &str = r#"{"hookSpecificOutput":{"hookEventName":"PermissionRequest","decision":{"behavior":"deny","message":"The user denied this."}}}"#;
    let temp = Temp::new();
    let start = output(temp.swarm(&["daemon", "restart"]));
    assert!(start.status.success(), "{}", text(&start.stderr));
    let (mut operator, greeted) = hello(&temp, json!({"operator": true}));
    let capabilities = greeted["capabilities"].as_array().unwrap();
    assert!(capabilities.contains(&json!("approvals")), "{greeted}");
    let token = call(&mut operator, "grant", json!({"name": "lead"}))["token"].clone();
    let key = own_key();
    let claim = |handle: &str, session: &str, grant: Value| json!({"instance": format!("mcp-{handle}"), "claim": {"handle": handle, "harness": "claude-code", "grant": grant, "process": key, "session": format!("env:{session}"), "harness_session": session}});
    let (_lead, bound) = hello(&temp, claim("lead", "perm", token));
    let started = until(&mut operator, |f| f["method"] == "started");
    assert_eq!(
        started["params"],
        json!({"endpoint": {"id": bound["endpoint"]["id"], "address": "local/lead"}, "placed": true, "approvals": true})
    );
    let mut solo = claim("solo", "solo", Value::Null);
    solo["claim"].as_object_mut().unwrap().remove("grant");
    let (_solo, _) = hello(&temp, solo);
    let (mut human, _) = hello(&temp, json!({"human": true, "tty": true}));

    for (choice, printed) in [("allow", ALLOW), ("deny", DENY)] {
        let hook = permission(&temp, "perm", "rm -rf build");
        let prompt = until(&mut operator, |f| f["method"] == "prompt")["params"]["prompt"].clone();
        assert_eq!(prompt["tool_input"]["command"], "rm -rf build");
        let refused = call(
            &mut human,
            "prompt_answer",
            json!({"id": prompt["id"], "choice": "allow"}),
        );
        assert_eq!(refused["error"]["data"]["code"], "unauthorized");
        let answered = call(
            &mut operator,
            "prompt_answer",
            json!({"id": prompt["id"], "choice": choice}),
        );
        assert_eq!(answered, json!({}));
        let out = hook.wait_with_output().unwrap();
        assert!(out.status.success());
        assert_eq!(text(&out.stdout), format!("{printed}\n"));
    }

    let quiet = |session: &str, command: &str| {
        let out = permission(&temp, session, command)
            .wait_with_output()
            .unwrap();
        assert!(out.status.success());
        assert_eq!(text(&out.stdout), "", "{session}");
    };
    quiet("perm", &"x".repeat(300_000));
    quiet("solo", "rm -rf build");
    let hook = permission(&temp, "perm", "rm -rf build");
    let prompt = until(&mut operator, |f| f["method"] == "prompt")["params"]["prompt"].clone();
    assert_eq!(
        prompt["tool_input"]["command"], "rm -rf build",
        "the oversized request never reached it"
    );
    drop(operator);
    let out = hook.wait_with_output().unwrap();
    assert!(out.status.success());
    assert_eq!(text(&out.stdout), "", "withdrawn with its operator");
    quiet("perm", "rm -rf build");
}

#[test]
fn a_permission_request_reaches_only_a_broker_that_serves_approvals_and_never_the_cli() {
    let cli = |temp: &Temp| {
        let script = temp.0.join("cli.sh");
        fs::write(&script, "echo cli ran\n").unwrap();
        json!(["/bin/sh", script.to_str().unwrap()]).to_string()
    };
    for capabilities in [json!(["hook"]), json!([])] {
        let temp = Temp::new();
        fs::create_dir(temp.0.join("r")).unwrap();
        let listener = UnixListener::bind(temp.0.join("r/relay.sock")).unwrap();
        let caps = capabilities.clone();
        let server = std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(6)))
                .unwrap();
            let mut reader = BufReader::new(stream);
            line(&mut reader);
            send(
                &mut reader,
                json!({"jsonrpc":"2.0","id":1,"result":{"capabilities":caps}}),
            );
            let mut rest = String::new();
            let _ = reader.read_line(&mut rest);
            rest
        });
        let mut hook = temp.swarm(&["hook", "claude", "PermissionRequest"]);
        hook.env("SCP_CLI_ARGV", cli(&temp));
        let mut child = hook.spawn().unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(br#"{"hook_event_name":"PermissionRequest"}"#)
            .unwrap();
        let out = child.wait_with_output().unwrap();
        assert!(out.status.success());
        assert_eq!(text(&out.stdout), "", "{capabilities}");
        assert_eq!(
            server.join().unwrap(),
            "",
            "no hook request: {capabilities}"
        );
    }
    let temp = Temp::new();
    let mut hook = temp.swarm(&["hook", "claude", "PermissionRequest"]);
    hook.env("SCP_ENGINE", "ts").env("SCP_CLI_ARGV", cli(&temp));
    let mut child = hook.spawn().unwrap();
    child.stdin.take().unwrap().write_all(b"{}").unwrap();
    let out = child.wait_with_output().unwrap();
    assert_eq!(
        text(&out.stdout),
        "",
        "the TypeScript engine's CLI is not run"
    );
}

#[test]
fn a_permission_request_tries_a_silent_broker_once_and_briefly() {
    let temp = Temp::new();
    fs::create_dir(temp.0.join("r")).unwrap();
    let listener = UnixListener::bind(temp.0.join("r/relay.sock")).unwrap();
    let (accepted, at) = std::sync::mpsc::channel();
    let server = std::thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        accepted.send(std::time::Instant::now()).unwrap();
        std::thread::sleep(Duration::from_secs(3));
        drop(stream);
    });
    let mut child = temp
        .swarm(&["hook", "claude", "PermissionRequest"])
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(br#"{"hook_event_name":"PermissionRequest"}"#)
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success());
    assert_eq!(text(&out.stdout), "");
    // measured from the broker's accept, so a slow start of the binary does not count
    let waited = at.recv().unwrap().elapsed();
    assert!(waited < Duration::from_millis(2000), "{waited:?}");
    server.join().unwrap();
}
