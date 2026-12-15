//! Changes to rounds and the completion they authorize.
use super::facts::{ContributionChange, UNKNOWN_CONTROLLER, contribution_controller};
use super::*;
use crate::types::{ObjKind, ObjReviewDecision, ObjReviewDismissal};

fn stale() -> RelayError {
    refused("review_stale", "Refresh the review before retrying")
}

pub(in crate::engine) fn required() -> RelayError {
    refused("review_required", "An independent review is required")
}

fn send_back_patch(kind: ObjKind, states: &[ObjState]) -> Option<Params> {
    let (field, value) = if kind == ObjKind::Issue {
        let state = states
            .iter()
            .filter(|s| s.category == ObjCategory::Started && !s.needs_human)
            .min_by(|a, b| {
                (a.id != "in_progress")
                    .cmp(&(b.id != "in_progress"))
                    .then_with(|| a.position.total_cmp(&b.position))
                    .then_with(|| a.id.cmp(&b.id))
            })?;
        ("state", state.id.as_str())
    } else {
        ("status", "in_progress")
    };
    Some([(field.to_owned(), value.into())].into_iter().collect())
}

enum RequestRefusal {
    Reviewer,
    Requester,
    Contributor,
}

impl RequestRefusal {
    fn message(self) -> &'static str {
        match self {
            Self::Reviewer => "Reviewer is ineligible",
            Self::Requester => {
                "The requester could not be identified, so this request cannot be made."
            }
            Self::Contributor => {
                "A contributor to this item could not be identified, so it cannot be approved. Open a new item for this work."
            }
        }
    }

    fn notice(self) -> &'static str {
        match self {
            Self::Contributor => self.message(),
            Self::Reviewer | Self::Requester => "A reviewer must be named.",
        }
    }
}

enum Mutation<'a> {
    Request {
        reviewer: &'a str,
        version: i64,
        material: &'a str,
        latest: Option<&'a str>,
    },
    Decide {
        id: &'a str,
        decision: ObjReviewDecision,
    },
}

