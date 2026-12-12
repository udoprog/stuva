use std::collections::BTreeSet;

use relative_path::{RelativePath, RelativePathBuf};

use super::{Context, LinkKind, Plan, Rejection, Runnable, Strategy, extras};
use crate::tree::NodeKind;

/// Where packages have programs which are run by their name.
const BINS: &[&str] = &[
    "usr/bin",
    "bin",
    "usr/sbin",
    "sbin",
    "usr/games",
    "usr/local/bin",
    "usr/local/sbin",
    "usr/local/games",
];

/// Where they have a `share` directory.
const BASES: &[&str] = &["usr", "", "usr/local"];

/// Packages which are made to be unpacked at the root of a Linux system.
///
/// An application which is in a directory of its own, such as in `opt`, is
/// often linked to from `usr/bin` by a script in the package. Those are not
/// run, but its desktop entry has the path of what to run.
pub struct System;

impl Strategy for System {
    fn name(&self) -> &'static str {
        "system"
    }

    fn plan(&self, cx: &Context<'_>) -> Result<Plan, Rejection> {
        let mut plan = Plan::default();

        for bin in BINS {
            for (path, _) in cx.tree.children(RelativePath::new(bin)) {
                expose(cx, &mut plan, path);
            }
        }

        let ambiguous = applications(cx, &mut plan);

        if plan.links.is_empty() {
            return Err(String::from(
                "there is nothing that can be run here in usr/bin or the like, and no desktop entry has the path of a program",
            ));
        }

        for base in BASES {
            extras::shared(cx, &mut plan, RelativePath::new(base));
        }

        plan.links
            .retain(|link| link.kind != LinkKind::Desktop || !ambiguous.contains(&link.source));

        let notes = plan
            .links
            .iter()
            .filter(|link| link.kind == LinkKind::Wrapper)
            .filter_map(|link| misplaced(cx, &link.source))
            .collect::<Vec<_>>();

        plan.notes.extend(notes);
        Ok(plan)
    }
}

/// Expose a program by the name that it has, which is what the rest of the
/// package knows it by.
fn expose(cx: &Context<'_>, plan: &mut Plan, path: &RelativePath) {
    let runnable = cx.runnable(path);

    if matches!(runnable, Runnable::Native | Runnable::Script)
        && let Some(name) = path.file_name()
    {
        cx.expose_as(plan, RelativePathBuf::from(name), path, runnable);
    }
}

/// Expose what desktop entries run by a path in the package. Returns those
/// which run something by the same name as another one does, since they would
/// end up running that instead.
fn applications(cx: &Context<'_>, plan: &mut Plan) -> BTreeSet<RelativePathBuf> {
    let public = plan.links.len();
    let mut ambiguous = BTreeSet::new();

    for base in BASES {
        let dir = RelativePath::new(base).join("share/applications");

        for (entry, _) in cx.tree.children(&dir) {
            if entry.extension() != Some("desktop") {
                continue;
            }

            let Some((_, node)) = cx.tree.file(entry) else {
                continue;
            };

            for path in node.runs.iter().filter_map(|run| cx.tree.locate(run)) {
                let taken = plan
                    .links
                    .iter()
                    .skip(public)
                    .find(|link| Some(link.dest.as_str()) == path.file_name())
                    .filter(|link| cx.tree.resolve(&link.source) != cx.tree.resolve(&path));

                if let Some(taken) = taken {
                    let note = format!(
                        "{entry} is left out, since it runs {path}, which has the same name as {}",
                        taken.source
                    );
                    plan.notes.push(note);
                    ambiguous.insert(entry.to_owned());
                    break;
                }

                expose(cx, plan, &path);
            }
        }
    }

    ambiguous
}

/// Explain why a script might not work, if it has the full path of something
/// that is in the package.
fn misplaced(cx: &Context<'_>, script: &RelativePath) -> Option<String> {
    let (_, node) = cx.tree.file(script)?;
    let own = cx.tree.resolve(script);

    let found = node.mentions.iter().find(|mention| {
        cx.tree.locate(mention).is_some_and(|path| {
            let path = cx.tree.resolve(&path);

            path != own
                && path.is_some_and(|path| cx.tree.file(&path).is_some() || has_programs(cx, &path))
        })
    })?;

    Some(format!(
        "{script} uses {found}, which is not where that is installed, so it might not work"
    ))
}

/// Whether a directory has programs in it, other than one that is shared with
/// the rest of the system.
fn has_programs(cx: &Context<'_>, dir: &RelativePath) -> bool {
    !BINS.contains(&dir.as_str())
        && cx.tree.children(dir).any(|(path, node)| {
            matches!(node.kind, NodeKind::File(..))
                && matches!(cx.runnable(path), Runnable::Native | Runnable::Script)
        })
}
