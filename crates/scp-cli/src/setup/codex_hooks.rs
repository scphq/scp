//! Codex reviews a declaration at a particular event, group and handler index.

use super::files::{exists, read_bytes, read_text};
use super::hook_cmd::{
    HookLaunch, HookOptions, hook_client, hook_entries, js_to_string, our_command, shell_words,
};
use super::hooks_install::{
    HookError, LONE_SURROGATE, json_text, launcher_prefixes, lone_surrogate, parse_error, resolved,
};
use crate::args::js_string;
use crate::fleet::json::Json;
use regex::Regex;
use scp_core::protocol::CLI_NAME;
use std::sync::LazyLock;

pub(super) fn review_action() -> String {
    format!(
        r#"Run `codex` interactively once and choose "Trust all and continue" at "Hooks need review" (or approve the {CLI_NAME} hooks in /hooks)."#
    )
}

fn uses_matcher(event: &str) -> bool {
    matches!(
        event,
        "PreToolUse"
            | "PermissionRequest"
            | "PostToolUse"
            | "PreCompact"
            | "PostCompact"
            | "SessionStart"
            | "SessionEnd"
            | "SubagentStart"
            | "SubagentStop"
    )
}

fn known(event: &str) -> bool {
    uses_matcher(event)
        || matches!(
            event,
            "PreModelRequest" | "PostModelRequest" | "UserPromptSubmit" | "Stop" | "Interrupt"
        )
}

fn field<'a>(object: &'a Json, key: &str) -> Option<&'a Json> {
    object.get(key).filter(|value| !matches!(value, Json::Null))
}

fn windows(handler: &Json) -> Option<&Json> {
    field(handler, "commandWindows").or_else(|| field(handler, "command_windows"))
}

fn declaration(event: &str, group: &Json, handler: &Json) -> Json {
    let short = matches!(event, "SessionEnd" | "Interrupt");
    let context = matches!(
        event,
        "PreToolUse" | "PostToolUse" | "SessionStart" | "UserPromptSubmit" | "SubagentStart"
    );
    let timeout = match field(handler, "timeout") {
        None => Json::Num(if short { 1.0 } else { 600.0 }),
        Some(Json::Num(n)) => Json::Num(n.clamp(1.0, if short { 3.0 } else { f64::INFINITY })),
        Some(other) => other.clone(),
    };
    let command = if cfg!(windows) {
        windows(handler)
    } else {
        None
    };
    let get = |key| field(handler, key).cloned().unwrap_or(Json::Null);
    let matcher = if uses_matcher(event) {
        field(group, "matcher").cloned().unwrap_or(Json::Null)
    } else {
        Json::Null
    };
    let limit = if context {
        field(handler, "additionalContextLimit")
            .cloned()
            .unwrap_or(Json::Num(2500.0))
    } else {
        Json::Null
    };
    Json::object(vec![
        ("event", Json::str(event)),
        ("matcher", matcher),
        ("type", get("type")),
        (
            "command",
            command.cloned().unwrap_or_else(|| get("command")),
        ),
        ("timeout", timeout),
        (
            "async",
            field(handler, "async")
                .cloned()
                .unwrap_or(Json::Bool(false)),
        ),
        ("statusMessage", get("statusMessage")),
        ("onFailure", get("onFailure")),
        ("additionalContextLimit", limit),
    ])
}

fn owned(handler: &Json, prefixes: &[String], at: &str) -> Result<bool, String> {
    static ARGS: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^hook (?:codex|claude)(?: --cowork-only)?(?: --subagent)?(?: --block-stop-on-unread)?(?: --push-wait [0-9]+)?$").unwrap()
    });
    if handler.get("type").and_then(Json::as_str) != Some("command") {
        return Ok(false);
    }
    let command = handler
        .get("command")
        .and_then(Json::as_str)
        .ok_or_else(|| format!("invalid hook command at {at}"))?;
    let ambiguous = |text: &str| format!("ambiguous {CLI_NAME} hook ownership at {at}: {text}");
    if handler.get("commandWindows").is_some() && handler.get("command_windows").is_some() {
        return Err(ambiguous(command));
    }
    let belongs = |text: &str| -> Result<bool, String> {
        let guarded = matches!(hook_client(&Json::str(text)), Some((_, true)));
        let plain = if guarded {
            text.rsplit_once(" || exec ").map_or(text, |(_, tail)| tail)
        } else {
            text
        };
        if !our_command(text, prefixes) && (text == plain || !our_command(plain, prefixes)) {
            return Ok(false);
        }
        let words = shell_words(plain).ok_or_else(|| ambiguous(text))?;
        let start = words
            .iter()
            .position(|(word, quoted)| !quoted && word == "hook");
        let Some(start @ 1..=3) = start else {
            return Err(ambiguous(text));
        };
        let args = words[start..]
            .iter()
            .map(|(word, _)| word.as_str())
            .collect::<Vec<_>>()
            .join(" ");
        if (!guarded && text.starts_with('[')) || !ARGS.is_match(&args) {
            return Err(ambiguous(text));
        }
        Ok(true)
    };
    let mine = belongs(command)?;
    if let Some(other) = windows(handler)
        && other.as_str().map(belongs).transpose()? != Some(mine)
    {
        return Err(ambiguous(&format!(
            "{command} (commandWindows: {})",
            js_to_string(other)?
        )));
    }
    Ok(mine)
}

