//! What a command changes, worked out before any of it is.
//!
//! This is only about what is different, and is apart from how that is shown,
//! which is in [`describe`].

mod describe;
#[cfg(test)]
mod tests;

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use terrarium::Filesystem;

use crate::assets::Asset;
use crate::classify::chosen::Classification;
use crate::db::Policy;
use crate::dirs::Dirs;
use crate::entry::{Choices, Entrypoints, Kind};
use crate::expose::{self, Content, Occupant, Ready, desktop_commands};
use crate::kept::{Decision, Rules};
use crate::strategy::{Link, LinkKind};
use crate::wine::Runner;

/// What is used for something that has not been chosen.
const DEFAULT: &str = "default";
/// Something that there isn't.
const NONE: &str = "none";

/// Everything that is different because of a command.
#[derive(Debug, Default)]
pub struct Edits {
    pub settings: Vec<Setting>,
    pub files: Vec<FileEdit>,
    /// What else there no longer is.
    pub removed: Vec<Removed>,
}

/// Something that is removed, which is not told about any further than that.
#[derive(Debug, PartialEq, Eq)]
pub enum Removed {
    File(PathBuf),
    Icon(PathBuf),
    Directory(PathBuf),
}

/// Something that has been decided, which used to be something else.
#[derive(Debug, PartialEq, Eq)]
pub struct Setting {
    pub what: String,
    pub before: String,
    pub after: String,
}

/// A file or link outside of the packages which is not going to be the same. At
/// least one of `before` and `after` is set.
#[derive(Debug)]
pub struct FileEdit {
    pub path: PathBuf,
    pub kind: LinkKind,
    pub before: Option<Content>,
    pub after: Option<Content>,
}

/// What has been decided about a package, and what it exposes because of that.
pub struct State<'a> {
    /// The version in use, if it is of any interest.
    pub version: Option<&'a str>,
    pub policy: &'a Policy,
    pub entrypoints: &'a Entrypoints,
    /// What there is without any entrypoints of the user.
    pub planned: &'a [Link],
    pub ready: &'a [Ready],
}

/// An entrypoint as far as it has been decided on.
struct Entry<'a> {
    name: &'a str,
    /// What it runs, if that is known.
    runs: Option<&'a str>,
    /// Whether the user has chosen that.
    chosen: bool,
    choices: Choices,
}

impl State<'_> {
    fn explicit(&self, name: &str) -> Option<Entry<'_>> {
        let entry = self.entrypoints.explicit.iter().find(|e| e.name == name)?;

        Some(Entry {
            name: &entry.name,
            runs: Some(entry.path.as_str()),
            chosen: true,
            choices: entry.choices.clone(),
        })
    }

    /// What has become of an automatic entrypoint.
    fn automatic(&self, name: &str) -> Option<Entry<'_>> {
        if self.entrypoints.removed.contains(name) {
            return None;
        }

        let modified = self
            .entrypoints
            .modified
            .iter()
            .find(|e| e.automatic == name);

        let planned = self
            .planned
            .iter()
            .find(|link| Kind::of(link.kind).is_some() && link.program() == Some(name));

        let path = modified.and_then(|entry| entry.path.as_ref());

        let name = match (modified, planned) {
            (Some(entry), _) => entry.name(),
            (None, Some(link)) => link.program()?,
            (None, None) => return None,
        };

        Some(Entry {
            name,
            runs: path
                .or(planned.map(|link| &link.source))
                .map(|path| path.as_str()),
            chosen: path.is_some(),
            choices: modified
                .map(|entry| entry.choices.clone())
                .unwrap_or_default(),
        })
    }

    /// Whether anything in the menu is for `name`, or for anything at all.
    fn in_menu(&self, name: Option<&str>) -> bool {
        self.ready
            .iter()
            .filter(|ready| matches!(ready.link.kind, LinkKind::Desktop | LinkKind::Launcher))
            .any(|ready| match (name, &ready.content) {
                (Some(name), Content::File { data, .. }) => {
                    let commands = desktop_commands(ready.link.dest.as_str(), data);
                    commands.first().is_some_and(|command| command == name)
                }
                (Some(..), Content::Symlink(..)) => false,
                (None, _) => true,
            })
    }
}

/// Collects settings, leaving out those which are the same.
#[derive(Default)]
struct Settings {
    out: Vec<Setting>,
}

impl Settings {
    fn put(&mut self, what: impl Into<String>, before: &str, after: &str) {
        if before != after {
            self.out.push(Setting {
                what: what.into(),
                before: before.to_owned(),
                after: after.to_owned(),
            });
        }
    }

