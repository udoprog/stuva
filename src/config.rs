//! The configuration file, `~/.config/stuva/config.toml`.

use std::io::ErrorKind;
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};

use because::Context;
use serde::Deserialize;

use crate::error::{Message, Result};
use crate::fs::Filesystem;

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    /// How many installs of each package to keep when old ones are removed,
    /// including the active one.
    pub keep_versions: NonZeroUsize,
    /// How many of the last things that were installed to keep the archives of,
    /// on top of those of everything which is installed.
    pub keep_archives: u32,
    /// How many things to work on at the same time.
    pub parallel: NonZeroUsize,
    /// Where to expose programs, instead of `~/.local/bin`. This is overridden
    /// by `XDG_BIN_HOME`.
    pub bin_dir: Option<PathBuf>,
    /// Where to find the GitHub API.
    pub github_api: String,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            keep_versions: const { NonZeroUsize::new(2).unwrap() },
            keep_archives: 5,
            parallel: const { NonZeroUsize::new(4).unwrap() },
            bin_dir: None,
            github_api: String::from("https://api.github.com"),
        }
    }
}

impl Config {
    /// Load the configuration, which is the default if there is no file.
    pub fn load(fs: &dyn Filesystem, path: &Path) -> Result<Self> {
        let context = || Message::Reading {
            path: path.to_owned(),
        };

        let text = match fs.read_to_string(path) {
            Ok(text) => text,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Self::default()),
            Err(e) => return Err(e).with_context(context),
        };

        toml::from_str(&text).with_context(context)
    }
}

#[cfg(test)]
mod tests {
    use super::Config;

    #[test]
    fn parses() {
        assert_eq!(toml::from_str::<Config>("").unwrap(), Config::default());

        let config = toml::from_str::<Config>("keep_archives = 0\nparallel = 2").unwrap();
        assert_eq!(config.keep_archives, 0);
        assert_eq!(config.parallel.get(), 2);

        for invalid in [
            "parallel = 0",
            "keep = 1",
            "keep_archives = -1",
            "keep_versions = 0",
        ] {
            assert!(toml::from_str::<Config>(invalid).is_err(), "{invalid}");
        }
    }
}