#[derive(Debug, PartialEq)]
struct Slot {
    group: usize,
    index: usize,
    fields: Json,
}

impl Slot {
    fn key(&self) -> String {
        format!("{}:{}", self.group, self.index)
    }
}

fn handlers(group: &Json) -> &[Json] {
    group.get("hooks").map(Json::items).unwrap_or_default()
}

fn slots(event: &str, groups: &[Json], prefixes: &[String]) -> Result<Vec<Slot>, String> {
    let mut result = Vec::new();
    for (g, group) in groups.iter().enumerate() {
        if !matches!(group, Json::Obj(_))
            || !matches!(group.get("hooks"), None | Some(Json::Arr(_)))
            || !matches!(field(group, "matcher"), None | Some(Json::Str(_)))
        {
            return Err(format!("invalid hook group at {event} {g}"));
        }
        for (index, handler) in handlers(group).iter().enumerate() {
            if !matches!(handler, Json::Obj(_)) {
                return Err(format!("invalid handler at {event} {g}:{index}"));
            }
            if owned(handler, prefixes, &format!("{event} {g}:{index}"))? {
                result.push(Slot {
                    group: g,
                    index,
                    fields: declaration(event, group, handler),
                });
            }
        }
    }
    Ok(result)
}

pub(super) fn commands(config: &Json, prefixes: &[String]) -> Result<Vec<String>, String> {
    let mut result = Vec::new();
    let Some(hooks) = config.get("hooks") else {
        return Ok(result);
    };
    for (event, groups) in hooks.entries() {
        if !known(event) {
            continue;
        }
        for slot in slots(event, groups.items(), prefixes)? {
            if let Some(Json::Str(command)) = slot.fields.get("command") {
                result.push(command.clone());
            }
        }
    }
    Ok(result)
}

fn preferred<'a>(before: &'a [Slot], groups: &[Json], want: &Json) -> Option<&'a Slot> {
    if let Some(exact) = before.iter().find(|slot| slot.fields == *want) {
        return Some(exact);
    }
    for (i, slot) in before.iter().enumerate() {
        let len = handlers(&groups[slot.group]).len();
        if slot.index + 1 == len
            && (i == 0 || before[i - 1].group != slot.group)
            && (len == 1 || slot.fields.get("matcher") == want.get("matcher"))
        {
            return Some(slot);
        }
    }
    before.first()
}

fn remove_key(object: &mut Json, key: &str) {
    if let Json::Obj(entries) = object {
        entries.retain(|(name, _)| name != key);
    }
}

