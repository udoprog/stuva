//! What packages are run by, and packages that are only stowed.

use crate::test_memory::MemoryExt;
use std::path::Path;

use crate::fixtures::{Item, program, tar_gz, target};
use crate::server::Asset;
use crate::windows::windows_program;
use crate::{Env, icon, pairs, release_vodka, vodka_zip};

/// Which none of the strategies know what to do with.
const KIT: &[&str] = &["tools/run", "tools/go.sh", "extra/app.exe"];

impl Env {
    /// Release a version of something which has the given files, out of those
    /// that it can have.
    pub(crate) fn kit(&self, version: &str, files: &[&str]) {
        let (_, image) = icon(1);
        let app = windows_program(true, Some("App"), &[(32, &image)]);

        let mut items = vec![
            Item::File("README.md", b"readme"),
            Item::File("tools/data.txt", b"data"),
            Item::Script("tools/other.sh", b"#!/bin/sh\n"),
            Item::Program("tools/other", program("other")),
        ];

        for file in files {
            items.push(match *file {
                "extra/app.exe" => Item::File(file, &app),
                file if file.ends_with(".sh") => Item::Script(file, b"#!/bin/sh\n"),
                file => Item::Program(file, program(version)),
            });
        }

        let name = format!("kit-{version}-{}.tar.gz", target());
        let asset = Asset::new(&name, tar_gz(&items));
        self.server
            .release("owner/kit", &format!("v{version}"), vec![asset]);
    }

    /// Stow the first version, with entrypoints to everything in it.
    async fn stowed(&self) {
        self.kit("1.0", KIT);
        self.ok(&["install", "owner/kit", "--stow"]).await;

        for path in KIT {
            self.ok(&["entry", "add", "kit", path]).await;
        }
    }

    pub(crate) async fn entries(&self) -> String {
        self.ok(&["entry", "list"]).await.stdout
    }

    pub(crate) async fn verifies(&self) {
        let output = self.ok(&["verify"]).await;
        assert!(!output.stdout.contains("changed"), "{output:#?}");
    }
}

/// What is asked about an archive without entrypoints.
const STOW: &str = "stow it anyway?";
/// What is asked where the name or version of a package is not known.
const NAME: &str = "package name?";
const VERSION: &str = "version?";
/// What is asked about which program to add.
const WHICH: &str = "which one is it? (1-4)";

#[tokio::test]
async fn stowing_exposes_nothing() {
    let env = Env::new().await;
    env.kit("1.0", KIT);

    let output = env
        .fails(&["install", "owner/kit"], "does not know how to install")
        .await;
    assert!(output.stderr.contains("use --stow to"), "{output:#?}");

    let output = env.ok(&["install", "owner/kit", "--stow"]).await;
    assert!(output.told("Stowed kit 1.0\n"), "{output:#?}");
    assert!(
        output.stderr.contains("use `stuva entry add kit <path>`"),
        "{output:#?}"
    );
    assert!(env.exists(env.package("kit/1.0/tools/run")));
    assert!(env.bin().is_empty());
    assert_eq!(env.entries().await, "");

    let output = env.ok(&["info", "kit"]).await;
    assert!(output.stdout.contains("  stowed    yes"), "{output:#?}");
    assert!(output.stdout.contains("    exposes   nothing\n"));

    // Which is remembered, even for what could be exposed.
    env.kit("2.0", &["kit"]);
    let output = env.ok(&["update"]).await;
    assert!(output.told("Stowed kit 2.0, up from 1.0\n"), "{output:#?}");
    assert!(env.bin().is_empty());
    let output = env.ok(&["inspect", "owner/kit"]).await;
    assert!(output.stdout.contains("\nexposes nothing\n"), "{output:#?}");

    // Until something else is asked for, which does not unpack it again.
    env.put(env.package("kit/2.0/mine"), b"mine");
    let output = env.ok(&["install", "owner/kit", "--no-stow"]).await;
    assert!(output.stderr.contains("Changed how kit 2.0"), "{output:#?}");
    assert_eq!(env.bin(), pairs(&[("kit", "kit/2.0/kit")]));
    env.ok(&["install", "owner/kit", "--stow"]).await;
    assert!(env.bin().is_empty());
    assert!(env.exists(env.package("kit/2.0/mine")));
}

