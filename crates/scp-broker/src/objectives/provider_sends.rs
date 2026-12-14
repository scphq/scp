//! A provider owns the plan and its deadline. The host keeps only its part of the outcome.

use std::sync::atomic::Ordering;

use scp_core::protocol::{ErrorCode, LIMITS, parse_timestamp};
use scp_objectives::ObjProviderCaller;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use super::external::{Attempt, External, provider_now, system};
use super::{rpc, s};
use crate::core::{Core, SharedCore, text};
use crate::proto::RpcError;
use crate::store::SqlValue;

const WINDOW: i64 = LIMITS.idempotency_s as i64 * 1000;

#[derive(Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum State {
    Planning,
    Planned,
    Stored,
    Forget,
}

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct ProviderSend {
    target: String,
    home: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    op_id: Option<String>,
    expires: i64,
    state: State,
    #[serde(skip_serializing_if = "Option::is_none")]
    result: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    job: Option<i64>,
}

#[derive(Serialize, Deserialize)]
struct Finish {
    target: String,
    home: String,
    caller: String,
    key: String,
    expected_op: String,
    result: Value,
}

#[derive(Clone, Copy)]
enum FinishStatus {
    Stored,
    Forgotten,
    Stale,
    Refused,
    Expired(&'static str),
}

impl Finish {
    fn new(send: &ProviderSend, caller: &str, key: &str, result: Value) -> Result<Self, RpcError> {
        Ok(Self {
            target: send.target.clone(),
            home: send.home.clone(),
            caller: caller.to_owned(),
            key: key.to_owned(),
            expected_op: send.op_id.clone().ok_or_else(RpcError::internal)?,
            result,
        })
    }
}

pub(super) enum Plan {
    First(ProviderSend, Value, Option<Attempt>),
    Replay(Value),
    Legacy(Value, Option<Attempt>),
}

impl Core {
    async fn provider_send(
        &self,
        caller: &str,
        key: &str,
    ) -> Result<Option<ProviderSend>, RpcError> {
        self.obj_host_table().await?;
        let rows = self
            .store
            .all(
                "SELECT value FROM obj_host_sends WHERE caller = ? AND key = ?",
                &[s(caller), s(key)],
            )
            .await?;
        rows.first()
            .map(|r| {
                let value = text(r, "value").ok_or_else(RpcError::internal)?;
                serde_json::from_str(value).map_err(|_| RpcError::internal())
            })
            .transpose()
    }

    async fn save_provider_send(
        &self,
        caller: &str,
        key: &str,
        send: Option<&ProviderSend>,
    ) -> Result<(), RpcError> {
        if let Some(send) = send {
            self.store
                .all(
                    "INSERT OR REPLACE INTO obj_host_sends (caller, key, value) VALUES (?, ?, ?)",
                    &[s(caller), s(key), s(json!(send).to_string())],
                )
                .await?;
        } else {
            self.store
                .all(
                    "DELETE FROM obj_host_sends WHERE caller = ? AND key = ?",
                    &[s(caller), s(key)],
                )
                .await?;
        }
        Ok(())
    }

    async fn keep_plan(
        &self,
        caller: &str,
        key: &str,
        send: &ProviderSend,
    ) -> Result<(), RpcError> {
        self.obj_atomic(async {
            // A plan on another target cannot silently retire a pending forget.
            if send.state == State::Planned {
                const EXPIRE: &str = "DELETE FROM obj_host_sends
                 WHERE json_extract(CASE WHEN json_valid(value) THEN value END, '$.home') = ?
                   AND json_extract(CASE WHEN json_valid(value) THEN value END, '$.expires') <= ?
                   AND NOT (
                     json_extract(CASE WHEN json_valid(value) THEN value END, '$.state') = 'forget'
                     AND json_extract(CASE WHEN json_valid(value) THEN value END, '$.job')
                         IS NOT NULL
                     AND json_extract(CASE WHEN json_valid(value) THEN value END, '$.target') != ?)
                 RETURNING value";
                let expired = self
                    .store
                    .all(
                        EXPIRE,
                        &[
                            s(&send.home),
                            SqlValue::Int(send.expires - WINDOW),
                            s(&send.target),
                        ],
                    )
                    .await?;
                for row in expired {
                    let old = crate::grants::json_column(&row, "value", Value::Null);
                    if let Some(job) = old["job"].as_i64() {
                        self.obj_job_done(job, false, 0, 0).await?;
                    }
                }
            }
            self.save_provider_send(caller, key, Some(send)).await
        })
        .await
    }

