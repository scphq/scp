//! The native objectives commands against goldens the TypeScript CLI wrote (`bun scripts/cli-goldens.ts`).

use scp_cli::Fail;
use scp_cli::args::{hoist_identity, parse_verb};
use scp_cli::objectives::call::{obj_call, resolve_obj_call};
use scp_mcp::objectives::{obj_context_text, obj_event_line, obj_lines};
use serde_json::Value;

fn fixture() -> Value {
    serde_json::from_str(include_str!("fixtures/obj.json")).expect("obj.json")
}

fn strings(value: &Value) -> Vec<String> {
    value
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap().to_owned())
        .collect()
}

#[test]
fn objectives_commands_send_what_the_typescript_cli_sends() {
    let fixture = fixture();
    let cases = fixture["calls"].as_array().unwrap();
    assert!(cases.len() > 80);
    for case in cases {
        let argv = strings(&case["argv"]);
        let hoisted = hoist_identity(&argv);
        let (verb, rest) = hoisted.split_first().unwrap();
        let parsed = parse_verb(verb, rest).unwrap_or_else(|e| panic!("{argv:?}: {e}"));
        let mut n = 0;
        let mut next = || {
            n += 1;
            format!("c{n}")
        };
        match (
            obj_call(verb, &parsed, &parsed.positionals, &mut next),
            case.get("error"),
        ) {
            (Ok(call), None) => assert_eq!(call.to_json(), case["call"], "{argv:?}"),
            (Err(Fail::Usage(message)), Some(expected)) => {
                assert_eq!(message, expected.as_str().unwrap(), "{argv:?}")
            }
            (got, _) => panic!("{argv:?}: got {got:?}, expected {case}"),
        }
    }
}

#[test]
fn objectives_results_print_as_the_typescript_cli_prints_them() {
    let fixture = fixture();
    for case in fixture["lines"].as_array().unwrap() {
        let method = case["method"].as_str().unwrap();
        assert_eq!(
            obj_lines(method, &case["result"]),
            strings(&case["lines"]),
            "{case}"
        );
    }
    for case in fixture["events"].as_array().unwrap() {
        assert_eq!(
            obj_event_line(&case["params"]),
            case["line"].as_str().unwrap(),
            "{case}"
        );
    }
}

#[test]
fn an_items_context_reads_as_the_typescript_cli_writes_it() {
    let fixture = fixture();
    let cases = fixture["contexts"].as_array().unwrap();
    assert!(cases.len() >= 5);
    for case in cases {
        assert_eq!(
            obj_context_text(&case["context"]),
            case["text"].as_str().unwrap(),
            "{case}"
        );
    }
}

#[test]
fn reads_before_a_call_resolve_as_the_typescript_cli_resolves_them() {
    let fixture = fixture();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    for case in fixture["resolves"].as_array().unwrap() {
        let argv = strings(&case["argv"]);
        let hoisted = hoist_identity(&argv);
        let (verb, rest) = hoisted.split_first().unwrap();
        let parsed = parse_verb(verb, rest).unwrap();
        let mut n = 0;
        let mut next = || {
            n += 1;
            format!("c{n}")
        };
        let mut call = obj_call(verb, &parsed, &parsed.positionals, &mut next).unwrap();
        let answers = case["answers"].as_array().unwrap().clone();
        let asks = std::cell::RefCell::new(Vec::new());
        let resolved = runtime.block_on(resolve_obj_call(&mut call, |method, params| {
            let mut asked = asks.borrow_mut();
            let answer = answers.get(asked.len()).cloned().unwrap_or(Value::Null);
            asked.push(Value::from(vec![
                Value::from(method),
                Value::Object(params),
            ]));
            async move { Ok(answer) }
        }));
        assert_eq!(Value::from(asks.into_inner()), case["asks"], "{argv:?}");
        match (resolved, case.get("error")) {
            (Ok(()), None) => assert_eq!(call.to_json(), case["call"], "{argv:?}"),
            (Err(Fail::Usage(message)), Some(expected)) => {
                assert_eq!(message, expected.as_str().unwrap(), "{argv:?}")
            }
            (got, _) => panic!("{argv:?}: got {got:?}, expected {case}"),
        }
    }
}

fn parsed_of(values: &Value) -> scp_cli::args::Parsed {
    use scp_cli::args::{Parsed, Val};
    let values = values
        .as_object()
        .unwrap()
        .iter()
        .map(|(key, value)| {
            let val = match value {
                Value::Bool(on) => Val::Flag(*on),
                other => Val::Text(other.as_str().unwrap().to_owned()),
            };
            (key.clone(), val)
        })
        .collect();
    Parsed {
        values,
        positionals: Vec::new(),
    }
}

