use async_trait::async_trait;
use scp_core::protocol::{ErrorCode, RelayError};
use scp_objectives::{
    ObjTransport, ObjectivesClient,
    client::*,
    types::{
        ObjAccess, ObjCategory, ObjDecisionReason, ObjEventType, ObjExternal, ObjFilter, ObjKind,
        ObjOp, ObjRecordType, ObjSort, ObjSortDir,
    },
};
use serde_json::{Map, Value, json};
use std::sync::Mutex;

/// Answers each method with what the TS engine answered it (fixtures/views.json), and records the calls.
struct Fixture {
    views: Value,
    answer: Mutex<Option<String>>,
    calls: Mutex<Vec<(String, Value)>>,
}

impl Fixture {
    fn new() -> Self {
        Self {
            views: serde_json::from_str(include_str!("fixtures/views.json")).unwrap(),
            answer: Mutex::new(None),
            calls: Mutex::new(Vec::new()),
        }
    }
    fn answering(&self, key: &str) -> &Self {
        *self.answer.lock().unwrap() = Some(key.to_owned());
        self
    }
    fn last(&self) -> (String, Value) {
        self.calls.lock().unwrap().last().cloned().unwrap()
    }
}

#[async_trait]
impl ObjTransport for Fixture {
    async fn call(&self, method: &str, params: Map<String, Value>) -> Result<Value, RelayError> {
        self.calls
            .lock()
            .unwrap()
            .push((method.to_owned(), Value::Object(params)));
        let key = self
            .answer
            .lock()
            .unwrap()
            .take()
            .unwrap_or_else(|| method.to_owned());
        match key.as_str() {
            "obj_watch" => Ok(json!({"watching": ["local/scp"]})),
            "obj_wake" => Ok(json!({"outcome": "waking", "target": "ep_lane"})),
            "obj_ask" => Ok(
                json!({"ask": {"id": "cmt_1"}, "message": "msg_1", "answer": null, "pending": true}),
            ),
            "obj_chat_send" => Ok(json!({"id": "msg_2", "seq": 3})),
            "obj_chat_messages" => Ok(
                json!({"messages": [{"seq": 1, "from": "chat", "by": "ep_chat", "text": "hi", "at": "2026-12-09T12:00:00.000Z"}], "next": 2, "state": "running"}),
            ),
            "obj_chats" => Ok(json!({"chats": [{"id": "cht_1"}]})),
            "removed_links" => Ok(json!({
                "records": [{"id": "lnk_1", "removed_at": "2026-12-09T12:00:01.000Z", "external": {}}],
                "cursor": null,
                "principals": {},
                "removed": true
            })),
            "older_links" => Ok(json!({"records": [], "cursor": null, "principals": {}})),
            "obj_chat_start" | "obj_chat_end" => Ok(json!({"id": "cht_1", "state": "starting"})),
            key => self
                .views
                .get(key)
                .cloned()
                .ok_or_else(|| RelayError::new(ErrorCode::NotFound, key.to_owned())),
        }
    }
}

