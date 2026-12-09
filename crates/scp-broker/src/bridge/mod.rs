//! The broker's link to a hub: other machines' endpoints as rows, sends forwarded to them, their deliveries injected here.

pub mod across;
pub mod config;
pub mod link;
pub mod outbox;
pub mod route;
pub mod rows;

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{Arc, OnceLock, RwLock};

use regex::Regex;
use scp_core::protocol::ErrorCode;
use serde_json::{Map, Value, json};
use tokio::sync::Notify;

use crate::core::{Core, SharedCore};
use crate::proto::RpcError;
use crate::state::{ConnectionId, Mode};

pub use config::{BridgeConfig, daemon_bridge, startup_bridge};
pub use link::{Bridge, relay_socket_url};

/// what this broker knows of the hub's account: its machine name, the account handle and the hub's endpoint rows seen in memory
#[derive(Default)]
pub struct Federation {
    pub machine: Option<String>,
    pub account: Option<String>,
    pub aliases: HashSet<String>,
    pub bridge: Option<Arc<Bridge>>,
    pub observed: HashMap<String, i64>,
    pub env: BTreeMap<String, String>,
    pub restart: Arc<Notify>,
    /// the outbox table exists
    pub outbox_ready: bool,
}

/// hub work a request leaves for after the core is released: an answer from the hub is never awaited holding the core
pub enum HubJob {
    Mirror {
        bridge: Arc<Bridge>,
        views: Vec<Value>,
        kick: Vec<String>,
    },
    MachineWake {
        bridge: Arc<Bridge>,
        params: Value,
    },
    Topic {
        bridge: Arc<Bridge>,
        request: Value,
        then: TopicAnswer,
    },
}

/// what becomes of the hub's answer to a method on a global topic
pub enum TopicAnswer {
    Plain,
    /// listed after these local topics, which answer alone while the hub is unavailable
    Listed(Vec<Value>),
    /// the publish is kept under the hub's id, so a reply to it is known
    Published {
        from: String,
        params: Map<String, Value>,
    },
}

impl HubJob {
    pub async fn finish(self, core: &SharedCore, mut result: Value) -> Result<Value, RpcError> {
        match self {
            HubJob::Mirror {
                bridge,
                views,
                kick,
            } => {
                result["mirrored"] = json!(bridge.push_mirror(views).await);
                let core = core.lock().await;
                for id in &kick {
                    core.wakers.kick(id);
                }
                Ok(result)
            }
            HubJob::MachineWake { bridge, params } => bridge.machine_wake(params).await,
            HubJob::Topic {
                bridge,
                request,
                then,
            } => match (topic_call(core, &bridge, request, &then).await, then) {
                (Ok(answer), TopicAnswer::Plain) => Ok(answer),
                (Ok(answer), TopicAnswer::Listed(mut topics)) => {
                    topics.extend(answer["topics"].as_array().into_iter().flatten().cloned());
                    Ok(json!({"topics": topics}))
                }
                (Ok(answer), TopicAnswer::Published { from, params }) => {
                    core.lock()
                        .await
                        .record_publish(&from, &params, &answer)
                        .await?;
                    Ok(answer)
                }
                (Err(error), TopicAnswer::Listed(topics))
                    if route::refusal_code(&error) == Some(ErrorCode::Unavailable) =>
                {
                    Ok(json!({"topics": topics}))
                }
                (Err(error), _) => Err(error),
            },
        }
    }
}

/// a topic call once the outbox is sent; a publish takes the hop its sender's mail gives it then
async fn topic_call(
    core: &SharedCore,
    bridge: &Bridge,
    mut request: Value,
    then: &TopicAnswer,
) -> Result<Value, RpcError> {
    bridge.outbox_flushed().await?;
    if let TopicAnswer::Published { from, .. } = then {
        request["hop_floor"] = json!(core.lock().await.causal_hop(from).await?);
    }
    bridge.topic_forward(request).await
}

struct Others {
    account: String,
    machines: HashSet<String>,
}

