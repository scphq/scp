use super::*;
use crate::setup::command::{SetupOptions, now_s, relay_setup_with_output};
use crate::setup::files::{exists, read_toml};
use std::os::unix::fs::{PermissionsExt, symlink};
use std::time::{SystemTime, UNIX_EPOCH};

const UNCHECKED: &str = "Codex hook trust not checked. `swarm hooks install --harness codex --scope user --write` installs or updates SCP's Codex hooks, then checks trust.";
const TRUSTED: &str =
    "Codex hook trust (cached less than a minute ago). All swarm hooks are trusted or managed.";
const OFF: &str = "Codex hooks are turned off in Codex's config (features.hooks = false), \
                   so SCP's hooks will not run.";
const SERVER: &str = include_str!("../../../tests/fixtures/codex-trust.sh");
const HOOKS: &str = r#"{"hooks":{
    "Stop":[{"hooks":[{"command":"echo swarm hook codex"}]},
            {"hooks":[{"command":"echo swarm hook codex"},{"command":"swarm hook codex"}]}],
    "UserPromptSubmit":[{"hooks":[{"command":"swarm hook codex"}]}]
}}"#;

struct Fixture {
    root: Scratch,
    env: Env,
    home: String,
    file: String,
    config: String,
    bin: String,
}

fn executable(path: &str, script: &str) {
    crate::support::write_executable(path, script, 0o700);
}

fn fixture(mode: &str) -> Fixture {
    fixture_with_home(mode, false)
}

fn fixture_with_home(mode: &str, linked: bool) -> Fixture {
    let base = join(&[&std::env::temp_dir().to_string_lossy(), "probe-"]);
    let root = Scratch(real(&make_temp_dir(&base).unwrap()).unwrap());
    let name = if linked { ".codex" } else { "codex-home" };
    let home = join(&[&root.0, name]);
    let mut env = Env::from([
        ("HOME".into(), root.0.clone()),
        ("PATH".into(), root.0.clone()),
        ("XDG_STATE_HOME".into(), join(&[&root.0, "state"])),
        ("SCP_NATIVE".into(), "0".into()),
        ("SCP_ENGINE".into(), "ts".into()),
        ("CODEX_THREAD_ID".into(), "omitted".into()),
        ("OPENAI_API_KEY".into(), "omitted".into()),
    ]);
    if linked {
        let target = join(&[&root.0, "dot/codex"]);
        fs::create_dir_all(&target).unwrap();
        symlink(target, &home).unwrap();
    } else {
        fs::create_dir(&home).unwrap();
        env.insert("CODEX_HOME".into(), home.clone());
    }
    let file = join(&[&home, "hooks.json"]);
    let config = join(&[&home, "config.toml"]);
    let bin = join(&[&root.0, "codex"]);
    fs::write(&file, HOOKS).unwrap();
    fs::write(
        &config,
        format!(
            r#"model = "omitted"
[features]
hooks = true
[plugins.example]
enabled = true
[mcp_servers.example]
command = "omitted"
[hooks.state."  {file}:stop:1:1"]
enabled = true
[hooks.state."{file}:stop:1:1 "]
trusted_hash = "saved"
trusted_content_hash = "omitted"
extra = "omitted"
[hooks.state."/other/hooks.json:stop:1:1"]
enabled = false
[hooks.state."{file}:user_prompt_submit:0:0"]
trusted_hash = "prompt"
"#
        ),
    )
    .unwrap();
    executable(&bin, SERVER);
    fs::write(join(&[&root.0, "mode"]), format!("{mode}\n")).unwrap();
    Fixture {
        root,
        env,
        home,
        file,
        config,
        bin,
    }
}

impl Fixture {
    fn path(&self, name: &str) -> String {
        join(&[&self.root.0, name])
    }

    fn read(&self, name: &str) -> String {
        fs::read_to_string(self.path(name)).unwrap()
    }

    fn starts(&self) -> usize {
        fs::read_to_string(self.path("starts"))
            .unwrap_or_default()
            .lines()
            .count()
    }

    fn snapshot(&self) -> Vec<(String, SystemTime, Vec<u8>)> {
        let mut files: Vec<_> = fs::read_dir(&self.home)
            .unwrap()
            .map(|entry| {
                let path = entry.unwrap().path();
                let time = fs::metadata(&path).unwrap().modified().unwrap();
                (
                    path.to_string_lossy().into_owned(),
                    time,
                    fs::read(path).unwrap(),
                )
            })
            .collect();
        files.sort();
        files
    }

    fn probe(&self) -> Result<Vec<Hook>, String> {
        check(
            &self.env,
            &self.file,
            &self.bin,
            &[],
            false,
            now_s(),
            &mut Report::default(),
        )
    }

    fn lines(&self, cached: bool) -> Vec<String> {
        let mode = if cached { Mode::Plan } else { Mode::Write };
        installed_lines(&self.env, &self.root.0, mode, false)
    }

    fn warnings(&self) -> Vec<String> {
        hook_status(&self.env, &self.root.0).0
    }

