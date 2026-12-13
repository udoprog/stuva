//! Run against every implementation, to make sure that they behave the same.

use std::io::ErrorKind::{self, *};
use std::io::{Read, Seek, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use super::{Filesystem, Kind, MemoryFs, RealFs};

mod staged;

struct Env {
    fs: Arc<dyn Filesystem>,
    root: PathBuf,
}

impl Env {
    fn path(&self, path: &str) -> PathBuf {
        self.root.join(path)
    }

    fn write(&self, path: &str, data: &str) {
        let data = data.as_bytes();
        self.fs.write_new(&self.path(path), data, false).unwrap();
    }

    fn read(&self, path: &str) -> Result<String, ErrorKind> {
        let result = self.fs.read_to_string(&self.path(path));
        result.map_err(|e| e.kind())
    }

    fn kind(&self, path: &str) -> Result<Kind, ErrorKind> {
        let result = self.fs.metadata(&self.path(path));
        result.map(|m| m.kind).map_err(|e| e.kind())
    }

    fn symlink(&self, target: &str, path: &str) {
        let target = Path::new(target);
        self.fs.symlink(target, &self.path(path)).unwrap();
    }

    fn mkdir(&self, path: &str) -> Result<(), ErrorKind> {
        let result = self.fs.create_dir_all(&self.path(path));
        result.map_err(|e| e.kind())
    }

    fn rename(&self, from: &str, to: &str) -> Result<(), ErrorKind> {
        let result = self.fs.rename(&self.path(from), &self.path(to));
        result.map_err(|e| e.kind())
    }

    fn list(&self, path: &str) -> Result<Vec<String>, ErrorKind> {
        let path = self.path(path);
        let entries = self.fs.read_dir(&path).map_err(|e| e.kind())?;

        let mut out = entries
            .iter()
            .map(|e| {
                e.path
                    .strip_prefix(&path)
                    .unwrap()
                    .to_str()
                    .unwrap()
                    .to_owned()
            })
            .collect::<Vec<_>>();

        out.sort();
        Ok(out)
    }
}

macro_rules! tests {
    ($($name:ident),* $(,)?) => {
        tests!(@ real, real, plain, $($name),*);
        tests!(@ memory, memory, plain, $($name),*);
        tests!(@ staged_real, real, staged::staged, $($name),*);
        tests!(@ staged_memory, memory, staged::staged, $($name),*);
        tests!(@ stepwise_real, real, staged::stepwise, $($name),*);
        tests!(@ stepwise_memory, memory, staged::stepwise, $($name),*);
    };
    (@ $module:ident, $base:ident, $run:path, $($name:ident),*) => {
        mod $module {
            use super::*;

            $(
                #[test]
                fn $name() {
                    $base(|fs, root| $run(fs, root, super::$name));
                }
            )*
        }
    };
}

fn real(f: impl FnOnce(Arc<dyn Filesystem>, PathBuf)) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    f(Arc::new(RealFs), root);
}

fn memory(f: impl FnOnce(Arc<dyn Filesystem>, PathBuf)) {
    let fs = MemoryFs::new();
    let root = PathBuf::from("/some/root");
    fs.create_dir_all(&root).unwrap();
    f(Arc::new(fs), root);
}

fn plain(fs: Arc<dyn Filesystem>, root: PathBuf, test: fn(&Env)) {
    test(&Env { fs, root });
}

tests!(
    files,
    changes,
    identity,
    copying,
    directories,
    links,
    renaming,
    exchanging,
    removing,
    removing_links,
    locking
);

fn files(env: &Env) {
    assert_eq!(env.read("a"), Err(NotFound));
    env.write("a", "hello");
    assert_eq!(env.read("a").as_deref(), Ok("hello"));
    assert_eq!(env.read("a/b"), Err(NotADirectory));
    assert_eq!(env.kind("a/b"), Err(NotADirectory));

    let path = env.path("a");
    let error = env.fs.create(&path, false).err().unwrap();
    assert_eq!(error.kind(), AlreadyExists);

    let error = env.fs.create(&env.path("x/y"), false).err().unwrap();
    assert_eq!(error.kind(), NotFound);

    let metadata = env.fs.metadata(&path).unwrap();
    assert_eq!((metadata.size, metadata.executable), (5, false));

    let mut file = env.fs.create(&env.path("b"), true).unwrap();
    file.write_all(b"one").unwrap();
    file.write_all(b"two").unwrap();
    file.flush().unwrap();

    let metadata = env.fs.metadata(&env.path("b")).unwrap();
    assert_eq!((metadata.size, metadata.executable), (6, true));

    let mut file = env.fs.open(&env.path("b")).unwrap();
    let mut text = String::new();
    file.seek(std::io::SeekFrom::End(-3)).unwrap();
    file.read_to_string(&mut text).unwrap();
    assert_eq!(text, "two");
}

