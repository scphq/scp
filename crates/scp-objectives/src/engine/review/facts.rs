//! Pinned identity facts and reconciliation of outstanding rounds.
use super::{ReviewWrite, contributor_text, refused};
use crate::engine::*;
use crate::types::{ObjAccess, ObjCategory, ObjReviewDismissal, ObjReviewPolicy, ObjReviewerClass};
use std::collections::HashMap;

pub(super) const UNKNOWN_CONTROLLER: &str = "!unknown-controller";

#[allow(dead_code)]
pub(in crate::engine) enum ContributionChange<'a> {
    Create,
    Before(&'a ItemRow),
    Request,
    Rebind,
}

#[allow(dead_code)]
#[derive(Clone, Copy)]
pub(in crate::engine) enum Scope<'a> {
    All,
    Space(&'a str),
    Identities(&'a [String]),
    Items(&'a [String]),
}

#[derive(Clone)]
struct Candidate {
    id: String,
    controller: String,
    agent: bool,
}

#[derive(Default)]
struct ReviewPage {
    generation: i64,
    members: HashMap<String, (ObjRole, bool)>,
    candidates: HashMap<String, Option<Candidate>>,
    paths: HashMap<String, ReviewPlacement>,
}

pub(in crate::engine) fn lookup_error(_: RelayError) -> RelayError {
    err(ErrorCode::Unavailable, "review identities unavailable")
}

pub(super) async fn contribution_controller(
    host: &dyn ReviewHost,
    principal: &str,
) -> Res<Option<String>> {
    let controller = host
        .contribution_controller(principal)
        .await
        .map_err(lookup_error)?;
    if let Some(id) = &controller
        && (js_trim(id).is_empty() || id.contains('\0'))
    {
        return Err(err(ErrorCode::Unavailable, "invalid review controller"));
    }
    Ok(controller)
}

fn verified_root(p: &ReviewPlacement) -> bool {
    p.complete
        && p.depth == Some(0)
        && p.parent_ep.is_none()
        && p.parent_addr.is_none()
        && p.ancestors.is_empty()
}

impl ReviewPage {
    async fn path<'a>(&'a mut self, host: &dyn ReviewHost, id: &str) -> Res<&'a ReviewPlacement> {
        let entry = self.paths.entry(id.to_owned());
        Ok(match entry {
            std::collections::hash_map::Entry::Occupied(e) => e.into_mut(),
            std::collections::hash_map::Entry::Vacant(e) => {
                e.insert(host.placement(id).await.map_err(lookup_error)?)
            }
        })
    }

    fn add_member(&mut self, row: &Row) -> Res<()> {
        let role = spaces::parse_role(&row.str("role")?)?;
        self.members
            .insert(row.str("principal")?, (role, row.int("tree")? == 1));
        Ok(())
    }

    fn member(&self, space: &Space, p: &ReviewPrincipal) -> bool {
        let id = p.view.id.as_str();
        let agent = p.view.kind == ObjPrincipalKind::Agent;
        let base = match space.row.access {
            ObjAccess::Private => None,
            ObjAccess::OrgRead => Some(ObjRole::Guest),
            ObjAccess::OrgWrite => Some(ObjRole::Member),
        };
        let inherited = self
            .paths
            .get(id)
            .into_iter()
            .flat_map(|path| &path.ancestors)
            .filter_map(|a| self.members.get(a))
            .filter_map(|(role, tree)| (agent && *tree).then_some(*role));
        let best = base
            .into_iter()
            .chain((!agent && p.steward).then_some(ObjRole::Admin))
            .chain(self.members.get(id).map(|m| m.0))
            .chain(inherited)
            .max_by_key(|r| spaces::role_rank(*r));
        matches!(best, Some(ObjRole::Admin | ObjRole::Member))
    }

    async fn candidate(
        &mut self,
        obj: &Objectives,
        space: &Space,
        policy: &ObjReviewPolicy,
        id: &str,
    ) -> Res<Option<Candidate>> {
        let ObjReviewPolicy::Required { reviewer, .. } = policy else {
            return Ok(None);
        };
        let host = obj.review_facts()?;
        let Some(p) = obj.home_principal(id).await? else {
            return Ok(None);
        };
        if p.retired || p.view.kind == ObjPrincipalKind::System {
            return Ok(None);
        }
        let agent = p.view.kind == ObjPrincipalKind::Agent;
        if agent {
            if *reviewer == ObjReviewerClass::Human
                || p.view
                    .address
                    .as_deref()
                    .is_none_or(|a| js_trim(a).is_empty())
                || !verified_root(self.path(host, id).await?)
            {
                return Ok(None);
            }
        } else if *reviewer == ObjReviewerClass::Orchestrator {
            return Ok(None);
        }
        let Some(controller) = host.controller(id).await.map_err(lookup_error)? else {
            return Ok(None);
        };
        if !agent && controller != id {
            return Ok(None);
        }
        let Some(human) = obj.home_principal(&controller).await? else {
            return Ok(None);
        };
        if human.retired
            || !matches!(
                human.view.kind,
                ObjPrincipalKind::Human | ObjPrincipalKind::Member
            )
            || !self.member(space, &p)
            || !self.member(space, &human)
        {
            return Ok(None);
        }
        Ok(Some(Candidate {
            id: id.into(),
            controller,
            agent,
        }))
    }

    async fn independent_reviewer(
        &mut self,
        host: &dyn ReviewHost,
        candidate: &Candidate,
        item: &ItemRow,
        ids: &IndexSet<String>,
    ) -> Res<bool> {
        if ids.contains(UNKNOWN_CONTROLLER) || ids.contains(&candidate.controller) {
            return Ok(false);
        }
        if !candidate.agent {
            return Ok(true);
        }
        let id = &candidate.id;
        let mut path = self.path(host, id).await?.ancestors.clone();
        path.push(id.clone());
        for worker in [&item.agent, &item.last_agent].into_iter().flatten() {
            if path.contains(worker)
                || self
                    .path(host, worker)
                    .await?
                    .ancestors
                    .iter()
                    .any(|a| path.contains(a))
                || host.authority(id, worker).await.map_err(lookup_error)?
                || host.authority(worker, id).await.map_err(lookup_error)?
            {
                return Ok(false);
            }
        }
        Ok(true)
    }

    async fn eligible(
        &mut self,
        obj: &Objectives,
        space: &Space,
        item: &ItemRow,
        reviewer: &str,
        ids: &IndexSet<String>,
    ) -> Res<Option<String>> {
        let candidate = match self.candidates.get(reviewer) {
            Some(cached) => cached.clone(),
            None => {
                let candidate = self.candidate(obj, space, &space.review, reviewer).await?;
                self.candidates.insert(reviewer.into(), candidate.clone());
                candidate
            }
        };
        if let Some(candidate) = candidate
            && self
                .independent_reviewer(obj.review_facts()?, &candidate, item, ids)
                .await?
        {
            return Ok(Some(candidate.controller));
        }
        Ok(None)
    }

    async fn dismissal(
        &mut self,
        obj: &Objectives,
        space: &Space,
        item: &ItemRow,
        round: &ReviewRow,
        check_material: bool,
    ) -> Res<Option<ObjReviewDismissal>> {
        use ObjReviewDismissal::*;
        if !space.review.required() || self.generation != round.generation {
            return Ok(Some(PolicyChanged));
        }
        if space.row.archived_at.is_some() {
            return Ok(Some(SpaceArchived));
        }
        if item.state_cat == ObjCategory::Canceled {
            return Ok(Some(Canceled));
        }
        let controller = self
            .eligible(obj, space, item, &round.reviewer, &item.review_contributors)
            .await?;
        if controller.as_ref() != Some(&round.reviewer_controller) {
            return Ok(Some(Ineligible));
        }
        if check_material && obj.material(item).await? != round.material {
            return Ok(Some(MaterialChanged));
        }
        Ok(None)
    }
}

