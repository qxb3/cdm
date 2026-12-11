//! The interactive picker.
//!
//! Search-first, like the fzf prompt it replaces: typing filters the merged
//! tree, arrows move. The UI is drawn to **stderr** and the chosen path is
//! the only thing written to stdout, so `cd $(cdm)` (or the shell function
//! from `cdm init`) receives nothing but the path — and nothing at all when
//! the user cancels.

use crate::config::{Stats, UiConfig};
use crate::tree::{effective_collapsed, flatten, Node, Row};
use anyhow::Result;
use crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};
use crossterm::terminal::{
    disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen,
};
use crossterm::ExecutableCommand;
use ratatui::backend::CrosstermBackend;
use ratatui::layout::{Alignment, Constraint, Layout, Margin, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
use ratatui::Terminal;
use std::collections::HashSet;
use std::io::stderr;
use std::path::PathBuf;

struct RestoreOnDrop;
impl Drop for RestoreOnDrop {
    fn drop(&mut self) {
        restore();
    }
}

fn restore() {
    let _ = disable_raw_mode();
    let _ = stderr().execute(LeaveAlternateScreen);
    let _ = crossterm::cursor::Show;
}

struct State {
    query: String,
    /// Path of the currently selected row, tracked so the
    /// expand_current_only behavior knows what to expand around.
    current_path: Option<PathBuf>,
    collapsed: HashSet<PathBuf>,
    selected: usize,
    offset: usize,
    page_height: usize,
}

impl State {
    fn rows(&mut self, forest: &[Node], stats: &Stats, ui: &UiConfig) -> Vec<Row> {
        let collapsed = effective_collapsed(
            forest,
            ui.expand_behavior,
            self.query.is_empty(),
            &self.collapsed,
            self.current_path.as_deref(),
        );
        let rows = flatten(forest, &self.query, &collapsed, stats, ui.search_location);
        if let Some(row) = rows.get(self.selected) {
            self.current_path = Some(row.path.clone());
        }
        rows
    }

    fn reset_selection(&mut self, rows: &[Row]) {
        // While filtering, land on the *best* direct match — not the first
        // one in tree order, and not an ancestor kept visible only to hold
        // the tree together. Ties go to the earliest row.
        let best_match = if self.query.is_empty() {
            None
        } else {
            rows.iter()
                .enumerate()
                .filter(|(_, r)| !r.missing && !r.matched.is_empty())
                .max_by_key(|(i, r)| (r.score, std::cmp::Reverse(*i)))
                .map(|(i, _)| i)
        };
        self.selected = best_match
            .or_else(|| rows.iter().position(|r| !r.missing))
            .unwrap_or(0);
        self.offset = 0;
    }

    fn move_by(&mut self, rows: &[Row], delta: i32) {
        if rows.is_empty() || rows.iter().all(|r| r.missing) {
            return;
        }
        let step = delta.signum();
        let len = rows.len() as i32;
        let mut index = (self.selected as i32 + delta).rem_euclid(len);
        // From the landing spot, walk in the same direction (wrapping)
        // until a selectable row is reached.
        for _ in 0..rows.len() {
            if !rows[index as usize].missing {
                self.selected = index as usize;
                return;
            }
            index = (index + step).rem_euclid(len);
        }
    }

    fn move_to_edge(&mut self, rows: &[Row], last: bool) {
        let position = if last {
            rows.iter().rposition(|r| !r.missing)
        } else {
            rows.iter().position(|r| !r.missing)
        };
        if let Some(position) = position {
            self.selected = position;
        }
    }
}

fn parent_index(rows: &[Row], index: usize) -> Option<usize> {
    let depth = rows.get(index)?.depth;
    (0..index).rev().find(|&i| rows[i].depth < depth)
}

/// Run the picker. `Ok(None)` means the user cancelled.
pub fn pick(
    forest: &[Node],
    initial_query: &str,
    stats: &Stats,
    ui: &UiConfig,
) -> Result<Option<PathBuf>> {
    let mut state = State {
        query: initial_query.to_string(),
        current_path: None,
        collapsed: HashSet::new(),
        selected: 0,
        offset: 0,
        page_height: 10,
    };
    let initial_rows = state.rows(forest, stats, ui);
    state.reset_selection(&initial_rows);

    enable_raw_mode()?;
    let _guard = RestoreOnDrop;
    stderr().execute(EnterAlternateScreen)?;
    let backend = CrosstermBackend::new(stderr());
    let mut terminal = Terminal::new(backend)?;
    terminal.clear()?;

    loop {
        let rows = state.rows(forest, stats, ui);
        terminal.draw(|frame| {
            let horizontal = 2u16
                .saturating_add(ui.margin)
                .min((frame.area().width / 2).max(2));
            let area = frame.area().inner(Margin {
                horizontal,
                vertical: 1,
            });
            let constraints = match ui.search_location {
                crate::config::SearchLoc::Top => vec![
                    Constraint::Length(1), // prompt
                    Constraint::Min(0),    // tree
                    Constraint::Length(1), // status / help
                ],
                crate::config::SearchLoc::Bottom => vec![
                    Constraint::Min(0),    // tree
                    Constraint::Length(1), // prompt
                    Constraint::Length(1), // blank spacer above the status line
                    Constraint::Length(1), // status / help
                ],
            };
            let chunks = Layout::vertical(constraints).split(area);
            let (prompt_area, list_area, footer_area) = match ui.search_location {
                crate::config::SearchLoc::Top => (chunks[0], chunks[1], chunks[2]),
                crate::config::SearchLoc::Bottom => (chunks[1], chunks[0], chunks[3]),
            };
            state.page_height = list_area.height.max(1) as usize;
            draw_prompt(frame, prompt_area, &state, &rows, forest);
            draw_list(frame, list_area, &mut state, &rows, forest);
            draw_footer(frame, footer_area, &state, &rows, stats);
        })?;

        let Event::Key(key) = event::read()? else {
            continue;
        };
        if key.kind != KeyEventKind::Press {
            continue;
        }
        let rows = state.rows(forest, stats, ui);
        match key.code {
            KeyCode::Enter => {
                if let Some(row) = rows.get(state.selected) {
                    if !row.missing {
                        let chosen = row.path.clone();
                        restore();
                        return Ok(Some(chosen));
                    }
                }
            }
            KeyCode::Esc => return Ok(None),
            KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => return Ok(None),
            KeyCode::Char('n') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                state.move_by(&rows, 1)
            }
            KeyCode::Char('p') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                state.move_by(&rows, -1)
            }
            KeyCode::Down => state.move_by(&rows, 1),
            KeyCode::Up => state.move_by(&rows, -1),
            KeyCode::PageDown => {
                let page = state.page_height as i32;
                state.move_by(&rows, page)
            }
            KeyCode::PageUp => {
                let page = state.page_height as i32;
                state.move_by(&rows, -page)
            }
            KeyCode::Home => state.move_to_edge(&rows, false),
            KeyCode::End => state.move_to_edge(&rows, true),
            KeyCode::Left => {
                if let Some(row) = rows.get(state.selected).cloned() {
                    if row.collapsed {
                        state.collapsed.remove(&row.path);
                    } else if let Some(parent) = parent_index(&rows, state.selected) {
                        state.selected = parent;
                    }
                }
            }
            KeyCode::Right => {
                if let Some(row) = rows.get(state.selected).cloned() {
                    if row.collapsed {
                        state.collapsed.remove(&row.path);
                    } else if row.has_visible_children {
                        state.move_by(&rows, 1);
                    }
                }
            }
            KeyCode::Backspace => {
                state.query.pop();
                let initial_rows = state.rows(forest, stats, ui);
                state.reset_selection(&initial_rows);
            }
            KeyCode::Char(ch)
                if !key
                    .modifiers
                    .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
            {
                state.query.push(ch);
                let initial_rows = state.rows(forest, stats, ui);
                state.reset_selection(&initial_rows);
            }
            _ => {}
        }
    }
}

