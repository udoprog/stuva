//! The terminal, for as long as tasks are shown in it.

use std::collections::VecDeque;
use std::io::{self, Stderr};
use std::sync::Arc;
use std::time::Duration;

use ratatui::backend::{Backend, ClearType, CrosstermBackend};
use ratatui::layout::Position;
use ratatui::{Terminal, TerminalOptions, Viewport};

use super::{Line, State, render};

/// How many tasks are shown at the same time.
const ROWS: u16 = 6;

/// How many lines are inserted in one go, to keep the buffer they are drawn to
/// from growing too large.
const BATCH: usize = 64;

pub struct Term {
    terminal: Terminal<CrosstermBackend<Stderr>>,
    color: bool,
}

impl Term {
    pub fn open() -> io::Result<Self> {
        let backend = CrosstermBackend::new(io::stderr());
        // Leave room for something other than tasks on small terminals.
        let rows = ROWS.min(backend.size()?.height / 2).max(1);

        let terminal = Terminal::with_options(
            backend,
            TerminalOptions {
                viewport: Viewport::Inline(rows),
            },
        )?;

        let color = std::env::var_os("NO_COLOR").is_none_or(|v| v.is_empty());
        Ok(Self { terminal, color })
    }

    /// Insert lines above the tasks, and show how far along those are.
    pub fn update(
        &mut self,
        lines: &mut VecDeque<Line>,
        tasks: &[Arc<State>],
        elapsed: Duration,
    ) -> io::Result<()> {
        self.insert(lines)?;

        let color = self.color;
        self.terminal
            .draw(|frame| render::tasks(frame, tasks, elapsed, color))?;
        Ok(())
    }

    /// Insert lines above the tasks. They are only removed from `lines` once
    /// they have been written.
    pub fn insert(&mut self, lines: &mut VecDeque<Line>) -> io::Result<()> {
        while !lines.is_empty() {
            // Accounts for the terminal having been resized.
            self.terminal.autoresize()?;

            let width = self.terminal.get_frame().area().width;
            let count = lines.len().min(BATCH);

            let rows = lines
                .iter()
                .take(count)
                .flat_map(|line| render::wrap(line, width, self.color))
                .collect::<Vec<_>>();

            let height = u16::try_from(rows.len()).unwrap_or(u16::MAX);

            self.terminal.insert_before(height, |buf| {
                for (row, y) in rows.iter().zip(buf.area.rows()) {
                    buf.set_line(y.x, y.y, row, y.width);
                }
            })?;

            lines.drain(..count);
        }

        Ok(())
    }

    /// Remove the tasks, and put the cursor where they were.
    pub fn close(&mut self) -> io::Result<()> {
        let area = self.terminal.get_frame().area();
        let backend = self.terminal.backend_mut();

        backend.set_cursor_position(Position::new(0, area.y))?;
        backend.clear_region(ClearType::AfterCursor)?;
        self.terminal.show_cursor()
    }
}
