use super::*;
use async_trait::async_trait;
use scp_core::address::{valid_account, valid_machine as machine};
use scp_relay_store::{Contact, Message as StoredMessage, TopicRecord, XAllow, XInbox, XLimits};
use subtle::ConstantTimeEq;
use validation::{handle, no_secret, pattern, server_fields};

/// Trusted sender fields set by the sending account's hub.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct XFrom {
    pub account: String,
    pub address: String,
    pub human: bool,
    pub auth: String,
    #[serde(default)]
    pub rel: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub machine: Option<String>,
    pub harness: Option<String>,
}
/// Internal account-to-account wire message.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct XMessage {
    pub id: String,
    pub from: XFrom,
    pub to: String,
    pub body: String,
    pub kind: String,
    pub thread: String,
    pub reply_to: Option<String>,
    pub hop: u64,
    pub client_id: String,
    pub created_at: i64,
    pub expires_at: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reply_grant: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reply_grant_expires_at: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub grant: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub limits: Option<XLimits>,
}
/// Gate redaction metadata, combined across both accounts.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Redacted {
    pub n: u64,
    pub kinds: Vec<String>,
}
/// Host gate decision for one side of a cross-account message.
#[derive(Debug, Clone)]
pub enum GateVerdict {
    Pass,
    Refuse {
        code: String,
        categories: Vec<String>,
        retry_after: Option<i64>,
    },
    Redact {
        body: String,
        redacted: Redacted,
    },
    Hold {
        hold_id: String,
    },
    Duplicate {
        hold_id: String,
    },
}
/// Trusted context supplied to a host gate.
#[derive(Debug, Clone)]
pub struct GateContext {
    pub side: String,
    pub account: String,
    pub peer: String,
    pub peer_id: String,
    pub sender: Option<String>,
    /// a topic delivery, which is never held: a hold verdict refuses it
    pub topic: bool,
}
/// Host-controlled egress and ingress policy. A gate runs while the account
/// is locked, so it must not call back into the `Hub`.
#[async_trait]
pub trait Gate: Send + Sync {
    async fn egress(&self, message: &XMessage, context: &GateContext) -> GateVerdict;
    async fn ingress(&self, message: &XMessage, context: &GateContext) -> GateVerdict;
}
/// Default policy, after protocol checks and credential scanning.
pub struct PassGate;
#[async_trait]
impl Gate for PassGate {
    async fn egress(&self, _: &XMessage, _: &GateContext) -> GateVerdict {
        GateVerdict::Pass
    }
    async fn ingress(&self, _: &XMessage, _: &GateContext) -> GateVerdict {
        GateVerdict::Pass
    }
}
/// A hold claimed by the host's human console before release.
#[derive(Debug, Clone)]
pub enum XRelease {
    Egress {
        hold_id: String,
        sender: String,
        peer: String,
        message: XMessage,
    },
    Ingress {
        from_account: String,
        message: XMessage,
    },
}
#[derive(Clone, Default)]
struct Origin {
    tty: bool,
    hop: u64,
    judged: bool,
    id: Option<String>,
    client_id: Option<String>,
}
pub(super) enum Requester {
    Socket(String),
    Member(ObjMember),
}

/// Clears request state before the account unlocks, even if dispatch is cancelled.
struct JudgeRound<'a> {
    hub: &'a mut AccountHub,
}

impl Drop for JudgeRound<'_> {
    fn drop(&mut self) {
        self.hub.audience = None;
        let judge = &mut self.hub.judge;
        judge.end_round();
        let charged = judge.take_charged();
        if judge.has_pending() {
            let calls = judge.take_pending();
            judge.abandon(calls);
            judge.refund(charged);
        }
    }
}

/// Owns the probes and charges until the account lock is back.
struct JudgeWait<'a> {
    account: &'a Arc<Mutex<AccountHub>>,
    calls: Vec<scp_core::judge::runtime::Call>,
    charged: Vec<(String, i64)>,
}

impl Drop for JudgeWait<'_> {
    fn drop(&mut self) {
        if self.calls.is_empty() {
            return;
        }
        let calls = std::mem::take(&mut self.calls);
        let charged = std::mem::take(&mut self.charged);
        let abandon = move |hub: &mut AccountHub| {
            hub.judge.abandon(calls);
            hub.judge.refund(charged);
        };
        if let Ok(mut hub) = self.account.try_lock() {
            abandon(&mut hub);
        } else {
            let account = self.account.clone();
            tokio::spawn(async move {
                let mut hub = account.lock().await;
                abandon(&mut hub);
            });
        }
    }
}

pub(super) enum Dispatch {
    Done(Value),
    Send(Box<Pending>),
    List(Vec<Contact>),
    /// a subscription call on a contact's topic, run by that account's hub
    XTopic(Box<(Contact, Value)>),
    /// a publish whose contact subscribers are reached with the account released
    Fanout(Box<Fanout>),
    /// a snapshot read on the account's objectives engine
    ObjRead(Box<super::obj::ObjRead>),
    /// an objectives call that waits for its answer or chat messages with the account released
    ObjWait(Box<super::obj::ObjWait>),
}
pub(super) struct Pending {
    contact: Contact,
    message: XMessage,
    refund: xcounters::Refund,
    machine: String,
    redacted: Option<Redacted>,
}
/// Cross-account mail by endpoint, with what admission counts for one sending account.
#[derive(Default)]
struct XMail {
    peer: String,
    rows: HashMap<String, Vec<XInbox>>,
    clients: std::collections::HashSet<String>,
    times: Vec<i64>,
    local: HashMap<String, i64>,
    stored: u64,
}
impl XMail {
    fn add(&mut self, x: XInbox) {
        if x.from_account == self.peer {
            self.times.push(x.at);
            self.clients.insert(x.client_id.clone());
        }
        self.rows.entry(x.endpoint.clone()).or_default().push(x);
    }
}
struct Target {
    account: String,
    machine: String,
    handle: String,
}
fn missing() -> Error {
    Error::new("not_found", "no endpoint at address")
}
fn remote(e: &Endpoint) -> String {
    format!("{}/{}", e.machine, e.handle)
}
fn mirrored(e: &Endpoint) -> bool {
    !e.machine.is_empty() && e.token_hash.is_none() && e.kind != "system"
}
fn allowlisted(allow: &[XAllow], e: &Endpoint) -> bool {
    let f = fields(e);
    allow.iter().any(|a| {
        if a.machine != "*" && a.machine != e.machine {
            return false;
        }
        if e.handle.is_empty() {
            return true;
        }
        let Some(depth) = f["depth"].as_u64() else {
            return false;
        };
        if a.sel == "tree:root" {
            depth == 0
        } else {
            a.sel == format!("ep:{}", remote(e)) && (depth < 2 || a.allow_worker == Some(true))
        }
    })
}
fn grant(key: &str, id: &str, endpoint: &str, peer: &str, expiry: i64) -> String {
    crate::hash(&format!("{key}|{id}|{endpoint}|{peer}|{expiry}|{key}"))
}
fn same_secret(a: &str, b: &str) -> bool {
    bool::from(a.as_bytes().ct_eq(b.as_bytes()))
}