fn changes(env: &Env) {
    let changed = |path: &str| env.fs.metadata(&env.path(path)).unwrap().changed;
    let wait = || std::thread::sleep(std::time::Duration::from_millis(50));

    env.write("a", "one");
    let first = changed("a");
    assert!(first > 0);
    wait();

    // Neither reading it, nor doing something to what it is in.
    env.read("a").unwrap();
    env.mkdir("dir").unwrap();
    assert_eq!(changed("a"), first);

    env.fs.remove_file(&env.path("a")).unwrap();
    env.write("a", "two");
    let second = changed("a");
    assert!(second > first);
    wait();

    let mut file = env.fs.create(&env.path("dir/b"), false).unwrap();
    let created = changed("dir/b");
    assert!(created > second);
    wait();
    file.write_all(b"b").unwrap();
    file.flush().unwrap();
    let written = changed("dir/b");
    assert!(written > created);
    wait();

    env.rename("dir", "other").unwrap();
    assert_eq!(changed("other/b"), written);

    // It is the same file by any name.
    env.fs
        .hard_link(&env.path("other/b"), &env.path("c"))
        .unwrap();
    assert!(changed("c") > written);
    assert_eq!(changed("c"), changed("other/b"));
}

/// What tells if a file only got or lost a name, or if somebody wrote to it.
fn identity(env: &Env) {
    let look = |path: &str| env.fs.metadata(&env.path(path)).unwrap();
    let wait = || std::thread::sleep(std::time::Duration::from_millis(50));

    let mut file = env.fs.create(&env.path("a"), false).unwrap();
    file.write_all(b"one").unwrap();
    file.flush().unwrap();
    env.write("other", "one");
    let first = look("a");
    assert_eq!(first.changed, first.modified);
    assert_ne!(first.id, look("other").id);
    wait();

    env.fs.hard_link(&env.path("a"), &env.path("b")).unwrap();
    let linked = look("a");
    assert_eq!(linked, look("b"));
    assert_eq!((linked.id, linked.modified), (first.id, first.modified));
    assert!(linked.changed > linked.modified);
    wait();

    // Writing to it by either name is writing to both.
    file.write_all(b"two").unwrap();
    file.flush().unwrap();
    assert_eq!(env.read("b").as_deref(), Ok("onetwo"));
    let written = look("b");
    assert_eq!((written.id, written.size), (first.id, 6));
    assert_eq!(written.changed, written.modified);
    assert!(written.modified > linked.changed);
    wait();

    // Replacing one of them leaves the other as it was, other than that it has
    // one name less.
    env.rename("other", "a").unwrap();
    assert_ne!(look("a").id, first.id);
    let left = look("b");
    assert_eq!((left.id, left.modified), (first.id, written.modified));
    assert!(left.changed > written.changed);
    assert_eq!(env.read("b").as_deref(), Ok("onetwo"));
    wait();

    // So does removing it, and it is the same file wherever it is.
    env.fs.hard_link(&env.path("b"), &env.path("c")).unwrap();
    let before = look("b");
    wait();
    env.fs.remove_file(&env.path("b")).unwrap();
    env.mkdir("dir").unwrap();
    env.rename("c", "dir/c").unwrap();
    let after = look("dir/c");
    assert_eq!((after.id, after.modified), (first.id, written.modified));
    assert!(after.changed > before.changed);

    // Along with everything else, as well.
    env.fs
        .hard_link(&env.path("dir/c"), &env.path("d"))
        .unwrap();
    let before = look("d");
    wait();
    env.fs.remove_dir_all(&env.path("dir")).unwrap();
    let after = look("d");
    assert_eq!((after.id, after.modified), (first.id, written.modified));
    assert!(after.changed > before.changed);
}

