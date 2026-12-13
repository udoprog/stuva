//! What stuva does, behind its command line.

pub mod assets;
mod classify;
mod current;
mod icon;
mod inspect;
mod moved;
mod staging;
mod wine;

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};
use std::slice;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use anyhow::{Context as _, Result, anyhow, bail};
use relative_path::{RelativePath, RelativePathBuf};
use reqwest::Url;
use tokio::sync::{Mutex, OnceCell, Semaphore};
use tokio::task::JoinSet;
use tracing::instrument::WithSubscriber;

use self::current::{Replaced, Target};
use self::staging::{Changing, Prepared, unheard};
use crate::archive::{Archive, Selection};
use crate::assets::{self as stored, Asset, Picked};
use crate::blocking::run_blocking;
use crate::cache::{Cache, Cached, Swept};
use crate::classify::chosen::{Applied, Resolved as Classes, Unused};
use crate::config::Config;
use crate::current::{How, Snapshot};
use crate::db::{Changes, Db, FileRow, Install, InstallId, NewInstall, Placed, Policy, Sha256};
use crate::dirs::{Dirs, Prefix};
use crate::edit::{self, Edits, FileEdit, Removed};
use crate::entry::{
    self, Choices, Entrypoint, Entrypoints, Exposure, File, Missing, Modified, Names, Origin,
    Wanted,
};
use crate::expose::{self, Occupant, Ready};
use crate::fs::{Filesystem, Kind, Lock, StagedFs, optional};
use crate::github::{self, Github, Pick};
use crate::icon::find::is_image;
use crate::identify::{self, Evidence, Found, Identity, Tag};
use crate::kept::{
    self, Carried, Coming, Conflict, Decision, Difference, Found as Where, Group, Place as Dir,
    Rules,
};
use crate::platform::{Host, Platform};
use crate::recipe::{Choice, Fit, Recipe, Recipes, Subject};
use crate::report::{self, Inspection};
use crate::source::{self, Source};
use crate::strategy::{self, Area, Link, LinkKind, Outcome, Plan};
use crate::system::{Env, System};
use crate::tree::{NodeKind, Tree, confine};
use crate::ui::{self, Task, Ui};
use crate::unpack::{self, Change};
use crate::version;
use crate::wine::Used;

/// The directory which archives are unpacked to before they are moved in
/// place. Names of packages can't start with a dot.
const STAGING: &str = ".staging";

/// What an install that is being replaced is in, inside of [`STAGING`]. Below
/// it is the name of the package and then the version.
const REPLACED: &str = "replaced-";

/// How to install something.
#[derive(Debug, Default, Clone)]
pub struct Options {
    /// The name to use, rather than the one which is determined.
    pub name: Option<String>,
    /// The version to use, rather than the one which is determined.
    pub version: Option<String>,
    /// Part of the name or glob pattern of the file to download from a release.
    pub asset: Option<String>,
    /// Interactively pick which asset to download from a release.
    pub pick: bool,
    /// Release tag pattern or filter to pick a release from a repository.
    pub release: Option<String>,
    /// Interactively pick which release to install from a repository.
    pub pick_release: bool,
    /// Include prereleases when selecting a release by pattern or interactively.
    pub prereleases: bool,
    /// The platform to install it for, rather than the one stuva runs on.
    pub platform: Option<Platform>,
    /// Whether to add graphical programs to the menu of applications.
    pub desktop: Option<bool>,
    /// The recipe to use, rather than the one which matches.
    pub recipe: Option<Choice>,
    /// Whether to only unpack it, without exposing anything on its own.
    pub stow: Option<bool>,
    /// What the directory of the install in use is made of.
    pub current: Option<How>,
    /// What to name in it.
    pub entries: Vec<Wanted>,
    /// The names of what the user has decided on which is allowed to disappear.
    pub allow_missing: Vec<String>,
    /// Replace what is in the way.
    pub force: bool,
    /// Ask about what has not been decided yet.
    pub ask: bool,
    /// The install that is being updated.
    pub previous: Option<Install>,
}

impl Options {
    /// Whether anything about what to install, or how, is given.
    fn decides(&self) -> bool {
        self.name.is_some()
            || self.asset.is_some()
            || self.pick
            || self.release.is_some()
            || self.pick_release
            || self.platform.is_some()
            || self.desktop.is_some()
            || self.recipe.is_some()
    }

    fn pick(&self) -> Pick<'_> {
        let previous = self.previous.as_ref();

        Pick {
            filter: self.asset.as_deref(),
            previous: previous.and_then(|i| Some((i.asset.as_deref()?, i.version.as_str()))),
        }
    }
}

/// Where to get an archive.
struct Resolved {
    location: Location,
    repo: Option<String>,
    tag: Option<String>,
    asset: Option<String>,
    /// The asset pattern or filter to remember for future releases.
    asset_pattern: Option<String>,
    /// The release tag pattern or filter to remember for future releases.
    release_pattern: Option<String>,
    /// The platform to install it for, unless it is the one stuva runs on.
    platform: Option<Platform>,
    /// The release that it is from.
    release: Option<github::Release>,
    /// What has been decided about the recipe to use.
    recipe: Option<Choice>,
    /// Whether the file was picked by a recipe, which only has been compared
    /// with the release so far.
    by_recipe: bool,
}

/// An archive which has been read, and what can be told about it right away.
struct Opened {
    cached: Cached,
    selection: Selection,
    tree: Tree,
    identity: Identity,
    /// What has been decided about the package before.
    before: Policy,
}

enum Location {
    Url(Url, Option<Sha256>),
    File(PathBuf),
}

/// An archive which has been looked at.
struct Inspected {
    cached: Cached,
    resolved: Resolved,
    selection: Selection,
    inspection: Inspection,
    /// What has been decided before, and what has now.
    policies: (Policy, Policy),
    /// Whether its scripts are to use the Wine prefix of the package.
    wine_prefix: bool,
    /// What the recipe keeps of what is added or changed.
    keep: Vec<String>,
    /// What is carried over to it from what is installed.
    coming: Coming,
}

/// What something to run is looked for in, which is or is about to be an
/// install.
struct Place<'a> {
    name: &'a str,
    version: &'a str,
    policy: &'a Policy,
    contents: Contents<'a>,
}

/// An install which another one is switched to from, or that is replaced.
struct Leaving {
    install: Install,
    files: Vec<FileRow>,
    rules: Rules,
    differences: Vec<Difference>,
}

/// What a package exposed before it was changed.
struct Before {
    paths: Vec<PathBuf>,
    /// The same, without what is no longer there.
    ready: Arc<[Ready]>,
}

/// What has been decided about what is about to be exposed.
struct Decided<'a> {
    /// The version that is switched to, if that is worth telling.
    version: Option<&'a str>,
    policy: &'a Policy,
    /// What a recipe or a strategy came up with for it.
    planned: &'a [Link],
    changes: &'a Changes,
}

/// Where the files of an install are.
enum Contents<'a> {
    Installed(&'a Install),
    /// In an archive, for what is being installed, along with what is carried
    /// over to it.
    Archive(&'a Tree, &'a Coming),
}

/// What something that the user wants to name turned out to be.
enum Named {
    New {
        entry: Box<Entrypoint>,
        /// Whether it has to be decided if it is in the menu of applications.
        ask: bool,
    },
    /// There already is one like it, by this name.
    Same(String),
}

/// How to add an entrypoint.
#[derive(Debug, Default, Clone)]
pub struct AddOptions {
    /// What to run it by, rather than the name of the file.
    pub name: Option<String>,
    pub choices: Choices,
    /// The icon that was chosen.
    pub icon: Option<Picked>,
    /// Replace what is in the way.
    pub force: bool,
}

/// How to change an entrypoint.
#[derive(Debug, Default, Clone)]
pub struct EditOptions {
    /// Go back to how it was, before making any other changes.
    pub reset: bool,
    /// What to run it by.
    pub name: Option<String>,
    /// The file to run.
    pub path: Option<String>,
    pub choices: Choices,
    /// Go back to what is found to run it with.
    pub no_wine: bool,
    /// Go back to the Wine prefix of the package.
    pub no_prefix: bool,
    /// The icon that was chosen.
    pub icon: Option<Picked>,
    /// Replace what is in the way.
    pub force: bool,
}

impl EditOptions {
    /// Whether there is nothing to change.
    pub fn is_empty(&self) -> bool {
        !(self.reset || self.no_wine || self.no_prefix)
            && self.name.is_none()
            && self.path.is_none()
            && self.choices == Choices::default()
    }

    /// Change what has been chosen before.
    fn apply(&self, choices: &mut Choices) {
        if self.no_wine {
            choices.wine = None;
        }

        if self.no_prefix {
            choices.prefix = None;
        }

        choices.apply(self.choices.clone());
    }
}

/// Something that a package is run by.
pub struct Listed {
    pub package: String,
    pub name: String,
    /// Neither this nor the kind is always known for what is not exposed at the
    /// moment.
    pub path: Option<String>,
    pub kind: Option<entry::Kind>,
    pub origin: Origin,
}

/// A newer version of something that is installed.
pub struct Update {
    pub install: Install,
    pub release: github::Release,
    pub version: String,
}

/// The state of an install.
pub struct Verified {
    pub install: Install,
    /// What has changed without anybody having said that it is fine.
    pub changes: Vec<(String, Change)>,
    pub kept: Vec<Group>,
    pub ignored: Vec<Group>,
    /// What is no longer exposed the way it was, and the icons that the user has
    /// chosen which are not as they were. This is what happened to them, which
    /// is `stale` for what still is for other directories, and where they are.
    pub links: Vec<(&'static str, String)>,
}

/// Something that is not the way it was unpacked.
pub struct Differing {
    pub package: String,
    pub version: String,
    pub difference: Difference,
}

/// What came out of removing old installs.
#[derive(Default)]
pub struct Pruned {
    /// The number of installs that were removed.
    pub installs: usize,
    /// How large those were.
    pub unpacked: u64,
    /// The archives that were removed from the cache.
    pub cached: Swept,
    /// Why anything else could not be removed.
    pub errors: Vec<anyhow::Error>,
}

impl Pruned {
    /// Describe how much space was freed.
    pub fn freed(&self) -> String {
        let total = ui::bytes(self.unpacked.saturating_add(self.cached.size));

        match self.cached.size {
            0 => format!("freed {total}"),
            cached => format!("freed {total}, {} of it in the cache", ui::bytes(cached)),
        }
    }
}

#[derive(Clone)]
pub struct App {
    pub config: Config,
    pub dirs: Dirs,
    pub ui: Ui,
    pub db: Db,
    pub host: Host,
    pub fs: Arc<dyn Filesystem>,
    /// Set if nothing is to be changed, in which case this is what `fs` is and
    /// `db` is a copy.
    dry: Option<StagedFs>,
    cache: Cache,
    github: Github,
    recipes: Arc<OnceCell<Recipes>>,
    /// Held while changing what is installed.
    commit: Arc<Mutex<()>>,
    /// The URLs of archives which have been used. These are kept for now even
    /// if they were not installed, since that is likely to be tried again.
    used: Arc<Mutex<Vec<String>>>,
    staged: Arc<AtomicU64>,
    /// The lock if it already is held, see [`Self::lock`].
    locked: Arc<Mutex<Option<Lock>>>,
}

impl App {
    /// With `dry_run` nothing is changed apart from the cache, while everything
    /// looks like it is.
    pub async fn new(
        config: Config,
        dirs: Dirs,
        ui: Ui,
        system: &System,
        dry_run: bool,
    ) -> Result<Self> {
        let client = crate::http::client(system.proxy)?;
        let archives = dirs.archives.clone();

        let Rehearsal { fs, dry, locked } = match dry_run {
            true => Rehearsal::new(&system.fs, &dirs).await?,
            false => Rehearsal {
                fs: system.fs.clone(),
                dry: None,
                locked: None,
            },
        };

        // The lock and the database are next to the packages.
        let host = {
            let (fs, packages) = (fs.clone(), dirs.packages.clone());

            run_blocking(move || {
                fs.create_dir_all(&packages)
                    .with_context(|| format!("creating {}", packages.display()))?;
                Ok(Host::current(&*fs))
            })
            .await?
        };

        let db = match &system.db {
            Some(db) => Some(db.clone()),
            None if dry.is_some() && !has_database(&system.fs, &dirs).await? => None,
            None => Some(Db::open(&dirs.database).await?),
        };

        let db = match db {
            Some(db) => db.within(&dirs).await?,
            // There is nothing to copy.
            None => Db::memory().await?.within(&dirs).await?,
        };

        let mut cache = Cache::new(system.fs.clone(), client.clone(), db.clone(), archives);

        let db = match &dry {
            Some(..) => {
                let copy = db.copy().await?.within(&dirs).await?;
                cache.dry_run(fs.clone(), copy.clone());
                copy
            }
            None => db,
        };

        let saved_token = github::load_token(&*system.fs, &dirs.github_token());

        Ok(Self {
            cache,
            github: Github::new(client, &config.github_api, &system.env, saved_token),
            fs,
            dry,
            host,
            config,
            dirs,
            ui,
            db,
            recipes: Arc::default(),
            commit: Arc::default(),
            used: Arc::default(),
            staged: Arc::default(),
            locked: Arc::new(Mutex::new(locked)),
        })
    }

    /// The recipes there are, which are read once something needs them.
    async fn recipes(&self) -> Result<&Recipes> {
        let load = || {
            let (fs, dir) = (self.fs.clone(), self.dirs.recipes.clone());
            run_blocking(move || Recipes::load(&*fs, &dir))
        };

        self.recipes.get_or_try_init(load).await
    }

    /// Make sure that no other stuva is changing anything, for as long as the
    /// lock which is returned is kept around.
    pub async fn lock(&self) -> Result<Lock> {
        let fs = self.fs.clone();
        let path = self.dirs.lock.clone();
        let staging = self.dirs.packages.join(STAGING);
        let locked = self.locked.lock().await.take();
        let is_dry = self.dry.is_some();

        let lock = run_blocking(move || {
            let lock: Lock = match locked {
                Some(lock) => lock,
                // There was nothing to lock.
                None if is_dry => Box::new(()),
                None => take_lock(&*fs, &path)?,
            };

            // Anything there is from a stuva which did not get to finish.
            recover(&*fs, &staging)?;
            Ok(lock)
        })
        .await?;

        let mut broken = self.recover_switches().await?;

        let fs = self.fs.clone();
        let staging = self.dirs.packages.join(STAGING);
        run_blocking(move || remove_dir(&*fs, &staging)).await?;

        broken.extend(self.rename_unpacked().await?);

        for name in broken {
            self.repair(&name).await;
        }

        Ok(lock)
    }

    /// A number that nothing else in the staging area has.
    fn stage(&self) -> u64 {
        self.staged.fetch_add(1, Ordering::Relaxed)
    }

    /// Do something for each item at the same time, up to the configured
    /// limit. The results are in the same order as the items.
    async fn parallel<T, O, F>(
        self: &Arc<Self>,
        items: Vec<T>,
        f: impl Fn(Arc<Self>, T) -> F,
    ) -> Result<Vec<O>>
    where
        F: Future<Output = O> + Send + 'static,
        O: Send + 'static,
    {
        let limit = Arc::new(Semaphore::new(self.config.parallel.get()));
        let mut set = JoinSet::new();

        for (i, item) in items.into_iter().enumerate() {
            let future = f(self.clone(), item);
            let limit = limit.clone();

            let future = async move {
                let _permit = limit.acquire_owned().await;
                (i, future.await)
            };

            set.spawn(future.with_current_subscriber());
        }

        let mut out = BTreeMap::new();

        while let Some(result) = set.join_next().await {
            let (i, result) = result?;
            out.insert(i, result);
        }

        Ok(out.into_values().collect())
    }

    /// Install from any number of sources.
    pub async fn install(
        self: &Arc<Self>,
        sources: Vec<(String, Source)>,
        options: Options,
    ) -> Result<Vec<Result<()>>> {
        self.recipes().await?.considered(options.recipe.as_ref())?;

        let results = self
            .parallel(sources, |app, (text, source)| {
                let options = options.clone();

                async move {
                    let task = app.ui.task("Resolving", text.as_str());

                    let result = app
                        .install_one(source, &options, &task)
                        .await
                        .with_context(|| format!("could not install {text}"));

                    if result.is_err() {
                        task.failed(format!("Failed to install {text}"));
                    }

                    result
                }
            })
            .await?;

        self.prune_cache().await?;
        Ok(results)
    }

    async fn install_one(&self, source: Source, options: &Options, task: &Task) -> Result<()> {
        let resolved = self.resolve(source, options, task).await?;
        self.install_resolved(resolved, options, task).await
    }