    fn assert_status(&self, expected: &str, warnings: &[String]) {
        let (actual, advice) = hook_status(&self.env, &self.root.0);
        assert_eq!(actual, warnings);
        let endpoints = ["local/z", "local/a"].map(|address| {
            json!({
                "address": address, "kind": "agent", "harness": "codex",
                "presence": "online", "hook_note": "no_hook_reported"
            })
        });
        let snapshot = Json::from(&json!({"endpoints": endpoints}));
        let (lines, _) = crate::fleet::view::summary(&snapshot, &Value::Null, false, advice);
        assert_eq!(
            lines,
            [
                "",
                "agents: 2 online, 0 idle, 0 offline",
                "  codex: 2 no status",
                "",
                "no swarm hook reported:",
                "  local/a",
                "  local/z",
                expected,
            ]
        );
    }

    fn assert_clean(&self) {
        let home = self.read("dirs");
        assert!(!Path::new(home.lines().next().unwrap()).exists());
        let pid: i32 = self.read("starts").lines().last().unwrap().parse().unwrap();
        // SAFETY: signal zero tests for a live process without sending a signal.
        assert_eq!(unsafe { libc::kill(pid, 0) }, -1);
        assert_eq!(io::Error::last_os_error().raw_os_error(), Some(libc::ESRCH));
    }
}

#[test]
fn isolated_inventory_preserves_user_slots_and_only_copies_saved_state() {
    let f = fixture("trusted");
    let before = f.snapshot();
    let hooks = f.probe().unwrap();
    assert_eq!(hooks.len(), 2);
    assert_eq!(hooks[0].event, "Stop");
    assert_eq!(hooks[0].key, format!("{}:stop:1:1", f.file));
    assert_eq!(hooks[1].event, "UserPromptSubmit");
    assert_eq!(hooks[1].key, format!("{}:user_prompt_submit:0:0", f.file));
    assert!(hooks.iter().all(|hook| hook.status == "trusted"));
    let dirs = f.read("dirs");
    let dirs: Vec<_> = dirs.lines().collect();
    let home = dirs[0];
    assert_ne!(home, f.root.0);
    for (i, name) in ["work", ".codex", ".config", ".data", ".state", ".cache"]
        .iter()
        .enumerate()
    {
        assert_eq!(dirs[i + 1], format!("{home}/{name}"));
    }
    let requests: Vec<Value> = f
        .read("requests")
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(
        requests,
        [
            json!({"method":"initialize","id":1,"params":{
                "clientInfo":{"name":"swarm","version":"1"}
            }}),
            json!({"method":"initialized"}),
            json!({"method":"hooks/list","id":2,"params":{"cwds":[dirs[1]]}}),
        ]
    );
    assert_eq!(f.read("copy"), HOOKS);
    let config = read_toml(&f.path("config")).unwrap().unwrap().to_value();
    let scratch = format!("{home}/.codex/hooks.json");
    assert_eq!(
        config,
        json!({"hooks":{"state":{
            (format!("{scratch}:stop:1:1")): {"enabled":true, "trusted_hash":"saved"},
            (format!("{scratch}:user_prompt_submit:0:0")): {"trusted_hash":"prompt"}
        }}})
    );
    f.assert_clean();
    assert!(f.lines(false).is_empty());
    assert_eq!(f.snapshot(), before);
}

#[test]
fn modified_and_untrusted_follow_file_order_and_disabled_is_separate_from_managed() {
    let f = fixture("mixed");
    assert_eq!(
        f.lines(false),
        [
            format!(
                "! Codex is skipping the swarm hooks for Stop, UserPromptSubmit in {}: they are not trusted.",
                f.file
            ),
            "Run `codex` interactively once and choose \"Trust all and continue\" at \"Hooks need review\" (or approve the swarm hooks in /hooks).".to_owned()
        ]
    );
    let f = fixture("disabled");
    fs::write(
        &f.config,
        format!(
            "[features]\nhooks = true\n[hooks.state.\"{}:user_prompt_submit:0:0\"]\nenabled = false\n",
            f.file
        ),
    )
    .unwrap();
    let hooks = f.probe().unwrap();
    assert_eq!(hooks[0].status, "managed");
    assert_eq!(hooks[1].status, "disabled");
    assert_eq!(
        f.lines(false),
        [format!(
            "! Codex has disabled the swarm hooks for UserPromptSubmit in {}.",
            f.file
        )]
    );
    assert!(f.read("config").contains("enabled = false"));
    assert!(!f.read("config").contains("features"));
}

#[test]
fn trusted_and_managed_hooks_show_only_the_cached_plan_summary() {
    let f = fixture("trusted");
    assert!(f.lines(false).is_empty());
    let cache = f.path("state/scp/codex-trust.json");
    let mut saved = read_cache(&cache, now_s()).unwrap();
    for status in ["trusted", "managed"] {
        for hook in saved["hooks"].as_array_mut().unwrap() {
            hook["status"] = json!(status);
        }
        fs::write(&cache, saved.to_string()).unwrap();
        assert!(f.warnings().is_empty());
        assert_eq!(f.lines(true), [TRUSTED]);
    }
    assert_eq!(f.starts(), 1);
}

#[test]
fn turning_off_hooks_in_codex_skips_the_trust_probe() {
    let f = fixture("mixed");
    fs::write(&f.config, "[features]\nhooks = false\n").unwrap();
    assert_eq!(f.lines(false), [OFF]);
    assert!(f.warnings().is_empty());
    assert!(f.lines(true).is_empty());
    assert!(!exists(&f.path("calls")));
}

