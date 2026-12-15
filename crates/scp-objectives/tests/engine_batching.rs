#![cfg(feature = "engine")]
#[path = "support/count.rs"]
mod count;
mod support;

use count::Counting;
use regex::Regex;
use scp_objectives::{
    engine::{SqlValue, truthy},
    types::{ObjCaller, ObjCallerKind},
};
use serde_json::{Value, json};
use std::{
    collections::BTreeSet,
    sync::{Arc, LazyLock, atomic::Ordering},
};
use support::*;

fn issue(parent: &Value, i: usize) -> Value {
    json!({"method": "obj_create", "params": {
        "parent": parent, "kind": "issue", "title": format!("issue {i}"),
        "body": "body", "labels": ["bug"], "subscribe": false
    }})
}

async fn projects(w: &World) -> Vec<Value> {
    w.ok(
        &human(),
        "obj_put",
        json!({"space": "scp", "type": "label", "name": "bug"}),
    )
    .await;
    let mut ids = Vec::new();
    for depth in 0..3 {
        let project = w
            .ok(
                &human(),
                "obj_create",
                json!({"space": "scp", "parent": ids.last(), "kind": "project",
                    "title": format!("level {depth}")}),
            )
            .await;
        ids.push(project["id"].clone());
    }
    ids
}

async fn counted() -> (World, Arc<Counting>) {
    let sql = Arc::new(Counting::new(store().await));
    let w = World::with_store(sql.clone()).await;
    w.ok(
        &human(),
        "obj_space_create",
        json!({"slug": "scp", "key": "SCP"}),
    )
    .await;
    (w, sql)
}

#[tokio::test]
async fn batch_and_op_share_client_id() {
    for reviews in [false, true] {
        let w = if reviews {
            World::with_reviews(store().await, false).await
        } else {
            World::new().await
        };
        assert_eq!(w.obj.reviews_enabled(), reviews);
        w.ok(
            &human(),
            "obj_space_create",
            json!({"slug":"scp","key":"SCP"}),
        )
        .await;
        let params = json!({"space":"scp","kind":"issue","title":"Check","client_id":"shared"});
        let batch = json!({
            "client_id":"shared","ops":[{"method":"obj_create","params":params}]
        });
        let first = w.ok(&human(), "obj_batch", batch.clone()).await;
        assert_eq!(first["results"][0]["number"], 1);
        assert_eq!(w.ok(&human(), "obj_batch", batch).await, first);
        assert_eq!(
            w.code(&human(), "obj_create", params).await,
            "invalid_params"
        );
    }
}

#[tokio::test]
async fn a_hundred_labelled_creates_share_reads_and_writes() {
    let (w, sql) = counted().await;
    let ids = projects(&w).await;
    let before = snapshot(&w).await;
    let ops: Vec<_> = (0..100).map(|i| issue(&ids[i % 3], i)).collect();
    sql.take();
    let out = w.ok(&human(), "obj_batch", json!({"ops": ops})).await;
    let calls = sql.take();
    // Nine reads, eleven insert statements and four counter updates.
    assert!(calls <= 29, "{calls} statements for 100 issues");
    let results = out["results"].as_array().unwrap();
    assert_eq!(results.len(), 100);
    for (i, row) in results.iter().enumerate() {
        assert_eq!(row["number"], i + 4);
        assert_eq!(row["parent"], ids[i % 3]);
        assert_eq!(row["labels"].as_array().unwrap().len(), 1);
        assert_eq!(row["subscribers"], 1);
        assert_eq!(row["subscribed"], true);
        if i >= 3 {
            assert!(row["rank"].as_str().unwrap() > results[i - 3]["rank"].as_str().unwrap());
        }
    }
    let mut read = w
        .ok(&human(), "obj_get", json!({"item": results[0]["id"]}))
        .await;
    read.as_object_mut().unwrap().shift_remove("principals");
    assert_eq!(results[0], read);
    for (id, total) in ids.iter().zip([100, 66, 33]) {
        let project = w.ok(&human(), "obj_get", json!({"item": id})).await;
        assert_eq!(project["rollup"]["issues"], total);
    }
    let stored = snapshot(&w).await;
    for (table, extra) in [
        ("obj_terms", 290),
        ("obj_item_labels", 100),
        ("obj_events", 100),
        ("obj_subs", 100),
    ] {
        assert_eq!(
            stored[table].as_array().unwrap().len(),
            before[table].as_array().unwrap().len() + extra,
            "{table}"
        );
    }
}

