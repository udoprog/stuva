//! What programs in packages are run by, and what the user has decided about
//! it.
//!
//! Entrypoints that a strategy comes up with are automatic, and
//! those that the user has named are explicit. Both belong to a package rather
//! than to an install of it. What the user changes about an automatic one is
//! kept apart from it, so that the rest of it still is what each install comes
//! with.

use std::collections::{BTreeMap, BTreeSet};
use std::io::{ErrorKind, Read};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use because::Context;
use clap::ValueEnum;
use relative_path::{RelativePath, RelativePathBuf};
use terrarium::unix::MetadataExt;
use terrarium::{Capabilities, Filesystem};

use crate::assets::Asset;
use crate::classify::chosen::{Applied, Classified, Resolved};
use crate::db::Policy;
use crate::error::{Message, Result, fail};
use crate::expose::{desktop_commands, program_name};
use crate::format::{Format, head_size, is_graphical};
use crate::fs::optional;
use crate::icon::find::Pictures;
use crate::platform::{Host, Os, Platform};
use crate::recipe::Heuristics;
use crate::strategy::{Area, Link, LinkKind, Plan};
use crate::tree::Tree;
use crate::wine::Runner;

/// How something in an install is run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum Kind {
    /// Through a symbolic link, which is for programs.
    Link,
    /// By its real path, which is for scripts.
    Script,
    /// Through Wine, which is for programs for Windows.
    Wine,
    /// Like a script, for those which run something through Wine on their own.
    /// They are told which Wine prefix to use.
    WineScript,
}

impl Kind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Link => "link",
            Self::Script => "script",
            Self::Wine => "wine",
            Self::WineScript => "wine-script",
        }
    }

    /// The inverse of [`Self::as_str`].
    pub fn from_text(text: &str) -> Option<Self> {
        [Self::Link, Self::Script, Self::Wine, Self::WineScript]
            .into_iter()
            .find(|kind| kind.as_str() == text)
    }

    /// What it is exposed as.
    pub fn link(self) -> LinkKind {
        match self {
            Self::Link => LinkKind::Symlink,
            Self::Script => LinkKind::Wrapper,
            Self::Wine => LinkKind::Wine,
            Self::WineScript => LinkKind::WineWrapper,
        }
    }

    /// The inverse of [`Self::link`], for what is a program.
    pub fn of(kind: LinkKind) -> Option<Self> {
        match kind {
            LinkKind::Symlink => Some(Self::Link),
            LinkKind::Wrapper => Some(Self::Script),
            LinkKind::Wine => Some(Self::Wine),
            LinkKind::WineWrapper => Some(Self::WineScript),
            LinkKind::Desktop | LinkKind::Launcher | LinkKind::Icon => None,
        }
    }
}

/// What the user has chosen about something that is run. The rest of it is
/// worked out.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Choices {
    /// How to run it.
    pub kind: Option<Kind>,
    /// Whether it is in the menu of applications.
    pub desktop: Option<bool>,
    /// What it is called there.
    pub title: Option<String>,
    /// What it is described as there.
    pub description: Option<String>,
    /// Its icon there.
    pub icon: Option<Asset>,
    /// What to run it with, if it is for Windows.
    pub wine: Option<Runner>,
    /// The directory to use as its Wine prefix, which belongs to the user.
    pub prefix: Option<String>,
    /// What it can do that otherwise only root can. Nothing at all is different
    /// from not having decided on it, since something can be recommended.
    pub capabilities: Option<Capabilities>,
    /// Environment variables to set when running it.
    pub env: BTreeMap<String, String>,
}

impl Choices {
    /// Replace those which are chosen in `other`.
    pub fn apply(&mut self, other: Self) {
        self.kind = other.kind.or(self.kind);
        self.desktop = other.desktop.or(self.desktop);
        self.title = other.title.or(self.title.take());
        self.description = other.description.or(self.description.take());
        self.icon = other.icon.or(self.icon.take());
        self.wine = other.wine.or(self.wine.take());
        self.prefix = other.prefix.or(self.prefix.take());
        self.capabilities = other.capabilities.or(self.capabilities);
        self.env.extend(other.env);
    }
}

/// Something that the user has named.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entrypoint {
    pub name: String,
    /// What it runs, relative to the root of the install.
    pub path: RelativePathBuf,
    pub choices: Choices,
}

