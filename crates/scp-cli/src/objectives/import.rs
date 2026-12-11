//! `swarm obj import-ledger`: a feature ledger and a lane roster as objectives, as `obj-import.ts` reads and writes them.

use crate::Fail;
use regex::Regex;
use scp_mcp::client::CallError;
use scp_mcp::objectives::link_kind;
use scp_mcp::tools::js_trim;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

const TITLE_CHARS: usize = 120;
const LINKS_MAX: usize = 32;
const LOOKUP_KEYS: usize = 50;
/// the page size objectives listings ask for when the host reported no lower `objPageMax`
pub const PAGE_MAX: u64 = 200;

fn re(pattern: &str) -> Regex {
    Regex::new(pattern).expect("a valid pattern")
}

static GLYPH_RUN: LazyLock<Regex> = LazyLock::new(|| {
    re(
        r"^((?:\(done\)\s*)?)((?:(?:💡|🧭|🛠\x{FE0F}?|✅|🐛|🐞|⏸\x{FE0F}?|🅿\x{FE0F}?|👤|📦|🚚|🗂\x{FE0F}?|⚠\x{FE0F}?|🔴|🔎|🔁|🧪|📊|⏳|ℹ\x{FE0F}?|🛒|🧹|💲|❗|🔧)\s*(?:→\s*)?)+)",
    )
});
static GLYPH: LazyLock<Regex> = LazyLock::new(|| re("💡|🧭|🛠|✅|🐛|🐞|⏸|🅿|👤"));
static DATED: LazyLock<Regex> =
    LazyLock::new(|| re(r"^(?:[0-9]{4}-[0-9]{2}-[0-9]{2}|[0-9]{2}-[0-9]{2})(?-u:\b)"));
static FULL_DATE: LazyLock<Regex> =
    LazyLock::new(|| re(r"(?-u:\b)([0-9]{4}-[0-9]{2}-[0-9]{2})(?-u:\b)"));
static LANE: LazyLock<Regex> =
    LazyLock::new(|| re(r"(?-u:\b)[Ll]ane:?\s+`?([a-z0-9][a-z0-9]*(?:-[a-z0-9]+)+)`?"));