/// Each desired event has one matcherless command. Only owned suffixes may shrink.
fn merge_event(
    event: &str,
    groups: &mut Vec<Json>,
    before: &[Slot],
    desired: Option<&Json>,
) -> Vec<usize> {
    let want = desired.map(|group| declaration(event, group, &handlers(group)[0]));
    let keep = want
        .as_ref()
        .and_then(|fields| preferred(before, groups, fields));
    let mut manual = Vec::new();
    let mut remaining = before;
    for g in (0..groups.len()).rev() {
        let split = remaining.partition_point(|slot| slot.group < g);
        let mine = &remaining[split..];
        remaining = &remaining[..split];
        if mine.is_empty() {
            continue;
        }
        let kept = keep.filter(|slot| slot.group == g);
        let old = handlers(&groups[g]);
        let len = old.len() - mine.len() + usize::from(kept.is_some());
        if len == 0 {
            if g + 1 == groups.len() {
                groups.pop();
            } else {
                groups[g] = Json::object(vec![("hooks", Json::Arr(Vec::new()))]);
            }
            continue;
        }
        let update = kept
            .zip(want.as_ref())
            .filter(|(slot, fields)| slot.fields != **fields);
        let matcher = update
            .is_some_and(|(slot, fields)| slot.fields.get("matcher") != fields.get("matcher"));
        let shifts = mine
            .iter()
            .any(|slot| slot.index < len && Some(slot) != kept);
        if shifts || (matcher && len > 1) {
            manual.push(g);
            continue;
        }
        if len == old.len() && update.is_none() {
            continue;
        }
        let mut next = old[..len].to_vec();
        if let (Some((slot, _)), Some(group)) = (update, desired) {
            next[slot.index] = handlers(group)[0].clone();
        }
        groups[g].set("hooks", Json::Arr(next));
        if matcher {
            remove_key(&mut groups[g], "matcher");
        }
    }
    if let Some(group) = desired
        && keep.is_none()
    {
        groups.push(group.clone());
    }
    manual.reverse();
    manual
}

fn changes(before: &[Slot], after: &[Slot], manual: &[usize]) -> (bool, Vec<String>) {
    let mut old: Vec<_> = before.iter().collect();
    let mut details = Vec::new();
    for next in after {
        let found = old
            .iter()
            .position(|s| s.group == next.group && s.index == next.index)
            .or_else(|| old.iter().position(|s| s.fields == next.fields));
        let Some(at) = found else {
            details.push(format!("new -> {}", next.key()));
            continue;
        };
        let previous = old.remove(at);
        if previous == next {
            continue;
        }
        let fields: Vec<_> = next
            .fields
            .entries()
            .into_iter()
            .filter_map(|(key, value)| (previous.fields.get(key) != Some(value)).then_some(key))
            .collect();
        let mut detail = format!("{} -> {}", previous.key(), next.key());
        if !fields.is_empty() {
            detail.push_str(&format!(" ({})", fields.join(", ")));
        }
        details.push(detail);
    }
    let breaking = !details.is_empty();
    if !old.is_empty() {
        let removed = old
            .into_iter()
            .map(Slot::key)
            .collect::<Vec<_>>()
            .join(", ");
        details.push(format!("removed {removed}"));
    }
    for g in manual {
        details.push(format!(
            "manual review needed for group {g} (left unchanged to preserve other hooks)"
        ));
    }
    (breaking, details)
}

#[derive(Debug)]
pub(super) struct Line {
    pub text: String,
    pub manual: bool,
}

#[derive(Debug, Default)]
pub(super) struct Report {
    pub replacement: Option<String>,
    pub lines: Vec<Line>,
    pub review: Vec<String>,
    pub had_hooks: bool,
}

impl Report {
    pub fn manual(&self) -> bool {
        self.lines.iter().any(|line| line.manual)
    }
}

fn settings(existing: Option<&str>) -> Result<Json, HookError> {
    let Some(text) = existing else {
        return Ok(Json::Obj(Vec::new()));
    };
    let mut duplicate = None;
    let settings = Json::parse_tracking(text.as_bytes(), Some(&mut duplicate))
        .ok_or_else(|| HookError::Syntax(parse_error(text)))?;
    if lone_surrogate(text) {
        return Err(HookError::Refused(LONE_SURROGATE));
    }
    if let Some(key) = duplicate {
        return Err(format!("duplicate key {}", js_string(&key)).into());
    }
    if !matches!(settings, Json::Obj(_)) {
        return Err(HookError::Thrown(
            "the settings file is not a JSON object".into(),
        ));
    }
    if !matches!(settings.get("hooks"), None | Some(Json::Obj(_))) {
        return Err(HookError::Thrown("its hooks key is not an object".into()));
    }
    Ok(settings)
}

