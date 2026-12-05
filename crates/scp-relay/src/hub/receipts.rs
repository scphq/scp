use super::*;
use validation::{pattern, seqs};

impl AccountHub {
    /// The open deliveries of `endpoint`, and those of `seqs` that expired but are not yet swept,
    /// which an acknowledgement or a refusal still settles.
    async fn unacked(
        &self,
        endpoint: &str,
        seqs: &[i64],
    ) -> Result<Vec<scp_relay_store::Delivery>> {
        let mut open = self.pending(endpoint, 0).await?;
        if seqs.iter().all(|seq| open.iter().any(|d| d.seq == *seq)) {
            return Ok(open);
        }
        for d in self.store.deliveries(&self.account_id, endpoint, 0).await? {
            if d.acked_at.is_none()
                && seqs.contains(&d.seq)
                && !open.iter().any(|kept| kept.seq == d.seq)
            {
                open.push(d);
            }
        }
        Ok(open)
    }
    pub(super) async fn ack(&self, c: &Connection, p: &Value) -> Result<Value> {
        let requested = seqs(p)?;
        let cross = self.store.xinbox(&self.account_id).await?;
        let mut xendpoints = Vec::new();
        let mut changes = HubWrite::default();
        let now = crate::now_ms();
        let mut local = 0;
        let mut held = Vec::new();
        for e in self.endpoints().await?.into_iter().filter(|e| {
            if c.role == "bridge" {
                e.machine == c.machine && e.token_hash.is_none()
            } else {
                e.id == c.endpoint
            }
        }) {
            let open = self.pending(&e.id, 0).await?;
            held.push((e, open));
        }
        let missing: Vec<i64> = requested
            .iter()
            .copied()
            .filter(|seq| {
                !held
                    .iter()
                    .any(|(_, open)| open.iter().any(|d| d.seq == *seq))
            })
            .collect();
        if !missing.is_empty() {
            for (e, open) in &mut held {
                for d in self.unacked(&e.id, &missing).await? {
                    if missing.contains(&d.seq) && !open.iter().any(|kept| kept.seq == d.seq) {
                        open.push(d);
                    }
                }
            }
        }
        for (mut e, open) in held {
            xendpoints.push(e.id.clone());
            let mut messages = Vec::new();
            for mut d in open {
                if requested.contains(&d.seq) && !cross.iter().any(|x| x.seq == d.seq) {
                    if let Ok(message) = self.delivery_value(&d, false).await {
                        messages.push(message);
                    }
                    d.acked_at = Some(now);
                    changes.deliveries.push(d);
                    local += 1;
                }
            }
            if let Some(hop) = messages.iter().filter_map(|v| v["hop"].as_u64()).max() {
                let mut f = fields(&e);
                let old = if f["received_at"]
                    .as_i64()
                    .is_some_and(|at| at >= now - 120000)
                {
                    f["received_hop"].as_u64().unwrap_or(0)
                } else {
                    0
                };
                f["received_at"] = json!(now);
                f["received_hop"] = json!(old.max(hop));
                e.fields = f.to_string();
                changes.endpoints.push(e);
            }
        }
        if local > 0 {
            changes.events.push(if c.role == "bridge" {
                super::audit(
                    "ack",
                    None,
                    None,
                    json!({"machine":c.machine,"count":local}),
                )
            } else {
                super::audit("ack", Some(&c.endpoint), None, json!({"count":local}))
            });
        }
        let count = self
            .store
            .acknowledge(&self.account_id, changes, &xendpoints, &requested, now)
            .await?;
        Ok(json!({"acked":count}))
    }
    pub(super) async fn reject(&mut self, c: &Connection, p: &Value) -> Result<Value> {
        let seq = p["seq"]
            .as_i64()
            .ok_or_else(|| invalid("seq must be an integer"))?;
        let code = string(p, "code");
        if !pattern!(r"^[a-z_]{1,32}$", code) {
            return Err(invalid("code is an error code"));
        }
        let rows = self.endpoints().await?;
        if let Some(x) = self
            .store
            .xinbox(&self.account_id)
            .await?
            .into_iter()
            .find(|x| x.seq == seq && !x.acked)
            && let Some(e) = rows.iter().find(|e| {
                e.machine == c.machine
                    && e.token_hash.is_none()
                    && format!("{}/{}", e.machine, e.handle) == x.endpoint
            })
        {
            self.store
                .xack(
                    &self.account_id,
                    std::slice::from_ref(&e.id),
                    &[seq],
                    crate::now_ms(),
                )
                .await?;
            return Ok(json!({"rejected":true}));
        }
        for e in rows
            .iter()
            .filter(|e| e.machine == c.machine && e.token_hash.is_none())
        {
            if let Some(mut d) = self
                .unacked(&e.id, &[seq])
                .await?
                .into_iter()
                .find(|d| d.seq == seq)
            {
                let m = self
                    .store
                    .message(&self.account_id, &d.message_id)
                    .await?
                    .ok_or_else(|| Error::new("not_found", "no message"))?;
                d.acked_at = Some(crate::now_ms());
                d.rejected_at = d.acked_at;
                d.rejection = Some(code.into());
                let changes = HubWrite {
                    deliveries: vec![d],
                    events: vec![super::audit(
                        "reject",
                        Some(&e.id),
                        Some(&m.id),
                        json!({"code":code,"machine":c.machine}),
                    )],
                    ..HubWrite::default()
                };
                if let Some(sender) = rows
                    .iter()
                    .find(|e| e.id == m.from_ep && e.kind != "system")
                {
                    self.post_notice(
                        Some(sender),
                        false,
                        &format!("{} refused message {} ({}).", self.address(e), m.id, code),
                        changes,
                    )
                    .await?;
                } else {
                    self.store.hub_write(&self.account_id, changes).await?;
                }
                return Ok(json!({"rejected":true}));
            }
        }
        Err(Error::new("not_found", "no unacked delivery"))
    }
}
