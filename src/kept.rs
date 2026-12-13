//! What is added to or changed in the directory of an install once it has been
//! unpacked, such as by programs that write next to themselves.
//!
//! Each install has a directory of its own, so what is in one is not in the
//! next. It is decided for a package what to keep, which then is moved along to
//! whichever install is in use, and what to ignore, which goes away along with
//! the install that it is in. Anything else is undecided.
//!
//! There only is one copy of what is kept, and it is where the programs expect
//! it: an ordinary file in the one that is in use. It is not somewhere else with
//! symbolic links to it, since programs replace those with files as they save,
//! and what is not there yet can't be linked to without making it look broken.
//!
//! Nothing is ever without a name on the way. A file first gets another name in
//! the install that is switched to, and only loses the old one once the switch
//! has been recorded.

pub mod asking;
pub mod listing;

use std::collections::{BTreeMap, HashMap, HashSet};
use std::io;
use std::path::{Path, PathBuf};

use because::Context;
use glob::{MatchOptions, Pattern};
use relative_path::{RelativePath, RelativePathBuf};

use crate::db::FileRow;
use crate::entry::File;
use crate::error::{Error, Message, Result, fail};
use crate::expose::argument;
use crate::fs::{Filesystem, Kind};
use crate::tree::confine;
use crate::unpack::{self, Change};

/// Added to the name of what came with an install, while there is something
/// kept in place of it.
const DEFAULT: &str = ".stuva-default";

/// Added to the name of what there turned out to be two of.
pub const OTHER: &str = ".stuva-other";

/// Programs for Windows do not care about case, and neither do those who tell
/// what they write.
const OPTIONS: MatchOptions = MatchOptions {
    case_sensitive: false,
    require_literal_separator: true,
    require_literal_leading_dot: false,
};

/// What has been decided about something.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    Keep,
    Ignore,
}

impl Decision {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Keep => "kept",
            Self::Ignore => "ignored",
        }
    }
}

/// What has been decided for a package. Each of these is a path or a pattern,
/// which is about everything inside of it if that is a directory.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Rules {
    /// What the user keeps.
    pub keep: Vec<String>,
    /// What the user ignores.
    pub ignore: Vec<String>,
}

impl Rules {
    pub fn decide(&self, path: &str) -> Option<Decision> {
        let keep = closest(&self.keep, path);
        let ignore = closest(&self.ignore, path);

        // Keeping it is what does no harm if there is nothing to tell which one
        // goes first.
        match (keep, ignore) {
            (None, None) => None,
            (keep, ignore) if keep >= ignore => Some(Decision::Keep),
            _ => Some(Decision::Ignore),
        }
    }

    /// Whether there is anything that is kept.
    pub fn keeps(&self) -> bool {
        !self.keep.is_empty()
    }
}

/// Whether any of `rules`, which are paths or patterns, is about `path`.
pub fn covers(rules: &[String], path: &str) -> bool {
    closest(rules, path).is_some()
}

/// How specific the closest match for a path is: the number of directories deep
/// that it is, and then whether it is an exact one.
pub type Closeness = (usize, bool);

/// Something to compare paths with, which is a path or a pattern. It is about
/// everything inside of what it matches.
pub struct Matcher {
    exact: String,
    pattern: Option<Pattern>,
}

impl Matcher {
    pub fn new(rule: &str) -> Self {
        Self {
            exact: rule.to_lowercase(),
            pattern: Pattern::new(rule).ok(),
        }
    }

    /// How closely it matches a path, or `None` if it does not.
    pub fn closeness(&self, path: &str) -> Option<Closeness> {
        let ends = path.match_indices('/').map(|(at, _)| at);

        ends.chain([path.len()])
            .filter_map(|end| path.get(..end))
            .enumerate()
            .filter_map(|(depth, part)| {
                let exact = self.exact == part.to_lowercase();

                let matches = exact
                    || self
                        .pattern
                        .as_ref()
                        .is_some_and(|pattern| pattern.matches_with(part, OPTIONS));

                matches.then_some((depth, exact))
            })
            .max()
    }
}

fn closest(rules: &[String], path: &str) -> Option<Closeness> {
    rules
        .iter()
        .filter_map(|rule| Matcher::new(rule).closeness(path))
        .max()
}

