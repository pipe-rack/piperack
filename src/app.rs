//! Application state and UI logic.
//!
//! This module holds the core `App` struct, which maintains the state of all processes,
//! the global timeline, search state, and user input buffers. It also defines how
//! user input events are translated into application actions.

use std::fs;
use std::path::PathBuf;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseEvent, MouseEventKind};

use crate::display::LogRow;
use crate::output::{sanitize_text, LogLine, StreamKind, TimelineBuffer, TimelineEntry};
use crate::process::{ProcessSpec, ProcessState, ProcessStatus};

/// Modes of user input interaction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputMode {
    /// Standard navigation mode.
    Normal,
    /// Typing a search query.
    Search,
    /// Typing a filter query.
    Filter,
    /// Direct input to a process's stdin.
    Input,
    /// Typing a group name to restart.
    Group,
}

/// The main application state container.
#[derive(Debug)]
pub struct App {
    /// List of all managed processes.
    pub processes: Vec<ProcessState>,
    /// Index of the currently selected process.
    pub selected: usize,
    /// Current input mode.
    pub input_mode: InputMode,
    /// Buffer for search input.
    pub input: String,
    /// Buffer for process stdin input.
    pub input_buffer: String,
    /// Whether input handling is enabled globally.
    pub input_enabled: bool,
    /// Active search query, if any.
    pub search_query: Option<String>,
    /// Indices of log lines matching the current search.
    pub search_matches: Vec<usize>,
    /// Current position within the search matches.
    pub search_index: usize,
    /// Active filter query.
    pub filter_query: Option<String>,
    /// Whether JSON formatting is enabled.
    pub json_formatting: bool,
    /// Height of the log view area (for scrolling calculations).
    pub log_view_height: usize,

    /// Whether the timeline view is active.
    pub timeline_view: bool,
    /// Whether the timeline is automatically following new output.
    pub timeline_follow: bool,
    /// Scroll position of the timeline view.
    pub timeline_scroll: usize,
    /// Global buffer of all process output in time order.
    pub timeline: TimelineBuffer,
    /// Whether to strip ANSI codes from the display.
    pub strip_ansi: bool,
    /// Whether to use Unicode symbols.
    pub use_symbols: bool,
    /// Whether to show the help modal/overlay.
    pub show_help: bool,
    log_viewport: Option<LogViewport>,
    process_viewport: Option<(LogViewport, Vec<Option<usize>>)>,
    log_rows: Vec<LogRow>,
    row_scope: Option<SelectionScope>,
    rows_dirty: bool,
    row_filter: Option<String>,
    row_json: bool,
    visible_raw_lines: Vec<String>,
    selection_start: Option<usize>,
    selection_end: Option<usize>,
    selection_active: bool,
    selection_scope: Option<SelectionScope>,
    status_message: Option<StatusMessage>,
}

/// Actions resulting from user interaction.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AppAction {
    /// No action required.
    None,
    /// Exit the application.
    Quit,
    /// Kill a process.
    Kill(usize),
    /// Restart a process.
    Restart(usize),
    /// Restart all processes in a group/tag.
    RestartGroup(String),
    /// Export logs to a file.
    Export(usize),
    /// Send text to a process's stdin.
    SendInputText(usize, String),
    /// Send raw bytes to a process's stdin.
    SendInputBytes(usize, Vec<u8>),
    /// Copy selected logs (or full buffer) to clipboard.
    CopySelection,
}

#[derive(Debug, Clone, Copy)]
pub enum StatusLevel {
    Info,
    Warning,
}

