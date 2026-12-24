//! Unpacking archives, and telling if anything has changed since.

use crate::fs::MetadataTimes;

use std::collections::{BTreeMap, HashMap};
use std::io::{self, ErrorKind, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use because::Context;
use relative_path::{RelativePath, RelativePathBuf};
use terrarium::unix::MetadataExt;
use terrarium::unix::PermissionsExt;
use terrarium::{Elsewhere, Filesystem, Permissions, Staged};
use xxhash_rust::xxh3::Xxh3;

use crate::archive::Selection;
use crate::db::{Checksum, FileRow};
use crate::error::{Error, Message, Result, fail};
use crate::tree::{NodeKind, Tree};

/// The size of the largest file to hold on to when unpacking without writing
/// anything, and how much to hold on to in total.
const HELD: (u64, u64) = (1 << 20, 1 << 26);

/// Unpack an archive into `dest`, which must not exist.
///
/// The tree must come from the same archive, and have nothing rejected from it.
/// If `fs` only is `staged` then what is in large files is left in the archive.
pub fn unpack(
    fs: &Filesystem,
    staged: Option<&Staged>,
    selection: Selection,
    path: &Path,
    tree: &Tree,
    dest: &Path,
    progress: &dyn Fn(u64),
) -> Result<Vec<FileRow>> {
    if let Some((name, reason)) = tree.rejected.first() {
        fail!(Message::CantUnpack {
            name: name.clone(),
            reason
        });
    }

    let create = |dir: &Path| {
        fs.create_dir_all(dir).with_context(|| Message::Creating {
            path: dir.to_owned(),
        })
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
    let mut left = HELD.1;
    let archive = path;

    selection.read(fs, archive, &mut |entry| {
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
                .with_context(|| Message::LinksToNothing {
                    path: path.to_owned(),
                    target: target.clone(),
                })?;

            fs.hard_link(target.to_path(dest), &to)
                .with_context(|| Message::Creating {
                    path: to.to_owned(),
                })?;

            FileRow {
                path: path.as_str().to_owned(),
                ..row
            }
        } else {
            let creating = || Message::Creating {
                path: to.to_owned(),
            };
            let unpacking = || Message::Unpacking {
                path: path.to_owned(),
            };

            // Never follows links, or replaces anything.
            let (size, checksum) = match staged {
                None => {
                    let mut file =
                        crate::fs::create(fs, &to, node.executable).with_context(creating)?;
                    copy(entry.reader(), &mut file, progress).with_context(unpacking)?
                }
                Some(staged) => {
                    let mut held = Held {
                        data: Some(Vec::new()),
                        most: HELD.0.min(left),
                    };

                    let (size, checksum) =
                        copy(entry.reader(), &mut held, progress).with_context(unpacking)?;

                    let read: Elsewhere = match held.data {
                        Some(data) => {
                            left = left.saturating_sub(size);
                            Arc::new(move || Ok(data.clone()))
                        }
                        None => read_later(
                            Arc::new(staged.base().clone()),
                            selection,
                            archive.to_owned(),
                            at,
                        ),
                    };

                    staged.create_from(&to, size, read).with_context(creating)?;

                    if node.executable {
                        staged
                            .set_permissions(&to, Permissions::from_mode(0o755))
                            .with_context(creating)?;
                    }

                    (size, checksum)
                }
            };

            FileRow {
                path: path.as_str().to_owned(),
                size: i64::try_from(size)
                    .ok()
                    .with_context(|| Message::TooLarge {
                        path: path.to_owned(),
                    })?,
                executable: node.executable,
                checksum: Some(checksum),
                target: None,
            }
        };

        rows.insert(path.to_owned(), row);
        Ok::<_, Error>(())
    })?;

    if rows.len() != entries.len() {
        fail!(Message::ArchiveChanged);
    }

    // Links come last so that nothing is ever written through one.
    for &(path, target) in &links {
        let to = path.to_path(dest);

        if let Some(parent) = to.parent() {
            create(parent)?;
        }

        fs.symlink(Path::new(target), &to)
            .with_context(|| Message::Creating {
                path: to.to_owned(),
            })?;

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
    let root = fs.canonicalize(dest).with_context(|| Message::Reading {
        path: dest.to_owned(),
    })?;

    for (path, _) in links {
        if let Ok(real) = fs.canonicalize(path.to_path(dest))
            && !real.starts_with(&root)
        {
            fail!(Message::LinksOutside {
                path: path.to_owned()
            });
        }
    }

    Ok(rows.into_values().collect())
}

/// Holds on to what is written to it, until that is too much.
struct Held {
    data: Option<Vec<u8>>,
    most: u64,
}

impl Write for Held {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if let Some(data) = &mut self.data {
            let size = data.len().saturating_add(buf.len());

            if u64::try_from(size).is_ok_and(|size| size <= self.most) {
                data.extend_from_slice(buf);
            } else {
                self.data = None;
            }
        }

        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Read an entry of an archive once it is needed, by its position.
fn read_later(
    fs: Arc<Filesystem>,
    selection: Selection,
    archive: PathBuf,
    position: usize,
) -> Elsewhere {
    Arc::new(move || {
        let mut index = 0;
        let mut found = None;

        selection
            .read(&fs, &archive, &mut |entry| {
                if index == position {
                    let mut data = Vec::new();
                    entry
                        .reader()
                        .read_to_end(&mut data)
                        .context(Message::ReadingArchive)?;
                    found = Some(data);
                }

                index += 1;
                Ok::<_, Error>(())
            })
            .map_err(|e| io::Error::other(format!("{e:#}")))?;

        found.ok_or_else(|| ErrorKind::NotFound.into())
    })
}

/// Test if the files in an archive are those of an install, going by what was
/// stored about them when it was unpacked.
pub fn has_files(
    fs: &Filesystem,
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
            let (_, checksum) =
                copy(entry.reader(), &mut io::sink(), progress).with_context(|| {
                    Message::Reading {
                        path: PathBuf::from(path.as_str()),
                    }
                })?;

            same = installed.remove(path.as_str()) == Some(checksum);
        }

        Ok::<_, Error>(())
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
pub fn unpacked_at(fs: &Filesystem, dir: &Path, rows: &[FileRow]) -> Result<i64> {
    let mut last = 0;

    for row in rows.iter().filter(|row| row.checksum.is_some()) {
        let path = RelativePath::new(&row.path).to_path(dir);

        let metadata = fs
            .symlink_metadata(&path)
            .with_context(|| Message::Reading {
                path: path.to_owned(),
            })?;

        last = last.max(metadata.changed_nanos());
    }

    Ok(last)
}

/// Whether what is at a path is the same as something that was unpacked.
pub fn is_unpacked(fs: &Filesystem, path: &Path, row: &FileRow) -> Result<bool> {
    is_row(fs, path, row).with_context(|| Message::Reading {
        path: path.to_owned(),
    })
}

fn is_row(fs: &Filesystem, path: &Path, row: &FileRow) -> std::io::Result<bool> {
    let metadata = match fs.symlink_metadata(path) {
        Ok(metadata) => metadata,
        // The latter is when a directory was replaced with something else.
        Err(e) if matches!(e.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => {
            return Ok(false);
        }
        Err(e) => return Err(e),
    };

    if let Some(target) = &row.target {
        return Ok(metadata.is_symlink() && fs.read_link(path)? == Path::new(target));
    }

    // Calculating the checksum is the expensive part, so leave it for last.
    Ok(metadata.is_file()
        && i64::try_from(metadata.len()) == Ok(row.size)
        && metadata.executable() == row.executable
        && Some(read(fs, path)?.1) == row.checksum)
}

/// Get the size and the checksum of a file.
pub fn read(fs: &Filesystem, path: &Path) -> std::io::Result<(u64, Checksum)> {
    copy(&mut fs.open(path)?, &mut std::io::sink(), &|_| {})
}

/// Whether there is the same thing at both paths.
pub fn is_same(fs: &Filesystem, a: &Path, b: &Path) -> std::io::Result<bool> {
    let (x, y) = (fs.symlink_metadata(a)?, fs.symlink_metadata(b)?);

    if x.is_symlink() && y.is_symlink() {
        return Ok(fs.read_link(a)? == fs.read_link(b)?);
    }

    Ok(x.is_file()
        && y.is_file()
        && (x.id() == y.id() || (x.len() == y.len() && read(fs, a)? == read(fs, b)?)))
}
