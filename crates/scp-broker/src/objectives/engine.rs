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
    /// An untracked outer writer cannot roll back broker deliveries already staged by the engine.
    fn check_internal_writer(&self) -> Res<()> {
        let core = super::lent().ok_or_else(super::unavailable)?;
        if !std::ptr::eq(self.0, &*core.obj.engine) {
            return Err(super::unavailable());
        }
        if crate::store::has_active() {
            core.directory_writer()?;
        }
        Ok(())
    }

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

    /// Maps a spent grant in the claim's writer or as a standalone change.
    pub async fn map_objective(
        &self,
        granter: &ObjCaller,
        endpoint: &str,
        spec: &Params,
        title: &str,
        granter_item: Option<&str>,
    ) -> Res<Value> {
        self.check_internal_writer()?;
        let (mapped, out) = self
            .0
            .map_objective(granter, endpoint, spec, title, granter_item)
            .await?;
        super::publish_internal(self.0, out).await?;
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
        self.check_internal_writer()?;
        let (moved, out) = self.0.release_in_tx(agent, Some("parent")).await?;
        super::publish_internal(self.0, out).await?;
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

#[cfg(test)]
mod internal_writes {
    use super::*;
    use crate::authority::Actor;
    use crate::core::{Core, integer, text};
    use crate::objectives::{Watch, host::review_host::home, locked, rpc};
    use crate::proto::RpcError;
    use crate::state::Mode;
    use crate::store::{Row, SqlValue};

    async fn seed() -> (Core, ObjCaller, Value) {
        let core = home().await;
        let caller = core
            .obj_caller(Some(&Actor::Human { tty: true }))
            .await
            .unwrap();
        core.store.all(
            "UPDATE endpoints SET parent_ep = 'ep_root', depth = 1, tree = 'ep_root' WHERE id = 'ep_worker'",
            &[],
        ).await.unwrap();
        core.lend(core.obj.engine.call(
            &caller,
            "obj_space_create",
            json!({
                "slug":"work", "key":"WK", "access":"org_write", "settings":{"fleet":true}
            }),
        ))
        .await
        .unwrap();
        let item = core
            .lend(core.obj.engine.call(
                &caller,
                "obj_create",
                json!({
                    "space":"work", "kind":"issue", "title":"Task"
                }),
            ))
            .await
            .unwrap();
        *locked(&core.obj.outbox) = Default::default();
        (core, caller, json!({"item":item["id"]}))
    }

    async fn holder(core: &Core, expected: Option<&str>) {
        let items = core
            .store
            .all("SELECT agent FROM obj_items", &[])
            .await
            .unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(text(&items[0], "agent"), expected);
    }

    #[tokio::test]
    async fn grant_then_release_publish_in_order_only_after_commit() {
        let (mut core, caller, spec) = seed().await;
        let grant = Row::from([
            ("issuer".into(), SqlValue::Text(caller.principal)),
            ("objective".into(), SqlValue::Text(spec.to_string())),
        ]);
        let conn = core.state.connect();
        core.state.bind(conn, None, Mode::Human { tty: true });
        let (send, mut receive) = tokio::sync::mpsc::unbounded_channel();
        core.state.connections.get_mut(&conn).unwrap().events = Some(send);
        core.obj.watch.insert(conn, Watch::All);
        let tx = core.obj_directory();
        for commit in [false, true] {
            let result = tx
                .run(async {
                    core.obj_map_in_tx(&grant, "ep_worker").await?;
                    holder(&core, Some("ep_worker")).await;
                    assert_eq!(locked(&core.obj.outbox).marks(), [0; 3]);
                    core.obj_retire_in_tx("ep_worker").await?;
                    holder(&core, Some("ep_root")).await;
                    assert_eq!(locked(&core.obj.outbox).marks(), [0; 3]);
                    assert!(receive.try_recv().is_err());
                    if !commit {
                        return Err(RpcError::internal());
                    }
                    Ok(())
                })
                .await;
            assert_eq!(result.is_ok(), commit);
            assert!(locked(&core.obj.outbox).events.is_empty());
            assert!(receive.try_recv().is_err());
            core.obj_flush().await;
            if !commit {
                holder(&core, None).await;
                let worker = core.must_endpoint("ep_worker").await.unwrap();
                assert!(text(&worker, "objective").is_none());
                assert!(receive.try_recv().is_err());
                assert!(
                    core.store
                        .all("SELECT id FROM messages", &[])
                        .await
                        .unwrap()
                        .is_empty()
                );
                continue;
            }
            holder(&core, Some("ep_root")).await;
            let events = core
                .store
                .all(
                    "SELECT seq FROM obj_events WHERE type = 'assigned' ORDER BY seq",
                    &[],
                )
                .await
                .unwrap();
            assert_eq!(events.len(), 2);
            for row in events {
                let frame = receive.try_recv().expect("committed assignment");
                assert_eq!(frame["params"]["seq"].as_i64(), integer(&row, "seq"));
            }
            core.obj_flush().await;
            assert!(receive.try_recv().is_err());
        }
    }

    #[tokio::test]
    async fn standalone_outboxes_publish_once_and_untracked_writers_fail() {
        let (core, caller, spec) = seed().await;
        let engine = &core.obj.engine;
        let spec = spec.as_object().unwrap();
        let map = async || {
            core.lend(
                engine
                    .for_host()
                    .map_objective(&caller, "ep_worker", spec, "Task", None),
            )
            .await
            .map_err(rpc)
        };
        let untracked = crate::store::transaction(core.store.clone(), async {
            map().await?;
            Ok::<_, RpcError>(())
        })
        .await;
        assert!(untracked.is_err());
        holder(&core, None).await;
        assert_eq!(locked(&core.obj.outbox).marks(), [0; 3]);
        assert!(map().await.unwrap().is_object());
        holder(&core, Some("ep_worker")).await;
        assert_eq!(locked(&core.obj.outbox).events.len(), 1);
        assert_eq!(
            core.lend(engine.for_host().release("ep_worker"))
                .await
                .unwrap(),
            1
        );
        holder(&core, Some("ep_root")).await;
        core.lend(engine.flush()).await;
        assert_eq!(locked(&core.obj.outbox).events.len(), 2);
    }

    #[tokio::test]
    async fn standalone_grant_waits_for_the_endpoint_update() {
        let (core, caller, spec) = seed().await;
        let grant = Row::from([
            ("issuer".into(), SqlValue::Text(caller.principal)),
            ("objective".into(), SqlValue::Text(spec.to_string())),
        ]);
        core.store
            .all(
                "CREATE TRIGGER reject_mapping BEFORE UPDATE OF objective ON endpoints
                 BEGIN SELECT RAISE(ABORT, 'endpoint update failed'); END",
                &[],
            )
            .await
            .unwrap();
        core.obj_map_grant(&grant, "ep_worker").await.unwrap();
        core.lend(core.obj.engine.flush()).await;
        holder(&core, None).await;
        assert_eq!(locked(&core.obj.outbox).marks(), [0; 3]);
        core.store
            .all("DROP TRIGGER reject_mapping", &[])
            .await
            .unwrap();
        core.obj_map_grant(&grant, "ep_worker").await.unwrap();
        holder(&core, Some("ep_worker")).await;
        let worker = core.must_endpoint("ep_worker").await.unwrap();
        let objective: Value = serde_json::from_str(text(&worker, "objective").unwrap()).unwrap();
        assert_eq!(objective["item"], spec["item"]);
        core.lend(core.obj.engine.flush()).await;
        assert_eq!(locked(&core.obj.outbox).events.len(), 1);
    }
}