    async fn install_resolved(
        &self,
        resolved: Resolved,
        options: &Options,
        task: &Task,
    ) -> Result<()> {
        let inspected = self.inspect_resolved(resolved, options, task).await?;

        let Inspected {
            cached,
            resolved,
            selection,
            inspection,
            policies: (before, policy),
            wine_prefix,
            keep,
            coming,
        } = inspected;

        if !inspection.is_installable() {
            let description = inspection.describe(&self.dirs);

            match &inspection.recipes.used {
                Some((recipe, _)) if is_complete(&inspection.identity, &inspection.tree) => bail!(
                    "the recipe {recipe} does not work for this archive, use --recipe none to not use it\n\n{description}"
                ),
                _ => bail!("stuva does not know how to install this archive\n\n{description}"),
            }
        }

        let Inspection {
            mut tree,
            identity:
                Identity {
                    name: Some(Found { value: name, .. }),
                    version: Some(Found { value: version, .. }),
                    ..
                },
            outcome,
            recipes,
            mut exposure,
            ..
        } = inspection
        else {
            bail!("stuva does not know how to install this archive");
        };

        let (strategy, mut plan) = match outcome {
            Outcome::Planned(strategy, plan) => (strategy, plan),
            // What is only stowed does not need one.
            Outcome::Rejected(..) => ("none", Plan::default()),
        };

        let stow = policy.stow;

        // None of it is of any concern to what is only stowed.
        if stow {
            plan.notes.clear();
            plan.advice.clear();
        }

        // Unlike what is missing from what was unpacked.
        plan.notes.extend(tree.note());

        task.subject(format!("{name} {version}"));

        let installed = self.db.installs_of(&name).await?;

        let advice = plan.advice.join("\n");
        let told = self.db.advice(&name).await? == advice;

        let advise = || {
            for advice in plan.advice.iter().filter(|_| !told) {
                tracing::info!("{name}: {advice}");
            }
        };

        if let Some(other) = installed.iter().find(|i| i.repo != resolved.repo)
            && options.previous.is_none()
            && !options.force
        {
            let from = |repo: &Option<String>| match repo {
                Some(repo) => format!("github.com/{repo}"),
                None => String::from("elsewhere"),
            };

            bail!(
                "there already is a {name} from {}, but this one is from {}; use --as to install it under another name, or --force if they are the same",
                from(&other.repo),
                from(&resolved.repo),
            );
        }

        let same = installed
            .iter()
            .find(|i| i.version == version && !options.force);

        if same.is_some_and(|same| same.sha256 != cached.row.sha256) {
            bail!(
                "{name} {version} is already installed from a different archive, use --force to replace it"
            );
        }

        // Another one out of the same bundle has the same name and version.
        if let Some(same) = same
            && selection.is_part()
        {
            let files = self.db.files(same.id).await?;
            let (fs, path) = (self.fs.clone(), cached.path.clone());
            task.bytes("Comparing", tree.size());

            let (is_same, scanned) = counted(task, move |progress| {
                let is_same = unpack::has_files(&*fs, selection, &path, &tree, &files, progress)?;
                Ok((is_same, tree))
            })
            .await?;

            tree = scanned;

            if !is_same {
                bail!(
                    "{name} {version} is already installed from another package in the same bundle, use --force to replace it"
                );
            }
        }

        let place = Place {
            name: &name,
            version: &version,
            policy: &policy,
            contents: Contents::Archive(&tree, &coming),
        };

        let added = self
            .add_wanted(
                &place,
                &plan.links,
                wine_prefix,
                options,
                &mut exposure,
                task,
            )
            .await?;

        if let Some(same) = same {
            // This is not where to find out that somebody has removed it.
            for Entrypoint { path, .. } in &added {
                let there = match coming.find(path) {
                    Where::Carried(file) => file.is_some(),
                    Where::At(path) => self.file(same, &path).await?.is_some(),
                };

                if !there {
                    bail!("{path} is missing from {name} {version}, install it again with --force");
                }
            }

            let names = added
                .iter()
                .map(|entry| entry.name.clone())
                .collect::<Vec<_>>();

            if policy != before || !added.is_empty() {
                let mut changes =
                    agreed(&name, &version, &exposure.missing, &options.allow_missing)?;
                changes.add = added;

                let done = if policy != before {
                    format!("Changed how {name} {version} is exposed, which was already installed")
                } else if same.active {
                    format!(
                        "Added {} to {name} {version}, which was already installed",
                        summarize(&names)
                    )
                } else {
                    format!(
                        "Switched to {name} {version}, which was already installed, and added {}",
                        summarize(&names)
                    )
                };

                let install = NewInstall {
                    name: name.clone(),
                    version: version.clone(),
                    strategy,
                    url: cached.row.url.clone(),
                    sha256: cached.row.sha256,
                    repo: resolved.repo,
                    tag: resolved.tag,
                    asset: resolved.asset,
                    policy,
                    advice: advice.clone(),
                    wine_prefix,
                    keep,
                    files: self.db.files(same.id).await?,
                    snapshot: self.db.snapshot(same.id).await?,
                    links: plan.links,
                    changes,
                };

                let _guard = self.commit.lock().await;
                let edits = self.expose_again(same, install, &exposure).await?;
                forgotten(&name, &exposure.missing);
                unused(&name, &version, &exposure.automatic);
                advise();
                task.done_with(done, edits.describe());
                return Ok(());
            }

            if same.active {
                task.done(format!("{name} {version} is already installed"));
                return Ok(());
            }

            let _guard = self.commit.lock().await;
            let edits = self.switch(same, false, &options.allow_missing).await?;
            task.done_with(
                format!("Switched to {name} {version}, which was already installed"),
                edits.describe(),
            );
            return Ok(());
        }

        let mut changes = agreed(&name, &version, &exposure.missing, &options.allow_missing)?;
        changes.add = added;

        let n = self.stage();
        let staging = self.dirs.packages.join(STAGING).join(n.to_string());
        let dir = self.dirs.install(&name, &version);
        let current = self.dirs.current(&name);

        let verb = match self.dry {
            Some(..) => "Reading",
            None => "Unpacking",
        };

        task.bytes(verb, tree.size());

        let (staging, files, unpacked_at) = {
            let (fs, path) = (self.fs.clone(), cached.path.clone());
            let dry = self.dry.clone();
            counted(task, move |progress| {
                let files = unpack::unpack(
                    &*fs,
                    dry.as_ref(),
                    selection,
                    &path,
                    &tree,
                    &staging,
                    progress,
                )?;
                let unpacked_at = unpack::unpacked_at(&*fs, &staging, &files)?;
                Ok((staging, files, unpacked_at))
            })
            .await?
        };

        task.phase("Waiting");
        let _guard = self.commit.lock().await;
        task.phase("Installing");

        let Exposure {
            links,
            names,
            missing,
            automatic,
            ..
        } = exposure;

        let exposing = self.stage_changes();
        let trial = self.trial(&exposing);

        // What is exposed can be in what is carried over.
        unheard(async {
            trial
                .replacing(&name, &version, policy.current, true)
                .await?;
            trial
                .carry_to_new(&name, &version, &staging, &files, &keep)
                .await
        })
        .await?;

        let ready = trial
            .prepare(&name, &staging, &current, &files, links, names)
            .await?;

        // Find out about conflicts before anything is changed.
        self.check(&name, &ready, options.force).await?;

        let exposed_before = self.placed(&name).await?;

        let decided = Decided {
            // What is updated is told along with what it is updated from.
            version: options.previous.is_none().then_some(version.as_str()),
            policy: &policy,
            planned: &automatic.links,
            changes: &changes,
        };

        let edits = trial
            .edits(&name, &exposed_before, &ready, &decided)
            .await?;

        let exposing = self
            .stage_exposed(exposing, &name, &ready, &exposed_before)
            .await?;

        let replacing = self
            .replacing(&name, &version, policy.current, true)
            .await?;

        // This only gives them another name, so there is nothing to undo.
        let carried = self
            .carry_to_new(&name, &version, &staging, &files, &keep)
            .await?;

        // Kept until it is certain that this does not have to be undone.
        let aside = self
            .dirs
            .packages
            .join(STAGING)
            .join(format!("{REPLACED}{n}"))
            .join(&name)
            .join(&version);

        let replaced = {
            let fs = self.fs.clone();
            let (staging, dir, aside) = (staging.clone(), dir.clone(), aside.clone());
            run_blocking(move || swap(&*fs, &staging, &dir, &aside)).await?
        };

        // Nothing is recorded until everything is in place, so if this is
        // interrupted it is as if it was not installed.
        let mut switched = None;

        let result = async {
            if let Some(mut replacing) = replacing {
                if replaced {
                    replacing.moved_to(&aside);
                }

                let to = Target {
                    id: None,
                    version: version.clone(),
                    dir: dir.clone(),
                    files: files.clone(),
                    snapshot: Snapshot::unpacked(unpacked_at),
                };

                switched = Some(self.replace(replacing, to).await?);
            }

            let placed = self.expose(exposing).await?;

            let install = NewInstall {
                name: name.clone(),
                version: version.clone(),
                strategy,
                url: cached.row.url.clone(),
                sha256: cached.row.sha256,
                repo: resolved.repo,
                tag: resolved.tag,
                asset: resolved.asset,
                policy,
                advice: advice.clone(),
                wine_prefix,
                keep,
                files,
                snapshot: switched
                    .as_ref()
                    .and_then(Replaced::snapshot)
                    .unwrap_or_else(|| Snapshot::unpacked(unpacked_at)),
                links: plan.links,
                changes,
            };

            self.db.install(install, placed).await
        }
        .await;

        let id = match result {
            Ok(id) => id,
            Err(e) => {
                let undo = async {
                    // Nothing else is until this has been, since what was
                    // saved is in there.
                    if let Some(switched) = switched {
                        self.put_back(switched).await?;
                    }

                    if replaced {
                        let fs = self.fs.clone();

                        run_blocking(move || {
                            fs.rename(&dir, &staging)?;
                            fs.rename(&aside, &dir)?;
                            Ok(())
                        })
                        .await?;

                        self.restore(&name, &exposed_before, &ready).await
                    } else {
                        // Comes first, since this is what is exposed until
                        // then.
                        self.restore(&name, &exposed_before, &ready).await?;

                        let fs = self.fs.clone();
                        run_blocking(move || remove_unpacked(&*fs, &dir)).await
                    }
                };

                if let Err(e) = undo.await {
                    tracing::warn!(
                        "could not restore what was there before {name} {version}: {e:#}"
                    );
                }

                return Err(e);
            }
        };

        self.clean_assets(Some(&name)).await;
        let carried = carried.into_iter().collect();
        self.switched(&name, &version, id, switched, carried).await;

        if replaced {
            let fs = self.fs.clone();
            run_blocking(move || remove_dir(&*fs, &aside)).await?;
        }

        if let Some((recipe, description)) = &recipes.used
            && !stow
        {
            tracing::info!("{name}: using the recipe {recipe} ({description})");
        }

        for note in &plan.notes {
            tracing::info!("{name}: {note}");
        }

        forgotten(&name, &missing);
        unused(&name, &version, &automatic);
        advise();

        let from = options
            .previous
            .as_ref()
            .map(|i| format!(", up from {}", i.version))
            .unwrap_or_default();

        let commands = self
            .db
            .exposed(id)
            .await?
            .into_iter()
            .filter(|placed| placed.link.area == Area::Bin)
            .map(|placed| placed.link.dest.into_string())
            .collect::<Vec<_>>();

        let installed = if stow { "Stowed" } else { "Installed" };

        let exposed = match commands.as_slice() {
            [] => String::new(),
            commands => format!(" ({})", summarize(commands)),
        };

        task.done_with(
            format!("{installed} {name} {version}{from}{exposed}"),
            edits.describe(),
        );

        if commands.is_empty() && options.previous.is_none() {
            tracing::info!(
                "{name}: use `stuva entry add {name} <path>` to name something to run in it"
            );
        }

        Ok(())
    }

    /// Decide on what the user wants to name in something that is about to be
    /// installed, and expose it along with the rest. Returns what is new.
    ///
    /// What is allowed to disappear is gone by then, so it can be named again
    /// when it has moved.
    async fn add_wanted(
        &self,
        place: &Place<'_>,
        planned: &[Link],
        wine_prefix: bool,
        options: &Options,
        exposure: &mut Exposure,
        task: &Task,
    ) -> Result<Vec<Entrypoint>> {
        let Contents::Archive(tree, coming) = place.contents else {
            return Ok(Vec::new());
        };

        if options.entries.is_empty() {
            return Ok(Vec::new());
        }

        let gone = agreed(
            place.name,
            place.version,
            &exposure.missing,
            &options.allow_missing,
        )?;

        let mut entrypoints = self.db.entrypoints(place.name).await?;

        entrypoints
            .explicit
            .retain(|entry| !gone.forget.contains(&entry.name));
        entrypoints
            .modified
            .retain(|entry| !gone.reset.contains(&entry.automatic));

        let automatic = exposure.automatic.links.clone();
        let mut added = Vec::<(Entrypoint, bool)>::new();

        for wanted in &options.entries {
            let named = self
                .name_entrypoint(place, &entrypoints, &automatic, wanted.clone())
                .await?;

            let Named::New { entry, ask } = named else {
                continue;
            };

            match added.iter().find(|(other, _)| other.name == entry.name) {
                Some((other, _)) if other.path == entry.path => {}
                Some((other, _)) => bail!(
                    "both {} and {} would be run by {}, use --entry <name>=<path> to tell them apart",
                    other.path,
                    entry.path,
                    entry.name
                ),
                None => added.push((*entry, ask)),
            }
        }

        if added.is_empty() {
            return Ok(Vec::new());
        }

        // Nothing is asked until all of them are known to work.
        for (entry, ask) in &mut added {
            if *ask {
                self.ask_for_menu(entry, task).await?;
            }
        }

        let added = added
            .into_iter()
            .map(|(entry, _)| entry)
            .collect::<Vec<_>>();

        entrypoints.explicit.extend(added.iter().cloned());

        let with_added = entrypoints.expose(
            &entry::Target {
                name: place.name,
                host: &self.host,
                policy: place.policy,
                planned,
                resolved: &entrypoints.classified.resolve(tree.files()),
                wine_prefix,
            },
            &|path| coming.look(path, |path| Ok(File::in_tree(tree, path))),
        )?;

        let missing = std::mem::replace(exposure, with_added).missing;
        exposure.missing.extend(missing);
        Ok(added)
    }

    /// Determine where to get the archive of a source.
    async fn resolve(&self, source: Source, options: &Options, task: &Task) -> Result<Resolved> {
        let plain = |location| Resolved {
            location,
            repo: None,
            tag: None,
            asset: None,
            asset_pattern: None,
            release_pattern: None,
            platform: options.platform,
            release: None,
            recipe: options.recipe.clone(),
            by_recipe: false,
        };

        match source {
            Source::File(path) => Ok(plain(Location::File(path))),
            Source::Url(url) => Ok(plain(Location::Url(url, None))),
            Source::Github { repo, tag, asset } => {
                task.phase("Resolving");

                let (release, picked_release_pattern) = if options.pick_release {
                    if !self.ui.is_interactive() {
                        bail!("--pick-release requires an interactive terminal");
                    }

                    let releases = self.github.releases(&repo).await?;
                    let latest_tag = self.github.latest(&repo).await.ok().map(|r| r.tag_name);
                    let current = options.previous.as_ref().and_then(|i| i.tag.as_deref());

                    let Some((picked, pattern)) = self
                        .pick_release_interactive(
                            &repo,
                            &releases,
                            latest_tag.as_deref(),
                            current,
                            options.prereleases,
                            task,
                        )
                        .await?
                    else {
                        bail!("release selection cancelled");
                    };

                    (picked, Some(pattern))
                } else if let Some(tag) = &tag {
                    (self.github.tagged(&repo, tag).await?, None)
                } else if let Some(pattern) = &options.release {
                    let releases = self.github.releases(&repo).await?;
                    let picked =
                        github::pick_release(&releases, &repo, pattern, options.prereleases)?
                            .clone();
                    let remembered = if github::is_glob(pattern) {
                        Some(pattern.clone())
                    } else if pattern == &picked.tag_name {
                        Some(github::suggest_release_pattern(&picked.tag_name))
                    } else {
                        Some(pattern.clone())
                    };
                    (picked, remembered)
                } else {
                    match self.github.latest(&repo).await {
                        Ok(release) => (release, None),
                        Err(err) => {
                            let releases = self.github.releases(&repo).await.unwrap_or_default();
                            let available =
                                releases.iter().filter(|r| !r.draft).collect::<Vec<_>>();

                            if !available.is_empty() && options.ask && self.ui.is_interactive() {
                                let Some((picked, pattern)) = self
                                    .pick_release_interactive(
                                        &repo, &releases, None, None, true, task,
                                    )
                                    .await?
                                else {
                                    bail!("release selection cancelled");
                                };
                                (picked, Some(pattern))
                            } else if !available.is_empty() {
                                let tags = available
                                    .iter()
                                    .take(10)
                                    .map(|r| format!("\n  {}", r.tag_name))
                                    .collect::<String>();
                                bail!(
                                    "{repo} has no release marked as latest; use --release <pattern> or `stuva release {repo}` to pick one:{tags}"
                                );
                            } else {
                                return Err(err);
                            }
                        }
                    }
                };

                let decided = self.decided(&repo, &release.tag_name).await?;
                let platform = options.platform.or(decided.platform);
                let recipe = options.recipe.clone().or(decided.recipe);
                let release_pattern = picked_release_pattern.or(decided.release);
                let effective;
                let effective_options = if options.asset.is_none() && decided.asset.is_some() {
                    effective = Options {
                        asset: decided.asset.clone(),
                        ..options.clone()
                    };
                    &effective
                } else {
                    options
                };

                let release = if tag.is_none()
                    && asset.is_none()
                    && !options.pick
                    && !options.pick_release
                    && options.release.is_none()
                {
                    self.fitting(&repo, release, effective_options, platform, recipe.as_ref())
                        .await?
                } else {
                    release
                };

                if let Some(name) = &asset {
                    let found = release
                        .asset(name)
                        .with_context(|| format!("{} of {repo} has no {name}", release.tag_name))?
                        .clone();

                    return Ok(Resolved {
                        location: locate(&found)?,
                        repo: Some(repo),
                        tag: Some(release.tag_name.clone()),
                        asset: Some(found.name),
                        asset_pattern: decided.asset,
                        release_pattern,
                        platform,
                        release: Some(release),
                        recipe,
                        by_recipe: false,
                    });
                }

                self.resolve_release(
                    repo,
                    release,
                    effective_options,
                    platform,
                    recipe,
                    options.asset.is_some(),
                    decided.asset,
                    release_pattern,
                    task,
                )
                .await
            }
        }
    }

    /// What has been decided about the package that a release is of, as opposed
    /// to others in the same repository.
    async fn decided(&self, repo: &str, tag: &str) -> Result<Policy> {
        let prefix = Tag::parse(tag).prefix;
        let installs = self.db.installs().await?;

        let install = installs.iter().find(|i| {
            i.repo
                .as_ref()
                .is_some_and(|r| r.eq_ignore_ascii_case(repo))
                && i.tag
                    .as_ref()
                    .is_some_and(|t| Tag::parse(t).prefix == prefix)
        });

        match install {
            Some(install) => self.db.policy(&install.name).await,
            None => Ok(Policy::default()),
        }
    }

    /// Find the release to install, which is the latest one unless it lacks
    /// what a recipe goes by while an earlier one has it.
    async fn fitting(
        &self,
        repo: &str,
        latest: github::Release,
        options: &Options,
        platform: Option<Platform>,
        recipe: Option<&Choice>,
    ) -> Result<github::Release> {
        let target = self.target(platform);
        let (fits, chosen) = self.fits(&latest, &target, recipe).await?;

        if fits.is_empty() || fits.iter().any(|(_, fit)| fit.is_match()) {
            return Ok(latest);
        }

        let filter = options.asset.as_deref();

        let pick = Pick {
            filter,
            previous: None,
        };

        // Only having some of it is enough to tell that this is the kind of
        // project that the recipe is for, if an earlier release has the rest.
        let any = chosen
            || !(self.pick(&latest, options, platform).is_ok()
                || github::only_for_windows(&latest, &target, pick));

        let wanted = fits
            .into_iter()
            .filter(|(_, fit)| any || (filter.is_none() && fit.is_close()))
            .collect::<Vec<_>>();

        if wanted.is_empty() {
            return Ok(latest);
        }

        let releases = self.github.releases(repo).await?;

        for release in github::earlier(&releases, &latest) {
            if let Some((recipe, fit)) = wanted
                .iter()
                .find(|(r, _)| matches_release(r, release, &target))
            {
                tracing::info!(
                    "using {} of {repo} by the recipe {}, since {}",
                    release.tag_name,
                    recipe.name,
                    fit.reason()
                );

                return Ok(release.clone());
            }
        }

        Ok(latest)
    }

    /// Compare a release with the recipes which go by the files in it. This is
    /// also whether that is what the user has chosen, so it has to match.
    async fn fits(
        &self,
        release: &github::Release,
        target: &Host,
        recipe: Option<&Choice>,
    ) -> Result<(Vec<(&Recipe, Fit)>, bool)> {
        let recipes = self.recipes().await?;

        let compare = |recipes: Vec<_>| {
            recipes
                .into_iter()
                .filter_map(|recipe: &Recipe| Some((recipe, recipe.in_release(release, target)?)))
                .collect::<Vec<_>>()
        };

        let fits = compare(recipes.considered(recipe)?);

        // One that only goes by what is in an archive leaves it to the others
        // which archive that is, just like it did before it was chosen.
        if fits.is_empty() && matches!(recipe, Some(Choice::Named(..))) {
            return Ok((compare(recipes.considered(None)?), false));
        }

        Ok((fits, recipe.is_some()))
    }

    /// The platform to install something for.
    fn target(&self, platform: Option<Platform>) -> Host {
        match platform {
            Some(platform) => self.host.with(platform),
            None => self.host,
        }
    }

    /// Ask a question, which is `None` if there is no one to ask.
    async fn ask(&self, question: String, task: &Task) -> Result<Option<bool>> {
        task.phase("Waiting");
        let ui = self.ui.clone();
        run_blocking(move || Ok(ui.confirm(&question)?)).await
    }

    /// Ask whether to stow an archive that has no automatically discovered
    /// entrypoints (`[Y/n]`), which is `None` if there is no one to ask.
    async fn ask_to_stow(
        &self,
        file: String,
        package: String,
        task: &Task,
    ) -> Result<Option<bool>> {
        task.phase("Waiting");
        let ui = self.ui.clone();
        run_blocking(move || Ok(ui.confirm_stow(&file, &package)?)).await
    }

    /// Ask whether to install something for Windows. `None` if there is no one
    /// to ask.
    async fn ask_for_windows(&self, what: &str, task: &Task) -> Result<Option<Platform>> {
        task.phase("Waiting");
        let ui = self.ui.clone();
        let what_owned = what.to_owned();
        let host = self.host.to_string();

        match run_blocking(move || Ok(ui.confirm_windows(&what_owned, &host)?)).await? {
            Some(true) => Ok(Some(Platform::WINDOWS)),
            Some(false) => bail!("{what} is only for Windows, which was declined"),
            None => Ok(None),
        }
    }

