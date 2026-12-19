//! What is added or changed in a package after it has been installed, such as
//! by programs that save next to themselves.

use crate::test_memory::MemoryExt;
use std::path::Path;

use crate::fixtures::{Item, program, tar_gz, target};
use crate::server::Asset;
use crate::{Env, Executable, Way, pairs};

/// Every way to have what is in use that there is a difference between.
macro_rules! ways {
    ($tests:tt: $($way:ident($current:expr, $replaces:literal, $basic:literal),)*) => {
        $(
            mod $way {
                use crate::Way;

                const WAY: Way = Way {
                    current: $current,
                    replaces: $replaces,
                    basic: $basic,
                };

                ways!(@tests $tests);
            }
        )*
    };
    (@tests { $($name:ident,)* }) => {
        $(
            #[tokio::test]
            async fn $name() {
                super::$name(WAY).await;
            }
        )*
    };
}

/// Run each of these in every way.
macro_rules! in_every_way {
    ($($name:ident,)*) => {
        ways!({ $($name,)* }:
            linked(None, false, false),
            linked_and_replaced(None, true, false),
            without_links(Some("hardlink"), false, true),
            copied(Some("copy"), false, false),
            copied_and_replaced(Some("copy"), true, false),
            symlinked(Some("symlink"), true, false),
        );
    };
}

in_every_way!(
    kept_along_with_the_version_in_use,
    warned_about_when_left_behind,
    limits_what_is_warned_about,
    both_are_there_if_there_are_two,
    changed_by_both,
    removing_the_only_copy,
    removing_every_version_or_none,
    undecided_in_one_version_holds_up_the_others,
    shows_what_was_decided,
    links_are_kept_as_they_are,
    what_is_in_the_way_changes_nothing,
    failing_to_update_loses_nothing,
    failing_to_switch_loses_nothing,
    failing_to_install_another_version_loses_nothing,
    failing_to_bring_along_loses_nothing,
    failing_to_replace_loses_nothing,
    interrupted_replacements_are_put_back,
    entrypoints_on_what_is_kept,
    entrypoints_on_links_that_are_kept,
    entrypoints_that_are_read_once_they_are_carried_over,
    entrypoints_on_what_is_the_same_again,
    failing_to_carry_over_an_entrypoint,
    conflicts_do_not_move_what_is_kept,
);

/// What each version comes with, other than the program.
const COMMON: &[(&str, &str)] = &[("app.ini", "default"), ("data/info", "info")];

impl Env {
    /// Release a version of something that comes with the given files.
    fn release_app(&self, version: &str, files: &[(&str, &str)]) {
        let program = program(version);
        let mut items = vec![Item::Program("app", program)];

        items.extend(
            files
                .iter()
                .map(|(path, text)| Item::File(path, text.as_bytes())),
        );

        let name = format!("app-{version}-{}.tar.gz", target());
        let asset = Asset::new(&name, tar_gz(&items));
        self.server.release("owner/app", version, vec![asset]);
    }

    async fn install_app(&self) {
        self.release_app("1.0", COMMON);
        self.ok(&["install", "owner/app"]).await;
        self.release_app("2.0", COMMON);
    }

    /// Save something like the program in a version would.
    fn save(&self, path: &str, text: &str) {
        self.put(self.package(&format!("app/{path}")), text);
    }

    fn content(&self, path: &str) -> Option<String> {
        let path = self.package(&format!("app/{path}"));
        self.fs.symlink_metadata(&path).ok()?;
        Some(String::from_utf8(self.read(path)).unwrap())
    }

    async fn verified(&self) -> String {
        self.run(&["verify"]).await.stdout
    }
}

async fn kept_along_with_the_version_in_use(way: Way) {
    let env = Env::with(way).await;
    env.install_app().await;

    let output = env
        .ok(&["files", "keep", "app", "mods/", "./saves", "*.cfg"])
        .await;
    assert!(
        output.told("Keeping mods, saves, *.cfg in app\n"),
        "{output:#?}"
    );

    env.save("1.0/mods/a.dll", "a");
    env.save("1.0/mods/sub/b.dll", "b");
    env.save("1.0/User.CFG", "1");
    let expected = "app 1.0: ok\n  kept     User.CFG\n  kept     mods/ (2 files)\n";
    assert_eq!(env.ok(&["verify"]).await.stdout, expected);

    let output = env.ok(&["update"]).await;
    let expected = "app: kept User.CFG, mods/ (2 files) from 1.0";
    assert!(output.notes().contains(&expected), "{output:#?}");
    assert!(!output.stderr.contains("were added"), "{output:#?}");

    // There only is one of each, so there is nothing left to hold it up.
    let in_two = "app 1.0: ok\napp 2.0: ok\n  kept     User.CFG\n  kept     mods/ (2 files)\n";
    assert_eq!(env.ok(&["verify"]).await.stdout, in_two);
    assert_eq!(env.content("1.0/User.CFG"), None);
    assert_eq!(env.content("2.0/mods/sub/b.dll").as_deref(), Some("b"));

    // What is done to them follows as well, in either direction.
    env.save("2.0/User.CFG", "2");
    env.remove(env.package("app/2.0/mods/a.dll"));

    for args in [
        &["use", "app@1.0"][..],
        &["install", "owner/app@2.0"],
        &["install", "owner/app@1.0", "--entry", "again=app"],
    ] {
        let output = env.ok(args).await;
        assert!(
            output
                .stderr
                .contains("app: kept User.CFG, mods/ (1 file) from")
        );
    }

    assert_eq!(env.content("1.0/User.CFG").as_deref(), Some("2"));
    assert_eq!(env.content("1.0/mods/a.dll"), None);
    assert_eq!(env.content("1.0/mods/sub/b.dll").as_deref(), Some("b"));
    assert_eq!(env.content("2.0/User.CFG"), None);

    // Nor do they get lost when the version is replaced.
    env.ok(&["install", "owner/app@1.0", "--force"]).await;
    assert_eq!(env.content("1.0/User.CFG").as_deref(), Some("2"));

    env.configure("keep_versions = 1\n");
    env.ok(&["prune"]).await;
    assert_eq!(env.versions("app").await, ["1.0"]);
}

