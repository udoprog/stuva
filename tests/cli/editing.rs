//! Changing what packages are run by, including what stuva came up with.

use crate::fixtures::{Item, program, tar_gz, target};
use crate::server::Asset;
use crate::test_memory::MemoryExt;
use crate::{Env, Output, pairs, release_vodka};

/// What the archive has in the menu, where the name of the file is that of the
/// application rather than that of the program.
pub(crate) const ENTRY: &str = "share/applications/org.example.Tool.desktop";

impl Env {
    /// Release something with a program and a desktop entry for it.
    pub(crate) fn tool(&self, version: &str, files: &[&str]) {
        let entry = "[Desktop Entry]\nName=Tool\nName[sv]=Verktyg\nIcon=tool\nExec=tool --new %U\nMimeType=text/plain;\n\n[Desktop Action x]\nName=X\nExec=tool x\n";

        let items = files
            .iter()
            .map(|file| match *file {
                ENTRY => Item::File(file, entry.as_bytes()),
                file => Item::Program(file, program(version)),
            })
            .collect::<Vec<_>>();

        let name = format!("tool-{version}-{}.tar.gz", target());
        let asset = Asset::new(&name, tar_gz(&items));
        self.server
            .release("owner/tool", &format!("v{version}"), vec![asset]);
    }

    /// The names of everything in the menu.
    fn menu(&self) -> Vec<String> {
        self.fs
            .list(self.path("share/applications"))
            .iter()
            .map(|path| path.file_name().unwrap().to_str().unwrap().to_owned())
            .collect()
    }

    fn entry(&self, name: &str) -> String {
        self.text(&format!("share/applications/{name}.desktop"))
    }
}

/// Change something, and return what was said about it.
async fn edit(env: &Env, name: &str, args: &[&str]) -> Output {
    let output = env.ok(&[&["entry", "edit", name], args].concat()).await;
    env.verifies().await;
    output
}

#[tokio::test]
async fn explicit_ones() {
    let env = Env::new().await;
    env.kit("1.0", &["tools/run", "tools/go.sh", "extra/app.exe"]);
    env.ok(&["install", "owner/kit", "--stow"]).await;
    env.ok(&["entry", "add", "kit", "tools/run"]).await;

    let output = edit(&env, "run", &["--as", "go", "--path", "tools/go.sh"]).await;
    let expected = "Changed run to go in kit 1.0, which runs tools/go.sh\n";
    assert!(output.told(expected), "{output:#?}");
    assert_eq!(env.commands(), ["go"]);

    let args = ["--path", "extra/app.exe", "--desktop", "--title", "My app"];
    let output = edit(&env, "go", &args).await;
    let expected = "which uses Wine to run extra/app.exe and is in the menu as My app\n";
    assert!(output.says(expected), "{output:#?}");
    assert_eq!(
        env.entries().await,
        "go  kit  1.0  wine  explicit  extra/app.exe\n"
    );
    assert!(env.entry("go").contains("\nName=My app\n"));
    assert!(env.exists(env.path("share/stuva/icons/go.png")));

    // Along with everything that is generated for it.
    edit(&env, "go", &["--as", "app"]).await;
    assert_eq!(env.menu(), ["app.desktop"]);
    assert!(env.entry("app").contains("\nName=My app\n"));
    assert!(env.exists(env.path("share/stuva/icons/app.png")));
    assert!(!env.exists(env.path("share/stuva/icons/go.png")));

    let output = edit(&env, "app", &["--title", "My app"]).await;
    assert!(output.says("already is like that"), "{output:#?}");

    env.kit("2.0", &["extra/app.exe"]);
    env.ok(&["update"]).await;
    assert!(env.entry("app").contains("\nName=My app\n"));
    assert!(env.entry("app").contains("kit/2.0/extra\n"));

    // What it is called and runs is what makes it what it is.
    let output = edit(&env, "app", &["--reset"]).await;
    let expected = "Reset app in kit 2.0, which uses Wine to run extra/app.exe\n";
    assert!(output.told(expected), "{output:#?}");
    assert!(env.menu().is_empty());

    // Nothing is unpacked again.
    env.put(env.package("kit/2.0/mine"), b"mine");
    env.ok(&["entry", "edit", "app", "--as", "b"]).await;
    assert_eq!(env.commands(), ["b"]);
    assert!(env.exists(env.package("kit/2.0/mine")));
}

