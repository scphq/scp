//! Backend conformance suite. Each invocation requires a fresh, empty store.
use crate::*;
use std::collections::{BTreeMap, BTreeSet};

#[cfg(test)]
tokio::task_local! {
    static STATEMENTS: std::cell::RefCell<Vec<String>>;
}

#[cfg(test)]
pub(crate) fn record_sql(sql: &str) {
    let _ = STATEMENTS.try_with(|statements| statements.borrow_mut().push(sql.to_owned()));
}

/// Exercise every store method, cross-account isolation, rollback, ordering,
/// expiry boundaries and concurrent single-use redemption on an empty store.
/// Stores that opt into objectives mail also run the holder change checks.
pub async fn run_suite(s: Arc<dyn RelayStore>) {
    let a = s
        .create_account(Account {
            id: "a".into(),
            handle: "alpha".into(),
            created_at: 10,
        })
        .await
        .unwrap();
    let b = s
        .create_account(Account {
            id: "b".into(),
            handle: "beta".into(),
            created_at: 10,
        })
        .await
        .unwrap();
    assert_eq!(
        s.create_account(Account {
            id: "unused".into(),
            handle: "alpha".into(),
            created_at: 99
        })
        .await
        .unwrap(),
        a
    );
    assert_eq!(s.account("alpha").await.unwrap(), Some(a.clone()));
    assert!(s.account("absent").await.unwrap().is_none());
    let accounts = s.accounts().await.unwrap();
    assert!(accounts.contains(&a) && accounts.contains(&b));
    credential_counts_suite(s.clone()).await;
    contacts_suite(s.clone()).await;
    topics_suite(s.clone()).await;
    xinbox_suite(s.clone()).await;
    for account in [&a, &b] {
        let m = Member {
            id: format!("{}m", account.id),
            account_id: account.id.clone(),
            name: "operator".into(),
            email: Some("operator@example.test".into()),
            role: Role::Owner,
            created_at: 20,
        };
        s.create_member(m.clone()).await.unwrap();
        assert!(matches!(
            s.create_member(m.clone()).await,
            Err(StoreError::Conflict)
        ));
        assert_eq!(
            s.member(&account.id, "operator").await.unwrap(),
            Some(m.clone())
        );
        assert_eq!(s.members(&account.id).await.unwrap(), vec![m]);
    }
    assert!(s.member("absent", "operator").await.unwrap().is_none());
    let first = Member {
        id: "first".into(),
        account_id: "a".into(),
        name: "operator".into(),
        email: None,
        role: Role::Member,
        created_at: 99,
    };
    assert_eq!(s.ensure_member(first, true).await.unwrap().id, "am");
    let second = Member {
        id: "second".into(),
        account_id: "a".into(),
        name: "second".into(),
        email: None,
        role: Role::Admin,
        created_at: 99,
    };
    assert_eq!(
        s.ensure_member(second, true).await.unwrap().role,
        Role::Member
    );
    let third = Member {
        id: "third".into(),
        account_id: "a".into(),
        name: "third".into(),
        email: None,
        role: Role::Admin,
        created_at: 100,
    };
    assert_eq!(
        s.ensure_member(third, false).await.unwrap().role,
        Role::Admin
    );
    s.create_account(Account {
        id: "c".into(),
        handle: "gamma".into(),
        created_at: 10,
    })
    .await
    .unwrap();
    let mut member_tasks = tokio::task::JoinSet::new();
    for n in 0..8 {
        let s = s.clone();
        member_tasks.spawn(async move {
            s.ensure_member(
                Member {
                    id: format!("cm{n}"),
                    account_id: "c".into(),
                    name: format!("member{n}"),
                    email: None,
                    role: Role::Member,
                    created_at: 20,
                },
                true,
            )
            .await
        });
    }
    let mut owners = 0;
    while let Some(m) = member_tasks.join_next().await {
        if m.unwrap().unwrap().role == Role::Owner {
            owners += 1;
        }
    }
    assert_eq!(owners, 1);

    let c = credential("credential", "a", "am");
    s.create_credential(c.clone()).await.unwrap();
    assert!(matches!(
        s.create_credential(c.clone()).await,
        Err(StoreError::Conflict)
    ));
    let identity = match s.credential_by_hash(&c.secret_hash, 30).await.unwrap() {
        CredentialLookup::Active(i) => i,
        _ => panic!("active credential missing"),
    };
    assert_eq!(identity.account, a);
    assert_eq!(identity.member.id, "am");
    assert_eq!(
        s.credential_by_id(&c.id, 30).await.unwrap(),
        CredentialLookup::Active(identity)
    );
    assert_eq!(
        s.credential_by_hash("absent", 30).await.unwrap(),
        CredentialLookup::Invalid
    );
    assert_eq!(
        s.credential_by_id("absent", 30).await.unwrap(),
        CredentialLookup::Invalid
    );
    s.touch_credential(&c.id, 50).await.unwrap();
    s.touch_credential(&c.id, 40).await.unwrap();
    match s.credential_by_id(&c.id, 30).await.unwrap() {
        CredentialLookup::Active(i) => assert_eq!(i.credential.last_used_at, Some(50)),
        _ => panic!("credential missing"),
    }
    assert!(matches!(
        s.touch_credential("absent", 40).await,
        Err(StoreError::NotFound)
    ));
    let mut expired = credential("expired", "a", "am");
    expired.expires_at = Some(60);
    s.create_credential(expired.clone()).await.unwrap();
    assert!(matches!(
        s.credential_by_hash(&expired.secret_hash, 59)
            .await
            .unwrap(),
        CredentialLookup::Active(_)
    ));
    assert_eq!(
        s.credential_by_hash(&expired.secret_hash, 60)
            .await
            .unwrap(),
        CredentialLookup::Expired
    );
    assert!(s.revoke_credential(&expired.id, 61).await.unwrap());
    assert_eq!(
        s.credential_by_id(&expired.id, 62).await.unwrap(),
        CredentialLookup::Revoked
    );
    assert!(s.revoke_credential(&c.id, 60).await.unwrap());
    assert!(!s.revoke_credential(&c.id, 70).await.unwrap());
    assert!(!s.revoke_credential("absent", 70).await.unwrap());
    let bound = Machine {
        name: "bound".into(),
        binding: None,
        token_id: c.id.clone(),
        actor_id: "am".into(),
        user_id: "a".into(),
        kind: "bridge".into(),
        created_at: 70,
        last_seen: None,
    };
    s.put_machine("a", bound.clone()).await.unwrap();
    assert!(
        s.revoked_bindings()
            .await
            .unwrap()
            .contains(&("a".to_owned(), bound.clone()))
    );
    let tomb = Tombstone {
        name: "bound".into(),
        actor_id: Some("am".into()),
        user_id: Some("a".into()),
        at: 71,
    };
    assert!(
        !s.release_machine("a", "bound", "another", tomb.clone())
            .await
            .unwrap()
    );
    assert!(
        s.release_machine("a", "bound", &c.id, tomb.clone())
            .await
            .unwrap()
    );
    assert!(!s.release_machine("a", "bound", &c.id, tomb).await.unwrap());
    assert!(
        s.tombstones("a")
            .await
            .unwrap()
            .iter()
            .any(|t| t.name == "bound")
    );
    assert!(
        !s.revoked_bindings()
            .await
            .unwrap()
            .iter()
            .any(|(_, m)| m.name == "bound")
    );
    assert!(s.remove_tombstone("a", "bound").await.unwrap());
    assert_eq!(
        s.credential_by_hash(&c.secret_hash, 70).await.unwrap(),
        CredentialLookup::Revoked
    );
    let mut wrong = credential("wrong", "a", "bm");
    assert!(matches!(
        s.create_credential(wrong.clone()).await,
        Err(StoreError::Conflict)
    ));
    wrong.member_id = "am".into();
    s.create_credential(wrong).await.unwrap();

    let code = device("code");
    s.create_device_code(code.clone()).await.unwrap();
    assert!(matches!(
        s.create_device_code(code.clone()).await,
        Err(StoreError::Conflict)
    ));
    assert_eq!(
        s.device_code(&code.user_code).await.unwrap(),
        Some(code.clone())
    );
    assert!(s.device_code("absent").await.unwrap().is_none());
    assert_eq!(
        s.poll_device("absent", 100, 5000).await.unwrap(),
        DevicePoll::Invalid
    );
    assert_eq!(
        s.poll_device(&code.device_code_hash, 100, 5000)
            .await
            .unwrap(),
        DevicePoll::Pending
    );
    assert_eq!(
        s.poll_device(&code.device_code_hash, 101, 5000)
            .await
            .unwrap(),
        DevicePoll::SlowDown
    );
    assert_eq!(
        s.poll_device(&code.device_code_hash, 5101, 5000)
            .await
            .unwrap(),
        DevicePoll::Pending
    );
    assert!(matches!(
        s.approve_device("absent", "a", "am", 100).await,
        Err(StoreError::NotFound)
    ));
    assert!(matches!(
        s.approve_device(&code.user_code, "a", "bm", 100).await,
        Err(StoreError::Conflict)
    ));
    s.approve_device(&code.user_code, "a", "am", 5200)
        .await
        .unwrap();
    assert!(matches!(
        s.approve_device(&code.user_code, "a", "am", 5300).await,
        Err(StoreError::Conflict)
    ));
    assert!(matches!(
        s.deny_device(&code.user_code, 5300).await,
        Err(StoreError::Conflict)
    ));
    assert!(matches!(
        s.poll_device(&code.device_code_hash, 10101, 5000)
            .await
            .unwrap(),
        DevicePoll::Approved(_)
    ));
    let mut bad = credential("bad-device", "a", "am");
    bad.kind = CredentialKind::Device;
    bad.name = code.label.clone();
    bad.secret_hash = c.secret_hash.clone();
    assert!(matches!(
        s.redeem_device(&code.device_code_hash, bad, 11000).await,
        Err(StoreError::Conflict)
    ));
    assert_eq!(
        s.device_code(&code.user_code).await.unwrap().unwrap().state,
        DeviceState::Approved
    );
    let mut tasks = tokio::task::JoinSet::new();
    for n in 0..12 {
        let s = s.clone();
        let code = code.clone();
        tasks.spawn(async move {
            let mut c = credential(&format!("redeem-{n}"), "a", "am");
            c.kind = CredentialKind::Device;
            c.name = code.label;
            s.redeem_device(&code.device_code_hash, c, 12000).await
        });
    }
    let mut winners = 0;
    while let Some(result) = tasks.join_next().await {
        match result.unwrap() {
            Ok(()) => winners += 1,
            Err(StoreError::Conflict) => {}
            Err(e) => panic!("redemption error: {e}"),
        }
    }
    assert_eq!(winners, 1);
    assert_eq!(
        s.poll_device(&code.device_code_hash, 13000, 5000)
            .await
            .unwrap(),
        DevicePoll::Invalid
    );
    let denied = device("denied");
    s.create_device_code(denied.clone()).await.unwrap();
    s.deny_device(&denied.user_code, 100).await.unwrap();
    assert_eq!(
        s.poll_device(&denied.device_code_hash, 101, 5000)
            .await
            .unwrap(),
        DevicePoll::Denied
    );
    let expired = device("expired-code");
    s.create_device_code(expired.clone()).await.unwrap();
    assert_eq!(
        s.poll_device(&expired.device_code_hash, expired.expires_at, 5000)
            .await
            .unwrap(),
        DevicePoll::Expired
    );
    assert!(matches!(
        s.deny_device(&expired.user_code, expired.expires_at).await,
        Err(StoreError::Conflict)
    ));

    s.purge_device_codes(900000).await.unwrap();
    let pending = device("cleanup-pending");
    let approved = device("cleanup-approved");
    let denied = device("cleanup-denied");
    let redeemed = device("cleanup-redeemed");
    let mut expired = device("cleanup-expired");
    expired.expires_at = 1;
    for code in [&pending, &approved, &denied, &redeemed, &expired] {
        s.create_device_code(code.clone()).await.unwrap();
    }
    s.approve_device(&approved.user_code, "a", "am", 0)
        .await
        .unwrap();
    s.deny_device(&denied.user_code, 0).await.unwrap();
    s.approve_device(&redeemed.user_code, "a", "am", 0)
        .await
        .unwrap();
    let mut login = credential("cleanup-login", "a", "am");
    login.kind = CredentialKind::Device;
    login.name = redeemed.label.clone();
    s.redeem_device(&redeemed.device_code_hash, login, 0)
        .await
        .unwrap();
    assert_eq!(s.purge_device_codes(1).await.unwrap(), 2);
    for code in [&expired, &redeemed] {
        assert!(s.device_code(&code.user_code).await.unwrap().is_none());
    }
    for code in [&pending, &approved, &denied] {
        assert!(s.device_code(&code.user_code).await.unwrap().is_some());
    }
    for n in 0..998 {
        s.create_device_code(device(&format!("capacity-{n}")))
            .await
            .unwrap();
    }
    let mut tasks = tokio::task::JoinSet::new();
    for n in 0..12 {
        let s = s.clone();
        tasks.spawn(async move {
            s.create_device_code(device(&format!("capacity-race-{n}")))
                .await
        });
    }
    let mut winners = 0;
    while let Some(result) = tasks.join_next().await {
        match result.unwrap() {
            Ok(()) => winners += 1,
            Err(StoreError::Capacity) => {}
            Err(e) => panic!("device code error: {e}"),
        }
    }
    assert_eq!(winners, 1);
    assert_eq!(s.purge_device_codes(900000).await.unwrap(), 1002);
    assert_eq!(s.purge_device_codes(900000).await.unwrap(), 0);
    s.create_device_code(device("after-capacity"))
        .await
        .unwrap();

    let machine = Machine {
        name: "laptop".into(),
        binding: Some("b_0123456789abcdef0123456789abcdef".into()),
        token_id: c.id.clone(),
        actor_id: "am".into(),
        user_id: "a".into(),
        kind: "bridge".into(),
        created_at: 100,
        last_seen: Some(110),
    };
    for account in ["a", "b"] {
        s.put_machine(account, machine.clone()).await.unwrap();
    }
    assert_eq!(s.machines("a").await.unwrap(), vec![machine.clone()]);
    let mut legacy = serde_json::to_value(&machine).unwrap();
    legacy.as_object_mut().unwrap().remove("binding");
    let legacy: Machine = serde_json::from_value(legacy).unwrap();
    assert_eq!(legacy.binding, None);
    let tomb = Tombstone {
        name: machine.name.clone(),
        actor_id: Some("am".into()),
        user_id: Some("a".into()),
        at: 120,
    };
    s.remove_machine("a", &machine.name, Some(tomb.clone()))
        .await
        .unwrap();
    assert!(s.machines("a").await.unwrap().is_empty());
    assert_eq!(s.machines("b").await.unwrap().len(), 1);
    assert_eq!(s.tombstones("a").await.unwrap(), vec![tomb.clone()]);
    assert!(s.tombstones("b").await.unwrap().is_empty());
    s.put_state("a", "idle_since", Some("123")).await.unwrap();
    let mut rebound = machine.clone();
    rebound.binding = Some("b_fedcba9876543210fedcba9876543210".into());
    s.put_machine("a", rebound.clone()).await.unwrap();
    let refresh = |m: &Machine| HubWrite {
        require_bindings: vec![(m.name.clone(), m.binding.clone())],
        machines: vec![m.clone()],
        ..HubWrite::default()
    };
    assert!(matches!(
        s.hub_write("a", refresh(&machine)).await,
        Err(StoreError::Conflict)
    ));
    s.hub_write("a", refresh(&rebound)).await.unwrap();
    assert_eq!(s.machines("a").await.unwrap(), vec![rebound]);
    assert_eq!(s.machines("b").await.unwrap(), vec![machine.clone()]);
    assert!(s.tombstones("a").await.unwrap().is_empty());
    assert!(s.state("a", "idle_since").await.unwrap().is_none());
    s.remove_machine("a", &machine.name, Some(tomb))
        .await
        .unwrap();
    assert!(s.remove_tombstone("a", &machine.name).await.unwrap());
    assert!(!s.remove_tombstone("a", &machine.name).await.unwrap());
    assert!(matches!(
        s.remove_machine("a", "absent", None).await,
        Err(StoreError::NotFound)
    ));
    let mut ep = Endpoint {
        id: "endpoint".into(),
        machine: "laptop".into(),
        handle: "agent".into(),
        kind: "agent".into(),
        token_hash: Some("endpoint-hash".into()),
        last_seen: Some(100),
        created_at: 90,
        fields: "{\"labels\":{}}".into(),
    };
    for account in ["a", "b"] {
        s.put_endpoint(account, ep.clone()).await.unwrap();
    }
    ep.last_seen = Some(200);
    s.put_endpoint("a", ep.clone()).await.unwrap();
    assert_eq!(
        s.endpoints("a", Some("laptop")).await.unwrap(),
        vec![ep.clone()]
    );
    assert_eq!(s.endpoints("a", None).await.unwrap(), vec![ep.clone()]);
    assert!(s.endpoints("a", Some("other")).await.unwrap().is_empty());
    assert_eq!(
        s.endpoints_named("a", "laptop", &[ep.handle.clone(), "absent".into()])
            .await
            .unwrap(),
        vec![ep.clone()]
    );
    assert!(
        s.endpoints_named("a", "other", std::slice::from_ref(&ep.handle))
            .await
            .unwrap()
            .is_empty()
    );
    for (id, handle, fields) in [
        (
            "waking",
            "w1",
            r#"{"waking_until":5,"rules":{"waking_until":null}}"#,
        ),
        ("idle", "w2", r#"{"waking_until":null}"#),
        ("nul", "w3", r#"{"labels":{"k":"a\u0000b"}}"#),
    ] {
        s.put_endpoint(
            "a",
            Endpoint {
                id: id.into(),
                handle: handle.into(),
                token_hash: None,
                fields: fields.into(),
                ..ep.clone()
            },
        )
        .await
        .unwrap();
    }
    let waking: Vec<String> = s
        .endpoints_waking("a", Some("laptop"))
        .await
        .unwrap()
        .into_iter()
        .map(|e| e.id)
        .collect();
    assert_eq!(waking, ["waking"]);
    assert_eq!(s.endpoints_waking("a", None).await.unwrap().len(), 1);
    for id in ["waking", "idle", "nul"] {
        s.remove_endpoint("a", id).await.unwrap();
    }
    let many: Vec<String> = (0..1200)
        .map(|i| format!("h{i}"))
        .chain([ep.handle.clone()])
        .collect();
    assert_eq!(
        s.endpoints_named("a", "laptop", &many).await.unwrap(),
        vec![ep.clone()]
    );
    assert_eq!(
        s.endpoints("b", None)
            .await
            .unwrap()
            .first()
            .unwrap()
            .last_seen,
        Some(100)
    );
    assert!(s.remove_endpoint("a", &ep.id).await.unwrap());
    assert!(!s.remove_endpoint("a", &ep.id).await.unwrap());
    assert_eq!(s.endpoints("b", None).await.unwrap().len(), 1);

    let msg = message("message");
    let idem = Idempotency {
        from_ep: "sender".into(),
        client_id: "retry".into(),
        payload_hash: "digest".into(),
        result: "{\"ok\":true}".into(),
        created_at: 100,
    };
    let ds = vec![
        NewDelivery {
            endpoint: "recipient".into(),
            expires_at: 1000,
            state: "{}".into(),
        },
        NewDelivery {
            endpoint: "recipient".into(),
            expires_at: 1000,
            state: "{}".into(),
        },
    ];
    let stored = s
        .store_message("a", msg.clone(), ds.clone(), Some(idem.clone()))
        .await
        .unwrap();
    assert_eq!(stored.len(), 2);
    assert!(stored[0].seq < stored[1].seq);
    assert_eq!(s.message("a", &msg.id).await.unwrap(), Some(msg.clone()));
    assert!(s.message("b", &msg.id).await.unwrap().is_none());
    assert!(s.deliveries("b", "recipient", 0).await.unwrap().is_empty());
    assert_eq!(
        s.deliveries("a", "recipient", stored[0].seq).await.unwrap(),
        vec![stored[1].clone()]
    );
    assert_eq!(
        s.idempotency("a", "sender", "retry").await.unwrap(),
        Some(idem.clone())
    );
    assert!(
        s.idempotency("b", "sender", "retry")
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(
        s.open_deliveries("a", "recipient", 0, 999, 1)
            .await
            .unwrap(),
        vec![stored[0].clone()]
    );
    assert_eq!(
        s.open_deliveries("a", "recipient", stored[0].seq, 999, 200)
            .await
            .unwrap(),
        vec![stored[1].clone()]
    );
    assert!(
        s.open_deliveries("b", "recipient", 0, 999, 200)
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        s.open_delivery_count("a", "recipient", 999).await.unwrap(),
        2
    );
    assert_eq!(
        s.open_delivery_count("b", "recipient", 999).await.unwrap(),
        0
    );
    assert_eq!(s.open_delivery_count("a", "absent", 999).await.unwrap(), 0);
    assert_eq!(
        s.open_delivery_count("a", "recipient", 1000).await.unwrap(),
        0
    );
    assert!(
        s.open_deliveries("a", "recipient", 0, 1000, 200)
            .await
            .unwrap()
            .is_empty()
    );
    for rejected in [false, true] {
        let mut d = stored[0].clone();
        if rejected {
            d.rejected_at = Some(300);
        } else {
            d.acked_at = Some(300);
        }
        s.update_delivery("a", d).await.unwrap();
        assert_eq!(
            s.open_delivery_count("a", "recipient", 999).await.unwrap(),
            1
        );
        assert_eq!(
            s.open_deliveries("a", "recipient", 0, 999, 200)
                .await
                .unwrap(),
            vec![stored[1].clone()]
        );
    }
    s.update_delivery("a", stored[0].clone()).await.unwrap();
    let mut delivery = stored[0].clone();
    delivery.acked_at = Some(300);
    delivery.rejected_at = Some(301);
    delivery.rejection = Some("rejected".into());
    delivery.state = "{\"offered_until\":10}".into();
    s.update_delivery("a", delivery.clone()).await.unwrap();
    assert_eq!(
        s.deliveries("a", "recipient", 0).await.unwrap().first(),
        Some(&delivery)
    );
    assert!(matches!(
        s.update_delivery("b", delivery).await,
        Err(StoreError::NotFound)
    ));
    assert!(matches!(
        s.store_message("a", message("rollback"), ds.clone(), Some(idem))
            .await,
        Err(StoreError::Conflict)
    ));
    assert!(s.message("a", "rollback").await.unwrap().is_none());
    assert_eq!(s.deliveries("a", "recipient", 0).await.unwrap().len(), 2);
    let invalid = vec![
        ds[0].clone(),
        NewDelivery {
            state: "invalid-json".into(),
            ..ds[0].clone()
        },
    ];
    assert!(matches!(
        s.store_message("a", message("rollback-json"), invalid, None)
            .await,
        Err(StoreError::Conflict)
    ));
    assert!(s.message("a", "rollback-json").await.unwrap().is_none());
    assert_eq!(s.deliveries("a", "recipient", 0).await.unwrap().len(), 2);
    s.store_message("b", msg, ds, None).await.unwrap();
    assert_eq!(s.purge_messages("a", 1000, 101).await.unwrap(), 1);
    assert!(s.deliveries("a", "recipient", 0).await.unwrap().is_empty());
    assert!(
        s.idempotency("a", "sender", "retry")
            .await
            .unwrap()
            .is_none()
    );
    assert!(s.message("b", "message").await.unwrap().is_some());
    s.put_state("a", "key", Some("{\"n\":1}")).await.unwrap();
    s.put_state("b", "key", Some("2")).await.unwrap();
    assert_eq!(s.state("a", "key").await.unwrap(), Some("{\"n\":1}".into()));
    s.put_state("a", "key", Some("3")).await.unwrap();
    assert_eq!(s.state("a", "key").await.unwrap(), Some("3".into()));
    s.put_state("a", "key", None).await.unwrap();
    assert!(s.state("a", "key").await.unwrap().is_none());
    assert_eq!(s.state("b", "key").await.unwrap(), Some("2".into()));
    for local in [false, true] {
        let event = PairEvent {
            from_ep: "from".into(),
            to_ep: "to".into(),
            at: 100,
        };
        s.append_pair("a", event.clone(), local).await.unwrap();
        s.append_pair("b", event.clone(), local).await.unwrap();
        assert_eq!(
            s.pairs("a", Some("from"), Some("to"), 100, local)
                .await
                .unwrap(),
            vec![event.clone()]
        );
        assert_eq!(
            s.pairs("a", None, None, 100, local).await.unwrap(),
            vec![event]
        );
        assert!(
            s.pairs("a", Some("other"), None, 100, local)
                .await
                .unwrap()
                .is_empty()
        );
        assert!(
            s.pairs("a", None, None, 101, local)
                .await
                .unwrap()
                .is_empty()
        );
    }
    for log in [EventLog::Activity, EventLog::Audit] {
        let mut event = Event {
            id: 999,
            at: 100,
            kind: "send".into(),
            endpoint: Some("endpoint".into()),
            reference: Some("message".into()),
            detail: "{}".into(),
        };
        let id = s.append_event("a", log, event.clone()).await.unwrap();
        event.id = id;
        assert_eq!(s.events("a", log, 0).await.unwrap(), vec![event.clone()]);
        assert!(s.events("a", log, id).await.unwrap().is_empty());
        assert!(s.events("b", log, 0).await.unwrap().is_empty());
        s.append_event("b", log, event).await.unwrap();
    }
    s.purge_events("a", 101).await.unwrap();
    for log in [EventLog::Activity, EventLog::Audit] {
        assert!(s.events("a", log, 0).await.unwrap().is_empty());
        assert_eq!(s.events("b", log, 0).await.unwrap().len(), 1);
    }
    for local in [false, true] {
        assert!(s.pairs("a", None, None, 0, local).await.unwrap().is_empty());
        assert_eq!(s.pairs("b", None, None, 0, local).await.unwrap().len(), 1);
    }
    reply_suite(s.clone()).await;
    thread_suite(s.clone()).await;
    drop_unread_suite(s.clone()).await;
    require_suite(s.clone()).await;
    hub_suite(s.clone()).await;
    tree_suite(s.clone()).await;
    limits_suite(s.clone()).await;
    judge_suite(s.clone()).await;
}
async fn require_suite(s: Arc<dyn RelayStore>) {
    let held = |token: &str| Machine {
        name: "held".into(),
        binding: None,
        token_id: token.into(),
        actor_id: "member".into(),
        user_id: "a".into(),
        kind: "bridge".into(),
        created_at: 1,
        last_seen: Some(1),
    };
    s.put_machine("a", held("tok_one")).await.unwrap();
    let write = |require: Vec<(String, Option<String>)>| HubWrite {
        require_machines: require,
        states: vec![("wake:held".into(), Some("{}".into()))],
        machines: vec![Machine {
            last_seen: Some(9),
            ..held("tok_one")
        }],
        ..HubWrite::default()
    };
    for require in [
        vec![("held".to_owned(), Some("tok_two".to_owned()))],
        vec![("gone".to_owned(), None)],
        vec![("held".to_owned(), None), ("gone".to_owned(), None)],
    ] {
        assert!(matches!(
            s.hub_write("a", write(require)).await,
            Err(StoreError::Conflict)
        ));
        assert!(s.state("a", "wake:held").await.unwrap().is_none());
        assert_eq!(s.machines("a").await.unwrap(), vec![held("tok_one")]);
    }
    s.hub_write("a", write(vec![("held".into(), Some("tok_one".into()))]))
        .await
        .unwrap();
    assert_eq!(s.machines("a").await.unwrap()[0].last_seen, Some(9));
    assert!(s.state("a", "wake:held").await.unwrap().is_some());
    assert!(
        s.release_machine(
            "a",
            "held",
            "tok_one",
            Tombstone {
                name: "held".into(),
                actor_id: None,
                user_id: None,
                at: 10,
            },
        )
        .await
        .unwrap()
    );
    assert!(matches!(
        s.hub_write("a", write(vec![("held".into(), None)])).await,
        Err(StoreError::Conflict)
    ));
    assert!(s.machines("a").await.unwrap().is_empty());
    assert!(s.remove_tombstone("a", "held").await.unwrap());
    assert!(
        s.hub_accounts()
            .await
            .unwrap()
            .iter()
            .any(|account| account.id == "a")
    );
}
async fn drop_unread_suite(s: Arc<dyn RelayStore>) {
    let to = |endpoint: &str| NewDelivery {
        endpoint: endpoint.into(),
        expires_at: 1000,
        state: "{}".into(),
    };
    let read = s
        .store_message("a", message("gone-read"), vec![to("gone")], None)
        .await
        .unwrap()[0]
        .clone();
    s.update_delivery(
        "a",
        Delivery {
            acked_at: Some(200),
            ..read.clone()
        },
    )
    .await
    .unwrap();
    s.store_message("a", message("gone-unread"), vec![to("gone")], None)
        .await
        .unwrap();
    s.store_message(
        "a",
        message("gone-shared"),
        vec![to("gone"), to("kept")],
        None,
    )
    .await
    .unwrap();
    let mut asked = message("gone-asked");
    asked.kind = "request".into();
    s.store_message("a", asked, vec![to("gone")], None)
        .await
        .unwrap();
    s.store_message("a", message("gone-answered"), vec![to("gone")], None)
        .await
        .unwrap();
    let mut answer = message("gone-answer");
    answer.kind = "reply".into();
    answer.reply_to = Some("gone-answered".into());
    s.store_message("a", answer, vec![to("kept")], None)
        .await
        .unwrap();
    s.hub_write(
        "a",
        HubWrite {
            drop_unread: vec!["gone".into()],
            ..HubWrite::default()
        },
    )
    .await
    .unwrap();
    let left: Vec<_> = s
        .deliveries("a", "gone", 0)
        .await
        .unwrap()
        .into_iter()
        .map(|d| d.message_id)
        .collect();
    assert_eq!(left, ["gone-read"]);
    for (id, kept) in [
        ("gone-read", true),
        ("gone-unread", false),
        ("gone-shared", true),
        ("gone-asked", true),
        ("gone-answered", true),
    ] {
        assert_eq!(s.message("a", id).await.unwrap().is_some(), kept, "{id}");
    }
    assert_eq!(
        s.message_deliveries("a", "gone-shared")
            .await
            .unwrap()
            .len(),
        1
    );
}
async fn reply_suite(s: Arc<dyn RelayStore>) {
    let mut request = message("asked");
    request.kind = "request".into();
    let addressed = s
        .store_message(
            "a",
            request.clone(),
            vec![NewDelivery {
                endpoint: "responder".into(),
                expires_at: 1000,
                state: "{}".into(),
            }],
            None,
        )
        .await
        .unwrap();
    let mut reply = message("answer");
    reply.kind = "reply".into();
    reply.from_ep = "other".into();
    reply.reply_to = Some(request.id.clone());
    let delivery = NewDelivery {
        endpoint: "sender".into(),
        expires_at: 1000,
        state: "{}".into(),
    };
    s.store_message("a", reply.clone(), vec![delivery.clone()], None)
        .await
        .unwrap();
    assert!(
        s.reply_delivery("a", "sender", &request.id, 999)
            .await
            .unwrap()
            .is_none()
    );
    reply.id = "valid-answer".into();
    reply.from_ep = addressed[0].endpoint.clone();
    let mut d = s
        .store_message("a", reply, vec![delivery.clone()], None)
        .await
        .unwrap()[0]
        .clone();
    assert_eq!(
        s.reply_delivery("a", "sender", &request.id, 999)
            .await
            .unwrap(),
        Some(d.clone())
    );
    assert!(
        s.reply_delivery("b", "sender", &request.id, 999)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        s.reply_delivery("a", "other", &request.id, 999)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        s.reply_delivery("a", "sender", &request.id, 1000)
            .await
            .unwrap()
            .is_none()
    );
    d.acked_at = Some(500);
    s.update_delivery("a", d.clone()).await.unwrap();
    assert_eq!(
        s.reply_delivery("a", "sender", &request.id, 999)
            .await
            .unwrap(),
        Some(d)
    );
    let request = message("forwarded-ask");
    s.store_message("a", request.clone(), vec![], None)
        .await
        .unwrap();
    let mut reply = message("forwarded-answer");
    reply.kind = "reply".into();
    reply.reply_to = Some(request.id.clone());
    let d = s
        .store_message("a", reply, vec![delivery], None)
        .await
        .unwrap()[0]
        .clone();
    assert_eq!(
        s.reply_delivery("a", "sender", &request.id, 999)
            .await
            .unwrap(),
        Some(d)
    );
}
async fn tree_suite(s: Arc<dyn RelayStore>) {
    let a = "trees";
    s.create_account(Account {
        id: a.into(),
        handle: a.into(),
        created_at: 0,
    })
    .await
    .unwrap();
    let endpoint = |id: &str, kind: &str| Endpoint {
        id: id.into(),
        machine: "desk".into(),
        handle: id.into(),
        kind: kind.into(),
        token_hash: None,
        last_seen: None,
        created_at: 0,
        fields: "{}".into(),
    };
    let mut sender = endpoint("sender", "agent");
    sender.fields = r#"{"tree":"root"}"#.into();
    let pair = |to: &str| PairEvent {
        from_ep: "sender".into(),
        to_ep: to.into(),
        at: 100,
    };
    s.hub_write(
        a,
        HubWrite {
            endpoints: vec![
                sender.clone(),
                endpoint("target", "agent"),
                endpoint("me", "human"),
            ],
            pairs: vec![
                (pair("target"), false),
                (pair("me"), false),
                (pair("target"), true),
            ],
            ..HubWrite::default()
        },
    )
    .await
    .unwrap();
    sender.fields = "{}".into();
    s.put_endpoint(a, sender).await.unwrap();
    for (id, machine, root, expected) in [
        (a, "desk", "root", (1, 1)),
        (a, "desk", "sender", (0, 0)),
        (a, "other", "root", (0, 0)),
        ("b", "desk", "root", (0, 0)),
    ] {
        let counts = s.tree_counts(id, machine, root, 100, None).await.unwrap();
        assert_eq!(counts, expected, "{id}/{machine}/{root}");
    }

    s.append_pair(a, pair("target"), false).await.unwrap();
    s.remove_endpoint(a, "sender").await.unwrap();
    s.remove_endpoint(a, "target").await.unwrap();
    for root in ["root", "sender"] {
        for (now, counts) in [(60_099, (1, 1)), (60_100, (0, 1)), (3_600_100, (0, 0))] {
            let actual = s.tree_counts(a, "desk", root, now, None).await.unwrap();
            assert_eq!(actual, counts, "{root} at {now}");
        }
    }
}

async fn adoption_suite(s: &dyn RelayStore, base: &Endpoint) {
    let a = "hub";
    let mut machine = s.machines(a).await.unwrap().remove(0);
    machine.actor_id = "next".into();
    machine.kind = "bridge".into();
    s.put_machine(a, machine.clone()).await.unwrap();
    let mut adoption = HubWrite {
        machines: vec![machine],
        ..HubWrite::default()
    };
    for (id, actor) in [
        ("changed", Some("member")),
        ("same", Some("next")),
        ("released", Some("member")),
        ("legacy", None),
    ] {
        let mut e = Endpoint {
            id: id.into(),
            handle: id.into(),
            token_hash: (id != "released").then(|| format!("token-{id}")),
            fields: r#"{"auth":"account"}"#.into(),
            ..base.clone()
        };
        let mut claim = HubWrite {
            endpoints: vec![e.clone()],
            ..HubWrite::default()
        };
        if let Some(member) = actor {
            claim.claim_members.push((e.id.clone(), member.into()));
        }
        s.hub_write(a, claim).await.unwrap();
        e.fields = r#"{"auth":"account","presence":"offline"}"#.into();
        s.put_endpoint(a, e.clone()).await.unwrap();
        assert_eq!(s.claim_member(a, id).await.unwrap().as_deref(), actor);
        adoption
            .adopt_claims
            .push((e.id.clone(), e.token_hash.take(), 200));
        e.fields = r#"{"auth":"account+bridge"}"#.into();
        adoption.endpoints.push(e);
    }
    let to = |id: &str| NewDelivery {
        endpoint: id.into(),
        expires_at: 1000,
        state: "{}".into(),
    };
    let mut assignment = message("assignment");
    assignment.kind = "status".into();
    assignment.envelope = r#"{"obj":{"type":"assigned"},"body":{"text":"a\u0000b"}}"#.into();
    s.store_message("b", assignment.clone(), vec![to("changed")], None)
        .await
        .unwrap();
    s.store_message(
        a,
        assignment,
        vec![to("same"), to("changed"), to("released"), to("legacy")],
        None,
    )
    .await
    .unwrap();
    let mut ask = message("ask");
    ask.kind = "request".into();
    ask.envelope = r#"{"obj":{"type":"asked"}}"#.into();
    let before = s
        .store_message(a, ask, vec![to("same"), to("changed")], None)
        .await
        .unwrap();

    // A concurrent claim invalidates the whole adoption, including earlier drops.
    let mut stale = adoption.clone();
    stale.adopt_claims[3].1 = Some("stale".into());
    assert!(matches!(
        s.hub_write(a, stale).await,
        Err(StoreError::Conflict)
    ));
    assert_eq!(s.deliveries(a, "changed", 0).await.unwrap().len(), 2);
    assert_eq!(s.deliveries(a, "released", 0).await.unwrap().len(), 1);
    let drops = |e: &Event| e.kind == "objectives_mail_dropped";
    assert!(
        !s.events(a, EventLog::Audit, 0)
            .await
            .unwrap()
            .iter()
            .any(drops)
    );

    s.hub_write(a, adoption).await.unwrap();
    assert_eq!(
        s.claim_member(a, "changed").await.unwrap().as_deref(),
        Some("member")
    );
    assert_eq!(s.claim_member(a, "legacy").await.unwrap(), None);
    let legacy = s.deliveries(a, "legacy", 0).await.unwrap();
    assert_eq!(legacy.len(), 1);
    assert_eq!(legacy[0].message_id, "assignment");
    let kept = s.deliveries(a, "same", 0).await.unwrap();
    assert_eq!(kept.len(), 2);
    assert_eq!(kept[0].message_id, "assignment");
    assert_eq!(kept[1].message_id, "ask");
    assert!(kept[0].seq > before[0].seq);
    assert!(s.deliveries(a, "changed", 0).await.unwrap().is_empty());
    assert!(s.deliveries(a, "released", 0).await.unwrap().is_empty());
    assert_eq!(s.deliveries("b", "changed", 0).await.unwrap().len(), 1);
    let events = s.events(a, EventLog::Audit, 0).await.unwrap();
    let rows: Vec<_> = events.into_iter().filter(drops).collect();
    assert_eq!(rows.len(), 2);
    for (row, (id, count)) in rows.iter().zip([("changed", 2), ("released", 1)]) {
        assert_eq!(row.endpoint.as_deref(), Some(id));
        assert_eq!(row.at, 200);
        assert_eq!(row.reference, None);
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&row.detail).unwrap(),
            serde_json::json!({"deliveries":count,"reason":"adoption"})
        );
    }
}

async fn reclaim_suite(s: &dyn RelayStore, base: &Endpoint) {
    let a = "hub";
    let id = "reclaimed";
    let claim = |member: &str, now: i64| HubWrite {
        endpoints: vec![Endpoint {
            id: id.into(),
            handle: id.into(),
            token_hash: Some(format!("token-{now}")),
            last_seen: Some(now - 1),
            ..base.clone()
        }],
        claim_members: vec![(id.into(), member.into())],
        holder_at: Some(now),
        ..HubWrite::default()
    };
    s.put_endpoint(a, claim("first", 100).endpoints.remove(0))
        .await
        .unwrap();
    assert_eq!(s.claim_member(a, id).await.unwrap(), None);
    for (name, envelope) in [
        ("reclaim-assignment", r#"{"obj":{"type":"assigned"}}"#),
        ("reclaim-ask", r#"{"obj":{"type":"asked"}}"#),
    ] {
        let mut mail = message(name);
        mail.envelope = envelope.into();
        let delivery = NewDelivery {
            endpoint: id.into(),
            expires_at: mail.expires_at,
            state: "{}".into(),
        };
        s.store_message(a, mail, vec![delivery], None)
            .await
            .unwrap();
    }
    let queued = s.deliveries(a, id, 0).await.unwrap();
    s.hub_write(a, claim("second", 150)).await.unwrap();
    assert_eq!(s.deliveries(a, id, 0).await.unwrap(), queued);
    assert!(
        !s.events(a, EventLog::Audit, 0)
            .await
            .unwrap()
            .iter()
            .any(|e| e.kind == "objectives_mail_dropped" && e.endpoint.as_deref() == Some(id))
    );
    s.hub_write(a, claim("second", 200)).await.unwrap();
    assert_eq!(s.deliveries(a, id, 0).await.unwrap(), queued);
    let mut stale = claim("third", 250);
    stale.claim_members.push(("missing".into(), "third".into()));
    assert!(matches!(
        s.hub_write(a, stale).await,
        Err(StoreError::NotFound)
    ));
    assert_eq!(s.deliveries(a, id, 0).await.unwrap(), queued);
    s.hub_write(a, claim("third", 300)).await.unwrap();
    s.hub_write(a, claim("fourth", 400)).await.unwrap();
    assert!(s.deliveries(a, id, 0).await.unwrap().is_empty());
    let rows: Vec<_> = s
        .events(a, EventLog::Audit, 0)
        .await
        .unwrap()
        .into_iter()
        .filter(|e| e.kind == "objectives_mail_dropped" && e.endpoint.as_deref() == Some(id))
        .collect();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].at, 300);
    assert_eq!(rows[0].reference, None);
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&rows[0].detail).unwrap(),
        serde_json::json!({"deliveries":2,"reason":"reclaim"})
    );
}

