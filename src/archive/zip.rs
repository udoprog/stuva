use std::io::{BufReader, Read};
use std::path::Path;

use zip::ZipArchive;
use zip::read::ZipFile;

use super::error::{Error, Kind};
use super::{Entry, EntryKind};
use crate::fs::{Filesystem, ReadFile};

type Result<T> = core::result::Result<T, Error>;

const S_IFMT: u32 = 0o170000;
const S_IFLNK: u32 = 0o120000;

/// The longest symbolic link target which is read.
const MAX_LINK: u64 = 4096;

pub(super) fn read(
    fs: &dyn Filesystem,
    path: &Path,
    reader: &mut dyn FnMut(&mut dyn Entry) -> Result<()>,
) -> Result<()> {
    struct ZipEntry<'a> {
        name: String,
        valid: bool,
        kind: EntryKind,
        mode: Option<u32>,
        file: ZipFile<'a, BufReader<Box<dyn ReadFile>>>,
    }

    impl Entry for ZipEntry<'_> {
        fn name(&self) -> (&str, bool) {
            (&self.name, self.valid)
        }

        fn kind(&self) -> &EntryKind {
            &self.kind
        }

        fn size(&self) -> u64 {
            self.file.size()
        }

        fn mode(&self) -> Option<u32> {
            self.mode
        }

        fn reader(&mut self) -> &mut dyn Read {
            &mut self.file
        }
    }

    let file = fs.open(path).map_err(Kind::Open)?;
    let mut archive = ZipArchive::new(BufReader::new(file)).map_err(Kind::ZipOpen)?;

    for i in 0..archive.len() {
        let mut file = archive.by_index(i).map_err(|e| Kind::ZipByIndex(e, i))?;

        let (name, valid) = match file.name() {
            Ok(name) => (name.into_owned(), true),
            Err(_) => (String::from_utf8_lossy(file.name_raw()).into_owned(), false),
        };

        // Archives written on Windows may use either separator.
        let name = name.replace('\\', "/");

        // A mode of zero is how tools without a notion of permissions leave
        // the field.
        let mode = file.unix_mode().filter(|mode| mode & 0o777 != 0);

        let kind = if file
            .unix_mode()
            .is_some_and(|mode| mode & S_IFMT == S_IFLNK)
        {
            let mut target = String::new();

            (&mut file)
                .take(MAX_LINK)
                .read_to_string(&mut target)
                .map_err(Kind::ZipLink)?;

            EntryKind::Symlink(target)
        } else if name.ends_with('/') {
            EntryKind::Dir
        } else {
            EntryKind::File
        };

        let mut entry = ZipEntry {
            name,
            valid,
            kind,
            mode,
            file,
        };

        reader(&mut entry)?;
    }

    Ok(())
}