#[tokio::test]
async fn what_can_not_be_done() {
    let env = Env::new().await;
    env.kit("1.0", &["kit", "tools/run"]);
    env.ok(&["install", "owner/kit"]).await;
    env.release("tool", "1.0");
    env.ok(&["install", "owner/tool"]).await;
    env.ok(&["entry", "add", "kit", "tools/run"]).await;
    env.put(env.path("bin/mine"), b"mine");
    let before = (env.bin(), env.entries().await);

    for (name, args, expected, hints) in [
        ("kit", &[][..], "tell what to change about kit", &[][..]),
        (
            "x",
            &["--as", "y"],
            "there is no entrypoint called x",
            &["see `stuva entry list` for what there is"],
        ),
        ("x", &["--reset"], "there is no entrypoint called x", &[]),
        (
            "x",
            &["--package", "kit", "--as", "y"],
            "x is not an entrypoint of kit, which only has kit, run",
            &[],
        ),
        (
            "kit",
            &["--as", "../x"],
            "can't be the name of a program",
            &[],
        ),
        (
            "kit",
            &["--as", "run"],
            "run already is an entrypoint of kit",
            &[],
        ),
        (
            "run",
            &["--as", "kit"],
            "kit already is an entrypoint of kit",
            &[],
        ),
        (
            "kit",
            &["--as", "tool", "--force"],
            "tool already is an entrypoint of tool",
            &["use --as to run it by another name"],
        ),
        (
            "kit",
            &["--as", "mine"],
            "exists",
            &["use --force to replace what exists"],
        ),
        (
            "kit",
            &["--path", "x"],
            "there is no file at x in kit 1.0, these look like",
            &[],
        ),
        (
            "run",
            &["--path", "../x"],
            "has to be the path of a file inside",
            &[],
        ),
        (
            "run",
            &["--path", "README.md"],
            "README.md is not a program",
            &["use --path"],
        ),
        (
            "kit",
            &["--path", "README.md"],
            "README.md is not a program",
            &["use --path"],
        ),
    ] {
        let args = [&["entry", "edit", name], args].concat();
        env.fails_hinting(&args, expected, hints).await;
        assert_eq!((env.bin(), env.entries().await), before, "{args:?}");
    }

    assert_eq!(env.read(env.path("bin/mine")), b"mine");
    env.ok(&["entry", "edit", "kit", "--as", "mine", "--force"])
        .await;
    assert_eq!(env.commands(), ["mine", "run", "tool"]);

    for option in ["--title", "--description"] {
        for text in ["", " \n"] {
            let args = ["stuva", "entry", "edit", "b", option, text];
            assert!(<stuva::Opts as clap::Parser>::try_parse_from(args).is_err());
        }
    }
}

