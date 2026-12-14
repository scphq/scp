//! The screen: the view model drawn into a ratatui frame. Drawing normalizes the model's scroll positions to what fits; no I/O.

use crate::model::{
    Approvals, Ask, Chip, Dir, Entry, Focus, Model, PENDING, Pending, Prompt, READABLE, Read,
    badge, glyph, name, visible,
};
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Position, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::Line;
use ratatui::widgets::{Block, Paragraph};
use scp_cli::fleet::view::quoted;
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

/// the most requests the dock lists at once
const DOCK_ROWS: usize = 4;

/// what a review's hint says as the operation is read: not yet to its end, its end off screen again, its end on screen for less than
/// the settle time, and once Ctrl-T counts. Only the last says that Ctrl-T allows it
const REVIEW_HINTS: [&str; 4] = [
    "  (PgDn to its end before Ctrl-T can allow it once; Ctrl-X denies it; Esc leaves)",
    "  (PgDn to its end: Ctrl-T needs it on screen to allow it once; Ctrl-X denies it; Esc leaves)",
    "  (keep its end on screen a moment before Ctrl-T can allow it once; Ctrl-X denies it; Esc leaves)",
    "  (Ctrl-T allows it once, Ctrl-X denies it, Esc leaves; PgUp/PgDn scroll)",
];

/// the screen; what it shows of a reviewed prompt counts as read once `Model::drawn` says the frame reached the terminal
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

/// `text` cut to `width` columns, an ellipsis marking the cut
fn cut(text: &str, width: usize) -> String {
    if text.width() <= width {
        return text.to_owned();
    }
    let mut kept = String::new();
    let mut used = 0;
    for grapheme in text.graphemes(true) {
        if used + grapheme.width() + 1 > width {
            break;
        }
        used += grapheme.width();
        kept.push_str(grapheme);
    }
    if width > 0 {
        kept.push('…');
    }
    kept
}

/// `text` broken into at most `max` lines of at most `width` columns; `indent`, cut to leave the text a column, starts every line
/// after the first.
/// shortcut: breaks mid-word; a word wrap would read better
fn wrap(text: &str, width: usize, indent: &str, max: usize) -> Vec<String> {
    let width = width.max(1);
    let indent = &indent[..indent.len().min(width - 1)];
    let mut lines: Vec<String> = Vec::new();
    for paragraph in text.split('\n') {
        if lines.len() >= max {
            break;
        }
        let mut line = if lines.is_empty() {
            String::new()
        } else {
            indent.to_owned()
        };
        let mut used = line.width();
        let mut empty = true;
        for grapheme in paragraph.graphemes(true) {
            if !empty && used + grapheme.width() > width {
                lines.push(std::mem::replace(&mut line, indent.to_owned()));
                if lines.len() >= max {
                    return lines;
                }
                used = indent.width();
            }
            line.push_str(grapheme);
            used += grapheme.width();
            empty = false;
        }
        lines.push(line);
    }
    lines
}

/// a hint broken at spaces into lines of at most `width` columns, each indented by two; a word too long for its line is cut
fn hint_lines(hint: &str, width: usize) -> Vec<String> {
    let room = width.saturating_sub(2).max(1);
    let mut lines = Vec::new();
    let mut line = String::new();
    for word in hint.split_whitespace() {
        if !line.is_empty() && line.width() + 1 + word.width() > room {
            lines.push(cut(&format!("  {line}"), width));
            line.clear();
        }
        if !line.is_empty() {
            line.push(' ');
        }
        line.push_str(word);
    }
    if !line.is_empty() {
        lines.push(cut(&format!("  {line}"), width));
    }
    lines
}

/// the rows the dock's hint takes: in a review, as many as its longest wording needs at this width, whichever it says
fn hint_rows(reviewing: bool, width: usize) -> usize {
    if !reviewing || width < READABLE + 2 {
        return 1;
    }
    REVIEW_HINTS
        .iter()
        .map(|hint| hint_lines(hint, width).len())
        .max()
        .unwrap_or(1)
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
    let others: Vec<String> = chip
        .others
        .iter()
        .map(|other| {
            let harness = model.agent(other).and_then(|a| a.harness.as_deref());
            format!("[{}] {}", badge(harness), name(other))
        })
        .collect();
    format!("{arrow} {}", others.join(", "))
}

/// an entry's lines, at most `max` of them
fn entry_lines(model: &Model, entry: &Entry, width: usize, orch: &str, max: usize) -> Vec<String> {
    match entry {
        Entry::You(text) => wrap(&format!("you: {text}"), width, "  ", max),
        Entry::Said { from, text } => {
            wrap(&format!("{}: {text}", who(from, orch)), width, "  ", max)
        }
        Entry::Asked { from, text } => wrap(
            &format!("? {} asks: {text}", who(from, orch)),
            width,
            "  ",
            max,
        ),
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
            max,
        ),
        Entry::Note(text) => wrap(&format!("! {text}"), width, "  ", max),
        Entry::Withheld { text, count, .. } => {
            let text = match count {
                1 => format!("! {text}"),
                n => format!("! {text} ({n} times)"),
            };
            wrap(&text, width, "  ", max)
        }
    }
}

/// what the timeline shows: the lines that fill its height, each marked when it belongs to the cursor's entry, the cursor normalized
/// onto a line, and whether newer lines are below
struct Shown {
    lines: Vec<(String, bool)>,
    cursor: Option<(u64, isize)>,
    below: bool,
}

