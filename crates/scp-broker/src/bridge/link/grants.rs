use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use scp_core::protocol::ErrorCode;
use serde_json::{Value, json};

use super::{Bridge, MIRROR_NOW_BATCH, handle_in, retry_after};
use crate::core::{Core, NamedLock, SharedCore, now_ms, text};
use crate::objectives::grants::{Answer, GrantJob, VISIBLE_MS, Work};
use crate::proto::RpcError;
use crate::store::{Row, SqlValue};

const MISSING_CALLER: &str = "no endpoint ";
const GRANT_RETRY_MS: i64 = 1000;
const GRANT_POLL: Duration = Duration::from_secs(5);

#[derive(Clone)]
struct Destination {
    target: String,
    account: String,
    binding: String,
}

#[derive(Default)]
pub(super) struct GrantLink {
    received_hello: bool,
    destination: Option<Destination>,
    confirmed: HashMap<String, (String, i64)>,
}

pub(super) struct Renames {
    pub saved: Option<String>,
    pub handles: HashMap<String, String>,
}

#[derive(PartialEq)]
struct Placement {
    ids: Vec<String>,
    scope: Vec<Value>,
    from: String,
    child: String,
}

fn terminal(error: &RpcError, spend: bool, reading: bool) -> bool {
    let code = crate::objectives::code_of(error);
    if spend {
        !matches!(
            code,
            ErrorCode::Unavailable | ErrorCode::RateLimited | ErrorCode::MethodNotFound
        )
    } else {
        reading && code == ErrorCode::NotFound && !error.message.starts_with(MISSING_CALLER)
    }
}

fn assigned(item: &Value, answer: &Answer) -> bool {
    item["id"] == answer.mapping.item
        && item["agent"] == answer.endpoint
        && item.get("archived_at") == Some(&Value::Null)
        && matches!(
            item["state_category"].as_str(),
            Some("triage" | "backlog" | "unstarted" | "started")
        )
}

impl Bridge {
    fn grant_key(&self) -> String {
        format!(
            "grant_maps:{}",
            json!([self.config.url, self.config.machine])
        )
    }

    pub(crate) fn grant_now(&self) -> i64 {
        #[cfg(test)]
        {
            let at = self.grant_clock.load(super::Ordering::Relaxed);
            if at > 0 {
                return at as i64;
            }
        }
        self.grant_clock_file
            .as_ref()
            .and_then(|path| std::fs::read_to_string(path).ok())
            .and_then(|at| at.parse().ok())
            .unwrap_or_else(now_ms)
    }

    pub(super) fn grant_hello(&self, hello: &Value, objectives: bool) -> GrantLink {
        let maps = &hello["grant_maps"];
        let binding = maps["binding"].as_str().unwrap_or_default();
        let account = hello["account"].as_str().unwrap_or_default();
        let supported = objectives
            && !account.is_empty()
            && maps["version"].as_f64() == Some(1.0)
            && binding.strip_prefix("b_").is_some_and(|hex| {
                hex.len() == 32
                    && hex
                        .bytes()
                        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
            });
        GrantLink {
            received_hello: true,
            destination: supported.then(|| Destination {
                target: json!([self.grant_key(), account, binding]).to_string(),
                account: account.to_owned(),
                binding: binding.to_owned(),
            }),
            confirmed: HashMap::new(),
        }
    }

    /// Before the first hello a restarted broker may still queue for its last destination.
    pub(crate) async fn grant_target(&self, core: &Core) -> Result<Option<String>, RpcError> {
        {
            let link = self.link();
            if link.grants.received_hello {
                return Ok(link.grants.destination.as_ref().map(|d| d.target.clone()));
            }
        }
        core.obj_state(&self.grant_key(), None).await
    }