impl Objectives {
    pub(in crate::engine) async fn review_mutation(
        &self,
        write: &ReviewWrite,
        ctx: &mut Ctx,
        method: &str,
        p: &Params,
    ) -> Res<Value> {
        let request = method == "obj_review_request";
        let fields: &[&str] = if request {
            &[
                "reviewer",
                "if_version",
                "if_material",
                "if_review",
                "request_note",
            ]
        } else {
            &["review", "decision", "comment"]
        };
        if p.keys()
            .any(|k| k != "item" && !fields.contains(&k.as_str()))
        {
            return Err(invalid("unknown review parameter"));
        }
        let field = if request { "request_note" } else { "comment" };
        let note = p
            .get(field)
            .map(|v| self.review_text(v, field, 16384))
            .transpose()?;
        let name = |key: &str| {
            p.get(key)
                .and_then(Value::as_str)
                .filter(|s| !js_trim(s).is_empty())
        };
        let mutation = if request {
            let bad =
                || invalid("name one reviewer and supply if_version, if_material and if_review");
            Mutation::Request {
                reviewer: name("reviewer").ok_or_else(bad)?,
                version: p
                    .get("if_version")
                    .and_then(js_int)
                    .filter(|n| (-MAX_SAFE..=MAX_SAFE).contains(n))
                    .ok_or_else(bad)?,
                material: name("if_material")
                    .filter(|s| valid_material(s))
                    .ok_or_else(bad)?,
                latest: match p.get("if_review") {
                    Some(Value::Null) => None,
                    _ => Some(name("if_review").ok_or_else(bad)?),
                },
            }
        } else {
            let bad = || invalid("name a review and decide approved or changes_requested");
            let decision = name("decision")
                .and_then(|s| s.parse().ok())
                .ok_or_else(bad)?;
            if decision == ObjReviewDecision::ChangesRequested && note.is_none() {
                return Err(invalid("comment requires nonblank text"));
            }
            Mutation::Decide {
                id: name("review").ok_or_else(bad)?,
                decision,
            }
        };
        let Found {
            mut item,
            space,
            role,
        } = self
            .item(ctx, p.get("item").unwrap_or(&Value::Null), "item")
            .await?;
        self.review_actor(ctx).await?;
        if role == ObjRole::Guest {
            return Err(err(
                ErrorCode::ScopeRefused,
                "only members may write reviews",
            ));
        }
        let mut wake = None;
        let round = match mutation {
            Mutation::Request {
                reviewer,
                version,
                material,
                latest,
            } => {
                self.must_edit(ctx, role, &space, &item).await?;
                if version != item.version {
                    let mut detail = Map::new();
                    detail.insert("version".into(), item.version.into());
                    return Err(
                        err(ErrorCode::Conflict, "item version changed").with_detail(detail)
                    );
                }
                if !space.review.required()
                    || space.row.archived_at.is_some()
                    || item.archived_at.is_some()
                    || views::done(item.state_cat)
                {
                    return Err(invalid(
                        "review requires open work in a space with required review",
                    ));
                }
                let previous = self.latest_review(&item).await?;
                let digest = self.material(&item).await?;
                if previous.as_ref().map(|r| r.id.as_str()) != latest || digest != material {
                    return Err(stale());
                }
                let id = self.reviewer_input(ctx, reviewer).await?;
                Box::pin(self.request_review(
                    write,
                    ctx,
                    &space,
                    &mut item,
                    &id,
                    previous.as_ref(),
                    &digest,
                    note.as_deref(),
                ))
                .await?
                .map_err(|why| refused("review_ineligible", why.message()))?
            }
            Mutation::Decide { id, decision } => {
                let round = Box::pin(self.decide_review(
                    write,
                    ctx,
                    &space,
                    &item,
                    id,
                    decision,
                    note.as_deref(),
                ))
                .await?;
                if decision == ObjReviewDecision::ChangesRequested {
                    let mark = ctx.deliveries.len();
                    let sent = match send_back_patch(item.kind, &space.st) {
                        Some(set) => {
                            Box::pin(self.write_now(ctx, &space, role, &item, set, None, true))
                                .await?
                        }
                        None => item,
                    };
                    Self::withhold_since(ctx, &round.requested_by, &sent.id, mark);
                    let fresh = self.space_fresh(&space.row.id).await?;
                    wake = Some(Box::pin(self.review_wake(ctx, &fresh, &sent, &round.id)).await?);
                }
                round
            }
        };
        let principals = self
            .principal_map(vec![round.requested_by.clone(), round.reviewer.clone()])
            .await?;
        let mut out = json!({"review":round.view(), "principals":principals});
        if let Some(wake) = wake {
            out["wake"] = wake;
        }
        Ok(out)
    }