static OTHERS: RwLock<Option<Others>> = RwLock::new(None);
static OTHERS_MOVED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// moves whenever another member's machines change, and with them the addresses [`remote_address`] renders
pub fn others_moved() -> u64 {
    OTHERS_MOVED.load(std::sync::atomic::Ordering::SeqCst)
}

/// the account handle every machine of the account renders under, `<account>/<machine>/<handle>`, and the machines another member bound
pub fn set_others(account: &str, machines: impl IntoIterator<Item = String>) {
    if let Ok(mut others) = OTHERS.write() {
        *others = Some(Others {
            account: account.to_owned(),
            machines: machines.into_iter().collect(),
        });
        OTHERS_MOVED.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }
}

pub fn set_other(machine: &str, other: bool) {
    if let Ok(mut guard) = OTHERS.write()
        && let Some(others) = guard.as_mut()
    {
        if other {
            others.machines.insert(machine.to_owned());
        } else {
            others.machines.remove(machine);
        }
        OTHERS_MOVED.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }
}

/// the account handle the hub reported, None before the first hello
pub fn account() -> Option<String> {
    OTHERS
        .read()
        .ok()
        .and_then(|guard| guard.as_ref().map(|others| others.account.clone()))
}

/// whether `<machine>/<handle>` of this account is on a machine another member bound
pub fn other_member(remote: &str) -> bool {
    let machine = machine_part(remote);
    OTHERS.read().ok().is_some_and(|guard| {
        guard
            .as_ref()
            .is_some_and(|others| others.machines.contains(machine))
    })
}

/// whether a row is this host's own or on one of this member's own other machines
pub fn own_member_row(row: &crate::store::Row) -> bool {
    crate::core::text(row, "remote")
        .is_none_or(|remote| !is_foreign(remote) && !other_member(remote))
}

/// how this host renders `<machine>/<handle>` of its own account (`me/<machine>/<handle>` until the hub names the account), or the address of another account's stand-in
pub fn remote_address(remote: &str) -> String {
    if let Some(foreign) = remote.strip_prefix('@') {
        return foreign.to_owned();
    }
    let user = account().unwrap_or_else(|| "me".into());
    format!("{user}/{remote}")
}

pub fn machine_part(remote: &str) -> &str {
    remote
        .split_once('/')
        .map_or(remote, |(machine, _)| machine)
}

pub fn handle_part(remote: &str) -> &str {
    remote.split_once('/').map_or("", |(_, handle)| handle)
}

pub fn is_foreign(remote: &str) -> bool {
    remote.starts_with('@')
}

pub fn valid_machine(name: &str) -> bool {
    static PATTERN: OnceLock<Regex> = OnceLock::new();
    name != "me"
        && PATTERN
            .get_or_init(|| Regex::new(r"^[a-z0-9][a-z0-9-]{0,31}$").expect("constant pattern"))
            .is_match(name)
}

pub fn valid_account(name: &str) -> bool {
    static PATTERN: OnceLock<Regex> = OnceLock::new();
    PATTERN
        .get_or_init(|| Regex::new(r"^[a-z0-9][a-z0-9-]{0,63}$").expect("constant pattern"))
        .is_match(name)
}

/// `<machine>/<handle>` as the hub keys an endpoint, the handle empty for a machine's human
pub fn valid_remote(key: &str) -> bool {
    static PATTERN: OnceLock<Regex> = OnceLock::new();
    PATTERN
        .get_or_init(|| {
            Regex::new(r"^[a-z0-9][a-z0-9._-]{0,63}/([a-z0-9][a-z0-9._-]{0,62})?$")
                .expect("constant pattern")
        })
        .is_match(key)
}

/// a delivery the broker made on its own machine, by local endpoint ids
#[derive(Clone, Debug)]
pub struct LocalDelivery {
    pub id: String,
    pub thread: String,
    pub kind: String,
    pub from: String,
    pub to: Vec<String>,
    pub at: i64,
}

