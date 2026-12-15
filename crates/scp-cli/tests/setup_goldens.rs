//! The native hooks install and mcp install against goldens the TypeScript generators wrote (`bun scripts/setup-goldens.ts`).

use scp_cli::Fail;
use scp_cli::fleet::json::Json;
use scp_cli::fleet::mounts::mcp_file;
use scp_cli::setup::command::{SetupOptions, relay_setup_with_output};
use scp_cli::setup::harness::{
    agy_settings_file, manifest_file, read_manifest, setup_skip, write_manifest,
};
use scp_cli::setup::hook_cmd::{
    HookLaunch, HookOptions, agy_hook_set, hook_argv, hook_client, hook_command, hook_entries,
    merge_hooks, muse_plugin, opencode_plugin, shell_quote, shell_words,
};
use scp_cli::setup::hooks_install::{
    InstallOptions, hook_content, hooks_target, install_hooks, launcher_prefixes,
};
use scp_cli::setup::mcp_install::mcp_install;
use scp_cli::setup::plan::{AgyRules, Ctx, Line, Plan, plan_agy_rules};
use scp_cli::spawn::argv::{Mount, mount_vars, mount_with, pin_mode};
use scp_mcp::client::CallError;
use scp_mcp::ps::Env;
use serde_json::Value;
use std::collections::BTreeMap;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::{Once, OnceLock};

fn goldens() -> &'static Value {
    static GOLDENS: OnceLock<Value> = OnceLock::new();
    static UTC: Once = Once::new();
    UTC.call_once(|| {
        // SAFETY: the first thing any test here does, under the Once, before any of them reads a local time
        unsafe { std::env::set_var("TZ", "UTC") };
    });
    GOLDENS.get_or_init(|| {
        serde_json::from_str(include_str!("fixtures/setup.json")).expect("setup.json")
    })
}

fn json(value: &Value) -> Json {
    Json::parse(value.to_string().as_bytes()).expect("json")
}

fn strs(value: &Value) -> Vec<String> {
    value
        .as_array()
        .map(|items| {
            items
                .iter()
                .map(|w| w.as_str().unwrap().to_owned())
                .collect()
        })
        .unwrap_or_default()
}

fn launch(value: &Value) -> HookLaunch {
    HookLaunch {
        launcher: value.get("launcher").map(strs),
        native: value
            .get("native")
            .and_then(Value::as_str)
            .map(str::to_owned),
    }
}

fn options(value: &Value) -> HookOptions {
    HookOptions {
        block_stop: value["blockStop"].as_bool() == Some(true),
        push_wait: value["pushWait"].as_u64().map(|w| w as u32),
        cowork: value["cowork"].as_bool() == Some(true),
        launch: launch(value),
    }
}

fn env(value: &Value) -> Env {
    value
        .as_object()
        .map(|map| {
            map.iter()
                .map(|(k, v)| (k.clone(), v.as_str().unwrap().to_owned()))
                .collect()
        })
        .unwrap_or_default()
}

fn text(json: &Json) -> String {
    format!("{}\n", json.pretty())
}

fn client(found: Option<(String, bool)>) -> Value {
    match found {
        Some((bin, guarded)) => serde_json::json!({ "bin": bin, "guarded": guarded }),
        None => Value::Null,
    }
}

fn words_value(words: Option<Vec<(String, bool)>>) -> Value {
    match words {
        Some(words) => Value::Array(
            words
                .into_iter()
                .map(|(text, quoted)| serde_json::json!({ "text": text, "quoted": quoted }))
                .collect(),
        ),
        None => Value::Null,
    }
}

fn fail_message(fail: Fail) -> String {
    match fail {
        Fail::Usage(message) | Fail::Call(CallError::Io(message)) => message,
        other => panic!("unexpected failure {other:?}"),
    }
}