fn join(a: Option<Redacted>, b: Option<Redacted>) -> Option<Redacted> {
    match (a, b) {
        (Some(a), Some(b)) => {
            let mut kinds = a.kinds;
            kinds.extend(b.kinds);
            kinds.sort();
            kinds.dedup();
            Some(Redacted {
                n: a.n + b.n,
                kinds,
            })
        }
        (a, b) => a.or(b),
    }
}
fn refusal(code: String, categories: Vec<String>, retry: Option<i64>, side: &str) -> Error {
    let code = if matches!(
        code.as_str(),
        "not_found"
            | "inbox_full"
            | "rate_limited"
            | "loop_guard"
            | "data_class_refused"
            | "secret_refused"
            | "policy_refused"
            | "too_large"
            | "invalid_params"
            | "unauthorized"
            | "method_not_found"
            | "scope_refused"
            | "unavailable"
            | "judge_refused"
    ) {
        code
    } else {
        "policy_refused".into()
    };
    let categories: Vec<String> = categories
        .into_iter()
        .map(|s| s.chars().take(64).collect())
        .collect();
    let what = if code == "judge_refused" {
        "relay judge"
    } else {
        "relay"
    };
    let account = if side == "egress" {
        "sending"
    } else {
        "receiving"
    };
    let suffix = if categories.is_empty() {
        String::new()
    } else {
        format!(" ({})", categories.join(", "))
    };
    let mut e = Error::new(
        &code,
        &format!("the {account} account's {what} refused this message{suffix}"),
    );
    if code == "judge_refused" {
        e.details = Some(Box::new(json!({"side":side,"categories":categories})));
    } else {
        e.retry = retry.filter(|v| *v > 0);
    }
    e
}
impl AccountHub {
    fn foreign(&self, v: &Value) -> Option<Target> {
        let users = scp_core::address::Users {
            user: &self.handle,
            aliases: &[],
        };
        let f = scp_core::address::foreign_account(v.as_str()?, &users)?;
        Some(Target {
            account: f.account.into(),
            machine: f.machine.into(),
            handle: f.handle.into(),
        })
    }
    pub(super) fn has_foreign(&self, to: &Value) -> bool {
        to.as_array().map_or_else(
            || self.foreign(to).is_some(),
            |a| a.iter().any(|v| self.foreign(v).is_some()),
        )
    }
    async fn xkey(&mut self) -> Result<String> {
        if let Some(key) = &self.xkey {
            return Ok(key.clone());
        }
        let key = match self.store.state(&self.account_id, "xstate:key").await? {
            Some(value) => serde_json::from_str::<String>(&value)
                .map_err(|_| Error::new("unavailable", "invalid account key"))?,
            None => {
                let key = crate::random("");
                self.store
                    .put_state(
                        &self.account_id,
                        "xstate:key",
                        Some(&json!(key).to_string()),
                    )
                    .await?;
                key
            }
        };
        self.xkey = Some(key.clone());
        Ok(key)
    }
    pub(super) async fn xforward(&mut self, c: &Connection, p: &Value) -> Result<Dispatch> {
        let from = p["from"]
            .as_str()
            .filter(|s| !s.contains('/'))
            .ok_or_else(|| invalid("from is a handle on the bridge's own machine"))?;
        let sender = self
            .endpoints()
            .await?
            .into_iter()
            .find(|e| e.machine == c.machine && e.handle == from && mirrored(e))
            .ok_or_else(missing)?;
        let hop = match p.get("hop_floor") {
            None => 0,
            Some(v) => v
                .as_u64()
                .filter(|n| *n <= 1000)
                .ok_or_else(|| invalid("hop_floor is a hop count"))?,
        };
        let mut send = p["params"].clone();
        if !send.is_object() {
            return Err(invalid("params must be an object"));
        }
        if let Some(map) = send.as_object_mut() {
            map.remove("wait_s");
        }
        server_fields(&send)?;
        if let Some(held) = self.held_retry(&sender.id, &send).await? {
            return Ok(Dispatch::Done(held));
        }
        self.xsend(
            &sender,
            &send,
            Origin {
                tty: p["tty"] == true,
                hop,
                ..Origin::default()
            },
        )
        .await
    }
    async fn xsend(&mut self, sender: &Endpoint, send: &Value, origin: Origin) -> Result<Dispatch> {
        let Origin {
            tty,
            hop: origin_hop,
            judged,
            ..
        } = origin.clone();
        let targets = send["to"]
            .as_array()
            .cloned()
            .unwrap_or_else(|| vec![send["to"].clone()]);
        if targets.len() != 1 {
            return Err(invalid(
                "a message to another account goes to exactly one endpoint: no lists, groups or tree:",
            ));
        }
        let target = self.foreign(&targets[0]).ok_or_else(missing)?;
        let body = send["body"]
            .as_str()
            .ok_or_else(|| invalid("body must be a string"))?;
        if body.len() > 16384 {
            return Err(Error::new(
                "too_large",
                &format!(
                    "a message to another account is at most 16384 bytes; this one is {}",
                    body.len()
                ),
            ));
        }
        if send
            .get("attachments")
            .is_some_and(|a| a.as_array().is_none_or(|a| !a.is_empty()))
        {
            return Err(Error::new(
                "data_class_refused",
                "attachments stay in this account",
            ));
        }
        if send["data_class"] == "private" {
            return Err(Error::new(
                "data_class_refused",
                "a private message stays in this account",
            ));
        }
        if send.get("data_class").is_some_and(|v| v != "public") {
            return Err(invalid("data_class must be public or private"));
        }
        let kind = send
            .get("kind")
            .and_then(Value::as_str)
            .unwrap_or("message");
        if !matches!(kind, "message" | "request" | "reply" | "status")
            || send.get("kind").is_some_and(|v| !v.is_string())
        {
            return Err(invalid(
                "kind must be one of message, request, reply, status",
            ));
        }
        if send.get("reply_to").is_some_and(|v| !v.is_string()) {
            return Err(invalid("reply_to is a message id"));
        }
        if let Some(limit) = self.limits.cap("hopMax")
            && origin_hop > limit
        {
            return Err(Error::new(
                "loop_guard",
                &format!("message exceeds the hop limit of {limit} across accounts"),
            ));
        }
        let peer = self
            .store
            .account(&target.account)
            .await
            .ok()
            .flatten()
            .ok_or_else(missing)?;
        let contact = self
            .store
            .contact(&self.account_id, &peer.id)
            .await
            .ok()
            .flatten()
            .filter(|c| {
                c.state == "active" && c.config.dir != "in" && c.peer_handle == target.account
            })
            .ok_or_else(missing)?;
        if !mirrored(sender) || !allowlisted(&contact.config.allow, sender) {
            return Err(missing());
        }
        let address = format!(
            "{}/{}/{}",
            target.account,
            target.machine,
            if target.handle.is_empty() {
                "me"
            } else {
                &target.handle
            }
        );
        let reply_to = send["reply_to"].as_str().map(str::to_owned);
        let parent = if let Some(id) = &reply_to {
            self.store
                .xinbox(&self.account_id)
                .await?
                .into_iter()
                .find(|x| {
                    x.id == *id
                        && x.endpoint == sender.id
                        && x.from_account == contact.peer_id
                        && serde_json::from_str::<Value>(&x.message)
                            .ok()
                            .is_some_and(|m| m["from"]["address"] == address)
                })
        } else {
            None
        };
        let rows = self.endpoints().await?;
        if parent.is_none() && !scope::cross_allowed(sender, "out", &target.account, &rows) {
            return Err(missing());
        }
        let now = crate::now_ms();
        let thread = parent
            .as_ref()
            .map(|x| x.thread.clone())
            .or(text(send.get("thread"), "thread", 64)?
                .as_str()
                .map(str::to_owned))
            .unwrap_or_else(|| validation::new_id("thr_"));
        let hop = origin_hop.max(
            parent
                .as_ref()
                .and_then(|x| serde_json::from_str::<Value>(&x.message).ok())
                .and_then(|m| m["hop"].as_u64())
                .map_or(0, |h| h.saturating_add(1)),
        );
        if let Some(limit) = self.limits.cap("hopMax")
            && hop > limit
        {
            return Err(Error::new(
                "loop_guard",
                &format!("message exceeds the hop limit of {limit} across accounts"),
            ));
        }
        self.xcounters
            .check(
                &self.limits,
                self.store.as_ref(),
                &self.account_id,
                &contact,
                (&remote(sender), &address, &thread),
                now,
            )
            .await?;
        no_secret(body)?;
        let ttl = match send.get("ttl_s") {
            None => 604800,
            Some(v) => v
                .as_i64()
                .filter(|n| (1..=2592000).contains(n))
                .ok_or_else(|| invalid("ttl_s must be 1 to 2592000"))?,
        };
        let own = format!(
            "{}/{}/{}",
            self.handle,
            sender.machine,
            if sender.handle.is_empty() {
                "me"
            } else {
                &sender.handle
            }
        );
        let human = sender.kind == "human" && sender.handle.is_empty() && tty;
        let id = origin
            .id
            .clone()
            .unwrap_or_else(|| validation::new_id("msg_"));
        let expiry = now + ttl * 1000;
        let client = text(send.get("client_id"), "client_id", 128)?
            .as_str()
            .map(str::to_owned)
            .unwrap_or_else(|| validation::new_id("cid_"));
        let key = self.xkey().await?;
        let message =
            XMessage {
                id: id.clone(),
                from: XFrom {
                    account: self.handle.clone(),
                    address: if human {
                        format!("{}/me", self.handle)
                    } else {
                        own.clone()
                    },
                    human,
                    auth: "contact".into(),
                    rel: format!("contact:{}", self.handle),
                    machine: Some(sender.machine.clone()),
                    harness: fields(sender)["harness"].as_str().map(str::to_owned),
                },
                to: format!("{}/{}", target.machine, target.handle),
                body: body.into(),
                kind: kind.into(),
                thread: thread.clone(),
                reply_to,
                hop,
                client_id: origin
                    .client_id
                    .clone()
                    .unwrap_or_else(|| crate::hash(&format!("{own}|{address}|{client}"))),
                created_at: now,
                expires_at: expiry,
                reply_grant: parent.as_ref().and_then(|x| x.grant.clone()),
                reply_grant_expires_at: parent
                    .as_ref()
                    .filter(|x| x.grant.is_some())
                    .map(|x| x.expires_at),
                grant: Some(grant(&key, &id, &sender.id, &contact.peer_id, expiry)),
                limits: contact.config.limits.clone().filter(|l| {
                    l.per_minute.is_some() || l.per_hour.is_some() || l.per_day.is_some()
                }),
            };
        let verdict = if judged {
            GateVerdict::Pass
        } else {
            self.gate
                .egress(
                    &message,
                    &GateContext {
                        side: "egress".into(),
                        account: self.handle.clone(),
                        peer: contact.peer_handle.clone(),
                        peer_id: contact.peer_id.clone(),
                        sender: Some(sender.id.clone()),
                        topic: false,
                    },
                )
                .await
        };
        match verdict {
            GateVerdict::Refuse {
                code,
                categories,
                retry_after,
            } => return Err(refusal(code, categories, retry_after, "egress")),
            GateVerdict::Hold { hold_id } => {
                return Ok(Dispatch::Done(
                    json!({"id":hold_id,"thread":thread,"hop":hop,"deliveries":[],"held":{"hold_id":hold_id,"side":"egress"}}),
                ));
            }
            GateVerdict::Duplicate { hold_id } => {
                return Ok(Dispatch::Done(
                    json!({"id":hold_id,"thread":thread,"hop":hop,"deliveries":[],"duplicate":true}),
                ));
            }
            GateVerdict::Redact { body, redacted } => {
                let mut send = send.clone();
                send["body"] = json!(body);
                let mut out = Box::pin(self.xsend(
                    sender,
                    &send,
                    Origin {
                        judged: true,
                        ..origin
                    },
                ))
                .await?;
                match &mut out {
                    Dispatch::Send(p) => p.redacted = join(Some(redacted), p.redacted.take()),
                    Dispatch::Done(v) => {
                        v["redacted"] = json!(redacted);
                    }
                    _ => {}
                }
                return Ok(out);
            }
            GateVerdict::Pass => {}
        }
        let now = crate::now_ms();
        self.xcounters
            .check(
                &self.limits,
                self.store.as_ref(),
                &self.account_id,
                &contact,
                (&remote(sender), &address, &thread),
                now,
            )
            .await?;
        let refund = self
            .xcounters
            .sent(
                self.store.as_ref(),
                &self.account_id,
                &contact,
                (&remote(sender), &address, &thread),
                now,
            )
            .await?;
        self.observe(&sender.id, now);
        Ok(Dispatch::Send(Box::new(Pending {
            contact,
            message,
            refund,
            machine: sender.machine.clone(),
            redacted: None,
        })))
    }
    async fn xreceive(&mut self, from_account: &str, msg: XMessage, judged: bool) -> Result<Value> {
        self.initialize().await?;
        validate_message(&msg)?;
        let contact = self
            .store
            .contact(&self.account_id, from_account)
            .await
            .ok()
            .flatten()
            .filter(|c| {
                c.state == "active" && c.config.dir != "out" && c.peer_handle == msg.from.account
            })
            .ok_or_else(missing)?;
        let rows = self.endpoints().await?;
        let target = rows
            .iter()
            .find(|e| remote(e) == msg.to && mirrored(e) && allowlisted(&contact.config.allow, e))
            .ok_or_else(missing)?;
        let address = format!(
            "{}/{}/{}",
            self.handle,
            target.machine,
            if target.handle.is_empty() {
                "me"
            } else {
                &target.handle
            }
        );
        let key = self.xkey().await?;
        let granted = msg
            .reply_to
            .as_ref()
            .zip(msg.reply_grant.as_ref())
            .zip(msg.reply_grant_expires_at)
            .is_some_and(|((id, g), expiry)| {
                expiry > crate::now_ms()
                    && same_secret(g, &grant(&key, id, &target.id, from_account, expiry))
            });
        if !granted && !scope::cross_allowed(target, "in", &contact.peer_handle, &rows) {
            return Err(missing());
        }
        let parts: Vec<_> = msg.from.address.split('/').collect();
        let honest = if msg.from.address == format!("{}/me", msg.from.account) {
            msg.from.human
        } else {
            !msg.from.human
                && parts.len() == 3
                && parts[0] == msg.from.account
                && machine(parts[1])
                && (parts[2].is_empty() || parts[2] == "me" || handle(parts[2]))
        };
        if !honest {
            return Err(invalid("the sender is not one its relay may name"));
        }
        if msg.body.len() > 16384 {
            return Err(Error::new(
                "too_large",
                "a message from another account is at most 16384 bytes",
            ));
        }
        if let Some(limit) = self.limits.cap("hopMax")
            && msg.hop > limit
        {
            return Err(Error::new(
                "loop_guard",
                &format!("hop is past the limit across accounts ({limit})"),
            ));
        }
        if msg.expires_at <= crate::now_ms() {
            return Err(invalid("the message expired"));
        }
        if let Some(x) = self
            .store
            .xinbox(&self.account_id)
            .await?
            .into_iter()
            .find(|x| x.from_account == from_account && x.client_id == msg.client_id)
        {
            return Ok(
                json!({"id":x.id,"state":if x.acked{"delivered"}else{"queued"},"duplicate":true}),
            );
        }
        let mut from = json!({"address":msg.from.address,"endpoint":msg.from.address,"user":contact.peer_handle,"auth":"contact","claims":{"harness":msg.from.harness,"model":null},"rel":format!("contact:{}",contact.peer_handle),"account":contact.peer_handle});
        if let Some(m) = &msg.from.machine {
            from["machine"] = json!(m);
        }
        if msg.from.human {
            from["human"] = json!(true);
        }
        let envelope = json!({"id":msg.id,"thread":msg.thread,"reply_to":msg.reply_to,"kind":msg.kind,"from":from,"to":address,"body":{"text":msg.body,"mime":"text/markdown"},"data_class":"public","attachments":[],"hop":msg.hop,"created_at":iso(msg.created_at),"expires_at":iso(msg.expires_at)});
        let encoded = envelope.to_string();
        self.xadmit(from_account, &contact, &msg, target, encoded.len())
            .await?;
        no_secret(&msg.body)?;
        let verdict = if judged {
            GateVerdict::Pass
        } else {
            self.gate
                .ingress(
                    &msg,
                    &GateContext {
                        side: "ingress".into(),
                        account: self.handle.clone(),
                        peer: contact.peer_handle.clone(),
                        peer_id: from_account.into(),
                        sender: None,
                        topic: false,
                    },
                )
                .await
        };
        match verdict {
            GateVerdict::Refuse {
                code,
                categories,
                retry_after,
            } => return Err(refusal(code, categories, retry_after, "ingress")),
            GateVerdict::Hold { hold_id } => {
                return Ok(json!({"id":msg.id,"state":"queued","held":{"hold_id":hold_id}}));
            }
            GateVerdict::Duplicate { .. } => {
                return Ok(json!({"id":msg.id,"state":"delivered","duplicate":true}));
            }
            GateVerdict::Redact { body, redacted } => {
                let mut out =
                    Box::pin(self.xreceive(from_account, XMessage { body, ..msg }, true)).await?;
                out["redacted"] = json!(redacted);
                return Ok(out);
            }
            GateVerdict::Pass => {}
        }
        self.xadmit(from_account, &contact, &msg, target, encoded.len())
            .await?;
        let now = crate::now_ms();
        let (x, duplicate) = self
            .store
            .xinsert(
                &self.account_id,
                StoredMessage {
                    id: msg.id.clone(),
                    thread: msg.thread.clone(),
                    reply_to: msg.reply_to.clone(),
                    kind: msg.kind.clone(),
                    from_ep: msg.from.address.clone(),
                    to_addr: address.clone(),
                    created_at: msg.created_at,
                    expires_at: msg.expires_at,
                    envelope: encoded.clone(),
                },
                XInbox {
                    seq: 0,
                    id: msg.id.clone(),
                    endpoint: target.id.clone(),
                    from_account: from_account.into(),
                    sender: msg.from.address.clone(),
                    client_id: msg.client_id.clone(),
                    message: encoded,
                    thread: msg.thread.clone(),
                    grant: msg.grant.clone(),
                    expires_at: msg.expires_at,
                    at: now,
                    acked: false,
                },
            )
            .await?;
        if duplicate {
            return Ok(
                json!({"id":x.id,"state":if x.acked{"delivered"}else{"queued"},"duplicate":true}),
            );
        }
        self.observe(&target.id, now);
        self.surface().await?;
        let mut pushed = false;
        for c in self
            .connections
            .values()
            .filter(|c| c.role == "bridge" && c.subscribed && c.machine == target.machine)
        {
            if let Some(socket) = &c.socket {
                socket.send(json!({"jsonrpc":"2.0","method":"deliver","params":{"seq":x.seq,"endpoint":remote(target),"message":envelope}}).to_string());
                pushed = true;
            }
        }
        if !pushed
            && self.wake_options.cross_account
            && self
                .machine_wake(
                    &target.machine,
                    &target.id,
                    &envelope,
                    Some((from_account, x.seq)),
                )
                .await
                .is_err()
        {
            tracing::warn!("machine wake unavailable");
        }
        self.fleet(json!({"type":"message","machine":msg.from.machine,"id":msg.id,"thread":msg.thread,"kind":msg.kind,"from":msg.from.address,"to":[address],"hop":msg.hop}));
        Ok(json!({"id":msg.id,"state":if pushed{"delivered"}else{"queued"}}))
    }
    async fn xadmit(
        &self,
        peer: &str,
        c: &Contact,
        msg: &XMessage,
        target: &Endpoint,
        bytes: usize,
    ) -> Result<()> {
        let mut mail = self.xmail(peer, std::slice::from_ref(&target.id)).await?;
        self.xadmit_in(&mut mail, c, msg, target, bytes).await
    }
    /// The account's mail as admission reads it, for messages from `peer` to `targets`.
    async fn xmail(&self, peer: &str, targets: &[String]) -> Result<XMail> {
        let mut mail = XMail {
            peer: peer.into(),
            stored: self.store.stored_bytes(&self.account_id).await?,
            local: self
                .store
                .local_unread_counts(&self.account_id, targets, crate::now_ms())
                .await?,
            ..XMail::default()
        };
        for x in self.store.xinbox_meta(&self.account_id).await? {
            mail.add(x);
        }
        Ok(mail)
    }
    /// `xadmit` against mail already read, as one topic delivery reads it once for all its subscribers.
    async fn xadmit_in(
        &self,
        mail: &mut XMail,
        c: &Contact,
        msg: &XMessage,
        target: &Endpoint,
        bytes: usize,
    ) -> Result<()> {
        let now = crate::now_ms();
        let (minute, hour, day) =
            xcounters::caps(&self.limits, c.config.limits.as_ref(), msg.limits.as_ref());
        let to = &target.id;
        let inbox = mail.rows.get(to).map_or(&[][..], Vec::as_slice);
        for (cap, ms, unit) in [(minute, 60_000, "minute"), (hour, 3_600_000, "hour")] {
            if cap == i64::MAX {
                continue;
            }
            let times: Vec<_> = inbox
                .iter()
                .filter(|x| {
                    x.from_account == mail.peer && x.sender == msg.from.address && x.at > now - ms
                })
                .map(|x| x.at)
                .collect();
            if times.len() as i64 >= cap {
                return Err(Error::rate(
                    &format!(
                        "{cap} messages from {} to {} a {unit}",
                        msg.from.address, msg.to
                    ),
                    (times.iter().min().copied().unwrap_or(now) + ms - now + 999) / 1000,
                ));
            }
        }
        if day != i64::MAX
            && mail
                .times
                .iter()
                .filter(|at| **at >= xcounters::day_start(now))
                .count() as i64
                >= day
        {
            return Err(Error::rate(
                &format!("{day} messages from {} today", c.peer_handle),
                xcounters::until_tomorrow(now),
            ));
        }
        if let Some(limit) = self.limits.cap("threadMax")
            && inbox.iter().filter(|x| x.thread == msg.thread).count() as u64 >= limit
        {
            return Err(Error::new(
                "loop_guard",
                &format!(
                    "thread {} reached {limit} messages across accounts",
                    msg.thread
                ),
            ));
        }
        let cap = self.limits.cap("storedBytes").unwrap_or(u64::MAX);
        if mail.stored.saturating_add(bytes as u64) > cap {
            return Err(Error::new(
                "inbox_full",
                &format!("the receiving account's relay holds its cap of {cap} bytes of messages"),
            ));
        }
        // Include retained unread receipts even when a contact was just revoked.
        let cross = inbox
            .iter()
            .filter(|x| !x.acked && x.expires_at > now)
            .count() as i64;
        let local = mail.local.get(to).copied().unwrap_or(0);
        if local + cross >= 1000 {
            return Err(Error::new(
                "inbox_full",
                &format!("{} has {} unread messages", msg.to, local + cross),
            ));
        }
        Ok(())
    }
    async fn xlist(&mut self, peer: &str) -> Vec<Value> {
        if self.initialize().await.is_err() {
            return vec![];
        }
        let Some(c) = self
            .store
            .contact(&self.account_id, peer)
            .await
            .ok()
            .flatten()
            .filter(|c| c.state == "active" && c.config.dir != "out")
        else {
            return vec![];
        };
        let mut rows = self.endpoints().await.unwrap_or_default();
        rows.sort_by_key(remote);
        rows.iter().filter(|e|mirrored(e) && allowlisted(&c.config.allow,e)).map(|e|json!({"address":format!("{}/{}/{}",self.handle,e.machine,if e.handle.is_empty(){"me"}else{&e.handle}),"harness":fields(e)["harness"],"presence":fields(e)["presence"].as_str().unwrap_or("offline")})).collect()
    }
}
impl Hub {
    /// Release a host-claimed hold, rerunning protocol checks with its gate skipped.
    pub async fn xrelease(
        &self,
        account: &scp_relay_store::Account,
        hold: XRelease,
    ) -> std::result::Result<Value, Value> {
        self.release_hold(account, hold).await.map_err(|e| e.wire())
    }
    async fn release_hold(
        &self,
        account: &scp_relay_store::Account,
        hold: XRelease,
    ) -> Result<Value> {
        if self
            .store
            .account(&account.handle)
            .await?
            .is_none_or(|a| a.id != account.id)
        {
            return Err(missing());
        }
        let hub = self.account_by_id(&account.id, &account.handle).await;
        let step = {
            let mut local = hub.lock().await;
            local.initialize().await?;
            match hold {
                XRelease::Ingress {
                    from_account,
                    message,
                } => Dispatch::Done(local.xreceive(&from_account, message, true).await?),
                XRelease::Egress {
                    hold_id,
                    sender,
                    peer,
                    message,
                } => {
                    let left = (message.expires_at - crate::now_ms() + 999) / 1000;
                    if left < 1 {
                        return Err(invalid("the held message expired"));
                    }
                    let sender = local
                        .endpoints()
                        .await?
                        .into_iter()
                        .find(|e| e.id == sender)
                        .ok_or_else(missing)?;
                    let mut send = json!({"to":format!("{peer}/{}{}",message.to,if message.to.ends_with('/') {"me"}else{""}),"body":message.body,"kind":message.kind,"thread":message.thread,"ttl_s":left.min(2592000)});
                    if let Some(reply) = message.reply_to {
                        send["reply_to"] = json!(reply);
                    }
                    let step = local
                        .xsend(
                            &sender,
                            &send,
                            Origin {
                                tty: message.from.human,
                                hop: message.hop,
                                judged: true,
                                id: Some(hold_id),
                                client_id: Some(message.client_id),
                            },
                        )
                        .await?;
                    local.surface().await?;
                    step
                }
            }
        };
        self.complete(&hub, step).await
    }
    /// Push a host-generated status notice to a held message's sender.
    pub async fn xnotice(
        &self,
        account: &scp_relay_store::Account,
        endpoint: &str,
        text: &str,
    ) -> std::result::Result<(), Value> {
        let result = async {
            if self
                .store
                .account(&account.handle)
                .await?
                .is_none_or(|a| a.id != account.id)
            {
                return Err(missing());
            }
            let hub = self.account_by_id(&account.id, &account.handle).await;
            let mut local = hub.lock().await;
            local.initialize().await?;
            let sender = local
                .endpoints()
                .await?
                .into_iter()
                .find(|e| e.id == endpoint)
                .ok_or_else(missing)?;
            local
                .post_notice(Some(&sender), false, text, HubWrite::default())
                .await
        }
        .await;
        result.map_err(|e| e.wire())
    }
    pub(super) async fn execute(
        &self,
        account: &Arc<Mutex<AccountHub>>,
        connection: &str,
        method: &str,
        p: &Value,
    ) -> Result<Value> {
        self.execute_as(account, Requester::Socket(connection.to_owned()), method, p)
            .await
    }

