//! What the user has changed in a recipe that is built in.
//!
//! This is a unified diff with every line of the recipe in it, and not only
//! those around what is different. That makes it possible to tell what it was
//! made from, so that it can be merged with what is built in by then.

use anyhow::{Context, Result, bail};
use similar::{ConflictStyle, TextDiff, TextMerge};

/// What is first on a line where there is a conflict.
const MARKER: &str = "<<<<<<< ";

/// What came out of bringing changes along to what is built in now.
#[derive(Debug, PartialEq, Eq)]
pub enum Merged {
    Clean(String),
    /// With markers around what is in conflict.
    Conflict(String),
}

/// Describe how `edited` is different from `base`. Every line in both has to
/// have an end.
pub fn create(name: &str, base: &str, edited: &str) -> String {
    let diff = TextDiff::from_lines(base, edited);
    let all = base.lines().count().saturating_add(edited.lines().count());

    diff.unified_diff()
        .context_radius(all)
        .header(&format!("built-in/{name}.toml"), &format!("{name}.toml"))
        .to_string()
}

/// What a patch was made from, and what that was changed to.
pub fn sides(patch: &str) -> Result<(String, String)> {
    let mut lines = patch
        .lines()
        .skip_while(|line| line.starts_with("--- ") || line.starts_with("+++ "));

    let header = lines.next().context("there is nothing in the patch")?;

    let [old, new] = counts(header)
        .with_context(|| format!("expected all lines from the first one, but got {header:?}"))?;

    let (mut base, mut edited) = (String::new(), String::new());

    for line in lines {
        let (sides, text) = if let Some(text) = line.strip_prefix('-') {
            (&mut [&mut base][..], text)
        } else if let Some(text) = line.strip_prefix('+') {
            (&mut [&mut edited][..], text)
        } else if let Some(text) = line.strip_prefix(' ') {
            (&mut [&mut base, &mut edited][..], text)
        } else if line.is_empty() {
            // Some editors remove spaces at the end of lines.
            (&mut [&mut base, &mut edited][..], line)
        } else {
            bail!("{line:?} does not belong in the patch");
        };

        for side in sides {
            side.push_str(text);
            side.push('\n');
        }
    }

    if [base.lines().count(), edited.lines().count()] != [old, new] {
        bail!("there are lines missing from the patch, or too many of them");
    }

    Ok((base, edited))
}

/// The number of lines on each side of a hunk which has all of them, going by
/// its header like `@@ -1,4 +1,5 @@`.
fn counts(header: &str) -> Option<[usize; 2]> {
    let (old, new) = header
        .strip_prefix("@@ -")?
        .strip_suffix(" @@")?
        .split_once(" +")?;

    let count = |range: &str| {
        let (start, count) = range.split_once(',').unwrap_or((range, "1"));
        let count = count.parse::<usize>().ok()?;
        (start == "1" || count == 0).then_some(count)
    };

    Some([count(old)?, count(new)?])
}

/// Bring the changes from `base` to `edited` along to `built_in`.
pub fn merge(base: &str, edited: &str, built_in: &str) -> Merged {
    let mut merge = TextMerge::from_lines(base, edited, built_in);

    merge
        .conflict_style(ConflictStyle::Diff3)
        .labels("before", "yours", "built-in");

    let text = merge.to_string();

    // The user can have saved it without dealing with all of them.
    if merge.is_conflicted() || text.lines().any(|line| line.starts_with(MARKER)) {
        Merged::Conflict(text)
    } else {
        Merged::Clean(text)
    }
}
