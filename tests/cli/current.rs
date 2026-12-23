//! The directory which has what is in the install in use.

use crate::test_memory::MemoryExt;
use std::path::{Path, PathBuf};

use terrarium::{FileId, Kind, Memory};

use crate::{Env, Way, pairs};

const HOWS: &[&str] = &["hardlink", "copy", "symlink"];

impl Env {
    fn current(&self, package: &str) -> PathBuf {
        self.unpacked(package).join("current")
    }

    /// What there is in place of `current`.
    fn kind(&self, package: &str) -> Option<Kind> {
        let metadata = self.fs.symlink_metadata(self.current(package)).ok()?;
        Some(metadata.kind())
    }

    /// Whether a file in `current` is the one in an install.
    fn is_linked(&self, package: &str, version: &str, path: &str) -> bool {
        let id = |dir: &str| {
            let path = self.unpacked(package).join(dir).join(path);
            self.fs.symlink_metadata(&path).unwrap().id()
        };

        id("current") == id(version)
    }

    async fn described(&self, package: &str) -> String {
        self.ok(&["info", package]).await.stdout
    }

    /// Make everything like an earlier version of stuva has left it, where
    /// everything that is exposed is a link. `version` is the one in use.
    async fn like_earlier(&self, package: &str, version: &str) {
        let current = self.current(package);

        for dir in ["bin", "share/man/man1"] {
            for path in self.fs.list(self.path(dir)) {
                let target = self.leads_to(&path).unwrap();
                let rest = target.strip_prefix(&current).unwrap();
                let target = self.unpacked(package).join(version).join(rest);
                self.remove(&path);
                self.fs.symlink(&target, &path).unwrap();
            }
        }

        self.fs.remove_dir_all(&current).unwrap();
        self.db.like_earlier().await.unwrap();
    }

    /// Where something is exposed from, relative to the directory of the
    /// package.
    fn exposed_from(&self, package: &str, path: &str) -> PathBuf {
        let target = self.leads_to(self.path(path)).unwrap();
        target
            .strip_prefix(self.unpacked(package))
            .unwrap()
            .to_owned()
    }
}

#[tokio::test]
async fn stays_the_same_between_versions() {
    for how in HOWS {
        let env = Env::with(Way {
            current: Some(how),
            ..Way::default()
        })
        .await;
        env.release("tool", "1.0");
        env.ok(&["install", "owner/tool"]).await;

        let links =
            || ["bin/tool", "share/man/man1/tool.1"].map(|path| env.exposed_from("tool", path));
        let expected = ["current/tool", "current/doc/tool.1"].map(PathBuf::from);

        assert_eq!(links(), expected);
        let first = env.read(env.path("bin/tool"));

        env.release("tool", "2.0");
        env.ok(&["update"]).await;
        assert_eq!(links(), expected);
        assert_ne!(env.read(env.path("bin/tool")), first);
        assert_eq!(env.ok(&["verify"]).await.stdout.matches(": ok").count(), 2);

        env.ok(&["use", "tool@1.0"]).await;
        assert_eq!(links(), expected);
        assert_eq!(env.read(env.path("bin/tool")), first);

        let (kind, is_linked) = match *how {
            "hardlink" => (Kind::Dir, true),
            "copy" => (Kind::Dir, false),
            _ => (Kind::Symlink, true),
        };
        assert_eq!(env.kind("tool"), Some(kind));
        assert_eq!(env.is_linked("tool", "1.0", "tool"), is_linked);

        // There only is one while something is in use.
        env.ok(&["remove", "tool@1.0"]).await;
        assert_eq!(env.kind("tool"), None);
        assert!(env.bin().is_empty());
        assert_eq!(env.versions("tool").await, ["2.0"]);
        env.ok(&["use", "tool@2.0"]).await;
        assert_eq!(links(), expected);

        env.ok(&["remove", "tool"]).await;
        assert!(env.fs.list(env.unpacked("")).is_empty());
    }
}

#[tokio::test]
async fn is_there_for_what_is_stowed() {
    let env = Env::new().await;
    env.release("tool", "1.0");
    env.ok(&["install", "owner/tool", "--stow"]).await;
    assert!(env.bin().is_empty());
    assert!(env.exists(env.current("tool").join("tool")));
}