#[tokio::test]
async fn interactive_install_asks_to_stow_when_no_entrypoints_found() {
    let env = Env::new().await;
    env.kit("1.0", &["tools/run", "tools/go.sh"]);
    let asset = format!("kit-1.0-{}.tar.gz", target());

    // Declining ("n") does not stow and still reports the error.
    let declined = env.answer(&["install", "owner/kit"], &[(STOW, "n")]).await;
    assert!(!declined.ok, "{declined:#?}");
    assert_eq!(declined.asked, [STOW]);
    let warning = format!("no entrypoints found in {asset}");
    assert!(declined.warnings().contains(&warning), "{declined:#?}");
    let hint = "add them later with `stuva entry add kit <path>`";
    assert!(declined.hints().contains(&hint), "{declined:#?}");
    assert!(!env.exists(env.package("kit/1.0/tools/run")));

    // Explicit `--no-stow` does not prompt.
    let no_stow = env
        .answer(&["install", "owner/kit", "--no-stow"], &[(STOW, "")])
        .await;
    assert!(!no_stow.ok, "{no_stow:#?}");
    assert!(no_stow.asked.is_empty(), "{no_stow:#?}");

    // Pressing Enter (default yes) stows the package and remembers the stow policy.
    let accepted = env.answer(&["install", "owner/kit"], &[(STOW, "")]).await;
    assert!(accepted.ok, "{accepted:#?}");
    assert_eq!(accepted.asked, [STOW]);
    assert!(accepted.told("Stowed kit 1.0\n"), "{accepted:#?}");
    assert!(
        accepted.stderr.contains("use `stuva entry add kit <path>`"),
        "{accepted:#?}"
    );
    assert!(env.exists(env.package("kit/1.0/tools/run")));
    assert!(env.bin().is_empty());

    let info = env.ok(&["info", "kit"]).await;
    assert!(info.stdout.contains("  stowed    yes"), "{info:#?}");

    // Answering "y" explicitly also stows after removing the package.
    env.ok(&["remove", "kit"]).await;
    let explicit_yes = env.answer(&["install", "owner/kit"], &[(STOW, "y")]).await;
    assert!(explicit_yes.ok, "{explicit_yes:#?}");
    assert!(explicit_yes.told("Stowed kit 1.0\n"), "{explicit_yes:#?}");
    assert!(env.exists(env.package("kit/1.0/tools/run")));
}

#[tokio::test]
async fn interactive_install_asks_for_missing_name_and_version() {
    let env = Env::new().await;

    // Missing version only (archive named `tool.tar.gz`).
    let path = env.path("tool.tar.gz");
    env.put(&path, tar_gz(&[Item::Program("tool", program("1.2"))]));

    // Empty version falls back to the standard `--as` error.
    let skipped = env
        .answer(&["install", path.to_str().unwrap()], &[(VERSION, "")])
        .await;
    assert!(!skipped.ok, "{skipped:#?}");
    assert_eq!(skipped.asked, [VERSION]);
    let warning = "could not determine a version for tool (tool.tar.gz)";
    assert!(
        skipped.warnings().contains(&warning.to_owned()),
        "{skipped:#?}"
    );
    assert!(
        skipped.stderr.contains("use --as tool@<version>"),
        "{skipped:#?}"
    );

    // Invalid version re-prompts, then valid version installs cleanly.
    let answers = [(VERSION, "../bad"), (VERSION, "1.2")];
    let installed = env
        .answer(&["install", path.to_str().unwrap()], &answers)
        .await;
    assert!(installed.ok, "{installed:#?}");
    assert_eq!(installed.asked, [VERSION, VERSION]);
    let warning = "`../bad` is not a valid version";
    assert!(
        installed.warnings().contains(&warning.to_owned()),
        "{installed:#?}"
    );
    assert!(
        installed.told("Installed tool 1.2 (tool)\n"),
        "{installed:#?}"
    );
    assert_eq!(env.read(env.path("bin/tool")), program("1.2"));

    // Missing both name and version (generic archive name `release.tar.gz`).
    let generic = env.path("release.tar.gz");
    env.put(&generic, tar_gz(&[Item::Program("mycli", program("2.0"))]));

    let answers = [(NAME, "mycli"), (VERSION, "2.0")];
    let both = env
        .answer(&["install", generic.to_str().unwrap()], &answers)
        .await;
    assert!(both.ok, "{both:#?}");
    assert_eq!(both.asked, [NAME, VERSION]);
    let warning = "could not determine a package name for release.tar.gz";
    assert!(both.warnings().contains(&warning.to_owned()), "{both:#?}");
    assert!(both.told("Installed mycli 2.0 (mycli)\n"), "{both:#?}");
    assert_eq!(env.read(env.path("bin/mycli")), program("2.0"));
}