impl Objectives {
    pub(in crate::engine) fn review_facts(&self) -> Res<&dyn ReviewHost> {
        self.host
            .review_host()
            .ok_or_else(|| err(ErrorCode::Unavailable, "review identities unavailable"))
    }

    fn home_reviewer(&self, input: &str) -> bool {
        !input.is_empty()
            && !input.starts_with("contact:")
            && input
                .split_once('/')
                .is_none_or(|(home, _)| self.host.is_home(home))
    }

    async fn home_principal(&self, id: &str) -> Res<Option<ReviewPrincipal>> {
        if id == "system" || !self.home_reviewer(id) {
            return Ok(None);
        }
        let p = self
            .review_facts()?
            .principal_facts(id)
            .await
            .map_err(lookup_error)?;
        Ok(p.filter(|p| {
            p.view.id == id
                && p.view
                    .address
                    .as_deref()
                    .is_none_or(|a| self.home_reviewer(a))
        }))
    }

    pub(in crate::engine) async fn reviewer_input(&self, ctx: &Ctx, input: &str) -> Res<String> {
        let missing = || err(ErrorCode::NotFound, "no such principal");
        let input = js_trim(input);
        if !self.home_reviewer(input) {
            return Err(missing());
        }
        let id = if input == "me" {
            ctx.caller.principal.clone()
        } else {
            self.review_facts()?
                .resolve_home(&ctx.caller, input)
                .await
                .map_err(lookup_error)?
                .ok_or_else(missing)?
        };
        self.home_principal(&id).await?.ok_or_else(missing)?;
        Ok(id)
    }

