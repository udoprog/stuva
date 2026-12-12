//! Recipes, which know about kinds of projects that can't be worked out from
//! their files alone.
//!
//! A recipe is a TOML file. It never names a project, but is found by what the
//! files of a release or those in an archive are called. Those in [`BUNDLED`]
//! are a part of stuva, and the user can add to them or replace them.

use std::collections::BTreeMap;
use std::path::Path;

use anyhow::{Context, Result, anyhow, bail};
use glob::{MatchOptions, Pattern};
use relative_path::{RelativePath, RelativePathBuf};
use serde::Deserialize;

use crate::archive::Archive;
use crate::fs::{Filesystem, Kind, optional};
use crate::github::{Asset, Release};
use crate::identify;
use crate::platform::{Host, Platform};
use crate::tree::{NodeKind, Tree, confine};

/// What is in the `recipes` directory, by name.
const BUNDLED: &[(&str, &str)] = &[
    (
        "windows-launcher",
        include_str!("../recipes/windows-launcher.toml"),
    ),
    ("wine-scripts", include_str!("../recipes/wine-scripts.toml")),
];

/// What to use to not use any recipe, so there can't be one by that name.
const NONE: &str = "none";

/// Stands for the name of the package.
const NAME: &str = "{name}";

const OPTIONS: MatchOptions = MatchOptions {
    case_sensitive: true,
    require_literal_separator: true,
    require_literal_leading_dot: false,
};

/// What has been decided about which recipe to use.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Choice {
    /// Not to use any.
    None,
    Named(String),
}

impl Choice {
    /// How this is written, which is the inverse of [`Choice::from`].
    pub fn as_str(&self) -> &str {
        match self {
            Self::None => NONE,
            Self::Named(name) => name,
        }
    }
}

