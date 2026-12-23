//! Keeping `current` of a package in step with the install in use. What it is
//! made of, and why things are done in the order they are, is in
//! [`crate::current`].

use std::mem;
use std::path::{Path, PathBuf};

use because::Context as _;
use fanfare::Scope;
use terrarium::{Filesystem, Kind};

use super::{App, Changes, Force, STAGING};

use crate::blocking::run_blocking;
use crate::current::{self, Base, CURRENT, How, Merge, Snapshot, Switch, Tree};
use crate::db::{FileRow, Install, InstallId};
use crate::error::{Error, Message, Result, fail};
use crate::fs::optional;
use crate::kept::{self, Conflict, Decision, Difference, Place, Rules};
use crate::tell::{self, Told};

/// What is being switched is in, inside of [`STAGING`]. Below it is the name of
/// the package, and then what is described by [`Switch`].
const SWITCHING: &str = "switch-";

/// The install that `current` was made from.
struct Source {
    install: Install,
    dir: PathBuf,
    files: Vec<FileRow>,
    snapshot: Snapshot,
}

impl Source {
    fn base(&self) -> Base {
        Base::new(&self.files, &self.snapshot)
    }
}

/// An install which `current` is made from instead.
pub(super) struct Target {
    /// `None` for one that is not in the database yet.
    pub id: Option<InstallId>,
    pub version: String,
    pub dir: PathBuf,
    pub files: Vec<FileRow>,
    pub snapshot: Snapshot,
}

/// `current` of a package, which is about to be replaced.
pub(super) struct Replacing {
    name: String,
    how: How,
    /// The install in use, if there is one.
    active: Option<InstallId>,
    /// What `current` was made from, if it has files of its own.
    from: Option<Source>,
    /// The install that goes away, if the same version is installed again.
    again: Option<Source>,
    /// What is told once it is replaced for real.
    told: Told,
}

impl Replacing {
    /// Tell that the install which goes away has been moved, since the new one is
    /// in its place.
    pub fn moved_to(&mut self, dir: &Path) {
        let Some(again) = &mut self.again else {
            return;
        };

        again.dir = dir.to_owned();

        if let Some(from) = &mut self.from
            && from.install.id == again.install.id
        {
            from.dir = dir.to_owned();
        }
    }
}

/// `current` of a package after it has been replaced.
pub(super) struct Replaced {
    replacing: Replacing,
    switch: Switch,
    to: Target,
    /// What was in the install that it was made from before.
    before: Option<Tree>,
    /// What is known about the files of the new one, if there is anything new to
    /// know.
    snapshot: Option<Snapshot>,
}

impl Replaced {
    pub fn snapshot(&self) -> Option<Snapshot> {
        self.snapshot.clone()
    }
}

/// What there is in place of `current`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum There {
    Nothing,
    Dir,
    /// A link to something in the directory of the package.
    Link,
    Other,
}

fn there(fs: &Filesystem, current: &Path) -> Result<There> {
    let context = || Message::Reading {
        path: current.to_owned(),
    };

    let Some(metadata) = optional(fs.symlink_metadata(current)).with_context(context)? else {
        return Ok(There::Nothing);
    };

    Ok(match metadata.kind() {
        Kind::Dir => There::Dir,
        Kind::Symlink => {
            let target = fs.read_link(current).with_context(context)?;
            let parent = current.parent().unwrap_or(current);
            let is_ours = parent.join(target).parent() == Some(parent);
            if is_ours { There::Link } else { There::Other }
        }
        _ => There::Other,
    })
}

/// Tell about what came out of putting things back.
fn tell(told: &mut Told, name: &str, notes: Vec<String>) {
    for note in notes {
        told.warning(format_args!("{name}: {note}"));
    }
}

impl App {
    /// The directory that an install was unpacked to.
    pub(super) async fn unpacked(&self, install: &Install) -> Result<PathBuf> {
        let Install { name, version, .. } = install;
        let dir = self.dirs.install(name, version);

        // Installs could have this name before, and stay there until something
        // is changed, see `rename_unpacked`.
        if !version.eq_ignore_ascii_case(CURRENT) || install.through_current {
            return Ok(dir);
        }

        let before = self.dirs.packages.join(name).join(version);
        let fs = self.fs.clone();

        run_blocking(move || {
            let is_there = |path: &Path| {
                fs.symlink_metadata(path)
                    .is_ok_and(|m| m.kind() == Kind::Dir)
            };

            Ok(if !is_there(&dir) && is_there(&before) {
                before
            } else {
                dir
            })
        })
        .await
    }

