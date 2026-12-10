//! The mirror interface is implementable against `ObjectivesClient`: an in-memory tracker, the engine behind the client.
mod support;

use async_trait::async_trait;
use scp_core::protocol::{ErrorCode, RelayError};
use scp_objectives::{
    ObjMirror, ObjMirrorChange, ObjMirrorConflict, ObjMirrorConflictField, ObjMirrorKind,
    ObjMirrorMapped, ObjMirrorPull, ObjMirrorPushed, ObjMirrorResolution, ObjTransport,
    ObjectivesClient,
    client::{
        EventsQuery, ObjFilterInput, ObjItemCreate, ObjItemFields, ObjItemsQuery, SpaceCreate,
    },
    engine::Objectives,
    types::{ObjCaller, ObjEvent, ObjEventType, ObjExternal, ObjItemView, ObjKind},
};
use serde_json::{Map, Value, json};
use std::{
    collections::BTreeMap,
    future::Future,
    pin::Pin,
    sync::{Arc, Mutex},
};
use support::{World, human};

struct Engine {
    world: World,
    caller: ObjCaller,
}

#[async_trait]
impl ObjTransport for Engine {
    async fn call(&self, method: &str, params: Map<String, Value>) -> Result<Value, RelayError> {
        self.world.advance(1000);
        Objectives::call(&self.world.obj, &self.caller, method, Value::Object(params)).await
    }
}

type Client = Arc<ObjectivesClient<Engine>>;

async fn client() -> Client {
    let c = Arc::new(ObjectivesClient::new(Engine {
        world: World::new().await,
        caller: human(),
    }));
    c.space_create(&SpaceCreate::new("scp", "SCP"))
        .await
        .unwrap();
    c
}

/// An external tracker's issue: a title, a done flag, and a version that grows with each change.
#[derive(Clone, Debug, PartialEq)]
struct MemIssue {
    id: String,
    title: String,
    done: bool,
    version: u64,
}

/// `synced_version` holds the SCP and external versions of the last sync, as `<scp>:<external>`.
fn synced(scp: u64, ext: u64) -> String {
    format!("{scp}:{ext}")
}

fn parse_synced(v: Option<&str>) -> (u64, u64) {
    let (a, b) = v.and_then(|v| v.split_once(':')).unwrap_or(("0", "0"));
    (a.parse().unwrap_or(0), b.parse().unwrap_or(0))
}

fn entry(id: &str, version: String) -> ObjExternal {
    ObjExternal {
        id: id.into(),
        url: None,
        synced_version: Some(version),
        synced_at: None,
    }
}

type Meanwhile = Box<dyn Fn() -> Pin<Box<dyn Future<Output = ()> + Send>> + Send + Sync>;

#[derive(Default)]
struct Mem {
    issues: BTreeMap<String, MemIssue>,
    log: Vec<String>,
    conflicts: Vec<ObjMirrorConflict<MemIssue>>,
    if_versions: Vec<u64>,
}

struct MemoryMirror {
    client: Client,
    mem: Mutex<Mem>,
    meanwhile: Mutex<Option<Meanwhile>>,
}

impl MemoryMirror {
    fn new(client: Client) -> Self {
        Self {
            client,
            mem: Mutex::new(Mem::default()),
            meanwhile: Mutex::new(None),
        }
    }

    fn write(&self, id: &str, title: &str, done: bool) {
        let mut m = self.mem.lock().unwrap();
        let version = m.issues.get(id).map_or(0, |i| i.version) + 1;
        m.issues.insert(
            id.into(),
            MemIssue {
                id: id.into(),
                title: title.into(),
                done,
                version,
            },
        );
        m.log.push(id.into());
    }

    async fn find(&self, id: &str) -> Option<ObjItemView> {
        let query = ObjItemsQuery {
            space: Some("scp".into()),
            filter: Some(Some(ObjFilterInput::Text(format!("ext:mem:{id}")))),
            ..Default::default()
        };
        self.client
            .items(&query)
            .await
            .unwrap()
            .items
            .into_iter()
            .next()
    }

    fn external_set(&self, id: &str, version: String) -> BTreeMap<String, Option<ObjExternal>> {
        BTreeMap::from([("mem".to_owned(), Some(entry(id, version)))])
    }

