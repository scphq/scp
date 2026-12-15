//! The relay judge of an account's own sends, as a hosted hub runs it, and the holds it keeps for review.
use super::*;
use scp_core::judge::{
    JudgeGate, hash,
    provider::{self, JudgeClient},
    verdict::{Redaction, Verdict, apply_redactions},
};
use scp_core::protocol::LIMITS;
use scp_core::scrub::{find_secret, strip_control};
use scp_relay_store::{
    Account, Event, EventLog, Hold, HoldRelease, ObjectiveRecipient, RelayStore, StoreError,
};
use validation::server_fields;

const KEY_ENVS: [&str; 2] = ["JUDGE_API_KEY", "OPENROUTER_API_KEY"];
const BOUNDARY: &str = "* to *";

/// An operator's relay judge: it enforces, fails open when the model errs or does not answer in 12 s,
/// and judges every send between an account's own endpoints, with no budget of its own.
pub struct JudgeSetup {
    policy: Value,
    client: Option<Arc<dyn JudgeClient>>,
}
impl JudgeSetup {
    /// The judge of `provider/model` (provider `openrouter` when unset), at `url` in place of the
    /// provider's public API base, keyed by `JUDGE_API_KEY` or else `OPENROUTER_API_KEY` as `key`
    /// reads them. None without a model or a key; an error for a provider, model or URL it cannot call.
    pub fn new(
        model: Option<&str>,
        provider_name: Option<&str>,
        url: Option<&str>,
        key: impl Fn(&str) -> Option<String>,
    ) -> std::result::Result<Option<Self>, String> {
        let Some(model) = model.map(str::trim).filter(|m| !m.is_empty()) else {
            return Ok(None);
        };
        let provider_name = provider_name
            .map(str::trim)
            .filter(|p| !p.is_empty())
            .unwrap_or("openrouter");
        let id = format!("{provider_name}/{model}");
        let url = url
            .map(str::trim)
            .filter(|u| !u.is_empty())
            .map(provider::base_url)
            .transpose()?;
        provider::model(&id, url.as_deref()).map_err(|_| {
            "the judge provider is openrouter, openai or anthropic, and the model a name of at most 128 letters, digits and ._:/-".to_owned()
        })?;
        let Some(key_env) = KEY_ENVS
            .into_iter()
            .find(|name| key(name).is_some_and(|k| !k.trim().is_empty()))
        else {
            return Ok(None);
        };
        let mut model = json!({"id":id,"effort":"medium","key_env":key_env});
        if let Some(url) = url {
            model["url"] = json!(url);
        }
        Ok(Some(Self {
            policy: policy(model),
            client: None,
        }))
    }
    /// The same judge asking `client` in place of a provider.
    pub fn with_client(model: &str, client: Arc<dyn JudgeClient>) -> Self {
        Self {
            policy: policy(json!({"id":model,"effort":"medium","key_env":KEY_ENVS[0]})),
            client: Some(client),
        }
    }
    /// The `provider/name` the judge asks.
    pub fn model(&self) -> &str {
        self.policy["model"]["id"].as_str().unwrap_or_default()
    }
}
fn policy(model: Value) -> Value {
    json!({"mode":"enforce","fail":"open","timeout_s":12,"model":model,"budget":{"per_minute":"Infinity","per_hour":"Infinity"},"boundaries":[{"from":"*","to":"*"}]})
}
/// An account's judge state: budgets per endpoint and lineage tree as the hub's pair and tree rates.
pub(super) fn gate(limits: &crate::http::Limits, setup: Option<&JudgeSetup>) -> JudgeGate {
    let mut gate = JudgeGate::new(
        [
            "pairPerMinute",
            "pairPerHour",
            "treePerMinute",
            "treePerHour",
        ]
        .map(|k| limits.cap(k)),
    );
    if let Some(setup) = setup {
        if let Some(client) = &setup.client {
            gate.set_client(client.clone());
        }
        gate.configure(Some(&setup.policy));
    }
    gate
}
pub(super) fn endpoint_address(account: &str, e: &Endpoint) -> String {
    if super::retired(e) {
        format!("{account}/{}", e.handle)
    } else if e.kind == "human" && e.machine.is_empty() {
        format!("{account}/")
    } else if e.kind == "system" {
        format!("{account}/relay")
    } else {
        format!("{account}/{}/{}", e.machine, e.handle)
    }
}
/// A judge audit row as an agent reads it: no reason, and of the redactions only their count.
pub(super) fn detail_for_agents(detail: &mut Value) {
    if let Some(map) = detail.as_object_mut() {
        map.remove("reason");
        match map.remove("redacted").and_then(|r| r.get("n").cloned()) {
            Some(n) if n.is_number() => {
                map.insert("redacted".into(), json!({"n":n}));
            }
            _ => {}
        }
    }
}
fn no_hold(id: &str) -> Error {
    Error::new("not_found", &format!("no held message {id}"))
}
fn reused(client_id: &str) -> Error {
    invalid(&format!(
        "client_id {client_id} was already used for a different message"
    ))
}
fn no_judge() -> Error {
    Error::new("not_found", "this relay has no judge")
}
fn targets(p: &Value) -> Vec<String> {
    match &p["to"] {
        Value::Array(a) => a
            .iter()
            .map(|v| v.as_str().map_or_else(|| v.to_string(), str::to_owned))
            .collect(),
        Value::String(s) => vec![s.clone()],
        v => vec![v.to_string()],
    }
}
/// What makes two sends under one client_id the same message.
fn fingerprint(p: &Value) -> String {
    let mut to: Vec<String> = targets(p);
    to.sort();
    let mut paths: Vec<_> = p["attachments"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|a| a["path"].clone())
        .collect();
    paths.sort_by_key(Value::to_string);
    let get = |k: &str, default: Value| p.get(k).cloned().unwrap_or(default);
    hash(
        &json!([
            to,
            p.get("body"),
            get("kind", json!("message")),
            get("thread", Value::Null),
            get("reply_to", Value::Null),
            get("data_class", json!("public")),
            paths,
            get("mime", Value::Null),
            get("ttl_s", json!(LIMITS.ttl_default_s)),
            get("require_reply", Value::Null)
        ])
        .to_string(),
    )
}
fn held_result(id: &str, p: &Value) -> Value {
    json!({"id":id,"thread":p.get("thread").and_then(Value::as_str).unwrap_or(""),"hop":0,"deliveries":[],"held":{"hold_id":id,"side":"local"}})
}
/// The topic a publish goes to, recorded in its judge rows so only those who may see it are shown them.
fn topic_of(p: &Value) -> Option<&str> {
    p["to"]
        .as_str()
        .map(str::trim)
        .filter(|to| scp_core::topic::is_topic(to))
}
// A thread can require a holder check, but cannot confer a trusted objectives tag.
fn legacy_objective_hold(p: &Value) -> bool {
    if !p["to"].is_string() || topic_of(p).is_some() {
        return false;
    }
    let thread = string(p, "thread");
    (p["kind"] == "request" && thread.starts_with("obj:"))
        || (p.get("kind").is_none() && thread.starts_with("chat:"))
}
fn detail(verdict: &Verdict, body: &str, to: &[String]) -> Value {
    let mut detail = json!({"side":"local","boundary":BOUNDARY,"prompt_version":verdict.prompt_version,"categories":verdict.categories,"sha256":hash(body),"verdict":verdict.verdict,"source":verdict.source,"reason":verdict.reason,"to":to});
    if let Some(model) = &verdict.model {
        detail["model"] = json!(model);
    }
    if let Some(ms) = verdict.ms {
        detail["ms"] = json!(ms);
    }
    detail
}
fn parsed(raw: &str) -> Result<Value> {
    serde_json::from_str(raw).map_err(|_| Error::new("unavailable", "invalid stored hold"))
}
fn stored_detail(hold: &Hold) -> Result<Value> {
    let verdict = parsed(&hold.verdict)?;
    let params = parsed(&hold.params)?;
    let mut detail = json!({"side":"local","boundary":verdict["boundary"],"prompt_version":verdict["prompt_version"],"categories":verdict["categories"],"sha256":params["sha256"].as_str().map(str::to_owned).unwrap_or_else(||hash(params["body"].as_str().unwrap_or(""))),"verdict":verdict["verdict"],"to":verdict["to"]});
    if let Some(model) = verdict.get("model") {
        detail["model"] = model.clone();
    }
    if let Some(topic) = topic_of(&params) {
        detail["topic"] = json!(topic);
    }
    Ok(detail)
}
/// A hold as a reviewer lists it: never the body.
pub(super) fn hold_view(account: &str, endpoints: &[Endpoint], hold: &Hold) -> Value {
    let params: Value = serde_json::from_str(&hold.params).unwrap_or(Value::Null);
    let verdict: Value = serde_json::from_str(&hold.verdict).unwrap_or(Value::Null);
    let from = endpoints
        .iter()
        .find(|e| e.id == hold.from_ep)
        .map_or_else(|| hold.from_ep.clone(), |e| endpoint_address(account, e));
    json!({"id":hold.id,"from":from,"to":verdict["to"],"state":hold.state,"created_at":iso(hold.created_at),"expires_at":iso(hold.expires_at),"categories":verdict["categories"],"reason":verdict["reason"],"boundary":verdict["boundary"],"source":verdict["source"],"bytes":params["bytes"].as_u64().unwrap_or_else(||params["body"].as_str().unwrap_or("").len() as u64),"by":hold.by,"resolved_at":hold.resolved_at.map(iso)})
}
/// The holds of an account, newest first, read from the store.
pub async fn holds(
    store: &dyn RelayStore,
    account: &Account,
    state: Option<&str>,
) -> std::result::Result<Value, scp_relay_store::StoreError> {
    let endpoints = store.endpoints(&account.id, None).await?;
    let holds = store.holds(&account.id, state, 200).await?;
    Ok(
        json!({"holds":holds.iter().map(|h|hold_view(&account.handle,&endpoints,h)).collect::<Vec<_>>()}),
    )
}
/// One hold of an account as a reviewer lists it, read from the store.
pub async fn hold(
    store: &dyn RelayStore,
    account: &Account,
    id: &str,
) -> std::result::Result<Option<Value>, scp_relay_store::StoreError> {
    let Some(hold) = store.hold(&account.id, id).await? else {
        return Ok(None);
    };
    let endpoints = store.endpoints(&account.id, None).await?;
    Ok(Some(hold_view(&account.handle, &endpoints, &hold)))
}
/// A reviewer's decision the hub applies while it runs: release, optionally redacted, or refuse with a reason.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Review {
    pub action: String,
    pub by: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(default)]
    pub redacted: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failed: Option<Value>,
}
impl Review {
    /// Whether a stored hold can still take a decision.
    pub fn check_hold(hold: &Hold) -> std::result::Result<(), String> {
        if hold.state == "releasing" {
            return Err(format!(
                "delivery of {} is unconfirmed (expires at {})",
                hold.id,
                iso(hold.expires_at)
            ));
        }
        if hold.state != "held" || hold.expires_at <= crate::now_ms() {
            return Err(no_hold(&hold.id).message);
        }
        Ok(())
    }

