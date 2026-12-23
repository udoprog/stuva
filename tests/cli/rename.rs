//! Renaming installed packages and regenerating downstream dependencies.

use crate::fixtures::{Item, program, tar_gz, target, zip};
use crate::server::Asset;
use crate::windows::windows_program;
use crate::{Env, icon, pairs};

const SVG: &str = "<svg xmlns=\"http://www.w3.org/2000/svg\"><path d=\"M0 0\"/></svg>\n";
const SCRIPT: &[u8] = b"#!/bin/sh\necho hello\n";
const DESKTOP: &[u8] =
    b"[Desktop Entry]\nType=Application\nName=Tool\nExec=tool\nIcon=/share/pixmaps/tool.png\n";

#[tokio::test]
async fn renames_package_and_regenerates_exposed() {
    let env = Env::new().await;
    let items = [
        Item::Program("bin/tool", program("1.0")),
        Item::Script("bin/helper", SCRIPT),
        Item::File("share/man/man1/tool.1", b"man"),
        Item::File("share/bash-completion/completions/tool", b"comp"),
        Item::File("share/applications/tool.desktop", DESKTOP),
        Item::File("share/pixmaps/tool.png", &icon(1).1),
    ];
    let archive = format!("tool-1.0-{}.tar.gz", target());
    env.server.release(
        "owner/tool",
        "v1.0",
        vec![Asset::new(&archive, tar_gz(&items))],
    );

    env.ok(&["install", "owner/tool"]).await;
    env.verifies().await;

    let output = env.ok(&["rename", "tool", "mytool"]).await;
    assert!(output.told("Renamed tool to mytool\n"), "{output:#?}");
    assert!(
        output.stderr.contains("name: tool -> mytool"),
        "{output:#?}"
    );
    assert!(
        output.stderr.contains("changed link /root/bin/tool"),
        "{output:#?}"
    );
    assert!(
        output.stderr.contains("changed script /root/bin/helper"),
        "{output:#?}"
    );
    assert!(
        output
            .stderr
            .contains("changed desktop entry /root/share/applications/tool.desktop"),
        "{output:#?}"
    );

    assert!(!env.exists(env.package("tool")));
    assert!(env.exists(env.package("mytool/1.0/bin/tool")));
    assert!(env.exists(env.package("mytool/current/bin/tool")));

    assert_eq!(
        env.bin(),
        pairs(&[("helper", ""), ("tool", "mytool/1.0/bin/tool")])
    );
    assert!(env.text("bin/helper").contains("# stuva-package: mytool\n"));
    assert!(env.text("bin/helper").contains("mytool/1.0/bin/helper"));
    assert!(
        env.text("share/applications/tool.desktop")
            .contains("# stuva-package: mytool\n")
    );
    assert!(
        env.text("share/applications/tool.desktop")
            .contains("mytool/1.0/share/pixmaps/tool.png")
    );

    let listed = env.ok(&["list"]).await.stdout;
    assert!(listed.contains("*  mytool  1.0"), "{listed}");
    assert!(!listed.contains("  tool  "), "{listed}");

    env.verifies().await;

    // The `mv` alias works as well, and resolving by repo name works.
    env.ok(&["mv", "tool", "renamed"]).await;
    assert!(env.exists(env.package("renamed/current/bin/tool")));
    assert!(!env.exists(env.package("mytool")));
    env.verifies().await;

    // Removing the renamed package cleans up everything cleanly.
    env.ok(&["remove", "renamed"]).await;
    assert!(env.bin().is_empty());
    assert!(!env.exists(env.path("bin/helper")));
    assert!(!env.exists(env.path("share/applications/tool.desktop")));
    assert!(!env.exists(env.path("share/man/man1/tool.1")));
    assert!(!env.exists(env.package("renamed")));
}

