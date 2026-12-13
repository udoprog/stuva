//! Recipes, which tell what files are by what they are called.
//!
//! A recipe is a TOML file with a description. It goes by what files are called,
//! and applies to everything that is installed. Some of those names are of
//! specific programs, since nothing else tells which capabilities a program needs.
//!
//! Those in the `recipes` directory are built in. The user can add to them, change
//! them and disable them, all of which is files in a directory:
//!
//! * `<name>.toml` is a recipe of their own.
//! * `<name>.patch` is what they have changed in one that is built in, see
//!   [`patch`].
//! * `<name>.disabled` is there if it is not to be used.
//!
//! One that can't be read is left out, and has no effect on the others. What is
//! used is put together in [`Heuristics`].

mod heuristics;
pub mod patch;
#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::{Path, PathBuf};

use because::Context;
use rust_embed::RustEmbed;

use self::heuristics::Parsed;
pub use self::heuristics::{Covers, Heuristics};
use self::patch::Merged;
use crate::error::{Error, Message, Result, fail};
use crate::expose;
use crate::fs::{Filesystem, Kind, optional};
use crate::identify;

/// What comes with stuva.
#[derive(RustEmbed)]
#[folder = "recipes"]
struct Embedded;

/// What a new recipe starts out as, which is not a valid one.
pub const TEMPLATE: &str = r#"# What this is for, which is shown by `stuva recipe ls`.
description = ""

# What files are by what they are called, of which there can be several. See
# https://udoprog.github.io/stuva/#/manual/recipes for what they can be.
[[files]]
is = "internal"
match = ["my-helper", "*-worker"]
"#;

const OWN: &str = "toml";
const PATCH: &str = "patch";
const DISABLED: &str = "disabled";

/// Where a recipe comes from, and whether it is any good.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum State {
    BuiltIn,
    /// It is built in, but the user has changed something about it.
    Edited,
    /// The user has written it.
    Own,
    /// What the user has changed is no longer possible to apply to the one that
    /// is built in, which is used as it is until the user has dealt with it.
    Conflict(String),
    /// It can't be used at all, for this reason.
    Broken(String),
}

/// A recipe, whether it is used or not.
#[derive(Debug, Clone)]
pub struct Recipe {
    pub name: String,
    pub state: State,
    pub disabled: bool,
    /// What it is for, if that is known.
    pub description: Option<String>,
    /// What is in it, which is what is used unless it is broken.
    pub text: String,
    /// What the user has to start out from to change it, if that is something
    /// else.
    conflicted: Option<String>,
    /// The one that is built in by the same name.
    pub built_in: Option<String>,
    /// The file that the user has for it.
    pub file: Option<PathBuf>,
    parsed: Option<Parsed>,
}

impl Recipe {
    /// What to start out from to change it.
    pub fn editable(&self) -> &str {
        self.conflicted.as_deref().unwrap_or(&self.text)
    }

    /// Whether it makes any difference.
    pub fn is_used(&self) -> bool {
        !self.disabled && self.parsed.is_some()
    }

    /// Why it can't be used the way that the user wants to.
    pub fn problem(&self) -> Option<&str> {
        match &self.state {
            State::Conflict(reason) | State::Broken(reason) => Some(reason),
            State::BuiltIn | State::Edited | State::Own => None,
        }
    }

    /// Describe the state in a single word.
    pub fn summary(&self) -> &'static str {
        match &self.state {
            _ if self.disabled => "disabled",
            State::BuiltIn => "built-in",
            State::Edited => "edited",
            State::Own => "own",
            State::Conflict(..) => "conflict",
            State::Broken(..) => "broken",
        }
    }

    /// Set what is in it, where `state` is what it is if there is nothing wrong
    /// with that.
    fn with(mut self, text: String, state: State) -> Self {
        match Parsed::parse(&text) {
            Ok(parsed) => {
                self.description = Some(parsed.description.clone());
                self.parsed = Some(parsed);
                self.state = state;
            }
            Err(e) => self.state = State::Broken(describe(e)),
        }

        self.text = text;
        self
    }

    /// Fall back to the one that is built in, until the user has dealt with what
    /// is in `conflicted`.
    fn in_conflict(self, built_in: String, conflicted: String, reason: String) -> Self {
        let mut out = self.with(built_in, State::Conflict(reason));
        out.conflicted = Some(conflicted);
        out
    }
}

