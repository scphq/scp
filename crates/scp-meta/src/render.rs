//! The screen: the view model drawn into a ratatui frame. No I/O.

use crate::model::{Chip, Dir, Entry, Focus, Model, badge, glyph, name};
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Position, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::Line;
use ratatui::widgets::{Block, Paragraph};
use scp_cli::fleet::view::quoted;

/// the most requests the dock lists at once
const DOCK_ROWS: usize = 4;

pub fn draw(frame: &mut Frame, model: &Model) {
    let Some(orch) = model.orch.as_deref() else {
        return picker(frame, model);
    };
    let [left, right] =
        Layout::horizontal([Constraint::Percentage(62), Constraint::Fill(1)]).areas(frame.area());
    let dock_height = model.dock.len().min(DOCK_ROWS) as u16 + 3;
    let [main, dock_area, input] = Layout::vertical([
        Constraint::Min(3),
        Constraint::Length(dock_height),
        Constraint::Length(3),
    ])
    .areas(left);
    timeline(frame, main, model, orch);
    dock(frame, dock_area, model);
    prompt(frame, input, model, orch);
    fleet(frame, right, model, orch);
}

fn block(title: String, focused: bool) -> Block<'static> {
    let block = Block::bordered().title(format!(" {title} "));
    if focused {
        block.border_style(Style::new().add_modifier(Modifier::BOLD))
    } else {
        block
    }
}

/// `text` cut to `width` characters, an ellipsis marking the cut
fn cut(text: &str, width: usize) -> String {
    if text.chars().count() <= width {
        return text.to_owned();
    }
    let kept: String = text.chars().take(width.saturating_sub(1)).collect();
    format!("{kept}…")
}

/// `text` broken into lines of at most `width` characters; `indent` starts every line after the first.
/// shortcut: breaks mid-word and counts characters, not display width; a word wrap would read better
fn wrap(text: &str, width: usize, indent: &str) -> Vec<String> {
    let room = width.saturating_sub(indent.chars().count()).max(1);
    let mut lines: Vec<String> = Vec::new();
    for line in text.split('\n') {
        let chars: Vec<char> = line.chars().collect();
        let mut rest = chars.as_slice();
        loop {
            let (lead, take) = if lines.is_empty() {
                ("", width.max(1))
            } else {
                (indent, room)
            };
            let (head, tail) = rest.split_at(take.min(rest.len()));
            lines.push(format!("{lead}{}", head.iter().collect::<String>()));
            rest = tail;
            if rest.is_empty() {
                break;
            }
        }
    }
    lines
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
        .map(|(text, item)| {
            let line = Line::from(text);
            if Some(item) == selected {
                line.style(Style::new().add_modifier(Modifier::REVERSED))
            } else {
                line
            }
        })
        .collect()
}

fn inner(area: Rect) -> (usize, usize) {
    (
        area.width.saturating_sub(2) as usize,
        area.height.saturating_sub(2) as usize,
    )
}

fn chip_line(model: &Model, chip: &Chip) -> String {
    let arrow = match chip.dir {
        Dir::Out => '▸',
        Dir::In => '◂',
    };
    let harness = model.agent(&chip.other).and_then(|a| a.harness.as_deref());
    format!("{arrow} [{}] {}", badge(harness), name(&chip.other))
}

fn timeline(frame: &mut Frame, area: Rect, model: &Model, orch: &str) {
    let (width, height) = inner(area);
    let mut lines: Vec<(String, usize)> = Vec::new();
    for (at, entry) in model.timeline.iter().enumerate() {
        let mut add = |texts: Vec<String>| lines.extend(texts.into_iter().map(|t| (t, at)));
        match entry {
            Entry::You(text) => add(wrap(&format!("you: {text}"), width, "  ")),
            Entry::Said { from, text } => {
                add(wrap(&format!("{}: {text}", name(from)), width, "  "))
            }
            Entry::Thread { chips, open, .. } => {
                let one = |chip: &Chip| format!(" {}: {}", chip_line(model, chip), chip.kind);
                match chips.as_slice() {
                    [chip] => add(vec![cut(&one(chip), width)]),
                    [.., last] if !open => add(vec![cut(
                        &format!(
                            " {} ×{} (thread collapsed)",
                            chip_line(model, last),
                            chips.len()
                        ),
                        width,
                    )]),
                    _ => {
                        let mut texts = vec![cut(&format!(" ▾ thread ×{}", chips.len()), width)];
                        texts.extend(
                            chips
                                .iter()
                                .map(|chip| cut(&format!("  {}", one(chip)), width)),
                        );
                        add(texts);
                    }
                }
            }
            Entry::Answered {
                to,
                question,
                answer,
            } => add(wrap(
                &format!("✓ you → {}: {answer} (re: {question})", name(to)),
                width,
                "  ",
            )),
            Entry::Note(text) => add(wrap(&format!("! {text}"), width, "  ")),
        }
    }
    if lines.is_empty() {
        lines.push((
            cut(
                &format!("nothing yet: type below to message {}", name(orch)),
                width,
            ),
            usize::MAX,
        ));
    }
    let selected = (model.focus == Focus::Timeline).then_some(model.timeline_at);
    let text = window(lines, height, selected);
    frame.render_widget(
        Paragraph::new(text).block(block("main".into(), model.focus == Focus::Timeline)),
        area,
    );
}