fn varied(parent: &Value, n: usize) -> Value {
    let mut op = issue(parent, n);
    let p = &mut op["params"];
    let words = ["short", "urgent", "release", "fix", "today", "please"];
    p["title"] = json!(format!("ticket {n} {}", words[..n % 7].join(" ")));
    p["labels"] = json!(&["bug", "task"][..n % 3]);
    if n.is_multiple_of(2) {
        p["owner"] = Value::Null;
    }
    if n % 5 < 3 {
        p["due"] = json!("2026-12-10");
    }
    if n % 4 < 2 {
        p["estimate"] = json!(1.25);
    }
    op
}

async fn signed_workload(
    w: &World,
    sql: &Counting,
    parent: &Value,
    seed: usize,
) -> BTreeSet<String> {
    sql.signed.lock().unwrap().clear();
    let h = human();
    for size in [1, 7, 23, 100] {
        let ops: Vec<_> = (0..size)
            .map(|i| varied(parent, i * seed + size + seed / 2))
            .collect();
        w.ok(&h, "obj_batch", json!({"ops": ops})).await;
    }
    for i in 0usize..8 {
        let n = (i + 1) * seed;
        let mut p = varied(parent, n)["params"].clone();
        if i >= 4 {
            p["external"] = json!({"tracker": {"id": format!("{seed}-{i}")}});
            if i.is_multiple_of(2) {
                p["external"]["tracker"]["url"] = json!("https://example.org/ticket");
                p["external"]["mirror"] = json!({"id": format!("{seed}-{i}")});
            }
        }
        let item = w.ok(&h, "obj_create", p).await;
        if i >= 4 {
            assert_eq!(item["external"]["tracker"]["id"], format!("{seed}-{i}"));
        }
        let body = (0..n)
            .map(|j| format!("word{j}"))
            .collect::<Vec<_>>()
            .join(" ");
        w.ok(
            &h,
            "obj_update",
            json!({"item": item["id"], "set": {
                "title": format!("revised {n}"), "body": body
            }}),
        )
        .await;
    }
    sql.signed.lock().unwrap().keys().cloned().collect()
}

#[tokio::test]
async fn varying_pages_and_nulls_reuse_the_same_signed_statements() {
    let (w, sql) = counted().await;
    let ids = projects(&w).await;
    w.ok(
        &human(),
        "obj_put",
        json!({"space": "scp", "type": "label", "name": "task"}),
    )
    .await;
    let first = signed_workload(&w, &sql, &ids[2], 1).await;
    let second = signed_workload(&w, &sql, &ids[2], 11).await;
    // Six tables, with a second form for a single item's term lists.
    let inserts: Vec<_> = first.iter().filter(|s| s.contains("INSERT ")).collect();
    assert_eq!(inserts.len(), 7, "{inserts:#?}");
    assert!(first.len() <= 32, "{} statements: {first:#?}", first.len());
    assert_eq!(first, second);

    sql.take();
    w.ok(
        &human(),
        "obj_create",
        issue(&ids[2], 100)["params"].clone(),
    )
    .await;
    let calls = sql.take();
    assert!(calls <= 16, "{calls} statements for one labelled issue");
}

/// All rows touched by the test operations plus the committed host effects.
async fn snapshot(w: &World) -> Value {
    let mut out = json!({});
    for table in [
        "obj_spaces",
        "obj_members",
        "obj_items",
        "obj_records",
        "obj_comments",
        "obj_relations",
        "obj_terms",
        "obj_item_labels",
        "obj_initiative_projects",
        "obj_cycle_days",
        "obj_events",
        "obj_subs",
        "obj_notifs",
        "obj_external",
        "obj_idem",
    ] {
        let rows = w
            .obj
            .sql()
            .all(&format!("SELECT * FROM {table}"), &[])
            .await
            .unwrap();
        let mut rows: Vec<_> = rows.iter().map(|r| r.to_json()).collect();
        rows.sort_by_cached_key(Value::to_string);
        out[table] = Value::Array(rows);
    }
    let state = w.state.lock().unwrap();
    out["emitted"] = json!(state.emitted);
    out["delivered"] = json!(state.delivered);
    out
}

