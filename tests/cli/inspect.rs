//! What files are told to be, in what can be installed and in what is.

use crate::fixtures::{Item, program, tar_gz, target};
use crate::packages::{deb_of, linux_program};
use crate::test_memory::MemoryExt;
use crate::{Env, game_zip, icon, vodka_zip};

const SVG: &[u8] = b"<svg xmlns=\"http://www.w3.org/2000/svg\"/>";

/// The classes in the output, each on a line without what is used for layout.
#[track_caller]
fn classes(output: &str) -> Vec<String> {
    let (_, rest) = output.split_once("where * is used:\n").expect(output);
    let (section, _) = rest.split_once("\n\n").expect(output);

    section
        .lines()
        .map(|line| line.split_whitespace().collect::<Vec<_>>().join(" "))
        .collect()
}

/// A graphical program with files of every class, some of which are left out.
fn editor() -> Vec<u8> {
    let (_, png) = icon(1);

    tar_gz(&[
        Item::Program("ed", program("1")),
        Item::Program("chrome-sandbox", program("2")),
        Item::Program("lib/worker", program("3")),
        Item::Script("install.sh", b"#!/bin/sh\n"),
        Item::Script("vendor/run.sh", b"#!/bin/sh\n"),
        Item::File("ed.png", &png),
        Item::File("share/pixmaps/ed.svg", b"<svg/>"),
        Item::File("share/icons/hicolor/32x32/apps/ed.png", &png),
        Item::File("share/icons/hicolor/32x32/actions/open.png", &png),
        Item::File(
            "share/applications/ed.desktop",
            b"[Desktop Entry]\nExec=ed\n",
        ),
        Item::File("extra/other.desktop", b"[Desktop Entry]\nExec=other\n"),
        Item::File("doc/ed.1", b".TH ED 1\n"),
        Item::File("completions/ed.bash", b"complete"),
        Item::File("completions/other.fish", b"complete"),
        Item::File("README.md", b"readme"),
    ])
}

const EDITOR: &[&str] = &[
    "* entry 100 ed for ed, found by stuva",
    "entry 50 lib/worker, a program which is not picked on its own",
    "entry 20 install.sh, looks like it installs, updates or reports crashes",
    "entry 10 chrome-sandbox, only used internally",
    "entry 10 vendor/run.sh, belongs to something else",
    "* icon 430032 share/icons/hicolor/32x32/apps/ed.png for ed, named after the program, and where icons belong",
    "icon 400032 ed.png for ed, named after the program",
    "* desktop 100 share/applications/ed.desktop, found by stuva",
    "desktop 50 extra/other.desktop, not where it is looked for",
    "* theme 100 share/icons/hicolor/32x32/actions/open.png, found by stuva",
    "* theme 100 share/icons/hicolor/32x32/apps/ed.png, found by stuva",
    "* man 100 doc/ed.1, found by stuva",
    "* completion 100 completions/ed.bash, found by stuva",
    "completion 50 completions/other.fish, completes other, which is not exposed",
];

impl Env {
    async fn classes(&self, args: &[&str]) -> Vec<String> {
        let output = self.ok(&[&["inspect"], args].concat()).await;
        classes(&output.stdout)
    }

    /// Put an archive with the editor in it somewhere.
    fn put_editor(&self, version: &str) -> String {
        let path = self.path(&format!("ed-{version}-{}.tar.gz", target()));
        self.put(&path, editor());
        path.to_str().unwrap().to_owned()
    }
}

#[tokio::test]
async fn archive_and_install() {
    let env = Env::new().await;
    let path = env.put_editor("1.0");
    assert_eq!(env.classes(&[&path]).await, EDITOR);

    env.ok(&["install", &path]).await;
    assert_eq!(env.classes(&["ed"]).await, EDITOR);

    let output = env.ok(&["inspect", "ed"]).await.stdout;
    assert!(output.starts_with("ed 1.0, which is installed\n\nexposes:\n"));
    assert!(output.contains("  README.md (6 B)\n"), "{output}");

    // What is shown is what there is in the menu.
    let icon = env.path("share/stuva/icons/ed.png");
    let expected = env.unpacked("ed/current/share/icons/hicolor/32x32/apps/ed.png");
    assert_eq!(env.read(icon), env.read(expected));
    env.ok(&["verify"]).await;
}

