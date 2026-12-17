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
pub(crate) fn read_dir(fs: &dyn Filesystem, path: &Path) -> io::Result<Vec<Entry>> {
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

/// Create a file with no more than `mode`, less the umask, which fails if
/// there is something at the path.
fn create_with_mode(fs: &dyn Filesystem, path: &Path, mode: u32) -> io::Result<File> {
    fs.open_with(
        path,
        OpenOptions::new().write(true).create_new(true).mode(mode),
    )
}

/// Create a file, executable by everyone or by nobody, which fails if there is
/// something at the path.
pub(crate) fn create(fs: &dyn Filesystem, path: &Path, executable: bool) -> io::Result<File> {
    create_with_mode(fs, path, if executable { 0o755 } else { 0o644 })
}

/// Create a file readable and writable only by its owner (`0o600`), which
/// fails if there is something at the path.
pub(crate) fn create_private(fs: &dyn Filesystem, path: &Path) -> io::Result<File> {
    create_with_mode(fs, path, 0o600)
}

/// Create a file with the given contents.
pub(crate) fn write_new(
    fs: &dyn Filesystem,
    path: &Path,
    data: &[u8],
    executable: bool,
) -> io::Result<()> {
    let mut file = create(fs, path, executable)?;
    file.write_all(data)?;
    file.flush()
}
