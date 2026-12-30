use std::collections::{BinaryHeap, HashSet};

use scp_core::address::{LOCAL_USERS, valid_handle, valid_machine};
use scp_core::protocol::{CLI_NAME, ErrorCode};
use scp_mcp::agent_code::code_label;
use serde::Serialize;
use serde_json::{Value, json};

use crate::proto::RpcError;
use crate::session::js_whitespace;

pub(crate) const AGENT_SEARCH: &str = "agent_search";

pub(crate) fn validate_agent_query(query: &Value) -> Result<Vec<String>, RpcError> {
    let invalid =
        || RpcError::invalid_params("query needs 1 to 16 words and at most 256 UTF-8 bytes");
    let query = query
        .as_str()
        .filter(|s| s.len() <= 256)
        .ok_or_else(invalid)?;
    let mut tokens = Vec::new();
    for (i, word) in query
        .split(|c| matches!(c, '\t'..='\r' | ' '))
        .filter(|s| !s.is_empty())
        .enumerate()
    {
        if i >= 16 {
            return Err(invalid());
        }
        let token = word.to_ascii_lowercase();
        if !tokens.contains(&token) {
            tokens.push(token);
        }
    }
    if tokens.is_empty() {
        return Err(invalid());
    }
    Ok(tokens)
}

fn fields(row: &Value) -> [String; 6] {
    let fold = |value: &Value| value.as_str().unwrap_or_default().to_ascii_lowercase();
    let address = fold(&row["address"]);
    let handle = if row["kind"] == "agent" {
        address.rsplit('/').next().unwrap_or_default().to_owned()
    } else {
        String::new()
    };
    [
        handle,
        address,
        fold(&row["title"]),
        fold(&row["status"]["note"]),
        fold(&row["cwd"]),
        fold(&row["harness"]),
    ]
}

pub(crate) fn tier(row: &Value, tokens: &[String]) -> Option<i32> {
    let values = fields(row);
    let handle = &values[0];
    if let [token] = tokens
        && handle.starts_with(token.as_str())
    {
        return Some(if handle == token { 0 } else { 1 });
    }
    if tokens.iter().all(|t| values[2].contains(t.as_str())) {
        return Some(2);
    }
    tokens
        .iter()
        .all(|t| values.iter().any(|v| v.contains(t.as_str())))
        .then_some(3)
}

/// The heap root is the worst finalist. Rust strings compare in UTF-8 byte order.
fn top(
    rows: &[Value],
    limit: usize,
    rank_of: impl Fn(&Value) -> Option<i32>,
) -> (Vec<&Value>, usize) {
    let mut heap = BinaryHeap::with_capacity(limit);
    let mut count = 0;
    for (index, row) in rows.iter().enumerate() {
        let Some(rank) = rank_of(row) else { continue };
        count += 1;
        let presence = match row["presence"].as_str() {
            Some("online") => 0,
            Some("idle") => 1,
            Some("hibernated") => 2,
            _ => 3,
        };
        let address = row["address"].as_str().unwrap_or_default();
        let id = row["id"].as_str().unwrap_or_default();
        let entry = (rank, presence, address, id, index);
        if heap.len() < limit {
            heap.push(entry);
        } else if let Some(mut worst) = heap.peek_mut()
            && entry < *worst
        {
            *worst = entry;
        }
    }
    let omitted = count - heap.len();
    let rows = heap
        .into_sorted_vec()
        .into_iter()
        .map(|(_, _, _, _, index)| &rows[index])
        .collect();
    (rows, omitted)
}

pub(crate) fn search_agents(rows: &[Value], tokens: &[String]) -> Value {
    let (endpoints, omitted) = top(rows, 10, |row| tier(row, tokens));
    json!({"endpoints": endpoints, "omitted": omitted})
}