#[tokio::test]
async fn interactive_entry_add_picks_from_candidates() {
    let env = Env::new().await;
    env.kit("1.0", &["tools/run", "tools/go.sh"]);
    env.ok(&["install", "owner/kit", "--stow"]).await;

    // Cancelling (blank line) reports cancellation cleanly.
    let cancelled = env.answer(&["entry", "add", "kit"], &[(WHICH, "")]).await;
    assert!(!cancelled.ok, "{cancelled:#?}");
    assert_eq!(cancelled.asked, [WHICH]);
    assert!(cancelled.told("Programs in kit 1.0:\n"), "{cancelled:#?}");
    assert!(
        cancelled.stderr.contains("entrypoint selection cancelled"),
        "{cancelled:#?}"
    );

    // Picking a numbered candidate adds it as an entrypoint.
    // Sorted candidates: 1) tools/go.sh, 2) tools/other, 3) tools/other.sh, 4) tools/run
    let added = env
        .answer(&["entry", "add", "kit"], &[(WHICH, "9"), (WHICH, "4")])
        .await;
    assert_eq!(added.asked, [WHICH, WHICH]);
    assert!(added.ok, "{added:#?}");
    assert!(
        added.told("Added run to kit 1.0, which links to tools/run\n"),
        "{added:#?}"
    );
    assert_eq!(env.read(env.path("bin/run")), program("1.0"));
}

#[tokio::test]
async fn stowing_still_needs_to_be_safe() {
    let env = Env::new().await;

    for (file, item, expected, hints) in [
        (
            "bad-1.0.tar.gz",
            Item::Raw("../x", b"x"),
            "can't be unpacked",
            &[][..],
        ),
        (
            "bad.tar.gz",
            Item::File("x", b"x"),
            "does not know how to install this archive",
            &["use --as bad@"],
        ),
    ] {
        let path = env.path(file);
        env.put(&path, tar_gz(&[item, Item::File("y", b"y")]));
        let args = ["install", path.to_str().unwrap(), "--stow"];
        env.fails_hinting(&args, expected, hints).await;
    }

    assert_eq!(env.ok(&["list"]).await.stdout, "");
}

#[tokio::test]
async fn kinds_are_worked_out() {
    let env = Env::new().await;
    env.kit("1.0", KIT);
    env.ok(&["install", "owner/kit", "--stow"]).await;

    let output = env.ok(&["entry", "add", "kit", "./tools/run"]).await;
    let expected = "Added run to kit 1.0, which links to tools/run\n";
    assert!(output.told(expected), "{output:#?}");
    assert_eq!(env.read(env.path("bin/run")), program("1.0"));

    let args = ["entry", "add", "kit", "tools/go.sh", "--as", "go"];
    let output = env.ok(&args).await;
    assert!(output.stderr.contains("which runs"), "{output:#?}");
    let path = env.unpacked("kit/1.0/tools/go.sh");
    assert_eq!(Path::new(&env.finds("bin/go", "stuva_program")), path);

    // Which is asked about the menu, like it is when it is installed.
    let args = ["entry", "add", "kit", "extra/app.exe"];
    let question = "add app to the menu of applications?";
    let output = env.answer(&args, &[(question, "y")]).await;
    assert!(output.ok, "{output:#?}");
    assert_eq!(output.asked, [question]);
    assert!(
        output
            .stderr
            .contains("which uses Wine to run extra/app.exe and is in the menu"),
        "{output:#?}"
    );
    let prefix = env.path("share/stuva/prefixes/kit/wine");
    assert_eq!(Path::new(&env.finds("bin/app", "wine_prefix")), prefix);
    let desktop = env.path("share/applications/app.desktop");
    assert!(env.exists(&desktop));
    assert!(env.exists(env.path("share/stuva/icons/app.png")));

    assert_eq!(
        env.entries().await,
        "app  kit  1.0  wine    explicit  extra/app.exe\ngo   kit  1.0  script  explicit  tools/go.sh\nrun  kit  1.0  link    explicit  tools/run\n"
    );

    let output = env.ok(&["info", "kit"]).await;
    let expected = format!(
        "      {} links to tools/run (explicit)\n",
        env.path("bin/run").display()
    );
    assert!(output.stdout.contains(&expected), "{output:#?}");
    assert!(output.stdout.contains("  menu      yes\n"), "{output:#?}");
    assert!(output.stdout.contains("  prefixes\n"), "{output:#?}");

    // Everything that was generated is checked, and removed.
    env.verifies().await;
    let before = env.read(&desktop);
    env.put(&desktop, b"mine");
    assert!(!env.run(&["verify"]).await.ok);
    env.put(&desktop, before);

    // Adding it again does nothing, and is not how to change it.
    for args in [&["--desktop"][..], &[]] {
        let output = env
            .ok(&[&["entry", "add", "kit", "extra/app.exe"], args].concat())
            .await;
        assert!(output.stderr.contains("already is"), "{output:#?}");
    }

    let args = ["entry", "add", "kit", "extra/app.exe", "--no-desktop"];
    env.fails_hinting(&args, "", &["use `stuva entry edit app` to change it"])
        .await;
    assert!(env.exists(&desktop));

    env.ok(&["entry", "remove", "app"]).await;
    assert_eq!(env.commands(), ["go", "run"]);

    // Along with the last version.
    env.ok(&["remove", "kit"]).await;
    assert!(env.bin().is_empty());
    env.ok(&["install", "owner/kit", "--stow"]).await;
    assert_eq!(env.entries().await, "");
}