/// Something that the user wants to name, before it is known what it is.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Wanted {
    /// What to run it by, rather than the name of the file.
    pub name: Option<String>,
    /// What to run, relative to the root of the install.
    pub path: String,
    pub choices: Choices,
}

impl Wanted {
    /// Parse `[<name>=]<path>`. Names have no `/` in them, so a path with a `=`
    /// in it can be told apart by putting `./` first.
    pub fn parse(text: &str) -> Self {
        let (name, path) = match text.split_once('=') {
            Some((name, path)) if !name.contains('/') => (Some(name.to_owned()), path),
            _ => (None, text),
        };

        Self {
            name,
            path: path.to_owned(),
            choices: Choices::default(),
        }
    }
}

/// What the user has changed about an automatic entrypoint.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Modified {
    /// What it is called by the strategy that comes up with it.
    pub automatic: String,
    /// What to call it instead.
    pub name: Option<String>,
    /// What it runs instead.
    pub path: Option<RelativePathBuf>,
    pub choices: Choices,
}

impl Modified {
    pub fn new(automatic: &str) -> Self {
        Self {
            automatic: automatic.to_owned(),
            ..Self::default()
        }
    }

    /// What it is run by.
    pub fn name(&self) -> &str {
        self.name.as_deref().unwrap_or(&self.automatic)
    }

    /// Whether nothing about it is different from the automatic one.
    pub fn is_unchanged(&self) -> bool {
        *self == Self::new(&self.automatic)
    }
}

/// Who came up with an entrypoint.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Origin {
    Explicit,
    Automatic,
    /// It is automatic, but the user has changed something about it.
    Modified,
}

impl Origin {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Explicit => "explicit",
            Self::Automatic => "automatic",
            Self::Modified => "modified",
        }
    }
}

/// What the user has decided about the entrypoints of a package. No two of them
/// are run by the same name.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Entrypoints {
    pub explicit: Vec<Entrypoint>,
    pub modified: Vec<Modified>,
    /// The names of automatic ones which are not to be exposed.
    pub removed: BTreeSet<String>,
    /// What the files in the package are, which changes what there is of
    /// everything that is automatic.
    pub classified: Classified,
}

/// Something that the user has decided on which can't be exposed, and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Missing {
    pub name: String,
    /// What it is called on its own, if it is an automatic one which was
    /// modified.
    pub automatic: Option<String>,
    pub reason: String,
}

/// An install, as far as it matters for what it exposes.
pub struct Target<'a> {
    /// The name of the package.
    pub name: &'a str,
    /// The platform that stuva runs on.
    pub host: &'a Host,
    pub policy: &'a Policy,
    /// What a strategy came up with.
    pub planned: &'a [Link],
    /// What the user has told about its files.
    pub resolved: &'a Resolved,
    pub heuristics: &'a Arc<Heuristics>,
    /// What other packages run, by name, which nothing automatic is run by.
    pub taken: &'a BTreeMap<String, String>,
}

/// What an install exposes.
#[derive(Debug, Default)]
pub struct Exposure {
    pub links: Vec<Link>,
    /// What there is to expose without any entrypoints of the user, which is
    /// what those are applied to.
    pub automatic: Applied,
    pub names: Names,
    pub missing: Vec<Missing>,
    /// Those of what the user has decided on which are in the menu of
    /// applications.
    pub menu: BTreeSet<String>,
    /// Why some of what would be in the menu of applications is not.
    pub left_out: Vec<String>,
    /// What is not run by its name, since another package is.
    pub taken: Vec<Taken>,
}

/// Something automatic that is not run by its name, since that is what another
/// package runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Taken {
    pub name: String,
    pub path: RelativePathBuf,
    /// The package which runs something by that name.
    pub by: String,
}

impl Exposure {
    /// Whether something already is in the place of `link`.
    fn has(&self, link: &Link) -> bool {
        self.links
            .iter()
            .any(|l| l.area == link.area && l.dest == link.dest)
    }

    /// The program which is run by `name`.
    pub fn program(&self, name: &str) -> Option<&Link> {
        program(&self.links, name)
    }
}

fn program<'a>(links: &'a [Link], name: &str) -> Option<&'a Link> {
    links
        .iter()
        .find(|link| link.area == Area::Bin && link.dest == name)
}

