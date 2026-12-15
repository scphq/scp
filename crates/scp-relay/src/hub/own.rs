use super::*;
use scp_relay_store::{Event, EventLog, Message};
use validation::{no_secret, one_line};

fn suffix(reference: &str) -> bool {
    reference.len() >= 4
        && reference
            .bytes()
            .all(|b| b.is_ascii_digit() || b.is_ascii_lowercase())
}

fn short_id(id: &str) -> &str {
    &id[id.len().saturating_sub(6)..]
}

fn ambiguous(reference: &str, ids: &[&str], whose: &str) -> Error {
    let named: Vec<_> = ids
        .iter()
        .take(5)
        .map(|id| format!("{} ({id})", short_id(id)))
        .collect();
    invalid(&format!(
        "{reference} matches more than one message {whose}, newest first: {}{}; give more of the id",
        named.join(", "),
        if ids.len() > 5 { ", ..." } else { "" }
    ))
}

impl AccountHub {
    async fn audit(&self, kind: &str, endpoint: &str, detail: Value) -> Result<()> {
        self.store
            .append_event(
                &self.account_id,
                EventLog::Audit,
                Event {
                    id: 0,
                    at: crate::now_ms(),
                    kind: kind.into(),
                    endpoint: Some(endpoint.into()),
                    reference: None,
                    detail: detail.to_string(),
                },
            )
            .await?;
        Ok(())
    }

    pub(super) async fn title(&mut self, mut e: Endpoint, p: &Value) -> Result<Value> {
        if e.kind != "agent" {
            return Err(invalid("only an agent endpoint has a title"));
        }
        let title = text(one_line(p.get("text")).as_ref(), "title", 64)?;
        let title = title.as_str().filter(|s| !s.is_empty());
        if let Some(title) = title {
            no_secret(title)?;
        }
        let mut f = fields(&e);
        f["title"] = json!(title);
        e.fields = f.to_string();
        self.write_rows(HubWrite {
            endpoints: vec![e.clone()],
            ..HubWrite::default()
        })
        .await?;
        self.audit("title", &e.id, json!({"title":title})).await?;
        let view = self.view(&e);
        self.announce(&e.machine, vec![view.clone()], false, false)
            .await?;
        Ok(view)
    }

    pub(super) async fn leave(&mut self, id: &str, mut e: Endpoint) -> Result<Value> {
        if e.token_hash.is_none() {
            return Err(invalid("only a direct client endpoint can leave"));
        }
        let mut f = fields(&e);
        if !f["parent_ep"].is_null() {
            return Err(Error::new(
                "scope_refused",
                "a spawned worker stays joined while it runs",
            ));
        }
        e.token_hash = None;
        if let Some(c) = self.connections.get_mut(id) {
            c.endpoint.clear();
        }
        if !self.connections.values().any(|c| c.endpoint == e.id) {
            f["presence"] = json!("offline");
        }
        f["wake"] = Value::Null;
        e.fields = f.to_string();
        e.last_seen = Some(crate::now_ms());
        self.write_rows(HubWrite {
            endpoints: vec![e.clone()],
            ..HubWrite::default()
        })
        .await?;
        self.audit("leave", &e.id, json!({"handle":e.handle}))
            .await?;
        let view = self.view(&e);
        self.announce(&e.machine, vec![view.clone()], false, false)
            .await?;
        Ok(view)
    }

    pub(super) async fn peers(&self, e: &Endpoint, p: &Value) -> Result<Value> {
        let rows = self.endpoints().await?;
        let now = crate::now_ms();
        let historic = p["all"] == true || p["historic"] == true;
        let peers: Vec<Value> = rows
            .iter()
            .filter(|row| {
                row.id != e.id
                    && row.kind != "system"
                    && (historic || !self.historic(row, now))
                    && scope::allowed(e, row, &rows, false, false)
            })
            .map(|row| {
                let view = self.view(row);
                let mut peer = json!({"address":view["address"],"kind":view["kind"],"presence":view["presence"],"title":view["title"],"status":view["status"],"reason":scope::reason(e, row, &rows, &|r| self.address(r))});
                if view["historic"] == true {
                    peer["historic"] = json!(true);
                }
                peer
            })
            .collect();
        Ok(json!({"peers":peers}))
    }

