use crate::fixtures::{Item, program, tar_gz};
use crate::server::Asset;
use crate::{Env, release_vodka, target, vodka_zip};

#[tokio::test]
async fn versions_and_where_they_are_from() {
    let env = Env::new().await;
    env.release("tool", "1.0");
    env.ok(&["install", "owner/tool"]).await;
    env.release("tool", "2.0");
    env.ok(&["update"]).await;

    let host = target();

    let header = format!("tool\n  platform  {host}, that of this computer\n  menu      no\n");

    let block = |version: &str, state: &str| {
        format!(
            "\n  {version}{state}\n    from      github.com/owner/tool\n    tag       v{version}\n    file      tool-{version}-{host}.tar.gz\n    location  {}\n",
            env.package(&format!("tool/{version}")).display()
        )
    };

    let unused = "    exposes   nothing while it is not in use\n";

    let used = format!(
        "    current   {} (hardlink)\n    exposes\n      {} links to tool\n      {} links to doc/tool.1\n",
        env.unpacked("tool/current").display(),
        env.path("bin/tool").display(),
        env.path("share/man/man1/tool.1").display()
    );

    let change = |others: &str| {
        format!(
            "
  what you can do

    see and change how a program is run
      stuva entry info tool

    put a program in the menu of applications
      stuva entry edit tool --desktop
{others}
    install it for another platform
      stuva install owner/tool@v2.0 --platform <PLATFORM> --force

    change how current, the directory that it is run from, is made
      stuva install owner/tool@v2.0 --current <hardlink|copy|symlink>
"
        )
    };
    let switch =
        change("\n    switch to another version that is installed\n      stuva use tool@1.0\n");

    let output = env.ok(&["info", "tool"]).await;
    assert_eq!(
        output.stdout,
        format!(
            "{header}{}{unused}{}{used}{switch}",
            block("1.0", ""),
            block("2.0", " (in use)")
        )
    );

    let output = env.ok(&["info", "tool@2.0"]).await;
    assert_eq!(
        output.stdout,
        format!("{header}{}{used}{}", block("2.0", " (in use)"), change(""))
    );

    let output = env.ok(&["info", "tool@1.0"]).await;
    assert_eq!(
        output.stdout,
        format!("{header}{}{unused}{switch}", block("1.0", ""))
    );

    env.fails(&["info", "tool@3.0"], "tool 3.0 is not installed")
        .await;
    env.fails(&["info", "other"], "other is not installed")
        .await;
}

#[tokio::test]
async fn windows_programs_and_the_menu() {
    let env = Env::new().await;
    release_vodka(&env, "0.6.1", 1);
    env.release("tool", "1.0");
    env.ok(&["install", "owner/tool"]).await;

    let args = ["install", "owner/vodka", "--platform", "windows"];
    env.ok(&[&args[..], &["--no-desktop"]].concat()).await;
    assert_eq!(env.commands(), ["tool", "vodka", "vodka-launcher"]);

    let output = env.ok(&["info", "vodka", "tool"]).await;
    assert!(
        output
            .stdout
            .starts_with("vodka\n  platform  windows, as chosen\n  menu      no, as chosen\n"),
        "{output:#?}"
    );
    assert!(output.stdout.contains("\n\ntool\n"), "{output:#?}");

    let wine = format!(
        "      {} uses Wine to run vodka.exe\n",
        env.path("bin/vodka").display()
    );
    assert!(output.stdout.contains(&wine), "{output:#?}");

    env.ok(&[&args[..], &["--desktop"]].concat()).await;
    let output = env.ok(&["info", "vodka"]).await;
    assert!(output.stdout.contains("  menu      yes\n"), "{output:#?}");
    assert!(
        output
            .stdout
            .contains(".desktop starts vodka-launcher.exe\n"),
        "{output:#?}"
    );
}

#[tokio::test]
async fn from_a_file() {
    let env = Env::new().await;
    let path = env.path("vodka-0.6.1.zip");
    env.put(&path, vodka_zip(1));

    let args = ["install", path.to_str().unwrap(), "--platform", "windows"];
    env.ok(&args).await;

    // Where it was is not remembered, since it often is not there for long.
    let output = env.ok(&["info", "vodka"]).await;
    let from = "    from      vodka-0.6.1.zip (local)\n";
    assert!(output.stdout.contains(from), "{output:#?}");
    assert!(!output.stdout.contains("file:"), "{output:#?}");
    assert!(!output.stdout.contains(" tag "), "{output:#?}");
}

