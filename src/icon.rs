//! Icons in the menu of applications: those that the user has chosen, those in
//! packages, and the one for what has none.

pub mod find;
mod resize;

use std::fmt;
use std::io::{Cursor, Read};
use std::path::{Path, PathBuf};

use because::Context;
use ico::{IconDir, IconImage};
use roxmltree::{Document, ParsingOptions};
use terrarium::{Filesystem, Kind};

use crate::db::Checksum;
use crate::error::{Error, Message, Result, fail};
use crate::exe;
use crate::hex;
use crate::ui::{bytes, sanitize};
use crate::unpack::checksum;

/// The icon for what has none, which is also that of the site.
const HOUSE: &str = include_str!("icon/house.svg");

const PNG: &[u8] = b"\x89PNG\r\n\x1a\n";
const ICO: &[u8] = &[0, 0, 1, 0];
const SVG_NAMESPACE: &str = "http://www.w3.org/2000/svg";

/// How large the file of an icon can be, unless the user has chosen it.
pub const MAX_SIZE: u64 = 2 * 1024 * 1024;

/// The widest icon there is any use for. Those that the user has chosen are made
/// smaller if they are larger than this. Others are not used, since they could
/// claim to be that in order to use up memory.
const MAX_WIDTH: u32 = 1024;

/// How many images are looked at in one icon. Others claim to have more in order
/// to waste time, since all of them can be the same one.
pub const MAX_IMAGES: usize = 64;

/// What comes before the colors of a bitmap.
const BITMAP_HEADER: usize = 40;

/// How many of the icons in a program are named if there is no such icon.
const MAX_NAMES: usize = 20;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Format {
    Png,
    Svg,
}

impl Format {
    fn extension(self) -> &'static str {
        match self {
            Self::Png => "png",
            Self::Svg => "svg",
        }
    }
}

/// An icon that the user has chosen. This is the name of the file that stuva
/// keeps it in, which follows from what is in it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Icon {
    checksum: Checksum,
    format: Format,
}

impl Icon {
    /// The inverse of how it is displayed.
    pub fn from_text(text: &str) -> Option<Self> {
        let (name, extension) = text.split_once('.')?;

        let icon = Self {
            checksum: hex::decode(name)?,
            format: [Format::Png, Format::Svg]
                .into_iter()
                .find(|format| format.extension() == extension)?,
        };

        (icon.to_string() == text).then_some(icon)
    }

    pub fn extension(&self) -> &'static str {
        self.format.extension()
    }

    /// Whether it can be shown in any size.
    pub fn is_scalable(&self) -> bool {
        self.format == Format::Svg
    }

    /// Whether this is what is in a file.
    pub fn is(&self, data: &[u8]) -> bool {
        checksum(data) == self.checksum
    }

    /// What to put in an icon theme for the `data` which this is, by the
    /// directory for each size. All of them have `comment` in them.
    pub fn in_theme(&self, data: &[u8], comment: &str) -> Option<Vec<(String, Vec<u8>)>> {
        match self.format {
            Format::Png => resize::every_size(&resize::decode(data)?)
                .iter()
                .map(|image| {
                    let dir = format!("{0}x{0}", image.width());
                    Some((dir, png(image, Some(comment))?))
                })
                .collect(),
            Format::Svg => {
                let text = with_instruction(str::from_utf8(data).ok()?, comment)?;
                Some(vec![(String::from("scalable"), text.into_bytes())])
            }
        }
    }
}

/// How far into an SVG `comment` can be, for it to be found by reading the start
/// of it.
const WITHIN: usize = 2048;

/// Put `comment` in an SVG, where nothing that shows it cares. What something is
/// can be determined from how it starts, so it goes inside of it if that is not
/// too far in.
fn with_instruction(text: &str, comment: &str) -> Option<String> {
    let options = ParsingOptions {
        allow_dtd: true,
        ..ParsingOptions::default()
    };

    let document = Document::parse_with_options(text, options).ok()?;
    let start = document.root_element().range().start;

    let inside = end_of_tag(text.get(start..)?).map(|end| start + end);

    let at = inside.filter(|at| *at <= WITHIN).unwrap_or_else(|| {
        // Nothing can be before the declaration if there is one.
        let rest = text.trim_start_matches('\u{feff}').trim_start();
        let declared = rest.starts_with("<?xml").then(|| rest.find("?>")).flatten();
        text.len() - rest.len() + declared.map_or(0, |end| end + 2)
    });

    let (before, after) = text.split_at_checked(at)?;
    Some(format!("{before}<?stuva {comment}?>{after}"))
}