    /// Ask interactively for any missing package name or version so the user
    /// does not lose interactive progress and have to re-run with `--as`.
    async fn ask_for_identity(
        &self,
        file: &str,
        identity: &mut Identity,
        task: &Task,
    ) -> Result<()> {
        if identity.name.is_none() {
            let mut warning = format!("could not determine a package name for {file}");

            loop {
                task.phase("Waiting");
                let ui = self.ui.clone();
                let warn = warning.clone();
                let Some(entered) =
                    run_blocking(move || Ok(ui.prompt_line(Some(&warn), "Package name")?)).await?
                else {
                    break;
                };

                let entered = entered.trim();
                if entered.is_empty() {
                    break;
                }

                if let Some(clean) = identify::clean_name(entered)
                    .filter(|clean| clean.eq_ignore_ascii_case(entered))
                {
                    identity.name = Some(Found {
                        value: clean,
                        from: "what was entered",
                    });
                    break;
                }

                warning = format!("`{entered}` is not a valid package name");
            }
        }

        if identity.version.is_none() {
            let label = match &identity.name {
                Some(name) => format!("{} ({file})", name.value),
                None => file.to_owned(),
            };
            let mut warning = format!("could not determine a version for {label}");

            loop {
                task.phase("Waiting");
                let ui = self.ui.clone();
                let warn = warning.clone();
                let Some(entered) =
                    run_blocking(move || Ok(ui.prompt_line(Some(&warn), "Version")?)).await?
                else {
                    break;
                };

                let entered = entered.trim();
                if entered.is_empty() {
                    break;
                }

                if identify::clean(entered).as_deref() == Some(entered) {
                    identity.version = Some(Found {
                        value: entered.to_owned(),
                        from: "what was entered",
                    });
                    break;
                }

                warning = format!("`{entered}` is not a valid version");
            }
        }

        Ok(())
    }

    /// Ask which one out of several recipes to use.
    async fn ask_for_recipe(
        &self,
        what: &str,
        matched: &[&Recipe],
        options: &Options,
        task: &Task,
    ) -> Result<Choice> {
        let mut items = matched
            .iter()
            .map(|recipe| format!("{}: {}", recipe.name, recipe.description))
            .collect::<Vec<_>>();

        let list = items
            .iter()
            .map(|item| format!("\n  {}", ui::sanitize(item)))
            .collect::<String>();

        if options.ask {
            task.phase("Waiting");
            items.push(String::from("none of these"));

            let ui = self.ui.clone();
            let question = format!("{what} could be more than one kind of project:");
            let answer = run_blocking(move || Ok(ui.choose(&question, &items)?)).await?;

            if let Some(i) = answer {
                return Ok(match matched.get(i) {
                    Some(recipe) => Choice::Named(recipe.name.clone()),
                    None => Choice::None,
                });
            }
        }

        bail!(
            "several recipes match {what}, install it with --recipe to tell which one to use, or with --recipe none to not use any:{list}"
        );
    }

    /// Interactively pick an asset from `release` using the inline TUI,
    /// returning the selected asset and confirmed update pattern.
    async fn pick_asset_interactive(
        &self,
        repo: &str,
        release: &github::Release,
        current: Option<&str>,
        task: &Task,
    ) -> Result<Option<(github::Asset, String)>> {
        if release.assets.is_empty() {
            bail!("{} of {repo} has no assets to pick from", release.tag_name);
        }

        let items = release
            .assets
            .iter()
            .map(|asset| ui::AssetItem {
                name: asset.name.clone(),
                size: asset.size,
                note: (current == Some(asset.name.as_str())).then_some("current"),
            })
            .collect::<Vec<_>>();

        let title = format!("Select asset for {} of {repo}", release.tag_name);
        let tag = release.tag_name.clone();
        let initial = current.map(str::to_owned);
        let ui = self.ui.clone();

        task.phase("Waiting");
        let picked =
            run_blocking(move || Ok(ui.pick_asset(&title, &tag, &items, initial.as_deref())?))
                .await?;

        let Some(picked) = picked else {
            return Ok(None);
        };

        let found = release
            .asset(&picked.asset)
            .with_context(|| format!("{} of {repo} has no {}", release.tag_name, picked.asset))?
            .clone();

        Ok(Some((found, picked.pattern)))
    }

    /// Guide the user through creating a narrow read-only GitHub token, verify
    /// it against the API, and save it with owner-only permissions.
    pub async fn login(&self, env: &Env, with_token: bool) -> Result<()> {
        let token = if with_token {
            let ui = self.ui.clone();
            let raw = run_blocking(move || Ok(ui.read_token_stdin()?)).await?;
            raw.unwrap_or_default()
        } else {
            self.ui.write_login_guide(github::TOKEN_URL);

            let ui = self.ui.clone();
            let entered = run_blocking(move || Ok(ui.prompt_secret("GitHub token: ")?)).await?;

            let Some(entered) = entered else {
                bail!(
                    "could not read token interactively; pipe one with `stuva login --with-token`"
                );
            };

            entered
        };

        let token = token.trim();
        if token.is_empty() {
            bail!("no token was provided");
        }

        let task = self.ui.task("Verifying", "GitHub token");
        let rate = self.github.rate_limit(Some(token)).await?;

        let path = self.dirs.github_token();
        let (fs, path_clone, token_owned) = (self.fs.clone(), path.clone(), token.to_owned());
        run_blocking(move || github::save_token(&*fs, &path_clone, &token_owned)).await?;

        task.done_with(
            format!(
                "Saved GitHub token ({}/{} requests/hour remaining)",
                rate.remaining, rate.limit
            ),
            vec![ui::Line {
                tone: ui::Tone::Detail,
                origin: None,
                text: format!("stored at {}", path.display()),
            }],
        );

        if let Some((var, _)) = github::env_token(env) {
            tracing::warn!(
                "{var} is currently set in your environment and takes precedence over the saved token"
            );
        }

        Ok(())
    }

    /// Show GitHub authentication status and current API rate limit.
    pub async fn login_status(&self) -> Result<String> {
        let task = self.ui.task("Checking", "GitHub rate limit");
        let rate = self.github.rate_limit(None).await?;
        drop(task);

        let auth = match self.github.token_source() {
            Some(github::TokenSource::Env(var)) => format!("authenticated via {var}"),
            Some(github::TokenSource::File) => {
                format!("authenticated via {}", self.dirs.github_token().display())
            }
            None => String::from("not authenticated (run `stuva login` to raise the rate limit)"),
        };

        Ok(format!(
            "GitHub: {auth}\nRate limit: {}/{} requests/hour remaining\n",
            rate.remaining, rate.limit
        ))
    }

    /// Remove the saved GitHub token file.
    pub async fn logout(&self, env: &Env) -> Result<()> {
        let path = self.dirs.github_token();
        let (fs, path_clone) = (self.fs.clone(), path.clone());
        let removed = run_blocking(move || github::remove_token(&*fs, &path_clone)).await?;

        if removed {
            self.ui.done_with("Removed saved GitHub token", Vec::new());
        } else {
            tracing::info!("no saved GitHub token at {}", path.display());
        }

        if let Some((var, _)) = github::env_token(env) {
            tracing::info!("{var} is still set in your environment");
        }

        Ok(())
    }

    /// Configure or interactively pick the update asset pattern for an
    /// installed package.
    pub async fn set_asset(
        &self,
        package: &str,
        pattern: Option<String>,
        reset: bool,
    ) -> Result<()> {
        let installs = self.db.installs_of(package).await?;

        let Some(install) = installs.iter().find(|i| i.active).or(installs.first()) else {
            bail!("{package} is not installed");
        };

        let Some(repo) = install.repo.as_deref() else {
            bail!("{package} was not installed from GitHub");
        };

        let policy = self.db.policy(package).await?;

        if reset {
            if policy.asset.is_none() {
                tracing::info!("{package} has no saved asset pattern");
                return Ok(());
            }

            self.db.set_asset_pattern(package.to_owned(), None).await?;

            self.ui
                .done_with(format!("Forgot asset pattern for {package}"), Vec::new());
            return Ok(());
        }

        let task = self.ui.task("Resolving", package);

        let release = match self.github.latest(repo).await {
            Ok(release) => release,
            Err(err) => match install.tag.as_deref() {
                Some(tag) => self.github.tagged(repo, tag).await.map_err(|_| err)?,
                None => return Err(err),
            },
        };

        let (chosen_pattern, picked_asset) = if let Some(pattern) = pattern {
            let trimmed = pattern.trim().to_owned();
            if trimmed.is_empty() {
                bail!("asset pattern cannot be empty");
            }

            let matched = github::matching_assets(&release, &trimmed)?;

            if matched.is_empty() {
                tracing::warn!(
                    "{package}: {trimmed:?} matches no assets in {} of {repo}",
                    release.tag_name
                );
            } else if matched.len() > 1 {
                tracing::warn!(
                    "{package}: {trimmed:?} matches {} assets in {} of {repo}",
                    matched.len(),
                    release.tag_name
                );
            }

            let single = match matched.as_slice() {
                [one] => Some(one.name.clone()),
                _ => None,
            };

            (trimmed, single)
        } else {
            if !self.ui.is_interactive() {
                bail!(
                    "picking an asset interactively requires a terminal; pass a pattern directly with `stuva pick {package} <pattern>`"
                );
            }

            let Some((asset, pattern)) = self
                .pick_asset_interactive(repo, &release, install.asset.as_deref(), &task)
                .await?
            else {
                return Ok(());
            };

            (pattern, Some(asset.name))
        };

        self.db
            .set_asset_pattern(package.to_owned(), Some(chosen_pattern.clone()))
            .await?;

        let mut details = Vec::new();
        if let Some(asset_name) = &picked_asset {
            details.push(ui::Line {
                tone: ui::Tone::Detail,
                origin: None,
                text: format!("matches {asset_name} in {}", release.tag_name),
            });
        }

        task.done_with(
            format!("Saved asset pattern {chosen_pattern:?} for {package}"),
            details,
        );

        if let Some(asset_name) = picked_asset
            && install.asset.as_deref() != Some(asset_name.as_str())
        {
            tracing::info!(
                "{package}: run `stuva install {repo} --force` to install {asset_name} now"
            );
        }

        Ok(())
    }

    /// Interactively pick a release from `releases` using the inline TUI,
    /// returning the selected release and confirmed tag pattern.
    async fn pick_release_interactive(
        &self,
        repo: &str,
        releases: &[github::Release],
        latest_tag: Option<&str>,
        current: Option<&str>,
        include_prereleases: bool,
        task: &Task,
    ) -> Result<Option<(github::Release, String)>> {
        let mut candidates = releases
            .iter()
            .filter(|r| !r.draft)
            .filter(|r| include_prereleases || !r.prerelease)
            .collect::<Vec<_>>();

        // If filtering out prereleases leaves nothing, show prereleases anyway.
        if candidates.is_empty() {
            candidates = releases.iter().filter(|r| !r.draft).collect();
        }

        if candidates.is_empty() {
            bail!("{repo} has no releases to pick from");
        }

        let items = candidates
            .iter()
            .map(|r| {
                let note = if current == Some(r.tag_name.as_str()) {
                    Some("current")
                } else if latest_tag == Some(r.tag_name.as_str()) {
                    Some("latest")
                } else if r.prerelease {
                    Some("pre")
                } else {
                    None
                };

                ui::ReleaseItem {
                    tag: r.tag_name.clone(),
                    assets: r.assets.len(),
                    note,
                }
            })
            .collect::<Vec<_>>();

        let title = format!("Select release for {repo}");
        let initial = current.or(latest_tag).map(str::to_owned);
        let ui = self.ui.clone();

        task.phase("Waiting");
        let picked =
            run_blocking(move || Ok(ui.pick_release(&title, &items, initial.as_deref())?)).await?;

        let Some(picked) = picked else {
            return Ok(None);
        };

        let found = releases
            .iter()
            .find(|r| r.tag_name == picked.tag)
            .with_context(|| format!("{repo} has no release tagged {}", picked.tag))?
            .clone();

        Ok(Some((found, picked.pattern)))
    }

    /// Configure or interactively pick the update release tag pattern for an
    /// installed package.
    pub async fn set_release(
        &self,
        package: &str,
        pattern: Option<String>,
        prereleases: bool,
        reset: bool,
    ) -> Result<()> {
        let installs = self.db.installs_of(package).await?;

        let Some(install) = installs.iter().find(|i| i.active).or(installs.first()) else {
            bail!("{package} is not installed");
        };

        let Some(repo) = install.repo.as_deref() else {
            bail!("{package} was not installed from GitHub");
        };

        let policy = self.db.policy(package).await?;

        if reset {
            if policy.release.is_none() {
                tracing::info!("{package} has no saved release pattern");
                return Ok(());
            }

            self.db
                .set_release_pattern(package.to_owned(), None)
                .await?;
            self.ui
                .done_with(format!("Forgot release pattern for {package}"), Vec::new());
            return Ok(());
        }

        let task = self.ui.task("Resolving", package);
        let releases = self.github.releases(repo).await?;

        let (chosen_pattern, matched_tag) = if let Some(pattern) = pattern {
            let trimmed = pattern.trim().to_owned();
            if trimmed.is_empty() {
                bail!("release pattern cannot be empty");
            }

            let matched = github::matching_releases(&releases, &trimmed, prereleases)?;

            if matched.is_empty() {
                tracing::warn!("{package}: {trimmed:?} matches no releases of {repo}");
            }

            let newest = github::pick_release(&releases, repo, &trimmed, prereleases)
                .ok()
                .map(|r| r.tag_name.clone());

            (trimmed, newest)
        } else {
            if !self.ui.is_interactive() {
                bail!(
                    "picking a release interactively requires a terminal; pass a pattern directly with `stuva release {package} <pattern>`"
                );
            }

            let latest_tag = self.github.latest(repo).await.ok().map(|r| r.tag_name);

            let Some((release, pattern)) = self
                .pick_release_interactive(
                    repo,
                    &releases,
                    latest_tag.as_deref(),
                    install.tag.as_deref(),
                    prereleases,
                    &task,
                )
                .await?
            else {
                return Ok(());
            };

            (pattern, Some(release.tag_name))
        };

        self.db
            .set_release_pattern(package.to_owned(), Some(chosen_pattern.clone()))
            .await?;

        let mut details = Vec::new();
        if let Some(tag) = &matched_tag {
            details.push(ui::Line {
                tone: ui::Tone::Detail,
                origin: None,
                text: format!("newest matching release: {tag}"),
            });
        }

        task.done_with(
            format!("Saved release pattern {chosen_pattern:?} for {package}"),
            details,
        );

        Ok(())
    }

    /// Determine which file of a release to get.
    #[expect(clippy::too_many_arguments)]
    async fn resolve_release(
        &self,
        repo: String,
        release: github::Release,
        options: &Options,
        platform: Option<Platform>,
        mut recipe: Option<Choice>,
        explicit_asset: bool,
        saved_asset: Option<String>,
        release_pattern: Option<String>,
        task: &Task,
    ) -> Result<Resolved> {
        if options.pick {
            if !self.ui.is_interactive() {
                bail!("--pick requires an interactive terminal");
            }

            let current = options.previous.as_ref().and_then(|i| i.asset.as_deref());
            let Some((asset, pattern)) = self
                .pick_asset_interactive(&repo, &release, current, task)
                .await?
            else {
                bail!("asset selection cancelled");
            };

            return Ok(Resolved {
                location: locate(&asset)?,
                repo: Some(repo),
                tag: Some(release.tag_name.clone()),
                asset: Some(asset.name),
                asset_pattern: Some(pattern),
                release_pattern,
                platform,
                release: Some(release),
                recipe,
                by_recipe: false,
            });
        }

        let what = format!("{} of {repo}", release.tag_name);
        let mut picks = Vec::new();

        let (fits, chosen) = self
            .fits(&release, &self.target(platform), recipe.as_ref())
            .await?;

        for (found, fit) in fits {
            if fit.is_match() {
                let asset = self.pick_by_recipe(found, &release, options, platform);
                picks.push((found, asset));
            } else if chosen {
                return Err(mismatch(found, &what, &fit));
            }
        }

        let mut names = picks
            .iter()
            .map(|(_, asset)| asset.as_ref().ok().map(|asset| asset.name.as_str()));

        // What is in the archive can tell which one it is only if they agree on
        // which archive that is.
        let first = names.next().flatten();
        let agree = names.all(|name| name.is_some() && name == first);

        if recipe.is_some() && !chosen {
            if !agree || first.is_none() {
                picks.clear();
            }
        } else if !agree {
            let matched = picks.iter().map(|(recipe, _)| *recipe).collect::<Vec<_>>();
            let choice = self.ask_for_recipe(&what, &matched, options, task).await?;
            picks.retain(|(recipe, _)| recipe.name == choice.as_str());
            recipe = Some(choice);
        }

        let (asset, platform, by_recipe, picked_pattern) = match picks.into_iter().next() {
            Some((recipe, asset)) => {
                let context = || format!("picking a file by the recipe {}", recipe.name);
                (asset.with_context(context)?, platform, true, None)
            }
            None => {
                let (asset, platform, picked_pattern) = self
                    .pick_or_ask(&repo, &release, options, platform, task)
                    .await?;
                (asset, platform, false, picked_pattern)
            }
        };

        let asset_pattern = if let Some(pattern) = picked_pattern {
            Some(pattern)
        } else if explicit_asset {
            options
                .asset
                .as_deref()
                .and_then(|filter| github::policy_pattern(filter, &asset, &release))
        } else {
            saved_asset
        };

        Ok(Resolved {
            location: locate(&asset)?,
            repo: Some(repo),
            tag: Some(release.tag_name.clone()),
            asset: Some(asset.name),
            asset_pattern,
            release_pattern,
            platform,
            release: Some(release),
            recipe,
            by_recipe,
        })
    }

    /// Pick a file from a release without any recipe, after asking about it if
    /// there only is something for Windows, or falling back to the interactive
    /// picker when automatic picking cannot choose one.
    async fn pick_or_ask(
        &self,
        repo: &str,
        release: &github::Release,
        options: &Options,
        mut platform: Option<Platform>,
        task: &Task,
    ) -> Result<(github::Asset, Option<Platform>, Option<String>)> {
        let pick = Pick {
            filter: options.asset.as_deref(),
            previous: None,
        };

        let windows_only = github::only_for_windows(release, &self.host, pick);

        if platform.is_none() && options.ask && windows_only {
            let what = format!("{} of {repo}", release.tag_name);
            platform = self.ask_for_windows(&what, task).await?;
        }

        match self.pick(release, options, platform) {
            Ok(asset) => Ok((asset.clone(), platform, None)),
            Err(_)
                if options.ask
                    && self.ui.is_interactive()
                    && options.asset.is_none()
                    && !release.assets.is_empty() =>
            {
                let current = options.previous.as_ref().and_then(|i| i.asset.as_deref());
                match self
                    .pick_asset_interactive(repo, release, current, task)
                    .await?
                {
                    Some((asset, pattern)) => Ok((asset, platform, Some(pattern))),
                    None => bail!("asset selection cancelled"),
                }
            }
            Err(err) => Err(err),
        }
    }

