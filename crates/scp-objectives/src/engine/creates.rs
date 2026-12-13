//! Item creation and the pending writes of consecutive issues in one batch.
use super::external::ExternalPlan;
use super::items::{Labels, Side, short_id_parts};
use super::query::today_in;
use super::*;
use indexmap::{IndexMap, IndexSet};
use std::collections::HashMap;

/// State owned by the batch future, discarded at every other mutation and before daily upkeep.
#[derive(Default)]
pub(super) struct Creates {
    pub op: usize,
    pub spaces: HashMap<String, Space>,
    pub parents: HashMap<String, ItemRow>,
    pub ranks: HashMap<(String, Option<String>), String>,
    pub labels: HashMap<String, Labels>,
    watched: HashMap<String, bool>,
    pending: Vec<Created>,
}

/// The writes of one op, including the counters as of that op.
pub(super) struct Created {
    op: usize,
    item: ItemRow,
    side: Side,
    pub external: Option<ExternalPlan>,
    cycle_day: Option<String>,
    rollup: Rollup,
    added_to: Option<String>,
    subs: Vec<SqlValue>,
    pub quiet: bool,
    pub seq: i64,
    pub events: Vec<SqlValue>,
}

/// Single calls increment all ancestors at once. A group sets each ancestor's final totals.
enum Rollup {
    Increment(Counters),
    Totals(Vec<(String, Counters)>),
}

async fn insert_subs(sql: &dyn ObjSql, args: &[SqlValue]) -> Res<()> {
    sql::insert_rows(
        sql,
        "obj_subs",
        &["target", "principal", "space", "at"],
        args,
        true,
    )
    .await
}

pub(super) async fn insert_events(sql: &dyn ObjSql, args: &[SqlValue]) -> Res<()> {
    sql::insert_rows(
        sql,
        "obj_events",
        &[
            "space", "seq", "id", "at", "actor", "item", "type", "changes", "record", "summary",
        ],
        args,
        false,
    )
    .await
}

impl Creates {
    /// These fields need no item or record lookups beyond the parent and the space's labels.
    pub fn accepts(method: &str, p: &Params) -> bool {
        method == "obj_create"
            && p.get("kind").and_then(Value::as_str) == Some("issue")
            && p.get("parent").is_none_or(|v| {
                v.is_null()
                    || v.as_str()
                        .map(js_trim)
                        .is_some_and(|s| s.starts_with("obj_") || short_id_parts(s).is_some())
            })
            && p.keys().all(|k| {
                matches!(
                    k.as_str(),
                    "kind"
                        | "space"
                        | "parent"
                        | "title"
                        | "body"
                        | "priority"
                        | "state"
                        | "labels"
                        | "estimate"
                        | "due"
                        | "owner"
                        | "agent"
                        | "subscribe"
                        | "archived"
                        | "rank"
                        | "slug"
                )
            })
    }

    /// A parent by short id, including issues inserted earlier in this run.
    pub fn by_number(&self, key: &str, number: i64) -> Option<&ItemRow> {
        self.parents.values().find(|row| {
            row.number == number
                && self
                    .spaces
                    .get(&row.space)
                    .is_some_and(|s| s.row.key == key)
        })
    }

    /// Keep the order of floating point additions, including any fractional points already stored.
    async fn bump(&mut self, obj: &Objectives, item: &ItemRow) -> Res<Vec<(String, Counters)>> {
        let delta = contribution(item.kind, item.archived_at, item.state_cat, item.estimate);
        if delta == ZERO {
            return Ok(Vec::new());
        }
        let above: Vec<_> = item
            .path_ids()
            .into_iter()
            .filter(|id| *id != item.id)
            .collect();
        let missing: Vec<_> = above
            .iter()
            .copied()
            .filter(|id| !self.parents.contains_key(*id))
            .collect();
        if !missing.is_empty() {
            for row in obj
                .sql
                .all(
                    "SELECT * FROM obj_items WHERE id IN (SELECT value FROM json_each(?))",
                    &[SqlValue::json_list(&missing)],
                )
                .await?
            {
                let row = ItemRow::from_row(&row)?;
                self.parents.insert(row.id.clone(), row);
            }
        }
        let mut totals = Vec::new();
        for id in above {
            if let Some(r) = self.parents.get_mut(id) {
                let next = add(counters_of(r), delta, 1.0);
                [
                    r.r_issues,
                    r.r_completed,
                    r.r_started,
                    r.r_canceled,
                    r.p_total,
                    r.p_completed,
                    r.p_started,
                    r.p_canceled,
                ] = next;
                totals.push((id.to_owned(), next));
            }
        }
        Ok(totals)
    }