/// Replace generated ids everywhere, including paths and the JSON stored in event columns.
fn normalized(mut data: Value, results: Value) -> Value {
    data["results"] = results;
    let mut text = data.to_string();
    for (table, key) in [
        ("obj_spaces", "slug"),
        ("obj_items", "number"),
        ("obj_events", "seq"),
        ("obj_notifs", "seq"),
        ("obj_records", "position"),
        ("obj_relations", "type"),
        ("obj_comments", "body"),
    ] {
        for row in data[table].as_array().unwrap() {
            let suffix = row[key]
                .as_str()
                .map_or_else(|| row[key].to_string(), str::to_owned);
            let name = format!("{table}-{suffix}");
            text = text.replace(row["id"].as_str().unwrap(), &name);
        }
    }
    let mut data: Value = serde_json::from_str(&text).unwrap();
    for (name, rows) in data.as_object_mut().unwrap() {
        if name.starts_with("obj_") {
            rows.as_array_mut()
                .unwrap()
                .sort_by_cached_key(Value::to_string);
        }
    }
    data
}

fn resolve_refs(value: &mut Value, results: &[Value]) {
    static REFERENCE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^\$([0-9]+)(?:\.([a-z_]+))?$").unwrap());
    match value {
        Value::String(s) => {
            let Some(captures) = REFERENCE.captures(s) else {
                return;
            };
            let result = captures[1]
                .parse::<usize>()
                .ok()
                .and_then(|i| results.get(i))
                .filter(|r| truthy(r))
                .unwrap_or_else(|| panic!("{s} refers to an op that has not run"));
            let field = captures.get(2).map_or("id", |m| m.as_str());
            *value = result
                .get(field)
                .unwrap_or_else(|| panic!("{s} names no field of that result"))
                .clone();
        }
        Value::Array(values) => {
            for v in values {
                resolve_refs(v, results);
            }
        }
        Value::Object(map) => {
            for v in map.values_mut() {
                resolve_refs(v, results);
            }
        }
        _ => {}
    }
}

async fn run_ops(w: &World, ops: Value, batched: bool) -> Value {
    let h = human();
    if batched {
        return w.ok(&h, "obj_batch", json!({"ops": ops})).await["results"].clone();
    }
    let mut results = Vec::new();
    for op in ops.as_array().unwrap() {
        let mut p = op["params"].clone();
        resolve_refs(&mut p, &results);
        results.push(w.ok(&h, op["method"].as_str().unwrap(), p).await);
    }
    Value::Array(results)
}

async fn mixed(batched: bool) -> Value {
    let (w, _) = World::seeded().await;
    let h = human();
    w.agent("ep_worker");
    w.ok(
        &h,
        "obj_space_member",
        json!({"space": "scp", "principal": "ep_worker", "role": "member"}),
    )
    .await;
    let ops = json!([
        {"method": "obj_put", "params": {"type": "label", "space": "scp", "name": "bug"}},
        {"method": "obj_create", "params": {"space": "scp", "kind": "project", "title": "root"}},
        {"method": "obj_create", "params": {"parent": "$1", "kind": "project", "title": "nested"}},
        {"method": "obj_create", "params": {"parent": "$2", "kind": "issue", "title": "first", "body": "first body", "labels": ["BUG", "$0.name"], "estimate": 0.1}},
        {"method": "obj_create", "params": {"parent": "$3", "kind": "issue", "title": "child", "estimate": 0.2, "state": "in_progress"}},
        {"method": "obj_create", "params": {"parent": "$2", "kind": "issue", "title": "peer", "estimate": 0.3, "owner": null, "subscribe": false}},
        {"method": "obj_update", "params": {"item": "$3", "set": {"title": "revised", "state": "done", "labels": []}, "if_version": 1}},
        {"method": "obj_put", "params": {"type": "comment", "item": "$3", "body": "a note"}},
        {"method": "obj_put", "params": {"type": "relation", "item": "$4", "relation": "blocks", "to": "$5"}},
        {"method": "obj_update", "params": {"item": "$3", "set": {"parent": "$1"}}},
        {"method": "obj_put", "params": {"type": "label", "id": "$0", "name": "task"}},
        {"method": "obj_create", "params": {"parent": "$2", "kind": "issue", "title": "new label", "labels": ["task"], "estimate": 0.1}},
        {"method": "obj_create", "params": {"parent": "$2", "kind": "issue", "title": "assigned", "agent": "ep_worker", "estimate": 0.2}},
        {"method": "obj_subscribe", "params": {"space": "scp", "principal": "ep_worker"}},
        {"method": "obj_create", "params": {"space": "scp", "kind": "issue", "title": "watched"}},
        {"method": "obj_create", "params": {"space": "local/scp", "kind": "issue", "title": "also watched"}},
        {"method": "obj_update", "params": {"item": "$5", "set": {"external": {"one": {"id": "a"}, "two": {"id": "b"}}}}}
    ]);
    let results = run_ops(&w, ops, batched).await;
    let data = snapshot(&w).await;
    assert!(!data["delivered"].as_array().unwrap().is_empty());
    assert_eq!(data["obj_notifs"].as_array().unwrap().len(), 4);
    normalized(data, results)
}