#[derive(Debug, Clone, Copy)]
pub struct LogViewport {
    pub x: u16,
    pub y: u16,
    pub width: u16,
    pub height: u16,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SelectionScope {
    Timeline,
    Process(usize),
}

#[derive(Debug, Clone)]
struct StatusMessage {
    text: String,
    at: Instant,
    ttl: Option<Duration>,
    level: StatusLevel,
}

impl App {
    /// Creates a new `App` instance.
    pub fn new(
        specs: Vec<ProcessSpec>,
        max_lines: usize,
        use_symbols: bool,
        input_enabled: bool,
    ) -> Self {
        let process_count = specs.len().max(1);
        let timeline_max = max_lines
            .saturating_mul(process_count)
            .min(50_000)
            .max(max_lines);
        let processes = specs
            .into_iter()
            .map(|spec| ProcessState::new(spec, max_lines))
            .collect();
        Self {
            processes,
            selected: 0,
            input_mode: InputMode::Normal,
            input: String::new(),
            input_buffer: String::new(),
            input_enabled,
            search_query: None,
            search_matches: Vec::new(),
            search_index: 0,
            filter_query: None,
            json_formatting: false,
            log_view_height: 0,
            timeline_view: false,
            timeline_follow: true,
            timeline_scroll: 0,
            timeline: TimelineBuffer::new(timeline_max),
            strip_ansi: false,
            use_symbols,
            show_help: false,
            log_viewport: None,
            process_viewport: None,
            log_rows: Vec::new(),
            row_scope: None,
            rows_dirty: true,
            row_filter: None,
            row_json: false,
            visible_raw_lines: Vec::new(),
            selection_start: None,
            selection_end: None,
            selection_active: false,
            selection_scope: None,
            status_message: None,
        }
    }

    pub fn selected_process(&self) -> Option<&ProcessState> {
        self.processes.get(self.selected)
    }

    pub fn selected_process_mut(&mut self) -> Option<&mut ProcessState> {
        self.processes.get_mut(self.selected)
    }

    pub fn on_process_starting(&mut self, id: usize) {
        if let Some(process) = self.processes.get_mut(id) {
            process.status = ProcessStatus::Starting;
            process.ready = false;
            process.pid = None;
            process.exit_code = None;
        }
    }

    pub fn on_process_ready(&mut self, id: usize) {
        if let Some(process) = self.processes.get_mut(id) {
            process.ready = true;
        }
    }

    pub fn on_process_started(&mut self, id: usize, pid: u32) {
        if let Some(process) = self.processes.get_mut(id) {
            process.status = ProcessStatus::Running;
            process.pid = Some(pid);
            process.started_at = Some(Instant::now());
            process.exit_code = None;
        }
    }

    pub fn on_process_output(&mut self, id: usize, line: String, stream: StreamKind) {
        if let Some(process) = self.processes.get_mut(id) {
            process.logs.push(LogLine {
                text: line.clone(),
                stream,
            });
        }
        self.timeline.push(TimelineEntry {
            text: line,
            process_id: id,
        });
        self.rows_dirty |= self.timeline_view || self.selected == id;
    }

    pub fn on_process_exited(&mut self, id: usize, code: Option<i32>) {
        if let Some(process) = self.processes.get_mut(id) {
            process.status = ProcessStatus::Exited { code };
            process.ready = false;
            process.exit_code = code;
        }
    }

    pub fn on_process_failed(&mut self, id: usize, error: String) {
        if let Some(process) = self.processes.get_mut(id) {
            process.status = ProcessStatus::Failed { error };
            process.ready = false;
        }
    }

    pub fn handle_mouse(&mut self, mouse: MouseEvent) -> AppAction {
        match mouse.kind {
            MouseEventKind::Down(crossterm::event::MouseButton::Left) => {
                if let Some(index) = self.process_at(mouse.row, mouse.column) {
                    if self.selected != index {
                        self.exit_input_mode();
                        self.clear_selection();
                        self.selected = index;
                        self.update_search_matches();
                    }
                } else if let Some(row) = self.log_row_at(mouse.row, mouse.column) {
                    self.freeze_follow_for_selection();
                    self.selection_start = Some(row);
                    self.selection_end = Some(row);
                    self.selection_active = true;
                    self.selection_scope = Some(self.current_selection_scope());
                }
            }
            MouseEventKind::Drag(crossterm::event::MouseButton::Left) => {
                if self.selection_active {
                    if let Some(row) = self.log_row_at(mouse.row, mouse.column) {
                        self.selection_end = Some(row);
                    }
                }
            }
            MouseEventKind::Up(crossterm::event::MouseButton::Left) => {
                self.selection_active = false;
            }
            MouseEventKind::ScrollDown => self.scroll_down(3),
            MouseEventKind::ScrollUp => self.scroll_up(3),
            _ => {}
        }
        AppAction::None
    }

    pub fn handle_key(&mut self, key: KeyEvent) -> AppAction {
        match self.input_mode {
            InputMode::Search => self.handle_search_input(key),
            InputMode::Filter => self.handle_filter_input(key),
            InputMode::Group => self.handle_group_input(key),
            InputMode::Input => self.handle_input_key(key),
            InputMode::Normal => self.handle_normal_input(key),
        }
    }

