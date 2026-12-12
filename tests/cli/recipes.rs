//! Kinds of projects that there is a recipe for.

use crate::fixtures::{Item, program, tar_gz, target, zip};
use crate::server::Asset;
use crate::windows::windows_program;
use crate::{Env, pairs};

/// Goes by the files of a release, and by those in the archive.
const SCRIPTS: &str = r#"
description = "Program with its own scripts"
notes = "Run {name}-setup once before the first start."

[release]
detect = ["*-FULL.zip", "*-UPDATE.zip"]
asset = "*-FULL.zip"

[archive]
detect = ["scripts/run.sh", "win/*.exe"]

[programs]
"{name}" = "scripts/run.sh"
"{name}-setup" = "scripts/setup.sh"
"#;

/// Goes by the archive only.
const PLAIN: &str = r#"
description = "Program with a script to start it"

[archive]
detect = ["scripts/run.sh"]

[programs]
"{name}-start" = "scripts/run.sh"
"#;

/// Goes by the release only, and wants something else from it.
const UPDATES: &str = r#"
description = "Only what has changed"

[release]
detect = ["*-FULL.zip", "*-UPDATE.zip"]
asset = "*-UPDATE.zip"
"#;

/// The same files as a program for Windows which has its own scripts for Linux.
#[cfg(target_os = "linux")]
fn larp(version: &str) -> Vec<u8> {
    zip(&[
        Item::File("Larp/README-LINUX.txt", version.as_bytes()),
        Item::File("Larp/bin/D3D12/D3D12Core.dll", b"dll"),
        Item::File("Larp/bin/larp.exe", &windows_program(true, None, &[])),
        Item::File("Larp/bin/shader-replace/0123.pixel.dxil", b"shader"),
        Item::File("Larp/configure.cmd", b"@echo off"),
        Item::Script("Larp/linux/build.sh", b"#!/usr/bin/env bash\n"),
        Item::Script("Larp/linux/common.sh", b"# Shared helpers\n"),
        Item::File("Larp/linux/config.example.env", b"# Settings\n"),
        Item::Script("Larp/linux/run.sh", b"#!/usr/bin/env bash\n"),
        Item::Script("Larp/linux/setup.sh", b"#!/usr/bin/env bash\n"),
        Item::Script("Larp/linux/tests/a.sh", b"#!/usr/bin/env bash\n"),
    ])
}

/// What is only meant to go on top of the rest.
#[cfg(target_os = "linux")]
fn larp_update(version: &str) -> Vec<u8> {
    zip(&[
        Item::File("INSTALL-UPDATE.txt", version.as_bytes()),
        Item::File("Larp/bin/larp.exe", &windows_program(true, None, &[])),
        Item::Script("Larp/linux/run.sh", b"#!/usr/bin/env bash\n"),
        Item::Script("Larp/linux/setup.sh", b"#!/usr/bin/env bash\n"),
    ])
}

/// Release it for each of the given platforms, as they are in file names.
#[cfg(target_os = "linux")]
pub(crate) fn release_larp(env: &Env, tag: &str, platforms: &[&str]) {
    let mut assets = Vec::new();

    for platform in platforms {
        for (kind, data) in [("FULL", larp(tag)), ("UPDATE", larp_update(tag))] {
            assets.push(Asset::new(
                &format!("larp-{tag}-{platform}-{kind}.zip"),
                data,
            ));
        }
    }

    let pre = tag.contains("-rc.");
    env.server.release_with("owner/larp", tag, pre, assets);
}

fn app(version: &str) -> Vec<u8> {
    zip(&[
        Item::Script("game/scripts/run.sh", b"#!/bin/sh\n"),
        Item::Script("game/scripts/setup.sh", b"#!/bin/sh\n"),
        Item::File("game/win/app.exe", &windows_program(false, None, &[])),
        Item::File("game/version", version.as_bytes()),
    ])
}

fn full(version: &str) -> Asset {
    Asset::new(&format!("game-{version}-FULL.zip"), app(version))
}

/// What is in it could be installed, but is of no use on its own.
fn update(version: &str) -> Asset {
    let data = zip(&[Item::Program("patch", program(version))]);
    Asset::new(&format!("game-{version}-UPDATE.zip"), data)
}

impl Env {
    fn recipe(&self, name: &str, text: &str) {
        self.put(self.recipe_path(name), text);
    }

