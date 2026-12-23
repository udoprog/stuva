use crate::test_memory::MemoryExt;
use std::collections::{BTreeMap, BTreeSet};
use std::os::unix::ffi::OsStringExt;
use std::path::{Path, PathBuf};

use because::Context;
use terrarium::{Filesystem, Kind, Memory};

use super::{
    Base, Built, CURRENT, How, Merge, Snapshot, Switch, Tree, build, compare, gather, left, rescue,
};
use crate::db::FileRow;
use crate::error::Message;
use crate::unpack::{Change, checksum, unpacked_at};

const INSTALL: &str = "/app/1.0";
const CURRENT_DIR: &str = "/app/current";

const WAYS: &[(How, bool)] = &[
    (How::Hardlink, false),
    (How::Hardlink, true),
    (How::Copy, false),
];

/// An install and what was made from it.
struct Env {
    fs: Memory,
    rows: Vec<FileRow>,
    snapshot: Snapshot,
}

impl Env {
    /// Unpack files, where one that starts with `->` is a link.
    fn new(how: How, basic: bool, files: &[(&str, &str)]) -> Self {
        let fs = Memory::new();
        fs.basic(basic);
        let dir = Path::new(INSTALL);
        let mut rows = Vec::new();

        for (path, text) in files {
            let target = text.strip_prefix("->").map(str::to_owned);

            match &target {
                Some(target) => fs.symlink(Path::new(target), dir.join(path)).unwrap(),
                None => fs.put(dir.join(path), text.as_bytes()).unwrap(),
            }

            rows.push(FileRow {
                path: (*path).to_owned(),
                size: if target.is_some() {
                    0
                } else {
                    text.len() as i64
                },
                executable: false,
                checksum: target.is_none().then(|| checksum(text.as_bytes())),
                target,
            });
        }

        let snapshot = Snapshot::unpacked(unpacked_at(&fs.clone().into(), dir, &rows).unwrap());

        let mut env = Self { fs, rows, snapshot };
        env.build(how);
        env
    }

    fn build(&mut self, how: How) {
        let Built { snapshot, .. } = build(
            &self.fs.clone().into(),
            how,
            Path::new(INSTALL),
            Path::new(CURRENT_DIR),
            &self.rows,
            &self.snapshot,
        )
        .unwrap();

        self.snapshot = snapshot.unwrap_or(self.snapshot.clone());
    }

    fn base(&self) -> Base {
        Base::new(&self.rows, &self.snapshot)
    }

    fn gather(&self) -> Vec<String> {
        gather(
            &self.fs.clone().into(),
            Path::new(INSTALL),
            Path::new(CURRENT_DIR),
            &self.base(),
            Path::new("/temporary"),
        )
        .unwrap()
    }

    /// What has changed, by looking at both of them.
    fn changes(&self, thorough: bool) -> Vec<(String, Change)> {
        Merge::look(
            &self.fs.clone().into(),
            Path::new(INSTALL),
            Path::new(CURRENT_DIR),
            &self.base().thorough(thorough),
            &|_| {},
        )
        .unwrap()
        .changes(&self.rows)
    }

    /// What has changed, by only looking at the install.
    fn changes_in_install(&self, thorough: bool) -> Vec<(String, Change)> {
        let (dir, snapshot) = (Path::new(INSTALL), &self.snapshot);
        compare(
            &self.fs.clone().into(),
            dir,
            &self.rows,
            snapshot,
            thorough,
            &|_| {},
        )
        .unwrap()
    }

    /// Save to a file, either by writing to it or by replacing it.
    fn save(&self, dir: &str, path: &str, text: &str, replaces: bool) {
        let path = Path::new(dir).join(path);

        if replaces {
            self.fs.put("/saving", text.as_bytes()).unwrap();
            self.fs.create_dir_all(path.parent().unwrap()).unwrap();
            self.fs.rename(Path::new("/saving"), &path).unwrap();
        } else {
            self.fs.put(path, text.as_bytes()).unwrap();
        }
    }