    fn handle_group_input(&mut self, key: KeyEvent) -> AppAction {
        match key.code {
            KeyCode::Esc => {
                self.input_mode = InputMode::Normal;
                self.input.clear();
                AppAction::None
            }
            KeyCode::Enter => {
                let query = self.input.trim().to_string();
                self.input.clear();
                self.input_mode = InputMode::Normal;
                if !query.is_empty() {
                    AppAction::RestartGroup(query)
                } else {
                    AppAction::None
                }
            }
            KeyCode::Backspace => {
                self.input.pop();
                AppAction::None
            }
            KeyCode::Char(c) => {
                if key.modifiers.contains(KeyModifiers::CONTROL) {
                    return AppAction::None;
                }
                self.input.push(c);
                AppAction::None
            }
            _ => AppAction::None,
        }
    }

    fn handle_filter_input(&mut self, key: KeyEvent) -> AppAction {
        match key.code {
            KeyCode::Esc => {
                self.input_mode = InputMode::Normal;
                self.input.clear();
                AppAction::None
            }
            KeyCode::Enter => {
                // Confirm the filter
                self.input.clear();
                self.input_mode = InputMode::Normal;
                AppAction::None
            }
            KeyCode::Backspace => {
                if self.input.pop().is_some() {
                    let query = self.input.trim().to_string();
                    self.filter_query = if query.is_empty() { None } else { Some(query) };
                    self.clear_selection();
                    self.update_search_matches();
                }
                AppAction::None
            }
            KeyCode::Char(c) => {
                if key.modifiers.contains(KeyModifiers::CONTROL) {
                    return AppAction::None;
                }
                self.input.push(c);
                let query = self.input.trim().to_string();
                self.filter_query = if query.is_empty() { None } else { Some(query) };
                self.clear_selection();
                self.update_search_matches();
                AppAction::None
            }
            _ => AppAction::None,
        }
    }

    fn handle_search_input(&mut self, key: KeyEvent) -> AppAction {
        match key.code {
            KeyCode::Esc => {
                self.input_mode = InputMode::Normal;
                self.input.clear();
                // We keep the query as is (live updated)
                AppAction::None
            }
            KeyCode::Enter => {
                // Confirm the query
                self.input.clear();
                self.input_mode = InputMode::Normal;
                AppAction::None
            }
            KeyCode::Backspace => {
                if self.input.pop().is_some() {
                    let query = self.input.trim().to_string();
                    self.search_query = if query.is_empty() { None } else { Some(query) };
                    self.update_search_matches();
                    self.focus_search_match();
                }
                AppAction::None
            }
            KeyCode::Char(c) => {
                if key.modifiers.contains(KeyModifiers::CONTROL) {
                    return AppAction::None;
                }
                self.input.push(c);
                let query = self.input.trim().to_string();
                self.search_query = if query.is_empty() { None } else { Some(query) };
                self.update_search_matches();
                self.focus_search_match();
                AppAction::None
            }
            _ => AppAction::None,
        }
    }

    fn handle_input_key(&mut self, key: KeyEvent) -> AppAction {
        match key.code {
            KeyCode::Esc => {
                self.exit_input_mode();
                AppAction::None
            }
            KeyCode::Enter => {
                let payload = std::mem::take(&mut self.input_buffer);
                AppAction::SendInputText(self.selected, payload)
            }
            KeyCode::Backspace => {
                self.input_buffer.pop();
                AppAction::None
            }
            KeyCode::Char(c) => {
                if key.modifiers.contains(KeyModifiers::CONTROL) {
                    if let Some(ctrl) = control_byte(c) {
                        return AppAction::SendInputBytes(self.selected, vec![ctrl]);
                    }
                }
                self.input_buffer.push(c);
                AppAction::None
            }
            _ => AppAction::None,
        }
    }

