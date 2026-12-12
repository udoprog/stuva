use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use super::{BUNDLED, Recipe, Recipes, Subject};
use crate::fs::MemoryFs;
use crate::github::Release;
use crate::github::tests::release;
use crate::platform::Platform;
use crate::strategy::tests::{HOST, Item, tree};
use crate::strategy::{self, Context, Outcome};

use Item::*;

/// A program for Windows which comes with its own scripts for Linux.
const SCRIPTS: &str = r#"
description = "Program for Windows with its own scripts for Linux"
notes = """
Run {name}-setup once before the first start.

It asks for a directory.
"""

[release]
detect = ["*-linux-FULL.zip", "*-linux-UPDATE.zip"]
asset = "*-linux-FULL.zip"

[archive]
detect = ["linux/run.sh", "linux/setup.sh", "bin/*.exe"]

[programs]
"{name}" = "linux/run.sh"
"{name}-setup" = "linux/setup.sh"
"#;

const ARCHIVE: &[Item] = &[
    Script("app-1.2/linux/run.sh"),
    Script("app-1.2/linux/setup.sh"),
    Exe("app-1.2/bin/app.exe"),
];

fn both(tag: &str) -> Release {
    release(tag, &["app-linux-FULL.zip", "app-linux-UPDATE.zip"])
}

#[track_caller]
fn fit(recipe: &Recipe, release: Option<&Release>, file: &str, items: &[Item]) -> (bool, String) {
    let tree = tree(items);

    let fit = recipe.fit(&Subject {
        host: &HOST,
        release,
        file,
        tree: &tree,
    });

    assert!(!(fit.is_match() && fit.is_close()));
    (fit.is_close(), fit.reason())
}

#[test]
fn matches() {
    let recipe = Recipe::parse("scripts", SCRIPTS).unwrap();
    let file = "app-linux-FULL.zip";
    let matches = (false, String::new());

    assert_eq!(fit(&recipe, Some(&both("v1")), file, ARCHIVE), matches);
    // Only what is inside counts for what is not from a release.
    assert_eq!(fit(&recipe, None, "a.zip", ARCHIVE), matches);

    let partial = release("v1", &["app-linux-UPDATE.zip"]);
    assert_eq!(
        fit(&recipe, Some(&partial), file, ARCHIVE),
        (true, String::from("v1 has no file like *-linux-FULL.zip"))
    );

    // Patterns do not match across directories, nor the directories.
    let items = &[
        Script("linux/setup.sh"),
        Script("linux/run.sh/a"),
        Exe("bin/more/a.exe"),
    ];
    assert_eq!(
        fit(&recipe, None, "a.zip", items),
        (
            true,
            String::from("the archive has no file like linux/run.sh or bin/*.exe")
        )
    );

    let (close, _) = fit(&recipe, None, "a.zip", &[Elf("a")]);
    assert!(!close);
}

#[test]
fn matches_releases() {
    let text = r#"
        description = "a"
        [release]
        detect = ["*.sig", "*-FULL.*"]
        asset = "*-FULL.*"
    "#;

    let recipe = Recipe::parse("a", text).unwrap();
    let full = release("v1", &["a-FULL.zip", "a-FULL.zip.sig", "a.zip"]);
    assert!(recipe.in_release(&full, &HOST).unwrap().is_match());

    // Only archives can be installed.
    let files = recipe.files(&full).unwrap().assets;
    let names = files.iter().map(|a| a.name.as_str()).collect::<Vec<_>>();
    assert_eq!(names, ["a-FULL.zip"]);

    let none = release("v1", &["a-FULL.exe", "a-FULL.exe.sig"]);
    let fit_release = recipe.in_release(&none, &HOST).unwrap();
    assert_eq!(fit_release.reason(), "v1 has no archive like *-FULL.*");

    // There is nothing else to go by.
    let items = &[Elf("a")];
    assert!(
        fit(&recipe, None, "a-FULL.zip", items)
            .1
            .contains("release")
    );
    assert_eq!(fit(&recipe, Some(&full), "a-FULL.zip", items).1, "");
    assert_eq!(
        fit(&recipe, Some(&full), "a.zip", items).1,
        "a.zip is not like *-FULL.*"
    );

    let text = "description = 'a'\n[archive]\ndetect = ['a']";
    let recipe = Recipe::parse("a", text).unwrap();
    assert!(recipe.in_release(&full, &HOST).is_none());
}