    fn recipe_path(&self, name: &str) -> std::path::PathBuf {
        self.path(&format!("config/stuva/recipes/{name}.toml"))
    }

    fn app(&self, version: &str, assets: Vec<Asset>) {
        self.server.release("owner/game", version, assets);
    }
}

#[tokio::test]
async fn one_that_matches_is_used() {
    let env = Env::new().await;
    env.recipe("scripts", SCRIPTS);
    env.release("tool", "1.0");
    env.app("v1.0", vec![full("1.0"), update("1.0")]);

    let output = env.ok(&["install", "owner/game", "owner/tool"]).await;

    for expected in [
        "game: using the recipe scripts (Program with its own scripts)",
        "game: Run game-setup once before the first start.",
        "✓ Installed game 1.0 (game, game-setup)",
    ] {
        assert!(output.stderr.contains(expected), "{output:#?}");
    }

    assert!(!output.stderr.contains("tool: using"), "{output:#?}");
    assert_eq!(env.commands(), ["game", "game-setup", "tool"]);
    let script = env.text("bin/game");
    let path = env.unpacked("game/1.0/scripts/run.sh");
    assert!(
        script.contains(&format!("exec '{}'", path.display())),
        "{script}"
    );
    assert_eq!(env.ok(&["verify", "game"]).await.stdout, "game 1.0: ok\n");

    // The same goes for updates, where a release that lacks what it is about
    // is skipped.
    env.app("v1.1", vec![update("1.1"), full("1.1")]);
    env.app("v1.2", vec![update("1.2")]);
    let output = env.ok(&["outdated"]).await;
    assert_eq!(output.stdout, "game  1.0  ->  1.1\n");
    let expected =
        "skipping v1.2 of owner/game by the recipe scripts, since v1.2 has no file like *-FULL.zip";
    assert!(output.stderr.contains(expected), "{output:#?}");
    env.ok(&["update"]).await;
    assert!(env.text("bin/game").contains("game/1.1/scripts/run.sh"));
    assert_eq!(env.ok(&["outdated"]).await.stdout, "");

    // And for installing it without any of it being there.
    env.ok(&["remove", "game"]).await;
    let output = env.ok(&["install", "owner/game"]).await;
    let expected = "using v1.1 of owner/game by the recipe scripts";
    assert!(output.stderr.contains(expected), "{output:#?}");
    assert!(output.stderr.contains("Installed game 1.1"), "{output:#?}");

    // It was not up to the user, so nothing is remembered about it.
    env.ok(&["remove", "game"]).await;
    env.ok(&["install", "owner/game@v1.1"]).await;
    env.remove(env.recipe_path("scripts"));
    env.app("v1.3", vec![update("1.3")]);
    env.ok(&["update"]).await;
    assert_eq!(env.commands(), ["patch", "tool"]);
}

#[tokio::test]
async fn archive_narrows_it_down() {
    let env = Env::new().await;
    env.recipe("scripts", SCRIPTS);
    let other = SCRIPTS
        .replace("win/*.exe", "win/*.dll")
        .replace("its own", "other");
    env.recipe("other", &other);
    env.app("v1.0", vec![full("1.0"), update("1.0")]);

    // They agree on the file, and only one of them on what is in it.
    let output = env.ok(&["install", "owner/game"]).await;
    assert!(output.stderr.contains("recipe scripts"), "{output:#?}");

    let output = env.ok(&["inspect", "owner/game"]).await;
    for expected in [
        "recipe    scripts (Program with its own scripts)\n  strategy  recipe\n",
        "bin/game runs scripts/run.sh",
        "Run game-setup once",
        "\nrecipes:\n  scripts matches, and is used\n  other does not match: the archive has no file like win/*.dll\n",
    ] {
        assert!(output.stdout.contains(expected), "{expected}: {output:#?}");
    }
}

