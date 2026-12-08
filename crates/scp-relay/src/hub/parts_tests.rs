use super::tests::{bridge, request};
use super::*;

fn rows(hibernated: usize, live: usize) -> Vec<Value> {
    let mut rows: Vec<Value> = (0..hibernated)
        .map(|i| json!({"address":format!("local/h{i}"),"kind":"agent","presence":"hibernated","wake":"hook:vm","harness":"cli","tree":format!("h{i}"),"parent_ep":null,"depth":0}))
        .collect();
    rows.extend((0..live).map(|i| json!({"address":format!("local/live{i}"),"kind":"agent","presence":"online","harness":"cli","tree":format!("live{i}"),"parent_ep":null,"depth":0})));
    rows
}

async fn mirror(hub: &Hub, account: &Arc<Mutex<AccountHub>>, id: &str, list: &[Value], sync: &str) {
    let parts = list.len().div_ceil(1000);
    for (i, chunk) in list.chunks(1000).enumerate() {
        let result = hub
            .call(
                account,
                id,
                request(
                    10 + i as i64,
                    "mirror",
                    json!({"endpoints":chunk,"full":i == 0,"sync":{"id":sync,"part":i + 1,"parts":parts}}),
                ),
                false,
            )
            .await;
        assert!(result.get("error").is_none(), "{result}");
    }
}

/// every frame queued on a bridge socket, a queued batch split into its frames
fn frames(rx: &mut mpsc::Receiver<String>) -> Vec<Value> {
    let mut out = Vec::new();
    while let Ok(text) = rx.try_recv() {
        for line in text.split('\n') {
            out.push(serde_json::from_str(line).unwrap());
        }
    }
    out
}

fn endpoint_frames_of(frames: &[Value], machine: &str) -> Vec<Value> {
    frames
        .iter()
        .filter(|f| f["method"] == "endpoints" && f["params"]["machine"] == machine)
        .map(|f| f["params"].clone())
        .collect()
}

fn within_bounds(parts: &[Value]) {
    for part in parts {
        let views = part["endpoints"].as_array().unwrap();
        assert!(views.len() <= notify::PART_VIEWS);
        let bytes: usize = views.iter().map(notify::part_bytes).sum();
        assert!(bytes <= notify::PART_BYTES, "{bytes}");
    }
}

#[tokio::test]
async fn a_full_announcement_past_one_part_goes_out_in_parts_with_full_on_the_first() {
    let (hub, g) = super::tests::fixture().await;
    let (_, _, mut watcher) = bridge(&hub, &g, "watcher").await;
    let (account, id, _rx) = bridge(&hub, &g, "big").await;
    mirror(&hub, &account, &id, &rows(6000, 30), "s1").await;
    let sent = frames(&mut watcher);
    let all = endpoint_frames_of(&sent, "big");
    let start = all.iter().rposition(|p| p["sync"]["part"] == 1).unwrap();
    let parts = &all[start..];
    assert!(parts.len() > 1);
    for (i, part) in parts.iter().enumerate() {
        assert_eq!(part["full"], i == 0);
        assert_eq!(part["sync"]["part"], i + 1);
        assert_eq!(part["sync"]["parts"], parts.len());
    }
    within_bounds(parts);
    let total: usize = parts
        .iter()
        .map(|p| p["endpoints"].as_array().unwrap().len())
        .sum();
    assert_eq!(total, 6030);
}

