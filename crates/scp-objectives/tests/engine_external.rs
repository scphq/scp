#![cfg(feature = "engine")]
//! External entries and mirror settings (SPEC 21.12), as objectives.test.ts checks them in the TypeScript engine.
mod support;

use serde_json::{Map, Value, json};
use support::*;

fn ids(page: &Value) -> Vec<String> {
    page["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["id"].as_str().unwrap().to_owned())
        .collect()
}

async fn inbox(w: &World, who: &scp_objectives::types::ObjCaller) -> usize {
    w.ok(who, "obj_inbox", json!({})).await["notifications"]
        .as_array()
        .unwrap()
        .len()
}

fn keys(v: &Value) -> Vec<String> {
    v.as_object().unwrap().keys().cloned().collect()
}

#[tokio::test]
async fn ext_key_is_the_key_entry_and_others_are_unique_per_space_and_system() {
    let (w, _) = World::seeded().await;
    let h = human();
    w.ok(&h, "obj_space_create", json!({"slug": "kyo", "key": "KYO"}))
        .await;
    let a = w
        .ok(
            &h,
            "obj_create",
            json!({"space": "scp", "kind": "issue", "title": "a", "ext_key": "ledger:1",
                "external": {"tracker": {"id": "LIN-1", "url": "https://tracker.example/issue/LIN-1", "synced_at": "2026-12-09T13:00:00+01:00"}}}),
        )
        .await;
    assert_eq!(
        a["external"],
        json!({"key": {"id": "ledger:1"}, "tracker": {"id": "LIN-1", "url": "https://tracker.example/issue/LIN-1", "synced_at": "2026-12-09T12:00:00.000Z"}})
    );
    assert_eq!(keys(&a["external"]), ["key", "tracker"]);
    let b = w
        .ok(
            &h,
            "obj_create",
            json!({"space": "scp", "kind": "issue", "title": "b", "external": {"key": {"id": "ledger:2"}}}),
        )
        .await;
    assert_eq!(b["ext_key"], "ledger:2");
    for (space, external, code) in [
        ("scp", json!({"tracker": {"id": "LIN-1"}}), "invalid_params"),
        ("kyo", json!({"tracker": {"id": "LIN-1"}}), "ok"),
        ("scp", json!({"key": {"id": "ledger:1"}}), "invalid_params"),
    ] {
        assert_eq!(
            w.code(
                &h,
                "obj_create",
                json!({"space": space, "kind": "issue", "title": "c", "external": external})
            )
            .await,
            code,
            "{space} {external}"
        );
    }
    let bid = b["id"].as_str().unwrap();
    assert_eq!(
        w.code(
            &h,
            "obj_update",
            json!({"item": bid, "set": {"ext_key": "x", "external": {"key": {"id": "y"}}}})
        )
        .await,
        "invalid_params"
    );
    let many: Map<String, Value> = (0..17)
        .map(|n| (format!("s{n}"), json!({"id": "1"})))
        .collect();
    for bad in [
        json!({"Tracker": {"id": "1"}}),
        json!({"tracker": {"id": ""}}),
        json!({"tracker": {"id": "x".repeat(257)}}),
        json!({"tracker": {"id": "1", "extra": true}}),
        json!({"tracker": {"id": "1", "url": "ftp://x"}}),
        json!({"tracker": {"id": "1", "synced_at": "2026-12-09T12:00:00"}}),
        json!({"tracker": {"id": "1", "synced_version": 3}}),
        json!({"key": {"id": "k", "url": "https://x"}}),
        Value::Object(many),
    ] {
        assert_eq!(
            w.code(
                &h,
                "obj_update",
                json!({"item": bid, "set": {"external": bad}})
            )
            .await,
            "invalid_params",
            "{bad}"
        );
    }
    assert_eq!(
        w.code(
            &h,
            "obj_update",
            json!({"item": bid, "set": {"external": {"tracker": {"id": "1", "url": "https://x.test/?t=scp_t_secret"}}}})
        )
        .await,
        "secret_refused"
    );
    let version = b["version"].as_u64().unwrap();
    assert_eq!(
        w.code(
            &h,
            "obj_update",
            json!({"item": bid, "set": {"external": {"tracker": {"id": "LIN-2"}}}, "if_version": version + 1})
        )
        .await,
        "conflict"
    );
    let b2 = w
        .ok(
            &h,
            "obj_update",
            json!({"item": bid, "set": {"external": {"tracker": {"id": "LIN-2", "synced_version": "v7"}}}, "if_version": version}),
        )
        .await;
    assert_eq!(b2["version"], version + 1);
    assert_eq!(
        b2["external"],
        json!({"key": {"id": "ledger:2"}, "tracker": {"id": "LIN-2", "synced_version": "v7"}})
    );
    let same = w
        .ok(
            &h,
            "obj_update",
            json!({"item": bid, "set": {"external": {"tracker": {"id": "LIN-2", "synced_version": "v7"}}}}),
        )
        .await;
    assert_eq!(same["version"], b2["version"]);
    let b3 = w
        .ok(
            &h,
            "obj_update",
            json!({"item": bid, "set": {"external": {"tracker": null, "key": null}}}),
        )
        .await;
    assert_eq!(b3["external"], json!({}));
    assert_eq!(b3["ext_key"], Value::Null);
    let events = w
        .ok(&h, "obj_events", json!({"space": "scp", "item": bid}))
        .await["events"]
        .as_array()
        .unwrap()
        .clone();
    let ext: Vec<Value> = events
        .iter()
        .filter(|e| e["type"] == "external")
        .map(|e| e["changes"].clone())
        .collect();
    assert_eq!(
        ext,
        [
            json!({"external": {"from": {}, "to": {"tracker": {"id": "LIN-2", "synced_version": "v7"}}}}),
            json!({"external": {"from": {"tracker": {"id": "LIN-2", "synced_version": "v7"}}, "to": {}}}),
        ]
    );
    let updated = &events[events.len() - 2];
    assert_eq!(updated["type"], "updated");
    assert_eq!(
        updated["changes"],
        json!({"ext_key": {"from": "ledger:2", "to": null}})
    );
    let worker = w.agent("ep_worker");
    w.ok(
        &h,
        "obj_space_member",
        json!({"space": "scp", "principal": "ep_worker", "role": "member"}),
    )
    .await;
    let aid = a["id"].as_str().unwrap();
    w.ok(
        &h,
        "obj_update",
        json!({"item": aid, "set": {"agent": "ep_worker"}}),
    )
    .await;
    let before = inbox(&w, &worker).await;
    let sent = w.state.lock().unwrap().delivered.len();
    w.ok(
        &h,
        "obj_update",
        json!({"item": aid, "set": {"external": {"tracker": {"id": "LIN-1", "synced_version": "v2"}}}}),
    )
    .await;
    assert_eq!(inbox(&w, &worker).await, before);
    assert_eq!(w.state.lock().unwrap().delivered.len(), sent);
}

#[tokio::test]
async fn external_filters_the_text_grammar_and_ext_keys_old_meaning() {
    let (w, _) = World::seeded().await;
    let h = human();
    let mut made = Vec::new();
    for (title, extra) in [
        ("a", json!({"ext_key": "ledger:4"})),
        ("b", json!({"external": {"ledger": {"id": "4"}}})),
        ("c", json!({"external": {"gh": {"id": "12"}}})),
        ("d", json!({})),
    ] {
        let mut p = json!({"space": "scp", "kind": "issue", "title": title});
        p.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        made.push(
            w.ok(&h, "obj_create", p).await["id"]
                .as_str()
                .unwrap()
                .to_owned(),
        );
    }
    let (a, b, c, d) = (&made[0], &made[1], &made[2], &made[3]);
    let page = |filter: Value| json!({"space": "scp", "filter": filter, "sort": [{"field": "number", "dir": "asc"}]});
    for (filter, want) in [
        (json!("ext:ledger:4"), vec![a, b]),
        (
            json!({"field": "ext_key", "op": "eq", "value": "ledger:4"}),
            vec![a],
        ),
        (
            json!({"field": "external", "op": "eq", "value": "ledger:4"}),
            vec![b],
        ),
        (
            json!({"field": "external", "op": "eq", "value": "key:ledger:4"}),
            vec![a],
        ),
        (
            json!({"field": "external", "op": "in", "value": ["ledger:4", "gh:12"]}),
            vec![b, c],
        ),
        (
            json!({"field": "external", "op": "has", "value": "gh"}),
            vec![c],
        ),
        (
            json!({"field": "external", "op": "has", "value": "key"}),
            vec![a],
        ),
        (
            json!({"field": "external", "op": "not_null"}),
            vec![a, b, c],
        ),
        (json!("-ext:gh:12 has:external"), vec![a, b]),
        (json!("-ext:ledger:4"), vec![c, d]),
    ] {
        let got = ids(&w.ok(&h, "obj_items", page(filter.clone())).await);
        let want: Vec<String> = want.into_iter().cloned().collect();
        assert_eq!(got, want, "{filter}");
    }
    for bad in [
        json!({"field": "external", "op": "eq", "value": "nocolon"}),
        json!({"field": "external", "op": "lt", "value": "gh:1"}),
    ] {
        assert_eq!(
            w.code(&h, "obj_items", page(bad.clone())).await,
            "invalid_params",
            "{bad}"
        );
    }
}

#[tokio::test]
async fn external_on_records_by_whoever_may_put_them_never_on_views() {
    let (w, _) = World::seeded().await;
    let h = human();
    let i = w
        .ok(
            &h,
            "obj_create",
            json!({"space": "scp", "kind": "issue", "title": "i"}),
        )
        .await;
    let iid = i["id"].as_str().unwrap();
    let c = w
        .ok(
            &h,
            "obj_put",
            json!({"type": "comment", "item": iid, "body": "hi", "external": {"tracker": {"id": "c-1"}}}),
        )
        .await;
    assert_eq!(c["external"], json!({"tracker": {"id": "c-1"}}));
    let l = w
        .ok(
            &h,
            "obj_put",
            json!({"type": "link", "item": iid, "url": "https://x.test/1"}),
        )
        .await;
    assert_eq!(l["external"], json!({}));
    let l2 = w
        .ok(
            &h,
            "obj_put",
            json!({"type": "link", "id": l["id"], "external": {"tracker": {"id": "att-1", "synced_version": "1"}}}),
        )
        .await;
    assert_eq!(l2["id"], l["id"]);
    assert_eq!(l2["url"], "https://x.test/1");
    assert_eq!(
        l2["external"],
        json!({"tracker": {"id": "att-1", "synced_version": "1"}})
    );
    let st = w
        .ok(
            &h,
            "obj_put",
            json!({"type": "state", "space": "scp", "id": "todo", "external": {"tracker": {"id": "state-todo"}}}),
        )
        .await;
    assert_eq!(st["name"], "Todo");
    assert_eq!(st["external"], json!({"tracker": {"id": "state-todo"}}));
    let lbl = w
        .ok(
            &h,
            "obj_put",
            json!({"type": "label", "space": "scp", "name": "bug", "external": {"tracker": {"id": "lbl-1"}}}),
        )
        .await;
    for (method, params) in [
        (
            "obj_put",
            json!({"type": "label", "space": "scp", "name": "feat", "external": {"tracker": {"id": "lbl-1"}}}),
        ),
        (
            "obj_create",
            json!({"space": "scp", "kind": "issue", "title": "x", "external": {"key": {"id": "not a key"}}}),
        ),
        (
            "obj_put",
            json!({"type": "comment", "id": c["id"], "external": {"key": {"id": "k"}}}),
        ),
        (
            "obj_put",
            json!({"type": "view", "space": "scp", "name": "v", "external": {"tracker": {"id": "v"}}}),
        ),
    ] {
        assert_eq!(
            w.code(&h, method, params.clone()).await,
            "invalid_params",
            "{params}"
        );
    }
    let x = w
        .ok(
            &h,
            "obj_create",
            json!({"space": "scp", "kind": "issue", "title": "x", "external": {"tracker": {"id": "lbl-1"}}}),
        )
        .await;
    assert_eq!(x["external"]["tracker"]["id"], "lbl-1");
    let other = w.agent("ep_other");
    w.ok(
        &h,
        "obj_space_member",
        json!({"space": "scp", "principal": "ep_other", "role": "member"}),
    )
    .await;
    for params in [
        json!({"type": "comment", "id": c["id"], "external": {"tracker": null}}),
        json!({"type": "label", "id": lbl["id"], "external": {"tracker": null}}),
    ] {
        assert_eq!(
            w.code(&other, "obj_put", params.clone()).await,
            "scope_refused",
            "{params}"
        );
    }
    let comments = w
        .ok(&h, "obj_records", json!({"type": "comment", "item": iid}))
        .await;
    assert_eq!(
        comments["records"][0]["external"],
        json!({"tracker": {"id": "c-1"}})
    );
    let states = w
        .ok(&h, "obj_records", json!({"type": "state", "space": "scp"}))
        .await;
    let todo = states["records"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["id"] == "todo")
        .unwrap();
    assert_eq!(todo["external"], json!({"tracker": {"id": "state-todo"}}));
    let got = w
        .ok(&h, "obj_get", json!({"item": iid, "include": ["links"]}))
        .await;
    assert_eq!(
        got["links"]["records"][0]["external"]["tracker"]["id"],
        "att-1"
    );
    let events = w.ok(&h, "obj_events", json!({"space": "scp"})).await;
    let ext: Vec<Value> = events["events"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["type"] == "external")
        .map(|e| json!([e["record"], e["item"]]))
        .collect();
    assert_eq!(
        ext,
        [
            json!([{"type": "comment", "id": c["id"]}, iid]),
            json!([{"type": "link", "id": l["id"]}, iid]),
            json!([{"type": "state", "id": "todo"}, null]),
            json!([{"type": "label", "id": lbl["id"]}, null]),
            json!([null, x["id"]]),
        ]
    );
}

#[tokio::test]
async fn space_settings_name_mirrors_with_known_fields_only() {
    let (w, _) = World::seeded().await;
    let h = human();
    let spaces = w.ok(&h, "obj_spaces", json!({"space": "scp"})).await;
    assert_eq!(spaces["spaces"][0]["settings"]["mirrors"], json!({}));
    let ok = json!({"tracker": {"enabled": true, "direction": "both", "owns": {"title": "external", "state": "scp", "comment": "external"}}, "gh": {"enabled": false, "direction": "in"}});
    let set = w
        .ok(
            &h,
            "obj_space_update",
            json!({"space": "scp", "set": {"settings": {"mirrors": ok}}}),
        )
        .await;
    assert_eq!(set["settings"]["mirrors"], ok);
    assert_eq!(keys(&set["settings"]["mirrors"]), ["gh", "tracker"]);
    assert_eq!(
        keys(&set["settings"]["mirrors"]["tracker"]["owns"]),
        ["comment", "state", "title"]
    );
    for bad in [
        json!({"tracker": {"enabled": true}}),
        json!({"tracker": {"enabled": "yes", "direction": "in"}}),
        json!({"tracker": {"enabled": true, "direction": "sideways"}}),
        json!({"tracker": {"enabled": true, "direction": "in", "extra": 1}}),
        json!({"tracker": {"enabled": true, "direction": "in", "owns": {"nonsense": "scp"}}}),
        json!({"tracker": {"enabled": true, "direction": "in", "owns": {"title": "both"}}}),
        json!({"key": {"enabled": true, "direction": "in"}}),
        json!({"Not Valid": {"enabled": true, "direction": "in"}}),
        json!([]),
    ] {
        assert_eq!(
            w.code(
                &h,
                "obj_space_update",
                json!({"space": "scp", "set": {"settings": {"mirrors": bad}}})
            )
            .await,
            "invalid_params",
            "{bad}"
        );
    }
}

#[tokio::test]
async fn ids_are_unique_per_kind_update_entries_are_the_authors_a_removed_state_frees_its_ids_and_ext_key_counts()
 {
    let (w, _) = World::seeded().await;
    let h = human();
    let i = w
        .ok(
            &h,
            "obj_create",
            json!({"space": "scp", "kind": "issue", "title": "i", "external": {"tracker": {"id": "100"}}}),
        )
        .await;
    let c = w
        .ok(
            &h,
            "obj_put",
            json!({"type": "comment", "item": i["id"], "body": "c", "external": {"tracker": {"id": "100"}}}),
        )
        .await;
    assert_eq!(c["external"], json!({"tracker": {"id": "100"}}));
    let p = w
        .ok(
            &h,
            "obj_create",
            json!({"space": "scp", "kind": "project", "title": "p"}),
        )
        .await;
    let up = w
        .ok(
            &h,
            "obj_put",
            json!({"type": "update", "item": p["id"], "health": "on_track", "body": "fine"}),
        )
        .await;
    w.ok(
        &h,
        "obj_space_member",
        json!({"space": "scp", "principal": "ep_bob", "role": "member"}),
    )
    .await;
    let bob = scp_objectives::types::ObjCaller {
        principal: "ep_bob".into(),
        kind: scp_objectives::types::ObjCallerKind::Human,
        steward: false,
        read_only: false,
    };
    assert_eq!(
        w.code(
            &bob,
            "obj_put",
            json!({"type": "update", "id": up["id"], "external": {"tracker": {"id": "u"}}})
        )
        .await,
        "scope_refused"
    );
    let st = w
        .ok(
            &h,
            "obj_put",
            json!({"type": "state", "space": "scp", "name": "QA", "category": "started", "external": {"tracker": {"id": "st-1"}}}),
        )
        .await;
    w.ok(
        &h,
        "obj_rm",
        json!({"type": "state", "space": "scp", "id": st["id"]}),
    )
    .await;
    let again = w
        .ok(
            &h,
            "obj_put",
            json!({"type": "state", "space": "scp", "name": "QA2", "category": "started", "external": {"tracker": {"id": "st-1"}}}),
        )
        .await;
    assert_eq!(again["external"], json!({"tracker": {"id": "st-1"}}));
    let many: Map<String, Value> = (0..16)
        .map(|n| (format!("s{n}"), json!({"id": "1"})))
        .collect();
    let full = w
        .ok(
            &h,
            "obj_create",
            json!({"space": "scp", "kind": "issue", "title": "full", "external": many}),
        )
        .await;
    assert_eq!(
        w.code(
            &h,
            "obj_update",
            json!({"item": full["id"], "set": {"ext_key": "k"}})
        )
        .await,
        "invalid_params"
    );
    let page = |filter: Value| json!({"space": "scp", "filter": filter, "sort": [{"field": "number", "dir": "asc"}]});
    let (pid, fid) = (
        p["id"].as_str().unwrap().to_owned(),
        full["id"].as_str().unwrap().to_owned(),
    );
    for (filter, want) in [
        (
            json!({"field": "external", "op": "null"}),
            vec![pid.clone()],
        ),
        (
            json!({"field": "external", "op": "neq", "value": "tracker:100"}),
            vec![pid.clone(), fid.clone()],
        ),
        (
            json!({"field": "external", "op": "nin", "value": ["tracker:100", "s3:1"]}),
            vec![pid.clone()],
        ),
    ] {
        assert_eq!(
            ids(&w.ok(&h, "obj_items", page(filter.clone())).await),
            want,
            "{filter}"
        );
    }
    w.ok(
        &h,
        "obj_update",
        json!({"item": i["id"], "set": {"external": {"zeta": {"id": "z"}, "alpha": {"id": "a"}}}}),
    )
    .await;
    let events = w
        .ok(&h, "obj_events", json!({"space": "scp", "item": i["id"]}))
        .await;
    let last = events["events"].as_array().unwrap().last().unwrap().clone();
    assert_eq!(keys(&last["changes"]["external"]["to"]), ["alpha", "zeta"]);
}

#[tokio::test]
async fn a_template_carries_no_external_entries_in_its_fields_or_its_children() {
    let (w, _) = World::seeded().await;
    let h = human();
    for extra in [
        json!({"fields": {"title": "x", "external": {"tracker": {"id": "1"}}}}),
        json!({"children": [{"kind": "issue", "title": "c", "external": {"tracker": {"id": "2"}}}]}),
        json!({"fields": {"title": "x", "ext_key": "shared-1"}}),
        json!({"children": [{"kind": "issue", "title": "c", "ext_key": "shared-2"}]}),
    ] {
        let mut p = json!({"type": "template", "space": "scp", "kind": "issue", "name": "t", "fields": {"title": "x"}});
        p.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        assert_eq!(w.code(&h, "obj_put", p).await, "invalid_params", "{extra}");
    }
    let ok = w
        .ok(
            &h,
            "obj_put",
            json!({"type": "template", "space": "scp", "kind": "issue", "name": "t", "fields": {"title": "x"}}),
        )
        .await;
    assert_eq!(
        w.code(
            &h,
            "obj_put",
            json!({"type": "template", "id": ok["id"], "fields": {"external": {"tracker": {"id": "1"}}}})
        )
        .await,
        "invalid_params"
    );
}

#[tokio::test]
async fn external_lists_fit_the_bind_limit_and_ext_terms_keep_their_text() {
    let (w, _) = World::seeded().await;
    let h = human();
    let long = "t".repeat(256);
    let mut made = Vec::new();
    for extra in [
        json!({"ext_key": "0007"}),
        json!({"ext_key": "7"}),
        json!({"external": {"tracker": {"id": long}}}),
        json!({"external": {"tracker": {"id": "T-1"}}}),
    ] {
        let mut p = json!({"space": "scp", "kind": "issue", "title": "x"});
        p.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        made.push(
            w.ok(&h, "obj_create", p).await["id"]
                .as_str()
                .unwrap()
                .to_owned(),
        );
    }
    let (zeros, seven, long_item, t1) = (&made[0], &made[1], &made[2], &made[3]);
    let list = |first: &str| -> Value {
        let mut values = vec![json!(first)];
        values.extend((0..499).map(|n| json!(format!("tracker:none-{n}"))));
        Value::Array(values)
    };
    let wide = |op: &str, first: &str| json!({"and": (0..40).map(|_| json!({"field": "external", "op": op, "value": list(first)})).collect::<Vec<_>>()});
    let page = |filter: Value| json!({"space": "scp", "filter": filter, "sort": [{"field": "number", "dir": "asc"}]});
    for (filter, want) in [
        (wide("in", "tracker:T-1"), vec![t1]),
        (wide("nin", "key:7"), vec![zeros, long_item, t1]),
        (json!("ext:0007"), vec![zeros]),
        (json!("ext:7"), vec![seven]),
        (json!("ext:0007,tracker:missing"), vec![zeros]),
        (json!(format!("ext:tracker:{long}")), vec![long_item]),
        (
            json!({"field": "external", "op": "eq", "value": format!("tracker:{long}")}),
            vec![long_item],
        ),
    ] {
        let got = ids(&w.ok(&h, "obj_items", page(filter.clone())).await);
        let want: Vec<String> = want.into_iter().cloned().collect();
        let shown: String = filter.to_string().chars().take(80).collect();
        assert_eq!(got, want, "{shown}");
    }
}

#[tokio::test]
async fn an_external_url_needs_an_http_scheme_and_a_host() {
    let (w, _) = World::seeded().await;
    let h = human();
    let create = |url: &str| json!({"space": "scp", "kind": "issue", "title": "u", "external": {"web": {"id": url, "url": url}}});
    for url in [
        "https://",
        "http:///x",
        "https://host:99999/",
        "https://ho st/",
        "https://[zz]/",
        "https://[dead]/",
        "https://[1.2.3.4]/",
        "ftp://host/",
        "https://@/",
    ] {
        assert_eq!(
            w.code(&h, "obj_create", create(url)).await,
            "invalid_params",
            "{url}"
        );
    }
    for url in [
        "https://tracker.test",
        "http://tracker.test:8080/a?b#c",
        "https://[::1]:443/x",
        "https://bücher.test/",
    ] {
        assert_eq!(
            w.ok(&h, "obj_create", create(url)).await["external"]["web"]["url"],
            url
        );
    }
}
