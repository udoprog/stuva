//! Keeping track of what to run programs for Windows with.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use because::Context;
use fanfare::Scope;

use super::{App, path_text};

use crate::blocking::run_blocking;
use crate::entry::Choices;
use crate::error::{Message, Result, fail};
use crate::expose::argument;
use crate::hint::hint;
use crate::report;
use crate::strategy::{Link, LinkKind};
use crate::system::Env;
use crate::tell;
use crate::wine::{self, Kind, Origin, RUNNERS, Runner, Used, VARIABLE, Wine, Wines};

impl App {
    /// Every Wine and Proton there is.
    pub async fn wines(&self, env: &Env) -> Result<Wines> {
        let added = self.db.wines().await?;
        let configured = self.db.default_wine().await?;
        let (fs, dirs, env) = (self.fs.clone(), self.dirs.clone(), env.clone());
        run_blocking(move || Ok(Wines::find(&fs, &env, &dirs, added, configured))).await
    }

    /// Work out what the user means by what to run something with.
    pub async fn choose_wine(&self, env: &Env, text: String) -> Result<Runner> {
        let wines = self.wines(env).await?;
        let (fs, env) = (self.fs.clone(), env.clone());
        run_blocking(move || wines.choose(&fs, &env, &text)).await
    }

    /// Make sure that a directory can be used as the Wine prefix of something.
    /// `is_new` is whether that is only now being added.
    pub async fn choose_prefix(&self, env: &Env, path: PathBuf, is_new: bool) -> Result<String> {
        let (fs, dirs, env) = (self.fs.clone(), self.dirs.clone(), env.clone());

        run_blocking(move || path_text(&wine::check_prefix(&fs, &env, &dirs, &path, is_new)?)).await
    }

    /// What something is run with at the moment, for each of what can have been
    /// chosen for it.
    pub async fn used(&self, env: &Env, chosen: Vec<Option<Runner>>) -> Result<Vec<Used>> {
        let wines = self.wines(env).await?;
        let fs = self.fs.clone();

        run_blocking(move || {
            let used = chosen.into_iter().map(|chosen| wines.used(&fs, chosen));
            Ok(used.collect())
        })
        .await
    }

    /// Make sure that what was asked for is of use to how something is run.
    pub(super) fn check_wine(link: &Link, wine: bool, prefix: bool) -> Result<()> {
        let name = &link.dest;

        let option = match (wine, prefix) {
            (true, true) => "--wine and --prefix are",
            (true, false) => "--wine is",
            (false, true) => "--prefix is",
            (false, false) => return Ok(()),
        };

        match link.kind {
            LinkKind::Wine => Ok(()),
            LinkKind::WineWrapper if !wine => Ok(()),
            LinkKind::WineWrapper => fail!(Message::OnlyPrefix {
                name: name.to_string()
            }),
            LinkKind::Wrapper if !wine => fail!(Message::MaybeWineScript {
                option,
                name: name.to_string(),
                how: report::how(link.kind).to_owned(),
                path: link.source.clone()
            }),
            _ => fail!(Message::NotThroughWine {
                option,
                name: name.to_string(),
                how: report::how(link.kind).to_owned(),
                path: link.source.clone()
            }),
        }
    }

