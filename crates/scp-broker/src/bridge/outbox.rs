//! Forwards kept while the hub is updating, in the broker's database, sent oldest first once the bridge links again (SPEC section 14.2).

use scp_core::protocol::{ErrorCode, LIMITS};
use scp_core::rollout::{OUTBOX_PER_SENDER, OUTBOX_WARNING};
use serde_json::{Map, Value, json};

use super::Bridge;
use crate::core::{Core, integer, now_ms, text};
use crate::messages::{Origin, new_id};
use crate::proto::RpcError;
use crate::store::{Row, SqlValue};
use crate::views::address;

const MIGRATION: [&str; 2] = [
    "CREATE TABLE IF NOT EXISTS outbox (seq INTEGER PRIMARY KEY AUTOINCREMENT, hub TEXT NOT NULL, account TEXT NOT NULL, machine TEXT NOT NULL, from_ep TEXT NOT NULL, client_id TEXT NOT NULL, params TEXT NOT NULL, tty INTEGER, thread TEXT NOT NULL, hop INTEGER NOT NULL, created_at INTEGER NOT NULL, expires_at INTEGER NOT NULL, sent_ttl INTEGER, unsure INTEGER NOT NULL DEFAULT 0, UNIQUE (from_ep, client_id))",
    "CREATE INDEX IF NOT EXISTS outbox_expires ON outbox (expires_at)",
];

fn sv(value: impl Into<String>) -> SqlValue {
    SqlValue::Text(value.into())
}

/// a kept forward on its way to the hub
pub struct Sending {
    pub seq: i64,
    pub from: String,
    pub client_id: String,
    pub request: Value,
    recorded: Map<String, Value>,
    tty: Option<bool>,
    to: String,
}

fn kept_result(row: &Row) -> Value {
    json!({
        "id": text(row, "client_id").unwrap_or_default(),
        "thread": text(row, "thread").unwrap_or_default(),
        "hop": integer(row, "hop").unwrap_or(0),
        "deliveries": [],
        "warnings": [OUTBOX_WARNING],
        "queued": true,
    })
}

fn targets(params: &Map<String, Value>) -> Vec<String> {
    match params.get("to") {
        Some(Value::Array(list)) => list
            .iter()
            .map(|t| t.as_str().map_or_else(|| t.to_string(), str::to_owned))
            .collect(),
        Some(Value::String(one)) => vec![one.clone()],
        _ => Vec::new(),
    }
}

impl Core {
    async fn outbox_table(&mut self) -> Result<(), RpcError> {
        if self.federation.outbox_ready {
            return Ok(());
        }
        for statement in MIGRATION {
            self.store.all(statement, &[]).await?;
        }
        self.federation.outbox_ready = true;
        Ok(())
    }

    /// the queued result of a forward `from` keeps under `client_id`, if any
    pub async fn outbox_kept(
        &mut self,
        from: &str,
        client_id: &str,
    ) -> Result<Option<Value>, RpcError> {
        self.outbox_table().await?;
        Ok(self
            .store
            .all(
                "SELECT * FROM outbox WHERE from_ep = ? AND client_id = ?",
                &[sv(from), sv(client_id)],
            )
            .await?
            .first()
            .map(kept_result))
    }

