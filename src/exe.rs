//! What is bundled with programs for Windows, which is the only place that they
//! have an icon and a title.

use std::io::Cursor;

use ico::{IconDir, IconImage};
use object::LittleEndian as LE;
use object::pe::{self, ImageDosHeader, ImageNtHeaders32, ImageNtHeaders64};
use object::read::pe::{
    DataDirectories, ImageNtHeaders, ResourceDirectory, ResourceDirectoryTable, SectionTable,
    optional_header_magic,
};

/// The widest icon there is any use for. Others claim to be larger in order to
/// use up memory.
const MAX_WIDTH: u32 = 1024;

/// The longest title which makes sense in a menu.
const MAX_TITLE: usize = 64;

/// What could be found in a program.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Bundled {
    /// The largest icon, as a PNG.
    pub icon: Option<Vec<u8>>,
    /// What the program calls itself.
    pub title: Option<String>,
}

/// Read what is bundled with a program, where `comment` is put in the icon.
/// Anything that is missing or damaged is left out.
pub fn read(data: &[u8], comment: &str) -> Bundled {
    let Some(resources) = Resources::parse(data) else {
        return Bundled::default();
    };

    Bundled {
        icon: resources.icon().and_then(|icon| png(&icon, comment)),
        title: resources.title(),
    }
}

struct Resources<'a> {
    data: &'a [u8],
    sections: SectionTable<'a>,
    directory: ResourceDirectory<'a>,
}

impl<'a> Resources<'a> {
    fn parse(data: &'a [u8]) -> Option<Self> {
        let offset = ImageDosHeader::parse(data).ok()?.nt_headers_offset();

        let (sections, directories) = match optional_header_magic(data).ok()? {
            pe::IMAGE_NT_OPTIONAL_HDR32_MAGIC => headers::<ImageNtHeaders32>(data, offset)?,
            pe::IMAGE_NT_OPTIONAL_HDR64_MAGIC => headers::<ImageNtHeaders64>(data, offset)?,
            _ => return None,
        };

        let directory = directories.resource_directory(data, &sections).ok()??;

        Some(Self {
            data,
            sections,
            directory,
        })
    }

    /// The resources of a type, which are in the order that Windows looks for
    /// them.
    fn table(&self, kind: u16) -> Option<ResourceDirectoryTable<'a>> {
        let root = self.directory.root().ok()?;
        let entry = root
            .entries
            .iter()
            .find(|entry| entry.name_or_id().id() == Some(kind))?;
        entry.data(self.directory).ok()?.table()
    }

    /// The first resource of a type, or the one with the given id.
    fn get(&self, kind: u16, id: Option<u16>) -> Option<&'a [u8]> {
        let table = self.table(kind)?;

        let entry = table
            .entries
            .iter()
            .find(|entry| id.is_none() || entry.name_or_id().id() == id)?;

        // There is one for each language.
        let languages = entry.data(self.directory).ok()?.table()?;
        let entry = languages.entries.first()?.data(self.directory).ok()?;
        let entry = entry.data()?;

        let data = self
            .sections
            .pe_data_at(self.data, entry.offset_to_data.get(LE))?;
        data.get(..usize::try_from(entry.size.get(LE)).ok()?)
    }

    /// The largest image of the first icon, which is the one Windows uses for
    /// the program.
    fn icon(&self) -> Option<IconImage> {
        let group = self.get(pe::RT_GROUP_ICON, None)?;
        let (_, entries) = group.split_at_checked(6)?;

        entries
            .as_chunks::<14>()
            .0
            .iter()
            .filter_map(|entry| self.image(entry))
            // The last one of those which are the same is returned, so this
            // prefers those with more colors.
            .max_by_key(|(bits, image)| (image.width(), *bits))
            .map(|(_, image)| image)
    }

    /// Decode one of the images in an icon, which are stored as they are in an
    /// `.ico` file other than that the image itself is somewhere else.
    fn image(&self, entry: &[u8; 14]) -> Option<(u16, IconImage)> {
        let [info @ .., _, _, _, _, id0, id1] = entry;
        let [_, _, _, _, _, _, bits0, bits1] = info;
        let image = self.get(pe::RT_ICON, Some(u16::from_le_bytes([*id0, *id1])))?;

        let mut file = vec![0, 0, 1, 0, 1, 0];
        file.extend_from_slice(info);
        file.extend_from_slice(&u32::try_from(image.len()).ok()?.to_le_bytes());
        file.extend_from_slice(&22u32.to_le_bytes());
        file.extend_from_slice(image);

        let icon = IconDir::read(Cursor::new(file)).ok()?;
        let entry = icon.entries().first()?;

        if entry.width() > MAX_WIDTH || entry.height() > MAX_WIDTH {
            return None;
        }

        Some((u16::from_le_bytes([*bits0, *bits1]), entry.decode().ok()?))
    }

    /// The description of the program, which is what Windows shows as its name.
    fn title(&self) -> Option<String> {
        let version = self.get(pe::RT_VERSION, None)?;

        let words = version
            .as_chunks::<2>()
            .0
            .iter()
            .map(|word| u16::from_le_bytes(*word))
            .collect::<Vec<_>>();

        let key = "FileDescription\0".encode_utf16().collect::<Vec<_>>();
        let at = words.windows(key.len()).position(|w| w == key)?;

        // The key comes after the size of the entry, that of the value and its
        // type. It is padded, and so is the value.
        if *words.get(at.checked_sub(2)?)? == 0 {
            return None;
        }

        let value = words
            .get(at + key.len()..)?
            .iter()
            .copied()
            .skip_while(|word| *word == 0)
            .take_while(|word| *word != 0)
            .collect::<Vec<_>>();

        let title = String::from_utf16(&value).ok()?;
        let title = title.trim();

        let valid = !title.is_empty()
            && title.chars().count() <= MAX_TITLE
            && !title.chars().any(char::is_control);

        valid.then(|| title.to_owned())
    }
}

