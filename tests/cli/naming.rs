//! Naming what to run in a package while it is installed.

use crate::fixtures::{Item, program, tar_gz, target};
use crate::server::Asset;
use crate::test_memory::MemoryExt;
use crate::{Env, pairs};

const KIT: &[&str] = &["tools/run", "tools/go.sh", "extra/app.exe"];

/// Everything there is to see of what is installed.
async fn state(env: &Env) -> (Vec<(String, String)>, String, String) {
    let list = env.ok(&["list"]).await.stdout;
    (env.bin(), env.entries().await, list)
}

async fn nothing_is_left(env: &Env) {
    assert_eq!(state(env).await, (vec![], String::new(), String::new()));
    assert!(!env.exists(env.package("kit")));
    assert!(env.fs.list(env.package(".staging")).is_empty());
}

/// What is asked about the program for Windows in the kit.
const MENU: &str = "add app to the menu of applications?";

#[tokio::test]
async fn stows_and_names() {
    let env = Env::new().await;
    env.kit("1.0", KIT);

    let args = [
        "install",
        "owner/kit",
        "--stow",
        "--entry",
        "./tools/run",
        "--entry",
        "go=tools/go.sh",
    ];
    let output = env.ok(&args).await;
    assert!(output.told("Stowed kit 1.0 (go, run)\n"), "{output:#?}");
    assert!(!output.stderr.contains("entry add"), "{output:#?}");

    let expected = "go   kit  1.0  script  explicit  tools/go.sh\nrun  kit  1.0  link    explicit  tools/run\n";
    assert_eq!(env.entries().await, expected);
    assert!(env.text("bin/go").contains("kit/1.0/tools/go.sh"));
    env.verifies().await;

    // The same command can be run again.
    let output = env.ok(&args).await;
    assert!(output.stderr.contains("is already installed"));
    assert_eq!(env.entries().await, expected);

    // It is remembered, so there is nothing more to tell an update.
    env.kit("2.0", KIT);
    env.ok(&["update"]).await;
    let expected = expected.replace("kit  1.0", "kit  2.0");
    assert_eq!(env.entries().await, expected);
    assert!(env.text("bin/go").contains("kit/2.0/tools/go.sh"));

    env.kit("3.0", &["tools/run"]);
    env.fails_hinting(&["update"], "", &["use --allow-missing go to"])
        .await;
}

#[tokio::test]
async fn names_along_with_automatic_ones() {
    let env = Env::new().await;
    env.kit("1.0", &["kit", "tools/run"]);
    let args = ["install", "owner/kit", "--entry", "tools/run"];
    let output = env.ok(&args).await;
    assert!(output.told("Installed kit 1.0"), "{output:#?}");
    assert_eq!(
        env.entries().await,
        "kit  kit  1.0  link  automatic  kit\nrun  kit  1.0  link  explicit   tools/run\n"
    );

    // Which go first, like they do otherwise.
    env.ok(&["remove", "kit"]).await;
    env.ok(&["install", "owner/kit", "--entry", "kit=tools/run"])
        .await;
    assert_eq!(env.bin(), pairs(&[("kit", "kit/1.0/tools/run")]));
}

#[tokio::test]
async fn naming_is_not_a_strategy() {
    let env = Env::new().await;
    env.kit("1.0", KIT);
    let args = ["install", "owner/kit", "--entry", "tools/run"];
    env.fails_hinting(&args, "", &["use --stow to only unpack it, and --entry"])
        .await;
    nothing_is_left(&env).await;
}

#[tokio::test]
async fn nothing_is_installed_if_one_does_not_work() {
    let env = Env::new().await;
    env.kit("1.0", KIT);
    let programs = "these look like programs:\n  extra/app.exe\n  tools/go.sh\n  tools/other\n  tools/other.sh\n  tools/run\n";

    for (entry, expected, listed) in [
        ("run", "there is no file at run in kit 1.0", true),
        ("tools", "there is no file at tools in kit 1.0", true),
        ("tools/data.txt", "tools/data.txt is not a program", true),
        ("../x", "has to be the path of a file inside", false),
        ("a=", "has to be the path of a file inside", false),
        ("=tools/other", "can't be the name of a program", false),
        ("a b=tools/other", "can't be the name of a program", false),
        ("run=tools/other", "would be run by run", false),
    ] {
        // Nothing is asked about the one that works either.
        let args = [
            "install",
            "owner/kit",
            "--stow",
            "--entry",
            "tools/run",
            "--entry",
            "extra/app.exe",
            "--entry",
            entry,
        ];
        let output = env.answer(&args, &[(MENU, "y")]).await;
        assert!(!output.ok, "{output:#?}");
        let errors = output.errors();
        let has = |text: &str| errors.iter().any(|e| e.contains(text));
        assert!(has(expected), "{entry}: {output:#?}");
        assert!(output.asked.is_empty(), "{entry}: {output:#?}");
        assert_eq!(has(programs), listed, "{output:#?}");
        nothing_is_left(&env).await;
    }

    env.release("tool", "1.0");
    let args = ["install", "owner/kit", "owner/tool", "--entry", "tools/run"];
    env.fails(&args, "--entry can only be used with a single source")
        .await;
    nothing_is_left(&env).await;
}