    /// One pass in: creates or updates the linked items, sending a field both sides changed to `resolve`.
    async fn sync_in(&self, since: Option<&str>) -> Option<String> {
        let pull = self.pull(since).await.unwrap();
        for change in &pull.changes {
            let fields = self.map_in(change).fields;
            let title = fields["title"].as_str().unwrap().to_owned();
            let state = fields["state"].as_str().unwrap().to_owned();
            let ext: u64 = change
                .external
                .synced_version
                .as_deref()
                .unwrap()
                .parse()
                .unwrap();
            let Some(found) = self.find(&change.external.id).await else {
                let mut create = ObjItemCreate::new(ObjKind::Issue, title);
                create.space = Some("scp".into());
                create.fields.state = Some(state);
                create.fields.external =
                    Some(self.external_set(&change.external.id, synced(1, ext)));
                self.client.create(&create).await.unwrap();
                continue;
            };
            let (scp_at, ext_at) = parse_synced(
                found
                    .external
                    .get("mem")
                    .and_then(|e| e.synced_version.as_deref()),
            );
            let mut set = ObjItemFields {
                title: Some(title.clone()),
                state: Some(state.clone()),
                ..Default::default()
            };
            if found.version > scp_at && ext > ext_at {
                let mut fields = Vec::new();
                if found.title != title {
                    fields.push(ObjMirrorConflictField {
                        field: "title".into(),
                        scp: json!(found.title),
                        external: json!(title),
                    });
                }
                if found.state.as_deref() != Some(state.as_str()) {
                    fields.push(ObjMirrorConflictField {
                        field: "state".into(),
                        scp: json!(found.state),
                        external: json!(state),
                    });
                }
                if !fields.is_empty() {
                    let conflict = ObjMirrorConflict {
                        system: "mem".into(),
                        item: found.clone(),
                        change: change.clone(),
                        fields,
                    };
                    set = match self.resolve(&conflict).await.unwrap() {
                        ObjMirrorResolution::Set { set } => {
                            serde_json::from_value(Value::Object(set)).unwrap()
                        }
                        ObjMirrorResolution::Take { take } if take.as_str() == "scp" => {
                            ObjItemFields::default()
                        }
                        ObjMirrorResolution::Take { .. } => set,
                    };
                }
            }
            set.external =
                Some(self.external_set(&change.external.id, synced(found.version + 1, ext)));
            self.client
                .update(&found.id, &set, Some(found.version), None)
                .await
                .unwrap();
        }
        pull.cursor
    }
}

#[async_trait]
impl ObjMirror for MemoryMirror {
    type Ext = MemIssue;

    fn system(&self) -> &str {
        "mem"
    }

    async fn pull(&self, since: Option<&str>) -> Result<ObjMirrorPull<MemIssue>, RelayError> {
        let m = self.mem.lock().unwrap();
        let after: usize = since.map_or(0, |s| s.parse().unwrap());
        let mut seen = Vec::<String>::new();
        for id in m.log[after..].iter().rev() {
            if !seen.contains(id) {
                seen.push(id.clone());
            }
        }
        let changes = seen
            .iter()
            .rev()
            .map(|id| {
                let issue = m.issues[id].clone();
                ObjMirrorChange {
                    kind: ObjMirrorKind::Item,
                    external: entry(&issue.id, issue.version.to_string()),
                    data: issue,
                    removed: false,
                }
            })
            .collect();
        Ok(ObjMirrorPull {
            changes,
            cursor: Some(m.log.len().to_string()),
        })
    }

    fn map_in(&self, change: &ObjMirrorChange<MemIssue>) -> ObjMirrorMapped {
        let mut fields = Map::new();
        fields.insert("title".into(), change.data.title.clone().into());
        fields.insert(
            "state".into(),
            if change.data.done { "done" } else { "todo" }.into(),
        );
        ObjMirrorMapped {
            kind: ObjMirrorKind::Item,
            fields,
        }
    }

    fn map_out(&self, item: &ObjItemView) -> MemIssue {
        MemIssue {
            id: item
                .external
                .get("mem")
                .map_or_else(|| format!("MEM-{}", item.number), |e| e.id.clone()),
            title: item.title.clone(),
            done: item.state_category.as_str() == "completed",
            version: 0,
        }
    }

    async fn resolve(
        &self,
        conflict: &ObjMirrorConflict<MemIssue>,
    ) -> Result<ObjMirrorResolution, RelayError> {
        self.mem.lock().unwrap().conflicts.push(conflict.clone());
        let mut set = Map::new();
        set.insert(
            "title".into(),
            format!("{} / {}", conflict.item.title, conflict.change.data.title).into(),
        );
        Ok(ObjMirrorResolution::Set { set })
    }