#[test]
fn packages_are_only_used_without_an_archive() {
    let text = "description = 'a'\n[release]\ndetect = ['*']\nasset = 'a-*'";
    let recipe = Recipe::parse("a", text).unwrap();

    for (files, expected) in [
        (&["a-1.zip", "a-1.deb", "b-1.zip"][..], &["a-1.zip"][..]),
        (
            &["a-1.msi", "a-1.deb", "a-1.txt", "b-1.zip"],
            &["a-1.msi", "a-1.deb"],
        ),
    ] {
        let found = recipe.files(&release("v1", files)).unwrap();
        let found = found.assets.iter().map(|asset| asset.name.as_str());
        assert_eq!(found.collect::<Vec<_>>(), expected);
    }
}

/// Ordinary projects, with the files of a release and some of those inside of
/// what is installed from it.
const ORDINARY: &[(&[&str], &[Item])] = &[
    (
        &[
            "ripgrep-14.1.0-aarch64-apple-darwin.tar.gz",
            "ripgrep-14.1.0-aarch64-apple-darwin.tar.gz.sha256",
            "ripgrep-14.1.0-x86_64-pc-windows-msvc.zip",
            "ripgrep-14.1.0-x86_64-unknown-linux-musl.tar.gz",
            "ripgrep_14.1.0-1_amd64.deb",
        ],
        &[
            Elf("ripgrep-14.1.0/rg"),
            Text("ripgrep-14.1.0/README.md"),
            Man("ripgrep-14.1.0/doc/rg.1"),
            Text("ripgrep-14.1.0/complete/_rg"),
            Text("ripgrep-14.1.0/complete/rg.bash"),
        ],
    ),
    (
        &[
            "fd-musl_10.2.0_amd64.deb",
            "fd-v10.2.0-aarch64-apple-darwin.tar.gz",
            "fd-v10.2.0-x86_64-pc-windows-msvc.zip",
            "fd-v10.2.0-x86_64-unknown-linux-gnu.tar.gz",
            "fd-v10.2.0-x86_64-unknown-linux-musl.tar.gz",
        ],
        &[
            Elf("fd-v10.2.0/fd"),
            Text("fd-v10.2.0/README.md"),
            Man("fd-v10.2.0/fd.1"),
            Text("fd-v10.2.0/autocomplete/_fd"),
            Text("fd-v10.2.0/autocomplete/fd.ps1"),
        ],
    ),
    (
        &[
            "nvim-linux-arm64.appimage",
            "nvim-linux-x86_64.appimage",
            "nvim-linux-x86_64.appimage.zsync",
            "nvim-linux-x86_64.tar.gz",
            "nvim-macos-arm64.tar.gz",
            "nvim-win64.msi",
            "nvim-win64.zip",
        ],
        &[
            Elf("nvim-linux-x86_64/bin/nvim"),
            Elf("nvim-linux-x86_64/lib/nvim/parser/c.so"),
            Text("nvim-linux-x86_64/share/applications/nvim.desktop"),
            Man("nvim-linux-x86_64/share/man/man1/nvim.1"),
            Script("nvim-linux-x86_64/share/nvim/runtime/scripts/less.sh"),
        ],
    ),
];