impl Core {
    /// whether a row is this machine's own, not another machine's mirrored or proxied one
    pub fn is_local_row(row: &crate::store::Row) -> bool {
        crate::core::text(row, "remote").is_none()
    }

    pub fn bridge(&self) -> Option<Arc<Bridge>> {
        self.federation.bridge.clone()
    }

    /// a local endpoint was claimed, let go or changed its presence, status or wake: mirrored as a delta
    pub(crate) fn bridge_changed(&self, endpoint: &str) {
        if let Some(bridge) = &self.federation.bridge {
            bridge.changed(endpoint);
        }
    }

    /// rules, caps, groups or a title changed: every mirrored endpoint is sent again
    pub fn bridge_resync(&self) {
        if let Some(bridge) = &self.federation.bridge {
            bridge.resync();
        }
    }

    /// a local endpoint took another handle: the hub renames its mirror in place
    pub fn bridge_renamed(&self, endpoint: &str, was: &str) {
        if let Some(bridge) = &self.federation.bridge {
            bridge.renamed(endpoint, was);
        }
    }

    /// a local endpoint's activity, posted to the hub
    pub fn bridge_activity(&self, endpoint: &str, row: &Value) {
        if let Some(bridge) = &self.federation.bridge {
            bridge.activity(endpoint, row);
        }
    }

    /// a delivery between endpoints of this machine, reported to the hub in the next batch
    pub fn bridge_local(&self, event: LocalDelivery) {
        if let Some(bridge) = &self.federation.bridge {
            bridge.local(event);
        }
    }

    /// links the bridge again with the credential on disk; a configuration this broker cannot take without a restart stops it
    pub fn bridge_relink(&mut self) -> Value {
        let config = daemon_bridge(&self.federation.env, |line| eprintln!("{line}"));
        let bridge = self.federation.bridge.clone();
        match (config, bridge) {
            (None, None) => json!({"enabled": false}),
            (None, Some(bridge)) => {
                bridge.relink();
                bridge.status()
            }
            (Some(config), Some(bridge))
                if config.url == bridge.config.url && config.machine == bridge.config.machine =>
            {
                bridge.relink();
                bridge.status()
            }
            _ => {
                self.federation.restart.notify_one();
                json!({"enabled": false, "restarting": true})
            }
        }
    }

    /// sets or clears the URL the hub calls to wake this machine; only the human sets it
    pub async fn machine_wake(
        &mut self,
        conn: ConnectionId,
        params: &Map<String, Value>,
    ) -> Result<Value, RpcError> {
        if !matches!(self.connection(conn)?.mode, Mode::Human { .. }) {
            return Err(RpcError::new(
                ErrorCode::Unauthorized,
                "only the human sets this machine's waker",
            ));
        }
        let Some(bridge) = self.bridge() else {
            return Err(RpcError::new(
                ErrorCode::Unavailable,
                "this broker has no hub link: the machine waker lives on the hub",
            ));
        };
        let url = params.get("url").cloned().unwrap_or(Value::Null);
        if !url.is_null() && !url.is_string() {
            return Err(RpcError::invalid_params(
                "url is an https URL, or null to clear it",
            ));
        }
        let mut sent = json!({"url": url});
        match params.get("secret") {
            None => {}
            Some(Value::String(secret)) => sent["secret"] = json!(secret),
            Some(_) => return Err(RpcError::invalid_params("secret is a string")),
        }
        self.hub_job = Some(HubJob::MachineWake {
            bridge,
            params: sent,
        });
        Ok(Value::Null)
    }