/// What programs are called because of the user and what they are run with,
/// which is needed to generate desktop entries and scripts for them.
#[derive(Debug, Default, Clone)]
pub struct Names {
    /// What is exposed instead of the commands in the desktop entries of an
    /// archive.
    commands: BTreeMap<String, String>,
    /// Titles in the menu, by what is exposed.
    titles: BTreeMap<String, String>,
    /// Descriptions in the menu, by what is exposed.
    descriptions: BTreeMap<String, String>,
    /// Icons in the menu, by what is exposed.
    icons: BTreeMap<String, Asset>,
    /// What to run those for Windows with, by what is exposed.
    wines: BTreeMap<String, Runner>,
    /// The Wine prefixes of the user, by what is exposed.
    prefixes: BTreeMap<String, PathBuf>,
    /// Environment variables to set, by what is exposed.
    env: BTreeMap<String, BTreeMap<String, String>>,
    pictures: Pictures,
}

impl Names {
    /// What the user has told about the icons in the package.
    pub fn pictures(&self) -> &Pictures {
        &self.pictures
    }

    /// What the program that a desktop entry in the archive runs is exposed as.
    pub fn exposed<'a>(&'a self, command: &'a str) -> &'a str {
        self.commands.get(command).map_or(command, String::as_str)
    }

    /// The title that the user has chosen for what is exposed as `name`.
    pub fn title(&self, name: &str) -> Option<&str> {
        self.titles.get(name).map(String::as_str)
    }

    /// The description that the user has chosen for what is exposed as `name`.
    pub fn description(&self, name: &str) -> Option<&str> {
        self.descriptions.get(name).map(String::as_str)
    }

    /// The icon that the user has chosen for what is exposed as `name`.
    pub fn icon(&self, name: &str) -> Option<&Asset> {
        self.icons.get(name)
    }

    /// What the user has chosen to run what is exposed as `name` with.
    pub fn wine(&self, name: &str) -> Option<&Runner> {
        self.wines.get(name)
    }

    /// The Wine prefix that the user has chosen for what is exposed as `name`.
    pub fn prefix(&self, name: &str) -> Option<&Path> {
        self.prefixes.get(name).map(PathBuf::as_path)
    }

    /// The environment variables that the user has chosen for what is exposed as
    /// `name`.
    pub fn env(&self, name: &str) -> Option<&BTreeMap<String, String>> {
        self.env.get(name)
    }
}

/// A program that the user has decided something about.
pub struct Program {
    pub link: Link,
    /// Whether it is in the menu, if that has been chosen.
    pub desktop: Option<bool>,
    /// Whether it gets a generated desktop entry otherwise.
    pub launch: bool,
}

/// A file in an install, as far as it matters for running it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct File {
    pub format: Format,
    pub executable: bool,
    /// Whether it is a program for Windows which has a window.
    pub graphical: bool,
    /// What it runs if it is a desktop entry, starting with what it is for.
    pub runs: Vec<String>,
}

/// Looks up files by their path in an install, following links.
pub type Look<'a> = &'a dyn Fn(&RelativePath) -> Result<Option<File>>;

impl File {
    /// Look for a file in an archive.
    pub fn in_tree(tree: &Tree, path: &RelativePath) -> Option<Self> {
        let (format, node) = tree.file(path)?;

        Some(Self {
            format: format.clone(),
            executable: node.executable,
            graphical: node.graphical,
            runs: node
                .runs
                .iter()
                .map(|run| program_name(run).to_owned())
                .collect(),
        })
    }

    /// Look for a file in the directory of an install.
    pub fn on_disk(fs: &Filesystem, dir: &Path, path: &RelativePath) -> Result<Option<Self>> {
        let full = path.to_path(dir);
        let context = || Message::Reading {
            path: full.to_owned(),
        };

        let real = match fs.canonicalize(&full) {
            // What leads up to it is a file.
            Err(e) if e.kind() == ErrorKind::NotADirectory => None,
            result => optional(result).with_context(context)?,
        };

        let Some(real) = real else {
            return Ok(None);
        };

        if !real.starts_with(fs.canonicalize(dir).with_context(context)?) {
            fail!(Message::OutsideInstall {
                path: path.to_owned()
            });
        }

        let metadata = fs.symlink_metadata(&real).with_context(context)?;

        if metadata.kind() != terrarium::Kind::File {
            return Ok(None);
        }

        let name = real.file_name().unwrap_or_default().to_string_lossy();
        let mut head = Vec::new();

        fs.open(&real)
            .and_then(|file| file.take(head_size(&name)).read_to_end(&mut head))
            .with_context(context)?;

        Ok(Some(Self {
            format: Format::detect(&name, &head),
            executable: metadata.executable(),
            graphical: is_graphical(&head),
            runs: desktop_commands(&name, &head),
        }))
    }