/// The rest of what they do is in `capabilities.rs`.
#[tokio::test]
#[cfg(not(target_os = "linux"))]
async fn capabilities_are_only_on_linux() {
    let env = Env::new().await;
    env.kit("1.0", &["tools/run"]);
    env.ok(&["install", "owner/kit", "--stow", "--entry", "tools/run"])
        .await;

    let edit = ["entry", "edit", "run", "--capabilities"];
    let expected = "there only are capabilities on Linux, so run can't have any";
    env.fails(&[&edit[..], &["cap_net_raw"]].concat(), expected)
        .await;
    let output = env.ok(&["entry", "info", "run"]).await.stdout;
    assert!(!output.contains("capabilities"), "{output}");
}

#[tokio::test]
async fn explains_what_can_not_be_run() {
    let env = Env::new().await;
    env.kit("1.0", KIT);
    env.fs
        .put(env.path("outside"), b"#!/bin/sh\n".as_slice())
        .unwrap();
    env.ok(&["install", "owner/kit", "--stow"]).await;

    let add = |path| ["entry", "add", "kit", path];

    for args in [&["entry", "add", "kit"][..], &add("run"), &add("tools")] {
        let output = env.fails(args, "these look like programs:").await;
        let expected =
            "\n  extra/app.exe\n  tools/go.sh\n  tools/other\n  tools/other.sh\n  tools/run\n";
        let errors = output.errors();
        let last = errors.last().map(String::as_str);
        assert!(
            last.is_some_and(|last| last.ends_with(expected)),
            "{output:#?}"
        );
    }

    for (path, expected) in [
        ("../x", "has to be the path of a file inside of kit 1.0"),
        ("/outside", "has to be the path of a file inside of kit 1.0"),
        ("tools/data.txt", "tools/data.txt is not a program"),
    ] {
        env.fails(&add(path), expected).await;
    }

    // Even if it got there some other way.
    let link = env.package("kit/1.0/link");
    terrarium::Filesystem::symlink(&env.fs.clone().into(), env.path("outside"), &link).unwrap();

    env.fails(&add("link"), "leads to something outside of the install")
        .await;

    let args = ["entry", "add", "kit", "tools/run", "--as", "../run"];
    env.fails(&args, "can't be the name of a program").await;
    env.fails_hinting(
        &["entry", "add", "kit@1.0", "tools/run"],
        "",
        &["leave out which one it is"],
    )
    .await;
    env.fails(
        &["entry", "remove", "run"],
        "there is no entrypoint called run",
    )
    .await;
    assert!(env.bin().is_empty());

    // Unless the user knows better.
    let args = [&add("tools/data.txt")[..], &["--kind", "link"]].concat();
    env.ok(&args).await;
    assert_eq!(env.bin(), pairs(&[("data.txt", "kit/1.0/tools/data.txt")]));
    env.fails(
        &["entry", "add", "kit", "tools/run", "--as", "data.txt"],
        "data.txt already is an entrypoint of kit which runs tools/data.txt",
    )
    .await;

    // Which is remembered as well.
    env.kit("2.0", KIT);
    env.ok(&["update"]).await;
    assert_eq!(env.bin(), pairs(&[("data.txt", "kit/2.0/tools/data.txt")]));
}