#[tokio::test]
async fn mixed_ops_match_single_calls_including_events_and_rollups() {
    let single = mixed(false).await;
    assert_eq!(mixed(true).await, single);
}

#[tokio::test]
async fn batch_and_single_creates_preserve_sql_types_text_and_estimate_bits() {
    let large = "x".repeat(65_536);
    let escaped = "a \"quote\"\\path\twith\nlines";
    let cases = [
        ("123", "123", 0.30000000000000004_f64),
        ("null", "null", 5e-324),
        ("{}", "{}", 2.0),
        ("[1]", "[1]", 2.5),
        (escaped, escaped, 2.0),
        ("Grüße 東京 🚀", "Grüße 東京 🚀", 2.5),
        ("large", large.as_str(), 0.30000000000000004),
    ];
    for batched in [true, false] {
        let (w, _) = World::seeded().await;
        let ops = cases
            .iter()
            .map(|(title, body, estimate)| {
                json!({"method": "obj_create", "params": {
                    "space": "scp", "kind": "issue", "title": title, "body": body,
                    "priority": 3, "estimate": estimate
                }})
            })
            .collect();
        run_ops(&w, Value::Array(ops), batched).await;
        let rows = w
            .obj
            .sql()
            .all(
                "SELECT number, priority, r_issues, p_total, title, body, estimate
                 FROM obj_items ORDER BY number",
                &[],
            )
            .await
            .unwrap();
        assert_eq!(rows.len(), cases.len());
        for (i, (row, (title, body, estimate))) in rows.iter().zip(cases).enumerate() {
            assert_eq!(row.get("number"), &SqlValue::Int(i as i64 + 1));
            assert_eq!(row.get("priority"), &SqlValue::Int(3));
            assert_eq!(row.get("r_issues"), &SqlValue::Int(0));
            assert_eq!(row.get("title"), &SqlValue::from(title));
            assert_eq!(row.get("body"), &SqlValue::from(body));
            for (column, expected) in [("estimate", estimate), ("p_total", 0.0)] {
                let SqlValue::Real(actual) = row.get(column) else {
                    panic!("{column} is not REAL for {title}");
                };
                assert_eq!(actual.to_bits(), expected.to_bits(), "{column} for {title}");
            }
        }
    }
}

async fn paged(batched: bool) -> Value {
    let (w, _) = World::seeded().await;
    let ids = projects(&w).await;
    w.ok(
        &human(),
        "obj_create",
        json!({
            "parent": ids[2], "kind": "issue", "title": "existing", "estimate": 0.125
        }),
    )
    .await;
    let before = snapshot(&w).await;
    let mut ops = Vec::new();
    for i in 0..46 {
        let mut op = issue(&ids[2], i);
        let p = &mut op["params"];
        if i > 0 && i.is_multiple_of(3) {
            p["parent"] = json!("$0");
        }
        p["body"] = json!("issue alpha beta gamma delta epsilon zeta");
        p["estimate"] = json!([0.5, 1.25][i % 2]);
        p["state"] = json!(["backlog", "done", "in_progress", "canceled"][i % 4]);
        ops.push(op);
    }
    let results = run_ops(&w, Value::Array(ops), batched).await;
    let data = snapshot(&w).await;
    assert_eq!(
        data["obj_terms"].as_array().unwrap().len(),
        before["obj_terms"].as_array().unwrap().len() + 358
    );
    let items = data["obj_items"].as_array().unwrap();
    assert_eq!(items.len(), 50);
    for id in &ids {
        let project = items.iter().find(|r| r["id"] == *id).unwrap();
        assert_eq!(project["p_total"], 40.375);
    }
    normalized(data, results)
}

#[tokio::test]
async fn fractional_rollups_and_full_rows_match_across_item_and_term_pages() {
    assert_eq!(paged(true).await, paged(false).await);
}

