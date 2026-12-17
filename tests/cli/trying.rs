//! Trying things out with `--dry-run`, which changes nothing and tells the same
//! as what then is done.

use std::path::Path;

use sqll::{OpenOptions, Value, ValueType};
use terrarium::{Filesystem, Kind};

use crate::editing::ENTRY;
use crate::fixtures::{Item, program, tar_gz, tar_xz, tar_zst, zip};
use crate::{
    ASKS_DESKTOP, ASKS_WINDOWS, Env, Executable, Output, icon, release_vodka, windows_program,
};

const NOTHING: &str = "nothing was changed, since this is a dry run";
const ONLY_CACHED: &str = "nothing was changed apart from the cache, since this is a dry run";

/// Whether this is what is told at the end of a dry run.
fn is_dry_run(note: &str) -> bool {
    [NOTHING, ONLY_CACHED].contains(&note)
}

/// Everything there is, which is a line for each file and row.
#[derive(Debug, PartialEq, Eq)]
struct Everything {
    files: Vec<String>,
    rows: Vec<String>,
}

impl Env {
    /// Look at everything, other than what is in the cache and what is recorded
    /// about that unless it is `cached`.
    fn everything(&self, cached: bool) -> Everything {
        let mut files = Vec::new();
        self.walk(Path::new("/"), &mut files);

        if !cached {
            let cache = format!("{:?}", self.path("cache"));
            let cache = cache.trim_end_matches('"');
            files.retain(|file| !file.starts_with(cache));
        }

        Everything {
            files,
            rows: self.rows(cached),
        }
    }

    fn walk(&self, dir: &Path, out: &mut Vec<String>) {
        for entry in self.fs.read_dir(dir).unwrap() {
            let path = &entry.unwrap().path();

            match self.fs.symlink_metadata(path).unwrap().kind() {
                Kind::Dir => {
                    out.push(format!("{path:?}"));
                    self.walk(path, out);
                }
                Kind::Symlink => out.push(format!("{path:?} {:?}", self.fs.read_link(path))),
                _ => {
                    let metadata = self.fs.symlink_metadata(path).unwrap();
                    let data = self.read(path);
                    out.push(format!("{path:?} {metadata:?} {data:?}"));
                }
            }
        }
    }