#[tokio::test]
async fn automatic_ones_follow_the_rest() {
    let env = Env::new().await;
    env.tool("1.0", &["bin/tool", "bin/other"]);
    env.ok(&["install", "owner/tool"]).await;

    let output = edit(&env, "tool", &["--as", "t"]).await;
    let expected = "Changed tool to t in tool 1.0, which links to bin/tool\n";
    assert!(output.told(expected), "{output:#?}");
    let bin = |version: &str, dir: &str| {
        pairs(&[
            ("other", &format!("tool/{version}/{dir}other")),
            ("t", &format!("tool/{version}/{dir}tool")),
        ])
    };
    assert_eq!(env.bin(), bin("1.0", "bin/"));
    assert_eq!(
        env.entries().await,
        "other  tool  1.0  link  automatic  bin/other\nt      tool  1.0  link  modified   bin/tool\n"
    );
    let output = env.ok(&["info", "tool"]).await;
    assert!(
        output
            .stdout
            .contains("bin/t links to bin/tool (modified)\n"),
        "{output:#?}"
    );

    // It is somewhere else in this one, which is not up to the user.
    env.tool("2.0", &["tool", "other"]);
    env.ok(&["update"]).await;
    assert_eq!(env.bin(), bin("2.0", ""));
    env.ok(&["use", "tool@1.0"]).await;
    assert_eq!(env.bin(), bin("1.0", "bin/"));
    env.ok(&["use", "tool@2.0"]).await;

    // The name is free for something else, until it is wanted back.
    edit(&env, "other", &["--as", "tool"]).await;
    assert_eq!(
        env.bin(),
        pairs(&[("t", "tool/2.0/tool"), ("tool", "tool/2.0/other")])
    );
    env.fails(
        &["entry", "edit", "t", "--reset"],
        "tool already is an entrypoint of tool",
    )
    .await;
    env.fails(
        &["entry", "add", "tool", "other", "--as", "t"],
        "t already is an entrypoint of tool which runs tool",
    )
    .await;

    let output = edit(&env, "tool", &["--reset"]).await;
    assert!(output.told("Reset tool to other in"), "{output:#?}");
    edit(&env, "t", &["--as", "tool"]).await;
    let automatic =
        "other  tool  2.0  link  automatic  other\ntool   tool  2.0  link  automatic  tool\n";
    assert_eq!(env.entries().await, automatic);
}

#[tokio::test]
async fn updates_do_not_lose_changes() {
    let env = Env::new().await;
    env.tool("1.0", &["bin/tool", "bin/other", "bin/third"]);
    env.ok(&["install", "owner/tool"]).await;
    edit(&env, "other", &["--as", "o"]).await;
    edit(&env, "tool", &["--path", "bin/third"]).await;
    assert_eq!(env.read(env.path("bin/tool")), program("1.0"));
    let before = (env.bin(), env.entries().await);

    // One is no longer there, and neither is what the other was changed to.
    env.tool("2.0", &["bin/tool", "bin/fourth"]);
    let output = env
        .fails(&["update"], "would disappear with tool 2.0")
        .await;
    let expected = "\n  o: there is no automatic other in this version\n  tool: there is no file at bin/third\n";
    assert!(
        output.errors().iter().any(|e| e.contains(expected)),
        "{output:#?}"
    );
    let hint = "use --allow-missing o --allow-missing tool to";
    assert!(
        output.hints().iter().any(|h| h.starts_with(hint)),
        "{output:#?}"
    );
    assert_eq!((env.bin(), env.entries().await), before);

    // Some of them is not enough, and all of them are still named.
    let some = ["update", "--allow-missing", "o"];
    let output = env.fails(&some, "would disappear with tool 2.0").await;
    let hint = "use --allow-missing o --allow-missing tool to go on without them, and add them again if they are somewhere else";
    assert_eq!(output.hints(), [hint], "{output:#?}");
    let output = env
        .ok(&[&some[..], &["--allow-missing", "tool"]].concat())
        .await;
    assert!(
        output
            .stderr
            .contains("tool: the changes to o are gone, since there is no automatic other"),
        "{output:#?}"
    );
    assert_eq!(
        env.bin(),
        pairs(&[
            ("fourth", "tool/2.0/bin/fourth"),
            ("tool", "tool/2.0/bin/tool")
        ])
    );

    // They are forgotten, so they do not come back.
    env.ok(&["use", "tool@1.0"]).await;
    assert_eq!(env.commands(), ["other", "third", "tool"]);
    assert!(!env.entries().await.contains("modified"));
}