async fn rollover(batched: bool, by_parent: bool) -> Value {
    const DAY: i64 = 86_400_000;
    let (w, _) = World::seeded().await;
    let h = human();
    w.ok(
        &h,
        "obj_space_update",
        json!({"space": "scp", "set": {
            "cycles": {"weeks": 1, "starts_on": "2026-12-07"}
        }}),
    )
    .await;
    let cycles = w
        .ok(&h, "obj_records", json!({"type": "cycle", "space": "scp"}))
        .await;
    let first = run_ops(
        &w,
        json!([
            {"method": "obj_create", "params": {"space": "scp", "kind": "issue", "title": "open",
                "cycle": cycles["records"][0]["id"], "estimate": 1.25}}
        ]),
        batched,
    )
    .await;
    let current = w
        .ok(&h, "obj_records", json!({"type": "cycle", "space": "scp"}))
        .await;
    assert_eq!(current["records"][0]["rollup"]["scope_added"], 1.25);
    // Sunday upkeep on entry, then Monday during the second create, with the cycle due to roll.
    w.advance(4 * DAY);
    w.state.lock().unwrap().resolve_advance_ms = DAY;
    let mut ops = json!([
        {"method": "obj_create", "params": {"space": "scp", "kind": "issue", "title": "sunday"}},
        {"method": "obj_create", "params": {"parent": "$0", "kind": "issue", "title": "parent", "owner": "human"}},
        {"method": "obj_create", "params": {"space": "scp", "kind": "issue", "title": "monday"}},
        {"method": "obj_create", "params": {"parent": "$1", "kind": "issue", "title": "after"}}
    ]);
    if by_parent {
        ops[2]["params"]["parent"] = json!("$1");
    }
    let results = run_ops(&w, ops, batched).await;
    let data = snapshot(&w).await;
    assert_eq!(data["obj_spaces"][0]["checked_on"], "2026-12-14");
    let open = data["obj_items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"] == first[0]["id"])
        .unwrap();
    assert_eq!(open["cycle"], cycles["records"][1]["id"]);
    assert_eq!(open["version"], 2);
    assert_eq!(results[2]["number"], 4);
    normalized(data, json!([first, results]))
}

#[tokio::test]
async fn daily_upkeep_flushes_pending_creates_on_space_and_parent_lookups() {
    for by_parent in [true, false] {
        assert_eq!(
            rollover(true, by_parent).await,
            rollover(false, by_parent).await
        );
    }
}

#[tokio::test]
async fn a_bad_parent_rolls_back_both_flushed_and_pending_creates() {
    let (w, _) = World::seeded().await;
    let ids = projects(&w).await;
    let before = snapshot(&w).await;
    let mut ops: Vec<_> = (0..100).map(|i| issue(&ids[i % 3], i)).collect();
    ops[25] = json!({"method": "obj_update", "params": {"item": "$0", "set": {"state": "done"}}});
    ops[57]["params"]["parent"] = json!("obj_absent");
    let err = w
        .call(&human(), "obj_batch", json!({"ops": ops}))
        .await
        .unwrap_err();
    assert_eq!(err.code.as_str(), "not_found");
    assert_eq!(err.message, "op 57: no item obj_absent");
    assert_eq!(err.detail.unwrap()["op"], 57);
    assert_eq!(snapshot(&w).await, before);
    ops[57]["params"]["parent"] = ids[0].clone();
    let out = w.ok(&human(), "obj_batch", json!({"ops": ops})).await;
    assert_eq!(out["results"][0]["number"], 4);
    assert_eq!(out["results"][99]["number"], 102);
    let after = snapshot(&w).await;
    assert_eq!(after["obj_spaces"][0]["next_number"], 103);
    assert_eq!(
        after["obj_spaces"][0]["seq"].as_i64().unwrap(),
        before["obj_spaces"][0]["seq"].as_i64().unwrap() + 100
    );
}

