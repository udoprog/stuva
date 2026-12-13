//! What is decided about files as text, for the user to change in an editor.
//!
//! Each line is a word for what is decided followed by a path. Only those that
//! differ from what already is decided mean anything, so removing lines does no
//! harm.

use std::collections::BTreeMap;
use std::fmt::Write;

use because::Context;

use super::Decision;
use crate::app::inside;
use crate::error::{Message, Result, fail};

/// How many of the files that a line is about to name.
const FILES: usize = 10;

/// Paths longer than this do not push what is told about the others away.
const WIDTH: usize = 40;

/// Something to decide about.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    /// The path or pattern.
    pub path: String,
    pub decision: Option<Decision>,
    /// What there is to tell about it.
    pub note: String,
    /// The files that it is about, unless that is clear from the path.
    pub files: Vec<String>,
}

fn word(decision: Option<Decision>) -> &'static str {
    match decision {
        Some(Decision::Keep) => "keep",
        Some(Decision::Ignore) => "ignore",
        None => "undecided",
    }
}

/// Write a listing of what is in the package `name`, which is only what is extra
/// if `only_extra`.
pub fn write(name: &str, rows: &[Row], only_extra: bool) -> String {
    let what = match only_extra {
        true => "extra, which is that they did not come with it",
        false => "extra, changed or already decided on",
    };

    let mut out = format!(
        "# These files in {name} are {what}.\n\
         # Change the first word of a line to decide what happens to them, then save and\n\
         # close. There is more help at the end.\n"
    );

    if rows.is_empty() {
        out.push_str("\n# There are none right now, but you can add lines of your own.\n");
    }

    let width = rows.iter().map(|row| quote(&row.path).chars().count());
    let width = width.filter(|width| *width <= WIDTH).max().unwrap_or(0);
    let mut last = None;

    for row in rows {
        // Those which are the same are next to each other.
        if last != Some(row.decision) {
            out.push('\n');
            last = Some(row.decision);
        }

        let path = quote(&row.path);
        let decided = row.decision.map_or("undecided", Decision::as_str);

        _ = writeln!(
            out,
            "{:<9} {path:<width$}  # {decided}, {}",
            word(row.decision),
            row.note
        );

        for file in row.files.iter().take(FILES) {
            _ = writeln!(out, "#           {}", quote(file));
        }

        if let Some(more @ 1..) = row.files.len().checked_sub(FILES) {
            _ = writeln!(out, "#           and {more} more");
        }
    }

    _ = write!(
        out,
        "
# What to do with them:
#
# k, keep <path>       bring it along to the version in use, now and after updates
# i, ignore <path>     it does not matter, and goes away with the version it is in
# u, undecided <path>  forget what was decided, so that you are told about it
#
# Files that are \"extra\" did not come with {name}. They are often something that it
# has saved, or that you have put there.
#
# A path is relative to the directory of the package. One of a directory is about
# everything in it, including what is not there yet, and the closest one is what
# counts. You can add lines of your own, with patterns such as:
#
#   keep saves/*.dat
#   ignore saves/cache
#
# What comes after a # is ignored. Write a path that has a # in it with quotes,
# like \"a #1.txt\". Nothing happens to lines that you remove or do not change, so
# remove everything to not change anything.
"
    );

    out
}

/// Read what is decided about each path in a listing.
pub fn parse(name: &str, text: &str) -> Result<BTreeMap<String, Option<Decision>>> {
    let mut out = BTreeMap::new();

    for (n, line) in (1..).zip(text.lines()) {
        let line = line.trim();

        if line.is_empty() || line.starts_with('#') {
            continue;
        }

        let (path, decision) = parse_line(name, line).with_context(|| Message::Line {
            n,
            line: line.to_owned(),
        })?;

        if let Some(other) = out.insert(path.clone(), decision)
            && other != decision
        {
            fail!(Message::DecidedTwice {
                n,
                line: line.to_owned(),
                path,
                decision: word(other)
            });
        }
    }

    Ok(out)
}

