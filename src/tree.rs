//! The structure of an archive.

use core::ops::Bound;

use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;
use std::path::{Path, PathBuf};

use because::Context;
use relative_path::{RelativePath, RelativePathBuf};
use terrarium::unix::MetadataExt;
use terrarium::{Filesystem, Kind};

use crate::archive::{EntryKind, Selection};
use crate::db::FileRow;
use crate::error::{Error, Message, Result};
use crate::expose::desktop_runs;
use crate::format::{Format, head_size, is_graphical};
use crate::tell::Told;

/// Directories which mean something to a strategy, so an archive with nothing
/// but one of these at its root is not wrapped in a directory.
const MEANINGFUL: &[&str] = &[
    "bin", "etc", "include", "lib", "lib64", "libexec", "man", "opt", "sbin", "share", "usr",
];

/// How many symbolic links are followed before giving up.
const MAX_FOLLOW: usize = 32;

/// How much of a script is searched for paths.
const MAX_SCRIPT: u64 = 256 * 1024;

/// How many of the links which are left out are named.
const MAX_OMITTED: usize = 4;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NodeKind {
    File(Format),
    Dir,
    /// A symbolic link with the target as it is stored.
    Symlink(String),
    /// Another name for the file at the given path in the tree.
    Hardlink(RelativePathBuf),
}

#[derive(Debug, Clone)]
pub struct Node {
    /// The index of the entry in the archive.
    pub index: usize,
    pub kind: NodeKind,
    pub size: u64,
    /// Whether the archive says the file can be executed.
    pub executable: bool,
    /// Whether it is a program for Windows which has a window.
    pub graphical: bool,
    /// What it runs if it is a desktop entry, starting with what it is for.
    /// These are either full paths or the names of programs.
    pub runs: Vec<String>,
    /// The full paths in it, if it is a script in a package which is made for
    /// the root of a system.
    pub mentions: BTreeSet<String>,
}

/// The structure of an archive, without the directories that everything in it
/// is wrapped in.
#[derive(Debug, Default, Clone)]
pub struct Tree {
    /// The directories that everything in the archive is in.
    pub root: RelativePathBuf,
    nodes: BTreeMap<RelativePathBuf, Node>,
    /// Entries which can't be extracted, and why.
    pub rejected: Vec<(String, &'static str)>,
    /// Links in a package to something outside of it, which are not extracted,
    /// and where they lead.
    omitted: Vec<(RelativePathBuf, String)>,
    /// The programs which the package itself says that it is about.
    pub applications: Vec<RelativePathBuf>,
}

impl Tree {
    /// Read the structure of an archive.
    pub fn scan(
        fs: &dyn Filesystem,
        selection: Selection,
        path: &Path,
        progress: &dyn Fn(u64),
    ) -> Result<Self> {
        let is_rooted = selection.archive().is_rooted();
        let mut tree = Self::default();
        let mut index = 0;
        let mut head = Vec::new();

        selection.read(fs, path, &mut |entry| {
            let at = index;
            index += 1;

            let (name, valid) = entry.name();
            let name = name.to_owned();

            if !valid {
                tree.rejected.push((name, "its name is not valid unicode"));
                return Ok(());
            }

            let Some(path) = confine(RelativePath::new(""), &name) else {
                tree.rejected.push((name, "it is outside of the archive"));
                return Ok(());
            };

            if path.as_str().is_empty() || is_junk(&path) {
                return Ok(());
            }

            let size = entry.size();
            let mut graphical = false;
            let mut runs = Vec::new();
            let mut mentions = BTreeSet::new();

            let kind = match entry.kind() {
                EntryKind::Dir => NodeKind::Dir,
                EntryKind::File => {
                    let file_name = path.file_name().unwrap_or_default();
                    head.clear();

                    let context = || Message::Reading {
                        path: PathBuf::from(&name),
                    };

                    entry
                        .reader()
                        .take(head_size(file_name))
                        .read_to_end(&mut head)
                        .with_context(context)?;

                    graphical = is_graphical(&head);
                    runs = desktop_runs(file_name, &head);
                    let format = Format::detect(file_name, &head);

                    if format == Format::Script && is_rooted {
                        entry
                            .reader()
                            .take(MAX_SCRIPT)
                            .read_to_end(&mut head)
                            .with_context(context)?;

                        mentions = absolute_paths(&String::from_utf8_lossy(&head));
                    }

                    NodeKind::File(format)
                }
                // Dealt with once everything in the package is known.
                EntryKind::Symlink(target) if is_rooted && target.starts_with('/') => {
                    NodeKind::Symlink(target.clone())
                }
                EntryKind::Symlink(target) => {
                    let parent = path.parent().unwrap_or(RelativePath::new(""));

                    if confine(parent, target).is_none() {
                        tree.rejected
                            .push((name, "it links to something outside of the archive"));
                        return Ok(());
                    }

                    NodeKind::Symlink(target.clone())
                }
                EntryKind::Hardlink(target) => match confine(RelativePath::new(""), target) {
                    Some(target) if target != path => NodeKind::Hardlink(target),
                    _ => {
                        tree.rejected
                            .push((name, "it links to something outside of the archive"));
                        return Ok(());
                    }
                },
                EntryKind::Unsupported => {
                    tree.rejected
                        .push((name, "it is neither a file, a directory nor a link"));
                    return Ok(());
                }
            };

            let node = Node {
                index: at,
                size: match kind {
                    NodeKind::File(..) => size,
                    _ => 0,
                },
                kind,
                executable: entry.mode().is_some_and(|mode| mode & 0o111 != 0),
                graphical,
                runs,
                mentions,
            };

            progress(size);

            // Later entries replace earlier ones, as when extracting.
            tree.nodes.insert(path, node);
            Ok::<_, Error>(())
        })?;

        tree.reject_invalid();
        tree.resolve_absolute();
        tree.unwrap_root();

        for name in selection.applications(fs, path)? {
            tree.applications.extend(tree.find_any_case(&name));
        }

        // Archives made on systems without permissions say that nothing can be
        // executed, rather than that they do not know.
        let known = tree
            .nodes
            .values()
            .any(|node| matches!(node.kind, NodeKind::File(..)) && node.executable);

        for node in tree.nodes.values_mut() {
            if let NodeKind::File(format) = &node.kind {
                match format {
                    Format::Program(..) => node.executable = true,
                    Format::Script if !known => node.executable = true,
                    _ => {}
                }
            }
        }

        Ok(tree)
    }