#[tokio::test]
async fn removing_and_resetting() {
    let env = Env::new().await;
    env.tool("1.0", &["tool", "other"]);
    env.ok(&["install", "owner/tool"]).await;
    let before = (env.bin(), env.entries().await);

    edit(&env, "tool", &["--as", "t", "--title", "T"]).await;
    env.ok(&["entry", "remove", "t"]).await;
    assert_eq!(env.commands(), ["other"]);
    env.tool("2.0", &["tool", "other"]);
    env.ok(&["update"]).await;
    env.ok(&["use", "tool@1.0"]).await;
    assert_eq!(env.commands(), ["other"]);

    edit(&env, "tool", &["--reset"]).await;
    assert_eq!((env.bin(), env.entries().await), before);

    // What is changed at the same time is kept.
    edit(&env, "tool", &["--as", "t", "--kind", "script"]).await;
    let output = edit(&env, "t", &["--reset", "--as", "u"]).await;
    assert!(output.told("Reset t to u in"), "{output:#?}");
    assert!(env.bin().contains(&pairs(&[("u", "tool/1.0/tool")])[0]));

    // Nothing is left of it once it has been removed.
    env.ok(&["remove", "tool"]).await;
    env.ok(&["install", "owner/tool"]).await;
    assert_eq!(env.commands(), ["other", "tool"]);
}

#[tokio::test]
async fn stowing_leaves_changes_for_later() {
    let env = Env::new().await;
    env.tool("1.0", &["tool", "other"]);
    env.ok(&["install", "owner/tool"]).await;
    edit(&env, "tool", &["--as", "t"]).await;

    env.ok(&["install", "owner/tool", "--stow"]).await;
    assert!(env.bin().is_empty());
    let listed = "t  tool  1.0  -  modified  tool\n";
    assert_eq!(env.entries().await, listed);
    let output = edit(&env, "t", &["--as", "u"]).await;
    assert!(
        output.says("is not exposed while it is only stowed"),
        "{output:#?}"
    );

    // Nor is it of any concern that it is not in there.
    env.tool("2.0", &["other"]);
    env.ok(&["update"]).await;
    let args = ["install", "owner/tool", "--no-stow"];
    env.fails_hinting(&args, "", &["use --allow-missing u"])
        .await;
    env.ok(&["use", "tool@1.0"]).await;
    env.ok(&["install", "owner/tool@v1.0", "--no-stow"]).await;
    assert_eq!(env.commands(), ["other", "u"]);
}

#[tokio::test]
async fn menu_for_any_program() {
    let env = Env::new().await;
    env.tool("1.0", &["tool"]);
    env.ok(&["install", "owner/tool"]).await;

    let output = edit(&env, "tool", &["--title", "x"]).await;
    let hints = output.hints();
    assert!(
        hints.iter().any(|h| h.starts_with("use --desktop to add")),
        "{output:#?}"
    );
    assert!(env.menu().is_empty());

    // Whatever it is called can't turn into anything else.
    for (title, expected) in [
        ("It's \"100%\"", "It's \"100%\""),
        (r"C:\new", r"C:\\new"),
        (
            "a\nExec=b\r\n# stuva-package: c",
            r"a\nExec=b\r\n# stuva-package: c",
        ),
    ] {
        edit(&env, "tool", &["--desktop", "--title", title]).await;
        assert_eq!(
            env.entry("tool"),
            format!(
                "# stuva-package: tool\n[Desktop Entry]\nType=Application\nName={expected}\nExec={}\nIcon={}\n",
                env.path("bin/tool").display(),
                env.path("share/stuva/icons/tool.svg").display()
            )
        );
    }

    env.ok(&["entry", "add", "tool", "tool", "--as", "b", "--desktop"])
        .await;
    assert_eq!(env.menu(), ["b.desktop", "tool.desktop"]);
    assert!(env.entry("b").contains("\nName=b\n"));

    // The answer for the package is about something else.
    env.ok(&["install", "owner/tool", "--no-desktop"]).await;
    assert_eq!(env.menu(), ["b.desktop", "tool.desktop"]);
    env.tool("2.0", &["tool"]);
    env.ok(&["update"]).await;
    assert_eq!(env.menu(), ["b.desktop", "tool.desktop"]);
    env.ok(&["info", "tool"]).await;

    env.ok(&["remove", "tool"]).await;
    assert!(env.menu().is_empty());
}

