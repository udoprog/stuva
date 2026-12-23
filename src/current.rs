//! The directory `current` of a package, which has what is in the install in
//! use. Its path is the same whichever install that is, so programs can save
//! paths to themselves and everything that is exposed goes through it.
//!
//! This is where programs run, so it is also where they save things. The
//! directory of the install itself is what everything else goes by: what is
//! kept, what is removed and what there is to go back to. So before `current`
//! is replaced, what has changed in it is put back there, see [`gather`].
//!
//! Switching is done in this order:
//!
//! 1. What was saved in `current` is gathered in the install it was made from.
//!    If anything fails after this, both of them have it.
//! 2. What is kept is carried over to the install that is switched to, which
//!    gives it another name there.
//! 3. The new one is built next to the old one, from that install.
//! 4. The old one is moved aside and the new one in place, see [`Switch`].
//! 5. What is exposed is put in place. This comes after, since it can lead to
//!    something that only the new one has.
//! 6. The switch is recorded in the database.
//! 7. What was saved in the old one in the meantime is gathered as well, and
//!    only then is it removed.
//!
//! If it fails before it has been recorded, it is undone in reverse. If it is
//! interrupted, [`Switch::find`] tells how far it came, and the version that the
//! database says is in use is put back the next time anything is changed.
//! Programs might have used the new one in the meantime, so what they saved in it
//! follows along before it is removed, see [`rescue`] and [`rescue_since`].

use crate::fs::MetadataTimes;

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::ffi::OsString;
use std::io;
use std::path::{Path, PathBuf};

use because::Context;
use clap::ValueEnum;
use serde::{Deserialize, Serialize};
use terrarium::unix::MetadataExt;
use terrarium::{Filesystem, Kind, Metadata};

use crate::db::{Checksum, FileRow};
use crate::error::{Error, Message, Result, fail};
use crate::fs::{optional, remove_dir_all};
use crate::hex;
use crate::kept::{self, OTHER};
use crate::unpack::{self, Change};

/// What it is called. Installs are never called this, see
/// [`crate::dirs::Dirs::install`].
pub const CURRENT: &str = "current";

/// What `current` is made of.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum How {
    /// A directory with a hard link to every file of the install.
    #[default]
    Hardlink,
    /// A directory with a copy of every file, which shares its data with the
    /// original if the file system can.
    Copy,
    /// A symbolic link to the directory of the install.
    Symlink,
}

impl How {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Hardlink => "hardlink",
            Self::Copy => "copy",
            Self::Symlink => "symlink",
        }
    }

    pub fn from_text(text: &str) -> Option<Self> {
        [Self::Hardlink, Self::Copy, Self::Symlink]
            .into_iter()
            .find(|how| how.as_str() == text)
    }
}

/// What is in a file, or where a symbolic link leads.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Content {
    File {
        size: u64,
        executable: bool,
        /// `None` for something large enough to not be read unless it matters,
        /// which is anything that there is nothing to compare it to.
        checksum: Option<Checksum>,
    },
    Link(PathBuf),
}

impl Content {
    fn of(row: &FileRow) -> Option<Self> {
        Some(match &row.target {
            Some(target) => Self::Link(PathBuf::from(target)),
            None => Self::File {
                size: u64::try_from(row.size).ok()?,
                executable: row.executable,
                checksum: row.checksum,
            },
        })
    }

    /// Whether they are the same, or `None` if one of them has to be read to
    /// tell.
    fn is(&self, other: &Self) -> Option<bool> {
        match (self, other) {
            (
                Self::File {
                    size: a,
                    executable: b,
                    checksum: x,
                },
                Self::File {
                    size: c,
                    executable: d,
                    checksum: y,
                },
            ) => {
                if (a, b) != (c, d) {
                    return Some(false);
                }

                Some((*x)? == (*y)?)
            }
            (Self::Link(a), Self::Link(b)) => Some(a == b),
            _ => Some(false),
        }
    }
}

/// What tells a file from others without reading it: which one it is, and when
/// it was last written to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
struct Identity {
    /// The number that the file system has for it. What it is on is left out,
    /// since the number for that can be another one the next time.
    number: u64,
    modified: i64,
}

impl Identity {
    fn of(metadata: &Metadata) -> Self {
        Self {
            number: metadata.ino(),
            modified: metadata.modified_nanos(),
        }
    }
}

/// How something was that is not the way it was unpacked.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Was {
    Missing,
    Link(String),
    File {
        size: u64,
        executable: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        checksum: Option<String>,
        identity: Identity,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Known {
    path: String,
    was: Was,
}

/// What else is known about the files of an install at a point in time.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Seen {
    /// What was not the way it was unpacked.
    #[serde(default)]
    changed: Vec<Known>,
    /// Which files `current` was given hard links to, by their numbers.
    #[serde(default)]
    linked: BTreeMap<String, u64>,
}

impl Seen {
    pub fn is_empty(&self) -> bool {
        self.changed.is_empty() && self.linked.is_empty()
    }

    /// Where every link that was not unpacked leads to.
    pub fn targets(&mut self) -> impl Iterator<Item = &mut String> {
        self.changed
            .iter_mut()
            .filter_map(|known| match &mut known.was {
                Was::Link(target) => Some(target),
                Was::Missing | Was::File { .. } => None,
            })
    }
}

/// What an install had in it at some point. A file that has not been touched
/// since then does not have to be read in order to tell what is in it.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Snapshot {
    /// The time by the clock of [`Metadata::changed`], if it is known.
    pub at: Option<i64>,
    pub seen: Seen,
}

impl Snapshot {
    /// Files that were just unpacked.
    pub fn unpacked(at: i64) -> Self {
        Self {
            at: Some(at),
            seen: Seen::default(),
        }
    }
}

#[derive(Debug, Clone)]
struct Entry {
    content: Content,
    /// Only for what is not the way it was unpacked.
    identity: Option<Identity>,
}