#[tokio::test]
async fn how_it_is_made_is_remembered() {
    let env = Env::new().await;
    env.release("tool", "1.0");
    env.ok(&["install", "owner/tool"]).await;
    let line = |how: &str| format!("current   {} ({how})\n", env.current("tool").display());
    assert!(env.described("tool").await.contains(&line("hardlink")));

    // Nothing is unpacked for it, which would replace this.
    let id = || {
        let path = env.unpacked("tool/1.0/tool");
        env.fs.symlink_metadata(&path).unwrap().id()
    };
    let before = id();

    for how in ["copy", "symlink", "hardlink", "copy"] {
        let args = ["install", "owner/tool", "--current", how];
        let output = env.ok(&args).await;
        let expected = "Changed how tool 1.0 is exposed, which was already installed";
        assert!(output.stderr.contains(expected), "{output:#?}");
        assert!(env.described("tool").await.contains(&line(how)));
        assert_eq!(env.ok(&["verify"]).await.stdout, "tool 1.0: ok\n");

        let output = env.ok(&args).await;
        let expected = "tool 1.0 is already installed";
        assert!(output.stderr.contains(expected), "{output:#?}");
    }

    assert_eq!(id(), before);
    env.release("tool", "2.0");
    env.ok(&["update"]).await;
    env.ok(&["install", "owner/tool@v1.0"]).await;
    env.ok(&["install", "owner/tool@v2.0", "--force"]).await;
    assert!(env.described("tool").await.contains(&line("copy")));
    assert!(!env.is_linked("tool", "2.0", "tool"));
}

#[tokio::test]
async fn copies_if_there_are_no_hard_links() {
    let env = Env::new().await;
    env.fs.basic(true);
    env.release("tool", "1.0");
    let output = env.ok(&["install", "owner/tool"]).await;
    let expected = "tool: using copies of its files, since there can't be hard links to them";
    assert_eq!(output.stderr.matches(expected).count(), 1, "{output:#?}");
    assert!(!env.is_linked("tool", "1.0", "tool"));
    assert!(env.described("tool").await.contains("(hardlink)"));

    // It is not what was chosen, so that is what it is again if it works.
    env.fs.basic(false);
    env.release("tool", "2.0");
    let output = env.ok(&["update"]).await;
    assert!(!output.stderr.contains(expected), "{output:#?}");
    assert!(env.is_linked("tool", "2.0", "tool"));
}

#[tokio::test]
async fn changing_how_it_is_made_loses_nothing() {
    for replaces in [false, true] {
        for from in HOWS {
            for to in HOWS.iter().filter(|to| *to != from) {
                let env = Env::with(Way {
                    current: Some(from),
                    replaces,
                    ..Way::default()
                })
                .await;
                env.release("tool", "1.0");
                env.ok(&["install", "owner/tool"]).await;
                env.ok(&["files", "keep", "tool", "README.md"]).await;

                for path in ["README.md", "new"] {
                    env.put(env.current("tool").join(path), "mine");
                }
                env.remove(env.current("tool").join("doc/tool.1"));

                let expected = "tool 1.0: changed\n  missing  doc/tool.1\n  added    new\n  kept     README.md\n";

                // Back and forth.
                for how in [to, from, to] {
                    let args = ["install", "owner/tool", "--current", how];
                    env.ok(&args).await;
                    assert_eq!(env.run(&["verify"]).await.stdout, expected, "{from} {how}");

                    for path in ["README.md", "new"] {
                        assert_eq!(env.read(env.current("tool").join(path)), b"mine");
                    }
                }
            }
        }
    }
}

/// Where `current` is by now that was there at first.
fn find(fs: &Memory, packages: &Path, id: FileId) -> Option<PathBuf> {
    let mut queue = vec![packages.to_owned()];

    while let Some(dir) = queue.pop() {
        if fs.symlink_metadata(&dir).ok()?.id() == id {
            return Some(dir);
        }

        for entry in fs.read_dir(&dir).ok()? {
            let entry = entry.ok()?;

            if entry.file_type().ok()?.is_dir() {
                queue.push(entry.path());
            }
        }
    }

    None
}

