//! Archives to install.

use std::io::{Cursor, Write};

use flate2::Compression;
use flate2::write::GzEncoder;
use lzma_rust2::{XzOptions, XzWriter};
use ruzstd::encoding::{CompressionLevel, compress_to_vec};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipArchive, ZipWriter};

pub enum Item<'a> {
    Program(&'a str, Vec<u8>),
    Script(&'a str, &'a [u8]),
    File(&'a str, &'a [u8]),
    /// A file with a name which is not checked.
    Raw(&'a str, &'a [u8]),
    Link(&'a str, &'a str),
}

/// The platform that the test is running on, as used in the names of archives.
pub fn target() -> String {
    format!("{}-{}", std::env::consts::ARCH, std::env::consts::OS)
}

/// The header of a program for the platform that the test is running on, with
/// something after it to tell it from others.
pub fn program(text: &str) -> Vec<u8> {
    let mut out = vec![0; 64];

    if cfg!(target_os = "macos") {
        let cpu: u32 = if cfg!(target_arch = "aarch64") {
            0x0100_000c
        } else {
            0x0100_0007
        };

        out[..4].copy_from_slice(&[0xcf, 0xfa, 0xed, 0xfe]);
        out[4..8].copy_from_slice(&cpu.to_le_bytes());
        out[12] = 2;
    } else {
        let machine: u16 = if cfg!(target_arch = "aarch64") {
            183
        } else {
            62
        };
        out[..7].copy_from_slice(&[0x7f, b'E', b'L', b'F', 2, 1, 1]);
        out[16] = 2;
        out[18..20].copy_from_slice(&machine.to_le_bytes());
    }

    out.extend_from_slice(text.as_bytes());
    out
}

pub fn tar_gz(items: &[Item<'_>]) -> Vec<u8> {
    let mut encoder = GzEncoder::new(Vec::new(), Compression::fast());
    encoder.write_all(&tar(items)).unwrap();
    encoder.finish().unwrap()
}

pub fn tar_xz(items: &[Item<'_>]) -> Vec<u8> {
    let mut encoder = XzWriter::new(Vec::new(), XzOptions::with_preset(1)).unwrap();
    encoder.write_all(&tar(items)).unwrap();
    encoder.finish().unwrap()
}

/// Compress with a dictionary of the given size, which is what has to be kept
/// in memory to decompress it.
pub fn xz_with_window(data: &[u8], dict_size: u32) -> Vec<u8> {
    let mut options = XzOptions::with_preset(0);
    options.lzma_options.dict_size = dict_size;
    let mut encoder = XzWriter::new(Vec::new(), options).unwrap();
    encoder.write_all(data).unwrap();
    encoder.finish().unwrap()
}

pub fn tar_zst(items: &[Item<'_>]) -> Vec<u8> {
    compress_to_vec(tar(items).as_slice(), CompressionLevel::Fastest)
}

pub fn tar(items: &[Item<'_>]) -> Vec<u8> {
    let mut builder = tar::Builder::new(Vec::new());

    for item in items {
        let mut header = tar::Header::new_gnu();
        header.set_uid(0);
        header.set_gid(0);
        header.set_mtime(0);

        let (name, mode, data) = match item {
            Item::Program(name, data) => (name, 0o755, data.as_slice()),
            Item::Script(name, data) => (name, 0o755, *data),
            Item::File(name, data) => (name, 0o644, *data),
            Item::Raw(name, data) => {
                let field = &mut header.as_gnu_mut().unwrap().name;
                field[..name.len()].copy_from_slice(name.as_bytes());
                header.set_size(data.len() as u64);
                header.set_mode(0o644);
                header.set_cksum();
                builder.append(&header, *data).unwrap();
                continue;
            }
            Item::Link(name, target) => {
                header.set_entry_type(tar::EntryType::Symlink);
                header.set_size(0);
                header.set_mode(0o777);
                builder.append_link(&mut header, name, target).unwrap();
                continue;
            }
        };

        header.set_size(data.len() as u64);
        header.set_mode(mode);
        builder.append_data(&mut header, name, data).unwrap();
    }

    builder.into_inner().unwrap()
}

/// An msix bundle. Each package in it has a name, the attributes which the
/// manifest has for it, and its contents.
pub fn bundle(packages: &[(&str, &str, Vec<u8>)]) -> Vec<u8> {
    let stored = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
    let mut writer = ZipWriter::new(Cursor::new(Vec::new()));

    for (name, _, data) in packages {
        writer.start_file(*name, stored).unwrap();
        writer.write_all(data).unwrap();
    }

    // Where they are is a part of the manifest.
    let mut archive = ZipArchive::new(writer.finish().unwrap()).unwrap();

    let list = packages
        .iter()
        .map(|(name, attributes, data)| {
            let offset = archive.by_name(name).unwrap().data_start().unwrap();
            let size = data.len();
            format!(
                r#"<Package {attributes} Version="1.0.0.0" FileName="{name}" Offset="{offset}" Size="{size}"/>"#
            )
        })
        .collect::<String>();

    let manifest = format!(
        r#"<Bundle xmlns="http://schemas.microsoft.com/appx/2013/bundle"><Identity Name="Tool" Version="9.0.0.0" Publisher="CN=a"/><Packages>{list}</Packages></Bundle>"#
    );

    let mut writer = ZipWriter::new_append(archive.into_inner()).unwrap();
    let name = "AppxMetadata/AppxBundleManifest.xml";
    writer.start_file(name, stored).unwrap();
    writer.write_all(manifest.as_bytes()).unwrap();
    writer.finish().unwrap().into_inner()
}

pub fn zip(items: &[Item<'_>]) -> Vec<u8> {
    let mut writer = ZipWriter::new(Cursor::new(Vec::new()));

    for item in items {
        let options = SimpleFileOptions::default();

        let (name, mode, data) = match item {
            Item::Program(name, data) => (name, 0o755, data.as_slice()),
            Item::Script(name, data) => (name, 0o755, *data),
            Item::File(name, data) | Item::Raw(name, data) => (name, 0o644, *data),
            Item::Link(name, target) => {
                writer.add_symlink(*name, *target, options).unwrap();
                continue;
            }
        };

        writer
            .start_file(*name, options.unix_permissions(mode))
            .unwrap();
        writer.write_all(data).unwrap();
    }

    writer.finish().unwrap().into_inner()
}
