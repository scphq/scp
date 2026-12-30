//! Periodic cleanup: expired mail, dead hooks, offline statuses, endpoint
//! retention, audit retention and idle groups.

use std::collections::{HashMap, HashSet};

use scp_core::protocol::LIMITS;

use crate::core::{Core, now_ms, text};
use crate::objectives::Impact;
use crate::proto::RpcError;
use crate::reports::RESET_REPORTS;
use crate::store::SqlValue;
use crate::views::presence;

const GONE_PREFIX: &str = "_gone_";
const RETENTION_KINDS: &str = "(kind = 'agent' OR (kind IN ('human', 'system') AND remote IS NULL AND substr(handle, 1, 6) = '_gone_'))";
const BROKER_WAKE_SQL: &str = "COALESCE(wake IN ('codex-queue'), 0)";

fn s(value: &str) -> SqlValue {
    SqlValue::Text(value.to_owned())
}

fn seconds(core: &Core, key: &str, fallback: u64) -> i64 {
    core.limits.get(key).unwrap_or(fallback) as i64
}

fn pid_of(process: &str) -> Option<u32> {
    let rest = process.strip_prefix("pid:")?;
    let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
    digits.parse().ok().filter(|pid| *pid != 0)
}

/// the offline age after which a child or retired row is deleted; `None` keeps every row
fn retire_after_s(limits: &crate::proto::Limits) -> Option<i64> {
    match limits.0.get("endpointRetireS") {
        Some(None) => None,
        Some(Some(value)) => Some(*value as i64),
        None => Some(LIMITS.endpoint_retire_s as i64),
    }
}

/// the most rows one sweep retires; `usize::MAX` is no cap, 0 disables retiring
fn retire_max(limits: &crate::proto::Limits) -> usize {
    match limits.0.get("endpointRetireMax") {
        Some(None) => usize::MAX,
        Some(Some(value)) => *value as usize,
        None => LIMITS.endpoint_retire_max as usize,
    }
}

impl Core {
    pub async fn sweep(&mut self) -> Result<(), RpcError> {
        let now = now_ms();
        let purge_ms = seconds(self, "purgeAfterS", LIMITS.purge_after_s) * 1000;
        self.store
            .all(
                "DELETE FROM deliveries WHERE expires_at <= ? OR (acked_at IS NOT NULL AND acked_at <= ?)",
                &[SqlValue::Int(now), SqlValue::Int(now - purge_ms)],
            )
            .await?;
        self.store
            .all(
                "DELETE FROM deliveries WHERE substr(endpoint, 1, 6) = 'spawn:' AND substr(endpoint, 7) NOT IN (SELECT token_hash FROM grants WHERE used_by IS NULL AND revoked_at IS NULL AND expires_at > ?)",
                &[SqlValue::Int(now)],
            )
            .await?;
        self.store
            .all(
                "DELETE FROM topic_retained WHERE message_id IN (SELECT id FROM messages WHERE expires_at <= ?)",
                &[SqlValue::Int(now)],
            )
            .await?;
        self.store
            .all(
                "DELETE FROM messages WHERE expires_at <= ? AND id NOT IN (SELECT message_id FROM deliveries) AND id NOT IN (SELECT message_id FROM topic_retained)",
                &[SqlValue::Int(now - purge_ms)],
            )
            .await?;
        self.store
            .all(
                "DELETE FROM idempotency WHERE created_at <= ?",
                &[SqlValue::Int(
                    now - seconds(self, "idempotencyS", LIMITS.idempotency_s) * 1000,
                )],
            )
            .await?;
        self.store
            .all(
                "DELETE FROM pair_events WHERE at <= ?",
                &[SqlValue::Int(now - 3_600_000)],
            )
            .await?;
        self.store
            .all("DELETE FROM blocks WHERE until <= ?", &[SqlValue::Int(now)])
            .await?;
        self.end_exited_at(now).await?;
        self.settle_offline_at(now).await?;
        self.settle_revived(now, None).await?;
        self.retire_endpoints(now).await?;
        Box::pin(self.obj_sweep()).await;
        Box::pin(self.obj_flush()).await;
        self.prune_handle_bound(now).await?;
        crate::store::schema::prune_audit(
            self.store.as_ref(),
            self.limits.get("auditKeepS").map(|value| value as i64),
        )
        .await?;
        self.store
            .all(
                "DELETE FROM grants WHERE expires_at <= ? AND (used_by IS NULL OR used_by NOT IN (SELECT id FROM endpoints))",
                &[SqlValue::Int(now)],
            )
            .await?;
        self.store
            .all(
                "DELETE FROM tree_events WHERE at <= ?",
                &[SqlValue::Int(now - 3_600_000)],
            )
            .await?;
        let tx = self.obj_directory();
        tx.run(async {
            let removed = self.store
                .all(
                    "DELETE FROM group_members WHERE endpoint NOT IN (SELECT id FROM endpoints) RETURNING endpoint",
                    &[],
                )
                .await?;
            if !removed.is_empty() {
                Box::pin(self.obj_changed(&[], Impact::All)).await?;
            }
            Ok(())
        })
        .await?;
        Box::pin(self.obj_flush()).await;
        self.sweep_topics().await?;
        self.store
            .all(
                "DELETE FROM peek_turns WHERE endpoint NOT IN (SELECT id FROM endpoints WHERE peek IS NOT NULL AND substr(handle, 1, 6) != '_gone_')",
                &[],
            )
            .await?;
        self.drop_idle_groups(now).await
    }

