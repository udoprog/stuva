use std::io::{self, Write};
use std::path::{Path, PathBuf};

use terrarium::unix::OpenOptionsExt;
use terrarium::{File, Filesystem, Kind, OpenOptions};

/// Treat something not being there as it having no value.
pub(crate) fn optional<T>(result: io::Result<T>) -> io::Result<Option<T>> {
    match result {
        Ok(value) => Ok(Some(value)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

/// Something in a directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Entry {
    pub(crate) path: PathBuf,
    pub(crate) kind: Kind,
}

/// List what is in a directory, in no particular order.
pub(crate) fn read_dir(fs: &Filesystem, path: &Path) -> io::Result<Vec<Entry>> {
    fs.read_dir(path)?
        .map(|entry| {
            let entry = entry?;
            let file_type = entry.file_type()?;

            let kind = if file_type.is_file() {
                Kind::File
            } else if file_type.is_dir() {
                Kind::Dir
            } else if file_type.is_symlink() {
                Kind::Symlink
            } else {
                Kind::Other
            };

            Ok(Entry {
                path: entry.path(),
                kind,
            })
        })
        .collect()
}

/// Remove a directory with everything in it. Programs can make directories which
/// even they can't write to, so those are made writable if they are in the way.
pub(crate) fn remove_dir_all(fs: &Filesystem, path: &Path) -> io::Result<()> {
    match fs.remove_dir_all(path) {
        Err(e) if e.kind() == io::ErrorKind::PermissionDenied => {
            // What this fails with says less than what it is done because of.
            if make_writable(fs, path).is_err() {
                return Err(e);
            }

            fs.remove_dir_all(path)
        }
        result => result,
    }
}

fn make_writable(fs: &Filesystem, path: &Path) -> io::Result<()> {
    let mut queue = vec![path.to_owned()];

    while let Some(dir) = queue.pop() {
        // Links are never followed.
        if fs.symlink_metadata(&dir)?.kind() != Kind::Dir {
            continue;
        }

        fs.set_mode(&dir, 0o700)?;
        let entries = read_dir(fs, &dir)?.into_iter();
        queue.extend(entries.filter(|e| e.kind == Kind::Dir).map(|e| e.path));
    }

    Ok(())
}

/// Create a file with no more than `mode`, less the umask, which fails if
/// there is something at the path.
fn create_with_mode(fs: &Filesystem, path: &Path, mode: u32) -> io::Result<File> {
    fs.open_with(
        path,
        OpenOptions::new().write(true).create_new(true).mode(mode),
    )
}

/// Create a file, executable by everyone or by nobody, which fails if there is
/// something at the path.
pub(crate) fn create(fs: &Filesystem, path: &Path, executable: bool) -> io::Result<File> {
    create_with_mode(fs, path, if executable { 0o755 } else { 0o644 })
}

/// Create a file readable and writable only by its owner (`0o600`), which
/// fails if there is something at the path.
pub(crate) fn create_private(fs: &Filesystem, path: &Path) -> io::Result<File> {
    create_with_mode(fs, path, 0o600)
}

/// Create a file with the given contents.
pub(crate) fn write_new(
    fs: &Filesystem,
    path: &Path,
    data: &[u8],
    executable: bool,
) -> io::Result<()> {
    let mut file = create(fs, path, executable)?;
    file.write_all(data)?;
    file.flush()
}

/// Nanosecond timestamps used by the persisted file snapshots.
pub(crate) trait MetadataTimes {
    fn changed_nanos(&self) -> i64;
    fn modified_nanos(&self) -> i64;
}
impl MetadataTimes for terrarium::Metadata {
    fn changed_nanos(&self) -> i64 {
        use terrarium::unix::MetadataExt;
        (i128::from(self.ctime()) * 1_000_000_000 + i128::from(self.ctime_nsec()))
            .clamp(i128::from(i64::MIN), i128::from(i64::MAX)) as i64
    }
    fn modified_nanos(&self) -> i64 {
        let time = self.modified().unwrap_or(std::time::UNIX_EPOCH);
        let nanos = match time.duration_since(std::time::UNIX_EPOCH) {
            Ok(duration) => duration.as_nanos() as i128,
            Err(error) => -(error.duration().as_nanos() as i128),
        };
        nanos.clamp(i128::from(i64::MIN), i128::from(i64::MAX)) as i64
    }
}

#[cfg(test)]
mod removing_tests {
    use std::fs;
    use std::os::unix::fs::{PermissionsExt, symlink};

    use terrarium::Real;

    /// Only the actual file system refuses this.
    #[test]
    fn directories_which_are_not_writable() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().join("cache");
        let other = temp.path().join("other");
        let mode = |mode| fs::Permissions::from_mode(mode);

        fs::create_dir_all(dir.join("module/inner")).unwrap();
        fs::write(dir.join("module/inner/file"), "").unwrap();
        fs::create_dir(&other).unwrap();
        fs::write(other.join("file"), "").unwrap();
        fs::set_permissions(&other, mode(0o555)).unwrap();
        symlink(&other, dir.join("module/link")).unwrap();

        for path in ["module/inner", "module"] {
            fs::set_permissions(dir.join(path), mode(0o555)).unwrap();
        }

        super::remove_dir_all(&Real.into(), &dir).unwrap();
        assert!(!dir.exists());

        // What is linked to is not touched.
        assert!(other.join("file").exists());
        let found = fs::metadata(&other).unwrap().permissions().mode();
        assert_eq!(found & 0o777, 0o555);
        fs::set_permissions(&other, mode(0o755)).unwrap();
    }
}

#[cfg(test)]
mod timestamp_tests {
    use super::MetadataTimes;
    use std::time::{Duration, UNIX_EPOCH};
    use terrarium::{FileTimes, Memory};

    #[test]
    fn snapshot_timestamps_keep_signed_nanoseconds() {
        let fs = Memory::new();
        fs.put("/file", b"data").unwrap();
        for nanos in [-1_234_567_890_i64, 0, 1_234_567_890] {
            let duration = Duration::from_nanos(nanos.unsigned_abs());
            let time = if nanos < 0 {
                UNIX_EPOCH - duration
            } else {
                UNIX_EPOCH + duration
            };
            fs.set_times("/file", FileTimes::new().set_modified(time))
                .unwrap();
            assert_eq!(fs.metadata("/file").unwrap().modified_nanos(), nanos);
        }
    }
}