    /// Work out how to run it from what it is, or else why it can't be run. The
    /// package is installed for `platform`, if that has been decided.
    pub fn kind(&self, host: &Host, platform: Option<Platform>) -> Result<Kind, String> {
        let hosts = [
            *host,
            host.with(platform.unwrap_or_default()),
            host.with(Platform::WINDOWS),
        ];

        if let Some(host) = hosts.iter().find(|host| self.format.runs_on(host)) {
            return Ok(match host.os {
                Os::Windows => Kind::Wine,
                _ => Kind::Link,
            });
        }

        Err(match &self.format {
            Format::Script if self.executable => return Ok(Kind::Script),
            Format::Script => String::from("is not marked as something that can be run"),
            Format::Program(os, arch) => format!("is for {arch}-{os}, not {host}"),
            Format::Library => String::from("is native code, but not a program"),
            _ => String::from("is not a program"),
        })
    }
}

impl Target<'_> {
    /// Determine how to run what is at `path` by `name`, or else why that can't
    /// be done.
    pub fn program(
        &self,
        name: &str,
        path: &RelativePath,
        choices: &Choices,
        file: Option<File>,
    ) -> Result<Program, String> {
        let file = file.ok_or_else(|| format!("there is no file at {path}"))?;

        let kind = match choices.kind {
            Some(kind) => kind,
            None => file
                .kind(self.host, self.policy.platform)
                .map_err(|reason| format!("{path} {reason}"))?,
        };

        let link_kind = match choices.kind {
            Some(kind) => kind.link(),
            None if kind == Kind::Link && !choices.env.is_empty() => LinkKind::Wrapper,
            None => kind.link(),
        };

        Ok(Program {
            link: Link {
                area: Area::Bin,
                dest: RelativePathBuf::from(name),
                source: path.to_owned(),
                kind: link_kind,
            },
            desktop: choices.desktop,
            launch: kind == Kind::Wine && file.graphical && self.policy.desktop == Some(true),
        })
    }

    /// The same for an automatic entrypoint, of which everything that has not
    /// been changed is what was planned.
    fn modified(&self, modified: &Modified, look: Look<'_>) -> Result<Result<Program, String>> {
        let Modified {
            automatic, choices, ..
        } = modified;

        let Some(planned) = program(self.planned, automatic) else {
            return Ok(Err(format!(
                "there is no automatic {automatic} in this version"
            )));
        };

        if let Some(path) = &modified.path {
            return Ok(self.program(modified.name(), path, choices, look(path)?));
        }

        let kind = match choices.kind {
            Some(kind) => kind.link(),
            None if !choices.env.is_empty() && planned.kind == LinkKind::Symlink => {
                LinkKind::Wrapper
            }
            None => planned.kind,
        };

        let launch = kind == LinkKind::Wine
            && self.planned.iter().any(|link| {
                link.kind == LinkKind::Launcher && link.program() == Some(automatic.as_str())
            });

        Ok(Ok(Program {
            link: Link {
                dest: RelativePathBuf::from(modified.name()),
                kind,
                ..planned.clone()
            },
            desktop: choices.desktop,
            launch,
        }))
    }
}

impl Entrypoints {
    /// What has been chosen about everything, by what it is run by.
    pub fn choices(&self) -> impl Iterator<Item = (&str, &Choices)> {
        let explicit = self.explicit.iter().map(|e| (e.name.as_str(), &e.choices));
        let modified = self.modified.iter().map(|e| (e.name(), &e.choices));
        explicit.chain(modified)
    }

    /// The icons that the user has chosen.
    pub fn icons(&self) -> impl Iterator<Item = &Asset> {
        self.choices().filter_map(|(_, c)| c.icon.as_ref())
    }