static URL: LazyLock<Regex> = LazyLock::new(|| re(r#"https?://[^\s)<>\]"'`]+[^\s)<>\]"'`.,;:]"#));
static REPO_REF: LazyLock<Regex> =
    LazyLock::new(|| re(r"(?-u:\b)([a-z0-9][a-z0-9-]*) #([0-9]+)(?-u:\b)"));
static HEADING: LazyLock<Regex> = LazyLock::new(|| re(r"^(#{2,6})\s+(.+?)\s*$"));
static CONTINUED: LazyLock<Regex> = LazyLock::new(|| re(r"^\s+\S"));
static BOLD: LazyLock<Regex> = LazyLock::new(|| re(r"^(?:\([^)]{0,40}\)\s*)?\*\*(.+?)\*\*"));
static CLAUSE: LazyLock<Regex> = LazyLock::new(|| re(r"^(.+?)(?:: | — | - |\. |$)"));
static NOT_STARTED: LazyLock<Regex> = LazyLock::new(|| re(r"(?i)not started"));
static FOOTER: LazyLock<Regex> = LazyLock::new(|| {
    re(r"\n\n<!-- scp-import (.+?) line ([0-9]+) sha ([0-9a-f]{12}) links ([0-9a-f]{8}) -->\z")
});

/// a status glyph's state, project status and label
fn glyph_map(glyph: &str) -> (&'static str, &'static str, Option<&'static str>) {
    match glyph {
        "💡" => ("backlog", "backlog", None),
        "🧭" => ("triage", "backlog", Some("owner-direction")),
        "🛠" => ("in_progress", "in_progress", None),
        "✅" => ("done", "completed", None),
        "🐛" | "🐞" => ("in_progress", "in_progress", Some("bug")),
        "⏸" | "🅿" => ("blocked", "paused", None),
        _ => ("blocked", "paused", Some("waiting-on-owner")),
    }
}

/// a title on one line, at most TITLE_CHARS characters
pub fn cut_title(raw: &str) -> String {
    let title = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    let title = js_trim(&title);
    let chars: Vec<char> = title.chars().collect();
    if chars.len() > TITLE_CHARS {
        format!("{}...", chars[..TITLE_CHARS - 3].iter().collect::<String>())
    } else {
        title.to_owned()
    }
}

/// the title an entry shows: its first bold run, else its first clause
pub fn entry_title(rest: &str) -> String {
    if let Some(bold) = BOLD.captures(rest) {
        return cut_title(&bold[1]);
    }
    let clause = CLAUSE
        .captures(rest)
        .map_or(rest.to_owned(), |c| c[1].to_owned());
    cut_title(&clause)
}

/// the links an entry names: its URLs, and `<repo> #N` for a repo `repos` maps to owner/name
pub fn entry_links(text: &str, repos: &HashMap<String, String>) -> Vec<String> {
    let mut links: Vec<String> = Vec::new();
    let mut add = |url: String| {
        if !links.contains(&url) && links.len() < LINKS_MAX {
            links.push(url);
        }
    };
    for found in URL.find_iter(text) {
        add(found.as_str().to_owned());
    }
    for found in REPO_REF.captures_iter(text) {
        if let Some(repo) = repos.get(&found[1]) {
            add(format!("https://github.com/{repo}/pull/{}", &found[2]));
        }
    }
    links
}

#[derive(Debug, Clone, PartialEq)]
pub struct LedgerEntry {
    pub line: usize,
    pub section: String,
    pub topic: bool,
    pub glyph: String,
    pub kind: &'static str,
    pub state: String,
    pub status: String,
    pub labels: Vec<String>,
    pub title: String,
    pub text: String,
    pub date: Option<String>,
    pub lane: Option<String>,
    pub links: Vec<String>,
}

pub struct LedgerParse {
    pub topics: Vec<(String, usize)>,
    pub entries: Vec<LedgerEntry>,
    pub skipped: usize,
}

/// the ledger's topics and feature entries; dated log lines and other glyphs are skipped
pub fn parse_ledger(text: &str, repos: &HashMap<String, String>) -> LedgerParse {
    let lines: Vec<&str> = text.split('\n').collect();
    let mut topics = Vec::new();
    let mut entries = Vec::new();
    let mut skipped = 0;
    let mut section = String::new();
    let mut topic = false;
    let mut section_date: Option<String> = None;
    let mut at = 0;
    while at < lines.len() {
        let line = lines[at];
        if let Some(heading) = HEADING.captures(line) {
            section = heading[2].to_owned();
            topic = !DATED.is_match(&section);
            section_date = FULL_DATE
                .captures(&section)
                .map(|c| c[1].to_owned())
                .or(if topic { section_date } else { None });
            if topic {
                topics.push((section.clone(), at + 1));
            }
            at += 1;
            continue;
        }
        let Some(first) = line.strip_prefix("- ") else {
            at += 1;
            continue;
        };
        let mut end = at + 1;
        while end < lines.len() && CONTINUED.is_match(lines[end]) {
            end += 1;
        }
        let body = lines[at..end].join("\n")[2..].to_owned();
        let run = GLYPH_RUN.captures(first);
        let mut glyphs: Vec<String> = run
            .as_ref()
            .map(|run| {
                GLYPH
                    .find_iter(&run[2])
                    .map(|g| g.as_str().to_owned())
                    .collect()
            })
            .unwrap_or_default();
        if run.as_ref().is_some_and(|run| !run[1].is_empty()) {
            glyphs.push("✅".into());
        }
        let rest = run.as_ref().map_or(first, |run| &first[run[0].len()..]);
        if glyphs.is_empty() || DATED.is_match(rest) {
            skipped += 1;
            at = end;
            continue;
        }
        let glyph = glyphs[glyphs.len() - 1].clone();
        let (state, status, _) = glyph_map(&glyph);
        let date = FULL_DATE
            .captures(first)
            .map(|c| c[1].to_owned())
            .or_else(|| section_date.clone());
        let lane = LANE.captures(&body).map(|c| c[1].to_owned());
        let mut labels: Vec<String> = Vec::new();
        for g in &glyphs {
            if let Some(label) = glyph_map(g).2
                && !labels.iter().any(|l| l == label)
            {
                labels.push(label.to_owned());
            }
        }
        let triage = glyph == "💡" && (NOT_STARTED.is_match(&body) || date.is_none());
        entries.push(LedgerEntry {
            line: at + 1,
            section: section.clone(),
            topic,
            glyph,
            kind: if lane.is_some() { "project" } else { "issue" },
            state: if triage { "triage" } else { state }.to_owned(),
            status: status.to_owned(),
            labels,
            title: entry_title(rest),
            links: entry_links(&body, repos),
            text: body,
            date,
            lane,
        });
        at = end;
    }
    LedgerParse {
        topics,
        entries,
        skipped,
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct RosterRow {
    pub line: usize,
    pub lane: String,
    pub slice: String,
    pub branch: String,
    pub status: String,
    pub state: &'static str,
    pub progress: &'static str,
    pub health: Option<&'static str>,
}

fn word_in(text: &str, words: &[&str], case_insensitive: bool) -> bool {
    let pattern = format!(
        r"{}(?-u:\b)(?:{})(?-u:\b)",
        if case_insensitive { "(?i)" } else { "" },
        words.join("|")
    );
    re(&pattern).is_match(text)
}

/// a roster row's status cell as a project status, and a health when it reads as stuck
pub fn roster_progress(status: &str) -> (&'static str, &'static str, Option<&'static str>) {
    if word_in(status, &["BROKEN", "parked"], true) {
        return ("blocked", "paused", Some("off_track"));
    }
    if re(r"^(?:MERGED|done|DONE)(?-u:\b)").is_match(status) || word_in(status, &["MERGED"], false)
    {
        return ("done", "completed", None);
    }
    if word_in(status, &["READY", "in CI"], false) {
        return ("in_review", "paused", None);
    }
    ("in_progress", "in_progress", None)
}

pub struct RosterParse {
    pub title: String,
    pub rows: Vec<RosterRow>,
    pub notes: Vec<String>,
}

/// a roster's rows and the free text between them
pub fn parse_roster(text: &str) -> RosterParse {
    let title = re(r"(?m)^#\s+(.+)$")
        .captures(text)
        .map_or("Roster".to_owned(), |c| js_trim(&c[1]).to_owned());
    let mut rows = Vec::new();
    let mut notes = Vec::new();
    for (at, line) in text.split('\n').enumerate() {
        if !line.starts_with('|') {
            if !js_trim(line).is_empty() && !line.starts_with("# ") {
                notes.push(line.to_owned());
            }
            continue;
        }
        let inner = &line[1..if line.ends_with('|') && line.len() > 1 {
            line.len() - 1
        } else {
            line.len()
        }];
        let cells: Vec<String> = inner.split('|').map(|c| js_trim(c).to_owned()).collect();
        if cells.len() < 4
            || cells[0] == "lane"
            || (!cells[0].is_empty() && cells[0].bytes().all(|b| b == b'-'))
        {
            continue;
        }
        let status = cells[3..].join(" | ");
        let (state, progress, health) = roster_progress(&status);
        rows.push(RosterRow {
            line: at + 1,
            lane: cells[0].clone(),
            slice: cells[1].clone(),
            branch: cells[2].clone(),
            status,
            state,
            progress,
            health,
        });
    }
    RosterParse { title, rows, notes }
}

#[derive(Debug, Clone, PartialEq)]
pub struct PlannedItem {
    pub space: String,
    pub ext_key: String,
    /// the key an earlier import may have given the same row: a lane's key once spelled each UTF-16 unit outside the key's characters as `-`
    pub legacy_key: Option<String>,
    /// with a legacy key, the lane the row stands for: an item under either key is the row's own only when its title names this lane
    pub lane: Option<String>,
    pub kind: &'static str,
    pub title: String,
    pub body: String,
    pub state: String,
    pub status: String,
    pub labels: Vec<String>,
    pub created_at: Option<String>,
    pub parent: Option<String>,
    pub initiatives: Vec<String>,
    pub links: Vec<String>,
    pub health: Option<String>,
    pub source: String,
    pub line: usize,
    pub sha: String,
    pub links_sha: String,
}

impl PlannedItem {
    /// as `planImport` returns it, for the goldens
    pub fn to_json(&self) -> Value {
        let mut out = json!({
            "space": self.space,
            "ext_key": self.ext_key,
            "kind": self.kind,
            "title": self.title,
            "progress": { "state": self.state, "status": self.status },
            "labels": self.labels,
            "created_at": self.created_at,
            "parent": self.parent,
            "initiatives": self.initiatives,
            "links": self.links,
            "health": self.health,
            "source": self.source,
            "line": self.line,
            "body": self.body,
            "sha": self.sha,
            "links_sha": self.links_sha,
        });
        if let Some(legacy) = &self.legacy_key {
            out["legacy_key"] = Value::from(legacy.as_str());
        }
        if let Some(lane) = &self.lane {
            out["lane"] = Value::from(lane.as_str());
        }
        out
    }

    fn progress(&self) -> &str {
        if self.kind == "issue" {
            &self.state
        } else {
            &self.status
        }
    }
}

pub struct ImportPlan {
    pub space: String,
    pub roster_space: String,
    pub items: Vec<PlannedItem>,
    pub skipped: usize,
}

fn hex(text: &str, n: usize) -> String {
    let digest = Sha256::digest(text.as_bytes());
    let full: String = digest.iter().map(|b| format!("{b:02x}")).collect();
    full[..n].to_owned()
}

/// the fingerprint an import keeps in an item's body: what it wrote, so a later run tells its own text from a person's edit
pub fn import_sha(kind: &str, title: &str, text: &str, state: &str, status: &str) -> String {
    let progress = if kind == "issue" { state } else { status };
    let fields = serde_json::to_string(&json!([title, text, progress])).unwrap_or_default();
    hex(&fields, 12)
}

/// the fingerprint of what an import writes beside the item: its links and its health
pub fn links_sha(links: &[String], health: Option<&str>) -> String {
    hex(
        &serde_json::to_string(&json!([links, health])).unwrap_or_default(),
        8,
    )
}

/// an imported item's body: the source text, then the footer that names its source and fingerprints
pub fn import_body(text: &str, source: &str, line: usize, sha: &str, links: &str) -> String {
    format!("{text}\n\n<!-- scp-import {source} line {line} sha {sha} links {links} -->")
}

/// an imported body split into its text and the fingerprints its footer holds
pub fn split_import_body(body: &str) -> (&str, Option<&str>, Option<&str>) {
    match FOOTER.captures(body) {
        Some(footer) => (
            &body[..footer.get(0).map_or(body.len(), |m| m.start())],
            footer.get(3).map(|m| m.as_str()),
            footer.get(4).map(|m| m.as_str()),
        ),
        None => (body, None, None),
    }
}

struct Fields<'a> {
    ext_key: String,
    kind: &'static str,
    title: String,
    text: String,
    state: &'a str,
    status: &'a str,
    labels: Vec<String>,
    created_at: Option<String>,
    parent: Option<String>,
    initiatives: Vec<String>,
    links: Vec<String>,
    health: Option<String>,
    source: &'a str,
    line: usize,
}

fn item(space: &str, f: Fields) -> PlannedItem {
    let sha = import_sha(f.kind, &f.title, &f.text, f.state, f.status);
    let links = links_sha(&f.links, f.health.as_deref());
    PlannedItem {
        space: space.to_owned(),
        body: import_body(&f.text, f.source, f.line, &sha, &links),
        links_sha: links,
        ext_key: f.ext_key,
        legacy_key: None,
        lane: None,
        kind: f.kind,
        title: f.title,
        state: f.state.to_owned(),
        status: f.status.to_owned(),
        labels: f.labels,
        created_at: f.created_at,
        parent: f.parent,
        initiatives: f.initiatives,
        links: f.links,
        health: f.health,
        source: f.source.to_owned(),
        line: f.line,
        sha,
    }
}

/// keys unique per space: a repeat gets `.2`, `.3`...
#[derive(Default)]
struct Keyer(HashMap<String, usize>);

impl Keyer {
    fn key(&mut self, base: String) -> String {
        let n = self.0.entry(base.clone()).or_insert(0);
        *n += 1;
        if *n == 1 { base } else { format!("{base}.{n}") }
    }
}

pub struct Source<'a> {
    pub text: &'a str,
    pub source: &'a str,
}

fn lane_key(lane: &str) -> String {
    lane.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || "._:/#-".contains(c) {
                c
            } else {
                '-'
            }
        })
        .collect()
}

