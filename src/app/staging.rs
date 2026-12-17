//! Preparing what a command changes before any of it is.
//!
//! What is exposed is staged in memory, and applied in one go once everything
//! else is in place. That does not depend on what is in the files it is made
//! from, so it is staged before anything is changed.
//!
//! What programs have saved is different, since they can be saving more of it
//! right now. Putting it where it belongs is first tried on top of that, which
//! is what everything is prepared from. Once nothing is in conflict it is done
//! again with what there is by then, and not with what there was.

use std::collections::{HashMap, HashSet};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use because::Context as _;
use fanfare::Scope;
use terrarium::{Filesystem, Operation, Reason, StagedFs};
use tracing::instrument::WithSubscriber;
use tracing::subscriber::NoSubscriber;

use super::{App, Before, Changes, Decided, Force, path_text};
use crate::assets::{self, Picked};
use crate::blocking::run_blocking;
use crate::db::{Install, Placed, Policy};
use crate::edit::Edits;
use crate::entry::Exposure;
use crate::error::{Message, Result};
use crate::expose::{self, Ready};
use crate::tell::Told;

/// How something that is installed is about to be exposed.
pub(super) struct Changing<'a> {
    pub install: &'a Install,
    pub exposure: &'a Exposure,
    pub changes: &'a Changes,
    pub policy: &'a Policy,
    /// Whether to replace what is in the way.
    pub force: Force,
}

/// What there is to apply, with nothing in conflict with it.
pub(super) struct Prepared {
    pub ready: Arc<[Ready]>,
    pub before: Before,
    pub edits: Edits,
    pub exposing: Exposing,
}

/// What is exposed instead of something else once it is applied.
pub(super) struct Exposing {
    staged: StagedFs,
    placed: Vec<Placed>,
    told: Told,
}

impl App {
    /// Nothing that is done to this is there until it is applied.
    pub(super) fn stage_changes(&self) -> StagedFs {
        StagedFs::new(self.fs.clone())
    }

    /// The same on top of what has been staged so far, for trying something out.
    pub(super) fn trial(&self, staged: &StagedFs) -> Self {
        // Every layer takes time for each file that is looked at.
        let base = match staged.operations().is_empty() {
            true => self.fs.clone(),
            false => Arc::new(staged.clone()),
        };

        Self {
            fs: Arc::new(StagedFs::new(base)),
            ..self.clone()
        }
    }

    /// Prepare to change how something that is installed is exposed, and to make
    /// it the one in use. If what changes has an icon, that is `picked`.
    pub(super) async fn prepare_change(
        &self,
        scope: &Scope,
        changing: Changing<'_>,
        picked: Option<Picked>,
    ) -> Result<Prepared> {
        let Changing {
            install,
            exposure,
            changes,
            policy,
            force,
        } = changing;

        let Install { name, version, .. } = install;
        let staged = self.stage_changes();

        if let Some(Picked {
            asset,
            image: Some(image),
            ..
        }) = picked
        {
            let (staged, dirs) = (staged.clone(), self.dirs.clone());
            run_blocking(move || assets::store(&staged, &dirs, &asset, &image)).await?;
        }

        let trial = self.trial(&staged);

        // What is exposed can be in what is carried over.
        unheard(async {
            trial
                .replacing(name, version, policy.current, false)
                .await?;
            trial.carry_to_installed(name, version).await
        })
        .await?;

        let Exposure { links, names, .. } = exposure;

        let (ready, before) = trial
            .prepare_installed(scope, install, links, names, force)
            .await?;

        let decided = Decided {
            version: Some(version),
            policy,
            planned: &exposure.automatic.links,
            changes,
        };

        let edits = trial.edits(name, &before, &ready, &decided).await?;
        let exposing = self.stage_exposed(staged, name, &ready, &before).await?;

        Ok(Prepared {
            ready,
            before,
            edits,
            exposing,
        })
    }

    /// Stage everything that an install exposes, instead of what is exposed
    /// `before` by another one of the same package.
    pub(super) async fn stage_exposed(
        &self,
        staged: StagedFs,
        name: &str,
        ready: &Arc<[Ready]>,
        before: &Before,
    ) -> Result<Exposing> {
        let placed = ready
            .iter()
            .map(|r| {
                Ok(Placed {
                    link: r.link.clone(),
                    path: path_text(&r.path)?,
                    checksum: r.checksum(),
                })
            })
            .collect::<Result<Vec<_>>>()?;

        let (dirs, name) = (self.dirs.clone(), name.to_owned());
        let (ready, previous) = (ready.clone(), before.paths.clone());

        run_blocking(move || {
            let mut told = Told::default();

            for ready in &*ready {
                expose::place(&staged, ready)?;
            }

            for path in previous {
                if !ready.iter().any(|ready| ready.path == path) {
                    expose::remove(&staged, &dirs, &name, &path, &mut told)?;
                }
            }

            Ok(Exposing {
                staged,
                placed,
                told,
            })
        })
        .await
    }

    /// Put everything that is exposed in place. Returns what to record.
    pub(super) async fn expose(&self, scope: &Scope, exposing: Exposing) -> Result<Vec<Placed>> {
        let Exposing {
            staged,
            placed,
            told,
        } = exposing;

        self.apply(staged).await?;
        told.tell(scope);
        Ok(placed)
    }

    /// Do what has been staged. What was done is left if this fails, other than
    /// files that were not yet what they were going to be.
    pub(super) async fn apply(&self, staged: StagedFs) -> Result<()> {
        let fs = self.fs.clone();
        run_blocking(move || apply(&*fs, &staged)).await
    }
}

/// Do something without anybody being told, since it is done again later.
pub(super) async fn unheard<T>(f: impl Future<Output = Result<T>>) -> Result<T> {
    f.with_subscriber(NoSubscriber::default()).await
}

/// What something that is created is at, if that is what is done.
fn creates(operation: &Operation) -> Option<&Path> {
    match operation.name() {
        "create" | "create_with_mode" | "symlink" | "hard_link" | "copy" => Some(operation.path()),
        _ => None,
    }
}

fn apply(fs: &dyn Filesystem, staged: &StagedFs) -> Result<()> {
    // Files are created by another name than the one that they end up with.
    let names = staged
        .operations()
        .into_iter()
        .filter(|operation| operation.name() == "rename")
        .filter_map(|operation| {
            let from = operation.source()?.to_owned();
            Some((from, operation.path().to_owned()))
        })
        .collect::<HashMap<PathBuf, PathBuf>>();

    let Err(e) = staged.apply() else {
        return Ok(());
    };

    // What was created by another name than the one it ends up with, and never
    // got that name, is removed. Never something that was moved there.
    let moved = e
        .applied
        .iter()
        .filter(|done| done.name() == "rename")
        .filter_map(|done| done.source())
        .collect::<HashSet<_>>();

    for done in &e.applied {
        if let Some(temporary) = creates(done)
            && names.contains_key(temporary)
            && !moved.contains(temporary)
        {
            _ = fs.remove_file(temporary);
        }
    }

    // What failed to be created was created anew, so anything left of it is
    // what was written before it failed.
    if let Some(path) = creates(&e.operation)
        && let Reason::Failed(error) = &e.reason
        && error.kind() != ErrorKind::AlreadyExists
    {
        _ = fs.remove_file(path);
    }

    let failed = match e.operation.name() {
        "rename" => e.operation.source(),
        _ => Some(e.operation.path()),
    };

    let Some(path) = failed.and_then(|path| names.get(path)) else {
        return Err(e).context(Message::Applying);
    };

    Err(e.reason).with_context(|| Message::Creating {
        path: path.to_owned(),
    })
}
