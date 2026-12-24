//! What recipes have in them, and what that says about files.

use because::Context;
use glob::{MatchOptions, Pattern};
use relative_path::{RelativePath, RelativePathBuf};
use serde::Deserialize;
use terrarium::Capabilities;

use crate::checksums::Algorithm;
use crate::error::{Error, Message, Result, fail};
use crate::strategy::without_exe;
use crate::tree::confine;

/// Stands for what completions are for.
const COMMAND: &str = "{command}";
/// Stands for what checksums are of.
const ASSET: &str = "{asset}";

/// What is dealt with in some other way than by linking to it.
const RESERVED: &[&str] = &["applications", "stuva"];

/// What programs are called does not depend on case, since those for Windows
/// are called all kinds of things.
const PROGRAMS: MatchOptions = MatchOptions {
    case_sensitive: false,
    require_literal_separator: true,
    require_literal_leading_dot: false,
};

const FILES: MatchOptions = MatchOptions {
    case_sensitive: true,
    ..PROGRAMS
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    description: String,
    #[serde(default)]
    files: Vec<Files>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Files {
    is: Is,
    #[serde(rename = "match")]
    patterns: Vec<String>,
    shell: Option<Shell>,
    inside: Option<Vec<String>>,
    to: Option<String>,
    capabilities: Option<Vec<String>>,
    algorithm: Option<Algorithm>,
}

/// What files are.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Is {
    /// Programs that only others start.
    Internal,
    /// Programs that install, remove or update the project, or deal with it
    /// having crashed.
    Installer,
    /// What belongs to someone else.
    Vendored,
    /// What only is there for source code.
    Source,
    Completions,
    /// Directories which work the same in the home directory of the user.
    Shared,
    /// Programs that need to do some of what only root can.
    Privileged,
    /// Files in a release with the checksums of others.
    Checksums,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Shell {
    Bash,
    Fish,
    Zsh,
}

impl Shell {
    /// Where completions for a command belong.
    fn place(self, command: &str) -> RelativePathBuf {
        RelativePathBuf::from(match self {
            Self::Bash => format!("bash-completion/completions/{command}"),
            Self::Fish => format!("fish/vendor_completions.d/{command}.fish"),
            Self::Zsh => format!("zsh/site-functions/_{command}"),
        })
    }
}

/// Everything that is known about files, from any number of recipes.
#[derive(Debug, Default, Clone)]
pub struct Heuristics {
    internal: Vec<Pattern>,
    installers: Vec<Pattern>,
    vendored: Vec<Pattern>,
    source: Vec<Pattern>,
    completions: Vec<Completions>,
    /// What directories are called, and what that is in the home directory.
    shared: Vec<(RelativePathBuf, RelativePathBuf)>,
    /// What programs are called, and the capabilities that they need.
    privileged: Vec<(Vec<Pattern>, Capabilities)>,
    checksums: Vec<(Checksums, Algorithm)>,
}

/// What files with checksums are called.
#[derive(Debug, Clone)]
enum Checksums {
    /// What comes before and after the name of the file that it is for.
    One(String, String),
    Many(Pattern),
}

/// What a file has the checksums of.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Covers {
    /// Only the file that it is named after.
    One,
    /// Any of the files in the release.
    Many,
}

#[derive(Debug, Clone)]
struct Completions {
    shell: Shell,
    /// The directories that tell that this is what they are, which is any of
    /// them if it is empty.
    inside: Vec<Pattern>,
    files: Vec<ForCommand>,
}

/// A pattern for files which are named after a command.
#[derive(Debug, Clone)]
struct ForCommand {
    /// The directories that they are in, starting with the outermost one.
    dirs: Vec<Pattern>,
    before: String,
    after: String,
}

/// A recipe that there is nothing wrong with.
#[derive(Debug, Clone)]
pub struct Parsed {
    pub description: String,
    heuristics: Heuristics,
}

impl Parsed {
    pub fn parse(text: &str) -> Result<Self> {
        let file = toml::from_str::<File>(text).context(Message::ReadingRecipe)?;
        let description = file.description.trim();

        if description.is_empty() || description.contains(char::is_control) {
            fail!(Message::BadRecipeDescription);
        }

        if file.files.is_empty() {
            fail!(Message::NoRecipeFiles);
        }

        let mut heuristics = Heuristics::default();

        for files in &file.files {
            heuristics.add(files)?;
        }

        Ok(Self {
            description: description.to_owned(),
            heuristics,
        })
    }
}