    /// ends hook presence whose harness process exited, and lapses wakes no waker holds
    async fn end_exited_at(&mut self, now: i64) -> Result<(), RpcError> {
        let rows = self
            .store
            .all(
                "SELECT id, process FROM endpoints WHERE kind = 'agent' AND connections = 0 AND hook_seen IS NOT NULL AND process IS NOT NULL",
                &[],
            )
            .await?;
        let mut alive: HashMap<u32, bool> = HashMap::new();
        for row in rows {
            let (Some(id), Some(process)) = (text(&row, "id"), text(&row, "process")) else {
                continue;
            };
            let Some(pid) = pid_of(process) else { continue };
            let running = match alive.get(&pid) {
                Some(running) => *running,
                None => {
                    let running = self.procs.alive(&format!("pid:{pid}")).await;
                    alive.insert(pid, running);
                    running
                }
            };
            if running || self.by_id(id).await?.is_none() {
                continue;
            }
            self.store
                .all(
                    &format!(
                        "UPDATE endpoints SET {RESET_REPORTS}, hook_seen = NULL, hook_ended = ?, session = NULL, wake = CASE WHEN wakers = 0 AND NOT {BROKER_WAKE_SQL} THEN NULL ELSE wake END WHERE id = ? AND connections = 0"
                    ),
                    &[SqlValue::Int(now), s(id)],
                )
                .await?;
        }
        let grace = seconds(self, "restartGraceS", LIMITS.restart_grace_s) * 1000;
        let lapsed = self
            .store
            .all(
                "SELECT id FROM endpoints WHERE wake IS NOT NULL AND wakers = 0 AND waker_left < ?",
                &[SqlValue::Int(now - grace)],
            )
            .await?;
        for row in lapsed {
            if let Some(id) = text(&row, "id") {
                let id = id.to_owned();
                self.lapse_wake(&id, now).await?;
            }
        }
        Ok(())
    }

    /// an offline agent drops a working or waiting status nobody keeps current
    async fn settle_offline_at(&self, now: i64) -> Result<(), RpcError> {
        let rows = self
            .store
            .all(
                "SELECT * FROM endpoints WHERE kind = 'agent' AND connections = 0 AND status_state IN ('working', 'waiting')",
                &[],
            )
            .await?;
        for row in rows {
            if presence(&row, now) == "offline" {
                self.store
                    .all(
                        "UPDATE endpoints SET status_state = NULL, status_note = NULL WHERE id = ?",
                        &[SqlValue::Text(
                            text(&row, "id").unwrap_or_default().to_owned(),
                        )],
                    )
                    .await?;
            }
        }
        Ok(())
    }

    /// deletes child and retired rows offline past the retention age that nothing references
    async fn retire_endpoints(&mut self, now: i64) -> Result<usize, RpcError> {
        let Some(after_s) = retire_after_s(&self.limits) else {
            return Ok(0);
        };
        let max = retire_max(&self.limits);
        if max == 0 {
            return Ok(0);
        }
        let cutoff = now - after_s * 1000;
        let held = if self
            .store
            .all(
                "SELECT 1 AS n FROM sqlite_master WHERE type = 'table' AND name = 'judge_holds'",
                &[],
            )
            .await?
            .is_empty()
        {
            ""
        } else {
            "AND id NOT IN (SELECT from_ep FROM judge_holds WHERE state IN ('held', 'releasing'))"
        };
        let query = format!(
            "SELECT * FROM endpoints WHERE {RETENTION_KINDS} AND connections = 0
             AND ((parent_ep IS NOT NULL AND named IS NULL AND linked IS NULL) OR substr(handle, 1, 6) = '_gone_')
             AND COALESCE(last_seen, created_at) <= ? AND COALESCE(hook_seen, 0) <= ? AND COALESCE(hook_ended, 0) <= ?
             AND hibernate IS NULL AND wake IS NULL AND wakers = 0 AND wake_ticket IS NULL AND hold_ref IS NULL
             AND id NOT IN (SELECT parent_ep FROM endpoints WHERE parent_ep IS NOT NULL)
             AND id NOT IN (SELECT spawner FROM spawn_via)
             AND id NOT IN (SELECT tree FROM endpoints WHERE tree IS NOT NULL AND tree != id)
             AND id NOT IN (SELECT endpoint FROM deliveries WHERE acked_at IS NULL AND expires_at > ?)
             AND id NOT IN (SELECT from_ep FROM messages WHERE expires_at > ?)
             AND id NOT IN (SELECT d.endpoint FROM deliveries d JOIN messages m ON m.id = d.message_id WHERE d.expires_at > ? AND (m.kind = 'request' OR m.require_reply = 1))
             {held}
             AND id NOT IN (SELECT owner FROM groups) AND id NOT IN (SELECT tree FROM groups WHERE tree IS NOT NULL)
             AND id NOT IN (SELECT subject FROM admins)
             AND id NOT IN (SELECT issuer FROM grants WHERE revoked_at IS NULL AND expires_at > ?)
             AND id NOT IN (SELECT under FROM grants WHERE revoked_at IS NULL AND expires_at > ?)
             AND id NOT IN (SELECT used_by FROM grants WHERE used_by IS NOT NULL AND revoked_at IS NULL AND expires_at > ?)
             ORDER BY COALESCE(last_seen, created_at), id"
        );
        let params: Vec<SqlValue> = [cutoff, cutoff, cutoff, now, now, now, now, now, now]
            .into_iter()
            .map(SqlValue::Int)
            .collect();
        let mut retired = 0_usize;
        for _pass in 0..8 {
            if retired >= max {
                break;
            }
            let rows = self.store.all(&query, &params).await?;
            let mut ids: Vec<String> = Vec::new();
            for row in rows {
                if ids.len() >= max - retired {
                    break;
                }
                let Some(id) = text(&row, "id") else { continue };
                if text(&row, "hibernate").is_some() {
                    continue;
                }
                let running = match text(&row, "process") {
                    None => false,
                    Some(key) => self.procs.alive(key).await,
                };
                if !running {
                    ids.push(id.to_owned());
                }
            }
            if ids.is_empty() {
                break;
            }
            let tx = self.obj_directory();
            tx.run(async {
                let impact = Box::pin(self.obj_retire_batch_in_tx(&ids)).await?;
                for chunk in ids.chunks(50) {
                    let marks = vec!["?"; chunk.len()].join(", ");
                    let values: Vec<SqlValue> = chunk.iter().map(|id| s(id)).collect();
                    for (table, column) in [
                        ("deliveries", "endpoint"),
                        ("group_members", "endpoint"),
                        ("peek_turns", "endpoint"),
                        ("activity", "endpoint"),
                        ("idempotency", "from_ep"),
                        ("aliases", "endpoint"),
                        ("endpoints", "id"),
                    ] {
                        self.store
                            .all(
                                &format!("DELETE FROM {table} WHERE {column} IN ({marks})"),
                                &values,
                            )
                            .await?;
                    }
                }
                Box::pin(self.obj_changed(&[], impact)).await
            })
            .await?;
            retired += ids.len();
            self.forget(&ids);
            Box::pin(self.obj_flush()).await;
        }
        Ok(retired)
    }