#[tokio::test]
async fn asks_about_the_menu() {
    let env = Env::new().await;
    env.kit("1.0", KIT);
    let args = ["install", "owner/kit", "--stow", "--entry", "extra/app.exe"];
    let desktop = env.path("share/applications/app.desktop");

    let output = env.ok(&args).await;
    assert!(
        output.stderr.contains("use --desktop to add app"),
        "{output:#?}"
    );
    assert!(!env.exists(&desktop));
    env.ok(&[&args[..], &["--desktop"]].concat()).await;
    assert!(env.exists(&desktop));

    env.ok(&["remove", "kit"]).await;

    // Input which ends decides nothing, so it is asked again.
    let output = env.answer(&args, &[]).await;
    assert!(output.ok, "{output:#?}");
    assert_eq!(output.asked, [MENU]);
    let instead = "use --desktop to add app to the menu of applications";
    let hints = output.hints();
    assert_eq!(
        hints.iter().filter(|h| **h == instead).count(),
        1,
        "{output:#?}"
    );
    assert!(!env.exists(&desktop));

    env.ok(&["remove", "kit"]).await;
    let output = env.answer(&args, &[(MENU, "y")]).await;
    assert!(output.ok, "{output:#?}");
    assert_eq!(output.asked, [MENU]);
    assert!(env.exists(&desktop));

    // It has been decided by then.
    let output = env.answer(&args, &[]).await;
    assert!(output.ok, "{output:#?}");
    assert!(output.asked.is_empty(), "{output:#?}");
}

#[tokio::test]
async fn adds_to_what_is_installed() {
    let env = Env::new().await;
    env.kit("1.0", KIT);
    env.ok(&["install", "owner/kit", "--stow"]).await;
    env.put(env.package("kit/1.0/mine"), b"mine");

    let first = ["install", "owner/kit@v1.0", "--entry", "tools/run"];
    let output = env.ok(&first).await;
    assert!(
        output.told("Added run to kit 1.0, which was already installed\n"),
        "{output:#?}"
    );
    assert_eq!(env.bin(), pairs(&[("run", "kit/1.0/tools/run")]));
    // It is not unpacked again.
    assert!(env.exists(env.package("kit/1.0/mine")));

    // While another version is in use.
    env.kit("2.0", KIT);
    env.ok(&["update"]).await;
    let output = env
        .ok(&["install", "owner/kit@v1.0", "--entry", "tools/other"])
        .await;
    assert!(
        output
            .stderr
            .contains("Switched to kit 1.0, which was already installed, and added other"),
        "{output:#?}"
    );
    assert_eq!(
        env.bin(),
        pairs(&[
            ("other", "kit/1.0/tools/other"),
            ("run", "kit/1.0/tools/run")
        ])
    );
    let output = env.ok(&["list"]).await;
    assert!(output.stdout.contains("*  kit  1.0"), "{output:#?}");

    // One that is there already only switches.
    env.ok(&["use", "kit@2.0"]).await;
    let output = env.ok(&first).await;
    assert!(output.stderr.contains("Switched to kit 1.0"));

    let before = state(&env).await;
    let args = ["install", "owner/kit@v1.0", "--entry", "run=tools/other"];
    env.fails_hinting(&args, "", &["use `stuva entry edit run` to change it"])
        .await;

    // What somebody has removed is not linked to.
    env.remove(env.package("kit/1.0/tools/go.sh"));
    let args = ["install", "owner/kit@v1.0", "--entry", "tools/go.sh"];
    env.fails_hinting(&args, "", &["install it again with --force"])
        .await;
    assert_eq!(state(&env).await, before);
    env.ok(&[&args[..], &["--force"]].concat()).await;
    assert_eq!(env.commands(), ["go.sh", "other", "run"]);
}

