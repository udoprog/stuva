//! The Wine and Proton to run programs for Windows with.

use std::path::{Path, PathBuf};

use crate::{Env, Executable};

impl Env {
    /// Put something that can be run at a path.
    pub(crate) fn runnable(&self, path: impl AsRef<Path>) -> String {
        let path = path.as_ref();
        self.put(path, b"#!/bin/sh\n");
        self.fs.set_executable(path, true).unwrap();
        path.to_str().unwrap().to_owned()
    }

    pub(crate) fn steam(&self, path: &str) -> PathBuf {
        self.path("share/Steam").join(path)
    }

    /// What is listed, without the paths.
    async fn wines(&self) -> Vec<String> {
        let output = self.ok(&["wine", "list"]).await;
        let lines = output.stdout.lines();

        lines
            .map(|line| {
                let (line, _) = line.split_once(" /").unwrap();
                line.split_whitespace().collect::<Vec<_>>().join(" ")
            })
            .collect()
    }
}

/// A computer with Wine, Proton in two libraries of Steam that are called the
/// same, and some in `compatibilitytools.d`.
pub(crate) async fn gamer() -> Env {
    let mut env = Env::new().await;
    env.home = Some(env.path("home"));
    env.runnable(env.path("bin/wine"));

    for path in [
        "steamapps/common/Proton - Experimental",
        "steamapps/common/Proton Hotfix",
        "compatibilitytools.d/Proton-GE Latest",
        "compatibilitytools.d/Proton-CachyOS Latest",
    ] {
        env.runnable(env.steam(path).join("proton"));
    }

    env.put(
        env.steam("steamapps/common/Proton EasyAntiCheat Runtime/toolmanifest.vdf"),
        b"",
    );

    let library = env.path("games");
    env.runnable(library.join("steamapps/common/Proton - Experimental/proton"));

    env.put(
        env.steam("steamapps/libraryfolders.vdf"),
        format!(
            "\"libraryfolders\"\n{{\n\t\"path\"\t\t\"{}\"\n\t\"path\"\t\t\"{}\"\n}}\n",
            env.path("share/Steam").display(),
            library.display()
        ),
    );

    let root = env.path("home/.steam/root");
    env.fs.create_dir_all(root.parent().unwrap()).unwrap();
    env.fs.symlink(env.path("share/Steam"), &root).unwrap();
    env
}

#[tokio::test]
async fn lists_each_once() {
    let mut env = gamer().await;

    let output = env.ok(&["wine", "list"]).await;
    assert_eq!(
        output.stdout,
        "\
*  wine                        wine    found  /root/bin/wine
   proton-experimental-fa7047  proton  found  /root/share/Steam/steamapps/common/Proton - Experimental/proton
   proton-experimental-6e2207  proton  found  /root/games/steamapps/common/Proton - Experimental/proton
   proton-ge-latest            proton  found  /root/share/Steam/compatibilitytools.d/Proton-GE Latest/proton
   proton-cachyos-latest       proton  found  /root/share/Steam/compatibilitytools.d/Proton-CachyOS Latest/proton
   proton-hotfix               proton  found  /root/share/Steam/steamapps/common/Proton Hotfix/proton
"
    );
    let hint = "`stuva entry edit <name> --wine proton-experimental-fa7047`";
    let last = output.hints().last().copied();
    assert!(last.is_some_and(|last| last.ends_with(hint)), "{output:#?}");
    let before = env.wines().await;

    // The variable decides, whether it is one of them or not.
    env.vars = vec![("STUVA_WINE", String::from("proton"))];
    let listed = env.wines().await;
    assert_eq!(listed[0], "wine wine found");
    assert_eq!(listed[1], format!("* {}", before[1]));

    let other = env.runnable(env.path("opt/wine-11/bin/wine"));
    env.vars = vec![("STUVA_WINE", other)];
    let output = env.ok(&["wine", "list"]).await;
    let expected = "*  wine-11                     wine    chosen  /root/opt/wine-11/bin/wine\n";
    assert!(output.stdout.ends_with(expected), "{output:#?}");
    assert_eq!(output.stdout.matches('*').count(), 1);
    assert!(output.stderr.contains("wine-11 is used since STUVA_WINE"));

    env.vars = vec![("STUVA_WINE", String::from("/nowhere/wine"))];
    let output = env.ok(&["wine", "list"]).await;
    assert!(!output.stdout.contains('*'), "{output:#?}");
    let expected = "STUVA_WINE is set to /nowhere/wine, which was not found";
    assert!(output.stderr.contains(expected), "{output:#?}");
}