#[tokio::test]
async fn several_are_asked_about() {
    let env = Env::new().await;
    env.recipe("scripts", SCRIPTS);
    env.recipe("plain", PLAIN);
    env.app("v1.0", vec![full("1.0"), update("1.0")]);

    // There is no one to ask.
    let args = ["install", "owner/game"];
    let list =
        "  plain: Program with a script to start it\n  scripts: Program with its own scripts\n";
    for args in [args, ["inspect", "owner/game"]] {
        let output = env.fails(&args, "--recipe").await;
        assert!(output.stderr.contains(list), "{output:#?}");
        assert!(env.bin().is_empty());
    }

    // Nor is there an answer.
    for answer in ["", "\n", "7\n", "x\n\n"] {
        let output = env.answer(&args, answer).await;
        assert!(!output.ok, "{output:#?}");
        assert!(output.stderr.contains("--recipe"), "{output:#?}");
    }

    // With none of them, the file is also not picked by what they say.
    let output = env.answer(&args, "3\n").await;
    assert!(!output.ok, "{output:#?}");
    assert!(output.stderr.contains("use --asset"), "{output:#?}");
    assert!(env.bin().is_empty());

    let output = env.answer(&args, "0\n2\n").await;
    assert!(output.ok, "{output:#?}");
    let question = "game-1.0-FULL.zip could be more than one kind of project:\n  1) plain: Program with a script to start it\n  2) scripts: Program with its own scripts\n  3) none of these\nWhich one is it? [1-3] Which one is it? [1-3] ";
    assert!(output.stderr.contains(question), "{output:#?}");
    assert_eq!(env.commands(), ["game", "game-setup"]);
    let output = env.ok(&["info", "game"]).await;
    let expected = "  menu      no\n  recipe    scripts, as chosen\n";
    assert!(output.stdout.contains(expected), "{output:#?}");

    // The answer goes for whatever is done with it from here on.
    env.ok(&["install", "owner/game", "--force"]).await;
    env.app("v1.1", vec![full("1.1"), update("1.1")]);
    env.ok(&["update"]).await;
    assert_eq!(env.commands(), ["game", "game-setup"]);

    // Until there is another one, for which nothing is unpacked again.
    let output = env.ok(&[&args[..], &["--recipe", "plain"]].concat()).await;
    assert!(
        output.stderr.contains("Changed how game 1.1"),
        "{output:#?}"
    );
    assert_eq!(env.commands(), ["game-start"]);
    env.app("v1.2", vec![full("1.2"), update("1.2")]);
    env.ok(&["update"]).await;
    assert_eq!(env.commands(), ["game-start"]);

    env.ok(&["remove", "game"]).await;
    env.fails(&args, "several recipes match").await;

    let output = env
        .ok(&["inspect", "owner/game", "--recipe", "plain"])
        .await;
    let expected = "\nrecipes:\n  plain matches, and is used\n  scripts matches, and is not used\n";
    assert!(output.stdout.contains(expected), "{output:#?}");
}

#[tokio::test]
async fn asks_before_downloading_if_it_matters() {
    let env = Env::new().await;
    env.recipe("scripts", SCRIPTS);
    env.recipe("updates", UPDATES);
    env.app("v1.0", vec![full("1.0"), update("1.0")]);

    let args = ["install", "owner/game"];
    env.fails(&args, "several recipes match v1.0 of owner/game")
        .await;
    assert_eq!(env.server.downloads(), 0);

    let output = env.answer(&args, "2\n").await;
    assert!(output.ok, "{output:#?}");
    assert_eq!(env.commands(), ["patch"]);
    assert_eq!(env.cached(), ["game-1.0-UPDATE.zip"]);

    // Updates stay with it.
    env.app("v1.1", vec![full("1.1"), update("1.1")]);
    env.ok(&["update"]).await;
    assert_eq!(env.server.downloads(), 2);
    assert_eq!(env.bin(), pairs(&[("patch", "game/1.1/patch")]));
}

#[tokio::test]
async fn none_can_be_used() {
    let env = Env::new().await;
    env.recipe("plain", PLAIN);

    let release = |version: &str| {
        let data = tar_gz(&[
            Item::Program("tool", program(version)),
            Item::Script("scripts/run.sh", b"#!/bin/sh\n"),
        ]);
        let asset = Asset::new(&format!("tool-{version}-{}.tar.gz", target()), data);
        env.server.release("owner/tool", version, vec![asset]);
    };

    release("1.0");
    env.ok(&["install", "owner/tool"]).await;
    assert_eq!(env.commands(), ["tool-start"]);
    let output = env.ok(&["info", "tool"]).await;
    assert!(!output.stdout.contains("recipe"), "{output:#?}");

    env.ok(&["install", "owner/tool", "--recipe", "none"]).await;
    assert_eq!(env.commands(), ["tool"]);
    let output = env.ok(&["info", "tool"]).await;
    let expected = "  recipe    none, as chosen\n";
    assert!(output.stdout.contains(expected), "{output:#?}");

    release("1.1");
    env.ok(&["update"]).await;
    assert_eq!(env.bin(), pairs(&[("tool", "tool/1.1/tool")]));
    let output = env.ok(&["inspect", "owner/tool"]).await;
    let expected = "strategy  flat\n";
    assert!(output.stdout.contains(expected), "{output:#?}");
    let expected = "plain matches, and is not used";
    assert!(output.stdout.contains(expected), "{output:#?}");

    // It is also one of the answers.
    env.ok(&["remove", "tool"]).await;
    env.recipe("other", PLAIN);
    let output = env.answer(&["install", "owner/tool"], "3\n").await;
    assert!(output.ok, "{output:#?}");
    assert_eq!(env.commands(), ["tool"]);
}