    /// Checks a reviewer's input as the console takes it.
    pub fn new(
        action: &str,
        by: &str,
        reason: Option<&str>,
        redacted: bool,
    ) -> std::result::Result<Self, String> {
        let by = by.trim();
        if by.is_empty() || by.chars().count() > 254 {
            return Err("name who reviewed the hold, in at most 254 characters".into());
        }
        let reason = match action {
            "release" => None,
            "refuse" => {
                let reason = reason
                    .map(str::trim)
                    .filter(|r| !r.is_empty())
                    .ok_or("give a reason for refusing the message, in at most 280 characters")?;
                if reason.chars().count() > 280 {
                    return Err("give a reason of at most 280 characters".into());
                }
                Some(strip_control(reason))
            }
            _ => return Err("a review releases or refuses".into()),
        };
        Ok(Self {
            action: action.into(),
            by: by.into(),
            reason,
            redacted: redacted && action == "release",
            failed: None,
        })
    }
}

#[derive(Clone)]
pub(super) struct JudgedSend {
    fingerprint: Option<String>,
    redacted: Option<Value>,
}

#[derive(Clone)]
pub(super) struct Release {
    hold: Hold,
    fingerprint: String,
    detail: Value,
    recipient: Option<Box<ObjectiveRecipient>>,
}

