//! Looking at what can be installed, and at what is.

use because::Context as _;
use fanfare::Scope;

use super::{App, Inspected, Options, inside, parse_spec};

use crate::blocking::run_blocking;
use crate::classify::chosen::Classified;
use crate::classify::{Classes, Files, Subject};
use crate::db::Install;
use crate::entry::Exposure;
use crate::error::{Message, Result, fail};
use crate::hint::hint;
use crate::kept;
use crate::report;
use crate::source::Source;
use crate::strategy;
use crate::system::Env;
use crate::tell::Told;
use crate::tree::Tree;

impl App {
    /// Look at what `text` names without changing anything. What is installed is
    /// looked for first if it has no `/` and is not a file.
    pub async fn inspect(
        &self,
        scope: &Scope,
        text: &str,
        env: &Env,
        options: &Options,
    ) -> Result<String> {
        let source = Source::parse(text, &*self.fs, env);

        if text.contains('/') {
            return self.inspect_source(scope, text, source?, options).await;
        }

        let install = self.installed(text).await;

        if let Ok(source @ Source::File(..)) = source {
            if let Ok(Some(install)) = install {
                self.done(
                    scope,
                    format!("{text} is also installed, but this is the file with that name"),
                );
                hint!(
                    scope,
                    "use {}@{} for what is installed",
                    install.name,
                    install.version
                );
            }

            return self.inspect_source(scope, text, source, options).await;
        }

        let Some(install) = install? else {
            let source = source.with_context(|| Message::NotInstalled {
                spec: text.to_owned(),
            })?;
            return self.inspect_source(scope, text, source, options).await;
        };

        if options.decides() {
            fail!(Message::NothingToDecide {
                text: text.to_owned()
            });
        }

        self.inspect_installed(scope, &install).await
    }

    async fn inspect_source(
        &self,
        scope: &Scope,
        text: &str,
        source: Source,
        options: &Options,
    ) -> Result<String> {
        scope
            .step(format_args!("resolving {text}"))
            .run_async(|scope| async move {
                let scope = &scope;
                let resolved = self.resolve(source, options, scope).await?;

                let Inspected {
                    cached,
                    selection,
                    mut inspection,
                    ..
                } = self.inspect_resolved(resolved, options, scope).await?;

                let (fs, dirs) = (self.fs.clone(), self.dirs.clone());
                let theme = self.ui.out_theme();
                let heuristics = self.heuristics().await?.clone();

                let text = run_blocking(move || {
                    let name = inspection.identity.name.as_ref();
                    let name = name.map_or("", |name| name.value.as_str());

                    let subject = Subject {
                        name,
                        tree: &inspection.tree,
                        strategy: &strategy::Context {
                            tree: &inspection.tree,
                            host: &inspection.target,
                            name,
                            package: None,
                            heuristics: &heuristics,
                        },
                        exposure: &inspection.exposure,
                    };

                    let files = Files::Archive(selection, &cached.path);
                    let classes = Classes::new(&*fs, &files, &subject)?;
                    inspection.classes = Some(classes);
                    Ok(inspection.result(&dirs, theme))
                })
                .await?;

                self.prune_cache().await?;
                Ok(text)
            })
            .await
    }

    /// The install that is meant by `<name>[@<version>]`, which is the one in
    /// use if there are several. `None` if there is no such package.
    async fn installed(&self, spec: &str) -> Result<Option<Install>> {
        let Ok((name, _)) = parse_spec(spec) else {
            return Ok(None);
        };

        let installs = self.db.installs().await?;

        if !installs.iter().any(|i| i.name == name || i.is_from(&name)) {
            return Ok(None);
        }

        let installs = self.find(spec).await?;
        Ok(installs.into_iter().max_by_key(|i| (i.active, i.activated)))
    }

    async fn inspect_installed(&self, scope: &Scope, install: &Install) -> Result<String> {
        let dirs = self.dirs.clone();
        let theme = self.ui.out_theme();

        self.describe_installed(scope, install, move |described| {
            let Described {
                install,
                tree,
                exposure,
                classes,
                classified,
            } = described;

            report::installed(install, tree, exposure, &classes, classified, &dirs, theme)
        })
        .await
    }

    /// Describe what the files at a path, or which match a pattern, are used as
    /// in what is installed.
    pub async fn classes_at(&self, scope: &Scope, spec: &str, text: &str) -> Result<String> {
        let installs = self.find(spec).await?;

        let install = installs
            .into_iter()
            .max_by_key(|install| (install.active, install.activated))
            .with_context(|| Message::NotInstalled {
                spec: spec.to_owned(),
            })?;

        let path = inside(&install.name, text)?;

        let files = self.db.files(install.id).await?;
        let of = [path.clone()];
        let is_there = files.iter().any(|file| kept::covers(&of, &file.path));

        if !is_there {
            let entrypoints = self.db.entrypoints(&install.name).await?;

            if entrypoints.classified.get(&path).is_none() {
                fail!(Message::NothingAt {
                    path,
                    name: install.name,
                    version: install.version
                });
            }
        }

        let theme = self.ui.out_theme();

        self.describe_installed(scope, &install, move |mut described| {
            let classes = &mut described.classes;
            classes.all.retain(|c| kept::covers(&of, c.path.as_str()));

            report::classes_at(
                described.install,
                described.exposure,
                &described.classes,
                described.classified,
                &path,
                theme,
            )
        })
        .await
    }

    /// Determine what the files in an install are used as.
    async fn describe_installed(
        &self,
        scope: &Scope,
        install: &Install,
        describe: impl FnOnce(Described<'_>) -> String + Send + 'static,
    ) -> Result<String> {
        let name = &install.name;
        self.check_there(name, &install.version).await?;

        let dir = self.live(install).await?;
        let files = self.db.files(install.id).await?;
        let host = self.target(self.db.policy(name).await?.platform);
        let entrypoints = self.db.entrypoints(name).await?;
        let classified = entrypoints.classified.clone();
        let exposure = self.exposure(install, entrypoints).await?;

        let (fs, install) = (self.fs.clone(), install.clone());
        let heuristics = self.heuristics().await?.clone();

        let scope = scope.clone();

        run_blocking(move || {
            let mut told = Told::default();
            let tree = Tree::installed(&*fs, &dir, &files, &mut told);
            told.tell(&scope);

            let subject = Subject {
                name: &install.name,
                tree: &tree,
                strategy: &strategy::Context {
                    tree: &tree,
                    host: &host,
                    name: &install.name,
                    package: None,
                    heuristics: &heuristics,
                },
                exposure: &exposure,
            };

            let classes = Classes::new(&*fs, &Files::Installed(&dir), &subject)?;

            Ok(describe(Described {
                install: &install,
                tree: &tree,
                exposure: &exposure,
                classes,
                classified: &classified,
            }))
        })
        .await
    }
}

/// What is in an install, and what it is used as.
struct Described<'a> {
    install: &'a Install,
    tree: &'a Tree,
    exposure: &'a Exposure,
    classes: Classes,
    classified: &'a Classified,
}