    pub(crate) fn grant_visible(&self, op_id: &str, row: &Row) -> bool {
        let link = self.link();
        link.connected
            && link.ready
            && link.hello_generation().is_some()
            && link.grants.destination.is_some()
            && !crate::world::is_gone(row)
            && Core::is_local_row(row)
            && link
                .grants
                .confirmed
                .get(op_id)
                .is_some_and(|(holder, until)| {
                    *until > self.grant_now() && Core::mirror_holder(row).as_ref() == Some(holder)
                })
    }

    /// Save the first handle in the rename transaction so an immediate restart cannot lose it.
    pub(crate) async fn remember_rename(
        &self,
        core: &Core,
        row: &Row,
        was: &str,
    ) -> Result<(), RpcError> {
        {
            let link = self.link();
            if link.ready || (!link.known.contains(was) && text(row, "obj_spend").is_none()) {
                return Ok(());
            }
        }
        let Some(target) = core.obj_state(&self.grant_key(), None).await? else {
            return Ok(());
        };
        let Ok((_, account, _)) = serde_json::from_str::<(String, String, String)>(&target) else {
            return Ok(());
        };
        let id = text(row, "id").ok_or_else(RpcError::internal)?;
        let key = format!("renames:{}", self.grant_key());
        let mut saved = core
            .obj_state(&key, None)
            .await?
            .and_then(|v| serde_json::from_str::<Value>(&v).ok())
            .filter(|v| v["target"] == target && v["handles"].is_object())
            .unwrap_or_else(|| json!({"account": account, "target": target, "handles": {}}));
        if saved["handles"][id].is_null() {
            saved["handles"][id] = json!(was);
            core.obj_state(&key, Some(&saved.to_string())).await?;
        }
        Ok(())
    }

    pub(super) async fn grant_reconnect(&self, core: &Core) -> Result<(), RpcError> {
        let target = self.grant_target(core).await?;
        core.obj_grant_reconnect(&self.grant_key(), target.as_deref())
            .await
    }

    pub(super) async fn grant_renames(&self, core: &Core) -> Result<Renames, RpcError> {
        let target = self.grant_target(core).await?;
        let key = self.grant_key();
        let saved = core.obj_state(&format!("renames:{key}"), None).await?;
        let mut handles = HashMap::new();
        if let Some(raw) = &saved
            && let Ok(v) = serde_json::from_str::<Value>(raw)
            && let Some(account) = &core.federation.account
            && v["account"] == *account
            && target.as_ref().is_none_or(|t| v["target"] == *t)
            && let Some(entries) = v["handles"].as_object()
        {
            for (id, was) in entries {
                if let Some(was) = was.as_str()
                    && let Some(row) = core.by_id(id).await?
                    && core.mirrored(&self.config.mirror, &row)
                {
                    handles.insert(crate::views::address(&row), was.to_owned());
                }
            }
        }
        Ok(Renames { saved, handles })
    }

    pub(super) async fn ack_renames(&self, core: &Core, saved: &str) -> Result<(), RpcError> {
        core.store
            .all(
                "DELETE FROM obj_host_state WHERE key = ? AND value = ?",
                &[
                    SqlValue::Text(format!("renames:{}", self.grant_key())),
                    SqlValue::Text(saved.to_owned()),
                ],
            )
            .await?;
        Ok(())
    }

    pub(crate) fn wake_grants(&self) {
        self.grant_wake.notify_one();
    }

    pub(super) async fn run_grants(self: Arc<Self>, core: SharedCore) {
        let poll = if self.grant_clock_file.is_some() {
            Duration::from_millis(20)
        } else {
            GRANT_POLL
        };
        let mut tick = tokio::time::interval(poll);
        loop {
            tokio::select! {
                _ = tick.tick() => {}
                _ = self.grant_wake.notified() => {}
            }
            if self.link().shut_down {
                return;
            }
            if let Err(error) = self.drain_grants(&core).await {
                crate::core::log(&format!("relay bridge: grant mapping failed: {error}"));
            }
        }
    }

