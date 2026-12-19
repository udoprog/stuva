//! Finding the icon of a program among the files of a package.

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;
use std::path::Path;
use std::sync::Arc;

use relative_path::{RelativePath, RelativePathBuf};
use terrarium::Filesystem;

use super::{ICO, MAX_WIDTH, PNG};
use crate::recipe::Heuristics;

/// Enough to tell how large the images in an icon are.
pub const HEAD: u64 = 6 + 16 * 16;

/// The size of what can be shown in any size, which is more than that of any
/// other image.
const SCALABLE: u32 = 2 * MAX_WIDTH;

// The name matters more than the place, and the place more than the size.
const BY_NAME: u32 = 100_000;
const BY_PLACE: u32 = 10_000;

/// More than that of any file which is found, for what is bundled with the
/// program itself and for what its desktop entry names.
pub const BUNDLED: u32 = 10 * BY_NAME;

/// What the user has told about the files that could be icons, which goes before
/// what is worked out here.
#[derive(Debug, Default, Clone)]
pub struct Pictures {
    /// Those which are icons, with their priorities.
    pub icons: BTreeMap<RelativePathBuf, u32>,
    /// What is not to be used as anything.
    pub none: BTreeSet<RelativePathBuf>,
    /// What tells which of them do not belong to the package.
    pub heuristics: Arc<Heuristics>,
}

/// What has to be known about a program to find its icon.
pub struct Wanted<'a> {
    /// What the program is run by.
    pub command: &'a str,
    /// Where the program is in the package.
    pub program: &'a RelativePath,
    pub package: &'a str,
    pub pictures: &'a Pictures,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Type {
    Png,
    Svg,
    /// Which has to be converted, since menus do not show them.
    Ico,
}

/// A file which could be the icon of a program.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Candidate {
    pub path: RelativePathBuf,
    pub ty: Type,
    /// The one with the highest is the best.
    pub priority: u32,
    /// `None` if it is the user who has told that it is one.
    ranks: Option<Ranks>,
}

impl Candidate {
    /// Whether it is the user who has told that it is an icon.
    pub fn is_chosen(&self) -> bool {
        self.ranks.is_none()
    }

    /// What makes it look like the icon of the program.
    pub fn why(&self) -> &'static str {
        let Some(Ranks { name, place }) = self.ranks else {
            return CLASSIFIED;
        };