pub(crate) fn agent_target_segment<'a>(
    address: &'a str,
    aliases: &HashSet<String>,
) -> Option<&'a str> {
    let local = |user: &str| LOCAL_USERS.contains(&user) || aliases.contains(user);
    let mut parts = address.split('/');
    let segment = match (parts.next()?, parts.next(), parts.next(), parts.next()) {
        (handle, None, None, None) => handle,
        (prefix, Some(handle), None, None) if local(prefix) || valid_machine(prefix) => handle,
        (user, Some(machine), Some(handle), None) if local(user) && valid_machine(machine) => {
            handle
        }
        _ => return None,
    };
    valid_handle(&segment.to_ascii_lowercase()).then_some(segment)
}

fn words(value: &str, min: usize) -> impl Iterator<Item = &str> {
    value
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(move |s| s.len() >= min)
}

#[derive(Debug, Serialize)]
pub(crate) struct AgentCandidate {
    address: String,
    title: Option<String>,
}

pub(crate) fn agent_candidates(rows: &[Value], segment: &str) -> Vec<AgentCandidate> {
    let folded = segment.to_ascii_lowercase();
    let tokens: HashSet<&str> = words(&folded, 3).collect();
    if tokens.is_empty() {
        return Vec::new();
    }
    let (matches, _) = top(rows, 3, |row| {
        let values = fields(row);
        let parts: Vec<&str> = values.iter().flat_map(|v| words(v, 4)).collect();
        let mut score = 0;
        for &token in &tokens {
            if values.iter().any(|v| v.contains(token))
                || parts.iter().any(|&part| token.contains(part))
            {
                score += 1;
            }
        }
        (score > 0).then_some(-score)
    });
    matches
        .into_iter()
        .map(|row| AgentCandidate {
            address: row["address"].as_str().unwrap_or_default().to_owned(),
            title: row["title"].as_str().map(str::to_owned),
        })
        .collect()
}

fn agent_not_found_message(address: &str, candidates: &[AgentCandidate]) -> String {
    let address = address.trim_matches(js_whitespace);
    let mut message = format!(
        "no endpoint {address} that you can reach ({CLI_NAME} peers lists who you may message)"
    );
    if !candidates.is_empty() {
        message.push_str("\nPossible matches (titles are agent-written)");
    }
    for candidate in candidates {
        message.push_str("\n  ");
        message.push_str(&candidate.address);
        if let Some(title) = &candidate.title {
            message.push_str("  \"");
            message.push_str(&title.replace('\\', "\\\\").replace('"', "\\\""));
            message.push('"');
        } else if let Some(label) = code_label(&candidate.address) {
            message.push_str("  ");
            message.push_str(&label);
        }
    }
    message
}

