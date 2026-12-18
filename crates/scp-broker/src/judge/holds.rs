use std::sync::Arc;

use serde_json::{Map, Value, json};
use tokio::sync::OwnedMutexGuard;

use crate::core::{Core, SharedCore, integer, now_ms, text, timestamp};
use crate::objectives::{ProviderAsk, ReleaseRegistration};
use crate::proto::RpcError;
use crate::scrub::strip_control;
use crate::state::ConnectionId;
use crate::store::{Engine, Row, SqlValue, Storage, StorageOrigin};
use crate::views::address;
use scp_core::protocol::ErrorCode;

use super::runtime::hash;
use super::verdict::apply_redactions;
use super::{new_id, no_hold, required, stored, stored_detail, string, verdict};

// The core lock serializes releases, so the writer needs only one slot for a pending decision.
const RELEASE_TABLE: &str = "CREATE TEMP TABLE IF NOT EXISTS judge_release (
    slot INTEGER PRIMARY KEY, id TEXT, claim TEXT, from_ep TEXT, client_id TEXT, by TEXT,
    params TEXT, verdict TEXT, fingerprint TEXT, redacted TEXT
)";

const RELEASE_TRIGGER: &str = "CREATE TEMP TRIGGER IF NOT EXISTS judge_release_receipt
AFTER INSERT ON main.idempotency
WHEN EXISTS (SELECT 1 FROM judge_release
             WHERE from_ep = NEW.from_ep AND client_id = NEW.client_id)
BEGIN
    INSERT OR REPLACE INTO judge_sent (from_ep, client_id, fingerprint, result, created_at)
        SELECT from_ep, client_id, fingerprint,
               CASE WHEN redacted IS NULL THEN NEW.result
                    ELSE json_set(NEW.result, '$.redacted', json(redacted)) END, NEW.created_at
        FROM judge_release WHERE json_extract(params, '$.client_id') IS NOT NULL;
    UPDATE judge_holds SET state = 'released', claim = NULL,
        resolved_at = CAST(unixepoch('subsec') * 1000 AS INTEGER),
        (by, params, verdict) = (SELECT by, params, verdict FROM judge_release)
    WHERE id = (SELECT id FROM judge_release) AND state = 'releasing'
      AND claim = (SELECT claim FROM judge_release) AND from_ep = NEW.from_ep
      AND expires_at > CAST(unixepoch('subsec') * 1000 AS INTEGER);
    SELECT RAISE(ABORT, 'lost release claim') WHERE changes() != 1;
END";

const RELEASE_CLEANUP: &str = "CREATE TEMP TRIGGER IF NOT EXISTS judge_release_cleanup
AFTER UPDATE OF state ON main.judge_holds
WHEN OLD.state = 'releasing' AND OLD.claim IS NOT NULL AND NEW.state != 'releasing'
BEGIN
    DELETE FROM judge_release WHERE claim = OLD.claim;
END";

fn purged(row: &Row) -> Result<(String, String), RpcError> {
    let mut params = stored(row, "params")?;
    let body = params
        .as_object_mut()
        .ok_or_else(RpcError::internal)?
        .remove("body")
        .unwrap_or(Value::Null);
    let body = body.as_str().unwrap_or("");
    params["bytes"] = json!(body.len());
    params["sha256"] = json!(hash(body));
    let mut verdict = stored(row, "verdict")?;
    verdict["redactions"] = json!(
        verdict["redactions"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|r| json!({"kind":r["kind"]}))
            .collect::<Vec<_>>()
    );
    Ok((params.to_string(), verdict.to_string()))
}

fn definite_refusal(error: &RpcError) -> bool {
    // The bridge also returns unavailable when it lost the reply.
    matches!(error.code, -32000 | -32601 | -32602)
        && error.message != "internal error"
        && error
            .data
            .as_ref()
            .is_some_and(|data| data.code != ErrorCode::Unavailable)
}

async fn restore_hold(store: &dyn Storage, id: &str, claim: &SqlValue) -> Result<(), RpcError> {
    store
        .all(
            "UPDATE judge_holds SET state = 'held', claim = NULL
             WHERE id = ? AND state = 'releasing' AND claim IS ?",
            &[string(id), claim.clone()],
        )
        .await?;
    Ok(())
}

