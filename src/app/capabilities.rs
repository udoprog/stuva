//! Giving programs the capabilities that the user has chosen for them.
//!
//! Only root can do that, and it is lost whenever the file is replaced. So this
//! comes last in every command that could have done so, and runs `setcap`
//! through `sudo` once for everything that is different. Nothing else is ever
//! run as root.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::{OsStr, OsString};
use std::path::PathBuf;

use because::Context as _;
use fanfare::Scope;
use relative_path::RelativePathBuf;
use terrarium::Capabilities;

use super::{App, EditOptions, Locked};

use crate::blocking::run_blocking;
use crate::db::Install;
use crate::entry::{Choices, File};
use crate::error::{Message, Result, fail};
use crate::expose::argument;
use crate::format::Format;
use crate::hint::hint;
use crate::platform::Os;
use crate::strategy::{Area, Link, LinkKind};
use crate::system::Env;
use crate::wine::in_path;

/// What to do about programs that are recommended to have capabilities, which
/// the user has not decided on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Recommend {
    Ask,
    /// Only mention it.
    Tell,
    Ignore,
}

/// A package where the files of programs might not have what they should.
#[derive(Default, Clone)]
pub(super) struct Touched {
    /// The files that had been given something before it was changed.
    before: BTreeSet<RelativePathBuf>,
    /// The programs that the user just chose this for, so there is no reason to
    /// ask again.
    agreed: BTreeSet<String>,
}

pub(super) type AllTouched = BTreeMap<String, Touched>;

/// A program of the install in use, as far as it matters for what it is allowed
/// to do.
pub struct Capable {
    pub name: String,
    source: RelativePathBuf,
    /// Where its file is, without any links.
    path: PathBuf,
    /// What has been chosen, if anything has.
    pub chosen: Option<Capabilities>,
    /// What a recipe has for it.
    pub recommended: Option<Capabilities>,
    /// What it has right now.
    pub has: Capabilities,
}

impl Capable {
    /// What is recommended, if that still is to be decided on.
    fn undecided(&self) -> Option<Capabilities> {
        self.recommended
            .filter(|recommended| self.chosen.is_none() && !self.has.has(*recommended))
    }

    /// Whether it does not have what was chosen.
    pub fn is_lacking(&self) -> bool {
        self.chosen
            .is_some_and(|chosen| !chosen.is_empty() && chosen != self.has)
    }

    /// Describe what it is allowed to do, if there is anything to tell.
    pub fn describe(&self) -> Option<String> {
        Some(match (self.chosen, self.recommended) {
            (Some(chosen), _) if self.is_lacking() => {
                format!("{chosen}, as chosen, but it has not been given that")
            }
            (Some(chosen), _) => format!("{chosen}, as chosen"),
            (None, _) if !self.has.is_empty() => format!("{}, but not by stuva", self.has),
            (None, Some(recommended)) => format!("none, but {recommended} is recommended"),
            (None, None) => return None,
        })
    }

    /// What there is to choose, as the argument of `--capabilities`.
    pub fn choice(&self) -> Option<String> {
        self.chosen
            .filter(|chosen| !chosen.is_empty())
            .or(self.recommended)
            .map(Capabilities::argument)
    }
}

/// The command which chooses the capabilities of a program.
pub fn choose(package: &str, name: &str, option: &str) -> String {
    format!(
        "stuva entry edit {} {} {option}",
        argument(package),
        argument(name)
    )
}

impl App {
    /// Remember that the install in use of a package is not what it was, or is to
    /// be looked at anyway.
    pub(super) async fn touch(&self, package: &str) {
        let mut touched = self.touched.lock().await;
        touched.entry(package.to_owned()).or_default();
    }

    /// Remember which files in an install have been given something, since that
    /// is about to change. What has been chosen is for `agreed`, if it is for
    /// any program.
    pub(super) async fn touch_before(
        &self,
        package: &str,
        before: impl IntoIterator<Item = RelativePathBuf>,
        agreed: Option<&str>,
    ) {
        let mut touched = self.touched.lock().await;
        let touched = touched.entry(package.to_owned()).or_default();
        touched.before.extend(before);
        touched.agreed.extend(agreed.map(str::to_owned));
    }

