//! Recipes, which tell what files are by what they are called.

use crate::Env;
use crate::fixtures::{Item, program, tar_gz, target};
use crate::server::Asset;

const HELPERS: &str = r#"description = "Helpers of tool"

[[files]]
is = "internal"
match = ["tool-*"]
"#;

impl Env {
    /// Have what is in `text` in a recipe.
    async fn recipe(&self, name: &str, text: &str) -> crate::Output {
        self.put(self.path("recipe.toml"), text);
        self.ok(&["recipe", "edit", name, "--from", "recipe.toml"])
            .await
    }

    /// What is in a recipe that is built in.
    async fn contents(&self, name: &str) -> String {
        let output = self.ok(&["recipe", "show", name]).await.stdout;
        let (_, text) = output.split_once("\ncontents:\n").unwrap();
        let (text, _) = text.split_once("\n  what you can do\n").unwrap();
        let lines = text.lines().map(|line| line.strip_prefix("  "));
        let lines = lines.map(|line| format!("{}\n", line.unwrap_or_default()));
        lines.collect::<String>().trim_end().to_owned() + "\n"
    }

    async fn state(&self, name: &str) -> String {
        let output = self.ok(&["recipe", "ls"]).await.stdout;
        let mut rows = output.lines().map(|line| line.split_whitespace());
        let row = rows.find_map(|mut row| (row.next() == Some(name)).then(|| row.next()));
        row.flatten().unwrap_or("none").to_owned()
    }
}

fn release(env: &Env, version: &str) {
    let name = format!("tool-{version}-{}.tar.gz", target());
    let data = tar_gz(&[
        Item::Program("tool", program(version)),
        Item::Program("tool-worker", program("worker")),
        Item::Program("chrome-sandbox", program("sandbox")),
    ]);
    env.server
        .release("owner/tool", version, vec![Asset::new(&name, data)]);
}

#[tokio::test]
async fn recipes_tell_what_to_expose() {
    let env = Env::new().await;
    release(&env, "1.0");
    let install = ["install", "owner/tool", "--force"];

    env.ok(&install).await;
    assert_eq!(env.commands(), ["tool", "tool-worker"]);

    let output = env.recipe("tool-helpers", HELPERS).await;
    assert!(output.stderr.contains("Added tool-helpers"), "{output:#?}");
    let output = env.ok(&["recipe", "ls"]).await.stdout;
    assert!(
        output.contains("tool-helpers  own       Helpers of tool\n"),
        "{output}"
    );
    env.ok(&install).await;
    assert_eq!(env.commands(), ["tool"]);

    // Both those of the user and those that are built in can be disabled.
    env.ok(&["recipe", "disable", "tool-helpers"]).await;
    env.ok(&["recipe", "disable", "internal"]).await;
    assert_eq!(env.state("internal").await, "disabled");
    let output = env.ok(&["recipe", "disable", "internal"]).await;
    assert!(output.stderr.contains("already is disabled"), "{output:#?}");
    env.ok(&install).await;
    assert_eq!(env.commands(), ["chrome-sandbox", "tool", "tool-worker"]);

    for name in ["tool-helpers", "internal"] {
        env.ok(&["recipe", "enable", name]).await;
    }
    assert_eq!(env.state("internal").await, "built-in");
    env.ok(&install).await;
    assert_eq!(env.commands(), ["tool"]);

    env.ok(&["recipe", "rm", "tool-helpers"]).await;
    assert_eq!(env.state("tool-helpers").await, "none");
    let expected = "there is no recipe called tool-helpers";
    env.fails(&["recipe", "rm", "tool-helpers"], expected).await;
    env.fails(&["recipe", "enable", "tool-helpers"], expected)
        .await;
}