fn dock(frame: &mut Frame, area: Rect, model: &Model) {
    let (width, _) = inner(area);
    let focused = model.focus == Focus::Dock;
    let skip = model.dock_at.saturating_sub(DOCK_ROWS - 1);
    let mut lines: Vec<Line> = model
        .dock
        .iter()
        .enumerate()
        .skip(skip)
        .take(DOCK_ROWS)
        .map(|(i, ask)| {
            let first = ask.text.lines().next().unwrap_or("");
            let line = Line::from(cut(
                &format!("{} {}: {first}", i + 1, name(&ask.from)),
                width,
            ));
            if focused && i == model.dock_at {
                line.style(Style::new().add_modifier(Modifier::REVERSED))
            } else {
                line
            }
        })
        .collect();
    let hint = match (model.dock.is_empty(), focused) {
        (true, _) => "nothing waiting",
        (false, true) => "  (type an answer, Enter sends)",
        (false, false) => "  (Tab to answer)",
    };
    lines.push(Line::from(cut(hint, width)));
    let title = format!("needs you ({})", model.dock.len());
    frame.render_widget(Paragraph::new(lines).block(block(title, focused)), area);
}

fn prompt(frame: &mut Frame, area: Rect, model: &Model, orch: &str) {
    let (width, _) = inner(area);
    let title = match model.dock.get(model.dock_at) {
        Some(ask) if model.focus == Focus::Dock => format!("reply to {}", name(&ask.from)),
        _ => format!("to {}", name(orch)),
    };
    let typing = matches!(model.focus, Focus::Input | Focus::Dock);
    let shown: String = {
        let chars: Vec<char> = model.input.chars().collect();
        let room = width.saturating_sub(3);
        chars[chars.len().saturating_sub(room)..].iter().collect()
    };
    let block = block(title, typing).title_bottom(" Tab focus · Enter send · Ctrl-C quit ");
    frame.render_widget(Paragraph::new(format!("> {shown}")).block(block), area);
    if typing {
        let x = area.x + 3 + shown.chars().count() as u16;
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
    let column = heads.iter().map(|h| h.chars().count()).max().unwrap_or(0) + 2;
    let mut lines: Vec<(String, usize)> = Vec::new();
    for (at, (row, head)) in rows.iter().zip(heads).enumerate() {
        let (glyph, word) = glyph(row.agent);
        let pad = column - head.chars().count();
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
            cut(&format!("{} is not on the relay", orch), width),
            usize::MAX,
        ));
    }
    let selected = (model.focus == Focus::Fleet).then_some(model.fleet_at);
    let text = window(lines, height, selected);
    frame.render_widget(
        Paragraph::new(text).block(block("fleet".into(), model.focus == Focus::Fleet)),
        area,
    );
}