/// the same normalization the golden script applies to messages an engine words its own way
fn normalize(message: &str) -> String {
    if message.contains("is not iterable") || message.contains("Spread syntax") {
        return "<not iterable>".into();
    }
    let message = message.replace("Cannot convert object to primitive value", "<no primitive>");
    let message = message.as_str();
    match (message.find("is not valid JSON ("), message.rfind(')')) {
        (Some(at), Some(end)) if end > at => format!(
            "{}is not valid JSON (<parse error>){}",
            &message[..at],
            &message[end + 1..]
        ),
        _ => message.to_owned(),
    }
}

#[test]
fn shell_quoting_and_words_match() {
    for case in goldens()["quote"].as_array().unwrap() {
        let word = case["word"].as_str().unwrap();
        let quoted = shell_quote(word);
        assert_eq!(quoted, case["quoted"].as_str().unwrap(), "{word:?}");
        assert_eq!(words_value(shell_words(&quoted)), case["words"], "{word:?}");
    }
    for case in goldens()["words"].as_array().unwrap() {
        let command = case["command"].as_str().unwrap();
        assert_eq!(
            words_value(shell_words(command)),
            case["words"],
            "{command:?}"
        );
    }
}

#[test]
fn hook_commands_argv_and_clients_match() {
    for case in goldens()["launches"].as_array().unwrap() {
        let launch = launch(&case["launch"]);
        let command = hook_command(
            &launch,
            &strs(&serde_json::json!(["hook", "claude", "--subagent"])),
        );
        assert_eq!(command, case["command"].as_str().unwrap());
        let argv = hook_argv(&launch, &strs(&serde_json::json!(["hook", "muse", "Stop"])));
        assert_eq!(argv, strs(&case["argv"]));
        assert_eq!(
            client(hook_client(&Json::str(command.as_str()))),
            case["client"]
        );
        let argv = Json::Arr(argv.iter().map(|w| Json::str(w.as_str())).collect());
        assert_eq!(client(hook_client(&argv)), case["argvClient"]);
        assert_eq!(launcher_prefixes(&launch), strs(&case["prefixes"]));
    }
}

#[test]
fn hook_files_match() {
    let g = goldens();
    for case in g["entries"].as_array().unwrap() {
        let harness = case["harness"].as_str().unwrap();
        assert_eq!(
            text(&hook_entries(harness, &options(&case["options"]))),
            case["text"].as_str().unwrap(),
            "{case}"
        );
    }
    for case in g["agy"].as_array().unwrap() {
        let set = agy_hook_set(
            case["blockStop"].as_bool().unwrap(),
            &launch(&case["launch"]),
        );
        assert_eq!(text(&set), case["text"].as_str().unwrap());
    }
    for case in g["muse"].as_array().unwrap() {
        assert_eq!(
            text(&muse_plugin(&options(&case["options"]))),
            case["text"].as_str().unwrap()
        );
    }
    for case in g["opencode"].as_array().unwrap() {
        let plugin = opencode_plugin(
            case["blockStop"].as_bool().unwrap(),
            &launch(&case["launch"]),
        );
        assert_eq!(plugin, case["text"].as_str().unwrap(), "{}", case["launch"]);
    }
}

#[test]
fn merges_keep_other_hooks_and_replace_ours() {
    let g = goldens();
    let handlers = strs(&g["handlers"]);
    for case in g["ours"].as_array().unwrap() {
        let prefixes = strs(&case["prefixes"]);
        let kept: Vec<bool> = handlers
            .iter()
            .map(|command| {
                let settings = json(&serde_json::json!({ "hooks": { "E": [{ "hooks": [{ "type": "command", "command": command }] }] } }));
                let merged = merge_hooks(&settings, &Json::Obj(Vec::new()), &prefixes).unwrap();
                merged.get("hooks").unwrap().get("E").is_some()
            })
            .collect();
        let want: Vec<bool> = case["kept"]
            .as_array()
            .unwrap()
            .iter()
            .map(|b| b.as_bool().unwrap())
            .collect();
        for ((command, got), want) in handlers.iter().zip(&kept).zip(&want) {
            assert_eq!(got, want, "{command:?} under {prefixes:?}");
        }
    }
    let entries = hook_entries("claude", &HookOptions::default());
    for case in g["merges"].as_array().unwrap() {
        let settings = Json::parse(case["text"].as_str().unwrap().as_bytes()).unwrap();
        let got = merge_hooks(&settings, &entries, &strs(&case["prefixes"]));
        match (&case["out"], got) {
            (Value::String(want), Ok(merged)) => {
                assert_eq!(&text(&merged), want, "{}", case["text"])
            }
            (Value::Null, Err(error)) => {
                assert_eq!(normalize(&error), case["error"].as_str().unwrap())
            }
            (want, got) => panic!("{}: want {want}, got {got:?}", case["text"]),
        }
    }
}

