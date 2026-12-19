//! What is stored does not depend on where everything is, so that it can be
//! moved somewhere else.

use crate::test_memory::MemoryExt;
use std::path::{Path, PathBuf};

use sqll::{Connection, OpenOptions};
use terrarium::unix::MetadataExt;
use terrarium::{Filesystem, Kind};
use xxhash_rust::xxh3::xxh3_128;

use crate::fixtures::{Item, program, tar_gz};
use crate::windows::windows_program;
use crate::{Env, Executable, icon, pairs};

/// The rows of a query which has one column of text.
fn rows(c: &Connection, sql: &str) -> Vec<String> {
    let mut stmt = c.prepare(sql).unwrap();
    let mut out = Vec::new();

    while let Some(row) = stmt.next::<String>().unwrap() {
        out.push(row);
    }

    out
}

impl Env {
    /// Every text in the database.
    pub(crate) fn stored(&self) -> Vec<String> {
        let c = OpenOptions::new()
            .uri()
            .read_only()
            .open(self.db.path())
            .unwrap();

        let columns = "SELECT format('SELECT \"%w\" FROM \"%w\" WHERE \"%w\" IS NOT NULL', c.name, t.name, c.name)
                       FROM pragma_table_list AS t, pragma_table_info(t.name) AS c
                       WHERE c.type = 'TEXT' AND t.name NOT LIKE 'sqlite_%'";

        let columns = rows(&c, columns);
        assert!(columns.len() > 20, "{columns:#?}");
        columns.iter().flat_map(|sql| rows(&c, sql)).collect()
    }

    /// Make sure that nothing in the database tells where the directories are.
    pub(crate) fn check_stored(&self, args: &[&str]) {
        let dirs = ["bin", "share", "cache", "config"].map(|dir| self.path(dir));
        let dirs = dirs.iter().chain(&self.home);
        let dirs = dirs.map(|dir| dir.to_str().unwrap()).collect::<Vec<_>>();

        for text in self.stored() {
            for dir in &dirs {
                assert!(!text.contains(dir), "{args:?} stored {text}");
            }
        }
    }

    /// Move everything to another directory, the way that copying the files and
    /// removing the old ones does.
    pub(crate) fn move_to(&mut self, root: &str) {
        let from = std::mem::replace(&mut self.root, PathBuf::from(root));
        self.home = Some(self.root.clone());
        let fs: &Filesystem = &self.fs.clone().into();

        for path in self.fs.list(&from) {
            let to = self.root.join(path.strip_prefix(&from).unwrap());
            let metadata = fs.symlink_metadata(&path).unwrap();

            if metadata.kind() == Kind::Symlink {
                fs.create_dir_all(to.parent().unwrap()).unwrap();
                fs.symlink(fs.read_link(&path).unwrap(), &to).unwrap();
            } else {
                self.fs.put(&to, &fs.read(&path).unwrap()).unwrap();
                self.fs.set_executable(&to, metadata.executable()).unwrap();
            }
        }

        fs.remove_dir_all(&from).unwrap();
    }
}

