#[path = "messages_support.rs"]
mod support;

use scp_broker::core::{integer, text};
use scp_broker::session::{hook_title, one_line};
use scp_broker::state::Mode;
use scp_broker::store::{SqlValue, Storage};
use scp_core::protocol::ErrorCode;
use serde_json::json;
use support::{TestCore, params};

#[tokio::test]
async fn status_preserves_unspecified_fields_and_notes_reset_reminders() {
    let mut test = TestCore::new().await;
    assert_eq!(
        test.core
            .status("sender", &params(json!({"note":" first\n  task "})))
            .await
            .expect("status")["status"],
        json!({"state":"working","note":"first task"})
    );
    assert_eq!(
        test.core
            .status("sender", &params(json!({"state":"blocked"})))
            .await
            .expect("state")["status"],
        json!({"state":"blocked","note":"first task"})
    );
    assert_eq!(
        test.core
            .status("sender", &params(json!({"note":""})))
            .await
            .expect("empty")["status"],
        json!({"state":"blocked","note":""})
    );
    test.core.limits.0.insert("noteChars".into(), Some(3));
    assert_eq!(
        test.core
            .status("sender", &params(json!({"note":"four"})))
            .await
            .expect_err("too long")
            .data
            .expect("data")
            .code,
        ErrorCode::TooLarge
    );
    assert_eq!(
        test.core
            .status("sender", &params(json!({"state":null})))
            .await
            .expect_err("state null")
            .data
            .expect("data")
            .code,
        ErrorCode::InvalidParams
    );
    test.core.limits.0.insert("noteChars".into(), Some(280));
    assert_eq!(
        test.core
            .status("sender", &params(json!({"note":"scp_abcdefghijklmnop"})))
            .await
            .expect_err("secret")
            .data
            .expect("data")
            .code,
        ErrorCode::SecretRefused
    );
    test.close().await;
}

#[tokio::test]
async fn explicit_titles_collapse_clear_refuse_secrets_and_override_inference() {
    let mut test = TestCore::new().await;
    assert_eq!(
        test.core
            .title("sender", Some(&json!("  current\n  task ")), &Mode::Agent)
            .await
            .expect("title")["title"],
        "current task"
    );
    assert_eq!(
        test.core
            .title_infer(
                "sender",
                &params(json!({"from":"summary","text":"inferred"}))
            )
            .await
            .expect("explicit wins"),
        json!({"changed":false})
    );
    assert_eq!(
        test.core
            .title("sender", Some(&json!("")), &Mode::Agent)
            .await
            .expect("clear")["title"],
        json!(null)
    );
    assert_eq!(
        test.core
            .title("sender", Some(&json!("scp_abcdefghijklmnop")), &Mode::Agent)
            .await
            .expect_err("secret")
            .data
            .expect("data")
            .code,
        ErrorCode::SecretRefused
    );
    assert_eq!(
        test.core
            .title("sender", Some(&json!("hook")), &Mode::Transient)
            .await
            .expect_err("hook")
            .data
            .expect("data")
            .code,
        ErrorCode::Unauthorized
    );
    assert_eq!(
        test.core
            .title("sender", Some(&json!("x".repeat(65))), &Mode::Agent)
            .await
            .expect_err("too long")
            .data
            .expect("data")
            .code,
        ErrorCode::TooLarge
    );
    test.close().await;
}

#[tokio::test]
async fn inferred_titles_refresh_after_configured_prompts_and_strip_credentials() {
    let mut test = TestCore::new().await;
    assert_eq!(
        test.core
            .title_infer(
                "sender",
                &params(json!({"from":"prompt","text":"first prompt"}))
            )
            .await
            .expect("prompt")["changed"],
        true
    );
    assert_eq!(
        test.core
            .title_infer(
                "sender",
                &params(json!({"from":"prompt","text":"later prompt"}))
            )
            .await
            .expect("later prompt")["changed"],
        false
    );
    assert_eq!(
        test.core
            .title_infer(
                "sender",
                &params(json!({"from":"summary","text":"summary"}))
            )
            .await
            .expect("first summary")["changed"],
        true
    );
    assert_eq!(
        test.core
            .title_infer(
                "sender",
                &params(json!({"from":"summary","text":"too soon"}))
            )
            .await
            .expect("rate")["changed"],
        false
    );
    test.core
        .limits
        .0
        .insert("titleRefreshTurns".into(), Some(2));
    for _ in 0..2 {
        test.core
            .prompted("sender", &params(json!({})))
            .await
            .expect("prompt");
    }
    assert_eq!(
        test.core
            .title_infer(
                "sender",
                &params(json!({"from":"summary","text":"new scp_abcdefghijklmnop title"}))
            )
            .await
            .expect("refresh")["changed"],
        true
    );
    let row = test
        .core
        .by_id("sender")
        .await
        .expect("lookup")
        .expect("row");
    assert_eq!(
        text(&row, "title"),
        Some("new [redacted implementation token] title")
    );
    assert_eq!(integer(&row, "title_turn"), Some(2));
    assert_eq!(hook_title(&"x".repeat(100)).expect("title").len(), 64);
    assert!(
        test.core
            .title_infer("sender", &params(json!({"from":"other","text":"value"})))
            .await
            .is_err()
    );
    test.close().await;
}