#[tokio::test]
async fn multiple_versions_switching_and_updates() {
    for how in ["hardlink", "copy", "symlink"] {
        let env = Env::new().await;
        env.release("tool", "1.0");
        env.ok(&["install", "owner/tool", "--current", how]).await;
        env.put(env.package("tool/current/settings.toml"), b"v=1");
        env.ok(&["files", "keep", "tool", "settings.toml"]).await;

        env.release("tool", "2.0");
        env.ok(&["install", "owner/tool"]).await;
        assert_eq!(env.read(env.package("tool/current/settings.toml")), b"v=1");

        env.ok(&["rename", "tool", "rg"]).await;
        assert!(!env.exists(env.package("tool")));
        assert!(env.exists(env.package("rg/1.0")));
        assert!(env.exists(env.package("rg/2.0")));
        assert_eq!(env.read(env.package("rg/current/settings.toml")), b"v=1");
        env.verifies().await;

        // Switching to the earlier version works and carries kept files.
        env.ok(&["use", "rg@1.0"]).await;
        assert_eq!(env.read(env.package("rg/current/settings.toml")), b"v=1");
        assert_eq!(env.bin(), pairs(&[("tool", "rg/1.0/tool")]));
        env.verifies().await;

        // Updating stays with the new name and keeps policy and files.
        env.release("tool", "3.0");
        let outdated = env.ok(&["outdated"]).await.stdout;
        assert!(outdated.contains("rg"), "{outdated}");
        assert!(outdated.contains("3.0"), "{outdated}");

        env.ok(&["update"]).await;
        let listed = env.ok(&["list"]).await.stdout;
        assert!(listed.contains("*  rg  3.0"), "{listed}");
        assert_eq!(env.read(env.package("rg/current/settings.toml")), b"v=1");
        env.verifies().await;
    }
}

#[tokio::test]
async fn windows_prefixes_desktop_icons_and_assets() {
    let env = Env::new().await;
    let items = [Item::Program("app.exe", windows_program(true, None, &[]))];
    env.server.release(
        "owner/game",
        "v1.0",
        vec![Asset::new("game-1.0-x86_64-windows.zip", zip(&items))],
    );

    env.ok(&[
        "install",
        "owner/game",
        "--platform",
        "windows",
        "--desktop",
    ])
    .await;

    // Simulate a saved file in the package's Wine prefix.
    let save = env.path("share/stuva/prefixes/game/wine/drive_c/save.dat");
    env.put(&save, b"progress");

    // Add a package-owned icon asset.
    let custom_icon = env.path("logo.png");
    env.put(&custom_icon, icon(2).1);
    env.ok(&[
        "entry",
        "edit",
        "app",
        "--icon",
        custom_icon.to_str().unwrap(),
    ])
    .await;

    let assets_before = env.ok(&["asset", "list"]).await.stdout;
    assert!(
        assets_before.contains("stuva://asset/game/icon/logo"),
        "{assets_before}"
    );
    env.verifies().await;

    // Rename the package.
    env.ok(&["rename", "game", "adventure"]).await;

    // Wine prefix and saves moved along.
    assert!(!env.exists(env.path("share/stuva/prefixes/game")));
    assert_eq!(
        env.read(env.path("share/stuva/prefixes/adventure/wine/drive_c/save.dat")),
        b"progress"
    );

    // Package asset moved along and DB updated.
    assert!(!env.exists(env.path("share/stuva/assets/game")));
    assert!(env.exists(env.path("share/stuva/assets/adventure")));
    let assets_after = env.ok(&["asset", "list"]).await.stdout;
    assert!(
        assets_after.contains("stuva://asset/adventure/icon/logo"),
        "{assets_after}"
    );
    assert!(assets_after.contains("app in adventure"), "{assets_after}");

    // Wine wrapper script, desktop launcher, and themed icons all regenerated.
    let script = env.text("bin/app");
    assert!(script.contains("# stuva-package: adventure\n"), "{script}");
    assert!(
        script.contains("packages/adventure/1.0/app.exe"),
        "{script}"
    );
    assert!(script.contains("prefixes/adventure/wine"), "{script}");
    assert!(script.contains("prefixes/adventure/proton"), "{script}");
    assert!(script.contains("stuva entry edit app --wine"), "{script}");

    let desktop = env.text("share/applications/app.desktop");
    assert!(
        desktop.contains("# stuva-package: adventure\n"),
        "{desktop}"
    );
    assert!(
        desktop.contains("Path=/root/share/stuva/packages/adventure/1.0"),
        "{desktop}"
    );

    let themed_icon = env.read(env.path("share/icons/hicolor/32x32/apps/stuva-app.png"));
    assert!(
        themed_icon
            .windows(b"# stuva-package: adventure\n".len())
            .any(|w| w == b"# stuva-package: adventure\n"),
        "themed icon marker should be updated"
    );

    env.verifies().await;

    // Removing cleans up everything including the moved prefix and assets.
    env.ok(&["remove", "adventure"]).await;
    assert!(!env.exists(env.path("share/stuva/packages/adventure")));
    assert!(!env.exists(env.path("share/stuva/prefixes/adventure")));
    assert!(!env.exists(env.path("share/stuva/assets/adventure")));
    assert!(!env.exists(env.path("bin/app")));
    assert!(!env.exists(env.path("share/applications/app.desktop")));
    assert!(!env.exists(env.path("share/icons/hicolor/32x32/apps/stuva-app.png")));
}