    fn handle_normal_input(&mut self, key: KeyEvent) -> AppAction {
        match key.code {
            KeyCode::Char('q') => AppAction::Quit,
            KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                AppAction::CopySelection
            }
            KeyCode::Up => {
                if self.selected > 0 {
                    self.exit_input_mode();
                    self.clear_selection();
                    self.selected -= 1;
                    self.update_search_matches();
                    if self.selected_following() {
                        self.ensure_follow();
                    }
                }
                AppAction::None
            }
            KeyCode::Down => {
                if self.selected + 1 < self.processes.len() {
                    self.exit_input_mode();
                    self.clear_selection();
                    self.selected += 1;
                    self.update_search_matches();
                    if self.selected_following() {
                        self.ensure_follow();
                    }
                }
                AppAction::None
            }
            KeyCode::Tab => {
                if !self.processes.is_empty() {
                    self.exit_input_mode();
                    self.clear_selection();
                    self.selected = (self.selected + 1) % self.processes.len();
                    self.update_search_matches();
                    if self.selected_following() {
                        self.ensure_follow();
                    }
                }
                AppAction::None
            }
            KeyCode::Char('f') => {
                self.toggle_follow();
                AppAction::None
            }
            KeyCode::Char('F') => {
                self.input_mode = InputMode::Filter;
                self.input = self.filter_query.clone().unwrap_or_default();
                AppAction::None
            }
            KeyCode::Char('j') => {
                self.json_formatting = !self.json_formatting;
                self.clear_selection();
                self.update_search_matches();
                AppAction::None
            }
            KeyCode::Enter => {
                if self.input_enabled {
                    self.enter_input_mode();
                }
                AppAction::None
            }
            KeyCode::Char('t') => {
                self.exit_input_mode();
                self.clear_selection();
                self.timeline_view = !self.timeline_view;
                self.update_search_matches();
                if self.is_following() {
                    self.ensure_follow();
                }
                AppAction::None
            }
            KeyCode::Char('a') => {
                self.strip_ansi = !self.strip_ansi;
                AppAction::None
            }
            KeyCode::Char('e') => AppAction::Export(self.selected),
            KeyCode::Char('/') => {
                self.input_mode = InputMode::Search;
                self.input = self.search_query.clone().unwrap_or_default();
                AppAction::None
            }
            KeyCode::Char('n') => {
                self.jump_search(true);
                AppAction::None
            }
            KeyCode::Char('N') => {
                self.jump_search(false);
                AppAction::None
            }
            KeyCode::Char('r') => AppAction::Restart(self.selected),
            KeyCode::Char('R') => AppAction::RestartGroup("all".to_string()),
            KeyCode::Char('g') => {
                self.input_mode = InputMode::Group;
                self.input.clear();
                // Pre-fill with current process tag if available?
                // The user request implies they want to *provide* it, so maybe blank is better or
                // maybe prompt with current one.
                // Let's stick to blank for now as per "you can use the input to provide it".
                if let Some(proc) = self.selected_process() {
                    if let Some(tag) = proc.spec.tags.first() {
                        self.input = tag.clone();
                    }
                }
                AppAction::None
            }
            KeyCode::Char('?') => {
                self.show_help = !self.show_help;
                AppAction::None
            }
            KeyCode::Char('k') => AppAction::Kill(self.selected),
            KeyCode::PageUp => {
                self.scroll_up(self.log_view_height.max(1));
                AppAction::None
            }
            KeyCode::PageDown => {
                self.scroll_down(self.log_view_height.max(1));
                AppAction::None
            }
            KeyCode::Home => {
                self.scroll_to_top();
                AppAction::None
            }
            KeyCode::End => {
                self.ensure_follow();
                if self.timeline_view {
                    self.timeline_follow = true;
                } else if let Some(process) = self.selected_process_mut() {
                    process.follow = true;
                }
                AppAction::None
            }
            _ => AppAction::None,
        }
    }

    pub fn scroll_up(&mut self, amount: usize) {
        self.refresh_log_rows();
        self.clear_selection();
        self.set_scroll(self.scroll().saturating_sub(amount), false);
    }

    pub fn scroll_down(&mut self, amount: usize) {
        self.refresh_log_rows();
        self.clear_selection();
        let position = self.scroll().saturating_add(amount).min(self.max_scroll());
        self.set_scroll(position, position == self.max_scroll());
    }

    pub fn scroll_to_top(&mut self) {
        self.clear_selection();
        self.set_scroll(0, false);
    }

    pub fn ensure_follow(&mut self) {
        self.refresh_log_rows();
        self.clear_selection();
        self.set_scroll(self.max_scroll(), self.is_following());
    }

    fn max_scroll(&self) -> usize {
        self.log_rows
            .len()
            .saturating_sub(self.log_view_height.max(1))
    }