    /// Only the actor subscribes to an unwatched item. Any other audience uses the ordinary subscription query.
    async fn quiet(
        &mut self,
        obj: &Objectives,
        ctx: &Ctx,
        space: &str,
        subscribers: &IndexSet<String>,
    ) -> Res<bool> {
        if subscribers.iter().any(|s| *s != ctx.caller.principal) {
            return Ok(false);
        }
        if let Some(&watched) = self.watched.get(space) {
            return Ok(!watched);
        }
        let watched = sql::one(
            obj.sql(),
            "SELECT 1 FROM obj_subs WHERE target = ? AND principal != ? LIMIT 1",
            &sql_args![space, &ctx.caller.principal],
        )
        .await?
        .is_some();
        self.watched.insert(space.to_owned(), watched);
        Ok(!watched)
    }

    /// Publish this op's row, rank and counters to the next op.
    pub fn push(&mut self, space: &Space, create: Created) {
        let item = &create.item;
        let cached = self
            .spaces
            .entry(item.space.clone())
            .or_insert_with(|| space.clone());
        cached.row.seq = create.seq;
        cached.row.next_number = item.number + 1;
        self.ranks
            .insert((item.space.clone(), item.parent.clone()), item.rank.clone());
        self.parents.insert(item.id.clone(), item.clone());
        self.pending.push(create);
    }

    /// A failed group rolls back to its savepoint. Reapply the same rows separately to locate a failing op.
    pub async fn flush(&mut self, obj: &Objectives) -> Res<()> {
        let op = self.op;
        let batch = std::mem::take(self);
        self.op = op;
        let rows = &batch.pending;
        let Some(first) = rows.first() else {
            return Ok(());
        };
        if rows.len() == 1 {
            self.op = first.op;
            write(obj, rows).await?;
        } else {
            let result = obj
                .sql
                .transaction(Box::pin(async {
                    write(obj, rows).await?;
                    Ok(Value::Null)
                }))
                .await;
            if result.is_err() {
                for row in rows {
                    self.op = row.op;
                    write(obj, std::slice::from_ref(row)).await?;
                }
            }
        }
        self.op = op;
        Ok(())
    }
}

impl Created {
    /// Resolve all writes before the events. Their audience must see the new subscriptions.
    #[allow(clippy::too_many_arguments)]
    pub async fn prepare(
        obj: &Objectives,
        ctx: &Ctx,
        space: &Space,
        item: ItemRow,
        side: Side,
        external: Option<ExternalPlan>,
        subscribers: &IndexSet<String>,
        batch: Option<&mut Creates>,
    ) -> Res<Self> {
        let added_to = item.parent.clone().filter(|_| !space.review.required());
        let (op, rollup, quiet, seq) = if let Some(batch) = batch {
            if let Some(parent) = &added_to {
                let row = batch
                    .parents
                    .get_mut(parent)
                    .ok_or_else(|| sql::storage("missing parent"))?;
                row.child_epoch = row
                    .child_epoch
                    .checked_add(1)
                    .ok_or_else(|| sql::storage("child epoch overflow"))?;
            }
            (
                batch.op,
                Rollup::Totals(batch.bump(obj, &item).await?),
                batch.quiet(obj, ctx, &item.space, subscribers).await?,
                space.row.seq,
            )
        } else {
            let delta = contribution(item.kind, item.archived_at, item.state_cat, item.estimate);
            // Resolving record and initiative references can run daily upkeep.
            let seq = obj.space_fresh(&item.space).await?.row.seq;
            (0, Rollup::Increment(delta), false, seq)
        };
        let cycle_day = item
            .cycle
            .as_ref()
            .map(|_| today_in(&space.row.timezone, item.updated_at))
            .transpose()?;
        let mut subs = Vec::new();
        for s in subscribers {
            subs.extend(sql_args![&item.id, s, &item.space, obj.host.now()]);
        }
        if !quiet {
            insert_subs(obj.sql(), &subs).await?;
            subs.clear();
        }
        Ok(Self {
            op,
            item,
            side,
            external,
            cycle_day,
            rollup,
            added_to,
            subs,
            quiet,
            seq,
            events: Vec::new(),
        })
    }
}

