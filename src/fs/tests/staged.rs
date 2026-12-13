use std::collections::BTreeMap;
use std::io;
use std::sync::{Arc, Mutex};

use super::*;
use crate::capabilities::Capabilities;
use crate::fs::{
    ApplyError, Change, ChangeKind, Contents, DirEntry, Lock, Metadata, Operation, ReadFile,
    Reason, StagedFs, WriteFile,
};

/// Everything about something that has to be the same after it is applied.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Entry {
    kind: Kind,
    executable: bool,
    /// Where it leads if it is a symbolic link.
    data: Vec<u8>,
}

type Tree = BTreeMap<PathBuf, Entry>;

fn link(target: PathBuf) -> Vec<u8> {
    target.into_os_string().into_encoded_bytes()
}

/// Everything in a directory, and the paths of those that are the same file.
fn look(fs: &dyn Filesystem, root: &Path) -> (Tree, Vec<Vec<PathBuf>>) {
    try_look(fs, root).unwrap()
}

fn try_look(fs: &dyn Filesystem, root: &Path) -> io::Result<(Tree, Vec<Vec<PathBuf>>)> {
    let mut tree = Tree::new();
    let mut names = BTreeMap::<_, Vec<_>>::new();
    let mut queue = vec![root.to_owned()];

    while let Some(dir) = queue.pop() {
        for entry in fs.read_dir(&dir)? {
            let metadata = fs.metadata(&entry.path)?;
            assert_eq!(metadata.kind, entry.kind);

            let data = match entry.kind {
                Kind::Dir => {
                    queue.push(entry.path.clone());
                    Vec::new()
                }
                Kind::Symlink => link(fs.read_link(&entry.path)?),
                _ => {
                    let data = fs.read(&entry.path)?;

                    if metadata.size != data.len() as u64 {
                        return Err(io::Error::other("not the size it should be"));
                    }

                    names
                        .entry(metadata.id)
                        .or_default()
                        .push(entry.path.clone());
                    data
                }
            };

            let entry = (
                entry.path,
                Entry {
                    kind: entry.kind,
                    executable: entry.kind == Kind::File && metadata.executable,
                    data,
                },
            );
            tree.extend([entry]);
        }
    }

    let mut names = names.into_values().collect::<Vec<_>>();
    names.iter_mut().for_each(|names| names.sort());
    names.sort();
    Ok((tree, names))
}

fn entry(contents: &Contents) -> Entry {
    let metadata = contents.metadata();
    let mut data = Vec::new();

    match metadata.kind {
        Kind::Dir => {}
        Kind::Symlink => data = link(contents.target().unwrap()),
        _ => {
            contents.open().unwrap().read_to_end(&mut data).unwrap();
        }
    }

    Entry {
        kind: metadata.kind,
        executable: metadata.kind == Kind::File && metadata.executable,
        data,
    }
}

/// Do what the changes say, to verify that they are all there is to it.
fn replay(before: &Tree, changes: &[Change]) -> Tree {
    let gone = changes
        .iter()
        .filter_map(|change| match &change.change {
            ChangeKind::Removed => Some(&change.path),
            ChangeKind::Moved(from) => Some(from),
            _ => None,
        })
        .collect::<Vec<_>>();

    let mut out = before.clone();
    out.retain(|path, _| !gone.iter().any(|gone| path.starts_with(gone)));

    for change in changes {
        let Some(after) = &change.after else {
            assert_eq!(change.change, ChangeKind::Removed);
            let before = entry(change.before.as_ref().unwrap());
            assert!(change.kind() == Some(before.kind));
            continue;
        };

        assert_eq!(
            change.change == ChangeKind::Changed,
            change.before.is_some() && !matches!(change.change, ChangeKind::Moved(..)),
            "{}",
            change.path.display()
        );

        out.retain(|path, _| !path.starts_with(&change.path));
        out.insert(change.path.clone(), entry(after));

        if let ChangeKind::Moved(from) = &change.change {
            assert_eq!(before.get(from), Some(&entry(after)));

            for (path, entry) in before {
                let inside = gone
                    .iter()
                    .any(|gone| *gone != from && gone.starts_with(from) && path.starts_with(gone));

                if path != from && path.starts_with(from) && !inside {
                    let rest = path.strip_prefix(from).unwrap();
                    out.insert(change.path.join(rest), entry.clone());
                }
            }
        }
    }

    out
}

