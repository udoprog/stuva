//! Inline ratatui picker for choosing a release asset and confirming an update
//! pattern without taking over the full terminal screen.

use std::io::{self, Stderr};
use std::time::Duration;

use ratatui::backend::{Backend, ClearType, CrosstermBackend};
use ratatui::crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::crossterm::terminal::{disable_raw_mode, enable_raw_mode};
use ratatui::layout::{Constraint, Layout, Position, Rect};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
use ratatui::{Frame, Terminal, TerminalOptions, Viewport};
use unicode_width::UnicodeWidthChar;

use super::{Role, Theme, bytes, sanitize};
use crate::github;

/// Maximum height of the inline viewport, keeping it compact and leaving the
/// rest of the terminal untouched.
const MAX_ROWS: u16 = 12;

/// Minimum height needed to render header, input, at least one item, and help.
const MIN_ROWS: u16 = 6;

/// An asset shown in the picker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AssetItem {
    pub name: String,
    pub size: u64,
    /// Optional short tag shown next to the item, such as `current`.
    pub note: Option<&'static str>,
}

/// A release shown in the picker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReleaseItem {
    pub tag: String,
    pub assets: usize,
    /// Optional short tag shown next to the item, such as `latest`, `pre`, or `current`.
    pub note: Option<&'static str>,
}

/// The result of completing the asset picker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PickedAsset {
    /// Exact name of the asset picked from the current release.
    pub asset: String,
    /// Glob pattern (or filter) to remember for future updates.
    pub pattern: String,
}

/// The result of completing the release picker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PickedRelease {
    /// Exact tag of the release picked from the repository.
    pub tag: String,
    /// Glob pattern (or filter) to remember for future updates.
    pub pattern: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ListItem {
    name: String,
    detail: String,
    note: Option<&'static str>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum PickerKind {
    Asset { tag: String },
    Release,
}

impl PickerKind {
    fn suggest(&self, selected: &str) -> String {
        match self {
            Self::Asset { tag } => github::suggest_pattern(selected, tag),
            Self::Release => github::suggest_release_pattern(selected),
        }
    }