#[tokio::test]
async fn packaged_icon_matching_package_name_regenerates() {
    let env = Env::new().await;
    let items = [
        Item::Program("app.exe", windows_program(true, None, &[])),
        Item::File("old.png", &icon(3).1),
        Item::File("new.svg", SVG.as_bytes()),
    ];
    env.server.release(
        "owner/old",
        "v1.0",
        vec![Asset::new("old-1.0-x86_64-windows.zip", zip(&items))],
    );

    env.ok(&["install", "owner/old", "--platform", "windows", "--desktop"])
        .await;
    assert!(env.exists(env.path("share/stuva/icons/app.png")));
    assert!(!env.exists(env.path("share/stuva/icons/app.svg")));

    env.ok(&["rename", "old", "new"]).await;
    assert!(!env.exists(env.path("share/stuva/icons/app.png")));
    assert!(env.exists(env.path("share/stuva/icons/app.svg")));
    assert!(
        env.text("share/applications/app.desktop")
            .contains("Icon=/root/share/stuva/icons/app.svg\n")
    );
    env.verifies().await;
}

#[tokio::test]
async fn downstream_dependent_package_using_wine_is_regenerated() {
    let env = Env::new().await;

    // Install a package containing a custom Wine runner.
    let wine_archive = format!("mywine-1.0-{}.tar.gz", target());
    env.server.release(
        "owner/mywine",
        "v1.0",
        vec![Asset::new(
            &wine_archive,
            tar_gz(&[Item::Script("bin/wine", SCRIPT)]),
        )],
    );
    env.ok(&["install", "owner/mywine"]).await;

    let wine_path = env.package("mywine/current/bin/wine");
    env.ok(&["wine", "add", wine_path.to_str().unwrap(), "--as", "custom"])
        .await;

    // Install a Windows package and configure it to run with that Wine runner.
    let game_items = [Item::Program("game.exe", windows_program(false, None, &[]))];
    env.server.release(
        "owner/game",
        "v1.0",
        vec![Asset::new("game-1.0-x86_64-windows.zip", zip(&game_items))],
    );
    env.ok(&["install", "owner/game", "--platform", "windows"])
        .await;
    env.ok(&["entry", "edit", "game", "--wine", "custom"]).await;

    // This only is run with it since it is the default.
    let items = [Item::Program(
        "other.exe",
        windows_program(false, None, &[]),
    )];
    let archive = Asset::new("other-1.0-x86_64-windows.zip", zip(&items));
    env.server.release("owner/other", "v1.0", vec![archive]);
    env.ok(&["install", "owner/other", "--platform", "windows"])
        .await;
    env.ok(&["wine", "default", "custom"]).await;

    for name in ["bin/game", "bin/other"] {
        assert!(env.text(name).contains("packages/mywine/1.0/bin/wine"));
    }
    env.verifies().await;

    // Rename `mywine` -> `wine-next`; both `wines` and `game`'s script must update.
    let output = env.ok(&["rename", "mywine", "wine-next"]).await;
    assert!(
        output.stderr.contains("changed script /root/bin/game"),
        "{output:#?}"
    );
    assert!(
        env.text("bin/game")
            .contains("packages/wine-next/1.0/bin/wine")
    );
    assert!(!env.text("bin/game").contains("packages/mywine"));
    assert!(
        env.text("bin/other")
            .contains("packages/wine-next/1.0/bin/wine")
    );

    let output = env.ok(&["wine", "default"]).await;
    assert!(output.stdout.contains("custom"), "{output:#?}");

    let wines = env.ok(&["wine", "list"]).await.stdout;
    assert!(
        wines.contains("packages/wine-next/current/bin/wine"),
        "{wines}"
    );

    let entry_info = env.ok(&["entry", "info", "game"]).await.stdout;
    assert!(entry_info.contains("custom"), "{entry_info}");

    env.verifies().await;
}