#[test]
fn setup_hook_content_matches() {
    for case in goldens()["contents"].as_array().unwrap() {
        let got = hook_content(
            case["kind"].as_str().unwrap(),
            case["existing"].as_str(),
            case["blockStop"].as_bool().unwrap(),
            &launch(&case["launch"]),
        );
        match (&case["out"], got) {
            (Value::String(want), Ok(content)) => assert_eq!(&content, want, "{case}"),
            (Value::Null, Err(_)) => assert_eq!(case["error"], true),
            (want, got) => panic!("{case}: want {want}, got {got:?}"),
        }
    }
}

#[test]
fn hooks_with_five_second_timeouts_are_ours_and_rewritten() {
    let launch = HookLaunch::default();
    for kind in ["claude", "codex"] {
        let earlier = format!(
            r#"{{"hooks":{{"UserPromptSubmit":[{{"hooks":[{{"type":"command","command":"swarm hook {kind}","timeout":5}}]}}],"PostToolUse":[{{"hooks":[{{"type":"command","command":"swarm hook {kind}","timeout":5,"async":true}},{{"type":"command","command":"swarm hook {kind} --subagent","timeout":5}}]}}]}}}}"#
        );
        let fresh = hook_content(kind, Some("{}"), false, &launch).unwrap();
        let rewritten = hook_content(kind, Some(&earlier), false, &launch).unwrap();
        assert_ne!(rewritten, earlier);
        assert_eq!(
            serde_json::from_str::<Value>(&rewritten).unwrap(),
            serde_json::from_str::<Value>(&fresh).unwrap(),
            "{kind}"
        );
        assert!(!rewritten.contains("\"timeout\": 5"), "{kind}");
        assert!(rewritten.contains("\"timeout\": 10"), "{kind}");
    }
}

struct Snapshot {
    files: BTreeMap<String, String>,
    modes: BTreeMap<String, u32>,
    links: BTreeMap<String, String>,
}

fn snapshot(root: &Path) -> Snapshot {
    fn walk(dir: &Path, rel: &str, into: &mut Snapshot) {
        let mut names: Vec<String> = std::fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        for name in names {
            if name == ".git" {
                continue;
            }
            let path = dir.join(&name);
            let at = if rel.is_empty() {
                name.clone()
            } else {
                format!("{rel}/{name}")
            };
            let meta = std::fs::symlink_metadata(&path).unwrap();
            if meta.file_type().is_symlink() {
                into.links.insert(
                    at,
                    std::fs::read_link(&path)
                        .unwrap()
                        .to_string_lossy()
                        .into_owned(),
                );
            } else if meta.is_dir() {
                walk(&path, &at, into);
            } else {
                into.files
                    .insert(at.clone(), std::fs::read_to_string(&path).unwrap());
                into.modes.insert(at, meta.permissions().mode() & 0o777);
            }
        }
    }
    let mut snap = Snapshot {
        files: BTreeMap::new(),
        modes: BTreeMap::new(),
        links: BTreeMap::new(),
    };
    walk(root, "", &mut snap);
    snap
}

fn scratch() -> std::path::PathBuf {
    let base = std::env::temp_dir().join(format!(
        "setup-goldens-{}-{}",
        std::process::id(),
        rand_suffix()
    ));
    std::fs::create_dir_all(&base).unwrap();
    base.canonicalize().unwrap()
}

fn rand_suffix() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(0);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