    /// The directory which the programs of an install use, which is where what
    /// they have saved is.
    pub(super) async fn live(&self, install: &Install) -> Result<PathBuf> {
        let dir = self.unpacked(install).await?;

        if !install.active || !install.through_current {
            return Ok(dir);
        }

        let current = self.dirs.current(&install.name);
        let fs = self.fs.clone();

        run_blocking(move || {
            let is_dir = there(&fs, &current)? == There::Dir;
            Ok(if is_dir { current } else { dir })
        })
        .await
    }

    /// Where something that an install exposes leads to.
    pub(super) async fn exposes(&self, install: &Install) -> Result<PathBuf> {
        if install.through_current {
            Ok(self.dirs.current(&install.name))
        } else {
            self.unpacked(install).await
        }
    }

    /// Where `current` is and how it is made, along with whether that is so.
    /// `None` if nothing goes through it yet.
    pub async fn current(&self, install: &Install) -> Result<Option<(PathBuf, How, bool)>> {
        if !install.active || !install.through_current {
            return Ok(None);
        }

        let how = self.db.policy(&install.name).await?.current;
        let dir = self.unpacked(install).await?;
        let current = self.dirs.current(&install.name);
        let fs = self.fs.clone();

        run_blocking(move || {
            let in_place = current::is_in_place(&fs, how, &dir, &current);
            Ok(Some((current, how, in_place)))
        })
        .await
    }

    /// What is different in an install, and what has been decided about it. Not
    /// everything is read if it does not have to be `thorough`.
    pub(super) async fn find_differences(
        &self,
        install: &Install,
        rules: Rules,
        thorough: bool,
    ) -> Result<
        impl FnOnce(&dyn Fn(u64)) -> Result<(Vec<FileRow>, Vec<Difference>)> + Send + 'static + use<>,
    > {
        let files = self.db.files(install.id).await?;
        let snapshot = self.db.snapshot(install.id).await?;
        let dir = self.unpacked(install).await?;
        let live = self.live(install).await?;
        let (fs, active) = (self.fs.clone(), install.active);

        Ok(move |progress: &dyn Fn(u64)| {
            let changes = if live == dir {
                current::compare(&fs, &dir, &files, &snapshot, thorough, progress)?
            } else {
                let base = Base::new(&files, &snapshot).thorough(thorough);
                Merge::look(&fs, &dir, &live, &base, progress)?.changes(&files)
            };

            let found = kept::decided(&fs, &[&live, &dir], changes, &files, &rules, active)?;
            Ok((files, found))
        })
    }

    /// Get ready to make `current` from another install or in another way, for
    /// which what was saved in it is put back where it belongs. `None` if it
    /// already is as it should be, and does not have to be made `again`.
    pub(super) async fn replacing(
        &self,
        name: &str,
        version: &str,
        how: How,
        again: bool,
    ) -> Result<Option<Replacing>> {
        let installs = self.db.installs_of(name).await?;
        let same = installs.iter().find(|i| i.version == version).cloned();
        let active = installs.into_iter().find(|i| i.active);

        if let Some(active) = &active
            && active.version == version
            && !again
            && let Some((_, before, true)) = self.current(active).await?
            && before == how
        {
            return Ok(None);
        }

        let current = self.dirs.current(name);
        let there = {
            let (fs, current) = (self.fs.clone(), current.clone());
            run_blocking(move || there(&fs, &current)).await?
        };

        let source = active.as_ref().filter(|active| active.through_current);

        if there == There::Other || (there == There::Dir && source.is_none()) {
            fail!(Message::NotOurs {
                path: current,
                name: name.to_owned()
            });
        }

        let mut told = Told::default();

        let from = match source {
            Some(install) if there == There::Dir => {
                let (source, settled) = self.settle(install.clone(), current).await?;
                told.append(settled);
                Some(source)
            }
            _ => None,
        };

        let again = match same {
            Some(same) if again => Some(self.source(same).await?),
            _ => None,
        };

        Ok(Some(Replacing {
            name: name.to_owned(),
            how,
            active: active.map(|active| active.id),
            from,
            again,
            told,
        }))
    }

    async fn source(&self, install: Install) -> Result<Source> {
        Ok(Source {
            dir: self.dirs.install(&install.name, &install.version),
            files: self.db.files(install.id).await?,
            snapshot: self.db.snapshot(install.id).await?,
            install,
        })
    }