async fn revocation_suite(s: &dyn RelayStore, base: &Endpoint) {
    let a = "hub";
    let machine = Machine {
        name: "desk".into(),
        kind: "bridge".into(),
        token_id: "desk-token".into(),
        binding: None,
        ..s.machines(a).await.unwrap().remove(0)
    };
    let mut setup = HubWrite {
        machines: vec![machine.clone()],
        ..HubWrite::default()
    };
    for id in ["mirrored", "human", "direct", "other"] {
        setup.endpoints.push(Endpoint {
            id: id.into(),
            handle: id.into(),
            machine: if id == "other" { "host" } else { "desk" }.into(),
            kind: if id == "human" { "human" } else { "agent" }.into(),
            token_hash: (id == "direct").then(|| "direct-token".into()),
            fields: if id == "direct" {
                r#"{"auth":"account"}"#
            } else {
                r#"{"auth":"account+bridge"}"#
            }
            .into(),
            ..base.clone()
        });
    }
    s.hub_write(a, setup).await.unwrap();
    let to = |id: &str| NewDelivery {
        endpoint: id.into(),
        expires_at: 1000,
        state: "{}".into(),
    };
    for (name, tag) in [("desk-assignment", "assigned"), ("desk-ask", "asked")] {
        let mut mail = message(name);
        mail.envelope = serde_json::json!({"obj":{"type":tag}}).to_string();
        s.store_message(
            a,
            mail,
            vec![to("mirrored"), to("human"), to("direct"), to("other")],
            None,
        )
        .await
        .unwrap();
    }
    let tomb = Tombstone {
        name: machine.name.clone(),
        actor_id: Some(machine.actor_id.clone()),
        user_id: Some(machine.user_id.clone()),
        at: 500,
    };
    let release = HubWrite {
        require_machines: vec![(machine.name.clone(), Some(machine.token_id.clone()))],
        remove_machines: vec![machine.name.clone()],
        tombstones: vec![tomb.clone()],
        ..HubWrite::default()
    };
    let before = s.events(a, EventLog::Audit, 0).await.unwrap();
    let mut invalid = release.clone();
    invalid.adopt_claims.push(("missing".into(), None, 500));
    assert!(matches!(
        s.hub_write(a, invalid).await,
        Err(StoreError::Conflict)
    ));
    assert!(s.machines(a).await.unwrap().contains(&machine));
    assert_eq!(s.deliveries(a, "mirrored", 0).await.unwrap().len(), 2);
    assert_eq!(s.events(a, EventLog::Audit, 0).await.unwrap(), before);

    s.hub_write(a, release).await.unwrap();
    assert!(!s.machines(a).await.unwrap().contains(&machine));
    assert_eq!(s.tombstones(a).await.unwrap(), vec![tomb]);
    assert!(s.deliveries(a, "mirrored", 0).await.unwrap().is_empty());
    assert_eq!(s.deliveries(a, "other", 0).await.unwrap().len(), 2);
    let events = s.events(a, EventLog::Audit, 0).await.unwrap();
    let drops = &events[before.len()..];
    assert_eq!(drops.len(), 3);
    for id in ["mirrored", "human", "direct"] {
        let row = drops
            .iter()
            .find(|e| e.endpoint.as_deref() == Some(id))
            .unwrap();
        assert_eq!(row.kind, "objectives_mail_dropped");
        assert_eq!(row.at, 500);
        assert_eq!(row.reference, None);
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&row.detail).unwrap(),
            serde_json::json!({"deliveries":2,"reason":"reclaim"})
        );
    }
}