fn fixture_bytes(value: &Value, home: &str) -> Option<Vec<u8>> {
    match value {
        Value::Null => None,
        Value::String(text) => Some(text.replace("<root>", home).into_bytes()),
        _ => Some(serde_json::from_value(value.clone()).unwrap()),
    }
}

fn setup_env(home: &str) -> Env {
    Env::from([
        ("HOME".to_owned(), home.to_owned()),
        ("PATH".to_owned(), home.to_owned()),
        ("SCP_NATIVE".to_owned(), "0".to_owned()),
        ("SCP_ENGINE".to_owned(), "ts".to_owned()),
    ])
}

fn executable(home: &str, name: &str, script: &str) {
    let path = Path::new(home).join(name);
    std::fs::write(&path, script).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

fn agy_binaries(env: &Env, home: &str, installed: bool) {
    executable(home, "swarm", "#!/bin/sh\necho 'swarm mcp swarm hook'\n");
    if installed {
        executable(
            home,
            "agy",
            "#!/bin/sh\necho \"scp: $HOME/swarm mcp --harness agy\"\n",
        );
        let mcp = mcp_file("agy", env);
        std::fs::create_dir_all(Path::new(&mcp).parent().unwrap()).unwrap();
        let entry = serde_json::json!({
            "command": Path::new(home).join("swarm"),
            "args": ["mcp", "--harness", "agy"],
        });
        let config = serde_json::json!({"mcpServers": {"scp": entry}});
        std::fs::write(mcp, config.to_string()).unwrap();
        let hooks = hooks_target("agy", "user", env, home);
        let content = hook_content("agy", None, false, &HookLaunch::default()).unwrap();
        std::fs::write(hooks, content).unwrap();
    }
}

fn setup_command(
    env: &Env,
    home: &str,
    now_s: i64,
    name: &str,
    case: &Value,
    options: SetupOptions,
) {
    let stdout = std::cell::RefCell::new(String::new());
    let stderr = std::cell::RefCell::new(String::new());
    let capture = |stream: &std::cell::RefCell<String>, line: &str| {
        let mut text = stream.borrow_mut();
        text.push_str(&line.replace(home, "<root>"));
        text.push('\n');
    };
    let code = relay_setup_with_output(
        &options,
        env.clone(),
        home,
        now_s,
        &|line| capture(&stdout, line),
        &|line| capture(&stderr, line),
    );
    let mode = &case["mode"];
    assert_eq!(case["code"], code.unwrap(), "{name} {mode}");
    assert_eq!(case["stdout"], stdout.into_inner(), "{name} {mode}");
    assert_eq!(case["stderr"], stderr.into_inner(), "{name} {mode}");
}

#[test]
fn codex_trust_matches_on_write_plan_up_and_no_op_write() {
    let g = goldens();
    let now_s = g["now"].as_i64().unwrap() / 1000;
    for (name, enabled, linked) in [
        ("codexTrust", false, false),
        ("codexTrustEnabled", true, false),
        ("codexTrustLinked", true, true),
    ] {
        codex_trust_runs(name, enabled, linked, now_s, g[name].as_array().unwrap());
    }
}

fn codex_trust_runs(name: &str, enabled: bool, linked: bool, now_s: i64, cases: &[Value]) {
    let root = scratch();
    let home = root.to_str().unwrap();
    let env = setup_env(home);
    executable(home, "swarm", "#!/bin/sh\necho 'swarm mcp swarm hook'\n");
    executable(home, "codex", include_str!("fixtures/codex-trust.sh"));
    if linked {
        let target = root.join("dot/codex");
        std::fs::create_dir_all(&target).unwrap();
        std::os::unix::fs::symlink(target, root.join(".codex")).unwrap();
    } else {
        std::fs::create_dir(root.join(".codex")).unwrap();
    }
    std::fs::write(
        mcp_file("codex", &env),
        format!(
            "[features]\nhooks = {enabled}\n[mcp_servers.scp]\ncommand = \"{home}/swarm\"\n\
             args = [\"mcp\", \"--harness\", \"codex\"]\n"
        ),
    )
    .unwrap();
    for case in cases {
        let mode = if case["mode"] == "unsupported" {
            "unsupported\n"
        } else {
            "setup\n"
        };
        std::fs::write(root.join("mode"), mode).unwrap();
        let options = SetupOptions {
            harness: Some("codex".into()),
            write: case["mode"] != "plan",
            from_up: case["mode"] == "up",
            ..SetupOptions::default()
        };
        let calls = || std::fs::read_to_string(root.join("calls")).unwrap_or_default();
        let before = calls();
        setup_command(&env, home, now_s, name, case, options);
        if case["mode"] == "plan" {
            assert_eq!(calls(), before);
        } else if !enabled || case["mode"] == "up" {
            assert_eq!(calls(), format!("{before}mcp list\n"));
        } else {
            assert_eq!(calls(), format!("{before}mcp list\napp-server\n"));
        }
    }
    std::fs::remove_dir_all(root).unwrap();
}

fn agy_run(env: &Env, home: &str, now_s: i64, name: &Value, case: &Value) {
    let mode = match case["mode"].as_str().unwrap() {
        "write" => AgyRules::Write,
        "undo" => AgyRules::Undo,
        other => panic!("unknown mode {other}"),
    };
    let ctx = Ctx {
        env: env.clone().into(),
        cwd: home.to_owned(),
        now_s,
        found: Default::default(),
        added: read_manifest(env).unwrap(),
        wanted: vec!["agy"],
        block_stop: false,
        native: None,
        hook_launch: None,
    };
    let mut plan = Plan::default();
    plan_agy_rules(&mut plan, &ctx, mode);
    assert_eq!(case["problems"], plan.problems);
    let strip = |text: &str| text.replace(home, "<root>");
    let mut lines = Vec::new();
    for (_, line) in &plan.lines {
        match line {
            Line::Text(text) => lines.push(strip(text)),
            Line::Step(at) => {
                lines.extend(plan.steps[*at].plan.iter().map(|line| strip(line)));
            }
        }
    }
    assert_eq!(lines, strs(&case["lines"]), "{name} {}", case["mode"]);
    for step in plan.steps {
        (step.apply)().unwrap();
        if let Some(change) = step.manifest {
            write_manifest(env, now_s, &change).unwrap();
        }
    }
}

#[test]
fn agy_setup_plans_settings_and_manifests_match() {
    let g = goldens();
    let now_s = g["now"].as_i64().unwrap() / 1000;
    for spec in g["agySetup"].as_array().unwrap() {
        let root = scratch();
        let home = root.to_str().unwrap();
        let env = setup_env(home);
        let paths = [
            ("settings", agy_settings_file(&env)),
            ("manifest", manifest_file(&env)),
        ];
        for (key, path) in &paths {
            if let Some(bytes) = fixture_bytes(&spec["before"][*key], home) {
                std::fs::create_dir_all(Path::new(path).parent().unwrap()).unwrap();
                std::fs::write(path, bytes).unwrap();
            }
        }
        let runs = spec["runs"].as_array().unwrap();
        if runs.iter().any(|case| case.get("stdout").is_some()) {
            agy_binaries(&env, home, spec["installed"].as_bool() == Some(true));
        }
        for case in runs {
            if case.get("stdout").is_some() {
                let options = SetupOptions {
                    write: case["mode"] != "plan",
                    from_up: case["mode"] == "up",
                    ..SetupOptions::default()
                };
                setup_command(
                    &env,
                    home,
                    now_s,
                    spec["name"].as_str().unwrap(),
                    case,
                    options,
                );
            } else {
                agy_run(&env, home, now_s, &spec["name"], case);
            }
            for (key, path) in &paths {
                let got = Path::new(path)
                    .exists()
                    .then(|| std::fs::read(path).unwrap());
                assert_eq!(
                    got,
                    fixture_bytes(&case[*key], home),
                    "{} {} {key}",
                    spec["name"],
                    case["mode"]
                );
            }
        }
        std::fs::remove_dir_all(&root).unwrap();
    }
}

#[test]
fn codex_setup_plans_hooks_and_manifests_match() {
    let g = goldens();
    let now_s = g["now"].as_i64().unwrap() / 1000;
    for case in g["codexSetup"].as_array().unwrap() {
        let root = scratch();
        let home = root.to_str().unwrap();
        let env = setup_env(home);
        executable(home, "swarm", "#!/bin/sh\necho 'swarm mcp swarm hook'\n");
        executable(home, "codex", include_str!("fixtures/codex-trust.sh"));
        std::fs::write(root.join("mode"), "trusted-setup\n").unwrap();
        let mcp = mcp_file("codex", &env);
        std::fs::create_dir_all(Path::new(&mcp).parent().unwrap()).unwrap();
        std::fs::write(
            mcp,
            format!("[mcp_servers.scp]\ncommand = \"{home}/swarm\"\nargs = [\"mcp\", \"--harness\", \"codex\"]\n"),
        ).unwrap();
        let paths = [
            ("hooks", hooks_target("codex", "user", &env, home)),
            ("manifest", manifest_file(&env)),
        ];
        for (key, path) in &paths {
            if let Some(bytes) = fixture_bytes(&case["before"][*key], home) {
                std::fs::create_dir_all(Path::new(path).parent().unwrap()).unwrap();
                std::fs::write(path, bytes).unwrap();
            }
        }
        let options = SetupOptions {
            harness: Some("codex".into()),
            write: case["mode"] != "plan",
            undo: case["mode"] == "undo",
            ..SetupOptions::default()
        };
        setup_command(&env, home, now_s, "codex", case, options);
        for (key, path) in &paths {
            let got = Path::new(path)
                .exists()
                .then(|| std::fs::read(path).unwrap());
            assert_eq!(
                got,
                fixture_bytes(&case[*key], home),
                "{} {key}",
                case["mode"]
            );
        }
        std::fs::remove_dir_all(&root).unwrap();
    }
}

#[test]
fn install_lines_and_files_match_in_scratch_homes() {
    let g = goldens();
    let now_s = g["now"].as_i64().unwrap() / 1000;
    for spec in g["scenarios"].as_array().unwrap() {
        let name = spec["name"].as_str().unwrap();
        let root = scratch();
        let at = |rel: &str| root.join(rel);
        std::fs::create_dir_all(at("proj/.git")).unwrap();
        for dir in strs(&spec["dirs"]) {
            std::fs::create_dir_all(at(&dir)).unwrap();
        }
        for (rel, content) in spec["files"].as_object().into_iter().flatten() {
            std::fs::create_dir_all(at(rel).parent().unwrap()).unwrap();
            std::fs::write(at(rel), content.as_str().unwrap()).unwrap();
        }
        for (rel, mode) in spec["modes"].as_object().into_iter().flatten() {
            std::fs::set_permissions(
                at(rel),
                std::fs::Permissions::from_mode(mode.as_u64().unwrap() as u32),
            )
            .unwrap();
        }
        for (rel, to) in spec["links"].as_object().into_iter().flatten() {
            std::fs::create_dir_all(at(rel).parent().unwrap()).unwrap();
            std::os::unix::fs::symlink(to.as_str().unwrap(), at(rel)).unwrap();
        }
        let root_text = root.to_string_lossy().into_owned();
        let strip = |text: &str| text.replace(&root_text, "<root>");
        for case in spec["runs"].as_array().unwrap() {
            let run = &case["run"];
            let mut vars: Env = [
                ("HOME", root_text.clone()),
                ("CLAUDE_CONFIG_DIR", format!("{root_text}/.claude")),
                ("CODEX_HOME", format!("{root_text}/.codex")),
                ("XDG_CONFIG_HOME", format!("{root_text}/.config")),
            ]
            .into_iter()
            .map(|(k, v)| (k.to_owned(), v))
            .collect();
            for (key, value) in env(&run["env"]) {
                vars.insert(key, value.replace("<root>", &root_text));
            }
            let options = InstallOptions {
                harness: run["harness"].as_str().map(str::to_owned),
                scope: run["scope"].as_str().map(str::to_owned),
                write: run["write"].as_bool() == Some(true),
                block_stop: run["blockStop"].as_bool() == Some(true),
                push_wait: run["pushWait"].as_f64(),
            };
            let cwd = at(run["cwd"].as_str().unwrap_or("proj"))
                .to_string_lossy()
                .into_owned();
            let mut lines = Vec::new();
            let done = install_hooks(&options, &vars, &cwd, now_s, &mut |line| {
                lines.push(strip(&line))
            });
            let error = done
                .err()
                .map(|fail| strip(&normalize(&fail_message(fail))));
            assert_eq!(lines, strs(&case["lines"]), "{name}: {run}");
            assert_eq!(error.as_deref(), case["error"].as_str(), "{name}: {run}");
            let snap = snapshot(&root);
            let want_files: BTreeMap<String, String> = case["files"]
                .as_object()
                .unwrap()
                .iter()
                .map(|(k, v)| (k.clone(), v.as_str().unwrap().to_owned()))
                .collect();
            for (file, want) in &want_files {
                assert_eq!(snap.files.get(file), Some(want), "{name}: {run}: {file}");
            }
            assert_eq!(
                snap.files.keys().collect::<Vec<_>>(),
                want_files.keys().collect::<Vec<_>>(),
                "{name}: {run}"
            );
            let want_modes: BTreeMap<String, u32> = case["modes"]
                .as_object()
                .unwrap()
                .iter()
                .map(|(k, v)| (k.clone(), v.as_u64().unwrap() as u32))
                .collect();
            assert_eq!(snap.modes, want_modes, "{name}: {run}");
            let want_links: BTreeMap<String, String> = case["links"]
                .as_object()
                .unwrap()
                .iter()
                .map(|(k, v)| (k.clone(), v.as_str().unwrap().to_owned()))
                .collect();
            assert_eq!(snap.links, want_links, "{name}: {run}");
        }
        std::fs::remove_dir_all(&root).unwrap();
    }
}

#[test]
fn mcp_install_lines_match() {
    for case in goldens()["mcp"].as_array().unwrap() {
        let got = mcp_install(case["harness"].as_str(), case["name"].as_str());
        match got {
            Ok(lines) => {
                assert_eq!(lines, strs(&case["lines"]), "{case}");
                assert!(case["error"].is_null(), "{case}");
            }
            Err(fail) => assert_eq!(
                fail_message(fail),
                case["error"].as_str().unwrap(),
                "{case}"
            ),
        }
    }
}

fn parsed(value: &Value) -> Json {
    Json::parse(value.as_str().unwrap().as_bytes()).expect("json text")
}

fn mount_text(mount: &Mount) -> String {
    let vars = Json::Obj(
        mount
            .env
            .iter()
            .map(|(k, v)| (k.clone(), Json::str(v.as_str())))
            .collect(),
    );
    let argv = Json::Arr(mount.argv.iter().map(|w| Json::str(w.as_str())).collect());
    Json::object(vec![
        ("argv", argv),
        ("env", vars),
        ("native", Json::Bool(mount.native)),
    ])
    .compact()
}

fn mount(value: &Value) -> Mount {
    let value = parsed(value);
    Mount {
        argv: value
            .get("argv")
            .unwrap()
            .items()
            .iter()
            .map(|w| w.as_str().unwrap().to_owned())
            .collect(),
        env: value
            .get("env")
            .unwrap()
            .entries()
            .into_iter()
            .map(|(k, v)| (k.to_owned(), v.as_str().unwrap().to_owned()))
            .collect(),
        native: value.get("native") == Some(&Json::Bool(true)),
    }
}

#[test]
fn kimi_setup_matches_with_and_without_its_home() {
    for case in goldens()["kimiSetup"].as_array().unwrap() {
        let root = scratch();
        std::fs::create_dir(root.join(case["dir"].as_str().unwrap())).unwrap();
        if let Some(file) = case["file"].as_str() {
            std::fs::write(root.join(file), "").unwrap();
        }
        let root_text = root.to_string_lossy().into_owned();
        let mut vars = Env::from([("HOME".to_owned(), root_text.clone())]);
        if let Some(dir) = case["override"].as_str() {
            vars.insert(
                "KIMI_CODE_HOME".into(),
                if dir.is_empty() {
                    String::new()
                } else {
                    root.join(dir).to_string_lossy().into_owned()
                },
            );
        }
        let skip = setup_skip("kimi", &vars);
        let strip = |path: String| path.replace(&root_text, "<root>");
        let targets = if skip.is_some() {
            Value::Null
        } else {
            serde_json::json!({
                "mcp": strip(mcp_file("kimi", &vars)),
                "hooks": strip(hooks_target("kimi", "user", &vars, &root_text)),
            })
        };
        std::fs::remove_dir_all(root).unwrap();
        assert_eq!(skip.as_deref(), case["skip"].as_str(), "{case}");
        assert_eq!(targets, case["targets"], "{case}");
    }
}

#[test]
fn kimi_setup_write_and_undo_match() {
    let g = goldens();
    let now_s = g["now"].as_i64().unwrap() / 1000;
    for spec in g["kimiUndo"].as_array().unwrap() {
        let name = spec["name"].as_str().unwrap();
        let root = scratch();
        let home = root.to_str().unwrap();
        let env = setup_env(home);
        let dir = root.join(".kimi-code");
        let manifest = manifest_file(&env);
        std::fs::create_dir(&dir).unwrap();
        executable(home, "swarm", "#!/bin/sh\necho 'swarm mcp swarm hook'\n");
        executable(home, "kimi", "#!/bin/sh\n");
        for (file, text) in spec["before"].as_object().unwrap() {
            let path = dir.join(file);
            std::fs::write(&path, text.as_str().unwrap()).unwrap();
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o644)).unwrap();
        }
        for case in spec["runs"].as_array().unwrap() {
            let mode = &case["mode"];
            let edit = &spec["edit"];
            if mode == "undo" && !edit.is_null() {
                let file = dir.join(edit["file"].as_str().unwrap());
                let text = std::fs::read_to_string(&file).unwrap();
                let from = edit["from"].as_str().unwrap();
                let to = edit["to"].as_str().unwrap();
                std::fs::write(file, text.replacen(from, to, 1)).unwrap();
            }
            let options = SetupOptions {
                harness: case["harness"].as_str().map(str::to_owned),
                write: mode != "plan",
                undo: mode == "undo",
                from_up: mode == "up",
                ..SetupOptions::default()
            };
            setup_command(&env, home, now_s, name, case, options);
            let mut snap = snapshot(&dir);
            for text in snap.files.values_mut() {
                *text = text.replace(home, "<root>");
            }
            assert_eq!(
                serde_json::json!(snap.files),
                case["files"],
                "{name} {mode}"
            );
            assert_eq!(
                serde_json::json!(snap.modes),
                case["modes"],
                "{name} {mode}"
            );
            let got = Path::new(&manifest)
                .exists()
                .then(|| std::fs::read(&manifest).unwrap());
            assert_eq!(got, fixture_bytes(&case["manifest"], home), "{name} {mode}");
        }
        std::fs::remove_dir_all(root).unwrap();
    }
}

#[test]
fn mount_builders_match() {
    let g = goldens();
    let launch = strs(&serde_json::json!(["/usr/bin/node", "/x/cli.js"]));
    let words = strs(&serde_json::json!(["--harness", "claude", "--channels"]));
    for case in g["mounts"].as_array().unwrap() {
        let got = mount_with(case["bin"].as_str(), &launch, &words, &env(&case["env"]));
        assert_eq!(mount_text(&got), case["mount"].as_str().unwrap(), "{case}");
    }
    for case in g["vars"].as_array().unwrap() {
        let got = mount_vars(&parsed(&case["vars"]), &mount(&case["mount"]));
        assert_eq!(got.compact(), case["out"].as_str().unwrap(), "{case}");
    }
    for case in g["pins"].as_array().unwrap() {
        let got = pin_mode(&parsed(&case["vars"]), &env(&case["env"]));
        assert_eq!(got.compact(), case["out"].as_str().unwrap(), "{case}");
    }
}
