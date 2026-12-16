//! Feedback while work is in progress.
//!
//! The pickers are drawn here, while fanfare leaves the terminal to them, along
//! with the look of what stuva prints and describes itself.

mod picker;
mod render;
mod theme;

pub use self::picker::{AssetItem, PickedAsset, PickedRelease, ReleaseItem};
pub use self::theme::{Role, Theme};

use std::io::{self, IsTerminal};
use std::time::Duration;

use fanfare::{Scope, Stream};

/// What a line that is written tells.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tone {
    /// What can be done next.
    Hint,
    /// Something that follows from the line before it, as do those below.
    Detail,
    Created,
    Changed,
    Removed,
    /// Where a part of a diff is.
    Hunk,
    /// What is the same on both sides of a diff.
    Context,
    Insert,
    Delete,
}

/// A line which stays on the terminal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Line {
    pub tone: Tone,
    /// Where it comes from, if it is not from stuva itself.
    pub origin: Option<String>,
    pub text: String,
}

impl Line {
    /// What is written to a terminal, or to something else with a theme that is
    /// plain.
    pub(crate) fn painted(&self, theme: Theme) -> String {
        render::painted(self, theme)
    }
}

/// Whether a picker can be drawn on the terminal, which it asks where the
/// cursor is over standard output.
pub(crate) fn can_pick(scope: &Scope) -> bool {
    scope.can_ask() && scope.is_live() && io::stdout().is_terminal()
}

/// Show an inline picker to select a release asset and confirm an update
/// pattern. Returns `Ok(None)` if it can't be shown or it was cancelled.
pub(crate) fn pick_asset(
    scope: &Scope,
    title: &str,
    tag: &str,
    items: &[AssetItem],
    initial_selected: Option<&str>,
) -> io::Result<Option<PickedAsset>> {
    if !can_pick(scope) {
        return Ok(None);
    }

    let _terminal = scope.interactive().reads_input();
    picker::run(title, tag, items, initial_selected, theme(scope))
}

/// Show an inline picker to select a release and confirm an update tag
/// pattern. Returns `Ok(None)` if it can't be shown or it was cancelled.
pub(crate) fn pick_release(
    scope: &Scope,
    title: &str,
    items: &[ReleaseItem],
    initial_selected: Option<&str>,
) -> io::Result<Option<PickedRelease>> {
    if !can_pick(scope) {
        return Ok(None);
    }

    let _terminal = scope.interactive().reads_input();
    picker::run_release(title, items, initial_selected, theme(scope))
}

/// The theme of what is drawn on standard error, as pickers are.
fn theme(scope: &Scope) -> Theme {
    Theme::new(scope.is_colored(Stream::Stderr))
}

/// The theme of what is printed to standard output.
pub(crate) fn out_theme(scope: &Scope) -> Theme {
    Theme::new(scope.is_colored(Stream::Stdout))
}

/// Make text from elsewhere safe to write to a terminal.
pub fn sanitize(text: &str) -> String {
    text.chars()
        .map(|c| match c {
            '\n' | '\t' => ' ',
            c if c.is_control() => '\u{fffd}',
            c => c,
        })
        .collect()
}

/// Format a number of bytes.
pub fn bytes(n: u64) -> String {
    const UNITS: &[&str] = &["KiB", "MiB", "GiB", "TiB"];

    let mut value = n as f64;
    let mut unit = "B";

    for next in UNITS {
        // What would be rounded up to 1024.
        if value < 1023.95 {
            break;
        }

        value /= 1024.0;
        unit = next;
    }

    if unit == "B" {
        format!("{n} B")
    } else {
        format!("{value:.1} {unit}")
    }
}

/// Format how long something took.
pub fn duration(d: Duration) -> String {
    let secs = d.as_secs();

    match secs {
        0 => format!("{}ms", d.as_millis()),
        1..60 => format!("{:.1}s", d.as_secs_f64()),
        _ => format!("{}m{:02}s", secs / 60, secs % 60),
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::{bytes, duration, sanitize};

    #[test]
    fn formats() {
        assert_eq!(bytes(0), "0 B");
        assert_eq!(bytes(1023), "1023 B");
        assert_eq!(bytes(1024), "1.0 KiB");
        assert_eq!(bytes(1024 * 1024 - 1), "1.0 MiB");
        assert_eq!(bytes(5 * 1024 * 1024 / 2), "2.5 MiB");
        assert_eq!(bytes(u64::MAX), "16777216.0 TiB");
        assert_eq!(duration(Duration::from_millis(340)), "340ms");
        assert_eq!(duration(Duration::from_millis(1340)), "1.3s");
        assert_eq!(duration(Duration::from_secs(61)), "1m01s");
        assert_eq!(sanitize("a\x1b[31mb"), "a\u{fffd}[31mb");
    }
}
