//! The endpoint table in memory. Temp triggers on the writer connection note the id of every row an insert, update or delete touched;
//! a snapshot drains those ids and re-reads only their rows, so a scope read no longer scans the whole table. A rollback undoes the
//! notes with the writes, so ids drained inside [`crate::store::transaction`] stay due until a snapshot outside one, and are read
//! again only once the store's rollback count ([`Storage::rollbacks`]) moved; a snapshot that fails or is cancelled part way reloads
//! the whole table next time. A raw `SAVEPOINT` must run inside that wrapper. Writes to the
//! groups, memberships and admin grants note a NULL id, and those small tables are read again whole. Snapshots can skip SQL while
//! the write count, rollback count and directory generation hold. Tentative rows also require the open writer.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use tokio::sync::{Mutex, MutexGuard};

use crate::core::Core;
use crate::store::{Row, SqlValue, Storage, StoreResult};
use crate::world::{Derived, Tables, World};

pub type Rows = Arc<HashMap<String, Arc<Row>>>;

/// A derivation keyed by the snapshot epoch, machine mapping and scope tables.
type Kept = ((u64, u64), Tables, Arc<Derived>);

const TRACK: &[&str] = &[
    "CREATE TEMP TABLE IF NOT EXISTS endpoints_touched (id TEXT)",
    "CREATE INDEX IF NOT EXISTS temp.endpoints_touched_id ON endpoints_touched (id)",
    "CREATE TEMP TRIGGER IF NOT EXISTS endpoints_touched_insert AFTER INSERT ON main.endpoints BEGIN INSERT INTO endpoints_touched (id) SELECT NEW.id WHERE NOT EXISTS (SELECT 1 FROM endpoints_touched WHERE id = NEW.id); END",
    "CREATE TEMP TRIGGER IF NOT EXISTS endpoints_touched_update AFTER UPDATE ON main.endpoints BEGIN INSERT INTO endpoints_touched (id) SELECT OLD.id WHERE NOT EXISTS (SELECT 1 FROM endpoints_touched WHERE id = OLD.id); INSERT INTO endpoints_touched (id) SELECT NEW.id WHERE NOT EXISTS (SELECT 1 FROM endpoints_touched WHERE id = NEW.id); END",
    "CREATE TEMP TRIGGER IF NOT EXISTS endpoints_touched_delete AFTER DELETE ON main.endpoints BEGIN INSERT INTO endpoints_touched (id) SELECT OLD.id WHERE NOT EXISTS (SELECT 1 FROM endpoints_touched WHERE id = OLD.id); END",
];

/// how often a refresh that another statement overtook is retried before the whole table is read instead, and as often again before
/// what was read is served
const REFRESH_TRIES: u32 = 4;

/// The other tables a scope reads; a write to any of them notes a NULL id.
const SCOPE_TABLES: &[&str] = &["groups", "group_members", "admins"];

const GROUPS: &str = "SELECT * FROM groups";
const MEMBERS: &str = "SELECT name, endpoint FROM group_members ORDER BY name";
const ADMINS: &str = "SELECT * FROM admins WHERE revoked_at IS NULL ORDER BY granted_at";

/// Columns no scope derivation reads: a change to only these keeps the derived scope.
const VOLATILE: &[&str] = &[
    "surface",
    "model",
    "cwd",
    "parent",
    "status_state",
    "status_note",
    "connections",
    "last_seen",
    "last_received_at",
    "last_received_hop",
    "created_at",
    "session",
    "session_key",
    "tool_reported",
    "hook_reported",
    "report_key",
    "report_session",
    "report_epoch",
    "hook_seen",
    "hook_owned",
    "hook_ended",
    "process",
    "process_key",
    "stop_blocks",
    "title",
    "reset_at",
    "spawned_at",
    "peek",
    "pushes",
    "prompts",
    "briefed",
    "introduced",
    "directive_holds",
    "pending_stop",
    "harness_session",
    "harness_transcript",
    "auth",
    "incarnation",
    "scope_epoch",
    "mirrored_caps",
    "title_auto",
    "title_turn",
    "tldr_turn",
    "named",
    "linked",
    "wake",
    "wakers",
    "waker_left",
    "mirrored_presence",
    "parent_addr",
    "hibernate",
    "wake_ref",
    "hibernated_at",
    "wake_tried",
    "wake_fails",
    "wake_note",
    "wake_eta",
    "wake_declined",
    "declined_message",
    "declined_from",
    "hold_ref",
    "wake_ticket",
    "waking_until",
    "mail_at",
    "mirrored_active",
    "wake_tickets",
    "revive",
    "harness_origin",
    "link_under",
];