    /// mirrors these endpoints once the core is released, then kicks their wakers; false and kicked now when nothing is to mirror
    pub(crate) async fn bridge_mirror(&mut self, ids: Vec<String>) -> bool {
        let views = match self.federation.bridge.clone() {
            Some(bridge) => Some((bridge.mirror_views(self, ids.clone()).await, bridge)),
            None => None,
        };
        let Some((views, bridge)) = views.filter(|(views, _)| !views.is_empty()) else {
            for id in &ids {
                self.wakers.kick(id);
            }
            return false;
        };
        self.hub_job = Some(HubJob::Mirror {
            bridge,
            views,
            kick: ids,
        });
        false
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;
    use crate::paths::Paths;
    use crate::proto::Limits;
    use crate::store::sqlite::SqliteStore;

    async fn core(dir: &std::path::Path) -> Core {
        let paths = Paths::new(dir.join("broker"));
        std::fs::create_dir_all(&paths.dir).unwrap();
        let mut core = Core::new(
            Arc::new(SqliteStore::open(&paths.database).unwrap()),
            Limits::default(),
            paths,
            dir.join("policy.json"),
        )
        .await
        .unwrap();
        core.federation.env = BTreeMap::from([
            ("XDG_CONFIG_HOME".into(), dir.display().to_string()),
            ("SCP_RELAY".into(), "http://localhost:7".into()),
            ("SCP_TOKEN".into(), "t".into()),
        ]);
        core
    }

    fn cloud(dir: &std::path::Path, machine: Option<&str>) {
        let path = dir.join("scp/cloud.json");
        match machine {
            Some(machine) => std::fs::write(
                path,
                json!({"bridge": true, "machine": machine}).to_string(),
            )
            .unwrap(),
            None => std::fs::remove_file(path).unwrap(),
        }
    }

    async fn restarts(core: &Core) -> bool {
        tokio::time::timeout(
            Duration::from_millis(10),
            core.federation.restart.notified(),
        )
        .await
        .is_ok()
    }

    #[tokio::test]
    async fn relink_keeps_the_link_in_place_unless_the_config_names_another_hub_or_machine() {
        let dir = std::env::temp_dir().join(format!("scp-relink-{:032x}", rand::random::<u128>()));
        std::fs::create_dir_all(dir.join("scp")).unwrap();
        let mut local = core(&dir).await;
        assert_eq!(local.bridge_relink(), json!({"enabled": false}));
        assert!(!restarts(&local).await);
        cloud(&dir, Some("desk"));
        assert_eq!(
            local.bridge_relink(),
            json!({"enabled": false, "restarting": true})
        );
        assert!(restarts(&local).await);

        let mut linked = core(&dir).await;
        let config = daemon_bridge(&linked.federation.env, |_| {}).unwrap();
        Bridge::attach(config, &mut linked);
        let status = linked.bridge_relink();
        assert_eq!(
            (&status["enabled"], &status["machine"], &status["url"]),
            (&json!(true), &json!("desk"), &json!("http://localhost:7"))
        );
        assert!(!restarts(&linked).await);
        cloud(&dir, None);
        assert_eq!(linked.bridge_relink()["enabled"], true);
        assert!(!restarts(&linked).await);
        cloud(&dir, Some("box"));
        assert_eq!(
            linked.bridge_relink(),
            json!({"enabled": false, "restarting": true})
        );
        assert!(restarts(&linked).await);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[tokio::test]
    async fn status_has_the_typescript_bridges_fields() {
        let keys = |v: &Value| v.as_object().unwrap().keys().cloned().collect::<Vec<_>>();
        let status = json!({"enabled": true, "machine": "m", "account": null, "url": "u", "connected": false, "state": "connecting", "rollout": null, "last_error": null, "since": "s"});
        let config = BridgeConfig::new("http://localhost:7", "desk", None);
        let dir = std::env::temp_dir().join(format!("scp-status-{:032x}", rand::random::<u128>()));
        let mut core = core(&dir).await;
        let bridge = Bridge::attach(config, &mut core);
        let shown = bridge.status();
        assert_eq!(keys(&shown), keys(&status));
        assert_eq!(
            shown["last_error"],
            "no hub credential; the broker runs local-only"
        );
        let since = shown["since"].as_str().unwrap();
        assert!(
            since.len() == 24 && since.ends_with('Z') && since.as_bytes()[19] == b'.',
            "{since}"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
