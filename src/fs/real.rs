use std::fs::{self, File, FileType, TryLockError};
use std::io;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use crate::capabilities::Capabilities;

use super::{DirEntry, Filesystem, Kind, Lock, Metadata, ReadFile, WriteFile};

/// The filesystem of the operating system.
#[derive(Debug, Default, Clone, Copy)]
pub struct RealFs;

fn kind(ty: FileType) -> Kind {
    if ty.is_symlink() {
        Kind::Symlink
    } else if ty.is_dir() {
        Kind::Dir
    } else if ty.is_file() {
        Kind::File
    } else {
        Kind::Other
    }
}

fn lock_file(path: &Path) -> io::Result<File> {
    File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(path)
}

#[cfg(any(target_os = "linux", target_os = "android", target_vendor = "apple"))]
fn exchange(a: &Path, b: &Path) -> io::Result<()> {
    use rustix::fs::{CWD, RenameFlags, renameat_with};
    use rustix::io::Errno;

    // Which one it is depends on if it is the kernel or the filesystem.
    const UNSUPPORTED: &[Errno] = &[Errno::INVAL, Errno::NOSYS, Errno::NOTSUP, Errno::OPNOTSUPP];

    renameat_with(CWD, a, CWD, b, RenameFlags::EXCHANGE).map_err(|e| {
        if UNSUPPORTED.contains(&e) {
            io::ErrorKind::Unsupported.into()
        } else {
            e.into()
        }
    })
}

#[cfg(not(any(target_os = "linux", target_os = "android", target_vendor = "apple")))]
fn exchange(_: &Path, _: &Path) -> io::Result<()> {
    Err(io::ErrorKind::Unsupported.into())
}

#[cfg(target_os = "linux")]
fn capabilities(path: &Path) -> io::Result<Capabilities> {
    use rustix::fs::getxattr;
    use rustix::io::Errno;

    const NAME: &str = "security.capability";
    /// The size of the largest one that there is.
    const SIZE: usize = 24;

    let mut data = [0; SIZE];

    match getxattr(path, NAME, &mut data[..]) {
        Ok(len) => Ok(Capabilities::from_file(data.get(..len).unwrap_or_default())),
        Err(Errno::NODATA | Errno::NOTSUP) => Ok(Capabilities::NONE),
        Err(e) => Err(e.into()),
    }
}

#[cfg(not(target_os = "linux"))]
fn capabilities(_: &Path) -> io::Result<Capabilities> {
    Ok(Capabilities::NONE)
}

impl Filesystem for RealFs {
    fn capabilities(&self, path: &Path) -> io::Result<Capabilities> {
        capabilities(path)
    }

    fn metadata(&self, path: &Path) -> io::Result<Metadata> {
        let metadata = fs::symlink_metadata(path)?;

        let nanos =
            |seconds: i64, nanos: i64| seconds.saturating_mul(1_000_000_000).saturating_add(nanos);

        Ok(Metadata {
            kind: kind(metadata.file_type()),
            size: metadata.len(),
            executable: metadata.permissions().mode() & 0o100 != 0,
            changed: nanos(metadata.ctime(), metadata.ctime_nsec()),
            modified: nanos(metadata.mtime(), metadata.mtime_nsec()),
            id: (metadata.dev(), metadata.ino()),
        })
    }

    fn read_link(&self, path: &Path) -> io::Result<PathBuf> {
        fs::read_link(path)
    }

    fn canonicalize(&self, path: &Path) -> io::Result<PathBuf> {
        // On macOS, `realpath(3)` can succeed on paths that traverse `..`
        // through a non-directory (or a symlink to one), whereas `stat(2)`
        // enforces `ENOTDIR` on every intermediate component.
        fs::metadata(path)?;
        fs::canonicalize(path)
    }

    fn read_dir(&self, path: &Path) -> io::Result<Vec<DirEntry>> {
        fs::read_dir(path)?
            .map(|entry| {
                let entry = entry?;

                Ok(DirEntry {
                    path: entry.path(),
                    kind: kind(entry.file_type()?),
                })
            })
            .collect()
    }

    fn create_dir_all(&self, path: &Path) -> io::Result<()> {
        fs::create_dir_all(path)
    }

    fn open(&self, path: &Path) -> io::Result<Box<dyn ReadFile>> {
        let file = File::open(path)?;

        // Opening a directory works, while reading from it does not.
        if file.metadata()?.is_dir() {
            return Err(io::ErrorKind::IsADirectory.into());
        }

        Ok(Box::new(file))
    }

    fn create(&self, path: &Path, executable: bool) -> io::Result<Box<dyn WriteFile>> {
        let file = File::options()
            .write(true)
            .create_new(true)
            .mode(if executable { 0o755 } else { 0o644 })
            .open(path)?;

        Ok(Box::new(file))
    }

    fn create_private(&self, path: &Path) -> io::Result<Box<dyn WriteFile>> {
        let file = File::options()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(path)?;

        Ok(Box::new(file))
    }

    fn symlink(&self, target: &Path, path: &Path) -> io::Result<()> {
        std::os::unix::fs::symlink(target, path)
    }

    fn hard_link(&self, original: &Path, path: &Path) -> io::Result<()> {
        fs::hard_link(original, path)
    }

    fn copy(&self, from: &Path, to: &Path) -> io::Result<()> {
        // What this uses replaces files, and writes through links.
        match fs::symlink_metadata(to) {
            Ok(..) => return Err(io::ErrorKind::AlreadyExists.into()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }

        if fs::metadata(from)?.is_dir() {
            return Err(io::ErrorKind::IsADirectory.into());
        }

        if let Err(e) = fs::copy(from, to) {
            // There is no use for only a part of it.
            _ = fs::remove_file(to);
            return Err(e);
        }

        Ok(())
    }

    fn rename(&self, from: &Path, to: &Path) -> io::Result<()> {
        fs::rename(from, to)
    }

    fn exchange(&self, a: &Path, b: &Path) -> io::Result<()> {
        exchange(a, b)
    }

    fn remove_file(&self, path: &Path) -> io::Result<()> {
        fs::remove_file(path)
    }

    fn remove_dir(&self, path: &Path) -> io::Result<()> {
        fs::remove_dir(path)
    }

    fn remove_dir_all(&self, path: &Path) -> io::Result<()> {
        fs::remove_dir_all(path)
    }

    fn try_lock(&self, path: &Path) -> io::Result<Option<Lock>> {
        let file = lock_file(path)?;

        match file.try_lock() {
            Ok(()) => Ok(Some(Box::new(file))),
            Err(TryLockError::WouldBlock) => Ok(None),
            Err(TryLockError::Error(e)) => Err(e),
        }
    }

    fn lock(&self, path: &Path) -> io::Result<Lock> {
        let file = lock_file(path)?;
        file.lock()?;
        Ok(Box::new(file))
    }
}