    fn pick<'a>(
        &self,
        release: &'a github::Release,
        options: &Options,
        platform: Option<Platform>,
    ) -> Result<&'a github::Asset> {
        github::pick(release, &self.target(platform), options.pick())
    }

    /// Pick the file that a recipe is about, unless the user wants another one.
    fn pick_by_recipe(
        &self,
        recipe: &Recipe,
        release: &github::Release,
        options: &Options,
        platform: Option<Platform>,
    ) -> Result<github::Asset> {
        let files = recipe.files(release).map(|mut files| {
            if let Some(filter) = &options.asset {
                files
                    .assets
                    .retain(|asset| github::matches_filter(&asset.name, filter).unwrap_or(false));
            }

            if options.pick().only_archives() {
                files.assets.retain(|asset| !asset.is_package());
            }

            files
        });

        let asset = match &files {
            Some(files) if !files.assets.is_empty() => match files.assets.as_slice() {
                [asset] => asset,
                // What it is for is dealt with once it is known what is in it.
                _ => self.pick(files, options, platform).or_else(|e| {
                    let windows = platform.or(Some(Platform::WINDOWS));
                    self.pick(files, options, windows).map_err(|_| e)
                })?,
            },
            _ => self.pick(release, options, platform)?,
        };

        Ok(asset.clone())
    }

    /// Get an archive, and read what is in it.
    async fn open(&self, resolved: &Resolved, options: &Options, task: &Task) -> Result<Opened> {
        let cached = match &resolved.location {
            Location::Url(url, sha256) => self.cache.fetch(url, *sha256, task).await?,
            Location::File(path) => self.cache.import(path, task).await?,
        };

        self.used.lock().await.push(cached.row.url.clone());

        task.subject(&cached.row.name);
        task.phase("Inspecting");

        let (fs, path) = (self.fs.clone(), cached.path.clone());

        let (archive, bundle) = run_blocking(move || {
            let archive = Archive::detect(&*fs, &path)?;

            let bundle = match archive {
                Archive::MsixBundle => Selection::from(archive).metadata(&*fs, &path)?,
                _ => None,
            };

            Ok((archive, bundle))
        })
        .await?;

        let mut segments = Vec::new();

        // The name of the archive itself is dealt with separately.
        for url in [&cached.row.final_url, &cached.row.url] {
            if let Ok(url) = Url::parse(url)
                && url.scheme() != "file"
            {
                let mut parts = source::segments(&url);
                parts.pop();
                segments.extend(parts);
            }
        }

        let given = options
            .previous
            .as_ref()
            .map(|i| i.name.as_str())
            .or(options.name.as_deref());

        let evidence = Evidence {
            given: (given, options.version.as_deref()),
            file: resolved.asset.as_deref().unwrap_or(&cached.row.name),
            root: None,
            repo: resolved.repo.as_deref(),
            tag: resolved.tag.as_deref(),
            segments: &segments,
            package: None,
        };

        let mut platform = resolved.platform;

        // What to read in a bundle depends on what has been decided about the
        // package, which all that is in it has the name of.
        if platform.is_none() && bundle.is_some() {
            let identity = Identity::determine(&Evidence {
                package: bundle.as_ref(),
                ..evidence.clone()
            });

            platform = self.policy_before(&identity, resolved).await?.platform;
        }

        let host = self.target(platform);
        let (fs, path) = (self.fs.clone(), cached.path.clone());

        let (selection, tree, package) = counted(task, move |progress| {
            let selection = archive.select(&*fs, &path, &host)?;
            let tree = Tree::scan(&*fs, selection, &path, progress)?;
            let package = selection.metadata(&*fs, &path)?;
            Ok((selection, tree, package))
        })
        .await?;

        let mut identity = Identity::determine(&Evidence {
            root: tree.root.iter().next(),
            package: package.as_ref(),
            ..evidence
        });

        if options.ask && tree.rejected.is_empty() {
            let file = resolved.asset.as_deref().unwrap_or(&cached.row.name);
            self.ask_for_identity(file, &mut identity, task).await?;
        }

        let before = self.policy_before(&identity, resolved).await?;

        Ok(Opened {
            cached,
            selection,
            tree,
            identity,
            before,
        })
    }

    /// What has been decided about a package that is being installed. What was
    /// decided about something else by the same name is of no concern.
    async fn policy_before(&self, identity: &Identity, resolved: &Resolved) -> Result<Policy> {
        let Some(name) = &identity.name else {
            return Ok(Policy::default());
        };

        let installs = self.db.installs_of(&name.value).await?;

        if installs.iter().any(|i| i.repo == resolved.repo) {
            self.db.policy(&name.value).await
        } else {
            Ok(Policy::default())
        }
    }

    /// Find the recipe for an archive, if there is one. This might turn out to
    /// be for another archive than what was resolved to begin with.
    async fn detect(
        &self,
        resolved: &mut Resolved,
        options: &Options,
        task: &Task,
    ) -> Result<(Opened, Option<&Recipe>, report::Recipes)> {
        let recipes = self.recipes().await?;

        loop {
            let opened = self.open(resolved, options, task).await?;

            if resolved.recipe.is_none() {
                resolved.recipe.clone_from(&opened.before.recipe);
            }

            let Opened {
                cached,
                tree,
                identity,
                ..
            } = &opened;

            let file = resolved.asset.as_deref().unwrap_or(&cached.row.name);

            let host = self.target(resolved.platform.or(opened.before.platform));

            let subject = Subject {
                host: &host,
                release: resolved.release.as_ref(),
                file,
                tree,
            };

            let mut matched = Vec::new();
            let mut close = Vec::new();

            for recipe in recipes.iter() {
                let fit = recipe.fit(&subject);

                if fit.is_match() {
                    matched.push(recipe);
                } else if fit.is_close() {
                    close.push((recipe.name.clone(), fit.reason()));
                }
            }

            // What it would expose does not matter if it is only stowed.
            let stow = options.stow.unwrap_or(opened.before.stow);

            if matched.len() > 1
                && resolved.recipe.is_none()
                && !stow
                && is_complete(identity, tree)
            {
                let choice = self.ask_for_recipe(file, &matched, options, task).await?;
                resolved.recipe = Some(choice);
            }

            let chosen = match &resolved.recipe {
                Some(Choice::Named(name)) => {
                    let recipe = recipes.get(name)?;
                    Some((recipe, recipe.fit(&subject)))
                }
                _ => None,
            };

            // The file was picked by what the release looks like, so if that
            // turns out to be wrong there might be another one to use.
            let again = match (&resolved.recipe, &chosen) {
                _ if !resolved.by_recipe => false,
                (_, Some((recipe, fit))) => !fit.is_match() && !recipe.has_release(),
                (Some(..), None) => true,
                (None, None) => matched.is_empty(),
            };

            if again && let (Some(repo), Some(release)) = (&resolved.repo, &resolved.release) {
                let picked = self
                    .pick_or_ask(repo, release, options, resolved.platform, task)
                    .await;

                let (asset, platform, picked_pattern) = picked.with_context(|| {
                    let reasons = close
                        .iter()
                        .map(|(name, reason)| format!("\n  {name}: {reason}"))
                        .collect::<String>();

                    format!("no recipe is used for {file}{reasons}\nand without one")
                })?;

                resolved.platform = platform;
                resolved.by_recipe = false;
                if let Some(pattern) = picked_pattern {
                    resolved.asset_pattern = Some(pattern);
                }

                if resolved.asset.as_ref() != Some(&asset.name) {
                    resolved.location = locate(&asset)?;
                    resolved.asset = Some(asset.name);
                    continue;
                }
            }

            let used = match (&resolved.recipe, chosen, matched.as_slice()) {
                (_, Some((recipe, fit)), _) if !fit.is_match() => {
                    return Err(mismatch(recipe, file, &fit));
                }
                (_, Some((recipe, _)), _) => Some(recipe),
                (None, None, [recipe]) => Some(*recipe),
                _ => None,
            };

            let report = report::Recipes {
                used: used.map(|recipe| (recipe.name.clone(), recipe.description.clone())),
                keep: used.map(|recipe| recipe.keep.clone()).unwrap_or_default(),
                matched: matched.iter().map(|recipe| recipe.name.clone()).collect(),
                close,
            };

            return Ok((opened, used, report));
        }
    }

    async fn inspect_resolved(
        &self,
        mut resolved: Resolved,
        options: &Options,
        task: &Task,
    ) -> Result<Inspected> {
        let (opened, recipe, recipes) = self.detect(&mut resolved, options, task).await?;

        let Opened {
            cached,
            selection,
            tree,
            identity,
            before,
        } = opened;

        resolved.platform = resolved.platform.or(before.platform);

        let context = |target| strategy::Context {
            tree: &tree,
            host: target,
            name: identity
                .name
                .as_ref()
                .map(|name| name.value.as_str())
                .unwrap_or_default(),
            recipe,
            package: identity.package(),
        };

        let mut stow = options.stow.unwrap_or(before.stow);
        let asks = options.ask && !stow && is_complete(&identity, &tree);

        let entrypoints = match &identity.name {
            Some(name) => self.db.entrypoints(&name.value).await?,
            None => Entrypoints::default(),
        };

        let classified = entrypoints.classified.resolve(tree.files());

        let host = self.target(resolved.platform);
        let windows = self.host.with(Platform::WINDOWS);

        let mut target = &host;
        let mut outcome = strategy::decide(&context(target));

        // Releases have been dealt with by the names of what is in them, but
        // what is in anything else is not known until now. Scripts of its own
        // are there to be used instead of running it directly.
        if asks
            && resolved.platform.is_none()
            && matches!(outcome, Outcome::Rejected(..))
            && (recipe.is_some_and(Recipe::has_programs)
                || context(target).own_scripts().is_empty())
        {
            let other = strategy::decide(&context(&windows));

            if matches!(other, Outcome::Planned(..)) {
                resolved.platform = self.ask_for_windows(&cached.row.name, task).await?;

                if resolved.platform.is_some() {
                    (target, outcome) = (&windows, other);
                }
            }
        }

        if asks && options.stow.is_none() && matches!(outcome, Outcome::Rejected(..)) {
            let package = identity
                .name
                .as_ref()
                .map_or(cached.row.name.as_str(), |name| name.value.as_str())
                .to_owned();

            if self
                .ask_to_stow(cached.row.name.clone(), package, task)
                .await?
                == Some(true)
            {
                stow = true;
            }
        }

        let mut desktop = options.desktop.or(before.desktop);

        if let Outcome::Planned(_, plan) = &mut outcome {
            let graphical = context(target).graphical(plan);

            let names = graphical
                .iter()
                .filter(|link| entrypoints.follows_package(link))
                .filter(|link| !classified.is_replaced(&link.source))
                .map(|link| link.dest.to_string())
                .collect::<Vec<_>>();

            if !names.is_empty() {
                let names = summarize(&names);

                if asks && desktop.is_none() {
                    let question = format!("Add {names} to the menu of applications?");
                    desktop = self.ask(question, task).await?;
                }

                if desktop.is_none() {
                    plan.notes.push(format!(
                        "use --desktop to add {names} to the menu of applications"
                    ));
                }
            }

            // This is what there would be if nothing was decided about any of
            // them, which it is possible to go back to.
            if desktop == Some(true) {
                graphical.iter().for_each(|link| plan.launch(link));
            }
        }

        let policy = Policy {
            platform: resolved.platform,
            desktop,
            recipe: resolved.recipe.clone(),
            asset: resolved.asset_pattern.clone().or(before.asset.clone()),
            release: resolved.release_pattern.clone().or(before.release.clone()),
            stow,
            current: options.current.unwrap_or(before.current),
        };

        let planned = match &outcome {
            Outcome::Planned(_, plan) => plan.links.as_slice(),
            Outcome::Rejected(..) => &[],
        };

        let wine_prefix = recipe.is_some_and(|recipe| recipe.wine_prefix);
        let keep = recipe.map(|recipe| recipe.keep.clone()).unwrap_or_default();

        let coming = match &identity.name {
            Some(name) => {
                let version = identity.version.as_ref().map(|v| v.value.as_str());

                let wanted = options
                    .entries
                    .iter()
                    .filter_map(|wanted| confine(RelativePath::new(""), &wanted.path));

                let paths = entrypoints
                    .paths(planned)
                    .map(RelativePath::to_owned)
                    .chain(classified.files.keys().cloned())
                    .chain(wanted)
                    .collect();

                self.coming_to_new(&name.value, version, &keep, paths)
                    .await?
            }
            None => Coming::default(),
        };

        let exposure = entrypoints.expose(
            &entry::Target {
                name: identity.name.as_ref().map_or("", |name| &name.value),
                host: &self.host,
                policy: &policy,
                planned,
                resolved: &classified,
                wine_prefix,
            },
            &|path| coming.look(path, |path| Ok(File::in_tree(&tree, path))),
        )?;

        let inspection = Inspection {
            file: cached.row.name.clone(),
            target: *target,
            tree,
            identity,
            recipes,
            outcome,
            stow,
            exposure,
            classes: None,
        };

        Ok(Inspected {
            cached,
            resolved,
            selection,
            inspection,
            policies: (before, policy),
            wine_prefix,
            keep,
            coming,
        })
    }

    /// What is different in an install, and what has been decided about it. Not
    /// everything is read if it does not have to be `thorough`.
    async fn differences(
        &self,
        install: &Install,
        rules: Rules,
        thorough: bool,
        task: Option<&Task>,
    ) -> Result<(Vec<FileRow>, Vec<Difference>)> {
        let find = self.find_differences(install, rules, thorough).await?;

        match task {
            Some(task) => counted(task, find).await,
            None => run_blocking(move || find(&|_| {})).await,
        }
    }

    /// Look at what is in the install that is in use, before switching away
    /// from it. `keep` is what the recipe of the one that is switched to keeps.
    async fn leaving(&self, install: Install, keep: &[String]) -> Result<Leaving> {
        let mut rules = self.db.rules(&install.name).await?;
        rules.recipe.extend_from_slice(keep);
        self.leaving_by(install, rules).await
    }

    async fn leaving_by(&self, install: Install, rules: Rules) -> Result<Leaving> {
        let context = || {
            format!(
                "looking for changes to {} {}",
                install.name, install.version
            )
        };

        let (files, differences) = match self
            .differences(&install, rules.clone(), false, None)
            .await
            .with_context(context)
        {
            Ok(found) => found,
            // There only is something to warn about.
            Err(e) if !rules.keeps() => {
                tracing::warn!("{e:#}");
                (Vec::new(), Vec::new())
            }
            Err(e) => return Err(e),
        };

        Ok(Leaving {
            install,
            files,
            rules,
            differences,
        })
    }

    /// Carry over what is kept in an install to where another one is.
    async fn carry(
        &self,
        leaving: Leaving,
        dir: &Path,
        files: &[FileRow],
        conflict: Conflict,
    ) -> Result<(Leaving, Carried)> {
        let from = self
            .dirs
            .install(&leaving.install.name, &leaving.install.version);

        let (fs, dir, files) = (self.fs.clone(), dir.to_owned(), files.to_vec());

        run_blocking(move || {
            let paths = leaving
                .differences
                .iter()
                .filter(|difference| difference.is_kept())
                .map(|difference| difference.path.as_str())
                .collect::<Vec<_>>();

            let from = Dir {
                dir: &from,
                rows: &leaving.files,
            };

            let to = Dir {
                dir: &dir,
                rows: &files,
            };

            let mut carried = kept::carry(&*fs, &paths, from, to, conflict)?;

            if conflict == Conflict::Replace
                && let Err(e) = kept::fill(&*fs, &leaving.rules, from, to, &mut carried)
            {
                undo(&*fs, carried);
                return Err(e);
            }

            Ok((leaving, carried))
        })
        .await
    }

    /// Carry over what is kept to an install that has been unpacked to `dir`,
    /// but which is not in place yet.
    async fn carry_to_new(
        &self,
        name: &str,
        version: &str,
        dir: &Path,
        files: &[FileRow],
        keep: &[String],
    ) -> Result<Vec<(Leaving, Carried)>> {
        let mut out = Vec::new();
        let mut installs = self.db.installs_of(name).await?;
        installs.retain(|i| i.active || i.version == version);
        // What is in use comes first, since that is what stays in place.
        installs.sort_by_key(|i| Reverse(i.active));

        for install in installs {
            let conflict = if install.active {
                Conflict::Replace
            } else {
                Conflict::Beside
            };

            let leaving = self.leaving(install, keep).await?;
            out.push(self.carry(leaving, dir, files, conflict).await?);
        }

        Ok(out)
    }

    /// Carry over what is kept to an install which already is in place, unless
    /// that is the one in use.
    async fn carry_to_installed(
        &self,
        name: &str,
        version: &str,
        keep: &[String],
    ) -> Result<Option<(Leaving, Carried)>> {
        let mut active = None;
        let mut target = None;

        for install in self.db.installs_of(name).await? {
            if install.version == version {
                target = Some(install);
            } else if install.active {
                active = Some(install);
            }
        }

        let (Some(active), Some(target)) = (active, target) else {
            return Ok(None);
        };

        let files = self.db.files(target.id).await?;
        let dir = self.dirs.install(name, version);
        let leaving = self.leaving(active, keep).await?;

        self.carry(leaving, &dir, &files, Conflict::Replace)
            .await
            .map(Some)
    }

    /// What [`Self::carry_to_new`] is going to carry over out of `paths`. The
    /// version is not known for everything that is looked at.
    async fn coming_to_new(
        &self,
        name: &str,
        version: Option<&str>,
        keep: &[String],
        paths: Vec<RelativePathBuf>,
    ) -> Result<Coming> {
        let mut coming = Coming::default();
        let paths = self.kept_paths(name, keep, paths).await?;

        if paths.is_empty() {
            return Ok(coming);
        }

        let mut installs = self.db.installs_of(name).await?;
        installs.retain(|i| i.active || Some(i.version.as_str()) == version);
        installs.sort_by_key(|i| Reverse(i.active));

        for install in installs {
            let leaving = self.leaving(install, keep).await?;
            coming = self.coming(coming, leaving, &paths, None).await?;
        }

        Ok(coming)
    }

    /// What [`Self::carry_to_installed`] is going to carry over out of `paths`.
    async fn coming_to_installed(
        &self,
        install: &Install,
        paths: Vec<RelativePathBuf>,
    ) -> Result<Coming> {
        let coming = Coming::default();

        if install.active {
            return Ok(coming);
        }

        let paths = self.kept_paths(&install.name, &[], paths).await?;

        if paths.is_empty() {
            return Ok(coming);
        }

        let installs = self.db.installs_of(&install.name).await?;

        let Some(active) = installs.into_iter().find(|i| i.active) else {
            return Ok(coming);
        };

        let leaving = self.leaving(active, &[]).await?;
        self.coming(coming, leaving, &paths, Some(install)).await
    }

    /// Those of `paths` that are kept if they are added or changed.
    async fn kept_paths(
        &self,
        name: &str,
        keep: &[String],
        mut paths: Vec<RelativePathBuf>,
    ) -> Result<Vec<RelativePathBuf>> {
        let mut rules = self.db.rules(name).await?;
        rules.recipe.extend_from_slice(keep);
        paths.retain(|path| rules.decide(path.as_str()) == Some(Decision::Keep));
        Ok(paths)
    }

    async fn coming(
        &self,
        mut coming: Coming,
        leaving: Leaving,
        paths: &[RelativePathBuf],
        to: Option<&Install>,
    ) -> Result<Coming> {
        // This is before what was saved has been put back, see `replacing`.
        let from = self.live(&leaving.install).await?;

        let to = match to {
            Some(to) => Some((self.unpacked(to).await?, self.db.files(to.id).await?)),
            None => None,
        };

        let (fs, paths) = (self.fs.clone(), paths.to_vec());

        run_blocking(move || {
            let kept = leaving
                .differences
                .iter()
                .filter(|difference| difference.is_kept())
                .map(|difference| difference.path.as_str())
                .collect();

            coming.carried(&*fs, &from, &kept, &paths)?;

            if let Some((dir, files)) = &to {
                let from = Dir {
                    dir: &from,
                    rows: &leaving.files,
                };

                let to = Dir { dir, rows: files };
                coming.filled(&*fs, &leaving.rules, from, to, &paths)?;
            }

            Ok(coming)
        })
        .await
    }

    /// Undo having carried something over, since what that was for failed.
    async fn uncarry(&self, carried: Option<(Leaving, Carried)>) {
        if let Some((_, carried)) = carried {
            let fs = self.fs.clone();

            let result = run_blocking(move || {
                undo(&*fs, carried);
                Ok(())
            });

            if let Err(e) = result.await {
                tracing::warn!("{e:#}");
            }
        }
    }

    /// Finish moving along what is kept, and tell what is left behind. The
    /// switch has been made by now, so nothing in here makes it fail.
    async fn left(&self, leaving: Leaving, carried: Carried, version: &str) {
        let Leaving {
            install,
            files,
            differences,
            ..
        } = leaving;

        let name = &install.name;
        let before = &install.version;

        for note in &carried.notes {
            tracing::warn!("{name}: {note}");
        }

        // It was replaced, so there is nothing left of it.
        if before == version {
            return;
        }

        let moved = kept::group(carried.paths(), &files);

        if !moved.is_empty() {
            tracing::info!("{name}: kept {} from {before}", list(&moved));
        }

        // It might have been unpacked somewhere else back then.
        let carried = carried.moved_to(self.dirs.install(name, version));
        let fs = self.fs.clone();

        match run_blocking(move || Ok(carried.finish(&*fs))).await {
            Ok(errors) => {
                for e in errors {
                    tracing::warn!("{name}: {e:#}");
                }
            }
            Err(e) => tracing::warn!("{name}: {e:#}"),
        }

        let undecided = differences
            .iter()
            .filter(|difference| difference.is_undecided())
            .map(|difference| difference.path.as_str());

        let groups = kept::group(undecided, &files);

        if groups.is_empty() {
            return;
        }

        let shown = groups.get(..SHOWN).unwrap_or(&groups);
        let described = shown.iter().map(Group::describe).collect::<Vec<_>>();

        let more = match groups.len().checked_sub(SHOWN) {
            Some(more @ 1..) => format!(" and {more} more, see `stuva files list {name}`"),
            _ => String::new(),
        };

        tracing::warn!(
            "{name}: these were added or changed in {before}, and are not in {version}: {}{more}",
            described.join(", ")
        );

        let arguments = kept::arguments(shown);

        tracing::info!(
            "{name}: use `stuva files keep {name}{arguments}` to bring them along, or `stuva files ignore {name}{arguments}` if they do not matter"
        );
    }

    /// Decide about what is added or changed in a package. What is kept is
    /// brought along to the install in use, if it is in another one.
    pub async fn decide(
        &self,
        spec: &str,
        paths: &[String],
        decision: Option<Decision>,
    ) -> Result<()> {
        let _guard = self.commit.lock().await;

        let installs = self.package(spec).await?;

        let Some(name) = installs.first().map(|i| i.name.clone()) else {
            bail!("{spec} is not installed");
        };

        let mut rules = self.db.rules(&name).await?;
        let rules_before = rules.clone();
        let mut decided = Vec::new();

        for text in paths {
            let path = inside(&name, text)?;

            let other = |rule: &String| *rule != path;
            let before = rules.keep.len().saturating_add(rules.ignore.len());
            rules.keep.retain(other);
            rules.ignore.retain(other);
            let after = rules.keep.len().saturating_add(rules.ignore.len());

            match decision {
                Some(Decision::Keep) => rules.keep.push(path.clone()),
                Some(Decision::Ignore) => rules.ignore.push(path.clone()),
                None if before != after => {}
                None if rules.recipe.contains(&path) => bail!(
                    "{path} is kept by the recipe of {name}, use `stuva files ignore` to not keep it"
                ),
                None => bail!(
                    "{path} is neither kept nor ignored in {name}, see `stuva info {name}` for what is"
                ),
            }

            decided.push(path);
        }

        let mut edits = Edits {
            settings: edit::decisions(&decided, &rules_before, &rules),
            ..Edits::default()
        };

        let task = self.ui.task("Looking", name.as_str());
        let is_kept = decision == Some(Decision::Keep);

        // Find out if it can be moved along before anything is decided.
        if is_kept {
            let trial = self.trial(&self.stage_changes());
            unheard(trial.bring_along(installs.clone(), &rules)).await?;
        }

        self.db.decide(name.clone(), rules.clone()).await?;

        let what = decided.join(", ");

        let done = match decision {
            Some(Decision::Keep) => format!("Keeping {what} in {name}"),
            Some(Decision::Ignore) => format!("Ignoring {what} in {name}"),
            None => format!("Forgot about {what} in {name}"),
        };

        // What is exposed can be made from what is moved along, or from what has
        // been changed in place.
        let result = async {
            if is_kept {
                let active = installs.iter().find(|install| install.active).cloned();
                self.bring_along(installs, &rules).await?;

                if let Some(active) = active {
                    edits.files = self.refresh(&active).await;
                }
            }

            anyhow::Ok(())
        }
        .await;

        task.done_with(done, edits.describe());
        result
    }

    /// Expose the install in use again if that would not be the same as it is.
    /// Returns which files are different. This is for after something else has
    /// been done, so it does not fail if this does.
    async fn refresh(&self, install: &Install) -> Vec<FileEdit> {
        let name = &install.name;

        let result = async {
            let entrypoints = self.db.entrypoints(name).await?;
            let exposure = self.exposure(install, entrypoints).await?;
            let dir = self.live(install).await?;
            // What an earlier version of stuva has exposed is not different for
            // being somewhere else.
            let exposes = self.exposes(install).await?;
            let files = self.db.files(install.id).await?;

            let ready = self
                .prepare(
                    name,
                    &dir,
                    &exposes,
                    &files,
                    exposure.links.clone(),
                    exposure.names.clone(),
                )
                .await?;

            let before = self.placed(name).await?;

            let mut files = self.different(name, &before, &ready).await?;

            // Neither are its links for having the full path in them.
            let (fs, dirs) = (self.fs.clone(), self.dirs.clone());

            let is_same = run_blocking(move || {
                files.retain(|file| !expose::is_same_link(&*fs, &dirs, file));
                Ok(files.is_empty())
            })
            .await?;

            if is_same {
                return Ok(Vec::new());
            }

            let edits = self
                .change_entrypoints(install, &exposure, Changes::default(), None, false)
                .await?;

            anyhow::Ok(edits.files)
        };

        result.await.unwrap_or_else(|e| {
            tracing::warn!("{name}: could not make what is exposed again: {e:#}");
            Vec::new()
        })
    }

    /// Bring what is kept from other installs to the one in use. Nothing in
    /// that one is replaced, other than what came with it.
    async fn bring_along(&self, mut installs: Vec<Install>, rules: &Rules) -> Result<()> {
        installs.sort_by_key(|i| Reverse((i.active, i.activated)));

        let (active, others) = match installs.split_first() {
            Some((active, others)) if active.active => (active, others),
            _ => return Ok(()),
        };

        let name = &active.name;
        let current = &active.version;
        self.check_there(name, current).await?;
        let files = self.db.files(active.id).await?;
        let dir = self.live(active).await?;

        for install in others {
            let before = &install.version;
            let leaving = self.leaving_by(install.clone(), rules.clone()).await?;

            let (leaving, carried) = self
                .carry(leaving, &dir, &files, Conflict::Leave)
                .await
                .with_context(|| format!("bringing along what is kept from {name} {before}"))?;

            let moved = kept::group(carried.paths(), &leaving.files);

            if !moved.is_empty() {
                tracing::info!("{name}: moved {} from {before} to {current}", list(&moved));
            }

            for note in &carried.notes {
                tracing::warn!("{name}: {note}");
            }

            for path in &carried.left {
                tracing::warn!(
                    "{name}: {path} was left in {before}, since there is another one in {current}; they are {} and {}",
                    self.dirs.install(name, before).join(path).display(),
                    dir.join(path).display()
                );
            }

            let fs = self.fs.clone();

            for e in run_blocking(move || Ok(carried.finish(&*fs))).await? {
                tracing::warn!("{name}: {e:#}");
            }
        }

        Ok(())
    }

    /// List everything that is not the way it was unpacked.
    pub async fn differing(&self, installs: Vec<Install>) -> Result<Vec<Differing>> {
        let mut out = Vec::new();

        for install in installs {
            let rules = self.db.rules(&install.name).await?;
            let task = self
                .ui
                .task("Checking", format!("{} {}", install.name, install.version));
            let (_, differences) = self.compare(&install, rules, &task).await?;

            out.extend(differences.into_iter().map(|difference| Differing {
                package: install.name.clone(),
                version: install.version.clone(),
                difference,
            }));
        }

        Ok(out)
    }

    /// What has been decided about what there is in an install, and what has
    /// not been. This goes by when files were last changed.
    pub async fn grouped(&self, install: &Install) -> Result<[Vec<Group>; 3]> {
        let rules = self.db.rules(&install.name).await?;
        let (files, found) = self.differences(install, rules, false, None).await?;
        Ok(grouped(&found, &files))
    }

    async fn prepare(
        &self,
        name: &str,
        dir: &Path,
        install: &Path,
        files: &[FileRow],
        links: Vec<Link>,
        names: Names,
    ) -> Result<Arc<[Ready]>> {
        let (fs, dirs) = (self.fs.clone(), self.dirs.clone());
        let name = name.to_owned();
        let (dir, install) = (dir.to_owned(), install.to_owned());

        let images = files
            .iter()
            .map(|file| RelativePathBuf::from(file.path.as_str()))
            .filter(|path| is_image(path))
            .collect::<Vec<_>>();

        run_blocking(move || {
            let from = expose::Unpacked {
                dir: &dir,
                install: &install,
                images: &images,
            };

            let ready = expose::prepare(&*fs, &dirs, &name, &from, &links, &names)?;
            Ok(Arc::from(ready))
        })
        .await
    }

    /// Prepare to expose something that is in place already, without changing
    /// anything. Returns what is exposed until then as well.
    async fn prepare_installed(
        &self,
        install: &Install,
        links: &[Link],
        names: &Names,
        force: bool,
    ) -> Result<(Arc<[Ready]>, Before)> {
        let name = &install.name;
        let dir = self.live(install).await?;
        let current = self.dirs.current(name);
        let files = self.db.files(install.id).await?;

        let ready = self
            .prepare(name, &dir, &current, &files, links.to_vec(), names.clone())
            .await?;

        self.check(name, &ready, force).await?;
        Ok((ready, self.placed(name).await?))
    }

    /// Make sure that nothing is in the way.
    async fn check(&self, name: &str, ready: &[Ready], force: bool) -> Result<()> {
        let occupants = {
            let (fs, dirs) = (self.fs.clone(), self.dirs.clone());
            let name = name.to_owned();
            let paths = ready.iter().map(|r| r.path.clone()).collect::<Vec<_>>();

            run_blocking(move || {
                paths
                    .iter()
                    .map(|path| expose::occupant(&*fs, &dirs, &name, path))
                    .collect::<Result<Vec<_>>>()
            })
            .await?
        };

        let mut conflicts = Vec::new();

        for (ready, occupant) in ready.iter().zip(occupants) {
            let text = path_text(&ready.path)?;

            if let Some((owner, _)) = self.db.owner(text.clone()).await?
                && owner != name
            {
                conflicts.push(format!("{text} belongs to {owner}"));
                continue;
            }

            match occupant {
                Occupant::Nothing | Occupant::Ours => {}
                Occupant::Directory => conflicts.push(format!("{text} is a directory")),
                Occupant::Other if force => {}
                Occupant::Other => {
                    conflicts.push(format!("{text} exists, use --force to replace it"));
                }
            }
        }

        if !conflicts.is_empty() {
            bail!("{name} is in conflict with:\n  {}", conflicts.join("\n  "));
        }

        Ok(())
    }

    /// Everything that is exposed by any install of a package, the way it is
    /// before any of it is changed.
    async fn placed(&self, name: &str) -> Result<Before> {
        let mut exposed = Vec::new();

        for install in self.db.installs_of(name).await? {
            exposed.extend(self.db.exposed(install.id).await?);
        }

        self.there(exposed).await
    }

    /// What there is of something that is recorded as exposed.
    async fn there(&self, exposed: Vec<Placed>) -> Result<Before> {
        let fs = self.fs.clone();

        run_blocking(move || {
            let paths = exposed.iter().map(|p| PathBuf::from(&p.path)).collect();

            let ready = exposed
                .into_iter()
                .filter_map(|placed| expose::current(&*fs, placed).transpose())
                .collect::<Result<_>>()?;

            Ok(Before { paths, ready })
        })
        .await
    }

    /// Determine what is going to be different once `ready` is exposed instead
    /// of what is exposed `before`, none of which has been recorded yet.
    async fn edits(
        &self,
        name: &str,
        before: &Before,
        ready: &Arc<[Ready]>,
        decided: &Decided<'_>,
    ) -> Result<Edits> {
        let installs = self.db.installs_of(name).await?;
        let active = installs.iter().find(|install| install.active);

        let policy = self.db.policy(name).await?;
        let entrypoints = self.db.entrypoints(name).await?;

        let planned = match active {
            Some(install) => self.automatic(install, &entrypoints).await?,
            None => Vec::new(),
        };

        let mut after = entrypoints.clone();
        decided.changes.apply(&mut after);

        let settings = edit::settings(
            &edit::State {
                version: active.map(|install| install.version.as_str()),
                policy: &policy,
                entrypoints: &entrypoints,
                planned: &planned,
                ready: &before.ready,
            },
            &edit::State {
                version: decided.version,
                policy: decided.policy,
                entrypoints: &after,
                planned: decided.planned,
                ready,
            },
            decided.changes.rename.as_ref(),
        );

        let files = self.different(name, before, ready).await?;

        Ok(Edits {
            settings,
            files,
            removed: Vec::new(),
        })
    }

    /// Determine which files are going to be different.
    async fn different(
        &self,
        name: &str,
        before: &Before,
        ready: &Arc<[Ready]>,
    ) -> Result<Vec<FileEdit>> {
        let (fs, dirs) = (self.fs.clone(), self.dirs.clone());
        let name = name.to_owned();
        let (before, ready) = (before.ready.clone(), ready.clone());
        run_blocking(move || Ok(edit::files(&*fs, &dirs, &name, &before, &ready))).await
    }

    /// Put back what was exposed before, after failing to expose `ready`
    /// instead of it.
    ///
    /// This is not generated again, since what an earlier version of stuva came
    /// up with can be different from what is recorded for it.
    async fn restore(&self, name: &str, before: &Before, ready: &[Ready]) -> Result<()> {
        let (fs, dirs) = (self.fs.clone(), self.dirs.clone());
        let (name, before) = (name.to_owned(), before.ready.clone());
        let replaced = ready.iter().map(|r| r.path.clone()).collect::<Vec<_>>();

        run_blocking(move || {
            // What made it fail can still be a problem, so nothing more than
            // what has to be is written.
            for ready in before.iter().filter(|ready| !ready.is_placed(&*fs)) {
                expose::place(&*fs, ready)?;
            }

            for path in replaced {
                if !before.iter().any(|ready| ready.path == path) {
                    expose::remove(&*fs, &dirs, &name, &path)?;
                }
            }

            Ok(())
        })
        .await
    }

    /// Change what is exposed by something which is already installed, without
    /// touching what was unpacked. Returns what is different because of it.
    async fn expose_again(
        &self,
        same: &Install,
        mut install: NewInstall,
        exposure: &Exposure,
    ) -> Result<Edits> {
        let name = install.name.clone();
        let version = install.version.clone();
        self.check_there(&name, &version).await?;

        let changing = Changing {
            install: same,
            exposure,
            changes: &install.changes,
            policy: &install.policy,
            keep: &install.keep,
            force: false,
        };

        let Prepared {
            ready,
            before: exposed_before,
            edits,
            exposing,
        } = self.prepare_change(changing, None).await?;

        let replacing = self
            .replacing(&name, &version, install.policy.current, false)
            .await?;

        let carried = self
            .carry_to_installed(&name, &version, &install.keep)
            .await?;

        let mut switched = None;

        let result = async {
            if let Some(replacing) = replacing {
                let to = self.made_from(same).await?;
                let replaced = self.replace(replacing, to).await?;

                if let Some(snapshot) = replaced.snapshot() {
                    install.snapshot = snapshot;
                }

                switched = Some(replaced);
            }

            let placed = self.expose(exposing).await?;
            self.db.install(install, placed).await
        }
        .await;

        match result {
            Ok(id) => {
                self.clean_assets(Some(&name)).await;
                let carried = carried.into_iter().collect();
                self.switched(&name, &version, id, switched, carried).await;
                Ok(edits)
            }
            Err(e) => {
                self.undo(&name, switched, &exposed_before, &ready, carried)
                    .await;
                Err(e)
            }
        }
    }

    /// Finish switching to another install, or to have the same one in another
    /// way. It has been recorded by now, so nothing in here makes it fail.
    async fn switched(
        &self,
        name: &str,
        version: &str,
        id: InstallId,
        switched: Option<Replaced>,
        carried: Vec<(Leaving, Carried)>,
    ) {
        // This comes first, since what is carried over is gone from there after.
        let gathered = match switched {
            Some(switched) => self.gather_late(switched).await.map(Some),
            None => Ok(None),
        };

        for (leaving, carried) in carried {
            self.left(leaving, carried, version).await;
        }

        let result = async {
            if let Some(switched) = gathered? {
                self.finish_replacing(switched, id).await?;
            }

            anyhow::Ok(())
        };

        if let Err(e) = result.await {
            tracing::warn!("{name}: could not finish replacing what was in use before: {e:#}");
        }
    }

    /// Undo having switched to another install, which leaves what it can't for
    /// when stuva runs the next time.
    async fn undo(
        &self,
        name: &str,
        switched: Option<Replaced>,
        before: &Before,
        ready: &[Ready],
        carried: Option<(Leaving, Carried)>,
    ) {
        if let Some(switched) = switched
            && let Err(e) = self.put_back(switched).await
        {
            tracing::warn!("could not put back what was in use before: {e:#}");
        }

        if let Err(e) = self.restore(name, before, ready).await {
            tracing::warn!("could not restore what was exposed before: {e:#}");
        }

        self.uncarry(carried).await;
    }

    /// Remove what is left of the assets of a package that there no longer are,
    /// or of those which are global. Whatever that is because of has already been
    /// done, so it does not fail if this does. Returns where they were.
    async fn clean_assets(&self, package: Option<&str>) -> Vec<PathBuf> {
        let result = async {
            let assets = self.db.assets().await?;
            let (fs, dirs) = (self.fs.clone(), self.dirs.clone());
            let package = package.map(str::to_owned);
            run_blocking(move || stored::clean(&*fs, &dirs, package.as_deref(), &assets)).await
        };

        result.await.unwrap_or_else(|e| {
            let of = package.map(|package| format!(" of {package}"));
            let of = of.unwrap_or_default();
            tracing::warn!("could not remove assets{of} that are no longer used: {e:#}");
            Vec::new()
        })
    }

    /// Whether what is in an asset is as it should be.
    async fn has_asset(&self, asset: &Asset) -> Result<bool> {
        let (fs, dirs, asset) = (self.fs.clone(), self.dirs.clone(), asset.clone());
        run_blocking(move || Ok(stored::intact(&*fs, &dirs, &asset))).await
    }

    /// Make sure that what was unpacked for an install still is there.
    async fn check_there(&self, name: &str, version: &str) -> Result<()> {
        let dir = self.dirs.install(name, version);

        let there = {
            let (fs, dir) = (self.fs.clone(), dir.clone());
            run_blocking(move || Ok(fs.metadata(&dir).is_ok_and(|m| m.kind == Kind::Dir))).await?
        };

        if !there {
            bail!(
                "{name} {version} is missing from {}, install it again with --force",
                dir.display()
            );
        }

        Ok(())
    }

    /// Switch to another install. Returns what is different because of it.
    async fn switch(
        &self,
        install: &Install,
        force: bool,
        allow_missing: &[String],
    ) -> Result<Edits> {
        let Install { name, version, .. } = install;
        self.check_there(name, version).await?;

        let entrypoints = self.db.entrypoints(name).await?;
        let exposure = self.exposure(install, entrypoints).await?;
        let changes = agreed(name, version, &exposure.missing, allow_missing)?;

        let edits = self
            .change(install, &exposure, changes, None, force)
            .await?;
        forgotten(name, &exposure.missing);
        unused(name, version, &exposure.automatic);
        Ok(edits)
    }

    /// What there is to expose in an install without any entrypoints of the
    /// user.
    async fn automatic(&self, install: &Install, entrypoints: &Entrypoints) -> Result<Vec<Link>> {
        if entrypoints.classified.is_empty() {
            return self.db.links(install.id).await;
        }

        // The others can be broken, which is not a problem here.
        let only = Entrypoints {
            classified: entrypoints.classified.clone(),
            ..Entrypoints::default()
        };

        Ok(self.exposure(install, only).await?.automatic.links)
    }

    /// Determine what an install exposes.
    pub async fn exposure(&self, install: &Install, entrypoints: Entrypoints) -> Result<Exposure> {
        let policy = self.db.policy(&install.name).await?;
        let planned = self.db.links(install.id).await?;
        let dir = self.live(install).await?;
        let (fs, host) = (self.fs.clone(), self.host);
        let wine_prefix = install.wine_prefix;

        let resolved = if entrypoints.classified.is_empty() {
            Classes::default()
        } else {
            let files = self.db.files(install.id).await?;
            let files = files.iter().map(|file| RelativePath::new(&file.path));
            entrypoints.classified.resolve(files)
        };

        let paths = entrypoints
            .paths(&planned)
            .map(RelativePath::to_owned)
            .chain(resolved.files.keys().cloned())
            .collect();

        let coming = self.coming_to_installed(install, paths).await?;
        let name = install.name.clone();

        run_blocking(move || {
            let target = entry::Target {
                name: &name,
                resolved: &resolved,
                host: &host,
                policy: &policy,
                planned: &planned,
                wine_prefix,
            };

            entrypoints.expose(&target, &|path| {
                coming.look(path, |path| File::on_disk(&*fs, &dir, path))
            })
        })
        .await
    }

    /// Expose something from an install and make it the active one, unless it
    /// already is. If what changes has an icon, that is `picked`. Returns what
    /// is different because of it.
    async fn change(
        &self,
        install: &Install,
        exposure: &Exposure,
        changes: Changes,
        picked: Option<Picked>,
        force: bool,
    ) -> Result<Edits> {
        let result = self
            .change_exposed(install, exposure, changes, picked, force)
            .await;

        // This is the one from before, or the new one if it did not work out.
        self.clean_assets(Some(&install.name)).await;
        result
    }

    async fn change_exposed(
        &self,
        install: &Install,
        exposure: &Exposure,
        changes: Changes,
        picked: Option<Picked>,
        force: bool,
    ) -> Result<Edits> {
        let Install { name, version, .. } = install;
        let policy = self.db.policy(name).await?;

        let changing = Changing {
            install,
            exposure,
            changes: &changes,
            policy: &policy,
            keep: &[],
            force,
        };

        let Prepared {
            ready,
            before,
            edits,
            exposing,
        } = self.prepare_change(changing, picked).await?;

        let replacing = self.replacing(name, version, policy.current, false).await?;
        let carried = self.carry_to_installed(name, version, &[]).await?;

        let mut switched = None;

        let result = async {
            if let Some(replacing) = replacing {
                let to = self.made_from(install).await?;
                switched = Some(self.replace(replacing, to).await?);
            }

            let placed = self.expose(exposing).await?;
            let snapshot = switched.as_ref().and_then(Replaced::snapshot);

            self.db
                .activate(name.clone(), install.id, placed, changes, snapshot)
                .await
        }
        .await;

        if result.is_ok() {
            let carried = carried.into_iter().collect();
            self.switched(name, version, install.id, switched, carried)
                .await;
        } else {
            self.undo(name, switched, &before, &ready, carried).await;
        }

        result.map(|()| edits)
    }

    /// Find every install of the package `<name>`, for what is not about any
    /// one of them.
    pub async fn package(&self, spec: &str) -> Result<Vec<Install>> {
        if let (name, Some(_)) = parse_spec(spec)? {
            bail!("this is about every version of {name}, so leave out which one it is");
        }

        self.find(spec).await
    }

    /// Find the install that is in use of the package `<name>`.
    async fn in_use(&self, spec: &str) -> Result<Install> {
        let installs = self.package(spec).await?;

        if let Some(install) = installs.iter().find(|i| i.active) {
            self.check_there(&install.name, &install.version).await?;
            return Ok(install.clone());
        }

        let name = installs.first().map_or(spec, |i| i.name.as_str());

        bail!(
            "no version of {name} is in use, use one of them first with `stuva use {name}@<version>`: {}",
            versions_text(&installs)
        )
    }

    /// Change what is exposed by the install in use, because of a change to its
    /// entrypoints.
    ///
    /// This is not the time to give up on any other entrypoint, so what is
    /// missing is only left out for now.
    async fn change_entrypoints(
        &self,
        install: &Install,
        exposure: &Exposure,
        changes: Changes,
        picked: Option<Picked>,
        force: bool,
    ) -> Result<Edits> {
        let edits = self
            .change(install, exposure, changes, picked, force)
            .await?;

        for Missing { name, reason, .. } in &exposure.missing {
            tracing::warn!("{name} is not exposed for now, since {reason}");
        }

        Ok(edits)
    }

    /// Find a file to run in an install by what the user calls it.
    async fn runnable(&self, place: &Place<'_>, text: &str) -> Result<(RelativePathBuf, File)> {
        let what = format!("{} {}", place.name, place.version);

        let path = confine(RelativePath::new(""), text)
            .filter(|path| !path.as_str().is_empty())
            .with_context(|| {
                format!("{text} has to be the path of a file inside of {what}, relative to it")
            })?;

        let file = match place.contents {
            Contents::Installed(install) => self.file(install, &path).await?,
            Contents::Archive(tree, coming) => {
                coming.look(&path, |path| Ok(File::in_tree(tree, path)))?
            }
        };

        match file {
            Some(file) => Ok((path, file)),
            None => {
                let programs = self.programs(place).await?;
                bail!("there is no file at {path} in {what}{programs}");
            }
        }
    }

    /// Work out what to run something by and how, out of what the user has told
    /// about it.
    async fn name_entrypoint(
        &self,
        place: &Place<'_>,
        entrypoints: &Entrypoints,
        planned: &[Link],
        wanted: Wanted,
    ) -> Result<Named> {
        let package = place.name;
        let policy = place.policy;
        let installing = matches!(place.contents, Contents::Archive(..));
        let (path, file) = self.runnable(place, &wanted.path).await?;

        let name = match wanted.name {
            Some(name) => name,
            None => path
                .file_name()
                .and_then(|name| identify::clean(strategy::without_exe(name)))
                .with_context(|| {
                    if installing {
                        format!("use --entry <name>={path} to tell what to run it by")
                    } else {
                        format!("use --as to tell what to run {path} by")
                    }
                })?,
        };

        check_name(&name, if installing { "--entry" } else { "--as" })?;

        if let Some((existing, before)) = entrypoints.get(&name, planned) {
            let mut after = before.clone();
            after.apply(wanted.choices);

            if existing == Some(&path) && after == *before {
                return Ok(Named::Same(name));
            }

            let runs = existing
                .map(|path| format!(" which runs {path}"))
                .unwrap_or_default();

            bail!(
                "{name} already is an entrypoint of {package}{runs}, use `stuva entry edit {package} {name}` to change it"
            );
        }

        let kind = match (wanted.choices.kind, file.kind(&self.host, policy.platform)) {
            (Some(kind), _) | (None, Ok(kind)) => kind,
            (None, Err(reason)) if installing => {
                let programs = self.programs(place).await?;
                bail!(
                    "{path} {reason}, use `stuva entry add --kind` once it is installed to run it anyway{programs}"
                );
            }
            (None, Err(reason)) => {
                bail!("{path} {reason}, use --kind to tell how to run it anyway")
            }
        };

        let ask = kind == entry::Kind::Wine
            && file.graphical
            && wanted.choices.desktop.or(policy.desktop).is_none();

        Ok(Named::New {
            entry: Box::new(Entrypoint {
                name,
                path,
                choices: wanted.choices,
            }),
            ask,
        })
    }

    /// Ask whether something that the user has named is in the menu.
    async fn ask_for_menu(&self, entry: &mut Entrypoint, task: &Task) -> Result<()> {
        let name = &entry.name;
        let question = format!("Add {name} to the menu of applications?");
        entry.choices.desktop = self.ask(question, task).await?;

        if entry.choices.desktop.is_none() {
            tracing::info!("use --desktop to add {name} to the menu of applications");
        }

        Ok(())
    }

    /// Look at a file in an install.
    pub async fn file(&self, install: &Install, path: &RelativePath) -> Result<Option<File>> {
        let dir = self.live(install).await?;
        let (fs, path) = (self.fs.clone(), path.to_owned());
        run_blocking(move || File::on_disk(&*fs, &dir, &path)).await
    }

    /// Name something to run in a package.
    pub async fn add_entrypoint(
        &self,
        env: &Env,
        spec: &str,
        path: Option<&str>,
        options: AddOptions,
    ) -> Result<()> {
        let _guard = self.commit.lock().await;

        let install = self.in_use(spec).await?;
        let what = format!("{} {}", install.name, install.version);
        let task = self.ui.task("Adding", what.as_str());

        let policy = self.db.policy(&install.name).await?;
        let mut entrypoints = self.db.entrypoints(&install.name).await?;

        let place = Place {
            name: &install.name,
            version: &install.version,
            policy: &policy,
            contents: Contents::Installed(&install),
        };

        let path = match path {
            Some(path) => path.to_owned(),
            None => {
                let candidates = self.program_paths(&place).await?;

                if !candidates.is_empty() && self.ui.can_ask() {
                    task.phase("Waiting");
                    let ui = self.ui.clone();
                    let question = format!("Select an entrypoint in {what}:");
                    let items = candidates.clone();

                    let Some(chosen) = run_blocking(move || Ok(ui.choose(&question, &items)?))
                        .await?
                        .and_then(|i| candidates.get(i))
                    else {
                        bail!("entrypoint selection cancelled");
                    };

                    chosen.clone()
                } else {
                    let programs = format_programs(&candidates);
                    bail!("tell which file in {what} to run{programs}");
                }
            }
        };

        let wanted = Wanted {
            name: options.name,
            path,
            choices: options.choices,
        };

        let planned = self.automatic(&install, &entrypoints).await?;

        let (mut entry, ask) = match self
            .name_entrypoint(&place, &entrypoints, &planned, wanted)
            .await?
        {
            Named::New { entry, ask } => (*entry, ask),
            Named::Same(name) => {
                task.done(format!(
                    "{name} already is an entrypoint of {}",
                    install.name
                ));
                return Ok(());
            }
        };

        if ask {
            self.ask_for_menu(&mut entry, &task).await?;
        }

        task.phase("Adding");
        let name = entry.name.clone();

        let instead = self
            .db
            .exposed(install.id)
            .await?
            .iter()
            .any(|placed| placed.link.area == Area::Bin && placed.link.dest == name.as_str());

        entrypoints.explicit.push(entry.clone());

        let changes = Changes {
            add: vec![entry.clone()],
            asset: options.icon.as_ref().and_then(Picked::added),
            ..Changes::default()
        };

        let exposure = self.exposure(&install, entrypoints).await?;
        let link = exposure.program(&name);

        if let Some(link) = link {
            let Choices { wine, prefix, .. } = &entry.choices;
            Self::check_wine(link, wine.is_some(), prefix.is_some())?;
        }

        let edits = self
            .change_entrypoints(&install, &exposure, changes, options.icon, options.force)
            .await?;

        if let Some(link) = link {
            self.tell_wine(env, &install.name, link, None, &entry.choices)
                .await?;
        }

        let state = self
            .state(env, &install, &policy, &exposure, &name, &entry.choices)
            .await?;

        let instead = if instead {
            ", instead of the automatic one"
        } else {
            ""
        };

        task.done_with(
            format!("Added {name} to {what}, {state}{instead}"),
            edits.describe(),
        );
        Ok(())
    }

    /// Change something that a package is run by.
    pub async fn edit_entrypoint(
        &self,
        env: &Env,
        spec: &str,
        name: &str,
        options: EditOptions,
    ) -> Result<()> {
        let _guard = self.commit.lock().await;

        let install = self.in_use(spec).await?;
        let package = &install.name;
        let what = format!("{package} {}", install.version);
        let task = self.ui.task("Changing", format!("{name} in {package}"));

        let policy = self.db.policy(package).await?;
        let before = self.db.entrypoints(package).await?;
        let planned = self.automatic(&install, &before).await?;
        let mut after = before.clone();

        let place = Place {
            name: package,
            version: &install.version,
            policy: &policy,
            contents: Contents::Installed(&install),
        };

        let path = match &options.path {
            Some(text) => Some(self.runnable(&place, text).await?.0),
            None => None,
        };

        let mut changes = Changes {
            asset: options.icon.as_ref().and_then(Picked::added),
            ..Changes::default()
        };

        let chooses_wine = options.choices.wine.is_some();
        let chooses_prefix = options.choices.prefix.is_some();

        let (target, choices) =
            if let Some(i) = before.explicit.iter().position(|entry| entry.name == name) {
                let mut entry = after.explicit.remove(i);

                if options.reset {
                    entry.choices = Choices::default();
                }

                options.apply(&mut entry.choices);
                entry.name = options.name.unwrap_or(entry.name);
                entry.path = path.unwrap_or(entry.path);

                if options.reset {
                    changes.forget.push(name.to_owned());
                } else if entry.name != name {
                    changes.rename = Some((name.to_owned(), entry.name.clone()));
                }

                changes.add.push(entry.clone());
                after.explicit.insert(i, entry.clone());
                (entry.name, entry.choices)
            } else {
                let mut entry = match before.modified.iter().find(|entry| entry.name() == name) {
                    Some(entry) => entry.clone(),
                    None if is_automatic(&before, &policy, &planned, name)
                        || (options.reset && before.removed.contains(name)) =>
                    {
                        Modified::new(name)
                    }
                    None => return Err(self.not_an_entrypoint(&install, name).await?),
                };

                if options.reset {
                    entry = Modified::new(&entry.automatic);
                    changes.reset.push(entry.automatic.clone());
                }

                let link = planned
                    .iter()
                    .find(|link| link.area == Area::Bin && link.dest == entry.automatic.as_str());

                options.apply(&mut entry.choices);

                // What is the same as it would be on its own is not a change.
                if let Some(name) = options.name {
                    entry.name = (name != entry.automatic).then_some(name);
                }

                if let Some(path) = path {
                    entry.path = link.is_none_or(|link| link.source != path).then_some(path);
                }

                after.modified.retain(|e| e.automatic != entry.automatic);
                after.removed.remove(&entry.automatic);
                changes.modify = Some(entry.clone());

                if !entry.is_unchanged() {
                    after.modified.push(entry.clone());
                    after.modified.sort_by(|a, b| a.automatic.cmp(&b.automatic));
                }

                (entry.name().to_owned(), entry.choices)
            };

        // There is no other copy of an icon, so this is how to get it back.
        let restores_icon = match &options.icon {
            Some(picked) if picked.image.is_some() => !self.has_asset(&picked.asset).await?,
            _ => false,
        };

        if after == before && !restores_icon {
            task.done(format!("{name} in {what} already is like that"));
            return Ok(());
        }

        if target != name {
            check_name(&target, "--as")?;

            if before.get(&target, &planned).is_some()
                || is_automatic(&before, &policy, &planned, &target)
            {
                bail!(
                    "{target} already is an entrypoint of {package}, use --as with another name or change that one first"
                );
            }
        }

        let exposure = self.exposure(&install, after).await?;

        if let Some(missing) = exposure.missing.iter().find(|m| m.name == target) {
            let hint = match choices.kind {
                Some(..) => "use --path to tell what to run instead",
                None => "use --path to tell what to run instead, or --kind how to run it anyway",
            };

            bail!("{target} can't be run, since {}; {hint}", missing.reason);
        }

        let link = exposure.program(&target);

        if let Some(link) = link {
            Self::check_wine(link, chooses_wine, chooses_prefix)?;
        }

        let edits = self
            .change_entrypoints(&install, &exposure, changes, options.icon, options.force)
            .await?;

        if let Some(link) = link {
            let before = before.get(name, &planned);
            let before = before.map(|(_, choices)| choices.clone());
            let before = before.unwrap_or_default();

            self.tell_wine(env, package, link, Some(&before), &choices)
                .await?;
        }

        let state = self
            .state(env, &install, &policy, &exposure, &target, &choices)
            .await?;

        let renamed = if target == name {
            String::new()
        } else {
            format!(" to {target}")
        };

        // What an explicit one was used instead of.
        let again = exposure
            .program(name)
            .filter(|_| target != name)
            .map(|link| {
                format!(
                    ", so the automatic {name} which {} {} is used again",
                    report::how(link.kind),
                    link.source
                )
            })
            .unwrap_or_default();

        let verb = if options.reset { "Reset" } else { "Changed" };
        task.done_with(
            format!("{verb} {name}{renamed} in {what}, {state}{again}"),
            edits.describe(),
        );
        Ok(())
    }

    /// Describe how something is run after changing it, and warn about what
    /// might not be as expected.
    async fn state(
        &self,
        env: &Env,
        install: &Install,
        policy: &Policy,
        exposure: &Exposure,
        name: &str,
        choices: &Choices,
    ) -> Result<String> {
        let Some(link) = exposure.program(name) else {
            return Ok(String::from(if policy.stow {
                "which is not exposed while it is only stowed"
            } else {
                "which this version does not have"
            }));
        };

        if entry::Kind::of(link.kind) == Some(entry::Kind::Script)
            && let Ok(Some(file)) = self.file(install, &link.source).await
            && !file.executable
        {
            tracing::warn!(
                "{} is not marked as something that can be run, so it fails until it is",
                link.source
            );
        }

        let unused = [
            ("title", choices.title.is_some()),
            ("description", choices.description.is_some()),
            ("icon", choices.icon.is_some()),
        ];

        let unused = unused
            .into_iter()
            .filter_map(|(what, is_chosen)| is_chosen.then_some(what))
            .collect::<Vec<_>>();

        let unused = match unused.as_slice() {
            [] => None,
            [what] => Some(format!("its {what} is")),
            [rest @ .., last] => Some(format!("its {} and {last} are", rest.join(", "))),
        };

        let menu = match (exposure.menu.contains(name), &choices.title) {
            (true, Some(title)) => format!(" and is in the menu as {title}"),
            (true, None) => String::from(" and is in the menu"),
            (false, _) => {
                if let Some(unused) = unused {
                    tracing::info!(
                        "{name} is not in the menu of applications, which is where {unused} used; add it with --desktop"
                    );
                }

                String::new()
            }
        };

        let runs = match &choices.wine {
            Some(wine) if link.kind == LinkKind::Wine => {
                let used = self.used(env, vec![Some(wine.clone())]).await?;
                let with = used.first().and_then(Used::label);
                format!("runs {} with {}", link.source, with.unwrap_or_default())
            }
            _ => format!("{} {}", report::how(link.kind), link.source),
        };

        Ok(format!("which {runs}{menu}"))
    }

    /// Explain that there is nothing by a name to change.
    async fn not_an_entrypoint(&self, install: &Install, name: &str) -> Result<anyhow::Error> {
        let exposed = self
            .db
            .exposed(install.id)
            .await?
            .into_iter()
            .filter(|placed| placed.link.area == Area::Bin)
            .map(|placed| placed.link.dest.into_string())
            .collect::<Vec<_>>();

        let available = match exposed.as_slice() {
            [] => String::from("does not have any"),
            exposed => format!("only has {}", exposed.join(", ")),
        };

        Ok(anyhow!(
            "{name} is not an entrypoint of {}, which {available}",
            install.name
        ))
    }

    /// Find what looks like runnable programs in an install or archive.
    async fn program_paths(&self, place: &Place<'_>) -> Result<Vec<String>> {
        let (host, platform) = (self.host, place.policy.platform);

        match place.contents {
            Contents::Archive(tree, _) => Ok(tree
                .iter()
                .filter(|(path, node)| {
                    matches!(node.kind, NodeKind::File(..) | NodeKind::Hardlink(..))
                        && node.executable
                        && File::in_tree(tree, path)
                            .is_some_and(|file| file.kind(&host, platform).is_ok())
                })
                .map(|(path, _)| path.to_string())
                .collect()),
            Contents::Installed(install) => {
                let files = self.db.files(install.id).await?;
                let dir = self.live(install).await?;
                let fs = self.fs.clone();

                run_blocking(move || {
                    let mut found = Vec::new();

                    for file in files.iter().filter(|file| file.executable) {
                        let path = RelativePath::new(&file.path);

                        if let Some(file) = File::on_disk(&*fs, &dir, path)?
                            && file.kind(&host, platform).is_ok()
                        {
                            found.push(path.to_string());
                        }
                    }

                    Ok(found)
                })
                .await
            }
        }
    }

    /// List what looks like programs in an install, to choose from.
    async fn programs(&self, place: &Place<'_>) -> Result<String> {
        let found = self.program_paths(place).await?;
        Ok(format_programs(&found))
    }

    /// Remove something that a package is run by.
    pub async fn remove_entrypoint(&self, spec: &str, name: &str) -> Result<()> {
        let _guard = self.commit.lock().await;

        let install = self.in_use(spec).await?;
        let package = &install.name;
        let task = self.ui.task("Removing", format!("{name} from {package}"));

        let policy = self.db.policy(package).await?;
        let mut entrypoints = self.db.entrypoints(package).await?;
        let planned = self.automatic(&install, &entrypoints).await?;
        let mut changes = Changes::default();

        if entrypoints.origin(name) == Origin::Explicit {
            entrypoints.explicit.retain(|entry| entry.name != name);
            changes.forget.push(name.to_owned());
        } else {
            let modified = entrypoints.modified.iter().find(|e| e.name() == name);

            let automatic = match modified {
                Some(entry) => entry.automatic.clone(),
                None if is_automatic(&entrypoints, &policy, &planned, name) => name.to_owned(),
                None => return Err(self.not_an_entrypoint(&install, name).await?),
            };

            entrypoints.modified.retain(|e| e.automatic != automatic);
            entrypoints.removed.insert(automatic.clone());
            changes.reset.push(automatic.clone());
            changes.remove = Some(automatic);
        }

        let exposure = self.exposure(&install, entrypoints).await?;
        let edits = self
            .change_entrypoints(&install, &exposure, changes, None, false)
            .await?;

        // What it was used instead of.
        let instead = exposure
            .program(name)
            .map(|link| {
                format!(
                    ", so the automatic one which {} {} is used again",
                    report::how(link.kind),
                    link.source
                )
            })
            .unwrap_or_default();

        task.done_with(
            format!("Removed {name} from {package}{instead}"),
            edits.describe(),
        );
        Ok(())
    }

    /// List what packages are run by, which is all of them by default.
    pub async fn list_entrypoints(&self, spec: Option<&str>) -> Result<Vec<Listed>> {
        let installs = match spec {
            Some(spec) => self.package(spec).await?,
            None => self.db.installs().await?,
        };

        let names = installs
            .iter()
            .map(|i| i.name.as_str())
            .collect::<BTreeSet<_>>();

        let mut out = Vec::new();

        for package in names {
            let entrypoints = self.db.entrypoints(package).await?;
            let mut planned = Vec::new();
            let mut listed = Vec::<Listed>::new();

            if let Some(install) = installs.iter().find(|i| i.name == package && i.active) {
                planned = match self.automatic(install, &entrypoints).await {
                    Ok(planned) => planned,
                    // The rest of it is still of use.
                    Err(e) => {
                        tracing::warn!("{e:#}");
                        self.db.links(install.id).await?
                    }
                };

                for Placed { link, .. } in self.db.exposed(install.id).await? {
                    if link.area != Area::Bin {
                        continue;
                    }

                    listed.push(Listed {
                        package: package.to_owned(),
                        origin: entrypoints.origin(link.dest.as_str()),
                        name: link.dest.into_string(),
                        path: Some(link.source.into_string()),
                        kind: entry::Kind::of(link.kind),
                    });
                }
            }

            let decided = entrypoints
                .explicit
                .iter()
                .map(|entry| entry.name.as_str())
                .chain(entrypoints.modified.iter().map(Modified::name));

            // Those which are not exposed at the moment.
            for name in decided {
                if listed.iter().any(|listed| listed.name == name) {
                    continue;
                }

                if let Some((path, choices)) = entrypoints.get(name, &planned) {
                    listed.push(Listed {
                        package: package.to_owned(),
                        name: name.to_owned(),
                        path: path.map(|path| path.to_string()),
                        kind: choices.kind,
                        origin: entrypoints.origin(name),
                    });
                }
            }

            listed.sort_by(|a, b| a.name.cmp(&b.name));
            out.extend(listed);
        }

        Ok(out)
    }

    /// Find the installs that are meant by `<name>[@<version>]`, where the name
    /// is that of a package or else of the repository that one came from.
    pub async fn find(&self, spec: &str) -> Result<Vec<Install>> {
        let (name, version) = parse_spec(spec)?;
        let mut installs = self.db.installs().await?;
        let name = installed_name(&installs, &name)?.to_owned();
        installs.retain(|i| i.name == name);

        if let Some(version) = version {
            let available = versions_text(&installs);
            installs.retain(|i| i.version == version);

            if installs.is_empty() {
                bail!("{name} {version} is not installed, but {available} is");
            }
        }

        Ok(installs)
    }

    /// Use another install of a package.
    pub async fn activate(&self, spec: &str, force: bool, allow_missing: &[String]) -> Result<()> {
        let installs = self.find(spec).await?;

        let install = match installs.as_slice() {
            [install] => install,
            [Install { name, .. }, ..] => bail!(
                "use {name}@<version> to tell which version to use out of {}",
                versions_text(&installs)
            ),
            [] => bail!("{spec} is not installed"),
        };

        let Install { name, version, .. } = install;
        let task = self.ui.task("Switching", format!("{name} {version}"));
        let _guard = self.commit.lock().await;
        let edits = self.switch(install, force, allow_missing).await?;
        task.done_with(format!("Using {name} {version}"), edits.describe());
        Ok(())
    }

    /// Remove installs of one package. Nothing is removed if any of them is
    /// refused.
    pub async fn remove(&self, installs: &[Install], force: bool) -> Vec<Result<()>> {
        let _guard = self.commit.lock().await;

        let mut removable = Vec::new();
        let mut refused = Vec::new();
        let mut errors = Vec::new();

        for install in installs {
            match self.check_removable(install, installs, force).await {
                Ok(task) => removable.push((install, task)),
                Err(e) => {
                    refused.push(install.version.as_str());
                    errors.push(Err(e));
                }
            }
        }

        if !refused.is_empty() {
            for (Install { name, version, .. }, _) in removable {
                tracing::info!(
                    "{name} {version} was left as it is, since {} can't be removed",
                    refused.join(", ")
                );
            }

            return errors;
        }

        let mut results = Vec::new();

        for (install, task) in removable {
            results.push(self.remove_install(install, task).await.map(drop));
        }

        results
    }

    /// Remove an install without looking at what is in it. Returns how large it
    /// was.
    async fn remove_install(&self, install: &Install, task: Task) -> Result<u64> {
        let Install { name, version, .. } = install;
        let dir = self.dirs.install(name, version);
        task.phase("Removing");

        let live = self.live(install).await?;
        let before = self.there(self.db.exposed(install.id).await?).await?;
        let nothing = Arc::<[Ready]>::default();

        let mut edits = Edits {
            files: self.different(name, &before, &nothing).await?,
            ..Edits::default()
        };

        let size = {
            let (fs, path) = (self.fs.clone(), dir.clone());
            run_blocking(move || dir_size(&*fs, &[&path, &live])).await?
        };

        let exposing = self
            .stage_exposed(self.stage_changes(), name, &nothing, &before)
            .await?;

        let taken = self.take_away(install).await?;

        // What is left behind if this is interrupted is replaced if the same
        // version is installed again.
        let result = async {
            self.expose(exposing).await?;
            self.db.delete_install(name.clone(), version.clone()).await
        }
        .await;

        if let Err(e) = result {
            if let Some(taken) = taken {
                let fs = self.fs.clone();

                if let Err(e) = run_blocking(move || taken.undo(&*fs)).await {
                    tracing::warn!("could not put back what was in use: {e:#}");
                }
            }

            if let Err(e) = self.restore(name, &before, &[]).await {
                tracing::warn!("could not restore what was exposed before: {e:#}");
            }

            return Err(e);
        }

        let icons = self.clean_assets(Some(name)).await;
        edits.removed.extend(icons.into_iter().map(Removed::Icon));
        edits.removed.push(Removed::Directory(dir.clone()));

        let fs = self.fs.clone();

        run_blocking(move || {
            if let Some(taken) = taken {
                taken.finish(&*fs)?;
            }

            remove_unpacked(&*fs, &dir)
        })
        .await?;

        // This also has what its programs have saved, so it comes after
        // everything else that can fail.
        let prefix = if self.db.installs_of(name).await?.is_empty() {
            let (fs, path) = (self.fs.clone(), self.dirs.prefix(name).dir);

            run_blocking(move || remove_prefix(&*fs, &path))
                .await
                .with_context(|| format!("{name} {version} was removed, but not its Wine prefix"))?
        } else {
            None
        };

        let prefix = prefix.unwrap_or_default();

        task.done_with(
            format!("Removed {name} {version}{prefix}"),
            edits.describe(),
        );

        Ok(size)
    }

    /// Make sure that there is nothing in an install that would be lost with
    /// it, unless forced to. `removing` is every install which is about to be
    /// removed, including this one.
    async fn check_removable(
        &self,
        install: &Install,
        removing: &[Install],
        force: bool,
    ) -> Result<Task> {
        let Install { name, version, .. } = install;
        let task = self.ui.task("Checking", format!("{name} {version}"));

        if force {
            return Ok(task);
        }

        let rules = self.db.rules(name).await?;
        let (files, differences) = self.compare(install, rules, &task).await?;
        let installs = self.db.installs_of(name).await?;
        let active = installs.iter().find(|i| i.active && i.version != *version);

        // Something which was moved along without getting to remove it from
        // here is not the only one. If the install in use is being removed as
        // well, then that is what is refused.
        let elsewhere = match active {
            Some(active) => Some(self.live(active).await?),
            None => None,
        };

        let (fs, dir) = (self.fs.clone(), self.live(install).await?);

        let precious = run_blocking(move || {
            let is_copy = |difference: &Difference| {
                difference.is_kept()
                    && elsewhere.as_ref().is_some_and(|elsewhere| {
                        let path = RelativePath::new(&difference.path);
                        let other = path.to_path(elsewhere);
                        unpack::is_same(&*fs, &path.to_path(&dir), &other).unwrap_or(false)
                    })
            };

            let precious = differences
                .into_iter()
                .filter(|difference| difference.is_precious() && !is_copy(difference))
                .collect::<Vec<_>>();

            Ok(precious)
        })
        .await?;

        if precious.is_empty() {
            return Ok(task);
        }

        let more = precious.len().saturating_sub(10);

        let mut list = precious
            .iter()
            .take(10)
            .map(
                |Difference {
                     path,
                     change,
                     decision,
                 }| {
                    let decision = decision.map(|d| format!(", {}", d.as_str()));
                    format!(
                        "\n  {path} ({}{})",
                        change.as_str(),
                        decision.unwrap_or_default()
                    )
                },
            )
            .collect::<String>();

        if more > 0 {
            list.push_str(&format!("\n  … and {more} more"));
        }

        let [kept, _, undecided] = grouped(&precious, &files);

        if !undecided.is_empty() {
            let arguments = kept::arguments(undecided.get(..SHOWN).unwrap_or(&undecided));

            list.push_str(&format!(
                "\nuse `stuva files keep {name}{arguments}` to keep what was added or changed in the version that is in use, or `stuva files ignore {name}{arguments}` if it does not matter"
            ));
        }

        if !kept.is_empty() {
            let current = active.map(|i| i.version.as_str());

            let other = installs
                .iter()
                .filter(|i| !removing.iter().any(|r| r.id == i.id))
                .max_by_key(|i| i.activated);

            list.push_str(&match (current, other) {
                (Some(current), _) => format!(
                    "\nwhat is kept is not the same as in {current}, so this is the only copy of it"
                ),
                (None, Some(other)) => format!(
                    "\nthis is the only copy of what is kept, use `stuva use {name}@{}` first to move it there",
                    other.version
                ),
                (None, None) => String::from("\nthis is the only copy of what is kept"),
            });
        }

        bail!(
            "{name} {version} has changed since it was installed, use --force to remove it anyway:{list}"
        );
    }

    /// The prefixes of a package, and whether those of Wine, Proton and its own
    /// scripts are there, which they are once they have been used.
    pub async fn prefix(&self, name: &str) -> Result<(Prefix, [bool; 3])> {
        let prefix = self.dirs.prefix(name);
        let fs = self.fs.clone();

        run_blocking(move || {
            let there = [&prefix.wine, &prefix.proton, &prefix.scripts]
                .map(|path| fs.canonicalize(path).is_ok());
            Ok((prefix, there))
        })
        .await
    }

    /// Remove all but the last few installs of each package, followed by the
    /// archives which there is no longer any reason to keep.
    pub async fn prune(&self, installs: Vec<Install>, force: bool) -> Pruned {
        let mut pruned = Pruned::default();

        for install in superseded(installs, self.config.keep_versions) {
            match self.remove_old(&install, force).await {
                Ok(size) => {
                    pruned.installs += 1;
                    pruned.unpacked = pruned.unpacked.saturating_add(size);
                }
                Err(e) => pruned.errors.push(e),
            }
        }

        match self.prune_cache().await {
            Ok(swept) => pruned.cached = swept,
            Err(e) => pruned.errors.push(e),
        }

        pruned
    }

    /// Remove an old install, regardless of if others can be.
    async fn remove_old(&self, install: &Install, force: bool) -> Result<u64> {
        let _guard = self.commit.lock().await;

        let task = self
            .check_removable(install, slice::from_ref(install), force)
            .await?;

        self.remove_install(install, task).await
    }

    /// Remove old installs of what was just updated. The updates are in place,
    /// so nothing that goes wrong here makes them fail.
    async fn prune_updated(&self, names: BTreeSet<String>) {
        let mut errors = Vec::new();

        match self.db.installs().await {
            Ok(mut installs) => {
                installs.retain(|i| names.contains(&i.name));
                let pruned = self.prune(installs, false).await;

                if pruned.installs > 0 {
                    tracing::info!("{}", pruned.freed());
                }

                errors.extend(pruned.errors);
            }
            Err(e) => errors.push(e),
        }

        for e in errors {
            tracing::warn!("could not clean up old installs, see `stuva prune`: {e:#}");
        }
    }

    /// Find everything that is different in an install.
    async fn compare(
        &self,
        install: &Install,
        rules: Rules,
        task: &Task,
    ) -> Result<(Vec<FileRow>, Vec<Difference>)> {
        let files = self.db.files(install.id).await?;
        let total = files.iter().map(|f| f.size).sum::<i64>();
        task.bytes("Checking", u64::try_from(total).unwrap_or_default());
        self.differences(install, rules, true, Some(task)).await
    }

    /// Check if anything has changed since it was installed, after correcting
    /// what is exposed if that has been moved.
    pub async fn verify(self: &Arc<Self>, installs: Vec<Install>) -> Result<Vec<Result<Verified>>> {
        let (mut stale, errors) = self.correct(&installs).await?;

        let mut owners = BTreeMap::<String, InstallId>::new();

        // These are the same for every install of a package, so only one of
        // them has them.
        for install in &installs {
            let id = owners.entry(install.name.clone()).or_insert(install.id);

            if install.active {
                *id = install.id;
            }
        }

        let installs = installs
            .into_iter()
            .map(|install| {
                let has_assets = owners.get(&install.name) == Some(&install.id);
                let stale = stale.remove(&install.id).unwrap_or_default();
                (has_assets, install, stale)
            })
            .collect();

        let mut results = self.parallel(installs, |app, (has_assets, install, stale)| async move {
            let task = app
                .ui
                .task("Checking", format!("{} {}", install.name, install.version));

            let rules = app.db.rules(&install.name).await?;
            let (files, differences) = app.compare(&install, rules, &task).await?;
            let [kept, ignored, _] = grouped(&differences, &files);

            let changes = differences
                .into_iter()
                .filter(|d| !d.is_kept() && d.decision != Some(Decision::Ignore))
                .map(|d| (d.path, d.change))
                .collect();

            let dir = app.exposes(&install).await?;

            // Otherwise it is as if everything else in it was missing as well.
            let current = match app.current(&install).await? {
                Some((path, _, false)) => {
                    let Install { name, version, .. } = &install;

                    tracing::info!(
                        "{name}: use `stuva use {name}@{version}` to restore what it is run from"
                    );
                    Some(path)
                }
                _ => None,
            };

            let exposed = app.db.exposed(install.id).await?;
            let (fs, dirs) = (app.fs.clone(), app.dirs.clone());

            // Those of the package, and others that it uses.
            let assets = if has_assets {
                let entrypoints = app.db.entrypoints(&install.name).await?;
                let used = entrypoints.icons().map(|asset| asset.id).collect::<Vec<_>>();
                let mut assets = app.db.assets().await?;

                assets.retain(|asset| {
                    asset.is_in(Some(&install.name)) || used.contains(&asset.id)
                });
                assets
            } else {
                Vec::new()
            };

            let links = run_blocking(move || {
                let mut changed = Vec::new();

                if let Some(current) = current {
                    changed.push((fate(&*fs, &current), path_text(&current)?));
                }

                changed.extend(
                    exposed
                        .into_iter()
                        .filter(|placed| !expose::intact(&*fs, &dirs, &dir, placed))
                        .map(|placed| (fate(&*fs, Path::new(&placed.path)), placed.path)),
                );

                // Several of them can have the same file.
                let assets = assets
                    .iter()
                    .filter(|asset| !stored::intact(&*fs, &dirs, asset))
                    .map(|asset| {
                        let path = dirs.asset(asset);
                        Ok((fate(&*fs, &path), path_text(&path)?))
                    })
                    .collect::<Result<BTreeSet<_>>>()?;

                changed.extend(assets);

                let stale = stale.into_iter().map(|path| ("stale", path));
                changed.extend(stale);
                Ok(changed)
            })
            .await?;

            Ok(Verified {
                install,
                changes,
                kept,
                ignored,
                links,
            })
        })
        .await?;

        results.extend(errors.into_iter().map(Err));
        Ok(results)
    }

    /// Look for newer versions of what is installed. Packages which are not
    /// from GitHub are skipped.
    pub async fn outdated(
        self: &Arc<Self>,
        installs: Vec<Install>,
        prereleases: bool,
    ) -> Result<Vec<Result<Update>>> {
        let mut newest = BTreeMap::<String, Install>::new();

        for install in installs {
            let newer = newest.get(&install.name).is_none_or(|other| {
                version::compare(&install.version, &other.version)
                    // There is no telling, so go by what was installed last.
                    .is_none_or(|ordering| ordering.is_gt())
            });

            if newer {
                newest.insert(install.name.clone(), install);
            }
        }

        let results = self
            .parallel(newest.into_values().collect(), |app, install| async move {
                let task = app.ui.task("Looking up", install.name.as_str());
                let result = app.outdated_one(&install, prereleases).await;
                drop(task);
                result.with_context(|| format!("could not look for updates to {}", install.name))
            })
            .await?;

        Ok(results.into_iter().filter_map(Result::transpose).collect())
    }

    async fn outdated_one(&self, install: &Install, prereleases: bool) -> Result<Option<Update>> {
        let (Some(repo), Some(tag)) = (&install.repo, &install.tag) else {
            tracing::debug!("{} is not from GitHub", install.name);
            return Ok(None);
        };

        if !Tag::parse(tag).versioned {
            tracing::info!(
                "can't tell if there is anything newer than {} {}, since it is not a version",
                install.name,
                install.version
            );
            return Ok(None);
        }

        let releases = self.github.releases(repo).await?;

        let policy = self.db.policy(&install.name).await?;
        let target = self.target(policy.platform);
        let mut unfit = None;

        let options = Options {
            asset: policy.asset.clone(),
            previous: Some(install.clone()),
            ..Options::default()
        };

        for release in github::newer_matching(
            &releases,
            tag,
            &install.version,
            prereleases,
            policy.release.as_deref(),
        ) {
            let what = format!("{} of {repo}", release.tag_name);
            let (fits, chosen) = self.fits(release, &target, policy.recipe.as_ref()).await?;

            let mut matched = fits.iter().filter(|(_, fit)| fit.is_match()).peekable();

            if matched.peek().is_some() {
                // A recipe can match by a package alone, which is not used to
                // update an archive.
                let only_packages = options.pick().only_archives()
                    && matched.all(|(recipe, _)| {
                        let files = recipe.files(release);
                        files
                            .is_some_and(|files| files.assets.iter().all(github::Asset::is_package))
                    });

                if only_packages && let Err(e) = self.pick(release, &options, policy.platform) {
                    tracing::debug!("skipping {what}: {e:#}");
                    continue;
                }
            } else {
                if chosen && let Some((recipe, fit)) = fits.first() {
                    unfit.get_or_insert_with(|| mismatch(recipe, &what, fit));
                    continue;
                }

                // What is there is not all that there usually is, so it is not
                // something to install on its own.
                let partial = fits.iter().find(|(recipe, fit)| {
                    fit.is_close()
                        && github::earlier(&releases, release)
                            .into_iter()
                            .any(|earlier| matches_release(recipe, earlier, &target))
                });

                if let Some((recipe, fit)) = partial {
                    tracing::info!(
                        "skipping {what} by the recipe {}, since {}",
                        recipe.name,
                        fit.reason()
                    );
                    continue;
                }

                // Files are often added some time after the release itself is
                // made.
                if let Err(e) = self.pick(release, &options, policy.platform) {
                    tracing::debug!("skipping {what}: {e:#}");
                    continue;
                }
            }

            return Ok(Some(Update {
                install: install.clone(),
                version: Tag::parse(&release.tag_name).version,
                release: release.clone(),
            }));
        }

        match unfit {
            Some(e) => Err(e),
            None => Ok(None),
        }
    }

    /// Install updates. What the user has decided on is only allowed to disappear
    /// if it is in `allow_missing`.
    pub async fn update(
        self: &Arc<Self>,
        updates: Vec<Update>,
        allow_missing: &[String],
    ) -> Result<Vec<Result<()>>> {
        let names = updates
            .iter()
            .map(|update| update.install.name.clone())
            .collect::<Vec<_>>();

        let results = self
            .parallel(updates, |app, update| {
                let options = Options {
                    previous: Some(update.install.clone()),
                    allow_missing: allow_missing.to_vec(),
                    ..Options::default()
                };

                async move {
                    let name = update.install.name.clone();
                    let task = app.ui.task("Resolving", name.as_str());

                    let result = async {
                        let policy = app.db.policy(&update.install.name).await?;
                        let options = Options {
                            asset: policy.asset.clone(),
                            ..options
                        };
                        let repo = update.install.repo.clone().unwrap_or_default();
                        let resolved = app
                            .resolve_release(
                                repo,
                                update.release,
                                &options,
                                policy.platform,
                                policy.recipe,
                                false,
                                policy.asset,
                                policy.release,
                                &task,
                            )
                            .await?;
                        app.install_resolved(resolved, &options, &task).await
                    }
                    .await
                    .with_context(|| format!("could not update {name}"));

                    if result.is_err() {
                        task.failed(format!("Failed to update {name}"));
                    }

                    result
                }
            })
            .await?;

        let updated = names
            .into_iter()
            .zip(&results)
            .filter(|(_, result)| result.is_ok())
            .map(|(name, _)| name)
            .collect();

        self.prune_updated(updated).await;
        Ok(results)
    }

    /// Remove the archives that there is no longer any reason to keep.
    async fn prune_cache(&self) -> Result<Swept> {
        let used = self.used.lock().await;
        let swept = self.cache.prune(self.config.keep_archives, &used).await?;

        if !swept.files.is_empty() {
            tracing::debug!("{}", swept.describe());
        }

        Ok(swept)
    }

    /// Remove every archive from the cache.
    pub async fn clear_cache(&self) -> Result<Swept> {
        self.cache.clear().await
    }

    /// Tell what was removed from the cache.
    pub fn tell_swept(&self, swept: &Swept) {
        let removed = swept.files.iter().cloned().map(Removed::File).collect();

        let edits = Edits {
            removed,
            ..Edits::default()
        };

        self.ui.done_with(swept.describe(), edits.describe());
    }
}