#[tokio::test]
async fn go_before_automatic_ones() {
    let env = Env::new().await;
    env.kit("1.0", &["kit", "tools/run"]);
    env.ok(&["install", "owner/kit"]).await;
    env.release("tool", "1.0");
    env.ok(&["install", "owner/tool"]).await;
    let automatic = "kit   kit   1.0  link  automatic  kit\n";
    let tool = "tool  tool  1.0  link  automatic  tool\n";
    assert_eq!(env.entries().await, format!("{automatic}{tool}"));

    let args = ["entry", "add", "kit", "tools/run", "--as", "kit"];
    let output = env.ok(&args).await;
    assert!(
        output.stderr.contains("instead of the automatic one"),
        "{output:#?}"
    );
    assert_eq!(
        env.ok(&["entry", "list", "kit"]).await.stdout,
        "kit  kit  1.0  link  explicit  tools/run\n"
    );

    env.kit("2.0", &["kit", "tools/run"]);
    env.ok(&["update"]).await;
    let tool = ("tool", "tool/1.0/tool");
    assert_eq!(env.bin(), pairs(&[("kit", "kit/2.0/tools/run"), tool]));

    let output = env.ok(&["entry", "remove", "kit"]).await;
    assert!(
        output
            .stderr
            .contains("so the automatic one which links to kit is used again"),
        "{output:#?}"
    );
    assert_eq!(env.bin(), pairs(&[("kit", "kit/2.0/kit"), tool]));

    // Automatic ones stay removed, whichever version it is.
    env.ok(&["entry", "remove", "kit"]).await;
    env.fails(&["entry", "remove", "kit"], "is not an entrypoint")
        .await;
    assert_eq!(env.bin(), pairs(&[tool]));
    let output = env.ok(&["info", "kit"]).await;
    assert!(output.stdout.contains("  removed   kit\n"), "{output:#?}");

    env.ok(&["use", "kit@1.0"]).await;
    env.kit("3.0", &["kit"]);
    env.ok(&["update"]).await;
    env.ok(&["install", "owner/kit", "--force"]).await;
    assert_eq!(env.bin(), pairs(&[tool]));

    // Neither those of others nor what someone else has put there is replaced.
    let args = ["entry", "add", "kit", "kit", "--as", "tool", "--force"];
    env.fails(&args, "tool already is an entrypoint of tool")
        .await;
    env.put(env.path("bin/mine"), b"mine");
    let args = ["entry", "add", "kit", "kit", "--as", "mine"];
    env.fails_hinting(&args, "exists", &["use --force to replace what exists"])
        .await;
    assert_eq!(env.read(env.path("bin/mine")), b"mine");
    assert_eq!(
        env.entries().await,
        "tool  tool  1.0  link  automatic  tool\n"
    );
    env.ok(&[&args[..], &["--force"]].concat()).await;
    assert_eq!(env.bin(), pairs(&[("mine", "kit/3.0/kit"), tool]));
}

#[tokio::test]
async fn menu_goes_by_the_name() {
    let env = Env::new().await;
    release_vodka(&env, "0.6.1", 1);
    let args = ["install", "owner/vodka", "--platform", "windows"];
    env.ok(&[&args[..], &["--desktop"]].concat()).await;

    // Another name for the same program, which goes by what was decided about
    // the package.
    let path = "vodka-launcher.exe";
    let args = ["entry", "add", "vodka", path, "--as", "drink"];
    let output = env.answer(&args, &[]).await;
    assert!(output.ok, "{output:#?}");
    assert!(output.asked.is_empty(), "{output:#?}");

    let runs = |name: &str| {
        let text = env.text(&format!("share/applications/{name}.desktop"));
        let exec = format!("\nExec={}\n", env.path("bin").join(name).display());
        assert!(text.contains(&exec), "{text}");
    };
    runs("drink");
    runs("vodka-launcher");

    env.ok(&["entry", "remove", "vodka-launcher"]).await;
    runs("drink");
    assert!(!env.exists(env.path(crate::DESKTOP)));
    assert!(!env.exists(env.path(crate::ICON)));
    assert_eq!(env.commands(), ["drink", "vodka"]);

    release_vodka(&env, "0.7.0", 2);
    env.ok(&["update"]).await;
    runs("drink");
    assert_eq!(env.commands(), ["drink", "vodka"]);
    env.verifies().await;

    // Nothing is asked about what is only stowed, not even what it is for.
    let path = env.path("other-1.0.zip");
    env.put(&path, vodka_zip(1));
    let args = ["install", path.to_str().unwrap(), "--stow"];
    let output = env.answer(&args, &[]).await;
    assert!(output.ok, "{output:#?}");
    assert!(output.asked.is_empty(), "{output:#?}");
    let output = env
        .ok(&["entry", "add", "other", "vodka-launcher.exe"])
        .await;
    assert!(output.stderr.contains("use --desktop"), "{output:#?}");
}