/// a lane's key as earlier imports spelled it: one `-` for each UTF-16 unit outside the key's characters
fn legacy_lane_key(lane: &str) -> String {
    lane.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || "._:/#-".contains(c) {
                c.to_string()
            } else {
                "-".repeat(c.len_utf16())
            }
        })
        .collect()
}

/// what an import writes: an initiative and a project per topic, an issue or a sub-project per entry, the roster's lanes as projects
pub fn plan_import(
    ledger: Option<Source>,
    roster: Option<Source>,
    space: &str,
    roster_space: &str,
    repos: &HashMap<String, String>,
) -> ImportPlan {
    let mut items: Vec<PlannedItem> = Vec::new();
    let mut skipped = 0;
    if let Some(ledger) = ledger {
        let parsed = parse_ledger(ledger.text, repos);
        skipped = parsed.skipped;
        let mut keys = Keyer::default();
        let mut containers: HashMap<String, String> = HashMap::new();
        let open_topics: HashSet<String> = parsed
            .entries
            .iter()
            .filter(|e| e.state != "done")
            .map(|e| {
                if e.topic {
                    e.section.clone()
                } else {
                    String::new()
                }
            })
            .collect();
        for entry in &parsed.entries {
            let name = if entry.topic {
                entry.section.clone()
            } else {
                String::new()
            };
            let topic_line = if entry.topic {
                parsed
                    .topics
                    .iter()
                    .find(|(title, _)| *title == entry.section)
                    .map_or(entry.line, |(_, line)| *line)
            } else {
                entry.line
            };
            let parent = match containers.get(&name) {
                Some(project) => project.clone(),
                None => {
                    let open = open_topics.contains(&name);
                    let status = if open { "in_progress" } else { "completed" };
                    let id = hex(&name, 16);
                    let initiative = entry.topic.then(|| keys.key(format!("ledger:init:{id}")));
                    let project = keys.key(format!(
                        "ledger:topic:{}",
                        if entry.topic { id.as_str() } else { "dated" }
                    ));
                    if let Some(initiative) = &initiative {
                        items.push(item(
                            space,
                            Fields {
                                ext_key: initiative.clone(),
                                kind: "initiative",
                                title: entry_title(&entry.section),
                                text: entry.section.clone(),
                                state: "in_progress",
                                status,
                                labels: Vec::new(),
                                created_at: None,
                                parent: None,
                                initiatives: Vec::new(),
                                links: Vec::new(),
                                health: None,
                                source: ledger.source,
                                line: topic_line,
                            },
                        ));
                    }
                    items.push(item(
                        space,
                        Fields {
                            ext_key: project.clone(),
                            kind: "project",
                            title: if entry.topic {
                                entry_title(&entry.section)
                            } else {
                                "Ledger entries outside a topic".into()
                            },
                            text: if entry.topic {
                                entry.section.clone()
                            } else {
                                "Feature entries the ledger keeps outside its topic headings."
                                    .into()
                            },
                            state: "in_progress",
                            status,
                            labels: Vec::new(),
                            created_at: None,
                            parent: None,
                            initiatives: initiative.into_iter().collect(),
                            links: Vec::new(),
                            health: None,
                            source: ledger.source,
                            line: topic_line,
                        },
                    ));
                    containers.insert(name, project.clone());
                    project
                }
            };
            let base = format!(
                "{}|{}|{}",
                entry.kind,
                entry.section,
                entry.title.to_lowercase()
            );
            items.push(item(
                space,
                Fields {
                    ext_key: keys.key(format!("ledger:{}", hex(&base, 16))),
                    kind: entry.kind,
                    title: entry.title.clone(),
                    text: entry.text.clone(),
                    state: &entry.state,
                    status: &entry.status,
                    labels: entry.labels.clone(),
                    created_at: entry.date.as_ref().map(|d| format!("{d}T00:00:00Z")),
                    parent: Some(parent),
                    initiatives: Vec::new(),
                    links: entry.links.clone(),
                    health: None,
                    source: ledger.source,
                    line: entry.line,
                },
            ));
        }
    }
    if let Some(roster) = roster {
        let parsed = parse_roster(roster.text);
        let mut keys = Keyer::default();
        let mut legacy_keys = Keyer::default();
        let initiative = keys.key("roster:init".into());
        legacy_keys.key("roster:init".into());
        let open = parsed.rows.iter().any(|row| row.progress != "completed");
        let mut text = vec![parsed.title.clone()];
        text.extend(parsed.notes.iter().cloned());
        items.push(item(
            roster_space,
            Fields {
                ext_key: initiative.clone(),
                kind: "initiative",
                title: entry_title(&parsed.title),
                text: text.join("\n\n"),
                state: "in_progress",
                status: if open { "in_progress" } else { "completed" },
                labels: Vec::new(),
                created_at: None,
                parent: None,
                initiatives: Vec::new(),
                links: Vec::new(),
                health: None,
                source: roster.source,
                line: 1,
            },
        ));
        let pr = re("#([0-9]+)");
        let branch_ok = re(r"^[A-Za-z0-9._/-]+$");
        for row in &parsed.rows {
            let mut links: Vec<String> = Vec::new();
            if let Some(repo) = repos.get("scp") {
                for found in pr.captures_iter(&row.status) {
                    let url = format!("https://github.com/{repo}/pull/{}", &found[1]);
                    if !links.contains(&url) {
                        links.push(url);
                    }
                }
            }
            if branch_ok.is_match(&row.branch) && row.branch.contains('/') {
                links.push(format!("scp:branch/{}", row.branch));
            }
            let ext_key = keys.key(format!("roster:{}", lane_key(&row.lane)));
            let legacy = legacy_keys.key(format!("roster:{}", legacy_lane_key(&row.lane)));
            let mut planned = item(
                roster_space,
                Fields {
                    ext_key: ext_key.clone(),
                    kind: "project",
                    title: cut_title(&format!("{}: {}", row.lane, row.slice)),
                    text: format!(
                        "- slice: {}\n- branch: {}\n- status: {}",
                        row.slice, row.branch, row.status
                    ),
                    state: row.state,
                    status: row.progress,
                    labels: Vec::new(),
                    created_at: None,
                    parent: None,
                    initiatives: vec![initiative.clone()],
                    links,
                    health: row.health.map(str::to_owned),
                    source: roster.source,
                    line: row.line,
                },
            );
            if legacy != ext_key {
                planned.legacy_key = Some(legacy);
                planned.lane = Some(row.lane.clone());
            }
            items.push(planned);
        }
    }
    ImportPlan {
        space: space.to_owned(),
        roster_space: roster_space.to_owned(),
        items,
        skipped,
    }
}