    /// Put what was saved in `current` back in the install it was made from.
    async fn settle(&self, install: Install, current: PathBuf) -> Result<(Source, Told)> {
        let source = self.source(install).await?;

        let (fs, temporary) = (self.fs.clone(), self.temporary());

        run_blocking(move || {
            let mut told = Told::default();
            let notes = gather(&fs, &source.dir, &current, &source.base(), &temporary)?;
            tell(&mut told, &source.install.name, notes);
            Ok((source, told))
        })
        .await
    }

    /// What `current` is made from when switching to something that already is
    /// installed.
    pub(super) async fn made_from(&self, install: &Install) -> Result<Target> {
        Ok(Target {
            id: Some(install.id),
            version: install.version.clone(),
            dir: self.dirs.install(&install.name, &install.version),
            files: self.db.files(install.id).await?,
            snapshot: self.db.snapshot(install.id).await?,
        })
    }

    /// A path in the staging area that nothing else uses.
    fn temporary(&self) -> PathBuf {
        let name = format!("gathering-{}", self.stage());
        self.dirs.packages.join(STAGING).join(name)
    }

    /// Replace `current`. If this fails it is as it was, and what there is to
    /// tell about getting ready for it is told in `scope`.
    pub(super) async fn replace(
        &self,
        scope: &Scope,
        mut replacing: Replacing,
        to: Target,
    ) -> Result<Replaced> {
        let dir = self.switching(&replacing.name);
        let current = self.dirs.current(&replacing.name);
        let fs = self.fs.clone();
        // Kept here so that it is not lost if this fails.
        let mut told = mem::take(&mut replacing.told);

        let result = run_blocking(move || {
            let before = match &replacing.from {
                Some(from) => Some(Tree::read(&fs, &from.dir, &from.base(), &|_| {})?),
                None => None,
            };

            let label = match replacing.active {
                Some(id) => id.to_string(),
                None => String::from("none"),
            };

            let build = |path: &Path| {
                current::build(&fs, replacing.how, &to.dir, path, &to.files, &to.snapshot)
            };

            let (switch, built) = Switch::place(&fs, dir, &current, (&label, &to.version), build)
                .with_context(|| Message::Creating {
                path: current.to_owned(),
            })?;

            if let Some(e) = built.copied {
                let note = format!(
                    "{}: using copies of its files, since there can't be hard links to them: {e}",
                    replacing.name
                );

                replacing.told.note(note);
            }

            Ok(Replaced {
                replacing,
                switch,
                to,
                before,
                snapshot: built.snapshot,
            })
        })
        .await;

        match result {
            Ok(mut replaced) => {
                told.append(mem::take(&mut replaced.replacing.told));
                replaced.replacing.told = told;
                Ok(replaced)
            }
            Err(e) => {
                told.tell(scope);
                Err(e)
            }
        }
    }

    /// Where something is while it is being switched.
    fn switching(&self, name: &str) -> PathBuf {
        let switching = format!("{SWITCHING}{}", self.stage());
        self.dirs.packages.join(STAGING).join(switching).join(name)
    }

    /// Put back what was there before it was replaced, along with what has been
    /// saved since then.
    pub(super) async fn put_back(&self, scope: &Scope, replaced: Replaced) -> Result<()> {
        let Replaced {
            replacing,
            switch,
            to,
            snapshot,
            ..
        } = replaced;

        let Replacing {
            name,
            active,
            from,
            again,
            told,
            ..
        } = replacing;

        told.tell(scope);

        let installs = self.db.installs_of(&name).await?;
        let active = installs.iter().find(|i| Some(i.id) == active);

        // It can be somewhere else until that has been undone as well.
        let into = match (active, from.or(again)) {
            (Some(active), Some(from)) if active.id == from.install.id => Some(from.dir),
            (Some(active), _) => Some(self.dirs.install(&name, &active.version)),
            (None, _) => None,
        };

        let abandoned = Abandoned {
            is_installed: to.id.is_some(),
            base: Base::new(&to.files, &snapshot.unwrap_or(to.snapshot)),
            version: to.version,
            dir: to.dir,
            into,
            rules: self.db.rules(&name).await?,
            temporary: self.temporary(),
            name,
        };

        let current = self.dirs.current(&abandoned.name);
        let (fs, scope) = (self.fs.clone(), scope.clone());

        run_blocking(move || {
            switch.undo(&fs)?;

            if switch.was_placed(&fs)? {
                abandoned.save(&scope, &fs, &switch, &current)?;
            }

            switch.discard(&fs);
            Ok(())
        })
        .await
    }

