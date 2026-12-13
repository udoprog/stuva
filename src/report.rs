//! Describing archives, and what could and could not be determined about them.

use std::collections::BTreeMap;
use std::fmt::Write;
use std::slice;

use crate::classify::chosen::{Classification, Classified, Unused};
use crate::classify::{Class, Classes, Kind};
use crate::db::Install;
use crate::dirs::Dirs;
use crate::entry::Exposure;
use crate::format::Format;
use crate::hint::Hints;
use crate::identify::{Found, Identity};
use crate::kept;
use crate::platform::Host;
use crate::strategy::{self, Context, LinkKind, Outcome};
use crate::tree::{Node, NodeKind, Tree};
use crate::ui::{bytes, sanitize};

/// How many lines of the structure to show.
const MAX_LINES: usize = 60;
/// Directories with more than this in them are summarized, unless they are at
/// the root.
const MAX_CHILDREN: usize = 12;
/// How many levels of directories are shown.
const MAX_DEPTH: usize = 4;
/// How many files of each class are shown.
const MAX_CLASS: usize = 12;
/// How many of the programs that something is for are named.
const MAX_PROGRAMS: usize = 4;

/// What is known about the recipes for an archive, by their names.
#[derive(Default)]
pub struct Recipes {
    /// The one which is used, and what it says that it is for.
    pub used: Option<(String, String)>,
    /// What that one keeps when switching between installs.
    pub keep: Vec<String>,
    pub matched: Vec<String>,
    /// Those of which only some matches, and why the rest does not.
    pub close: Vec<(String, String)>,
}

/// Everything there is to know about an archive before installing it.
pub struct Inspection {
    pub file: String,
    /// The platform to install it for.
    pub target: Host,
    pub tree: Tree,
    pub identity: Identity,
    pub recipes: Recipes,
    pub outcome: Outcome,
    /// Whether it is only unpacked, so that it does not matter if there is a
    /// strategy for it.
    pub stow: bool,
    /// What is exposed once the user has had their say about it.
    pub exposure: Exposure,
    /// What its files are for, if that has been looked into.
    pub classes: Option<Classes>,
}

impl Inspection {
    /// Whether everything that is needed regardless of what is exposed is
    /// known.
    pub fn is_complete(&self) -> bool {
        self.identity.name.is_some()
            && self.identity.version.is_some()
            && self.tree.rejected.is_empty()
    }

    /// Whether everything needed to install the archive is known.
    pub fn is_installable(&self) -> bool {
        self.is_complete() && (self.stow || matches!(self.outcome, Outcome::Planned(..)))
    }

    /// Describe the archive to the user. Text from the archive is made safe to
    /// print.
    pub fn describe(&self, dirs: &Dirs) -> String {
        let mut out = String::new();
        // Writing to a string does not fail.
        _ = self.write(&mut out, dirs);
        out
    }