#[tokio::test]
async fn a_store_constraint_failure_identifies_the_row_in_a_group() {
    let (w, _) = World::seeded().await;
    w.obj
        .sql()
        .all("CREATE UNIQUE INDEX test_titles ON obj_items (title)", &[])
        .await
        .unwrap();
    let before = snapshot(&w).await;
    let mut ops: Vec<_> = ["one", "two", "one", "three"]
        .iter()
        .map(|title| {
            json!({"method": "obj_create", "params": {"space": "scp", "kind": "issue", "title": title}})
        })
        .collect();
    for last in [
        ops[3].clone(),
        json!({"method": "obj_create", "params": {"space": "scp", "kind": "issue", "title": ""}}),
        json!({"method": "obj_create", "params": {"parent": "$99", "kind": "issue", "title": "bad ref"}}),
        json!({"method": "obj_update", "params": {"item": "$0", "set": {"title": "changed"}}}),
    ] {
        ops[3] = last;
        let err = w
            .call(&human(), "obj_batch", json!({"ops": ops}))
            .await
            .unwrap_err();
        assert_eq!(err.code.as_str(), "unavailable");
        assert_eq!(err.detail.unwrap()["op"], 2);
        assert_eq!(snapshot(&w).await, before);
    }
}

#[tokio::test]
async fn a_failed_parent_lookup_keeps_its_op_index_with_two_creates_pending() {
    let (w, sql) = counted().await;
    let parents = projects(&w).await;
    let before = snapshot(&w).await;
    let ops: Vec<_> = parents
        .iter()
        .enumerate()
        .map(|(i, p)| issue(p, i))
        .collect();
    sql.signed.lock().unwrap().clear();
    *sql.fail_statement.lock().unwrap() = Some(("SELECT * FROM obj_items WHERE id = ?", 3));
    let err = w
        .call(&human(), "obj_batch", json!({"ops": ops}))
        .await
        .unwrap_err();
    assert_eq!(err.code.as_str(), "unavailable");
    assert_eq!(err.message, "op 2: the objectives store failed");
    assert_eq!(err.retry_after_s, Some(1));
    assert_eq!(err.detail.unwrap()["op"], 2);
    assert!(
        !sql.signed
            .lock()
            .unwrap()
            .keys()
            .any(|s| s.contains("UPDATE obj_spaces SET next_number"))
    );
    assert_eq!(snapshot(&w).await, before);
}

#[tokio::test]
async fn a_failure_unique_to_the_group_commits_each_reapplied_row_once() {
    let (w, sql) = counted().await;
    let ops = json!([
        {"method": "obj_create", "params": {"space": "scp", "kind": "issue", "title": "one"}},
        {"method": "obj_create", "params": {"space": "scp", "kind": "issue", "title": "two"}},
        {"method": "obj_create", "params": {"space": "scp", "kind": "issue", "title": "three"}},
        {"method": "obj_update", "params": {"item": "$0", "set": {"title": "changed"}}}
    ]);
    sql.fail_group.store(true, Ordering::Relaxed);
    let results = run_ops(&w, ops.clone(), true).await;
    let inserts: usize = sql
        .signed
        .lock()
        .unwrap()
        .iter()
        .filter(|(s, _)| s.contains("INSERT INTO obj_items ("))
        .map(|(_, n)| *n)
        .sum();
    assert_eq!(inserts, 4);
    let (single, _) = counted().await;
    let expected = run_ops(&single, ops, false).await;
    assert_eq!(
        normalized(snapshot(&w).await, results),
        normalized(snapshot(&single).await, expected)
    );
}

#[tokio::test]
async fn agent_creates_check_inherited_owners_and_project_permissions() {
    let (w, _) = World::seeded().await;
    let h = human();
    w.agent("ep_lead");
    let agent = w.agent("ep_worker");
    w.set_parent("ep_worker", "ep_lead");
    w.ok(
        &h,
        "obj_space_member",
        json!({
            "space": "scp", "principal": "ep_lead", "role": "member", "tree": true
        }),
    )
    .await;
    let assigned = w
        .ok(
            &h,
            "obj_create",
            json!({
                "space": "scp", "kind": "project", "title": "assigned", "agent": "ep_lead"
            }),
        )
        .await;
    let other = w
        .ok(
            &h,
            "obj_create",
            json!({
                "space": "scp", "kind": "project", "title": "other"
            }),
        )
        .await;
    let mut ops = json!([
        {"method": "obj_create", "params": {"parent": assigned["id"], "kind": "issue", "title": "work"}},
        {"method": "obj_create", "params": {"parent": "$0", "kind": "issue", "title": "child"}},
        {"method": "obj_create", "params": {"parent": assigned["id"], "kind": "project", "title": "subproject"}}
    ]);
    let out = w.ok(&agent, "obj_batch", json!({"ops": ops})).await;
    assert_eq!(out["results"][1]["parent"], out["results"][0]["id"]);
    assert_eq!(out["results"][1]["owner"], "ep_human");
    assert_eq!(out["results"][2]["parent"], assigned["id"]);
    let before = snapshot(&w).await;
    for (last, reason) in [
        (
            json!({"parent": "$1", "kind": "issue", "title": "unowned", "owner": null}),
            "an agent never sets an owner",
        ),
        (
            json!({"parent": other["id"], "kind": "project", "title": "denied"}),
            "an agent creates a project only under a project it works on",
        ),
    ] {
        ops[2]["params"] = last;
        let err = w
            .call(&agent, "obj_batch", json!({"ops": ops}))
            .await
            .unwrap_err();
        assert_eq!(err.code.as_str(), "scope_refused");
        assert_eq!(err.detail.unwrap()["op"], 2);
        assert!(err.message.contains(reason), "{}", err.message);
        assert_eq!(snapshot(&w).await, before);
    }
}