    fn grant_link(&self) -> Option<(u64, Destination)> {
        let link = self.link();
        if !link.connected || !link.ready {
            return None;
        }
        Some((link.hello_generation()?, link.grants.destination.clone()?))
    }

    /// One drain owns the queue. Each pass takes at most one job per worker.
    pub(super) async fn drain_grants(&self, shared: &SharedCore) -> Result<(), RpcError> {
        while let Some((generation, destination)) = self.grant_link() {
            let jobs = shared
                .named("bridge:grants")
                .await
                .obj_grant_due(self.grant_now())
                .await?;
            if jobs.is_empty() {
                break;
            }
            let work = jobs
                .iter()
                .map(|job| self.dispatch_grant(shared, generation, &destination, job));
            for result in futures_util::future::join_all(work).await {
                result?;
            }
        }
        Ok(())
    }

    async fn grant_placement(
        &self,
        core: &Core,
        job: &GrantJob,
        destination: &Destination,
    ) -> Result<Option<Placement>, RpcError> {
        if job.target != destination.target {
            return Ok(None);
        }
        let mut parties = Vec::new();
        if let Work::Map(spend) = &job.work {
            if self.grant_now() >= job.expires_at {
                return Ok(None);
            }
            parties.push((spend.granter.as_str(), spend.from_holder.as_deref()));
        }
        parties.push((job.worker.as_str(), Some(job.holder.as_str())));
        let mut ids = Vec::new();
        let mut handles = Vec::new();
        let mut seen = HashSet::new();
        for (id, holder) in parties {
            let Some(row) = core.by_id(id).await? else {
                return Ok(None);
            };
            if Core::mirror_holder(&row).as_deref() != holder
                || (matches!(job.work, Work::Confirm(_))
                    && text(&row, "obj_spend") != Some(job.op_id.as_str()))
            {
                return Ok(None);
            }
            handles.push(handle_in(&crate::views::address(&row)).to_owned());
            let mut chain = core.ancestors(&row).await?;
            chain.reverse();
            chain.push(id.to_owned());
            ids.extend(chain.into_iter().filter(|id| seen.insert(id.clone())));
        }
        let world = core.world().await?;
        let mut scope = Vec::with_capacity(ids.len());
        for id in &ids {
            let Some(row) = world.row(id) else {
                return Ok(None);
            };
            if !core.mirrored(&self.config.mirror, row) {
                return Ok(None);
            }
            let placement = core.mirror_scope(&world, row).await?;
            scope.push(json!([
                text(row, "handle"),
                placement.get("incarnation"),
                placement.get("parent_ep"),
                placement.get("parent_addr"),
            ]));
        }
        Ok(Some(Placement {
            ids,
            scope,
            child: handles.pop().ok_or_else(RpcError::internal)?,
            from: handles.pop().unwrap_or_default(),
        }))
    }