    fn remove(&self, dir: &str, path: &str) {
        self.fs.remove_file(Path::new(dir).join(path)).unwrap();
    }

    /// Everything in a directory by its path.
    fn files(&self, dir: &str) -> BTreeMap<String, String> {
        let fs: &Filesystem = &self.fs.clone().into();

        self.fs
            .list(dir)
            .into_iter()
            .map(|path| {
                let text = match fs.read_link(&path) {
                    Ok(target) => format!("->{}", target.display()),
                    Err(..) => fs.read_to_string(&path).unwrap(),
                };

                let path = path.strip_prefix(dir).unwrap();
                (path.to_str().unwrap().to_owned(), text)
            })
            .collect()
    }
}

fn texts(list: &[(&str, &str)]) -> BTreeMap<String, String> {
    list.iter()
        .map(|&(path, text)| (path.to_owned(), text.to_owned()))
        .collect()
}

/// Run something for each way to make it and to save to it.
fn in_every_way(f: impl Fn(How, bool, bool)) {
    for &(how, basic) in WAYS {
        for replaces in [false, true] {
            println!("{how:?} {basic} {replaces}");
            f(how, basic, replaces);
        }
    }
}

#[test]
fn has_the_same() {
    for &(how, basic) in WAYS {
        let files = [("a", "one"), ("b/c", "two"), ("b/d", "->c")];
        let env = Env::new(how, basic, &files);
        assert_eq!(env.files(CURRENT_DIR), texts(&files));
        assert_eq!(env.changes(true), []);
        assert_eq!(env.gather(), [] as [String; 0]);
        assert_eq!(env.files(INSTALL), texts(&files));

        let id = |dir: &str| {
            env.fs
                .symlink_metadata(Path::new(dir).join("a"))
                .unwrap()
                .id()
        };
        let is_linked = how == How::Hardlink && !basic;
        assert_eq!(id(INSTALL) == id(CURRENT_DIR), is_linked);
    }

    let env = Env::new(How::Symlink, false, &[("a", "one")]);
    let target = env.fs.read_link(Path::new(CURRENT_DIR)).unwrap();
    assert_eq!(target, Path::new("1.0"));
}

#[test]
fn gathers_what_was_saved() {
    in_every_way(|how, basic, replaces| {
        let env = Env::new(
            how,
            basic,
            &[
                ("changed", "one"),
                ("gone", "two"),
                ("dir/gone", "three"),
                ("link", "->changed"),
                ("same", "four"),
                ("file", "five"),
                ("was/a", "six"),
            ],
        );

        // The same size, so that it has to be read.
        env.save(CURRENT_DIR, "changed", "eno", replaces);
        env.save(CURRENT_DIR, "added", "new", replaces);
        env.save(CURRENT_DIR, "new/dir/added", "new", replaces);
        env.remove(CURRENT_DIR, "gone");
        env.fs
            .remove_dir_all(Path::new(CURRENT_DIR).join("dir"))
            .unwrap();
        env.remove(CURRENT_DIR, "link");
        let link = Path::new(CURRENT_DIR).join("link");
        env.fs.symlink(Path::new("added"), &link).unwrap();
        env.fs
            .create_dir_all(Path::new(CURRENT_DIR).join("empty"))
            .unwrap();

        // A directory instead of a file, and the other way around.
        env.remove(CURRENT_DIR, "file");
        env.save(CURRENT_DIR, "file/a", "in a directory", replaces);
        env.fs
            .remove_dir_all(Path::new(CURRENT_DIR).join("was"))
            .unwrap();
        env.save(CURRENT_DIR, "was", "a directory", replaces);

        let expected = texts(&[
            ("added", "new"),
            ("changed", "eno"),
            ("file/a", "in a directory"),
            ("link", "->added"),
            ("new/dir/added", "new"),
            ("same", "four"),
            ("was", "a directory"),
        ]);

        let changes = env.changes(false);
        assert_eq!(env.changes(true), changes);

        let described = changes
            .iter()
            .map(|(path, change)| format!("{} {path}", change.as_str()))
            .collect::<Vec<_>>();

        assert_eq!(
            described,
            [
                "added added",
                "modified changed",
                "missing dir/gone",
                "missing file",
                "added file/a",
                "missing gone",
                "modified link",
                "added new/dir/added",
                "added was",
                "missing was/a",
            ]
        );

        assert_eq!(env.files(CURRENT_DIR), expected);
        assert_eq!(env.gather(), [] as [String; 0]);
        assert_eq!(env.files(INSTALL), expected);
        assert_eq!(env.files(CURRENT_DIR), expected);
        assert!(
            env.fs
                .symlink_metadata(Path::new(INSTALL).join("empty"))
                .is_ok()
        );
        assert!(
            env.fs
                .symlink_metadata(Path::new(INSTALL).join("dir"))
                .is_err()
        );
        assert!(env.fs.list("/temporary").is_empty());

        // There is nothing left to do, and looking at either is the same.
        assert_eq!(env.gather(), [] as [String; 0]);
        assert_eq!(env.files(INSTALL), expected);
        assert_eq!(env.changes(false), changes);
        assert_eq!(env.changes_in_install(false), changes);
        assert_eq!(env.changes_in_install(true), changes);
    });
}