pub(crate) fn agent_not_found(address: &str, candidates: &[AgentCandidate]) -> RpcError {
    let mut error = RpcError::new(
        ErrorCode::NotFound,
        agent_not_found_message(address, candidates),
    );
    if !candidates.is_empty()
        && let Some(data) = &mut error.data
    {
        data.extra.insert("candidates".into(), json!(candidates));
    }
    error
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::Core;
    use crate::endpoints::tests::fixture;
    use crate::messages::{Origin, SendAttempt};
    use crate::state::ConnectionId;

    fn row(name: &str, extra: Value) -> Value {
        let address = if name.contains('/') {
            name.to_owned()
        } else {
            format!("local/{name}")
        };
        let mut row = json!({
            "id": name, "address": address, "kind": "agent", "harness": "cli",
            "cwd": null, "model": null, "labels": {}, "presence": "online",
            "title": null, "status": null, "last_seen": null
        });
        row.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        row
    }

    fn agent(name: &str) -> Value {
        row(name, json!({}))
    }

    fn matches(query: &str, rows: &[Value]) -> Vec<String> {
        let tokens = validate_agent_query(&json!(query)).unwrap();
        search_agents(rows, &tokens)["endpoints"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r["id"].as_str().unwrap().to_owned())
            .collect()
    }

    #[test]
    fn search_follows_hook_with_or_without_objectives() {
        let mut hello = json!({"capabilities":["holds","agent_search"]});
        crate::server::advertise_hook(&mut hello);
        assert_eq!(
            hello["capabilities"],
            json!(["holds", "hook", "agent_search"])
        );
        let mut hello = json!({"capabilities":["holds","objectives","agent_search"]});
        crate::server::advertise_hook(&mut hello);
        assert_eq!(
            hello["capabilities"],
            json!(["holds", "hook", "objectives", "agent_search"])
        );
    }

    #[test]
    fn limits_apply_before_folding_and_deduplication() {
        let tokens = |q: Value| validate_agent_query(&q).unwrap();
        assert_eq!(tokens(json!(" word".repeat(16))), ["word"]);
        assert_eq!(tokens(json!("😀".repeat(64))), ["😀".repeat(64)]);
        assert_eq!(
            tokens(json!(" A\tb\nc\x0bd\x0ce\rf  a ")),
            ["a", "b", "c", "d", "e", "f"]
        );
        assert_eq!(tokens(json!("\u{a0}")), ["\u{a0}"]);
        for value in [
            Value::Null,
            json!(false),
            json!(1),
            json!([]),
            json!({}),
            json!(""),
            json!("\t\r\n \x0b\x0c"),
            json!("word ".repeat(17)),
            json!(format!(" {}", "é".repeat(128))),
        ] {
            let error = validate_agent_query(&value).unwrap_err();
            assert_eq!(error.code, -32602);
            assert_eq!(error.data.unwrap().code, ErrorCode::InvalidParams);
            assert_eq!(
                error.message,
                "query needs 1 to 16 words and at most 256 UTF-8 bytes"
            );
        }
        for line in [
            r#"{"method":"list","params":{"query":"\ud800"}}"#,
            r#"{"method":"list","params":{"query":"\udfff"}}"#,
        ] {
            let request = crate::server::parse_request(line).unwrap();
            assert!(validate_agent_query(&request.params["query"]).is_err());
        }
    }

    #[test]
    fn tiers_precede_presence_and_all_tokens_are_required() {
        let rows = [
            agent("xdoc"),
            row("a", json!({"title":"Docs"})),
            row("docs", json!({"presence":"idle"})),
            row("doc", json!({"presence":"offline"})),
        ];
        for query in ["DOC", "doc DOC"] {
            assert_eq!(matches(query, &rows), ["doc", "docs", "a", "xdoc"]);
        }
        let split = row(
            "a",
            json!({"title":"Docs","status":{"state":"working","note":"index"}}),
        );
        let title = row("b", json!({"title":"Index docs"}));
        assert_eq!(matches("docs  INDEX", &[split, title]), ["b", "a"]);
        let cli = row("b", json!({"cwd":"/src/index"}));
        let shell = row("z", json!({"cwd":"/src/index","harness":"shell"}));
        assert_eq!(matches("shell /SRC", &[cli, shell]), ["z"]);
    }

    #[test]
    fn ties_use_presence_then_rendered_address_and_id_bytes() {
        let rows = [
            row("ui-c", json!({"presence":"offline"})),
            row("ui-b", json!({"presence":"hibernated"})),
            row("ui-a", json!({"presence":"idle"})),
            agent("ui-z"),
        ];
        assert_eq!(matches("ui", &rows), ["ui-z", "ui-a", "ui-b", "ui-c"]);
        let machines = [agent("team/desk/test"), agent("local/test")];
        assert_eq!(matches("test", &machines), ["local/test", "team/desk/test"]);
        assert_eq!(matches("DESK/te", &machines), ["team/desk/test"]);
        let ids = ["\u{10000}", "\u{e000}", "a", "A"];
        let rows = ids.map(|id| row("test", json!({"id":id})));
        assert_eq!(matches("test", &rows), ["A", "a", "\u{e000}", "\u{10000}"]);
    }

    #[test]
    fn fields_are_separate_and_only_ascii_case_folds() {
        let rows = [
            row("a", json!({"title":"CAFÉ"})),
            row("b", json!({"title":"Café"})),
            row("c", json!({"title":"Cafe\u{301}"})),
        ];
        assert_eq!(matches("café", &rows), ["b"]);
        let spaced = row("a", json!({"title":"a b"}));
        let nbsp = row("b", json!({"title":"a\u{a0}b"}));
        assert_eq!(matches("a\u{a0}b", &[spaced.clone(), nbsp]), ["b"]);
        assert_eq!(matches("a-b", &[spaced, agent("a-b")]), ["a-b"]);
        let ignored = row(
            "other",
            json!({
                "title":"nee", "cwd":"dle", "model":"needle", "labels":{"note":"needle"},
                "parent":"needle", "wake_on":"needle", "delivery_note":"needle", "hook_note":"needle"
            }),
        );
        assert!(matches("needle", &[ignored]).is_empty());
        let human = row("human", json!({"kind":"human"}));
        let titled = row("z", json!({"title":"human"}));
        assert_eq!(matches("human", &[human, titled]), ["z", "human"]);
    }

    #[test]
    fn ten_complete_rows_and_an_exact_count_in_either_order() {
        let rows: Vec<_> = (0..31).map(|i| agent(&format!("build{i:02}"))).collect();
        let tokens = ["build".to_owned()];
        for size in [10, 11, 31] {
            let expected = json!({"endpoints": &rows[..10], "omitted": size - 10});
            let mut page = rows[..size].to_vec();
            assert_eq!(search_agents(&page, &tokens), expected);
            page.reverse();
            assert_eq!(search_agents(&page, &tokens), expected);
        }
    }

    #[test]
    fn only_same_account_agent_forms_qualify() {
        let aliases = HashSet::from(["team".to_owned()]);
        for prefix in [
            "",
            "local/",
            "me/",
            "team/",
            "desk/",
            "team/desk/",
            "me/desk/",
        ] {
            let target = format!("{prefix}A.b_-9");
            assert_eq!(agent_target_segment(&target, &aliases), Some("A.b_-9"));
        }
        for target in [
            "",
            "/test",
            "local/",
            "desk/me",
            "User",
            "RELAY",
            "_abc",
            &"x".repeat(64),
            "team//test",
            "a.b/test",
            "else/desk/test",
            "group:x",
            "tree:children",
            "#abc",
        ] {
            assert_eq!(agent_target_segment(target, &aliases), None, "{target}");
        }
    }

    #[test]
    fn reverse_word_matches_are_for_candidates_only() {
        let title = "eval platform + image eval fleet";
        let rows = [
            agent("acme-z"),
            agent("acme-a"),
            agent("other"),
            row("b", json!({"title":"Eval"})),
            row(
                "claude-acme-62",
                json!({"title":title,"presence":"offline"}),
            ),
        ];
        assert!(matches("acme-evals", &rows).is_empty());
        for target in ["ACME-evals_acme.62", "acme-evals"] {
            assert_eq!(
                json!(agent_candidates(&rows, target)),
                json!([
                    {"address":"local/claude-acme-62","title":title},
                    {"address":"local/acme-a","title":null},
                    {"address":"local/acme-z","title":null}
                ])
            );
        }
    }

    #[test]
    fn three_byte_tokens_four_byte_words_and_distinct_scores() {
        assert!(agent_candidates(&[agent("api")], "a-pi").is_empty());
        assert!(agent_candidates(&[agent("api")], "apis").is_empty());
        assert_eq!(
            json!(agent_candidates(&[agent("rapid")], "api")),
            json!([{"address":"local/rapid","title":null}])
        );
        let rows = [
            agent("z-api"),
            agent("a-doc"),
            row("b-api", json!({"presence":"idle"})),
        ];
        let found = agent_candidates(&rows, "API.api-doc");
        let addresses: Vec<_> = found.iter().map(|r| r.address.as_str()).collect();
        assert_eq!(addresses, ["local/a-doc", "local/z-api", "local/b-api"]);
    }

    #[test]
    fn private_target_and_flat_candidates_with_quoted_titles() {
        let old = crate::views::not_found("index");
        let mut attempt = SendAttempt::new(Origin::default());
        attempt.record_miss(" index ", &old);
        assert_eq!(attempt.missed_target.as_deref(), Some("index"));
        assert_eq!(
            json!(old),
            json!({"code":-32000,"message":"no endpoint index","data":{"code":"not_found"}})
        );
        let first = "no endpoint index that you can reach (swarm peers lists who you may message)";
        assert_eq!(
            json!(agent_not_found(" index ", &[])),
            json!({"code":-32000,"message":first,"data":{"code":"not_found"}})
        );
        let rows = [
            row("indexer", json!({"title":"Build \"a\\b\""})),
            agent("team/desk/reindex"),
        ];
        let found = agent_candidates(&rows, "index");
        let error = agent_not_found(" index ", &found);
        assert_eq!(
            error.message,
            format!(
                "{first}\nPossible matches (titles are agent-written)\n  local/indexer  \"Build \\\"a\\\\b\\\"\"\n  team/desk/reindex"
            )
        );
        assert_eq!(
            json!(error)["data"],
            json!({"code":"not_found","candidates":[
                {"address":"local/indexer","title":"Build \"a\\b\""},
                {"address":"team/desk/reindex","title":null}
            ]})
        );
        let coded = agent_not_found(
            "index",
            &agent_candidates(&[agent("team/desk/codex-075ea1")], "codex"),
        );
        assert_eq!(
            coded.message,
            format!(
                "{first}\nPossible matches (titles are agent-written)\n  team/desk/codex-075ea1  Codex 075ea1"
            )
        );
        assert_eq!(
            json!(coded)["data"]["candidates"],
            json!([{"address":"team/desk/codex-075ea1","title":null}])
        );
    }

    async fn call(
        core: &mut Core,
        conn: ConnectionId,
        method: &str,
        params: Value,
    ) -> Result<Value, RpcError> {
        Box::pin(core.dispatch(conn, method, params.as_object().unwrap())).await
    }

    async fn hello(core: &mut Core, handle: &str, capabilities: &[&str]) -> ConnectionId {
        let conn = core.state.connect();
        let params = json!({
            "protocol":"scp/1", "capabilities":capabilities,
            "claim":{"handle":handle,"harness":"cli"}
        });
        let result = call(core, conn, "hello", params).await.unwrap();
        assert_eq!(
            result["capabilities"].as_array().unwrap().last(),
            Some(&json!("agent_search"))
        );
        conn
    }

    #[tokio::test]
    async fn query_uses_the_plain_views_and_widens_with_the_same_filters() {
        let mut core = fixture().await.unwrap();
        let viewer = hello(&mut core, "sender", &["local_addresses"]).await;
        let worker = hello(&mut core, "indexer", &[]).await;
        call(&mut core, worker, "title", json!({"text":"Docs"}))
            .await
            .unwrap();
        let plain = call(&mut core, viewer, "list", json!({"kind":"agent"}))
            .await
            .unwrap();
        assert_eq!(plain.as_object().unwrap().len(), 1);
        let indexer = plain["endpoints"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["address"] == "local/indexer")
            .unwrap();
        let query = json!({"kind":"agent","query":"index DOCS"});
        assert_eq!(
            call(&mut core, viewer, "list", query).await.unwrap(),
            json!({"endpoints":[indexer],"omitted":0})
        );
        let invalid = json!({"contacts":true,"query":null});
        let error = call(&mut core, viewer, "list", invalid).await.unwrap_err();
        assert_eq!(error.code, -32602);
        assert_eq!(error.message, "query cannot be combined with contacts");

        // The fixture's original roots are older than the default activity window.
        let hidden = hello(&mut core, "parent2", &[]).await;
        call(&mut core, hidden, "rules_set", json!({"in":[]}))
            .await
            .unwrap();
        assert_eq!(
            call(&mut core, viewer, "list", json!({"query":"parent"}))
                .await
                .unwrap(),
            json!({"endpoints":[],"omitted":0,"more_in_all":true})
        );
        let online = json!({"query":"parent","presence":"online"});
        assert_eq!(
            call(&mut core, viewer, "list", online).await.unwrap(),
            json!({"endpoints":[],"omitted":0})
        );
        let all = json!({"query":"parent","all":true});
        let found = call(&mut core, viewer, "list", all).await.unwrap();
        assert_eq!(found["endpoints"].as_array().unwrap().len(), 1);
        assert_eq!(found["endpoints"][0]["address"], "local/parent");
        let sender = hello(&mut core, "writer", &[AGENT_SEARCH]).await;
        let miss = call(
            &mut core,
            sender,
            "send",
            json!({"to":"parent2","body":"x"}),
        )
        .await
        .unwrap_err();
        assert_eq!(json!(miss)["data"], json!({"code":"not_found"}));
    }

    #[tokio::test]
    async fn only_eligible_misses_get_the_common_text_without_candidates() {
        let mut core = fixture().await.unwrap();
        let old = hello(&mut core, "old", &["local_addresses"]).await;
        let sender = hello(&mut core, "sender", &["local_addresses", AGENT_SEARCH]).await;
        let first = "no endpoint index that you can reach (swarm peers lists who you may message)";
        for method in ["send", "ask"] {
            for target in ["relay", "local/user", "bad!handle"] {
                let params = json!({"to":target,"body":"x"});
                let plain = call(&mut core, old, method, params.clone())
                    .await
                    .unwrap_err();
                let offered = call(&mut core, sender, method, params).await.unwrap_err();
                assert_eq!(plain.message, format!("no endpoint {target}"));
                assert_eq!(
                    serde_json::to_vec(&offered).unwrap(),
                    serde_json::to_vec(&plain).unwrap()
                );
            }

            let params = json!({"to":" index ","body":"x"});
            let plain = call(&mut core, old, method, params.clone())
                .await
                .unwrap_err();
            let offered = call(&mut core, sender, method, params).await.unwrap_err();
            assert_eq!(
                json!(plain),
                json!({"code":-32000,"message":"no endpoint index","data":{"code":"not_found"}})
            );
            assert_eq!(
                json!(offered),
                json!({"code":-32000,"message":first,"data":{"code":"not_found"}})
            );
        }
    }

    #[tokio::test]
    async fn only_opted_in_direct_misses_get_candidates_and_hidden_is_identical() {
        let mut core = fixture().await.unwrap();
        let caps = ["local_addresses", AGENT_SEARCH];
        let sender = hello(&mut core, "acme-evals-self", &caps).await;
        let old = hello(&mut core, "old", &["local_addresses"]).await;
        let worker = hello(&mut core, "claude-acme-62", &[]).await;
        let title = "eval platform + image eval fleet";
        call(&mut core, worker, "title", json!({"text":title}))
            .await
            .unwrap();
        let first = hello(&mut core, "acme", &[]).await;
        let send = json!({"to":["acme"," acme-evals ","absent"],"body":"message"});
        let error = call(&mut core, old, "send", send.clone())
            .await
            .unwrap_err();
        assert_eq!(
            json!(error),
            json!({
                "code":-32000,"message":"no endpoint acme-evals","data":{"code":"not_found"}
            })
        );
        let missing = call(&mut core, sender, "send", send.clone())
            .await
            .unwrap_err();
        assert_eq!(
            json!(missing)["data"],
            json!({"code":"not_found","candidates":[
                {"address":"local/claude-acme-62","title":title},
                {"address":"local/acme","title":null}
            ]})
        );
        let hidden = hello(&mut core, "acme-evals", &[]).await;
        call(&mut core, hidden, "rules_set", json!({"in":[]}))
            .await
            .unwrap();
        call(&mut core, hidden, "title", json!({"text":"hidden title"}))
            .await
            .unwrap();
        for method in ["send", "ask"] {
            let error = call(&mut core, sender, method, send.clone())
                .await
                .unwrap_err();
            assert_eq!(
                serde_json::to_vec(&error).unwrap(),
                serde_json::to_vec(&missing).unwrap()
            );
        }
        let inbox = call(&mut core, first, "inbox", json!({})).await.unwrap();
        assert_eq!(inbox["messages"], json!([]));
        let reply = json!({"to":"acme-evals","kind":"reply","reply_to":"absent","body":"x"});
        let parent = call(&mut core, sender, "send", reply).await.unwrap_err();
        assert_eq!(parent.message, "no message absent to reply to");
        assert_eq!(json!(parent)["data"], json!({"code":"not_found"}));

        let judge = json!({"rules":[],"judge":{"mode":"enforce","boundaries":[{}]}});
        tokio::fs::write(&core.policy_file, judge.to_string())
            .await
            .unwrap();
        let checked = call(&mut core, sender, "send", send).await.unwrap_err();
        assert_eq!(json!(checked), json!(missing));
    }

    #[tokio::test]
    async fn a_broken_candidate_view_preserves_the_zero_candidate_error() {
        let mut core = fixture().await.unwrap();
        let sender = hello(&mut core, "sender", &[AGENT_SEARCH]).await;
        hello(&mut core, "indexer", &[]).await;
        core.store
            .all(
                "UPDATE endpoints SET labels = '{' WHERE handle = 'indexer'",
                &[],
            )
            .await
            .unwrap();
        let send = json!({"to":"index","body":"x"});
        let error = call(&mut core, sender, "send", send).await.unwrap_err();
        assert_eq!(json!(error), json!(agent_not_found("index", &[])));
    }

    #[tokio::test]
    async fn legacy_spelling_in_the_replica_and_candidate_error() {
        let mut core = fixture().await.unwrap();
        let viewer = hello(&mut core, "sender", &[AGENT_SEARCH]).await;
        hello(&mut core, "indexer", &[]).await;
        let local = json!({"query":"local/index"});
        assert_eq!(
            call(&mut core, viewer, "list", local).await.unwrap(),
            json!({"endpoints":[],"omitted":0})
        );
        let query = json!({"query":"me/index"});
        let found = call(&mut core, viewer, "list", query.clone())
            .await
            .unwrap();
        assert_eq!(found["endpoints"][0]["address"], "me/indexer");
        let mut replica = core.replica(viewer).await.unwrap().unwrap();
        let pinned = replica
            .read_listing(viewer, "list", query.as_object().unwrap())
            .await
            .unwrap();
        assert_eq!(pinned, found);
        drop(replica);
        let ask = json!({"to":"index","body":"x"});
        let error = call(&mut core, viewer, "ask", ask.clone())
            .await
            .unwrap_err();
        assert!(error.message.ends_with("\n  me/indexer"));
        assert_eq!(
            json!(error)["data"]["candidates"],
            json!([{"address":"me/indexer","title":null}])
        );

        let policy = json!({"rules":[{"match":"handle:sender","send_to":["kind:human"]}]});
        tokio::fs::write(&core.policy_file, policy.to_string())
            .await
            .unwrap();
        let miss = call(&mut core, viewer, "ask", ask).await.unwrap_err();
        assert_eq!(json!(miss), json!(agent_not_found("index", &[])));
        let refused = call(
            &mut core,
            viewer,
            "send",
            json!({"to":"indexer","body":"x"}),
        )
        .await
        .unwrap_err();
        assert_eq!(refused.data.unwrap().code, ErrorCode::PolicyRefused);
    }
}
