//! Where things are kept, following the [XDG base directory specification].
//!
//! Every directory is determined by the environment variables that are in the
//! specification, so setting those is enough to make stuva leave the home
//! directory of the user alone:
//!
//! | Variable | Default | Used for |
//! |-|-|-|
//! | `XDG_DATA_HOME` | `~/.local/share` | Packages, Wine prefixes, icons, the database and what is exposed other than programs |
//! | `XDG_CACHE_HOME` | `~/.cache` | Archives |
//! | `XDG_CONFIG_HOME` | `~/.config` | The configuration and recipes |
//!
//! There is no variable for programs in it. stuva uses `XDG_BIN_HOME`, then
//! `bin_dir` in the configuration, then `$XDG_DATA_HOME/../bin` and at last
//! `~/.local/bin`, which is what others do as well.
//!
//! [XDG base directory specification]: https://specifications.freedesktop.org/basedir-spec/latest/

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};

use crate::config::Config;
use crate::current::CURRENT;
use crate::fs::Filesystem;
use crate::strategy::{Area, LinkKind};
use crate::system::Env;
use crate::wine;

/// Where Steam is in the home directory if it is from Flathub.
const FLATPAK_STEAM: &str = ".var/app/com.valvesoftware.Steam/.local/share/Steam";

/// The directories in use.
#[derive(Debug, Clone)]
pub struct Dirs {
    /// The home directory, which is only needed for what there is no variable
    /// for.
    pub home: Option<PathBuf>,
    /// `~/.local/bin`, where programs are exposed.
    pub bin: PathBuf,
    /// `~/.local/share`, where everything else is exposed.
    pub data: PathBuf,
    /// `~/.cache`, where the caches of every program are.
    pub cache: PathBuf,
    /// `~/.config`, where the configuration of every program is.
    pub config: PathBuf,
    /// `~/.local/share/stuva`, which has nothing but what belongs to stuva.
    pub own: PathBuf,
    /// `~/.local/share/stuva/packages`, where archives are unpacked.
    pub packages: PathBuf,
    /// `~/.config/stuva/recipes`, where what the user has changed about recipes
    /// is.
    pub recipes: PathBuf,
    /// `~/.local/share/stuva/prefixes`, where programs for Windows keep their
    /// files.
    pub prefixes: PathBuf,
    /// `~/.local/share/stuva/assets`, where the icons that the user has chosen
    /// or added are kept.
    pub assets: PathBuf,
    /// `~/.local/share/stuva/stuva.db`.
    pub database: PathBuf,
    /// Locked while anything is being changed.
    pub lock: PathBuf,
    /// `~/.cache/stuva/archives`, where archives are downloaded to.
    pub archives: PathBuf,
    /// Where Steam can be, starting with the one to use if it is in several.
    /// `src/expose/wine.sh` looks in the same ones.
    pub steam: Vec<PathBuf>,
    /// Where packages of distributions put what is for Steam.
    pub system_steam: PathBuf,
}

/// Where the programs for Windows of a package keep their files.
///
/// Wine and Proton have one each, since what runs a program can change from one
/// time to the next, and they set up and upgrade theirs differently. Scripts of
/// the package itself have another one, since they pick what to use on their
/// own.
#[derive(Debug, Clone)]
pub struct Prefix {
    /// What the others are in.
    pub dir: PathBuf,
    /// The `WINEPREFIX` of Wine.
    pub wine: PathBuf,
    /// The `STEAM_COMPAT_DATA_PATH` of Proton, which has the prefix in `pfx`.
    pub proton: PathBuf,
    /// The `WINEPREFIX` of scripts which run something through Wine.
    pub scripts: PathBuf,
}

impl Prefix {
    /// The same for something that the user has chosen a directory for, which is
    /// used whatever it is run with. It never becomes a part of `dir`, which is
    /// what is removed along with the package.
    pub fn chosen(self, chosen: Option<&Path>) -> Self {
        match chosen {
            Some(path) => Self {
                dir: self.dir,
                wine: path.to_owned(),
                proton: path.to_owned(),
                scripts: path.to_owned(),
            },
            None => self,
        }
    }

