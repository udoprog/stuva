//! Paths which do not depend on who the user is or where their directories
//! are.
//!
//! These are `stuva://<what>/<path>`, where `<what>` is a directory in
//! [`Dirs`]. What comes after it is taken as it is, without any encoding, so
//! that they can be put together and taken apart in SQL as well.

use std::fmt;
use std::path::{Component, Path, PathBuf};

use anyhow::{Context, Result, bail};

use crate::current::CURRENT;
use crate::dirs::Dirs;
use crate::strategy::Area;

const SCHEME: &str = "stuva://";

/// A path as `stuva://<what>/<path>`, or an absolute one if it is not in any of
/// the directories that there is a `<what>` for.
///
/// It can be anything until it has been through [`Dirs::resolve`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Uri(String);

impl Uri {
    pub fn new(text: impl Into<String>) -> Self {
        Self(text.into())
    }

    /// Whether a text is something in a known directory rather than a path. It
    /// still might not be possible to resolve.
    pub fn is_uri(text: &str) -> bool {
        text.starts_with(SCHEME)
    }

    /// Whether this is a path rather than something in a known directory.
    pub fn is_absolute(&self) -> bool {
        self.0.starts_with('/')
    }
}

impl fmt::Display for Uri {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

/// What a path is in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum What {
    Home,
    Bin,
    Data,
    Cache,
    Config,
    Package,
    Prefix,
    Asset,
}

impl What {
    const ALL: [Self; 8] = [
        Self::Home,
        Self::Bin,
        Self::Data,
        Self::Cache,
        Self::Config,
        Self::Package,
        Self::Prefix,
        Self::Asset,
    ];

    fn as_str(self) -> &'static str {
        match self {
            Self::Home => "home",
            Self::Bin => "bin",
            Self::Data => "data",
            Self::Cache => "cache",
            Self::Config => "config",
            Self::Package => "package",
            Self::Prefix => "prefix",
            Self::Asset => "asset",
        }
    }

    /// What has to be there before the path.
    fn names(self) -> &'static [&'static str] {
        match self {
            Self::Package => &["<name>", "<version>"],
            Self::Prefix | Self::Asset => &["<name>"],
            _ => &[],
        }
    }

    fn uri(self, parts: &[&str]) -> Uri {
        let mut text = format!("{SCHEME}{}", self.as_str());

        for part in parts {
            text.push('/');
            text.push_str(part);
        }

        Uri(text)
    }
}

fn supported() -> String {
    What::ALL.map(What::as_str).join(", ")
}

impl Dirs {
    /// The absolute path of a URI, which does not have to exist.
    pub fn resolve(&self, uri: &Uri) -> Result<PathBuf> {
        if uri.is_absolute() {
            return Ok(PathBuf::from(&uri.0));
        }

        let Some(rest) = uri.0.strip_prefix(SCHEME) else {
            bail!(
                "expected {SCHEME}<what>/<path> where <what> is one of {}, but got {uri}",
                supported()
            );
        };

        let (what, path) = match rest.split_once('/') {
            Some((what, path)) => (what, Some(path)),
            None => (rest, None),
        };

        let Some(what) = What::ALL.into_iter().find(|w| w.as_str() == what) else {
            bail!(
                "there is no `{what}` for {uri} to be in, what is supported is {}",
                supported()
            );
        };

        let parts = path
            .map(|path| path.split('/').collect::<Vec<_>>())
            .unwrap_or_default();

        if parts.iter().any(|part| matches!(*part, "" | "." | "..")) {
            bail!(
                "{uri} has a component that is empty, `.` or `..`, what is supported is {}/<path> with none of those",
                what.uri(what.names())
            );
        }

        let (mut out, path) = match (what, parts.as_slice()) {
            (What::Home, path) => {
                let home = self.home.clone().with_context(|| {
                    format!("could not determine your home directory for {uri}, is HOME set?")
                })?;

                (home, path)
            }
            (What::Bin, path) => (self.bin.clone(), path),
            (What::Data, path) => (self.data.clone(), path),
            (What::Cache, path) => (self.cache.clone(), path),
            (What::Config, path) => (self.config.clone(), path),
            (What::Package, [name, version, path @ ..]) => {
                let dir = match *version {
                    CURRENT => self.current(name),
                    version => self.install(name, version),
                };

                (dir, path)
            }
            (What::Prefix, [name, path @ ..]) => (self.prefix(name).dir, path),
            (What::Asset, [name, path @ ..]) => (self.assets.join(name), path),
            (What::Package | What::Prefix | What::Asset, _) => bail!(
                "{uri} is incomplete, what is supported is {}/<path>",
                what.uri(what.names())
            ),
        };

        out.extend(path);
        Ok(out)
    }

