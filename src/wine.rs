//! The Wine and Proton there are to run programs for Windows with.
//!
//! Programs do not use any of this. They look for what to run with on their own
//! each time that they start, which is done by `src/expose/wine.sh`. The search
//! in here has to find the same as that one does, and in the same order.

use std::cmp::Ordering;
use std::ffi::{OsStr, OsString};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};

use crate::dirs::Dirs;
use crate::fs::{self, Filesystem, optional};
use crate::hex;
use crate::identify;
use crate::system::Env;
use crate::unpack::checksum;

/// What to run with, if it is not up to what is found.
pub const VARIABLE: &str = "STUVA_WINE";

/// Directories which do not tell what is in them.
const COMMON: &[&str] = &["bin", "dist", "files", "local", "usr"];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Wine,
    Proton,
}

impl Kind {
    /// This goes by what it is called, like it does when a program starts.
    fn of(path: &Path) -> Self {
        match path.file_name() {
            Some(name) if name == "proton" => Self::Proton,
            _ => Self::Wine,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Wine => "wine",
            Self::Proton => "proton",
        }
    }
}

/// Why something is listed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Origin {
    /// This is where programs look.
    Found,
    /// Only since [`VARIABLE`] is set to it.
    Chosen,
    /// The user has added it, regardless of if it also is found.
    Added,
}

/// Something to run programs for Windows with.
#[derive(Debug, Clone)]
pub struct Wine {
    /// What to refer to it by, which no other one has.
    pub name: String,
    pub kind: Kind,
    /// The path that it is run by.
    pub path: PathBuf,
    pub origin: Origin,
    /// Whether there is nothing at the path, which only goes for what has been
    /// added.
    pub missing: bool,
    /// Whether programs are run with it unless something else is chosen.
    pub default: bool,
    /// What it is called, which others can be as well.
    base: String,
    /// The path without any links in it, which tells it apart from others.
    resolved: PathBuf,
}

impl Wine {
    fn new(fs: &dyn Filesystem, path: PathBuf, origin: Origin) -> Self {
        let resolved = fs.canonicalize(&path);
        let missing = resolved.is_err();
        let base = made_up(&path);

        Self {
            name: base.clone(),
            kind: Kind::of(&path),
            origin,
            missing,
            default: false,
            base,
            resolved: resolved.unwrap_or_else(|_| path.clone()),
            path,
        }
    }

    /// Whether something else is called the same.
    ///
    /// One that is there because of a variable makes no difference to others, as
    /// their names would depend on where stuva is run from.
    fn is_taken(&self, others: &[Self]) -> bool {
        others
            .iter()
            .filter(|other| other.resolved != self.resolved)
            .any(|other| match other.origin {
                Origin::Found => other.base == self.base || other.name == self.base,
                Origin::Added => other.name == self.base,
                Origin::Chosen => false,
            })
    }

    /// A name which does not depend on what else there is.
    fn unique(&self) -> String {
        let digest = hex::encode(&checksum(self.resolved.as_os_str().as_bytes()));
        let digits = digest.chars().take(6).collect::<String>();
        format!("{}-{digits}", self.base)
    }
}

/// Every Wine and Proton there is.
#[derive(Debug)]
pub struct Wines {
    /// What is found comes first, in the order that it is looked for.
    pub list: Vec<Wine>,
    /// What [`VARIABLE`] is set to.
    pub variable: Option<OsString>,
}

impl Wines {
    /// Look for them. `added` has the names and paths of those that the user
    /// has added.
    pub fn find(fs: &dyn Filesystem, env: &Env, dirs: &Dirs, added: Vec<(String, String)>) -> Self {
        let wine = in_path(fs, env, OsStr::new("wine"));
        let variable = env.var(VARIABLE).map(OsStr::to_owned);

        let mut list = Vec::<Wine>::new();

        for path in wine.iter().cloned().chain(protons(fs, dirs)) {
            let found = Wine::new(fs, path, Origin::Found);

            if !list.iter().any(|other| other.resolved == found.resolved) {
                list.push(found);
            }
        }

        // The name that the script has for it.
        if wine.is_some()
            && let Some(first) = list.first_mut()
        {
            first.base = String::from("wine");
        }

        let default = match &variable {
            None => list.first().cloned(),
            Some(name) if name == "proton" => list.iter().find(|w| w.kind == Kind::Proton).cloned(),
            Some(name) if name.as_bytes().contains(&b'/') => {
                let path = absolute(env, Path::new(name));
                is_file(fs, &path).then(|| Wine::new(fs, path, Origin::Chosen))
            }
            Some(name) => in_path(fs, env, name).map(|path| Wine::new(fs, path, Origin::Chosen)),
        };

        if let Some(default) = default {
            let at = list.iter().position(|w| w.resolved == default.resolved);
            let resolved = default.resolved.clone();

            if at.is_none() {
                list.push(default);
            }

            for wine in &mut list {
                wine.default = wine.resolved == resolved;
            }
        }

        for (name, path) in added {
            let wine = Wine::new(fs, PathBuf::from(path), Origin::Added);
            let same = list.iter_mut().find(|w| w.resolved == wine.resolved);

            match same {
                // Two that were added have become the same one, and both have to
                // be there to be removed.
                Some(same) if same.origin != Origin::Added => {
                    same.name = name;
                    same.origin = Origin::Added;
                }
                _ => list.push(Wine { name, ..wine }),
            }
        }

        let names = list
            .iter()
            .map(|w| {
                let is_wine = wine.as_ref() == Some(&w.path);

                if w.origin == Origin::Added {
                    w.name.clone()
                } else if is_wine || !(w.is_taken(&list) || is_reserved(&w.base)) {
                    w.base.clone()
                } else {
                    w.unique()
                }
            })
            .collect::<Vec<_>>();

        for (wine, name) in list.iter_mut().zip(names) {
            wine.name = name;
        }

        Self { list, variable }
    }

