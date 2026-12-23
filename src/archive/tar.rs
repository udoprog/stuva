//! The tar archive inside of every compressed format.

use std::borrow::Cow;
use std::cell::Cell;
use std::io::{self, BufReader, ErrorKind, Read};
use std::path::Path;

use tar::EntryType;
use terrarium::Filesystem;

use super::error::{Error, Kind};
use super::{Archive, Entry, EntryKind};

type Result<T> = core::result::Result<T, Error>;

/// How much there can be before an entry, which is its header along with names
/// that are too long for it and other metadata. All of that is read into memory.
const MAX_HEADERS: u64 = 16 * 1024 * 1024;

/// What a block at the end of an archive is made up of.
const BLOCK: u64 = 512;

/// Keeps track of what is read from an archive.
struct Input<'a, R> {
    inner: R,
    /// How much more can be read, if there is a limit.
    left: &'a Cell<Option<u64>>,
    /// How many of the last bytes were zeros.
    zeros: u64,
}

impl<R> Read for Input<'_, R>
where
    R: Read,
{
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.inner.read(buf)?;
        let read = buf.get(..n).unwrap_or_default();

        if let Some(left) = self.left.get() {
            let Some(left) = left.checked_sub(n as u64) else {
                return Err(io::Error::new(
                    ErrorKind::InvalidData,
                    "the metadata of a file in it is too large",
                ));
            };

            self.left.set(Some(left));
        }

        self.zeros = match read.iter().rposition(|b| *b != 0) {
            Some(at) => (n - at - 1) as u64,
            None => self.zeros.saturating_add(n as u64),
        };

        Ok(n)
    }
}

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

/// Read the entries of an uncompressed tar archive.
pub(super) fn read_plain(
    fs: &Filesystem,
    path: &Path,
    reader: &mut dyn FnMut(&mut dyn Entry) -> Result<()>,
) -> Result<()> {
    let file = fs.open(path).map_err(Kind::Open)?;
    let (_, zeros) = read_counted(Archive::Tar, BufReader::new(file), reader)?;

    // Nothing else tells that the rest of it is missing.
    if zeros < BLOCK {
        return Err(Kind::TarCutOff.into());
    }

    Ok(())
}

/// Read the entries of a tar archive which is decompressed by `input`, and
/// return what is left of it.
pub(super) fn read<R>(
    format: Archive,
    input: R,
    reader: &mut dyn FnMut(&mut dyn Entry) -> Result<()>,
) -> Result<R>
where
    R: Read,
{
    Ok(read_counted(format, input, reader)?.0)
}

/// Also returns how many zeros there were at the end.
fn read_counted<R>(
    format: Archive,
    input: R,
    reader: &mut dyn FnMut(&mut dyn Entry) -> Result<()>,
) -> Result<(R, u64)>
where
    R: Read,
{
    let left = Cell::new(Some(MAX_HEADERS));

    let input = Input {
        inner: input,
        left: &left,
        zeros: 0,
    };

    let failed = |e| Kind::TarRead(format, e);
    let mut archive = tar::Archive::new(input);

    for entry in archive.entries().map_err(failed)? {
        let entry = entry.map_err(failed)?;
        left.set(None);

        let is_sparse = entry.header().entry_type() == EntryType::GNUSparse;
        let stored = entry.header().entry_size().unwrap_or_default();

        let kind = match entry.header().entry_type() {
            EntryType::Regular | EntryType::Continuous | EntryType::GNUSparse => EntryKind::File,
            EntryType::Directory => EntryKind::Dir,
            // Metadata about the archive itself, such as the commit that
            // `git archive` records.
            EntryType::XGlobalHeader => {
                left.set(Some(MAX_HEADERS.saturating_add(stored)));
                continue;
            }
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

        // What is not in a sparse file is not in the archive either, and there
        // can be any amount of it.
        let skipped = if is_sparse {
            stored
        } else {
            io::copy(&mut entry.entry, &mut io::sink()).map_err(failed)?;
            0
        };

        left.set(Some(MAX_HEADERS.saturating_add(skipped)));
    }

    let input = archive.into_inner();
    Ok((input.inner, input.zeros))
}

/// Read what comes after the end of the tar archive, since that is where the
/// checksums which say if any of it was damaged are.
pub(super) fn finish(format: Archive, mut input: impl Read) -> Result<()> {
    io::copy(&mut input, &mut io::sink()).map_err(|e| Kind::TarRead(format, e))?;
    Ok(())
}
