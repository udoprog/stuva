//! What is stored about the files of an install.

use terrarium::Filesystem;
use xxhash_rust::xxh3::xxh3_128;

use crate::Env;
use crate::fixtures::{Item, tar_gz};
use crate::test_memory::MemoryExt;

const SCRIPT: &[u8] = b"#!/bin/sh\necho tool\n";
const DESKTOP: &[u8] = b"[Desktop Entry]\nType=Application\nName=Tool\nExec=tool\nIcon=tool\n";

// As printed by `xxhsum -H2` for the script, `hello\n` and nothing at all.
const SCRIPT_SUM: &str = "e8b3ba6e3fb08d0aa4249799335d70d6";
const HELLO_SUM: &str = "6bba86c7e069f56d5a10b435f1c8e49c";
const EMPTY_SUM: &str = "99aa06d3014798d86001c324468d497f";

async fn install(env: &Env, version: &str) {
    let path = env.path(&format!("tool-{version}.tar.gz"));

    let items = [
        Item::File("share/applications/tool.desktop", DESKTOP),
        Item::File("lib/libtool.so.1", b"hello\n"),
        Item::Link("lib/libtool.so", "libtool.so.1"),
        Item::File("database", b"hello\n"),
        Item::File("data/hello.txt", b"hello\n"),
        Item::File("data/empty", b""),
        Item::Script("bin/tool", SCRIPT),
    ];

    env.put(&path, tar_gz(&items));
    env.ok(&["install", path.to_str().unwrap()]).await;
}

/// The lines for files, without what comes before and after them.
fn listed(stdout: &str) -> Vec<&str> {
    stdout
        .lines()
        .skip(3)
        .take_while(|line| !line.is_empty())
        .map(|line| line.split_once("  yes  ").or(line.split_once("  no  ")))
        .map(|parts| parts.map_or("link", |(_, path)| path.trim_start()))
        .collect()
}

#[tokio::test]
async fn every_file() {
    let env = Env::new().await;
    install(&env, "1.0").await;

    // The script is run by a wrapper, and the desktop entry is a copy.
    let wrapper = env.path("bin/tool");
    let entry = env.path("share/applications/tool.desktop");

    let expected = format!(
        "tool 1.0, with checksums that are XXH3 with 128 bits

checksum                          bytes  executable  path
{SCRIPT_SUM}     20  yes         bin/tool
{EMPTY_SUM}      0  no          data/empty
{HELLO_SUM}      6  no          data/hello.txt
{HELLO_SUM}      6  no          database
-                                     -  -           lib/libtool.so -> libtool.so.1
{HELLO_SUM}      6  no          lib/libtool.so.1
{desktop:032x}  {size:>5}  no          share/applications/tool.desktop

generated to be exposed
{wrapper_sum:032x}  {wrapper}
{entry_sum:032x}  {entry}
",
        desktop = xxh3_128(DESKTOP),
        size = DESKTOP.len(),
        wrapper_sum = xxh3_128(&env.read(&wrapper)),
        wrapper = wrapper.display(),
        entry_sum = xxh3_128(&env.read(&entry)),
        entry = entry.display(),
    );

    assert_eq!(env.ok(&["files", "info", "tool"]).await.stdout, expected);
}

#[tokio::test]
async fn some_of_them() {
    let env = Env::new().await;
    install(&env, "1.0").await;

    let output = env.ok(&["files", "info", "tool", "data"]).await;
    assert_eq!(listed(&output.stdout), ["data/empty", "data/hello.txt"]);
    assert!(!output.stdout.contains("generated"), "{output:#?}");

    let args = ["files", "info", "tool", "./lib/", "bin/tool", "lib"];
    let output = env.ok(&args).await;
    assert_eq!(
        listed(&output.stdout),
        ["bin/tool", "link", "lib/libtool.so.1"]
    );
    assert!(
        output.stdout.contains("lib/libtool.so -> libtool.so.1\n"),
        "{output:#?}"
    );

    // Patterns are those of what is kept and ignored.
    let output = env.ok(&["files", "info", "tool", "DATA/*.txt"]).await;
    assert_eq!(listed(&output.stdout), ["data/hello.txt"]);
}