    pub(super) async fn execute_as(
        &self,
        account: &Arc<Mutex<AccountHub>>,
        requester: Requester,
        method: &str,
        p: &Value,
    ) -> Result<Value> {
        let inner = if method == "obj_forward" {
            string(p, "method")
        } else {
            method
        };
        let step = if matches!(inner, "obj_ask" | "obj_chat_send") || method == "bridge_grant_map" {
            // An ask owns its judge wait so a retry cannot reap it on disconnect.
            let (guard, cancelled) = watch::channel(());
            let ask_guard = (inner == "obj_ask").then(|| guard.clone());
            let local = account.clone();
            let method = method.to_owned();
            let params = p.clone();
            let result = tokio::spawn(async move {
                let _ask_guard = ask_guard;
                Self::rounds(&local, requester, &method, &params, Some(cancelled)).await
            })
            .await
            .map_err(|_| Error::new("unavailable", "objectives operation interrupted"))?;
            drop(guard);
            result?
        } else {
            Box::pin(Self::rounds(account, requester, method, p, None)).await?
        };
        self.complete(account, step).await
    }

    /// Judge calls run with the account released. Dispatch checks the recipients again
    /// under the lock, keeping only this request's committed objectives change.
    async fn rounds(
        account: &Arc<Mutex<AccountHub>>,
        requester: Requester,
        method: &str,
        p: &Value,
        mut cancelled: Option<watch::Receiver<()>>,
    ) -> Result<Dispatch> {
        let request = crate::random("req_");
        let mut hub = account.lock().await;
        if cancelled.as_ref().is_some_and(|c| c.has_changed().is_err()) {
            return Err(Error::new("unavailable", "caller disconnected"));
        }
        if matches!(&requester, Requester::Member(_)) {
            hub.initialize().await?;
        }
        let mut charged = Vec::new();
        let mut round = 0;
        let mut audience = None;
        loop {
            let guard = JudgeRound { hub: &mut hub };
            let active = &mut *guard.hub;
            active.judge.begin_round(true, std::mem::take(&mut charged));
            active.audience = audience.take();
            let step = match &requester {
                Requester::Socket(connection) => {
                    active
                        .dispatch(connection, &request, method, p, round == 0)
                        .await
                }
                Requester::Member(member) => {
                    active.obj_member_request(&request, member, method, p).await
                }
            };
            audience = active.audience.take();
            charged = active.judge.take_charged();
            let calls = active.judge.take_pending();
            drop(guard);
            if calls.is_empty() {
                hub.obj_abandon(&request).await;
                return step;
            }
            if round + 1 >= 3 {
                hub.judge.abandon(calls);
                hub.judge.refund(charged);
                hub.obj_abandon(&request).await;
                return Err(Error::new(
                    "unavailable",
                    "the recipients kept changing while the relay judge ran. Send again, using a new client_id for obj_ask.",
                ));
            }
            if let Some(kept) = hub.obj_kept.get_mut(&request) {
                kept.cancelled = cancelled.clone();
            }
            let mut wait = JudgeWait {
                account,
                calls,
                charged,
            };
            drop(hub);
            let asking = futures_util::future::join_all(wait.calls.iter().map(|call| call.ask()));
            let answers = if let Some(signal) = &mut cancelled {
                tokio::select! {
                    _ = signal.changed() => None,
                    answers = asking => Some(answers),
                }
            } else {
                Some(asking.await)
            };
            hub = account.lock().await;
            let calls = std::mem::take(&mut wait.calls);
            charged = std::mem::take(&mut wait.charged);
            if let Some(answers) = answers
                && cancelled.as_ref().is_none_or(|c| c.has_changed().is_ok())
            {
                hub.judge.deposit(calls, answers);
                round += 1;
            } else {
                hub.judge.abandon(calls);
                hub.judge.refund(charged);
                hub.obj_abandon(&request).await;
                return Err(Error::new("unavailable", "caller disconnected"));
            }
        }
    }