fn copying(env: &Env) {
    let copy = |from: &str, to: &str| {
        let result = env.fs.copy(&env.path(from), &env.path(to));
        result.map_err(|e| e.kind())
    };

    env.mkdir("dir").unwrap();
    env.write("a", "one");
    env.fs.write_new(&env.path("run"), b"", true).unwrap();
    env.symlink("a", "link");
    env.symlink("missing", "dangling");

    copy("a", "dir/a").unwrap();
    copy("run", "dir/run").unwrap();
    copy("link", "dir/link").unwrap();
    assert_eq!(env.read("dir/a").as_deref(), Ok("one"));
    assert_eq!(env.kind("dir/link"), Ok(Kind::File));
    let look = |path: &str| env.fs.metadata(&env.path(path)).unwrap();
    assert!(look("dir/run").executable && !look("dir/a").executable);
    assert_ne!(look("a").id, look("dir/a").id);

    // They have nothing to do with each other.
    env.fs.remove_file(&env.path("a")).unwrap();
    env.write("a", "two");
    assert_eq!(env.read("dir/a").as_deref(), Ok("one"));

    for to in ["dir", "dir/a", "link", "dangling"] {
        assert_eq!(copy("a", to), Err(AlreadyExists), "{to}");
    }

    assert_eq!(copy("dir", "new"), Err(IsADirectory));
    assert_eq!(copy("nope", "new"), Err(NotFound));
    assert_eq!(copy("a", "nope/new"), Err(NotFound));
    assert_eq!(env.kind("new"), Err(NotFound));
}

fn directories(env: &Env) {
    env.mkdir("a/b/c").unwrap();
    env.mkdir("a/b/c").unwrap();
    env.write("a/file", "");
    // Sorts between a directory and what is in it.
    env.write("a/b.txt", "");

    assert_eq!(env.kind("a/b"), Ok(Kind::Dir));
    assert_eq!(env.list("a").unwrap(), ["b", "b.txt", "file"]);
    assert_eq!(env.list("a/file"), Err(NotADirectory));
    assert_eq!(env.list("x"), Err(NotFound));
    assert_eq!(env.read("a"), Err(IsADirectory));

    assert_eq!(env.mkdir("a/file"), Err(AlreadyExists));
    assert_eq!(env.mkdir("a/file/b"), Err(NotADirectory));

    // Neither creates what a link leads to.
    env.symlink("missing", "dangling");
    env.symlink("a", "link");
    assert_eq!(env.mkdir("dangling"), Err(AlreadyExists));
    assert_eq!(env.mkdir("dangling/b"), Err(AlreadyExists));
    assert_eq!(env.kind("missing"), Err(NotFound));
    env.mkdir("link").unwrap();
    env.mkdir("link/new").unwrap();
    assert_eq!(env.kind("a/new"), Ok(Kind::Dir));
}

fn links(env: &Env) {
    env.mkdir("dir/sub").unwrap();
    env.write("dir/file", "hello");
    env.symlink("dir/file", "link");
    env.symlink("dir/sub", "sub");
    env.symlink("missing", "dangling");
    env.symlink("loop", "loop");

    assert_eq!(env.kind("link"), Ok(Kind::Symlink));
    assert_eq!(env.read("link").as_deref(), Ok("hello"));
    assert_eq!(env.read("dangling"), Err(NotFound));
    // The kind of this one can't be named in stable Rust.
    assert!(!matches!(env.read("loop"), Ok(..) | Err(NotFound)));

    // The parent of what the link leads to, rather than of the link.
    assert_eq!(env.read("sub/../file").as_deref(), Ok("hello"));

    let real = env.fs.canonicalize(&env.path("sub/../../link"));
    assert_eq!(real.unwrap(), env.path("dir/file"));
    let error = env.fs.canonicalize(&env.path("dangling")).unwrap_err();
    assert_eq!(error.kind(), NotFound);
    let error = env.fs.canonicalize(&env.path("link/../dir")).unwrap_err();
    assert_eq!(error.kind(), NotADirectory);
    let error = env
        .fs
        .canonicalize(&env.path("dir/file/../file"))
        .unwrap_err();
    assert_eq!(error.kind(), NotADirectory);

    let target = env.fs.read_link(&env.path("link")).unwrap();
    assert_eq!(target, Path::new("dir/file"));
    let error = env.fs.read_link(&env.path("dir")).unwrap_err();
    assert_eq!(error.kind(), InvalidInput);

    // Neither writes through a link, nor replaces it.
    for path in ["link", "dangling"] {
        let error = env.fs.create(&env.path(path), false).err().unwrap();
        assert_eq!(error.kind(), AlreadyExists);
    }

    env.write("sub/new", "new");
    assert_eq!(env.read("dir/sub/new").as_deref(), Ok("new"));
    assert_eq!(env.list("sub").unwrap(), ["new"]);
    env.mkdir("sub/a/b").unwrap();
    assert_eq!(env.kind("dir/sub/a/b"), Ok(Kind::Dir));

    let (from, to) = (env.path("dir/file"), env.path("hard"));
    env.fs.hard_link(&from, &to).unwrap();
    env.fs.remove_file(&from).unwrap();
    assert_eq!(env.read("hard").as_deref(), Ok("hello"));
    assert_eq!(env.kind("hard"), Ok(Kind::File));
}