    /// deletes agents and retired proxies unreferenced for the handle bound, releasing their items with the delete
    async fn prune_handle_bound(&mut self, now: i64) -> Result<(), RpcError> {
        let bound_ms = seconds(self, "handleBoundS", LIMITS.handle_bound_s) * 1000;
        let rows = self
            .store
            .all(
                &format!(
                    "SELECT id FROM endpoints WHERE {RETENTION_KINDS} AND connections = 0 AND COALESCE(last_seen, created_at) <= ? AND (hibernate IS NULL OR revive IS NULL)
                     AND id NOT IN (SELECT endpoint FROM deliveries) AND id NOT IN (SELECT from_ep FROM messages) AND id NOT IN (SELECT parent_ep FROM endpoints WHERE parent_ep IS NOT NULL)
                     AND id NOT IN (SELECT spawner FROM spawn_via)"
                ),
                &[SqlValue::Int(now - bound_ms)],
            )
            .await?;
        let ids: Vec<String> = rows
            .iter()
            .filter_map(|row| text(row, "id").map(str::to_owned))
            .collect();
        for chunk in ids.chunks(50) {
            let marks = vec!["?"; chunk.len()].join(", ");
            let values: Vec<SqlValue> = chunk.iter().map(|id| s(id)).collect();
            let tx = self.obj_directory();
            tx.run(async {
                let impact = Box::pin(self.obj_retire_batch_in_tx(chunk)).await?;
                self.store
                    .all(
                        &format!("DELETE FROM aliases WHERE endpoint IN ({marks})"),
                        &values,
                    )
                    .await?;
                self.store
                    .all(
                        &format!("DELETE FROM endpoints WHERE id IN ({marks})"),
                        &values,
                    )
                    .await?;
                Box::pin(self.obj_changed(&[], impact)).await
            })
            .await?;
            self.forget(chunk);
            Box::pin(self.obj_flush()).await;
        }
        Ok(())
    }

    /// drops unpinned groups whose tree root is gone or idle past the group idle age
    async fn drop_idle_groups(&mut self, now: i64) -> Result<(), RpcError> {
        let idle_ms = seconds(self, "groupIdleS", LIMITS.group_idle_s) * 1000;
        let groups = self
            .store
            .all(
                "SELECT * FROM groups WHERE pinned = 0 AND tree IS NOT NULL",
                &[],
            )
            .await?;
        for group in groups {
            let (Some(name), Some(tree)) = (text(&group, "name"), text(&group, "tree")) else {
                continue;
            };
            let (name, tree) = (name.to_owned(), tree.to_owned());
            let root = self.by_id(&tree).await?;
            let gone = root
                .as_ref()
                .is_none_or(|row| text(row, "handle").unwrap_or("").starts_with(GONE_PREFIX));
            let seen = !self
                .store
                .all(
                    "SELECT 1 AS n FROM endpoints WHERE (id = ? OR tree = ?) AND (connections > 0 OR MAX(COALESCE(last_seen, created_at), COALESCE(hook_seen, 0)) > ?) LIMIT 1",
                    &[s(&tree), s(&tree), SqlValue::Int(now - idle_ms)],
                )
                .await?
                .is_empty();
            if gone || !seen {
                self.drop_group(&name).await?;
                Box::pin(self.obj_flush()).await;
            }
        }
        Ok(())
    }

