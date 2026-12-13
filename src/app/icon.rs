//! Finding the icons that the user chooses.

use std::path::PathBuf;

use anyhow::Result;

use super::{App, inside};
use crate::blocking::run_blocking;
use crate::icon::Image;
use crate::system::Env;

impl App {
    /// Read the icon that is meant by `path` for something in a package, which
    /// can be relative to the install in use if there is nothing at it
    /// otherwise. That is what the paths are relative to when a package is
    /// inspected.
    pub async fn choose_icon(&self, env: &Env, package: &str, path: PathBuf) -> Result<Image> {
        let mut places = vec![match &env.current_dir {
            Some(dir) => dir.join(&path),
            None => path.clone(),
        }];

        // Anything that is wrong with the package is told about once it is
        // changed.
        if path.is_relative()
            && let Ok(install) = self.in_use(package).await
            && let Some(path) = path.to_str()
            && let Ok(path) = inside(&install.name, path)
        {
            places.push(self.live(&install).await?.join(path));
        }

        let fs = self.fs.clone();
        run_blocking(move || Image::choose(&*fs, &places)).await
    }
}
