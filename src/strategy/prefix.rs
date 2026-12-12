use relative_path::RelativePath;

use super::{Context, Plan, Rejection, Runnable, Strategy, extras};

/// Directories which can hold a tree made to be installed into a prefix such
/// as `/usr/local`.
const BASES: &[&str] = &["", "usr", "usr/local"];

/// Archives laid out like a prefix, with programs in `bin`, and perhaps `lib`
/// and `share` next to it.
pub struct Prefix;

impl Strategy for Prefix {
    fn name(&self) -> &'static str {
        "prefix"
    }

    fn plan(&self, cx: &Context<'_>) -> Result<Plan, Rejection> {
        let mut plan = Plan::default();
        let mut found = false;

        for base in BASES {
            let base = RelativePath::new(base);
            let bin = base.join("bin");

            for (path, _) in cx.tree.children(&bin) {
                found = true;

                match cx.runnable(path) {
                    Runnable::Foreign | Runnable::No => {}
                    runnable => cx.expose(&mut plan, path, runnable),
                }
            }

            if !plan.links.is_empty() {
                extras::shared(cx, &mut plan, base);
                return Ok(plan);
            }
        }

        Err(if found {
            String::from("there is nothing in the bin directory that can be run here")
        } else {
            String::from("there is no bin directory with programs in it")
        })
    }
}
