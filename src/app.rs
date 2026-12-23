//! What stuva does, behind its command line.

pub mod assets;
pub mod capabilities;
mod classify;
mod current;
mod editor;
mod files;
mod icon;
mod inspect;
mod moved;
mod recipes;
mod rename;
mod staging;
mod wine;

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::mem;
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};
use std::slice;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use because::Context as _;
use fanfare::Scope;
use relative_path::{RelativePath, RelativePathBuf};
use reqwest::Url;
use terrarium::{Filesystem, Kind, Lock, Staged};
use tokio::sync::{Mutex, OnceCell};

use self::capabilities::AllTouched;
use self::current::{Replaced, Target};
use self::staging::{Changing, Prepared, unheard};

use crate::archive::{Archive, Selection};
use crate::assets::{self as stored, Asset, Picked};
use crate::blocking::run_blocking;
use crate::cache::{Cache, Cached, Expected, Swept};
use crate::checksums::{self, Checksum};
use crate::classify::chosen::{Applied, Resolved as Classes, Unused};
use crate::config::Config;
use crate::current::{How, Snapshot};
use crate::db::{Changes, Db, FileRow, Install, InstallId, NewInstall, Placed, Policy};
use crate::dirs::{Dirs, Prefix};
use crate::edit::{self, Edits, FileEdit, Removed};
use crate::entry::{
    self, Choices, Entrypoint, Entrypoints, Exposure, File, Missing, Modified, Names, Origin,
    Wanted,
};
use crate::error::{Command, Error, Message, Result, fail};
use crate::expose::{self, Occupant, Ready, argument};
use crate::fs::optional;
use crate::github::{self, Github, Pick};
use crate::hint::{self, hint};
use crate::icon::find::is_image;
use crate::identify::{self, Evidence, Found, Identity, Tag};
use crate::kept::{
    self, Carried, Coming, Conflict, Decision, Difference, Found as Where, Group, Place as Dir,
    Rules,
};
use crate::platform::{Host, Platform};
use crate::recipe::{Covers, Heuristics};
use crate::report::{self, Inspection};
use crate::source::{self, Source};
use crate::strategy::{self, Area, Link, LinkKind, Outcome, Plan};
use crate::system::{Editor, Env, Runner, Stdin, System};
use crate::tell::{self, Progress, Telling, Told, counted};
use crate::tree::{NodeKind, Tree, confine};
use crate::ui::{self, Theme};
use crate::unpack::{self, Change};
use crate::version;
use crate::wine::Used;

/// The directory which archives are unpacked to before they are moved in
/// place. Names of packages can't start with a dot.
const STAGING: &str = ".staging";

/// How large a file with checksums can be.
const CHECKSUMS: u64 = 1 << 20;

/// What an install that is being replaced is in, inside of [`STAGING`]. Below
/// it is the name of the package and then the version.
const REPLACED: &str = "replaced-";

/// What is before the number of the install that was replaced in that.
const RECORDED: char = '.';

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
    /// Whether the command that is run has no options for any of this.
    pub bare: bool,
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
    }

    fn pick(&self) -> Pick<'_> {
        let previous = self.previous.as_ref();

        Pick {
            filter: self.asset.as_deref(),
            previous: previous.and_then(|i| Some((i.asset.as_deref()?, i.version.as_str()))),
            instead: None,
        }
    }

    /// What has the options of `stuva install`, which is `command` unless that
    /// is what is run.
    fn command(&self, command: impl FnOnce() -> String) -> Command {
        match self.bare || self.previous.is_some() {
            true => Command::Other(command().into()),
            false => Command::This,
        }
    }
}

/// Whether to replace what is in the way.
#[derive(Debug, Clone)]
enum Force {
    Yes,
    /// What to run to have it replaced.
    No(Command),
    /// Something is being installed, which it is regardless of what is in the
    /// way. What can't be exposed because of that is left out.
    Install {
        /// Whether to replace what can be.
        replace: bool,
        /// What to run to have it replaced.
        command: Command,
    },
}

/// Something that is in the way of what is exposed.
struct InTheWay {
    link: Link,
    path: PathBuf,
    /// What it is about it that is a problem.
    what: String,
    /// Whether `--force` replaces it.
    replaceable: bool,
}

impl InTheWay {
    fn reason(&self) -> String {
        format!("{} {}", self.path.display(), self.what)
    }
}

impl Force {
    /// For what has no such option, but that only exposes an install which is in
    /// use or about to be, like `stuva use` does.
    fn with_use(install: &Install) -> Self {
        let Install { name, version, .. } = install;
        let spec = format!("{name}@{version}");
        Self::No(Command::Other(
            format!("stuva use {}", argument(&spec)).into(),
        ))
    }

    /// The same for something that is being installed.
    fn installing(self) -> Self {
        match self {
            Self::No(command) => Self::Install {
                replace: false,
                command,
            },
            force => force,
        }
    }

    fn replaces(&self) -> bool {
        matches!(self, Self::Yes | Self::Install { replace: true, .. })
    }

    fn command(&self) -> Option<&Command> {
        match self {
            Self::Yes => None,
            Self::No(command) | Self::Install { command, .. } => Some(command),
        }
    }
}

