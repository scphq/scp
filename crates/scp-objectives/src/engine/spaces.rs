//! Spaces, roles and membership.
use super::query::{is_date, timestamp_ms, today_in, valid_timezone};
use super::*;
use crate::types::{
    ObjAccess, ObjAgentsEdit, ObjCounts, ObjCycleSettings, ObjEventType, ObjMember,
    ObjReviewPolicy, ObjSpaceSettings, ObjSpaceView,
};
use indexmap::IndexMap;

const RESERVED_SLUGS: &[&str] = &["local", "me", "relay", "inbox", "views", "all"];

/// `SPACE_SLUG`: `^[a-z0-9][a-z0-9-]{0,31}$`.
pub fn space_slug_ok(s: &str) -> bool {
    let b = s.as_bytes();
    !b.is_empty()
        && b.len() <= 32
        && (b[0].is_ascii_lowercase() || b[0].is_ascii_digit())
        && b[1..]
            .iter()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'-')
}

/// `SPACE_KEY`: `^[A-Z][A-Z0-9]{0,9}$`.
pub fn space_key_ok(s: &str) -> bool {
    let b = s.as_bytes();
    !b.is_empty()
        && b.len() <= 10
        && b[0].is_ascii_uppercase()
        && b[1..]
            .iter()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit())
}

pub(crate) fn role_rank(r: ObjRole) -> u8 {
    match r {
        ObjRole::Guest => 1,
        ObjRole::Member => 2,
        ObjRole::Admin => 3,
    }
}

/// A row that must exist because this call just read or wrote it.
pub(crate) fn gone(what: &str) -> RelayError {
    sql::storage(format!("{what} vanished"))
}

/// `{from, to}` of a change.
pub(crate) fn change(from: Value, to: Value) -> Value {
    json!({ "from": from, "to": to })
}

fn access_of(v: Option<&Value>) -> Res<ObjAccess> {
    match v.and_then(Value::as_str) {
        Some("private") => Ok(ObjAccess::Private),
        Some("org_read") => Ok(ObjAccess::OrgRead),
        Some("org_write") => Ok(ObjAccess::OrgWrite),
        _ => Err(invalid("access is private, org_read or org_write")),
    }
}

fn days_1_365(v: &Value) -> Option<u32> {
    js_int(v)
        .filter(|n| (1..=365).contains(n))
        .map(|n| n as u32)
}

fn settings_of(
    value: Option<&Value>,
    base: &ObjSpaceSettings,
    states: &[crate::types::ObjState],
) -> Res<ObjSpaceSettings> {
    let Some(Value::Object(value)) = value else {
        return Err(invalid("settings is an object"));
    };
    let mut out = base.clone();
    for (k, v) in value {
        match k.as_str() {
            "review" => out.review = Some(review::parse_policy(v)?),
            "agents_edit" => {
                out.agents_edit = match v.as_str() {
                    Some("own") => ObjAgentsEdit::Own,
                    Some("all") => ObjAgentsEdit::All,
                    _ => return Err(invalid("agents_edit is own or all")),
                }
            }
            "notify_ancestors" => {
                let Value::Bool(b) = v else {
                    return Err(invalid("notify_ancestors is a boolean"));
                };
                out.notify_ancestors = *b;
            }
            "update_stale_days" => {
                out.update_stale_days =
                    days_1_365(v).ok_or_else(|| invalid("update_stale_days is 1 to 365"))?;
            }
            "repo" => {
                out.repo = match v {
                    Value::Null => None,
                    Value::String(s) if !js_trim(s).is_empty() && js_len(s) <= 256 => {
                        Some(js_trim(s).to_owned())
                    }
                    _ => {
                        return Err(invalid("repo is owner/name or a URL prefix, or null"));
                    }
                }
            }
            "chat_retention_days" => {
                out.chat_retention_days =
                    days_1_365(v).ok_or_else(|| invalid("chat_retention_days is 1 to 365"))?;
            }
            "pr_source" => {
                out.pr_source = match v {
                    Value::Null => None,
                    Value::String(s) if s == "gh" => Some("gh".into()),
                    Value::String(s) if s == "none" => None,
                    _ => return Err(invalid("pr_source is gh or none")),
                }
            }
            "mirrors" => out.mirrors = super::external::mirrors_of(v)?,
            "fleet" => {
                let Value::Bool(b) = v else {
                    return Err(invalid("fleet is a boolean"));
                };
                out.fleet = *b;
            }
            "default_state" | "triage_state" => {
                let Some(id) = v.as_str().filter(|id| states.iter().any(|s| s.id == *id)) else {
                    return Err(invalid(format!("{k} names no state of the space")));
                };
                if k == "default_state" {
                    out.default_state = id.to_owned();
                } else {
                    out.triage_state = id.to_owned();
                }
            }
            _ => return Err(invalid(format!("unknown setting {k}"))),
        }
    }
    Ok(out)
}

