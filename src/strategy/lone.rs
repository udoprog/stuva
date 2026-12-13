use relative_path::RelativePath;

use super::{Context, Plan, Rejection, Runnable, Strategy, extras};

/// Archives with a single native program somewhere inside of them.
pub struct Lone;

impl Strategy for Lone {
    fn name(&self) -> &'static str {
        "lone"
    }

    fn plan(&self, cx: &Context<'_>) -> Result<Plan, Rejection> {
        let is_internal = |path: &RelativePath| {
            path.file_name()
                .is_some_and(|name| cx.heuristics.is_internal(name))
        };

        let programs = cx
            .tree
            .iter()
            // Links are other names for what is found anyway.
            .filter(|(_, node)| matches!(node.kind, crate::tree::NodeKind::File(..)))
            .map(|(path, _)| path)
            .filter(|path| cx.runnable(path) == Runnable::Native)
            .filter(|path| !is_internal(path))
            .collect::<Vec<_>>();

        let path = match programs.as_slice() {
            [path] => path,
            [] => {
                return Err(String::from(
                    "there are no native programs which can be run here",
                ));
            }
            [first, second, rest @ ..] => {
                let more = match rest.len() {
                    0 => String::new(),
                    n => format!(" and {n} more"),
                };

                return Err(format!(
                    "there is more than one native program to choose from: {first}, {second}{more}"
                ));
            }
        };

        let mut plan = Plan::default();
        cx.expose(&mut plan, path, Runnable::Native);
        extras::scattered(cx, &mut plan);
        Ok(plan)
    }
}