fn parse_line(name: &str, line: &str) -> Result<(String, Option<Decision>)> {
    let (first, rest) = line.split_once(char::is_whitespace).unwrap_or((line, ""));

    let decision = match first {
        "k" | "keep" => Some(Decision::Keep),
        "i" | "ignore" => Some(Decision::Ignore),
        "u" | "undecided" => None,
        _ => fail!(Message::NotDecision {
            text: first.to_owned()
        }),
    };

    let rest = rest.trim_start();

    let path = if rest.starts_with('"') {
        let mut parts = serde_json::Deserializer::from_str(rest).into_iter::<String>();

        let path = parts
            .next()
            .and_then(Result::ok)
            .context(Message::BadQuotes)?;

        let after = rest.get(parts.byte_offset()..).unwrap_or_default().trim();

        if !after.is_empty() && !after.starts_with('#') {
            fail!(Message::AfterPath);
        }

        path
    } else {
        let comment = rest
            .match_indices('#')
            .map(|(at, _)| rest.split_at(at).0)
            .find(|before| before.is_empty() || before.ends_with(char::is_whitespace));

        comment.unwrap_or(rest).trim_end().to_owned()
    };

    if path.is_empty() {
        fail!(Message::NoPathAfter {
            word: first.to_owned()
        });
    }

    Ok((inside(name, &path)?, decision))
}

/// Write a path so that it is read as the same one.
fn quote(path: &str) -> String {
    let is_plain = !path.contains('#')
        && !path.contains(char::is_control)
        && !path.starts_with('"')
        && path.trim() == path;

    if is_plain {
        return path.to_owned();
    }

    serde_json::Value::from(path).to_string()
}

#[cfg(test)]
mod tests {
    use super::Decision::{Ignore, Keep};
    use super::{Row, parse, write};

    fn row(path: &str, decision: Option<super::Decision>, files: &[&str]) -> Row {
        Row {
            path: path.to_owned(),
            decision,
            note: String::from("extra"),
            files: files.iter().map(|&file| file.to_owned()).collect(),
        }
    }

    #[test]
    fn reads_what_is_written() {
        let odd = [
            "a b",
            "a #1",
            "#",
            "\"",
            " a",
            "a\\b",
            "a\nkeep b",
            "å/[x]*",
            "a#b",
        ];

        for decision in [None, Some(Keep), Some(Ignore)] {
            let rows = odd.map(|path| row(path, decision, &["x\nkeep y"]));
            let text = write("tool", &rows, false);
            let read = parse("tool", &text).unwrap();
            assert_eq!(read.len(), odd.len(), "{text}");

            for path in odd {
                assert_eq!(read.get(path), Some(&decision), "{path:?}: {text}");
            }
        }

        assert!(parse("tool", &write("tool", &[], true)).unwrap().is_empty());
    }

    #[test]
    fn layout() {
        let files = (0..12).map(|n| format!("logs/{n}")).collect::<Vec<_>>();
        let files = files.iter().map(String::as_str).collect::<Vec<_>>();

        let text = write(
            "tool",
            &[row("logs/", None, &files), row("my saves", Some(Keep), &[])],
            false,
        );

        let lines = text.lines().skip(3).collect::<Vec<_>>();
        assert_eq!(lines[1], "undecided logs/     # undecided, extra");
        assert_eq!(lines[2], "#           logs/0");
        assert_eq!(lines[12], "#           and 2 more");
        assert_eq!(lines[14], "keep      my saves  # kept, extra");
        assert!(text.lines().all(|line| line.len() <= 82), "{text}");
    }

    #[test]
    fn reads_what_is_changed() {
        let text =
            "k a\ni ./b/  # what\n\tu\tc d #\nignore *.log\nk a\n# k e\n\nkeep \"f #\" # g\n";
        let read = parse("tool", text).unwrap();
        let read = read.iter().map(|(path, d)| (path.as_str(), *d));

        assert_eq!(
            read.collect::<Vec<_>>(),
            [
                ("*.log", Some(Ignore)),
                ("a", Some(Keep)),
                ("b", Some(Ignore)),
                ("c d", None),
                ("f #", Some(Keep)),
            ]
        );
    }

    #[test]
    fn tells_what_is_wrong() {
        for (text, expected) in [
            (
                "\nkep a",
                "line 2: kep a: expected keep, ignore or undecided",
            ),
            ("keep", "there has to be a path after keep"),
            ("keep # a", "there has to be a path after keep"),
            ("keep ../a", "has to be a path inside of tool"),
            ("keep \"a", "wrong with the quotes"),
            ("keep \"a\" b", "something after the path"),
            ("keep a\nignore a/", "line 2: ignore a/: a already is keep"),
        ] {
            let error = format!(
                "{:#}",
                anyhow::Error::from(parse("tool", text).unwrap_err())
            );
            assert!(error.contains(expected), "{error}");
        }
    }
}