#[tokio::test]
async fn to_another_home() {
    let mut env = Env::new().await;

    for version in ["1.0", "2.0"] {
        let path = env.path(&format!("my files/tool-{version}.tar.gz"));
        let items = [
            Item::Program("tool", program(version)),
            Item::File("doc/tool.1", b".TH A 1\n"),
        ];
        env.put(&path, tar_gz(&items));
        env.ok(&["install", path.to_str().unwrap()]).await;
    }

    let path = env.path("game-1.0.tar.gz");
    env.put(
        &path,
        tar_gz(&[Item::File("game.exe", &windows_program(true, None, &[]))]),
    );
    let args = ["install", path.to_str().unwrap(), "--platform", "windows"];
    env.ok(&args).await;

    let wine = env.runnable(env.path("wines/a b/bin/wine"));
    env.ok(&["wine", "add", &wine, "--as", "mine"]).await;

    // One that is not anywhere that is moved.
    let other = env.runnable("/opt/other/bin/wine");
    env.ok(&["wine", "add", &other, "--as", "other"]).await;

    let saves = env.path("saves/game");
    let saves = saves.to_str().unwrap();
    let args = ["--wine", "mine", "--prefix", saves];
    env.ok(&[&["entry", "edit", "game"][..], &args].concat())
        .await;

    let stored = env.stored();
    for expected in [
        "stuva://bin/tool",
        "stuva://data/man/man1/tool.1",
        "stuva://home/wines/a b/bin/wine",
        "\"stuva://home/wines/a b/bin/wine\"",
        "\"stuva://home/saves/game\"",
        "/opt/other/bin/wine",
    ] {
        assert!(stored.iter().any(|text| text == expected), "{stored:#?}");
    }

    // Where something was installed from is not remembered, so it does not have
    // to be moved.
    assert!(
        !stored.iter().any(|text| text.contains("my files")),
        "{stored:#?}"
    );

    let shown = async |env: &Env| {
        let mut out = String::new();

        for args in [
            &["list"][..],
            &["info", "tool"],
            &["info", "game"],
            &["entry", "info", "game"],
            &["wine", "list"],
            &["cache", "list"],
        ] {
            out.push_str(&env.ok(args).await.stdout);
        }

        out
    };

    let before = shown(&env).await;
    assert!(before.contains("tool-2.0.tar.gz (local)"), "{before}");
    assert!(before.contains("/root/wines/a b/bin/wine"), "{before}");
    assert!(before.contains("/root/saves/game"), "{before}");

    env.move_to("/home/else");
    assert_eq!(shown(&env).await, before.replace("/root", "/home/else"));
    assert_eq!(env.stored(), stored);

    // So do programs, without anything having been corrected.
    let bin = env.path("bin/tool");
    assert_eq!(env.read(&bin), program("2.0"));
    assert_eq!(env.read(env.path("share/man/man1/tool.1")), b".TH A 1\n");
    let game = env.unpacked("game/1.0/game.exe");
    assert_eq!(Path::new(&env.finds("bin/game", "program")), game);
    assert_eq!(
        env.finds("bin/game", "chosen"),
        "/home/else/wines/a b/bin/wine"
    );
    assert_eq!(
        env.finds("bin/game", "wine_prefix"),
        "/home/else/saves/game"
    );
    assert!(!env.ok(&["verify"]).await.stderr.contains("Corrected"));
    env.ok(&["use", "tool@1.0"]).await;
    assert_eq!(env.read(&bin), program("1.0"));
    assert_eq!(env.bin(), pairs(&[("game", ""), ("tool", "tool/1.0/tool")]));

    // The same archive is the one that already is in the cache.
    let cached = env.cached();
    let path = env.path("my files/tool-2.0.tar.gz");
    env.ok(&["install", path.to_str().unwrap()]).await;
    assert_eq!(env.cached(), cached);
    assert_eq!(env.read(&bin), program("2.0"));

    env.ok(&["remove", "tool", "game"]).await;
    assert!(env.bin().is_empty());
    assert!(!env.exists(env.path("share/man/man1/tool.1")));
    assert!(!env.exists(env.unpacked("tool")));
    assert!(!env.exists(Path::new("/root")));
    assert_eq!(env.ok(&["list"]).await.stdout, "");
}

/// Has a program that is linked to, one that takes a script, and one for
/// Windows, each of which is in the menu.
async fn apps() -> Env {
    let env = Env::new().await;

    let items = [
        Item::Program("bin/app", program("1.0")),
        Item::Script("bin/script", b"#!/bin/sh\n"),
        Item::File("share/man/man1/app.1", b".TH A 1\n"),
        Item::File(
            "share/applications/app.desktop",
            b"[Desktop Entry]\nName=App\nExec=app %U\n[Desktop Action x]\nExec=app x\n",
        ),
        Item::File(
            "share/applications/script.desktop",
            b"[Desktop Entry]\nName=Script\nExec=script\nIcon=other\n",
        ),
    ];

    let path = env.path("apps-1.0.tar.gz");
    env.put(&path, tar_gz(&items));
    env.ok(&["install", path.to_str().unwrap()]).await;

    let path = env.path("game-1.0.tar.gz");
    let items = [Item::File("game.exe", &windows_program(true, None, &[]))];
    env.put(&path, tar_gz(&items));
    let path = path.to_str().unwrap();
    let args = ["install", path, "--platform", "windows", "--desktop"];
    env.ok(&args).await;
    env
}