    /// The URI of an absolute path, by the innermost directory that it is in.
    /// [`Self::resolve`] gives the same path back.
    pub fn uri(&self, path: &Path) -> Result<Uri> {
        if !path.is_absolute() {
            bail!("expected an absolute path, but got {}", path.display());
        }

        // The last ones go first if it is as deep in several of them, so that
        // home is only used when nothing else is.
        let found = What::ALL
            .into_iter()
            .rev()
            .filter_map(|what| self.uri_in(what, path))
            .min_by_key(|(_, depth)| *depth);

        if let Some((uri, _)) = found {
            return Ok(uri);
        }

        let text = path
            .to_str()
            .with_context(|| format!("{} is not valid UTF-8", path.display()))?;

        Ok(Uri::new(text))
    }

    /// Every URI that gives the same path back, other than the path itself.
    pub fn uris_of(&self, path: &Path) -> impl Iterator<Item = Uri> {
        What::ALL
            .into_iter()
            .filter_map(|what| self.uri_in(what, path))
            .map(|(uri, _)| uri)
    }

    /// The URI of a path by the directory of an area, if it is in there.
    pub fn uri_in_area(&self, area: Area, path: &Path) -> Option<Uri> {
        let what = match area {
            Area::Bin => What::Bin,
            Area::Data => What::Data,
        };

        self.uri_in(what, path).map(|(uri, _)| uri)
    }

    /// The URI of a path if it is in something, and how deep in it that is.
    fn uri_in(&self, what: What, path: &Path) -> Option<(Uri, usize)> {
        let dir = match what {
            What::Home => self.home.as_deref()?,
            What::Bin => &self.bin,
            What::Data => &self.data,
            What::Cache => &self.cache,
            What::Config => &self.config,
            What::Package => &self.packages,
            What::Prefix => &self.prefixes,
            What::Asset => &self.assets,
        };

        let mut parts = path
            .strip_prefix(dir)
            .ok()?
            .components()
            .map(|part| match part {
                Component::Normal(part) => part.to_str(),
                _ => None,
            })
            .collect::<Option<Vec<_>>>()?;

        let depth = parts.len().checked_sub(what.names().len())?;

        // See `Dirs::install`. One that is called exactly `current` keeps the
        // `@`, since it would be the directory that the package is run from
        // without it.
        if what == What::Package
            && let Some(part) = parts.get_mut(1)
            && let Some(version) = part.strip_prefix('@')
            && version != CURRENT
            && version.eq_ignore_ascii_case(CURRENT)
        {
            *part = version;
        }

        let uri = what.uri(&parts);

        // Not everything that can be in a directory has a URI in it.
        (self.resolve(&uri).ok()? == path).then_some((uri, depth))
    }

    /// Everything that a URI can be in along with its path, which is `None` if
    /// it can't be determined.
    pub fn uris(&self) -> impl Iterator<Item = (Uri, Option<PathBuf>)> {
        What::ALL.into_iter().map(|what| {
            let uri = what.uri(what.names());
            let path = self.resolve(&uri).ok();
            (uri, path)
        })
    }
}

#[cfg(test)]
mod tests {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;
    use std::path::{Path, PathBuf};

    use super::Uri;
    use crate::config::Config;
    use crate::dirs::Dirs;
    use crate::strategy::Area;
    use crate::system::Env;

    fn dirs(home: Option<&str>, vars: &[(&str, &str)]) -> Dirs {
        let mut env = Env::default();
        env.home = home.map(PathBuf::from);

        for (name, value) in vars {
            env.set(name, value);
        }

        Dirs::new(&env, &Config::default()).unwrap()
    }

