//! Telling what files are, and what depends on it.

use crate::test_memory::MemoryExt;

use crate::editing::ENTRY;
use crate::fixtures::{Item, program, tar_gz, target};
use crate::info::{hints, split};
use crate::server::Asset;
use crate::{Env, Output, icon, pairs, release_vodka};

const SVG: &[u8] = b"<svg xmlns=\"http://www.w3.org/2000/svg\"/>";
const OWN: &str = "share/applications/ed.desktop";
const THEMED: &str = "share/icons/hicolor/32x32/apps/ed.png";

impl Env {
    /// Release an editor which is in the menu, with more in it than what is
    /// exposed.
    fn suite(&self, version: &str, files: &[(&str, &[u8])]) {
        let (_, png) = icon(1);

        let mut items = vec![
            Item::Program("bin/ed", program(version)),
            Item::Program("lib/worker", program("worker")),
            Item::File(OWN, b"[Desktop Entry]\nName=Ed\nExec=ed\n"),
            Item::File(THEMED, &png),
            Item::File("share/man/man1/ed.1", b".TH ED 1\n"),
            Item::File("README.md", b"readme"),
        ];

        items.extend(files.iter().map(|(path, data)| Item::File(path, data)));

        let name = format!("ed-{version}-{}.tar.gz", target());
        let asset = Asset::new(&name, tar_gz(&items));
        self.server
            .release("owner/ed", &format!("v{version}"), vec![asset]);
    }

    /// Classify something, and return what was told.
    async fn classify(&self, args: &[&str]) -> Output {
        let output = self.ok(&[&["classify", "ed"], args].concat()).await;
        self.verifies().await;
        self.agrees().await;
        output
    }

    /// What is used as the icon in the menu, as the file that it leads to.
    fn menu_icon(&self) -> String {
        let text = self.text(OWN);
        let icon = text.lines().find_map(|line| line.strip_prefix("Icon="));
        let icon = icon.unwrap();

        match self.leads_to(icon) {
            Some(target) => {
                let current = self.path("share/stuva/packages/ed/current");
                let target = target.strip_prefix(current).unwrap();
                target.to_str().unwrap().to_owned()
            }
            None => icon.to_owned(),
        }
    }

    /// Make sure that the icon which is told to be used is the one that is.
    async fn agrees(&self) {
        let output = self.ok(&["inspect", "ed"]).await.stdout;

        let used = output
            .lines()
            .filter_map(|line| line.strip_prefix("  * icon"))
            .filter_map(|line| line.split_whitespace().nth(1))
            .map(|path| path.trim_end_matches(','))
            .collect::<Vec<_>>();

        if self.exists(self.path(OWN)) && self.menu_icon().contains("share/icons") {
            assert_eq!(used, [self.menu_icon()], "{output}");
        }
    }

    /// The line for a file in what `stuva inspect` shows.
    async fn line(&self, kind: &str, path: &str) -> Option<String> {
        let output = self.ok(&["inspect", "ed"]).await.stdout;

        output
            .lines()
            .map(|line| line.split_whitespace().collect::<Vec<_>>().join(" "))
            .find(|line| line.trim_start_matches("* ").starts_with(kind) && line.contains(path))
    }
}

async fn installed() -> Env {
    let env = Env::new().await;
    env.suite("1.0", &[("art/new.svg", SVG)]);
    env.ok(&["install", "owner/ed"]).await;
    env
}