#[tokio::test]
async fn pending_parents_count_towards_depth_and_item_limits() {
    let (mut w, _) = World::seeded().await;
    let before = snapshot(&w).await;
    let p = json!({"ops": [
        {"method": "obj_create", "params": {"space": "scp", "kind": "issue", "title": "one"}},
        {"method": "obj_create", "params": {"parent": "$0", "kind": "issue", "title": "two"}},
        {"method": "obj_create", "params": {"parent": "$1.short_id", "kind": "issue", "title": "three"}},
        {"method": "obj_create", "params": {"parent": "$2", "kind": "issue", "title": "four"}}
    ]});
    for (depth, items, code, limit) in [
        (3, 4, "invalid_params", "objDepthMax"),
        (4, 3, "too_large", "objItemsMax"),
    ] {
        w.obj.limits.obj_depth_max = depth;
        w.obj.limits.obj_items_max = items;
        let err = w.call(&human(), "obj_batch", p.clone()).await.unwrap_err();
        assert_eq!(err.code.as_str(), code);
        assert_eq!(err.detail.unwrap()["op"], 3);
        assert!(err.message.contains(limit), "{}", err.message);
        assert_eq!(snapshot(&w).await, before);
    }
    w.obj.limits.obj_items_max = 4;
    let out = w.ok(&human(), "obj_batch", p).await;
    assert_eq!(out["results"][3]["number"], 4);
    assert_eq!(out["results"][3]["parent"], out["results"][2]["id"]);
}

#[tokio::test]
async fn a_create_after_self_removal_loses_access() {
    let (w, _) = World::seeded().await;
    let caller = ObjCaller {
        principal: "ep_admin".into(),
        kind: ObjCallerKind::Human,
        steward: false,
        read_only: false,
    };
    {
        let mut state = w.state.lock().unwrap();
        let mut principal = state.principals[&human().principal].clone();
        principal.id = caller.principal.clone();
        principal.name = "admin".into();
        principal.address = Some("local/admin".into());
        state.principals.insert(caller.principal.clone(), principal);
    }
    w.ok(
        &human(),
        "obj_space_member",
        json!({"space": "scp", "principal": caller.principal, "role": "admin"}),
    )
    .await;
    let before = snapshot(&w).await;
    let err = w
        .call(
            &caller,
            "obj_batch",
            json!({"ops": [
                {"method": "obj_create", "params": {"space": "scp", "kind": "issue", "title": "allowed"}},
                {"method": "obj_space_member", "params": {"space": "scp", "principal": "me", "remove": true}},
                {"method": "obj_create", "params": {"space": "scp", "kind": "issue", "title": "denied"}}
            ]}),
        )
        .await
        .unwrap_err();
    assert_eq!(err.code.as_str(), "not_found");
    assert_eq!(err.detail.unwrap()["op"], 2);
    assert_eq!(snapshot(&w).await, before);
}