    /// The structure of what has been unpacked to `dir`, as it is there now.
    /// What is gone or is something else by now is left out.
    pub fn installed(fs: &dyn Filesystem, dir: &Path, files: &[FileRow], told: &mut Told) -> Self {
        let mut tree = Self::default();

        for (index, row) in files.iter().enumerate() {
            let path = RelativePathBuf::from(row.path.as_str());

            let mut node = Node {
                index,
                kind: NodeKind::Dir,
                size: 0,
                executable: false,
                graphical: false,
                runs: Vec::new(),
                mentions: BTreeSet::new(),
            };

            if let Some(target) = &row.target {
                node.kind = NodeKind::Symlink(target.clone());
            } else {
                let full = path.to_path(dir);
                let name = path.file_name().unwrap_or_default();
                let mut head = Vec::new();

                let Some(metadata) = fs
                    .symlink_metadata(&full)
                    .ok()
                    .filter(|m| m.kind() == Kind::File)
                else {
                    continue;
                };

                let read = fs
                    .open(&full)
                    .and_then(|file| file.take(head_size(name)).read_to_end(&mut head));

                if let Err(e) = read {
                    told.warning(format_args!("leaving out {}: {e}", full.display()));
                    continue;
                }

                node.kind = NodeKind::File(Format::detect(name, &head));
                node.size = metadata.len();
                node.executable = metadata.executable();
                node.graphical = is_graphical(&head);
                node.runs = desktop_runs(name, &head);
            }

            tree.nodes.insert(path, node);
        }

        tree
    }