    /// Without a home directory.
    fn homeless() -> Dirs {
        let vars = [
            ("XDG_DATA_HOME", "/x/share"),
            ("XDG_CACHE_HOME", "/x/cache"),
            ("XDG_CONFIG_HOME", "/x/config"),
        ];

        dirs(None, &vars)
    }

    /// Check both directions.
    #[track_caller]
    fn same(dirs: &Dirs, path: &str, uri: &str) {
        let found = dirs.uri(Path::new(path)).unwrap();
        assert_eq!(found.to_string(), uri);
        assert_eq!(dirs.resolve(&found).unwrap(), Path::new(path), "{uri}");
    }

    #[track_caller]
    fn fails(dirs: &Dirs, uri: &str, expected: &str) {
        let error = dirs.resolve(&Uri::new(uri)).unwrap_err().to_string();
        assert!(error.contains(expected), "{uri}: {error}");
    }

    #[test]
    fn defaults() {
        let dirs = dirs(Some("/h"), &[]);

        for (path, uri) in [
            ("/h", "stuva://home"),
            ("/h/a/b", "stuva://home/a/b"),
            ("/h/.local/bin/fd", "stuva://bin/fd"),
            ("/h/.local/share", "stuva://data"),
            ("/h/.local/share/man/man1/a.1", "stuva://data/man/man1/a.1"),
            ("/h/.cache/stuva/archives", "stuva://cache/stuva/archives"),
            (
                "/h/.config/stuva/config.toml",
                "stuva://config/stuva/config.toml",
            ),
            (
                "/h/.local/share/stuva/packages/fd/1.0/bin/fd",
                "stuva://package/fd/1.0/bin/fd",
            ),
            (
                "/h/.local/share/stuva/packages/fd/1.0",
                "stuva://package/fd/1.0",
            ),
            (
                "/h/.local/share/stuva/packages/fd/current/fd",
                "stuva://package/fd/current/fd",
            ),
            (
                "/h/.local/share/stuva/prefixes/game/wine/drive_c",
                "stuva://prefix/game/wine/drive_c",
            ),
            (
                "/h/.local/share/stuva/assets/game/a.png",
                "stuva://asset/game/a.png",
            ),
            // These are not in any one package.
            (
                "/h/.local/share/stuva/packages/fd",
                "stuva://data/stuva/packages/fd",
            ),
            (
                "/h/.local/share/stuva/prefixes",
                "stuva://data/stuva/prefixes",
            ),
            // Only whole components are the same.
            ("/h/.local/binary", "stuva://home/.local/binary"),
            ("/home/a", "/home/a"),
            ("/usr/bin/wine", "/usr/bin/wine"),
            ("/", "/"),
            // Nothing is encoded.
            ("/h/a b%20?#:@/å", "stuva://home/a b%20?#:@/å"),
            // This could be anywhere if there are links.
            ("/h/.config/../a", "/h/.config/../a"),
        ] {
            same(&dirs, path, uri);
        }
    }

    #[test]
    fn versions_called_current() {
        let dirs = dirs(Some("/h"), &[]);
        let packages = "/h/.local/share/stuva/packages";

        for (version, uri) in [
            ("current", "stuva://package/a/@current/b"),
            ("Current", "stuva://package/a/Current/b"),
        ] {
            let path = dirs.install("a", version).join("b");
            same(&dirs, path.to_str().unwrap(), uri);
        }

        // No install is unpacked here.
        same(
            &dirs,
            &format!("{packages}/a/Current/b"),
            "stuva://data/stuva/packages/a/Current/b",
        );
    }