#[tokio::test]
async fn failing_leaves_what_is_installed() {
    let env = Env::new().await;
    env.recipe("scripts", SCRIPTS);
    env.app("v1.0", vec![full("1.0"), update("1.0")]);
    env.ok(&["install", "owner/game", "--recipe", "scripts"])
        .await;

    // Nothing that is newer has what it goes by.
    env.app("v1.1", vec![update("1.1")]);
    let expected = "the recipe scripts does not match v1.1 of owner/game, since v1.1 has no file like *-FULL.zip";
    env.fails(&["outdated"], expected).await;
    env.fails(&["update"], expected).await;
    env.fails(&["install", "owner/game@v1.1"], expected).await;

    // What is in the archive is no longer the same.
    let data = zip(&[
        Item::Script("scripts/run.sh", b"#!/bin/sh\n"),
        Item::File("README.md", b"readme"),
    ]);
    let changed = Asset::new("game-1.2-FULL.zip", data);
    env.app("v1.2", vec![changed, update("1.2")]);
    let expected = "the recipe scripts does not match game-1.2-FULL.zip, since the archive has no file like win/*.exe";
    env.fails(&["update"], expected).await;

    // It still matches, but one of the programs is gone.
    let data = zip(&[
        Item::Script("scripts/run.sh", b"#!/bin/sh\n"),
        Item::File("win/app.exe", &windows_program(false, None, &[])),
    ]);
    let changed = Asset::new("game-1.3-FULL.zip", data);
    env.app("v1.3", vec![changed, update("1.3")]);
    let output = env.fails(&["update"], "the recipe scripts does not").await;
    let expected = "scripts/setup.sh is missing";
    assert!(output.stderr.contains(expected), "{output:#?}");

    // The recipe itself is gone.
    env.remove(env.recipe_path("scripts"));
    env.fails(&["update"], "there is no recipe called scripts")
        .await;

    assert_eq!(env.ok(&["list"]).await.stdout.lines().count(), 1);
    assert!(env.text("bin/game").contains("game/1.0/scripts/run.sh"));
    assert_eq!(env.ok(&["verify"]).await.stdout, "game 1.0: ok\n");
}

#[tokio::test]
async fn archives_that_do_not_fit_are_passed_over() {
    let env = Env::new().await;
    env.recipe("scripts", SCRIPTS);

    // The release looks right, but is of something else.
    let data = zip(&[Item::File("data", b"data")]);
    let native = tar_gz(&[Item::Program("game", program("1.0"))]);
    let name = format!("game-1.0-{}.tar.gz", target());
    env.app(
        "v1.0",
        vec![
            Asset::new("game-1.0-FULL.zip", data.clone()),
            update("1.0"),
            Asset::new(&name, native),
        ],
    );

    let output = env.ok(&["install", "owner/game"]).await;
    assert!(!output.stderr.contains("using the recipe"), "{output:#?}");
    assert_eq!(env.bin(), pairs(&[("game", "game/1.0/game")]));

    // There is nothing else in it.
    let files = vec![
        Asset::new("other-FULL.zip", data.clone()),
        Asset::new("other-windows-UPDATE.zip", data),
    ];
    env.server.release("owner/other", "v1.0", files);
    let output = env
        .run(&["install", "owner/other", "--platform", "windows"])
        .await;
    assert!(!output.ok, "{output:#?}");
    assert!(env.commands() == ["game"]);
}