async fn holder_suite(s: &dyn RelayStore, base: &Endpoint, machine: &Machine) {
    let a = "hub";
    for case in [
        "actor",
        "user",
        "credential",
        "bind",
        "release",
        "remove-machine",
        "retire",
        "expire",
        "forget",
        "leave",
        "human",
        "move",
        "kind",
        "mirror",
        "dotless",
        "reset",
        "reset-adopt",
        "auth",
        "token",
        "claim",
        "unbound-claim",
        "adopt",
        "unbound-adopt",
        "remove-endpoint",
        "insert",
        "delete",
    ] {
        let id = format!("holder-{case}");
        let mut m = Machine {
            name: id.clone(),
            kind: if matches!(case, "claim" | "unbound-claim" | "expire") {
                "client"
            } else {
                "bridge"
            }
            .into(),
            ..machine.clone()
        };
        let legacy = matches!(case, "unbound-claim" | "unbound-adopt");
        let direct = legacy
            || matches!(
                case,
                "token" | "claim" | "adopt" | "leave" | "expire" | "reset-adopt"
            );
        let mut e = Endpoint {
            id: id.clone(),
            machine: m.name.clone(),
            handle: id.clone(),
            token_hash: direct.then(|| format!("token-{id}")),
            fields: if direct {
                r#"{"auth":"account"}"#
            } else {
                r#"{"auth":"account+bridge","incarnation":"first.1"}"#
            }
            .into(),
            ..base.clone()
        };
        if case == "human" {
            e.machine.clear();
            e.handle.clear();
            e.kind = "human".into();
            e.fields = "{}".into();
        }
        if case == "reset-adopt" {
            e.token_hash = None;
            e.fields = r#"{"auth":"account","incarnation":"first.2"}"#.into();
        }
        let member = if matches!(case, "adopt" | "leave" | "reset-adopt") {
            "prior"
        } else {
            m.actor_id.as_str()
        };
        let mut setup = HubWrite {
            machines: vec![m.clone()],
            endpoints: vec![e.clone()],
            ..HubWrite::default()
        };
        if direct && !legacy {
            setup.claim_members.push((id.clone(), member.into()));
        }
        s.hub_write(a, setup).await.unwrap();
        let tomb = Tombstone {
            name: m.name.clone(),
            actor_id: Some(m.actor_id.clone()),
            user_id: Some(m.user_id.clone()),
            at: 300,
        };
        let unbound = legacy || matches!(case, "bind" | "forget");
        if unbound {
            s.remove_machine(a, &m.name, Some(tomb.clone()))
                .await
                .unwrap();
        }
        if case == "insert" {
            assert!(s.remove_endpoint(a, &id).await.unwrap());
        }
        let before = s.events(a, EventLog::Audit, 0).await.unwrap().len();
        let mut mail = Vec::new();
        for kind in ["read", "unread", "rejected", "ordinary"] {
            if kind == "ordinary" && case != "mirror" {
                continue;
            }
            let mut msg = message(&format!("{id}-{kind}"));
            if kind != "ordinary" {
                msg.envelope = r#"{"obj":{"item":"private"}}"#.into();
            }
            let to = NewDelivery {
                endpoint: id.clone(),
                expires_at: msg.expires_at,
                state: "{}".into(),
            };
            let mut d = s
                .store_message(a, msg, vec![to], None)
                .await
                .unwrap()
                .remove(0);
            if kind == "read" {
                d.acked_at = Some(150);
            }
            if kind == "rejected" {
                d.rejected_at = Some(160);
            }
            s.update_delivery(a, d.clone()).await.unwrap();
            mail.push(d);
        }

        m.last_seen = Some(200);
        if !unbound {
            s.put_machine(a, m.clone()).await.unwrap();
        }
        if case == "claim" {
            e.last_seen = Some(200);
        }
        if !direct && case != "human" {
            e.fields = r#"{"auth":"account+bridge","incarnation":"first.2"}"#.into();
        }
        if case != "insert" {
            s.put_endpoint(a, e.clone()).await.unwrap();
        }
        assert!(
            !s.release_machine(a, &m.name, "wrong", tomb.clone())
                .await
                .unwrap()
        );
        assert_eq!(s.deliveries(a, &id, 0).await.unwrap(), mail, "{case}");
        assert_eq!(s.events(a, EventLog::Audit, 0).await.unwrap().len(), before);

        let mut change = HubWrite::default();
        match case {
            "actor" | "user" | "bind" => {
                if case == "actor" {
                    m.actor_id = "next".into();
                } else if case == "user" {
                    m.user_id = "next".into();
                }
                change.machines.push(m);
                let mut invalid = change.clone();
                invalid.states.push(("invalid".into(), Some("{".into())));
                assert!(matches!(
                    s.hub_write(a, invalid).await,
                    Err(StoreError::Conflict)
                ));
                assert_eq!(s.deliveries(a, &id, 0).await.unwrap(), mail);
                assert_eq!(s.events(a, EventLog::Audit, 0).await.unwrap().len(), before);
            }
            "credential" => {
                m.token_id = "next".into();
                s.put_machine(a, m).await.unwrap();
            }
            "release" => {
                assert!(
                    s.release_machine(a, &m.name, &m.token_id, tomb)
                        .await
                        .unwrap()
                );
            }
            "remove-machine" => s.remove_machine(a, &m.name, None).await.unwrap(),
            "retire" | "expire" | "forget" => {
                change.remove_machines.push(m.name);
                if case != "expire" {
                    change.drop_unread.push(id.clone());
                    change.drop_xinbox.push(id.clone());
                }
                e.machine.clear();
                e.handle = format!("_gone_{id}");
                e.token_hash = None;
                change.endpoints.push(e);
            }
            "leave" => {
                e.token_hash = None;
                change.endpoints.push(e);
            }
            "human" => {
                e.fields = r#"{"auth":"account"}"#.into();
                change.endpoints.push(e);
            }
            "move" => {
                e.machine = "host".into();
                s.put_endpoint(a, e).await.unwrap();
            }
            "kind" => {
                e.kind = "human".into();
                change.endpoints.push(e);
            }
            "mirror" | "reset" | "reset-adopt" => {
                e.fields = r#"{"auth":"account+bridge","incarnation":"next.1"}"#.into();
                if case != "mirror" {
                    change.clear_inboxes.push(id.clone());
                }
                if case == "reset-adopt" {
                    change.adopt_claims.push((id.clone(), None, 300));
                }
                change.endpoints.push(e);
            }
            "dotless" => {
                e.fields = r#"{"auth":"account+bridge","incarnation":"unknown"}"#.into();
                change.endpoints.push(e);
            }
            "auth" => {
                e.fields = r#"{"auth":"account","incarnation":"first.2"}"#.into();
                s.put_endpoint(a, e).await.unwrap();
            }
            "token" => {
                e.token_hash = Some("replacement".into());
                s.put_endpoint(a, e).await.unwrap();
            }
            "claim" => change.claim_members.push((id.clone(), "next".into())),
            "unbound-claim" => {
                e.token_hash = Some(format!("replacement-{id}"));
                e.last_seen = None;
                change.endpoints.push(e);
                change.claim_members.push((id.clone(), "next".into()));
            }
            "unbound-adopt" => {
                change
                    .adopt_claims
                    .push((id.clone(), e.token_hash.take(), 300));
                change.endpoints.push(e);
            }
            "adopt" => {
                e.token_hash = None;
                e.fields = r#"{"auth":"account+bridge"}"#.into();
                s.put_endpoint(a, e).await.unwrap();
            }
            "remove-endpoint" => assert!(s.remove_endpoint(a, &id).await.unwrap()),
            "insert" => s.put_endpoint(a, e).await.unwrap(),
            "delete" => change.remove_endpoints.push(id.clone()),
            _ => unreachable!(),
        }
        s.hub_write(a, change).await.unwrap();
        let (kept, reason) = match case {
            "remove-machine" | "remove-endpoint" | "expire" | "leave" | "human" | "dotless" => {
                (&mail[..], None)
            }
            "retire" | "forget" => (&mail[..1], None),
            "mirror" | "reset" | "delete" => (&mail[..0], None),
            "adopt" | "unbound-adopt" | "reset-adopt" => (&mail[..0], Some("adoption")),
            _ => (&mail[..0], Some("reclaim")),
        };
        assert_eq!(s.deliveries(a, &id, 0).await.unwrap(), kept, "{case}");
        let events = s.events(a, EventLog::Audit, 0).await.unwrap();
        let mut drops = &events[before..];
        if matches!(case, "mirror" | "reset" | "reset-adopt") {
            let (reset, rest) = drops.split_last().unwrap();
            assert_eq!(reset.kind, "mirror_reset");
            assert_eq!(reset.endpoint.as_ref(), Some(&id));
            let count = if case == "reset-adopt" { 0 } else { mail.len() };
            assert_eq!(
                serde_json::from_str::<serde_json::Value>(&reset.detail).unwrap(),
                serde_json::json!({"target":format!("{id}/{id}"),"xinbox":0,"deliveries":count})
            );
            drops = rest;
        }
        let Some(reason) = reason else {
            assert!(drops.is_empty(), "{case}");
            continue;
        };
        assert_eq!(drops.len(), 1, "{case}");
        assert_eq!(drops[0].kind, "objectives_mail_dropped");
        assert_eq!(drops[0].endpoint.as_ref(), Some(&id));
        if case == "claim" {
            assert_eq!(drops[0].at, 200);
        } else if case == "unbound-claim" {
            assert_eq!(drops[0].at, base.created_at);
        }
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&drops[0].detail).unwrap(),
            serde_json::json!({"deliveries":3,"reason":reason}),
            "{case}"
        );
    }
}