const ENTRIES: [(&str, &str); 3] = [
    ("app", "share/applications/app.desktop"),
    ("script", "share/applications/script.desktop"),
    ("game", "share/applications/game.desktop"),
];

const OK: &str = "apps 1.0: ok\ngame 1.0: ok\n";

impl Env {
    /// Everything that is exposed, and what is in it.
    fn exposed(&self) -> Vec<(PathBuf, Option<PathBuf>, Vec<u8>)> {
        [
            "bin",
            "share/applications",
            "share/man",
            "share/stuva/icons",
        ]
        .iter()
        .flat_map(|dir| self.fs.list(self.path(dir)))
        .map(|path| {
            let data = match self.exists(&path) {
                true => self.read(&path),
                false => Vec::new(),
            };
            (path.clone(), self.fs.read_link(&path).ok(), data)
        })
        .collect()
    }

    /// Make sure that everything is like it would be if it had been installed
    /// where it is now.
    async fn is_as_generated(&self) {
        let before = self.exposed();

        for install in ["apps@1.0", "game@1.0"] {
            self.ok(&["use", install]).await.only_line();
        }

        assert_eq!(self.exposed(), before);
        let output = self.ok(&["verify"]).await;
        assert_eq!(output.stdout, OK);
        assert!(!output.stderr.contains("Corrected"), "{output:#?}");
    }

    /// Change what is recorded for something that is exposed to what is there.
    fn record(&self, path: &str) {
        let (area, dest) = path.split_once('/').unwrap();
        let area = if area == "share" { "data" } else { area };
        let data = self.read(self.path(path));

        let c = OpenOptions::new()
            .uri()
            .read_write()
            .open(self.db.path())
            .unwrap();
        let sql = "UPDATE exposed SET checksum = ? WHERE path = ?";
        let mut stmt = c.prepare(sql).unwrap();
        let checksum = xxh3_128(&data).to_be_bytes();
        stmt.execute((&checksum[..], format!("stuva://{area}/{dest}")))
            .unwrap();
        assert_eq!(c.changes(), 1);
    }

    /// Replace scripts and links with what versions of stuva up to 0.0.5 made,
    /// which had full paths in them.
    fn with_full_paths(&self) {
        for path in self.exposed().into_iter().map(|(path, ..)| path) {
            if let Some(target) = self.leads_to(&path) {
                self.remove(&path);
                self.fs.symlink(&target, &path).unwrap();
            }
        }

        let start = |name| {
            format!(
                "#!/bin/sh\n# stuva-package: {name}\n# Generated by stuva, changes are going to be lost.\n"
            )
        };

        let path = self.unpacked("apps/current/bin/script");
        let script = format!("{}exec '{}' \"$@\"\n", start("apps"), path.display());
        self.put(self.path("bin/script"), script);

        let own = self.path("share/stuva");
        let own = own.display();
        let script = format!(
            "{}program='{own}/packages/game/current/game.exe'\ngraphical=yes\nwine_prefix='{own}/prefixes/game/wine'\nproton_prefix='{own}/prefixes/game/proton'\nchosen=''\nedit='x'\n\nexec wine\n",
            start("game")
        );
        self.put(self.path("bin/game"), script);

        self.record("bin/script");
        self.record("bin/game");
    }
}

#[tokio::test]
async fn entries_are_corrected() {
    let mut env = apps().await;
    let before = env.exposed();
    env.is_as_generated().await;
    env.move_to("/home/else");

    let output = env.ok(&["verify"]).await;
    assert_eq!(output.stdout, OK);

    for expected in [
        "Corrected what apps 1.0 exposes, which was for other directories\n  changed desktop entry /home/else/share/applications/app.desktop\n",
        "\n    - Exec=/root/bin/app %U\n",
        "\n    + Exec=/home/else/bin/app %U\n",
        "\n  changed desktop entry /home/else/share/applications/script.desktop\n",
        "Corrected what game 1.0 exposes, which was for other directories\n  changed desktop entry /home/else/share/applications/game.desktop\n",
        "    - Path=/root/share/stuva/packages/game/current\n",
    ] {
        assert!(output.says(expected), "{expected}: {output:#?}");
    }

    // None of the others had to be.
    for what in ["changed link", "changed script", "changed icon"] {
        assert!(!output.stderr.contains(what), "{output:#?}");
    }

    for (name, path) in ENTRIES {
        let text = env.text(path);
        let program = env.path("bin").join(name);
        assert!(text.contains(&format!("\nExec={}", program.display())));
        assert!(!text.contains("/root"), "{text}");
    }

    env.is_as_generated().await;

    // All the way back.
    env.move_to("/root");
    env.ok(&["verify", "apps"]).await;
    assert!(env.text(ENTRIES[2].1).contains("/home/else"));
    env.ok(&["verify"]).await;
    assert_eq!(env.exposed(), before);
}