pub(super) fn merge(
    existing: Option<&str>,
    entries: &Json,
    prefixes: &[String],
) -> Result<Report, HookError> {
    let mut settings = settings(existing)?;
    let mut hooks = settings
        .get("hooks")
        .cloned()
        .unwrap_or_else(|| Json::Obj(Vec::new()));
    let mut report = Report::default();
    let mut edited = false;
    let mut breaking = false;
    let events: indexmap::IndexSet<_> = hooks
        .entries()
        .into_iter()
        .chain(entries.entries())
        .map(|(event, _)| event.to_owned())
        .collect();
    for name in events {
        let event = name.as_str();
        if !known(event) {
            continue;
        }
        let groups = match hooks.get(event) {
            Some(Json::Arr(groups)) => groups.as_slice(),
            None => &[],
            Some(_) => return Err(format!("invalid hook groups for {event}").into()),
        };
        let before = slots(event, groups, prefixes)?;
        let desired = entries.get(event).and_then(|list| list.items().first());
        if before.is_empty() && desired.is_none() {
            continue;
        }
        report.had_hooks |= !before.is_empty();
        let mut next = groups.to_vec();
        let manual = merge_event(event, &mut next, &before, desired);
        let after = slots(event, &next, prefixes)?;
        let (changed, details) = changes(&before, &after, &manual);
        breaking |= changed;
        if !details.is_empty() {
            report.lines.push(Line {
                text: format!("{event}: {}", details.join("; ")),
                manual: !manual.is_empty(),
            });
        }
        if groups == next.as_slice() {
            continue;
        }
        edited = true;
        if next.is_empty() {
            remove_key(&mut hooks, event);
        } else {
            hooks.set(event, Json::Arr(next));
        }
    }
    if edited {
        settings.set("hooks", hooks);
        report.replacement = Some(json_text(&settings));
    }
    if breaking {
        report.review = vec![
            format!("Codex will skip new or changed {CLI_NAME} hooks until reviewed."),
            review_action(),
        ];
    }
    Ok(report)
}

pub(super) fn setup_merge(
    existing: Option<&str>,
    block_stop: Option<bool>,
    launch: &HookLaunch,
) -> Result<Report, HookError> {
    let entries = match block_stop {
        None => Json::Obj(Vec::new()),
        Some(block_stop) => hook_entries(
            "codex",
            &HookOptions {
                launch: launch.clone(),
                block_stop,
                ..HookOptions::default()
            },
        ),
    };
    merge(existing, &entries, &launcher_prefixes(launch))
}

pub(super) struct Snapshot {
    target: String,
    pub original: Option<String>,
}

impl Snapshot {
    pub fn read(target: String) -> Result<Self, String> {
        let original = exists(&target).then(|| read_text(&target)).transpose()?;
        Ok(Self { target, original })
    }

    pub fn check(&self, file: &str, target: &str, verb: &str) -> Result<(), String> {
        if target != self.target
            || exists(target)
                .then(|| read_bytes(target))
                .transpose()?
                .as_deref()
                != self.original.as_deref().map(str::as_bytes)
        {
            return Err(format!(
                "{file} changed after planning. Rerun {CLI_NAME} {verb}"
            ));
        }
        Ok(())
    }
}