#[test]
fn both_have_changed() {
    in_every_way(|how, basic, replaces| {
        let files = [("a", "one"), ("b", "two"), ("c", "three"), ("d", "four")];
        let env = Env::new(how, basic, &files);

        // Somebody has changed the install on its own.
        for (path, text) in [("a", "mine"), ("b", "mine"), ("c", "mine"), ("e", "mine")] {
            env.save(INSTALL, path, text, true);
        }

        env.save(CURRENT_DIR, "a", "theirs", replaces);
        env.save(CURRENT_DIR, "e", "theirs", replaces);
        env.remove(CURRENT_DIR, "c");
        env.save(CURRENT_DIR, "d", "theirs", replaces);

        let notes = env.gather();
        assert_eq!(notes.len(), 2, "{notes:?}");
        assert!(notes[0].ends_with("the latter is in a.stuva-other now"));

        let expected = texts(&[
            ("a", "theirs"),
            ("a.stuva-other", "mine"),
            ("b", "mine"),
            ("c", "mine"),
            ("d", "theirs"),
            ("e", "theirs"),
            ("e.stuva-other", "mine"),
        ]);
        assert_eq!(env.files(INSTALL), expected);

        assert_eq!(env.gather(), [] as [String; 0]);
        assert_eq!(env.files(INSTALL), expected);
    });
}

/// What an install is left with is compared to the next time.
#[test]
fn keeps_track_of_what_changed_before() {
    in_every_way(|how, basic, replaces| {
        let files = [("a", "one"), ("b", "two"), ("c", "three")];
        let mut env = Env::new(how, basic, &files);

        for round in 0..3 {
            let text = |what: &str| format!("{what} {round}");
            env.save(CURRENT_DIR, "a", &text("a"), replaces);
            env.save(CURRENT_DIR, "new", &text("new"), replaces);

            if round == 0 {
                env.remove(CURRENT_DIR, "b");
            }

            env.gather();

            let before = Tree::read(
                &env.fs.clone().into(),
                Path::new(INSTALL),
                &env.base(),
                &|_| {},
            )
            .unwrap();
            env.fs.remove_dir_all(Path::new(CURRENT_DIR)).unwrap();
            env.snapshot = left(
                &env.fs.clone().into(),
                Path::new(INSTALL),
                &env.rows,
                &before,
            )
            .unwrap();

            // None of it has to be read in order to find out. The last thing
            // that was touched is, since something could be at the same time.
            let _ = env.fs.opened();
            let changes = env.changes_in_install(false);
            let opened = env.fs.opened();
            assert!(opened.len() < 2, "{round}: {opened:?}");
            assert_eq!(env.changes_in_install(true), changes);

            env.build(how);
            let _ = env.fs.opened();
            assert_eq!(env.changes(false), changes);
            let opened = env.fs.opened();
            assert!(opened.len() < 3, "{round}: {opened:?}");

            let expected = texts(&[("a", &text("a")), ("c", "three"), ("new", &text("new"))]);
            assert_eq!(env.files(CURRENT_DIR), expected);
            assert_eq!(env.files(INSTALL), expected);
        }

        // Going back to what it was is noticed as well.
        env.save(CURRENT_DIR, "a", "one", replaces);
        env.save(CURRENT_DIR, "b", "two", replaces);
        env.remove(CURRENT_DIR, "new");
        assert_eq!(env.changes(false), []);
        env.gather();
        assert_eq!(env.files(INSTALL), texts(&files));
    });
}