    fn noun_plural(&self) -> &'static str {
        match self {
            Self::Asset { .. } => "assets",
            Self::Release => "releases",
        }
    }

    fn noun_singular(&self) -> &'static str {
        match self {
            Self::Asset { .. } => "asset",
            Self::Release => "release",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Step {
    Select,
    Pattern {
        selected: String,
        suggested: String,
        input: String,
        /// Byte index into `input` on a char boundary.
        cursor: usize,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Outcome {
    Continue,
    Cancelled,
    Confirmed { selected: String, pattern: String },
}

struct PickerState {
    title: String,
    kind: PickerKind,
    items: Vec<ListItem>,
    filter: String,
    /// Indices into `items`, ordered by match quality.
    filtered: Vec<usize>,
    /// Index into `filtered`.
    selected: usize,
    scroll: usize,
    step: Step,
}

impl PickerState {
    fn new(
        title: String,
        kind: PickerKind,
        items: Vec<ListItem>,
        initial_selected: Option<&str>,
    ) -> Self {
        let mut state = Self {
            title,
            kind,
            items,
            filter: String::new(),
            filtered: Vec::new(),
            selected: 0,
            scroll: 0,
            step: Step::Select,
        };

        state.refilter();

        if let Some(name) = initial_selected
            && let Some(pos) = state
                .filtered
                .iter()
                .position(|&idx| state.items.get(idx).is_some_and(|item| item.name == name))
        {
            state.selected = pos;
        }

        state
    }

    fn refilter(&mut self) {
        let prev_idx = self.filtered.get(self.selected).copied();
        let query = self.filter.trim();

        let mut scored = self
            .items
            .iter()
            .enumerate()
            .filter_map(|(i, item)| {
                let rank = match_score(&item.name, query)?;
                Some((rank, i))
            })
            .collect::<Vec<_>>();

        scored.sort_by_key(|&(rank, i)| (rank, i));
        self.filtered = scored.into_iter().map(|(_, i)| i).collect();

        self.selected = prev_idx
            .and_then(|prev| self.filtered.iter().position(|&idx| idx == prev))
            .unwrap_or(0);

        if self.filtered.is_empty() {
            self.selected = 0;
            self.scroll = 0;
        }
    }

    fn clamp_scroll(&mut self, list_height: usize) {
        if list_height == 0 || self.filtered.is_empty() {
            self.scroll = 0;
            return;
        }

        if self.selected < self.scroll {
            self.scroll = self.selected;
        } else if self.selected >= self.scroll + list_height {
            self.scroll = self.selected + 1 - list_height;
        }

        let max_scroll = self.filtered.len().saturating_sub(list_height);
        self.scroll = self.scroll.min(max_scroll);
    }

    fn pattern_matches(&self, pattern: &str) -> Result<Vec<&str>, String> {
        let trimmed = pattern.trim();

        if trimmed.is_empty() {
            return Err(String::from("pattern cannot be empty"));
        }

        let is_glob = github::is_glob(trimmed);

        if is_glob {
            let compiled = github::compile_pattern(trimmed).map_err(|e| e.to_string())?;
            return Ok(self
                .items
                .iter()
                .filter(|item| compiled.matches(&item.name))
                .map(|item| item.name.as_str())
                .collect());
        }

        if let Some(exact) = self.items.iter().find(|item| item.name == trimmed) {
            return Ok(vec![exact.name.as_str()]);
        }

        Ok(self
            .items
            .iter()
            .filter(|item| item.name.contains(trimmed))
            .map(|item| item.name.as_str())
            .collect())
    }

    fn handle_key(&mut self, key: KeyEvent, list_height: usize) -> Outcome {
        if key.kind == KeyEventKind::Release {
            return Outcome::Continue;
        }

        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
            return Outcome::Cancelled;
        }

        match &mut self.step {
            Step::Select => self.handle_select_key(key, list_height),
            Step::Pattern { .. } => self.handle_pattern_key(key),
        }
    }

    fn handle_select_key(&mut self, key: KeyEvent, list_height: usize) -> Outcome {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);

        match key.code {
            KeyCode::Esc => return Outcome::Cancelled,
            KeyCode::Up => self.move_selection(-1, list_height),
            KeyCode::Down => self.move_selection(1, list_height),
            KeyCode::Char('p') if ctrl => self.move_selection(-1, list_height),
            KeyCode::Char('n') if ctrl => self.move_selection(1, list_height),
            KeyCode::PageUp => {
                let step = isize::try_from(list_height.max(1)).unwrap_or(1);
                self.move_selection(-step, list_height);
            }
            KeyCode::PageDown => {
                let step = isize::try_from(list_height.max(1)).unwrap_or(1);
                self.move_selection(step, list_height);
            }
            KeyCode::Home => {
                self.selected = 0;
                self.clamp_scroll(list_height);
            }
            KeyCode::End => {
                self.selected = self.filtered.len().saturating_sub(1);
                self.clamp_scroll(list_height);
            }
            KeyCode::Backspace => {
                self.filter.pop();
                self.refilter();
                self.clamp_scroll(list_height);
            }
            KeyCode::Char('u') if ctrl => {
                self.filter.clear();
                self.refilter();
                self.clamp_scroll(list_height);
            }
            KeyCode::Char('w') if ctrl => {
                let trimmed = self.filter.trim_end();
                let new_len = trimmed
                    .rfind(|c: char| c.is_whitespace() || matches!(c, '-' | '_' | '.'))
                    .unwrap_or(0);
                self.filter.truncate(new_len);
                self.refilter();
                self.clamp_scroll(list_height);
            }
            KeyCode::Char(c) if !ctrl && !key.modifiers.contains(KeyModifiers::ALT) => {
                self.filter.push(c);
                self.refilter();
                self.clamp_scroll(list_height);
            }
            KeyCode::Enter => {
                if let Some(&idx) = self.filtered.get(self.selected)
                    && let Some(item) = self.items.get(idx)
                {
                    let selected = item.name.clone();
                    let suggested = self.kind.suggest(&selected);
                    let cursor = suggested.len();

                    self.step = Step::Pattern {
                        selected,
                        input: suggested.clone(),
                        suggested,
                        cursor,
                    };
                }
            }
            _ => {}
        }

        Outcome::Continue
    }

    fn handle_pattern_key(&mut self, key: KeyEvent) -> Outcome {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);

        let Step::Pattern {
            selected,
            suggested,
            input,
            cursor,
        } = &mut self.step
        else {
            return Outcome::Continue;
        };

        match key.code {
            KeyCode::Esc => {
                self.step = Step::Select;
            }
            KeyCode::Tab => {
                *input = suggested.clone();
                *cursor = input.len();
            }
            KeyCode::Left => {
                *cursor = prev_char_boundary(input, *cursor);
            }
            KeyCode::Right => {
                *cursor = next_char_boundary(input, *cursor);
            }
            KeyCode::Home => {
                *cursor = 0;
            }
            KeyCode::Char('a') if ctrl => {
                *cursor = 0;
            }
            KeyCode::End => {
                *cursor = input.len();
            }
            KeyCode::Char('e') if ctrl => {
                *cursor = input.len();
            }
            KeyCode::Backspace => {
                let prev = prev_char_boundary(input, *cursor);
                if prev < *cursor {
                    input.drain(prev..*cursor);
                    *cursor = prev;
                }
            }
            KeyCode::Delete => {
                let next = next_char_boundary(input, *cursor);
                if next > *cursor {
                    input.drain(*cursor..next);
                }
            }
            KeyCode::Char('u') if ctrl => {
                input.clear();
                *cursor = 0;
            }
            KeyCode::Char(c) if !ctrl && !key.modifiers.contains(KeyModifiers::ALT) => {
                input.insert(*cursor, c);
                *cursor += c.len_utf8();
            }
            KeyCode::Enter => {
                let pattern = input.trim().to_owned();
                let selected = selected.clone();

                if !pattern.is_empty()
                    && (!github::is_glob(&pattern) || github::compile_pattern(&pattern).is_ok())
                {
                    return Outcome::Confirmed { selected, pattern };
                }
            }
            _ => {}
        }

        Outcome::Continue
    }

    fn move_selection(&mut self, delta: isize, list_height: usize) {
        if self.filtered.is_empty() {
            self.selected = 0;
            return;
        }

        let len = self.filtered.len();
        let next = self.selected.saturating_add_signed(delta).min(len - 1);
        self.selected = next;
        self.clamp_scroll(list_height);
    }
}

