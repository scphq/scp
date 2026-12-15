//! A hub grant starts as a spend and becomes a read-only confirmation job once answered.

use scp_core::protocol::LIMITS;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use super::s;
use crate::core::{Core, integer, text};
use crate::proto::RpcError;
use crate::store::{Row, SqlValue};

pub(crate) const REFRESH_MS: i64 = 45_000;
pub(crate) const VISIBLE_MS: i64 = 60_000;

pub(super) fn spend_id(now: i64) -> String {
    format!("g_{now}_{:032x}", rand::random::<u128>())
}

#[derive(Deserialize, Serialize)]
pub(crate) struct Spend {
    pub granter: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub from_holder: Option<String>,
    pub objective: Map<String, Value>,
    pub title: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub granter_item: Option<String>,
}

#[derive(Deserialize, Serialize)]
pub(crate) struct Mapping {
    pub item: String,
    pub short_id: String,
    pub address: String,
}

#[derive(Deserialize, Serialize)]
pub(crate) struct Answer {
    pub endpoint: String,
    pub mapping: Mapping,
}

pub(crate) enum Work {
    Map(Spend),
    Confirm(Answer),
}

pub(crate) struct GrantJob {
    pub op_id: String,
    pub worker: String,
    pub holder: String,
    pub target: String,
    pub attempts: i64,
    pub expires_at: i64,
    pub work: Work,
}

impl GrantJob {
    fn read(row: &Row) -> Result<Self, RpcError> {
        let field = |key| {
            text(row, key)
                .map(str::to_owned)
                .ok_or_else(RpcError::internal)
        };
        let work = match (text(row, "spend"), text(row, "answer")) {
            (Some(spend), None) => {
                Work::Map(serde_json::from_str(spend).map_err(|_| RpcError::internal())?)
            }
            (None, Some(answer)) => {
                Work::Confirm(serde_json::from_str(answer).map_err(|_| RpcError::internal())?)
            }
            _ => return Err(RpcError::internal()),
        };
        Ok(Self {
            op_id: field("op_id")?,
            worker: field("worker")?,
            holder: field("holder")?,
            target: field("target")?,
            attempts: integer(row, "attempts").ok_or_else(RpcError::internal)?,
            expires_at: integer(row, "expires_at").ok_or_else(RpcError::internal)?,
            work,
        })
    }
}

impl Core {
    pub(super) async fn obj_queue_grant(
        &self,
        grant: &Row,
        granter: &Row,
        row: &Row,
        mut spec: Map<String, Value>,
        parent: Option<&str>,
    ) -> Result<(), RpcError> {
        let (Some(bridge), Some(holder)) = (self.bridge(), Self::mirror_holder(row)) else {
            return Ok(());
        };
        let Some(target) = bridge.grant_target(self).await? else {
            return Ok(());
        };
        let from_holder = Self::mirror_holder(granter);
        let issued = json!([target, from_holder]).to_string();
        if text(grant, "obj_bridge") != Some(issued.as_str()) {
            return Ok(());
        }
        let granter_item = if spec.get("item").filter(|v| !v.is_null()).is_some() {
            None
        } else {
            spec.remove("item");
            let (Some(item), Some(id), Some(from)) =
                (parent, text(granter, "obj_spend"), from_holder.as_deref())
            else {
                return Ok(());
            };
            let own = self
                .store
                .all(
                    "SELECT 1 AS own FROM obj_bridge_grants
                     WHERE op_id = ? AND target = ? AND holder = ?",
                    &[s(id), s(&target), s(from)],
                )
                .await?;
            if own.is_empty() {
                return Ok(());
            }
            Some(item.to_owned())
        };
        let worker = text(row, "id").ok_or_else(RpcError::internal)?;
        let handle = text(row, "handle").ok_or_else(RpcError::internal)?;
        let title = if bridge.config.redact {
            handle
        } else {
            text(row, "title")
                .or_else(|| text(grant, "title"))
                .unwrap_or(handle)
        };
        let now = bridge.grant_now();
        let op_id = spend_id(now);
        let spend = Spend {
            granter: text(grant, "issuer")
                .ok_or_else(RpcError::internal)?
                .to_owned(),
            from_holder,
            objective: spec,
            title: title.to_owned(),
            granter_item,
        };
        self.obj_atomic(async {
            self.store
                .all(
                    "INSERT INTO obj_bridge_grants
                     (op_id, worker, holder, target, spend, next_at, expires_at)
                     VALUES (?, ?, ?, ?, ?, ?, ?)",
                    &[
                        s(&op_id),
                        s(worker),
                        s(holder),
                        s(target),
                        s(json!(spend).to_string()),
                        SqlValue::Int(now),
                        SqlValue::Int(now + LIMITS.idempotency_s as i64 * 1000),
                    ],
                )
                .await?;
            self.store
                .all(
                    "UPDATE endpoints SET objective = NULL, obj_spend = ?, obj_provider = NULL
                     WHERE id = ?",
                    &[s(&op_id), s(worker)],
                )
                .await?;
            self.store
                .all(
                    "UPDATE obj_bridge_grants SET next_at = 0 WHERE worker = ? AND spend IS NULL",
                    &[s(worker)],
                )
                .await?;
            Ok(())
        })
        .await?;
        // The drain takes the core after the outer claim has committed or rolled back.
        bridge.wake_grants();
        Ok(())
    }