#[test]
fn turning_off_hooks_in_codex_leaves_a_plan_quiet_without_a_cache() {
    let f = fixture("trusted");
    fs::write(&f.config, "features.hooks = false\n").unwrap();
    assert!(f.lines(true).is_empty());
    assert!(!exists(&f.path("calls")));
}

#[test]
fn turning_off_hooks_in_codex_is_reported_on_write_even_without_codex_on_path() {
    let f = fixture("trusted");
    fs::write(&f.config, "[features]\nhooks = false\n").unwrap();
    fs::remove_file(&f.bin).unwrap();
    assert_eq!(f.lines(false), [OFF]);
}

#[test]
fn turning_off_hooks_in_codex_skips_a_symlinked_hooks_file() {
    let f = fixture("trusted");
    fs::write(&f.config, "[features]\nhooks = false\n").unwrap();
    let target = f.path("elsewhere.json");
    fs::rename(&f.file, &target).unwrap();
    symlink(target, &f.file).unwrap();
    assert_eq!(f.lines(false), [OFF]);
    assert!(!exists(&f.path("calls")));
}

#[test]
fn symlinked_hooks_file_uses_the_plain_home_and_original_keys() {
    let f = fixture("state");
    let target = f.path("elsewhere.json");
    fs::rename(&f.file, &target).unwrap();
    symlink(target, &f.file).unwrap();
    assert!(f.lines(false).is_empty());
    let dirs = f.read("dirs");
    let dirs: Vec<_> = dirs.lines().collect();
    assert_eq!(dirs[2], format!("{}/.codex", dirname(dirs[1])));
    assert_eq!(f.lines(true), [TRUSTED]);
}

fn skipped(file: &str) -> [String; 2] {
    [
        format!(
            "! Codex is skipping the swarm hooks for Stop, UserPromptSubmit in {file}: they are not trusted."
        ),
        crate::setup::codex_hooks::review_action(),
    ]
}

fn assert_scratch_state(f: &Fixture, subdir: &str) {
    let base = dirname(f.read("dirs").lines().nth(1).unwrap());
    let file = format!("{base}/{subdir}/.codex/hooks.json");
    let config = read_toml(&f.path("config")).unwrap().unwrap().to_value();
    assert_eq!(
        config,
        json!({"hooks":{"state":{
            (format!("{file}:stop:1:1")): {"enabled":true, "trusted_hash":"saved"},
            (format!("{file}:user_prompt_submit:0:0")): {"trusted_hash":"prompt"}
        }}})
    );
    assert!(!Path::new(&base).exists());
}

#[test]
fn linked_default_home_reports_untrusted_hooks_at_the_original_path() {
    let f = fixture_with_home("state", true);
    fs::remove_file(&f.config).unwrap();
    assert_eq!(f.lines(false), skipped(&f.file));
    let dirs = f.read("dirs");
    let dirs: Vec<_> = dirs.lines().collect();
    assert_eq!(dirs[2], "unset");
    assert_eq!(dirs[0], format!("{}/link", dirname(dirs[1])));
}

#[test]
fn linked_default_home_copies_trusted_state_to_the_scratch_link() {
    let f = fixture_with_home("state", true);
    assert!(f.lines(false).is_empty());
    assert_scratch_state(&f, "link");
}

#[test]
fn trust_saved_only_for_the_resolved_home_does_not_trust_the_link() {
    let f = fixture_with_home("state", true);
    let config = fs::read_to_string(&f.config).unwrap();
    let resolved = real(&f.file).unwrap();
    fs::write(&f.config, config.replace(&f.file, &resolved)).unwrap();
    assert_eq!(f.lines(false), skipped(&f.file));
    assert_scratch_state(&f, "home");
}

#[test]
fn changing_the_link_target_invalidates_cached_trust_even_with_identical_files() {
    let f = fixture_with_home("state", true);
    assert!(f.lines(false).is_empty());
    assert_eq!(f.lines(true), [TRUSTED]);
    fs::create_dir(f.path("next")).unwrap();
    fs::copy(&f.file, f.path("next/hooks.json")).unwrap();
    fs::copy(&f.config, f.path("next/config.toml")).unwrap();
    fs::remove_file(&f.home).unwrap();
    symlink(f.path("next"), &f.home).unwrap();
    assert_eq!(f.lines(true), [UNCHECKED]);
    assert!(f.lines(false).is_empty());
    assert_eq!(f.lines(true), [TRUSTED]);
    assert_eq!(f.starts(), 2);
}

#[test]
fn setting_codex_home_to_the_same_link_changes_the_scratch_env_and_cache_key() {
    let mut f = fixture_with_home("state", true);
    assert!(f.lines(false).is_empty());
    f.env.insert("CODEX_HOME".into(), String::new());
    assert_eq!(f.lines(true), [TRUSTED]);
    f.env.insert("CODEX_HOME".into(), f.home.clone());
    assert_eq!(f.lines(true), [UNCHECKED]);
    assert!(f.lines(false).is_empty());
    let dirs = f.read("dirs");
    let dirs: Vec<_> = dirs.lines().collect();
    assert_eq!(dirs[0], format!("{}/link", dirname(dirs[1])));
    assert_eq!(dirs[2], format!("{}/.codex", dirs[0]));
    assert_eq!(f.lines(true), [TRUSTED]);
}