/// The groups, memberships and live admin grants a scope reads.
#[derive(Default, PartialEq)]
pub struct ScopeRows {
    pub groups: Vec<Row>,
    pub members: Vec<Row>,
    pub admins: Vec<Row>,
}

#[derive(Default)]
struct Cache {
    loaded: bool,
    rows: Rows,
    scope: Arc<ScopeRows>,
    epoch: u64,
    generation: u64,
    /// Only this writer can reuse tentative rows before settlement.
    writer: Option<usize>,
    /// ids read inside an open transaction: a rollback undoes their writes and their notes alike, so after one they are read again
    unsure: HashSet<String>,
    /// the scope tables were read inside an open transaction
    scope_unsure: bool,
    /// the whole table was read inside an open transaction
    whole_unsure: bool,
    /// the store's rollback count once the last refresh was done
    rollbacks: Option<u64>,
    /// the store's write count once the last refresh was done
    current: Option<u64>,
    /// the process of every row [`hooked`] holds, by id
    hooked: HashMap<String, String>,
}

/// The endpoint rows, current as of the last snapshot, and the scope derived from them.
pub struct Endpoints {
    tracked: bool,
    generation: Arc<AtomicU64>,
    cache: Mutex<Cache>,
    derived: std::sync::Mutex<Option<Kept>>,
    reads: AtomicU64,
}

/// The epoch advances on scope-relevant endpoint changes, directory invalidation or rollback.
pub struct Snapshot {
    pub rows: Rows,
    pub scope: Arc<ScopeRows>,
    pub epoch: u64,
}

impl Core {
    pub(crate) fn obj_cache_epoch(&self) -> Arc<AtomicU64> {
        self.endpoints.generation.clone()
    }
}

impl Endpoints {
    /// installs the change triggers; a store that cannot hold them reads the whole table on every snapshot instead
    pub async fn track(store: &dyn Storage) -> Self {
        let mut statements: Vec<String> = TRACK.iter().map(|s| (*s).to_owned()).collect();
        for table in SCOPE_TABLES {
            for event in ["INSERT", "UPDATE", "DELETE"] {
                statements.push(format!("CREATE TEMP TRIGGER IF NOT EXISTS {table}_touched_{} AFTER {event} ON main.{table} BEGIN INSERT INTO endpoints_touched (id) SELECT NULL WHERE NOT EXISTS (SELECT 1 FROM endpoints_touched WHERE id IS NULL); END", event.to_lowercase()));
            }
        }
        let mut tracked = true;
        for statement in &statements {
            if store.all(statement, &[]).await.is_err() {
                tracked = false;
                break;
            }
        }
        Self {
            tracked,
            generation: Arc::default(),
            cache: Mutex::new(Cache::default()),
            derived: std::sync::Mutex::new(None),
            reads: AtomicU64::new(0),
        }
    }

    /// The world over the rows now; its derivation is reused while no scope input moved. `tables` carries what the store does not hold.
    pub async fn world(&self, store: &dyn Storage, mut tables: Tables) -> StoreResult<World> {
        let Snapshot { rows, scope, epoch } = self.snapshot(store).await?;
        let epoch = (epoch, crate::bridge::others_moved());
        tables.groups.clone_from(&scope.groups);
        tables.members.clone_from(&scope.members);
        tables.admins.clone_from(&scope.admins);
        let world = World::assemble(rows, tables.clone());
        let mut derived = self.derived.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((at, inputs, kept)) = derived.as_ref()
            && *at == epoch
            && *inputs == tables
        {
            return Ok(world.with_derived(kept.clone()));
        }
        let mut world = world;
        world.derive();
        *derived = Some((epoch, tables, world.derived()));
        Ok(world)
    }

    /// a copy of the table as it is now, for a reader over `store`, which holds the same committed state and never writes: its
    /// snapshots run no statement. `None` for a store without the change triggers. Take it outside any transaction.
    pub async fn frozen(
        &self,
        writer: &dyn Storage,
        store: &dyn Storage,
    ) -> StoreResult<Option<Self>> {
        if !self.tracked || crate::store::active_key(writer).is_some() {
            return Ok(None);
        }
        let cache = self.current(writer).await?;
        let derived = self
            .derived
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        Ok(Some(Self {
            tracked: true,
            generation: Arc::default(),
            cache: Mutex::new(Cache {
                loaded: true,
                rows: cache.rows.clone(),
                scope: cache.scope.clone(),
                epoch: cache.epoch,
                generation: 0,
                writer: None,
                unsure: HashSet::new(),
                scope_unsure: false,
                whole_unsure: false,
                rollbacks: store.rollbacks(),
                current: store.writes(),
                hooked: cache.hooked.clone(),
            }),
            derived: std::sync::Mutex::new(derived),
            reads: AtomicU64::new(0),
        }))
    }