    pub(super) async fn poll(
        &self,
        account: &Arc<Mutex<AccountHub>>,
        connection: &str,
        method: &str,
        p: &Value,
    ) -> Result<Value> {
        let step = account.lock().await.poll(connection, method, p).await?;
        self.complete(account, step).await
    }
    pub(super) async fn complete(
        &self,
        account: &Arc<Mutex<AccountHub>>,
        step: Dispatch,
    ) -> Result<Value> {
        match step {
            Dispatch::Done(v) => Ok(v),
            Dispatch::ObjRead(read) => read.run(account).await,
            Dispatch::ObjWait(wait) => wait.run().await,
            Dispatch::XTopic(call) => {
                let (contact, call) = *call;
                let own = account.lock().await.account_id.clone();
                let peer = self
                    .account_by_id(&contact.peer_id, &contact.peer_handle)
                    .await;
                peer.lock().await.xtopic(&own, call).await
            }
            Dispatch::Fanout(f) => self.fanout(account, *f).await,
            Dispatch::List(contacts) => {
                let own = account.lock().await.account_id.clone();
                let mut listed = Vec::new();
                for c in contacts {
                    let peer = self.account_by_id(&c.peer_id, &c.peer_handle).await;
                    listed.extend(peer.lock().await.xlist(&own).await);
                }
                Ok(json!({"contacts":listed}))
            }
            Dispatch::Send(pending) => {
                let Pending {
                    contact,
                    message,
                    refund,
                    machine,
                    redacted,
                } = *pending;
                let own = account.lock().await.account_id.clone();
                let peer = self
                    .account_by_id(&contact.peer_id, &contact.peer_handle)
                    .await;
                let delivered = peer
                    .lock()
                    .await
                    .xreceive(&own, message.clone(), false)
                    .await;
                let mut sender = account.lock().await;
                let delivered = match delivered {
                    Ok(v) => v,
                    Err(e) => {
                        if e.code == "unavailable" {
                            sender.xcounters.refund(refund);
                        }
                        return Err(e);
                    }
                };
                let address = format!(
                    "{}/{}/{}",
                    contact.peer_handle,
                    message.to.split_once('/').map_or("", |p| p.0),
                    message
                        .to
                        .split_once('/')
                        .map_or("me", |p| if p.1.is_empty() { "me" } else { p.1 })
                );
                sender.fleet(json!({"type":"message","machine":machine,"id":delivered["id"],"thread":message.thread,"kind":message.kind,"from":message.from.address,"to":[address],"hop":message.hop}));
                let mut out = json!({"id":delivered["id"],"thread":message.thread,"hop":message.hop,"deliveries":[{"endpoint":address,"address":address,"seq":0,"offline":delivered["state"]=="queued","last_seen":null}]});
                if delivered["duplicate"] == true {
                    out["duplicate"] = json!(true);
                }
                if !delivered["held"].is_null() {
                    out["held"] = json!({"hold_id":delivered["held"]["hold_id"],"side":"ingress"});
                }
                let incoming = delivered
                    .get("redacted")
                    .and_then(|v| serde_json::from_value::<Redacted>(v.clone()).ok());
                if let Some(r) = join(redacted, incoming) {
                    out["redacted"] = json!(r);
                }
                Ok(out)
            }
        }
    }
}
fn validate_message(m: &XMessage) -> Result<()> {
    let text = |s: &str, max: usize| !s.is_empty() && s.encode_utf16().count() <= max;
    let sender = &m.from;
    let target =
        m.to.split_once('/')
            .is_some_and(|(machine_name, h)| machine(machine_name) && (h.is_empty() || handle(h)));
    if !pattern!(r"^[a-z]{2,8}_[a-z0-9]{8,64}$", &m.id) || !text(&m.id, 128) {
        return Err(invalid("the cross-account message's id is not valid"));
    }
    if !valid_account(&sender.account)
        || !text(&sender.address, 200)
        || sender.auth != "contact"
        || sender.machine.as_ref().is_some_and(|m| !text(m, 32))
        || sender.harness.as_ref().is_some_and(|m| !text(m, 32))
    {
        return Err(invalid("the cross-account message's sender is not valid"));
    }
    if !target
        || !matches!(m.kind.as_str(), "message" | "request" | "reply" | "status")
        || !text(&m.thread, 128)
        || m.reply_to.as_ref().is_some_and(|s| !text(s, 128))
        || !text(&m.client_id, 128)
        || m.grant.as_ref().is_some_and(|s| !text(s, 128))
        || m.reply_grant.as_ref().is_some_and(|s| !text(s, 128))
        || m.reply_grant_expires_at.is_some_and(|n| n <= 0)
    {
        return Err(invalid("the cross-account message's shape is not valid"));
    }
    if let Some(l) = &m.limits
        && [l.per_minute, l.per_hour, l.per_day]
            .into_iter()
            .flatten()
            .any(|n| n <= 0)
    {
        return Err(invalid("the cross-account message's limits are not valid"));
    }
    Ok(())
}