/// Apply what is staged, and verify that it turns out like it looked.
fn applies(staged: &StagedFs, base: &dyn Filesystem, root: &Path) {
    let before = look(base, root);
    let after = look(staged, root);
    let changes = staged.changes().unwrap();
    let shown = self::changes(staged);
    let operations = staged.operations();
    let found = replay(&before.0, &changes);
    assert_eq!(found, after.0, "{shown:#?} {operations:#?}");
    assert_eq!(look(base, root), before);

    staged.apply().unwrap();
    assert_eq!(look(base, root), after);
    assert_eq!(look(staged, root), after);
    assert!(staged.changes().unwrap().is_empty());
    assert!(staged.operations().is_empty());
}

/// Run a test with everything staged, and apply it at the end.
pub(super) fn staged(base: Arc<dyn Filesystem>, root: PathBuf, test: fn(&Env)) {
    let staged = StagedFs::new(base.clone());

    let env = Env {
        fs: Arc::new(staged.clone()),
        root,
    };

    test(&env);

    // Locks are not staged.
    let (mut tree, _) = look(&*base, &env.root);
    tree.remove(&env.path("lock"));
    assert!(tree.is_empty());

    applies(&staged, &*base, &env.root);
}

/// Run a test where what has been done is applied before anything else, as long
/// as nothing is being written to, so that all that is staged is on top of things
/// in the base.
pub(super) fn stepwise(base: Arc<dyn Filesystem>, root: PathBuf, test: fn(&Env)) {
    let staged = StagedFs::new(base.clone());

    let fs = Arc::new(Stepwise {
        staged: staged.clone(),
        base: base.clone(),
        root: root.clone(),
        open: Arc::new(()),
        applying: Mutex::new(()),
    });

    test(&Env {
        fs,
        root: root.clone(),
    });
    applies(&staged, &*base, &root);
}

struct Stepwise {
    staged: StagedFs,
    base: Arc<dyn Filesystem>,
    root: PathBuf,
    /// Shared with every file that is open for writing.
    open: Arc<()>,
    applying: Mutex<()>,
}

impl Stepwise {
    fn fs(&self) -> &StagedFs {
        let _guard = self.applying.lock().unwrap();

        if Arc::strong_count(&self.open) == 1 && !self.staged.operations().is_empty() {
            applies(&self.staged, &*self.base, &self.root);
        }

        &self.staged
    }
}

struct Writing {
    file: Box<dyn WriteFile>,
    _open: Arc<()>,
}

impl Write for Writing {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.file.write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.file.flush()
    }
}

impl Filesystem for Stepwise {
    fn capabilities(&self, path: &Path) -> io::Result<Capabilities> {
        self.fs().capabilities(path)
    }

    fn metadata(&self, path: &Path) -> io::Result<Metadata> {
        self.fs().metadata(path)
    }

    fn read_link(&self, path: &Path) -> io::Result<PathBuf> {
        self.fs().read_link(path)
    }

    fn canonicalize(&self, path: &Path) -> io::Result<PathBuf> {
        self.fs().canonicalize(path)
    }

    fn read_dir(&self, path: &Path) -> io::Result<Vec<DirEntry>> {
        self.fs().read_dir(path)
    }

    fn create_dir_all(&self, path: &Path) -> io::Result<()> {
        self.fs().create_dir_all(path)
    }

    fn open(&self, path: &Path) -> io::Result<Box<dyn ReadFile>> {
        self.fs().open(path)
    }

    fn create(&self, path: &Path, executable: bool) -> io::Result<Box<dyn WriteFile>> {
        let file = self.fs().create(path, executable)?;
        let _open = self.open.clone();
        Ok(Box::new(Writing { file, _open }))
    }

    fn symlink(&self, target: &Path, path: &Path) -> io::Result<()> {
        self.fs().symlink(target, path)
    }

    fn hard_link(&self, original: &Path, path: &Path) -> io::Result<()> {
        self.fs().hard_link(original, path)
    }

