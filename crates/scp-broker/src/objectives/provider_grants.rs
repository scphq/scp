//! Provider spends share the host queue. A saved mapping retries only the worker's read.

use std::sync::Arc;
use std::sync::atomic::Ordering;

use scp_core::protocol::{ErrorCode, LIMITS};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use super::external::{External, advance_grant_revision, system};
use super::grants::{Mapping, Spend, spend_id};
use super::{code_of, locked, rpc, s, writer};
use crate::core::{Core, SharedCore, now_ms, text};
use crate::grants::json_column;
use crate::proto::RpcError;
use crate::store::{Row, SqlValue};

#[derive(Serialize, Deserialize)]
pub(super) struct ProviderGrant {
    target: String,
    home: Option<String>,
    op_id: String,
    endpoint: String,
    holder: String,
    from: Option<String>,
    expires: i64,
    spend: Spend,
    #[serde(skip_serializing_if = "Option::is_none")]
    legacy: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    mapping: Option<Mapping>,
}

fn legacy_call(endpoint: &str, spend: &Spend, legacy: &Value) -> Value {
    let mut params = json!({
        "granter": spend.granter, "endpoint": endpoint, "objective": spend.objective,
        "title": legacy["title"], "client_id": format!("grant:{endpoint}"),
    });
    if let Some(item) = legacy.get("granter_item") {
        params["granter_item"] = item.clone();
    }
    params
}

impl Core {
    pub(crate) fn obj_provider_issue(&self, issuer: &Row) -> Option<String> {
        let external = self.obj.external.as_ref()?;
        let home = external.home();
        let mut issue = json!({"holder": Self::mirror_holder(issuer)});
        if home.is_some() || !self.obj.served.load(Ordering::SeqCst) {
            issue["target"] = json!(external.target);
            issue["home"] = json!(home);
        }
        Some(issue.to_string())
    }

    pub(super) fn obj_provider_visible(&self, row: &Row) -> bool {
        let Some(external) = &self.obj.external else {
            return false;
        };
        let saved = json_column(row, "obj_provider", Value::Null);
        self.obj.served.load(Ordering::SeqCst)
            && self.local_row(row)
            && !crate::world::is_gone(row)
            && saved["target"] == external.target
            && external.home().is_some_and(|home| saved["home"] == home)
            && Self::mirror_holder(row).is_some_and(|holder| saved["holder"] == holder)
    }

    pub(super) async fn obj_queue_provider_grant(
        &self,
        external: Arc<External>,
        grant: &Row,
        granter: &Row,
        row: &Row,
        objective: Map<String, Value>,
        parent: Option<String>,
    ) -> Result<(), RpcError> {
        let endpoint = text(row, "id").ok_or_else(RpcError::internal)?;
        let handle = text(row, "handle").ok_or_else(RpcError::internal)?;
        let mut legacy = json!({"title": text(row, "title").unwrap_or(handle)});
        if let Some(item) = &parent {
            legacy["granter_item"] = json!(item);
        }
        let implicit = objective.get("item").is_none_or(Value::is_null);
        let spend = Spend {
            granter: text(grant, "issuer").ok_or_else(RpcError::internal)?.into(),
            from_holder: None,
            objective,
            title: text(row, "title")
                .or_else(|| text(grant, "title"))
                .unwrap_or(handle)
                .to_owned(),
            granter_item: parent.filter(|_| implicit),
        };
        let issued = match text(grant, "obj_provider") {
            Some(raw) => serde_json::from_str::<Value>(raw).map_err(|_| RpcError::internal())?,
            None => Value::Null,
        };
        let current = external.home();
        let issued_home = issued["home"].as_str();
        let pending = !self.obj.served.load(Ordering::SeqCst);
        if issued.is_null() || (!pending && current.is_none() && issued_home.is_none()) {
            let previous = text(row, "obj_spend");
            if let Some(id) = previous
                && !self
                    .store
                    .all(
                        "SELECT 1 FROM obj_bridge_grants WHERE op_id = ? AND worker = ?",
                        &[s(id), s(endpoint)],
                    )
                    .await?
                    .is_empty()
            {
                return Ok(());
            }
            let clear = async {
                if previous.is_some() || text(row, "obj_provider").is_some() {
                    self.store
                        .all(
                            "UPDATE endpoints SET objective = NULL, obj_spend = NULL,
                             obj_provider = NULL WHERE id = ?",
                            &[s(endpoint)],
                        )
                        .await?;
                }
                Ok::<_, RpcError>(())
            };
            let params = legacy_call(endpoint, &spend, &legacy);
            if crate::store::active_key(self.store.as_ref()).is_none()
                && let Some(shared) = self.obj.core()
            {
                clear.await?;
                external.map_grant(Some(shared), params);
            } else {
                self.obj_atomic(async {
                    clear.await?;
                    self.queue_grant_job("obj_grant_map", &params).await
                })
                .await?;
            }
            return Ok(());
        }
        if text(row, "obj_spend").is_some() {
            return Ok(());
        }
        let Some(holder) = Self::mirror_holder(row) else {
            return Ok(());
        };
        // A known downgrade cannot rebind a spend issued for a v1 home.
        let target = if !pending && current.is_none() {
            issued["target"].as_str().ok_or_else(RpcError::internal)?
        } else {
            external.target.as_str()
        };
        let from = Self::mirror_holder(granter);
        if issued["holder"] != json!(from)
            || issued["target"].as_str().is_some_and(|t| t != target)
            || matches!((issued_home, current.as_deref()), (Some(a), Some(b)) if a != b)
        {
            return Ok(());
        }
        let mut home = issued_home.map(str::to_owned).or(current);
        if implicit {
            if spend.granter_item.is_none() {
                return Ok(());
            }
            if text(granter, "obj_provider").is_some() {
                let saved = json_column(granter, "obj_provider", Value::Null);
                if saved["holder"] != issued["holder"]
                    || saved["target"] != target
                    || home.as_ref().is_some_and(|h| saved["home"] != h.as_str())
                {
                    return Ok(());
                }
                home = saved["home"].as_str().map(str::to_owned);
            }
        }
        let now = now_ms();
        let job = ProviderGrant {
            op_id: spend_id(now),
            target: target.to_owned(),
            endpoint: endpoint.to_owned(),
            holder,
            from,
            expires: now + LIMITS.idempotency_s as i64 * 1000,
            spend,
            legacy: home.is_none().then_some(legacy),
            home,
            mapping: None,
        };
        self.obj_atomic(async {
            self.queue_grant_job("provider_grant_map", &json!(job))
                .await?;
            self.store
                .all(
                    "UPDATE obj_host_jobs SET next_at = 0 WHERE kind = 'provider_grant_map'
                     AND json_extract(CASE WHEN json_valid(payload) THEN payload END, '$.endpoint')
                         = ?
                     AND json_extract(CASE WHEN json_valid(payload) THEN payload END, '$.mapping')
                         IS NOT NULL",
                    &[s(endpoint)],
                )
                .await?;
            self.store
                .all(
                    "UPDATE endpoints SET objective = NULL, obj_provider = ?
                     WHERE id = ? AND obj_spend IS NULL",
                    &[s(json!({"op_id": job.op_id}).to_string()), s(endpoint)],
                )
                .await?;
            Ok(())
        })
        .await?;
        if crate::store::active_key(self.store.as_ref()).is_none() {
            external.wake_jobs(self.obj.core());
        }
        Ok(())
    }