    /// The one that is used by something which is run through either Wine or
    /// Proton, or by scripts which run something through Wine.
    pub fn of(&self, link: LinkKind, kind: Option<wine::Kind>) -> Option<&Path> {
        match (link, kind) {
            (LinkKind::WineWrapper, _) => Some(&self.scripts),
            (LinkKind::Wine, Some(wine::Kind::Wine)) => Some(&self.wine),
            (LinkKind::Wine, Some(wine::Kind::Proton)) => Some(&self.proton),
            // It does not matter which one it is.
            (LinkKind::Wine, None) if self.wine == self.proton => Some(&self.wine),
            _ => None,
        }
    }
}

impl Env {
    /// A directory set through a variable. Those which are not absolute have
    /// to be ignored.
    fn base(&self, name: &str) -> Option<PathBuf> {
        self.var(name)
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
        Ok(self.config_dir()?.join("stuva/config.toml"))
    }

    fn config_dir(&self) -> Result<PathBuf> {
        self.base_or("XDG_CONFIG_HOME", ".config")
    }
}

impl Dirs {
    pub fn new(env: &Env, config: &Config) -> Result<Self> {
        let data = env.base_or("XDG_DATA_HOME", ".local/share")?;
        let cache = env.base_or("XDG_CACHE_HOME", ".cache")?;
        let config_dir = env.config_dir()?;
        let own = data.join("stuva");
        let home = env.home().ok();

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
            recipes: config_dir.join("stuva/recipes"),
            prefixes: own.join("prefixes"),
            assets: own.join("assets"),
            database: own.join("stuva.db"),
            lock: own.join("lock"),
            archives: cache.join("stuva/archives"),
            steam: [
                home.map(|home| home.join(".steam/root")),
                Some(data.join("Steam")),
                home.map(|home| home.join(FLATPAK_STEAM)),
            ]
            .into_iter()
            .flatten()
            .collect(),
            system_steam: PathBuf::from("/usr/share/steam"),
            home: home.map(Path::to_owned),
            data,
            cache,
            config: config_dir,
            own,
        })
    }

    /// The path of the saved GitHub token file.
    pub fn github_token(&self) -> PathBuf {
        self.config.join("stuva/github_token")
    }

    /// The directory of an area.
    pub fn area(&self, area: Area) -> &Path {
        match area {
            Area::Bin => &self.bin,
            Area::Data => &self.data,
        }
    }

    /// The directory an install is unpacked in.
    ///
    /// One can be called the same as [`Self::current`], so that has a character
    /// in front of it that no version has. Not every file system tells upper and
    /// lower case apart.
    pub fn install(&self, name: &str, version: &str) -> PathBuf {
        let package = self.packages.join(name);

        if version.eq_ignore_ascii_case(CURRENT) {
            package.join(format!("@{version}"))
        } else {
            package.join(version)
        }
    }

    /// The directory which has what is in the install in use of a package.
    pub fn current(&self, name: &str) -> PathBuf {
        self.packages.join(name).join(CURRENT)
    }

    /// The prefixes of a package, which all of its installs share.
    pub fn prefix(&self, name: &str) -> Prefix {
        let dir = self.prefixes.join(name);

        Prefix {
            wine: dir.join("wine"),
            proton: dir.join("proton"),
            scripts: dir.join("scripts"),
            dir,
        }
    }

    /// Whether programs are found where they are exposed.
    pub fn bin_in_path(&self, env: &Env, fs: &dyn Filesystem) -> bool {
        env.var("PATH").is_some_and(|path| {
            std::env::split_paths(path).any(|dir| {
                dir == self.bin
                    || (dir.is_absolute()
                        && matches!(
                            (fs.canonicalize(&dir), fs.canonicalize(&self.bin)),
                            (Ok(a), Ok(b)) if a == b
                        ))
            })
        })
    }
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use super::Dirs;
    use crate::config::Config;
    use crate::system::Env;

    #[track_caller]
    fn dirs(
        home: Option<&str>,
        vars: &[(&str, &str)],
        bin_dir: Option<&str>,
    ) -> Option<[String; 4]> {
        let mut env = Env::default();
        env.home = home.map(PathBuf::from);

        for (name, value) in vars {
            env.set(name, value);
        }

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
