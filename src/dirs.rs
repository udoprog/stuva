//! Where things are kept, following the [XDG base directory specification].
//!
//! Every directory is determined by the environment variables that are in the
//! specification, so setting those is enough to make stuva leave the home
//! directory of the user alone:
//!
//! | Variable | Default | Used for |
//! |-|-|-|
//! | `XDG_DATA_HOME` | `~/.local/share` | Packages, the database and what is exposed other than programs |
//! | `XDG_CACHE_HOME` | `~/.cache` | Archives |
//! | `XDG_CONFIG_HOME` | `~/.config` | The configuration |
//!
//! There is no variable for programs in it. stuva uses `XDG_BIN_HOME`, then
//! `bin_dir` in the configuration, then `$XDG_DATA_HOME/../bin` and at last
//! `~/.local/bin`, which is what others do as well.
//!
//! [XDG base directory specification]: https://specifications.freedesktop.org/basedir-spec/latest/

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};

use crate::config::Config;
use crate::strategy::Area;

/// The directories in use.
#[derive(Debug, Clone)]
pub struct Dirs {
    /// `~/.local/bin`, where programs are exposed.
    pub bin: PathBuf,
    /// `~/.local/share`, where everything else is exposed.
    pub data: PathBuf,
    /// `~/.local/share/stuva/packages`, where archives are unpacked.
    pub packages: PathBuf,
    /// `~/.local/share/stuva/stuva.db`.
    pub database: PathBuf,
    /// Locked while anything is being changed.
    pub lock: PathBuf,
    /// `~/.cache/stuva/archives`, where archives are downloaded to.
    pub archives: PathBuf,
}

/// The environment that directories are determined by.
pub struct Env<'a> {
    var: &'a dyn Fn(&str) -> Option<OsString>,
    home: Option<PathBuf>,
}

impl Env<'_> {
    /// The environment of this process.
    pub fn current() -> Env<'static> {
        Env {
            var: &|name| std::env::var_os(name),
            home: std::env::home_dir(),
        }
    }

    /// A directory set through a variable. Those which are not absolute have
    /// to be ignored.
    fn base(&self, name: &str) -> Option<PathBuf> {
        (self.var)(name)
            .map(PathBuf::from)
            .filter(|dir| dir.is_absolute())
    }

    /// The home directory, which does not have to be known if there are
    /// variables for everything.
    fn home(&self) -> Result<&Path> {
        self.home
            .as_deref()
            .filter(|home| home.is_absolute())
            .context("could not determine your home directory, is HOME set?")
    }

    fn base_or(&self, name: &str, default: &str) -> Result<PathBuf> {
        match self.base(name) {
            Some(dir) => Ok(dir),
            None => Ok(self.home()?.join(default)),
        }
    }

    fn expand(&self, dir: &Path) -> Result<PathBuf> {
        let dir = match dir.strip_prefix("~") {
            Ok(rest) => self.home()?.join(rest),
            Err(..) => dir.to_owned(),
        };

        if !dir.is_absolute() {
            bail!(
                "bin_dir has to be an absolute path or start with ~/, but is {}",
                dir.display()
            );
        }

        Ok(dir)
    }

    /// The path of the configuration file.
    pub fn config_file(&self) -> Result<PathBuf> {
        let config = self.base_or("XDG_CONFIG_HOME", ".config")?;
        Ok(config.join("stuva/config.toml"))
    }
}

impl Dirs {
    pub fn new(env: &Env<'_>, config: &Config) -> Result<Self> {
        let data = env.base_or("XDG_DATA_HOME", ".local/share")?;
        let cache = env.base_or("XDG_CACHE_HOME", ".cache")?;
        let own = data.join("stuva");

        let bin = match (env.base("XDG_BIN_HOME"), &config.bin_dir) {
            (Some(dir), _) => dir,
            (None, Some(dir)) => env.expand(dir)?,
            // This is ~/.local/bin by default, since that of the data
            // directory is ~/.local/share.
            (None, None) => match data.parent() {
                Some(parent) => parent.join("bin"),
                None => env.home()?.join(".local/bin"),
            },
        };

        Ok(Self {
            bin,
            packages: own.join("packages"),
            database: own.join("stuva.db"),
            lock: own.join("lock"),
            archives: cache.join("stuva/archives"),
            data,
        })
    }

