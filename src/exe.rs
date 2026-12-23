//! What is bundled with programs for Windows, which is the only place that they
//! have an icon and a title.

use ico::IconImage;
use object::LittleEndian as LE;
use object::pe::{
    self, ImageDosHeader, ImageNtHeaders32, ImageNtHeaders64, ImageResourceDirectoryEntry,
};
use object::read::pe::{
    DataDirectories, ImageNtHeaders, ResourceDirectory, ResourceDirectoryTable, ResourceNameOrId,
    SectionTable, optional_header_magic,
};

use crate::icon;

/// The longest title which makes sense in a menu.
const MAX_TITLE: usize = 64;

/// How many icons are looked at in a program. Others claim to have more in order
/// to waste time.
const MAX_ICONS: usize = 512;

/// What programs and libraries for Windows start with.
pub const MAGIC: &[u8] = b"MZ";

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
        icon: resources
            .groups()
            .first()
            .and_then(|entry| resources.icon(entry))
            .and_then(|icon| icon::png(&icon, Some(comment))),
        title: resources.title(),
    }
}

/// One of the icons in a program.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Icon {
    /// What it goes by in the program, which often is a number.
    pub name: String,
    /// The size of its largest image.
    pub width: u32,
    pub height: u32,
    /// Whether it is the one that Windows uses for the program.
    pub is_main: bool,
}

/// Every icon in a program which is not damaged.
pub fn icons(data: &[u8]) -> Vec<Icon> {
    let Some(resources) = Resources::parse(data) else {
        return Vec::new();
    };

    let icons = resources.groups().iter().enumerate();

    icons
        .filter_map(|(at, entry)| {
            let image = resources.icon(entry)?;

            Some(Icon {
                name: resources.name(entry)?,
                width: image.width(),
                height: image.height(),
                is_main: at == 0,
            })
        })
        .collect()
}

/// What the icons in a program go by, including those which are damaged.
pub fn names(data: &[u8]) -> Vec<String> {
    let Some(resources) = Resources::parse(data) else {
        return Vec::new();
    };

    let groups = resources.groups().iter();
    groups.filter_map(|entry| resources.name(entry)).collect()
}

/// The largest image of the icon in a program that goes by `name`, or else of
/// the one that Windows uses for it.
pub fn image(data: &[u8], name: Option<&str>) -> Option<IconImage> {
    let resources = Resources::parse(data)?;

    let entry = resources.groups().iter().find(|entry| {
        name.is_none_or(|name| {
            // Windows does not care about the case either.
            let found = resources.name(entry);
            found.is_some_and(|found| found.eq_ignore_ascii_case(name))
        })
    })?;

    resources.icon(entry)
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

        self.content(entry)
    }

    /// What is in the resource that an entry is for.
    fn content(&self, entry: &ImageResourceDirectoryEntry) -> Option<&'a [u8]> {
        // There is one for each language.
        let languages = entry.data(self.directory).ok()?.table()?;
        let entry = languages.entries.first()?.data(self.directory).ok()?;
        let entry = entry.data()?;

        let data = self
            .sections
            .pe_data_at(self.data, entry.offset_to_data.get(LE))?;
        data.get(..usize::try_from(entry.size.get(LE)).ok()?)
    }

    /// The entries of the icons, where the first one is what Windows uses for
    /// the program.
    fn groups(&self) -> &'a [ImageResourceDirectoryEntry] {
        let entries = self.table(pe::RT_GROUP_ICON).map(|table| table.entries);
        let entries = entries.unwrap_or_default();
        entries.get(..MAX_ICONS).unwrap_or(entries)
    }

    /// What a resource goes by.
    fn name(&self, entry: &ImageResourceDirectoryEntry) -> Option<String> {
        match entry.name_or_id() {
            ResourceNameOrId::Id(id) => Some(id.to_string()),
            ResourceNameOrId::Name(name) => name.to_string_lossy(self.directory).ok(),
        }
    }

    /// The largest image of an icon.
    fn icon(&self, entry: &ImageResourceDirectoryEntry) -> Option<IconImage> {
        let group = self.content(entry)?;
        let (_, entries) = group.split_at_checked(6)?;

        let entries = entries.as_chunks::<14>().0.iter().take(icon::MAX_IMAGES);
        icon::largest(entries.filter_map(|entry| self.image(entry)))
    }

    /// Decode one of the images in an icon, which are stored as they are in an
    /// `.ico` file other than that the image itself is somewhere else.
    fn image(&self, entry: &[u8; 14]) -> Option<(u16, IconImage)> {
        let [info @ .., _, _, _, _, id0, id1] = entry;
        let image = self.get(pe::RT_ICON, Some(u16::from_le_bytes([*id0, *id1])))?;
        icon::decode(info, image)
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

/// Shared with the tests of the command line.
#[cfg(test)]
#[path = "../tests/cli/windows.rs"]
mod windows;

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use ico::{IconDirEntry, IconImage};

    use super::{Bundled, Icon, icons, image as image_of, names, read};

    use super::windows::{Id, windows_program, windows_program_with};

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
    fn several_icons() {
        let [a, b, c] = [(16, 1), (48, 2), (32, 3)]
            .map(|(size, color)| IconDirEntry::encode_as_png(&image(size, color)).unwrap());

        let exe = windows_program_with(
            true,
            None,
            &[
                (Id::Text("MAINICON"), &[(16, a.data())]),
                (Id::Number(2), &[(16, a.data()), (48, b.data())]),
                (Id::Number(7), &[(64, b"x")]),
                (Id::Number(101), &[(32, c.data())]),
            ],
        );

        let icon = |name: &str, size, is_main| Icon {
            name: name.to_owned(),
            width: size,
            height: size,
            is_main,
        };

        let expected = [
            icon("MAINICON", 16, true),
            icon("2", 48, false),
            icon("101", 32, false),
        ];

        assert_eq!(icons(&exe), expected);
        assert_eq!(names(&exe), ["MAINICON", "2", "7", "101"]);

        for (name, expected) in [
            (None, Some(1)),
            (Some("MAINICON"), Some(1)),
            (Some("mainicon"), Some(1)),
            (Some("2"), Some(2)),
            (Some("101"), Some(3)),
            (Some("7"), None),
            (Some("1"), None),
            (Some(""), None),
        ] {
            let found = image_of(&exe, name).map(|image| image.rgba_data()[0]);
            assert_eq!(found, expected, "{name:?}");
        }

        // The same one as when nothing is chosen.
        let main = read(&exe, "").icon.unwrap();
        let main = IconImage::read_png(Cursor::new(main)).unwrap();
        assert_eq!(main.rgba_data(), image(16, 1).rgba_data());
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
        let images = [(16, icon.data())];
        let groups = [(Id::Text("a"), &images[..]), (Id::Number(1), &images[..])];
        let exe = windows_program_with(true, Some("a"), &groups);

        let read = |exe: &[u8]| {
            read(exe, "");
            icons(exe);
            names(exe);
            image_of(exe, Some("1"));
        };

        for len in 0..exe.len() {
            read(&exe[..len]);
        }

        for at in 0..exe.len() {
            let mut exe = exe.clone();
            exe[at] ^= 0xff;
            read(&exe);
        }
    }
}