async fn warned_about_when_left_behind(way: Way) {
    let env = Env::with(way).await;
    env.install_app().await;
    env.save("1.0/app.ini", "mine");
    env.save("1.0/data/my file", "x");

    for i in 0..5 {
        env.save(&format!("1.0/logs/{i}"), "log");
    }

    let output = env.ok(&["update"]).await;
    let expected = "app: these were added or changed in 1.0, and are not in 2.0: app.ini, data/my file, logs/ (5 files)";
    assert!(
        output.warnings().iter().any(|w| w == expected),
        "{output:#?}"
    );
    let expected = [
        "use `stuva files keep app app.ini 'data/my file' logs` to bring them along, or `stuva files ignore app app.ini 'data/my file' logs` if they do not matter",
        "use `stuva files edit app` to choose for each of them",
    ];
    assert!(
        output.hints().windows(2).any(|w| w == expected),
        "{output:#?}"
    );

    assert!(env.bin().contains(&pairs(&[("app", "app/2.0/app")])[0]));
    assert_eq!(env.content("1.0/app.ini").as_deref(), Some("mine"));

    // None of it is removed without having been decided about.
    env.configure("keep_versions = 1\n");
    let output = env.fails(&["prune"], "app 1.0 has changed").await;
    for expected in [
        "app.ini (modified)",
        "data/my file (added)",
        "`stuva files keep app app.ini 'data/my file' logs`",
        "`stuva files ignore app app.ini 'data/my file' logs`",
    ] {
        assert!(output.stderr.contains(expected), "{output:#?}");
    }
    env.fails(&["remove", "app@1.0"], "app 1.0 has changed")
        .await;

    // Which is fine to do afterwards.
    env.ok(&["files", "ignore", "app", "logs"]).await;
    let output = env
        .ok(&["files", "keep", "app", "app.ini", "data/my file"])
        .await;
    let expected = "app: moved app.ini, data/my file from 1.0 to 2.0";
    assert!(output.stderr.contains(expected), "{output:#?}");
    assert_eq!(env.content("2.0/app.ini").as_deref(), Some("mine"));
    assert_eq!(env.content("2.0/data/my file").as_deref(), Some("x"));

    let expected = "app 1.0: ok\n  ignored  logs/ (5 files)\napp 2.0: ok\n  kept     app.ini\n  kept     data/my file\n";
    assert_eq!(env.ok(&["verify"]).await.stdout, expected);

    // What is ignored goes away along with the version.
    env.ok(&["prune"]).await;
    assert!(!env.exists(env.package("app/1.0")));

    env.save("2.0/logs/1", "log");
    env.release_app("3.0", COMMON);
    let output = env.ok(&["update"]).await;
    assert!(!output.stderr.contains("were added"), "{output:#?}");
    assert_eq!(env.versions("app").await, ["3.0"]);
}

async fn limits_what_is_warned_about(way: Way) {
    let env = Env::with(way).await;
    env.install_app().await;

    for i in 10..30 {
        env.save(&format!("1.0/d{i}/file"), "x");
    }

    let output = env.ok(&["update"]).await;
    assert!(output.stderr.contains("d19/ (1 file)"), "{output:#?}");
    assert!(!output.stderr.contains("d20"), "{output:#?}");
    let expected = " and 10 more\n";
    assert!(output.stderr.contains(expected), "{output:#?}");
}

async fn both_are_there_if_there_are_two(way: Way) {
    let env = Env::with(way).await;
    env.install_app().await;
    env.save("1.0/notes", "from 1");
    env.ok(&["update"]).await;
    env.save("2.0/notes", "from 2");

    // Keeping it once it has been left behind replaces nothing.
    let output = env.ok(&["files", "keep", "app", "notes"]).await;
    let expected = "notes was left in 1.0, since there is another one in 2.0";
    assert!(output.stderr.contains(expected), "{output:#?}");
    assert_eq!(env.content("1.0/notes").as_deref(), Some("from 1"));
    assert_eq!(env.content("2.0/notes").as_deref(), Some("from 2"));

    // This still is the only copy of that one.
    env.fails(
        &["remove", "app@1.0"],
        "what is kept is not the same as in 2.0",
    )
    .await;

    // What is in use is what stays in use.
    let output = env.ok(&["use", "app@1.0"]).await;
    let expected = "another one which was there already is in notes.stuva-other";
    assert!(output.stderr.contains(expected), "{output:#?}");
    assert_eq!(env.content("1.0/notes").as_deref(), Some("from 2"));
    assert_eq!(
        env.content("1.0/notes.stuva-other").as_deref(),
        Some("from 1")
    );
    assert_eq!(env.content("2.0/notes"), None);
    assert!(env.verified().await.contains("added    notes.stuva-other"));

    // The same goes for replacing a version that is not in use.
    env.save("2.0/notes", "late");
    let output = env.ok(&["install", "owner/app@2.0", "--force"]).await;
    assert!(output.stderr.contains("which is in notes.stuva-other"));
    assert_eq!(env.content("2.0/notes").as_deref(), Some("from 2"));
    assert_eq!(
        env.content("2.0/notes.stuva-other").as_deref(),
        Some("late")
    );

    // If they are the same there is nothing to tell apart.
    env.ok(&["use", "app@1.0"]).await;
    env.save("2.0/notes", "from 2");
    env.save("2.0/notes.stuva-other", "x");
    env.ok(&["files", "ignore", "app", "*.stuva-other"]).await;
    env.ok(&["remove", "app@2.0"]).await;
    assert_eq!(env.content("1.0/notes").as_deref(), Some("from 2"));
}