    fn scroll(&self) -> usize {
        if self.is_following() {
            self.max_scroll()
        } else if self.timeline_view {
            self.timeline_scroll.min(self.max_scroll())
        } else {
            self.selected_process()
                .map_or(0, |p| p.scroll.min(self.max_scroll()))
        }
    }

    fn set_scroll(&mut self, position: usize, follow: bool) {
        if self.timeline_view {
            self.timeline_scroll = position;
            self.timeline_follow = follow;
        } else if let Some(process) = self.selected_process_mut() {
            process.scroll = position;
            process.follow = follow;
        }
    }

    pub fn set_log_view_height(&mut self, height: usize) {
        self.log_view_height = height;
        self.refresh_log_rows();
    }

    pub fn visible_log_rows(&self) -> &[LogRow] {
        let start = self.scroll();
        let end = start
            .saturating_add(self.log_view_height)
            .min(self.log_rows.len());
        &self.log_rows[start..end]
    }

    pub fn has_log_rows(&self) -> bool {
        !self.log_rows.is_empty()
    }

    fn refresh_log_rows(&mut self) {
        let scope = self.current_selection_scope();
        if !self.rows_dirty
            && self.row_scope == Some(scope)
            && self.row_filter == self.filter_query
            && self.row_json == self.json_formatting
        {
            return;
        }
        let anchor = if self.row_scope == Some(scope) && !self.is_following() {
            self.log_rows.get(self.scroll()).map(|row| row.position)
        } else {
            None
        };
        let previous_scroll = self.scroll();
        let mut rows = std::mem::take(&mut self.log_rows);
        rows.clear();

        let filter = self.filter_query.as_deref();
        if self.timeline_view {
            for (index, entry) in self.timeline.iter().enumerate() {
                let name = &self.processes[entry.process_id].spec.name;
                LogRow::append(
                    &mut rows,
                    entry.process_id,
                    name,
                    self.timeline.dropped() + index as u64,
                    &entry.text,
                    filter,
                    self.json_formatting,
                );
            }
        } else if let Some(process) = self.selected_process() {
            for (index, line) in process.logs.iter().enumerate() {
                LogRow::append(
                    &mut rows,
                    self.selected,
                    &process.spec.name,
                    process.logs.dropped() + index as u64,
                    &line.text,
                    filter,
                    self.json_formatting,
                );
            }
        }
        self.log_rows = rows;
        self.row_scope = Some(scope);
        self.row_filter.clone_from(&self.filter_query);
        self.row_json = self.json_formatting;
        self.rows_dirty = false;

        if self.is_following() {
            self.set_scroll(self.max_scroll(), true);
        } else if let Some(anchor) = anchor {
            let position = self
                .log_rows
                .partition_point(|row| row.position < anchor)
                .min(self.max_scroll());
            if position != previous_scroll
                || !self.log_rows.iter().any(|row| row.position == anchor)
            {
                self.clear_selection();
            }
            self.set_scroll(position, false);
        }
        self.rebuild_search_matches();
    }

    fn update_search_matches(&mut self) {
        self.refresh_log_rows();
        self.search_index = 0;
        self.rebuild_search_matches();
    }

    fn rebuild_search_matches(&mut self) {
        self.search_matches.clear();
        if let Some(query) = &self.search_query {
            self.search_matches.extend(
                self.log_rows
                    .iter()
                    .enumerate()
                    .filter_map(|(index, row)| row.text.contains(query).then_some(index)),
            );
        }
        self.search_index = self
            .search_index
            .min(self.search_matches.len().saturating_sub(1));
    }

    fn jump_search(&mut self, forward: bool) {
        self.refresh_log_rows();
        let count = self.search_matches.len();
        if count != 0 {
            self.search_index = if forward {
                (self.search_index + 1) % count
            } else {
                (self.search_index + count - 1) % count
            };
            self.focus_search_match();
        }
    }

    fn focus_search_match(&mut self) {
        if let Some(&row) = self.search_matches.get(self.search_index) {
            self.clear_selection();
            self.set_scroll(
                row.saturating_sub(self.log_view_height / 2)
                    .min(self.max_scroll()),
                false,
            );
        }
    }