/// Score how well `candidate` matches `query`. Lower is better; `None` means no match.
fn match_score(candidate: &str, query: &str) -> Option<u8> {
    if query.is_empty() {
        return Some(0);
    }

    let hay = candidate.to_ascii_lowercase();
    let needle = query.to_ascii_lowercase();

    if hay == needle {
        return Some(0);
    }

    if hay.starts_with(&needle) {
        return Some(1);
    }

    if hay.contains(&needle) {
        return Some(2);
    }

    // Space-separated terms: every term must appear in the filename.
    let mut terms = needle.split_whitespace();
    if let Some(first) = terms.next() {
        let has_multiple = needle.contains(char::is_whitespace);
        if has_multiple && hay.contains(first) && terms.all(|term| hay.contains(term)) {
            return Some(3);
        }
    }

    // Subsequence fuzzy fallback (ignoring spaces).
    let mut chars = hay.chars();
    for target in needle.chars().filter(|c| !c.is_whitespace()) {
        if !chars.any(|c| c == target) {
            return None;
        }
    }

    Some(4)
}

fn prev_char_boundary(s: &str, idx: usize) -> usize {
    s.get(..idx)
        .and_then(|prefix| prefix.char_indices().next_back().map(|(i, _)| i))
        .unwrap_or(0)
}