    /// Something which is up to stuva unless it is chosen.
    fn choice(&mut self, what: impl Into<String>, before: Option<&str>, after: Option<&str>) {
        self.put(what, before.unwrap_or(DEFAULT), after.unwrap_or(DEFAULT));
    }

    /// Whether something is in the menu, as what was chosen along with how it
    /// is if nothing was.
    fn menu(
        &mut self,
        what: impl Into<String>,
        before: (Option<bool>, bool),
        after: (Option<bool>, bool),
    ) {
        if before.0 == after.0 {
            return;
        }

        let text = |(chosen, is): (Option<bool>, bool)| yes(chosen.unwrap_or(is));
        let (from, to) = (text(before), text(after));

        // It is as it was, but stays like that from now on or no longer does.
        let chosen = |(chosen, _): (Option<bool>, bool), text: &str| match chosen {
            Some(..) if from == to => format!("{text}, as chosen"),
            _ => text.to_owned(),
        };

        self.put(what, &chosen(before, from), &chosen(after, to));
    }
}

fn yes(is: bool) -> &'static str {
    if is { "yes" } else { "no" }
}

/// Determine which settings are different. An explicit entrypoint can have been
/// renamed from one name to another.
pub fn settings(
    before: &State<'_>,
    after: &State<'_>,
    renamed: Option<&(String, String)>,
) -> Vec<Setting> {
    let mut out = Settings::default();

    if let (Some(before), Some(after)) = (before.version, after.version) {
        out.put("version", before, after);
    }

    policies(&mut out, before, after);
    classes(&mut out, before, after);

    let explicit = |state: &State<'_>| {
        let entries = state.entrypoints.explicit.iter();
        entries.map(|e| e.name.clone()).collect::<BTreeSet<_>>()
    };

    let new_name = |name: &str| match renamed {
        Some((from, to)) if from == name => to.clone(),
        _ => name.to_owned(),
    };

    let mut added = explicit(after);

    for name in explicit(before) {
        let to = new_name(&name);
        added.remove(&to);
        let entries = (before.explicit(&name), after.explicit(&to));
        entry(&mut out, before, after, entries);
    }

    for name in added {
        entry(&mut out, before, after, (None, after.explicit(&name)));
    }

    // Others are up to what is in each version.
    let automatic = [before, after]
        .iter()
        .flat_map(|state| {
            let modified = state.entrypoints.modified.iter().map(|e| &e.automatic);
            modified.chain(&state.entrypoints.removed)
        })
        .collect::<BTreeSet<_>>();

    for name in automatic {
        let entries = (before.automatic(name), after.automatic(name));
        entry(&mut out, before, after, entries);
    }

    out.out
}

fn policies(out: &mut Settings, before: &State<'_>, after: &State<'_>) {
    let (old, new) = (before.policy, after.policy);

    let platforms = [old, new].map(|policy| policy.platform.map(|p| p.to_string()));
    let [from, to] = platforms.each_ref().map(Option::as_deref);
    out.choice("platform", from, to);

    out.menu(
        "desktop",
        (old.desktop, before.in_menu(None)),
        (new.desktop, after.in_menu(None)),
    );

    out.put("stow", yes(old.stow), yes(new.stow));
    out.put("current", old.current.as_str(), new.current.as_str());
}

fn classes(out: &mut Settings, before: &State<'_>, after: &State<'_>) {
    let [old, new] = [before, after].map(|state| &state.entrypoints.classified);

    let paths = old.iter().chain(new.iter()).map(|c| c.path.as_str());

    for path in paths.collect::<BTreeSet<_>>() {
        let [from, to] = [old, new].map(|all| all.get(path).map(Classification::describe));
        let what = format!("class of {path}");
        out.choice(what, from.as_deref(), to.as_deref());
    }
}

