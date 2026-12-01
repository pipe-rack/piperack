//! Terminal User Interface (TUI) rendering and management.
//!
//! This module handles initializing the terminal in raw mode, restoring it on exit,
//! and drawing the application state using `ratatui`.

use std::io::{self, Stdout};
use std::ops::{Deref, DerefMut};

use crossterm::cursor::Show;

use crossterm::event::{DisableMouseCapture, EnableMouseCapture};
use crossterm::execute;
use crossterm::terminal::{
    disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen, SetTitle,
};
use ratatui::backend::CrosstermBackend;
use ratatui::layout::{Constraint, Direction, Layout};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span, Text};
use ratatui::widgets::{Block, BorderType, Borders, List, ListItem, Paragraph};
use ratatui::Terminal;

use crate::ansi::ansi_spans;
use crate::app::{App, InputMode, LogViewport};
use crate::display;
use crate::output::sanitize_text;
use crate::process::ProcessStatus;

/// Type alias for the specific terminal backend used.
pub type TuiTerminal = Terminal<CrosstermBackend<Stdout>>;

/// Restores terminal state if setup fails, drawing fails, or the application unwinds.
pub struct TerminalSession {
    terminal: Option<TuiTerminal>,
    active: bool,
}

pub fn init_terminal() -> io::Result<TerminalSession> {
    enable_raw_mode()?;
    let mut session = TerminalSession {
        terminal: None,
        active: true,
    };
    let mut stdout = io::stdout();
    execute!(stdout, EnterAlternateScreen, EnableMouseCapture)?;
    session.terminal = Some(Terminal::new(CrosstermBackend::new(stdout))?);
    Ok(session)
}

impl TerminalSession {
    pub fn restore(&mut self) -> io::Result<()> {
        if !std::mem::take(&mut self.active) {
            return Ok(());
        }
        let raw = disable_raw_mode();
        let screen = execute!(
            io::stdout(),
            LeaveAlternateScreen,
            DisableMouseCapture,
            Show
        );
        raw.and(screen)
    }
}

impl Deref for TerminalSession {
    type Target = TuiTerminal;

    fn deref(&self) -> &Self::Target {
        self.terminal
            .as_ref()
            .expect("initialized terminal session")
    }
}

impl DerefMut for TerminalSession {
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.terminal
            .as_mut()
            .expect("initialized terminal session")
    }
}

impl Drop for TerminalSession {
    fn drop(&mut self) {
        let _ = self.restore();
    }
}