    #[allow(clippy::too_many_arguments)]
    async fn request_review(
        &self,
        write: &ReviewWrite,
        ctx: &mut Ctx,
        space: &Space,
        item: &mut ItemRow,
        reviewer: &str,
        previous: Option<&ReviewRow>,
        material: &str,
        note: Option<&str>,
    ) -> Res<Result<ReviewRow, RequestRefusal>> {
        if item.review_contributors.contains(UNKNOWN_CONTROLLER) {
            return Ok(Err(RequestRefusal::Contributor));
        }
        let requester = ctx.caller.principal.clone();
        let Some(requester_controller) =
            contribution_controller(self.review_facts()?, &requester).await?
        else {
            return Ok(Err(RequestRefusal::Requester));
        };
        let mut ids = self
            .add_contributors(item, ContributionChange::Request)
            .await?;
        ids.insert(requester_controller);
        let Some(controller) = self
            .eligible_controller(write, space, item, reviewer, &ids)
            .await?
        else {
            return Ok(Err(RequestRefusal::Reviewer));
        };
        if let Some(prior) = previous.filter(|r| r.outstanding()) {
            self.dismiss(write, ctx, space, item, prior, ObjReviewDismissal::Replaced)
                .await?;
        }
        self.save_contributors(write, item, ids).await?;
        let now = self.host.now();
        let id = new_id("rvw", now);
        let seq = self
            .review_change(
                ctx,
                space,
                item,
                None,
                events::RoundEvent {
                    id: &id,
                    reviewer,
                    requested_by: &requester,
                    state: ObjReviewState::Requested,
                    used_version: None,
                    dismissal: None,
                },
            )
            .await?;
        let generation = self.generation(space).await?;
        let row = sql::one(
            self.sql(),
            "INSERT INTO obj_reviews
             (id, space, item, requested_by, reviewer, reviewer_controller, version, material,
              generation, request_seq, requested_at, request_note, state)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, 'requested') RETURNING *",
            &sql_args![
                &id,
                &item.space,
                &item.id,
                &requester,
                reviewer,
                controller,
                item.version,
                material,
                generation,
                seq,
                now,
                note
            ],
        )
        .await?
        .ok_or_else(|| sql::storage("missing review request"))?;
        let round = ReviewRow::from_row(&row)?;
        self.sql
            .all(
                "INSERT INTO obj_review_items (item, latest_id) VALUES (?, ?)
             ON CONFLICT(item) DO UPDATE SET latest_id = excluded.latest_id",
                &sql_args![&item.id, &id],
            )
            .await?;
        Ok(Ok(round))
    }

    #[allow(clippy::too_many_arguments)]
    async fn decide_review(
        &self,
        write: &ReviewWrite,
        ctx: &mut Ctx,
        space: &Space,
        item: &ItemRow,
        id: &str,
        decision: ObjReviewDecision,
        note: Option<&str>,
    ) -> Res<ReviewRow> {
        let row = sql::one(
            self.sql(),
            "SELECT * FROM obj_reviews WHERE id = ? AND item = ?",
            &sql_args![id, &item.id],
        )
        .await?
        .ok_or_else(|| err(ErrorCode::NotFound, "no such review"))?;
        let prior = ReviewRow::from_row(&row)?;
        if ctx.caller.principal != prior.reviewer {
            return Err(err(
                ErrorCode::ScopeRefused,
                "only the named reviewer can decide",
            ));
        }
        if prior.state != ObjReviewState::Requested
            || self.latest_review(item).await?.as_ref() != Some(&prior)
            || self
                .dismissal(write, space, item, &prior, true)
                .await?
                .is_some()
        {
            return Err(stale());
        }
        let row = sql::one(
            self.sql(),
            "UPDATE obj_reviews SET state = ?, decision = ?, decided_at = ?, comment = ?
             WHERE id = ? AND state = 'requested' RETURNING *",
            &sql_args![
                decision.as_str(),
                decision.as_str(),
                self.host.now(),
                note,
                id
            ],
        )
        .await?
        .ok_or_else(stale)?;
        let round = ReviewRow::from_row(&row)?;
        self.review_change(ctx, space, item, Some(&prior), (&round).into())
            .await?;
        Ok(round)
    }

    async fn approval(
        &self,
        write: &ReviewWrite,
        space: &Space,
        item: &ItemRow,
    ) -> Res<Option<ReviewRow>> {
        let Some(round) = self.latest_review(item).await? else {
            return Ok(None);
        };
        if round.state != ObjReviewState::Approved
            || !round.outstanding()
            || self
                .dismissal(write, space, item, &round, true)
                .await?
                .is_some()
        {
            return Ok(None);
        }
        Ok(Some(round))
    }

    pub(in crate::engine) async fn require_approval(
        &self,
        write: &ReviewWrite,
        before: &ItemRow,
        state_only: bool,
    ) -> Res<String> {
        if !state_only {
            return Err(invalid("complete with only state or status"));
        }
        let item = self.item_fresh(&before.id).await?;
        let space = self.space_fresh(&item.space).await?;
        if item.version != before.version
            || views::done(item.state_cat)
            || item.archived_at.is_some()
            || space.row.archived_at.is_some()
            || !space.review.required()
        {
            return Err(required());
        }
        self.approval(write, &space, &item)
            .await?
            .map(|r| r.id)
            .ok_or_else(required)
    }

    pub(in crate::engine) async fn consume_approval(
        &self,
        write: &ReviewWrite,
        ctx: &mut Ctx,
        after: &ItemRow,
        approved: &str,
    ) -> Res<()> {
        let lost = || err(ErrorCode::Unavailable, "approval changed during completion");
        let item = self.item_fresh(&after.id).await?;
        let space = self.space_fresh(&item.space).await?;
        if item.version != after.version
            || item.state_cat != ObjCategory::Completed
            || item.archived_at.is_some()
            || !space.review.required()
        {
            return Err(lost());
        }
        let prior = self
            .approval(write, &space, &item)
            .await?
            .filter(|round| round.id == approved)
            .ok_or_else(lost)?;
        let row = sql::one(
            self.sql(),
            "UPDATE obj_reviews SET used_version = ?
             WHERE id = ? AND state = 'approved' AND used_version IS NULL
             AND id = (SELECT latest_id FROM obj_review_items WHERE item = ?) RETURNING *",
            &sql_args![item.version, approved, &item.id],
        )
        .await?
        .ok_or_else(lost)?;
        let used = ReviewRow::from_row(&row)?;
        if used.id != approved || used.used_version != Some(item.version) {
            return Err(lost());
        }
        self.review_change(ctx, &space, &item, Some(&prior), (&used).into())
            .await?;
        Ok(())
    }

    pub(in crate::engine) async fn child_added(
        &self,
        ctx: &mut Ctx,
        space: &Space,
        parent: &str,
    ) -> Res<()> {
        let write = space
            .review
            .required()
            .then(|| self.review_write(ctx))
            .transpose()?;
        if write.is_some() {
            protect_completed(&space.review, &self.item_fresh(parent).await?, true)?;
        }
        let row = sql::one(
            self.sql(),
            "UPDATE obj_items SET child_epoch = child_epoch + 1 WHERE id = ? RETURNING *",
            &sql_args![parent],
        )
        .await?
        .ok_or_else(|| sql::storage("missing parent"))?;
        if let Some(write) = write {
            self.reconcile_item(&write, ctx, space, &ItemRow::from_row(&row)?)
                .await?;
        }
        Ok(())
    }
}