/// A program that is running saves things at any point while something else is
/// switched to. It either looks for where that is or already has it open.
async fn saving_while(args: &[&str]) {
    for (current, replaces, basic) in [
        ("hardlink", false, false),
        ("hardlink", true, false),
        ("hardlink", true, true),
        ("copy", true, false),
        ("symlink", true, false),
    ] {
        let mut args = args.to_vec();

        if args.last() == Some(&"--current") {
            args.push(if current == "copy" {
                "hardlink"
            } else {
                "copy"
            });
        }

        for is_open in [false, true] {
            let mut lost = Vec::new();

            for after in (0..).step_by(3) {
                let env = Env::with(Way {
                    current: Some(current),
                    replaces,
                    basic,
                })
                .await;
                env.configure("keep_versions = 5\n");
                env.release("tool", "0.9");
                env.ok(&["install", "owner/tool"]).await;
                env.release("tool", "1.0");
                env.ok(&["update"]).await;
                env.ok(&["files", "keep", "tool", "saves"]).await;
                env.put(env.current("tool").join("saves/a"), "before");
                env.release("tool", "2.0");

                let packages = env.unpacked("");
                let dir = env.current("tool");
                let id = env.fs.symlink_metadata(&dir).unwrap().id();
                let (sent, saved) = std::sync::mpsc::channel();

                env.fs.later(after, move |fs| {
                    let dir = match is_open && current != "symlink" {
                        true => find(fs, &packages, id),
                        false => Some(dir),
                    };

                    let is_dir = |dir: &PathBuf| {
                        let real = fs.canonicalize(dir);
                        real.is_ok_and(|real| fs.read_dir(&real).is_ok())
                    };

                    // It either fails or works.
                    let Some(dir) = dir.filter(is_dir) else {
                        sent.send(false).unwrap();
                        return;
                    };

                    for name in ["a", "b"] {
                        let path = dir.join("saves").join(name);

                        if replaces {
                            let temporary = dir.join("saving");
                            fs.put(&temporary, b"late").unwrap();
                            fs.create_dir_all(path.parent().unwrap()).unwrap();
                            fs.rename(&temporary, &path).unwrap();
                        } else {
                            fs.put(&path, b"late").unwrap();
                        }
                    }

                    sent.send(true).unwrap();
                });

                let output = env.ok(&args).await;
                let context = format!("{current} {replaces} {basic} {is_open} {after}");

                let Ok(saved) = saved.try_recv() else {
                    // That was everything.
                    assert!(after > 10, "{context}");
                    break;
                };

                let files = env
                    .fs
                    .list(env.unpacked("tool"))
                    .into_iter()
                    .filter(|path| {
                        env.fs
                            .symlink_metadata(path)
                            .is_ok_and(|m| m.kind() == Kind::File)
                    })
                    .filter(|path| env.read(path) == b"late")
                    .collect::<Vec<_>>();

                for name in ["saves/a", "saves/b"] {
                    let there = files
                        .iter()
                        .any(|path| path.to_str().unwrap().contains(name));
                    let is_lost = saved && !there;

                    if is_lost && lost.last() != Some(&after) {
                        lost.push(after);
                    }

                    assert!(!is_lost || is_open, "{context} {args:?}: {output:#?}");
                }

                // Nothing is held up by it.
                env.run(&["verify"]).await;
                env.ok(&["use", "tool@1.0"]).await;
            }

            // It can't be told about what is saved to what is being removed,
            // which only takes a few changes at the end. Terrarium 0.9
            // also counts directory-creation attempts for existing parents.
            let until = lost.first().zip(lost.last()).map(|(a, b)| b - a);
            assert!(until.is_none_or(|n| n < 16), "{args:?}: {lost:?}");
        }
    }
}

#[tokio::test]
async fn saving_while_updating_loses_nothing() {
    saving_while(&["update"]).await;
}

#[tokio::test]
async fn saving_while_switching_back_loses_nothing() {
    saving_while(&["use", "tool@0.9"]).await;
}

#[tokio::test]
async fn saving_while_installing_again_loses_nothing() {
    saving_while(&["install", "owner/tool@v1.0", "--force"]).await;
}

#[tokio::test]
async fn saving_while_changing_how_it_is_made_loses_nothing() {
    // This is not how any of them are made at first.
    saving_while(&[
        "install",
        "owner/tool@v1.0",
        "--entry",
        "a=tool",
        "--current",
    ])
    .await;
}