/// Everything that a [`Snapshot`] says, by path.
#[derive(Default)]
pub struct Base {
    unpacked: HashMap<PathBuf, Content>,
    entries: BTreeMap<PathBuf, Entry>,
    linked: HashMap<PathBuf, u64>,
    at: Option<i64>,
    /// Whether to read everything that there is something to compare to.
    thorough: bool,
    /// Whether nothing is known, so that it is up to the install.
    unknown: bool,
}

impl Base {
    pub fn new(rows: &[FileRow], snapshot: &Snapshot) -> Self {
        let unpacked = rows
            .iter()
            .filter_map(|row| Some((PathBuf::from(&row.path), Content::of(row)?)))
            .collect::<HashMap<_, _>>();

        let mut entries = unpacked
            .iter()
            .map(|(path, content)| {
                let entry = Entry {
                    content: content.clone(),
                    identity: None,
                };

                (path.clone(), entry)
            })
            .collect::<BTreeMap<_, _>>();

        for Known { path, was } in &snapshot.seen.changed {
            let path = PathBuf::from(path);

            let entry = match was {
                Was::Missing => {
                    entries.remove(&path);
                    continue;
                }
                Was::Link(target) => Entry {
                    content: Content::Link(PathBuf::from(target)),
                    identity: None,
                },
                Was::File {
                    size,
                    executable,
                    checksum,
                    identity,
                } => Entry {
                    content: Content::File {
                        size: *size,
                        executable: *executable,
                        checksum: checksum.as_deref().and_then(hex::decode),
                    },
                    identity: Some(*identity),
                },
            };

            entries.insert(path, entry);
        }

        let linked = snapshot.seen.linked.iter();

        Self {
            unpacked,
            entries,
            linked: linked.map(|(path, id)| (path.into(), *id)).collect(),
            at: snapshot.at,
            ..Self::default()
        }
    }

    /// For an install that nothing is known about.
    pub fn unknown() -> Self {
        Self {
            unknown: true,
            ..Self::default()
        }
    }

    /// Read everything instead of going by when it was last touched.
    pub fn thorough(self, thorough: bool) -> Self {
        Self { thorough, ..self }
    }

    /// What is in a file if it has not been touched since. This is all that
    /// there has to be known about it.
    fn untouched(&self, path: &Path, metadata: &Metadata) -> Option<Content> {
        let Entry { content, identity } = self.entries.get(path)?;

        let Content::File {
            size,
            executable,
            checksum,
        } = content
        else {
            return None;
        };

        // It is another file than the one that was put there, however old that
        // looks. The clock could have been set back since then.
        if self
            .linked
            .get(path)
            .is_some_and(|number| *number != metadata.ino())
        {
            return None;
        }

        // There is nothing else to tell by without a checksum.
        let same = (!self.thorough || checksum.is_none())
            && (metadata.len(), metadata.executable()) == (*size, *executable)
            && (self.at.is_some_and(|at| metadata.changed_nanos() < at)
                || *identity == Some(Identity::of(metadata)));

        same.then(|| content.clone())
    }

    /// Whether a file has to be read to tell if it is like it was.
    fn is_comparable(&self, path: &Path, metadata: &Metadata) -> bool {
        let entry = self.entries.get(path).map(|entry| &entry.content);

        [entry, self.unpacked.get(path)]
            .into_iter()
            .flatten()
            .any(|content| {
                matches!(content, Content::File { size, executable, checksum: Some(..) }
                    if (*size, *executable) == (metadata.len(), metadata.executable()))
            })
    }

    /// Whether something still is like it was.
    fn has(&self, path: &Path, found: Option<&Found>) -> bool {
        match (self.entries.get(path), found) {
            (None, None) => true,
            (Some(entry), Some(found)) => {
                found.untouched || found.content.is(&entry.content) == Some(true)
            }
            _ => false,
        }
    }
}

#[derive(Debug, Clone)]
struct Found {
    content: Content,
    metadata: Metadata,
    /// Whether this is known to be what it was before.
    untouched: bool,
}

/// Everything in a directory. None of the links in it are followed.
#[derive(Debug, Default)]
pub struct Tree {
    files: BTreeMap<PathBuf, Found>,
    /// Those that others are in come first.
    dirs: Vec<PathBuf>,
}

impl Tree {
    /// Find out what is in a directory, reading no more than what is needed to
    /// compare it to `base`.
    pub fn read(fs: &Filesystem, dir: &Path, base: &Base, progress: &dyn Fn(u64)) -> Result<Self> {
        Self::read_with(fs, dir, base, &|_, _| None, progress)
    }

    /// `known` is what else is known about files.
    fn read_with(
        fs: &Filesystem,
        dir: &Path,
        base: &Base,
        known: &dyn Fn(&Path, &Metadata) -> Option<Content>,
        progress: &dyn Fn(u64),
    ) -> Result<Self> {
        let mut out = Self::default();
        let mut queue = vec![PathBuf::new()];

        while let Some(next) = queue.pop() {
            let full = dir.join(&next);

            let entries = optional(crate::fs::read_dir(fs, &full))
                .with_context(|| Message::Reading {
                    path: full.to_owned(),
                })?
                .unwrap_or_default();

            for entry in entries {
                let Some(name) = entry.path.file_name() else {
                    continue;
                };

                let path = next.join(name);

                if entry.kind == Kind::Dir {
                    out.dirs.push(path.clone());
                    queue.push(path);
                    continue;
                }

                let found = look(fs, &entry.path, &path, base, known).with_context(|| {
                    Message::Reading {
                        path: entry.path.to_owned(),
                    }
                })?;

                if let Some(found) = found {
                    progress(found.metadata.len());
                    out.files.insert(path, found);
                }
            }
        }

        Ok(out)
    }

