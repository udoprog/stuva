//! Unpacking archives, and telling if anything has changed since.

use std::collections::{BTreeMap, HashMap};
use std::io::{self, ErrorKind, Read, Write};
use std::path::Path;

use anyhow::{Context, Result, anyhow, bail};
use relative_path::{RelativePath, RelativePathBuf};
use xxhash_rust::xxh3::Xxh3;

use crate::archive::Selection;
use crate::db::{Checksum, FileRow};
use crate::fs::{Filesystem, Kind};
use crate::tree::{NodeKind, Tree};

/// Unpack an archive into `dest`, which must not exist.
///
/// The tree must come from the same archive, and have nothing rejected from it.
pub fn unpack(
    fs: &dyn Filesystem,
    selection: Selection,
    path: &Path,
    tree: &Tree,
    dest: &Path,
    progress: &dyn Fn(u64),
) -> Result<Vec<FileRow>> {
    if let Some((name, reason)) = tree.rejected.first() {
        bail!("{name} can't be unpacked, {reason}");
    }

    let create = |dir: &Path| {
        fs.create_dir_all(dir)
            .with_context(|| format!("creating {}", dir.display()))
    };

    create(dest)?;

    let mut entries = HashMap::new();
    let mut links = Vec::new();

    for (path, node) in tree.iter() {
        match &node.kind {
            NodeKind::Dir => create(&path.to_path(dest))?,
            NodeKind::Symlink(target) => links.push((path, target)),
            NodeKind::File(..) | NodeKind::Hardlink(..) => {
                entries.insert(node.index, (path, node));
            }
        }
    }

    let mut rows = BTreeMap::<RelativePathBuf, FileRow>::new();
    let mut index = 0;

    selection.read(fs, path, &mut |entry| {
        let at = index;
        index += 1;

        let Some(&(path, node)) = entries.get(&at) else {
            return Ok(());
        };

        let to = path.to_path(dest);

        if let Some(parent) = to.parent() {
            create(parent)?;
        }

        let row = if let NodeKind::Hardlink(target) = &node.kind {
            let row = rows
                .get(target)
                .cloned()
                .ok_or_else(|| anyhow!("{path} links to {target}, which is not there"))?;

            fs.hard_link(&target.to_path(dest), &to)
                .with_context(|| format!("creating {}", to.display()))?;

            FileRow {
                path: path.as_str().to_owned(),
                ..row
            }
        } else {
            // Never follows links, or replaces anything.
            let mut file = fs
                .create(&to, node.executable)
                .with_context(|| format!("creating {}", to.display()))?;

            let (size, checksum) = copy(entry.reader(), &mut file, progress)
                .with_context(|| format!("unpacking {path}"))?;

            FileRow {
                path: path.as_str().to_owned(),
                size: i64::try_from(size)?,
                executable: node.executable,
                checksum: Some(checksum),
                target: None,
            }
        };

        rows.insert(path.to_owned(), row);
        Ok::<_, anyhow::Error>(())
    })?;

    if rows.len() != entries.len() {
        bail!("the archive changed while it was being unpacked");
    }

    // Links come last so that nothing is ever written through one.
    for &(path, target) in &links {
        let to = path.to_path(dest);

        if let Some(parent) = to.parent() {
            create(parent)?;
        }

        fs.symlink(Path::new(target), &to)
            .with_context(|| format!("creating {}", to.display()))?;

        rows.insert(
            path.to_owned(),
            FileRow {
                path: path.as_str().to_owned(),
                size: 0,
                executable: false,
                checksum: None,
                target: Some(target.clone()),
            },
        );
    }

    // Where links lead has been checked by name, but links through other links
    // can still end up somewhere else.
    let root = fs
        .canonicalize(dest)
        .with_context(|| format!("reading {}", dest.display()))?;

    for (path, _) in links {
        if let Ok(real) = fs.canonicalize(&path.to_path(dest))
            && !real.starts_with(&root)
        {
            bail!("{path} links to something outside of the archive");
        }
    }

    Ok(rows.into_values().collect())
}