#[test]
fn ordinary_projects_match_nothing() {
    let mut recipes = Recipes::load(&MemoryFs::new(), Path::new("/recipes")).unwrap();
    let recipe = Recipe::parse("scripts", SCRIPTS).unwrap();
    recipes.recipes.insert(recipe.name.clone(), recipe);

    for (files, items) in ORDINARY {
        let release = release("v1", files);

        for recipe in recipes.iter() {
            for file in *files {
                for release in [Some(&release), None] {
                    let (_, reason) = fit(recipe, release, file, items);
                    assert_ne!(reason, "", "{} matches {file}", recipe.name);
                }
            }

            assert!(
                !recipe
                    .in_release(&release, &HOST)
                    .is_some_and(|fit| fit.is_match())
            );
        }
    }
}

#[test]
fn only_for_its_platform() {
    let archive = "[archive]\ndetect = ['linux/run.sh']";

    for (platform, other, reason) in [
        ("linux", None, ""),
        ("x86_64", None, ""),
        ("macos", None, "it is for macos, not x86_64-linux"),
        ("aarch64", None, "it is for aarch64, not x86_64-linux"),
        (
            "linux",
            Some(Platform::WINDOWS),
            "it is for linux, not x86_64-windows",
        ),
    ] {
        let text = format!("description = 'a'\nplatform = '{platform}'\n{archive}");
        let recipe = Recipe::parse("a", &text).unwrap();
        let host = other.map_or(HOST, |other| HOST.with(other));

        let fit = recipe.fit(&Subject {
            host: &host,
            release: None,
            file: "a.zip",
            tree: &tree(ARCHIVE),
        });

        assert_eq!(fit.reason(), reason);
    }
}

/// The files for Linux, and those that are there for others.
#[test]
fn wine_scripts() {
    let recipes = Recipes::load(&MemoryFs::new(), Path::new("/recipes")).unwrap();
    let recipe = recipes.get("wine-scripts").unwrap();

    let all = release(
        "v1.3.1",
        &[
            "larp-v1.3.1-amd-windows-amd-FULL.zip",
            "larp-v1.3.1-amd-windows-amd-UPDATE.zip",
            "larp-v1.3.1-linux-linux-FULL.zip",
            "larp-v1.3.1-linux-linux-UPDATE.zip",
            "larp-v1.3.1-windows-FULL.zip",
            "larp-v1.3.1-windows-UPDATE.zip",
            "SHA256SUMS.txt",
        ],
    );
    assert!(recipe.in_release(&all, &HOST).unwrap().is_match());
    let files = recipe.files(&all).unwrap().assets;
    let names = files.iter().map(|a| a.name.as_str()).collect::<Vec<_>>();
    assert_eq!(names, ["larp-v1.3.1-linux-linux-FULL.zip"]);

    let windows = release(
        "v1.3.1-rc.4",
        &[
            "larp-v1.3.1-rc.4-windows-FULL.zip",
            "larp-v1.3.1-rc.4-windows-UPDATE.zip",
        ],
    );
    let fit = recipe.in_release(&windows, &HOST).unwrap();
    assert!(!fit.is_match() && !fit.is_close());
}

/// Launchers, and shaders which replace others, are only at the root of it.
#[test]
fn windows_launcher() {
    let recipes = Recipes::load(&MemoryFs::new(), Path::new("/recipes")).unwrap();
    let recipe = recipes.get("windows-launcher").unwrap();
    let launcher = || Exe("app-launcher.exe");
    let shader = || Text("shader-replace/0123456789abcdef.pixel.dxil");

    for (items, expected) in [
        (&[Exe("app.exe"), launcher(), shader()][..], true),
        (
            &[
                Exe("app-1.2/app-launcher.exe"),
                Text("app-1.2/shader-replace/a.dxil"),
            ],
            true,
        ),
        (&[Exe("app.exe"), launcher()], false),
        (&[Exe("app.exe"), shader()], false),
        (
            &[
                Exe("app/bin/app.exe"),
                Text("app/bin/shader-replace/a.dxil"),
                Script("app/linux/run.sh"),
                Script("app/linux/setup.sh"),
            ],
            false,
        ),
    ] {
        let (_, reason) = fit(recipe, None, "app.zip", items);
        assert_eq!(reason.is_empty(), expected, "{reason}");
    }
}

