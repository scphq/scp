use super::*;
use scp_relay_store::Message as StoredMessage;
fn pair_key(a: &str, b: &str) -> String {
    let mut ids = [a, b];
    ids.sort();
    format!("pause:pair:{}", crate::hash(&json!(ids).to_string()))
}
fn pair_rates(limits: &crate::http::Limits) -> bool {
    ["pairBurst", "pairPerMinute", "pairPerHour"]
        .iter()
        .any(|key| limits.cap(key).is_some())
}
/// where a tree's recent publishes are kept, beside its pause
fn published_key(tree: &str) -> String {
    tree.replacen("pause:tree:", "published:tree:", 1)
}
fn tree_key(e: &Endpoint) -> String {
    format!(
        "pause:tree:{}",
        crate::hash(&format!(
            "{}/{}",
            e.machine,
            fields(e)["tree"].as_str().unwrap_or(&e.id)
        ))
    )
}
/// Each publish counts once, including a publish with no agent subscribers.
fn with_publishes(count: usize, published: &[(i64, usize)], since: i64) -> usize {
    let recent = published.iter().filter(|(at, _)| *at > since);
    let publishes = recent.clone().count();
    let fanned: usize = recent.map(|(_, n)| n).sum();
    count.saturating_sub(fanned) + publishes
}
impl AccountHub {
    async fn paused(&self, key: &str, now: i64) -> Result<Option<i64>> {
        Ok(self
            .store
            .state(&self.account_id, key)
            .await?
            .and_then(|v| serde_json::from_str::<i64>(&v).ok())
            .filter(|at| *at > now)
            .map(|at| (at - now + 999) / 1000))
    }
    pub(super) async fn send_guards(
        &mut self,
        sender: &Endpoint,
        recipients: &[Endpoint],
        thread: &str,
        parent: Option<&StoredMessage>,
        kind: &str,
        now: i64,
    ) -> Result<()> {
        let history = self
            .store
            .messages(
                &self.account_id,
                Some(thread),
                0,
                self.limits
                    .cap("threadMax")
                    .map_or(201, |n| usize::try_from(n).unwrap_or(usize::MAX).max(201)),
            )
            .await?;
        if let Some(limit) = self.limits.cap("threadMax")
            && history.len() as u64 >= limit
        {
            return Err(Error::new(
                "loop_guard",
                &format!("thread reached {limit} messages"),
            ));
        }
        if let Some(limit) = self.limits.cap("userPerDay")
            && self
                .store
                .sent_count(&self.account_id, now - 86400000)
                .await?
                >= i64::try_from(limit).unwrap_or(i64::MAX)
        {
            return Err(Error::rate(
                &format!("{limit} messages in the last day"),
                3600,
            ));
        }
        let received_parent = if let Some(parent) = parent {
            self.store
                .message_deliveries(&self.account_id, &parent.id)
                .await?
                .iter()
                .any(|d| d.endpoint == sender.id)
        } else {
            false
        };
        let all = if pair_rates(&self.limits) {
            self.store
                .pairs(&self.account_id, None, None, now - 3600000, false)
                .await?
        } else {
            Vec::new()
        };
        for e in recipients {
            if let Some(retry) = self.paused(&pair_key(&sender.id, &e.id), now).await? {
                return Err(Error {
                    details: None,
                    code: "loop_guard".into(),
                    message: "messages between this pair are paused".into(),
                    retry: Some(retry),
                });
            }
            for (key, seconds, both) in [
                ("pairBurst", 10, true),
                ("pairPerMinute", 60, false),
                ("pairPerHour", 3600, false),
            ] {
                let Some(limit) = self.limits.cap(key) else {
                    continue;
                };
                let events: Vec<_> = all
                    .iter()
                    .filter(|p| {
                        p.at > now - seconds * 1000
                            && ((p.from_ep == sender.id && p.to_ep == e.id)
                                || (both && p.from_ep == e.id && p.to_ep == sender.id))
                    })
                    .collect();
                if events.len() as u64 >= limit {
                    return Err(Error::rate(
                        "pair rate limit",
                        events
                            .first()
                            .map_or(1, |p| (p.at + seconds * 1000 - now + 999) / 1000),
                    ));
                }
            }
            let first_reply = kind == "reply"
                && received_parent
                && parent.is_some_and(|m| m.from_ep == e.id)
                && !history.iter().any(|m| {
                    m.reply_to.as_deref() == parent.map(|m| m.id.as_str())
                        && m.from_ep == sender.id
                        && m.kind == "reply"
                });
            if !first_reply
                && self
                    .store
                    .open_delivery_count(&self.account_id, &e.id, now)
                    .await?
                    >= 1000
            {
                return Err(Error::new(
                    "inbox_full",
                    "recipient has 1000 unread messages",
                ));
            }
        }
        let sends = recipients.iter().filter(|e| e.kind != "human").count();
        self.tree_guard(sender, sends, &all, now).await
    }
    /// Check the tree pause and rates. `all` is the account's last hour of pairs when already read, else empty.
    pub(super) async fn tree_guard(
        &mut self,
        sender: &Endpoint,
        sends: usize,
        all: &[scp_relay_store::PairEvent],
        now: i64,
    ) -> Result<()> {
        if sender.kind == "agent" && sends > 0 {
            let key = tree_key(sender);
            if let Some(retry) = self.paused(&key, now).await? {
                return Err(Error {
                    details: None,
                    code: "loop_guard".into(),
                    message: "this tree is paused".into(),
                    retry: Some(retry),
                });
            }
            let minute_limit = self.limits.cap("treePerMinute");
            let hour_limit = self.limits.cap("treePerHour");
            let Some(limit) = minute_limit.into_iter().chain(hour_limit).min() else {
                return Ok(());
            };
            let root = fields(sender)["tree"]
                .as_str()
                .unwrap_or(&sender.handle)
                .to_owned();
            let published: Vec<(i64, usize)> = self
                .store
                .state(&self.account_id, &published_key(&key))
                .await?
                .and_then(|v| serde_json::from_str(&v).ok())
                .unwrap_or_default();
            // Skip the tree query when even the entire account fits.
            if !all.is_empty() && (all.len() + published.len() + sends) as u64 <= limit {
                return Ok(());
            }
            let (minute, hour) = self
                .store
                .tree_counts(&self.account_id, &sender.machine, &root, now, Some(GONE))
                .await?;
            for (cap, pairs, since) in [
                (minute_limit, minute, now - 60_000),
                (hour_limit, hour, now - 3_600_000),
            ] {
                let count = with_publishes(pairs, &published, since);
                if cap.is_some_and(|limit| (count + sends) as u64 > limit) {
                    let pause = self.limits.duration("treePauseS", 600);
                    let change = HubWrite {
                        states: vec![(
                            key,
                            Some(
                                json!(now.saturating_add(
                                    i64::try_from(pause.saturating_mul(1000)).unwrap_or(i64::MAX)
                                ))
                                .to_string(),
                            ),
                        )],
                        ..HubWrite::default()
                    };
                    let root = self
                        .endpoints()
                        .await?
                        .into_iter()
                        .find(|e| e.machine == sender.machine && e.handle == root);
                    self.post_notice(root.as_ref(), true, &format!("relay paused this tree for {} minutes because it sent too many messages. Messages to the human still pass.", pause as f64 / 60.0), change).await?;
                    return Err(Error {
                        details: None,
                        code: "loop_guard".into(),
                        message: "tree rate limit".into(),
                        retry: Some(i64::try_from(pause).unwrap_or(i64::MAX)),
                    });
                }
            }
        }
        Ok(())
    }
    /// The first per-recipient check a topic delivery from `sender` to `e` fails, as its code: a paused pair, the pair rates, inbox
    /// capacity. `all` holds the last hour's pair events.
    pub(super) async fn recipient_refusal(
        &self,
        sender: &Endpoint,
        e: &Endpoint,
        all: &[scp_relay_store::PairEvent],
        now: i64,
    ) -> Result<Option<String>> {
        if self
            .paused(&pair_key(&sender.id, &e.id), now)
            .await?
            .is_some()
        {
            return Ok(Some("loop_guard".into()));
        }
        for (key, seconds, both) in [
            ("pairBurst", 10, true),
            ("pairPerMinute", 60, false),
            ("pairPerHour", 3600, false),
        ] {
            let Some(limit) = self.limits.cap(key) else {
                continue;
            };
            let events = all
                .iter()
                .filter(|p| {
                    p.at > now - seconds * 1000
                        && ((p.from_ep == sender.id && p.to_ep == e.id)
                            || (both && p.from_ep == e.id && p.to_ep == sender.id))
                })
                .count();
            if events as u64 >= limit {
                return Ok(Some("rate_limited".into()));
            }
        }
        if self
            .store
            .open_delivery_count(&self.account_id, &e.id, now)
            .await?
            >= 1000
        {
            return Ok(Some("inbox_full".into()));
        }
        Ok(None)
    }
    /// `recipient_refusal` for many recipients of one sender, read in a few queries.
    pub(super) async fn recipient_refusals(
        &self,
        sender: &Endpoint,
        targets: &[&Endpoint],
        all: &[scp_relay_store::PairEvent],
        now: i64,
    ) -> Result<Vec<Option<String>>> {
        let keys: Vec<String> = targets
            .iter()
            .map(|e| pair_key(&sender.id, &e.id))
            .collect();
        let paused = self.store.states(&self.account_id, &keys).await?;
        let ids: Vec<String> = targets.iter().map(|e| e.id.clone()).collect();
        let open = self
            .store
            .open_delivery_counts(&self.account_id, &ids, now)
            .await?;
        let mut windows = Vec::new();
        for (key, seconds, both) in [
            ("pairBurst", 10, true),
            ("pairPerMinute", 60, false),
            ("pairPerHour", 3600, false),
        ] {
            let Some(limit) = self.limits.cap(key) else {
                continue;
            };
            let mut counts: HashMap<&str, u64> = HashMap::new();
            for p in all.iter().filter(|p| p.at > now - seconds * 1000) {
                if p.from_ep == sender.id {
                    *counts.entry(p.to_ep.as_str()).or_default() += 1;
                } else if both && p.to_ep == sender.id {
                    *counts.entry(p.from_ep.as_str()).or_default() += 1;
                }
            }
            windows.push((limit, counts));
        }
        Ok(targets
            .iter()
            .zip(&keys)
            .map(|(e, key)| {
                if paused
                    .get(key)
                    .and_then(|v| serde_json::from_str::<i64>(v).ok())
                    .is_some_and(|at| at > now)
                {
                    return Some("loop_guard".into());
                }
                if windows.iter().any(|(limit, counts)| {
                    counts.get(e.id.as_str()).copied().unwrap_or(0) >= *limit
                }) {
                    return Some("rate_limited".into());
                }
                (open.get(&e.id).copied().unwrap_or(0) >= 1000).then(|| "inbox_full".into())
            })
            .collect())
    }
    /// The pair events since `since` that this endpoint sent or received, in store order.
    pub(super) async fn sender_pairs(
        &self,
        id: &str,
        since: i64,
    ) -> Result<Vec<scp_relay_store::PairEvent>> {
        let mut all = self
            .store
            .pairs(&self.account_id, Some(id), None, since, false)
            .await?;
        all.extend(
            self.store
                .pairs(&self.account_id, None, Some(id), since, false)
                .await?
                .into_iter()
                .filter(|p| p.from_ep != id),
        );
        all.sort_by(|a, b| (a.at, &a.from_ep, &a.to_ep).cmp(&(b.at, &b.from_ep, &b.to_ep)));
        Ok(all)
    }
    /// The state change recording that a publish by `sender` at `now` reached `n` agents, so the tree rates count it once.
    pub(super) async fn tree_published(
        &self,
        sender: &Endpoint,
        n: usize,
        now: i64,
    ) -> Result<Option<(String, Option<String>)>> {
        if sender.kind != "agent"
            || (self.limits.cap("treePerMinute").is_none()
                && self.limits.cap("treePerHour").is_none())
        {
            return Ok(None);
        }
        let key = published_key(&tree_key(sender));
        let mut published: Vec<(i64, usize)> = self
            .store
            .state(&self.account_id, &key)
            .await?
            .and_then(|v| serde_json::from_str(&v).ok())
            .unwrap_or_default();
        published.retain(|(at, _)| *at > now - 3_600_000);
        published.push((now, n));
        Ok(Some((key, Some(json!(published).to_string()))))
    }
    pub(super) async fn ping_pong(
        &self,
        sender: &Endpoint,
        recipients: &[Endpoint],
        now: i64,
    ) -> Result<Vec<(String, Option<String>)>> {
        let Some(limit) = self.limits.cap("pingPongAlternations") else {
            return Ok(Vec::new());
        };
        let window = i64::try_from(
            self.limits
                .duration("pingPongWindowS", 600)
                .saturating_mul(1000),
        )
        .unwrap_or(i64::MAX);
        let block = i64::try_from(
            self.limits
                .duration("pingPongBlockS", 600)
                .saturating_mul(1000),
        )
        .unwrap_or(i64::MAX);
        let all = self
            .sender_pairs(&sender.id, now.saturating_sub(window))
            .await?;
        let mut threads: HashMap<&str, Vec<&str>> = HashMap::new();
        for p in &all {
            let other = if p.from_ep == sender.id {
                &p.to_ep
            } else {
                &p.from_ep
            };
            threads
                .entry(other.as_str())
                .or_default()
                .push(p.from_ep.as_str());
        }
        let mut changes = Vec::new();
        for e in recipients.iter().filter(|e| e.id != sender.id) {
            let mut senders = threads.get(e.id.as_str()).cloned().unwrap_or_default();
            senders.push(&sender.id);
            let alternations = senders.windows(2).filter(|w| w.first() != w.get(1)).count();
            if alternations as u64 >= limit {
                changes.push((
                    pair_key(&sender.id, &e.id),
                    Some(json!(now.saturating_add(block)).to_string()),
                ));
            }
        }
        Ok(changes)
    }
    pub(super) async fn post_notice(
        &self,
        to: Option<&Endpoint>,
        include_human: bool,
        body: &str,
        mut changes: HubWrite,
    ) -> Result<()> {
        let now = crate::now_ms();
        let rows = self.endpoints().await?;
        let human = rows
            .iter()
            .find(|e| e.kind == "human" && e.machine.is_empty())
            .cloned()
            .unwrap_or_else(|| super::human_row(now));
        let system = Endpoint {
            id: "system".into(),
            machine: "".into(),
            handle: "relay".into(),
            kind: "system".into(),
            token_hash: None,
            last_seen: None,
            created_at: now,
            fields: json!({"presence":"online","harness":null,"model":null,"labels":{}})
                .to_string(),
        };
        changes.endpoints.push(system);
        if !rows.iter().any(|e| e.id == human.id) {
            changes.endpoints.push(human.clone());
        }
        let mut recipients = if include_human {
            vec![human]
        } else {
            Vec::new()
        };
        if let Some(to) = to
            && !recipients.iter().any(|e| e.id == to.id)
        {
            recipients.push(to.clone());
        }
        let id = validation::new_id("msg_");
        let thread = validation::new_id("thr_");
        let expiry = now + 604800000;
        let envelope = json!({"id":id,"thread":thread,"reply_to":null,"kind":"status","from":{"address":format!("{}/relay",self.account_name()),"user":self.account_name(),"endpoint":"system","auth":"account","claims":{"harness":null,"model":null}},"to":recipients.iter().map(|e|self.address(e)).collect::<Vec<_>>().join(","),"body":{"text":body,"mime":"text/markdown"},"data_class":"public","attachments":[],"hop":0,"created_at":iso(now),"expires_at":iso(expiry)});
        let release = changes.release.is_some();
        let deliveries = self
            .store
            .route_message(
                &self.account_id,
                StoredMessage {
                    id,
                    thread,
                    reply_to: None,
                    kind: "status".into(),
                    from_ep: "system".into(),
                    to_addr: string(&envelope, "to").into(),
                    created_at: now,
                    expires_at: expiry,
                    envelope: envelope.to_string(),
                },
                recipients
                    .iter()
                    .map(|e| scp_relay_store::NewDelivery {
                        endpoint: e.id.clone(),
                        expires_at: expiry,
                        state: "{}".into(),
                    })
                    .collect(),
                None,
                changes,
            )
            .await?;
        let pushed = self.push(&deliveries).await;
        if release && pushed.is_err() {
            tracing::warn!("hold notice queued but live push failed");
            return Ok(());
        }
        pushed
    }
}

