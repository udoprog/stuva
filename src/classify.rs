//! Telling what the files in a package are for.
//!
//! Every file gets a [`Class`] for each thing that it could be used as, which
//! has a priority. These come from what decides what is exposed: the links that
//! a strategy planned, what the user has named, and the candidates
//! for icons. Only then is it picked which of them are used, in
//! [`Classes::pick`].
//!
//! Priorities can be compared within a [`Kind`], but not between them.

pub mod chosen;

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io::Read;
use std::path::{Path, PathBuf};

use because::Context as _;
use relative_path::{RelativePath, RelativePathBuf};

use clap::ValueEnum;
use serde::{Deserialize, Serialize};

use self::chosen::{Applied, Candidate};
use crate::archive::Selection;
use crate::entry::Exposure;
use crate::error::{Error, Message, Result};
use crate::exe;
use crate::expose::{has_icon, program_name};
use crate::format::Format;
use crate::fs::Filesystem;
use crate::icon::find::{self, CLASSIFIED, Wanted, is_image};
use crate::icon::{self, Image};
use crate::platform::Os;
use crate::strategy::extras::{Extra, recognize};
use crate::strategy::{self, Area, Link, LinkKind, Runnable};
use crate::tree::{NodeKind, Tree};

/// What the user has decided on.
const CHOSEN: u32 = 200;
/// What a strategy came up with.
const PLANNED: u32 = 100;
// What is only used if the user says so, starting with what is the most likely
// to be of use.
const LEFT_OUT: u32 = 50;
const SCRIPT: u32 = 40;
const CHORE: u32 = 20;
const INTERNAL: u32 = 10;

/// How large a program can be for it to be looked through for icons that are only
/// listed, since all of it has to be read.
const MAX_PROGRAM: u64 = 256 * 1024 * 1024;

const FOUND: &str = "found by stuva";

/// What a file can be used as.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, ValueEnum, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    /// Something to run.
    Entry,
    /// The icon of a program in the menu.
    Icon,
    /// A desktop entry.
    Desktop,
    /// A part of an icon theme, which programs and desktop entries find by its
    /// name.
    Theme,
    /// A manual page.
    Man,
    /// Completions for a shell.
    Completion,
    /// Nothing at all, which only the user can say.
    None,
}

impl Kind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Entry => "entry",
            Self::Icon => "icon",
            Self::Desktop => "desktop",
            Self::Theme => "theme",
            Self::Man => "man",
            Self::Completion => "completion",
            Self::None => "none",
        }
    }

    /// What something that is planned is exposed as, unless it is generated.
    fn of(link: &Link) -> Option<Self> {
        match (link.area, link.kind) {
            (Area::Bin, _) => Some(Self::Entry),
            (_, LinkKind::Desktop) => Some(Self::Desktop),
            (_, LinkKind::Symlink) => match link.dest.iter().next()? {
                "man" => Some(Self::Man),
                "icons" => Some(Self::Theme),
                "bash-completion" | "fish" | "zsh" => Some(Self::Completion),
                _ => None,
            },
            _ => None,
        }
    }
}

/// Something that a file could be used as.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Class {
    pub path: RelativePathBuf,
    pub kind: Kind,
    /// Which one of the icons in the file it is, if that is a program.
    pub icon: Option<String>,
    /// What the program that it is for is run by, if it is for one.
    pub program: Option<String>,
    /// The highest is used where there only can be one.
    pub priority: u32,
    /// Why it has that priority.
    pub why: String,
    pub used: bool,
}

/// What to classify.
pub struct Subject<'a> {
    /// The name of the package, if it is known.
    pub name: &'a str,
    pub tree: &'a Tree,
    pub strategy: &'a strategy::Context<'a>,
    /// What is exposed once the user has had their say about it.
    pub exposure: &'a Exposure,
}

impl<'a> Subject<'a> {
    /// What the menu runs for a desktop entry. One that runs something which is
    /// not exposed is left out.
    fn run_by(&self, entry: &RelativePath) -> Option<&'a str> {
        let (_, node) = self.tree.file(entry)?;
        let exposure = self.exposure;

        let mut runs = node
            .runs
            .iter()
            .map(|run| exposure.names.exposed(program_name(run)))
            .map(|name| exposure.program(name));