fn next_char_boundary(s: &str, idx: usize) -> usize {
    s.get(idx..)
        .and_then(|rest| rest.chars().next().map(|c| idx + c.len_utf8()))
        .unwrap_or(s.len())
}

/// Run the compact inline asset picker on stderr.
pub fn run(
    title: &str,
    tag: &str,
    items: &[AssetItem],
    initial_selected: Option<&str>,
    theme: Theme,
) -> io::Result<Option<PickedAsset>> {
    let list = items
        .iter()
        .map(|item| ListItem {
            name: item.name.clone(),
            detail: if item.size > 0 {
                bytes(item.size)
            } else {
                String::new()
            },
            note: item.note,
        })
        .collect::<Vec<_>>();

    let picked = run_picker(
        title,
        PickerKind::Asset {
            tag: tag.to_owned(),
        },
        list,
        initial_selected,
        theme,
    )?;

    Ok(picked.map(|(asset, pattern)| PickedAsset { asset, pattern }))
}

/// Run the compact inline release picker on stderr.
pub fn run_release(
    title: &str,
    items: &[ReleaseItem],
    initial_selected: Option<&str>,
    theme: Theme,
) -> io::Result<Option<PickedRelease>> {
    let list = items
        .iter()
        .map(|item| ListItem {
            name: item.tag.clone(),
            detail: match item.assets {
                0 => String::from("no assets"),
                1 => String::from("1 asset"),
                n => format!("{n} assets"),
            },
            note: item.note,
        })
        .collect::<Vec<_>>();

    let picked = run_picker(title, PickerKind::Release, list, initial_selected, theme)?;

    Ok(picked.map(|(tag, pattern)| PickedRelease { tag, pattern }))
}

fn run_picker(
    title: &str,
    kind: PickerKind,
    items: Vec<ListItem>,
    initial_selected: Option<&str>,
    theme: Theme,
) -> io::Result<Option<(String, String)>> {
    if items.is_empty() {
        return Ok(None);
    }

    let backend = CrosstermBackend::new(io::stderr());
    let term_height = backend.size()?.height;
    // Size the inline viewport to fit the items without taking over the screen.
    let needed = u16::try_from(items.len().saturating_add(4)).unwrap_or(MAX_ROWS);
    let max_allowed = (term_height / 2).max(MIN_ROWS).min(term_height);
    let rows = needed.clamp(MIN_ROWS, MAX_ROWS).min(max_allowed).max(1);

    let mut terminal = Terminal::with_options(
        backend,
        TerminalOptions {
            viewport: Viewport::Inline(rows),
        },
    )?;

    let _raw = RawModeGuard::enter()?;

    let mut state = PickerState::new(title.to_owned(), kind, items, initial_selected);

    let outcome = loop {
        let list_height = usize::from(rows.saturating_sub(3));
        state.clamp_scroll(list_height);

        terminal.draw(|frame| render(frame, &state, theme))?;

        if event::poll(Duration::from_millis(100))?
            && let Event::Key(key) = event::read()?
        {
            match state.handle_key(key, list_height) {
                Outcome::Continue => {}
                Outcome::Cancelled => break None,
                Outcome::Confirmed { selected, pattern } => break Some((selected, pattern)),
            }
        }
    };

    clear_inline(&mut terminal)?;
    Ok(outcome)
}

struct RawModeGuard;

impl RawModeGuard {
    fn enter() -> io::Result<Self> {
        enable_raw_mode()?;
        Ok(Self)
    }
}

impl Drop for RawModeGuard {
    fn drop(&mut self) {
        _ = disable_raw_mode();
    }
}

fn clear_inline(terminal: &mut Terminal<CrosstermBackend<Stderr>>) -> io::Result<()> {
    let area = terminal.get_frame().area();
    let backend = terminal.backend_mut();

    backend.set_cursor_position(Position::new(0, area.y))?;
    backend.clear_region(ClearType::AfterCursor)?;
    terminal.show_cursor()
}

