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
//!
//! Packages are laid out for the system that they are made for, so there are
//! other lists for those: [`LINUX`] and [`WINDOWS`].
//!
//! What files are called matters as well, which is up to [recipes][Heuristics]
//! and not to any of the strategies.
//!
//! What can't be recognized can be stowed, for the user to name what to run in
//! it.

pub(crate) mod extras;
mod flat;
mod lone;
mod prefix;
mod system;
mod windows;

use std::collections::BTreeSet;

use relative_path::{RelativePath, RelativePathBuf};

use crate::format::Format;
use crate::identify;
use crate::platform::{Host, Os, Platform, Word};
use crate::recipe::Heuristics;
use crate::tree::{NodeKind, Tree};

/// The strategies in the order they are tried.
pub const STRATEGIES: &[&dyn Strategy] = &[&prefix::Prefix, &flat::Flat, &lone::Lone];

/// Those for packages which are made for the root of a Linux system.
const LINUX: &[&dyn Strategy] = &[&system::System, &flat::Flat, &lone::Lone];

/// Those for packages which are made for Windows.
const WINDOWS: &[&dyn Strategy] = &[&windows::Windows];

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
    /// The platform to install it for.
    pub host: &'a Host,
    /// The name of the package.
    pub name: &'a str,
    /// The platform that it is for, if it is a package.
    pub package: Option<Platform>,
    pub heuristics: &'a Heuristics,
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
    /// A script which runs it by where it is. Scripts tend to look for files
    /// relative to `$0`, which would be wrong through a symbolic link.
    Wrapper,
    /// The same, for a script which runs something through Wine by itself. It
    /// is told to use the prefix of the package.
    WineWrapper,
    /// A script which runs a program for Windows through Wine.
    Wine,
    /// A desktop entry, rewritten to run the exposed program.
    Desktop,
    /// A desktop entry which is generated for a program that has none.
    Launcher,
    /// The icon of a program in the menu.
    Icon,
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
text!(LinkKind { Symlink = "symlink", Wrapper = "wrapper", WineWrapper = "wine-wrapper", Wine = "wine", Desktop = "desktop", Launcher = "launcher", Icon = "icon" });

/// The theme that every other one falls back to, where there is a directory for
/// each size that an icon has.
const THEME: &str = "icons/hicolor/";
/// What comes between the size and the name of the program that an icon is for.
const THEMED: &str = "/apps/stuva-";

/// What the icon of a program goes by in the theme.
pub fn themed_name(program: &str) -> String {
    format!("stuva-{program}")
}

/// Something to expose.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Link {
    pub area: Area,
    /// Where it is exposed, relative to the area.
    pub dest: RelativePathBuf,
    /// What is exposed, relative to the root of the install.
    pub source: RelativePathBuf,
    pub kind: LinkKind,
}

impl Link {
    /// One of the sizes of the icon that has been chosen for a program, in the
    /// theme.
    pub fn themed(program: &Self, size: &str, extension: &str) -> Self {
        let name = &program.dest;

        Self {
            area: Area::Data,
            dest: RelativePathBuf::from(format!("{THEME}{size}{THEMED}{name}.{extension}")),
            source: program.source.clone(),
            kind: LinkKind::Icon,
        }
    }

    /// Whether this is one of those in the theme.
    pub fn is_themed(&self) -> bool {
        self.kind == LinkKind::Icon && self.dest.as_str().starts_with(THEME)
    }

    /// The name of the program which this exposes, or was generated for.
    pub fn program(&self) -> Option<&str> {
        let dest = self.dest.as_str();

        match self.kind {
            _ if self.area == Area::Bin => Some(dest),
            LinkKind::Launcher => dest
                .strip_prefix("applications/")
                .and_then(|name| name.strip_suffix(".desktop")),
            // Those which are files in the package are linked to.
            LinkKind::Icon | LinkKind::Symlink => {
                let themed = || {
                    let rest = dest
                        .strip_prefix(THEME)
                        .filter(|_| self.kind == LinkKind::Icon)?;
                    Some(rest.split_once(THEMED)?.1)
                };

                let name = dest.strip_prefix("stuva/icons/").or_else(themed)?;
                name.strip_suffix(".png")
                    .or_else(|| name.strip_suffix(".svg"))
            }
            _ => None,
        }
    }
}

