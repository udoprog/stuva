//! A single abstraction over the archive formats stuva can read.

mod entry;
mod error;
mod tar;
mod tar_gz;
mod tar_xz;
mod tar_zst;
mod zip;

use core::fmt;

use std::io::{self, ErrorKind, Read};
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
    TarXz,
    TarZst,
}

/// File extensions of the archives which are supported.
const EXTS: &[(&str, Archive)] = &[
    (".tar.gz", Archive::TarGz),
    (".tgz", Archive::TarGz),
    (".zip", Archive::Zip),
    (".tar.xz", Archive::TarXz),
    (".txz", Archive::TarXz),
    (".tar.zst", Archive::TarZst),
    (".tzst", Archive::TarZst),
];

/// How much earlier data an archive can ask to be kept in memory while it is
/// decompressed. This covers `xz -9` (64 MiB) and `zstd -19 --long=27`
/// (128 MiB), while the formats themselves allow for 4 GiB and more.
const MAX_WINDOW: u32 = 128 << 20;

fn too_large_window() -> io::Error {
    io::Error::new(
        ErrorKind::OutOfMemory,
        format!(
            "decompressing it needs a window of more than {} MiB",
            MAX_WINDOW >> 20
        ),
    )
}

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
            [0xfd, b'7', b'z', b'X', b'Z', 0, ..] => return Ok(Self::TarXz),
            [0x28, 0xb5, 0x2f, 0xfd, ..] => return Ok(Self::TarZst),
            // A frame to skip, which is what files from pzstd start with.
            [0x50..=0x5f, 0x2a, 0x4d, 0x18, ..] => return Ok(Self::TarZst),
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
                Self::TarXz => self::tar_xz::read(fs, path, reader),
                Self::TarZst => self::tar_zst::read(fs, path, reader),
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
            Self::TarXz => write!(f, "tar.xz"),
            Self::TarZst => write!(f, "tar.zst"),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io::Write;
    use std::path::Path;

    use flate2::{Compression, GzBuilder};
    use lzma_rust2::{XzOptions, XzWriter};
    use ruzstd::encoding::{CompressionLevel, compress_to_vec};

    use super::{Archive, Error};
    use crate::fs::{Filesystem, MemoryFs};

    const PATH: &str = "/archive";

    fn gz(data: &[u8]) -> Vec<u8> {
        gz_with(GzBuilder::new(), data)
    }

    fn gz_with(builder: GzBuilder, data: &[u8]) -> Vec<u8> {
        let mut writer = builder.write(Vec::new(), Compression::fast());
        writer.write_all(data).unwrap();
        writer.finish().unwrap()
    }

    fn xz(data: &[u8]) -> Vec<u8> {
        let mut writer = XzWriter::new(Vec::new(), XzOptions::with_preset(0)).unwrap();
        writer.write_all(data).unwrap();
        writer.finish().unwrap()
    }

    fn zst(data: &[u8]) -> Vec<u8> {
        compress_to_vec(data, CompressionLevel::Fastest)
    }

    /// A tar archive with the files `a` and `b`.
    fn tar() -> Vec<u8> {
        let mut builder = tar::Builder::new(Vec::new());

        for name in ["a", "b"] {
            let mut header = tar::Header::new_gnu();
            header.set_size(name.len() as u64);
            builder
                .append_data(&mut header, name, name.as_bytes())
                .unwrap();
        }

        builder.into_inner().unwrap()
    }

    /// The type of an archive, and what the files in it contain.
    fn read(data: &[u8]) -> Result<(Archive, String), String> {
        let fs = MemoryFs::new();
        fs.put(PATH, data).unwrap();

        let path = Path::new(PATH);
        let fs: &dyn Filesystem = &fs;
        let mut out = String::new();

        let chain = |e: Error| {
            let errors =
                core::iter::successors(Some(&e as &dyn core::error::Error), |e| e.source());
            errors.map(|e| e.to_string()).collect::<Vec<_>>().join(": ")
        };

        let archive = Archive::detect(fs, path).map_err(chain)?;

        archive
            .read(fs, path, &mut |entry| {
                entry.reader().read_to_string(&mut out).unwrap();
                Ok::<_, Error>(())
            })
            .map_err(chain)?;

        Ok((archive, out))
    }

    #[test]
    fn concatenated() {
        let tar = tar();
        let (start, end) = tar.split_at(700);
        let expected = String::from("ab");

        let data = [gz(start), gz(b""), gz(end)].concat();
        assert_eq!(read(&data), Ok((Archive::TarGz, expected.clone())));

        let data = [xz(start), vec![0; 8], xz(end), vec![0; 4]].concat();
        assert_eq!(read(&data), Ok((Archive::TarXz, expected.clone())));

        let skipped = [0x53, 0x2a, 0x4d, 0x18, 3, 0, 0, 0, 1, 2, 3];
        let data = [&skipped[..], &zst(start), &skipped, &zst(end), &skipped].concat();
        assert_eq!(read(&data), Ok((Archive::TarZst, expected)));

        assert!(read(&data[..data.len() - 1]).is_err());
    }

    #[test]
    fn damaged_after_the_last_entry() {
        for data in [gz(&tar()), xz(&tar()), zst(&tar())] {
            assert!(read(&data).is_ok());

            for len in (data.len() - 12)..data.len() {
                assert!(read(&data[..len]).is_err(), "{len}");
            }

            let mut data = data;
            *data.last_mut().unwrap() ^= 1;
            assert!(read(&data).is_err());
        }
    }

    #[test]
    fn gz_trailer() {
        let data = gz(&tar());

        // The checksum, followed by the length.
        for at in (data.len() - 8)..data.len() {
            let mut data = data.clone();
            data[at] ^= 1;
            let error = read(&data).unwrap_err();
            assert!(error.contains("failed to read tar.gz archive"), "{error}");
        }
    }

    #[test]
    fn after_the_gz_data() {
        let tar = tar();
        let data = gz(&tar);
        let expected = Ok((Archive::TarGz, String::from("ab")));

        let zeros = [0; 10_000];
        let zeros_and_member = [&[0; 8], &data[..]].concat();

        for after in [&zeros[..], b"\n", b"signature", &[0x1f], &zeros_and_member] {
            assert_eq!(read(&[&data, after].concat()), expected, "{after:?}");
        }

        // Starts like another member, so it has to be one.
        let mut damaged = data.clone();
        let at = damaged.len() - 8;
        damaged[at] ^= 1;

        for after in [&[0x1f, 0x8b][..], &data[..data.len() - 1], &damaged] {
            assert!(read(&[&data, after].concat()).is_err(), "{after:?}");
        }

        // Only has the file `a`, and the rest of the archive is not a member.
        let (start, end) = tar.split_at(1024);
        let mut end = gz(end);
        assert_eq!(read(&[gz(start), end.clone()].concat()), expected);
        end[0] ^= 1;
        assert!(read(&[gz(start), end].concat()).is_err());
    }

    #[test]
    fn gz_members_across_buffers() {
        let tar = tar();
        let (start, end) = tar.split_at(700);
        let len = gz_with(GzBuilder::new().extra([]), start).len();

        // Around the size of the buffer that the file is read through.
        for at in 8190..=8194 {
            let builder = GzBuilder::new().extra(vec![0; at - len]);
            let first = gz_with(builder, start);
            assert_eq!(first.len(), at);

            let data = [first, gz(end)].concat();
            let expected = Ok((Archive::TarGz, String::from("ab")));
            assert_eq!(read(&data), expected, "{at}");
        }
    }

    #[test]
    fn bounded_window() {
        // A frame with the window that `--long=28` asks for, and no contents.
        let frame = |window: u8| [0x28, 0xb5, 0x2f, 0xfd, 0, window, 1, 0, 0];
        assert!(read(&frame((27 - 10) << 3)).is_ok());
        let error = read(&frame((28 - 10) << 3)).unwrap_err();
        assert!(error.contains("more than 128 MiB"), "{error}");

        for (size, ok) in [(64 << 20, true), (128 << 20, true), (192 << 20, false)] {
            let mut options = XzOptions::with_preset(0);
            options.lzma_options.dict_size = size;
            let mut writer = XzWriter::new(Vec::new(), options).unwrap();
            writer.write_all(&tar()).unwrap();

            match read(&writer.finish().unwrap()) {
                Ok(..) => assert!(ok, "{size}"),
                Err(error) => {
                    assert!(!ok, "{size}: {error}");
                    assert!(error.contains("more than 128 MiB"), "{error}");
                }
            }
        }
    }

    #[test]
    fn split_name() {
        for (name, expected) in [
            ("a-1.0.tar.gz", Some(("a-1.0", Archive::TarGz))),
            ("a-1.0.TGZ", Some(("a-1.0", Archive::TarGz))),
            ("a.zip", Some(("a", Archive::Zip))),
            (".zip", None),
            ("å.zip", Some(("å", Archive::Zip))),
            ("åååå", None),
            ("a.tar.xz", Some(("a", Archive::TarXz))),
            ("a.txz", Some(("a", Archive::TarXz))),
            ("a.tar.zst", Some(("a", Archive::TarZst))),
            ("a.TZST", Some(("a", Archive::TarZst))),
            ("a.tar.bz2", None),
            ("a.xz", None),
        ] {
            assert_eq!(Archive::split_name(name), expected, "{name}");
        }
    }
}