#[tokio::test]
async fn flags_go_first() {
    let env = Env::new().await;
    env.recipe("scripts", SCRIPTS);
    env.app("v1.0", vec![full("1.0"), update("1.0")]);

    env.ok(&["install", "owner/game", "--asset", "UPDATE"])
        .await;
    assert_eq!(env.commands(), ["patch"]);
    env.ok(&["remove", "game"]).await;

    env.ok(&["install", "owner/game", "--as", "mine@2"]).await;
    assert_eq!(env.commands(), ["mine", "mine-setup"]);

    let args = ["install", "owner/game", "--recipe", "missing"];
    env.fails(&args, "use --recipe with one of: ").await;
}

#[tokio::test]
async fn files_without_a_release() {
    let env = Env::new().await;
    env.recipe("scripts", SCRIPTS);
    env.recipe("updates", UPDATES);

    let path = env.path("game-1.0.zip");
    env.put(&path, app("1.0"));
    let path = path.to_str().unwrap();

    env.ok(&["install", path]).await;
    assert_eq!(env.commands(), ["game", "game-setup"]);

    let args = ["install", path, "--recipe", "updates", "--force"];
    let expected = "does not match game-1.0.zip, since it goes by what else is in a release";
    env.fails(&args, expected).await;
}

#[tokio::test]
async fn windows_is_still_asked_about() {
    const QUESTION: &str = "Install it to be run through Wine?";

    let env = Env::new().await;
    let exe = PLAIN.replace("scripts/run.sh", "win/app.exe");
    env.recipe("exe", &exe);

    let path = env.path("game-1.0.zip");
    env.put(&path, app("1.0"));
    let path = path.to_str().unwrap();

    let output = env.fails(&["install", path], "the recipe exe does").await;
    let expected = "--platform windows";
    assert!(output.stderr.contains(expected), "{output:#?}");

    let output = env.answer(&["install", path], "n\n").await;
    assert!(
        !output.ok && output.stderr.contains(QUESTION),
        "{output:#?}"
    );

    let output = env.answer(&["install", path], "y\n").await;
    assert!(output.ok && output.stderr.contains(QUESTION), "{output:#?}");
    assert_eq!(env.commands(), ["game-start"]);
    assert!(env.text("bin/game-start").contains("win/app.exe"));

    // There is no reason to for something that runs here.
    env.ok(&["remove", "game"]).await;
    env.recipe("exe", PLAIN);
    let output = env.answer(&["install", path], "").await;
    assert!(output.ok, "{output:#?}");
    assert!(!output.stderr.contains(QUESTION), "{output:#?}");
}

#[tokio::test]
async fn invalid_ones_are_named() {
    let env = Env::new().await;
    env.release("tool", "1.0");
    env.recipe("broken", "description = ");

    let path = env.recipe_path("broken");
    let path = path.to_str().unwrap();
    env.fails(&["install", "owner/tool"], path).await;
    env.fails(&["inspect", "owner/tool"], path).await;

    // What does not need them works.
    env.ok(&["list"]).await;

    // Text in them is made safe to show.
    env.recipe("broken", &PLAIN.replace("Program", "\\u001b[31mProgram"));
    let file = env.path("game-1.0.zip");
    env.put(&file, app("1.0"));
    let file = file.to_str().unwrap();
    for args in [["inspect", file], ["install", file]] {
        let output = env.ok(&args).await;
        let text = format!("{}{}", output.stdout, output.stderr);
        assert!(text.contains("[31mProgram"), "{output:#?}");
        assert!(!text.contains('\u{1b}'), "{output:#?}");
    }
}