struct RestoreOnDrop<'a> {
    store: Option<Arc<dyn Storage>>,
    runtime: tokio::runtime::Handle,
    id: &'a str,
    claim: &'a SqlValue,
}

impl Drop for RestoreOnDrop<'_> {
    fn drop(&mut self) {
        if let Some(store) = self.store.take() {
            let id = self.id.to_owned();
            let claim = self.claim.clone();
            self.runtime.spawn(async move {
                if let Err(error) = restore_hold(store.as_ref(), &id, &claim).await {
                    tracing::error!(%error, %id, "cancelled release could not be restored");
                }
            });
        }
    }
}

impl Core {
    fn check_reviewer(&self, conn: ConnectionId) -> Result<(), RpcError> {
        if !self.at_terminal(conn) {
            return Err(RpcError::new(
                ErrorCode::Unauthorized,
                "only the human at a terminal reviews held messages",
            ));
        }
        Ok(())
    }

    pub(crate) async fn execute_hold_release(
        shared: SharedCore,
        mut guard: OwnedMutexGuard<Self>,
        conn: ConnectionId,
        params: &Map<String, Value>,
    ) -> Result<Value, RpcError> {
        guard.judge.begin_round(false, Vec::new());
        guard.audience = None;
        let release = async {
            guard.admit_call(conn, "hold_release").await?;
            guard.check_reviewer(conn)?;
            guard.release_hold(conn, params, Some(shared)).await
        }
        .await;
        guard.judge.end_round();
        Box::pin(guard.obj_flush()).await;
        drop(guard);
        let (sent, registration) = release?;
        if let Some(registration) = registration {
            registration.await;
        }
        Ok(sent)
    }

    pub async fn review_hold(
        &mut self,
        conn: ConnectionId,
        method: &str,
        params: &Map<String, Value>,
    ) -> Result<Value, RpcError> {
        self.check_reviewer(conn)?;
        match method {
            "holds" => {
                if params.get("state").is_some_and(|s| !s.is_string()) {
                    return Err(RpcError::invalid_params("state must be a string"));
                }
                let rows = if let Some(state) = params.get("state").and_then(Value::as_str) {
                    self.store.all("SELECT * FROM judge_holds WHERE state = ? ORDER BY created_at DESC,rowid DESC LIMIT 200",&[string(state)]).await?
                } else {
                    self.store.all("SELECT * FROM judge_holds ORDER BY created_at DESC,rowid DESC LIMIT 200",&[]).await?
                };
                let mut holds = Vec::new();
                for row in rows {
                    holds.push(self.hold_view(&row).await?);
                }
                Ok(json!({"holds":holds}))
            }
            "hold_show" => {
                let row = self.hold_row(required(params, "id")?).await?;
                let mut view = self.hold_view(&row).await?;
                let p = stored(&row, "params")?;
                if let Some(body) = p.get("body") {
                    view["body"] = body.clone();
                }
                view["redactions"] = stored(&row, "verdict")?["redactions"].clone();
                Ok(view)
            }
            "hold_release" => {
                let (sent, _) = self.release_hold(conn, params, None).await?;
                Box::pin(self.obj_flush()).await;
                Ok(sent)
            }
            "hold_refuse" => {
                let reason = required(params, "reason")?;
                if reason.chars().count() > self.limits.get("noteChars").unwrap_or(512) as usize {
                    return Err(RpcError::invalid_params(
                        "reason takes at most 512 characters",
                    ));
                }
                self.judge_sweep().await?;
                let id = required(params, "id")?;
                let row = self.hold_row(id).await?;
                if text(&row, "state") != Some("held") {
                    return Err(no_hold(id));
                }
                let from = text(&row, "from_ep").ok_or_else(RpcError::internal)?;
                let by = self
                    .address_of(self.connection(conn)?.endpoint.as_deref().unwrap_or(""))
                    .await?;
                let reason = strip_control(reason);
                let mut detail = stored_detail(&row)?;
                detail["by"] = json!(by);
                detail["action"] = json!("refuse");
                detail["reason"] = json!(reason);
                self.resolve_hold(&row, "refused", Some(&by)).await?;
                self.audit("judge_override", Some(from), Some(id), detail)
                    .await?;
                self.judge_notice(from,&format!("relay: your message held for review as {id} was refused by your human: {reason}")).await?;
                self.hold_view(&self.hold_row(id).await?).await
            }
            _ => Err(RpcError::internal()),
        }
    }