/// One publish's deliveries to one contact account's subscribers, made on the sender's side, run with the account released.
pub(super) struct TopicOut {
    contact: Contact,
    topic: String,
    endpoints: Vec<String>,
    probe: Vec<String>,
    message: XMessage,
    refund: xcounters::Refund,
}
/// A publish that reaches contacts: its local result, and the calls to each contact account's hub.
pub(super) struct Fanout {
    pub(super) result: Value,
    from: String,
    client_id: Option<String>,
    outs: Vec<TopicOut>,
    refused: usize,
    /// the params of a judged publish, whose result is kept for a repeat once it is settled
    pub(super) judged: Option<Value>,
}

impl Fanout {
    pub(super) fn failed(from: &str, key: String) -> Self {
        Self {
            result: Value::Null,
            from: from.into(),
            client_id: Some(key),
            outs: Vec::new(),
            refused: 0,
            judged: None,
        }
    }
}

impl AccountHub {
    /// A subscription call on a contact's topic, checked on this side, then run by that account's hub.
    pub(super) async fn xtopic_step(
        &mut self,
        sender: &Endpoint,
        method: &str,
        p: &Value,
    ) -> Result<Option<Dispatch>> {
        let Some(text) = p["topic"].as_str() else {
            return Ok(None);
        };
        let Some(parsed) = scp_core::topic::parse(text, &[]) else {
            return Ok(None);
        };
        let Some(account) = parsed.org.filter(|org| org != &self.handle) else {
            return Ok(None);
        };
        let missing = || Error::new("not_found", &format!("no topic {}", text.trim()));
        if !matches!(method, "subscribe" | "unsubscribe" | "mute") {
            return Err(missing());
        }
        if p.get("replay").is_some_and(|r| r != false) {
            return Err(invalid("a topic of another account replays nothing"));
        }
        if method == "mute" && !p["muted"].is_boolean() {
            return Err(invalid("muted is true or false"));
        }
        let peer = self
            .store
            .account(&account)
            .await
            .ok()
            .flatten()
            .ok_or_else(missing)?;
        let contact = self
            .store
            .contact(&self.account_id, &peer.id)
            .await
            .ok()
            .flatten()
            .filter(|c| c.state == "active" && c.config.dir != "out" && c.peer_handle == account)
            .ok_or_else(missing)?;
        if !mirrored(sender)
            || sender.handle.is_empty()
            || !allowlisted(&contact.config.allow, sender)
        {
            return Err(missing());
        }
        let rows = self.endpoints().await?;
        if !scope::cross_allowed(sender, "in", &account, &rows) {
            return Err(missing());
        }
        let mut call = json!({"method":method,"topic":text.trim(),"address":format!("{}/{}/{}",self.handle,sender.machine,sender.handle),"endpoint":sender.id});
        if method == "mute" {
            call["muted"] = p["muted"].clone();
        }
        Ok(Some(Dispatch::XTopic(Box::new((contact, call)))))
    }