#[test]
fn spawn_items_map_as_the_typescript_cli_maps_them() {
    use scp_cli::objectives::fleet::{handback_links, handback_ops, spawn_objective};
    let fixture = fixture();
    let fleet = &fixture["fleet"];
    for case in fleet["objectives"].as_array().unwrap() {
        let input = &case["input"];
        let env: scp_mcp::ps::Env = input["env"]
            .as_object()
            .unwrap()
            .iter()
            .map(|(k, v)| (k.clone(), v.as_str().unwrap().to_owned()))
            .collect();
        let got = spawn_objective(
            &parsed_of(&input["values"]),
            input["prompt"].as_str(),
            input["kind"].as_str().unwrap(),
            &env,
        );
        match (got, case.get("error")) {
            (Ok(objective), None) => {
                assert_eq!(
                    objective.unwrap_or(Value::Null),
                    case["objective"],
                    "{input}"
                )
            }
            (Err(Fail::Usage(message)), Some(expected)) => {
                assert_eq!(message, expected.as_str().unwrap(), "{input}")
            }
            (got, _) => panic!("{input}: got {got:?}"),
        }
    }
    for case in fleet["links"].as_array().unwrap() {
        assert_eq!(
            Value::from(handback_links(case["text"].as_str().unwrap())),
            case["links"],
            "{case}"
        );
    }
    let worker = &fleet["worker"];
    for case in fleet["handbacks"].as_array().unwrap() {
        let input = &case["input"];
        let ops = handback_ops(
            &input["item"],
            worker["id"].as_str().unwrap(),
            worker["address"].as_str().unwrap(),
            input["code"].as_i64().unwrap(),
            input["output"].as_str().unwrap(),
            &std::collections::HashSet::new(),
        );
        assert_eq!(Value::from(ops), case["ops"], "{}", input["output"]);
    }
}

#[test]
fn the_ledger_import_plans_and_writes_as_the_typescript_cli_does() {
    use scp_cli::objectives::import::{Source, apply_import, plan_import, plan_lines};
    use scp_mcp::client::CallError;
    let fixture = fixture();
    let golden = &fixture["import"];
    let ledger = include_str!("../../../packages/cli/src/testing/fixtures/ledger.md");
    let roster = include_str!("../../../packages/cli/src/testing/fixtures/roster.md");
    let repos: std::collections::HashMap<String, String> = golden["opts"]["repos"]
        .as_object()
        .unwrap()
        .iter()
        .map(|(k, v)| (k.clone(), v.as_str().unwrap().to_owned()))
        .collect();
    let relinked: std::collections::HashMap<String, String> = golden["relinked"]["repos"]
        .as_object()
        .unwrap()
        .iter()
        .map(|(k, v)| (k.clone(), v.as_str().unwrap().to_owned()))
        .collect();
    let plan_with =
        |ledger: &str, roster: Option<&str>, repos: &std::collections::HashMap<String, String>| {
            plan_import(
                Some(Source {
                    text: ledger,
                    source: "ledger.md",
                }),
                roster.map(|text| Source {
                    text,
                    source: "roster.md",
                }),
                "local/platform",
                "local/scp",
                repos,
            )
        };
    let plan_of = |ledger: &str, roster: Option<&str>| plan_with(ledger, roster, &repos);
    let plan = plan_of(ledger, Some(roster));
    assert_eq!(plan.skipped as u64, golden["skipped"].as_u64().unwrap());
    let items: Vec<Value> = plan.items.iter().map(|row| row.to_json()).collect();
    assert_eq!(items.len(), golden["plan"].as_array().unwrap().len());
    for (got, want) in items.iter().zip(golden["plan"].as_array().unwrap()) {
        assert_eq!(got, want);
    }
    assert_eq!(Value::from(plan_lines(&plan)), golden["lines"]);
    let edited = golden["edited"].as_str().unwrap();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    for run in golden["runs"].as_array().unwrap() {
        let text = if run["ledger"] == "edited" {
            edited
        } else {
            ledger
        };
        let fixed = golden["fixed"].as_str().unwrap();
        let which = match run["roster"].as_str() {
            Some("roster") => Some(roster),
            Some("fixed") => Some(fixed),
            _ => None,
        };
        let plan = if run["name"] == "relinked" {
            plan_with(text, which, &relinked)
        } else {
            plan_of(text, which)
        };
        let transcript = run["transcript"].as_array().unwrap().clone();
        let asked = std::cell::RefCell::new(0usize);
        let mut n = 0;
        let mut next = || {
            n += 1;
            format!("c{n}")
        };
        let report = runtime
            .block_on(apply_import(
                &plan,
                |method, params| {
                    let mut at = asked.borrow_mut();
                    let step = transcript.get(*at).cloned().unwrap_or(Value::Null);
                    *at += 1;
                    assert_eq!(method, step["method"], "{} ask {}", run["name"], *at);
                    assert_eq!(
                        Value::Object(params),
                        step["params"],
                        "{} ask {}",
                        run["name"],
                        *at
                    );
                    let answer = match step.get("error") {
                        Some(error) => Err(Fail::Call(CallError::relay(
                            error["code"].as_str().unwrap(),
                            error["message"].as_str().unwrap(),
                        ))),
                        None => Ok(step["answer"].clone()),
                    };
                    async move { answer }
                },
                &mut next,
                Some(200),
            ))
            .unwrap();
        assert_eq!(*asked.borrow(), transcript.len(), "{}", run["name"]);
        assert_eq!(report.to_json(), run["report"], "{}", run["name"]);
    }
}

