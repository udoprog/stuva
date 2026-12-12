//! Unpacking archives, and telling if anything has changed since.

use std::collections::{BTreeMap, HashMap};
use std::io::{ErrorKind, Read, Write};
use std::path::Path;

use anyhow::{Context, Result, anyhow, bail};
use relative_path::{RelativePath, RelativePathBuf};
use xxhash_rust::xxh3::Xxh3;

use crate::archive::Archive;
use crate::db::{Checksum, FileRow};
use crate::fs::{Filesystem, Kind, optional};
use crate::tree::{NodeKind, Tree};

/// Unpack an archive into `dest`, which must not exist.
///
/// The tree must come from the same archive, and have nothing rejected from it.
pub fn unpack(
    fs: &dyn Filesystem,
    archive: Archive,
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

    archive.read(fs, path, &mut |entry| {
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

/// Compare what is in a directory to what was unpacked to it.
///
/// Files which have not been touched since `unpacked_at` are not read, so this
/// is fast but goes by the clock. Without it, all of them are.
pub fn compare(
    fs: &dyn Filesystem,
    dir: &Path,
    rows: &[FileRow],
    unpacked_at: Option<i64>,
    progress: &dyn Fn(u64),
) -> Result<Vec<(String, Change)>> {
    let mut changes = Vec::new();

    for row in rows {
        let path = RelativePath::new(&row.path).to_path(dir);

        if let Some(change) = compare_one(fs, &path, row, unpacked_at)
            .with_context(|| format!("reading {}", path.display()))?
        {
            changes.push((row.path.clone(), change));
        }

        progress(u64::try_from(row.size).unwrap_or_default());
    }

    let known = rows
        .iter()
        .map(|row| RelativePath::new(&row.path).to_path(dir))
        .collect::<std::collections::HashSet<_>>();

    let mut queue = vec![dir.to_owned()];

    while let Some(next) = queue.pop() {
        let entries = optional(fs.read_dir(&next))
            .with_context(|| format!("reading {}", next.display()))?
            .unwrap_or_default();

        for entry in entries {
            // Does not follow links.
            if entry.kind == Kind::Dir {
                queue.push(entry.path);
            } else if !known.contains(&entry.path) {
                let path = entry.path.strip_prefix(dir).unwrap_or(&entry.path);
                changes.push((path.to_string_lossy().into_owned(), Change::Added));
            }
        }
    }

    changes.sort_by(|(a, _), (b, _)| a.cmp(b));
    Ok(changes)
}

/// Whether what is at a path is the same as something that was unpacked.
pub fn is_unpacked(fs: &dyn Filesystem, path: &Path, row: &FileRow) -> Result<bool> {
    let change =
        compare_one(fs, path, row, None).with_context(|| format!("reading {}", path.display()))?;

    Ok(change.is_none())
}

/// Whether there is the same thing at both paths.
pub fn is_same(fs: &dyn Filesystem, a: &Path, b: &Path) -> std::io::Result<bool> {
    let (x, y) = (fs.metadata(a)?, fs.metadata(b)?);

    Ok(match (x.kind, y.kind) {
        (Kind::Symlink, Kind::Symlink) => fs.read_link(a)? == fs.read_link(b)?,
        (Kind::File, Kind::File) => {
            x.size == y.size
                && copy(&mut fs.open(a)?, &mut std::io::sink(), &|_| {})?
                    == copy(&mut fs.open(b)?, &mut std::io::sink(), &|_| {})?
        }
        _ => false,
    })
}

fn compare_one(
    fs: &dyn Filesystem,
    path: &Path,
    row: &FileRow,
    unpacked_at: Option<i64>,
) -> std::io::Result<Option<Change>> {
    let metadata = match fs.metadata(path) {
        Ok(metadata) => metadata,
        // The latter is when a directory was replaced with something else.
        Err(e) if matches!(e.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => {
            return Ok(Some(Change::Missing));
        }
        Err(e) => return Err(e),
    };

    let same = if let Some(target) = &row.target {
        metadata.kind == Kind::Symlink && fs.read_link(path)? == Path::new(target)
    } else {
        // Calculating the checksum is the expensive part, so leave it for
        // last.
        metadata.kind == Kind::File
            && i64::try_from(metadata.size) == Ok(row.size)
            && metadata.executable == row.executable
            && (unpacked_at.is_some_and(|at| metadata.changed < at)
                || Some(copy(&mut fs.open(path)?, &mut std::io::sink(), &|_| {})?.1)
                    == row.checksum)
    };

    Ok((!same).then_some(Change::Modified))
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::{Change, checksum, compare, unpacked_at};
    use crate::db::FileRow;
    use crate::fs::MemoryFs;

    #[test]
    fn only_reads_what_was_touched() {
        let fs = MemoryFs::new();
        let dir = Path::new("/dir");

        let rows = ["a", "b"].map(|path| {
            fs.put(dir.join(path), b"one").unwrap();

            FileRow {
                path: path.to_owned(),
                size: 3,
                executable: false,
                checksum: Some(checksum(b"one")),
                target: None,
            }
        });

        let at = unpacked_at(&fs, dir, &rows).unwrap();
        let changes = |at| compare(&fs, dir, &rows, at, &|_| {}).unwrap();
        assert_eq!(changes(Some(at)), []);

        fs.put(dir.join("a"), b"two").unwrap();
        fs.put(dir.join("b"), b"three").unwrap();
        fs.put(dir.join("c"), b"new").unwrap();

        let all = [
            (String::from("a"), Change::Modified),
            (String::from("b"), Change::Modified),
            (String::from("c"), Change::Added),
        ];

        assert_eq!(changes(None), all);
        assert_eq!(changes(Some(at)), all);

        // The size tells without having to read it.
        assert_eq!(changes(Some(i64::MAX)), all[1..]);
    }
}