pub(in crate::engine) struct BatchStep {
    pub method: String,
    pub params: Params,
    pub index: usize,
    pub replay: bool,
    pub events: std::ops::Range<usize>,
}

pub(in crate::engine) struct Handback {
    item: String,
    from: String,
    comment: usize,
    client_id: Option<String>,
}

pub(in crate::engine) fn match_handback(
    events: &[ObjEmitted],
    previous: &[BatchStep],
    release: &BatchStep,
    results: &[Value],
) -> Option<Handback> {
    use crate::types::ObjEventType;
    if release.replay
        || release.method != "obj_release"
        || release
            .params
            .get("to")
            .is_some_and(|v| !v.is_null() && v != "parent")
    {
        return None;
    }
    let (movement, earlier) = previous.split_last()?;
    let moved = &results[movement.index];
    if movement.replay
        || movement.method != "obj_update"
        || moved["kind"] != "issue"
        || !moved["archived_at"].is_null()
    {
        return None;
    }
    let item = moved["id"].as_str()?;
    let agent = moved["agent"].as_str()?;
    let change = |op: &BatchStep, kind: ObjEventType, key: &str| {
        events[op.events.clone()]
            .iter()
            .find(|e| e.item.as_deref() == Some(item) && e.event.kind == kind)?
            .event
            .changes
            .as_ref()?
            .get(key)
    };
    let assignment = change(release, ObjEventType::Assigned, "agent")?;
    let state = change(movement, ObjEventType::State, "state")?;
    if assignment.from != agent
        || assignment.to == assignment.from
        || state.to != "in_review"
        || state.from == state.to
    {
        return None;
    }
    for op in earlier.iter().rev() {
        let result = &results[op.index];
        if op.method != "obj_put" || result["item"] != item {
            return None;
        }
        let kind = op.params.get("type")?.as_str()?;
        if kind == "link" && op.params.get("archived") != Some(&Value::Bool(true)) {
            continue;
        }
        if op.replay
            || kind != "comment"
            || op.params.get("kind")?.as_str()? != "handback"
            || !events[op.events.clone()].iter().any(|e| {
                e.event.kind == ObjEventType::Commented
                    && e.item.as_deref() == Some(item)
                    && e.event
                        .record
                        .as_ref()
                        .is_some_and(|r| result["id"].as_str() == Some(r.id.as_str()))
            })
        {
            return None;
        }
        return Some(Handback {
            item: item.to_owned(),
            from: state.from.as_str()?.to_owned(),
            comment: op.index,
            client_id: op
                .params
                .get("client_id")
                .and_then(Value::as_str)
                .map(str::to_owned),
        });
    }
    None
}