    #[test]
    fn inside_of_each_other() {
        let vars = [
            ("XDG_DATA_HOME", "/x"),
            ("XDG_BIN_HOME", "/x/stuva/packages/tools/bin"),
            ("XDG_CACHE_HOME", "/x/cache"),
            ("XDG_CONFIG_HOME", "/x/cache/config"),
        ];

        let nested = dirs(Some("/x/home"), &vars);

        for (path, uri) in [
            ("/x/a", "stuva://data/a"),
            ("/x/home/a", "stuva://home/a"),
            ("/x/cache/a", "stuva://cache/a"),
            ("/x/cache/config/a", "stuva://config/a"),
            (
                "/x/stuva/packages/tools/1.0/a",
                "stuva://package/tools/1.0/a",
            ),
            ("/x/stuva/packages/tools/a", "stuva://package/tools/a"),
        ] {
            same(&nested, path, uri);
        }

        // With everything in one place, home is what is used last.
        let vars = [
            ("XDG_DATA_HOME", "/h"),
            ("XDG_CACHE_HOME", "/h"),
            ("XDG_CONFIG_HOME", "/h"),
            ("XDG_BIN_HOME", "/h/bin"),
        ];

        let shared = dirs(Some("/h"), &vars);
        let uri = shared.uri(Path::new("/h/a")).unwrap();
        assert_ne!(uri, Uri::new("stuva://home/a"));
        assert_eq!(shared.resolve(&uri).unwrap(), Path::new("/h/a"));
        same(&shared, "/h/stuva/packages/a/1/b", "stuva://package/a/1/b");
    }

    #[test]
    fn every_form() {
        let vars = [("XDG_DATA_HOME", "/h/x"), ("XDG_BIN_HOME", "/h/x/bin")];
        let dirs = dirs(Some("/h"), &vars);

        let forms = |path: &str| {
            let uris = dirs.uris_of(Path::new(path));
            uris.map(|uri| uri.to_string()).collect::<Vec<_>>()
        };

        assert_eq!(
            forms("/h/x/bin/a"),
            [
                "stuva://home/x/bin/a",
                "stuva://bin/a",
                "stuva://data/bin/a"
            ]
        );
        assert!(forms("/opt/a").is_empty());

        let by = |area, path: &str| dirs.uri_in_area(area, Path::new(path));
        let path = "/h/x/bin/a";
        assert_eq!(by(Area::Bin, path), Some(Uri::new("stuva://bin/a")));
        assert_eq!(by(Area::Data, path), Some(Uri::new("stuva://data/bin/a")));
        assert_eq!(by(Area::Bin, "/h/x/a"), None);
    }

    #[test]
    fn without_home() {
        let dirs = homeless();
        same(&dirs, "/x/share/a", "stuva://data/a");
        same(&dirs, "/x/bin/a", "stuva://bin/a");
        same(&dirs, "/h/a", "/h/a");
        fails(&dirs, "stuva://home/a", "is HOME set?");

        let unknown = dirs
            .uris()
            .filter(|(_, path)| path.is_none())
            .map(|(uri, _)| uri)
            .collect::<Vec<_>>();

        assert_eq!(unknown, [Uri::new("stuva://home")]);
    }

    #[test]
    fn invalid() {
        let dirs = dirs(Some("/h"), &[]);

        for uri in [
            "",
            "a/b",
            "home/a",
            "file:///a",
            "stuva:/home",
            "STUVA://home",
        ] {
            fails(&dirs, uri, "expected stuva://<what>/<path>");
        }

        for uri in ["stuva://", "stuva:///a", "stuva://Home/a", "stuva://../a"] {
            fails(&dirs, uri, "home, bin, data, cache, config, package");
        }

        for uri in [
            "stuva://home/",
            "stuva://home/a/",
            "stuva://home//a",
            "stuva://home/./a",
            "stuva://home/a/../../b",
            "stuva://package/../a/b",
            "stuva://package/a/../b",
            "stuva://package/a/",
            "stuva://prefix/..",
        ] {
            fails(&dirs, uri, "empty, `.` or `..`");
        }

        for (uri, expected) in [
            ("stuva://package", "stuva://package/<name>/<version>/<path>"),
            (
                "stuva://package/a",
                "stuva://package/<name>/<version>/<path>",
            ),
            ("stuva://prefix", "stuva://prefix/<name>/<path>"),
            ("stuva://asset", "stuva://asset/<name>/<path>"),
        ] {
            fails(&dirs, uri, expected);
        }

        assert!(dirs.uri(Path::new("a/b")).is_err());
        assert!(dirs.uri(Path::new(OsStr::from_bytes(b"/h/\xff"))).is_err());
    }
}