    /// Look one up by its name.
    ///
    /// One that shares what it is called with others goes by a longer name,
    /// which keeps working when the others are gone.
    pub fn get(&self, name: &str) -> Result<&Wine> {
        let name = name.to_ascii_lowercase();
        let exact = self.list.iter().find(|w| w.name == name);

        if let Some(wine) = exact.or_else(|| self.list.iter().find(|w| w.unique() == name)) {
            return Ok(wine);
        }

        let called = self
            .list
            .iter()
            .filter(|w| w.origin != Origin::Added && w.base == name);
        let names = called.map(|w| w.name.as_str()).collect::<Vec<_>>();

        if names.is_empty() {
            bail!(
                "there is no Wine or Proton called {name}, see `stuva wine list` for those there are"
            );
        }

        bail!(
            "{name} does not tell which one it is, use one of these names instead: {}",
            names.join(", ")
        );
    }

    /// Decide what to call something at `path` which is being added. Also
    /// returns whether there is something to add, which there is not if it is
    /// listed already and is not given another name.
    pub fn name(
        &self,
        fs: &dyn Filesystem,
        path: &Path,
        name: Option<&str>,
    ) -> Result<(Wine, bool)> {
        let mut wine = Wine::new(fs, path.to_owned(), Origin::Added);
        let name = name.map(parse_name).transpose()?;

        let same = self.list.iter().find(|w| w.resolved == wine.resolved);

        match same.map(|same| (same, same.origin)) {
            Some((same, Origin::Added)) if name.as_ref().is_some_and(|n| *n != same.name) => {
                bail!(
                    "{} has already been added as {old}, use `stuva wine remove {old}` first to call it something else",
                    path.display(),
                    old = same.name
                );
            }
            Some((same, Origin::Added)) => return Ok((same.clone(), false)),
            Some((same, Origin::Found)) if name.is_none() => return Ok((same.clone(), false)),
            _ => {}
        }

        wine.name = match name {
            Some(name) => {
                let mut others = self.list.iter().filter(|w| w.resolved != wine.resolved);

                if let Some(other) = others.find(|w| w.name == name) {
                    bail!(
                        "{name} is what {} is called, use --as with another name",
                        other.path.display()
                    );
                }

                name
            }
            None if is_reserved(&wine.base) || wine.is_taken(&self.list) => wine.unique(),
            None => wine.base.clone(),
        };

        Ok((wine, true))
    }
}

/// Make sure that something can be run, and that it can be added as what to run
/// programs for Windows with. Returns its full path.
pub fn check(fs: &dyn Filesystem, env: &Env, path: &Path) -> Result<PathBuf> {
    let path = absolute(env, path);
    let context = || format!("looking for {}", path.display());

    let Some(resolved) = optional(fs.canonicalize(&path)).with_context(context)? else {
        bail!("there is nothing at {}", path.display());
    };

    let metadata = fs.metadata(&resolved).with_context(context)?;

    match metadata.kind {
        fs::Kind::Dir => bail!(
            "{} is a directory, add the `wine` or `proton` in it instead",
            path.display()
        ),
        fs::Kind::File if metadata.executable => Ok(path),
        _ => bail!("{} is not something that can be run", path.display()),
    }
}

/// The names which mean whichever one is found, both here and in [`VARIABLE`].
fn is_reserved(name: &str) -> bool {
    matches!(name, "wine" | "proton")
}

fn parse_name(text: &str) -> Result<String> {
    let name = identify::clean_name(text).filter(|name| name.eq_ignore_ascii_case(text));

    match name {
        Some(name) if is_reserved(&name) => {
            bail!("{name} means whichever is found, use --as with another name")
        }
        Some(name) => Ok(name),
        None => bail!(
            "{text} can't be used as a name, which is made up of letters, digits and any of .-_+"
        ),
    }
}