/// Something which is not the way it was unpacked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Difference {
    pub path: String,
    pub change: Change,
    /// `None` if nothing has been decided about it.
    pub decision: Option<Decision>,
}

impl Difference {
    /// Whether this is something that there might be no other copy of.
    pub fn is_precious(&self) -> bool {
        self.change != Change::Missing && self.decision != Some(Decision::Ignore)
    }

    /// Whether it is moved along to another install.
    pub fn is_kept(&self) -> bool {
        self.change != Change::Missing && self.decision == Some(Decision::Keep)
    }

    /// Whether it would be left behind without anybody having said so.
    pub fn is_undecided(&self) -> bool {
        self.change != Change::Missing && self.decision.is_none()
    }
}

/// Sort out what is not the way it was unpacked by what has been decided about
/// it. `dirs` are where it can be, the first of which goes before the others.
pub fn decided(
    fs: &dyn Filesystem,
    dirs: &[&Path],
    changes: Vec<(String, Change)>,
    rows: &[FileRow],
    rules: &Rules,
    active: bool,
) -> Result<Vec<Difference>> {
    let rows = rows
        .iter()
        .map(|row| (row.path.as_str(), row))
        .collect::<HashMap<_, _>>();

    let mut out = Vec::new();

    for (path, change) in changes {
        let decision = rules.decide(&path);

        match change {
            // It has been moved along to the install in use.
            Change::Missing if !active && decision == Some(Decision::Keep) => continue,
            // Only has another name for now.
            Change::Added
                if let Some(row) = path.strip_suffix(DEFAULT).and_then(|path| rows.get(path))
                    && is_default(fs, dirs, &path, row)? =>
            {
                continue;
            }
            _ => {}
        }

        out.push(Difference {
            path,
            change,
            decision,
        });
    }

    Ok(out)
}

fn is_default(fs: &dyn Filesystem, dirs: &[&Path], path: &str, row: &FileRow) -> Result<bool> {
    for dir in dirs {
        let path = at(dir, path);

        if find(fs, &path)?.is_some() {
            return unpack::is_unpacked(fs, &path, row);
        }
    }

    Ok(false)
}

/// A few paths, as either a directory which all of them are in or a file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Group {
    path: String,
    /// The number of files if it is a directory.
    files: Option<usize>,
}

impl Group {
    pub fn path(&self) -> &str {
        &self.path
    }

    /// The number of files if it is a directory.
    pub fn files(&self) -> Option<usize> {
        self.files
    }

    /// Describe the group to the user, which still has to be made safe to
    /// print.
    pub fn describe(&self) -> String {
        match self.files {
            Some(1) => format!("{}/ (1 file)", self.path),
            Some(files) => format!("{}/ ({files} files)", self.path),
            None => self.path.clone(),
        }
    }
}

/// Group paths by the directories that are not from the archive, or that have
/// many of them.
pub fn group<'a>(paths: impl IntoIterator<Item = &'a str>, rows: &[FileRow]) -> Vec<Group> {
    /// How many files in the same directory there are before it is told instead
    /// of them.
    const MANY: usize = 3;

    group_by(paths, rows, MANY)
}

/// Group paths only by the directories that are not from the archive, so that
/// what is decided about a group is not about anything which is.
pub fn group_added<'a>(paths: impl IntoIterator<Item = &'a str>, rows: &[FileRow]) -> Vec<Group> {
    group_by(paths, rows, usize::MAX)
}

