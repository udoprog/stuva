//! What lines look like.

use ratatui::style::Style;

use super::theme::{Role, Theme, paint};
use super::{Line, Tone};

impl Tone {
    fn symbol(self) -> &'static str {
        match self {
            Self::Warn => "warning:",
            Self::Hint => "Hint:",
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

    fn role(self) -> Role {
        match self {
            Self::Created | Self::Insert => Role::Good,
            Self::Removed | Self::Delete => Role::Bad,
            Self::Warn | Self::Changed => Role::Warn,
            Self::Hint => Role::Hint,
            Self::Hunk => Role::Accent,
            Self::Detail | Self::Context => Role::Text,
        }
    }

    /// What the text has, which is left alone unless all of it is something other
    /// than what is told.
    fn body(self) -> Role {
        match self {
            Self::Hint | Self::Hunk | Self::Insert | Self::Delete => self.role(),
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

#[cfg(test)]
mod tests {
    use super::super::theme::Theme;
    use super::super::{Line, Tone};
    use super::{painted, plain};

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

        let mut warning = line(Tone::Warn, "careful");
        warning.origin = Some(String::from("hyper"));

        assert_eq!(
            painted(&warning, Theme::COLOR),
            "\x1b[1;38;5;3mwarning: \x1b[0m\x1b[2mhyper: \x1b[0mcareful"
        );
    }
}