    /// one endpoint's row, as [`Self::snapshot`] holds it
    pub async fn row(&self, store: &dyn Storage, id: &str) -> StoreResult<Option<Arc<Row>>> {
        if !self.tracked {
            let rows = store
                .all(
                    "SELECT * FROM endpoints WHERE id = ?",
                    &[SqlValue::Text(id.to_owned())],
                )
                .await?;
            return Ok(rows.into_iter().next().map(Arc::new));
        }
        Ok(self.snapshot(store).await?.rows.get(id).cloned())
    }

    /// gives the cached row of endpoint `id` the `last_seen` a store keeps for it unwritten
    pub async fn seen(&self, id: &str, at: i64) {
        let mut cache = self.cache.lock().await;
        if !cache.loaded {
            return;
        }
        let Some(row) = cache
            .rows
            .get(id)
            .filter(|row| row.get("last_seen") != Some(&SqlValue::Int(at)))
        else {
            return;
        };
        let mut row = Row::clone(row);
        row.insert("last_seen".to_owned(), SqlValue::Int(at));
        Arc::make_mut(&mut cache.rows).insert(id.to_owned(), Arc::new(row));
    }

    pub async fn snapshot(&self, store: &dyn Storage) -> StoreResult<Snapshot> {
        let cache = self.current(store).await?;
        Ok(Snapshot {
            rows: cache.rows.clone(),
            scope: cache.scope.clone(),
            epoch: cache.epoch,
        })
    }

    /// the distinct processes of the agent rows a hook saw that no connection holds, in order; `None` for a store without the change
    /// triggers, which would read the whole table for them
    pub async fn hooked(&self, store: &dyn Storage) -> StoreResult<Option<Vec<String>>> {
        if !self.tracked {
            return Ok(None);
        }
        let cache = self.current(store).await?;
        let processes: std::collections::BTreeSet<&String> = cache.hooked.values().collect();
        Ok(Some(processes.into_iter().cloned().collect()))
    }

    /// how many endpoint rows the snapshots have read from the store so far
    pub fn reads(&self) -> u64 {
        self.reads.load(Ordering::Relaxed)
    }

    fn unchanged(&self, store: &dyn Storage, cache: &Cache) -> bool {
        store.writes() == cache.current
            && store.rollbacks() == cache.rollbacks
            && self.generation.load(Ordering::Acquire) == cache.generation
    }