    fn write(&self, out: &mut String, dirs: &Dirs) -> core::fmt::Result {
        writeln!(out, "{}", sanitize(&self.file))?;

        let found = |out: &mut String, what: &str, found: &Option<Found>| match found {
            Some(found) => writeln!(out, "  {what:<10}{} (from {})", found.value, found.from),
            None => writeln!(out, "  {what:<10}could not be determined"),
        };

        found(out, "name", &self.identity.name)?;
        found(out, "version", &self.identity.version)?;

        if self.identity.platform.is_empty() {
            writeln!(out, "  {:<10}not mentioned", "platform")?;
        } else {
            writeln!(out, "  {:<10}{}", "platform", self.identity.platform)?;
        }

        let Recipes {
            used,
            keep,
            matched,
            close,
        } = &self.recipes;

        if let Some((name, description)) = used {
            writeln!(out, "  {:<10}{name} ({})", "recipe", sanitize(description))?;
        }

        if !keep.is_empty() {
            writeln!(out, "  {:<10}{}", "keeps", sanitize(&keep.join(", ")))?;
        }

        let mut notes = Vec::from_iter(self.tree.note());

        match &self.outcome {
            _ if self.stow => {
                writeln!(out, "  {:<10}none, since it is only stowed", "strategy")?;
                exposes(out, dirs, &self.exposure, "exposes")?;
            }
            Outcome::Planned(strategy, plan) => {
                writeln!(out, "  {:<10}{strategy}", "strategy")?;
                exposes(out, dirs, &self.exposure, "exposes")?;

                notes.extend(plan.notes.iter().chain(&plan.advice).cloned());
            }
            Outcome::Rejected(reasons) => {
                writeln!(out, "  {:<10}none of them apply", "strategy")?;

                if !reasons.is_empty() {
                    writeln!(out, "\nstrategies which were tried:")?;
                }

                for (strategy, reason) in reasons {
                    writeln!(out, "  {strategy:<8}{}", sanitize(reason))?;
                }

                let name = self.identity.name.as_ref().map(|name| name.value.as_str());

                let remarks = strategy::remarks(&Context {
                    tree: &self.tree,
                    host: &self.target,
                    name: name.unwrap_or_default(),
                    recipe: None,
                    package: self.identity.package(),
                });

                if !remarks.is_empty() {
                    writeln!(out, "\nremarks:")?;

                    for remark in remarks {
                        writeln!(out, "  {}", sanitize(&remark))?;
                    }
                }
            }
        }

        if !notes.is_empty() {
            writeln!(out, "\nnotes:")?;

            for note in notes {
                writeln!(out, "  {}", sanitize(&note))?;
            }
        }

        if !matched.is_empty() || !close.is_empty() {
            writeln!(out, "\nrecipes:")?;

            for name in matched {
                let used = used.as_ref().is_some_and(|(used, _)| used == name);
                let used = if used { "is used" } else { "is not used" };
                writeln!(out, "  {name} matches, and {used}")?;
            }

            for (name, reason) in close {
                writeln!(out, "  {name} does not match: {}", sanitize(reason))?;
            }
        }

        if !self.tree.rejected.is_empty() {
            writeln!(out, "\nentries which can't be unpacked:")?;

            for (name, reason) in self.tree.rejected.iter().take(MAX_CHILDREN) {
                writeln!(out, "  {}: {reason}", sanitize(name))?;
            }

            if let Some(more @ 1..) = self.tree.rejected.len().checked_sub(MAX_CHILDREN) {
                writeln!(out, "  … and {more} more")?;
            }
        }

        if let Some(classes) = &self.classes {
            write_classes(out, classes)?;
        }

        write_structure(out, &self.tree)?;

        if self.identity.name.is_none() || self.identity.version.is_none() {
            let name = self.identity.name.as_ref();
            let name = name.map_or("<name>", |name| name.value.as_str());
            writeln!(
                out,
                "\nuse --as {name}@<version> to tell what could not be determined"
            )?;
        } else if self.is_complete() && !self.is_installable() {
            writeln!(
                out,
                "\nuse --stow to only unpack it, and --entry or `stuva entry add` to name what to run in it"
            )?;
        }

        Ok(())
    }
}

/// Describe what is in an install, and what it is used as.
pub fn installed(
    install: &Install,
    tree: &Tree,
    exposure: &Exposure,
    classes: &Classes,
    classified: &Classified,
    dirs: &Dirs,
) -> String {
    let mut out = String::new();

    let mut write = || {
        let Install { name, version, .. } = install;

        // What another install exposes is not changed by looking at this one.
        let what = if install.active {
            writeln!(out, "{name} {version}, which is installed")?;
            "exposes"
        } else {
            writeln!(out, "{name} {version}, which is installed but not in use")?;
            "would expose"
        };

        exposes(&mut out, dirs, exposure, what)?;
        write_classes(&mut out, classes)?;
        write_structure(&mut out, tree)?;

        let mut hints = Hints::default();
        hints.classify(name, "<PATH>");
        hints.reset_classes(name, classified);
        hints.write(&mut out)
    };

    // Writing to a string does not fail.
    _ = write();
    out
}