    /// What is in a file which nobody has written to since this was read.
    fn unwritten(&self, path: &Path, metadata: &Metadata) -> Option<Content> {
        let Found {
            content,
            metadata: before,
            ..
        } = self.files.get(path)?;

        let same = before.kind() == metadata.kind()
            && before.id() == metadata.id()
            && before.len() == metadata.len()
            && before.executable() == metadata.executable()
            && before.modified_nanos() == metadata.modified_nanos();

        same.then(|| content.clone())
    }

    /// Compare it to what was unpacked.
    pub fn changes(&self, rows: &[FileRow]) -> Vec<(String, Change)> {
        let known = rows
            .iter()
            .map(|row| Path::new(&row.path))
            .collect::<HashSet<_>>();

        let added = self
            .files
            .keys()
            .filter(|path| !known.contains(path.as_path()))
            .map(|path| (path.to_string_lossy().into_owned(), Change::Added));

        let mut out = rows
            .iter()
            .filter_map(|row| {
                let change = match self.files.get(Path::new(&row.path)) {
                    None => Change::Missing,
                    Some(found) if found.is_unpacked(Content::of(row).as_ref()) => return None,
                    Some(..) => Change::Modified,
                };

                Some((row.path.clone(), change))
            })
            .chain(added)
            .collect::<Vec<_>>();

        out.sort_by(|(a, _), (b, _)| a.cmp(b));
        out
    }

    /// Put together what is known once nothing more is being done to the files,
    /// none of which were touched after `last` other than by somebody else. Any
    /// that were written to since this was read are left out, so that they are
    /// looked at again. `linked` is what `current` has links to.
    fn snapshot(
        &self,
        fs: &Filesystem,
        dir: &Path,
        base: &Base,
        linked: &HashSet<PathBuf>,
        last: i64,
    ) -> Result<Snapshot> {
        let mut at = last;
        let mut seen = Seen::default();

        for (path, found) in &self.files {
            let Some(text) = path.to_str() else {
                continue;
            };

            let full = dir.join(path);

            let metadata = read_metadata(fs, &full)?;

            let metadata = metadata.filter(|m| self.unwritten(path, m).is_some());

            let was = match (&found.content, metadata) {
                // One that nothing is known about is like one that was not
                // there. As long as both have the same there is nothing to do
                // about it, and otherwise neither of them is lost.
                (_, None) => Was::Missing,
                (Content::Link(..), _) if found.is_unpacked(base.unpacked.get(path)) => continue,
                (Content::Link(target), _) => match target.to_str() {
                    Some(target) => Was::Link(target.to_owned()),
                    None => Was::Missing,
                },
                (
                    Content::File {
                        size,
                        executable,
                        checksum,
                    },
                    Some(metadata),
                ) => {
                    at = at.max(metadata.changed_nanos());

                    if linked.contains(path) {
                        seen.linked.insert(text.to_owned(), metadata.ino());
                    }

                    if found.is_unpacked(base.unpacked.get(path)) {
                        continue;
                    }

                    Was::File {
                        size: *size,
                        executable: *executable,
                        checksum: checksum.as_ref().map(|checksum| hex::encode(checksum)),
                        identity: Identity::of(&metadata),
                    }
                }
            };

            seen.changed.push(Known {
                path: text.to_owned(),
                was,
            });
        }

        for path in base.unpacked.keys() {
            if !self.files.contains_key(path)
                && let Some(text) = path.to_str()
            {
                seen.changed.push(Known {
                    path: text.to_owned(),
                    was: Was::Missing,
                });
            }
        }

        seen.changed.sort_by(|a, b| a.path.cmp(&b.path));
        Ok(Snapshot { at: Some(at), seen })
    }
}

impl Found {
    fn is_unpacked(&self, unpacked: Option<&Content>) -> bool {
        unpacked.is_some_and(|content| self.content.is(content) == Some(true))
    }
}

/// Compare what is in the directory of an install to what was unpacked to it.
///
/// Files that have not been touched since the `snapshot` are not read unless it
/// has to be `thorough`, so this is fast but goes by the clock.
pub fn compare(
    fs: &Filesystem,
    dir: &Path,
    rows: &[FileRow],
    snapshot: &Snapshot,
    thorough: bool,
    progress: &dyn Fn(u64),
) -> Result<Vec<(String, Change)>> {
    let base = Base::new(rows, snapshot).thorough(thorough);
    Ok(Tree::read(fs, dir, &base, progress)?.changes(rows))
}

/// What there is at a path. Something like a socket has nothing in it, so it is
/// as if it was not there.
fn look(
    fs: &Filesystem,
    full: &Path,
    path: &Path,
    base: &Base,
    known: &dyn Fn(&Path, &Metadata) -> Option<Content>,
) -> io::Result<Option<Found>> {
    let Some(metadata) = stat(fs, full)? else {
        return Ok(None);
    };

    let untouched = match metadata.kind() {
        Kind::File => base.untouched(path, &metadata),
        _ => None,
    };

    let is_untouched = untouched.is_some();

    let content = match metadata.kind() {
        Kind::Symlink => optional(fs.read_link(full))?.map(Content::Link),
        Kind::File => {
            let content = untouched.or_else(|| known(path, &metadata));

            match content {
                Some(content) => Some(content),
                None if base.is_comparable(path, &metadata) => read(fs, full, &metadata)?,
                None => Some(Content::File {
                    size: metadata.len(),
                    executable: metadata.executable(),
                    checksum: None,
                }),
            }
        }
        _ => None,
    };

    Ok(content.map(|content| Found {
        content,
        metadata,
        untouched: is_untouched,
    }))
}

fn read(fs: &Filesystem, path: &Path, metadata: &Metadata) -> io::Result<Option<Content>> {
    let found = optional(unpack::read(fs, path))?;

    Ok(found.map(|(size, checksum)| Content::File {
        size,
        executable: metadata.executable(),
        checksum: Some(checksum),
    }))
}

fn read_metadata(fs: &Filesystem, path: &Path) -> Result<Option<Metadata>> {
    stat(fs, path).with_context(|| Message::Reading {
        path: path.to_owned(),
    })
}