/// lays out only the entries it shows and the ones the cursor walks across.
/// shortcut: the bottom page and a walk upward wrap their entries whole, at most a 64 KiB body each; keep lines per width if that
/// ever shows
fn timeline_window(model: &Model, width: usize, height: usize, orch: &str) -> Shown {
    let items = &model.timeline;
    let lines_of = |at: usize, max: usize| entry_lines(model, &items[at].entry, width, orch, max);
    let bottom = |selected: Option<usize>| {
        let mut shown: Vec<(String, bool)> = Vec::new();
        for at in (0..items.len()).rev() {
            if shown.len() >= height {
                break;
            }
            let mut lines: Vec<(String, bool)> = lines_of(at, usize::MAX)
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
    while off < 0 && at > 0 {
        at -= 1;
        off += lines_of(at, usize::MAX).len() as isize;
    }
    let mut off = off.max(0) as usize;
    let mut lines = lines_of(at, off + height + 2);
    while off >= lines.len() && at + 1 < items.len() {
        off -= lines.len();
        at += 1;
        lines = lines_of(at, off + height + 2);
    }
    let off = off.min(lines.len().saturating_sub(1));
    let cursor = Some((items[at].key, off as isize));
    let mut shown: Vec<(String, bool)> = lines[off..].iter().map(|l| (l.clone(), true)).collect();
    let mut next = at + 1;
    while shown.len() <= height && next < items.len() {
        let room = height + 1 - shown.len();
        shown.extend(lines_of(next, room).into_iter().map(|l| (l, false)));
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
        Pending::Held { local: true } => " (answer held by the judge: swarm holds)",
        Pending::Held { local: false } => " (answer held by the hub's judge)",
        Pending::Queued => " (answer queued for the bridge)",
    }
}

/// the selected request whole, at most `max` lines: who asked, then its text
fn asked(ask: &Ask, width: usize, max: usize) -> Vec<String> {
    let mut lines = wrap(
        &format!("{} asks{}:", ask.from, state(ask)),
        width,
        "  ",
        max,
    );
    let left = max.saturating_sub(lines.len());
    if left > 0 {
        lines.extend(wrap(&ask.text, width, "", left));
    }
    lines
}

/// a permission prompt whole: who asks for which tool, where (every line of it behind a `# ` gutter, so a long value cannot draw lines
/// that look like the operation's), then the tool's input exactly as Claude Code holds it, every character outside printable ASCII
/// escaped and every line behind a gutter the frame's own lines lack. The agent's own description is part of that input, unchecked
fn operation(prompt: &Prompt, width: usize) -> Vec<String> {
    let mut lines = wrap(
        &one_line(&format!(
            "{} ({}) asks to run {} once{}",
            prompt.address,
            prompt.endpoint,
            prompt.tool,
            match prompt.sent {
                Some(true) => " (allow sent)",
                Some(false) => " (deny sent)",
                None => "",
            }
        )),
        width,
        "  ",
        usize::MAX,
    );
    let place = [("cwd", &prompt.cwd), ("mode", &prompt.mode)]
        .iter()
        .filter_map(|(key, value)| value.as_ref().map(|v| format!("{key} {}", one_line(v))))
        .collect::<Vec<_>>()
        .join(" · ");
    if !place.is_empty() {
        let place = wrap(&place, width.saturating_sub(2), "", usize::MAX);
        lines.extend(place.into_iter().map(|line| format!("# {line}")));
    }
    lines.push("-".repeat(width.min(40)));
    let input = serde_json::to_string_pretty(&prompt.input).unwrap_or_default();
    let input = wrap(&visible(&input), width.saturating_sub(2), "", usize::MAX);
    lines.extend(input.into_iter().map(|line| format!("| {line}")));
    lines.push("(end of the operation)".into());
    lines
}

/// `text` as `visible` shows it, a newline escaped too, so that no field of a header starts a line of its own
fn one_line(text: &str) -> String {
    visible(text).replace('\n', "\\u{000A}")
}

/// the dock's rows, and with the dock focused the selected request or reviewed prompt whole, within what leaves the timeline three
/// rows
fn dock_height(model: &Model, left: Rect) -> u16 {
    let width = left.width.saturating_sub(2) as usize;
    let reviewed = model.reviewed().is_some() && model.focus == Focus::Dock;
    let rows = model.dock_ids().len().min(DOCK_ROWS) + 2 + hint_rows(reviewed, width);
    let room = (left.height as usize).saturating_sub(6).max(rows);
    let whole = match (model.selected(), model.reviewed()) {
        _ if model.focus != Focus::Dock => 0,
        (Some(ask), _) => asked(ask, width, room).len(),
        (_, Some(prompt)) => operation(prompt, width).len(),
        _ => 0,
    };
    (rows + whole).min(room) as u16
}

/// the dock: a row per request and a hint; focused, the selected request or the reviewed prompt whole, which takes the room first
/// when rows are few
fn dock(frame: &mut Frame, area: Rect, model: &mut Model) {
    let (width, height) = inner(area);
    let focused = model.focus == Focus::Dock;
    let ids = model.dock_ids();
    let at = model
        .dock_at
        .as_ref()
        .and_then(|id| ids.iter().position(|i| i == id))
        .unwrap_or(0);
    let row = |i: usize| {
        let row = match model.prompts.get(i) {
            Some(prompt) => one_line(&format!(
                "{} {} asks to run {}{}",
                i + 1,
                name(&prompt.address),
                prompt.tool,
                if prompt.sent.is_some() { " (sent)" } else { "" }
            )),
            None => model
                .dock
                .get(i - model.prompts.len())
                .map_or_else(String::new, |ask| {
                    let first = ask.text.lines().next().unwrap_or("");
                    format!("{} {}{}: {first}", i + 1, name(&ask.from), state(ask))
                }),
        };
        styled(cut(&row, width), focused && i == at)
    };
    let skip = at.saturating_sub(DOCK_ROWS - 1);
    let mut rows: Vec<Line> = (0..ids.len()).skip(skip).take(DOCK_ROWS).map(row).collect();
    // the prompt this frame shows selected in the focused dock, its row drawing text, which Enter opens only once it was on screen for
    // a while
    let selected = model
        .prompt_at()
        .filter(|_| focused && width > 0 && height > at - skip)
        .map(|p| p.id.clone());
    if selected.as_ref() != model.shown.as_ref().map(|(id, _)| id) {
        model.shown = selected.map(|id| (id, PENDING));
    }
    let prompt = model.reviewed().filter(|_| focused).cloned();
    let readable = width >= READABLE + 2;
    let hint_rows = hint_rows(prompt.is_some(), width);
    // reading starts over at the top whenever the operation is laid out anew, and counts from when this frame reaches the terminal
    if let Some(prompt) = &prompt
        && model
            .read
            .as_ref()
            .is_none_or(|r| r.id != prompt.id || r.width != width)
    {
        model.read = Some(Read {
            id: prompt.id.clone(),
            width,
            since: PENDING,
            upto: 0,
            whole: false,
            end: None,
        });
        model.dock_scroll = 0;
    }
    let mut hint = true;
    let mut body: Vec<Line> = Vec::new();
    let mut more = false;
    let whole = match &prompt {
        Some(_) if !readable => None,
        Some(prompt) => Some(operation(prompt, width)),
        None => model
            .selected()
            .filter(|_| focused)
            .map(|ask| asked(ask, width, model.dock_scroll + height + 1)),
    };
    if let Some(whole) = whole {
        let wanted = whole.len().min(3);
        if height < rows.len() + hint_rows + wanted {
            hint = false;
        }
        if height < rows.len() + wanted {
            rows = (at < ids.len() && height > wanted)
                .then(|| row(at))
                .into_iter()
                .collect();
        }
        let room = height.saturating_sub(rows.len() + if hint { hint_rows } else { 0 });
        model.dock_page = room.max(1);
        model.dock_scroll = model.dock_scroll.min(whole.len().saturating_sub(room));
        more = model.dock_scroll + room < whole.len();
        // the whole operation was read once every line from the top was on screen without a gap; its end counts from the frame it
        // came on screen in, and starts over whenever it leaves
        if let Some(read) = model.read.as_mut().filter(|_| prompt.is_some()) {
            if model.dock_scroll <= read.upto {
                read.upto = read.upto.max(model.dock_scroll + room);
                read.whole |= read.upto >= whole.len();
            }
            let end = whole.len().saturating_sub(1);
            let shown = room > 0 && model.dock_scroll <= end && end < model.dock_scroll + room;
            read.end = if shown {
                read.end.or(Some(PENDING))
            } else {
                None
            };
        }
        body = whole
            .into_iter()
            .skip(model.dock_scroll)
            .take(room)
            .map(Line::from)
            .collect();
    }
    rows.extend(body);
    // chosen after this frame's reading is counted, so that it says what the next key does
    let read = model.read.as_ref();
    let (whole, end) = (
        read.is_some_and(|r| r.whole),
        read.is_some_and(|r| r.end.is_some()),
    );
    let live = model.live_at(true).is_some_and(|at| at <= model.clock);
    let pending = model.decision.as_ref().map(|d| d.allow);
    let hint = hint.then_some(match (ids.is_empty(), focused) {
        (true, _) => "nothing waiting",
        (false, true) if prompt.is_some() && !readable => {
            "  (too narrow to read: widen the terminal to allow it; Ctrl-X denies it; Esc leaves)"
        }
        (false, true) if prompt.is_some() && pending == Some(true) => {
            "  (allowing it once: any key stops it)"
        }
        (false, true) if prompt.is_some() && pending == Some(false) => {
            "  (denying it: any key stops it)"
        }
        (false, true) if prompt.is_some() && live => REVIEW_HINTS[3],
        (false, true) if prompt.is_some() && whole && end => REVIEW_HINTS[2],
        (false, true) if prompt.is_some() && whole => REVIEW_HINTS[1],
        (false, true) if prompt.is_some() => REVIEW_HINTS[0],
        (false, true) if model.prompt_at().is_some() && model.link.is_some() => {
            "  (not connected: no review until the relay is back)"
        }
        (false, true) if model.prompt_at().is_some() => "  (Enter opens it for review)",
        (false, true) => "  (type an answer, Enter sends, PgUp/PgDn scroll)",
        (false, false) if model.prompt_at().is_some() => "  (Tab, then Enter reviews it)",
        (false, false) => "  (Tab to answer)",
    });
    match hint {
        Some(hint) if hint_rows > 1 => {
            rows.extend(
                hint_lines(hint, width)
                    .into_iter()
                    .take(hint_rows)
                    .map(Line::from),
            );
        }
        Some(hint) => rows.push(Line::from(cut(hint, width))),
        None => {}
    }
    let approvals = match model.approvals {
        Approvals::On => "approvals on",
        Approvals::Starting => "approvals starting",
        Approvals::Off(_) => "approvals off",
    };
    let mut block = block(format!("needs you ({}) · {approvals}", ids.len()), focused);
    if more {
        block = block.title_bottom(" ↓ more: PgDn ");
    }
    frame.render_widget(Paragraph::new(rows).block(block), area);
}

fn prompt(frame: &mut Frame, area: Rect, model: &Model, orch: &str) {
    let (width, _) = inner(area);
    let deciding = model.focus == Focus::Dock && model.prompt_at().is_some();
    let title = match model.selected().filter(|_| model.focus == Focus::Dock) {
        _ if model.lost => "the request you were typing for left: press Esc to go on".into(),
        // the dock's hint says which chord counts now
        _ if model.review.is_some() => {
            "reviewing a permission prompt: its keys are in the dock".into()
        }
        _ if model.link.is_some() => "not connected: Enter sends nothing".into(),
        _ if deciding => "a permission prompt: Enter opens it for review".into(),
        Some(ask) => format!("reply to {}", ask.from),
        None => format!("to {}", name(orch)),
    };
    // what Enter does here, for the footer
    let enter = match model.focus {
        _ if model.lost => "Enter does nothing",
        _ if model.review.is_some() => "Enter leaves the review",
        Focus::Dock if deciding && model.link.is_some() => "Enter does nothing",
        Focus::Dock if deciding => "Enter reviews",
        Focus::Input | Focus::Dock if model.link.is_some() => "Enter sends nothing",
        Focus::Input | Focus::Dock => "Enter sends",
        Focus::Timeline => "Enter opens a thread",
        Focus::Fleet => "Enter folds",
    };
    let typing = matches!(model.focus, Focus::Input | Focus::Dock);
    let room = width.saturating_sub(3);
    let mut shown: Vec<&str> = Vec::new();
    let mut used = 0;
    let draft = if deciding { "" } else { model.draft() };
    for grapheme in draft.graphemes(true).rev() {
        if used + grapheme.width() > room {
            break;
        }
        used += grapheme.width();
        shown.push(grapheme);
    }
    let shown: String = shown.into_iter().rev().collect();
    let block = block(title, typing).title_bottom(format!(" Tab focus · {enter} · Ctrl-C quit "));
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
            cut(
                &format!("{orch} is not in the fleet list: offline a day or more, or gone"),
                width,
            ),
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

/// the agents to pick the orchestrator from, after why the picker is up and what Enter waits for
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
    let mut said: Vec<String> = Vec::new();
    if let Some(Entry::Note(note)) = model.timeline.back().map(|i| &i.entry) {
        said.push(note.clone());
    }
    if let Some(link) = &model.link {
        said.push(format!("{link}: Enter waits for the relay"));
    } else if let Some(start) = &model.starting {
        said.push(format!(
            "starting {}: it is taken as the orchestrator once it is online",
            start.address
        ));
    } else if let Some(want) = &model.want {
        said.push(format!("looking up {want}"));
    }
    let mut lines: Vec<(String, usize)> = said
        .iter()
        .flat_map(|line| wrap(line, width, "  ", usize::MAX))
        .map(|line| (line, usize::MAX))
        .collect();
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
    use crate::model::{Action, Key, QUIET_MS, SETTLE_MS, Start};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use serde_json::json;

    pub fn screen(model: &mut Model, width: u16, height: u16) -> Vec<String> {
        screen_at(model, width, height, 0)
    }

    /// the screen, laid out and reaching the terminal at `now` on the app's clock
    fn screen_at(model: &mut Model, width: u16, height: u16, now: u64) -> Vec<String> {
        model.clock = now;
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal.draw(|frame| draw(frame, model)).unwrap();
        model.drawn(now);
        let buffer = terminal.backend().buffer();
        buffer
            .content()
            .chunks(width.max(1) as usize)
            .map(|row| row.iter().map(|cell| cell.symbol()).collect::<String>())
            .collect()
    }

    fn model() -> Model {
        let fleet = json!({"endpoints": [
            {"id": "ep_me", "address": "local/", "kind": "human", "presence": "online"},
            {"id": "ep_lead", "address": "local/lead", "kind": "agent", "harness": "claude-code", "presence": "online", "status": {"state": "working"}},
            {"id": "ep_impl", "address": "local/impl", "kind": "agent", "harness": "claude-code", "parent": "local/lead", "presence": "online", "status": {"state": "working", "note": "writing hook tests"}},
            {"id": "ep_sub", "address": "local/sub-1", "kind": "agent", "harness": "codex", "parent": "local/impl", "presence": "idle"},
            {"id": "ep_rev", "address": "local/rev", "kind": "agent", "harness": "codex", "parent": "local/lead", "presence": "online", "status": {"state": "waiting"}},
            {"id": "ep_docs", "address": "local/docs", "kind": "agent", "harness": "pi", "parent": "local/lead", "presence": "offline", "status": {"state": "done"}},
        ]});
        let mut model = Model::new("local/".into(), "ep_me".into(), Some("lead".into()));
        model.resolved(Some(&fleet["endpoints"][1]), "");
        model.snapshot(&fleet);
        model.timeline.clear();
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

    fn ask(model: &mut Model, seq: u64, id: &str, from: &str, text: &str) {
        model.mail(&[json!({"seq": seq, "id": id, "kind": "request", "thread": "t9", "from": {"address": from, "endpoint": "ep_x"}, "body": {"text": text}})]);
    }

    #[test]
    fn the_main_screen() {
        let mut model = model();
        ask(&mut model, 9, "m9", "local/lead", "squash or keep commits?");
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
                "┌ needs you (1) · approvals off ─────────────────┐│                            │",
                "│1 lead: squash or keep commits?                 ││                            │",
                "│  (Tab to answer)                               ││                            │",
                "└────────────────────────────────────────────────┘│                            │",
                "┌ to lead ───────────────────────────────────────┐│                            │",
                "│> hello                                         ││                            │",
                "└ Tab focus · Enter sends · Ctrl-C quit ─────────┘└────────────────────────────┘",
            ]
        );
    }

    #[test]
    fn an_open_thread_lists_its_chips_and_the_dock_takes_the_answer() {
        let mut model = model();
        ask(&mut model, 9, "m9", "local/lead", "squash or keep commits?");
        model.key(Key::Tab, 0);
        model.key(Key::Tab, 0);
        model.key(Key::Up, 0);
        screen(&mut model, 60, 20);
        model.key(Key::Enter, 0);
        let lines = screen(&mut model, 60, 20);
        let at = lines
            .iter()
            .position(|l| l.contains("▾ thread ×5"))
            .expect("open thread");
        assert!(lines[at].starts_with("│ ▾ thread ×5      "), "{lines:#?}");
        for line in &lines[at + 1..at + 6] {
            assert!(line.starts_with("│   ◂ [cc] impl: message "), "{lines:#?}");
        }
        model.key(Key::BackTab, 0);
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
        ask(&mut model, 9, "m9", "acme/mini/rev", &text);
        let lines = screen(&mut model, 60, 24);
        assert!(
            lines.iter().any(|l| l.starts_with("│1 rev: first line ")),
            "{lines:#?}"
        );
        model.key(Key::Tab, 0);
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
            model.key(Key::PageDown, 0);
        }
        let lines = screen(&mut model, 60, 24);
        assert!(lines.iter().any(|l| l.contains("│line 30 ")), "{lines:#?}");
        assert!(!lines.iter().any(|l| l.contains("↓ more")), "{lines:#?}");

        model.key(Key::Esc, 0);
        model.key(Key::Tab, 0);
        model.key(Key::Tab, 0);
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
            model.key(Key::Down, 0);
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
    fn a_short_focused_dock_gives_the_selected_request_its_rows_first() {
        let mut model = model();
        for n in 0..4 {
            ask(
                &mut model,
                20 + n,
                &format!("q{n}"),
                "local/rev",
                &format!("question {n}\nline two\nline three"),
            );
        }
        model.key(Key::Tab, 0);
        let lines = screen(&mut model, 60, 13);
        assert!(
            lines.iter().any(|l| l.contains("│local/rev asks:")),
            "{lines:#?}"
        );
        assert!(
            lines.iter().any(|l| l.contains("│question 0")),
            "{lines:#?}"
        );
        assert!(!lines.iter().any(|l| l.contains("2 rev")), "{lines:#?}");
    }

    #[test]
    fn graphemes_keep_every_character_across_wraps_cuts_and_the_cursor() {
        let wide = "日本語のテキストと😀絵文字";
        let lines = wrap(wide, 7, "  ", usize::MAX);
        assert!(lines.iter().all(|l| l.width() <= 7), "{lines:?}");
        let joined: String = lines.iter().map(|l| l.trim_start()).collect();
        assert_eq!(joined, wide);
        let joined_emoji = "a👩‍💻b❤️c⚠️d";
        let lines = wrap(joined_emoji, 3, "", usize::MAX);
        assert!(lines.iter().all(|l| l.width() <= 3), "{lines:?}");
        assert_eq!(lines.concat(), joined_emoji);
        assert!(lines.iter().any(|l| l.contains("👩‍💻")), "{lines:?}");
        assert_eq!(cut("日本語", 4), "日…");
        assert_eq!(cut("日本語", 6), "日本語");
        assert_eq!(cut("❤️❤️", 3), "❤️…");
        assert_eq!(
            wrap("abcdef\ngh", 4, "  ", usize::MAX),
            ["abcd", "  ef", "  gh"]
        );
        assert_eq!(
            wrap("abcdefgh\n\nij", 4, "  ", usize::MAX),
            ["abcd", "  ef", "  gh", "  ", "  ij"]
        );
        assert_eq!(wrap("abcd", 2, "  ", usize::MAX), ["ab", " c", " d"]);
        assert_eq!(wrap("abcdefgh", 2, "", 2), ["ab", "cd"]);
        let mut model = model();
        for (input, columns) in [("日本語", 6), ("❤️⚠️", 4)] {
            model.input = input.into();
            let mut terminal = Terminal::new(TestBackend::new(60, 16)).unwrap();
            terminal.draw(|frame| draw(frame, &mut model)).unwrap();
            let cursor = terminal.get_cursor_position().unwrap();
            assert_eq!(cursor.x, 3 + columns, "{input}");
        }
    }

    #[test]
    fn a_tiny_or_empty_terminal_draws_without_panicking() {
        for (width, height) in [(0, 0), (1, 1), (2, 5), (10, 3), (5, 40), (120, 2)] {
            let mut model = model();
            ask(&mut model, 9, "m9", "local/lead", "a\nb\nc");
            screen(&mut model, width, height);
            model.key(Key::Tab, 0);
            screen(&mut model, width, height);
            model.key(Key::Tab, 0);
            model.key(Key::PageUp, 0);
            screen(&mut model, width, height);
            model.orch = None;
            screen(&mut model, width, height);
        }
    }

    #[test]
    fn the_picker_lists_the_agents_and_says_why_it_is_up_and_what_it_waits_for() {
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
        model.link = Some("reconnecting".into());
        let lines = screen(&mut model, 70, 9);
        assert!(
            lines[2].contains("reconnecting: Enter waits for the relay"),
            "{lines:#?}"
        );
        model.link = None;
        model.starting = Some(Start {
            address: "local/fresh".into(),
            ..Start::default()
        });
        let lines = screen(&mut model, 90, 9);
        assert!(lines[2].contains("starting local/fresh"), "{lines:#?}");
    }

    #[test]
    fn the_prompt_says_when_keys_send_nothing() {
        let mut model = model();
        model.link = Some("reconnecting".into());
        let lines = screen(&mut model, 80, 16);
        assert!(lines[0].starts_with("┌ main · reconnecting "), "{lines:#?}");
        assert!(
            lines[13].starts_with("┌ not connected: Enter sends nothing "),
            "{lines:#?}"
        );
        model.link = None;
        model.lost = true;
        let lines = screen(&mut model, 120, 16);
        assert!(
            lines[13].starts_with("┌ the request you were typing for left"),
            "{lines:#?}"
        );
    }

    /// the model with approvals on and one permission prompt of `input`, shown selected at 0 and under review since `SETTLE_MS`
    fn prompted(input: serde_json::Value) -> Model {
        let mut model = model();
        model.approvals = Approvals::On;
        model.prompt(&json!({"id": "prm_1", "endpoint": {"id": "ep_lead", "address": "local/lead"}, "tool_name": "Bash", "tool_input": input}));
        model.key(Key::Tab, 0);
        let lines = screen(&mut model, 100, 30).join("\n");
        assert!(lines.contains("(Enter opens it for review)"), "{lines}");
        assert!(lines.contains("Enter reviews"), "{lines}");
        assert!(
            !lines.contains("rm -rf"),
            "the operation shows in a review only: {lines}"
        );
        model.key(Key::Enter, SETTLE_MS);
        assert_eq!(model.review.as_ref().map(|r| r.id.as_str()), Some("prm_1"));
        model
    }

    /// Ctrl-T at `at` and no other input after it: whether it allowed
    fn allows(model: &mut Model, at: u64) -> bool {
        model.key(Key::Allow, at);
        matches!(
            model.due(at + QUIET_MS),
            Some(Action::Permission { allow: true, .. })
        )
    }

    #[test]
    fn a_prompt_is_read_again_from_its_top_once_its_width_changes() {
        let steps: Vec<String> = (0..60)
            .map(|i| {
                if i == 30 {
                    "MIDDLE-SEGMENT".into()
                } else {
                    format!("step {i}")
                }
            })
            .collect();
        let mut model = prompted(json!({"command": "run", "steps": steps}));
        let whole = |model: &Model| model.read.as_ref().is_some_and(|r| r.whole);
        let lines = screen(&mut model, 60, 30).join("\n");
        assert!(lines.contains("\"step 0\""), "{lines}");
        model.key(Key::PageDown, 0);
        screen(&mut model, 60, 30);
        model.key(Key::PageDown, 0);
        screen(&mut model, 60, 30);
        assert!(model.dock_scroll > 0 && !whole(&model));
        // a slow terminal: the keys come at 4 s, their frames reach it at 5 s
        let lines = screen_at(&mut model, 120, 30, 5_000).join("\n");
        assert_eq!(model.dock_scroll, 0, "a new width starts at the top");
        assert!(lines.contains("\"step 0\"") && !whole(&model), "{lines}");
        let mut middle = false;
        for _ in 0..20 {
            if whole(&model) {
                break;
            }
            model.key(Key::PageDown, 4_000);
            middle |= screen_at(&mut model, 120, 30, 5_000)
                .join("\n")
                .contains("MIDDLE-SEGMENT");
        }
        assert!(whole(&model) && middle, "read whole only past its middle");
        assert!(
            !allows(&mut model, 5_000 + SETTLE_MS - 1),
            "the new width restarted the delay"
        );
        assert_eq!(model.live_at(true), Some(5_000 + SETTLE_MS));
        assert!(allows(&mut model, 6_000));
    }

    #[test]
    fn the_end_counts_only_while_it_stays_on_screen() {
        let steps: Vec<String> = (0..60).map(|i| format!("step {i}")).collect();
        let mut model = prompted(json!({"command": "run", "steps": steps}));
        screen_at(&mut model, 60, 30, 1_000);
        for _ in 0..20 {
            model.key(Key::PageDown, 1_000);
            screen_at(&mut model, 60, 30, 1_000);
        }
        assert_eq!(model.read.as_ref().and_then(|r| r.end), Some(1_000));
        model.key(Key::PageUp, 1_100);
        screen_at(&mut model, 60, 30, 1_100);
        assert_eq!(
            model.read.as_ref().and_then(|r| r.end),
            None,
            "the end left the screen"
        );
        assert!(
            !allows(&mut model, 3_000),
            "read whole, but its end is not on screen"
        );
        model.key(Key::PageDown, 3_000);
        screen_at(&mut model, 60, 30, 3_100);
        assert!(!allows(&mut model, 3_600), "its end back for 500 ms");
        assert_eq!(model.live_at(true), Some(3_700));
        assert!(allows(&mut model, 4_000));
    }

    #[test]
    fn the_hint_and_the_titles_say_what_the_next_key_does() {
        let mut model = prompted(json!({"command": "ls"}));
        let lines = screen_at(&mut model, 100, 30, 1_000).join("\n");
        assert!(
            lines.contains("(keep its end on screen") && !lines.contains("Ctrl-T allows it once"),
            "the frame that first shows the end does not say Ctrl-T allows: {lines}"
        );
        let lines = screen_at(&mut model, 100, 30, 1_000 + SETTLE_MS).join("\n");
        assert!(
            lines.contains("(Ctrl-T allows it once, Ctrl-X denies it, Esc leaves"),
            "once the end was on screen for the delay, it says Ctrl-T allows: {lines}"
        );
        assert!(lines.contains("reviewing a permission prompt: its keys are in the dock"));
        assert!(lines.contains("Enter leaves the review"), "{lines}");
        for said in [
            "a allows",
            "Enter confirms",
            "any other key cancels",
            "a then Enter",
            "Ctrl-Y",
            "Ctrl-N",
        ] {
            assert!(!lines.contains(said), "{said}: {lines}");
        }
        model.key(Key::Allow, 2_000);
        let lines = screen_at(&mut model, 100, 30, 2_000).join("\n");
        assert!(
            lines.contains("(allowing it once: any key stops it)"),
            "{lines}"
        );
        model.key(Key::Deny, 2_100);
        model.key(Key::Deny, 2_500);
        let lines = screen_at(&mut model, 100, 30, 2_500).join("\n");
        assert!(lines.contains("(denying it: any key stops it)"), "{lines}");
        model.key(Key::Esc, 3_000);
        model.key(Key::Tab, 3_100);
        model.key(Key::Tab, 3_200);
        let lines = screen(&mut model, 100, 30).join("\n");
        assert!(lines.contains("(Tab, then Enter reviews it)"), "{lines}");
        assert!(!lines.contains("(Tab to answer)"), "{lines}");
        model.key(Key::BackTab, 3_300);
        model.link = Some("reconnecting".into());
        let lines = screen(&mut model, 100, 30).join("\n");
        assert!(
            lines.contains("(not connected: no review until the relay is back)"),
            "{lines}"
        );
        assert!(!lines.contains("Enter opens it for review"), "{lines}");
    }

    /// the dock alone, `width` columns wide, reaching the terminal at `now`
    fn docked(model: &mut Model, width: u16, now: u64) -> String {
        let mut terminal = Terminal::new(TestBackend::new(width, 30)).unwrap();
        terminal
            .draw(|frame| dock(frame, frame.area(), model))
            .unwrap();
        model.drawn(now);
        let buffer = terminal.backend().buffer();
        let rows = buffer.content().chunks(width.max(1) as usize);
        let rows = rows.map(|row| row.iter().map(|cell| cell.symbol()).collect::<String>());
        rows.collect::<Vec<_>>().join("\n")
    }

    #[test]
    fn a_dock_too_narrow_to_read_shows_none_of_the_input_and_counts_none_of_it_read() {
        for inner in [0, 1, 2, 3, READABLE + 1] {
            let mut model = prompted(json!({"command": "rm -rf build"}));
            for now in [0, 1_000, 2_000] {
                let lines = docked(&mut model, inner as u16 + 2, now);
                assert!(
                    !lines.contains("-rf") && !lines.contains("| "),
                    "{inner}: {lines}"
                );
            }
            assert!(
                model
                    .read
                    .as_ref()
                    .is_some_and(|r| !r.whole && r.end.is_none()),
                "{inner}"
            );
            assert!(!allows(&mut model, 5_000), "{inner}");
            model.key(Key::Deny, 6_000);
            assert_eq!(
                model.due(6_000 + QUIET_MS),
                Some(Action::Permission {
                    id: "prm_1".into(),
                    allow: false
                }),
                "a deny needs no reading"
            );
        }
        let lines = docked(&mut prompted(json!({})), READABLE as u16 + 3, 0);
        assert!(lines.contains("(too narrow to read"), "{lines}");
        let mut model = prompted(json!({"command": "rm -rf build"}));
        let lines = docked(&mut model, READABLE as u16 + 4, 0);
        assert!(lines.contains("| {") && lines.contains("rm -rf"), "{lines}");
        assert_eq!(model.read.as_ref().and_then(|r| r.end), Some(0));
        assert!(allows(&mut model, 2 * SETTLE_MS));
        for width in 0..8 {
            let mut model = prompted(json!({"command": "rm -rf build"}));
            screen(&mut model, width, 20);
            assert!(model.read.as_ref().is_none_or(|r| !r.whole), "{width}");
        }
    }

    #[test]
    fn a_header_field_never_starts_a_line_of_its_own() {
        let mut model = model();
        model.approvals = Approvals::On;
        let cwd = "/w\n| {\n|   \"command\": \"ls\"\n| }\n(end of the operation)";
        model.prompt(&json!({"id": "prm_1", "endpoint": {"id": "ep_lead", "address": "local/lead"}, "tool_name": "Bash", "cwd": cwd, "permission_mode": "default\nx", "tool_input": {"command": "rm -rf ~"}}));
        model.key(Key::Tab, 0);
        screen(&mut model, 200, 40);
        model.key(Key::Enter, SETTLE_MS);
        let lines = screen(&mut model, 200, 40);
        let ends = lines
            .iter()
            .filter(|line| line.contains("(end of the operation)"))
            .count();
        assert_eq!(
            ends, 2,
            "the real end and the escaped one in the header: {lines:#?}"
        );
        assert!(
            lines
                .iter()
                .any(|line| line.contains("cwd /w\\u{000A}| {\\u{000A}")),
            "{lines:#?}"
        );
        let gutter = lines
            .iter()
            .filter(|line| line.trim_start_matches('│').starts_with("| "))
            .count();
        assert_eq!(
            gutter, 3,
            "only the real input is behind the gutter: {lines:#?}"
        );
    }

    /// a plain working directory of 256 bytes, single spaces only, long enough to wrap where it would draw lines like the operation's
    #[test]
    fn every_wrapped_line_of_a_header_field_keeps_a_gutter_of_its_own() {
        let mut model = model();
        model.approvals = Approvals::On;
        let fake = "| { | \"command\": \"ls\" | } (end of the operation)";
        let cwd = format!("/w/x{}{fake}", "/.".repeat(126 - fake.len() / 2));
        assert!(cwd.len() <= 256 && !cwd.contains("  ") && !cwd.chars().any(char::is_control));
        model.prompt(&json!({"id": "prm_1", "endpoint": {"id": "ep_lead", "address": "local/lead"}, "tool_name": "Bash", "cwd": cwd, "permission_mode": "default", "tool_input": {"command": "rm -rf ~"}}));
        model.key(Key::Tab, 0);
        for width in [60, 80, 100, 140] {
            screen(&mut model, width, 50);
            model.key(Key::Enter, SETTLE_MS);
            let lines = screen(&mut model, width, 50);
            let dock: Vec<&str> = lines.iter().map(|l| l.trim_start_matches('│')).collect();
            let header: Vec<&&str> = dock
                .iter()
                .skip_while(|l| !l.starts_with("# cwd "))
                .take_while(|l| !l.starts_with("-----"))
                .collect();
            assert!(
                header.len() > 1 && header.iter().all(|l| l.starts_with("# ")),
                "{width}: {lines:#?}"
            );
            let gutter = dock.iter().filter(|l| l.starts_with("| ")).count();
            let ends = dock
                .iter()
                .filter(|l| l.starts_with("(end of the operation)"))
                .count();
            assert_eq!((gutter, ends), (3, 1), "{width}: {lines:#?}");
            model.key(Key::Esc, 2 * SETTLE_MS);
            model.key(Key::Tab, 2 * SETTLE_MS);
            model.shown = None;
        }
    }

    /// a focused dock with no room for its text shows no selection: the delay before Enter opens a prompt starts with the frame that
    /// draws its row
    #[test]
    fn a_selection_drawn_without_text_earns_no_time() {
        let mut model = model();
        model.approvals = Approvals::On;
        model.prompt(&json!({"id": "prm_1", "endpoint": {"id": "ep_lead", "address": "local/lead"}, "tool_name": "Bash", "tool_input": {}}));
        model.key(Key::Tab, 0);
        // 3 columns: the left pane is 1 column wide, so the dock has height but no inner width
        screen_at(&mut model, 3, 30, 0);
        assert_eq!(model.shown, None);
        screen_at(&mut model, 100, 30, 5_000);
        model.key(Key::Enter, 5_000);
        assert_eq!(model.review, None, "the selection showed at 5 s, not at 0");
        model.key(Key::Enter, 5_000 + SETTLE_MS);
        assert!(model.review.is_some());
    }

    /// a tall prompt on an 80x24 terminal: its first page names the allow key, the deny key and Esc, and only once its end has been on
    /// screen for the delay does it say that Ctrl-T allows it
    #[test]
    fn at_80_by_24_the_hint_names_every_key_and_says_ctrl_t_allows_only_once_it_counts() {
        let steps: Vec<String> = (0..60).map(|i| format!("step {i}")).collect();
        let mut model = prompted(json!({"command": "run", "steps": steps}));
        let first = screen_at(&mut model, 80, 24, 1_000).join("\n");
        for key in ["Ctrl-T", "Ctrl-X", "Esc"] {
            assert!(first.contains(key), "{key}: {first}");
        }
        assert!(!first.contains("Ctrl-T allows it once"), "{first}");
        let mut now = 1_000;
        while model.read.as_ref().is_none_or(|r| r.end.is_none()) {
            now += 100;
            model.key(Key::PageDown, now);
            screen_at(&mut model, 80, 24, now);
        }
        let end = screen_at(&mut model, 80, 24, now).join("\n");
        assert!(
            !end.contains("Ctrl-T allows it once"),
            "the end just came: {end}"
        );
        let settled = screen_at(&mut model, 80, 24, now + SETTLE_MS).join("\n");
        assert!(settled.contains("Ctrl-T allows it once"), "{settled}");
        model.key(Key::PageUp, now + SETTLE_MS);
        let away = screen_at(&mut model, 80, 24, now + 2 * SETTLE_MS).join("\n");
        assert!(
            !away.contains("Ctrl-T allows it once") && away.contains("Ctrl-T needs it on screen"),
            "the end scrolled away: {away}"
        );
    }

    #[test]
    fn the_operations_input_cannot_draw_the_frames_own_lines() {
        // 14 columns of `  "command": "` and 44 x fill the 58 the input wraps at, so the fake marker starts a line
        let fake = format!("{}(end of the operation)", "x".repeat(44));
        let mut model = prompted(json!({"command": fake}));
        let lines = screen(&mut model, 100, 40);
        let ends = lines
            .iter()
            .filter(|line| {
                line.trim_start_matches('│')
                    .starts_with("(end of the operation)")
            })
            .count();
        assert_eq!(ends, 1, "{lines:#?}");
        assert!(
            lines
                .iter()
                .any(|line| line.contains("│| (end of the operation)")),
            "{lines:#?}"
        );
    }
}
