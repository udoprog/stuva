//! Icons in the menu of applications.

use std::path::PathBuf;

use stuva::fs::Filesystem;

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

    fn asset(&self, path: &str) -> PathBuf {
        self.path("share/stuva/assets").join(path)
    }

    /// Everything that is in the directory of assets.
    fn assets(&self) -> Vec<PathBuf> {
        self.fs.list(self.asset(""))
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
async fn chosen_ones_belong_to_the_project() {
    let env = Env::new().await;
    release_vodka(&env, "0.6.1", 1);
    let install = ["install", "owner/vodka", "--platform", "windows"];
    env.ok(&[&install[..], &["--desktop"]].concat()).await;
    let bundled = env.read(env.path(ICON));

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

    let svg = env.asset("vodka/vodka-launcher.svg");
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

    // It is there for as long as it is of use, and remembered in between.
    env.ok(&[&install[..], &["--no-desktop"]].concat()).await;
    assert!(env.assets().is_empty());
    env.ok(&[&install[..], &["--desktop"]].concat()).await;
    shows_svg();
    env.ok(&["remove", "vodka@0.8.0"]).await;
    assert!(env.assets().is_empty());
    env.ok(&["use", "vodka@0.7.0"]).await;
    shows_svg();

    // Changed by somebody else.
    env.put(&svg, b"other");
    let output = env.run(&["verify"]).await;
    let expected = format!("  replaced {}\n", svg.display());
    assert!(output.stdout.contains(&expected), "{output:#?}");
    env.ok(&edit(&["--title", "V"])).await;
    shows_svg();

    // Replaced by one of another type, which takes the first one along.
    let (_, png) = icon(9);
    env.put(env.path("mine"), &png);
    env.ok(&edit(&["--icon", "mine"])).await;
    let path = env.asset("vodka/vodka-launcher.png");
    assert_eq!(env.shown(DESKTOP, path.clone()), png);
    assert_eq!(env.assets(), [path]);

    // It follows what it is for.
    env.ok(&edit(&["--as", "v"])).await;
    assert_eq!(env.assets(), [env.asset("vodka/v.png")]);

    env.ok(&["entry", "edit", "vodka", "v", "--reset"]).await;
    assert_eq!(env.shown(DESKTOP, env.path(ICON)).len(), bundled.len());
    assert!(env.assets().is_empty());

    env.ok(&edit(&["--icon", "mine"])).await;
    env.ok(&["entry", "remove", "vodka", "vodka-launcher"])
        .await;
    assert!(env.assets().is_empty());

    env.ok(&edit(&["--reset", "--icon", "mine"])).await;
    assert_eq!(env.assets().len(), 1);
    env.ok(&["remove", "vodka"]).await;
    assert!(env.assets().is_empty());
    assert!(env.fs.metadata(&env.asset("vodka")).is_err());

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

    for (name, entry) in [("art", ART), ("app", PLAIN)] {
        env.ok(&["entry", "edit", "apps", name, "--icon", "a.svg"])
            .await;
        let path = env.asset(&format!("apps/{name}.svg"));
        assert_eq!(env.shown(entry, path), SVG.as_bytes());
        env.verifies().await;
    }

    assert!(env.fs.list(env.path("share/stuva/icons")).is_empty());

    for name in ["art", "app"] {
        env.ok(&["entry", "edit", "apps", name, "--reset"]).await;
    }

    assert_eq!(env.text(ART), before);
    env.shows_default(PLAIN, "app");
    assert!(env.assets().is_empty());

    // Not used until it is in the menu, which is when the file can be gone.
    let args = ["entry", "add", "apps", "bin/tool", "--as", "t"];
    let output = env.ok(&[&args[..], &["--icon", "a.svg"]].concat()).await;
    assert!(
        output
            .stderr
            .contains("which is where its icon is used; add it with --desktop"),
        "{output:#?}"
    );
    assert!(env.assets().is_empty());
    env.remove(env.path("a.svg"));
    env.ok(&["entry", "edit", "apps", "t", "--desktop"]).await;
    let path = env.asset("apps/t.svg");
    assert_eq!(
        env.shown("share/applications/t.desktop", path),
        SVG.as_bytes()
    );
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