    pub fn status_line(&self) -> String {
        if self.timeline_view {
            return format!(
                "Timeline | lines: {} | dropped: {} | follow: {} | ansi: {}",
                self.timeline.len(),
                self.timeline.dropped(),
                if self.timeline_follow { "on" } else { "off" },
                if self.strip_ansi { "off" } else { "on" }
            );
        }
        let Some(process) = self.selected_process() else {
            return "No processes".to_string();
        };
        let status = match &process.status {
            ProcessStatus::Idle => "idle".to_string(),
            ProcessStatus::Starting => "starting".to_string(),
            ProcessStatus::Running => "running".to_string(),
            ProcessStatus::Exited { code } => {
                let code = code.map(|c| c.to_string()).unwrap_or_else(|| "-".into());
                format!("exited ({})", code)
            }
            ProcessStatus::Failed { error } => format!("failed ({})", error),
        };
        let pid = process
            .pid
            .map(|p| p.to_string())
            .unwrap_or_else(|| "-".into());
        let lines = process.logs.len();
        let elapsed = process
            .started_at
            .map(|t| format_duration(t.elapsed()))
            .unwrap_or_else(|| "-".into());
        format!(
            "{} | status: {} | pid: {} | lines: {} | dropped: {} | elapsed: {} | follow: {} | ansi: {} | input: {}",
            process.spec.name,
            status,
            pid,
            lines,
            process.logs.dropped(),
            elapsed,
            if process.follow { "on" } else { "off" },
            if self.strip_ansi { "off" } else { "on" },
            if process.input_active { "on" } else { "off" }
        )
    }

    pub fn status_message(&self) -> Option<(&str, StatusLevel)> {
        if let Some(message) = &self.status_message {
            let still_visible = match message.ttl {
                Some(ttl) => message.at.elapsed() < ttl,
                None => true,
            };
            if still_visible {
                return Some((message.text.as_str(), message.level));
            }
        }
        None
    }

    pub fn set_log_viewport(&mut self, viewport: LogViewport) {
        self.log_viewport = Some(viewport);
    }

    pub fn set_visible_raw_lines(&mut self, lines: Vec<String>) {
        self.visible_raw_lines = lines;
    }

    pub fn clear_selection(&mut self) {
        self.selection_start = None;
        self.selection_end = None;
        self.selection_active = false;
        self.selection_scope = None;
    }

    pub fn selection_range(&self) -> Option<(usize, usize)> {
        let scope = self.selection_scope?;
        if !self.selection_scope_matches(scope) {
            return None;
        }
        let start = self.selection_start?;
        let end = self.selection_end?;
        let (start, end) = if start <= end {
            (start, end)
        } else {
            (end, start)
        };
        if self.visible_raw_lines.is_empty() {
            return None;
        }
        let max_idx = self.visible_raw_lines.len().saturating_sub(1);
        Some((start.min(max_idx), end.min(max_idx)))
    }

    pub fn selection_range_for(&self, len: usize) -> Option<(usize, usize)> {
        let scope = self.selection_scope?;
        if !self.selection_scope_matches(scope) || len == 0 {
            return None;
        }
        let start = self.selection_start?;
        let end = self.selection_end?;
        let (start, end) = if start <= end {
            (start, end)
        } else {
            (end, start)
        };
        let max_idx = len.saturating_sub(1);
        Some((start.min(max_idx), end.min(max_idx)))
    }

    pub fn selection_text(&self) -> Option<String> {
        let (start, end) = self.selection_range()?;
        if start > end || self.visible_raw_lines.is_empty() {
            return None;
        }
        Some(self.visible_raw_lines[start..=end].join("\n"))
    }

    pub fn selected_process_raw_text(&self) -> Option<String> {
        let process = self.selected_process()?;
        let mut lines = Vec::new();
        for entry in process.logs.iter() {
            let text = strip_carriage(&sanitize_text(&entry.text, true));
            for line in text.lines() {
                lines.push(line.to_string());
            }
        }
        if lines.is_empty() {
            None
        } else {
            Some(lines.join("\n"))
        }
    }

    pub fn set_status_message(&mut self, message: impl Into<String>) {
        self.set_status_message_with_level(
            message,
            StatusLevel::Info,
            Some(Duration::from_secs(3)),
        );
    }

    pub fn set_status_warning_for(&mut self, message: impl Into<String>, ttl: Duration) {
        self.set_status_message_with_level(message, StatusLevel::Warning, Some(ttl));
    }

    pub fn set_status_warning_persistent(&mut self, message: impl Into<String>) {
        self.set_status_message_with_level(message, StatusLevel::Warning, None);
    }