    /// Gather what was saved in what was replaced while that was being done.
    /// Until this has been done it can't be removed.
    pub(super) async fn gather_late(
        &self,
        scope: &Scope,
        mut replaced: Replaced,
    ) -> Result<Replaced> {
        mem::take(&mut replaced.replacing.told).tell(scope);
        let rules = self.db.rules(&replaced.replacing.name).await?;
        let (fs, temporary) = (self.fs.clone(), self.temporary());
        let scope = scope.clone();

        run_blocking(move || {
            let mut told = Told::default();

            let Replacing {
                name, from, again, ..
            } = &replaced.replacing;

            if let (Some(from), Some((_, old))) = (from, &replaced.switch.old)
                && there(&fs, old)? == There::Dir
            {
                let notes = gather(&fs, &from.dir, old, &from.base(), &temporary)?;
                tell(&mut told, name, notes);
            }

            // That is going away as well, so this is the last chance to keep
            // anything from it.
            if let Some(again) = again {
                let Source {
                    dir,
                    files,
                    snapshot,
                    ..
                } = again;

                let changes = current::compare(&fs, dir, files, snapshot, false, &|_| {})?;
                let found = kept::decided(&fs, &[dir], changes, files, &rules, true)?;

                let to = Place {
                    dir: &replaced.to.dir,
                    rows: &replaced.to.files,
                };

                let mut late = Vec::new();

                for difference in found.iter().filter(|difference| difference.is_kept()) {
                    if !kept::is_carried(&fs, &difference.path, dir, to.dir)? {
                        late.push(difference.path.as_str());
                    }
                }

                let from = Place { dir, rows: files };
                let carried = kept::carry(&fs, &late, from, to, Conflict::Beside)?;
                tell(&mut told, name, carried.notes);
            }

            told.tell(&scope);
            Ok(replaced)
        })
        .await
    }

    /// Remove what was replaced, and remember what the install that it was made
    /// from has in it by now. `id` is the install in use.
    pub(super) async fn finish_replacing(&self, replaced: Replaced, id: InstallId) -> Result<()> {
        let fs = self.fs.clone();

        let left = run_blocking(move || {
            replaced.switch.finish(&fs)?;

            let Replaced {
                replacing: Replacing {
                    from, again, how, ..
                },
                to,
                before,
                ..
            } = replaced;

            let Some((from, before)) = from.zip(before) else {
                return Ok(None);
            };

            let is_same = from.install.version == to.version;

            // Otherwise it either is gone, or this was found out when the new
            // one was made from it.
            if is_same && (again.is_some() || how != How::Symlink) {
                return Ok(None);
            }

            let left = current::left(&fs, &from.dir, &from.files, &before)?;
            Ok(Some((if is_same { id } else { from.install.id }, left)))
        })
        .await?;

        if let Some((id, left)) = left {
            self.db.put_snapshot(id, left).await?;
        }

        Ok(())
    }

    /// Move `current` aside, since the install in use is about to be removed.
    pub(super) async fn take_away(
        &self,
        scope: &Scope,
        install: &Install,
    ) -> Result<Option<Switch>> {
        if !install.active || !install.through_current {
            return Ok(None);
        }

        let dir = self.switching(&install.name);
        let current = self.dirs.current(&install.name);
        let (fs, label, version) = (
            self.fs.clone(),
            install.id.to_string(),
            install.version.clone(),
        );
        let scope = scope.clone();

        run_blocking(move || match there(&fs, &current)? {
            There::Nothing => Ok(None),
            There::Dir | There::Link => {
                let switch = Switch::take_away(&fs, dir, &current, (&label, &version))?;
                Ok(Some(switch))
            }
            There::Other => {
                scope.warning(format_args!(
                    "leaving {} alone, since it is no longer what stuva put there",
                    current.display()
                ));
                Ok(None)
            }
        })
        .await
    }

