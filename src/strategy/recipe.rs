use relative_path::RelativePath;

use super::{Context, Plan, Rejection, Runnable, Strategy, extras};
use crate::format::Format;

/// Archives for which there is a recipe that tells what to expose.
pub struct ByRecipe;

impl Strategy for ByRecipe {
    fn name(&self) -> &'static str {
        "recipe"
    }

    fn plan(&self, cx: &Context<'_>) -> Result<Plan, Rejection> {
        let Some(recipe) = cx.recipe else {
            return Err(String::from("there is no recipe"));
        };

        if cx.name.is_empty() {
            return Err(String::from("the name of the project is not known"));
        }

        let programs = recipe.programs(cx.name).map_err(|e| format!("{e:#}"))?;

        let mut plan = Plan::default();
        let mut problems = Vec::new();
        let mut foreign = Vec::new();

        for (name, path) in programs {
            match (cx.runnable(&path), cx.tree.file(&path)) {
                (runnable @ (Runnable::Native | Runnable::Script), _) => {
                    cx.expose_as(&mut plan, name, &path, runnable);
                }
                (Runnable::Foreign, Some((Format::Program(os, arch), _))) => {
                    foreign.push((name, format!("{path} is for {arch}-{os}, not {}", cx.host)));
                }
                (_, None) => problems.push(format!("{path} is missing")),
                (_, Some((Format::Script, _))) => {
                    problems.push(format!("{path} is not marked as something that can be run"));
                }
                (_, Some(_)) => problems.push(format!("{path} is not a program")),
            }
        }

        // Having some of the programs only is of use if the others are for
        // something else than this platform.
        if plan.links.is_empty() && problems.is_empty() {
            problems.extend(foreign.drain(..).map(|(_, reason)| reason));
        }

        if !problems.is_empty() {
            return Err(problems.join(", and "));
        }

        for (name, reason) in foreign {
            plan.notes
                .push(format!("{name} is not exposed, since {reason}"));
        }

        extras::shared(cx, &mut plan, RelativePath::new(""));
        extras::scattered(cx, &mut plan);
        Ok(plan)
    }
}
