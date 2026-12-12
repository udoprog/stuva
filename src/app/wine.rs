//! Keeping track of what to run programs for Windows with.

use std::path::Path;

use anyhow::{Result, bail};

use super::{App, path_text};
use crate::blocking::run_blocking;
use crate::expose::quote_shell;
use crate::system::Env;
use crate::wine::{self, Origin, VARIABLE, Wines};

impl App {
    /// Every Wine and Proton there is.
    pub async fn wines(&self, env: &Env) -> Result<Wines> {
        let added = self.db.wines().await?;
        let (fs, dirs, env) = (self.fs.clone(), self.dirs.clone(), env.clone());
        run_blocking(move || Ok(Wines::find(&*fs, &env, &dirs, added))).await
    }

    /// Add a Wine or Proton which is not found otherwise, or give another name
    /// to one that is.
    pub async fn add_wine(&self, env: &Env, path: &Path, name: Option<String>) -> Result<()> {
        let task = self.ui.task("Adding", path.display().to_string());
        let wines = self.wines(env).await?;

        let (fs, env, path) = (self.fs.clone(), env.clone(), path.to_owned());

        let (wine, new) = run_blocking(move || {
            let path = wine::check(&*fs, &env, &path)?;
            wines.name(&*fs, &path, name.as_deref())
        })
        .await?;

        let path = path_text(&wine.path)?;

        if new {
            self.db.add_wine(wine.name.clone(), path.clone()).await?;
            task.done(format!("Added {} as {}", path, wine.name));
        } else {
            let how = match wine.origin {
                Origin::Added => "has already been added as",
                Origin::Found | Origin::Chosen => "does not have to be added, since it is found as",
            };

            task.done(format!("{path} {how} {}", wine.name));
        }

        tracing::info!(
            "run something with it by setting {VARIABLE}={}",
            quote_shell(&path)
        );

        Ok(())
    }

    /// Forget about a Wine or Proton that has been added.
    pub async fn remove_wine(&self, env: &Env, name: &str) -> Result<()> {
        let task = self.ui.task("Removing", name);
        let wines = self.wines(env).await?;
        let wine = wines.get(name)?;
        let path = wine.path.display();

        if wine.origin != Origin::Added {
            bail!(
                "{} is not something that you have added, but what is at {path}",
                wine.name
            );
        }

        self.db.delete_wine(wine.name.clone()).await?;

        task.done(format!(
            "Removed {}, which leaves {path} as it is",
            wine.name
        ));

        Ok(())
    }
}