/// Where what is in an element starts, if there can be anything in it.
fn end_of_tag(text: &str) -> Option<usize> {
    let mut quote = None;
    let mut last = None;

    for (at, c) in text.char_indices() {
        match quote {
            Some(end) if c == end => quote = None,
            Some(_) => {}
            None if matches!(c, '"' | '\'') => quote = Some(c),
            None if c == '>' => return (last != Some('/')).then_some(at + 1),
            None => {}
        }

        last = Some(c);
    }

    None
}

impl fmt::Display for Icon {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}", hex::encode(&self.checksum), self.extension())
    }
}

/// What is in an icon, which is a PNG or an SVG.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Image {
    pub icon: Icon,
    pub data: Vec<u8>,
}

impl Image {
    fn new(format: Format, data: Vec<u8>) -> Self {
        let checksum = checksum(&data);
        let icon = Icon { checksum, format };
        Self { icon, data }
    }

    /// Read an icon from a file, going by what is in it rather than what it is
    /// called.
    pub fn read(fs: &Filesystem, path: &Path) -> Result<Self> {
        let mut data = Vec::new();

        fs.open(path)
            .and_then(|file| file.take(MAX_SIZE + 1).read_to_end(&mut data))
            .with_context(|| Message::ReadingIcon {
                path: path.to_owned(),
            })?;

        Self::parse(data).with_context(|| Message::BadIcon {
            path: path.to_owned(),
        })
    }

    /// Read an icon that the user has chosen from the first of `places` that
    /// there is something at. This can also be a program for Windows, perhaps
    /// followed by `#` and what one of the icons in it goes by. One that is larger
    /// than there is any use for is made smaller. This also returns what it could
    /// be called.
    pub fn choose(fs: &Filesystem, places: &[PathBuf]) -> Result<(Self, String)> {
        let first = places.first().context(Message::NowhereToLook)?;
        let found = places.iter().find_map(|place| locate(fs, place));
        // Whatever is wrong with it is found out by reading it.
        let (path, name) = found.unwrap_or((first, None));

        let mut data = Vec::new();

        let mut read = || {
            let mut file = fs.open(path)?;
            (&mut file).take(MAX_SIZE + 1).read_to_end(&mut data)?;

            // Anything else, such as a device, might never end.
            if is_file(fs, path) || data.starts_with(exe::MAGIC) {
                file.read_to_end(&mut data)?;
            }

            Ok::<_, std::io::Error>(())
        };

        read().with_context(|| Message::ReadingIcon {
            path: path.to_owned(),
        })?;

        let image = match name {
            _ if data.starts_with(exe::MAGIC) => Self::from_program(&data, name),
            Some(name) => Err(Error::from(Message::IconOfOther {
                name: name.to_owned(),
            })),
            None => Self::parse_chosen(data).and_then(Self::shrink),
        };

        let image = image.with_context(|| Message::BadIcon {
            path: path.to_owned(),
        })?;

        let stem = path.file_stem().unwrap_or_default().to_string_lossy();

        let called = match name {
            Some(name) => format!("{stem}-{name}"),
            None => stem.into_owned(),
        };

        Ok((image, called))
    }