fn renaming(env: &Env) {
    env.mkdir("a/b").unwrap();
    env.write("a/b/c", "c");
    env.write("a.txt", "txt");

    env.rename("a", "x").unwrap();
    assert_eq!(env.read("x/b/c").as_deref(), Ok("c"));
    assert_eq!(env.kind("a"), Err(NotFound));
    assert_eq!(env.read("a.txt").as_deref(), Ok("txt"));

    // Replaces files and links, but not directories with something in them.
    env.symlink("x", "link");
    env.write("new", "new");
    env.rename("new", "link").unwrap();
    assert_eq!(env.kind("link"), Ok(Kind::File));
    env.rename("link", "a.txt").unwrap();
    assert_eq!(env.read("a.txt").as_deref(), Ok("new"));

    env.mkdir("y/z").unwrap();
    assert_eq!(env.rename("x", "y"), Err(DirectoryNotEmpty));
    assert_eq!(env.rename("a.txt", "y"), Err(IsADirectory));
    assert_eq!(env.rename("x", "a.txt"), Err(NotADirectory));
    assert_eq!(env.rename("x", "x/b/x"), Err(InvalidInput));
    assert_eq!(env.rename("nope", "y"), Err(NotFound));
    assert_eq!(env.rename("a.txt", "nope/a"), Err(NotFound));

    env.rename("x", "y/z").unwrap();
    assert_eq!(env.read("y/z/b/c").as_deref(), Ok("c"));

    // Nothing happens if both are names of the same file.
    env.fs
        .hard_link(&env.path("a.txt"), &env.path("b.txt"))
        .unwrap();
    env.rename("a.txt", "b.txt").unwrap();
    assert_eq!(env.read("a.txt").as_deref(), Ok("new"));
    assert_eq!(env.read("b.txt").as_deref(), Ok("new"));
}

fn exchanging(env: &Env) {
    let id = |path: &str| env.fs.metadata(&env.path(path)).unwrap().id;
    let exchange = |a: &str, b: &str| {
        let result = env.fs.exchange(&env.path(a), &env.path(b));
        result.map_err(|e| e.kind())
    };

    env.mkdir("a/b").unwrap();
    env.write("a/b/c", "c");
    env.write("a.txt", "txt");
    env.mkdir("x/y").unwrap();
    env.write("x/y/d", "d");
    env.symlink("a", "link");
    let before = ["a", "x/y", "link"].map(id);

    exchange("a", "x/y").unwrap();
    assert_eq!(env.read("a/d").as_deref(), Ok("d"));
    assert_eq!(env.read("x/y/b/c").as_deref(), Ok("c"));
    assert_eq!(env.kind("a/b"), Err(NotFound));
    assert_eq!(env.read("a.txt").as_deref(), Ok("txt"));
    assert_eq!(["x/y", "a", "link"].map(id), before);

    // They do not have to be the same kind of thing, and links are not followed.
    exchange("link", "x/y").unwrap();
    assert_eq!(env.kind("x/y"), Ok(Kind::Symlink));
    assert_eq!(env.read("link/b/c").as_deref(), Ok("c"));
    assert_eq!(["link", "a", "x/y"].map(id), before);

    assert_eq!(exchange("a", "nope"), Err(NotFound));
    assert_eq!(exchange("nope", "a"), Err(NotFound));
    assert_eq!(env.read("a/d").as_deref(), Ok("d"));
}

fn removing(env: &Env) {
    env.mkdir("a/b").unwrap();
    env.write("a/b/c", "c");
    env.write("a.txt", "");
    env.symlink("a", "link");

    let dir = env.path("a");
    let error = env.fs.remove_dir(&dir).unwrap_err();
    assert_eq!(error.kind(), DirectoryNotEmpty);
    let error = env.fs.remove_dir(&env.path("a.txt")).unwrap_err();
    assert_eq!(error.kind(), NotADirectory);
    let error = env.fs.remove_file(&env.path("x")).unwrap_err();
    assert_eq!(error.kind(), NotFound);
    let error = env.fs.remove_dir_all(&env.path("x")).unwrap_err();
    assert_eq!(error.kind(), NotFound);

    // Which error this is depends on the system.
    assert!(env.fs.remove_file(&dir).is_err());

    // Not what it leads to.
    env.fs.remove_file(&env.path("link")).unwrap();
    assert_eq!(env.read("a/b/c").as_deref(), Ok("c"));

    env.fs.remove_dir_all(&dir).unwrap();
    assert_eq!(env.list("").unwrap(), ["a.txt"]);
}

