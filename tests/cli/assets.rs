use crate::Env;
use crate::fixtures::{Item, program, tar, tar_gz, target};
use crate::server::Asset;

#[tokio::test]
async fn plain_tar_via_asset_and_updates() {
    let env = Env::new().await;
    let repo = "Open-Wine-Components/umu-launcher";

    let v1 = tar(&[Item::Script(
        "umu/umu-run",
        b"#!/usr/bin/env python3\n# 1.4.4\n",
    )]);
    env.server.release(
        repo,
        "1.4.4",
        vec![
            Asset::new("umu-launcher-1.4.4-zipapp.tar", v1),
            Asset::new(
                "umu-launcher-1.4.4-zipapp.tar.sha512sum",
                b"abc123\n".to_vec(),
            ),
        ],
    );

    env.ok(&[
        "install",
        repo,
        "--asset",
        "umu-launcher-1.4.4-zipapp.tar",
        "--stow",
        "--entry",
        "umu-run",
    ])
    .await;

    let info = env.ok(&["info", "umu-launcher"]).await.stdout;
    assert!(
        info.contains("umu-launcher-*-zipapp.tar, as chosen"),
        "{info}"
    );

    let v2 = tar(&[Item::Script(
        "umu/umu-run",
        b"#!/usr/bin/env python3\n# 1.4.5\n",
    )]);
    env.server.release(
        repo,
        "1.4.5",
        vec![
            Asset::new("umu-launcher-1.4.5-zipapp.tar", v2),
            Asset::new(
                "umu-launcher-1.4.5-zipapp.tar.sha512sum",
                b"def456\n".to_vec(),
            ),
        ],
    );

    let outdated = env.ok(&["outdated"]).await.stdout;
    assert!(outdated.contains("1.4.5"), "{outdated}");

    env.ok(&["update"]).await;

    let listed = env.ok(&["list"]).await.stdout;
    assert!(listed.contains("1.4.5"), "{listed}");
}

#[tokio::test]
async fn unknown_extension_detected_by_magic_bytes() {
    let env = Env::new().await;
    let repo = "owner/tool";

    let v1 = tar_gz(&[Item::Program("tool", program("1.0"))]);
    env.server.release(
        repo,
        "v1.0.0",
        vec![Asset::new("tool-1.0.0-portable.bundle", v1)],
    );

    env.ok(&["install", repo, "--asset", "tool-1.0.0-portable.bundle"])
        .await;

    let v2 = tar_gz(&[Item::Program("tool", program("2.0"))]);
    env.server.release(
        repo,
        "v2.0.0",
        vec![Asset::new("tool-2.0.0-portable.bundle", v2)],
    );

    env.ok(&["update"]).await;

    let listed = env.ok(&["list"]).await.stdout;
    assert!(listed.contains("2.0.0"), "{listed}");
}