    fn copy(&self, from: &Path, to: &Path) -> io::Result<()> {
        self.fs().copy(from, to)
    }

    fn rename(&self, from: &Path, to: &Path) -> io::Result<()> {
        self.fs().rename(from, to)
    }

    fn exchange(&self, a: &Path, b: &Path) -> io::Result<()> {
        self.fs().exchange(a, b)
    }

    fn remove_file(&self, path: &Path) -> io::Result<()> {
        self.fs().remove_file(path)
    }

    fn remove_dir(&self, path: &Path) -> io::Result<()> {
        self.fs().remove_dir(path)
    }

    fn remove_dir_all(&self, path: &Path) -> io::Result<()> {
        self.fs().remove_dir_all(path)
    }

    fn try_lock(&self, path: &Path) -> io::Result<Option<Lock>> {
        self.fs().try_lock(path)
    }

    fn lock(&self, path: &Path) -> io::Result<Lock> {
        self.fs().lock(path)
    }
}

fn p(path: &str) -> &Path {
    Path::new(path)
}

/// A base with the given files in it, which contain their own paths.
fn with(files: &[&str]) -> (MemoryFs, StagedFs) {
    let base = MemoryFs::new();

    for path in files {
        base.put(path, path.as_bytes()).unwrap();
    }

    let staged = StagedFs::new(Arc::new(base.clone()));
    (base, staged)
}

/// What changes, with a letter for how and what something was moved from.
fn changes(fs: &StagedFs) -> Vec<String> {
    let changes = fs.changes().unwrap().into_iter();

    changes
        .map(|change| {
            let path = change.path.display();

            match change.change {
                ChangeKind::Created => format!("+ {path}"),
                ChangeKind::Changed => format!("~ {path}"),
                ChangeKind::Removed => format!("- {path}"),
                ChangeKind::Moved(from) => format!("{} > {path}", from.display()),
            }
        })
        .collect()
}

fn write(fs: &dyn Filesystem, path: &str, data: &str) {
    fs.write_new(p(path), data.as_bytes(), false).unwrap();
}

#[test]
fn shows_net_effect() {
    let (base, fs) = with(&["/dir/a", "/dir/b", "/dir/c", "/dir/sub/d"]);
    assert!(changes(&fs).is_empty());

    // Through a temporary file, with and without there being something there.
    for path in ["/dir/a", "/dir/new"] {
        write(&fs, "/dir/.tmp", "new");
        fs.rename(p("/dir/.tmp"), p(path)).unwrap();
    }

    assert_eq!(changes(&fs), ["~ /dir/a", "+ /dir/new"]);

    let all = fs.changes().unwrap();
    let read = |contents: &Option<Contents>| {
        let mut out = String::new();
        let contents = contents.as_ref()?;
        contents.open().unwrap().read_to_string(&mut out).unwrap();
        Some(out)
    };
    assert_eq!(read(&all[0].before).as_deref(), Some("/dir/a"));
    assert_eq!(read(&all[0].after).as_deref(), Some("new"));
    assert_eq!(read(&all[1].before), None);
    assert_eq!(all[1].kind(), Some(Kind::File));

    // Back to what it was, even though it is another file.
    fs.remove_file(p("/dir/a")).unwrap();
    write(&fs, "/dir/a", "/dir/a");
    fs.remove_file(p("/dir/new")).unwrap();
    assert!(changes(&fs).is_empty());

    // Those that are in what has been moved are by themselves.
    fs.rename(p("/dir"), p("/to")).unwrap();
    assert_eq!(changes(&fs), ["/dir > /to"]);
    fs.remove_file(p("/to/b")).unwrap();
    fs.rename(p("/to/c"), p("/c")).unwrap();
    write(&fs, "/to/new", "");
    let expected = ["/dir/c > /c", "- /dir/b", "/dir > /to", "+ /to/new"];
    assert_eq!(changes(&fs), expected);

    // A file that has a new name as well was not moved.
    fs.hard_link(p("/c"), p("/link")).unwrap();
    let expected = [
        "/dir/c > /c",
        "- /dir/b",
        "+ /link",
        "/dir > /to",
        "+ /to/new",
    ];
    assert_eq!(changes(&fs), expected);

    applies(&fs, &base, p("/"));
}

