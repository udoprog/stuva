use std::collections::BTreeMap;

use relative_path::{RelativePath, RelativePathBuf};

use super::{Context, Plan, Rejection, Runnable, Strategy, extras, without_exe};
use crate::tree::NodeKind;

/// How many directories are named when there are several to choose from.
const SHOWN: usize = 4;

/// Packages which are made for Windows, where the application is in a directory
/// that can be anywhere, such as `PFiles/Vendor/App`.
pub struct Windows;

impl Strategy for Windows {
    fn name(&self) -> &'static str {
        "windows"
    }

    fn plan(&self, cx: &Context<'_>) -> Result<Plan, Rejection> {
        let mut plan = Plan::default();

        for path in &cx.tree.applications {
            if cx.runnable(path) == Runnable::Native {
                cx.expose(&mut plan, path, Runnable::Native);
            }
        }

        let base = if plan.links.is_empty() {
            directory(cx, &mut plan)?
        } else {
            RelativePathBuf::new()
        };

        extras::shared(cx, &mut plan, &base);
        extras::scattered(cx, &mut plan);
        Ok(plan)
    }
}

/// Expose the programs in the directory that the application is in. Returns
/// what that is the root of.
fn directory(cx: &Context<'_>, plan: &mut Plan) -> Result<RelativePathBuf, Rejection> {
    let mut dirs = BTreeMap::<&RelativePath, Vec<&RelativePath>>::new();
    let mut internal = Vec::new();

    for (path, node) in cx.tree.iter() {
        let (Some(dir), Some(name)) = (path.parent(), path.file_name()) else {
            continue;
        };

        if !matches!(node.kind, NodeKind::File(..)) || cx.runnable(path) != Runnable::Native {
            continue;
        }

        let is_internal = cx.heuristics.is_internal(name);

        if is_internal || (cx.heuristics.is_installer(name) && !is_named(cx, name)) {
            internal.push((dir, name));
        } else {
            dirs.entry(dir).or_default().push(path);
        }
    }

    let top = common(dirs.keys().copied())
        .ok_or_else(|| String::from("there are no programs for Windows which can be run here"))?;

    let is_bin = |dir: &RelativePath| {
        dir.file_name()
            .is_some_and(|name| name.eq_ignore_ascii_case("bin"))
    };

    // Whatever else there is belongs to what is in there.
    let outermost = dirs
        .keys()
        .find(|dir| **dir == top)
        .or_else(|| {
            let mut dirs = dirs.keys();
            dirs.find(|dir| is_bin(dir) && dir.parent() == Some(&top))
        })
        .copied();

    let named = || {
        let mut named = dirs
            .iter()
            .filter(|(_, paths)| {
                let mut names = paths.iter().filter_map(|path| path.file_name());
                names.any(|name| is_named(cx, name))
            })
            .map(|(dir, _)| *dir);

        named.next().filter(|_| named.next().is_none())
    };

    let dir = outermost.or_else(named).ok_or_else(|| {
        let more = match dirs.len().saturating_sub(SHOWN) {
            0 => String::new(),
            n => format!(" and {n} more"),
        };

        let dirs = dirs.keys().take(SHOWN).map(|dir| dir.as_str());

        format!(
            "there are programs in several directories, and it is not clear which of them is for the application: {}{more}",
            dirs.collect::<Vec<_>>().join(", ")
        )
    })?;

    for path in dirs.get(dir).into_iter().flatten() {
        cx.expose(plan, path, Runnable::Native);
    }

    for (_, name) in internal.iter().filter(|(other, _)| *other == dir) {
        plan.notes.push(format!(
            "{name} is only used internally, so it is not exposed"
        ));
    }

    let base = dir.parent().filter(|_| is_bin(dir)).unwrap_or(dir);
    Ok(base.to_owned())
}

/// Whether a program is named after the package, apart from punctuation and
/// case.
fn is_named(cx: &Context<'_>, name: &str) -> bool {
    let plain = |name: &str| {
        name.chars()
            .filter(|c| c.is_alphanumeric())
            .flat_map(char::to_lowercase)
            .collect::<String>()
    };

    let package = plain(cx.name);
    !package.is_empty() && plain(without_exe(name)) == package
}

/// The innermost directory that all others are in, or `None` if there are none.
fn common<'a>(mut dirs: impl Iterator<Item = &'a RelativePath>) -> Option<RelativePathBuf> {
    let first = dirs.next()?.to_owned();

    Some(dirs.fold(first, |common, dir| {
        let same = common.iter().zip(dir.iter()).take_while(|(a, b)| a == b);
        same.map(|(part, _)| part).collect()
    }))
}