#[tokio::test]
async fn descriptions() {
    let env = Env::new().await;
    env.tool("1.0", &["tool"]);
    env.ok(&["install", "owner/tool"]).await;

    let option = ["--description", "Does things"];
    let output = edit(&env, "tool", &option).await;
    let expected = "which is where its description is used\n";
    assert!(output.says(expected), "{output:#?}");
    let hints = output.hints();
    assert!(
        hints.iter().any(|h| h.starts_with("use --desktop to add")),
        "{output:#?}"
    );
    assert!(
        output.says("description of tool: default -> Does things"),
        "{output:#?}"
    );

    let info = env.ok(&["entry", "info", "tool"]).await.stdout;
    assert!(
        info.contains("  about     Does things, as chosen\n"),
        "{info}"
    );

    edit(&env, "tool", &["--desktop"]).await;
    assert!(
        env.entry("tool")
            .contains("\nName=tool\nComment=Does things\n")
    );

    // It is used for every version, until it is reset.
    env.tool("2.0", &["tool"]);
    env.ok(&["update"]).await;
    assert!(env.entry("tool").contains("\nComment=Does things\n"));
    edit(&env, "tool", &["--reset", "--desktop"]).await;
    assert!(!env.entry("tool").contains("Comment"));

    let args = ["entry", "add", "tool", "tool", "--as", "b", "--desktop"];
    env.ok(&[&args[..], &option].concat()).await;
    assert!(env.entry("b").contains("\nComment=Does things\n"));
}

#[tokio::test]
async fn menu_goes_before_the_package() {
    let env = Env::new().await;
    release_vodka(&env, "0.6.1", 1);
    let install = ["install", "owner/vodka", "--platform", "windows"];
    let output = env.answer(&install, &[]).await;
    assert!(output.ok, "{output:#?}");
    assert!(env.menu().is_empty());

    let name = "vodka-launcher";
    edit(&env, name, &["--title", "Drink"]).await;
    assert!(env.menu().is_empty());

    // The rest of it still goes by the package.
    let with = |option| [&install[..], &[option]].concat();
    env.ok(&with("--desktop")).await;
    assert!(env.entry("vodka-launcher").contains("\nName=Drink\n"));

    edit(&env, name, &["--no-desktop"]).await;
    assert!(env.menu().is_empty());
    release_vodka(&env, "0.7.0", 1);
    env.ok(&["update"]).await;
    assert!(env.menu().is_empty());

    // Which also is what it goes back to.
    edit(&env, name, &["--reset"]).await;
    assert!(env.entry("vodka-launcher").contains("\nName=VODKA\n"));

    edit(&env, name, &["--desktop", "--as", "v"]).await;
    env.ok(&with("--no-desktop")).await;
    assert_eq!(env.menu(), ["v.desktop"]);
    assert!(env.exists(env.path("share/stuva/icons/v.png")));

    // Nothing is left to ask about once it is decided.
    env.ok(&["remove", "vodka"]).await;
    env.ok(&install).await;
    edit(&env, name, &["--no-desktop"]).await;
    let args = [&install[..], &["--force"]].concat();
    let output = env.answer(&args, &[]).await;
    assert!(output.ok, "{output:#?}");
    assert!(output.asked.is_empty(), "{output:#?}");
    assert!(!output.stderr.contains("--desktop"), "{output:#?}");
}