#[test]
fn bundled() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("recipes");

    let files = match std::fs::read_dir(dir) {
        Ok(entries) => entries
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect::<BTreeSet<_>>(),
        Err(..) => BTreeSet::new(),
    };

    let names = BUNDLED.iter().map(|(name, _)| format!("{name}.toml"));
    assert_eq!(files, names.collect::<BTreeSet<_>>());
}

#[test]
fn loads() {
    let dir = Path::new("/c/recipes");
    let fs = MemoryFs::new();
    let names = |fs: &MemoryFs| {
        let recipes = Recipes::load(fs, dir).unwrap();
        recipes.iter().map(|r| r.name.clone()).collect::<Vec<_>>()
    };

    let without = names(&fs);

    for (name, text) in [
        ("a.toml", SCRIPTS),
        ("b.toml", SCRIPTS),
        ("README.md", "text"),
        (".#a.toml", "text"),
        ("old.toml/a.toml", "text"),
    ] {
        fs.put(dir.join(name), text.as_bytes()).unwrap();
    }

    let mut expected = without;
    expected.extend(["a", "b"].map(String::from));
    expected.sort();
    assert_eq!(names(&fs), expected);

    fs.put(PathBuf::from("/c/recipes/c.toml"), b"description = 1")
        .unwrap();
    let error = format!("{:#}", Recipes::load(&fs, dir).unwrap_err());
    assert!(error.contains("/c/recipes/c.toml"), "{error}");
}

#[test]
fn rejects_what_does_not_work() {
    const ARCHIVE: &str = "[archive]\ndetect = ['a']";

    for (text, expected) in [
        (String::new(), "nothing that it is for"),
        (String::from("[archive]\ndetect = []"), "is empty"),
        (String::from("[archive]\ndetect = ['a**']"), "not a pattern"),
        (
            String::from("[archive]\ndetect = ['../a']"),
            "never matches",
        ),
        (String::from("[archive]\ndetect = ['/a']"), "never matches"),
        (String::from("[archive]\ndetect = ['./a']"), "never matches"),
        (String::from("[archive]\ndetect = ['{name}']"), "{name}"),
        (String::from("[release]\ndetect = ['a']"), "asset"),
        (
            String::from("[release]\ndetect = ['a/b']\nasset = 'a'"),
            "never matches",
        ),
        (format!("repo = 'a/b'\n{ARCHIVE}"), "unknown field"),
        (format!("platform = 'x'\n{ARCHIVE}"), "not a platform"),
        (format!("keep = 'a'\n{ARCHIVE}"), "invalid type"),
        (format!("keep = ['']\n{ARCHIVE}"), "nothing in one"),
        (format!("keep = ['a', '../b']\n{ARCHIVE}"), "in `keep`"),
        (format!("keep = ['/a']\n{ARCHIVE}"), "in `keep`"),
        (format!("keep = ['a/']\n{ARCHIVE}"), "in `keep`"),
        (format!("keep = ['a[']\n{ARCHIVE}"), "in `keep`"),
        (format!("keep = ['{{name}}.ini']\n{ARCHIVE}"), "in `keep`"),
        (format!("{ARCHIVE}\n[programs]\na = '../b'"), "not the path"),
        (format!("{ARCHIVE}\n[programs]\na = '/b'"), "not the path"),
        (format!("{ARCHIVE}\n[programs]\na = ''"), "not the path"),
        (format!("{ARCHIVE}\n[programs]\n'a/b' = 'b'"), "the name of"),
        (format!("{ARCHIVE}\n[programs]\n'..' = 'b'"), "the name of"),
        (format!("{ARCHIVE}\n[programs]\n'{{x}}' = 'b'"), "{x}"),
        (
            format!("{ARCHIVE}\n[programs]\nname = 'a'\n'{{name}}' = 'b'"),
            "more than one",
        ),
    ] {
        let text = format!("description = 'a'\n{text}");
        let error = format!("{:#}", Recipe::parse("a", &text).unwrap_err());
        let expected = match expected {
            "nothing that it is for" => "there has to be a [release] or an [archive]",
            expected => expected,
        };
        assert!(error.contains(expected), "{text}: {error}");
    }

    for name in ["none", "", "a b", "a/b", ".a", "a\u{1b}"] {
        assert!(Recipe::parse(name, SCRIPTS).is_err(), "{name:?}");
    }
}