async fn changed_by_both(way: Way) {
    let env = Env::with(way).await;
    env.install_app().await;
    env.ok(&["files", "keep", "app", "app.ini"]).await;

    // Nobody has changed it, so it is up to each version.
    env.release_app("2.0", &[("app.ini", "second")]);
    env.ok(&["update"]).await;
    assert_eq!(env.content("1.0/app.ini").as_deref(), Some("default"));
    assert_eq!(env.content("2.0/app.ini").as_deref(), Some("second"));

    env.save("2.0/app.ini", "mine");
    env.release_app("3.0", &[("app.ini", "third")]);
    env.configure("keep_versions = 5\n");
    let output = env.ok(&["update"]).await;
    let expected = "app.ini is the one that was kept, and the one which came with this version is in app.ini.stuva-default";
    assert!(output.stderr.contains(expected), "{output:#?}");
    assert_eq!(env.content("3.0/app.ini").as_deref(), Some("mine"));
    let default = env.content("3.0/app.ini.stuva-default");
    assert_eq!(default.as_deref(), Some("third"));

    let expected = "app 1.0: ok\napp 2.0: ok\napp 3.0: ok\n  kept     app.ini\n";
    assert_eq!(env.ok(&["verify"]).await.stdout, expected);

    // It gets its name back once there is nothing in place of it.
    env.ok(&["use", "app@2.0"]).await;
    assert_eq!(env.content("2.0/app.ini").as_deref(), Some("mine"));
    assert_eq!(env.content("3.0/app.ini").as_deref(), Some("third"));
    assert_eq!(env.content("3.0/app.ini.stuva-default"), None);

    // There is nothing to tell if only one of them has changed it.
    env.release_app("4.0", &[("app.ini", "second")]);
    let output = env.ok(&["update"]).await;
    assert!(!output.stderr.contains("stuva-default"), "{output:#?}");
    assert_eq!(env.content("4.0/app.ini").as_deref(), Some("mine"));

    // Going back to what it was is not something to keep, but it still has to
    // be in the version that it was moved out of.
    env.save("4.0/app.ini", "second");
    env.ok(&["use", "app@2.0"]).await;
    assert_eq!(env.content("2.0/app.ini").as_deref(), Some("second"));
    env.save("2.0/app.ini", "edited");
    assert_eq!(env.content("4.0/app.ini").as_deref(), Some("second"));
}

async fn removing_the_only_copy(way: Way) {
    let env = Env::with(way).await;
    env.install_app().await;
    env.ok(&["files", "keep", "app", "notes"]).await;
    env.ok(&["update"]).await;
    env.save("2.0/notes", "x");

    let output = env
        .fails_hinting(
            &["remove", "app@2.0"],
            "this is the only copy of what is kept",
            &["use `stuva use app@1.0` first to move what is kept there"],
        )
        .await;
    assert!(output.stderr.contains("notes (added, kept)"));

    env.ok(&["use", "app@1.0"]).await;
    env.ok(&["remove", "app@2.0"]).await;

    env.fails(&["remove", "app"], "this is the only copy of what is kept")
        .await;
    assert_eq!(env.content("1.0/notes").as_deref(), Some("x"));

    env.ok(&["remove", "app", "--force"]).await;
    assert!(!env.exists(env.package("app")));

    // What was decided is forgotten along with the rest of the package.
    env.ok(&["install", "owner/app"]).await;
    let output = env.ok(&["info", "app"]).await;
    assert!(!output.stdout.contains("keeps"), "{output:#?}");
}

async fn removing_every_version_or_none(way: Way) {
    let env = Env::with(way).await;
    env.install_app().await;
    env.ok(&["files", "keep", "app", "notes"]).await;
    env.ok(&["update"]).await;
    env.release_app("3.0", COMMON);
    env.ok(&["install", "owner/app"]).await;
    env.ok(&["use", "app@2.0"]).await;
    env.save("2.0/notes", "x");
    let all = ["1.0", "2.0", "3.0"];

    // There is nowhere to move it to if every version is to be removed.
    let output = env
        .fails(
            &["remove", "app"],
            "\nthis is the only copy of what is kept\n",
        )
        .await;
    assert!(!output.stderr.contains("stuva use"), "{output:#?}");
    assert!(!output.stderr.contains("Removed"), "{output:#?}");
    for version in ["1.0", "3.0"] {
        let expected = format!("app {version} was left as it is, since 2.0 can't be removed");
        assert!(output.notes().contains(&expected.as_str()), "{output:#?}");
    }
    assert_eq!(env.versions("app").await, all);
    assert!(env.bin().contains(&pairs(&[("app", "app/2.0/app")])[0]));

    // Only what stays is suggested, in whichever order they are named. The last
    // one to have been in use is 3.0.
    for (args, other) in [
        (["remove", "app@2.0", "app@3.0"], "1.0"),
        (["remove", "app@3.0", "app@2.0"], "1.0"),
        (["remove", "app@1.0", "app@2.0"], "3.0"),
    ] {
        let expected = format!("use `stuva use app@{other}` first to move what is kept there");
        let output = env.fails_hinting(&args, "", &[&expected]).await;
        assert!(!output.stderr.contains("Removed"), "{output:#?}");
        assert_eq!(env.versions("app").await, all);
    }

    // Which is something that works.
    env.ok(&["use", "app@3.0"]).await;
    env.ok(&["remove", "app@1.0", "app@2.0"]).await;
    assert_eq!(env.versions("app").await, ["3.0"]);
    assert_eq!(env.content("3.0/notes").as_deref(), Some("x"));
}

async fn undecided_in_one_version_holds_up_the_others(way: Way) {
    let env = Env::with(way).await;
    env.install_app().await;
    env.save("1.0/log", "x");
    env.ok(&["update"]).await;
    env.install_versions("tool", &["1.0", "2.0"]).await;

    // Each package is on its own.
    for args in [
        &["remove", "app", "tool"][..],
        &["remove", "tool@1.0", "app@2.0", "tool@2.0", "app@1.0"],
    ] {
        let output = env.fails(args, "app 1.0 has changed").await;
        let errors = output.errors();
        assert!(
            errors.iter().any(|e| e.contains("log (added)")),
            "{output:#?}"
        );
        let hints = output.hints();
        let ignore = "`stuva files ignore app log`";
        assert!(hints.iter().any(|h| h.contains(ignore)), "{output:#?}");
        let edit = "use `stuva files edit app` to choose";
        assert!(hints.iter().any(|h| h.starts_with(edit)), "{output:#?}");
        let left = "app 2.0 was left as it is, since 1.0 can't be removed";
        assert!(output.notes().contains(&left), "{output:#?}");
        assert!(output.told("Removed tool 1.0"), "{output:#?}");
        assert!(output.told("Removed tool 2.0"), "{output:#?}");
        assert!(!output.stderr.contains("Removed app"), "{output:#?}");
        assert!(!output.stderr.contains("still installed"), "{output:#?}");
        assert_eq!(env.versions("app").await, ["1.0", "2.0"]);
        assert!(!env.exists(env.package("tool")));
        env.install_versions("tool", &["1.0", "2.0"]).await;
    }

    // Every one that is refused is told about.
    env.save("2.0/log", "y");
    let output = env.fails(&["remove", "app"], "app 1.0 has changed").await;
    assert!(output.stderr.contains("app 2.0 has changed"));
    assert!(!output.stderr.contains("left as it is"), "{output:#?}");

    let output = env.ok(&["remove", "app", "--force"]).await;
    assert!(output.stderr.contains("Removed app 1.0"), "{output:#?}");
    assert!(output.stderr.contains("Removed app 2.0"), "{output:#?}");
    assert!(!env.exists(env.package("app")));
    assert_eq!(env.versions("tool").await, ["1.0", "2.0"]);
}