    async fn queue_grant_job(&self, kind: &str, params: &Value) -> Result<(), RpcError> {
        self.obj_job_add(kind, params, 0).await?;
        if let Some(writer) = writer() {
            locked(&writer.batch.outbox).jobs = true;
        }
        Ok(())
    }

    fn provider_holder(&self, row: &Row, holder: Option<&str>) -> bool {
        self.local_row(row)
            && !crate::world::is_gone(row)
            && Self::mirror_holder(row).as_deref() == holder
    }

    pub(super) async fn obj_provider_grant_live(
        &self,
        job: &ProviderGrant,
    ) -> Result<bool, RpcError> {
        let Some(row) = self.by_id(&job.endpoint).await? else {
            return Ok(false);
        };
        if text(&row, "obj_spend").is_some() || !self.provider_holder(&row, Some(&job.holder)) {
            return Ok(false);
        }
        if job.mapping.is_some() {
            let current = json_column(&row, "obj_provider", Value::Null);
            return Ok(current["op_id"] == job.op_id);
        }
        Ok(now_ms() < job.expires
            && self
                .by_id(&job.spend.granter)
                .await?
                .is_some_and(|row| self.provider_holder(&row, job.from.as_deref())))
    }

    async fn save_provider_grant(&self, id: i64, job: &ProviderGrant) -> Result<(), RpcError> {
        self.store
            .all(
                "UPDATE obj_host_jobs SET payload = ? WHERE id = ?",
                &[s(json!(job).to_string()), SqlValue::Int(id)],
            )
            .await?;
        Ok(())
    }

    async fn discard_grant(&self, id: i64, payload: &Value) -> Result<(), RpcError> {
        self.obj_atomic(async {
            self.obj_job_done(id, false, 0, 0).await?;
            if let (Some(endpoint), Some(op)) =
                (payload["endpoint"].as_str(), payload["op_id"].as_str())
            {
                self.store
                    .all(
                        "UPDATE endpoints SET obj_provider = NULL
                         WHERE id = ? AND obj_spend IS NULL AND objective IS NULL
                         AND json_extract(CASE WHEN json_valid(obj_provider) THEN obj_provider END,
                                          '$.op_id') = ?",
                        &[s(endpoint), s(op)],
                    )
                    .await?;
            }
            Ok(())
        })
        .await
    }