#[track_caller]
fn decide(recipe: &str, items: &[Item]) -> Result<(Vec<String>, Vec<String>), String> {
    let recipe = Recipe::parse("a", recipe).unwrap();

    let cx = Context {
        tree: &tree(items),
        host: &HOST,
        name: "app",
        recipe: Some(&recipe),
        package: None,
    };

    match strategy::decide(&cx) {
        Outcome::Planned(_, plan) => Ok((
            plan.links
                .iter()
                .map(|l| format!("{} {} {}", l.dest, l.kind.as_str(), l.source))
                .collect(),
            [plan.notes, plan.advice].concat(),
        )),
        Outcome::Rejected(reasons) => Err(reasons
            .into_iter()
            .map(|(strategy, reason)| format!("{strategy}: {reason}"))
            .collect::<Vec<_>>()
            .join("\n")),
    }
}

#[test]
fn exposes() {
    let (links, notes) = decide(SCRIPTS, ARCHIVE).unwrap();
    assert_eq!(
        links,
        [
            "app wrapper linux/run.sh",
            "app-setup wrapper linux/setup.sh"
        ]
    );
    assert_eq!(
        notes,
        [
            "Run app-setup once before the first start.",
            "It asks for a directory."
        ]
    );

    let text = "description = 'a'\n[archive]\ndetect = ['a']\n[programs]\n";

    // What comes along with the programs is found like it always is.
    let programs = format!("{text}a = 'x/{{name}}'\nb = 'b.exe'");
    let items = &[
        Elf("x/app"),
        Exe("b.exe"),
        Man("doc/a.1"),
        Text("complete/a.bash"),
    ];
    let (links, notes) = decide(&programs, items).unwrap();
    assert_eq!(
        links,
        [
            "a symlink x/app",
            "bash-completion/completions/a symlink complete/a.bash",
            "man/man1/a.1 symlink doc/a.1"
        ]
    );
    assert_eq!(notes.len(), 1);
    assert!(
        notes[0].contains("b.exe is for x86_64-windows"),
        "{notes:?}"
    );

    for (program, expected) in [
        ("gone", "recipe: gone is missing"),
        ("README", "recipe: README is not a program"),
        (
            "b.exe",
            "recipe: b.exe is for x86_64-windows, not x86_64-linux",
        ),
    ] {
        let items = &[Elf("a"), Text("README"), Exe("b.exe")];
        let error = decide(&format!("{text}a = '{program}'"), items).unwrap_err();
        assert!(error.starts_with(expected), "{error}");
    }

    // One of them missing is not made up for by the others.
    let error = decide(&format!("{text}a = 'a'\nb = 'gone'"), &[Elf("a")]).unwrap_err();
    assert_eq!(error, "recipe: gone is missing");

    // The strategies are used if it does not say anything about programs.
    let (links, _) = decide(text, &[Elf("app")]).unwrap();
    assert_eq!(links, ["app symlink app"]);
}

#[test]
fn manual() {
    let manual = include_str!("../../manual/recipes.md");
    let (_, rest) = manual.split_once("```toml\n").unwrap();
    let (text, _) = rest.split_once("```").unwrap();
    Recipe::parse("example", text).unwrap();
}
