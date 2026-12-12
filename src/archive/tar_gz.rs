use std::io::BufReader;
use std::path::Path;

use flate2::bufread::MultiGzDecoder;

use super::error::{Error, Kind};
use super::{Archive, Entry, tar};
use crate::fs::Filesystem;

type Result<T> = core::result::Result<T, Error>;

pub(super) fn read(
    fs: &dyn Filesystem,
    path: &Path,
    reader: &mut dyn FnMut(&mut dyn Entry) -> Result<()>,
) -> Result<()> {
    let file = fs.open(path).map_err(Kind::Open)?;
    let input = MultiGzDecoder::new(BufReader::new(file));
    tar::read(Archive::TarGz, input, reader)?;
    Ok(())
}