#[tokio::test]
async fn from_an_earlier_version() {
    let mut env = apps().await;
    env.with_full_paths();
    let before = env.exposed();

    // There is nothing wrong with any of it where it is.
    let output = env.ok(&["verify"]).await;
    assert_eq!(output.stdout, OK);
    assert!(!output.stderr.contains("Corrected"), "{output:#?}");
    assert_eq!(env.exposed(), before);

    env.move_to("/home/else");
    assert!(!env.exists(env.path("bin/app")));
    let output = env.ok(&["verify"]).await;
    assert_eq!(output.stdout, OK);

    for expected in [
        "  changed link /home/else/bin/app\n    - /root/share/stuva/packages/apps/current/bin/app\n    + ../share/stuva/packages/apps/current/bin/app\n",
        "  changed link /home/else/share/man/man1/app.1\n",
        "  changed script /home/else/bin/script\n",
        "  changed script /home/else/bin/game\n",
    ] {
        assert!(output.says(expected), "{expected}: {output:#?}");
    }

    assert_eq!(env.read(env.path("bin/app")), program("1.0"));
    env.is_as_generated().await;
}

/// Nothing is relative to the home directory, so all of it is corrected.
#[tokio::test]
async fn outside_of_the_home_directory() {
    let mut env = apps().await;
    env.home = None;
    env.ok(&["use", "apps@1.0"]).await;
    env.ok(&["use", "game@1.0"]).await;
    let text = env.text("bin/game");
    assert!(text.contains("\nprogram='/root/share/"), "{text}");

    env.move_to("/srv/else");
    env.home = None;
    let output = env.ok(&["verify"]).await;
    assert_eq!(output.stdout, OK);

    for (name, kind) in [("app", "link"), ("script", "script"), ("game", "script")] {
        let expected = format!("  changed {kind} /srv/else/bin/{name}\n");
        assert!(output.stderr.contains(&expected), "{output:#?}");
    }

    env.is_as_generated().await;
}

#[tokio::test]
async fn what_the_user_has_changed_is_left_alone() {
    let mut env = apps().await;
    env.with_full_paths();

    let changed = [ENTRIES[0].1, "bin/script"].map(|path| {
        let mut data = env.read(env.path(path));
        data.extend(b"# mine\n");
        env.put(env.path(path), &data);
        (path, data)
    });

    env.remove(env.path("bin/app"));
    env.fs
        .symlink(Path::new("/opt/app"), env.path("bin/app"))
        .unwrap();
    env.remove(env.path("share/man/man1/app.1"));

    env.move_to("/home/else");
    let output = env.run(&["verify"]).await;
    assert!(!output.ok);
    assert_eq!(
        output.stdout,
        "apps 1.0: changed
  replaced /home/else/bin/app
  replaced /home/else/bin/script
  replaced /home/else/share/applications/app.desktop
  missing  /home/else/share/man/man1/app.1
game 1.0: ok
"
    );

    for (path, data) in changed {
        assert_eq!(env.read(env.path(path)), data);
    }

    let target = env.fs.read_link(env.path("bin/app")).unwrap();
    assert_eq!(target, Path::new("/opt/app"));

    // The rest still is corrected.
    assert!(!env.text(ENTRIES[1].1).contains("/root"));
    assert!(!env.text(ENTRIES[2].1).contains("/root"));
}

#[tokio::test]
async fn what_can_not_be_generated() {
    let mut env = apps().await;
    let entry = "apps/current/share/applications/app.desktop";
    env.move_to("/home/else");
    env.remove(env.unpacked(entry));
    env.remove(env.unpacked(&entry.replace("current", "1.0")));

    let output = env.run(&["verify", "apps"]).await;
    assert!(!output.ok);
    assert_eq!(
        output.stdout,
        "apps 1.0: changed
  missing  share/applications/app.desktop
  stale    /home/else/share/applications/app.desktop
  stale    /home/else/share/applications/script.desktop
"
    );
}

