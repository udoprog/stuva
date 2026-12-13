//! What tasks and lines look like.

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::Style;
use ratatui::text::{Line as Text, Span};
use ratatui::widgets::{LineGauge, Paragraph};
use unicode_width::UnicodeWidthChar;

use super::theme::{Role, Theme, paint};
use super::{Line, State, Tone, bytes, lock};

const SPINNER: &[&str] = &["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];

/// The width of the widest verb, which are aligned to each other.
const VERB: u16 = 12;
/// The width of progress bars, including the percentage before them.
const BAR: u16 = 32;
/// The width of what is written after progress bars.
const STATS: u16 = 34;
/// How long something goes on for before telling how long that has been.
const SLOW: Duration = Duration::from_secs(3);

impl Tone {
    fn symbol(self) -> &'static str {
        match self {
            Self::Done => "✓",
            Self::Failed => "✗",
            Self::Error => "error:",
            Self::Warn => "warning:",
            Self::Info => "·",
            Self::Hint => "Hint:",
            Self::Debug => "debug:",
            Self::Trace => "trace:",
            Self::Detail => " ",
            Self::Created => "  created",
            Self::Changed => "  changed",
            Self::Removed => "  removed",
            Self::Hunk => "   ",
            Self::Context => "     ",
            Self::Insert => "    +",
            Self::Delete => "    -",
        }
    }

    /// How far to indent what there is no room for on the first row.
    fn indent(self) -> usize {
        match self {
            Self::Detail | Self::Created | Self::Changed | Self::Removed | Self::Hunk => 4,
            Self::Context | Self::Insert | Self::Delete => 6,
            _ => 2,
        }
    }

    fn role(self) -> Role {
        match self {
            Self::Done | Self::Created | Self::Insert => Role::Good,
            Self::Failed | Self::Error | Self::Removed | Self::Delete => Role::Bad,
            Self::Warn | Self::Changed => Role::Warn,
            Self::Hint => Role::Hint,
            Self::Hunk => Role::Accent,
            Self::Info | Self::Debug | Self::Trace => Role::Dim,
            Self::Detail | Self::Context => Role::Text,
        }
    }

    /// What the text has, which is left alone unless all of it is something other
    /// than what is told.
    fn body(self) -> Role {
        match self {
            Self::Hint | Self::Debug | Self::Trace | Self::Hunk | Self::Insert | Self::Delete => {
                self.role()
            }
            _ => Role::Text,
        }
    }
}

/// Write a line without any styling.
pub fn plain(line: &Line) -> String {
    let symbol = line.tone.symbol();

    // Such as an empty line in a diff.
    if line.text.is_empty() {
        return symbol.trim_end().to_owned();
    }

    match &line.origin {
        Some(origin) => format!("{symbol} {origin}: {}", super::sanitize(&line.text)),
        None => format!("{symbol} {}", super::sanitize(&line.text)),
    }
}

/// The parts of a line, and what they look like.
fn parts(line: &Line, theme: Theme) -> Vec<(String, Style)> {
    let mark = theme.mark(line.tone.role());
    let mut parts = vec![(format!("{} ", line.tone.symbol()), mark)];

    if let Some(origin) = &line.origin {
        parts.push((format!("{origin}: "), theme.style(Role::Dim)));
    }

    let body = theme.style(line.tone.body());
    parts.push((super::sanitize(&line.text), body));
    parts
}

/// Write a line for a terminal, which is left to wrap it.
pub fn painted(line: &Line, theme: Theme) -> String {
    if theme == Theme::PLAIN || line.text.is_empty() {
        return plain(line);
    }

    let parts = parts(line, theme);
    parts
        .iter()
        .map(|(text, style)| paint(*style, text))
        .collect()
}

/// Split a line over as many rows as it needs, with those past the first being
/// indented.
pub fn wrap(line: &Line, width: u16, theme: Theme) -> Vec<Text<'static>> {
    let indent = line.tone.indent();
    let width = usize::from(width).max(indent + 2);

    let mut rows = Vec::new();
    let mut row = Vec::new();
    let mut used = 0;

    for (text, style) in parts(line, theme) {
        let mut span = String::new();

        for c in text.chars() {
            let w = c.width().unwrap_or(0);

            if used + w > width {
                row.push(Span::styled(core::mem::take(&mut span), style));
                rows.push(Text::from(core::mem::take(&mut row)));
                row.push(Span::raw(" ".repeat(indent)));
                used = indent;
            }

            used += w;
            span.push(c);
        }

        if !span.is_empty() {
            row.push(Span::styled(span, style));
        }
    }

    rows.push(Text::from(row));
    rows
}

