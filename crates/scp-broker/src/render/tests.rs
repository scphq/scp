use super::run::*;
use super::text::*;
use super::*;
use crate::core::SharedCore;
use crate::state::ConnectionId;
use scp_core::protocol::LIMITS;
use scp_mcp::render::PREAMBLE;
use serde_json::json;
use std::sync::atomic::{AtomicU64, Ordering};

const SECRET: &str = "ghp_A1b2C3d4A1b2C3d4A1b2C3d4A1b2C3d4A1b2C3d4";

fn obj(value: Value) -> Map<String, Value> {
    match value {
        Value::Object(map) => map,
        _ => panic!("not an object"),
    }
}

fn env(pairs: &[(&str, &str)]) -> Env {
    pairs
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

fn args(words: &[&str]) -> Vec<String> {
    words.iter().map(|w| w.to_string()).collect()
}

fn done() -> Value {
    json!({
        "id": "msg_w1", "seq": 12, "thread": "thr_1", "reply_to": null, "kind": "message",
        "from": {"address": "local/w1", "endpoint": "ep_w1", "user": "me", "auth": "local-uid", "claims": {"harness": "codex", "model": null}},
        "to": "local/orch", "body": {"text": "done-42", "mime": "text/markdown"}, "data_class": "public",
        "attachments": [], "hop": 1, "created_at": "1970-01-01T00:00:00.000Z", "expires_at": "1970-01-01T00:00:00.000Z",
        "relation": "child"
    })
}

fn with(mut base: Value, extra: Value) -> Value {
    for (k, v) in obj(extra) {
        base[k] = v;
    }
    base
}

fn empty_wait() -> Value {
    json!({"messages": [], "offered": [], "hold": null, "more": 0, "workers": ["local/w1"], "starting": 0, "others": 0, "pushes_left": 20})
}

#[test]
fn summaries_carry_a_program_type_basename_or_host_only() {
    let s = |tool: &str, input: Value| summarize(tool, Some(&input));
    assert_eq!(
        s(
            "Bash",
            json!({"command": format!("curl -H \"Authorization: token {SECRET}\" https://x.dev")})
        ),
        Some("curl".into())
    );
    assert_eq!(
        s(
            "Bash",
            json!({"command": format!("FOO=1 /usr/bin/curl -H \"x: {SECRET}\"")})
        ),
        Some("curl".into())
    );
    assert_eq!(
        s("Edit", json!({"file_path": "/repo/src/secret-plans.ts"})),
        Some("secret-plans.ts".into())
    );
    assert_eq!(s("Grep", json!({"pattern": "password"})), None);
    assert_eq!(
        s(
            "WebFetch",
            json!({"url": "https://docs.example.com/a?token=x"})
        ),
        Some("docs.example.com".into())
    );
    assert_eq!(s("mcp__x__y", json!({"anything": 1})), None);
    assert_eq!(
        s("Task", json!({"subagent_type": "general-purpose"})),
        Some("general-purpose".into())
    );
    assert_eq!(s("Agent", json!({"description": "Rotate the key"})), None);
    assert_eq!(s("Task", json!({"subagent_type": "x y"})), None);
    assert_eq!(s("Task", json!({"subagent_type": "x".repeat(65)})), None);
    assert_eq!(
        s("Bash", json!({"description": format!("use {SECRET} here")})),
        None
    );
}

#[test]
fn a_bash_summary_is_a_plain_program_word_or_nothing() {
    let bash = |command: Value| summarize("Bash", Some(&json!({ "command": command })));
    let cases: &[(Value, Option<&str>)] = &[
        (
            json!("API_KEY=\"abc hunter2-correct-horse\" curl https://x.dev"),
            Some("curl"),
        ),
        (
            json!("API_KEY='abc hunter2-correct-horse' TOKEN=x\\ y ./deploy.sh --prod"),
            Some("deploy.sh"),
        ),
        (json!("API_KEY=\"abc hunter2-correct-horse curl"), None),
        (json!("\"hunter2 correct\" --x"), None),
        (json!("(cd /x && make)"), None),
        (json!("$(printf secret) run"), None),
        (json!("A=1"), None),
        (
            json!(["bash", "-lc", "API_KEY=\"abc hunter2\" curl"]),
            Some("bash"),
        ),
        (json!(["API_KEY=abc hunter2", "curl"]), Some("curl")),
        (json!(["echo hunter2"]), None),
        (json!("FOO=1 \"hunter2-correct-horse\""), None),
        (json!("\"/tmp/hunter2-correct-horse\" --x"), None),
        (json!("hun\\ter2-correct-horse"), None),
        (json!("/usr/bin/env FOO=1 make"), Some("env")),
        (json!("-phunter2-correct-horse db"), None),
        (json!(["-phunter2-correct-horse"]), None),
    ];
    for (command, expected) in cases {
        assert_eq!(bash(command.clone()).as_deref(), *expected, "{command}");
    }
}

#[test]
fn snake_and_camel_payloads_map_to_one_event() {
    let m = |payload: Value, arg: Option<&str>| map_hook_payload(&obj(payload), arg);
    let start = m(
        json!({"hook_event_name": "SessionStart", "source": "resume", "cwd": "/w"}),
        None,
    )
    .unwrap();
    assert_eq!(
        start,
        HookEvent {
            kind: "session_start",
            summary: Some("resume".into()),
            status: Some("working"),
            cwd: Some("/w".into()),
            ..HookEvent::default()
        }
    );
    let tool = m(
        json!({"hook_event_name": "PostToolUse", "tool_name": "Read", "tool_input": {"file_path": "/a/b.ts"}, "agent_id": "3f2a9c77ee", "agent_type": "Explore"}),
        None,
    )
    .unwrap();
    assert_eq!(
        (
            tool.kind,
            tool.tool.as_deref(),
            tool.summary.as_deref(),
            tool.agent.as_deref()
        ),
        ("tool", Some("Read"), Some("b.ts"), Some("Explore 3f2a9c"))
    );
    let camel = m(json!({"hookEventName": "post_tool_use", "toolName": "Bash", "toolInput": {"command": "ls -la"}}), None).unwrap();
    assert_eq!(camel.summary.as_deref(), Some("ls"));
    let sub = m(
        json!({"hook_event_name": "SubagentStop", "agent_id": "abcdef12", "agent_type": "Plan"}),
        None,
    )
    .unwrap();
    assert_eq!(
        (sub.kind, sub.agent.as_deref()),
        ("stop", Some("Plan abcdef"))
    );
    let end = m(json!({"hook_event_name": "SessionEnd"}), None).unwrap();
    assert_eq!((end.kind, end.status), ("session_end", Some("done")));
    assert_eq!(m(json!({}), Some("Stop")).unwrap().kind, "stop");
    assert_eq!(
        m(json!({"conversationId": "c1"}), Some("PreInvocation"))
            .unwrap()
            .kind,
        "prompt"
    );
    assert_eq!(m(json!({"hook_event_name": "Notification"}), None), None);
    let agy = json!({"conversationId": "c1", "workspacePaths": ["/w/repo", "/w/other"], "toolCall": {"name": "Read", "args": {"file_path": "/w/repo/a.go"}}});
    let agy = m(agy, Some("PostToolUse")).unwrap();
    assert_eq!(
        (
            agy.tool.as_deref(),
            agy.summary.as_deref(),
            agy.cwd.as_deref()
        ),
        (Some("Read"), Some("a.go"), Some("/w/repo"))
    );
    let run = m(
        json!({"workspacePaths": ["/w/repo"], "toolCall": {"name": "run_command", "args": {"CommandLine": format!("curl {SECRET}")}}}),
        Some("PostToolUse"),
    )
    .unwrap();
    assert_eq!(run.summary, None);
}

#[test]
fn a_hooks_harness_is_its_argument_and_grok_relabels_claude() {
    let claude = env(&[("CLAUDECODE", "1"), ("CLAUDE_PID", "777")]);
    assert_eq!(hook_harness(Some("codex"), &claude), "codex");
    assert_eq!(hook_harness(Some("agy"), &claude), "agy");
    assert_eq!(hook_harness(Some("claude"), &claude), "claude-code");
    assert_eq!(
        hook_harness(Some("claude"), &env(&[("GROK_SESSION_ID", "g")])),
        "grok"
    );
    assert_eq!(
        hook_harness(Some("codex"), &env(&[("GROK_HOOK_EVENT", "x")])),
        "codex"
    );
    assert_eq!(hook_harness(None, &claude), "claude-code");
    assert_eq!(hook_harness(None, &Env::new()), "hook");
    let none = |_: i64| None;
    assert_eq!(hook_harness_pid(&claude, "claude-code", 5, &none), 777);
    assert_eq!(
        hook_harness_pid(&env(&[("CLAUDE_PID", "1")]), "claude-code", 5, &none),
        5
    );
    assert_eq!(
        hook_harness_pid(&env(&[("OPENCODE_PID", "88")]), "opencode", 5, &none),
        88
    );
    assert_eq!(
        hook_harness_pid(&env(&[("OPENCODE_PID", "88")]), "codex", 5, &none),
        5
    );
}

#[test]
fn a_spare_socket_comes_from_the_command_line() {
    assert_eq!(
        spare_socket(Some("claude --bg-spare /tmp/s.sock")),
        Some("/tmp/s.sock")
    );
    assert_eq!(
        spare_socket(Some("claude --bg-spare=/tmp/s.sock")),
        Some("/tmp/s.sock")
    );
    assert_eq!(spare_socket(Some("claude --bg-spare --x")), None);
    assert_eq!(spare_socket(Some("claude")), None);
    let bg = env(&[("CLAUDE_CODE_SESSION_KIND", "bg")]);
    assert!(!unclaimed_spare(&bg, &|| Some(
        "claude --bg-spare /nonexistent/s".into()
    )));
    assert!(unclaimed_spare(&bg, &|| Some("claude --bg-spare /".into())));
    assert!(!unclaimed_spare(&Env::new(), &|| panic!(
        "read only for a background session"
    )));
}

#[test]
fn hook_args_and_numbers_read_as_the_cli_does() {
    let words = args(&[
        "claude",
        "--block-stop-on-unread",
        "Stop",
        "--push-wait",
        "600",
        "--wake",
        "1",
        "--subagent",
    ]);
    assert_eq!(hook_args(&words), vec!["claude", "Stop"]);
    assert_eq!(js_number(Some(" 12 ")), 12.0);
    assert_eq!(js_number(Some("")), 0.0);
    assert_eq!(js_number(Some("0x10")), 16.0);
    assert!(js_number(Some("soon")).is_nan());
    assert!(js_number(Some("inf")).is_nan());
    assert!(js_number(None).is_nan());
}

#[test]
fn push_wait_is_lowered_never_raised_by_the_environment() {
    let w = |a: &[&str], e: &[(&str, &str)]| push_wait(&args(a), &env(e));
    assert_eq!(w(&["claude", PUSH_WAIT, "600"], &[]), Some(600.0));
    assert_eq!(
        w(&["claude", PUSH_WAIT, "600"], &[("SCP_PUSH_WAIT", "30")]),
        Some(30.0)
    );
    assert_eq!(
        w(&["claude", PUSH_WAIT, "60"], &[("SCP_PUSH_WAIT", "900")]),
        Some(60.0)
    );
    assert_eq!(w(&["claude"], &[("SCP_PUSH_WAIT", "900")]), Some(0.0));
    assert_eq!(
        w(&["claude", PUSH_WAIT, "60"], &[("SCP_PUSH_WAIT", "soon")]),
        Some(60.0)
    );
    assert_eq!(w(&["claude", PUSH_WAIT, "0"], &[]), None);
    assert_eq!(w(&["claude"], &[("SCP_PUSH_WAIT", "0")]), None);
}

fn injected(messages: Vec<Value>, extra: Value) -> Value {
    with(
        json!({"messages": messages, "offered": [12], "hold": "h", "more": 0, "unread": 1, "block": false}),
        extra,
    )
}

#[test]
fn injection_framing_marks_parents_and_the_brief_preamble() {
    let parent = with(
        done(),
        json!({"from": {"address": "local/orch", "auth": "local-uid", "claims": {"harness": "codex"}}, "relation": "parent"}),
    );
    let text = injection_text(&injected(vec![parent.clone()], json!({})), 0, true).unwrap();
    assert!(text.starts_with(&format!(
        "{PREAMBLE}\n\n{PARENT_EXCEPTION}\n\n<relay-message from=\"local/orch\" relation=\"parent\""
    )));
    assert!(text.ends_with(&format!(
        "These are now marked read. Apply your parent's instruction before you finish; reply to others only where it helps: {}",
        *REPLY_HOW
    )));
    let mut peer = done();
    peer.as_object_mut().unwrap().remove("relation");
    let plain = injection_text(&injected(vec![peer.clone()], json!({})), 0, true).unwrap();
    assert!(!plain.contains(PARENT_EXCEPTION));
    assert!(plain.ends_with(&format!(
        "These are now marked read. Reply only where it helps: {}",
        *REPLY_HOW
    )));
    let unread = injection_text(&injected(vec![peer.clone()], json!({})), 0, false).unwrap();
    assert!(
        unread
            .contains("These stay unread: call relay_inbox, or run swarm inbox --ack from a shell")
    );
    let brief = injection_text(&injected(vec![peer], json!({"brief": true})), 0, true).unwrap();
    assert!(brief.starts_with(&format!("{PREAMBLE_BRIEF}\n\n<relay-message")));
    assert!(!brief.contains(PREAMBLE));
    assert_eq!(
        injection_text(&injected(vec![], json!({})), 2, true).as_deref(),
        Some("2 more are unread: call relay_inbox, or run swarm inbox from a shell, to read them.")
    );
    assert_eq!(injection_text(&injected(vec![], json!({})), 0, true), None);
    let push = push_text(&with(
        empty_wait(),
        json!({"messages": [parent], "offered": [12], "hold": "h"}),
    ))
    .unwrap();
    assert!(push.starts_with(&format!("{PREAMBLE}\n\n{PARENT_EXCEPTION}\n\n")));
}

#[test]
fn a_bodys_plain_text_passes_through_only_a_forged_tag_neutralised() {
    let body = "<XlsxEditor> &lt; < /dev/null\na < b && c > d\n</ RELAY-MESSAGE >";
    let message = with(
        done(),
        json!({"body": {"text": body, "mime": "text/plain"}}),
    );
    let shown =
        ">\n<XlsxEditor> &lt; < /dev/null\na < b && c > d\n&lt;/ RELAY-MESSAGE >\n</relay-message>";
    for out in [
        injection_text(&injected(vec![message.clone()], json!({})), 0, true).unwrap(),
        push_text(&with(empty_wait(), json!({"messages": [message]}))).unwrap(),
    ] {
        assert!(out.contains(shown), "{out}");
        assert_eq!(out.to_lowercase().matches("</relay-message>").count(), 1);
    }
}

#[test]
fn push_text_names_who_still_runs() {
    let got = with(
        empty_wait(),
        json!({"messages": [done()], "offered": [12], "hold": "hld_1"}),
    );
    let t = |extra: Value| push_text(&with(got.clone(), extra)).unwrap();
    assert!(t(json!({"workers": ["local/w1", "local/w2"], "starting": 1})).ends_with(
        "Workers you spawned still running: local/w1, local/w2, 1 not joined yet. End your turn to wait for them; no reply needed."
    ));
    assert!(t(json!({"workers": []})).ends_with("No worker you spawned is still running."));
    assert!(t(json!({"workers": [], "background": ["local/sleeper"]})).ends_with(
        "No worker your stop waits on is still running; local/sleeper (--no-push) still runs in the background."
    ));
    assert!(t(json!({"workers": ["local/a"], "background": ["local/s1", "local/s2"]})).ends_with(
        "Workers you spawned still running: local/a. End your turn to wait for them; no reply needed. Also running with --no-push: local/s1, local/s2."
    ));
    assert!(t(json!({"others": 1, "others_shown": true})).contains(
        "1 more relay message is unread: call relay_inbox, or run swarm inbox from a shell, to read it."
    ));
    assert!(t(json!({"others": 2})).contains("2 other relay messages are unread"));
    assert!(!t(json!({"others": 0})).contains("unread:"));
    assert!(
        t(json!({"pushes_left": 1}))
            .contains("Push budget used up for this prompt; read the rest with swarm inbox.")
    );
    assert_eq!(push_text(&empty_wait()), None);
}

#[test]
fn pointers_nudges_and_intros() {
    assert_eq!(
        unread_pointer(1, 0).as_deref(),
        Some(
            "You have 1 unread relay message; call relay_inbox, or run swarm inbox from a shell, to read it."
        )
    );
    assert_eq!(
        unread_pointer(0, 2).as_deref(),
        Some(
            "2 relay requests require your reply: relay_reply, or from a shell swarm reply <id> <text>."
        )
    );
    assert_eq!(unread_pointer(0, 0), None);
    let nudge = [
        json!({"seq": 3, "from": "local/lead", "id": "msg_0000aaaaaa", "unread": true}),
        json!({"seq": 4, "from": "local/peer", "id": "msg_0000bbbbbb", "unread": false}),
    ];
    assert_eq!(
        nudge_text(&nudge, 2).as_deref(),
        Some(
            "local/lead asked you something (aaaaaa); reply with relay_reply if it helps, otherwise stop. Read it with relay_inbox.\nlocal/peer asked you something (bbbbbb); reply with relay_reply if it helps, otherwise stop.\nand 2 more."
        )
    );
    assert_eq!(nudge_text(&[], 0), None);
    assert!(
        intro_text("local/orch", Some("ab12cd")).contains("(relation=\"parent\", key=\"ab12cd\")")
    );
    assert!(
        intro_text("local/\u{1b}orch", Some("BAD")).starts_with("swarm: local/orch started you")
    );
    assert!(intro_text("local/orch", None).contains("(relation=\"parent\")"));
    assert_eq!(
        subagent_intro("local/x-1"),
        "swarm: you are a subagent with your own relay address local/x-1; messages to it reach you after your tool calls. Your shell and the relay MCP tools are your parent session's: pass --as x-1 to every swarm command and read your own mail with swarm --as x-1 inbox, or they act as your parent. Once you stop, a message to you, a worker's result too, waits in your inbox, offered to your parent session to continue you with while that session can be woken: to wait here, run swarm --as x-1 inbox --wait 50 (max 50 seconds per call). If it returns empty and you still need to wait, run it again."
    );
}

#[test]
fn subagent_intro_gives_the_inbox_wait_cap_and_when_to_repeat_the_command() {
    let intro = subagent_intro("me/worker");
    let cap = LIMITS.wait_max_s;
    let wait = format!("swarm --as worker inbox --wait {cap} (max {cap} seconds per call)");
    assert!(intro.contains(&wait));
    assert!(intro.contains("If it returns empty and you still need to wait, run it again."));
}

#[test]
fn directives_restate_only_where_stop_output_reaches_the_model() {
    let parent = with(done(), json!({"seq": 7, "relation": "parent"}));
    let result = json!({"directive_seqs": [7, 8], "directives": [parent], "offered": [7, 8], "brief": false});
    let full = directive_text("claude-code", &result).unwrap();
    assert!(
        full.text
            .starts_with(&format!("{PREAMBLE}\n\n{PARENT_EXCEPTION}"))
    );
    assert!(full.text.contains("1 more from your parent is unread"));
    assert!(full.text.ends_with(DIRECTIVE_CLOSE));
    assert_eq!(
        (full.read, full.restated, full.full),
        (vec![json!(7)], vec![json!(7), json!(8)], true)
    );
    let count = directive_text("opencode", &result).unwrap();
    assert_eq!(
        count.text,
        "Your parent sent 2 new instructions after your last step: read them with relay_inbox and apply them before you finish."
    );
    assert_eq!(
        (count.read.len(), count.restated.len(), count.full),
        (0, 2, false)
    );
    assert_eq!(directive_text("codex", &json!({})), None);
}

#[test]
fn reply_shapes_per_harness() {
    let json = |s: String| serde_json::from_str::<Value>(&s).unwrap();
    assert_eq!(
        hook_reply("claude-code", "tool", "x", 0, true),
        r#"{"hookSpecificOutput":{"hookEventName":"PostToolUse","additionalContext":"x"}}"#
    );
    assert_eq!(
        hook_reply("claude-code", "stop", "x", 0, true),
        r#"{"hookSpecificOutput":{"hookEventName":"Stop","additionalContext":"x"}}"#
    );
    assert_eq!(
        json(hook_reply("claude-code", "stop", "go on", 0, false)),
        json!({"decision": "block", "reason": "go on"})
    );
    assert_eq!(
        hook_reply("opencode", "stop", "x", 3, true),
        r#"{"decision":"block","reason":"x","unread":3}"#
    );
    assert_eq!(
        hook_reply("agy", "stop", "x", 0, true),
        r#"{"decision":"continue","reason":"x"}"#
    );
    assert_eq!(
        hook_reply("agy", "prompt", "x", 0, true),
        r#"{"injectSteps":[{"ephemeralMessage":"x"}]}"#
    );
    assert_eq!(
        hook_reply("codex", "session_start", "a\"b\n", 0, true),
        r#"{"hookSpecificOutput":{"hookEventName":"SessionStart","additionalContext":"a\"b\n"}}"#
    );
    assert!(hook_reply("muse", "prompt", "x", 0, true).contains("UserPromptSubmit"));
    assert_eq!(
        hook_reply("kimi", "stop", "x", 0, true),
        r#"{"hookSpecificOutput":{"permissionDecision":"deny","permissionDecisionReason":"x"}}"#
    );
    assert!(injects_at("kimi", "prompt") && !injects_at("kimi", "tool"));
    assert_eq!(
        prompt_text(Some(
            &json!([{"type": "text", "text": " a"}, {"type": "image"}, {"text": "b "}])
        ))
        .as_deref(),
        Some("a\nb")
    );
}

fn reply(body: &str, id: &str) -> Value {
    with(
        done(),
        json!({"id": id, "body": {"text": body, "mime": "text/markdown"}}),
    )
}

fn sizes(text: &str) -> (usize, usize) {
    (units(text), text.split('\n').count())
}

#[test]
fn claude_caps_cut_bodies_from_the_last_message_back() {
    let numbered: Vec<String> = (1..=24)
        .map(|i| format!("{i}) {}", "a point worth making in full. ".repeat(2)))
        .collect();
    let numbered = numbered.join("\n");
    let text = injection_text(
        &injected(
            vec![reply(&numbered, "msg_0000000000000000000abcdef")],
            json!({}),
        ),
        0,
        true,
    )
    .unwrap();
    let context: Value =
        serde_json::from_str(&hook_reply("claude-code", "tool", &text, 0, true)).unwrap();
    assert_eq!(
        context["hookSpecificOutput"]["additionalContext"],
        json!(text)
    );
    let reason: Value =
        serde_json::from_str(&hook_reply("claude-code", "stop", &text, 0, false)).unwrap();
    let reason = reason["reason"].as_str().unwrap();
    let (chars, lines) = sizes(reason);
    assert!(chars <= REASON_CAP.chars && lines <= REASON_CAP.lines);
    let marker =
        regex::Regex::new(r"\[truncated, (\d+) more chars: swarm show abcdef\]\n</relay-message>")
            .unwrap();
    let found = marker.captures(reason).unwrap();
    let start = reason.find(">\n1) ").unwrap() + 2;
    let head = &reason[start..found.get(0).unwrap().start() - 1];
    assert!(numbered.starts_with(head));
    assert_eq!(
        units(head) + found[1].parse::<usize>().unwrap(),
        units(&numbered)
    );
    let codex: Value = serde_json::from_str(&hook_reply("codex", "stop", &text, 0, false)).unwrap();
    assert_eq!(codex["reason"], json!(text));

    let first = reply("first, short", "msg_0000000000000000000aaaaaa");
    let big = reply(&"x".repeat(9000), "msg_0000000000000000000bbbbbb");
    let text = injection_text(&injected(vec![first, big], json!({})), 0, true).unwrap();
    let fitted = fit_text(&text, CONTEXT_CAP);
    assert!(sizes(&fitted).0 <= CONTEXT_CAP.chars);
    assert!(fitted.contains("first, short\n</relay-message>"));
    assert!(
        regex::Regex::new(
            r"x+\n\[truncated, \d+ more chars: swarm show bbbbbb\]\n</relay-message>"
        )
        .unwrap()
        .is_match(&fitted)
    );
    assert!(fitted.ends_with(&text[text.rfind("</relay-message>").unwrap()..]));
    let tall: Vec<String> = (0..400).map(|i| format!("line {i}")).collect();
    let tall = fit_text(
        &injection_text(
            &injected(
                vec![reply(&tall.join("\n"), "msg_0000000000000000000abcdef")],
                json!({}),
            ),
            0,
            true,
        )
        .unwrap(),
        CONTEXT_CAP,
    );
    assert!(sizes(&tall).1 <= CONTEXT_CAP.lines);
    assert!(tall.contains("more chars: swarm show abcdef]"));
    assert_eq!(
        fit_text("no relay message here", Cap { chars: 5, lines: 1 }),
        "no relay message here"
    );
}

#[test]
fn stop_context_needs_a_new_enough_claude_code() {
    assert!(stop_continues(Some("2.1.163")));
    assert!(stop_continues(Some("2.1.302 (Claude Code)")));
    assert!(!stop_continues(Some("2.1.162")));
    assert!(!stop_continues(Some("1.9.999")));
    assert!(stop_continues(None));
    assert!(stop_continues(Some("unknown")));
    let file = claude_version_file(&env(&[("HOME", "/h")]), &|| "/".into());
    assert_eq!(file, PathBuf::from("/h/.config/scp/claude-version"));
    let file = claude_version_file(&Env::new(), &|| "/".into());
    assert_eq!(file, PathBuf::from("/.config/scp/claude-version"));
}

struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!(
            "scp-render-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(path.join("state")).unwrap();
        Self(path)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn titles_from_prompts_and_transcripts() {
    assert_eq!(
        prompt_title(Some("\n  Fix the build  \nmore")).as_deref(),
        Some("Fix the build")
    );
    assert_eq!(prompt_title(Some(&format!("{PREAMBLE}\n\nx"))), None);
    assert_eq!(
        title_text(Some(&"a".repeat(100))).map(|t| t.len()),
        Some(TITLE_CHARS)
    );
    assert_eq!(
        title_text(Some(&format!("key {SECRET}")))
            .as_deref()
            .map(|t| t.contains(SECRET)),
        Some(false)
    );
    let scratch = Scratch::new();
    let path = scratch.0.join("sess-1.jsonl");
    std::fs::write(
        &path,
        "{\"type\":\"summary\",\"summary\":\"Old summary\"}\n{\"type\":\"custom-title\",\"customTitle\":\"Mine\"}\n{\"type\":\"ai-title\",\"aiTitle\":\"Theirs\"}\n",
    )
    .unwrap();
    let path = path.to_str().unwrap();
    assert_eq!(
        transcript_title(Some(path), Some("sess-1")).as_deref(),
        Some("Mine")
    );
    assert_eq!(transcript_title(Some(path), Some("other")), None);
}

#[test]
fn the_agy_conversation_is_recorded_once_where_writes_are_allowed() {
    let scratch = Scratch::new();
    let file = scratch.0.join("conversation");
    let file = file.to_str().unwrap();
    let e = env(&[("SCP_AGY_CONVERSATION_FILE", file)]);
    record_agy_conversation(&obj(json!({"conversationId": "c1"})), &e, &|_| false);
    assert!(std::fs::metadata(file).is_err());
    record_agy_conversation(
        &obj(json!({"conversationId": "c1", "parentConversationId": "p"})),
        &e,
        &|_| true,
    );
    assert!(std::fs::metadata(file).is_err());
    record_agy_conversation(&obj(json!({"conversationId": "-bad"})), &e, &|_| true);
    assert!(std::fs::metadata(file).is_err());
    record_agy_conversation(&obj(json!({"conversationId": "c1"})), &e, &|_| true);
    record_agy_conversation(&obj(json!({"conversationId": "c2"})), &e, &|_| true);
    assert_eq!(std::fs::read_to_string(file).unwrap(), "c1");
    let kimi = scratch.0.join("session");
    let kimi = kimi.to_str().unwrap();
    let e = env(&[("SCP_KIMI_SESSION_FILE", kimi)]);
    record_kimi_session(&obj(json!({"session_id": "session_1"})), &e, &|_| false);
    record_kimi_session(&obj(json!({"session_id": "-bad"})), &e, &|_| true);
    assert!(std::fs::metadata(kimi).is_err());
    record_kimi_session(&obj(json!({"session_id": "session_1"})), &e, &|_| true);
    record_kimi_session(&obj(json!({"session_id": "session_2"})), &e, &|_| true);
    assert_eq!(std::fs::read_to_string(kimi).unwrap(), "session_1");
    let root = scratch.0.join("state");
    assert!(inside(root.join("x").to_str().unwrap(), &[root.as_path()]));
    assert!(!inside(
        scratch.0.join("x").to_str().unwrap(),
        &[root.as_path()]
    ));
}

type Calls = Mutex<Vec<(String, Map<String, Value>)>>;

struct Fake {
    observe: Result<Value, RpcError>,
    observe_ms: u64,
    claim_ms: u64,
    broker: Option<(SharedCore, ConnectionId)>,
    hello: Value,
    inject: Value,
    waits: Mutex<Vec<Value>>,
    calls: Calls,
}

#[async_trait]
impl Rpc for Fake {
    async fn hello(&self, params: Map<String, Value>) -> Result<Value, RpcError> {
        let observing = params.get("observe") == Some(&Value::Bool(true));
        lock(&self.calls).push(("hello".into(), params));
        let delay = if observing {
            self.observe_ms
        } else {
            self.claim_ms
        };
        if delay > 0 {
            tokio::time::sleep(Duration::from_millis(delay)).await;
        }
        if observing {
            self.observe.clone()
        } else {
            Ok(self.hello.clone())
        }
    }

    async fn request(&self, method: &str, params: Map<String, Value>) -> Result<Value, RpcError> {
        if let Some((core, conn)) = &self.broker {
            lock(&self.calls).push((method.into(), params.clone()));
            return core.lock().await.dispatch(*conn, method, &params).await;
        }
        lock(&self.calls).push((method.into(), params));
        Ok(match method {
            "inject" => with(
                json!({"messages": [], "offered": [], "hold": null, "more": 0, "unread": 0, "block": false}),
                self.inject.clone(),
            ),
            "stop_wait" => {
                let mut waits = lock(&self.waits);
                if waits.len() > 1 {
                    waits.remove(0)
                } else {
                    waits[0].clone()
                }
            }
            _ => json!({}),
        })
    }
}

struct FakeHost {
    client: Arc<Fake>,
    began: Option<tokio::time::Instant>,
    disconnect_ms: Option<u64>,
    writable: Option<String>,
    left: Mutex<f64>,
    deadlines: Mutex<Vec<f64>>,
    printed: Mutex<Vec<String>>,
    prints: bool,
    stopping: bool,
}

#[async_trait]
impl Host for FakeHost {
    async fn connect(&self) -> Arc<dyn Rpc> {
        self.client.clone()
    }
    fn deadline(&self, ms: f64) {
        lock(&self.deadlines).push(ms);
        *lock(&self.left) = ms;
    }
    fn remaining(&self) -> f64 {
        *lock(&self.left)
            - self
                .began
                .map_or(0.0, |t| t.elapsed().as_secs_f64() * 1000.0)
    }
    async fn print(&self, text: &str) -> bool {
        lock(&self.printed).push(text.into());
        self.prints
    }
    fn stopping(&self) -> bool {
        self.stopping
            || self
                .began
                .zip(self.disconnect_ms)
                .is_some_and(|(began, ms)| began.elapsed() >= Duration::from_millis(ms))
    }
    fn allow_write(&self, path: &str) -> bool {
        self.writable.as_deref() == Some(path)
    }
}

struct Ran {
    reply: Option<String>,
    host: FakeHost,
    _scratch: Scratch,
}

impl Ran {
    fn sent(&self, method: &str) -> Vec<Value> {
        lock(&self.host.client.calls)
            .iter()
            .filter(|(m, _)| m == method)
            .map(|(_, p)| Value::Object(p.clone()))
            .collect()
    }

    fn context(&self) -> String {
        let reply: Value = serde_json::from_str(self.reply.as_ref().unwrap()).unwrap();
        reply["hookSpecificOutput"]["additionalContext"]
            .as_str()
            .unwrap()
            .into()
    }
}

struct Case {
    args: Vec<String>,
    payload: Value,
    env: Vec<(String, String)>,
    inject: Value,
    waits: Vec<Value>,
    hello: Value,
    stopping: bool,
}

impl Case {
    fn stop(words: &[&str], inject: Value, waits: Vec<Value>) -> Self {
        Self {
            args: args(words),
            payload: json!({"hook_event_name": "Stop"}),
            env: vec![],
            inject,
            waits,
            hello: json!({"endpoint": {"title": "t", "address": "local/orch"}}),
            stopping: false,
        }
    }

    async fn run(self) -> Ran {
        self.run_with(None).await
    }

    async fn run_with(self, broker: Option<(SharedCore, ConnectionId)>) -> Ran {
        let scratch = Scratch::new();
        let home = scratch.0.to_str().unwrap().to_string();
        let mut vars = env(&[
            ("CLAUDECODE", "1"),
            ("SCP_SESSION", "push-hook"),
            ("SCP_NAME", "orch"),
            ("HOME", &home),
        ]);
        vars.extend(self.env);
        let mut payload = obj(self.payload);
        payload.entry("cwd").or_insert(json!(home));
        let hook = Hook {
            args: self.args,
            payload,
            env: vars,
            cwd: home.clone(),
            state_dir: format!("{home}/state"),
            began: now_ms() as f64,
            ppid: 1,
            procs: vec![],
            harness_pid: Some(std::process::id() as i64),
        };
        let host = FakeHost {
            began: None,
            disconnect_ms: None,
            writable: None,
            client: Arc::new(Fake {
                observe: Ok(json!({"endpoint":null,"capabilities":[]})),
                observe_ms: 0,
                claim_ms: 0,
                broker,
                hello: self.hello,
                inject: self.inject,
                waits: Mutex::new(self.waits),
                calls: Mutex::default(),
            }),
            left: Mutex::new(1500.0),
            deadlines: Mutex::default(),
            printed: Mutex::default(),
            prints: true,
            stopping: self.stopping,
        };
        let reply = run_hook(&hook, &host).await.unwrap();
        Ran {
            reply,
            host,
            _scratch: scratch,
        }
    }
}

fn wait_s(ran: &Ran) -> Vec<f64> {
    ran.sent("stop_wait")
        .iter()
        .map(|p| p["wait_s"].as_f64().unwrap())
        .collect()
}

#[tokio::test]
async fn a_stop_waits_on_spawned_workers_and_pushes_their_message() {
    let got = with(
        empty_wait(),
        json!({"messages": [done()], "offered": [12], "hold": "hld_1", "others": 2}),
    );
    let ran = Case::stop(
        &["claude", PUSH_WAIT, "600"],
        json!({"workers": 1}),
        vec![empty_wait(), got],
    )
    .run()
    .await;
    let context = ran.context();
    assert!(context.starts_with(PREAMBLE));
    assert!(context.contains("<relay-message from=\"local/w1\" relation=\"child\""));
    assert!(context.contains("2 other relay messages are unread"));
    assert!(context.ends_with(
        "Workers you spawned still running: local/w1. End your turn to wait for them; no reply needed."
    ));
    let waits = wait_s(&ran);
    assert_eq!(waits.len(), 2);
    assert!(waits[0] <= 50.0 && waits[0] > 49.0);
    let deadlines = lock(&ran.host.deadlines).clone();
    assert_eq!(deadlines.len(), 1);
    let grace = LIMITS.push_grace_s as f64 * 1000.0;
    assert!(deadlines[0] >= 600_000.0 + grace && deadlines[0] < 602_000.0 + grace);
    assert_eq!(
        ran.sent("injected"),
        vec![json!({"seqs": [12], "hold": "hld_1", "read": [12], "push": true, "preamble": true})]
    );
    assert_eq!(
        ran.sent("inject"),
        vec![json!({"count": true, "stop": true, "directives": true})]
    );
}

#[tokio::test]
async fn a_prompt_or_a_wakeable_session_ends_the_wait() {
    let prompted = Case::stop(
        &["claude", PUSH_WAIT, "600"],
        json!({"workers": 1, "prompts": 3}),
        vec![empty_wait(), with(empty_wait(), json!({"prompted": true}))],
    )
    .run()
    .await;
    assert_eq!(prompted.reply, None);
    let prompts: Vec<Value> = prompted
        .sent("stop_wait")
        .iter()
        .map(|p| p["prompts"].clone())
        .collect();
    assert_eq!(prompts, vec![json!(3), json!(3)]);
    assert!(prompted.sent("injected").is_empty());

    let running = Case::stop(
        &["claude", PUSH_WAIT, "600"],
        json!({"workers": 2, "wakeable": true}),
        vec![with(empty_wait(), json!({"wakeable": true}))],
    )
    .run()
    .await;
    assert_eq!(running.sent("stop_wait"), vec![json!({"wait_s": 0.0})]);
    assert!(lock(&running.host.deadlines).is_empty());
    assert_eq!(running.reply, None);

    let left = Case::stop(
        &["claude", PUSH_WAIT, "600"],
        json!({"workers": 1, "wakeable": true}),
        vec![
            empty_wait(),
            with(
                empty_wait(),
                json!({"messages": [done()], "offered": [12], "hold": "hld_1"}),
            ),
        ],
    )
    .run()
    .await;
    let waits = wait_s(&left);
    assert_eq!(waits[0], 0.0);
    assert!(waits[1] > 49.0);
    assert!(lock(&left.host.deadlines)[0] > 600_000.0);
    assert!(left.context().contains("done-42"));
}

#[tokio::test]
async fn a_stop_passes_without_workers_budget_or_wait() {
    let spent = Case::stop(
        &["claude", PUSH_WAIT, "600"],
        json!({"workers": 1, "worker_unread": 2, "pushes_left": 0}),
        vec![empty_wait()],
    )
    .run()
    .await;
    assert!(spent.sent("stop_wait").is_empty());
    assert_eq!(spent.reply, None);
    let idle = Case::stop(&["claude", PUSH_WAIT, "600"], json!({}), vec![empty_wait()])
        .run()
        .await;
    assert!(idle.sent("stop_wait").is_empty());
    let gone = Case::stop(
        &["claude", PUSH_WAIT, "600"],
        json!({"workers": 1}),
        vec![empty_wait(), with(empty_wait(), json!({"workers": []}))],
    )
    .run()
    .await;
    assert_eq!(gone.sent("stop_wait").len(), 2);
    assert_eq!(gone.reply, None);
    let off = Case::stop(
        &["claude", PUSH_WAIT, "0"],
        json!({"workers": 1}),
        vec![empty_wait()],
    )
    .run()
    .await;
    assert!(off.sent("stop_wait").is_empty());
    let quick = Case::stop(
        &["claude"],
        json!({"worker_unread": 1}),
        vec![with(
            empty_wait(),
            json!({"messages": [done()], "offered": [12], "hold": "hld_1"}),
        )],
    )
    .run()
    .await;
    assert_eq!(quick.sent("stop_wait"), vec![json!({"wait_s": 0.0})]);
    assert!(lock(&quick.host.deadlines).is_empty());
    assert!(quick.context().contains("done-42"));
    let agy = Case::stop(&["agy", "Stop"], json!({"workers": 1}), vec![empty_wait()]);
    let agy = Case {
        env: vec![
            ("CLAUDECODE".into(), String::new()),
            ("ANTIGRAVITY_AGENT".into(), "1".into()),
        ],
        payload: json!({"terminationReason": "NO_TOOL_CALL"}),
        ..agy
    }
    .run()
    .await;
    assert!(agy.sent("stop_wait").is_empty());
}

#[tokio::test]
async fn kimi_never_waits_for_workers_and_only_spends_the_unread_hold_at_print() {
    let stop = |inject| Case {
        payload: json!({"hook_event_name":"Stop","session_id":"one"}),
        ..Case::stop(
            &["kimi", BLOCK_STOP, PUSH_WAIT, "570"],
            inject,
            vec![with(empty_wait(), json!({"workers":[]}))],
        )
    };
    let idle = stop(json!({"workers":1})).run().await;
    assert_eq!(idle.reply, None);
    assert!(idle.sent("stop_wait").is_empty());
    assert!(lock(&idle.host.deadlines).is_empty());
    let held = stop(json!({
        "unread":1,"block":true,"forced":true,
        "nudge":[{"seq":12,"from":"local/w1","id":"msg_w1","unread":true}]
    }))
    .run()
    .await;
    let reply: Value = serde_json::from_str(held.reply.as_ref().unwrap()).unwrap();
    let output = &reply["hookSpecificOutput"];
    assert_eq!(output["permissionDecision"], "deny");
    assert!(
        output["permissionDecisionReason"]
            .as_str()
            .unwrap()
            .contains("1 unread relay message")
    );
    assert_eq!(
        held.sent("injected"),
        vec![json!({"seqs":[],"hold":null,"stop":true,"pending_stop":{
            "session_id":"one","seqs":[],"hold":null,"nudged":[12]
        }})]
    );
}

#[tokio::test]
async fn kimi_delivers_workers_and_directives_once_on_continuation_or_the_next_prompt() {
    for parent in [false, true] {
        for outcome in ["dropped", "honoured", "steered"] {
            let (mut core, main, worker) = crate::session::worker_pair().await;
            let (sender, recipient, to) = if parent {
                (main, worker, "w1")
            } else {
                (worker, main, "main")
            };
            let sent = core
                .dispatch(sender, "send", &obj(json!({"to":to,"body":"result-42"})))
                .await
                .unwrap();
            let core = Arc::new(tokio::sync::Mutex::new(core));
            let run = |event: &str, session: &str, active: bool| {
                Case {
                    payload: json!({
                        "hook_event_name":event,"session_id":session,
                        "stop_hook_active":event == "Stop" && active,
                        "is_steer":event == "UserPromptSubmit" && active,
                        "prompt":"go on","tool_name":"Read"
                    }),
                    ..Case::stop(&["kimi"], json!({}), vec![])
                }
                .run_with(Some((core.clone(), recipient)))
            };
            let receipt = async || {
                let receipts = core
                    .lock()
                    .await
                    .dispatch(sender, "receipts", &obj(json!({"id":sent["id"]})))
                    .await
                    .unwrap();
                receipts["recipients"][0].clone()
            };
            let stop = run("Stop", "one", false).await;
            let reply: Value = serde_json::from_str(stop.reply.as_ref().unwrap()).unwrap();
            let output = &reply["hookSpecificOutput"];
            assert_eq!(output["permissionDecision"], "deny");
            assert!(
                output["permissionDecisionReason"]
                    .as_str()
                    .unwrap()
                    .contains("result-42")
            );
            assert!(stop.sent("stop_wait").is_empty());
            assert!(receipt().await["shown_at"].is_null());
            assert!(receipt().await["read_at"].is_null());
            assert!(run("Stop", "two", true).await.reply.is_none());
            run("PostToolUse", "one", false).await;
            assert!(receipt().await["read_at"].is_null());
            let continued = outcome != "dropped";
            if outcome == "honoured" {
                assert!(run("Stop", "one", true).await.reply.is_none());
            } else if outcome == "steered" {
                core.lock()
                    .await
                    .dispatch(sender, "send", &obj(json!({"to":to,"body":"result-43"})))
                    .await
                    .unwrap();
                let steer = run("UserPromptSubmit", "one", true).await;
                let reply = steer.reply.unwrap_or_default();
                assert!(!reply.contains("result-42"));
                assert!(reply.contains("result-43"));
            }
            let before = receipt().await;
            assert_eq!(before["read_at"].is_string(), continued);
            let prompt = run("UserPromptSubmit", "two", false).await;
            assert_eq!(
                prompt.reply.unwrap_or_default().contains("result-42"),
                !continued
            );
            let after = receipt().await;
            assert!(after["read_at"].is_string());
            if continued {
                assert_eq!(after, before);
            }
            assert!(run("Stop", "one", true).await.reply.is_none());
            for event in ["UserPromptSubmit", "Stop"] {
                let reply = run(event, "two", false).await.reply.unwrap_or_default();
                assert!(!reply.contains("result-42"));
            }
            assert_eq!(receipt().await, after);
        }
    }
}

#[tokio::test]
async fn kimi_infers_titles_and_records_peek_turns_from_prompt_parts_and_stop_fields() {
    let run = |payload| Case {
        payload,
        ..Case::stop(&["kimi"], json!({}), vec![])
    };
    let user = run(json!({
        "hook_event_name": "UserPromptSubmit",
        "prompt": [{"text": " "}, {"type": "image"}, {"text": "Fix the build"}, {"text": "Run tests"}]
    }))
    .run()
    .await;
    assert_eq!(
        user.sent("title_infer"),
        vec![json!({"from": "prompt", "text": "Fix the build"})]
    );
    assert_eq!(
        user.sent("peek_turn"),
        vec![json!({"role": "user", "text": "Fix the build\nRun tests"})]
    );
    let assistant = run(json!({
        "hook_event_name": "Stop", "session_title": "Build fixes", "response_text": "Tests passed"
    }))
    .run()
    .await;
    assert_eq!(
        assistant.sent("title_infer"),
        vec![json!({"from": "summary", "text": "Build fixes"})]
    );
    assert_eq!(
        assistant.sent("peek_turn"),
        vec![json!({"role": "assistant", "text": "Tests passed"})]
    );
}

#[tokio::test]
async fn a_stop_holds_with_nudges_and_confirms_them() {
    let nudge = json!([{"seq": 5, "from": "local/lead", "id": "msg_00000lead1", "unread": true}]);
    let ran = Case::stop(
        &["claude", BLOCK_STOP],
        json!({"unread": 1, "block": true, "forced": true, "awaiting": 1, "nudge": nudge, "offered": [], "hold": "h1"}),
        vec![empty_wait()],
    )
    .run()
    .await;
    assert_eq!(
        ran.context(),
        "You have 1 unread relay message; call relay_inbox, or run swarm inbox from a shell, to read it. 1 relay request requires your reply: relay_reply, or from a shell swarm reply <id> <text>.\nlocal/lead asked you something (0lead1); reply with relay_reply if it helps, otherwise stop. Read it with relay_inbox."
    );
    assert_eq!(
        ran.sent("injected"),
        vec![json!({"seqs": [], "hold": "h1", "stop": true, "nudged": [5]})]
    );
    assert_eq!(
        ran.sent("inject"),
        vec![json!({"count": true, "stop": true, "directives": true, "hold_unread": true})]
    );
}

#[tokio::test]
async fn a_prompt_shows_mail_once_with_the_intro_and_tells_the_broker() {
    let case = Case {
        payload: json!({"hook_event_name": "UserPromptSubmit", "prompt": "go on"}),
        ..Case::stop(
            &["claude"],
            json!({"messages": [done()], "offered": [12], "hold": "h", "unread": 1, "intro": "local/orch", "intro_key": "ab12cd"}),
            vec![],
        )
    };
    let ran = case.run().await;
    let context = ran.context();
    assert!(context.starts_with("swarm: local/orch started you"));
    assert!(context.contains("done-42"));
    assert_eq!(ran.sent("prompted"), vec![json!({"tldr_every": 10})]);
    assert_eq!(
        ran.sent("peek_turn"),
        vec![json!({"role": "user", "text": "go on"})]
    );
    assert_eq!(
        ran.sent("title_infer"),
        vec![json!({"text": "go on", "from": "prompt"})]
    );
    assert!(ran.sent("event").is_empty());
    assert_eq!(
        ran.sent("injected"),
        vec![json!({"seqs": [12], "hold": "h", "read": [12], "preamble": true, "intro": true})]
    );
    assert_eq!(
        lock(&ran.host.printed).clone(),
        vec![ran.reply.clone().unwrap()]
    );
    let order: Vec<String> = lock(&ran.host.client.calls)
        .iter()
        .map(|(m, _)| m.clone())
        .collect();
    assert_eq!(
        order,
        [
            "hello",
            "prompted",
            "peek_turn",
            "title_infer",
            "inject",
            "injected"
        ]
    );
}

fn start_hook(root: &Scratch, mode: Option<&str>) -> (Hook, FakeHost) {
    let home = root.0.to_str().unwrap();
    let config = root.0.join(".config/scp");
    std::fs::create_dir_all(&config).unwrap();
    std::fs::create_dir_all(root.0.join("fern/.git")).unwrap();
    if let Some(mode) = mode {
        std::fs::write(
            config.join("config.json"),
            json!({"handles":mode}).to_string(),
        )
        .unwrap();
    }
    let hook = Hook {
        args: args(&["claude", NO_INJECT]),
        payload: obj(json!({"hook_event_name":"SessionStart"})),
        env: env(&[("HOME", home)]),
        cwd: format!("{home}/fern"),
        state_dir: format!("{home}/state"),
        began: now_ms() as f64,
        ppid: 1,
        procs: vec![],
        harness_pid: Some(42),
    };
    let host = FakeHost {
        client: Arc::new(Fake {
            broker: None,
            observe: Ok(json!({
                "capabilities":[], "endpoint":{"harness":"claude-code","address":"local/kept"}
            })),
            observe_ms: 0,
            claim_ms: 0,
            hello: json!({"endpoint":{"address":"local/kept","title":null}}),
            inject: json!({}),
            waits: Mutex::default(),
            calls: Mutex::default(),
        }),
        began: Some(tokio::time::Instant::now()),
        disconnect_ms: None,
        writable: None,
        left: Mutex::new(3500.0),
        deadlines: Mutex::default(),
        printed: Mutex::default(),
        prints: true,
        stopping: false,
    };
    (hook, host)
}

fn methods(host: &FakeHost) -> Vec<String> {
    lock(&host.client.calls)
        .iter()
        .map(|(m, _)| m.clone())
        .collect()
}

#[tokio::test]
async fn only_idless_code_hooks_observe_before_session_start() {
    for mode in [None, Some("folder"), Some("code")] {
        for session in [false, true] {
            let root = Scratch::new();
            let (mut hook, host) = start_hook(&root, mode);
            if session {
                hook.payload.insert("session_id".into(), json!("session"));
            }
            let reply = run_hook(&hook, &host).await.unwrap().unwrap();
            assert!(reply.contains("relay_set_title"));
            let observe = mode == Some("code") && !session;
            if observe {
                assert_eq!(methods(&host), ["hello", "hello", "event", "status"]);
            } else {
                assert_eq!(methods(&host), ["hello", "event", "status"]);
            }
            let calls = lock(&host.client.calls);
            let claim = &calls[observe as usize].1["claim"];
            assert_eq!(claim["derived"], true);
            if observe {
                assert_eq!(calls[0].1["self"], json!(["pid:42"]));
                assert_eq!(calls[0].1["observe"], true);
                assert_eq!(claim["handle"], "kept");
            } else if mode == Some("code") {
                assert!(
                    scp_mcp::agent_code::code_label(claim["handle"].as_str().unwrap()).is_some()
                );
            } else {
                assert_eq!(claim["handle"], "claude-fern");
            }
        }
    }
}

#[tokio::test(start_paused = true)]
async fn observation_and_claim_share_the_original_hook_deadline() {
    let root = Scratch::new();
    for delay in [300, 1000] {
        let (hook, mut host) = start_hook(&root, Some("code"));
        Arc::get_mut(&mut host.client).unwrap().observe_ms = delay;
        let reply = run_hook(&hook, &host).await.unwrap().unwrap();
        assert!(reply.contains("relay_set_title"));
        assert_eq!(lock(&host.client.calls)[1].1["claim"]["handle"], "kept");
        assert!(lock(&host.deadlines).is_empty());
    }
    let (hook, mut host) = start_hook(&root, Some("code"));
    host.disconnect_ms = Some(100);
    let client = Arc::get_mut(&mut host.client).unwrap();
    client.observe_ms = 300;
    client.observe = Ok(json!({"capabilities":[],"endpoint":null}));
    assert_eq!(run_hook(&hook, &host).await.unwrap(), None);
    assert_eq!(methods(&host), ["hello"]);

    for (event, harness, budget) in [
        ("SessionStart", "claude", 3500),
        ("SessionStart", "agy", 900),
        ("SessionEnd", "claude", 1800),
    ] {
        let (mut hook, mut host) = start_hook(&root, Some("code"));
        hook.args = args(&[harness, NO_INJECT]);
        hook.payload.insert("hook_event_name".into(), json!(event));
        if harness == "agy" {
            *lock(&host.left) = 900.0;
        }
        let client = Arc::get_mut(&mut host.client).unwrap();
        client.observe_ms = budget + 1;
        client.observe = Ok(json!({"capabilities":[],"endpoint":null}));
        assert_eq!(run_hook(&hook, &host).await.unwrap(), None);
        assert_eq!(methods(&host), ["hello"]);
        assert!(lock(&host.printed).is_empty());
    }
    let (hook, mut host) = start_hook(&root, Some("code"));
    let client = Arc::get_mut(&mut host.client).unwrap();
    client.observe_ms = 3000;
    client.claim_ms = 501;
    assert_eq!(run_hook(&hook, &host).await.unwrap(), None);
    assert_eq!(methods(&host), ["hello", "hello"]);
    let (hook, host) = start_hook(&root, Some("code"));
    assert!(run_hook(&hook, &host).await.unwrap().is_some());
    assert_eq!(lock(&host.client.calls)[1].1["claim"]["handle"], "kept");
}

#[tokio::test]
async fn an_idless_claude_hook_skips_its_claim_after_an_unanswered_observation() {
    let root = Scratch::new();
    for reply in [
        Err(RpcError::invalid_params("refused")),
        Ok(json!({"capabilities":[]})),
        Ok(json!({"endpoint":null})),
    ] {
        let (hook, mut host) = start_hook(&root, Some("code"));
        Arc::get_mut(&mut host.client).unwrap().observe = reply;
        assert_eq!(run_hook(&hook, &host).await.unwrap(), None);
        assert_eq!(methods(&host), ["hello"]);
    }
}

#[tokio::test]
async fn kimi_and_agy_record_resume_ids_and_use_folder_claims_without_observation() {
    let root = Scratch::new();
    for (harness, key, field) in [
        ("kimi", "SCP_KIMI_SESSION_FILE", "session_id"),
        ("agy", "SCP_AGY_CONVERSATION_FILE", "conversationId"),
    ] {
        let (mut hook, mut host) = start_hook(&root, Some("code"));
        let marker = root.0.join("state").join(harness);
        let path = marker.to_str().unwrap().to_owned();
        hook.args = args(&[harness, NO_INJECT]);
        hook.env.insert(key.into(), path.clone());
        hook.payload.insert(field.into(), json!("fixture"));
        host.writable = Some(path);
        let config = root.0.join(".config/scp/config.json");
        std::fs::write(&config, r#"{"handles":"code","join":"manual"}"#).unwrap();
        assert_eq!(run_hook(&hook, &host).await.unwrap(), None);
        assert!(methods(&host).is_empty());
        assert_eq!(std::fs::read_to_string(&marker).unwrap(), "fixture");
        std::fs::remove_file(&marker).unwrap();
        std::fs::write(config, r#"{"handles":"code"}"#).unwrap();
        run_hook(&hook, &host).await.unwrap();
        assert_eq!(std::fs::read_to_string(marker).unwrap(), "fixture");
        assert_eq!(methods(&host), ["hello", "event", "status"]);
        let calls = lock(&host.client.calls);
        assert_eq!(calls[0].1["claim"]["handle"], format!("{harness}-fern"));
    }
}

#[tokio::test]
async fn opencode_wake_claims_the_folder_without_observation() {
    let root = Scratch::new();
    let (mut hook, host) = start_hook(&root, Some("code"));
    let config = format!("{}/.config", hook.env["HOME"]);
    hook.env.insert("XDG_CONFIG_HOME".into(), config);
    hook.env.remove("HOME");
    hook.args = args(&["opencode", WAKE, "1"]);
    hook.payload.clear();
    run_hook(&hook, &host).await.unwrap();
    assert_eq!(methods(&host), ["hello", "wake", "inject"]);
    let calls = lock(&host.client.calls);
    assert_eq!(calls[0].1["claim"]["handle"], "opencode-fern");
}

#[tokio::test]
async fn prompt_and_summary_inference_use_the_claimed_address_and_parent() {
    let root = Scratch::new();
    let transcript = root.0.join("fixture.jsonl");
    std::fs::write(&transcript, r#"{"type":"summary","summary":"Fix tests"}"#).unwrap();
    for mode in ["code", "folder"] {
        for (from, payload) in [
            (
                "prompt",
                json!({"hook_event_name":"UserPromptSubmit","prompt":"Fix tests"}),
            ),
            (
                "summary",
                json!({"hook_event_name":"Stop","session_title":"Fix tests"}),
            ),
        ] {
            for case in ["kimi", "root", "folder", "parent", "SCP_UNDER", "SCP_GRANT"] {
                let (mut hook, mut host) = start_hook(&root, Some(mode));
                let harness = if case == "kimi" { "kimi" } else { "claude" };
                hook.args = args(&[harness, NO_INJECT]);
                hook.payload = obj(payload.clone());
                hook.payload.insert("session_id".into(), json!("fixture"));
                hook.payload
                    .insert("transcript_path".into(), json!(transcript));
                hook.env.insert("SCP_NAME".into(), "picked".into());
                if case.starts_with("SCP_") {
                    hook.env.insert(case.into(), "worker".into());
                }
                let address = if case == "folder" {
                    "local/claude-fern"
                } else if case == "kimi" {
                    "local/kimi-3fa9c2-2"
                } else {
                    "local/claude-3fa9c2-2"
                };
                let parent = (case == "parent").then_some("local/lead");
                Arc::get_mut(&mut host.client).unwrap().hello =
                    json!({"endpoint":{"address":address,"parent":parent}});
                run_hook(&hook, &host).await.unwrap();
                let calls = lock(&host.client.calls);
                let inferred = calls.iter().find(|(method, _)| method == "title_infer");
                assert_eq!(
                    inferred.map(|(_, p)| p["from"].as_str().unwrap()),
                    (mode != "code" || case != "root").then_some(from)
                );
            }
        }
    }
}

#[tokio::test]
async fn a_session_start_nudges_an_untitled_session_without_printing() {
    let case = Case {
        payload: json!({"hook_event_name": "SessionStart", "source": "startup"}),
        hello: json!({"endpoint": {"title": null}}),
        ..Case::stop(&["claude"], json!({}), vec![])
    };
    let ran = case.run().await;
    assert_eq!(
        ran.context(),
        "swarm: When you start, use relay_set_title to describe your work in a few words. Change your title when your main objective changes. Use relay_set_now for a one-line update on your current step."
    );
    assert!(lock(&ran.host.printed).is_empty());
    assert_eq!(
        ran.sent("event"),
        vec![json!({"kind": "session_start", "summary": "startup"})]
    );
    assert_eq!(ran.sent("status"), vec![json!({"state": "working"})]);
    let titled = Case {
        payload: json!({"hook_event_name": "SessionStart"}),
        ..Case::stop(&["claude"], json!({}), vec![])
    };
    assert_eq!(titled.run().await.reply, None);
}

#[tokio::test]
async fn the_cloud_transport_and_invalid_handles_post_nothing() {
    let cloud = Case {
        env: vec![("SCP_TRANSPORT".into(), "cloud".into())],
        ..Case::stop(&["claude"], json!({}), vec![])
    };
    let cloud = cloud.run().await;
    assert!(lock(&cloud.host.client.calls).is_empty());
    let mut tool = Case {
        payload: json!({"hook_event_name": "PostToolUse", "tool_name": "Read", "tool_input": {"file_path": "/a/b.md"}}),
        ..Case::stop(
            &["claude"],
            json!({"messages": [done()], "offered": [12]}),
            vec![],
        )
    };
    tool.env.push(("SCP_NAME".into(), "bad handle".into()));
    assert!(lock(&tool.run().await.host.client.calls).is_empty());
}

#[tokio::test]
async fn the_wake_path_prints_and_confirms_a_waiting_message() {
    let case = Case {
        payload: json!({"hook_event_name": "Wake", "session_id": "ses_root"}),
        env: vec![
            ("CLAUDECODE".into(), String::new()),
            ("OPENCODE".into(), "1".into()),
        ],
        ..Case::stop(
            &["opencode", WAKE, "1"],
            json!({"messages": [done()], "offered": [12], "hold": "h"}),
            vec![],
        )
    };
    let ran = case.run().await;
    let reply: Value = serde_json::from_str(ran.reply.as_ref().unwrap()).unwrap();
    assert_eq!(
        reply["hookSpecificOutput"]["hookEventName"],
        "UserPromptSubmit"
    );
    assert!(ran.context().contains("done-42"));
    let deadlines = lock(&ran.host.deadlines).clone();
    assert_eq!(deadlines.len(), 1);
    assert!(deadlines[0] >= 3000.0 && deadlines[0] < 3100.0);
    assert_eq!(ran.sent("wake"), vec![json!({"via": OPENCODE_WAKE})]);
    assert_eq!(ran.sent("inject"), vec![json!({"wait_s": 1.0})]);
    assert_eq!(
        ran.sent("injected"),
        vec![json!({"seqs": [12], "hold": "h", "read": [12], "deferred": true, "preamble": true})]
    );
    let stopped = Case {
        payload: json!({"hook_event_name": "Wake"}),
        stopping: true,
        ..Case::stop(
            &["opencode", WAKE, "1"],
            json!({"messages": [done()], "offered": [12]}),
            vec![],
        )
    };
    let stopped = stopped.run().await;
    assert_eq!(stopped.reply, None);
    assert!(lock(&stopped.host.printed).is_empty());
    let child = Case {
        payload: json!({"hook_event_name": "Wake", "agent_id": "child"}),
        ..Case::stop(&["opencode", WAKE, "1"], json!({}), vec![])
    };
    assert!(lock(&child.run().await.host.client.calls).is_empty());
}

#[tokio::test]
async fn a_subagent_hears_its_address_once_and_takes_its_own_mail() {
    let case = Case {
        payload: json!({"hook_event_name": "PostToolUse", "tool_name": "Read", "agent_id": "sub-1", "agent_type": "Explore"}),
        hello: json!({"subagent": true, "created": true, "endpoint": {"address": "local/orch-explore"}}),
        ..Case::stop(
            &["claude", SUBAGENT],
            json!({"messages": [done()], "offered": [12], "hold": "h"}),
            vec![],
        )
    };
    let ran = case.run().await;
    let context = ran.context();
    assert!(
        context.starts_with(
            "swarm: you are a subagent with your own relay address local/orch-explore;"
        )
    );
    assert!(context.contains("done-42"));
    let hello = ran.sent("hello");
    assert_eq!(
        hello[0]["claim"]["subagent"],
        json!({"id": "sub-1", "type": "Explore"})
    );
    assert!(ran.sent("event").is_empty());
    assert_eq!(
        ran.sent("injected"),
        vec![json!({"seqs": [12], "hold": "h", "read": [12], "preamble": true})]
    );
    let main = Case {
        payload: json!({"hook_event_name": "PostToolUse", "tool_name": "Read"}),
        ..Case::stop(&["claude", SUBAGENT], json!({}), vec![])
    };
    assert!(lock(&main.run().await.host.client.calls).is_empty());
    let stop = Case {
        payload: json!({"hook_event_name": "SubagentStop", "agent_id": "sub-1"}),
        hello: json!({"subagent": true}),
        ..Case::stop(&["claude", SUBAGENT], json!({}), vec![])
    };
    let stop = stop.run().await;
    assert_eq!(stop.reply, None);
    assert_eq!(stop.sent("status"), vec![json!({"state": "done"})]);
}
