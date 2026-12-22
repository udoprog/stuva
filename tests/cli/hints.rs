//! What is hinted at has to be something that works for the command that was run.

use crate::fixtures::{Item, program, tar_gz, target};
use crate::server::Asset;
use crate::{Env, Output, icon, pairs};

const DESKTOP: &str = "share/applications/a.desktop";

/// The only command with `--force` that is hinted at.
#[track_caller]
fn forced(output: &Output) -> Vec<String> {
    let hints = output.hints();
    let mut hints = hints.iter().filter(|hint| hint.contains("--force"));
    let hint = hints.next().unwrap_or_else(|| panic!("{output:#?}"));
    assert_eq!(hints.next(), None, "{output:#?}");

    let mut parts = hint.split('`');
    let command = parts.nth(1).unwrap_or_else(|| panic!("{hint}"));
    assert!(parts.all(|part| !part.contains("--force")), "{hint}");
    let command = command.strip_prefix("stuva ").unwrap();
    command.split(' ').map(str::to_owned).collect()
}

impl Env {
    /// Run what is hinted at, which is expected to be `expected`.
    async fn follows(&self, output: &Output, expected: &str) {
        let args = forced(output);
        assert_eq!(args.join(" "), expected);
        self.ok(&args.iter().map(String::as_str).collect::<Vec<_>>())
            .await;
    }

    /// Install a program that has an icon which is an asset.
    async fn with_icon(&self) {
        self.release("a", "1.0");
        self.ok(&["install", "owner/a"]).await;
        self.put(self.path("one.png"), icon(1).1);
        self.put(self.path("two.png"), icon(2).1);
        self.ok(&["asset", "add", "one.png", "--as", "logo"]).await;
        let args = ["entry", "edit", "a", "--desktop", "--icon", "logo"];
        self.ok(&args).await;
    }

    /// Put something else where a file of a package was.
    fn replace(&self, path: &str) {
        self.remove(self.path(path));
        self.put(self.path(path), "mine");
    }
}

#[tokio::test]
async fn changing_assets() {
    for args in [
        &["asset", "edit", "logo", "--path", "two.png"][..],
        &["asset", "rm", "logo", "--force"],
    ] {
        let env = Env::new().await;
        env.with_icon().await;
        env.replace(DESKTOP);

        let output = env
            .fails_hinting(args, "a.desktop exists", &["use `stuva"])
            .await;
        assert_eq!(env.text(DESKTOP), "mine");
        env.follows(&output, "use a@1.0 --force").await;
        assert!(env.text(DESKTOP).contains("[Desktop Entry]"));
        env.verifies().await;
    }
}

#[tokio::test]
async fn keeping_files() {
    let env = Env::new().await;
    env.release("tool", "1.0");
    env.ok(&["install", "owner/tool"]).await;
    env.release("tool", "2.0");
    env.ok(&["update"]).await;
    env.put(env.package("tool/1.0/notes.txt"), "notes");
    env.replace("bin/tool");

    let output = env.ok(&["files", "keep", "tool", "notes.txt"]).await;
    let warning = "tool: could not make what is exposed again: ";
    let warnings = output.warnings();
    assert!(
        warnings.iter().any(|w| w.starts_with(warning)),
        "{output:#?}"
    );
    assert_eq!(env.text("bin/tool"), "mine");
    env.follows(&output, "use tool@2.0 --force").await;
    assert_eq!(env.bin(), pairs(&[("tool", "tool/2.0/tool")]));
    env.verifies().await;
}

#[tokio::test]
async fn removing_entrypoints() {
    let env = Env::new().await;
    env.release("tool", "1.0");
    env.ok(&["install", "owner/tool"]).await;
    env.ok(&["entry", "add", "tool", "tool", "--as", "other"])
        .await;
    env.replace("bin/tool");

    let args = ["entry", "remove", "other"];
    let output = env.fails(&args, "bin/tool exists").await;
    env.follows(&output, "use tool@1.0 --force").await;
    env.ok(&args).await;
    assert_eq!(env.bin(), pairs(&[("tool", "tool/1.0/tool")]));
}