fn group_by<'a>(
    paths: impl IntoIterator<Item = &'a str>,
    rows: &[FileRow],
    many: usize,
) -> Vec<Group> {
    let unpacked = rows
        .iter()
        .flat_map(|row| row.path.match_indices('/').map(move |(at, _)| (row, at)))
        .filter_map(|(row, at)| row.path.get(..at))
        .collect::<HashSet<_>>();

    let mut dirs = BTreeMap::<&str, usize>::new();
    let mut files = BTreeMap::<&str, Vec<&str>>::new();

    for path in paths {
        let added = path
            .match_indices('/')
            .filter_map(|(at, _)| path.get(..at))
            .find(|dir| !unpacked.contains(dir));

        match (added, path.rsplit_once('/')) {
            (Some(dir), _) => {
                let count = dirs.entry(dir).or_default();
                *count = count.saturating_add(1);
            }
            (None, Some((parent, _))) => files.entry(parent).or_default().push(path),
            (None, None) => files.entry("").or_default().push(path),
        }
    }

    let mut out = Vec::new();

    for (parent, paths) in files {
        if parent.is_empty() || paths.len() <= many {
            out.extend(paths.into_iter().map(|path| Group {
                path: path.to_owned(),
                files: None,
            }));
        } else {
            let count = dirs.entry(parent).or_default();
            *count = count.saturating_add(paths.len());
        }
    }

    out.extend(dirs.into_iter().map(|(path, files)| Group {
        path: path.to_owned(),
        files: Some(files),
    }));

    out.sort_by(|a, b| a.path.cmp(&b.path));
    out
}

/// Write groups as arguments on a command line, for something to copy.
pub fn arguments(groups: &[Group]) -> String {
    groups.iter().fold(String::new(), |mut out, group| {
        out.push(' ');
        out.push_str(&argument(&group.path));
        out
    })
}

/// The directory of an install, and what was unpacked to it.
#[derive(Clone, Copy)]
pub struct Place<'a> {
    pub dir: &'a Path,
    pub rows: &'a [FileRow],
}

/// What to do if there is something else in place of what is carried over,
/// which did not come with the install.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Conflict {
    /// Put it in place, and what was there next to it.
    Replace,
    /// Put it next to what is there.
    Beside,
    /// Leave it where it was.
    Leave,
}

enum Step {
    /// There is the same at `path` as at `from`.
    Created {
        from: PathBuf,
        path: PathBuf,
    },
    Renamed {
        from: PathBuf,
        to: PathBuf,
    },
}

/// What has been carried over from one install to another, where it still is.
pub struct Carried {
    from: PathBuf,
    to: PathBuf,
    /// What is in both places, by the paths in each of them.
    moved: Vec<(String, String)>,
    /// What can be put back by its name once nothing is in its way.
    defaults: Vec<FileRow>,
    /// How to undo it.
    steps: Vec<Step>,
    /// Something to tell the user about.
    pub notes: Vec<String>,
    /// What was left where it was, since there is something else in place of it.
    pub left: Vec<String>,
}

impl Carried {
    /// What was carried over, by where it was.
    pub fn paths(&self) -> impl Iterator<Item = &str> {
        self.moved.iter().map(|(path, _)| path.as_str())
    }

    /// Tell that the install it was carried over to is somewhere else by now.
    pub fn moved_to(self, to: PathBuf) -> Self {
        Self { to, ..self }
    }

    /// Undo all of it, which leaves what it came from as it was. Something that
    /// has been saved to in the meantime stays where it is.
    pub fn undo(self, fs: &dyn Filesystem) -> Result<()> {
        let mut result = Ok(());

        for step in self.steps.into_iter().rev() {
            let undone = match &step {
                Step::Created { from, path } => undo_created(fs, from, path),
                Step::Renamed { from, to } => undo_renamed(fs, from, to),
            };

            result = result.and(undone);
        }

        result
    }

    /// Remove it from where it was, now that there is no going back. Returns
    /// what went wrong, none of which loses anything.
    pub fn finish(self, fs: &dyn Filesystem) -> Vec<Error> {
        let mut errors = Vec::new();

        for (from, to) in &self.moved {
            let (from, to) = (at(&self.from, from), at(&self.to, to));

            let result = match unpack::is_same(fs, &from, &to) {
                Ok(true) => fs.remove_file(&from).with_context(|| removing(&from)),
                // Something has saved to it in the meantime.
                Ok(false) => Err(Error::from(Message::ChangedSinceMoved {
                    from: from.clone(),
                    to: to.clone(),
                })),
                Err(e) => Err(e).with_context(|| Message::Reading {
                    path: from.to_owned(),
                }),
            };

            errors.extend(result.err());
        }

        for row in &self.defaults {
            errors.extend(put_back(fs, &self.from, row).err());
        }

        errors
    }
}