/// Do all kinds of things to both of them, and make sure that nothing which was
/// saved goes away.
#[test]
fn loses_nothing() {
    const PATHS: &[&str] = &["a", "b", "dir/a", "dir/b", "x", "y/z"];
    const UNPACKED: &[(&str, &str)] = &[("a", "1"), ("b", "2"), ("dir/a", "3"), ("dir/b", "4")];

    for seed in 1..500u64 {
        // This is as random as it has to be.
        let mut state = seed.wrapping_mul(0x9e37_79b9_7f4a_7c15);

        let mut pick = |n: usize| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state % n as u64) as usize
        };

        let (how, basic) = WAYS[pick(WAYS.len())];
        let mut env = Env::new(how, basic, UNPACKED);
        let mut log = Vec::new();

        for round in 0..3 {
            for step in 0..pick(6) {
                let dir = if pick(4) == 0 { INSTALL } else { CURRENT_DIR };
                let path = PATHS[pick(PATHS.len())];
                let text = format!("{round}{step}");

                match pick(3) {
                    0 if env.files(dir).contains_key(path) => env.remove(dir, path),
                    0 => continue,
                    n => env.save(dir, path, &text, n == 1),
                }

                // What is written to a link is in both, so saving it again then
                // replaces it like it would otherwise.
                let is_shared = dir == INSTALL && env.files(CURRENT_DIR).get(path) == Some(&text);
                let shared = if is_shared { " (shared)" } else { "" };
                log.push(format!("{dir} {path} {text}{shared}"));
            }

            let (install, current) = (env.files(INSTALL), env.files(CURRENT_DIR));
            let context = format!("{seed} {how:?} {basic} {round}: {log:#?}");
            let changes = env.changes(false);
            assert_eq!(env.changes(true), changes, "{context}");

            env.gather();
            let after = env.files(INSTALL);
            assert_eq!(env.files(CURRENT_DIR), current, "{context}");

            // Everything that was saved since the last time still is in there.
            let contents = after.values().collect::<BTreeSet<_>>();

            let install = install.iter().filter(|(path, text)| {
                let line = format!("{INSTALL} {path} {text}");
                log.contains(&line)
            });

            for (path, text) in current.iter().chain(install) {
                let is_new = text.len() > 1 && text.starts_with(&round.to_string());
                assert!(!is_new || contents.contains(text), "{path}: {context}");
            }

            // What programs had is what they are going to have, unless only the
            // install has been changed.
            for (path, text) in &current {
                let is_changed = |line: &String| line.starts_with(&format!("{INSTALL} {path} "));

                if !log.iter().any(is_changed) {
                    assert_eq!(after.get(path), Some(text), "{path} {context}");
                }
            }

            env.gather();
            assert_eq!(env.files(INSTALL), after, "{context}");
            assert_eq!(env.changes_in_install(true), env.changes(true), "{context}");

            if pick(3) > 0 {
                let before = Tree::read(
                    &env.fs.clone().into(),
                    Path::new(INSTALL),
                    &env.base(),
                    &|_| {},
                )
                .unwrap();
                env.fs.remove_dir_all(Path::new(CURRENT_DIR)).unwrap();

                if pick(2) == 0 {
                    env.snapshot = left(
                        &env.fs.clone().into(),
                        Path::new(INSTALL),
                        &env.rows,
                        &before,
                    )
                    .unwrap();
                }

                env.build(how);
                assert_eq!(env.files(CURRENT_DIR), after, "{context}");
                assert_eq!(env.changes(false), env.changes(true), "{context}");
            }
        }
    }
}