#[tokio::test]
async fn names_stay_the_same() {
    let env = gamer().await;
    let name = |line: &str| line.split(' ').next().unwrap().to_owned();
    let other = name(&env.wines().await[2]);

    let expected = "does not tell which one it is: proton-experimental-";
    env.fails(&["wine", "remove", "proton-experimental"], expected)
        .await;

    // The library is on a disk that is not there at times, and the longer name
    // is not for anything else by then.
    let proton = env.path("games/steamapps/common/Proton - Experimental/proton");
    env.remove(&proton);
    assert_eq!(env.wines().await[1], "proton-experimental proton found");
    let missing = format!("there is no Wine or Proton called {other}");
    env.fails(&["wine", "remove", &other], &missing).await;

    env.runnable(&proton);
    env.remove(env.steam("steamapps/common/Proton - Experimental/proton"));
    assert_eq!(env.wines().await[1], "proton-experimental proton found");
    let found = "proton-experimental is not something that you have added";
    env.fails(&["wine", "remove", &other], found).await;
    env.fails(&["wine", "remove", "proton-experimental"], found)
        .await;
}

#[tokio::test]
async fn remembers_what_is_added() {
    let env = Env::new().await;
    let output = env.ok(&["wine", "list"]).await;
    assert_eq!(output.stdout, "");
    assert!(output.stderr.contains("`stuva wine add`"), "{output:#?}");

    let wine = env.runnable(env.path("opt/wine-11/bin/wine"));
    let proton = env.runnable(env.path("opt/My Proton/proton"));

    // Relative to the current directory.
    let output = env.ok(&["wine", "add", "./opt/wine-11/bin/wine"]).await;
    let expected = format!("Added {wine} as wine-11\n");
    assert!(output.told(&expected), "{output:#?}");
    let expected = "by using `stuva entry edit <name> --wine wine-11`";
    let last = output.hints().last().copied();
    assert!(
        last.is_some_and(|last| last.ends_with(expected)),
        "{output:#?}"
    );

    env.ok(&["wine", "add", &proton, "--as", "Mine"]).await;

    // Neither is used unless it is chosen.
    let output = env.ok(&["wine", "list"]).await;
    assert_eq!(
        output.stdout,
        format!("  mine     proton  added  {proton}\n  wine-11  wine    added  {wine}\n")
    );

    let output = env.ok(&["wine", "add", &wine]).await;
    assert!(output.stderr.contains("already been added as wine-11"));
    env.fails(
        &["wine", "add", &wine, "--as", "other"],
        "already been added as wine-11",
    )
    .await;

    // It can be on a disk that is not there at times.
    env.remove(&wine);
    assert_eq!(
        env.wines().await,
        ["mine proton added", "wine-11 wine missing"]
    );

    let output = env.ok(&["wine", "remove", "wine-11"]).await;
    assert!(output.told("Removed wine-11"), "{output:#?}");
    env.ok(&["wine", "rm", "mine"]).await;
    assert!(env.wines().await.is_empty());
    assert!(env.exists(&proton));
    env.fails(
        &["wine", "remove", "mine"],
        "there is no Wine or Proton called mine",
    )
    .await;
}

/// Something that the variable is set to is listed since it is used, without
/// making a difference to what others are called.
#[tokio::test]
async fn adds_what_the_variable_is_set_to() {
    let mut env = gamer().await;
    let before = env.wines().await;

    let hotfix = env.runnable(env.path("opt/Proton Hotfix/proton"));
    env.vars = vec![("STUVA_WINE", hotfix.clone())];
    let listed = env.wines().await;
    assert_eq!(listed[1..6], before[1..]);
    assert!(listed[6].starts_with("* proton-hotfix-"), "{listed:#?}");
    assert!(listed[6].ends_with(" chosen"), "{listed:#?}");

    env.ok(&["wine", "add", &hotfix]).await;
    let added = listed[6].replace("chosen", "added");
    assert_eq!(env.wines().await[6], added);

    env.vars.clear();
    let listed = env.wines().await;
    assert_eq!(listed[..6], before);
    assert_eq!(format!("* {}", listed[6]), added);
}

#[tokio::test]
async fn refuses_what_can_not_be_run() {
    let env = gamer().await;
    let before = env.wines().await;

    let file = env.path("opt/wine");
    env.put(&file, b"");
    let file = file.to_str().unwrap();

    for (args, expected) in [
        (
            &["opt/nothing"][..],
            "there is nothing at /root/opt/nothing",
        ),
        (&["opt"], "/root/opt is a directory"),
        (&[file], "is not something that can be run"),
    ] {
        env.fails(&[&["wine", "add"], args].concat(), expected)
            .await;
    }

    env.fs.set_executable(file, true).unwrap();

    for (name, expected) in [
        ("wine", "wine means whichever is found"),
        ("proton", "proton means whichever is found"),
        ("a b", "a b can't be used as a name"),
        ("proton-hotfix", "proton-hotfix is what /root/share/Steam"),
    ] {
        env.fails(&["wine", "add", file, "--as", name], expected)
            .await;
    }

    assert_eq!(env.wines().await, before);
}

