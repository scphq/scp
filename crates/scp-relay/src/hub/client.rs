use super::activity::{activity_view, event_view};
use super::*;
use scp_relay_store::EventLog;
use validation::{no_secret, one_line};

impl AccountHub {
    pub(super) async fn client_method(
        &mut self,
        id: &str,
        c: &Connection,
        method: &str,
        p: &Value,
    ) -> Result<Value> {
        match method {
            "list" => {
                let mut rows = self.endpoints().await?;
                rows.retain(|e| {
                    let f = fields(e);
                    e.kind != "system"
                        && (p["all"] == true
                            || p["historic"] == true
                            || !self.historic(e, crate::now_ms()))
                        && (p["all"] == true
                            || e.kind == "human"
                            || string(&f, "presence") != "offline"
                            || e.last_seen
                                .is_some_and(|at| at > crate::now_ms() - 86400000))
                        && p["kind"]
                            .as_str()
                            .filter(|k| matches!(*k, "agent" | "human"))
                            .is_none_or(|k| k == e.kind)
                        && p["harness"].as_str().is_none_or(|h| f["harness"] == h)
                        && p["presence"]
                            .as_str()
                            .filter(|s| matches!(*s, "online" | "idle" | "offline"))
                            .is_none_or(|s| f["presence"] == s)
                });
                Ok(json!({"endpoints":rows.iter().map(|e|self.view(e)).collect::<Vec<_>>()}))
            }
            "snapshot" | "watch" => {
                if method == "watch"
                    && let Some(c) = self.connections.get_mut(id)
                {
                    c.watching = true;
                }
                let unset = json!({});
                let p = if method == "watch" { &unset } else { p };
                let rows = self.endpoints().await?;
                let ids: Vec<String> = rows
                    .iter()
                    .filter(|e| e.kind != "system")
                    .map(|e| e.id.clone())
                    .collect();
                let counts = self
                    .store
                    .open_delivery_counts(&self.account_id, &ids, crate::now_ms())
                    .await?;
                let mut unread = json!({});
                for e in rows.iter().filter(|e| e.kind != "system") {
                    if let Some(&count) = counts.get(&e.id)
                        && count > 0
                    {
                        unread[self.address(e)] = json!(count);
                    }
                }
                let endpoints = rows
                    .iter()
                    .filter(|e| {
                        e.kind != "system"
                            && (p["all"] == true
                                || p["historic"] == true
                                || !self.historic(e, crate::now_ms()))
                            && (p["all"] == true
                                || e.kind == "human"
                                || fields(e)["presence"] != "offline"
                                || e.last_seen
                                    .is_some_and(|at| at > crate::now_ms() - 86400000))
                    })
                    .map(|e| self.view(e))
                    .collect::<Vec<_>>();
                let activity = self
                    .store
                    .events(&self.account_id, EventLog::Activity, 0)
                    .await?;
                let shown: std::collections::HashSet<_> =
                    endpoints.iter().filter_map(|e| e["id"].as_str()).collect();
                let limit = if method == "watch" {
                    20
                } else {
                    p["activity"]
                        .as_f64()
                        .filter(|n| n.is_finite())
                        .map_or(50, |n| n.floor().clamp(1.0, 1000.0) as usize)
                };
                let mut activity: Vec<_> = activity
                    .iter()
                    .rev()
                    .filter(|event| {
                        event
                            .endpoint
                            .as_deref()
                            .is_none_or(|id| shown.contains(id))
                    })
                    .take(limit)
                    .map(|event| {
                        let mut value = activity_view(event);
                        if let Some(endpoint) =
                            rows.iter().find(|e| Some(&e.id) == event.endpoint.as_ref())
                        {
                            value["endpoint"] = json!(self.address(endpoint));
                        }
                        value
                    })
                    .collect();
                activity.reverse();
                Ok(json!({"endpoints":endpoints,"activity":activity,"unread":unread}))
            }
            "log" => {
                let since = p["since"].as_f64().map(|s| s.max(0.0) as i64);
                let mut rows = self
                    .store
                    .events(&self.account_id, EventLog::Audit, since.unwrap_or(0))
                    .await?;
                let limit = p["limit"]
                    .as_f64()
                    .map_or(200, |n| n.clamp(1.0, 1000.0) as usize);
                if since.is_none() {
                    rows = rows.into_iter().rev().take(limit).collect();
                    rows.reverse();
                } else {
                    rows.truncate(limit);
                }
                let endpoints = self.all_endpoints().await?;
                if self.topics
                    && let Some(viewer) = endpoints.iter().find(|e| e.id == c.endpoint)
                {
                    let live = self.endpoints().await?;
                    let mut seen = HashMap::new();
                    let mut kept = Vec::with_capacity(rows.len());
                    for event in rows {
                        let detail = event_view(&event)["detail"].take();
                        if self
                            .topic_row_shown(viewer, &detail, &live, &mut seen)
                            .await?
                        {
                            kept.push(event);
                        }
                    }
                    rows = kept;
                }
                let rows: Vec<_> = rows
                    .iter()
                    .map(|event| {
                        let mut value = event_view(event);
                        if event.kind.starts_with("judge_") {
                            super::judge::detail_for_agents(&mut value["detail"]);
                        }
                        if let Some(endpoint) = endpoints
                            .iter()
                            .find(|e| Some(&e.id) == event.endpoint.as_ref())
                        {
                            value["endpoint"] = json!(self.address(endpoint));
                        }
                        value
                    })
                    .collect();
                Ok(json!({"rows":rows}))
            }
            "topics" if c.endpoint.is_empty() && self.topics => self.topics_observed(p).await,
            "machines" => self.machines().await,
            "machines_rm" => self.remove_machine(id, c, p).await,
            _ => {
                if c.endpoint.is_empty() {
                    return Err(Error::new(
                        "unauthorized",
                        "this connection has no endpoint",
                    ));
                }
                let mut e = self
                    .endpoints()
                    .await?
                    .into_iter()
                    .find(|e| e.id == c.endpoint)
                    .ok_or_else(|| Error::new("unauthorized", "endpoint released"))?;
                match method {
                    "whoami" => Ok(self.view(&e)),
                    m if !self.topics && super::topics::topic_method(m) => {
                        Err(Error::new("method_not_found", "no method"))
                    }
                    "publish" => {
                        let send = publish_params(p)?;
                        self.judged_send(c, &c.endpoint, &send, 0).await
                    }
                    m if super::topics::topic_method(m) => {
                        let actor = super::topics::Actor {
                            endpoint: e.clone(),
                            tty: c.tty,
                            narrow: false,
                        };
                        self.topic_call(actor, m, p).await
                    }
                    "send" | "ask" => {
                        no_topic(&p["to"])?;
                        let mut send = p.clone();
                        if method == "ask" {
                            send["kind"] = json!("request");
                        }
                        self.judged_send(c, &c.endpoint, &send, 0).await
                    }
                    "inbox" => self.inbox(c, p).await,
                    "ask_wait" => {
                        let request = p["id"]
                            .as_str()
                            .ok_or_else(|| invalid("id is the request's message id"))?;
                        let stored = self
                            .store
                            .message(&self.account_id, request)
                            .await?
                            .filter(|m| m.from_ep == c.endpoint)
                            .ok_or_else(|| Error::new("not_found", "no request"))?;
                        if let Some(d) = self
                            .store
                            .reply_delivery(&self.account_id, &c.endpoint, request, crate::now_ms())
                            .await?
                        {
                            let reply = self.delivery_value(&d, true).await?;
                            let mut access = obj::MailAccess::default();
                            if access.can_receive(self, &c.endpoint, &reply).await? {
                                self.received(&c.endpoint, std::slice::from_ref(&reply))
                                    .await?;
                                return Ok(json!({"id":request,"reply":reply}));
                            }
                        }
                        Ok(if stored.expires_at <= crate::now_ms() {
                            json!({"id":request,"expired":true})
                        } else {
                            json!({"id":request,"pending":true})
                        })
                    }
                    "ack" => self.ack(c, p).await,
                    "status" => {
                        let state = match p.get("state") {
                            None => None,
                            Some(v) => Some(
                                v.as_str()
                                    .filter(|s| {
                                        matches!(*s, "working" | "waiting" | "blocked" | "done")
                                    })
                                    .ok_or_else(|| {
                                        invalid(
                                            "state must be one of working, waiting, blocked, done",
                                        )
                                    })?
                                    .to_owned(),
                            ),
                        };
                        let note = text(one_line(p.get("note")).as_ref(), "note", 280)?;
                        if let Some(note) = note.as_str() {
                            no_secret(note)?;
                        }
                        let mut f = fields(&e);
                        let before = f["status"].clone();
                        let state = state
                            .or_else(|| before["state"].as_str().map(str::to_owned))
                            .unwrap_or_else(|| "working".into());
                        let note = note
                            .as_str()
                            .or_else(|| before["note"].as_str())
                            .unwrap_or_default()
                            .to_owned();
                        f["status"] = json!({"state":state,"note":note});
                        e.fields = f.to_string();
                        self.write_rows(HubWrite {
                            endpoints: vec![e.clone()],
                            ..HubWrite::default()
                        })
                        .await?;
                        let view = self.view(&e);
                        self.announce(&e.machine, vec![view.clone()], false, false)
                            .await?;
                        self.fleet(json!({"type":"status","machine":e.machine,"endpoint":self.address(&e),"status":view["status"]}));
                        Ok(view)
                    }
                    "event" => self.event(&e, p).await,
                    "title" => self.title(e, p).await,
                    "leave" => self.leave(id, e).await,
                    "peers" => self.peers(&e, p).await,
                    "receipts" => self.receipts(&e, p).await,
                    "message" => self.message(&e, p).await,
                    _ => Err(Error::new("method_not_found", "no method")),
                }
            }
        }
    }
}

/// A topic is published to, never sent to.
pub(super) fn no_topic(to: &Value) -> Result<()> {
    let topic = match to {
        Value::Array(list) => list
            .iter()
            .filter_map(Value::as_str)
            .find(|t| scp_core::topic::is_topic(t)),
        v => v.as_str().filter(|t| scp_core::topic::is_topic(t)),
    };
    match topic {
        Some(t) => Err(invalid(&format!("{} is a topic: use publish", t.trim()))),
        None => Ok(()),
    }
}

/// A publish's parameters as the send path takes them: its topic as `to`.
pub(super) fn publish_params(p: &Value) -> Result<Value> {
    if p.get("to").is_some() {
        return Err(invalid("a publish names its topic, not to"));
    }
    let topic = p["topic"]
        .as_str()
        .filter(|t| scp_core::topic::is_topic(t))
        .ok_or_else(|| invalid("topic is <org>/#<name>"))?;
    let mut send = p.clone();
    if let Some(map) = send.as_object_mut() {
        map.remove("topic");
        map.insert("to".into(), json!(topic));
    }
    Ok(send)
}
