//! A single abstraction over the archive formats stuva can read.

mod entry;
mod error;
mod tar_gz;
mod zip;

use core::fmt;

use std::io::Read;
use std::path::Path;

use crate::fs::Filesystem;

pub use self::entry::{Entry, EntryKind};
pub use self::error::Error;
use self::error::Kind;

type Result<T, E = Error> = core::result::Result<T, E>;

/// The type of an archive.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Archive {
    TarGz,
    Zip,
}

/// File extensions of the archives which are supported.
const EXTS: &[(&str, Archive)] = &[
    (".tar.gz", Archive::TarGz),
    (".tgz", Archive::TarGz),
    (".zip", Archive::Zip),
];

impl Archive {
    /// Split a file name into its stem and the archive type its extension
    /// names, ignoring ASCII case.
    pub fn split_name(name: &str) -> Option<(&str, Self)> {
        EXTS.iter().find_map(|&(ext, archive)| {
            let at = name.len().checked_sub(ext.len())?;
            let (stem, found) = name.split_at_checked(at)?;
            (!stem.is_empty() && found.eq_ignore_ascii_case(ext)).then_some((stem, archive))
        })
    }

    /// Determine the type of an archive from its leading bytes, since what a
    /// server calls a file is not always what it is.
    pub fn detect(fs: &dyn Filesystem, path: &Path) -> Result<Self> {
        let mut magic = Vec::new();

        fs.open(path)
            .and_then(|f| f.take(16).read_to_end(&mut magic))
            .map_err(|e| Error::from(Kind::Open(e)).with_path(path))?;

        let found = match magic.as_slice() {
            [0x1f, 0x8b, ..] => return Ok(Self::TarGz),
            [b'P', b'K', 3 | 5, 4 | 6, ..] => return Ok(Self::Zip),
            [0xfd, b'7', b'z', b'X', b'Z', ..] => "an xz file",
            [0x28, 0xb5, 0x2f, 0xfd, ..] => "a zstd file",
            [b'B', b'Z', b'h', ..] => "a bzip2 file",
            [b'7', b'z', 0xbc, 0xaf, ..] => "a 7z archive",
            [0x7f, b'E', b'L', b'F', ..] => "an ELF binary",
            [b'<', ..] => "a web page",
            [] => "an empty file",
            _ => "an unknown type of file",
        };

        Err(Error::from(Kind::Unsupported(found)).with_path(path))
    }

    /// Read every entry of the archive, in the order they are stored.
    pub fn read<E>(
        &self,
        fs: &dyn Filesystem,
        path: &Path,
        reader: &mut dyn FnMut(&mut dyn Entry) -> Result<(), E>,
    ) -> Result<(), E>
    where
        E: From<Error>,
    {
        // The formats only deal in their own error, so that of the reader is
        // carried past them.
        let mut failed = None;

        let result = {
            let reader = &mut |entry: &mut dyn Entry| match reader(entry) {
                Ok(()) => Ok(()),
                Err(e) => {
                    failed = Some(e);
                    Err(Error::from(Kind::Stopped))
                }
            };

            match self {
                Self::TarGz => self::tar_gz::read(fs, path, reader),
                Self::Zip => self::zip::read(fs, path, reader),
            }
        };

        if let Some(e) = failed {
            return Err(e);
        }

        result.map_err(|e| E::from(e.with_path(path)))
    }
}

impl fmt::Display for Archive {
    #[inline]
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TarGz => write!(f, "tar.gz"),
            Self::Zip => write!(f, "zip"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::Archive;

    #[test]
    fn split_name() {
        for (name, expected) in [
            ("a-1.0.tar.gz", Some(("a-1.0", Archive::TarGz))),
            ("a-1.0.TGZ", Some(("a-1.0", Archive::TarGz))),
            ("a.zip", Some(("a", Archive::Zip))),
            (".zip", None),
            ("å.zip", Some(("å", Archive::Zip))),
            ("åååå", None),
            ("a.tar.xz", None),
        ] {
            assert_eq!(Archive::split_name(name), expected, "{name}");
        }
    }
}