    pub(super) async fn obj_queue_finish(
        &self,
        caller: &str,
        key: &str,
        send: &ProviderSend,
        result: Value,
    ) -> Result<(), RpcError> {
        let finish = Finish::new(send, caller, key, result)?;
        self.obj_atomic(async {
            let id = self
                .obj_job_add("provider_idem_store", &json!(finish), 0)
                .await?;
            let mut kept = send.clone();
            kept.job = Some(id);
            if finish.result.is_null() {
                kept.state = State::Forget;
            } else {
                kept.state = State::Stored;
                kept.result = Some(finish.result);
            }
            self.save_provider_send(caller, key, Some(&kept)).await
        })
        .await
    }

    async fn delete_forget_job(&self, id: i64, finish: &Finish) -> Result<bool, RpcError> {
        let deleted = self
            .store
            .all(
                "DELETE FROM obj_host_jobs WHERE id = ? AND kind = 'provider_idem_store'
                 AND json_type(CASE WHEN json_valid(payload) THEN payload END, '$.result') = 'null'
                 AND json_extract(CASE WHEN json_valid(payload) THEN payload END, '$.caller') = ?
                 AND json_extract(CASE WHEN json_valid(payload) THEN payload END, '$.key') = ?
                 AND json_extract(CASE WHEN json_valid(payload) THEN payload END, '$.expected_op')
                     = ?
                 AND json_extract(CASE WHEN json_valid(payload) THEN payload END, '$.home') = ?
                 AND json_extract(CASE WHEN json_valid(payload) THEN payload END, '$.target') = ?
                 RETURNING id",
                &[
                    SqlValue::Int(id),
                    s(&finish.caller),
                    s(&finish.key),
                    s(&finish.expected_op),
                    s(&finish.home),
                    s(&finish.target),
                ],
            )
            .await?;
        Ok(!deleted.is_empty())
    }

    async fn finish_done(
        &self,
        id: i64,
        finish: &Finish,
        status: FinishStatus,
    ) -> Result<bool, RpcError> {
        let (caller, key) = (&finish.caller, &finish.key);
        let expiring = matches!(status, FinishStatus::Expired(_));
        let mut done = false;
        self.obj_atomic(async {
            if !expiring {
                self.obj_job_done(id, false, 0, 0).await?;
            }
            let Some(mut current) = self.provider_send(caller, key).await? else {
                return Ok(());
            };
            if current.job != Some(id)
                || current.op_id.as_deref() != Some(finish.expected_op.as_str())
                || current.home != finish.home
                || current.target != finish.target
            {
                return Ok(());
            }
            if expiring
                && (current.state != State::Forget
                    || current.expires > provider_now()
                    || !self.obj.served.load(Ordering::SeqCst)
                    || !self.delete_forget_job(id, finish).await?)
            {
                return Ok(());
            }
            current.job = None;
            let keep = matches!(status, FinishStatus::Stored | FinishStatus::Refused);
            self.save_provider_send(caller, key, keep.then_some(&current))
                .await?;
            if let FinishStatus::Expired(reason) = status {
                self.audit(
                    "provider_forget_expired",
                    None,
                    None,
                    json!({
                        "home": current.home, "op_id": finish.expected_op, "key": key,
                        "reason": reason
                    }),
                )
                .await?;
            }
            done = true;
            Ok(())
        })
        .await?;
        if done && let FinishStatus::Expired(reason) = status {
            tracing::warn!(reason, "objectives: pending provider forget expired");
        }
        Ok(done)
    }

