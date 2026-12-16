//! Choosing what to do with what is added or changed in a package.

use std::collections::{BTreeMap, BTreeSet};

use because::Context as _;
use fanfare::Scope;

use super::editor::{discard, edit};
use super::{App, SHOWN};

use crate::blocking::run_blocking;
use crate::db::{FileRow, Install};
use crate::error::{Message, Result, fail};
use crate::expose::argument;
use crate::kept::asking;
use crate::kept::listing;
use crate::kept::{self, Decision, Difference, Matcher, Rules};
use crate::system::Env;
use crate::tell;
use crate::unpack::Change;

/// What is different in any version of a package.
struct Found {
    name: String,
    rules: Rules,
    /// What came with any of them.
    files: Vec<FileRow>,
    /// What is different by path, and the versions that it is in.
    differences: BTreeMap<String, (Difference, BTreeSet<String>)>,
    /// Whether there is more than one version.
    several: bool,
    /// Whether only what is extra matters.
    only_extra: bool,
}

impl Found {
    /// Leave out everything that is not extra.
    fn only_extra(mut self) -> Self {
        let is_extra = |difference: &Difference| difference.change == Change::Added;
        self.differences.retain(|_, (d, _)| is_extra(d));
        self.only_extra = true;
        self
    }

    fn undecided(&self, change: Change) -> impl Iterator<Item = &str> {
        let all = self.differences.values().map(|(difference, _)| difference);

        all.filter(move |d| d.decision.is_none() && d.change == change)
            .map(|d| d.path.as_str())
    }

    /// Everything that there is to decide about in an editor, with what is
    /// undecided first.
    fn edit_rows(&self) -> Vec<listing::Row> {
        let mut out = Vec::new();

        for group in kept::group_added(self.undecided(Change::Added), &self.files) {
            let mut path = group.path().to_owned();
            let is_dir = group.files().is_some();

            if is_dir {
                let matcher = Matcher::new(&path);
                let files = self
                    .undecided(Change::Added)
                    .filter(|file| matcher.closeness(file).is_some())
                    .map(str::to_owned)
                    .collect::<Vec<_>>();

                path.push('/');
                out.push(listing::Row {
                    path,
                    decision: None,
                });

                out.extend(files.into_iter().map(|path| listing::Row {
                    path,
                    decision: None,
                }));
            } else {
                out.push(listing::Row {
                    path,
                    decision: None,
                });
            }
        }

        for change in [Change::Modified, Change::Missing] {
            out.extend(self.undecided(change).map(|path| listing::Row {
                path: path.to_owned(),
                decision: None,
            }));
        }

        for (decision, rules) in [
            (Decision::Keep, &self.rules.keep),
            (Decision::Ignore, &self.rules.ignore),
        ] {
            for rule in rules.iter().collect::<BTreeSet<_>>() {
                if self.only_extra {
                    let matcher = Matcher::new(rule);
                    let any = self
                        .differences
                        .values()
                        .map(|(difference, _)| difference)
                        .filter(|d| d.decision == Some(decision))
                        .any(|d| matcher.closeness(&d.path).is_some());

                    // It is about something else, if it is about anything at all.
                    if !any {
                        continue;
                    }
                }

                out.push(listing::Row {
                    path: rule.clone(),
                    decision: Some(decision),
                });
            }
        }

        out
    }

    /// What is undecided, grouped by extra directories to ask about one at a
    /// time.
    fn ask_rows(&self) -> Vec<asking::Row> {
        let mut out = Vec::new();

        for group in kept::group_added(self.undecided(Change::Added), &self.files) {
            let mut path = group.path().to_owned();
            let matcher = Matcher::new(&path);
            let is_dir = group.files().is_some();

            let files = self
                .undecided(Change::Added)
                .filter(|file| match is_dir {
                    true => matcher.closeness(file).is_some(),
                    false => *file == path,
                })
                .collect::<Vec<_>>();

            let note = self.note(&files);

            if is_dir {
                path.push('/');
            }

            out.push(asking::Row {
                path,
                note,
                files: if is_dir { owned(&files) } else { Vec::new() },
            });
        }

        for change in [Change::Modified, Change::Missing] {
            out.extend(self.undecided(change).map(|path| asking::Row {
                path: path.to_owned(),
                note: self.note(&[path]),
                files: Vec::new(),
            }));
        }

        out
    }