fn render(frame: &mut Frame<'_>, state: &PickerState, theme: Theme) {
    let area = frame.area();
    let bold = theme.style(Role::Strong);
    let dim = theme.style(Role::Dim);
    let accent = theme.mark(Role::Accent);
    let good = theme.style(Role::Good);
    let warn = theme.style(Role::Warn);
    let bad = theme.style(Role::Bad);

    let [header_area, input_area, body_area, footer_area] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Fill(1),
        Constraint::Length(1),
    ])
    .areas(area);

    match &state.step {
        Step::Select => {
            let count = format!(" {}/{}", state.filtered.len(), state.items.len());
            let title_room = usize::from(header_area.width).saturating_sub(count.len());
            let header = Line::from(vec![
                Span::styled(shorten(&sanitize(&state.title), title_room), bold),
                Span::styled(count, dim),
            ]);
            frame.render_widget(Paragraph::new(header), header_area);

            let room = input_area.width.saturating_sub(2);
            let (filter_display, cursor_x) = scrolled(&state.filter, state.filter.len(), room);
            let prompt = if filter_display.is_empty() {
                Line::from(vec![
                    Span::styled("> ", accent),
                    Span::styled("type to filter…", dim),
                ])
            } else {
                Line::from(vec![Span::styled("> ", accent), Span::raw(filter_display)])
            };
            frame.render_widget(Paragraph::new(prompt), input_area);

            let cursor_x = input_area.x.saturating_add(2).saturating_add(cursor_x);
            frame.set_cursor_position(Position::new(
                cursor_x.min(input_area.right().saturating_sub(1)),
                input_area.y,
            ));

            render_list(frame, body_area, state, theme);

            let footer = Span::styled(
                shorten(
                    "↑/↓ move · enter select · esc cancel",
                    usize::from(footer_area.width),
                ),
                dim,
            );
            frame.render_widget(Paragraph::new(footer), footer_area);
        }
        Step::Pattern {
            selected,
            input,
            cursor,
            ..
        } => {
            let header_text = format!("Update pattern for {}", sanitize(selected));
            let header = Span::styled(shorten(&header_text, usize::from(header_area.width)), bold);
            frame.render_widget(Paragraph::new(header), header_area);

            let room = input_area.width.saturating_sub(9);
            let (shown, cursor_x) = scrolled(input, *cursor, room);
            let prompt = Line::from(vec![Span::styled("pattern: ", accent), Span::raw(shown)]);
            frame.render_widget(Paragraph::new(prompt), input_area);

            let cursor_x = input_area.x.saturating_add(9).saturating_add(cursor_x);
            frame.set_cursor_position(Position::new(
                cursor_x.min(input_area.right().saturating_sub(1)),
                input_area.y,
            ));

            let mut lines = Vec::new();
            let width = usize::from(body_area.width);

            match state.pattern_matches(input) {
                Err(err) => {
                    lines.push(Line::from(Span::styled(
                        shorten(&format!("✗ {err}"), width),
                        bad,
                    )));
                }
                Ok(matched) => {
                    let noun = state.kind.noun_singular();
                    let plural = state.kind.noun_plural();
                    let scope = match &state.kind {
                        PickerKind::Asset { tag } => format!(" in {}", sanitize(tag)),
                        PickerKind::Release => String::new(),
                    };

                    let (status_style, status_text) = match matched.as_slice() {
                        [] => (warn, format!("! matches 0 {plural}{scope}")),
                        [one] if *one == selected.as_str() => {
                            (good, format!("✓ matches 1 {noun}{scope}"))
                        }
                        [_] => (
                            warn,
                            format!("! matches 1 {noun}{scope} (not the selected {noun})"),
                        ),
                        many => match &state.kind {
                            PickerKind::Asset { .. } => (
                                warn,
                                format!(
                                    "! matches {} {plural}{scope} (narrow to match 1)",
                                    many.len()
                                ),
                            ),
                            PickerKind::Release => {
                                let newest = many
                                    .iter()
                                    .copied()
                                    .min_by(|a, b| github::newest_first(a, b))
                                    .unwrap_or_default();

                                (
                                    warn,
                                    format!(
                                        "! matches {} {plural} (newest: {}; narrow to match 1)",
                                        many.len(),
                                        sanitize(newest)
                                    ),
                                )
                            }
                        },
                    };

                    lines.push(Line::from(Span::styled(
                        shorten(&status_text, width),
                        status_style,
                    )));

                    let preview_rows = usize::from(body_area.height).saturating_sub(1);
                    let shown = if matched.len() > preview_rows {
                        preview_rows.saturating_sub(1)
                    } else {
                        matched.len()
                    };

                    for name in matched.iter().take(shown) {
                        lines.push(Line::from(Span::styled(
                            shorten(&format!("  {}", sanitize(name)), width),
                            dim,
                        )));
                    }

                    let hidden = matched.len().saturating_sub(shown);
                    if hidden > 0 {
                        lines.push(Line::from(Span::styled(
                            format!("  … and {hidden} more"),
                            dim,
                        )));
                    }
                }
            }

            frame.render_widget(Paragraph::new(lines), body_area);

            let footer = Span::styled(
                shorten(
                    "enter confirm · tab reset · esc back · ctrl-c cancel",
                    usize::from(footer_area.width),
                ),
                dim,
            );
            frame.render_widget(Paragraph::new(footer), footer_area);
        }
    }
}