#[tokio::test]
async fn desktop_entries_in_the_archive_are_adapted() {
    let env = Env::new().await;
    let files = ["bin/tool", "bin/other", ENTRY];
    env.tool("1.0", &files);
    env.ok(&["install", "owner/tool"]).await;

    let name = "org.example.Tool";
    let only = [format!("{name}.desktop")];
    let before = env.entry(name);
    assert_eq!(env.menu(), only);

    let expected = |program: &str, title: &str| {
        let path = env.path("bin").join(program);
        let path = path.display();
        let text = before
            .replace(&env.path("bin/tool").display().to_string(), "@")
            .replace("\nName[sv]=Verktyg", "")
            .replace("Name=Tool", &format!("Name={title}"));
        text.replace('@', &path.to_string())
    };

    // It already is in the menu, so there is no need for another one.
    edit(&env, "tool", &["--desktop"]).await;
    assert_eq!(env.entry(name), before);

    let args = ["--as", "t", "--title", "My \"50%\" \\ tool\n"];
    let output = edit(&env, "tool", &args).await;
    assert!(output.says("and is in the menu as My"), "{output:#?}");
    assert_eq!(env.menu(), only);
    let changed = expected("t", r#"My "50%" \\ tool"#);
    assert_eq!(env.entry(name), changed);

    env.tool("2.0", &files);
    env.ok(&["update"]).await;
    assert_eq!(env.entry(name), changed);

    edit(&env, "t", &["--no-desktop"]).await;
    assert!(env.menu().is_empty());
    edit(&env, "t", &["--reset"]).await;
    assert_eq!(env.entry(name), before);

    // It is for something else.
    edit(&env, "other", &["--desktop"]).await;
    let both = ["org.example.Tool.desktop", "other.desktop"];
    assert_eq!(env.menu(), both);
    edit(&env, "other", &["--no-desktop"]).await;
    assert_eq!(env.entry(name), before);

    // The same program is recognized by what it runs, if it is in there.
    env.ok(&["install", "owner/tool", "--stow"]).await;
    assert!(env.menu().is_empty());
    env.ok(&["entry", "add", "tool", "bin/tool", "--as", "s"])
        .await;
    assert!(env.menu().is_empty());
    edit(&env, "s", &["--desktop", "--title", "S"]).await;
    assert_eq!(env.menu(), only);
    assert_eq!(env.entry(name), expected("s", "S"));

    let output = env.ok(&["inspect", "owner/tool"]).await;
    assert!(
        output.stdout.contains(&format!("adapted from {ENTRY}\n")),
        "{output:#?}"
    );
}

#[tokio::test]
async fn one_thing_in_each_place_in_the_menu() {
    let env = Env::new().await;
    let file = "share/applications/tool.desktop";
    let entry = b"[Desktop Entry]\nName=Tool\nExec=tool\n";

    let items = [
        Item::Program("bin/tool", program("1.0")),
        Item::Program("bin/other", program("1.0")),
        Item::File(file, entry),
    ];
    let name = format!("tool-1.0-{}.tar.gz", target());
    let asset = Asset::new(&name, tar_gz(&items));
    env.server.release("owner/tool", "v1.0", vec![asset]);
    env.ok(&["install", "owner/tool"]).await;

    // The one in the archive still is for the program that it came with.
    edit(&env, "tool", &["--as", "t"]).await;
    let output = edit(&env, "other", &["--as", "tool", "--desktop"]).await;
    let warnings = output.warnings();
    let expected = "tool is not in the menu of applications, since something else";
    assert!(
        warnings.iter().any(|w| w.starts_with(expected)),
        "{output:#?}"
    );
    assert_eq!(env.menu(), ["tool.desktop"]);
    let exec = format!("\nExec={}\n", env.path("bin/t").display());
    assert!(env.entry("tool").contains(&exec));
}

/// Fail every change that a command makes one at a time, after which everything
/// has to be like it was before.
async fn failing(args: &[&str]) {
    let mut failures = 0;

    for after in 0.. {
        let env = Env::new().await;
        env.tool("1.0", &["bin/tool", "bin/other", ENTRY]);
        env.ok(&["install", "owner/tool"]).await;
        let change = ["--as", "t", "--title", "T", "--desktop"];
        edit(&env, "tool", &change).await;
        edit(&env, "other", &["--title", "O", "--desktop"]).await;
        env.tool("2.0", &["bin/tool", ENTRY]);

        let state = || {
            ["bin", "share/applications"]
                .iter()
                .flat_map(|dir| env.fs.list(env.path(dir)))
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
async fn failing_to_change_is_undone() {
    failing(&["entry", "edit", "t", "--as", "u", "--title", "U"]).await;
}

#[tokio::test]
async fn failing_to_reset_is_undone() {
    failing(&["entry", "edit", "t", "--reset"]).await;
}

#[tokio::test]
async fn failing_to_update_keeps_changes() {
    failing(&["update", "--allow-missing", "other"]).await;
}