/// Like those that Wine has in its prefixes, which lead to the entire system.
fn removing_links(env: &Env) {
    let root = env.root.to_str().unwrap().to_owned();

    env.mkdir("outside/dir").unwrap();
    env.write("outside/dir/file", "kept");
    env.mkdir("prefix/dosdevices").unwrap();
    env.mkdir("prefix/drive_c/users").unwrap();
    env.write("prefix/drive_c/file", "");
    env.symlink("../drive_c", "prefix/dosdevices/c:");
    env.symlink(&root, "prefix/dosdevices/z:");
    env.symlink("/", "prefix/dosdevices/y:");
    env.symlink("../../../outside/dir", "prefix/drive_c/users/Documents");
    env.symlink(
        &format!("{root}/outside/dir/file"),
        "prefix/drive_c/users/file",
    );
    env.symlink("missing", "prefix/drive_c/users/dangling");
    env.symlink("loop", "prefix/drive_c/users/loop");

    env.fs.remove_dir_all(&env.path("prefix")).unwrap();
    assert_eq!(env.list("").unwrap(), ["outside"]);
    assert_eq!(env.read("outside/dir/file").as_deref(), Ok("kept"));

    // Nor is it followed if it is the directory itself.
    for target in ["outside", "missing"] {
        env.symlink(target, "link");
        env.fs.remove_dir_all(&env.path("link")).unwrap();
        assert_eq!(env.list("").unwrap(), ["outside"]);
    }

    env.symlink("outside", "link");
    env.fs.remove_file(&env.path("link")).unwrap();
    assert_eq!(env.read("outside/dir/file").as_deref(), Ok("kept"));
}

fn locking(env: &Env) {
    let path = env.path("lock");
    let lock = env.fs.try_lock(&path).unwrap();
    assert!(lock.is_some());
    assert!(env.fs.try_lock(&path).unwrap().is_none());

    drop(lock);
    let lock = env.fs.lock(&path).unwrap();
    assert!(env.fs.try_lock(&path).unwrap().is_none());
    drop(lock);

    // Tests that start a process have every file open in it for a moment, which
    // includes this one if they do so while it is locked.
    let unlocked = (0..500).any(|_| {
        std::thread::sleep(std::time::Duration::from_millis(1));
        env.fs.try_lock(&path).unwrap().is_some()
    });
    assert!(unlocked);
}

#[test]
fn waits_for_lock() {
    let fs = MemoryFs::new();
    let path = Path::new("/lock");
    let lock = fs.lock(path).unwrap();

    std::thread::scope(|scope| {
        let other = scope.spawn(|| drop(fs.lock(path).unwrap()));
        std::thread::sleep(std::time::Duration::from_millis(20));
        assert!(!other.is_finished());
        drop(lock);
    });
}

#[test]
fn basic() {
    let fs = MemoryFs::new();
    fs.put("/a", b"a").unwrap();
    fs.basic(true);

    let error = fs.hard_link(Path::new("/a"), Path::new("/b")).unwrap_err();
    assert_eq!(error.kind(), Unsupported);
    fs.copy(Path::new("/a"), Path::new("/b")).unwrap();
    assert_eq!(fs.list("/"), [Path::new("/a"), Path::new("/b")]);

    let error = fs.exchange(Path::new("/a"), Path::new("/b")).unwrap_err();
    assert_eq!(error.kind(), Unsupported);
}

#[test]
fn fails() {
    let fs = MemoryFs::new();
    fs.put("/a", b"a").unwrap();
    fs.fail(1, 1);
    fs.rename(Path::new("/a"), Path::new("/b")).unwrap();

    let error = fs.remove_file(Path::new("/b")).unwrap_err();
    assert_eq!(error.kind(), StorageFull);
    assert_eq!(fs.list("/"), [Path::new("/b")]);

    fs.remove_file(Path::new("/b")).unwrap();
}

#[test]
fn clock_moves_forward() {
    let fs = MemoryFs::new();
    fs.put("/a", b"a").unwrap();
    fs.put("/b", b"b").unwrap();

    let a = fs.metadata(Path::new("/a")).unwrap().changed;
    let b = fs.metadata(Path::new("/b")).unwrap().changed;
    assert!(b > a);
}