    /// Tell what there is to know about some files.
    fn note(&self, paths: &[&str]) -> String {
        let found = paths.iter().filter_map(|path| self.differences.get(*path));
        let mut counts = [
            (Change::Added, 0),
            (Change::Modified, 0),
            (Change::Missing, 0),
        ];
        let mut versions = BTreeSet::new();

        for (difference, of) in found {
            versions.extend(of.iter().map(String::as_str));

            for (change, count) in &mut counts {
                *count += usize::from(*change == difference.change);
            }
        }

        let counts = counts.iter().filter(|(_, count)| *count > 0);

        let mut note = counts
            .map(|(change, count)| {
                let what = match change {
                    Change::Added => "extra",
                    change => change.as_str(),
                };

                match count {
                    1 => what.to_owned(),
                    count => format!("{count} {what}"),
                }
            })
            .collect::<Vec<_>>()
            .join(", ");

        if note.is_empty() {
            return String::from("nothing there right now");
        }

        if self.several {
            let versions = versions.into_iter().collect::<Vec<_>>().join(", ");
            note.push_str(&format!(" in {versions}"));
        }

        note
    }
}

fn owned(files: &[&str]) -> Vec<String> {
    files.iter().map(|&file| file.to_owned()).collect()
}

impl App {
    /// Look at what is different in every version of a package.
    async fn found(&self, scope: &Scope, spec: &str) -> Result<Found> {
        let installs = self.package(spec).await?;

        let Some(name) = installs.first().map(|i| i.name.clone()) else {
            fail!(Message::NotInstalled {
                spec: spec.to_owned()
            });
        };

        let rules = self.db.rules(&name).await?;
        scope
            .step(format_args!("checking {name}"))
            .run_async(|scope| async move {
                let scope = &scope;
                let mut out = Found {
                    name,
                    rules: rules.clone(),
                    files: Vec::new(),
                    differences: BTreeMap::new(),
                    several: installs.len() > 1,
                    only_extra: false,
                };

                for install in &installs {
                    let Install { name, version, .. } = install;
                    tell::phase(scope, format_args!("checking {name} {version}"));

                    let (files, differences) = self
                        .differences(install, rules.clone(), false, None)
                        .await?;

                    out.files.extend(files);

                    for difference in differences {
                        let path = difference.path.clone();
                        let new = || (difference.clone(), BTreeSet::new());
                        let (known, versions) = out.differences.entry(path).or_insert_with(new);

                        // It only is extra if none of them came with it, and it is only
                        // missing if it is so in all of them.
                        let rank = |change| match change {
                            Change::Missing => 0,
                            Change::Added => 1,
                            Change::Modified => 2,
                        };

                        if rank(difference.change) > rank(known.change) {
                            known.change = difference.change;
                        }

                        versions.insert(version.clone());
                    }
                }

                Ok(out)
            })
            .await
    }

    /// The paths of everything that is not from the archive of a package, and
    /// that nothing has been decided about.
    pub async fn extra(&self, scope: &Scope, spec: &str) -> Result<Vec<String>> {
        let found = self.found(scope, spec).await?;
        let groups = kept::group_added(found.undecided(Change::Added), &found.files);
        let paths = groups.iter().map(|group| group.path().to_owned());
        Ok(paths.collect())
    }

    /// Fail because there is nothing that tells which files to decide about,
    /// with which ones they could be.
    pub async fn which_files(&self, scope: &Scope, spec: &str, verb: &str) -> Result<()> {
        let found = self.found(scope, spec).await?;
        let name = &found.name;
        let added = kept::group_added(found.undecided(Change::Added), &found.files);

        let mut lines = added
            .iter()
            .map(|group| match group.files() {
                Some(files) => format!("\n  {}/ ({files} extra)", group.path()),
                None => format!("\n  {} (extra)", group.path()),
            })
            .collect::<Vec<_>>();

        lines.extend(
            found
                .undecided(Change::Modified)
                .map(|path| format!("\n  {path} (modified)")),
        );

        let shown = lines.iter().take(SHOWN).cloned().collect::<String>();

        let more = match lines.len().checked_sub(SHOWN) {
            Some(more @ 1..) => format!("\n  and {more} more"),
            _ => String::new(),
        };

        let undecided = match lines.is_empty() {
            true => String::from("\nnothing in it is undecided"),
            false => format!("\nthese are undecided:{shown}{more}"),
        };

        fail!(Message::WhichFiles {
            verb: verb.to_owned(),
            name: name.clone(),
            undecided
        });
    }