    #[allow(dead_code)]
    pub(in crate::engine) async fn resolve_policy(
        &self,
        ctx: &Ctx,
        space: &Space,
        policy: ObjReviewPolicy,
    ) -> Res<ObjReviewPolicy> {
        let ObjReviewPolicy::Required {
            reviewer,
            default_reviewer: Some(input),
        } = &policy
        else {
            return Ok(policy);
        };
        let id = self.reviewer_input(ctx, input).await?;
        let mut page = self.single_page(space).await?;
        if page.candidate(self, space, &policy, &id).await?.is_none() {
            return Err(refused("review_ineligible", "Reviewer is ineligible"));
        }
        Ok(ObjReviewPolicy::Required {
            reviewer: *reviewer,
            default_reviewer: Some(id),
        })
    }

    pub(in crate::engine) async fn add_contributors(
        &self,
        item: &ItemRow,
        change: ContributionChange<'_>,
    ) -> Res<IndexSet<String>> {
        let mut ids = item.review_contributors.clone();
        let Some(host) = self.host.review_host() else {
            if self.reviews_enabled() {
                return Err(err(ErrorCode::Unavailable, "review identities unavailable"));
            }
            return Ok(ids);
        };
        let mut holders = Vec::new();
        match change {
            ContributionChange::Before(before) => {
                for (old, new) in [(&before.owner, &item.owner), (&before.agent, &item.agent)] {
                    if old != new {
                        holders.extend([(old.as_deref(), false), (new.as_deref(), true)]);
                    }
                }
            }
            other => {
                let create = matches!(other, ContributionChange::Create);
                holders.push((item.owner.as_deref(), create));
                holders.push((item.agent.as_deref(), create));
                if !matches!(other, ContributionChange::Rebind) {
                    holders.push((Some(item.creator.as_str()), create));
                }
                if matches!(other, ContributionChange::Request) {
                    holders.push((item.last_agent.as_deref(), false));
                }
            }
        }
        for (principal, incoming) in holders {
            let Some(principal) = principal else { continue };
            if let Some(controller) = contribution_controller(host, principal).await? {
                ids.insert(controller);
            } else if incoming {
                ids.insert(UNKNOWN_CONTROLLER.into());
            }
        }
        Ok(ids)
    }