#[test]
fn codex_can_use_resolved_state_independently_of_link_state() {
    let mut f = fixture_with_home("resolved", true);
    f.env.insert("CODEX_HOME".into(), f.home.clone());
    let file = &f.file;
    let resolved = real(file).unwrap();
    fs::write(
        &f.config,
        format!(
            r#"[hooks.state."{resolved}:stop:1:1"]
trusted_hash = "saved"
[hooks.state."{file}:stop:1:1"]
trusted_hash = "old"
[hooks.state."{file}:user_prompt_submit:0:0"]
trusted_hash = "prompt"
"#
        ),
    )
    .unwrap();
    let warning = format!(
        "! Codex is skipping the swarm hooks for UserPromptSubmit in {file}: they are not trusted."
    );
    assert_eq!(
        f.lines(false),
        [warning.clone(), crate::setup::codex_hooks::review_action()]
    );
    assert_eq!(f.warnings(), [warning]);
}

#[test]
fn linked_home_rejects_an_inventory_split_across_both_paths() {
    let f = fixture_with_home("split", true);
    assert_eq!(f.probe().err().as_deref(), Some(MISMATCH));
}

#[test]
fn missing_binary_bad_config_ambiguous_paths_and_foreign_hooks_never_start_codex() {
    let f = fixture("trusted");
    assert_eq!(
        check(
            &f.env,
            &f.file,
            &f.path("missing"),
            &[],
            false,
            0,
            &mut Report::default(),
        )
        .err()
        .as_deref(),
        Some("codex not found")
    );
    fs::write(&f.config, "[").unwrap();
    assert_eq!(
        f.probe().err().as_deref(),
        Some("could not parse config.toml")
    );
    assert_eq!(f.lines(true), [UNCHECKED]);
    for bad in [
        "state = false",
        "state.\"<slot>\".enabled = 1",
        "state.\"<slot>\".trusted_hash = false",
        "state.\"<slot>\" = { trusted_hash = \"saved\", trusted_content_hash = 42 }",
    ] {
        let state = bad.replace("<slot>", &format!("{}:stop:1:1", f.file));
        fs::write(&f.config, format!("[hooks]\n{state}")).unwrap();
        assert_eq!(f.probe().err().as_deref(), Some(INVALID));
    }
    fs::write(
        &f.config,
        format!("[hooks.state.\"{}/./hooks.json:stop:1:1\"]", f.home),
    )
    .unwrap();
    assert_eq!(f.probe().err().as_deref(), Some(AMBIGUOUS));
    symlink(&f.home, f.path("alias")).unwrap();
    let alias = f.path("alias/hooks.json");
    assert_eq!(
        check(
            &f.env,
            &alias,
            &f.bin,
            &[],
            false,
            0,
            &mut Report::default(),
        )
        .err()
        .as_deref(),
        Some(AMBIGUOUS)
    );
    fs::write(&f.file, HOOKS.replace("swarm", "myswarm")).unwrap();
    assert!(f.lines(false).is_empty());
    assert_eq!(f.lines(true), ["SCP's Codex hooks are not installed."]);
    fs::remove_file(&f.file).unwrap();
    assert!(f.lines(false).is_empty());
    assert_eq!(f.lines(true), ["SCP's Codex hooks are not installed."]);
    assert!(!exists(&f.path("calls")));
}

#[test]
fn live_checks_resolve_codex_before_config_in_plain_and_linked_homes() {
    let mut f = fixture("trusted");
    symlink(&f.home, f.path("alias")).unwrap();
    fs::remove_file(&f.bin).unwrap();
    fs::write(&f.config, "[").unwrap();
    assert_eq!(f.probe().err().as_deref(), Some("codex not found"));
    f.file = f.path("alias/hooks.json");
    assert_eq!(f.probe().err().as_deref(), Some("codex not found"));
    assert!(!exists(&f.path("calls")));
}

#[test]
fn rejects_rpc_errors_and_unmatched_inventories_and_removes_scratch() {
    let problems = "Codex reported problems loading hooks";
    for (mode, reason) in [
        ("unsupported", "hooks/list failed or is unsupported"),
        ("init", "Codex initialization failed"),
        ("exit", "Codex exited before replying"),
        ("json", MALFORMED),
        ("shape", MALFORMED),
        ("id", MALFORMED),
        ("oversize", "Codex reply too large"),
        ("missing", MISMATCH),
        ("duplicate", MALFORMED),
        ("event", MISMATCH),
        ("source", MISMATCH),
        ("command", MISMATCH),
        ("unknown", MALFORMED),
        ("warnings", problems),
        ("errors", problems),
    ] {
        let f = fixture(mode);
        let before = f.snapshot();
        assert_eq!(f.probe().err().as_deref(), Some(reason), "{mode}");
        f.assert_clean();
        assert_eq!(f.snapshot(), before, "{mode}");
    }
}

#[test]
fn deadline_reaps_a_stuck_server_and_removes_scratch() {
    let f = fixture("timeout");
    let before = f.snapshot();
    let start = Instant::now();
    assert_eq!(
        f.lines(false),
        [
            "Cannot tell whether Codex trusts the swarm hooks (timed out after 5 s; codex app-server answered initialize but not hooks/list)."
        ]
    );
    assert!((Duration::from_secs(5)..Duration::from_secs(7)).contains(&start.elapsed()));
    f.assert_clean();
    assert_eq!(f.snapshot(), before);
}

