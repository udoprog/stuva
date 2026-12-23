//! Comparing versions of projects which do not agree on how to write them.

use core::cmp::Ordering;

/// Words marking a version as coming before the release it is named after.
const PRERELEASE: &[&str] = &[
    "alpha",
    "beta",
    "canary",
    "dev",
    "insiders",
    "milestone",
    "next",
    "nightly",
    "pre",
    "preview",
    "rc",
    "snapshot",
];

/// Test if a word such as `rc1` or `beta` marks a pre-release.
pub fn is_prerelease_word(word: &str) -> bool {
    let word = word.to_ascii_lowercase();
    let word = word.trim_end_matches(|c: char| c.is_ascii_digit() || c == '.');
    PRERELEASE.contains(&word)
}

/// Test if a word marks a numbered pre-release, such as `rc.1`, or `rc` with
/// `1` coming after it. Without a number it might just as well be a variant,
/// such as the `dev` in `1.0-linux-dev`.
pub fn is_numbered_prerelease(word: &str, next: Option<&str>) -> bool {
    let digits = |text: &str| !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit());

    is_prerelease_word(word)
        && (word.ends_with(|c: char| c.is_ascii_digit()) || next.is_some_and(digits))
}

/// Test if a version is a pre-release.
pub fn is_prerelease(version: &str) -> bool {
    Key::parse(version).is_some_and(|key| key.stage == Stage::Pre)
}

/// Compare two versions, or `None` if either has no number to go by, such as
/// `nightly`.
///
/// This deals with semantic versions, dates and anything else made up of
/// numbers, optionally followed by a pre-release or a suffix: `1.1.1 <
/// 1.1.1w`, `2.0-rc.2 < 2.0` and `2026-11-28 < 2026-11-28-1`. The variant in
/// `2.0-linux-rc.2` makes no difference.
pub fn compare(a: &str, b: &str) -> Option<Ordering> {
    Some(Key::parse(a)?.cmp(&Key::parse(b)?))
}

#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Stage {
    Pre,
    Release,
    Suffix,
}

#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Part<'a> {
    Word(&'a str),
    Number(u64),
}

#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Key<'a> {
    numbers: Vec<u64>,
    stage: Stage,
    rest: Vec<Part<'a>>,
}

impl<'a> Key<'a> {
    fn parse(version: &'a str) -> Option<Self> {
        let mut rest = version.strip_prefix(['v', 'V']).unwrap_or(version);
        let mut numbers = Vec::new();

        loop {
            let (digits, after) = split_digits(rest);
            let Ok(number) = digits.parse() else {
                break;
            };

            numbers.push(number);
            rest = after;

            // Only move past a separator if there is another number there.
            match after.strip_prefix(['.', '-', '_']) {
                Some(next) if next.starts_with(|c: char| c.is_ascii_digit()) => rest = next,
                _ => break,
            }
        }

        if numbers.is_empty() {
            return None;
        }

        while numbers.len() > 1 && numbers.last() == Some(&0) {
            numbers.pop();
        }

        // Build metadata does not affect precedence.
        let rest = rest.split_once('+').map_or(rest, |(rest, _)| rest);
        let rest = without_variant(rest);

        // `1.0a1` and `1.0b2` in Python, while `1.1.1b` is a later release.
        let is_short = rest
            .strip_prefix(['a', 'b'])
            .is_some_and(|rest| rest.starts_with(|c: char| c.is_ascii_digit()));

        let rest = rest.trim_start_matches(['.', '-', '_']);

        let word = rest
            .split(|c: char| !c.is_ascii_alphabetic())
            .next()
            .unwrap_or_default();

        let stage = if rest.is_empty() {
            Stage::Release
        } else if is_short || is_prerelease_word(word) {
            Stage::Pre
        } else {
            Stage::Suffix
        };

        Some(Self {
            numbers,
            stage,
            rest: parts(rest),
        })
    }
}

/// Remove a word between a version and its pre-release, like in `-linux-rc.1`.
fn without_variant(rest: &str) -> &str {
    let separators = ['-', '_'];

    let pre = rest
        .strip_prefix(separators)
        .and_then(|rest| rest.split_once(separators))
        .filter(|(variant, _)| !is_prerelease_word(variant))
        .map(|(_, pre)| pre)
        .filter(|pre| {
            let mut words = pre.split(separators);
            words
                .next()
                .is_some_and(|word| is_numbered_prerelease(word, words.next()))
        });

    pre.unwrap_or(rest)
}