#[tokio::test]
async fn updates_do_not_lose_any() {
    let env = Env::new().await;
    env.stowed().await;
    env.release("tool", "1.0");
    env.ok(&["install", "owner/tool"]).await;

    env.kit("1.1", KIT);
    env.ok(&["update"]).await;
    assert_eq!(env.commands(), ["app", "go.sh", "run", "tool"]);
    assert!(env.text("bin/go.sh").contains("kit/1.1/tools/go.sh"));
    let before = env.entries().await;

    // Others are updated regardless.
    env.kit("2.0", &["extra/app.exe"]);
    env.release("tool", "2.0");
    let output = env.fails(&["update"], "would disappear with kit 2.0").await;
    let expected =
        "\n  go.sh: there is no file at tools/go.sh\n  run: there is no file at tools/run\n";
    assert!(
        output.errors().iter().any(|e| e.contains(expected)),
        "{output:#?}"
    );
    let hint = "use --allow-missing go.sh --allow-missing run to";
    assert!(
        output.hints().iter().any(|h| h.starts_with(hint)),
        "{output:#?}"
    );
    // Where only the version of the other one has changed.
    let before = before.replace("tool  1.0", "tool  2.0");
    assert_eq!(env.entries().await, before);
    assert!(env.text("bin/go.sh").contains("kit/1.1/tools/go.sh"));
    assert!(!env.exists(env.package("kit/2.0")));
    assert_eq!(env.read(env.path("bin/tool")), program("2.0"));
    env.verifies().await;

    // Some of them is not enough, and all of them are still named.
    let some = ["update", "--allow-missing", "run"];
    env.fails_hinting(
        &some,
        "",
        &["use --allow-missing go.sh --allow-missing run"],
    )
    .await;
    assert_eq!(env.entries().await, before);

    // One that is not missing does not matter.
    let all = ["--allow-missing", "go.sh", "--allow-missing", "app"];
    let output = env.ok(&[&some[..], &all].concat()).await;
    assert!(
        output
            .stderr
            .contains("kit: the entrypoint run is gone, since there is no file at tools/run"),
        "{output:#?}"
    );
    assert_eq!(env.commands(), ["app", "tool"]);
    assert!(env.text("bin/app").contains("kit/2.0/extra/app.exe"));

    // They are forgotten, so they do not come back.
    env.kit("3.0", KIT);
    env.ok(&["update"]).await;
    assert_eq!(env.commands(), ["app", "tool"]);
}

#[tokio::test]
async fn other_ways_to_switch_do_not_lose_any() {
    let env = Env::new().await;
    env.kit("1.0", &["kit"]);
    env.ok(&["install", "owner/kit"]).await;
    env.kit("2.0", &["kit", "tools/run"]);
    env.ok(&["update"]).await;
    env.ok(&["entry", "add", "kit", "tools/run"]).await;

    let before = env.bin();

    for args in [
        &["use", "kit@1.0"][..],
        &["install", "owner/kit@v1.0"],
        &["install", "owner/kit@v1.0", "--force"],
        &["install", "owner/kit@v1.0", "--stow"],
    ] {
        env.fails_hinting(args, "", &["use --allow-missing run"])
            .await;
        assert_eq!(env.bin(), before);
        env.verifies().await;
    }

    let output = env.ok(&["inspect", "owner/kit@v1.0"]).await;
    assert!(
        output
            .stdout
            .contains("\nentrypoints which would disappear:\n  run: "),
        "{output:#?}"
    );

    env.ok(&["use", "kit@1.0", "--allow-missing", "run"]).await;
    assert_eq!(env.bin(), pairs(&[("kit", "kit/1.0/kit")]));
    env.ok(&["use", "kit@2.0"]).await;
    assert_eq!(env.bin(), pairs(&[("kit", "kit/2.0/kit")]));
}

#[tokio::test]
async fn what_changes_into_something_else() {
    let env = Env::new().await;

    let release = |version: &str, item: Item<'_>| {
        let name = format!("kit-{version}-{}.tar.gz", target());
        let data = tar_gz(&[Item::Program("kit", program(version)), item]);
        let asset = Asset::new(&name, data);
        env.server
            .release("owner/kit", &format!("v{version}"), vec![asset]);
    };

    release("1.0", Item::Script("x/run", b"#!/bin/sh\n"));
    env.ok(&["install", "owner/kit"]).await;
    env.ok(&["entry", "add", "kit", "x/run"]).await;
    assert!(env.text("bin/run").contains("kit/1.0/x/run"));

    release("2.0", Item::Program("x/run", program("2.0")));
    env.ok(&["update"]).await;
    assert_eq!(env.read(env.path("bin/run")), program("2.0"));

    // Something is there, but it can't be run.
    release("3.0", Item::File("x/run", b"text"));
    env.fails(&["update"], "run: x/run is not a program").await;

    env.ok(&["entry", "edit", "run", "--kind", "link"]).await;
    env.ok(&["update"]).await;
    assert_eq!(env.read(env.path("bin/run")), b"text");
}

#[tokio::test]
async fn without_a_version_in_use() {
    let env = Env::new().await;
    env.stowed().await;
    env.kit("2.0", KIT);
    env.ok(&["update"]).await;
    env.ok(&["remove", "kit@2.0"]).await;
    assert!(env.bin().is_empty());

    let entries = env.entries().await;
    assert!(entries.contains("run    kit  -  -  explicit"), "{entries}");
    let args = ["entry", "add", "kit", "tools/other"];
    let hint = "use one of them first with `stuva use kit@<version>`";
    env.fails_hinting(&args, "only installed: 1.0", &[hint])
        .await;
    env.ok(&["use", "kit@1.0"]).await;
    assert_eq!(env.commands(), ["app", "go.sh", "run"]);
}

