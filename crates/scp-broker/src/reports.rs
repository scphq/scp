use scp_core::protocol::ErrorCode;
use serde_json::{Map, Value, json};

use crate::claims::{harness_session, process_key, same_harness};
use crate::core::{Core, integer, text};
use crate::proto::RpcError;
use crate::session::HookOf;
use crate::state::{Connection, Mode, SurfaceSessions};
use crate::store::{Row, SqlValue};
use crate::views::opt;

pub(crate) const RESET_REPORTS: &str = "tool_reported = 0, hook_reported = 0, report_key = NULL, report_session = NULL, report_epoch = report_epoch + 1";

pub(crate) fn bare_pid(key: &str) -> bool {
    process_key(key, false) && !process_key(key, true)
}

fn session(row: &Row) -> Option<&str> {
    text(row, "session").or_else(|| text(row, "session_key"))
}

fn bare(row: &Row) -> bool {
    text(row, "process").is_some_and(bare_pid) || session(row).is_some_and(bare_pid)
}

fn local_agent(row: &Row) -> bool {
    Core::is_local_row(row)
        && !crate::world::is_gone(row)
        && text(row, "kind") == Some("agent")
        && !["session", "session_key"]
            .iter()
            .any(|k| text(row, k).is_some_and(|s| s.starts_with("sub:")))
}

fn report_key(process: Option<&str>, session: Option<&str>) -> String {
    json!([process, session]).to_string()
}

fn reported(row: &Row, column: &str) -> bool {
    integer(row, column).unwrap_or(0) != 0
}

fn report_thread<'a>(
    row: Option<&'a Row>,
    from: Option<&'a Row>,
    launch: Option<&'a str>,
) -> Option<&'a str> {
    let current = row.filter(|r| reported(r, "hook_reported"));
    let carried = from.filter(|r| reported(r, "hook_reported"));
    if current.is_some() || carried.is_some() {
        return current
            .and_then(|r| text(r, "report_session"))
            .or_else(|| carried.and_then(|r| text(r, "report_session")));
    }
    launch
        .or_else(|| row.and_then(|r| text(r, "report_session")))
        .or_else(|| from.and_then(|r| text(r, "report_session")))
}

// An older broker can change the binding without touching the receipts.
fn stale(row: &Row) -> bool {
    (reported(row, "tool_reported")
        || reported(row, "hook_reported")
        || text(row, "report_session").is_some())
        && text(row, "report_key") != Some(report_key(text(row, "process"), session(row)).as_str())
}

fn missing_hook(row: &Row) -> bool {
    reported(row, "tool_reported")
        && !reported(row, "hook_reported")
        && text(row, "harness") == Some("codex")
        && local_agent(row)
        && text(row, "hibernate").is_none()
        && !bare(row)
        && !stale(row)
}

pub(crate) fn show_note(row: &Row, live: &SurfaceSessions) -> bool {
    let id = text(row, "id").unwrap_or_default();
    missing_hook(row)
        && !live.draining.contains(id)
        && !live.ids.get(id).is_some_and(|threads| {
            text(row, "report_session").is_some_and(|thread| threads.iter().any(|s| s != thread))
        })
}

pub(crate) fn admitted_epoch(row: &Row, caller: &Connection, admitted: bool) -> Option<i64> {
    let transient = caller.mode == Mode::Transient;
    let raw = caller.caller_process.as_deref();
    let process = if admitted { text(row, "process") } else { raw };
    let mut key = caller.caller_session.as_deref();
    if key.is_some() && key == raw {
        key = process;
    }
    if !transient && process.is_some() && text(row, "process") != process {
        return None;
    }
    let current = session(row);
    if let Some(key) = key.filter(|s| !s.is_empty() && Some(*s) != current) {
        let derived = transient && Some(key) == process && current == text(row, "process");
        if !derived || !current.is_some_and(|s| same_harness(s, key)) {
            return None;
        }
    }
    integer(row, "report_epoch")
}

impl Core {
    pub(crate) async fn bind_reports(
        &self,
        row: &Row,
        process: Option<&str>,
        session: Option<&str>,
        thread: Option<&str>,
        reset: bool,
        from: Option<&Row>,
    ) -> Result<(), RpcError> {
        let key = report_key(process, session);
        let carry = from.filter(|r| {
            reported(r, "hook_reported") && text(r, "report_key") == Some(key.as_str()) && !stale(r)
        });
        let changed = reset || stale(row);
        let current = text(row, "report_session").filter(|_| !changed);
        let next = report_thread((!changed).then_some(row), carry, thread);
        if changed || (current.is_some() && current != next) {
            self.reset_reports(row).await?;
        }
        if carry.is_some()
            || current != next
            || (!changed && text(row, "report_key").is_some_and(|k| k != key.as_str()))
        {
            self.store
                .all(
                    "UPDATE endpoints SET hook_reported = MAX(hook_reported, ?), report_key = ?, report_session = ? WHERE id = ?",
                    &[
                        SqlValue::Int(i64::from(carry.is_some())),
                        SqlValue::Text(key),
                        opt(next),
                        opt(text(row, "id")),
                    ],
                )
                .await?;
        }
        Ok(())
    }