/// The commands which are shown, by what they are said to do.
pub(crate) fn hints(stdout: &str) -> Vec<(String, String)> {
    let (_, hints) = stdout.split_once("\n  what you can do\n").unwrap();
    let mut last = None;
    let mut out = Vec::new();

    for line in hints.lines().filter(|line| !line.is_empty()) {
        let line = line.strip_prefix("    ").unwrap();

        match line.strip_prefix("  ") {
            Some(command) => out.push((String::from(last.unwrap()), command.to_owned())),
            None => last = Some(line),
        }
    }

    out
}

/// Split a command like a shell does, without the name of the program.
pub(crate) fn split(command: &str) -> Vec<String> {
    let mut args = vec![String::new()];
    let mut quoted = false;

    for c in command.chars() {
        match c {
            '\'' => quoted = !quoted,
            ' ' if !quoted => args.push(String::new()),
            c => args.last_mut().unwrap().push(c),
        }
    }

    assert!(!quoted, "{command}");
    assert_eq!(args.remove(0), "stuva", "{command}");
    args
}

/// Something with a setting of every kind, where one program is not in the menu
/// and another one has a name that has to be quoted.
async fn changed_vodka() -> Env {
    let env = Env::new().await;
    release_vodka(&env, "0.6.1", 1);
    env.ok(&["install", "owner/vodka@v0.6.1", "--platform", "windows"])
        .await;
    release_vodka(&env, "0.7.0", 2);
    env.ok(&["update"]).await;
    // What is hinted at is not to update it.
    release_vodka(&env, "0.8.0", 3);

    env.ok(&["entry", "add", "vodka", "vodka.exe", "--as", "other"])
        .await;
    env.ok(&["entry", "edit", "vodka", "--title", "It's"]).await;
    let chosen = ["--wine", "wine", "--prefix", "mine", "--env", "FOO=bar"];
    env.ok(&[&["entry", "edit", "vodka"], &chosen[..]].concat())
        .await;
    env.ok(&["files", "keep", "vodka", "saves"]).await;
    env.ok(&["files", "ignore", "vodka", "logs"]).await;
    env.ok(&["classify", "vodka", "some thing/*", "--as", "none"])
        .await;
    env.put(env.package("vodka/0.7.0/my notes.txt"), "mine");
    env.put(
        env.path("icon.svg"),
        "<svg xmlns=\"http://www.w3.org/2000/svg\"/>",
    );
    env
}

#[tokio::test]
async fn what_is_hinted_at_works() {
    let shows: [&[&str]; 2] = [&["info", "vodka"], &["entry", "info", "vodka"]];

    for show in shows {
        let output = changed_vodka().await.ok(show).await.stdout;
        let hints = hints(&output);
        assert!(hints.len() > 7, "{output}");

        for option in [" --wine ", " --no-wine", " --prefix ", " --no-prefix"] {
            assert!(output.contains(option), "{output}");
        }

        let classes = hints.iter().filter(|(_, c)| c.contains(" classify "));
        assert_eq!(classes.count(), usize::from(show[0] == "info"), "{output}");

        for (what, command) in hints {
            let is_platform = command.contains(" --platform ");

            let path = if command.contains(" --path ") {
                "vodka-launcher.exe"
            } else if command.contains(" --icon ") {
                "icon.svg"
            } else if what == "stop ignoring files that you chose to ignore" {
                "logs"
            } else {
                "saves"
            };

            let filled = command
                .replace("<PATH>", path)
                .replace("<PATH|NAME>", path)
                .replace("<PLATFORM>", "windows")
                .replace("<hardlink|copy|symlink>", "copy")
                .replace("<link|script|wine|wine-script>", "script")
                .replace("<TEXT>", "Title")
                .replace("<wine|proton|NAME|PATH>", "proton")
                .replace("<DIR>", "games/prefix")
                .replace("<NAME=VALUE>", "BAR=baz")
                .replace("--as <NAME>", "--as renamed")
                .replace("<NAME>", "vodka");
            assert!(!filled.contains('<'), "{command}");

            let env = changed_vodka().await;
            let before = env.ok(&["list"]).await.stdout;
            let args = split(&filled);
            let args = args.iter().map(String::as_str).collect::<Vec<_>>();

            // Does not lose what has not been decided on.
            if is_platform {
                assert!(!command.contains("--force"), "{command}");
            }

            // An editor needs someone to use it.
            let output = env.answer(&args, &[]).await;
            assert!(output.ok, "{command}: {output:#?}");

            for already in ["already is like that", " is already installed"] {
                let same = output.stderr.contains(already);
                assert!(!same || is_platform, "{command}: {output:#?}");
            }

            if !command.starts_with("stuva use ") {
                assert_eq!(env.ok(&["list"]).await.stdout, before, "{command}");
            }
        }
    }
}