#[tokio::test]
async fn built_in_ones_can_be_changed() {
    let env = Env::new().await;
    release(&env, "1.0");
    env.fails_hinting(
        &["recipe", "rm", "internal"],
        "",
        &["use `stuva recipe disable internal`"],
    )
    .await;

    let built_in = env.contents("internal").await;
    let edited = built_in.replace("\"chrome-sandbox\"", "\"tool-worker\"");
    env.recipe("internal", &edited).await;
    assert_eq!(env.state("internal").await, "edited");
    assert_eq!(env.contents("internal").await, edited);
    env.ok(&["install", "owner/tool"]).await;
    assert_eq!(env.commands(), ["chrome-sandbox", "tool"]);

    // Made from something that has been changed in the same place since then.
    let patch = env.path("config/stuva/recipes/internal.patch");
    let text = env.text("config/stuva/recipes/internal.patch");
    env.put(
        &patch,
        text.replace("-    \"chrome-sandbox\"", "-    \"chromium-sandbox\""),
    );
    assert_eq!(env.state("internal").await, "conflict");
    assert_eq!(env.contents("internal").await, built_in);
    let output = env.ok(&["recipe", "show", "internal"]).await.stdout;
    assert!(output.contains("is in conflict with"), "{output}");
    env.ok(&["install", "owner/tool", "--force"]).await;
    assert_eq!(env.commands(), ["tool", "tool-worker"]);

    env.recipe("internal", &edited).await;
    assert_eq!(env.state("internal").await, "edited");

    let output = env.ok(&["recipe", "rm", "internal"]).await;
    assert!(output.stderr.contains("as it was built in"), "{output:#?}");
    assert_eq!(env.state("internal").await, "built-in");
    assert!(!env.exists(&patch));
}

#[tokio::test]
async fn errors_are_shown_and_do_no_harm() {
    let env = Env::new().await;
    release(&env, "1.0");

    let output = env.recipe("odd", &HELPERS.replace("internal", "odd")).await;
    let expected = "odd is not used, since there is something wrong with it";
    assert!(output.stderr.contains(expected), "{output:#?}");

    for args in [&["recipe", "ls"][..], &["recipe", "show", "odd"]] {
        let output = env.ok(args).await.stdout;
        assert!(output.contains("unknown variant `odd`"), "{output}");
    }
    assert_eq!(env.state("odd").await, "broken");

    // Text in them is made safe to show.
    env.recipe("odd", "description = \"\u{1b}[31m").await;
    let output = env.ok(&["recipe", "show", "odd"]).await.stdout;
    assert!(!output.contains('\u{1b}'), "{output:?}");

    let output = env.ok(&["install", "owner/tool"]).await;
    assert!(!output.stderr.contains("odd"), "{output:#?}");
    assert_eq!(env.commands(), ["tool", "tool-worker"]);

    let args = ["recipe", "edit", "not/ok", "--from", "recipe.toml"];
    env.fails(&args, "the name of a recipe can only have").await;
}

#[tokio::test]
async fn trying_out_a_recipe() {
    let env = Env::new().await;
    env.put(env.path("recipe.toml"), HELPERS);

    for args in [
        &["recipe", "edit", "a", "--from", "recipe.toml", "--dry-run"][..],
        &["recipe", "disable", "internal", "--dry-run"],
    ] {
        env.ok(args).await;
    }

    assert!(!env.exists(env.path("config/stuva/recipes")));
}

/// Editors are run for real, but have nothing to do with what is in memory.
#[tokio::test]
async fn opens_an_editor() {
    let mut env = Env::new().await;
    let edit = ["recipe", "edit", "internal"];
    env.fails_hinting(&edit, "", &["use --from with a file instead"])
        .await;

    let replace = "perl -pi -e 's/chrome-sandbox/mine/'";
    env.vars.push(("EDITOR", String::from(replace)));
    let output = env.answer(&edit, "").await;
    assert!(
        output.ok && output.stderr.contains("Changed internal"),
        "{output:#?}"
    );
    assert!(env.contents("internal").await.contains("\"mine\""));

    // There is nothing left to replace.
    let output = env.answer(&edit, "").await;
    assert!(output.stderr.contains("Nothing was changed"), "{output:#?}");
    let output = env.answer(&["recipe", "edit", "new"], "").await;
    assert!(output.stderr.contains("Nothing was added"), "{output:#?}");
    assert_eq!(env.state("new").await, "none");

    // This one goes first.
    env.vars.push(("VISUAL", String::from("false")));
    let output = env.answer(&edit, "").await;
    assert!(!output.ok, "{output:#?}");
    assert!(
        output.stderr.contains("false did not succeed"),
        "{output:#?}"
    );
}