/// The one in use goes before one that is newer, and nothing changes.
#[tokio::test]
async fn versions() {
    let env = Env::new().await;

    for version in ["1.0", "2.0"] {
        env.ok(&["install", &env.put_editor(version)]).await;
    }

    env.ok(&["use", "ed@1.0"]).await;
    let before = env.fs.list(env.path("share"));

    for (spec, expected) in [
        ("ed", "ed 1.0, which is installed\n\nexposes:"),
        (
            "ed@2.0",
            "ed 2.0, which is installed but not in use\n\nwould expose:",
        ),
    ] {
        let output = env.ok(&["inspect", spec]).await;
        assert!(output.stdout.starts_with(expected), "{output:#?}");
        assert_eq!(classes(&output.stdout), EDITOR);
    }

    assert_eq!(env.fs.list(env.path("share")), before);
    env.fails(&["inspect", "ed@3.0"], "ed 3.0 is not installed, but")
        .await;
    env.fails(&["inspect", "other"], "other is not installed")
        .await;
    env.fails_hinting(
        &["inspect", "ed", "--as", "x"],
        "",
        &["leave out the options"],
    )
    .await;
}

/// A file goes before what is installed by the same name.
#[tokio::test]
async fn file_by_the_name_of_a_package() {
    let env = Env::new().await;
    env.ok(&["install", &env.put_editor("1.0")]).await;
    env.put(env.path("ed"), editor());

    let output = env.ok(&["inspect", "ed"]).await;
    assert!(!output.stdout.contains("which is installed"), "{output:#?}");
    assert!(output.stderr.contains("use ed@1.0 for"), "{output:#?}");
}

#[tokio::test]
async fn chosen_by_the_user() {
    let env = Env::new().await;
    env.ok(&["install", &env.put_editor("1.0")]).await;
    env.put(env.path("mine.svg"), SVG);
    env.ok(&["entry", "add", "ed", "lib/worker", "--as", "work"])
        .await;
    env.ok(&["entry", "edit", "ed", "--icon", "mine.svg"]).await;

    let classes = env.classes(&["ed"]).await;
    let chosen = "* entry 200 lib/worker for work, chosen by you";
    assert_eq!(classes[..2], [chosen, EDITOR[0]]);
    // Not a file in the package.
    let icon = |line: &&String| line.starts_with("* icon");
    assert_eq!(classes.iter().find(icon), None, "{classes:#?}");

    env.ok(&["entry", "remove", "ed"]).await;
    let classes = env.classes(&["ed"]).await;
    assert!(
        classes.contains(&EDITOR[0].replace("* ", "")),
        "{classes:#?}"
    );
}

#[tokio::test]
async fn deb() {
    let env = Env::new().await;
    let (_, png) = icon(1);
    let entry = |icon: &str| format!("[Desktop Entry]\nExec=/opt/app/app\n{icon}");
    let (own, none) = (entry("Icon=app\n"), entry(""));

    for (entry, is_own) in [(own, true), (none, false)] {
        let path = env.path("app.deb");
        env.put(
            &path,
            deb_of(&[
                Item::Program("opt/app/app", linux_program("1")),
                Item::Program("opt/app/helper", linux_program("2")),
                Item::Link("usr/bin/app", "/opt/app/app"),
                Item::File("usr/share/applications/app.desktop", entry.as_bytes()),
                Item::File("usr/share/pixmaps/app.png", &png),
                Item::File("usr/share/man/man1/app.1", b".TH APP 1\n"),
            ]),
        );

        let path = path.to_str().unwrap();
        // As what it is installed as, which is something else than what it says
        // it is.
        let platform = ["--platform", "x86_64-linux", "--as", "app"];
        let icon = "icon 410032 usr/share/pixmaps/app.png for app, named after the program, and where icons belong";

        // Nothing that is found is better than the one that it names.
        let icons = if is_own {
            let own = "* icon 1000000 usr/share/applications/app.desktop for app, named by the desktop entry";
            vec![own.to_owned(), icon.to_owned()]
        } else {
            vec![format!("* {icon}")]
        };

        let mut expected = vec![
            "* entry 100 usr/bin/app for app, found by stuva",
            "entry 50 opt/app/helper, a program which is not picked on its own",
        ];
        expected.extend(icons.iter().map(String::as_str));
        expected.extend([
            "* desktop 100 usr/share/applications/app.desktop, found by stuva",
            "* man 100 usr/share/man/man1/app.1, found by stuva",
        ]);

        assert_eq!(
            env.classes(&[&[path], &platform[..]].concat()).await,
            expected
        );
        let install = ["install", path, "--force"];
        env.ok(&[&install[..], &platform].concat()).await;
        assert_eq!(env.classes(&["app"]).await, expected);
    }
}

