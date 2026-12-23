//! A single abstraction over the archive formats stuva can read.

mod entry;
mod error;
mod package;
mod rar;
mod tar;
mod tar_gz;
mod tar_xz;
mod tar_zst;
mod zip;

use core::fmt;

use std::io::{self, BufReader, ErrorKind, Read};
use std::path::Path;

use terrarium::{File, Filesystem};

use crate::platform::{Host, Os};

pub use self::entry::{Entry, EntryKind};
pub use self::error::Error;
use self::error::Kind;
pub use self::package::Metadata;

type Result<T, E = Error> = core::result::Result<T, E>;

/// The type of an archive.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Archive {
    Rar,
    Tar,
    TarGz,
    Zip,
    TarXz,
    TarZst,
    Deb,
    Rpm,
    Msi,
    Msix,
    /// Several of the one above, such as for different architectures.
    MsixBundle,
}

/// What to read in an archive, which is all of it unless it is a bundle.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Selection {
    archive: Archive,
    /// Which of the packages in a bundle.
    package: Option<usize>,
}

/// File extensions of the archives which are supported.
const EXTS: &[(&str, Archive)] = &[
    (".rar", Archive::Rar),
    (".tar.gz", Archive::TarGz),
    (".tgz", Archive::TarGz),
    (".zip", Archive::Zip),
    (".tar.xz", Archive::TarXz),
    (".txz", Archive::TarXz),
    (".tar.zst", Archive::TarZst),
    (".tzst", Archive::TarZst),
    (".tar", Archive::Tar),
    (".deb", Archive::Deb),
    (".rpm", Archive::Rpm),
    (".msi", Archive::Msi),
    (".msix", Archive::Msix),
    (".appx", Archive::Msix),
    (".msixbundle", Archive::MsixBundle),
    (".appxbundle", Archive::MsixBundle),
];

/// What tells an msix from any other zip archive.
const MSIX_MANIFEST: &str = "AppxManifest.xml";

/// The same for a bundle of them.
const BUNDLE_MANIFEST: &str = "AppxMetadata/AppxBundleManifest.xml";

/// How much earlier data an archive can ask to be kept in memory while it is
/// decompressed. This covers `xz -9` (64 MiB) and `zstd -19 --long=27`
/// (128 MiB), while the formats themselves allow for 4 GiB and more.
const MAX_WINDOW: u32 = 128 << 20;

/// How much memory can be used to decompress a deb or rpm. Some large ones are
/// made with a window of 256 MiB, and the decoder needs a little besides that.
const MAX_PACKAGE_MEMORY: u64 = 257 << 20;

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
    pub fn detect(fs: &Filesystem, path: &Path) -> Result<Self> {
        let mut magic = Vec::new();

        let open = || {
            fs.open(path)
                .map_err(|e| Error::from(Kind::Open(e)).with_path(path))
        };

        open()?
            .take(512)
            .read_to_end(&mut magic)
            .map_err(|e| Error::from(Kind::Open(e)).with_path(path))?;

        let found = match magic.as_slice() {
            [b'R', b'a', b'r', b'!', 0x1a, 0x07, ..] => return Ok(Self::Rar),
            [0x1f, 0x8b, ..] => return Ok(Self::TarGz),
            [b'P', b'K', 3 | 5, 4 | 6, ..] => {
                return zip_type(open()?).map_err(|e| e.with_path(path));
            }
            [0xfd, b'7', b'z', b'X', b'Z', 0, ..] => return Ok(Self::TarXz),
            [0x28, 0xb5, 0x2f, 0xfd, ..] => return Ok(Self::TarZst),
            // A frame to skip, which is what files from pzstd start with.
            [0x50..=0x5f, 0x2a, 0x4d, 0x18, ..] => return Ok(Self::TarZst),
            [0xed, 0xab, 0xee, 0xdb, ..] => return Ok(Self::Rpm),
            [b'!', b'<', b'a', b'r', b'c', b'h', b'>', b'\n', ..] => {
                match kolli::Format::detect(&mut open()?) {
                    Ok(kolli::Format::Deb) => return Ok(Self::Deb),
                    _ => "an ar archive that is not a .deb",
                }
            }
            [0xd0, 0xcf, 0x11, 0xe0, 0xa1, 0xb1, 0x1a, 0xe1, ..] => {
                match kolli::Format::detect(&mut open()?) {
                    Ok(kolli::Format::Msi) => return Ok(Self::Msi),
                    _ => "a compound file that is not a .msi",
                }
            }
            [b'B', b'Z', b'h', ..] => "a bzip2 file",
            [b'7', b'z', 0xbc, 0xaf, ..] => "a 7z archive",
            [0x7f, b'E', b'L', b'F', ..] => "an ELF binary",
            [b'<', ..] => "a web page",
            [] => "an empty file",
            head if is_tar(head) => return Ok(Self::Tar),
            _ => "an unknown type of file",
        };

        Err(Error::from(Kind::Unsupported(found)).with_path(path))
    }

    /// The operating system that a package is for, or `None` if this is an
    /// archive which can have anything in it.
    pub fn package_os(self) -> Option<Os> {
        match self {
            Self::Deb | Self::Rpm => Some(Os::Linux),
            Self::Msi | Self::Msix | Self::MsixBundle => Some(Os::Windows),
            Self::Rar | Self::Tar | Self::TarGz | Self::Zip | Self::TarXz | Self::TarZst => None,
        }
    }

    /// Whether this is a package for a package manager.
    pub fn is_package(self) -> bool {
        self.package_os().is_some()
    }

    /// Whether this is unpacked at the root of a system, so that absolute paths
    /// in it can lead to something else in it.
    pub fn is_rooted(self) -> bool {
        matches!(self, Self::Deb | Self::Rpm)
    }

    /// Select what to read to install this for `host`.
    pub fn select(self, fs: &Filesystem, path: &Path, host: &Host) -> Result<Selection> {
        let package = match self {
            Self::MsixBundle => {
                Some(self::package::pick(fs, path, host).map_err(|e| e.with_path(path))?)
            }
            _ => None,
        };

        Ok(Selection {
            archive: self,
            package,
        })
    }
}