    fn rows(&self, cached: bool) -> Vec<String> {
        let c = OpenOptions::new()
            .uri()
            .read_only()
            .open(self.db.path())
            .unwrap();

        let mut tables = c
            .prepare(
                "SELECT name, format('SELECT * FROM \"%w\"', name) FROM pragma_table_list
                 WHERE type = 'table' AND name NOT LIKE 'sqlite_%' ORDER BY name",
            )
            .unwrap();

        let mut out = Vec::new();

        while let Some((name, select)) = tables.next::<(String, String)>().unwrap() {
            if name == "archives" && !cached {
                continue;
            }

            let mut rows = c.prepare(&select).unwrap();

            while rows.step().unwrap().is_row() {
                let mut row = name.clone();

                for column in rows.columns() {
                    let value = match rows.column_type(column) {
                        ValueType::NULL => String::from("null"),
                        _ => format!("{:?}", rows.column::<Value<'_>>(column).unwrap()),
                    };

                    row.push_str(&format!(" {value}"));
                }

                out.push(row);
            }
        }

        out
    }

    /// Only try something, and make sure that nothing is different after.
    async fn tries(&self, args: &[&str], answers: Option<&[(&str, &str)]>) -> Output {
        let is_cached = !matches!(args, ["install" | "add" | "update" | "upgrade", ..]);
        let before = self.everything(is_cached);

        let args = [args, &["--dry-run"]].concat();
        let output = self.run_with(&args, answers).await;

        let after = self.everything(is_cached);
        assert_eq!(before, after, "{args:?}: {output:#?}");

        let told = if is_cached { NOTHING } else { ONLY_CACHED };
        let notes = output.notes();
        let count = notes.iter().filter(|note| **note == told).count();
        assert_eq!(count, 1, "{output:#?}");
        output
    }

    /// Do something after having tried it, which has to tell the same.
    async fn does(&self, args: &[&str]) -> Output {
        self.does_with(args, None).await
    }

    async fn does_with(&self, args: &[&str], answers: Option<&[(&str, &str)]>) -> Output {
        let tried = self.tries(args, answers).await;
        let output = self.run_with(args, answers).await;

        assert_eq!(told(&tried), told(&output), "{args:?}");
        assert_eq!(tried.stdout, output.stdout, "{args:?}");
        assert_eq!(tried.ok, output.ok, "{args:?}");

        let notes = output.notes();
        assert!(!notes.contains(&NOTHING), "{output:#?}");
        assert!(!notes.contains(&ONLY_CACHED), "{output:#?}");

        // All of it says that it was not done.
        for note in tried.notes().into_iter().filter(|note| !is_dry_run(note)) {
            assert!(
                note.starts_with("Dry run: ") || note.starts_with("Downloaded "),
                "{tried:#?}"
            );
        }

        output
    }
}

/// What is told about something being done, which is the same whether it is
/// only tried or not. What is downloaded is only told once.
type Told = (
    Vec<String>,
    Vec<String>,
    Vec<String>,
    Vec<String>,
    Vec<String>,
);

fn told(output: &Output) -> Told {
    let notes = output.notes().into_iter();
    let notes = notes.filter(|note| !note.starts_with("Downloaded ") && !is_dry_run(note));
    let notes = notes.map(|note| note.strip_prefix("Dry run: ").unwrap_or(note));

    let owned = |texts: Vec<&str>| texts.into_iter().map(str::to_owned).collect();

    (
        output.asked.clone(),
        notes.map(str::to_owned).collect(),
        owned(output.hints()),
        output.warnings(),
        output.errors(),
    )
}

const TOOL: &[&str] = &["bin/tool", "bin/other", ENTRY];

/// What is exposed by one version is not by the next.
async fn versions() -> Env {
    let env = Env::new().await;
    env.configure("keep_versions = 10\n");
    env.tool("1.0", TOOL);
    env.ok(&["install", "owner/tool"]).await;
    env.tool("2.0", &["bin/tool", "bin/more"]);
    env.ok(&["install", "owner/tool"]).await;
    env
}

#[tokio::test]
async fn without_anything_installed() {
    let mut env = Env::new().await;
    env.unused = true;
    env.tool("1.0", TOOL);

    let output = env.tries(&["install", "owner/tool"], None).await;
    assert!(output.ok, "{output:#?}");
    assert!(
        output.told("Dry run: Installed tool 1.0 (other, tool)\n  created link /root/bin/other\n"),
        "{output:#?}"
    );
    assert!(!env.exists(env.path("share")));
    assert!(!env.exists(env.path("bin")));
    assert!(env.exists(env.path("cache")));

    for args in [
        &["remove", "tool"][..],
        &["use", "tool@1.0"],
        &["files", "keep", "tool", "a"],
        &["entry", "add", "tool", "a"],
    ] {
        let output = env.tries(args, None).await;
        assert!(!output.ok, "{output:#?}");
        let errors = output.errors();
        assert!(
            errors.iter().any(|e| e.contains("tool is not installed")),
            "{output:#?}"
        );
    }

    for args in [
        &["prune"][..],
        &["verify"],
        &["cache", "clear"],
        &["update"],
    ] {
        let output = env.tries(args, None).await;
        assert!(output.ok, "{output:#?}");
    }
}

#[tokio::test]
async fn installing() {
    let env = Env::new().await;
    env.tool("1.0", TOOL);
    env.put(env.path("bin/other"), "mine");

    let output = env.does(&["install", "owner/tool"]).await;
    let hint = "use --force to replace what exists";
    assert!(output.hints().contains(&hint), "{output:#?}");
    assert!(env.does(&["install", "owner/tool", "--force"]).await.ok);
    assert!(env.does(&["install", "owner/tool"]).await.ok);
    assert!(env.does(&["install", "owner/tool", "--stow"]).await.ok);

    let args = [
        "install",
        "owner/tool",
        "--no-stow",
        "--entry",
        "o=bin/other",
    ];
    assert!(env.does(&args).await.ok);
    assert!(env.does(&["install", "owner/tool", "--force"]).await.ok);

    for current in ["copy", "symlink", "hardlink"] {
        let args = ["install", "owner/tool", "--current", current];
        assert!(env.does(&args).await.ok);
    }
}

#[tokio::test]
async fn answering() {
    let env = Env::new().await;
    release_vodka(&env, "1.0", 1);
    let args = ["install", "owner/vodka"];
    let answers = [(ASKS_WINDOWS, "y"), (ASKS_DESKTOP, "y")];
    let output = env.tries(&args, Some(&answers)).await;
    assert_eq!(output.asked, [ASKS_WINDOWS, ASKS_DESKTOP]);
    assert!(output.told("Dry run: Installed vodka 1.0"), "{output:#?}");
    let output = env.does_with(&args, Some(&[(ASKS_WINDOWS, "n")])).await;
    assert_eq!(output.asked, [ASKS_WINDOWS]);
}

#[tokio::test]
async fn updating() {
    let env = versions().await;
    env.ok(&["files", "keep", "tool", "saves"]).await;
    env.put(env.package("tool/2.0/saves/a"), "a");
    env.put(env.package("tool/2.0/left"), "behind");
    env.tool("3.0", TOOL);
    env.configure("keep_versions = 1\nkeep_archives = 0\n");

    let output = env.does(&["update"]).await;
    assert!(output.ok, "{output:#?}");

    for expected in ["kept saves/ (1 file) from 2.0", "Freed "] {
        assert!(output.says(expected), "{expected}: {output:#?}");
    }

    for expected in ["Installed tool 3.0, up from 2.0", "Removed tool 1.0\n"] {
        assert!(output.told(expected), "{expected}: {output:#?}");
    }

    let warnings = output.warnings();
    let expected = "tool 2.0 has changed since it was installed";
    assert!(warnings.iter().any(|w| w.contains(expected)), "{output:#?}");

    assert!(env.does(&["update"]).await.ok);
}

#[tokio::test]
async fn switching() {
    let env = versions().await;
    env.ok(&["files", "keep", "tool", "saves"]).await;
    env.put(env.package("tool/2.0/saves/a"), "a");
    env.put(env.path("bin/other"), "mine");

    // Not even what programs have saved is touched if something is in the way.
    let before = env.everything(true);
    let output = env.does(&["use", "tool@1.0"]).await;
    let errors = output.errors();
    assert!(
        errors.iter().any(|e| e.contains("/root/bin/other exists")),
        "{output:#?}"
    );
    assert_eq!(env.everything(true), before);

    let output = env.does(&["use", "tool@1.0", "--force"]).await;
    assert!(output.ok, "{output:#?}");
    assert!(output.says("kept saves/ (1 file) from 2.0"), "{output:#?}");
    assert!(output.says("version: 2.0 -> 1.0"), "{output:#?}");
    assert_eq!(env.read(env.package("tool/1.0/saves/a")), b"a");
}

#[tokio::test]
async fn entrypoints() {
    let env = versions().await;
    env.put(env.path("icon.png"), icon(1).1);

    let args = [
        "entry",
        "add",
        "tool",
        "bin/more",
        "--as",
        "m",
        "--desktop",
        "--icon",
        "icon.png",
    ];
    let output = env.does(&args).await;
    assert!(output.ok, "{output:#?}");
    assert!(output.says("icon of m: default -> "), "{output:#?}");

    for args in [
        &["entry", "edit", "tool", "m", "--title", "More"][..],
        &["entry", "edit", "tool", "tool", "--as", "t"],
        &["entry", "edit", "tool", "t", "--reset"],
        &["entry", "remove", "tool", "tool"],
        &["entry", "remove", "tool", "m"],
    ] {
        let output = env.does(args).await;
        assert!(output.ok, "{output:#?}");
    }
}

#[tokio::test]
async fn files() {
    let env = versions().await;
    env.put(env.unpacked("tool/1.0/saves/a"), "a");
    env.put(env.package("tool/2.0/log"), "log");

    for args in [
        &["files", "keep", "tool", "saves"][..],
        &["files", "ignore", "tool", "log"],
        &["files", "forget", "tool", "log"],
    ] {
        let output = env.does(args).await;
        assert!(output.ok, "{output:#?}");
    }

    assert_eq!(env.read(env.package("tool/2.0/saves/a")), b"a");
    assert!(!env.exists(env.unpacked("tool/1.0/saves/a")));
}

#[tokio::test]
async fn classifying() {
    let env = versions().await;

    for args in [
        &["classify", "tool", "bin/more", "--as", "none"][..],
        &["classify", "tool", "bin/more", "--reset"],
    ] {
        let output = env.does(args).await;
        assert!(output.ok, "{output:#?}");
        assert!(output.says("link /root/bin/more"), "{output:#?}");
    }
}

#[tokio::test]
async fn removing() {
    let env = versions().await;
    release_vodka(&env, "1.0", 1);
    env.ok(&[
        "install",
        "owner/vodka",
        "--platform",
        "windows",
        "--desktop",
    ])
    .await;
    let prefix = env.path("share/stuva/prefixes/vodka/wine/drive_c/save");
    env.put(&prefix, "save");
    env.put(env.path("icon.png"), icon(1).1);
    env.ok(&["entry", "edit", "vodka", "vodka", "--icon", "icon.png"])
        .await;

    env.put(env.unpacked("tool/1.0/bin/tool"), "changed");
    let output = env.does(&["remove", "tool"]).await;
    assert!(!output.ok, "{output:#?}");
    assert!(env.does(&["remove", "tool", "--force"]).await.ok);

    let output = env.does(&["remove", "vodka"]).await;
    assert!(output.ok, "{output:#?}");
    assert!(!env.exists(&prefix));

    for expected in [
        "Removed vodka 1.0 and its Wine prefix in /root/share/stuva/prefixes/vodka\n",
        "  removed script /root/bin/vodka\n",
        "  removed desktop entry /root/share/applications/vodka-launcher.desktop\n",
        "  removed icon /root/share/stuva/",
        "  removed directory /root/share/stuva/packages/vodka/1.0\n",
    ] {
        assert!(output.says(expected), "{expected}: {output:#?}");
    }
}

#[tokio::test]
async fn pruning() {
    let env = versions().await;
    env.configure("keep_versions = 1\nkeep_archives = 0\n");
    let output = env.does(&["prune"]).await;
    assert!(output.told("Removed tool 1.0\n"), "{output:#?}");
    assert!(output.told("Removed 1 file ("), "{output:#?}");
    assert_eq!(env.cached().len(), 1);

    let output = env.does(&["cache", "clear"]).await;
    assert!(
        output.says(" from the cache\n  removed file /root/cache/stuva/archives/"),
        "{output:#?}"
    );
    assert!(env.cached().is_empty());
}

#[tokio::test]
async fn verifying() {
    let mut env = versions().await;
    release_vodka(&env, "1.0", 1);
    env.ok(&[
        "install",
        "owner/vodka",
        "--platform",
        "windows",
        "--desktop",
    ])
    .await;
    env.move_to("/home/else");
    env.remove(env.package("tool/2.0/bin/more"));

    let output = env.does(&["verify"]).await;
    assert!(
        output.told("Corrected what vodka 1.0 exposes"),
        "{output:#?}"
    );
    assert!(output.stdout.contains("tool 2.0: changed\n"), "{output:#?}");
    assert!(output.stdout.contains("vodka 1.0: ok\n"), "{output:#?}");
}

#[tokio::test]
async fn wine() {
    let env = Env::new().await;
    let wine = env.path("opt/wine-11/bin/wine");
    env.put(&wine, "#!/bin/sh\n");
    env.fs.set_executable(&wine, true).unwrap();
    assert!(env.does(&["wine", "add", wine.to_str().unwrap()]).await.ok);
    assert!(env.does(&["wine", "remove", "wine-11"]).await.ok);
}

/// What is too large to hold on to is read from the archive once it is needed.
#[tokio::test]
async fn large_files() {
    let padding = "# nothing\n".repeat(200_000);
    let entry = format!("[Desktop Entry]\nName=Tool\nExec=tool\nType=Application\n{padding}");
    let image = [0, 0, 1, 0].repeat(500_000);
    let launcher = windows_program(true, Some("Tool"), &[(32, &icon(1).1)]);
    let launcher = [launcher, image].concat();

    let items = [
        Item::Program("tool-1.0/tool", program("1.0")),
        Item::File("tool-1.0/share/applications/tool.desktop", entry.as_bytes()),
        Item::File("tool-1.0/launcher.exe", &launcher),
    ];

    for (extension, data) in [
        ("tar.gz", tar_gz(&items)),
        ("tar.xz", tar_xz(&items)),
        ("tar.zst", tar_zst(&items)),
        ("zip", zip(&items)),
    ] {
        let env = Env::new().await;
        let path = env.path(&format!("tool-1.0.{extension}"));
        env.put(&path, data);
        let path = path.to_str().unwrap();

        let output = env
            .does(&["install", path, "--entry", "launcher.exe"])
            .await;
        assert!(output.ok, "{output:#?}");
        assert!(output.says("created desktop entry"), "{output:#?}");
    }
}

#[tokio::test]
async fn assets() {
    let env = versions().await;
    env.put(env.path("a.png"), icon(1).1);
    env.put(env.path("b.png"), icon(2).1);

    for (args, is_ok) in [
        (&["asset", "add", "a.png"][..], true),
        (&["asset", "add", "b.png", "--as", "a"], false),
        (
            &["entry", "edit", "tool", "tool", "--desktop", "--icon", "a"],
            true,
        ),
        (&["asset", "edit", "a", "--as", "b"], true),
        (&["asset", "edit", "b", "--path", "b.png"], true),
        (&["asset", "rm", "b"], false),
        (&["asset", "rm", "b", "--force"], true),
    ] {
        let output = env.does(args).await;
        assert_eq!(output.ok, is_ok, "{args:?}: {output:#?}");
    }
}

#[test]
fn only_for_what_changes_something() {
    for args in [
        &["list", "--dry-run"][..],
        &["cache", "list", "--dry-run"],
        &["asset", "list", "--dry-run"],
        &["asset", "info", "a", "--dry-run"],
        &["inspect", "tool", "--dry-run"],
        &["self-update", "--dry-run"],
    ] {
        let args = ["stuva"].iter().chain(args);
        assert!(<stuva::Opts as clap::Parser>::try_parse_from(args).is_err());
    }
}

#[tokio::test]
async fn failing_to_remove_puts_it_back() {
    let mut failures = 0;

    for after in 0..20 {
        let env = versions().await;
        let before = env.bin();
        let _ = env.fs.fail(after, 1);
        let output = env.run(&["remove", "tool@2.0"]).await;
        let _ = env.fs.fail(0, 0);

        // It is gone if only what was unpacked is left behind.
        let listed = env.ok(&["list"]).await.stdout;

        if !output.ok && listed.contains("  2.0  ") {
            failures += 1;
            assert_eq!(env.bin(), before, "{after}: {output:#?}");
            assert!(env.does(&["remove", "tool@2.0"]).await.ok);
        }
    }

    assert!(failures > 1, "{failures}");
}
