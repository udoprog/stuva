//! Changing the recipes that tell what files are.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::{env, fs};

use anyhow::{Context as _, Result, bail};

use super::App;
use super::icon::in_current_dir;
use crate::blocking::run_blocking;
use crate::expose::argument;
use crate::hex;
use crate::recipe::{self, Recipe, Recipes, State, TEMPLATE};
use crate::system::Env;
use crate::ui::Task;

impl App {
    /// Every recipe there is, as they are right now.
    pub async fn recipes(&self) -> Result<Recipes> {
        let (fs, dir) = (self.fs.clone(), self.dirs.recipes.clone());
        run_blocking(move || Recipes::load(&*fs, &dir)).await
    }

    /// Change a recipe, or add one if there is none by that name. What to have
    /// in it is what is in the file `from`, or else up to the editor of the
    /// user.
    pub async fn edit_recipe(&self, env: &Env, name: &str, from: Option<&Path>) -> Result<()> {
        let before = self.recipes().await?.find(name).cloned();

        if before.is_none() {
            recipe::check_name(name)?;
        }

        let text = before.as_ref().map_or(TEMPLATE, Recipe::editable);

        // Only there for as long as it has not been saved.
        let (edited, temporary) = match from {
            Some(path) => {
                let (fs, path) = (self.fs.clone(), in_current_dir(env, path));

                let text = run_blocking(move || {
                    fs.read_to_string(&path)
                        .with_context(|| format!("reading {}", path.display()))
                })
                .await?;

                (text, None)
            }
            None => {
                if !self.ui.can_ask() {
                    bail!("there is no terminal to edit {name} in, use --from with a file instead");
                }

                if let Some(reason) = before.as_ref().and_then(Recipe::problem) {
                    tracing::warn!("{name}: {reason}");
                }

                // It gets the terminal to itself.
                self.ui.close();

                let (env, name, text) = (env.clone(), name.to_owned(), text.to_owned());
                let (text, dir) = run_blocking(move || edit(&env, &name, &text)).await?;
                (text, Some(dir))
            }
        };

        let task = self.ui.task("Saving", name);

        if edited == text && from.is_none() {
            discard(temporary);

            task.done(match before {
                Some(..) => format!("Nothing was changed in {name}"),
                None => format!("Nothing was added, since {name} was left as it was"),
            });
            return Ok(());
        }

        let saved = async {
            let _lock = self.lock().await?;
            let (fs, dir) = (self.fs.clone(), self.dirs.recipes.clone());
            let (name, before) = (name.to_owned(), before.clone());
            run_blocking(move || recipe::save(&*fs, &dir, before.as_ref(), &name, &edited)).await
        }
        .await;

        if let (Err(_), Some(dir)) = (&saved, &temporary) {
            tracing::warn!("what you wrote is still in {}", dir.display());
        }

        saved?;
        discard(temporary);

        self.tell_recipe(name, before.as_ref(), &task).await
    }

    /// Go back to what is built in, or else remove a recipe altogether.
    pub async fn remove_recipe(&self, name: &str) -> Result<()> {
        let recipes = self.recipes().await?;
        let recipe = recipes.get(name)?;

        if recipe.file.is_none() {
            bail!(
                "{name} is built in and has not been changed, use `stuva recipe disable {}` to not use it",
                argument(name)
            );
        }

        let task = self.ui.task("Removing", name);
        let (fs, dir) = (self.fs.clone(), self.dirs.recipes.clone());
        let removed = recipe.clone();
        run_blocking(move || recipe::remove(&*fs, &dir, &removed)).await?;

        task.done(match recipe.built_in {
            Some(..) => format!("Removed your changes to {name}, which is as it was built in"),
            None => format!("Removed {name}"),
        });
        Ok(())
    }

    /// Choose whether a recipe is used.
    pub async fn toggle_recipe(&self, name: &str, enabled: bool) -> Result<()> {
        let recipes = self.recipes().await?;
        let recipe = recipes.get(name)?;
        let task = self.ui.task("Changing", name);
        let word = if enabled { "enabled" } else { "disabled" };

        if recipe.disabled != enabled {
            task.done(format!("{name} already is {word}"));
            return Ok(());
        }

        let (fs, dir, of) = (self.fs.clone(), self.dirs.recipes.clone(), name.to_owned());

        run_blocking(move || match enabled {
            true => recipe::enable(&*fs, &dir, &of),
            false => recipe::disable(&*fs, &dir, &of),
        })
        .await?;

        task.done(match enabled {
            true => format!("Enabled {name}"),
            false => format!("Disabled {name}"),
        });

        if enabled && let Some(reason) = recipe.problem() {
            tracing::warn!("{name}: {reason}");
        }

        Ok(())
    }

    /// Tell how a recipe turned out once it has been saved.
    async fn tell_recipe(&self, name: &str, before: Option<&Recipe>, task: &Task) -> Result<()> {
        let recipes = self.recipes().await?;
        let recipe = recipes.get(name)?;

        task.done(match (before, &recipe.state) {
            (None, _) => format!("Added {name}"),
            (Some(..), State::BuiltIn) => format!("Changed {name} back to how it was built in"),
            (Some(..), _) => format!("Changed {name}"),
        });

        let again = format!("use `stuva recipe edit {}` to correct it", argument(name));

        match &recipe.state {
            State::Broken(reason) => {
                tracing::warn!(
                    "{name} is not used, since there is something wrong with it; {again}: {reason}"
                );
            }
            State::Conflict(reason) => tracing::warn!("{name}: {reason}; {again}"),
            _ if recipe.disabled => tracing::info!(
                "{name} is disabled, use `stuva recipe enable {}` to use it",
                argument(name)
            ),
            _ => {}
        }

        Ok(())
    }
}

/// Have the user edit text. Returns what it was changed to, and the directory
/// that it still is in.
///
/// Editors only know about the actual filesystem, so this does not go through
/// any other.
fn edit(env: &Env, name: &str, text: &str) -> Result<(String, PathBuf)> {
    let editor = ["VISUAL", "EDITOR"]
        .into_iter()
        .find_map(|name| env.var(name))
        .unwrap_or("vi".as_ref());

    let mut unique = [0; 8];
    getrandom::fill(&mut unique).context("picking the name of a temporary directory")?;

    let dir = env::temp_dir().join(format!("stuva-{}", hex::encode(&unique)));
    let path = dir.join(format!("{name}.toml"));

    let edited = fs::create_dir(&dir)
        .and_then(|()| fs::write(&path, text))
        .with_context(|| format!("writing {}", path.display()))
        .and_then(|()| {
            // It can have arguments, like `code --wait`.
            let status = Command::new("/bin/sh")
                .args(["-c", r#"eval "$STUVA_EDITOR \"\$1\"""#, "stuva"])
                .arg(&path)
                .env("STUVA_EDITOR", editor)
                .status()
                .with_context(|| format!("running {}", editor.display()))?;

            if !status.success() {
                bail!(
                    "{} did not succeed ({status}), so nothing was changed",
                    editor.display()
                );
            }

            fs::read_to_string(&path).with_context(|| format!("reading {}", path.display()))
        });

    match edited {
        Ok(text) => Ok((text, dir)),
        Err(e) => {
            discard(Some(dir));
            Err(e)
        }
    }
}

fn discard(dir: Option<PathBuf>) {
    if let Some(dir) = dir
        && let Err(e) = fs::remove_dir_all(&dir)
    {
        tracing::debug!("could not remove {}: {e}", dir.display());
    }
}
