use std::io::Read;

/// What an entry in an archive is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EntryKind {
    File,
    Dir,
    /// A symbolic link, to a path relative to the directory of the entry.
    Symlink(String),
    /// Another name for an earlier file, by its path inside of the archive.
    Hardlink(String),
    /// Something which has no place in a package, such as a device.
    Unsupported,
}

/// An entry inside an archive.
pub trait Entry {
    /// The name of the entry exactly as stored, or a lossy version of it and
    /// `false` if it is not valid unicode.
    fn name(&self) -> (&str, bool);

    /// What the entry is.
    fn kind(&self) -> &EntryKind;

    /// The size of the entry in bytes.
    fn size(&self) -> u64;

    /// Unix permissions of the entry, if the archive records any.
    fn mode(&self) -> Option<u32>;

    /// Access the contents of the entry.
    fn reader(&mut self) -> &mut dyn Read;
}