fn draw_prompt(
    frame: &mut ratatui::Frame,
    area: Rect,
    state: &State,
    rows: &[Row],
    forest: &[Node],
) {
    let total = crate::tree::all_paths(forest).len();
    let count = if state.query.is_empty() {
        format!("{total} dirs")
    } else {
        // Count direct matches, not rows: ancestors held up by the tree
        // aren't matches.
        let matches = rows.iter().filter(|r| !r.matched.is_empty()).count();
        format!("{matches} matches")
    };
    let chunks = Layout::horizontal([Constraint::Min(0), Constraint::Length(16)]).split(area);
    let prompt = Line::from(vec![
        Span::styled("❯ ", Style::default().add_modifier(Modifier::BOLD)),
        Span::raw(state.query.clone()),
    ]);
    let width = prompt.width();
    frame.render_widget(Paragraph::new(prompt), chunks[0]);
    frame.render_widget(
        Paragraph::new(Span::styled(
            count,
            Style::default().add_modifier(Modifier::DIM),
        ))
        .alignment(Alignment::Right),
        chunks[1],
    );
    let x = (chunks[0].x + width as u16).min(chunks[0].x + chunks[0].width.saturating_sub(1));
    frame.set_cursor_position(ratatui::layout::Position { x, y: area.y });
}