#[tokio::test]
async fn what_nothing_is_stored_about() {
    let env = Env::new().await;
    install(&env, "1.0").await;
    env.put(env.package("tool/1.0/added"), "later");

    let args = ["files", "info", "tool", "data", "added", "dat"];
    let expected = "nothing is stored about added, dat in tool 1.0";
    let hint = "see `stuva files list tool` for what was added later";
    let output = env.fails_hinting(&args, expected, &[hint]).await;
    assert_eq!(output.stdout, "");

    for path in ["../tool", "/etc/passwd", "."] {
        let expected = format!("{path} has to be a path inside of tool, relative to it");
        env.fails(&["files", "info", "tool", path], &expected).await;
    }

    env.fails(&["files", "info", "other"], "other is not installed")
        .await;
}

#[tokio::test]
async fn of_one_version() {
    let env = Env::new().await;
    install(&env, "1.0").await;
    install(&env, "2.0").await;

    let output = env.ok(&["files", "info", "tool"]).await;
    assert!(output.stdout.starts_with("tool 2.0, "), "{output:#?}");

    // Nothing is exposed by one which is not in use.
    let output = env.ok(&["files", "info", "tool@1.0"]).await;
    assert!(output.stdout.starts_with("tool 1.0, "), "{output:#?}");
    assert!(!output.stdout.contains("generated"), "{output:#?}");
    assert_eq!(listed(&output.stdout).len(), 7);

    env.fails(&["files", "info", "tool@3.0"], "tool 3.0 is not installed")
        .await;

    env.ok(&["remove", "tool@2.0"]).await;
    let expected = "no version of tool is in use, but there are: 1.0";
    let hint = "use tool@<version> to tell which one to look at";
    env.fails_hinting(&["files", "info", "tool"], expected, &[hint])
        .await;
    env.ok(&["files", "info", "tool@1.0"]).await;
}

#[tokio::test]
async fn files_are_not_read() {
    let env = Env::new().await;
    install(&env, "1.0").await;
    let before = env.ok(&["files", "info", "tool"]).await.stdout;

    env.put(env.package("tool/1.0/database"), "changed");
    env.remove(env.package("tool/1.0/data/hello.txt"));
    let fs: &Filesystem = &env.fs.clone().into();
    fs.remove_dir_all(env.unpacked("tool")).unwrap();

    assert_eq!(env.ok(&["files", "info", "tool"]).await.stdout, before);
}

#[tokio::test]
async fn names_are_made_safe() {
    let env = Env::new().await;
    let path = env.path("tool-1.0.tar.gz");

    let items = [
        Item::Script("tool", SCRIPT),
        Item::File("a\u{1b}[2J\nb", b"hello\n"),
    ];

    env.put(&path, tar_gz(&items));
    env.ok(&["install", path.to_str().unwrap()]).await;

    let output = env.ok(&["files", "info", "tool"]).await;
    let line = format!("{HELLO_SUM}      6  no          a\u{fffd}[2J b\n");
    assert!(output.stdout.contains(&line), "{output:#?}");
    assert!(!output.stdout.contains('\u{1b}'), "{output:#?}");
}

#[tokio::test]
async fn directory_snapshot() {
    let env = Env::new().await;
    env.runnable(env.path("local/bin/tool"));
    env.put(env.path("local/data"), b"original");
    env.fails(
        &["install", "/root/local", "--as", "tool", "--stow"],
        "installing a directory requires --as NAME@VERSION",
    )
    .await;
    env.ok(&["install", "/root/local", "--as", "tool@1", "--stow"])
        .await;
    env.put(env.path("local/data"), b"changed");
    env.verifies().await;
}