    /// One of the icons in a program for Windows.
    fn from_program(data: &[u8], name: Option<&str>) -> Result<Self> {
        if let Some(image) = exe::image(data, name).and_then(|image| png(&image, None)) {
            return Ok(Self::new(Format::Png, image));
        }

        let names = exe::names(data);

        if names.is_empty() {
            fail!(Message::NoIcons);
        }

        let is_there = |name: &str| names.iter().any(|n| n.eq_ignore_ascii_case(name));

        let what = match name {
            Some(name) if !is_there(name) => format!("there is no icon {name} in it"),
            Some(name) => format!("the icon {name} in it is damaged"),
            None => String::from("the icon of it is damaged"),
        };

        let shown = names.iter().take(MAX_NAMES).map(|name| sanitize(name));
        let shown = shown.collect::<Vec<_>>().join(", ");

        let more = match names.len().checked_sub(MAX_NAMES) {
            Some(more @ 1..) => format!(" and {more} more"),
            _ => String::new(),
        };

        fail!(Message::NoSuchIcon {
            what,
            names: format!("{shown}{more}"),
        })
    }

    /// How wide and high it is, if that is anything in particular.
    pub fn size(&self) -> Option<(u32, u32)> {
        if self.icon.is_scalable() {
            return None;
        }

        let reader = png::Decoder::new(Cursor::new(&self.data))
            .read_info()
            .ok()?;
        Some(reader.info().size())
    }

    /// Make it as large as there is any use for, if it is larger.
    fn shrink(self) -> Result<Self> {
        if self
            .size()
            .is_none_or(|(width, height)| width.max(height) <= MAX_WIDTH)
        {
            return Ok(self);
        }

        let image = resize::decode(&self.data).map(|image| resize::within(&image, MAX_WIDTH));
        let data = image.and_then(|image| png(&image, None));
        Ok(Self::new(Format::Png, data.context(Message::NotResized)?))
    }

    /// Parse an icon out of a package, which is not used if it is too large.
    pub fn parse(data: Vec<u8>) -> Result<Self> {
        if data.len() as u64 > MAX_SIZE {
            fail!(Message::LargerThan {
                max: bytes(MAX_SIZE)
            });
        }

        Self::parse_within(data, MAX_WIDTH)
    }

    /// Parse an icon that the user has chosen, however large it is.
    pub fn parse_chosen(data: Vec<u8>) -> Result<Self> {
        Self::parse_within(data, u32::MAX)
    }

    fn parse_within(data: Vec<u8>, max: u32) -> Result<Self> {
        if data.starts_with(PNG) {
            check_png(&data, max)?;
            return Ok(Self::new(Format::Png, data));
        }

        if data.starts_with(ICO) {
            let image = from_ico(&data, max).and_then(|image| png(&image, None));
            let image = image.context(Message::NoImage)?;
            return Ok(Self::new(Format::Png, image));
        }

        match std::str::from_utf8(&data) {
            Ok(text)
                if text
                    .trim_start_matches('\u{feff}')
                    .trim_start()
                    .starts_with('<') =>
            {
                check_svg(text)?;
                Ok(Self::new(Format::Svg, data))
            }
            _ => fail!(Message::NotImage),
        }
    }
}

/// Whether there is a file at a path, or a link to one.
pub fn is_file(fs: &Filesystem, path: &Path) -> bool {
    let metadata = fs
        .canonicalize(path)
        .and_then(|path| fs.symlink_metadata(&path));
    metadata.is_ok_and(|metadata| metadata.kind() == Kind::File)
}

/// Tell the path of a file apart from which icon in it is meant. Both can have a
/// `#` in them, so this goes by what is there. `None` if there is no such file.
fn locate<'a>(fs: &Filesystem, place: &'a Path) -> Option<(&'a Path, Option<&'a str>)> {
    if is_file(fs, place) {
        return Some((place, None));
    }

    let text = place.to_str()?;

    text.match_indices('#').find_map(|(at, separator)| {
        let path = Path::new(text.get(..at)?);
        let name = text.get(at + separator.len()..)?;
        is_file(fs, path).then_some((path, Some(name)))
    })
}

/// The icon for what has none, as an SVG with `comment` in it.
pub fn house(comment: &str) -> Vec<u8> {
    // What something is gets determined from how it starts, so this can't come
    // first.
    HOUSE
        .replacen('\n', &format!("\n<desc>{comment}</desc>\n"), 1)
        .into_bytes()
}