/// the plan as the dry run prints it: one row per item, then totals
pub fn plan_lines(plan: &ImportPlan) -> Vec<String> {
    let (mut initiatives, mut projects, mut issues) = (0, 0, 0);
    let mut lines: Vec<String> = plan
        .items
        .iter()
        .map(|row| {
            match row.kind {
                "initiative" => initiatives += 1,
                "project" => projects += 1,
                _ => issues += 1,
            }
            let labels = if row.labels.is_empty() {
                String::new()
            } else {
                format!(" [{}]", row.labels.join(","))
            };
            let links = if row.links.is_empty() {
                String::new()
            } else {
                format!("  ({} links)", row.links.len())
            };
            format!(
                "{:>5}  {:<10}  {:<11}  {}  {}{labels}{links}",
                row.line,
                row.kind,
                row.progress(),
                row.ext_key,
                row.title
            )
        })
        .collect();
    lines.push(format!(
        "{} items: {initiatives} initiatives, {projects} projects, {issues} issues; {} log lines skipped",
        plan.items.len(),
        plan.skipped
    ));
    lines
}

#[derive(Debug, Default, Clone, PartialEq)]
pub struct ImportReport {
    pub created: Vec<String>,
    pub updated: Vec<String>,
    pub unchanged: Vec<String>,
    pub conflicts: Vec<(String, String)>,
    pub failed: Vec<(String, String)>,
}