/// Describe what the files at `path` in an install are used as.
pub fn classes_at(
    install: &Install,
    exposure: &Exposure,
    classes: &Classes,
    classified: &Classified,
    path: &str,
) -> String {
    let mut out = String::new();

    let mut write = || {
        let Install { name, version, .. } = install;
        writeln!(out, "{} in {name} {version}", sanitize(path))?;

        let of = [path.to_owned()];

        // What has been decided for something else can be about it as well.
        let is_about = |c: &Classification| {
            kept::covers(&of, &c.path) || kept::covers(slice::from_ref(&c.path), path)
        };

        for classification in classified.iter().filter(|c| is_about(c)) {
            let of = sanitize(&classification.path);
            writeln!(out, "  {of} as {}, as chosen", classification.describe())?;
        }

        for unused in &exposure.automatic.unused {
            if is_about(&unused.classification) {
                let reason = sanitize(&unused.reason);
                writeln!(out, "  which makes no difference, since {reason}")?;
            }
        }

        if classes.all.is_empty() {
            writeln!(out, "\nit is not used as anything")?;
        }

        write_classes(&mut out, classes)?;

        let mut hints = Hints::default();
        hints.classify(name, path);

        if classified.get(path).is_some() {
            hints.reset_class(name, path);
        }

        hints.write(&mut out)
    };

    // Writing to a string does not fail.
    _ = write();
    out
}

fn exposes(out: &mut String, dirs: &Dirs, exposure: &Exposure, what: &str) -> core::fmt::Result {
    let Exposure { links, missing, .. } = exposure;

    if links.is_empty() {
        writeln!(out, "\n{what} nothing")?;
    } else {
        writeln!(out, "\n{what}:")?;
    }

    for link in links {
        let path = link.dest.to_path(dirs.area(link.area));

        writeln!(
            out,
            "  {} {} {}",
            sanitize(&path.to_string_lossy()),
            how(link.kind),
            sanitize(link.source.as_str())
        )?;
    }

    if !missing.is_empty() {
        writeln!(out, "\nentrypoints which would disappear:")?;

        for missing in missing {
            writeln!(out, "  {}: {}", missing.name, sanitize(&missing.reason))?;
        }
    }

    if !exposure.automatic.unused.is_empty() {
        writeln!(out, "\nclassified by you, without a use for it:")?;

        for Unused {
            classification,
            reason,
            ..
        } in &exposure.automatic.unused
        {
            let what = classification.describe();
            let path = sanitize(&classification.path);
            writeln!(out, "  {path} as {what}: {}", sanitize(reason))?;
        }
    }

    Ok(())
}

/// What files are used as, or could be, where those which only differ in what
/// program they are for share a line.
fn write_classes(out: &mut String, classes: &Classes) -> core::fmt::Result {
    if classes.all.is_empty() {
        return Ok(());
    }

    writeln!(out, "\nclasses with their priorities, where * is used:")?;

    let same = |a: &Class, b: &Class| {
        (a.kind, a.used, a.priority, &a.path, &a.icon, &a.why)
            == (b.kind, b.used, b.priority, &b.path, &b.icon, &b.why)
    };

    for kind in classes.all.chunk_by(|a, b| a.kind == b.kind) {
        let lines = kind.chunk_by(same).collect::<Vec<_>>();

        for line in lines.iter().take(MAX_CLASS) {
            let Some(class) = line.first() else {
                continue;
            };

            let programs = line
                .iter()
                .filter_map(|class| class.program.as_deref())
                .collect::<Vec<_>>();

            // There is nothing to compare it to.
            let priority = match class.kind {
                Kind::None => String::from("-"),
                _ => class.priority.to_string(),
            };

            write!(
                out,
                "  {} {:<10} {priority:>7}  {}",
                if class.used { '*' } else { ' ' },
                class.kind.as_str(),
                sanitize(class.path.as_str()),
            )?;

            if let Some(icon) = &class.icon {
                write!(out, "#{}", sanitize(icon))?;
            }

            if !programs.is_empty() {
                let shown = programs.iter().take(MAX_PROGRAMS).copied();
                let shown = shown.collect::<Vec<_>>().join(", ");
                write!(out, " for {}", sanitize(&shown))?;

                if let Some(more @ 1..) = programs.len().checked_sub(MAX_PROGRAMS) {
                    write!(out, " and {more} more")?;
                }
            }

            writeln!(out, ", {}", sanitize(&class.why))?;
        }

        if let (Some(more @ 1..), Some(class)) = (lines.len().checked_sub(MAX_CLASS), kind.first())
        {
            writeln!(
                out,
                "    {:<10}          … and {more} more",
                class.kind.as_str()
            )?;
        }
    }

    Ok(())
}