#[tokio::test]
async fn pick_command_sets_and_resets_pattern() {
    let env = Env::new().await;
    let repo = "owner/tool";
    let target = target();

    let v1_gz = tar_gz(&[Item::Program("tool", program("1.0-gz"))]);
    let v1_tar = tar(&[Item::Program("tool", program("1.0-tar"))]);
    env.server.release(
        repo,
        "v1.0.0",
        vec![
            Asset::new(&format!("tool-1.0.0-{target}.tar.gz"), v1_gz),
            Asset::new("tool-1.0.0-portable.tar", v1_tar),
        ],
    );

    env.ok(&["install", repo]).await;

    // Non-interactive `stuva pick <pkg>` without a pattern tells how to pass one.
    env.fails(&["pick", "tool"], "requires a terminal").await;

    // Set a glob pattern directly and verify it appears in `info`.
    env.ok(&["pick", "tool", "tool-*-portable.tar"]).await;
    let info = env.ok(&["info", "tool"]).await.stdout;
    assert!(info.contains("tool-*-portable.tar, as chosen"), "{info}");

    // Updates use the saved pattern.
    let v2_gz = tar_gz(&[Item::Program("tool", program("2.0-gz"))]);
    let v2_tar = tar(&[Item::Program("tool", program("2.0-tar"))]);
    env.server.release(
        repo,
        "v2.0.0",
        vec![
            Asset::new(&format!("tool-2.0.0-{target}.tar.gz"), v2_gz),
            Asset::new("tool-2.0.0-portable.tar", v2_tar),
        ],
    );

    env.ok(&["update"]).await;
    let info = env.ok(&["info", "tool@2.0.0"]).await.stdout;
    assert!(info.contains("tool-2.0.0-portable.tar"), "{info}");

    // Reset clears the remembered pattern.
    env.ok(&["pick", "tool", "--reset"]).await;

    // What it was called before.
    for args in [&["asset", "tool"][..], &["asset", "tool", "--reset"]] {
        env.fails_hinting(
            args,
            "",
            &["use `stuva pick` to pick a file from a release"],
        )
        .await;
    }
    let info = env.ok(&["info", "tool"]).await.stdout;
    assert!(!info.contains("tool-*-portable.tar"), "{info}");

    // Non-interactive `--pick` fails cleanly.
    env.fails(
        &["install", repo, "--pick"],
        "requires an interactive terminal",
    )
    .await;
}

#[tokio::test]
async fn release_pattern_filters_installs_and_updates() {
    let env = Env::new().await;
    let repo = "owner/mono";
    let target = target();

    let cli_1 = tar_gz(&[Item::Program("mono-cli", program("cli-1"))]);
    let gui_2 = tar_gz(&[Item::Program("mono-gui", program("gui-2"))]);

    env.server.release(
        repo,
        "cli-v1.0.0",
        vec![Asset::new(
            &format!("mono-cli-1.0.0-{target}.tar.gz"),
            cli_1,
        )],
    );
    env.server.release(
        repo,
        "gui-v2.0.0",
        vec![Asset::new(
            &format!("mono-gui-2.0.0-{target}.tar.gz"),
            gui_2,
        )],
    );

    // Install with a release pattern matching only the `cli-v*` track.
    env.ok(&["install", repo, "--release", "cli-v*"]).await;

    let info = env.ok(&["info", "mono-cli"]).await.stdout;
    assert!(info.contains("cli-v*, as chosen"), "{info}");

    // Publish both a newer gui release and a newer cli release.
    let gui_3 = tar_gz(&[Item::Program("mono-gui", program("gui-3"))]);
    let cli_1_1 = tar_gz(&[Item::Program("mono-cli", program("cli-1.1"))]);
    env.server.release(
        repo,
        "gui-v3.0.0",
        vec![Asset::new(
            &format!("mono-gui-3.0.0-{target}.tar.gz"),
            gui_3,
        )],
    );
    env.server.release(
        repo,
        "cli-v1.1.0",
        vec![Asset::new(
            &format!("mono-cli-1.1.0-{target}.tar.gz"),
            cli_1_1,
        )],
    );

    let outdated = env.ok(&["outdated"]).await.stdout;
    assert!(outdated.contains("1.1.0"), "{outdated}");
    assert!(!outdated.contains("3.0.0"), "{outdated}");

    env.ok(&["update"]).await;
    let listed = env.ok(&["ls"]).await.stdout;
    assert!(listed.contains("1.1.0"), "{listed}");

    // `stuva release` updates or resets the saved release pattern.
    env.ok(&["release", "mono-cli", "cli-v1.*"]).await;
    let info = env.ok(&["info", "mono-cli"]).await.stdout;
    assert!(info.contains("cli-v1.*, as chosen"), "{info}");

    env.ok(&["release", "mono-cli", "--reset"]).await;
    let info = env.ok(&["info", "mono-cli"]).await.stdout;
    assert!(!info.contains("cli-v1.*"), "{info}");

    // Non-interactive `--pick-release` fails cleanly.
    env.fails(
        &["install", repo, "--pick-release"],
        "requires an interactive terminal",
    )
    .await;
}
