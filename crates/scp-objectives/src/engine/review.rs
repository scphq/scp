//! Independent review policy, material and round history.
pub(in crate::engine) mod facts;
pub(in crate::engine) mod write;

use super::*;
use crate::types::{
    ObjCategory, ObjFilter, ObjOp, ObjReviewPolicy, ObjReviewState, ObjSpaceSettings, ObjState,
};
use sha2::{Digest, Sha256};
use std::collections::HashMap;

pub(in crate::engine) const MAX_SAFE: i64 = 9_007_199_254_740_991;

pub(in crate::engine) fn refused(reason: &str, message: &str) -> RelayError {
    let mut detail = Map::new();
    detail.insert("reason".into(), reason.into());
    err(ErrorCode::ScopeRefused, message).with_detail(detail)
}

pub(in crate::engine) fn parse_policy(value: &Value) -> Res<ObjReviewPolicy> {
    let p = value
        .as_object()
        .ok_or_else(|| invalid("review is a policy object"))?;
    if p.get("mode").and_then(Value::as_str) == Some("none") && p.len() == 1 {
        return Ok(ObjReviewPolicy::None);
    }
    if p.get("mode").and_then(Value::as_str) != Some("required")
        || p.keys()
            .any(|k| !matches!(k.as_str(), "mode" | "reviewer" | "default_reviewer"))
    {
        return Err(invalid("review requires a mode and only its policy fields"));
    }
    let reviewer = p
        .get("reviewer")
        .and_then(Value::as_str)
        .and_then(|s| s.parse().ok())
        .ok_or_else(|| invalid("reviewer is human, orchestrator or either"))?;
    let default_reviewer = p
        .get("default_reviewer")
        .map(|v| {
            v.as_str()
                .map(js_trim)
                .filter(|s| !s.is_empty() && !s.starts_with("contact:") && !s.contains('\0'))
                .map(str::to_owned)
                .ok_or_else(|| invalid("default_reviewer names one home principal"))
        })
        .transpose()?;
    Ok(ObjReviewPolicy::Required {
        reviewer,
        default_reviewer,
    })
}

pub(in crate::engine) fn check_defaults(
    policy: &ObjReviewPolicy,
    settings: &ObjSpaceSettings,
    states: &[ObjState],
) -> Res<()> {
    if policy.required()
        && states.iter().any(|s| {
            s.category == ObjCategory::Completed
                && (s.id == settings.default_state || s.id == settings.triage_state)
        })
    {
        return Err(invalid(
            "default and triage states cannot be completed under required review",
        ));
    }
    Ok(())
}

pub(in crate::engine) fn check_review_filter(filter: &ObjFilter, enabled: bool) -> Res<()> {
    match filter {
        ObjFilter::And { and: list } | ObjFilter::Or { or: list } => {
            for child in list {
                check_review_filter(child, enabled)?;
            }
        }
        ObjFilter::Not { not } => check_review_filter(not, enabled)?,
        ObjFilter::Cond(c) if matches!(c.field.as_str(), "review" | "reviewer") => {
            if !enabled {
                return Err(invalid("review filters are not supported here"));
            }
            let reviewer = c.field == "reviewer";
            let bad = || invalid(format!("invalid {} filter value", c.field));
            let values: &[Value] = match c.op {
                ObjOp::Null | ObjOp::NotNull if reviewer => return Ok(()),
                ObjOp::Eq | ObjOp::Neq => std::slice::from_ref(c.value.as_ref().ok_or_else(bad)?),
                ObjOp::In | ObjOp::Nin => {
                    c.value.as_ref().and_then(Value::as_array).ok_or_else(bad)?
                }
                _ => return Err(invalid(format!("{} takes no {}", c.field, c.op))),
            };
            for v in values {
                let valid = if reviewer {
                    v.is_null() || v.as_str().is_some_and(|s| !js_trim(s).is_empty())
                } else {
                    v.as_str()
                        .is_some_and(|s| s == "none" || s.parse::<ObjReviewState>().is_ok())
                };
                if !valid {
                    return Err(bad());
                }
            }
        }
        ObjFilter::Cond(_) => {}
    }
    Ok(())
}

pub(in crate::engine) fn protect_completed(
    policy: &ObjReviewPolicy,
    item: &ItemRow,
    material: bool,
) -> Res<()> {
    if policy.required() && item.state_cat == ObjCategory::Completed && material {
        return Err(refused(
            "reopen_first",
            "Reopen before changing reviewed work",
        ));
    }
    Ok(())
}

pub(in crate::engine) fn check_lifecycle(policy: &ObjReviewPolicy, after: &ItemRow) -> Res<()> {
    if policy.required() && after.archived_at.is_some() && !views::done(after.state_cat) {
        return Err(refused("close_first", "Close or cancel before archiving"));
    }
    Ok(())
}

pub(in crate::engine) fn child_added_by_change(before: &ItemRow, after: &ItemRow) -> bool {
    after.parent.is_some()
        && (after.parent != before.parent
            || (before.archived_at.is_some() && after.archived_at.is_none())
            || (views::done(before.state_cat) && !views::done(after.state_cat)))
}

pub(in crate::engine) fn contributor_text(ids: &IndexSet<String>) -> String {
    Value::Array(ids.iter().cloned().map(Value::String).collect()).to_string()
}

pub(in crate::engine) fn valid_material(s: &str) -> bool {
    s.len() == 64
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

pub(in crate::engine) fn head<'a>(kind: &str, meta: &'a Value) -> Option<&'a str> {
    if kind != "pr" {
        return None;
    }
    meta.get("sha")?.as_str().filter(|s| !s.is_empty())
}

pub(in crate::engine) fn link_changes_material(
    before: Option<(&str, &Value)>,
    after: (&str, &Value),
) -> bool {
    before.is_none_or(|(kind, meta)| head(kind, meta) != head(after.0, after.1))
}

pub(in crate::engine) type MaterialLink = (String, Option<String>);

