//! Asking what to do with files one at a time.

use std::collections::VecDeque;
use std::io;

use super::Decision;
use super::listing::Row;
use crate::ui::sanitize;

/// How many of the files that are in a directory to name.
const FILES: usize = 10;

/// Ask about each of `rows` with `ask`, which is given what to write and reads a
/// line. That is `None` once there is nothing more to read, which is the same as
/// stopping there. Returns what was decided.
pub fn ask(
    rows: Vec<Row>,
    color: bool,
    ask: &mut dyn FnMut(&str) -> io::Result<Option<String>>,
) -> io::Result<Vec<(String, Option<Decision>)>> {
    let mut left = VecDeque::from(rows);
    let mut out = Vec::new();
    let mut at = 1;

    while let Some(row) = left.pop_front() {
        let total = left.len() + at;
        let question = question(&row, color);
        let mut text = format!("{}{question}", describe(&row, at, total, color));

        loop {
            let Some(answer) = ask(&text)? else {
                return Ok(out);
            };

            match answer.to_ascii_lowercase().as_str() {
                "k" | "keep" => out.push((row.path, Some(Decision::Keep))),
                "i" | "ignore" => out.push((row.path, Some(Decision::Ignore))),
                "e" | "each" if !row.files.is_empty() => {
                    for file in row.files.into_iter().rev() {
                        left.push_front(Row {
                            path: file,
                            decision: None,
                            note: String::from("extra"),
                            files: Vec::new(),
                        });
                    }

                    // This was not one of them after all.
                    break;
                }
                "s" | "skip" | "" => {}
                "q" | "quit" => return Ok(out),
                _ => {
                    text = format!("{}{question}", help(&row));
                    continue;
                }
            }

            at += 1;
            break;
        }
    }

    Ok(out)
}

fn describe(row: &Row, at: usize, total: usize, color: bool) -> String {
    let path = sanitize(&row.path);
    let note = sanitize(&row.note);

    let mut out = match color {
        true => {
            format!("\x1b[2m({at}/{total})\x1b[0m \x1b[1;33m{path}\x1b[0m \x1b[2m{note}\x1b[0m\n")
        }
        false => format!("({at}/{total}) {path}: {note}\n"),
    };

    for file in row.files.iter().take(FILES) {
        out.push_str(&format!("  {}\n", sanitize(file)));
    }

    if let Some(more @ 1..) = row.files.len().checked_sub(FILES) {
        out.push_str(&format!("  and {more} more\n"));
    }

    out
}

fn question(row: &Row, color: bool) -> String {
    let path = sanitize(&row.path);

    let keys = match row.files.is_empty() {
        true => "k/i/s/q/?",
        false => "k/i/e/s/q/?",
    };

    match color {
        true => format!("\x1b[1mKeep or ignore {path}?\x1b[0m \x1b[2m[{keys}]\x1b[0m "),
        false => format!("Keep or ignore {path}? [{keys}] "),
    }
}

fn help(row: &Row) -> String {
    let mut out = String::from(
        "  k  keep it, which brings it along to the version in use, now and after updates\n  \
           i  ignore it, so that it goes away with the version that it is in\n",
    );

    if !row.files.is_empty() {
        out.push_str("  e  ask about each of the files in it instead\n");
    }

    out.push_str(
        "  s  skip it, as does pressing enter, so that it stays undecided\n  \
           q  stop here, and do what you have chosen so far\n  \
           ?  show this\n\
         Nothing is changed until the end, so press ctrl-c to not change anything.\n",
    );

    out
}

#[cfg(test)]
mod tests {
    use super::Decision::{Ignore, Keep};
    use super::{Row, ask};

    fn rows() -> Vec<Row> {
        [("logs/", &["logs/a", "logs/b"][..]), ("x", &[]), ("y", &[])]
            .into_iter()
            .map(|(path, files)| Row {
                path: path.to_owned(),
                decision: None,
                note: String::from("extra"),
                files: files.iter().map(|&file| file.to_owned()).collect(),
            })
            .collect()
    }

    /// What is decided with some answers, and everything that was written.
    fn decide(answers: &str) -> (Vec<(String, Option<super::Decision>)>, String) {
        let mut answers = answers.split_whitespace();
        let mut seen = String::new();

        let decided = ask(rows(), false, &mut |text| {
            seen.push_str(text);
            seen.push('\n');
            Ok(answers.next().map(|answer| answer.replace('-', "")))
        });

        (decided.unwrap(), seen)
    }

    #[test]
    fn asks_about_each() {
        let path = |path: &str, decision| (path.to_owned(), Some(decision));

        for (answers, expected) in [
            (
                "k i K",
                vec![path("logs/", Keep), path("x", Ignore), path("y", Keep)],
            ),
            ("- s ignore", vec![path("y", Ignore)]),
            (
                "e k i s q",
                vec![path("logs/a", Keep), path("logs/b", Ignore)],
            ),
            ("k q", vec![path("logs/", Keep)]),
            ("i", vec![path("logs/", Ignore)]),
            ("", vec![]),
            // There is nothing in this one.
            ("s e k", vec![path("x", Keep)]),
        ] {
            assert_eq!(decide(answers).0, expected, "{answers}");
        }
    }

    #[test]
    fn tells_what_it_is_about() {
        let (_, seen) = decide("? e s s s i");

        let expected = "(1/3) logs/: extra\n  logs/a\n  logs/b\nKeep or ignore logs/? [k/i/e/s/q/?] \n  k  keep it";
        assert!(seen.starts_with(expected), "{seen}");

        for expected in [
            "\n  i  ignore it",
            "\n  e  ask about each",
            "\n(1/4) logs/a: extra\nKeep or ignore logs/a? [k/i/s/q/?] \n",
            "\n(4/4) y: extra\n",
        ] {
            assert!(seen.contains(expected), "{expected}: {seen}");
        }
    }
}