/// How to install an archive.
#[derive(Debug, Default, Clone)]
pub struct Plan {
    pub links: Vec<Link>,
    /// Things worth knowing about what was left out.
    pub notes: Vec<String>,
    /// What can be done about it.
    pub hints: Vec<String>,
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

    /// Add a program which is exposed to the menu of applications.
    pub fn launch(&mut self, program: &Link) {
        let Link { dest, source, .. } = program;

        let entry = RelativePathBuf::from(format!("applications/{dest}.desktop"));
        self.link(Area::Data, entry, source, LinkKind::Launcher);

        // Only programs for Windows have one bundled with them.
        if program.kind == LinkKind::Wine {
            let icon = RelativePathBuf::from(format!("stuva/icons/{dest}.png"));
            self.link(Area::Data, icon, source, LinkKind::Icon);
        }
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

    let strategies: &[&dyn Strategy] = if cx.mismatch().is_some() {
        // Even what could run here expects to be on another system.
        &[]
    } else {
        match cx.package.and_then(|package| package.os) {
            Some(Os::Linux) => LINUX,
            Some(Os::Windows) => WINDOWS,
            _ => STRATEGIES,
        }
    };

    for strategy in strategies {
        match strategy.plan(cx) {
            Ok(plan) => return Outcome::Planned(strategy.name(), plan),
            Err(reason) => rejections.push((strategy.name(), reason)),
        }
    }

    Outcome::Rejected(rejections)
}

/// What running a file would do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Runnable {
    Native,
    Script,
    /// A program for another platform.
    Foreign,
    No,
}

impl Context<'_> {
    /// Explain why a package is not for the platform to install it for, if that
    /// is so.
    fn mismatch(&self) -> Option<Remark> {
        let package = self.package?;

        let runs = |host: &Host| {
            package.os.is_none_or(|os| os == host.os)
                && package.arch.is_none_or(|arch| host.runs(arch))
        };

        if runs(self.host) {
            return None;
        }

        let hint = runs(&self.host.with(Platform::WINDOWS))
            .then(|| String::from("use --platform windows to run it through Wine"));

        Some(Remark {
            text: format!("this is a package for {package}, not {}", self.host),
            hint,
        })
    }

    /// Determine if what `path` leads to can be run.
    pub(crate) fn runnable(&self, path: &RelativePath) -> Runnable {
        match self.tree.file(path) {
            Some((format @ Format::Program(..), _)) if format.runs_on(self.host) => {
                Runnable::Native
            }
            Some((Format::Program(..), _)) => Runnable::Foreign,
            Some((Format::Script, node)) if node.executable => Runnable::Script,
            _ => Runnable::No,
        }
    }

    /// Expose a program under its own name, or that of the package if it is
    /// named after the platform it is for, like `yq_linux_amd64`. If something
    /// else has that name already it is the one of the file.
    fn expose(&self, plan: &mut Plan, path: &RelativePath, runnable: Runnable) {
        let Some(mut name) = command(path, self.name) else {
            return;
        };

        let is_taken = plan
            .links
            .iter()
            .any(|link| link.area == Area::Bin && link.dest == name.as_str());

        if is_taken && let Some(file) = path.file_name() {
            name = without_exe(file).to_owned();
        }

        self.expose_as(plan, RelativePathBuf::from(name), path, runnable);
    }

    fn expose_as(
        &self,
        plan: &mut Plan,
        name: RelativePathBuf,
        path: &RelativePath,
        runnable: Runnable,
    ) {
        let kind = match runnable {
            Runnable::Script => LinkKind::Wrapper,
            _ if self.host.os == Os::Windows => LinkKind::Wine,
            _ => LinkKind::Symlink,
        };

        plan.link(Area::Bin, name, path, kind);
    }

    /// The programs out of those that are exposed which belong in the menu of
    /// applications. Only those for Windows tell whether they do.
    pub fn graphical(&self, plan: &Plan) -> Vec<Link> {
        plan.links
            .iter()
            .filter(|link| {
                link.kind == LinkKind::Wine && !self.heuristics.is_installer(link.dest.as_str())
            })
            .filter(|link| {
                self.tree
                    .file(&link.source)
                    .is_some_and(|(_, node)| node.graphical)
            })
            .cloned()
            .collect()
    }

    /// Scripts that are named after the platform, like `linux/run.sh`. With
    /// nothing else that runs here, they are likely what does so for programs
    /// that are for another one.
    pub fn own_scripts(&self) -> Vec<&RelativePath> {
        let is_for_host = |path: &RelativePath| {
            path.as_str()
                .split(|c: char| !c.is_ascii_alphanumeric())
                .any(|word| Word::parse(word) == Some(Word::Os(self.host.os)))
        };

        let mut scripts = self
            .tree
            .iter()
            .map(|(path, _)| path)
            .filter(|path| is_for_host(path) && self.runnable(path) == Runnable::Script)
            .collect::<Vec<_>>();

        // What is meant to be used is rarely the furthest down.
        scripts.sort_by_key(|path| path.iter().count());
        scripts
    }

    /// Describe what the programs which can't be run here are for.
    fn foreign(&self) -> Option<Remark> {
        const SHOWN: usize = 4;

        let scripts = self.own_scripts();

        self.tree.iter().find_map(|(path, node)| match &node.kind {
            NodeKind::File(format @ Format::Program(os, arch)) if !format.runs_on(self.host) => {
                let mut text = format!("{path} is for {arch}-{os}, not {}", self.host);

                let hint = match (os, scripts.as_slice()) {
                    (Os::Windows, []) => Some("use --platform windows to run it through Wine"),
                    (Os::Windows, scripts) => {
                        let list = scripts
                            .iter()
                            .take(SHOWN)
                            .map(|path| path.as_str())
                            .collect::<Vec<_>>()
                            .join(", ");

                        let more = match scripts.len().saturating_sub(SHOWN) {
                            0 => String::new(),
                            n => format!(" and {n} more"),
                        };

                        text.push_str(&format!(
                            ", but there are scripts for {} that might do so: {list}{more}",
                            self.host.os
                        ));

                        Some("use --stow and --entry <path> to run one of them")
                    }
                    _ => None,
                };

                Some(Remark {
                    text,
                    hint: hint.map(str::to_owned),
                })
            }
            _ => None,
        })
    }
}