    /// keeps a forward while the hub is updating; past the per-sender cap it is refused rate_limited, never dropped
    pub async fn outbox_keep(
        &mut self,
        bridge: &Bridge,
        from: &str,
        params: &Map<String, Value>,
        origin: Origin<'_>,
    ) -> Result<Value, RpcError> {
        self.outbox_table().await?;
        let client_id = params
            .get("client_id")
            .and_then(Value::as_str)
            .map_or_else(|| new_id("fwd", now_ms()), str::to_owned);
        if let Some(kept) = self.outbox_kept(from, &client_id).await? {
            return Ok(kept);
        }
        let held = self
            .store
            .all(
                "SELECT COUNT(*) AS n FROM outbox WHERE from_ep = ?",
                &[sv(from)],
            )
            .await?
            .first()
            .and_then(|row| integer(row, "n"))
            .unwrap_or(0);
        if held as usize >= OUTBOX_PER_SENDER {
            let mut error = RpcError::new(
                ErrorCode::RateLimited,
                format!(
                    "the hub is updating and {held} messages from this endpoint already wait to be sent; try again once it is back"
                ),
            );
            if let Some(data) = error.data.as_mut() {
                data.extra.insert("retry_after".into(), json!(30));
            }
            return Err(error);
        }
        let replied = match params.get("reply_to").and_then(Value::as_str) {
            Some(id) => self
                .store
                .all("SELECT thread FROM messages WHERE id = ?", &[sv(id)])
                .await?
                .first()
                .and_then(|row| text(row, "thread").map(str::to_owned)),
            None => None,
        };
        let thread = params
            .get("thread")
            .and_then(Value::as_str)
            .filter(|t| !t.is_empty())
            .map(str::to_owned)
            .or(replied)
            .unwrap_or_else(|| new_id("thr", now_ms()));
        let now = now_ms();
        let ttl = params
            .get("ttl_s")
            .and_then(Value::as_i64)
            .unwrap_or(LIMITS.ttl_default_s as i64);
        let mut stored = params.clone();
        stored.insert("client_id".into(), json!(client_id));
        let account = self.federation.account.clone().unwrap_or_default();
        let hop = self.causal_hop(from).await?;
        self.store
            .all(
                "INSERT INTO outbox (hub, account, machine, from_ep, client_id, params, tty, thread, hop, created_at, expires_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
                &[
                    sv(&bridge.config.url),
                    sv(account),
                    sv(&bridge.config.machine),
                    sv(from),
                    sv(&client_id),
                    sv(Value::Object(stored).to_string()),
                    origin.tty.map_or(SqlValue::Null, |t| SqlValue::Int(i64::from(t))),
                    sv(&thread),
                    SqlValue::Int(hop),
                    SqlValue::Int(now),
                    SqlValue::Int(now + ttl * 1000),
                ],
            )
            .await?;
        Ok(self
            .outbox_kept(from, &client_id)
            .await?
            .unwrap_or_default())
    }

    /// a status message to the sender of a kept forward that will not be sent
    async fn outbox_dropped(&mut self, from: &str, client_id: &str, to: &str, why: &str) {
        let body = format!(
            "relay: your message {client_id} to {to}, kept while the hub was updating, was not sent: {why}"
        );
        if self.judge_notice(from, &body).await.is_ok() {
            self.wakers.kick(from);
        }
    }

    /// the oldest kept forward the bridge can send now, dropping the expired, the unmirrored and those kept for another link
    pub async fn outbox_next(&mut self, bridge: &Bridge) -> Option<Sending> {
        if !bridge.connected() || self.outbox_table().await.is_err() {
            return None;
        }
        let now = now_ms();
        let expired = self
            .store
            .all(
                "SELECT * FROM outbox WHERE expires_at <= ? ORDER BY seq",
                &[SqlValue::Int(now)],
            )
            .await
            .unwrap_or_default();
        for row in &expired {
            let _ = self
                .store
                .all(
                    "DELETE FROM outbox WHERE seq = ?",
                    &[SqlValue::Int(integer(row, "seq").unwrap_or(0))],
                )
                .await;
            let params: Map<String, Value> =
                serde_json::from_str(text(row, "params").unwrap_or("{}")).unwrap_or_default();
            self.outbox_dropped(
                text(row, "from_ep").unwrap_or_default(),
                text(row, "client_id").unwrap_or_default(),
                &targets(&params).join(", "),
                "its ttl passed",
            )
            .await;
        }
        loop {
            let row = self
                .store
                .all("SELECT * FROM outbox ORDER BY seq LIMIT 1", &[])
                .await
                .ok()?
                .into_iter()
                .next()?;
            let seq = integer(&row, "seq").unwrap_or(0);
            let from = text(&row, "from_ep").unwrap_or_default().to_owned();
            let client_id = text(&row, "client_id").unwrap_or_default().to_owned();
            let recorded: Map<String, Value> =
                serde_json::from_str(text(&row, "params").unwrap_or("{}")).unwrap_or_default();
            let to = targets(&recorded).join(", ");
            let account = text(&row, "account").unwrap_or_default();
            let elsewhere = text(&row, "hub") != Some(bridge.config.url.as_str())
                || text(&row, "machine") != Some(bridge.config.machine.as_str())
                || (!account.is_empty() && self.federation.account.as_deref() != Some(account));
            let sender = self.by_id(&from).await.ok().flatten();
            let why = match &sender {
                _ if elsewhere => Some("the bridge now links to another hub, account or machine"),
                Some(row) if self.mirrored(&bridge.config.mirror, row) => None,
                _ => Some("the sender is no longer mirrored to the hub"),
            };
            if let Some(why) = why {
                let _ = self
                    .store
                    .all("DELETE FROM outbox WHERE seq = ?", &[SqlValue::Int(seq)])
                    .await;
                self.outbox_dropped(&from, &client_id, &to, why).await;
                continue;
            }
            let sender = sender?;
            let handle = if text(&sender, "kind") == Some("human") {
                String::new()
            } else {
                text(&sender, "handle").unwrap_or("").to_owned()
            };
            let ttl = match integer(&row, "sent_ttl") {
                Some(ttl) => ttl,
                None => {
                    let ttl = ((integer(&row, "expires_at").unwrap_or(now) - now) as f64 / 1000.0)
                        .ceil()
                        .max(1.0) as i64;
                    let _ = self
                        .store
                        .all(
                            "UPDATE outbox SET sent_ttl = ? WHERE seq = ?",
                            &[SqlValue::Int(ttl), SqlValue::Int(seq)],
                        )
                        .await;
                    ttl
                }
            };
            let mut routes = Vec::new();
            for target in targets(&recorded) {
                routes.push(json!(
                    self.route(&target).await.ok().flatten().unwrap_or_default()
                ));
            }
            let mut sent = recorded.clone();
            sent.insert("to".into(), Value::Array(routes));
            sent.insert(
                "thread".into(),
                json!(text(&row, "thread").unwrap_or_default()),
            );
            sent.insert("ttl_s".into(), json!(ttl));
            sent.remove("wait_s");
            sent.remove("attachments");
            // decisions stay on one broker, even in a forward queued before they existed
            sent.remove("decision");
            sent.remove("choice");
            let tty = integer(&row, "tty").map(|t| t == 1);
            let mut request = json!({"from": handle, "params": sent, "hop_floor": integer(&row, "hop").unwrap_or(0)});
            if let Some(tty) = tty {
                request["tty"] = json!(tty);
            }
            return Some(Sending {
                seq,
                from,
                client_id,
                request,
                recorded,
                tty,
                to,
            });
        }
    }