        let first = runs.next()??;
        runs.all(|run| run.is_some()).then(|| first.dest.as_str())
    }
}

/// Where the files which are classified are.
pub enum Files<'a> {
    Archive(Selection, &'a Path),
    /// In the directory of an install.
    Installed(&'a Path),
}

/// Every class of the files in a package, ordered by what they are.
#[derive(Debug, Default)]
pub struct Classes {
    pub all: Vec<Class>,
    /// The desktop entries which have an icon.
    with_icon: BTreeSet<RelativePathBuf>,
}

impl Classes {
    /// Determine everything that the files in a package could be used as, and
    /// pick what is.
    pub fn new(fs: &dyn Filesystem, files: &Files<'_>, subject: &Subject<'_>) -> Result<Self> {
        let mut out = Self::default();
        out.planned(subject);
        out.left_out(subject);
        out.icons(fs, files, subject)?;
        out.pick(subject);
        Ok(out)
    }

    fn push(
        &mut self,
        path: &RelativePath,
        kind: Kind,
        program: Option<&str>,
        priority: u32,
        why: &str,
    ) {
        self.all.push(Class {
            path: path.to_owned(),
            kind,
            icon: None,
            program: program.map(str::to_owned),
            priority,
            why: why.to_owned(),
            used: false,
        });
    }

    fn planned(&mut self, subject: &Subject<'_>) {
        let exposure = subject.exposure;

        let Applied {
            candidates,
            pictures,
            ..
        } = &exposure.automatic;

        let is_planned = |link: &Link| {
            candidates
                .iter()
                .map(|candidate| &candidate.link)
                .any(|l| (l.area, &l.dest, &l.source) == (link.area, &link.dest, &link.source))
        };

        let chosen = exposure
            .links
            .iter()
            .filter(|link| link.area == Area::Bin && !is_planned(link));

        let chosen = chosen.map(|link| (link, CHOSEN, "chosen by you"));

        let found = candidates.iter().map(
            |Candidate {
                 link,
                 priority,
                 chosen,
             }| (link, *priority, if *chosen { CLASSIFIED } else { FOUND }),
        );

        for (link, priority, why) in chosen.chain(found) {
            if let Some(kind) = Kind::of(link) {
                let program = (kind == Kind::Entry).then_some(link.dest.as_str());
                self.push(&link.source, kind, program, priority, why);
            }
        }

        for path in &pictures.none {
            self.push(path, Kind::None, None, 0, CLASSIFIED);
        }
    }

    /// What is recognized, but not planned to be exposed.
    fn left_out(&mut self, subject: &Subject<'_>) {
        let Subject {
            tree,
            strategy,
            exposure,
            ..
        } = *subject;

        let heuristics = strategy.heuristics;

        // Other names for the same file do not count.
        let known = self
            .all
            .iter()
            .filter_map(|class| tree.resolve(&class.path))
            .collect::<BTreeSet<_>>();

        for (path, node) in tree.iter() {
            let NodeKind::File(format) = &node.kind else {
                continue;
            };

            if known.contains(path) {
                continue;
            }

            let name = path.file_name().unwrap_or_default();
            let runnable = strategy.runnable(path);

            if matches!(runnable, Runnable::Native | Runnable::Script) {
                let (priority, why) = if heuristics.is_internal(name) {
                    (INTERNAL, "only used internally")
                } else if heuristics.is_vendored(path) {
                    (INTERNAL, "belongs to something else")
                } else if heuristics.is_installer(name) {
                    (CHORE, "looks like it installs, updates or reports crashes")
                } else if runnable == Runnable::Script {
                    (SCRIPT, "a script which is not picked on its own")
                } else {
                    (LEFT_OUT, "a program which is not picked on its own")
                };

                self.push(path, Kind::Entry, None, priority, why);
                continue;
            }

            if heuristics.is_vendored(path) {
                continue;
            }

            let elsewhere = "not where it is looked for";

            if *format == Format::Other && !node.runs.is_empty() {
                self.push(path, Kind::Desktop, None, LEFT_OUT, elsewhere);
                continue;
            }

            match recognize(path, format, heuristics) {
                Some(Extra::Man(_)) => self.push(path, Kind::Man, None, LEFT_OUT, elsewhere),
                Some(Extra::Completion(command, _)) => {
                    let why = match exposure.program(&command) {
                        Some(_) => elsewhere.to_owned(),
                        None => format!("completes {command}, which is not exposed"),
                    };

                    self.push(path, Kind::Completion, None, LEFT_OUT, &why);
                }
                None => {}
            }
        }
    }

    /// Every icon that there is for each program, in the same way as when they
    /// are exposed. What turns out to be damaged is left out.
    fn icons(
        &mut self,
        fs: &dyn Filesystem,
        files: &Files<'_>,
        subject: &Subject<'_>,
    ) -> Result<()> {
        let Subject {
            name,
            tree,
            exposure,
            strategy,
        } = *subject;

        let programs = exposure
            .links
            .iter()
            .filter(|link| link.area == Area::Bin)
            .collect::<Vec<_>>();

        let mut wanted = programs
            .iter()
            .map(|link| Wanted {
                command: link.dest.as_str(),
                program: &link.source,
                package: name,
                pictures: &exposure.automatic.pictures,
            })
            .collect::<Vec<_>>();

        // There still are those which are for the package.
        if wanted.is_empty() {
            wanted.push(Wanted {
                command: "",
                program: RelativePath::new(""),
                package: name,
                pictures: &exposure.automatic.pictures,
            });
        }

        let images = tree
            .iter()
            .map(|(path, _)| path)
            .filter(|path| is_image(path) && wanted.iter().any(|w| find::is_likely(path, w)))
            .map(RelativePath::to_owned)
            .collect::<BTreeSet<_>>();

        let windows = programs
            .iter()
            .filter(|link| link.kind == LinkKind::Wine)
            .map(|link| link.source.clone())
            .collect::<BTreeSet<_>>();

        // The icons in other programs can be chosen as well.
        let others = tree.iter().filter(|(path, node)| {
            matches!(node.kind, NodeKind::File(Format::Program(Os::Windows, _)))
                && node.size <= MAX_PROGRAM
                && !strategy.heuristics.is_vendored(path)
                && !exposure.automatic.pictures.none.contains(*path)
        });

        let windows = others
            .map(|(path, _)| path.to_owned())
            .chain(windows)
            .collect::<BTreeSet<_>>();

        let entries = exposure
            .links
            .iter()
            .filter(|link| link.kind == LinkKind::Desktop)
            .map(|link| link.source.clone())
            .collect::<BTreeSet<_>>();

        let mut paths = images.clone();
        paths.extend(windows.iter().chain(&entries).cloned());

        let mut heads = HashMap::new();
        let mut bundled = BTreeMap::new();

        files.read(fs, tree, &paths, &mut |path, data| {
            if images.contains(path) {
                let head = data.iter().take(find::HEAD as usize).copied().collect();

                if Image::parse(data).is_ok() {
                    heads.insert(path.to_owned(), head);
                }
            } else if windows.contains(path) {
                bundled.insert(path.to_owned(), exe::icons(&data));
            } else if has_icon(&String::from_utf8_lossy(&data)) {
                self.with_icon.insert(path.to_owned());
            }
        })?;

        for (path, icons) in bundled {
            let programs = programs
                .iter()
                .filter(|link| link.kind == LinkKind::Wine && link.source == path)
                .map(|link| link.dest.as_str())
                .collect::<Vec<_>>();

            for icon in icons {
                let mut push = |program, priority, why: &str| {
                    self.push(&path, Kind::Icon, program, priority, why);

                    if let Some(class) = self.all.last_mut() {
                        class.icon = Some(icon.name.clone());
                    }
                };

                if icon.is_main && !programs.is_empty() {
                    for program in &programs {
                        push(Some(program), find::BUNDLED, "bundled with the program");
                    }
                } else {
                    // Not for any program, so that it is never picked.
                    let why = format!("{}x{}, for --icon to pick", icon.width, icon.height);
                    push(None, LEFT_OUT, &why);
                }
            }
        }

        for path in &self.with_icon.clone() {
            if let Some(program) = subject.run_by(path) {
                let why = "named by the desktop entry";
                self.push(path, Kind::Icon, Some(program), find::BUNDLED, why);
            }
        }

        for wanted in &wanted {
            let program = Some(wanted.command).filter(|command| !command.is_empty());
            let head = |path: &RelativePath| heads.get(path).cloned();

            for found in find::candidates(&images, wanted, &head) {
                let (priority, why) = (found.priority, found.why());
                self.push(&found.path, Kind::Icon, program, priority, why);
            }
        }

        Ok(())
    }

    /// Pick what is used, going by what is exposed.
    fn pick(&mut self, subject: &Subject<'_>) {
        let exposure = subject.exposure;
        let mut exposed = BTreeSet::new();
        // The programs which are in the menu, along with the desktop entry if
        // that names an icon.
        let mut in_menu = BTreeSet::new();

        for link in &exposure.links {
            match link.kind {
                LinkKind::Launcher => in_menu.extend(link.program().map(|name| (name, None))),
                LinkKind::Desktop => {
                    if let Some(program) = subject.run_by(&link.source) {
                        let own = self.with_icon.get(&link.source);
                        in_menu.insert((program, own.map(|path| path.as_relative_path())));
                    }
                }
                _ => {}
            }

            if let Some(kind) = Kind::of(link) {
                let program = (kind == Kind::Entry).then_some(link.dest.as_str());
                exposed.insert((kind, &*link.source, program));
            }
        }

        in_menu.retain(|(program, _)| exposure.names.icon(program).is_none());
        let chosen = &exposure.automatic.pictures.icons;

        let icons = in_menu
            .into_iter()
            .filter_map(|(program, own)| {
                let icons = self.all.iter().enumerate().filter(|(_, class)| {
                    class.kind == Kind::Icon
                        && class.program.as_deref() == Some(program)
                        && (own == Some(&class.path) || !self.with_icon.contains(&class.path))
                });

                let best = icons.max_by_key(|(_, class)| {
                    let is_chosen = chosen.contains_key(&class.path);
                    let is_own = own == Some(&class.path);
                    (class.priority, is_chosen, is_own, Reverse(&class.path))
                });

                best.map(|(index, _)| index)
            })
            .collect::<BTreeSet<_>>();

        for (index, class) in self.all.iter_mut().enumerate() {
            class.used = match class.kind {
                Kind::Icon => icons.contains(&index),
                kind => exposed.contains(&(kind, &*class.path, class.program.as_deref())),
            };
        }

        self.all.sort_by(|a, b| {
            let key = |class: &Class| (class.kind, Reverse(class.used), Reverse(class.priority));
            (key(a), &a.path, &a.program).cmp(&(key(b), &b.path, &b.program))
        });
    }
}

impl Files<'_> {
    /// Read each file of `paths`, in any order. Images are only read as far as
    /// to tell that they are too large.
    fn read(
        &self,
        fs: &dyn Filesystem,
        tree: &Tree,
        paths: &BTreeSet<RelativePathBuf>,
        found: &mut dyn FnMut(&RelativePath, Vec<u8>),
    ) -> Result<()> {
        if paths.is_empty() {
            return Ok(());
        }

        let limit = |path: &RelativePath| match is_image(path) {
            true => icon::MAX_SIZE + 1,
            false => u64::MAX,
        };

        match *self {
            Self::Installed(dir) => {
                for path in paths.iter().filter(|path| tree.file(path).is_some()) {
                    let full = path.to_path(dir);
                    let mut data = Vec::new();

                    fs.open(&full)
                        .and_then(|file| file.take(limit(path)).read_to_end(&mut data))
                        .with_context(|| Message::Reading { path: full })?;

                    found(path, data);
                }
            }
            Self::Archive(selection, archive) => {
                // Several links can lead to the same file.
                let mut entries = HashMap::<_, Vec<_>>::new();

                for path in paths {
                    if let Some((_, node)) = tree.file(path) {
                        entries.entry(node.index).or_default().push(path);
                    }
                }

                let mut index = 0;

                selection.read(fs, archive, &mut |entry| {
                    let at = index;
                    index += 1;

                    let Some(paths) = entries.get(&at) else {
                        return Ok(());
                    };

                    let limit = paths.iter().map(|path| limit(path)).max();
                    let mut data = Vec::new();

                    entry
                        .reader()
                        .take(limit.unwrap_or_default())
                        .read_to_end(&mut data)
                        .with_context(|| Message::Reading {
                            path: PathBuf::from(entry.name().0),
                        })?;

                    for path in paths {
                        found(path, data.clone());
                    }

                    Ok::<_, Error>(())
                })?;
            }
        }

        Ok(())
    }
}