fn stat(fs: &Filesystem, path: &Path) -> io::Result<Option<Metadata>> {
    match fs.symlink_metadata(path) {
        Err(e) if e.kind() == io::ErrorKind::NotADirectory => Ok(None),
        result => optional(result),
    }
}

/// What to do about something that is not the same in `current` as in the
/// install that it was made from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Step {
    /// It was only changed in `current`.
    Take,
    /// It was removed from `current`.
    Remove,
    /// Both have been changed, so neither of them can go away.
    Both,
}

/// The directory of an install and `current`, as they are right now.
pub struct Merge {
    install: Tree,
    current: Tree,
    steps: Vec<(PathBuf, Step)>,
}

impl Merge {
    /// Compare them to what they both had to begin with.
    pub fn look(
        fs: &Filesystem,
        install: &Path,
        current: &Path,
        base: &Base,
        progress: &dyn Fn(u64),
    ) -> Result<Self> {
        // Otherwise everything would look like it was removed.
        let kind = fs
            .symlink_metadata(current)
            .with_context(|| Message::Reading {
                path: current.to_owned(),
            })?
            .kind();

        if kind != Kind::Dir {
            fail!(Message::NotDirectory {
                path: current.to_owned()
            });
        }

        let (from, to) = (current, install);
        let current = Tree::read(fs, from, base, progress)?;

        // The same file does not have to be read twice.
        let read = current
            .files
            .values()
            .filter(|found| found.metadata.kind() == Kind::File)
            .map(|found| (found.metadata.id(), found))
            .collect::<HashMap<_, _>>();

        let known = |path: &Path, metadata: &Metadata| {
            let Found {
                content,
                metadata: other,
                ..
            } = read.get(&metadata.id())?;

            let compared = !matches!(content, Content::File { checksum: None, .. })
                || !base.is_comparable(path, metadata);

            (compared && other.modified_nanos() == metadata.modified_nanos())
                .then(|| content.clone())
        };

        let install = Tree::read_with(fs, to, base, &known, &|_| {})?;

        let mut paths = current.files.keys().collect::<Vec<_>>();
        paths.extend(base.entries.keys());
        paths.extend(install.files.keys());
        paths.sort();
        paths.dedup();

        let mut steps = Vec::new();

        for path in paths {
            let (ours, theirs) = (install.files.get(path), current.files.get(path));

            // If only the install has changed, that is what there is.
            if !base.unknown && base.has(path, theirs) {
                continue;
            }

            let same = match (ours, theirs) {
                (None, None) => true,
                (Some(ours), Some(theirs)) => {
                    let (to, from) = (to.join(path), from.join(path));
                    is_same(fs, (&to, ours), (&from, theirs)).with_context(|| {
                        Message::Comparing {
                            path: from.to_owned(),
                            other: to.to_owned(),
                        }
                    })?
                }
                _ => false,
            };

            if same {
                continue;
            }

            let unchanged = base.unknown || base.has(path, ours) || is_left(base, path, ours);

            let step = match (theirs, ours) {
                (Some(..), _) if unchanged => Step::Take,
                (None, _) if unchanged => Step::Remove,
                (Some(..), None) => Step::Take,
                (Some(..), Some(..)) => Step::Both,
                (None, _) => continue,
            };

            steps.push((path.clone(), step));
        }

        Ok(Self {
            install,
            current,
            steps,
        })
    }

    /// What there is once they have been put together, compared to what was
    /// unpacked.
    pub fn changes(mut self, rows: &[FileRow]) -> Vec<(String, Change)> {
        for (path, step) in &self.steps {
            match (step, self.current.files.remove(path)) {
                (Step::Take | Step::Both, Some(found)) => {
                    self.install.files.insert(path.clone(), found);
                }
                _ => {
                    self.install.files.remove(path);
                }
            }
        }

        self.install.changes(rows)
    }
}

/// Whether two files have the same in them, which are only read if nothing else
/// can tell.
fn is_same(
    fs: &Filesystem,
    (a_path, a): (&Path, &Found),
    (b_path, b): (&Path, &Found),
) -> io::Result<bool> {
    let is_file = a.metadata.kind() == Kind::File && b.metadata.kind() == Kind::File;

    if is_file && a.metadata.id() == b.metadata.id() {
        return Ok(true);
    }

    match a.content.is(&b.content) {
        Some(same) => Ok(same),
        None => unpack::is_same(fs, a_path, b_path),
    }
}

fn compare_files(fs: &Filesystem, a: &Path, b: &Path) -> Result<bool> {
    unpack::is_same(fs, a, b).with_context(|| Message::Comparing {
        path: a.to_owned(),
        other: b.to_owned(),
    })
}

/// Whether what an install has is only what was in `current` before it was
/// replaced or removed there.
///
/// What is written to a hard link is written to the install as well, so it can
/// look like somebody changed it there. But losing a name is then the last
/// thing that happened to it, unless it was written to in the install since.
fn is_left(base: &Base, path: &Path, found: Option<&Found>) -> bool {
    found.is_some_and(|Found { metadata, .. }| {
        metadata.kind() == Kind::File
            && base.linked.get(path) == Some(&metadata.ino())
            && metadata.changed_nanos() > metadata.modified_nanos()
    })
}