/// Those which are only there once something has been decided.
#[tokio::test]
async fn what_is_hinted_at_after_deciding_works() {
    let env = Env::new().await;
    release_vodka(&env, "0.6.1", 1);
    let args = ["install", "owner/vodka", "--platform", "windows"];
    env.ok(&args).await;
    env.ok(&["entry", "remove", "vodka"]).await;
    env.ok(&["install", "owner/vodka", "--stow"]).await;

    for (what, expected, gone) in [
        (
            "choose a file in it to run as a program",
            "stuva entry add vodka <PATH>",
            "entry add",
        ),
        (
            "set up what is in it, since you chose to only unpack it",
            "stuva install owner/vodka@v0.6.1 --no-stow",
            "  stowed ",
        ),
        (
            "bring back a program that you removed",
            "stuva entry edit vodka --reset",
            "  removed ",
        ),
    ] {
        let output = env.ok(&["info", "vodka"]).await.stdout;
        let hints = hints(&output);
        let found = hints.iter().find(|(other, _)| other == what);
        assert_eq!(found.unwrap().1, expected, "{output}");
        assert!(output.contains(gone), "{output}");

        let filled = expected.replace("<PATH>", "vodka-launcher.exe");
        let args = split(&filled);
        env.ok(&args.iter().map(String::as_str).collect::<Vec<_>>())
            .await;

        let output = env.ok(&["info", "vodka"]).await.stdout;
        assert!(!output.contains(gone), "{output}");
    }
}

/// Installing it again by what is shown has to be about the same package, and
/// the same file.
#[tokio::test]
async fn installs_the_same_thing_again() {
    let env = Env::new().await;
    let file = |name: &str| {
        let items = [Item::Program("tool", program(name))];
        Asset::new(
            &format!("tool-1.0-{}{name}.tar.gz", target()),
            tar_gz(&items),
        )
    };
    let assets = vec![file(""), file("-debug")];
    env.server.release("owner/tool", "v1.0", assets);

    let path = env.path("my tool-2.0.tar.gz");
    env.put(&path, tar_gz(&[Item::Program("tool", program("2.0"))]));
    let path = path.to_str().unwrap();

    let current = " --current <hardlink|copy|symlink>";

    for (args, name, expected) in [
        (
            vec!["owner/tool"],
            "tool",
            String::from("stuva install owner/tool@v1.0"),
        ),
        (
            vec!["owner/tool", "--asset", "debug", "--as", "other"],
            "other",
            format!(
                "stuva install owner/tool@v1.0 --as other@1.0 --asset tool-1.0-{}-debug.tar.gz",
                target()
            ),
        ),
        (
            vec![path, "--as", "file@3"],
            "file",
            String::from("stuva install <PATH> --as file@3"),
        ),
    ] {
        env.ok(&[&["install"], &args[..]].concat()).await;
        let output = env.ok(&["info", name]).await.stdout;
        let hints = hints(&output);
        let (_, command) = hints.iter().find(|(_, c)| c.ends_with(current)).unwrap();
        assert_eq!(*command, format!("{expected}{current}"));

        let command = command.replace(current, " --current copy");
        let command = command.replace("<PATH>", &format!("'{path}'"));
        let args = split(&command);
        env.ok(&args.iter().map(String::as_str).collect::<Vec<_>>())
            .await;
        let output = env.ok(&["info", name]).await.stdout;
        assert!(output.contains("current (copy)\n"), "{output}");
        env.ok(&["remove", name]).await;
        assert_eq!(env.ok(&["list"]).await.stdout, "");
    }
}

