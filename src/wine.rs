//! The Wine and Proton there are to run programs for Windows with.
//!
//! Programs do not use any of this. Unless the user has chosen one, they look for
//! what to run with on their own each time that they start, which is done by
//! `src/expose/wine.sh`. The search in here has to find the same as that one
//! does, and in the same order.

use std::cmp::Ordering;
use std::ffi::{OsStr, OsString};
use std::io::ErrorKind;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Component, Path, PathBuf};

use because::Context;
use terrarium::unix::MetadataExt;
use terrarium::{self, Filesystem};

use crate::dirs::Dirs;
use crate::error::{Message, Result, fail};
use crate::fs::optional;
use crate::hex;
use crate::identify;
use crate::system::Env;
use crate::unpack::checksum;

/// What to run with, if it is not up to what has been chosen or is found.
pub const VARIABLE: &str = "STUVA_WINE";

/// The Wine prefix to use, if it is not up to what has been chosen or the
/// package.
pub const PREFIX_VARIABLE: &str = "STUVA_PREFIX";

/// What can be chosen to run something with.
pub const RUNNERS: &str = "<wine|proton|NAME|PATH>";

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

/// What the user has chosen to run a program with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Runner {
    /// Wine, even if there only is a Proton.
    Wine,
    /// The first Proton that is found, even if there is a Wine.
    Proton,
    /// The one at this path, which is absolute.
    Path(String),
}

impl Runner {
    /// This is what [`VARIABLE`] would be set to for the same thing.
    pub fn as_str(&self) -> &str {
        match self {
            Self::Wine => Kind::Wine.as_str(),
            Self::Proton => Kind::Proton.as_str(),
            Self::Path(path) => path,
        }
    }

    /// The inverse of [`Self::as_str`].
    pub fn from_text(text: &str) -> Option<Self> {
        match text {
            "wine" => Some(Self::Wine),
            "proton" => Some(Self::Proton),
            path if path.starts_with('/') => Some(Self::Path(path.to_owned())),
            _ => None,
        }
    }

    fn kind(&self) -> Kind {
        match self {
            Self::Wine => Kind::Wine,
            Self::Proton => Kind::Proton,
            Self::Path(path) => Kind::of(Path::new(path)),
        }
    }
}

/// What a program is run with at the moment.
#[derive(Debug, Clone)]
pub struct Used {
    /// What the user has chosen, which otherwise is up to what is found.
    pub chosen: Option<Runner>,
    /// Whether what was chosen is the default, rather than for this program.
    pub default: bool,
    /// `None` if nothing was chosen or found.
    pub kind: Option<Kind>,
    /// What it is listed as.
    name: Option<String>,
    /// `None` if there is nothing that can be run.
    path: Option<PathBuf>,
}

impl Used {
    /// What to call it, which is how it can be chosen.
    pub fn label(&self) -> Option<&str> {
        match &self.chosen {
            Some(Runner::Path(path)) => Some(self.name.as_deref().unwrap_or(path)),
            Some(runner) => Some(runner.as_str()),
            None => self.name.as_deref(),
        }
    }

    /// Why it can't be used at the moment, if that is the case.
    pub fn missing(&self) -> Option<String> {
        if self.path.is_some() {
            return None;
        }

        Some(match &self.chosen {
            Some(Runner::Wine) => String::from("there is none in your PATH"),
            Some(Runner::Proton) => String::from("there is none in Steam"),
            Some(Runner::Path(path)) => format!("there is nothing at {path} that can be run"),
            None => String::from("there is no Wine in your PATH nor any Proton in Steam"),
        })
    }