fn undo_created(fs: &dyn Filesystem, from: &Path, path: &Path) -> Result<()> {
    if find(fs, path)?.is_none() {
        return Ok(());
    }

    let is_same = unpack::is_same(fs, from, path).with_context(|| Message::Comparing {
        path: path.to_owned(),
        other: from.to_owned(),
    })?;

    if !is_same {
        fail!(Message::ChangedSinceCarried {
            path: path.to_owned(),
            from: from.to_owned()
        });
    }

    fs.remove_file(path).with_context(|| removing(path))
}

fn undo_renamed(fs: &dyn Filesystem, from: &Path, to: &Path) -> Result<()> {
    if find(fs, from)?.is_some() {
        fail!(Message::StillThere {
            path: to.to_owned(),
            other: from.to_owned()
        });
    }

    fs.rename(to, from).with_context(|| Message::MovingBack {
        path: to.to_owned(),
    })
}

fn removing(path: &Path) -> Message {
    Message::Removing {
        path: path.to_owned(),
    }
}

/// Give what came with an install its name back, unless there is something else
/// by it.
fn put_back(fs: &dyn Filesystem, dir: &Path, row: &FileRow) -> Result<()> {
    let path = at(dir, &row.path);
    let default = at(dir, &format!("{}{DEFAULT}", row.path));

    if find(fs, &path)?.is_none() && unpack::is_unpacked(fs, &default, row)? {
        fs.rename(&default, &path)
            .with_context(|| Message::MovingBack {
                path: default.to_owned(),
            })?;
    }

    Ok(())
}

/// Give `paths` a name in another install as well. That there are two of them
/// lasts until [`Carried::finish`]. If this fails nothing has been done.
pub fn carry(
    fs: &dyn Filesystem,
    paths: &[&str],
    from: Place<'_>,
    to: Place<'_>,
    conflict: Conflict,
) -> Result<Carried> {
    let mut carried = Carried {
        from: from.dir.to_owned(),
        to: to.dir.to_owned(),
        moved: Vec::new(),
        defaults: Vec::new(),
        steps: Vec::new(),
        notes: Vec::new(),
        left: Vec::new(),
    };

    let index = |rows: &[FileRow]| {
        rows.iter()
            .map(|row| (row.path.clone(), row.clone()))
            .collect::<HashMap<_, _>>()
    };

    let (from_rows, to_rows) = (index(from.rows), index(to.rows));

    let result = paths.iter().try_for_each(|path| {
        let rows = (from_rows.get(*path), to_rows.get(*path));

        carry_one(fs, path, rows, conflict, &mut carried).with_context(|| Message::Keeping {
            path: String::from(*path),
        })
    });

    if let Err(e) = result {
        if let Err(undo) = carried.undo(fs) {
            tracing::warn!(
                "could not undo what was carried over: {:#}",
                anyhow::Error::from(undo)
            );
        }

        return Err(e);
    }

    Ok(carried)
}