fn render_list(frame: &mut Frame<'_>, area: Rect, state: &PickerState, theme: Theme) {
    let dim = theme.style(Role::Dim);
    let accent = theme.mark(Role::Accent);

    if state.filtered.is_empty() {
        frame.render_widget(
            Paragraph::new(Span::styled(
                format!("  no matching {}", state.kind.noun_plural()),
                dim,
            )),
            area,
        );
        return;
    }

    let rows = usize::from(area.height);
    let width = usize::from(area.width);

    for (offset, row_area) in area.rows().enumerate() {
        let pos = state.scroll + offset;
        let Some(&idx) = state.filtered.get(pos) else {
            break;
        };
        let Some(item) = state.items.get(idx) else {
            break;
        };

        let is_selected = pos == state.selected;
        let marker = if is_selected { "▸ " } else { "  " };

        let mut suffix = String::new();
        if let Some(note) = item.note {
            suffix.push_str("  [");
            suffix.push_str(note);
            suffix.push(']');
        }
        if !item.detail.is_empty() {
            suffix.push_str("  ");
            suffix.push_str(&item.detail);
        }

        let name_room = width.saturating_sub(2 + suffix.len());
        let name = shorten(&sanitize(&item.name), name_room);

        let line = if is_selected {
            Line::from(vec![
                Span::styled(marker, accent),
                Span::styled(name, accent),
                Span::styled(suffix, dim),
            ])
        } else {
            Line::from(vec![
                Span::raw(marker),
                Span::raw(name),
                Span::styled(suffix, dim),
            ])
        };

        frame.render_widget(Paragraph::new(line), row_area);

        if offset + 1 == rows && state.scroll + rows < state.filtered.len() {
            // Keep the last row as the item itself so the selection never hides
            // behind a footer; scroll position is shown in the header count.
            break;
        }
    }
}

fn display_width(text: &str) -> u16 {
    let total = text.chars().filter_map(char::width).sum::<usize>();
    u16::try_from(total).unwrap_or(u16::MAX)
}

/// What to show of text that is being edited so that the cursor, which is at the
/// byte `cursor` in it, fits in `room`. Also returns where in that the cursor is.
fn scrolled(text: &str, cursor: usize, room: u16) -> (String, u16) {
    let (before, after) = text.split_at_checked(cursor).unwrap_or((text, ""));
    let before = sanitize(before);
    let mut shown = before.as_str();

    while display_width(shown) >= room {
        let mut chars = shown.chars();

        if chars.next().is_none() {
            break;
        }

        shown = chars.as_str();
    }

    (format!("{shown}{}", sanitize(after)), display_width(shown))
}