/// Put what was added, changed or removed in `current` back in the install that
/// it was made from. Returns what there is to tell about it.
///
/// They do not have to be the same once this is done, since what was only
/// changed in the install stays there. Doing it again changes nothing, so it can
/// be interrupted at any point. `temporary` is a path that nothing is at, in the
/// same file system.
pub fn gather(
    fs: &Filesystem,
    install: &Path,
    current: &Path,
    base: &Base,
    temporary: &Path,
) -> Result<Vec<String>> {
    let context = || Message::PuttingBack {
        current: current.to_owned(),
        install: install.to_owned(),
    };

    let merge = Merge::look(fs, install, current, base, &|_| {}).with_context(context)?;
    let mut notes = Vec::new();

    // A directory can be in the way of a file until what is in it is gone.
    for (path, _) in merge.steps.iter().filter(|(_, s)| *s == Step::Remove) {
        let full = install.join(path);

        optional(fs.remove_file(&full))
            .with_context(|| Message::Removing {
                path: full.to_owned(),
            })
            .with_context(context)?;

        for parent in path.ancestors().skip(1) {
            let gone = !parent.as_os_str().is_empty()
                && stat(fs, &current.join(parent))
                    .with_context(context)?
                    .is_none_or(|m| m.kind() != Kind::Dir);

            // Only succeeds if there is nothing left in it.
            if !gone || fs.remove_dir(install.join(parent)).is_err() {
                break;
            }
        }
    }

    for (path, step) in &merge.steps {
        if *step != Step::Remove {
            take(fs, install, current, path, *step, temporary, &mut notes)
                .with_context(|| Message::Saving {
                    path: path.to_owned(),
                })
                .with_context(context)?;
        }
    }

    // There is nothing in the others.
    for dir in &merge.current.dirs {
        let full = install.join(dir);

        if stat(fs, &full).with_context(context)?.is_none() {
            fs.create_dir_all(&full)
                .with_context(|| Message::Creating {
                    path: full.to_owned(),
                })
                .with_context(context)?;
        }
    }

    Ok(notes)
}

fn take(
    fs: &Filesystem,
    install: &Path,
    current: &Path,
    path: &Path,
    step: Step,
    temporary: &Path,
    notes: &mut Vec<String>,
) -> Result<()> {
    // What it is in has to be a directory.
    for parent in path.ancestors().skip(1) {
        let full = install.join(parent);

        if !parent.as_os_str().is_empty()
            && read_metadata(fs, &full)?.is_some_and(|m| m.kind() != Kind::Dir)
        {
            move_aside(fs, install, parent, notes)?;
        }
    }

    let to = install.join(path);

    let in_the_way = match read_metadata(fs, &to)? {
        // Unless there is nothing in it.
        Some(metadata) if metadata.kind() == Kind::Dir => fs.remove_dir(&to).is_err(),
        Some(..) => step == Step::Both,
        None => false,
    };

    if in_the_way {
        move_aside(fs, install, path, notes)?;
    }

    if let Some(parent) = to.parent() {
        fs.create_dir_all(parent)
            .with_context(|| Message::Creating {
                path: parent.to_owned(),
            })?;
    }

    // As another name for the same file, so that what is written to it until
    // `current` is replaced is not lost.
    optional(fs.remove_file(temporary)).with_context(|| Message::Removing {
        path: temporary.to_owned(),
    })?;
    kept::place(fs, &current.join(path), temporary)?;

    fs.rename(temporary, &to)
        .with_context(|| Message::Creating {
            path: to.to_owned(),
        })
}

/// Give something in an install another name, so that something else can have
/// the one it has.
fn move_aside(fs: &Filesystem, install: &Path, path: &Path, notes: &mut Vec<String>) -> Result<()> {
    let name = vacant(fs, install, path)?;
    let from = install.join(path);

    fs.rename(&from, install.join(&name))
        .with_context(|| Message::MovingAside {
            path: from.to_owned(),
        })?;

    notes.push(format!(
        "{} was changed in both {CURRENT} and {}, where the latter is in {} now",
        path.display(),
        install.display(),
        name.display()
    ));

    Ok(())
}

/// Find another name for something which nothing has yet.
fn vacant(fs: &Filesystem, dir: &Path, path: &Path) -> Result<PathBuf> {
    for n in 1..100 {
        let mut name = OsString::from(path);
        name.push(OTHER);

        if n > 1 {
            name.push(format!("-{n}"));
        }

        if read_metadata(fs, &dir.join(&name))?.is_none() {
            return Ok(name.into());
        }
    }

    fail!(Message::TooManyLike {
        name: format!("{}{OTHER}", path.display())
    });
}

/// Put what was saved in `current` in others as well, since it is not going to be
/// used after all. Only what is the same there as in the install that it was
/// made from is replaced. Returns where it is in the first of them.
///
/// If nothing is known about the install, what has been written to a hard link
/// `since` it was put in place is saved as well, since the install has the same.
#[expect(clippy::too_many_arguments)]
pub fn rescue(
    fs: &Filesystem,
    install: &Path,
    current: &Path,
    base: &Base,
    since: Option<i64>,
    into: &[PathBuf],
    filter: &dyn Fn(&Path) -> bool,
    temporary: &Path,
) -> Result<Vec<String>> {
    // What was written to a hard link is in both of them, so that does not tell
    // as long as something else does.
    let mut saved = if base.unknown {
        let merge = Merge::look(fs, install, current, base, &|_| {})?;
        let steps = merge.steps.into_iter();
        let saved = steps.filter(|(_, step)| *step != Step::Remove);
        let mut saved = saved.map(|(path, _)| path).collect::<BTreeSet<_>>();

        if let Some(since) = since {
            let files = merge.current.files.into_iter();
            let is_late = |found: &Found| {
                found.metadata.kind() == Kind::File && found.metadata.modified_nanos() > since
            };
            let late = files.filter(|(_, found)| is_late(found));
            saved.extend(late.map(|(path, _)| path));
        }

        saved.into_iter().collect::<Vec<_>>()
    } else {
        let tree = Tree::read(fs, current, base, &|_| {})?;
        let files = tree.files.into_iter();
        let saved = files.filter(|(path, found)| !base.has(path, Some(found)));
        saved.map(|(path, _)| path).collect()
    };

    saved.retain(|path| filter(path));
    let mut out = Vec::new();

    // Being the same does not tell anything about the install itself.
    let replace = !into.iter().any(|into| into == install);

    for (n, into) in into.iter().enumerate() {
        for path in &saved {
            let is_before = |there: &Path| {
                let before = install.join(path);
                let was_there = replace && read_metadata(fs, &before)?.is_some();
                Ok(was_there && compare_files(fs, &before, there)?)
            };

            let name =
                rescue_one(fs, current, path, into, &is_before, temporary).with_context(|| {
                    Message::SavingIn {
                        path: path.to_path_buf(),
                        dir: into.to_owned(),
                    }
                })?;

            out.extend(name.filter(|_| n == 0));
        }
    }

    Ok(out)
}