    /// A contact's endpoint calling on one of this account's topics (another account's hub, never a client).
    pub(super) async fn xtopic(&mut self, from_account: &str, call: Value) -> Result<Value> {
        self.initialize().await?;
        let topic = string(&call, "topic").to_owned();
        let missing = || Error::new("not_found", &format!("no topic {topic}"));
        if !self.topics {
            return Err(missing());
        }
        let contact = self
            .store
            .contact(&self.account_id, from_account)
            .await
            .ok()
            .flatten()
            .filter(|c| c.state == "active" && c.config.dir != "in")
            .ok_or_else(missing)?;
        let address = string(&call, "address").to_owned();
        let peer = string(&call, "endpoint").to_owned();
        let target = self
            .foreign(&json!(address))
            .filter(|t| t.account == contact.peer_handle && !t.handle.is_empty());
        if target.is_none() || peer.is_empty() || peer.len() > 128 {
            return Err(invalid("the caller is not valid"));
        }
        let name = scp_core::topic::parse(&topic, &[])
            .filter(|t| t.org.as_deref() == Some(self.handle.as_str()))
            .ok_or_else(missing)?
            .name;
        let row = self
            .store
            .topic(&self.account_id, &name)
            .await?
            .filter(|t| t.access == "all")
            .ok_or_else(missing)?;
        let held = self.store.topic_xsubs(&self.account_id, &row.id).await?;
        let had = held
            .iter()
            .find(|x| x.peer_account == contact.peer_handle && x.peer == peer)
            .cloned();
        let key = (row.id.clone(), contact.peer_handle.clone(), peer.clone());
        let now = crate::now_ms();
        let write = |sub: Option<scp_relay_store::TopicXSub>| HubWrite {
            topic_xsubs: vec![(key.0.clone(), key.1.clone(), key.2.clone(), sub)],
            ..HubWrite::default()
        };
        match string(&call, "method") {
            "subscribe" => {
                if let Some(mut x) = had {
                    x.address = address;
                    let cursor = x.cursor;
                    self.store
                        .hub_write(&self.account_id, write(Some(x)))
                        .await?;
                    return Ok(json!({"topic":topic,"cursor":cursor,"replayed":0}));
                }
                let n = self
                    .store
                    .topic_subs(&self.account_id, &row.id)
                    .await?
                    .len()
                    + held.len();
                if let Some(cap) = self.limits.cap("topicSubscribers")
                    && n as u64 >= cap
                {
                    return Err(Error::new(
                        "too_large",
                        &format!(
                            "{topic} has {n} subscribers, the most a topic takes (topicSubscribers {cap})"
                        ),
                    ));
                }
                let sub = scp_relay_store::TopicXSub {
                    peer_account: key.1.clone(),
                    peer: peer.clone(),
                    address,
                    cursor: row.seq,
                    muted: false,
                    at: now,
                };
                self.store
                    .hub_write(&self.account_id, write(Some(sub)))
                    .await?;
                Ok(json!({"topic":topic,"cursor":row.seq,"replayed":0}))
            }
            "unsubscribe" => {
                if had.is_some() {
                    self.store.hub_write(&self.account_id, write(None)).await?;
                }
                Ok(json!({"unsubscribed":had.is_some()}))
            }
            "mute" => {
                let mut x =
                    had.ok_or_else(|| invalid(&format!("you are not subscribed to {topic}")))?;
                x.muted = call["muted"] == true;
                let muted = x.muted;
                self.store
                    .hub_write(&self.account_id, write(Some(x)))
                    .await?;
                Ok(json!({"topic":topic,"muted":muted}))
            }
            _ => Err(invalid("method is subscribe, unsubscribe or mute")),
        }
    }

