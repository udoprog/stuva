//! What is decided about files as text, for the user to change in an editor.
//!
//! Each line is a path followed by a word for what is decided. Only those that
//! differ from what already is decided mean anything, so removing lines does no
//! harm.

use std::collections::BTreeMap;
use std::fmt::Write;

use because::Context;

use super::Decision;
use crate::app::inside;
use crate::error::{Message, Result, fail};

/// Something to decide about.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    /// The path or pattern.
    pub path: String,
    pub decision: Option<Decision>,
}

fn short(decision: Option<Decision>) -> &'static str {
    match decision {
        Some(Decision::Keep) => "k",
        Some(Decision::Ignore) => "i",
        None => "u",
    }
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
         # Change the action after a path to decide what happens to it, then save and\n\
         # close. There is more help at the end.\n"
    );

    if rows.is_empty() {
        out.push_str("\n# There are none right now, but you can add lines of your own.\n");
    }

    let mut last = None;

    for row in rows {
        // Those which are the same are next to each other.
        if last != Some(row.decision) {
            out.push('\n');
            last = Some(row.decision);
        }

        let path = quote(&row.path);

        _ = writeln!(out, "{path} {}", short(row.decision));
    }

    _ = write!(
        out,
        "
# What to do with them:
#
# <path> k, keep       bring it along to the version in use, now and after updates
# <path> i, ignore     it does not matter, and goes away with the version it is in
# <path> u, undecided  forget what was decided, so that you are told about it
#
# Extra files did not come with {name}. They are often something that it has
# saved, or that you have put there.
#
# A path is relative to the directory of the package. One of a directory is about
# everything in it, including what is not there yet, and the closest one is what
# counts. You can add lines of your own, with patterns such as:
#
#   saves/*.dat k
#   saves/cache i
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

fn strip_comment(text: &str) -> &str {
    text.match_indices('#')
        .map(|(at, _)| text.split_at(at).0)
        .find(|before| before.is_empty() || before.ends_with(char::is_whitespace))
        .unwrap_or(text)
}

fn parse_line(name: &str, line: &str) -> Result<(String, Option<Decision>)> {
    let (path, word, trailing) = if line.starts_with('"') {
        let mut parts = serde_json::Deserializer::from_str(line).into_iter::<String>();

        let path = parts
            .next()
            .and_then(Result::ok)
            .context(Message::BadQuotes)?;

        let after = line.get(parts.byte_offset()..).unwrap_or_default();

        if !after.is_empty() && !after.starts_with(char::is_whitespace) && !after.starts_with('#') {
            fail!(Message::AfterPath);
        }

        let after = strip_comment(after).trim();

        let (word, trailing) = after.split_once(char::is_whitespace).unwrap_or((after, ""));

        (path, word, trailing)
    } else {
        let before = strip_comment(line).trim_end();

        let Some((path, word)) = before.rsplit_once(char::is_whitespace) else {
            fail!(Message::NoDecisionAfter {
                path: before.to_owned(),
            });
        };

        (path.trim_end().to_owned(), word, "")
    };

    if word.is_empty() {
        fail!(Message::NoDecisionAfter { path });
    }

    let decision = match word {
        "k" | "keep" => Some(Decision::Keep),
        "i" | "ignore" => Some(Decision::Ignore),
        "u" | "undecided" => None,
        _ => fail!(Message::NotDecision {
            text: word.to_owned()
        }),
    };

    if !trailing.is_empty() {
        fail!(Message::AfterDecision {
            word: word.to_owned(),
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

    fn row(path: &str, decision: Option<super::Decision>) -> Row {
        Row {
            path: path.to_owned(),
            decision,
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
            "a ",
            "a\\b",
            "a\nkeep b",
            "å/[x]*",
            "a#b",
        ];

        for decision in [None, Some(Keep), Some(Ignore)] {
            let rows = odd.map(|path| row(path, decision));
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
        let text = write(
            "tool",
            &[
                row("logs/", None),
                row("logs/0", None),
                row("my saves", Some(Keep)),
            ],
            false,
        );

        let lines = text.lines().skip(3).collect::<Vec<_>>();
        assert_eq!(lines[1], "logs/ u");
        assert_eq!(lines[2], "logs/0 u");
        assert_eq!(lines[4], "my saves k");
        assert!(text.lines().all(|line| line.len() <= 82), "{text}");
    }

    #[test]
    fn reads_what_is_changed() {
        let text =
            "a k\n./b/  i  # what\n\tc d\tu #\n*.log ignore\na k\n# e k\n\n\"f #\" keep # g\n";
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
                "\na kep",
                "line 2: a kep: expected keep, ignore or undecided",
            ),
            ("a", "there has to be keep, ignore or undecided after a"),
            (
                "a # comment",
                "there has to be keep, ignore or undecided after a",
            ),
            ("\"a\"", "there has to be keep, ignore or undecided after a"),
            (
                "\"a\" # comment",
                "there has to be keep, ignore or undecided after a",
            ),
            ("../a keep", "has to be a path inside of tool"),
            ("\"a keep", "wrong with the quotes"),
            ("\"a\"keep", "something after the path"),
            ("\"a\" keep b", "something after keep"),
            ("a keep\na/ ignore", "line 2: a/ ignore: a already is keep"),
        ] {
            let error = format!("{:#}", parse("tool", text).unwrap_err());
            assert!(error.contains(expected), "{error}");
        }
    }
}