/// Put what was saved in an install `since` it was in use in others as well, for
/// when `current` was a link to it. Only what has not changed there since then is
/// replaced. `kept` tells what might have been put there right before that.
pub fn rescue_since(
    fs: &Filesystem,
    install: &Path,
    since: i64,
    into: &[PathBuf],
    filter: &dyn Fn(&Path) -> bool,
    kept: &dyn Fn(&Path) -> bool,
    temporary: &Path,
) -> Result<Vec<String>> {
    let tree = Tree::read(fs, install, &Base::unknown(), &|_| {})?;

    let saved = tree.files.iter().filter(|(path, found)| {
        let changed = found.metadata.changed_nanos();

        // That of a link means nothing, and it is not worse to have one too
        // many of what is kept.
        let is_late = match found.metadata.kind() {
            Kind::File => changed > since || (changed == since && kept(path)),
            _ => kept(path),
        };

        is_late && filter(path)
    });

    let saved = saved.map(|(path, _)| path).collect::<Vec<_>>();
    let mut out = Vec::new();

    for (n, into) in into.iter().enumerate() {
        for path in &saved {
            let is_before = |there: &Path| {
                // What has been carried over can still be a hard link to this, in
                // which case it has changed when that was replaced.
                let found = read_metadata(fs, there)?;
                Ok(found.is_some_and(|m| m.kind() == Kind::File && m.modified_nanos() <= since))
            };

            let name =
                rescue_one(fs, install, path, into, &is_before, temporary).with_context(|| {
                    Message::SavingIn {
                        path: path.to_path_buf(),
                        dir: into.to_owned(),
                    }
                })?;

            out.extend(name.filter(|_| n == 0));
        }
    }

    Ok(out)
}

/// Save what has been written to an install which is going to be removed, in the
/// one which it replaced. What is `kept` was there as well, so that takes the
/// place of what it was made from.
pub fn rescue_replaced(
    fs: &Filesystem,
    install: &Path,
    old: &Path,
    kept: &dyn Fn(&Path) -> bool,
    temporary: &Path,
) -> Result<()> {
    // The old one was moved here right before the other took its place.
    let Some(parent) = old.parent() else {
        return Ok(());
    };

    let since = read_metadata(fs, parent)?.map(|metadata| metadata.modified_nanos());
    let tree = Tree::read(fs, install, &Base::unknown(), &|_| {})?;

    for (path, found) in &tree.files {
        if found.metadata.kind() != Kind::File || Some(found.metadata.modified_nanos()) <= since {
            continue;
        }

        rescue_one(fs, install, path, old, &|_| Ok(kept(path)), temporary).with_context(|| {
            Message::SavingIn {
                path: path.to_path_buf(),
                dir: old.to_owned(),
            }
        })?;
    }

    Ok(())
}

/// `is_before` tells whether what is at a path can be replaced.
fn rescue_one(
    fs: &Filesystem,
    current: &Path,
    path: &Path,
    into: &Path,
    is_before: &dyn Fn(&Path) -> Result<bool>,
    temporary: &Path,
) -> Result<Option<String>> {
    let from = current.join(path);
    let mut name = path.to_owned();

    // Something can also be where there has to be a directory.
    let blocked = path
        .ancestors()
        .skip(1)
        .try_fold(false, |blocked, parent| {
            let found = read_metadata(fs, &into.join(parent))?;
            Ok::<_, Error>(blocked || found.is_some_and(|m| m.kind() != Kind::Dir))
        })?;

    if blocked {
        name = vacant(fs, into, Path::new(path.file_name().unwrap_or_default()))?;
    } else if read_metadata(fs, &into.join(path))?.is_some() {
        if compare_files(fs, &from, &into.join(path))? {
            return Ok(None);
        }

        if !is_before(&into.join(path))? {
            name = vacant(fs, into, path)?;
        }
    }

    let to = into.join(&name);

    if let Some(parent) = to.parent() {
        fs.create_dir_all(parent)
            .with_context(|| Message::Creating {
                path: parent.to_owned(),
            })?;
    }

    optional(fs.remove_file(temporary)).with_context(|| Message::Removing {
        path: temporary.to_owned(),
    })?;
    kept::place(fs, &from, temporary)?;

    fs.rename(temporary, &to)
        .with_context(|| Message::Creating {
            path: to.to_owned(),
        })?;

    Ok(Some(name.to_string_lossy().into_owned()))
}

/// What was built.
pub struct Built {
    /// What both of them have, unless `current` is a link.
    pub snapshot: Option<Snapshot>,
    /// Why there are copies instead of hard links.
    pub copied: Option<io::Error>,
}