fn carry_one(
    fs: &dyn Filesystem,
    path: &str,
    (from_row, to_row): (Option<&FileRow>, Option<&FileRow>),
    conflict: Conflict,
    carried: &mut Carried,
) -> Result<()> {
    let from = at(&carried.from, path);
    let mut to = at(&carried.to, path);
    let mut name = path.to_owned();

    // It can't be found if its name is not valid unicode, and there is nothing to
    // carry over in something like a socket.
    if !matches!(find(fs, &from)?, Some(Kind::File | Kind::Symlink)) {
        carried.notes.push(format!(
            "{path} can't be kept, so it is still in {}",
            carried.from.display()
        ));
        return Ok(());
    }

    create_parent(fs, &carried.to, path)?;

    match find(fs, &to)? {
        None => {}
        Some(Kind::Dir) => fail!(Message::DirectoryAt { path: to }),
        Some(_)
            if unpack::is_same(fs, &from, &to).with_context(|| Message::Comparing {
                path: from.clone(),
                other: to.clone(),
            })? =>
        {
            carried.moved.push((path.to_owned(), name));
            carried.defaults.extend(from_row.cloned());
            return Ok(());
        }
        Some(_) => {
            let default = match to_row {
                Some(row) if unpack::is_unpacked(fs, &to, row)? => Some(row),
                _ => None,
            };

            match (default, conflict) {
                (Some(row), _) => {
                    let aside = vacant(fs, &carried.to, path, DEFAULT)?;

                    // Otherwise only one of them has changed.
                    let both = from_row.is_none_or(|before| {
                        (before.checksum, &before.target) != (row.checksum, &row.target)
                    });

                    if both {
                        carried.notes.push(format!(
                            "{path} is the one that was kept, and the one which came with this version is in {aside}"
                        ));
                    }

                    rename(fs, &to, &at(&carried.to, &aside), carried)?;
                }
                (None, Conflict::Replace) => {
                    let aside = vacant(fs, &carried.to, path, OTHER)?;
                    rename(fs, &to, &at(&carried.to, &aside), carried)?;

                    carried.notes.push(format!(
                        "{path} is the one that was in use, and another one which was there already is in {aside}"
                    ));
                }
                (None, Conflict::Beside) => {
                    name = vacant(fs, &carried.to, path, OTHER)?;
                    to = at(&carried.to, &name);

                    carried.notes.push(format!(
                        "there was another {path} in what was replaced, which is in {name}"
                    ));
                }
                (None, Conflict::Leave) => {
                    carried.left.push(path.to_owned());
                    return Ok(());
                }
            }
        }
    }

    place(fs, &from, &to)?;
    carried.steps.push(Step::Created { from, path: to });
    carried.moved.push((path.to_owned(), name));
    carried.defaults.extend(from_row.cloned());
    Ok(())
}

/// Where to find out what is at a path once everything has been carried over.
#[derive(Debug, Clone)]
pub enum Found {
    /// It is carried over, unless it is not a file that can be.
    Carried(Option<File>),
    /// It is whatever is at this path in what it is carried over to.
    At(RelativePathBuf),
}

/// What is going to be carried over, out of the paths that it matters for.
#[derive(Debug, Default)]
pub struct Coming {
    found: HashMap<RelativePathBuf, Found>,
}

impl Coming {
    pub fn find(&self, path: &RelativePath) -> Found {
        match self.found.get(path) {
            Some(found) => found.clone(),
            None => Found::At(path.to_owned()),
        }
    }

    /// The file that there is going to be at `path`, where `look` is for what
    /// is not carried over.
    pub fn look(
        &self,
        path: &RelativePath,
        look: impl FnOnce(&RelativePath) -> Result<Option<File>>,
    ) -> Result<Option<File>> {
        match self.find(path) {
            Found::Carried(file) => Ok(file),
            Found::At(path) => look(&path),
        }
    }

    /// Add those of `paths` that [`carry`] does, where `kept` is everything
    /// that it is told to. What has been added before goes first.
    pub fn carried(
        &mut self,
        fs: &dyn Filesystem,
        dir: &Path,
        kept: &HashSet<&str>,
        paths: &[RelativePathBuf],
    ) -> Result<()> {
        for path in paths.iter().filter(|path| kept.contains(path.as_str())) {
            if !self.found.contains_key(path) {
                self.found
                    .insert(path.clone(), follow(fs, dir, kept, path)?);
            }
        }

        Ok(())
    }

    /// Add those of `paths` that [`fill`] does.
    pub fn filled(
        &mut self,
        fs: &dyn Filesystem,
        rules: &Rules,
        from: Place<'_>,
        to: Place<'_>,
        paths: &[RelativePathBuf],
    ) -> Result<()> {
        for row in to.rows {
            let path = RelativePath::new(&row.path);

            if paths.iter().any(|other| other == path)
                && !self.found.contains_key(path)
                && is_filled(fs, rules, from, to, row)?
            {
                let file = File::on_disk(fs, from.dir, path)?;
                self.found.insert(path.to_owned(), Found::Carried(file));
            }
        }

        Ok(())
    }
}