    /// the hub took a kept forward: it is recorded as any forward, then leaves the outbox; false keeps it to send again
    pub async fn outbox_sent(&mut self, item: &Sending, result: &Value) -> bool {
        let sender = match self.by_id(&item.from).await {
            Ok(Some(sender)) => sender,
            Ok(None) => {
                let _ = self
                    .store
                    .all(
                        "DELETE FROM outbox WHERE seq = ?",
                        &[SqlValue::Int(item.seq)],
                    )
                    .await;
                return true;
            }
            Err(_) => return false,
        };
        let origin = Origin {
            tty: item.tty,
            ..Origin::default()
        };
        if self
            .record_forward(&sender, &item.recorded, result, origin)
            .await
            .is_err()
        {
            return false;
        }
        let _ = self
            .store
            .all(
                "DELETE FROM outbox WHERE seq = ?",
                &[SqlValue::Int(item.seq)],
            )
            .await;
        let to: Vec<Value> = result["deliveries"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|d| d["address"].clone())
            .collect();
        let kind = item
            .recorded
            .get("kind")
            .and_then(Value::as_str)
            .unwrap_or("message");
        self.notify_watchers(json!({"type": "message", "id": result["id"], "thread": result["thread"], "kind": kind, "from": address(&sender), "to": to, "hop": result["hop"]}))
            .await;
        true
    }

    /// the hub refused the entry outright, so a later try carries what is left of its ttl then; not after a try whose answer was lost,
    /// which the hub may have taken, so a retry looks the same under its client_id
    pub async fn outbox_unpin(&mut self, seq: i64) {
        let _ = self
            .store
            .all(
                "UPDATE outbox SET sent_ttl = NULL WHERE seq = ? AND unsure = 0",
                &[SqlValue::Int(seq)],
            )
            .await;
    }

    /// a try lost its answer: the hub may have taken it
    pub async fn outbox_unsure(&mut self, seq: i64) {
        let _ = self
            .store
            .all(
                "UPDATE outbox SET unsure = 1 WHERE seq = ?",
                &[SqlValue::Int(seq)],
            )
            .await;
    }

    /// the hub refused a kept forward for good
    pub async fn outbox_refused(&mut self, item: &Sending, why: &str) {
        let _ = self
            .store
            .all(
                "DELETE FROM outbox WHERE seq = ?",
                &[SqlValue::Int(item.seq)],
            )
            .await;
        self.outbox_dropped(&item.from, &item.client_id, &item.to, why)
            .await;
    }
}