fn stalled(script: &str) -> String {
    let f = fixture("timeout");
    executable(&f.bin, &format!("#!/bin/sh\nread -r request\n{script}\n"));
    let deadline = Instant::now() + Duration::from_millis(500);
    list(&mut Command::new(&f.bin), &f.root.0, deadline).unwrap_err()
}

#[test]
fn no_reply_and_a_late_initialize_reply_both_report_initialize() {
    let reason = "timed out after 5 s; codex app-server started but did not answer initialize";
    assert_eq!(stalled("exec /bin/sleep 30"), reason);
    assert_eq!(
        stalled(r#"/bin/sleep 0.55; echo '{"id":1,"result":{}}'; exec /bin/sleep 30"#),
        reason
    );
}

#[test]
fn exit_takes_precedence_while_a_descendant_holds_stdout_open() {
    assert_eq!(
        stalled(r"printf 'first\nboom: bad thing\n' >&2; /bin/sleep 30 & exit 3"),
        "timed out after 5 s; codex app-server exited with code 3: boom: bad thing"
    );
    assert_eq!(
        stalled(
            r#"echo '{"id":1,"result":{}}'; read -r msg; read -r msg; printf 'discard\n%4096s' '' >&2; /bin/sleep 30 & kill -TERM $$"#
        ),
        "timed out after 5 s; codex app-server exited on signal SIGTERM"
    );
    assert_eq!(
        stalled("/bin/sleep 30 >/dev/null & exit 3"),
        "Codex exited before replying"
    );
}

#[test]
fn successful_probe_kills_a_descendant_holding_only_stderr() {
    let f = fixture("stderr");
    let hooks = f.probe().unwrap();
    assert_eq!(hooks.len(), 2);
    assert!(hooks.iter().all(|hook| hook.status == "trusted"));

    let pid: i32 = f.read("background").trim().parse().unwrap();
    let deadline = Instant::now() + Duration::from_millis(500);
    // SAFETY: signal zero checks existence without sending a signal.
    while unsafe { libc::kill(pid, 0) } == 0 {
        assert!(
            Instant::now() < deadline,
            "background process {pid} survived"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(io::Error::last_os_error().raw_os_error(), Some(libc::ESRCH));
}

#[test]
fn timeout_reads_pending_stderr_and_leaves_the_leader_waitable() {
    let child = Command::new("/bin/sh")
        .args(["-c", "printf last >&2; exit 3"])
        .process_group(0)
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let pid = Pid::from_child(&child);
    let mut server = Server {
        child,
        deadline: Instant::now(),
        tail: Vec::new(),
        id: 1,
    };
    let flags = WaitIdOptions::EXITED | WaitIdOptions::NOWAIT;
    let observe = || waitid(WaitId::Pid(pid), flags).unwrap().unwrap();
    assert!(observe().exited());
    let reason = server.timeout();
    assert!(observe().exited());
    assert_eq!(
        reason,
        "timed out after 5 s; codex app-server exited with code 3: last"
    );
}

#[test]
fn stderr_is_drained_cleaned_and_cut_by_code_point() {
    let script = format!(
        r"printf '%262144s\n\033[31m \t\377\177\302\201{}\033[0m\n \n' x >&2; /bin/sleep 30 & exit 3",
        "🙂".repeat(201)
    );
    assert_eq!(
        stalled(&script),
        format!(
            "timed out after 5 s; codex app-server exited with code 3: �{}...",
            "🙂".repeat(199)
        )
    );
}

#[test]
fn stderr_removes_format_characters_and_line_separators_but_keeps_non_ascii_letters() {
    assert_eq!(stderr_line("ab\u{202E}cd".as_bytes()), "abcd");
    assert_eq!(stderr_line("ab\u{200D}cd".as_bytes()), "abcd");
    assert_eq!(stderr_line("ab\u{2028}cd".as_bytes()), "abcd");
    assert_eq!(stderr_line("ab\u{2029}cd".as_bytes()), "abcd");
    assert_eq!(
        stderr_line("Größe naïve 日本".as_bytes()),
        "Größe naïve 日本"
    );
}

#[test]
fn status_explains_hooks_off_even_without_codex_on_path() {
    let f = fixture("trusted");
    fs::write(&f.config, "features.hooks = false\n").unwrap();
    f.assert_status(OFF, &[]);
    fs::remove_file(&f.bin).unwrap();
    f.assert_status(OFF, &[]);
    assert_eq!(f.starts(), 0);
}

#[test]
fn status_suggests_setup_only_for_current_trusted_or_managed_hooks() {
    let f = fixture("trusted");
    f.probe().unwrap();
    let setup = "Run `swarm setup` to check that swarm's hooks are installed for codex.";
    f.assert_status(setup, &[]);
    let cache = f.path("state/scp/codex-trust.json");
    let mut saved = read_cache(&cache, now_s()).unwrap();
    saved["hooks"][0]["status"] = json!("managed");
    fs::write(&cache, saved.to_string()).unwrap();
    f.assert_status(setup, &[]);
    let review = crate::setup::codex_hooks::review_action();
    fs::write(&f.config, "features.hooks = true\n").unwrap();
    f.assert_status(&review, &[]);
    fs::write(&f.file, "{}").unwrap();
    f.assert_status(&review, &[]);
    assert_eq!(f.starts(), 1);
}

#[test]
fn status_prints_one_review_action_with_no_cache_or_a_cached_warning() {
    let f = fixture("mixed");
    let review = crate::setup::codex_hooks::review_action();
    f.assert_status(&review, &[]);
    f.probe().unwrap();
    f.assert_status(
        &review,
        &[format!(
            "! Codex is skipping the swarm hooks for Stop, UserPromptSubmit in {}: they are not trusted.",
            f.file
        )],
    );
    assert_eq!(f.starts(), 1);
}

#[test]
fn status_never_retries_failures_or_caches_in_the_codex_home() {
    let f = fixture("unsupported");
    assert!(f.lines(false)[0].contains("hooks/list failed or is unsupported"));
    assert_eq!(f.lines(true), [UNCHECKED]);
    assert!(f.warnings().is_empty());
    assert_eq!(f.starts(), 1);
    assert!(!exists(&f.path("state/scp/codex-trust.json")));

    let mut f = fixture("trusted");
    let before = f.snapshot();
    f.env.insert("SCP_DIR".into(), f.home.clone());
    assert!(f.lines(false).is_empty());
    assert_eq!(f.lines(true), [UNCHECKED]);
    assert!(f.warnings().is_empty());
    assert_eq!(f.snapshot(), before);
}

#[test]
fn symlink_into_codex_home_above_scp_dir_prevents_cache_writes_and_reads() {
    for linked in [false, true] {
        let mut f = fixture_with_home("trusted", linked);
        symlink(&f.home, f.path("alias")).unwrap();
        assert!(f.lines(false).is_empty());
        f.env.insert("SCP_DIR".into(), f.path("alias/scp"));
        assert!(f.lines(false).is_empty());
        let inside = join(&[&f.home, "scp"]);
        assert!(!exists(&inside));
        fs::rename(f.path("state/scp"), inside).unwrap();
        assert_eq!(f.lines(true), [UNCHECKED]);
        assert_eq!(f.starts(), 2);
    }
}

fn set_time(path: &str, time: SystemTime) {
    fs::File::open(path).unwrap().set_modified(time).unwrap();
}

#[test]
fn replacing_codex_with_identical_bytes_and_mtime_invalidates_cached_trust() {
    let f = fixture("trusted");
    let time = UNIX_EPOCH + Duration::from_secs(1_700_000_000);
    set_time(&f.bin, time);
    assert!(f.lines(false).is_empty());
    assert_eq!(f.lines(true), [TRUSTED]);
    let next = f.path("next");
    executable(&next, SERVER);
    set_time(&next, time);
    assert_ne!(
        fs::metadata(&next).unwrap().ino(),
        fs::metadata(&f.bin).unwrap().ino()
    );
    fs::rename(next, &f.bin).unwrap();
    assert_eq!(f.lines(true), [UNCHECKED]);
    assert_eq!(f.starts(), 1);
}

#[test]
fn shims_ignore_matching_cache_entries_and_never_save() {
    for (entry, target) in [
        ("bin/codex", "bin/volta-shim"),
        ("bin/codex", "bin/mise"),
        ("shims/codex", "shims/codex"),
        ("shims/codex", "bin/codex"),
        ("bin/codex", "shims/bin/codex"),
    ] {
        let mut f = fixture("trusted");
        assert!(f.lines(false).is_empty());
        let cache = f.path("state/scp/codex-trust.json");
        let mut saved = read_cache(&cache, now_s()).unwrap();
        let bin = f.path(entry);
        let binary = f.path(target);
        let dir = dirname(&binary);
        fs::create_dir_all(&dir).unwrap();
        fs::create_dir_all(dirname(&bin)).unwrap();
        fs::rename(&f.bin, &binary).unwrap();
        fs::rename(f.path("mode"), join(&[&dir, "mode"])).unwrap();
        if bin != binary {
            symlink(&binary, &bin).unwrap();
        }
        saved["key"] = Value::String(cache_key(
            &f.file,
            HOOKS.as_bytes(),
            Some(&fs::read(&f.config).unwrap()),
            &binary,
            &binary_stamp(&binary).unwrap(),
            "0.177.1",
            None,
        ));
        fs::write(&cache, saved.to_string()).unwrap();
        f.env.insert("PATH".into(), dirname(&bin));
        assert_eq!(f.lines(true), [UNCHECKED], "{entry} -> {target}");
        f.assert_status(&crate::setup::codex_hooks::review_action(), &[]);
        fs::remove_file(&cache).unwrap();
        f.env.insert("PATH".into(), dir.clone());
        let live = super::lines(&f.env, &f.file, &bin, &[], Mode::Write, false, now_s());
        assert!(live.is_empty(), "{entry} -> {target}: {live:?}");
        assert!(!exists(&cache), "{entry} -> {target}");
        let starts = fs::read_to_string(join(&[&dir, "starts"])).unwrap();
        assert_eq!(starts.lines().count(), 1);
    }
}

#[test]
fn unreadable_package_json_prevents_caching_but_allows_the_live_check() {
    let mut f = fixture("trusted");
    fs::create_dir(f.path("bin")).unwrap();
    fs::rename(&f.bin, f.path("bin/codex")).unwrap();
    fs::rename(f.path("mode"), f.path("bin/mode")).unwrap();
    f.env.insert("PATH".into(), f.path("bin"));
    let cache = f.path("state/scp/codex-trust.json");
    assert!(f.lines(false).is_empty());
    assert_eq!(f.lines(true), [TRUSTED]);
    let manifest = f.path("package.json");
    fs::write(&manifest, "{}").unwrap();
    fs::set_permissions(&manifest, fs::Permissions::from_mode(0o000)).unwrap();
    if fs::read(&manifest).is_ok() {
        return;
    }
    assert_eq!(f.lines(true), [UNCHECKED]);
    fs::remove_file(&cache).unwrap();
    assert!(f.lines(false).is_empty());
    assert!(!exists(&cache));
    assert_eq!(f.read("bin/starts").lines().count(), 2);
}

#[test]
fn changing_only_package_json_above_the_bin_directory_invalidates_cached_trust() {
    let mut f = fixture("trusted");
    fs::create_dir_all(f.path("pkg/bin")).unwrap();
    fs::rename(&f.bin, f.path("pkg/bin/codex")).unwrap();
    fs::rename(f.path("mode"), f.path("pkg/bin/mode")).unwrap();
    f.env.insert("PATH".into(), f.path("pkg/bin"));
    let manifest = f.path("pkg/package.json");
    fs::write(&manifest, r#"{"version":"0.177.1"}"#).unwrap();
    assert!(f.lines(false).is_empty());
    assert_eq!(f.lines(true), [TRUSTED]);
    fs::write(&manifest, r#"{"version":"0.177.2"}"#).unwrap();
    assert_eq!(f.lines(true), [UNCHECKED]);
    assert_eq!(f.read("pkg/bin/starts").lines().count(), 1);
}

fn example_key(linked: Option<(&str, bool)>) -> String {
    let stamp = BinaryStamp {
        size: 1234,
        mtime_ns: 1_700_000_000_123_456_789,
        ino: 98765,
        ctime_ns: 1_700_000_000_987_654_321,
        package_hash: Some(sha256(br#"{"version":"0.177.1"}"#)),
    };
    cache_key(
        "/home/test/.codex/hooks.json",
        b"{}",
        Some(b"model = \"test\"\n"),
        "/pkg/bin/codex.js",
        &stamp,
        "0.177.1",
        linked,
    )
}

#[test]
fn codex_trust_key_matches_typescript() {
    assert_eq!(
        example_key(None),
        "1e671b0381a660d8b25f2f92a980bc55a2a9e7e9cb63beb824fc84d386e874e1"
    );
}

#[test]
fn linked_codex_trust_key_matches_typescript() {
    assert_eq!(
        example_key(Some(("/home/test/dot/codex", false))),
        "f871ea1183d3b90b2b02432d5f040b224d987aacc48fd8e837a4ab3adf0ef2a3"
    );
}

#[test]
fn status_shares_the_js_cache_format_and_invalidates_each_key_input() {
    let mut f = fixture("mixed");
    let time = UNIX_EPOCH + Duration::new(1_700_000_000, 123_456_789);
    for path in [&f.file, &f.config, &f.bin] {
        set_time(path, time);
    }
    let before = f.snapshot();
    assert_eq!(f.lines(true), [UNCHECKED]);
    assert!(f.warnings().is_empty());
    let live = f.lines(false);
    let lines = f.lines(true);
    assert_eq!(
        lines[0],
        "Codex hook trust (cached less than a minute ago)."
    );
    assert_eq!(&lines[1..], live.as_slice());
    assert_eq!(f.warnings().as_slice(), &live[..1]);
    assert_eq!(f.starts(), 1);
    assert_eq!(f.snapshot(), before);
    let cache = f.path("state/scp/codex-trust.json");
    assert_eq!(fs::metadata(&cache).unwrap().mode() & 0o777, 0o600);
    let saved: Value = serde_json::from_str(&fs::read_to_string(&cache).unwrap()).unwrap();
    let meta = fs::metadata(&f.bin).unwrap();
    let ctime_ns = i128::from(meta.ctime()) * 1_000_000_000 + i128::from(meta.ctime_nsec());
    let inputs = json!([
        f.file,
        sha256(HOOKS.as_bytes()),
        sha256(&fs::read(&f.config).unwrap()),
        f.bin,
        SERVER.len().to_string(),
        "1700000000123456789",
        meta.ino().to_string(),
        ctime_ns.to_string(),
        null,
        "0.177.1"
    ]);
    assert_eq!(saved["key"], sha256(inputs.to_string().as_bytes()));
    assert_eq!(saved["version"], "0.177.1");
    assert_eq!(saved["hooks"][0]["status"], "modified");
    assert_eq!(saved["hooks"][1]["status"], "untrusted");
    assert_eq!(
        super::lines(
            &f.env,
            &f.file,
            &f.bin,
            &[],
            Mode::Plan,
            false,
            saved["checkedAt"].as_i64().unwrap() + 120,
        )[0],
        "Codex hook trust (cached 2 min ago)."
    );
    fs::write(&cache, "{").unwrap();
    assert_eq!(f.lines(true), [UNCHECKED]);
    assert!(f.warnings().is_empty());
    let mut unsafe_time = saved.clone();
    unsafe_time["checkedAt"] = json!(9_007_199_254_740_992_i64);
    fs::write(&cache, unsafe_time.to_string()).unwrap();
    assert!(read_cache(&cache, i64::MAX).is_none());
    for (field, invalid) in [
        ("version", json!("0.177.2")),
        ("checkedAt", json!(-1)),
        ("checkedAt", json!(1_700_000_000.0)),
        ("hooks", json!([null, null])),
    ] {
        let mut bad = saved.clone();
        bad[field] = invalid;
        fs::write(&cache, bad.to_string()).unwrap();
        assert_eq!(f.lines(true), [UNCHECKED]);
    }
    fs::write(&cache, saved.to_string()).unwrap();
    for (path, word, replacement) in [(&f.file, "echo", "Echo"), (&f.config, "model", "Model")] {
        let data = fs::read_to_string(path).unwrap();
        let changed = data.replacen(word, replacement, 1);
        assert_ne!(changed, data);
        fs::write(path, changed).unwrap();
        set_time(path, time);
        assert_eq!(f.lines(true), [UNCHECKED]);
        fs::write(path, data).unwrap();
        assert_eq!(f.lines(true), lines);
    }
    set_time(&f.bin, time - Duration::from_secs(10));
    assert_eq!(f.lines(true), [UNCHECKED]);
    executable(&f.bin, &format!("{SERVER}\n"));
    set_time(&f.bin, time);
    assert_eq!(f.lines(true), [UNCHECKED]);
    executable(&f.bin, SERVER);
    set_time(&f.bin, time);
    let next = f.path("codex.js");
    fs::rename(&f.bin, &next).unwrap();
    symlink(&next, &f.bin).unwrap();
    assert_eq!(f.lines(true), [UNCHECKED]);
    assert_eq!(f.starts(), 1);

    fs::remove_file(&f.config).unwrap();
    assert_eq!(f.lines(false), live);
    assert_eq!(f.lines(true), lines);
    fs::write(&f.config, "").unwrap();
    assert_eq!(f.lines(true), [UNCHECKED]);
    f.env.insert("SCP_DIR".into(), f.path("broker"));
    assert_eq!(f.lines(true), [UNCHECKED]);
    assert!(!exists(&f.path("broker/codex-trust.json")));
    assert_eq!(f.lines(false), live);
    assert!(exists(&f.path("broker/codex-trust.json")));
    assert_eq!(f.starts(), 3);
}

#[test]
fn turning_off_hooks_in_codex_omits_review_from_the_plan_and_completed_write() {
    let f = fixture("setup");
    executable(&f.path("swarm"), "#!/bin/sh\necho 'swarm mcp swarm hook'\n");
    fs::remove_file(&f.file).unwrap();
    fs::write(
        &f.config,
        format!(
            "[features]\nhooks = false\n[mcp_servers.scp]\ncommand = \"{}/swarm\"\n\
             args = [\"mcp\", \"--harness\", \"codex\"]\n",
            f.root.0
        ),
    )
    .unwrap();
    for write in [false, true] {
        let options = SetupOptions {
            harness: Some("codex".into()),
            write,
            ..SetupOptions::default()
        };
        let output = std::cell::RefCell::new(Vec::new());
        let code = relay_setup_with_output(
            &options,
            f.env.clone(),
            &f.root.0,
            now_s(),
            &|line| output.borrow_mut().push(line.to_owned()),
            &|_| {},
        );
        assert_eq!(code, Ok(0));
        let text = output.into_inner().join("\n");
        assert!(text.contains("SessionStart: new -> 0:0"));
        assert!(!text.contains("Codex will skip"));
        assert!(!text.contains("Run `codex` interactively"));
        assert!(!text.contains("Codex hook trust"));
        assert_eq!(text.matches(OFF).count(), usize::from(write));
        if write {
            assert!(text.contains("codex hooks: done"));
        }
    }
    assert_eq!(f.read("calls"), "mcp list\n");
}

#[test]
fn setup_plans_with_owned_hooks_never_start_codex() {
    let f = fixture("mixed");
    executable(&f.path("swarm"), "#!/bin/sh\necho 'swarm mcp swarm hook'\n");
    let run = |undo, no_hooks| {
        let options = SetupOptions {
            harness: Some("codex".into()),
            undo,
            no_hooks,
            ..SetupOptions::default()
        };
        let output = std::cell::RefCell::new(Vec::new());
        let code = relay_setup_with_output(
            &options,
            f.env.clone(),
            &f.root.0,
            0,
            &|line| output.borrow_mut().push(line.to_owned()),
            &|_| {},
        );
        assert_eq!(code, Ok(0));
        output.into_inner().join("\n")
    };
    let plan = run(false, false);
    assert!(plan.contains(UNCHECKED));
    assert!(plan.contains("Codex will skip new or changed swarm hooks"));
    assert_eq!(plan.matches("Run `codex` interactively").count(), 1);
    assert!(!run(true, false).contains("Codex hook trust"));
    assert!(!run(false, true).contains("Codex hook trust"));
    fs::remove_file(&f.bin).unwrap();
    assert!(!run(false, false).contains("Codex hook trust"));
    assert!(f.lines(false).is_empty());
    assert!(!exists(&f.path("calls")));
}