#[tokio::test]
async fn icons() {
    let env = installed().await;
    assert_eq!(env.menu_icon(), THEMED);

    let output = env.classify(&["art/new.svg", "--as", "icon"]).await;
    assert!(
        output.told(
            "Classified art/new.svg in ed 1.0 as icon\n  class of art/new.svg: default -> icon\n"
        ),
        "{output:#?}"
    );
    assert!(output.says("changed desktop entry"), "{output:#?}");
    assert_eq!(env.menu_icon(), "art/new.svg");
    let expected = "* icon 2000000 art/new.svg for ed, classified by you";
    assert_eq!(env.line("icon", "art/new.svg").await.unwrap(), expected);

    let output = env.classify(&["art/new.svg", "--as", "icon"]).await;
    assert!(output.says("already is like that"), "{output:#?}");

    // Compared to the others by what those are shown to have.
    let shown = env.line("icon", THEMED).await.unwrap();
    let priority = shown.split(' ').nth(1).unwrap().parse::<u32>().unwrap();

    for (priority, expected) in [
        (priority - 1, THEMED),
        (priority, "art/new.svg"),
        (priority + 1, "art/new.svg"),
    ] {
        let priority = priority.to_string();
        let args = ["art/new.svg", "--as", "icon", "--priority", &priority];
        env.classify(&args).await;
        assert_eq!(env.menu_icon(), expected, "{priority}");
    }

    // The next one is used, and it still is in the theme.
    env.classify(&["art/new.svg", "--reset"]).await;
    assert_eq!(env.menu_icon(), THEMED);
    env.classify(&[THEMED, "--as", "icon"]).await;
    assert!(env.exists(env.path(THEMED)));

    let output = env.classify(&[THEMED, "--as", "none"]).await;
    assert!(output.says("icon -> none"), "{output:#?}");
    assert!(!env.exists(env.path(THEMED)));
    assert!(env.menu_icon().ends_with("stuva/icons/ed.svg"));

    let entry = ["entry", "edit", "ed", "ed", "--icon", "mine.svg"];
    env.put(env.path("mine.svg"), SVG);
    env.ok(&entry).await;
    let output = env.classify(&["art/new.svg", "--as", "icon"]).await;
    assert!(
        output.says("nothing that is exposed is different"),
        "{output:#?}"
    );
    assert_eq!(env.menu_icon(), "stuva-ed");
}

/// A desktop entry which names an icon keeps that, unless there is one that the
/// user has put before it.
#[tokio::test]
async fn icon_of_a_desktop_entry() {
    let env = Env::new().await;
    env.suite(
        "1.0",
        &[
            (OWN, b"[Desktop Entry]\nName=Ed\nExec=ed\nIcon=ed\n"),
            ("art/new.svg", SVG),
        ],
    );
    env.ok(&["install", "owner/ed"]).await;
    assert_eq!(env.menu_icon(), "ed");

    let own = format!("* icon 1000000 {OWN} for ed, named by the desktop entry");
    assert_eq!(env.line("icon", OWN).await.unwrap(), own);

    for (priority, expected) in [
        (&["--priority", "999999"][..], "ed"),
        (&["--priority", "1000000"], "art/new.svg"),
        (&[], "art/new.svg"),
    ] {
        let args = [&["art/new.svg", "--as", "icon"], priority].concat();
        env.classify(&args).await;
        assert_eq!(env.menu_icon(), expected, "{priority:?}");
        let is_own = env.line("icon", OWN).await == Some(own.clone());
        assert_eq!(is_own, expected == "ed");
    }
}

#[tokio::test]
async fn bundled_icon() {
    let env = Env::new().await;
    release_vodka(&env, "0.6.1", 1);
    let args = ["install", "owner/vodka", "--platform", "windows"];
    env.ok(&[&args[..], &["--desktop"]].concat()).await;
    env.ok(&["classify", "vodka", "vodka-launcher.exe", "--as", "none"])
        .await;

    // What was generated for it is gone with it.
    assert_eq!(env.commands(), ["vodka"]);
    assert!(env.fs.list(env.path("share/applications")).is_empty());
    assert!(env.fs.list(env.path("share/stuva/icons")).is_empty());
    env.verifies().await;

    env.ok(&["classify", "vodka", "vodka-launcher.exe", "--as", "entry"])
        .await;
    assert_eq!(env.commands(), ["vodka", "vodka-launcher"]);
    assert!(env.exists(env.path("share/applications/vodka-launcher.desktop")));
    assert!(env.exists(env.path("share/stuva/icons/vodka-launcher.png")));
    env.verifies().await;
}

