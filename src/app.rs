//! What stuva does, behind its command line.

use std::collections::BTreeMap;
use std::fs::{self, File, TryLockError};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use anyhow::{Context as _, Result, anyhow, bail};
use reqwest::Url;
use tokio::sync::{Mutex, Semaphore};
use tokio::task::{self, JoinSet};

use crate::archive::Archive;
use crate::cache::{Cache, Cached};
use crate::config::Config;
use crate::db::{Db, NewPackage, Package, Placed, Sha256};
use crate::dirs::Dirs;
use crate::expose::{self, Occupant, Ready};
use crate::github::{self, Github, Pick};
use crate::identify::{self, Evidence, Found, Identity, Tag};
use crate::platform::Host;
use crate::report::Inspection;
use crate::source::{self, Source};
use crate::strategy::{self, Link, Outcome};
use crate::tree::Tree;
use crate::ui::{self, Task, Ui};
use crate::unpack::{self, Change};
use crate::version;

/// The directory which archives are unpacked to before they are moved in
/// place. Names of packages can't start with a dot.
const STAGING: &str = ".staging";

/// How to install something.
#[derive(Debug, Default, Clone)]
pub struct Options {
    /// The name to use, rather than the one which is determined.
    pub name: Option<String>,
    /// The version to use, rather than the one which is determined.
    pub version: Option<String>,
    /// Part of the name of the file to download from a release.
    pub asset: Option<String>,
    /// Replace what is in the way.
    pub force: bool,
    /// The package that is being updated.
    pub previous: Option<Package>,
}

/// Where to get an archive.
struct Resolved {
    location: Location,
    repo: Option<String>,
    tag: Option<String>,
    asset: Option<String>,
}

enum Location {
    Url(Url, Option<Sha256>),
    File(PathBuf),
}

/// An archive which has been looked at.
struct Inspected {
    cached: Cached,
    resolved: Resolved,
    archive: Archive,
    inspection: Inspection,
}

/// A newer version of something that is installed.
pub struct Update {
    pub package: Package,
    pub release: github::Release,
    pub version: String,
}

/// The state of a package.
pub struct Verified {
    pub package: Package,
    pub changes: Vec<(String, Change)>,
    /// What is no longer exposed the way it was.
    pub links: Vec<String>,
}

pub struct App {
    pub config: Config,
    pub dirs: Dirs,
    pub ui: Ui,
    pub db: Db,
    pub host: Host,
    cache: Cache,
    github: Github,
    /// Held while changing what is installed.
    commit: Mutex<()>,
    /// The URLs of archives which have been used. These are kept for now even
    /// if they were not installed, since that is likely to be tried again.
    used: Mutex<Vec<String>>,
    staged: AtomicU64,
}

impl App {
    pub async fn new(config: Config, dirs: Dirs, ui: Ui) -> Result<Self> {
        let client = crate::http::client()?;
        let db = Db::open(&dirs.database).await?;

        Ok(Self {
            cache: Cache::new(client.clone(), db.clone(), dirs.archives.clone()),
            github: Github::new(client, &config.github_api),
            host: Host::current(),
            config,
            dirs,
            ui,
            db,
            commit: Mutex::default(),
            used: Mutex::default(),
            staged: AtomicU64::default(),
        })
    }

    /// Make sure that no other stuva is changing anything, for as long as the
    /// file which is returned is kept around.
    pub async fn lock(&self) -> Result<File> {
        let path = self.dirs.lock.clone();
        let staging = self.dirs.packages.join(STAGING);

        task::spawn_blocking(move || {
            let context = || format!("locking {}", path.display());

            let file = File::options()
                .create(true)
                .truncate(false)
                .write(true)
                .open(&path)
                .with_context(context)?;

            match file.try_lock() {
                Ok(()) => {}
                Err(TryLockError::WouldBlock) => {
                    tracing::info!("waiting for another stuva to finish");
                    file.lock().with_context(context)?;
                }
                Err(TryLockError::Error(e)) => return Err(e).with_context(context),
            }

            // Anything there is from a stuva which did not get to finish.
            remove_dir(&staging)?;
            Ok(file)
        })
        .await?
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

            set.spawn(async move {
                let _permit = limit.acquire_owned().await;
                (i, future.await)
            });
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

        self.prune().await?;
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
            archive,
            inspection,
        } = inspected;