/// Draws the current application state to the terminal.
pub fn draw(app: &mut App, terminal: &mut TuiTerminal) -> io::Result<()> {
    let title = window_title(app);
    execute!(terminal.backend_mut(), SetTitle(title))?;
    terminal.draw(|frame| {
        let area = frame.size();
        let vertical = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Min(1), Constraint::Length(4)])
            .split(area);
        let main = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([Constraint::Percentage(28), Constraint::Percentage(72)])
            .split(vertical[0]);

        let mut process_items = Vec::new();

        let mut list_items = Vec::new();
        let mut ui_selected_index = 0;
        let mut current_ui_index = 0;
        let mut last_tag: Option<String> = None;

        for (proc_idx, process) in app.processes.iter().enumerate() {
            let tag = process.spec.tags.first().map(|s| s.as_str()).unwrap_or("Ungrouped");

            if last_tag.as_deref() != Some(tag) {
                // Add header
                let header = ListItem::new(Line::from(vec![
                    Span::styled("▼ ", Style::default().fg(Color::DarkGray)),
                    Span::styled(tag, Style::default().fg(Color::DarkGray)),
                ]));
                list_items.push(header);
                process_items.push((None, 1));
                current_ui_index += 1;
                last_tag = Some(tag.to_string());
            }

            // Calculate if this is the selected item
            let is_selected = proc_idx == app.selected;
            if is_selected {
                ui_selected_index = current_ui_index;
            }

            let status = status_char(&process.status, app.use_symbols);
            let preview = process
                .logs
                .last()
                .map(|l| strip_carriage(&sanitize_text(&l.text, true)))
                .unwrap_or_default();

            let mut text = Text::default();

            let (indent_str, name_mod) = if is_selected {
                ("▶ ", Modifier::BOLD)
            } else {
                ("  ", Modifier::empty())
            };

            // Use dimmed color for non-selected items
            let base_style = if is_selected {
                Style::default()
            } else {
                Style::default().fg(Color::Gray)
            };

            let name_style = if is_selected {
                process_color(process.spec.color.as_deref()).add_modifier(name_mod)
            } else {
                process_color(process.spec.color.as_deref())
            };

            text.lines.push(Line::from(vec![
                Span::styled(indent_str, if is_selected { Style::default().fg(Color::Cyan) } else { base_style }),
                Span::styled(format!("[{}] ", status), if is_selected { status_style(&process.status) } else { status_style(&process.status).add_modifier(Modifier::DIM) }),
                Span::styled(process.spec.name.clone(), name_style),
            ]));
            if !preview.is_empty() {
                let available_width = (main[0].width as usize).saturating_sub(4 + indent_str.len());
                let trimmed = truncate(&preview, available_width);
                text.lines.push(Line::from(vec![
                    Span::raw("  "), // indent preview
                    Span::styled(trimmed, base_style)
                ]));
            }
            process_items.push((Some(proc_idx), text.lines.len()));
            list_items.push(ListItem::new(text));
            current_ui_index += 1;
        }

        let border_style = Style::default().fg(Color::DarkGray);
        let input_active = app
            .selected_process()
            .map(|process| process.input_active)
            .unwrap_or(false);
        let list_block = Block::default()
            .title("Processes")
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .border_style(border_style);
        let process_area = list_block.inner(main[0]);
        let list = List::new(list_items)
            .block(list_block)
            .highlight_style(Style::default().add_modifier(Modifier::BOLD));
        let mut state = list_state(ui_selected_index, current_ui_index);
        frame.render_stateful_widget(list, main[0], &mut state);
        let rows = process_items.iter().skip(state.offset())
            .flat_map(|&(process, height)| std::iter::repeat_n(process, height))
            .take(process_area.height as usize)
            .collect();
        app.set_process_viewport(LogViewport {
            x: process_area.x, y: process_area.y, width: process_area.width, height: process_area.height,
        }, rows);

        let log_block = Block::default()
            .title(log_title(app))
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .border_style(if input_active {
                Style::default().fg(Color::Green)
            } else {
                border_style
            });
        let log_area = log_block.inner(main[1]);
        let log_height = log_area.height as usize;
        app.set_log_view_height(log_height);

        let (log_lines, raw_lines) = render_log_lines(app, log_area.width as usize);
        app.set_log_viewport(LogViewport {
            x: log_area.x,
            y: log_area.y,
            width: log_area.width,
            height: log_area.height,
        });
        app.set_visible_raw_lines(raw_lines);
        let paragraph = Paragraph::new(log_lines).block(log_block);

        frame.render_widget(paragraph, main[1]);

        let status_line = app.status_line();
        let default_help = if app.use_symbols {
            "↑/↓ select | Tab cycle | Enter input | f follow | t timeline | a ansi | / search | F filter | n/N next/prev | r restart | g group | R all | k kill | j json | e export | Ctrl+C copy | q quit | ? help"
        } else {
            "Up/Down select | Tab cycle | Enter input | f follow | t timeline | a ansi | / search | F filter | n/N next/prev | r restart | g group | R all | k kill | j json | e export | Ctrl+C copy | q quit | ? help"
        };
        let (mut help_line, mut help_style) = if let Some((message, level)) = app.status_message() {
            let color = match level {
                crate::app::StatusLevel::Warning => Color::Yellow,
                crate::app::StatusLevel::Info => Color::DarkGray,
            };
            (message.to_string(), Style::default().fg(color))
        } else {
            (default_help.to_string(), Style::default().fg(Color::DarkGray))
        };
        if app.input_mode == InputMode::Search {
            help_line = format!("Search: {} (Esc to exit)", app.input);
            help_style = Style::default().fg(Color::DarkGray);
        } else if app.input_mode == InputMode::Filter {
            help_line = format!("Filter: {} (Esc to exit)", app.input);
            help_style = Style::default().fg(Color::DarkGray);
        } else if app.input_mode == InputMode::Group {
            help_line = format!("Restart Group: {}", app.input);
            help_style = Style::default().fg(Color::DarkGray);
        } else if app.input_mode == InputMode::Input {
            let cursor = if app.use_symbols { "▌" } else { "|" };
            let divider = if app.use_symbols { " · " } else { " | " };
            help_line = format!(
                "Input {} {}{}Enter to send{}Esc to exit",
                cursor,
                app.input_line(),
                divider,
                divider
            );
            help_style = Style::default().fg(Color::DarkGray);
        }
        let status = Paragraph::new(Text::from(vec![
            Line::from(Span::raw(status_line)),
            Line::from(Span::styled(help_line, help_style)),
        ]))
        .block(
            Block::default()
                .borders(Borders::ALL)
                .border_type(BorderType::Rounded)
                .border_style(border_style),
        );
        frame.render_widget(status, vertical[1]);

        if !app.has_log_rows() {
            let empty = Paragraph::new("No output yet")
                .style(Style::default().fg(Color::DarkGray))
                .block(Block::default());
            frame.render_widget(empty, log_area);
        }

        if app.show_help {
            let popup_area = centered_rect(60, 60, area);
            let help_text = vec![
                "Navigation:",
                "  Up/Down    Select process",
                "  PageUp/Dn  Scroll logs",
                "  Home/End   Scroll to top/bottom",
                "  Tab        Cycle selection",
                "",
                "Actions:",
                "  Enter      Send input to process",
                "  f          Toggle auto-follow",
                "  t          Toggle timeline view",
                "  a          Toggle ANSI stripping",
                "  j          Toggle JSON formatting",
                "  r          Restart selected",
                "  k          Kill selected",
                "  R          Restart ALL",
                "  g          Restart Group (by tag)",
                "  e          Export logs to file",
                "",
                "Search & Filter:",
                "  /          Search (jump to match)",
                "  n/N        Next/Prev match",
                "  F          Filter (hide non-matching)",
                "",
                "General:",
                "  ?          Toggle this help",
                "  q          Quit",
            ]
            .join("\n");

            let help_block = Paragraph::new(help_text)
                .block(
                    Block::default()
                        .title("Help")
                        .borders(Borders::ALL)
                        .border_type(BorderType::Rounded),
                )
                .style(Style::default().bg(Color::DarkGray).fg(Color::White));

            // Clear the area first to ensure readability?
            // Ratatui renders back-to-front, so just drawing on top is fine.
            // But we need a clearing widget if the background is transparent.
            // Paragraph with bg color is enough.

            frame.render_widget(ratatui::widgets::Clear, popup_area);
            frame.render_widget(help_block, popup_area);
        }
    })?;
    Ok(())
}

