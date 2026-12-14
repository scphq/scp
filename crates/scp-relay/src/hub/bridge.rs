use super::*;
use validation::cursor;

impl AccountHub {
    pub(super) async fn bridge_method(
        &mut self,
        id: &str,
        c: &Connection,
        method: &str,
        p: &Value,
    ) -> Result<Value> {
        match method {
            "bridge_grant_map" if self.obj_served() => self.bridge_grant_map(c, p).await,
            "obj_chat_sync" if c.chat_sync => self.obj_chat_sync(c, p).await,
            "mirror" => {
                self.mirrored_full = false;
                let result = self.mirror(c, p).await;
                if result.is_ok() && self.mirrored_full {
                    self.handshakes.remove(id);
                }
                if result.is_ok() && self.topics {
                    self.topics_prune().await?;
                }
                result
            }
            "topic_forward" if self.topics => {
                let from = p["from"]
                    .as_str()
                    .filter(|s| !s.contains('/'))
                    .ok_or_else(|| invalid("from is a handle on the bridge's own machine"))?;
                let method = p["method"]
                    .as_str()
                    .filter(|m| super::topics::topic_method(m))
                    .ok_or_else(|| invalid("method is a topic method"))?;
                let rows = self.endpoints().await?;
                let sender = rows
                    .iter()
                    .find(|e| e.machine == c.machine && e.handle == from && e.token_hash.is_none())
                    .cloned()
                    .ok_or_else(|| Error::new("not_found", "no mirrored sender"))?;
                if sender.kind == "human" && c.grant.as_ref().is_none_or(|g| g.scoped) {
                    return Err(Error::new(
                        "unauthorized",
                        "a scoped token acts as an agent: its machine's human reaches no topics",
                    ));
                }
                let params = p.get("params").cloned().unwrap_or_else(|| json!({}));
                if !params.is_object() {
                    return Err(invalid("params must be an object"));
                }
                let narrow = p["narrow"] == true;
                let mut origin = c.clone();
                origin.tty = p["tty"] == true && !narrow;
                if method == "publish" {
                    let hop = match p.get("hop_floor") {
                        None => 0,
                        Some(v) => v
                            .as_u64()
                            .filter(|n| *n <= 1000)
                            .ok_or_else(|| invalid("hop_floor is a hop count"))?,
                    };
                    if hop > 0 {
                        self.received(&sender.id, &[json!({"hop":hop-1})]).await?;
                    }
                    let send = super::client::publish_params(&params)?;
                    return self.judged_send(&origin, &sender.id, &send, hop).await;
                }
                let actor = super::topics::Actor {
                    endpoint: sender,
                    tty: origin.tty,
                    narrow,
                };
                self.topic_call(actor, method, &params).await
            }
            "forward" => {
                super::client::no_topic(&p["params"]["to"])?;
                let from = p["from"]
                    .as_str()
                    .filter(|s| !s.contains('/'))
                    .ok_or_else(|| invalid("from is a handle on the bridge's own machine"))?;
                let rows = self.endpoints().await?;
                let sender = rows
                    .iter()
                    .find(|e| e.machine == c.machine && e.handle == from)
                    .ok_or_else(|| Error::new("not_found", "no mirrored sender"))?;
                let mut params = p.get("params").cloned().unwrap_or_else(|| json!({}));
                if !params.is_object() {
                    return Err(invalid("params must be an object"));
                }
                if let Some(map) = params.as_object_mut() {
                    map.remove("attachments");
                    map.remove("wait_s");
                }
                let hop = match p.get("hop_floor") {
                    None => 0,
                    Some(v) => v
                        .as_u64()
                        .filter(|n| *n <= 1000)
                        .ok_or_else(|| invalid("hop_floor is a hop count"))?,
                };
                if hop > 0 {
                    self.received(&sender.id, &[json!({"hop":hop-1})]).await?;
                }
                let mut origin = c.clone();
                origin.tty = p["tty"] == true;
                self.judged_send(&origin, &sender.id, &params, hop).await
            }
            "subscribe" => {
                let after = cursor(p)?;
                if let Some(conn) = self.connections.get_mut(id) {
                    conn.subscribed = true;
                }
                let mut replayed = 0;
                let mut cursor = 0;
                loop {
                    let page = self
                        .store
                        .pending_machine_x(
                            &self.account_id,
                            &c.machine,
                            cursor.max(after),
                            cursor,
                            crate::now_ms(),
                            200,
                        )
                        .await?;
                    replayed += self.push_with_capacity(&page, true).await?;
                    if let Some(d) = page.last() {
                        cursor = d.seq;
                    }
                    if page.len() < 200 {
                        break;
                    }
                }
                Ok(json!({"replayed":replayed,"next":cursor.max(after)}))
            }
            "ack" => self.ack(c, p).await,
            "reject" => self.reject(c, p).await,
            "event" => {
                let sender = self
                    .endpoints()
                    .await?
                    .into_iter()
                    .find(|e| e.machine == c.machine && e.handle == string(p, "from"))
                    .ok_or_else(|| Error::new("not_found", "no mirrored sender"))?;
                self.event(&sender, p).await
            }
            "local_events" => self.local_events(c, p).await,
            "list" | "watch" => self.client_method(id, c, method, p).await,
            "machine_wake" => {
                let token = c.grant.as_ref().map(|g| g.token_id.as_str());
                self.set_machine_wake(&c.machine, token, p).await
            }
            _ => Err(Error::new("method_not_found", "no method on a bridge")),
        }
    }
}
