use std::io::{self, BufRead, BufReader, ErrorKind, Read};
use std::path::Path;

use ruzstd::decoding::errors::{FrameDecoderError, ReadFrameHeaderError};
use ruzstd::decoding::{BlockDecodingStrategy, FrameDecoder};

use super::error::{Error, Kind};
use super::{Archive, Entry, MAX_WINDOW, tar, too_large_window};
use crate::fs::Filesystem;

type Result<T> = core::result::Result<T, Error>;

/// Decompresses every frame of a file, where [`FrameDecoder`] only deals with
/// one and leaves it to us to compare its checksum.
struct Decoder<R> {
    source: R,
    frame: FrameDecoder,
    /// Whether `frame` is in the middle of a frame.
    active: bool,
}

impl<R> Decoder<R>
where
    R: BufRead,
{
    fn new(source: R) -> Self {
        let mut frame = FrameDecoder::new();
        frame.set_max_window_size(u64::from(MAX_WINDOW));

        Self {
            source,
            frame,
            active: false,
        }
    }

    /// Find the next frame with something in it. Returns `false` if there are
    /// no more of them.
    fn next_frame(&mut self) -> io::Result<bool> {
        while !self.source.fill_buf()?.is_empty() {
            match self.frame.init(&mut self.source) {
                Ok(()) => return Ok(true),
                Err(FrameDecoderError::ReadFrameHeaderError(ReadFrameHeaderError::SkipFrame {
                    length,
                    ..
                })) => {
                    let length = u64::from(length);
                    let mut skipped = self.source.by_ref().take(length);

                    if io::copy(&mut skipped, &mut io::sink())? != length {
                        return Err(ErrorKind::UnexpectedEof.into());
                    }
                }
                Err(FrameDecoderError::WindowSizeTooBig { .. }) => return Err(too_large_window()),
                Err(e) => return Err(io::Error::other(e)),
            }
        }

        Ok(false)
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

        while self.active || self.next_frame()? {
            self.active = true;

            while self.frame.can_collect() == 0 && !self.frame.is_finished() {
                self.frame
                    .decode_blocks(&mut self.source, BlockDecodingStrategy::UptoBlocks(1))
                    .map_err(io::Error::other)?;
            }

            let n = self.frame.read(buf)?;

            if n != 0 {
                return Ok(n);
            }

            if let Some(expected) = self.frame.get_checksum_from_data()
                && self.frame.get_calculated_checksum() != Some(expected)
            {
                return Err(io::Error::new(
                    ErrorKind::InvalidData,
                    "the checksum of a frame does not match",
                ));
            }

            self.active = false;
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
    let rest = tar::read(Archive::TarZst, input, reader)?;
    tar::finish(Archive::TarZst, rest)
}
