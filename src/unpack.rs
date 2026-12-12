//! Unpacking archives, and telling if anything has changed since.

use std::collections::{BTreeMap, HashMap};
use std::fs::{self, File};
use std::io::{ErrorKind, Read, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow, bail};
use relative_path::{RelativePath, RelativePathBuf};
use xxhash_rust::xxh3::Xxh3;

use crate::archive::Archive;
use crate::db::{Checksum, FileRow};
use crate::tree::{NodeKind, Tree};

/// Unpack an archive into `dest`, which must not exist.
///
/// The tree must come from the same archive, and have nothing rejected from it.
pub fn unpack(
    archive: Archive,
    path: &Path,
    tree: &Tree,
    dest: &Path,
    progress: &dyn Fn(u64),
) -> Result<Vec<FileRow>> {
    if let Some((name, reason)) = tree.rejected.first() {
        bail!("{name} can't be unpacked, {reason}");
    }

    let create =
        |dir: &Path| fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()));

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

    archive.read(path, &mut |entry| {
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

            fs::hard_link(target.to_path(dest), &to)
                .with_context(|| format!("creating {}", to.display()))?;

            FileRow {
                path: path.as_str().to_owned(),
                ..row
            }
        } else {
            // Never follows links, or replaces anything.
            let mut file = File::options()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&to)
                .with_context(|| format!("creating {}", to.display()))?;

            let (size, checksum) = copy(entry.reader(), &mut file, progress)
                .with_context(|| format!("unpacking {path}"))?;

            file.set_permissions(fs::Permissions::from_mode(if node.executable {
                0o755
            } else {
                0o644
            }))
            .with_context(|| format!("setting permissions of {}", to.display()))?;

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

        std::os::unix::fs::symlink(target, &to)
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
    let root = dest
        .canonicalize()
        .with_context(|| format!("reading {}", dest.display()))?;

    for (path, _) in links {
        if let Ok(real) = path.to_path(dest).canonicalize()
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

/// Compare what is in a directory to what was unpacked to it.
pub fn compare(
    dir: &Path,
    rows: &[FileRow],
    progress: &dyn Fn(u64),
) -> Result<Vec<(String, Change)>> {
    let mut changes = Vec::new();

    for row in rows {
        let path = RelativePath::new(&row.path).to_path(dir);

        if let Some(change) =
            compare_one(&path, row).with_context(|| format!("reading {}", path.display()))?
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
        let entries = match fs::read_dir(&next) {
            Ok(entries) => entries,
            Err(e) if e.kind() == ErrorKind::NotFound => continue,
            Err(e) => return Err(e).with_context(|| format!("reading {}", next.display())),
        };

        for entry in entries {
            let entry = entry.with_context(|| format!("reading {}", next.display()))?;
            let path = entry.path();

            // Does not follow links.
            if entry
                .file_type()
                .with_context(|| format!("reading {}", path.display()))?
                .is_dir()
            {
                queue.push(path);
            } else if !known.contains(&path) {
                let path = path.strip_prefix(dir).unwrap_or(&path);
                changes.push((path.to_string_lossy().into_owned(), Change::Added));
            }
        }
    }

    changes.sort_by(|(a, _), (b, _)| a.cmp(b));
    Ok(changes)
}

fn compare_one(path: &PathBuf, row: &FileRow) -> std::io::Result<Option<Change>> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        // The latter is when a directory was replaced with something else.
        Err(e) if matches!(e.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => {
            return Ok(Some(Change::Missing));
        }
        Err(e) => return Err(e),
    };

    let same = if let Some(target) = &row.target {
        metadata.is_symlink() && fs::read_link(path)? == Path::new(target)
    } else {
        // Calculating the checksum is the expensive part, so leave it for
        // last.
        metadata.is_file()
            && i64::try_from(metadata.len()) == Ok(row.size)
            && (metadata.permissions().mode() & 0o100 != 0) == row.executable
            && Some(copy(&mut File::open(path)?, &mut std::io::sink(), &|_| {})?.1) == row.checksum
    };

    Ok((!same).then_some(Change::Modified))
}