/// Make what is to be `current` for an install at `to`, where there is nothing.
pub fn build(
    fs: &Filesystem,
    how: How,
    install: &Path,
    to: &Path,
    rows: &[FileRow],
    snapshot: &Snapshot,
) -> Result<Built> {
    let creating = |path: &Path| Message::Creating {
        path: path.to_owned(),
    };
    let mut copied = None;

    if how == How::Symlink {
        // Relative, so that all of it can be moved.
        let name = install.file_name().context(Message::NamelessInstall)?;

        fs.symlink(Path::new(name), to)
            .with_context(|| creating(to))?;

        return Ok(Built {
            snapshot: None,
            copied,
        });
    }

    let base = Base::new(rows, snapshot);
    let tree = Tree::read(fs, install, &base, &|_| {})?;
    fs.create_dir_all(to).with_context(|| creating(to))?;

    for dir in &tree.dirs {
        let to = to.join(dir);
        fs.create_dir_all(&to).with_context(|| creating(&to))?;
    }

    let mut linked = HashSet::new();
    let mut last = snapshot.at.unwrap_or_default();

    for (path, Found { content, .. }) in &tree.files {
        let (from, to) = (install.join(path), to.join(path));

        if let Content::Link(target) = content {
            fs.symlink(target, &to).with_context(|| creating(&to))?;
            continue;
        }

        // What can't be linked might be able to be copied, and if it was for
        // another reason then neither can.
        if how == How::Hardlink && copied.is_none() {
            match fs.hard_link(&from, &to) {
                Ok(()) => {
                    linked.insert(path.clone());
                    continue;
                }
                Err(e) => copied = Some(e),
            }
        }

        fs.copy(&from, &to).with_context(|| creating(&to))?;

        let metadata = fs.symlink_metadata(&to).with_context(|| Message::Reading {
            path: to.to_owned(),
        })?;

        last = last.max(metadata.changed_nanos());
    }

    Ok(Built {
        snapshot: Some(tree.snapshot(fs, install, &base, &linked, last)?),
        copied,
    })
}

/// Find out what there is to know about an install that is no longer in use.
/// Its files have lost the names that they had in `current`, which looks like
/// somebody has touched them, so this is compared to how it was `before` that.
pub fn left(fs: &Filesystem, install: &Path, rows: &[FileRow], before: &Tree) -> Result<Snapshot> {
    let base = Base::new(rows, &Snapshot::default());
    let known = |path: &Path, metadata: &Metadata| before.unwritten(path, metadata);
    let tree = Tree::read_with(fs, install, &base, &known, &|_| {})?;
    tree.snapshot(fs, install, &base, &HashSet::new(), 0)
}

/// Whether `current` is what it should be for an install, as far as can be told
/// without looking at what is in it.
pub fn is_in_place(fs: &Filesystem, how: How, install: &Path, current: &Path) -> bool {
    let kind = fs.symlink_metadata(current).map(|metadata| metadata.kind());

    match how {
        How::Hardlink | How::Copy => kind.is_ok_and(|kind| kind == Kind::Dir),
        How::Symlink => {
            kind.is_ok_and(|kind| kind == Kind::Symlink)
                && fs.read_link(current).is_ok_and(|target| {
                    Some(target.as_os_str()) == install.file_name() || target == install
                })
        }
    }
}

/// Starts the name of what tells the number of something.
const MADE: &str = "made-";

/// Is there until a switch is undone.
const UNUSED: &str = "unused";

/// Replacing `current`, which can be told how far it has come by what is in a
/// directory of its own:
///
/// ```text
/// building/<version>/current    it is being built
/// new/<version>/made-<number>   the number that the file system has for it, in
///                               the name of a file which is from right before
///                               it is put in place
/// new/<version>/current         it has been built if this has that number,
///                               otherwise it is in place and this is what was
///                               there before
/// old/<install>/current         what was there before if they could not be
///                               exchanged in one go
/// unused                        the new one has not been put back, so nothing
///                               can have been saved in it unless it is in place
/// ```
///
/// The directory is in the staging area, which nothing but this looks at.
#[derive(Clone)]
pub struct Switch {
    dir: PathBuf,
    current: PathBuf,
    /// The version of what it is replaced with.
    pub to: String,
    /// The number of that in the file system.
    made: Option<u64>,
    /// The identifier of the install that was in use before and where what was
    /// made from it is, if there was something.
    pub old: Option<(String, PathBuf)>,
}

impl Switch {
    /// Replace `current` with what `build` makes. If this fails everything is
    /// as it was, other than what is in `dir`.
    pub fn place(
        fs: &Filesystem,
        dir: PathBuf,
        current: &Path,
        (from, to): (&str, &str),
        build: impl FnOnce(&Path) -> Result<Built>,
    ) -> Result<(Self, Built)> {
        let create = |path: &Path| {
            fs.create_dir_all(path).with_context(|| Message::Creating {
                path: path.to_owned(),
            })
        };

        let rename = |from: &Path, to: &Path| {
            fs.rename(from, to).with_context(|| Message::Moving {
                from: from.to_owned(),
                to: to.to_owned(),
            })
        };

        let building = dir.join("building");
        create(&building.join(to))?;
        create(&dir.join(UNUSED))?;
        let path = building.join(to).join(CURRENT);
        let built = build(&path)?;

        let made = read_metadata(fs, &path)?.map(|metadata| metadata.ino());

        if let Some(made) = made {
            let path = building.join(to).join(format!("{MADE}{made}"));
            crate::fs::write_new(fs, &path, b"", false).with_context(|| Message::Creating {
                path: path.to_owned(),
            })?;
        }

        let mut switch = Self {
            current: current.to_owned(),
            to: to.to_owned(),
            made,
            old: None,
            dir,
        };

        rename(&building, &switch.dir.join("new"))?;

        let result = (|| {
            if let Some(parent) = current.parent() {
                create(parent)?;
            }

            let there = read_metadata(fs, current)?.is_some();

            let new = switch.built();

            if !there {
                return rename(&new, current);
            }

            // Tells what it was made from in both cases.
            let aside = switch.dir.join("old").join(from);
            create(&aside)?;

            match fs.exchange(&new, current) {
                Ok(()) => {
                    switch.old = Some((from.to_owned(), new));
                    return Ok(());
                }
                Err(e) if e.kind() == io::ErrorKind::Unsupported => {}
                Err(e) => {
                    return Err(e).with_context(|| Message::Replacing {
                        path: current.to_owned(),
                    });
                }
            }

            let aside = aside.join(CURRENT);
            rename(current, &aside)?;
            switch.old = Some((from.to_owned(), aside));
            rename(&new, current)
        })();

        if let Err(e) = result {
            if let Err(undo) = switch.undo(fs) {
                tracing::warn!("could not put back {}: {undo:#}", current.display());
            } else {
                switch.discard(fs);
            }

            return Err(e);
        }

        Ok((switch, built))
    }