/// Follow links for as long as they are carried over as well, since anything
/// else that they lead to can be different in what they are carried over to.
fn follow(
    fs: &dyn Filesystem,
    dir: &Path,
    kept: &HashSet<&str>,
    path: &RelativePath,
) -> Result<Found> {
    const MAX_FOLLOW: usize = 16;

    let mut path = path.to_owned();

    for _ in 0..MAX_FOLLOW {
        if !kept.contains(path.as_str()) {
            return Ok(Found::At(path));
        }

        let full = path.to_path(dir);

        if find(fs, &full)? != Some(Kind::Symlink) {
            return Ok(Found::Carried(File::on_disk(fs, dir, &path)?));
        }

        let target = fs.read_link(&full).with_context(|| Message::Reading {
            path: full.to_owned(),
        })?;

        let target = path
            .parent()
            .zip(target.to_str())
            .and_then(|(parent, target)| confine(parent, target));

        match target {
            Some(target) => path = target,
            None => break,
        }
    }

    Ok(Found::Carried(None))
}

/// Copy what came with one install to another, where the one that did has been
/// moved along and is gone since. Nothing is to be changed about the original,
/// so these do not share anything.
pub fn fill(
    fs: &dyn Filesystem,
    rules: &Rules,
    from: Place<'_>,
    to: Place<'_>,
    carried: &mut Carried,
) -> Result<()> {
    for row in to.rows {
        if is_filled(fs, rules, from, to, row)? {
            let (source, dest) = (at(from.dir, &row.path), at(to.dir, &row.path));
            create_parent(fs, to.dir, &row.path)?;
            copy(fs, &source, &dest)?;
            carried.steps.push(Step::Created {
                from: source,
                path: dest,
            });
        }
    }

    Ok(())
}

fn is_filled(
    fs: &dyn Filesystem,
    rules: &Rules,
    from: Place<'_>,
    to: Place<'_>,
    row: &FileRow,
) -> Result<bool> {
    Ok(row.checksum.is_some()
        && rules.decide(&row.path) == Some(Decision::Keep)
        && from.rows.iter().any(|other| other.path == row.path)
        && find(fs, &at(to.dir, &row.path))?.is_none()
        && find(fs, &at(from.dir, &row.path))? == Some(Kind::File))
}

fn at(dir: &Path, path: &str) -> PathBuf {
    RelativePath::new(path).to_path(dir)
}

/// What there is at a path, if there is anything.
fn find(fs: &dyn Filesystem, path: &Path) -> Result<Option<Kind>> {
    match fs.metadata(path) {
        Ok(metadata) => Ok(Some(metadata.kind)),
        Err(e)
            if matches!(
                e.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
            ) =>
        {
            Ok(None)
        }
        Err(e) => Err(e).with_context(|| Message::Reading {
            path: path.to_owned(),
        }),
    }
}

fn rename(fs: &dyn Filesystem, from: &Path, to: &Path, carried: &mut Carried) -> Result<()> {
    fs.rename(from, to).with_context(|| Message::MovingAside {
        path: from.to_owned(),
    })?;

    carried.steps.push(Step::Renamed {
        from: from.to_owned(),
        to: to.to_owned(),
    });

    Ok(())
}

/// Whether something has been carried over already, by any of the names that it
/// can have got.
pub fn is_carried(fs: &dyn Filesystem, path: &str, from: &Path, to: &Path) -> Result<bool> {
    let from = at(from, path);

    for name in [path.to_owned()].into_iter().chain(names(path, OTHER)) {
        let to = at(to, &name);

        if find(fs, &to)?.is_none() {
            break;
        }

        if unpack::is_same(fs, &from, &to).with_context(|| Message::Comparing {
            path: from.to_owned(),
            other: to.to_owned(),
        })? {
            return Ok(true);
        }
    }

    Ok(false)
}

/// The names to use instead of one that something else has.
fn names(path: &str, suffix: &str) -> impl Iterator<Item = String> {
    (1..100).map(move |n| match n {
        1 => format!("{path}{suffix}"),
        n => format!("{path}{suffix}-{n}"),
    })
}

/// Find a name that nothing has.
fn vacant(fs: &dyn Filesystem, dir: &Path, path: &str, suffix: &str) -> Result<String> {
    for name in names(path, suffix) {
        if find(fs, &at(dir, &name))?.is_none() {
            return Ok(name);
        }
    }

    fail!(Message::TooManyLike {
        name: format!("{path}{suffix}")
    });
}