    pub(super) async fn obj_provider_grant_done(
        &self,
        id: i64,
        job: &ProviderGrant,
        confirmed: bool,
    ) -> Result<(), RpcError> {
        self.obj_atomic(async {
            self.obj_job_done(id, false, 0, 0).await?;
            let mapping = if confirmed && self.obj_provider_grant_live(job).await? {
                job.mapping.as_ref()
            } else {
                None
            };
            let (objective, marker) = if let Some(mapping) = mapping {
                let saved = json!({
                    "op_id": job.op_id, "target": job.target, "home": job.home, "holder": job.holder
                });
                (s(json!(mapping).to_string()), s(saved.to_string()))
            } else {
                (SqlValue::Null, SqlValue::Null)
            };
            let updated = self
                .store
                .all(
                    "UPDATE endpoints SET objective = ?, obj_provider = ?
                     WHERE id = ? AND obj_spend IS NULL
                     AND json_extract(CASE WHEN json_valid(obj_provider) THEN obj_provider END,
                                      '$.op_id') = ? RETURNING id",
                    &[objective, marker, s(&job.endpoint), s(&job.op_id)],
                )
                .await?;
            if !updated.is_empty()
                && let Some(mapping) = mapping
            {
                advance_grant_revision(self, &mapping.item).await?;
            }
            Ok(())
        })
        .await
    }
}

impl External {
    pub(super) async fn grant_job(
        &self,
        shared: &SharedCore,
        id: i64,
        payload: Value,
        attempts: i64,
        ready: bool,
    ) {
        let Ok(mut job) = ProviderGrant::deserialize(&payload) else {
            tracing::warn!(id, "objectives: invalid provider grant job");
            if shared
                .lock()
                .await
                .discard_grant(id, &payload)
                .await
                .is_ok()
            {
                self.again.store(true, Ordering::SeqCst);
            }
            return;
        };
        let outcome = self.dispatch_grant(shared, id, &mut job, ready).await;
        if self.closing() {
            return;
        }
        if let Err(error) = outcome {
            let core = shared.lock().await;
            if matches!(
                code_of(&error),
                ErrorCode::Unavailable | ErrorCode::MethodNotFound
            ) && core.obj_provider_grant_live(&job).await.unwrap_or(true)
            {
                let _ = core.obj_job_done(id, true, attempts, self.retry_ms).await;
                return;
            }
            if core.obj_provider_grant_done(id, &job, false).await.is_err() {
                return;
            }
        }
        self.again.store(true, Ordering::SeqCst);
    }

    async fn dispatch_grant(
        &self,
        shared: &SharedCore,
        id: i64,
        job: &mut ProviderGrant,
        ready: bool,
    ) -> Result<(), RpcError> {
        self.principals_fresh(shared).await?;
        {
            let core = shared.lock().await;
            if self.closing() || !core.obj_job_live(id).await? {
                return Ok(());
            }
            if !core.obj_provider_grant_live(job).await? {
                return core.obj_provider_grant_done(id, job, false).await;
            }
            if job.target != self.target || !ready {
                return Err(RpcError::new(
                    ErrorCode::Unavailable,
                    "waiting for the original provider",
                ));
            }
            if job.home.is_none() {
                job.home = self.home();
                if job.home.is_none() {
                    let legacy = job.legacy.as_ref().ok_or_else(RpcError::internal)?;
                    let params = legacy_call(&job.endpoint, &job.spend, legacy);
                    return core
                        .obj_atomic(async {
                            core.obj_provider_grant_done(id, job, false).await?;
                            core.obj_job_add("obj_grant_map", &params, 0).await?;
                            Ok(())
                        })
                        .await;
                }
                core.save_provider_grant(id, job).await?;
            }
        }
        let home = job.home.as_deref().ok_or_else(RpcError::internal)?;
        self.require_binding(&job.target, home)?;
        let _worker = self
            .attempts
            .begin("provider_grant_map", json!({"endpoint": job.endpoint}));
        if job.mapping.is_none() {
            let _granter = self.attempts.begin(
                "provider_grant_map",
                json!({"spend": {"granter": job.spend.granter}}),
            );
            let Value::Object(mut params) = json!(job.spend) else {
                return Err(RpcError::internal());
            };
            params.insert("endpoint".into(), json!(job.endpoint));
            params.insert("home".into(), json!(home));
            params.insert("op_id".into(), json!(job.op_id));
            let answer = self
                .provider
                .call(&system(), "provider_grant_map", params)
                .await
                .map_err(rpc)?;
            if self.closing() {
                return Ok(());
            }
            let core = shared.lock().await;
            if answer.get("mapping") == Some(&Value::Null) {
                return core.obj_provider_grant_done(id, job, false).await;
            }
            let mapping = serde_json::from_value(answer["mapping"].clone()).map_err(|_| {
                RpcError::new(ErrorCode::Unavailable, "invalid provider grant answer")
            })?;
            job.mapping = Some(mapping);
            if let Err(error) = core.save_provider_grant(id, job).await {
                // Retry as a spend until the mapping is durable.
                job.mapping = None;
                return Err(error);
            }
        }
        self.confirm_grant(shared, &job.endpoint, &json!(job.mapping), Some((id, job)))
            .await
    }
}