#[tokio::test]
async fn does_not_take_what_belongs_to_others() {
    let env = Env::new().await;
    env.kit("1.0", KIT);
    env.release("tool", "1.0");
    env.ok(&["install", "owner/tool"]).await;
    env.put(env.path("bin/mine"), b"mine");
    let before = state(&env).await;

    let install = ["install", "owner/kit", "--stow", "--entry"];
    let args = [&install[..], &["tool=tools/run", "--force"]].concat();
    env.fails_hinting(
        &args,
        "tool already is an entrypoint of tool",
        &["use --entry <name>=<path> to run it by another name"],
    )
    .await;
    let args = [&install[..], &["mine=tools/run"]].concat();
    // While what is not in a package does not keep it from being installed.
    assert_eq!(state(&env).await, before);
    assert!(!env.exists(env.package("kit")));
    let output = env.ok(&args).await;
    let hint = "run it by another name with `stuva entry rename mine <NAME>`";
    assert!(output.hints().contains(&hint), "{output:#?}");
    assert_eq!(env.read(env.path("bin/mine")), b"mine");

    // Which the hint does.
    env.ok(&["entry", "rename", "mine", "other"]).await;
    assert_eq!(env.read(env.path("bin/mine")), b"mine");
    assert!(
        env.bin()
            .contains(&pairs(&[("other", "kit/1.0/tools/run")])[0])
    );
    env.verifies().await;
}

#[tokio::test]
async fn names_what_has_moved() {
    let env = Env::new().await;
    env.kit("1.0", KIT);
    let args = ["install", "owner/kit", "--stow", "--entry", "tools/run"];
    env.ok(&args).await;

    env.kit("2.0", &["bin2/run"]);
    let args = ["install", "owner/kit", "--entry", "bin2/run"];
    let before = state(&env).await;
    env.fails_hinting(&args, "", &["use --allow-missing run to"])
        .await;
    assert_eq!(state(&env).await, before);

    env.ok(&[&args[..], &["--allow-missing", "run"]].concat())
        .await;
    assert_eq!(env.bin(), pairs(&[("run", "kit/2.0/bin2/run")]));
    assert_eq!(
        env.entries().await,
        "run  kit  2.0  link  explicit  bin2/run\n"
    );
}

#[tokio::test]
async fn paths_with_an_equals_sign() {
    let env = Env::new().await;
    let name = format!("kit-1.0-{}.tar.gz", target());
    let data = tar_gz(&[
        Item::Program("a=b", program("root")),
        Item::Program("x/c=d", program("nested")),
    ]);
    env.server
        .release("owner/kit", "v1.0", vec![Asset::new(&name, data)]);

    let args = [
        "install",
        "owner/kit",
        "--stow",
        "--entry",
        "./a=b",
        "--entry",
        "x/c=d",
        "--entry",
        "e=x/c=d",
    ];
    env.ok(&args).await;
    assert_eq!(
        env.bin(),
        pairs(&[
            ("a-b", "kit/1.0/a=b"),
            ("c-d", "kit/1.0/x/c=d"),
            ("e", "kit/1.0/x/c=d")
        ])
    );
}

/// Fail every change that is made one at a time, after which there is nothing
/// left of it.
#[tokio::test]
async fn failing_leaves_nothing_behind() {
    let mut failures = 0;

    for after in 0.. {
        let env = Env::new().await;
        env.kit("1.0", KIT);

        let _ = env.fs.fail(after, 1);
        let output = env
            .run(&[
                "install",
                "owner/kit",
                "--stow",
                "--desktop",
                "--entry",
                "extra/app.exe",
                "--entry",
                "tools/run",
            ])
            .await;
        let _ = env.fs.fail(0, 0);

        if output.ok {
            assert_eq!(env.commands(), ["app", "run"]);
            env.verifies().await;

            if after > 60 {
                break;
            }
        } else {
            assert_eq!(
                state(&env).await,
                (vec![], String::new(), String::new()),
                "{output:#?}"
            );
            assert!(!env.exists(env.package("kit")), "{output:#?}");
            assert!(!env.exists(env.path("share/applications/app.desktop")));
            failures += 1;
        }
    }

    assert!(failures > 4, "{failures}");
}

/// Repositories with several projects in them can have the name of each in front
/// of a slash or an at sign.
#[tokio::test]
async fn tags_with_projects_in_them() {
    for prefix in ["tool/v", "@owner/tool@"] {
        let env = Env::new().await;

        let release = |tag: &str, text: &str| {
            let name = format!("tool-{}.tar.gz", target());
            let archive = tar_gz(&[Item::Program("tool", program(text))]);
            env.server
                .release("owner/tool", tag, vec![Asset::new(&name, archive)]);
        };

        let tag = format!("{prefix}1.0.0");
        release(&tag, "1");
        env.ok(&["install", &format!("owner/tool@{tag}")]).await;
        assert!(env.ok(&["list"]).await.stdout.contains("1.0.0"));

        release(&format!("{prefix}1.1.0"), "2");

        // More than there is on one page.
        for n in 0..150 {
            release(&format!("other/v9.0.{n}"), "3");
        }

        env.ok(&["update"]).await;
        assert_eq!(env.read(env.path("bin/tool")), program("2"));
    }
}