#[tokio::test]
async fn every_method_decodes_the_reference_engine_answers() {
    let c = ObjectivesClient::new(Fixture::new());
    let f = c.transport();

    let space = c
        .space_create(&SpaceCreate {
            access: Some(ObjAccess::Private),
            ..SpaceCreate::new("scp", "SCP")
        })
        .await
        .unwrap();
    assert_eq!(
        (space.address.as_str(), space.key.as_str()),
        ("local/scp", "SCP")
    );
    assert!(space.cycles.is_some() && space.current_cycle.is_some());
    assert_eq!(
        f.last().1,
        json!({"slug": "scp", "key": "SCP", "access": "private"})
    );

    let mut create = ObjItemCreate::new(ObjKind::Issue, "Port the engine");
    create.fields.priority = Some(ObjPriority::Name(ObjPriorityName::High));
    create.fields.estimate = Some(Some(3.0));
    create.fields.due = Some(None);
    create.fields.external = Some(std::collections::BTreeMap::from([(
        "tracker".to_owned(),
        Some(ObjExternal {
            id: "T-9".into(),
            url: Some("https://tracker.example/T-9".into()),
            synced_version: None,
            synced_at: Some("2026-12-09T12:00:00Z".into()),
        }),
    )]));
    create.space = Some("local/scp".into());
    let item = c.create(&create).await.unwrap();
    assert_eq!(
        (item.short_id.as_str(), item.priority, item.state_category),
        ("SCP-3", 2, ObjCategory::Backlog)
    );
    assert_eq!(
        item.external["tracker"].synced_at.as_deref(),
        Some("2026-12-09T12:00:00.000Z")
    );
    assert_eq!(
        f.last().1,
        json!({"kind": "issue", "title": "Port the engine", "priority": "high", "estimate": 3.0, "due": null, "external": {"tracker": {"id": "T-9", "url": "https://tracker.example/T-9", "synced_at": "2026-12-09T12:00:00Z"}}, "space": "local/scp"})
    );

    let set = ObjItemFields {
        state: Some("in_progress".into()),
        agent: Some(None),
        ..Default::default()
    };
    let updated = c.update(&item.id, &set, Some(1), Some("k1")).await.unwrap();
    assert_eq!(updated.state.as_deref(), Some("in_progress"));
    assert_eq!(
        f.last(),
        (
            "obj_update".into(),
            json!({"item": item.id, "set": {"state": "in_progress", "agent": null}, "if_version": 1, "client_id": "k1"})
        )
    );

    let got = c
        .get("SCP-3", &[ObjInclude::Comments, ObjInclude::Events])
        .await
        .unwrap();
    assert_eq!(got.item.body.as_deref(), Some(""));
    assert!(got.principals.contains_key("ep_lane"));
    assert!(got.item.extra.contains_key("comments") && got.item.extra.contains_key("events"));
    assert!(!got.item.extra.contains_key("principals"));
    assert_eq!(
        f.last().1,
        json!({"item": "SCP-3", "include": ["comments", "events"]})
    );
    c.get("SCP-3", &[]).await.unwrap();
    assert_eq!(f.last().1, json!({"item": "SCP-3"}));
    f.answering("obj_get_project");
    let project = c.get("SCP-1", &[]).await.unwrap();
    assert!(project.item.rollup.is_some() && project.item.initiatives.is_some());
    f.answering("obj_get_initiative");
    let initiative = c.get("SCP-2", &[]).await.unwrap();
    assert!(initiative.item.projects.is_some());

    let query = ObjItemsQuery {
        space: Some("local/scp".into()),
        filter: Some(Some(ObjFilterInput::Tree(ObjFilter::And {
            and: vec![ObjFilter::Cond(scp_objectives::ObjCond {
                field: "state".into(),
                op: ObjOp::In,
                value: Some(json!(["todo"])),
            })],
        }))),
        sort: Some(vec![ObjSort {
            field: "priority".into(),
            dir: ObjSortDir::Asc,
        }]),
        cursor: Some(None),
        count: Some(true),
        ..Default::default()
    };
    let page = c.items(&query).await.unwrap();
    assert!(page.total.is_some() && !page.items.is_empty());
    assert_eq!(
        f.last().1,
        json!({"space": "local/scp", "filter": {"and": [{"field": "state", "op": "in", "value": ["todo"]}]}, "sort": [{"field": "priority", "dir": "asc"}], "cursor": null, "count": true})
    );
    f.answering("obj_items_decisions");
    let decisions = c
        .items(&ObjItemsQuery {
            view: Some("decisions".into()),
            filter: Some(Some(ObjFilterInput::Text("agent:me".into()))),
            ..Default::default()
        })
        .await
        .unwrap();
    assert!(decisions.items.iter().all(|i| i.decision_reason.is_some()));
    assert_eq!(
        f.last().1,
        json!({"view": "decisions", "filter": "agent:me"})
    );

    let spaces = c.spaces(&SpacesQuery::default()).await.unwrap();
    assert_eq!(spaces.spaces.len(), 1);
    assert_eq!(
        c.space_member(&SpaceMember {
            space: "local/scp".into(),
            principal: "ep_lane".into(),
            role: None,
            tree: None,
            remove: None
        })
        .await
        .unwrap()
        .slug,
        "scp"
    );
    f.answering("obj_space_create");
    c.space_update(
        "local/scp",
        &SpaceSet {
            cycles: Some(None),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(
        f.last(),
        (
            "obj_space_update".into(),
            json!({"space": "local/scp", "set": {"cycles": null}})
        )
    );

    f.answering("states");
    assert!(
        c.states("local/scp")
            .await
            .unwrap()
            .records
            .iter()
            .any(|s| s.needs_human)
    );
    assert_eq!(f.last().1, json!({"type": "state", "space": "local/scp"}));
    f.answering("labels");
    assert_eq!(c.labels("local/scp").await.unwrap().records[0].name, "rust");
    f.answering("cycles");
    assert!(!c.cycles("local/scp").await.unwrap().records.is_empty());
    f.answering("comment");
    let rec = c
        .records::<Value>(
            ObjRecordType::Comment,
            &RecordContainer {
                space: Some(None),
                item: None,
            },
            &Page {
                cursor: Some(None),
                limit: Some(5),
                removed: false,
            },
        )
        .await;
    assert!(rec.is_err());
    assert_eq!(
        f.last().1,
        json!({"type": "comment", "space": null, "cursor": null, "limit": 5})
    );

    let on_item = RecordContainer {
        space: None,
        item: Some(item.id.clone()),
    };
    let with_removed = Page {
        removed: true,
        ..Page::default()
    };
    f.answering("removed_links");
    let links = c
        .records::<Value>(ObjRecordType::Link, &on_item, &with_removed)
        .await
        .unwrap();
    assert!(links.removed);
    assert_eq!(links.records[0]["removed_at"], "2026-12-09T12:00:01.000Z");
    assert_eq!(
        f.last().1,
        json!({"type": "link", "item": item.id, "removed": true})
    );
    f.answering("older_links");
    let older = c
        .records::<Value>(ObjRecordType::Link, &on_item, &with_removed)
        .await
        .unwrap();
    assert!(!older.removed);
    assert_eq!(
        serde_json::to_value(&older).unwrap(),
        json!({"records": [], "cursor": null, "principals": {}})
    );

    f.answering("comment");
    let comment = c
        .comment(
            &item.id,
            "Which store first?",
            Some(ObjCommentKind::Question),
            None,
        )
        .await
        .unwrap();
    assert_eq!(comment["kind"], "question");
    assert_eq!(
        f.last(),
        (
            "obj_put".into(),
            json!({"type": "comment", "item": item.id, "body": "Which store first?", "kind": "question"})
        )
    );
    f.answering("relation");
    c.relate(&item.id, ObjRelateType::BlockedBy, "SCP-4")
        .await
        .unwrap();
    assert_eq!(
        f.last().1,
        json!({"type": "relation", "item": item.id, "relation": "blocked_by", "to": "SCP-4"})
    );
    f.answering("link");
    c.link(
        &item.id,
        "https://github.com/scphq/scp/pull/1",
        &LinkFields {
            signal: Some(ObjLinkSignal::CheckFailed),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(
        f.last().1,
        json!({"type": "link", "item": item.id, "url": "https://github.com/scphq/scp/pull/1", "signal": "check_failed"})
    );
    f.answering("obj_rm");
    assert!(
        c.rm(ObjRecordType::Link, "lnk_1", None, None)
            .await
            .unwrap()
            .removed
    );

    let events = c
        .events(
            "local/scp",
            &EventsQuery {
                after: Some(3),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert!(events.events.iter().any(|e| e.kind == ObjEventType::Linked));
    assert_eq!(f.last().1, json!({"space": "local/scp", "after": 3}));
    let inbox = c
        .inbox(&InboxQuery {
            unread: Some(true),
            ..Default::default()
        })
        .await
        .unwrap();
    assert!(!inbox.notifications.is_empty());
    c.inbox_mark(&InboxMark {
        all: Some(true),
        before: Some(InboxBefore::Seq(9)),
        snooze_until: Some(None),
        ..Default::default()
    })
    .await
    .unwrap();
    assert_eq!(
        f.last().1,
        json!({"all": true, "before": 9, "snooze_until": null})
    );

    let ctx = c.context(&item.id, Some(5), None).await.unwrap();
    assert_eq!(ctx.reason, Some(ObjDecisionReason::Blocked));
    assert_eq!(ctx.question.as_ref().unwrap().text, "Which store first?");
    assert!(!ctx.activity.is_empty());
    assert_eq!(f.last().1, json!({"item": item.id, "events": 5}));

    assert_eq!(
        c.claim("SCP-4", false, true)
            .await
            .unwrap()
            .agent
            .as_deref(),
        Some("ep_lane")
    );
    assert_eq!(f.last().1, json!({"item": "SCP-4", "steal": true}));
    assert!(
        c.subscribe(&SubscribeTarget::Item(item.id.clone()), true)
            .await
            .unwrap()
            .subscribed
    );
    c.release("ep_lane", Some("none")).await.unwrap();
    assert_eq!(f.last().1, json!({"agent": "ep_lane", "to": "none"}));
    c.release("ep_lane", None).await.unwrap();
    assert_eq!(f.last().1, json!({"agent": "ep_lane"}));
    let ops = [BatchOp {
        method: "obj_update".into(),
        params: Map::new(),
    }];
    assert_eq!(c.batch(&ops, Some("b1")).await.unwrap().results.len(), 1);
    assert_eq!(
        f.last().1,
        json!({"ops": [{"method": "obj_update", "params": {}}], "client_id": "b1"})
    );

    assert_eq!(
        c.watch(None, false).await.unwrap().watching,
        vec!["local/scp"]
    );
    assert_eq!(f.last().1, json!({}));
    assert_eq!(
        c.wake(
            "SCP-3",
            &WakeOptions {
                fresh: true,
                ..Default::default()
            }
        )
        .await
        .unwrap()
        .outcome,
        ObjWakeOutcome::Waking
    );
    assert_eq!(f.last().1, json!({"item": "SCP-3", "fresh": true}));
    assert!(c.ask("SCP-3", "status?", Some(0)).await.unwrap().pending);
    assert_eq!(f.last().1, json!({"item": "SCP-3", "text": "status?"}));
    c.chat_start(
        "SCP-3",
        &ChatStart {
            mode: Some(ObjChatMode::Fork),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(f.last().1, json!({"item": "SCP-3", "mode": "fork"}));
    assert_eq!(c.chat_send("cht_1", "hi").await.unwrap().seq, 3);
    assert_eq!(
        c.chat_messages(
            "cht_1",
            &ChatMessagesQuery {
                after: Some(0),
                wait_s: Some(5)
            }
        )
        .await
        .unwrap()
        .next,
        2
    );
    c.chat_end(
        "cht_1",
        Some(&ChatPost {
            kind: ObjChatPostKind::Decision,
            text: "ship it".into(),
        }),
    )
    .await
    .unwrap();
    assert_eq!(
        f.last().1,
        json!({"chat": "cht_1", "post": {"kind": "decision", "text": "ship it"}})
    );
    assert_eq!(c.chats("SCP-3").await.unwrap().chats.len(), 1);
}

#[tokio::test]
async fn review_wire_options() {
    use scp_objectives::{
        ObjReviewDecision, ObjReviewMode, ObjReviewPolicy, ObjReviewState, ObjReviewerClass,
        ObjSpaceSettingsPatch,
    };

    let material = "a".repeat(64);
    let mut f = Fixture::new();
    let mut round = json!({
        "id":"rvw_1", "item":"itm_1", "requested_by":"ep_editor", "reviewer":"ep_peer",
        "version":4, "material":material, "generation":1, "request_seq":9,
        "requested_at":"2026-12-09T12:00:00.000Z", "request_note":null, "state":"requested",
        "decided_at":null, "decision":null, "comment":null, "dismissed_at":null,
        "dismissal":null, "used_version":null
    });
    f.views["obj_review_request"] = json!({"review":round, "principals":{}});
    round["state"] = json!("changes_requested");
    round["decision"] = json!("changes_requested");
    round["decided_at"] = json!("2026-12-09T12:01:00.000Z");
    round["comment"] = json!("Revise");
    f.views["obj_review_decide"] = json!({
        "review":round, "principals":{}, "wake":{"target":null, "outcome":"skipped"}
    });
    f.views["obj_reviews"] = json!({
        "reviews":[round], "cursor":null, "principals":{}, "version":5,
        "material":material, "latest_id":"rvw_1"
    });
    f.views["obj_get"]["review"] = json!({"mode":"required","material":material,"latest":null});
    f.views["obj_context"]["reason"] = json!("peer_review");
    f.views["obj_space_update"] = f.views["obj_space_create"].clone();
    let c = ObjectivesClient::new(f);
    let f = c.transport();

    c.get("itm_1", &[]).await.unwrap();
    assert_eq!(f.last().1, json!({"item":"itm_1"}));
    c.context("itm_1", None, None).await.unwrap();
    assert_eq!(f.last().1, json!({"item":"itm_1"}));
    c.space_update("local/scp", &SpaceSet::default())
        .await
        .unwrap();
    assert_eq!(f.last().1, json!({"space":"local/scp","set":{}}));
    assert_eq!(json!(SpacesQuery::default()), json!({}));
    assert_eq!(json!(ObjItemsQuery::default()), json!({}));

    c.spaces(&SpacesQuery {
        reviews: Some(true),
        ..Default::default()
    })
    .await
    .unwrap();
    assert_eq!(f.last().1, json!({"reviews":true}));
    c.items(&ObjItemsQuery {
        view: Some("decisions".into()),
        reviews: Some(false),
        ..Default::default()
    })
    .await
    .unwrap();
    assert_eq!(f.last().1, json!({"view":"decisions","reviews":false}));
    let got = c
        .get_with_options(
            "itm_1",
            &[ObjInclude::Children],
            &GetOptions {
                reviews: Some(true),
            },
        )
        .await
        .unwrap();
    assert_eq!(got.item.review.unwrap().mode, ObjReviewMode::Required);
    assert_eq!(
        f.last().1,
        json!({"item":"itm_1","include":["children"],"reviews":true})
    );
    let ctx = c
        .context_with_options(
            "itm_1",
            &ContextOptions {
                events: Some(5),
                related: Some(2),
                reviews: Some(true),
            },
        )
        .await
        .unwrap();
    assert_eq!(ctx.reason, Some(ObjDecisionReason::PeerReview));
    assert_eq!(
        f.last().1,
        json!({"item":"itm_1","events":5,"related":2,"reviews":true})
    );
    let set = SpaceSet {
        settings: Some(ObjSpaceSettingsPatch {
            review: Some(ObjReviewPolicy::Required {
                reviewer: ObjReviewerClass::Human,
                default_reviewer: None,
            }),
            ..Default::default()
        }),
        ..Default::default()
    };
    c.space_update_with_options(
        "local/scp",
        &set,
        &SpaceUpdateOptions {
            reason: Some("Require review".into()),
            client_id: Some("policy".into()),
        },
    )
    .await
    .unwrap();
    assert_eq!(
        f.last().1,
        json!({"space":"local/scp", "set":{"settings":{"review":{"mode":"required","reviewer":"human"}}},
               "reason":"Require review", "client_id":"policy"})
    );

    let request = ReviewRequestOptions {
        if_version: 4,
        if_material: material.clone(),
        if_review: None,
        request_note: None,
        client_id: Some("request".into()),
    };
    let requested = c
        .review_request("itm_1", "ep_peer", &request)
        .await
        .unwrap();
    assert_eq!(requested.review.state, ObjReviewState::Requested);
    assert_eq!(
        f.last().1,
        json!({"item":"itm_1","reviewer":"ep_peer","if_version":4,"if_material":material,
               "if_review":null,"client_id":"request"})
    );
    let decided = c
        .review_decide(
            "itm_1",
            &requested.review.id,
            ObjReviewDecision::ChangesRequested,
            &ReviewDecideOptions {
                comment: Some("Revise".into()),
                client_id: Some("verdict".into()),
            },
        )
        .await
        .unwrap();
    assert_eq!(
        f.last().1,
        json!({"item":"itm_1","review":"rvw_1","decision":"changes_requested",
               "comment":"Revise","client_id":"verdict"})
    );
    let wake = decided.wake.unwrap();
    assert_eq!(wake.outcome, ObjReviewWakeOutcome::Skipped);
    assert_eq!(wake.target, None);
    let page = c
        .reviews(
            "itm_1",
            &ReviewsQuery {
                cursor: Some(Some("next".into())),
                limit: Some(1),
            },
        )
        .await
        .unwrap();
    assert_eq!(
        f.last().1,
        json!({"item":"itm_1","cursor":"next","limit":1})
    );
    assert_eq!(page.reviews, [decided.review]);
    assert_eq!(page.version, 5);
    assert_eq!(page.material, material);
    assert_eq!(page.latest_id.as_deref(), Some("rvw_1"));
    let replacement = ReviewRequestOptions {
        if_version: page.version,
        if_material: page.material,
        if_review: page.latest_id,
        request_note: Some("Ready".into()),
        client_id: None,
    };
    c.review_request("itm_1", "ep_peer", &replacement)
        .await
        .unwrap();
    assert_eq!(
        f.last().1,
        json!({"item":"itm_1","reviewer":"ep_peer","if_version":5,"if_material":material,
               "if_review":"rvw_1","request_note":"Ready"})
    );
}

#[test]
fn review_refusal_reasons() {
    for (reason, expected) in [
        ("review_required", ObjReviewRefusal::Required),
        ("review_ineligible", ObjReviewRefusal::Ineligible),
        ("review_stale", ObjReviewRefusal::Stale),
        ("close_first", ObjReviewRefusal::CloseFirst),
        ("reopen_first", ObjReviewRefusal::ReopenFirst),
    ] {
        let detail = json!({"reason":reason, "op":1});
        let error = RelayError::new(ErrorCode::ScopeRefused, "refused")
            .with_detail(detail.as_object().unwrap().clone());
        assert_eq!(ObjReviewRefusal::from_error(&error), Some(expected));
        assert_eq!(error.detail.as_ref(), detail.as_object());
    }
}

#[tokio::test]
async fn a_shape_the_types_cannot_read_is_unavailable_and_raw_calls_pass_it_through() {
    struct Odd;
    #[async_trait]
    impl ObjTransport for Odd {
        async fn call(&self, _: &str, _: Map<String, Value>) -> Result<Value, RelayError> {
            Ok(json!({"items": "nope"}))
        }
    }
    let c = ObjectivesClient::new(Box::new(Odd) as Box<dyn ObjTransport>);
    assert_eq!(
        c.items(&ObjItemsQuery::default()).await.unwrap_err().code,
        ErrorCode::Unavailable
    );
    assert_eq!(
        c.call_raw("obj_items", Map::new()).await.unwrap(),
        json!({"items": "nope"})
    );
}
