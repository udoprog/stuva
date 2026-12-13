use relative_path::RelativePath;

use super::{Context, Plan, Rejection, Runnable, Strategy, extras};

/// Archives with their programs at the root, next to whatever they need.
pub struct Flat;

impl Strategy for Flat {
    fn name(&self) -> &'static str {
        "flat"
    }

    fn plan(&self, cx: &Context<'_>) -> Result<Plan, Rejection> {
        let mut plan = Plan::default();
        let mut scripts = Vec::new();
        let root = RelativePath::new("");

        for (path, _) in cx.tree.children(root) {
            let Some(name) = path.file_name() else {
                continue;
            };

            match cx.runnable(path) {
                Runnable::Native if cx.heuristics.is_internal(name) => {
                    plan.notes.push(format!(
                        "{name} is only used internally, so it is not exposed"
                    ));
                }
                Runnable::Native => cx.expose(&mut plan, path, Runnable::Native),
                Runnable::Script => scripts.push(path),
                Runnable::Foreign | Runnable::No => {}
            }
        }

        // Scripts are just as likely to be for building or installing the
        // package, so only one which is named after it is trusted.
        if plan.links.is_empty()
            && let Some(path) = scripts
                .iter()
                .find(|path| path.as_str().eq_ignore_ascii_case(cx.name))
        {
            cx.expose(&mut plan, path, Runnable::Script);
        }

        if plan.links.is_empty() {
            return Err(match scripts.as_slice() {
                [] => String::from("there are no programs at the root which can be run here"),
                scripts => format!(
                    "the only programs at the root are scripts, and none of them are named {}: {}",
                    cx.name,
                    scripts
                        .iter()
                        .map(|path| path.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
            });
        }

        extras::shared(cx, &mut plan, root);
        extras::scattered(cx, &mut plan);
        Ok(plan)
    }
}