/// What to call something by its path, which others can be called as well.
fn made_up(path: &Path) -> String {
    let kind = Kind::of(path);
    let name = path.file_name().unwrap_or_default();

    let from = if kind == Kind::Wine && name != "wine" && name != "wine64" {
        Some(name)
    } else {
        path.ancestors()
            .skip(1)
            .filter_map(Path::file_name)
            .find(|dir| !COMMON.iter().any(|common| dir == common))
    };

    // There can be several in a row.
    let name = from
        .and_then(|name| identify::clean_name(&name.to_string_lossy()))
        .map(|name| {
            let words = name.split('-').filter(|word| !word.is_empty());
            words.collect::<Vec<_>>().join("-")
        });

    match name {
        Some(name) if name.contains("wine") || name.contains("proton") => name,
        Some(name) => format!("{}-{name}", kind.as_str()),
        None => kind.as_str().to_owned(),
    }
}

fn absolute(env: &Env, path: &Path) -> PathBuf {
    let path = match &env.current_dir {
        Some(dir) => dir.join(path),
        None => path.to_owned(),
    };

    // Without any `.` in it.
    path.components().collect()
}

/// Whether there is a file at a path, following links.
fn is_file(fs: &dyn Filesystem, path: &Path) -> bool {
    target(fs, path).is_some()
}

fn target(fs: &dyn Filesystem, path: &Path) -> Option<fs::Metadata> {
    let metadata = fs.metadata(&fs.canonicalize(path).ok()?).ok()?;
    (metadata.kind == fs::Kind::File).then_some(metadata)
}

fn in_path(fs: &dyn Filesystem, env: &Env, name: &OsStr) -> Option<PathBuf> {
    std::env::split_paths(env.var("PATH")?)
        .map(|dir| absolute(env, &dir.join(name)))
        .find(|path| target(fs, path).is_some_and(|metadata| metadata.executable))
}

/// The path of every Proton, starting with the one that goes before the others.
/// The same one can be there several times.
///
/// What can't be read is left out, which is what happens when a program starts.
fn protons(fs: &dyn Filesystem, dirs: &Dirs) -> Vec<PathBuf> {
    let steam = dirs.steam.iter().find(|dir| {
        let apps = fs.canonicalize(&dir.join("steamapps"));
        apps.and_then(|dir| fs.metadata(&dir))
            .is_ok_and(|metadata| metadata.kind == fs::Kind::Dir)
    });

    let mut libraries = vec![dirs.system_steam.clone().into_os_string()];

    if let Some(steam) = steam {
        libraries.push(steam.clone().into_os_string());

        let list = fs.read(&steam.join("steamapps/libraryfolders.vdf"));
        let list = list.unwrap_or_default();
        libraries.extend(list.split(|b| *b == b'\n').filter_map(library));
    }

    let mut found = Vec::new();

    for library in &libraries {
        for (inside, prefix) in [
            ("/steamapps/common/", "Proton"),
            ("/compatibilitytools.d/", ""),
        ] {
            let mut dir = library.clone();
            dir.push(inside);

            for entry in fs.read_dir(Path::new(&dir)).unwrap_or_default() {
                let Some(name) = entry.path.file_name() else {
                    continue;
                };

                let hidden = name.as_bytes().starts_with(b".");

                if hidden || !name.as_bytes().starts_with(prefix.as_bytes()) {
                    continue;
                }

                let mut path = dir.clone();
                path.push(name);
                path.push("/proton");
                let path = PathBuf::from(path);

                if is_file(fs, &path) {
                    found.push((sort_key(name, &path), path));
                }
            }
        }
    }

    found.sort_by(|(a, _), (b, _)| by_version(b, a));
    found.into_iter().map(|(_, path)| path).collect()
}

/// The path in a line like `"path" "/games"` of the list of libraries.
fn library(line: &[u8]) -> Option<OsString> {
    let rest = line.trim_ascii_start().strip_prefix(b"\"path\"")?;
    let rest = rest.trim_ascii_start().strip_prefix(b"\"")?;
    let end = rest.iter().rposition(|b| *b == b'"')?;
    Some(OsString::from_vec(rest.get(..end)?.to_vec()))
}

/// The line that is sorted by the script.
fn sort_key(name: &OsStr, path: &Path) -> Vec<u8> {
    let text = path.to_string_lossy();

    let numbered = text
        .split("/common/Proton ")
        .skip(1)
        .any(|rest| rest.starts_with(|c: char| c.is_ascii_digit()));

    let rank = if numbered {
        "3"
    } else if text.contains("/common/Proton - Experimental/") {
        "2"
    } else if text.contains("/compatibilitytools.d/") {
        "1"
    } else {
        "0"
    };

    [
        rank.as_bytes(),
        name.as_bytes(),
        path.as_os_str().as_bytes(),
    ]
    .join(&b'\t')
}