impl Connection {
    pub(super) fn delivery_expiry(&self, expires: i64) -> i64 {
        self.release
            .as_ref()
            .map_or(expires, |r| expires.min(r.hold.expires_at))
    }

    pub(super) fn stage_judgment(&self, changes: &mut HubWrite, result: &mut Value) -> Result<()> {
        if let Some(judged) = &self.judged {
            changes.judge_fingerprint = judged.fingerprint.clone();
            if let Some(redacted) = &judged.redacted {
                result["redacted"] = redacted.clone();
            }
        }
        let Some(release) = &self.release else {
            return Ok(());
        };
        let mut hold = release.hold.clone();
        let now = crate::now_ms();
        if hold.expires_at <= now {
            return Err(no_hold(&hold.id));
        }
        hold.resolved_at = Some(now);
        changes.require_objective_recipient = release.recipient.clone();
        if let Some(recipient) = &release.recipient
            && hold.state == "refused"
        {
            changes.events.push(obj::carry_drop(&recipient.endpoint));
        } else {
            if let Some(redacted) = release.detail.get("redacted") {
                result["redacted"] = redacted.clone();
            }
            changes.events.push(super::audit(
                "judge_override",
                Some(&hold.from_ep),
                Some(&hold.id),
                release.detail.clone(),
            ));
        }
        changes.release = Some(Box::new(HoldRelease {
            hold,
            fingerprint: release.fingerprint.clone(),
            result: result.clone(),
        }));
        Ok(())
    }

    pub(super) fn after_delivery(&self, result: Result<()>) -> Result<()> {
        if self.release.is_some() && result.is_err() {
            tracing::warn!("notification after hold release failed");
            return Ok(());
        }
        result
    }
}