#[cfg(test)]
async fn refresh_suite(s: &dyn RelayStore, base: &Endpoint, machine: &Machine) {
    let a = "hub";
    let mut m = Machine {
        name: "refresh".into(),
        kind: "bridge".into(),
        ..machine.clone()
    };
    let mut e = Endpoint {
        id: "refresh".into(),
        machine: m.name.clone(),
        fields: r#"{"auth":"account+bridge","incarnation":"same.1"}"#.into(),
        ..base.clone()
    };
    s.put_machine(a, m.clone()).await.unwrap();
    s.put_endpoint(a, e.clone()).await.unwrap();
    m.token_id = "replacement".into();
    let rebind = HubWrite {
        machines: vec![m.clone()],
        holder_at: Some(10),
        ..HubWrite::default()
    };
    let mut invalid = rebind.clone();
    invalid.holder_at = Some(11);
    invalid.states.push(("invalid".into(), Some("{".into())));
    assert!(matches!(
        s.hub_write(a, invalid).await,
        Err(StoreError::Conflict)
    ));
    s.hub_write(a, rebind).await.unwrap();
    m.actor_id = "next".into();
    m.last_seen = Some(9);
    s.put_machine(a, m.clone()).await.unwrap();
    let mut msg = message("refresh-mail");
    msg.envelope = r#"{"obj":{"item":"private"}}"#.into();
    let delivery = NewDelivery {
        endpoint: e.id.clone(),
        expires_at: msg.expires_at,
        state: "{}".into(),
    };
    let mail = s.store_message(a, msg, vec![delivery], None).await.unwrap();
    let before = s.events(a, EventLog::Audit, 0).await.unwrap();

    e.last_seen = Some(20);
    STATEMENTS
        .scope(Default::default(), async {
            s.hub_write(
                a,
                HubWrite {
                    holder_at: Some(19),
                    states: vec![("refresh".into(), Some("true".into()))],
                    ..HubWrite::default()
                },
            )
            .await
            .unwrap();
            let mut sql = STATEMENTS.with(|q| q.take());
            sql.retain(|q| !q.starts_with("SELECT pg_advisory_xact_lock"));
            assert_eq!(sql.len(), 3, "{sql:?}");
            assert!(sql[0].starts_with("BEGIN"));
            assert!(sql[1].starts_with("INSERT INTO hub_state"));
            assert_eq!(sql[2], "COMMIT");

            s.put_endpoint(a, e.clone()).await.unwrap();
            let sql = STATEMENTS.with(|q| q.take());
            assert_eq!(sql.len(), 1, "{sql:?}");
            assert!(sql[0].contains("UPDATE endpoints SET "));
            assert!(!sql[0].contains("RETURNING"));

            e.fields =
                r#"{"auth":"account+bridge","incarnation":"same.1","presence":"online"}"#.into();
            m.last_seen = Some(21);
            s.hub_write(
                a,
                HubWrite {
                    machines: vec![m.clone()],
                    endpoints: vec![e.clone()],
                    ..HubWrite::default()
                },
            )
            .await
            .unwrap();
            let mut sql = STATEMENTS.with(|q| q.take());
            sql.retain(|q| !q.starts_with("SELECT pg_advisory_xact_lock"));
            assert_eq!(sql.len(), 5, "{sql:?}");
            assert!(sql[0].starts_with("BEGIN"));
            assert!(sql[1].starts_with("UPDATE machines SET "));
            assert!(sql[2].starts_with("DELETE FROM machine_tombstones "));
            assert!(sql[3].contains("UPDATE endpoints SET "));
            assert_eq!(sql[4], "COMMIT");
            assert!(sql.iter().all(|q| !q.contains("RETURNING")));
        })
        .await;
    let keys = [
        format!("obj_binding:{}", m.name),
        format!("obj_holder:{}", e.id),
    ];
    let evidence = s.states(a, &keys).await.unwrap();
    assert_eq!(evidence.get(&keys[0]).map(String::as_str), Some("10"));
    assert!(!evidence.contains_key(&keys[1]));
    assert_eq!(
        s.endpoints(a, Some(&m.name)).await.unwrap(),
        vec![e.clone()]
    );
    assert!(s.machines(a).await.unwrap().contains(&m));
    assert_eq!(s.deliveries(a, &e.id, 0).await.unwrap(), mail);
    assert_eq!(s.events(a, EventLog::Audit, 0).await.unwrap(), before);

    assert!(s.remove_endpoint(a, &e.id).await.unwrap());
    let mut existing = Endpoint {
        id: "existing".into(),
        handle: "existing".into(),
        ..e.clone()
    };
    s.put_endpoint(a, existing.clone()).await.unwrap();
    existing.last_seen = Some(199);
    let mut endpoints: Vec<_> = (0..500)
        .map(|i| Endpoint {
            id: format!("fresh-{i}"),
            handle: format!("fresh-{i}"),
            ..e.clone()
        })
        .collect();
    endpoints.push(existing.clone());
    endpoints.push(e.clone());
    let change = HubWrite {
        endpoints,
        holder_at: Some(200),
        ..HubWrite::default()
    };
    STATEMENTS
        .scope(Default::default(), async {
            s.hub_write(a, change.clone()).await.unwrap();
            let sql = STATEMENTS.with(|q| q.take());
            assert!(sql.len() < 30, "{} statements for 502 endpoints", sql.len());
            assert_eq!(
                sql.iter()
                    .filter(|q| q.starts_with("DELETE FROM deliveries "))
                    .count(),
                1
            );
            s.hub_write(a, change).await.unwrap();
            let sql = STATEMENTS.with(|q| q.take());
            assert!(sql.len() <= 9);
            assert!(sql.iter().all(|q| !q.contains("RETURNING id,machine")));
        })
        .await;
    let rows = s.endpoints(a, Some(&m.name)).await.unwrap();
    assert_eq!(rows.len(), 502);
    assert!(rows.contains(&existing));
    assert!(s.deliveries(a, &e.id, 0).await.unwrap().is_empty());
    let after = s.events(a, EventLog::Audit, 0).await.unwrap();
    assert_eq!(after.len(), before.len() + 1);
    let drop = &after[before.len()];
    assert_eq!(drop.kind, "objectives_mail_dropped");
    assert_eq!(drop.endpoint.as_ref(), Some(&e.id));
    assert_eq!(drop.at, 200);
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&drop.detail).unwrap(),
        serde_json::json!({"deliveries":1,"reason":"reclaim"})
    );
    s.remove_machine(a, &m.name, None).await.unwrap();
    assert_eq!(s.state(a, &keys[0]).await.unwrap().as_deref(), Some("21"));
}