/// Something is taken out of a directory, and ends up with the same path again
/// since what it was put in replaces that directory.
#[test]
fn shows_moves_to_the_same_path() {
    let (base, fs) = with(&["/a/x", "/d/c/y", "/d/z"]);
    fs.rename(p("/d/c"), p("/a/c")).unwrap();
    fs.rename(p("/d"), p("/b")).unwrap();
    fs.rename(p("/a"), p("/d")).unwrap();
    assert_eq!(changes(&fs), ["/d > /b", "/a > /d", "/d/c > /d/c"]);
    applies(&fs, &base, p("/"));
    assert_eq!(base.list("/"), [p("/b/z"), p("/d/c/y"), p("/d/x")]);
}

#[test]
fn shows_replaced_directories() {
    let (base, fs) = with(&["/current/a", "/current/b", "/current/same", "/staging/x"]);

    fs.create_dir_all(p("/staging/new")).unwrap();
    write(&fs, "/staging/new/a", "new");
    write(&fs, "/staging/new/c", "c");
    write(&fs, "/staging/new/same", "/current/same");
    fs.exchange(p("/staging/new"), p("/current")).unwrap();

    // The other one still is there.
    let expected = [
        "+ /current",
        "+ /current/a",
        "+ /current/c",
        "+ /current/same",
        "/current > /staging/new",
    ];
    assert_eq!(changes(&fs), expected);

    fs.remove_dir_all(p("/staging/new")).unwrap();
    let expected = ["~ /current/a", "- /current/b", "+ /current/c"];
    assert_eq!(changes(&fs), expected);
    applies(&fs, &base, p("/"));
}

#[test]
fn does_not_read() {
    let (base, fs) = with(&["/a/b/c", "/a/d", "/e"]);

    fs.rename(p("/a"), p("/x")).unwrap();
    fs.hard_link(p("/x/d"), p("/d")).unwrap();
    fs.copy(p("/x/d"), p("/f")).unwrap();
    fs.exchange(p("/x/b"), p("/e")).unwrap();
    fs.remove_dir_all(p("/x")).unwrap();
    assert_eq!(changes(&fs), ["- /a", "/a/d > /d", "/a/b > /e", "+ /f"]);
    assert!(base.opened().is_empty());

    fs.apply().unwrap();
    let left = ["/d", "/e/c", "/f"].map(PathBuf::from);
    assert_eq!(base.list("/"), left);
}

#[test]
fn reads_from_elsewhere() {
    let (base, fs) = with(&[]);
    let reads = Arc::new(Mutex::new(0));

    let read = {
        let (elsewhere, reads) = (fs.base().clone(), reads.clone());

        Arc::new(move || {
            *reads.lock().unwrap() += 1;
            elsewhere.read(p("/archive"))
        })
    };

    base.put("/archive", b"data").unwrap();
    fs.create_from(p("/a"), true, 4, read).unwrap();
    let metadata = fs.metadata(p("/a")).unwrap();
    assert!(metadata.executable);
    assert_eq!(metadata.size, 4);

    fs.rename(p("/a"), p("/b")).unwrap();
    fs.copy(p("/b"), p("/c")).unwrap();
    assert_eq!(changes(&fs).len(), 2);
    assert_eq!(*reads.lock().unwrap(), 0);

    let read = |fs: &dyn Filesystem, path| fs.read(p(path)).unwrap();
    assert_eq!(read(&fs, "/b"), b"data");
    assert_eq!(*reads.lock().unwrap(), 1);

    fs.apply().unwrap();

    for path in ["/b", "/c"] {
        assert_eq!(read(&base, path), b"data");
        assert!(base.metadata(p(path)).unwrap().executable);
    }
}