impl AccountHub {
    pub(super) async fn mark_hub_credential(&mut self, conn: &Connection) -> Result<()> {
        let Some(grant) = &conn.grant else {
            return Ok(());
        };
        if self.hub_credentials.contains(&grant.token_id) {
            return Ok(());
        }
        self.store
            .mark_hub_credential(&self.account_id, &grant.token_id, crate::now_ms())
            .await?;
        self.hub_credentials.insert(grant.token_id.clone());
        Ok(())
    }
    pub(super) async fn judging(&self) -> Result<bool> {
        Ok(self.judge_setup.is_some() && self.store.judge_enabled(&self.account_id).await?)
    }
    async fn judge_audit(
        &self,
        kind: &str,
        endpoint: &str,
        reference: Option<&str>,
        detail: Value,
    ) -> Result<()> {
        self.store
            .append_event(
                &self.account_id,
                EventLog::Audit,
                Event {
                    id: 0,
                    at: crate::now_ms(),
                    kind: kind.into(),
                    endpoint: Some(endpoint.into()),
                    reference: reference.map(str::to_owned),
                    detail: detail.to_string(),
                },
            )
            .await?;
        Ok(())
    }
    async fn try_judge_audit(&self, kind: &str, endpoint: &str, id: &str, detail: Value) {
        if self
            .judge_audit(kind, endpoint, Some(id), detail)
            .await
            .is_err()
        {
            tracing::warn!(kind = kind, "judge audit unavailable");
        }
    }

    pub(super) async fn judge_notice(&self, endpoint: &str, text: &str) {
        let Ok(rows) = self.endpoints().await else {
            tracing::warn!("hold notice recipient unavailable");
            return;
        };
        if let Some(sender) = rows.iter().find(|e| e.id == endpoint)
            && self
                .post_notice(Some(sender), false, text, HubWrite::default())
                .await
                .is_err()
        {
            tracing::warn!("hold notice unavailable");
        }
    }

    pub(super) async fn held_retry(&self, from: &str, p: &Value) -> Result<Option<Value>> {
        let Some(key) = send::client_key(p)? else {
            return Ok(None);
        };
        let key = key.as_str();
        let mut held = self.store.waiting_hold(&self.account_id, from, key).await?;
        if held.is_none() {
            let keys = self.store.waiting_hold_keys(&self.account_id, from).await?;
            if let Some(raw) = keys.into_iter().find(|raw| {
                send::client_key(&json!({"client_id":raw}))
                    .is_ok_and(|clean| clean.as_deref() == Some(key))
            }) {
                held = self
                    .store
                    .waiting_hold(&self.account_id, from, &raw)
                    .await?;
            }
        }
        let Some(held) = held else {
            return Ok(None);
        };
        if fingerprint(&parsed(&held.params)?) != fingerprint(p) {
            return Err(reused(key));
        }
        Ok(Some(held_result(&held.id, p)))
    }