    pub(crate) async fn obj_grant_reconnect(
        &self,
        key: &str,
        target: Option<&str>,
    ) -> Result<(), RpcError> {
        self.obj_atomic(async {
            if let Some(target) = target {
                self.obj_state(key, Some(target)).await?;
                self.store
                    .all(
                        "UPDATE endpoints SET objective = NULL, obj_spend = NULL
                         WHERE id IN (SELECT worker FROM obj_bridge_grants WHERE target <> ?)
                         AND obj_spend IN (SELECT op_id FROM obj_bridge_grants WHERE target <> ?)",
                        &[s(target), s(target)],
                    )
                    .await?;
                self.store
                    .all(
                        "DELETE FROM obj_bridge_grants WHERE target <> ?",
                        &[s(target)],
                    )
                    .await?;
            }
            self.store
                .all("UPDATE obj_bridge_grants SET next_at = 0", &[])
                .await?;
            Ok(())
        })
        .await
    }

    /// An earlier spend blocks its worker even during backoff.
    pub(crate) async fn obj_grant_due(&self, now: i64) -> Result<Vec<GrantJob>, RpcError> {
        loop {
            let rows = self
                .store
                .all(
                    "SELECT id, op_id, worker, holder, target, attempts, expires_at, spend, answer
                     FROM obj_bridge_grants AS j WHERE next_at <= ? AND NOT EXISTS (
                         SELECT 1 FROM obj_bridge_grants AS earlier
                         WHERE earlier.worker = j.worker AND earlier.id < j.id)
                     ORDER BY next_at, id LIMIT 50",
                    &[SqlValue::Int(now)],
                )
                .await?;
            let mut jobs = Vec::with_capacity(rows.len());
            for row in &rows {
                if let Ok(job) = GrantJob::read(row) {
                    jobs.push(job);
                    continue;
                }
                let id = integer(row, "id").ok_or_else(RpcError::internal)?;
                self.obj_drop_grant(
                    text(row, "worker").ok_or_else(RpcError::internal)?,
                    text(row, "op_id").ok_or_else(RpcError::internal)?,
                )
                .await?;
                tracing::warn!(id, "objectives: dropped undecodable bridge grant");
            }
            // Removing every head may have unblocked more work for the same workers.
            if rows.is_empty() || !jobs.is_empty() {
                return Ok(jobs);
            }
        }
    }

    pub(crate) async fn obj_grant_answered(
        &self,
        job: &GrantJob,
        answer: &Answer,
    ) -> Result<(), RpcError> {
        let worker = self.by_id(&job.worker).await?;
        if worker.as_ref().and_then(|row| text(row, "obj_spend")) != Some(job.op_id.as_str()) {
            return self.obj_drop_grant(&job.worker, &job.op_id).await;
        }
        self.store
            .all(
                "UPDATE obj_bridge_grants SET spend = NULL, answer = ?, attempts = 0,
                 next_at = 0 WHERE op_id = ?",
                &[s(json!(answer).to_string()), s(&job.op_id)],
            )
            .await?;
        Ok(())
    }

    pub(crate) async fn obj_grant_confirmed(
        &self,
        job: &GrantJob,
        answer: &Answer,
        now: i64,
    ) -> Result<(), RpcError> {
        self.obj_atomic(async {
            self.store
                .all(
                    "UPDATE endpoints SET objective = ? WHERE id = ? AND obj_spend = ?",
                    &[
                        s(json!(answer.mapping).to_string()),
                        s(&job.worker),
                        s(&job.op_id),
                    ],
                )
                .await?;
            self.store
                .all(
                    "UPDATE obj_bridge_grants SET attempts = 0, next_at = ? WHERE op_id = ?",
                    &[SqlValue::Int(now + REFRESH_MS), s(&job.op_id)],
                )
                .await?;
            Ok(())
        })
        .await
    }

    pub(crate) async fn obj_grant_retry(
        &self,
        job: &GrantJob,
        now: i64,
        base_ms: i64,
        retry_after: f64,
    ) -> Result<(), RpcError> {
        let backoff = (base_ms * (1 << job.attempts.clamp(0, 20))).min(60_000);
        let mut next = now.saturating_add(backoff.max((retry_after * 1000.0).ceil() as i64));
        if matches!(job.work, Work::Map(_)) {
            next = next.min(job.expires_at);
        }
        self.store
            .all(
                "UPDATE obj_bridge_grants SET attempts = attempts + 1, next_at = ? WHERE op_id = ?",
                &[SqlValue::Int(next), s(&job.op_id)],
            )
            .await?;
        Ok(())
    }

    pub(crate) async fn obj_drop_grant(&self, worker: &str, op_id: &str) -> Result<(), RpcError> {
        self.obj_atomic(async {
            self.store
                .all("DELETE FROM obj_bridge_grants WHERE op_id = ?", &[s(op_id)])
                .await?;
            self.store
                .all(
                    "UPDATE endpoints SET objective = NULL, obj_spend = NULL
                     WHERE id = ? AND obj_spend = ?",
                    &[s(worker), s(op_id)],
                )
                .await?;
            Ok(())
        })
        .await
    }

    pub(crate) async fn obj_expire_grants(&self, now: i64) -> Result<(), RpcError> {
        let rows = self
            .store
            .all(
                "SELECT worker, op_id FROM obj_bridge_grants
                 WHERE spend IS NOT NULL AND expires_at <= ?",
                &[SqlValue::Int(now)],
            )
            .await?;
        for row in rows {
            self.obj_drop_grant(
                text(&row, "worker").ok_or_else(RpcError::internal)?,
                text(&row, "op_id").ok_or_else(RpcError::internal)?,
            )
            .await?;
        }
        Ok(())
    }
}