fn check_png(data: &[u8], max: u32) -> Result<()> {
    let mut reader = png::Decoder::new(Cursor::new(data))
        .read_info()
        .context(Message::DamagedPng)?;
    let (width, height) = reader.info().size();

    if width > max || height > max {
        fail!(Message::WiderThan { width, height, max });
    }

    // One at a time, since it might not be as large as it claims to be.
    while reader.next_row().context(Message::DamagedPng)?.is_some() {}
    Ok(())
}

fn check_svg(text: &str) -> Result<()> {
    let options = ParsingOptions {
        // Some programs put one in everything that they export.
        allow_dtd: true,
        ..ParsingOptions::default()
    };

    let document = Document::parse_with_options(text, options).context(Message::InvalidSvg)?;

    if !document.root_element().has_tag_name((SVG_NAMESPACE, "svg")) {
        fail!(Message::NotSvg);
    }

    Ok(())
}

/// The largest image in an `.ico` file, out of those which are at most `max`
/// pixels wide and high.
fn from_ico(data: &[u8], max: u32) -> Option<IconImage> {
    let (header, entries) = data.split_first_chunk::<6>()?;
    let [.., count0, count1] = *header;
    let count = usize::from(u16::from_le_bytes([count0, count1]));

    largest(
        entries
            .as_chunks::<16>()
            .0
            .iter()
            .take(count.min(MAX_IMAGES))
            .filter_map(|entry| {
                let [info @ .., s0, s1, s2, s3, o0, o1, o2, o3] = entry;
                let size = usize::try_from(u32::from_le_bytes([*s0, *s1, *s2, *s3])).ok()?;
                let start = usize::try_from(u32::from_le_bytes([*o0, *o1, *o2, *o3])).ok()?;
                decode_within(info, data.get(start..start.checked_add(size)?)?, max)
            }),
    )
}

/// The largest out of several images, which come with how many bits their colors
/// have. Those with more are preferred if they are the same size.
pub fn largest(images: impl Iterator<Item = (u16, IconImage)>) -> Option<IconImage> {
    images
        // The last one of those which are the same is returned.
        .max_by_key(|(bits, image)| (image.width(), *bits))
        .map(|(_, image)| image)
}

/// Decode an image out of an icon, where `info` is what it says about it before
/// telling where it is.
pub fn decode(info: &[u8; 8], image: &[u8]) -> Option<(u16, IconImage)> {
    decode_within(info, image, MAX_WIDTH)
}

fn decode_within(info: &[u8; 8], image: &[u8], max: u32) -> Option<(u16, IconImage)> {
    let [.., bits0, bits1] = info;

    let padded = with_every_color(image);
    let image = padded.as_deref().unwrap_or(image);

    let mut file = vec![0, 0, 1, 0, 1, 0];
    file.extend_from_slice(info);
    file.extend_from_slice(&u32::try_from(image.len()).ok()?.to_le_bytes());
    file.extend_from_slice(&22u32.to_le_bytes());
    file.extend_from_slice(image);

    let icon = IconDir::read(Cursor::new(file)).ok()?;
    let entry = icon.entries().first()?;

    if entry.width() > max || entry.height() > max {
        return None;
    }

    Some((u16::from_le_bytes([*bits0, *bits1]), entry.decode().ok()?))
}

/// Add the colors that a bitmap does not have, which are black, if it has fewer
/// than its pixels can refer to. Decoding one with a pixel of a color which is not
/// there panics.
fn with_every_color(image: &[u8]) -> Option<Vec<u8>> {
    if image.starts_with(PNG) {
        return None;
    }

    let (header, rest) = image.split_at_checked(BITMAP_HEADER)?;
    let depth = u16::from_le_bytes(*header.get(14..)?.first_chunk()?);
    let used = u32::from_le_bytes(*header.get(32..)?.first_chunk()?);

    let all = match depth {
        1 | 4 | 8 => 1usize << depth,
        _ => return None,
    };

    let used = usize::try_from(used).ok()?;

    if used == 0 || used >= all {
        return None;
    }

    let (colors, pixels) = rest.split_at_checked(used * 4)?;

    let mut out = header.get(..32)?.to_vec();
    // All of them, however many that is.
    out.extend([0; 4]);
    out.extend(header.get(36..)?);
    out.extend(colors);
    out.resize(BITMAP_HEADER + all * 4, 0);
    out.extend(pixels);
    Some(out)
}

