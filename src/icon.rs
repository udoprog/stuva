//! Icons in the menu of applications: those that the user has chosen, those in
//! packages, and the one for what has none.

pub mod find;

use std::fmt;
use std::io::{Cursor, Read};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow, bail};
use ico::{IconDir, IconImage};
use roxmltree::{Document, ParsingOptions};

use crate::db::Checksum;
use crate::exe;
use crate::fs::{Filesystem, Kind};
use crate::hex;
use crate::ui::{bytes, sanitize};
use crate::unpack::checksum;

/// The icon for what has none, which is also that of the site.
const HOUSE: &str = include_str!("icon/house.svg");

const PNG: &[u8] = b"\x89PNG\r\n\x1a\n";
const ICO: &[u8] = &[0, 0, 1, 0];
const SVG_NAMESPACE: &str = "http://www.w3.org/2000/svg";

/// How large the file of an icon can be.
pub const MAX_SIZE: u64 = 2 * 1024 * 1024;

/// The widest icon there is any use for. Others claim to be larger in order to
/// use up memory.
const MAX_WIDTH: u32 = 1024;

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

    /// Whether this is what is in a file.
    pub fn is(&self, data: &[u8]) -> bool {
        checksum(data) == self.checksum
    }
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
    pub fn read(fs: &dyn Filesystem, path: &Path) -> Result<Self> {
        let mut data = Vec::new();

        fs.open(path)
            .and_then(|file| file.take(MAX_SIZE + 1).read_to_end(&mut data))
            .with_context(|| format!("reading the icon {}", path.display()))?;

        Self::parse(data).with_context(|| format!("{} can't be used as an icon", path.display()))
    }

    /// Read an icon that the user has chosen from the first of `places` that
    /// there is something at. This can also be a program for Windows, perhaps
    /// followed by `#` and what one of the icons in it goes by.
    pub fn choose(fs: &dyn Filesystem, places: &[PathBuf]) -> Result<Self> {
        let first = places.first().context("there is nowhere to look")?;
        let found = places.iter().find_map(|place| locate(fs, place));
        // Whatever is wrong with it is found out by reading it.
        let (path, name) = found.unwrap_or((first, None));

        let mut data = Vec::new();

        let mut read = || {
            let mut file = fs.open(path)?;
            (&mut file).take(MAX_SIZE + 1).read_to_end(&mut data)?;

            // There is a lot more than icons in these.
            if data.starts_with(exe::MAGIC) {
                file.read_to_end(&mut data)?;
            }

            Ok::<_, std::io::Error>(())
        };

        read().with_context(|| format!("reading the icon {}", path.display()))?;

        let image = match name {
            _ if data.starts_with(exe::MAGIC) => Self::from_program(&data, name),
            Some(name) => Err(anyhow!(
                "it is not a program for Windows, so there is no icon {name} in it"
            )),
            None => Self::parse(data),
        };

        image.with_context(|| format!("{} can't be used as an icon", path.display()))
    }

    /// One of the icons in a program for Windows.
    fn from_program(data: &[u8], name: Option<&str>) -> Result<Self> {
        if let Some(image) = exe::image(data, name).and_then(|image| png(&image, None)) {
            return Ok(Self::new(Format::Png, image));
        }

        let names = exe::names(data);

        if names.is_empty() {
            bail!("there are no icons in it");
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

        bail!("{what}, the ones that it has are {shown}{more}")
    }

    pub fn parse(data: Vec<u8>) -> Result<Self> {
        if data.len() as u64 > MAX_SIZE {
            bail!("it is larger than {}", bytes(MAX_SIZE));
        }

        if data.starts_with(PNG) {
            check_png(&data)?;
            return Ok(Self::new(Format::Png, data));
        }

        if data.starts_with(ICO) {
            let image = from_ico(&data).and_then(|image| png(&image, None));
            let image = image.with_context(|| {
                format!("there is no image in it which is intact and at most {MAX_WIDTH} pixels wide and high")
            })?;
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
            _ => bail!("it is not a PNG, SVG or .ico file"),
        }
    }
}

/// Tell the path of a file apart from which icon in it is meant. Both can have a
/// `#` in them, so this goes by what is there. `None` if there is no such file.
fn locate<'a>(fs: &dyn Filesystem, place: &'a Path) -> Option<(&'a Path, Option<&'a str>)> {
    let is_file = |path: &Path| {
        let metadata = fs.canonicalize(path).and_then(|path| fs.metadata(&path));
        metadata.is_ok_and(|metadata| metadata.kind == Kind::File)
    };

    if is_file(place) {
        return Some((place, None));
    }

    let text = place.to_str()?;

    text.match_indices('#').find_map(|(at, separator)| {
        let path = Path::new(text.get(..at)?);
        let name = text.get(at + separator.len()..)?;
        is_file(path).then_some((path, Some(name)))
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

fn check_png(data: &[u8]) -> Result<()> {
    let context = "it is a PNG which is damaged";
    let mut reader = png::Decoder::new(Cursor::new(data))
        .read_info()
        .context(context)?;
    let (width, height) = reader.info().size();

    if width > MAX_WIDTH || height > MAX_WIDTH {
        bail!("it is {width}x{height}, and the largest that works is {MAX_WIDTH}x{MAX_WIDTH}");
    }

    let size = reader.output_buffer_size().context(context)?;
    reader.next_frame(&mut vec![0; size]).context(context)?;
    Ok(())
}

fn check_svg(text: &str) -> Result<()> {
    let options = ParsingOptions {
        // Some programs put one in everything that they export.
        allow_dtd: true,
        ..ParsingOptions::default()
    };

    let document = Document::parse_with_options(text, options).context("it is not a valid SVG")?;

    if !document.root_element().has_tag_name((SVG_NAMESPACE, "svg")) {
        bail!("it is XML, but not an SVG");
    }

    Ok(())
}

/// The largest image in an `.ico` file.
fn from_ico(data: &[u8]) -> Option<IconImage> {
    let (header, entries) = data.split_first_chunk::<6>()?;
    let [.., count0, count1] = *header;
    let count = usize::from(u16::from_le_bytes([count0, count1]));

    largest(
        entries
            .as_chunks::<16>()
            .0
            .iter()
            .take(count)
            .filter_map(|entry| {
                let [info @ .., s0, s1, s2, s3, o0, o1, o2, o3] = entry;
                let size = usize::try_from(u32::from_le_bytes([*s0, *s1, *s2, *s3])).ok()?;
                let start = usize::try_from(u32::from_le_bytes([*o0, *o1, *o2, *o3])).ok()?;
                decode(info, data.get(start..start.checked_add(size)?)?)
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
    let [.., bits0, bits1] = info;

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
    fn house_is_an_icon() {
        let data = house("\na comment\n");
        let text = String::from_utf8(data.clone()).unwrap();
        assert!(text.starts_with("<svg "), "{text}");
        assert!(text.contains("\na comment\n"), "{text}");
        assert_eq!(Image::parse(data).unwrap().icon.format, Format::Svg);
    }
}