    /// Finish or undo every switch that was interrupted. Returns the packages
    /// that it was undone for, which might expose something that is not there.
    pub(super) async fn recover_switches(&self, scope: &Scope) -> Result<Vec<String>> {
        let staging = self.dirs.packages.join(STAGING);
        let fs = self.fs.clone();

        let found = run_blocking(move || {
            let entries = |dir: &Path| {
                let entries =
                    optional(crate::fs::read_dir(&fs, dir)).with_context(|| Message::Reading {
                        path: dir.to_owned(),
                    })?;
                Ok::<_, Error>(entries.unwrap_or_default())
            };

            let mut found = Vec::new();

            for switching in entries(&staging)? {
                let is_one = switching
                    .path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name.starts_with(SWITCHING));

                if is_one && switching.kind == Kind::Dir {
                    for package in entries(&switching.path)? {
                        if let Some(name) = package.path.file_name().and_then(|name| name.to_str())
                        {
                            found.push((name.to_owned(), package.path));
                        }
                    }
                }
            }

            Ok(found)
        })
        .await?;

        let mut undone = Vec::new();

        for (name, dir) in found {
            let context = || Message::Recovering { name: name.clone() };

            if self
                .recover_switch(scope, &name, dir)
                .await
                .with_context(context)?
            {
                undone.push(name);
            }
        }

        Ok(undone)
    }

    async fn recover_switch(&self, scope: &Scope, name: &str, dir: PathBuf) -> Result<bool> {
        let current = self.dirs.current(name);

        let switch = {
            let (fs, current) = (self.fs.clone(), current.clone());

            run_blocking(move || match Switch::find(&fs, dir, &current)? {
                Some(switch) => {
                    let placed = switch.is_placed(&fs)?;
                    Ok(Some((switch, placed)))
                }
                None => Ok(None),
            })
            .await?
        };

        let Some((switch, placed)) = switch else {
            return Ok(false);
        };

        let installs = self.db.installs_of(name).await?;
        let active = installs.iter().find(|i| i.active);
        let to = installs.iter().find(|i| i.version == switch.to);
        let label = switch.old.as_ref().map(|(label, _)| label.as_str());
        let id = label.and_then(|label| label.parse::<InstallId>().ok());
        let from = id.and_then(|id| installs.iter().find(|i| i.id == id));

        // Installing the same version again gives it another identifier, and so
        // does changing how it is exposed. If it is the same version, then it
        // was made from what is there now whether that was recorded or not.
        let is_same = active.is_some_and(|i| i.through_current && i.version == switch.to);

        if placed && (is_same || (id.is_some() && from.is_none())) {
            // Otherwise it was removed or replaced.
            let from = match from {
                Some(from) => Some(self.source(from.clone()).await?),
                None => None,
            };

            let (fs, temporary) = (self.fs.clone(), self.temporary());
            let (name, scope) = (name.to_owned(), scope.clone());

            run_blocking(move || {
                if let (Some(from), Some((_, old))) = (from, &switch.old)
                    && there(&fs, old)? == There::Dir
                {
                    let mut told = Told::default();
                    let notes = gather(&fs, &from.dir, old, &from.base(), &temporary)?;
                    tell(&mut told, &name, notes);
                    told.tell(&scope);
                }

                switch.finish(&fs)
            })
            .await?;

            return Ok(is_same);
        }

        let abandoned = Abandoned {
            base: match to {
                Some(to) => self.source(to.clone()).await?.base(),
                None => Base::unknown(),
            },
            is_installed: to.is_some(),
            version: switch.to.clone(),
            dir: self.dirs.install(name, &switch.to),
            into: active.map(|active| self.dirs.install(name, &active.version)),
            rules: self.db.rules(name).await?,
            temporary: self.temporary(),
            name: name.to_owned(),
        };

        let (fs, scope) = (self.fs.clone(), scope.clone());

        run_blocking(move || {
            switch.undo(&fs)?;

            if switch.was_placed(&fs)? {
                abandoned.save(&scope, &fs, &switch, &current)?;
            }

            switch.discard(&fs);
            Ok(true)
        })
        .await
    }

    /// Expose what is in use again, after something was interrupted. It is not
    /// what anybody asked for, so this does not fail.
    pub(super) async fn repair(&self, scope: &Scope, name: &str) {
        let result = async {
            let installs = self.db.installs_of(name).await?;

            let Some(active) = installs.into_iter().find(|i| i.active) else {
                return Ok(());
            };

            self.check_there(name, &active.version).await?;
            let entrypoints = self.db.entrypoints(name).await?;
            let exposure = self.exposure(&active, entrypoints).await?;

            let force = Force::with_use(&active);

            self.change(scope, &active, &exposure, Changes::default(), None, force)
                .await
                .map(drop)
        };

        if let Err(e) = result.await {
            let warning = format_args!(
                "{name} might not work, since it could not be exposed again after being interrupted: {e:#}"
            );

            drop(
                tell::warn(scope, warning, &e)
                    .hint(format_args!("use `stuva use {name}@<version>` to fix it")),
            );
        }
    }

    /// Move what an earlier version of stuva has unpacked for a version that is
    /// called `current`, so that it is not in the way of what is called that
    /// now. Returns the packages that have to be exposed again.
    pub(super) async fn rename_unpacked(&self) -> Result<Vec<String>> {
        let mut renamed = Vec::new();

        for install in self.db.installs().await? {
            if !install.version.eq_ignore_ascii_case(CURRENT) || install.through_current {
                continue;
            }

            let before = self.unpacked(&install).await?;
            let dir = self.dirs.install(&install.name, &install.version);

            if before != dir {
                let fs = self.fs.clone();

                run_blocking(move || {
                    fs.rename(&before, &dir).with_context(|| Message::Moving {
                        from: before.clone(),
                        to: dir.clone(),
                    })
                })
                .await?;
            }

            if install.active {
                renamed.push(install.name);
            }
        }

        Ok(renamed)
    }
}