/// Draw the tasks which are in progress.
pub fn tasks(frame: &mut Frame<'_>, tasks: &[Arc<State>], elapsed: Duration, theme: Theme) {
    let area = frame.area();
    let rows = usize::from(area.height);

    // The last row tells how many tasks there are no room for.
    let shown = if tasks.len() > rows {
        rows.saturating_sub(1)
    } else {
        tasks.len()
    };

    for (task, row) in tasks.iter().take(shown).zip(area.rows()) {
        self::task(frame, task, row, elapsed, theme);
    }

    let hidden = tasks.len() - shown;

    if hidden > 0
        && let Some(row) = area.rows().nth(shown)
    {
        frame.render_widget(Paragraph::new(format!("  and {hidden} more")), row);
    }
}

fn task(frame: &mut Frame<'_>, task: &State, area: Rect, elapsed: Duration, theme: Theme) {
    let dim = theme.style(Role::Dim);
    let accent = theme.style(Role::Accent);
    let bold = theme.style(Role::Strong);

    let frames = elapsed.as_millis() / super::TICK.as_millis();
    let turn = usize::try_from(frames).unwrap_or_default();
    let spinner = SPINNER
        .get(turn % SPINNER.len())
        .copied()
        .unwrap_or_default();

    let subject = super::sanitize(&lock(&task.subject));

    let (verb, spent, counts) = {
        let phase = lock(&task.phase);
        (phase.verb, phase.started.elapsed(), phase.bytes)
    };

    let done = task.done.load(Ordering::Relaxed);
    let total = task.total.load(Ordering::Relaxed);

    // Bars are the first thing to go when there is little room.
    let bar = total > 0 && area.width >= 2 + VERB + 1 + 16 + BAR + 2;
    let stats = counts && area.width >= 2 + VERB + 1 + 16 + STATS;

    let [spin_area, verb_area, subject_area, bar_area, stats_area] = Layout::horizontal([
        Constraint::Length(2),
        Constraint::Length(VERB + 1),
        Constraint::Fill(1),
        Constraint::Length(if bar && (!stats || area.width >= 97) {
            BAR
        } else {
            0
        }),
        Constraint::Length(if stats { STATS } else { 0 }),
    ])
    .areas(area);

    frame.render_widget(Paragraph::new(Span::styled(spinner, accent)), spin_area);
    frame.render_widget(Paragraph::new(Span::styled(verb, bold)), verb_area);

    let note = if counts {
        String::new()
    } else if total > 0 {
        format!("  {done} of {total}")
    } else if spent >= SLOW {
        format!("  {}s", spent.as_secs())
    } else {
        String::new()
    };

    // There is no point in a number without knowing what it is about.
    let room = usize::from(subject_area.width.saturating_sub(1));
    let left = room.checked_sub(note.len()).filter(|left| *left >= 8);
    let (room, note) = left.map_or((room, String::new()), |left| (left, note));

    let text = Text::from(vec![
        Span::raw(shorten(&subject, room)),
        Span::styled(note, dim),
    ]);

    frame.render_widget(Paragraph::new(text), subject_area);

    if bar_area.width > 0 {
        let ratio = (done as f64 / total as f64).clamp(0.0, 1.0);

        frame.render_widget(
            LineGauge::default()
                .ratio(ratio)
                .label(format!("{:>3.0}%", (ratio * 100.0).floor()))
                .filled_symbol("━")
                .unfilled_symbol("─")
                .filled_style(accent)
                .unfilled_style(dim),
            bar_area,
        );
    }

    if stats_area.width > 0 {
        let mut text = if total > 0 {
            format!("  {} / {}", bytes(done), bytes(total))
        } else {
            format!("  {}", bytes(done))
        };

        // The rate is all over the place to begin with.
        if spent >= Duration::from_millis(500) {
            let rate = (done as f64 / spent.as_secs_f64()) as u64;
            text.push_str(&format!("  {}/s", bytes(rate)));
        }

        frame.render_widget(Paragraph::new(Span::styled(text, dim)), stats_area);
    }
}