    /// Only move `current` aside, since the install that it is made from is about
    /// to be removed. This looks like it has been replaced, so it is undone and
    /// finished in the same way.
    pub fn take_away(
        fs: &Filesystem,
        dir: PathBuf,
        current: &Path,
        (from, to): (&str, &str),
    ) -> Result<Self> {
        let aside = dir.join("old").join(from);

        for path in [&dir.join("new").join(to), &aside] {
            fs.create_dir_all(path).with_context(|| Message::Creating {
                path: path.to_owned(),
            })?;
        }

        let aside = aside.join(CURRENT);

        fs.rename(current, &aside)
            .with_context(|| Message::MovingAside {
                path: current.to_owned(),
            })?;

        Ok(Self {
            current: current.to_owned(),
            to: to.to_owned(),
            made: None,
            old: Some((from.to_owned(), aside)),
            dir,
        })
    }

    /// Find one that was interrupted.
    pub fn find(fs: &Filesystem, dir: PathBuf, current: &Path) -> Result<Option<Self>> {
        let names = |path: &Path| {
            let entries = optional(crate::fs::read_dir(fs, path))
                .with_context(|| Message::Reading {
                    path: path.to_owned(),
                })?
                .unwrap_or_default();

            let names = entries
                .into_iter()
                .filter_map(|e| Some(e.path.file_name()?.to_str()?.to_owned()));

            Ok::<_, Error>(names.collect::<Vec<_>>())
        };

        let Some(to) = names(&dir.join("new"))?.pop() else {
            return Ok(None);
        };

        let made = names(&dir.join("new").join(&to))?
            .iter()
            .find_map(|name| name.strip_prefix(MADE)?.parse().ok());

        let mut switch = Self {
            current: current.to_owned(),
            to,
            made,
            old: None,
            dir,
        };

        if let Some(from) = names(&switch.dir.join("old"))?.pop() {
            let path = match switch.is_exchanged(fs)? {
                true => switch.built(),
                false => switch.dir.join("old").join(&from).join(CURRENT),
            };

            let there = read_metadata(fs, &path)?;
            switch.old = there.map(|_| (from, path));
        }

        Ok(Some(switch))
    }

    /// Where the new one is before it is in place, and after it has been undone.
    pub fn built(&self) -> PathBuf {
        self.dir.join("new").join(&self.to).join(CURRENT)
    }

    /// The time right before it was put in place, like [`Metadata::changed`].
    pub fn since(&self, fs: &Filesystem) -> Result<Option<i64>> {
        let Some(made) = self.made else {
            return Ok(None);
        };

        let path = self.dir.join("new").join(&self.to);
        let path = path.join(format!("{MADE}{made}"));
        let found = read_metadata(fs, &path)?;
        Ok(found.map(|metadata| metadata.changed_nanos()))
    }

    /// The number of what is where the new one is before it is in place.
    fn number(&self, fs: &Filesystem) -> Result<Option<u64>> {
        let new = self.built();
        let found = read_metadata(fs, &new)?;
        Ok(found.map(|metadata| metadata.ino()))
    }

    /// Whether what was there before is where the new one was.
    fn is_exchanged(&self, fs: &Filesystem) -> Result<bool> {
        let number = self.number(fs)?;
        Ok(number.is_some() && number != self.made)
    }

    /// Whether the new one is in place.
    pub fn is_placed(&self, fs: &Filesystem) -> Result<bool> {
        Ok(self.number(fs)?.is_none() || self.is_exchanged(fs)?)
    }

    /// Whether it was in place until it was undone, so that something might have
    /// been saved in it.
    pub fn was_placed(&self, fs: &Filesystem) -> Result<bool> {
        let unused = self.dir.join(UNUSED);
        let found = read_metadata(fs, &unused)?;
        Ok(found.is_none())
    }

    /// Put back what was there before. Both are moved to where they were in
    /// reverse, so this can be interrupted as well.
    pub fn undo(&self, fs: &Filesystem) -> Result<()> {
        let rename = |from: &Path, to: &Path| {
            fs.rename(from, to).with_context(|| Message::MovingBack {
                path: from.to_owned(),
            })
        };

        let there = || read_metadata(fs, &self.current);

        let new = self.built();

        if self.is_placed(fs)? {
            let unused = self.dir.join(UNUSED);
            optional(fs.remove_dir(&unused)).with_context(|| Message::Removing {
                path: unused.to_owned(),
            })?;
        }

        if self.is_exchanged(fs)? {
            return fs
                .exchange(&new, &self.current)
                .with_context(|| Message::MovingBack {
                    path: new.to_owned(),
                });
        }

        if self.is_placed(fs)? && there()?.is_some() {
            rename(&self.current, &new)?;
        }

        if let Some((_, old)) = &self.old
            && there()?.is_none()
        {
            rename(old, &self.current)?;
        }

        Ok(())
    }

    /// Remove what was going to be in place, after it has been undone. What is
    /// left if this fails is removed along with the rest of the staging area.
    pub fn discard(&self, fs: &Filesystem) {
        // Nothing finds it without this, so that what is left of it is not taken
        // for all there was.
        let result = fs
            .rename(self.dir.join("new"), self.dir.join("removed"))
            .and_then(|()| remove_dir_all(fs, &self.dir));

        if let Err(e) = result {
            tracing::debug!("could not remove {}: {e}", self.dir.display());
        }
    }

    /// Remove what was there before, now that there is no going back. It has
    /// another name while it is being removed, so that nothing takes what is
    /// left of it for all there was.
    pub fn finish(&self, fs: &Filesystem) -> Result<()> {
        if let Some((_, old)) = &self.old {
            let removed = self.dir.join("removed");
            fs.rename(old, &removed)
                .with_context(|| Message::Removing {
                    path: old.to_owned(),
                })?;
        }

        remove_dir_all(fs, &self.dir).with_context(|| Message::Removing {
            path: self.dir.to_owned(),
        })
    }
}

#[cfg(test)]
mod tests;