/// Encode a PNG again, with `comment` in it.
pub fn with_comment(data: &[u8], comment: &str) -> Option<Vec<u8>> {
    png(&IconImage::read_png(Cursor::new(data)).ok()?, Some(comment))
}

/// Encode an image as a PNG, with `comment` in it.
pub fn png(image: &IconImage, comment: Option<&str>) -> Option<Vec<u8>> {
    let mut out = Vec::new();

    let mut encoder = png::Encoder::new(&mut out, image.width(), image.height());
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);

    if let Some(comment) = comment {
        encoder
            .add_text_chunk(String::from("Comment"), comment.to_owned())
            .ok()?;
    }

    let mut writer = encoder.write_header().ok()?;
    writer.write_image_data(image.rgba_data()).ok()?;
    writer.finish().ok()?;
    Some(out)
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use ico::{IconDir, IconDirEntry, IconImage, ResourceType};

    use super::{Format, Icon, Image, MAX_SIZE, check_svg, house, png};

    fn image(size: u32, color: u8) -> IconImage {
        let pixels = [color, 0, 0, 255].repeat((size * size) as usize);
        IconImage::from_rgba_data(size, size, pixels)
    }

    fn ico(images: &[IconImage]) -> Vec<u8> {
        let mut icon = IconDir::new(ResourceType::Icon);

        for image in images {
            icon.add_entry(IconDirEntry::encode(image).unwrap());
        }

        let mut out = Vec::new();
        icon.write(&mut out).unwrap();
        out
    }

    #[track_caller]
    fn fails(data: impl Into<Vec<u8>>, expected: &str) {
        let error = format!("{:#}", Image::parse(data.into()).unwrap_err());
        assert!(error.contains(expected), "{error}");
    }

    #[test]
    fn names() {
        let name = "000102030405060708090a0b0c0d0eff.svg";
        assert_eq!(Icon::from_text(name).unwrap().to_string(), name);

        for other in [
            "",
            "a.svg",
            "000102030405060708090a0b0c0d0eff",
            "000102030405060708090a0b0c0d0eff.ico",
            "000102030405060708090a0b0c0d0eff.svg.svg",
            "000102030405060708090A0B0C0D0EFF.svg",
            "../02030405060708090a0b0c0d0eff.svg",
        ] {
            assert_eq!(Icon::from_text(other), None, "{other}");
        }
    }

    /// A bitmap which only has the first of its 256 colors, and one pixel after
    /// another starting with `first`.
    fn bitmap(first: u8) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend(40u32.to_le_bytes());
        out.extend(16i32.to_le_bytes());
        out.extend(32i32.to_le_bytes());
        out.extend(1u16.to_le_bytes());
        out.extend(8u16.to_le_bytes());
        out.extend([0; 16]);
        out.extend(1u32.to_le_bytes());
        out.extend([0; 4]);
        out.extend([3, 2, 1, 0]);
        out.resize(out.len() + 256, 0);
        let at = out.len() - 256;
        out[at] = first;
        out.resize(out.len() + 16 * 4, 0);
        out
    }

    #[test]
    fn colors_which_are_not_there() {
        for first in [0, 5, 255] {
            let data = bitmap(first);
            let info = [16, 16, 0, 0, 1, 0, 8, 0];
            let (_, image) = super::decode(&info, &data).unwrap();
            assert_eq!(image.rgba_data()[4 * 16 * 15 + 4..][..3], [1, 2, 3]);

            let color = if first == 0 { [1, 2, 3] } else { [0; 3] };
            assert_eq!(image.rgba_data()[4 * 16 * 15..][..3], color);
        }
    }

    #[test]
    fn many_images() {
        let mut images = vec![image(16, 1); super::MAX_IMAGES];
        images.push(image(32, 2));

        let found = super::from_ico(&ico(&images), 1024).unwrap();
        assert_eq!(found.width(), 16);
    }

    #[test]
    fn pngs() {
        let data = png(&image(1024, 1), None).unwrap();
        let icon = Image::parse(data.clone()).unwrap();
        assert_eq!((&icon.data, icon.icon.format), (&data, Format::Png));

        fails(png(&image(1025, 1), None).unwrap(), "it is 1025x1025");
        fails(&data[..data.len() / 2], "damaged");
        fails(&data[..20], "damaged");

        // This is what is read, so it does not matter what comes after it.
        let mut large = data;
        large.resize(MAX_SIZE as usize, 0);
        assert!(Image::parse(large.clone()).is_ok());
        large.push(0);
        fails(large, "it is larger than 2.0 MiB");
    }

    #[test]
    fn larger_than_there_is_use_for() {
        let wide = IconImage::from_rgba_data(3000, 1500, [9, 8, 7, 255].repeat(3000 * 1500));
        let chosen = Image::parse_chosen(png(&wide, None).unwrap()).unwrap();
        assert_eq!(chosen.size(), Some((3000, 1500)));

        let small = chosen.shrink().unwrap();
        assert_eq!(small.size(), Some((1024, 512)));
        let read = IconImage::read_png(Cursor::new(&small.data)).unwrap();
        assert!(
            read.rgba_data()
                .as_chunks::<4>()
                .0
                .iter()
                .all(|p| *p == [9, 8, 7, 255])
        );
        // Which it is left as from then on.
        assert_eq!(small.clone().shrink().unwrap(), small);

        let thin = IconImage::from_rgba_data(5000, 1, [1; 4].repeat(5000));
        let thin = Image::parse_chosen(png(&thin, None).unwrap()).unwrap();
        assert_eq!(thin.shrink().unwrap().size(), Some((1024, 1)));

        // The size that it claims to have is not made room for.
        let mut data = Vec::new();
        let mut encoder = png::Encoder::new(&mut data, 2_000_000, 2_000_000);
        encoder.set_color(png::ColorType::Rgba);
        drop(encoder.write_header().unwrap());
        let error = format!("{:#}", Image::parse_chosen(data).unwrap_err());
        assert!(error.contains("damaged"), "{error}");
    }

    #[test]
    fn icos() {
        let images = [image(16, 1), image(48, 2), image(32, 3)];
        let data = ico(&images);
        let icon = Image::parse(data.clone()).unwrap();
        assert_eq!(icon.icon.format, Format::Png);

        let read = |icon: &Image| IconImage::read_png(Cursor::new(&icon.data)).unwrap();
        assert_eq!(read(&icon).rgba_data(), image(48, 2).rgba_data());

        // The largest one that is all there.
        let largest_last = ico(&[image(16, 1), image(32, 3), image(48, 2)]);
        let cut = &largest_last[..largest_last.len() - 1];
        assert_eq!(read(&Image::parse(cut.to_vec()).unwrap()).width(), 32);

        let none = "there is no image in it";
        fails(ico(&[]), none);
        fails(ico(&[image(1025, 1)]), none);
        fails([0, 0, 1, 0], none);

        let mut cursor = data.clone();
        cursor[2] = 2;
        fails(cursor, "it is not a PNG");

        // Damaged in any way.
        for at in 0..data.len().min(200) {
            let mut data = data.clone();
            data[at] ^= 0xff;
            _ = Image::parse(data);
        }
    }

    #[test]
    fn svgs() {
        let root = r#"<svg xmlns="http://www.w3.org/2000/svg"/>"#;

        for text in [
            root.to_owned(),
            format!("\u{feff}<?xml version=\"1.0\"?>\n<!-- a -->\n{root}\n"),
            format!(
                "<!DOCTYPE svg PUBLIC \"-//W3C//DTD SVG 1.1//EN\" \"http://www.w3.org/Graphics/SVG/1.1/DTD/svg11.dtd\">\n{root}"
            ),
            String::from(
                "<!DOCTYPE svg [<!ENTITY ns \"http://www.w3.org/2000/svg\">]><svg xmlns=\"&ns;\"/>",
            ),
            String::from(r#"<s:svg xmlns:s="http://www.w3.org/2000/svg"><s:g/></s:svg>"#),
        ] {
            let icon = Image::parse(text.clone().into_bytes()).unwrap();
            assert_eq!(icon.data, text.as_bytes());
            assert_eq!(icon.icon.format, Format::Svg);
        }

        for (text, expected) in [
            ("", "it is not a PNG, SVG or .ico file"),
            ("svg", "it is not a PNG, SVG or .ico file"),
            ("<svg/>", "it is XML, but not an SVG"),
            ("<html><svg/></html>", "it is XML, but not an SVG"),
            ("<!DOCTYPE html><p>a", "it is not a valid SVG"),
            (root.trim_end_matches("/>"), "it is not a valid SVG"),
        ] {
            fails(text, expected);
        }
    }

    #[test]
    fn hostile_svgs() {
        let root = r#"<svg xmlns="http://www.w3.org/2000/svg">"#;

        // Either outcome is fine, as long as there is one.
        let deep = format!("{root}{}", "<g>".repeat(500_000));
        assert!(check_svg(&deep).is_err());
        let deep = format!("{deep}{}</svg>", "</g>".repeat(500_000));
        _ = check_svg(&deep);

        let mut entities = String::from("<!ENTITY a0 \"aaaaaaaaaa\">");

        for i in 1..20 {
            let inner = format!("&a{};", i - 1).repeat(10);
            entities.push_str(&format!("<!ENTITY a{i} \"{inner}\">"));
        }

        let laughs = format!("<!DOCTYPE svg [{entities}]>{root}&a19;</svg>");
        assert!(check_svg(&laughs).is_err());
    }

    #[test]
    fn themed() {
        let comment = "\n# stuva-package: a--b\n";
        let root = r#"<svg xmlns="http://www.w3.org/2000/svg""#;
        let long = format!("<!-- {} -->", "a".repeat(5000));

        for (text, is_inside) in [
            (format!("{root}><g/></svg>"), true),
            (format!("{root} id=\"a>b\" class='/'>\n</svg>"), true),
            (format!("<?xml version=\"1.0\"?>\n{root}></svg>"), true),
            (format!("{root}/>"), false),
            (format!("\u{feff}<?xml version=\"1.0\"?>{root} />"), false),
            (format!("{long}{root}></svg>"), false),
            (format!("<?xml version=\"1.0\"?>{long}{root}></svg>"), false),
        ] {
            let image = Image::parse(text.clone().into_bytes()).unwrap();
            let [(dir, data)] = image
                .icon
                .in_theme(&image.data, comment)
                .unwrap()
                .try_into()
                .unwrap();
            assert_eq!(dir, "scalable");

            // It still is one, and all of what it was is there.
            let out = String::from_utf8(data.clone()).unwrap();
            assert_eq!(Image::parse(data).unwrap().icon.format, Format::Svg);
            let added = format!("<?stuva {comment}?>");
            assert_eq!(out.replacen(&added, "", 1), text);

            let at = out.find(&added).unwrap();
            assert!(at + added.len() <= 4096, "{at}");
            assert_eq!(out.find("<svg").unwrap() < at, is_inside, "{text}");
        }

        let image = Image::parse(png(&image(40, 1), None).unwrap()).unwrap();
        let sizes = image.icon.in_theme(&image.data, comment).unwrap();
        let dirs = sizes.iter().map(|(dir, _)| dir.as_str());
        assert_eq!(
            dirs.collect::<Vec<_>>(),
            ["16x16", "24x24", "32x32", "48x48"]
        );

        for (_, data) in sizes {
            let head = String::from_utf8_lossy(&data[..data.len().min(200)]).into_owned();
            assert!(head.lines().any(|line| line == comment.trim()), "{head}");
        }
    }

    #[test]
    fn house_is_an_icon() {
        let data = house("\na comment\n");
        let text = String::from_utf8(data.clone()).unwrap();
        assert!(text.starts_with("<svg "), "{text}");
        assert!(text.contains("\na comment\n"), "{text}");
        assert_eq!(Image::parse(data).unwrap().icon.format, Format::Svg);
    }
}