/// What is for another platform is another file, which takes the place of the
/// same version.
#[tokio::test]
async fn changes_the_platform() {
    let env = Env::new().await;
    let tool = tar_gz(&[Item::Program("vodka", program("1.0"))]);
    let assets = vec![
        Asset::new(&format!("vodka-1.0-{}.tar.gz", target()), tool),
        Asset::new("vodka-1.0-win64.zip", vodka_zip(1)),
    ];
    env.server.release("owner/vodka", "v1.0", assets);
    env.ok(&["install", "owner/vodka"]).await;

    let output = env.ok(&["info", "vodka"]).await.stdout;
    let mut hints = hints(&output).into_iter();
    let (_, command) = hints.find(|(_, c)| c.contains(" --platform ")).unwrap();

    let args = split(&command.replace("<PLATFORM>", "windows"));
    env.ok(&args.iter().map(String::as_str).collect::<Vec<_>>())
        .await;
    let output = env.ok(&["info", "vodka"]).await.stdout;
    assert!(output.contains("  platform  windows, as chosen\n"));
    assert!(output.contains("\n  1.0 (in use)\n"), "{output}");
}

#[tokio::test]
async fn entries() {
    let env = Env::new().await;
    release_vodka(&env, "0.6.1", 1);
    let args = ["install", "owner/vodka", "--platform", "windows"];
    env.ok(&[&args[..], &["--desktop"]].concat()).await;

    let expected = "vodka-launcher
  package   vodka 0.6.1
  runs      vodka-launcher.exe
  kind      wine
  origin    automatic
  menu      yes
  title     VODKA
  icon      /root/share/stuva/icons/vodka-launcher.png
  wine      none, since there is no Wine in your PATH nor any Proton in Steam
  prefixes
    wine      /root/share/stuva/prefixes/vodka/wine (not used yet)
    proton    /root/share/stuva/prefixes/vodka/proton (not used yet)
  files
    /root/bin/vodka-launcher uses Wine to run vodka-launcher.exe
    /root/share/applications/vodka-launcher.desktop starts vodka-launcher.exe
    /root/share/stuva/icons/vodka-launcher.png is the icon of vodka-launcher.exe

  what you can do

    run another file
      stuva entry edit vodka-launcher --path <PATH>
    call it something else
      stuva entry edit vodka-launcher --as <NAME>
    choose whether it is linked to, or run by a script or with Wine
      stuva entry edit vodka-launcher --kind <link|script|wine|wine-script>
    take it out of the menu of applications
      stuva entry edit vodka-launcher --no-desktop
    change its title in the menu
      stuva entry edit vodka-launcher --title <TEXT>
    change its description in the menu
      stuva entry edit vodka-launcher --description <TEXT>
    change its icon in the menu
      stuva entry edit vodka-launcher --icon <PATH|NAME>
    choose which Wine or Proton it is run with
      stuva entry edit vodka-launcher --wine <wine|proton|NAME|PATH>
    choose where it keeps its files, which is its Wine prefix
      stuva entry edit vodka-launcher --prefix <DIR>
    set an environment variable when running it
      stuva entry edit vodka-launcher --env <NAME=VALUE>
    remove it, but not the package
      stuva entry remove vodka-launcher
";

    for args in [
        &["vodka-launcher"][..],
        &["vodka-launcher", "--package", "vodka"],
    ] {
        let output = env.ok(&[&["entry", "info"], args].concat()).await;
        assert_eq!(output.stdout, expected);
    }

    let name = ["entry", "edit", "vodka-launcher"];
    let choices = ["--no-desktop", "--title", r"A \n b", "--as", "start"];
    env.ok(&[&name[..], &choices].concat()).await;
    let output = env.ok(&["entry", "info", "start"]).await.stdout;

    for expected in [
        "  origin    modified\n  menu      no, as chosen\n  title     A \\n b, as chosen\n",
        "    put it in the menu of applications\n      stuva entry edit start --desktop\n",
        "    undo everything that you changed about it\n      stuva entry edit start --reset\n",
    ] {
        assert!(output.contains(expected), "{output}");
    }

    env.ok(&["entry", "remove", "vodka"]).await;
    // It is still known which package it was removed from.
    let get_back = "use `stuva entry edit vodka --reset` to get it back";

    for args in [&["vodka"][..], &["vodka", "--package", "vodka"]] {
        let args = [&["entry", "info"], args].concat();
        env.fails_hinting(&args, "vodka has been removed from vodka", &[get_back])
            .await;
    }

    let args = ["entry", "info", "no", "--package", "vodka"];
    env.fails_hinting(&args, "", &["see `stuva entry list vodka`"])
        .await;
    env.fails(&args, "not an entrypoint of").await;
    env.fails_hinting(
        &["entry", "info", "no"],
        "",
        &["see `stuva entry list` for"],
    )
    .await;
    env.fails(
        &["entry", "info", "start", "--package", "no"],
        "no is not installed",
    )
    .await;
}