        if !inspection.is_installable() {
            bail!(
                "stuva does not know how to install this archive\n\n{}",
                inspection.describe(&self.dirs, &self.host)
            );
        }

        let Inspection {
            tree,
            identity:
                Identity {
                    name: Some(Found { value: name, .. }),
                    version: Some(Found { value: version, .. }),
                    ..
                },
            outcome: Outcome::Planned(strategy, plan),
            ..
        } = inspection
        else {
            bail!("stuva does not know how to install this archive");
        };

        task.subject(format!("{name} {version}"));

        let installed = self.db.versions(&name).await?;

        if let Some(other) = installed.iter().find(|p| p.repo != resolved.repo)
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

        if let Some(same) = installed.iter().find(|p| p.version == version)
            && !options.force
        {
            if same.sha256 != cached.row.sha256 {
                bail!(
                    "{name} {version} is already installed from a different archive, use --force to replace it"
                );
            }

            if same.active {
                task.done(format!("{name} {version} is already installed"));
                return Ok(());
            }

            let _guard = self.commit.lock().await;
            self.switch(same, false).await?;
            task.done(format!(
                "Switched to {name} {version}, which was already installed"
            ));
            return Ok(());
        }

        let n = self.staged.fetch_add(1, Ordering::Relaxed);
        let staging = self.dirs.packages.join(STAGING).join(n.to_string());
        let package = self.dirs.package(&name, &version);

        task.bytes("Unpacking", tree.size());

        let (staging, files) = {
            let path = cached.path.clone();
            blocking(task, move |progress| {
                let files = unpack::unpack(archive, &path, &tree, &staging, progress)?;
                Ok((staging, files))
            })
            .await?
        };

        task.phase("Waiting");
        let _guard = self.commit.lock().await;
        task.phase("Installing");

        let ready = self
            .prepare(&name, &staging, &package, plan.links.clone())
            .await?;

        // Find out about conflicts before anything is changed.
        self.check(&name, &ready, options.force).await?;

        let previous = self.placed(&name).await?;

        // This has to be undone if the database can't be updated.
        let aside = self
            .dirs
            .packages
            .join(STAGING)
            .join(format!("{n}-replaced"));

        let replaced = {
            let (staging, package, aside) = (staging.clone(), package.clone(), aside.clone());
            task::spawn_blocking(move || swap(&staging, &package, &aside)).await??
        };

        let result = self
            .db
            .insert_package(NewPackage {
                name: name.clone(),
                version: version.clone(),
                strategy,
                url: cached.row.url.clone(),
                sha256: cached.row.sha256,
                repo: resolved.repo,
                tag: resolved.tag,
                asset: resolved.asset,
                files,
                links: plan.links,
            })
            .await;

        let id = match result {
            Ok(id) => id,
            Err(e) => {
                task::spawn_blocking(move || -> Result<()> {
                    fs::rename(&package, &staging)?;

                    if replaced {
                        fs::rename(&aside, &package)?;
                    }

                    Ok(())
                })
                .await?
                .context("restoring what was there before")?;
                return Err(e);
            }
        };

        self.expose(&name, id, ready, previous).await?;

        if replaced {
            task::spawn_blocking(move || remove_dir(&aside)).await??;
        }

        for note in &plan.notes {
            tracing::info!("{name}: {note}");
        }

        let from = options
            .previous
            .as_ref()
            .map(|p| format!(", up from {}", p.version))
            .unwrap_or_default();

        let commands = self
            .db
            .links(id)
            .await?
            .into_iter()
            .filter(|placed| placed.link.area == strategy::Area::Bin)
            .map(|placed| placed.link.dest.into_string())
            .collect::<Vec<_>>();