/// Create the directories that something is in. None of them are allowed to be
/// symbolic links, since those lead to somewhere else.
fn create_parent(fs: &dyn Filesystem, dir: &Path, path: &str) -> Result<()> {
    for (end, _) in path.match_indices('/') {
        let parent = at(dir, path.get(..end).unwrap_or_default());

        if find(fs, &parent)?.is_some_and(|kind| kind != Kind::Dir) {
            fail!(Message::NotDirectory {
                path: parent.to_owned()
            });
        }
    }

    if let Some(parent) = at(dir, path).parent() {
        fs.create_dir_all(parent)
            .with_context(|| Message::Creating {
                path: parent.to_owned(),
            })?;
    }

    Ok(())
}

/// Give something another name. This way what a program writes to it until it
/// loses the one it had is not lost, unlike with a copy.
pub fn place(fs: &dyn Filesystem, from: &Path, to: &Path) -> Result<()> {
    let context = || Message::Creating {
        path: to.to_owned(),
    };

    if fs.metadata(from).with_context(context)?.kind == Kind::Symlink {
        let target = fs.read_link(from).with_context(context)?;
        return fs.symlink(&target, to).with_context(context);
    }

    if let Err(e) = fs.hard_link(from, to) {
        tracing::debug!("copying {} instead of linking it: {e}", from.display());
        return copy(fs, from, to);
    }

    Ok(())
}

fn copy(fs: &dyn Filesystem, from: &Path, to: &Path) -> Result<()> {
    fs.copy(from, to).with_context(|| Message::Copying {
        from: from.to_owned(),
        to: to.to_owned(),
    })
}

#[cfg(test)]
mod tests {
    use super::{Decision, Group, Rules, arguments, group, group_added};
    use crate::db::FileRow;

    fn rules(keep: &[&str], ignore: &[&str]) -> Rules {
        let list = |list: &[&str]| list.iter().map(|&text| text.to_owned()).collect();

        Rules {
            keep: list(keep),
            ignore: list(ignore),
        }
    }

    #[test]
    fn decides() {
        use Decision::{Ignore, Keep};

        let rules = rules(
            &["mods", "data/save", "a/*.ini", "[x] y", "both", "logs/*"],
            &["data", "mods/cache", "a/b.ini", "both", "*.log", "logs"],
        );

        for (path, expected) in [
            ("mods/a", Some(Keep)),
            ("Mods/A/b", Some(Keep)),
            ("mods/cache/a", Some(Ignore)),
            ("modsx", None),
            ("x/mods", None),
            ("data/a", Some(Ignore)),
            ("data/save/1", Some(Keep)),
            ("a.log", Some(Ignore)),
            ("x/a.log", None),
            ("a/c.ini", Some(Keep)),
            ("a/b.ini", Some(Ignore)),
            ("a/b/c.ini", None),
            // Not only what it is as a pattern.
            ("[x] y", Some(Keep)),
            ("x y", Some(Keep)),
            ("both", Some(Keep)),
            ("logs/a", Some(Keep)),
        ] {
            assert_eq!(rules.decide(path), expected, "{path}");
        }
    }

    #[test]
    fn groups() {
        let row = |path: &str| FileRow {
            path: path.to_owned(),
            size: 0,
            executable: false,
            checksum: Some([0; 16]),
            target: None,
        };

        let rows = [row("a"), row("bin/b"), row("lib/x/c")];

        let paths = [
            "a",
            "bin/1",
            "bin/2",
            "lib/1",
            "lib/2",
            "lib/3",
            "lib/4",
            "lib/new/5",
            "mods/a/6",
            "mods/7",
            "z z",
        ];

        let groups = group(paths, &rows);
        let described = groups.iter().map(Group::describe).collect::<Vec<_>>();

        assert_eq!(
            described,
            [
                "a",
                "bin/1",
                "bin/2",
                "lib/ (4 files)",
                "lib/new/ (1 file)",
                "mods/ (2 files)",
                "z z"
            ]
        );

        assert_eq!(arguments(&groups), " a bin/1 bin/2 lib lib/new mods 'z z'");
        assert_eq!(arguments(&group(["-a"], &rows)), " ./-a");

        assert_eq!(
            arguments(&group_added(paths, &rows)),
            " a bin/1 bin/2 lib/1 lib/2 lib/3 lib/4 lib/new mods 'z z'"
        );
    }
}