#[test]
fn rescues_what_was_saved() {
    in_every_way(|how, basic, replaces| {
        let env = Env::new(how, basic, &[("a", "one"), ("b", "two")]);
        env.fs.put("/app/0.9/a", b"before").unwrap();
        env.fs.put("/app/0.9/new", b"new").unwrap();
        env.save(CURRENT_DIR, "a", "mine", replaces);
        env.save(CURRENT_DIR, "new", "new", replaces);
        env.save(CURRENT_DIR, "dir/new", "other", replaces);
        env.save(CURRENT_DIR, "ignored", "x", replaces);

        let saved = rescue(
            &env.fs.clone().into(),
            Path::new(INSTALL),
            Path::new(CURRENT_DIR),
            &env.base(),
            None,
            &[PathBuf::from("/app/0.9")],
            &|path| path != Path::new("ignored"),
            Path::new("/temporary"),
        )
        .unwrap();

        assert_eq!(saved, ["a.stuva-other", "dir/new"]);
        assert_eq!(
            env.files("/app/0.9"),
            texts(&[
                ("a", "before"),
                ("a.stuva-other", "mine"),
                ("dir/new", "other"),
                ("new", "new")
            ])
        );
    });
}

/// Without anything known about the install, a hard link that was written to is
/// told by when that was.
#[test]
fn rescues_what_was_saved_since() {
    let fs = Memory::new();
    fs.put("/app/1.0/a", b"one").unwrap();
    fs.put("/app/1.0/b", b"two").unwrap();
    fs.put("/app/0.9/a", b"one").unwrap();
    fs.create_dir_all("/app/current").unwrap();
    let native: Filesystem = fs.clone().into();

    for path in ["a", "b"] {
        let install = Path::new("/app/1.0").join(path);
        native
            .hard_link(install, Path::new(CURRENT_DIR).join(path))
            .unwrap();
        let time = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1);
        let times = terrarium::FileTimes::new().set_modified(time);
        fs.set_times(Path::new("/app/1.0").join(path), times)
            .unwrap();
    }

    let since = 2_000_000_000;
    let time = std::time::UNIX_EPOCH + std::time::Duration::from_secs(3);
    let times = terrarium::FileTimes::new().set_modified(time);
    native
        .write(Path::new(CURRENT_DIR).join("a"), b"mine")
        .unwrap();
    fs.set_times("/app/1.0/a", times).unwrap();

    let strange = PathBuf::from(std::ffi::OsString::from_vec(b"caf\xe9".to_vec()));
    fs.put(Path::new(CURRENT_DIR).join(&strange), b"x").unwrap();

    rescue(
        &native,
        Path::new("/app/1.0"),
        Path::new(CURRENT_DIR),
        &Base::unknown(),
        Some(since),
        &[PathBuf::from("/app/0.9")],
        &|_| true,
        Path::new("/temporary"),
    )
    .unwrap();

    assert_eq!(native.read("/app/0.9/a.stuva-other").unwrap(), b"mine");
    assert_eq!(
        native.read(Path::new("/app/0.9").join(strange)).unwrap(),
        b"x"
    );
    assert!(native.read("/app/0.9/b").is_err());
}

