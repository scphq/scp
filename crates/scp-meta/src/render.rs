//! The screen: the view model drawn into a ratatui frame. Drawing normalizes the model's scroll positions to what fits; no I/O.

use crate::model::{Ask, Chip, Dir, Entry, Focus, Model, Pending, badge, glyph, name};
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Position, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::Line;
use ratatui::widgets::{Block, Paragraph};
use scp_cli::fleet::view::quoted;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

/// the most requests the dock lists at once
const DOCK_ROWS: usize = 4;

pub fn draw(frame: &mut Frame, model: &mut Model) {
    let Some(orch) = model.orch_address().map(str::to_owned) else {
        return picker(frame, model);
    };
    let [left, right] =
        Layout::horizontal([Constraint::Percentage(62), Constraint::Fill(1)]).areas(frame.area());
    let [main, dock_area, input] = Layout::vertical([
        Constraint::Min(3),
        Constraint::Length(dock_height(model, left)),
        Constraint::Length(3),
    ])
    .areas(left);
    timeline(frame, main, model, &orch);
    dock(frame, dock_area, model);
    prompt(frame, input, model, &orch);
    fleet(frame, right, model, &orch);
}

fn block(title: String, focused: bool) -> Block<'static> {
    let block = Block::bordered().title(format!(" {title} "));
    if focused {
        block.border_style(Style::new().add_modifier(Modifier::BOLD))
    } else {
        block
    }
}

fn width_of(c: char) -> usize {
    c.width().unwrap_or(0)
}

/// `text` cut to `width` columns, an ellipsis marking the cut
fn cut(text: &str, width: usize) -> String {
    if text.width() <= width {
        return text.to_owned();
    }
    let mut kept = String::new();
    let mut used = 0;
    for c in text.chars() {
        if used + width_of(c) + 1 > width {
            break;
        }
        used += width_of(c);
        kept.push(c);
    }
    if width > 0 {
        kept.push('…');
    }
    kept
}

/// `text` broken into lines of at most `width` columns; `indent` starts every line after the first.
/// shortcut: breaks mid-word; a word wrap would read better
fn wrap(text: &str, width: usize, indent: &str) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    for paragraph in text.split('\n') {
        let mut line = if lines.is_empty() {
            String::new()
        } else {
            indent.to_owned()
        };
        let mut used = line.width();
        let mut empty = true;
        for c in paragraph.chars() {
            if !empty && used + width_of(c) > width.max(1) {
                lines.push(std::mem::replace(&mut line, indent.to_owned()));
                used = indent.width();
            }
            line.push(c);
            used += width_of(c);
            empty = false;
        }
        lines.push(line);
    }
    lines
}

fn inner(area: Rect) -> (usize, usize) {
    (
        area.width.saturating_sub(2) as usize,
        area.height.saturating_sub(2) as usize,
    )
}

/// the lines that fit `height`: the last ones, or from the selected item's first line when that is above them
fn window(
    lines: Vec<(String, usize)>,
    height: usize,
    selected: Option<usize>,
) -> Vec<Line<'static>> {
    let bottom = lines.len().saturating_sub(height);
    let from = selected
        .and_then(|at| lines.iter().position(|(_, item)| *item == at))
        .map_or(bottom, |first| first.min(bottom));
    lines
        .into_iter()
        .skip(from)
        .take(height)
        .map(|(text, item)| styled(text, Some(item) == selected))
        .collect()
}

fn styled(text: String, selected: bool) -> Line<'static> {
    let line = Line::from(text);
    if selected {
        line.style(Style::new().add_modifier(Modifier::REVERSED))
    } else {
        line
    }
}

/// who sent something: the orchestrator by its name, anyone else by the whole address, since two machines can share a handle
fn who<'a>(from: &'a str, orch: &str) -> &'a str {
    if from == orch { name(from) } else { from }
}