/// It can be killed at any point, after which it either has one name or the
/// other.
#[tokio::test]
async fn interrupted_renames() {
    let mut undone = 0;

    for after in 0.. {
        let env = Env::new().await;
        let items = [
            Item::Program("bin/app.exe", windows_program(false, None, &[])),
            Item::Script("bin/wine", SCRIPT),
        ];
        let archive = Asset::new("old-1.0-x86_64-windows.zip", zip(&items));
        env.server.release("owner/old", "v1.0", vec![archive]);
        env.ok(&["install", "owner/old", "--platform", "windows"])
            .await;
        env.put(
            env.path("share/stuva/prefixes/old/wine/drive_c/save.dat"),
            b"progress",
        );
        let wine = env.package("old/current/bin/wine");
        env.ok(&["wine", "default", wine.to_str().unwrap()]).await;

        let _ = env.fs.fail(after, usize::MAX);
        let is_renamed = env.run(&["rename", "old", "new"]).await.ok;
        let failed = env.fs.fail(0, 0);

        // Something else which changes what is installed.
        env.ok(&[
            "files",
            "ignore",
            if is_renamed { "new" } else { "old" },
            "x",
        ])
        .await;

        let (name, other) = if is_renamed {
            ("new", "old")
        } else {
            ("old", "new")
        };
        let list = env.ok(&["list"]).await.stdout;
        assert!(list.contains(&format!("  {name}  1.0")), "{after}: {list}");
        let save = |name| format!("share/stuva/prefixes/{name}/wine/drive_c/save.dat");
        assert!(env.exists(env.path(&save(name))), "{after}");
        assert!(!env.exists(env.path(&save(other))), "{after}");
        assert!(!env.exists(env.package(other)), "{after}");

        let script = env.text("bin/app");
        assert!(
            script.contains(&format!("packages/{name}/")),
            "{after}: {script}"
        );
        env.verifies().await;

        if !failed {
            break;
        }

        undone += usize::from(!is_renamed);
    }

    assert!(undone > 4, "{undone}");
}

#[tokio::test]
async fn stowed_and_inactive_packages_rename_cleanly() {
    let env = Env::new().await;
    env.kit("1.0", &["tools/run"]);
    env.ok(&["install", "owner/kit", "--stow"]).await;

    let output = env.ok(&["rename", "kit", "box"]).await;
    assert!(output.told("Renamed kit to box\n"), "{output:#?}");
    assert!(output.stderr.contains("name: kit -> box"), "{output:#?}");
    assert!(!output.stderr.contains("changed "), "{output:#?}");
    assert!(env.bin().is_empty());
    assert!(env.exists(env.package("box/1.0/tools/run")));
    env.verifies().await;

    // Now test a package with only inactive versions left.
    env.release("tool", "1.0");
    env.ok(&["install", "owner/tool"]).await;
    env.release("tool", "2.0");
    env.ok(&["install", "owner/tool"]).await;
    env.ok(&["remove", "tool@2.0"]).await;
    assert!(env.bin().is_empty());

    let output = env.ok(&["rename", "tool", "renamed"]).await;
    assert!(output.told("Renamed tool to renamed\n"), "{output:#?}");
    assert!(!output.stderr.contains("changed "), "{output:#?}");
    assert!(env.bin().is_empty());
    assert!(env.exists(env.package("renamed/1.0")));

    // Activating the inactive version under the new name works.
    env.ok(&["use", "renamed@1.0"]).await;
    assert_eq!(env.bin(), pairs(&[("tool", "renamed/1.0/tool")]));
    env.verifies().await;
}