impl ImportReport {
    pub fn to_json(&self) -> Value {
        json!({
            "created": self.created,
            "updated": self.updated,
            "unchanged": self.unchanged,
            "conflicts": self.conflicts.iter().map(|(k, i)| json!({"ext_key": k, "item": i})).collect::<Vec<_>>(),
            "failed": self.failed.iter().map(|(k, e)| json!({"ext_key": k, "error": e})).collect::<Vec<_>>(),
        })
    }
}

/// what an applied import did, as lines
pub fn report_lines(report: &ImportReport) -> Vec<String> {
    let mut lines: Vec<String> = report
        .conflicts
        .iter()
        .map(|(key, item)| {
            format!("conflict {key}: {item} changed since it was imported; left as it is")
        })
        .collect();
    lines.extend(
        report
            .failed
            .iter()
            .map(|(key, error)| format!("failed {key}: {error}")),
    );
    lines.push(format!(
        "{} created, {} updated, {} unchanged, {} conflicts, {} failed",
        report.created.len(),
        report.updated.len(),
        report.unchanged.len(),
        report.conflicts.len(),
        report.failed.len()
    ));
    lines
}

fn error_text(fail: &Fail) -> String {
    match fail {
        Fail::Usage(message) => message.clone(),
        Fail::Call(CallError::Relay { code, message, .. }) => format!("{code}: {message}"),
        Fail::Call(error) => error.message().to_owned(),
    }
}

fn not_found(fail: &Fail) -> bool {
    matches!(fail, Fail::Call(CallError::Relay { code, .. }) if code == "not_found")
}

fn params(value: Value) -> Map<String, Value> {
    value.as_object().cloned().unwrap_or_default()
}

fn text_of<'v>(value: &'v Value, key: &str) -> Option<&'v str> {
    value.get(key).and_then(Value::as_str)
}