async fn shows_what_was_decided(way: Way) {
    let env = Env::with(way).await;
    env.install_app().await;
    env.save("1.0/a/1", "1");
    env.save("1.0/b", "2");
    env.save("1.0/c", "3");
    env.remove(env.package("app/1.0/data/info"));
    env.ok(&["files", "keep", "app", "a"]).await;
    env.ok(&["files", "ignore", "app", "b", "d"]).await;

    let output = env.ok(&["files", "list", "app"]).await;
    assert_eq!(
        output.stdout,
        "app  1.0  kept       added    a/1\napp  1.0  ignored    added    b\napp  1.0  undecided  added    c\napp  1.0  undecided  missing  data/info\n"
    );

    let output = env.ok(&["info", "app"]).await;
    for expected in [
        "  keeps     a\n  ignores   b, d\n",
        "    kept      a/ (1 file)\n    ignored   b\n    undecided c\n",
    ] {
        assert!(output.stdout.contains(expected), "{output:#?}");
    }

    let expected = "app 1.0: changed\n  added    c\n  missing  data/info\n  kept     a/ (1 file)\n  ignored  b\n";
    assert_eq!(env.verified().await, expected);

    // The last thing that was said is what counts.
    env.ok(&["files", "keep", "app", "b"]).await;
    env.ok(&["files", "forget", "app", "a", "d"]).await;
    let output = env.ok(&["info", "app"]).await;
    assert!(output.stdout.contains("  keeps     b\n"), "{output:#?}");
    assert!(!output.stdout.contains("ignores"), "{output:#?}");

    env.fails(&["files", "forget", "app", "a"], "neither kept nor ignored")
        .await;

    for path in ["../x", "/x", ".", ""] {
        env.fails(&["files", "keep", "app", path], "inside of app")
            .await;
    }

    env.fails(&["files", "keep", "app@1.0", "a"], "every version of app")
        .await;
    env.fails(&["files", "keep", "other", "a"], "other is not installed")
        .await;
}

async fn links_are_kept_as_they_are(way: Way) {
    let env = Env::with(way).await;
    env.install_app().await;
    env.ok(&["files", "keep", "app", "mods", "gone"]).await;
    env.put(env.path("elsewhere/a"), "a");

    let link = |path: &str, target: &str| {
        let path = env.package(&format!("app/1.0/{path}"));
        env.fs.symlink(Path::new(target), &path).unwrap();
    };
    link("mods", "/root/elsewhere");
    link("gone", "nothing");

    env.ok(&["update"]).await;
    assert_eq!(env.content("2.0/mods/a").as_deref(), Some("a"));
    let target = env.fs.read_link(env.package("app/2.0/gone")).unwrap();
    assert_eq!(target, Path::new("nothing"));
    assert!(env.fs.read_link(env.package("app/1.0/mods")).is_err());
    assert_eq!(env.read(env.path("elsewhere/a")), b"a");
}

async fn what_is_in_the_way_changes_nothing(way: Way) {
    let env = Env::with(way).await;
    env.install_app().await;
    env.ok(&["files", "keep", "app", "mods", "file"]).await;
    env.save("1.0/mods/a", "a");

    // A file where there has to be a directory.
    env.release_app("2.0", &[("mods", "not a directory")]);
    env.fails(&["update"], "is not a directory").await;
    assert_eq!(env.versions("app").await, ["1.0"]);
    assert_eq!(env.content("1.0/mods/a").as_deref(), Some("a"));

    // And the other way around.
    env.remove(env.package("app/1.0/mods/a"));
    env.save("1.0/file", "a");
    env.release_app("2.0", &[("file/a", "a")]);
    env.fails(&["update"], "there is a directory at").await;
    assert_eq!(env.content("1.0/file").as_deref(), Some("a"));
    assert!(!env.exists(env.package("app/2.0")));
}

/// Everything that the user has, and that has to be there no matter what.
const PRECIOUS: &[(&str, &str)] = &[
    ("app.ini", "mine"),
    ("mods/a", "a"),
    ("mods/b", "b"),
    ("notes", "undecided"),
];

/// Fail every change that is made by a command, one at a time along with
/// however many come after it. What the user has must always be there, and
/// what is kept has to be in the version that is in use.
async fn failing(way: Way, args: &[&str], times: usize) {
    let mut failed = 0;

    for after in 0.. {
        let env = Env::with(way).await;
        env.configure("keep_versions = 5\n");
        env.release_app("1.0", COMMON);
        env.ok(&["install", "owner/app"]).await;
        env.release_app("2.0", &[("app.ini", "other")]);
        env.ok(&["update"]).await;

        if args != ["use", "app@2.0"] && args[0] != "install" {
            env.ok(&["remove", "app@2.0"]).await;
        }

        env.ok(&["install", "owner/app@1.0", "--force"]).await;

        for (path, text) in PRECIOUS {
            env.save(&format!("1.0/{path}"), text);
        }

        if args[0] == "files" {
            env.ok(&["update"]).await;
        } else {
            env.ok(&["files", "keep", "app", "app.ini", "mods"]).await;
        }

        let _ = env.fs.fail(after, times);
        let output = env.run(args).await;
        let any = env.fs.fail(0, 0);

        // Cleans up after it like any other command would.
        env.ok(&["inspect", "owner/app@1.0"]).await;

        let installed = env.ok(&["list"]).await.stdout;
        let active = installed
            .lines()
            .find_map(|line| line.strip_prefix("*  app  "))
            .unwrap()
            .split(' ')
            .next()
            .unwrap()
            .to_owned();

        for (path, text) in PRECIOUS {
            let there =
                |version| env.content(&format!("{version}/{path}")).as_deref() == Some(*text);
            assert!(there("1.0") || there("2.0"), "{after} {path}: {output:#?}");

            // It is where the program in use looks for it.
            if args[0] != "files" && *path != "notes" {
                assert!(there(&active), "{after} {path} {active}: {output:#?}");
            }
        }

        if output.ok {
            for version in ["1.0", "2.0"] {
                let extra = env.fs.list(env.package(&format!("app/{version}")));
                let extra = extra.iter().any(|p| p.ends_with("app.ini.stuva-other"));
                assert!(!extra, "{after}: {output:#?}");
            }
        } else {
            failed += 1;

            // What failed is undone, if that is possible.
            if times == 1 && args[0] != "files" {
                assert_eq!(active, "1.0", "{after}: {output:#?}");
                let mods = env.content("2.0/mods/a");
                assert_eq!(mods, None, "{after}: {output:#?}");
                let default = env.content("2.0/app.ini");
                assert!(default.is_none_or(|text| text == "other"), "{after}");
            }

            // It also works once there is nothing wrong.
            env.ok(args).await;
        }

        let verified = env.verified().await;
        assert!(verified.contains("kept     app.ini"), "{after}: {verified}");
        assert!(verified.contains("kept     mods/ (2 files)"), "{after}");

        if !any {
            break;
        }
    }

    assert!(failed > 3, "{failed}");
}

