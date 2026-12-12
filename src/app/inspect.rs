//! Looking at what can be installed, and at what is.

use anyhow::{Context as _, Result, bail};

use super::{App, Inspected, Options, parse_spec};
use crate::blocking::run_blocking;
use crate::classify::{Classes, Files, Subject};
use crate::db::Install;
use crate::report;
use crate::source::Source;
use crate::strategy::{self, Outcome};
use crate::system::Env;
use crate::tree::Tree;

impl App {
    /// Look at what `text` names without changing anything. What is installed is
    /// looked for first if it has no `/` and is not a file.
    pub async fn inspect(&self, text: &str, env: &Env, options: &Options) -> Result<String> {
        let source = Source::parse(text, &*self.fs, env);

        if text.contains('/') {
            return self.inspect_source(text, source?, options).await;
        }

        let install = self.installed(text).await;

        if let Ok(source @ Source::File(..)) = source {
            if let Ok(Some(install)) = install {
                tracing::info!(
                    "{text} is also installed, but this is the file with that name; use {}@{} for what is installed",
                    install.name,
                    install.version
                );
            }

            return self.inspect_source(text, source, options).await;
        }

        let Some(install) = install? else {
            let source = source.with_context(|| format!("{text} is not installed"))?;
            return self.inspect_source(text, source, options).await;
        };

        if options.decides() {
            bail!(
                "{text} is already installed, so there is nothing to decide about how to install it; leave out the options to look at it"
            );
        }

        self.inspect_installed(&install).await
    }

    async fn inspect_source(
        &self,
        text: &str,
        source: Source,
        options: &Options,
    ) -> Result<String> {
        self.recipes().await?.considered(options.recipe.as_ref())?;

        let task = self.ui.task("Resolving", text);
        let resolved = self.resolve(source, options, &task).await?;

        let Inspected {
            cached,
            selection,
            mut inspection,
            ..
        } = self.inspect_resolved(resolved, options, &task).await?;

        let (fs, dirs) = (self.fs.clone(), self.dirs.clone());

        let text = run_blocking(move || {
            let name = inspection.identity.name.as_ref();
            let name = name.map_or("", |name| name.value.as_str());

            let planned = match &inspection.outcome {
                Outcome::Planned(_, plan) => plan.links.as_slice(),
                Outcome::Rejected(..) => &[],
            };

            let subject = Subject {
                name,
                tree: &inspection.tree,
                strategy: &strategy::Context {
                    tree: &inspection.tree,
                    host: &inspection.target,
                    name,
                    recipe: None,
                    package: None,
                },
                planned,
                exposure: &inspection.exposure,
            };

            let files = Files::Archive(selection, &cached.path);
            let classes = Classes::new(&*fs, &files, &subject)?;
            inspection.classes = Some(classes);
            Ok(inspection.describe(&dirs))
        })
        .await?;

        self.prune_cache().await?;
        Ok(text)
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

    async fn inspect_installed(&self, install: &Install) -> Result<String> {
        let name = &install.name;
        self.check_there(name, &install.version).await?;

        let dir = self.live(install).await?;
        let files = self.db.files(install.id).await?;
        let planned = self.db.links(install.id).await?;
        let host = self.target(self.db.policy(name).await?.platform);
        let entrypoints = self.db.entrypoints(name).await?;
        let exposure = self.exposure(install, entrypoints).await?;

        let (fs, dirs, install) = (self.fs.clone(), self.dirs.clone(), install.clone());

        run_blocking(move || {
            let tree = Tree::installed(&*fs, &dir, &files);

            let subject = Subject {
                name: &install.name,
                tree: &tree,
                strategy: &strategy::Context {
                    tree: &tree,
                    host: &host,
                    name: &install.name,
                    recipe: None,
                    package: None,
                },
                planned: &planned,
                exposure: &exposure,
            };

            let classes = Classes::new(&*fs, &Files::Installed(&dir), &subject)?;
            Ok(report::installed(
                &install, &tree, &exposure, &classes, &dirs,
            ))
        })
        .await
    }
}