/// Every recipe there is, by name.
#[derive(Debug, Default)]
pub struct Recipes {
    all: BTreeMap<String, Recipe>,
}

impl Recipes {
    /// Load the recipes that are built in, and what the user has in `dir`.
    pub fn load(fs: &dyn Filesystem, dir: &Path) -> Result<Self> {
        Self::load_with(&built_in(), fs, dir)
    }

    fn load_with(
        built_in: &BTreeMap<String, String>,
        fs: &dyn Filesystem,
        dir: &Path,
    ) -> Result<Self> {
        let entries = optional(fs.read_dir(dir))
            .with_context(|| Message::Reading {
                path: dir.to_owned(),
            })?
            .unwrap_or_default();

        let mut names = built_in.keys().cloned().collect::<BTreeSet<_>>();
        let mut files = BTreeSet::new();

        for entry in entries {
            let file = entry.path.file_name().and_then(|name| name.to_str());

            // Editors keep hidden files next to those that are being edited.
            let Some((name, extension)) = file
                .filter(|file| !file.starts_with('.') && entry.kind != Kind::Dir)
                .and_then(|file| file.rsplit_once('.'))
            else {
                continue;
            };

            // There is nothing to disable if this is all there is.
            if [OWN, PATCH].contains(&extension) {
                names.insert(name.to_owned());
            }

            files.insert((name.to_owned(), extension.to_owned()));
        }

        let all = names.into_iter().map(|name| {
            let has = |extension: &str| files.contains(&(name.clone(), extension.to_owned()));
            let built_in = built_in.get(&name).cloned();

            let recipe = Recipe {
                state: State::BuiltIn,
                disabled: has(DISABLED),
                description: None,
                text: String::new(),
                conflicted: None,
                built_in: built_in.clone(),
                file: None,
                parsed: None,
                name: name.clone(),
            };

            let recipe = if has(OWN) {
                load_own(recipe, fs, dir)
            } else if has(PATCH) {
                load_patched(recipe, fs, dir)
            } else {
                recipe.with(built_in.unwrap_or_default(), State::BuiltIn)
            };

            (name, recipe)
        });

        Ok(Self { all: all.collect() })
    }

    pub fn iter(&self) -> impl Iterator<Item = &Recipe> {
        self.all.values()
    }

    pub fn find(&self, name: &str) -> Option<&Recipe> {
        self.all.get(name)
    }

    pub fn get(&self, name: &str) -> Result<&Recipe> {
        self.find(name).with_context(|| Message::NoRecipe {
            name: name.to_owned(),
        })
    }

    /// Put together everything that is used. What the user has written comes
    /// first.
    pub fn heuristics(&self) -> Heuristics {
        let used = self.iter().filter(|recipe| !recipe.disabled);
        let (own, rest): (Vec<_>, Vec<_>) = used.partition(|recipe| recipe.state == State::Own);
        Heuristics::new(
            own.into_iter()
                .chain(rest)
                .filter_map(|r| r.parsed.as_ref()),
        )
    }
}

fn load_own(recipe: Recipe, fs: &dyn Filesystem, dir: &Path) -> Recipe {
    let path = path(dir, &recipe.name, OWN);

    let text = check_name(&recipe.name).and_then(|()| read(fs, &path));

    let mut out = match text {
        Err(e) => broken(recipe, e),
        Ok(text) => recipe.with(text, State::Own),
    };

    out.file = Some(path);
    out
}

fn load_patched(recipe: Recipe, fs: &dyn Filesystem, dir: &Path) -> Recipe {
    let path = path(dir, &recipe.name, PATCH);

    let sides = read(fs, &path).and_then(|text| patch::sides(&text));

    let mut out = match (recipe.built_in.clone(), sides) {
        (None, Err(e)) => broken(recipe, e),
        (None, Ok((_, edited))) => {
            let mut recipe = recipe;
            recipe.state = State::Broken(String::from(
                "what it changes is no longer built in, so it has to be edited to become your own",
            ));
            recipe.text = edited;
            recipe
        }
        (Some(built_in), Err(e)) => recipe.in_conflict(built_in.clone(), built_in, describe(e)),
        (Some(built_in), Ok((base, edited))) => {
            let is_current = base == built_in;

            match patch::merge(&base, &edited, &built_in) {
                Merged::Conflict(text) => recipe.in_conflict(
                    built_in,
                    text,
                    String::from(
                        "what you have changed is in conflict with what has changed in the one that is built in, which is used instead",
                    ),
                ),
                Merged::Clean(text) => match Parsed::parse(&text) {
                    // It is only the user who can be at fault for this one.
                    Err(e) if !is_current => {
                        let reason = format!(
                            "what you have changed does not work along with what has changed in the one that is built in, which is used instead: {}",
                            describe(e)
                        );
                        recipe.in_conflict(built_in, text, reason)
                    }
                    _ if text == built_in => recipe.with(text, State::BuiltIn),
                    _ => recipe.with(text, State::Edited),
                },
            }
        }
    };

    out.file = Some(path);
    out
}