async fn failing_to_update_loses_nothing(way: Way) {
    failing(way, &["update"], 1).await;
    failing(way, &["update"], usize::MAX).await;
}

async fn failing_to_switch_loses_nothing(way: Way) {
    failing(way, &["use", "app@2.0"], 1).await;
    failing(way, &["use", "app@2.0"], usize::MAX).await;
}

async fn failing_to_install_another_version_loses_nothing(way: Way) {
    let args = ["install", "owner/app@2.0", "--entry", "again=app"];
    failing(way, &args, 1).await;
    failing(way, &args, usize::MAX).await;
}

async fn failing_to_bring_along_loses_nothing(way: Way) {
    let args = ["files", "keep", "app", "app.ini", "mods"];
    failing(way, &args, 1).await;
    failing(way, &args, usize::MAX).await;
}

async fn failing_to_replace_loses_nothing(way: Way) {
    for times in [1, usize::MAX] {
        for after in 0..60 {
            let env = Env::with(way).await;
            env.install_app().await;
            env.ok(&["files", "keep", "app", "app.ini", "mods"]).await;
            env.save("1.0/app.ini", "mine");
            env.save("1.0/mods/a", "a");

            let _ = env.fs.fail(after, times);
            let output = env.run(&["install", "owner/app@1.0", "--force"]).await;
            let _ = env.fs.fail(0, 0);
            env.ok(&["inspect", "owner/app@1.0"]).await;

            for (path, text) in [("app.ini", "mine"), ("mods/a", "a")] {
                let saved = env.content(&format!("1.0/{path}"));
                assert_eq!(saved.as_deref(), Some(text), "{after}: {output:#?}");
            }
        }
    }
}

async fn interrupted_replacements_are_put_back(way: Way) {
    let env = Env::with(way).await;
    env.install_app().await;
    env.save("1.0/notes", "x");

    // Killed between moving the old one aside and the new one into place.
    let aside = env.package(".staging/replaced-0/app");
    env.fs.create_dir_all(&aside).unwrap();
    let dir = env.package("app/1.0");
    env.fs.rename(&dir, aside.join("1.0")).unwrap();

    env.ok(&["files", "keep", "app", "notes"]).await;
    assert_eq!(env.content("1.0/notes").as_deref(), Some("x"));
    assert_eq!(
        env.ok(&["verify"]).await.stdout,
        "app 1.0: ok\n  kept     notes\n"
    );
    assert!(env.fs.list(env.package(".staging")).is_empty());
}

impl Env {
    /// Save a script like something would that the user has added.
    fn save_script(&self, path: &str) {
        self.save(path, "#!/bin/sh\n");
        let path = self.package(&format!("app/{path}"));
        self.fs.set_executable(path, true).unwrap();
    }

    /// Whether the script `run` is run from `extra/run` in a version, which is
    /// the only one that has it.
    async fn runs_in(&self, version: &str) {
        let script = self.text("bin/run");
        let path = format!("app/{version}/extra/run");
        assert!(script.contains(&path), "{script}");

        for other in ["1.0", "2.0"] {
            let there = self.exists(self.package(&format!("app/{other}/extra/run")));
            assert_eq!(there, other == version, "{other}");
        }

        self.verifies().await;
    }
}

async fn entrypoints_on_what_is_kept(way: Way) {
    let env = Env::with(way).await;
    env.install_app().await;
    env.save_script("1.0/extra/run");
    env.ok(&["entry", "add", "app", "extra/run"]).await;

    // It is not going to be there unless it is kept.
    let missing = "run: there is no file at extra/run";
    env.fails(&["update"], missing).await;
    env.ok(&["files", "keep", "app", "extra"]).await;

    let output = env.ok(&["inspect", "owner/app"]).await;
    assert!(!output.stdout.contains("disappear"), "{output:#?}");

    env.ok(&["update"]).await;
    env.runs_in("2.0").await;

    for (args, version) in [
        (&["use", "app@1.0"][..], "1.0"),
        (&["install", "owner/app@2.0"], "2.0"),
        (&["install", "owner/app@1.0", "--entry", "a=app"], "1.0"),
        (&["install", "owner/app@1.0", "--entry", "b=app"], "1.0"),
        (
            &["install", "owner/app@2.0", "--entry", "c=extra/run"],
            "2.0",
        ),
        (&["install", "owner/app@2.0", "--force"], "2.0"),
        (&["install", "owner/app@1.0", "--force"], "1.0"),
    ] {
        env.ok(args).await;
        env.runs_in(version).await;
    }

    assert_eq!(env.commands(), ["a", "app", "b", "c", "run"]);

    // What is gone is not carried over either.
    env.remove(env.package("app/1.0/extra/run"));
    env.fails(&["use", "app@2.0"], missing).await;
}