    /// Who came up with what is run by `name`.
    pub fn origin(&self, name: &str) -> Origin {
        if self.explicit.iter().any(|entry| entry.name == name) {
            Origin::Explicit
        } else if self.modified.iter().any(|entry| entry.name() == name) {
            Origin::Modified
        } else {
            Origin::Automatic
        }
    }

    /// Whether something that was planned is not exposed the way it was because
    /// of what the user has decided about the program that it is, or is for.
    fn overrides(&self, link: &Link) -> bool {
        link.program().is_some_and(|name| {
            self.removed.contains(name)
                || self.origin(name) != Origin::Automatic
                || self.modified.iter().any(|entry| entry.automatic == name)
        })
    }

    /// Whether what was decided about the package tells if an automatic
    /// entrypoint is in the menu, rather than anything about the entrypoint.
    pub fn follows_package(&self, link: &Link) -> bool {
        let only_named = link.program().is_some_and(|name| {
            self.modified.iter().any(|entry| {
                entry.automatic == name
                    && entry.path.is_none()
                    && entry.choices.kind.is_none()
                    && entry.choices.desktop.is_none()
            })
        });

        only_named || !self.overrides(link)
    }

    /// What has been decided about what is run by `name`, with the path that it
    /// runs unless that is up to an install which does not have it.
    pub fn get<'a>(
        &'a self,
        name: &str,
        planned: &'a [Link],
    ) -> Option<(Option<&'a RelativePath>, &'a Choices)> {
        if let Some(entry) = self.explicit.iter().find(|entry| entry.name == name) {
            return Some((Some(&entry.path), &entry.choices));
        }

        let entry = self.modified.iter().find(|entry| entry.name() == name)?;

        let path = match &entry.path {
            Some(path) => Some(path.as_relative_path()),
            None => program(planned, &entry.automatic).map(|link| link.source.as_relative_path()),
        };

        Some((path, &entry.choices))
    }

    /// The files that it matters for what is exposed what they are, if
    /// `planned` is what a strategy came up with.
    pub fn paths<'a>(&'a self, planned: &'a [Link]) -> impl Iterator<Item = &'a RelativePath> {
        let explicit = self.explicit.iter().map(|entry| &entry.path);
        let modified = self.modified.iter().filter_map(|entry| entry.path.as_ref());

        let desktop = planned
            .iter()
            .filter(|link| link.kind == LinkKind::Desktop)
            .map(|link| &link.source);

        explicit
            .chain(modified)
            .chain(desktop)
            .map(|path| path.as_relative_path())
    }

    /// Determine what programs are called in desktop entries, out of those that
    /// are exposed by `links`.
    fn names(&self, planned: &[Link], links: &[Link]) -> Names {
        let mut names = Names::default();

        // Something else can have the same name while this is missing.
        let in_place = |name: &str| {
            let (path, choices) = self.get(name, planned)?;
            (program(links, name)?.source == path?).then_some(choices)
        };

        let decided = self
            .explicit
            .iter()
            .map(|entry| entry.name.as_str())
            .chain(self.modified.iter().map(Modified::name));

        for name in decided {
            let Some(choices) = in_place(name) else {
                continue;
            };

            let Choices {
                title,
                description,
                icon,
                wine,
                prefix,
                env,
                ..
            } = choices;

            if let Some(title) = title {
                names.titles.insert(name.to_owned(), title.clone());
            }

            if let Some(description) = description {
                let description = description.clone();
                names.descriptions.insert(name.to_owned(), description);
            }

            if let Some(icon) = icon {
                names.icons.insert(name.to_owned(), icon.clone());
            }

            if let Some(wine) = wine {
                names.wines.insert(name.to_owned(), wine.clone());
            }

            if let Some(prefix) = prefix {
                names
                    .prefixes
                    .insert(name.to_owned(), PathBuf::from(prefix));
            }

            if !env.is_empty() {
                names.env.insert(name.to_owned(), env.clone());
            }
        }

        for link in planned.iter().filter(|link| link.area == Area::Bin) {
            let command = link.dest.as_str();

            let renamed = self
                .modified
                .iter()
                .find(|entry| entry.automatic == command)
                .map(Modified::name)
                .filter(|name| in_place(name).is_some());

            // The same program by another name, which is of use if it is the
            // only one that is to be in the menu.
            let same = || {
                self.explicit
                    .iter()
                    .filter(|_| program(links, command).is_none())
                    .filter(|entry| {
                        entry.path == link.source && entry.choices.desktop == Some(true)
                    })
                    .map(|entry| entry.name.as_str())
                    .find(|name| in_place(name).is_some())
            };

            if let Some(name) = renamed.or_else(same) {
                names.commands.insert(command.to_owned(), name.to_owned());
            }
        }

        names
    }

    /// Decide what an install exposes. What the user has named goes first, then
    /// what they have changed or removed or that it is only stowed, and then
    /// what was planned by a strategy.
    ///
    /// What was planned is first changed by what the user has told that the files
    /// are.
    pub fn expose(&self, target: &Target<'_>, look: Look<'_>) -> Result<Exposure> {
        let automatic = target.resolved.apply(target, look)?;

        let target = &Target {
            planned: &automatic.links,
            ..*target
        };

        let mut out = Exposure::default();
        let mut programs = Vec::new();
        let mut decided = Self {
            removed: self.removed.clone(),
            ..Self::default()
        };

        for entry in &self.explicit {
            let Entrypoint {
                name,
                path,
                choices,
            } = entry;

            match target.program(name, path, choices, look(path)?) {
                Ok(program) => {
                    programs.push(program);
                    decided.explicit.push(entry.clone());
                }
                Err(reason) => out.missing.push(Missing {
                    name: name.clone(),
                    automatic: None,
                    reason,
                }),
            }
        }

        // What has been changed about the others is left for when they are
        // exposed again.
        let stow = target.policy.stow;

        for entry in self.modified.iter().filter(|_| !stow) {
            match target.modified(entry, look)? {
                Ok(program) => {
                    programs.push(program);
                    decided.modified.push(entry.clone());
                }
                Err(reason) => out.missing.push(Missing {
                    name: entry.name().to_owned(),
                    automatic: Some(entry.automatic.clone()),
                    reason,
                }),
            }
        }

        out.links
            .extend(programs.iter().map(|program| program.link.clone()));

        let mut planned = Vec::new();

        for link in target
            .planned
            .iter()
            .filter(|link| !decided.overrides(link))
        {
            let Some(by) = link.program().and_then(|name| target.taken.get(name)) else {
                planned.push(link);
                continue;
            };

            // Unless it is already run by another name.
            let renamed = programs.iter().any(|p| p.link.source == link.source);

            if link.area == Area::Bin && !stow && !renamed {
                out.taken.push(Taken {
                    name: link.dest.to_string(),
                    path: link.source.clone(),
                    by: by.clone(),
                });
            }
        }

        let (bin, rest) = planned
            .into_iter()
            .partition::<Vec<_>, _>(|link| link.area == Area::Bin);

        if !stow {
            out.links.extend(bin.into_iter().cloned());
        }

        out.names = self.names(target.planned, &out.links);
        out.names.pictures = automatic.pictures.clone();

        let mut bundled = Vec::new();
        let mut unusable = Vec::new();
        let mut others = Vec::new();

        for link in rest {
            if link.kind != LinkKind::Desktop || programs.is_empty() {
                others.push(link);
                continue;
            }

            let runs = look(&link.source)?
                .map(|file| file.runs)
                .unwrap_or_default();
            let mut names = runs.iter().map(|command| out.names.exposed(command));

            match names.clone().next() {
                Some(name) if names.all(|name| out.program(name).is_some()) => {
                    if programs.iter().any(|program| program.link.dest == name) {
                        bundled.push((name.to_owned(), link));
                    } else {
                        others.push(link);
                    }
                }
                _ => unusable.push(link),
            }
        }

        let mut launchers = Vec::new();

        for Program {
            link,
            desktop,
            launch,
        } in &programs
        {
            let name = link.dest.as_str();
            let mut own = bundled
                .iter()
                .filter(|(program, _)| program == name)
                .map(|(_, link)| *link)
                .peekable();

            let has_own = own.peek().is_some();

            if !desktop.unwrap_or(*launch || (has_own && !stow)) {
                continue;
            }

            if has_own {
                out.links.extend(own.cloned());
                out.menu.insert(name.to_owned());
            } else {
                launchers.push(link);
            }
        }

        if !stow {
            out.links.extend(others.into_iter().cloned());
        }

        for link in launchers {
            let mut plan = Plan::default();
            plan.launch(link);

            if let Some(taken) = plan.links.iter().find(|link| out.has(link)) {
                out.left_out.push(format!(
                    "{} is not in the menu of applications, since something else in the package uses {}",
                    link.dest, taken.dest
                ));
                continue;
            }

            out.links.extend(plan.links);
            out.menu.insert(link.dest.to_string());
        }

        for link in unusable.into_iter().filter(|_| !stow) {
            if !out.has(link) {
                out.links.push(link.clone());
            }
        }

        // These are somewhere else if the user has chosen another one.
        let Exposure { links, names, .. } = &mut out;
        links.retain(|link| {
            link.kind != LinkKind::Icon
                || link.program().and_then(|name| names.icon(name)).is_none()
        });

        out.automatic = automatic;
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use relative_path::RelativePath;
    use terrarium::Memory;

    use super::{File, Kind, Wanted};
    use crate::format::Format;
    use crate::platform::{Arch, Host, Libc, Os, Platform};

    const HOST: Host = Host {
        os: Os::Linux,
        arch: Arch::X86_64,
        libc: Libc::Gnu,
    };

    #[test]
    fn kinds() {
        let kind = |format, executable, platform| {
            let file = File {
                format,
                executable,
                graphical: false,
                runs: vec![],
            };

            file.kind(&HOST, platform)
        };

        let program = Format::Program;
        let windows = Some(Platform::WINDOWS);

        for platform in [None, windows] {
            let kind = |format| kind(format, true, platform);
            assert_eq!(kind(program(Os::Linux, Arch::X86_64)), Ok(Kind::Link));
            assert_eq!(kind(program(Os::Windows, Arch::X86)), Ok(Kind::Wine));
            assert_eq!(kind(Format::Script), Ok(Kind::Script));
            assert!(kind(Format::Library).is_err());
            assert!(kind(Format::Other).is_err());

            let reason = kind(program(Os::Macos, Arch::Aarch64)).unwrap_err();
            assert!(reason.contains("is for aarch64-macos, not x86_64-linux"));
        }

        assert!(kind(Format::Script, false, None).is_err());

        // Something else can run it, since it was asked for.
        let arm = Platform {
            arch: Some(Arch::Aarch64),
            ..Platform::default()
        };
        let format = program(Os::Linux, Arch::Aarch64);
        assert!(kind(format.clone(), true, None).is_err());
        assert_eq!(kind(format, true, Some(arm)), Ok(Kind::Link));
    }

    #[test]
    fn wanted() {
        for (text, name, path) in [
            ("a", None, "a"),
            ("bin/a", None, "bin/a"),
            ("b=bin/a", Some("b"), "bin/a"),
            ("b=bin/a=c", Some("b"), "bin/a=c"),
            ("bin/a=c", None, "bin/a=c"),
            ("./a=c", None, "./a=c"),
            ("=a", Some(""), "a"),
            ("a=", Some("a"), ""),
        ] {
            let wanted = Wanted::parse(text);
            assert_eq!((wanted.name.as_deref(), &*wanted.path), (name, path));
        }
    }

    #[test]
    fn stays_inside() {
        let fs = Memory::new();
        fs.put("/p/a/run", b"#!/bin/sh\n").unwrap();
        fs.put("/outside", b"#!/bin/sh\n").unwrap();

        for (target, path) in [("a", "/p/b"), ("a/run", "/p/c"), ("/outside", "/p/d")] {
            fs.symlink(Path::new(target), Path::new(path)).unwrap();
        }

        let look =
            |path| File::on_disk(&fs.clone().into(), Path::new("/p"), RelativePath::new(path));

        for path in ["a/run", "b/run", "c"] {
            assert_eq!(look(path).unwrap().unwrap().format, Format::Script);
        }

        for path in ["", "a", "b", "e", "a/run/e"] {
            assert_eq!(look(path).unwrap(), None, "{path}");
        }

        for path in ["d", "../outside"] {
            let error = look(path).unwrap_err().to_string();
            assert!(error.contains("outside of the install"), "{error}");
        }
    }
}