/// For what does have the option.
impl From<bool> for Force {
    fn from(force: bool) -> Self {
        match force {
            true => Self::Yes,
            false => Self::No(Command::This),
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
    Url(Url),
    File(PathBuf),
    /// A file in a release, and everything else that is in it.
    Release {
        url: Url,
        asset: github::Asset,
        others: Vec<github::Asset>,
    },
}

/// An archive which has been looked at.
struct Inspected {
    cached: Cached,
    resolved: Resolved,
    selection: Selection,
    inspection: Inspection,
    /// What has been decided before, and what has now.
    policies: (Policy, Policy),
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
    /// What is told once it is left for real.
    told: Told,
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
    /// What a strategy came up with for it.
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
    /// Environment variables to stop setting.
    pub unset_env: Vec<String>,
    /// Stop setting any environment variables.
    pub no_env: bool,
    /// The icon that was chosen.
    pub icon: Option<Picked>,
    /// Replace what is in the way.
    pub force: bool,
}

impl EditOptions {
    /// Whether there is nothing to change.
    pub fn is_empty(&self) -> bool {
        !(self.reset || self.no_wine || self.no_prefix || self.no_env)
            && self.unset_env.is_empty()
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

        if self.no_env {
            choices.env.clear();
        }

        for name in &self.unset_env {
            choices.env.remove(name);
        }

        choices.apply(self.choices.clone());
    }
}

/// Something that a package is run by.
pub struct Listed {
    pub package: String,
    /// The version in use, if there is one.
    pub version: Option<String>,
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
    pub errors: Vec<Error>,
}

impl Pruned {
    /// Describe how much space was freed.
    pub fn freed(&self) -> String {
        let total = ui::bytes(self.unpacked.saturating_add(self.cached.size));

        match self.cached.size {
            0 => format!("Freed {total}"),
            cached => format!("Freed {total}, {} of it in the cache", ui::bytes(cached)),
        }
    }
}

#[derive(Clone)]
pub struct App {
    pub config: Config,
    pub dirs: Dirs,
    /// What what is printed looks like.
    pub out_theme: Theme,
    pub telling: Telling,
    pub db: Db,
    pub host: Host,
    pub fs: Arc<Filesystem>,
    /// Set if nothing is to be changed, in which case this is what `fs` is and
    /// `db` is a copy.
    dry: Option<Staged>,
    cache: Cache,
    github: Github,
    heuristics: Arc<OnceCell<Arc<Heuristics>>>,
    runner: Arc<dyn Runner>,
    editor: Arc<dyn Editor>,
    stdin: Arc<dyn Stdin>,
    /// The packages that might not have the capabilities they should, see
    /// [`capabilities`].
    touched: Arc<Mutex<AllTouched>>,
    /// Held while changing what is installed.
    commit: Arc<Mutex<()>>,
    /// The URLs of archives which have been used. These are kept for now even
    /// if they were not installed, since that is likely to be tried again.
    used: Arc<Mutex<Vec<String>>>,
    staged: Arc<AtomicU64>,
    /// The lock if it already is held, see [`Self::lock`].
    locked: Arc<Mutex<Option<Lock>>>,
    /// What is about to be the default Wine instead of what is recorded.
    next_default_wine: Option<crate::wine::Runner>,
}

impl App {
    /// With a dry run nothing is changed apart from the cache, while everything
    /// looks like it is.
    pub async fn new(
        config: Config,
        dirs: Dirs,
        out_theme: Theme,
        system: &System,
        telling: Telling,
        scope: &Scope,
    ) -> Result<Self> {
        let client = crate::http::client(system.proxy)?;
        let archives = dirs.archives.clone();

        let Rehearsal { fs, dry, locked } = match telling.dry_run {
            true => Rehearsal::new(scope, &system.fs, &dirs).await?,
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
                    .with_context(|| Message::Creating {
                        path: packages.to_owned(),
                    })?;
                Ok(Host::current(&fs))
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

        // Most commands have no use for it, and `stuva login` replaces it.
        let saved_token =
            github::load_token(&system.fs, &dirs.github_token()).unwrap_or_else(|e| {
                tell::warn(
                    scope,
                    format_args!("could not use the saved GitHub token: {e:#}"),
                    &e,
                );

                None
            });

        Ok(Self {
            cache,
            github: Github::new(client, &config.github_api, &system.env, saved_token),
            fs,
            dry,
            host,
            config,
            dirs,
            out_theme,
            telling,
            db,
            heuristics: Arc::default(),
            runner: system.runner.clone(),
            editor: system.editor.clone(),
            stdin: system.stdin.clone(),
            touched: Arc::default(),
            commit: Arc::default(),
            used: Arc::default(),
            staged: Arc::default(),
            locked: Arc::new(Mutex::new(locked)),
            next_default_wine: None,
        })
    }

    /// What recipes tell about files, which are read once something needs them.
    pub async fn heuristics(&self) -> Result<&Arc<Heuristics>> {
        let load = || async { Ok(Arc::new(self.recipes().await?.heuristics())) };
        self.heuristics.get_or_try_init(load).await
    }

    /// Make sure that no other stuva is changing anything, for as long as the
    /// lock which is returned is kept around.
    pub async fn lock(&self, scope: &Scope) -> Result<Locked> {
        let fs = self.fs.clone();
        let path = self.dirs.lock.clone();
        let staging = self.dirs.packages.join(STAGING);
        let locked = self.locked.lock().await.take();
        let is_dry = self.dry.is_some();
        let waiting = scope.clone();

        let lock = run_blocking(move || {
            let lock = match locked {
                Some(lock) => Some(lock),
                // There was nothing to lock.
                None if is_dry => None,
                None => Some(take_lock(&fs, &path, || waiting.note(WAITING))?),
            };

            // Anything there is from a stuva which did not get to finish.
            recover(&fs, &staging)?;
            Ok(Locked { _lock: lock })
        })
        .await?;

        let mut broken = self.recover_renames().await?;
        broken.extend(self.recover_replaced().await?);
        broken.extend(self.recover_switches(scope).await?);

        let fs = self.fs.clone();
        let staging = self.dirs.packages.join(STAGING);
        run_blocking(move || remove_dir(&fs, &staging)).await?;

        broken.extend(self.rename_unpacked().await?);
        broken.sort();
        broken.dedup();

        for name in broken {
            self.repair(scope, &name).await;
        }

        Ok(lock)
    }

    /// Put back what was being replaced by another of the same version, if that was
    /// interrupted after both had been moved but before it was recorded. What has
    /// been saved in the new one until now is moved along. Returns the packages
    /// that have to be exposed again.
    async fn recover_replaced(&self) -> Result<Vec<String>> {
        let packages = self.dirs.packages.clone();
        let staging = packages.join(STAGING);
        let installs = self.db.installs().await?;

        let found = {
            let (fs, staging) = (self.fs.clone(), staging.clone());

            run_blocking(move || {
                let entries = optional(crate::fs::read_dir(&fs, &staging)).with_context(|| {
                    Message::Reading {
                        path: staging.clone(),
                    }
                })?;

                let mut found = Vec::new();

                for entry in entries.unwrap_or_default() {
                    let name = entry.path.file_name().and_then(|name| name.to_str());
                    let name = name.and_then(|name| name.strip_prefix(REPLACED));

                    let Some((_, id)) = name.and_then(|name| name.split_once(RECORDED)) else {
                        continue;
                    };

                    let Some(install) = installs.iter().find(|i| i.id.to_string() == id) else {
                        continue;
                    };

                    let aside = entry.path.join(&install.name).join(&install.version);
                    let found_there = optional(fs.symlink_metadata(&aside));

                    if found_there
                        .with_context(|| Message::Reading {
                            path: aside.clone(),
                        })?
                        .is_some()
                    {
                        found.push((install.name.clone(), install.version.clone(), aside));
                    }
                }

                Ok(found)
            })
            .await?
        };

        let mut broken = Vec::new();

        for (name, version, aside) in found {
            let rules = self.db.rules(&name).await?;
            let dir = packages.join(&name).join(&version);
            let undone = staging.join(format!("undone-{}", self.stage()));
            let temporary = staging.join(format!("saved-{}", self.stage()));
            let fs = self.fs.clone();

            run_blocking(move || {
                let is_kept = |path: &Path| {
                    path.to_str()
                        .is_some_and(|path| rules.decide(path) == Some(Decision::Keep))
                };

                crate::current::rescue_replaced(&fs, &dir, &aside, &is_kept, &temporary)?;
                remove_dir(&fs, &undone)?;

                for (from, to) in [(&dir, &undone), (&aside, &dir)] {
                    fs.rename(from, to)
                        .with_context(|| Message::PuttingBackAt { path: dir.clone() })?;
                }

                Ok(())
            })
            .await?;

            broken.push(name);
        }

        Ok(broken)
    }

    /// A number that nothing else in the staging area has.
    fn stage(&self) -> u64 {
        self.staged.fetch_add(1, Ordering::Relaxed)
    }

    /// Tell that something is done.
    pub(crate) fn done(&self, scope: &Scope, text: impl Into<String>) {
        self.telling.done(scope, text);
    }

    /// Tell that something is done, followed by the details of it.
    pub(crate) fn done_with(&self, scope: &Scope, text: impl Into<String>, details: Vec<ui::Line>) {
        self.telling.done_with(scope, text, details);
    }

    /// Do something for each item at the same time, up to the configured
    /// limit, each as a task of a group named `name`. The results are in the
    /// same order as the items, with `None` for those which did not go well,
    /// which has been shown with their tasks.
    async fn parallel<T, O, F>(
        &self,
        scope: &Scope,
        name: &str,
        items: Vec<(String, T)>,
        f: impl Fn(Scope, T) -> F,
    ) -> Vec<Option<O>>
    where
        F: Future<Output = Result<O>>,
    {
        if items.is_empty() {
            return Vec::new();
        }

        let outcomes = scope
            .parallel(name)
            .at_once(self.config.parallel.get())
            .run_async(items, f)
            .await;

        outcomes
            .into_iter()
            .map(|outcome| match outcome {
                fanfare::Outcome::Ok(value) => Some(value),
                _ => None,
            })
            .collect()
    }

    /// Install from any number of sources.
    pub async fn install(
        &self,
        scope: &Scope,
        sources: Vec<(String, Source)>,
        options: Options,
    ) -> Result<Vec<Option<()>>> {
        let results = self
            .parallel(scope, "install", sources, |scope, source| {
                let options = options.clone();

                async move {
                    tell::phase(&scope, "resolving");
                    self.install_one(source, &options, &scope).await
                }
            })
            .await;

        // By now everything is installed, which this makes no difference to.
        if let Err(e) = self.prune_cache().await {
            tell::warn(
                scope,
                format_args!("could not remove old archives from the cache: {e:#}"),
                &e,
            );
        }

        Ok(results)
    }

    async fn install_one(&self, source: Source, options: &Options, scope: &Scope) -> Result<()> {
        let resolved = self.resolve(source, options, scope).await?;
        self.install_resolved(resolved, options, scope).await
    }

    /// The command which installs what is being installed, for options to be added
    /// to.
    fn install_command(
        &self,
        resolved: &Resolved,
        identity: &Identity,
        cached: &Cached,
        options: &Options,
    ) -> String {
        let mut command = match (&identity.name, &identity.version) {
            (Some(name), Some(version)) => {
                let origin = hint::Origin {
                    name: &name.value,
                    version: &version.value,
                    url: &cached.row.url,
                    repo: resolved.repo.as_deref(),
                    tag: resolved.tag.as_deref(),
                    asset: resolved.asset.as_deref(),
                };

                hint::install(origin, &self.host, true)
            }
            _ => match (&resolved.repo, &resolved.tag) {
                (Some(repo), Some(tag)) => install_release(repo, tag),
                _ => format!("stuva install {}", hint::source(&cached.row.url)),
            },
        };

        // What was picked does not have to be what would be.
        if options.pick
            && let Some(pattern) = &resolved.asset_pattern
            && !command.contains(" --asset ")
        {
            command.push_str(&format!(" --asset {}", argument(pattern)));
        }

        command
    }

    async fn install_resolved(
        &self,
        resolved: Resolved,
        options: &Options,
        scope: &Scope,
    ) -> Result<()> {
        let inspected = self.inspect_resolved(resolved, options, scope).await?;

        let Inspected {
            cached,
            resolved,
            selection,
            inspection,
            policies: (before, policy),
            coming,
        } = inspected;

        let command = options
            .command(|| self.install_command(&resolved, &inspection.identity, &cached, options));

        if !inspection.is_installable() {
            let (description, hints) = inspection.describe(&self.dirs);
            fail!(Message::UnknownArchive {
                description,
                hints,
                command
            });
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
            mut exposure,
            ..
        } = inspection
        else {
            fail!(Message::NotInstallable);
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
            plan.hints.clear();
        }

        // Unlike what is missing from what was unpacked.
        plan.notes.extend(tree.note());

        let installed = self.db.installs_of(&name).await?;

        self.check_source(&name, &resolved.repo, options, &command)
            .await?;

        let same = installed
            .iter()
            .find(|i| i.version == version && !options.force);

        if same.is_some_and(|same| same.sha256 != cached.row.sha256) {
            fail!(Message::OtherArchive {
                name,
                version,
                command
            });
        }

        // Another one out of the same bundle has the same name and version.
        if let Some(same) = same
            && selection.is_part()
        {
            let files = self.db.files(same.id).await?;
            let (fs, path) = (self.fs.clone(), cached.path.clone());
            let progress = Progress::bytes(scope, "comparing", Some(tree.size()));

            let (is_same, scanned) = counted(&progress, move |progress| {
                let is_same = unpack::has_files(&fs, selection, &path, &tree, &files, progress)?;
                Ok((is_same, tree))
            })
            .await?;

            tree = scanned;

            if !is_same {
                fail!(Message::OtherInBundle {
                    name,
                    version,
                    command
                });
            }
        }

        // An update does have the option for this.
        let allows = match options.previous {
            Some(..) => Command::This,
            None => command.clone(),
        };

        let place = Place {
            name: &name,
            version: &version,
            policy: &policy,
            contents: Contents::Archive(&tree, &coming),
        };

        let added = self
            .add_wanted(&place, &plan.links, options, &mut exposure, scope)
            .await?;

        if let Some(same) = same {
            // This is not where to find out that somebody has removed it.
            for Entrypoint { path, .. } in &added {
                let there = match coming.find(path) {
                    Where::Carried(file) => file.is_some(),
                    Where::At(path) => self.file(same, &path).await?.is_some(),
                };

                if !there {
                    fail!(Message::MissingFile {
                        path: path.clone(),
                        name,
                        version
                    });
                }
            }

            let names = added
                .iter()
                .map(|entry| entry.name.clone())
                .collect::<Vec<_>>();

            if policy != before || !added.is_empty() {
                let missing = &exposure.missing;
                let mut changes = agreed(&name, &version, missing, &options.allow_missing, allows)?;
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
                    files: self.db.files(same.id).await?,
                    snapshot: self.db.snapshot(same.id).await?,
                    links: plan.links,
                    changes,
                };

                let _guard = self.commit.lock().await;
                let edits = self
                    .expose_again(scope, same, install, &exposure, command)
                    .await?;
                forgotten(scope, &name, &exposure.missing);
                unused(scope, &name, &version, &exposure.automatic);
                not_in_menu(scope, &exposure.left_out);
                not_by_name(scope, &name, &exposure.taken);
                self.done_with(scope, done, edits.describe());
                return Ok(());
            }

            if same.active {
                self.touch(&name).await;
                self.done(scope, format!("{name} {version} is already installed"));
                return Ok(());
            }

            let _guard = self.commit.lock().await;

            let force = match &command {
                Command::This => Force::No(command),
                Command::Other(..) => Force::with_use(same),
            };

            let allowed = &options.allow_missing;
            let force = force.installing();
            let edits = self.switch(scope, same, force, allowed, allows).await?;
            self.done_with(
                scope,
                format!("Switched to {name} {version}, which was already installed"),
                edits.describe(),
            );
            return Ok(());
        }

        let missing = &exposure.missing;
        let mut changes = agreed(&name, &version, missing, &options.allow_missing, allows)?;
        changes.add = added;

        let n = self.stage();
        let staging = self.dirs.packages.join(STAGING).join(n.to_string());
        let dir = self.dirs.install(&name, &version);
        let current = self.dirs.current(&name);

        let verb = match self.dry {
            Some(..) => "reading",
            None => "unpacking",
        };

        let progress = Progress::bytes(scope, verb, Some(tree.size()));

        let (staging, files, unpacked_at) = {
            let (fs, path) = (self.fs.clone(), cached.path.clone());
            let dry = self.dry.clone();
            counted(&progress, move |progress| {
                let files = unpack::unpack(
                    &fs,
                    dry.as_ref(),
                    selection,
                    &path,
                    &tree,
                    &staging,
                    progress,
                )?;
                let unpacked_at = unpack::unpacked_at(&fs, &staging, &files)?;
                Ok((staging, files, unpacked_at))
            })
            .await?
        };

        tell::phase(scope, "waiting");
        let _guard = self.commit.lock().await;
        tell::phase(scope, "installing");

        // Something else of the same name can have been installed in the meantime,
        // by the same command.
        self.check_source(&name, &resolved.repo, options, &command)
            .await?;

        let Exposure {
            links,
            names,
            missing,
            automatic,
            left_out,
            taken,
            ..
        } = exposure;

        let exposing = self.stage_changes();
        let trial = self.trial(&exposing);

        // What is exposed can be in what is carried over.
        unheard(async {
            trial
                .replacing(&name, &version, policy.current, true)
                .await?;
            trial.carry_to_new(&name, &version, &staging, &files).await
        })
        .await?;

        let force = Force::Install {
            replace: options.force,
            command,
        };

        // Find out about what is in the way before anything is changed.
        let (ready, in_the_way) = trial
            .prepare_around(
                scope,
                (&name, &name),
                &staging,
                &current,
                &files,
                (links, names),
                &force,
            )
            .await?;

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
        let carried = self.carry_to_new(&name, &version, &staging, &files).await?;

        // Kept until it is certain that this does not have to be undone.
        // The number of what is replaced tells if anything else has been recorded.
        let installs = self.db.installs_of(&name).await?;
        let old = installs.iter().find(|i| i.version == version);
        let old = old.map(|i| format!("{RECORDED}{}", i.id));

        let aside = self
            .dirs
            .packages
            .join(STAGING)
            .join(format!("{REPLACED}{n}{}", old.unwrap_or_default()))
            .join(&name)
            .join(&version);

        let replaced = {
            let fs = self.fs.clone();
            let (staging, dir, aside) = (staging.clone(), dir.clone(), aside.clone());
            run_blocking(move || swap(&fs, &staging, &dir, &aside)).await?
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

                switched = Some(self.replace(scope, replacing, to).await?);
            }

            let placed = self.expose(scope, exposing).await?;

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
                        self.put_back(scope, switched).await?;
                    }

                    if replaced {
                        let fs = self.fs.clone();

                        run_blocking(move || {
                            fs.rename(&dir, &staging)
                                .with_context(|| Message::MovingAside { path: dir.clone() })?;
                            fs.rename(&aside, &dir)
                                .with_context(|| Message::MovingBack { path: dir.clone() })?;
                            Ok(())
                        })
                        .await?;

                        self.restore(scope, &name, &exposed_before, &ready).await
                    } else {
                        // Comes first, since this is what is exposed until
                        // then.
                        self.restore(scope, &name, &exposed_before, &ready).await?;

                        let fs = self.fs.clone();
                        run_blocking(move || remove_unpacked(&fs, &dir)).await
                    }
                };

                if let Err(e) = undo.await {
                    tell::warn(
                        scope,
                        format_args!(
                            "could not restore what was there before {name} {version}: {e:#}"
                        ),
                        &e,
                    );
                }

                return Err(e);
            }
        };

        self.clean_assets(scope, Some(&name)).await;
        let carried = carried.into_iter().collect();
        self.switched(scope, &name, &version, id, switched, carried)
            .await;

        if replaced {
            let fs = self.fs.clone();
            let result = run_blocking(move || remove_dir(&fs, &aside)).await;

            // It is installed, and this is tried again the next time.
            if let Err(e) = result {
                tell::warn(
                    scope,
                    format_args!("could not remove what {name} {version} replaced: {e:#}"),
                    &e,
                );
            }
        }

        for note in &plan.notes {
            scope.note(format_args!("{name}: {note}"));
        }

        for hint in &plan.hints {
            hint!(scope, "{hint}");
        }

        forgotten(scope, &name, &missing);
        unused(scope, &name, &version, &automatic);
        not_in_menu(scope, &left_out);
        not_by_name(scope, &name, &taken);
        let changes = Changes::default();
        self.tell_left_out(scope, &name, &ready, &in_the_way, &changes, &force)
            .await?;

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

        self.done_with(
            scope,
            format!("{installed} {name} {version}{from}{exposed}"),
            edits.describe(),
        );

        if commands.is_empty() && in_the_way.is_empty() && options.previous.is_none() {
            hint!(
                scope,
                "use `stuva entry add {name} <path>` to name something to run in it"
            );
        }

        Ok(())
    }

    /// Make sure that what is installed by a name is from the same place, unless
    /// it is to be replaced regardless.
    async fn check_source(
        &self,
        name: &str,
        repo: &Option<String>,
        options: &Options,
        command: &Command,
    ) -> Result<()> {
        if options.previous.is_some() || options.force {
            return Ok(());
        }

        let installed = self.db.installs_of(name).await?;

        let Some(other) = installed.iter().find(|i| i.repo != *repo) else {
            return Ok(());
        };

        let from = |repo: &Option<String>| match repo {
            Some(repo) => format!("github.com/{repo}"),
            None => String::from("elsewhere"),
        };

        fail!(Message::OtherSource {
            other: from(&other.repo),
            this: from(repo),
            name: name.to_owned(),
            command: command.clone()
        });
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
        options: &Options,
        exposure: &mut Exposure,
        scope: &Scope,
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
            // Only `stuva install` can name any.
            Command::This,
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
                Some((other, _)) => fail!(Message::SameName {
                    a: other.path.clone(),
                    b: entry.path.clone(),
                    name: entry.name.clone()
                }),
                None => added.push((*entry, ask)),
            }
        }

        if added.is_empty() {
            return Ok(Vec::new());
        }

        // Nothing is asked until all of them are known to work.
        for (entry, ask) in &mut added {
            if *ask {
                self.ask_for_menu(entry, scope).await?;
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
                heuristics: self.heuristics().await?,
                taken: &self.taken(&[place.name]).await?,
            },
            &|path| coming.look(path, |path| Ok(File::in_tree(tree, path))),
        )?;

        let missing = std::mem::replace(exposure, with_added).missing;
        exposure.missing.extend(missing);
        Ok(added)
    }

    /// Determine where to get the archive of a source.
    async fn resolve(&self, source: Source, options: &Options, scope: &Scope) -> Result<Resolved> {
        let plain = |location| Resolved {
            location,
            repo: None,
            tag: None,
            asset: None,
            asset_pattern: None,
            release_pattern: None,
            platform: options.platform,
        };

        match source {
            Source::File(path) => {
                if self
                    .fs
                    .symlink_metadata(&path)
                    .is_ok_and(|m| m.kind() == terrarium::Kind::Dir)
                    && options.version.is_none()
                {
                    fail!(Message::DirectoryVersion);
                }
                Ok(plain(Location::File(path)))
            }
            Source::Url(url) => Ok(plain(Location::Url(url))),
            Source::Github { repo, tag, asset } => {
                tell::phase(scope, "resolving");

                let (release, picked_release_pattern) = if options.pick_release {
                    if !ui::can_pick(scope) {
                        fail!(Message::NotInteractive {
                            option: "--pick-release"
                        });
                    }

                    let releases = self.github.releases(&repo, |_| true, scope).await?;
                    let latest_tag = self
                        .github
                        .latest(&repo, scope)
                        .await
                        .ok()
                        .map(|r| r.tag_name);
                    let current = options.previous.as_ref().and_then(|i| i.tag.as_deref());

                    let Some((picked, pattern)) = self
                        .pick_release_interactive(
                            &repo,
                            &releases,
                            latest_tag.as_deref(),
                            current,
                            options.prereleases,
                            scope,
                        )
                        .await?
                    else {
                        fail!(Message::Cancelled { what: "release" });
                    };

                    (picked, Some(pattern))
                } else if let Some(tag) = &tag {
                    (self.github.tagged(&repo, tag, scope).await?, None)
                } else if let Some(pattern) = &options.release {
                    let found = |releases: &[github::Release]| {
                        github::matching_releases(releases, pattern, options.prereleases)
                            .map_or(true, |found| !found.is_empty())
                    };

                    let releases = self.github.releases(&repo, found, scope).await?;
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
                    match self.github.latest(&repo, scope).await {
                        Ok(release) => (release, None),
                        Err(err) => {
                            let releases = self
                                .github
                                .releases(&repo, |_| true, scope)
                                .await
                                .unwrap_or_default();
                            let available =
                                releases.iter().filter(|r| !r.draft).collect::<Vec<_>>();

                            if !available.is_empty() && options.ask && ui::can_pick(scope) {
                                let Some((picked, pattern)) = self
                                    .pick_release_interactive(
                                        &repo, &releases, None, None, true, scope,
                                    )
                                    .await?
                                else {
                                    fail!(Message::Cancelled { what: "release" });
                                };
                                (picked, Some(pattern))
                            } else if !available.is_empty() {
                                let tags = available
                                    .iter()
                                    .take(10)
                                    .map(|r| format!("\n  {}", r.tag_name))
                                    .collect::<String>();
                                let command = options.command(|| format!("stuva install {repo}"));
                                fail!(Message::NoLatest {
                                    repo: repo.to_string(),
                                    tags,
                                    command
                                });
                            } else {
                                return Err(err);
                            }
                        }
                    }
                };

                let decided = self.decided(&repo, &release.tag_name).await?;
                let platform = options.platform.or(decided.platform);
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

                if let Some(name) = &asset {
                    let found = release
                        .asset(name)
                        .with_context(|| Message::NotInRelease {
                            tag: release.tag_name.clone(),
                            repo: repo.clone(),
                            name: name.clone(),
                        })?
                        .clone();

                    return Ok(Resolved {
                        location: locate(&found, &release)?,
                        repo: Some(repo),
                        tag: Some(release.tag_name.clone()),
                        asset: Some(found.name),
                        asset_pattern: decided.asset,
                        release_pattern,
                        platform,
                    });
                }

                self.resolve_release(
                    repo,
                    release,
                    effective_options,
                    platform,
                    options.asset.is_some(),
                    decided.asset,
                    release_pattern,
                    scope,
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
            Some(install) => Ok(self.db.policy(&install.name).await?),
            None => Ok(Policy::default()),
        }
    }

    /// The platform to install something for.
    fn target(&self, platform: Option<Platform>) -> Host {
        match platform {
            Some(platform) => self.host.with(platform),
            None => self.host,
        }
    }

    /// Ask a question, which is `None` if there is no one to ask or the input
    /// ends, so that nothing is decided. Where it was asked, `instead` has then
    /// been shown as a hint.
    async fn ask(&self, question: String, instead: String, scope: &Scope) -> Result<Option<bool>> {
        if !scope.can_ask() {
            return Ok(None);
        }

        tell::phase(scope, "waiting");
        let confirm = scope.confirm(question, instead);
        confirm.try_ask_async().await.context(Message::Asking)
    }

    /// Ask whether to stow an archive that has no automatically discovered
    /// entrypoints, where Enter is a yes. `None` if there is no one to ask.
    async fn ask_to_stow(&self, file: &str, package: &str, scope: &Scope) -> Result<Option<bool>> {
        if !scope.can_ask() {
            return Ok(None);
        }

        tell::phase(scope, "waiting");

        scope
            .warning(format_args!("no entrypoints found in {file}"))
            .hint(format_args!(
                "add them later with `stuva entry add {package} <path>`"
            ));

        let confirm = scope.confirm("stow it anyway?", "use --stow to stow it anyway");
        let answer = confirm.default_yes().ask_or_async(false).await;
        Ok(Some(answer.context(Message::Asking)?))
    }

    /// Ask whether to install something for Windows. `None` if there is no one
    /// to ask.
    async fn ask_for_windows(&self, what: &str, scope: &Scope) -> Result<Option<Platform>> {
        if !scope.can_ask() {
            return Ok(None);
        }

        tell::phase(scope, "waiting");
        scope.warning(format_args!("{what} is for Windows, not {}", self.host));

        let confirm = scope.confirm(
            "install it to be run through Wine?",
            "use --platform windows to install it to be run through Wine",
        );

        if confirm.ask_or_async(false).await.context(Message::Asking)? {
            return Ok(Some(Platform::WINDOWS));
        }

        fail!(Message::WindowsDeclined {
            what: what.to_owned()
        })
    }

    /// Ask for any missing package name or version so that the user does not
    /// lose what they have done so far and have to run it again with `--as`.
    async fn ask_for_identity(
        &self,
        file: &str,
        identity: &mut Identity,
        scope: &Scope,
    ) -> Result<()> {
        if !scope.can_ask() {
            return Ok(());
        }

        if identity.name.is_none() {
            let mut warning = format!("could not determine a package name for {file}");

            loop {
                tell::phase(scope, "waiting");
                scope.warning(&warning);

                let input = scope.input("package name?", "use --as to tell what it is called");
                let entered = input.default("").ask_or_async("").await;
                let entered = entered.context(Message::Asking)?;

                if entered.is_empty() {
                    break;
                }

                if let Some(clean) = identify::clean_name(&entered)
                    .filter(|clean| clean.eq_ignore_ascii_case(&entered))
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
                tell::phase(scope, "waiting");
                scope.warning(&warning);

                let input = scope.input("version?", "use --as <NAME>@<VERSION> to tell what it is");
                let entered = input.default("").ask_or_async("").await;
                let entered = entered.context(Message::Asking)?;

                if entered.is_empty() {
                    break;
                }

                if identify::clean(&entered).as_deref() == Some(entered.as_str()) {
                    identity.version = Some(Found {
                        value: entered,
                        from: "what was entered",
                    });
                    break;
                }

                warning = format!("`{entered}` is not a valid version");
            }
        }

        Ok(())
    }

    /// Interactively pick an asset from `release` using the inline TUI,
    /// returning the selected asset and confirmed update pattern.
    async fn pick_asset_interactive(
        &self,
        repo: &str,
        release: &github::Release,
        current: Option<&str>,
        scope: &Scope,
    ) -> Result<Option<(github::Asset, String)>> {
        if release.assets.is_empty() {
            fail!(Message::NoAssetsToPick {
                tag: release.tag_name.clone(),
                repo: repo.to_owned()
            });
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
        let scope_ = scope.clone();

        tell::phase(scope, "waiting");
        let picked = run_blocking(move || {
            ui::pick_asset(&scope_, &title, &tag, &items, initial.as_deref())
                .context(Message::Asking)
        })
        .await?;

        let Some(picked) = picked else {
            return Ok(None);
        };

        let found = release
            .asset(&picked.asset)
            .with_context(|| Message::NotInRelease {
                tag: release.tag_name.clone(),
                repo: repo.to_owned(),
                name: picked.asset.clone(),
            })?
            .clone();

        Ok(Some((found, picked.pattern)))
    }

    /// Guide the user through creating a narrow read-only GitHub token, verify
    /// it against the API, and save it with owner-only permissions.
    pub async fn login(&self, scope: &Scope, env: &Env, with_token: bool) -> Result<()> {
        let token = if with_token {
            let (stdin, scope) = (self.stdin.clone(), scope.clone());

            let raw = run_blocking(move || {
                let _terminal = scope.interactive().reads_input();
                stdin.read_line().context(Message::ReadingToken)
            })
            .await?;

            raw.unwrap_or_default()
        } else {
            if !scope.can_ask() {
                fail!(Message::NoToken);
            }

            scope.note(login_guide(github::TOKEN_URL));
            let secret = scope.secret(
                "GitHub token?",
                "use `stuva login --with-token` to pipe one",
            );
            secret.ask_async().await.context(Message::Asking)?
        };

        let token = token.trim();
        if token.is_empty() {
            fail!(Message::EmptyToken);
        }

        let rate = scope
            .step("verifying the GitHub token")
            .run_async(|_| self.github.rate_limit(Some(token)))
            .await?;

        let path = self.dirs.github_token();
        let (fs, path_clone, token_owned) = (self.fs.clone(), path.clone(), token.to_owned());
        run_blocking(move || github::save_token(&fs, &path_clone, &token_owned)).await?;

        self.done_with(
            scope,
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
            scope.warning(format_args!(
                "{var} is currently set in your environment and takes precedence over the saved token"
            ));
        }

        Ok(())
    }

    /// Show GitHub authentication status and current API rate limit.
    pub async fn login_status(&self, scope: &Scope) -> Result<String> {
        let rate = scope
            .step("checking the GitHub rate limit")
            .run_async(|_| self.github.rate_limit(None))
            .await?;

        let mut hint = String::new();

        let auth = match self.github.token_source() {
            Some(github::TokenSource::Env(var)) => format!("authenticated via {var}"),
            Some(github::TokenSource::File) => {
                format!("authenticated via {}", self.dirs.github_token().display())
            }
            None => {
                let text = "use `stuva login` to raise the rate limit";
                hint = format!("{}\n", hint::painted(text, self.out_theme));
                String::from("not authenticated")
            }
        };

        Ok(format!(
            "GitHub: {auth}\nRate limit: {}/{} requests/hour remaining\n{hint}",
            rate.remaining, rate.limit
        ))
    }

    /// Remove the saved GitHub token file.
    pub async fn logout(&self, scope: &Scope, env: &Env) -> Result<()> {
        let path = self.dirs.github_token();
        let (fs, path_clone) = (self.fs.clone(), path.clone());
        let removed = run_blocking(move || github::remove_token(&fs, &path_clone)).await?;

        if removed {
            self.done(scope, "Removed saved GitHub token");
        } else {
            self.done(
                scope,
                format!("There is no saved GitHub token at {}", path.display()),
            );
        }

        if let Some((var, _)) = github::env_token(env) {
            self.done(scope, format!("{var} is still set in your environment"));
        }

        Ok(())
    }

    /// Configure or interactively pick the update asset pattern for an
    /// installed package.
    pub async fn set_asset(
        &self,
        scope: &Scope,
        package: &str,
        pattern: Option<String>,
        reset: bool,
    ) -> Result<()> {
        let installs = self.package(package).await?;

        let Some(install) = installs.iter().find(|i| i.active).or(installs.first()) else {
            fail!(Message::NotInstalled {
                spec: package.to_owned()
            });
        };

        // It can also be given by the name of its repository.
        let package = install.name.as_str();

        let Some(repo) = install.repo.as_deref() else {
            fail!(Message::NotFromGithub {
                package: package.to_owned()
            });
        };

        let policy = self.db.policy(package).await?;

        if reset {
            if policy.asset.is_none() {
                scope.note(format_args!("{package} has no saved asset pattern"));
                return Ok(());
            }

            self.db.set_asset_pattern(package.to_owned(), None).await?;

            self.done_with(
                scope,
                format!("Forgot asset pattern for {package}"),
                Vec::new(),
            );
            return Ok(());
        }

        scope
            .step(format_args!("resolving {package}"))
            .run_async(|scope| async move {
                let scope = &scope;

                // The latest one can be of something else in the repository.
                let related = match policy.release.as_deref() {
                    Some(pattern) => {
                        let found = |releases: &[github::Release]| {
                            github::matching_releases(releases, pattern, false)
                                .map_or(true, |found| !found.is_empty())
                        };

                        let releases = self.github.releases(repo, found, scope).await?;
                        github::pick_release(&releases, repo, pattern, false)
                            .ok()
                            .cloned()
                    }
                    None => None,
                };

                let latest = match related {
                    Some(release) => Ok(release),
                    None => self.github.latest(repo, scope).await,
                };

                let release = match latest {
                    Ok(release) => release,
                    Err(err) => match install.tag.as_deref() {
                        Some(tag) => self
                            .github
                            .tagged(repo, tag, scope)
                            .await
                            .map_err(|_| err)?,
                        None => return Err(err),
                    },
                };

                let (chosen_pattern, picked_asset) = if let Some(pattern) = pattern {
                    let trimmed = pattern.trim().to_owned();
                    if trimmed.is_empty() {
                        fail!(Message::EmptyPattern { what: "asset" });
                    }

                    let matched = github::matching_assets(&release, &trimmed)?;

                    if matched.is_empty() {
                        scope.warning(format_args!(
                            "{package}: {trimmed:?} matches no assets in {} of {repo}",
                            release.tag_name
                        ));
                    } else if matched.len() > 1 {
                        scope.warning(format_args!(
                            "{package}: {trimmed:?} matches {} assets in {} of {repo}",
                            matched.len(),
                            release.tag_name
                        ));
                    }

                    let single = match matched.as_slice() {
                        [one] => Some(one.name.clone()),
                        _ => None,
                    };

                    (trimmed, single)
                } else {
                    if !ui::can_pick(scope) {
                        fail!(Message::PickingAsset {
                            package: package.to_owned()
                        });
                    }

                    let Some((asset, pattern)) = self
                        .pick_asset_interactive(repo, &release, install.asset.as_deref(), scope)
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

                self.done_with(
                    scope,
                    format!("Saved asset pattern {chosen_pattern:?} for {package}"),
                    details,
                );

                if let Some(asset_name) = picked_asset
                    && install.asset.as_deref() != Some(asset_name.as_str())
                {
                    hint!(
                        scope,
                        "run `stuva install {repo} --force` to install {asset_name} now"
                    );
                }

                Ok(())
            })
            .await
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
        scope: &Scope,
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
            fail!(Message::NoReleasesToPick {
                repo: repo.to_owned()
            });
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
        let scope_ = scope.clone();

        tell::phase(scope, "waiting");
        let picked = run_blocking(move || {
            ui::pick_release(&scope_, &title, &items, initial.as_deref()).context(Message::Asking)
        })
        .await?;

        let Some(picked) = picked else {
            return Ok(None);
        };

        let found = releases
            .iter()
            .find(|r| r.tag_name == picked.tag)
            .with_context(|| Message::NoTag {
                repo: repo.to_owned(),
                tag: picked.tag.clone(),
            })?
            .clone();

        Ok(Some((found, picked.pattern)))
    }

    /// Configure or interactively pick the update release tag pattern for an
    /// installed package.
    pub async fn set_release(
        &self,
        scope: &Scope,
        package: &str,
        pattern: Option<String>,
        prereleases: bool,
        reset: bool,
    ) -> Result<()> {
        let installs = self.package(package).await?;

        let Some(install) = installs.iter().find(|i| i.active).or(installs.first()) else {
            fail!(Message::NotInstalled {
                spec: package.to_owned()
            });
        };

        // It can also be given by the name of its repository.
        let package = install.name.as_str();

        let Some(repo) = install.repo.as_deref() else {
            fail!(Message::NotFromGithub {
                package: package.to_owned()
            });
        };

        let policy = self.db.policy(package).await?;

        if reset {
            if policy.release.is_none() {
                scope.note(format_args!("{package} has no saved release pattern"));
                return Ok(());
            }

            self.db
                .set_release_pattern(package.to_owned(), None)
                .await?;
            self.done_with(
                scope,
                format!("Forgot release pattern for {package}"),
                Vec::new(),
            );
            return Ok(());
        }

        scope
            .step(format_args!("resolving {package}"))
            .run_async(|scope| async move {
                let scope = &scope;

                let found = |releases: &[github::Release]| match pattern.as_deref() {
                    Some(pattern) => {
                        github::matching_releases(releases, pattern.trim(), prereleases)
                            .map_or(true, |found| !found.is_empty())
                    }
                    None => true,
                };

                let releases = self.github.releases(repo, found, scope).await?;

                let (chosen_pattern, matched_tag) = if let Some(pattern) = pattern {
                    let trimmed = pattern.trim().to_owned();
                    if trimmed.is_empty() {
                        fail!(Message::EmptyPattern { what: "release" });
                    }

                    let matched = github::matching_releases(&releases, &trimmed, prereleases)?;

                    if matched.is_empty() {
                        scope.warning(format_args!(
                            "{package}: {trimmed:?} matches no releases of {repo}"
                        ));
                    }

                    let newest = github::pick_release(&releases, repo, &trimmed, prereleases)
                        .ok()
                        .map(|r| r.tag_name.clone());

                    (trimmed, newest)
                } else {
                    if !ui::can_pick(scope) {
                        fail!(Message::PickingRelease {
                            package: package.to_owned()
                        });
                    }

                    let latest_tag = self
                        .github
                        .latest(repo, scope)
                        .await
                        .ok()
                        .map(|r| r.tag_name);

                    let Some((release, pattern)) = self
                        .pick_release_interactive(
                            repo,
                            &releases,
                            latest_tag.as_deref(),
                            install.tag.as_deref(),
                            prereleases,
                            scope,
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

                self.done_with(
                    scope,
                    format!("Saved release pattern {chosen_pattern:?} for {package}"),
                    details,
                );

                Ok(())
            })
            .await
    }

    /// Determine which file of a release to get.
    #[expect(clippy::too_many_arguments)]
    async fn resolve_release(
        &self,
        repo: String,
        release: github::Release,
        options: &Options,
        platform: Option<Platform>,
        explicit_asset: bool,
        saved_asset: Option<String>,
        release_pattern: Option<String>,
        scope: &Scope,
    ) -> Result<Resolved> {
        if options.pick {
            if !ui::can_pick(scope) {
                fail!(Message::NotInteractive { option: "--pick" });
            }

            let current = options.previous.as_ref().and_then(|i| i.asset.as_deref());
            let Some((asset, pattern)) = self
                .pick_asset_interactive(&repo, &release, current, scope)
                .await?
            else {
                fail!(Message::Cancelled { what: "asset" });
            };

            return Ok(Resolved {
                location: locate(&asset, &release)?,
                repo: Some(repo),
                tag: Some(release.tag_name.clone()),
                asset: Some(asset.name),
                asset_pattern: Some(pattern),
                release_pattern,
                platform,
            });
        }

        let (asset, platform, picked_pattern) = self
            .pick_or_ask(&repo, &release, options, platform, scope)
            .await?;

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
            location: locate(&asset, &release)?,
            repo: Some(repo),
            tag: Some(release.tag_name.clone()),
            asset: Some(asset.name),
            asset_pattern,
            release_pattern,
            platform,
        })
    }

    /// Pick a file from a release, after asking about it if there only is
    /// something for Windows, or falling back to the interactive
    /// picker when automatic picking cannot choose one.
    async fn pick_or_ask(
        &self,
        repo: &str,
        release: &github::Release,
        options: &Options,
        mut platform: Option<Platform>,
        scope: &Scope,
    ) -> Result<(github::Asset, Option<Platform>, Option<String>)> {
        let pick = Pick {
            filter: options.asset.as_deref(),
            ..Pick::default()
        };

        let windows_only = github::only_for_windows(release, &self.host, pick);

        if platform.is_none() && options.ask && windows_only {
            let what = format!("{} of {repo}", release.tag_name);
            platform = self.ask_for_windows(&what, scope).await?;
        }

        let instead = match options.command(|| install_release(repo, &release.tag_name)) {
            Command::Other(command) => Some(command),
            Command::This => None,
        };

        let pick = Pick {
            instead: instead.as_deref(),
            ..options.pick()
        };

        match github::pick(release, &self.target(platform), pick) {
            Ok(asset) => Ok((asset.clone(), platform, None)),
            Err(_)
                if options.ask
                    && ui::can_pick(scope)
                    && options.asset.is_none()
                    && !release.assets.is_empty() =>
            {
                let current = options.previous.as_ref().and_then(|i| i.asset.as_deref());
                match self
                    .pick_asset_interactive(repo, release, current, scope)
                    .await?
                {
                    Some((asset, pattern)) => Ok((asset, platform, Some(pattern))),
                    None => fail!(Message::Cancelled { what: "asset" }),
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

    /// What is known about what a file in a release should be. Projects might have
    /// files with the checksums of the others, which recipes know the names of.
    async fn expected(
        &self,
        asset: &github::Asset,
        others: &[github::Asset],
        scope: &Scope,
    ) -> Result<Vec<Expected>> {
        let heuristics = self.heuristics().await?;

        let mut expected = Vec::from_iter(asset.sha256().map(|sha256| Expected {
            checksum: Checksum::Sha256(sha256),
            listed: None,
        }));

        let mut files = others
            .iter()
            .map(|file| (heuristics.checksums(&file.name, &asset.name), file))
            .filter(|(kinds, _)| !kinds.is_empty())
            .collect::<Vec<_>>();

        // One that is only for this file is the smallest.
        files.sort_by(|(a, _), (b, _)| a.cmp(b));

        // Those that are only for this file, but that could not be used.
        let mut unusable = Vec::new();

        for (kinds, file) in files {
            let alone = kinds.iter().any(|(covers, _)| *covers == Covers::One);

            if file.size > CHECKSUMS {
                tracing::debug!("{} is too large to have checksums", file.name);

                if alone {
                    unusable.push((file, "is too large to be read"));
                }

                continue;
            }

            let url = parse_url(file)?;
            let text = self.cache.read(&url, CHECKSUMS, scope).await?;

            let found = kinds.into_iter().find_map(|(covers, algorithm)| {
                checksums::find(&text, &asset.name, covers == Covers::One, algorithm)
            });

            let Some(checksum) = found else {
                tracing::debug!("{} has no checksum of {}", file.name, asset.name);

                if alone {
                    unusable.push((file, "has no checksum of it that can be used"));
                }

                continue;
            };

            // There is no need to download it to tell that these differ.
            if expected.iter().any(|other| {
                other.checksum.algorithm() == checksum.algorithm() && other.checksum != checksum
            }) {
                fail!(Message::GithubDiffers {
                    name: asset.name.clone(),
                    by: file.name.clone()
                });
            }

            expected.push(Expected {
                checksum,
                listed: Some(file.name.clone()),
            });

            break;
        }

        if expected.is_empty() {
            for (file, reason) in unusable {
                scope.warning(format_args!(
                    "{} is not verified, since {} {reason}",
                    asset.name, file.name
                ));
            }
        }

        Ok(expected)
    }

    /// Get an archive, and read what is in it.
    async fn open(&self, resolved: &Resolved, options: &Options, scope: &Scope) -> Result<Opened> {
        let cached = match &resolved.location {
            Location::Url(url) => self.cache.fetch(url, &[], scope).await?,
            Location::Release { url, asset, others } => {
                let expected = self.expected(asset, others, scope).await?;
                self.cache.fetch(url, &expected, scope).await?
            }
            Location::File(path) => self.cache.import(path, scope).await?,
        };

        self.used.lock().await.push(cached.row.url.clone());

        let progress = Progress::bytes(scope, format_args!("inspecting {}", cached.row.name), None);

        let (fs, path) = (self.fs.clone(), cached.path.clone());

        let (archive, bundle) = run_blocking(move || {
            let archive = Archive::detect(&fs, &path)?;

            let bundle = match archive {
                Archive::MsixBundle => Selection::from(archive).metadata(&fs, &path)?,
                _ => None,
            };

            Ok((archive, bundle))
        })
        .await?;

        let mut segments = Vec::new();

        // The name of the archive itself is dealt with separately.
        for url in [&cached.row.final_url, &cached.row.url] {
            if let Ok(url) = Url::parse(url)
                && !matches!(url.scheme(), "file" | "local")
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

        let (selection, tree, package) = counted(&progress, move |progress| {
            let selection = archive.select(&fs, &path, &host)?;
            let tree = Tree::scan(&fs, selection, &path, progress)?;
            let package = selection.metadata(&fs, &path)?;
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
            self.ask_for_identity(file, &mut identity, scope).await?;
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
            Ok(self.db.policy(&name.value).await?)
        } else {
            Ok(Policy::default())
        }
    }

    async fn inspect_resolved(
        &self,
        mut resolved: Resolved,
        options: &Options,
        scope: &Scope,
    ) -> Result<Inspected> {
        let Opened {
            cached,
            selection,
            tree,
            identity,
            before,
        } = self.open(&resolved, options, scope).await?;

        resolved.platform = resolved.platform.or(before.platform);

        let heuristics = self.heuristics().await?;

        let context = |target| strategy::Context {
            tree: &tree,
            host: target,
            name: identity
                .name
                .as_ref()
                .map(|name| name.value.as_str())
                .unwrap_or_default(),
            package: identity.package(),
            heuristics,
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
            && context(target).own_scripts().is_empty()
        {
            let other = strategy::decide(&context(&windows));

            if matches!(other, Outcome::Planned(..)) {
                resolved.platform = self.ask_for_windows(&cached.row.name, scope).await?;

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

            if self.ask_to_stow(&cached.row.name, &package, scope).await? == Some(true) {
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

                let instead = format!("use --desktop to add {names} to the menu of applications");

                let asked = asks && desktop.is_none() && scope.can_ask();

                if asked {
                    let question = format!("add {names} to the menu of applications?");
                    desktop = self.ask(question, instead.clone(), scope).await?;
                }

                if desktop.is_none() && !asked {
                    plan.hints.push(instead);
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
            asset: resolved.asset_pattern.clone().or(before.asset.clone()),
            release: resolved.release_pattern.clone().or(before.release.clone()),
            stow,
            current: options.current.unwrap_or(before.current),
        };

        let planned = match &outcome {
            Outcome::Planned(_, plan) => plan.links.as_slice(),
            Outcome::Rejected(..) => &[],
        };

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

                self.coming_to_new(&name.value, version, paths).await?
            }
            None => Coming::default(),
        };

        let name = identity
            .name
            .as_ref()
            .map_or("", |name| name.value.as_str());

        let exposure = entrypoints.expose(
            &entry::Target {
                name,
                host: &self.host,
                policy: &policy,
                planned,
                resolved: &classified,
                heuristics,
                taken: &self.taken(&[name]).await?,
            },
            &|path| coming.look(path, |path| Ok(File::in_tree(&tree, path))),
        )?;

        let inspection = Inspection {
            heuristics: heuristics.clone(),
            file: cached.row.name.clone(),
            target: *target,
            tree,
            identity,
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
        progress: Option<&Progress>,
    ) -> Result<(Vec<FileRow>, Vec<Difference>)> {
        let find = self.find_differences(install, rules, thorough).await?;

        match progress {
            Some(progress) => counted(progress, find).await,
            None => run_blocking(move || find(&|_| {})).await,
        }
    }

    /// Look at what is in the install that is in use, before switching away
    /// from it.
    async fn leaving(&self, install: Install) -> Result<Leaving> {
        let rules = self.db.rules(&install.name).await?;
        self.leaving_by(install, rules).await
    }

    async fn leaving_by(&self, install: Install, rules: Rules) -> Result<Leaving> {
        let context = || Message::LookingForChanges {
            name: install.name.clone(),
            version: install.version.clone(),
        };

        let mut told = Told::default();

        let (files, differences) = match self
            .differences(&install, rules.clone(), false, None)
            .await
            .with_context(context)
        {
            Ok(found) => found,
            // There only is something to warn about.
            Err(e) if !rules.keeps() => {
                told.warn(format_args!("{e:#}"), &e);
                (Vec::new(), Vec::new())
            }
            Err(e) => return Err(e),
        };

        Ok(Leaving {
            install,
            files,
            rules,
            differences,
            told,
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

            let mut carried = kept::carry(&fs, &paths, from, to, conflict)?;

            if conflict == Conflict::Replace
                && let Err(e) = kept::fill(&fs, &leaving.rules, from, to, &mut carried)
            {
                // There is nothing to tell it in, since this fails.
                if let Err(undo) = undo(&fs, carried) {
                    tracing::warn!("{UNDOING}: {undo:#}");
                }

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

            let leaving = self.leaving(install).await?;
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
        let leaving = self.leaving(active).await?;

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
        paths: Vec<RelativePathBuf>,
    ) -> Result<Coming> {
        let mut coming = Coming::default();
        let paths = self.kept_paths(name, paths).await?;

        if paths.is_empty() {
            return Ok(coming);
        }

        let mut installs = self.db.installs_of(name).await?;
        installs.retain(|i| i.active || Some(i.version.as_str()) == version);
        installs.sort_by_key(|i| Reverse(i.active));

        for install in installs {
            let leaving = self.leaving(install).await?;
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

        let paths = self.kept_paths(&install.name, paths).await?;

        if paths.is_empty() {
            return Ok(coming);
        }

        let installs = self.db.installs_of(&install.name).await?;

        let Some(active) = installs.into_iter().find(|i| i.active) else {
            return Ok(coming);
        };

        let leaving = self.leaving(active).await?;
        self.coming(coming, leaving, &paths, Some(install)).await
    }

    /// Those of `paths` that are kept if they are added or changed.
    async fn kept_paths(
        &self,
        name: &str,
        mut paths: Vec<RelativePathBuf>,
    ) -> Result<Vec<RelativePathBuf>> {
        let rules = self.db.rules(name).await?;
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

            coming.carried(&fs, &from, &kept, &paths)?;

            if let Some((dir, files)) = &to {
                let from = Dir {
                    dir: &from,
                    rows: &leaving.files,
                };

                let to = Dir { dir, rows: files };
                coming.filled(&fs, &leaving.rules, from, to, &paths)?;
            }

            Ok(coming)
        })
        .await
    }

    /// Undo having carried something over, since what that was for failed.
    async fn uncarry(&self, scope: &Scope, carried: Option<(Leaving, Carried)>) {
        if let Some((_, carried)) = carried {
            let fs = self.fs.clone();

            if let Err(e) = run_blocking(move || undo(&fs, carried)).await {
                tell::warn(scope, format_args!("{UNDOING}: {e:#}"), &e);
            }
        }
    }

    /// Finish moving along what is kept, and tell what is left behind. The
    /// switch has been made by now, so nothing in here makes it fail.
    async fn left(&self, scope: &Scope, leaving: Leaving, carried: Carried, version: &str) {
        let Leaving {
            install,
            files,
            differences,
            told,
            ..
        } = leaving;

        told.tell(scope);
        let name = &install.name;
        let before = &install.version;

        for note in &carried.notes {
            scope.warning(format_args!("{name}: {note}"));
        }

        // It was replaced, so there is nothing left of it.
        if before == version {
            let undecided = differences
                .iter()
                .filter(|difference| difference.is_undecided())
                .map(|difference| difference.path.as_str());

            let groups = kept::group(undecided, &files);

            if !groups.is_empty() {
                scope
                    .warning(format_args!(
                        "{name}: these had been added or changed in {version}, and are gone since it was installed again: {}",
                        list(&groups)
                    ))
                    .hint(format_args!(
                        "use `stuva files keep {name} <path>` to have files like that stay the next time"
                    ));
            }

            return;
        }

        let moved = kept::group(carried.paths(), &files);

        if !moved.is_empty() {
            self.done(
                scope,
                format!("{name}: kept {} from {before}", list(&moved)),
            );
        }

        // It might have been unpacked somewhere else back then.
        let carried = carried.moved_to(self.dirs.install(name, version));
        let fs = self.fs.clone();

        match run_blocking(move || Ok(carried.finish(&fs))).await {
            Ok(errors) => {
                for e in errors {
                    tell::warn(scope, format_args!("{name}: {e:#}"), &e);
                }
            }
            Err(e) => drop(tell::warn(scope, format_args!("{name}: {e:#}"), &e)),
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
            Some(more @ 1..) => format!(" and {more} more"),
            _ => String::new(),
        };

        let arguments = kept::arguments(shown);

        scope
            .warning(format_args!(
                "{name}: these were added or changed in {before}, and are not in {version}: {}{more}",
                described.join(", ")
            ))
            .hint(format_args!(
                "use `stuva files keep {name}{arguments}` to bring them along, or `stuva files ignore {name}{arguments}` if they do not matter"
            ))
            .hint(format_args!(
                "use `stuva files edit {name}` to choose for each of them"
            ));
    }

    /// Decide about what is added or changed in a package. What is kept is
    /// brought along to the install in use, if it is in another one.
    pub async fn decide(
        &self,
        scope: &Scope,
        spec: &str,
        paths: &[(String, Option<Decision>)],
    ) -> Result<()> {
        let _guard = self.commit.lock().await;

        let installs = self.package(spec).await?;

        let Some(name) = installs.first().map(|i| i.name.clone()) else {
            fail!(Message::NotInstalled {
                spec: spec.to_owned()
            });
        };

        let mut rules = self.db.rules(&name).await?;
        let rules_before = rules.clone();
        let mut decided = Vec::new();

        for (text, decision) in paths {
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
                None => fail!(Message::NotDecided {
                    path: path.clone(),
                    name: name.to_owned()
                }),
            }

            decided.push((path, *decision));
        }

        let changed = decided.iter().map(|(path, _)| path.clone());

        let mut edits = Edits {
            settings: edit::decisions(&changed.collect::<Vec<_>>(), &rules_before, &rules),
            ..Edits::default()
        };

        scope
            .step(format_args!("looking at {name}"))
            .run_async(|scope| async move {
                let scope = &scope;
                let is_kept = decided.iter().any(|(_, d)| *d == Some(Decision::Keep));

                // Find out if it can be moved along before anything is decided.
                if is_kept {
                    let trial = self.trial(&self.stage_changes());
                    // What it tells is told once it is done for real.
                    let _told = unheard(trial.bring_along(installs.clone(), &rules)).await?;
                }

                self.db.decide(name.clone(), rules.clone()).await?;

                let done = files::describe(&name, &decided);

                // What is exposed can be made from what is moved along, or from what has
                // been changed in place.
                let result = async {
                    if is_kept {
                        let active = installs.iter().find(|install| install.active).cloned();
                        self.bring_along(installs, &rules).await?.tell(scope);

                        if let Some(active) = active {
                            edits.files = self.refresh(scope, &active).await;
                        }
                    }

                    Ok(())
                }
                .await;

                self.done_with(scope, done, edits.describe());
                result
            })
            .await
    }

    /// Expose the install in use again if that would not be the same as it is.
    /// Returns which files are different. This is for after something else has
    /// been done, so it does not fail if this does.
    async fn refresh(&self, scope: &Scope, install: &Install) -> Vec<FileEdit> {
        let name = &install.name;

        let result = async {
            let entrypoints = self.db.entrypoints(name).await?;
            let exposure = self.exposure(install, entrypoints).await?;
            let dir = self.live(install).await?;
            // What an earlier version of stuva has exposed is not different for
            // being somewhere else.
            let exposes = self.exposes(install).await?;
            let files = self.db.files(install.id).await?;

            let force = Force::with_use(install);

            // What is left out already is not different.
            let (ready, _) = self
                .prepare_around(
                    scope,
                    (name, name),
                    &dir,
                    &exposes,
                    &files,
                    (exposure.links.clone(), exposure.names.clone()),
                    &force,
                )
                .await?;

            let before = self.placed(name).await?;

            let mut files = self.different(name, &before, &ready).await?;

            // Neither are its links for having the full path in them.
            let (fs, dirs) = (self.fs.clone(), self.dirs.clone());

            let is_same = run_blocking(move || {
                files.retain(|file| !expose::is_same_link(&fs, &dirs, file));
                Ok(files.is_empty())
            })
            .await?;

            if is_same {
                return Ok(Vec::new());
            }

            let edits = self
                .change_entrypoints(scope, install, &exposure, Changes::default(), None, force)
                .await?;

            Ok::<_, Error>(edits.files)
        };

        result.await.unwrap_or_else(|e| {
            tell::warn(
                scope,
                format_args!("{name}: could not make what is exposed again: {e:#}"),
                &e,
            );
            Vec::new()
        })
    }

    /// Bring what is kept from other installs to the one in use. Nothing in
    /// that one is replaced, other than what came with it.
    async fn bring_along(&self, mut installs: Vec<Install>, rules: &Rules) -> Result<Told> {
        let mut told = Told::default();
        installs.sort_by_key(|i| Reverse((i.active, i.activated)));

        let (active, others) = match installs.split_first() {
            Some((active, others)) if active.active => (active, others),
            _ => return Ok(told),
        };

        let name = &active.name;
        let current = &active.version;
        self.check_there(name, current).await?;
        let files = self.db.files(active.id).await?;
        let dir = self.live(active).await?;

        for install in others {
            let before = &install.version;
            let mut leaving = self.leaving_by(install.clone(), rules.clone()).await?;
            told.append(mem::take(&mut leaving.told));

            let (leaving, carried) = self
                .carry(leaving, &dir, &files, Conflict::Leave)
                .await
                .with_context(|| Message::BringingAlong {
                    name: name.clone(),
                    version: before.clone(),
                })?;

            let moved = kept::group(carried.paths(), &leaving.files);

            if !moved.is_empty() {
                told.done(
                    self.telling,
                    format!("{name}: moved {} from {before} to {current}", list(&moved)),
                );
            }

            for note in &carried.notes {
                told.warning(format_args!("{name}: {note}"));
            }

            for path in &carried.left {
                let warning = format!(
                    "{name}: {path} was left in {before}, since there is another one in {current}; they are {} and {}",
                    self.dirs.install(name, before).join(path).display(),
                    dir.join(path).display()
                );

                told.warning(warning);
            }

            let fs = self.fs.clone();

            for e in run_blocking(move || Ok(carried.finish(&fs))).await? {
                told.warn(format_args!("{name}: {e:#}"), &e);
            }
        }

        Ok(told)
    }

    /// List everything that is not the way it was unpacked.
    pub async fn differing(&self, scope: &Scope, installs: Vec<Install>) -> Result<Vec<Differing>> {
        let mut out = Vec::new();

        for install in installs {
            let rules = self.db.rules(&install.name).await?;
            let (_, differences) = scope
                .step(format_args!(
                    "checking {} {}",
                    install.name, install.version
                ))
                .run_async(|scope| {
                    let install = &install;
                    async move { self.compare(install, rules, &scope).await }
                })
                .await?;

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

    async fn prepare_untold(
        &self,
        name: &str,
        dir: &Path,
        install: &Path,
        files: &[FileRow],
        (links, names): (Vec<Link>, Names),
    ) -> Result<(Arc<[Ready]>, Told)> {
        let (fs, dirs) = (self.fs.clone(), self.dirs.clone());
        let default_wine = match &self.next_default_wine {
            Some(wine) => Some(wine.clone()),
            None => self.db.default_wine().await?,
        };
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

            let default_wine = default_wine.as_ref();
            expose::prepare(&fs, &dirs, &name, &from, &links, &names, default_wine)
        })
        .await
        .map(|(ready, told)| (Arc::from(ready), told))
    }

    /// Prepare to expose something that is in place already, without changing
    /// anything. Returns what is exposed until then as well.
    async fn prepare_installed(
        &self,
        scope: &Scope,
        install: &Install,
        links: &[Link],
        names: &Names,
        force: &Force,
    ) -> Result<(Arc<[Ready]>, Vec<InTheWay>, Before)> {
        let name = &install.name;
        let dir = self.live(install).await?;
        let current = self.dirs.current(name);
        let files = self.db.files(install.id).await?;

        let (ready, left) = self
            .prepare_around(
                scope,
                (name, name),
                &dir,
                &current,
                &files,
                (links.to_vec(), names.clone()),
                force,
            )
            .await?;

        Ok((ready, left, self.placed(name).await?))
    }

    /// Prepare to expose something with whatever is in the way dealt with. What
    /// is left out because of it is returned, and is not a part of what is ready.
    ///
    /// What is there already is that of the package `owner`, which only is
    /// something else than `name` while it is renamed.
    #[allow(clippy::too_many_arguments)]
    async fn prepare_around(
        &self,
        scope: &Scope,
        (owner, name): (&str, &str),
        dir: &Path,
        install: &Path,
        files: &[FileRow],
        (mut links, names): (Vec<Link>, Names),
        force: &Force,
    ) -> Result<(Arc<[Ready]>, Vec<InTheWay>)> {
        let mut left = Vec::<InTheWay>::new();
        let mut known = None;

        // What is left out can be what something else is for, such as an entry in
        // the menu, so the rest is made again without it.
        loop {
            let exposure = (links.clone(), names.clone());

            let (ready, told) = self
                .prepare_untold(name, dir, install, files, exposure)
                .await?;

            let ready = ready
                .iter()
                .filter(|ready| !left.iter().any(|other| other.path == ready.path))
                .cloned()
                .collect::<Arc<[Ready]>>();

            let found = self.in_the_way(owner, &ready, force).await?;

            if found.is_empty() {
                told.tell(scope);
                return Ok((ready, left));
            }

            if !matches!(force, Force::Install { .. }) {
                let known = match &mut known {
                    Some(known) => known,
                    None => known.insert(self.left_out(owner).await?),
                };

                let conflicts = found
                    .iter()
                    .filter(|other| !known.contains(&other.link))
                    .collect::<Vec<_>>();

                if !conflicts.is_empty() {
                    let replaceable = conflicts.iter().any(|other| other.replaceable);

                    fail!(Message::InConflict {
                        name: owner.to_owned(),
                        conflicts: conflicts.iter().map(|other| other.reason()).collect(),
                        replaceable: force.command().filter(|_| replaceable).cloned(),
                    });
                }
            }

            links.retain(|link| !found.iter().any(|other| other.link == *link));
            left.extend(found);
        }
    }

    /// Find what is in the way of what is about to be exposed.
    async fn in_the_way(
        &self,
        name: &str,
        ready: &Arc<[Ready]>,
        force: &Force,
    ) -> Result<Vec<InTheWay>> {
        let occupants = {
            let (fs, dirs) = (self.fs.clone(), self.dirs.clone());
            let (name, ready) = (name.to_owned(), ready.clone());

            run_blocking(move || {
                ready
                    .iter()
                    .map(|ready| expose::occupant(&fs, &dirs, &name, &ready.path))
                    .collect::<Result<Vec<_>>>()
            })
            .await?
        };

        let mut found = Vec::new();

        for (ready, occupant) in ready.iter().zip(occupants) {
            let text = path_text(&ready.path)?;

            let owner = self.db.owner(text).await?;
            let owner = owner.map(|(owner, _)| owner).filter(|owner| owner != name);

            let (what, replaceable) = match (owner, occupant) {
                (Some(owner), _) => (format!("belongs to {owner}"), false),
                (None, Occupant::Nothing | Occupant::Ours) => continue,
                (None, Occupant::Directory) => (String::from("is a directory"), false),
                (None, Occupant::Other) if force.replaces() => continue,
                (None, Occupant::Other) => (String::from("exists"), true),
            };

            found.push(InTheWay {
                link: ready.link.clone(),
                path: ready.path.clone(),
                what,
                replaceable,
            });
        }

        Ok(found)
    }

    /// What the install in use of a package would expose, if it was not for
    /// something that was in the way.
    async fn left_out(&self, name: &str) -> Result<Vec<Link>> {
        let installs = self.db.installs_of(name).await?;

        let Some(install) = installs.iter().find(|install| install.active) else {
            return Ok(Vec::new());
        };

        let entrypoints = self.db.entrypoints(name).await?;
        let Exposure { links, names, .. } = self.exposure(install, entrypoints).await?;
        let dir = self.live(install).await?;
        let exposes = self.exposes(install).await?;
        let files = self.db.files(install.id).await?;

        let (ready, _) = self
            .prepare_untold(name, &dir, &exposes, &files, (links, names))
            .await?;

        let exposed = self.db.exposed(install.id).await?;

        Ok(ready
            .iter()
            .filter(|ready| !exposed.iter().any(|p| Path::new(&p.path) == ready.path))
            .map(|ready| ready.link.clone())
            .collect())
    }

    /// Tell about what is left out since something is in the way, and what to do
    /// about it.
    async fn tell_left_out(
        &self,
        scope: &Scope,
        package: &str,
        ready: &[Ready],
        left: &[InTheWay],
        changes: &Changes,
        force: &Force,
    ) -> Result<()> {
        let mut entrypoints = self.db.entrypoints(package).await?;
        changes.apply(&mut entrypoints);
        let mut replaceable = false;

        for other in left {
            let InTheWay { link, .. } = other;
            let reason = other.reason();

            if link.area != Area::Bin {
                scope.warning(format_args!(
                    "{package}: {} is left out, since {reason}",
                    link.dest
                ));
                replaceable |= other.replaceable;
                continue;
            }

            // It is already run by another name.
            if ready
                .iter()
                .any(|r| r.link.area == Area::Bin && r.link.source == link.source)
            {
                continue;
            }

            let name = link.dest.as_str();
            replaceable |= other.replaceable;

            scope.warning(format_args!(
                "{package}: {} is not run by {name}, since {reason}",
                link.source
            ));

            let is_decided = entrypoints.explicit.iter().any(|entry| entry.name == name)
                || entrypoints
                    .modified
                    .iter()
                    .any(|entry| entry.name() == name);

            if is_decided {
                hint!(
                    scope,
                    "run it by another name with `stuva entry rename {} <NAME>`",
                    argument(name)
                );
            } else {
                run_by_another_name(scope, package, &link.source);
            }
        }

        if replaceable && let Some(command) = force.command() {
            hint!(
                scope,
                "use {} to replace what exists",
                command.with("--force")
            );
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
                .filter_map(|placed| expose::current(&fs, placed).transpose())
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
        run_blocking(move || Ok(edit::files(&fs, &dirs, &name, &before, &ready))).await
    }

    /// Put back what was exposed before, after failing to expose `ready`
    /// instead of it.
    ///
    /// This is not generated again, since what an earlier version of stuva came
    /// up with can be different from what is recorded for it.
    async fn restore(
        &self,
        scope: &Scope,
        name: &str,
        before: &Before,
        ready: &[Ready],
    ) -> Result<()> {
        let (fs, dirs) = (self.fs.clone(), self.dirs.clone());
        let (name, before) = (name.to_owned(), before.ready.clone());
        let scope = scope.clone();
        let replaced = ready.iter().map(|r| r.path.clone()).collect::<Vec<_>>();

        run_blocking(move || {
            // What made it fail can still be a problem, so nothing more than
            // what has to be is written.
            for ready in before.iter().filter(|ready| !ready.is_placed(&fs)) {
                expose::place(&fs, ready)?;
            }

            let mut told = Told::default();

            for path in replaced {
                if !before.iter().any(|ready| ready.path == path) {
                    expose::remove(&fs, &dirs, &name, &path, &mut told)?;
                }
            }

            told.tell(&scope);

            Ok(())
        })
        .await
    }

    /// Change what is exposed by something which is already installed, without
    /// touching what was unpacked. Returns what is different because of it.
    async fn expose_again(
        &self,
        scope: &Scope,
        same: &Install,
        mut install: NewInstall,
        exposure: &Exposure,
        command: Command,
    ) -> Result<Edits> {
        let name = install.name.clone();
        let version = install.version.clone();
        self.check_there(&name, &version).await?;

        let changing = Changing {
            install: same,
            exposure,
            changes: &install.changes,
            policy: &install.policy,
            force: Force::No(command).installing(),
        };

        let Prepared {
            ready,
            before: exposed_before,
            edits,
            exposing,
        } = self.prepare_change(scope, changing, None).await?;

        let replacing = self
            .replacing(&name, &version, install.policy.current, false)
            .await?;

        let carried = self.carry_to_installed(&name, &version).await?;

        let mut switched = None;

        let result = async {
            if let Some(replacing) = replacing {
                let to = self.made_from(same).await?;
                let replaced = self.replace(scope, replacing, to).await?;

                if let Some(snapshot) = replaced.snapshot() {
                    install.snapshot = snapshot;
                }

                switched = Some(replaced);
            }

            let placed = self.expose(scope, exposing).await?;
            self.db.install(install, placed).await
        }
        .await;

        match result {
            Ok(id) => {
                self.clean_assets(scope, Some(&name)).await;
                let carried = carried.into_iter().collect();
                self.switched(scope, &name, &version, id, switched, carried)
                    .await;
                Ok(edits)
            }
            Err(e) => {
                self.undo(scope, &name, switched, &exposed_before, &ready, carried)
                    .await;
                Err(e)
            }
        }
    }

    /// Finish switching to another install, or to have the same one in another
    /// way. It has been recorded by now, so nothing in here makes it fail.
    async fn switched(
        &self,
        scope: &Scope,
        name: &str,
        version: &str,
        id: InstallId,
        switched: Option<Replaced>,
        carried: Vec<(Leaving, Carried)>,
    ) {
        self.touch(name).await;

        // This comes first, since what is carried over is gone from there after.
        let gathered = match switched {
            Some(switched) => self.gather_late(scope, switched).await.map(Some),
            None => Ok(None),
        };

        for (leaving, carried) in carried {
            self.left(scope, leaving, carried, version).await;
        }

        let result = async {
            if let Some(switched) = gathered? {
                self.finish_replacing(switched, id).await?;
            }

            Ok::<_, Error>(())
        };

        if let Err(e) = result.await {
            let warning =
                format_args!("{name}: could not finish replacing what was in use before: {e:#}");
            tell::warn(scope, warning, &e);
        }
    }

    /// Undo having switched to another install, which leaves what it can't for
    /// when stuva runs the next time.
    async fn undo(
        &self,
        scope: &Scope,
        name: &str,
        switched: Option<Replaced>,
        before: &Before,
        ready: &[Ready],
        carried: Option<(Leaving, Carried)>,
    ) {
        if let Some(switched) = switched
            && let Err(e) = self.put_back(scope, switched).await
        {
            let warning = format_args!("could not put back what was in use before: {e:#}");
            tell::warn(scope, warning, &e);
        }

        if let Err(e) = self.restore(scope, name, before, ready).await {
            let warning = format_args!("could not restore what was exposed before: {e:#}");
            tell::warn(scope, warning, &e);
        }

        self.uncarry(scope, carried).await;
    }

    /// Remove what is left of the assets of a package that there no longer are,
    /// or of those which are global. Whatever that is because of has already been
    /// done, so it does not fail if this does. Returns where they were.
    async fn clean_assets(&self, scope: &Scope, package: Option<&str>) -> Vec<PathBuf> {
        let result = async {
            let assets = self.db.assets().await?;
            let (fs, dirs) = (self.fs.clone(), self.dirs.clone());
            let package = package.map(str::to_owned);
            let clean = move || stored::clean(&fs, &dirs, package.as_deref(), &assets);
            run_blocking(clean).await
        };

        result.await.unwrap_or_else(|e| {
            let of = package.map(|package| format!(" of {package}"));
            let of = of.unwrap_or_default();
            let warning =
                format_args!("could not remove assets{of} that are no longer used: {e:#}");
            tell::warn(scope, warning, &e);
            Vec::new()
        })
    }

    /// Whether what is in an asset is as it should be.
    async fn has_asset(&self, asset: &Asset) -> Result<bool> {
        let (fs, dirs, asset) = (self.fs.clone(), self.dirs.clone(), asset.clone());
        run_blocking(move || Ok(stored::intact(&fs, &dirs, &asset))).await
    }

    /// Make sure that what was unpacked for an install still is there.
    async fn check_there(&self, name: &str, version: &str) -> Result<()> {
        let dir = self.dirs.install(name, version);

        let there = {
            let (fs, dir) = (self.fs.clone(), dir.clone());
            run_blocking(move || {
                Ok(fs
                    .symlink_metadata(&dir)
                    .is_ok_and(|m| m.kind() == Kind::Dir))
            })
            .await?
        };

        if !there {
            fail!(Message::MissingInstall {
                name: name.to_owned(),
                version: version.to_owned(),
                dir
            });
        }

        Ok(())
    }

    /// Switch to another install. What has `--allow-missing` is `allows`. Returns
    /// what is different because of it.
    async fn switch(
        &self,
        scope: &Scope,
        install: &Install,
        force: Force,
        allow_missing: &[String],
        allows: Command,
    ) -> Result<Edits> {
        let Install { name, version, .. } = install;
        self.check_there(name, version).await?;

        let entrypoints = self.db.entrypoints(name).await?;
        let exposure = self.exposure(install, entrypoints).await?;
        let changes = agreed(name, version, &exposure.missing, allow_missing, allows)?;

        let edits = self
            .change(scope, install, &exposure, changes, None, force)
            .await?;
        forgotten(scope, name, &exposure.missing);
        unused(scope, name, version, &exposure.automatic);
        not_in_menu(scope, &exposure.left_out);
        not_by_name(scope, name, &exposure.taken);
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
        self.exposure_as(install, &install.name, entrypoints).await
    }

    /// Determine what an install exposes as if its package were called `name`.
    pub(super) async fn exposure_as(
        &self,
        install: &Install,
        name: &str,
        entrypoints: Entrypoints,
    ) -> Result<Exposure> {
        let policy = self.db.policy(&install.name).await?;
        let planned = self.db.links(install.id).await?;
        let dir = self.live(install).await?;
        let (fs, host) = (self.fs.clone(), self.host);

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
        let heuristics = self.heuristics().await?.clone();
        let taken = self.taken(&[&install.name, name]).await?;
        let name = name.to_owned();

        run_blocking(move || {
            let target = entry::Target {
                name: &name,
                resolved: &resolved,
                heuristics: &heuristics,
                host: &host,
                policy: &policy,
                planned: &planned,
                taken: &taken,
            };

            entrypoints.expose(&target, &|path| {
                coming.look(path, |path| File::on_disk(&fs, &dir, path))
            })
        })
        .await
    }

    /// Expose something from an install and make it the active one, unless it
    /// already is. If what changes has an icon, that is `picked`. Returns what
    /// is different because of it.
    async fn change(
        &self,
        scope: &Scope,
        install: &Install,
        exposure: &Exposure,
        changes: Changes,
        picked: Option<Picked>,
        force: Force,
    ) -> Result<Edits> {
        let result = self
            .change_exposed(scope, install, exposure, changes, picked, force)
            .await;

        // This is the one from before, or the new one if it did not work out.
        self.clean_assets(scope, Some(&install.name)).await;
        result
    }

    async fn change_exposed(
        &self,
        scope: &Scope,
        install: &Install,
        exposure: &Exposure,
        changes: Changes,
        picked: Option<Picked>,
        force: Force,
    ) -> Result<Edits> {
        let Install { name, version, .. } = install;
        let policy = self.db.policy(name).await?;

        let changing = Changing {
            install,
            exposure,
            changes: &changes,
            policy: &policy,
            force,
        };

        let Prepared {
            ready,
            before,
            edits,
            exposing,
        } = self.prepare_change(scope, changing, picked).await?;

        let given = self.given(install).await?;
        let replacing = self.replacing(name, version, policy.current, false).await?;
        let carried = self.carry_to_installed(name, version).await?;

        let mut switched = None;

        let result = async {
            if let Some(replacing) = replacing {
                let to = self.made_from(install).await?;
                switched = Some(self.replace(scope, replacing, to).await?);
            }

            let placed = self.expose(scope, exposing).await?;
            let snapshot = switched.as_ref().and_then(Replaced::snapshot);

            self.db
                .activate(name.clone(), install.id, placed, changes, snapshot)
                .await
        }
        .await;

        if result.is_ok() {
            self.touch_before(name, given, None).await;
            let carried = carried.into_iter().collect();
            self.switched(scope, name, version, install.id, switched, carried)
                .await;
        } else {
            self.undo(scope, name, switched, &before, &ready, carried)
                .await;
        }

        result.map(|()| edits)
    }

    /// Find every install of the package `<name>`, for what is not about any
    /// one of them.
    pub async fn package(&self, spec: &str) -> Result<Vec<Install>> {
        if let (name, Some(_)) = parse_spec(spec)? {
            fail!(Message::EveryVersion { name });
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

        fail!(Message::NotInUse {
            name: name.to_owned(),
            versions: versions_text(&installs)
        })
    }

    /// Change what is exposed by the install in use, because of a change to its
    /// entrypoints.
    ///
    /// This is not the time to give up on any other entrypoint, so what is
    /// missing is only left out for now.
    async fn change_entrypoints(
        &self,
        scope: &Scope,
        install: &Install,
        exposure: &Exposure,
        changes: Changes,
        picked: Option<Picked>,
        force: Force,
    ) -> Result<Edits> {
        let edits = self
            .change(scope, install, exposure, changes, picked, force)
            .await?;

        for Missing { name, reason, .. } in &exposure.missing {
            scope.warning(format_args!(
                "{name} is not exposed for now, since {reason}"
            ));
        }

        not_in_menu(scope, &exposure.left_out);

        Ok(edits)
    }

    /// Find a file to run in an install by what the user calls it.
    async fn runnable(&self, place: &Place<'_>, text: &str) -> Result<(RelativePathBuf, File)> {
        let what = format!("{} {}", place.name, place.version);

        let path = confine(RelativePath::new(""), text)
            .filter(|path| !path.as_str().is_empty())
            .with_context(|| Message::NotFileIn {
                text: text.to_owned(),
                what: what.clone(),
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
                fail!(Message::NoFileAt {
                    path,
                    what,
                    programs
                });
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
                .ok_or_else(|| {
                    Error::from(Message::NoNameToRun {
                        path: path.clone(),
                        installing,
                    })
                })?,
        };

        let option = if installing { "--entry" } else { "--as" };
        check_name(&name, option)?;
        self.check_unique(package, &name, option).await?;

        if let Some((existing, before)) = entrypoints.get(&name, planned) {
            let mut after = before.clone();
            after.apply(wanted.choices);

            if existing == Some(&path) && after == *before {
                return Ok(Named::Same(name));
            }

            let runs = existing
                .map(|path| format!(" which runs {path}"))
                .unwrap_or_default();

            fail!(Message::AlreadyEntrypoint {
                name,
                package: package.to_owned(),
                runs
            });
        }

        let kind = match (wanted.choices.kind, file.kind(&self.host, policy.platform)) {
            (Some(kind), _) | (None, Ok(kind)) => kind,
            (None, Err(reason)) if installing => {
                let programs = self.programs(place).await?;
                fail!(Message::NotRunnable {
                    path,
                    reason,
                    programs,
                    installing
                });
            }
            (None, Err(reason)) => {
                fail!(Message::NotRunnable {
                    path,
                    reason,
                    programs: String::new(),
                    installing
                })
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
    async fn ask_for_menu(&self, entry: &mut Entrypoint, scope: &Scope) -> Result<()> {
        let name = &entry.name;
        let question = format!("add {name} to the menu of applications?");
        let instead = format!("use --desktop to add {name} to the menu of applications");
        entry.choices.desktop = self.ask(question, instead.clone(), scope).await?;

        if entry.choices.desktop.is_none() && !scope.can_ask() {
            scope.hint(instead);
        }

        Ok(())
    }

    /// Look at a file in an install.
    pub async fn file(&self, install: &Install, path: &RelativePath) -> Result<Option<File>> {
        let dir = self.live(install).await?;
        let (fs, path) = (self.fs.clone(), path.to_owned());
        run_blocking(move || File::on_disk(&fs, &dir, &path)).await
    }

    /// Name something to run in a package.
    pub async fn add_entrypoint(
        &self,
        scope: &Scope,
        env: &Env,
        spec: &str,
        path: Option<&str>,
        options: AddOptions,
    ) -> Result<()> {
        let _guard = self.commit.lock().await;

        let install = self.in_use(spec).await?;
        let what = format!("{} {}", install.name, install.version);
        scope
            .step(format_args!("adding to {what}"))
            .run_async(|scope| async move {
                let scope = &scope;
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

                        if !candidates.is_empty() && scope.can_ask() {
                            tell::phase(scope, "waiting");
                            let instead = format!("use `stuva entry add {} <path>`", install.name);

                            let Some(chosen) = choose(
                                scope,
                                &format!("Programs in {what}:"),
                                &candidates,
                                &instead,
                            )
                            .await?
                            else {
                                fail!(Message::Cancelled { what: "entrypoint" });
                            };

                            chosen.clone()
                        } else {
                            let programs = format_programs(&candidates);
                            fail!(Message::WhichFile { what, programs });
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
                        self.done(
                            scope,
                            format!("{name} already is an entrypoint of {}", install.name),
                        );
                        return Ok(());
                    }
                };

                if ask {
                    self.ask_for_menu(&mut entry, scope).await?;
                }

                tell::phase(scope, "adding");
                let name = entry.name.clone();

                if entry.choices.kind == Some(entry::Kind::Link) && !entry.choices.env.is_empty() {
                    fail!(Message::EnvOnLink { name });
                }

                let instead = self.db.exposed(install.id).await?.iter().any(|placed| {
                    placed.link.area == Area::Bin && placed.link.dest == name.as_str()
                });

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
                    self.check_capabilities(&install, link, &entry.choices)
                        .await?;
                }

                let edits = self
                    .change_entrypoints(
                        scope,
                        &install,
                        &exposure,
                        changes,
                        options.icon,
                        options.force.into(),
                    )
                    .await?;

                if let Some(link) = link {
                    self.tell_wine(scope, env, &install.name, link, None, &entry.choices)
                        .await?;
                }

                if entry.choices.capabilities.is_some() {
                    let source = link.map(|link| link.source.clone());
                    self.touch_before(&install.name, source, Some(&name)).await;
                }

                let state = self
                    .state(
                        scope,
                        env,
                        &install,
                        &policy,
                        &exposure,
                        &name,
                        &entry.choices,
                    )
                    .await?;

                let instead = if instead {
                    ", instead of the automatic one"
                } else {
                    ""
                };

                self.done_with(
                    scope,
                    format!("Added {name} to {what}, {state}{instead}"),
                    edits.describe(),
                );
                Ok(())
            })
            .await
    }

    /// Change something that a package is run by.
    pub async fn edit_entrypoint(
        &self,
        scope: &Scope,
        env: &Env,
        spec: &str,
        name: &str,
        options: EditOptions,
    ) -> Result<()> {
        let _guard = self.commit.lock().await;

        let install = self.in_use(spec).await?;
        let package = &install.name;
        let what = format!("{package} {}", install.version);
        let install = &install;

        scope
            .step(format_args!("changing {name} in {package}"))
            .run_async(|scope| async move {
                let scope = &scope;
                let policy = self.db.policy(package).await?;
                let before = self.db.entrypoints(package).await?;
                let planned = self.automatic(install, &before).await?;
                let mut after = before.clone();

                let place = Place {
                    name: package,
                    version: &install.version,
                    policy: &policy,
                    contents: Contents::Installed(install),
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
                let chooses_capabilities = options.choices.capabilities.is_some();

                let (target, choices) = if let Some(i) =
                    before.explicit.iter().position(|entry| entry.name == name)
                {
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
                    let mut entry = match before.modified.iter().find(|entry| entry.name() == name)
                    {
                        Some(entry) => entry.clone(),
                        None if is_automatic(&before, &policy, &planned, name)
                            || (options.reset && before.removed.contains(name)) =>
                        {
                            Modified::new(name)
                        }
                        None => return Err(self.not_an_entrypoint(install, name).await?),
                    };

                    if options.reset {
                        entry = Modified::new(&entry.automatic);
                        changes.reset.push(entry.automatic.clone());
                    }

                    let link = planned.iter().find(|link| {
                        link.area == Area::Bin && link.dest == entry.automatic.as_str()
                    });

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
                    Some(picked) if picked.image.is_some() => {
                        !self.has_asset(&picked.asset).await?
                    }
                    _ => false,
                };

                // They can be missing even if they have been chosen before.
                if chooses_capabilities {
                    let before = after.get(&target, &planned).and_then(|(path, _)| path);
                    let before = before.map(RelativePath::to_owned);
                    self.touch_before(package, before, Some(&target)).await;
                }

                if after == before && !restores_icon {
                    self.done(scope, format!("{name} in {what} already is like that"));
                    return Ok(());
                }

                if target != name {
                    check_name(&target, "--as")?;
                    self.check_unique(package, &target, "--as").await?;

                    if before.get(&target, &planned).is_some()
                        || is_automatic(&before, &policy, &planned, &target)
                    {
                        fail!(Message::EntrypointTaken {
                            target,
                            package: package.to_owned()
                        });
                    }
                }

                if choices.kind == Some(entry::Kind::Link) && !choices.env.is_empty() {
                    fail!(Message::EnvOnLink { name: target });
                }

                let exposure = self.exposure(install, after).await?;

                if let Some(missing) = exposure.missing.iter().find(|m| m.name == target) {
                    fail!(Message::NothingToRun {
                        reason: missing.reason.to_string(),
                        has_kind: choices.kind.is_some(),
                        target
                    });
                }

                let link = exposure.program(&target);

                if let Some(link) = link {
                    Self::check_wine(link, chooses_wine, chooses_prefix)?;

                    if chooses_capabilities {
                        self.check_capabilities(install, link, &choices).await?;
                    }
                }

                let edits = self
                    .change_entrypoints(
                        scope,
                        install,
                        &exposure,
                        changes,
                        options.icon,
                        options.force.into(),
                    )
                    .await?;

                if let Some(link) = link {
                    let before = before.get(name, &planned);
                    let before = before.map(|(_, choices)| choices.clone());
                    let before = before.unwrap_or_default();

                    self.tell_wine(scope, env, package, link, Some(&before), &choices)
                        .await?;
                }

                let state = self
                    .state(scope, env, install, &policy, &exposure, &target, &choices)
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
                self.done_with(
                    scope,
                    format!("{verb} {name}{renamed} in {what}, {state}{again}"),
                    edits.describe(),
                );
                Ok(())
            })
            .await
    }

    /// Describe how something is run after changing it, and warn about what
    /// might not be as expected.
    #[expect(clippy::too_many_arguments)]
    async fn state(
        &self,
        scope: &Scope,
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
            scope.warning(format_args!(
                "{} is not marked as something that can be run, so it fails until it is",
                link.source
            ));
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
                    self.done(
                        scope,
                        format!(
                            "{name} is not in the menu of applications, which is where {unused} used"
                        ),
                    );
                    hint!(scope, "use --desktop to add {name} to it");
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
    async fn not_an_entrypoint(&self, install: &Install, name: &str) -> Result<Error> {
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

        Ok(Error::from(Message::OnlyHas {
            name: name.to_owned(),
            package: install.name.clone(),
            available,
        }))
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

                        if let Some(file) = File::on_disk(&fs, &dir, path)?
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
    pub async fn remove_entrypoint(&self, scope: &Scope, spec: &str, name: &str) -> Result<()> {
        let _guard = self.commit.lock().await;

        let install = self.in_use(spec).await?;
        let package = &install.name;
        let install = &install;

        scope
            .step(format_args!("removing {name} from {package}"))
            .run_async(|scope| async move {
                let scope = &scope;
                let policy = self.db.policy(package).await?;
                let mut entrypoints = self.db.entrypoints(package).await?;
                let planned = self.automatic(install, &entrypoints).await?;
                let mut changes = Changes::default();

                if entrypoints.origin(name) == Origin::Explicit {
                    entrypoints.explicit.retain(|entry| entry.name != name);
                    changes.forget.push(name.to_owned());
                } else {
                    let modified = entrypoints.modified.iter().find(|e| e.name() == name);

                    let automatic = match modified {
                        Some(entry) => entry.automatic.clone(),
                        None if is_automatic(&entrypoints, &policy, &planned, name) => {
                            name.to_owned()
                        }
                        None => return Err(self.not_an_entrypoint(install, name).await?),
                    };

                    entrypoints.modified.retain(|e| e.automatic != automatic);
                    entrypoints.removed.insert(automatic.clone());
                    changes.reset.push(automatic.clone());
                    changes.remove = Some(automatic);
                }

                let exposure = self.exposure(install, entrypoints).await?;
                let edits = self
                    .change_entrypoints(
                        scope,
                        install,
                        &exposure,
                        changes,
                        None,
                        Force::with_use(install),
                    )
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

                self.done_with(
                    scope,
                    format!("Removed {name} from {package}{instead}"),
                    edits.describe(),
                );
                Ok(())
            })
            .await
    }

    /// List what packages are run by, which is all of them by default.
    pub async fn list_entrypoints(&self, scope: &Scope, spec: Option<&str>) -> Result<Vec<Listed>> {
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
            let active = installs.iter().find(|i| i.name == package && i.active);
            let version = active.map(|install| install.version.clone());

            if let Some(install) = active {
                planned = match self.automatic(install, &entrypoints).await {
                    Ok(planned) => planned,
                    // The rest of it is still of use.
                    Err(e) => {
                        tell::warn(scope, format_args!("{e:#}"), &e);
                        self.db.links(install.id).await?
                    }
                };

                for Placed { link, .. } in self.db.exposed(install.id).await? {
                    if link.area != Area::Bin {
                        continue;
                    }

                    listed.push(Listed {
                        package: package.to_owned(),
                        version: version.clone(),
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
                        version: version.clone(),
                        name: name.to_owned(),
                        path: path.map(|path| path.to_string()),
                        kind: choices.kind,
                        origin: entrypoints.origin(name),
                    });
                }
            }

            out.extend(listed);
        }

        out.sort_by(|a, b| a.name.cmp(&b.name).then_with(|| a.package.cmp(&b.package)));
        Ok(out)
    }

    /// The packages which have something by `name` that is run by it, which
    /// are the ones that expose it or that it has been decided about in. Those
    /// in `removed` are the ones where it is an automatic one which has been
    /// removed.
    async fn entry_owners(&self, name: &str) -> Result<(Vec<String>, Vec<String>)> {
        let installs = self.db.installs().await?;

        let packages = installs
            .iter()
            .map(|i| i.name.as_str())
            .collect::<BTreeSet<_>>();

        let mut owners = Vec::new();
        let mut removed = Vec::new();

        for package in packages {
            let entrypoints = self.db.entrypoints(package).await?;

            let mut has = entrypoints.explicit.iter().any(|entry| entry.name == name)
                || entrypoints
                    .modified
                    .iter()
                    .any(|entry| entry.name() == name);

            if !has && let Some(install) = installs.iter().find(|i| i.name == package && i.active) {
                has = self
                    .db
                    .exposed(install.id)
                    .await?
                    .iter()
                    .any(|placed| placed.link.area == Area::Bin && placed.link.dest == name);
            }

            if has {
                owners.push(package.to_owned());
            } else if entrypoints.removed.contains(name) {
                removed.push(package.to_owned());
            }
        }

        Ok((owners, removed))
    }

    /// What packages other than those in `except` run, by name. Nothing else is
    /// run by those names, since they are what entrypoints are told apart by.
    async fn taken(&self, except: &[&str]) -> Result<BTreeMap<String, String>> {
        let installs = self.db.installs().await?;

        let packages = installs
            .iter()
            .map(|i| i.name.as_str())
            .filter(|name| !except.contains(name))
            .collect::<BTreeSet<_>>();

        let mut taken = BTreeMap::new();

        for package in packages {
            let entrypoints = self.db.entrypoints(package).await?;
            let explicit = entrypoints.explicit.iter().map(|entry| entry.name.clone());
            let modified = entrypoints.modified.iter().map(|e| e.name().to_owned());
            let mut names = explicit.chain(modified).collect::<Vec<_>>();

            if let Some(install) = installs.iter().find(|i| i.name == package && i.active) {
                let exposed = self.db.exposed(install.id).await?.into_iter();
                let bin = exposed.filter(|placed| placed.link.area == Area::Bin);
                names.extend(bin.map(|placed| placed.link.dest.into_string()));
            }

            for name in names {
                taken.entry(name).or_insert_with(|| package.to_owned());
            }
        }

        Ok(taken)
    }

    /// The package that what is run by `name` belongs to. Names are unique, but
    /// several packages can have something by the same name if earlier versions
    /// of stuva let them, in which case the one which exposes it goes first.
    pub async fn entry_package(&self, name: &str) -> Result<String> {
        let (mut owners, mut removed) = self.entry_owners(name).await?;

        // What has been removed only counts if there is nothing else.
        if owners.is_empty() {
            owners = std::mem::take(&mut removed);
        }

        if owners.len() > 1 {
            let installs = self.db.installs().await?;

            for install in installs
                .iter()
                .filter(|i| i.active && owners.contains(&i.name))
            {
                let exposed = self.db.exposed(install.id).await?;

                if exposed
                    .iter()
                    .any(|placed| placed.link.area == Area::Bin && placed.link.dest == name)
                {
                    return Ok(install.name.clone());
                }
            }
        }

        match owners.len() {
            0 => {
                let of = match self.find(name).await {
                    Ok(installs) => installs.first().map(|i| i.name.clone()),
                    Err(..) => None,
                };

                fail!(Message::NoEntrypoint {
                    name: name.to_owned(),
                    of
                });
            }
            1 => Ok(owners.remove(0)),
            _ => fail!(Message::SeveralEntrypoints {
                name: name.to_owned(),
                packages: owners
            }),
        }
    }

    /// Make sure that no other package than `package` has something run by
    /// `name`, since it is what they are told apart by.
    async fn check_unique(&self, package: &str, name: &str, option: &'static str) -> Result<()> {
        let (owners, _) = self.entry_owners(name).await?;

        if let Some(other) = owners.into_iter().find(|owner| owner != package) {
            fail!(Message::EntrypointElsewhere {
                name: name.to_owned(),
                package: other,
                option
            });
        }

        Ok(())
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
                fail!(Message::OtherInstalled {
                    name,
                    version,
                    available
                });
            }
        }

        Ok(installs)
    }

    /// Use another install of a package.
    pub async fn activate(
        &self,
        scope: &Scope,
        spec: &str,
        force: bool,
        allow_missing: &[String],
    ) -> Result<()> {
        let installs = self.find(spec).await?;

        let install = match installs.as_slice() {
            [install] => install,
            [Install { name, .. }, ..] => fail!(Message::SeveralVersions {
                name: name.clone(),
                versions: versions_text(&installs),
            }),
            [] => fail!(Message::NotInstalled {
                spec: spec.to_owned()
            }),
        };

        let Install { name, version, .. } = install;
        scope
            .step(format_args!("switching to {name} {version}"))
            .run_async(|scope| async move {
                let scope = &scope;
                let _guard = self.commit.lock().await;
                let edits = self
                    .switch(scope, install, force.into(), allow_missing, Command::This)
                    .await?;
                self.done_with(scope, format!("Using {name} {version}"), edits.describe());
                Ok(())
            })
            .await
    }

    /// Remove installs of one package. Nothing is removed if any of them is
    /// refused.
    pub async fn remove(
        &self,
        scope: &Scope,
        installs: &[Install],
        force: bool,
    ) -> Vec<Result<()>> {
        let force = Force::from(force);
        let _guard = self.commit.lock().await;

        let mut removable = Vec::new();
        let mut refused = Vec::new();
        let mut errors = Vec::new();

        for install in installs {
            let Install { name, version, .. } = install;
            let step = scope.step(format_args!("removing {name} {version}"));

            match self.check_removable(&step, install, installs, &force).await {
                Ok(()) => removable.push((install, step)),
                Err(e) => {
                    step.fail();
                    refused.push(version.as_str());
                    errors.push(Err(e));
                }
            }
        }

        if !refused.is_empty() {
            for (Install { name, version, .. }, step) in removable {
                self.done(
                    &step,
                    format!(
                        "{name} {version} was left as it is, since {} can't be removed",
                        refused.join(", ")
                    ),
                );

                step.skip("left as it is");
            }

            return errors;
        }

        let mut results = Vec::new();

        for (install, step) in removable {
            let result = self.remove_install(&step, install).await.map(drop);
            results.push(tell::end(step, result));
        }

        results
    }

    /// Remove an install without looking at what is in it. Returns how large it
    /// was.
    async fn remove_install(&self, scope: &Scope, install: &Install) -> Result<u64> {
        let Install { name, version, .. } = install;
        let dir = self.dirs.install(name, version);
        tell::phase(scope, "removing");

        let live = self.live(install).await?;
        let before = self.there(self.db.exposed(install.id).await?).await?;
        let nothing = Arc::<[Ready]>::default();

        let mut edits = Edits {
            files: self.different(name, &before, &nothing).await?,
            ..Edits::default()
        };

        let size = {
            let (fs, path) = (self.fs.clone(), dir.clone());
            run_blocking(move || dir_size(&fs, &[&path, &live])).await?
        };

        let exposing = self
            .stage_exposed(self.stage_changes(), name, &nothing, &before)
            .await?;

        let taken = self.take_away(scope, install).await?;

        // What is left behind if this is interrupted is replaced if the same
        // version is installed again.
        let result = async {
            self.expose(scope, exposing).await?;
            self.db.delete_install(name.clone(), version.clone()).await
        }
        .await;

        if let Err(e) = result {
            if let Some(taken) = taken {
                let fs = self.fs.clone();

                if let Err(e) = run_blocking(move || taken.undo(&fs)).await {
                    let warning = format_args!("could not put back what was in use: {e:#}");
                    tell::warn(scope, warning, &e);
                }
            }

            if let Err(e) = self.restore(scope, name, &before, &[]).await {
                let warning = format_args!("could not restore what was exposed before: {e:#}");
                tell::warn(scope, warning, &e);
            }

            return Err(e);
        }

        let icons = self.clean_assets(scope, Some(name)).await;
        edits.removed.extend(icons.into_iter().map(Removed::Icon));
        edits.removed.push(Removed::Directory(dir.clone()));

        let fs = self.fs.clone();

        run_blocking(move || {
            if let Some(taken) = taken {
                taken.finish(&fs)?;
            }

            remove_unpacked(&fs, &dir)
        })
        .await?;

        // This also has what its programs have saved, so it comes after
        // everything else that can fail.
        let prefix = if self.db.installs_of(name).await?.is_empty() {
            let (fs, path) = (self.fs.clone(), self.dirs.prefix(name).dir);

            run_blocking(move || remove_prefix(&fs, &path))
                .await
                .with_context(|| Message::PrefixLeft {
                    name: name.clone(),
                    version: version.clone(),
                })?
        } else {
            None
        };

        let prefix = prefix.unwrap_or_default();

        self.done_with(
            scope,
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
        scope: &Scope,
        install: &Install,
        removing: &[Install],
        force: &Force,
    ) -> Result<()> {
        let Install { name, version, .. } = install;

        let Force::No(command) = force else {
            return Ok(());
        };

        let rules = self.db.rules(name).await?;
        let (files, differences) = self.compare(install, rules, scope).await?;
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
                        unpack::is_same(&fs, &path.to_path(&dir), &other).unwrap_or(false)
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
            return Ok(());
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

        let undecided = (!undecided.is_empty())
            .then(|| kept::arguments(undecided.get(..SHOWN).unwrap_or(&undecided)));

        let mut moved = None;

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
                (None, Some(other)) => {
                    moved = Some(other.version.clone());
                    String::from("\nthis is the only copy of what is kept")
                }
                (None, None) => String::from("\nthis is the only copy of what is kept"),
            });
        }

        fail!(Message::HasChanged {
            name: name.clone(),
            version: version.as_str().into(),
            changes: list.into(),
            undecided: undecided.map(String::into_boxed_str),
            other: moved.map(String::into_boxed_str),
            command: command.clone()
        });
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
    pub async fn prune(&self, scope: &Scope, installs: Vec<Install>, force: bool) -> Pruned {
        self.prune_with(scope, installs, |_| force.into()).await
    }

    async fn prune_with(
        &self,
        scope: &Scope,
        installs: Vec<Install>,
        force: impl Fn(&Install) -> Force,
    ) -> Pruned {
        let mut pruned = Pruned::default();

        for install in superseded(installs, self.config.keep_versions) {
            match self.remove_old(scope, &install, &force(&install)).await {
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
    async fn remove_old(&self, scope: &Scope, install: &Install, force: &Force) -> Result<u64> {
        let _guard = self.commit.lock().await;
        let step = scope.step(format_args!(
            "removing {} {}",
            install.name, install.version
        ));

        let result = async {
            self.check_removable(&step, install, slice::from_ref(install), force)
                .await?;
            self.remove_install(&step, install).await
        }
        .await;

        tell::end(step, result)
    }

    /// Remove old installs of what was just updated. The updates are in place,
    /// so nothing that goes wrong here makes them fail.
    async fn prune_updated(&self, scope: &Scope, names: BTreeSet<String>) {
        let mut errors = Vec::new();

        match self.db.installs().await {
            Ok(mut installs) => {
                installs.retain(|i| names.contains(&i.name));

                let force = |install: &Install| {
                    let command = format!("stuva prune {}", argument(&install.name));
                    Force::No(Command::Other(command.into()))
                };

                let pruned = self.prune_with(scope, installs, force).await;

                if pruned.installs > 0 {
                    self.done(scope, pruned.freed());
                }

                errors.extend(pruned.errors);
            }
            Err(e) => errors.push(e),
        }

        for e in errors {
            let warning = format_args!("could not clean up old installs: {e:#}");
            drop(tell::warn(scope, warning, &e).hint("use `stuva prune` to try again"));
        }
    }

    /// Find everything that is different in an install.
    async fn compare(
        &self,
        install: &Install,
        rules: Rules,
        scope: &Scope,
    ) -> Result<(Vec<FileRow>, Vec<Difference>)> {
        let files = self.db.files(install.id).await?;
        let total = files.iter().map(|f| f.size).sum::<i64>();
        let progress = Progress::bytes(scope, "checking", u64::try_from(total).ok());
        self.differences(install, rules, true, Some(&progress))
            .await
    }

    /// Check if anything has changed since it was installed, after correcting
    /// what is exposed if that has been moved.
    pub async fn verify(
        &self,
        scope: &Scope,
        installs: Vec<Install>,
    ) -> Result<(Vec<Option<Verified>>, Vec<Error>)> {
        let (mut stale, errors) = self.correct(scope, &installs).await?;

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
                let name = format!("{} {}", install.name, install.version);
                (name, (has_assets, install, stale))
            })
            .collect();

        let app = self;

        let results = self
            .parallel(
                scope,
                "verify",
                installs,
                |scope, (has_assets, install, stale)| async move {
                    let rules = app.db.rules(&install.name).await?;
                    let (files, differences) = app.compare(&install, rules, &scope).await?;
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

                            hint!(
                                scope,
                                "use `stuva use {name}@{version}` to restore what it is run from"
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
                        let used = entrypoints
                            .icons()
                            .map(|asset| asset.id)
                            .collect::<Vec<_>>();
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
                            changed.push((fate(&fs, &current), path_text(&current)?));
                        }

                        changed.extend(
                            exposed
                                .into_iter()
                                .filter(|placed| !expose::intact(&fs, &dirs, &dir, placed))
                                .map(|placed| (fate(&fs, Path::new(&placed.path)), placed.path)),
                        );

                        // Several of them can have the same file.
                        let assets = assets
                            .iter()
                            .filter(|asset| !stored::intact(&fs, &dirs, asset))
                            .map(|asset| {
                                let path = dirs.asset(asset);
                                Ok((fate(&fs, &path), path_text(&path)?))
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
                },
            )
            .await;

        Ok((results, errors))
    }

    /// Look for newer versions of what is installed. Packages which are not
    /// from GitHub are skipped.
    pub async fn outdated(
        &self,
        scope: &Scope,
        installs: Vec<Install>,
        prereleases: bool,
    ) -> Vec<Option<Update>> {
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

        let installs = newest
            .into_values()
            .map(|install| {
                let mut what = format!("{} {}", install.name, install.version);

                if let Some(repo) = &install.repo {
                    what.push_str(&format!(" from {repo}"));
                }

                (what, install)
            })
            .collect();

        let results = self
            .parallel(
                scope,
                "look for updates",
                installs,
                |scope, install| async move {
                    tell::phase(&scope, "looking up");
                    self.outdated_one(&install, prereleases, &scope).await
                },
            )
            .await;

        results
            .into_iter()
            .filter(|result| !matches!(result, Some(None)))
            .map(Option::flatten)
            .collect()
    }

    async fn outdated_one(
        &self,
        install: &Install,
        prereleases: bool,
        scope: &Scope,
    ) -> Result<Option<Update>> {
        let (Some(repo), Some(tag)) = (&install.repo, &install.tag) else {
            tracing::debug!("{} is not from GitHub", install.name);
            return Ok(None);
        };

        if !Tag::parse(tag).versioned {
            scope.note(format_args!(
                "can't tell if there is anything newer than {} {}, since it is not a version",
                install.name, install.version
            ));
            return Ok(None);
        }

        let policy = self.db.policy(&install.name).await?;
        let pattern = policy.release.as_deref();

        let found =
            |releases: &[github::Release]| github::has_related(releases, tag, prereleases, pattern);

        let releases = self.github.releases(repo, found, scope).await?;

        let options = Options {
            asset: policy.asset.clone(),
            previous: Some(install.clone()),
            ..Options::default()
        };

        for release in
            github::newer_matching(&releases, tag, &install.version, prereleases, pattern)
        {
            let what = format!("{} of {repo}", release.tag_name);

            // Files are often added some time after the release itself is made.
            if let Err(e) = self.pick(release, &options, policy.platform) {
                tracing::debug!("skipping {what}: {e:#}");
                continue;
            }

            return Ok(Some(Update {
                install: install.clone(),
                version: Tag::parse(&release.tag_name).version,
                release: release.clone(),
            }));
        }

        Ok(None)
    }

    /// Install updates. What the user has decided on is only allowed to disappear
    /// if it is in `allow_missing`.
    pub async fn update(
        &self,
        scope: &Scope,
        updates: Vec<Update>,
        allow_missing: &[String],
    ) -> Vec<Option<()>> {
        let names = updates
            .iter()
            .map(|update| update.install.name.clone())
            .collect::<Vec<_>>();

        let updates = updates
            .into_iter()
            .map(|update| (update.install.name.clone(), update))
            .collect();

        let results = self
            .parallel(scope, "update", updates, |scope, update| {
                let options = Options {
                    previous: Some(update.install.clone()),
                    allow_missing: allow_missing.to_vec(),
                    ..Options::default()
                };

                async move {
                    tell::phase(&scope, "resolving");
                    let policy = self.db.policy(&update.install.name).await?;
                    let options = Options {
                        asset: policy.asset.clone(),
                        ..options
                    };
                    let repo = update.install.repo.clone().unwrap_or_default();
                    let resolved = self
                        .resolve_release(
                            repo,
                            update.release,
                            &options,
                            policy.platform,
                            false,
                            policy.asset,
                            policy.release,
                            &scope,
                        )
                        .await?;
                    self.install_resolved(resolved, &options, &scope).await
                }
            })
            .await;

        let updated = names
            .into_iter()
            .zip(&results)
            .filter(|(_, result)| result.is_some())
            .map(|(name, _)| name)
            .collect();

        self.prune_updated(scope, updated).await;
        results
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
    pub fn tell_swept(&self, scope: &Scope, swept: &Swept) {
        let removed = swept.files.iter().cloned().map(Removed::File).collect();

        let edits = Edits {
            removed,
            ..Edits::default()
        };

        self.done_with(scope, swept.describe(), edits.describe());
    }
}

/// Keeps any other stuva from changing anything for as long as it is kept
/// around. There is nothing to keep from changing when nothing is changed.
pub struct Locked {
    _lock: Option<Lock>,
}

/// What to run on, depending on if it is to be changed.
struct Rehearsal {
    fs: Arc<Filesystem>,
    dry: Option<Staged>,
    locked: Option<Lock>,
}

impl Rehearsal {
    /// Run on top of `fs` without changing it. What is there is locked right
    /// away, since it is copied before anything is done.
    async fn new(scope: &Scope, fs: &Arc<Filesystem>, dirs: &Dirs) -> Result<Self> {
        let staged = Staged::new((**fs).clone());
        let (fs, path) = (fs.clone(), dirs.lock.clone());
        let waiting = scope.clone();

        let locked = run_blocking(move || {
            let context = || Message::Reading {
                path: path.to_owned(),
            };

            // Locking it creates the file. Nothing else can have been running if
            // that is missing.
            match optional(fs.symlink_metadata(&path)).with_context(context)? {
                Some(..) => take_lock(&fs, &path, || waiting.note(WAITING)).map(Some),
                None => Ok(None),
            }
        })
        .await?;

        Ok(Self {
            fs: Arc::new(staged.clone().into()),
            dry: Some(staged),
            locked,
        })
    }
}

async fn has_database(fs: &Arc<Filesystem>, dirs: &Dirs) -> Result<bool> {
    let (fs, path) = (fs.clone(), dirs.database.clone());

    run_blocking(move || {
        let found = optional(fs.symlink_metadata(&path));
        let found = found.with_context(|| Message::Reading {
            path: path.to_owned(),
        })?;
        Ok(found.is_some())
    })
    .await
}

/// Take the lock at `path`, after telling that it is `waiting` if it has to.
fn take_lock(fs: &Filesystem, path: &Path, waiting: impl FnOnce()) -> Result<Lock> {
    let context = || Message::Locking {
        path: path.to_owned(),
    };

    if let Some(lock) = fs.try_lock(path).with_context(context)? {
        return Ok(lock);
    }

    waiting();
    fs.lock(path).with_context(context)
}

/// What is told when what was carried over to another install can't be undone.
const UNDOING: &str = "could not undo what was carried over to another install";

/// What is told while another stuva holds the lock.
const WAITING: &str = "waiting for another stuva to finish";

/// How many files or directories are told about at once.
const SHOWN: usize = 10;

/// What happened to something which is not as it was made.
fn fate(fs: &Filesystem, path: &Path) -> &'static str {
    match optional(fs.symlink_metadata(path)) {
        Ok(None) => "missing",
        _ => "replaced",
    }
}

/// Put back installs which were being replaced when stuva was interrupted, if
/// there is nothing instead of them. What is kept is in there.
fn recover(fs: &Filesystem, staging: &Path) -> Result<()> {
    let entries = |dir: &Path| {
        let entries = optional(crate::fs::read_dir(fs, dir)).with_context(|| Message::Reading {
            path: dir.to_owned(),
        })?;
        Ok::<_, Error>(entries.unwrap_or_default())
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
                let path = install
                    .path
                    .strip_prefix(&replaced.path)
                    .ok()
                    .with_context(|| Message::NotIn {
                        path: install.path.clone(),
                        dir: replaced.path.clone(),
                    })?;
                let path = packages.join(path);

                if optional(fs.symlink_metadata(&path))
                    .with_context(|| Message::Reading {
                        path: path.to_owned(),
                    })?
                    .is_some()
                {
                    continue;
                }

                if let Some(parent) = path.parent() {
                    fs.create_dir_all(parent)
                        .with_context(|| Message::Creating {
                            path: parent.to_owned(),
                        })?;
                }

                fs.rename(&install.path, &path)
                    .with_context(|| Message::PuttingBackAt {
                        path: path.to_owned(),
                    })?;
            }
        }
    }

    Ok(())
}

/// Undo having carried something over, which does not lose anything if it
/// fails.
fn undo(fs: &Filesystem, carried: Carried) -> Result<()> {
    carried.undo(fs)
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
fn locate(asset: &github::Asset, release: &github::Release) -> Result<Location> {
    Ok(Location::Release {
        url: parse_url(asset)?,
        asset: asset.clone(),
        others: release.assets.clone(),
    })
}

fn parse_url(asset: &github::Asset) -> Result<Url> {
    Url::parse(&asset.browser_download_url).with_context(|| Message::BadAssetUrl {
        name: asset.name.clone(),
    })
}

/// The command which installs something from a release.
fn install_release(repo: &str, tag: &str) -> String {
    format!("stuva install {}", argument(&format!("{repo}@{tag}")))
}

/// Whether everything that is needed regardless of the strategy is known, so
/// that there is a point in asking about the rest.
fn is_complete(identity: &Identity, tree: &Tree) -> bool {
    identity.name.is_some() && identity.version.is_some() && tree.rejected.is_empty()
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
fn check_name(name: &str, option: &'static str) -> Result<()> {
    if identify::clean(name).as_deref() != Some(name) {
        fail!(Message::BadProgramName {
            name: name.to_owned(),
            option
        });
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
/// on that is missing, which `command` has an option for. Returns what to forget
/// about because of it.
fn agreed(
    name: &str,
    version: &str,
    missing: &[Missing],
    allowed: &[String],
    command: Command,
) -> Result<Changes> {
    if !missing.iter().all(|m| allowed.contains(&m.name)) {
        let list = missing
            .iter()
            .map(|Missing { name, reason, .. }| format!("\n  {name}: {reason}"))
            .collect::<String>();

        let options = missing
            .iter()
            .map(|missing| format!("--allow-missing {}", missing.name))
            .collect::<Vec<_>>()
            .join(" ");

        fail!(Message::WouldDisappear {
            name: name.to_owned(),
            version: version.to_owned(),
            list: list.into(),
            options,
            command,
        });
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
fn forgotten(scope: &Scope, package: &str, missing: &[Missing]) {
    for Missing {
        name,
        automatic,
        reason,
    } in missing
    {
        match automatic {
            Some(..) => {
                scope.note(format_args!(
                    "{package}: the changes to {name} are gone, since {reason}"
                ));
            }
            None => scope.note(format_args!(
                "{package}: the entrypoint {name} is gone, since {reason}"
            )),
        }
    }
}

/// Warn about what the user has told about files which makes no difference to
/// an install.
fn unused(scope: &Scope, package: &str, version: &str, automatic: &Applied) {
    for Unused {
        classification,
        reason,
        ..
    } in &automatic.unused
    {
        scope.warning(format_args!(
            "{package}: {} as {} makes no difference to {version}, since {reason}",
            classification.path,
            classification.describe()
        ));
    }
}

/// Tell about what is not run by its name since another package is, and how to
/// run it by another one.
fn not_by_name(scope: &Scope, package: &str, taken: &[entry::Taken]) {
    for entry::Taken { name, path, by } in taken {
        scope.warning(format_args!(
            "{package}: {path} is not run by {name}, since {by} runs something by that name"
        ));
        run_by_another_name(scope, package, path);
    }
}

fn run_by_another_name(scope: &Scope, package: &str, path: &RelativePath) {
    hint!(
        scope,
        "run it by another name with `stuva entry add {} {} --as <NAME>`",
        argument(package),
        argument(path.as_str())
    );
}

/// Warn about what is not in the menu of applications.
fn not_in_menu(scope: &Scope, left_out: &[String]) {
    for warning in left_out {
        scope.warning(warning);
    }
}

/// Move `new` to `to`, moving anything there to `aside`. Returns whether there
/// was something.
fn swap(fs: &Filesystem, new: &Path, to: &Path, aside: &Path) -> Result<bool> {
    let context = || Message::Creating {
        path: to.to_owned(),
    };

    for parent in [aside, to].into_iter().filter_map(Path::parent) {
        fs.create_dir_all(parent).with_context(context)?;
    }

    let result = optional(fs.rename(to, aside))
        .with_context(|| Message::MovingOne {
            path: to.to_owned(),
        })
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
fn remove_dir(fs: &Filesystem, path: &Path) -> Result<()> {
    optional(crate::fs::remove_dir_all(fs, path)).with_context(|| Message::Removing {
        path: path.to_owned(),
    })?;
    Ok(())
}

/// The size of every file in some directories, which might not be there. One
/// that has several names is only counted once.
fn dir_size(fs: &Filesystem, paths: &[&Path]) -> Result<u64> {
    let mut size = 0u64;
    let mut seen = HashSet::new();
    let mut queue = paths
        .iter()
        .copied()
        .map(Path::to_owned)
        .collect::<Vec<_>>();

    while let Some(next) = queue.pop() {
        let context = || Message::Reading {
            path: next.to_owned(),
        };

        for entry in optional(crate::fs::read_dir(fs, &next))
            .with_context(context)?
            .unwrap_or_default()
        {
            match entry.kind {
                Kind::Dir => queue.push(entry.path),
                Kind::File => {
                    let metadata = fs.symlink_metadata(&entry.path).with_context(context)?;

                    if seen.insert(metadata.id()) {
                        size = size.saturating_add(metadata.len());
                    }
                }
                _ => {}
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
fn remove_unpacked(fs: &Filesystem, dir: &Path) -> Result<()> {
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
fn remove_prefix(fs: &Filesystem, dir: &Path) -> Result<Option<String>> {
    let context = || Message::Removing {
        path: dir.to_owned(),
    };

    let Some(metadata) = optional(fs.symlink_metadata(dir)).with_context(context)? else {
        return Ok(None);
    };

    // Somebody has moved it elsewhere.
    if metadata.kind() == Kind::Symlink {
        let target = fs.read_link(dir).with_context(context)?;
        fs.remove_file(dir).with_context(context)?;

        return Ok(Some(format!(
            ", but not its Wine prefix which is a link to {}",
            target.display()
        )));
    }

    crate::fs::remove_dir_all(fs, dir).with_context(context)?;
    Ok(Some(format!(" and its Wine prefix in {}", dir.display())))
}

fn path_text(path: &Path) -> Result<String> {
    path.to_str().map(str::to_owned).ok_or_else(|| {
        Error::from(Message::NotUnicode {
            path: path.to_owned(),
        })
    })
}

/// Normalize a path which is given as one inside of the package `name`.
pub fn inside(name: &str, text: &str) -> Result<String> {
    confine(RelativePath::new(""), text)
        .map(RelativePathBuf::into_string)
        .filter(|path| !path.is_empty())
        .ok_or_else(|| {
            Error::from(Message::NotInside {
                path: text.to_owned(),
                name: name.to_owned(),
            })
        })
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
        _ => fail!(Message::BadSpec {
            spec: spec.to_owned()
        }),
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
        [] => fail!(Message::NotInstalled {
            spec: name.to_owned()
        }),
        [name] => Ok(name),
        _ => fail!(Message::SeveralPackages {
            repo: name.to_owned(),
            names: names.join(", ")
        }),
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

/// How to make a GitHub token that can only read.
fn login_guide(url: &str) -> String {
    format!(
        "Create a read-only GitHub token, which raises the rate limit from 60 to 5,000 requests an hour:\n  \
         1. Open {url}\n  \
         2. Keep \"Public Repositories (read-only)\" selected, since no other permissions are needed to list\n     \
         and download public releases. For private repositories, choose \"Only select repositories\"\n     \
         with Contents: Read-only.\n  \
         3. Set an expiration and click \"Generate token\".\n  \
         4. Paste the token below, which is not shown as it is typed."
    )
}

/// Ask which one of `items` it is, which is asked again until it is answered
/// with one of them. `None` if it is not answered.
async fn choose<'a>(
    scope: &Scope,
    about: &str,
    items: &'a [String],
    instead: &str,
) -> Result<Option<&'a String>> {
    let mut text = String::from(about);

    for (n, item) in (1..).zip(items) {
        text.push_str(&format!("\n  {n}) {item}"));
    }

    scope.note(text);
    let question = format!("which one is it? (1-{})", items.len());

    loop {
        let input = scope.input(&question, instead).default("");
        let answer = input.ask_or_async("").await.context(Message::Asking)?;

        if answer.is_empty() {
            return Ok(None);
        }

        let n = answer.parse::<usize>().ok().and_then(|n| n.checked_sub(1));

        if let Some(item) = n.and_then(|n| items.get(n)) {
            return Ok(Some(item));
        }
    }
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