    async fn claim_hold(
        &self,
        row: &Row,
        claim: &SqlValue,
        decision: Option<&[SqlValue]>,
    ) -> Result<Row, RpcError> {
        let id = text(row, "id").ok_or_else(RpcError::internal)?;
        let unavailable = || RpcError::new(ErrorCode::Unavailable, "cannot claim the hold");
        if crate::store::has_active() {
            return Err(unavailable());
        }
        if claim != &SqlValue::Null && self.store.origin() != StorageOrigin::Builtin(Engine::Sqlite)
        {
            return Err(RpcError::new(
                ErrorCode::Unavailable,
                "this store cannot commit a release together with its delivery, \
                 so local hold releases need the built-in SQLite store",
            ));
        }
        crate::store::transaction(self.store.clone(), async {
            if let Some(decision) = decision {
                for statement in [RELEASE_TABLE, RELEASE_TRIGGER, RELEASE_CLEANUP] {
                    self.store.all(statement, &[]).await?;
                }
                self.store
                    .all(
                        "INSERT OR REPLACE INTO judge_release
                         (slot, id, claim, from_ep, client_id, by, params, verdict,
                          fingerprint, redacted) VALUES (1, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
                        decision,
                    )
                    .await?;
            }
            let rows = self
                .store
                .all(
                    "UPDATE judge_holds SET state = 'releasing', claim = ?
                     WHERE id = ? AND state = 'held' AND expires_at > ? AND from_ep = ?
                     AND params = ? AND origin = ? AND verdict = ? RETURNING *",
                    &[
                        claim.clone(),
                        string(id),
                        SqlValue::Int(now_ms()),
                        row["from_ep"].clone(),
                        row["params"].clone(),
                        row["origin"].clone(),
                        row["verdict"].clone(),
                    ],
                )
                .await?;
            rows.into_iter().next().ok_or_else(|| no_hold(id))
        })
        .await
        .map_err(|error| {
            if error.data.is_none() {
                unavailable()
            } else {
                error
            }
        })
    }

    async fn release_hold(
        &mut self,
        conn: ConnectionId,
        params: &Map<String, Value>,
        shared: Option<SharedCore>,
    ) -> Result<(Value, Option<impl Future<Output = ()> + use<>>), RpcError> {
        let id = required(params, "id")?;
        self.load_policy().await?;
        if let Some(error) = &self.policy_error {
            return Err(RpcError::new(ErrorCode::PolicyRefused, error));
        }
        let redacted = params.get("redacted") == Some(&Value::Bool(true));
        let row = self.hold_row(id).await?;
        if text(&row, "state") != Some("held")
            || integer(&row, "expires_at").is_none_or(|at| at <= now_ms())
        {
            return Err(no_hold(id));
        }
        let from = text(&row, "from_ep").ok_or_else(RpcError::internal)?;
        let params = stored(&row, "params")?;
        let mut original = params.as_object().ok_or_else(RpcError::internal)?.clone();
        // a hold from before decisions may keep these members: never a checked decision or choice
        original.remove("decision");
        original.remove("choice");
        let mut sent = original.clone();
        let mut detail = stored_detail(&row)?;
        let by = self
            .address_of(self.connection(conn)?.endpoint.as_deref().unwrap_or(""))
            .await?;
        detail["by"] = json!(by);
        detail["action"] = json!(if redacted {
            "release_redacted"
        } else {
            "release"
        });
        if redacted {
            let verdict = stored(&row, "verdict")?;
            let spans =
                serde_json::from_value::<Vec<verdict::Redaction>>(verdict["redactions"].clone())
                    .map_err(|_| RpcError::internal())?;
            let applied = apply_redactions(params["body"].as_str().unwrap_or(""), &spans);
            if applied.n == 0 {
                return Err(RpcError::invalid_params(format!(
                    "hold {id} has no redactions: release it as it is or refuse it"
                )));
            }
            sent.insert("body".into(), json!(applied.text));
            detail["redacted"] = json!({"n":applied.n,"kinds":applied.kinds});
        }
        let origin = stored(&row, "origin")?;
        let external = self.obj.external.clone();
        let kept = if origin["objectives"] != true {
            None
        } else if external.is_some()
            && origin["obj"]["comment"].is_string()
            && ProviderAsk::target(&origin["obj"]).is_some()
        {
            Some(origin["obj"].clone())
        } else {
            Some(self.obj_held(id).await?)
        };
        let topic = super::topic_of(sent.get("to")).is_some();
        let remote = !topic && self.remote_send(sent.get("to")).await?;
        let provider = external
            .as_ref()
            .zip(kept.as_ref())
            .filter(|(_, tag)| !topic && params["kind"] == "request" && !tag["chat"].is_string());
        let client_id = crate::session::clean_text(sent.get("client_id"), "client_id", 128)?
            .unwrap_or_else(|| {
                sent.insert("client_id".into(), json!(id));
                id.to_owned()
            });
        if remote
            && let Some(bridge) = self.bridge()
            && matches!(
                bridge.forward_mode(),
                crate::bridge::link::ForwardMode::Down
            )
            && self.forwarded(from, &sent).await?.is_none()
            && self.outbox_kept(from, &client_id).await?.is_none()
        {
            return Err(bridge.unavailable());
        }

        let claim = if remote {
            SqlValue::Null
        } else {
            string(new_id("claim"))
        };
        // A provider ask consumes its claim in ProviderAsk::queue.
        let decision = if remote || provider.is_some() {
            None
        } else {
            let (params, verdict) = purged(&row)?;
            let ttl = self.limits.get("ttlDefaultS").unwrap_or(604800);
            Some(vec![
                string(id),
                claim.clone(),
                string(from),
                string(client_id),
                string(&by),
                string(params),
                string(verdict),
                string(super::fingerprint(
                    &original,
                    ttl,
                    &crate::messages::Origin::default(),
                )),
                detail
                    .get("redacted")
                    .map_or(SqlValue::Null, |v| string(v.to_string())),
            ])
        };
        let mut reset = RestoreOnDrop {
            store: (!remote).then(|| self.store.clone()),
            runtime: tokio::runtime::Handle::current(),
            id,
            claim: &claim,
        };
        let claimed = self
            .claim_hold(&row, &claim, decision.as_deref())
            .await
            .inspect_err(|_| reset.store = None)?;
        let ask =
            provider.map(|(external, tag)| ProviderAsk::release(external, tag, &claimed, &by));
        let delivery = async {
            let result = self
                .send_message(
                    from,
                    &sent,
                    crate::messages::Origin {
                        tty: origin["tty"].as_bool(),
                        unverified: origin["unverified"] == true,
                        link: origin["link"].as_str().map(|_| "session"),
                        objectives: kept.is_some(),
                        obj_tag: kept.as_ref().map(|k| (k["via"].as_str(), &k["obj"])),
                        provider_ask: ask.as_ref(),
                        ..crate::messages::Origin::default()
                    },
                )
                .await?;
            if remote && result["id"].as_str().is_none_or(str::is_empty) {
                return Err(RpcError::new(
                    ErrorCode::Unavailable,
                    "the hub did not confirm delivery",
                ));
            }
            let registration = match ask {
                Some(ask) => match ask.finish_release(self, &result).await {
                    Err(error) if remote => {
                        tracing::warn!(%error, %id, "confirmed ask registration failed");
                        None
                    }
                    other => other?,
                },
                None => None,
            };
            if !remote && result["duplicate"] == true && registration.is_none() {
                self.resolve_hold(&claimed, "released", Some(&by)).await?;
            }
            Ok((result, registration))
        }
        .await;
        if let Err(error) = &delivery
            && (!remote || definite_refusal(error))
        {
            restore_hold(self.store.as_ref(), id, &claim).await?;
        }
        reset.store = None;
        let (mut result, mut registration) = delivery?;
        let mut settle = remote && registration.is_none();
        if !remote && result["duplicate"] != true {
            match self.hold_row(id).await {
                Ok(row) if text(&row, "state") == Some("releasing") && row["claim"] == claim => {
                    tracing::error!(%id, "delivery committed without its release decision");
                    settle = true;
                }
                Err(error) => {
                    tracing::error!(%error, %id, "could not verify the release decision");
                    settle = true;
                }
                _ => {}
            }
        }
        if settle {
            match self
                .try_resolve_hold(&claimed, "released", Some(&by), false)
                .await
            {
                Ok(true) => {}
                Ok(false) => tracing::error!(%id, "delivered release lost its claim"),
                Err(error) => tracing::error!(%error, %id, "could not record delivered release"),
            }
        }
        if redacted {
            result["redacted"] = detail["redacted"].clone();
        }
        if (decision.is_none() || settle)
            && let Err(error) = self
                .judge_remember(
                    from,
                    &original,
                    &result,
                    &crate::messages::Origin::default(),
                )
                .await
        {
            tracing::warn!(%error, "released message receipt failed");
        }
        if let Err(error) = self
            .audit("judge_override", Some(from), Some(id), detail)
            .await
        {
            tracing::warn!(%error, "release audit failed");
        }
        let how = if redacted { " with redactions" } else { "" };
        let message = result["id"].as_str().unwrap_or("");
        let notice = format!(
            "relay: your message held for review as {id} was released by your human{how} \
             and delivered as {message}"
        );
        if let Err(error) = self.judge_notice(from, &notice).await {
            tracing::warn!(%error, "release notice failed");
        }
        if let Some((external, tag)) = provider
            && remote
            && registration.is_none()
        {
            match ProviderAsk::recover_forward(self, external, tag, id, message).await {
                Ok(recovered) => registration = Some(recovered),
                Err(error) => {
                    tracing::warn!(%error, %id, "could not queue the confirmed ask");
                    return Ok((result, None));
                }
            }
        }
        if let Some(registration) = registration {
            let ReleaseRegistration::New(registration, payload) = registration else {
                return Ok((result, None));
            };
            if let Some(shared) = shared {
                return Ok((result, Some(registration.dispatch(shared, payload))));
            }
            drop(registration);
            if let Some(external) = &self.obj.external {
                external.wake_jobs(self.obj.core());
            }
        } else if let Some(tag) = kept
            && let Err(error) = Box::pin(self.obj_hold_released(id, &tag, &result)).await
        {
            tracing::warn!(%error, %id, "released message objectives update failed");
        }
        Ok((result, None))
    }

    pub(super) async fn hold_row(&self, id: &str) -> Result<Row, RpcError> {
        self.store
            .all("SELECT * FROM judge_holds WHERE id = ?", &[string(id)])
            .await?
            .into_iter()
            .next()
            .ok_or_else(|| no_hold(id))
    }

    async fn hold_view(&self, row: &Row) -> Result<Value, RpcError> {
        let params = stored(row, "params")?;
        let verdict = stored(row, "verdict")?;
        Ok(
            json!({"id":text(row,"id"),"from":self.address_of(text(row,"from_ep").unwrap_or("")).await?,"to":verdict["to"],"state":text(row,"state"),"created_at":integer(row,"created_at").and_then(timestamp),"expires_at":integer(row,"expires_at").and_then(timestamp),"categories":verdict["categories"],"reason":verdict["reason"],"boundary":verdict["boundary"],"source":verdict["source"],"bytes":params["bytes"].as_u64().unwrap_or_else(||params["body"].as_str().unwrap_or("").len() as u64),"by":text(row,"by"),"resolved_at":integer(row,"resolved_at").and_then(timestamp)}),
        )
    }

    pub(crate) async fn resolve_hold(
        &self,
        row: &Row,
        state: &str,
        by: Option<&str>,
    ) -> Result<(), RpcError> {
        // A confirmed forward has no local claim and may have crossed expiry at the hub.
        let require_live = state == "released" && text(row, "claim").is_some();
        if !self.try_resolve_hold(row, state, by, require_live).await? {
            return Err(no_hold(text(row, "id").ok_or_else(RpcError::internal)?));
        }
        Ok(())
    }

    async fn try_resolve_hold(
        &self,
        row: &Row,
        state: &str,
        by: Option<&str>,
        require_live: bool,
    ) -> Result<bool, RpcError> {
        let (params, verdict) = purged(row)?;
        let id = text(row, "id").ok_or_else(RpcError::internal)?;
        let now = now_ms();
        let updated = self
            .store
            .all(
                "UPDATE judge_holds SET state = ?, by = ?, resolved_at = ?, params = ?,
                 verdict = ?, claim = NULL WHERE id = ? AND state = ? AND claim IS ?
                 AND (? = 0 OR expires_at > ?) RETURNING id",
                &[
                    string(state),
                    by.map_or(SqlValue::Null, string),
                    SqlValue::Int(now),
                    string(params),
                    string(verdict),
                    string(id),
                    string(text(row, "state").ok_or_else(RpcError::internal)?),
                    text(row, "claim").map_or(SqlValue::Null, string),
                    SqlValue::Int(i64::from(require_live)),
                    SqlValue::Int(now),
                ],
            )
            .await?;
        Ok(!updated.is_empty())
    }

    pub async fn judge_sweep(&mut self) -> Result<(), RpcError> {
        let now = now_ms();
        for row in self
            .store
            .all(
                "SELECT * FROM judge_holds
                 WHERE state IN ('held', 'releasing') AND expires_at <= ?",
                &[SqlValue::Int(now)],
            )
            .await?
        {
            let from = text(&row, "from_ep").ok_or_else(RpcError::internal)?;
            let id = text(&row, "id").ok_or_else(RpcError::internal)?;
            let detail = stored_detail(&row)?;
            if !self.try_resolve_hold(&row, "expired", None, false).await? {
                continue;
            }
            self.audit("judge_expire", Some(from), Some(id), detail)
                .await?;
            let releasing = text(&row, "state") == Some("releasing");
            let unknown = releasing && text(&row, "claim").is_none();
            let outcome = if unknown {
                "with delivery unconfirmed"
            } else if releasing {
                "before delivery"
            } else {
                "without review and was not delivered"
            };
            self.judge_notice(
                from,
                &format!("relay: your message held for review as {id} expired {outcome}"),
            )
            .await?;
            if !unknown && let Err(error) = Box::pin(self.obj_hold_refused(id)).await {
                tracing::warn!(%error, "an expired hold's chat turn was not taken back");
            }
        }
        self.store.all("DELETE FROM judge_holds WHERE state IN ('released','refused','expired') AND resolved_at <= ?",&[SqlValue::Int(now-self.limits.get("auditKeepS").unwrap_or(2_592_000) as i64*1000)]).await?;
        self.store
            .all(
                "DELETE FROM judge_sent WHERE created_at <= ?",
                &[SqlValue::Int(
                    now - self.limits.get("idempotencyS").unwrap_or(86400) as i64 * 1000,
                )],
            )
            .await?;
        self.judge.sweep(now);
        Ok(())
    }

    pub(crate) async fn judge_notice(
        &mut self,
        endpoint: &str,
        body: &str,
    ) -> Result<(), RpcError> {
        let Some(target) = self.by_id(endpoint).await? else {
            return Ok(());
        };
        let relay = self
            .by_handle("_relay")
            .await?
            .ok_or_else(RpcError::internal)?;
        let now = now_ms();
        let expires = now + self.limits.get("ttlDefaultS").unwrap_or(604800) as i64 * 1000;
        let id = new_id("msg");
        crate::store::transaction(self.store.clone(),async {
            self.store.all("INSERT INTO messages (id,thread,kind,from_ep,to_addr,body,mime,data_class,attachments,hop,created_at,expires_at) VALUES (?,?,'status',?,?,?,'text/plain','public','[]',0,?,?)",&[string(&id),string(new_id("thr")),string(text(&relay,"id").unwrap_or("")),string(address(&target)),string(body),SqlValue::Int(now),SqlValue::Int(expires)]).await?;
            self.store.all("INSERT INTO deliveries (message_id,endpoint,expires_at) VALUES (?,?,?)",&[string(&id),string(endpoint),SqlValue::Int(expires)]).await?;
            self.store.all("UPDATE endpoints SET mail_at = ? WHERE id = ?",&[SqlValue::Int(now),string(endpoint)]).await?;
            Ok::<_,RpcError>(())
        }).await?;
        self.state.wake(endpoint);
        Ok(())
    }
}