fn shorten(text: &str, width: usize) -> String {
    let total = text.chars().filter_map(char::width).sum::<usize>();

    if total <= width {
        return text.to_owned();
    }

    if width == 0 {
        return String::new();
    }

    let mut out = String::new();
    let mut used = 1;

    for c in text.chars() {
        used += c.width().unwrap_or(0);

        if used > width {
            break;
        }

        out.push(c);
    }

    out.push('…');
    out
}

#[cfg(test)]
mod tests {
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    use super::super::Theme;
    use super::{ListItem, Outcome, PickerKind, PickerState, render};

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn ctrl(c: char) -> KeyEvent {
        KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL)
    }

    fn sample_items() -> Vec<ListItem> {
        vec![
            ListItem {
                name: String::from("umu-launcher-1.4.4-zipapp.tar"),
                detail: String::from("1.4 MiB"),
                note: None,
            },
            ListItem {
                name: String::from("umu-launcher-1.4.4-zipapp.tar.sha512sum"),
                detail: String::from("160 B"),
                note: None,
            },
            ListItem {
                name: String::from("umu-launcher-1.4.4-source.tar.gz"),
                detail: String::from("1.9 MiB"),
                note: None,
            },
        ]
    }

    fn sample_releases() -> Vec<ListItem> {
        vec![
            ListItem {
                name: String::from("cli-v1.4.4"),
                detail: String::from("4 assets"),
                note: Some("latest"),
            },
            ListItem {
                name: String::from("cli-v1.4.3"),
                detail: String::from("4 assets"),
                note: None,
            },
            ListItem {
                name: String::from("gui-v2.0.0"),
                detail: String::from("6 assets"),
                note: None,
            },
        ]
    }

    fn draw(state: &PickerState, width: u16, height: u16) -> Vec<String> {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal
            .draw(|frame| render(frame, state, Theme::COLOR))
            .unwrap();

        let buffer = terminal.backend().buffer();

        (0..height)
            .map(|y| {
                let row = (0..width)
                    .map(|x| buffer[(x, y)].symbol())
                    .collect::<String>();
                row.trim_end().to_owned()
            })
            .collect()
    }

    #[test]
    fn filters_and_suggests_pattern() {
        let mut state = PickerState::new(
            String::from("Select asset for 1.4.4"),
            PickerKind::Asset {
                tag: String::from("1.4.4"),
            },
            sample_items(),
            None,
        );

        // Type "zipapp" to filter.
        for c in "zipapp".chars() {
            assert_eq!(
                state.handle_key(key(KeyCode::Char(c)), 5),
                Outcome::Continue
            );
        }

        assert_eq!(state.filtered.len(), 2);
        let rows = draw(&state, 70, 7);
        assert!(rows[0].contains("2/3"), "{rows:?}");
        assert!(rows[1].contains("> zipapp"), "{rows:?}");
        assert!(
            rows[2].contains("▸ umu-launcher-1.4.4-zipapp.tar"),
            "{rows:?}"
        );

        // Press Enter to move to pattern step with suggested pattern.
        assert_eq!(state.handle_key(key(KeyCode::Enter), 5), Outcome::Continue);
        let rows = draw(&state, 70, 7);
        assert!(
            rows[1].contains("pattern: umu-launcher-*-zipapp.tar"),
            "{rows:?}"
        );
        assert!(rows[2].contains("✓ matches 1 asset in 1.4.4"), "{rows:?}");

        // Esc goes back to selection.
        assert_eq!(state.handle_key(key(KeyCode::Esc), 5), Outcome::Continue);
        assert_eq!(state.filtered.len(), 2);

        // Enter again, then Enter to confirm.
        assert_eq!(state.handle_key(key(KeyCode::Enter), 5), Outcome::Continue);
        assert_eq!(
            state.handle_key(key(KeyCode::Enter), 5),
            Outcome::Confirmed {
                selected: String::from("umu-launcher-1.4.4-zipapp.tar"),
                pattern: String::from("umu-launcher-*-zipapp.tar"),
            }
        );
    }

    #[test]
    fn edits_and_resets_pattern() {
        let mut state = PickerState::new(
            String::from("Select asset"),
            PickerKind::Asset {
                tag: String::from("1.4.4"),
            },
            sample_items(),
            None,
        );

        state.handle_key(key(KeyCode::Enter), 5);

        // Clear pattern and type a broader wildcard matching 2 files.
        state.handle_key(ctrl('u'), 5);
        for c in "umu-launcher-*-zipapp*".chars() {
            state.handle_key(key(KeyCode::Char(c)), 5);
        }

        let rows = draw(&state, 70, 7);
        assert!(rows[2].contains("matches 2 assets"), "{rows:?}");

        // Tab resets to suggested pattern.
        state.handle_key(key(KeyCode::Tab), 5);
        let rows = draw(&state, 70, 7);
        assert!(
            rows[1].contains("pattern: umu-launcher-*-zipapp.tar"),
            "{rows:?}"
        );
        assert!(rows[2].contains("✓ matches 1 asset"), "{rows:?}");

        // Ctrl-C cancels from pattern step.
        assert_eq!(state.handle_key(ctrl('c'), 5), Outcome::Cancelled);
    }

    #[test]
    fn release_picker_live_tests_pattern() {
        let mut state = PickerState::new(
            String::from("Select release for owner/repo"),
            PickerKind::Release,
            sample_releases(),
            None,
        );

        // Filter to "cli" and pick cli-v1.4.4.
        for c in "cli".chars() {
            state.handle_key(key(KeyCode::Char(c)), 5);
        }
        assert_eq!(state.filtered.len(), 2);

        state.handle_key(key(KeyCode::Enter), 5);
        let rows = draw(&state, 80, 8);
        assert!(rows[1].contains("pattern: cli-v*"), "{rows:?}");
        assert!(rows[2].contains("matches 2 releases"), "{rows:?}");
        assert!(rows[2].contains("newest: cli-v1.4.4"), "{rows:?}");

        // Narrow pattern to match only 1 release.
        state.handle_key(ctrl('u'), 5);
        for c in "cli-v1.4.4".chars() {
            state.handle_key(key(KeyCode::Char(c)), 5);
        }
        let rows = draw(&state, 80, 8);
        assert!(rows[2].contains("✓ matches 1 release"), "{rows:?}");

        assert_eq!(
            state.handle_key(key(KeyCode::Enter), 5),
            Outcome::Confirmed {
                selected: String::from("cli-v1.4.4"),
                pattern: String::from("cli-v1.4.4"),
            }
        );
    }

    #[test]
    fn newest_goes_by_version() {
        let items = ["cli-v1.9.9", "cli-v2.0.0"].map(|tag| {
            let mut item = sample_releases().remove(0);
            item.name = tag.to_owned();
            item
        });

        let title = String::from("Select release");
        let mut state = PickerState::new(title, PickerKind::Release, items.to_vec(), None);
        state.handle_key(key(KeyCode::Enter), 5);
        let rows = draw(&state, 80, 8);
        assert!(rows[2].contains("newest: cli-v2.0.0"), "{rows:?}");
    }

    #[test]
    fn scrolls_to_the_cursor() {
        for (text, cursor, expected) in [
            ("abc", 3, ("abc", 3)),
            ("abcdef", 6, ("def", 3)),
            ("abcdef", 0, ("abcdef", 0)),
            ("abcdef", 4, ("bcdef", 3)),
            ("日本語", 9, ("語", 2)),
            ("", 0, ("", 0)),
        ] {
            let (shown, at) = super::scrolled(text, cursor, 4);
            assert_eq!((shown.as_str(), at), expected, "{text} {cursor}");
        }

        assert_eq!(super::scrolled("abc", 3, 0), (String::new(), 0));
    }

    #[test]
    fn narrow_terminal_does_not_panic() {
        let state = PickerState::new(
            String::from("Select asset for 1.4.4"),
            PickerKind::Asset {
                tag: String::from("1.4.4"),
            },
            sample_items(),
            None,
        );

        let rows = draw(&state, 16, 6);
        assert_eq!(rows.len(), 6);
    }
}