async fn entrypoints_on_links_that_are_kept(way: Way) {
    let env = Env::with(way).await;
    env.install_app().await;
    env.save_script("1.0/extra/run");

    for (target, path) in [("run", "extra/same"), ("../data/tool", "extra/other")] {
        let path = env.package(&format!("app/1.0/{path}"));
        env.fs.symlink(Path::new(target), &path).unwrap();
    }

    env.save_script("1.0/data/tool");
    env.ok(&["entry", "add", "app", "extra/same"]).await;
    env.ok(&["entry", "add", "app", "extra/other"]).await;
    env.ok(&["files", "keep", "app", "extra"]).await;

    // What one of them leads to is not.
    let output = env
        .fails(&["update"], "other: there is no file at extra/other")
        .await;
    assert!(!output.stderr.contains("extra/same"), "{output:#?}");

    env.ok(&["files", "keep", "app", "data/tool"]).await;
    env.ok(&["update"]).await;
    assert_eq!(env.commands(), ["app", "other", "same"]);
    env.verifies().await;
}

async fn entrypoints_that_are_read_once_they_are_carried_over(way: Way) {
    let env = Env::with(way).await;
    env.install_app().await;

    // The script that runs it depends on what it is.
    let mut exe = vec![0; 0x100];
    exe[..2].copy_from_slice(b"MZ");
    exe[0x3c] = 0x80;
    exe[0x80..0x86].copy_from_slice(b"PE\0\0\x64\x86");
    env.put(env.package("app/1.0/mods/tool.exe"), exe);

    env.ok(&["entry", "add", "app", "mods/tool.exe"]).await;
    env.ok(&["files", "keep", "app", "mods"]).await;

    for (args, version) in [(&["update"][..], "2.0"), (&["use", "app@1.0"], "1.0")] {
        env.ok(args).await;
        let path = format!("app/{version}/mods/tool.exe");
        assert!(env.text("bin/tool").contains(&path));
        env.verifies().await;
    }
}

async fn entrypoints_on_what_is_the_same_again(way: Way) {
    let env = Env::with(way).await;

    for version in ["1.0", "2.0"] {
        let name = format!("kit-{version}-{}.tar.gz", target());
        let items = [
            Item::Program("kit", program(version)),
            Item::Script("run", b"#!/bin/sh\n"),
        ];
        let asset = Asset::new(&name, tar_gz(&items));
        env.server.release("owner/kit", version, vec![asset]);
        env.ok(&["install", &format!("owner/kit@{version}")]).await;
    }

    env.ok(&["use", "kit@1.0"]).await;
    env.ok(&["entry", "add", "kit", "run", "--as", "go"]).await;
    env.ok(&["files", "keep", "kit", "run"]).await;

    // Changed in one version and changed back in the other, so that there is
    // nothing to keep, but also none left in the first one.
    let save = |version: &str, text: &str| {
        let path = env.package(&format!("kit/{version}/run"));
        env.put(&path, text);
        env.fs.set_executable(&path, true).unwrap();
    };

    save("1.0", "#!/bin/sh\nmine\n");
    env.ok(&["use", "kit@2.0"]).await;
    save("2.0", "#!/bin/sh\n");
    assert!(!env.exists(env.package("kit/1.0/run")));

    env.ok(&["use", "kit@1.0"]).await;
    assert!(env.text("bin/go").contains("kit/1.0/run"));
    env.verifies().await;
}

async fn failing_to_carry_over_an_entrypoint(way: Way) {
    for installed in [false, true] {
        let mut failed = 0;

        for after in 0..60 {
            let env = Env::with(way).await;
            env.install_app().await;

            if installed {
                env.ok(&["update"]).await;
                env.ok(&["use", "app@1.0"]).await;
            }

            env.save_script("1.0/extra/run");
            env.ok(&["entry", "add", "app", "extra/run"]).await;
            env.ok(&["files", "keep", "app", "extra"]).await;

            let args: &[&str] = if installed {
                &["use", "app@2.0"]
            } else {
                &["update"]
            };

            let _ = env.fs.fail(after, 1);
            let output = env.run(args).await;
            let _ = env.fs.fail(0, 0);

            let in_use = env.bin().contains(&pairs(&[("app", "app/1.0/app")])[0]);
            let version = if in_use { "1.0" } else { "2.0" };
            assert!(output.ok || in_use, "{after}: {output:#?}");
            assert!(env.text("bin/run").contains(&format!("app/{version}/")));

            let path = format!("{version}/extra/run");
            assert!(env.content(&path).is_some(), "{after}: {output:#?}");
            failed += usize::from(!output.ok);

            // Nothing is in the way of doing it again.
            env.ok(args).await;
            assert!(env.text("bin/run").contains("app/2.0/extra/run"));
            assert!(env.content("2.0/extra/run").is_some());
            env.verifies().await;
        }

        assert!(failed > 4, "{failed}");
    }
}

async fn conflicts_do_not_move_what_is_kept(way: Way) {
    let env = Env::with(way).await;
    env.install_app().await;
    env.ok(&["update"]).await;
    env.ok(&["use", "app@1.0"]).await;
    env.save_script("1.0/extra/run");
    env.save("1.0/app.ini", "mine");
    env.ok(&["entry", "add", "app", "extra/run"]).await;
    env.ok(&["files", "keep", "app", "extra", "app.ini"]).await;

    env.remove(env.path("bin/run"));
    env.put(env.path("bin/run"), "other");
    env.fails_hinting(
        &["use", "app@2.0"],
        "exists",
        &["use --force to replace what exists"],
    )
    .await;

    assert!(env.content("1.0/extra/run").is_some());
    assert_eq!(env.content("2.0/extra/run"), None);
    assert_eq!(env.content("1.0/app.ini").as_deref(), Some("mine"));
    assert_eq!(env.content("2.0/app.ini").as_deref(), Some("default"));
    assert_eq!(env.content("2.0/app.ini.stuva-default"), None);

    env.ok(&["use", "app@2.0", "--force"]).await;
    env.runs_in("2.0").await;
}

/// Change a line, which has to be there.
fn change_line(text: &str, line: &str, with: &str) -> String {
    assert!(text.lines().any(|l| l == line), "{line:?} is not in {text}");
    let lines = text.lines().map(|l| if l == line { with } else { l });
    lines.map(|line| format!("{line}\n")).collect()
}

/// What is asked when what was written in the editor can't be read.
const GO_BACK: &str = "go back to editing it?";