fn draw_list(
    frame: &mut ratatui::Frame,
    area: Rect,
    state: &mut State,
    rows: &[Row],
    forest: &[Node],
) {
    if forest.is_empty() {
        frame.render_widget(
            Paragraph::new(vec![
                Line::raw("No paths configured yet."),
                Line::styled(
                    "  cdm add ~/Dev -d 2",
                    Style::default().add_modifier(Modifier::DIM),
                ),
            ]),
            area,
        );
        return;
    }
    if rows.is_empty() {
        frame.render_widget(
            Paragraph::new(Line::styled(
                format!("no matches for {:?}", state.query),
                Style::default().add_modifier(Modifier::DIM),
            )),
            area,
        );
        return;
    }
    let height = area.height as usize;
    if state.selected < state.offset {
        state.offset = state.selected;
    } else if state.selected >= state.offset + height && height > 0 {
        state.offset = state.selected + 1 - height;
    }
    let lines: Vec<Line> = rows
        .iter()
        .enumerate()
        .skip(state.offset)
        .take(height.max(1))
        .map(|(i, row)| row_line(row, i == state.selected, area.width as usize))
        .collect();
    frame.render_widget(Paragraph::new(lines), area);
}

fn row_line(row: &Row, selected: bool, width: usize) -> Line<'static> {
    let dim = Style::default().add_modifier(Modifier::DIM);
    // The selection is a full-row background highlight, not a ❯ marker:
    // every span of a selected row carries the same background, and the
    // line is padded with it to the full width.
    let highlight = Style::default().fg(Color::White).bg(Color::DarkGray);
    let base = if selected {
        highlight
    } else if row.missing {
        dim
    } else {
        Style::default()
    };
    let prefix_style = if selected {
        Style::default().fg(Color::Gray).bg(Color::DarkGray)
    } else {
        dim
    };
    let gutter_style = if selected {
        highlight
    } else {
        Style::default()
    };
    let mut spans = vec![
        Span::styled("  ", gutter_style),
        Span::styled(row.prefix.clone(), prefix_style),
    ];
    // Highlight query matches inside the label (indices are char positions).
    let matched: HashSet<usize> = row.matched.iter().copied().collect();
    let mut run = String::new();
    let mut run_matched: Option<bool> = None;
    for (i, ch) in row.label.chars().enumerate() {
        let is_match = matched.contains(&i);
        if run_matched == Some(is_match) {
            run.push(ch);
        } else {
            if let Some(was_match) = run_matched {
                let style = if was_match {
                    base.add_modifier(Modifier::UNDERLINED)
                } else {
                    base
                };
                spans.push(Span::styled(std::mem::take(&mut run), style));
            }
            run.push(ch);
            run_matched = Some(is_match);
        }
    }
    if let Some(was_match) = run_matched {
        let style = if was_match {
            base.add_modifier(Modifier::UNDERLINED)
        } else {
            base
        };
        spans.push(Span::styled(run, style));
    }
    if row.missing {
        let suffix_style = if selected {
            Style::default().fg(Color::Gray).bg(Color::DarkGray)
        } else {
            dim
        };
        spans.push(Span::styled(" (missing)", suffix_style));
    }
    if selected {
        let used: usize = spans.iter().map(|s| s.width()).sum();
        if used < width {
            spans.push(Span::styled(" ".repeat(width - used), highlight));
        }
    }
    Line::from(spans)
}