fn chip_line(model: &Model, chip: &Chip) -> String {
    let arrow = match chip.dir {
        Dir::Out => '▸',
        Dir::In => '◂',
    };
    let harness = model.agent(&chip.other).and_then(|a| a.harness.as_deref());
    format!("{arrow} [{}] {}", badge(harness), name(&chip.other))
}

fn entry_lines(model: &Model, entry: &Entry, width: usize, orch: &str) -> Vec<String> {
    match entry {
        Entry::You(text) => wrap(&format!("you: {text}"), width, "  "),
        Entry::Said { from, text } => wrap(&format!("{}: {text}", who(from, orch)), width, "  "),
        Entry::Asked { from, text } => {
            wrap(&format!("? {} asks: {text}", who(from, orch)), width, "  ")
        }
        Entry::Thread {
            chips, count, open, ..
        } => {
            let one = |chip: &Chip| format!(" {}: {}", chip_line(model, chip), chip.kind);
            match chips.as_slice() {
                [chip] if *count == 1 => vec![cut(&one(chip), width)],
                [.., last] if !open => vec![cut(
                    &format!(" {} ×{count} (thread collapsed)", chip_line(model, last)),
                    width,
                )],
                _ => {
                    let mut lines = vec![cut(&format!(" ▾ thread ×{count}"), width)];
                    if *count > chips.len() {
                        lines.push(cut(
                            &format!("   ({} older not kept)", count - chips.len()),
                            width,
                        ));
                    }
                    lines.extend(
                        chips
                            .iter()
                            .map(|chip| cut(&format!("  {}", one(chip)), width)),
                    );
                    lines
                }
            }
        }
        Entry::Answered {
            to,
            question,
            answer,
        } => wrap(
            &format!("✓ you → {}: {answer} (re: {question})", who(to, orch)),
            width,
            "  ",
        ),
        Entry::Note(text) => wrap(&format!("! {text}"), width, "  "),
    }
}

/// what the timeline shows: the lines that fill its height, each marked when it belongs to the cursor's entry, the cursor normalized
/// onto a line, and whether newer lines are below
struct Shown {
    lines: Vec<(String, bool)>,
    cursor: Option<(u64, isize)>,
    below: bool,
}

/// lays out only the entries it shows and the ones the cursor walks across
fn timeline_window(model: &Model, width: usize, height: usize, orch: &str) -> Shown {
    let items = &model.timeline;
    let lines_of = |at: usize| entry_lines(model, &items[at].entry, width, orch);
    let bottom = |selected: Option<usize>| {
        let mut shown: Vec<(String, bool)> = Vec::new();
        for at in (0..items.len()).rev() {
            if shown.len() >= height {
                break;
            }
            let mut lines: Vec<(String, bool)> = lines_of(at)
                .into_iter()
                .map(|l| (l, Some(at) == selected))
                .collect();
            lines.append(&mut shown);
            shown = lines;
        }
        shown.split_off(shown.len().saturating_sub(height))
    };
    let Some((key, off)) = model.cursor.filter(|_| !items.is_empty()) else {
        return Shown {
            lines: bottom(None),
            cursor: None,
            below: false,
        };
    };
    let (mut at, mut off) = match items.iter().position(|i| i.key == key) {
        Some(at) => (at, off),
        None => (0, 0),
    };
    let mut lines = lines_of(at);
    while off < 0 && at > 0 {
        at -= 1;
        lines = lines_of(at);
        off += lines.len() as isize;
    }
    let mut off = off.max(0) as usize;
    while off >= lines.len() && at + 1 < items.len() {
        off -= lines.len();
        at += 1;
        lines = lines_of(at);
    }
    let off = off.min(lines.len().saturating_sub(1));
    let cursor = Some((items[at].key, off as isize));
    let mut shown: Vec<(String, bool)> = lines[off..].iter().map(|l| (l.clone(), true)).collect();
    let mut next = at + 1;
    while shown.len() <= height && next < items.len() {
        shown.extend(lines_of(next).into_iter().map(|l| (l, false)));
        next += 1;
    }
    if shown.len() <= height && next >= items.len() {
        return Shown {
            lines: bottom(Some(at)),
            cursor,
            below: false,
        };
    }
    shown.truncate(height);
    Shown {
        lines: shown,
        cursor,
        below: true,
    }
}