/// Compare an entrypoint, which there might not be one of before or after.
fn entry(
    out: &mut Settings,
    before: &State<'_>,
    after: &State<'_>,
    entries: (Option<Entry<'_>>, Option<Entry<'_>>),
) {
    const UNKNOWN: &str = "not known";

    let (old, new) = match entries {
        (Some(old), Some(new)) => {
            out.put(format!("name of {}", old.name), old.name, new.name);

            if old.chosen || new.chosen {
                out.put(
                    format!("path of {}", new.name),
                    old.runs.unwrap_or(UNKNOWN),
                    new.runs.unwrap_or(UNKNOWN),
                );
            }

            (old, new)
        }
        (None, Some(new)) => {
            let what = format!("entrypoint {}", new.name);
            out.put(what, NONE, new.runs.unwrap_or(UNKNOWN));

            let old = Entry {
                choices: Choices::default(),
                ..new
            };

            (old, new)
        }
        // What was chosen about it is gone with it.
        (Some(old), None) => {
            let what = format!("entrypoint {}", old.name);
            out.put(what, old.runs.unwrap_or(UNKNOWN), NONE);
            return;
        }
        (None, None) => return,
    };

    let of = |what: &str| format!("{what} of {}", new.name);
    let (from, to) = (&old.choices, &new.choices);

    out.choice(
        of("kind"),
        from.kind.map(Kind::as_str),
        to.kind.map(Kind::as_str),
    );

    out.menu(
        of("desktop"),
        (from.desktop, before.in_menu(Some(old.name))),
        (to.desktop, after.in_menu(Some(new.name))),
    );

    out.choice(of("title"), from.title.as_deref(), to.title.as_deref());

    out.choice(
        of("description"),
        from.description.as_deref(),
        to.description.as_deref(),
    );

    let icons = [from, to].map(|choices| choices.icon.as_ref().map(Asset::to_string));
    let [old_icon, new_icon] = icons.each_ref().map(Option::as_deref);
    out.choice(of("icon"), old_icon, new_icon);

    let [old_wine, new_wine] = [from, to].map(|choices| choices.wine.as_ref().map(Runner::as_str));
    out.choice(of("wine"), old_wine, new_wine);
    out.choice(of("prefix"), from.prefix.as_deref(), to.prefix.as_deref());

    let given = [from, to].map(|choices| choices.capabilities.map(|all| all.to_string()));
    let [old_given, new_given] = given.each_ref().map(Option::as_deref);
    out.choice(of("capabilities"), old_given, new_given);

    let env_keys = from
        .env
        .keys()
        .chain(to.env.keys())
        .collect::<BTreeSet<_>>();

    for key in env_keys {
        fn format_env(value: Option<&String>) -> &str {
            match value.map(String::as_str) {
                Some("") => "\"\"",
                Some(text) => text,
                None => NONE,
            }
        }

        let old_val = format_env(from.env.get(key));
        let new_val = format_env(to.env.get(key));

        if from.env.get(key) != to.env.get(key) {
            out.put(format!("env {key} of {}", new.name), old_val, new_val);
        }
    }
}

/// Determine what is different about what has been decided about `paths`.
pub fn decisions(paths: &[String], before: &Rules, after: &Rules) -> Vec<Setting> {
    let text = |rules: &Rules, path: &str| {
        let decision = rules.decide(path);
        decision.map_or("undecided", Decision::as_str)
    };

    let mut out = Settings::default();

    for path in paths.iter().collect::<BTreeSet<_>>() {
        out.put(path.as_str(), text(before, path), text(after, path));
    }

    out.out
}

/// Determine which files are different once `after` is exposed by the package
/// `name` instead of `before`.
///
/// This is only to tell about it, so what can't be read is as if it was not
/// there. If that is a problem, it is one for what makes the changes.
pub fn files(
    fs: &dyn Filesystem,
    dirs: &Dirs,
    name: &str,
    before: &[Ready],
    after: &[Ready],
) -> Vec<FileEdit> {
    let find = |list: &[Ready], path: &Path| {
        let ready = list.iter().find(|ready| ready.path == path);
        ready.map(|ready| ready.content.clone())
    };

    let mut out = Vec::new();

    for ready in after {
        // Something else can be there, which is replaced if that is forced.
        let old = find(before, &ready.path)
            .or_else(|| Content::read(fs, &ready.path).unwrap_or_default());

        if old.as_ref() != Some(&ready.content) {
            out.push(FileEdit {
                path: ready.path.clone(),
                kind: ready.link.kind,
                before: old,
                after: Some(ready.content.clone()),
            });
        }
    }

    for ready in before {
        // What has been replaced by something else is left alone.
        let is_removed = !after.iter().any(|other| other.path == ready.path)
            && matches!(
                expose::occupant(fs, dirs, name, &ready.path),
                Ok(Occupant::Ours)
            );

        if is_removed {
            out.push(FileEdit {
                path: ready.path.clone(),
                kind: ready.link.kind,
                before: Some(ready.content.clone()),
                after: None,
            });
        }
    }

    out.sort_by(|a, b| a.path.cmp(&b.path));
    out
}
