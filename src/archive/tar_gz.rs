use std::borrow::Cow;
use std::io::{BufReader, Read};
use std::path::Path;

use flate2::bufread::MultiGzDecoder;
use tar::EntryType;

use super::error::{Error, Kind};
use super::{Entry, EntryKind};
use crate::fs::Filesystem;

type Result<T> = core::result::Result<T, Error>;

pub(super) fn read(
    fs: &dyn Filesystem,
    path: &Path,
    reader: &mut dyn FnMut(&mut dyn Entry) -> Result<()>,
) -> Result<()> {
    struct TarEntry<'a, R>
    where
        R: Read,
    {
        name: String,
        valid: bool,
        kind: EntryKind,
        size: u64,
        mode: Option<u32>,
        entry: tar::Entry<'a, R>,
    }

    impl<R> Entry for TarEntry<'_, R>
    where
        R: Read,
    {
        fn name(&self) -> (&str, bool) {
            (&self.name, self.valid)
        }

        fn kind(&self) -> &EntryKind {
            &self.kind
        }

        fn size(&self) -> u64 {
            self.size
        }

        fn mode(&self) -> Option<u32> {
            self.mode
        }

        fn reader(&mut self) -> &mut dyn Read {
            &mut self.entry
        }
    }

    let file = fs.open(path).map_err(Kind::Open)?;
    let mut archive = tar::Archive::new(MultiGzDecoder::new(BufReader::new(file)));

    for entry in archive.entries().map_err(Kind::TarRead)? {
        let entry = entry.map_err(Kind::TarRead)?;

        let kind = match entry.header().entry_type() {
            EntryType::Regular | EntryType::Continuous | EntryType::GNUSparse => EntryKind::File,
            EntryType::Directory => EntryKind::Dir,
            // Metadata about the archive itself, such as the commit that
            // `git archive` records.
            EntryType::XGlobalHeader => continue,
            ty @ (EntryType::Symlink | EntryType::Link) => {
                match entry.link_name_bytes().map(|n| String::from_utf8(n.into())) {
                    Some(Ok(target)) if ty == EntryType::Link => EntryKind::Hardlink(target),
                    Some(Ok(target)) => EntryKind::Symlink(target),
                    _ => EntryKind::Unsupported,
                }
            }
            _ => EntryKind::Unsupported,
        };

        let (name, valid) = match String::from_utf8_lossy(&entry.path_bytes()) {
            Cow::Borrowed(name) => (name.to_owned(), true),
            Cow::Owned(name) => (name, false),
        };

        let mut entry = TarEntry {
            name,
            valid,
            kind,
            size: entry.size(),
            mode: entry.header().mode().ok(),
            entry,
        };

        reader(&mut entry)?;
    }

    Ok(())
}