    /// The files of an install that the user has chosen capabilities for.
    pub(super) async fn given(&self, install: &Install) -> Result<Vec<RelativePathBuf>> {
        let entrypoints = self.db.entrypoints(&install.name).await?;
        let planned = self.db.links(install.id).await?;

        let explicit = entrypoints.explicit.iter();
        let explicit = explicit.map(|entry| (entry.name.as_str(), &entry.choices));
        let modified = entrypoints.modified.iter();
        let modified = modified.map(|entry| (entry.name(), &entry.choices));

        let given = explicit
            .chain(modified)
            .filter(|(_, choices)| choices.capabilities.is_some_and(|all| !all.is_empty()))
            .filter_map(|(name, _)| Some(entrypoints.get(name, &planned)?.0?.to_owned()));

        Ok(given.collect())
    }

    /// Make sure that a program can have capabilities.
    pub(super) async fn check_capabilities(
        &self,
        install: &Install,
        link: &Link,
        choices: &Choices,
    ) -> Result<()> {
        if choices.capabilities.is_none_or(Capabilities::is_empty) {
            return Ok(());
        }

        let name = &link.dest;

        if self.host.os != Os::Linux {
            fail!(Message::OnlyOnLinux {
                name: name.to_string()
            });
        }

        let is_native = matches!(link.kind, LinkKind::Symlink | LinkKind::Wrapper)
            && self
                .file(install, &link.source)
                .await?
                .is_some_and(|file| is_native(&file));

        if !is_native {
            fail!(Message::NotNative {
                name: name.to_string()
            });
        }

        Ok(())
    }

    /// The programs of the install in use which something is chosen or
    /// recommended for, along with those that have something if `all` are looked
    /// at.
    pub async fn capable(&self, install: &Install, all: bool) -> Result<Vec<Capable>> {
        if self.host.os != Os::Linux || !install.active {
            return Ok(Vec::new());
        }

        let heuristics = self.heuristics().await?.clone();
        let entrypoints = self.db.entrypoints(&install.name).await?;
        let planned = self.automatic(install, &entrypoints).await?;
        let mut found = Vec::new();

        for placed in self.db.exposed(install.id).await? {
            let link = placed.link;

            if link.area != Area::Bin || !matches!(link.kind, LinkKind::Symlink | LinkKind::Wrapper)
            {
                continue;
            }

            let chosen = entrypoints
                .get(link.dest.as_str(), &planned)
                .and_then(|(_, choices)| choices.capabilities);

            let recommended = link
                .source
                .file_name()
                .and_then(|name| heuristics.capabilities(name));

            if all || chosen.is_some() || recommended.is_some() {
                found.push((link, chosen, recommended));
            }
        }

        if found.is_empty() {
            return Ok(Vec::new());
        }

        let dir = self.live(install).await?;
        let fs = self.fs.clone();

        run_blocking(move || {
            let mut out = Vec::new();

            for (link, chosen, recommended) in found {
                // What is wrong with a file is told by what is about files.
                let Ok(path) = fs.canonicalize(&link.source.to_path(&dir)) else {
                    continue;
                };

                let has = fs
                    .capabilities(&path)
                    .with_context(|| Message::Reading { path: path.clone() })?;

                // Most of them are like this, so do not read any of those.
                if has.is_empty() && chosen.is_none() && recommended.is_none() {
                    continue;
                }

                let is_native = File::on_disk(&*fs, &dir, &link.source)
                    .is_ok_and(|file| file.is_some_and(|file| is_native(&file)));

                if !is_native {
                    continue;
                }

                out.push(Capable {
                    name: link.dest.into_string(),
                    has,
                    source: link.source,
                    path,
                    chosen,
                    recommended,
                });
            }

            Ok(out)
        })
        .await
    }

    /// Deal with the capabilities of everything that has been changed. Returns
    /// whether they ended up the way that the user wants them to be.
    pub async fn settle_capabilities(
        &self,
        scope: &Scope,
        env: &Env,
        recommend: Recommend,
    ) -> Result<bool> {
        let names = self
            .touched
            .lock()
            .await
            .keys()
            .cloned()
            .collect::<Vec<_>>();

        if names.is_empty() {
            return Ok(true);
        }

        // Most of the time there is nothing to do, which is no reason to have what
        // already is done fail.
        let mut lock = None;

        if recommend != Recommend::Ignore {
            for name in &names {
                self.recommend(scope, env, name, recommend, &mut lock)
                    .await?;
            }
        }

        let mut settling = Settling::default();

        for (package, touched) in std::mem::take(&mut *self.touched.lock().await) {
            let installs = self.db.installs_of(&package).await?;

            if let Some(install) = installs.iter().find(|install| install.active) {
                self.compare_capabilities(install, &touched, &mut settling)
                    .await?;
            }
        }

        if settling.args.is_empty() {
            return Ok(true);
        }

        if lock.is_none() {
            lock = Some(self.lock(scope).await?);
        }

        let is_done = self.run_setcap(scope, env, settling).await;
        drop(lock);
        is_done
    }