pub(super) fn read_setup(
    file: &str,
    block_stop: Option<bool>,
    launch: &HookLaunch,
) -> Result<(Snapshot, Report), HookError> {
    let snapshot = Snapshot::read(resolved(file)?)?;
    let report = setup_merge(snapshot.original.as_deref(), block_stop, launch)?;
    Ok((snapshot, report))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Fail;
    use crate::setup::files::make_temp_dir;
    use crate::setup::hooks_install::{InstallOptions, install_hooks};
    use scp_mcp::ps::Env;
    use serde_json::{Value, json};
    use std::fs;

    fn entries() -> Json {
        hook_entries("codex", &HookOptions::default())
    }

    fn run(hooks: &Value, want: &Json) -> Report {
        let text = json!({ "keep": true, "hooks": hooks }).to_string();
        merge(Some(&text), want, &[]).unwrap()
    }

    fn written(report: &Report) -> Value {
        let text = report.replacement.as_deref().unwrap();
        let config: Value = serde_json::from_str(text).unwrap();
        assert_eq!(config["keep"], true);
        config["hooks"].clone()
    }

    #[test]
    fn old_launchers_before_six_exact_matches_leave_placeholders_without_review() {
        let want = entries();
        let mut hooks = want.to_value();
        let mut expected = hooks.clone();
        let legacy =
            json!({"matcher":"*", "hooks":[{"type":"command","command":"/old/swarm hook codex"}]});
        for (event, _) in want.entries() {
            hooks[event]
                .as_array_mut()
                .unwrap()
                .insert(0, legacy.clone());
            expected[event]
                .as_array_mut()
                .unwrap()
                .insert(0, json!({"hooks":[]}));
        }
        let report = run(&hooks, &want);
        assert_eq!(written(&report), expected);
        assert!(report.review.is_empty());
        assert_eq!(report.lines.len(), 6);
        for line in report.lines {
            assert!(line.text.ends_with(": removed 0:0"));
        }
        let again = run(&expected, &want);
        assert!(again.replacement.is_none());
        assert!(again.lines.is_empty());
    }

    #[test]
    fn two_trailing_swarm_groups_trim_back_to_the_last_foreign_group() {
        let want = entries();
        let mut hooks = want.to_value();
        let stop = hooks["Stop"][0].clone();
        let foreign = json!({"hooks":[{"type":"command","command":"notify"}]});
        hooks["Stop"] = json!([stop, foreign, stop, stop]);
        let report = run(&hooks, &want);
        hooks["Stop"] = json!([stop, foreign]);
        assert_eq!(written(&report), hooks);
        assert_eq!(report.lines[0].text, "Stop: removed 2:0, 3:0");
        assert!(report.review.is_empty());
    }

    #[test]
    fn updates_in_place_keep_later_handlers_groups_and_existing_empty_groups() {
        let want = entries();
        let mut hooks = want.to_value();
        let foreign = json!({"type":"command","command":"notify"});
        let stop = hooks["Stop"][0]["hooks"][0].clone();
        hooks["Stop"] = json!([
            {}, {"hooks":[foreign, stop, foreign]}, {"hooks":[foreign]}, {"hooks":[]}
        ]);
        assert!(run(&hooks, &want).replacement.is_none());
        let next = hook_entries(
            "codex",
            &HookOptions {
                push_wait: Some(15),
                ..HookOptions::default()
            },
        );
        let report = run(&hooks, &next);
        hooks["Stop"][1]["hooks"][1] = next.to_value()["Stop"][0]["hooks"][0].clone();
        assert_eq!(written(&report), hooks);
        assert_eq!(report.lines[0].text, "Stop: 1:1 -> 1:1 (command, timeout)");
        assert_eq!(report.review.len(), 2);
    }

    #[test]
    fn shared_matchers_and_non_suffix_removals_need_manual_review() {
        let want = entries();
        let mut hooks = want.to_value();
        let foreign = json!({"type":"command","command":"notify"});
        let post = hooks["PostToolUse"][0]["hooks"][0].clone();
        let stop = hooks["Stop"][0]["hooks"][0].clone();
        hooks["PostToolUse"] = json!([{"matcher":"Bash","hooks":[foreign, post]}]);
        hooks["Stop"]
            .as_array_mut()
            .unwrap()
            .push(json!({"hooks":[stop, foreign]}));
        let report = run(&hooks, &want);
        assert!(report.replacement.is_none());
        assert!(report.review.is_empty());
        assert!(report.manual());
        assert_eq!(report.lines.len(), 2);
        assert!(
            report.lines[0]
                .text
                .contains("manual review needed for group 0")
        );
        assert!(
            report.lines[1]
                .text
                .contains("manual review needed for group 1")
        );
    }

    #[test]
    fn prefers_a_safe_duplicate_over_a_shared_matcher() {
        let want = entries();
        let mut hooks = want.to_value();
        let other = json!({"type":"command","command":"notify"});
        let mut old = hooks["PostToolUse"][0]["hooks"][0].clone();
        old["command"] = json!("/old/swarm hook codex");
        for siblings in [vec![], vec![other.clone()]] {
            let mut last = siblings.clone();
            last.push(old.clone());
            hooks["PostToolUse"] = json!([
                {"matcher":"Bash","hooks":[other, old]}, {"hooks":last}
            ]);
            let report = run(&hooks, &want);
            let result = written(&report);
            assert!(!report.manual());
            assert_eq!(
                result["PostToolUse"][0],
                json!({"matcher":"Bash","hooks":[other]})
            );
            assert_eq!(
                result["PostToolUse"][1]["hooks"][siblings.len()],
                want.to_value()["PostToolUse"][0]["hooks"][0]
            );
            assert!(report.lines[0].text.ends_with("(command); removed 0:1"));
        }
    }

    #[test]
    fn an_unsafe_duplicate_stays_when_a_later_slot_can_be_updated() {
        let want = entries();
        let mut hooks = want.to_value();
        let old = json!({"type":"command","command":"swarm hook codex"});
        let mixed = json!({"hooks":[old, {"type":"command","command":"notify"}]});
        hooks["Stop"] = json!([mixed, {"hooks":[old]}]);
        let report = run(&hooks, &want);
        assert!(report.manual());
        assert_eq!(written(&report)["Stop"][0], mixed);
        assert!(report.lines[0].text.starts_with("Stop: 1:0 -> 1:0"));
        assert!(
            report.lines[0]
                .text
                .contains("manual review needed for group 0")
        );
        assert_eq!(report.review.len(), 2);
    }

    #[test]
    fn declaration_fields_are_reported_in_order_and_moves_need_review() {
        let want = entries();
        for (key, value) in [
            ("matcher", json!("Bash")),
            ("command", json!("/old/swarm hook codex")),
            ("timeout", json!(1)),
            ("async", json!(false)),
            ("statusMessage", json!("busy")),
            ("onFailure", json!("block")),
            ("additionalContextLimit", json!(80)),
        ] {
            let mut hooks = want.to_value();
            let group = &mut hooks["PostToolUse"][0];
            if key == "matcher" {
                group[key] = value;
            } else {
                group["hooks"][0][key] = value;
            }
            let report = run(&hooks, &want);
            assert_eq!(
                report.lines[0].text,
                format!("PostToolUse: 0:0 -> 0:0 ({key})")
            );
            assert_eq!(report.review.len(), 2);
            assert_eq!(written(&report), want.to_value());
        }
        let group = &want.get("PostToolUse").unwrap().items()[0];
        let fields = declaration("PostToolUse", group, &handlers(group)[0]);
        let before = [Slot {
            group: 2,
            index: 1,
            fields: fields.clone(),
        }];
        let mut after = [Slot {
            group: 1,
            index: 0,
            fields,
        }];
        assert_eq!(
            changes(&before, &after, &[]),
            (true, vec!["2:1 -> 1:0".to_owned()])
        );
        after[0].fields.set("event", Json::str("Stop"));
        after[0].fields.set("type", Json::str("prompt"));
        after[0].group = 2;
        after[0].index = 1;
        assert_eq!(
            changes(&before, &after, &[]).1,
            ["2:1 -> 2:1 (event, type)"]
        );
    }

    #[test]
    fn interrupt_clamps_five_seconds_to_three_but_changing_to_two_needs_review() {
        let interrupt = |timeout: u32| {
            json!({"Interrupt":[{"hooks":[
                {"type":"command","command":"swarm hook codex","timeout":timeout}
            ]}]})
        };
        let hooks = interrupt(5);
        assert!(
            run(&hooks, &Json::from(&interrupt(3)))
                .replacement
                .is_none()
        );
        let report = run(&hooks, &Json::from(&interrupt(2)));
        assert_eq!(written(&report), interrupt(2));
        assert_eq!(report.lines[0].text, "Interrupt: 0:0 -> 0:0 (timeout)");
        assert_eq!(report.review.len(), 2);
    }

    #[test]
    fn normalized_defaults_and_short_timeouts_preserve_bytes() {
        let want = entries();
        let mut hooks = want.to_value();
        hooks["SessionEnd"][0]["hooks"][0]["timeout"] = json!(5);
        let mut capped = want.to_value();
        capped["SessionEnd"][0]["hooks"][0]["timeout"] = json!(3);
        assert!(run(&hooks, &Json::from(&capped)).replacement.is_none());
        let report = run(&hooks, &want);
        assert_eq!(report.lines[0].text, "SessionEnd: 0:0 -> 0:0 (timeout)");
        assert_eq!(report.review.len(), 2);
        assert_eq!(written(&report), want.to_value());

        let mut defaults = want.to_value();
        defaults["Stop"][0]["hooks"][0]["timeout"] = json!(600);
        let mut existing = defaults.clone();
        existing["Stop"][0]["matcher"] = json!("ignored");
        let stop = &mut existing["Stop"][0]["hooks"][0];
        stop.as_object_mut().unwrap().remove("timeout");
        stop["async"] = json!(false);
        stop["additionalContextLimit"] = json!(1);
        existing["SessionStart"][0]["hooks"][0]["additionalContextLimit"] = json!(2500);
        assert!(run(&existing, &Json::from(&defaults)).replacement.is_none());
    }

    #[test]
    fn unknown_events_and_non_commands_are_foreign() {
        let hooks = json!({
            "Future":"opaque",
            "Other":[{"hooks":[{"type":"command","command":"swarm hook codex && notify"}]}],
            "Stop":[{"hooks":[
                {"type":"prompt","command":"swarm hook codex --block-stop-on-unread"},
                {"command":"swarm hook codex"}
            ]}]
        });
        let report = run(&hooks, &entries());
        assert!(!report.had_hooks);
        let result = written(&report);
        assert_eq!(result["Stop"][0], hooks["Stop"][0]);
        assert_eq!(result["Future"], hooks["Future"]);
        assert_eq!(result["Other"], hooks["Other"]);
        assert_eq!(report.lines[0].text, "Stop: new -> 1:0");
        let undo = run(&result, &Json::Obj(Vec::new()));
        assert_eq!(written(&undo), hooks);
        assert!(undo.review.is_empty());
    }

    #[test]
    fn a_guarded_custom_launcher_is_owned_through_its_fallback() {
        let launch = HookLaunch {
            launcher: Some(vec!["/opt/node".into(), "/opt/my cli.js".into()]),
            native: Some("/opt/hook client".into()),
        };
        let install = setup_merge(None, Some(true), &launch).unwrap();
        let text = install.replacement.as_deref().unwrap();
        let again = setup_merge(Some(text), Some(true), &launch).unwrap();
        assert!(again.had_hooks);
        assert!(again.lines.is_empty());
        assert!(again.replacement.is_none());
        let config = settings(Some(text)).unwrap();
        let commands = commands(&config, &launcher_prefixes(&launch)).unwrap();
        assert_eq!(commands.len(), 6);
        assert!(
            commands
                .iter()
                .any(|c| c.contains(" hook codex --block-stop-on-unread"))
        );
        let undo = setup_merge(Some(text), None, &launch).unwrap();
        assert_eq!(undo.replacement.as_deref(), Some("{\n  \"hooks\": {}\n}\n"));
        assert!(undo.review.is_empty());
    }

    #[test]
    fn ambiguous_and_invalid_groups_refuse_the_whole_file() {
        for (command, reason) in [
            ("swarm hook codex && notify", "swarm hook codex && notify"),
            ("swarm hook codex --push-wait x", "--push-wait x"),
            (
                "[ -x /old/scp-hook ] && exec /old/scp-hook swarm hook codex || exec notify",
                "exec notify",
            ),
        ] {
            let handler = json!({"type":"command","command":command});
            let error = owned(&Json::from(&handler), &[], "Stop 0:1").unwrap_err();
            assert!(error.starts_with("ambiguous swarm hook ownership at Stop 0:1: "));
            assert!(error.ends_with(reason));
        }
        for (key, value, reason) in [
            (
                "commandWindows",
                "notify",
                "swarm hook codex (commandWindows: notify)",
            ),
            (
                "command_windows",
                "swarm hook codex && notify",
                "swarm hook codex && notify",
            ),
        ] {
            let mut handler = json!({"type":"command","command":"swarm hook codex"});
            handler[key] = json!(value);
            let error = owned(&Json::from(&handler), &[], "Stop 0:0").unwrap_err();
            assert_eq!(
                error,
                format!("ambiguous swarm hook ownership at Stop 0:0: {reason}")
            );
        }
        for group in [json!(null), json!({"hooks":"bad"}), json!({"hooks":[null]})] {
            let text = json!({"hooks":{"Stop":[group]}}).to_string();
            assert!(
                merge(Some(&text), &entries(), &[])
                    .unwrap_err()
                    .message()
                    .contains("invalid")
            );
        }
    }

    #[test]
    fn duplicates_are_local_to_each_object_and_compared_after_unescaping() {
        for (text, key) in [
            (r#"{"hooks":{},"hooks":{}}"#, "hooks"),
            (r#"{"hooks":{"Stop":[],"Stop":[]}}"#, "Stop"),
            (
                r#"{"hooks":{"Stop":[{"hooks":[{"command":"one","command":"two"}]}]}}"#,
                "command",
            ),
            (r#"{"other":[{"a":1,"\u0061":2}]}"#, "a"),
        ] {
            let error = merge(Some(text), &entries(), &[]).unwrap_err();
            assert_eq!(error.message(), format!("duplicate key \"{key}\""));
        }
        let ok = r#"{"other":[{"a":"\"a\": } {"},{"a":2}]}"#;
        assert!(merge(Some(ok), &entries(), &[]).is_ok());
        for text in ["{/* comment */}", r#"{"hooks":{},}"#, "\u{feff}{}"] {
            assert!(matches!(
                merge(Some(text), &entries(), &[]),
                Err(HookError::Syntax(_))
            ));
        }
    }

    #[test]
    fn setup_and_undo_refuse_retargeted_links_and_changed_bytes() {
        use crate::setup::harness::added_item;
        use crate::setup::plan::{Ctx, Plan, plan_hooks, plan_unhooks};
        use std::os::unix::fs::symlink;

        let base = std::env::temp_dir().join("codex-plan-");
        let home = make_temp_dir(base.to_str().unwrap()).unwrap();
        let file = format!("{home}/.codex/hooks.json");
        let first = format!("{home}/a");
        let second = format!("{home}/b");
        fs::create_dir_all(format!("{home}/.codex")).unwrap();
        let ctx = Ctx {
            env: Env::from([("HOME".to_owned(), home.clone())]).into(),
            cwd: home.clone(),
            now_s: 1_800_000_000,
            found: Default::default(),
            added: vec![added_item("codex", "hooks", &file)],
            wanted: vec!["codex"],
            block_stop: false,
            native: None,
            hook_launch: None,
        };
        for undo in [false, true] {
            let text = if undo {
                Json::object(vec![("hooks", entries())]).compact()
            } else {
                "{}".to_owned()
            };
            fs::write(&first, &text).unwrap();
            fs::write(&second, &text).unwrap();
            symlink(&first, &file).unwrap();
            let mut plan = Plan::default();
            if undo {
                plan_unhooks(&mut plan, "codex", &ctx).unwrap();
            } else {
                plan_hooks(&mut plan, "codex", &ctx).unwrap();
            }
            assert_eq!(plan.steps.len(), 1);
            let error = format!("{file} changed after planning. Rerun swarm setup");
            fs::remove_file(&file).unwrap();
            symlink(&second, &file).unwrap();
            assert_eq!((plan.steps[0].apply)().unwrap_err(), error);
            assert_eq!(fs::read_to_string(&second).unwrap(), text);
            fs::remove_file(&file).unwrap();
            symlink(&first, &file).unwrap();
            fs::write(&first, "changed").unwrap();
            assert_eq!((plan.steps[0].apply)().unwrap_err(), error);
            assert_eq!(fs::read_to_string(&first).unwrap(), "changed");
            fs::remove_file(&file).unwrap();
        }
        fs::remove_dir_all(home).unwrap();
    }

    fn install_fixture(text: &str) -> (String, Env, String, InstallOptions) {
        let base = std::env::temp_dir().join("codex-install-");
        let home = make_temp_dir(base.to_str().unwrap()).unwrap();
        let env = Env::from([("HOME".to_owned(), home.clone())]);
        let file = format!("{home}/.codex/hooks.json");
        fs::create_dir_all(format!("{home}/.codex")).unwrap();
        fs::write(&file, text).unwrap();
        let options = InstallOptions {
            harness: Some("codex".into()),
            scope: Some("user".into()),
            write: true,
            ..InstallOptions::default()
        };
        (home, env, file, options)
    }

    #[test]
    fn unchanged_install_preserves_crlf_bytes_without_a_backup() {
        let text = json_text(&Json::object(vec![("hooks", entries())])).replace('\n', "\r\n");
        let (home, env, file, options) = install_fixture(&text);
        install_hooks(&options, &env, &home, 1_800_000_000, &mut |_| {}).unwrap();
        assert_eq!(fs::read_to_string(&file).unwrap(), text);
        assert_eq!(fs::read_dir(format!("{home}/.codex")).unwrap().count(), 1);
        fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn install_refuses_drift_before_making_a_backup() {
        let (home, env, file, options) = install_fixture("{}");
        let result = install_hooks(&options, &env, &home, 1_800_000_000, &mut |line| {
            if line.starts_with("# Codex will skip") {
                fs::write(&file, "changed").unwrap();
            }
        });
        let Err(Fail::Usage(message)) = result else {
            panic!("expected drift refusal");
        };
        assert_eq!(
            message,
            format!("{file} changed after planning. Rerun swarm hooks install")
        );
        assert_eq!(fs::read_to_string(&file).unwrap(), "changed");
        assert_eq!(fs::read_dir(format!("{home}/.codex")).unwrap().count(), 1);
        fs::remove_dir_all(home).unwrap();
    }
}