#[tokio::test]
async fn decides_in_an_editor() {
    let env = Env::new().await;
    env.install_app().await;
    let edit = &["files", "edit", "app"];
    env.fails_hinting(
        edit,
        "",
        &["use `stuva files keep|ignore|forget app <path>` instead"],
    )
    .await;
    assert!(env.editor.given().is_empty());

    env.ok(&["files", "keep", "app", "*.cfg"]).await;
    env.save("1.0/user.cfg", "1");
    env.save("1.0/app.ini", "mine");
    env.save("1.0/logs/a.log", "a");
    env.save("1.0/logs/b.log", "b");
    env.save("1.0/data/save #1", "1");

    env.editing(|text| {
        let text = change_line(text, "logs/ u", "logs/ i");
        let text = change_line(&text, "\"data/save #1\" u", "\"data/save #1\" k");
        let text = change_line(&text, "*.cfg k", "*.cfg u");
        Some(text + "cache/*.tmp ignore\n")
    });

    // Nothing is decided on if it is only tried out.
    let output = env
        .answer(&["files", "edit", "app", "--dry-run"], &[])
        .await;
    assert!(output.ok, "{output:#?}");
    let [text] = &env.editor.given()[..] else {
        panic!("{output:#?}");
    };
    let rows = text.lines().filter(|line| !line.starts_with('#'));

    assert_eq!(
        rows.collect::<Vec<_>>(),
        [
            "",
            "\"data/save #1\" u",
            "logs/ u",
            "logs/a.log u",
            "logs/b.log u",
            "app.ini u",
            "",
            "*.cfg k",
            "",
        ],
        "{text}"
    );

    let output = env.answer(edit, &[]).await;
    let expected = "Keeping data/save #1; ignoring cache/*.tmp, logs; forgot about *.cfg in app\n  *.cfg: kept -> undecided\n  cache/*.tmp: undecided -> ignored\n  data/save #1: undecided -> kept\n  logs: undecided -> ignored\n";
    assert!(output.told(expected), "{output:#?}");

    let expected = "app  1.0  undecided  modified  app.ini\napp  1.0  kept       added     data/save #1\napp  1.0  ignored    added     logs/a.log\napp  1.0  ignored    added     logs/b.log\napp  1.0  undecided  added     user.cfg\n";
    assert_eq!(env.ok(&["files", "ls"]).await.stdout, expected);

    // Neither leaving it as it is nor removing everything changes anything.
    for empties in [false, true] {
        env.editing(move |text| {
            Some(match empties {
                true => String::new(),
                false => text.to_owned(),
            })
        });
        env.editor.given();
        let output = env.answer(edit, &[]).await;
        assert!(output.ok, "{output:#?}");
        let same = "Nothing was changed in app";
        assert!(output.stderr.contains(same), "{output:#?}");
        let given = env.editor.given();
        assert!(given.iter().any(|t| t.contains("\nlogs ")), "{given:?}");
        assert_eq!(env.ok(&["files", "ls"]).await.stdout, expected);
    }

    // Deciding on a directory applies to its files unless one has its own decision.
    env.save("1.0/mods/a.dll", "a");
    env.save("1.0/mods/b.dll", "b");
    env.editing(|text| {
        let text = change_line(text, "mods/ u", "mods/ i");
        Some(change_line(&text, "mods/b.dll u", "mods/b.dll k"))
    });
    let output = env.answer(edit, &[]).await;
    assert!(output.ok, "{output:#?}");
    let listed = env.ok(&["files", "ls"]).await.stdout;
    assert!(
        listed.contains("app  1.0  ignored    added     mods/a.dll\n"),
        "{listed}"
    );
    assert!(
        listed.contains("app  1.0  kept       added     mods/b.dll\n"),
        "{listed}"
    );

    env.editing(|_| None);
    let output = env.answer(edit, &[]).await;
    assert!(!output.ok && output.stderr.contains("did not succeed"));
    assert_eq!(env.editor.left(), Default::default());
}

#[tokio::test]
async fn mistakes_in_an_editor_can_be_corrected() {
    let env = Env::new().await;
    env.install_app().await;
    env.save("1.0/a", "a");
    env.save("1.0/b", "b");
    let edit = &["files", "edit", "app"];

    // The first time it makes a mistake, and then corrects it.
    env.editing(|text| {
        Some(match text.lines().any(|line| line == "b ignroe") {
            true => change_line(text, "b ignroe", "b ignore"),
            false => change_line(&change_line(text, "a u", "a keep"), "b u", "b ignroe"),
        })
    });
    let output = env.answer(edit, &[(GO_BACK, "y")]).await;
    assert!(output.ok, "{output:#?}");
    assert_eq!(output.asked, [GO_BACK]);
    let expected = "expected keep, ignore or undecided, but got ignroe";
    assert!(output.stderr.contains(expected), "{output:#?}");
    let expected = "Keeping a; ignoring b in app\n";
    assert!(output.told(expected), "{output:#?}");

    // What was written is what there is to correct.
    let given = env.editor.given();
    assert_eq!(given.len(), 2, "{given:?}");
    assert!(given.iter().any(|t| t.contains("\na keep\n")), "{given:?}");
    assert_eq!(env.editor.left(), Default::default());

    env.editing(|text| Some(format!("{text}nope\n")));
    let output = env.answer(edit, &[(GO_BACK, "n")]).await;
    assert!(!output.ok, "{output:#?}");
    let (_, dir) = output.stderr.split_once("is still in ").unwrap();
    let path = Path::new(dir.trim()).join("app.conf");
    let left = env.editor.left();
    let text = left.get(&path).unwrap();
    assert!(text.ends_with("nope\n"), "{text}");
}