#[tokio::test]
#[cfg(target_os = "linux")]
async fn windows_program_with_scripts_for_linux() {
    const NOTE: &str = "larp: Run larp-setup once before the first start.";

    let env = Env::new().await;
    release_larp(&env, "v1.3.1-linux-rc.3", &["linux"]);
    release_larp(&env, "v1.3.1-linux-rc.4", &["linux"]);
    release_larp(&env, "v1.3.1-rc.4", &["windows"]);

    let output = env.ok(&["install", "owner/larp@v1.3.1-linux-rc.3"]).await;
    let expected = "Installed larp 1.3.1-linux-rc.3 (larp, larp-setup)";
    assert!(output.stderr.contains(expected), "{output:#?}");
    assert!(output.stderr.contains(NOTE), "{output:#?}");

    // Release candidates are told apart, and those for Windows passed over.
    assert_eq!(env.ok(&["outdated"]).await.stdout, "");
    let output = env.ok(&["update", "--pre"]).await;
    let expected = "Installed larp 1.3.1-linux-rc.4, up from 1.3.1-linux-rc.3";
    assert!(output.stderr.contains(expected), "{output:#?}");
    assert!(!output.stderr.contains(NOTE), "{output:#?}");

    release_larp(
        &env,
        "v1.3.1",
        &[
            "amd-windows-amd",
            "arc-windows-arc",
            "linux-linux",
            "windows",
        ],
    );
    let output = env.ok(&["update"]).await;
    let expected = "Installed larp 1.3.1, up from 1.3.1-linux-rc.4";
    assert!(output.stderr.contains(expected), "{output:#?}");
    assert!(!output.stderr.contains(NOTE), "{output:#?}");

    let prefix = env.path("share/stuva/prefixes/larp");

    for (program, script) in [("larp", "run.sh"), ("larp-setup", "setup.sh")] {
        let text = env.text(&format!("bin/{program}"));
        let path = env.unpacked("larp/1.3.1/linux").join(script);
        for expected in [
            format!("\nwine_prefix='{}/scripts'\n", prefix.display()),
            format!("\nexec '{}' \"$@\"\n", path.display()),
        ] {
            assert!(text.contains(&expected), "{text}");
        }
    }

    // Only that prefix is of any use here.
    let output = env.ok(&["info", "larp"]).await;
    let expected = format!(
        "  prefixes\n    scripts   {}/scripts (not used yet)\n\n",
        prefix.display()
    );
    assert!(output.stdout.contains(&expected), "{output:#?}");

    env.put(prefix.join("scripts/pfx/system.reg"), b"");
    env.put(env.path("share/larp/data/save"), b"saved");
    let output = env.ok(&["info", "larp"]).await;
    let expected = expected.replace(" (not used yet)", "");
    assert!(output.stdout.contains(&expected), "{output:#?}");

    // What the scripts keep elsewhere is not up to stuva.
    env.ok(&["remove", "larp"]).await;
    assert!(!env.exists(&prefix));
    assert!(env.exists(env.path("share/larp/data/save")));

    let output = env.ok(&["install", "owner/larp"]).await;
    assert!(output.stderr.contains(NOTE), "{output:#?}");
}

/// A program for Windows with a launcher, which saves next to itself.
#[cfg(target_os = "linux")]
fn vodka(defaults: &str) -> Vec<u8> {
    zip(&[
        Item::File("vodka.exe", &windows_program(true, None, &[])),
        Item::File("vodka-launcher.exe", &windows_program(true, None, &[])),
        Item::File("README.md", b"readme"),
        Item::File("defaults.ini", defaults.as_bytes()),
        Item::File("shader-replace/0123.pixel.dxil", b"shader"),
        Item::File("shader-replace/0123.pixel.views", b"views"),
    ])
}