#[tokio::test]
async fn programs() {
    let env = installed().await;
    env.classify(&["lib/worker", "--as", "entry"]).await;
    assert_eq!(env.commands(), ["ed", "worker"]);
    let expected = "* entry 2000000 lib/worker for worker, classified by you";
    assert_eq!(env.line("entry", "lib/worker").await.unwrap(), expected);

    // It can be changed like any other that is automatic.
    let edit = ["entry", "edit", "ed", "worker", "--as", "w"];
    env.ok(&edit).await;
    assert_eq!(env.commands(), ["ed", "w"]);

    // This is not the way to lose what was changed about it.
    for args in [&["--as", "none"][..], &["--reset"]] {
        let args = [&["classify", "ed", "lib/worker"], args].concat();
        let expected = "w would be lost with that, since there is no automatic worker";
        env.fails(&args, expected).await;
    }

    env.ok(&["entry", "remove", "ed", "w"]).await;
    let output = env.classify(&["lib/worker", "--reset"]).await;
    assert!(
        output.says("nothing that is exposed is different"),
        "{output:#?}"
    );
    let output = env.classify(&["lib/worker", "--as", "entry"]).await;
    let hint = "use `stuva entry edit ed worker --reset` to get it back";
    assert!(output.hints().contains(&hint), "{output:#?}");
    env.ok(&["entry", "edit", "ed", "worker", "--reset"]).await;
    assert_eq!(env.commands(), ["ed", "worker"]);

    // What depends on a program goes with it, other than what the user named.
    env.ok(&["entry", "add", "ed", "bin/ed", "--as", "mine"])
        .await;
    let output = env.classify(&["bin/ed", "--as", "none"]).await;
    assert!(output.says("mine still runs bin/ed"), "{output:#?}");
    assert_eq!(env.commands(), ["mine", "worker"]);
    assert!(!env.exists(env.path(OWN)));
    env.classify(&["bin/ed", "--reset"]).await;
    assert!(env.exists(env.path(OWN)));
}

/// There can only be one by each name, which is the one with the highest
/// priority whatever order they are told in.
#[tokio::test]
async fn several_by_the_same_name() {
    let env = Env::new().await;
    let script = |path| Item::Script(path, b"#!/bin/sh\n");
    let items = [
        Item::Program("bin/ed", program("1")),
        script("a/ed"),
        script("b/ed"),
    ];
    let name = format!("ed-1.0-{}.tar.gz", target());
    let asset = Asset::new(&name, tar_gz(&items));
    env.server.release("owner/ed", "v1.0", vec![asset]);
    env.ok(&["install", "owner/ed"]).await;

    let runs = |path: &str| match path {
        "bin/ed" => env.bin() == pairs(&[("ed", "ed/1.0/bin/ed")]),
        path => env.text("bin/ed").contains(&format!("/ed/1.0/{path}'")),
    };

    for (args, expected) in [
        (&["a/ed", "--as", "entry", "--priority", "99"][..], "bin/ed"),
        (&["a/ed", "--as", "entry", "--priority", "100"], "a/ed"),
        (&["b/ed", "--as", "entry", "--priority", "101"], "b/ed"),
        (&["a/ed", "--as", "entry", "--priority", "101"], "a/ed"),
        (&["b/ed", "--as", "entry", "--priority", "101"], "a/ed"),
        (&["bin/ed", "--as", "entry", "--priority", "102"], "bin/ed"),
        (&["b/ed", "--as", "entry"], "b/ed"),
        (&["a/ed", "--as", "entry"], "a/ed"),
        (&["a/ed", "--as", "none"], "b/ed"),
        (&["b/ed", "--reset"], "bin/ed"),
    ] {
        if args.contains(&"b/ed") && expected == "a/ed" {
            // It already is like that.
            env.ok(&[&["classify", "ed"], args].concat()).await;
        } else {
            env.classify(args).await;
        }

        assert!(runs(expected), "{args:?}: {:?}", env.bin());
    }
}

#[tokio::test]
async fn everything_else() {
    let env = Env::new().await;
    env.suite(
        "1.0",
        &[
            ("doc/other.5", b"text"),
            ("extra/ed.fish", b"complete"),
            ("extra/_ed", b"complete"),
            (
                "extra/more.desktop",
                b"[Desktop Entry]\nName=More\nExec=ed --more\n",
            ),
            ("art/more.svg", SVG),
            ("theme/icons/breeze/apps/22/ed.svg", SVG),
        ],
    );
    env.ok(&["install", "owner/ed"]).await;

    for (path, kind, dest) in [
        ("doc/other.5", "man", "man/man5/other.5"),
        (
            "extra/ed.fish",
            "completion",
            "fish/vendor_completions.d/ed.fish",
        ),
        ("extra/_ed", "completion", "zsh/site-functions/_ed"),
        ("extra/more.desktop", "desktop", "applications/more.desktop"),
        ("art/more.svg", "theme", "icons/more.svg"),
        (
            "theme/icons/breeze/apps/22/ed.svg",
            "theme",
            "icons/breeze/apps/22/ed.svg",
        ),
    ] {
        let dest = env.path("share").join(dest);
        assert!(!env.exists(&dest), "{path}");
        env.classify(&[path, "--as", kind]).await;
        assert!(env.exists(&dest), "{path}");
        let line = env.line(kind, path).await.unwrap();
        assert_eq!(line, format!("* {kind} 2000000 {path}, classified by you"));
        env.classify(&[path, "--reset"]).await;
        assert!(!env.exists(&dest), "{path}");
    }

    let page = env.path("share/man/man1/ed.1");
    assert!(env.exists(&page));
    env.classify(&["share/man/man1/ed.1", "--as", "none"]).await;
    assert!(!env.exists(&page));
    let line = env.line("none", "ed.1").await.unwrap();
    assert_eq!(line, "none - share/man/man1/ed.1, classified by you");
}