fn picker(frame: &mut Frame, model: &Model) {
    let area = frame.area();
    let (width, height) = inner(area);
    let mut lines: Vec<(String, usize)> = model
        .pickable()
        .into_iter()
        .enumerate()
        .map(|(at, agent)| {
            let (glyph, word) = glyph(agent);
            let mark = if at == model.picked { '>' } else { ' ' };
            let harness = badge(agent.harness.as_deref());
            (
                cut(
                    &format!("{mark} {}  [{harness}] {glyph} {word}", agent.address),
                    width,
                ),
                at,
            )
        })
        .collect();
    if lines.is_empty() {
        lines.push(("no agents on the relay yet".into(), usize::MAX));
    }
    let block = Block::bordered()
        .title(" swarm meta: pick the orchestrator ")
        .title_bottom(" ↑↓ choose · Enter attaches · Esc quits ");
    frame.render_widget(
        Paragraph::new(window(lines, height, Some(model.picked))).block(block),
        area,
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Ask;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use serde_json::json;

    /// the screen as text, one string per row
    pub fn screen(model: &Model, width: u16, height: u16) -> Vec<String> {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal.draw(|frame| draw(frame, model)).unwrap();
        let buffer = terminal.backend().buffer();
        buffer
            .content()
            .chunks(width as usize)
            .map(|row| row.iter().map(|cell| cell.symbol()).collect::<String>())
            .collect()
    }

    fn model() -> Model {
        let mut model = Model::new("local/".into(), Some("local/lead".into()));
        model.snapshot(&json!({"endpoints": [
            {"address": "local/", "kind": "human", "presence": "online"},
            {"address": "local/lead", "kind": "agent", "harness": "claude-code", "presence": "online", "status": {"state": "working"}},
            {"address": "local/impl", "kind": "agent", "harness": "claude-code", "parent": "local/lead", "presence": "online", "status": {"state": "working", "note": "writing hook tests"}},
            {"address": "local/sub-1", "kind": "agent", "harness": "codex", "parent": "local/impl", "presence": "idle"},
            {"address": "local/rev", "kind": "agent", "harness": "codex", "parent": "local/lead", "presence": "online", "status": {"state": "waiting"}},
            {"address": "local/docs", "kind": "agent", "harness": "pi", "parent": "local/lead", "presence": "offline", "status": {"state": "done"}},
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
        model.dock.push(Ask {
            id: "m9".into(),
            thread: "t9".into(),
            from: "local/lead".into(),
            text: "squash or keep commits?".into(),
        });
        model
    }

    #[test]
    fn the_main_screen() {
        let mut model = model();
        model.input = "hello".into();
        assert_eq!(
            screen(&model, 80, 16),
            [
                "┌ main ──────────────────────────────────────────┐┌ fleet ─────────────────────┐",
                "│you: ship the kimi harness                      ││▾ lead       ● working      │",
                "│lead: plan is 3 workers, starting now           ││  ▾ impl     ● working      │",
                "│ ◂ [cx] rev: reply                              ││    \"writing hook tests\"    │",
                "│ ▸ [cc] impl: message                           ││      sub-1  ○ idle         │",
                "│ ◂ [cc] impl ×5 (thread collapsed)              ││    rev      ◐ waiting      │",
                "│                                                ││    docs     ✓ done         │",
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
        model.focus = Focus::Timeline;
        model.timeline_at = 4;
        if let Some(Entry::Thread { open, .. }) = model.timeline.get_mut(4) {
            *open = true;
        }
        let lines = screen(&model, 60, 20);
        let at = lines
            .iter()
            .position(|l| l.contains("▾ thread ×5"))
            .expect("open thread");
        assert!(lines[at].starts_with("│ ▾ thread ×5      "), "{lines:#?}");
        for line in &lines[at + 1..at + 6] {
            assert!(line.starts_with("│   ◂ [cc] impl: message "), "{lines:#?}");
        }
        model.focus = Focus::Dock;
        model.input = "squash".into();
        let lines = screen(&model, 60, 20);
        assert!(
            lines[15].contains("(type an answer, Enter sends)"),
            "{lines:#?}"
        );
        assert!(lines[17].starts_with("┌ reply to lead "), "{lines:#?}");
        assert!(lines[18].starts_with("│> squash "), "{lines:#?}");
    }

    #[test]
    fn the_picker_lists_the_agents() {
        let mut model = model();
        model.orch = None;
        model.picked = 1;
        assert_eq!(
            screen(&model, 50, 7),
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
        model.picked = 4;
        let lines = screen(&model, 50, 5);
        assert_eq!(
            lines[1],
            "│  local/sub-1  [cx] ○ idle                      │"
        );
        assert_eq!(
            lines[3],
            "│> local/docs  [pi] ✓ done                       │"
        );
    }

    #[test]
    fn long_lines_wrap_and_chips_cut() {
        assert_eq!(wrap("abcdef\ngh", 4, "  "), ["abcd", "  ef", "  gh"]);
        assert_eq!(
            wrap("abcdefgh\n\nij", 4, "  "),
            ["abcd", "  ef", "  gh", "  ", "  ij"]
        );
        assert_eq!(cut("abcdef", 4), "abc…");
        assert_eq!(cut("abc", 4), "abc");
    }
}