#[tokio::test]
async fn batch_and_op_replays_do_not_advance_the_counters_or_emit_again() {
    let (w, _) = World::seeded().await;
    let once = json!({"method": "obj_create", "params": {
        "space": "scp", "kind": "issue", "title": "once", "client_id": "inner"
    }});
    let p = json!({"client_id": "outer", "ops": [
        {"method": "obj_create", "params": {"space": "scp", "kind": "issue", "title": "before"}},
        once,
        {"method": "obj_create", "params": {"parent": "$1", "kind": "issue", "title": "child"}},
        once,
        {"method": "obj_create", "params": {"parent": "$3", "kind": "issue", "title": "after"}}
    ]});
    let out = w.ok(&human(), "obj_batch", p.clone()).await;
    assert_eq!(out["results"][1], out["results"][3]);
    assert_eq!(out["results"][4]["number"], 4);
    let first = snapshot(&w).await;
    assert_eq!(first["obj_idem"].as_array().unwrap().len(), 2);
    assert_eq!(w.ok(&human(), "obj_batch", p).await, out);
    assert_eq!(snapshot(&w).await, first);
}

#[tokio::test]
async fn interleaved_spaces_keep_independent_counts_ranks_and_labels() {
    let (w, space) = World::seeded().await;
    let h = human();
    w.ok(
        &h,
        "obj_space_create",
        json!({"slug": "other", "key": "OTH"}),
    )
    .await;
    let mut labels = Vec::new();
    for slug in ["scp", "other"] {
        let label = w
            .ok(
                &h,
                "obj_put",
                json!({"type": "label", "space": slug, "name": "bug"}),
            )
            .await;
        labels.push(label["id"].clone());
    }
    let out = w
        .ok(
            &h,
            "obj_batch",
            json!({"ops": [
                {"method": "obj_create", "params": {"space": "scp", "kind": "issue", "title": "first", "labels": ["bug"]}},
                {"method": "obj_create", "params": {"space": "other", "kind": "issue", "title": "second", "labels": ["bug"]}},
                {"method": "obj_create", "params": {"space": space["id"], "parent": "SCP-1", "kind": "issue", "title": "child"}},
                {"method": "obj_create", "params": {"space": "local/other", "kind": "issue", "title": "peer"}},
                {"method": "obj_create", "params": {"space": "scp", "kind": "issue", "title": "last"}}
            ]}),
        )
        .await;
    let r = &out["results"];
    assert_eq!(r[0]["labels"], json!([labels[0]]));
    assert_eq!(r[1]["labels"], json!([labels[1]]));
    assert_eq!(r[2]["parent"], r[0]["id"]);
    assert_eq!(r[2]["short_id"], "SCP-2");
    assert_eq!(r[3]["short_id"], "OTH-2");
    assert_eq!(r[4]["short_id"], "SCP-3");
    assert_eq!(r[3]["rank"], r[4]["rank"]);
    assert_ne!(r[0]["rank"], r[4]["rank"]);
    let state = w.state.lock().unwrap();
    let events = &state.emitted[state.emitted.len() - 5..];
    for (i, event) in events.iter().enumerate() {
        assert_eq!(event.seq, [3, 3, 4, 4, 5][i]);
        assert_eq!(event.item.as_deref(), r[i]["id"].as_str());
    }
}

#[tokio::test]
async fn cancellation_drops_pending_rows_and_rolls_back_earlier_groups() {
    let (w, _) = World::seeded().await;
    let h = human();
    let before = snapshot(&w).await;
    let p = json!({"ops": [
        {"method": "obj_create", "params": {"space": "scp", "kind": "issue", "title": "first"}},
        {"method": "obj_create", "params": {"space": "scp", "kind": "issue", "title": "second"}},
        {"method": "obj_update", "params": {"item": "$0", "set": {"title": "edited"}}},
        {"method": "obj_create", "params": {"parent": "$0", "kind": "issue", "title": "pending"}},
        {"method": "obj_create", "params": {"space": "scp", "kind": "issue", "title": "waiting", "owner": "human"}}
    ]});
    w.state.lock().unwrap().resolve_stall_ms = 60_000;
    tokio::select! {
        out = w.call(&h, "obj_batch", p) => panic!("expected a stalled lookup, got {out:?}"),
        () = async {
            while w.state.lock().unwrap().resolve_stall_ms != 0 {
                tokio::task::yield_now().await;
            }
        } => {}
    }
    assert_eq!(snapshot(&w).await, before);
    let next = w
        .ok(
            &h,
            "obj_batch",
            json!({"ops": [
                {"method": "obj_create", "params": {"space": "scp", "kind": "issue", "title": "kept"}}
            ]}),
        )
        .await;
    assert_eq!(next["results"][0]["number"], 1);
    let after = snapshot(&w).await;
    assert_eq!(after["obj_items"].as_array().unwrap().len(), 1);
    assert_eq!(after["obj_spaces"][0]["seq"], 2);
}