impl From<&str> for Choice {
    fn from(text: &str) -> Self {
        match text {
            NONE => Self::None,
            name => Self::Named(name.to_owned()),
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    description: String,
    #[serde(default)]
    notes: String,
    platform: Option<String>,
    #[serde(default)]
    wine_prefix: bool,
    #[serde(default)]
    keep: Vec<String>,
    release: Option<ReleaseFile>,
    archive: Option<ArchiveFile>,
    #[serde(default)]
    programs: BTreeMap<String, String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReleaseFile {
    detect: Vec<String>,
    asset: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ArchiveFile {
    detect: Vec<String>,
}

/// How to install a kind of project.
#[derive(Debug)]
pub struct Recipe {
    pub name: String,
    pub description: String,
    notes: String,
    /// The platform that what it exposes runs on, if it does not run on any.
    platform: Option<Platform>,
    /// Whether the scripts it exposes run something through Wine, and are to
    /// use the prefix of the package for it.
    pub wine_prefix: bool,
    /// Paths and patterns of what programs save next to themselves.
    pub keep: Vec<String>,
    release: Option<ReleaseRules>,
    /// Patterns of files which are in the archive.
    archive: Option<Vec<Pattern>>,
    /// What to expose programs as, and where they are in the archive.
    programs: BTreeMap<String, String>,
}

#[derive(Debug)]
struct ReleaseRules {
    /// Patterns of files which are in the release.
    detect: Vec<Pattern>,
    /// The file to fetch.
    asset: Pattern,
}

/// What a recipe might be for.
pub struct Subject<'a> {
    /// The platform to install it for.
    pub host: &'a Host,
    /// The release it is from, if it is from one.
    pub release: Option<&'a Release>,
    /// The name of the archive.
    pub file: &'a str,
    pub tree: &'a Tree,
}

/// How well a recipe matches something.
#[derive(Debug, Default)]
pub struct Fit {
    /// The number of patterns which did.
    found: usize,
    /// What is in the way of it matching.
    missing: Vec<String>,
}

impl Fit {
    pub fn is_match(&self) -> bool {
        self.missing.is_empty()
    }

    /// Whether only some of it matches.
    pub fn is_close(&self) -> bool {
        self.found > 0 && !self.is_match()
    }

    /// Why it does not match.
    pub fn reason(&self) -> String {
        self.missing.join(", and ")
    }

    /// Look for something that each of the patterns match.
    fn look<'a>(
        &mut self,
        patterns: impl IntoIterator<Item = &'a Pattern>,
        found: impl Fn(&Pattern) -> bool,
        missing: impl FnOnce(&str) -> String,
    ) {
        let mut without = Vec::new();

        for pattern in patterns {
            if found(pattern) {
                self.found += 1;
            } else if !without.contains(&pattern.as_str()) {
                without.push(pattern.as_str());
            }
        }

        if !without.is_empty() {
            self.missing.push(missing(&without.join(" or ")));
        }
    }
}

impl Recipe {
    fn parse(name: &str, text: &str) -> Result<Self> {
        if name == NONE {
            bail!("a recipe can't be called {NONE}, since that is what to use to not use any");
        }

        if identify::clean(name).as_deref() != Some(name) {
            bail!("the name of a recipe can only have letters, digits, `-`, `_`, `.` and `+`");
        }

        let file = toml::from_str::<File>(text)?;

        let release = match file.release {
            Some(rules) => Some(ReleaseRules {
                detect: patterns("release", &rules.detect)?,
                asset: pattern(&rules.asset)?,
            }),
            None => None,
        };

        if let Some(rules) = &release
            && let Some(pattern) = rules
                .detect
                .iter()
                .chain([&rules.asset])
                .find(|pattern| pattern.as_str().contains('/'))
        {
            bail!("{pattern} never matches, since files in a release are not in directories");
        }

        let archive = match file.archive {
            Some(rules) => Some(patterns("archive", &rules.detect)?),
            None => None,
        };

        if release.is_none() && archive.is_none() {
            bail!("there has to be a [release] or an [archive] which tells what it is for");
        }

        let platform = match &file.platform {
            Some(text) => Some(
                identify::parse_platform(text)
                    .with_context(|| format!("{text:?} is not a platform"))?,
            ),
            None => None,
        };

        for text in &file.keep {
            let pattern = pattern(text).context("in `keep`")?;

            if pattern.as_str().is_empty() {
                bail!("there is nothing in one of those in `keep`");
            }
        }

        let recipe = Self {
            name: name.to_owned(),
            description: file.description,
            notes: file.notes,
            platform,
            wine_prefix: file.wine_prefix,
            keep: file.keep,
            release,
            archive,
            programs: file.programs,
        };

        // Any name does to find out about what never works.
        recipe.programs("name")?;
        Ok(recipe)
    }

    /// Compare with the files of a release. `None` if it does not go by those.
    pub fn in_release(&self, release: &Release, host: &Host) -> Option<Fit> {
        let rules = self.release.as_ref()?;
        let mut fit = self.fit_platform(host);
        self.look_in_release(rules, release, &mut fit);
        Some(fit)
    }

    /// Compare with the platform to install something for.
    fn fit_platform(&self, host: &Host) -> Fit {
        let mut fit = Fit::default();

        if let Some(platform) = &self.platform
            && !(platform.os.is_none_or(|os| os == host.os)
                && platform.arch.is_none_or(|arch| host.runs(arch)))
        {
            fit.missing
                .push(format!("it is for {platform}, not {host}"));
        }

        fit
    }

    fn look_in_release(&self, rules: &ReleaseRules, release: &Release, fit: &mut Fit) {
        let missing = |what: &str| format!("{} has no file like {what}", release.tag_name);
        let any = |pattern: &Pattern| release.assets.iter().any(|a| matches(pattern, &a.name));

        fit.look(&rules.detect, any, missing);

        // Says nothing about how close it is, being one of those above.
        if fit.is_match() && self.files(release).is_none_or(|r| r.assets.is_empty()) {
            let asset = &rules.asset;
            fit.missing
                .push(format!("{} has no archive like {asset}", release.tag_name));
        }
    }

    /// The release with only those files that the recipe could be about.
    /// `None` if it does not go by them.
    pub fn files(&self, release: &Release) -> Option<Release> {
        let rules = self.release.as_ref()?;
        let mut release = release.clone();

        release.assets.retain(|asset| {
            matches(&rules.asset, &asset.name) && Archive::split_name(&asset.name).is_some()
        });

        let is_archive = |asset: &Asset| {
            Archive::split_name(&asset.name).is_some_and(|(_, archive)| !archive.is_package())
        };

        // Packages are only for when there is nothing else.
        if release.assets.iter().any(is_archive) {
            release.assets.retain(is_archive);
        }

        Some(release)
    }

    /// Compare with an archive, and the release that it is from.
    pub fn fit(&self, subject: &Subject<'_>) -> Fit {
        let mut fit = self.fit_platform(subject.host);

        match (&self.release, subject.release) {
            (Some(rules), Some(release)) => {
                self.look_in_release(rules, release, &mut fit);

                // There is nothing else that tells if this is the right one.
                if self.archive.is_none() && !matches(&rules.asset, subject.file) {
                    let asset = &rules.asset;
                    fit.missing
                        .push(format!("{} is not like {asset}", subject.file));
                }
            }
            (Some(..), None) if self.archive.is_none() => {
                fit.missing
                    .push(String::from("it goes by what else is in a release"));
            }
            _ => {}
        }

        let any = |pattern: &Pattern| {
            subject
                .tree
                .iter()
                .any(|(path, node)| node.kind != NodeKind::Dir && matches(pattern, path.as_str()))
        };

        fit.look(self.archive.iter().flatten(), any, |what| {
            format!("the archive has no file like {what}")
        });

        fit
    }

    /// Whether it goes by the files of a release.
    pub fn has_release(&self) -> bool {
        self.release.is_some()
    }

    /// Whether it says which programs to expose.
    pub fn has_programs(&self) -> bool {
        !self.programs.is_empty()
    }

    /// What to expose programs as for the package `name`, and where those are.
    pub fn programs(&self, name: &str) -> Result<BTreeMap<RelativePathBuf, RelativePathBuf>> {
        let mut out = BTreeMap::new();

        for (program, path) in &self.programs {
            let program = fill(program, name)?;

            if identify::clean(&program).as_ref() != Some(&program) {
                bail!("{program} can't be the name of a program");
            }

            let path = fill(path, name)?;

            let path = confine(RelativePath::new(""), &path)
                .filter(|path| !path.as_str().is_empty())
                .with_context(|| format!("{path} is not the path of something in the archive"))?;

            let program = RelativePathBuf::from(program);

            if out.insert(program.clone(), path).is_some() {
                bail!("there is more than one program called {program}");
            }
        }

        Ok(out)
    }

    /// What to tell the user once the package `name` has been installed.
    pub fn notes(&self, name: &str) -> impl Iterator<Item = String> {
        self.notes
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .map(move |line| line.replace(NAME, name))
    }
}

/// Every recipe there is, by name.
#[derive(Debug, Default)]
pub struct Recipes {
    recipes: BTreeMap<String, Recipe>,
}

impl Recipes {
    /// Load the recipes which are built in, and those that the user has in
    /// `dir`.
    pub fn load(fs: &dyn Filesystem, dir: &Path) -> Result<Self> {
        let mut out = Self::default();

        for (name, text) in BUNDLED {
            let recipe = Recipe::parse(name, text)
                .with_context(|| format!("reading the recipe {name}, which is built in"))?;
            out.recipes.insert(recipe.name.clone(), recipe);
        }

        let entries = optional(fs.read_dir(dir))
            .with_context(|| format!("reading {}", dir.display()))?
            .unwrap_or_default();

        for entry in entries {
            let path = entry.path;

            // Editors keep hidden files next to those that are being edited.
            let hidden = path
                .file_name()
                .is_none_or(|name| name.as_encoded_bytes().starts_with(b"."));

            if hidden
                || entry.kind == Kind::Dir
                || path.extension().is_none_or(|extension| extension != "toml")
            {
                continue;
            }

            let recipe = fs
                .read_to_string(&path)
                .map_err(anyhow::Error::from)
                .and_then(|text| {
                    let name = path.file_stem().and_then(|name| name.to_str());
                    Recipe::parse(name.unwrap_or_default(), &text)
                })
                .with_context(|| format!("reading {}", path.display()))?;

            out.recipes.insert(recipe.name.clone(), recipe);
        }

        Ok(out)
    }

    pub fn iter(&self) -> impl Iterator<Item = &Recipe> {
        self.recipes.values()
    }

    /// The recipes which could be used, given what has been decided.
    pub fn considered(&self, choice: Option<&Choice>) -> Result<Vec<&Recipe>> {
        match choice {
            None => Ok(self.iter().collect()),
            Some(Choice::None) => Ok(Vec::new()),
            Some(Choice::Named(name)) => Ok(vec![self.get(name)?]),
        }
    }

    pub fn get(&self, name: &str) -> Result<&Recipe> {
        self.recipes.get(name).ok_or_else(|| {
            let names = self.recipes.keys().map(String::as_str);
            let names = names.chain([NONE]).collect::<Vec<_>>().join(", ");
            anyhow!("there is no recipe called {name}, use --recipe with one of: {names}")
        })
    }
}

fn matches(pattern: &Pattern, text: &str) -> bool {
    pattern.matches_with(text, OPTIONS)
}

fn patterns(section: &str, texts: &[String]) -> Result<Vec<Pattern>> {
    if texts.is_empty() {
        bail!("`detect` in [{section}] is empty, which matches everything");
    }

    texts.iter().map(|text| pattern(text)).collect()
}

fn pattern(text: &str) -> Result<Pattern> {
    if text.contains(NAME) {
        bail!("{text:?} can't have {NAME} in it, since that is not known until a recipe matches");
    }

    if confine(RelativePath::new(""), text).is_none_or(|path| path.as_str() != text) {
        bail!("{text:?} never matches, since it is not how a path in an archive is written");
    }

    Pattern::new(text).with_context(|| format!("{text:?} is not a pattern"))
}

/// Replace what stands for the name of the package.
fn fill(text: &str, name: &str) -> Result<String> {
    if text.replace(NAME, "").contains(['{', '}']) {
        bail!("{text} has something other than {NAME} to fill in");
    }

    Ok(text.replace(NAME, name))
}

#[cfg(test)]
mod tests;