/// Test if the files in an archive are those of an install, going by what was
/// stored about them when it was unpacked.
pub fn has_files(
    fs: &dyn Filesystem,
    selection: Selection,
    path: &Path,
    tree: &Tree,
    files: &[FileRow],
    progress: &dyn Fn(u64),
) -> Result<bool> {
    let mut installed = files
        .iter()
        .filter_map(|row| Some((row.path.as_str(), row.checksum?)))
        .collect::<HashMap<_, _>>();

    let entries = tree
        .iter()
        .filter(|(_, node)| matches!(node.kind, NodeKind::File(..)))
        .map(|(path, node)| (node.index, path))
        .collect::<HashMap<_, _>>();

    let mut index = 0;
    let mut same = true;

    selection.read(fs, path, &mut |entry| {
        let at = index;
        index += 1;

        if let Some(path) = entries.get(&at).filter(|_| same) {
            let (_, checksum) = copy(entry.reader(), &mut io::sink(), progress)
                .with_context(|| format!("reading {path}"))?;

            same = installed.remove(path.as_str()) == Some(checksum);
        }

        Ok::<_, anyhow::Error>(())
    })?;

    Ok(same && installed.is_empty())
}

fn copy(
    from: &mut dyn Read,
    to: &mut dyn Write,
    progress: &dyn Fn(u64),
) -> std::io::Result<(u64, Checksum)> {
    let mut hasher = Xxh3::new();
    let mut buf = vec![0; 1 << 16];
    let mut size = 0;

    loop {
        let n = match from.read(&mut buf) {
            Ok(n) => n,
            Err(e) if e.kind() == ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        };

        let Some(chunk) = buf.get(..n).filter(|chunk| !chunk.is_empty()) else {
            break;
        };

        to.write_all(chunk)?;
        hasher.update(chunk);
        size += n as u64;
        progress(n as u64);
    }

    Ok((size, hasher.digest128().to_be_bytes()))
}

/// Calculate the checksum of some data.
pub fn checksum(data: &[u8]) -> Checksum {
    xxhash_rust::xxh3::xxh3_128(data).to_be_bytes()
}

/// How something differs from what was in the archive.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Change {
    Missing,
    Modified,
    /// Not from the archive.
    Added,
}

impl Change {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Missing => "missing",
            Self::Modified => "modified",
            Self::Added => "added",
        }
    }
}

/// When the last of some files that were just unpacked was, by the same clock
/// as what is done to them later.
pub fn unpacked_at(fs: &dyn Filesystem, dir: &Path, rows: &[FileRow]) -> Result<i64> {
    let mut last = 0;

    for row in rows.iter().filter(|row| row.checksum.is_some()) {
        let path = RelativePath::new(&row.path).to_path(dir);

        let metadata = fs
            .metadata(&path)
            .with_context(|| format!("reading {}", path.display()))?;

        last = last.max(metadata.changed);
    }

    Ok(last)
}

/// Whether what is at a path is the same as something that was unpacked.
pub fn is_unpacked(fs: &dyn Filesystem, path: &Path, row: &FileRow) -> Result<bool> {
    is_row(fs, path, row).with_context(|| format!("reading {}", path.display()))
}

fn is_row(fs: &dyn Filesystem, path: &Path, row: &FileRow) -> std::io::Result<bool> {
    let metadata = match fs.metadata(path) {
        Ok(metadata) => metadata,
        // The latter is when a directory was replaced with something else.
        Err(e) if matches!(e.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => {
            return Ok(false);
        }
        Err(e) => return Err(e),
    };

    if let Some(target) = &row.target {
        return Ok(metadata.kind == Kind::Symlink && fs.read_link(path)? == Path::new(target));
    }

    // Calculating the checksum is the expensive part, so leave it for last.
    Ok(metadata.kind == Kind::File
        && i64::try_from(metadata.size) == Ok(row.size)
        && metadata.executable == row.executable
        && Some(read(fs, path)?.1) == row.checksum)
}

/// Get the size and the checksum of a file.
pub fn read(fs: &dyn Filesystem, path: &Path) -> std::io::Result<(u64, Checksum)> {
    copy(&mut fs.open(path)?, &mut std::io::sink(), &|_| {})
}

/// Whether there is the same thing at both paths.
pub fn is_same(fs: &dyn Filesystem, a: &Path, b: &Path) -> std::io::Result<bool> {
    let (x, y) = (fs.metadata(a)?, fs.metadata(b)?);

    Ok(match (x.kind, y.kind) {
        (Kind::Symlink, Kind::Symlink) => fs.read_link(a)? == fs.read_link(b)?,
        (Kind::File, Kind::File) => {
            x.id == y.id || (x.size == y.size && read(fs, a)? == read(fs, b)?)
        }
        _ => false,
    })
}