#[tokio::test]
#[cfg(target_os = "linux")]
async fn recipes_tell_what_to_keep() {
    const SAVED: &[&str] = &[
        "RTX40MFG-UI.ini",
        "ultrawide/uw-options.ini",
        "mods/hats/hat.pak",
        "data/1/settings.ini",
        "dlss/nvngx_dlss.dll",
    ];

    let env = Env::new().await;

    let release = |version: &str, defaults: &str| {
        let asset = Asset::new("vodka-win64.zip", vodka(defaults));
        env.server.release("owner/vodka", version, vec![asset]);
    };

    let save = |path: &str, text: &str| env.put(env.package(&format!("vodka/{path}")), text);
    let saved = |path: &str| {
        let path = env.package(&format!("vodka/{path}"));
        env.exists(&path)
            .then(|| String::from_utf8(env.read(path)).unwrap())
    };

    release("v1.0", "1");
    let output = env
        .run(&["inspect", "owner/vodka", "--platform", "windows"])
        .await;
    for expected in [
        "  recipe    windows-launcher (",
        "  keeps     *.ini, ",
        "  windows-launcher matches, and is used\n",
    ] {
        assert!(output.stdout.contains(expected), "{output:#?}");
    }
    assert!(!output.stdout.contains("wine-scripts matches"));

    env.ok(&["install", "owner/vodka", "--platform", "windows"])
        .await;

    for path in SAVED {
        save(&format!("1.0/{path}"), path);
    }
    save("1.0/defaults.ini", "mine");
    save("1.0/logs/today.log", "log");
    save("1.0/mods/cache/x", "x");
    // What the user says goes before the recipe.
    env.ok(&["files", "ignore", "vodka", "mods/cache"]).await;
    env.fails(&["files", "forget", "vodka", "mods"], "kept by the recipe")
        .await;

    let output = env.ok(&["info", "vodka"]).await;
    assert!(output.stdout.contains("  keeps     *.ini, "), "{output:#?}");
    assert!(output.stdout.contains("(by the recipe)"), "{output:#?}");

    release("v2.0", "2");
    let output = env.ok(&["update"]).await;
    let expected =
        "warning: vodka: these were added or changed in 1.0, and are not in 2.0: logs/ (1 file)\n";
    assert!(output.stderr.contains(expected), "{output:#?}");
    assert!(
        output.stderr.contains("defaults.ini.stuva-default"),
        "{output:#?}"
    );

    for path in SAVED {
        assert_eq!(saved(&format!("2.0/{path}")).as_deref(), Some(*path));
        assert_eq!(saved(&format!("1.0/{path}")), None);
    }
    assert_eq!(saved("2.0/defaults.ini").as_deref(), Some("mine"));
    assert_eq!(
        saved("2.0/defaults.ini.stuva-default").as_deref(),
        Some("2")
    );
    assert_eq!(saved("2.0/mods/cache/x"), None);
    assert_eq!(saved("1.0/mods/cache/x").as_deref(), Some("x"));
    assert_eq!(saved("1.0/logs/today.log").as_deref(), Some("log"));

    // The only copy, regardless of who said to keep it.
    env.fails(&["remove", "vodka@2.0"], "this is the only copy")
        .await;
}

/// Those that were installed before there was anything to keep for them.
#[tokio::test]
async fn what_a_new_recipe_keeps_is_brought_along() {
    const KEEPS: &str = r#"
description = "Program that saves next to itself"
keep = ["*.ini", "saves"]

[archive]
detect = ["scripts/run.sh"]

[programs]
"{name}" = "scripts/run.sh"
"#;

    let env = Env::new().await;
    env.recipe("plain", PLAIN);
    env.app("1.0", vec![full("1.0")]);
    env.ok(&["install", "owner/game", "--recipe", "plain"])
        .await;
    let dir = env.package("game");
    env.put(dir.join("1.0/a.ini"), "a");
    env.put(dir.join("1.0/saves/1"), "1");
    assert!(!env.ok(&["info", "game"]).await.stdout.contains("keeps"));

    env.recipe("saves", KEEPS);
    env.app("2.0", vec![full("2.0")]);
    let output = env
        .ok(&["install", "owner/game", "--recipe", "saves"])
        .await;
    let expected = "· game: kept a.ini, saves/ (1 file) from 1.0\n";
    assert!(output.stderr.contains(expected), "{output:#?}");
    assert_eq!(env.read(dir.join("2.0/saves/1")), b"1");

    // It does not matter if the next one does not keep any, since it was decided
    // when this was saved. From there on it is up to the user.
    env.app("3.0", vec![full("3.0")]);
    let output = env
        .ok(&["install", "owner/game", "--recipe", "plain"])
        .await;
    let expected = "· game: kept a.ini, saves/ (1 file) from 2.0\n";
    assert!(output.stderr.contains(expected), "{output:#?}");
    let output = env.ok(&["files", "list", "game"]).await;
    let expected = "game  3.0  undecided  added  a.ini\ngame  3.0  undecided  added  saves/1\n";
    assert_eq!(output.stdout, expected);
}