#[tokio::test]
async fn a_paged_hello_names_big_machines_in_follow_and_queues_them_after_the_response() {
    let (hub, g) = super::tests::fixture().await;
    let (account, id, _rx) = bridge(&hub, &g, "big").await;
    mirror(&hub, &account, &id, &rows(6000, 30), "s1").await;
    let (small_account, small, _srx) = bridge(&hub, &g, "small").await;
    mirror(&hub, &small_account, &small, &rows(0, 3), "s2").await;
    let conn = crate::random("socket_");
    let (texts, mut rx) = mpsc::channel(1024);
    let (close, _) = watch::channel(None);
    account.lock().await.connections.insert(
        conn.clone(),
        Connection {
            grant: Some(g.clone()),
            socket: Some(SocketHandle { texts, close }),
            ..Connection::default()
        },
    );
    let hello = hub
        .call(
            &account,
            &conn,
            request(
                1,
                "hello",
                json!({"protocol":"scp/1","bridge":true,"machine":"paged","parts":true}),
            ),
            false,
        )
        .await;
    let result = &hello["result"];
    assert!(
        result["capabilities"]
            .as_array()
            .unwrap()
            .contains(&json!("endpoint_parts"))
    );
    assert_eq!(result["follow"], json!(["big"]));
    let inline: Vec<&str> = result["endpoints"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v["machine"].as_str().unwrap())
        .collect();
    assert_eq!(inline, vec!["small"; 3]);
    let follow = account.lock().await.take_follow_ups(&conn);
    let parts: Vec<Value> = follow
        .iter()
        .map(|text| serde_json::from_str::<Value>(text).unwrap()["params"].clone())
        .collect();
    assert!(parts.len() > 1);
    assert!(parts.iter().all(|p| p["machine"] == "big"));
    assert_eq!(parts[0]["full"], true);
    assert!(parts[1..].iter().all(|p| p["full"] == false));
    within_bounds(&parts);
    assert!(endpoint_frames_of(&frames(&mut rx), "big").is_empty());
    let old = crate::random("socket_");
    let (texts, _orx) = mpsc::channel(1024);
    let (close, _) = watch::channel(None);
    account.lock().await.connections.insert(
        old.clone(),
        Connection {
            grant: Some(g.clone()),
            socket: Some(SocketHandle { texts, close }),
            ..Connection::default()
        },
    );
    let single = hub
        .call(
            &account,
            &old,
            request(
                1,
                "hello",
                json!({"protocol":"scp/1","bridge":true,"machine":"old"}),
            ),
            false,
        )
        .await;
    assert!(single["result"].get("follow").is_none());
    assert_eq!(
        single["result"]["endpoints"].as_array().unwrap().len(),
        6033
    );
    assert!(account.lock().await.take_follow_ups(&old).is_empty());
}

#[test]
fn several_frames_take_one_queue_slot() {
    let (texts, mut rx) = mpsc::channel(1);
    let (close, reason) = watch::channel(None);
    let socket = SocketHandle { texts, close };
    assert!(socket.send_many((0..40).map(|i| json!({"part":i}).to_string()).collect()));
    assert!(reason.borrow().is_none());
    assert_eq!(rx.try_recv().unwrap().split('\n').count(), 40);
}

#[tokio::test]
async fn an_announcement_made_before_the_hello_response_is_out_waits_behind_its_follow_ups() {
    let (hub, g) = super::tests::fixture().await;
    let (account, id, _rx) = bridge(&hub, &g, "big").await;
    mirror(&hub, &account, &id, &rows(6000, 30), "s1").await;
    let conn = crate::random("socket_");
    let (texts, mut rx) = mpsc::channel(1024);
    let (close, _) = watch::channel(None);
    account.lock().await.connections.insert(
        conn.clone(),
        Connection {
            grant: Some(g.clone()),
            socket: Some(SocketHandle { texts, close }),
            ..Connection::default()
        },
    );
    hub.call(
        &account,
        &conn,
        request(
            1,
            "hello",
            json!({"protocol":"scp/1","bridge":true,"machine":"paged","parts":true}),
        ),
        false,
    )
    .await;
    let mut changed = rows(0, 1)[0].clone();
    changed["title"] = json!("later");
    hub.call(
        &account,
        &id,
        request(50, "mirror", json!({"endpoints":[changed],"full":false})),
        false,
    )
    .await;
    assert!(frames(&mut rx).is_empty());
    let held: Vec<Value> = account
        .lock()
        .await
        .take_follow_ups(&conn)
        .iter()
        .map(|text| serde_json::from_str::<Value>(text).unwrap()["params"].clone())
        .collect();
    let last = held.last().unwrap();
    assert!(last.get("sync").is_none());
    assert_eq!(last["endpoints"][0]["title"], "later");
    assert!(
        held[..held.len() - 1]
            .iter()
            .all(|p| p.get("sync").is_some())
    );
}