/// A refusal of a message objectives asks for, worded as the TypeScript hub words it; a tree it paused leaves a notice for the hub
/// to post to the human and the tree's root.
pub(super) struct ObjRefusal {
    pub code: &'static str,
    pub message: String,
    pub retry: Option<i64>,
    pub notice: Option<(Option<Endpoint>, String)>,
}

/// A count of seconds as JavaScript prints `n / 60`.
fn minutes(seconds: u64) -> String {
    let m = seconds as f64 / 60.0;
    if m.fract() == 0.0 {
        format!("{}", m as i64)
    } else {
        format!("{m}")
    }
}

/// The checks a message objectives sends from `sender` to `e` passes, as the TypeScript hub runs them: a paused pair, the pair
/// burst and rates, the recipient's inbox, then with `tree` for an agent sender its tree's pause and rates. A tree past its rates
/// is paused here.
#[allow(clippy::too_many_arguments)]
pub(super) async fn obj_refusal(
    store: &dyn RelayStore,
    account_id: &str,
    account: &str,
    limits: &crate::http::Limits,
    sender: &Endpoint,
    e: &Endpoint,
    rows: &[Endpoint],
    now: i64,
    tree: bool,
    reserved: &[scp_relay_store::PairEvent],
) -> Result<Option<ObjRefusal>> {
    let address = |x: &Endpoint| super::judge::endpoint_address(account, x);
    let (a, b) = (address(sender), address(e));
    let until = |value: Option<String>| {
        value
            .and_then(|v| serde_json::from_str::<i64>(&v).ok())
            .filter(|at| *at > now)
    };
    let retry_of = |at: i64| (at - now + 999).div_euclid(1000);
    let refused = |code, message: String, retry| {
        Ok(Some(ObjRefusal {
            code,
            message,
            retry,
            notice: None,
        }))
    };
    if let Some(at) = until(
        store
            .state(account_id, &pair_key(&sender.id, &e.id))
            .await?,
    ) {
        return refused(
            "loop_guard",
            format!("messages between {a} and {b} are paused: they went back and forth too often"),
            Some(retry_of(at)),
        );
    }
    let since = now - 3_600_000;
    let mut all = Vec::new();
    if pair_rates(limits) {
        all = store.pairs(account_id, None, None, since, false).await?;
        all.extend(reserved.iter().filter(|p| p.at > since).cloned());
    }
    let after = |first: Option<i64>, window: i64| {
        (first.unwrap_or(now) + window * 1000 - now + 999)
            .div_euclid(1000)
            .max(1)
    };
    if let Some(limit) = limits.cap("pairBurst") {
        let burst: Vec<_> = all
            .iter()
            .filter(|p| {
                p.at > now - 10_000
                    && ((p.from_ep == sender.id && p.to_ep == e.id)
                        || (p.from_ep == e.id && p.to_ep == sender.id))
            })
            .collect();
        if burst.len() as u64 >= limit {
            let wait = after(burst.iter().map(|p| p.at).min(), 10);
            return refused(
                "rate_limited",
                format!(
                    "{} messages between {a} and {b} in 10 s (limit {limit}): pausing this pair; retry after {wait} s",
                    burst.len() + 1
                ),
                Some(wait),
            );
        }
    }
    for (key, window) in [("pairPerMinute", 60), ("pairPerHour", 3600)] {
        let Some(limit) = limits.cap(key) else {
            continue;
        };
        let recent: Vec<_> = all
            .iter()
            .filter(|p| p.at > now - window * 1000 && p.from_ep == sender.id && p.to_ep == e.id)
            .collect();
        if recent.len() as u64 >= limit {
            let wait = after(recent.iter().map(|p| p.at).min(), window);
            return refused(
                "rate_limited",
                format!(
                    "{} messages from {a} to {b} in {window} s (limit {limit}): retry after {wait} s",
                    recent.len() + 1
                ),
                Some(wait),
            );
        }
    }
    let unread = store.open_delivery_count(account_id, &e.id, now).await?;
    if unread >= scp_core::protocol::LIMITS.inbox_max as i64 {
        return refused(
            "inbox_full",
            format!("{b} has {unread} unread messages"),
            None,
        );
    }
    if !tree || sender.kind != "agent" {
        return Ok(None);
    }
    let key = tree_key(sender);
    let tree = fields(sender)["tree"]
        .as_str()
        .unwrap_or(&sender.handle)
        .to_owned();
    let root = rows
        .iter()
        .find(|r| r.machine == sender.machine && r.handle == tree)
        .cloned();
    let name = root.as_ref().map_or_else(|| tree.clone(), &address);
    if let Some(at) = until(store.state(account_id, &key).await?) {
        return refused(
            "loop_guard",
            format!(
                "the tree of {name} is paused: it sent too many messages; only the human can be messaged"
            ),
            Some(retry_of(at)),
        );
    }
    let (per_minute, per_hour) = (limits.cap("treePerMinute"), limits.cap("treePerHour"));
    if per_minute.is_none() && per_hour.is_none() {
        return Ok(None);
    }
    let (minute, hour) = store
        .tree_counts(account_id, &sender.machine, &tree, now, None)
        .await?;
    let published: Vec<(i64, usize)> = store
        .state(account_id, &published_key(&key))
        .await?
        .and_then(|v| serde_json::from_str(&v).ok())
        .unwrap_or_default();
    // Staged requests have no routed event yet.
    let count = |pairs: usize, since: i64| {
        let pending = reserved
            .iter()
            .filter(|p| {
                p.at > since
                    && rows.iter().any(|r| {
                        r.id == p.from_ep
                            && r.machine == sender.machine
                            && fields(r)["tree"].as_str().unwrap_or(&r.handle) == tree
                    })
                    && rows.iter().any(|r| r.id == p.to_ep && r.kind != "human")
            })
            .count();
        with_publishes(pairs + pending, &published, since)
    };
    let minute = if per_minute.is_some() {
        count(minute, now - 60_000)
    } else {
        0
    };
    let hour = if per_hour.is_some() {
        count(hour, since)
    } else {
        0
    };
    let over = |n: usize, cap: Option<u64>| cap.is_some_and(|cap| (n + 1) as u64 > cap);
    if !over(minute, per_minute) && !over(hour, per_hour) {
        return Ok(None);
    }
    let pause = limits.duration("treePauseS", 600);
    let until = now.saturating_add(i64::try_from(pause.saturating_mul(1000)).unwrap_or(i64::MAX));
    store
        .put_state(account_id, &key, Some(&json!(until).to_string()))
        .await?;
    let text = format!(
        "relay paused the tree of {name} for {} minutes: {minute} messages in the last minute, {hour} in the last hour. Messages to the human still pass.",
        minutes(pause)
    );
    Ok(Some(ObjRefusal {
        code: "loop_guard",
        message: format!(
            "the tree of {name} sent too many messages and is paused for {} minutes",
            minutes(pause)
        ),
        retry: Some(i64::try_from(pause).unwrap_or(i64::MAX)),
        notice: Some((root.filter(|r| r.kind == "agent" && !retired(r)), text)),
    }))
}