    /// Ask about what is recommended for the programs of a package, or only tell
    /// about it.
    async fn recommend(
        &self,
        scope: &Scope,
        env: &Env,
        package: &str,
        recommend: Recommend,
        lock: &mut Option<Locked>,
    ) -> Result<()> {
        let installs = self.db.installs_of(package).await?;

        let Some(install) = installs.iter().find(|install| install.active) else {
            return Ok(());
        };

        for program in self.capable(install, false).await? {
            let Some(recommended) = program.undecided() else {
                continue;
            };

            let name = program.name.clone();

            let choose = |option: &str| choose(package, &name, option);
            let give = choose(&format!("--capabilities {}", recommended.argument()));
            let instead = format!(
                "use `{give}` to give it that, or `{}` to not be told again",
                choose("--no-capabilities")
            );
            let mut asked = false;

            let answer = match recommend {
                Recommend::Ask if scope.can_ask() => {
                    let mut text = format!(
                        "{name} might need capabilities to work, which let it do some of what only root can:"
                    );

                    for line in recommended.explain() {
                        text.push_str(&format!("\n  {line}"));
                    }

                    text.push_str("\nAnything that you run can use it to do the same. This is done with sudo, for every version of it.");
                    scope.note(text);

                    let question = format!("give {name} these capabilities?");
                    let confirm = scope.confirm(question, &instead);
                    asked = true;
                    confirm.try_ask_async().await.context(Message::Asking)?
                }
                Recommend::Ask | Recommend::Tell | Recommend::Ignore => None,
            };

            let chosen = match answer {
                Some(true) => recommended,
                Some(false) => {
                    hint!(scope, "use `{give}` if you change your mind");
                    Capabilities::NONE
                }
                None => {
                    self.done(scope, format!("{name} might need {recommended} to work"));

                    if !asked {
                        scope.hint(&instead);
                    }

                    continue;
                }
            };

            let options = EditOptions {
                choices: Choices {
                    capabilities: Some(chosen),
                    ..Choices::default()
                },
                ..EditOptions::default()
            };

            if lock.is_none() {
                *lock = Some(self.lock(scope).await?);
            }

            self.edit_entrypoint(scope, env, package, &name, options)
                .await?;
        }

        Ok(())
    }

    /// Find out what has to be different about the programs of an install.
    async fn compare_capabilities(
        &self,
        install: &Install,
        touched: &Touched,
        settling: &mut Settling,
    ) -> Result<()> {
        let programs = self.capable(install, false).await?;

        let wanted = programs.iter().filter(|program| {
            let chosen = program.chosen;
            chosen.is_some_and(|chosen| !chosen.is_empty())
        });

        // The same file can be run by several names.
        let mut by_path = BTreeMap::<_, (Capabilities, Vec<&str>, bool)>::new();

        for program in wanted.clone() {
            let (all, names, agreed) = by_path
                .entry(&program.path)
                .or_insert_with(|| (Capabilities::NONE, Vec::new(), true));

            *all = all.and(program.chosen.unwrap_or_default());
            names.push(&program.name);
            *agreed &= touched.agreed.contains(&program.name);
        }

        for program in wanted.clone() {
            let Some((all, names, agreed)) = by_path.remove(&program.path) else {
                continue;
            };

            if all != program.has {
                let path = program.path.clone();
                settling.add(&format!("{}=ep", all.argument()), path.clone(), agreed);
                settling.given.push((path, all, names.join(", ")));
            }
        }

        let dir = self.live(install).await?;
        let mut before = touched.before.clone();
        before.retain(|path| !wanted.clone().any(|program| program.source == *path));

        let fs = self.fs.clone();

        let taken = run_blocking(move || {
            let mut out = Vec::new();

            for source in before {
                if let Ok(path) = fs.canonicalize(&source.to_path(&dir))
                    && !fs
                        .capabilities(&path)
                        .with_context(|| Message::Reading { path: path.clone() })?
                        .is_empty()
                {
                    out.push((path, source));
                }
            }

            Ok(out)
        })
        .await?;

        for (path, source) in taken {
            // Another link to one of those that should have them.
            if wanted.clone().any(|program| program.path == path) {
                continue;
            }

            settling.add("-r", path.clone(), !touched.agreed.is_empty());
            let name = source.file_name().unwrap_or_default().to_owned();
            settling.given.push((path, Capabilities::NONE, name));
        }

        Ok(())
    }

