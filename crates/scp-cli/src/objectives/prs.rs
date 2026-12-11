//! `swarm obj pr-sync`: linked pull requests read with the user's own gh, as `obj-prs.ts` reads them.

use crate::Fail;
use serde_json::{Map, Value, json};

/// the `gh pr view` fields `obj pr-sync` asks for
pub const GH_PR_FIELDS: &str =
    "number,state,isDraft,reviewDecision,statusCheckRollup,comments,reviews,headRefOid,updatedAt";

const FAILED: [&str; 6] = [
    "FAILURE",
    "ERROR",
    "TIMED_OUT",
    "CANCELLED",
    "ACTION_REQUIRED",
    "STARTUP_FAILURE",
];
const PENDING: [&str; 6] = [
    "PENDING",
    "QUEUED",
    "IN_PROGRESS",
    "WAITING",
    "REQUESTED",
    "EXPECTED",
];

fn text<'v>(value: &'v Value, key: &str) -> Option<&'v str> {
    value
        .get(key)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
}

fn outcome(check: &Value) -> &'static str {
    let status = text(check, "status");
    let word = text(check, "conclusion")
        .or_else(|| text(check, "state"))
        .map(str::to_owned)
        .or_else(|| {
            status.map(|s| {
                if s == "COMPLETED" {
                    "SUCCESS".to_owned()
                } else {
                    s.to_owned()
                }
            })
        })
        .unwrap_or_else(|| "PENDING".to_owned())
        .to_uppercase();
    if FAILED.contains(&word.as_str()) {
        "fail"
    } else if PENDING.contains(&word.as_str()) {
        "pending"
    } else {
        "pass"
    }
}

fn count(value: &Value, key: &str) -> usize {
    value.get(key).and_then(Value::as_array).map_or(0, Vec::len)
}

/// a link's standard `pr` meta from what gh reports, with the comment and review counts the signals compare
pub fn pr_meta(pr: &Value) -> Value {
    let mut meta = Map::new();
    if let Some(number) = pr.get("number").filter(|n| n.is_number()) {
        meta.insert("number".into(), number.clone());
    }
    let state = pr
        .get("state")
        .and_then(Value::as_str)
        .map(str::to_uppercase);
    let shown = match state.as_deref() {
        Some("MERGED") => Some("merged"),
        Some("CLOSED") => Some("closed"),
        Some("OPEN") if pr.get("isDraft") == Some(&Value::Bool(true)) => Some("draft"),
        Some("OPEN") => Some("open"),
        _ => None,
    };
    if let Some(shown) = shown {
        meta.insert("state".into(), Value::from(shown));
    }
    let outcomes: Vec<&str> = pr
        .get("statusCheckRollup")
        .and_then(Value::as_array)
        .map(|checks| checks.iter().map(outcome).collect())
        .unwrap_or_default();
    if !outcomes.is_empty() {
        let checks = if outcomes.contains(&"fail") {
            "fail"
        } else if outcomes.contains(&"pending") {
            "pending"
        } else {
            "pass"
        };
        meta.insert("checks".into(), Value::from(checks));
    }
    let review = match pr
        .get("reviewDecision")
        .and_then(Value::as_str)
        .map(str::to_uppercase)
        .as_deref()
    {
        Some("APPROVED") => Some("approved"),
        Some("CHANGES_REQUESTED") => Some("changes_requested"),
        Some("REVIEW_REQUIRED") => Some("pending"),
        _ => None,
    };
    if let Some(review) = review {
        meta.insert("review".into(), Value::from(review));
    }
    if let Some(sha) = text(pr, "headRefOid") {
        meta.insert("sha".into(), Value::from(sha));
    }
    if let Some(at) = text(pr, "updatedAt") {
        meta.insert("updated_at".into(), Value::from(at));
    }
    meta.insert("comments".into(), Value::from(count(pr, "comments")));
    meta.insert("reviews".into(), Value::from(count(pr, "reviews")));
    Value::Object(meta)
}

fn number(meta: &Value, key: &str) -> Option<u64> {
    meta.get(key).and_then(Value::as_u64)
}