fn write_structure(out: &mut String, tree: &Tree) -> core::fmt::Result {
    write!(
        out,
        "\nstructure, {} entries of {}",
        tree.len(),
        bytes(tree.size())
    )?;

    if tree.root.as_str().is_empty() {
        writeln!(out, ":")?;
    } else {
        writeln!(out, " inside of {}:", sanitize(tree.root.as_str()))?;
    }

    for line in structure(tree) {
        writeln!(out, "  {line}")?;
    }

    Ok(())
}

/// What is exposed does with what it comes from.
pub fn how(kind: LinkKind) -> &'static str {
    match kind {
        LinkKind::Symlink => "links to",
        LinkKind::Wrapper | LinkKind::WineWrapper => "runs",
        LinkKind::Wine => "uses Wine to run",
        LinkKind::Desktop => "adapted from",
        LinkKind::Launcher => "starts",
        LinkKind::Icon => "is the icon of",
    }
}

/// A directory, with its parts by name.
#[derive(Default)]
struct Dir<'a> {
    parts: BTreeMap<&'a str, Dir<'a>>,
    node: Option<&'a Node>,
    /// The number of files in it, including those in other directories.
    files: usize,
    size: u64,
}

fn structure(tree: &Tree) -> Vec<String> {
    let mut root = Dir::default();

    for (path, node) in tree.iter() {
        let mut dir = &mut root;
        let file = node.kind != NodeKind::Dir;

        for part in path.iter() {
            dir.files += usize::from(file);
            dir.size += node.size;
            dir = dir.parts.entry(part).or_default();
        }

        dir.node = Some(node);
    }

    let mut lines = Vec::new();
    walk(&root, 0, &mut lines);

    if let Some(more @ 1..) = lines.len().checked_sub(MAX_LINES) {
        lines.truncate(MAX_LINES);
        lines.push(format!("… and {more} more lines"));
    }

    lines
}

fn walk(dir: &Dir<'_>, depth: usize, lines: &mut Vec<String>) {
    let indent = "  ".repeat(depth);

    for (name, part) in &dir.parts {
        let name = sanitize(name);

        match part.node.map(|node| &node.kind) {
            Some(NodeKind::Dir) | None => {
                let open = depth + 1 < MAX_DEPTH && part.parts.len() <= MAX_CHILDREN;

                if open && !part.parts.is_empty() {
                    lines.push(format!("{indent}{name}/"));
                    walk(part, depth + 1, lines);
                } else {
                    lines.push(format!(
                        "{indent}{name}/ ({} files, {})",
                        part.files,
                        bytes(part.size)
                    ));
                }
            }
            Some(NodeKind::Symlink(target)) => {
                lines.push(format!("{indent}{name} -> {}", sanitize(target)));
            }
            Some(NodeKind::Hardlink(target)) => {
                lines.push(format!("{indent}{name} = {}", sanitize(target.as_str())));
            }
            Some(NodeKind::File(format)) => {
                let what = match format {
                    Format::Program(os, arch) => format!("program for {arch}-{os}, "),
                    Format::Library => String::from("native code, "),
                    Format::Script => String::from("script, "),
                    Format::Man => String::from("manual page, "),
                    Format::Gzip | Format::Other => String::new(),
                };

                let size = part.node.map(|node| node.size).unwrap_or_default();
                lines.push(format!("{indent}{name} ({what}{})", bytes(size)));
            }
        }
    }
}