#[tokio::test]
async fn adds_what_is_called_the_same() {
    let env = gamer().await;

    // It is found already, so this only gives it another name.
    let hotfix = env.steam("steamapps/common/Proton Hotfix/proton");
    let hotfix = hotfix.to_str().unwrap();
    let output = env.ok(&["wine", "add", hotfix]).await;
    assert!(output.stderr.contains("found as proton-hotfix"));
    assert_eq!(env.wines().await[5], "proton-hotfix proton found");
    env.ok(&["wine", "add", hotfix, "--as", "hot"]).await;
    let listed = env.wines().await;
    assert_eq!(listed.len(), 6);
    assert_eq!(listed[5], "hot proton added");

    env.ok(&["wine", "remove", "hot"]).await;
    assert_eq!(env.wines().await[5], "proton-hotfix proton found");

    // This one is not the same, and what was there keeps its name.
    let other = env.runnable(env.path("opt/Proton Hotfix/proton"));
    env.ok(&["wine", "add", &other]).await;
    let listed = env.wines().await;
    assert_eq!(listed[5], "proton-hotfix proton found");
    assert!(listed[6].starts_with("proton-hotfix-"), "{listed:#?}");

    // What has been added keeps its name if something is found later.
    let mine = env.runnable(env.path("opt/proton"));
    env.ok(&["wine", "add", &mine, "--as", "ge-proton10-4"])
        .await;
    env.runnable(env.steam("compatibilitytools.d/GE-Proton10-4/proton"));
    let listed = env.wines().await;
    assert_eq!(listed.len(), 9);
    assert!(listed.contains(&String::from("ge-proton10-4 proton added")));
    let found = listed.iter().filter(|w| w.starts_with("ge-proton10-4-"));
    assert_eq!(found.count(), 1, "{listed:#?}");
}

#[tokio::test]
async fn managed_proton_updates() {
    use crate::fixtures::{Item, tar_gz};
    use crate::server::Asset;
    let env = Env::new().await;
    // Which come with the version of Proton that they are based on.
    for version in ["GE-Proton9-20", "GE-Proton10-1"] {
        env.server.release(
            "GloriousEggroll/proton-ge-custom",
            version,
            vec![Asset::new(
                "GE-Proton.tar.gz",
                tar_gz(&[
                    Item::Script("GE-Proton/proton", b"#!/bin/sh\n"),
                    Item::File("GE-Proton/version", version.as_bytes()),
                ]),
            )],
        );
        let command: &[&str] = match version {
            "GE-Proton9-20" => &["wine", "install", "proton"],
            _ => &["wine", "update"],
        };

        let output = env.ok(&[command, &["--dry-run"]].concat()).await;
        assert!(output.stderr.contains("apart from the cache"), "{output:?}");
        env.ok(command).await;
        let output = env.ok(&["wine", "ls"]).await;
        assert!(output.stdout.contains("managed-proton"), "{output:?}");
        assert!(!output.stdout.contains("missing"), "{output:?}");
    }

    let output = env.ok(&["wine", "update"]).await;
    assert!(output.stdout.contains("up to date") || output.stderr.contains("up to date"));
    let output = env.ok(&["list"]).await;
    assert!(output.stdout.contains("10-1"), "{output:?}");
}

/// What is forgotten is still used if it is the default, like it is by what it
/// was chosen for.
#[tokio::test]
async fn removing_the_default() {
    let env = Env::new().await;
    let wine = env.runnable(env.path("opt/wine-11/bin/wine"));
    env.ok(&["wine", "add", &wine]).await;
    env.ok(&["wine", "default", "wine-11"]).await;
    assert_eq!(env.wines().await, ["* wine-11 wine added"]);

    let output = env.ok(&["wine", "rm", "wine-11"]).await;
    let expected = format!("It still is the default for programs for Windows, which is {wine}");
    assert!(output.stderr.contains(&expected), "{output:#?}");
    assert_eq!(env.wines().await, ["* wine-11 wine chosen"]);

    env.remove(&wine);
    let output = env.ok(&["wine", "list"]).await;
    assert!(
        output.stderr.contains("The default can't be found"),
        "{output:#?}"
    );
}