fn handback_reviewer<'a>(space: &'a Space, from: &str) -> Option<&'a str> {
    let ObjReviewPolicy::Required {
        default_reviewer, ..
    } = &space.review
    else {
        return None;
    };
    if space.row.archived_at.is_some()
        || space
            .st
            .iter()
            .any(|s| (s.id == from || s.id == "in_review") && views::done(s.category))
    {
        return None;
    }
    default_reviewer.as_deref()
}

fn handback_notice(body: &str, notice: &str) -> String {
    let mut end = body.len().min(BODY_BYTES - 2 - notice.len());
    while !body.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}\n\n{notice}", &body[..end])
}

impl Objectives {
    pub(in crate::engine) async fn review_handback(
        &self,
        write: &ReviewWrite,
        ctx: &mut Ctx,
        handback: Handback,
        results: &mut [Value],
    ) -> Res<()> {
        let Found {
            mut item, space, ..
        } = self.item(ctx, &Value::from(handback.item), "item").await?;
        let Some(reviewer) = handback_reviewer(&space, &handback.from) else {
            return Ok(());
        };
        if item.kind != ObjKind::Issue
            || item.state.as_deref() != Some("in_review")
            || item.archived_at.is_some()
            || views::done(item.state_cat)
        {
            return Ok(());
        }
        let caller = &ctx.caller.principal;
        let refusal = if caller != "system"
            && self
                .review_facts()?
                .principal_facts(caller)
                .await
                .map_err(lookup_error)?
                .is_some_and(|p| !p.retired && p.view.kind != ObjPrincipalKind::System)
        {
            let previous = self.latest_review(&item).await?;
            let material = self.material(&item).await?;
            match self
                .request_review(
                    write,
                    ctx,
                    &space,
                    &mut item,
                    reviewer,
                    previous.as_ref(),
                    &material,
                    None,
                )
                .await?
            {
                Ok(_) => return Ok(()),
                Err(why) => why,
            }
        } else {
            RequestRefusal::Reviewer
        };
        let comment = &mut results[handback.comment];
        let body = handback_notice(
            comment["body"]
                .as_str()
                .ok_or_else(|| sql::storage("missing handback body"))?,
            refusal.notice(),
        );
        let id = comment["id"]
            .as_str()
            .ok_or_else(|| sql::storage("missing handback comment"))?;
        sql::one(
            self.sql(),
            "UPDATE obj_comments SET body = ? WHERE id = ? AND item = ? RETURNING id",
            &sql_args![&body, id, &item.id],
        )
        .await?
        .ok_or_else(|| sql::storage("missing handback comment"))?;
        comment["body"] = body.into();
        if let Some(key) = handback.client_id {
            self.repair_result(&ctx.caller.principal, &key, comment)
                .await?;
        }
        Ok(())
    }

    pub(in crate::engine) async fn repair_result(
        &self,
        caller: &str,
        key: &str,
        result: &Value,
    ) -> Res<()> {
        sql::one(
            self.sql(),
            "UPDATE obj_idem SET result = ? WHERE caller = ? AND client_id = ? RETURNING client_id",
            &sql_args![result.to_string(), caller, key],
        )
        .await?
        .ok_or_else(|| sql::storage("missing replay result"))?;
        Ok(())
    }
}