    /// Tell what follows from something being run with another Wine or Proton,
    /// or with another prefix. Each prefix has its own saves and settings.
    pub(super) async fn tell_wine(
        &self,
        scope: &Scope,
        env: &Env,
        package: &str,
        link: &Link,
        before: Option<&Choices>,
        after: &Choices,
    ) -> Result<()> {
        let unchanged = Choices::default();
        let was = before.unwrap_or(&unchanged);

        let name = &link.dest;

        if !matches!(link.kind, LinkKind::Wine | LinkKind::WineWrapper) {
            if after.wine.is_some() || after.prefix.is_some() {
                scope.note(format_args!(
                    "{name} is not run through Wine, so what was chosen for that is not used for now"
                ));
            }

            return Ok(());
        }

        if was.wine == after.wine && was.prefix == after.prefix {
            return Ok(());
        }

        let used = self
            .used(env, vec![was.wine.clone(), after.wine.clone()])
            .await?;

        let [used_before, used_after] = used.as_slice() else {
            return Ok(());
        };

        if link.kind == LinkKind::Wine
            && let Some(missing) = used_after.missing()
        {
            scope.warning(format_args!("{name} can't be run for now, since {missing}"));
        }

        let prefix = |choices: &Choices, used: &Used| {
            let chosen = choices.prefix.as_deref().map(Path::new);
            let prefix = self.dirs.prefix(package).chosen(chosen);
            prefix.of(link.kind, used.kind).map(Path::to_owned)
        };

        let old = prefix(was, used_before).filter(|_| before.is_some());

        let Some(new) = prefix(after, used_after) else {
            return Ok(());
        };

        // There is no telling what scripts keep in theirs.
        let kind = used_after.kind.filter(|_| link.kind == LinkKind::Wine);

        let fs = self.fs.clone();

        let (new, old, other) = run_blocking(move || {
            let old = old
                .filter(|old| *old != new)
                .map(|old| (fs.canonicalize(&old).is_ok(), old));
            let other = kind.and_then(|kind| wine::other_prefix(&fs, &new, kind));
            Ok((new, old, other))
        })
        .await?;

        let new = new.display();

        match old {
            Some((true, old)) => drop(scope.warning(format_args!(
                "{name} uses the prefix in {new} from now on, which does not have what was saved on the C: drive before; that still is in {}",
                old.display()
            ))),
            Some((false, old)) => scope.note(format_args!(
                "{name} uses the prefix in {new} from now on, instead of the one in {}",
                old.display()
            )),
            None => {}
        }

        match other {
            Some(Kind::Proton) => drop(scope.warning(format_args!(
                "{new} has been used with Proton, which keeps its C: drive in `pfx` in it, so {name} does not find what was saved there"
            ))),
            Some(Kind::Wine) => drop(scope.warning(format_args!(
                "{new} has been used with Wine, while Proton keeps its C: drive in `pfx` in it, so {name} does not find what was saved with Wine"
            ))),
            None => {}
        }

        Ok(())
    }

    /// Add a Wine or Proton which is not found otherwise, or give another name
    /// to one that is.
    pub async fn add_wine(
        &self,
        scope: &Scope,
        env: &Env,
        path: &Path,
        name: Option<String>,
    ) -> Result<()> {
        scope
            .step(format_args!("adding {}", path.display()))
            .run_async(|scope| async move {
                let scope = &scope;
                let wines = self.wines(env).await?;

                let (fs, env, path) = (self.fs.clone(), env.clone(), path.to_owned());

                let (wine, new) = run_blocking(move || {
                    let path = wine::check(&fs, &env, &path)?;
                    wines.name(&fs, &path, name.as_deref())
                })
                .await?;

                let path = path_text(&wine.path)?;

                if new {
                    self.db.add_wine(wine.name.clone(), path.clone()).await?;
                    self.done(scope, format!("Added {} as {}", path, wine.name));
                } else {
                    let how = match wine.origin {
                        Origin::Added => "has already been added as",
                        Origin::Found | Origin::Chosen => {
                            "does not have to be added, since it is found as"
                        }
                    };

                    self.done(scope, format!("{path} {how} {}", wine.name));
                }

                hint!(
                    scope,
                    "run something with it by using `stuva entry edit <name> --wine {}`",
                    argument(&wine.name)
                );

                Ok(())
            })
            .await
    }

    /// Choose what to run programs for Windows with when nothing has been chosen
    /// for them, or with `None` go back to what is found. Everything which runs
    /// one is made again with it, and one package failing does not stop the
    /// others.
    pub async fn set_default_wine(
        &self,
        scope: &Scope,
        env: &Env,
        text: Option<String>,
    ) -> Result<()> {
        let _guard = self.commit.lock().await;

        scope
            .step("choosing what programs for Windows are run with")
            .run_async(|scope| async move {
                let scope = &scope;

                let wine = match text {
                    Some(text) => Some(self.choose_wine(env, text).await?),
                    None => None,
                };

                let before = self.db.default_wine().await?;

                if wine == before {
                    let text = match self.default_label(env).await? {
                        Some(label) => format!("{label} already is the default"),
                        None => String::from("Nothing has been chosen as the default"),
                    };

                    self.done(scope, text);
                    return Ok(());
                }

                self.db.set_default_wine(wine).await?;
                let packages = self.wine_packages().await?;
                let (edits, errors) = self.expose_all(scope, packages).await;

                let text = match self.default_label(env).await? {
                    Some(label) => format!("{label} is the default for programs for Windows"),
                    None => String::from("Programs for Windows are run with what is found"),
                };

                let details = edits.iter().flat_map(|edits| edits.describe()).collect();
                self.done_with(scope, text, details);

                if self.wines(env).await?.variable.is_some() {
                    scope.warning(format_args!(
                        "{VARIABLE} is set, which goes before the default"
                    ));
                }

                let mut errors = errors.into_iter();

                let Some((package, error)) = errors.next() else {
                    return Ok(());
                };

                for (package, e) in errors {
                    tell::warn(
                        scope,
                        format_args!("{package} still runs what it did before: {e:#}"),
                        &e,
                    );
                }

                Err(error).with_context(|| Message::NotDefaultWine { package })
            })
            .await
    }