/// A switch can be stopped at any point, and it can always be told how far it
/// had come.
#[test]
fn interrupted_switches() {
    let current = Path::new(CURRENT_DIR);

    for basic in [false, true] {
        for old in [None, Some("dir"), Some("link")] {
            for times in [1, usize::MAX] {
                let mut placed = 0;

                for after in 0..40 {
                    let context = format!("{basic} {old:?} {times} {after}");
                    let fs = Memory::new();
                    fs.basic(basic);
                    fs.put("/app/1.0/a", b"old").unwrap();

                    match old {
                        Some("dir") => fs.put(current.join("a"), b"old").unwrap(),
                        Some(..) => fs.symlink(Path::new("1.0"), current).unwrap(),
                        None => {}
                    }

                    let text = || {
                        let fs: &Filesystem = &fs.clone().into();
                        fs.read_to_string(current.join("a")).ok()
                    };

                    let before = text();
                    let dir = PathBuf::from("/staging/app");

                    let build = |path: &Path| {
                        let fs: &Filesystem = &fs.clone().into();
                        let creating = || Message::Creating {
                            path: path.to_owned(),
                        };
                        fs.create_dir_all(path).with_context(creating)?;
                        crate::fs::write_new(fs, &path.join("a"), b"new", false)
                            .with_context(creating)?;

                        Ok(Built {
                            snapshot: None,
                            copied: None,
                        })
                    };

                    let _ = fs.fail(after, times);
                    let result = Switch::place(
                        &fs.clone().into(),
                        dir.clone(),
                        current,
                        ("id", "2.0"),
                        build,
                    );
                    let _ = fs.fail(0, 0);

                    let found = Switch::find(&fs.clone().into(), dir.clone(), current).unwrap();

                    match (&result, &found) {
                        (Ok(..), Some(found)) => {
                            // create_dir_all may recover from an injected error
                            // when the directory already exists. Check the result
                            // and recovery state rather than whether it retried.
                            assert_eq!(text().as_deref(), Some("new"), "{context}");
                            assert!(found.is_placed(&fs.clone().into()).unwrap());
                            assert_eq!(found.to, "2.0");

                            let label = found.old.as_ref().map(|(label, _)| label.as_str());
                            assert_eq!(label, old.map(|_| "id"), "{context}");
                            placed += 1;
                        }
                        (Err(..), Some(found)) if text() == before => {
                            assert!(!found.is_placed(&fs.clone().into()).unwrap(), "{context}");
                        }
                        // It is gone for now, if they can't be exchanged.
                        (Err(..), Some(..)) => {
                            assert!(basic && times > 1, "{context}");
                            assert_eq!(text(), None, "{context}");
                        }
                        (Err(..), None) => assert_eq!(text(), before, "{context}"),
                        (Ok(..), None) => panic!("{context}"),
                    }

                    let Some(found) = found else {
                        continue;
                    };

                    // Undoing it can be stopped as well.
                    for after in 0..5 {
                        let _ = fs.fail(after, times);
                        _ = found.undo(&fs.clone().into());
                        let _ = fs.fail(0, 0);
                    }

                    Switch::find(&fs.clone().into(), dir.clone(), current)
                        .unwrap()
                        .unwrap()
                        .undo(&fs.clone().into())
                        .unwrap();

                    assert_eq!(text(), before, "{context}");
                    let kind = fs.symlink_metadata(current).ok().map(|m| m.kind());
                    let expected = match old {
                        Some("dir") => Some(Kind::Dir),
                        Some(..) => Some(Kind::Symlink),
                        None => None,
                    };
                    assert_eq!(kind, expected, "{context}");

                    if result.is_ok() {
                        break;
                    }
                }

                assert_eq!(placed, 1);
            }
        }
    }
}

#[test]
fn finishing_a_switch() {
    for basic in [false, true] {
        let fs = Memory::new();
        fs.basic(basic);
        fs.put("/app/current/a", b"old").unwrap();
        let current = Path::new(CURRENT_DIR);
        let dir = PathBuf::from("/staging/app");

        let build = |path: &Path| {
            fs.create_dir_all(path).unwrap();

            Ok(Built {
                snapshot: None,
                copied: None,
            })
        };

        let (switch, _) = Switch::place(
            &fs.clone().into(),
            dir.clone(),
            current,
            ("id", CURRENT),
            build,
        )
        .unwrap();
        let (label, old) = switch.old.as_ref().unwrap();
        assert_eq!(label, "id");
        assert_eq!(fs.list(old), [old.join("a")]);

        switch.finish(&fs.clone().into()).unwrap();
        assert!(fs.symlink_metadata(&dir).is_err());
        assert!(fs.list(CURRENT_DIR).is_empty());
        assert!(
            Switch::find(&fs.clone().into(), dir, current)
                .unwrap()
                .is_none()
        );
    }
}