fn centered_rect(
    percent_x: u16,
    percent_y: u16,
    r: ratatui::layout::Rect,
) -> ratatui::layout::Rect {
    let popup_layout = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Percentage((100 - percent_y) / 2),
            Constraint::Percentage(percent_y),
            Constraint::Percentage((100 - percent_y) / 2),
        ])
        .split(r);

    Layout::default()
        .direction(Direction::Horizontal)
        .constraints([
            Constraint::Percentage((100 - percent_x) / 2),
            Constraint::Percentage(percent_x),
            Constraint::Percentage((100 - percent_x) / 2),
        ])
        .split(popup_layout[1])[1]
}

fn window_title(app: &App) -> String {
    if app.timeline_view {
        return "piperack · timeline".to_string();
    }
    if let Some(process) = app.selected_process() {
        format!("piperack · {}", process.spec.name)
    } else {
        "piperack".to_string()
    }
}

fn log_title(app: &App) -> String {
    if app.timeline_view {
        return "Timeline".to_string();
    }
    if let Some(process) = app.selected_process() {
        match &process.status {
            ProcessStatus::Running => format!("Logs - {} (running)", process.spec.name),
            ProcessStatus::Exited { code } => {
                format!("Logs - {} (exited {:?})", process.spec.name, code)
            }
            ProcessStatus::Failed { .. } => format!("Logs - {} (failed)", process.spec.name),
            ProcessStatus::Starting => format!("Logs - {} (starting)", process.spec.name),
            ProcessStatus::Idle => format!("Logs - {} (idle)", process.spec.name),
        }
    } else {
        "Logs".to_string()
    }
}