impl Heuristics {
    /// Put together what is in several recipes. The first one to know something
    /// is the one that is used.
    pub fn new<'a>(recipes: impl IntoIterator<Item = &'a Parsed>) -> Self {
        let mut out = Self::default();

        for Parsed { heuristics, .. } in recipes {
            let Self {
                internal,
                installers,
                vendored,
                source,
                completions,
                shared,
                privileged,
                checksums,
            } = heuristics.clone();

            out.internal.extend(internal);
            out.installers.extend(installers);
            out.vendored.extend(vendored);
            out.source.extend(source);
            out.completions.extend(completions);
            out.shared.extend(shared);
            out.privileged.extend(privileged);
            out.checksums.extend(checksums);
        }

        out
    }

    /// Those that come with stuva.
    #[cfg(test)]
    pub fn built_in() -> Self {
        let recipes = super::built_in();
        let recipes = recipes.values().map(|text| Parsed::parse(text).unwrap());
        Self::new(&recipes.collect::<Vec<_>>())
    }

    fn add(&mut self, files: &Files) -> Result<()> {
        let Files {
            is,
            patterns,
            shell,
            inside,
            to,
            capabilities,
            algorithm,
        } = files;

        if patterns.is_empty() {
            fail!(Message::EmptyMatch);
        }

        if *is != Is::Completions && (shell.is_some() || inside.is_some()) {
            fail!(Message::OnlyForCompletions);
        }

        if *is != Is::Shared && to.is_some() {
            fail!(Message::KeyOnlyFor {
                key: "to",
                is: "shared"
            });
        }

        if *is != Is::Privileged && capabilities.is_some() {
            fail!(Message::KeyOnlyFor {
                key: "capabilities",
                is: "privileged"
            });
        }

        if *is != Is::Checksums && algorithm.is_some() {
            fail!(Message::KeyOnlyFor {
                key: "algorithm",
                is: "checksums"
            });
        }

        match is {
            Is::Internal => self.internal.extend(names(patterns)?),
            Is::Installer => self.installers.extend(names(patterns)?),
            Is::Source => self.source.extend(names(patterns)?),
            Is::Vendored => {
                for text in patterns {
                    self.vendored.push(pattern(text)?);
                }
            }
            Is::Completions => {
                let shell = shell.context(Message::KeyMissing {
                    key: "shell",
                    is: "completions",
                })?;
                let files = patterns.iter().map(|text| ForCommand::parse(text));

                self.completions.push(Completions {
                    shell,
                    inside: names(inside.as_deref().unwrap_or_default())?,
                    files: files.collect::<Result<_>>()?,
                });
            }
            Is::Privileged => {
                let capabilities = capabilities.as_ref().context(Message::KeyMissing {
                    key: "capabilities",
                    is: "privileged",
                })?;

                let capabilities =
                    crate::capabilities::parse(capabilities.iter().map(String::as_str))
                        .map_err(|reason| Error::from(Message::BadCapabilities { reason }))?;

                self.privileged.push((names(patterns)?, capabilities));
            }
            Is::Checksums => {
                let algorithm = algorithm.context(Message::KeyMissing {
                    key: "algorithm",
                    is: "checksums",
                })?;

                for text in patterns {
                    self.checksums.push((Checksums::parse(text)?, algorithm));
                }
            }
            Is::Shared => {
                let to = to.as_deref().context(Message::KeyMissing {
                    key: "to",
                    is: "shared",
                })?;
                let to = directory(to)?;

                if to.iter().next().is_some_and(|dir| RESERVED.contains(&dir)) {
                    fail!(Message::NotShareable { to });
                }

                for text in patterns {
                    self.shared.push((directory(text)?, to.clone()));
                }
            }
        }

        Ok(())
    }

    /// Whether a program is only of use to the project it comes with.
    pub fn is_internal(&self, name: &str) -> bool {
        is_program(&self.internal, name)
    }

    /// Whether a program installs, removes or updates the project, or deals with
    /// it having crashed, rather than being what it is about.
    pub fn is_installer(&self, name: &str) -> bool {
        is_program(&self.installers, name)
    }

    /// The capabilities that a program is recommended to have, if there are any.
    pub fn capabilities(&self, name: &str) -> Option<Capabilities> {
        let mut all = self.privileged.iter();
        let (_, capabilities) = all.find(|(patterns, _)| is_program(patterns, name))?;
        Some(*capabilities)
    }

    /// What `file` in a release has checksums of, going by its name, if it can
    /// have that of another one that is called `asset`. There is one for every
    /// algorithm that they can be calculated with, with the best one first.
    pub fn checksums(&self, file: &str, asset: &str) -> Vec<(Covers, Algorithm)> {
        if file == asset {
            return Vec::new();
        }

        let found = self.checksums.iter().filter_map(|(checksums, algorithm)| {
            let (matches, covers) = match checksums {
                Checksums::One(before, after) => (
                    file.eq_ignore_ascii_case(&format!("{before}{asset}{after}")),
                    Covers::One,
                ),
                Checksums::Many(pattern) => (pattern.matches_with(file, PROGRAMS), Covers::Many),
            };

            matches.then_some((covers, *algorithm))
        });

        let mut found = found.collect::<Vec<_>>();
        found.sort();
        found.dedup();
        found
    }

    /// Whether something belongs to someone else than the project.
    pub fn is_vendored(&self, path: &RelativePath) -> bool {
        self.vendored.iter().any(|pattern| {
            if !pattern.as_str().contains('/') {
                return path.iter().any(|part| pattern.matches_with(part, FILES));
            }

            let mut at = Some(path);

            while let Some(path) = at.filter(|path| !path.as_str().is_empty()) {
                if pattern.matches_with(path.as_str(), FILES) {
                    return true;
                }

                at = path.parent();
            }

            false
        })
    }

    /// Whether something at the root of an archive tells that it is source code.
    pub fn is_source(&self, name: &str) -> bool {
        self.source.iter().any(|p| p.matches_with(name, FILES))
    }

    /// The command that a file has completions for, and where they belong. It
    /// has to be somewhere that tells that this is what it is.
    pub fn completion(&self, path: &RelativePath) -> Option<(String, RelativePathBuf)> {
        self.completes(path, |completions| completions.has_inside(path))
    }

    /// The same for something that is known to be completions.
    pub fn named_completion(&self, path: &RelativePath) -> Option<(String, RelativePathBuf)> {
        self.completes(path, |_| true)
    }

    fn completes(
        &self,
        path: &RelativePath,
        filter: impl Fn(&Completions) -> bool,
    ) -> Option<(String, RelativePathBuf)> {
        let mut all = self.completions.iter().filter(|c| filter(c));

        all.find_map(|completions| {
            let mut files = completions.files.iter();
            let command = files.find_map(|file| file.command(path))?;
            Some((command.to_owned(), completions.shell.place(command)))
        })
    }

    /// Directories inside of a prefix which work the same in the home directory
    /// of the user, and what they are called there.
    pub fn shared(&self) -> impl Iterator<Item = (&RelativePath, &RelativePath)> {
        let shared = self.shared.iter();
        shared.map(|(from, to)| (from.as_relative_path(), to.as_relative_path()))
    }
}

