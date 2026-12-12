//! What is stored does not depend on where everything is, so that it can be
//! moved somewhere else.

use std::path::{Path, PathBuf};

use sqll::{Connection, OpenOptions};
use stuva::fs::{Filesystem, Kind};

use crate::fixtures::{Item, program, tar_gz};
use crate::windows::windows_program;
use crate::{Env, pairs};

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
    fn stored(&self) -> Vec<String> {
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
    fn move_to(&mut self, root: &str) {
        let from = std::mem::replace(&mut self.root, PathBuf::from(root));
        self.home = Some(self.root.clone());
        let fs: &dyn Filesystem = &self.fs;

        for path in self.fs.list(&from) {
            let to = self.root.join(path.strip_prefix(&from).unwrap());
            let metadata = fs.metadata(&path).unwrap();

            if metadata.kind == Kind::Symlink {
                fs.create_dir_all(to.parent().unwrap()).unwrap();
                fs.symlink(&fs.read_link(&path).unwrap(), &to).unwrap();
            } else {
                self.fs.put(&to, &fs.read(&path).unwrap()).unwrap();
                self.fs.set_executable(&to, metadata.executable).unwrap();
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
    env.ok(&[&["entry", "edit", "game", "game"][..], &args].concat())
        .await;

    let stored = env.stored();
    for expected in [
        "stuva://bin/tool",
        "stuva://data/man/man1/tool.1",
        "stuva://home/my files/tool-1.0.tar.gz",
        "stuva://home/wines/a b/bin/wine",
        "\"stuva://home/wines/a b/bin/wine\"",
        "\"stuva://home/saves/game\"",
        "/opt/other/bin/wine",
    ] {
        assert!(stored.iter().any(|text| text == expected), "{stored:#?}");
    }

    let shown = async |env: &Env| {
        let mut out = String::new();

        for args in [
            &["list"][..],
            &["info", "tool"],
            &["info", "game"],
            &["entry", "info", "game", "game"],
            &["wine", "list"],
            &["cache", "list"],
        ] {
            out.push_str(&env.ok(args).await.stdout);
        }

        out
    };

    let before = shown(&env).await;
    assert!(before.contains("file:///root/my%20files/tool-2.0.tar.gz"));
    assert!(before.contains("/root/wines/a b/bin/wine"), "{before}");
    assert!(before.contains("/root/saves/game"), "{before}");

    env.move_to("/home/else");
    assert_eq!(shown(&env).await, before.replace("/root", "/home/else"));
    assert_eq!(env.stored(), stored);

    // The links still are to where everything was.
    let bin = env.path("bin/tool");
    assert!(!env.exists(&bin));
    env.ok(&["use", "tool@1.0", "--force"]).await;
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