#[tokio::test]
async fn extra_files() {
    let env = Env::new().await;
    env.install_app().await;

    for name in ["keep", "ignore"] {
        let output = env.ok(&["files", name, "app", "--extra"]).await;
        let expected = "There is nothing extra in app that is undecided";
        assert!(output.stderr.contains(expected), "{output:#?}");
    }

    env.ok(&["files", "keep", "app", "logs/keep"]).await;
    env.save("1.0/app.ini", "mine");
    env.save("1.0/logs/a", "a");
    env.save("1.0/logs/keep", "b");

    // There are so many of them that they would otherwise be told about as
    // `data`, which also has something that came with it.
    for n in 1..=5 {
        env.save(&format!("1.0/data/{n}"), "n");
    }

    let output = env
        .fails(&["files", "ignore", "app"], "name what to ignore in app")
        .await;
    let hints = output.hints();
    let edit = "`stuva files edit app`";
    assert!(hints.iter().any(|h| h.contains(edit)), "{output:#?}");

    for expected in [
        "\n  logs/ (1 extra)",
        "\n  data/5 (extra)",
        "\n  app.ini (modified)",
    ] {
        let errors = output.errors();
        assert!(errors.iter().any(|e| e.contains(expected)), "{output:#?}");
    }

    let output = env
        .ok(&["files", "ignore", "app", "x", "y", "--extra"])
        .await;
    let expected = "Ignoring x, y, data/1, data/2, data/3, data/4, data/5, logs in app\n";
    assert!(output.told(expected), "{output:#?}");

    // Neither what is kept nor what came with it is ignored.
    env.save("1.0/data/info", "changed");
    let output = env.ok(&["files", "ls"]).await.stdout;
    for expected in [
        "undecided  modified  app.ini\n",
        "undecided  modified  data/info\n",
        "kept       added     logs/keep\n",
        "ignored    added     logs/a\n",
    ] {
        assert!(output.contains(expected), "{output}");
    }
}

#[tokio::test]
async fn verifying_tells_how_to_decide() {
    let env = Env::new().await;
    env.install_app().await;
    env.release("tool", "1.0");
    env.ok(&["install", "owner/tool"]).await;
    assert!(!env.ok(&["verify"]).await.stderr.contains("files edit"));

    env.save("1.0/notes", "a");
    let output = env.run(&["verify"]).await;
    let expected = "use `stuva files edit app` to choose";
    assert!(output.stderr.contains(expected), "{output:#?}");

    env.put(env.package("tool/1.0/notes"), "a");
    let output = env.run(&["verify"]).await;
    let expected = "use `stuva files edit <package>` to choose";
    assert!(output.stderr.contains(expected), "{output:#?}");

    for name in ["app", "tool"] {
        env.ok(&["files", "ignore", name, "--extra"]).await;
    }
    assert!(!env.ok(&["verify"]).await.stderr.contains("files edit"));
}

#[tokio::test]
async fn edits_only_what_is_extra() {
    let env = Env::new().await;
    env.install_app().await;
    env.ok(&["files", "keep", "app", "saves", "app.ini", "nothing"])
        .await;
    env.save("1.0/app.ini", "mine");
    env.save("1.0/data/info", "mine");
    env.save("1.0/saves/a", "a");
    env.save("1.0/notes", "b");

    env.editing(|text| {
        let ignored = |line: &str| {
            let row = line.strip_suffix(" u").or_else(|| line.strip_suffix(" k"));

            match row {
                Some(path) if !line.starts_with('#') => format!("{path} i\n"),
                _ => format!("{line}\n"),
            }
        };

        Some(text.lines().map(ignored).collect())
    });
    let edit = &["files", "edit", "app", "--extra"];
    let output = env.answer(edit, &[]).await;
    assert!(output.ok, "{output:#?}");
    let [text] = &env.editor.given()[..] else {
        panic!("{output:#?}");
    };
    let rows = text
        .lines()
        .filter(|line| !line.starts_with('#') && !line.is_empty());

    assert_eq!(rows.collect::<Vec<_>>(), ["notes u", "saves k"], "{text}");

    // What is not in there is as it was.
    let output = env.ok(&["files", "ls"]).await.stdout;
    for expected in [
        "kept       modified  app.ini\n",
        "undecided  modified  data/info\n",
        "ignored    added     notes\n",
        "ignored    added     saves/a\n",
    ] {
        assert!(output.contains(expected), "{output}");
    }
}

#[tokio::test]
async fn asks_about_what_is_undecided() {
    let env = Env::new().await;
    env.install_app().await;
    let extra = &["files", "edit", "-i", "--extra", "app"];
    let all = &["files", "edit", "-i", "app"];

    let output = env.ok(extra).await;
    let expected = "There is nothing extra in app that is undecided";
    assert!(output.stderr.contains(expected), "{output:#?}");

    env.ok(&["files", "keep", "app", "saves"]).await;
    env.save("1.0/app.ini", "mine");
    env.save("1.0/saves/a", "a");
    env.save("1.0/logs/a", "a");
    env.save("1.0/logs/b", "b");
    env.save("1.0/notes", "c");

    env.fails(extra, "there is no terminal to ask about app in")
        .await;

    // It neither asks about what is decided nor what is not extra.
    let logs = "keep or ignore logs/? (k/i/e/s/q/?)";
    let notes = "keep or ignore notes? (k/i/s/q/?)";
    let ini = "keep or ignore app.ini? (k/i/s/q/?)";
    let file = |name| format!("keep or ignore logs/{name}? (k/i/s/q/?)");
    let (a, b) = (file("a"), file("b"));

    let output = env.answer(extra, &[(logs, ""), (notes, "s")]).await;
    assert!(output.ok, "{output:#?}");
    assert_eq!(output.asked, [logs, notes]);
    let told = [
        "(1/2) logs/: 2 extra\n  logs/a\n  logs/b",
        "(2/2) notes: extra",
        "Nothing was changed in app",
    ];
    assert_eq!(output.notes(), told);

    let dry = &["files", "edit", "-i", "app", "--dry-run"];
    let output = env
        .answer(dry, &[(logs, "i"), (notes, "i"), (ini, "i")])
        .await;
    let expected = "Dry run: Ignoring logs, notes, app.ini in app";
    assert!(output.told(expected), "{output:#?}");

    let answers = [(logs, "e"), (&a, "k"), (&b, "i"), (notes, "q")];
    let output = env.answer(extra, &answers).await;
    assert_eq!(output.asked, [logs, &a, &b, notes]);
    let expected = "Keeping logs/a; ignoring logs/b in app\n";
    assert!(output.told(expected), "{output:#?}");

    let output = env.answer(all, &[(notes, "i"), (ini, "k")]).await;
    let expected = "Keeping app.ini; ignoring notes in app\n";
    assert!(output.told(expected), "{output:#?}");

    let output = env.ok(all).await;
    let expected = "There is nothing in app that is undecided";
    assert_eq!(output.notes(), [expected], "{output:#?}");
}