#[tokio::test]
async fn is_put_back_if_it_is_gone() {
    for how in HOWS {
        let env = Env::with(Way {
            current: Some(how),
            ..Way::default()
        })
        .await;
        env.release("tool", "1.0");
        env.ok(&["install", "owner/tool"]).await;
        let current = env.current("tool");

        let remove = || match env.fs.read_link(&current) {
            Ok(..) => env.remove(&current),
            Err(..) => env.fs.remove_dir_all(&current).unwrap(),
        };

        remove();
        let line = |what: &str| format!("tool 1.0: changed\n  {what:<9}{}\n", current.display());
        let output = env.run(&["verify"]).await;
        assert_eq!(output.stdout, line("missing"));
        let expected = "use `stuva use tool@1.0` to restore what it is run from";
        assert_eq!(output.hints(), [expected]);
        assert!(env.described("tool").await.contains("which is not there"));

        env.ok(&["use", "tool@1.0"]).await;
        assert_eq!(env.ok(&["verify"]).await.stdout, "tool 1.0: ok\n");
        assert!(env.exists(env.path("bin/tool")));

        // Anything that stuva did not put there is left alone.
        remove();
        env.fs.put(&current, b"mine").unwrap();
        assert_eq!(env.run(&["verify"]).await.stdout, line("replaced"));
        env.fails_hinting(&["use", "tool@1.0"], "", &["move it somewhere else first"])
            .await;
        env.remove(&current);
        env.fs.symlink(Path::new("/root"), &current).unwrap();
        assert_eq!(env.run(&["verify"]).await.stdout, line("replaced"));
        env.fails_hinting(&["use", "tool@1.0"], "", &["move it somewhere else first"])
            .await;
        env.remove(&current);

        env.ok(&["install", "owner/tool", "--force"]).await;
        assert_eq!(env.ok(&["verify"]).await.stdout, "tool 1.0: ok\n");

        // It can be removed even if there is none.
        remove();
        env.ok(&["remove", "tool"]).await;
        assert!(env.fs.list(env.unpacked("")).is_empty());
    }
}

#[tokio::test]
async fn something_else_is_in_its_place() {
    let env = Env::new().await;
    env.put(env.current("tool").join("mine"), "mine");
    env.release("tool", "1.0");
    env.fails_hinting(
        &["install", "owner/tool"],
        "",
        &["move it somewhere else first"],
    )
    .await;
    assert_eq!(env.read(env.current("tool").join("mine")), b"mine");
    assert!(!env.exists(env.unpacked("tool/1.0")));
    assert!(env.bin().is_empty());
}

#[tokio::test]
async fn a_version_with_the_same_name() {
    for version in ["current", "Current"] {
        let env = Env::new().await;
        env.release("tool", "1.0");
        let name = format!("tool@{version}");
        env.ok(&["install", "owner/tool", "--as", &name]).await;

        let unpacked = env.unpacked("tool").join(format!("@{version}"));
        assert!(env.exists(unpacked.join("tool")));
        let expected = Path::new("current/tool");
        assert_eq!(env.exposed_from("tool", "bin/tool"), expected);
        let verified = format!("tool {version}: ok\n");
        assert_eq!(env.ok(&["verify"]).await.stdout, verified);

        // An earlier version of stuva has it in what is called that now.
        env.like_earlier("tool", version).await;
        let before = env.unpacked("tool").join(version);
        env.fs.rename(&unpacked, &before).unwrap();
        env.put(before.join("notes"), "mine");
        env.ok(&["files", "keep", "tool", "other"]).await;
        assert!(env.exists(unpacked.join("tool")));
        assert_eq!(env.read(unpacked.join("notes")), b"mine");
        assert_eq!(env.exposed_from("tool", "bin/tool"), expected);
        assert_eq!(env.read(env.current("tool").join("notes")), b"mine");
        let verified = format!("tool {version}: changed\n  added    notes\n");
        assert_eq!(env.run(&["verify"]).await.stdout, verified);

        env.ok(&["install", "owner/tool"]).await;
        env.ok(&["use", &name]).await;
        env.ok(&["remove", "tool@1.0"]).await;
        env.ok(&["remove", "tool", "--force"]).await;
        assert!(env.fs.list(env.unpacked("")).is_empty());
    }
}

#[tokio::test]
async fn only_looking_at_one_with_the_same_name() {
    let env = Env::new().await;
    env.release("tool", "1.0");
    env.ok(&["install", "owner/tool", "--as", "tool@current"])
        .await;
    env.like_earlier("tool", "current").await;
    let dir = env.unpacked("tool");
    env.fs
        .rename(dir.join("@current"), dir.join("current"))
        .unwrap();

    // Nothing is moved by these.
    assert_eq!(env.ok(&["verify"]).await.stdout, "tool current: ok\n");
    env.ok(&["list"]).await;
    env.ok(&["info", "tool"]).await;
    assert!(env.exists(dir.join("current/tool")));
}