    pub(super) async fn prior_provider_send(
        &self,
        external: &External,
        caller: &str,
        key: &str,
    ) -> Result<Option<ProviderSend>, RpcError> {
        let Some(prior) = self.provider_send(caller, key).await? else {
            return Ok(None);
        };
        if prior.state == State::Forget {
            if prior.expires <= provider_now() {
                let Some(id) = prior.job else {
                    self.save_provider_send(caller, key, None).await?;
                    return Ok(None);
                };
                if let Some(reason) = external.binding_change(&prior.target, &prior.home) {
                    let finish = Finish::new(&prior, caller, key, Value::Null)?;
                    if self
                        .finish_done(id, &finish, FinishStatus::Expired(reason))
                        .await?
                    {
                        return Ok(None);
                    }
                }
            }
            external.require_binding(&prior.target, &prior.home)?;
        } else if external
            .require_binding(&prior.target, &prior.home)
            .is_err()
        {
            if let Some(id) = prior.job {
                let finish = Finish::new(&prior, caller, key, Value::Null)?;
                self.finish_done(id, &finish, FinishStatus::Stale).await?;
            } else {
                self.save_provider_send(caller, key, None).await?;
            }
            return Ok(None);
        }
        Ok(Some(prior))
    }
}

impl External {
    pub(super) async fn finish_job(
        &self,
        shared: &SharedCore,
        id: i64,
        payload: Value,
        attempts: i64,
        ready: bool,
    ) {
        let Ok(finish) = serde_json::from_value::<Finish>(payload) else {
            tracing::warn!(id, "objectives: invalid provider finish job");
            let _ = shared.lock().await.obj_job_done(id, false, 0, 0).await;
            return;
        };
        let outcome: Result<(), RpcError> = async {
            if !ready && (finish.result.is_null() || finish.target == self.target) {
                return Err(unavailable("provider capabilities unavailable"));
            }
            if let Some(reason) = self.binding_change(&finish.target, &finish.home) {
                let status = if finish.result.is_null() {
                    FinishStatus::Expired(reason)
                } else {
                    FinishStatus::Stale
                };
                let done = shared.lock().await.finish_done(id, &finish, status).await?;
                if !done && finish.result.is_null() {
                    return Err(unavailable(
                        "the original provider binding is not available",
                    ));
                }
                return Ok(());
            }
            self.principals_fresh(shared).await?;
            if self.closing() || !shared.lock().await.obj_job_live(id).await? {
                return Ok(());
            }
            self.finish_provider(shared, id, &finish).await
        }
        .await;
        if outcome.is_err() && !self.closing() {
            let _ = shared
                .lock()
                .await
                .obj_job_done(id, true, attempts, self.retry_ms)
                .await;
        }
    }

    async fn finish_provider(
        &self,
        shared: &SharedCore,
        id: i64,
        finish: &Finish,
    ) -> Result<(), RpcError> {
        self.require_binding(&finish.target, &finish.home)?;
        let Value::Object(mut params) = json!(finish) else {
            return Err(RpcError::internal());
        };
        params.remove("target");
        let _attempt = self
            .attempts
            .begin("provider_idem_store", json!({"caller": finish.caller}));
        let answer = self
            .provider
            .call(&system(), "provider_idem_store", params)
            .await;
        if self.closing() {
            return Err(unavailable("provider is stopping"));
        }
        let answer = match answer {
            Ok(answer) => answer,
            Err(error) if error.code == ErrorCode::MethodNotFound => {
                return Err(unavailable("provider finish unavailable"));
            }
            Err(error) => {
                if error.code != ErrorCode::Unavailable {
                    shared
                        .lock()
                        .await
                        .finish_done(id, finish, FinishStatus::Refused)
                        .await?;
                    tracing::warn!(code = ?error.code, "objectives: provider refused finish");
                }
                return Err(rpc(error));
            }
        };
        let status = match answer["status"].as_str() {
            Some("stale") => FinishStatus::Stale,
            Some("forgotten") if finish.result.is_null() => FinishStatus::Forgotten,
            Some("stored") if !finish.result.is_null() => FinishStatus::Stored,
            _ => return Err(unavailable("invalid acknowledgement for provider finish")),
        };
        shared.lock().await.finish_done(id, finish, status).await?;
        Ok(())
    }