    async fn found_if(&self, scope: &Scope, spec: &str, only_extra: bool) -> Result<Found> {
        let found = self.found(scope, spec).await?;
        Ok(if only_extra {
            found.only_extra()
        } else {
            found
        })
    }

    /// Ask the user about each thing that is added or changed in a package which
    /// nothing has been decided about, or only about what is extra. Returns what
    /// was decided.
    pub async fn ask_files(
        &self,
        scope: &Scope,
        spec: &str,
        only_extra: bool,
    ) -> Result<(String, Vec<(String, Option<Decision>)>)> {
        let found = self.found_if(scope, spec, only_extra).await?;
        let rows = found.ask_rows();
        let name = found.name;

        if rows.is_empty() {
            let what = if only_extra {
                "nothing extra"
            } else {
                "nothing"
            };
            self.done(
                scope,
                format!("There is {what} in {name} that is undecided"),
            );
            return Ok((name, Vec::new()));
        }

        if !scope.can_ask() {
            fail!(Message::NoOneToAsk { name });
        }

        let instead = format!(
            "use `stuva files keep|ignore {} <path>` instead",
            argument(&name)
        );
        let scope_ = scope.clone();

        let decided = run_blocking(move || {
            let tell = &mut |text: String| scope_.note(text);
            let ask = &mut |question: &str| {
                let input = scope_.input(question, &instead).default("");
                input.ask_or("q").context(Message::Asking)
            };

            asking::ask(rows, tell, ask)
        })
        .await?;

        if decided.is_empty() {
            self.done(scope, format!("Nothing was changed in {name}"));
        }

        Ok((name, decided))
    }

    /// Have the user decide about what is added or changed in a package in their
    /// editor, or only about what is extra. Returns what is decided differently.
    pub async fn edit_files(
        &self,
        scope: &Scope,
        env: &Env,
        spec: &str,
        only_extra: bool,
    ) -> Result<(String, Vec<(String, Option<Decision>)>)> {
        let found = self.found_if(scope, spec, only_extra).await?;
        let name = found.name.clone();

        if !scope.can_ask() {
            fail!(Message::NoOneToEdit { name });
        }

        let mut text = listing::write(&name, &found.edit_rows(), only_extra);

        let decided = loop {
            let (env, file, before) = (env.clone(), format!("{name}.conf"), text);
            let editor = self.editor.clone();
            let scope_ = scope.clone();
            let (edited, dir) =
                run_blocking(move || edit(&scope_, &*editor, &env, &file, &before)).await?;

            match listing::parse(&name, &edited) {
                Ok(decided) => {
                    discard(&*self.editor, Some(dir));
                    break decided;
                }
                Err(e) => {
                    tell::error(scope, &e);

                    let confirm = scope.confirm(
                        "go back to editing it?",
                        format_args!("use `stuva files edit {}` to try again", argument(&name)),
                    );

                    if !confirm.ask_or_async(false).await.context(Message::Asking)? {
                        fail!(Message::StillIn { dir });
                    }

                    discard(&*self.editor, Some(dir));
                    text = edited;
                }
            }
        };

        let current = |path: &String| {
            if found.rules.keep.contains(path) {
                Some(Decision::Keep)
            } else if found.rules.ignore.contains(path) {
                Some(Decision::Ignore)
            } else {
                None
            }
        };

        let mut decided = decided.into_iter().collect::<Vec<_>>();
        decided.retain(|(path, decision)| current(path) != *decision);

        if decided.is_empty() {
            self.done(scope, format!("Nothing was changed in {name}"));
        }

        Ok((name, decided))
    }
}

/// What to tell that was decided.
pub(super) fn describe(name: &str, decided: &[(String, Option<Decision>)]) -> String {
    let mut parts = Vec::new();

    for (decision, first, then) in [
        (Some(Decision::Keep), "Keeping", "keeping"),
        (Some(Decision::Ignore), "Ignoring", "ignoring"),
        (None, "Forgot about", "forgot about"),
    ] {
        let paths = decided.iter().filter(|(_, d)| *d == decision);
        let paths = paths.map(|(path, _)| path.as_str()).collect::<Vec<_>>();

        if !paths.is_empty() {
            let verb = if parts.is_empty() { first } else { then };
            parts.push(format!("{verb} {}", paths.join(", ")));
        }
    }

    format!("{} in {name}", parts.join("; "))
}