fn gather(
    fs: &Filesystem,
    install: &Path,
    current: &Path,
    base: &Base,
    temporary: &Path,
) -> Result<Vec<String>> {
    if let Some(parent) = temporary.parent() {
        fs.create_dir_all(parent)
            .with_context(|| Message::Creating {
                path: parent.to_owned(),
            })?;
    }

    current::gather(fs, install, current, base, temporary)
}

/// An install which was not switched to after all.
struct Abandoned {
    name: String,
    version: String,
    dir: PathBuf,
    /// Whether it stays, so that what is not kept can be in there.
    is_installed: bool,
    /// What is known about its files.
    base: Base,
    /// The directory of the install in use, if there is one.
    into: Option<PathBuf>,
    rules: Rules,
    temporary: PathBuf,
}

impl Abandoned {
    /// Save what programs have saved in what was made from it, which has been in
    /// use for a while. What they are run from by now is `current`.
    fn save(&self, scope: &Scope, fs: &Filesystem, switch: &Switch, current: &Path) -> Result<()> {
        let is_dir = |path: &Path| Ok::<_, Error>(there(fs, path)? == There::Dir);
        let built = &switch.built();
        let found = there(fs, built)?;

        // Nothing is left of it if that already has been dealt with.
        if !is_dir(&self.dir)? {
            return Ok(());
        }

        let mut into = Vec::new();

        if let Some(dir) = &self.into {
            if is_dir(current)? {
                into.push(current.to_owned());
            }

            into.push(dir.clone());
        }

        // Only what is kept follows along if the rest has somewhere to be.
        let stays = self.is_installed || into.is_empty();
        // Nothing can have been decided about what is not UTF-8.
        let is_kept = |path: &Path| {
            path.to_str()
                .is_some_and(|path| self.rules.decide(path) == Some(Decision::Keep))
        };

        let follows = |path: &Path| !stays || is_kept(path);
        let temporary = &self.temporary;

        if let Some(parent) = temporary.parent() {
            fs.create_dir_all(parent)
                .with_context(|| Message::Creating {
                    path: parent.to_owned(),
                })?;
        }

        let saved = match (found, switch.since(fs)?) {
            (There::Dir, since) => {
                // It is compared to the install if that is still going to be
                // there.
                let unknown = Base::unknown();
                let base = if stays { &unknown } else { &self.base };
                // The install stays there to have it otherwise.
                let since = since.filter(|_| !stays);
                current::rescue(
                    fs, &self.dir, built, base, since, &into, &follows, temporary,
                )?
            }
            (There::Link, Some(since)) => {
                into.retain(|into| *into != self.dir);
                current::rescue_since(fs, &self.dir, since, &into, &follows, &is_kept, temporary)?
            }
            _ => return Ok(()),
        };

        if let Some(into) = self.into.as_ref().filter(|_| !saved.is_empty()) {
            scope.warning(format_args!(
                "{}: what was saved while switching to {}, which did not work, is in {} now: {}",
                self.name,
                self.version,
                into.display(),
                saved.join(", ")
            ));
        }

        if stays && found == There::Dir {
            let mut told = Told::default();
            let notes = gather(fs, &self.dir, built, &self.base, temporary)?;
            tell(&mut told, &self.name, notes);
            told.tell(scope);
        }

        Ok(())
    }
}