    pub(in crate::engine) async fn save_contributors(
        &self,
        _write: &ReviewWrite,
        item: &mut ItemRow,
        ids: IndexSet<String>,
    ) -> Res<()> {
        let prior = &item.review_contributors;
        if !ids.iter().take(prior.len()).eq(prior.iter()) {
            return Err(sql::storage("lost review contributors"));
        }
        if ids.len() != prior.len() {
            self.sql
                .all(
                    "UPDATE obj_items SET review_contributors = ? WHERE id = ?",
                    &sql_args![contributor_text(&ids), &item.id],
                )
                .await?;
            item.review_contributors = ids;
        }
        Ok(())
    }

    async fn single_page(&self, space: &Space) -> Res<ReviewPage> {
        let mut page = ReviewPage {
            generation: self.generation(space).await?,
            ..Default::default()
        };
        for row in self
            .sql
            .all(
                "SELECT principal, role, tree FROM obj_members WHERE space = ?",
                &sql_args![&space.row.id],
            )
            .await?
        {
            page.add_member(&row)?;
        }
        Ok(page)
    }

    #[allow(dead_code)]
    pub(in crate::engine) async fn eligible_controller(
        &self,
        _write: &ReviewWrite,
        space: &Space,
        item: &ItemRow,
        reviewer: &str,
        ids: &IndexSet<String>,
    ) -> Res<Option<String>> {
        self.single_page(space)
            .await?
            .eligible(self, space, item, reviewer, ids)
            .await
    }

    pub(in crate::engine) async fn dismissal(
        &self,
        _write: &ReviewWrite,
        space: &Space,
        item: &ItemRow,
        round: &ReviewRow,
        check_material: bool,
    ) -> Res<Option<ObjReviewDismissal>> {
        self.single_page(space)
            .await?
            .dismissal(self, space, item, round, check_material)
            .await
    }

    pub(in crate::engine) async fn dismiss(
        &self,
        _write: &ReviewWrite,
        ctx: &mut Ctx,
        space: &Space,
        item: &ItemRow,
        round: &ReviewRow,
        reason: ObjReviewDismissal,
    ) -> Res<()> {
        let row = sql::one(
            self.sql(),
            "UPDATE obj_reviews SET state = 'dismissed', dismissal = ?, dismissed_at = ?
             WHERE id = ? AND used_version IS NULL AND state IN ('requested', 'approved') RETURNING *",
            &sql_args![reason.as_str(), self.host.now(), &round.id],
        ).await?;
        if let Some(row) = row {
            let dismissed = ReviewRow::from_row(&row)?;
            self.review_change(ctx, space, item, Some(round), (&dismissed).into())
                .await?;
        }
        Ok(())
    }

    #[allow(dead_code)]
    pub(in crate::engine) async fn reconcile_item(
        &self,
        write: &ReviewWrite,
        ctx: &mut Ctx,
        space: &Space,
        item: &ItemRow,
    ) -> Res<()> {
        if space.review.required()
            && let Some(round) = self
                .latest_review(item)
                .await?
                .filter(ReviewRow::outstanding)
            && let Some(reason) = self.dismissal(write, space, item, &round, true).await?
        {
            self.dismiss(write, ctx, space, item, &round, reason)
                .await?;
        }
        Ok(())
    }