/// the PR event a new meta reports against the last one: a failed check first, then a review, then a comment; none the first time
pub fn pr_signal(old: Option<&Value>, now: &Value) -> Option<&'static str> {
    let old = old.filter(|old| old.is_object())?;
    let (old_comments, old_reviews) = (number(old, "comments")?, number(old, "reviews")?);
    let field = |meta: &Value, key: &str| meta.get(key).cloned();
    if now.get("checks").and_then(Value::as_str) == Some("fail")
        && (old.get("checks").and_then(Value::as_str) != Some("fail")
            || field(old, "sha") != field(now, "sha"))
    {
        return Some("check_failed");
    }
    let review = field(now, "review");
    if number(now, "reviews").unwrap_or(0) > old_reviews
        || (review.is_some() && review != field(old, "review"))
    {
        return Some("review");
    }
    if number(now, "comments").unwrap_or(0) > old_comments {
        return Some("comment");
    }
    None
}

/// the meta fields `obj pr-sync` owns; a link's other meta, such as `imported`, is someone else's
const PR_KEYS: [&str; 8] = [
    "number",
    "state",
    "checks",
    "review",
    "sha",
    "updated_at",
    "comments",
    "reviews",
];

/// whether two metas say the same, so an unchanged PR writes nothing
pub fn same_meta(old: Option<&Value>, now: &Value) -> bool {
    let Some(old) = old.filter(|old| old.is_object()) else {
        return false;
    };
    PR_KEYS.iter().all(|key| old.get(key) == now.get(key))
}

/// a link's meta with the fields sync owns replaced by `now`, the rest kept
fn merged_meta(old: Option<&Value>, now: &Value) -> Value {
    let mut out: Map<String, Value> = old
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
        .filter(|(key, _)| !PR_KEYS.contains(&key.as_str()))
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect();
    for (key, value) in now.as_object().into_iter().flatten() {
        out.insert(key.clone(), value.clone());
    }
    Value::Object(out)
}