    pub(super) async fn receipts(&self, e: &Endpoint, p: &Value) -> Result<Value> {
        let reference = p["id"]
            .as_str()
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(|| invalid("id is a message id"))?;
        let mut sent = self
            .store
            .sent_messages(&self.account_id, &e.id, reference)
            .await?;
        if reference != "last" && !suffix(reference) {
            sent.retain(|m| m.id == reference);
        }
        if sent.len() > 1 {
            let ids: Vec<_> = sent.iter().map(|m| m.id.as_str()).collect();
            return Err(ambiguous(reference, &ids, "you sent"));
        }
        let message = sent.pop().ok_or_else(|| {
            Error::new(
                "not_found",
                &format!("no message {reference} that you sent"),
            )
        })?;
        let rows = self.all_endpoints().await?;
        let recipients: Vec<Value> = self
            .store
            .message_deliveries(&self.account_id, &message.id)
            .await?
            .iter()
            .map(|d| {
                let address = rows
                    .iter()
                    .find(|r| r.id == d.endpoint)
                    .map_or_else(|| d.endpoint.clone(), |r| self.address(r));
                json!({"address":address,"read_at":d.acked_at.map(iso),"shown_at":null})
            })
            .collect();
        Ok(json!({"id":message.id,"thread":message.thread,"recipients":recipients}))
    }

    pub(super) async fn message(&self, e: &Endpoint, p: &Value) -> Result<Value> {
        let reference = p["id"]
            .as_str()
            .ok_or_else(|| invalid("id is a message id"))?;
        let mut message = match self.delivered(e, reference).await? {
            Some(found) => found,
            None if p["member"] == true => self.thread_message(e, reference).await?,
            None => Value::Null,
        };
        let mut access = obj::MailAccess::default();
        if !access.can_receive(self, &e.id, &message).await? {
            message = Value::Null;
        }
        Ok(json!({"message":message}))
    }

    async fn delivered(&self, e: &Endpoint, reference: &str) -> Result<Option<Value>> {
        let mut live = self
            .store
            .reference_deliveries(&self.account_id, &e.id, reference, crate::now_ms())
            .await?;
        live.reverse();
        if let Some(d) = live.iter().find(|d| d.message_id == reference) {
            return Ok(Some(self.delivery_value(d, true).await?));
        }
        if reference == "last" {
            let Some(newest) = live.last() else {
                return Ok(None);
            };
            let value = self.delivery_value(newest, true).await?;
            if newest.acked_at.is_none() {
                return Err(invalid(&format!(
                    "a newer message arrived from {} ({}); read it first or name the id",
                    value["from"]["address"].as_str().unwrap_or_default(),
                    short_id(&newest.message_id)
                )));
            }
            return Ok(Some(value));
        }
        let by_seq = (reference.len() <= 15 && reference.bytes().all(|b| b.is_ascii_digit()))
            .then(|| reference.parse::<i64>().ok())
            .flatten()
            .and_then(|seq| live.iter().find(|d| d.seq == seq));
        if !suffix(reference) {
            return Ok(match by_seq {
                Some(d) => Some(self.delivery_value(d, true).await?),
                None => None,
            });
        }
        let mut ids: Vec<&str> = Vec::new();
        for d in live.iter().rev() {
            if d.message_id.ends_with(reference) && !ids.contains(&d.message_id.as_str()) {
                ids.push(&d.message_id);
            }
        }
        if ids.len() > 1 {
            return Err(ambiguous(reference, &ids, "delivered to you"));
        }
        if let (Some(seq), Some(id)) = (by_seq, ids.first())
            && seq.message_id != *id
        {
            return Err(invalid(&format!(
                "{reference} is the seq of one message and the short id of another ({}); give the full id",
                short_id(id)
            )));
        }
        let chosen = by_seq.or_else(|| {
            ids.first()
                .and_then(|id| live.iter().rev().find(|d| d.message_id == *id))
        });
        Ok(match chosen {
            Some(d) => Some(self.delivery_value(d, true).await?),
            None => None,
        })
    }

    async fn thread_message(&self, e: &Endpoint, reference: &str) -> Result<Value> {
        let mut found: Vec<Message> = self
            .store
            .member_messages(&self.account_id, &e.id, reference)
            .await?;
        if !suffix(reference) {
            found.retain(|m| m.id == reference);
        }
        if found.len() > 1 {
            let ids: Vec<_> = found.iter().map(|m| m.id.as_str()).collect();
            return Err(ambiguous(reference, &ids, "in your threads"));
        }
        let Some(m) = found.pop().filter(|m| m.from_ep != e.id) else {
            return Ok(Value::Null);
        };
        let rows = self.all_endpoints().await?;
        let address = rows
            .iter()
            .find(|r| r.id == m.from_ep)
            .map_or_else(|| m.from_ep.clone(), |r| self.address(r));
        Ok(
            json!({"id":m.id,"thread":m.thread,"kind":m.kind,"created_at":iso(m.created_at),"from":{"address":address,"endpoint":m.from_ep}}),
        )
    }
}