/// What to run on, depending on if it is to be changed.
struct Rehearsal {
    fs: Arc<dyn Filesystem>,
    dry: Option<StagedFs>,
    locked: Option<Lock>,
}

impl Rehearsal {
    /// Run on top of `fs` without changing it. What is there is locked right
    /// away, since it is copied before anything is done.
    async fn new(fs: &Arc<dyn Filesystem>, dirs: &Dirs) -> Result<Self> {
        let staged = StagedFs::new(fs.clone());
        let (fs, path) = (fs.clone(), dirs.lock.clone());

        let locked = run_blocking(move || {
            let context = || format!("reading {}", path.display());

            // Locking it creates the file. Nothing else can have been running if
            // that is missing.
            match optional(fs.metadata(&path)).with_context(context)? {
                Some(..) => take_lock(&*fs, &path).map(Some),
                None => Ok(None),
            }
        })
        .await?;

        Ok(Self {
            fs: Arc::new(staged.clone()),
            dry: Some(staged),
            locked,
        })
    }
}

async fn has_database(fs: &Arc<dyn Filesystem>, dirs: &Dirs) -> Result<bool> {
    let (fs, path) = (fs.clone(), dirs.database.clone());

    run_blocking(move || {
        let found = optional(fs.metadata(&path));
        let found = found.with_context(|| format!("reading {}", path.display()))?;
        Ok(found.is_some())
    })
    .await
}