#[test]
fn a_list_past_one_part_names_only_rows_already_sent_and_a_delta_keeps_its_renames_together() {
    let mut views: Vec<Value> = (0..notify::PART_VIEWS)
        .map(|i| json!({"address":format!("acme/m/c{i}"),"kind":"agent","parent_ep":format!("p{}", i % 5)}))
        .collect();
    views.extend(
        (0..5).map(|i| json!({"address":format!("acme/m/p{i}"),"kind":"agent","parent_ep":null})),
    );
    let parts = notify::endpoint_parts(views).unwrap();
    assert_eq!(parts.len(), 2);
    let mut sent = std::collections::HashSet::new();
    for part in &parts {
        for view in part {
            sent.insert(
                view["address"]
                    .as_str()
                    .unwrap()
                    .rsplit('/')
                    .next()
                    .unwrap()
                    .to_owned(),
            );
        }
        for view in part {
            if let Some(parent) = view["parent_ep"].as_str() {
                assert!(sent.contains(parent), "{parent}");
            }
        }
    }
    let mut delta: Vec<Value> = (0..5000)
        .map(|i| json!({"address":format!("acme/m/a{i}"),"kind":"agent","title":"x".repeat(40)}))
        .collect();
    delta[0]["was"] = json!("a4999");
    delta[4999]["was"] = json!("a0");
    delta[0]["parent_ep"] = json!("a2500");
    let frames = notify::endpoint_frames("m", delta, false, false, None).unwrap();
    assert!(frames.len() > 1);
    let renames: Vec<Value> = frames
        .iter()
        .map(|text| serde_json::from_str::<Value>(text).unwrap())
        .filter(|f| {
            f["params"]["endpoints"]
                .as_array()
                .unwrap()
                .iter()
                .any(|v| v.get("was").is_some())
        })
        .collect();
    assert_eq!(renames.len(), 1);
    let together: Vec<&str> = renames[0]["params"]["endpoints"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v["address"].as_str().unwrap())
        .collect();
    assert_eq!(together[0], "acme/m/a2500");
    assert_eq!(together.len(), 3);
}

#[tokio::test]
async fn a_watcher_gets_a_big_mirror_s_fleet_events_without_filling_its_queue() {
    let (hub, g) = super::tests::fixture().await;
    let (account, id, _rx) = bridge(&hub, &g, "big").await;
    let watcher = crate::random("socket_");
    let (texts, mut rx) = mpsc::channel(32);
    let (close, closed) = watch::channel(None);
    account.lock().await.connections.insert(
        watcher.clone(),
        Connection {
            grant: Some(g.clone()),
            socket: Some(SocketHandle { texts, close }),
            ..Connection::default()
        },
    );
    for (n, (method, params)) in [
        (
            "hello",
            json!({"protocol":"scp/1","bridge":true,"machine":"watcher"}),
        ),
        ("watch", json!({})),
    ]
    .into_iter()
    .enumerate()
    {
        let answer = hub
            .call(
                &account,
                &watcher,
                request(n as i64 + 1, method, params),
                false,
            )
            .await;
        assert!(answer.get("error").is_none(), "{answer}");
    }
    while rx.try_recv().is_ok() {}
    mirror(&hub, &account, &id, &rows(200, 30), "s1").await;
    assert!(closed.borrow().is_none());
    let events = frames(&mut rx)
        .into_iter()
        .filter(|f| f["method"] == "fleet" && f["params"]["type"] == "presence")
        .count();
    assert_eq!(events, 230);
}

#[tokio::test]
async fn a_delta_that_closes_a_link_cycle_through_a_row_it_does_not_name_drops_the_link() {
    let (hub, g) = super::tests::fixture().await;
    let (account, id, _rx) = bridge(&hub, &g, "host").await;
    let view = |handle: &str, extra: Value| {
        let mut v = json!({"address":format!("local/{handle}"),"kind":"agent","presence":"online","harness":"cli","tree":handle,"parent_ep":null,"depth":0});
        for (k, val) in extra.as_object().unwrap() {
            v[k] = val.clone();
        }
        v
    };
    let call = |n: i64, params: Value| request(n, "mirror", params);
    let first = hub
        .call(
            &account,
            &id,
            call(
                2,
                json!({"endpoints":[view("a", json!({})), view("c", json!({"parent_addr":"host/a"})), view("b", json!({"tree":"c","parent_ep":"c","depth":1}))],"full":true}),
            ),
            false,
        )
        .await;
    assert!(first.get("error").is_none(), "{first}");
    let delta = hub
        .call(
            &account,
            &id,
            call(
                3,
                json!({"endpoints":[view("a", json!({"parent_addr":"host/b"})), view("b", json!({"tree":"c","parent_ep":"c","depth":1}))]}),
            ),
            false,
        )
        .await;
    assert!(delta.get("error").is_none(), "{delta}");
    let held = account.lock().await;
    let rows = held
        .store
        .endpoints(&held.account_id, Some("host"))
        .await
        .unwrap();
    let a = rows.iter().find(|e| e.handle == "a").unwrap();
    assert!(fields(a)["parent_addr"].is_null(), "{}", a.fields);
}