/// The desktop entry of an archive is not named after what it runs.
#[tokio::test]
async fn entries_with_their_own_desktop_entry() {
    let env = Env::new().await;
    let text = "[Desktop Entry]\nName=The Tool\nIcon=tool\nExec=tool %U\n\n[Desktop Action x]\nName=X\nExec=tool x\n";
    let items = [
        Item::Program("bin/tool", program("1.0")),
        Item::Program("bin/plain", program("1.0")),
        Item::File("share/applications/org.example.desktop", text.as_bytes()),
    ];
    let name = format!("tool-1.0-{}.tar.gz", target());
    let assets = vec![Asset::new(&name, tar_gz(&items))];
    env.server.release("owner/tool", "v1.0", assets);
    env.ok(&["install", "owner/tool"]).await;

    let shown = "  menu      yes\n  title     The Tool\n  icon      tool\n";
    let output = env.ok(&["entry", "info", "tool"]).await.stdout;
    assert!(output.contains(shown), "{output}");
    assert!(output.contains("org.example.desktop adapted from"));

    env.ok(&["entry", "edit", "tool", "--as", "new"]).await;
    let output = env.ok(&["entry", "info", "new"]).await.stdout;
    assert!(output.contains(shown), "{output}");

    let output = env.ok(&["entry", "info", "plain"]).await.stdout;
    assert!(output.contains("  menu      no\n  files\n"), "{output}");
    assert!(!output.contains("org.example"), "{output}");
}

#[tokio::test]
async fn entries_that_are_not_exposed() {
    let env = Env::new().await;
    env.kit("1.0", &["tools/run"]);
    env.ok(&["install", "owner/kit", "--stow"]).await;
    env.ok(&["entry", "add", "kit", "tools/run"]).await;
    env.kit("2.0", &["tools/run"]);
    env.ok(&["update"]).await;
    env.ok(&["remove", "kit@2.0"]).await;

    let output = env.ok(&["entry", "info", "run"]).await.stdout;
    assert!(
        output.contains("  exposed   no, since no version of kit is in use\n"),
        "{output}"
    );
    assert!(
        output.ends_with("\n  what you can do\n\n    use a version that is installed, since none of them is in use\n      stuva use kit@1.0\n"),
        "{output}"
    );

    // Nothing has the name for now, so something else can.
    env.release("run", "1.0");
    env.ok(&["install", "owner/run"]).await;

    env.fails_hinting(
        &["entry", "info", "run"],
        "several packages have run",
        &[
            "use --package kit for the one in kit",
            "use --package run for the one in run",
        ],
    )
    .await;

    for package in ["kit", "run"] {
        let args = ["entry", "info", "run", "--package", package];
        let output = env.ok(&args).await.stdout;
        assert!(output.contains(&format!("  package   {package}")));
    }
}

#[tokio::test]
async fn lists_tell_where_to_look() {
    let env = Env::new().await;
    let entry = "use `stuva entry info <name>`";
    let files =
        "use `stuva files edit <package>` or `stuva files keep|ignore|forget <package> <path>`";

    for (args, hint) in [(["entry", "list"], entry), (["files", "list"], files)] {
        assert!(!env.ok(&args).await.stderr.contains(hint));
    }

    env.release("tool", "1.0");
    env.ok(&["install", "owner/tool"]).await;
    assert!(!env.ok(&["files", "list"]).await.stderr.contains(files));
    env.put(env.package("tool/1.0/notes"), "mine");

    for (args, hint) in [(["entry", "list"], entry), (["files", "list"], files)] {
        let output = env.ok(&args).await;
        assert!(output.stderr.contains(hint), "{output:#?}");
        assert!(!output.stdout.contains("use `"), "{output:#?}");
    }
}