#[tokio::test]
async fn prompt_reminders_count_since_note_or_last_reminder() {
    let mut test = TestCore::new().await;
    let config = params(json!({"tldr_every":2}));
    assert_eq!(
        test.core.prompted("sender", &config).await.expect("first"),
        json!({"prompted":true})
    );
    assert_eq!(
        test.core.prompted("sender", &config).await.expect("second"),
        json!({"prompted":true,"tldr":true})
    );
    assert_eq!(
        test.core.prompted("sender", &config).await.expect("third"),
        json!({"prompted":true})
    );
    test.core
        .status("sender", &params(json!({"note":"updated"})))
        .await
        .expect("note");
    assert_eq!(
        test.core
            .prompted("sender", &config)
            .await
            .expect("after note"),
        json!({"prompted":true})
    );
    assert_eq!(
        test.core
            .prompted("sender", &config)
            .await
            .expect("due again"),
        json!({"prompted":true,"tldr":true})
    );
    test.store
        .all(
            "UPDATE endpoints SET pushes = 7, wake = 'codex-queue' WHERE id = 'sender'",
            &[],
        )
        .await
        .expect("wake");
    test.core
        .prompted("sender", &params(json!({"tldr_every":1.5})))
        .await
        .expect("noninteger");
    let row = test
        .core
        .by_id("sender")
        .await
        .expect("lookup")
        .expect("row");
    assert_eq!(integer(&row, "pushes"), Some(0));
    assert_eq!(row["wake"], SqlValue::Null);
    test.close().await;
}

#[test]
fn text_lengths_count_utf16_units_and_strip_controls_after_whitespace() {
    assert!(one_line(Some(&json!("😀😀")), "title", 3).is_err());
    assert_eq!(
        one_line(Some(&json!("a\u{202e}b\n\t c")), "title", 8).expect("text"),
        Some("ab c".into())
    );
}