/// what an import writes beside an item: the links it does not have yet (`present`), and a status update with its health
fn besides(row: &PlannedItem, item: &str, present: &HashSet<String>) -> Vec<Value> {
    let mut ops: Vec<Value> = row
        .links
        .iter()
        .filter(|url| !present.contains(*url))
        .map(|url| json!({ "method": "obj_put", "params": { "type": "link", "item": item, "url": url, "kind": link_kind(url), "meta": { "imported": row.source } } }))
        .collect();
    if let Some(health) = &row.health {
        ops.push(json!({ "method": "obj_put", "params": { "type": "update", "item": item, "health": health, "body": format!("imported from {}", row.source) } }));
    }
    ops
}

/// what an import cannot tell apart: entries that share a key (the first and its `.2`, `.3`... repeats) once one of them would change
pub const AMBIGUOUS: &str = "entries that share this key changed, moved or were added before it, so which item is which is unclear; left for a person";

/// what an import cannot tell apart: a lane whose current and earlier keys hold two items, both or neither of which name the lane
pub const TWO_KEYS: &str = "this lane's key and its earlier key hold two items, and both or neither name the lane, so which is its item is unclear; left for a person";

/// whether an item's title names a lane, as an import titles it: `<lane>: <slice>`, cut to the title's length
fn names_lane(title: &str, lane: &str) -> bool {
    let named = format!("{}:", lane.split_whitespace().collect::<Vec<_>>().join(" "));
    title.starts_with(&named)
        || title
            .strip_suffix("...")
            .is_some_and(|cut| named.starts_with(cut))
}

/// the space and key of every planned row in a repeated group whose items cannot be matched to its entries: a repeat's key follows the
/// order of its entries, so when any member's imported text differs from the entry planned under its key, the entries may have moved.
/// A lone row counts as a group when an item of its `.2` repeat exists (`repeated`): an entry before it may have gone.
fn ambiguous_repeats(
    plan: &ImportPlan,
    existing: &HashMap<(String, String), Value>,
    repeated: &HashSet<(String, String)>,
) -> HashSet<(String, String)> {
    let planned: HashSet<(&str, &str)> = plan
        .items
        .iter()
        .map(|row| (row.space.as_str(), row.ext_key.as_str()))
        .collect();
    let mut groups: Vec<((&str, &str), Vec<&PlannedItem>)> = Vec::new();
    for row in &plan.items {
        let base = row.ext_key.rsplit_once('.').and_then(|(base, n)| {
            let repeat = n.bytes().all(|b| b.is_ascii_digit())
                && !n.starts_with('0')
                && n.parse::<u64>().is_ok_and(|n| n >= 2);
            (repeat && planned.contains(&(row.space.as_str(), base))).then_some(base)
        });
        let group = (row.space.as_str(), base.unwrap_or(&row.ext_key));
        match groups.iter_mut().find(|(key, _)| *key == group) {
            Some((_, rows)) => rows.push(row),
            None => groups.push((group, vec![row])),
        }
    }
    let mut out = HashSet::new();
    for (_, rows) in groups.iter().filter(|(_, rows)| {
        rows.len() > 1
            || rows
                .first()
                .is_some_and(|row| repeated.contains(&(row.space.clone(), row.ext_key.clone())))
    }) {
        let moved = rows.iter().any(|row| {
            existing
                .get(&(row.space.clone(), row.ext_key.clone()))
                .is_some_and(|had| {
                    split_import_body(text_of(had, "body").unwrap_or_default()).1
                        != Some(row.sha.as_str())
                })
        });
        if moved {
            out.extend(
                rows.iter()
                    .map(|row| (row.space.clone(), row.ext_key.clone())),
            );
        }
    }
    out
}