impl From<Archive> for Selection {
    #[inline]
    fn from(archive: Archive) -> Self {
        Self {
            archive,
            package: None,
        }
    }
}

impl Selection {
    /// The type of the archive that this is in.
    pub fn archive(&self) -> Archive {
        self.archive
    }

    /// Whether this is only a part of what is in the archive.
    pub fn is_part(&self) -> bool {
        self.package.is_some()
    }

    /// Read what a package says about itself, or `None` if this is not one.
    pub fn metadata(&self, fs: &Filesystem, path: &Path) -> Result<Option<Metadata>> {
        self::package::metadata(*self, fs, path).map_err(|e| e.with_path(path))
    }

    /// The paths of the programs which a package itself says that it is about,
    /// as they are written in it. Only an msix tells.
    pub fn applications(&self, fs: &Filesystem, path: &Path) -> Result<Vec<String>> {
        match self.archive {
            Archive::Msix | Archive::MsixBundle => {
                self::package::applications(fs, path, self.package).map_err(|e| e.with_path(path))
            }
            _ => Ok(Vec::new()),
        }
    }

    /// Read every entry of the archive, in the order they are stored.
    pub fn read<E>(
        &self,
        fs: &Filesystem,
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

            match self.archive {
                Archive::Rar => self::rar::read(fs, path, reader),
                Archive::Tar => self::tar::read_plain(fs, path, reader),
                Archive::TarGz => self::tar_gz::read(fs, path, reader),
                Archive::Zip => self::zip::read(fs, path, reader),
                Archive::TarXz => self::tar_xz::read(fs, path, reader),
                Archive::TarZst => self::tar_zst::read(fs, path, reader),
                Archive::Deb => self::package::read_deb(fs, path, reader),
                Archive::Rpm => self::package::read_rpm(fs, path, reader),
                Archive::Msi => self::package::read_msi(fs, path, reader),
                Archive::Msix | Archive::MsixBundle => {
                    self::package::read_msix(fs, path, self.package, reader)
                }
            }
        };

        if let Some(e) = failed {
            return Err(e);
        }

        result.map_err(|e| E::from(e.with_path(path)))
    }
}

/// Tell what is based on a zip archive from any other one by the manifest in
/// it. One which is damaged is left to be dealt with once it is read.
fn zip_type(file: File) -> Result<Archive> {
    let Ok(archive) = ::zip::ZipArchive::new(BufReader::new(file)) else {
        return Ok(Archive::Zip);
    };

    // It starts like one, so this is the end of another one that is stored in
    // it, which is what is left if it has been cut off.
    if archive.offset() != 0 {
        return Err(Kind::ZipCutOff.into());
    }

    let has = |name| archive.index_for_name(name).is_some();

    Ok(if has(MSIX_MANIFEST) {
        Archive::Msix
    } else if has(BUNDLE_MANIFEST) {
        Archive::MsixBundle
    } else {
        Archive::Zip
    })
}

/// Whether the first block of a file is a tar header.
///
/// POSIX ustar and GNU tar archives carry a magic string at offset 257; older
/// v7 archives do not, so we fall back to checking the 512-byte header checksum.
fn is_tar(head: &[u8]) -> bool {
    if head.len() < 512 {
        return false;
    }

    if matches!(head.get(257..263), Some(b"ustar\0" | b"ustar ")) {
        return true;
    }

    let Some(&first) = head.first() else {
        return false;
    };

    if first == 0 {
        return false;
    }

    let Some(field) = head.get(148..156) else {
        return false;
    };

    let Ok(text) = core::str::from_utf8(field) else {
        return false;
    };

    let trimmed = text.trim_matches(|c: char| c == '\0' || c == ' ');
    let Ok(expected) = u32::from_str_radix(trimmed, 8) else {
        return false;
    };

    let mut unsigned: u32 = 0;
    let mut signed: i32 = 0;

    for (i, &byte) in head.iter().take(512).enumerate() {
        let value = if (148..156).contains(&i) { b' ' } else { byte };
        unsigned = unsigned.wrapping_add(u32::from(value));
        signed = signed.wrapping_add(i32::from(value as i8));
    }

    unsigned == expected || u32::try_from(signed).is_ok_and(|s| s == expected)
}