fn take_lock(fs: &dyn Filesystem, path: &Path) -> Result<Lock> {
    let context = || format!("locking {}", path.display());

    if let Some(lock) = fs.try_lock(path).with_context(context)? {
        return Ok(lock);
    }

    tracing::info!("waiting for another stuva to finish");
    fs.lock(path).with_context(context)
}

/// How many files or directories are told about at once.
const SHOWN: usize = 10;

/// What happened to something which is not as it was made.
fn fate(fs: &dyn Filesystem, path: &Path) -> &'static str {
    match optional(fs.metadata(path)) {
        Ok(None) => "missing",
        _ => "replaced",
    }
}

/// Put back installs which were being replaced when stuva was interrupted, if
/// there is nothing instead of them. What is kept is in there.
fn recover(fs: &dyn Filesystem, staging: &Path) -> Result<()> {
    let entries = |dir: &Path| {
        let entries =
            optional(fs.read_dir(dir)).with_context(|| format!("reading {}", dir.display()))?;
        anyhow::Ok(entries.unwrap_or_default())
    };

    let Some(packages) = staging.parent() else {
        return Ok(());
    };

    for replaced in entries(staging)? {
        let name = replaced.path.file_name().and_then(|name| name.to_str());

        if replaced.kind != Kind::Dir || !name.is_some_and(|name| name.starts_with(REPLACED)) {
            continue;
        }

        for package in entries(&replaced.path)? {
            for install in entries(&package.path)? {
                let path = install.path.strip_prefix(&replaced.path)?;
                let path = packages.join(path);

                if optional(fs.metadata(&path))
                    .with_context(|| format!("reading {}", path.display()))?
                    .is_some()
                {
                    continue;
                }

                if let Some(parent) = path.parent() {
                    fs.create_dir_all(parent)
                        .with_context(|| format!("creating {}", parent.display()))?;
                }

                fs.rename(&install.path, &path)
                    .with_context(|| format!("putting back {}", path.display()))?;
            }
        }
    }

    Ok(())
}