    /// A send or ask of this account: judged before delivery while the account's judge is on, else delivered as it is.
    pub(super) async fn judged_send(
        &mut self,
        c: &Connection,
        from: &str,
        p: &Value,
        floor: u64,
    ) -> Result<Value> {
        if let Some(held) = self.held_retry(from, p).await? {
            return Ok(held);
        }
        let Some(body) = p["body"]
            .as_str()
            .filter(|b| b.len() as u64 <= LIMITS.body_bytes)
        else {
            return self.send_message(c, from, p, floor, false).await;
        };
        let client_id = send::client_key(p)?;
        let seen = match &client_id {
            Some(key) => self.judge_seen(from, key, p).await.transpose(),
            None => None,
        };
        if let Some(Ok(result)) = &seen
            && result["objectives_mail_dropped"] == true
        {
            return Err(obj::recipient_changed());
        }
        if seen.is_none() && !self.judging().await? {
            return self.send_message(c, from, p, floor, false).await;
        }
        if find_secret(body).is_some() {
            let _ = self
                .refusal(
                    Some(from),
                    None,
                    json!({"code":"secret_refused"}),
                    crate::now_ms(),
                )
                .await;
            return Err(Error::new(
                "secret_refused",
                "the input looks like it carries a credential",
            ));
        }
        let rows = self.endpoints().await?;
        let Some(sender) = rows.iter().find(|e| e.id == from).cloned() else {
            return self.send_message(c, from, p, floor, false).await;
        };
        if self.has_foreign(&p["to"]) {
            let to = targets(p);
            self.judge_audit("judge_skipped", from, None, json!({"side":"local","boundary":"other account","prompt_version":scp_core::judge::verdict::PROMPT_VERSION,"categories":[],"sha256":hash(body),"verdict":"skipped","reason":"other_account_judged_by_hub","to":to})).await?;
            return self.send_message(c, from, p, floor, false).await;
        }
        let kind = p.get("kind").and_then(Value::as_str).unwrap_or("message");
        let checked = match server_fields(p) {
            Ok(()) if p["to"].as_str().is_some_and(scp_core::topic::is_topic) => self
                .topic_audience(&sender, &p["to"], &rows, sender.kind == "human" && c.tty)
                .await
                .map(|reach| (None, Vec::new(), self.first_audience(reach))),
            Ok(()) => self.send_targets(c, from, p, kind, &sender, &rows).await,
            Err(e) => Err(e),
        };
        let Ok((_, _, recipients)) = checked else {
            return self.send_message(c, from, p, floor, false).await;
        };
        if let Some(result) = seen {
            return result;
        }
        if let Some(record) = self.prior_send(from, client_id.as_deref(), None).await? {
            return self
                .send_with_prior(c, from, p, floor, false, Some(record))
                .await;
        }
        if recipients.is_empty() {
            return self.send_message(c, from, p, floor, false).await;
        }
        if client_id.is_some() && !self.store.atomic_judge_fingerprint() {
            return Err(Error::new(
                "unavailable",
                "this host cannot save judged sends atomically",
            ));
        }
        let ttl = match p.get("ttl_s") {
            None => LIMITS.ttl_default_s as i64,
            Some(v) => v
                .as_i64()
                .filter(|n| *n > 0 && *n as u64 <= LIMITS.ttl_max_s)
                .ok_or_else(|| invalid(&format!("ttl_s must be 1 to {}", LIMITS.ttl_max_s)))?,
        };
        let to: Vec<String> = recipients.iter().map(|e| self.address(e)).collect();
        let tree = fields(&sender)["tree"]
            .as_str()
            .and_then(|root| {
                rows.iter()
                    .find(|e| e.machine == sender.machine && e.handle == root)
            })
            .map_or_else(|| from.to_owned(), |root| root.id.clone());
        self.judge
            .spend(from, &tree, crate::now_ms())
            .map_err(|e| Error::rate(&e.message, e.retry_after))?;
        let verdict = self
            .judge
            .judge(
                body,
                &self.address(&sender),
                &[(BOUNDARY.to_owned(), to.clone())],
            )
            .await;
        if self.judge.has_pending() {
            return Err(Error::new(
                "unavailable",
                "the relay judge answers once the account is released",
            ));
        }
        let mut detail = detail(&verdict, body, &to);
        if let Some(topic) = topic_of(p) {
            detail["topic"] = json!(topic);
        }
        match verdict.verdict.as_str() {
            "refuse" => {
                self.judge_audit("judge_refuse", from, None, detail).await?;
                let categories = if verdict.categories.is_empty() {
                    "no category".to_owned()
                } else {
                    verdict.categories.join(", ")
                };
                let mut error = Error::new(
                    "judge_refused",
                    &format!(
                        "the relay judge refused this message (local; {categories}): {}",
                        verdict.reason
                    ),
                );
                error.details = Some(Box::new(
                    json!({"side":"local","categories":verdict.categories,"reason":verdict.reason}),
                ));
                Err(error)
            }
            "hold" => self.hold(c, from, p, &verdict, &to, ttl, detail).await,
            _ => {
                let mut sent;
                let params = if verdict.verdict == "redact" {
                    let applied = apply_redactions(body, &verdict.redactions);
                    sent = p.clone();
                    sent["body"] = json!(applied.text);
                    detail["redacted"] = json!({"n":applied.n,"kinds":applied.kinds});
                    &sent
                } else {
                    p
                };
                let mut conn = c.clone();
                conn.judged = Some(Box::new(JudgedSend {
                    fingerprint: client_id.map(|_| fingerprint(p)),
                    redacted: detail.get("redacted").cloned(),
                }));
                let result = self.send_message(&conn, from, params, floor, false).await?;
                if result["duplicate"] != true
                    && (verdict.source == "error" || verdict.verdict == "redact")
                {
                    let kind = if verdict.source == "error" {
                        "judge_skipped"
                    } else {
                        "judge_redact"
                    };
                    self.try_judge_audit(kind, from, string(&result, "id"), detail)
                        .await;
                }
                Ok(result)
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn hold(
        &mut self,
        c: &Connection,
        from: &str,
        p: &Value,
        verdict: &Verdict,
        to: &[String],
        ttl: i64,
        detail: Value,
    ) -> Result<Value> {
        let now = crate::now_ms();
        let id = validation::new_id("hold_");
        let mut stored = p.clone();
        stored["client_id"] = json!(send::client_key(p)?.as_deref().unwrap_or(&id));
        // a hold never keeps a decision or choice (SPEC 7.14): a hub serves neither
        if let Some(params) = stored.as_object_mut() {
            params.remove("decision");
            params.remove("choice");
        }
        let mut record = serde_json::to_value(verdict)
            .map_err(|_| Error::new("unavailable", "the hold could not be stored"))?;
        record["boundary"] = json!(BOUNDARY);
        record["to"] = json!(to);
        let mut origin = json!({"tty":c.tty,"machine":c.machine});
        if let Some(holder) = &c.obj_holder {
            origin["obj_holder"] = json!(holder);
            origin["obj_tag"] = json!(c.obj_tag);
        }
        self.store
            .put_hold(
                &self.account_id,
                Hold {
                    id: id.clone(),
                    from_ep: from.into(),
                    client_id: stored["client_id"].as_str().map(str::to_owned),
                    params: stored.to_string(),
                    origin: origin.to_string(),
                    verdict: record.to_string(),
                    created_at: now,
                    expires_at: now + ttl * 1000,
                    state: "held".into(),
                    by: None,
                    resolved_at: None,
                    review: None,
                },
            )
            .await?;
        #[cfg(test)]
        if c.obj_tag.is_some() {
            self.pause_ask(obj_tests::AskPoint::Held).await;
        }
        self.try_judge_audit("judge_hold", from, &id, detail).await;
        Ok(held_result(&id, p))
    }

    /// An earlier judged send under the send's client_id.
    async fn judge_seen(&self, from: &str, client_id: &str, p: &Value) -> Result<Option<Value>> {
        let now = crate::now_ms();
        let since = now - LIMITS.idempotency_s as i64 * 1000;
        let mut saved = self
            .store
            .judge_sent(&self.account_id, from, client_id, since)
            .await?;
        if saved.is_none()
            && let Some(raw) = p["client_id"].as_str()
            && raw != client_id
        {
            saved = self
                .store
                .judge_sent(&self.account_id, from, raw, since)
                .await?;
        }
        if let Some((seen, result)) = saved {
            if seen != fingerprint(p) {
                return Err(reused(client_id));
            }
            return send::duplicate(parsed(&result)?, client_id, now).map(Some);
        }
        Ok(None)
    }

    /// The judged audience of a publish: what its first round read, of which later rounds judge only those still reached.
    fn first_audience(&mut self, mut reach: Vec<Endpoint>) -> Vec<Endpoint> {
        let first = self
            .audience
            .get_or_insert_with(|| reach.iter().map(|e| e.id.clone()).collect());
        reach.retain(|e| first.contains(&e.id));
        reach
    }

    async fn reviewable(&self, id: &str) -> Result<Hold> {
        let hold = self
            .store
            .hold(&self.account_id, id)
            .await?
            .ok_or_else(|| no_hold(id))?;
        Review::check_hold(&hold).map_err(|message| Error::new("not_found", &message))?;
        if self.judge_setup.is_none() {
            return Err(no_judge());
        }
        #[cfg(test)]
        Self::pause_review().await;
        Ok(hold)
    }

    pub(super) async fn release_write<T>(
        &self,
        c: &Connection,
        write: scp_relay_store::Result<T>,
        map: fn(StoreError) -> Error,
    ) -> Result<T> {
        if let Err(StoreError::NotFound) = &write
            && let Some(release) = &c.release
        {
            self.reviewable(&release.hold.id).await?;
        }
        write.map_err(map)
    }

    pub(super) async fn holds_view(&self, state: Option<&str>) -> Result<Value> {
        if self.judge_setup.is_none() {
            return Err(no_judge());
        }
        let endpoints = self.all_endpoints().await?;
        let holds = self.store.holds(&self.account_id, state, 200).await?;
        Ok(
            json!({"holds":holds.iter().map(|h|hold_view(&self.handle,&endpoints,h)).collect::<Vec<_>>()}),
        )
    }

    /// Delivers a held message as its sender, as stored or redacted: every check of a send runs again.
    pub(super) async fn hold_release(
        &mut self,
        id: &str,
        redacted: bool,
        by: &str,
    ) -> Result<Value> {
        let mut hold = self.reviewable(id).await?;
        if !self.store.atomic_hold_release() {
            return Err(Error::new(
                "unavailable",
                "this host cannot release holds atomically",
            ));
        }
        let params = parsed(&hold.params)?;
        hold.client_id = send::client_key(&params)?;
        let mut sent = params.clone();
        let mut detail = stored_detail(&hold)?;
        detail["by"] = json!(by);
        detail["action"] = json!(if redacted {
            "release_redacted"
        } else {
            "release"
        });
        if redacted {
            let verdict = parsed(&hold.verdict)?;
            let spans: Vec<Redaction> =
                serde_json::from_value(verdict["redactions"].clone()).unwrap_or_default();
            let applied = apply_redactions(params["body"].as_str().unwrap_or(""), &spans);
            if applied.n == 0 {
                return Err(invalid(&format!(
                    "hold {id} has no redactions: release it as it is or refuse it"
                )));
            }
            sent["body"] = json!(applied.text);
            detail["redacted"] = json!({"n":applied.n,"kinds":applied.kinds});
        }
        let origin = parsed(&hold.origin)?;
        let machine = string(&origin, "machine");
        let from = hold.from_ep.clone();
        let kept = self.obj_held(id).await?;
        let recorded =
            kept.is_some() || origin.get("obj_holder").is_some() || origin.get("obj_tag").is_some();
        let (recipient, obj_holder) = if recorded || legacy_objective_hold(&sent) {
            let (expected, holder) = self
                .obj_release_recipient(
                    &sent["to"],
                    &origin,
                    kept.as_ref(),
                    hold.created_at,
                    (!recorded).then_some(machine),
                )
                .await?;
            (Some(Box::new(expected)), holder)
        } else {
            (None, None)
        };
        let dropped = recipient.is_some() && obj_holder.is_none();
        let state = if dropped { "refused" } else { "released" };
        let conn = Connection {
            machine: machine.into(),
            tty: origin["tty"] == true,
            obj_holder,
            obj_tag: kept
                .as_ref()
                .map(|kept| (kept["via"].clone(), kept["obj"].clone()))
                .or_else(|| serde_json::from_value(origin["obj_tag"].clone()).ok()),
            release: Some(Box::new(Release {
                hold: Self::resolved_hold(hold, state, Some(by))?,
                fingerprint: fingerprint(&params),
                detail,
                recipient,
            })),
            ..Connection::default()
        };
        if dropped {
            let rows = self.endpoints().await?;
            let mut changes = HubWrite::default();
            conn.stage_judgment(&mut changes, &mut json!({"objectives_mail_dropped":true}))?;
            if let Some(sender) = rows.iter().find(|e| e.id == from) {
                changes.require_endpoints.push((
                    sender.id.clone(),
                    sender.machine.clone(),
                    sender.handle.clone(),
                ));
                let notice = format!(
                    "relay: your message held for review as {id} was not delivered because the objectives recipient changed"
                );
                if let Err(error) = self
                    .post_notice(Some(sender), false, &notice, changes)
                    .await
                {
                    self.reviewable(id).await?;
                    return Err(error);
                }
            } else {
                let write = self.store.hub_write(&self.account_id, changes).await;
                self.release_write(&conn, write, Error::from).await?;
            }
            self.obj_hold_refused(id).await;
            return Err(obj::recipient_changed());
        }
        let mut result = self.send_message(&conn, &from, &sent, 0, false).await?;
        if result["duplicate"] == true {
            // An earlier delivery already committed, so the send skipped route_message.
            let mut changes = HubWrite::default();
            conn.stage_judgment(&mut changes, &mut result)?;
            let write = self.store.hub_write(&self.account_id, changes).await;
            self.release_write(&conn, write, Error::from).await?;
        }
        if let Some(kept) = &kept {
            self.obj_held_sent(id, kept, string(&result, "id")).await;
        }
        let notice = format!(
            "relay: your message held for review as {id} was released by your human{} and delivered as {}",
            if redacted { " with redactions" } else { "" },
            string(&result, "id")
        );
        self.judge_notice(&from, &notice).await;
        Ok(result)
    }

    /// Refuses a held message: it is never delivered, and its sender hears the reviewer's reason.
    pub(super) async fn hold_refuse(&mut self, id: &str, reason: &str, by: &str) -> Result<Value> {
        if self.judge_setup.is_none() {
            return Err(no_judge());
        }
        self.expire_holds(crate::now_ms()).await?;
        let hold = self.reviewable(id).await?;
        let mut detail = stored_detail(&hold)?;
        let endpoints = self.all_endpoints().await?;
        let resolved = Self::resolved_hold(hold, "refused", Some(by))?;
        if !self
            .store
            .update_hold(&self.account_id, resolved.clone(), "held")
            .await?
        {
            return Err(no_hold(id));
        }
        self.obj_hold_refused(id).await;
        detail["by"] = json!(by);
        detail["action"] = json!("refuse");
        detail["reason"] = json!(reason);
        self.try_judge_audit("judge_override", &resolved.from_ep, id, detail)
            .await;
        let notice = format!(
            "relay: your message held for review as {id} was refused by your human: {reason}"
        );
        self.judge_notice(&resolved.from_ep, &notice).await;
        Ok(hold_view(&self.handle, &endpoints, &resolved))
    }

    fn resolved_hold(mut hold: Hold, state: &str, by: Option<&str>) -> Result<Hold> {
        let mut params = parsed(&hold.params)?;
        let body = params
            .as_object_mut()
            .and_then(|p| p.remove("body"))
            .unwrap_or(Value::Null);
        let body = body.as_str().unwrap_or("");
        params["bytes"] = json!(body.len());
        params["sha256"] = json!(hash(body));
        let mut verdict = parsed(&hold.verdict)?;
        verdict["redactions"] = json!(
            verdict["redactions"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|r| json!({"kind":r["kind"]}))
                .collect::<Vec<_>>()
        );
        hold.params = params.to_string();
        hold.verdict = verdict.to_string();
        hold.state = state.into();
        hold.by = by.map(str::to_owned);
        hold.resolved_at = Some(crate::now_ms());
        hold.review = None;
        Ok(hold)
    }

    async fn expire_holds(&mut self, now: i64) -> Result<()> {
        let mut due = self.store.due_holds(&self.account_id, now).await?;
        // Older stores omit unconfirmed releases from due_holds, blocking all new keys.
        if !self.store.lists_waiting_hold_keys() && !due.iter().any(|h| h.state == "releasing") {
            due.extend(
                self.store
                    .holds(&self.account_id, Some("releasing"), 1000)
                    .await?,
            );
        }
        for hold in due {
            if hold.expires_at > now {
                continue;
            }
            let detail = stored_detail(&hold)?;
            let expired = Self::resolved_hold(hold.clone(), "expired", None)?;
            if !self
                .store
                .update_hold(&self.account_id, expired, &hold.state)
                .await?
            {
                continue;
            }
            self.obj_hold_refused(&hold.id).await;
            self.try_judge_audit("judge_expire", &hold.from_ep, &hold.id, detail)
                .await;
            let outcome = if hold.state == "releasing" {
                "with delivery unconfirmed"
            } else {
                "without review and was not delivered"
            };
            self.judge_notice(
                &hold.from_ep,
                &format!(
                    "relay: your message held for review as {} expired {outcome}",
                    hold.id
                ),
            )
            .await;
        }
        Ok(())
    }

    /// Expires holds past their message's time to live, applies reviews a reviewer left in the store, and drops resolved holds past
    /// the audit window.
    pub(super) async fn judge_sweep(&mut self, now: i64) -> Result<()> {
        self.expire_holds(now).await?;
        for hold in self.store.due_holds(&self.account_id, now).await? {
            let Some(review) = hold
                .review
                .as_deref()
                .and_then(|r| serde_json::from_str::<Review>(r).ok())
                .filter(|r| r.failed.is_none())
            else {
                continue;
            };
            let applied = if review.action == "release" {
                self.topic_fanout = None;
                let released = self
                    .hold_release(&hold.id, review.redacted, &review.by)
                    .await;
                released.map(|result| {
                    if let Some(mut fanout) = self.topic_fanout.take() {
                        fanout.result = result;
                        self.released_fanouts.push(fanout);
                    }
                })
            } else {
                self.hold_refuse(&hold.id, review.reason.as_deref().unwrap_or(""), &review.by)
                    .await
                    .map(|_| ())
            };
            if let Err(error) = applied
                && let Some(mut current) = self.store.hold(&self.account_id, &hold.id).await?
                && current.state == "held"
            {
                current.review = Some(
                    json!(Review {
                        failed: Some(json!({"code":error.code,"message":error.message})),
                        ..review
                    })
                    .to_string(),
                );
                self.store
                    .update_hold(&self.account_id, current, "held")
                    .await?;
            }
        }
        self.store
            .purge_holds(
                &self.account_id,
                now - LIMITS.audit_keep_s as i64 * 1000,
                now - LIMITS.idempotency_s as i64 * 1000,
            )
            .await?;
        self.judge.sweep(now);
        Ok(())
    }
}

impl Hub {
    async fn judge_account(&self, account: &Account) -> Arc<Mutex<AccountHub>> {
        self.account_by_id(&account.id, &account.handle).await
    }
    /// The account's held messages, newest first, without bodies. This is a host API.
    pub async fn judge_holds(
        &self,
        account: &Account,
        state: Option<&str>,
    ) -> std::result::Result<Value, Value> {
        let hub = self.judge_account(account).await;
        let mut local = hub.lock().await;
        let result = async {
            local.initialize().await?;
            local.holds_view(state).await
        }
        .await;
        result.map_err(|e| e.wire())
    }
    /// Releases a held message as its sender. This is a host API.
    pub async fn judge_release(
        &self,
        account: &Account,
        id: &str,
        redacted: bool,
        by: &str,
    ) -> std::result::Result<Value, Value> {
        let hub = self.judge_account(account).await;
        let account = hub.clone();
        let id = id.to_owned();
        let by = by.to_owned();
        let result = tokio::spawn(async move {
            let mut local = account.lock().await;
            local.initialize().await?;
            local.topic_fanout = None;
            let result = local.hold_release(&id, redacted, &by).await?;
            if local.surface().await.is_err() {
                tracing::warn!("activity after hold release unavailable");
            }
            Ok::<_, Error>((result, local.topic_fanout.take()))
        })
        .await
        .map_err(|_| Error::new("unavailable", "hold release interrupted").wire())?;
        match result {
            Ok((result, Some(mut fanout))) => {
                fanout.result = result.clone();
                Ok(self.fanout(&hub, fanout).await.unwrap_or_else(|_| {
                    tracing::warn!("a released publish did not settle its contact deliveries");
                    result
                }))
            }
            Ok((result, None)) => Ok(result),
            Err(e) => Err(e.wire()),
        }
    }
    /// Refuses a held message with the reviewer's reason. This is a host API.
    pub async fn judge_refuse(
        &self,
        account: &Account,
        id: &str,
        reason: &str,
        by: &str,
    ) -> std::result::Result<Value, Value> {
        let hub = self.judge_account(account).await;
        let mut local = hub.lock().await;
        let result = async {
            local.initialize().await?;
            local.hold_refuse(id, reason, by).await
        }
        .await;
        result.map_err(|e| e.wire())
    }
}