#[tokio::test]
async fn owning_calls_merge_once() {
    use scp_broker::core::now_ms;
    use std::sync::Arc;
    use tokio::sync::Mutex;
    let process = format!("pid:{}:surface", std::process::id());
    for trigger in [
        "claim",
        "legacy",
        "resume",
        "hook",
        "join",
        "race",
        "event",
        "foreign",
        "conflict",
        "end",
        "superseded",
        "replace",
    ] {
        let mut test = TestCore::new().await;
        let token = scp_broker::claims::token("kre");
        let hash = scp_broker::claims::hash(&token);
        let event = matches!(trigger, "event" | "foreign" | "conflict" | "end");
        test.store.all("UPDATE endpoints SET harness = 'claude-code',process = ?,connections = 0 WHERE id IN ('sender','recipient')",&[SqlValue::Text(process.clone())]).await.expect("process");
        test.store
            .all(
                "UPDATE endpoints SET token_hash = ?,hibernate = ? WHERE id = 'sender'",
                &[
                    SqlValue::Text(hash.clone()),
                    if event {
                        SqlValue::Text("held".into())
                    } else {
                        SqlValue::Null
                    },
                ],
            )
            .await
            .expect("tool");
        test.store.all("UPDATE endpoints SET named = 1,session = 'key',session_key = 'key',hook_seen = ? WHERE id = 'recipient'",&[SqlValue::Int(now_ms())]).await.expect("hook");
        let tool = test.core.state.connect();
        if matches!(trigger, "superseded" | "replace" | "hook" | "join" | "race") {
            test.core
                .state
                .bind(tool, Some("sender".into()), Mode::Agent);
            test.store
                .all(
                    "UPDATE endpoints SET connections = 1, surface = 'one' WHERE id = 'sender'",
                    &[],
                )
                .await
                .expect("live");
            test.core
                .state
                .connections
                .get_mut(&tool)
                .expect("tool")
                .surface = Some(scp_broker::state::Surface {
                process: Some(process.clone()),
                instance: "older".into(),
                harness_session: Some("one".into()),
            });
        }
        let mut request = json!({"protocol":"scp/1","claim":{"handle":"tool","harness":"claude-code","session":"key","process":process,"harness_session":"one"}});
        match trigger {
            "claim" | "replace" => request["instance"] = json!("newer"),
            "legacy" | "superseded" => {}
            "resume" => request = json!({"protocol":"scp/1","resume":token}),
            _ => {
                request["transient"] = json!(true);
                if trigger == "join" {
                    request["join"] = json!({"handle":"recipient"});
                }
                if trigger == "foreign" {
                    request["claim"]["process"] = json!("pid:4194304:foreign");
                }
                if event {
                    request["claim"]
                        .as_object_mut()
                        .expect("claim")
                        .remove("harness_session");
                }
            }
        }
        let conn = test.core.state.connect();
        let reply = if trigger == "race" {
            let other = test.core.state.connect();
            let shared = Arc::new(Mutex::new(test.core));
            let run = async |c| {
                shared
                    .lock()
                    .await
                    .dispatch(c, "hello", &params(request.clone()))
                    .await
            };
            let (left, right) = tokio::join!(Box::pin(run(conn)), Box::pin(run(other)));
            assert_eq!(right.expect("second")["endpoint"]["id"], "recipient");
            test.core = Arc::try_unwrap(shared)
                .ok()
                .expect("sole core")
                .into_inner();
            left
        } else {
            test.core.dispatch(conn, "hello", &params(request)).await
        };
        if trigger == "superseded" {
            assert_eq!(
                reply.expect_err("older surface").data.expect("error").code,
                ErrorCode::Superseded
            );
        } else {
            let reply = reply.expect("bound");
            assert_eq!(reply["endpoint"]["id"], "recipient", "{trigger}");
            if matches!(trigger, "claim" | "legacy" | "replace") {
                assert_ne!(reply["token"], token);
                let current = test
                    .core
                    .must_endpoint("recipient")
                    .await
                    .expect("new token");
                assert_eq!(
                    text(&current, "token_hash"),
                    Some(
                        scp_broker::claims::hash(reply["token"].as_str().expect("token")).as_str()
                    )
                );
            } else {
                assert!(reply.get("token").is_none());
            }
        }
        if event {
            test.store
                .all(
                    "UPDATE endpoints SET hibernate = NULL WHERE id = 'sender'",
                    &[],
                )
                .await
                .expect("ready");
            if trigger == "conflict" {
                test.store
                    .all(
                        "UPDATE endpoints SET harness_session = 'before' WHERE id = 'recipient'",
                        &[],
                    )
                    .await
                    .expect("old id");
            }
            let kind = if trigger == "end" {
                "session_end"
            } else {
                "stop"
            };
            test.core
                .dispatch(
                    conn,
                    "event",
                    &params(json!({"kind":kind,"session_id":"one"})),
                )
                .await
                .expect("event");
        }
        let audits = test
            .store
            .all(
                "SELECT endpoint,ref,detail FROM audit WHERE event = 'merge'",
                &[],
            )
            .await
            .expect("audit");
        if matches!(trigger, "foreign" | "end" | "conflict" | "superseded") {
            assert!(audits.is_empty(), "{trigger}");
        } else {
            assert_eq!(audits.len(), 1, "{trigger}");
            assert_eq!(text(&audits[0], "endpoint"), Some("recipient"));
            assert_eq!(audits[0]["ref"], SqlValue::Null);
            assert_eq!(
                serde_json::from_str::<serde_json::Value>(
                    text(&audits[0], "detail").expect("detail")
                )
                .expect("json"),
                json!({"from":"local/sender","to":"local/recipient","reason":"session"})
            );
            let row = test
                .core
                .must_endpoint("recipient")
                .await
                .expect("survivor");
            if trigger == "event" {
                assert_eq!(text(&row, "harness_session"), Some("one"));
            }
            if !matches!(trigger, "claim" | "legacy" | "replace") {
                assert_eq!(text(&row, "token_hash"), Some(hash.as_str()));
            }
            if trigger == "replace" {
                assert!(test.core.state.superseded.contains(&"older".to_owned()));
            }
            if matches!(trigger, "hook" | "join" | "race" | "replace") {
                assert_eq!(
                    test.core
                        .connection(tool)
                        .expect("tool")
                        .endpoint
                        .as_deref(),
                    Some("recipient")
                );
            }
            let marker =
                scp_mcp::membership::read_session_marker(&test.dir.to_string_lossy(), "key")
                    .expect("marker");
            assert!(marker.joined);
            assert_eq!(marker.handle.as_deref(), Some("recipient"));
        }
        test.close().await;
    }
}
