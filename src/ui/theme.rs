//! What everything that is written looks like.
//!
//! Nothing else decides on colors. What is written tells which [`Role`] it has,
//! and the [`Theme`] what that looks like.

use std::env;

use ratatui::style::{Color, Modifier, Style};

/// What something that is written is there for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    /// Something that went well, or was added.
    Good,
    /// Something that went wrong, or was removed.
    Bad,
    /// Something to look out for, or that was changed.
    Warn,
    /// What can be done next. Nothing else that stays on the terminal looks like
    /// this, so that it is easy to tell apart and to skip.
    Hint,
    /// What is interacted with, or is in progress.
    Accent,
    /// Something to open.
    Link,
    /// What matters the most, such as a question.
    Strong,
    /// What matters less than what is around it.
    Dim,
    /// Everything else.
    Text,
}

/// Decides what things look like, which is nothing in particular unless it is in
/// color.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Theme {
    color: bool,
}

impl Theme {
    /// Without any styling at all.
    pub const PLAIN: Self = Self { color: false };
    /// With styling.
    pub const COLOR: Self = Self { color: true };

    /// The theme for something that is a terminal or not, which the user can have
    /// asked to not have any color in.
    pub fn new(is_terminal: bool) -> Self {
        let wanted = env::var_os("NO_COLOR").is_none_or(|v| v.is_empty())
            && env::var_os("TERM").is_none_or(|term| term != "dumb");

        match is_terminal && wanted {
            true => Self::COLOR,
            false => Self::PLAIN,
        }
    }

    pub fn style(self, role: Role) -> Style {
        if !self.color {
            return Style::new();
        }

        match role {
            Role::Good => Style::new().fg(Color::Green),
            Role::Bad => Style::new().fg(Color::Red),
            Role::Warn => Style::new().fg(Color::Yellow),
            Role::Hint | Role::Accent => Style::new().fg(Color::Cyan),
            Role::Link => Style::new()
                .fg(Color::Cyan)
                .add_modifier(Modifier::UNDERLINED),
            Role::Strong => Style::new().add_modifier(Modifier::BOLD),
            // Unlike gray, this can be read with any background.
            Role::Dim => Style::new().add_modifier(Modifier::DIM),
            Role::Text => Style::new(),
        }
    }

    /// The same for what stands out, such as the word that a warning starts with.
    pub fn mark(self, role: Role) -> Style {
        match self.color {
            true => self.style(role).add_modifier(Modifier::BOLD),
            false => Style::new(),
        }
    }

    /// Style text that is written as it is. It has to be safe for a terminal
    /// already.
    pub fn paint(self, role: Role, text: &str) -> String {
        paint(self.style(role), text)
    }

    /// The same as [`Theme::paint`], with [`Theme::mark`].
    pub fn paint_mark(self, role: Role, text: &str) -> String {
        paint(self.mark(role), text)
    }
}

/// Put what makes a terminal use a style around text.
pub fn paint(style: Style, text: &str) -> String {
    let modifiers = [
        (Modifier::BOLD, "1"),
        (Modifier::DIM, "2"),
        (Modifier::UNDERLINED, "4"),
    ];

    // Written the way crossterm does, since some terminals show bold text in
    // another color after `36`, but not after `38;5;6`.
    let color = match style.fg {
        Some(Color::Red) => Some("38;5;1"),
        Some(Color::Green) => Some("38;5;2"),
        Some(Color::Yellow) => Some("38;5;3"),
        Some(Color::Cyan) => Some("38;5;6"),
        _ => None,
    };

    let codes = modifiers
        .into_iter()
        .filter(|(modifier, _)| style.add_modifier.contains(*modifier))
        .map(|(_, code)| code)
        .chain(color)
        .collect::<Vec<_>>();

    if codes.is_empty() || text.is_empty() {
        return text.to_owned();
    }

    format!("\x1b[{}m{text}\x1b[0m", codes.join(";"))
}

#[cfg(test)]
mod tests {
    use ratatui::backend::IntoCrossterm;
    use ratatui::crossterm::style::Colored;
    use ratatui::style::Style;

    use super::{Role, Theme, paint};

    const ROLES: [Role; 9] = [
        Role::Good,
        Role::Bad,
        Role::Warn,
        Role::Hint,
        Role::Accent,
        Role::Link,
        Role::Strong,
        Role::Dim,
        Role::Text,
    ];

    #[test]
    fn paints() {
        let theme = Theme::COLOR;
        assert_eq!(theme.paint(Role::Hint, "a"), "\x1b[38;5;6ma\x1b[0m");
        assert_eq!(theme.paint_mark(Role::Warn, "a"), "\x1b[1;38;5;3ma\x1b[0m");
        assert_eq!(theme.paint(Role::Link, "a"), "\x1b[4;38;5;6ma\x1b[0m");
        assert_eq!(theme.paint(Role::Text, "a"), "a");
        assert_eq!(theme.paint(Role::Bad, ""), "");
    }

    #[test]
    fn colors_are_written_like_crossterm() {
        // It otherwise writes no colors when NO_COLOR is set.
        Colored::set_ansi_color_disabled(false);

        for role in ROLES {
            let Some(color) = Theme::COLOR.style(role).fg else {
                continue;
            };

            let expected = Colored::ForegroundColor(color.into_crossterm()).to_string();
            let painted = paint(Style::new().fg(color), "a");
            assert_eq!(painted, format!("\x1b[{expected}ma\x1b[0m"), "{role:?}");
        }
    }

    #[test]
    fn every_style_can_be_painted() {
        for role in ROLES {
            let painted = Theme::COLOR.paint(role, "a");
            assert_eq!(painted == "a", role == Role::Text, "{role:?}");
            assert_eq!(Theme::PLAIN.paint(role, "a"), "a");
            assert_eq!(Theme::PLAIN.paint_mark(role, "a"), "a");
        }
    }
}
