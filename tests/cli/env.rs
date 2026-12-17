//! Setting environment variables on entrypoints.

use clap::Parser;
use stuva::Opts;
use terrarium::unix::MetadataExt;
use terrarium::{Filesystem, Kind};

use crate::fixtures::{Item, tar_gz, target};
use crate::server::Asset;
use crate::{Env, Executable, release_vodka, vodka_zip};

#[tokio::test]
async fn native_binary_promotes_to_wrapper_and_reverts() {
    let env = Env::new().await;
    env.release("tool", "1.0");
    env.ok(&["install", "owner/tool"]).await;
    env.ok(&["entry", "edit", "tool", "tool", "--desktop"])
        .await;

    // Starts as a symlink.
    assert_eq!(
        env.fs
            .symlink_metadata(&env.path("bin/tool"))
            .unwrap()
            .kind(),
        Kind::Symlink
    );
    let desktop_before = env.text("share/applications/tool.desktop");
    assert!(
        desktop_before.contains("Exec=/root/bin/tool\n"),
        "{desktop_before}"
    );

    // Setting an environment variable promotes it to a wrapper script in bin/.
    let out = env
        .ok(&[
            "entry",
            "edit",
            "tool",
            "tool",
            "--env",
            "FOO=bar baz",
            "--env",
            "EMPTY=",
        ])
        .await;
    assert!(out.stderr.contains("Changed tool"), "{out:#?}");

    assert_eq!(
        env.fs
            .symlink_metadata(&env.path("bin/tool"))
            .unwrap()
            .kind(),
        Kind::File
    );
    assert!(
        env.fs
            .symlink_metadata(&env.path("bin/tool"))
            .unwrap()
            .executable()
    );

    let script = env.text("bin/tool");
    assert!(script.contains("EMPTY='' \\\n"), "{script}");
    assert!(script.contains("FOO='bar baz' \\\n"), "{script}");
    assert!(
        script.contains("exec \"$stuva_program\" \"$@\"\n"),
        "{script}"
    );

    // Desktop entry still points to bin/tool (which is now the wrapper script).
    assert_eq!(env.text("share/applications/tool.desktop"), desktop_before);

    // Info displays env vars and hints to remove them.
    let info = env.ok(&["entry", "info", "tool", "tool"]).await.stdout;
    assert!(info.contains("  kind      script\n"), "{info}");
    assert!(
        info.contains("  env\n    EMPTY=\n    FOO=bar baz\n"),
        "{info}"
    );
    assert!(info.contains("--unset-env <NAME>"), "{info}");
    assert!(info.contains("--no-env"), "{info}");

    // Adding/updating merges with existing variables.
    env.ok(&[
        "entry",
        "edit",
        "tool",
        "tool",
        "--env",
        "FOO=it's $HOME=1",
        "--env",
        "EXTRA=yes",
    ])
    .await;
    let script = env.text("bin/tool");
    assert!(script.contains("EMPTY='' \\\n"), "{script}");
    assert!(script.contains("EXTRA='yes' \\\n"), "{script}");
    assert!(script.contains(r"FOO='it'\''s $HOME=1' \"), "{script}");

    // Setting the exact same value again is a no-op.
    let same = env
        .ok(&["entry", "edit", "tool", "tool", "--env", "EXTRA=yes"])
        .await;
    assert!(same.stderr.contains("already is like that"), "{same:#?}");

    // --unset-env removes variables, leaving others intact.
    env.ok(&[
        "entry",
        "edit",
        "tool",
        "tool",
        "--unset-env",
        "EMPTY",
        "--unset-env",
        "EXTRA",
    ])
    .await;
    let script = env.text("bin/tool");
    assert!(!script.contains("EMPTY="), "{script}");
    assert!(!script.contains("EXTRA="), "{script}");
    assert!(script.contains("FOO="), "{script}");

    // Info hints the only remaining variable name.
    let info = env.ok(&["entry", "info", "tool", "tool"]).await.stdout;
    assert!(info.contains("--unset-env FOO"), "{info}");

    // Unsetting a missing variable is a no-op.
    let missing = env
        .ok(&["entry", "edit", "tool", "tool", "--unset-env", "NOPE"])
        .await;
    assert!(
        missing.stderr.contains("already is like that"),
        "{missing:#?}"
    );

    // Removing the last variable reverts back to a symlink!
    env.ok(&["entry", "edit", "tool", "tool", "--unset-env", "FOO"])
        .await;
    assert_eq!(
        env.fs
            .symlink_metadata(&env.path("bin/tool"))
            .unwrap()
            .kind(),
        Kind::Symlink
    );
    let info = env.ok(&["entry", "info", "tool", "tool"]).await.stdout;
    assert!(info.contains("  kind      link\n"), "{info}");
    assert!(!info.contains("  env\n"), "{info}");
    assert!(!info.contains("--unset-env"), "{info}");
    assert!(!info.contains("--no-env"), "{info}");

    // --no-env when already empty is a no-op.
    let noop = env.ok(&["entry", "edit", "tool", "tool", "--no-env"]).await;
    assert!(noop.stderr.contains("already is like that"), "{noop:#?}");
}

#[tokio::test]
async fn replace_reset_and_dry_run() {
    let env = Env::new().await;
    env.release("tool", "1.0");
    env.ok(&["install", "owner/tool"]).await;

    // Dry-run shows changes without writing files or DB.
    let dry = env
        .ok(&[
            "entry",
            "edit",
            "tool",
            "tool",
            "--env",
            "A=1",
            "--env",
            "B=",
            "--dry-run",
        ])
        .await;
    assert!(dry.stderr.contains("env A of tool: none -> 1"), "{dry:#?}");
    assert!(
        dry.stderr.contains("env B of tool: none -> \"\""),
        "{dry:#?}"
    );
    assert_eq!(
        env.fs
            .symlink_metadata(&env.path("bin/tool"))
            .unwrap()
            .kind(),
        Kind::Symlink
    );

    // Apply, then replace all with --no-env --env.
    env.ok(&[
        "entry", "edit", "tool", "tool", "--env", "A=1", "--env", "B=2",
    ])
    .await;
    env.ok(&["entry", "edit", "tool", "tool", "--no-env", "--env", "C=3"])
        .await;
    let script = env.text("bin/tool");
    assert!(!script.contains("A="), "{script}");
    assert!(!script.contains("B="), "{script}");
    assert!(script.contains("C='3' \\\n"), "{script}");

    // --reset --env resets everything and applies only the new env.
    env.ok(&["entry", "edit", "tool", "tool", "--reset", "--env", "D=4"])
        .await;
    let script = env.text("bin/tool");
    assert!(!script.contains("C="), "{script}");
    assert!(script.contains("D='4' \\\n"), "{script}");

    // --reset alone clears env and reverts to symlink.
    env.ok(&["entry", "edit", "tool", "tool", "--reset"]).await;
    assert_eq!(
        env.fs
            .symlink_metadata(&env.path("bin/tool"))
            .unwrap()
            .kind(),
        Kind::Symlink
    );
}

#[tokio::test]
async fn explicit_entry_add_with_env() {
    let env = Env::new().await;
    env.kit("1.0", &["tools/run", "tools/helper.sh"]);
    env.ok(&["install", "owner/kit", "--stow"]).await;

    env.ok(&[
        "entry",
        "add",
        "kit",
        "tools/run",
        "--as",
        "myrun",
        "--env",
        "MODE=fast",
        "--env",
        "DEBUG=1",
    ])
    .await;

    let script = env.text("bin/myrun");
    assert!(script.contains("DEBUG='1' \\\n"), "{script}");
    assert!(script.contains("MODE='fast' \\\n"), "{script}");
    assert!(
        script.contains("exec \"$stuva_program\" \"$@\"\n"),
        "{script}"
    );

    // Explicit script with --env.
    env.ok(&[
        "entry",
        "add",
        "kit",
        "tools/helper.sh",
        "--as",
        "helper",
        "--kind",
        "script",
        "--env",
        "KEY=val",
    ])
    .await;
    let helper = env.text("bin/helper");
    assert!(helper.contains("KEY='val' \\\n"), "{helper}");
}

#[tokio::test]
async fn wine_and_wine_script_with_env() {
    let env = Env::new().await;
    let name = format!("mix-1.0-{}.tar.gz", target());
    let data = tar_gz(&[
        Item::File("run.exe", &vodka_zip(1)),
        Item::Program("bin/launch.sh", b"#!/bin/sh\necho hi\n".to_vec()),
    ]);
    env.server
        .release("owner/mix", "v1.0", vec![Asset::new(&name, data)]);
    env.ok(&["install", "owner/mix"]).await;

    // Wine wrapper script (--kind wine-script).
    env.ok(&[
        "entry",
        "edit",
        "mix",
        "launch.sh",
        "--kind",
        "wine-script",
        "--env",
        "DXVK_HUD=fps",
    ])
    .await;
    let script = env.text("bin/launch.sh");
    assert!(script.contains("WINEPREFIX="), "{script}");
    assert!(script.contains("DXVK_HUD='fps' \\\n"), "{script}");
    assert!(
        script.contains("exec \"$stuva_program\" \"$@\"\n"),
        "{script}"
    );

    // Windows executable (LinkKind::Wine) gets stuva_exec helper.
    release_vodka(&env, "0.6.1", 1);
    env.ok(&["install", "owner/vodka", "--platform", "windows"])
        .await;
    env.ok(&[
        "entry",
        "edit",
        "vodka",
        "vodka",
        "--env",
        "WINEDLLOVERRIDES=d3d11=n,b",
    ])
    .await;

    let wine_script = env.text("bin/vodka");
    assert!(wine_script.contains("stuva_exec() {"), "{wine_script}");
    assert!(
        wine_script.contains("    WINEDLLOVERRIDES='d3d11=n,b' \\\n"),
        "{wine_script}"
    );
    assert!(wine_script.contains("stuva_exec "), "{wine_script}");

    // Clearing env removes the stuva_exec helper again.
    env.ok(&["entry", "edit", "vodka", "vodka", "--no-env"])
        .await;
    let wine_script = env.text("bin/vodka");
    assert!(!wine_script.contains("stuva_exec"), "{wine_script}");
}

#[tokio::test]
async fn rejects_invalid_vars_and_env_on_link() {
    for bad in ["NO_EQUALS", "=value", "1BAD=x", "BAD-NAME=x", "BAD NAME=x"] {
        let parsed = Opts::try_parse_from(["stuva", "entry", "edit", "tool", "tool", "--env", bad]);
        assert!(parsed.is_err(), "{bad} should fail to parse");
    }

    for bad in ["", "1BAD", "BAD-NAME"] {
        let parsed =
            Opts::try_parse_from(["stuva", "entry", "edit", "tool", "tool", "--unset-env", bad]);
        assert!(parsed.is_err(), "{bad} should fail to parse");
    }

    // --no-env conflicts with --unset-env.
    let conflict = Opts::try_parse_from([
        "stuva",
        "entry",
        "edit",
        "tool",
        "tool",
        "--no-env",
        "--unset-env",
        "FOO",
    ]);
    assert!(conflict.is_err());

    let env = Env::new().await;
    env.release("tool", "1.0");
    env.ok(&["install", "owner/tool"]).await;

    // --kind link + --env rejected on edit.
    env.fails(
        &[
            "entry", "edit", "tool", "tool", "--kind", "link", "--env", "A=1",
        ],
        "is linked to directly because of --kind link, so it can't set environment variables",
    )
    .await;

    // Setting --kind link first, then --env later, is also rejected.
    env.ok(&["entry", "edit", "tool", "tool", "--kind", "link"])
        .await;
    env.fails(
        &["entry", "edit", "tool", "tool", "--env", "A=1"],
        "is linked to directly because of --kind link, so it can't set environment variables",
    )
    .await;

    // Switching to --kind script allows it.
    env.ok(&[
        "entry", "edit", "tool", "tool", "--kind", "script", "--env", "A=1",
    ])
    .await;

    // Switching back to --kind link while env is still set is rejected.
    env.fails(
        &["entry", "edit", "tool", "tool", "--kind", "link"],
        "is linked to directly because of --kind link, so it can't set environment variables",
    )
    .await;

    // Clearing env at the same time as --kind link succeeds.
    env.ok(&[
        "entry", "edit", "tool", "tool", "--kind", "link", "--no-env",
    ])
    .await;
    assert_eq!(
        env.fs
            .symlink_metadata(&env.path("bin/tool"))
            .unwrap()
            .kind(),
        Kind::Symlink
    );

    // --kind link + --env rejected on entry add.
    env.fails(
        &[
            "entry", "add", "tool", "tool", "--as", "alias", "--kind", "link", "--env", "A=1",
        ],
        "alias is linked to directly because of --kind link, so it can't set environment variables",
    )
    .await;
}

#[tokio::test]
async fn persists_across_update_use_rename_and_move() {
    let mut env = Env::new().await;
    env.release("tool", "1.0");
    env.ok(&["install", "owner/tool"]).await;
    env.ok(&["entry", "edit", "tool", "tool", "--env", "FOO=bar"])
        .await;

    // Update to 2.0 preserves env.
    env.release("tool", "2.0");
    env.ok(&["update", "tool"]).await;
    assert!(env.text("bin/tool").contains("FOO='bar' \\\n"));

    // Switching back to 1.0 preserves env.
    env.ok(&["use", "tool@1.0"]).await;
    assert!(env.text("bin/tool").contains("FOO='bar' \\\n"));

    // Renaming package preserves env and updates script header.
    env.ok(&["rename", "tool", "mytool"]).await;
    let script = env.text("bin/tool");
    assert!(script.contains("# stuva-package: mytool\n"), "{script}");
    assert!(script.contains("FOO='bar' \\\n"), "{script}");

    // Moving home directory + verify regenerates wrapper preserving env.
    env.move_to("/elsewhere");
    env.ok(&["verify", "mytool"]).await;
    let script = env.text("bin/tool");
    assert!(script.contains("FOO='bar' \\\n"), "{script}");
    env.ok(&["verify", "mytool"]).await;
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn works_with_capabilities_on_native_binary() {
    use crate::fixtures::program;

    let env = Env::new().await;
    env.put(env.path("bin/sudo"), "");
    env.fs.set_executable(env.path("bin/sudo"), true).unwrap();

    let name = format!("captool-1.0-{}.tar.gz", target());
    let data = tar_gz(&[Item::Program("bin/captool", program("1.0"))]);
    env.server
        .release("owner/captool", "v1.0", vec![Asset::new(&name, data)]);
    env.ok(&["install", "owner/captool"]).await;

    let output = env
        .answer(
            &[
                "entry",
                "edit",
                "captool",
                "captool",
                "--env",
                "FOO=bar",
                "--capabilities",
                "cap_net_raw",
            ],
            &[],
        )
        .await;
    assert!(output.ok, "{output:#?}");

    assert!(env.text("bin/captool").contains("FOO='bar' \\\n"));
    let info = env
        .ok(&["entry", "info", "captool", "captool"])
        .await
        .stdout;
    assert!(
        info.contains("  allowed   cap_net_raw, as chosen\n"),
        "{info}"
    );
    assert!(info.contains("  env\n    FOO=bar\n"), "{info}");
}