fn split_digits(s: &str) -> (&str, &str) {
    let at = s.find(|c: char| !c.is_ascii_digit()).unwrap_or(s.len());
    s.split_at_checked(at).unwrap_or((s, ""))
}

fn parts(mut s: &str) -> Vec<Part<'_>> {
    let mut out = Vec::new();

    while !s.is_empty() {
        let (digits, rest) = split_digits(s);

        if !digits.is_empty() {
            out.push(digits.parse().map_or(Part::Word(digits), Part::Number));
            s = rest;
            continue;
        }

        let at = s
            .find(|c: char| c.is_ascii_digit() || ['.', '-', '_'].contains(&c))
            .unwrap_or(s.len());

        match s.split_at_checked(at) {
            Some(("", rest)) => s = rest.trim_start_matches(['.', '-', '_']),
            Some((word, rest)) => {
                out.push(Part::Word(word));
                s = rest;
            }
            None => break,
        }
    }

    out
}

#[cfg(test)]
mod tests {
    use core::cmp::Ordering;

    use super::{compare, is_prerelease};

    #[test]
    fn ordering() {
        for (a, b) in [
            ("1.2.3", "1.2.4"),
            ("1.9.0", "1.10.0"),
            ("v1.9", "1.10"),
            ("2.0.0-rc.1", "2.0.0-rc.2"),
            ("2.0.0-rc.9", "2.0.0-rc.10"),
            ("2.0.0-beta1", "2.0.0-rc1"),
            ("2.0.0-rc.2", "2.0.0"),
            ("2.0.0", "2.0.1-rc.1"),
            ("1.1.1", "1.1.1w"),
            ("1.1.1v", "1.1.1w"),
            ("1.2.3", "1.2.3-1"),
            ("2026-05-04", "2026-11-28"),
            ("2026-11-28", "2026-11-28-1"),
            ("25.01", "25.07.1"),
            ("1.3.1-linux-rc.3", "1.3.1-linux-rc.4"),
            ("1.3.1-linux-rc.4", "1.3.1-linux-rc.10"),
            ("1.3.1-linux-rc.4", "1.3.1"),
            ("1.3.1-linux-rc-4", "1.3.1"),
            ("1.3.1-linux-rc.4", "1.3.1-rc.5"),
            ("1.3.0", "1.3.1-linux-rc.1"),
            ("3.0.0a1", "3.0.0b1"),
            ("3.0.0b1", "3.0.0b2"),
            ("3.0.0b2", "3.0.0rc1"),
            ("3.0.0b1", "3.0.0"),
            ("1.0.0", "1.0.0-hotfix.1"),
            ("1.0.0-build.9", "1.0.0-build.10"),
            ("1.0.0-next.3", "1.0.0"),
        ] {
            assert_eq!(compare(a, b), Some(Ordering::Less), "{a} < {b}");
            assert_eq!(compare(b, a), Some(Ordering::Greater), "{b} > {a}");
        }

        for (a, b) in [
            ("1.0", "1.0.0"),
            ("v1.2.3", "1.2.3"),
            ("1.0+a", "1.0+b"),
            ("1.0-linux-rc.1", "1.0-amd-rc.1"),
        ] {
            assert_eq!(compare(a, b), Some(Ordering::Equal), "{a} = {b}");
        }

        assert_eq!(compare("nightly", "1.0"), None);
    }

    #[test]
    fn prereleases() {
        for v in [
            "1.0-rc1",
            "1.0.0-beta.2",
            "1.0rc2",
            "1.0b2",
            "1.0.0-dev",
            "1.0-linux-rc.1",
            "1.0-linux-rc-1",
        ] {
            assert!(is_prerelease(v), "{v}");
        }

        for v in [
            "1.0",
            "1.0.0-1",
            "1.1.1w",
            "nightly",
            "1.0.0+dev",
            "1.0-linux-dev",
        ] {
            assert!(!is_prerelease(v), "{v}");
        }
    }
}