    /// After a publish committed: the calls that reach its contact subscribers, one per account, each through the egress checks.
    pub(super) async fn topic_contacts(
        &mut self,
        sender: &Endpoint,
        topic: &TopicRecord,
        message: &Value,
        p: &Value,
        expiry: i64,
    ) -> Result<Option<Fanout>> {
        if topic.access != "all" {
            return Ok(None);
        }
        let subs = self.store.topic_xsubs(&self.account_id, &topic.id).await?;
        if subs.is_empty() {
            return Ok(None);
        }
        let rows = self.endpoints().await?;
        let address = format!("{}/#{}", self.handle, topic.name);
        let mut groups: std::collections::BTreeMap<String, (Vec<String>, Vec<String>)> =
            std::collections::BTreeMap::new();
        for x in &subs {
            let group = groups.entry(x.peer_account.clone()).or_default();
            if x.muted {
                group.1.push(x.peer.clone());
            } else {
                group.0.push(x.peer.clone());
            }
        }
        let body = string(&message["body"], "text").to_owned();
        let thread = string(message, "thread").to_owned();
        let id = string(message, "id").to_owned();
        let hop = message["hop"].as_u64().unwrap_or(0);
        let now = crate::now_ms();
        let key = self.xkey().await?;
        let mut outs = Vec::new();
        let mut refused = 0;
        for (account, (endpoints, probe)) in groups {
            let n = endpoints.len();
            let contact = match self.store.account(&account).await.ok().flatten() {
                Some(peer) => self
                    .store
                    .contact(&self.account_id, &peer.id)
                    .await
                    .ok()
                    .flatten(),
                None => None,
            }
            .filter(|c| c.state == "active" && c.config.dir != "in" && c.peer_handle == account);
            let Some(contact) = contact else {
                refused += n;
                continue;
            };
            if !mirrored(sender)
                || !allowlisted(&contact.config.allow, sender)
                || !scope::cross_allowed(sender, "out", &account, &rows)
                || body.len() > 16384
                || p["data_class"] == "private"
                || self.limits.cap("hopMax").is_some_and(|limit| hop > limit)
            {
                refused += n;
                continue;
            }
            let bucket = format!("{account}|{address}");
            let route = (remote(sender), bucket, thread.clone());
            if self
                .xcounters
                .check(
                    &self.limits,
                    self.store.as_ref(),
                    &self.account_id,
                    &contact,
                    (&route.0, &route.1, &route.2),
                    now,
                )
                .await
                .is_err()
            {
                refused += n;
                continue;
            }
            let own = format!(
                "{}/{}/{}",
                self.handle,
                sender.machine,
                if sender.handle.is_empty() {
                    "me"
                } else {
                    &sender.handle
                }
            );
            let mut msg = XMessage {
                id: id.clone(),
                from: XFrom {
                    account: self.handle.clone(),
                    address: own.clone(),
                    human: false,
                    auth: "contact".into(),
                    rel: format!("contact:{}", self.handle),
                    machine: Some(sender.machine.clone()),
                    harness: fields(sender)["harness"].as_str().map(str::to_owned),
                },
                to: "topic/".into(),
                body: body.clone(),
                kind: string(message, "kind").to_owned(),
                thread: thread.clone(),
                reply_to: None,
                hop,
                client_id: crate::hash(&format!("{own}|{address}|{id}|{}", contact.peer_id)),
                created_at: now,
                expires_at: expiry,
                reply_grant: None,
                reply_grant_expires_at: None,
                grant: Some(grant(&key, &id, &sender.id, &contact.peer_id, expiry)),
                limits: contact.config.limits.clone().filter(|l| {
                    l.per_minute.is_some() || l.per_hour.is_some() || l.per_day.is_some()
                }),
            };
            let verdict = self
                .gate
                .egress(
                    &msg,
                    &GateContext {
                        side: "egress".into(),
                        account: self.handle.clone(),
                        peer: contact.peer_handle.clone(),
                        peer_id: contact.peer_id.clone(),
                        sender: Some(sender.id.clone()),
                        topic: true,
                    },
                )
                .await;
            match verdict {
                GateVerdict::Pass => {}
                GateVerdict::Redact { body, .. } => msg.body = body,
                _ => {
                    refused += n;
                    continue;
                }
            }
            if self
                .xcounters
                .check(
                    &self.limits,
                    self.store.as_ref(),
                    &self.account_id,
                    &contact,
                    (&route.0, &route.1, &route.2),
                    now,
                )
                .await
                .is_err()
            {
                refused += n;
                continue;
            }
            let refund = self
                .xcounters
                .sent(
                    self.store.as_ref(),
                    &self.account_id,
                    &contact,
                    (&route.0, &route.1, &route.2),
                    now,
                )
                .await?;
            outs.push(TopicOut {
                contact,
                topic: address.clone(),
                endpoints,
                probe,
                message: msg,
                refund,
            });
        }
        Ok(Some(Fanout {
            result: Value::Null,
            from: sender.id.clone(),
            client_id: send::client_key(p)?,
            outs,
            refused,
            judged: None,
        }))
    }