/// What is in the package does not matter as long as nothing has been moved.
#[tokio::test]
async fn only_what_is_moved_is_corrected() {
    let mut env = apps().await;
    let source = env.unpacked("apps/current/share/applications/app.desktop");
    env.put(&source, "[Desktop Entry]\nName=Other\nExec=app\n");
    let before = env.exposed();
    let output = env.run(&["verify"]).await;
    assert!(!output.stderr.contains("Corrected"), "{output:#?}");
    assert_eq!(env.exposed(), before);

    env.move_to("/home/else");
    env.run(&["verify"]).await;
    assert!(env.text(ENTRIES[0].1).contains("Name=Other"));
}

/// It can stop after any change, and then be done again.
#[tokio::test]
async fn failing_to_correct_is_undone() {
    let mut failures = 0;

    for after in 0..40 {
        let mut env = apps().await;
        env.with_full_paths();
        env.move_to("/home/else");
        let before = env.exposed();

        let _ = env.fs.fail(after, 1);
        let output = env.run(&["verify", "apps"]).await;
        let _ = env.fs.fail(0, 0);

        if !output.ok {
            failures += 1;
            assert_eq!(env.exposed(), before, "{after}: {output:#?}");
        }

        env.ok(&["verify"]).await;
        env.is_as_generated().await;
    }

    assert!(failures > 4, "{failures}");
}

#[tokio::test]
async fn interrupted_before_it_is_recorded() {
    let mut env = apps().await;
    env.with_full_paths();
    env.move_to("/home/else");

    let paths = ["bin/script", ENTRIES[0].1, ENTRIES[1].1];
    let before = paths.map(|path| env.read(env.path(path)));
    env.ok(&["verify"]).await;
    let after = paths.map(|path| env.read(env.path(path)));

    for (path, (before, after)) in paths.iter().zip(before.iter().zip(&after)) {
        assert_ne!(before, after);
        env.put(env.path(path), before);
        env.record(path);
        env.put(env.path(path), after);
    }

    env.is_as_generated().await;
}

/// An entry that is corrected has the icon that there is by then.
#[tokio::test]
async fn icons_that_are_gone() {
    let mut env = Env::new().await;
    let path = env.path("draw-1.0.tar.gz");
    let items = [
        Item::Program("bin/draw", program("1.0")),
        Item::File("share/draw/draw.png", &icon(1).1),
        Item::File(
            "share/applications/draw.desktop",
            b"[Desktop Entry]\nName=App\nExec=draw\n",
        ),
    ];
    env.put(&path, tar_gz(&items));
    env.ok(&["install", path.to_str().unwrap()]).await;
    let before = env.path("share/stuva/icons/draw.png");
    assert!(env.exists(&before));

    env.move_to("/home/else");
    env.put(env.unpacked("draw/current/share/draw/draw.png"), b"damaged");
    let output = env.run(&["verify"]).await.stderr;
    let icon = env.path("share/stuva/icons/draw.svg");
    let expected = format!("  created icon {}\n", icon.display());
    assert!(output.contains(&expected), "{output}");
    let text = env.text("share/applications/draw.desktop");
    assert!(
        text.contains(&format!("\nIcon={}\n", icon.display())),
        "{text}"
    );
    assert!(env.exists(&icon));

    env.ok(&["remove", "draw", "--force"]).await;
    assert!(env.fs.list(env.path("share/stuva/icons")).is_empty());
}

#[tokio::test]
async fn warnings_are_told_once_when_corrected() {
    let mut env = apps().await;
    env.put(
        env.path("a.svg"),
        "<svg xmlns=\"http://www.w3.org/2000/svg\"/>\n",
    );
    env.ok(&["entry", "edit", "app", "--icon", "a.svg"]).await;

    for path in env.fs.list(env.path("share/stuva/assets/apps")) {
        env.remove(&path);
    }

    env.move_to("/home/else");

    let output = env.run(&["verify"]).await;
    assert!(output.stderr.contains("Corrected"), "{output:#?}");
    let warnings = output.warnings();
    let gone = warnings
        .iter()
        .filter(|w| w.contains("is gone or has changed"));
    assert_eq!(gone.count(), 1, "{output:#?}");
}