#[tokio::test]
#[cfg(target_os = "linux")]
async fn named_scripts_get_the_same_prefix() {
    let env = Env::new().await;
    release_larp(&env, "v1.0", &["linux"]);
    let output = env.ok(&["install", "owner/larp", "--stow"]).await;
    assert!(!output.stderr.contains("larp-setup"), "{output:#?}");
    env.ok(&["entry", "add", "larp", "linux/build.sh"]).await;
    let added = env.text("bin/build.sh");
    let prefix = env.path("share/stuva/prefixes/larp/scripts");
    let expected = format!("\nwine_prefix='{}'\n", prefix.display());
    assert!(added.contains(&expected), "{added}");
    let output = env.ok(&["entry", "list"]).await;
    assert_eq!(
        output.stdout,
        "larp  build.sh  script  explicit  linux/build.sh\n"
    );

    // However it is exposed.
    release_larp(&env, "v2.0", &["linux"]);
    env.ok(&["update"]).await;
    assert!(env.text("bin/build.sh").contains(&expected));
    env.ok(&["use", "larp@1.0"]).await;
    assert_eq!(env.text("bin/build.sh"), added);

    // What was not told while it was stowed is once it no longer is.
    let args = ["install", "owner/larp@v1.0", "--no-stow"];
    let output = env.ok(&args).await;
    assert!(output.stderr.contains("Run larp-setup"), "{output:#?}");
    assert_eq!(env.commands(), ["build.sh", "larp", "larp-setup"]);

    // Those of anything else do not.
    let args = [
        "install",
        "owner/larp@v1.0",
        "--recipe",
        "none",
        "--stow",
        "--asset",
        "FULL",
    ];
    env.ok(&args).await;
    assert!(!env.text("bin/build.sh").contains("wine_prefix"));
}

#[tokio::test]
#[cfg(target_os = "linux")]
async fn scripts_go_before_running_it_directly() {
    let env = Env::new().await;
    let put = |name: &str, data: Vec<u8>| {
        let path = env.path(name);
        env.put(&path, data);
        path.to_str().unwrap().to_owned()
    };

    let full = put("larp-v1.3.1-linux-rc.4-linux-FULL.zip", larp("1"));
    let update = put("larp-v1.3.1-linux-rc.4-linux-UPDATE.zip", larp_update("1"));

    let output = env.ok(&["inspect", &full]).await;
    for expected in [
        "  version   1.3.1-linux-rc.4 (from the name of the archive)\n",
        "bin/larp runs linux/run.sh\n",
        "notes:\n  Run larp-setup once before the first start.\n",
    ] {
        assert!(output.stdout.contains(expected), "{output:#?}");
    }

    // Neither asked about nor suggested without the recipe.
    for args in [
        &["install", &full, "--recipe", "none"][..],
        &["install", &update],
    ] {
        let output = env.answer(args, "y\n").await;
        assert!(!output.ok, "{output:#?}");
        assert!(!output.stderr.contains("through Wine"), "{output:#?}");
        let expected = "there are scripts for linux which a recipe can expose: ";
        assert!(output.stderr.contains(expected), "{output:#?}");
    }

    // It is still there for those who ask for it.
    let windows = ["install", &full, "--platform", "windows"];
    let output = env.ok(&windows).await;
    assert!(!output.stderr.contains("recipe"), "{output:#?}");
    assert!(env.text("bin/larp").contains("bin/larp.exe"));

    let output = env
        .fails(
            &[&windows[..], &["--recipe", "wine-scripts"]].concat(),
            "the recipe wine-scripts does not match",
        )
        .await;
    let expected = "it is for linux, not x86_64-windows";
    assert!(
        cfg!(not(target_arch = "x86_64")) || output.stderr.contains(expected),
        "{output:#?}"
    );
}

#[tokio::test]
async fn notes_are_repeated_when_they_change() {
    let env = Env::new().await;
    env.recipe("scripts", SCRIPTS);
    env.app("v1.0", vec![full("1.0"), update("1.0")]);

    let output = env.ok(&["install", "owner/game"]).await;
    assert!(output.stderr.contains("Run game-setup"), "{output:#?}");
    let output = env.ok(&["install", "owner/game", "--force"]).await;
    assert!(!output.stderr.contains("Run game-setup"), "{output:#?}");

    env.recipe("scripts", &SCRIPTS.replace("once before", "again before"));
    env.app("v1.1", vec![full("1.1"), update("1.1")]);
    let output = env.ok(&["update"]).await;
    let expected = "game: Run game-setup again before the first start.";
    assert!(output.stderr.contains(expected), "{output:#?}");

    // Choosing another recipe is also a change.
    env.recipe(
        "other",
        &SCRIPTS.replace("Run {name}-setup", "Do not run it"),
    );
    let args = ["install", "owner/game", "--recipe", "other"];
    let output = env.ok(&args).await;
    assert!(output.stderr.contains("Changed how"), "{output:#?}");
    let expected = "game: Do not run it once before the first start.";
    assert!(output.stderr.contains(expected), "{output:#?}");
}