fn render_log_lines(app: &App, width: usize) -> (Text<'static>, Vec<String>) {
    let rows = app.visible_log_rows();
    let selection = app.selection_range_for(rows.len());
    let mut lines = Vec::with_capacity(rows.len());
    let mut clipboard = Vec::with_capacity(rows.len());

    for (index, row) in rows.iter().enumerate() {
        let process = &app.processes[row.process].spec;
        let prefix = format!("{} › ", process.name);
        let prefix = if row.position.1 == 0 {
            prefix
        } else {
            " ".repeat(display::width(&prefix))
        };
        let mut spans = vec![Span::styled(
            prefix,
            process_color(process.color.as_deref()),
        )];

        if let Some(query) = &app.search_query {
            highlight_search(&mut spans, &row.text, query);
        } else if let Some(ansi) = row.ansi.as_ref().filter(|_| !app.strip_ansi) {
            spans.extend(ansi_spans(ansi));
        } else {
            spans.push(Span::raw(row.text.clone()));
        }

        let mut line = Line::from(truncate_spans(spans, width));
        if selection.is_some_and(|(start, end)| (start..=end).contains(&index)) {
            line.style = line.style.bg(Color::DarkGray);
        }
        lines.push(line);
        clipboard.push(row.text.clone());
    }
    (Text::from(lines), clipboard)
}

fn highlight_search(spans: &mut Vec<Span<'static>>, text: &str, query: &str) {
    let style = Style::default().fg(Color::Black).bg(Color::Yellow);
    let mut start = 0;
    for (offset, matched) in text.match_indices(query) {
        if offset > start {
            spans.push(Span::raw(text[start..offset].to_string()));
        }
        spans.push(Span::styled(matched.to_string(), style));
        start = offset + matched.len();
    }
    if start < text.len() {
        spans.push(Span::raw(text[start..].to_string()));
    }
}

fn list_state(selected: usize, len: usize) -> ratatui::widgets::ListState {
    let mut state = ratatui::widgets::ListState::default();
    if len > 0 {
        state.select(Some(selected.min(len - 1)));
    }
    state
}

fn process_color(name: Option<&str>) -> Style {
    if let Some(color) = name {
        return Style::default().fg(color_from_name(color).unwrap_or(Color::White));
    }
    Style::default().fg(Color::White)
}

fn color_from_name(name: &str) -> Option<Color> {
    match name.to_lowercase().as_str() {
        "black" => Some(Color::Black),
        "red" => Some(Color::Red),
        "green" => Some(Color::Green),
        "yellow" => Some(Color::Yellow),
        "blue" => Some(Color::Blue),
        "magenta" => Some(Color::Magenta),
        "cyan" => Some(Color::Cyan),
        "gray" | "grey" => Some(Color::Gray),
        "white" => Some(Color::White),
        _ => None,
    }
}

fn status_char(status: &ProcessStatus, use_symbols: bool) -> char {
    if use_symbols {
        return match status {
            ProcessStatus::Idle => '·',
            ProcessStatus::Starting => '↻',
            ProcessStatus::Running => '▲',
            ProcessStatus::Exited { .. } => '■',
            ProcessStatus::Failed { .. } => '■',
        };
    }
    match status {
        ProcessStatus::Idle => '.',
        ProcessStatus::Starting => 'S',
        ProcessStatus::Running => 'R',
        ProcessStatus::Exited { code } => {
            if code.unwrap_or(1) == 0 {
                'E'
            } else {
                'X'
            }
        }
        ProcessStatus::Failed { .. } => 'F',
    }
}