    pub(super) async fn provider_plan(
        &self,
        shared: &SharedCore,
        actor: &ObjProviderCaller,
        key: &str,
        home: String,
        method: &str,
        local: &Map<String, Value>,
    ) -> Result<Plan, RpcError> {
        let caller = actor.principal.as_str();
        let prior = shared
            .lock()
            .await
            .prior_provider_send(self, caller, key)
            .await?;
        if let Some(forget) = prior.as_ref().filter(|p| p.state == State::Forget) {
            let id = forget
                .job
                .ok_or_else(|| unavailable("the provider refused to forget this turn"))?;
            let finish = Finish::new(forget, caller, key, Value::Null)?;
            self.finish_provider(shared, id, &finish).await?;
        } else if prior.is_none() {
            let kept = shared
                .lock()
                .await
                .obj_idem_local(caller, key, None)
                .await?;
            if kept.is_some_and(|v| v == "forgotten") {
                self.legacy_forget(caller, key).await?;
                let core = shared.lock().await;
                core.obj_job_drop("obj_idem_store", caller, key).await?;
                core.obj_idem_gen(caller, key, true).await?;
                core.obj_idem_local(caller, key, Some(&Value::Null)).await?;
            }
        }
        let now = provider_now();
        let mut send = ProviderSend {
            target: self.target.clone(),
            home,
            op_id: None,
            expires: now + WINDOW,
            state: State::Planning,
            result: None,
            job: None,
        };
        // Reusing an expired key may create a new operation even if the answer is lost.
        let planning = prior
            .as_ref()
            .is_none_or(|p| p.state == State::Forget || p.expires <= now);
        if planning {
            let mut pending = send.clone();
            if let Some(old) = prior
                .as_ref()
                .filter(|p| p.state != State::Forget && p.op_id.is_some())
            {
                pending.op_id.clone_from(&old.op_id);
                pending.result.clone_from(&old.result);
            }
            shared
                .lock()
                .await
                .save_provider_send(caller, key, Some(&pending))
                .await?;
        }
        let mut params = Map::new();
        params.insert("home".into(), json!(send.home));
        params.insert("method".into(), json!(method));
        params.insert("params".into(), json!(local));
        let answer = self
            .provider
            .call(actor, "provider_send", params)
            .await
            .map_err(|e| {
                if e.code == ErrorCode::MethodNotFound {
                    unavailable("provider send unavailable")
                } else {
                    rpc(e)
                }
            })?;
        let mut result = answer["result"].clone();
        let duplicate = result["duplicate"] == true;
        if answer["state"] == "legacy" && answer.get("op_id") == Some(&Value::Null) && duplicate {
            let core = shared.lock().await;
            core.save_provider_send(caller, key, None).await?;
            core.obj_idem_gen(caller, key, true).await?;
            return Ok(Plan::Legacy(result, None));
        }
        let invalid = || unavailable("invalid provider operation answer");
        send.op_id = Some(answer["op_id"].as_str().ok_or_else(invalid)?.to_owned());
        send.expires = answer["expires_at"]
            .as_str()
            .and_then(parse_timestamp)
            .ok_or_else(invalid)?;
        send.state = match answer["state"].as_str() {
            Some("planned") => State::Planned,
            Some("stored") if duplicate => State::Stored,
            _ => return Err(invalid()),
        };
        if duplicate {
            let out = result.as_object_mut().ok_or_else(invalid)?;
            out.remove("send");
            out.remove("duplicate");
            if let Some(old) = prior.filter(|p| p.op_id == send.op_id)
                && let Some(kept) = old.result
            {
                for field in ["message", "pending", "held", "error", "id"] {
                    if let Some(value) = kept.get(field) {
                        out.insert(field.into(), value.clone());
                    }
                }
                if planning || old.state == State::Planning {
                    send.result = Some(kept);
                    shared.lock().await.keep_plan(caller, key, &send).await?;
                }
                return Ok(Plan::Replay(result));
            }
        }
        let ask = self.ask_attempt(method, &result);
        shared.lock().await.keep_plan(caller, key, &send).await?;
        Ok(if duplicate {
            Plan::Replay(result)
        } else {
            Plan::First(send, result, ask)
        })
    }

    pub(super) async fn legacy_forget(&self, caller: &str, key: &str) -> Result<(), RpcError> {
        let mut params = Map::new();
        params.insert("caller".into(), json!(caller));
        params.insert("key".into(), json!(key));
        params.insert("result".into(), Value::Null);
        self.provider
            .call(&system(), "obj_idem_store", params)
            .await
            .map(|_| ())
            .map_err(rpc)
    }
}

fn unavailable(message: &str) -> RpcError {
    RpcError::new(ErrorCode::Unavailable, message)
}