    /// Run `setcap` as root. Returns whether everything ended up as it should
    /// be, other than if the user does not want to.
    async fn run_setcap(&self, scope: &Scope, env: &Env, settling: Settling) -> Result<bool> {
        let Settling {
            args,
            command,
            given,
            asks,
        } = settling;

        if self.dry.is_some() {
            self.done(scope, format!("This would be run as root: {command}"));
            return Ok(true);
        }

        let names = given.iter().map(|(_, _, name)| name.as_str());
        let names = names.collect::<Vec<_>>().join(", ");

        let sudo = {
            let (fs, env) = (self.fs.clone(), env.clone());
            run_blocking(move || Ok(in_path(&*fs, &env, OsStr::new("sudo")))).await?
        };

        let agreed = match &sudo {
            Some(..) if !scope.can_ask() => false,
            Some(..) if !asks => true,
            None => false,
            Some(..) => {
                scope.note(format_args!(
                    "The capabilities of {names} are not as chosen, which this changes:\n  {command}"
                ));

                let confirm = scope.confirm("run it?", "run it yourself");
                let confirm = confirm.default_yes().ask_or_async(false).await;
                confirm.context(Message::Asking)?
            }
        };

        let Some(sudo) = sudo.filter(|_| agreed) else {
            scope.warning(format_args!(
                "the capabilities of {names} are not as chosen"
            ));
            hint!(scope, "use this to change that: {command}");
            return Ok(true);
        };

        if !asks {
            self.done(scope, format!("Running {command}"));
        }

        let (fs, scope_, runner) = (self.fs.clone(), scope.clone(), self.runner.clone());

        let (ran, given) = run_blocking(move || {
            let terminal = scope_.interactive();
            let ran = runner.run(&sudo, &args);
            drop(terminal);

            // What matters is what came out of it.
            let given = given
                .into_iter()
                .map(|(path, all, name)| {
                    let is_done = fs.capabilities(&path).is_ok_and(|has| has == all);
                    (all, name, is_done)
                })
                .collect::<Vec<_>>();

            Ok((ran, given))
        })
        .await?;

        if let Err(e) = ran {
            scope.warning(format_args!("could not run sudo: {e}"));
        }

        for (all, name, _) in given.iter().filter(|(_, _, is_done)| *is_done) {
            let text = match all.is_empty() {
                true => format!("Took away the capabilities of {name}"),
                false => format!("Gave {all} to {name}"),
            };

            self.done_with(scope, text, Vec::new());
        }

        let is_done = given.iter().all(|(_, _, is_done)| *is_done);

        if !is_done {
            scope.warning(format_args!(
                "the capabilities of {names} are not as chosen"
            ));
            hint!(scope, "use this to try again: {command}");
        }

        Ok(is_done)
    }
}

/// What to change about the files of programs.
#[derive(Default)]
struct Settling {
    /// What to run as root.
    args: Vec<OsString>,
    /// The same as something to type.
    command: String,
    /// What each file is to have after that, and what it is run by.
    given: Vec<(PathBuf, Capabilities, String)>,
    /// Whether any of it is something that the user did not just ask for.
    asks: bool,
}

impl Settling {
    fn add(&mut self, what: &str, path: PathBuf, agreed: bool) {
        if self.args.is_empty() {
            self.args.push(OsString::from("setcap"));
            self.command.push_str("sudo setcap");
        }

        let file = argument(&path.to_string_lossy());
        self.command.push_str(&format!(" {what} {file}"));

        self.args
            .extend([OsString::from(what), path.into_os_string()]);
        self.asks |= !agreed;
    }
}

fn is_native(file: &File) -> bool {
    matches!(file.format, Format::Program(Os::Linux, _))
}