        task.done(format!(
            "Installed {name} {version}{from} ({})",
            summarize(&commands)
        ));

        Ok(())
    }

    /// Look at an archive without installing it.
    pub async fn inspect(&self, text: &str, source: Source, options: &Options) -> Result<String> {
        let task = self.ui.task("Resolving", text);
        let resolved = self.resolve(source, options, &task).await?;
        let inspected = self.inspect_resolved(resolved, options, &task).await?;

        self.prune().await?;

        Ok(inspected.inspection.describe(&self.dirs, &self.host))
    }

    /// Determine where to get the archive of a source.
    async fn resolve(&self, source: Source, options: &Options, task: &Task) -> Result<Resolved> {
        let plain = |location| Resolved {
            location,
            repo: None,
            tag: None,
            asset: None,
        };

        match source {
            Source::File(path) => Ok(plain(Location::File(path))),
            Source::Url(url) => Ok(plain(Location::Url(url, None))),
            Source::Github { repo, tag, asset } => {
                task.phase("Resolving");

                let release = match &tag {
                    Some(tag) => self.github.tagged(&repo, tag).await?,
                    None => self.github.latest(&repo).await?,
                };

                self.resolve_release(repo, &release, asset.as_deref(), options)
            }
        }
    }

    fn resolve_release(
        &self,
        repo: String,
        release: &github::Release,
        asset: Option<&str>,
        options: &Options,
    ) -> Result<Resolved> {
        let asset = match asset {
            Some(name) => release
                .asset(name)
                .with_context(|| format!("{} of {repo} has no {name}", release.tag_name))?,
            None => github::pick(
                release,
                &self.host,
                Pick {
                    filter: options.asset.as_deref(),
                    previous: options
                        .previous
                        .as_ref()
                        .and_then(|p| Some((p.asset.as_deref()?, p.version.as_str()))),
                },
            )?,
        };

        let url = Url::parse(&asset.browser_download_url)
            .with_context(|| format!("GitHub has an invalid URL for {}", asset.name))?;

        Ok(Resolved {
            location: Location::Url(url, asset.sha256()),
            repo: Some(repo),
            tag: Some(release.tag_name.clone()),
            asset: Some(asset.name.clone()),
        })
    }

    async fn inspect_resolved(
        &self,
        resolved: Resolved,
        options: &Options,
        task: &Task,
    ) -> Result<Inspected> {
        let cached = match &resolved.location {
            Location::Url(url, sha256) => self.cache.fetch(url, *sha256, task).await?,
            Location::File(path) => self.cache.import(path, task).await?,
        };

        self.used.lock().await.push(cached.row.url.clone());

        task.subject(&cached.row.name);
        task.phase("Inspecting");

        let path = cached.path.clone();

        let (archive, tree) = blocking(task, move |progress| {
            let archive = Archive::detect(&path)?;
            let tree = Tree::scan(archive, &path, progress)?;
            Ok((archive, tree))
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
            .map(|p| p.name.as_str())
            .or(options.name.as_deref());

        let identity = Identity::determine(&Evidence {
            given: (given, options.version.as_deref()),
            file: resolved.asset.as_deref().unwrap_or(&cached.row.name),
            root: tree.root.iter().next(),
            repo: resolved.repo.as_deref(),
            tag: resolved.tag.as_deref(),
            segments: &segments,
        });

        let outcome = strategy::decide(&strategy::Context {
            tree: &tree,
            host: &self.host,
            name: identity
                .name
                .as_ref()
                .map(|name| name.value.as_str())
                .unwrap_or_default(),
        });

        let inspection = Inspection {
            file: cached.row.name.clone(),
            tree,
            identity,
            outcome,
        };

        Ok(Inspected {
            cached,
            resolved,
            archive,
            inspection,
        })
    }

    async fn prepare(
        &self,
        name: &str,
        dir: &Path,
        package: &Path,
        links: Vec<Link>,
    ) -> Result<Vec<Ready>> {
        let dirs = self.dirs.clone();
        let name = name.to_owned();
        let (dir, package) = (dir.to_owned(), package.to_owned());
        task::spawn_blocking(move || expose::prepare(&dirs, &name, &dir, &package, &links)).await?
    }

    /// Make sure that nothing is in the way.
    async fn check(&self, name: &str, ready: &[Ready], force: bool) -> Result<()> {
        let mut conflicts = Vec::new();

        for ready in ready {
            let text = path_text(&ready.path)?;

            if let Some((owner, _)) = self.db.owner(text.clone()).await?
                && owner != name
            {
                conflicts.push(format!("{text} belongs to {owner}"));
                continue;
            }

            match expose::occupant(&self.dirs, name, &ready.path)? {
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

    /// Everything that is exposed by any version of a project.
    async fn placed(&self, name: &str) -> Result<Vec<PathBuf>> {
        let mut out = Vec::new();

        for package in self.db.versions(name).await? {
            let links = self.db.links(package.id).await?;
            out.extend(links.into_iter().filter_map(|l| l.path).map(PathBuf::from));
        }

        Ok(out)
    }

    /// Expose a package, instead of what is exposed by another version of it.
    async fn expose(
        &self,
        name: &str,
        id: i64,
        ready: Vec<Ready>,
        previous: Vec<PathBuf>,
    ) -> Result<()> {
        let mut placed = Vec::new();

        for ready in &ready {
            placed.push((
                ready.link.clone(),
                path_text(&ready.path)?,
                ready.checksum(),
            ));
        }

        let dirs = self.dirs.clone();
        let owned = name.to_owned();

        task::spawn_blocking(move || -> Result<()> {
            for ready in &ready {
                expose::place(ready)?;
            }

            for path in previous {
                if !ready.iter().any(|ready| ready.path == path) {
                    expose::remove(&dirs, &owned, &path)?;
                }
            }

            Ok(())
        })
        .await??;

        self.db.activate(name.to_owned(), id, placed).await
    }

    /// Switch to a version which is already installed.
    async fn switch(&self, package: &Package, force: bool) -> Result<()> {
        let dir = self.dirs.package(&package.name, &package.version);

        if !dir.is_dir() {
            bail!(
                "{} {} is missing from {}, install it again with --force",
                package.name,
                package.version,
                dir.display()
            );
        }

        let links = self.db.links(package.id).await?;
        let links = links.into_iter().map(|placed| placed.link).collect();

        let ready = self.prepare(&package.name, &dir, &dir, links).await?;
        self.check(&package.name, &ready, force).await?;

        let previous = self.placed(&package.name).await?;
        self.expose(&package.name, package.id, ready, previous)
            .await
    }

    /// Find what is installed by `<name>[@<version>]`.
    pub async fn find(&self, spec: &str) -> Result<Vec<Package>> {
        let (name, version) = parse_spec(spec)?;
        let mut packages = self.db.versions(&name).await?;

        if packages.is_empty() {
            bail!("{name} is not installed");
        }

        if let Some(version) = version {
            let available = versions_text(&packages);
            packages.retain(|p| p.version == version);

            if packages.is_empty() {
                bail!("{name} {version} is not installed, but {available} is");
            }
        }

        Ok(packages)
    }

    /// Use another version which is installed.
    pub async fn activate(&self, spec: &str, force: bool) -> Result<Package> {
        let packages = self.find(spec).await?;

        let [package] = packages.as_slice() else {
            bail!(
                "use {spec}@<version> to tell which version to use out of {}",
                versions_text(&packages)
            );
        };

        let _guard = self.commit.lock().await;
        self.switch(package, force).await?;
        Ok(package.clone())
    }

    /// Remove something that is installed.
    pub async fn remove(&self, package: &Package, force: bool) -> Result<()> {
        let Package { name, version, .. } = package;
        let task = self.ui.task("Checking", format!("{name} {version}"));
        let _guard = self.commit.lock().await;

        let dir = self.dirs.package(name, version);

        if !force {
            let changes = self.compare(package, &task).await?;

            let precious = changes
                .iter()
                .filter(|(_, change)| *change != Change::Missing)
                .map(|(path, change)| format!("\n  {path} ({})", change.as_str()))
                .collect::<Vec<_>>();

            if !precious.is_empty() {
                let more = precious.len().saturating_sub(10);
                let mut list = precious.into_iter().take(10).collect::<String>();

                if more > 0 {
                    list.push_str(&format!("\n  … and {more} more"));
                }

                bail!(
                    "{name} {version} has changed since it was installed, use --force to remove it anyway:{list}"
                );
            }
        }

        task.phase("Removing");

        let links = self.db.links(package.id).await?;
        let dirs = self.dirs.clone();
        let owned = name.clone();

        task::spawn_blocking(move || -> Result<()> {
            for path in links.into_iter().filter_map(|l| l.path) {
                expose::remove(&dirs, &owned, Path::new(&path))?;
            }

            Ok(())
        })
        .await??;

        // What is left behind if this is interrupted is replaced if the same
        // version is installed again.
        self.db
            .delete_package(name.clone(), version.clone())
            .await?;

        task::spawn_blocking(move || -> Result<()> {
            remove_dir(&dir)?;

            // Only succeeds if there are no other versions.
            if let Some(parent) = dir.parent() {
                _ = fs::remove_dir(parent);
            }

            Ok(())
        })
        .await??;

        task.done(format!("Removed {name} {version}"));
        Ok(())
    }

    async fn compare(&self, package: &Package, task: &Task) -> Result<Vec<(String, Change)>> {
        let files = self.db.files(package.id).await?;
        let dir = self.dirs.package(&package.name, &package.version);

        let total = files.iter().map(|f| f.size).sum::<i64>();
        task.bytes("Checking", u64::try_from(total).unwrap_or_default());

        blocking(task, move |progress| {
            unpack::compare(&dir, &files, progress)
        })
        .await
    }

    /// Check if anything has changed since it was installed.
    pub async fn verify(self: &Arc<Self>, packages: Vec<Package>) -> Result<Vec<Result<Verified>>> {
        self.parallel(packages, |app, package| async move {
            let task = app
                .ui
                .task("Checking", format!("{} {}", package.name, package.version));

            let changes = app.compare(&package, &task).await?;
            let dir = app.dirs.package(&package.name, &package.version);

            let links = app
                .db
                .links(package.id)
                .await?
                .into_iter()
                .filter(|placed: &Placed| !expose::intact(&dir, placed))
                .filter_map(|placed| placed.path)
                .collect();

            Ok(Verified {
                package,
                changes,
                links,
            })
        })
        .await
    }

    /// Look for newer versions of what is installed. Projects which are not
    /// from GitHub are skipped.
    pub async fn outdated(
        self: &Arc<Self>,
        packages: Vec<Package>,
        prereleases: bool,
    ) -> Result<Vec<Result<Update>>> {
        let mut newest = BTreeMap::<String, Package>::new();

        for package in packages {
            let newer = newest.get(&package.name).is_none_or(|other| {
                version::compare(&package.version, &other.version)
                    // There is no telling, so go by what was installed last.
                    .is_none_or(|ordering| ordering.is_gt())
            });

            if newer {
                newest.insert(package.name.clone(), package);
            }
        }

        let results = self
            .parallel(newest.into_values().collect(), |app, package| async move {
                let task = app.ui.task("Looking up", package.name.as_str());
                let result = app.outdated_one(&package, prereleases).await;
                drop(task);
                result.with_context(|| format!("could not look for updates to {}", package.name))
            })
            .await?;

        Ok(results.into_iter().filter_map(Result::transpose).collect())
    }

    async fn outdated_one(&self, package: &Package, prereleases: bool) -> Result<Option<Update>> {
        let (Some(repo), Some(tag)) = (&package.repo, &package.tag) else {
            tracing::debug!("{} is not from GitHub", package.name);
            return Ok(None);
        };

        if !Tag::parse(tag).versioned {
            tracing::info!(
                "can't tell if there is anything newer than {} {}, since it is not a version",
                package.name,
                package.version
            );
            return Ok(None);
        }

        let releases = self.github.releases(repo).await?;

        let options = Options {
            previous: Some(package.clone()),
            ..Options::default()
        };

        for release in github::newer(&releases, tag, &package.version, prereleases) {
            // Files are often added some time after the release itself is made.
            match self.resolve_release(repo.clone(), release, None, &options) {
                Ok(..) => {
                    return Ok(Some(Update {
                        package: package.clone(),
                        version: Tag::parse(&release.tag_name).version,
                        release: release.clone(),
                    }));
                }
                Err(e) => tracing::debug!("skipping {} of {repo}: {e:#}", release.tag_name),
            }
        }

        Ok(None)
    }

    /// Install updates.
    pub async fn update(self: &Arc<Self>, updates: Vec<Update>) -> Result<Vec<Result<()>>> {
        let results = self
            .parallel(updates, |app, update| async move {
                let name = update.package.name.clone();
                let task = app.ui.task("Resolving", name.as_str());

                let options = Options {
                    previous: Some(update.package.clone()),
                    ..Options::default()
                };

                let result = async {
                    let repo = update.package.repo.clone().unwrap_or_default();
                    let resolved = app.resolve_release(repo, &update.release, None, &options)?;
                    app.install_resolved(resolved, &options, &task).await
                }
                .await
                .with_context(|| format!("could not update {name}"));

                if result.is_err() {
                    task.failed(format!("Failed to update {name}"));
                }

                result
            })
            .await?;

        self.prune().await?;
        Ok(results)
    }

    async fn prune(&self) -> Result<()> {
        let used = self.used.lock().await;
        let (count, size) = self.cache.prune(self.config.keep_archives, &used).await?;

        if count > 0 {
            tracing::debug!("removed {count} files ({}) from the cache", ui::bytes(size));
        }

        Ok(())
    }

    /// Remove every archive from the cache.
    pub async fn clear_cache(&self) -> Result<(usize, u64)> {
        self.cache.clear().await
    }
}

/// Do something which blocks, while counting progress towards a task.
async fn blocking<T>(
    task: &Task,
    f: impl FnOnce(&dyn Fn(u64)) -> Result<T> + Send + 'static,
) -> Result<T>
where
    T: Send + 'static,
{
    let counter = task.counter();
    task::spawn_blocking(move || f(&|n| counter.advance(n))).await?
}

/// Move `new` to `to`, moving anything there to `aside`. Returns whether there
/// was something.
fn swap(new: &Path, to: &Path, aside: &Path) -> Result<bool> {
    let context = || format!("creating {}", to.display());

    if let Some(parent) = to.parent() {
        fs::create_dir_all(parent).with_context(context)?;
    }

    let replaced = match fs::rename(to, aside) {
        Ok(()) => true,
        Err(e) if e.kind() == ErrorKind::NotFound => false,
        Err(e) => return Err(e).with_context(|| format!("moving {}", to.display())),
    };

    if let Err(e) = fs::rename(new, to) {
        if replaced {
            _ = fs::rename(aside, to);
        }

        return Err(e).with_context(context);
    }

    Ok(replaced)
}

/// Remove a directory, which might not be there.
fn remove_dir(path: &Path) -> Result<()> {
    match fs::remove_dir_all(path) {
        Err(e) if e.kind() != ErrorKind::NotFound => {
            Err(e).with_context(|| format!("removing {}", path.display()))
        }
        _ => Ok(()),
    }
}

fn path_text(path: &Path) -> Result<String> {
    path.to_str()
        .map(str::to_owned)
        .ok_or_else(|| anyhow!("{} is not valid unicode", path.display()))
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

fn versions_text(packages: &[Package]) -> String {
    packages
        .iter()
        .map(|p| p.version.as_str())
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
