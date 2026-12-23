//! Renaming an installed package, along with everything that depends on it.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use because::Context as _;
use fanfare::Scope;
use terrarium::Filesystem;

use super::staging::Exposing;
use super::{App, Before, STAGING, not_in_menu, path_text};

use crate::blocking::run_blocking;
use crate::db::{Install, InstallId, PackageRename, RewrittenChoice};
use crate::dirs::Dirs;
use crate::edit::{Edits, Setting};
use crate::entry::{Entrypoints, Missing};
use crate::error::{Error, Message, Result, fail};
use crate::expose::{self, Occupant, Ready};
use crate::fs::optional;
use crate::identify;
use crate::tell;
use crate::wine::Runner;

/// What is moved, from where and to where.
type Moving = (&'static str, PathBuf, PathBuf);

/// What has been prepared to re-expose for one install during a rename.
struct PreparedExpose {
    package: String,
    id: InstallId,
    ready: Arc<[Ready]>,
    before: Before,
    exposing: Option<Exposing>,
}

/// The start of the name of the directory which tells what is being moved, as
/// `renaming-<n>/<from>/<to>/<area>`.
const RENAMING: &str = "renaming-";

/// The file in that directory with the paths of what is exposed by the new name,
/// between zeros.
const EXPOSED: &str = "exposed";

/// Rewrites paths that live inside a renamed package's directories.
struct Rewriter {
    pairs: Vec<(PathBuf, PathBuf)>,
}

impl Rewriter {
    fn new(fs: &Filesystem, dirs: &Dirs, from: &str, to: &str) -> Self {
        let mut pairs = Vec::new();

        for base in [&dirs.packages, &dirs.prefixes, &dirs.assets] {
            let src = base.join(from);
            let dst = base.join(to);
            pairs.push((src.clone(), dst.clone()));

            if let Ok(real) = fs.canonicalize(base)
                && real != *base
            {
                pairs.push((real.join(from), real.join(to)));
            }
        }

        Self { pairs }
    }

    fn rewrite(&self, path: &Path) -> Option<PathBuf> {
        self.pairs.iter().find_map(|(from, to)| {
            let rest = path.strip_prefix(from).ok()?;
            Some(if rest.as_os_str().is_empty() {
                to.clone()
            } else {
                to.join(rest)
            })
        })
    }
}

impl App {
    /// Rename an installed package, regenerating everything that depends on its
    /// name or where it is stored.
    pub async fn rename(
        &self,
        scope: &Scope,
        spec: &str,
        new_name: &str,
        force: bool,
    ) -> Result<()> {
        let _guard = self.commit.lock().await;

        let to = identify::clean_name(new_name)
            .filter(|clean| clean.eq_ignore_ascii_case(new_name))
            .with_context(|| Message::BadPackageName {
                name: new_name.to_owned(),
            })?;

        let installs = self.package(spec).await?;
        let Some(first) = installs.first() else {
            fail!(Message::NotInstalled {
                spec: spec.to_owned()
            });
        };
        let from = first.name.clone();
        scope
            .step(format_args!("renaming {from} to {to}"))
            .run_async(|scope| async move {
                let scope = &scope;
                if from == to {
                    self.done(scope, format!("{from} already is called {to}"));
                    return Ok(());
                }

                if !self.db.installs_of(&to).await?.is_empty() {
                    fail!(Message::PackageTaken { name: to });
                }

                let active = installs.iter().find(|install| install.active);

                if let Some(active) = active {
                    self.check_there(&from, &active.version).await?;
                }

                let dirs_to_move = self.dirs_to_move(&from, &to).await?;

                let rewriter = {
                    let (fs, dirs) = (self.fs.clone(), self.dirs.clone());
                    let (from, to) = (from.clone(), to.clone());
                    run_blocking(move || Ok(Rewriter::new(&fs, &dirs, &from, &to))).await?
                };

                let mut rewritten_wines = Vec::new();

                for (wine_name, path) in self.db.wines().await? {
                    if let Some(updated) = rewriter.rewrite(Path::new(&path)) {
                        rewritten_wines.push((wine_name, path_text(&updated)?));
                    }
                }

                let default_wine = match self.db.default_wine().await? {
                    Some(Runner::Path(path)) => rewriter
                        .rewrite(Path::new(&path))
                        .map(|path| path_text(&path).map(Runner::Path))
                        .transpose()?,
                    _ => None,
                };

                // Everything is exposed with what is going to be the default.
                let next = Self {
                    next_default_wine: default_wine.clone(),
                    ..self.clone()
                };

                let runs_default = match default_wine {
                    Some(..) => self.wine_packages().await?,
                    None => BTreeSet::new(),
                };

                let mut by_package = BTreeMap::<String, Vec<Install>>::new();

                for install in self.db.installs().await? {
                    by_package
                        .entry(install.name.clone())
                        .or_default()
                        .push(install);
                }

                let mut main_entrypoints = Entrypoints::default();
                let mut rewritten_choices = Vec::new();
                let mut dep_packages = Vec::new();

                for (pkg, pkg_installs) in by_package {
                    let mut entrypoints = self.db.entrypoints(&pkg).await?;
                    let target_pkg = if pkg == from { &to } else { &pkg };
                    let changed = rewrite_entrypoints(
                        &rewriter,
                        target_pkg,
                        &mut entrypoints,
                        &mut rewritten_choices,
                    )?;

                    if pkg == from {
                        main_entrypoints = entrypoints;
                    } else if (changed || runs_default.contains(&pkg))
                        && let Some(dep_active) = pkg_installs.into_iter().find(|i| i.active)
                    {
                        dep_packages.push((dep_active, entrypoints));
                    }
                }

                let mut edits = Edits {
                    settings: vec![Setting {
                        what: String::from("name"),
                        before: from.clone(),
                        after: to.clone(),
                    }],
                    ..Edits::default()
                };

                let mut missing = Vec::new();
                let mut left_out = Vec::new();

                let mut main_prepared = match active {
                    Some(active) => {
                        let exposure = self.exposure_as(active, &to, main_entrypoints).await?;
                        missing = exposure.missing;
                        left_out = exposure.left_out;

                        let dir = self.live(active).await?;
                        let install = if active.through_current {
                            self.dirs.current(&to)
                        } else {
                            self.dirs.install(&to, &active.version)
                        };
                        let files = self.db.files(active.id).await?;
                        let (ready, _) = next
                            .prepare_around(
                                scope,
                                (&from, &to),
                                &dir,
                                &install,
                                &files,
                                (exposure.links, exposure.names),
                                &force.into(),
                            )
                            .await?;

                        let before = self.placed(&from).await?;
                        let file_edits = self.different(&from, &before, &ready).await?;
                        let exposing = if !file_edits.is_empty()
                            || ready.len() != before.paths.len()
                            || !ready.is_empty()
                        {
                            Some(
                                self.stage_exposed(self.stage_changes(), &from, &ready, &before)
                                    .await?,
                            )
                        } else {
                            None
                        };

                        edits.files.extend(file_edits);

                        Some(PreparedExpose {
                            package: to.clone(),
                            id: active.id,
                            ready,
                            before,
                            exposing,
                        })
                    }
                    None => None,
                };

                let mut deps_prepared = Vec::new();

                for (dep_active, dep_entrypoints) in dep_packages {
                    self.check_there(&dep_active.name, &dep_active.version)
                        .await?;
                    let exposure = self.exposure(&dep_active, dep_entrypoints).await?;
                    let dir = self.live(&dep_active).await?;
                    let install = self.exposes(&dep_active).await?;
                    let files = self.db.files(dep_active.id).await?;
                    let (ready, _) = next
                        .prepare_around(
                            scope,
                            (&dep_active.name, &dep_active.name),
                            &dir,
                            &install,
                            &files,
                            (exposure.links, exposure.names),
                            &force.into(),
                        )
                        .await?;

                    let before = self.placed(&dep_active.name).await?;
                    let file_edits = self.different(&dep_active.name, &before, &ready).await?;

                    if file_edits.is_empty() {
                        continue;
                    }

                    let exposing = self
                        .stage_exposed(self.stage_changes(), &dep_active.name, &ready, &before)
                        .await?;

                    edits.files.extend(file_edits);
                    deps_prepared.push(PreparedExpose {
                        package: dep_active.name,
                        id: dep_active.id,
                        ready,
                        before,
                        exposing: Some(exposing),
                    });
                }

                edits.files.sort_by(|a, b| a.path.cmp(&b.path));

                let exposed = match &main_prepared {
                    Some(prepared) => prepared.ready.iter().map(|r| r.path.clone()).collect(),
                    None => Vec::new(),
                };

                let marker = self.mark_rename(&from, &to, &dirs_to_move, exposed).await?;
                let mut is_back = true;
                let mut moved = Vec::new();
                let mut exposed_main = false;
                let mut exposed_deps = Vec::new();

                let result = async {
                    for (_, src, dst) in &dirs_to_move {
                        let (fs, from_dir, to_dir) = (self.fs.clone(), src.clone(), dst.clone());
                        run_blocking(move || {
                            fs.rename(&from_dir, &to_dir)
                                .with_context(|| Message::Moving {
                                    from: from_dir.clone(),
                                    to: to_dir.clone(),
                                })
                        })
                        .await?;
                        moved.push((src.clone(), dst.clone()));
                    }

                    let main_placed = match &mut main_prepared {
                        Some(prepared) => match prepared.exposing.take() {
                            Some(exposing) => {
                                exposed_main = true;
                                let placed = self.expose(scope, exposing).await?;
                                Some((prepared.id, placed))
                            }
                            None => Some((prepared.id, Vec::new())),
                        },
                        None => None,
                    };

                    let mut dep_placed = Vec::new();

                    for (idx, dep) in deps_prepared.iter_mut().enumerate() {
                        if let Some(exposing) = dep.exposing.take() {
                            exposed_deps.push(idx);
                            let placed = self.expose(scope, exposing).await?;
                            dep_placed.push((dep.package.clone(), dep.id, placed));
                        }
                    }

                    self.db
                        .rename_package(PackageRename {
                            from: from.clone(),
                            to: to.clone(),
                            active: main_placed,
                            wines: rewritten_wines,
                            default_wine,
                            choices: rewritten_choices,
                            dependents: dep_placed,
                        })
                        .await
                }
                .await;

                if let Err(e) = result {
                    for (src, dst) in moved.into_iter().rev() {
                        let fs = self.fs.clone();
                        let undo = run_blocking(move || {
                            fs.rename(&dst, &src)
                                .with_context(|| Message::MovingBack { path: src.clone() })
                        })
                        .await;

                        if let Err(undo_err) = undo {
                            is_back = false;
                            let warning =
                                format_args!("could not move directory back: {undo_err:#}");
                            tell::warn(scope, warning, &undo_err);
                        }
                    }

                    for idx in exposed_deps.into_iter().rev() {
                        let Some(dep) = deps_prepared.get(idx) else {
                            continue;
                        };

                        if let Err(undo_err) = self
                            .restore(scope, &dep.package, &dep.before, &dep.ready)
                            .await
                        {
                            is_back = false;
                            let warning = format_args!(
                                "could not restore what {} exposed before: {undo_err:#}",
                                dep.package
                            );
                            tell::warn(scope, warning, &undo_err);
                        }
                    }

                    if exposed_main
                        && let Some(prepared) = &main_prepared
                        && let Err(undo_err) = self
                            .restore(scope, &to, &prepared.before, &prepared.ready)
                            .await
                    {
                        is_back = false;
                        let warning = format_args!(
                            "could not restore what {from} exposed before: {undo_err:#}"
                        );
                        tell::warn(scope, warning, &undo_err);
                    }

                    // Otherwise it is tried again the next time.
                    if is_back {
                        self.unmark_rename(marker).await;
                    }

                    return Err(e);
                }

                self.unmark_rename(marker).await;

                for Missing { name, reason, .. } in &missing {
                    scope.warning(format_args!(
                        "{name} is not exposed for now, since {reason}"
                    ));
                }

                not_in_menu(scope, &left_out);
                self.done_with(scope, format!("Renamed {from} to {to}"), edits.describe());
                Ok(())
            })
            .await
    }

    /// Leave what tells how to undo moving directories, for if this is
    /// interrupted before the new name has been recorded.
    async fn mark_rename(
        &self,
        from: &str,
        to: &str,
        moving: &[Moving],
        exposed: Vec<PathBuf>,
    ) -> Result<PathBuf> {
        let marker = self.dirs.packages.join(STAGING);
        let marker = marker.join(format!("{RENAMING}{}", self.stage()));
        let dir = marker.join(from).join(to);
        let areas = moving.iter().map(|(area, ..)| dir.join(area));
        let areas = areas.collect::<Vec<_>>();
        let fs = self.fs.clone();

        run_blocking(move || {
            for path in areas {
                fs.create_dir_all(&path)
                    .with_context(|| Message::Creating { path: path.clone() })?;
            }

            let exposed = exposed.iter().map(|path| path.as_os_str().as_bytes());
            let exposed = exposed.collect::<Vec<_>>().join(&0);
            let path = dir.join(EXPOSED);

            crate::fs::write_new(&fs, &path, &exposed, false)
                .with_context(|| Message::Creating { path })
        })
        .await?;

        Ok(marker)
    }

    /// This is removed along with the rest of the staging area if it fails, and
    /// it does nothing once the new name has been recorded.
    async fn unmark_rename(&self, marker: PathBuf) {
        let fs = self.fs.clone();

        if let Err(e) = run_blocking(move || super::remove_dir(&fs, &marker)).await {
            tracing::debug!("could not remove what tells about a rename: {e:#}");
        }
    }

    /// Move directories back after a rename was interrupted before it was
    /// recorded. Returns the packages that have to be exposed again.
    pub(super) async fn recover_renames(&self) -> Result<Vec<String>> {
        let staging = self.dirs.packages.join(STAGING);
        let fs = self.fs.clone();

        let found = run_blocking(move || {
            let mut found = Vec::new();

            for marker in names(&fs, &staging)? {
                if !marker.starts_with(RENAMING) {
                    continue;
                }

                let marker = staging.join(marker);

                for from in names(&fs, &marker)? {
                    for to in names(&fs, &marker.join(&from))? {
                        let dir = marker.join(&from).join(&to);
                        let areas = names(&fs, &dir)?;
                        let path = dir.join(EXPOSED);
                        let exposed = optional(fs.read(&path))
                            .with_context(|| Message::Reading { path })?
                            .unwrap_or_default();
                        found.push((from.clone(), to, areas, exposed));
                    }
                }
            }

            Ok(found)
        })
        .await?;

        let mut broken = BTreeSet::new();

        for (from, to, areas, exposed) in found {
            if self.db.installs_of(&from).await?.is_empty() {
                continue;
            }

            let moved = self.areas(&from, &to);
            let moved = moved
                .into_iter()
                .filter(|(area, ..)| areas.iter().any(|name| name == area));
            let moved = moved.collect::<Vec<_>>();
            let (fs, dirs) = (self.fs.clone(), self.dirs.clone());

            run_blocking(move || {
                for (_, src, dst) in moved {
                    let is_there = |path: &Path| {
                        let found = optional(fs.symlink_metadata(path));
                        let found = found.with_context(|| Message::Reading {
                            path: path.to_owned(),
                        })?;
                        Ok::<_, Error>(found.is_some())
                    };

                    if is_there(&dst)? && !is_there(&src)? {
                        fs.rename(&dst, &src)
                            .with_context(|| Message::MovingBack { path: src.clone() })?;
                    }
                }

                // What is for the new name would be taken for that of something
                // else once this is exposed again.
                for path in exposed.split(|byte| *byte == 0) {
                    let path = Path::new(OsStr::from_bytes(path));

                    if matches!(expose::occupant(&fs, &dirs, &to, path), Ok(Occupant::Ours)) {
                        fs.remove_file(path).with_context(|| Message::Removing {
                            path: path.to_owned(),
                        })?;
                    }
                }

                Ok(())
            })
            .await?;

            // What others are run with can have been in it.
            broken.insert(from);
            broken.extend(self.wine_packages().await?);
        }

        Ok(broken.into_iter().collect())
    }

    /// Where what belongs to a package is, by what each of those is called.
    fn areas(&self, from: &str, to: &str) -> [Moving; 3] {
        let Dirs {
            packages, assets, ..
        } = &self.dirs;

        [
            ("packages", packages.join(from), packages.join(to)),
            (
                "prefixes",
                self.dirs.prefix(from).dir,
                self.dirs.prefix(to).dir,
            ),
            ("assets", assets.join(from), assets.join(to)),
        ]
    }

    /// Directories belonging to `from` that exist on disk and must be moved to
    /// `to`, after making sure none of the destinations already exist.
    async fn dirs_to_move(&self, from: &str, to: &str) -> Result<Vec<Moving>> {
        let candidates = self.areas(from, to);
        let fs = self.fs.clone();

        run_blocking(move || {
            let mut out = Vec::new();

            for (area, src, dst) in candidates {
                let has_src = optional(fs.symlink_metadata(&src))
                    .with_context(|| Message::Reading { path: src.clone() })?
                    .is_some();

                let has_dst = optional(fs.symlink_metadata(&dst))
                    .with_context(|| Message::Reading { path: dst.clone() })?
                    .is_some();

                if has_dst && (has_src || area == "packages") {
                    fail!(Message::RenameExists { path: dst });
                }

                if has_src {
                    out.push((area, src, dst));
                }
            }

            Ok(out)
        })
        .await
    }
}

/// What is in a directory, by name.
fn names(fs: &Filesystem, dir: &Path) -> Result<Vec<String>> {
    let entries = optional(crate::fs::read_dir(fs, dir)).with_context(|| Message::Reading {
        path: dir.to_owned(),
    })?;

    let names = entries
        .unwrap_or_default()
        .into_iter()
        .filter_map(|entry| Some(entry.path.file_name()?.to_str()?.to_owned()));

    Ok(names.collect())
}

/// Rewrite any `wine` or `prefix` paths in `entrypoints` that point inside the
/// renamed package, recording database updates in `out`. Returns whether
/// anything changed.
fn rewrite_entrypoints(
    rewriter: &Rewriter,
    package: &str,
    entrypoints: &mut Entrypoints,
    out: &mut Vec<RewrittenChoice>,
) -> Result<bool> {
    let mut any = false;

    let mut visit =
        |explicit: bool, name: &str, choices: &mut crate::entry::Choices| -> Result<()> {
            let mut new_wine = None;
            let mut new_prefix = None;

            if let Some(Runner::Path(path)) = &mut choices.wine
                && let Some(updated) = rewriter.rewrite(Path::new(path))
            {
                let text = path_text(&updated)?;
                *path = text.clone();
                new_wine = Some(Runner::Path(text));
            }

            if let Some(path) = &mut choices.prefix
                && let Some(updated) = rewriter.rewrite(Path::new(path))
            {
                let text = path_text(&updated)?;
                *path = text.clone();
                new_prefix = Some(text);
            }

            if new_wine.is_some() || new_prefix.is_some() {
                any = true;
                out.push(RewrittenChoice {
                    package: package.to_owned(),
                    explicit,
                    name: name.to_owned(),
                    wine: new_wine,
                    prefix: new_prefix,
                });
            }

            Ok(())
        };

    for entry in &mut entrypoints.explicit {
        visit(true, &entry.name, &mut entry.choices)?;
    }

    for entry in &mut entrypoints.modified {
        visit(false, &entry.automatic, &mut entry.choices)?;
    }

    Ok(any)
}