    async fn current(&self, store: &dyn Storage) -> StoreResult<MutexGuard<'_, Cache>> {
        let mut cache = self.cache.lock().await;
        let writer = crate::store::active_key(store);
        if self.tracked
            && cache.loaded
            && cache.current.is_some()
            && self.unchanged(store, &cache)
            && (cache.writer.is_none() || (writer == cache.writer && cache.rollbacks.is_some()))
        {
            return Ok(cache);
        }
        let mut tries = 0;
        loop {
            self.refresh(store, &mut cache, writer.is_some()).await?;
            cache.writer = writer
                .filter(|_| cache.whole_unsure || cache.scope_unsure || !cache.unsure.is_empty());
            tries += 1;
            if self.unchanged(store, &cache) || tries >= 2 * REFRESH_TRIES {
                return Ok(cache);
            }
            if tries >= REFRESH_TRIES {
                cache.loaded = false;
            }
        }
    }

    /// The note drain may wait for a different writer to roll back. Sample rollbacks after it.
    async fn refresh(&self, store: &dyn Storage, cache: &mut Cache, open: bool) -> StoreResult<()> {
        let generation = self.generation.load(Ordering::Acquire);
        let writes = store.writes();
        cache.current = None;
        let loaded = cache.loaded;
        cache.loaded = false;
        let notes = if self.tracked {
            store
                .all("DELETE FROM endpoints_touched RETURNING id", &[])
                .await?
        } else {
            Vec::new()
        };
        let rollbacks = store.rollbacks();
        let rolled = rollbacks.is_none() || rollbacks != cache.rollbacks;
        let mut moved = generation != cache.generation
            || rollbacks != cache.rollbacks
            || (rollbacks.is_none() && cache.writer.is_some());
        cache.generation = generation;
        cache.rollbacks = rollbacks;
        if !self.tracked || !loaded || (rolled && cache.whole_unsure) {
            let rows = store.all("SELECT * FROM endpoints", &[]).await?;
            self.reads.fetch_add(rows.len() as u64, Ordering::Relaxed);
            cache.rows = Arc::new(
                rows.into_iter()
                    .filter_map(|row| Some((id_of(&row)?, Arc::new(row))))
                    .collect(),
            );
            cache.hooked = cache
                .rows
                .iter()
                .filter_map(|(id, row)| Some((id.clone(), hooked(row)?)))
                .collect();
            cache.scope = Arc::new(scope_rows(store).await?);
            cache.loaded = true;
            cache.whole_unsure = open;
            cache.unsure.clear();
            cache.scope_unsure = false;
            cache.epoch += 1;
            cache.current = writes.map(|writes| writes + u64::from(self.tracked));
            return Ok(());
        }
        let mut touched: HashSet<String> = notes.iter().filter_map(id_of).collect();
        let scoped = (rolled && cache.scope_unsure)
            || notes
                .iter()
                .any(|note| note.get("id") == Some(&SqlValue::Null));
        if rolled {
            touched.extend(cache.unsure.iter().cloned());
        }
        if open {
            cache.unsure.extend(touched.iter().cloned());
            cache.scope_unsure |= scoped;
        } else {
            cache.unsure.clear();
            cache.scope_unsure = false;
            cache.whole_unsure = false;
        }
        if scoped {
            cache.scope = Arc::new(scope_rows(store).await?);
        }
        if !touched.is_empty() {
            let ids: Vec<String> = touched.into_iter().collect();
            let mut fresh = HashMap::new();
            for chunk in ids.chunks(256) {
                let marks = vec!["?"; chunk.len()].join(",");
                let params: Vec<SqlValue> =
                    chunk.iter().map(|id| SqlValue::Text(id.clone())).collect();
                for row in store
                    .all(
                        &format!("SELECT * FROM endpoints WHERE id IN ({marks})"),
                        &params,
                    )
                    .await?
                {
                    self.reads.fetch_add(1, Ordering::Relaxed);
                    if let Some(id) = id_of(&row) {
                        fresh.insert(id, row);
                    }
                }
            }
            let Cache {
                rows, hooked: held, ..
            } = &mut *cache;
            let rows = Arc::make_mut(rows);
            for id in ids {
                match fresh.remove(&id) {
                    Some(row) => {
                        moved |= rows.get(&id).is_none_or(|old| !same_scope(old, &row));
                        match hooked(&row) {
                            Some(process) => held.insert(id.clone(), process),
                            None => held.remove(&id),
                        };
                        rows.insert(id, Arc::new(row));
                    }
                    None => {
                        held.remove(&id);
                        moved |= rows.remove(&id).is_some();
                    }
                }
            }
        }
        if moved {
            cache.epoch += 1;
        }
        cache.loaded = true;
        cache.current = writes.map(|writes| writes + u64::from(self.tracked));
        Ok(())
    }
}

/// the process of an agent row a hook saw that no connection holds: `kind = 'agent' AND connections = 0 AND hook_seen IS NOT NULL AND
/// process IS NOT NULL`
fn hooked(row: &Row) -> Option<String> {
    let process = match row.get("process") {
        Some(SqlValue::Text(process)) => process,
        _ => return None,
    };
    let idle = match row.get("connections") {
        Some(SqlValue::Int(n)) => *n == 0,
        Some(SqlValue::Real(n)) => *n == 0.0,
        _ => false,
    };
    (idle
        && matches!(row.get("kind"), Some(SqlValue::Text(kind)) if kind == "agent")
        && row
            .get("hook_seen")
            .is_some_and(|seen| *seen != SqlValue::Null))
    .then(|| process.clone())
}

async fn scope_rows(store: &dyn Storage) -> StoreResult<ScopeRows> {
    Ok(ScopeRows {
        groups: store.all(GROUPS, &[]).await?,
        members: store.all(MEMBERS, &[]).await?,
        admins: store.all(ADMINS, &[]).await?,
    })
}

fn id_of(row: &Row) -> Option<String> {
    match row.get("id") {
        Some(SqlValue::Text(id)) => Some(id.clone()),
        _ => None,
    }
}

