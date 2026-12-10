//! The engine as the broker calls it outside an `obj_*` call: each lookup alone, as a call is, and each write as the engine's own
//! unit of work or inside the broker's open transaction.
use futures_util::future::BoxFuture;
use scp_objectives::engine::{
    AskSent, ObjEmitted, ObjTarget, Objectives, Params, Res, sql::storage,
};
use scp_objectives::types::{ObjCaller, ObjEvent};
use serde_json::{Value, json};

pub(crate) struct ForHost<'a>(&'a Objectives);

pub(crate) trait ForHostExt {
    fn for_host(&self) -> ForHost<'_>;
}

impl ForHostExt for Objectives {
    fn for_host(&self) -> ForHost<'_> {
        ForHost(self)
    }
}

fn encode<T: serde::Serialize>(v: T) -> Res<Value> {
    serde_json::to_value(v).map_err(storage)
}

impl ForHost<'_> {
    /// a lookup run alone, as a call is
    async fn look<T: serde::de::DeserializeOwned>(
        &self,
        work: BoxFuture<'_, Res<Value>>,
    ) -> Res<T> {
        let sql = self.0.sql();
        serde_json::from_value(self.0.exclusive(false, Box::pin(sql.read(work))).await?)
            .map_err(storage)
    }

    /// an event's `obj` frame for a watcher, read in one snapshot: nothing when the watcher no longer sees its space
    pub async fn watch_frame(
        &self,
        caller: &ObjCaller,
        emitted: &ObjEmitted,
    ) -> Res<Option<Value>> {
        let e = self.0;
        self.look(Box::pin(async move {
            if !e.sees(caller, &emitted.space).await? {
                return Ok(Value::Null);
            }
            let item = match &emitted.item {
                Some(id) => e.item_for(caller, id).await?,
                None => None,
            };
            let event = e.event_for(caller, &emitted.event).await?;
            let mut frame =
                json!({"space": emitted.event.space, "seq": emitted.seq, "event": event});
            if let Some(item) = item {
                frame["item"] = encode(item)?;
            }
            Ok(frame)
        }))
        .await
    }

    pub async fn answered(&self, message: &str, from: &str, body: &str) -> Res<bool> {
        self.0.host_answered(message, from, body).await
    }

    pub async fn ask_answer(&self, caller: &ObjCaller, ask: &str) -> Res<Option<Value>> {
        self.0.ask_answer(caller, ask).await
    }

    pub async fn ask_sent(&self, comment: &str, outcome: AskSent) -> Res<()> {
        self.0.host_ask_sent(comment, outcome).await
    }

    pub async fn chat_failed(&self, chat: &str, reason: &str, clean: bool) -> Res<()> {
        self.0.host_chat_failed(chat, reason, clean).await
    }

    pub async fn chat_reader(&self, caller: &ObjCaller, chat: &str) -> Res<bool> {
        self.0.chat_reader(caller, chat).await
    }

    pub async fn chat_unsend(&self, chat: &str, seq: f64) -> Res<()> {
        self.0.host_chat_unsend(chat, seq).await
    }

    pub async fn chat_sent(&self, chat: &str, seq: f64) -> Res<()> {
        self.0.host_chat_sent(chat, seq).await
    }

    pub async fn has_ref(&self, reference: &str) -> Res<bool> {
        let e = self.0;
        self.look(Box::pin(async move { encode(e.has_ref(reference).await?) }))
            .await
    }

    pub async fn idem_store(&self, caller: &str, key: &str, result: Value) -> Res<()> {
        self.0.host_idem_store(caller, key, result).await
    }

    /// maps a spent grant's objective inside the claim's transaction; what it changed is published at once and reaches watchers
    /// only once the claim committed
    pub async fn map_objective(
        &self,
        granter: &ObjCaller,
        endpoint: &str,
        spec: &Params,
        title: &str,
        granter_item: Option<&str>,
    ) -> Res<Value> {
        let (mapped, out) = self
            .0
            .map_objective(granter, endpoint, spec, title, granter_item)
            .await?;
        self.0.publish(out).await;
        Ok(mapped)
    }

    pub async fn objective_open(&self, item: &str, endpoint: &str) -> Res<bool> {
        let e = self.0;
        self.look(Box::pin(async move {
            encode(e.objective_open(item, endpoint).await?)
        }))
        .await
    }

    /// hands a retired agent's open items to its spawn parent inside the broker's open transaction
    pub async fn release(&self, agent: &str) -> Res<i64> {
        let (moved, out) = self.0.release_in_tx(agent, Some("parent")).await?;
        self.0.publish(out).await;
        Ok(moved)
    }

    pub async fn sweep_chats(&self) -> Res<()> {
        self.0.sweep_chats().await
    }

    /// the target of an objectives topic name as `obj_subscribe` takes it: `{item}` or `{space}`
    pub async fn topic_target(&self, caller: &ObjCaller, name: &str) -> Res<Option<Params>> {
        let e = self.0;
        let target: Value = self
            .look(Box::pin(async move {
                Ok(match e.topic_target(caller, name).await? {
                    Some(ObjTarget::Item(item)) => json!({"item": item}),
                    Some(ObjTarget::Space(space)) => json!({"space": space}),
                    None => Value::Null,
                })
            }))
            .await?;
        Ok(match target {
            Value::Object(target) => Some(target),
            _ => None,
        })
    }

    /// the spaces a caller sees, as `(id, address)`
    pub async fn visible_spaces(&self, caller: &ObjCaller) -> Res<Vec<(String, String)>> {
        let e = self.0;
        self.look(Box::pin(async move {
            let spaces = e.visible_spaces(caller, false).await?;
            encode(
                spaces
                    .iter()
                    .map(|(s, _)| (s.row.id.clone(), e.space_address(s)))
                    .collect::<Vec<_>>(),
            )
        }))
        .await
    }
}

/// whether an event's changes hide an item from some readers, so a steward outside its readers does not get it either
pub(crate) fn event_hides(event: Option<&ObjEvent>) -> bool {
    let Some(changes) = event.and_then(|e| e.changes.as_ref()) else {
        return false;
    };
    let hidden = |v: &Value| v.get("hidden") == Some(&Value::Bool(true));
    if let Some(relation) = changes.get("relation") {
        for side in [&relation.from, &relation.to] {
            if side.is_object() && (hidden(&side["to"]) || hidden(&side["from"])) {
                return true;
            }
        }
    }
    if let Some(initiatives) = changes.get("initiatives") {
        for side in [&initiatives.from, &initiatives.to] {
            if side.as_array().is_some_and(|list| list.iter().any(hidden)) {
                return true;
            }
        }
    }
    false
}