fn timeline(frame: &mut Frame, area: Rect, model: &mut Model, orch: &str) {
    let (width, height) = inner(area);
    model.page = height.max(1);
    let shown = timeline_window(model, width, height, orch);
    model.cursor = shown.cursor;
    let mut text: Vec<Line> = shown
        .lines
        .into_iter()
        .map(|(line, selected)| styled(line, selected && model.focus == Focus::Timeline))
        .collect();
    if model.timeline.is_empty() {
        text.push(Line::from(cut(
            &format!("nothing yet: type below to message {}", name(orch)),
            width,
        )));
    }
    let title = match &model.link {
        Some(link) => format!("main · {link}"),
        None => "main".into(),
    };
    let mut block = block(title, model.focus == Focus::Timeline);
    if shown.below {
        block = block.title_bottom(" ↓ newer below ");
    }
    frame.render_widget(Paragraph::new(text).block(block), area);
}

fn state(ask: &Ask) -> &'static str {
    match ask.state {
        Pending::Waiting => "",
        Pending::Sending => " (sending)",
        Pending::Held => " (answer held by the judge: swarm holds)",
        Pending::Queued => " (answer queued for the bridge)",
    }
}

fn asked(ask: &Ask, width: usize) -> Vec<String> {
    let mut lines = wrap(&format!("{} asks{}:", ask.from, state(ask)), width, "  ");
    lines.extend(wrap(&ask.text, width, ""));
    lines
}

/// the dock's rows, and with the dock focused the selected request whole, within what leaves the timeline three rows
fn dock_height(model: &Model, left: Rect) -> u16 {
    let rows = model.dock.len().min(DOCK_ROWS) + 3;
    let whole = match model.selected().filter(|_| model.focus == Focus::Dock) {
        Some(ask) => asked(ask, left.width.saturating_sub(2) as usize).len(),
        None => 0,
    };
    let room = (left.height as usize).saturating_sub(6).max(rows);
    (rows + whole).min(room) as u16
}

fn dock(frame: &mut Frame, area: Rect, model: &mut Model) {
    let (width, height) = inner(area);
    let focused = model.focus == Focus::Dock;
    let at = model
        .dock_at
        .as_ref()
        .and_then(|id| model.dock.iter().position(|a| &a.id == id))
        .unwrap_or(0);
    let skip = at.saturating_sub(DOCK_ROWS - 1);
    let mut lines: Vec<Line> = model
        .dock
        .iter()
        .enumerate()
        .skip(skip)
        .take(DOCK_ROWS)
        .map(|(i, ask)| {
            let first = ask.text.lines().next().unwrap_or("");
            let row = format!("{} {}{}: {first}", i + 1, name(&ask.from), state(ask));
            styled(cut(&row, width), focused && i == at)
        })
        .collect();
    let mut hint = match (model.dock.is_empty(), focused) {
        (true, _) => "nothing waiting",
        (false, true) => "  (type an answer, Enter sends, PgUp/PgDn scroll)",
        (false, false) => "  (Tab to answer)",
    };
    let whole = model
        .selected()
        .filter(|_| focused)
        .map(|ask| asked(ask, width));
    if let Some(whole) = whole {
        let room = height.saturating_sub(lines.len() + 1);
        model.dock_page = room.max(1);
        model.dock_scroll = model.dock_scroll.min(whole.len().saturating_sub(room));
        if model.dock_scroll + room < whole.len() {
            hint = "  ↓ more: PgDn";
        }
        lines.extend(
            whole
                .into_iter()
                .skip(model.dock_scroll)
                .take(room)
                .map(Line::from),
        );
    }
    lines.push(Line::from(cut(hint, width)));
    let title = format!("needs you ({})", model.dock.len());
    frame.render_widget(Paragraph::new(lines).block(block(title, focused)), area);
}