/// whether two versions of a row agree on every column a scope derivation may read
fn same_scope(a: &Row, b: &Row) -> bool {
    a.len() == b.len()
        && a.iter()
            .zip(b.iter())
            .all(|((ka, va), (kb, vb))| ka == kb && (va == vb || VOLATILE.contains(&ka.as_str())))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::claims::{hash, token};
    use crate::core::text;
    use crate::paths::Paths;
    use crate::proto::{Limits, RpcError};
    use crate::store::{Engine, transaction};
    use serde_json::{Value, json};

    pub(crate) async fn fixture() -> Result<Core, RpcError> {
        let dir = std::env::temp_dir().join(format!("scp-cache-{:032x}", rand::random::<u128>()));
        std::fs::create_dir(&dir).expect("temporary directory");
        let paths = Paths::new(dir.clone());
        let store = Engine::Sqlite.open(&paths.database)?;
        let core = Core::new(store, Limits::default(), paths, dir.join("policy.json")).await?;
        seed(&core).await?;
        Ok(core)
    }

    pub(crate) async fn seed(core: &Core) -> Result<(), RpcError> {
        core.store
            .all(
                "INSERT INTO endpoints (id, handle, kind, created_at, depth) VALUES
                 ('parent', 'parent', 'agent', 1, 0), ('worker', 'worker', 'agent', 1, 0),
                 ('admin', 'admin', 'agent', 1, 0)",
                &[],
            )
            .await?;
        core.store
            .all(
                "INSERT INTO groups (name, owner, created_at, id) VALUES ('ops', 'parent', 1, 'g')",
                &[],
            )
            .await?;
        Ok(())
    }

    pub(crate) fn terminal(core: &mut Core) -> crate::state::ConnectionId {
        let conn = core.state.connect();
        core.state
            .bind(conn, None, crate::state::Mode::Human { tty: true });
        conn
    }

    async fn check_placement(core: &Core, grant: &Value, placed: bool) -> Result<(), RpcError> {
        let worker = core.must_endpoint("worker").await?;
        assert_eq!(text(&worker, "parent_ep"), placed.then_some("parent"));
        assert_eq!(core.grant_binds(grant, Some("worker")).await?, placed);
        let world = core.world().await?;
        assert_eq!(world.descendant_of("worker", "parent"), placed);
        assert_eq!(world.is_member("ops", "worker"), placed);
        let groups = world.groups_of("worker");
        assert_eq!(groups.iter().any(|name| name == "ops"), placed);
        assert_eq!(world.admin_rows("admin").count(), usize::from(placed));
        assert_eq!(world.authority("admin", "worker"), placed);
        Ok(())
    }

    #[tokio::test]
    async fn grant_scope_and_membership_follow_savepoint_rollback() -> Result<(), RpcError> {
        let mut core = fixture().await?;
        let conn = terminal(&mut core);
        let store = core.store.clone();
        let raw = token("krt");
        let grant = store
            .all(
                "INSERT INTO grants (token_hash, issuer, under, groups, created_at, expires_at)
                 VALUES (?, 'parent', 'parent', ?, 1, ?) RETURNING *",
                &[
                    SqlValue::Text(hash(&raw)),
                    SqlValue::Text(json!([{"name":"ops", "id":"g"}]).to_string()),
                    SqlValue::Int(i64::MAX),
                ],
            )
            .await?
            .pop()
            .expect("grant");
        let raw = Value::String(raw);
        let generation = core.obj_cache_epoch();
        check_placement(&core, &raw, false).await?;
        let tx = core.obj_directory();
        tx.run(async {
            store
                .all(
                    "UPDATE endpoints SET title = 'outer' WHERE id = 'worker'",
                    &[],
                )
                .await?;
            let worker = core.must_endpoint("worker").await?;
            let parent = core.must_endpoint("parent").await?;
            let before = generation.load(Ordering::Acquire);
            let result = tx
                .run(async {
                    core.spend(&grant, "worker", None).await?;
                    core.place_scope(&worker, Some(&parent), Some(&grant), 1, &json!({}))
                        .await?;
                    let params = json!({"action":"grant", "group":"ops", "subject":"admin"});
                    core.admin(conn, params.as_object().unwrap()).await?;
                    assert_eq!(generation.load(Ordering::Acquire), before + 3);
                    check_placement(&core, &raw, true).await?;
                    Err::<(), _>(RpcError::internal())
                })
                .await;
            assert_eq!(result.unwrap_err().message, "internal error");
            assert_eq!(generation.load(Ordering::Acquire), before + 4);
            check_placement(&core, &raw, false).await?;
            let worker = core.must_endpoint("worker").await?;
            assert_eq!(text(&worker, "title"), Some("outer"));
            Ok::<(), RpcError>(())
        })
        .await?;
        check_placement(&core, &raw, false).await?;
        let worker = core.must_endpoint("worker").await?;
        assert_eq!(text(&worker, "title"), Some("outer"));
        let _ = std::fs::remove_dir_all(&core.paths.dir);
        Ok(())
    }

    #[tokio::test]
    async fn generation_invalidates_warm_caches_but_not_a_frozen_reader() -> Result<(), RpcError> {
        let core = fixture().await?;
        let before = core.world().await?.derived();
        let frozen = core.replica(0).await?.expect("pinned reader");
        let writes = core.store.writes();
        core.obj_cache_epoch().fetch_add(1, Ordering::SeqCst);
        let after = core.world().await?.derived();
        assert_ne!(core.store.writes(), writes);
        assert!(!Arc::ptr_eq(&before, &after));
        assert!(Arc::ptr_eq(&after, &core.world().await?.derived()));
        assert!(Arc::ptr_eq(&before, &frozen.world().await?.derived()));
        let _ = std::fs::remove_dir_all(&core.paths.dir);
        Ok(())
    }

    #[tokio::test]
    async fn rollback_discards_a_derivation_even_with_equal_scope_inputs() -> Result<(), RpcError> {
        let core = fixture().await?;
        let store = &core.store;
        core.world().await?;
        transaction(store.clone(), async {
            store.all("SAVEPOINT title", &[]).await?;
            store
                .all(
                    "UPDATE endpoints SET title = 'draft' WHERE id = 'worker'",
                    &[],
                )
                .await?;
            let staged = core.world().await?;
            let worker = staged.row("worker").expect("staged worker");
            assert_eq!(text(worker, "title"), Some("draft"));
            store.all("ROLLBACK TO title", &[]).await?;
            store.all("RELEASE title", &[]).await?;
            // Isolate rollback evidence from the usual write count change.
            core.endpoints.cache.lock().await.current = store.writes();
            let restored = core.world().await?;
            let worker = restored.row("worker").expect("restored worker");
            assert_eq!(text(worker, "title"), None);
            assert!(!Arc::ptr_eq(&staged.derived(), &restored.derived()));
            Ok::<(), RpcError>(())
        })
        .await?;
        let _ = std::fs::remove_dir_all(&core.paths.dir);
        Ok(())
    }

    #[tokio::test]
    async fn only_the_same_writer_can_reuse_tentative_rows() -> Result<(), RpcError> {
        let core = fixture().await?;
        let store = &core.store;
        for title in ["first", "second"] {
            transaction(store.clone(), async {
                store
                    .all(
                        "UPDATE endpoints SET title = ? WHERE id = 'worker'",
                        &[SqlValue::Text(title.into())],
                    )
                    .await?;
                if title == "second" {
                    // Leave the writer key as the only changed input.
                    core.endpoints.cache.lock().await.current = store.writes();
                }
                let row = core.must_endpoint("worker").await?;
                assert_eq!(text(&row, "title"), Some(title));
                let writes = store.writes();
                core.must_endpoint("worker").await?;
                assert_eq!(store.writes(), writes);
                Ok::<(), RpcError>(())
            })
            .await?;
        }
        let _ = std::fs::remove_dir_all(&core.paths.dir);
        Ok(())
    }

    #[tokio::test]
    async fn repeated_grant_join_keeps_membership_and_generation() -> Result<(), RpcError> {
        let core = fixture().await?;
        let grant = Row::from([
            ("issuer".into(), SqlValue::Text("parent".into())),
            (
                "groups".into(),
                SqlValue::Text(json!([{"name":"ops", "id":"g"}]).to_string()),
            ),
        ]);
        let tx = core.obj_directory();
        let generation = core.obj_cache_epoch();
        let at = generation.load(Ordering::Acquire);
        tx.run(core.join_grant(&grant, "worker")).await?;
        let before = core.world().await?;
        assert!(before.is_member("ops", "worker"));
        assert_eq!(generation.load(Ordering::Acquire), at + 1);
        tx.run(core.join_grant(&grant, "worker")).await?;
        let after = core.world().await?;
        assert_eq!(after.groups_of("worker"), ["ops"]);
        assert_eq!(generation.load(Ordering::Acquire), at + 1);
        assert!(Arc::ptr_eq(&before.derived(), &after.derived()));
        let _ = std::fs::remove_dir_all(&core.paths.dir);
        Ok(())
    }
}
