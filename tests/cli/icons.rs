//! Icons in the menu of applications.

use crate::test_memory::MemoryExt;
use std::io::Cursor;
use std::path::PathBuf;

use xxhash_rust::xxh3::xxh3_128;

use crate::fixtures::{Item, program, tar_gz, target};
use crate::server::Asset;
use crate::{DESKTOP, Env, ICON, game_zip, icon, release_vodka};

const SVG: &str = "<svg xmlns=\"http://www.w3.org/2000/svg\"><path d=\"M0 0\"/></svg>\n";

/// For the program called `app`, without an icon of its own.
const PLAIN: &str = "share/applications/plain.desktop";
/// Where the sizes of an icon are.
const THEME: &str = "share/icons/hicolor";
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

    /// Every size of the icon that was chosen for a program, by the directory
    /// that it is in.
    fn sizes(&self, command: &str) -> Vec<(String, Vec<u8>)> {
        let theme = self.path(THEME);

        let files = self.fs.list(&theme).into_iter().filter_map(|path| {
            let rest = path.strip_prefix(&theme).unwrap().to_str().unwrap();
            let (size, name) = rest.split_once("/apps/")?;
            let (name, _) = name.split_once('.')?;
            (name == format!("stuva-{command}")).then(|| (size.to_owned(), self.read(&path)))
        });

        files.collect()
    }

    /// Make sure that a desktop entry has an icon that was chosen for `command`,
    /// which is `data`.
    #[track_caller]
    fn shows_chosen(&self, entry: &str, command: &str, data: &[u8]) {
        let text = self.text(entry);
        assert!(
            text.contains(&format!("\nIcon=stuva-{command}\n")),
            "{text}"
        );

        let sizes = self.sizes(command);
        let marker = "\n# stuva-package: ";

        if !data.starts_with(b"\x89PNG") {
            let [(size, themed)] = sizes.as_slice() else {
                panic!("{sizes:?}");
            };

            // It only has something in it that tells who put it there.
            let themed = str::from_utf8(themed).unwrap();
            let (before, rest) = themed.split_once("<?stuva ").unwrap();
            let (inside, after) = rest.split_once("?>").unwrap();
            assert!(inside.starts_with(marker), "{inside:?}");
            assert_eq!(format!("{before}{after}").as_bytes(), data);
            assert_eq!(size, "scalable");
            return;
        }

        let original = ico::IconImage::read_png(Cursor::new(data)).unwrap();
        let size = format!("{0}x{0}", original.width());
        let mut found = false;

        for (dir, data) in sizes {
            assert!(String::from_utf8_lossy(&data).contains(marker), "{dir}");
            let image = ico::IconImage::read_png(Cursor::new(data)).unwrap();
            assert_eq!(dir, format!("{0}x{0}", image.width()));
            assert_eq!(image.width(), image.height());

            if dir == size {
                assert_eq!(image.rgba_data(), original.rgba_data());
                found = true;
            }
        }

        assert!(found, "{size}");
    }

    /// Make sure that there is nothing of stuva in the theme.
    #[track_caller]
    fn has_none_chosen(&self) {
        let files = self.fs.list(self.path(THEME));
        let names = files.iter().filter_map(|path| path.file_name()?.to_str());
        let names = names.filter(|name| name.starts_with("stuva-") || name.starts_with('.'));
        assert_eq!(names.collect::<Vec<_>>(), [""; 0]);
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
    env.fails_hinting(
        &["entry", "edit", "apps", "tool", "--title", "x"],
        "exists",
        &["use --force to replace what exists"],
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
    assert!(output.told("Changed"), "{output:#?}");
    let output = env.ok(&args).await;
    assert!(
        output.stderr.contains("already is like that"),
        "{output:#?}"
    );
    env.remove(env.path("pictures/mine.txt"));

    let svg = env.asset("vodka", SVG.as_bytes(), "svg");
    let shows_svg = || {
        env.shows_chosen(DESKTOP, "vodka-launcher", SVG.as_bytes());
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
    let expected = "/root/share/icons/hicolor/scalable/apps/stuva-vodka-launcher.svg is the icon of vodka-launcher.exe\n";
    assert!(output.stdout.contains(expected), "{output:#?}");

    let output = env.ok(&["inspect", "owner/vodka"]).await;
    assert!(output.stdout.contains(DESKTOP), "{output:#?}");
    assert!(!output.stdout.contains(ICON), "{output:#?}");

    // It is there even if nothing uses it, since there is no other copy.
    let only_kept = || {
        assert_eq!(env.assets(), std::slice::from_ref(&svg));
        assert_eq!(env.read(&svg), SVG.as_bytes());
        assert!(!env.exists(env.path(DESKTOP)));
        env.has_none_chosen();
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

    // Another one of another type, with both of them there to choose from.
    let (_, png) = icon(9);
    env.put(env.path("mine"), &png);
    let both = "mine could be any of stuva://asset/vodka/icon/mine, /root/mine";
    env.fails(&edit(&["--icon", "mine"]), both).await;
    env.ok(&edit(&["--icon", "./mine"])).await;
    let mut both = vec![svg.clone(), env.asset("vodka", &png, "png")];
    both.sort();
    env.shows_chosen(DESKTOP, "vodka-launcher", &png);
    assert_eq!(env.assets(), both);

    // It follows what it is for.
    env.ok(&edit(&["--as", "v"])).await;
    let entry = "share/applications/v.desktop";
    env.shows_chosen(entry, "v", &png);
    assert!(env.sizes("vodka-launcher").is_empty());
    assert_eq!(env.assets(), both);

    env.ok(&["entry", "edit", "vodka", "v", "--reset"]).await;
    let bundled = env.shown(DESKTOP, env.path(ICON));
    let bundled = ico::IconImage::read_png(Cursor::new(bundled)).unwrap();
    assert_eq!(bundled.rgba_data(), icon(2).0);
    env.has_none_chosen();
    assert_eq!(env.assets(), both);

    // It is chosen by what it was called when it was added, without the file.
    env.remove(env.path("mine"));
    env.ok(&edit(&["--icon", "mine-2"])).await;
    env.shows_chosen(DESKTOP, "vodka-launcher", &png);
    env.ok(&["entry", "remove", "vodka", "vodka-launcher"])
        .await;
    env.has_none_chosen();
    assert_eq!(env.assets(), both);

    env.ok(&edit(&["--reset", "--icon", "mine"])).await;
    env.shows_chosen(DESKTOP, "vodka-launcher", SVG.as_bytes());
    env.ok(&["remove", "vodka"]).await;
    assert!(env.assets().is_empty());
    env.has_none_chosen();
    let dir = env.path("share/stuva/assets/vodka");
    assert!(env.fs.symlink_metadata(&dir).is_err());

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
        env.shows_chosen(entry, name, SVG.as_bytes());
        env.verifies().await;
    }

    assert!(env.fs.list(env.path("share/stuva/icons")).is_empty());

    // Both of them have the same one, which stays even if neither does.
    for name in ["art", "app"] {
        assert_eq!(env.assets(), std::slice::from_ref(&path));
        env.ok(&["entry", "edit", "apps", name, "--reset"]).await;
    }

    assert_eq!(env.text(ART), before);
    env.shows_default(PLAIN, "app");
    assert_eq!(env.assets(), std::slice::from_ref(&path));
    env.has_none_chosen();

    // Not used until it is in the menu, when the original can be gone.
    let args = ["entry", "add", "apps", "bin/tool", "--as", "t"];
    let output = env.ok(&[&args[..], &["--icon", "a.svg"]].concat()).await;
    assert!(
        output.says("which is where its icon is used\n"),
        "{output:#?}"
    );
    let hints = output.hints();
    assert!(
        hints.iter().any(|h| h.starts_with("use --desktop to add")),
        "{output:#?}"
    );
    assert_eq!(env.assets(), std::slice::from_ref(&path));
    env.verifies().await;
    env.remove(env.path("a.svg"));
    env.ok(&["entry", "edit", "apps", "t", "--desktop"]).await;
    env.shows_chosen("share/applications/t.desktop", "t", SVG.as_bytes());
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

        let back = "put it back with `stuva asset edit stuva://asset/apps/icon/a --path <PATH>`";

        for name in ["art", "app"] {
            let expected = format!(
                "stuva://asset/apps/icon/a is gone or has changed, so another icon is used for {name}"
            );
            assert!(output.warnings().contains(&expected), "{output:#?}");
            assert!(output.hints().contains(&back), "{output:#?}");
        }

        assert_eq!(env.text(ART), before);
        env.shows_default(PLAIN, "app");

        // It still is what was chosen, so it only has to be put back, which can
        // be done in either way.
        if damage.is_some() {
            let output = env.ok(&choose("art")).await;
            assert!(output.told("Changed art"), "{output:#?}");
        } else {
            let args = ["asset", "edit", "stuva://asset/apps/icon/a"];
            env.ok(&[&args[..], &["--path", "a.svg"]].concat()).await;
        }

        env.verifies().await;
        env.shows_chosen(ART, "art", SVG.as_bytes());
        env.shows_chosen(PLAIN, "app", SVG.as_bytes());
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

    for (path, expected) in [
        ("missing.png", "reading the icon /root/missing.png: "),
        ("config", "reading the icon /root/config: "),
        (
            "text.png",
            "/root/text.png can't be used as an icon: it is not a PNG, SVG or .ico file",
        ),
        ("page.svg", "it is XML, but not an SVG"),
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

#[tokio::test]
async fn from_a_program() {
    let env = Env::new().await;
    env.apps("1.0");
    env.ok(&["install", "owner/apps"]).await;

    let path = env.path("game-1.0.zip");
    env.put(&path, game_zip());
    let path = path.to_str().unwrap();
    let options = ["--platform", "windows", "--entry", "game.exe", "--desktop"];
    env.ok(&[&["install", path], &options[..]].concat()).await;

    let game = env.read(env.unpacked("game/current/game.exe"));
    env.put(env.path("pictures/#1 game.exe"), &game);

    let shows = |entry: &str, command: &str, color| {
        env.shows_chosen(entry, command, &icon(color).1);
    };

    // Something else with a # in it does not get in the way.
    for (icon, color) in [
        ("pictures/#1 game.exe", 1),
        ("pictures/#1 game.exe#2", 2),
        ("pictures/#1 game.exe#main", 1),
        ("pictures/#1 game.exe#40", 3),
    ] {
        env.ok(&["entry", "edit", "apps", "app", "--icon", icon])
            .await;
        shows(PLAIN, "app", color);
    }

    // As it is written when inspecting the package.
    let edit = ["entry", "edit", "game", "game", "--icon"];
    env.ok(&[&edit[..], &["game.exe#2"]].concat()).await;
    shows("share/applications/game.desktop", "game", 2);
    env.verifies().await;

    // What is there goes before what is in the package, and before an icon.
    env.put(env.path("game.exe#2"), icon(7).1);
    env.ok(&[&edit[..], &["game.exe#2"]].concat()).await;
    shows("share/applications/game.desktop", "game", 7);

    env.put(env.path("a.svg"), SVG);
    let none = crate::windows_program(true, None, &[]);
    env.put(env.path("none.exe"), &none);

    for (icon, expected) in [
        (
            "game.exe#9",
            "can't be used as an icon: there is no icon 9 in it, the ones that it has are MAIN, 2, 3, 40",
        ),
        ("game.exe#3", "the icon 3 in it is damaged"),
        ("none.exe", "there are no icons in it"),
        ("none.exe#1", "there are no icons in it"),
        ("a.svg#1", "it is not a program for Windows"),
        ("gone.exe#1", "reading the icon /root/gone.exe#1: "),
        ("../game.exe#1", "reading the icon /root/../game.exe#1: "),
    ] {
        env.fails(&[&edit[..], &[icon]].concat(), expected).await;
    }

    shows("share/applications/game.desktop", "game", 7);
}

/// For the program called `ed`, once it is in the menu.
const ED: &str = "share/applications/ed.desktop";

impl Env {
    /// Release a program called `ed` which comes with other files.
    fn editor(&self, version: &str, files: &[(&str, &[u8])]) {
        let mut items = vec![
            Item::Program("bin/ed", program(version)),
            Item::File("share/doc/ed/screenshot.png", b"not an icon"),
        ];
        items.extend(files.iter().map(|(path, data)| Item::File(path, data)));

        let name = format!("editor-{version}-{}.tar.gz", target());
        let asset = Asset::new(&name, tar_gz(&items));
        self.server
            .release("owner/editor", &format!("v{version}"), vec![asset]);
    }

    /// Make sure that the icon of `ed` is the file at `source` in the package,
    /// and that this is what it says.
    #[track_caller]
    fn shows_packaged(&self, source: &str, extension: &str, data: &[u8]) {
        let path = self.path(&format!("share/stuva/icons/ed.{extension}"));
        assert_eq!(self.shown(ED, path.clone()), data);

        let current = self.path("share/stuva/packages/editor/current");
        assert_eq!(self.leads_to(&path).unwrap(), current.join(source));
        let icons = self.fs.list(self.path("share/stuva/icons"));
        assert_eq!(icons, [path]);
    }

    /// Make sure that both ways of describing `ed` tell which icon it has.
    async fn tells(&self, icon: &str, source: &str) {
        let icon = self.path(icon);
        let expected = format!("    {} {source}\n", icon.display());

        for args in [&["info", "editor"][..], &["entry", "info", "ed"]] {
            let output = self.ok(args).await;
            assert!(output.stdout.contains(&expected), "{output:#?}");
        }

        let output = self.ok(&["entry", "info", "ed"]).await;
        let expected = format!("  icon      {}\n", icon.display());
        assert!(output.stdout.contains(&expected), "{output:#?}");
    }
}

const THEMED: &str = "share/icons/hicolor/32x32/apps/ed.png";

#[tokio::test]
async fn themed_in_the_package() {
    let env = Env::new().await;
    let (_, png) = icon(1);
    env.editor("1.0", &[(THEMED, &png)]);
    env.ok(&["install", "owner/editor"]).await;
    assert!(!env.exists(env.path(ED)));

    env.ok(&["entry", "edit", "editor", "ed", "--desktop"])
        .await;
    env.shows_packaged(THEMED, "png", &png);
    env.tells("share/stuva/icons/ed.png", &format!("links to {THEMED}"))
        .await;
    env.verifies().await;

    // It is checked like anything else that is exposed.
    let path = env.path("share/stuva/icons/ed.png");
    env.remove(&path);
    let output = env.run(&["verify"]).await;
    let expected = format!("  missing  {}\n", path.display());
    assert!(output.stdout.contains(&expected), "{output:#?}");
    env.ok(&["install", "owner/editor", "--force"]).await;
    env.shows_packaged(THEMED, "png", &png);

    // What the user has chosen goes first.
    env.put(env.path("a.svg"), SVG);
    let edit = ["entry", "edit", "editor", "ed"];
    env.ok(&[&edit[..], &["--icon", "a.svg"]].concat()).await;
    env.shows_chosen(ED, "ed", SVG.as_bytes());
    assert!(env.fs.list(env.path("share/stuva/icons")).is_empty());
    env.ok(&[&edit[..], &["--reset", "--desktop"]].concat())
        .await;
    env.shows_packaged(THEMED, "png", &png);

    env.ok(&["remove", "editor"]).await;
    assert!(env.fs.list(env.path("share/stuva/icons")).is_empty());
}

#[tokio::test]
async fn loose_in_the_package() {
    let env = Env::new().await;
    let (_, png) = icon(1);
    env.editor("1.0", &[("extra/ed.png", &png)]);

    // While installing, after which it is added to the menu.
    env.ok(&["install", "owner/editor", "--stow", "--entry", "e=bin/ed"])
        .await;
    env.ok(&["entry", "edit", "editor", "e", "--desktop"]).await;
    let path = env.path("share/stuva/icons/e.png");
    assert_eq!(env.shown("share/applications/e.desktop", path), png);
    env.ok(&["entry", "remove", "editor", "e"]).await;

    env.ok(&["entry", "add", "editor", "bin/ed", "--desktop"])
        .await;
    env.shows_packaged("extra/ed.png", "png", &png);
    env.verifies().await;
}

#[tokio::test]
async fn best_in_the_package() {
    let env = Env::new().await;
    let [(_, a), (_, b)] = [icon(1), icon(2)];
    let scalable = "share/icons/hicolor/scalable/apps/ed.svg";

    env.editor(
        "1.0",
        &[
            ("ed.png", &a),
            ("share/pixmaps/ed.png", &a),
            (THEMED, &b),
            (scalable, b"<svg/>"),
            ("share/icons/hicolor/32x32/apps/editor.png", &a),
        ],
    );
    env.ok(&["install", "owner/editor", "--no-desktop"]).await;
    env.ok(&["entry", "edit", "editor", "ed", "--desktop"])
        .await;
    // The best one can't be used, since it is damaged.
    env.shows_packaged(THEMED, "png", &b);

    env.editor("2.0", &[(THEMED, &b), (scalable, SVG.as_bytes())]);
    env.ok(&["update"]).await;
    env.shows_packaged(scalable, "svg", SVG.as_bytes());
    env.verifies().await;
}

#[tokio::test]
async fn none_in_the_package() {
    let env = Env::new().await;
    let (_, png) = icon(1);
    let files = ["images/open.png", "vendor/ed.png", "ed-screenshot.png"];
    env.editor("1.0", &files.map(|path| (path, png.as_slice())));
    env.ok(&["install", "owner/editor"]).await;
    env.ok(&["entry", "edit", "editor", "ed", "--desktop"])
        .await;
    env.shows_default(ED, "ed");
    env.tells("share/stuva/icons/ed.svg", "is the icon of bin/ed")
        .await;
    env.verifies().await;
}

/// It follows the version in use, where it can be somewhere else or be gone.
#[tokio::test]
async fn moves_in_the_package() {
    let env = Env::new().await;
    let [(_, a), (_, b)] = [icon(1), icon(2)];
    env.editor("1.0", &[(THEMED, &a)]);
    env.ok(&["install", "owner/editor"]).await;
    env.ok(&["entry", "edit", "editor", "ed", "--desktop"])
        .await;
    env.shows_packaged(THEMED, "png", &a);

    env.editor("2.0", &[("ed.png", &b)]);
    env.ok(&["update"]).await;
    env.shows_packaged("ed.png", "png", &b);
    env.verifies().await;

    env.editor("3.0", &[("ed.svg", SVG.as_bytes())]);
    env.ok(&["update"]).await;
    env.shows_packaged("ed.svg", "svg", SVG.as_bytes());
    env.verifies().await;

    env.editor("4.0", &[]);
    env.ok(&["update"]).await;
    env.shows_default(ED, "ed");
    env.verifies().await;

    env.ok(&["use", "editor@3.0"]).await;
    env.shows_packaged("ed.svg", "svg", SVG.as_bytes());
    env.verifies().await;
}

/// Menus do not show these, so it is converted.
#[tokio::test]
async fn ico_in_the_package() {
    let env = Env::new().await;
    let (pixels, _) = icon(1);
    let image = ico::IconImage::from_rgba_data(32, 32, pixels.clone());
    let mut dir = ico::IconDir::new(ico::ResourceType::Icon);
    dir.add_entry(ico::IconDirEntry::encode(&image).unwrap());
    let mut data = Vec::new();
    dir.write(&mut data).unwrap();

    env.editor("1.0", &[("ed.ico", &data)]);
    env.ok(&["install", "owner/editor"]).await;
    let edit = ["entry", "edit", "editor", "ed"];
    env.ok(&[&edit[..], &["--desktop"]].concat()).await;
    let shown = env.shown(ED, env.path("share/stuva/icons/ed.png"));
    let shown = ico::IconImage::read_png(Cursor::new(shown)).unwrap();
    assert_eq!(shown.rgba_data(), pixels);
    env.verifies().await;

    // It is known to be generated, so it can be replaced and removed.
    env.ok(&[&edit[..], &["--title", "Ed"]].concat()).await;
    env.ok(&["remove", "editor"]).await;
    assert!(env.fs.list(env.path("share/stuva/icons")).is_empty());
}

#[tokio::test]
async fn in_the_package_for_a_desktop_entry_without_one() {
    let env = Env::new().await;
    let (_, png) = icon(1);
    let entry = b"[Desktop Entry]\nName=Ed\nExec=ed\n";
    env.editor("1.0", &[(ED, entry), ("ed.png", &png)]);
    env.ok(&["install", "owner/editor"]).await;
    env.shows_packaged("ed.png", "png", &png);
    env.verifies().await;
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
                THEME,
            ]
            .iter()
            .flat_map(|dir| env.fs.list(env.path(dir)))
            .map(|path| (env.read(&path), path))
            .collect::<Vec<_>>()
        };

        let before = state();

        let _ = env.fs.fail(after, 1);
        let output = env.run(args).await;
        let _ = env.fs.fail(0, 0);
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
    let mut failures = 0;

    for after in 0.. {
        let env = Env::new().await;
        env.apps("1.0");
        env.ok(&["install", "owner/apps"]).await;

        // Which is not what is generated now, like after an update of stuva.
        let icon = env.path("share/stuva/icons/app.svg");
        let earlier = env.text(PLAIN).replace("Name=App\n", "Name=Earlier\n");
        env.put(env.path(PLAIN), &earlier);
        env.remove(&icon);

        let _ = env.fs.fail(after, 1);
        let output = env
            .run(&["entry", "edit", "apps", "app", "--title", "x"])
            .await;
        let failed = env.fs.fail(0, 0);

        if output.ok {
            // Some failures are of no consequence, like that of creating a
            // directory which is already there, so this is only done once
            // there was nothing left to fail.
            if !failed {
                env.shows_default(PLAIN, "app");
                break;
            }

            continue;
        }

        failures += 1;
        assert_eq!(env.text(PLAIN), earlier, "{after}: {output:#?}");
        assert!(!env.exists(&icon), "{after}: {output:#?}");
    }

    assert!(failures > 4, "{failures}");
}
