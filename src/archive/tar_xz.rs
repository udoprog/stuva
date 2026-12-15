use std::io::{self, BufReader, ErrorKind, Read};
use std::path::Path;

use lzma_rust2::{XzReader, lzma2_get_memory_usage};
use terrarium::Filesystem;

use super::error::{Error, Kind};
use super::{Archive, Entry, MAX_WINDOW, tar, too_large_window};

type Result<T> = core::result::Result<T, Error>;

struct Decoder<R>(XzReader<R>)
where
    R: Read;

impl<R> Decoder<R>
where
    R: Read,
{
    fn new(source: R) -> Self {
        let limit = lzma2_get_memory_usage(MAX_WINDOW);
        Self(XzReader::new_mem_limit(source, true, limit))
    }
}

impl<R> Read for Decoder<R>
where
    R: Read,
{
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.0.read(buf).map_err(|e| match e.kind() {
            ErrorKind::OutOfMemory => too_large_window(),
            _ => e,
        })
    }
}

pub(super) fn read(
    fs: &dyn Filesystem,
    path: &Path,
    reader: &mut dyn FnMut(&mut dyn Entry) -> Result<()>,
) -> Result<()> {
    let file = fs.open(path).map_err(Kind::Open)?;
    let input = Decoder::new(BufReader::new(file));
    let rest = tar::read(Archive::TarXz, input, reader)?;
    tar::finish(Archive::TarXz, rest)
}
