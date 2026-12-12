//! Icons in the menu of applications.

use std::io::Cursor;
use std::path::PathBuf;

use stuva::fs::Filesystem;
use xxhash_rust::xxh3::xxh3_128;

use crate::fixtures::{Item, program, tar_gz, target};
use crate::server::Asset;
use crate::{DESKTOP, Env, ICON, icon, release_vodka};

const SVG: &str = "<svg xmlns=\"http://www.w3.org/2000/svg\"><path d=\"M0 0\"/></svg>\n";

/// For the program called `app`, without an icon of its own.
const PLAIN: &str = "share/applications/plain.desktop";
/// For the program called `art`, which comes with an icon.
const ART: &str = "share/applications/art.desktop";

impl Env {
    /// Release something with a program that has no icon, one that has and one
    /// that is not in the menu.
    fn apps(&self, version: &str) {
        let items = [
            Item::Program("bin/app", program(version)),
            Item::Program("bin/art", program(version)),
            Item::Program("bin/tool", program(version)),
            Item::File(PLAIN, b"[Desktop Entry]\nName=App\nExec=app\n"),
            Item::File(ART, b"[Desktop Entry]\nIcon=art\nName=Art\nExec=art\n"),
        ];

        let name = format!("apps-{version}-{}.tar.gz", target());
        let asset = Asset::new(&name, tar_gz(&items));
        self.server
            .release("owner/apps", &format!("v{version}"), vec![asset]);
    }

    /// Where an icon that was chosen for something in a package is.
    fn asset(&self, package: &str, data: &[u8], extension: &str) -> PathBuf {
        let name = format!("{:032x}.{extension}", xxh3_128(data));
        self.path("share/stuva/assets").join(package).join(name)
    }

    /// Everything that is in the directory of assets.
    fn assets(&self) -> Vec<PathBuf> {
        self.fs.list(self.path("share/stuva/assets"))
    }

    /// Make sure that the icon in a desktop entry is at `path`, and return it.
    #[track_caller]
    fn shown(&self, entry: &str, path: PathBuf) -> Vec<u8> {
        let text = self.text(entry);
        let icons = text
            .lines()
            .filter(|line| line.starts_with("Icon"))
            .collect::<Vec<_>>();
        assert_eq!(icons, [format!("Icon={}", path.display())], "{text}");
        self.read(path)
    }

    /// Make sure that a desktop entry has the default icon.
    #[track_caller]
    fn shows_default(&self, entry: &str, command: &str) {
        let path = self.path(&format!("share/stuva/icons/{command}.svg"));
        let data = String::from_utf8(self.shown(entry, path)).unwrap();
        assert!(data.starts_with("<svg "), "{data}");
        assert!(data.contains("\n# stuva-package: "), "{data}");
    }
}

#[tokio::test]
async fn default_for_what_has_none() {
    let env = Env::new().await;
    env.apps("1.0");
    env.ok(&["install", "owner/apps"]).await;

    env.shows_default(PLAIN, "app");
    assert!(env.text(ART).contains("\nIcon=art\n"));
    assert_eq!(env.fs.list(env.path("share/stuva/icons")).len(), 1);

    env.ok(&["entry", "edit", "apps", "tool", "--desktop"])
        .await;
    env.shows_default("share/applications/tool.desktop", "tool");
    env.verifies().await;

    // It is checked and restored like anything else that is generated.
    let path = env.path("share/stuva/icons/tool.svg");
    let before = env.read(&path);
    env.put(&path, b"<svg/>");
    let output = env.run(&["verify"]).await;
    let expected = format!("  replaced {}\n", path.display());
    assert!(output.stdout.contains(&expected), "{output:#?}");
    env.fails(
        &["entry", "edit", "apps", "tool", "--title", "x"],
        "exists, use --force",
    )
    .await;
    env.ok(&["install", "owner/apps", "--force"]).await;
    assert_eq!(env.read(&path), before);

    env.ok(&["remove", "apps"]).await;
    assert!(env.fs.list(env.path("share/stuva/icons")).is_empty());
}