/// Shorten text to fit, keeping its start.
fn shorten(text: &str, width: usize) -> String {
    let total = text.chars().filter_map(char::width).sum::<usize>();

    if total <= width {
        return text.to_owned();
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
    use std::sync::atomic::AtomicU64;
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use ratatui::style::Color;

    use super::super::theme::Theme;
    use super::super::{Line, Phase, State, Tone};
    use super::{painted, plain, tasks, wrap};

    fn state(verb: &'static str, subject: &str, done: u64, total: u64, bytes: bool) -> Arc<State> {
        Arc::new(State {
            id: 0,
            subject: Mutex::new(subject.to_owned()),
            phase: Mutex::new(Phase {
                verb,
                started: Instant::now(),
                bytes,
            }),
            done: AtomicU64::new(done),
            total: AtomicU64::new(total),
        })
    }

    fn draw(width: u16, height: u16, list: &[Arc<State>]) -> Vec<String> {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal
            .draw(|frame| tasks(frame, list, Duration::ZERO, Theme::COLOR))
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
    fn progress() {
        let list = [
            state("Downloading", "ripgrep", 512 * 1024, 1024 * 1024, true),
            state("Inspecting", "fd", 0, 0, false),
        ];

        assert_eq!(
            draw(100, 2, &list),
            [
                "⠋ Downloading  ripgrep             50% ━━━━━━━━━━━━━──────────────  512.0 KiB / 1.0 MiB",
                "⠋ Inspecting   fd",
            ]
        );
    }

    #[test]
    fn items() {
        let list = [
            state("Checking", "for updates", 1, 4, false),
            state("Requesting", "fd", 0, 0, false),
        ];

        if let Some(at) = Instant::now().checked_sub(Duration::from_secs(12)) {
            super::lock(&list[1].phase).started = at;
        }

        assert_eq!(
            draw(80, 2, &list),
            [
                "⠋ Checking     for updates  1 of 4               25% ━━━━━━─────────────────────",
                "⠋ Requesting   fd  12s",
            ]
        );

        assert_eq!(draw(24, 1, &list[..1]), ["⠋ Checking     for upd…"]);
    }

    #[test]
    fn narrow() {
        let list = [state("Downloading", "ripgrep-14.1.0", 1, 2, true)];
        assert_eq!(draw(24, 1, &list), ["⠋ Downloading  ripgrep…"]);
        assert_eq!(draw(1, 1, &list).len(), 1);
    }

    #[test]
    fn overflow() {
        let list = (0..5)
            .map(|_| state("Inspecting", "a", 0, 0, false))
            .collect::<Vec<_>>();
        assert_eq!(
            draw(40, 3, &list),
            ["⠋ Inspecting   a", "⠋ Inspecting   a", "  and 3 more"]
        );
    }

    #[test]
    fn lines() {
        let line = Line {
            tone: Tone::Warn,
            origin: Some(String::from("hyper")),
            text: String::from("something\x1b[2J happened"),
        };

        assert_eq!(
            plain(&line),
            "warning: hyper: something\u{fffd}[2J happened"
        );

        let rows = wrap(&line, 20, Theme::COLOR)
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>();

        assert_eq!(
            rows,
            ["warning: hyper: some", "  thing\u{fffd}[2J happened"]
        );
    }

    #[test]
    fn diffs() {
        let line = |tone, text: &str| Line {
            tone,
            origin: None,
            text: text.to_owned(),
        };

        let inserted = line(Tone::Insert, "Name=\x1b[31mA long name");
        assert_eq!(plain(&inserted), "    + Name=\u{fffd}[31mA long name");
        assert_eq!(plain(&line(Tone::Context, "")), "");

        let rows = wrap(&inserted, 20, Theme::COLOR);
        let text = rows.iter().map(ToString::to_string).collect::<Vec<_>>();
        assert_eq!(text, ["    + Name=\u{fffd}[31mA lo", "      ng name"]);

        let colors = |theme| {
            let rows = wrap(&inserted, 80, theme);
            let spans = rows.iter().flat_map(|row| row.spans.clone());
            spans.map(|span| span.style.fg).collect::<Vec<_>>()
        };

        assert_eq!(colors(Theme::COLOR), [Some(Color::Green); 2]);
        assert_eq!(colors(Theme::PLAIN), [None; 2]);
    }
    #[test]
    fn painted_lines() {
        let line = |tone, text: &str| Line {
            tone,
            origin: None,
            text: text.to_owned(),
        };

        let hint = line(Tone::Hint, "use `a\x1b[31m`");
        assert_eq!(plain(&hint), "Hint: use `a\u{fffd}[31m`");
        assert_eq!(painted(&hint, Theme::PLAIN), plain(&hint));

        assert_eq!(
            painted(&hint, Theme::COLOR),
            "\x1b[1;38;5;6mHint: \x1b[0m\x1b[38;5;6muse `a\u{fffd}[31m`\x1b[0m"
        );

        let done = line(Tone::Done, "Installed it");
        assert_eq!(
            painted(&done, Theme::COLOR),
            "\x1b[1;38;5;2m✓ \x1b[0mInstalled it"
        );

        let mut warning = line(Tone::Warn, "careful");
        warning.origin = Some(String::from("hyper"));

        assert_eq!(
            painted(&warning, Theme::COLOR),
            "\x1b[1;38;5;3mwarning: \x1b[0m\x1b[2mhyper: \x1b[0mcareful"
        );
    }
}