#[tokio::test]
async fn local_rar_and_update_origin() {
    let env = Env::new().await;
    env.put(env.path("tool.rar"), include_bytes!("tool.rar"));
    env.ok(&["install", "/root/tool.rar", "--as", "tool@1.0"])
        .await;
    env.verifies().await;
    env.ok(&[
        "origin",
        "tool",
        "owner/tool@tool-1.0",
        "--asset",
        "*.tar.gz",
    ])
    .await;
    crate::release_in(&env, "owner/tool", "tool", "2.0");
    env.ok(&["update", "tool"]).await;
    let output = env.ok(&["ls"]).await;
    assert!(output.stdout.contains("2.0"), "{output:?}");
    env.verifies().await;
}

/// What is known of a repository is only of use for the same one.
#[tokio::test]
async fn changing_origins() {
    let env = Env::new().await;
    crate::release_in(&env, "old/tool", "tool", "1.0");
    env.ok(&["install", "old/tool"]).await;
    crate::release_in(&env, "old/tool", "tool", "2.0");
    env.ok(&["install", "old/tool"]).await;
    env.ok(&["release", "tool", "other-v*"]).await;
    env.ok(&["pick", "tool", "*.tar.gz"]).await;

    let update = &["outdated"];
    assert!(!env.ok(update).await.stdout.contains("3.0"));

    // The patterns stay with the same repository, and the other version has its
    // own tag.
    env.ok(&["origin", "tool", "old/tool@tool-2.0"]).await;
    let info = env.ok(&["info", "tool"]).await.stdout;
    assert!(
        info.contains("other-v*") && info.contains("*.tar.gz"),
        "{info}"
    );
    let info = env.ok(&["info", "tool@1.0"]).await.stdout;
    assert!(info.contains("    tag       tool-1.0\n"), "{info}");

    env.ok(&["origin", "tool", "new/tool@tool-2.0"]).await;
    crate::release_in(&env, "new/tool", "tool", "3.0");
    let info = env.ok(&["info", "tool"]).await.stdout;
    assert!(
        !info.contains("other-v*") && !info.contains("*.tar.gz"),
        "{info}"
    );
    assert!(env.ok(update).await.stdout.contains("3.0"));
}

/// Archives from before RAR5 have `\` between directories, wherever they were
/// made.
#[tokio::test]
async fn local_rar_with_directories() {
    let env = Env::new().await;
    env.put(env.path("tool.rar"), include_bytes!("nested.rar"));
    env.ok(&["install", "/root/tool.rar", "--as", "tool@1.0"])
        .await;
    env.verifies().await;

    let tool = env.package("tool/1.0/bin/tool");
    assert_eq!(env.read(tool), b"#!/bin/sh\necho nested\n");
    assert!(env.exists(env.path("bin/tool")));
    let readme = env.package("tool/1.0/share/doc/tool/README");
    assert_eq!(env.read(readme), b"readme\n");
    let installed = env.fs.list(env.unpacked("tool"));
    assert!(
        installed
            .iter()
            .all(|path| !path.to_string_lossy().contains('\\')),
        "{installed:?}"
    );
}

/// Where something was installed from is not remembered, since that is often
/// somewhere it does not stay, like where downloads go.
#[tokio::test]
async fn where_it_was_is_forgotten() {
    let env = Env::new().await;
    env.runnable(env.path("Downloads/tool/bin/tool"));
    env.ok(&["install", "/root/Downloads/tool", "--as", "tool@1"])
        .await;
    env.remove(env.path("Downloads/tool/bin/tool"));

    let stored = env.stored();
    let mentions = |text: &str| text.contains("Downloads");
    assert!(!stored.iter().any(|text| mentions(text)), "{stored:#?}");

    for args in [&["ls"][..], &["info", "tool"], &["cache", "ls"]] {
        let output = env.ok(args).await;
        assert!(!mentions(&output.stdout), "{output:#?}");
    }

    let output = env.ok(&["info", "tool"]).await.stdout;
    assert!(output.contains("    from      tool (local)\n"), "{output}");
    env.verifies().await;

    // From somewhere else, it is the same thing.
    env.runnable(env.path("elsewhere/tool/bin/tool"));
    let output = env
        .ok(&["install", "/root/elsewhere/tool", "--as", "tool@1"])
        .await;
    assert!(
        output.stderr.contains("is already installed"),
        "{output:#?}"
    );
}
