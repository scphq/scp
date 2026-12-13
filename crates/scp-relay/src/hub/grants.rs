use super::obj_host::{Directory, READ_VIEW};
use super::*;
use scp_objectives::engine::{
    BODY_BYTES, GrantInputs, Params, TITLE_CHARS, js_len, js_space, js_trim,
};
use scp_relay_store::GrantSnapshot;
use validation::{handle, pattern};

fn objective(account: &str, value: &Value) -> Result<Params> {
    if value.is_null() || value == false {
        return Err(invalid("a grant mapping requires an objective"));
    }
    let mut spec = value
        .as_object()
        .ok_or_else(|| invalid("objective is {item?, kind?, brief?} or false"))?
        .clone();
    for key in spec.keys() {
        if !matches!(key.as_str(), "item" | "kind" | "brief") {
            return Err(invalid(&format!("objective takes no {key}")));
        }
    }
    if let Some(item) = spec.get_mut("item") {
        let text = item
            .as_str()
            .filter(|s| js_len(s) <= 512 && !js_trim(s).is_empty())
            .ok_or_else(|| invalid("objective.item is an item"))?;
        *item = json!(js_trim(text));
    }
    if let Some(kind) = spec.get("kind")
        && kind != "issue"
        && kind != "project"
    {
        return Err(invalid("objective.kind is issue or project"));
    }
    let brief = match spec.get("brief") {
        None => "",
        Some(Value::String(s)) if s.len() <= BODY_BYTES => s.as_str(),
        _ => return Err(invalid("objective.brief is text of at most 65536 bytes")),
    };
    if !spec.contains_key("item") && !spec.contains_key("kind") {
        return Err(invalid("objective names an item, a kind or both"));
    }
    if scp_core::scrub::find_secret(brief).is_some() {
        return Err(Error::new(
            "secret_refused",
            "the brief looks like it carries a credential",
        ));
    }
    if brief.is_empty() {
        spec.remove("brief");
    }
    if let Some(item) = spec.get("item").and_then(Value::as_str)
        && item
            .split_once('/')
            .is_some_and(|(home, _)| home != account)
    {
        return Err(invalid("the objective must belong to this account"));
    }
    Ok(spec)
}

fn validate(account: &str, p: &Value) -> Result<Params> {
    const FIELDS: &[&str] = &[
        "binding",
        "op_id",
        "from",
        "from_holder",
        "child",
        "child_holder",
        "objective",
        "title",
        "granter_item",
    ];
    let holder = |s: &str| pattern!(r"^[A-Za-z0-9_:-]{1,127}$", s);
    let from = string(p, "from");
    let title = string(p, "title");
    if p.as_object()
        .is_none_or(|o| o.keys().any(|k| !FIELDS.contains(&k.as_str())))
        || !p["binding"].is_string()
        || !p["op_id"].is_string()
        || !p["from"].is_string()
        || (from.is_empty() && p.get("from_holder").is_some())
        || (!from.is_empty() && (!handle(from) || !holder(string(p, "from_holder"))))
        || !handle(string(p, "child"))
        || !holder(string(p, "child_holder"))
        || js_trim(title).is_empty()
        || js_len(title) > TITLE_CHARS
    {
        return Err(invalid("invalid bridge grant parameters"));
    }
    let spec = objective(account, &p["objective"])?;
    let parent = p.get("granter_item");
    let valid = if spec.contains_key("item") {
        parent.is_none()
    } else {
        parent
            .and_then(Value::as_str)
            .and_then(|id| id.strip_prefix("obj_"))
            .is_some_and(|s| !s.is_empty() && !s.contains('/') && !s.contains(js_space))
    };
    if !valid {
        return Err(invalid(
            "granter_item is required only for an implicit parent",
        ));
    }
    Ok(spec)
}

impl AccountHub {
    pub(super) async fn bridge_grant_map(&mut self, c: &Connection, p: &Value) -> Result<Value> {
        let store = self.store.clone();
        let store = store
            .grant_store()
            .ok_or_else(|| Error::new("method_not_found", "no method on a bridge"))?;
        let spec = validate(&self.handle, p)?;
        let grant = c.grant.as_ref().ok_or_else(stale)?;
        if !c.grant_maps {
            return Err(stale());
        }
        let home = self.obj_home().await?;
        let (snapshot, guard) = store.lock_grant(&self.account_id, &grant.token_id).await?;
        let result = self.map_grant(&home, c, grant, p, spec, snapshot).await;
        let released = guard.release().await;
        if result.is_ok() {
            self.obj_flush().await;
        }
        released?;
        result
    }

    async fn map_grant(
        &mut self,
        home: &obj::ObjHome,
        c: &Connection,
        grant: &Grant,
        p: &Value,
        spec: Params,
        snapshot: GrantSnapshot,
    ) -> Result<Value> {
        let binding = c.bridge_binding(&snapshot.machines).ok_or_else(stale)?;
        if binding != string(p, "binding")
            || !snapshot.objective_machines.contains(&c.machine)
            || snapshot.credential.is_some_and(|token| {
                token.revoked_at.is_some() || token.expires_at.is_some_and(|t| t <= crate::now_ms())
            })
            || snapshot.denied_at.is_some_and(|at| self.denied(at))
        {
            return Err(stale());
        }
        let from = string(p, "from");
        if !snapshot.members.iter().any(|m| m.id == grant.actor_id)
            || (from.is_empty() && grant.scoped)
        {
            return Err(Error::new(
                "unauthorized",
                "the bridge cannot attest this granter",
            ));
        }
        let directory = Directory {
            members: snapshot.members,
            machines: snapshot.machines,
        };
        let mut view = home.host.refresh_view(snapshot.endpoints, directory);
        view.objective_machines = Some(snapshot.objective_machines);
        let rows = view.rows.clone();
        let from_holder = p["from_holder"].as_str();
        let child_holder = p["child_holder"].as_str();
        let issuer = mirror::grant_mirror(&rows, &c.machine, from, from_holder)?;
        let child = mirror::grant_mirror(&rows, &c.machine, string(p, "child"), child_holder)?;
        let caller = self
            .bridge_obj_caller(c, issuer, false, Some(&view))
            .await?;
        let scope = format!("bridge:{}:{binding}", self.handle);
        let inputs = GrantInputs {
            from: &issuer.id,
            from_holder,
            child: &child.id,
            child_holder,
            objective: &spec,
            title: string(p, "title"),
            granter_item: p["granter_item"].as_str(),
        };
        let call = home
            .engine
            .map_grant_receipt(&scope, string(p, "op_id"), &caller, inputs);
        READ_VIEW
            .scope(view, Box::pin(call))
            .await
            .map_err(obj::relay_error)
    }
}

fn stale() -> Error {
    Error::new("unauthorized", "the grant binding is no longer current")
}