    /// Reject nodes which have something other than a directory as a parent,
    /// and hard links which do not name a file.
    fn reject_invalid(&mut self) {
        let mut rejected = Vec::new();

        for (path, node) in &self.nodes {
            let inside = core::iter::successors(path.parent(), |path| path.parent())
                .filter_map(|parent| self.nodes.get(parent))
                .any(|parent| parent.kind != NodeKind::Dir);

            if inside {
                rejected.push((
                    path.clone(),
                    "it is inside of something that is not a directory",
                ));
                continue;
            }

            if let NodeKind::Hardlink(target) = &node.kind
                && !self.is_earlier_file(target, node.index)
            {
                rejected.push((path.clone(), "it links to something which is not a file"));
            }
        }

        for (path, reason) in rejected {
            self.nodes.remove(&path);
            self.rejected.push((path.into_string(), reason));
        }
    }

    /// Whether `path` is a file, or another name for one, which comes before
    /// the entry at `index`.
    fn is_earlier_file(&self, path: &RelativePath, index: usize) -> bool {
        match self.nodes.get(path) {
            Some(node) if node.index < index => match &node.kind {
                NodeKind::File(..) => true,
                // Indexes only ever decrease, so this ends.
                NodeKind::Hardlink(target) => self.is_earlier_file(target, node.index),
                _ => false,
            },
            _ => false,
        }
    }

    /// Make absolute links relative if they lead to something in the package,
    /// and leave out the others.
    fn resolve_absolute(&mut self) {
        let absolute = self
            .nodes
            .iter()
            .filter_map(|(path, node)| match &node.kind {
                NodeKind::Symlink(target) if target.starts_with('/') => {
                    Some((path.clone(), target.clone(), self.relative_to(path, target)))
                }
                _ => None,
            })
            .collect::<Vec<_>>();

        for (path, target, relative) in absolute {
            match (relative, self.nodes.get_mut(&path)) {
                (Some(relative), Some(node)) => node.kind = NodeKind::Symlink(relative),
                _ => {
                    self.nodes.remove(&path);
                    self.omitted.push((path, target));
                }
            }
        }
    }

    /// What the link at `path` has to be to lead to the same thing as the
    /// absolute path `target`, or `None` if that is not in the package.
    fn relative_to(&self, path: &RelativePath, target: &str) -> Option<String> {
        let to = confine(RelativePath::new(""), target.trim_start_matches('/'))?;

        if !self.has(&to) {
            return None;
        }

        let relative = path.parent()?.relative(&to).into_string();

        Some(if relative.is_empty() {
            String::from(".")
        } else {
            relative
        })
    }

    /// Whether there is something at `path`, following links on the way there.
    fn has(&self, path: &RelativePath) -> bool {
        let Some(at) = self.resolve(path) else {
            return false;
        };

        // Directories are not always listed, and what is in one comes right
        // after it.
        let after = (Bound::Included(at.as_ref()), Bound::Unbounded);
        let mut after = self.nodes.range::<RelativePath, _>(after);

        !at.as_str().is_empty() && after.next().is_some_and(|(path, _)| path.starts_with(&at))
    }

    /// Where `path` leads once every link on the way there has been followed,
    /// whether there is something there or not. `None` if it leads out of the
    /// tree or never ends.
    pub fn resolve(&self, path: &RelativePath) -> Option<RelativePathBuf> {
        let parts = |path: &str| {
            let parts = path.split('/').rev();
            let parts = parts.filter(|part| !matches!(*part, "" | "."));
            parts.map(str::to_owned).collect::<Vec<_>>()
        };

        let mut at = RelativePathBuf::new();
        let mut rest = parts(path.as_str());
        let mut followed = 0;

        while let Some(part) = rest.pop() {
            if part == ".." {
                if !at.pop() {
                    return None;
                }

                continue;
            }

            at.push(part);

            if let Some(NodeKind::Symlink(target)) = self.nodes.get(&at).map(|node| &node.kind) {
                followed += 1;

                if followed > MAX_FOLLOW {
                    return None;
                }

                if target.starts_with('/') {
                    at = RelativePathBuf::new();
                } else {
                    at.pop();
                }

                rest.extend(parts(target));
            }
        }

        Some(at)
    }

    /// Where in the tree the full path `path` is, once the package is unpacked
    /// at the root of a system. `None` if it is not in the package.
    pub fn locate(&self, path: &str) -> Option<RelativePathBuf> {
        let path = path.strip_prefix('/')?.trim_start_matches('/');
        let path = confine(RelativePath::new(""), path)?;
        let path = path.strip_prefix(&self.root).ok()?;
        self.has(path).then(|| path.to_owned())
    }