fn headers<T: ImageNtHeaders>(
    data: &[u8],
    offset: u32,
) -> Option<(SectionTable<'_>, DataDirectories<'_>)> {
    let mut offset = u64::from(offset);
    let (headers, directories) = T::parse(data, &mut offset).ok()?;
    Some((headers.sections(data, offset).ok()?, directories))
}

fn png(image: &IconImage, comment: &str) -> Option<Vec<u8>> {
    let mut out = Vec::new();

    let mut encoder = png::Encoder::new(&mut out, image.width(), image.height());
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    encoder
        .add_text_chunk(String::from("Comment"), comment.to_owned())
        .ok()?;

    let mut writer = encoder.write_header().ok()?;
    writer.write_image_data(image.rgba_data()).ok()?;
    writer.finish().ok()?;
    Some(out)
}

/// Shared with the tests of the command line.
#[cfg(test)]
#[path = "../tests/cli/windows.rs"]
mod windows;

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use ico::{IconDirEntry, IconImage};

    use super::{Bundled, read};

    use super::windows::windows_program;

    fn image(size: u32, color: u8) -> IconImage {
        let pixels = [color, 0, 0, 255].repeat((size * size) as usize);
        IconImage::from_rgba_data(size, size, pixels)
    }

    #[test]
    fn reads_what_is_bundled() {
        let small = IconDirEntry::encode_as_png(&image(16, 1)).unwrap();
        let large = IconDirEntry::encode_as_bmp(&image(48, 2)).unwrap();

        // Damaged, despite being the largest.
        let images = [(16, small.data()), (48, large.data()), (64, &b"x"[..])];
        let exe = windows_program(true, Some("The Tool"), &images);

        let found = read(&exe, "a comment");
        assert_eq!(found.title.as_deref(), Some("The Tool"));

        let png = found.icon.unwrap();
        assert_eq!(
            IconImage::read_png(Cursor::new(&png)).unwrap().rgba_data(),
            image(48, 2).rgba_data()
        );
        assert!(png.windows(9).any(|w| w == b"a comment"));
    }

    #[test]
    fn nothing_bundled() {
        assert_eq!(
            read(&windows_program(true, None, &[]), ""),
            Bundled::default()
        );

        for title in ["", "a\nb", &"a".repeat(65)] {
            let exe = windows_program(true, Some(title), &[]);
            assert_eq!(read(&exe, ""), Bundled::default(), "{title}");
        }
    }

    #[test]
    fn damaged() {
        let icon = IconDirEntry::encode_as_png(&image(16, 1)).unwrap();
        let exe = windows_program(true, Some("a"), &[(16, icon.data())]);

        for len in 0..exe.len() {
            read(&exe[..len], "");
        }

        for at in 0..exe.len() {
            let mut exe = exe.clone();
            exe[at] ^= 0xff;
            read(&exe, "");
        }
    }
}