    async fn review_page(&self, rounds: &[ReviewRow]) -> Res<HashMap<String, (Space, ReviewPage)>> {
        let ids: IndexSet<_> = rounds.iter().map(|r| r.space.as_str()).collect();
        let ids = SqlValue::json_list(&ids.into_iter().collect::<Vec<_>>());
        let mut pages = HashMap::new();
        for row in self
            .sql
            .all(
                "SELECT s.*, IFNULL(p.generation, 0) AS generation FROM obj_spaces s
             LEFT JOIN obj_review_policy p ON p.space = s.id
             WHERE s.id IN (SELECT value FROM json_each(?))",
                std::slice::from_ref(&ids),
            )
            .await?
        {
            let space = Space::from_row(&row)?;
            let page = ReviewPage {
                generation: rows::nonnegative(&row, "generation")?,
                ..Default::default()
            };
            pages.insert(space.row.id.clone(), (space, page));
        }
        for row in self
            .sql
            .all(
                "SELECT space, principal, role, tree FROM obj_members
             WHERE space IN (SELECT value FROM json_each(?))",
                &[ids],
            )
            .await?
        {
            let (_, page) = pages
                .get_mut(&row.str("space")?)
                .ok_or_else(|| spaces::gone("space"))?;
            page.add_member(&row)?;
        }
        Ok(pages)
    }

    /// Dismissal and eligibility depend only on the item (agent, last_agent, owner), contributors,
    /// round, policy and endpoint directory. The directory stays fixed until the batch's deletes.
    /// If a rule reads other mutable state, recompute the plan per controller.
    pub(in crate::engine) async fn retirement_items(
        &self,
        ids: &[String],
    ) -> Res<Vec<Option<Vec<String>>>> {
        let scopes = self
            .review_facts()?
            .controller_scopes(ids)
            .await
            .map_err(lookup_error)?;
        if scopes.len() != ids.len() {
            return Err(sql::storage("incomplete controller scopes"));
        }
        let mut slots = HashMap::<String, Vec<usize>>::new();
        let mut items = vec![Some(Vec::new()); ids.len()];
        // An earlier release already reconciles any item whose agent or last agent changes.
        // Keep every matching slot for a later holder rebind, even if a parent reached it first.
        for (index, scope) in scopes.into_iter().enumerate() {
            let Some(scope) = scope else {
                // A full pass also rebinds every outstanding item's holders.
                items[index] = None;
                break;
            };
            for id in scope {
                slots.entry(id).or_default().push(index);
            }
        }
        if slots.is_empty() {
            return Ok(items);
        }
        // Scope::Identities includes the reviewer and controller from any round on the item.
        let rows = self
            .sql
            .all(
                "WITH changed AS (SELECT value AS id FROM json_each(?))
                 SELECT r.item, h.reviewer, h.reviewer_controller, i.agent, i.last_agent, i.owner
                 FROM obj_reviews r JOIN obj_reviews h ON h.item = r.item
                 LEFT JOIN obj_items i ON i.id = r.item
                 WHERE r.used_version IS NULL AND r.state IN ('requested', 'approved')
                 AND (h.reviewer IN (SELECT id FROM changed)
                      OR h.reviewer_controller IN (SELECT id FROM changed)
                      OR i.agent IN (SELECT id FROM changed)
                      OR i.last_agent IN (SELECT id FROM changed)
                      OR i.owner IN (SELECT id FROM changed))
                 ORDER BY r.item",
                &[SqlValue::json_list(&slots.keys().collect::<Vec<_>>())],
            )
            .await?;
        for row in rows {
            let item = row.str("item")?;
            for key in [
                "reviewer",
                "reviewer_controller",
                "agent",
                "last_agent",
                "owner",
            ] {
                let SqlValue::Text(id) = row.get(key) else {
                    continue;
                };
                for &index in slots.get(id).into_iter().flatten() {
                    if let Some(batch) = &mut items[index]
                        && batch.last() != Some(&item)
                    {
                        batch.push(item.clone());
                    }
                }
            }
        }
        Ok(items)
    }