fn cycle_settings(value: Option<&Value>) -> Res<Option<ObjCycleSettings>> {
    let value = match value {
        Some(Value::Null) => return Ok(None),
        Some(Value::Object(m)) => m,
        _ => {
            return Err(invalid(
                "cycles is {weeks, starts_on, upcoming?, rollover?} or null",
            ));
        }
    };
    let weeks = value
        .get("weeks")
        .and_then(js_int)
        .filter(|w| (1..=8).contains(w))
        .ok_or_else(|| invalid("cycles.weeks is 1 to 8"))?;
    let starts_on = match value.get("starts_on") {
        Some(Value::String(s))
            if is_date(s) && timestamp_ms(&format!("{s}T00:00:00Z")).is_some() =>
        {
            s.clone()
        }
        _ => return Err(invalid("cycles.starts_on is a date")),
    };
    let upcoming = match value.get("upcoming") {
        None | Some(Value::Null) => 2,
        Some(v) => js_int(v)
            .filter(|u| (0..=6).contains(u))
            .ok_or_else(|| invalid("cycles.upcoming is 0 to 6"))?,
    };
    let rollover = match value.get("rollover") {
        None | Some(Value::Null) => true,
        Some(Value::Bool(b)) => *b,
        Some(_) => return Err(invalid("cycles.rollover is a boolean")),
    };
    Ok(Some(ObjCycleSettings {
        weeks: weeks as u32,
        starts_on,
        upcoming: upcoming as u32,
        rollover,
    }))
}

/// `validTimezone(tz)`: an IANA name or a fixed offset, as `Intl.DateTimeFormat` takes it.
pub(crate) fn valid_tz(tz: &Value) -> Res<String> {
    let Value::String(tz) = tz else {
        return Err(invalid("timezone is an IANA name"));
    };
    if !valid_timezone(tz) {
        return Err(invalid(format!("{tz} is not a time zone")));
    }
    Ok(tz.clone())
}

fn to_json<T: serde::Serialize>(v: &T) -> Res<Value> {
    serde_json::to_value(v).map_err(|e| sql::storage(format!("serialize: {e}")))
}

fn from_json<T: serde::de::DeserializeOwned>(v: Value) -> Res<T> {
    serde_json::from_value(v).map_err(|e| sql::storage(format!("deserialize: {e}")))
}

impl Objectives {
    pub(crate) async fn space_by_id(&self, id: &str) -> Res<Option<Space>> {
        sql::one(
            self.sql(),
            "SELECT * FROM obj_spaces WHERE id = ?",
            &sql_args![id],
        )
        .await?
        .map(|r| Space::from_row(&r))
        .transpose()
    }

    pub(crate) async fn space_by_slug(&self, slug: &str) -> Res<Option<Space>> {
        sql::one(
            self.sql(),
            "SELECT * FROM obj_spaces WHERE slug = ?",
            &sql_args![slug],
        )
        .await?
        .map(|r| Space::from_row(&r))
        .transpose()
    }

    /// A space that must exist: it was read or written earlier in this call.
    pub(crate) async fn space_fresh(&self, id: &str) -> Res<Space> {
        self.space_by_id(id).await?.ok_or_else(|| gone("space"))
    }

    pub fn space_address(&self, space: &Space) -> String {
        format!("{}/{}", self.host.home(), space.row.slug)
    }