impl Checksums {
    fn parse(text: &str) -> Result<Self> {
        let Some((before, after)) = text.split_once(ASSET) else {
            let mut patterns = names(&[text.to_owned()])?;
            let pattern = patterns.pop().context(Message::NoPattern)?;
            return Ok(Self::Many(pattern));
        };

        let rest = format!("{before}{after}");

        if rest.is_empty() || rest.contains(['*', '?', '[', '{', '/']) {
            fail!(Message::BadAssetPlaceholder {
                text: text.to_owned(),
                placeholder: ASSET
            });
        }

        Ok(Self::One(before.to_owned(), after.to_owned()))
    }
}

impl Completions {
    fn has_inside(&self, path: &RelativePath) -> bool {
        self.inside.is_empty()
            || path.parent().is_some_and(|dir| {
                dir.iter()
                    .any(|dir| self.inside.iter().any(|p| p.matches_with(dir, FILES)))
            })
    }
}

impl ForCommand {
    fn parse(text: &str) -> Result<Self> {
        let (dirs, name) = match text.rsplit_once('/') {
            Some((dirs, name)) => (dirs.split('/').collect(), name),
            None => (Vec::new(), text),
        };

        let (before, after) = name
            .split_once(COMMAND)
            .filter(|(before, after)| !format!("{before}{after}").contains(['*', '?', '[', '{']))
            .with_context(|| Message::BadCommandPlaceholder {
                text: text.to_owned(),
                placeholder: COMMAND,
            })?;

        Ok(Self {
            dirs: dirs.into_iter().map(pattern).collect::<Result<_>>()?,
            before: before.to_owned(),
            after: after.to_owned(),
        })
    }

    /// The command that a file is for.
    fn command<'a>(&self, path: &'a RelativePath) -> Option<&'a str> {
        let command = path
            .file_name()?
            .strip_prefix(&*self.before)?
            .strip_suffix(&*self.after)
            .filter(|command| !command.is_empty() && !command.starts_with('.'))?;

        // There is nothing else that tells `_rg` from `_rg.ps1`.
        if self.after.is_empty() && command.contains('.') {
            return None;
        }

        let mut parents = path.parent()?.iter().rev();
        let mut dirs = self.dirs.iter().rev();

        dirs.all(|dir| {
            parents
                .next()
                .is_some_and(|name| dir.matches_with(name, FILES))
        })
        .then_some(command)
    }
}

fn is_program(patterns: &[Pattern], name: &str) -> bool {
    patterns.iter().any(|pattern| {
        [name, without_exe(name)]
            .iter()
            .any(|name| pattern.matches_with(name, PROGRAMS))
    })
}

fn names(texts: &[String]) -> Result<Vec<Pattern>> {
    let patterns = texts.iter().map(|text| {
        if text.contains('/') {
            fail!(Message::PathForName { text: text.clone() });
        }

        pattern(text)
    });

    patterns.collect()
}

fn pattern(text: &str) -> Result<Pattern> {
    directory(text)?;
    Pattern::new(text).with_context(|| Message::BadPattern {
        text: text.to_owned(),
    })
}

/// Something that is relative to a package, or to the home directory.
fn directory(text: &str) -> Result<RelativePathBuf> {
    confine(RelativePath::new(""), text)
        .filter(|path| path.as_str() == text && !text.is_empty())
        .with_context(|| Message::NotArchivePath {
            text: text.to_owned(),
        })
}