/// One insert per table or page, one update per affected space and ancestor.
pub(super) async fn write(obj: &Objectives, rows: &[Created]) -> Res<()> {
    let mut spaces = IndexMap::new();
    let mut above = IndexMap::new();
    let mut epochs = IndexMap::<&str, i64>::new();
    let mut items = Vec::new();
    let mut labels = Vec::new();
    let mut subs = Vec::new();
    let mut events = Vec::new();
    for row in rows {
        let item = &row.item;
        spaces.insert(&item.space, (item.number + 1, row.seq));
        if let Rollup::Totals(totals) = &row.rollup {
            if let Some(parent) = &row.added_to {
                *epochs.entry(parent).or_default() += 1;
            }
            for (id, counters) in totals {
                above.insert(id.as_str(), *counters);
            }
        }
        items.push(item);
        for label in &row.side.labels {
            labels.extend(sql_args![&item.id, label, &item.space]);
        }
        subs.extend_from_slice(&row.subs);
        events.extend_from_slice(&row.events);
    }
    for (space, (next, seq)) in spaces {
        obj.sql
            .all(
                "UPDATE obj_spaces SET next_number = ?, seq = ? WHERE id = ?",
                &sql_args![next, seq, space],
            )
            .await?;
    }
    let sql = obj.sql();
    obj.insert_items(&items).await?;
    sql::insert_rows(
        sql,
        "obj_item_labels",
        &["item", "label", "space"],
        &labels,
        false,
    )
    .await?;
    for row in rows {
        obj.insert_initiatives(&row.item.id, &row.side.initiatives)
            .await?;
        if let Some(plan) = &row.external {
            obj.apply_external(plan).await?;
        }
    }
    obj.insert_terms(&items).await?;
    for row in rows {
        let item = &row.item;
        if let Rollup::Increment(delta) = &row.rollup {
            obj.bump_with_parent(&item.path, &item.id, *delta, row.added_to.as_deref())
                .await?;
        }
        if let (Some(cycle), Some(day)) = (&item.cycle, &row.cycle_day) {
            obj.note_cycle_add(cycle, item.estimate.unwrap_or(1.0), day)
                .await?;
        }
    }
    for (id, c) in above {
        sql.all(
            "UPDATE obj_items SET r_issues = ?, r_completed = ?, r_started = ?, r_canceled = ?,
             p_total = ?, p_completed = ?, p_started = ?, p_canceled = ?,
             child_epoch = child_epoch + ? WHERE id = ?",
            &sql_args![
                c[0] as i64,
                c[1] as i64,
                c[2] as i64,
                c[3] as i64,
                c[4],
                c[5],
                c[6],
                c[7],
                epochs.shift_remove(id).unwrap_or_default(),
                id
            ],
        )
        .await?;
    }
    for (id, delta) in epochs {
        sql.all(
            "UPDATE obj_items SET child_epoch = child_epoch + ? WHERE id = ?",
            &sql_args![delta, id],
        )
        .await?;
    }
    insert_subs(sql, &subs).await?;
    insert_events(sql, &events).await
}
