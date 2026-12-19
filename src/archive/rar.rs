//! RAR decoding through the pure Rust reader, with stuva owning extraction.
use super::{Archive, Entry, EntryKind, Error, Kind, Result};
use std::io::{self, Read};
use std::path::Path;
use terrarium::Filesystem;

fn error(error: impl Into<Box<dyn std::error::Error + Send + Sync>>) -> Error {
    Kind::TarRead(Archive::Rar, io::Error::other(error)).into()
}

pub(super) fn read(
    fs: &Filesystem,
    path: &Path,
    visit: &mut dyn FnMut(&mut dyn Entry) -> Result<()>,
) -> Result<()> {
    let mut archive = unrar_rs::RarArchive::open(fs.open(path).map_err(error)?).map_err(error)?;
    let format = archive.format();
    for index in 0..archive.len() {
        let info = archive.by_index(index).map_err(error)?.info().clone();
        if !info.is_directory
            && !info.is_symlink
            && !info.is_hardlink
            && !info.is_file_copy
            && info.unpacked_size.is_none()
        {
            return Err(error(io::Error::other("RAR entry has no declared size")));
        }
        let kind = if info.is_symlink {
            EntryKind::Symlink(archive.read_link_target(index, 16384).map_err(error)?)
        } else if info.is_hardlink || info.is_file_copy {
            EntryKind::Hardlink(archive.read_link_target(index, 16384).map_err(error)?)
        } else if info.is_directory {
            EntryKind::Dir
        } else {
            EntryKind::File
        };
        let mode =
            matches!(info.host_os, unrar_rs::HostOs::Unix).then_some(info.attributes.0 as u32);
        let valid = info
            .raw_name_bytes
            .as_ref()
            .is_none_or(|bytes| std::str::from_utf8(bytes).is_ok());
        let mut reader = archive.by_index(index).map_err(error)?;
        let mut entry = RarEntry {
            name: member_name(format, info.raw_name),
            valid,
            kind,
            size: info.unpacked_size.unwrap_or(0),
            mode,
            reader: &mut reader,
        };
        visit(&mut entry)?;
        if matches!(entry.kind, EntryKind::File) {
            io::copy(entry.reader, &mut io::sink()).map_err(error)?;
        }
    }
    Ok(())
}
/// The name of a member with `/` between the directories it is in. Before RAR5
/// they are separated by `\` wherever the archive was made, while in RAR5 that
/// is a part of the name like any other.
fn member_name(format: unrar_rs::ArchiveFormat, name: String) -> String {
    if format.is_rar4_family() {
        name.replace('\\', "/")
    } else {
        name
    }
}

struct RarEntry<'a> {
    name: String,
    valid: bool,
    kind: EntryKind,
    size: u64,
    mode: Option<u32>,
    reader: &'a mut dyn Read,
}
impl Entry for RarEntry<'_> {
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
        self.reader
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use terrarium::Memory;

    #[test]
    fn stored_member_and_corruption() {
        let bytes = include_bytes!("../../tests/cli/tool.rar");
        let fs = Memory::new();
        let path = Path::new("/tool.rar");
        fs.put(path, bytes).unwrap();
        assert_eq!(
            Archive::detect(&fs.clone().into(), path).unwrap(),
            Archive::Rar
        );
        let mut contents = String::new();
        read(&fs.clone().into(), path, &mut |entry| {
            assert_eq!(entry.name(), ("tool", true));
            assert_eq!(entry.mode().unwrap() & 0o111, 0o111);
            entry.reader().read_to_string(&mut contents).unwrap();
            Ok(())
        })
        .unwrap();
        assert_eq!(contents, "#!/bin/sh\necho hello\n");
        let mut damaged = bytes.to_vec();
        let index = damaged.len() - 8;
        damaged[index] ^= 1;
        fs.put(path, &damaged).unwrap();
        assert!(read(&fs.clone().into(), path, &mut |_| Ok(())).is_err());
    }
}