fn draw_footer(frame: &mut ratatui::Frame, area: Rect, state: &State, rows: &[Row], stats: &Stats) {
    let dim = Style::default().add_modifier(Modifier::DIM);
    let chunks =
        Layout::horizontal([Constraint::Percentage(55), Constraint::Percentage(45)]).split(area);
    let status = match rows.get(state.selected) {
        Some(row) => {
            let mut text = row.display.clone();
            if let Some(depth) = row.explicit_depth {
                text.push_str(&format!("  ·  root, depth {depth}"));
            }
            let used = stats.count(&row.path);
            if used > 0 {
                text.push_str(&format!("  ·  used ×{used}"));
            }
            if row.missing {
                text.push_str("  ·  missing — run `cdm prune`");
            }
            text
        }
        None => String::new(),
    };
    frame.render_widget(Paragraph::new(Span::styled(status, dim)), chunks[0]);
    frame.render_widget(
        Paragraph::new(Span::styled("enter cd · esc quit · ↑↓ move · ←→ fold", dim))
            .alignment(Alignment::Right),
        chunks[1],
    );
    let _ = state;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(label: &str, matched: &[usize], score: i64) -> Row {
        Row {
            path: PathBuf::from(format!("/{label}")),
            label: label.to_string(),
            prefix: String::new(),
            depth: 0,
            has_visible_children: false,
            collapsed: false,
            explicit_depth: None,
            missing: false,
            display: format!("/{label}"),
            matched: matched.to_vec(),
            score,
        }
    }

    fn state_with_query(query: &str) -> State {
        State {
            query: query.to_string(),
            current_path: None,
            collapsed: HashSet::new(),
            selected: 0,
            offset: 0,
            page_height: 10,
        }
    }

    #[test]
    fn selection_lands_on_best_scoring_match_not_first() {
        // Tree order: ancestor, weak match (pkg-like scatter, low score),
        // strong match (tarpi-like). Selection must go to the strong one.
        let rows = vec![
            row("Dev", &[], 0),
            row("pkg", &[0], 10),
            row("tarpi", &[0, 1, 2, 3], 110),
        ];
        let mut state = state_with_query("tarp");
        state.reset_selection(&rows);
        assert_eq!(rows[state.selected].label, "tarpi");

        // Tie: earliest row wins.
        let rows = vec![row("ab-one", &[0], 50), row("ab-two", &[0], 50)];
        state.reset_selection(&rows);
        assert_eq!(state.selected, 0);
    }

    #[test]
    fn selected_row_is_highlighted_without_marker() {
        let mut r = row("tarpi", &[0, 1], 100);
        r.prefix = "└── ".to_string();
        let line = row_line(&r, true, 40);
        let text: String = line.spans.iter().map(|s| s.content.as_ref()).collect();
        assert!(
            !text.contains('❯'),
            "no cursor glyph on the selected row: {text:?}"
        );
        assert!(text.contains("tarpi"), "{text:?}");
        assert_eq!(line.width(), 40, "highlight pads to full width");
        assert!(
            line.spans
                .iter()
                .all(|s| s.style.bg == Some(Color::DarkGray)),
            "every span carries the highlight background"
        );
        assert!(
            line.spans
                .iter()
                .any(|s| s.style.add_modifier.contains(Modifier::UNDERLINED)),
            "matched characters stay underlined on the highlight"
        );

        let plain = row_line(&r, false, 40);
        assert!(plain.width() < 40, "unselected rows are not padded");
        assert!(plain.spans.iter().all(|s| s.style.bg.is_none()));
    }

    #[test]
    fn selection_with_no_query_is_first_selectable() {
        let mut rows = vec![row("a", &[], 0), row("b", &[], 0)];
        rows[0].missing = true;
        let mut state = state_with_query("");
        state.reset_selection(&rows);
        assert_eq!(state.selected, 1);
    }
}