/// Compare two lines like `sort -V` does in the C locale.
fn by_version(a: &[u8], b: &[u8]) -> Ordering {
    fn order(byte: Option<&u8>) -> i32 {
        match byte {
            Some(b'~') => -2,
            None => -1,
            Some(b) if b.is_ascii_digit() => 0,
            Some(b) if b.is_ascii_alphabetic() => i32::from(*b),
            Some(b) => i32::from(*b) + 256,
        }
    }

    /// The digits at the start without leading zeros, and what is after them.
    fn number(text: &[u8]) -> (&[u8], &[u8]) {
        let end = text.iter().position(|b| !b.is_ascii_digit());
        let (digits, rest) = end
            .and_then(|end| text.split_at_checked(end))
            .unwrap_or((text, &[]));
        let zeros = digits.iter().take_while(|b| **b == b'0').count();
        (digits.get(zeros..).unwrap_or_default(), rest)
    }

    let is_text = |text: &[u8]| text.first().is_some_and(|b| !b.is_ascii_digit());
    let (mut x, mut y) = (a, b);

    while !x.is_empty() || !y.is_empty() {
        while is_text(x) || is_text(y) {
            match order(x.first()).cmp(&order(y.first())) {
                Ordering::Equal => {
                    x = x.get(1..).unwrap_or_default();
                    y = y.get(1..).unwrap_or_default();
                }
                ordering => return ordering,
            }
        }

        let ((m, after_x), (n, after_y)) = (number(x), number(y));

        match m.len().cmp(&n.len()).then_with(|| m.cmp(n)) {
            Ordering::Equal => (x, y) = (after_x, after_y),
            ordering => return ordering,
        }
    }

    a.cmp(b)
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::{by_version, library, made_up, parse_name};

    #[test]
    fn names() {
        for (path, expected) in [
            (
                "/s/common/Proton - Experimental/proton",
                "proton-experimental",
            ),
            ("/s/common/Proton 9.0 (Beta)/proton", "proton-9.0-beta"),
            ("/s/tools/GE-Proton10-4/proton", "ge-proton10-4"),
            ("/s/tools/Proton-GE Latest/proton", "proton-ge-latest"),
            ("/s/tools/Boxtron/proton", "proton-boxtron"),
            ("/opt/wine-11/bin/wine", "wine-11"),
            ("/s/GE-Proton10-4/files/bin/wine64", "ge-proton10-4"),
            ("/games/11.2/bin/wine", "wine-11.2"),
            ("/usr/bin/wine-staging", "wine-staging"),
            ("/usr/local/bin/wine", "wine"),
            ("/s/å/proton", "proton"),
            ("/proton", "proton"),
        ] {
            assert_eq!(made_up(Path::new(path)), expected, "{path}");
        }

        assert_eq!(parse_name("Wine-GE_8.1+x").unwrap(), "wine-ge_8.1+x");

        for invalid in ["", "wine", "Proton", "a b", "a/b", "-a", ".."] {
            assert!(parse_name(invalid).is_err(), "{invalid}");
        }
    }

    #[test]
    fn libraries() {
        let path = |line: &str| Some(library(line.as_bytes())?.into_string().unwrap());
        assert_eq!(path("\t\t\"path\"\t\t\"/a b\"").as_deref(), Some("/a b"));
        assert_eq!(path("\"path\"\"/a\"b\" \r").as_deref(), Some("/a\"b"));
        assert_eq!(path("\t\"label\"\t\"/a\""), None);
        assert_eq!(path("\"path\" \"/a"), None);
    }

    /// What `sort -V` made of these.
    #[test]
    fn versions() {
        let sorted = [
            "",
            "0",
            "00",
            "1\tGE-Proton9-27\t/a",
            "1\tGE-Proton10-4\t/a",
            "1\tGE-Proton10-4\t/b",
            "1\tGE-Proton10-04\t/c",
            "1\tGE-Proton10-34\t/a",
            "1\tProton~",
            "1\tProton\t/a",
            "1\tProton-9\t/a",
            "1\tproton\t/a",
            "3\tProton 9.0\t/a",
            "3\tProton 9.0 (Beta)\t/a",
            "3\tProton 10.0\t/.local/a",
            "3\tProton 10.0\t/.steam/a",
        ];

        for (i, a) in sorted.iter().enumerate() {
            for (j, b) in sorted.iter().enumerate() {
                let ordering = by_version(a.as_bytes(), b.as_bytes());
                assert_eq!(ordering, i.cmp(&j), "{a:?} {b:?}");
            }
        }
    }
}