    fn set_status_message_with_level(
        &mut self,
        message: impl Into<String>,
        level: StatusLevel,
        ttl: Option<Duration>,
    ) {
        self.status_message = Some(StatusMessage {
            text: message.into(),
            at: Instant::now(),
            ttl,
            level,
        });
    }

    pub fn set_process_viewport(&mut self, viewport: LogViewport, rows: Vec<Option<usize>>) {
        self.process_viewport = Some((viewport, rows));
    }

    fn process_at(&self, row: u16, col: u16) -> Option<usize> {
        let (viewport, rows) = self.process_viewport.as_ref()?;
        rows.get(viewport.row_at(row, col)?).copied().flatten()
    }

    fn log_row_at(&self, row: u16, col: u16) -> Option<usize> {
        let index = self.log_viewport?.row_at(row, col)?;
        (index < self.visible_raw_lines.len()).then_some(index)
    }

    fn current_selection_scope(&self) -> SelectionScope {
        if self.timeline_view {
            SelectionScope::Timeline
        } else {
            SelectionScope::Process(self.selected)
        }
    }

    fn freeze_follow_for_selection(&mut self) {
        self.set_scroll(self.scroll(), false);
    }

    fn selection_scope_matches(&self, scope: SelectionScope) -> bool {
        match scope {
            SelectionScope::Timeline => self.timeline_view,
            SelectionScope::Process(id) => !self.timeline_view && self.selected == id,
        }
    }

    pub fn input_line(&self) -> &str {
        &self.input_buffer
    }

    pub fn export_selected_logs(&mut self) -> Result<PathBuf> {
        let Some(process) = self.selected_process() else {
            anyhow::bail!("no process selected");
        };
        let dir = PathBuf::from("piperack-logs");
        fs::create_dir_all(&dir).context("failed to create piperack-logs directory")?;
        let epoch = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        let name = sanitize_name(&process.spec.name);
        let path = dir.join(format!("{}-{}.log", name, epoch));
        let mut output = String::new();
        for line in process.logs.iter() {
            if line.stream == StreamKind::Stderr {
                output.push_str("[stderr] ");
            }
            let text = sanitize_text(&line.text, self.strip_ansi);
            output.push_str(&text);
            output.push('\n');
        }
        fs::write(&path, output).with_context(|| format!("failed to write {}", path.display()))?;
        self.set_status_message(format!("Exported logs to {}", path.display()));
        Ok(path)
    }

    fn selected_following(&self) -> bool {
        self.selected_process().map(|p| p.follow).unwrap_or(true)
    }

    fn toggle_follow(&mut self) {
        if self.timeline_view {
            self.timeline_follow = !self.timeline_follow;
            if self.timeline_follow {
                self.ensure_follow();
            }
            return;
        }
        if let Some(process) = self.selected_process_mut() {
            process.follow = !process.follow;
            if process.follow {
                self.ensure_follow();
            }
        }
    }

    fn is_following(&self) -> bool {
        if self.timeline_view {
            self.timeline_follow
        } else {
            self.selected_process().map(|p| p.follow).unwrap_or(true)
        }
    }

    fn enter_input_mode(&mut self) {
        self.input_mode = InputMode::Input;
        self.input_buffer.clear();
        if let Some(process) = self.selected_process_mut() {
            process.input_active = true;
        }
    }

    fn exit_input_mode(&mut self) {
        if self.input_mode == InputMode::Input {
            self.input_mode = InputMode::Normal;
            self.input_buffer.clear();
        }
        for process in &mut self.processes {
            process.input_active = false;
        }
    }
}

impl LogViewport {
    fn row_at(self, row: u16, column: u16) -> Option<usize> {
        let row = row.checked_sub(self.y)?;
        let column = column.checked_sub(self.x)?;
        (row < self.height && column < self.width).then_some(row as usize)
    }
}

