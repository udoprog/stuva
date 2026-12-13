//! Describing what is different to the user.

use std::collections::BTreeMap;
use std::path::Path;
use std::time::Duration;

use similar::{ChangeTag, TextDiff};

use super::{Edits, FileEdit, Removed, Setting};
use crate::expose::{Content, any_size};
use crate::strategy::LinkKind;
use crate::ui::{Line, Tone, bytes};

/// How many files in the same directory are listed, rather than counted.
const LISTED: usize = 8;
/// How many lines there are around what is different.
const CONTEXT: usize = 3;
/// How many lines of a diff are shown.
const LINES: usize = 200;
/// The size of the largest file to look for differences in.
const LARGEST: usize = 1024 * 1024;
/// How long to look for the smallest difference.
const TIMEOUT: Duration = Duration::from_millis(500);

impl Edits {
    /// Describe what is different, with what is in the files that are changed.
    pub fn describe(&self) -> Vec<Line> {
        let mut out = Vec::new();

        for Setting {
            what,
            before,
            after,
        } in &self.settings
        {
            put(
                &mut out,
                Tone::Detail,
                format!("{what}: {before} -> {after}"),
            );
        }

        // These only differ in what size they are.
        let is_sized = |file: &&FileEdit| any_size(file.kind, &file.path).is_some();
        let files = || self.files.iter().filter(move |file| !is_sized(file));

        let changed = files().filter(|file| file.before.is_some() && file.after.is_some());
        let only = |tone, is: fn(&FileEdit) -> bool| (tone, files().filter(move |f| is(f)));

        for file in changed {
            change(&mut out, file);
        }

        for (tone, files) in [
            only(Tone::Created, |file| file.before.is_none()),
            only(Tone::Removed, |file| file.after.is_none()),
        ] {
            let files = files.map(|file| (file.path.as_path(), noun(file.kind)));
            list(&mut out, tone, files);
        }

        sizes(&mut out, &self.files);

        let removed = self.removed.iter().map(|removed| match removed {
            Removed::File(path) => (path.as_path(), "file"),
            Removed::Icon(path) => (path.as_path(), "icon"),
            Removed::Directory(path) => (path.as_path(), "directory"),
        });

        list(&mut out, Tone::Removed, removed);
        out
    }
}

fn put(out: &mut Vec<Line>, tone: Tone, text: impl Into<String>) {
    out.push(Line {
        tone,
        origin: None,
        text: text.into(),
    });
}

/// What something is called, going by what is or was there.
fn noun(kind: LinkKind) -> &'static str {
    match kind {
        LinkKind::Symlink => "link",
        LinkKind::Wrapper | LinkKind::WineWrapper | LinkKind::Wine => "script",
        LinkKind::Desktop | LinkKind::Launcher => "desktop entry",
        LinkKind::Icon => "icon",
    }
}

/// List icons with how many sizes there are of each.
fn sizes(out: &mut Vec<Line>, files: &[FileEdit]) {
    let mut counts = BTreeMap::<_, [usize; 3]>::new();

    for file in files {
        if let Some(path) = any_size(file.kind, &file.path) {
            let [changed, created, removed] = counts.entry(path).or_default();

            *match (&file.before, &file.after) {
                (Some(_), Some(_)) => changed,
                (None, _) => created,
                (_, None) => removed,
            } += 1;
        }
    }

    for (path, counts) in counts {
        for (tone, count) in [Tone::Changed, Tone::Created, Tone::Removed]
            .into_iter()
            .zip(counts)
            .filter(|(_, count)| *count > 0)
        {
            let s = if count == 1 { "" } else { "s" };
            put(
                out,
                tone,
                format!("icon {} in {count} size{s}", path.display()),
            );
        }
    }
}

/// List files, or how many there are in directories with many of them.
fn list<'a>(
    out: &mut Vec<Line>,
    tone: Tone,
    files: impl Iterator<Item = (&'a Path, &'static str)>,
) {
    let mut groups = BTreeMap::<(Option<&Path>, &str), Vec<&Path>>::new();

    for (path, noun) in files {
        groups.entry((path.parent(), noun)).or_default().push(path);
    }

    for ((parent, noun), files) in groups {
        if let Some(parent) = parent
            && files.len() > LISTED
        {
            let text = format!("{} {noun}s in {}", files.len(), parent.display());
            put(out, tone, text);
            continue;
        }

        for file in files {
            put(out, tone, format!("{noun} {}", file.display()));
        }
    }
}

/// Describe a file that is replaced by another one.
fn change(out: &mut Vec<Line>, file: &FileEdit) {
    let (Some(before), Some(after)) = (&file.before, &file.after) else {
        return;
    };

    let what = format!("{} {}", noun(file.kind), file.path.display());

    let (
        Content::File {
            data: old,
            executable: was,
        },
        Content::File {
            data: new,
            executable: is,
        },
    ) = (before, after)
    else {
        put(out, Tone::Changed, what);
        put(out, Tone::Delete, summary(before));
        put(out, Tone::Insert, summary(after));
        return;
    };

    let mode = match (was, is) {
        (false, true) => ", which can be run now",
        (true, false) => ", which can't be run any more",
        _ => "",
    };

    if old == new {
        put(out, Tone::Changed, format!("{what}{mode}"));
        return;
    }

    let texts = match file.kind {
        LinkKind::Icon => None,
        _ => text(old).zip(text(new)),
    };

    match texts {
        Some((old, new)) => {
            put(out, Tone::Changed, format!("{what}{mode}"));
            diff(out, old, new);
        }
        None => {
            let (old, new) = (size(old), size(new));
            put(out, Tone::Changed, format!("{what} ({old} -> {new}){mode}"));
        }
    }
}

/// Describe what there is without showing what is in it.
fn summary(content: &Content) -> String {
    match content {
        Content::Symlink(target) => target.display().to_string(),
        Content::File { data, .. } => format!("a file of {}", size(data)),
    }
}

fn size(data: &[u8]) -> String {
    bytes(data.len() as u64)
}

/// What is in a file if it is something to read.
fn text(data: &[u8]) -> Option<&str> {
    if data.len() > LARGEST || data.contains(&0) {
        return None;
    }

    str::from_utf8(data).ok()
}

fn diff(out: &mut Vec<Line>, old: &str, new: &str) {
    let diff = TextDiff::configure().timeout(TIMEOUT).diff_lines(old, new);

    let mut lines = Vec::new();

    for hunk in diff.unified_diff().context_radius(CONTEXT).iter_hunks() {
        put(&mut lines, Tone::Hunk, hunk.header().to_string());

        for change in hunk.iter_changes() {
            let tone = match change.tag() {
                ChangeTag::Equal => Tone::Context,
                ChangeTag::Insert => Tone::Insert,
                ChangeTag::Delete => Tone::Delete,
            };

            let line = change.value();
            put(&mut lines, tone, line.strip_suffix('\n').unwrap_or(line));

            if change.missing_newline() {
                put(&mut lines, Tone::Context, "\\ No newline at end of file");
            }
        }
    }

    let more = lines.len().saturating_sub(LINES);
    out.extend(lines.into_iter().take(LINES));

    if more > 0 {
        put(out, Tone::Hunk, format!("… and {more} more lines"));
    }
}