#[tokio::test]
async fn dry_run_changes_nothing() {
    let env = Env::new().await;
    let items = [
        Item::Program("bin/tool", program("1.0")),
        Item::Script("bin/helper", SCRIPT),
    ];
    let archive = format!("tool-1.0-{}.tar.gz", target());
    env.server.release(
        "owner/tool",
        "v1.0",
        vec![Asset::new(&archive, tar_gz(&items))],
    );
    env.ok(&["install", "owner/tool"]).await;

    let output = env.ok(&["rename", "tool", "mytool", "--dry-run"]).await;
    assert!(
        output.stderr.contains("Dry run: Renamed tool to mytool"),
        "{output:#?}"
    );
    assert!(
        output.stderr.contains("name: tool -> mytool"),
        "{output:#?}"
    );
    assert!(
        output.stderr.contains("changed link /root/bin/tool"),
        "{output:#?}"
    );
    assert!(
        output
            .stderr
            .contains("nothing was changed, since this is a dry run"),
        "{output:#?}"
    );

    // Everything is untouched on disk and in the database.
    assert!(env.exists(env.package("tool/current/bin/tool")));
    assert!(!env.exists(env.package("mytool")));
    assert_eq!(
        env.bin(),
        pairs(&[("helper", ""), ("tool", "tool/1.0/bin/tool")])
    );
    assert!(env.text("bin/helper").contains("# stuva-package: tool\n"));
    let listed = env.ok(&["list"]).await.stdout;
    assert!(listed.contains("*  tool  1.0"), "{listed}");
    env.verifies().await;
}

#[tokio::test]
async fn validation_and_conflicts() {
    let env = Env::new().await;
    env.release("tool", "1.0");
    env.ok(&["install", "owner/tool"]).await;

    env.fails(&["rename", "missing", "other"], "missing is not installed")
        .await;
    env.fails(
        &["rename", "tool@1.0", "other"],
        "this is about every version of tool",
    )
    .await;

    for bad in ["", "../bad", ".staging", "@global", "a@1", "a/b", "a b"] {
        env.fails(&["rename", "tool", bad], "can't be the name of a package")
            .await;
    }

    // Same name (ignoring case) is a no-op.
    let output = env.ok(&["rename", "tool", "TOOL"]).await;
    assert!(
        output.stderr.contains("tool already is called tool"),
        "{output:#?}"
    );

    // Target package already installed.
    env.release("other", "1.0");
    env.ok(&["install", "owner/other"]).await;
    env.fails(&["rename", "tool", "other"], "other already is installed")
        .await;

    // Destination directory already exists on disk.
    env.put(env.package("taken/leftover"), b"x");
    env.fails(&["rename", "tool", "taken"], "already exists")
        .await;
    assert!(env.exists(env.package("tool/1.0")));

    // Exposed file replaced by an untracked file requires --force.
    env.remove(env.path("bin/tool"));
    env.put(env.path("bin/tool"), b"mine");
    env.fails_hinting(
        &["rename", "tool", "MyTool"],
        "",
        &["use --force to replace"],
    )
    .await;
    assert!(env.exists(env.package("tool/1.0")));
    assert_eq!(env.read(env.path("bin/tool")), b"mine");

    // With --force, replaces the conflicting file and normalizes case.
    env.ok(&["rename", "tool", "MyTool", "--force"]).await;
    assert!(env.exists(env.package("mytool/1.0")));
    assert_eq!(
        env.bin(),
        pairs(&[("other", "other/1.0/other"), ("tool", "mytool/1.0/tool")])
    );
    env.verifies().await;
}