fn prompt(frame: &mut Frame, area: Rect, model: &Model, orch: &str) {
    let (width, _) = inner(area);
    let title = match model.selected().filter(|_| model.focus == Focus::Dock) {
        Some(ask) => format!("reply to {}", ask.from),
        None if model.starting => format!("starting {orch}: it takes messages once it is online"),
        None => format!("to {}", name(orch)),
    };
    let typing = matches!(model.focus, Focus::Input | Focus::Dock);
    let room = width.saturating_sub(3);
    let mut shown: Vec<char> = Vec::new();
    let mut used = 0;
    for c in model.draft().chars().rev() {
        if used + width_of(c) > room {
            break;
        }
        used += width_of(c);
        shown.push(c);
    }
    let shown: String = shown.into_iter().rev().collect();
    let block = block(title, typing).title_bottom(" Tab focus · Enter send · Ctrl-C quit ");
    frame.render_widget(Paragraph::new(format!("> {shown}")).block(block), area);
    if typing {
        let x = area.x + 3 + used as u16;
        frame.set_cursor_position(Position::new(
            x.min(area.right().saturating_sub(2)),
            area.y + 1,
        ));
    }
}

fn fleet(frame: &mut Frame, area: Rect, model: &Model, orch: &str) {
    let (width, height) = inner(area);
    let rows = model.fleet_rows();
    let heads: Vec<String> = rows
        .iter()
        .map(|row| {
            let marker = match (row.kids, row.folded) {
                (false, _) => ' ',
                (true, false) => '▾',
                (true, true) => '▸',
            };
            format!(
                "{}{marker} {}",
                "  ".repeat(row.depth),
                name(&row.agent.address)
            )
        })
        .collect();
    let column = heads.iter().map(|h| h.width()).max().unwrap_or(0) + 2;
    let mut lines: Vec<(String, usize)> = Vec::new();
    for (at, (row, head)) in rows.iter().zip(heads).enumerate() {
        let (glyph, word) = glyph(row.agent);
        let pad = column - head.width();
        lines.push((
            cut(&format!("{head}{}{glyph} {word}", " ".repeat(pad)), width),
            at,
        ));
        if let Some(note) = &row.agent.note {
            let indent = "  ".repeat(row.depth + 1);
            lines.push((cut(&format!("{indent}{}", quoted(note)), width), at));
        }
    }
    if lines.is_empty() {
        lines.push((
            cut(&format!("{orch} is not on the relay"), width),
            usize::MAX,
        ));
    }
    let selected = model
        .fleet_at
        .as_ref()
        .and_then(|id| rows.iter().position(|r| &r.agent.id == id))
        .unwrap_or(0);
    let selected = (model.focus == Focus::Fleet).then_some(selected);
    let text = window(lines, height, selected);
    frame.render_widget(
        Paragraph::new(text).block(block("fleet".into(), model.focus == Focus::Fleet)),
        area,
    );
}

