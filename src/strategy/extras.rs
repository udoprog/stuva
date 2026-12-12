//! Manual pages, shell completions, icons and desktop entries.

use std::collections::BTreeSet;

use relative_path::{RelativePath, RelativePathBuf};

use super::{Area, Context, LinkKind, Plan};
use crate::format::Format;

/// Directories inside of `share` which work the same in the home directory of
/// the user, and what they are called there.
const SHARED: &[(&str, &str)] = &[
    ("share/man", "man"),
    ("man", "man"),
    ("share/icons", "icons"),
    (
        "share/bash-completion/completions",
        "bash-completion/completions",
    ),
    (
        "share/fish/vendor_completions.d",
        "fish/vendor_completions.d",
    ),
    ("share/zsh/site-functions", "zsh/site-functions"),
    ("share/zsh/vendor-completions", "zsh/site-functions"),
];

/// Directories with things that belong to someone else.
const VENDORED: &[&str] = &[
    "node_modules",
    "src",
    "test",
    "tests",
    "third_party",
    "vendor",
];

/// Whether something belongs to someone else than the project.
pub fn is_vendored(path: &RelativePath) -> bool {
    path.iter().any(|part| VENDORED.contains(&part))
}

/// Expose what is in the standard places of a prefix.
pub fn shared(cx: &Context<'_>, plan: &mut Plan, base: &RelativePath) {
    for &(from, to) in SHARED {
        let from = base.join(from);

        for (path, _) in cx.tree.descendants(&from) {
            let Some((format, _)) = cx.tree.file(path) else {
                continue;
            };

            let Ok(rest) = path.strip_prefix(&from) else {
                continue;
            };

            // Anything in a directory for manual pages counts as one if it is
            // in a section, even if it only includes another page.
            if to == "man" && man_section(path, format, true).is_none() {
                continue;
            }

            // These describe the icon theme as a whole.
            if matches!(
                path.file_name(),
                Some("index.theme" | "icon-theme.cache" | ".gitkeep")
            ) {
                continue;
            }

            plan.link(
                Area::Data,
                RelativePath::new(to).join(rest),
                path,
                LinkKind::Symlink,
            );
        }
    }

    let applications = base.join("share/applications");

    for (path, _) in cx.tree.children(&applications) {
        if path.extension() == Some("desktop")
            && cx.tree.file(path).is_some()
            && let Some(name) = path.file_name()
        {
            plan.link(
                Area::Data,
                RelativePath::new("applications").join(name),
                path,
                LinkKind::Desktop,
            );
        }
    }
}

/// Expose manual pages and completions wherever they are, as long as it is
/// clear from what they are called and contain what they are for.
pub fn scattered(cx: &Context<'_>, plan: &mut Plan) {
    let commands = plan
        .commands()
        .into_iter()
        .map(str::to_owned)
        .collect::<BTreeSet<_>>();

    for (path, _) in cx.tree.iter() {
        if is_vendored(path) || path.starts_with("share") {
            continue;
        }

        let Some((format, _)) = cx.tree.file(path) else {
            continue;
        };

        match recognize(path, format) {
            Some(Extra::Man(dest)) => plan.link(Area::Data, dest, path, LinkKind::Symlink),
            Some(Extra::Completion(command, dest)) if commands.contains(&command) => {
                plan.link(Area::Data, dest, path, LinkKind::Symlink);
            }
            _ => {}
        }
    }
}

/// What a file is for, and where it belongs.
pub enum Extra {
    Man(RelativePathBuf),
    /// Completions, for the command that comes first.
    Completion(String, RelativePathBuf),
}

/// Tell what a file is by what it is called and contains, wherever it is.
pub fn recognize(path: &RelativePath, format: &Format) -> Option<Extra> {
    if let Some(section) = man_section(path, format, false) {
        let name = path.file_name()?;
        let dest = RelativePathBuf::from(format!("man/man{section}/{name}"));
        return Some(Extra::Man(dest));
    }

    let (command, dest) = completion(path)?;
    Some(Extra::Completion(command, dest))
}

