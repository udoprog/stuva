//! Programs for Windows that come with their own scripts to run them.

#![cfg(target_os = "linux")]

use std::path::PathBuf;

use crate::Env;
use crate::fixtures::{Item, zip};
use crate::server::Asset;
use crate::windows::windows_program;

/// The same files as a program for Windows which has its own scripts for Linux.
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
fn larp_update(version: &str) -> Vec<u8> {
    zip(&[
        Item::File("INSTALL-UPDATE.txt", version.as_bytes()),
        Item::File("Larp/bin/larp.exe", &windows_program(true, None, &[])),
        Item::Script("Larp/linux/run.sh", b"#!/usr/bin/env bash\n"),
        Item::Script("Larp/linux/setup.sh", b"#!/usr/bin/env bash\n"),
    ])
}

/// Release it for each of the given platforms, as they are in file names.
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

/// Have its scripts run it, which takes knowing what it is.
pub(crate) async fn install_larp(env: &Env, source: &str) {
    env.ok(&["install", source, "--stow", "--asset", "linux-FULL"])
        .await;

    for (path, name) in [("linux/run.sh", "larp"), ("linux/setup.sh", "larp-setup")] {
        let add = ["entry", "add", "larp", path, "--as", name];
        env.ok(&[&add[..], &["--kind", "wine-script"]].concat())
            .await;
    }
}

#[tokio::test]
async fn scripts_are_told_which_prefix_to_use() {
    let env = Env::new().await;
    release_larp(&env, "v1.3.1-linux-rc.3", &["linux"]);
    release_larp(&env, "v1.3.1-linux-rc.4", &["linux"]);
    release_larp(&env, "v1.3.1-rc.4", &["windows"]);
    install_larp(&env, "owner/larp@v1.3.1-linux-rc.3").await;

    // Release candidates are told apart, and those for Windows passed over.
    assert_eq!(env.ok(&["outdated"]).await.stdout, "");
    let output = env.ok(&["update", "--pre"]).await;
    let expected = "Stowed larp 1.3.1-linux-rc.4, up from 1.3.1-linux-rc.3 (larp, larp-setup)";
    assert!(output.stderr.contains(expected), "{output:#?}");

    let platforms = ["amd-windows-amd", "linux-linux", "windows"];
    release_larp(&env, "v1.3.1", &platforms);
    let output = env.ok(&["update"]).await;
    let expected = "Stowed larp 1.3.1, up from 1.3.1-linux-rc.4";
    assert!(output.stderr.contains(expected), "{output:#?}");

    let prefix = env.path("share/stuva/prefixes/larp");

    for (program, script) in [("larp", "run.sh"), ("larp-setup", "setup.sh")] {
        let path = env.unpacked("larp/1.3.1/linux").join(script);
        let finds = |name| PathBuf::from(env.finds(&format!("bin/{program}"), name));
        assert_eq!(finds("wine_prefix"), prefix.join("scripts"));
        assert_eq!(finds("stuva_program"), path);
    }

    let output = env.ok(&["entry", "list"]).await;
    let expected = "larp  larp        wine-script  explicit  linux/run.sh\n";
    assert!(output.stdout.contains(expected), "{output:#?}");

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
}

#[tokio::test]
async fn only_scripts_of_that_kind_have_a_prefix() {
    let env = Env::new().await;
    release_larp(&env, "v1.0", &["linux"]);
    install_larp(&env, "owner/larp").await;
    env.ok(&["entry", "add", "larp", "linux/build.sh"]).await;
    assert!(!env.text("bin/build.sh").contains("wine_prefix"));

    let edit = ["entry", "edit", "larp", "build.sh", "--prefix", "mine"];
    env.fails_hinting(&edit, "", &["use --kind wine-script as well if it runs"])
        .await;
    env.ok(&[&edit[..], &["--kind", "wine-script"]].concat())
        .await;
    assert!(env.text("bin/build.sh").contains("wine_prefix"));

    env.ok(&["entry", "edit", "larp", "build.sh", "--kind", "script"])
        .await;
    assert!(!env.text("bin/build.sh").contains("wine_prefix"));
}

#[tokio::test]
async fn scripts_go_before_running_it_directly() {
    let env = Env::new().await;

    for (name, data) in [("FULL", larp("1")), ("UPDATE", larp_update("1"))] {
        let path = env.path(&format!("larp-v1.3.1-linux-{name}.zip"));
        env.put(&path, data);
        let path = path.to_str().unwrap();

        // Neither asked about nor suggested.
        let output = env.answer(&["install", path], "n\n").await;
        assert!(!output.ok, "{output:#?}");
        assert!(!output.stderr.contains("through Wine"), "{output:#?}");
        let expected = "there are scripts for linux that might do so: ";
        assert!(output.stderr.contains(expected), "{output:#?}");

        // It is still there for those who ask for it.
        env.ok(&["install", path, "--platform", "windows", "--force"])
            .await;
        assert!(env.text("bin/larp").contains("bin/larp.exe"));
        env.ok(&["remove", "larp"]).await;
    }
}