    /// What the default is called, if there is one.
    async fn default_label(&self, env: &Env) -> Result<Option<String>> {
        let used = self.used(env, vec![None]).await?;
        let used = used.into_iter().next().filter(|used| used.default);
        Ok(used.and_then(|used| used.label().map(str::to_owned)))
    }

    /// The packages that run something with Wine in the version that is in use.
    async fn wine_packages(&self) -> Result<BTreeSet<String>> {
        let mut packages = BTreeSet::new();

        for install in self.db.installs().await?.into_iter().filter(|i| i.active) {
            let exposed = self.db.exposed(install.id).await?;

            if exposed
                .iter()
                .any(|placed| placed.link.kind == LinkKind::Wine)
            {
                packages.insert(install.name);
            }
        }

        Ok(packages)
    }

    /// Forget about a Wine or Proton that has been added.
    pub async fn remove_wine(&self, scope: &Scope, env: &Env, name: &str) -> Result<()> {
        scope
            .step(format_args!("removing {name}"))
            .run_async(|scope| async move {
                let scope = &scope;
                let wines = self.wines(env).await?;
                let wine = wines.get(name)?;
                let path = wine.path.display();

                if wine.origin != Origin::Added {
                    fail!(Message::WineNotAdded {
                        name: wine.name.clone(),
                        path: wine.path.clone()
                    });
                }

                let users = self.run_with(wine).await?;
                self.db.delete_wine(wine.name.clone()).await?;

                self.done(
                    scope,
                    format!("Removed {}, which leaves {path} as it is", wine.name),
                );

                let is_default = match self.db.default_wine().await? {
                    Some(Runner::Path(path)) => {
                        let (fs, wine) = (self.fs.clone(), wine.clone());
                        run_blocking(move || Ok(wine.is_at(&fs, Path::new(&path)))).await?
                    }
                    _ => false,
                };

                if is_default {
                    scope.note(format_args!(
                        "It still is the default for programs for Windows, which is {path}"
                    ));
                    hint!(
                        scope,
                        "use `stuva wine default {RUNNERS}` to choose another one, or --reset to go back to what is found"
                    );
                }

                for (package, name) in users {
                    scope.note(format_args!("{name} in {package} still is run with {path}"));
                    hint!(
                        scope,
                        "use `stuva entry edit {} --wine {RUNNERS}` to change that",
                        argument(&name)
                    );
                }

                Ok(())
            })
            .await
    }

    /// The package and name of everything that a Wine or Proton has been chosen
    /// for.
    async fn run_with(&self, wine: &Wine) -> Result<Vec<(String, String)>> {
        let installs = self.db.installs().await?;
        let packages = installs.into_iter().map(|install| install.name);
        let mut chosen = Vec::new();

        for package in packages.collect::<BTreeSet<_>>() {
            let entrypoints = self.db.entrypoints(&package).await?;

            for (name, choices) in entrypoints.choices() {
                if let Some(Runner::Path(path)) = &choices.wine {
                    chosen.push((PathBuf::from(path), package.clone(), name.to_owned()));
                }
            }
        }

        let (fs, wine) = (self.fs.clone(), wine.clone());

        run_blocking(move || {
            chosen.retain(|(path, ..)| wine.is_at(&fs, path));
            let users = chosen.into_iter().map(|(_, package, name)| (package, name));
            Ok(users.collect())
        })
        .await
    }
}