fn strip_carriage(text: &str) -> String {
    text.rsplit('\r').next().unwrap_or("").to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::output::LogLine;
    use crossterm::event::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
    use std::collections::HashMap;

    fn make_spec(name: &str) -> ProcessSpec {
        ProcessSpec {
            name: name.to_string(),
            cmd: "echo".to_string(),
            args: Vec::new(),
            cwd: None,
            color: None,
            env: HashMap::new(),
            restart_on_fail: false,
            fail_on_zero: false,
            restart_ignores_deps: false,
            restart_with_deps: false,
            follow: true,
            pre_cmd: None,
            watch_paths: Vec::new(),
            watch_ignore: Vec::new(),
            watch_ignore_gitignore: false,
            watch_debounce_ms: 200,
            depends_on: Vec::new(),
            ready_check: None,
            ready_timeout_ms: crate::config::DEFAULT_READY_TIMEOUT_MS,
            health: None,
            tags: Vec::new(),
        }
    }

    fn make_app() -> App {
        App::new(vec![make_spec("api")], 100, false, true)
    }

    #[test]
    fn selection_range_normalizes_and_clamps() {
        let mut app = make_app();
        app.selection_scope = Some(SelectionScope::Process(0));
        app.selection_start = Some(3);
        app.selection_end = Some(1);
        let range = app.selection_range_for(2).unwrap();
        assert_eq!(range, (1, 1));
    }

    #[test]
    fn selection_text_joins_visible_lines() {
        let mut app = make_app();
        app.selection_scope = Some(SelectionScope::Process(0));
        app.selection_start = Some(0);
        app.selection_end = Some(1);
        app.visible_raw_lines = vec!["a".to_string(), "b".to_string(), "c".to_string()];
        assert_eq!(app.selection_text().unwrap(), "a\nb");
    }

    #[test]
    fn selected_process_raw_text_strips_ansi_and_skips_pretty() {
        let mut app = make_app();
        if let Some(process) = app.processes.get_mut(0) {
            process.logs.push(LogLine {
                text: "\u{1b}[31mred\u{1b}[0m".to_string(),
                stream: StreamKind::Stdout,
            });
            process.logs.push(LogLine {
                text: "{\"a\":1}".to_string(),
                stream: StreamKind::Stdout,
            });
        }
        app.json_formatting = true;
        assert_eq!(app.selected_process_raw_text().unwrap(), "red\n{\"a\":1}");
    }

    #[test]
    fn mouse_selection_freezes_follow() {
        let mut app = make_app();
        app.set_log_viewport(LogViewport {
            x: 0,
            y: 0,
            width: 10,
            height: 10,
        });
        app.visible_raw_lines = vec!["a".to_string(), "b".to_string()];
        app.processes[0].follow = true;
        let mouse = MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: 1,
            row: 1,
            modifiers: KeyModifiers::NONE,
        };
        app.handle_mouse(mouse);
        assert!(!app.processes[0].follow);
        assert!(app.selection_active);
    }

    #[test]
    fn selection_scope_mismatch_returns_none() {
        let mut app = make_app();
        app.selection_scope = Some(SelectionScope::Process(0));
        app.selection_start = Some(0);
        app.selection_end = Some(1);
        app.timeline_view = true;
        assert!(app.selection_range().is_none());
    }

    #[test]
    fn filtered_json_rows_drive_scroll_and_search() {
        let mut app = make_app();
        app.json_formatting = true;
        app.filter_query = Some("alpha".to_string());
        app.on_process_output(0, "filtered out".to_string(), StreamKind::Stdout);
        app.on_process_output(0, r#"{"alpha":1,"beta":2}"#.to_string(), StreamKind::Stdout);
        app.search_query = Some("alpha".to_string());
        app.set_log_view_height(2);

        assert_eq!(app.log_rows.len(), 4);
        assert_eq!(app.search_matches, vec![1]);
        assert_eq!(app.visible_log_rows()[0].text, r#"  "beta": 2"#);
        app.scroll_up(1);
        assert_eq!(app.visible_log_rows()[0].text, r#"  "alpha": 1,"#);
    }

    #[test]
    fn clear_selection_resets_state() {
        let mut app = make_app();
        app.selection_scope = Some(SelectionScope::Process(0));
        app.selection_start = Some(0);
        app.selection_end = Some(1);
        app.selection_active = true;
        app.clear_selection();
        assert!(app.selection_scope.is_none());
        assert!(app.selection_start.is_none());
        assert!(app.selection_end.is_none());
        assert!(!app.selection_active);
    }
}

fn format_duration(duration: Duration) -> String {
    let secs = duration.as_secs();
    let minutes = secs / 60;
    let seconds = secs % 60;
    format!("{:02}:{:02}", minutes, seconds)
}

fn sanitize_name(name: &str) -> String {
    name.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

fn control_byte(c: char) -> Option<u8> {
    if !c.is_ascii_alphabetic() {
        return None;
    }
    let upper = c.to_ascii_uppercase() as u8;
    Some(upper.saturating_sub(b'@'))
}