        match (name, place) {
            (3.., 1..) => "named after the program, and where icons belong",
            (3.., 0) => "named after the program",
            (1.., 1..) => "named after the package, and where icons belong",
            (1.., 0) => "named after the package",
            (0, _) => "where icons belong",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Ranks {
    name: u32,
    place: u32,
}

/// Why something has the priority that it does if the user has said so.
pub const CLASSIFIED: &str = "classified by you";

/// Whether a file is called something that an icon can be.
pub fn is_image(path: &RelativePath) -> bool {
    path.extension().is_some_and(|ext| {
        ["png", "svg", "ico"]
            .iter()
            .any(|e| ext.eq_ignore_ascii_case(e))
    })
}

/// Read the start of files in `dir`, for [`candidates`].
pub fn heads(fs: &Filesystem, dir: &Path) -> impl Fn(&RelativePath) -> Option<Vec<u8>> {
    move |path| {
        let mut head = Vec::new();
        let file = fs.open(path.to_path(dir)).ok()?;
        file.take(HEAD).read_to_end(&mut head).ok()?;
        Some(head)
    }
}

/// Find everything among the `images` that could be the icon of a program,
/// starting with the best one.
///
/// Only the `head` of each is looked at, so they can still turn out to be
/// damaged.
pub fn candidates<'a>(
    images: impl IntoIterator<Item = &'a RelativePathBuf>,
    wanted: &Wanted<'_>,
    head: &dyn Fn(&RelativePath) -> Option<Vec<u8>>,
) -> Vec<Candidate> {
    let mut out = images
        .into_iter()
        .filter_map(|path| candidate(path, wanted, head))
        .collect::<Vec<_>>();

    out.sort_by(|a, b| {
        let key = |c: &Candidate| Reverse((c.priority, c.is_chosen()));
        (key(a), &a.path).cmp(&(key(b), &b.path))
    });
    out
}

/// Whether a file is called something, or is somewhere, that could make it the
/// icon of a program.
pub fn is_likely(path: &RelativePath, wanted: &Wanted<'_>) -> bool {
    wanted.pictures.icons.contains_key(path) || ranks(path, wanted).is_some()
}

fn ranks(path: &RelativePath, wanted: &Wanted<'_>) -> Option<Ranks> {
    if wanted.pictures.none.contains(path) {
        return None;
    }

    if !is_image(path)
        || wanted.pictures.heuristics.is_vendored(path)
        || path.iter().any(is_screenshots)
    {
        return None;
    }

    let stem = path.file_stem()?;

    // These only have a shape, which is colored by what shows them.
    if stem.ends_with("-symbolic") {
        return None;
    }

    let name = name_rank(stem, wanted);
    let place = place_rank(path);

    (name != 0 || place != 0).then_some(Ranks { name, place })
}

fn candidate(
    path: &RelativePath,
    wanted: &Wanted<'_>,
    head: &dyn Fn(&RelativePath) -> Option<Vec<u8>>,
) -> Option<Candidate> {
    if let Some(&priority) = wanted.pictures.icons.get(path) {
        let (ty, ..) = measure(path, &head(path)?)?;

        return Some(Candidate {
            path: path.to_owned(),
            ty,
            priority,
            ranks: None,
        });
    }

    let ranks @ Ranks { name, place } = ranks(path, wanted)?;
    let (ty, width, height) = measure(path, &head(path)?)?;

    // Anything can be called the same as the program, such as a picture of it.
    if place == 0 && width.max(height) * 4 > width.min(height) * 5 {
        return None;
    }

    let priority = name * BY_NAME + place * BY_PLACE + width.max(height);

    Some(Candidate {
        path: path.to_owned(),
        ty,
        priority,
        ranks: Some(ranks),
    })
}

fn is_screenshots(part: &str) -> bool {
    ["screenshot", "screenshots"]
        .iter()
        .any(|name| part.eq_ignore_ascii_case(name))
}

/// How well what a file is called matches the program, or else the package. It
/// is better if there is nothing else in the name.
fn name_rank(stem: &str, wanted: &Wanted<'_>) -> u32 {
    // Such as `org.example.App`.
    let last = match stem.rsplit_once('.') {
        Some((rest, last)) if rest.contains('.') => Some(last),
        _ => None,
    };

    let rank = |name: &str| {
        let name = words(name).concat();

        if name.is_empty() {
            return 0;
        }

        [Some(stem), last]
            .into_iter()
            .flatten()
            .map(|stem| {
                let mut words = words(stem);

                if words.concat() == name {
                    return 2;
                }

                while words.last().is_some_and(|word| is_decoration(word)) {
                    words.pop();
                }

                u32::from(words.concat() == name)
            })
            .max()
            .unwrap_or_default()
    };

    let program = [
        Some(wanted.command),
        wanted.program.file_name(),
        wanted.program.file_stem(),
    ];

    match program.into_iter().flatten().map(rank).max() {
        Some(rank @ 1..) => rank + 2,
        _ => rank(wanted.package),
    }
}

fn words(text: &str) -> Vec<String> {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .map(str::to_lowercase)
        .collect()
}

/// Whether a word says that something is an icon or which size it has, such as
/// `128`, `128x128` and `2x`.
fn is_decoration(word: &str) -> bool {
    matches!(word, "icon" | "logo")
        || (word.starts_with(|c: char| c.is_ascii_digit())
            && word.chars().all(|c| c.is_ascii_digit() || c == 'x'))
}

/// How good the place is that a file is in, which is zero if it is not one for
/// the icons of programs.
fn place_rank(path: &RelativePath) -> u32 {
    let Some(parent) = path.parent() else {
        return 0;
    };

    let dirs = parent.iter().collect::<Vec<_>>();

    let themed = dirs.iter().enumerate().find_map(|(at, _)| {
        let ["share", "icons", theme, rest @ ..] = dirs.get(at..)? else {
            return None;
        };

        // Others are for toolbars, types of files and so on.
        rest.contains(&"apps").then_some(*theme)
    });

    match themed {
        // What every other theme falls back to.
        Some("hicolor") => 3,
        Some(_) => 2,
        None if matches!(*dirs, [.., "share", "pixmaps" | "icons"]) => 1,
        None => 0,
    }
}

/// What an image is, its width and its height. `None` if it can't be used.
fn measure(path: &RelativePath, head: &[u8]) -> Option<(Type, u32, u32)> {
    if let Some(rest) = head.strip_prefix(PNG) {
        // After the length and type of the first chunk.
        let (width, rest) = rest.get(8..)?.split_first_chunk()?;
        let (height, _) = rest.split_first_chunk()?;
        let [width, height] = [width, height].map(|size| u32::from_be_bytes(*size));
        let valid = 1..=MAX_WIDTH;

        return (valid.contains(&width) && valid.contains(&height)).then_some((
            Type::Png,
            width,
            height,
        ));
    }

    if let Some(rest) = head.strip_prefix(ICO) {
        let (count, entries) = rest.split_first_chunk()?;

        let size = entries
            .as_chunks::<16>()
            .0
            .iter()
            .take(usize::from(u16::from_le_bytes(*count)))
            .map(|[width, ..]| match width {
                0 => 256,
                width => u32::from(*width),
            })
            .max()?;

        return Some((Type::Ico, size, size));
    }

    path.extension()?
        .eq_ignore_ascii_case("svg")
        .then_some((Type::Svg, SCALABLE, SCALABLE))
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::sync::Arc;

    use ico::IconImage;
    use relative_path::{RelativePath, RelativePathBuf};
    use terrarium::Memory;

    use super::{BUNDLED, Pictures, Type, Wanted, candidates, heads};
    use crate::icon::png;
    use crate::recipe::Heuristics;

    const SVG: &[u8] = b"<svg xmlns=\"http://www.w3.org/2000/svg\"/>";

    fn image(width: u32, height: u32) -> Vec<u8> {
        let pixels = vec![0; (width * height * 4) as usize];
        png(&IconImage::from_rgba_data(width, height, pixels), None).unwrap()
    }

    /// Everything that is found for `bin/my-app` in the package `suite`.
    fn find(files: &[(&str, Vec<u8>)]) -> Vec<String> {
        find_with(files, &Pictures::default())
    }

    fn find_with(files: &[(&str, Vec<u8>)], pictures: &Pictures) -> Vec<String> {
        let fs = Memory::new();

        for (path, data) in files {
            fs.put(Path::new("/p").join(path), data).unwrap();
        }

        let wanted = Wanted {
            command: "my-app",
            program: RelativePath::new("bin/my-app"),
            package: "suite",
            pictures: &Pictures {
                heuristics: Arc::new(Heuristics::built_in()),
                ..pictures.clone()
            },
        };

        let find = |paths: Vec<RelativePathBuf>| {
            candidates(&paths, &wanted, &heads(&fs.clone().into(), Path::new("/p")))
        };
        let paths = || files.iter().map(|(path, _)| RelativePathBuf::from(*path));
        let found = find(paths().collect());

        assert_eq!(found, find(paths().rev().collect()));
        assert!(found.is_sorted_by_key(|c| std::cmp::Reverse(c.priority)));
        found.into_iter().map(|c| c.path.into_string()).collect()
    }

    #[test]
    fn best_first() {
        let expected = [
            ("usr/share/icons/hicolor/scalable/apps/my-app.svg", 0),
            ("share/icons/hicolor/64x64/apps/org.example.MyApp.png", 64),
            ("share/icons/hicolor/32x32/apps/my-app.png", 32),
            ("share/icons/breeze/apps/64/my-app.png", 64),
            ("share/pixmaps/my-app.png", 16),
            ("a/my_app.svg", 0),
            ("b/my_app.svg", 0),
            ("my-app.png", 48),
            ("share/icons/hicolor/128x128/apps/my-app-icon.png", 128),
            ("my-app-128x128@2x.png", 256),
            ("my-app-logo.png", 64),
            ("share/pixmaps/suite.png", 16),
            ("suite.png", 512),
            ("suite-256.png", 256),
            ("share/icons/hicolor/64x64/apps/other.png", 64),
            ("share/pixmaps/other.png", 64),
        ];

        let files = expected.map(|(path, size)| match size {
            0 => (path, SVG.to_vec()),
            size => (path, image(size, size)),
        });

        assert_eq!(find(&files), expected.map(|(path, _)| path));
    }

    #[test]
    fn not_icons() {
        let icon = || image(32, 32);

        let found = find(&[
            ("icon.png", icon()),
            ("screenshot.png", icon()),
            ("my-app-screenshot.png", icon()),
            ("docs/screenshots/my-app.png", icon()),
            ("docs/my-app.png", image(160, 90)),
            ("images/open.png", icon()),
            ("share/icons/hicolor/32x32/actions/open.png", icon()),
            ("share/pixmaps/my-app/open.png", icon()),
            ("node_modules/a/my-app.png", icon()),
            ("vendor/share/icons/hicolor/32x32/apps/my-app.png", icon()),
            (
                "share/icons/hicolor/symbolic/apps/my-app-symbolic.svg",
                SVG.to_vec(),
            ),
            ("my-app.png", b"text".to_vec()),
            ("a/my-app.png", image(1025, 1025)),
            ("b/my-app.png", icon()[..20].to_vec()),
            ("my-app.xpm", icon()),
            ("my-app.ico", vec![0, 0, 1, 0]),
        ]);

        assert!(found.is_empty(), "{found:?}");
    }

    /// Those that the user has told to be icons do not have to look like one.
    #[test]
    fn chosen() {
        let files = [
            ("vendor/a.png", image(160, 90)),
            ("docs/b.png", image(32, 32)),
            ("my-app.png", image(32, 32)),
            ("suite.png", image(32, 32)),
            ("damaged.png", b"text".to_vec()),
        ];

        let mut pictures = Pictures::default();

        for (path, priority) in [
            ("vendor/a.png", 1),
            ("docs/b.png", BUNDLED),
            ("suite.png", 400_032),
            ("damaged.png", u32::MAX),
        ] {
            pictures.icons.insert(path.into(), priority);
        }

        let expected = ["docs/b.png", "suite.png", "my-app.png", "vendor/a.png"];
        assert_eq!(find_with(&files, &pictures), expected);

        pictures.icons.clear();
        pictures.none.insert("my-app.png".into());
        assert_eq!(find_with(&files, &pictures), ["suite.png"]);
    }

    #[test]
    fn types() {
        let fs = Memory::new();
        let ico = [&[0, 0, 1, 0, 1, 0, 48, 48][..], &[0; 14]].concat();
        fs.put("/p/a.ICO", &ico).unwrap();
        fs.put("/p/b/a.svg", &image(16, 16)).unwrap();

        let wanted = Wanted {
            command: "renamed",
            program: RelativePath::new("a.exe"),
            package: "b",
            pictures: &Pictures::default(),
        };

        let paths = ["a.ICO", "b/a.svg", "gone/a.png"].map(RelativePathBuf::from);
        let found = candidates(&paths, &wanted, &heads(&fs.clone().into(), Path::new("/p")));
        let found = found.iter().map(|c| (c.path.as_str(), c.ty));
        let expected = [("a.ICO", Type::Ico), ("b/a.svg", Type::Png)];
        assert_eq!(found.collect::<Vec<_>>(), expected);
    }
}
