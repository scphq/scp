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
