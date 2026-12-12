use std::io::{self, BufRead, BufReader, Chain, ErrorKind, Read};
use std::path::Path;

use flate2::bufread::GzDecoder;

use super::error::{Error, Kind};
use super::{Archive, Entry, tar};
use crate::fs::Filesystem;

type Result<T> = core::result::Result<T, Error>;

/// What every member of a gzip file starts with.
const MAGIC: &[u8] = &[0x1f, 0x8b];

/// Decompresses every member of a file. Like `gzip`, this ignores what comes
/// after them if it is not another member, such as padding, where
/// [`MultiGzDecoder`] fails in the same way as for a damaged one.
///
/// [`MultiGzDecoder`]: flate2::bufread::MultiGzDecoder
struct Decoder<R> {
    /// The current member, with what has been read of it to recognize it put
    /// back in front. Empty once there are no more members.
    member: Option<GzDecoder<Chain<&'static [u8], R>>>,
    /// Whether the tar archive is complete. Until it is, something which is
    /// not a member means that a part of the archive is missing.
    complete: bool,
}

impl<R> Decoder<R>
where
    R: BufRead,
{
    fn new(source: R) -> Self {
        let start: &'static [u8] = &[];

        Self {
            member: Some(GzDecoder::new(start.chain(source))),
            complete: false,
        }
    }
}

impl<R> Read for Decoder<R>
where
    R: BufRead,
{
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }

        while let Some(mut member) = self.member.take() {
            let n = member.read(buf)?;

            if n != 0 {
                self.member = Some(member);
                return Ok(n);
            }

            let (_, mut source) = member.into_inner().into_inner();
            let mut magic = Vec::new();
            source.by_ref().take(2).read_to_end(&mut magic)?;

            if magic == MAGIC {
                self.member = Some(GzDecoder::new(MAGIC.chain(source)));
            } else if !magic.is_empty() && !self.complete {
                return Err(io::Error::new(
                    ErrorKind::InvalidData,
                    "the gzip data ends before the tar archive does",
                ));
            }
        }

        Ok(0)
    }
}

pub(super) fn read(
    fs: &dyn Filesystem,
    path: &Path,
    reader: &mut dyn FnMut(&mut dyn Entry) -> Result<()>,
) -> Result<()> {
    let file = fs.open(path).map_err(Kind::Open)?;
    let input = Decoder::new(BufReader::new(file));
    let mut rest = tar::read(Archive::TarGz, input, reader)?;
    rest.complete = true;
    tar::finish(Archive::TarGz, rest)
}