#[test]
fn keeps_order() {
    let (base, fs) = with(&["/dir/a"]);

    let mut a = fs.create(p("/dir/tmp"), true).unwrap();
    a.write_all(b"one").unwrap();
    a.write_all(b"two").unwrap();
    fs.rename(p("/dir/tmp"), p("/dir/a")).unwrap();
    a.write_all(b"three").unwrap();
    fs.create_dir_all(p("/x/y")).unwrap();
    drop(a);

    let path = PathBuf::from;

    let expected = [
        Operation::Create {
            path: path("/dir/tmp"),
            executable: true,
        },
        Operation::Write(path("/dir/tmp")),
        Operation::Rename {
            from: path("/dir/tmp"),
            to: path("/dir/a"),
        },
        Operation::Write(path("/dir/tmp")),
        Operation::CreateDir(path("/x")),
        Operation::CreateDir(path("/x/y")),
    ];
    assert_eq!(fs.operations(), expected);

    // However far it gets, everything before that has been done.
    for done in 0..expected.len() {
        let (base, fs) = with(&["/dir/a"]);
        let mut a = fs.create(p("/dir/tmp"), true).unwrap();
        a.write_all(b"onetwo").unwrap();
        fs.rename(p("/dir/tmp"), p("/dir/a")).unwrap();
        a.write_all(b"three").unwrap();
        fs.create_dir_all(p("/x/y")).unwrap();

        base.fail(done, 1);
        let error = fs.apply().unwrap_err();
        assert!(matches!(&error.reason, Reason::Failed(e) if e.kind() == StorageFull));
        assert_eq!(error.operation, expected[done]);
        assert_eq!(error.applied, expected[..done]);

        let base: &dyn Filesystem = &base;
        let contents = ["/dir/a", "/dir/a", "/dir/a", "onetwo", "onetwothree"];
        let contents = contents[done.min(4)];
        assert_eq!(base.read_to_string(p("/dir/a")).unwrap(), contents);

        // There is nothing left of it.
        assert!(fs.operations().is_empty());
        assert_eq!(look(&fs, p("/")), look(base, p("/")));
        assert!(a.write_all(b"more").is_err());
    }

    applies(&fs, &base, p("/"));
}

/// Stage something, let something else happen, and then try to apply it.
#[track_caller]
fn conflict(stage: fn(&dyn Filesystem), meanwhile: fn(&MemoryFs), changed: &str) {
    let files = ["/dir/a", "/dir/sub/b", "/other"];
    let (base, fs) = with(&files);
    write(&fs, "/first", "");
    stage(&fs);
    meanwhile(&base);
    let before = look(&base, p("/"));

    let ApplyError {
        reason, applied, ..
    } = fs.apply().unwrap_err();

    assert!(
        matches!(&reason, Reason::Changed(path) if path == p(changed)),
        "{reason}"
    );
    assert!(applied.is_empty());
    assert_eq!(look(&base, p("/")), before);

    // Nor is anything lost if it happens after it has started.
    let (base, fs) = with(&files);
    write(&fs, "/first", "");
    stage(&fs);
    base.later(0, meanwhile);
    assert!(matches!(
        fs.apply().unwrap_err().reason,
        Reason::Changed(..)
    ));
}

#[test]
fn detects_conflicts() {
    let write_a = |fs: &MemoryFs| fs.put("/dir/a", b"saved").unwrap();

    conflict(|fs| fs.remove_file(p("/dir/a")).unwrap(), write_a, "/dir/a");
    conflict(
        |fs| fs.remove_dir_all(p("/dir")).unwrap(),
        write_a,
        "/dir/a",
    );
    conflict(
        |fs| fs.copy(p("/dir/a"), p("/copy")).unwrap(),
        write_a,
        "/dir/a",
    );
    conflict(
        |fs| fs.rename(p("/other"), p("/dir/a")).unwrap(),
        write_a,
        "/dir/a",
    );

    // Something that was not there before.
    conflict(
        |fs| fs.remove_dir_all(p("/dir")).unwrap(),
        |fs| fs.put("/dir/sub/new", b"saved").unwrap(),
        "/dir/sub",
    );
    conflict(
        |fs| fs.rename(p("/other"), p("/new")).unwrap(),
        |fs| fs.put("/new", b"saved").unwrap(),
        "/new",
    );
    conflict(
        |fs| fs.create_dir_all(p("/new")).unwrap(),
        |fs| fs.put("/new/saved", b"").unwrap(),
        "/new",
    );

    // The same contents in another file, and another directory.
    conflict(
        |fs| fs.remove_file(p("/dir/a")).unwrap(),
        |fs| {
            fs.remove_file(p("/dir/a")).unwrap();
            fs.put("/dir/a", b"/dir/a").unwrap();
        },
        "/dir/a",
    );
    conflict(
        |fs| write(fs, "/dir/new", ""),
        |fs| {
            fs.rename(p("/dir"), p("/moved")).unwrap();
            fs.symlink(p("/moved"), p("/dir")).unwrap();
        },
        "/dir",
    );
}