    /// Describe it, along with if it was chosen or found.
    pub fn describe(&self) -> String {
        let Some(label) = self.label() else {
            return String::from(
                "none, since there is no Wine in your PATH nor any Proton in Steam",
            );
        };

        let how = if self.default {
            "as the default"
        } else {
            "as chosen"
        };

        if let Some(missing) = self.missing() {
            return match (&self.chosen, &self.name) {
                (Some(Runner::Path(..)), None) => {
                    format!("{label}, {how}, but there is nothing there that can be run")
                }
                _ => format!("{label}, {how}, but {missing}"),
            };
        }

        let path = self.path.as_deref().unwrap_or(Path::new("")).display();

        match (&self.chosen, &self.name) {
            (None, _) => format!("{label}, as found ({path})"),
            (Some(Runner::Proton), Some(name)) => {
                format!("{label}, {how}, which finds {name} ({path})")
            }
            (Some(Runner::Path(..)), None) => format!("{label}, {how}"),
            (Some(..), _) => format!("{label}, {how} ({path})"),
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
    fn new(fs: &Filesystem, path: PathBuf, origin: Origin) -> Self {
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

    /// Whether this is what a path leads to, which can be another one than it is
    /// listed with.
    pub fn is_at(&self, fs: &Filesystem, path: &Path) -> bool {
        match fs.canonicalize(path) {
            Ok(resolved) => resolved == self.resolved,
            Err(..) => path == self.path,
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
    /// What the user has chosen to run programs with when nothing has been
    /// chosen for them, which [`VARIABLE`] goes before.
    pub configured: Option<Runner>,
    /// How many of them are found.
    found: usize,
}

impl Wines {
    /// Look for them. `added` has the names and paths of those that the user
    /// has added, and `configured` is the default that the user has chosen.
    pub fn find(
        fs: &Filesystem,
        env: &Env,
        dirs: &Dirs,
        added: Vec<(String, String)>,
        configured: Option<Runner>,
    ) -> Self {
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

        let found = list.len();

        let default = match (&variable, &configured) {
            (None, None) => list.first().cloned(),
            (None, Some(Runner::Wine)) => list.iter().find(|w| w.kind == Kind::Wine).cloned(),
            (None, Some(Runner::Proton)) => list.iter().find(|w| w.kind == Kind::Proton).cloned(),
            (None, Some(Runner::Path(path))) => {
                Some(Wine::new(fs, PathBuf::from(path), Origin::Chosen))
            }
            (Some(name), _) => Self::variable(fs, env, &list, name),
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

        Self {
            list,
            variable,
            configured,
            found,
        }
    }

    /// What programs are run with since [`VARIABLE`] is set to `name`.
    fn variable(fs: &Filesystem, env: &Env, list: &[Wine], name: &OsStr) -> Option<Wine> {
        if name == "proton" {
            return list.iter().find(|w| w.kind == Kind::Proton).cloned();
        }

        if name.as_bytes().contains(&b'/') {
            let path = absolute(env, Path::new(name));
            return is_file(fs, &path).then(|| Wine::new(fs, path, Origin::Chosen));
        }

        in_path(fs, env, name).map(|path| Wine::new(fs, path, Origin::Chosen))
    }

    /// What a program is run with if this is what was chosen for it, and
    /// [`VARIABLE`] is not set. Without anything chosen for it, that is the
    /// default if there is one.
    pub fn used(&self, fs: &Filesystem, chosen: Option<Runner>) -> Used {
        let default = chosen.is_none() && self.configured.is_some();
        let chosen = chosen.or_else(|| self.configured.clone());
        let found = self.list.iter().take(self.found);
        let first = |kind| found.clone().find(|wine| wine.kind == kind);

        let wine = match &chosen {
            None => found.clone().next(),
            Some(Runner::Wine) => first(Kind::Wine),
            Some(Runner::Proton) => first(Kind::Proton),
            Some(Runner::Path(path)) => {
                let path = Path::new(path);
                let there = target(fs, path).is_some_and(|metadata| metadata.executable());

                return Used {
                    kind: Some(Kind::of(path)),
                    name: self
                        .list
                        .iter()
                        .find(|wine| wine.is_at(fs, path))
                        .map(|wine| wine.name.clone()),
                    path: there.then(|| path.to_owned()),
                    chosen,
                    default,
                };
            }
        };

        Used {
            kind: chosen.as_ref().map(Runner::kind).or(wine.map(|w| w.kind)),
            name: wine.map(|wine| wine.name.clone()),
            path: wine.map(|wine| wine.path.clone()),
            chosen,
            default,
        }
    }

    /// Work out what the user means by the text for what to run something with.
    pub fn choose(&self, fs: &Filesystem, env: &Env, text: &str) -> Result<Runner> {
        let lower = text.to_ascii_lowercase();

        if let Some(runner) = Runner::from_text(&lower).filter(|_| is_reserved(&lower)) {
            return Ok(runner);
        }

        let path = if text.contains('/') {
            check(fs, env, Path::new(text))?
        } else {
            let wine = self.get(text)?;
            check(fs, env, &wine.path).with_context(|| Message::UnusableWine {
                name: wine.name.clone(),
            })?
        };

        match path.to_str() {
            Some(path) => Ok(Runner::Path(path.to_owned())),
            None => fail!(Message::NotUnicode { path }),
        }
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
            fail!(Message::NoWine {
                name: name.to_owned()
            });
        }

        fail!(Message::SeveralWines {
            name: name.to_owned(),
            names: names.join(", ")
        });
    }

    /// Decide what to call something at `path` which is being added. Also
    /// returns whether there is something to add, which there is not if it is
    /// listed already and is not given another name.
    pub fn name(&self, fs: &Filesystem, path: &Path, name: Option<&str>) -> Result<(Wine, bool)> {
        let mut wine = Wine::new(fs, path.to_owned(), Origin::Added);
        let name = name.map(parse_name).transpose()?;

        let same = self.list.iter().find(|w| w.resolved == wine.resolved);

        match same.map(|same| (same, same.origin)) {
            Some((same, Origin::Added)) if name.as_ref().is_some_and(|n| *n != same.name) => {
                fail!(Message::WineAdded {
                    path: path.to_owned(),
                    old: same.name.clone()
                });
            }
            Some((same, Origin::Added)) => return Ok((same.clone(), false)),
            Some((same, Origin::Found)) if name.is_none() => return Ok((same.clone(), false)),
            _ => {}
        }

        wine.name = match name {
            Some(name) => {
                let mut others = self.list.iter().filter(|w| w.resolved != wine.resolved);

                if let Some(other) = others.find(|w| w.name == name) {
                    fail!(Message::WineNameTaken {
                        name,
                        path: other.path.clone()
                    });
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
pub fn check(fs: &Filesystem, env: &Env, path: &Path) -> Result<PathBuf> {
    let path = absolute(env, path);
    let context = || Message::LookingFor { path: path.clone() };

    let Some(resolved) = optional(fs.canonicalize(&path)).with_context(context)? else {
        fail!(Message::NothingThere { path });
    };

    let metadata = fs.symlink_metadata(&resolved).with_context(context)?;

    match metadata.kind() {
        terrarium::Kind::Dir => fail!(Message::WineDirectory { path }),
        terrarium::Kind::File if metadata.executable() => Ok(path),
        _ => fail!(Message::NotExecutable { path }),
    }
}

/// Make sure that a directory can be used as a Wine prefix of the user. Returns
/// its full path.
///
/// It does not have to be there. What is in the directory of stuva is removed
/// along with packages, so that is refused. `is_new` is whether what it is for
/// has no other one to go back from.
pub fn check_prefix(
    fs: &Filesystem,
    env: &Env,
    dirs: &Dirs,
    path: &Path,
    is_new: bool,
) -> Result<PathBuf> {
    let mut path = absolute(env, path);

    if !path.is_absolute() {
        fail!(Message::NotAbsolute { path });
    }

    let resolved = resolve(fs, &path);

    if resolved.starts_with(resolve(fs, &dirs.own)) {
        fail!(Message::PrefixInside { path, is_new });
    }

    // This is what it means now, while what leads up to it can change.
    if path.components().any(|c| c == Component::ParentDir) {
        path.clone_from(&resolved);
    }

    match optional(fs.symlink_metadata(&resolved)) {
        Ok(Some(metadata)) if metadata.kind() != terrarium::Kind::Dir => {
            fail!(Message::NotDirectory { path })
        }
        Ok(..) => Ok(path),
        // Something that leads up to it is a file.
        Err(e) if e.kind() == ErrorKind::NotADirectory => {
            fail!(Message::BadDirectory { path })
        }
        Err(e) => Err(e).with_context(|| Message::LookingFor { path }),
    }
}

/// Follow every link in an absolute path, including those which lead to something
/// that is not there.
fn resolve(fs: &Filesystem, path: &Path) -> PathBuf {
    /// There can be no end to them if they lead to each other.
    const LINKS: usize = 40;

    fn push(fs: &Filesystem, out: &mut PathBuf, path: &Path, links: &mut usize) {
        for component in path.components() {
            if component == Component::ParentDir {
                out.pop();
                continue;
            }

            let parent = out.clone();
            out.push(component);

            if let Ok(real) = fs.canonicalize(&*out) {
                *out = real;
            } else if let Ok(target) = fs.read_link(&*out)
                && let Some(left) = links.checked_sub(1)
            {
                *links = left;
                *out = parent;
                push(fs, out, &target, links);
            }
        }
    }

    let mut out = PathBuf::new();
    push(fs, &mut out, path, &mut { LINKS });
    out
}

/// The kind of prefix that there already is in a directory which is to be used
/// with `kind`, if it only is of use to the other one.
pub fn other_prefix(fs: &Filesystem, dir: &Path, kind: Kind) -> Option<Kind> {
    let has = |name: &str| fs.canonicalize(dir.join(name)).is_ok();

    match kind {
        Kind::Wine if has("pfx") => Some(Kind::Proton),
        Kind::Proton if has("drive_c") => Some(Kind::Wine),
        _ => None,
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
            fail!(Message::ReservedWineName { name })
        }
        Some(name) => Ok(name),
        None => fail!(Message::BadWineName {
            text: text.to_owned()
        }),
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
fn is_file(fs: &Filesystem, path: &Path) -> bool {
    target(fs, path).is_some()
}

fn target(fs: &Filesystem, path: &Path) -> Option<terrarium::Metadata> {
    let metadata = fs.symlink_metadata(&fs.canonicalize(path).ok()?).ok()?;
    (metadata.kind() == terrarium::Kind::File).then_some(metadata)
}

/// Where a program is, going by `PATH`.
pub fn in_path(fs: &Filesystem, env: &Env, name: &OsStr) -> Option<PathBuf> {
    std::env::split_paths(env.var("PATH")?)
        .map(|dir| absolute(env, &dir.join(name)))
        .find(|path| target(fs, path).is_some_and(|metadata| metadata.executable()))
}

/// The path of every Proton, starting with the one that goes before the others.
/// The same one can be there several times.
///
/// What can't be read is left out, which is what happens when a program starts.
fn protons(fs: &Filesystem, dirs: &Dirs) -> Vec<PathBuf> {
    let steam = dirs.steam.iter().find(|dir| {
        let apps = fs.canonicalize(dir.join("steamapps"));
        apps.and_then(|dir| fs.symlink_metadata(&dir))
            .is_ok_and(|metadata| metadata.kind() == terrarium::Kind::Dir)
    });

    let mut libraries = vec![dirs.system_steam.clone().into_os_string()];

    if let Some(steam) = steam {
        libraries.push(steam.clone().into_os_string());

        let list = fs.read(steam.join("steamapps/libraryfolders.vdf"));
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

            for entry in crate::fs::read_dir(fs, Path::new(&dir)).unwrap_or_default() {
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