#[derive(Debug, Default)]
pub struct SyncReport {
    pub checked: usize,
    pub written: usize,
    pub signals: Vec<(String, String, &'static str)>,
    pub failed: Vec<(String, String)>,
}

impl SyncReport {
    pub fn to_json(&self) -> Value {
        json!({
            "checked": self.checked,
            "written": self.written,
            "signals": self.signals.iter().map(|(item, url, signal)| json!({"item": item, "url": url, "signal": signal})).collect::<Vec<_>>(),
            "failed": self.failed.iter().map(|(url, error)| json!({"url": url, "error": error})).collect::<Vec<_>>(),
        })
    }
}

fn params(value: Value) -> Map<String, Value> {
    value.as_object().cloned().unwrap_or_default()
}

/// the space's `pr_source` setting, which must be `gh` before `obj pr-sync` reads any pull request
pub async fn pr_source<F, R>(mut ask: F, space: &str) -> Result<Option<String>, Fail>
where
    F: FnMut(&'static str, Map<String, Value>) -> R,
    R: std::future::Future<Output = Result<Value, Fail>>,
{
    let found = ask("obj_spaces", params(json!({ "space": space }))).await?;
    Ok(found
        .get("spaces")
        .and_then(Value::as_array)
        .and_then(|spaces| spaces.first())
        .and_then(|space| space.get("settings"))
        .and_then(|settings| settings.get("pr_source"))
        .and_then(Value::as_str)
        .map(str::to_owned))
}

/// every link of an item, page by page
async fn links_of<F, R>(ask: &mut F, item: &str, page_max: Option<u64>) -> Result<Vec<Value>, Fail>
where
    F: FnMut(&'static str, Map<String, Value>) -> R,
    R: std::future::Future<Output = Result<Value, Fail>>,
{
    let mut records: Vec<Value> = Vec::new();
    let mut after: Option<String> = None;
    loop {
        let mut listed = params(json!({ "type": "link", "item": item }));
        if let Some(limit) = page_max {
            listed.insert("limit".into(), Value::from(limit));
        }
        if let Some(after) = &after {
            listed.insert("cursor".into(), Value::from(after.as_str()));
        }
        let page = ask("obj_records", listed).await?;
        records.extend(
            page.get("records")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default(),
        );
        after = text(&page, "cursor").map(str::to_owned);
        if after.is_none() {
            return Ok(records);
        }
    }
}

fn fail_text(fail: &Fail) -> String {
    match fail {
        Fail::Usage(message) => message.clone(),
        Fail::Call(error) => error.message().to_owned(),
    }
}

/// one pass over a space's PR links: reads each with `gh`, puts what changed by the link's id and its item's address (which routes the
/// read and the put to the item's home), with a signal for a new review, comment or failed check; the link's title and the meta fields sync does not own stay, read again after `gh` answers so a change made
/// meanwhile is kept
pub async fn pr_sync<F, R>(
    mut ask: F,
    space: &str,
    gh: &dyn Fn(&str) -> Result<Value, String>,
    client_id: &mut dyn FnMut() -> String,
    page_max: Option<u64>,
) -> Result<SyncReport, Fail>
where
    F: FnMut(&'static str, Map<String, Value>) -> R,
    R: std::future::Future<Output = Result<Value, Fail>>,
{
    let mut report = SyncReport::default();
    let mut cursor: Option<String> = None;
    loop {
        let mut query = params(json!({ "space": space }));
        if let Some(limit) = page_max {
            query.insert("limit".into(), Value::from(limit));
        }
        if let Some(cursor) = &cursor {
            query.insert("cursor".into(), Value::from(cursor.as_str()));
        }
        let page = ask("obj_items", query).await?;
        for item in page
            .get("items")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let linked = item
                .get("links_count")
                .and_then(Value::as_f64)
                .unwrap_or(0.0);
            let Some(id) = item.get("id").and_then(Value::as_str) else {
                continue;
            };
            if linked == 0.0 {
                continue;
            }
            let item_ref = item
                .get("address")
                .and_then(Value::as_str)
                .filter(|address| !address.is_empty())
                .unwrap_or(id);
            let records = links_of(&mut ask, item_ref, page_max).await?;
            for link in records.iter().filter(|link| {
                link.get("kind").and_then(Value::as_str) == Some("pr")
                    && link
                        .get("url")
                        .and_then(Value::as_str)
                        .is_some_and(|url| url.starts_with("https://github.com/"))
            }) {
                let url = link.get("url").and_then(Value::as_str).unwrap_or_default();
                report.checked += 1;
                let pr = match gh(url) {
                    Ok(pr) => pr,
                    Err(error) => {
                        report.failed.push((url.to_owned(), error));
                        continue;
                    }
                };
                let meta = pr_meta(&pr);
                if same_meta(link.get("meta"), &meta) {
                    continue;
                }
                let link_id = link.get("id").and_then(Value::as_str);
                let latest = match links_of(&mut ask, item_ref, page_max).await {
                    Ok(latest) => latest,
                    Err(fail) => {
                        report.failed.push((url.to_owned(), fail_text(&fail)));
                        continue;
                    }
                };
                let Some(latest) = latest.iter().find(|record| match link_id {
                    Some(link_id) => record.get("id").and_then(Value::as_str) == Some(link_id),
                    None => record.get("url").and_then(Value::as_str) == Some(url),
                }) else {
                    continue;
                };
                let old = latest.get("meta");
                if same_meta(old, &meta) {
                    continue;
                }
                let signal = pr_signal(old, &meta);
                let meta = merged_meta(old, &meta);
                let mut put = match link_id {
                    Some(link_id) => params(
                        json!({ "type": "link", "id": link_id, "item": item_ref, "meta": meta }),
                    ),
                    None => params(
                        json!({ "type": "link", "item": item_ref, "url": url, "kind": "pr", "meta": meta }),
                    ),
                };
                if let Some(signal) = signal {
                    put.insert("signal".into(), Value::from(signal));
                }
                put.insert("client_id".into(), Value::from(client_id()));
                match ask("obj_put", put).await {
                    Ok(_) => {
                        report.written += 1;
                        if let Some(signal) = signal {
                            report.signals.push((id.to_owned(), url.to_owned(), signal));
                        }
                    }
                    Err(fail) => report.failed.push((url.to_owned(), fail_text(&fail))),
                }
            }
        }
        cursor = text(&page, "cursor").map(str::to_owned);
        if cursor.is_none() {
            break;
        }
    }
    Ok(report)
}