/// The section of a manual page. Unless the file is in a directory for them
/// its contents are checked as well.
fn man_section(path: &RelativePath, format: &Format, trusted: bool) -> Option<char> {
    let name = path.file_name()?;
    let (plain, compressed) = match name.strip_suffix(".gz") {
        Some(name) => (name, true),
        None => (name, false),
    };

    let (stem, ext) = plain.rsplit_once('.')?;
    let section = ext.chars().next().filter(|c| ('1'..='9').contains(c))?;

    let inside = path
        .parent()
        .and_then(RelativePath::file_name)
        .is_some_and(|dir| {
            dir.strip_prefix("man")
                .is_some_and(|s| s.starts_with(section))
        });

    let valid = !stem.is_empty()
        && match format {
            Format::Man => ext.len() == 1 || inside,
            Format::Gzip => compressed && inside,
            Format::Other => trusted && inside,
            _ => false,
        };

    valid.then_some(section)
}

/// Where a manual page belongs, going by nothing but what it is called.
pub fn man(path: &RelativePath) -> Option<RelativePathBuf> {
    let name = path.file_name()?;
    let (stem, ext) = name.strip_suffix(".gz").unwrap_or(name).rsplit_once('.')?;
    let section = ext.chars().next().filter(|c| ('1'..='9').contains(c))?;
    (!stem.is_empty()).then(|| RelativePathBuf::from(format!("man/man{section}/{name}")))
}

/// Where an image belongs for it to be found by its name. That is the same place
/// in a theme if it is in one, or else where icons without one are.
pub fn theme(path: &RelativePath) -> Option<RelativePathBuf> {
    path.extension()
        .filter(|ext| ["png", "svg"].iter().any(|e| ext.eq_ignore_ascii_case(e)))?;

    let parts = path.iter().collect::<Vec<_>>();
    let at = parts.iter().rposition(|part| *part == "icons");

    let rest = at
        .and_then(|at| parts.get(at.checked_add(1)?..))
        .filter(|rest| !rest.is_empty());

    let mut out = RelativePathBuf::from("icons");

    match rest {
        Some(rest) => out.extend(rest),
        None => out.push(path.file_name()?),
    }

    Some(out)
}

/// The command that a file has completions for, and where they belong. It has to
/// be somewhere that tells that this is what it is.
fn completion(path: &RelativePath) -> Option<(String, RelativePathBuf)> {
    let is_for_them = |dir| {
        matches!(
            dir,
            "autocomplete"
                | "auto-complete"
                | "complete"
                | "completion"
                | "completions"
                | "shell-completions"
                | "shell_completions"
        )
    };

    path.parent()?
        .iter()
        .any(is_for_them)
        .then(|| completes(path))?
}

/// The same for something that is known to be completions.
pub fn completes(path: &RelativePath) -> Option<(String, RelativePathBuf)> {
    let name = path.file_name()?;

    let bash = |command: &str| {
        (
            command.to_owned(),
            RelativePathBuf::from(format!("bash-completion/completions/{command}")),
        )
    };

    let zsh = |command: &str| {
        (
            command.to_owned(),
            RelativePathBuf::from(format!("zsh/site-functions/_{command}")),
        )
    };

    if let Some(command) = name
        .strip_suffix(".bash")
        .or_else(|| name.strip_suffix(".bash-completion"))
    {
        return Some(bash(command));
    }

    if let Some(command) = name.strip_suffix(".fish") {
        return Some((
            command.to_owned(),
            RelativePathBuf::from(format!("fish/vendor_completions.d/{name}")),
        ));
    }

    if let Some(command) = name.strip_suffix(".zsh") {
        return Some(zsh(command.trim_start_matches('_')));
    }

    if let Some(command) = name.strip_prefix('_') {
        // Not `_rg.ps1`, which is for PowerShell.
        return (!command.contains('.')).then(|| zsh(command));
    }

    match path.parent()?.file_name()? {
        "bash" => Some(bash(name)),
        _ => None,
    }
}