#[tokio::test]
async fn updating() {
    for (install, expected) in [
        (
            &["install", "owner/tool"][..],
            "install owner/tool@v2.0 --force",
        ),
        (
            &["install", "owner/tool", "--as", "mine"],
            "install owner/tool@v2.0 --as mine@2.0 --force",
        ),
    ] {
        let env = Env::new().await;
        env.release("tool", "1.0");
        env.ok(install).await;

        let archive = tar_gz(&[
            Item::Program("tool-2.0/bin/tool", program("2.0")),
            Item::Program("tool-2.0/bin/more", program("2.0")),
        ]);
        let file = format!("tool-2.0-{}.tar.gz", target());
        let assets = vec![Asset::new(&file, archive)];
        env.server.release("owner/tool", "v2.0", assets);
        env.put(env.path("bin/more"), "mine");

        let output = env.ok(&["update"]).await;
        assert!(output.stderr.contains("bin/more exists"), "{output:#?}");
        assert_eq!(env.text("bin/more"), "mine");
        env.follows(&output, expected).await;
        assert_eq!(env.read(env.path("bin/more")), program("2.0"));
        assert!(env.ok(&["outdated"]).await.stdout.is_empty());
        assert_eq!(env.ok(&["list"]).await.stdout.lines().count(), 2);
    }
}

/// This has the option, so there is no other command to run.
#[tokio::test]
async fn installing_again() {
    let env = Env::new().await;
    env.install_versions("tool", &["1.0", "2.0"]).await;
    env.ok(&["use", "tool@1.0"]).await;
    env.replace("bin/tool");

    let args = ["install", "owner/tool"];
    let output = env.ok(&args).await;
    let hint = "use --force to replace what exists";
    assert!(output.hints().contains(&hint), "{output:#?}");
    assert!(env.ok(&["list"]).await.stdout.contains("*  tool  2.0"));
    env.ok(&["install", "owner/tool", "--force"]).await;
    assert_eq!(env.bin(), pairs(&[("tool", "tool/2.0/tool")]));
}

#[tokio::test]
async fn updating_what_can_not_be_exposed() {
    let env = Env::new().await;
    env.release("tool", "1.0");
    env.ok(&["install", "owner/tool"]).await;

    let file = format!("tool-2.0-{}.tar.gz", target());
    let archive = tar_gz(&[Item::File("tool-2.0/notes", b"notes")]);
    let assets = vec![Asset::new(&file, archive)];
    env.server.release("owner/tool", "v2.0", assets);

    env.fails_hinting(
        &["update"],
        "",
        &["these are options of `stuva install owner/tool@v2.0`"],
    )
    .await;
    let output = env.run(&["install", "owner/tool"]).await;
    let hints = output.hints();
    assert!(
        hints.iter().any(|h| h.starts_with("use --stow")),
        "{output:#?}"
    );
    assert!(
        !hints.iter().any(|h| h.contains("are options of")),
        "{output:#?}"
    );
    env.ok(&["install", "owner/tool@v2.0", "--stow"]).await;
}

#[tokio::test]
async fn cleaning_up_after_updates() {
    let env = Env::new().await;
    env.configure("keep_versions = 1\n");
    env.release("tool", "1.0");
    env.ok(&["install", "owner/tool"]).await;
    env.put(env.package("tool/1.0/notes.txt"), "mine");
    env.release("tool", "2.0");

    let output = env.ok(&["update"]).await;
    assert_eq!(env.versions("tool").await, ["1.0", "2.0"]);
    env.follows(&output, "prune tool --force").await;
    assert_eq!(env.versions("tool").await, ["2.0"]);

    // These do have the option.
    env.release("tool", "3.0");
    env.put(env.package("tool/2.0/notes.txt"), "mine");
    env.ok(&["update"]).await;
    for args in [&["prune"][..], &["remove", "tool@2.0"]] {
        env.fails_hinting(args, "", &["use --force to remove it anyway"])
            .await;
    }
}

#[tokio::test]
async fn choosing_prefixes() {
    let env = Env::new().await;
    env.release("tool", "1.0");
    env.ok(&["install", "owner/tool"]).await;
    let inside = env.path("share/stuva/prefixes/other");
    let inside = inside.to_str().unwrap();

    let args = ["entry", "add", "tool", "tool", "--as", "x", "--prefix"];
    env.fails_hinting(
        &[&args[..], &[inside]].concat(),
        "",
        &["use one that is somewhere else, or leave out --prefix for"],
    )
    .await;

    let args = ["entry", "edit", "tool", "--prefix", inside];
    env.fails_hinting(
        &args,
        "",
        &["use one that is somewhere else, or --no-prefix for the one"],
    )
    .await;
}