    fn forget(&mut self, ids: &[String]) {
        let gone: HashSet<&str> = ids.iter().map(String::as_str).collect();
        self.state
            .addresses
            .retain(|id, _| !gone.contains(id.as_str()));
        self.state.known.retain(|id, _| !gone.contains(id.as_str()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::authority::Actor;
    use crate::core::integer;
    use crate::paths::Paths;
    use crate::proto::Limits;
    use crate::store::Engine;
    use serde_json::json;

    #[tokio::test(flavor = "multi_thread")]
    async fn sweep_without_rounds_never_walks_the_directory() {
        for engine in [
            Engine::Sqlite,
            #[cfg(feature = "turso")]
            Engine::Turso,
        ] {
            let dir =
                std::env::temp_dir().join(format!("scp-sweep-{:032x}", rand::random::<u128>()));
            std::fs::create_dir(&dir).unwrap();
            let paths = Paths::new(dir.clone());
            let store = engine.open(&paths.database).unwrap();
            let mut limits = Limits::default();
            limits.0.insert("endpointRetireMax".into(), None);
            let mut core = Core::new(store, limits, paths, dir.join("policy.json"))
                .await
                .unwrap();
            let caller = core
                .obj_caller(Some(&Actor::Human { tty: true }))
                .await
                .unwrap();
            let call = |method, params| core.lend(core.obj.engine.call(&caller, method, params));
            Box::pin(call("obj_space_create", json!({"slug":"work","key":"WK"})))
                .await
                .unwrap();
            let item = Box::pin(call(
                "obj_create",
                json!({"space":"work","title":"Held","kind":"issue"}),
            ))
            .await
            .unwrap();
            Box::pin(core.obj_flush()).await;
            let insert = "INSERT INTO endpoints (id,handle,kind,created_at,parent_ep) VALUES";
            core.store
                .all(
                    &format!("{insert} ('keep','keep','agent',9000000000000,NULL)"),
                    &[],
                )
                .await
                .unwrap();
            for start in (0..2098).step_by(50) {
                let parent = if start < 2000 { "'keep'" } else { "NULL" };
                let rows = (start..(start + 50).min(2098))
                    .map(|n| format!("('ep_{n}','worker{n}','agent',1,{parent})"))
                    .collect::<Vec<_>>()
                    .join(",");
                core.store
                    .all(&format!("{insert} {rows}"), &[])
                    .await
                    .unwrap();
            }
            let old = now_ms() - 2 * 86_400_000;
            core.store
                .all(
                    "INSERT INTO endpoints (id,handle,kind,created_at,hook_ended,remote) VALUES
                     ('human','_gone_human','human',?,NULL,NULL),
                     ('system','_gone_system','system',?,NULL,NULL),
                     ('old_human','_gone_old_human','human',1,9000000000000,NULL),
                     ('old_system','_gone_old_system','system',1,9000000000000,NULL),
                     ('live','_gone_live','human',1,NULL,'lab/')",
                    &[SqlValue::Int(old), SqlValue::Int(old)],
                )
                .await
                .unwrap();
            core.store
                .all(
                    "UPDATE obj_items SET agent = 'ep_2000' WHERE id = ?",
                    &[s(item["id"].as_str().unwrap())],
                )
                .await
                .unwrap();
            let (probes, walks) = core.review_work();
            Box::pin(core.sweep()).await.unwrap();
            let expected = if cfg!(feature = "turso") { 0 } else { 3 };
            assert_eq!(core.review_work(), (probes + expected, walks));
            for id in ["human", "system", "old_human", "old_system"] {
                assert!(core.by_id(id).await.unwrap().is_none());
            }
            assert!(core.by_id("live").await.unwrap().is_some());
            let agents = core
                .store
                .all("SELECT id FROM endpoints WHERE kind = 'agent'", &[])
                .await
                .unwrap();
            assert_eq!(agents.len(), 1);
            assert_eq!(text(&agents[0], "id"), Some("keep"));
            let released = core
                .store
                .all(
                    "SELECT id FROM obj_items WHERE agent IS NULL AND last_agent = 'ep_2000'",
                    &[],
                )
                .await
                .unwrap();
            assert_eq!(released.len(), 1);
            assert_eq!(text(&released[0], "id"), item["id"].as_str());
            drop(core);
            std::fs::remove_dir_all(dir).unwrap();
        }
    }

    #[test]
    fn retire_age_none_keeps_every_row_and_max_none_is_no_cap() {
        let mut limits = Limits::default();
        assert_eq!(retire_after_s(&limits), Some(86_400));
        limits.0.insert("endpointRetireS".into(), None);
        assert_eq!(retire_after_s(&limits), None);
        let mut limits = Limits::default();
        limits.0.insert("endpointRetireMax".into(), None);
        assert_eq!(retire_max(&limits), usize::MAX);
        let mut limits = Limits::default();
        limits.0.insert("endpointRetireMax".into(), Some(0));
        assert_eq!(retire_max(&limits), 0);
    }

    #[test]
    fn pid_parsing_skips_bare_and_zero() {
        assert_eq!(pid_of("pid:42:Mon-Jan-1-00:00:00-2026"), Some(42));
        assert_eq!(pid_of("pid:42"), Some(42));
        assert_eq!(pid_of("pid:0:x"), None);
        assert_eq!(pid_of("sub:1"), None);
        assert_eq!(pid_of("pid:"), None);
    }

    #[test]
    fn integer_rows_read_back() {
        let mut row = crate::store::Row::new();
        row.insert("n".into(), SqlValue::Int(7));
        assert_eq!(integer(&row, "n"), Some(7));
    }
}

#[cfg(all(test, not(feature = "turso")))]
mod review_sweep {
    use super::*;
    use crate::core::integer;
    use crate::identity::review_identity::{
        dismissed, execute, history, home, issue, revision, rounds,
    };
    use crate::objectives::Watch;
    use crate::state::Mode;
    use crate::store::Row;
    use serde_json::{Value, json};

    fn field<'a>(row: &'a Row, key: &str) -> &'a str {
        text(row, key).unwrap()
    }

    async fn subscriptions(core: &Core) -> Vec<Row> {
        core.store
            .all(
                "SELECT target, principal, space FROM obj_subs ORDER BY rowid",
                &[],
            )
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn marked_home_without_outstanding_rounds_still_rebinds_owners() {
        let mut core = home().await;
        let item = issue(&core).await;
        let human = core.human_id().await.unwrap().unwrap();
        execute(&core, "UPDATE obj_items SET owner = 'ep_review'").await;
        execute(
            &core,
            "UPDATE endpoints SET handle = '_gone_ep_review' WHERE id = 'ep_review'",
        )
        .await;
        let (probes, walks) = core.review_work();
        core.obj_directory()
            .run(core.obj_before_binding("ep_other"))
            .await
            .unwrap();
        assert_eq!(core.review_work(), (probes + 1, walks));
        assert_eq!(Box::pin(core.retire_endpoints(now_ms())).await.unwrap(), 1);
        assert_eq!(core.review_work(), (probes + 2, walks));
        let rows = core
            .store
            .all("SELECT id, owner, review_contributors FROM obj_items", &[])
            .await
            .unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(text(&rows[0], "id"), item["id"].as_str());
        assert_eq!(field(&rows[0], "owner"), "ep_review");
        assert_eq!(
            field(&rows[0], "review_contributors"),
            json!(["ep_peer", human]).to_string()
        );
        let _ = std::fs::remove_dir_all(&core.paths.dir);
    }

    async fn review_batch(prune: bool) -> (Core, String) {
        let mut core = home().await;
        execute(
            &core,
            "INSERT INTO endpoints (id,handle,kind,harness,created_at,depth) VALUES
             ('ep_keep','keep','agent','cli',9000000000000,0),
             ('ep_human','_gone_ep_human','human','human',4,0),
             ('ep_system','_gone_ep_system','system','relay',5,0)",
        )
        .await;
        for reviewer in ["ep_review", "ep_other", "ep_child"] {
            rounds(&mut core, reviewer).await;
        }
        if !prune {
            execute(
                &core,
                "INSERT INTO endpoints (id,handle,kind,harness,created_at,depth) VALUES
                 ('ep_stay','stay','agent','cli',9000000000000,0)",
            )
            .await;
            rounds(&mut core, "ep_stay").await;
        }
        let held = issue(&core).await;
        let id = held["id"].as_str().unwrap().to_owned();
        Box::pin(core.obj_flush()).await;
        core.store
            .all(
                "UPDATE obj_items SET agent = 'ep_review' WHERE id = ?",
                &[s(&id)],
            )
            .await
            .unwrap();
        execute(&core, "DELETE FROM deliveries").await;
        execute(&core, "DELETE FROM messages").await;
        execute(
            &core,
            "UPDATE endpoints SET parent_addr = 'desk/review'
             WHERE id IN ('ep_child','ep_stay')",
        )
        .await;
        if !prune {
            execute(
                &core,
                "UPDATE endpoints SET parent_ep = 'ep_keep', tree = 'ep_keep', depth = 1
                 WHERE id = 'ep_review'",
            )
            .await;
            execute(
                &core,
                "UPDATE endpoints SET handle = '_gone_' || id, created_at = CASE id
                 WHEN 'ep_other' THEN 2 ELSE 3 END WHERE id IN ('ep_other','ep_child')",
            )
            .await;
        }
        (core, id)
    }

    fn check_status(message: &Row, delivery: &Row, human: &str, id: &str, number: i64, seq: i64) {
        let mid = field(message, "id");
        assert_eq!(field(message, "kind"), "status");
        assert_eq!(field(message, "from_ep"), human);
        assert_eq!(field(message, "thread"), format!("obj:{id}"));
        assert_eq!(
            field(message, "body"),
            format!("WK-{number} handed back to local/keep")
        );
        assert_eq!(field(message, "via"), format!("local/#obj.work.{number}"));
        assert_eq!(field(message, "to_addr"), field(message, "via"));
        assert_eq!(
            serde_json::from_str::<Value>(field(message, "obj")).unwrap(),
            json!({"space":"local/work","item":id,"seq":seq,"type":"assigned"})
        );
        assert_eq!(field(delivery, "message_id"), mid);
        assert_eq!(field(delivery, "endpoint"), "ep_keep");
    }

    fn check_batch_history(
        before: &mut [Vec<Row>],
        after: &[Vec<Row>],
        count: i64,
        surviving_reviewer: Option<&str>,
    ) -> (String, i64) {
        let space = before[0]
            .iter_mut()
            .find(|r| text(r, "slug") == Some("work"))
            .unwrap();
        let space_id = field(space, "id").to_owned();
        let start = integer(space, "seq").unwrap();
        space.insert("seq".into(), SqlValue::Int(start + count));
        assert_eq!(before[0], after[0]);
        let mut expected = before[2].clone();
        for (round, saved) in expected.iter_mut().zip(&after[2]) {
            if Some(field(round, "reviewer")) == surviving_reviewer {
                continue;
            }
            round.insert("state".into(), s("dismissed"));
            round.insert("dismissal".into(), s("ineligible"));
            let at = integer(saved, "dismissed_at").unwrap();
            round.insert("dismissed_at".into(), SqlValue::Int(at));
        }
        assert_eq!(expected, after[2]);
        assert_eq!(before[3..5], after[3..5]);
        assert_eq!(before[5][..], after[5][..before[5].len()]);
        assert_eq!(before[6][..], after[6][..before[6].len()]);
        assert_eq!(before[7..10], after[7..10]);
        (space_id, start)
    }

    fn dismissal_changes(round: &Row) -> Value {
        let review = field(round, "id");
        let state = field(round, "state");
        json!({"review":{
            "from":{"id":review,"state":state,"used_version":null,"dismissal":null},
            "to":{"id":review,"state":"dismissed","used_version":null,"dismissal":"ineligible"}
        }})
    }

    fn check_event(
        event: &Row,
        space_id: &str,
        seq: i64,
        item: &str,
        kind: &str,
        summary: &str,
        changes: &Value,
    ) {
        assert_eq!(event["record"], SqlValue::Null);
        assert_eq!(field(event, "space"), space_id);
        assert_eq!(integer(event, "seq"), Some(seq));
        assert_eq!(field(event, "item"), item);
        assert_eq!(field(event, "actor"), "system");
        assert_eq!(field(event, "type"), kind);
        assert_eq!(field(event, "summary"), summary);
        assert_eq!(
            &serde_json::from_str::<Value>(field(event, "changes")).unwrap(),
            changes
        );
    }

    fn check_notifications(
        before: &[Vec<Row>],
        after: &[Vec<Row>],
        start: i64,
        mut notifications: Vec<(i64, &str, &str)>,
    ) {
        let events = &after[5][before[5].len()..];
        let mut previous = start;
        let mut actual = Vec::new();
        for row in &after[6][before[6].len()..] {
            let seq = integer(row, "seq").unwrap();
            assert!(seq >= previous);
            previous = seq;
            let event = &events[(seq - start - 1) as usize];
            assert_eq!(field(row, "event"), field(event, "id"));
            for key in ["actor", "space", "item", "summary"] {
                assert_eq!(row[key], event[key]);
            }
            assert_eq!(row["created_at"], event["at"]);
            for key in ["read_at", "archived_at", "snoozed_until"] {
                assert_eq!(row[key], SqlValue::Null);
            }
            actual.push((seq, field(row, "principal"), field(row, "reason")));
        }
        notifications.sort_unstable();
        actual.sort_unstable();
        assert_eq!(actual, notifications);
    }

    fn check_delivery(
        after: &[Vec<Row>],
        frames: &mut tokio::sync::mpsc::UnboundedReceiver<Value>,
        prune: bool,
        human: &str,
        id: &str,
        seq: i64,
    ) {
        let (messages, deliveries) = (&after[10], &after[11]);
        if prune {
            assert!(messages.is_empty() && deliveries.is_empty());
        } else {
            assert_eq!(messages.len(), 1);
            assert_eq!(deliveries.len(), 1);
            check_status(&messages[0], &deliveries[0], human, id, 9, seq);
            let mid = field(&messages[0], "id");
            let fleet = frames.try_recv().unwrap();
            assert_eq!(fleet["method"], "fleet");
            assert_eq!(fleet["params"]["id"], mid);
            assert_eq!(fleet["params"]["to"], json!(["local/keep"]));
        }
    }

    #[tokio::test]
    async fn sweep_keeps_binding_release_and_post_delete_event_order() {
        for prune in [false, true] {
            let (mut core, held) = review_batch(prune).await;
            for id in ["ep_human", "ep_system"] {
                core.state
                    .addresses
                    .insert(id.into(), format!("local/_gone_{id}"));
            }
            let id = held.as_str();
            let human = core.human_id().await.unwrap().unwrap();
            let conn = core.state.connect();
            core.state
                .bind(conn, Some(human.clone()), Mode::Human { tty: true });
            let watcher = core.state.connections.get_mut(&conn).unwrap();
            let (send, mut frames) = tokio::sync::mpsc::unbounded_channel();
            watcher.events = Some(send);
            watcher.watching = true;
            core.obj.watch.insert(conn, Watch::All);

            let mut before = history(&core).await;
            let mut subs = subscriptions(&core).await;
            let initial = revision(&core).await;
            let (probes, walks) = core.review_work();
            if prune {
                Box::pin(core.prune_handle_bound(now_ms())).await.unwrap();
            } else {
                assert_eq!(Box::pin(core.retire_endpoints(now_ms())).await.unwrap(), 5);
            }
            assert_eq!(core.review_work(), (probes + 1, walks + 1));
            assert_eq!(revision(&core).await, initial + 1);
            for id in ["ep_human", "ep_system"] {
                assert!(core.by_id(id).await.unwrap().is_none());
                assert!(!core.state.addresses.contains_key(id));
            }
            for reviewer in ["ep_review", "ep_other", "ep_child"] {
                assert!(core.by_id(reviewer).await.unwrap().is_none());
                dismissed(&core, reviewer).await;
            }
            if !prune {
                assert!(core.by_id("ep_stay").await.unwrap().is_some());
                dismissed(&core, "ep_stay").await;
            }
            let after = history(&core).await;
            let count = if prune { 7 } else { 9 };
            let (space_id, start) = check_batch_history(&mut before, &after, count, None);

            let parent = (!prune).then_some("ep_keep");
            for (item, saved) in before[1].iter_mut().zip(&after[1]) {
                if field(item, "id") == id {
                    let version = integer(item, "version").unwrap();
                    item.insert("version".into(), SqlValue::Int(version + 1));
                    item.insert("agent".into(), parent.map_or(SqlValue::Null, s));
                    item.insert("last_agent".into(), s("ep_review"));
                    item.insert(
                        "review_contributors".into(),
                        s(&json!(["ep_peer", human]).to_string()),
                    );
                    let updated = integer(saved, "updated_at").unwrap();
                    item.insert("updated_at".into(), SqlValue::Int(updated));
                }
            }
            assert_eq!(before[1], after[1]);
            if let Some(parent) = parent {
                subs.push(Row::from([
                    ("target".into(), s(id)),
                    ("principal".into(), s(parent)),
                    ("space".into(), s(&space_id)),
                ]));
            }
            assert_eq!(subscriptions(&core).await, subs);

            // The linked reviewers lose eligibility before the parent's release. On prune the
            // two roots remain eligible until deletion, regardless of the chunk's row order.
            let mut order = vec![(1, id, None)];
            for round in &before[2] {
                let phase = match field(round, "reviewer") {
                    "ep_child" | "ep_stay" => 0,
                    "ep_review" if !prune => 0,
                    _ => 2,
                };
                order.push((phase, field(round, "item"), Some(round)));
            }
            order.sort_by_key(|(phase, item, _)| (*phase, *item));
            assert_eq!(order.len(), count as usize);

            let events = &after[5][before[5].len()..];
            assert_eq!(events.len(), order.len());
            let mut notifications = Vec::new();
            check_delivery(&after, &mut frames, prune, &human, id, start + 7);
            for (index, ((phase, item, round), event)) in order.into_iter().zip(events).enumerate()
            {
                let seq = start + index as i64 + 1;
                let (kind, summary, changes) = if let Some(round) = round {
                    if !prune || phase == 0 {
                        notifications.push((seq, field(round, "reviewer"), "subscribed"));
                    }
                    let changes = dismissal_changes(round);
                    ("updated", "Independent review dismissed", changes)
                } else {
                    let summary = if let Some(parent) = parent {
                        notifications.push((seq, parent, "assigned"));
                        "handed back to local/keep"
                    } else {
                        "handed back to no agent"
                    };
                    let changes = json!({"agent":{"from":"ep_review","to":parent}});
                    ("assigned", summary, changes)
                };
                notifications.push((seq, "ep_peer", "owner"));
                check_event(event, &space_id, seq, item, kind, summary, &changes);
                let frame = frames.try_recv().unwrap();
                assert_eq!(frame["method"], "obj");
                assert_eq!(frame["params"]["seq"], seq);
                let emitted = &frame["params"]["event"];
                assert_eq!(emitted["id"], field(event, "id"));
                assert_eq!(emitted["item"], item);
                assert_eq!(emitted["changes"], changes);
            }
            assert!(frames.try_recv().is_err());
            check_notifications(&before, &after, start, notifications);
            let _ = std::fs::remove_dir_all(&core.paths.dir);
        }
    }

    async fn linked_chain(prune: bool) -> Core {
        let mut core = home().await;
        execute(
            &core,
            "INSERT INTO endpoints (id,handle,kind,harness,created_at,depth) VALUES
             ('ep_keep','keep','agent','cli',9000000000000,0),
             ('ep_stay','stay','agent','cli',9000000000000,0),
             ('ep_free','free','agent','cli',9000000000000,0),
             ('ep_safe','safe','human',NULL,1,0)",
        )
        .await;
        rounds(&mut core, if prune { "ep_review" } else { "ep_safe" }).await;
        rounds(&mut core, "ep_stay").await;
        if !prune {
            rounds(&mut core, "ep_free").await;
        }
        execute(&core, "DELETE FROM deliveries").await;
        execute(&core, "DELETE FROM messages").await;
        // A parent_ep reference protects a row. The mirror keeps a valid key after retirement.
        execute(
            &core,
            "UPDATE endpoints SET parent_addr = 'desk/review', remote = 'lab/middle'
             WHERE id = 'ep_other'",
        )
        .await;
        execute(
            &core,
            "UPDATE endpoints SET parent_addr = 'lab/middle' WHERE id IN ('ep_child','ep_stay')",
        )
        .await;
        if prune {
            // Whichever id runs first reaches both sibling rounds. The root stays eligible.
            execute(
                &core,
                "UPDATE obj_items SET agent = 'ep_child', last_agent = 'ep_other'
                 WHERE id IN (SELECT item FROM obj_reviews WHERE reviewer = 'ep_stay')",
            )
            .await;
        } else {
            execute(
                &core,
                "UPDATE endpoints SET parent_ep = 'ep_keep', tree = 'ep_keep', depth = 1
                 WHERE id = 'ep_review'",
            )
            .await;
            execute(
                &core,
                "UPDATE endpoints SET handle = '_gone_' || id, created_at = CASE id
                 WHEN 'ep_other' THEN 2 ELSE 3 END WHERE id IN ('ep_other','ep_child')",
            )
            .await;
            // These rounds stay open as the handback replaces ep_other in last_agent.
            execute(
                &core,
                "UPDATE obj_items SET agent = 'ep_review', last_agent = 'ep_other'
                 WHERE id IN (SELECT item FROM obj_reviews WHERE reviewer = 'ep_safe')",
            )
            .await;
            // Only the child's own rebind adds the independent reviewer's controller.
            execute(
                &core,
                "UPDATE obj_items SET agent = 'ep_child' WHERE id IN
                 (SELECT item FROM obj_reviews WHERE reviewer = 'ep_free')",
            )
            .await;
        }
        core
    }

    #[tokio::test]
    async fn sweep_rechecks_a_linked_child_after_its_ancestors_release() {
        for prune in [false, true] {
            let mut core = linked_chain(prune).await;
            let human = core.human_id().await.unwrap().unwrap();
            let mut before = history(&core).await;
            let initial = revision(&core).await;
            let (probes, walks) = core.review_work();
            if prune {
                Box::pin(core.prune_handle_bound(now_ms())).await.unwrap();
            } else {
                assert_eq!(Box::pin(core.retire_endpoints(now_ms())).await.unwrap(), 3);
            }
            assert_eq!(core.review_work(), (probes + 1, walks + 1));
            assert_eq!(revision(&core).await, initial + 1);
            for id in ["ep_review", "ep_other", "ep_child"] {
                assert!(core.by_id(id).await.unwrap().is_none());
            }
            for id in ["ep_keep", "ep_stay", "ep_free"] {
                assert!(core.by_id(id).await.unwrap().is_some());
            }
            dismissed(&core, "ep_stay").await;
            dismissed(&core, if prune { "ep_review" } else { "ep_free" }).await;
            let after = history(&core).await;
            let count = if prune { 6 } else { 8 };
            let survivor = (!prune).then_some("ep_safe");
            let (space_id, start) = check_batch_history(&mut before, &after, count, survivor);

            let mut order = Vec::new();
            for round in &before[2] {
                let id = field(round, "item");
                let reviewer = field(round, "reviewer");
                let phase = match reviewer {
                    "ep_safe" => continue,
                    "ep_stay" => 0,
                    _ => 2,
                };
                order.push((phase, id, Some(round)));
            }
            let mut items = before[1].clone();
            for ((original, item), saved) in before[1].iter().zip(&mut items).zip(&after[1]) {
                let Some(agent) = text(original, "agent") else {
                    continue;
                };
                let grandparent = agent == "ep_review";
                if prune || grandparent {
                    assert_eq!(field(original, "last_agent"), "ep_other");
                }
                let version = integer(item, "version").unwrap();
                let updated = integer(saved, "updated_at").unwrap();
                let next = if grandparent {
                    s("ep_keep")
                } else {
                    SqlValue::Null
                };
                item.insert("agent".into(), next);
                item.insert("last_agent".into(), s(agent));
                item.insert("version".into(), SqlValue::Int(version + 1));
                item.insert("updated_at".into(), SqlValue::Int(updated));
                item.insert(
                    "review_contributors".into(),
                    s(&json!(["ep_peer", human]).to_string()),
                );
                let phase = if prune || grandparent { 1 } else { 3 };
                order.push((phase, field(original, "id"), None));
            }
            assert_eq!(items, after[1]);
            order.sort_by_key(|(phase, id, _)| (*phase, *id));
            assert_eq!(order.len(), count as usize);
            let events = &after[5][before[5].len()..];
            assert_eq!(events.len(), order.len());
            let mut notifications = Vec::new();
            let mut mail = 0;
            for (index, ((phase, id, round), event)) in order.into_iter().zip(events).enumerate() {
                let seq = start + index as i64 + 1;
                notifications.push((seq, "ep_peer", "owner"));
                let (kind, summary, changes) = if let Some(round) = round {
                    let reviewer = field(round, "reviewer");
                    if reviewer != "ep_review" {
                        notifications.push((seq, reviewer, "subscribed"));
                        if prune || reviewer == "ep_free" {
                            notifications.push((seq, "ep_child", "agent"));
                        }
                    }
                    let changes = dismissal_changes(round);
                    ("updated", "Independent review dismissed", changes)
                } else if phase == 1 && !prune {
                    notifications.push((seq, "ep_keep", "assigned"));
                    let item = items.iter().find(|r| field(r, "id") == id).unwrap();
                    let number = integer(item, "number").unwrap();
                    check_status(&after[10][mail], &after[11][mail], &human, id, number, seq);
                    mail += 1;
                    let changes = json!({"agent":{"from":"ep_review","to":"ep_keep"}});
                    ("assigned", "handed back to local/keep", changes)
                } else {
                    let changes = json!({"agent":{"from":"ep_child","to":null}});
                    ("assigned", "handed back to no agent", changes)
                };
                check_event(event, &space_id, seq, id, kind, summary, &changes);
            }
            check_notifications(&before, &after, start, notifications);
            assert_eq!(mail, if prune { 0 } else { 2 });
            assert_eq!(after[10].len(), mail);
            assert_eq!(after[11].len(), mail);
            let _ = std::fs::remove_dir_all(&core.paths.dir);
        }
    }

    #[tokio::test]
    async fn both_deletions_capture_the_outgoing_controller_before_the_row_disappears() {
        for handle_bound in [false, true] {
            let mut core = home().await;
            rounds(&mut core, "ep_review").await;
            let item = issue(&core).await;
            let id = item["id"].as_str().unwrap();
            core.store
                .all(
                    "UPDATE obj_items SET owner = 'ep_review' WHERE id = ?",
                    &[s(id)],
                )
                .await
                .unwrap();
            execute(&core, "DELETE FROM deliveries").await;
            execute(&core, "DELETE FROM messages").await;
            execute(
                &core,
                "UPDATE endpoints SET last_seen = 9000000000000 WHERE id != 'ep_review'",
            )
            .await;
            if !handle_bound {
                execute(
                    &core,
                    "UPDATE endpoints SET handle = '_gone_ep_review' WHERE id = 'ep_review'",
                )
                .await;
            }
            let initial = revision(&core).await;
            let before = history(&core).await;
            let now = now_ms();
            execute(
                &core,
                "CREATE TRIGGER reject_delete BEFORE DELETE ON endpoints
                BEGIN SELECT RAISE(ABORT, 'delete failed'); END",
            )
            .await;
            if handle_bound {
                assert!(Box::pin(core.prune_handle_bound(now)).await.is_err());
            } else {
                assert!(Box::pin(core.retire_endpoints(now)).await.is_err());
            }
            assert_eq!(history(&core).await, before);
            assert_eq!(revision(&core).await, initial);
            assert!(core.state.addresses.contains_key("ep_review"));
            execute(&core, "DROP TRIGGER reject_delete").await;
            if handle_bound {
                Box::pin(core.prune_handle_bound(now)).await.unwrap();
            } else {
                assert_eq!(Box::pin(core.retire_endpoints(now)).await.unwrap(), 1);
            }
            assert_eq!(revision(&core).await, initial + 1);
            assert!(core.by_id("ep_review").await.unwrap().is_none());
            assert!(!core.state.addresses.contains_key("ep_review"));
            dismissed(&core, "ep_review").await;
            let rows = core
                .store
                .all(
                    "SELECT owner, review_contributors FROM obj_items WHERE id = ?",
                    &[s(id)],
                )
                .await
                .unwrap();
            assert_eq!(text(&rows[0], "owner"), Some("ep_review"));
            let contributors: Vec<String> =
                serde_json::from_str(text(&rows[0], "review_contributors").unwrap()).unwrap();
            assert!(contributors.contains(&core.human_id().await.unwrap().unwrap()));
            assert!(contributors.iter().any(|id| id == "ep_peer"));
            let _ = std::fs::remove_dir_all(&core.paths.dir);
        }
    }
}