fn broken(mut recipe: Recipe, e: Error) -> Recipe {
    recipe.state = State::Broken(describe(e));
    recipe
}

fn describe(e: Error) -> String {
    let e = anyhow::Error::from(e);
    format!("{e:#}").trim_end().to_owned()
}

/// What is built in, by name.
fn built_in() -> BTreeMap<String, String> {
    let files = Embedded::iter().filter_map(|file| {
        let name = file.strip_suffix(".toml")?.to_owned();
        let data = Embedded::get(&file)?.data.into_owned();
        Some((name, String::from_utf8(data).ok()?))
    });

    files.collect()
}

fn path(dir: &Path, name: &str, extension: &str) -> PathBuf {
    dir.join(format!("{name}.{extension}"))
}

/// Make sure that something can be the name of a recipe.
pub fn check_name(name: &str) -> Result<()> {
    if identify::clean(name).as_deref() != Some(name) {
        fail!(Message::BadRecipeName);
    }

    Ok(())
}

/// Write what the user wants to have in a recipe, which does not have to be
/// valid.
pub fn save(
    fs: &dyn Filesystem,
    dir: &Path,
    recipe: Option<&Recipe>,
    name: &str,
    text: &str,
) -> Result<()> {
    let text = normalize(text);
    let is_own = recipe.is_some_and(|r| r.file.as_ref() == Some(&path(dir, name, OWN)));

    let (extension, data) = match recipe.and_then(|recipe| recipe.built_in.as_ref()) {
        Some(built_in) if !is_own => {
            if *built_in == text {
                return remove_file(fs, &path(dir, name, PATCH));
            }

            (PATCH, patch::create(name, built_in, &text))
        }
        _ => (OWN, text),
    };

    write(fs, &path(dir, name, extension), &data)?;

    // What this was for is gone, see `load_patched`.
    if extension == OWN {
        remove_file(fs, &path(dir, name, PATCH))?;
    }

    Ok(())
}

/// Remove everything that the user has for a recipe. One that is built in can
/// still be disabled.
pub fn remove(fs: &dyn Filesystem, dir: &Path, recipe: &Recipe) -> Result<()> {
    for extension in [OWN, PATCH] {
        remove_file(fs, &path(dir, &recipe.name, extension))?;
    }

    if recipe.built_in.is_none() {
        enable(fs, dir, &recipe.name)?;
    }

    Ok(())
}

pub fn disable(fs: &dyn Filesystem, dir: &Path, name: &str) -> Result<()> {
    write(fs, &path(dir, name, DISABLED), "")
}

pub fn enable(fs: &dyn Filesystem, dir: &Path, name: &str) -> Result<()> {
    remove_file(fs, &path(dir, name, DISABLED))
}

/// Have lines end the way that they do in what is built in, including the last
/// one.
fn normalize(text: &str) -> String {
    let mut text = text.replace("\r\n", "\n").replace('\r', "\n");

    if !text.is_empty() && !text.ends_with('\n') {
        text.push('\n');
    }

    text
}

fn read(fs: &dyn Filesystem, path: &Path) -> Result<String> {
    fs.read_to_string(path).with_context(|| Message::Reading {
        path: path.to_owned(),
    })
}

fn write(fs: &dyn Filesystem, path: &Path, text: &str) -> Result<()> {
    expose::write(fs, path, text.as_bytes()).with_context(|| Message::Writing {
        path: path.to_owned(),
    })
}

fn remove_file(fs: &dyn Filesystem, path: &Path) -> Result<()> {
    match fs.remove_file(path) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => {
            Err(e).with_context(|| Message::Removing {
                path: path.to_owned(),
            })
        }
        _ => Ok(()),
    }
}