    async fn reset_reports(&self, row: &Row) -> Result<(), RpcError> {
        self.store
            .all(
                &format!("UPDATE endpoints SET {RESET_REPORTS} WHERE id = ?"),
                &[opt(text(row, "id"))],
            )
            .await?;
        Ok(())
    }

    pub(crate) async fn merge_reports(
        &self,
        hook: &Row,
        tool: &Row,
        key: &str,
    ) -> Result<(), RpcError> {
        let reset = stale(hook);
        if reset {
            self.reset_reports(hook).await?;
        }
        let thread = text(tool, "report_session");
        let conflict = text(hook, "report_session")
            .zip(thread)
            .is_some_and(|(a, b)| a != b);
        let compatible = !stale(tool) && (reset || !conflict);
        let next = report_thread((!reset).then_some(hook), compatible.then_some(tool), None);
        self.store
            .all(
                "UPDATE endpoints SET tool_reported = MAX(tool_reported, ?), hook_reported = MAX(hook_reported, ?),
                 report_key = ?, report_session = ? WHERE id = ?",
                &[
                    SqlValue::Int(i64::from(compatible && reported(tool, "tool_reported"))),
                    SqlValue::Int(i64::from(compatible && reported(tool, "hook_reported"))),
                    SqlValue::Text(report_key(text(hook, "process"), Some(key))),
                    opt(next),
                    opt(text(hook, "id")),
                ],
            )
            .await?;
        Ok(())
    }

    pub(crate) async fn first_tool_call(
        &self,
        caller: &Connection,
        params: &Map<String, Value>,
    ) -> Result<Value, RpcError> {
        let refused = || {
            RpcError::new(
                ErrorCode::Unauthorized,
                "only the current agent session reports its tool calls",
            )
        };
        if caller.mode != Mode::Agent
            || !caller.counts_presence()
            || caller.brief
            || caller.ended
            || caller.report_epoch.is_none()
            || caller
                .surface
                .as_ref()
                .is_some_and(|surface| self.state.superseded.contains(&surface.instance))
        {
            return Err(refused());
        }
        let id = caller.endpoint.as_deref().ok_or_else(refused)?;
        let mut row = self.must_endpoint(id).await?;
        if !local_agent(&row)
            || integer(&row, "connections").unwrap_or(0) <= 0
            || text(&row, "token_hash").is_none()
            || caller.report_epoch != integer(&row, "report_epoch")
            || stale(&row)
        {
            return Err(refused());
        }
        if !params.is_empty() {
            return Err(RpcError::invalid_params(
                "first_tool_call takes no parameters",
            ));
        }
        if bare(&row) {
            return Ok(json!({}));
        }
        if !reported(&row, "tool_reported") {
            let key = report_key(text(&row, "process"), session(&row));
            let launch = caller
                .harness_session
                .as_deref()
                .filter(|_| !reported(&row, "hook_reported"));
            self.store
                .all(
                    "UPDATE endpoints SET tool_reported = 1, report_key = ?, report_session = COALESCE(report_session, ?) WHERE id = ?",
                    &[opt(Some(&key)), opt(launch), opt(Some(id))],
                )
                .await?;
            row.insert("tool_reported".into(), SqlValue::Int(1));
            row.insert("report_key".into(), SqlValue::Text(key));
        }
        Ok(if missing_hook(&row) {
            json!({"hook_note":"no_hook_reported"})
        } else {
            json!({})
        })
    }

    pub(crate) async fn report_hook(
        &self,
        row: &Row,
        hook: &HookOf,
        payload: Option<&str>,
        end: bool,
    ) -> Result<(), RpcError> {
        let epoch = hook
            .connection
            .and_then(|id| self.state.connections.get(&id)?.report_epoch);
        if !hook.transient
            || epoch.is_none()
            || epoch != integer(row, "report_epoch")
            || !local_agent(row)
            || bare(row)
            || stale(row)
        {
            return Ok(());
        }
        match (text(row, "process"), hook.process.as_deref()) {
            (None, None) => {}
            (Some(held), Some(process)) if same_harness(held, process) => {}
            _ => return Ok(()),
        }
        let claimed = hook.harness_session.as_deref();
        if payload.is_some_and(|s| !harness_session(s) || claimed.is_some_and(|c| c != s)) {
            return Ok(());
        }
        let thread = payload.or(claimed);
        let current = text(row, "report_session");
        let confirmed = reported(row, "hook_reported");
        if confirmed && thread.zip(current).is_some_and(|(a, b)| a != b) {
            return Ok(());
        }
        if end {
            self.reset_reports(row).await?;
        } else if !confirmed || (thread.is_some() && current.is_none()) {
            self.store
                .all(
                    "UPDATE endpoints SET hook_reported = 1, report_key = ?, report_session = ? WHERE id = ?",
                    &[
                        SqlValue::Text(report_key(text(row, "process"), session(row))),
                        opt(thread),
                        opt(text(row, "id")),
                    ],
                )
                .await?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