pub(in crate::engine) fn material_digest(item: &ItemRow, links: &[MaterialLink]) -> Res<String> {
    let mut links: Vec<_> = links.iter().collect();
    links.sort_unstable_by(|a, b| a.0.as_bytes().cmp(b.0.as_bytes()));
    let bytes = serde_json::to_vec(&(
        "review-v1",
        &item.title,
        &item.body,
        links,
        item.child_epoch.to_string(),
    ))
    .map_err(sql::storage)?;
    Ok(hex(&Sha256::digest(bytes)))
}

/// Evidence that review checks run within this home's serialized writer.
pub(in crate::engine) struct ReviewWrite(());

impl Objectives {
    pub(in crate::engine) fn review_write(&self, ctx: &Ctx) -> Res<ReviewWrite> {
        if !ctx.in_tx
            || ctx.snapshot
            || self.sql.in_transaction() != Some(true)
            || self.sql.in_write_transaction() != Some(true)
        {
            return Err(sql::storage("review needs a writer transaction"));
        }
        Ok(ReviewWrite(()))
    }

    pub(in crate::engine) async fn review_actor(&self, ctx: &Ctx) -> Res<()> {
        let id = &ctx.caller.principal;
        if id == "system"
            || ctx.caller.read_only
            || self
                .review_facts()?
                .principal_facts(id)
                .await
                .map_err(facts::lookup_error)?
                .is_none_or(|p| p.retired || p.view.kind == ObjPrincipalKind::System)
        {
            return Err(err(
                ErrorCode::ScopeRefused,
                "only members may write reviews",
            ));
        }
        Ok(())
    }

    pub(in crate::engine) fn review_text(
        &self,
        value: &Value,
        field: &str,
        limit: usize,
    ) -> Res<String> {
        let text = value
            .as_str()
            .filter(|s| !js_trim(s).is_empty())
            .ok_or_else(|| invalid(format!("{field} requires nonblank text")))?;
        if text.len() > limit {
            return Err(err(
                ErrorCode::TooLarge,
                format!("{field} is at most {limit} bytes"),
            ));
        }
        self.scan(&[text])?;
        Ok(text.to_owned())
    }

    pub(in crate::engine) async fn write_generation(
        &self,
        _write: &ReviewWrite,
        space: &str,
        before: Option<&ObjReviewPolicy>,
        after: &ObjReviewPolicy,
    ) -> Res<()> {
        let class = |policy: &ObjReviewPolicy| match policy {
            ObjReviewPolicy::None => None,
            ObjReviewPolicy::Required { reviewer, .. } => Some(*reviewer),
        };
        if before.is_some_and(|p| class(p) == class(after)) {
            return Ok(());
        }
        if after.required() && !before.is_some_and(ObjReviewPolicy::required) {
            let mode = self.guard_mode();
            if self.sql.dialect() == Dialect::Sqlite && mode == schema::GuardMode::Off {
                return Err(sql::storage("SQLite review guards unavailable"));
            }
            schema::fence_writers(self.sql(), mode).await?;
        }
        let generation = (before.is_some() || after.required()) as i64;
        self.sql
            .all(
                "INSERT INTO obj_review_policy (space, generation) VALUES (?, ?)
             ON CONFLICT(space) DO UPDATE SET generation = obj_review_policy.generation + 1",
                &sql_args![space, generation],
            )
            .await?;
        Ok(())
    }

    pub(in crate::engine) async fn generation(&self, space: &Space) -> Res<i64> {
        sql::one(
            self.sql(),
            "SELECT generation FROM obj_review_policy WHERE space = ?",
            &sql_args![&space.row.id],
        )
        .await?
        .map_or(Ok(0), |r| rows::nonnegative(&r, "generation"))
    }

    pub(in crate::engine) async fn review_links(
        &self,
        ids: &SqlValue,
    ) -> Res<HashMap<String, Vec<MaterialLink>>> {
        let mut links = HashMap::<String, Vec<MaterialLink>>::new();
        for row in self
            .sql
            .all(
                "SELECT item, url, kind, meta FROM obj_links
             WHERE item IN (SELECT value FROM json_each(?)) AND removed_at IS NULL",
                std::slice::from_ref(ids),
            )
            .await?
        {
            let meta: Value = serde_json::from_str(&row.str("meta")?).map_err(sql::storage)?;
            let sha = head(&row.str("kind")?, &meta).map(str::to_owned);
            links
                .entry(row.str("item")?)
                .or_default()
                .push((row.str("url")?, sha));
        }
        Ok(links)
    }

    pub(in crate::engine) async fn material(&self, item: &ItemRow) -> Res<String> {
        let links = self.review_links(&SqlValue::json_list(&[&item.id])).await?;
        material_digest(
            item,
            links.get(&item.id).map(Vec::as_slice).unwrap_or_default(),
        )
    }

    pub(in crate::engine) async fn latest_review(&self, item: &ItemRow) -> Res<Option<ReviewRow>> {
        Ok(self
            .latest_reviews(std::slice::from_ref(item))
            .await?
            .remove(&item.id))
    }

    pub(in crate::engine) async fn latest_reviews(
        &self,
        items: &[ItemRow],
    ) -> Res<HashMap<String, ReviewRow>> {
        let spaces: HashMap<_, _> = items
            .iter()
            .map(|r| (r.id.as_str(), r.space.as_str()))
            .collect();
        let ids: Vec<_> = spaces.keys().copied().collect();
        let mut latest = HashMap::new();
        for row in self
            .sql
            .all(
                "SELECT p.item AS pointer_item, p.latest_id, r.* FROM obj_review_items p
             LEFT JOIN obj_reviews r ON r.id = p.latest_id
             WHERE p.item IN (SELECT value FROM json_each(?))",
                &[SqlValue::json_list(&ids)],
            )
            .await?
        {
            let round = ReviewRow::from_row(&row)?;
            if round.item != row.str("pointer_item")?
                || round.id != row.str("latest_id")?
                || spaces.get(round.item.as_str()).copied() != Some(round.space.as_str())
            {
                return Err(sql::storage("invalid latest review pointer"));
            }
            latest.insert(round.item.clone(), round);
        }
        Ok(latest)
    }