/// What is in a directory that is moved follows along, whatever it is by then.
#[test]
fn moves_what_is_there() {
    let (base, fs) = with(&["/dir/a"]);
    fs.rename(p("/dir"), p("/to")).unwrap();
    base.put("/dir/a", b"saved").unwrap();
    base.put("/dir/b", b"saved").unwrap();

    let view: &dyn Filesystem = &fs;
    assert_eq!(view.read(p("/to/b")).unwrap(), b"saved");
    applies(&fs, &base, p("/"));
    assert_eq!(base.list("/"), [p("/to/a"), p("/to/b")]);
}

/// Something saved in a directory that had been replaced by then, which is
/// removed along with it later on.
#[test]
fn keeps_what_is_saved_while_applying() {
    let (base, fs) = with(&["/current/a"]);
    fs.create_dir_all(p("/new")).unwrap();
    fs.exchange(p("/new"), p("/current")).unwrap();
    write(&fs, "/done", "");
    fs.remove_dir_all(p("/new")).unwrap();

    base.later(2, |fs| fs.put("/new/saved", b"saved").unwrap());
    let error = fs.apply().unwrap_err();
    assert_eq!(error.operation, Operation::RemoveDirAll("/new".into()));
    assert_eq!(error.applied.len(), 3);
    let source = std::error::Error::source(&error).unwrap().to_string();
    assert_eq!(
        (error.to_string().as_str(), source.as_str()),
        ("removing /new", "/new/saved was changed in the meantime")
    );
    assert_eq!(base.list("/new"), [p("/new/a"), p("/new/saved")]);
}

/// How much there is to look up for each file does not depend on how deep it is,
/// nor does it grow with every filesystem that is on top of another one.
#[test]
fn looks_up_directories_once() {
    const FILES: usize = 100;

    let count = |dir: &str, layers: usize| {
        let base = MemoryFs::new();

        for n in 0..FILES {
            base.put(format!("{dir}/from/{n}"), b"").unwrap();
        }

        let mut fs: Arc<dyn Filesystem> = Arc::new(base.clone());

        for _ in 0..layers {
            fs = Arc::new(StagedFs::new(fs));
        }

        let [from, to] = ["from", "to"].map(|name| p(dir).join(name));
        fs.create_dir_all(&to).unwrap();
        base.looked();

        for entry in fs.read_dir(&from).unwrap() {
            fs.metadata(&entry.path).unwrap();
            let to = to.join(entry.path.file_name().unwrap());
            fs.hard_link(&entry.path, &to).unwrap();
        }

        base.looked()
    };

    let shallow = count("/a", 1);
    assert!(shallow <= FILES * 4, "{shallow}");

    for layers in 1..=3 {
        let deep = count("/a/b/c/d/e/f/g/h/i/j/k/l/m/n/o/p", layers);
        assert!(deep <= shallow * layers + 100, "{layers}: {deep}");
    }
}

#[test]
fn identifies_names_in_base() {
    let (base, _) = with(&["/a", "/other"]);
    base.hard_link(p("/a"), p("/b")).unwrap();
    let fs = StagedFs::new(Arc::new(base.clone()));

    let before = fs.metadata(p("/a")).unwrap();
    std::thread::sleep(std::time::Duration::from_millis(2));
    fs.hard_link(p("/a"), p("/c")).unwrap();
    let after = fs.metadata(p("/b")).unwrap();
    assert_eq!((after.id, after.modified), (before.id, before.modified));
    assert!(after.changed > before.changed);
    assert_eq!(after, fs.metadata(p("/c")).unwrap());
    assert_eq!(base.metadata(p("/b")).unwrap(), before);

    // None of those that are created are mistaken for another one.
    write(&fs, "/d", "");
    fs.copy(p("/a"), p("/e")).unwrap();
    let ids = ["/a", "/other", "/d", "/e"].map(|path| fs.metadata(p(path)).unwrap().id);
    assert!((1..ids.len()).all(|n| !ids[..n].contains(&ids[n])));
}

