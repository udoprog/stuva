//! Deciding how an archive is installed.
//!
//! Archives are always unpacked as they are into a directory of their own, so
//! that whatever is in them finds its libraries and data where it expects to.
//! A strategy only decides which parts of it are exposed to the rest of the
//! system, and as what.
//!
//! Strategies are tried in the order of [`STRATEGIES`], and the first one to
//! recognize the structure of an archive is used. To support another type of
//! project, implement [`Strategy`] and add it to the list.

mod extras;
mod flat;
mod lone;
mod prefix;

use std::collections::BTreeSet;

use relative_path::{RelativePath, RelativePathBuf};

use crate::format::Format;
use crate::identify;
use crate::platform::Host;
use crate::tree::{NodeKind, Tree};

/// The strategies in the order they are tried.
pub const STRATEGIES: &[&dyn Strategy] = &[&prefix::Prefix, &flat::Flat, &lone::Lone];

/// Where a strategy does not apply, and why.
pub type Rejection = String;

/// Recognizes a type of archive, and how to install it.
pub trait Strategy: Sync {
    /// A short name for the strategy.
    fn name(&self) -> &'static str;

    /// Plan what to expose, or explain why the strategy does not apply.
    fn plan(&self, cx: &Context<'_>) -> Result<Plan, Rejection>;
}

/// What a strategy has to go by.
pub struct Context<'a> {
    pub tree: &'a Tree,
    pub host: &'a Host,
    /// The name of the project.
    pub name: &'a str,
}

/// A directory which things are exposed in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Area {
    /// Programs, which is `~/.local/bin`.
    Bin,
    /// Everything else, which is `~/.local/share`.
    Data,
}

/// How something is exposed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinkKind {
    /// A symbolic link to it.
    Symlink,
    /// A script which runs it by its real path. Scripts tend to look for files
    /// relative to `$0`, which would be wrong through a symbolic link.
    Wrapper,
    /// A desktop entry, rewritten to run the exposed program.
    Desktop,
}

macro_rules! text {
    ($ty:ident { $($variant:ident = $text:literal),* $(,)? }) => {
        impl $ty {
            /// How this is stored in the database.
            pub fn as_str(&self) -> &'static str {
                match self {
                    $(Self::$variant => $text,)*
                }
            }

            /// The inverse of [`Self::as_str`].
            pub fn from_text(text: &str) -> Option<Self> {
                match text {
                    $($text => Some(Self::$variant),)*
                    _ => None,
                }
            }
        }
    };
}

text!(Area { Bin = "bin", Data = "data" });
text!(LinkKind { Symlink = "symlink", Wrapper = "wrapper", Desktop = "desktop" });

/// Something to expose.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Link {
    pub area: Area,
    /// Where it is exposed, relative to the area.
    pub dest: RelativePathBuf,
    /// What is exposed, relative to the root of the package.
    pub source: RelativePathBuf,
    pub kind: LinkKind,
}

/// How to install an archive.
#[derive(Debug, Default, Clone)]
pub struct Plan {
    pub links: Vec<Link>,
    /// Things worth knowing about what was left out.
    pub notes: Vec<String>,
}

impl Plan {
    /// Expose something, unless something else already is in the same place.
    fn link(&mut self, area: Area, dest: RelativePathBuf, source: &RelativePath, kind: LinkKind) {
        if self.links.iter().any(|l| l.area == area && l.dest == dest) {
            return;
        }

        self.links.push(Link {
            area,
            dest,
            source: source.to_owned(),
            kind,
        });
    }

    /// The names of the programs which are exposed.
    pub fn commands(&self) -> BTreeSet<&str> {
        self.links
            .iter()
            .filter(|l| l.area == Area::Bin)
            .map(|l| l.dest.as_str())
            .collect()
    }
}

/// The outcome of trying every strategy.
pub enum Outcome {
    Planned(&'static str, Plan),
    /// No strategy applies, with the reason that each gave.
    Rejected(Vec<(&'static str, Rejection)>),
}

/// Find the strategy to install an archive with.
pub fn decide(cx: &Context<'_>) -> Outcome {
    let mut rejections = Vec::new();

    for strategy in STRATEGIES {
        match strategy.plan(cx) {
            Ok(plan) => return Outcome::Planned(strategy.name(), plan),
            Err(reason) => rejections.push((strategy.name(), reason)),
        }
    }

    Outcome::Rejected(rejections)
}

/// What running a file would do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Runnable {
    Native,
    Script,
    /// A program for another platform.
    Foreign,
    No,
}

impl Context<'_> {
    /// Determine if what `path` leads to can be run.
    fn runnable(&self, path: &RelativePath) -> Runnable {
        match self.tree.file(path) {
            Some((format @ Format::Program(..), _)) if format.runs_on(self.host) => {
                Runnable::Native
            }
            Some((Format::Program(..), _)) => Runnable::Foreign,
            Some((Format::Script, node)) if node.executable => Runnable::Script,
            _ => Runnable::No,
        }
    }

    /// Expose a program under its own name, or that of the project if it is
    /// named after the platform it is for, like `yq_linux_amd64`.
    fn expose(&self, plan: &mut Plan, path: &RelativePath, runnable: Runnable) {
        let Some(file_name) = path.file_name() else {
            return;
        };

        let parsed = identify::parse(file_name);

        let name = if parsed.platform.is_empty() {
            file_name.to_owned()
        } else {
            parsed.name.unwrap_or_else(|| self.name.to_owned())
        };

        let kind = match runnable {
            Runnable::Script => LinkKind::Wrapper,
            _ => LinkKind::Symlink,
        };

        plan.link(Area::Bin, RelativePathBuf::from(name), path, kind);
    }

    /// Describe what the programs which can't be run here are for.
    fn foreign(&self) -> Option<String> {
        self.tree.iter().find_map(|(path, node)| match &node.kind {
            NodeKind::File(format @ Format::Program(os, arch)) if !format.runs_on(self.host) => {
                Some(format!("{path} is for {arch}-{os}, not {}", self.host))
            }
            _ => None,
        })
    }
}

/// Programs which are only of use to the project they come with.
fn is_helper(name: &str) -> bool {
    matches!(
        name,
        "chrome-sandbox" | "chrome_crashpad_handler" | "crashpad_handler" | "crashpad-handler"
    )
}

/// Remarks about an archive that none of the strategies recognize, which might
/// help explain why.
pub fn remarks(cx: &Context<'_>) -> Vec<String> {
    const SOURCE: &[&str] = &[
        "CMakeLists.txt",
        "Cargo.toml",
        "Makefile",
        "build.zig",
        "configure",
        "go.mod",
        "meson.build",
        "package.json",
        "pyproject.toml",
        "setup.py",
    ];

    let mut out = Vec::new();

    if let Some(foreign) = cx.foreign() {
        out.push(foreign);
    }

    let root = RelativePath::new("");

    let native = cx
        .tree
        .iter()
        .any(|(_, node)| matches!(node.kind, NodeKind::File(Format::Program(..))));

    if !native
        && let Some((path, _)) = cx
            .tree
            .children(root)
            .find(|(path, _)| SOURCE.contains(&path.as_str()))
    {
        out.push(format!(
            "this looks like source code, since it has a {path} and no native programs"
        ));
    }

    if let Some((path, _)) = cx
        .tree
        .iter()
        .find(|(path, node)| path.extension() == Some("app") && node.kind == NodeKind::Dir)
    {
        out.push(format!(
            "{path} is an application bundle for macOS, which stuva can't install yet"
        ));
    }

    out
}

#[cfg(test)]
mod tests;