    async fn push(&self, event: &ObjEvent) -> Result<Option<ObjMirrorPushed>, RelayError> {
        let Some(item) = event
            .item
            .as_deref()
            .filter(|_| event.kind != ObjEventType::External)
        else {
            return Ok(None);
        };
        let item = self.client.get(item, &[]).await?.item;
        let out = self.map_out(&item);
        let meanwhile = self.meanwhile.lock().unwrap().take();
        if let Some(f) = meanwhile {
            f().await;
        }
        self.write(&out.id, &out.title, out.done);
        let version = self.mem.lock().unwrap().issues[&out.id].version;
        let external = entry(&out.id, synced(item.version + 1, version));
        self.mem.lock().unwrap().if_versions.push(item.version);
        let set = ObjItemFields {
            external: Some(BTreeMap::from([("mem".to_owned(), Some(external.clone()))])),
            ..Default::default()
        };
        self.client
            .update(&item.id, &set, Some(item.version), None)
            .await?;
        Ok(Some(ObjMirrorPushed {
            kind: ObjMirrorKind::Item,
            target: item.id,
            external,
            version: Some(item.version),
        }))
    }
}

async fn item_events(c: &Client, item: &str) -> Vec<ObjEvent> {
    c.events(
        "scp",
        &EventsQuery {
            item: Some(item.into()),
            ..Default::default()
        },
    )
    .await
    .unwrap()
    .events
}

#[tokio::test]
async fn a_mirror_implements_the_interface_against_the_client_and_push_writes_back_with_if_version()
{
    let c = client().await;
    let mirror = MemoryMirror::new(c.clone());
    mirror.write("MEM-7", "from outside", false);
    let cursor = mirror.sync_in(None).await;
    let made = mirror.find("MEM-7").await.expect("linked item");
    assert_eq!(made.title, "from outside");
    assert_eq!(made.state.as_deref(), Some("todo"));
    assert_eq!(made.external["mem"], entry("MEM-7", "1:1".into()));
    assert_eq!(mirror.sync_in(cursor.as_deref()).await, cursor);

    let mut create = ObjItemCreate::new(ObjKind::Issue, "from SCP");
    create.space = Some("scp".into());
    create.fields.state = Some("todo".into());
    let local = c.create(&create).await.unwrap();
    let created = item_events(&c, &local.id)
        .await
        .into_iter()
        .find(|e| e.kind == ObjEventType::Created)
        .unwrap();
    let pushed = mirror.push(&created).await.unwrap().unwrap();
    assert_eq!(pushed.target, local.id);
    assert_eq!(pushed.external.id, "MEM-2");
    assert_eq!(pushed.version, Some(local.version));
    assert_eq!(mirror.mem.lock().unwrap().if_versions, vec![local.version]);
    assert_eq!(mirror.mem.lock().unwrap().issues["MEM-2"].title, "from SCP");
    let linked = c.get(&local.id, &[]).await.unwrap().item;
    assert_eq!(
        linked.external["mem"],
        entry("MEM-2", synced(local.version + 1, 1))
    );
    assert_eq!(linked.version, local.version + 1);
    let last = item_events(&c, &local.id).await.pop().unwrap();
    assert_eq!(last.kind, ObjEventType::External);
    assert_eq!(mirror.push(&last).await.unwrap(), None);

    let again = c.clone();
    let id = local.id.clone();
    *mirror.meanwhile.lock().unwrap() = Some(Box::new(move || {
        let (c, id) = (again.clone(), id.clone());
        Box::pin(async move {
            let set = ObjItemFields {
                title: Some("changed meanwhile".into()),
                ..Default::default()
            };
            c.update(&id, &set, None, None).await.unwrap();
        })
    }));
    let refused = mirror.push(&created).await.unwrap_err();
    assert_eq!(refused.code, ErrorCode::Conflict);
    assert_eq!(
        mirror.mem.lock().unwrap().if_versions.last(),
        Some(&linked.version)
    );
}

#[tokio::test]
async fn a_field_both_sides_changed_reaches_resolve_and_its_answer_is_written_with_if_version() {
    let c = client().await;
    let mirror = MemoryMirror::new(c.clone());
    mirror.write("MEM-1", "shared", false);
    let cursor = mirror.sync_in(None).await;
    let item = mirror.find("MEM-1").await.unwrap();
    let ours = ObjItemFields {
        title: Some("ours".into()),
        ..Default::default()
    };
    c.update(&item.id, &ours, None, None).await.unwrap();
    mirror.write("MEM-1", "theirs", false);
    mirror.sync_in(cursor.as_deref()).await;
    let conflicts = mirror.mem.lock().unwrap().conflicts.clone();
    assert_eq!(conflicts.len(), 1);
    assert_eq!(
        conflicts[0].fields,
        vec![ObjMirrorConflictField {
            field: "title".into(),
            scp: json!("ours"),
            external: json!("theirs"),
        }]
    );
    let after = c.get(&item.id, &[]).await.unwrap().item;
    assert_eq!(after.title, "ours / theirs");
    assert_eq!(
        parse_synced(after.external["mem"].synced_version.as_deref()),
        (after.version, 2)
    );
}