impl fmt::Display for Archive {
    #[inline]
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Rar => write!(f, "rar"),
            Self::Tar => write!(f, "tar"),
            Self::TarGz => write!(f, "tar.gz"),
            Self::Zip => write!(f, "zip"),
            Self::TarXz => write!(f, "tar.xz"),
            Self::TarZst => write!(f, "tar.zst"),
            Self::Deb => write!(f, "deb"),
            Self::Rpm => write!(f, "rpm"),
            Self::Msi => write!(f, "msi"),
            Self::Msix => write!(f, "msix"),
            Self::MsixBundle => write!(f, "msixbundle"),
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
    use terrarium::{Filesystem, Memory};

    use super::{Archive, Error, Selection};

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

    #[test]
    fn tar_without_its_end() {
        let data = tar();
        assert_eq!(read(&data).unwrap().1, "ab");

        // After `a`, and after `b`. The end is one block of zeros or more.
        for (len, is_whole) in [(1024, false), (2048, false), (2560, true)] {
            let found = read(&data[..len]);
            assert_eq!(found.is_ok(), is_whole, "{len}: {found:?}");
        }

        // There is a checksum for those which are compressed.
        assert_eq!(read(&gz(&data[..2048])).unwrap().1, "ab");
    }

    #[test]
    fn large_metadata() {
        let mut builder = tar::Builder::new(Vec::new());

        for (kind, size) in [(b'0', 32 << 20), (b'L', 32 << 20)] {
            let mut header = tar::Header::new_gnu();
            header.set_path("a").unwrap();
            header.set_entry_type(tar::EntryType::new(kind));
            header.set_size(size);
            header.set_cksum();
            builder
                .append(&header, std::io::Read::take(std::io::repeat(0), size))
                .unwrap();

            // Files are as large as they are.
            let is_file = kind == b'0';
            let found = read(&gz(builder.get_ref()));
            assert_eq!(found.is_ok(), is_file, "{found:?}");
        }
    }

    /// The type of an archive, and what the files in it contain.
    fn read(data: &[u8]) -> Result<(Archive, String), String> {
        let fs = Memory::new();
        fs.put(PATH, data).unwrap();

        let path = Path::new(PATH);
        let fs: &Filesystem = &fs.clone().into();
        let mut out = String::new();

        let chain = |e: Error| {
            let errors =
                core::iter::successors(Some(&e as &dyn core::error::Error), |e| e.source());
            errors.map(|e| e.to_string()).collect::<Vec<_>>().join(": ")
        };

        let archive = Archive::detect(fs, path).map_err(chain)?;

        Selection::from(archive)
            .read(fs, path, &mut |entry| {
                entry.reader().read_to_string(&mut out).unwrap();
                Ok(())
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
            ("a.tar", Some(("a", Archive::Tar))),
            ("a.TAR", Some(("a", Archive::Tar))),
            ("a_1.0-1_amd64.deb", Some(("a_1.0-1_amd64", Archive::Deb))),
            ("a-1.0-1.x86_64.rpm", Some(("a-1.0-1.x86_64", Archive::Rpm))),
            ("a.MSI", Some(("a", Archive::Msi))),
            ("a.msix", Some(("a", Archive::Msix))),
            ("a.appx", Some(("a", Archive::Msix))),
            ("a.msixbundle", Some(("a", Archive::MsixBundle))),
            ("a.AppxBundle", Some(("a", Archive::MsixBundle))),
            ("a.emsixbundle", None),
            ("a.tar.bz2", None),
            ("a.xz", None),
        ] {
            assert_eq!(Archive::split_name(name), expected, "{name}");
        }
    }

    #[test]
    fn plain_tar() {
        // GNU tar header (`ustar  \0`)
        assert_eq!(read(&tar()), Ok((Archive::Tar, String::from("ab"))));

        // POSIX ustar header (`ustar\0`)
        let mut builder = tar::Builder::new(Vec::new());
        let mut header = tar::Header::new_ustar();
        header.set_size(2);
        builder.append_data(&mut header, "hi", &b"hi"[..]).unwrap();
        let ustar = builder.into_inner().unwrap();
        assert_eq!(read(&ustar), Ok((Archive::Tar, String::from("hi"))));

        // Legacy v7 tar header (no ustar magic, valid octal checksum)
        let mut builder = tar::Builder::new(Vec::new());
        let mut header = tar::Header::new_old();
        header.set_size(2);
        builder.append_data(&mut header, "v7", &b"v7"[..]).unwrap();
        let v7 = builder.into_inner().unwrap();
        assert_eq!(read(&v7), Ok((Archive::Tar, String::from("v7"))));

        // Random/text 1024 bytes are not misdetected as tar.
        assert!(read(&[b'x'; 1024]).is_err());
        assert!(read(&[0u8; 1024]).is_err());
    }
}
