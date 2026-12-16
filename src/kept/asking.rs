//! Asking what to do with files one at a time.

use std::collections::VecDeque;

use super::Decision;

/// Something to ask the user about.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    /// The path or pattern.
    pub path: String,
    /// What there is to tell about it.
    pub note: String,
    /// The files that it is about, unless that is clear from the path.
    pub files: Vec<String>,
}

/// How many of the files that are in a directory to name.
const FILES: usize = 10;

/// Ask about each of `rows` with `ask`, which is given the question and returns
/// the answer, with what the question is about told with `tell` first. Returns
/// what was decided.
pub fn ask<E>(
    rows: Vec<Row>,
    tell: &mut dyn FnMut(String),
    ask: &mut dyn FnMut(&str) -> Result<String, E>,
) -> Result<Vec<(String, Option<Decision>)>, E> {
    let mut left = VecDeque::from(rows);
    let mut out = Vec::new();
    let mut at = 1;

    while let Some(row) = left.pop_front() {
        let total = left.len() + at;
        let question = question(&row);
        tell(describe(&row, at, total));

        loop {
            let answer = ask(&question)?;

            match answer.to_ascii_lowercase().as_str() {
                "k" | "keep" => out.push((row.path, Some(Decision::Keep))),
                "i" | "ignore" => out.push((row.path, Some(Decision::Ignore))),
                "e" | "each" if !row.files.is_empty() => {
                    for file in row.files.into_iter().rev() {
                        left.push_front(Row {
                            path: file,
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
                    tell(help(&row));
                    continue;
                }
            }

            at += 1;
            break;
        }
    }

    Ok(out)
}

fn describe(row: &Row, at: usize, total: usize) -> String {
    let mut out = format!("({at}/{total}) {}: {}", row.path, row.note);

    for file in row.files.iter().take(FILES) {
        out.push_str(&format!("\n  {file}"));
    }

    if let Some(more @ 1..) = row.files.len().checked_sub(FILES) {
        out.push_str(&format!("\n  and {more} more"));
    }

    out
}

fn question(row: &Row) -> String {
    let answers = match row.files.is_empty() {
        true => "k/i/s/q/?",
        false => "k/i/e/s/q/?",
    };

    format!("keep or ignore {}? ({answers})", row.path)
}

fn help(row: &Row) -> String {
    let mut out = String::from(
        "k  keep it, which brings it along to the version in use, now and after updates\n\
         i  ignore it, so that it goes away with the version that it is in\n",
    );

    if !row.files.is_empty() {
        out.push_str("e  ask about each of the files in it instead\n");
    }

    out.push_str(
        "s  skip it, as does pressing enter, so that it stays undecided\n\
         q  stop here, and do what you have chosen so far\n\
         ?  show this\n\
         Nothing is changed until the end, so press ctrl-c to not change anything.",
    );

    out
}

#[cfg(test)]
mod tests {
    use super::Decision::{Ignore, Keep};
    use std::convert::Infallible;

    use super::{Row, ask};

    fn rows() -> Vec<Row> {
        [("logs/", &["logs/a", "logs/b"][..]), ("x", &[]), ("y", &[])]
            .into_iter()
            .map(|(path, files)| Row {
                path: path.to_owned(),
                note: String::from("extra"),
                files: files.iter().map(|&file| file.to_owned()).collect(),
            })
            .collect()
    }

    /// What is decided with some answers, and everything that was told and
    /// asked. Once the answers run out, it is stopped.
    fn decide(answers: &str) -> (Vec<(String, Option<super::Decision>)>, String) {
        let mut answers = answers.split_whitespace();
        let mut seen = String::new();
        let seen_ = &mut seen;
        let mut told = Vec::new();

        let decided = ask::<Infallible>(rows(), &mut |text| told.push(text), &mut |_| {
            Ok(answers.next().unwrap_or("q").replace('-', ""))
        });

        for text in told {
            seen_.push_str(&text);
            seen_.push('\n');
        }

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

        let expected = "(1/3) logs/: extra\n  logs/a\n  logs/b\nk  keep it";
        assert!(seen.starts_with(expected), "{seen}");

        for expected in [
            "\ni  ignore it",
            "\ne  ask about each",
            "\n(1/4) logs/a: extra\n(2/4) logs/b",
            "\n(4/4) y: extra\n",
        ] {
            assert!(seen.contains(expected), "{expected}: {seen}");
        }
    }
}