    pub(in crate::engine) async fn reconcile_rounds(
        &self,
        write: &ReviewWrite,
        ctx: &mut Ctx,
        scope: Scope<'_>,
    ) -> Res<()> {
        let mut args = vec![SqlValue::from("")];
        let filter = match scope {
            Scope::All => "",
            Scope::Space(space) => {
                args.push(space.into());
                "AND r.space = ?"
            }
            Scope::Items(items) => {
                if items.is_empty() {
                    return Ok(());
                }
                args.push(SqlValue::json_list(items));
                "AND r.item IN (SELECT value FROM json_each(?))"
            }
            Scope::Identities(ids) => {
                args.push(SqlValue::json_list(ids));
                "AND r.item IN (
                    WITH changed AS (SELECT value AS id FROM json_each(?))
                    SELECT item FROM obj_reviews WHERE reviewer IN (SELECT id FROM changed)
                    UNION SELECT item FROM obj_reviews WHERE reviewer_controller IN (SELECT id FROM changed)
                    UNION SELECT id FROM obj_items WHERE agent IN (SELECT id FROM changed)
                    UNION SELECT id FROM obj_items WHERE last_agent IN (SELECT id FROM changed)
                    UNION SELECT id FROM obj_items WHERE owner IN (SELECT id FROM changed)
                )"
            }
        };
        args.push(items::RELEASE_PAGE.into());
        let query = format!(
            "SELECT r.*, p.latest_id FROM obj_reviews r
             LEFT JOIN obj_review_items p ON p.item = r.item
             WHERE r.used_version IS NULL AND r.state IN ('requested', 'approved')
             AND r.item > ? {filter} ORDER BY r.item LIMIT ?"
        );
        loop {
            let rounds = self
                .sql
                .all(&query, &args)
                .await?
                .iter()
                .map(|row| {
                    let round = ReviewRow::from_row(row)?;
                    if round.id != row.str("latest_id")? {
                        return Err(sql::storage("outstanding review is not the latest round"));
                    }
                    Ok(round)
                })
                .collect::<Res<Vec<_>>>()?;
            let Some(last) = rounds.last() else { break };
            args[0] = (&last.item).into();
            let ids: Vec<_> = rounds.iter().map(|r| r.item.as_str()).collect();
            let mut items = HashMap::new();
            for row in self
                .sql
                .all(
                    "SELECT * FROM obj_items WHERE id IN (SELECT value FROM json_each(?))",
                    &[SqlValue::json_list(&ids)],
                )
                .await?
            {
                let item = ItemRow::from_row(&row)?;
                items.insert(item.id.clone(), item);
            }
            let mut pages = self.review_page(&rounds).await?;
            for round in &rounds {
                let item = items
                    .get_mut(&round.item)
                    .filter(|i| i.space == round.space)
                    .ok_or_else(|| spaces::gone("review item"))?;
                let (space, page) = pages
                    .get_mut(&round.space)
                    .ok_or_else(|| spaces::gone("space"))?;
                if matches!(scope, Scope::All) {
                    let ids = self
                        .add_contributors(item, ContributionChange::Rebind)
                        .await?;
                    self.save_contributors(write, item, ids).await?;
                }
                if let Some(reason) = page.dismissal(self, space, item, round, false).await? {
                    Box::pin(self.dismiss(write, ctx, space, item, round, reason)).await?;
                }
            }
            if rounds.len() < items::RELEASE_PAGE as usize {
                break;
            }
        }
        Ok(())
    }

    /// Returns whether the principal has any items as agent.
    pub(in crate::engine) async fn rebind_holders(
        &self,
        write: &ReviewWrite,
        principal: &str,
    ) -> Res<bool> {
        let mut after = String::new();
        let mut assigned = false;
        loop {
            let rows = self.sql.all(
                "SELECT * FROM obj_items WHERE (agent = ? OR owner = ?) AND id > ? ORDER BY id LIMIT ?",
                &sql_args![principal, principal, &after, items::RELEASE_PAGE],
            ).await?;
            for row in &rows {
                let mut item = ItemRow::from_row(row)?;
                assigned |= item.agent.as_deref() == Some(principal);
                let ids = self
                    .add_contributors(&item, ContributionChange::Rebind)
                    .await?;
                self.save_contributors(write, &mut item, ids).await?;
                after = item.id;
            }
            if rows.len() < items::RELEASE_PAGE as usize {
                break;
            }
        }
        Ok(assigned)
    }
}