    /// The path of the file which is called `name` in an archive for Windows,
    /// where neither case nor the kind of separator matters.
    fn find_any_case(&self, name: &str) -> Option<RelativePathBuf> {
        let name = confine(RelativePath::new(""), &name.replace('\\', "/"))?;

        self.nodes
            .keys()
            .find(|path| {
                let full = self.root.join(path);
                full.as_str().to_lowercase() == name.as_str().to_lowercase()
            })
            .cloned()
    }

    /// Whether every symbolic link still leads to something inside of the
    /// tree once it is taken out of the directory `top`.
    fn links_survive(&self, top: &RelativePath) -> bool {
        self.nodes.iter().all(|(path, node)| {
            let NodeKind::Symlink(target) = &node.kind else {
                return true;
            };

            path.strip_prefix(top)
                .ok()
                .and_then(|path| confine(path.parent()?, target))
                .is_some()
        })
    }

    /// Remove directories that everything else is in.
    fn unwrap_root(&mut self) {
        loop {
            let mut tops = self
                .nodes
                .keys()
                .filter_map(|path| path.iter().next())
                .collect::<Vec<_>>();

            tops.dedup();

            let &[top] = tops.as_slice() else {
                return;
            };

            let alone = match self.nodes.get(RelativePath::new(top)) {
                Some(node) => node.kind == NodeKind::Dir && self.nodes.len() == 1,
                None => false,
            };

            let file = self
                .nodes
                .get(RelativePath::new(top))
                .is_some_and(|node| node.kind != NodeKind::Dir);

            // Bundles for macOS are directories which have to keep their name.
            if alone || file || MEANINGFUL.contains(&top) || top.ends_with(".app") {
                return;
            }

            let top = RelativePathBuf::from(top);

            if !self.links_survive(&top) {
                return;
            }

            self.nodes = core::mem::take(&mut self.nodes)
                .into_iter()
                .filter_map(|(path, mut node)| {
                    if let NodeKind::Hardlink(target) = &mut node.kind {
                        *target = target.strip_prefix(&top).ok()?.to_owned();
                    }

                    let path = path.strip_prefix(&top).ok()?.to_owned();
                    (!path.as_str().is_empty()).then_some((path, node))
                })
                .collect();

            self.root.push(top);
        }
    }

    /// Iterate over everything in the tree, ordered by path.
    pub fn iter(&self) -> impl Iterator<Item = (&RelativePath, &Node)> {
        self.nodes.iter().map(|(path, node)| (path.as_ref(), node))
    }

    /// Everything in the tree which is not a directory.
    pub fn files(&self) -> impl Iterator<Item = &RelativePath> {
        self.iter()
            .filter(|(_, node)| node.kind != NodeKind::Dir)
            .map(|(path, _)| path)
    }

    /// Everything directly inside of the given directory.
    pub fn children<'a>(
        &'a self,
        dir: &'a RelativePath,
    ) -> impl Iterator<Item = (&'a RelativePath, &'a Node)> {
        self.descendants(dir)
            .filter(move |(path, _)| path.parent() == Some(dir))
    }

    /// Everything inside of the given directory.
    pub fn descendants<'a>(
        &'a self,
        dir: &'a RelativePath,
    ) -> impl Iterator<Item = (&'a RelativePath, &'a Node)> {
        self.iter()
            .filter(move |(path, _)| *path != dir && path.starts_with(dir))
    }

    /// The file at `path`, following links.
    pub fn file(&self, path: &RelativePath) -> Option<(&Format, &Node)> {
        let mut path = self.resolve(path)?;

        loop {
            let node = self.nodes.get(&path)?;

            path = match &node.kind {
                NodeKind::File(format) => return Some((format, node)),
                // Only ever leads to an earlier entry, so this ends.
                NodeKind::Hardlink(target) => target.clone(),
                NodeKind::Dir | NodeKind::Symlink(..) => return None,
            };
        }
    }

    /// What there is to know about what was left out.
    pub fn note(&self) -> Option<String> {
        let links = self
            .omitted
            .iter()
            .take(MAX_OMITTED)
            .map(|(path, target)| format!("{path} to {target}"))
            .collect::<Vec<_>>();

        if links.is_empty() {
            return None;
        }

        let more = match self.omitted.len().saturating_sub(links.len()) {
            0 => String::new(),
            n => format!(" and {n} more"),
        };

        Some(format!(
            "left out links to what is not in the package: {}{more}",
            links.join(", ")
        ))
    }

    /// The total size of all files.
    pub fn size(&self) -> u64 {
        self.nodes.values().map(|node| node.size).sum()
    }

    /// The number of entries that get extracted.
    pub fn len(&self) -> usize {
        self.nodes.len()
    }
}