#[tokio::test]
async fn broken_ones_do_not_get_in_the_way() {
    let env = Env::new().await;
    env.stowed().await;
    env.remove(env.package("kit/1.0/tools/run"));
    env.remove(env.package("kit/1.0/extra/app.exe"));

    // Those that are left are not forgotten by changing another one.
    let output = env.ok(&["entry", "remove", "run"]).await;
    assert!(
        output.stderr.contains("app is not exposed for now"),
        "{output:#?}"
    );
    assert_eq!(env.commands(), ["go.sh"]);
    assert!(env.entries().await.contains("app    kit"));

    env.ok(&["install", "owner/kit", "--force"]).await;
    assert_eq!(env.commands(), ["app", "go.sh"]);
    env.verifies().await;
}

/// Fail every change that a command makes one at a time, after which everything
/// has to be like it was before.
async fn failing(args: &[&str]) {
    let mut failures = 0;

    for after in 0.. {
        let env = Env::new().await;
        env.kit("1.0", KIT);
        env.ok(&["install", "owner/kit", "--stow"]).await;
        let add = ["entry", "add", "kit", "extra/app.exe", "--desktop"];
        env.ok(&add).await;
        env.ok(&["entry", "add", "kit", "tools/run"]).await;
        env.kit("2.0", &["extra/app.exe"]);

        let state = || {
            let files = [env.path("bin"), env.path("share/applications")];
            files
                .iter()
                .flat_map(|dir| env.fs.list(dir))
                .map(|path| (env.read(&path), path))
                .collect::<Vec<_>>()
        };

        let before = (state(), env.entries().await);

        let _ = env.fs.fail(after, 1);
        let output = env.run(args).await;
        let _ = env.fs.fail(0, 0);

        env.verifies().await;

        if output.ok {
            assert_ne!((state(), env.entries().await), before, "{output:#?}");

            // Something which does not matter can fail without anything else
            // doing so.
            if after > 60 {
                break;
            }
        } else {
            assert_eq!((state(), env.entries().await), before, "{output:#?}");
            failures += 1;
        }
    }

    assert!(failures > 4, "{failures}");
}

#[tokio::test]
async fn failing_to_add_is_undone() {
    failing(&["entry", "add", "kit", "tools/go.sh"]).await;
}

#[tokio::test]
async fn failing_to_remove_is_undone() {
    failing(&["entry", "remove", "app"]).await;
}

#[tokio::test]
async fn failing_to_update_keeps_them() {
    failing(&["update", "--allow-missing", "run"]).await;
}

/// What things are run by is what they are told apart by, so no two packages
/// can have the same, even if one of them is not exposed.
#[tokio::test]
async fn names_are_unique() {
    let env = Env::new().await;
    env.release("tool", "1.0");
    env.ok(&["install", "owner/tool"]).await;
    env.stowed().await;
    let before = env.entries().await;

    let taken = "tool already is an entrypoint of tool";
    let args = ["entry", "add", "kit", "tools/other", "--as", "tool"];
    env.fails_hinting(&args, taken, &["use --as to run it by another name"])
        .await;
    env.fails(&["entry", "edit", "run", "--as", "tool"], taken)
        .await;
    assert_eq!(env.entries().await, before);

    // So that only the name is needed to change one.
    env.ok(&["entry", "edit", "run", "--as", "kit-run"]).await;
    env.ok(&["entry", "remove", "tool"]).await;
    let entries = env.entries().await;
    assert!(entries.contains("kit-run  kit"), "{entries}");
    assert!(
        !entries.lines().any(|l| l.starts_with("tool ")),
        "{entries}"
    );
}

/// What a package comes with is not run by a name that another package already
/// runs, which does not keep it from being installed.
#[tokio::test]
async fn names_taken_by_others() {
    let env = Env::new().await;
    env.release("tool", "1.0");
    env.ok(&["install", "owner/tool"]).await;

    let path = env.path("other-2.0.tar.gz");
    let items = [
        Item::Program("other-2.0/bin/tool", program("2.0")),
        Item::Program("other-2.0/bin/helper", program("2.0")),
    ];
    env.put(&path, tar_gz(&items));
    let path = path.to_str().unwrap();

    let output = env.ok(&["inspect", path]).await.stdout;
    let taken = "\nnot run by their names, since other packages are:\n  bin/tool: tool runs tool\n";
    assert!(output.contains(taken), "{output}");

    let output = env.ok(&["install", path]).await;
    let warning = "other: bin/tool is not run by tool, since tool runs something by that name";
    assert!(output.stderr.contains(warning), "{output:#?}");
    let hint = "run it by another name with `stuva entry add other bin/tool --as <NAME>`";
    assert!(output.hints().contains(&hint), "{output:#?}");
    assert_eq!(env.read(env.path("bin/tool")), program("1.0"));

    let entries = env.entries().await;
    let names = |entries: &str| {
        let lines = entries.lines();
        let names = lines.map(|line| {
            line.split_whitespace()
                .take(2)
                .collect::<Vec<_>>()
                .join(" ")
        });
        names.collect::<Vec<_>>()
    };
    assert_eq!(names(&entries), ["helper other", "tool tool"]);

    // Which the hint does, after which it is not told about again.
    env.ok(&["entry", "add", "other", "bin/tool", "--as", "other-tool"])
        .await;
    assert_eq!(env.read(env.path("bin/other-tool")), program("2.0"));
    let output = env.ok(&["install", path, "--force"]).await;
    assert!(!output.stderr.contains("is not run by"), "{output:#?}");
    let entries = env.entries().await;
    assert_eq!(
        names(&entries),
        ["helper other", "other-tool other", "tool tool"]
    );
    env.verifies().await;

    // Once nothing else runs it, it is.
    env.ok(&["remove", "tool"]).await;
    env.ok(&["install", path, "--force"]).await;
    assert_eq!(env.read(env.path("bin/tool")), program("2.0"));
    env.verifies().await;
}

