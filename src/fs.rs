//! The filesystem, which everything that stuva does goes through.
//!
//! What is used outside of tests is [`RealFs`]. [`MemoryFs`] behaves the same
//! without touching anything, which is verified by running the same tests
//! against both of them. [`StagedFs`] goes on top of either, and holds on to
//! changes until they are applied.

mod memory;
mod real;
mod staged;
#[cfg(test)]
mod tests;

use std::any::Any;
use std::io::{self, Read, Seek, Write};
use std::path::{Path, PathBuf};

use crate::capabilities::Capabilities;

pub use self::memory::MemoryFs;
pub use self::real::RealFs;
pub use self::staged::{
    ApplyError, Change, ChangeKind, Contents, Elsewhere, Operation, Reason, StagedFs,
};

/// A file which is open for reading.
pub trait ReadFile: Read + Seek + Send {}
impl<T> ReadFile for T where T: Read + Seek + Send {}

/// A file which is open for writing.
pub trait WriteFile: Write + Send {}
impl<T> WriteFile for T where T: Write + Send {}

/// Holds a lock for as long as it is kept around.
pub type Lock = Box<dyn Any + Send>;

/// What something in a filesystem is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    File,
    Dir,
    Symlink,
    /// Such as a socket or a device.
    Other,
}

/// What is known about something in a filesystem.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Metadata {
    pub kind: Kind,
    /// The size of a file in bytes, which means nothing for anything else.
    pub size: u64,
    /// Whether the owner of a file is allowed to execute it.
    pub executable: bool,
    /// When anything about a file was last changed, in nanoseconds since the
    /// Unix epoch. This goes by the clock and not by what programs claim, so it
    /// can't be set to something else. Means nothing for anything but a file.
    pub changed: i64,
    /// When the contents of a file were last changed, like `changed`. Giving it
    /// another name or taking one away does not count, but programs can set it
    /// to anything.
    pub modified: i64,
    /// The same for every name of a file, and different from that of any other
    /// one: what it is on, and which one it is there.
    pub id: (u64, u64),
}

/// Something in a directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirEntry {
    pub path: PathBuf,
    pub kind: Kind,
}

/// A filesystem.
///
/// Everything here blocks, so it is to be used from a thread where that is
/// fine.
///
/// Unless mentioned, symbolic links are followed everywhere except for in the
/// last component of a path. Errors are the same as those of [`std::fs`].
pub trait Filesystem: Send + Sync + 'static {
    /// Look up what is at a path. This does not follow symbolic links.
    fn metadata(&self, path: &Path) -> io::Result<Metadata>;

    /// Read where a symbolic link leads.
    fn read_link(&self, path: &Path) -> io::Result<PathBuf>;

    /// Determine the path of something without any symbolic links in it.
    fn canonicalize(&self, path: &Path) -> io::Result<PathBuf>;

    /// List what is in a directory, in no particular order.
    fn read_dir(&self, path: &Path) -> io::Result<Vec<DirEntry>>;

    /// The capabilities that a program gets by running a file, following symbolic
    /// links. There are none if the filesystem does not know of such things.
    fn capabilities(&self, path: &Path) -> io::Result<Capabilities>;

    /// Create a directory and everything leading up to it, unless they are
    /// already there.
    fn create_dir_all(&self, path: &Path) -> io::Result<()>;

    /// Open a file, following symbolic links.
    fn open(&self, path: &Path) -> io::Result<Box<dyn ReadFile>>;

    /// Create a file, which fails if there is something at the path.
    fn create(&self, path: &Path, executable: bool) -> io::Result<Box<dyn WriteFile>>;

    /// Create a file readable and writable only by its owner (`0o600`), which
    /// fails if there is something at the path.
    fn create_private(&self, path: &Path) -> io::Result<Box<dyn WriteFile>> {
        self.create(path, false)
    }

    /// Create a symbolic link at `path` which leads to `target`.
    fn symlink(&self, target: &Path, path: &Path) -> io::Result<()>;

    /// Create another name at `path` for the file at `original`.
    fn hard_link(&self, original: &Path, path: &Path) -> io::Result<()>;

    /// Copy the file at `from` to `to`, which fails if there is something at that
    /// path. The data is shared between them if the filesystem can.
    fn copy(&self, from: &Path, to: &Path) -> io::Result<()>;

    /// Move something, replacing a file or a symbolic link at `to`.
    fn rename(&self, from: &Path, to: &Path) -> io::Result<()>;

    /// Swap what is at two paths in one go. This is [`Unsupported`] if the
    /// filesystem can't.
    ///
    /// [`Unsupported`]: io::ErrorKind::Unsupported
    fn exchange(&self, a: &Path, b: &Path) -> io::Result<()>;

    /// Remove a file or a symbolic link.
    fn remove_file(&self, path: &Path) -> io::Result<()>;

    /// Remove an empty directory.
    fn remove_dir(&self, path: &Path) -> io::Result<()>;

    /// Remove a directory and everything in it.
    fn remove_dir_all(&self, path: &Path) -> io::Result<()>;

    /// Lock a file, which is created if it is missing. This is `None` if it is
    /// already locked.
    fn try_lock(&self, path: &Path) -> io::Result<Option<Lock>>;

    /// Lock a file, waiting for as long as it takes.
    fn lock(&self, path: &Path) -> io::Result<Lock>;
}

impl dyn Filesystem {
    /// Read an entire file.
    pub fn read(&self, path: &Path) -> io::Result<Vec<u8>> {
        let mut out = Vec::new();
        self.open(path)?.read_to_end(&mut out)?;
        Ok(out)
    }

    /// Read an entire file as text.
    pub fn read_to_string(&self, path: &Path) -> io::Result<String> {
        let mut out = String::new();
        self.open(path)?.read_to_string(&mut out)?;
        Ok(out)
    }

    /// Create a file with the given contents.
    pub fn write_new(&self, path: &Path, data: &[u8], executable: bool) -> io::Result<()> {
        let mut file = self.create(path, executable)?;
        file.write_all(data)?;
        file.flush()
    }
}

/// Treat something not being there as it having no value.
pub(crate) fn optional<T>(result: io::Result<T>) -> io::Result<Option<T>> {
    match result {
        Ok(value) => Ok(Some(value)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}