#[tokio::test]
async fn default_for_windows() {
    let env = Env::new().await;
    env.kit("1.0", &["extra/app.exe"]);
    env.ok(&["install", "owner/kit", "--stow"]).await;
    let add = |name| {
        [
            "entry",
            "add",
            "kit",
            "extra/app.exe",
            "--desktop",
            "--as",
            name,
        ]
    };
    env.ok(&add("a")).await;
    env.shown(
        "share/applications/a.desktop",
        env.path("share/stuva/icons/a.png"),
    );

    // One without anything bundled with it.
    let app = crate::windows_program(true, None, &[]);
    let archive = tar_gz(&[
        Item::File("extra/app.exe", &app),
        Item::File("README.md", b""),
    ]);
    let name = format!("kit-2.0-{}.tar.gz", target());
    env.server
        .release("owner/kit", "v2.0", vec![Asset::new(&name, archive)]);
    env.ok(&["update"]).await;
    env.shows_default("share/applications/a.desktop", "a");
    assert!(!env.exists(env.path("share/stuva/icons/a.png")));
    env.verifies().await;

    env.ok(&["use", "kit@1.0"]).await;
    assert!(!env.exists(env.path("share/stuva/icons/a.svg")));
    env.verifies().await;
}

#[tokio::test]
async fn chosen_ones_belong_to_the_package() {
    let env = Env::new().await;
    release_vodka(&env, "0.6.1", 1);
    let install = ["install", "owner/vodka", "--platform", "windows"];
    env.ok(&[&install[..], &["--desktop"]].concat()).await;

    // Relative to where stuva is run, and only needed this once.
    env.put(env.path("pictures/mine.txt"), SVG);
    let edit = |args: &[&'static str]| {
        let name = ["entry", "edit", "vodka", "vodka-launcher"];
        [&name[..], args].concat()
    };
    let args = edit(&["--icon", "pictures/mine.txt"]);
    let output = env.ok(&args).await;
    assert!(output.stderr.contains("✓ Changed"), "{output:#?}");
    let output = env.ok(&args).await;
    assert!(
        output.stderr.contains("already is like that"),
        "{output:#?}"
    );
    env.remove(env.path("pictures/mine.txt"));

    let svg = env.asset("vodka", SVG.as_bytes(), "svg");
    let shows_svg = || {
        assert_eq!(env.shown(DESKTOP, svg.clone()), SVG.as_bytes());
        assert_eq!(env.assets(), std::slice::from_ref(&svg));
        assert!(!env.exists(env.path(ICON)));
    };
    shows_svg();
    env.verifies().await;

    for version in ["0.7.0", "0.8.0"] {
        release_vodka(&env, version, 2);
        env.ok(&["update"]).await;
        shows_svg();
    }

    env.ok(&["use", "vodka@0.7.0"]).await;
    shows_svg();
    let output = env.ok(&["info", "vodka"]).await;
    let expected = format!("{} is the icon of vodka-launcher.exe\n", svg.display());
    assert!(output.stdout.contains(&expected), "{output:#?}");

    let output = env.ok(&["inspect", "owner/vodka"]).await;
    assert!(output.stdout.contains(DESKTOP), "{output:#?}");
    assert!(!output.stdout.contains(ICON), "{output:#?}");

    // It is there even if nothing uses it, since there is no other copy.
    let only_kept = || {
        assert_eq!(env.assets(), std::slice::from_ref(&svg));
        assert_eq!(env.read(&svg), SVG.as_bytes());
        assert!(!env.exists(env.path(DESKTOP)));
    };
    env.ok(&[&install[..], &["--no-desktop"]].concat()).await;
    only_kept();
    env.ok(&[&install[..], &["--desktop"]].concat()).await;
    shows_svg();
    env.ok(&[&install[..], &["--stow"]].concat()).await;
    only_kept();
    env.ok(&[&install[..], &["--no-stow"]].concat()).await;
    shows_svg();
    env.ok(&["remove", "vodka@0.8.0"]).await;
    only_kept();
    env.ok(&["use", "vodka@0.7.0"]).await;
    shows_svg();

    // Replaced by one of another type, which takes the first one along.
    let (_, png) = icon(9);
    env.put(env.path("mine"), &png);
    env.ok(&edit(&["--icon", "mine"])).await;
    let path = env.asset("vodka", &png, "png");
    assert_eq!(env.shown(DESKTOP, path.clone()), png);
    assert_eq!(env.assets(), std::slice::from_ref(&path));

    // It follows what it is for.
    env.ok(&edit(&["--as", "v"])).await;
    let entry = "share/applications/v.desktop";
    assert_eq!(env.shown(entry, path.clone()), png);
    assert_eq!(env.assets(), [path]);

    env.ok(&["entry", "edit", "vodka", "v", "--reset"]).await;
    let bundled = env.shown(DESKTOP, env.path(ICON));
    let bundled = ico::IconImage::read_png(Cursor::new(bundled)).unwrap();
    assert_eq!(bundled.rgba_data(), icon(2).0);
    assert!(env.assets().is_empty());

    env.ok(&edit(&["--icon", "mine"])).await;
    env.ok(&["entry", "remove", "vodka", "vodka-launcher"])
        .await;
    assert!(env.assets().is_empty());

    env.ok(&edit(&["--reset", "--icon", "mine"])).await;
    assert_eq!(env.assets().len(), 1);
    env.ok(&["remove", "vodka"]).await;
    assert!(env.assets().is_empty());
    let dir = env.path("share/stuva/assets/vodka");
    assert!(env.fs.metadata(&dir).is_err());

    // Nothing of it is remembered.
    env.ok(&[&install[..], &["--desktop"]].concat()).await;
    env.shown(DESKTOP, env.path(ICON));
}