/// Undo having carried something over, which does not lose anything if it
/// fails.
fn undo(fs: &dyn Filesystem, carried: Carried) {
    if let Err(e) = carried.undo(fs) {
        tracing::warn!("could not undo what was carried over to another install: {e:#}");
    }
}

/// Group what is kept, what is ignored and what is undecided.
fn grouped(differences: &[Difference], files: &[FileRow]) -> [Vec<Group>; 3] {
    let of = |f: fn(&Difference) -> bool| {
        let found = differences.iter().filter(|difference| f(difference));
        kept::group(found.map(|difference| difference.path.as_str()), files)
    };

    [
        of(Difference::is_kept),
        of(|difference| difference.decision == Some(Decision::Ignore)),
        of(Difference::is_undecided),
    ]
}

/// List a few groups on a single line.
fn list(groups: &[Group]) -> String {
    let groups = groups.iter().map(Group::describe).collect::<Vec<_>>();
    summarize(&groups)
}

/// Where a file in a release is.
fn locate(asset: &github::Asset) -> Result<Location> {
    let url = Url::parse(&asset.browser_download_url)
        .with_context(|| format!("GitHub has an invalid URL for {}", asset.name))?;

    Ok(Location::Url(url, asset.sha256()))
}

/// Whether everything that is needed regardless of the strategy is known, so
/// that there is a point in asking about the rest.
fn is_complete(identity: &Identity, tree: &Tree) -> bool {
    identity.name.is_some() && identity.version.is_some() && tree.rejected.is_empty()
}