#[tokio::test]
async fn patterns() {
    let env = Env::new().await;
    let files = [
        ("doc/a.1", &b".TH A 1\n"[..]),
        ("doc/b.1", b".TH B 1\n"),
        ("doc/c.txt", b"text"),
    ];
    env.suite("1.0", &files);
    env.ok(&["install", "owner/ed"]).await;

    let pages = || {
        let pages = env.fs.list(env.path("share/man/man1"));
        let names = pages.iter().map(|path| path.file_name().unwrap());
        names
            .map(|name| name.to_str().unwrap().to_owned())
            .collect::<Vec<_>>()
    };

    for (args, expected) in [
        (&["doc", "--as", "none"][..], &["ed.1"][..]),
        // The closest one is used, where an exact one goes first.
        (&["doc/*.1", "--as", "man"], &["a.1", "b.1", "ed.1"]),
        (&["doc/b.1", "--as", "none"], &["a.1", "ed.1"]),
        (&["doc/*.1", "--reset"], &["ed.1"]),
        (&["doc", "--reset"], &["ed.1"]),
        (&["**/*.1", "--as", "none"], &[]),
        (&["**/*.1", "--reset"], &["ed.1"]),
        // Some of it is of use, which is enough.
        (&["doc", "--as", "man"], &["a.1", "ed.1"]),
    ] {
        env.classify(args).await;
        assert_eq!(pages(), expected, "{args:?}");
    }
}