#[test]
fn pull_requests_read_as_the_typescript_cli_reads_them() {
    use scp_cli::objectives::prs::{pr_meta, pr_signal};
    let fixture = fixture();
    let prs = &fixture["prs"];
    for case in prs["metas"].as_array().unwrap() {
        assert_eq!(pr_meta(&case["pr"]), case["meta"], "{}", case["pr"]);
    }
    for case in prs["signals"].as_array().unwrap() {
        let old = Some(&case["old"]).filter(|old| !old.is_null());
        assert_eq!(
            pr_signal(old, &case["now"]).map_or(Value::Null, Value::from),
            case["signal"],
            "{case}"
        );
    }
}

/// an `ask` that answers each method from `answer` and keeps what it was asked
fn recording(
    answer: impl Fn(&str, &serde_json::Map<String, Value>) -> Value,
    asked: &std::cell::RefCell<Vec<(String, Value)>>,
) -> impl FnMut(&'static str, serde_json::Map<String, Value>) -> std::future::Ready<Result<Value, Fail>>
{
    move |method, params| {
        let answered = answer(method, &params);
        asked
            .borrow_mut()
            .push((method.to_owned(), Value::Object(params)));
        std::future::ready(Ok(answered))
    }
}

fn block_on<T>(future: impl std::future::Future<Output = T>) -> T {
    tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap()
        .block_on(future)
}

#[test]
fn pr_sync_updates_a_link_by_its_id_and_item_keeping_its_title_and_the_meta_it_does_not_own() {
    use scp_cli::objectives::prs::{pr_meta, pr_sync};
    use serde_json::json;
    let pr = |comments: usize| {
        json!({"number": 7, "state": "OPEN", "isDraft": false, "reviewDecision": "REVIEW_REQUIRED",
            "statusCheckRollup": [{"status": "COMPLETED", "conclusion": "SUCCESS"}], "comments": vec![json!({}); comments],
            "reviews": [], "headRefOid": "abc1234", "updatedAt": "2026-12-09T10:00:00Z"})
    };
    let mut old = pr_meta(&pr(0));
    old["imported"] = json!("ledger.md");
    let asked = std::cell::RefCell::new(Vec::new());
    let link = json!({"id": "lnk_1", "item": "obj_1", "url": "https://github.com/a/b/pull/7", "kind": "pr", "title": "the fix", "meta": old});
    let ask = recording(
        |method, _| match method {
            "obj_items" => json!({"items": [{"id": "obj_1", "links_count": 1}], "cursor": null}),
            "obj_records" => json!({"records": [link.clone()], "cursor": null}),
            _ => json!({}),
        },
        &asked,
    );
    let gh = |_: &str| -> Result<Value, String> { Ok(pr(1)) };
    let mut ids = || "cid".to_owned();
    let report = block_on(pr_sync(ask, "local/scp", &gh, &mut ids, Some(200))).unwrap();
    assert_eq!(report.written, 1);
    let mut meta = pr_meta(&pr(1));
    meta["imported"] = json!("ledger.md");
    assert_eq!(
        asked.borrow().last().unwrap(),
        &(
            "obj_put".to_owned(),
            json!({"type": "link", "id": "lnk_1", "item": "obj_1", "meta": meta, "signal": "comment", "client_id": "cid"})
        )
    );
}

#[test]
fn pr_sync_reads_and_puts_an_items_links_by_its_address_so_a_broker_with_its_own_provider_sends_both_to_the_items_home()
 {
    use scp_cli::objectives::prs::{pr_meta, pr_sync};
    use serde_json::json;
    let pr = |comments: usize| {
        json!({"number": 7, "state": "OPEN", "isDraft": false, "reviewDecision": "REVIEW_REQUIRED",
            "statusCheckRollup": [{"status": "COMPLETED", "conclusion": "SUCCESS"}], "comments": vec![json!({}); comments],
            "reviews": [], "headRefOid": "abc1234", "updatedAt": "2026-12-09T10:00:00Z"})
    };
    let link = json!({"id": "lnk_1", "url": "https://github.com/a/b/pull/7", "kind": "pr", "meta": pr_meta(&pr(0))});
    let asked = std::cell::RefCell::new(Vec::new());
    let ask = recording(
        |method, _| match method {
            "obj_items" => {
                json!({"items": [{"id": "obj_1", "address": "acme/scp/SCP-1", "links_count": 1}], "cursor": null})
            }
            "obj_records" => json!({"records": [link.clone()], "cursor": null}),
            _ => json!({}),
        },
        &asked,
    );
    let gh = |_: &str| -> Result<Value, String> { Ok(pr(1)) };
    let mut ids = || "cid".to_owned();
    let report = block_on(pr_sync(ask, "acme/scp", &gh, &mut ids, Some(200))).unwrap();
    assert_eq!(
        report.signals,
        [(
            "obj_1".to_owned(),
            "https://github.com/a/b/pull/7".to_owned(),
            "comment"
        )]
    );
    let routed: Vec<(String, Value, Value)> = asked
        .borrow()
        .iter()
        .filter(|(method, _)| method != "obj_items")
        .map(|(method, params)| (method.clone(), params["item"].clone(), params["id"].clone()))
        .collect();
    assert_eq!(
        routed,
        [
            (
                "obj_records".to_owned(),
                json!("acme/scp/SCP-1"),
                Value::Null
            ),
            (
                "obj_records".to_owned(),
                json!("acme/scp/SCP-1"),
                Value::Null
            ),
            (
                "obj_put".to_owned(),
                json!("acme/scp/SCP-1"),
                json!("lnk_1")
            ),
        ]
    );
}

#[test]
fn a_hand_back_adds_only_the_links_its_item_does_not_have() {
    use scp_cli::objectives::fleet::fleet_handback;
    use serde_json::json;
    let asked = std::cell::RefCell::new(Vec::new());
    let ask = recording(
        |method, _| match method {
            "obj_get" => json!({"id": "obj_1", "kind": "issue"}),
            "obj_records" => {
                json!({"records": [{"id": "lnk_1", "url": "https://github.com/a/b/pull/9", "title": "the fix"}], "cursor": null})
            }
            _ => json!({}),
        },
        &asked,
    );
    let exited =
        json!({"endpoint": {"id": "ep_w", "address": "local/w", "objective": {"item": "obj_1"}}});
    let output = "opened https://github.com/a/b/pull/9 and https://github.com/a/b/pull/10";
    block_on(fleet_handback(
        ask,
        &exited,
        0,
        output,
        "cid".into(),
        None,
        Some(200),
    ))
    .unwrap();
    let asked = asked.borrow();
    assert_eq!(
        asked[1],
        (
            "obj_records".to_owned(),
            json!({"type": "link", "item": "obj_1", "limit": 200})
        )
    );
    let (method, batch) = asked.last().unwrap();
    assert_eq!(method, "obj_batch");
    let links: Vec<&Value> = batch["ops"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|op| op["params"]["type"] == "link")
        .map(|op| &op["params"]["url"])
        .collect();
    assert_eq!(links, [&json!("https://github.com/a/b/pull/10")]);
}

/// the item a planned row became, as `obj_items` lists it
fn imported(row: &scp_cli::objectives::import::PlannedItem, id: &str) -> Value {
    serde_json::json!({"id": id, "ext_key": row.ext_key, "kind": row.kind, "title": row.title, "body": row.body,
        "state": row.state, "status": row.status, "version": 1})
}

#[test]
fn repeated_entries_that_moved_are_conflicts_never_swapped_onto_each_others_items() {
    use scp_cli::objectives::import::{AMBIGUOUS, Source, apply_import, plan_import};
    use serde_json::json;
    let repos = std::collections::HashMap::new();
    let one = "- 💡 **Same title** (2026-12-01) first body";
    let two = "- 💡 **Same title** (2026-12-01) second body";
    let plan = |lines: &[&str]| {
        let text = format!("## Topic\n{}", lines.join("\n"));
        plan_import(
            Some(Source {
                text: &text,
                source: "ledger.md",
            }),
            None,
            "local/k",
            "local/scp",
            &repos,
        )
    };
    let first = plan(&[one, two]);
    let items: Vec<Value> = first
        .items
        .iter()
        .enumerate()
        .map(|(n, row)| imported(row, &format!("obj_{n}")))
        .collect();
    let apply = |lines: &[&str]| {
        let asked = std::cell::RefCell::new(Vec::new());
        let ask = recording(
            |method, _| match method {
                "obj_spaces" => json!({"spaces": [{"labels": []}]}),
                "obj_items" => json!({"items": items, "cursor": null}),
                _ => json!({"results": [{"id": "obj_new"}]}),
            },
            &asked,
        );
        let mut ids = || "cid".to_owned();
        let report = block_on(apply_import(&plan(lines), ask, &mut ids, Some(200))).unwrap();
        let methods: Vec<String> = asked.borrow().iter().map(|(m, _)| m.clone()).collect();
        (report, methods)
    };
    let (reversed, methods) = apply(&[two, one]);
    assert!(reversed.updated.is_empty());
    let mut items_of: Vec<&str> = reversed
        .conflicts
        .iter()
        .map(|(_, item)| item.as_str())
        .collect();
    items_of.sort();
    assert_eq!(items_of, ["obj_2", "obj_3"]);
    assert!(!methods.iter().any(|m| m == "obj_batch"), "{methods:?}");
    let (inserted, methods) = apply(&["- 💡 **Same title** (2026-12-01) new body", one, two]);
    assert!(inserted.created.is_empty());
    assert_eq!(
        inserted
            .failed
            .iter()
            .map(|(_, e)| e.as_str())
            .collect::<Vec<_>>(),
        [AMBIGUOUS]
    );
    assert!(!methods.iter().any(|m| m == "obj_batch"), "{methods:?}");
    let (appended, _) = apply(&[one, two, "- 💡 **Same title** (2026-12-01) third body"]);
    assert!(
        appended.conflicts.is_empty() && appended.failed.is_empty() && appended.updated.is_empty()
    );
    assert_eq!(appended.created.len(), 1);
}

#[test]
fn a_reapplied_import_removes_a_dropped_source_link_on_any_page_of_the_items_links() {
    use scp_cli::objectives::import::{Source, apply_import, plan_import};
    use serde_json::json;
    let repos = std::collections::HashMap::new();
    let plan = |link: &str| {
        let text = format!("## Topic\n- 💡 **Linked** (2026-12-01) see {link}");
        plan_import(
            Some(Source {
                text: &text,
                source: "ledger.md",
            }),
            None,
            "local/k",
            "local/scp",
            &repos,
        )
    };
    let before = plan("https://example.com/z");
    let items: Vec<Value> = before
        .items
        .iter()
        .enumerate()
        .map(|(n, row)| imported(row, &format!("obj_{n}")))
        .collect();
    let asked = std::cell::RefCell::new(Vec::new());
    let ask = recording(
        |method, params| match method {
            "obj_spaces" => json!({"spaces": [{"labels": []}]}),
            "obj_items" => json!({"items": items, "cursor": null}),
            "obj_records" if params.get("cursor").is_none() => json!({
                "records": (0..200).map(|i| json!({"id": format!("lnk_{i}"), "url": format!("https://example.com/other/{i}")})).collect::<Vec<_>>(),
                "cursor": "next"}),
            "obj_records" => {
                json!({"records": [{"id": "lnk_z", "url": "https://example.com/z", "meta": {"imported": "ledger.md"}}], "cursor": null})
            }
            _ => json!({}),
        },
        &asked,
    );
    let mut ids = || "cid".to_owned();
    let report = block_on(apply_import(
        &plan("https://example.com/y"),
        ask,
        &mut ids,
        Some(200),
    ))
    .unwrap();
    assert_eq!(report.updated.len(), 1);
    let asked = asked.borrow();
    let (_, batch) = asked.iter().rfind(|(m, _)| m == "obj_batch").unwrap();
    assert!(
        batch["ops"]
            .as_array()
            .unwrap()
            .contains(&json!({"method": "obj_rm", "params": {"type": "link", "id": "lnk_z"}}))
    );
}

#[test]
fn a_lanes_key_spells_a_character_outside_the_keys_set_as_one_dash_and_finds_an_item_keyed_by_utf16_units()
 {
    use scp_cli::objectives::import::{Source, apply_import, plan_import};
    use serde_json::json;
    let repos = std::collections::HashMap::new();
    let roster = "# Roster\n| lane | slice | branch | status |\n|---|---|---|---|\n| ui🚀 | the ui | feat/ui | running |";
    let plan = plan_import(
        None,
        Some(Source {
            text: roster,
            source: "roster.md",
        }),
        "local/k",
        "local/scp",
        &repos,
    );
    let lane = &plan.items[1];
    assert_eq!(lane.ext_key, "roster:ui-");
    assert_eq!(lane.legacy_key.as_deref(), Some("roster:ui--"));
    assert_eq!(lane.to_json()["legacy_key"], "roster:ui--");
    let asked = std::cell::RefCell::new(Vec::new());
    let ask = recording(
        |method, _| match method {
            "obj_spaces" => json!({"spaces": [{"labels": []}]}),
            "obj_items" => {
                json!({"items": [{"id": "obj_old", "ext_key": "roster:ui--", "kind": "project", "title": "ui🚀: the ui", "body": "by an earlier import"}], "cursor": null})
            }
            _ => json!({"results": [{"id": "obj_new"}]}),
        },
        &asked,
    );
    let mut ids = || "cid".to_owned();
    let report = block_on(apply_import(&plan, ask, &mut ids, Some(200))).unwrap();
    assert_eq!(report.created, ["roster:init"]);
    assert_eq!(
        report.conflicts,
        [("roster:ui-".to_owned(), "obj_old".to_owned())]
    );
    let lookup = &asked.borrow()[1].1;
    assert_eq!(
        lookup["filter"]["value"],
        json!([
            "roster:init",
            "roster:ui-",
            "roster:ui--",
            "roster:init.2",
            "roster:ui-.2",
            "roster:ui--.2"
        ])
    );
}

#[test]
fn removing_the_first_of_two_repeated_lanes_an_earlier_import_keyed_by_utf16_units_is_a_conflict() {
    use scp_cli::objectives::import::{Source, apply_import, plan_import};
    use serde_json::json;
    let repos = std::collections::HashMap::new();
    let plan = |slices: &[&str]| {
        let rows: Vec<String> = slices
            .iter()
            .map(|slice| format!("| ui🚀 | {slice} | feat/ui | running |"))
            .collect();
        let text = format!(
            "# Roster\n| lane | slice | branch | status |\n|---|---|---|---|\n{}",
            rows.join("\n")
        );
        plan_import(
            None,
            Some(Source {
                text: &text,
                source: "roster.md",
            }),
            "local/k",
            "local/scp",
            &repos,
        )
    };
    let items: Vec<Value> = plan(&["first", "second"])
        .items
        .iter()
        .enumerate()
        .map(|(n, row)| {
            let mut item = imported(row, &format!("obj_{n}"));
            if let Some(legacy) = &row.legacy_key {
                item["ext_key"] = json!(legacy);
            }
            item
        })
        .collect();
    assert_eq!(items[2]["ext_key"], "roster:ui--.2");
    let asked = std::cell::RefCell::new(Vec::new());
    let ask = recording(
        |method, _| match method {
            "obj_spaces" => json!({"spaces": [{"labels": []}]}),
            "obj_items" => json!({"items": items, "cursor": null}),
            _ => json!({"results": [{"id": "obj_new"}]}),
        },
        &asked,
    );
    let mut ids = || "cid".to_owned();
    let report = block_on(apply_import(&plan(&["second"]), ask, &mut ids, Some(200))).unwrap();
    assert!(report.created.is_empty() && report.updated.is_empty() && report.failed.is_empty());
    assert_eq!(
        report.conflicts,
        [("roster:ui-".to_owned(), "obj_1".to_owned())]
    );
    assert!(
        !asked.borrow().iter().any(|(m, _)| m == "obj_batch"),
        "{:?}",
        asked.borrow()
    );
}

fn roster_plan(lanes: &[&str]) -> scp_cli::objectives::import::ImportPlan {
    let rows: Vec<String> = lanes
        .iter()
        .map(|lane| format!("| {lane} | the {lane} | feat/ui | running |"))
        .collect();
    let text = format!(
        "# Roster\n| lane | slice | branch | status |\n|---|---|---|---|\n{}",
        rows.join("\n")
    );
    scp_cli::objectives::import::plan_import(
        None,
        Some(scp_cli::objectives::import::Source {
            text: &text,
            source: "roster.md",
        }),
        "local/k",
        "local/scp",
        &std::collections::HashMap::new(),
    )
}

#[test]
fn a_lane_whose_current_key_holds_another_lanes_item_keeps_its_own_item_under_its_earlier_key() {
    use scp_cli::objectives::import::apply_import;
    use serde_json::json;
    let earlier = roster_plan(&["ui-", "ui🚀"]);
    let keys: Vec<(&str, Option<&str>)> = earlier
        .items
        .iter()
        .map(|row| (row.ext_key.as_str(), row.legacy_key.as_deref()))
        .collect();
    assert_eq!(
        keys,
        [
            ("roster:init", None),
            ("roster:ui-", None),
            ("roster:ui-.2", Some("roster:ui--"))
        ]
    );
    let items: Vec<Value> = earlier
        .items
        .iter()
        .enumerate()
        .map(|(n, row)| {
            let mut item = imported(row, &format!("obj_{n}"));
            if let Some(legacy) = &row.legacy_key {
                item["ext_key"] = json!(legacy);
            }
            item
        })
        .collect();
    for lanes in [&["ui-", "ui🚀"][..], &["ui🚀"][..]] {
        let asked = std::cell::RefCell::new(Vec::new());
        let ask = recording(
            |method, _| match method {
                "obj_spaces" => json!({"spaces": [{"labels": []}]}),
                "obj_items" => json!({"items": items, "cursor": null}),
                _ => json!({"results": [{"id": "obj_new"}]}),
            },
            &asked,
        );
        let mut ids = || "cid".to_owned();
        let report = block_on(apply_import(&roster_plan(lanes), ask, &mut ids, Some(200))).unwrap();
        assert!(
            report.created.is_empty()
                && report.updated.is_empty()
                && report.conflicts.is_empty()
                && report.failed.is_empty(),
            "{lanes:?} {report:?}"
        );
        assert!(report.unchanged.contains(&"roster:ui-".to_owned()));
        assert!(
            !asked.borrow().iter().any(|(m, _)| m == "obj_batch"),
            "{:?}",
            asked.borrow()
        );
    }
}

#[test]
fn a_lane_whose_current_and_earlier_keys_hold_two_items_that_both_or_neither_name_it_is_left_for_a_person()
 {
    use scp_cli::objectives::import::{TWO_KEYS, apply_import};
    use serde_json::json;
    for titles in [["ui-: one", "ui?: two"], ["ui🚀: one", "ui🚀: two"]] {
        let asked = std::cell::RefCell::new(Vec::new());
        let ask = recording(
            |method, _| match method {
                "obj_spaces" => json!({"spaces": [{"labels": []}]}),
                "obj_items" => json!({"items": [
                    {"id": "obj_a", "ext_key": "roster:ui-", "kind": "project", "title": titles[0], "body": "one"},
                    {"id": "obj_b", "ext_key": "roster:ui--", "kind": "project", "title": titles[1], "body": "two"}
                ], "cursor": null}),
                _ => json!({"results": [{"id": "obj_new"}]}),
            },
            &asked,
        );
        let mut ids = || "cid".to_owned();
        let report = block_on(apply_import(
            &roster_plan(&["ui🚀"]),
            ask,
            &mut ids,
            Some(200),
        ))
        .unwrap();
        assert_eq!(report.created, ["roster:init"]);
        assert!(report.updated.is_empty() && report.conflicts.is_empty());
        assert_eq!(
            report.failed,
            [("roster:ui-".to_owned(), TWO_KEYS.to_owned())]
        );
        let batches = asked
            .borrow()
            .iter()
            .filter(|(m, _)| m == "obj_batch")
            .count();
        assert_eq!(batches, 1);
    }
}

#[test]
fn removing_the_first_of_two_repeated_entries_is_a_conflict_never_the_second_written_onto_the_firsts_item()
 {
    use scp_cli::objectives::import::{Source, apply_import, plan_import};
    use serde_json::json;
    let repos = std::collections::HashMap::new();
    let one = "- 💡 **Same title** (2026-12-01) first body";
    let two = "- 💡 **Same title** (2026-12-01) second body";
    let plan = |lines: &[&str]| {
        let text = format!("## Topic\n{}", lines.join("\n"));
        plan_import(
            Some(Source {
                text: &text,
                source: "ledger.md",
            }),
            None,
            "local/k",
            "local/scp",
            &repos,
        )
    };
    let items: Vec<Value> = plan(&[one, two])
        .items
        .iter()
        .enumerate()
        .map(|(n, row)| imported(row, &format!("obj_{n}")))
        .collect();
    let asked = std::cell::RefCell::new(Vec::new());
    let ask = recording(
        |method, _| match method {
            "obj_spaces" => json!({"spaces": [{"labels": []}]}),
            "obj_items" => json!({"items": items, "cursor": null}),
            _ => json!({"results": [{"id": "obj_new"}]}),
        },
        &asked,
    );
    let mut ids = || "cid".to_owned();
    let report = block_on(apply_import(&plan(&[two]), ask, &mut ids, Some(200))).unwrap();
    assert!(report.created.is_empty() && report.updated.is_empty() && report.failed.is_empty());
    assert_eq!(report.conflicts.len(), 1);
    assert!(
        !asked.borrow().iter().any(|(m, _)| m == "obj_batch"),
        "{:?}",
        asked.borrow()
    );
}

#[test]
fn a_reapplied_import_keeps_the_title_and_meta_of_a_link_the_item_already_has() {
    use scp_cli::objectives::import::{Source, apply_import, plan_import};
    use serde_json::json;
    let repos = std::collections::HashMap::new();
    let url = "https://github.com/example/platform/pull/1042";
    let plan = |body: &str| {
        let text = format!("## Topic\n- 💡 **Linked** (2026-12-01) {body} {url}");
        plan_import(
            Some(Source {
                text: &text,
                source: "ledger.md",
            }),
            None,
            "local/k",
            "local/scp",
            &repos,
        )
    };
    let items: Vec<Value> = plan("first")
        .items
        .iter()
        .enumerate()
        .map(|(n, row)| imported(row, &format!("obj_{n}")))
        .collect();
    let asked = std::cell::RefCell::new(Vec::new());
    let ask = recording(
        |method, _| match method {
            "obj_spaces" => json!({"spaces": [{"labels": []}]}),
            "obj_items" => json!({"items": items, "cursor": null}),
            "obj_records" => json!({"records": [{"id": "lnk_1", "url": url, "title": "the fix",
                "meta": {"imported": "ledger.md", "number": 1042, "state": "open"}}], "cursor": null}),
            _ => json!({}),
        },
        &asked,
    );
    let mut ids = || "cid".to_owned();
    let report = block_on(apply_import(&plan("edited"), ask, &mut ids, Some(200))).unwrap();
    assert_eq!(report.updated.len(), 1);
    let asked = asked.borrow();
    let (_, batch) = asked.iter().rfind(|(m, _)| m == "obj_batch").unwrap();
    assert!(
        !batch["ops"]
            .as_array()
            .unwrap()
            .iter()
            .any(|op| op["params"]["type"] == "link"),
        "{batch}"
    );
}

#[test]
fn imports_pr_sync_and_hand_backs_page_within_a_lower_obj_page_max() {
    use scp_cli::objectives::fleet::fleet_handback;
    use scp_cli::objectives::import::{Source, apply_import, plan_import};
    use scp_cli::objectives::prs::{pr_meta, pr_sync};
    use serde_json::json;
    let pr = json!({"number": 7, "state": "OPEN", "comments": [], "reviews": []});
    let link = json!({"id": "lnk_1", "url": "https://github.com/a/b/pull/7", "kind": "pr", "meta": pr_meta(&json!({"number": 7}))});
    let asked = std::cell::RefCell::new(Vec::new());
    let answer = |method: &str, _: &serde_json::Map<String, Value>| match method {
        "obj_spaces" => json!({"spaces": [{"labels": []}]}),
        "obj_items" => json!({"items": [{"id": "obj_1", "links_count": 1}], "cursor": null}),
        "obj_records" => json!({"records": [link.clone()], "cursor": null}),
        "obj_get" => json!({"id": "obj_1", "kind": "issue"}),
        _ => json!({"results": [{"id": "obj_new"}]}),
    };
    let repos = std::collections::HashMap::new();
    let plan = plan_import(
        Some(Source {
            text: "## Topic\n- 💡 **Linked** (2026-12-01) see https://github.com/a/b/pull/7",
            source: "ledger.md",
        }),
        None,
        "local/k",
        "local/scp",
        &repos,
    );
    let mut ids = || "cid".to_owned();
    block_on(apply_import(
        &plan,
        recording(answer, &asked),
        &mut ids,
        Some(50),
    ))
    .unwrap();
    let gh = |_: &str| -> Result<Value, String> { Ok(pr.clone()) };
    block_on(pr_sync(
        recording(answer, &asked),
        "local/scp",
        &gh,
        &mut ids,
        Some(50),
    ))
    .unwrap();
    let exited =
        json!({"endpoint": {"id": "ep_w", "address": "local/w", "objective": {"item": "obj_1"}}});
    block_on(fleet_handback(
        recording(answer, &asked),
        &exited,
        0,
        "opened https://github.com/a/b/pull/9",
        "cid".into(),
        None,
        Some(50),
    ))
    .unwrap();
    let asked = asked.borrow();
    let listings: Vec<&Value> = asked
        .iter()
        .filter(|(m, _)| m == "obj_items" || m == "obj_records")
        .map(|(_, params)| &params["limit"])
        .collect();
    assert!(listings.len() >= 4, "{asked:?}");
    assert!(
        listings.iter().all(|limit| **limit == json!(50)),
        "{asked:?}"
    );
}

#[test]
fn imports_pr_sync_and_hand_backs_given_no_page_size_leave_limit_out_and_follow_the_cursor() {
    use scp_cli::objectives::fleet::fleet_handback;
    use scp_cli::objectives::import::{Source, apply_import, plan_import};
    use scp_cli::objectives::prs::{pr_meta, pr_sync};
    use serde_json::json;
    let pr = json!({"number": 7, "state": "OPEN", "comments": [{}], "reviews": []});
    let link = json!({"id": "lnk_1", "url": "https://github.com/a/b/pull/7", "kind": "pr", "meta": pr_meta(&json!({"number": 7}))});
    let asked = std::cell::RefCell::new(Vec::new());
    let answer = |method: &str, params: &serde_json::Map<String, Value>| {
        let first = !params.contains_key("cursor");
        match method {
            "obj_spaces" => json!({"spaces": [{"labels": []}]}),
            "obj_items" if first => {
                json!({"items": [{"id": "obj_1", "links_count": 1}], "cursor": "next"})
            }
            "obj_records" if first => json!({"records": [link.clone()], "cursor": "next"}),
            "obj_items" => json!({"items": [], "cursor": null}),
            "obj_records" => json!({"records": [], "cursor": null}),
            "obj_get" => json!({"id": "obj_1", "kind": "issue"}),
            _ => json!({"results": [{"id": "obj_new"}]}),
        }
    };
    let repos = std::collections::HashMap::new();
    let plan = plan_import(
        Some(Source {
            text: "## Topic\n- 💡 **Linked** (2026-12-01) see https://github.com/a/b/pull/7",
            source: "ledger.md",
        }),
        None,
        "acme/k",
        "acme/scp",
        &repos,
    );
    let mut ids = || "cid".to_owned();
    block_on(apply_import(
        &plan,
        recording(answer, &asked),
        &mut ids,
        None,
    ))
    .unwrap();
    let gh = |_: &str| -> Result<Value, String> { Ok(pr.clone()) };
    block_on(pr_sync(
        recording(answer, &asked),
        "acme/scp",
        &gh,
        &mut ids,
        None,
    ))
    .unwrap();
    let exited = json!({"endpoint": {"id": "ep_w", "address": "acme/laptop/w", "objective": {"item": "obj_1"}}});
    block_on(fleet_handback(
        recording(answer, &asked),
        &exited,
        0,
        "opened https://github.com/a/b/pull/9",
        "cid".into(),
        None,
        None,
    ))
    .unwrap();
    let asked = asked.borrow();
    let listings: Vec<&Value> = asked
        .iter()
        .filter(|(m, _)| m == "obj_items" || m == "obj_records")
        .map(|(_, params)| params)
        .collect();
    assert!(listings.len() >= 6, "{asked:?}");
    assert!(
        listings.iter().all(|params| params.get("limit").is_none()),
        "{asked:?}"
    );
    assert!(
        listings
            .iter()
            .filter(|params| params["cursor"] == "next")
            .count()
            >= 3,
        "{asked:?}"
    );
}

#[test]
fn pr_sync_keeps_a_meta_field_a_member_wrote_while_gh_was_answering() {
    use scp_cli::objectives::prs::{pr_meta, pr_sync};
    use serde_json::json;
    let pr = |comments: usize| json!({"number": 7, "state": "OPEN", "comments": vec![json!({}); comments], "reviews": []});
    let old = pr_meta(&pr(0));
    let mut noted = old.clone();
    noted["note"] = json!("waiting on design");
    let reads = std::cell::Cell::new(0);
    let asked = std::cell::RefCell::new(Vec::new());
    let ask = recording(
        |method, _| match method {
            "obj_items" => json!({"items": [{"id": "obj_1", "links_count": 1}], "cursor": null}),
            "obj_records" => {
                reads.set(reads.get() + 1);
                let meta = if reads.get() == 1 { &old } else { &noted };
                json!({"records": [{"id": "lnk_1", "url": "https://github.com/a/b/pull/7", "kind": "pr", "meta": meta}], "cursor": null})
            }
            _ => json!({}),
        },
        &asked,
    );
    let gh = |_: &str| -> Result<Value, String> { Ok(pr(1)) };
    let mut ids = || "cid".to_owned();
    let report = block_on(pr_sync(ask, "local/scp", &gh, &mut ids, Some(200))).unwrap();
    assert_eq!(report.written, 1);
    let mut meta = pr_meta(&pr(1));
    meta["note"] = json!("waiting on design");
    let asked = asked.borrow();
    let (method, put) = asked.last().unwrap();
    assert_eq!(method, "obj_put");
    assert_eq!(put["meta"], meta);
}