/// writes a plan: creates what is missing, updates what only this import changed, leaves a person's edits and reports them as conflicts,
/// and leaves repeated entries it cannot match to their items as conflicts too
pub async fn apply_import<F, R>(
    plan: &ImportPlan,
    mut ask: F,
    client_id: &mut dyn FnMut() -> String,
    page_max: Option<u64>,
) -> Result<ImportReport, Fail>
where
    F: FnMut(&'static str, Map<String, Value>) -> R,
    R: std::future::Future<Output = Result<Value, Fail>>,
{
    let mut report = ImportReport::default();
    let mut ids: HashMap<String, String> = HashMap::new();
    let mut existing: HashMap<(String, String), Value> = HashMap::new();
    let mut repeated: HashSet<(String, String)> = HashSet::new();
    let mut undecided: HashSet<(String, String)> = HashSet::new();
    let planned: HashSet<(&str, String)> = plan
        .items
        .iter()
        .map(|row| (row.space.as_str(), row.ext_key.clone()))
        .collect();
    let mut spaces: Vec<&str> = Vec::new();
    for row in &plan.items {
        if !spaces.contains(&row.space.as_str()) {
            spaces.push(&row.space);
        }
    }
    for space in spaces {
        let labels: Vec<String> = match ask("obj_spaces", params(json!({ "space": space }))).await {
            Ok(found) => found
                .get("spaces")
                .and_then(Value::as_array)
                .and_then(|spaces| spaces.first())
                .and_then(|space| space.get("labels"))
                .and_then(Value::as_array)
                .map(|labels| {
                    labels
                        .iter()
                        .filter_map(|l| text_of(l, "name"))
                        .map(str::to_lowercase)
                        .collect()
                })
                .unwrap_or_default(),
            Err(fail) if not_found(&fail) => {
                let slug = space.rsplit('/').next().unwrap_or(space);
                let org = space.contains('/')
                    && !space.starts_with("local/")
                    && !space.starts_with("me/");
                let key: String = slug
                    .to_uppercase()
                    .chars()
                    .filter(|c| c.is_ascii_alphanumeric())
                    .skip_while(char::is_ascii_digit)
                    .take(10)
                    .collect();
                let mut create = params(json!({
                    "slug": slug,
                    "key": if key.is_empty() { "IMPORT".to_owned() } else { key },
                }));
                if org {
                    create.insert("org".into(), Value::Bool(true));
                }
                ask("obj_space_create", create).await?;
                Vec::new()
            }
            Err(fail) => return Err(fail),
        };
        let mut wanted: Vec<&str> = Vec::new();
        for row in plan.items.iter().filter(|row| row.space == space) {
            for label in &row.labels {
                if !wanted.contains(&label.as_str()) {
                    wanted.push(label);
                }
            }
        }
        for name in wanted {
            if !labels.contains(&name.to_lowercase()) {
                ask(
                    "obj_put",
                    params(json!({ "type": "label", "space": space, "name": name, "client_id": client_id() })),
                )
                .await?;
            }
        }
        let rows: Vec<&PlannedItem> = plan.items.iter().filter(|row| row.space == space).collect();
        let lone: Vec<&PlannedItem> = rows
            .iter()
            .filter(|row| !planned.contains(&(space, format!("{}.2", row.ext_key))))
            .copied()
            .collect();
        let siblings: Vec<Vec<String>> = lone
            .iter()
            .map(|row| {
                std::iter::once(&row.ext_key)
                    .chain(&row.legacy_key)
                    .map(|key| format!("{key}.2"))
                    .collect()
            })
            .collect();
        let mut keys: Vec<&str> = rows.iter().map(|row| row.ext_key.as_str()).collect();
        keys.extend(rows.iter().filter_map(|row| row.legacy_key.as_deref()));
        keys.extend(siblings.iter().flatten().map(String::as_str));
        let mut found: HashMap<String, Value> = HashMap::new();
        for chunk in keys.chunks(LOOKUP_KEYS) {
            let mut cursor: Option<String> = None;
            loop {
                let mut query = params(json!({
                    "space": space,
                    "filter": { "field": "ext_key", "op": "in", "value": chunk },
                    "fields": ["body"],
                    "include_archived": true,
                }));
                if let Some(limit) = page_max {
                    query.insert("limit".into(), Value::from(limit));
                }
                if let Some(cursor) = &cursor {
                    query.insert("cursor".into(), Value::from(cursor.as_str()));
                }
                let page = ask("obj_items", query).await?;
                for row in page
                    .get("items")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                {
                    if let Some(key) = text_of(row, "ext_key").filter(|k| !k.is_empty()) {
                        found.insert(key.to_owned(), row.clone());
                    }
                }
                cursor = text_of(&page, "cursor")
                    .filter(|c| !c.is_empty())
                    .map(str::to_owned);
                if cursor.is_none() {
                    break;
                }
            }
        }
        for row in rows {
            let current = found.get(&row.ext_key);
            let earlier = row.legacy_key.as_ref().and_then(|legacy| found.get(legacy));
            let mut had = current.or(earlier);
            if let (Some(current), Some(earlier)) = (current, earlier)
                && text_of(current, "id") != text_of(earlier, "id")
            {
                let lane = row.lane.as_deref().unwrap_or_default();
                let named: Vec<&Value> = [current, earlier]
                    .into_iter()
                    .filter(|candidate| {
                        names_lane(text_of(candidate, "title").unwrap_or_default(), lane)
                    })
                    .collect();
                had = (named.len() == 1).then(|| named[0]);
                if had.is_none() {
                    undecided.insert((space.to_owned(), row.ext_key.clone()));
                }
            }
            if let Some(had) = had {
                existing.insert((space.to_owned(), row.ext_key.clone()), had.clone());
            }
        }
        for (row, sibling) in lone.iter().zip(&siblings) {
            if sibling.iter().any(|key| found.contains_key(key)) {
                repeated.insert((space.to_owned(), row.ext_key.clone()));
            }
        }
    }
    let ambiguous = ambiguous_repeats(plan, &existing, &repeated);
    for row in &plan.items {
        let progress_key = if row.kind == "issue" {
            "state"
        } else {
            "status"
        };
        let had = existing.get(&(row.space.clone(), row.ext_key.clone()));
        if undecided.contains(&(row.space.clone(), row.ext_key.clone())) {
            report
                .failed
                .push((row.ext_key.clone(), TWO_KEYS.to_owned()));
            continue;
        }
        if ambiguous.contains(&(row.space.clone(), row.ext_key.clone())) {
            match had {
                Some(had) => {
                    let id = text_of(had, "id").unwrap_or_default().to_owned();
                    ids.insert(row.ext_key.clone(), id.clone());
                    report.conflicts.push((row.ext_key.clone(), id));
                }
                None => report
                    .failed
                    .push((row.ext_key.clone(), AMBIGUOUS.to_owned())),
            }
            continue;
        }
        let result: Result<(), Fail> = async {
            if let Some(had) = had {
                let id = text_of(had, "id").unwrap_or_default().to_owned();
                ids.insert(row.ext_key.clone(), id.clone());
                let (text, sha, links) =
                    split_import_body(text_of(had, "body").unwrap_or_default());
                if sha == Some(row.sha.as_str()) && links == Some(row.links_sha.as_str()) {
                    report.unchanged.push(row.ext_key.clone());
                    return Ok(());
                }
                let now = import_sha(
                    text_of(had, "kind").unwrap_or_default(),
                    text_of(had, "title").unwrap_or_default(),
                    text,
                    text_of(had, "state").unwrap_or_default(),
                    text_of(had, "status").unwrap_or_default(),
                );
                if sha != Some(now.as_str()) {
                    report.conflicts.push((row.ext_key.clone(), id));
                    return Ok(());
                }
                let set = if sha == Some(row.sha.as_str()) {
                    let footer = row
                        .body
                        .rfind("\n\n<!-- scp-import ")
                        .map_or("", |at| &row.body[at..]);
                    params(json!({ "body": format!("{text}{footer}") }))
                } else {
                    let mut set = params(json!({ "title": row.title, "body": row.body }));
                    set.insert(progress_key.into(), Value::from(row.progress()));
                    if !row.labels.is_empty() {
                        set.insert("labels".into(), Value::from(row.labels.clone()));
                    }
                    set
                };
                let mut update = params(json!({ "item": id, "set": set }));
                if let Some(version) = had.get("version").filter(|v| !v.is_null()) {
                    update.insert("if_version".into(), version.clone());
                }
                let mut ops = vec![json!({ "method": "obj_update", "params": update })];
                let relinked = links != Some(row.links_sha.as_str());
                let mut present: HashSet<String> = HashSet::new();
                if !row.links.is_empty() || relinked {
                    let mut records: Vec<Value> = Vec::new();
                    let mut cursor: Option<String> = None;
                    loop {
                        let mut query = params(json!({ "type": "link", "item": id }));
                        if let Some(limit) = page_max {
                            query.insert("limit".into(), Value::from(limit));
                        }
                        if let Some(cursor) = &cursor {
                            query.insert("cursor".into(), Value::from(cursor.as_str()));
                        }
                        let page = ask("obj_records", query).await?;
                        records.extend(page.get("records").and_then(Value::as_array).cloned().unwrap_or_default());
                        cursor = text_of(&page, "cursor").filter(|c| !c.is_empty()).map(str::to_owned);
                        if cursor.is_none() {
                            break;
                        }
                    }
                    for link in &records {
                        if let Some(url) = text_of(link, "url") {
                            present.insert(url.to_owned());
                        }
                        if !relinked {
                            continue;
                        }
                        let ours = link
                            .get("meta")
                            .and_then(|meta| meta.get("imported"))
                            .and_then(Value::as_str)
                            == Some(row.source.as_str());
                        let url = text_of(link, "url").unwrap_or_default();
                        if ours && !row.links.iter().any(|planned| planned == url) {
                            ops.push(json!({ "method": "obj_rm", "params": { "type": "link", "id": link.get("id").cloned().unwrap_or(Value::Null) } }));
                        }
                    }
                }
                if relinked && row.health.is_none() && had.get("health").is_some_and(|h| h.as_str().is_some_and(|h| !h.is_empty())) {
                    ops.push(json!({ "method": "obj_put", "params": { "type": "update", "item": id, "health": "on_track", "body": format!("imported from {}", row.source) } }));
                }
                ops.extend(besides(row, &id, &present));
                ask(
                    "obj_batch",
                    params(json!({ "ops": ops, "client_id": client_id() })),
                )
                .await?;
                report.updated.push(row.ext_key.clone());
                return Ok(());
            }
            let parent = row.parent.as_ref().and_then(|key| ids.get(key)).cloned();
            if let (Some(key), None) = (&row.parent, &parent) {
                return Err(Fail::Usage(format!("its parent {key} was not written")));
            }
            let initiatives: Vec<String> = row
                .initiatives
                .iter()
                .filter_map(|key| ids.get(key).cloned())
                .collect();
            let mut create = Map::new();
            match &parent {
                Some(parent) => create.insert("parent".into(), Value::from(parent.as_str())),
                None => create.insert("space".into(), Value::from(row.space.as_str())),
            };
            create.insert("kind".into(), Value::from(row.kind));
            create.insert("title".into(), Value::from(row.title.as_str()));
            create.insert("body".into(), Value::from(row.body.as_str()));
            create.insert("ext_key".into(), Value::from(row.ext_key.as_str()));
            create.insert(progress_key.into(), Value::from(row.progress()));
            if !row.labels.is_empty() {
                create.insert("labels".into(), Value::from(row.labels.clone()));
            }
            if !initiatives.is_empty() {
                create.insert("initiatives".into(), Value::from(initiatives));
            }
            if let Some(created_at) = &row.created_at {
                create.insert("created_at".into(), Value::from(created_at.as_str()));
            }
            let mut ops = vec![json!({ "method": "obj_create", "params": create })];
            ops.extend(besides(row, "$0", &HashSet::new()));
            let done = ask(
                "obj_batch",
                params(json!({ "ops": ops, "client_id": client_id() })),
            )
            .await?;
            if let Some(id) = done
                .get("results")
                .and_then(Value::as_array)
                .and_then(|results| results.first())
                .and_then(|first| text_of(first, "id"))
                .filter(|id| !id.is_empty())
            {
                ids.insert(row.ext_key.clone(), id.to_owned());
            }
            report.created.push(row.ext_key.clone());
            Ok(())
        }
        .await;
        if let Err(fail) = result {
            report.failed.push((row.ext_key.clone(), error_text(&fail)));
        }
    }
    Ok(report)
}