#[tokio::test]
async fn bundled_icon() {
    let env = Env::new().await;
    let path = env.path("vodka-0.6.1.zip");
    env.put(&path, vodka_zip(1));
    let options = ["--platform", "windows", "--desktop"];
    let source = [path.to_str().unwrap()];
    let icon = "* icon 1000000 vodka-launcher.exe#1 for vodka-launcher, bundled with the program";

    let classes = env.classes(&[&source[..], &options].concat()).await;
    assert!(classes.iter().any(|line| line == icon), "{classes:#?}");
    env.ok(&[&["install"], &source[..], &options].concat())
        .await;
    assert_eq!(env.classes(&["vodka"]).await, classes);
}

/// Those which are not used are listed as well, also for what is not run.
#[tokio::test]
async fn several_bundled_icons() {
    let env = Env::new().await;
    let path = env.path("game-1.0.zip");
    env.put(&path, game_zip());
    let source = [path.to_str().unwrap()];
    let options = ["--platform", "windows", "--desktop"];

    let expected = [
        "* icon 1000000 game.exe#MAIN for game, bundled with the program",
        "icon 50 extra/tool.dat.exe#1, 32x32, for --icon to pick",
        "icon 50 game.exe#2, 32x32, for --icon to pick",
        "icon 50 game.exe#40, 32x32, for --icon to pick",
    ];

    let icons = |classes: Vec<String>| {
        let icons = classes.into_iter().filter(|line| line.contains("icon "));
        icons.collect::<Vec<_>>()
    };

    let found = env.classes(&[&source[..], &options].concat()).await;
    assert_eq!(icons(found), expected);
    env.ok(&[
        &["install"],
        &source[..],
        &options,
        &["--entry", "game.exe"],
    ]
    .concat())
        .await;
    assert_eq!(icons(env.classes(&["game"]).await), expected);

    let output = env.ok(&["classify", "game", "game.exe"]).await;
    let shown = classes(&output.stdout);
    assert_eq!(icons(shown).len(), 3, "{output:#?}");
}

/// Without a strategy, what there is can still be told.
#[tokio::test]
async fn nothing_that_fits() {
    let env = Env::new().await;
    let path = env.path("tool-1.0.tar.gz");
    let items = [
        Item::Script("a/one.sh", b"#!/bin/sh\n"),
        Item::File("a/tool.svg", SVG),
        Item::File("b", b"b"),
    ];
    env.put(&path, tar_gz(&items));

    assert_eq!(
        env.classes(&[path.to_str().unwrap()]).await,
        [
            "entry 40 a/one.sh, a script which is not picked on its own",
            "icon 202048 a/tool.svg, named after the package",
        ]
    );
}

/// Long lists are cut off.
#[tokio::test]
async fn many() {
    let env = Env::new().await;
    let names = (10..30).map(|i| format!("bin/p{i}")).collect::<Vec<_>>();
    let items = names.iter().map(|name| Item::Program(name, program(name)));
    let path = env.path(&format!("many-1.0-{}.tar.gz", target()));
    env.put(&path, tar_gz(&items.collect::<Vec<_>>()));

    let classes = env.classes(&[path.to_str().unwrap()]).await;
    assert_eq!(classes.len(), 13);
    assert_eq!(classes.last().unwrap(), "entry … and 8 more");
}