    /// One publish from a contact's topic to subscribers of this account (another account's hub, never a client).
    pub(super) async fn xtopic_deliver(
        &mut self,
        from_account: &str,
        delivery: Value,
    ) -> Result<Value> {
        self.initialize().await?;
        let all: Vec<String> = delivery["endpoints"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect();
        let probe: Vec<String> = delivery["probe"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect();
        let none = json!({"reached":0,"queued":0,"refused":all.len()});
        let topic = string(&delivery, "topic").to_owned();
        let Ok(mut msg) = serde_json::from_value::<XMessage>(delivery["message"].clone()) else {
            return Err(invalid("the topic delivery's message is not valid"));
        };
        msg.to = "topic/".into();
        validate_message(&msg)?;
        if !self.topics || all.len() > 1000 || probe.len() > 1000 {
            return Ok(none);
        }
        let Some(contact) = self
            .store
            .contact(&self.account_id, from_account)
            .await
            .ok()
            .flatten()
            .filter(|c| {
                c.state == "active" && c.config.dir != "out" && c.peer_handle == msg.from.account
            })
        else {
            return Ok(none);
        };
        if !topic.starts_with(&format!("{}/#", contact.peer_handle)) {
            return Err(invalid("the topic is not of the sending account"));
        }
        let parts: Vec<_> = msg.from.address.split('/').collect();
        let honest = !msg.from.human
            && parts.len() == 3
            && parts[0] == msg.from.account
            && machine(parts[1])
            && handle(parts[2]);
        if !honest
            || msg.body.len() > 16384
            || self
                .limits
                .cap("hopMax")
                .is_some_and(|limit| msg.hop > limit)
            || msg.expires_at <= crate::now_ms()
            || no_secret(&msg.body).is_err()
        {
            return Ok(none);
        }
        let rows = self.endpoints().await?;
        let machines = self.store.machines(&self.account_id).await?;
        let mut gone: Vec<String> = probe
            .iter()
            .filter(|id| !rows.iter().any(|e| &e.id == *id && mirrored(e)))
            .cloned()
            .collect();
        let envelope_of = |body: &str| {
            let mut from = json!({"address":msg.from.address,"endpoint":msg.from.address,"user":contact.peer_handle,"auth":"contact","claims":{"harness":msg.from.harness,"model":null},"rel":format!("contact:{}",contact.peer_handle),"account":contact.peer_handle});
            if let Some(m) = &msg.from.machine {
                from["machine"] = json!(m);
            }
            json!({"id":msg.id,"thread":msg.thread,"reply_to":null,"kind":msg.kind,"from":from,"to":topic,"body":{"text":body,"mime":"text/markdown"},"data_class":"public","attachments":[],"hop":msg.hop,"created_at":iso(msg.created_at),"expires_at":iso(msg.expires_at),"via":topic})
        };
        let (mut reached, mut queued, mut refused) = (0usize, 0usize, 0usize);
        let mut pending: Vec<Endpoint> = Vec::new();
        let first = envelope_of(&msg.body).to_string().len();
        let capable = self.topic_capable(&machines).await?;
        let mut mail = self.xmail(from_account, &all).await?;
        let by_id: HashMap<&str, &Endpoint> = rows.iter().map(|e| (e.id.as_str(), e)).collect();
        for id in all.iter().collect::<std::collections::BTreeSet<_>>() {
            let Some(target) = by_id.get(id.as_str()).copied().filter(|e| mirrored(e)) else {
                gone.push(id.clone());
                refused += 1;
                continue;
            };
            if !capable.contains(&target.machine)
                || !allowlisted(&contact.config.allow, target)
                || !scope::cross_allowed(target, "in", &contact.peer_handle, &rows)
            {
                refused += 1;
                continue;
            }
            let client = crate::hash(&format!("{}|{id}", msg.client_id));
            if mail.clients.contains(&client) {
                reached += 1;
                continue;
            }
            let routed = XMessage {
                to: remote(target),
                ..msg.clone()
            };
            if self
                .xadmit_in(&mut mail, &contact, &routed, target, first)
                .await
                .is_err()
            {
                refused += 1;
                continue;
            }
            pending.push(target.clone());
        }
        let done = |reached: usize, queued: usize, refused: usize, gone: &Vec<String>| {
            let mut out = json!({"reached":reached,"queued":queued,"refused":refused});
            if !gone.is_empty() {
                out["gone"] = json!(gone);
            }
            out
        };
        if pending.is_empty() {
            return Ok(done(reached, queued, refused, &gone));
        }
        let verdict = self
            .gate
            .ingress(
                &msg,
                &GateContext {
                    side: "ingress".into(),
                    account: self.handle.clone(),
                    peer: contact.peer_handle.clone(),
                    peer_id: from_account.into(),
                    sender: None,
                    topic: true,
                },
            )
            .await;
        let body = match verdict {
            GateVerdict::Pass => msg.body.clone(),
            GateVerdict::Redact { body, .. } if body.len() <= 16384 => body,
            _ => return Ok(done(reached, queued, refused + pending.len(), &gone)),
        };
        let envelope = envelope_of(&body);
        let encoded = envelope.to_string();
        let now = crate::now_ms();
        let mut admitted: Vec<(Endpoint, XInbox)> = Vec::new();
        for target in pending {
            let routed = XMessage {
                to: remote(&target),
                body: body.clone(),
                ..msg.clone()
            };
            if self
                .xadmit_in(&mut mail, &contact, &routed, &target, encoded.len())
                .await
                .is_err()
            {
                refused += 1;
                continue;
            }
            let x = XInbox {
                seq: 0,
                id: msg.id.clone(),
                endpoint: target.id.clone(),
                from_account: from_account.into(),
                sender: msg.from.address.clone(),
                client_id: crate::hash(&format!("{}|{}", msg.client_id, target.id)),
                message: encoded.clone(),
                thread: msg.thread.clone(),
                grant: msg.grant.clone(),
                expires_at: msg.expires_at,
                at: now,
                acked: false,
            };
            mail.stored = mail.stored.saturating_add(encoded.len() as u64);
            mail.add(x.clone());
            admitted.push((target, x));
        }
        let (targets, rows): (Vec<_>, Vec<_>) = admitted.into_iter().unzip();
        let message = StoredMessage {
            id: msg.id.clone(),
            thread: msg.thread.clone(),
            reply_to: None,
            kind: msg.kind.clone(),
            from_ep: msg.from.address.clone(),
            to_addr: topic.clone(),
            created_at: msg.created_at,
            expires_at: msg.expires_at,
            envelope: encoded,
        };
        let inserted = self
            .store
            .xinsert_many(&self.account_id, message, rows)
            .await?;
        let mut landed: Vec<(Endpoint, i64)> = Vec::new();
        for (target, (x, duplicate)) in targets.into_iter().zip(inserted) {
            if duplicate {
                reached += 1;
                continue;
            }
            self.observe(&target.id, now);
            landed.push((target, x.seq));
        }
        let mut batches: std::collections::BTreeMap<
            String,
            (super::SocketHandle, Vec<String>, Vec<usize>),
        > = std::collections::BTreeMap::new();
        for (i, (target, seq)) in landed.iter().enumerate() {
            for (id, c) in self
                .connections
                .iter()
                .filter(|(_, c)| c.role == "bridge" && c.subscribed && c.machine == target.machine)
            {
                if let Some(socket) = &c.socket {
                    let batch = batches
                        .entry(id.clone())
                        .or_insert_with(|| (socket.clone(), Vec::new(), Vec::new()));
                    batch.1.push(json!({"jsonrpc":"2.0","method":"deliver","params":{"seq":seq,"endpoint":remote(target),"message":envelope}}).to_string());
                    batch.2.push(i);
                }
            }
        }
        let mut pushed = vec![false; landed.len()];
        for (socket, frames, targets) in batches.into_values() {
            if socket.send_many(frames) {
                for i in targets {
                    pushed[i] = true;
                }
            }
        }
        for ((target, seq), pushed) in landed.iter().zip(pushed) {
            if pushed {
                reached += 1;
                continue;
            }
            queued += 1;
            if self.wake_options.cross_account
                && self
                    .machine_wake(
                        &target.machine,
                        &target.id,
                        &envelope,
                        Some((from_account, *seq)),
                    )
                    .await
                    .is_err()
            {
                tracing::warn!("machine wake unavailable");
            }
        }
        self.surface().await?;
        Ok(done(reached, queued, refused, &gone))
    }
}

impl Hub {
    /// Runs a publish's contact deliveries with the account released, then folds their counts into its result.
    pub(super) async fn fanout(
        &self,
        account: &Arc<Mutex<AccountHub>>,
        f: Fanout,
    ) -> Result<Value> {
        let Fanout {
            mut result,
            from,
            client_id,
            outs,
            refused,
            judged,
        } = f;
        let own = account.lock().await.account_id.clone();
        let mut add = |key: &str, n: u64| {
            let v = result[key].as_u64().unwrap_or(0) + n;
            result[key] = json!(v);
        };
        add("refused", refused as u64);
        let mut drops: Vec<(String, String, Vec<String>)> = Vec::new();
        let mut refunds = Vec::new();
        for out in outs {
            let n = out.endpoints.len() as u64;
            let peer = self
                .account_by_id(&out.contact.peer_id, &out.contact.peer_handle)
                .await;
            let delivery = json!({"topic":out.topic,"endpoints":out.endpoints,"probe":out.probe,"message":out.message});
            let answered = peer.lock().await.xtopic_deliver(&own, delivery).await;
            match answered {
                Ok(v) => {
                    for key in ["reached", "queued", "refused"] {
                        add(key, v[key].as_u64().unwrap_or(0));
                    }
                    let named: Vec<String> = v["gone"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(Value::as_str)
                        .filter(|id| out.endpoints.iter().chain(&out.probe).any(|e| e == id))
                        .map(str::to_owned)
                        .collect();
                    if !named.is_empty() {
                        drops.push((out.topic.clone(), out.contact.peer_handle.clone(), named));
                    }
                }
                Err(e) => {
                    if e.code == "unavailable" {
                        refunds.push(out.refund);
                    }
                    add("refused", n);
                }
            }
        }
        let mut hub = account.lock().await;
        for r in refunds {
            hub.xcounters.refund(r);
        }
        let mut changes = HubWrite::default();
        for (topic, peer_account, peers) in drops {
            let name = topic.rsplit_once("/#").map_or("", |(_, n)| n).to_owned();
            if let Some(row) = hub.store.topic(&hub.account_id, &name).await? {
                for peer in peers {
                    changes
                        .topic_xsubs
                        .push((row.id.clone(), peer_account.clone(), peer, None));
                }
            }
        }
        if let Some(client_id) = client_id {
            changes
                .idempotency_results
                .push((from.clone(), client_id, result.to_string()));
        }
        hub.store.hub_write(&hub.account_id, changes).await?;
        if let Some(p) = judged {
            hub.judge_keep(&from, &p, &result).await?;
        }
        Ok(result)
    }
}