    async fn dispatch_grant(
        &self,
        shared: &SharedCore,
        generation: u64,
        destination: &Destination,
        job: &GrantJob,
    ) -> Result<(), RpcError> {
        let linked = || {
            let link = self.link();
            link.hello_generation() == Some(generation)
                && link.connected
                && link.ready
                && link
                    .grants
                    .destination
                    .as_ref()
                    .is_some_and(|d| d.target == destination.target)
        };
        let (sent, views) = {
            let core = shared.named("bridge:grant_placement").await;
            if !linked() {
                return Ok(());
            }
            let Some(sent) = self.grant_placement(&core, job, destination).await? else {
                return self.drop_grant(&core, job).await;
            };
            let batch = self.mirror_rows(&core, &sent.ids, true).await;
            if !linked() {
                return Ok(());
            }
            let Some(batch) = batch.filter(|batch| batch.views.len() == sent.ids.len()) else {
                return self.retry_grant(&core, job, None).await;
            };
            if batch.generation != generation {
                return Ok(());
            }
            (sent, batch.views)
        };
        for batch in views.chunks(MIRROR_NOW_BATCH) {
            let result = self.push_mirror_batch(batch, generation).await;
            let core = shared.named("bridge:grant_mirror").await;
            if !linked() {
                return Ok(());
            }
            let Some(current) = self.grant_placement(&core, job, destination).await? else {
                return self.drop_grant(&core, job).await;
            };
            if let Err(error) = result {
                return self.grant_error(&core, job, &error, false).await;
            }
            if sent != current {
                return self.retry_grant(&core, job, None).await;
            }
        }
        let result = match &job.work {
            Work::Map(spend) => {
                let mut params = json!({
                    "binding": destination.binding,
                    "op_id": job.op_id,
                    "from": sent.from,
                    "child": sent.child,
                    "child_holder": job.holder,
                    "objective": spend.objective,
                    "title": spend.title,
                });
                if let Some(holder) = &spend.from_holder {
                    params["from_holder"] = json!(holder);
                }
                if let Some(parent) = &spend.granter_item {
                    params["granter_item"] = json!(parent);
                }
                self.request_on(generation, "bridge_grant_map", params)
                    .await
                    .map_err(|f| f.error)
            }
            Work::Confirm(answer) => {
                let request = json!({
                    "from": sent.child,
                    "method": "obj_get",
                    "params": {"item": answer.mapping.address},
                });
                self.obj_forward_on(request, Some(generation)).await
            }
        };
        let core = shared.named("bridge:grant_result").await;
        if !linked() {
            return Ok(());
        }
        let Some(current) = self.grant_placement(&core, job, destination).await? else {
            return self.drop_grant(&core, job).await;
        };
        let response = match result {
            Err(error) => return self.grant_error(&core, job, &error, true).await,
            Ok(response) => response,
        };
        match &job.work {
            Work::Map(_) => {
                if response.get("mapping") == Some(&Value::Null) {
                    return self.drop_grant(&core, job).await;
                }
                let Ok(answer) = serde_json::from_value::<Answer>(response) else {
                    return self.retry_grant(&core, job, None).await;
                };
                if answer.endpoint.is_empty()
                    || !answer
                        .mapping
                        .address
                        .starts_with(&format!("{}/", destination.account))
                {
                    return self.retry_grant(&core, job, None).await;
                }
                core.obj_grant_answered(job, &answer).await
            }
            Work::Confirm(answer) => {
                if sent != current {
                    return self.retry_grant(&core, job, None).await;
                }
                if !assigned(&response, answer) {
                    return self.drop_grant(&core, job).await;
                }
                let now = self.grant_now();
                core.obj_grant_confirmed(job, answer, now).await?;
                let mut link = self.link();
                if link.current(generation) && link.connected {
                    link.grants
                        .confirmed
                        .insert(job.op_id.clone(), (job.holder.clone(), now + VISIBLE_MS));
                }
                Ok(())
            }
        }
    }

    async fn grant_error(
        &self,
        core: &Core,
        job: &GrantJob,
        error: &RpcError,
        reading: bool,
    ) -> Result<(), RpcError> {
        if terminal(error, matches!(job.work, Work::Map(_)), reading) {
            return self.drop_grant(core, job).await;
        }
        self.retry_grant(core, job, retry_after(error)).await
    }

    async fn drop_grant(&self, core: &Core, job: &GrantJob) -> Result<(), RpcError> {
        self.link().grants.confirmed.remove(&job.op_id);
        core.obj_drop_grant(&job.worker, &job.op_id).await
    }

    async fn retry_grant(
        &self,
        core: &Core,
        job: &GrantJob,
        after: Option<f64>,
    ) -> Result<(), RpcError> {
        self.link().grants.confirmed.remove(&job.op_id);
        let base = if self.grant_clock_file.is_some() {
            20
        } else {
            GRANT_RETRY_MS
        };
        core.obj_grant_retry(job, self.grant_now(), base, after.unwrap_or(0.0))
            .await
    }
}