/// What is left out since a file is in the way does not get in the way of
/// anything else that is done.
#[tokio::test]
async fn left_out_for_files_in_the_way() {
    let env = Env::new().await;
    let items = [
        Item::Program("blender-5.2.1/blender", program("5.2.1")),
        Item::Program("blender-5.2.1/thumbnailer", program("5.2.1")),
    ];
    let path = env.path("blender-5.2.1-blahbha.tar.gz");
    env.put(&path, tar_gz(&items));
    let path = path.to_str().unwrap();
    env.put(env.path("bin/blender"), b"mine");
    let mine = || assert_eq!(env.read(env.path("bin/blender")), b"mine");

    // It is only told about when trying it out.
    let output = env.ok(&["install", path, "--dry-run"]).await;
    assert!(output.stderr.contains("bin/blender exists"), "{output:#?}");
    assert_eq!(env.ok(&["list"]).await.stdout, "");

    env.ok(&["install", path]).await;
    let list = env.ok(&["list"]).await.stdout;
    assert!(list.contains("*  blender  5.2.1"), "{list}");
    assert_eq!(env.commands(), ["blender", "thumbnailer"]);
    mine();

    // Asking for something that is in the way still fails.
    env.put(env.path("bin/taken"), b"mine");
    let args = ["entry", "add", "blender", "thumbnailer", "--as", "taken"];
    env.fails_hinting(&args, "bin/taken exists", &["use --force to replace"])
        .await;

    env.ok(&["entry", "add", "blender", "thumbnailer", "--as", "thumbs"])
        .await;
    let args = ["entry", "add", "blender", "blender", "--as", "blender5"];
    env.ok(&args).await;
    assert_eq!(env.read(env.path("bin/blender5")), program("5.2.1"));

    // There is nothing more to tell once it is run by another name.
    let output = env.ok(&["use", "blender@5.2.1"]).await;
    assert!(!output.stderr.contains("is not run by"), "{output:#?}");
    env.ok(&["rename", "blender", "b3d"]).await;
    mine();
    env.verifies().await;

    // It is replaced if that is asked for, and run by its name.
    env.ok(&["use", "b3d@5.2.1", "--force"]).await;
    assert_eq!(env.read(env.path("bin/blender")), program("5.2.1"));
    env.verifies().await;
}

/// What something is run by can be changed on its own, and stays changed.
#[tokio::test]
async fn renaming() {
    let env = Env::new().await;
    env.release("tool", "1.0");
    env.ok(&["install", "owner/tool"]).await;
    env.stowed().await;

    let output = env.ok(&["entry", "rename", "tool", "t"]).await;
    assert!(
        output.told("Changed tool to t in tool 1.0, which links to tool\n"),
        "{output:#?}"
    );
    assert!(env.exists(env.path("bin/t")));
    assert!(!env.exists(env.path("bin/tool")));
    env.verifies().await;

    // By the alias, and with --dry-run.
    let before = env.bin();
    env.ok(&["entry", "mv", "t", "other", "--dry-run"]).await;
    assert_eq!(env.bin(), before);

    // Not to something that is taken, here or elsewhere.
    let taken = "run already is an entrypoint of kit";
    env.fails(&["entry", "mv", "t", "run"], taken).await;
    env.fails(
        &["entry", "rename", "nothing", "x"],
        "there is no entrypoint called nothing",
    )
    .await;
    assert_eq!(env.bin(), before);

    // It is still what it is called after an update.
    env.release("tool", "2.0");
    env.ok(&["update"]).await;
    let entries = env.entries().await;
    assert!(
        entries.lines().any(|line| line.starts_with("t ")),
        "{entries}"
    );
    assert!(
        !entries.lines().any(|line| line.starts_with("tool ")),
        "{entries}"
    );
    env.verifies().await;
}