fn picker(frame: &mut Frame, model: &mut Model) {
    let area = frame.area();
    let (width, height) = inner(area);
    let agents = model.pickable();
    let at = model
        .picked
        .as_ref()
        .and_then(|id| agents.iter().position(|a| &a.id == id))
        .unwrap_or(0);
    let picked = agents.get(at).map(|a| a.id.clone());
    let mut lines: Vec<(String, usize)> = Vec::new();
    if let Some(Entry::Note(note)) = model.timeline.back().map(|i| &i.entry) {
        lines.extend(wrap(note, width, "  ").into_iter().map(|l| (l, usize::MAX)));
    }
    lines.extend(agents.iter().enumerate().map(|(i, agent)| {
        let (glyph, word) = glyph(agent);
        let mark = if i == at { '>' } else { ' ' };
        let harness = badge(agent.harness.as_deref());
        (
            cut(
                &format!("{mark} {}  [{harness}] {glyph} {word}", agent.address),
                width,
            ),
            i,
        )
    }));
    if agents.is_empty() {
        lines.push(("no agents on the relay yet".into(), usize::MAX));
    }
    model.picked = picked;
    let block = Block::bordered()
        .title(" swarm meta: pick the orchestrator ")
        .title_bottom(" ↑↓ choose · Enter attaches · Esc quits ");
    frame.render_widget(
        Paragraph::new(window(lines, height, Some(at))).block(block),
        area,
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Key;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use serde_json::json;

    pub fn screen(model: &mut Model, width: u16, height: u16) -> Vec<String> {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal.draw(|frame| draw(frame, model)).unwrap();
        let buffer = terminal.backend().buffer();
        buffer
            .content()
            .chunks(width.max(1) as usize)
            .map(|row| row.iter().map(|cell| cell.symbol()).collect::<String>())
            .collect()
    }

    fn model() -> Model {
        let mut model = Model::new("local/".into(), Some("local/lead".into()));
        model.snapshot(&json!({"endpoints": [
            {"id": "ep_me", "address": "local/", "kind": "human", "presence": "online"},
            {"id": "ep_lead", "address": "local/lead", "kind": "agent", "harness": "claude-code", "presence": "online", "status": {"state": "working"}},
            {"id": "ep_impl", "address": "local/impl", "kind": "agent", "harness": "claude-code", "parent": "local/lead", "presence": "online", "status": {"state": "working", "note": "writing hook tests"}},
            {"id": "ep_sub", "address": "local/sub-1", "kind": "agent", "harness": "codex", "parent": "local/impl", "presence": "idle"},
            {"id": "ep_rev", "address": "local/rev", "kind": "agent", "harness": "codex", "parent": "local/lead", "presence": "online", "status": {"state": "waiting"}},
            {"id": "ep_docs", "address": "local/docs", "kind": "agent", "harness": "pi", "parent": "local/lead", "presence": "offline", "status": {"state": "done"}},
        ]}));
        model.sent("ship the kimi harness".into());
        model.mail(&[json!({"seq": 1, "id": "m1", "kind": "message", "thread": "t0", "from": {"address": "local/lead"}, "body": {"text": "plan is 3 workers, starting now"}})]);
        let message = |id: &str, from: &str, to: &str, thread: &str, kind: &str| json!({"type": "message", "id": id, "from": from, "to": [to], "thread": thread, "kind": kind});
        model.fleet(&message("m2", "local/rev", "local/lead", "t1", "reply"));
        model.fleet(&message("m3", "local/lead", "local/impl", "t2", "message"));
        for n in 0..5 {
            model.fleet(&message(
                &format!("m{}", 10 + n),
                "local/impl",
                "local/lead",
                "t3",
                "message",
            ));
        }
        model.fleet(&message("m4", "local/impl", "local/sub-1", "t4", "message"));
        model
    }

    fn ask(model: &mut Model, id: &str, from: &str, text: &str) {
        model.mail(&[json!({"seq": 9, "id": id, "kind": "request", "thread": "t9", "from": {"address": from, "endpoint": "ep_x"}, "body": {"text": text}})]);
    }

    #[test]
    fn the_main_screen() {
        let mut model = model();
        ask(&mut model, "m9", "local/lead", "squash or keep commits?");
        model.input = "hello".into();
        assert_eq!(
            screen(&mut model, 80, 17),
            [
                "┌ main ──────────────────────────────────────────┐┌ fleet ─────────────────────┐",
                "│you: ship the kimi harness                      ││▾ lead       ● working      │",
                "│lead: plan is 3 workers, starting now           ││  ▾ impl     ● working      │",
                "│ ◂ [cx] rev: reply                              ││    \"writing hook tests\"    │",
                "│ ▸ [cc] impl: message                           ││      sub-1  ○ idle         │",
                "│ ◂ [cc] impl ×5 (thread collapsed)              ││    rev      ◐ waiting      │",
                "│? lead asks: squash or keep commits?            ││    docs     ✓ done         │",
                "│                                                ││                            │",
                "│                                                ││                            │",
                "└────────────────────────────────────────────────┘│                            │",
                "┌ needs you (1) ─────────────────────────────────┐│                            │",
                "│1 lead: squash or keep commits?                 ││                            │",
                "│  (Tab to answer)                               ││                            │",
                "└────────────────────────────────────────────────┘│                            │",
                "┌ to lead ───────────────────────────────────────┐│                            │",
                "│> hello                                         ││                            │",
                "└ Tab focus · Enter send · Ctrl-C quit ──────────┘└────────────────────────────┘",
            ]
        );
    }

    #[test]
    fn an_open_thread_lists_its_chips_and_the_dock_takes_the_answer() {
        let mut model = model();
        ask(&mut model, "m9", "local/lead", "squash or keep commits?");
        model.key(Key::Tab);
        model.key(Key::Tab);
        model.key(Key::Up);
        screen(&mut model, 60, 20);
        model.key(Key::Enter);
        let lines = screen(&mut model, 60, 20);
        let at = lines
            .iter()
            .position(|l| l.contains("▾ thread ×5"))
            .expect("open thread");
        assert!(lines[at].starts_with("│ ▾ thread ×5      "), "{lines:#?}");
        for line in &lines[at + 1..at + 6] {
            assert!(line.starts_with("│   ◂ [cc] impl: message "), "{lines:#?}");
        }
        model.key(Key::BackTab);
        model.dock_at = Some("m9".into());
        model.drafts.insert("m9".into(), "squash".into());
        let lines = screen(&mut model, 60, 20);
        assert!(
            lines.iter().any(|l| l.contains("│local/lead asks:")),
            "{lines:#?}"
        );
        assert!(
            lines[15].contains("(type an answer, Enter sends"),
            "{lines:#?}"
        );
        assert!(
            lines[17].starts_with("┌ reply to local/lead "),
            "{lines:#?}"
        );
        assert!(lines[18].starts_with("│> squash "), "{lines:#?}");
    }

    #[test]
    fn a_long_request_shows_whole_in_the_timeline_and_scrolls_in_the_focused_dock() {
        let mut model = model();
        let text = format!(
            "first line\n{}",
            (1..=30)
                .map(|n| format!("line {n}"))
                .collect::<Vec<_>>()
                .join("\n")
        );
        ask(&mut model, "m9", "acme/mini/rev", &text);
        let lines = screen(&mut model, 60, 24);
        assert!(
            lines.iter().any(|l| l.starts_with("│1 rev: first line ")),
            "{lines:#?}"
        );
        model.key(Key::Tab);
        assert_eq!(model.focus, Focus::Dock);
        let lines = screen(&mut model, 60, 24);
        assert!(
            lines.iter().any(|l| l.contains("acme/mini/rev asks:")),
            "{lines:#?}"
        );
        assert!(
            lines.iter().any(|l| l.contains("↓ more: PgDn")),
            "{lines:#?}"
        );
        assert!(!lines.iter().any(|l| l.contains("│line 30 ")), "{lines:#?}");
        for _ in 0..10 {
            model.key(Key::PageDown);
        }
        let lines = screen(&mut model, 60, 24);
        assert!(lines.iter().any(|l| l.contains("│line 30 ")), "{lines:#?}");
        assert!(!lines.iter().any(|l| l.contains("↓ more")), "{lines:#?}");

        model.key(Key::Esc);
        model.key(Key::Tab);
        model.key(Key::Tab);
        assert_eq!(model.focus, Focus::Timeline);
        let lines = screen(&mut model, 60, 24);
        assert!(
            lines
                .iter()
                .any(|l| l.contains("? acme/mini/rev asks: first line")),
            "{lines:#?}"
        );
        assert!(
            lines.iter().any(|l| l.contains("↓ newer below")),
            "{lines:#?}"
        );
        for _ in 0..40 {
            model.key(Key::Down);
        }
        let lines = screen(&mut model, 60, 24);
        assert!(
            lines.iter().any(|l| l.contains("│  line 30 ")),
            "{lines:#?}"
        );
        assert!(
            !lines.iter().any(|l| l.contains("↓ newer below")),
            "{lines:#?}"
        );
    }

    #[test]
    fn wide_characters_keep_every_character_across_wraps_and_cuts() {
        let wide = "日本語のテキストと😀絵文字";
        let lines = wrap(wide, 7, "  ");
        assert!(lines.iter().all(|l| l.width() <= 7), "{lines:?}");
        let joined: String = lines.iter().map(|l| l.trim_start()).collect();
        assert_eq!(joined, wide);
        assert_eq!(cut("日本語", 4), "日…");
        assert_eq!(cut("日本語", 6), "日本語");
        assert_eq!(wrap("abcdef\ngh", 4, "  "), ["abcd", "  ef", "  gh"]);
        assert_eq!(
            wrap("abcdefgh\n\nij", 4, "  "),
            ["abcd", "  ef", "  gh", "  ", "  ij"]
        );
        let mut model = model();
        model.input = "日本語".into();
        let mut terminal = Terminal::new(TestBackend::new(60, 16)).unwrap();
        terminal.draw(|frame| draw(frame, &mut model)).unwrap();
        let cursor = terminal.get_cursor_position().unwrap();
        assert_eq!(cursor.x, 3 + 6);
    }

    #[test]
    fn a_tiny_or_empty_terminal_draws_without_panicking() {
        for (width, height) in [(0, 0), (1, 1), (2, 5), (10, 3), (5, 40), (120, 2)] {
            let mut model = model();
            ask(&mut model, "m9", "local/lead", "a\nb\nc");
            screen(&mut model, width, height);
            model.key(Key::Tab);
            screen(&mut model, width, height);
            model.key(Key::Tab);
            model.key(Key::PageUp);
            screen(&mut model, width, height);
            model.orch = None;
            screen(&mut model, width, height);
        }
    }

    #[test]
    fn the_picker_lists_the_agents_and_says_why_it_is_up() {
        let mut model = model();
        model.orch = None;
        model.picked = Some("ep_impl".into());
        assert_eq!(
            screen(&mut model, 50, 7),
            [
                "┌ swarm meta: pick the orchestrator ─────────────┐",
                "│  local/lead  [cc] ● working                    │",
                "│> local/impl  [cc] ● working                    │",
                "│  local/sub-1  [cx] ○ idle                      │",
                "│  local/rev  [cx] ◐ waiting                     │",
                "│  local/docs  [pi] ✓ done                       │",
                "└ ↑↓ choose · Enter attaches · Esc quits ────────┘",
            ]
        );
        model.picked = Some("ep_docs".into());
        let lines = screen(&mut model, 50, 5);
        assert_eq!(
            lines[1],
            "│  local/sub-1  [cx] ○ idle                      │"
        );
        assert_eq!(
            lines[3],
            "│> local/docs  [pi] ✓ done                       │"
        );
        model.picked = Some("ep_gone".into());
        model.note("local/ghost is no agent on the relay: pick the orchestrator".into());
        let lines = screen(&mut model, 70, 8);
        assert!(lines[1].contains("local/ghost is no agent"), "{lines:#?}");
        assert!(lines[2].starts_with("│> local/lead"), "{lines:#?}");
        assert_eq!(model.picked.as_deref(), Some("ep_lead"));
    }

    #[test]
    fn a_lost_connection_shows_in_the_title() {
        let mut model = model();
        model.link = Some("reconnecting".into());
        assert!(screen(&mut model, 60, 16)[0].starts_with("┌ main · reconnecting "));
    }
}