    /// A space by id, address or slug, visible to the caller.
    pub(crate) fn space<'b>(
        &'b self,
        ctx: &'b mut Ctx,
        reference: &'b Value,
    ) -> BoxFuture<'b, Res<(Space, ObjRole)>> {
        Box::pin(self.space_now(ctx, reference, None))
    }

    pub(super) async fn space_now(
        &self,
        ctx: &mut Ctx,
        reference: &Value,
        creates: Option<&mut creates::Creates>,
    ) -> Res<(Space, ObjRole)> {
        let text = match reference {
            Value::String(s) if !js_trim(s).is_empty() => js_trim(s).to_owned(),
            _ => {
                return Err(invalid(
                    "space is an address like local/<space> or <org>/<space>",
                ));
            }
        };
        let space = if text.starts_with("spc_") {
            match creates.as_ref().and_then(|b| b.spaces.get(&text)) {
                Some(space) => Some(space.clone()),
                None => self.space_by_id(&text).await?,
            }
        } else {
            let parts: Vec<&str> = text.split('/').collect();
            if parts.len() > 2 || (parts.len() == 2 && !self.host.is_home(parts[0])) {
                return Err(err(ErrorCode::NotFound, format!("no space {text}")));
            }
            let slug = parts[parts.len() - 1];
            match creates
                .as_ref()
                .and_then(|b| b.spaces.values().find(|s| s.row.slug == slug))
            {
                Some(space) => Some(space.clone()),
                None => self.space_by_slug(slug).await?,
            }
        };
        let role = match &space {
            Some(s) => self.role_of(&ctx.caller, s).await?,
            None => None,
        };
        let (Some(space), Some(role)) = (space, role) else {
            return Err(err(ErrorCode::NotFound, format!("no space {text}")));
        };
        ctx.touch(&space.row.id);
        if ctx.in_tx
            && space.row.checked_on.as_deref()
                != Some(today_in(&space.row.timezone, self.host.now())?.as_str())
        {
            if let Some(batch) = creates {
                batch.flush(self).await?;
            }
            self.maintain(ctx, &space).await?;
            return Ok((self.space_fresh(&space.row.id).await?, role));
        }
        Ok((space, role))
    }

    /// The caller's effective role in a space, `None` when it cannot see it.
    pub async fn role_of(&self, caller: &ObjCaller, space: &Space) -> Res<Option<ObjRole>> {
        if caller.steward {
            return Ok(Some(ObjRole::Admin));
        }
        let mut best = match space.row.access {
            ObjAccess::OrgWrite => Some(ObjRole::Member),
            ObjAccess::OrgRead => Some(ObjRole::Guest),
            ObjAccess::Private => None,
        };
        let mut bump = |r: ObjRole| {
            if best.is_none_or(|b| role_rank(r) > role_rank(b)) {
                best = Some(r);
            }
        };
        let direct = sql::one(
            self.sql(),
            "SELECT role FROM obj_members WHERE space = ? AND principal = ?",
            &sql_args![&space.row.id, &caller.principal],
        )
        .await?;
        if let Some(r) = direct {
            bump(parse_role(&r.str("role")?)?);
        }
        if caller.kind == ObjCallerKind::Agent {
            let above = self.host.ancestors(&caller.principal).await;
            if !above.is_empty() {
                for r in self
                    .sql
                    .all(
                        "SELECT role FROM obj_members WHERE space = ? AND tree = 1 AND principal IN (SELECT value FROM json_each(?))",
                        &sql_args![&space.row.id, SqlValue::json_list(&above)],
                    )
                    .await?
                {
                    bump(parse_role(&r.str("role")?)?);
                }
            }
        }
        Ok(best)
    }

    /// Whether a principal (not a caller) holds any role in a space.
    pub(crate) async fn principal_role(
        &self,
        principal: &str,
        space: &Space,
    ) -> Res<Option<ObjRole>> {
        let Some(info) = self.host.principal(principal).await else {
            return Ok(None);
        };
        let kind = match info.kind {
            ObjPrincipalKind::Agent => ObjCallerKind::Agent,
            ObjPrincipalKind::Member => ObjCallerKind::Member,
            _ => ObjCallerKind::Human,
        };
        let steward = kind != ObjCallerKind::Agent && self.host.steward(principal).await;
        self.role_of(
            &ObjCaller {
                principal: principal.to_owned(),
                kind,
                steward,
                read_only: false,
            },
            space,
        )
        .await
    }

    /// The spaces the caller can see, with its role.
    pub async fn visible_spaces(
        &self,
        caller: &ObjCaller,
        include_archived: bool,
    ) -> Res<Vec<(Space, ObjRole)>> {
        let q = if include_archived {
            "SELECT * FROM obj_spaces ORDER BY slug LIMIT ?"
        } else {
            "SELECT * FROM obj_spaces WHERE archived_at IS NULL ORDER BY slug LIMIT ?"
        };
        let rows = self
            .sql
            .all(q, &sql_args![(self.limits.obj_spaces_max * 4) as i64])
            .await?;
        let mut out = Vec::new();
        for row in rows {
            let space = Space::from_row(&row)?;
            if let Some(role) = self.role_of(caller, &space).await? {
                out.push((space, role));
            }
        }
        Ok(out)
    }

    /// Whether a caller may see a space, for live watchers.
    pub async fn sees(&self, caller: &ObjCaller, space_id: &str) -> Res<bool> {
        Ok(match self.space_by_id(space_id).await? {
            Some(s) => self.role_of(caller, &s).await?.is_some(),
            None => false,
        })
    }

    pub(crate) async fn spaces(&self, ctx: &mut Ctx, p: &Params) -> Res<Value> {
        let list = match p.get("space") {
            Some(space) => vec![self.space(ctx, space).await?],
            None => {
                let caller = ctx.caller.clone();
                self.visible_spaces(
                    &caller,
                    p.get("include_archived") == Some(&Value::Bool(true)),
                )
                .await?
            }
        };
        let mut principals: Vec<String> = Vec::new();
        let mut spaces = Vec::new();
        for (space, role) in list {
            self.maintain(ctx, &space).await?;
            let view = self
                .space_view_with_reviews(
                    &self.space_fresh(&space.row.id).await?,
                    Some(role),
                    p.get("reviews") == Some(&Value::Bool(true)),
                )
                .await?;
            if let Some(ObjReviewPolicy::Required {
                default_reviewer: Some(id),
                ..
            }) = &view.settings.review
            {
                principals.push(id.clone());
            }
            for m in view.members.iter().flatten() {
                principals.push(m.principal.clone());
            }
            principals.push(view.created_by.clone());
            spaces.push(view);
        }
        Ok(json!({
            "spaces": to_json(&spaces)?,
            "principals": to_json(&self.principal_map(principals).await?)?,
        }))
    }

    pub async fn space_view(&self, space: &Space, role: Option<ObjRole>) -> Res<ObjSpaceView> {
        self.space_view_with_reviews(space, role, false).await
    }

    async fn space_view_with_reviews(
        &self,
        space: &Space,
        role: Option<ObjRole>,
        reviews: bool,
    ) -> Res<ObjSpaceView> {
        let counts_q = match self.sql.dialect() {
            Dialect::Sqlite => {
                "SELECT COUNT(*) AS n, SUM(state_cat NOT IN ('completed', 'canceled')) AS open FROM obj_items WHERE space = ? AND archived_at IS NULL"
            }
            Dialect::Postgres => {
                "SELECT COUNT(*) AS n, SUM(CASE WHEN state_cat NOT IN ('completed', 'canceled') THEN 1 ELSE 0 END) AS open FROM obj_items WHERE space = ? AND archived_at IS NULL"
            }
        };
        let counts = sql::one(self.sql(), counts_q, &sql_args![&space.row.id])
            .await?
            .ok_or_else(|| gone("count"))?;
        let labels = self
            .sql
            .all(
                "SELECT * FROM obj_records WHERE space = ? AND type = 'label' AND archived_at IS NULL ORDER BY position, id LIMIT 501",
                &sql_args![&space.row.id],
            )
            .await?;
        let today = today_in(&space.row.timezone, self.host.now())?;
        let mut current = None;
        for r in self
            .sql
            .all(
                "SELECT * FROM obj_records WHERE space = ? AND type = 'cycle' AND archived_at IS NULL",
                &sql_args![&space.row.id],
            )
            .await?
        {
            let r = RecordRow::from_row(&r)?;
            let d = r.data()?;
            let within = matches!(
                (d.get("starts_on"), d.get("ends_on")),
                (Some(Value::String(a)), Some(Value::String(b))) if a.as_str() <= today.as_str() && today.as_str() <= b.as_str()
            );
            if within {
                current = Some(r);
                break;
            }
        }
        let mut states = space.st.clone();
        states.sort_by(|a, b| a.position.total_cmp(&b.position));
        let mut label_views = Vec::new();
        for r in labels.iter().take(500) {
            label_views.push(from_json(self.label_view(&RecordRow::from_row(r)?).await?)?);
        }
        let current_cycle = match &current {
            Some(r) => Some(from_json(self.cycle_view(r, space).await?)?),
            None => None,
        };
        let members = if role == Some(ObjRole::Admin) {
            let mut out = Vec::new();
            for m in self
                .sql
                .all(
                    "SELECT * FROM obj_members WHERE space = ? ORDER BY added_at, principal",
                    &sql_args![&space.row.id],
                )
                .await?
            {
                out.push(ObjMember {
                    principal: m.str("principal")?,
                    role: parse_role(&m.str("role")?)?,
                    tree: m.int("tree")? == 1,
                    added_by: m.str("added_by")?,
                    added_at: iso_ms(m.int("added_at")?),
                });
            }
            Some(out)
        } else {
            None
        };
        let mut settings = space.set.clone();
        settings.review = reviews.then(|| space.review.clone());
        Ok(ObjSpaceView {
            id: space.row.id.clone(),
            address: self.space_address(space),
            slug: space.row.slug.clone(),
            key: space.row.key.clone(),
            name: space.row.name.clone(),
            description: space.row.description.clone(),
            access: space.row.access,
            timezone: space.row.timezone.clone(),
            cycles: space.cyc.clone(),
            settings,
            members,
            role,
            counts: ObjCounts {
                items: counts.int("n")?.max(0) as u64,
                open: counts.opt_int("open")?.unwrap_or(0).max(0) as u64,
            },
            seq: space.row.seq.max(0) as u64,
            states,
            labels: label_views,
            labels_truncated: labels.len() > 500,
            current_cycle,
            created_at: iso_ms(space.row.created_at),
            created_by: space.row.created_by.clone(),
            archived_at: iso(space.row.archived_at),
            extra: Map::new(),
        })
    }

    pub(crate) async fn space_create(&self, ctx: &mut Ctx, p: &Params) -> Res<Value> {
        let slug = p
            .get("slug")
            .and_then(Value::as_str)
            .map_or("", js_trim)
            .to_owned();
        if !space_slug_ok(&slug) || RESERVED_SLUGS.contains(&slug.as_str()) {
            return Err(invalid(
                "a space slug is lowercase letters, digits and '-', at most 32, and not local, me, relay, inbox, views or all",
            ));
        }
        let key = p
            .get("key")
            .and_then(Value::as_str)
            .map_or("", js_trim)
            .to_owned();
        if !space_key_ok(&key) {
            return Err(invalid(
                "a space key is an uppercase letter, then up to 9 uppercase letters or digits",
            ));
        }
        if sql::one(
            self.sql(),
            "SELECT 1 FROM obj_spaces WHERE slug = ?",
            &sql_args![&slug],
        )
        .await?
        .is_some()
        {
            return Err(invalid(format!("space {slug} exists")));
        }
        if sql::one(
            self.sql(),
            "SELECT 1 FROM obj_spaces WHERE key = ?",
            &sql_args![&key],
        )
        .await?
        .is_some()
        {
            return Err(invalid(format!("key {key} is taken")));
        }
        let n = sql::one(self.sql(), "SELECT COUNT(*) AS n FROM obj_spaces", &[])
            .await?
            .ok_or_else(|| gone("count"))?
            .int("n")?;
        let max = self.limits.obj_spaces_max as i64;
        if n >= max {
            return Err(err(
                ErrorCode::TooLarge,
                format!("objSpacesMax: {max} spaces, and this would be {}", n + 1),
            ));
        }
        let name = match p.get("name") {
            None => slug.clone(),
            v => str_param(v, "name", 64, false)?,
        };
        let description = match p.get("description") {
            None => String::new(),
            v => str_param(v, "description", 4096, true)?,
        };
        self.scan(&[&name, &description])?;
        let access = match p.get("access") {
            None => ObjAccess::Private,
            v => access_of(v)?,
        };
        let timezone = match p.get("timezone") {
            None => "UTC".to_owned(),
            Some(v) => valid_tz(v)?,
        };
        let cycles = match p.get("cycles") {
            None => None,
            v => cycle_settings(v)?,
        };
        let states = default_states();
        let settings = match p.get("settings") {
            None => default_settings(),
            v => settings_of(v, &default_settings(), &states)?,
        };
        if let Some(policy) = &settings.review {
            self.review_admin(ctx, ObjRole::Admin).await?;
            review::check_defaults(policy, &settings, &states)?;
        }
        let now = self.host.now();
        let id = new_id("spc", now);
        let cycles_text = match &cycles {
            Some(c) => Some(to_json(c)?.to_string()),
            None => None,
        };
        self.sql
            .all(
                "INSERT INTO obj_spaces (id, slug, key, name, description, access, timezone, cycles, settings, states, next_number, seq, checked_on, created_at, created_by, archived_at)
       VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, 1, 0, NULL, ?, ?, NULL)",
                &sql_args![
                    &id,
                    &slug,
                    &key,
                    &name,
                    &description,
                    access.as_str(),
                    &timezone,
                    cycles_text,
                    to_json(&settings)?.to_string(),
                    to_json(&states)?.to_string(),
                    now,
                    &ctx.caller.principal
                ],
            )
            .await?;
        if !ctx.caller.steward || ctx.caller.kind == ObjCallerKind::Agent {
            self.sql
                .all(
                    "INSERT INTO obj_members (space, principal, role, tree, added_by, added_at) VALUES (?, ?, 'admin', 0, ?, ?)",
                    &sql_args![&id, &ctx.caller.principal, &ctx.caller.principal, now],
                )
                .await?;
        }
        let space = self.space_fresh(&id).await?;
        let initial = self
            .resolve_policy(ctx, &space, space.review.clone())
            .await?;
        if initial != space.review {
            self.store_policy(&space, &initial).await?;
        }
        if self.reviews_enabled() {
            let write = self.review_write(ctx)?;
            self.write_generation(&write, &id, None, &initial).await?;
        } else {
            self.sql
                .all(
                    "INSERT INTO obj_review_policy (space, generation) VALUES (?, 0)",
                    &sql_args![&id],
                )
                .await?;
        }
        let changes = initial.required().then(|| {
            let mut changes = Map::new();
            changes.insert(
                "review".into(),
                change(json!(ObjReviewPolicy::None), json!(initial)),
            );
            changes
        });
        let summary = self
            .policy_summary(format!("created space {slug}"), initial.required())
            .await?;
        self.event(
            ctx,
            &space,
            None,
            ObjEventType::Space,
            changes,
            Some(json!({ "type": "space", "id": id })),
            &summary,
            None,
            &[],
        )
        .await?;
        self.maintain(ctx, &self.space_fresh(&id).await?).await?;
        to_json(
            &self
                .space_view_with_reviews(
                    &self.space_fresh(&id).await?,
                    Some(ObjRole::Admin),
                    settings.review.is_some(),
                )
                .await?,
        )
    }

    pub(crate) fn must_admin(&self, ctx: &Ctx, role: ObjRole, what: &str) -> Res<()> {
        if ctx.caller.kind == ObjCallerKind::Agent {
            return Err(err(
                ErrorCode::ScopeRefused,
                format!("an agent never may {what}: that is for the space's human admins"),
            ));
        }
        if role != ObjRole::Admin {
            return Err(err(
                ErrorCode::ScopeRefused,
                format!("only a space admin may {what}"),
            ));
        }
        Ok(())
    }

    async fn review_admin(&self, ctx: &Ctx, role: ObjRole) -> Res<()> {
        if !self.reviews_enabled() {
            return Err(invalid("unknown setting review"));
        }
        self.review_actor(ctx).await?;
        self.must_admin(ctx, role, "set review policy")
    }

    async fn policy_summary(&self, mut summary: String, enabled: bool) -> Res<String> {
        if enabled
            && self
                .review_facts()?
                .human_count()
                .await
                .map_err(lookup_error)?
                == 1
        {
            summary.push_str(". Independent review needs a second human account.");
        }
        Ok(summary)
    }

    async fn store_policy(&self, space: &Space, policy: &ObjReviewPolicy) -> Res<()> {
        self.sql
            .all(
                "UPDATE obj_spaces SET settings = ? WHERE id = ?",
                &sql_args![space.row.updated_review(policy)?, &space.row.id],
            )
            .await?;
        Ok(())
    }

    async fn reconcile_space(&self, ctx: &mut Ctx, space: &Space) -> Res<()> {
        if self.reviews_enabled() && space.review.required() {
            let write = self.review_write(ctx)?;
            Box::pin(self.reconcile_rounds(&write, ctx, Scope::Space(&space.row.id))).await?;
        }
        Ok(())
    }

    async fn update_policy(
        &self,
        ctx: &mut Ctx,
        space: &Space,
        role: ObjRole,
        value: &Value,
        reason: &Value,
    ) -> Res<Value> {
        let write = self.review_write(ctx)?;
        let reason = self.review_text(reason, "reason", 1024)?;
        let policy = self
            .resolve_policy(ctx, space, review::parse_policy(value)?)
            .await?;
        review::check_defaults(&policy, &space.set, &space.st)?;
        let before = &space.review;
        let id = &space.row.id;
        if before != &policy {
            self.store_policy(space, &policy).await?;
            self.write_generation(&write, id, Some(before), &policy)
                .await?;
            if !matches!((before, &policy),
                (ObjReviewPolicy::Required { reviewer: a, .. },
                 ObjReviewPolicy::Required { reviewer: b, .. }) if a == b)
            {
                Box::pin(self.reconcile_rounds(&write, ctx, Scope::Space(id))).await?;
            }
            let mut changes = Map::new();
            changes.insert("review".into(), change(json!(before), json!(policy)));
            changes.insert("reason".into(), change(Value::Null, reason.into()));
            let summary = self
                .policy_summary(
                    "changed review policy".into(),
                    !before.required() && policy.required(),
                )
                .await?;
            self.event(
                ctx,
                space,
                None,
                ObjEventType::Space,
                Some(changes),
                Some(json!({"type":"space","id":id})),
                &summary,
                None,
                &[],
            )
            .await?;
        }
        to_json(
            &self
                .space_view_with_reviews(&self.space_fresh(id).await?, Some(role), true)
                .await?,
        )
    }

    pub(crate) fn space_update<'b>(
        &'b self,
        ctx: &'b mut Ctx,
        p: &'b Params,
    ) -> BoxFuture<'b, Res<Value>> {
        Box::pin(self.space_update_now(ctx, p))
    }

    async fn space_update_now(&self, ctx: &mut Ctx, p: &Params) -> Res<Value> {
        let (space, role) = self
            .space(ctx, p.get("space").unwrap_or(&Value::Null))
            .await?;
        self.must_admin(ctx, role, "change a space")?;
        let Some(Value::Object(set)) = p.get("set") else {
            return Err(invalid("set is an object"));
        };
        if let Some(settings) = set.get("settings").and_then(Value::as_object)
            && let Some(value) = settings.get("review")
        {
            self.review_admin(ctx, role).await?;
            if set.len() != 1
                || settings.len() != 1
                || p.keys()
                    .any(|k| !matches!(k.as_str(), "space" | "set" | "reason"))
            {
                return Err(invalid("set only settings.review with a reason"));
            }
            return Box::pin(self.update_policy(
                ctx,
                &space,
                role,
                value,
                p.get("reason").unwrap_or(&Value::Null),
            ))
            .await;
        }
        let mut changes: IndexMap<String, Value> = IndexMap::new();
        let mut cols: IndexMap<&'static str, SqlValue> = IndexMap::new();
        for (k, v) in set {
            let from = match k.as_str() {
                "name" => {
                    cols.insert("name", str_param(Some(v), "name", 64, false)?.into());
                    Value::from(space.row.name.as_str())
                }
                "description" => {
                    cols.insert(
                        "description",
                        str_param(Some(v), "description", 4096, true)?.into(),
                    );
                    Value::from(space.row.description.as_str())
                }
                "access" => {
                    cols.insert("access", access_of(Some(v))?.as_str().into());
                    Value::from(space.row.access.as_str())
                }
                "timezone" => {
                    cols.insert("timezone", valid_tz(v)?.into());
                    Value::from(space.row.timezone.as_str())
                }
                "cycles" => {
                    let text = match cycle_settings(Some(v))? {
                        Some(c) => SqlValue::from(to_json(&c)?.to_string()),
                        None => SqlValue::Null,
                    };
                    cols.insert("cycles", text);
                    cols.insert("checked_on", SqlValue::Null);
                    space.row.cycles.clone().map_or(Value::Null, Value::from)
                }
                "settings" => {
                    let s = settings_of(Some(v), &space.set, &space.st)?;
                    review::check_defaults(&space.review, &s, &space.st)?;
                    cols.insert("settings", space.row.updated_settings(&s)?.into());
                    Value::from(space.row.settings.as_str())
                }
                "archived" => {
                    let Value::Bool(b) = v else {
                        return Err(invalid("archived is a boolean"));
                    };
                    cols.insert(
                        "archived_at",
                        if *b {
                            SqlValue::Int(space.row.archived_at.unwrap_or_else(|| self.host.now()))
                        } else {
                            SqlValue::Null
                        },
                    );
                    Value::Bool(space.row.archived_at.is_some())
                }
                _ => return Err(invalid(format!("cannot set {k} on a space"))),
            };
            changes.insert(k.clone(), change(from, v.clone()));
        }
        let text_of = |c: &str| match cols.get(c) {
            Some(SqlValue::Text(s)) => s.clone(),
            _ => String::new(),
        };
        self.scan(&[&text_of("name"), &text_of("description")])?;
        if cols.is_empty() {
            return to_json(&self.space_view(&space, Some(role)).await?);
        }
        let assigns: Vec<String> = cols.keys().map(|c| format!("{c} = ?")).collect();
        let mut args: Vec<SqlValue> = cols.values().cloned().collect();
        args.push(space.row.id.clone().into());
        self.sql
            .all(
                &format!("UPDATE obj_spaces SET {} WHERE id = ?", assigns.join(", ")),
                &args,
            )
            .await?;
        let fresh = self.space_fresh(&space.row.id).await?;
        if changes.contains_key("access") || changes.contains_key("archived") {
            self.reconcile_space(ctx, &fresh).await?;
        }
        let summary = format!(
            "changed {}",
            changes.keys().cloned().collect::<Vec<_>>().join(", ")
        );
        self.event(
            ctx,
            &fresh,
            None,
            ObjEventType::Space,
            Some(changes.into_iter().collect()),
            Some(json!({ "type": "space", "id": space.row.id })),
            &summary,
            None,
            &[],
        )
        .await?;
        self.maintain(ctx, &self.space_fresh(&space.row.id).await?)
            .await?;
        let fresh = self.space_fresh(&space.row.id).await?;
        to_json(
            &self
                .space_view(&fresh, self.role_of(&ctx.caller, &fresh).await?)
                .await?,
        )
    }

    pub(crate) async fn space_member(&self, ctx: &mut Ctx, p: &Params) -> Res<Value> {
        let (space, role) = self
            .space(ctx, p.get("space").unwrap_or(&Value::Null))
            .await?;
        self.must_admin(ctx, role, "change members")?;
        let principal = self
            .principal_input(ctx, p.get("principal"), "principal")
            .await?;
        let info = self
            .host
            .principal(&principal)
            .await
            .ok_or_else(|| gone("principal"))?;
        let now = self.host.now();
        if p.get("remove") == Some(&Value::Bool(true)) {
            let removed = self
                .sql
                .all(
                    "DELETE FROM obj_members WHERE space = ? AND principal = ? RETURNING principal",
                    &sql_args![&space.row.id, &principal],
                )
                .await?;
            if removed.is_empty() {
                return Err(err(
                    ErrorCode::NotFound,
                    format!(
                        "{} is not a member of {}",
                        info.address.as_deref().unwrap_or(&info.name),
                        self.space_address(&space)
                    ),
                ));
            }
            if self.principal_role(&principal, &space).await?.is_none() {
                self.sql
                    .all(
                        "DELETE FROM obj_subs WHERE space = ? AND principal = ?",
                        &sql_args![&space.row.id, &principal],
                    )
                    .await?;
            }
            self.reconcile_space(ctx, &space).await?;
            let mut changes = Map::new();
            changes.insert(
                "member".into(),
                change(Value::from(principal.as_str()), Value::Null),
            );
            self.event(
                ctx,
                &space,
                None,
                ObjEventType::Space,
                Some(changes),
                Some(json!({ "type": "member", "id": principal })),
                &format!("removed {}", info.name),
                None,
                &[],
            )
            .await?;
            let fresh = self.space_fresh(&space.row.id).await?;
            return to_json(
                &self
                    .space_view(&fresh, self.role_of(&ctx.caller, &fresh).await?)
                    .await?,
            );
        }
        let r = match p.get("role") {
            None | Some(Value::Null) => ObjRole::Member,
            Some(Value::String(s)) if s == "admin" => ObjRole::Admin,
            Some(Value::String(s)) if s == "member" => ObjRole::Member,
            Some(Value::String(s)) if s == "guest" => ObjRole::Guest,
            Some(_) => return Err(invalid("role is admin, member or guest")),
        };
        let tree = p.get("tree") == Some(&Value::Bool(true));
        if tree && info.kind != ObjPrincipalKind::Agent {
            return Err(invalid(
                "tree holds for an agent and its spawn descendants only",
            ));
        }
        let existing = sql::one(
            self.sql(),
            "SELECT 1 FROM obj_members WHERE space = ? AND principal = ?",
            &sql_args![&space.row.id, &principal],
        )
        .await?;
        if existing.is_none() {
            let n = sql::one(
                self.sql(),
                "SELECT COUNT(*) AS n FROM obj_members WHERE space = ?",
                &sql_args![&space.row.id],
            )
            .await?
            .ok_or_else(|| gone("count"))?
            .int("n")?;
            let max = self.limits.obj_members_max as i64;
            if n >= max {
                return Err(err(
                    ErrorCode::TooLarge,
                    format!("objMembersMax: {max} members, and this would be {}", n + 1),
                ));
            }
        }
        self.sql
            .all(
                "INSERT INTO obj_members (space, principal, role, tree, added_by, added_at) VALUES (?, ?, ?, ?, ?, ?)
       ON CONFLICT (space, principal) DO UPDATE SET role = excluded.role, tree = excluded.tree",
                &sql_args![
                    &space.row.id,
                    &principal,
                    r.as_str(),
                    i64::from(tree),
                    &ctx.caller.principal,
                    now
                ],
            )
            .await?;
        self.reconcile_space(ctx, &space).await?;
        let mut changes = Map::new();
        changes.insert(
            "member".into(),
            change(
                Value::Null,
                json!({ "principal": principal, "role": r.as_str(), "tree": tree }),
            ),
        );
        self.event(
            ctx,
            &space,
            None,
            ObjEventType::Space,
            Some(changes),
            Some(json!({ "type": "member", "id": principal })),
            &format!("{} is {}", info.name, r.as_str()),
            None,
            &[],
        )
        .await?;
        let fresh = self.space_fresh(&space.row.id).await?;
        to_json(
            &self
                .space_view(&fresh, self.role_of(&ctx.caller, &fresh).await?)
                .await?,
        )
    }
}

pub(crate) fn parse_role(s: &str) -> Res<ObjRole> {
    s.parse()
        .map_err(|_| sql::storage(format!("role holds {s:?}")))
}