#[test]
fn dropping_does_nothing() {
    let (base, fs) = with(&["/dir/a", "/b"]);
    let before = look(&base, p("/"));
    let mut file = fs.create(p("/new"), false).unwrap();
    fs.remove_dir_all(p("/dir")).unwrap();
    fs.rename(p("/b"), p("/c")).unwrap();
    drop(fs);
    file.write_all(b"data").unwrap();
    drop(file);
    assert_eq!(look(&base, p("/")), before);
}

#[test]
fn relative_paths() {
    let base: Arc<dyn Filesystem> = Arc::new(RealFs);
    let fs: Arc<dyn Filesystem> = Arc::new(StagedFs::new(base.clone()));
    let path = p("Cargo.toml");
    assert_eq!(fs.read(path).unwrap(), base.read(path).unwrap());
    let real = base.canonicalize(path).unwrap();
    assert_eq!(fs.canonicalize(path).unwrap(), real);
}

struct Random(u64);

impl Random {
    fn next(&mut self, below: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 11) as usize % below
    }

    fn path(&mut self) -> String {
        let depth = [1, 1, 2, 2, 3][self.next(5)];
        let names = (0..depth).map(|_| ["a", "b", "c", "d"][self.next(4)]);
        names.collect::<Vec<_>>().join("/")
    }
}

/// Do something at random, which often fails.
fn step(env: &Env, what: usize, a: &str, b: &str) -> Result<(), ErrorKind> {
    let (fs, x, y) = (&env.fs, env.path(a), env.path(b));

    let result = match what {
        0 | 1 => fs.create_dir_all(&x),
        2..=4 => fs.write_new(&x, b.as_bytes(), b.len() == 1),
        5 => fs.symlink(Path::new(b), &x),
        6 | 7 => fs.hard_link(&x, &y),
        8 => fs.copy(&x, &y),
        9..=12 => fs.rename(&x, &y),
        13 | 14 => fs.exchange(&x, &y),
        15 => fs.remove_file(&x),
        16 => fs.remove_dir(&x),
        _ => fs.remove_dir_all(&x),
    };

    result.map_err(|e| e.kind())
}

/// Where a path leads, what is there, and what is in it.
fn leads(env: &Env, path: &str) -> Option<(PathBuf, Kind, Vec<PathBuf>)> {
    let path = env.path(path);
    let real = env.fs.canonicalize(&path).ok()?;
    let kind = env.fs.metadata(&path).unwrap().kind;

    let mut inside = match env.fs.read_dir(&path) {
        Ok(entries) => entries.into_iter().map(|entry| entry.path).collect(),
        Err(_) => Vec::new(),
    };

    for path in &mut inside {
        *path = path.strip_prefix(&env.root).unwrap().to_owned();
    }

    inside.sort();
    let real = real.strip_prefix(&env.root).unwrap().to_owned();
    Some((real, kind, inside))
}