#[tokio::test]
async fn chosen_for_what_is_in_the_archive() {
    let env = Env::new().await;
    env.apps("1.0");
    env.ok(&["install", "owner/apps"]).await;
    let before = env.text(ART);
    env.put(env.path("a.svg"), SVG);

    let path = env.asset("apps", SVG.as_bytes(), "svg");

    for (name, entry) in [("art", ART), ("app", PLAIN)] {
        env.ok(&["entry", "edit", "apps", name, "--icon", "a.svg"])
            .await;
        assert_eq!(env.shown(entry, path.clone()), SVG.as_bytes());
        env.verifies().await;
    }

    assert!(env.fs.list(env.path("share/stuva/icons")).is_empty());

    // Both of them have the same one, so it is there until neither does.
    for name in ["art", "app"] {
        assert_eq!(env.assets(), std::slice::from_ref(&path));
        env.ok(&["entry", "edit", "apps", name, "--reset"]).await;
    }

    assert_eq!(env.text(ART), before);
    env.shows_default(PLAIN, "app");
    assert!(env.assets().is_empty());

    // Not used until it is in the menu, when the original can be gone.
    let args = ["entry", "add", "apps", "bin/tool", "--as", "t"];
    let output = env.ok(&[&args[..], &["--icon", "a.svg"]].concat()).await;
    assert!(
        output
            .stderr
            .contains("which is where its icon is used; add it with --desktop"),
        "{output:#?}"
    );
    assert_eq!(env.assets(), std::slice::from_ref(&path));
    env.verifies().await;
    env.remove(env.path("a.svg"));
    env.ok(&["entry", "edit", "apps", "t", "--desktop"]).await;
    assert_eq!(
        env.shown("share/applications/t.desktop", path),
        SVG.as_bytes()
    );
}

/// There is no other copy of an icon, so nothing depends on it being there.
#[tokio::test]
async fn gone_or_damaged() {
    let env = Env::new().await;
    env.apps("1.0");
    env.ok(&["install", "owner/apps"]).await;
    let before = env.text(ART);
    env.put(env.path("a.svg"), SVG);
    let path = env.asset("apps", SVG.as_bytes(), "svg");

    let choose = |name| ["entry", "edit", "apps", name, "--icon", "a.svg"];
    env.ok(&choose("art")).await;
    env.ok(&choose("app")).await;

    for (i, damage) in [None, Some("other")].into_iter().enumerate() {
        match damage {
            Some(text) => env.put(&path, text),
            None => env.remove(&path),
        }

        let output = env.run(&["verify"]).await;
        let what = if damage.is_some() {
            "replaced"
        } else {
            "missing "
        };
        let expected = format!("  {what} {}\n", path.display());
        assert!(!output.ok);
        assert_eq!(
            output.stdout.matches(&expected).count(),
            1,
            "only the version in use has it: {output:#?}"
        );

        // The one that the desktop entry has, and the default.
        env.apps(&format!("2.{i}"));
        let output = env.ok(&["update"]).await;

        for name in ["art", "app"] {
            let expected = format!(
                "the icon that was chosen for {name} is gone or has changed, so another one is used; choose it again with `stuva entry edit apps {name} --icon <path>`"
            );
            assert!(output.stderr.contains(&expected), "{output:#?}");
        }

        assert_eq!(env.text(ART), before);
        env.shows_default(PLAIN, "app");

        // It still is what was chosen, so it only has to be put back.
        let output = env.ok(&choose("art")).await;
        assert!(output.stderr.contains("✓ Changed art"), "{output:#?}");
        env.verifies().await;
        assert_eq!(env.shown(ART, path.clone()), SVG.as_bytes());
        assert_eq!(env.shown(PLAIN, path.clone()), SVG.as_bytes());
    }
}