fn status_style(status: &ProcessStatus) -> Style {
    match status {
        ProcessStatus::Idle => Style::default().fg(Color::DarkGray),
        ProcessStatus::Starting => Style::default().fg(Color::Yellow),
        ProcessStatus::Running => Style::default().fg(Color::Green),
        ProcessStatus::Exited { code } => {
            if code.unwrap_or(1) == 0 {
                Style::default().fg(Color::Gray)
            } else {
                Style::default().fg(Color::Red)
            }
        }
        ProcessStatus::Failed { .. } => Style::default().fg(Color::Red),
    }
}

fn truncate(text: &str, max: usize) -> String {
    let text = display::expand_tabs(text, 0);
    if display::width(&text) <= max {
        text
    } else if max > 0 {
        format!("{}~", display::fit(&text, max - 1))
    } else {
        String::new()
    }
}

fn truncate_spans(mut spans: Vec<Span<'static>>, max: usize) -> Vec<Span<'static>> {
    if max == 0 {
        return Vec::new();
    }
    let mut columns = 0;
    for span in &mut spans {
        if span.content.contains(char::is_control) {
            span.content = display::expand_tabs(&span.content, columns).into();
        }
        columns += display::width(&span.content);
    }
    if columns <= max {
        return spans;
    }

    let mut available = max - 1;
    let mut fitted = Vec::new();
    for span in spans {
        let text = display::fit(&span.content, available);
        let truncated = text.len() < span.content.len();
        if !text.is_empty() {
            available -= display::width(text);
            fitted.push(Span::styled(text.to_string(), span.style));
        }
        if truncated {
            break;
        }
    }
    fitted.push(Span::raw("~"));
    fitted
}

fn strip_carriage(text: &str) -> String {
    text.rsplit('\r').next().unwrap_or("").to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strip_existing_prefix_removes_known_prefixes() {
        assert_eq!(
            crate::output::strip_process_prefix("api", "[api] hello"),
            "hello"
        );
        assert_eq!(
            crate::output::strip_process_prefix("api", "api: hello"),
            "hello"
        );
        assert_eq!(
            crate::output::strip_process_prefix("api", "api - hello"),
            "hello"
        );
        assert_eq!(crate::output::strip_process_prefix("api", "nope"), "nope");
    }

    #[test]
    fn truncate_shortens_and_marks() {
        assert_eq!(truncate("abcdef", 4), "abc~");
        assert_eq!(truncate("abc", 4), "abc");
        assert_eq!(truncate("abc", 0), "");
    }

    #[test]
    fn truncate_spans_limits_total_width() {
        let spans = vec![Span::raw("abc"), Span::raw("def")];
        let truncated = truncate_spans(spans, 4);
        let text = truncated
            .iter()
            .map(|s| s.content.to_string())
            .collect::<String>();
        assert!(text.ends_with("~"));
        assert!(text.len() <= 5);
    }

    #[test]
    fn truncate_spans_zero_max_returns_empty() {
        let spans = vec![Span::raw("abc")];
        let truncated = truncate_spans(spans, 0);
        assert!(truncated.is_empty());
    }

    #[test]
    fn status_style_reflects_state() {
        assert_eq!(status_style(&ProcessStatus::Idle).fg, Some(Color::DarkGray));
        assert_eq!(status_style(&ProcessStatus::Running).fg, Some(Color::Green));
        assert_eq!(
            status_style(&ProcessStatus::Starting).fg,
            Some(Color::Yellow)
        );
        assert_eq!(
            status_style(&ProcessStatus::Exited { code: Some(1) }).fg,
            Some(Color::Red)
        );
    }

    #[test]
    fn strip_carriage_keeps_last_segment() {
        assert_eq!(strip_carriage("abc\rdef"), "def");
        assert_eq!(strip_carriage("abc"), "abc");
    }
}
