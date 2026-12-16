//! Changing the recipes that tell what files are.

use std::path::Path;

use because::Context as _;
use fanfare::Scope;

use super::App;
use super::editor::{discard, edit};
use super::icon::in_current_dir;

use crate::blocking::run_blocking;
use crate::error::{Message, Result, fail};
use crate::expose::argument;
use crate::hint::hint;
use crate::recipe::{self, Recipe, Recipes, State, TEMPLATE};
use crate::system::Env;

impl App {
    /// Every recipe there is, as they are right now.
    pub async fn recipes(&self) -> Result<Recipes> {
        let (fs, dir) = (self.fs.clone(), self.dirs.recipes.clone());
        run_blocking(move || Recipes::load(&*fs, &dir)).await
    }

    /// Change a recipe, or add one if there is none by that name. What to have
    /// in it is what is in the file `from`, or else up to the editor of the
    /// user.
    pub async fn edit_recipe(
        &self,
        scope: &Scope,
        env: &Env,
        name: &str,
        from: Option<&Path>,
    ) -> Result<()> {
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
                    fs.read_to_string(&path).with_context(|| Message::Reading {
                        path: path.to_owned(),
                    })
                })
                .await?;

                (text, None)
            }
            None => {
                if !self.ui.can_ask() {
                    fail!(Message::NoOneToEditRecipe {
                        name: name.to_owned()
                    });
                }

                if let Some(reason) = before.as_ref().and_then(Recipe::problem) {
                    scope.warning(format_args!("{name}: {reason}"));
                }

                // It gets the terminal to itself.
                self.ui.close();

                let (env, file, text) = (env.clone(), format!("{name}.toml"), text.to_owned());
                let editor = self.editor.clone();
                let (text, dir) = run_blocking(move || edit(&*editor, &env, &file, &text)).await?;
                (text, Some(dir))
            }
        };

        let before = &before;

        scope
            .step(format_args!("saving {name}"))
            .run_async(|scope| async move {
                let scope = &scope;
                if edited == text && from.is_none() {
                    discard(&*self.editor, temporary);

                    self.done(
                        scope,
                        match before {
                            Some(..) => format!("Nothing was changed in {name}"),
                            None => format!("Nothing was added, since {name} was left as it was"),
                        },
                    );
                    return Ok(());
                }

                let saved = async {
                    let _lock = self.lock(scope).await?;
                    let (fs, dir) = (self.fs.clone(), self.dirs.recipes.clone());
                    let (name, before) = (name.to_owned(), before.clone());
                    run_blocking(move || recipe::save(&*fs, &dir, before.as_ref(), &name, &edited))
                        .await
                }
                .await;

                if let (Err(_), Some(dir)) = (&saved, &temporary) {
                    scope.warning(format_args!("what you wrote is still in {}", dir.display()));
                }

                saved?;
                discard(&*self.editor, temporary);

                self.tell_recipe(name, before.as_ref(), scope).await
            })
            .await
    }

    /// Go back to what is built in, or else remove a recipe altogether.
    pub async fn remove_recipe(&self, scope: &Scope, name: &str) -> Result<()> {
        let recipes = self.recipes().await?;
        let recipe = recipes.get(name)?;

        if recipe.file.is_none() {
            fail!(Message::RecipeNotChanged {
                name: name.to_owned()
            });
        }

        scope
            .step(format_args!("removing {name}"))
            .run_async(|scope| async move {
                let scope = &scope;
                let (fs, dir) = (self.fs.clone(), self.dirs.recipes.clone());
                let removed = recipe.clone();
                run_blocking(move || recipe::remove(&*fs, &dir, &removed)).await?;

                self.done(
                    scope,
                    match recipe.built_in {
                        Some(..) => {
                            format!("Removed your changes to {name}, which is as it was built in")
                        }
                        None => format!("Removed {name}"),
                    },
                );
                Ok(())
            })
            .await
    }

    /// Choose whether a recipe is used.
    pub async fn toggle_recipe(&self, scope: &Scope, name: &str, enabled: bool) -> Result<()> {
        let recipes = self.recipes().await?;
        let recipe = recipes.get(name)?;
        scope
            .step(format_args!("changing {name}"))
            .run_async(|scope| async move {
                let scope = &scope;
                let word = if enabled { "enabled" } else { "disabled" };

                if recipe.disabled != enabled {
                    self.done(scope, format!("{name} already is {word}"));
                    return Ok(());
                }

                let (fs, dir, of) = (self.fs.clone(), self.dirs.recipes.clone(), name.to_owned());

                run_blocking(move || match enabled {
                    true => recipe::enable(&*fs, &dir, &of),
                    false => recipe::disable(&*fs, &dir, &of),
                })
                .await?;

                self.done(
                    scope,
                    match enabled {
                        true => format!("Enabled {name}"),
                        false => format!("Disabled {name}"),
                    },
                );

                if enabled && let Some(reason) = recipe.problem() {
                    scope.warning(format_args!("{name}: {reason}"));
                }

                Ok(())
            })
            .await
    }

    /// Tell how a recipe turned out once it has been saved.
    async fn tell_recipe(&self, name: &str, before: Option<&Recipe>, scope: &Scope) -> Result<()> {
        let recipes = self.recipes().await?;
        let recipe = recipes.get(name)?;

        self.done(
            scope,
            match (before, &recipe.state) {
                (None, _) => format!("Added {name}"),
                (Some(..), State::BuiltIn) => format!("Changed {name} back to how it was built in"),
                (Some(..), _) => format!("Changed {name}"),
            },
        );

        let again = format!("use `stuva recipe edit {}` to correct it", argument(name));

        match &recipe.state {
            State::Broken(reason) => {
                scope
                    .warning(format_args!(
                        "{name} is not used, since there is something wrong with it: {reason}"
                    ))
                    .hint(again);
            }
            State::Conflict(reason) => {
                scope.warning(format_args!("{name}: {reason}")).hint(again);
            }
            _ if recipe.disabled => {
                scope.note(format_args!("{name} is disabled"));
                hint!(
                    scope,
                    "use `stuva recipe enable {}` to use it",
                    argument(name)
                );
            }
            _ => {}
        }

        Ok(())
    }
}