#[tokio::test]
async fn from_an_earlier_version() {
    for args in [
        &["update"][..],
        &["use", "tool@1.0"],
        &["use", "tool@1.1"],
        &["install", "owner/tool@v1.1", "--force"],
        &["install", "owner/tool@v1.1", "--current", "copy"],
        &["entry", "add", "tool", "tool", "--as", "other"],
        &["remove", "tool@1.1", "--force"],
    ] {
        let env = Env::new().await;
        env.configure("keep_versions = 5\n");
        env.release("tool", "1.0");
        env.ok(&["install", "owner/tool"]).await;
        env.release("tool", "1.1");
        env.ok(&["update"]).await;
        env.like_earlier("tool", "1.1").await;

        let directly = Path::new("1.1/tool");
        assert_eq!(env.exposed_from("tool", "bin/tool"), directly);
        let both = "tool 1.0: ok\ntool 1.1: ok\n";
        assert_eq!(env.ok(&["verify"]).await.stdout, both);
        assert!(!env.described("tool").await.contains("current "));

        // Nothing is done about it until it is changed.
        env.ok(&["files", "keep", "tool", "notes"]).await;
        assert_eq!(env.exposed_from("tool", "bin/tool"), directly);
        env.put(env.unpacked("tool/1.1/notes"), "mine");
        env.release("tool", "2.0");
        env.ok(args).await;

        if args[0] == "remove" {
            assert!(env.bin().is_empty());
            continue;
        }

        let expected = Path::new("current/tool");
        assert_eq!(env.exposed_from("tool", "bin/tool"), expected, "{args:?}");
        assert_eq!(env.read(env.current("tool").join("notes")), b"mine");
        assert!(!env.ok(&["verify"]).await.stdout.contains("changed"));
        assert_eq!(
            env.bin()[0].0,
            if args[0] == "entry" { "other" } else { "tool" }
        );
    }
}

/// The contents of what nobody has touched are not looked at, since there can be
/// a lot of it.
#[tokio::test]
async fn only_reads_what_was_touched() {
    for how in HOWS {
        let env = Env::with(Way {
            current: Some(how),
            ..Way::default()
        })
        .await;
        env.release("tool", "1.0");
        env.ok(&["install", "owner/tool"]).await;
        env.release("tool", "2.0");
        env.ok(&["update"]).await;

        for version in ["1.0", "2.0", "1.0", "2.0"] {
            // More than one file can be the last one that was touched.
            env.ok(&["use", &format!("tool@{version}")]).await;
            let _ = env.fs.opened();
            let output = env.ok(&["info", "tool"]).await;
            assert!(!output.stdout.contains("undecided"), "{output:#?}");

            let opened = env.fs.opened();
            let opened = opened.iter().filter(|p| p.starts_with(env.unpacked("")));
            assert!(opened.count() < 3, "{how} {version}");
        }

        env.put(env.current("tool").join("README.md"), "README");
        assert!(env.described("tool").await.contains("undecided README.md"));
    }
}

/// Being killed right before or after it has been replaced.
#[tokio::test]
async fn interrupted_switches_are_undone() {
    let env = Env::new().await;
    env.release("tool", "1.0");
    env.ok(&["install", "owner/tool"]).await;
    env.release("tool", "2.0");
    env.ok(&["update"]).await;
    env.put(env.current("tool").join("notes"), "mine");

    // Anything that fails from some point on is as if it was killed.
    for after in 0..60 {
        let _ = env.fs.fail(after, usize::MAX);
        let output = env.run(&["use", "tool@1.0"]).await;
        let _ = env.fs.fail(0, 0);

        // It works no matter what.
        assert!(env.exists(env.path("bin/tool")), "{after}: {output:#?}");

        env.ok(&["files", "ignore", "tool", "other"]).await;
        let installed = env.ok(&["list"]).await.stdout;
        let version = if installed.contains("*  tool  1.0") {
            "1.0"
        } else {
            "2.0"
        };
        assert_eq!(env.in_use("tool").as_deref(), Some(version), "{after}");
        let expected = pairs(&[("tool", &format!("tool/{version}/tool"))]);
        assert_eq!(env.bin(), expected, "{after}");
        let notes = env.package("tool/2.0/notes");
        assert_eq!(env.read(notes), b"mine", "{after}");
        assert!(env.fs.list(env.unpacked(".staging")).is_empty());
        env.ok(&["use", "tool@2.0"]).await;
        assert_eq!(env.read(env.current("tool").join("notes")), b"mine");
    }
}

