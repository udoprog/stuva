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

use std::collections::{BTreeSet, HashMap, HashSet};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::process;
use std::sync::{Arc, Mutex, PoisonError};

use because::Context as _;
use fanfare::Scope;
use rustix::io::Errno;
use rustix::process::{Pid, test_kill_process};
use terrarium::{Filesystem, Operation, Reason, Staged};
use tracing::instrument::WithSubscriber;
use tracing::subscriber::NoSubscriber;

use super::{App, Before, Changes, Decided, Force, path_text};
use crate::assets::{self, Picked};
use crate::blocking::run_blocking;
use crate::db::{Install, Placed, Policy};
use crate::dirs::Dirs;
use crate::edit::Edits;
use crate::entry::Exposure;
use crate::error::{Message, Result};
use crate::expose::{self, Ready};
use crate::tell::Told;

/// What the temporary names of what is staged start with when it is applied,
/// before the number of each.
const TEMPORARY: &str = ".stuva-";

/// Applying is done one at a time, so that what this process has left under a
/// temporary name is not in use by the time it is looked for.
static APPLYING: Mutex<()> = Mutex::new(());

/// How something that is installed is about to be exposed.
pub(super) struct Changing<'a> {
    pub install: &'a Install,
    pub exposure: &'a Exposure,
    pub changes: &'a Changes,
    pub policy: &'a Policy,
    /// Whether to replace what is in the way.
    pub force: Force,
}

/// What there is to apply, without what something is in the way of.
pub(super) struct Prepared {
    pub ready: Arc<[Ready]>,
    pub before: Before,
    pub edits: Edits,
    pub exposing: Exposing,
}

/// What is exposed instead of something else once it is applied.
pub(super) struct Exposing {
    staged: Staged,
    placed: Vec<Placed>,
    told: Told,
}

impl App {
    /// Nothing that is done to this is there until it is applied.
    pub(super) fn stage_changes(&self) -> Staged {
        let staged = Staged::new((*self.fs).clone());
        let prefix = format!("{TEMPORARY}{}-", process::id());

        // Which is a name that can be given to anything.
        staged
            .clone()
            .with_temporary_prefix(prefix)
            .unwrap_or(staged)
    }

    /// The same on top of what has been staged so far, for trying something out.
    pub(super) fn trial(&self, staged: &Staged) -> Self {
        // Every layer takes time for each file that is looked at.
        let base = match staged.operations().is_empty() {
            true => self.fs.clone(),
            false => Arc::new(staged.clone().into()),
        };

        Self {
            fs: Arc::new(Staged::new((*base).clone()).into()),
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
            run_blocking(move || assets::store(&staged.clone().into(), &dirs, &asset, &image))
                .await?;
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

        let (ready, left, before) = trial
            .prepare_installed(scope, install, links, names, &force)
            .await?;

        let decided = Decided {
            version: Some(version),
            policy,
            planned: &exposure.automatic.links,
            changes,
        };

        let edits = trial.edits(name, &before, &ready, &decided).await?;
        let exposing = self.stage_exposed(staged, name, &ready, &before).await?;

        self.tell_left_out(scope, name, &ready, &left, changes, &force)
            .await?;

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
        staged: Staged,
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
                expose::place(&staged.clone().into(), ready)?;
            }

            for path in previous {
                if !ready.iter().any(|ready| ready.path == path) {
                    expose::remove(&staged.clone().into(), &dirs, &name, &path, &mut told)?;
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

        self.apply(scope, staged).await?;
        told.tell(scope);
        Ok(placed)
    }

    /// Do what has been staged. What was done is left if this fails, other than
    /// files that were not yet what they were going to be.
    pub(super) async fn apply(&self, scope: &Scope, staged: Staged) -> Result<()> {
        let (fs, dirs) = (self.fs.clone(), self.dirs.clone());

        let (told, result) = run_blocking(move || {
            let _applying = APPLYING.lock().unwrap_or_else(PoisonError::into_inner);
            let told = clear_leftovers(&fs, &dirs, &staged);
            Ok((told, apply(&fs, &staged)))
        })
        .await?;

        told.tell(scope);
        result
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

/// Remove what applying left under a temporary name when it was interrupted,
/// in the directories that something is staged in. That is only what stuva
/// generates, which is generated again if it is needed, and only once the
/// process that left it is gone. Anything else might be the only copy of what
/// it is, and is left where it is.
fn clear_leftovers(fs: &Filesystem, dirs: &Dirs, staged: &Staged) -> Told {
    let mut told = Told::default();

    let paths = staged.operations().into_iter().flat_map(|operation| {
        [
            Some(operation.path().to_owned()),
            operation.source().map(Path::to_owned),
        ]
    });

    let parents = paths
        .flatten()
        .filter_map(|path| Some(path.parent()?.to_owned()))
        .collect::<BTreeSet<_>>();

    for dir in parents {
        // What can't be looked at is left for applying to fail on.
        let Ok(entries) = crate::fs::read_dir(fs, &dir) else {
            continue;
        };

        for entry in entries {
            let pid = entry
                .path
                .file_name()
                .and_then(|name| left_by(name.to_str()?));

            if pid.is_none_or(is_running) {
                continue;
            }

            let path = entry.path.display();

            match crate::expose::is_generated(fs, dirs, &entry.path, entry.file_type, |_| true) {
                Ok(true) => {
                    if let Err(e) = fs.remove_file(&entry.path) {
                        told.warning(format_args!(
                            "could not remove {path}, which was left by a run of stuva that was interrupted: {e}"
                        ));
                    }
                }
                Ok(false) => told.warning(format_args!(
                    "leaving {path} alone, which was left by a run of stuva that was interrupted, since it is not something that stuva generates"
                )),
                Err(e) => told.warning(format_args!(
                    "leaving {path} alone, which was left by a run of stuva that was interrupted, since it could not be read: {e}"
                )),
            }
        }
    }

    told
}

/// The process that left something with a temporary name, which is
/// `.stuva-<pid>-<number>`.
fn left_by(name: &str) -> Option<u32> {
    let (pid, number) = name.strip_prefix(TEMPORARY)?.split_once('-')?;
    let is_number = |text: &str| !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit());

    (is_number(pid) && is_number(number))
        .then(|| pid.parse().ok())
        .flatten()
}

/// Whether the process `pid` might still be applying something. This one is
/// not, since applying is done one at a time.
fn is_running(pid: u32) -> bool {
    if pid == process::id() {
        return false;
    }

    let Some(pid) = i32::try_from(pid).ok().and_then(Pid::from_raw) else {
        return false;
    };

    // One that is not allowed to be signalled is there all the same.
    !matches!(test_kill_process(pid), Err(Errno::SRCH))
}

fn apply(fs: &Filesystem, staged: &Staged) -> Result<()> {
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