    pub(in crate::engine) async fn review_list(&self, ctx: &mut Ctx, p: &Params) -> Res<Value> {
        if p.keys()
            .any(|k| !matches!(k.as_str(), "item" | "limit" | "cursor"))
        {
            return Err(invalid("unknown review parameter"));
        }
        let max = self.limits.obj_page_max;
        let limit = match p.get("limit") {
            None => max.min(50) as i64,
            Some(value) => js_int(value)
                .filter(|n| *n >= 1 && (*n as u64) <= max)
                .ok_or_else(|| invalid(format!("limit is 1 to {max}")))?,
        };
        let found = self
            .item(ctx, p.get("item").unwrap_or(&Value::Null), "item")
            .await?;
        self.maintain(ctx, &found.space).await?;
        let item = self.item_fresh(&found.item.id).await?;
        let before = match p.get("cursor") {
            None | Some(Value::Null) => MAX_SAFE + 1,
            Some(cursor) => {
                let a = query::decode_cursor(cursor, 2)?;
                js_int(&a[1])
                    .filter(|n| {
                        a[0].as_str() == Some(item.id.as_str()) && (1..=MAX_SAFE).contains(n)
                    })
                    .ok_or_else(|| invalid("invalid review cursor"))?
            }
        };
        let rows = self
            .sql
            .all(
                "SELECT * FROM obj_reviews WHERE item = ? AND request_seq < ?
             ORDER BY request_seq DESC LIMIT ?",
                &sql_args![&item.id, before, limit.saturating_add(1)],
            )
            .await?;
        let latest = self.latest_review(&item).await?;
        let mut reviews = Vec::new();
        let mut principals = Vec::new();
        for row in rows.iter().take(limit as usize) {
            let round = ReviewRow::from_row(row)?;
            if round.item != item.id
                || round.space != item.space
                || latest
                    .as_ref()
                    .is_none_or(|last| round.request_seq > last.request_seq)
            {
                return Err(sql::storage("inconsistent review history"));
            }
            principals.extend([round.requested_by.clone(), round.reviewer.clone()]);
            reviews.push(round.view());
        }
        let cursor = reviews
            .last()
            .filter(|_| rows.len() > reviews.len())
            .map(|r| query::encode_cursor(&[json!(item.id), json!(r.request_seq)]));
        let principals = self.principal_map(principals).await?;
        let material = self.material(&item).await?;
        Ok(json!({
            "reviews": reviews,
            "cursor": cursor,
            "principals": principals,
            "version": item.version,
            "material": material,
            "latest_id": latest.map(|r| r.id),
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::support::{self, START, World, human, store};
    use facts::ContributionChange;

    async fn issue(w: &World) -> ItemRow {
        let v = w.ok(&human(), "obj_create", json!({
            "space": "scp", "kind": "issue", "title": "Retry", "body": "Handle empty responses."
        })).await;
        assert!(v.get("review").is_none());
        assert!(v.get("review_contributors").is_none());
        assert!(v.get("child_epoch").is_none());
        w.obj.item_fresh(v["id"].as_str().unwrap()).await.unwrap()
    }

    async fn capable(required: bool) -> (World, ObjCaller) {
        let w = World::with_reviews(store().await, true).await;
        assert!(w.obj.host().serve_reviews());
        assert!(w.obj.sql().snapshots());
        assert_eq!(w.obj.sql().in_write_transaction(), Some(false));
        assert!(w.obj.reviews_enabled());
        let peer = w.member("mb_peer");
        let mut create = json!({"slug":"scp", "key":"SCP", "access":"org_write"});
        if required {
            create["settings"] = json!({"review":{"mode":"required","reviewer":"human"}});
        }
        w.ok(&human(), "obj_space_create", create).await;
        (w, peer)
    }

    async fn request_params(w: &World, item: &ItemRow, peer: &ObjCaller) -> Value {
        let pins = w.ok(&human(), "obj_reviews", json!({"item":item.id})).await;
        json!({
            "item":item.id, "reviewer":peer.principal, "if_version":pins["version"],
            "if_review":pins["latest_id"], "if_material":pins["material"], "client_id":"request"
        })
    }

    async fn approve(w: &World, item: &ItemRow, peer: &ObjCaller) {
        let request = request_params(w, item, peer).await;
        let round = w.ok(&human(), "obj_review_request", request).await;
        w.ok(
            peer,
            "obj_review_decide",
            json!({
                "item":item.id, "review":round["review"]["id"], "decision":"approved"
            }),
        )
        .await;
    }

    #[tokio::test]
    async fn full_directory_pass_enlists_dismissal_and_defers_publication() {
        let (w, peer) = capable(true).await;
        let item = issue(&w).await;
        approve(&w, &item, &peer).await;
        let obj = &w.obj;
        assert!(obj.all_identities_changed_in_tx().await.is_err());
        let barrier = w.state.lock().unwrap().barrier.clone();
        let guard = barrier.write_owned().await;
        let emitted = {
            let mut s = w.state.lock().unwrap();
            s.retired.insert(peer.principal.clone());
            s.revision += 1;
            s.emitted.len()
        };
        let failed = obj
            .sql()
            .transaction(Box::pin(async {
                assert!(obj.identity_changed_in_tx(&[]).await?.is_empty());
                assert_eq!(obj.all_identities_changed_in_tx().await?.events.len(), 1);
                Err(invalid("rollback"))
            }))
            .await;
        assert_eq!(failed.unwrap_err().code, ErrorCode::InvalidParams);
        assert!(
            obj.latest_review(&item)
                .await
                .unwrap()
                .unwrap()
                .outstanding()
        );
        let mut pending = None;
        obj.sql()
            .transaction(Box::pin(async {
                pending = Some(obj.all_identities_changed_in_tx().await?);
                assert!(obj.all_identities_changed_in_tx().await?.is_empty());
                Ok(Value::Null)
            }))
            .await
            .unwrap();
        obj.enqueue_committed(pending.unwrap());
        assert_eq!(w.state.lock().unwrap().emitted.len(), emitted);
        drop(guard);
        obj.flush().await;
        obj.flush().await;
        assert_eq!(w.state.lock().unwrap().emitted.len(), emitted + 1);
        let round = obj.latest_review(&item).await.unwrap().unwrap();
        assert_eq!(round.state, ObjReviewState::Dismissed);
    }

    #[tokio::test]
    async fn review_round_trip() {
        let (w, peer) = capable(true).await;
        let item = issue(&w).await;
        let close = json!({"item":item.id, "set":{"state":"done"}, "client_id":"close"});
        let error = w
            .call(&human(), "obj_update", close.clone())
            .await
            .unwrap_err();
        assert_eq!(error.detail.unwrap()["reason"], "review_required");
        let request = request_params(&w, &item, &peer).await;
        let requested = w.ok(&human(), "obj_review_request", request.clone()).await;
        let id = &requested["review"]["id"];
        let page = w
            .ok(
                &peer,
                "obj_items",
                json!({
                    "view":"decisions", "reviews":true, "filter":"reviewer:me"
                }),
            )
            .await;
        assert_eq!(page["items"][0]["decision_reason"], "peer_review");
        assert_eq!(&page["items"][0]["review"]["latest"]["id"], id);
        let context = w
            .ok(
                &peer,
                "obj_context",
                json!({"item":item.id, "reviews":true}),
            )
            .await;
        assert_eq!(context["reason"], "peer_review");
        let verdict = json!({
            "item":item.id, "review":id, "decision":"approved", "client_id":"verdict"
        });
        let answer = w.ok(&peer, "obj_review_decide", verdict.clone()).await;
        assert_eq!(answer["review"]["state"], "approved");
        assert!(answer.get("wake").is_none());
        let done = w.ok(&human(), "obj_update", close.clone()).await;
        assert_eq!(done["version"], 2);
        let history = w.ok(&peer, "obj_reviews", json!({"item":item.id})).await;
        assert_eq!(history["reviews"][0]["used_version"], done["version"]);
        let emitted = w.state.lock().unwrap().emitted.len();
        assert_eq!(
            w.ok(&human(), "obj_review_request", request).await,
            requested
        );
        assert_eq!(w.ok(&peer, "obj_review_decide", verdict).await, answer);
        assert_eq!(w.ok(&human(), "obj_update", close).await, done);
        assert_eq!(w.state.lock().unwrap().emitted.len(), emitted);
    }

    #[tokio::test]
    async fn review_gate_atomic() {
        let (w, peer) = capable(true).await;
        let item = issue(&w).await;
        approve(&w, &item, &peer).await;
        let sql = w.obj.sql();
        let fault = match sql.dialect() {
            Dialect::Sqlite => {
                "CREATE TRIGGER lose_use BEFORE UPDATE OF used_version ON obj_reviews
                               BEGIN SELECT RAISE(IGNORE); END"
            }
            Dialect::Postgres => {
                "ALTER TABLE obj_reviews ADD CONSTRAINT lose_use CHECK (used_version IS NULL)"
            }
        };
        sql.all(fault, &[]).await.unwrap();
        let emitted = w.state.lock().unwrap().emitted.len();
        let space = w.obj.space_fresh(&item.space).await.unwrap();
        let journal = w.journal().await;
        let close = json!({"item":item.id,"set":{"state":"done"},"client_id":"failed_close"});
        assert_eq!(w.code(&human(), "obj_update", close).await, "unavailable");
        assert_eq!(w.obj.item_fresh(&item.id).await.unwrap(), item);
        assert_eq!(w.obj.space_fresh(&item.space).await.unwrap(), space);
        assert!(
            w.obj
                .latest_review(&item)
                .await
                .unwrap()
                .unwrap()
                .outstanding()
        );
        assert!(
            sql.all(
                "SELECT 1 FROM obj_idem WHERE client_id = 'failed_close'",
                &[]
            )
            .await
            .unwrap()
            .is_empty()
        );
        assert_eq!(w.state.lock().unwrap().emitted.len(), emitted);
        assert_eq!(w.journal().await, journal);
    }

    #[tokio::test]
    async fn review_epoch_page() {
        let (w, peer) = capable(false).await;
        let mut ops = vec![json!({"method":"obj_create","params":{
            "kind":"issue","space":"scp","title":"Parent","owner":peer.principal
        }})];
        for i in 1..=22 {
            ops.push(json!({"method":"obj_create","params":{
                "kind":"issue","parent":"$0","title":format!("Part {i}"),"archived":i == 22
            }}));
        }
        let batch = w.ok(&human(), "obj_batch", json!({"ops":ops})).await;
        let parent = batch["results"][0]["id"].as_str().unwrap();
        let row = w.obj.item_fresh(parent).await.unwrap();
        assert_eq!(row.child_epoch, 22);
        assert_eq!(row.r_issues, 21.0);
        assert_eq!(row.version, 1);
        let raw = sql::one(
            w.obj.sql(),
            "SELECT review_contributors, child_epoch FROM obj_items WHERE id = ?",
            &sql_args![batch["results"][22]["id"].as_str().unwrap()],
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(
            raw.str("review_contributors").unwrap(),
            r#"["mb_peer","ep_human"]"#
        );
        assert_eq!(raw.int("child_epoch").unwrap(), 0);
        w.ok(
            &human(),
            "obj_create",
            json!({
                "kind":"issue","parent":parent,"title":"Last","archived":true
            }),
        )
        .await;
        assert_eq!(w.obj.item_fresh(parent).await.unwrap().child_epoch, 23);
    }

    #[tokio::test]
    async fn review_grant_isolated() {
        let (w, peer) = capable(true).await;
        let item = issue(&w).await;
        approve(&w, &item, &peer).await;
        w.ok(
            &human(),
            "obj_update",
            json!({"item":item.id,"set":{"state":"done"}}),
        )
        .await;
        let worker = w.agent("ep_worker");
        let spec = json!({"item":item.id,"kind":"issue"});
        let before = w.obj.space_fresh(&item.space).await.unwrap();
        let emitted = w.state.lock().unwrap().emitted.len();
        let journal = w.journal().await;
        w.advance(86_400_000);
        let rpc = w
            .ok(
                &Ctx::system().caller,
                "obj_grant_map",
                json!({
                    "granter":human().principal, "endpoint":worker.principal, "objective":spec
                }),
            )
            .await;
        assert!(rpc.is_null());
        assert_eq!(w.obj.space_fresh(&item.space).await.unwrap(), before);
        let (pin, _) = w.obj.pin_reviews().await.unwrap();
        w.obj
            .sql()
            .transaction(Box::pin(async {
                let (mapped, out) = w
                    .obj
                    .map_objective(
                        &human(),
                        &worker.principal,
                        spec.as_object().unwrap(),
                        "Part",
                        None,
                    )
                    .await?;
                assert!(mapped.is_null() && out.is_empty());
                assert_eq!(w.obj.space_fresh(&item.space).await?, before);
                Ok(Value::Null)
            }))
            .await
            .unwrap();
        drop(pin);
        assert_eq!(w.obj.space_fresh(&item.space).await.unwrap(), before);
        assert_eq!(w.obj.item_fresh(&item.id).await.unwrap().child_epoch, 0);
        assert_eq!(w.state.lock().unwrap().emitted.len(), emitted);
        assert_eq!(w.journal().await, journal);
    }

    #[tokio::test]
    async fn review_ready_latch() {
        use crate::{LocalObjectivesProvider, ObjectivesProvider, store::SqliteObjStore};

        for (serve, guards, facts, ready) in [
            (true, true, true, true),
            (false, true, true, false),
            (true, false, true, false),
            (true, true, false, false),
        ] {
            let sql = Arc::new(SqliteObjStore::open(":memory:").await.unwrap());
            let state = Arc::new(Mutex::new(support::State {
                serve,
                guards,
                facts,
                journal: Some(sql.clone()),
                ..Default::default()
            }));
            let host = Arc::new(support::Host(state.clone()));
            let provider = LocalObjectivesProvider::new(Objectives::new(sql, host, None));
            let obj = provider.engine();
            let advertised = || {
                provider
                    .capabilities()
                    .iter()
                    .any(|p| p == "objectives.reviews")
            };
            assert!(!obj.reviews_enabled());
            assert!(!advertised());
            obj.migrate().await.unwrap();
            assert_eq!(
                obj.reviews_enabled(),
                ready,
                "serve={serve} guards={guards} facts={facts}"
            );
            assert_eq!(advertised(), ready);

            state.lock().unwrap().serve = !serve;
            obj.migrate().await.unwrap();
            assert_eq!(obj.reviews_enabled(), ready);
        }
    }

    #[tokio::test]
    async fn postgres_reviews_stay_disabled() {
        use crate::{LocalObjectivesProvider, ObjectivesProvider, store::PostgresObjStore};

        let Some(pool) = support::pg_pool().await else {
            return;
        };
        let sql = Arc::new(PostgresObjStore::from_pool(pool));
        for serve in [false, true] {
            let host = support::Host(Arc::new(Mutex::new(support::State {
                serve,
                facts: serve,
                ..Default::default()
            })));
            let obj = Objectives::new(sql.clone(), Arc::new(host), None);
            obj.migrate().await.unwrap();
            let provider = LocalObjectivesProvider::new(obj);
            assert!(!provider.engine().reviews_enabled());
            assert!(
                !provider
                    .capabilities()
                    .iter()
                    .any(|p| p == "objectives.reviews")
            );
            for method in ["obj_reviews", "obj_review_request", "obj_review_decide"] {
                let error = provider
                    .engine()
                    .call(&human(), method, json!({}))
                    .await
                    .unwrap_err();
                assert_eq!(error.code, ErrorCode::MethodNotFound);
            }
        }
    }

    #[tokio::test]
    async fn disabled_identity_hooks_need_no_writer() {
        let w = World::new().await;
        assert_eq!(w.obj.sql().in_write_transaction(), Some(false));
        let ids = [human().principal];
        let identity = w.obj.identity_changed_in_tx(&ids).await.unwrap();
        let controller = w.obj.controller_changed_in_tx(&ids[0]).await.unwrap();
        assert!(identity.is_empty() && controller.is_empty());
    }

    #[tokio::test]
    async fn review_default_off() {
        let (w, _) = World::seeded().await;
        assert!(!w.obj.reviews_enabled());
        let item = issue(&w).await;
        let policy = json!({"mode":"required","reviewer":"human"});
        assert_eq!(
            w.code(
                &human(),
                "obj_space_update",
                json!({
                    "space":"scp","set":{"settings":{"review":policy}},"reason":"Check"
                })
            )
            .await,
            "invalid_params"
        );
        assert_eq!(
            w.code(&human(), "obj_review_request", json!({})).await,
            "method_not_found"
        );
        assert_eq!(
            w.code(
                &human(),
                "obj_batch",
                json!({
                    "ops":[{"method":"obj_review_decide","params":{}}]
                })
            )
            .await,
            "method_not_found"
        );
        assert_eq!(
            w.code(&human(), "obj_get", json!({"item":item.id,"reviews":false}))
                .await,
            "invalid_params"
        );
        let done = w
            .ok(
                &human(),
                "obj_update",
                json!({"item":item.id,"set":{"state":"done"}}),
            )
            .await;
        assert_eq!(done["state"], "done");
    }

    #[tokio::test]
    async fn review_storage_roundtrip() {
        let (w, _) = World::seeded().await;
        let item = issue(&w).await;
        let sql = w.obj.sql();
        assert_eq!(item.child_epoch, 0);
        assert!(item.review_contributors.is_empty());
        let mut copies = Vec::new();
        for n in 2..=22 {
            let mut copy = item.clone();
            copy.id = format!("obj_copy_{n}");
            copy.number = n;
            copy.path = format!("/{}/", copy.id);
            copy.child_epoch = n;
            copy.review_contributors
                .extend(["ep_z".to_owned(), format!("ep_{n}")]);
            copies.push(copy);
        }
        w.obj
            .insert_items(&copies.iter().collect::<Vec<_>>())
            .await
            .unwrap();
        let raw = sql::one(sql, "SELECT * FROM obj_items WHERE id = 'obj_copy_22'", &[])
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            raw.str("review_contributors").unwrap(),
            r#"["ep_z","ep_22"]"#
        );
        assert_eq!(ItemRow::from_row(&raw).unwrap(), copies[20]);
        let mut broken = raw.clone();
        broken.0.insert("child_epoch".into(), SqlValue::Int(-1));
        assert!(sql::is_storage(&ItemRow::from_row(&broken).unwrap_err()));
        for bad in ["null", "{}", "[1]", "bad", r#"[""]"#] {
            let mut broken = raw.clone();
            broken.0.insert("review_contributors".into(), bad.into());
            assert!(sql::is_storage(&ItemRow::from_row(&broken).unwrap_err()));
        }

        let mut row = w.obj.space_fresh(&item.space).await.unwrap().row;
        row.settings =
            r#"{"x":[1.20e+2, 9007199254740993],"review":{"mode":"none"},"y":null}"#.into();
        let policy = parse_policy(&json!({"mode":"required","reviewer":"either"})).unwrap();
        row.settings = row.updated_review(&policy).unwrap();
        assert_eq!(
            row.settings,
            r#"{"x":[1.20e+2, 9007199254740993],"review":{"mode":"required","reviewer":"either"},"y":null}"#
        );
        let space = Space::load(row.clone()).unwrap();
        assert_eq!(space.review, policy);
        assert!(space.set.review.is_none());
        assert!(
            space
                .row
                .updated_settings(&space.set)
                .unwrap()
                .ends_with(&row.settings[1..])
        );
        for bad in [
            "null",
            "[]",
            r#"{"mode":"none","reviewer":"human"}"#,
            r#"{"mode":"required","reviewer":"either","default_reviewer":null}"#,
        ] {
            row.settings = format!(r#"{{"review":{bad}}}"#);
            assert!(sql::is_storage(&Space::load(row.clone()).unwrap_err()));
        }

        let material = material_digest(
            &item,
            &[("https://example.invalid/pr/8".into(), Some("1".repeat(40)))],
        )
        .unwrap();
        assert_eq!(
            material,
            "07bd3982ea04530f0616e4d301115877abb79836b5658f2641842fb04f21fdc3"
        );
        let mut unicode = item.clone();
        unicode.title = "e\u{301}\"\\".into();
        unicode.body = "\x08\t\n\x0c\r\x01\x1f".into();
        unicode.child_epoch = 12;
        let links = [
            ("https://x/😀".into(), None),
            ("https://x/\u{e000}".into(), None),
        ];
        assert_eq!(
            material_digest(&unicode, &links).unwrap(),
            "4118c5ec330ff51a4217a5faaa16ae0db777c67cfc7b6da651623e7e6c85cd04"
        );
        sql.all(
            "INSERT INTO obj_reviews
             (id, space, item, requested_by, reviewer, reviewer_controller, version, material,
              generation, request_seq, requested_at, state, decided_at, decision, dismissed_at, dismissal)
             VALUES ('rvw_old', ?, ?, 'ep_human', 'ep_bob', 'ep_bob', 1, ?, 1, 10, ?,
                     'dismissed', ?, 'approved', ?, 'replaced')",
            &sql_args![&item.space, &item.id, &material, START, START, START],
        ).await.unwrap();
        sql.all(
            "INSERT INTO obj_reviews
             (id, space, item, requested_by, reviewer, reviewer_controller, version, material,
              generation, request_seq, requested_at, state, request_note)
             VALUES ('rvw_new', ?, ?, 'ep_human', 'ep_bob', 'ep_bob', 1, ?, 1, 11, ?, 'requested', 'note')",
            &sql_args![&item.space, &item.id, &material, START],
        ).await.unwrap();
        sql.all(
            "INSERT INTO obj_review_items (item, latest_id) VALUES (?, 'rvw_new')",
            &sql_args![&item.id],
        )
        .await
        .unwrap();
        let mut ctx = Ctx::new(human());
        ctx.snapshot = true;
        let mut params = Params::new();
        params.insert("item".into(), json!(item.id));
        params.insert("limit".into(), json!(1));
        let page = w.obj.review_list(&mut ctx, &params).await.unwrap();
        assert_eq!(page["latest_id"], "rvw_new");
        assert_eq!(page["reviews"][0]["requested_at"], iso_ms(START));
        assert_eq!(page["reviews"][0]["request_note"], "note");
        assert_eq!(page["reviews"][0].get("decision"), Some(&Value::Null));
        assert!(page["reviews"][0].get("reviewer_controller").is_none());
        assert!(page["reviews"][0].get("space").is_none());
        params.insert("cursor".into(), page["cursor"].clone());
        let older = w.obj.review_list(&mut ctx, &params).await.unwrap();
        assert_eq!(older["latest_id"], "rvw_new");
        assert_eq!(older["reviews"][0]["decision"], "approved");
        assert_eq!(older["reviews"][0]["dismissal"], "replaced");
        assert!(older["cursor"].is_null());
        let views = w
            .obj
            .views_with_reviews(std::slice::from_ref(&item), &human(), false, true)
            .await
            .unwrap();
        let summary = json!(views[0].review);
        assert_eq!(summary["latest"]["id"], "rvw_new");
        assert!(summary["latest"].get("request_note").is_none());
        assert_eq!(summary["material"], page["material"]);
        sql.all("UPDATE obj_review_items SET latest_id = 'missing'", &[])
            .await
            .unwrap();
        assert!(sql::is_storage(
            &w.obj.latest_review(&item).await.unwrap_err()
        ));
    }

    #[tokio::test]
    async fn review_known_null() {
        let (off, _) = World::seeded().await;
        let mut item = issue(&off).await;
        item.agent = Some("ep_worker".into());
        item.review_contributors.insert("ep_prior".into());
        assert!(off.obj.host().review_host().is_none());
        let prior = off
            .obj
            .add_contributors(&item, ContributionChange::Create)
            .await
            .unwrap();
        assert_eq!(prior, item.review_contributors);

        let w = World::with_reviews(store().await, false).await;
        w.agent("ep_worker");
        w.state
            .lock()
            .unwrap()
            .controllers
            .insert("ep_worker".into(), None);
        let facts = w.obj.host().review_host().unwrap();
        assert_eq!(facts.controller("ep_worker").await.unwrap(), None);
        let ids = w
            .obj
            .add_contributors(&item, ContributionChange::Create)
            .await
            .unwrap();
        assert_eq!(
            contributor_text(&ids),
            r#"["ep_prior","ep_human","!unknown-controller"]"#
        );
        item.last_agent = Some("ep_worker".into());
        for change in [ContributionChange::Rebind, ContributionChange::Request] {
            let ids = w.obj.add_contributors(&item, change).await.unwrap();
            assert_eq!(contributor_text(&ids), r#"["ep_prior","ep_human"]"#);
        }
        w.state.lock().unwrap().lookup_fails = true;
        let failure = w
            .obj
            .add_contributors(&item, ContributionChange::Create)
            .await
            .unwrap_err();
        assert_eq!(failure.code, ErrorCode::Unavailable);
        w.state.lock().unwrap().lookup_fails = false;
        w.ok(
            &human(),
            "obj_space_create",
            json!({
                "slug":"scp", "key":"SCP", "access":"org_write"
            }),
        )
        .await;
        let worker_item = issue(&w).await;
        w.obj.sql().all(
            "UPDATE obj_items SET agent = 'ep_worker', owner = NULL, review_contributors = '[]' WHERE id = ?",
            &sql_args![&worker_item.id],
        ).await.unwrap();
        for controller in ["ep_human", "ep_bob"] {
            w.change(&[], Some("ep_worker"), |s| {
                s.controllers
                    .insert("ep_worker".into(), Some(controller.into()));
            })
            .await
            .unwrap();
        }
        let fresh = w.obj.item_fresh(&worker_item.id).await.unwrap();
        assert_eq!(
            contributor_text(&fresh.review_contributors),
            r#"["ep_human","ep_bob"]"#
        );
        assert_eq!(fresh.version, worker_item.version);
        assert_eq!(fresh.updated_at, worker_item.updated_at);
        let failed = w
            .change(&[], Some("ep_worker"), |s| {
                s.controllers.insert("ep_worker".into(), None);
                s.lookup_fails = true;
            })
            .await;
        assert_eq!(failed.unwrap_err().code, ErrorCode::Unavailable);
        assert_eq!(
            facts.controller("ep_worker").await.unwrap().as_deref(),
            Some("ep_bob")
        );
        w.state.lock().unwrap().change_during_pin = true;
        assert_eq!(
            w.code(&human(), "obj_spaces", json!({})).await,
            "unavailable"
        );
        assert!(w.obj.controller_changed_in_tx("ep_worker").await.is_err());
    }

    #[tokio::test]
    async fn refused_review_status_preserves_ordinary_update() {
        let (w, _) = capable(false).await;
        let agent = w.agent("ep_worker");
        let item = issue(&w).await;
        let obj = &w.obj;
        w.state.lock().unwrap().refuse_dispatch = true;
        let (_pin, _) = obj.pin_reviews().await.unwrap();
        obj.sql()
            .transaction(Box::pin(async {
                let mut ctx = Ctx::new(human());
                ctx.in_tx = true;
                let space = obj.space_fresh(&item.space).await?;
                obj.review_change(
                    &mut ctx,
                    &space,
                    &item,
                    None,
                    events::RoundEvent {
                        id: "round",
                        reviewer: &agent.principal,
                        requested_by: "ep_human",
                        state: ObjReviewState::Requested,
                        used_version: None,
                        dismissal: None,
                    },
                )
                .await?;
                obj.event(
                    &mut ctx,
                    &space,
                    Some(&item),
                    crate::types::ObjEventType::Updated,
                    None,
                    None,
                    "changed title",
                    None,
                    std::slice::from_ref(&agent.principal),
                )
                .await?;
                assert_eq!(ctx.deliveries.len(), 2);
                obj.deliver(&mut ctx).await?;
                Ok(Value::Null)
            }))
            .await
            .unwrap();
        let journal = w.journal().await;
        assert_eq!(journal.len(), 1);
        assert_eq!(journal[0].1["obj"]["type"], "updated");
        assert!(
            journal[0].1["text"]
                .as_str()
                .unwrap()
                .ends_with("changed title")
        );
    }

    #[tokio::test]
    async fn review_writer_evidence_and_effects() {
        let w = World::with_reviews(store().await, true).await;
        w.ok(
            &human(),
            "obj_space_create",
            json!({
                "slug":"scp", "key":"SCP", "access":"org_write"
            }),
        )
        .await;
        let item = issue(&w).await;
        let obj = &w.obj;
        let sql = obj.sql();
        let mut ctx = Ctx::new(human());
        ctx.in_tx = true;
        assert!(obj.review_write(&ctx).is_err());
        let (pin, _) = obj.pin_reviews().await.unwrap();
        sql.read(Box::pin(async {
            assert_eq!(sql.in_write_transaction(), Some(false));
            assert!(obj.review_write(&ctx).is_err());
            Ok(Value::Null)
        }))
        .await
        .unwrap();
        let before = w.journal().await;
        w.state.lock().unwrap().fail_after_enlist = true;
        let failed = sql
            .transaction(Box::pin(async {
                let write = obj.review_write(&ctx)?;
                let mut space = obj.space_fresh(&item.space).await?;
                let policy = parse_policy(&json!({
                    "mode":"required", "reviewer":"either", "default_reviewer":"local/bob"
                }))?;
                let resolved = obj.resolve_policy(&ctx, &space, policy).await?;
                assert_eq!(json!(resolved)["default_reviewer"], "ep_bob");
                obj.write_generation(&write, &item.space, Some(&space.review), &resolved)
                    .await?;
                space.review = resolved;
                assert_eq!(obj.generation(&space).await?, 1);
                let principal = obj
                    .eligible_controller(&write, &space, &item, "ep_bob", &item.review_contributors)
                    .await?;
                assert_eq!(principal.as_deref(), Some("ep_bob"));
                obj.review_facts()?
                    .deliver_status(ObjDelivery {
                        actor: "ep_human".into(),
                        to: vec!["ep_worker".into()],
                        text: "Independent review requested".into(),
                        via: obj.item_topic(&space, Some(&item)),
                        obj: ObjRef {
                            space: obj.space_address(&space),
                            item: item.id.clone(),
                            seq: 1,
                            kind: crate::types::ObjEventType::Updated,
                        },
                    })
                    .await?;
                Ok(Value::Null)
            }))
            .await;
        drop(pin);
        assert_eq!(failed.unwrap_err().message, "review host failed");
        assert_eq!(w.journal().await, before);
        assert!(
            sql::one(sql, "SELECT 1 FROM obj_review_policy WHERE space = ''", &[])
                .await
                .unwrap()
                .is_none()
        );
        if sql.dialect() == Dialect::Sqlite {
            let guards = "SELECT name FROM sqlite_master WHERE type = 'trigger'
                          AND name GLOB 'obj_review_guard_v1_*'";
            assert!(sql.all(guards, &[]).await.unwrap().is_empty());
            w.state.lock().unwrap().fail_after_enlist = false;
            w.ok(
                &human(),
                "obj_space_update",
                json!({
                    "space":"scp","reason":"Require a peer",
                    "set":{"settings":{"review":{"mode":"required","reviewer":"either"}}}
                }),
            )
            .await;
            assert_eq!(sql.all(guards, &[]).await.unwrap().len(), 3);
        }
    }

    #[tokio::test]
    async fn review_guard_defaults() {
        let w = World::new().await;
        let sql = w.obj.sql();
        let h = human();
        assert!(!w.obj.reviews_enabled());
        assert!(!w.obj.host().sqlite_review_guards());
        assert_eq!(sql.in_write_transaction(), Some(false));
        for method in ["obj_reviews", "obj_review_request", "obj_review_decide"] {
            assert_eq!(w.code(&h, method, json!({})).await, "method_not_found");
        }
        assert_eq!(
            w.code(&h, "obj_spaces", json!({"reviews": false})).await,
            "invalid_params"
        );
        let create = json!({"slug":"scp", "key":"SCP", "client_id":"first"});
        let space = w.ok(&h, "obj_space_create", create.clone()).await;
        for filter in [
            json!("review:requested"),
            json!({"field":"reviewer","value":"me"}),
        ] {
            assert_eq!(
                w.code(&h, "obj_items", json!({"filter":filter})).await,
                "invalid_params"
            );
        }
        let item = issue(&w).await;
        let result = sql
            .transaction(Box::pin(async {
                assert_eq!(sql.in_write_transaction(), Some(true));
                schema::fence_writers(sql, schema::GuardMode::Off).await?;
                assert_eq!(w.code(&h, "obj_release", json!({})).await, "unavailable");
                Err(invalid("rollback"))
            }))
            .await;
        assert_eq!(result.unwrap_err().code, ErrorCode::InvalidParams);
        assert_eq!(w.ok(&h, "obj_space_create", create.clone()).await, space);
        sql.all(
            "INSERT INTO obj_review_policy (space, generation) VALUES (?, 1)
             ON CONFLICT(space) DO UPDATE SET generation = 1",
            &sql_args![&item.space],
        )
        .await
        .unwrap();
        w.obj.migrate().await.unwrap();
        sql.all("UPDATE obj_review_policy SET generation = 0", &[])
            .await
            .unwrap();
        let e = w.call(&h, "obj_space_create", create).await.unwrap_err();
        assert_eq!(e.code, ErrorCode::Unavailable);
        assert_eq!(e.message, "this home requires review support");
        for method in OBJ_MUTATING {
            if !method.starts_with("obj_review") {
                assert_eq!(
                    w.code(&h, method, json!({})).await,
                    "unavailable",
                    "{method}"
                );
            }
        }
        let mut reader = human();
        reader.read_only = true;
        assert_eq!(
            w.code(&reader, "obj_update", json!({})).await,
            "unauthorized"
        );
        w.ok(&h, "obj_get", json!({"item": item.id})).await;
        if sql.dialect() == Dialect::Sqlite {
            let triggers = "SELECT name FROM sqlite_master WHERE type = 'trigger' AND name LIKE 'obj_review_guard_v1_%'";
            assert!(sql.all(triggers, &[]).await.unwrap().is_empty());
            let repair = World::with_reviews(w.obj.sql.clone(), false).await;
            assert_eq!(sql.all(triggers, &[]).await.unwrap().len(), 3);
            sql.all("DROP TRIGGER obj_review_guard_v1_done", &[])
                .await
                .unwrap();
            sql.all("DROP TRIGGER obj_review_guard_v1_insert", &[])
                .await
                .unwrap();
            sql.all("CREATE TRIGGER obj_review_guard_v1_insert BEFORE INSERT ON obj_items BEGIN SELECT 1; END", &[]).await.unwrap();
            repair.obj.migrate().await.unwrap();
            assert_eq!(sql.all(triggers, &[]).await.unwrap().len(), 3);
            let restored = sql::one(
                sql,
                "SELECT sql FROM sqlite_master WHERE name = 'obj_review_guard_v1_insert'",
                &[],
            )
            .await
            .unwrap()
            .unwrap();
            assert!(restored.str("sql").unwrap().contains("review required:"));
        } else {
            assert!(schema::migrate_with_guards(sql, true).await.is_err());
        }
    }
}