#[tokio::test]
async fn refuses_what_makes_no_sense() {
    let env = installed().await;
    env.put(env.path("share/applications/mine"), b"mine");
    let before = env.fs.list(env.path("share"));
    let args = |args: &[&'static str]| [&["classify", "ed"], args].concat();

    for (args, expected) in [
        (
            args(&["README.md", "--as", "entry"]),
            "README.md is not a program",
        ),
        (
            args(&["README.md", "--as", "icon"]),
            "README.md is not called .png, .svg or .ico",
        ),
        (
            args(&["README.md", "--as", "desktop"]),
            "README.md is not a desktop entry",
        ),
        (args(&["README.md", "--as", "theme"]), "is not called .png"),
        (args(&["README.md", "--as", "man"]), "ends with a section"),
        (
            args(&["README.md", "--as", "completion"]),
            "does not tell which shell",
        ),
        (args(&["README.md", "--reset"]), "has not been classified"),
        (args(&["../x", "--as", "none"]), "has to be a path inside"),
        (args(&["x"]), "there is nothing at x in ed 1.0"),
        (
            args(&["README.md", "--as", "none", "--priority", "1"]),
            "--priority makes no difference",
        ),
        (
            vec!["classify", "ed@1.0", "README.md", "--as", "none"],
            "this is about every version",
        ),
        (vec!["classify", "other", "x"], "other is not installed"),
    ] {
        env.fails(&args, expected).await;
    }

    assert_eq!(env.fs.list(env.path("share")), before);
    assert!(!env.ok(&["info", "ed"]).await.stdout.contains("  classes"));
}

#[tokio::test]
async fn damaged_icons_are_refused() {
    let env = Env::new().await;
    env.suite("1.0", &[("a.svg", b"<xml/>"), ("b.png", b"text")]);
    env.ok(&["install", "owner/ed"]).await;

    for path in ["a.svg", "b.png"] {
        let args = ["classify", "ed", path, "--as", "icon"];
        env.fails(&args, "can't be used as an icon").await;
    }
}

/// It belongs to the package, so it applies to every version that has what it is
/// about.
#[tokio::test]
async fn follows_the_version_in_use() {
    let env = installed().await;
    env.classify(&["art/new.svg", "--as", "icon"]).await;
    env.classify(&["lib/worker", "--as", "entry"]).await;
    env.classify(&["share/man/man1/ed.1", "--as", "none"]).await;

    env.suite("2.0", &[("art/new.svg", SVG)]);
    let output = env.ok(&["inspect", "owner/ed"]).await.stdout;
    assert!(
        output.contains("art/new.svg for ed, classified by you"),
        "{output}"
    );
    let text = env.ok(&["update"]).await.stderr;
    assert!(!text.contains("makes no difference"), "{text}");
    assert_eq!(env.commands(), ["ed", "worker"]);
    assert_eq!(env.menu_icon(), "art/new.svg");
    assert!(!env.exists(env.path("share/man/man1/ed.1")));
    env.verifies().await;

    // Without it, what would be used otherwise is.
    env.suite("3.0", &[]);
    let text = env.ok(&["update"]).await.stderr;
    let expected =
        "ed: art/new.svg as icon makes no difference to 3.0, since there is nothing at art/new.svg";
    assert!(text.contains(expected), "{text}");
    assert_eq!(env.menu_icon(), THEMED);
    env.verifies().await;
    env.agrees().await;
    let output = env.ok(&["inspect", "ed"]).await.stdout;
    let expected =
        "without a use for it:\n  art/new.svg as icon: there is nothing at art/new.svg\n";
    assert!(output.contains(expected), "{output}");

    let text = env.ok(&["use", "ed@2.0"]).await.stderr;
    assert!(!text.contains("makes no difference"), "{text}");
    assert_eq!(env.menu_icon(), "art/new.svg");
    let text = env.ok(&["use", "ed@3.0"]).await.stderr;
    assert!(text.contains("makes no difference to 3.0"), "{text}");
    assert_eq!(env.commands(), ["ed", "worker"]);

    // What is only in another version can be told as well.
    let output = env.classify(&["art/old.svg", "--as", "icon"]).await;
    let warnings = output.warnings();
    let expected = "it makes no difference to ed 3.0";
    assert!(
        warnings.iter().any(|w| w.starts_with(expected)),
        "{output:#?}"
    );
    env.classify(&["art/old.svg", "--reset"]).await;

    for args in [
        &["install", "owner/ed", "--force"][..],
        &["install", "owner/ed", "--stow"],
        &["install", "owner/ed", "--no-stow"],
    ] {
        env.ok(args).await;
        env.verifies().await;
    }

    assert_eq!(env.commands(), ["ed", "worker"]);

    // All of it is gone along with the package.
    env.ok(&["remove", "ed"]).await;
    env.ok(&["install", "owner/ed"]).await;
    assert_eq!(env.commands(), ["ed"]);
}

#[tokio::test]
async fn shows_what_was_chosen() {
    let env = installed().await;
    let output = env.ok(&["classify", "ed", "art/new.svg"]).await.stdout;
    let change =
        "stuva classify ed art/new.svg --as <entry|icon|desktop|theme|man|completion|none>";
    assert_eq!(
        output,
        format!(
            "art/new.svg in ed 1.0\n\nit is not used as anything\n\n  what you can do\n\n    choose what it is used as\n      {change}\n"
        )
    );

    env.classify(&["art/*", "--as", "icon", "--priority", "7"])
        .await;
    let output = env.ok(&["classify", "ed", "art/new.svg"]).await.stdout;
    let expected = "art/new.svg in ed 1.0
  art/* as icon with priority 7, as chosen

classes with their priorities, where * is used:
    icon             7  art/new.svg for ed, classified by you
";
    assert!(output.starts_with(expected), "{output}");
    assert!(!output.contains("--reset"), "{output}");

    let reset = "stuva classify ed 'art/*' --reset\n";
    let output = env.ok(&["classify", "ed", "art/*"]).await.stdout;
    assert!(output.ends_with(reset), "{output}");

    for show in ["info", "inspect"] {
        let output = env.ok(&[show, "ed"]).await.stdout;
        assert!(output.contains(reset), "{output}");
    }

    let output = env.ok(&["info", "ed"]).await.stdout;
    let expected = "  classes   art/* as icon with priority 7\n";
    assert!(output.contains(expected), "{output}");

    env.suite("2.0", &[]);
    env.ok(&["update"]).await;
    let output = env.ok(&["classify", "ed@1.0", "art/new.svg"]).await;
    assert!(output.stdout.contains("in ed 1.0\n"), "{output:#?}");
    let output = env.ok(&["classify", "ed", "art/*"]).await.stdout;
    let expected = "  which makes no difference, since there is nothing at art/*\n";
    assert!(output.contains(expected), "{output}");
}

#[tokio::test]
async fn what_is_hinted_at_works() {
    for show in [
        &["inspect", "ed"][..],
        &["info", "ed"],
        &["classify", "ed", "art/new.svg"],
    ] {
        let mut tried = 0;

        for at in 0.. {
            let env = installed().await;
            env.classify(&["art/new.svg", "--as", "icon"]).await;
            let output = env.ok(show).await.stdout;
            let hints = hints(&output).into_iter();
            let hint = hints.filter(|(_, c)| c.contains(" classify ")).nth(at);

            let Some((_, command)) = hint else {
                break;
            };

            let filled = command
                .replace("<PATH>", "art/new.svg")
                .replace("<entry|icon|desktop|theme|man|completion|none>", "theme");
            assert!(!filled.contains('<'), "{command}");
            let args = split(&filled);
            let args = args.iter().map(String::as_str).collect::<Vec<_>>();
            env.ok(&args).await;
            assert_eq!(env.menu_icon(), THEMED, "{command}");
            tried += 1;
        }

        assert_eq!(tried, if show[0] == "info" { 1 } else { 2 });
    }
}

/// Fail every change that is made one at a time, after which it has to be like
/// it was before.
#[tokio::test]
async fn failing_is_undone() {
    let mut failures = 0;

    for after in 0..60 {
        let env = installed().await;
        let state = || {
            ["bin", "share/applications", "share/stuva/icons"]
                .iter()
                .flat_map(|dir| env.fs.list(env.path(dir)))
                .map(|path| (env.fs.read_link(&path).ok(), env.read(&path), path))
                .collect::<Vec<_>>()
        };
        let before = state();

        let _ = env.fs.fail(after, 1);
        let output = env
            .run(&["classify", "ed", "art/new.svg", "--as", "icon"])
            .await;
        let _ = env.fs.fail(0, 0);
        env.verifies().await;

        if !output.ok {
            failures += 1;
            assert_eq!(state(), before, "{after}: {output:#?}");
            let info = env.ok(&["info", "ed"]).await.stdout;
            assert!(!info.contains("classes"), "{info}");
        }
    }

    assert!(failures > 4, "{failures}");
}

/// Everything that is exposed, and what is in it.
fn exposed(env: &Env) -> Vec<(String, Vec<u8>)> {
    let dirs = ["bin", "share/applications", "share/icons", "share/man"];

    dirs.iter()
        .chain(&["share/stuva/icons"])
        .flat_map(|dir| env.fs.list(env.path(dir)))
        .map(|path| {
            let target = env.fs.read_link(&path).ok();
            let data = match target {
                Some(target) => target.to_str().unwrap().as_bytes().to_vec(),
                None => env.read(&path),
            };
            (path.to_str().unwrap().to_owned(), data)
        })
        .collect()
}

/// Make sure that everything which is exposed is as it would be if all of it was
/// made again.
async fn is_up_to_date(env: &Env, package: &str) {
    let before = exposed(env);
    env.verifies().await;
    let source = format!("owner/{package}");
    env.ok(&["install", &source, "--force"]).await;
    let after = exposed(env);
    assert_eq!(before, after);
}

#[tokio::test]
async fn entrypoints_make_everything_again() {
    let env = installed().await;
    env.put(env.path("mine.svg"), SVG);

    for (args, expected) in [
        // The desktop entry runs it by its name, which its icon goes by too.
        (&["edit", "ed", "ed", "--as", "e"][..], "Exec=/root/bin/e\n"),
        (&["edit", "ed", "e", "--title", "E"], "Name=E\n"),
        (&["edit", "ed", "e", "--icon", "mine.svg"], "Icon=stuva-e\n"),
        (
            &["edit", "ed", "e", "--reset", "--path", "lib/worker"],
            "Exec=/root/bin/ed\n",
        ),
        (&["edit", "ed", "ed", "--reset"], "Exec=/root/bin/ed\n"),
        (&["add", "ed", "lib/worker"], "Exec=/root/bin/ed\n"),
        (&["remove", "ed", "worker"], "Exec=/root/bin/ed\n"),
    ] {
        env.ok(&[&["entry"], args].concat()).await;
        let text = env.text(OWN);
        assert!(text.contains(expected), "{args:?}: {text}");
        is_up_to_date(&env, "ed").await;
    }

    env.ok(&["entry", "remove", "ed", "ed"]).await;
    assert!(!env.exists(env.path(OWN)));
    assert!(env.fs.list(env.path("share/stuva/icons")).is_empty());
    is_up_to_date(&env, "ed").await;
}

#[tokio::test]
async fn stowing_makes_everything_again() {
    let env = installed().await;
    env.classify(&["art/new.svg", "--as", "icon"]).await;
    env.ok(&["entry", "add", "ed", "bin/ed", "--as", "mine"])
        .await;
    env.ok(&["entry", "edit", "ed", "mine", "--desktop"]).await;
    let before = exposed(&env);

    // The icon is for whatever is in the menu.
    env.ok(&["install", "owner/ed", "--stow"]).await;
    assert_eq!(env.commands(), ["mine"]);
    is_up_to_date(&env, "ed").await;

    env.ok(&["install", "owner/ed", "--no-stow"]).await;
    assert_eq!(exposed(&env), before);
    is_up_to_date(&env, "ed").await;
}

/// What is generated is made from files that can be kept, which then are not the
/// ones that it was made from.
#[tokio::test]
async fn keeping_files_makes_everything_again() {
    let env = Env::new().await;
    let files = ["bin/tool", ENTRY];
    env.tool("1.0", &files);
    env.ok(&["install", "owner/tool"]).await;

    let entry = env.package(&format!("tool/1.0/{ENTRY}"));
    let changed = String::from_utf8(env.read(&entry)).unwrap();
    let changed = changed.replace("Name=Tool\n", "Name=Mine\n");
    env.put(&entry, &changed);
    assert!(env.text(ENTRY).contains("Name=Tool\n"));

    // Where it is.
    let output = env.ok(&["files", "keep", "tool", ENTRY]).await;
    assert!(output.stderr.contains("undecided -> kept"), "{output:#?}");
    assert!(output.stderr.contains("    + Name=Mine\n"), "{output:#?}");
    assert!(env.text(ENTRY).contains("Name=Mine\n"));
    env.verifies().await;

    let output = env.ok(&["files", "keep", "tool", "other"]).await;
    assert!(!output.stderr.contains("changed desktop"), "{output:#?}");

    // Moved along from another version.
    env.ok(&["files", "forget", "tool", ENTRY]).await;
    env.tool("2.0", &files);
    env.ok(&["update"]).await;
    assert!(env.text(ENTRY).contains("Name=Tool\n"));
    let output = env.ok(&["files", "keep", "tool", ENTRY]).await;
    assert!(output.stderr.contains("    + Name=Mine\n"), "{output:#?}");
    assert!(env.text(ENTRY).contains("Name=Mine\n"));
    env.verifies().await;

    // This only matters once something is removed or switched to.
    env.ok(&["files", "ignore", "tool", ENTRY]).await;
    assert!(env.text(ENTRY).contains("Name=Mine\n"));
    env.verifies().await;
}

/// Scripts have the path of what was chosen, and not what it is called, so there
/// is nothing in them that can go out of date.
#[tokio::test]
async fn nothing_depends_on_what_wine_is_called() {
    let env = crate::wine::gamer().await;
    release_vodka(&env, "0.6.1", 1);
    let args = ["install", "owner/vodka", "--platform", "windows"];
    env.ok(&[&args[..], &["--desktop"]].concat()).await;

    let wine = env.runnable("/opt/mine/bin/wine");
    env.ok(&["wine", "add", &wine, "--as", "mine"]).await;
    env.ok(&["entry", "edit", "vodka", "vodka", "--wine", "mine"])
        .await;
    assert!(
        env.text("bin/vodka")
            .contains("chosen='/opt/mine/bin/wine'")
    );
    let before = exposed(&env);

    for args in [
        &["wine", "remove", "mine"][..],
        &["wine", "add", &wine, "--as", "other"],
    ] {
        env.ok(args).await;
        assert_eq!(exposed(&env), before, "{args:?}");
        is_up_to_date(&env, "vodka").await;
    }
}