/// Programs are still used after stuva has been killed, for however long it
/// takes until something recovers from that.
async fn saving_after(args: &[&str]) {
    for (current, replaces, basic) in [
        ("hardlink", false, false),
        ("hardlink", true, false),
        ("hardlink", true, true),
        ("copy", false, false),
        ("symlink", true, false),
    ] {
        for after in 0.. {
            let env = Env::with(Way {
                current: Some(current),
                replaces,
                basic,
            })
            .await;
            env.configure("keep_versions = 5\n");
            env.release("tool", "0.9");
            env.ok(&["install", "owner/tool"]).await;
            env.release("tool", "1.0");
            env.ok(&["update"]).await;
            env.ok(&["files", "keep", "tool", "saves"]).await;
            env.put(env.current("tool").join("saves/a"), "before");
            env.put(env.unpacked("tool/1.0/undecided"), "undecided");
            env.release("tool", "2.0");

            let _ = env.fs.fail(after, usize::MAX);
            let output = env.run(args).await;
            let failed = env.fs.fail(0, 0);

            let current = env.current("tool");
            let is_there = env.exists(&current);

            if is_there {
                for path in ["saves/a", "saves/b", "README.md"] {
                    env.put(current.join(path), format!("late {path}"));
                }
            }

            env.ok(&["files", "ignore", "tool", "other"]).await;

            let files = env.fs.list(env.unpacked("tool"));
            let is_file =
                |path: &&PathBuf| env.fs.symlink_metadata(path).unwrap().kind() == Kind::File;
            let files = files.iter().filter(is_file);
            let texts = files.map(|path| env.read(path)).collect::<Vec<_>>();

            for path in ["saves/a", "saves/b", "README.md"] {
                let text = format!("late {path}").into_bytes();
                let context = format!("{path} {replaces} {basic} {after} {args:?}");
                assert!(!is_there || texts.contains(&text), "{context}: {output:#?}");
            }

            // Nothing was lost by something that did not happen.
            assert!(
                output.ok || texts.iter().any(|text| text == b"undecided"),
                "{replaces} {basic} {after} {args:?}: {output:#?}"
            );

            // It can always be used again.
            for version in ["0.9", "1.0"] {
                env.ok(&["use", &format!("tool@{version}")]).await;
                let exposed = env.read(env.path("bin/tool"));
                let program = env.read(env.unpacked("tool").join(version).join("tool"));
                assert_eq!(exposed, program);
            }

            let saved = env.read(current.join("saves/a"));
            assert!(!is_there || saved == b"late saves/a", "{after}");

            if !failed {
                break;
            }
        }
    }
}

#[tokio::test]
async fn saving_after_being_killed_while_updating() {
    saving_after(&["update"]).await;
}

#[tokio::test]
async fn saving_after_being_killed_while_switching() {
    saving_after(&["use", "tool@0.9"]).await;
}

#[tokio::test]
async fn saving_after_being_killed_while_installing_again() {
    saving_after(&["install", "owner/tool@v1.0", "--force"]).await;
}

#[tokio::test]
async fn what_was_put_back_is_told_when_replacing_fails() {
    let mut told = 0;

    for after in 0..40 {
        let env = Env::new().await;
        env.release("tool", "1.0");
        env.ok(&["install", "owner/tool"]).await;
        env.release("tool", "2.0");
        env.ok(&["update"]).await;

        // Changed in both places, which there is a warning about.
        env.put(env.current("tool").join("notes.txt"), "from current");
        env.put(env.unpacked("tool/2.0/notes.txt"), "from the install");

        let _ = env.fs.fail(after, 1);
        let output = env.run(&["use", "tool@1.0"]).await;
        let _ = env.fs.fail(0, 0);

        let failed_to_replace = output
            .stderr
            .contains("creating /root/share/stuva/packages/tool/current");

        if failed_to_replace {
            let warnings = output.warnings();
            assert!(
                warnings.iter().any(|w| w.contains("was changed in both")),
                "{after}: {output:#?}"
            );
            told += 1;
        }
    }

    assert!(told > 0);
}