/// Only what stuva has put there is removed.
#[tokio::test]
async fn leaves_other_files_alone() {
    let env = Env::new().await;
    env.apps("1.0");
    env.ok(&["install", "owner/apps"]).await;
    env.put(env.path("a.svg"), SVG);
    env.ok(&["entry", "edit", "apps", "art", "--icon", "a.svg"])
        .await;

    let other = env.path("share/stuva/assets/apps/mine.svg");
    env.put(&other, SVG);
    env.ok(&["remove", "apps"]).await;
    assert_eq!(env.assets(), [other]);
}

#[tokio::test]
async fn what_can_not_be_used() {
    let env = Env::new().await;
    env.apps("1.0");
    env.ok(&["install", "owner/apps"]).await;
    let before = env.text(PLAIN);

    env.put(env.path("text.png"), b"text");
    env.put(env.path("page.svg"), b"<html/>");
    env.put(env.path("large.svg"), vec![b' '; 2 * 1024 * 1024 + 1]);

    for (path, expected) in [
        ("missing.png", "reading the icon /root/missing.png: "),
        ("config", "reading the icon /root/config: "),
        (
            "text.png",
            "/root/text.png can't be used as an icon: it is not a PNG, SVG or .ico file",
        ),
        ("page.svg", "it is XML, but not an SVG"),
        ("large.svg", "it is larger than 2.0 MiB"),
    ] {
        for args in [
            ["entry", "edit", "apps", "app", "--icon", path],
            ["entry", "add", "apps", "bin/tool", "--icon", path],
        ] {
            env.fails(&args, expected).await;
        }

        assert_eq!(env.text(PLAIN), before);
        assert!(env.assets().is_empty());
    }
}

/// Fail every change that a command makes one at a time, after which the icons
/// have to be like they were before.
async fn failing(args: &[&str]) {
    let mut failures = 0;

    for after in 0..80 {
        let env = Env::new().await;
        env.apps("1.0");
        env.ok(&["install", "owner/apps"]).await;
        env.put(env.path("a.svg"), SVG);
        env.put(env.path("b.png"), icon(1).1);
        env.ok(&["entry", "edit", "apps", "art", "--icon", "a.svg"])
            .await;
        env.apps("2.0");

        let state = || {
            [
                "share/applications",
                "share/stuva/icons",
                "share/stuva/assets",
            ]
            .iter()
            .flat_map(|dir| env.fs.list(env.path(dir)))
            .map(|path| (env.read(&path), path))
            .collect::<Vec<_>>()
        };

        let before = state();

        env.fs.fail(after, 1);
        let output = env.run(args).await;
        env.fs.fail(0, 0);
        env.verifies().await;

        if !output.ok {
            assert_eq!(state(), before, "{after}: {output:#?}");
            failures += 1;

            // What is remembered is not affected either.
            env.ok(&["install", "owner/apps@v1.0", "--force"]).await;
            assert_eq!(state(), before, "{after}");
        }
    }

    assert!(failures > 4, "{failures}");
}

#[tokio::test]
async fn failing_to_change_is_undone() {
    failing(&["entry", "edit", "apps", "art", "--icon", "b.png"]).await;
    failing(&["entry", "edit", "apps", "app", "--icon", "b.png"]).await;
}

#[tokio::test]
async fn failing_to_reset_is_undone() {
    failing(&["entry", "edit", "apps", "art", "--reset"]).await;
}

#[tokio::test]
async fn failing_to_remove_is_undone() {
    failing(&["entry", "remove", "apps", "art"]).await;
}

#[tokio::test]
async fn failing_to_update_is_undone() {
    failing(&["update"]).await;
}

#[tokio::test]
async fn failing_puts_back_what_was_there() {
    let env = Env::new().await;
    env.apps("1.0");
    env.ok(&["install", "owner/apps"]).await;

    // Which is not what is generated now, like after an update of stuva.
    let icon = env.path("share/stuva/icons/app.svg");
    let earlier = env.text(PLAIN).replace("Name=App\n", "Name=Earlier\n");
    env.put(env.path(PLAIN), &earlier);
    env.remove(&icon);
    let mut failures = 0;

    for after in 0.. {
        env.fs.fail(after, 1);
        let output = env
            .run(&["entry", "edit", "apps", "app", "--title", "x"])
            .await;
        env.fs.fail(0, 0);

        if output.ok {
            break;
        }

        failures += 1;
        assert_eq!(env.text(PLAIN), earlier, "{after}: {output:#?}");
        assert!(!env.exists(&icon), "{after}: {output:#?}");
    }

    assert!(failures > 4, "{failures}");
    env.shows_default(PLAIN, "app");
}