/// Fail every filesystem mutation one at a time, and make sure nothing is left
/// half-renamed.
#[tokio::test]
async fn failing_restores_everything() {
    let mut failures = 0;

    for after in 0.. {
        let env = Env::new().await;

        let items = [
            Item::Program("bin/app.exe", windows_program(true, None, &[])),
            Item::Script("bin/wine", SCRIPT),
        ];
        env.server.release(
            "owner/old",
            "v1.0",
            vec![Asset::new("old-1.0-x86_64-windows.zip", zip(&items))],
        );
        env.ok(&[
            "install",
            "owner/old",
            "--platform",
            "windows",
            "--desktop",
            "--entry",
            "wine=bin/wine",
        ])
        .await;

        let save = env.path("share/stuva/prefixes/old/wine/drive_c/save.dat");
        env.put(&save, b"progress");

        let custom_icon = env.path("logo.png");
        env.put(&custom_icon, icon(2).1);
        env.ok(&[
            "entry",
            "edit",
            "app",
            "--icon",
            custom_icon.to_str().unwrap(),
        ])
        .await;

        // Dependent package using old's wine script.
        let wine_path = env.package("old/current/bin/wine");
        env.ok(&["wine", "add", wine_path.to_str().unwrap(), "--as", "w"])
            .await;

        let dep_items = [Item::Program("dep.exe", windows_program(false, None, &[]))];
        env.server.release(
            "owner/dep",
            "v1.0",
            vec![Asset::new("dep-1.0-x86_64-windows.zip", zip(&dep_items))],
        );
        env.ok(&["install", "owner/dep", "--platform", "windows"])
            .await;
        env.ok(&["entry", "edit", "dep", "--wine", "w"]).await;

        let list_before = env.ok(&["list"]).await.stdout;
        let wines_before = env.ok(&["wine", "list"]).await.stdout;
        let assets_before = env.ok(&["asset", "list"]).await.stdout;

        let _ = env.fs.fail(after, 1);
        let output = env.run(&["rename", "old", "new"]).await;
        let _ = env.fs.fail(0, 0);

        if output.ok {
            assert!(env.exists(env.package("new/current/bin/app.exe")));
            assert!(!env.exists(env.package("old")));
            assert!(env.text("bin/dep").contains("packages/new/1.0/bin/wine"));
            env.verifies().await;

            if after > 80 {
                break;
            }
        } else {
            assert_eq!(
                env.ok(&["list"]).await.stdout,
                list_before,
                "after={after}: {output:#?}"
            );
            assert_eq!(
                env.ok(&["wine", "list"]).await.stdout,
                wines_before,
                "after={after}: {output:#?}"
            );
            assert_eq!(
                env.ok(&["asset", "list"]).await.stdout,
                assets_before,
                "after={after}: {output:#?}"
            );
            assert!(
                env.exists(env.package("old/current/bin/app.exe")),
                "after={after}"
            );
            assert!(!env.exists(env.package("new")), "after={after}");
            assert!(env.exists(&save), "after={after}");
            assert!(
                !env.exists(env.path("share/stuva/prefixes/new")),
                "after={after}"
            );
            assert!(
                env.exists(env.path("share/stuva/assets/old")),
                "after={after}"
            );
            assert!(
                !env.exists(env.path("share/stuva/assets/new")),
                "after={after}"
            );
            assert!(
                env.text("bin/dep").contains("packages/old/1.0/bin/wine"),
                "after={after}"
            );
            env.verifies().await;
            failures += 1;
        }
    }

    assert!(failures > 4, "{failures}");
}

#[tokio::test]
async fn tells_what_is_not_in_the_menu() {
    let env = Env::new().await;
    let items = [
        Item::Program("bin/tool", program("1.0")),
        Item::Program("bin/other", program("1.0")),
        Item::File("share/applications/tool.desktop", DESKTOP),
    ];
    let archive = format!("tool-1.0-{}.tar.gz", target());
    env.server.release(
        "owner/tool",
        "v1.0",
        vec![Asset::new(&archive, tar_gz(&items))],
    );
    env.ok(&["install", "owner/tool"]).await;
    env.ok(&["entry", "edit", "tool", "--as", "t"]).await;
    env.ok(&["entry", "edit", "other", "--as", "tool", "--desktop"])
        .await;

    let output = env.ok(&["rename", "tool", "mytool"]).await;
    let expected = "tool is not in the menu of applications, since something else";
    assert!(
        output.warnings().iter().any(|w| w.starts_with(expected)),
        "{output:#?}"
    );
}