    /// The directory of an area.
    pub fn area(&self, area: Area) -> &Path {
        match area {
            Area::Bin => &self.bin,
            Area::Data => &self.data,
        }
    }

    /// The directory a package is unpacked in.
    pub fn package(&self, name: &str, version: &str) -> PathBuf {
        self.packages.join(name).join(version)
    }

    /// Whether programs are found where they are exposed.
    pub fn bin_in_path(&self) -> bool {
        std::env::var_os("PATH").is_some_and(|path| {
            std::env::split_paths(&path).any(|dir| {
                dir == self.bin
                    || (dir.is_absolute()
                        && matches!(
                            (dir.canonicalize(), self.bin.canonicalize()),
                            (Ok(a), Ok(b)) if a == b
                        ))
            })
        })
    }
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use super::{Dirs, Env};
    use crate::config::Config;

    #[track_caller]
    fn dirs(
        home: Option<&str>,
        vars: &[(&str, &str)],
        bin_dir: Option<&str>,
    ) -> Option<[String; 4]> {
        let env = Env {
            var: &|name| {
                let (_, value) = vars.iter().find(|(var, _)| *var == name)?;
                Some((*value).into())
            },
            home: home.map(PathBuf::from),
        };

        let config = Config {
            bin_dir: bin_dir.map(PathBuf::from),
            ..Config::default()
        };

        let dirs = Dirs::new(&env, &config).ok()?;
        let config = env.config_file().ok()?;
        let text = |path: &Path| path.to_str().unwrap().to_owned();

        Some([
            text(&dirs.bin),
            text(&dirs.packages),
            text(&dirs.archives),
            text(&config),
        ])
    }

    #[test]
    fn defaults() {
        let expected = [
            "/h/.local/bin",
            "/h/.local/share/stuva/packages",
            "/h/.cache/stuva/archives",
            "/h/.config/stuva/config.toml",
        ]
        .map(String::from);

        assert_eq!(dirs(Some("/h"), &[], None), Some(expected.clone()));

        // Relative ones are invalid, and empty ones the same as not being set.
        let vars = [
            ("XDG_DATA_HOME", "data"),
            ("XDG_CACHE_HOME", ""),
            ("XDG_BIN_HOME", "./bin"),
        ];
        assert_eq!(dirs(Some("/h"), &vars, None), Some(expected));
        assert_eq!(dirs(None, &[], None), None);
    }

    #[test]
    fn variables() {
        let vars = [
            ("XDG_DATA_HOME", "/x/share"),
            ("XDG_CACHE_HOME", "/x/cache"),
            ("XDG_CONFIG_HOME", "/x/config"),
        ];

        let expected = [
            "/x/bin",
            "/x/share/stuva/packages",
            "/x/cache/stuva/archives",
            "/x/config/stuva/config.toml",
        ]
        .map(String::from);

        // These are enough to not need a home directory.
        assert_eq!(dirs(None, &vars, None), Some(expected));
    }

    #[test]
    fn programs() {
        let bin = |vars: &[(&str, &str)], bin_dir| {
            let [bin, ..] = dirs(Some("/h"), vars, bin_dir)?;
            Some(bin)
        };

        let var = [("XDG_BIN_HOME", "/b")];
        assert_eq!(bin(&var, Some("~/bin")).as_deref(), Some("/b"));
        assert_eq!(bin(&[], Some("~/bin")).as_deref(), Some("/h/bin"));
        assert_eq!(bin(&[], Some("/opt/bin")).as_deref(), Some("/opt/bin"));
        assert_eq!(bin(&[], Some("bin")), None);
    }
}