/// The same things are done to a base and to what is staged on top of another
/// one, which is applied now and then.
fn random(
    (plain, plain_root): (Arc<dyn Filesystem>, PathBuf),
    (base, root): (Arc<dyn Filesystem>, PathBuf),
    seed: u64,
    exact: bool,
) {
    let mut random = Random(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1);
    let staged = StagedFs::new(base.clone());

    let plain = Env {
        fs: plain,
        root: plain_root,
    };

    let env = Env {
        fs: Arc::new(staged.clone()),
        root,
    };

    let relative = |(tree, names): (Tree, Vec<Vec<PathBuf>>), root: &Path| {
        let strip = |path: PathBuf| path.strip_prefix(root).unwrap().to_owned();
        let tree = tree.into_iter().map(|(path, entry)| (strip(path), entry));
        let names = names
            .into_iter()
            .map(|names| names.into_iter().map(strip).collect::<Vec<_>>());
        (tree.collect::<Tree>(), names.collect::<Vec<_>>())
    };

    let mut log = Vec::new();

    for _ in 0..60 {
        let (what, a, b) = (random.next(18), random.path(), random.path());
        log.push((what, a.clone(), b.clone()));
        let expected = step(&plain, what, &a, &b);
        let found = step(&env, what, &a, &b);

        // Which error it is depends on the system if there is more than one.
        if exact {
            assert_eq!(found, expected, "{seed}: {log:?}");
        } else {
            assert_eq!(found.is_ok(), expected.is_ok(), "{seed}: {log:?}");
        }

        let expected = relative(look(&*plain.fs, &plain.root), &plain.root);
        let found = relative(look(&staged, &env.root), &env.root);
        assert_eq!(found, expected, "{seed}: {log:?}");

        // These go through symbolic links and directories that something has been
        // done to since they were last used.
        for _ in 0..8 {
            let path = match random.next(4) {
                0 => format!("{}/../{}", random.path(), random.path()),
                _ => random.path(),
            };

            let expected = leads(&plain, &path);
            assert_eq!(leads(&env, &path), expected, "{seed}: {path}: {log:?}");
        }

        if random.next(12) == 0 {
            applies(&staged, &*base, &env.root);
            log.push((99, String::new(), String::new()));
        }
    }

    applies(&staged, &*base, &env.root);
}

/// Something else is done to the base in the meantime. Either that has nothing to
/// do with what is staged, or nothing is done at all.
#[test]
fn random_meanwhile() {
    let (mut applied, mut failed) = (0, 0);

    for seed in 1..1000u64 {
        memory(|fs, root| {
            let mut random = Random(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1);
            let staged = StagedFs::new(fs.clone());

            let base = Env {
                fs,
                root: root.clone(),
            };

            let env = Env {
                fs: Arc::new(staged.clone()),
                root,
            };

            for (env, times) in [(&base, 20), (&env, 10), (&base, 3)] {
                for _ in 0..times {
                    _ = step(env, random.next(18), &random.path(), &random.path());
                }
            }

            let before = look(&*base.fs, &base.root);
            // What something was copied from can be gone by now.
            let after = try_look(&staged, &env.root).ok();

            match staged.apply() {
                Ok(()) => {
                    assert_eq!(Some(look(&*base.fs, &base.root)), after, "{seed}");
                    applied += 1;
                }
                Err(error) => {
                    assert!(
                        matches!(error.reason, Reason::Changed(..)),
                        "{seed}: {error}: {}",
                        error.reason
                    );
                    assert!(error.applied.is_empty(), "{seed}: {error}");
                    assert_eq!(look(&*base.fs, &base.root), before, "{seed}");
                    failed += 1;
                }
            }
        });
    }

    assert!(applied > 100 && failed > 100, "{applied} {failed}");
}

#[test]
fn random_memory() {
    for seed in 1..300 {
        memory(|a, x| memory(|b, y| random((a, x), (b, y), seed, true)));
    }
}

#[test]
fn random_real() {
    for seed in 1..60 {
        real(|a, x| real(|b, y| random((a, x), (b, y), seed, false)));
    }
}

/// Changes staged in memory compared to the real thing.
#[test]
fn random_both() {
    for seed in 1..60 {
        real(|a, x| memory(|b, y| random((a, x), (b, y), seed, false)));
    }
}

#[test]
fn capabilities_go_with_the_file() {
    let base = MemoryFs::new();
    let path = Path::new("/a");
    base.put(path, b"a").unwrap();
    base.set_capabilities(path, &["cap_net_raw"]).unwrap();
    let raw = Capabilities::named("cap_net_raw").unwrap();

    let fs = StagedFs::new(Arc::new(base.clone()));
    let (linked, copied) = (Path::new("/b"), Path::new("/c"));
    fs.hard_link(path, linked).unwrap();
    fs.copy(path, copied).unwrap();

    assert_eq!(fs.capabilities(path).unwrap(), raw);
    assert_eq!(fs.capabilities(linked).unwrap(), raw);
    assert_eq!(fs.capabilities(copied).unwrap(), Capabilities::NONE);

    base.put(path, b"b").unwrap();
    assert_eq!(base.capabilities(path).unwrap(), Capabilities::NONE);
}