fn matches_release(recipe: &Recipe, release: &github::Release, target: &Host) -> bool {
    recipe
        .in_release(release, target)
        .is_some_and(|fit| fit.is_match())
}

/// A recipe which the user has chosen does not match.
fn mismatch(recipe: &Recipe, what: &str, fit: &Fit) -> anyhow::Error {
    anyhow!(
        "the recipe {} does not match {what}, since {}; install it with another --recipe, or with --recipe none to not use any",
        recipe.name,
        fit.reason()
    )
}

/// Format a list of candidate executable paths for error messages.
fn format_programs(found: &[String]) -> String {
    const SHOWN: usize = 20;

    if found.is_empty() {
        return String::from(", and nothing in it looks like a program");
    }

    let more = found.len().saturating_sub(SHOWN);
    let mut out = String::from(", these look like programs:");

    for path in found.iter().take(SHOWN) {
        out.push_str(&format!("\n  {path}"));
    }

    if more > 0 {
        out.push_str(&format!("\n  … and {more} more"));
    }

    out
}

/// Make sure that something can be run by a name.
fn check_name(name: &str, option: &str) -> Result<()> {
    if identify::clean(name).as_deref() != Some(name) {
        bail!("{name} can't be the name of a program, use {option} with another one");
    }

    Ok(())
}

/// Whether a name is that of something which an install exposes on its own, and
/// that the user has not decided anything about.
fn is_automatic(entrypoints: &Entrypoints, policy: &Policy, planned: &[Link], name: &str) -> bool {
    !policy.stow
        && entrypoints.origin(name) == Origin::Automatic
        && !entrypoints.removed.contains(name)
        && !entrypoints.modified.iter().any(|e| e.automatic == name)
        && planned
            .iter()
            .any(|link| link.area == Area::Bin && link.dest == name)
}

/// Make sure that the user has agreed to losing everything they have decided
/// on that is missing. Returns what to forget about because of it.
fn agreed(name: &str, version: &str, missing: &[Missing], allowed: &[String]) -> Result<Changes> {
    if !missing.iter().all(|m| allowed.contains(&m.name)) {
        let list = missing
            .iter()
            .map(|Missing { name, reason, .. }| format!("\n  {name}: {reason}"))
            .collect::<String>();

        let options = missing
            .iter()
            .map(|missing| format!(" --allow-missing {}", missing.name))
            .collect::<String>();

        bail!(
            "these entrypoints would disappear with {name} {version}:{list}\nuse{options} to go on without them, and add them again if they are somewhere else"
        );
    }

    let mut changes = Changes::default();

    for Missing {
        name, automatic, ..
    } in missing
    {
        match automatic {
            Some(automatic) => changes.reset.push(automatic.clone()),
            None => changes.forget.push(name.clone()),
        }
    }

    Ok(changes)
}

/// Tell about what was decided on that is gone.
fn forgotten(package: &str, missing: &[Missing]) {
    for Missing {
        name,
        automatic,
        reason,
    } in missing
    {
        match automatic {
            Some(..) => {
                tracing::info!("{package}: the changes to {name} are gone, since {reason}");
            }
            None => tracing::info!("{package}: the entrypoint {name} is gone, since {reason}"),
        }
    }
}

/// Warn about what the user has told about files which makes no difference to
/// an install.
fn unused(package: &str, version: &str, automatic: &Applied) {
    for Unused {
        classification,
        reason,
        ..
    } in &automatic.unused
    {
        tracing::warn!(
            "{package}: {} as {} makes no difference to {version}, since {reason}",
            classification.path,
            classification.describe()
        );
    }
}

/// Do something which blocks, while counting progress towards a task.
async fn counted<T>(
    task: &Task,
    f: impl FnOnce(&dyn Fn(u64)) -> Result<T> + Send + 'static,
) -> Result<T>
where
    T: Send + 'static,
{
    let counter = task.counter();
    run_blocking(move || f(&|n| counter.advance(n))).await
}

/// Move `new` to `to`, moving anything there to `aside`. Returns whether there
/// was something.
fn swap(fs: &dyn Filesystem, new: &Path, to: &Path, aside: &Path) -> Result<bool> {
    let context = || format!("creating {}", to.display());

    for parent in [aside, to].into_iter().filter_map(Path::parent) {
        fs.create_dir_all(parent).with_context(context)?;
    }

    let result = optional(fs.rename(to, aside))
        .with_context(|| format!("moving {}", to.display()))
        .and_then(|replaced| {
            let replaced = replaced.is_some();

            if let Err(e) = fs.rename(new, to) {
                if replaced {
                    _ = fs.rename(aside, to);
                }

                return Err(e).with_context(context);
            }

            Ok(replaced)
        });

    // Only succeeds if there are no other installs.
    if result.is_err()
        && let Some(parent) = to.parent()
    {
        _ = fs.remove_dir(parent);
    }

    result
}

/// Remove a directory, which might not be there.
fn remove_dir(fs: &dyn Filesystem, path: &Path) -> Result<()> {
    optional(fs.remove_dir_all(path)).with_context(|| format!("removing {}", path.display()))?;
    Ok(())
}

/// The size of every file in some directories, which might not be there. One
/// that has several names is only counted once.
fn dir_size(fs: &dyn Filesystem, paths: &[&Path]) -> Result<u64> {
    let mut size = 0u64;
    let mut seen = HashSet::new();
    let mut queue = paths
        .iter()
        .copied()
        .map(Path::to_owned)
        .collect::<Vec<_>>();

    while let Some(next) = queue.pop() {
        let context = || format!("reading {}", next.display());

        for entry in optional(fs.read_dir(&next))
            .with_context(context)?
            .unwrap_or_default()
        {
            match entry.kind {
                Kind::Dir => queue.push(entry.path),
                Kind::File => {
                    let metadata = fs.metadata(&entry.path).with_context(context)?;

                    if seen.insert(metadata.id) {
                        size = size.saturating_add(metadata.size);
                    }
                }
                Kind::Symlink | Kind::Other => {}
            }
        }
    }

    Ok(size)
}

/// Find the installs which are not among the last `keep` of their package to
/// have been used. The active one always is.
fn superseded(mut installs: Vec<Install>, keep: NonZeroUsize) -> Vec<Install> {
    let mut seen = HashMap::<String, usize>::new();
    installs.sort_by_key(|i| Reverse((i.active, i.activated)));

    installs.retain(|i| {
        let seen = seen.entry(i.name.clone()).or_default();
        *seen += 1;
        *seen > keep.get()
    });

    installs.sort_by(|a, b| (&a.name, a.activated).cmp(&(&b.name, b.activated)));
    installs
}

/// Remove the directory of an install.
fn remove_unpacked(fs: &dyn Filesystem, dir: &Path) -> Result<()> {
    remove_dir(fs, dir)?;

    // Only succeeds if there are no other installs.
    if let Some(parent) = dir.parent() {
        _ = fs.remove_dir(parent);
    }

    Ok(())
}

/// Remove the Wine prefixes of a package, if there are any. Returns a
/// description of what was removed.
///
/// These have links to the rest of the system in them, none of which are
/// followed.
fn remove_prefix(fs: &dyn Filesystem, dir: &Path) -> Result<Option<String>> {
    let context = || format!("removing {}", dir.display());

    let Some(metadata) = optional(fs.metadata(dir)).with_context(context)? else {
        return Ok(None);
    };

    // Somebody has moved it elsewhere.
    if metadata.kind == Kind::Symlink {
        let target = fs.read_link(dir).with_context(context)?;
        fs.remove_file(dir).with_context(context)?;

        return Ok(Some(format!(
            ", but not its Wine prefix which is a link to {}",
            target.display()
        )));
    }

    fs.remove_dir_all(dir).with_context(context)?;
    Ok(Some(format!(" and its Wine prefix in {}", dir.display())))
}

fn path_text(path: &Path) -> Result<String> {
    path.to_str()
        .map(str::to_owned)
        .ok_or_else(|| anyhow!("{} is not valid unicode", path.display()))
}

/// Normalize a path which is given as one inside of the package `name`.
pub fn inside(name: &str, text: &str) -> Result<String> {
    confine(RelativePath::new(""), text)
        .map(RelativePathBuf::into_string)
        .filter(|path| !path.is_empty())
        .with_context(|| format!("{text} has to be a path inside of {name}, relative to it"))
}

/// Parse `<name>[@<version>]`.
pub fn parse_spec(spec: &str) -> Result<(String, Option<String>)> {
    let (name, version) = match spec.split_once('@') {
        Some((name, version)) => (name, Some(version)),
        None => (spec, None),
    };

    let name = identify::clean_name(name).filter(|clean| clean.eq_ignore_ascii_case(name));
    let valid = version.is_none_or(|v| identify::clean(v).as_deref() == Some(v));

    match name {
        Some(name) if valid => Ok((name, version.map(str::to_owned))),
        _ => bail!("expected <name> or <name>@<version>, but got {spec}"),
    }
}

/// Find the name of the package that is meant by `name`. Its own name goes
/// before that of the repository it came from.
fn installed_name<'a>(installs: &'a [Install], name: &str) -> Result<&'a str> {
    if let Some(install) = installs.iter().find(|i| i.name == name) {
        return Ok(&install.name);
    }

    let names = installs
        .iter()
        .filter(|i| i.is_from(name))
        .map(|i| i.name.as_str())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect::<Vec<_>>();

    match names.as_slice() {
        [] => bail!("{name} is not installed"),
        [name] => Ok(name),
        _ => bail!(
            "{name} is the repository of several packages, use the name of one of them instead: {}",
            names.join(", ")
        ),
    }
}

fn versions_text(installs: &[Install]) -> String {
    installs
        .iter()
        .map(|i| i.version.as_str())
        .collect::<Vec<_>>()
        .join(", ")
}

/// List a few of the commands that were installed.
fn summarize(commands: &[String]) -> String {
    const SHOWN: usize = 5;

    let mut out = commands
        .iter()
        .take(SHOWN)
        .map(String::as_str)
        .collect::<Vec<_>>()
        .join(", ");

    if let Some(more @ 1..) = commands.len().checked_sub(SHOWN) {
        out.push_str(&format!(" and {more} more"));
    }

    out
}

#[cfg(test)]
mod tests {
    use super::parse_spec;

    #[test]
    fn specs() {
        assert_eq!(parse_spec("A").unwrap(), (String::from("a"), None));
        assert_eq!(
            parse_spec("a@1.0").unwrap(),
            (String::from("a"), Some(String::from("1.0")))
        );

        for invalid in ["", "@1", "a@", "a/b", "../a", "a@../b", ".."] {
            assert!(parse_spec(invalid).is_err(), "{invalid}");
        }
    }
}