/// Resolve `target` from the directory `base`, or `None` if it is absolute or
/// leads outside of the root at any point.
pub fn confine(base: &RelativePath, target: &str) -> Option<RelativePathBuf> {
    if target.starts_with('/') || target.contains('\0') {
        return None;
    }

    let mut out = base.iter().collect::<Vec<_>>();

    for part in target.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                out.pop()?;
            }
            part => out.push(part),
        }
    }

    Some(RelativePathBuf::from(out.join("/")))
}

/// The full paths in a script, as far as that can be told without running it.
/// Those that start with something else, like `$HERE/lib`, are not included.
fn absolute_paths(text: &str) -> BTreeSet<String> {
    const QUOTES: [char; 2] = ['"', '\''];

    let starts = |before: &str| {
        let before = before.trim_end_matches(QUOTES);

        before.ends_with(":-")
            || before
                .chars()
                .next_back()
                .is_none_or(|c| c.is_whitespace() || "=:(;|&<>,[{!`".contains(c))
    };

    let mut out = BTreeSet::new();

    for line in text.lines() {
        if line.trim_start().starts_with('#') && !line.starts_with("#!") {
            continue;
        }

        for (at, _) in line.match_indices('/') {
            let Some((before, rest)) = line.split_at_checked(at) else {
                continue;
            };

            if !starts(before) {
                continue;
            }

            let is_path = |c: char| c.is_alphanumeric() || "/._-+@".contains(c);
            out.extend(rest.split(|c| !is_path(c)).next().map(str::to_owned));

            // Can have spaces in it.
            if let Some(quote) = before.chars().next_back().filter(|c| QUOTES.contains(c)) {
                out.extend(rest.split([quote, '$', '`']).next().map(str::to_owned));
            }
        }
    }

    out
}

/// Files that macOS leaves behind in archives.
fn is_junk(path: &RelativePath) -> bool {
    path.iter().next() == Some("__MACOSX")
        || path
            .file_name()
            .is_some_and(|name| name == ".DS_Store" || name.starts_with("._"))
}

#[cfg(test)]
mod tests {
    use relative_path::RelativePath;

    use super::{absolute_paths, confine};

    #[test]
    fn paths_in_scripts() {
        for (text, expected) in [
            ("#!/opt/a/python\n", &["/opt/a/python"][..]),
            ("exec /usr/lib/a/a \"$@\"", &["/usr/lib/a/a"]),
            ("exec '/opt/A b/a' -x", &["/opt/A", "/opt/A b/a"]),
            (
                "PATH=/a/bin:/b/bin; cd \"/c/$D\"",
                &["/a/bin", "/b/bin", "/c/"],
            ),
            ("a ${A:-/opt/a} `/b`", &["/b", "/opt/a"]),
            (
                "  # /opt/a\n$HERE/lib ${A}/lib \"$A\"/lib ../lib ~/lib a/b",
                &[],
            ),
        ] {
            let found = absolute_paths(text);
            assert_eq!(found.iter().collect::<Vec<_>>(), expected, "{text}");
        }
    }

    #[test]
    fn confines() {
        for (base, target, expected) in [
            ("", "a/b", Some("a/b")),
            ("", "./a//b/", Some("a/b")),
            ("", "a/../b", Some("b")),
            ("", "../a", None),
            ("", "a/../../b", None),
            ("", "/etc", None),
            ("bin", "../lib/a", Some("lib/a")),
            ("bin", "../../lib", None),
            ("", "a\0b", None),
        ] {
            assert_eq!(
                confine(RelativePath::new(base), target)
                    .as_deref()
                    .map(RelativePath::as_str),
                expected,
                "{base:?} {target:?}"
            );
        }
    }
}