/// What to run the program at `path` by, if it is in the package `name`.
pub fn command(path: &RelativePath, name: &str) -> Option<String> {
    let stem = without_exe(path.file_name()?);
    let parsed = identify::parse(stem);

    Some(match parsed.name {
        _ if parsed.platform.is_empty() => stem.to_owned(),
        Some(name) => name,
        // Named after what it makes programs for, like `arm-none-eabi-gcc`.
        None if !parsed.extra.is_empty() => stem.to_owned(),
        None => name.to_owned(),
    })
}

/// The name of a program without the extension that those for Windows have.
pub fn without_exe(name: &str) -> &str {
    match name.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() && ext.eq_ignore_ascii_case("exe") => stem,
        _ => name,
    }
}

/// Something worth knowing about an archive that can't be installed.
#[derive(Debug)]
pub struct Remark {
    pub text: String,
    /// What can be done about it.
    pub hint: Option<String>,
}

impl From<String> for Remark {
    fn from(text: String) -> Self {
        Self { text, hint: None }
    }
}

/// Remarks about an archive that none of the strategies recognize, which might
/// help explain why.
pub fn remarks(cx: &Context<'_>) -> Vec<Remark> {
    let mut out = Vec::new();

    if let Some(reason) = cx.mismatch().or_else(|| cx.foreign()) {
        out.push(reason);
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
            .find(|(path, _)| cx.heuristics.is_source(path.as_str()))
    {
        out.push(Remark::from(format!(
            "this looks like source code, since it has a {path} and no native programs"
        )));
    }

    if let Some((path, _)) = cx
        .tree
        .iter()
        .find(|(path, node)| path.extension() == Some("app") && node.kind == NodeKind::Dir)
    {
        out.push(Remark::from(format!(
            "{path} is an application bundle for macOS, which stuva can't install yet"
        )));
    }

    out
}

#[cfg(test)]
pub(crate) mod tests;