async fn hub_suite(s: Arc<dyn RelayStore>) {
    s.create_account(Account {
        id: "hub".into(),
        handle: "hub".into(),
        created_at: 0,
    })
    .await
    .unwrap();
    let endpoint = Endpoint {
        id: "hub-ep".into(),
        machine: "host".into(),
        handle: "agent".into(),
        kind: "agent".into(),
        token_hash: None,
        last_seen: Some(1),
        created_at: 1,
        fields: "{}".into(),
    };
    let machine = Machine {
        name: "host".into(),
        binding: Some("b_0123456789abcdef0123456789abcdef".into()),
        token_id: "credential".into(),
        actor_id: "member".into(),
        user_id: "hub".into(),
        kind: "client".into(),
        created_at: 1,
        last_seen: Some(1),
    };
    let pair = PairEvent {
        from_ep: endpoint.id.clone(),
        to_ep: endpoint.id.clone(),
        at: 2,
    };
    let change = HubWrite {
        endpoints: vec![endpoint.clone()],
        machines: vec![machine.clone()],
        pairs: vec![(pair.clone(), false), (pair.clone(), true)],
        states: vec![("state".into(), Some("true".into()))],
        events: vec![(
            EventLog::Audit,
            Event {
                id: 99,
                at: 2,
                kind: "test".into(),
                endpoint: Some(endpoint.id.clone()),
                reference: None,
                detail: "{}".into(),
            },
        )],
        ..HubWrite::default()
    };
    s.hub_write("hub", change.clone()).await.unwrap();
    assert_eq!(
        s.endpoints("hub", None).await.unwrap(),
        vec![endpoint.clone()]
    );
    assert_eq!(s.machines("hub").await.unwrap(), vec![machine.clone()]);
    assert_eq!(
        s.state("hub", "state").await.unwrap().as_deref(),
        Some("true")
    );
    for local in [false, true] {
        assert_eq!(
            s.pairs("hub", None, None, 0, local).await.unwrap(),
            vec![pair.clone()]
        );
    }
    assert_eq!(s.events("hub", EventLog::Audit, 0).await.unwrap().len(), 1);
    let mut invalid = change.clone();
    invalid.endpoints[0].fields = "invalid".into();
    invalid.states = vec![("state".into(), Some("false".into()))];
    assert!(matches!(
        s.hub_write("hub", invalid).await,
        Err(StoreError::Conflict)
    ));
    assert_eq!(
        s.state("hub", "state").await.unwrap().as_deref(),
        Some("true")
    );
    assert_eq!(s.events("hub", EventLog::Audit, 0).await.unwrap().len(), 1);
    assert!(
        s.endpoints("b", None)
            .await
            .unwrap()
            .iter()
            .all(|e| e.id != endpoint.id)
    );
    let message = Message {
        id: "hub-msg".into(),
        thread: "thread".into(),
        reply_to: None,
        kind: "request".into(),
        from_ep: endpoint.id.clone(),
        to_addr: "host/agent".into(),
        created_at: 3,
        expires_at: 100,
        envelope: "{}".into(),
    };
    let delivery = NewDelivery {
        endpoint: endpoint.id.clone(),
        expires_at: 100,
        state: "{}".into(),
    };
    let idempotency = Idempotency {
        from_ep: endpoint.id.clone(),
        client_id: "send".into(),
        payload_hash: "digest".into(),
        result: r#"{"deliveries":[{}]}"#.into(),
        created_at: 3,
    };
    let mut invalid = HubWrite::default();
    invalid
        .states
        .push(("invalid".into(), Some("invalid".into())));
    assert!(
        s.route_message(
            "hub",
            message.clone(),
            vec![delivery.clone()],
            Some(idempotency.clone()),
            invalid
        )
        .await
        .is_err()
    );
    assert!(s.message("hub", &message.id).await.unwrap().is_none());
    assert!(
        s.deliveries("hub", &endpoint.id, 0)
            .await
            .unwrap()
            .is_empty()
    );
    assert!(
        s.idempotency("hub", &endpoint.id, "send")
            .await
            .unwrap()
            .is_none()
    );
    let mut ds = s
        .route_message(
            "hub",
            message.clone(),
            vec![delivery],
            Some(idempotency),
            HubWrite {
                states: vec![("sent".into(), Some("true".into()))],
                judge_fingerprint: s.atomic_judge_fingerprint().then(|| "original".into()),
                ..HubWrite::default()
            },
        )
        .await
        .unwrap();
    let result: serde_json::Value = serde_json::from_str(
        &s.idempotency("hub", &endpoint.id, "send")
            .await
            .unwrap()
            .unwrap()
            .result,
    )
    .unwrap();
    assert_eq!(result["deliveries"][0]["seq"], ds[0].seq);
    if s.atomic_judge_fingerprint() {
        assert_eq!(
            s.judge_sent("hub", &endpoint.id, "send", 0).await.unwrap(),
            Some(("original".into(), result.to_string()))
        );
    }
    assert_eq!(s.sent_count("hub", 0).await.unwrap(), 1);
    assert_eq!(s.sent_count("hub", 4).await.unwrap(), 0);
    assert_eq!(s.sent_count("b", 0).await.unwrap(), 1);
    assert_eq!(s.sent_count("absent", 0).await.unwrap(), 0);
    assert_eq!(
        s.pending_machine("hub", "host", 0, 99, 200).await.unwrap(),
        ds
    );
    assert!(
        s.pending_machine("hub", "host", ds[0].seq, 99, 200)
            .await
            .unwrap()
            .is_empty()
    );
    assert!(
        s.pending_machine("hub", "host", 0, 100, 200)
            .await
            .unwrap()
            .is_empty()
    );
    assert!(
        s.pending_machine("b", "host", 0, 99, 200)
            .await
            .unwrap()
            .is_empty()
    );
    let mut claimed = endpoint.clone();
    claimed.token_hash = Some("client".into());
    s.hub_write(
        "hub",
        HubWrite {
            endpoints: vec![claimed],
            ..HubWrite::default()
        },
    )
    .await
    .unwrap();
    assert!(
        s.pending_machine("hub", "host", 0, 99, 200)
            .await
            .unwrap()
            .is_empty()
    );
    s.hub_write(
        "hub",
        HubWrite {
            endpoints: vec![endpoint.clone()],
            renew_deliveries: vec![(endpoint.id.clone(), 99)],
            ..HubWrite::default()
        },
    )
    .await
    .unwrap();
    let renewed = s.pending_machine("hub", "host", 0, 99, 200).await.unwrap();
    assert_eq!(renewed.len(), 1);
    assert!(renewed[0].seq > ds[0].seq);
    assert_eq!(renewed[0].message_id, ds[0].message_id);
    ds = renewed;
    assert_eq!(s.message_deliveries("hub", &message.id).await.unwrap(), ds);
    assert!(
        s.message_deliveries("b", &message.id)
            .await
            .unwrap()
            .is_empty()
    );
    assert!(
        s.message_deliveries("hub", "absent")
            .await
            .unwrap()
            .is_empty()
    );

    assert!(
        s.thread_member("hub", "thread", &endpoint.id)
            .await
            .unwrap()
    );
    assert!(!s.thread_member("b", "thread", &endpoint.id).await.unwrap());
    assert!(!s.thread_member("hub", "thread", "absent").await.unwrap());
    assert_eq!(
        s.member_messages("hub", &endpoint.id, "-msg")
            .await
            .unwrap(),
        vec![message.clone()]
    );
    assert!(
        s.member_messages("hub", "absent", "hub-msg")
            .await
            .unwrap()
            .is_empty()
    );
    assert!(
        s.member_messages("b", &endpoint.id, "hub-msg")
            .await
            .unwrap()
            .is_empty()
    );
    assert!(
        s.member_messages("hub", &endpoint.id, "msg")
            .await
            .unwrap()
            .is_empty()
    );
    let seq = ds[0].seq.to_string();
    for reference in ["hub-msg", "last", "-msg", seq.as_str()] {
        assert_eq!(
            s.reference_deliveries("hub", &endpoint.id, reference, 99)
                .await
                .unwrap(),
            ds,
            "{reference}"
        );
    }
    for (account, reference, now) in [
        ("hub", "msg", 99),
        ("hub", "other", 99),
        ("hub", "last", 100),
        ("b", "last", 99),
    ] {
        assert!(
            s.reference_deliveries(account, &endpoint.id, reference, now)
                .await
                .unwrap()
                .is_empty(),
            "{account} {reference} {now}"
        );
    }
    for reference in ["hub-msg", "last", "-msg"] {
        assert_eq!(
            s.sent_messages("hub", &endpoint.id, reference)
                .await
                .unwrap(),
            vec![message.clone()]
        );
    }
    for (account, from, reference) in [
        ("hub", "absent", "hub-msg"),
        ("hub", "absent", "last"),
        ("b", endpoint.id.as_str(), "last"),
        ("hub", endpoint.id.as_str(), "msg"),
        ("hub", endpoint.id.as_str(), "other"),
    ] {
        assert!(
            s.sent_messages(account, from, reference)
                .await
                .unwrap()
                .is_empty()
        );
    }
    assert!(s.machine_busy("hub", "host", 99).await.unwrap());
    assert!(!s.machine_busy("hub", "host", 100).await.unwrap());
    assert!(!s.machine_busy("b", "host", 1).await.unwrap());
    assert_eq!(
        s.messages("hub", Some("thread"), 0, 100).await.unwrap(),
        vec![message.clone()]
    );
    assert!(
        s.messages("hub", Some("absent"), 0, 100)
            .await
            .unwrap()
            .is_empty()
    );
    assert!(s.messages("hub", None, 4, 100).await.unwrap().is_empty());
    assert!(
        s.messages("b", None, 0, 100)
            .await
            .unwrap()
            .iter()
            .all(|m| m.id != message.id)
    );
    let mut ack = ds[0].clone();
    ack.acked_at = Some(5);
    s.hub_write(
        "hub",
        HubWrite {
            deliveries: vec![ack.clone()],
            states: vec![("state".into(), None)],
            ..HubWrite::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(
        s.deliveries("hub", &endpoint.id, 0).await.unwrap(),
        vec![ack.clone()]
    );
    assert!(s.machine_busy("hub", "host", 99).await.unwrap());
    assert!(s.state("hub", "state").await.unwrap().is_none());
    ack.seq += 1000;
    assert!(matches!(
        s.hub_write(
            "hub",
            HubWrite {
                deliveries: vec![ack],
                remove_endpoints: vec![endpoint.id.clone()],
                ..HubWrite::default()
            }
        )
        .await,
        Err(StoreError::NotFound)
    ));
    assert_eq!(
        s.endpoints("hub", None).await.unwrap(),
        vec![endpoint.clone()]
    );
    s.hub_write(
        "b",
        HubWrite {
            clear_inboxes: vec![endpoint.id.clone()],
            ..HubWrite::default()
        },
    )
    .await
    .unwrap();
    assert!(
        !s.deliveries("hub", &endpoint.id, 0)
            .await
            .unwrap()
            .is_empty()
    );
    s.hub_write(
        "hub",
        HubWrite {
            clear_inboxes: vec![endpoint.id.clone()],
            ..HubWrite::default()
        },
    )
    .await
    .unwrap();
    assert!(
        s.deliveries("hub", &endpoint.id, 0)
            .await
            .unwrap()
            .is_empty()
    );
    assert!(s.message("hub", &message.id).await.unwrap().is_some());
    let tomb = Tombstone {
        name: "host".into(),
        actor_id: Some("member".into()),
        user_id: Some("hub".into()),
        at: 5,
    };
    s.put_state("hub", "wake_state:host", Some("{}"))
        .await
        .unwrap();
    assert!(
        s.wake_accounts()
            .await
            .unwrap()
            .iter()
            .any(|a| a.id == "hub")
    );
    s.hub_write(
        "hub",
        HubWrite {
            remove_machines: vec!["host".into()],
            tombstones: vec![tomb.clone()],
            remove_endpoints: vec![endpoint.id.clone()],
            ..HubWrite::default()
        },
    )
    .await
    .unwrap();
    assert!(s.state("hub", "wake_state:host").await.unwrap().is_none());
    assert!(
        !s.wake_accounts()
            .await
            .unwrap()
            .iter()
            .any(|a| a.id == "hub")
    );
    assert_eq!(s.tombstones("hub").await.unwrap(), vec![tomb]);
    assert!(
        s.deliveries("hub", &endpoint.id, 0)
            .await
            .unwrap()
            .is_empty()
    );
    s.hub_write(
        "hub",
        HubWrite {
            machines: vec![machine.clone()],
            ..HubWrite::default()
        },
    )
    .await
    .unwrap();
    assert!(s.tombstones("hub").await.unwrap().is_empty());
    s.put_state("hub", "object-state", Some(r#"{"nested":true}"#))
        .await
        .unwrap();
    s.put_state("hub", "pause:old", Some("100")).await.unwrap();
    s.put_state("hub", "denied:future", Some("604800102"))
        .await
        .unwrap();
    s.hub_write(
        "hub",
        HubWrite {
            sweep_at: Some(604800101),
            ..HubWrite::default()
        },
    )
    .await
    .unwrap();
    assert!(s.state("hub", "object-state").await.unwrap().is_some());
    assert!(s.state("hub", "pause:old").await.unwrap().is_none());
    assert!(s.state("hub", "denied:future").await.unwrap().is_some());
    assert!(s.messages("hub", None, 0, 100).await.unwrap().is_empty());
    adoption_suite(s.as_ref(), &endpoint).await;
    if s.supports_objective_mail() {
        reclaim_suite(s.as_ref(), &endpoint).await;
        revocation_suite(s.as_ref(), &endpoint).await;
        holder_suite(s.as_ref(), &endpoint, &machine).await;
        #[cfg(test)]
        refresh_suite(s.as_ref(), &endpoint, &machine).await;
    }
    s.hub_write(
        "hub",
        HubWrite {
            purge: true,
            ..HubWrite::default()
        },
    )
    .await
    .unwrap();
    assert!(s.machines("hub").await.unwrap().is_empty());
    assert!(s.state("hub", "sent").await.unwrap().is_none());
    assert!(
        s.events("hub", EventLog::Audit, 0)
            .await
            .unwrap()
            .is_empty()
    );
    assert!(s.account("hub").await.unwrap().is_some());
}

fn credential(id: &str, a: &str, m: &str) -> Credential {
    Credential {
        id: id.into(),
        account_id: a.into(),
        member_id: m.into(),
        kind: CredentialKind::Token,
        name: id.into(),
        secret_hash: format!("hash-{id}"),
        labels: BTreeMap::new(),
        created_at: 10,
        expires_at: None,
        revoked_at: None,
        last_used_at: None,
    }
}
fn device(id: &str) -> DeviceCode {
    DeviceCode {
        device_code_hash: format!("hash-{id}"),
        user_code: format!("USER-{id}"),
        label: "cli".into(),
        created_at: 0,
        expires_at: 900000,
        last_poll_at: None,
        state: DeviceState::Pending,
        account_id: None,
        member_id: None,
        credential_id: None,
    }
}
async fn thread_suite(s: Arc<dyn RelayStore>) {
    let chat = |id: &str, thread: &str| Message {
        id: id.into(),
        thread: thread.into(),
        created_at: 5_000,
        expires_at: 900_000,
        ..message(id)
    };
    let to = |endpoint: &str| NewDelivery {
        endpoint: endpoint.into(),
        expires_at: 900_000,
        state: "{}".into(),
    };
    for (account, id, thread) in [
        ("a", "chat-turn-1", "chat:c1"),
        ("a", "chat-turn-2", "chat:c1"),
        ("a", "chat-other", "chat:c2"),
        ("b", "chat-elsewhere", "chat:c1"),
    ] {
        s.store_message(account, chat(id, thread), vec![to("chatter")], None)
            .await
            .unwrap();
    }
    assert_eq!(s.delete_thread("a", "chat:c1").await.unwrap(), 2);
    assert!(s.message("a", "chat-turn-1").await.unwrap().is_none());
    assert!(s.message("a", "chat-turn-2").await.unwrap().is_none());
    assert!(s.message("a", "chat-other").await.unwrap().is_some());
    assert!(s.message("b", "chat-elsewhere").await.unwrap().is_some());
    let left: Vec<_> = s
        .deliveries("a", "chatter", 0)
        .await
        .unwrap()
        .into_iter()
        .map(|d| d.message_id)
        .collect();
    assert_eq!(left, vec!["chat-other".to_owned()]);
    assert_eq!(s.delete_thread("a", "chat:c1").await.unwrap(), 0);
    assert_eq!(s.delete_thread("a", "chat:c2").await.unwrap(), 1);
    assert_eq!(s.deliveries("b", "chatter", 0).await.unwrap().len(), 1);
    assert_eq!(s.delete_thread("b", "chat:c1").await.unwrap(), 1);
}

fn message(id: &str) -> Message {
    Message {
        id: id.into(),
        thread: "thread".into(),
        reply_to: None,
        kind: "message".into(),
        from_ep: "sender".into(),
        to_addr: "recipient".into(),
        created_at: 100,
        expires_at: 1000,
        envelope: "{\"body\":\"hello\"}".into(),
    }
}

async fn contacts_suite(s: Arc<dyn RelayStore>) {
    let now = 1_000_000;
    assert!(s.contact("a", "b").await.unwrap().is_none());
    assert!(matches!(
        s.contact_invite("a", "a", now).await,
        Err(StoreError::Conflict)
    ));
    assert!(matches!(
        s.contact_invite("a", "missing", now).await,
        Err(StoreError::NotFound)
    ));
    s.contact_invite("a", "b", now).await.unwrap();
    assert_eq!(
        s.contact("a", "b").await.unwrap().unwrap().state,
        "pending_out"
    );
    assert_eq!(
        s.contact("b", "a").await.unwrap().unwrap().state,
        "pending_in"
    );
    s.contact_decline("b", "a", now).await.unwrap();
    assert!(s.contact("b", "a").await.unwrap().is_none());
    assert_eq!(
        s.contact("a", "b").await.unwrap().unwrap().state,
        "pending_out"
    );
    s.contact_invite("a", "b", now).await.unwrap();
    s.contact_invite("b", "a", now).await.unwrap();
    for (a, b) in [("a", "b"), ("b", "a")] {
        let c = s.contact(a, b).await.unwrap().unwrap();
        assert_eq!(c.state, "active");
        assert_eq!(c.config, ContactConfig::default());
    }
    let before = s.contact("a", "b").await.unwrap().unwrap();
    for config in [
        ContactConfig {
            allow: vec![
                XAllow {
                    machine: "*".into(),
                    sel: "tree:root".into(),
                    allow_worker: None
                };
                33
            ],
            ..ContactConfig::default()
        },
        ContactConfig {
            limits: Some(XLimits {
                per_day: Some(10001),
                ..XLimits::default()
            }),
            ..ContactConfig::default()
        },
        ContactConfig {
            limits: Some(XLimits {
                per_hour: Some(0),
                ..XLimits::default()
            }),
            ..ContactConfig::default()
        },
        ContactConfig {
            dir: "sideways".into(),
            ..ContactConfig::default()
        },
    ] {
        assert!(matches!(
            s.contact_update("a", "b", config, now + 1).await,
            Err(StoreError::Conflict)
        ));
        assert_eq!(s.contact("a", "b").await.unwrap().unwrap(), before);
    }
    let config = ContactConfig {
        dir: "in".into(),
        limits: Some(XLimits {
            per_minute: Some(1),
            per_hour: Some(10000),
            per_day: Some(2000),
        }),
        ..ContactConfig::default()
    };
    s.contact_update("a", "b", config.clone(), now + 1)
        .await
        .unwrap();
    assert_eq!(s.contacts("a").await.unwrap()[0].config, config);
    assert_eq!(
        s.contact("b", "a").await.unwrap().unwrap().config,
        ContactConfig::default()
    );
    s.contact_block("a", "b", now + 2).await.unwrap();
    s.contact_invite("b", "a", now + 3).await.unwrap();
    assert!(s.contact("b", "a").await.unwrap().is_none());
    assert!(s.contacts("a").await.unwrap().is_empty());
    s.contact_revoke("b", "a", now + 4).await.unwrap();
    assert_eq!(s.contact("a", "b").await.unwrap().unwrap().state, "blocked");
    assert!(
        s.contact("a", "b")
            .await
            .unwrap()
            .unwrap()
            .config
            .allow
            .is_empty()
    );
    s.create_account(Account {
        id: "cap".into(),
        handle: "cap".into(),
        created_at: 0,
    })
    .await
    .unwrap();
    for n in 0..51 {
        let id = format!("cp{n:02}");
        s.create_account(Account {
            id: id.clone(),
            handle: id.clone(),
            created_at: 0,
        })
        .await
        .unwrap();
        let day = 86_400_000 * (n + 1);
        s.contact_invite("cap", &id, day).await.unwrap();
        let accepted = s.contact_accept(&id, "cap", day).await;
        if n == 50 {
            assert!(matches!(accepted, Err(StoreError::Capacity)));
            assert_eq!(
                s.contact("cap", &id).await.unwrap().unwrap().state,
                "pending_out"
            );
            assert_eq!(
                s.contact(&id, "cap").await.unwrap().unwrap().state,
                "pending_in"
            );
        } else {
            accepted.unwrap();
        }
    }
    assert_eq!(s.contacts("cap").await.unwrap().len(), 50);
}

async fn xinbox_suite(s: Arc<dyn RelayStore>) {
    for id in ["xa", "xb"] {
        s.create_account(Account {
            id: id.into(),
            handle: id.into(),
            created_at: 0,
        })
        .await
        .unwrap();
    }
    s.contact_invite("xa", "xb", 0).await.unwrap();
    s.contact_accept("xb", "xa", 0).await.unwrap();
    let e = Endpoint {
        id: "xe".into(),
        machine: "desk".into(),
        handle: "root".into(),
        kind: "agent".into(),
        token_hash: None,
        last_seen: None,
        created_at: 0,
        fields: "{}".into(),
    };
    s.put_endpoint("xb", e.clone()).await.unwrap();
    let mut inserted = Vec::new();
    for n in 0..3 {
        let mut m = message(&format!("msg_cross{n:04}"));
        m.created_at = 1000;
        m.expires_at = 2000;
        let x = XInbox {
            seq: 0,
            id: m.id.clone(),
            endpoint: "xe".into(),
            from_account: "xa".into(),
            sender: "xa/laptop/root".into(),
            client_id: format!("c{n}"),
            message: m.envelope.clone(),
            thread: m.thread.clone(),
            grant: Some("grant".into()),
            expires_at: m.expires_at,
            at: 1000,
            acked: false,
        };
        let (stored, dup) = s.xinsert("xb", m.clone(), x.clone()).await.unwrap();
        assert!(!dup);
        let (again, dup) = s.xinsert("xb", m, x).await.unwrap();
        assert!(dup);
        assert_eq!(again, stored);
        inserted.push(stored);
    }
    assert_eq!(
        s.stored_bytes("xb").await.unwrap(),
        3 * message("x").envelope.len() as u64
    );
    assert_eq!(
        s.pending_machine_x("xb", "desk", 100000, 0, 1000, 200)
            .await
            .unwrap()
            .len(),
        3
    );
    assert_eq!(
        s.xack("xb", std::slice::from_ref(&e.id), &[inserted[2].seq], 1000)
            .await
            .unwrap(),
        0
    );
    assert_eq!(
        s.xack("xb", std::slice::from_ref(&e.id), &[inserted[0].seq], 1000)
            .await
            .unwrap(),
        1
    );
    assert_eq!(s.open_delivery_count("xb", &e.id, 1000).await.unwrap(), 2);
    assert!(s.xinbox("xa").await.unwrap().is_empty());
    let changes = HubWrite {
        deliveries: vec![Delivery {
            seq: i64::MAX,
            message_id: "missing".into(),
            endpoint: e.id.clone(),
            expires_at: 2000,
            acked_at: Some(1000),
            rejected_at: None,
            rejection: None,
            state: "{}".into(),
        }],
        ..HubWrite::default()
    };
    assert!(
        s.acknowledge(
            "xb",
            changes,
            std::slice::from_ref(&e.id),
            &[inserted[1].seq],
            1000
        )
        .await
        .is_err()
    );
    assert!(!s.xinbox("xb").await.unwrap()[1].acked);
    s.contact_revoke("xa", "xb", 1000).await.unwrap();
    assert!(
        s.pending_machine_x("xb", "desk", 0, 0, 1000, 200)
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(s.xprune("xb").await.unwrap(), 3);
    assert!(s.xinbox("xb").await.unwrap().is_empty());
    s.contact_invite("xa", "xb", 1000).await.unwrap();
    s.contact_accept("xb", "xa", 1000).await.unwrap();
    let mut m = message("msg_retained");
    m.created_at = 1000;
    m.expires_at = 2000;
    let (x, _) = s
        .xinsert(
            "xb",
            m.clone(),
            XInbox {
                seq: 0,
                id: m.id.clone(),
                endpoint: "xe".into(),
                from_account: "xa".into(),
                sender: "xa/laptop/root".into(),
                client_id: "last".into(),
                message: m.envelope.clone(),
                thread: m.thread.clone(),
                grant: None,
                expires_at: 2000,
                at: 1000,
                acked: false,
            },
        )
        .await
        .unwrap();
    assert!(x.seq > inserted[2].seq);
    s.hub_write(
        "xb",
        HubWrite {
            sweep_at: Some(86_400_999),
            ..HubWrite::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(s.xinbox("xb").await.unwrap().len(), 1);
    s.hub_write(
        "xb",
        HubWrite {
            sweep_at: Some(86_401_000),
            ..HubWrite::default()
        },
    )
    .await
    .unwrap();
    assert!(s.xinbox("xb").await.unwrap().is_empty());
    s.put_endpoint(
        "xb",
        Endpoint {
            id: "xkept".into(),
            handle: "kept".into(),
            ..e.clone()
        },
    )
    .await
    .unwrap();
    for (n, endpoint) in ["xe", "xkept"].into_iter().enumerate() {
        let mut m = message(&format!("msg_crossdrop{n}"));
        m.created_at = 90_000_000;
        m.expires_at = 99_000_000;
        let x = XInbox {
            seq: 0,
            id: m.id.clone(),
            endpoint: endpoint.into(),
            from_account: "xa".into(),
            sender: "xa/laptop/root".into(),
            client_id: format!("drop{n}"),
            message: m.envelope.clone(),
            thread: m.thread.clone(),
            grant: Some("grant".into()),
            expires_at: m.expires_at,
            at: 90_000_000,
            acked: false,
        };
        s.xinsert("xb", m, x).await.unwrap();
    }
    s.hub_write(
        "xb",
        HubWrite {
            drop_xinbox: vec!["xe".into()],
            ..HubWrite::default()
        },
    )
    .await
    .unwrap();
    let left: Vec<_> = s
        .xinbox("xb")
        .await
        .unwrap()
        .into_iter()
        .map(|x| x.endpoint)
        .collect();
    assert_eq!(left, ["xkept"]);
}

async fn limits_suite(s: Arc<dyn RelayStore>) {
    s.create_account(Account {
        id: "limits".into(),
        handle: "limits".into(),
        created_at: 0,
    })
    .await
    .unwrap();
    let endpoint = |id: &str, handle: &str| Endpoint {
        id: id.into(),
        machine: "host".into(),
        handle: handle.into(),
        kind: "agent".into(),
        token_hash: None,
        last_seen: None,
        created_at: 0,
        fields: "{}".into(),
    };
    let one = endpoint("one", "a");
    let two = endpoint("two", "b");
    s.hub_write(
        "limits",
        HubWrite {
            endpoints: vec![one.clone(), two.clone()],
            ..HubWrite::default()
        },
    )
    .await
    .unwrap();
    let mut swapped_one = one.clone();
    swapped_one.handle = "b".into();
    let mut swapped_two = two.clone();
    swapped_two.handle = "a".into();
    s.hub_write(
        "limits",
        HubWrite {
            endpoints: vec![swapped_one.clone(), swapped_two.clone()],
            ..HubWrite::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(
        s.endpoints("limits", None).await.unwrap(),
        vec![swapped_two.clone(), swapped_one.clone()]
    );
    let mut invalid = swapped_one.clone();
    invalid.handle = "a".into();
    assert!(
        s.hub_write(
            "limits",
            HubWrite {
                endpoints: vec![invalid],
                ..HubWrite::default()
            }
        )
        .await
        .is_err()
    );
    assert_eq!(
        s.endpoints("limits", None).await.unwrap(),
        vec![swapped_two, swapped_one]
    );
    s.hub_write(
        "limits",
        HubWrite {
            endpoints: vec![one.clone(), two.clone()],
            ..HubWrite::default()
        },
    )
    .await
    .unwrap();
    let mut chain_one = one.clone();
    chain_one.handle = "b".into();
    let mut chain_two = two.clone();
    chain_two.handle = "c".into();
    s.hub_write(
        "limits",
        HubWrite {
            endpoints: vec![chain_one.clone(), chain_two.clone()],
            ..HubWrite::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(
        s.endpoints("limits", None).await.unwrap(),
        vec![chain_one, chain_two]
    );
    assert_eq!(s.stored_bytes("limits").await.unwrap(), 0);
    assert_eq!(s.stored_bytes("missing").await.unwrap(), 0);
    let message = Message {
        id: "size".into(),
        thread: "thread".into(),
        reply_to: None,
        kind: "message".into(),
        from_ep: one.id.clone(),
        to_addr: "host/c".into(),
        created_at: 1,
        expires_at: 100,
        envelope: serde_json::json!({"body":{"text":"ü\u{0}🙂"}}).to_string(),
    };
    let mut delivery = s
        .store_message(
            "limits",
            message,
            vec![NewDelivery {
                endpoint: two.id,
                expires_at: 100,
                state: "{}".into(),
            }],
            None,
        )
        .await
        .unwrap()
        .remove(0);
    assert_eq!(s.stored_bytes("limits").await.unwrap(), 7);
    assert_eq!(s.stored_bytes("missing").await.unwrap(), 0);
    delivery.acked_at = Some(2);
    s.update_delivery("limits", delivery).await.unwrap();
    assert_eq!(s.stored_bytes("limits").await.unwrap(), 7);
    s.hub_write(
        "limits",
        HubWrite {
            sweep_at: Some(101),
            ..HubWrite::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(s.stored_bytes("limits").await.unwrap(), 7);
    s.hub_write(
        "limits",
        HubWrite {
            sweep_at: Some(604800100),
            ..HubWrite::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(s.stored_bytes("limits").await.unwrap(), 0);
}

async fn credential_counts_suite(s: Arc<dyn RelayStore>) {
    let a = s
        .create_account(Account {
            id: "counts".into(),
            handle: "counts".into(),
            created_at: 0,
        })
        .await
        .unwrap();
    s.create_member(Member {
        id: "counts-member".into(),
        account_id: a.id.clone(),
        name: "owner".into(),
        email: None,
        role: Role::Owner,
        created_at: 0,
    })
    .await
    .unwrap();
    assert_eq!(s.credential_counts(&a.id, 0).await.unwrap(), (0, 0));
    assert_eq!(s.credential_counts("absent", 0).await.unwrap(), (0, 0));
    for (name, kind, expiry, revoked) in [
        ("counts-device", CredentialKind::Device, None, None),
        ("counts-token", CredentialKind::Token, Some(100), None),
        ("counts-expired", CredentialKind::Token, Some(50), None),
        ("counts-revoked", CredentialKind::Device, None, Some(40)),
    ] {
        let mut c = credential(name, &a.id, "counts-member");
        c.kind = kind;
        c.expires_at = expiry;
        c.revoked_at = revoked;
        s.create_credential(c).await.unwrap();
    }
    assert_eq!(s.credential_counts(&a.id, 49).await.unwrap(), (1, 2));
    assert_eq!(s.credential_counts(&a.id, 50).await.unwrap(), (1, 1));
    assert_eq!(s.credential_counts(&a.id, 100).await.unwrap(), (1, 0));
    assert_eq!(s.credential_counts("a", 49).await.unwrap(), (0, 0));
}

async fn check_open_keys(s: &dyn RelayStore, from: &str, expected: &[&str]) {
    let keys = s.waiting_hold_keys("a", from).await;
    if s.lists_waiting_hold_keys() {
        assert_eq!(keys.unwrap(), expected);
    } else {
        assert!(matches!(
            keys,
            Err(StoreError::Backend(reason)) if reason == OPEN_HOLD_KEYS_UNAVAILABLE
        ));
    }
}

async fn judge_suite(s: Arc<dyn RelayStore>) {
    assert!(s.waiting_hold_keys("a", "ep1").await.unwrap().is_empty());
    assert!(!s.judge_enabled("a").await.unwrap());
    s.set_judge_enabled("a", true, 5).await.unwrap();
    assert!(s.judge_enabled("a").await.unwrap());
    assert!(!s.judge_enabled("b").await.unwrap());
    assert!(!s.hub_credential("a", "cred1").await.unwrap());
    s.mark_hub_credential("a", "cred1", 5).await.unwrap();
    s.mark_hub_credential("a", "cred1", 6).await.unwrap();
    assert!(s.hub_credential("a", "cred1").await.unwrap());
    assert!(!s.hub_credential("b", "cred1").await.unwrap());
    let held = |id: &str, at: i64| Hold {
        id: id.into(),
        from_ep: "ep1".into(),
        client_id: Some(format!("c-{id}")),
        params: "{\"body\":\"x\"}".into(),
        origin: "{}".into(),
        verdict: "{}".into(),
        created_at: at,
        expires_at: at + 100,
        state: "held".into(),
        by: None,
        resolved_at: None,
        review: None,
    };
    s.put_hold("a", held("h1", 10)).await.unwrap();
    s.put_hold("a", held("h2", 20)).await.unwrap();
    assert!(matches!(
        s.put_hold("a", held("h1", 30)).await,
        Err(StoreError::Conflict)
    ));
    assert!(s.hold("b", "h1").await.unwrap().is_none());
    let listed: Vec<_> = s
        .holds("a", None, 10)
        .await
        .unwrap()
        .into_iter()
        .map(|h| h.id)
        .collect();
    assert_eq!(listed, ["h2", "h1"]);
    assert_eq!(s.holds("a", Some("refused"), 10).await.unwrap(), vec![]);
    assert_eq!(s.holds("a", None, 1).await.unwrap().len(), 1);
    assert_eq!(
        s.waiting_hold("a", "ep1", "c-h1")
            .await
            .unwrap()
            .unwrap()
            .id,
        "h1"
    );
    assert!(s.waiting_hold("a", "ep2", "c-h1").await.unwrap().is_none());
    let mut claimed = held("h1", 10);
    claimed.state = "releasing".into();
    assert!(s.update_hold("a", claimed.clone(), "held").await.unwrap());
    assert!(!s.update_hold("a", claimed.clone(), "held").await.unwrap());
    check_open_keys(s.as_ref(), "ep1", &["c-h2", "c-h1"]).await;
    check_open_keys(s.as_ref(), "ep2", &[]).await;
    assert!(s.hold_accounts(109).await.unwrap().is_empty());
    assert_eq!(s.hold_accounts(110).await.unwrap()[0].id, "a");
    assert_eq!(s.due_holds("a", 110).await.unwrap(), vec![claimed.clone()]);
    assert_eq!(s.due_holds("a", 1000).await.unwrap().len(), 2);
    let mut reviewed = held("h2", 20);
    reviewed.review = Some("{\"action\":\"refuse\"}".into());
    assert!(s.update_hold("a", reviewed, "held").await.unwrap());
    assert_eq!(s.due_holds("a", 0).await.unwrap()[0].id, "h2");
    assert_eq!(
        s.hold_accounts(0)
            .await
            .unwrap()
            .into_iter()
            .map(|a| a.id)
            .collect::<Vec<_>>(),
        ["a"]
    );
    let mut resolved = claimed;
    resolved.state = "released".into();
    resolved.by = Some("owner".into());
    resolved.resolved_at = Some(50);
    resolved.params = "{\"bytes\":1}".into();
    assert!(
        s.update_hold("a", resolved.clone(), "releasing")
            .await
            .unwrap()
    );
    assert_eq!(s.hold("a", "h1").await.unwrap(), Some(resolved));
    assert!(s.waiting_hold("a", "ep1", "c-h1").await.unwrap().is_none());
    check_open_keys(s.as_ref(), "ep1", &["c-h2"]).await;
    s.put_judge_sent("a", "ep1", "c1", "f1", "{\"id\":\"m1\"}", 40)
        .await
        .unwrap();
    s.put_judge_sent("a", "ep1", "c1", "f2", "{\"id\":\"m2\"}", 45)
        .await
        .unwrap();
    assert_eq!(
        s.judge_sent("a", "ep1", "c1", 0).await.unwrap(),
        Some(("f2".into(), "{\"id\":\"m2\"}".into()))
    );
    assert!(s.judge_sent("a", "ep1", "c1", 45).await.unwrap().is_none());
    assert!(s.judge_sent("b", "ep1", "c1", 0).await.unwrap().is_none());
    s.purge_holds("a", 50, 45).await.unwrap();
    assert!(s.hold("a", "h1").await.unwrap().is_none());
    assert!(s.hold("a", "h2").await.unwrap().is_some());
    assert!(s.judge_sent("a", "ep1", "c1", 0).await.unwrap().is_none());
    if s.atomic_hold_release() {
        release_suite(s.as_ref(), held("h2", 20)).await;
    }
    for id in ["tie1", "tie3", "tie2"] {
        let mut h = held(id, 30);
        h.client_id = Some("tie".into());
        s.put_hold("a", h).await.unwrap();
    }
    let newest = s.waiting_hold("a", "ep1", "tie").await.unwrap().unwrap();
    assert_eq!(newest.id, "tie3");
    s.hub_write(
        "a",
        HubWrite {
            purge: true,
            ..HubWrite::default()
        },
    )
    .await
    .unwrap();
    assert!(s.hold("a", "h2").await.unwrap().is_none());
    assert!(s.judge_enabled("a").await.unwrap());
    assert!(s.hub_credential("a", "cred1").await.unwrap());
    s.set_judge_enabled("a", false, 6).await.unwrap();
    assert!(!s.judge_enabled("a").await.unwrap());
}

async fn release_suite(s: &dyn RelayStore, held: Hold) {
    let release = |at| {
        let mut h = held.clone();
        h.state = "released".into();
        h.by = Some("owner".into());
        h.resolved_at = Some(at);
        h.params = r#"{"bytes":1}"#.into();
        HubWrite {
            release: Some(Box::new(HoldRelease {
                hold: h,
                fingerprint: "digest".into(),
                result: serde_json::json!({"deliveries":[{}]}),
            })),
            ..HubWrite::default()
        }
    };
    let mail = |id| Message {
        from_ep: "ep1".into(),
        ..message(id)
    };
    let delivery = NewDelivery {
        endpoint: "recipient".into(),
        expires_at: 120,
        state: "{}".into(),
    };
    assert!(matches!(
        s.route_message(
            "a",
            mail("late"),
            vec![delivery.clone()],
            None,
            release(120)
        )
        .await,
        Err(StoreError::NotFound)
    ));
    assert!(s.message("a", "late").await.unwrap().is_none());
    assert_eq!(s.hold("a", "h2").await.unwrap().unwrap().state, "held");
    let routed = s
        .route_message(
            "a",
            mail("released"),
            vec![delivery.clone()],
            None,
            release(119),
        )
        .await
        .unwrap();
    let released = s.hold("a", "h2").await.unwrap().unwrap();
    assert_eq!(released.state, "released");
    assert!(released.review.is_none());
    let (digest, result) = s.judge_sent("a", "ep1", "c-h2", 0).await.unwrap().unwrap();
    assert_eq!(digest, "digest");
    let result: serde_json::Value = serde_json::from_str(&result).unwrap();
    assert_eq!(result["deliveries"][0]["seq"], routed[0].seq);
    assert!(matches!(
        s.route_message("a", mail("again"), vec![delivery], None, release(119))
            .await,
        Err(StoreError::NotFound)
    ));
    assert!(s.message("a", "again").await.unwrap().is_none());
}

async fn topics_suite(s: Arc<dyn RelayStore>) {
    s.create_account(Account {
        id: "topics".into(),
        handle: "topics".into(),
        created_at: 0,
    })
    .await
    .unwrap();
    let a = "topics";
    let endpoint = |id: &str| Endpoint {
        id: id.into(),
        machine: "host".into(),
        handle: id.into(),
        kind: "agent".into(),
        token_hash: None,
        last_seen: None,
        created_at: 0,
        fields: "{}".into(),
    };
    s.hub_write(
        a,
        HubWrite {
            endpoints: vec![
                endpoint("p"),
                endpoint("s1"),
                endpoint("s2"),
                endpoint("s3"),
            ],
            topics: vec![(
                TopicRecord {
                    id: "t1".into(),
                    name: "news".into(),
                    owner: "p".into(),
                    access: "org".into(),
                    publish: "subscribers".into(),
                    retain: 1,
                    seq: 1,
                    created_at: 0,
                    last_at: None,
                    recent: "[]".into(),
                },
                None,
            )],
            ..HubWrite::default()
        },
    )
    .await
    .unwrap();
    let message = |id: &str| Message {
        id: id.into(),
        thread: "t".into(),
        reply_to: None,
        kind: "message".into(),
        from_ep: "p".into(),
        to_addr: "topics/#news".into(),
        created_at: 0,
        expires_at: i64::MAX / 2,
        envelope: "{}".into(),
    };
    let to = |e: &str| NewDelivery {
        endpoint: e.into(),
        expires_at: i64::MAX / 2,
        state: "{}".into(),
    };
    let previous = r#"{"id":"previous"}"#;
    s.put_judge_sent(a, "p", "post", "old", previous, 1)
        .await
        .unwrap();
    let out = s
        .route_message(
            a,
            message("m1"),
            vec![to("s3"), to("s1"), to("s2")],
            Some(Idempotency {
                from_ep: "p".into(),
                client_id: "post".into(),
                payload_hash: "current".into(),
                result: r#"{"id":"m1","pending_contacts":1}"#.into(),
                created_at: 2,
            }),
            HubWrite {
                pairs: ["s3", "s1", "s2"]
                    .iter()
                    .map(|e| {
                        (
                            PairEvent {
                                from_ep: "p".into(),
                                to_ep: (*e).into(),
                                at: 5,
                            },
                            false,
                        )
                    })
                    .collect(),
                topic_retained: vec![("t1".into(), 1, "m1".into())],
                ..HubWrite::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(
        out.iter().map(|d| d.endpoint.as_str()).collect::<Vec<_>>(),
        ["s3", "s1", "s2"]
    );
    let settle = |result: &str| HubWrite {
        idempotency_results: vec![("p".into(), "post".into(), result.into())],
        ..HubWrite::default()
    };
    assert!(matches!(
        s.hub_write(a, settle("{}")).await,
        Err(StoreError::Conflict)
    ));
    let current = r#"{"id":"m1","reached":4}"#;
    s.hub_write(a, settle(current)).await.unwrap();
    assert_eq!(
        s.judge_sent(a, "p", "post", 0).await.unwrap(),
        Some(("old".into(), previous.into()))
    );
    s.hub_write(a, settle(previous)).await.unwrap();
    let sent = s.idempotency(a, "p", "post").await.unwrap().unwrap();
    assert_eq!(sent.result, current);
    s.put_judge_sent(a, "p", "post", "digest", r#"{"id":"m1"}"#, 2)
        .await
        .unwrap();
    s.hub_write(a, settle(current)).await.unwrap();
    assert_eq!(
        s.judge_sent(a, "p", "post", 0).await.unwrap(),
        Some(("digest".into(), current.into()))
    );
    let mut seqs: Vec<_> = out.iter().map(|d| d.seq).collect();
    seqs.sort_unstable();
    seqs.dedup();
    assert_eq!(seqs.len(), 3);
    assert_eq!(
        s.pairs(a, Some("p"), None, 0, false).await.unwrap().len(),
        3
    );
    assert_eq!(
        s.pairs(a, None, Some("s1"), 0, false).await.unwrap().len(),
        1
    );
    let counts = s
        .open_delivery_counts(a, &["s1".into(), "s2".into(), "none".into()], 0)
        .await
        .unwrap();
    assert_eq!((counts.get("s1"), counts.get("none")), (Some(&1), None));
    s.hub_write(
        a,
        HubWrite {
            states: vec![
                ("k1".into(), Some("1".into())),
                ("k2".into(), Some("2".into())),
            ],
            ..HubWrite::default()
        },
    )
    .await
    .unwrap();
    let states = s.states(a, &["k1".into(), "k3".into()]).await.unwrap();
    assert_eq!(
        states.into_iter().collect::<Vec<_>>(),
        [("k1".to_owned(), "1".to_owned())]
    );
    s.hub_write(
        a,
        HubWrite {
            drop_unread: vec!["s1".into(), "s2".into(), "s3".into()],
            ..HubWrite::default()
        },
    )
    .await
    .unwrap();
    assert!(s.message(a, "m1").await.unwrap().is_some());
    let many = s
        .add_deliveries_many(a, vec![("m1".into(), vec![to("s1")])], HubWrite::default())
        .await
        .unwrap();
    assert_eq!(many.len(), 1);
    let cross = Message {
        id: "x1".into(),
        from_ep: "a/m/p".into(),
        to_addr: "a/#news".into(),
        ..message("x1")
    };
    let inbox = |e: &str| XInbox {
        seq: 0,
        id: "x1".into(),
        endpoint: e.into(),
        from_account: "a".into(),
        sender: "a/m/p".into(),
        client_id: format!("c-{e}"),
        message: "{}".into(),
        thread: "t".into(),
        grant: None,
        expires_at: cross.expires_at,
        at: 7,
        acked: false,
    };
    let first = s
        .xinsert_many(a, cross.clone(), vec![inbox("s2"), inbox("s1")])
        .await
        .unwrap();
    assert!(first.iter().all(|(_, duplicate)| !duplicate));
    let again = s
        .xinsert_many(a, cross.clone(), vec![inbox("s1"), inbox("s3")])
        .await
        .unwrap();
    assert_eq!(
        (again[0].0.seq, again[0].1, again[1].1),
        (first[1].0.seq, true, false)
    );
    let held = s.xinbox(a).await.unwrap();
    assert_eq!(
        held.iter()
            .map(|x| x.endpoint.as_str())
            .collect::<BTreeSet<_>>(),
        BTreeSet::from(["s1", "s2", "s3"])
    );
    assert_eq!(s.xinbox_meta(a).await.unwrap(), held);
    let half = |endpoint: &str| XInbox {
        id: "x9".into(),
        client_id: format!("half-{endpoint}"),
        ..inbox(endpoint)
    };
    let lost = Message {
        id: "x9".into(),
        ..cross.clone()
    };
    assert!(
        s.xinsert_many(a, lost, vec![half("s1"), half("nobody")])
            .await
            .is_err()
    );
    assert!(s.message(a, "x9").await.unwrap().is_none());
    assert_eq!(s.xinbox(a).await.unwrap(), held);
    assert_eq!(
        s.local_unread_counts(a, &["s1".into(), "s2".into()], 0)
            .await
            .unwrap()
            .into_iter()
            .collect::<Vec<_>>(),
        [("s1".to_owned(), 1)]
    );
    let taken = XInbox {
        id: "m1".into(),
        client_id: "taken".into(),
        ..inbox("s1")
    };
    let foreign = Message {
        id: "m1".into(),
        ..cross.clone()
    };
    assert!(
        s.xinsert_many(a, foreign.clone(), vec![taken.clone()])
            .await
            .is_err()
    );
    assert!(s.xinsert(a, foreign, taken).await.is_err());
    s.hub_write(
        a,
        HubWrite {
            clear_inboxes: vec!["s1".into()],
            ..HubWrite::default()
        },
    )
    .await
    .unwrap();
    assert!(s.message(a, "x1").await.unwrap().is_some());

    let client = Machine {
        name: "host".into(),
        token_id: "token".into(),
        actor_id: "member".into(),
        user_id: a.into(),
        binding: Some("binding".into()),
        kind: "client".into(),
        created_at: 0,
        last_seen: None,
    };
    s.put_machine(a, client.clone()).await.unwrap();
    let key = "topic_machine:host";
    let sub = |id: &str| TopicSub {
        endpoint: id.into(),
        cursor: 1,
        muted: false,
        at: 10,
    };
    s.hub_write(
        a,
        HubWrite {
            endpoints: vec![Endpoint {
                machine: "other".into(),
                ..endpoint("s3")
            }],
            states: vec![(key.into(), Some("true".into()))],
            topic_subs: ["s1", "s3"]
                .into_iter()
                .map(|id| ("t1".into(), id.into(), Some(sub(id))))
                .collect(),
            ..HubWrite::default()
        },
    )
    .await
    .unwrap();
    let mail = |id: &str, envelope: &str| Message {
        envelope: envelope.into(),
        ..message(id)
    };
    let publish = r#"{"via":"topics/#news","body":{"text":"a\u0000b"}}"#;
    s.store_message(
        a,
        mail("published", publish),
        vec![to("s1"), to("s2"), to("s3")],
        None,
    )
    .await
    .unwrap();
    let mut read = s
        .store_message(a, mail("read", publish), vec![to("s1")], None)
        .await
        .unwrap()
        .remove(0);
    read.acked_at = Some(12);
    s.update_delivery(a, read).await.unwrap();
    for (id, envelope) in [
        ("ask", r#"{"via":"topics/#obj.work.1","obj":{}}"#),
        ("tagged", r#"{"via":"topics/#news","obj":{}}"#),
        ("virtual", r#"{"via":"topics/#obj.work.2"}"#),
        ("nested", r#"{"body":{"data":{"via":"topics/#news"}}}"#),
        ("direct", r#"{"via":"topics/desk/reader"}"#),
    ] {
        s.store_message(a, mail(id, envelope), vec![to("s1")], None)
            .await
            .unwrap();
    }
    let disable = HubWrite {
        drop_topic_unread: Some(TopicMailDrop {
            state_key: key.into(),
            machine: "host".into(),
            event: (
                EventLog::Audit,
                Event {
                    id: 0,
                    at: 13,
                    kind: "topic_mail_dropped".into(),
                    endpoint: None,
                    reference: Some("host".into()),
                    detail: "null".into(),
                },
            ),
        }),
        ..HubWrite::default()
    };
    s.hub_write(a, disable.clone()).await.unwrap();
    let left = s.deliveries(a, "s1", 0).await.unwrap();
    assert_eq!(
        left.iter()
            .map(|d| d.message_id.as_str())
            .collect::<Vec<_>>(),
        ["read", "ask", "tagged", "virtual", "nested", "direct"]
    );
    let published = s.message_deliveries(a, "published").await.unwrap();
    assert_eq!(published.len(), 1);
    assert_eq!(published[0].endpoint, "s3");
    assert_eq!(s.topic_subs(a, "t1").await.unwrap(), [sub("s3")]);
    assert!(s.state(a, key).await.unwrap().is_none());
    s.put_state(a, key, Some("true")).await.unwrap();
    s.hub_write(a, disable.clone()).await.unwrap();
    let audit = s.events(a, EventLog::Audit, 0).await.unwrap();
    assert_eq!(audit.len(), 1);
    assert_eq!(audit[0].kind, "topic_mail_dropped");
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&audit[0].detail).unwrap(),
        serde_json::json!({"machine":"host","deliveries":2,"subscriptions":1})
    );

    let with_sub = || HubWrite {
        topic_subs: vec![("t1".into(), "s1".into(), Some(sub("s1")))],
        ..HubWrite::default()
    };
    s.route_message(a, mail("before", publish), vec![to("s1")], None, with_sub())
        .await
        .unwrap();
    let bridge = HubWrite {
        require_bindings: vec![(client.name.clone(), client.binding.clone())],
        machines: vec![Machine {
            kind: "bridge".into(),
            ..client
        }],
        ..disable
    };
    assert!(s.state(a, key).await.unwrap().is_none());
    s.hub_write(a, bridge.clone()).await.unwrap();
    assert_eq!(s.deliveries(a, "s1", 0).await.unwrap(), left);
    assert_eq!(s.topic_subs(a, "t1").await.unwrap(), [sub("s3")]);
    let audit = s.events(a, EventLog::Audit, 0).await.unwrap();
    assert_eq!(audit.len(), 2);
    assert_eq!(audit[1].kind, "topic_mail_dropped");
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&audit[1].detail).unwrap(),
        serde_json::json!({"machine":"host","deliveries":1,"subscriptions":1})
    );

    let after = s
        .route_message(a, mail("after", publish), vec![to("s1")], None, with_sub())
        .await
        .unwrap();
    for _ in 0..10 {
        s.hub_write(a, bridge.clone()).await.unwrap();
    }
    assert_eq!(s.message_deliveries(a, "after").await.unwrap(), after);
    assert_eq!(s.topic_subs(a, "t1").await.unwrap().len(), 2);
    assert_eq!(s.events(a, EventLog::Audit, 0).await.unwrap(), audit);
    assert!(s.state(a, key).await.unwrap().is_none());
}

#[cfg(test)]
mod tests {
    use super::*;
    use sqlx::postgres::PgPoolOptions;

    #[test]
    fn claim_changed_requires_two_known_members() {
        for claim in [None, Some(""), Some("0"), Some("a"), Some("b")] {
            for bridge in [None, Some(""), Some("0"), Some("a"), Some("b")] {
                let changed = matches!(
                    (claim, bridge),
                    (Some("a"), Some("b")) | (Some("b"), Some("a"))
                );
                assert_eq!(claim_changed(claim, bridge), changed);
                assert_eq!(
                    bridge_must_drop_objective_mail(claim, bridge),
                    bridge.is_none() || changed
                );
            }
        }
    }

    macro_rules! seed_legacy {
        ($pool:expr, $schema:expr) => {{
            for statement in $schema.split(';').filter(|s| !s.trim().is_empty()) {
                sqlx::query(statement).execute($pool).await.unwrap();
            }
            sqlx::query("CREATE TABLE relay_migrations(name TEXT PRIMARY KEY,at BIGINT NOT NULL)").execute($pool).await.unwrap();
            sqlx::query("INSERT INTO relay_migrations(name,at) VALUES('0001_init',0)").execute($pool).await.unwrap();
            let account = Account { id:"legacy".into(),handle:"legacy".into(),created_at:7 };
            let member = Member { id:"legacy".into(),account_id:"legacy".into(),name:"legacy".into(),email:Some("legacy@example.test".into()),role:Role::Admin,created_at:8 };
            let credential = credential("legacy","legacy","legacy");
            let mut code = device("legacy"); code.state=DeviceState::Redeemed; code.account_id=Some("legacy".into()); code.member_id=Some("legacy".into()); code.credential_id=Some("legacy".into()); code.last_poll_at=Some(42);
            sqlx::query("INSERT INTO accounts(id,handle,created_at,payload) VALUES('legacy','legacy',7,$1)").bind(serde_json::to_string(&account).unwrap()).execute($pool).await.unwrap();
            sqlx::query("INSERT INTO pair_events(account_id,from_ep,to_ep,at) VALUES('legacy','old','peer',10)").execute($pool).await.unwrap();
            sqlx::query("INSERT INTO members(id,account_id,name,created_at,payload) VALUES('legacy','legacy','legacy',8,$1)").bind(serde_json::to_string(&member).unwrap()).execute($pool).await.unwrap();
            sqlx::query("INSERT INTO credentials(id,account_id,member_id,kind,name,secret_hash,created_at,payload) VALUES('legacy','legacy','legacy','token','legacy','legacy',10,$1)").bind(serde_json::to_string(&credential).unwrap()).execute($pool).await.unwrap();
            sqlx::query("INSERT INTO device_codes(device_code_hash,user_code,expires_at,payload) VALUES('legacy','legacy',900000,$1)").bind(serde_json::to_string(&code).unwrap()).execute($pool).await.unwrap();
        }};
    }
    macro_rules! check_upgrade {
        ($pool:expr, $s:expr) => {{
            assert!($s.supports_objective_mail());
            assert_eq!(
                sqlx::query_scalar::<_, String>("SELECT role FROM members WHERE id='legacy'")
                    .fetch_one($pool)
                    .await
                    .unwrap(),
                "admin"
            );
            assert_eq!(
                sqlx::query_scalar::<_, String>("SELECT email FROM members WHERE id='legacy'")
                    .fetch_one($pool)
                    .await
                    .unwrap(),
                "legacy@example.test"
            );
            assert_eq!(
                sqlx::query_scalar::<_, String>(
                    "SELECT state FROM device_codes WHERE device_code_hash='legacy'"
                )
                .fetch_one($pool)
                .await
                .unwrap(),
                "redeemed"
            );
            assert_eq!(
                sqlx::query_scalar::<_, i64>(
                    "SELECT last_poll_at FROM device_codes WHERE device_code_hash='legacy'"
                )
                .fetch_one($pool)
                .await
                .unwrap(),
                42
            );
            assert_eq!(
                sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM relay_migrations")
                    .fetch_one($pool)
                    .await
                    .unwrap(),
                10
            );
            sqlx::query(
                "INSERT INTO pair_events(account_id,from_ep,to_ep,at) VALUES('legacy','old','peer',20)",
            )
            .execute($pool)
            .await
            .unwrap();
            let mut old = Endpoint {
                id: "old".into(),
                machine: "desk".into(),
                handle: "old".into(),
                kind: "agent".into(),
                token_hash: None,
                last_seen: None,
                created_at: 0,
                fields: "{}".into(),
            };
            let mut peer = Endpoint {
                id: "peer".into(),
                handle: "peer".into(),
                ..old.clone()
            };
            $s.put_endpoint("legacy", peer.clone()).await.unwrap();
            $s.put_endpoint("legacy", old.clone()).await.unwrap();
            assert_eq!(
                $s.tree_counts("legacy", "desk", "old", 20, None)
                    .await
                    .unwrap(),
                (2, 2)
            );
            old.fields = r#"{"tree":"new"}"#.into();
            $s.put_endpoint("legacy", old).await.unwrap();
            peer.machine.clear();
            peer.handle = "_gone_peer".into();
            $s.put_endpoint("legacy", peer).await.unwrap();
            assert_eq!(
                $s.tree_counts("legacy", "desk", "new", 20, Some("_gone_"))
                    .await
                    .unwrap(),
                (0, 0)
            );
            assert_eq!(
                $s.tree_counts("legacy", "desk", "new", 3_600_010, None)
                    .await
                    .unwrap(),
                (0, 1)
            );
            for table in [
                "pair_events",
                "endpoints",
                "device_codes",
                "credentials",
                "members",
                "accounts",
            ] {
                sqlx::query(&format!("DELETE FROM {table}"))
                    .execute($pool)
                    .await
                    .unwrap();
            }
        }};
    }
    macro_rules! seed_x {
        ($pool:expr, $schemas:expr) => {{
            sqlx::query("CREATE TABLE relay_migrations(name TEXT PRIMARY KEY,at BIGINT NOT NULL)").execute($pool).await.unwrap();
            for (name, schema) in $schemas {
                for statement in schema.split(';').filter(|s| !s.trim().is_empty()) {
                    sqlx::query(statement).execute($pool).await.unwrap();
                }
                sqlx::query("INSERT INTO relay_migrations(name,at) VALUES($1,0)").bind(name).execute($pool).await.unwrap();
            }
            for statement in [
                "INSERT INTO accounts(id,handle,created_at,payload) VALUES('xl','xl',0,'{}'),('xp','xp',0,'{}')",
                "INSERT INTO endpoints(account_id,id,machine,handle,kind,token_hash,created_at,last_seen,payload,fields) VALUES('xl','ep1','desk','renamed','agent',NULL,0,NULL,'{}','{}'),('xl','ep2','desk','root','agent',NULL,0,NULL,'{}','{}'),('xl','ep3','desk','other','agent',NULL,0,NULL,'{}','{}'),('xl','ep4','desk','fresh','agent',NULL,0,NULL,'{}','{}')",
                "INSERT INTO messages(account_id,id,thread,reply_to,kind,from_ep,to_addr,created_at,expires_at,payload,envelope) VALUES('xl','m1','t',NULL,'message','xp/a/b','xl/desk/root',0,999,'{}','{}'),('xl','m2','t',NULL,'message','xp/a/b','xl/desk/root',0,999,'{}','{}'),('xl','m3','t',NULL,'message','xp/a/b','xl/desk/root',0,999,'{}','{}'),('xl','m4','t',NULL,'message','xp/a/b','xl/desk/other',0,999,'{}','{}'),('xl','m5','t',NULL,'message','xp/a/b','xl/desk/other',0,999,'{}','{}'),('xl','m6','t',NULL,'message','xp/a/b','xl/desk/fresh',0,999,'{}','{}'),('xl','m7','t',NULL,'message','xp/a/b','xl/desk/older',0,999,'{}','{}')",
                "INSERT INTO deliveries(seq,account_id,message_id,endpoint,expires_at,acked_at,state) VALUES(101,'xl','m1','ep1',999,40,'{}'),(102,'xl','m2','ep2',999,40,'{}'),(103,'xl','m3','ep1',999,NULL,'{}'),(104,'xl','m4','ep3',999,NULL,'{}'),(105,'xl','m5','ep3',999,70,'{}'),(106,'xl','m6','ep4',999,95,'{}'),(107,'xl','m7','ep4',999,60,'{}')",
                "INSERT INTO xinbox(account_id,seq,id,endpoint,from_account,sender,client_id,message,thread,reply_grant,expires_at,at) VALUES('xl',101,'m1','desk/root','xp','xp/a/b','c101','{}','t',NULL,999,0),('xl',102,'m2','desk/root','xp','xp/a/b','c102','{}','t',NULL,999,0),('xl',103,'m3','desk/root','xp','xp/a/b','c103','{}','t',NULL,999,0),('xl',104,'m4','desk/other','xp','xp/a/b','c104','{}','t',NULL,999,0),('xl',105,'m5','desk/other','xp','xp/a/b','c105','{}','t',NULL,999,0),('xl',106,'m6','desk/fresh','xp','xp/a/b','c106','{}','t',NULL,999,0),('xl',107,'m7','desk/older','xp','xp/a/b','c107','{}','t',NULL,999,0)",
                "INSERT INTO xcursor(account_id,endpoint,acked_seq,at,old_seq,old_at) VALUES('xl','desk/root',102,50,7,3),('xl','desk/fresh',106,95,NULL,NULL),('xl','desk/older',107,60,NULL,NULL),('xl','gone/x',4,0,NULL,NULL)",
            ] {
                sqlx::query(statement).execute($pool).await.unwrap();
            }
        }};
    }
    macro_rules! check_x {
        ($pool:expr, $s:expr) => {{
            assert_eq!(
                sqlx::query_as::<_, (i64, String)>(
                    "SELECT seq,endpoint FROM xinbox WHERE account_id='xl' ORDER BY seq"
                )
                .fetch_all($pool)
                .await
                .unwrap(),
                [
                    (101, "ep1"),
                    (102, "ep2"),
                    (103, "ep1"),
                    (104, "ep3"),
                    (105, "ep3"),
                    (106, "ep4"),
                    (107, "ep4")
                ]
                .map(|(n, e)| (n, e.to_owned()))
                .to_vec()
            );
            assert_eq!(
                sqlx::query_as::<_, (String, i64, i64, Option<i64>, Option<i64>)>(
                    "SELECT endpoint,acked_seq,at,old_seq,old_at FROM xcursor WHERE account_id='xl' ORDER BY endpoint"
                )
                .fetch_all($pool)
                .await
                .unwrap(),
                [("ep1", 101, 50), ("ep2", 102, 50), ("ep4", 107, 95)]
                    .map(|(e, n, at)| (e.to_owned(), n, at, None, None))
                    .into_iter()
                    .chain([("gone/x".to_owned(), 4, 0, None, None)])
                    .collect::<Vec<_>>()
            );
            let s = $s;
            assert_eq!(s.claim_member("xl", "ep1").await.unwrap(), None);
            s.contact_invite("xl", "xp", 0).await.unwrap();
            s.contact_accept("xp", "xl", 0).await.unwrap();
            let open = || async {
                s.open_deliveries("xl", "ep3", 0, 500, 200)
                    .await
                    .unwrap()
                    .iter()
                    .map(|d| d.seq)
                    .collect::<Vec<_>>()
            };
            let acked = || async {
                s.xinbox("xl")
                    .await
                    .unwrap()
                    .into_iter()
                    .find(|x| x.seq == 105)
                    .unwrap()
                    .acked
            };
            assert!(acked().await);
            assert_eq!(open().await, vec![104]);
            assert_eq!(s.xack("xl", &["ep3".into()], &[104], 500).await.unwrap(), 1);
            assert!(open().await.is_empty());
            let mut m = message("msg_after_gap");
            m.expires_at = 999;
            let (x, _) = s
                .xinsert(
                    "xl",
                    m.clone(),
                    XInbox {
                        seq: 0,
                        id: m.id.clone(),
                        endpoint: "ep3".into(),
                        from_account: "xp".into(),
                        sender: "xp/a/b".into(),
                        client_id: "after-gap".into(),
                        message: m.envelope.clone(),
                        thread: m.thread.clone(),
                        grant: None,
                        expires_at: 999,
                        at: 500,
                        acked: false,
                    },
                )
                .await
                .unwrap();
            assert_eq!(open().await, vec![x.seq]);
            assert_eq!(s.xack("xl", &["ep3".into()], &[x.seq], 500).await.unwrap(), 1);
            assert!(open().await.is_empty());
            assert_eq!(
                sqlx::query_scalar::<_, i64>(
                    "SELECT acked_seq FROM xcursor WHERE account_id='xl' AND endpoint='ep3'"
                )
                .fetch_one($pool)
                .await
                .unwrap(),
                x.seq
            );
            assert!(acked().await);
        }};
    }
    #[tokio::test]
    async fn sqlite_xinbox_endpoint_ids() {
        let base = std::env::var("CARGO_TARGET_DIR")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|_| {
                std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target")
            });
        tokio::fs::create_dir_all(&base).await.unwrap();
        let file = base.join(format!("store-test-{}.db", rand::random::<u64>()));
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(
                sqlx::sqlite::SqliteConnectOptions::new()
                    .filename(&file)
                    .create_if_missing(true),
            )
            .await
            .unwrap();
        seed_x!(
            &pool,
            [
                (
                    "0001_init",
                    include_str!("../migrations/sqlite/0001_init.sql")
                ),
                (
                    "0002_query_fields",
                    include_str!("../migrations/sqlite/0002_query_fields.sql")
                ),
                (
                    "0003_open_deliveries",
                    include_str!("../migrations/sqlite/0003_open_deliveries.sql")
                ),
                (
                    "0004_contacts",
                    include_str!("../migrations/sqlite/0004_contacts.sql")
                ),
                (
                    "0005_revocations",
                    include_str!("../migrations/sqlite/0005_revocations.sql")
                ),
                (
                    "0006_judge",
                    include_str!("../migrations/sqlite/0006_judge.sql")
                ),
            ]
        );
        let s = SqliteStore::connect(&format!("sqlite://{}", file.display()))
            .await
            .unwrap();
        check_x!(&pool, &s);
        drop(s);
        pool.close().await;
        let _ = tokio::fs::remove_file(file).await;
    }
    async fn with_postgres<F>(test: impl FnOnce(String) -> F)
    where
        F: Future<Output = ()> + Send + 'static,
    {
        let Ok(url) = std::env::var("SCP_RELAY_TEST_PG") else {
            eprintln!("skip PostgreSQL: SCP_RELAY_TEST_PG is unset");
            return;
        };
        let admin = PgPoolOptions::new()
            .max_connections(1)
            .acquire_timeout(std::time::Duration::from_secs(3))
            .connect(&url)
            .await
            .expect("SCP_RELAY_TEST_PG is set but PostgreSQL is unreachable");
        let name = format!("scp_relay_test_{:016x}", rand::random::<u64>());
        sqlx::query(&format!("CREATE DATABASE {name}"))
            .execute(&admin)
            .await
            .unwrap();
        let (base, query) = url.split_once('?').unwrap_or((&url, ""));
        let (prefix, _) = base.rsplit_once('/').unwrap();
        let test_url = format!(
            "{prefix}/{name}{}",
            if query.is_empty() {
                String::new()
            } else {
                format!("?{query}")
            }
        );
        let task = tokio::spawn(test(test_url)).await;
        sqlx::query(&format!("DROP DATABASE {name} WITH (FORCE)"))
            .execute(&admin)
            .await
            .unwrap();
        admin.close().await;
        task.unwrap();
    }
    #[tokio::test]
    async fn postgres_xinbox_endpoint_ids() {
        with_postgres(|test_url| async move {
            let pool = PgPoolOptions::new()
                .max_connections(1)
                .connect(&test_url)
                .await
                .unwrap();
            seed_x!(
                &pool,
                [
                    (
                        "0001_init",
                        include_str!("../migrations/postgres/0001_init.sql")
                    ),
                    (
                        "0002_query_fields",
                        include_str!("../migrations/postgres/0002_query_fields.sql")
                    ),
                    (
                        "0003_open_deliveries",
                        include_str!("../migrations/postgres/0003_open_deliveries.sql")
                    ),
                    (
                        "0004_contacts",
                        include_str!("../migrations/postgres/0004_contacts.sql")
                    ),
                    (
                        "0005_revocations",
                        include_str!("../migrations/postgres/0005_revocations.sql")
                    ),
                    (
                        "0006_judge",
                        include_str!("../migrations/postgres/0006_judge.sql")
                    ),
                ]
            );
            sqlx::query("SELECT setval(pg_get_serial_sequence('deliveries','seq'),200)")
                .execute(&pool)
                .await
                .unwrap();
            let s = PostgresStore::connect(&test_url).await.unwrap();
            check_x!(&pool, &s);
            drop(s);
            pool.close().await;
        })
        .await;
    }
    async fn sql_suite(s: Arc<dyn RelayStore>) {
        assert!(s.lists_waiting_hold_keys());
        assert!(s.atomic_hold_release());
        assert!(s.atomic_judge_fingerprint());
        run_suite(s).await;
    }

    #[tokio::test]
    async fn sqlite_memory() {
        sql_suite(Arc::new(
            SqliteStore::connect("sqlite::memory:").await.unwrap(),
        ))
        .await;
    }
    async fn claimed_store(url: &str) -> (Arc<dyn RelayStore>, Machine, Endpoint) {
        let s = connect(url).await.unwrap();
        let a = "hub";
        s.create_account(Account {
            id: a.into(),
            handle: a.into(),
            created_at: 0,
        })
        .await
        .unwrap();
        let m = Machine {
            name: "desk".into(),
            token_id: "first".into(),
            actor_id: "m1".into(),
            user_id: "user".into(),
            binding: Some("initial".into()),
            kind: "client".into(),
            created_at: 10,
            last_seen: Some(10),
        };
        let e = Endpoint {
            id: "agent".into(),
            machine: m.name.clone(),
            handle: "agent".into(),
            kind: "agent".into(),
            token_hash: Some("first-claim".into()),
            last_seen: Some(10),
            created_at: 10,
            fields: r#"{"auth":"account","presence":"offline"}"#.into(),
        };
        s.hub_write(
            a,
            HubWrite {
                machines: vec![m.clone()],
                endpoints: vec![e.clone()],
                claim_members: vec![(e.id.clone(), m.actor_id.clone())],
                ..HubWrite::default()
            },
        )
        .await
        .unwrap();
        (s, m, e)
    }
    #[tokio::test]
    async fn postgres_startup_rechecks_claim_after_account_lock() {
        with_postgres(|url| async move {
            let (s, mut m, e) = claimed_store(&url).await;
            let a = "hub";
            let key = "obj_bound:desk";
            let previous = s.state(a, key).await.unwrap().unwrap();
            m.actor_id = "m2".into();
            m.token_id = "second".into();
            s.put_machine(a, m.clone()).await.unwrap();
            let current = s.state(a, key).await.unwrap().unwrap();
            assert_ne!(previous, current);
            s.put_state(a, key, Some(&previous)).await.unwrap();
            assert_eq!(s.claim_member(a, &e.id).await.unwrap(), Some("m1".into()));
            let mut mail = message("assignment");
            mail.envelope = r#"{"obj":{"item":"work"}}"#.into();
            s.store_message(a, mail, vec![], None).await.unwrap();
            drop(s);

            let pool = sqlx::PgPool::connect(&url).await.unwrap();
            let mut writer = pool.begin().await.unwrap();
            sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
                .bind(a)
                .execute(&mut *writer)
                .await
                .unwrap();
            sqlx::query("UPDATE hub_state SET payload=$1 WHERE account_id=$2 AND key=$3")
                .bind(&current)
                .bind(a)
                .bind(key)
                .execute(&mut *writer)
                .await
                .unwrap();
            sqlx::query("UPDATE endpoints SET claim_member=$1 WHERE account_id=$2 AND id=$3")
                .bind(&m.actor_id)
                .bind(a)
                .bind(&e.id)
                .execute(&mut *writer)
                .await
                .unwrap();

            // Queue the delivery after startup has seen the stale binding and blocked.
            let finish = async {
                let lock = loop {
                    if let Some(lock) = sqlx::query_scalar::<_, String>(
                        "SELECT locktype FROM pg_locks WHERE NOT granted
                         AND pg_backend_pid()=ANY(pg_blocking_pids(pid))",
                    )
                    .fetch_optional(&mut *writer)
                    .await
                    .unwrap()
                    {
                        break lock;
                    }
                    tokio::task::yield_now().await;
                };
                sqlx::query(
                    "INSERT INTO deliveries(account_id,message_id,endpoint,expires_at,state)
                     VALUES($1,'assignment',$2,1000,'{}')",
                )
                .bind(a)
                .bind(&e.id)
                .execute(&mut *writer)
                .await
                .unwrap();
                writer.commit().await.unwrap();
                lock
            };
            let (opened, lock) = tokio::time::timeout(std::time::Duration::from_secs(10), async {
                tokio::join!(PostgresStore::connect(&url), finish)
            })
            .await
            .expect("startup must wait for the writer and finish after commit");
            let s = opened.unwrap();
            assert_eq!(s.claim_member(a, &e.id).await.unwrap(), Some(m.actor_id));
            let kept = s.deliveries(a, &e.id, 0).await.unwrap();
            assert_eq!(kept.len(), 1);
            assert_eq!(kept[0].message_id, "assignment");
            assert!(s.events(a, EventLog::Audit, 0).await.unwrap().is_empty());
            assert_eq!(lock, "advisory");
            pool.close().await;

            // Without a concurrent renewal the same claim must be cleared.
            s.put_state(a, key, None).await.unwrap();
            drop(s);
            let s = PostgresStore::connect(&url).await.unwrap();
            assert_eq!(s.claim_member(a, &e.id).await.unwrap(), None);
            assert!(s.deliveries(a, &e.id, 0).await.unwrap().is_empty());
            let audit = s.events(a, EventLog::Audit, 0).await.unwrap();
            assert_eq!(audit.len(), 1);
            assert_eq!(audit[0].kind, "objectives_mail_dropped");
        })
        .await;
    }
    #[tokio::test]
    async fn first_upgrade_keeps_objectives_mail_on_unchanged_binding() {
        let file = std::env::temp_dir().join(format!("store-test-{}.db", rand::random::<u64>()));
        let url = format!("sqlite://{}", file.display());
        let (s, _, e) = claimed_store(&url).await;
        let a = "hub";
        for (tag, kind) in [("assigned", "status"), ("asked", "request")] {
            let mut mail = message(tag);
            mail.kind = kind.into();
            mail.thread = "obj:work".into();
            mail.to_addr = "hub/desk/agent".into();
            mail.envelope = serde_json::json!({"obj":{"item":"work","type":tag}}).to_string();
            let to = NewDelivery {
                endpoint: e.id.clone(),
                expires_at: mail.expires_at,
                state: "{}".into(),
            };
            s.store_message(a, mail, vec![to], None).await.unwrap();
        }
        let queued = s.deliveries(a, &e.id, 0).await.unwrap();
        assert_eq!(queued.len(), 2);
        drop(s);

        // Restore schema 0009 and remove the binding metadata absent from older stores.
        let pool = sqlx::SqlitePool::connect(&url).await.unwrap();
        for statement in [
            "ALTER TABLE endpoints DROP COLUMN claim_member",
            "DELETE FROM relay_migrations WHERE name='0010_claim_member'",
            "DELETE FROM hub_state WHERE account_id='hub' AND key IN
             ('obj_bound:desk','obj_binding:desk')",
        ] {
            sqlx::query(statement).execute(&pool).await.unwrap();
        }
        pool.close().await;

        let s = SqliteStore::connect(&url).await.unwrap();
        assert_eq!(s.claim_member(a, &e.id).await.unwrap(), None);
        assert_eq!(s.state(a, "obj_bound:desk").await.unwrap(), None);
        assert_eq!(s.state(a, "obj_binding:desk").await.unwrap(), None);
        assert_eq!(s.deliveries(a, &e.id, 0).await.unwrap(), queued);
        assert!(s.events(a, EventLog::Audit, 0).await.unwrap().is_empty());
        drop(s);
        let _ = tokio::fs::remove_file(file).await;
    }
    #[tokio::test]
    async fn stale_claim_after_downgrade_drops_only_objectives_mail() {
        let file = std::env::temp_dir().join(format!("store-test-{}.db", rand::random::<u64>()));
        let url = format!("sqlite://{}", file.display());
        let (s, mut m, mut e) = claimed_store(&url).await;
        let a = "hub";
        drop(s);
        let s = SqliteStore::connect(&url).await.unwrap();
        assert_eq!(s.claim_member(a, &e.id).await.unwrap(), Some("m1".into()));

        // The older writer changes bindings without recording holder changes.
        let pool = sqlx::SqlitePool::connect(&url).await.unwrap();
        let rebind = async |m: &Machine| {
            sqlx::query(
                "UPDATE machines SET token_id=$1,actor_id=$2,created_at=$3,last_seen=$3,payload=$4
                 WHERE account_id=$5 AND name=$6",
            )
            .bind(&m.token_id)
            .bind(&m.actor_id)
            .bind(m.created_at)
            .bind(serde_json::to_string(m).unwrap())
            .bind(a)
            .bind(&m.name)
            .execute(&pool)
            .await
            .unwrap();
        };
        rebind(&Machine {
            token_id: "second".into(),
            actor_id: "m2".into(),
            binding: Some("middle".into()),
            created_at: 50,
            last_seen: Some(50),
            ..m.clone()
        })
        .await;
        e.token_hash = Some("m2-claim".into());
        e.last_seen = Some(50);
        sqlx::query(
            "UPDATE endpoints SET token_hash=$1,last_seen=$2,payload=$3
             WHERE account_id=$4 AND id=$5",
        )
        .bind(e.token_hash.as_deref())
        .bind(e.last_seen)
        .bind(serde_json::to_string(&e).unwrap())
        .bind(a)
        .bind(&e.id)
        .execute(&pool)
        .await
        .unwrap();
        for id in ["assignment", "ordinary"] {
            let mut mail = message(id);
            if id == "assignment" {
                mail.envelope = r#"{"obj":{"item":"work"}}"#.into();
            }
            let to = NewDelivery {
                endpoint: e.id.clone(),
                expires_at: mail.expires_at,
                state: "{}".into(),
            };
            s.store_message(a, mail, vec![to], None).await.unwrap();
        }
        m.token_id = "returning".into();
        m.binding = Some("replacement".into());
        m.created_at = 150;
        m.last_seen = Some(150);
        rebind(&m).await;
        pool.close().await;
        assert_eq!(s.claim_member(a, &e.id).await.unwrap(), Some("m1".into()));
        assert_eq!(s.deliveries(a, &e.id, 0).await.unwrap().len(), 2);
        drop(s);

        let s = SqliteStore::connect(&url).await.unwrap();
        m.kind = "bridge".into();
        s.hub_write(
            a,
            HubWrite {
                machines: vec![m],
                adopt_claims: vec![(e.id.clone(), e.token_hash.take(), 200)],
                endpoints: vec![e.clone()],
                ..HubWrite::default()
            },
        )
        .await
        .unwrap();
        let kept = s.deliveries(a, &e.id, 0).await.unwrap();
        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0].message_id, "ordinary");
        assert_eq!(s.claim_member(a, &e.id).await.unwrap(), None);
        assert_eq!(
            s.state(a, "obj_binding:desk").await.unwrap().as_deref(),
            Some("150")
        );
        let audit = s.events(a, EventLog::Audit, 0).await.unwrap();
        assert_eq!(audit.len(), 1);
        assert_eq!(audit[0].kind, "objectives_mail_dropped");
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&audit[0].detail).unwrap(),
            serde_json::json!({"deliveries":1,"reason":"reclaim"})
        );
        drop(s);
        let _ = tokio::fs::remove_file(file).await;
    }
    #[tokio::test]
    async fn sqlite_file_reconnect() {
        let base = std::env::var("CARGO_TARGET_DIR")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|_| {
                std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target")
            });
        tokio::fs::create_dir_all(&base).await.unwrap();
        let file = base.join(format!("store-test-{}.db", rand::random::<u64>()));
        let url = format!("sqlite://{}", file.display());
        {
            let pool = sqlx::sqlite::SqlitePoolOptions::new()
                .max_connections(1)
                .connect_with(
                    sqlx::sqlite::SqliteConnectOptions::new()
                        .filename(&file)
                        .create_if_missing(true),
                )
                .await
                .unwrap();
            seed_legacy!(&pool, include_str!("../migrations/sqlite/0001_init.sql"));
            let s = Arc::new(SqliteStore::connect(&url).await.unwrap());
            check_upgrade!(&pool, s);
            sql_suite(s).await;
            pool.close().await;
        }
        let s = SqliteStore::connect(&url).await.unwrap();
        assert_eq!(s.account("alpha").await.unwrap().unwrap().id, "a");
        drop(s);
        let _ = tokio::fs::remove_file(file).await;
    }
    #[tokio::test]
    async fn postgres() {
        with_postgres(|test_url| async move {
            let pool = PgPoolOptions::new()
                .max_connections(1)
                .connect(&test_url)
                .await
                .unwrap();
            seed_legacy!(&pool, include_str!("../migrations/postgres/0001_init.sql"));
            let s = Arc::new(PostgresStore::connect(&test_url).await.unwrap());
            check_upgrade!(&pool, s);
            sql_suite(s).await;
            pool.close().await;
            let reconnected = PostgresStore::connect(&test_url).await.unwrap();
            assert_eq!(reconnected.account("alpha").await.unwrap().unwrap().id, "a");
        })
        .await;
    }
}
